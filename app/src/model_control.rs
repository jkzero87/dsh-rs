//! Model control (Juan 2026-12-24): the model's state moves to the text
//! box — from there the model is started and stopped. The model's short
//! name lives here too. Plain [`std::process::Command`] and file polling:
//! no new crates. The state the composer shows lives in `ChatView`
//! (main.rs).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use std::os::unix::process::CommandExt as _;

/// How the model is served (Juan 2026-12-24): the Rust engine-server or
/// Basalt. Both listen at the model's address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    Rust,
    Basalt,
}

impl Engine {
    /// The engine's label as the text box shows it.
    pub fn label(&self) -> &'static str {
        match self {
            Engine::Rust => "Rust engine",
            Engine::Basalt => "Basalt",
        }
    }

    /// The script that brings this engine up: `$HOME/bin/manifiestate_rust`
    /// or `$HOME/bin/manifiestate_qwen4`.
    pub fn script(&self) -> PathBuf {
        home().join(match self {
            Engine::Rust => "bin/manifiestate_rust",
            Engine::Basalt => "bin/manifiestate_qwen4",
        })
    }
}

/// The test hook of the agents change (Juan 2026-12-29): the tests point
/// the scripts at a fake folder, so no real script ever runs. `None`
/// normally, and [`home`] answers then.
static HOME_OVERRIDE: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

/// The home folder, or an empty path when `HOME` is unset. The tests of
/// the agents change point it at a fake folder with [`HomeOverride`].
/// `pub(crate)` since the model list task (Juan 2027-01-01): `model_list`
/// reads it from its own module.
pub(crate) fn home() -> PathBuf {
    if let Ok(guard) = HOME_OVERRIDE.read() {
        if let Some(home) = guard.clone() {
            return home;
        }
    }
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// Point [`home`] at `path` until the guard drops (Juan 2026-12-29). Only
/// the tests construct it, so it is allowed dead in a plain build.
#[allow(dead_code)]
pub(crate) struct HomeOverride;

#[allow(dead_code)]
impl HomeOverride {
    pub(crate) fn set(path: &Path) -> Self {
        *HOME_OVERRIDE
            .write()
            .expect("the home override is not poisoned") = Some(path.to_path_buf());
        HomeOverride
    }
}

impl Drop for HomeOverride {
    fn drop(&mut self) {
        *HOME_OVERRIDE
            .write()
            .expect("the home override is not poisoned") = None;
    }
}

/// The home override is a global (Juan 2026-12-29): the tests that use
/// it hold this lock for their whole body, so one test's fake folder is
/// never overwritten by another's. A spin lock with a dropping guard —
/// the tests hold it across await points, which a `Mutex` guard may not
/// cross. It lives beside [`HomeOverride`] (Juan 2027-01-01) so every
/// test group that overrides the home takes the same lock: the agents
/// change, the close-card, the model-menu and the model list tests.
#[cfg(test)]
static AGENTS_HOME_LOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The agents-change test lock's guard: it releases the lock on drop,
/// even when the test panics.
#[cfg(test)]
pub(crate) struct AgentsHomeLock;

#[cfg(test)]
impl AgentsHomeLock {
    pub(crate) fn acquire() -> Self {
        use std::sync::atomic::Ordering as O;
        while AGENTS_HOME_LOCK
            .compare_exchange(false, true, O::Acquire, O::Relaxed)
            .is_err()
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        AgentsHomeLock
    }
}

#[cfg(test)]
impl Drop for AgentsHomeLock {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering as O;
        AGENTS_HOME_LOCK.store(false, O::Release);
    }
}

/// The log of a start (Juan 2026-12-24): `~/.local/state/dsh-app/
/// model-start.log`, written new each time.
pub fn start_log() -> PathBuf {
    home().join(".local/state/dsh-app/model-start.log")
}

/// The script that stops the model (Juan 2026-12-24): `$HOME/bin/chao`.
pub fn chao_script() -> PathBuf {
    home().join("bin/chao")
}

/// The script that starts one engine per card (Juan 2026-12-29):
/// `manifiestate_two`, beside the real file `$HOME/bin/manifiestate_rust`
/// links to — `~/bin` carries the link, not the script. When the link is
/// missing, `~/bin` itself.
pub fn two_script() -> PathBuf {
    let link = home().join("bin/manifiestate_rust");
    let real = std::fs::read_link(&link).unwrap_or_else(|_| link.clone());
    let real = if real.is_absolute() {
        real
    } else {
        link
            .parent()
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(real)
    };
    real
        .parent()
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("manifiestate_two")
}

/// The line that says the server is up: a log line that begins with it.
const READY_PREFIX: &str = "Qwen4 ready on";
/// The poll period while a start is under way (Juan 2026-12-24).
const POLL: Duration = Duration::from_millis(500);
/// The limit of a start: 11 minutes, then the script's group ends.
pub const START_LIMIT: Duration = Duration::from_secs(11 * 60);
/// The limit of a stop: 2 minutes.
const STOP_LIMIT: Duration = Duration::from_secs(2 * 60);

/// How a start script's success is told (Juan 2026-12-29): the log's ready
/// line — a line that begins with [`READY_PREFIX`] — as today, or the
/// script's own exit 0: `manifiestate_two` prints a ready line per engine
/// and exits 0 only when both are up, so for it the first ready line is not
/// success.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ready {
    Line,
    ExitZero,
}

/// Start the model with `script` (Juan 2026-12-24), blocking — it runs on
/// the background executor, never on the main thread. The script runs with
/// its stdin closed, its stdout and stderr to `log` — written new — in
/// `env`, and in its own process group. The log is looked at every
/// [`POLL`]:
///
/// - with [`Ready::Line`], a line that begins with [`READY_PREFIX`] means
///   the server is up: the script's group ends with SIGTERM
///   (`kill -- -PID`) and is reaped — the script only follows the server's
///   log from there, and the server lives in another session and stays;
/// - with [`Ready::ExitZero`], the success is the script's exit 0 — its
///   first ready line is not the success;
/// - the script exits first: the error is the last non-empty line of the
///   log;
/// - [`limit`] passes without the success: the group ends and the timeout
///   is said.
pub fn start(
    script: &Path,
    log: &Path,
    limit: Duration,
    env: &[(&str, &str)],
    ready: Ready,
) -> Result<(), String> {
    // The log's folder comes first: `~/.local/state/dsh-app` may not be
    // there yet.
    if let Some(parent) = log.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // The log is written new each time.
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(log)
        .map_err(|e| format!("cannot open {}: {e}", log.display()))?;
    let err_file = file
        .try_clone()
        .map_err(|e| format!("cannot clone {}: {e}", log.display()))?;

    let mut command = Command::new(script);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(err_file))
        // Its own process group, so the group kill ends the script and
        // nothing but it.
        .process_group(0);
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", script.display()))?;

    let deadline = Instant::now() + limit;
    loop {
        // The whole log each poll: it stays small — the script's own
        // output until the server is up, then the group ends.
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if ready == Ready::Line && text.lines().any(|line| line.starts_with(READY_PREFIX)) {
            end_group(child.id());
            let _ = child.wait();
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            if ready == Ready::ExitZero && status.success() {
                return Ok(());
            }
            let last = text
                .lines()
                .map(str::trim)
                .rfind(|line| !line.is_empty());
            return match last {
                Some(line) => Err(line.to_string()),
                None => Err(format!(
                    "{} left no line behind and exited with {status}",
                    script.display()
                )),
            };
        }
        if Instant::now() >= deadline {
            end_group(child.id());
            let _ = child.wait();
            return Err(format!(
                "the model did not become ready within {}",
                span(limit)
            ));
        }
        std::thread::sleep(POLL);
    }
}

/// Stop the model (Juan 2026-12-24): run `script` — `$HOME/bin/chao` —
/// and wait for it, [`STOP_LIMIT`] at most.
pub fn stop(script: &Path) -> Result<(), String> {
    let mut child = Command::new(script)
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", script.display()))?;
    let deadline = Instant::now() + STOP_LIMIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(e) => return Err(format!("cannot wait for {}: {e}", script.display())),
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{} did not finish within {}",
                script.display(),
                span(STOP_LIMIT)
            ));
        }
        std::thread::sleep(POLL);
    }
}

/// End a process group with SIGTERM (Juan 2026-12-24): the group's
/// negative pid, `kill -- -PID`. The kill goes through the shell
/// (`sh -c 'kill -- -PID'`), because the procps-ng kill Ubuntu ships
/// (4.0.4; upstream issue 354, LP #2166756) cannot take a negative pid:
/// there `kill -- -PID` answers with a usage error and spares the group.
/// The shell's builtin kill takes it; tools/gpu_check.sh ends its
/// starter's group the same way.
fn end_group(pid: u32) {
    let _ = Command::new("sh")
        .arg("-c")
        .arg(format!("kill -- -{pid}"))
        .status();
}

/// A span as whole minutes, else as seconds.
fn span(limit: Duration) -> String {
    let secs = limit.as_secs();
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{} minutes", secs / 60)
    } else {
        format!("{} seconds", secs)
    }
}

/// The model's short name (Juan 2026-12-24): the name up to its second
/// '-': "qwen4-35b-a3b-nvfp4" is "qwen4-35b". A name with fewer than two
/// '-' keeps all of it.
pub fn short_model_name(name: &str) -> String {
    let mut dashes = 0;
    for (index, ch) in name.char_indices() {
        if ch == '-' {
            dashes += 1;
            if dashes == 2 {
                return name[..index].to_string();
            }
        }
    }
    name.to_string()
}

/// The 2026-12-31 task: the short name the model control shows, made from
/// the model file the engine serves (`model_file`): a file starting with
/// "Swift-" is "Swift", one containing "uncensored" is "Libre", and
/// anything else — or no file at all — keeps [`short_model_name`] of the
/// model id.
pub fn file_short_name(model_file: Option<&str>, model: &str) -> String {
    match model_file {
        Some(file) if file.starts_with("Swift-") => "Swift".to_string(),
        Some(file) if file.contains("uncensored") => "Libre".to_string(),
        _ => short_model_name(model),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// A temp folder that removes itself when the test ends, even on
    /// failure.
    struct TempFolder(PathBuf);

    impl TempFolder {
        fn new(path: PathBuf) -> Self {
            TempFolder(path)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TempFolder {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    /// A temporary folder for a fake script, unique per test name: the name
    /// carries the nanoseconds of the clock, so a folder left by an old run
    /// never collides.
    fn temp_dir(name: &str) -> TempFolder {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "dsh-model-control-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("the temporary folder is made");
        TempFolder::new(dir)
    }

    /// A fake script with the exec bit (Juan 2026-12-24).
    fn fake_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("the fake script is written");
        let mut perms = std::fs::metadata(&path)
            .expect("the fake script's metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("the exec bit is set");
        path
    }

    /// The ready script: it prints the ready line and then sleeps 60
    /// seconds (Juan 2026-12-24). It writes its own pid first.
    fn ready_script(dir: &Path) -> PathBuf {
        let pid_file = dir.join("pid");
        fake_script(
            dir,
            "fake-ready.sh",
            &format!(
                "#!/bin/sh\necho $$ > {}\necho \"Qwen4 ready on :8094 (pid 1)\"\nsleep 60\n",
                pid_file.display()
            ),
        )
    }

    /// A start that meets its ready line: Ok in under 5 seconds, and the
    /// script is gone — its group ended, the sleep with it (Juan
    /// 2026-12-24).
    #[test]
    fn start_answers_ok_when_the_server_is_ready() {
        let dir = temp_dir("ready");
        let script = ready_script(&dir);
        let log = dir.join("start.log");
        let began = Instant::now();
        let result = start(&script, &log, Duration::from_secs(30), &[], Ready::Line);
        let elapsed = began.elapsed();
        assert!(
            result.is_ok(),
            "the start must answer Ok, got {result:?}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "the start must answer in under 5 seconds, took {elapsed:?}"
        );
        let pid: u32 = std::fs::read_to_string(dir.join("pid"))
            .expect("the script wrote its pid")
            .trim()
            .parse()
            .expect("the pid is a number");
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "the script (pid {pid}) is still there after the start"
        );
    }

    /// A script that fails with a line: the error is that line (Juan
    /// 2026-12-24).
    #[test]
    fn start_reports_the_last_log_line_when_the_script_exits() {
        let dir = temp_dir("fail");
        let script = fake_script(
            &dir,
            "fake-fail.sh",
            "#!/bin/sh\necho \"port 8094 is already in use\"\nexit 1\n",
        );
        let log = dir.join("start.log");
        let err = start(&script, &log, Duration::from_secs(30), &[], Ready::Line)
            .expect_err("the script exits first: the start must fail");
        assert_eq!(err, "port 8094 is already in use");
    }

    /// The two-agent rule (Juan 2026-12-29): `manifiestate_two` prints a
    /// ready line per engine and exits 0 only when both are up — the first
    /// ready line alone is not success: the start waits for the exit 0.
    #[test]
    fn start_under_the_exit_zero_rule_waits_for_the_scripts_exit() {
        let dir = temp_dir("two-ok");
        let script = fake_script(
            &dir,
            "fake-two.sh",
            "#!/bin/sh\necho \"GPU 0: Qwen4 ready on :8094 (pid 1)\"\nsleep 1\necho \"GPU 1: Qwen4 ready on :8095 (pid 2)\"\nexit 0\n",
        );
        let log = dir.join("start.log");
        let began = Instant::now();
        let result = start(&script, &log, Duration::from_secs(30), &[], Ready::ExitZero);
        let elapsed = began.elapsed();
        assert!(
            result.is_ok(),
            "the exit 0 must answer Ok, got {result:?}"
        );
        assert!(
            elapsed >= Duration::from_secs(1),
            "the first ready line must not be the success, took {elapsed:?}"
        );
    }

    /// A non-zero exit is an error with its last line, as today (Juan
    /// 2026-12-29): the second engine failed to start under the
    /// exit-0 rule.
    #[test]
    fn start_under_the_exit_zero_rule_reports_the_error_line() {
        let dir = temp_dir("two-fail");
        let script = fake_script(
            &dir,
            "fake-two.sh",
            "#!/bin/sh\necho \"GPU 0: Qwen4 ready on :8094 (pid 1)\"\necho \"GPU 1: the engine on :8095 did not start; the one on GPU 0 (:8094) is still running\" >&2\nexit 1\n",
        );
        let log = dir.join("start.log");
        let err = start(&script, &log, Duration::from_secs(30), &[], Ready::ExitZero)
            .expect_err("the script exits 1: the start must fail");
        assert_eq!(
            err,
            "GPU 1: the engine on :8095 did not start; the one on GPU 0 (:8094) is still running"
        );
    }

    /// The 2026-12-31 task: the short names from the model file — "Swift-"
    /// is "Swift", "uncensored" is "Libre", any other file and no field
    /// keep the short name of the model id.
    #[test]
    fn file_short_name_reads_the_model_file() {
        // A Swift- file: "Swift".
        assert_eq!(
            file_short_name(Some("Swift-35B-a3b.gguf"), "qwen4-35b-a3b-nvfp4"),
            "Swift"
        );
        // An uncensored file: "Libre".
        assert_eq!(
            file_short_name(Some("mistral-uncensored-7b.gguf"), "qwen4-35b-a3b-nvfp4"),
            "Libre"
        );
        // Any other file: the short name of the model id.
        assert_eq!(
            file_short_name(Some("qwen4-35b-a3b-nvfp4.gguf"), "qwen4-35b-a3b-nvfp4"),
            "qwen4-35b"
        );
        // No field: the short name of the model id.
        assert_eq!(file_short_name(None, "qwen4-35b-a3b-nvfp4"), "qwen4-35b");
    }
}