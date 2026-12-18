//! The real local tools (piece 8 steps 7 and 9): `read`, `bash`, `grep`,
//! `glob`, `edit` and `write`.
//!
//! `read` loads one regular file under the working directory and renders it
//! with [`render_read`]; `bash` runs one command in dsh's sandbox with
//! [`dsh_exec::run`] and renders it with [`render_bash`]; `grep` and `glob`
//! run the packaged ripgrep; `edit` and `write` mutate a text file only
//! after a `read` recorded its version. The working directory is the only
//! writable root. Any failure is text for the model: "Error: {message}".
//!
//! Known gaps:
//! - no background jobs: dsh moves a timed-out command to the background,
//!   this kills it with the scope.
//! - no approvals: every call runs without asking.
//! - no sandbox-denied marker: a write outside the writable roots fails as
//!   a plain command error, without the marker dsh adds.
//! - `edit`/`write` containment is a self-check against the working
//!   directory, not an OS sandbox, and writes are direct, not staged
//!   publishes.
//! - an oversized `glob` result reports it could not be saved; dsh spills
//!   the complete result to a file the model can read back. An oversized
//!   `grep` result saves the complete matches to a private (0600) file under
//!   the system temp directory and reports the path, as dsh's spill does;
//!   when that save fails the result keeps the could-not-be-saved footer.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
/// The wall-clock budget for one ripgrep search, as in dsh.
const SEARCH_TIMEOUT_MS: u64 = 30_000;
/// How often a running search is polled for completion.
const SEARCH_POLL: Duration = Duration::from_millis(20);
/// The cap on flat matches one `grep` call keeps inline (dsh's cap).
const GREP_MAX_MATCHES: usize = 250;
/// The cap on one matched-line preview, in bytes (dsh's cap).
const GREP_MAX_LINE_BYTES: usize = 2_000;
/// The cap on paths one `glob` call lists (dsh's cap).
const GLOB_MAX_RESULTS: usize = 100;
/// The prefix of the private directory that holds one saved grep result
/// (dsh's spill root prefix).
const SPILL_DIR_PREFIX: &str = "dsh-spill-";
/// The file name of one saved complete grep result (dsh's suggested name).
const GREP_SPILL_NAME: &str = "grep-results.txt";
/// The retrieval hint that follows a saved grep result's locator, exactly as
/// dsh's spill reference carries it.
const GREP_SPILL_RETRIEVAL_HINT: &str =
    "Use read with offset/limit, or grep this path to search within it.";
/// The footer dsh's grep tool shows when the complete result could not be
/// saved.
const GREP_SPILL_FAILED: &str =
    "The complete result could not be saved; narrow pattern, path, or include to see more.";
/// The version-control directories `glob` results never include.
const GLOB_VCS_EXCLUDES: [&str; 6] = [".git", ".svn", ".hg", ".bzr", ".jj", ".sl"];
/// The note appended when ripgrep reported an error for part of a search.
const PARTIAL_SEARCH_NOTE: &str =
    "(Incomplete result: ripgrep reported an error for part of this search, so some results are missing.)";

/// The local tools: one working directory is the only writable root, and
/// every command runs in dsh's scrubbed target environment.
pub struct LocalTools {
    cwd: PathBuf,
    /// The canonical working directory; `edit`/`write` stay inside it.
    cwd_real: PathBuf,
    env: Vec<(String, String)>,
    /// The version of every file a successful `read` (or `edit`/`write`)
    /// has seen, keyed by its real path; `edit`/`write` require a match.
    observed: HashMap<PathBuf, String>,
}

impl LocalTools {
    pub fn new(cwd: PathBuf) -> Self {
        let cwd_real = cwd.canonicalize().unwrap_or_else(|_| cwd.clone());
        Self {
            cwd,
            cwd_real,
            env: dsh_exec::target_env(std::env::vars()),
            observed: HashMap::new(),
        }
    }

    fn read(&mut self, arguments: &str) -> String {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return format!("Error: {message}"),
        };
        let file_path = match args.get("file_path") {
            None => {
                return "Error: invalid arguments: missing required property \"file_path\""
                    .to_string()
            }
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => path,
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
        // A successful read records the file's version, as dsh does: a
        // later `edit`/`write` must match it or the file must be read again.
        let real_path = joined.canonicalize().unwrap_or_else(|_| joined.clone());
        if let Ok(metadata) = fs::metadata(&joined) {
            self.observed.insert(real_path.clone(), version_of(&metadata));
        }
        let real = real_path.to_string_lossy().into_owned();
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
        let command = match args.get("command").and_then(Value::as_str) {
            Some(command) if !command.trim().is_empty() => command.to_string(),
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
                    // Above the maximum is lowered to the maximum, as in
                    // dsh (bash-local caps request.timeoutMs at
                    // maxTimeoutMs, 600000 by default), not an error.
                    Some(ms) => ms.min(MAX_TIMEOUT_MS),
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

    /// `grep`: one ripgrep content search, rendered like dsh's grep tool.
    fn grep(&self, arguments: &str) -> String {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return format!("Error: {message}"),
        };
        let pattern = match args.get("pattern") {
            None => return missing_property("pattern"),
            Some(value) => match value.as_str() {
                Some(pattern) if !pattern.is_empty() => pattern,
                _ => {
                    return "Error: invalid arguments: pattern must be a non-empty string"
                        .to_string()
                }
            },
        };
        let path = match args.get("path") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => Some(path),
                _ => {
                    return "Error: invalid arguments: path must be a non-empty string when given"
                        .to_string()
                }
            },
        };
        let include = match args.get("include") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_str() {
                // An empty include is the same as none, as in dsh.
                Some("") => None,
                Some(include) => match validate_include(include) {
                    Ok(()) => Some(include),
                    Err(message) => return format!("Error: invalid arguments: {message}"),
                },
                _ => {
                    return "Error: invalid arguments: include must be a string when given"
                        .to_string()
                }
            },
        };
        let mut argv = vec!["--json".to_string(), format!("--regexp={pattern}")];
        if let Some(include) = &include {
            argv.push(format!("--glob={include}"));
        }
        if let Some(path) = &path {
            argv.push("--".to_string());
            argv.push(path.to_string());
        }
        let run = match self.run_search("grep", &argv) {
            Ok(run) => run,
            Err(message) => return format!("Error: {message}"),
        };
        let mut matches = Vec::new();
        for line in run.stdout.lines() {
            if line.trim().is_empty() {
                continue;
            }
            match parse_grep_match(line) {
                Ok(Some(found)) => matches.push(found),
                Ok(None) => {}
                Err(message) => return message,
            }
        }
        let seen = matches.len();
        let partial = match classify_search("grep", &run, seen) {
            Ok(partial) => partial,
            Err(message) => return format!("Error: {message}"),
        };
        // Keep the first matches, grouped by file in first-seen order; the
        // complete list backs the spill file when the result is capped.
        let mut sections: Vec<(String, Vec<String>)> = Vec::new();
        let mut all_sections: Vec<(String, Vec<String>)> = Vec::new();
        let mut kept = 0;
        for found in &matches {
            let relative = self.to_workdir_relative(&found.path);
            let text = format!("Line {}: {}", found.line_number, preview_line(&found.line));
            push_section_line(&mut all_sections, &relative, &text);
            if kept < GREP_MAX_MATCHES {
                push_section_line(&mut sections, &relative, &text);
                kept += 1;
            }
        }
        let truncated = seen > GREP_MAX_MATCHES;
        let mut result = if kept == 0 {
            "No matches found".to_string()
        } else {
            let header = if truncated {
                format!("Found {kept} of {seen} matches")
            } else if kept == 1 {
                "Found 1 match".to_string()
            } else {
                format!("Found {kept} matches")
            };
            let full = format!("{}\n\n{}", header, format_grep_sections(&sections));
            if truncated {
                // The spill artifact holds the COMPLETE result: preview each
                // line, but keep every match (no inline cap), as dsh's
                // over-cap post-execute spill does.
                let noun = if seen == 1 { "match" } else { "matches" };
                let complete = format!(
                    "Found {seen} {noun}\n\n{}",
                    format_grep_sections(&all_sections)
                );
                let recovery = match save_complete_grep_result(&complete) {
                    Some(path) => format!(
                        "Full grep result stored at: {}. {GREP_SPILL_RETRIEVAL_HINT}",
                        path.display()
                    ),
                    // A failed save keeps the current text: the model still
                    // sees the inline matches and the could-not-save note.
                    None => GREP_SPILL_FAILED.to_string(),
                };
                format!("{full}\n\n({recovery})")
            } else {
                full
            }
        };
        if let Some(incomplete) = partial {
            result = if incomplete.is_empty() {
                format!("{result}\n\n{PARTIAL_SEARCH_NOTE}")
            } else {
                format!("{result}\n\n{incomplete}\n\n{PARTIAL_SEARCH_NOTE}")
            };
        }
        result
    }

    /// `glob`: one ripgrep file listing, rendered like dsh's glob tool.
    fn glob(&self, arguments: &str) -> String {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return format!("Error: {message}"),
        };
        let pattern = match args.get("pattern") {
            None => return missing_property("pattern"),
            Some(value) => match value.as_str() {
                Some(pattern) if !pattern.trim().is_empty() => pattern,
                _ => {
                    return "Error: invalid arguments: pattern must be a non-empty string"
                        .to_string()
                }
            },
        };
        let path = match args.get("path") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => Some(path),
                _ => {
                    return "Error: invalid arguments: path must be a non-empty string when given"
                        .to_string()
                }
            },
        };
        let argv = build_glob_command(pattern, path);
        let run = match self.run_search("glob", &argv) {
            Ok(run) => run,
            Err(message) => return format!("Error: {message}"),
        };
        let mut paths: Vec<String> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for line in run.stdout.lines() {
            if line.is_empty() {
                continue;
            }
            let relative = self.to_workdir_relative(line);
            if seen.contains(&relative) {
                continue;
            }
            seen.push(relative.clone());
            paths.push(relative);
        }
        let found = paths.len();
        let partial = match classify_search("glob", &run, found) {
            Ok(partial) => partial,
            Err(message) => return format!("Error: {message}"),
        };
        let mut result = if paths.is_empty() {
            "No files found".to_string()
        } else if paths.len() <= GLOB_MAX_RESULTS {
            paths.join("\n")
        } else {
            format!(
                "{}\n\n(Showing {} of {} paths. The complete result could not be saved; narrow pattern or path to see more.)",
                paths[..GLOB_MAX_RESULTS].join("\n"),
                GLOB_MAX_RESULTS,
                paths.len()
            )
        };
        if let Some(incomplete) = partial {
            result = if incomplete.is_empty() {
                format!("{result}\n\n{PARTIAL_SEARCH_NOTE}")
            } else {
                format!("{result}\n\n{incomplete}\n\n{PARTIAL_SEARCH_NOTE}")
            };
        }
        result
    }

    /// `edit`: one literal replacement inside a file a `read` has seen.
    fn edit(&mut self, arguments: &str) -> String {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return format!("Error: {message}"),
        };
        let file_path = match args.get("file_path") {
            None => return missing_property("file_path"),
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => path,
                _ => {
                    return "Error: invalid arguments: file_path must be a non-empty string"
                        .to_string()
                }
            },
        };
        let old_string = match args.get("old_string") {
            None => return missing_property("old_string"),
            Some(value) => match value.as_str() {
                Some(text) if !text.is_empty() => text,
                _ => {
                    return "Error: invalid arguments: old_string must be a non-empty string"
                        .to_string()
                }
            },
        };
        let new_string = match args.get("new_string") {
            None => return missing_property("new_string"),
            Some(value) => match value.as_str() {
                Some(text) => text,
                _ => return "Error: invalid arguments: new_string must be a string".to_string(),
            },
        };
        if old_string == new_string {
            return "Error: invalid arguments: old_string and new_string must differ".to_string();
        }
        let replace_all = match args.get("replace_all") {
            None | Some(Value::Null) => false,
            Some(value) => match value.as_bool() {
                Some(flag) => flag,
                None => {
                    return "Error: invalid arguments: replace_all must be a boolean".to_string()
                }
            },
        };
        if args.get("sandbox_permissions").is_some() {
            return "Error: invalid arguments: sandbox_permissions is not available in dsh-rs yet"
                .to_string();
        }
        let display = self.display_path(file_path);
        let shown = display.to_string_lossy().into_owned();
        let real = match self.resolve_target(&display) {
            Ok(real) => real,
            Err(message) => return format!("Error: {message}"),
        };
        if !real.starts_with(&self.cwd_real) {
            return format!(
                "Error: cannot edit \"{shown}\": path is outside the working directory"
            );
        }
        let expected = match self.observed.get(&real) {
            Some(version) => version.clone(),
            None => {
                return format!(
                    "Error: cannot modify \"{shown}\": file has not been read — read the file, then retry"
                )
            }
        };
        let metadata = match fs::metadata(&real) {
            Ok(metadata) => metadata,
            Err(_) => {
                return format!(
                    "Error: cannot edit \"{shown}\": file changed since it was read — re-read the file, then retry"
                )
            }
        };
        if !metadata.is_file() {
            return format!("Error: cannot edit \"{shown}\": not a regular file");
        }
        if version_of(&metadata) != expected {
            return format!(
                "Error: cannot edit \"{shown}\": file changed since it was read — re-read the file, then retry"
            );
        }
        let raw = match fs::read(&real) {
            Ok(raw) => raw,
            Err(error) => return format!("Error: cannot edit \"{shown}\": {}", io_why(&error)),
        };
        if raw.contains(&0) {
            return format!("Error: cannot edit \"{shown}\": binary file");
        }
        let text = match String::from_utf8(raw) {
            Ok(text) => text,
            Err(_) => return format!("Error: cannot edit \"{shown}\": invalid UTF-8 text"),
        };
        // dsh edits LF-normalized text and restores the file's own line
        // endings afterwards.
        let crlf = crlf_of(&text);
        let content = text.replace("\r\n", "\n");
        let old = old_string.replace("\r\n", "\n");
        let new = new_string.replace("\r\n", "\n");
        if old.is_empty() {
            return "Error: old_string must be a non-empty string".to_string();
        }
        let mut count = 0;
        let mut rest = content.as_str();
        while let Some(position) = rest.find(&old) {
            count += 1;
            rest = &rest[position + old.len()..];
        }
        if count == 0 {
            return format!("Error: old_string was not found in \"{shown}\"");
        }
        if count > 1 && !replace_all {
            return format!(
                "Error: old_string matched {count} times in \"{shown}\"; provide a more specific old_string or set replace_all to true"
            );
        }
        let updated = content.replace(&old, &new);
        let final_text = if crlf {
            updated.replace('\n', "\r\n")
        } else {
            updated
        };
        if let Err(error) = fs::write(&real, final_text.as_bytes()) {
            return format!("Error: cannot edit \"{shown}\": {}", io_why(&error));
        }
        if let Ok(metadata) = fs::metadata(&real) {
            self.observed.insert(real, version_of(&metadata));
        }
        if replace_all {
            format!(
                "The file {shown} has been updated. All occurrences were successfully replaced."
            )
        } else {
            format!("The file {shown} has been updated successfully.")
        }
    }

    /// `write`: create or fully replace a text file, after a `read` (or an
    /// earlier `write` of this session) recorded its version.
    fn write(&mut self, arguments: &str) -> String {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return format!("Error: {message}"),
        };
        let file_path = match args.get("file_path") {
            None => return missing_property("file_path"),
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => path,
                _ => {
                    return "Error: invalid arguments: file_path must be a non-empty string"
                        .to_string()
                }
            },
        };
        let content = match args.get("content") {
            None => return missing_property("content"),
            Some(value) => match value.as_str() {
                Some(content) => content,
                _ => return "Error: invalid arguments: content must be a string".to_string(),
            },
        };
        if args.get("sandbox_permissions").is_some() {
            return "Error: invalid arguments: sandbox_permissions is not available in dsh-rs yet"
                .to_string();
        }
        let display = self.display_path(file_path);
        let shown = display.to_string_lossy().into_owned();
        let real = match self.resolve_target(&display) {
            Ok(real) => real,
            Err(message) => return format!("Error: {message}"),
        };
        if !real.starts_with(&self.cwd_real) {
            return format!(
                "Error: cannot write \"{shown}\": path is outside the working directory"
            );
        }
        let expected = self.observed.get(&real).cloned();
        let existing = fs::metadata(&real).ok();
        if let Some(metadata) = &existing && !metadata.is_file() {
            return format!("Error: cannot write \"{shown}\": not a regular file");
        }
        match expected {
            Some(expected) => match &existing {
                None => {
                    return format!(
                        "Error: cannot write \"{shown}\": file no longer exists — re-read the file, then retry"
                    )
                }
                Some(metadata) if version_of(metadata) != expected => {
                    return format!(
                        "Error: cannot write \"{shown}\": file changed since it was read — re-read the file, then retry"
                    )
                }
                Some(_) => {}
            },
            None => {
                if existing.is_some() {
                    return format!(
                        "Error: cannot modify \"{shown}\": file has not been read — read the file, then retry"
                    );
                }
            }
        }
        if let Err(error) = fs::write(&real, content.as_bytes()) {
            return format!("Error: cannot write \"{shown}\": {}", io_why(&error));
        }
        if let Ok(metadata) = fs::metadata(&real) {
            self.observed.insert(real, version_of(&metadata));
        }
        let verb = if existing.is_some() {
            "Updated"
        } else {
            "Created"
        };
        format!(
            "<path>{shown}</path>\n<type>file</type>\n<content>\n{verb} file\n</content>"
        )
    }

    /// The display path of one `file_path` argument, as dsh's
    /// `path.resolve` shows it: the working directory joined with the
    /// argument (an absolute argument replaces it), normalized lexically.
    fn display_path(&self, file_path: &str) -> PathBuf {
        let joined = if Path::new(file_path).is_absolute() {
            Path::new(file_path).to_path_buf()
        } else {
            self.cwd.join(file_path)
        };
        let mut result = PathBuf::new();
        for component in joined.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    result.pop();
                }
                other => result.push(other.as_os_str()),
            }
        }
        if result.as_os_str().is_empty() {
            result.push("/");
        }
        result
    }

    /// Resolve one display path to its real path, as dsh's `resolveTarget`
    /// does: canonicalize it; a dangling final symlink resolves through
    /// its target; an absent file resolves its nearest existing ancestor
    /// and joins the missing segments onto it. The failure is the exact
    /// text the model sees.
    fn resolve_target(&self, display: &Path) -> Result<PathBuf, String> {
        let shown = display.to_string_lossy().into_owned();
        match fs::canonicalize(display) {
            Ok(real) => return Ok(real),
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(resolve_why(&shown, &error));
            }
            Err(_) => {}
        }
        // A dangling final symlink resolves through its target, as
        // Node's realpath does.
        if let Ok(target) = fs::read_link(display) {
            let base = if target.is_absolute() {
                PathBuf::new()
            } else {
                display.parent().unwrap_or(Path::new(".")).to_path_buf()
            };
            return self.resolve_target(&base.join(target));
        }
        // Absent: walk to the nearest existing ancestor and join the
        // missing segments onto it.
        let mut segments: Vec<OsString> =
            vec![display.file_name().unwrap_or_default().to_os_string()];
        let mut ancestor = display.parent();
        while let Some(current) = ancestor {
            match fs::canonicalize(current) {
                Ok(real) => {
                    if segments.iter().any(|name| name == "..") {
                        return Err(format!(
                            "cannot resolve \"{shown}\": parent traversal crosses a missing directory"
                        ));
                    }
                    let mut real = real;
                    for name in segments.iter().rev() {
                        real.push(name);
                    }
                    return Ok(real);
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    if current.parent() == Some(current) {
                        // Nothing exists above: the display path is its
                        // own real path, as in dsh.
                        return Ok(display.to_path_buf());
                    }
                    segments.insert(
                        0,
                        current.file_name().unwrap_or_default().to_os_string(),
                    );
                    ancestor = current.parent();
                }
                Err(error) => return Err(resolve_why(&shown, &error)),
            }
        }
        Ok(display.to_path_buf())
    }

    /// Run ripgrep in the working directory with a wall-clock budget, as
    /// dsh's search host does: `rg --no-config <argv>`, piped streams,
    /// killed on timeout. A launch or timeout failure is the error text.
    fn run_search(&self, tool: &str, argv: &[String]) -> Result<SearchRun, String> {
        let mut command = std::process::Command::new(ripgrep_path());
        command
            .arg("--no-config")
            .args(argv)
            .current_dir(&self.cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().map_err(|error| {
            format!("{tool} could not start its search command (ripgrep launch failed): {error}")
        })?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let out_task = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = stdout.read_to_end(&mut buffer);
            buffer
        });
        let err_task = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = stderr.read_to_end(&mut buffer);
            buffer
        });
        let deadline = Instant::now() + Duration::from_millis(SEARCH_TIMEOUT_MS);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => return Err(format!("{tool} search failed: {error}")),
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{tool} was aborted before completion (tool timeout or caller cancellation)"
                ));
            }
            std::thread::sleep(SEARCH_POLL);
        };
        let stdout = out_task.join().unwrap_or_default();
        let stderr = err_task.join().unwrap_or_default();
        Ok(SearchRun {
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            code: status.code(),
            signal: status.signal(),
        })
    }

    /// A path as the model asked for it: inside the working directory it
    /// is relative to it, as in dsh's search results.
    fn to_workdir_relative(&self, path: &str) -> String {
        if let Ok(rest) = Path::new(path).strip_prefix(&self.cwd) {
            let relative = rest.to_string_lossy();
            return if relative.is_empty() {
                ".".to_string()
            } else {
                relative.into_owned()
            };
        }
        path.to_string()
    }
}

impl Tools for LocalTools {
    fn call(&mut self, call: &ToolCall) -> String {
        match call.name.as_str() {
            "read" => self.read(&call.arguments),
            "bash" => self.bash(&call.arguments),
            "grep" => self.grep(&call.arguments),
            "glob" => self.glob(&call.arguments),
            "edit" => self.edit(&call.arguments),
            "write" => self.write(&call.arguments),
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

/// The missing-required-property error of one argument.
fn missing_property(name: &str) -> String {
    format!("Error: invalid arguments: missing required property \"{name}\"")
}

/// One finished ripgrep run: the captured streams and how it ended.
struct SearchRun {
    stdout: String,
    stderr: String,
    /// The exit code, or `None` when a signal ended the process.
    code: Option<i32>,
    /// The terminating signal number, when there was one.
    signal: Option<i32>,
}

/// The end state of a finished ripgrep run, as dsh's `classifySearchRun`:
/// `Ok(None)` is a complete result, `Ok(Some(stderr))` a partial one (the
/// search found matches but ripgrep reported an error for part of it), and
/// `Err` the exact failure text the model sees.
fn classify_search(tool: &str, run: &SearchRun, found: usize) -> Result<Option<String>, String> {
    if let Some(signal) = run.signal {
        return Err(format!(
            "{tool} search command was killed by signal {}",
            signal_name(signal)
        ));
    }
    let Some(code) = run.code else {
        return Err(format!("{tool} search command did not report an exit code"));
    };
    let stderr = run.stderr.trim();
    if code == 0 || code == 1 {
        return Ok(None);
    }
    let lower = stderr.to_lowercase();
    if lower.contains("regex parse error") || lower.contains("error parsing glob") {
        return Err(format!("{tool} pattern rejected by ripgrep: {stderr}"));
    }
    if code == 2 && found > 0 {
        return Ok(Some(stderr.to_string()));
    }
    let detail = if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    };
    Err(format!("{tool} search failed (exit {code}){detail}"))
}

/// One ripgrep `--json` record that is a match; other records are skipped.
struct GrepMatch {
    path: String,
    line_number: usize,
    line: String,
}

fn parse_grep_match(line: &str) -> Result<Option<GrepMatch>, String> {
    let malformed = |detail: &str| {
        format!("Error: grep received malformed ripgrep --json output ({detail})")
    };
    let value: Value =
        serde_json::from_str(line).map_err(|_| malformed("a line is not JSON"))?;
    if value.get("type").and_then(Value::as_str) != Some("match") {
        return Ok(None);
    }
    let data = value
        .get("data")
        .ok_or_else(|| malformed("a match record has no data"))?;
    let path = data
        .get("path")
        .and_then(|path| path.get("text"))
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("a match record has no path text"))?;
    let line_number = data
        .get("line_number")
        .and_then(Value::as_u64)
        .ok_or_else(|| malformed("a match record has no line number"))?;
    let lines = data.get("lines");
    let text = match lines
        .and_then(|lines| lines.get("text"))
        .and_then(Value::as_str)
    {
        Some(text) => strip_trailing_newline(text),
        None
            if lines
                .and_then(|lines| lines.get("bytes"))
                .and_then(Value::as_str)
                .is_some() =>
        {
            "(line is not valid UTF-8)".to_string()
        }
        _ => return Err(malformed("a match record has no line text or bytes")),
    };
    Ok(Some(GrepMatch {
        path: path.to_string(),
        line_number: line_number as usize,
        line: text,
    }))
}

/// Drop one trailing `\n` or `\r\n`, as dsh does on each matched line.
fn strip_trailing_newline(text: &str) -> String {
    if let Some(stripped) = text.strip_suffix("\r\n") {
        stripped.to_string()
    } else if let Some(stripped) = text.strip_suffix('\n') {
        stripped.to_string()
    } else {
        text.to_string()
    }
}

/// The preview of one matched line: at most 2000 bytes, cut on a UTF-8
/// boundary and marked when cut, as in dsh.
fn preview_line(line: &str) -> String {
    if line.len() <= GREP_MAX_LINE_BYTES {
        return line.to_string();
    }
    let mut end = GREP_MAX_LINE_BYTES;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} (line truncated)", &line[..end])
}

/// Render grouped match sections as dsh's `formatGrepMatches`: one section
/// per file, `Line {n}: {text}` entries joined by newlines, sections joined
/// by a blank line.
fn format_grep_sections(sections: &[(String, Vec<String>)]) -> String {
    sections
        .iter()
        .map(|(path, lines)| format!("{path}\n{}", lines.join("\n")))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Append one rendered line to its file's section, creating the section on
/// first sight, so files keep their first-seen order as dsh does.
fn push_section_line(sections: &mut Vec<(String, Vec<String>)>, path: &str, text: &str) {
    // Matches arrive grouped by path, so the last section is the one that
    // grows in the common case: check it first and scan the whole vec only
    // when it is a different path. Same output as a full scan either way.
    match sections.last_mut() {
        Some((existing, lines)) if existing == path => {
            lines.push(text.to_string());
            return;
        }
        _ => {}
    }
    match sections
        .iter_mut()
        .find(|(existing, _)| existing == path)
    {
        Some((_, lines)) => lines.push(text.to_string()),
        None => sections.push((path.to_string(), vec![text.to_string()])),
    }
}

/// Save one complete formatted grep result to a private file under the
/// system temp directory, as dsh's spill store does: a private (0700)
/// directory with an unpredictable name, then one exclusive owner-only
/// (0600) file inside it. `None` on any failure — the caller keeps the
/// inline result and reports that the complete result could not be saved;
/// a spill failure never turns a successful search into an error.
fn save_complete_grep_result(content: &str) -> Option<PathBuf> {
    let base = std::env::temp_dir();
    let dir = loop {
        let dir = base.join(format!("{SPILL_DIR_PREFIX}{:016x}", spill_nonce()));
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&dir) {
            Ok(()) => break dir,
            // A name collision retries with a fresh nonce, as mkdtemp does.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    };
    let path = dir.join(format!("{:012x}-{GREP_SPILL_NAME}", spill_nonce()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut file = match options.open(&path) {
        Ok(file) => file,
        Err(_) => return None,
    };
    if file.write_all(content.as_bytes()).is_err() {
        return None;
    }
    // The create mode is masked by umask; pin 0600 so the saved result
    // stays owner-only whatever the umask is.
    if fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).is_err() {
        return None;
    }
    Some(path)
}

/// A fresh nonce for one spill name: the nanosecond clock, the process id,
/// and a per-process counter mixed together, so names are unpredictable and
/// never collide within one process.
fn spill_nonce() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0);
    let counter = NEXT.fetch_add(1, Ordering::Relaxed);
    nanos ^ ((std::process::id() as u64) << 24) ^ counter.rotate_left(40)
}

/// The `include` filter must be one positive glob, as in dsh.
fn validate_include(include: &str) -> Result<(), String> {
    if include.trim().is_empty() {
        return Err("include must be a non-empty glob when given".to_string());
    }
    if include.starts_with('!') {
        return Err(
            "include must be a positive glob filter; negated patterns (\"!…\") are not supported"
                .to_string(),
        );
    }
    let mut depth = 0usize;
    for character in include.chars() {
        match character {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                return Err(
                    "include must be one glob, not a comma-separated list (use {a,b} alternation instead)"
                        .to_string(),
                )
            }
            _ => {}
        }
    }
    Ok(())
}

/// The ripgrep arguments for one glob search, exactly as dsh's
/// `buildGlobCommand`: the file list, an optional directory prune, the
/// pattern, sort and hidden settings, and the version-control exclusions.
fn build_glob_command(pattern: &str, path: Option<&str>) -> Vec<String> {
    let mut argv = vec!["--files".to_string()];
    if path.is_none() {
        let segments: Vec<&str> = pattern.split('/').collect();
        let directories = &segments[..segments.len().saturating_sub(1)];
        if !directories.is_empty()
            && directories
                .iter()
                .copied()
                .all(|part| {
                    !part.is_empty()
                        && part.chars().all(|c| {
                            c.is_ascii_alphanumeric()
                                || c == '_'
                                || c == ' '
                                || c == '.'
                                || c == '-'
                        })
                        && part != "."
                        && part != ".."
                        && !GLOB_VCS_EXCLUDES.contains(&part)
                })
        {
            let mut unique: Vec<&str> = Vec::new();
            for part in directories {
                if !unique.contains(part) {
                    unique.push(part);
                }
            }
            let directory_glob = format!("--glob={{{}}}/", unique.join(","));
            if directory_glob.len() + "--glob=!**".len() + 2 <= 8 * 1024 {
                argv.push("--glob=!**".to_string());
                argv.push(directory_glob);
            }
        }
    }
    argv.push(format!("--glob={pattern}"));
    argv.extend([
        "--sort=modified".to_string(),
        "--no-ignore".to_string(),
        "--hidden".to_string(),
    ]);
    for name in GLOB_VCS_EXCLUDES {
        argv.push(format!("--glob=!**/{name}"));
        argv.push(format!("--glob=!**/{name}/**"));
    }
    if let Some(path) = path {
        argv.push("--".to_string());
        argv.push(path.to_string());
    }
    argv
}

/// The ripgrep binary: the packaged one from the dsh desktop app, or
/// `DSH_RS_RG` when that names one.
fn ripgrep_path() -> PathBuf {
    if let Ok(path) = std::env::var("DSH_RS_RG") && !path.trim().is_empty() {
        return PathBuf::from(path);
    }
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(
        "Applications/DeepSeek-Harness/resources/app.asar.unpacked/dsh/node_modules/@vscode/ripgrep-linux-x64/bin/rg",
    )
}

/// The version of a file as dsh records it: device, inode, size and the
/// mtime/ctime, so any change makes the version differ.
fn version_of(metadata: &fs::Metadata) -> String {
    let nanos = |time: std::io::Result<std::time::SystemTime>| {
        time.ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    };
    format!(
        "{}:{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        nanos(metadata.modified()),
        metadata.ctime()
    )
}

/// Whether a text is predominantly CRLF, as dsh's `crlfOf`: more `\r\n`
/// than lone `\n` in the first 4096 bytes.
fn crlf_of(text: &str) -> bool {
    let sample = &text.as_bytes()[..text.len().min(4096)];
    let crlf = sample.windows(2).filter(|pair| *pair == b"\r\n").count();
    let lf = sample.iter().filter(|byte| **byte == b'\n').count();
    crlf > lf - crlf
}

/// The "cannot resolve" reason of one failed canonicalization.
fn resolve_why(shown: &str, error: &std::io::Error) -> String {
    match error.kind() {
        ErrorKind::NotADirectory => {
            format!("cannot resolve \"{shown}\": a parent path segment is not a directory")
        }
        _ => format!("cannot resolve \"{shown}\": {}", io_why(error)),
    }
}
