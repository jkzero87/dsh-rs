//! runcmd — the `run` subcommand: the plan through pair::run. The main repo
//! is checked before anything starts: on branch main, with no changes in
//! tracked files, naming them; then nothing has been spent. The copies under
//! home are reused when a run stopped halfway, and before the pair starts a
//! and b are brought back to branch main at what the main repo has now, so
//! a home cut halfway starts clean. The identity of the commits is the
//! user's: it is set in the copies only when git config gives nothing there.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::checks::sandbox_check;
use crate::events;
use crate::hands::Hands;
use crate::pair;
use crate::plan::Plan;
use crate::worker::PairWorker;
use crate::State;

/// The usage of the subcommand.
const USAGE: &str = "usage: dsh-pair run --repo DIR --home DIR --agent-bin FILE --url-a URL --url-b URL [--check \"COMMAND\"]... [--limit-min N] PLAN";

/// The `run` subcommand.
pub fn cmd(args: Vec<String>) -> Result<(), String> {
    let (repo, home, bin, url_a, url_b, checks, limit_min, plan_path) = parse(&args)?;
    let repo = Path::new(&repo);
    let home = Path::new(&home);
    // Before anything starts: the main repo must be on branch main with no
    // changes in tracked files, naming them. Then nothing has been spent.
    let branch = git(repo, &["branch", "--show-current"])?;
    if branch.trim() != "main" {
        return Err(format!(
            "the main repo is not on branch main: it is on {}",
            branch.trim()
        ));
    }
    let status = git(repo, &["status", "--porcelain"])?;
    let changes: Vec<String> = status
        .lines()
        .filter(|line| !line.starts_with("??"))
        .map(|line| line[3..].to_string())
        .collect();
    if !changes.is_empty() {
        return Err(format!(
            "the main repo has changes in tracked files: {}",
            changes.join(", ")
        ));
    }
    let text = std::fs::read_to_string(&plan_path)
        .map_err(|e| format!("cannot read {}: {e}", plan_path))?;
    let plan = Plan::parse(&text).map_err(|faults| faults.join("\n"))?;
    let hands = Hands::open(repo, home)?;
    // A home cut halfway starts clean: a and b come back to branch main at
    // what the main repo has now, with nothing left over. Each copy first
    // fetches origin main, so the commit is there; reset then aborts a
    // rebase or a cherry-pick in progress, checks main out forced, hard
    // resets to the commit and cleans; ignored files such as target/ stay.
    // The join copy starts clean by itself: a join checks it out and cleans
    // it before every pick.
    for agent in [crate::Agent::A, crate::Agent::B] {
        let dir = hands.copy(agent);
        git(&dir, &["fetch", "origin", "main"])?;
        hands.reset(agent, "origin/main")?;
    }
    // The identity of the commits is the user's: it is set in the copies
    // only when git config gives nothing there.
    for name in ["a", "b", "join"] {
        let dir = home.join(name);
        let email = git(&dir, &["config", "user.email"])?;
        if email.trim().is_empty() {
            git(&dir, &["config", "user.name", "dsh-pair"])?;
            git(&dir, &["config", "user.email", "dsh-pair@localhost"])?;
        }
    }
    let board = plan
        .board()
        .map_err(|e| format!("the plan does not fit the board: {e:?}"))?;
    let limit = Duration::from_secs(60 * limit_min);
    let checks: Vec<_> = checks
        .iter()
        .map(|command| sandbox_check(home, command, limit))
        .collect();
    let worker = PairWorker::new(
        &plan,
        std::path::PathBuf::from(&bin),
        [url_a, url_b],
        home.to_path_buf(),
        Some(limit),
    );
    // events.jsonl starts empty in each run.
    std::fs::create_dir_all(home).map_err(|e| format!("cannot make {}: {e}", home.display()))?;
    std::fs::write(home.join("events.jsonl"), b"")
        .map_err(|e| format!("cannot write events.jsonl: {e}"))?;
    let start = Instant::now();
    let on_event = events::sink(home, start);
    let summary = pair::run(&hands, board, &worker, &checks, limit, &on_event)?;
    println!(
        "minutes {:.1}",
        start.elapsed().as_secs_f64() / 60.0
    );
    let joined = (0..summary.board.len())
        .filter(|&t| summary.board.state(t) == State::Joined)
        .count();
    println!("tasks joined {joined}");
    println!("joins {}", summary.joins);
    println!("reviews {}", summary.reviews);
    println!("fixes {}", summary.fixes);
    println!(
        "stopped {}",
        summary.stopped.as_deref().unwrap_or("none")
    );
    // The program exits with 1 when the run stopped or a task is not Joined.
    if let Some(why) = &summary.stopped {
        return Err(format!("the run stopped: {why}"));
    }
    let not_joined: Vec<String> = (0..summary.board.len())
        .filter(|&t| summary.board.state(t) != State::Joined)
        .map(|t| format!("{} ({:?})", summary.board.task(t).title, summary.board.state(t)))
        .collect();
    if !not_joined.is_empty() {
        return Err(format!("tasks not joined: {}", not_joined.join(", ")));
    }
    Ok(())
}

/// The arguments: --repo DIR, --home DIR, --agent-bin FILE, --url-a URL,
/// --url-b URL, --check COMMAND (repeatable), --limit-min N (default 60 when
/// missing), and one positional PLAN, the last argument.
fn parse(args: &[String]) -> Result<(String, String, String, String, String, Vec<String>, u64, String), String> {
    let usage = || USAGE.to_string();
    let mut repo = None;
    let mut home = None;
    let mut bin = None;
    let mut url_a = None;
    let mut url_b = None;
    let mut checks: Vec<String> = Vec::new();
    let mut limit_min = 60;
    let mut i = 0;
    while i < args.len() {
        let value = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| USAGE.to_string())
        };
        match args[i].as_str() {
            "--repo" => repo = Some(value(&mut i)?),
            "--home" => home = Some(value(&mut i)?),
            "--agent-bin" => bin = Some(value(&mut i)?),
            "--url-a" => url_a = Some(value(&mut i)?),
            "--url-b" => url_b = Some(value(&mut i)?),
            "--check" => checks.push(value(&mut i)?),
            "--limit-min" => {
                let v = value(&mut i)?;
                limit_min = v
                    .parse()
                    .map_err(|e| format!("--limit-min {v}: {e}"))?;
            }
            _ => i += 1,
        }
    }
    let plan_path = args.last().cloned().ok_or_else(usage)?;
    Ok((
        repo.ok_or_else(usage)?,
        home.ok_or_else(usage)?,
        bin.ok_or_else(usage)?,
        url_a.ok_or_else(usage)?,
        url_b.ok_or_else(usage)?,
        checks,
        limit_min,
        plan_path,
    ))
}

/// Runs git in `dir`; Ok carries git's stdout, Err carries git's own text.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("cannot run git in {}: {e}", dir.display()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let text = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("exited with {}", out.status)
        };
        Err(format!("git {}: {text}", args.join(" ")))
    }
}