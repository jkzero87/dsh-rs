//! The tasks of a git range, shared by the history examples: the commits of
//! the range, in order, with the files they keep after the filter and the
//! lines each keeps.

use std::path::Path;
use std::process::Command;

pub const DEFAULT_RANGE: &str = "6caccf1^..ef0e9d4";

/// One commit of the range, with the files it keeps after the filter.
pub struct Commit {
    /// The commit hash; pair_history and history_waits read it, history
    /// does not.
    #[allow(dead_code)]
    pub hash: String,
    pub subject: String,
    pub files: Vec<String>,
    pub lines: u64,
}

/// The commits of the range in order, with the files they keep after the
/// filter and the lines each keeps. `repo` is where git runs.
pub fn commits(range: &str, repo: &Path) -> Vec<Commit> {
    let log = Command::new("git")
        .args(["log", "--reverse", "--no-merges", "--format=%H\x1f%s"])
        .arg(range)
        .current_dir(repo)
        .output()
        .expect("git log runs");
    let log = String::from_utf8_lossy(&log.stdout);

    let mut commits = Vec::new();
    for line in log.lines() {
        let (hash, subject) = line.split_once('\x1f').expect("git log has subject");
        let files = numstat(hash, repo);
        if !files.is_empty() {
            let lines: u64 = files.iter().map(|f| f.1).sum();
            commits.push(Commit {
                hash: hash.to_string(),
                subject: subject.to_string(),
                files: files.into_iter().map(|f| f.0).collect(),
                lines,
            });
        }
    }
    commits
}

/// The files a commit touches, with the lines added plus deleted; binary
/// files count 0. Results, plans, guides, readmes, lockfiles, logs and the
/// docs and scratch folders are left out.
fn numstat(hash: &str, repo: &Path) -> Vec<(String, u64)> {
    let out = Command::new("git")
        .args(["show", "--numstat", "--no-renames", "--format="])
        .arg(hash)
        .current_dir(repo)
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

/// True when the path is left out of the tasks.
fn excluded(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.starts_with("docs/")
        || path.starts_with("scratch/")
        || matches!(
            name,
            "RESULTS.md" | "PLAN.md" | "AGENTS.md" | "README.md" | "Cargo.lock"
        )
        || name.ends_with(".log")
}