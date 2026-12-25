//! The pair loop on small temp repos with a scripted worker: the four
//! tests of piece 12b — three tasks with two on one file, a review with a
//! fault, a check that fails once, and a worker that fails twice.

use dsh_pair::hands::{Check, Hands};
use dsh_pair::pair::{Event, What, Worker, run};
use dsh_pair::{Agent, Board, State, Task};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// A temp folder, removed when the test ends.
struct Temp {
    root: PathBuf,
}

impl Temp {
    fn new(name: &str) -> Temp {
        let root = std::env::temp_dir().join(format!(
            "dsh-pair-pair-{}-{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Temp { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Runs git in `dir`; panics when it fails, and carries its stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("cannot run git in {}: {e}", dir.display()));
    assert!(
        out.status.success(),
        "git {args:?} in {} failed: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A small repo on branch main with an initial commit, identity set.
fn repo(t: &Temp, name: &str) -> PathBuf {
    let dir = t.path(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    identity(&dir);
    std::fs::write(dir.join("README.md"), "# repo\n").unwrap();
    git(&dir, &["add", "README.md"]);
    git(&dir, &["commit", "-qm", "base"]);
    dir
}

/// The git identity every test repo needs.
fn identity(dir: &Path) {
    git(dir, &["config", "user.name", "tester"]);
    git(dir, &["config", "user.email", "tester@example.com"]);
}

/// Appends a line to `file` in `dir`, then stages and commits it: the
/// scripted worker always leaves exactly one commit.
fn append(dir: &Path, file: &str, line: &str) {
    let path = dir.join(file);
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    text.push_str(line);
    std::fs::write(&path, text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-qm", line.trim()]);
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// The main repo and the hands every test of this file starts from: the
/// main repo on branch main, the three copies with their identity set.
fn setup(t: &Temp) -> (PathBuf, Hands) {
    let main_repo = repo(t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for dir in [
        hands.copy(Agent::A),
        hands.copy(Agent::B),
        home.join("join"),
    ] {
        identity(&dir);
    }
    (main_repo, hands)
}

/// An event sink: the events it keeps, and the sink itself.
fn events() -> (Arc<Mutex<Vec<Event>>>, impl Fn(&Event) + Sync) {
    let keep = Arc::new(Mutex::new(Vec::new()));
    let sink = {
        let keep = Arc::clone(&keep);
        move |e: &Event| keep.lock().unwrap().push(e.clone())
    };
    (keep, sink)
}

/// The scripted worker: how many calls of each task fail, what a review
/// answers, and everything it saw — agent, what, task id, and a detail
/// (the diff for a review, the report for a fix).
struct Script {
    fails: Mutex<Vec<usize>>,
    verdicts: Vec<Option<String>>,
    saw: Mutex<Vec<(Agent, What, usize, String)>>,
}

impl Script {
    fn new(tasks: usize) -> Script {
        Script {
            fails: Mutex::new(vec![0; tasks]),
            verdicts: vec![None; tasks],
            saw: Mutex::new(Vec::new()),
        }
    }

    /// True when this call must fail: the per task count goes down.
    fn take_fail(&self, id: usize) -> bool {
        let mut fails = self.fails.lock().unwrap();
        if fails[id] > 0 {
            fails[id] -= 1;
            true
        } else {
            false
        }
    }

    fn note(&self, agent: Agent, what: What, id: usize, detail: String) {
        self.saw.lock().unwrap().push((agent, what, id, detail));
    }

    /// The calls of one kind for one task, in order.
    fn calls(&self, what: What, id: usize) -> Vec<(Agent, String)> {
        self.saw
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, w, i, _)| *w == what && *i == id)
            .map(|(a, _, _, d)| (*a, d.clone()))
            .collect()
    }
}

impl Worker for Script {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<(), String> {
        if self.take_fail(task.id) {
            return Err("scripted failure".into());
        }
        self.note(agent, What::Write, task.id, String::new());
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(())
    }

    fn review(
        &self,
        agent: Agent,
        _copy: &Path,
        task: &Task,
        diff: &str,
    ) -> Result<Option<String>, String> {
        self.note(agent, What::Review, task.id, diff.to_string());
        Ok(self.verdicts[task.id].clone())
    }

    fn fix(&self, agent: Agent, copy: &Path, task: &Task, report: &str) -> Result<(), String> {
        if self.take_fail(task.id) {
            return Err("scripted failure".into());
        }
        self.note(agent, What::Fix, task.id, report.to_string());
        append(
            copy,
            &task.files[0],
            &format!("{} fixed by {agent:?}\n", task.id),
        );
        Ok(())
    }
}

#[test]
fn three_tasks_two_on_the_same_file_all_join_and_nobody_reviews_its_own() {
    let t = Temp::new("three-tasks");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], true).unwrap();
    board.add("one again", vec!["one.txt".into()], vec![], true).unwrap();
    let script = Script::new(3);
    let (_saw, on_event) = events();
    let summary = run(
        &hands,
        board,
        &script,
        &[],
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    // All three tasks joined.
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert!(summary.joins >= 1, "no join ran");
    // Both agents worked: the writers are not one agent.
    let writers: Vec<_> = (0..3).map(|id| summary.board.writer(id)).collect();
    assert!(writers.contains(&Some(Agent::A)), "writers: {writers:?}");
    assert!(writers.contains(&Some(Agent::B)), "writers: {writers:?}");
    // Nobody reviewed its own: every review is of a task its writer did
    // not write, and each task was written once.
    for id in 0..3 {
        for (agent, _) in script.calls(What::Review, id) {
            assert_ne!(
                agent,
                summary.board.writer(id).expect("a reviewed task has a writer"),
                "task {id} was reviewed by its own writer"
            );
        }
    }
    let written: Vec<usize> = (0..3)
        .map(|id| script.calls(What::Write, id).len())
        .collect();
    assert_eq!(written, vec![1, 1, 1], "writes per task: {written:?}");
    // The file both tasks share has both lines in main.
    let text = read(&main_repo.join("one.txt"));
    assert!(text.contains("0 written"), "one.txt was: {text}");
    assert!(text.contains("2 written"), "one.txt was: {text}");
}

#[test]
fn a_review_with_a_fault_sends_the_report_to_the_fix_and_main_gets_both_commits() {
    let t = Temp::new("review-fault");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], true).unwrap();
    let mut script = Script::new(1);
    script.verdicts[0] = Some("fault: the line is not indented".into());
    let base = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let (_saw, on_event) = events();
    let summary = run(
        &hands,
        board,
        &script,
        &[],
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined);
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.reviews, 1);
    assert_eq!(summary.fixes, 1);
    assert_eq!(summary.joins, 1);
    // The fix got the report the review left.
    let fixes = script.calls(What::Fix, 0);
    assert_eq!(fixes.len(), 1, "fixes: {fixes:?}");
    assert_eq!(fixes[0].1, "fault: the line is not indented");
    // The review saw the diff of the write.
    let reviews = script.calls(What::Review, 0);
    assert_eq!(reviews.len(), 1, "reviews: {reviews:?}");
    assert!(reviews[0].1.contains("one.txt"), "diff was: {}", reviews[0].1);
    // Main got both commits: the write and the fix.
    let count = git(
        &main_repo,
        &["rev-list", "--count", &format!("{base}..HEAD")],
    )
    .trim()
    .parse::<usize>()
    .unwrap();
    assert_eq!(count, 2, "main took {count} commits");
    let text = read(&main_repo.join("one.txt"));
    assert!(text.contains("written"), "one.txt was: {text}");
    assert!(text.contains("fixed"), "one.txt was: {text}");
}

#[test]
fn a_check_that_fails_once_gives_its_tail_to_the_fix_then_it_joins() {
    let t = Temp::new("check-fails-once");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let script = Script::new(1);
    let (_saw, on_event) = events();
    // The check fails the first time it runs and passes the second: a
    // counter file outside the join copy, which the join cleans each time.
    let counter = t.root.join("counter");
    let check = Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "if [ -f {} ]; then echo check passed; exit 0; \
                 else touch {}; echo 'check failed on purpose' >&2; exit 1; fi",
                counter.display(),
                counter.display()
            ),
        ],
    };
    let base = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let summary = run(
        &hands,
        board,
        &script,
        std::slice::from_ref(&check),
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined);
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.fixes, 1);
    assert_eq!(summary.joins, 1, "only the second join was Done");
    // The fix got the tail of the failed check.
    let fixes = script.calls(What::Fix, 0);
    assert_eq!(fixes.len(), 1, "fixes: {fixes:?}");
    assert!(
        fixes[0].1.contains("check failed on purpose"),
        "report was: {}",
        fixes[0].1
    );
    // Main got the write and the fix.
    let count = git(
        &main_repo,
        &["rev-list", "--count", &format!("{base}..HEAD")],
    )
    .trim()
    .parse::<usize>()
    .unwrap();
    assert_eq!(count, 2, "main took {count} commits");
}

#[test]
fn a_worker_that_fails_twice_on_a_task_stops_the_run_without_hanging() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let t = Temp::new("fails-twice");
        let (main_repo, hands) = setup(&t);
        let mut board = Board::new();
        board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
        let base = git(&main_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let script = Script::new(1);
        // The write of task 0 always fails.
        script.fails.lock().unwrap()[0] = 100;
        let summary = run(&hands, board, &script, &[], Duration::from_secs(60), |_| {}).unwrap();
        // Main never moved: no join ran.
        let head = git(&main_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        tx.send((summary, base, head)).unwrap();
    });
    let (summary, base, head) = match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(v) => v,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("the run did not end in 60s"),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the run thread died"),
    };
    assert_eq!(head, base, "main moved");
    assert_eq!(summary.board.state(0), State::Ready, "task 0");
    let stopped = summary.stopped.expect("the run did not stop");
    assert!(
        stopped.contains("failed twice on task 0"),
        "reason was: {stopped}"
    );
}