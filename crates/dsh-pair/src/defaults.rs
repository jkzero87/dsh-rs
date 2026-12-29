//! defaults — the defaults of `plan` and `run`, and the checks file of a
//! repo, as pure functions: each takes its input (the env value, the exe
//! path, the repo path) as a parameter, so no test ever reads $HOME or
//! ~/dsh-pair-home. The callers turn a `current_exe` or `current_dir`
//! failure into an Err naming it.

use std::path::{Path, PathBuf};

/// The default home: $HOME/dsh-pair-home. `home_env` is the value of $HOME,
/// None when it is missing or empty; an Err names it.
pub fn default_home(home_env: Option<String>) -> Result<PathBuf, String> {
    match home_env {
        Some(home) if !home.trim().is_empty() => Ok(PathBuf::from(home).join("dsh-pair-home")),
        _ => Err("HOME is missing: the default home is $HOME/dsh-pair-home".to_string()),
    }
}

/// The default agent-bin: the file dsh-rs in the directory of the running
/// program, `exe`.
pub fn default_agent_bin(exe: &Path) -> PathBuf {
    exe.parent()
        .unwrap_or(Path::new("."))
        .join("dsh-rs")
}

/// The default repo: the current folder, `current`.
pub fn default_repo(current: &Path) -> PathBuf {
    current.to_path_buf()
}

/// The default plan file, of `plan --out` and of the positional PLAN of
/// `run`: plan.json in the home.
pub fn default_plan_out(home: &Path) -> PathBuf {
    home.join("plan.json")
}

/// The default URL of `plan --url` and of `run --url-a`.
pub const DEFAULT_URL: &str = "http://127.0.0.1:8094/v1";

/// The default URL of `run --url-a`.
pub const DEFAULT_URL_A: &str = "http://127.0.0.1:8094/v1";

/// The default URL of `run --url-b`.
pub const DEFAULT_URL_B: &str = "http://127.0.0.1:8095/v1";

/// The default limit of the checks, minutes: `run --limit-min` when it is
/// not given and the checks file has no limit_min.
pub const DEFAULT_LIMIT_MIN: u64 = 60;

/// The checks of `.dsh-pair.json` in the repo root `repo`: the checks,
/// exactly as --check values would be, and the limit_min that replaces the
/// default 60 only when --limit-min is not given, None when the file has
/// none. A missing file means no checks and no limit. A file that exists
/// but cannot be read or parsed is an Err naming the file path.
pub fn read_checks(repo: &Path) -> Result<(Vec<String>, Option<u64>), String> {
    let path = repo.join(".dsh-pair.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), None)),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut checks = Vec::new();
    match value.get("checks") {
        None => {}
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                match item.as_str() {
                    Some(command) => checks.push(command.to_string()),
                    None => {
                        return Err(format!("{}: a check is not a string", path.display()));
                    }
                }
            }
        }
        Some(_) => return Err(format!("{}: checks is not a list", path.display())),
    }
    let limit_min = match value.get("limit_min") {
        None => None,
        Some(value) => match value.as_u64() {
            Some(limit) => Some(limit),
            None => return Err(format!("{}: limit_min is not a number", path.display())),
        },
    };
    Ok((checks, limit_min))
}