//! history — replays the repo's real history on the dsh-pair rules, with the
//! virtual clock of [`dsh_pair::replay`].
//!
//! The tasks come from `git log --reverse --no-merges` over a range (default
//! `6caccf1^..ef0e9d4`); the files and the lines of each commit come from
//! `git show --numstat --no-renames --format=`. Results, plans, guides,
//! readmes, lockfiles, logs and the docs and scratch folders are left out,
//! and a commit left with no files is skipped. Needs stay empty: the tasks
//! only know their files.
//!
//! Writing minutes come from the lines added plus deleted (a binary file
//! counts 0): under 40, 1.2; under 150, 3.5; under 400, 5.3; more, 9. A task
//! under 60 lines is not reviewed; the others are reviewed for 63% of the
//! writing, kept between 2 and 11 minutes.
//!
//! Run it with `cargo run --release -p dsh-pair --example history`; add
//! `--all` to print every event, or a git range as the first argument.

use std::process::Command;

use dsh_pair::replay::{self, Choices, ReplayTask};

const DEFAULT_RANGE: &str = "6caccf1^..ef0e9d4";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let all = args.iter().any(|a| a == "--all");
    let range = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| DEFAULT_RANGE.to_string());

    let tasks = build_tasks(&range);
    let run = replay::run(&tasks, &Choices::quiet(tasks.len()));

    let shown: Vec<&replay::Event> = if all {
        run.events.iter().collect()
    } else {
        run.events.iter().rev().take(40).rev().collect()
    };
    for event in shown {
        let subject: String = event.subject.chars().take(60).collect();
        println!(
            "{:8.1} {:?} {:7} {:?} {}",
            event.minute,
            event.agent,
            event.kind.word(),
            event.ids,
            subject
        );
    }

    println!("{} tasks", tasks.len());
    println!("two agents: {:.1} h", run.minutes / 60.0);
    let write_sum: f64 = tasks.iter().map(|t| t.write_min).sum();
    let review_sum: f64 = tasks.iter().map(|t| t.review_min).sum();
    let one_agent = (replay::PREP_MIN + write_sum + review_sum) / 60.0;
    println!("one agent doing everything: {:.1} h", one_agent);
}

/// One commit of the range, with the files it keeps after the filter.
struct Commit {
    subject: String,
    files: Vec<String>,
    lines: u64,
}

fn build_tasks(range: &str) -> Vec<ReplayTask> {
    let log = Command::new("git")
        .args(["log", "--reverse", "--no-merges", "--format=%H\x1f%s"])
        .arg(range)
        .output()
        .expect("git log runs");
    let log = String::from_utf8_lossy(&log.stdout);

    let mut commits = Vec::new();
    for line in log.lines() {
        let (hash, subject) = line.split_once('\x1f').expect("git log has subject");
        let files = numstat(hash);
        if !files.is_empty() {
            let lines: u64 = files.iter().map(|f| f.1).sum();
            commits.push(Commit {
                subject: subject.to_string(),
                files: files.into_iter().map(|f| f.0).collect(),
                lines,
            });
        }
    }

    commits
        .into_iter()
        .map(|c| {
            let write = write_min(c.lines);
            let review = c.lines >= 60;
            ReplayTask {
                title: c.subject,
                files: c.files,
                needs: Vec::new(),
                review,
                write_min: write,
                review_min: if review {
                    (0.63 * write).clamp(2.0, 11.0)
                } else {
                    0.0
                },
            }
        })
        .collect()
}

/// The files a commit touches, with the lines added plus deleted; binary
/// files count 0. Results, plans, guides, readmes, lockfiles, logs and the
/// docs and scratch folders are left out.
fn numstat(hash: &str) -> Vec<(String, u64)> {
    let out = Command::new("git")
        .args(["show", "--numstat", "--no-renames", "--format="])
        .arg(hash)
        .output()
        .expect("git show runs");
    let out = String::from_utf8_lossy(&out.stdout);

    let mut files = Vec::new();
    for line in out.lines() {
        let mut parts = line.split('\t');
        let (Some(add), Some(del), Some(path)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if excluded(path) {
            continue;
        }
        let lines = if add == "-" || del == "-" {
            0
        } else {
            add.parse().unwrap_or(0) + del.parse().unwrap_or(0)
        };
        files.push((path.to_string(), lines));
    }
    files
}

fn excluded(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.starts_with("docs/")
        || path.starts_with("scratch/")
        || matches!(name, "RESULTS.md" | "PLAN.md" | "AGENTS.md" | "README.md" | "Cargo.lock")
        || name.ends_with(".log")
}

fn write_min(lines: u64) -> f64 {
    if lines < 40 {
        1.2
    } else if lines < 150 {
        3.5
    } else if lines < 400 {
        5.3
    } else {
        9.0
    }
}