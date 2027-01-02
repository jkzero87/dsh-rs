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

/// The default home of `go`, without `--home`: `$HOME/dsh-pair-home` when it
/// holds a clone `a` whose git origin (`git -C <home>/a remote get-url origin`)
/// is the repo — the copies are clones of the local folder, so their origin is
/// that path, never the GitHub address of the repo — and the origin equals the
/// canonical full path of `repo`; else
/// `$HOME/dsh-pair-homes/<repo-dir-name>-<16 hex of the FNV-1a 64 hash of the
/// canonical repo path>`. Err when HOME is missing or the repo has no
/// canonical path.
pub fn default_go_home(home_env: Option<String>, repo: &Path) -> Result<PathBuf, String> {
    let home = match home_env {
        Some(home) if !home.trim().is_empty() => PathBuf::from(home),
        _ => return Err("HOME is missing: the default home is $HOME/dsh-pair-home".to_string()),
    };
    let candidate = home.join("dsh-pair-home");
    let a = candidate.join("a");
    if a.exists() {
        let origin = std::process::Command::new("git")
            .args(["-C"])
            .arg(&a)
            .args(["remote", "get-url", "origin"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string());
        if let Some(origin) = origin
            && origin_is_repo(&origin, repo)
        {
            return Ok(candidate);
        }
    }
    let canonical = std::fs::canonicalize(repo)
        .map_err(|e| format!("cannot make {} canonical: {e}", repo.display()))?;
    let name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".to_string());
    Ok(home.join("dsh-pair-homes").join(format!("{name}-{}", fnv1a64(&canonical))))
}

/// True when the git origin of a clone of `repo` is that repo: the origin is
/// the canonical full path of `repo`, or a path that canonicalizes to it. A
/// GitHub address never equals the local path, so it falls to the hashed home.
fn origin_is_repo(origin: &str, repo: &Path) -> bool {
    let canonical = match std::fs::canonicalize(repo) {
        Ok(canonical) => canonical,
        Err(_) => return false,
    };
    if origin == canonical.to_string_lossy().as_ref() {
        return true;
    }
    let path = Path::new(origin);
    std::fs::canonicalize(path).is_ok_and(|origin| origin == canonical)
}

/// The FNV-1a 64-bit hash of the canonical path's bytes, hex encoded, as the
/// snapshot git dirs name themselves: deterministic across runs and processes.
fn fnv1a64(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in text.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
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

/// One check of `.dsh-pair.json`: the command, as a --check value would be,
/// and the paths of the change that decide when a join runs it. A check
/// given as a string, and an object with no paths, have none: they always
/// run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCheck {
    /// The check command.
    pub run: String,
    /// Repo-relative paths: a join runs this check only when a file the join
    /// changes is the path itself or is inside it ("app/" matches
    /// "app/src/main.rs", not "apple.txt"). Empty: it always runs.
    pub paths: Vec<String>,
}

/// The parsed `.dsh-pair.json` of the repo root `repo`, None when the file
/// is missing. A file that exists but cannot be read or parsed is an Err
/// naming the file path.
fn read_config(repo: &Path) -> Result<Option<serde_json::Value>, String> {
    let path = repo.join(".dsh-pair.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// One list of `.dsh-pair.json` — "checks" and "after" read it with this
/// same code: a string is an entry that always runs, an object {"run":
/// COMMAND, "paths": [PATH]} carries its paths, and a missing list is an
/// empty one. Every Err names the file path.
fn read_list(
    value: &serde_json::Value,
    key: &str,
    path: &Path,
) -> Result<Vec<FileCheck>, String> {
    match value.get(key) {
        None => Ok(Vec::new()),
        Some(serde_json::Value::Array(items)) => {
            let mut entries = Vec::new();
            for item in items {
                match item {
                    serde_json::Value::String(command) => entries.push(FileCheck {
                        run: command.clone(),
                        paths: Vec::new(),
                    }),
                    serde_json::Value::Object(_) => {
                        let run = match item.get("run") {
                            Some(serde_json::Value::String(run)) => run.clone(),
                            _ => {
                                return Err(format!(
                                    "{}: a {key} object needs a run string",
                                    path.display()
                                ));
                            }
                        };
                        let paths = match item.get("paths") {
                            None => Vec::new(),
                            Some(serde_json::Value::Array(items)) => {
                                let mut paths = Vec::new();
                                for p in items {
                                    match p.as_str() {
                                        Some(p) => paths.push(p.to_string()),
                                        None => {
                                            return Err(format!(
                                                "{}: a {key} path is not a string",
                                                path.display()
                                            ));
                                        }
                                    }
                                }
                                paths
                            }
                            Some(_) => {
                                return Err(format!(
                                    "{}: a {key} paths is not a list",
                                    path.display()
                                ));
                            }
                        };
                        entries.push(FileCheck { run, paths });
                    }
                    _ => {
                        return Err(format!(
                            "{}: a {key} entry is not a string or an object",
                            path.display()
                        ));
                    }
                }
            }
            Ok(entries)
        }
        Some(_) => Err(format!("{}: {key} is not a list", path.display())),
    }
}

/// The checks of `.dsh-pair.json` in the repo root `repo`: the checks — read
/// with [`read_list`], the same code as the "after" list — and the limit_min
/// that replaces the default 60 only when --limit-min is not given, None when
/// the file has none; and the "ahead" switch: absent or false is off, true is
/// on, anything else is an Err. A missing file means no checks, no limit and
/// the switch off. A file that exists but cannot be read or parsed is an Err
/// naming the file path.
pub fn read_checks(repo: &Path) -> Result<(Vec<FileCheck>, Option<u64>, bool), String> {
    let path = repo.join(".dsh-pair.json");
    let value = match read_config(repo)? {
        Some(value) => value,
        None => return Ok((Vec::new(), None, false)),
    };
    let checks = read_list(&value, "checks", &path)?;
    let limit_min = match value.get("limit_min") {
        None => None,
        Some(value) => match value.as_u64() {
            Some(limit) => Some(limit),
            None => return Err(format!("{}: limit_min is not a number", path.display())),
        },
    };
    let ahead = match value.get("ahead") {
        None => false,
        Some(value) => match value.as_bool() {
            Some(true) => true,
            Some(false) => false,
            None => return Err(format!("{}: ahead is not true or false", path.display())),
        },
    };
    Ok((checks, limit_min, ahead))
}

/// The "early" switch of `.dsh-pair.json` in the repo root `repo`, read next
/// to "ahead" with the same rules: absent or false is off, true is on,
/// anything else is an Err. A missing file means the switch off. A file that
/// exists but cannot be read or parsed is an Err naming the file path.
pub fn read_early(repo: &Path) -> Result<bool, String> {
    let path = repo.join(".dsh-pair.json");
    let value = match read_config(repo)? {
        Some(value) => value,
        None => return Ok(false),
    };
    match value.get("early") {
        None => Ok(false),
        Some(value) => match value.as_bool() {
            Some(true) => Ok(true),
            Some(false) => Ok(false),
            None => Err(format!("{}: early is not true or false", path.display())),
        },
    }
}

/// The "after" list of `.dsh-pair.json` in the repo root `repo`, read with
/// the same [`read_list`] code as the "checks" list: the commands a `go` run
/// that joined every task and stopped nothing runs in the original repo at
/// its end. A missing file or list is an empty one; a file that cannot be
/// read or parsed is an Err naming the file path.
pub fn read_after(repo: &Path) -> Result<Vec<FileCheck>, String> {
    let path = repo.join(".dsh-pair.json");
    let value = match read_config(repo)? {
        Some(value) => value,
        None => return Ok(Vec::new()),
    };
    read_list(&value, "after", &path)
}