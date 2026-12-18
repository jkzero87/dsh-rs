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

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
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
/// environment instead. Pure.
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
    ];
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
    pub stdout: String,
    pub stderr: String,
    /// True when the timeout fired and the scope was killed.
    pub timed_out: bool,
}

/// The scope kill dsh uses: `systemctl --user kill --kill-who=all
/// --signal=<sig> <unit>.scope` (linux-scope.ts:62,321-327). The systemctl
/// call is capped at dsh's 5 s (`SYSTEMCTL_TIMEOUT_MS`, line 55); failures are
/// ignored because the caller escalates to SIGKILL either way.
fn kill_scope(unit: &str, signal: &str) {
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
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match systemctl.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(_) => {
                let _ = systemctl.kill();
                let _ = systemctl.wait();
                return;
            }
        }
        if Instant::now() >= deadline {
            let _ = systemctl.kill();
            let _ = systemctl.wait();
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn spawn_reader<T>(mut stream: T) -> mpsc::Receiver<Result<Vec<u8>, String>>
where
    T: Read + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stream.read_to_end(&mut bytes).map_err(|error| error.to_string());
        let _ = tx.send(result.map(|_| bytes));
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
    std::thread::spawn(move || {
        let _ = status_tx.send(child.wait());
    });

    let mut timed_out = false;
    let status = match status_rx.recv_timeout(spec.timeout) {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => return Err(format!("wait: {error}")),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err("waiter thread ended without a status".to_string())
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            timed_out = true;
            kill_scope(&unit, "SIGTERM");
            match status_rx.recv_timeout(Duration::from_secs(3)) {
                Ok(Ok(status)) => status,
                Ok(Err(error)) => return Err(format!("wait: {error}")),
                Err(_) => {
                    kill_scope(&unit, "SIGKILL");
                    match status_rx.recv_timeout(Duration::from_secs(5)) {
                        Ok(Ok(status)) => status,
                        Ok(Err(error)) => return Err(format!("wait: {error}")),
                        Err(_) => {
                            let pid_arg = pid.to_string();
                            let _ = Command::new("kill")
                                .args(["-KILL", pid_arg.as_str()])
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status();
                            status_rx
                                .recv()
                                .map_err(|error| format!("wait: {error}"))?
                                .map_err(|error| format!("wait: {error}"))?
                        }
                    }
                }
            }
        }
    };

    let stdout = match stdout_rx.recv() {
        Ok(Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(Err(error)) => return Err(format!("stdout reader: {error}")),
        Err(error) => return Err(format!("stdout reader: {error}")),
    };
    let stderr = match stderr_rx.recv() {
        Ok(Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(Err(error)) => return Err(format!("stderr reader: {error}")),
        Err(error) => return Err(format!("stderr reader: {error}")),
    };
    Ok(ExecResult {
        exit_code: status.code(),
        signal: signal_of(&status),
        stdout,
        stderr,
        timed_out,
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
