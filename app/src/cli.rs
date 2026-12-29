use super::notify;

pub(crate) struct Args {
    pub(crate) cwd: String,
    /// True when `--cwd` was given: an explicit folder wins over the last
    /// folder used in a new session (the 2026-12-22 audit).
    pub(crate) cwd_explicit: bool,
    pub(crate) server: Option<String>,
    pub(crate) effort: String,
    /// True when `--effort` was given: the new-session effort then is the
    /// flag's value, else [`DEFAULT_NEW_SESSION_EFFORT`] (piece 10 step 6).
    pub(crate) effort_explicit: bool,
    /// True for `--test-notification`: send one notification through the
    /// app's send path, print notify-send's exit code and stderr, and
    /// exit without opening a window.
    pub(crate) test_notification: bool,
}

pub(crate) fn parse_args() -> Args {
    let mut cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".into());
    let mut cwd_explicit = false;
    let mut server = None;
    let mut effort = "low".to_string();
    let mut effort_explicit = false;
    let mut test_notification = false;
    let mut argv = std::env::args().skip(1);
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--cwd" => {
                if let Some(v) = argv.next() {
                    cwd = resolve_cwd(&v);
                    cwd_explicit = true;
                }
            }
            "--server" => {
                if let Some(v) = argv.next() {
                    server = Some(v);
                }
            }
            "--effort" => {
                if let Some(v) = argv.next() {
                    effort = v;
                    effort_explicit = true;
                }
            }
            "--test-notification" => test_notification = true,
            other => eprintln!("dsh-app: ignoring unknown argument {other}"),
        }
    }
    Args {
        cwd,
        cwd_explicit,
        server,
        effort,
        effort_explicit,
        test_notification,
    }
}

/// `--test-notification`: send one notification through the same send
/// path the app uses ([`notify::send_blocking`] builds the same command
/// [`notify::notify_event`] builds) and exit without opening a window:
/// print notify-send's exit code and stderr. The process exit code is
/// notify-send's, or 1 when it could not be sent.
pub(crate) fn send_test_notification() -> i32 {
    let notification = notify::Notification {
        summary: "Done".to_string(),
        body: Some("dsh-app test notification".to_string()),
        done: true,
    };
    match notify::send_blocking(&notification) {
        Ok(report) => {
            println!(
                "notify-send exit: {}",
                report
                    .exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "-".to_string())
            );
            let stderr = report.stderr.trim();
            println!(
                "stderr: {}",
                if stderr.is_empty() { "-" } else { stderr }
            );
            report.exit_code.unwrap_or(1)
        }
        Err(e) => {
            eprintln!("dsh-app: cannot send: {e}");
            1
        }
    }
}

/// Absolute-ize a --cwd argument against the current directory.
fn resolve_cwd(value: &str) -> String {
    let path = std::path::Path::new(value);
    if path.is_absolute() {
        value.to_string()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .into_owned()
    }
}

/// Where to find the server binary: explicit path, else walk up from the
/// executable's directory for target/release/dsh-rs, then target/debug/dsh-rs
/// (the app lives in app/, the server in the repo root's target/), else PATH.
/// Launched from the desktop menu there is no terminal PATH, so the walk-up
/// from the executable — which does not need PATH — is what finds the
/// engine (the "desktop icon" task checked this).
pub(crate) fn resolve_server(explicit: Option<String>) -> String {
    if let Some(p) = explicit {
        return p;
    }
    let start: std::path::PathBuf = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    match find_server_above(&start) {
        Some(candidate) => candidate.to_string_lossy().into_owned(),
        None => "dsh-rs".to_string(),
    }
}

/// Walk `dir` and its parents for `target/{release,debug}/dsh-rs`; the
/// first hit wins. Pure — it takes the starting directory (the executable's
/// own), so a test can feed it a synthetic tree.
pub(crate) fn find_server_above(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut dir = dir.to_path_buf();
    loop {
        for sub in ["release", "debug"] {
            let candidate = dir.join("target").join(sub).join("dsh-rs");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Where to find dsh-pair, the way [`resolve_server`] finds dsh-rs: walk up
/// from the executable's directory for target/release/dsh-pair, then
/// target/debug/dsh-pair (the app lives in app/, the program in the repo
/// root's target/), first hit wins; else the bare name on PATH. Launched
/// from the desktop menu there is no terminal PATH, so the walk-up from the
/// executable — which does not need PATH — is what finds it.
pub fn resolve_pair() -> std::path::PathBuf {
    let start: std::path::PathBuf = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    find_pair_above(&start).unwrap_or_else(|| std::path::PathBuf::from("dsh-pair"))
}

/// Walk `dir` and its parents for `target/{release,debug}/dsh-pair`; the
/// first hit wins. Pure — it takes the starting directory (the executable's
/// own), so a test can feed it a synthetic tree, like
/// [`find_server_above`] does for the engine.
pub fn find_pair_above(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut dir = dir.to_path_buf();
    loop {
        for sub in ["release", "debug"] {
            let candidate = dir.join("target").join(sub).join("dsh-pair");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        if !dir.pop() {
            return None;
        }
    }
}
