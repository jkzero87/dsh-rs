//! Sandboxed one-command execution for dsh-rs, without a runner process.
//!
//! One command runs inside a transient user scope created by `systemd-run`,
//! which starts `bwrap` with dsh's file-effect profile. The rules mirrored
//! here come from the DeepSeek Harness sources:
//!
//! - scope launch flags: `packages/subprocess/subprocess-local/src/linux-scope.ts`
//!   (`scopeArgs`, lines 546-564; `--expand-environment=no`, line 58; unit stem,
//!   lines 97-99; scope kill, lines 321-327).
//! - bwrap profile: `packages/util/bwrap/src/index.ts` (`bwrapProfileArgs`,
//!   lines 37-44).
//! - environment scrub: `packages/subprocess/subprocess/src/index.ts`
//!   (`SENSITIVE_ENV_PATTERN`, line 54; `scrubbedParentEnv`, lines 73-86;
//!   `DSH_ENV_PREFIX` in `types.ts`, line 13) plus the terminal overrides in
//!   `packages/shell/bash-local/src/index.ts` (`ENV_OVERRIDES`, lines 27-32).
//!
//! Linux only: the scope, `bwrap` and the user manager are Linux facilities.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Everything needed to run one command inside the sandbox.
pub struct ExecSpec {
    /// The shell command passed to `bash -c` as one argv element.
    pub command: String,
    /// Working directory for the target (`bwrap --chdir`).
    pub cwd: PathBuf,
    /// Extra directories the target may write to (`bwrap --bind R R` each).
    pub writable_roots: Vec<PathBuf>,
    /// Environment given to the target, passed through the spawn environment
    /// (never on argv: other processes read /proc/<pid>/cmdline).
    pub env: Vec<(String, String)>,
    /// Wall-clock budget before the scope is killed (SIGTERM, then SIGKILL).
    pub timeout: Duration,
    /// False runs the command without the bwrap profile (dsh's
    /// `danger-full-access`): the systemd scope, the timeout and the output
    /// capture still apply, only the confinement is lifted.
    pub confined: bool,
}

/// dsh's credential scrub: names matching `/KEY|PASSWORD|SECRET|TOKEN/i`
/// (case-insensitive) and names in the `DSH_` namespace are dropped
/// (subprocess/src/index.ts:54,73-86; types.ts:13).
fn scrubbed(name: &str) -> bool {
    let upper = name.to_uppercase();
    upper.contains("KEY")
        || upper.contains("PASSWORD")
        || upper.contains("SECRET")
        || upper.contains("TOKEN")
        || upper.starts_with("DSH_")
}

/// The canonical target environment: the parent environment minus
/// credential-shaped names and minus every `DSH_*` name, plus dsh's
/// model-friendly terminal overrides (`NO_COLOR=1`, `TERM=dumb`, `PAGER=cat`,
/// `GIT_PAGER=cat`), sorted by name. Pure.
pub fn target_env(parent: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    const OVERRIDES: [(&str, &str); 4] = [
        ("GIT_PAGER", "cat"),
        ("NO_COLOR", "1"),
        ("PAGER", "cat"),
        ("TERM", "dumb"),
    ];
    let mut env: Vec<(String, String)> = Vec::new();
    for (name, value) in parent {
        if scrubbed(&name) {
            continue;
        }
        env.push((name, value));
    }
    for (name, value) in OVERRIDES {
        match env.iter_mut().find(|(existing, _)| existing == name) {
            Some(slot) => slot.1 = value.to_string(),
            None => env.push((name.to_string(), value.to_string())),
        }
    }
    env.sort_by(|a, b| a.0.cmp(&b.0));
    env
}

/// The full argv for one scoped launch, in dsh's order: the `systemd-run`
/// scope flags (systemd here is 259, so `--expand-environment=no` is always
/// passed), then `bwrap` with the read-only profile plus one `--bind R R` per
/// writable root, the working directory, and finally `bash -c <command>`. The
/// target environment is not on argv; `run` passes it through the spawn
/// environment instead. An unconfined spec (`confined: false`, dsh's
/// `danger-full-access`) keeps the scope and drops `bwrap` entirely. Pure.
pub fn build_argv(spec: &ExecSpec, unit: &str) -> Vec<String> {
    let mut argv: Vec<String> = vec![
        "systemd-run".to_string(),
        "--user".to_string(),
        "--scope".to_string(),
        "--quiet".to_string(),
        "--collect".to_string(),
        "--expand-environment=no".to_string(),
        format!("--unit={unit}"),
        "--".to_string(),
    ];
    if !spec.confined {
        // danger-full-access: the scope and the timeout stay, the bwrap
        // profile is what the escalation lifted.
        argv.push("bash".to_string());
        argv.push("-c".to_string());
        argv.push(spec.command.clone());
        return argv;
    }
    argv.extend([
        "bwrap".to_string(),
        "--ro-bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--unshare-pid".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
        "--die-with-parent".to_string(),
        "--tmpfs".to_string(),
        "/tmp".to_string(),
    ]);
    for root in &spec.writable_roots {
        let root = root.to_string_lossy().into_owned();
        argv.push("--bind".to_string());
        argv.push(root.clone());
        argv.push(root);
    }
    argv.push("--chdir".to_string());
    argv.push(spec.cwd.to_string_lossy().into_owned());
    argv.push("--".to_string());
    argv.push("bash".to_string());
    argv.push("-c".to_string());
    argv.push(spec.command.clone());
    argv
}

/// The settled outcome of one run.
pub struct ExecResult {
    /// Exit code, or `None` when the target died from a signal.
    pub exit_code: Option<i32>,
    /// Terminating signal, or `None` when it exited normally.
    pub signal: Option<i32>,
    /// Captured stdout, bounded by [`Captured`].
    pub stdout: Captured,
    /// Captured stderr, bounded by [`Captured`].
    pub stderr: Captured,
    /// True when the timeout fired and the scope was killed.
    pub timed_out: bool,
    /// True when the interrupt flag fired and the scope was killed (piece 10
    /// step 1): the command did not run to its timeout or completion. Always
    /// false for [`run`], which takes no interrupt flag.
    pub interrupted: bool,
}

/// The scope kill dsh uses: `systemctl --user kill --kill-who=all
/// --signal=<sig> <unit>.scope` (linux-scope.ts:62,321-327). The systemctl
/// call is capped at dsh's 5 s (`SYSTEMCTL_TIMEOUT_MS`, line 55); failures are
/// ignored because the caller escalates to SIGKILL either way.
/// Kill the scope: all processes in its cgroup get the signal, so the
/// payload dies with the scope. Mirrors dsh's scope kill (linux-scope.ts
/// lines 321-327: `systemctl --user kill --kill-who=all <unit>.scope`).
/// Reports whether the signal was delivered: `systemctl` completing with a
/// successful status. A failure means the caller must not treat the signal
/// as sent: right after the spawn the scope may not be loaded yet, or be
/// loaded with an empty cgroup (the payload has not entered it), and the
/// signal reaches nobody either way.
fn kill_scope(unit: &str, signal: &str) -> bool {
    let target = format!("{unit}.scope");
    let Ok(mut systemctl) = Command::new("systemctl")
        .args([
            "--user",
            "kill",
            "--kill-who=all",
            &format!("--signal={signal}"),
            &target,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match systemctl.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {}
            Err(_) => {
                let _ = systemctl.kill();
                let _ = systemctl.wait();
                return false;
            }
        }
        if Instant::now() >= deadline {
            let _ = systemctl.kill();
            let _ = systemctl.wait();
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The scope kill, retried every 50 ms while systemctl cannot deliver the
/// signal and the child is still alive, for up to 2 s: right after the
/// spawn the scope may not be loaded yet, and the signal must not be lost
/// because the kill arrived a moment too early. `alive` tells whether the
/// child is still running.
fn kill_scope_retried(unit: &str, signal: &str, alive: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if !alive() {
            return;
        }
        if kill_scope(unit, signal) {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Deliver one signal to a background job without losing it: the scope kill,
/// retried every 50 ms while systemctl cannot deliver it and the child is
/// still alive (up to 2 s), then the signal to the child pid itself. The
/// scope kill alone is not enough: right after the spawn systemctl can
/// accept a kill into a scope that is still empty — the payload has not
/// entered the cgroup yet — and the signal is lost (dsh signals its direct
/// process while the scope establishment is pending, linux-scope.ts
/// `signal`). Never signals a child that already exited: its pid may belong
/// to another process by now. Returns the status when the child was observed
/// to have exited while the signal was being delivered.
fn signal_job(unit: &str, child: &mut Child, signal: &str) -> Option<ExitStatus> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {}
            Err(_) => return None,
        }
        if kill_scope(unit, signal) {
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // The guarantee: the child itself gets the signal, so a kill right
    // after the spawn is never lost.
    match child.try_wait() {
        Ok(Some(status)) => Some(status),
        Ok(None) => {
            // `kill` takes the signal as `-TERM`, never the bare name.
            let arg = format!("-{signal}");
            let _ = Command::new("kill")
                .args([arg.as_str(), child.id().to_string().as_str()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            None
        }
        Err(_) => None,
    }
}

/// The in-memory cap for one output stream: the last KEEP bytes are kept,
/// and a stream longer than that is truncated.
pub const KEEP: usize = 64_000;
/// How much the reader reads at a time.
const CHUNK: usize = 64 * 1024;
/// Beyond this total, the spill file is deleted and the stream stays
/// truncated with no spill path.
pub const SPILL_MAX: u64 = 64 * 1024 * 1024;

/// One captured output stream: `text` holds the kept bytes (the last KEEP
/// bytes of the stream), `truncated` says the stream was longer than KEEP,
/// and `spill_path` is the file holding the full output when one could be
/// written.
pub struct Captured {
    pub text: String,
    pub truncated: bool,
    pub spill_path: Option<PathBuf>,
}

/// The spill directory: one per process under `std::env::temp_dir()`,
/// mode 0700.
fn spill_dir() -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("dsh-rs-exec-spill-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        dir
    })
    .clone()
}

/// Open a new spill file with `create_new` and mode 0600 in the per-process
/// spill directory.
fn open_spill_file() -> std::io::Result<(fs::File, PathBuf)> {
    use std::os::unix::fs::OpenOptionsExt;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = format!(
        "spill-{}-{}.log",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let path = spill_dir().join(name);
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    Ok((file, path))
}

/// Delete the spill file and forget it: the stream stays truncated with no
/// spill path.
fn end_spill(file: &mut Option<fs::File>, spill_path: &mut Option<PathBuf>) {
    if let Some(path) = spill_path.take() {
        let _ = fs::remove_file(&path);
    }
    *file = None;
}

/// Read one pipe to the end and capture it: the last KEEP bytes stay in
/// memory, the full output is spilled to a file once the total first passes
/// KEEP (and up to SPILL_MAX), and any file error ends the spill without
/// ever stopping the drain.
fn spawn_reader<T>(mut stream: T) -> mpsc::Receiver<Result<Captured, String>>
where
    T: Read + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut keep: Vec<u8> = Vec::new();
        let mut prefix: Vec<u8> = Vec::new();
        let mut total: u64 = 0;
        let mut file: Option<fs::File> = None;
        let mut spill_path: Option<PathBuf> = None;
        let mut spill_dead = false;
        let mut buf = vec![0u8; CHUNK];
        let result = loop {
            match stream.read(&mut buf) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    let data = &buf[..n];
                    total += n as u64;
                    keep.extend_from_slice(data);
                    if keep.len() > 2 * KEEP {
                        let excess = keep.len() - KEEP;
                        keep.drain(..excess);
                    }
                    if spill_dead {
                        continue;
                    }
                    if file.is_none() {
                        // Before the spill opens, keep everything read so the
                        // spill file can hold the full output from the start.
                        prefix.extend_from_slice(data);
                    }
                    if file.is_some() {
                        // Spilling already: write the chunk unless the cap passed.
                        let failed = total > SPILL_MAX
                            || file.as_mut().expect("checked above").write_all(data).is_err();
                        if failed {
                            end_spill(&mut file, &mut spill_path);
                            spill_dead = true;
                        }
                    } else if total > SPILL_MAX {
                        spill_dead = true;
                    } else if total > KEEP as u64 {
                        // First time over the cap: open the file and write
                        // everything read so far (prefix includes this chunk).
                        match open_spill_file() {
                            Ok((mut opened, path)) => {
                                match opened.write_all(&prefix) {
                                    Ok(()) => {
                                        spill_path = Some(path);
                                        file = Some(opened);
                                    }
                                    Err(_) => {
                                        let _ = fs::remove_file(&path);
                                        spill_dead = true;
                                    }
                                }
                            }
                            Err(_) => spill_dead = true,
                        }
                        prefix.clear();
                    }
                }
                Err(error) => break Err(error.to_string()),
            }
        };
        match result {
            Ok(()) => {
                let _ = tx.send(Ok(Captured {
                    text: String::from_utf8_lossy(&keep).into_owned(),
                    truncated: total > KEEP as u64,
                    spill_path,
                }));
            }
            Err(error) => {
                let _ = tx.send(Err(error));
            }
        }
    });
    rx
}

/// A unique transient unit stem: `dsh-rs-exec-<pid>-<epoch nanos>` (dsh's
/// stem shape is `linux-scope.ts:97-99`).
pub fn unit_name() -> Result<String, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("clock: {error}"))?
        .as_nanos();
    Ok(format!("dsh-rs-exec-{}-{nanos}", std::process::id()))
}

/// How often [`run_inner`] checks the interrupt flag while it waits for the
/// command: the same 50 ms slice the live client uses, so an interrupt lands
/// within one slice of a running tool.
const POLL_SLICE: Duration = Duration::from_millis(50);

/// Kill the scope and collect the final status, the shared timeout/interrupt
/// path: SIGTERM and wait up to 3 s, then SIGKILL and wait up to 5 s, then
/// SIGKILL the `systemd-run` process directly and `recv()` the status. Each
/// scope kill is retried while systemctl cannot deliver it and the child is
/// still alive: right after the spawn the scope may not be loaded yet, or be
/// loaded with an empty cgroup, and the signal must not be lost. The direct
/// SIGKILL at the end never touches a child that already exited.
fn kill_and_collect(
    unit: &str,
    pid: u32,
    status_rx: &mpsc::Receiver<Result<ExitStatus, std::io::Error>>,
    child_settled: &AtomicBool,
) -> Result<ExitStatus, String> {
    let alive = || !child_settled.load(Ordering::SeqCst);
    kill_scope_retried(unit, "SIGTERM", alive);
    match status_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(error)) => Err(format!("wait: {error}")),
        Err(_) => {
            kill_scope_retried(unit, "SIGKILL", alive);
            match status_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(status)) => Ok(status),
                Ok(Err(error)) => Err(format!("wait: {error}")),
                Err(_) => {
                    // Never signal a child that already exited: the waiter
                    // has raised the flag and the status is on its way.
                    if alive() {
                        let pid_arg = pid.to_string();
                        let _ = Command::new("kill")
                            .args(["-KILL", pid_arg.as_str()])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                    status_rx
                        .recv()
                        .map_err(|error| format!("wait: {error}"))?
                        .map_err(|error| format!("wait: {error}"))
                }
            }
        }
    }
}

/// Run one command inside the sandbox and collect its outcome. `systemd-run`
/// is spawned with `.env_clear()` plus exactly `spec.env` (which already
/// contains XDG_RUNTIME_DIR and DBUS_SESSION_BUS_ADDRESS, so the user bus is
/// reachable) and `.current_dir(&spec.cwd)`; systemd-run passes that
/// environment on to bwrap and bash. The environment never appears on any
/// command line, because other processes can read argv via
/// /proc/<pid>/cmdline. A waiter thread owns the child, calls `child.wait()`
/// and reports the status on an mpsc channel; the main thread enforces
/// `spec.timeout` with `recv_timeout`. On timeout: kill the scope with
/// SIGTERM and wait up to 3 s, then SIGKILL and wait up to 5 s, then SIGKILL
/// the `systemd-run` process directly and `recv()` the status.
pub fn run(spec: &ExecSpec) -> Result<ExecResult, String> {
    run_inner(spec, None)
}

/// [`run`] with an interrupt flag (piece 10 step 1): while the command runs,
/// the flag is polled in [`POLL_SLICE`] slices. When the flag is set, the
/// scope is killed exactly like a timeout and the result comes back with
/// [`ExecResult::interrupted`] set. Identical to [`run`] when the flag is
/// never set.
pub fn run_interruptible(
    spec: &ExecSpec,
    interrupted: &AtomicBool,
) -> Result<ExecResult, String> {
    run_inner(spec, Some(interrupted))
}

fn run_inner(spec: &ExecSpec, interrupted: Option<&AtomicBool>) -> Result<ExecResult, String> {
    let unit = unit_name()?;
    let argv = build_argv(spec, &unit);
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .env_clear()
        .envs(spec.env.iter().map(|(name, value)| (name, value)))
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("spawn {}: {error}", argv[0]))?;
    let pid = child.id();
    let stdout_rx = spawn_reader(
        child
            .stdout
            .take()
            .ok_or_else(|| "missing stdout pipe".to_string())?,
    );
    let stderr_rx = spawn_reader(
        child
            .stderr
            .take()
            .ok_or_else(|| "missing stderr pipe".to_string())?,
    );
    let (status_tx, status_rx) = mpsc::channel();
    // The kill paths must know the child is still alive without taking the
    // status out of the channel: the waiter raises this flag right before it
    // sends the status.
    let child_settled = Arc::new(AtomicBool::new(false));
    let settled = Arc::clone(&child_settled);
    std::thread::spawn(move || {
        let status = child.wait();
        settled.store(true, Ordering::SeqCst);
        let _ = status_tx.send(status);
    });

    // Wait for the command, polling the interrupt flag in POLL_SLICE slices
    // (piece 10 step 1). Whichever comes first wins: the command's status,
    // the interrupt flag, or the wall-clock timeout. The interrupt and the
    // timeout share the scope kill; a status that already arrived is always
    // preferred, so a command that finishes as the flag is raised completes.
    let start = Instant::now();
    let mut timed_out = false;
    let mut was_interrupted = false;
    let status = loop {
        let elapsed = start.elapsed();
        if elapsed >= spec.timeout {
            timed_out = true;
            break kill_and_collect(&unit, pid, &status_rx, &child_settled)?;
        }
        let wait = POLL_SLICE.min(spec.timeout - elapsed);
        match status_rx.recv_timeout(wait) {
            Ok(Ok(status)) => break status,
            Ok(Err(error)) => return Err(format!("wait: {error}")),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("waiter thread ended without a status".to_string())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(flag) = interrupted
                    && flag.load(Ordering::SeqCst)
                {
                    was_interrupted = true;
                    break kill_and_collect(&unit, pid, &status_rx, &child_settled)?;
                }
            }
        }
    };

    let stdout = match stdout_rx.recv() {
        Ok(Ok(captured)) => captured,
        Ok(Err(error)) => return Err(format!("stdout reader: {error}")),
        Err(error) => return Err(format!("stdout reader: {error}")),
    };
    let stderr = match stderr_rx.recv() {
        Ok(Ok(captured)) => captured,
        Ok(Err(error)) => return Err(format!("stderr reader: {error}")),
        Err(error) => return Err(format!("stderr reader: {error}")),
    };
    Ok(ExecResult {
        exit_code: status.code(),
        signal: signal_of(&status),
        stdout,
        stderr,
        timed_out,
        interrupted: was_interrupted,
    })
}

#[cfg(unix)]
fn signal_of(status: &ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
fn signal_of(_status: &ExitStatus) -> Option<i32> {
    None
}

/// The `(code, signal)` pair of a settled process, as the job registry
/// records it: the exit code, or `None` beside the terminating signal.
pub fn exit_pair(status: &ExitStatus) -> (Option<i32>, Option<i32>) {
    (status.code(), signal_of(status))
}

// ---------------------------------------------------------------------------
// Background commands (piece: background commands)
// ---------------------------------------------------------------------------

/// One stream of a background command: a reader thread drains the pipe into
/// the file at `path` (created lazily on the first byte, mode 0600, capped
/// at SPILL_MAX like the foreground spill — bytes past the cap are dropped
/// and the stream keeps draining). `written` counts the bytes that reached
/// the file, so a reader can take the delta `[cursor, written)`.
struct StreamLog {
    path: PathBuf,
    written: Arc<AtomicU64>,
    done: Arc<AtomicBool>,
}

/// A background command started inside the sandbox with the same argv,
/// environment and profile as [`run`], returned immediately. The caller owns
/// the deadline (dsh: a background job carries none); output is read from the
/// stream files while the command runs, and [`BackgroundCommand::kill`] stops
/// it with dsh's scope kill.
pub struct BackgroundCommand {
    unit: String,
    child: Child,
    stdout: StreamLog,
    stderr: StreamLog,
}

/// Start `spec` as a background command: the scope is spawned and returned
/// without waiting. `spec.timeout` is not used — the caller enforces its own
/// deadline with [`BackgroundCommand::wait_timeout`]. A spawn failure is the
/// same error [`run`] reports.
pub fn spawn_background(spec: &ExecSpec) -> Result<BackgroundCommand, String> {
    let unit = unit_name()?;
    let argv = build_argv(spec, &unit);
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .env_clear()
        .envs(spec.env.iter().map(|(name, value)| (name, value)))
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("spawn {}: {error}", argv[0]))?;
    let stdout = spawn_stream_reader(
        child
            .stdout
            .take()
            .ok_or_else(|| "missing stdout pipe".to_string())?,
        "out",
    );
    let stderr = spawn_stream_reader(
        child
            .stderr
            .take()
            .ok_or_else(|| "missing stderr pipe".to_string())?,
        "err",
    );
    Ok(BackgroundCommand {
        unit,
        child,
        stdout,
        stderr,
    })
}

/// The sequence for background stream files, separate from the foreground
/// spill sequence so the two name spaces never collide.
static JOB_SEQ: AtomicU64 = AtomicU64::new(0);

/// Drain one pipe into its own file: the file is created on the first byte
/// (mode 0600), every byte is written while the total is within SPILL_MAX,
/// and past the cap the stream keeps draining with the bytes dropped — the
/// same cap and drop rule as [`spawn_reader`]'s spill.
fn spawn_stream_reader<T>(mut stream: T, tag: &str) -> StreamLog
where
    T: Read + Send + 'static,
{
    let path = spill_dir().join(format!(
        "spill-{}-{}-{}.log",
        std::process::id(),
        JOB_SEQ.fetch_add(1, Ordering::Relaxed),
        tag
    ));
    let written = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let counter = Arc::clone(&written);
    let finished = Arc::clone(&done);
    let thread_path = path.clone();
    std::thread::spawn(move || {
        let mut file: Option<fs::File> = None;
        let mut total: u64 = 0;
        let mut buf = vec![0u8; CHUNK];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let data = &buf[..n];
                    total += n as u64;
                    if total > SPILL_MAX {
                        // The cap passed: drop the rest, keep draining.
                        continue;
                    }
                    if file.is_none() {
                        match fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .mode(0o600)
                            .open(&thread_path)
                        {
                            Ok(opened) => file = Some(opened),
                            // The file never opens: this stream stays empty.
                            Err(_) => continue,
                        }
                    }
                    let failed = file
                        .as_mut()
                        .expect("opened above")
                        .write_all(data)
                        .is_err();
                    if failed {
                        break;
                    }
                    counter.store(total, Ordering::Relaxed);
                }
                Err(_) => break,
            }
        }
        finished.store(true, Ordering::Relaxed);
    });
    StreamLog {
        path,
        written,
        done,
    }
}

impl BackgroundCommand {
    /// The file one stream is drained into (it may not exist yet: a stream
    /// that never wrote anything never opens its file).
    pub fn stdout_path(&self) -> &Path {
        &self.stdout.path
    }

    /// The file stderr is drained into.
    pub fn stderr_path(&self) -> &Path {
        &self.stderr.path
    }

    /// Bytes written to each stream file so far: `(stdout, stderr)`.
    pub fn totals(&self) -> (u64, u64) {
        (
            self.stdout.written.load(Ordering::Relaxed),
            self.stderr.written.load(Ordering::Relaxed),
        )
    }

    /// True when a stream's reader reached the end of its pipe.
    pub fn streams_done(&self) -> (bool, bool) {
        (
            self.stdout.done.load(Ordering::Relaxed),
            self.stderr.done.load(Ordering::Relaxed),
        )
    }

    /// The bytes `[from, to)` of one stream (clamped to what the file holds;
    /// an empty range or a stream that never opened its file reads as empty).
    pub fn read_stream(&self, stderr: bool, from: u64, to: u64) -> std::io::Result<Vec<u8>> {
        let log = if stderr { &self.stderr } else { &self.stdout };
        let end = to.min(log.written.load(Ordering::Relaxed));
        if from >= end {
            return Ok(Vec::new());
        }
        let mut file = match fs::File::open(&log.path) {
            Ok(file) => file,
            Err(_) => return Ok(Vec::new()),
        };
        file.seek(SeekFrom::Start(from))?;
        let mut buf = vec![0u8; (end - from) as usize];
        let mut filled = 0usize;
        while filled < buf.len() {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        buf.truncate(filled);
        Ok(buf)
    }

    /// One stream as the foreground capture sees it: the last KEEP bytes,
    /// `truncated` when the stream passed KEEP, and the stream file as the
    /// spill path when it was truncated.
    pub fn captured(&self, stderr: bool) -> Captured {
        let log = if stderr { &self.stderr } else { &self.stdout };
        let total = log.written.load(Ordering::Relaxed);
        let bytes = self
            .read_stream(stderr, 0, total)
            .unwrap_or_default();
        let keep_from = bytes.len().saturating_sub(KEEP);
        Captured {
            text: String::from_utf8_lossy(&bytes[keep_from..]).into_owned(),
            truncated: total > KEEP as u64,
            spill_path: if total > KEEP as u64 && log.path.exists() {
                Some(log.path.clone())
            } else {
                None
            },
        }
    }

    /// Non-blocking check: `Some(status)` once the command exited.
    pub fn poll(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Wait up to `dur` for the command: `Some(status)` when it exited inside
    /// the budget, `None` while it still runs. The readers keep draining in
    /// the background either way.
    pub fn wait_timeout(&mut self, dur: Duration) -> Option<ExitStatus> {
        let start = Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {}
                Err(_) => return None,
            }
            if start.elapsed() >= dur {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Block until the command exits and collect its status.
    pub fn finish(&mut self) -> std::io::Result<ExitStatus> {
        self.child.wait()
    }

    /// dsh's job kill: the scope kill with SIGTERM, retried every 50 ms
    /// while systemctl cannot deliver it and the child is alive (up to 2 s),
    /// then the SIGTERM to the child pid itself — a kill right after the
    /// spawn is never lost, and a child that already exited is never
    /// signalled. No wait: the settlement lands when the process is observed
    /// to have died.
    pub fn kill(&mut self) {
        signal_job(&self.unit, &mut self.child, "SIGTERM");
    }

    /// The teardown kill: SIGTERM delivered without being lost (scope kill
    /// retried, then the process itself), up to 3 s, then SIGKILL the same
    /// way and up to 5 s — the same escalation [`kill_and_collect`] uses for
    /// a foreground timeout.
    pub fn kill_escalated(&mut self) -> Option<ExitStatus> {
        if let Some(status) = signal_job(&self.unit, &mut self.child, "SIGTERM") {
            return Some(status);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Some(status) = signal_job(&self.unit, &mut self.child, "SIGKILL") {
            return Some(status);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.child.wait().ok()
    }
}
