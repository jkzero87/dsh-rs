//! The real `read` and `bash` tools (piece 8 step 7).
//!
//! `read` loads one regular file under the working directory and renders it
//! with [`render_read`]; `bash` runs one command in dsh's sandbox with
//! [`dsh_exec::run`] and renders it with [`render_bash`]. The working
//! directory is the only writable root. Any failure is text for the model:
//! "Error: {message}".
//!
//! Known gaps:
//! - no background jobs: dsh moves a timed-out command to the background,
//!   this kills it with the scope.
//! - no approvals: every call runs without asking.
//! - no sandbox-denied marker: a write outside the writable roots fails as
//!   a plain command error, without the marker dsh adds.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::agent_loop::Tools;
use crate::bash_output::{BashResult, Exit, Stream, render_bash};
use crate::read_output::render_read;
use crate::ToolCall;

/// The default wall-clock budget for one `bash` command.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// The maximum wall-clock budget for one `bash` command.
const MAX_TIMEOUT_MS: u64 = 600_000;
/// Only this many leading bytes are checked for a NUL (a binary file).
const NUL_CHECK_BYTES: usize = 8192;

/// The local tools: one working directory is the only writable root, and
/// every command runs in dsh's scrubbed target environment.
pub struct LocalTools {
    cwd: PathBuf,
    env: Vec<(String, String)>,
}

impl LocalTools {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            env: dsh_exec::target_env(std::env::vars()),
        }
    }

    fn read(&self, arguments: &str) -> String {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return format!("Error: {message}"),
        };
        let file_path = match args.get("file_path") {
            None => {
                return "Error: invalid arguments: missing required property \"file_path\""
                    .to_string()
            }
            Some(value) => match value.as_str().map(str::trim) {
                Some(path) if !path.is_empty() => path,
                _ => {
                    return "Error: invalid arguments: file_path must be a non-empty string"
                        .to_string()
                }
            },
        };
        let mut offset = None;
        if let Some(value) = args.get("offset") {
            match value.as_u64().filter(|n| *n >= 1) {
                Some(n) => offset = Some(n as usize),
                None => {
                    return "Error: invalid arguments: offset must be a positive integer"
                        .to_string()
                }
            }
        }
        let mut limit = None;
        if let Some(value) = args.get("limit") {
            match value.as_u64().filter(|n| *n >= 1) {
                Some(n) => limit = Some(n as usize),
                None => {
                    return "Error: invalid arguments: limit must be a positive integer"
                        .to_string()
                }
            }
        }
        let joined = self.cwd.join(file_path);
        let display = joined.to_string_lossy().into_owned();
        let data = match read_body(&joined) {
            Ok(data) => data,
            Err(why) => return format!("Error: cannot read \"{display}\": {why}"),
        };
        let head = &data[..data.len().min(NUL_CHECK_BYTES)];
        if head.contains(&0) {
            return format!("Error: cannot read \"{display}\": binary file");
        }
        let mut text = match String::from_utf8(data) {
            Ok(text) => text,
            Err(_) => return format!("Error: cannot read \"{display}\": invalid UTF-8 text"),
        };
        if let Some(stripped) = text.strip_prefix('\u{feff}') {
            text = stripped.to_string();
        }
        let real = joined
            .canonicalize()
            .unwrap_or_else(|_| joined.clone())
            .to_string_lossy()
            .into_owned();
        match render_read(&real, &display, &text, offset, limit) {
            Ok(rendered) => rendered,
            Err(error) => format!("Error: {error}"),
        }
    }

    fn bash(&self, arguments: &str) -> String {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return format!("Error: {message}"),
        };
        let command = match args.get("command").and_then(Value::as_str).map(str::trim) {
            Some(command) if !command.is_empty() => command.to_string(),
            _ => {
                return "Error: invalid arguments: invalid command: expected a non-empty string"
                    .to_string()
            }
        };
        let _description = match args.get("description").and_then(Value::as_str).map(str::trim) {
            Some(description) if !description.is_empty() => description,
            _ => {
                return "Error: invalid arguments: invalid description: expected a non-empty string"
                    .to_string()
            }
        };
        let timeout_ms = match args.get("timeoutMs") {
            None => DEFAULT_TIMEOUT_MS,
            Some(value) => {
                let shown = value.to_string();
                match value.as_u64() {
                    Some(0) | None => {
                        return format!(
                            "Error: invalid arguments: invalid timeoutMs: expected a positive number, got {shown}"
                        )
                    }
                    Some(ms) if ms > MAX_TIMEOUT_MS => {
                        return format!(
                            "Error: invalid arguments: invalid timeoutMs: {ms} exceeds the maximum of {MAX_TIMEOUT_MS}"
                        )
                    }
                    Some(ms) => ms,
                }
            }
        };
        let background = args
            .get("run_in_background")
            .is_some_and(|value| value != &Value::Bool(false));
        if background {
            return "Error: invalid arguments: run_in_background is not available in dsh-rs yet"
                .to_string();
        }
        if args.get("sandbox_permissions").is_some() {
            return "Error: invalid arguments: sandbox_permissions is not available in dsh-rs yet"
                .to_string();
        }
        let cwd = match args.get("workdir") {
            None => self.cwd.clone(),
            Some(value) => match value.as_str() {
                Some(dir) if !dir.trim().is_empty() => {
                    let dir = Path::new(dir);
                    if dir.is_absolute() {
                        dir.to_path_buf()
                    } else {
                        self.cwd.join(dir)
                    }
                }
                _ => {
                    return "Error: invalid arguments: invalid workdir: expected a non-empty string"
                        .to_string()
                }
            },
        };
        let spec = dsh_exec::ExecSpec {
            command,
            cwd,
            writable_roots: vec![self.cwd.clone()],
            env: self.env.clone(),
            timeout: Duration::from_millis(timeout_ms),
        };
        let result = match dsh_exec::run(&spec) {
            Ok(result) => result,
            Err(message) => return format!("Error: {message}"),
        };
        let out_spill = result
            .stdout
            .spill_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let err_spill = result
            .stderr
            .spill_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let signal = result.signal.map(signal_name);
        let exit = if let Some(name) = &signal {
            Exit::Signal(name)
        } else {
            match result.exit_code {
                Some(code) => Exit::Code(code),
                None => Exit::Code(0),
            }
        };
        render_bash(&BashResult {
            stdout: Stream {
                text: &result.stdout.text,
                truncated: result.stdout.truncated,
                spill_path: out_spill.as_deref(),
            },
            stderr: Stream {
                text: &result.stderr.text,
                truncated: result.stderr.truncated,
                spill_path: err_spill.as_deref(),
            },
            exit,
            timed_out_ms: if result.timed_out {
                Some(timeout_ms)
            } else {
                None
            },
            stopped: None,
        })
    }
}

impl Tools for LocalTools {
    fn call(&mut self, call: &ToolCall) -> String {
        match call.name.as_str() {
            "read" => self.read(&call.arguments),
            "bash" => self.bash(&call.arguments),
            other => format!("Error: tool \"{other}\" is not available in dsh-rs yet"),
        }
    }
}

/// Parse the call's arguments as one JSON object; a failure is invalid
/// arguments for the model.
fn parse_object(arguments: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(arguments)
        .map_err(|error| format!("invalid arguments: {error}"))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err("invalid arguments: arguments must be a JSON object".to_string())
    }
}

/// Read one regular file. The failure is the exact text the model sees.
fn read_body(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return Err(io_why(&error)),
    };
    if !metadata.is_file() {
        return Err("not a regular file".to_string());
    }
    match fs::read(path) {
        Ok(data) => Ok(data),
        Err(error) => Err(io_why(&error)),
    }
}

fn io_why(error: &std::io::Error) -> String {
    match error.kind() {
        // A parent that is a file (ENOTDIR) reads as "not found", as in dsh.
        ErrorKind::NotFound | ErrorKind::NotADirectory => "not found".to_string(),
        ErrorKind::PermissionDenied => "permission denied".to_string(),
        _ => error.to_string(),
    }
}

/// The name of a terminating signal for the "[killed by signal: ...]"
/// marker; unknown numbers fall back to "signal {n}".
fn signal_name(signal: i32) -> String {
    let name = match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        4 => "SIGILL",
        6 => "SIGABRT",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        15 => "SIGTERM",
        _ => return format!("signal {signal}"),
    };
    name.to_string()
}