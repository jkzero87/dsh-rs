//! The file and process side of the Two agents screen (Juan 2026-12-29):
//! read the pair home's texts into a [`pair_run::Phase`], start
//! `dsh-pair plan` and `dsh-pair run` in a session of their own, discard a
//! plan and stop a run by its process group. The pure data is
//! [`pair_run`]'s — this file only touches files and processes. Every
//! function takes the home folder as a parameter, so tests pass a temp
//! folder and never touch ~/dsh-pair-home; the argv builders are pure.
//!
//! The children are spawned with `process_group(0)` — a session of their
//! own, so closing Rustia does not stop them — and the finished child is
//! reaped by a thread, so it never stays as a zombie that looks alive.
//! That thread also sends the decision for the caller — whether the child
//! ended without writing the file the phase reads — through the receiver
//! [`spawn`] returns, so the app sees the child end.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver};
use std::time::SystemTime;

use super::pair_run::{self, Phase};

/// The argv of `dsh-pair plan --repo REPO GOAL`. Pure: the home is not in
/// the argv — the child's HOME env is set to the parent of the pair home,
/// so the child's own default $HOME/dsh-pair-home is this home in
/// production and the temp home in tests.
pub fn plan_argv(bin: &Path, repo: &Path, goal: &str) -> Vec<String> {
    vec![
        bin.to_string_lossy().into_owned(),
        "plan".to_string(),
        "--repo".to_string(),
        repo.to_string_lossy().into_owned(),
        goal.to_string(),
    ]
}

/// The argv of `dsh-pair run --repo REPO`. Pure, like [`plan_argv`].
pub fn run_argv(bin: &Path, repo: &Path) -> Vec<String> {
    vec![
        bin.to_string_lossy().into_owned(),
        "run".to_string(),
        "--repo".to_string(),
        repo.to_string_lossy().into_owned(),
    ]
}

/// The phase of the home: read run.json, events.jsonl, planning.json,
/// plan.json, result.json and run.log — any may be missing — and hand them
/// to [`pair_run::phase`], with "whether the pid is alive" from /proc.
pub fn read_phase(home: &Path) -> Phase {
    let read = |name: &str| std::fs::read_to_string(home.join(name)).ok();
    pair_run::phase(
        read("run.json").as_deref(),
        read("events.jsonl").as_deref(),
        read("planning.json").as_deref(),
        read("plan.json").as_deref(),
        read("result.json").as_deref(),
        read("run.log").as_deref(),
        pid_alive,
    )
}

/// Whether a pid is alive: on Linux /proc carries a folder per process.
fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Start `dsh-pair plan --repo REPO GOAL` in a session of its own: the
/// child gets none of stdout and stderr. A spawn failure (no binary) is
/// one error line, as `Err`. The receiver fires when the child exits and
/// carries the decision: `true` when planning.json was not written since
/// before the spawn (missing or unchanged mtime), `false` when it is
/// newer.
pub fn start_plan(bin: &Path, home: &Path, repo: &Path, goal: &str) -> Result<Receiver<bool>, String> {
    spawn(
        bin,
        home,
        plan_argv(bin, repo, goal),
        None,
        home.join("planning.json"),
    )
}

/// Start `dsh-pair run --repo REPO` in a session of its own: the child's
/// stdout and stderr go to home/run.log, truncated at every Start. A
/// spawn failure (no binary) is one error line, as `Err`. The receiver
/// fires when the child exits and carries the decision: `true` when
/// run.json was not written since before the spawn (missing or unchanged
/// mtime), `false` when it is newer.
pub fn start_run(bin: &Path, home: &Path, repo: &Path) -> Result<Receiver<bool>, String> {
    spawn(
        bin,
        home,
        run_argv(bin, repo),
        Some(home.join("run.log")),
        home.join("run.json"),
    )
}

/// Spawn one dsh-pair command: its own process group (`process_group(0)`),
/// so closing Rustia does not stop it; HOME set to the parent of the pair
/// home, so the child's own default $HOME/dsh-pair-home is this home.
/// `log` is the file the child's stdout and stderr go to, truncated —
/// none for the plan. `watch` is the file the phase reads after the
/// command — run.json for run, planning.json for plan. The finished child
/// is reaped by a thread, so it never stays as a zombie that looks
/// alive; that thread sends the decision — `true` when `watch` was not
/// written since before the spawn (missing or unchanged mtime, read with
/// [`std::fs::metadata`] before spawning and after the exit), `false`
/// when it is newer — through the returned receiver.
fn spawn(
    bin: &Path,
    home: &Path,
    argv: Vec<String>,
    log: Option<std::path::PathBuf>,
    watch: std::path::PathBuf,
) -> Result<Receiver<bool>, String> {
    std::fs::create_dir_all(home)
        .map_err(|e| format!("cannot create {}: {e}", home.display()))?;
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    cmd.process_group(0);
    if let Some(parent) = home.parent() {
        cmd.env("HOME", parent);
    }
    match log {
        Some(path) => {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&path)
                .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
            let err = file
                .try_clone()
                .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
            cmd.stdout(Stdio::from(file)).stderr(Stdio::from(err));
        }
        None => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    let before = mtime_of(&watch);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", bin.display()))?;
    let (tx, rx) = mpsc::channel();
    // Reap the finished child so it does not stay as a zombie, and send
    // the decision: whether `watch` was written since before the spawn.
    std::thread::spawn(move || {
        let _ = child.wait();
        let after = mtime_of(&watch);
        let _ = tx.send(!written_since(before, after));
    });
    Ok(rx)
}

/// The modification time of a file: `None` when it cannot be read —
/// missing or no access.
fn mtime_of(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Whether the file was written since `before`: missing before and there
/// now, or a newer mtime. A file missing after the exit was not written;
/// an equal mtime is unchanged.
fn written_since(before: Option<SystemTime>, after: Option<SystemTime>) -> bool {
    match (before, after) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(before), Some(after)) => after > before,
    }
}

/// Discard a plan: remove plan.json and planning.json from the home. A
/// file that is not there is already discarded — only a real error is one.
pub fn discard(home: &Path) -> Result<(), String> {
    for name in ["plan.json", "planning.json"] {
        let path = home.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!("cannot remove {}: {e}", path.display()));
            }
        }
    }
    Ok(())
}

/// Whether a pid is a dsh-pair process: /proc/PID/comm trimmed is
/// "dsh-pair". Any other comm, or no comm file, is false.
pub fn pid_is_pair(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        Ok(comm) => comm.trim() == "dsh-pair",
        Err(_) => false,
    }
}

/// Stop the run: read the pid from run.json, and send SIGTERM to its
/// process group (`kill -TERM -- -PID`) only when the trimmed comm of the
/// pid is "dsh-pair"; any other comm, or no comm file, sends nothing —
/// `Ok(false)`. `Ok(true)` says the group kill was sent and succeeded.
pub fn stop(home: &Path) -> Result<bool, String> {
    let text = std::fs::read_to_string(home.join("run.json"))
        .map_err(|e| format!("cannot read run.json: {e}"))?;
    let run = pair_run::parse_run_json(&text)
        .ok_or_else(|| "run.json does not parse".to_string())?;
    if !pid_is_pair(run.pid) {
        return Ok(false);
    }
    let status = std::process::Command::new("kill")
        .args(["-TERM", "--", &format!("-{}", run.pid)])
        .status()
        .map_err(|e| format!("cannot kill {}: {e}", run.pid))?;
    Ok(status.success())
}