//! Tool-call arguments: approval details, arg summaries and file-panel parsing.
use super::*;

/// The "what will be done" blocks of an approval card, from the request's
/// `arguments` (piece 10 step 3): `edit` shows its old and new text,
/// `write` its content. `bash` carries none — its command already rides
/// the target — and neither does any other tool.
pub(super) fn approval_details(tool: &str, arguments: Option<&Value>) -> Vec<ToolDetail> {
    let Some(Value::Object(args)) = arguments else {
        return Vec::new();
    };
    let field = |name: &str| args.get(name).and_then(Value::as_str).map(str::to_string);
    let detail = |label: &str, text: String| ToolDetail {
        label: label.to_string(),
        text: clamp_lines(&escape_display(&text), 8),
    };
    match tool {
        "edit" => match (field("old_string"), field("new_string")) {
            (Some(old), Some(new)) => vec![detail("Old text", old), detail("New text", new)],
            _ => Vec::new(),
        },
        "write" => field("content")
            .map(|content| vec![detail("Content", content)])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Keep at most `max` lines; a longer text ends with a "… N more lines"
/// tail, N the number of dropped lines (piece 10 step 3).
fn clamp_lines(text: &str, max: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max {
        return text.to_string();
    }
    let mut out = lines[..max].join("\n");
    out.push('\n');
    out.push_str(&format!("… {} more lines", lines.len() - max));
    out
}

/// Concatenate the text blocks of a message `content` array.
pub(super) fn join_content(content: Option<&Value>) -> String {
    let Some(Value::Array(blocks)) = content else {
        return String::new();
    };
    let mut out = String::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(t);
            }
        }
    }
    out
}

/// The failure note of a ran `bash` result, read from its trailing marker
/// (dsh renders the markers last, bash_output.rs): `[exit code: {n}]` only
/// when n != 0, or `[killed by signal: {s}]`. Returns `exit {n}` /
/// `killed by signal {s}`, or `None` when the result ends clean — a zero
/// exit carries no marker at all.
pub(super) fn bash_result_note(text: &str) -> Option<String> {
    let last = text.lines().last()?.trim_end();
    if let Some(code) = last.strip_prefix("[exit code: ").and_then(|s| s.strip_suffix(']')) {
        return Some(format!("exit {code}"));
    }
    if let Some(signal) =
        last.strip_prefix("[killed by signal: ").and_then(|s| s.strip_suffix(']'))
    {
        return Some(format!("killed by signal {signal}"));
    }
    None
}

/// Compact one-line argument summary for a tool row (Juan 2026-12-18).
///
/// The wire carries the arguments as a JSON *string* (`ToolCallData` in
/// dsh-protocol); parse it once here and never show raw JSON. Per tool:
/// `bash` shows its `description`; `read`, `edit` and `write` show
/// `file_path` relative to the session folder; `grep` and `glob` show the
/// pattern and the path; any other tool shows the first short string value.
/// Unparseable or missing arguments show nothing: the row is the name alone.
pub(super) fn summarize_args(name: &str, arguments: Option<&Value>, cwd: &str) -> String {
    let Some(args) = parse_args_object(arguments) else {
        return String::new();
    };
    match name {
        "bash" => str_field(&args, "description"),
        "read" | "edit" | "write" => relative_path(&args, cwd),
        "grep" | "glob" => {
            let pattern = str_field(&args, "pattern");
            if pattern.is_empty() {
                return String::new();
            }
            let path = str_field(&args, "path");
            if path.is_empty() {
                pattern
            } else {
                format!("{pattern} in {path}")
            }
        }
        _ => first_short_string(&args),
    }
}

/// Parse the call's arguments. The wire sends them as a JSON string; an
/// object (the shape older frames and the tests use) is taken as-is.
/// Anything else is unparseable: the caller shows the tool name alone.
pub(super) fn parse_args_object(arguments: Option<&Value>) -> Option<Value> {
    match arguments? {
        Value::String(text) => serde_json::from_str(text).ok(),
        value @ Value::Object(_) => Some(value.clone()),
        _ => None,
    }
}

fn str_field(args: &Value, key: &str) -> String {
    args.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `file_path` relative to the session folder when it lives under it; the
/// path as given otherwise (relative, or absolute but outside the folder).
fn relative_path(args: &Value, cwd: &str) -> String {
    let Some(path) = args.get("file_path").and_then(Value::as_str) else {
        return String::new();
    };
    relativize(path, cwd)
}

/// `path` relative to the session folder when it lives under it; the path
/// as given otherwise (relative, or absolute but outside the folder). A
/// string that is no path under the folder — a bash command, say — comes
/// back as given.
pub(super) fn relativize(path: &str, cwd: &str) -> String {
    let path = std::path::Path::new(path);
    if !cwd.is_empty() {
        if let Ok(relative) = path.strip_prefix(cwd) {
            return relative.to_string_lossy().into_owned();
        }
    }
    path.to_string_lossy().into_owned()
}

/// File panel part 1: the file a tool call names — (full path, first line,
/// from 1) — for a `read`, `edit` or `write` call that carries a
/// `file_path`; `None` for every other call and one without it. A relative
/// path joins the session's folder; the first line is the read's `offset`,
/// 1 when there is none, and 1 for `edit` and `write`.
pub(super) fn tool_call_file(name: &str, args: &Value, cwd: &str) -> Option<(String, usize)> {
    if !matches!(name, "read" | "edit" | "write") {
        return None;
    }
    let path = args.get("file_path").and_then(Value::as_str)?;
    let path = std::path::Path::new(path);
    let full = if path.is_absolute() || cwd.is_empty() {
        path.to_string_lossy().into_owned()
    } else {
        std::path::Path::new(cwd)
            .join(path)
            .to_string_lossy()
            .into_owned()
    };
    let line = if name == "read" {
        args.get("offset")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .filter(|n| *n >= 1)
            .unwrap_or(1)
    } else {
        1
    };
    Some((full, line))
}

/// File panel part 2: what an `edit` call changes — `old_string` and
/// `new_string` from its arguments, with `replace_all` (false when
/// missing). `None` for every other call and for an `edit` without both
/// strings.
pub(super) fn tool_call_edit(name: &str, args: &Value) -> Option<FileEdit> {
    if name != "edit" {
        return None;
    }
    let old = args.get("old_string").and_then(Value::as_str)?;
    let new = args.get("new_string").and_then(Value::as_str)?;
    let all = args
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(FileEdit {
        old: old.to_string(),
        new: new.to_string(),
        all,
    })
}

/// The first top-level string value no longer than [`SHORT_VALUE_MAX`], for
/// tools this UI does not know a field layout for. The row already shows the
/// tool name, so this is the value alone; `""` means name only.
const SHORT_VALUE_MAX: usize = 60;
fn first_short_string(args: &Value) -> String {
    args.as_object()
        .map(|object| {
            object
                .values()
                .filter_map(Value::as_str)
                .find(|value| value.chars().count() <= SHORT_VALUE_MAX)
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default()
}
