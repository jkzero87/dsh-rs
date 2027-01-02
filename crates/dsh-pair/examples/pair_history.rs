//! pair_history — the repo's real history through the pair loop, with real
//! git and a worker that applies the real change of each commit.
//!
//! In a temp folder — removed at the end, also on failure — it clones this
//! repo, puts branch main at the parent of the first commit of the range
//! (default `6caccf1^..ef0e9d4`), and sets user.name and user.email in the
//! four repos. The tasks and the excluded files are the ones of
//! `examples/history.rs`, shared through [`history_tasks`]; every task
//! enters the board at the start.
//!
//! The worker's write applies the real change: `git diff --binary
//! --full-index --no-renames <hash>^ <hash> -- <files>` from this repo,
//! piped to `git apply --index`, then commit. Review returns None; no
//! checks. At the end it compares main with the top of the range on all
//! the files of the tasks. It prints tasks, joins, reviews, the tasks
//! written by each agent, seconds, and whether the final code is
//! identical; it exits with an error if a task is not Joined or a byte
//! differs.
//!
//! Run it with `cargo run --release -p dsh-pair --example pair_history`; a
//! git range as the first argument replaces the default.

mod history_tasks;

use dsh_pair::hands::Hands;
use dsh_pair::pair::{run, Worker};
use dsh_pair::{Agent, Board, State, Task};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// A temp folder, removed when it goes out of scope — also on failure.
struct Temp {
    root: PathBuf,
}

impl Temp {
    fn new(name: &str) -> Temp {
        let root = std::env::temp_dir().join(format!(
            "dsh-pair-history-{}-{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Temp { root }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The root of the repo this example lives in: the real history and the
/// real diffs come from it.
fn repo_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .expect("crates/dsh-pair has a repo above it")
}

/// Runs git in `dir`; Ok carries stdout, Err carries git's own text.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("git {args:?} in {}: {e}", dir.display()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// Runs git in `dir` and returns its stdout as raw bytes, for the binary
/// files a text comparison would mangle.
fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("git {args:?} in {}: {e}", dir.display()))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!(
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let range = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| history_tasks::DEFAULT_RANGE.to_string());
    let upper = range
        .split_once("..")
        .expect("the range is lower..upper")
        .1
        .to_string();

    let real = repo_root();
    let temp = Temp::new("repo");
    let result = replay(&temp, &real, &range, &upper);
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pair_history: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// The whole run: the temp repos, the board, the loop and the comparison.
fn replay(temp: &Temp, real: &Path, range: &str, upper: &str) -> Result<(), String> {
    // The tasks: the same files and lines as examples/history.rs, from the
    // real repo.
    let commits = history_tasks::commits(range, real);

    // The temp repo: a clone of this repo, with main at the parent of the
    // first commit of the range.
    let main_repo = temp.root.join("main");
    git(
        &temp.root,
        &[
            "clone",
            "-q",
            real.to_str().expect("the repo path is UTF-8"),
            main_repo.to_str().expect("the temp path is UTF-8"),
        ],
    )?;
    let first = git(real, &["log", "--reverse", "--no-merges", "--format=%H", range])?
        .lines()
        .next()
        .expect("the range has a commit")
        .to_string();
    let base = git(real, &["rev-parse", &format!("{first}^")])?;
    let base = base.trim().to_string();
    git(&main_repo, &["reset", "--hard", &base])?;

    let home = temp.root.join("home");
    let hands = Hands::open(&main_repo, &home)?;
    for dir in [
        &main_repo,
        &hands.copy(Agent::A),
        &hands.copy(Agent::B),
        &home.join("join"),
    ] {
        git(dir, &["config", "user.name", "pair-history"])?;
        git(dir, &["config", "user.email", "pair-history@example.com"])?;
    }

    // Every task enters the board at the start, in range order.
    let mut board = Board::new();
    let mut hashes: HashMap<usize, String> = HashMap::new();
    for c in &commits {
        let id = board
            .add(&c.subject, c.files.clone(), Vec::new(), c.lines >= 60)
            .map_err(|e| format!("board add: {e:?}"))?;
        hashes.insert(id, c.hash.clone());
    }
    let worker = HistoryWorker {
        repo: real.to_path_buf(),
        commits: hashes,
    };

    let start = Instant::now();
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        std::time::Duration::from_secs(600),
        |_| {},
    )
    .map_err(|e| format!("the run: {e}"))?;
    let seconds = start.elapsed().as_secs_f64();

    // The board at the end.
    let not_joined: Vec<usize> = (0..summary.board.len())
        .filter(|t| summary.board.state(*t) != State::Joined)
        .collect();
    let written_a = (0..summary.board.len())
        .filter(|t| summary.board.writer(*t) == Some(Agent::A))
        .count();
    let written_b = (0..summary.board.len())
        .filter(|t| summary.board.writer(*t) == Some(Agent::B))
        .count();
    println!("tasks {}", summary.board.len());
    println!("joins {}", summary.joins);
    println!("reviews {}", summary.reviews);
    println!("A wrote {written_a} tasks, B wrote {written_b} tasks");
    println!("seconds {seconds:.1}");

    if let Some(reason) = &summary.stopped {
        return Err(format!("the run stopped: {reason}"));
    }
    if !not_joined.is_empty() {
        return Err(format!("tasks not Joined: {not_joined:?}"));
    }

    // Main with the top of the range on all the files of the tasks.
    let differs = compare(&main_repo, real, &commits, upper)?;
    println!(
        "final code identical: {}",
        if differs.is_empty() { "yes" } else { "no" }
    );
    if !differs.is_empty() {
        let shown: Vec<&str> = differs.iter().take(10).map(|f| f.as_str()).collect();
        return Err(format!(
            "{} file(s) differ from the range: {shown:?}",
            differs.len()
        ));
    }
    Ok(())
}

/// The files of the tasks whose bytes differ between the replay main and
/// `upper` of the real repo; empty when every byte is the same.
fn compare(
    main_repo: &Path,
    real: &Path,
    commits: &[history_tasks::Commit],
    upper: &str,
) -> Result<Vec<String>, String> {
    let mut files: Vec<String> = Vec::new();
    for c in commits {
        for f in &c.files {
            if !files.contains(f) {
                files.push(f.clone());
            }
        }
    }
    let mut differs = Vec::new();
    for f in &files {
        // The bytes in the range; absent in the range: the file is gone there
        // too. Read as raw bytes: a text comparison would mangle binaries.
        let want = git_bytes(real, &["show", &format!("{upper}:{f}")]).ok();
        let got = std::fs::read(main_repo.join(f)).ok();
        if want != got {
            differs.push(f.clone());
        }
    }
    Ok(differs)
}

/// The worker of the real history: the write applies the real change of
/// the task's commit; the review is always clean.
struct HistoryWorker {
    /// The real repo, where the diffs come from.
    repo: PathBuf,
    /// Per task id: the commit of the range the task replays.
    commits: HashMap<usize, String>,
}

impl Worker for HistoryWorker {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&dsh_pair::hands::Kept>) -> Result<String, String> {
        let _ = agent;
        let hash = self
            .commits
            .get(&task.id)
            .ok_or_else(|| format!("no commit for task {}", task.id))?;
        let diff = diff(&self.repo, hash, &task.files)?;
        apply(copy, &diff)?;
        git(copy, &["commit", "-qm", &task.title])?;
        Ok(String::new())
    }

    fn review(
        &self,
        agent: Agent,
        copy: &Path,
        task: &Task,
        diff: &str,
    ) -> Result<Option<String>, String> {
        let _ = (agent, copy, task, diff);
        Ok(None)
    }

    fn fix(&self, agent: Agent, copy: &Path, task: &Task, report: &str) -> Result<String, String> {
        let _ = (agent, report);
        // A join that conflicted: the real change is applied again on the
        // line update left on top of main.
        self.write(agent, copy, task, None)
    }
}

/// The diff of one commit on its files, from `repo`: binary, full index,
/// no renames.
fn diff(repo: &Path, hash: &str, files: &[String]) -> Result<Vec<u8>, String> {
    let mut args: Vec<String> = vec![
        "diff".into(),
        "--binary".into(),
        "--full-index".into(),
        "--no-renames".into(),
        format!("{hash}^"),
        hash.into(),
        "--".into(),
    ];
    args.extend(files.iter().cloned());
    let out = Command::new("git")
        .args(&args)
        .current_dir(repo)
        .output()
        .map_err(|e| format!("git diff {hash}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git diff {hash} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(out.stdout)
}

/// Applies a diff to `dir` with `git apply --index`, the diff on stdin.
fn apply(dir: &Path, data: &[u8]) -> Result<(), String> {
    let mut child = Command::new("git")
        .args(["apply", "--index"])
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("git apply in {}: {e}", dir.display()))?;
    {
        let mut stdin = child.stdin.take().expect("stdin is piped");
        stdin
            .write_all(data)
            .map_err(|e| format!("git apply stdin: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git apply in {}: {e}", dir.display()))?;
    if !out.status.success() {
        return Err(format!(
            "git apply in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}