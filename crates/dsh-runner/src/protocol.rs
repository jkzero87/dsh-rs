//! Runner protocol: argv delimiter, launch-request locator, request
//! validation and the V8-style JSON syntax error message (runner-launch.ts
//! parseRunnerTargetArgv, runner-protocol.ts consumeLinuxLaunchRequest).

use serde_json::Value;

use crate::error::StartupError;

pub const RUNNER_ENV: &str = "DSH_SUBPROCESS_RUNNER";
pub const DELIMITER_MESSAGE: &str =
    "subprocess runner requires target argv after a private -- delimiter";
pub const INVALID_REQUEST_MESSAGE: &str =
    "subprocess runner received an invalid Linux launch request";
pub const INVALID_LOCATOR_MESSAGE: &str =
    "subprocess runner received an invalid Linux launch-request locator";
pub const LAUNCH_REQUEST_BASENAME: &str = "launch-request.json";
pub const STARTUP_ERROR_BASENAME: &str = "startup-error.json";

/// parseRunnerTargetArgv (runner-launch.ts:104-109): require argv[0] == "--"
/// and at least one target entry; returns the target argv.
pub fn parse_runner_target_argv(argv: &[String]) -> Option<Vec<String>> {
    if argv.first().map(String::as_str) != Some("--") || argv.len() < 2 {
        return None;
    }
    Some(argv[1..].to_vec())
}

/// node:path.posix.basename for the locator check (trailing slashes stripped;
/// "/" and "///" yield ".").
pub fn posix_basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return ".";
    }
    match trimmed.rfind('/') {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    }
}

/// node:path.posix.dirname for absolute paths (spawn-runner.ts uses dirname of
/// the locator to derive the startup-error sibling).
pub fn posix_dirname(path: &str) -> String {
    let mut end = path.len();
    while end > 1 && path[..end].ends_with('/') {
        end -= 1;
    }
    let trimmed = &path[..end];
    match trimmed.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => trimmed[..i].to_string(),
        None => ".".to_string(),
    }
}

/// Paths derived from one validated absolute locator (runner-protocol.ts
/// linuxLaunchFilesFromLocator: absolute AND basename == launch-request.json).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchFiles {
    pub directory: String,
    pub request_path: String,
    pub startup_error_path: String,
}

pub fn linux_launch_files_from_locator(locator: &str) -> Result<LaunchFiles, ()> {
    if !locator.starts_with('/')
        || posix_basename(locator) != LAUNCH_REQUEST_BASENAME
    {
        return Err(());
    }
    let directory = posix_dirname(locator);
    let startup_error_path = if directory.ends_with('/') {
        format!("{directory}{STARTUP_ERROR_BASENAME}")
    } else {
        format!("{directory}/{STARTUP_ERROR_BASENAME}")
    };
    Ok(LaunchFiles {
        directory,
        request_path: locator.to_string(),
        startup_error_path,
    })
}

pub fn locator_error() -> StartupError {
    StartupError::plain(INVALID_LOCATOR_MESSAGE)
}

/// Validated launch request (LinuxLaunchRequest): cwd, complete env, optional
/// pipeFds and control. consumeLinuxLaunchRequest validation rules, mirrored
/// exactly (runner-protocol.ts:140-158).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidRequest {
    pub cwd: String,
    /// Document order preserved (preserve_order), so envp order is stable.
    pub env: Vec<(String, String)>,
    pub pipe_fds: Vec<i32>,
    pub control_pipe: bool,
}

pub fn validate_request(value: &Value) -> Result<ValidRequest, ()> {
    // isRecord: not null, object, not array.
    let obj = value.as_object().ok_or(())?;
    // hasExactKeys: required {cwd, env}; allowed adds {control, pipeFds}.
    let cwd = obj.get("cwd").and_then(Value::as_str).ok_or(())?;
    let env = obj.get("env").and_then(Value::as_object).ok_or(())?;
    for key in obj.keys() {
        if key != "cwd" && key != "env" && key != "control" && key != "pipeFds" {
            return Err(());
        }
    }
    let mut env_pairs = Vec::with_capacity(env.len());
    for (key, val) in env {
        // isStringRecord: every value must be a string.
        env_pairs.push((key.clone(), val.as_str().ok_or(())?.to_string()));
    }
    let mut pipe_fds = Vec::new();
    if let Some(fds) = obj.get("pipeFds") {
        // isStdioFdList: array of numbers strictly === 0, 1 or 2 (-0.0 == 0).
        let arr = fds.as_array().ok_or(())?;
        for fd in arr {
            let n = fd.as_f64().ok_or(())?;
            if n != 0.0 && n != 1.0 && n != 2.0 {
                return Err(());
            }
            pipe_fds.push(n as i32);
        }
    }
    let control_pipe = match obj.get("control") {
        Some(c) => {
            if c.as_str() != Some("pipe") {
                return Err(());
            }
            true
        }
        None => false,
    };
    Ok(ValidRequest {
        cwd: cwd.to_string(),
        env: env_pairs,
        pipe_fds,
        control_pipe,
    })
}

/// V8-style JSON syntax error message for the consume phase. serde_json gives
/// a 1-based line/column; convert to a byte offset and render V8's
/// `Unexpected token '<c>', "<input>" is not valid JSON` (or the EOF form).
/// Only the oracle's bad-json case must match byte-exactly; other malformed
/// inputs may differ (the contract requires only name "SyntaxError").
pub fn syntax_error_message(input: &str, err: &serde_json::Error) -> String {
    // Input ended before a value completed: V8 says "Unexpected end of JSON
    // input" rather than pointing at a token.
    if err.is_eof() {
        return "Unexpected end of JSON input".to_string();
    }
    match serde_error_offset(input, err) {
        Some(offset) if offset < input.len() => {
            let ch = input[offset..].chars().next().unwrap_or('\u{fffd}');
            format!("Unexpected token '{ch}', \"{input}\" is not valid JSON")
        }
        _ => "Unexpected end of JSON input".to_string(),
    }
}

fn serde_error_offset(input: &str, err: &serde_json::Error) -> Option<usize> {
    // serde_json reports 1-based line and column; walk to the line start and
    // add column - 1. Non-UTF8 inputs never reach here (lossy decode first).
    let line = err.line();
    let column = err.column();
    let mut offset = 0;
    if line == 1 {
        offset = 0;
    } else {
        let mut remaining = line - 1;
        for (idx, ch) in input.char_indices() {
            if ch == '\n' {
                remaining -= 1;
                if remaining == 0 {
                    offset = idx + 1;
                    break;
                }
            }
        }
    }
    Some(offset.saturating_add(column.saturating_sub(1)))
}
