//! The session store (piece 10 step 4a): `session/list`, `session/events`
//! and the log side of `session/resume`.
//!
//! dsh has no `session/list` and no `session/events` — they are dsh-rs
//! extensions of the wire, built on the same session root the writer uses
//! (`--sessions-dir DIR`, else `~/.local/share/dsh-rs/sessions`, resolved
//! through [`crate::session_log::resolve_root`] so the dsh-tree guard and the
//! default apply to the store exactly as they apply to the writer). Only
//! dsh-rs's own v4 logs are supported: the replay below reads the shapes
//! [`crate::session_log`] writes, and `shadowedRange` carries dsh-rs message
//! indices, not dsh session seqs.
//!
//! - `list_sessions`: one entry per readable log. An entry needs a session
//!   header (the first line) and at least one title-eligible `user/message`;
//!   anything else is skipped, never fatal. The title is the first line of
//!   the first eligible user message that still has text once the attachment
//!   markers (`[image: ...]`, `[file: ...]`) are out, trimmed and cut at 80
//!   characters; a prompt of only markers titles "Image" for an image or the
//!   file's own name for a file (the session title task, Juan 2026-12-25).
//!   The stored message never changes: the markers stay in the log.
//!   Title rule for `source.kind`: `user/message` events with a `source.kind`
//!   other than `"user"` (injected context, and the loop's own `auto-continue`
//!   message that goes on after a reply cut by the token limit) never title a
//!   session, as dsh does; a message with no `source.kind` at all counts as
//!   user (dsh-rs always writes a source, so this only matters for hand-built
//!   logs).
//!   Entries sort by `updatedAt` (the log file's mtime) descending, ties by
//!   session id ascending.
//! - The list carries what each session did besides its title (the sidebar
//!   rows task): `label` (see `session_label` below), `lastEnd` (the reason kind
//!   of the last `turn/end`, or `"open"` when the log's last turn never
//!   closed), `workedMs` (the sum of `turn/end` time minus `turn/start` time
//!   over all turns) and `turns` (the `turn/start` count). When the session
//!   directory carries saved change reports (`changes/turn-N.json`), the
//!   entry also carries `filesChanged` (distinct paths over all reports),
//!   `added` and `removed` (the line sums); a session without reports leaves
//!   the three out.
//! - The list is requested at every turn end, and the logs add up to tens of
//!   megabytes, so one pass over a log collects everything the entry needs —
//!   only the `user/message`, `turn/start` and `turn/end` lines are parsed —
//!   and each log's result is cached in memory keyed by path, mtime and size:
//!   an unchanged session is not read again.
//! - The same pass collects the time-estimate sample (STEP 2 of the status
//!   strip task): `list_sessions` returns the durations in minutes of every
//!   completed turn of 1 minute or more in all sessions, oldest first,
//!   newest 12, as `taskMinutes`. The cwd filter does not affect it; the
//!   sample rides the cached summaries, so the logs are never read again
//!   for it.
//! - `read_events`: every event line of one session as parsed JSON, header
//!   excluded. Unparseable lines are skipped: a killed writer can leave the
//!   last line half-written, and this endpoint is informational and never
//!   fails on it.
//! - [`replay_log`]: rebuilds the conversation of a killed session, as
//!   dsh's `openTurnClosers` (repair.ts) does. User messages, assistant
//!   messages (reasoning, text, tool-call blocks) and tool results become
//!   [`Message`]s; a `compaction/summary` splices its `shadowedRange` (dsh-rs
//!   message indices) into one checkpoint user message. A log whose tail turn
//!   never closed leaves its dangling tool calls open: each becomes a closer
//!   with dsh's interrupted text — [`INTERRUPTED_STARTED`] when a `tool/call`
//!   recorded the call as started, [`INTERRUPTED_NOT_STARTED`] when only the
//!   assistant block registered it — and the open step and turn get their
//!   closing events. A log that does not carry enough to rebuild (a bad
//!   header, a corrupt middle line, a `shadowedRange` past the log's
//!   messages) is an error naming what is missing; the last line of a killed
//!   writer may be incomplete and is ignored.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use dsh_protocol::{EventData, Record, parse_line, to_line};
use serde_json::Value;

use crate::agent_loop::{INTERRUPTED_NOT_STARTED, INTERRUPTED_STARTED};
use crate::compaction::{CHECKPOINT_PREAMBLE, SUMMARY_CLOSE_TAG, SUMMARY_OPEN_TAG, UserLedger};
use crate::forget::{APPLIED_MODE, CARD_MODE, NOTES_MODE, THINKING_MODE};
use crate::notebook::Notebook;
use crate::session_log::{FILE_NAME, encode_segment, ensure_dir_0700, now_ms, uuid_v4};
use crate::{Message, ToolCall};

/// The title length cap: the first line of the first eligible user message,
/// cut here (characters, not bytes).
const TITLE_MAX_CHARS: usize = 80;

/// The label length cap: one line, at most this many characters, cut at a
/// word (the sidebar rows task).
const LABEL_MAX_CHARS: usize = 120;

/// Leading lines or sentences that are task boilerplate, not a session label
/// (moved here from the window with the sidebar rows task). A sentence that
/// starts with one of these is skipped when looking for the first remaining
/// sentence.
const TITLE_SKIP_PREFIXES: [&str; 6] = [
    "Repo:",
    "Today is",
    "Start with",
    "First save",
    "Print",
    "Modify only",
];

/// One entry of `session/list`.
pub struct SessionEntry {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    /// The header's `createdAt`, milliseconds since the epoch.
    pub created_at: u64,
    /// The log file's mtime, milliseconds since the epoch.
    pub updated_at: u64,
    /// What the session did, in one line of at most 120 characters: the last
    /// quoted name after the word "commit" of the newest prompt that carries
    /// one, else the text after "GOAL:", else the first sentence of the first
    /// non-boilerplate prompt, else the title (see `session_label`) — or the
    /// custom title of the session's `meta.json` when it carries one (the
    /// sessions task).
    pub label: String,
    /// The custom title of the session's `meta.json`, when it carries one
    /// (the sessions task). Read beside the summary cache, never from it:
    /// renaming writes meta.json without touching the log.
    pub custom_title: Option<String>,
    /// Whether the session's `meta.json` marks it archived.
    pub archived: bool,
    /// The reason kind of the last `turn/end` (`completed`, `aborted`,
    /// `error`, `max-tokens`, ...) or `"open"` when the log's last turn never
    /// closed (and when it has no turns at all).
    pub last_end: String,
    /// The sum of `turn/end` time minus `turn/start` time over all turns,
    /// milliseconds.
    pub worked_ms: u64,
    /// The `turn/start` count.
    pub turns: u64,
    /// Distinct file paths over the saved change reports; `None` when the
    /// session has no reports.
    pub files_changed: Option<u64>,
    /// Added lines summed over the reports; `None` when there are none.
    pub added: Option<u64>,
    /// Removed lines summed over the reports; `None` when there are none.
    pub removed: Option<u64>,
}

/// Everything `session/list` needs from one log, the unit the cache stores.
#[derive(Clone)]
struct SessionSummary {
    session_id: String,
    created_at: u64,
    cwd: String,
    title: String,
    label: String,
    last_end: String,
    worked_ms: u64,
    turns: u64,
    changes: Option<ChangeStats>,
    /// STEP 2 of the status strip task: this session's completed turns of
    /// [`TASK_MIN_TURN_MS`] or more, as `(end time, minutes)`.
    task_minutes: Vec<(u64, f64)>,
}

/// The change figures of one session, from the `changes/turn-N.json` reports
/// beside the log.
#[derive(Clone)]
struct ChangeStats {
    files_changed: u64,
    added: u64,
    removed: u64,
}

/// One log's cached summary, keyed in [`SUMMARY_CACHE`] by its path and
/// validated by its mtime and size: an unchanged log is not read again.
struct CachedSummary {
    mtime: SystemTime,
    size: u64,
    /// `None` for a log that does not list (no header, no eligible prompt).
    summary: Option<SessionSummary>,
}

/// The in-memory cache of the last list of each log (the sidebar rows task).
/// The key is the log's path; the entry carries the mtime and size the
/// summary was read at, so a log that grew, shrank or was rewritten past its
/// mtime is read again. One process holds the whole store, and the list is
/// requested at every turn end, so the cache outlives single calls.
static SUMMARY_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedSummary>>> = OnceLock::new();

/// The result of `session/list`: the entries plus the top-level
/// `taskMinutes` sample (STEP 2 of the status strip task).
pub struct SessionList {
    /// The session entries, sorted as [`list_sessions`] sorts them.
    pub entries: Vec<SessionEntry>,
    /// The durations in minutes of every completed turn of
    /// [`TASK_MIN_TURN_MS`] or more in all sessions, oldest first, newest
    /// [`TASK_MINUTES_MAX`]. The cwd filter does not affect it: it is a
    /// property of the engine's whole history, not of one folder.
    pub task_minutes: Vec<f64>,
}

/// Every readable session under `root`, sorted by `updatedAt` descending
/// (ties: session id ascending). `cwd_filter`, when given, keeps only the
/// sessions whose header `cwd` equals it exactly. Unreadable logs, logs
/// without a header, and logs without a title-eligible user message are
/// skipped, never fatal. Unchanged logs come from the in-memory cache.
///
/// STEP 2 of the status strip task: the result also carries `taskMinutes` —
/// the completed turns of 1 minute or more of every session (the cwd
/// filter does not touch it), oldest first, newest 12 — collected in the
/// same scan pass as the entries, so no log is read twice.
pub fn list_sessions(root: &Path, cwd_filter: Option<&str>) -> SessionList {
    let mut logs = Vec::new();
    collect_logs(root, &mut logs);
    logs.sort();
    let cache = SUMMARY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    // A poisoned lock only means another thread panicked mid-read; the cache
    // is a speed aid, so the stale entries are taken as they are.
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = Vec::new();
    // The time-estimate sample of every session, before the cwd filter.
    let mut all_minutes: Vec<(u64, f64)> = Vec::new();
    for path in logs {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let size = meta.len();
        let summary = match cache.get(&path) {
            Some(cached) if cached.mtime == mtime && cached.size == size => cached.summary.clone(),
            _ => {
                let fresh = build_summary(&path);
                cache.insert(
                    path.clone(),
                    CachedSummary {
                        mtime,
                        size,
                        summary: fresh.clone(),
                    },
                );
                fresh
            }
        };
        let Some(summary) = summary else {
            continue;
        };
        all_minutes.extend(summary.task_minutes.iter().copied());
        if let Some(filter) = cwd_filter && summary.cwd != filter {
            continue;
        }
        let updated_at = mtime
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|age| age.as_millis() as u64)
            .unwrap_or(0);
        // The meta is read beside the cache, never from it: renaming or
        // archiving writes meta.json without touching the log, so the log's
        // mtime and size — the cache key — do not change (the sessions task).
        let session_meta = read_meta(&path);
        let label = session_meta.title.clone().unwrap_or(summary.label);
        entries.push(SessionEntry {
            session_id: summary.session_id,
            title: summary.title,
            cwd: summary.cwd,
            created_at: summary.created_at,
            updated_at,
            label,
            custom_title: session_meta.title,
            archived: session_meta.archived,
            last_end: summary.last_end,
            worked_ms: summary.worked_ms,
            turns: summary.turns,
            files_changed: summary.changes.as_ref().map(|c| c.files_changed),
            added: summary.changes.as_ref().map(|c| c.added),
            removed: summary.changes.as_ref().map(|c| c.removed),
        });
    }
    entries.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    // Oldest first, newest 12.
    all_minutes.sort_by_key(|(end, _)| *end);
    let from = all_minutes.len().saturating_sub(TASK_MINUTES_MAX);
    let task_minutes = all_minutes[from..].iter().map(|(_, minutes)| *minutes).collect();
    SessionList {
        entries,
        task_minutes,
    }
}

/// One pass over one log for the list: the header, the title-eligible prompts
/// in log order, the turn figures and the change reports. `None` when the log
/// does not list (no header, or no title-eligible user message).
fn build_summary(path: &Path) -> Option<SessionSummary> {
    let (session_id, created_at, cwd) = read_header(path)?;
    let scan = scan_log(path)?;
    let title = title_from_text(&scan.prompts[0])?;
    let label = session_label(&scan.prompts, &title);
    Some(SessionSummary {
        session_id,
        created_at,
        cwd,
        title,
        label,
        last_end: scan.last_end,
        worked_ms: scan.worked_ms,
        turns: scan.turns,
        changes: change_stats(path),
        task_minutes: scan.task_minutes,
    })
}

/// What one pass over a log's event lines collects: the title-eligible
/// prompts in log order, the turn figures and the last end's kind.
struct LogScan {
    prompts: Vec<String>,
    turns: u64,
    worked_ms: u64,
    last_end: String,
    /// STEP 2 of the status strip task: the `(end time, minutes)` of every
    /// completed turn of [`TASK_MIN_TURN_MS`] or more, in log order. The
    /// time estimate's sample, collected in the same pass — the logs are
    /// never read a second time for it.
    task_minutes: Vec<(u64, f64)>,
}

/// The time-estimate sample floor (STEP 2 of the status strip task): only
/// completed turns of this duration or more join `taskMinutes`.
const TASK_MIN_TURN_MS: u64 = 60 * 1000;

/// The time-estimate sample cap (STEP 2 of the status strip task): the
/// newest this many minutes of completed turns reach the app.
const TASK_MINUTES_MAX: usize = 12;

/// The event lines the list needs, as the compact `"type":"..."` the writer's
/// `to_line` produces. A line without one of them is skipped unparsed: the
/// store adds up to tens of megabytes and the list is requested at every turn
/// end. A false positive (a text block carrying the substring) only costs one
/// parse; the parsed type decides.
fn scan_log(path: &Path) -> Option<LogScan> {
    let file = File::open(path).ok()?;
    let mut prompts = Vec::new();
    // The open turn's start time, by turn number, for `workedMs`.
    let mut starts: HashMap<u64, u64> = HashMap::new();
    let mut turns = 0u64;
    let mut worked_ms = 0u64;
    let mut open = false;
    let mut last_end: Option<String> = None;
    let mut task_minutes: Vec<(u64, f64)> = Vec::new();
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        if !line.contains("\"type\":\"user/message\"")
            && !line.contains("\"type\":\"turn/start\"")
            && !line.contains("\"type\":\"turn/end\"")
        {
            continue;
        }
        let Ok(Record::Event(event)) = parse_line(&line) else {
            continue;
        };
        match &event.data {
            EventData::UserMessage(data) => {
                // The title rule for `source.kind` (the module docs): `user`
                // or missing counts, producer kinds do not.
                match data.source.get("kind").and_then(Value::as_str) {
                    Some("user") | None => {}
                    Some(_) => continue,
                }
                let text = block_text(&data.content);
                if !text.trim().is_empty() {
                    prompts.push(text);
                }
            }
            EventData::TurnStart(data) => {
                turns += 1;
                starts.insert(data.turn, event.time);
                open = true;
            }
            EventData::TurnEnd(data) => {
                open = false;
                last_end = Some(data.reason.kind.clone());
                if let Some(start) = starts.get(&data.turn) {
                    let duration = event.time.saturating_sub(*start);
                    worked_ms = worked_ms.saturating_add(duration);
                    // STEP 2 of the status strip task: a completed turn of
                    // 1 minute or more joins the time estimate's sample,
                    // keyed by its end time so the list can order it.
                    if data.reason.kind == "completed" && duration >= TASK_MIN_TURN_MS {
                        task_minutes.push((event.time, duration as f64 / 60_000.0));
                    }
                }
            }
            _ => {}
        }
    }
    if prompts.is_empty() {
        return None;
    }
    let last_end = if open {
        "open".to_string()
    } else {
        last_end.unwrap_or_else(|| "open".to_string())
    };
    Some(LogScan {
        prompts,
        turns,
        worked_ms,
        last_end,
        task_minutes,
    })
}

/// The change figures of one log's session directory: `changes/turn-N.json`
/// beside the log (the same reports `read_turn_changes` serves). `added` and
/// `removed` are the line sums over the turns — the payload's top-level
/// totals when they are there, the file sums otherwise — and `files_changed`
/// counts the distinct paths over all reports. `None` when the session has no
/// readable reports: the entry leaves the three fields out.
fn change_stats(log_path: &Path) -> Option<ChangeStats> {
    let session_dir = log_path.parent()?;
    let entries = std::fs::read_dir(session_dir.join("changes")).ok()?;
    let mut paths: HashSet<String> = HashSet::new();
    let mut added = 0u64;
    let mut removed = 0u64;
    let mut saw_report = false;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Only `turn-N.json` files; anything else in the directory is left
        // alone, as in `read_turn_changes`.
        let is_report = name
            .strip_prefix("turn-")
            .and_then(|rest| rest.strip_suffix(".json"))
            .and_then(|digits| digits.parse::<u64>().ok())
            .is_some();
        if !is_report {
            continue;
        }
        let Ok(data) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&data) else {
            continue;
        };
        saw_report = true;
        let mut report_added = 0u64;
        let mut report_removed = 0u64;
        if let Some(Value::Array(files)) = value.get("files") {
            for file in files {
                report_added = report_added.saturating_add(
                    file.get("added").and_then(Value::as_u64).unwrap_or(0),
                );
                report_removed = report_removed.saturating_add(
                    file.get("removed").and_then(Value::as_u64).unwrap_or(0),
                );
                if let Some(path) = file.get("path").and_then(Value::as_str) {
                    paths.insert(path.to_string());
                }
            }
        }
        added = added.saturating_add(
            value
                .get("added")
                .and_then(Value::as_u64)
                .unwrap_or(report_added),
        );
        removed = removed.saturating_add(
            value
                .get("removed")
                .and_then(Value::as_u64)
                .unwrap_or(report_removed),
        );
    }
    if !saw_report {
        return None;
    }
    Some(ChangeStats {
        files_changed: paths.len() as u64,
        added,
        removed,
    })
}

/// The session label (the sidebar rows task): from the full text of the
/// user-typed prompts, newest first, then older; each prompt is tried against
/// the two rules in order and the first match wins —
///
/// 1. the last quoted name after the word "commit" (`Commit as "X"`,
///    conventionally the task's last line), ignoring names that start with
///    "STEP"; of a prompt's lines, the last valid name wins;
/// 2. the text after "GOAL:" up to the end of its line.
///
/// The FIRST prompt goes first through [`review_or_fix_label`]: a review
/// carries the reviewed session's request, so it would take the reviewed
/// session's own label; a review or a fix prompt gets its own instead
/// ("Review — ..." / "Fix — ..."). Any other first prompt: nothing changes.
///
/// When no prompt carries either, the first sentence of the FIRST
/// non-boilerplate prompt (oldest first, [`TITLE_SKIP_PREFIXES`] skipped).
/// The last fallback is the session's title. The result is one line of at
/// most [`LABEL_MAX_CHARS`] characters, cut at a word.
///
/// The attachment markers are not the user's text: every rule below runs on
/// the prompts with their markers out ([`strip_markers`]), so a prompt of
/// only markers falls through to the title ("Image" or the file's name).
fn session_label(prompts: &[String], title: &str) -> String {
    // The markers out: the rules below never see them.
    let prompts: Vec<String> = prompts.iter().map(|prompt| strip_markers(prompt)).collect();
    // The first prompt only: a review or a fix prompt gets its own label.
    if let Some(first) = prompts.first()
        && let Some(label) = review_or_fix_label(first)
    {
        return truncate_words(&label, LABEL_MAX_CHARS);
    }
    for prompt in prompts.iter().rev() {
        // Rule 1: a commit name — the last valid one in the prompt.
        if let Some(name) = commit_name(prompt) {
            return truncate_words(&name, LABEL_MAX_CHARS);
        }
        // Rule 2: the GOAL line.
        if let Some(goal) = goal_text(prompt) {
            return truncate_words(&goal, LABEL_MAX_CHARS);
        }
    }
    // The boilerplate fallback: the first sentence of the first prompt that
    // has one, oldest first.
    if let Some(prompt) = prompts.iter().find_map(|prompt| first_useful_sentence(prompt)) {
        return truncate_words(&prompt, LABEL_MAX_CHARS);
    }
    title.to_string()
}

/// The openings of the review and the fix prompts: the first lines of
/// app/src/review_prompt.txt and app/src/fix_prompt.txt. A prompt that
/// starts with one of them is a review or a fix. The em dash in the labels
/// below is not ": ": the sidebar moves a short prefix before ": " to the
/// details line.
const REVIEW_OPENING: &str = "Review the change another agent has just made";
const FIX_OPENING: &str = "A reviewer read the last change in this folder";

/// The label of a review or a fix prompt, or `None` for any other prompt.
///
/// A review prompt carries the reviewed session's request between its
/// `<request>` tags (the first one to the last one): its label is
/// "Review — " plus the request's own label — [`session_label`] on that
/// text alone — run through [`own_label`]. A fix prompt carries the
/// reviewed change in its "The reviewed change:" line: its label is "Fix — "
/// plus that text, or "Fix — reported faults" when the line is missing or
/// says "not known".
fn review_or_fix_label(prompt: &str) -> Option<String> {
    if let Some(rest) = prompt.strip_prefix(REVIEW_OPENING) {
        // The reviewed request: between the first "<request>" and the last
        // "</request>". Without either, the old rules serve the prompt.
        let open = "<request>";
        let close = "</request>";
        let start = rest.find(open)? + open.len();
        let end = rest.rfind(close)?;
        if end < start {
            return None;
        }
        let inner = session_label(&[rest[start..end].to_string()], "");
        return Some(format!("Review — {}", own_label(&inner)));
    }
    if prompt.starts_with(FIX_OPENING) {
        let marker = "The reviewed change:";
        let text = prompt
            .lines()
            .find_map(|line| line.strip_prefix(marker).map(str::trim));
        return Some(match text {
            None | Some("") | Some("not known") => "Fix — reported faults".to_string(),
            Some(text) => format!("Fix — {}", own_label(text)),
        });
    }
    None
}

/// The reviewed change's own label inside a "Review — " or "Fix — " label:
/// a short prefix such as "Rustia: " comes out and the first letter of the
/// rest goes upper case; an inner "Review — " or "Fix — " stays as it is.
fn own_label(inner: &str) -> String {
    if inner.starts_with("Review — ") || inner.starts_with("Fix — ") {
        return inner.to_string();
    }
    match split_short_prefix(inner) {
        Some(rest) => capitalize_first(rest),
        None => inner.to_string(),
    }
}

/// The short-prefix split of a label: a small copy of `split_label_prefix`
/// in app/src/sidebar.rs. The text before the first ": " is a short prefix
/// when it is not empty, at most 16 characters, has no spaces and does not
/// start with "/" (a path is never a prefix). `Some` carries the rest.
fn split_short_prefix(label: &str) -> Option<&str> {
    let (prefix, rest) = label.split_once(": ")?;
    if prefix.is_empty()
        || prefix.chars().count() > 16
        || prefix.contains(' ')
        || prefix.starts_with('/')
        || rest.is_empty()
    {
        return None;
    }
    Some(rest)
}

/// Capitalise `text`'s first letter (a small copy of the same name in
/// app/src/sidebar.rs).
fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The last quoted name after the word "commit" in one prompt, across all
/// its lines: the commit instruction is the task's last line, so of the
/// names the prompt carries, the last valid one wins.
fn commit_name(prompt: &str) -> Option<String> {
    let mut best: Option<String> = None;
    for line in prompt.lines() {
        if let Some(name) = commit_name_on_line(line) {
            best = Some(name);
        }
    }
    best
}

/// The last quoted name after the word "commit" on one line, or `None`. The
/// word matches case-insensitively at a word boundary ("Commit as", "commit
/// as", never "committed" nor a quoted mention like `"commit"`). The name is
/// the text between a pair of `"` or `'` quotes that follows the word
/// directly: `Commit as "X"`, or "commit" with at most one of the words "it",
/// "this", "message", "with" in between (whitespace allowed); a quote farther
/// away does not count. Names that start with "STEP" (a task's step line, not
/// a commit) are ignored; of the names the line carries, the last wins.
fn commit_name_on_line(line: &str) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let word = ['c', 'o', 'm', 'm', 'i', 't'];
    let mut best: Option<String> = None;
    let mut index = 0;
    while index + word.len() <= chars.len() {
        let start = index;
        let matches = chars[start..start + word.len()]
            .iter()
            .zip(word.iter())
            .all(|(got, want)| got.to_ascii_lowercase() == *want);
        index += 1;
        if !matches {
            continue;
        }
        // Word boundaries on both sides: a hyphen or a start of line counts.
        let before_ok = start == 0 || !is_word_char(chars[start - 1]);
        let after = start + word.len();
        let after_ok = after == chars.len() || !is_word_char(chars[after]);
        if !before_ok || !after_ok {
            continue;
        }
        // A quoted mention ("commit") is the word being discussed, not an
        // instruction: it never carries a name.
        if start > 0 && (chars[start - 1] == '"' || chars[start - 1] == '\'') {
            continue;
        }
        // The quote must follow the word directly: `Commit as "X"`, or
        // "commit" with at most one of the words "it", "this", "message",
        // "with" in between (whitespace allowed). A quote farther away does
        // not count.
        let mut cursor = after;
        while cursor < chars.len() && chars[cursor].is_whitespace() {
            cursor += 1;
        }
        for connector in ["as", "it", "this", "message", "with"] {
            let clen: Vec<char> = connector.chars().collect();
            if cursor + clen.len() > chars.len() {
                continue;
            }
            let holds = chars[cursor..cursor + clen.len()]
                .iter()
                .zip(clen.iter())
                .all(|(got, want)| got.to_ascii_lowercase() == *want)
                && (cursor + clen.len() == chars.len()
                    || !is_word_char(chars[cursor + clen.len()]));
            if holds {
                cursor += clen.len();
                while cursor < chars.len() && chars[cursor].is_whitespace() {
                    cursor += 1;
                }
                break;
            }
        }
        if cursor == chars.len() || (chars[cursor] != '"' && chars[cursor] != '\'') {
            continue;
        }
        let quote = chars[cursor];
        let name_start = cursor + 1;
        let Some(close) = chars[name_start..].iter().position(|c| *c == quote) else {
            continue;
        };
        let name: String = chars[name_start..name_start + close].iter().collect();
        let name = name.trim();
        if name.is_empty() || name.starts_with("STEP") {
            continue;
        }
        best = Some(name.to_string());
    }
    best
}

/// True for the characters a word is made of (for the "commit" boundary).
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The text after the first "GOAL:" up to the end of its line, trimmed, or
/// `None` when there is no GOAL or its line is blank.
fn goal_text(text: &str) -> Option<String> {
    let index = text.find("GOAL:")?;
    let rest = &text[index + "GOAL:".len()..];
    let line = rest.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        None
    } else {
        Some(line.to_string())
    }
}

/// The first sentence of `text` that is not boilerplate, or `None`. A
/// sentence that opens with "GOAL:" is skipped too: the GOAL rule already
/// served (or passed on) it, so only an empty GOAL line reaches here, and
/// the bare marker is no label.
fn first_useful_sentence(text: &str) -> Option<String> {
    for sentence in split_sentences(text) {
        let trimmed = sentence.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("GOAL:")
            || TITLE_SKIP_PREFIXES.iter().any(|p| trimmed.starts_with(p))
        {
            continue;
        }
        return Some(trimmed.to_string());
    }
    None
}

/// Split `text` into sentences. A sentence ends at a newline or at `.`, `!`
/// or `?` followed by a boundary (end, space, newline or tab), so tokens like
/// `dsh-rs` or `1.5` stay whole.
fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        current.push(c);
        let ends = c == '\n' || matches!(c, '.' | '!' | '?');
        if !ends {
            continue;
        }
        if matches!(c, '.' | '!' | '?')
            && !matches!(chars.peek(), None | Some(' ') | Some('\n') | Some('\t'))
        {
            continue;
        }
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
        current.clear();
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_string());
    }
    out
}

/// Cut `s` to at most `max` characters on a word boundary. If the first word
/// alone is longer than `max`, it is hard-cut. No ellipsis is added; the row
/// clips with CSS.
fn truncate_words(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out = String::new();
    for word in s.split_whitespace() {
        let needed = if out.is_empty() {
            word.chars().count()
        } else {
            out.chars().count() + 1 + word.chars().count()
        };
        if needed > max {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.is_empty() {
        return s.chars().take(max).collect();
    }
    out
}

/// The log of one session id, or an error naming the id and the root. The
/// walk is the same recursive one the test helpers use: the project-key
/// directory layer between the root and the session directory is not known
/// ahead of time.
pub fn find_session_log(root: &Path, session_id: &str) -> Result<PathBuf, String> {
    let mut logs = Vec::new();
    collect_logs(root, &mut logs);
    logs.sort();
    for path in logs {
        if let Some((id, _, _)) = read_header(&path) && id == session_id {
            return Ok(path);
        }
    }
    Err(format!(
        "no session log for {session_id} under {}",
        root.display()
    ))
}

/// `session/fork`: a new session with everything that happened before one
/// turn of `session_id`. The cut is always just before a `turn/start` line,
/// so the copy has no open calls to close and needs no new replay code; the
/// client opens the copy with the existing `session/resume`. The original
/// session is only read. The new folder sits next to the original's, in the
/// same project folder; a step that fails after the folder was created
/// removes only that new folder. Returns the new session id.
pub fn fork_session(root: &Path, session_id: &str, turn: u64) -> Result<String, String> {
    if turn < 2 {
        return Err("turn must be 2 or more".to_string());
    }
    let log = find_session_log(root, session_id)?;
    // Read the log's lines in order. The first non-blank line is the header;
    // every following line is copied byte for byte, without parsing and
    // re-writing it, until the event turn/start whose data.turn == turn: the
    // stop is before that line, so no turn is open in the copy. A line is
    // parsed only when it contains the compact `"type":"turn/start"`.
    let mut header_line: Option<String> = None;
    let mut copied: Vec<String> = Vec::new();
    let mut found = false;
    for line in BufReader::new(File::open(&log).map_err(|e| {
        format!("opening {}: {e}", log.display())
    })?)
    .lines()
    {
        let line = line.map_err(|e| format!("reading {}: {e}", log.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        if header_line.is_none() {
            header_line = Some(line);
            continue;
        }
        if line.contains("\"type\":\"turn/start\"")
            && let Ok(Record::Event(event)) = parse_line(&line)
            && let EventData::TurnStart(data) = &event.data
            && data.turn == turn
        {
            found = true;
            break;
        }
        copied.push(line);
    }
    let Some(header_line) = header_line else {
        return Err(format!("session log {} has no header", log.display()));
    };
    if !found {
        return Err(format!("session {session_id} has no turn {turn} to fork before"));
    }
    let Record::Header(mut header) =
        parse_line(&header_line).map_err(|e| format!("session log {}: {e}", log.display()))?
    else {
        return Err(format!("session log {} has no session header", log.display()));
    };
    // The new header: the original's with a fresh id, a fresh created_at and
    // the original as its parent; every other field stays.
    let new_id = format!(
        "session-{}",
        uuid_v4().ok_or("cannot read /dev/urandom for a new session id")?
    );
    header.id = new_id.clone();
    header.created_at = now_ms();
    header.parent_session = Some(session_id.to_string());
    if !header.keys.iter().any(|key| key == "parentSession") {
        header.keys.push("parentSession".to_string());
    }
    let mut body = to_line(&Record::Header(header));
    body.push('\n');

    let Some(original_dir) = log.parent() else {
        return Err(format!("session log {} has no folder", log.display()));
    };
    let new_dir = original_dir.join(encode_segment(&new_id));
    ensure_dir_0700(&new_dir)?;
    let result = (|| -> Result<(), String> {
        let new_log = new_dir.join(FILE_NAME);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new_log)
            .map_err(|e| format!("opening {}: {e}", new_log.display()))?;
        // The create mode is masked by umask; pin 0600 like the writer does.
        if file
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .is_err()
        {
            return Err(format!(
                "setting 0600 on {}: permission failed",
                new_log.display()
            ));
        }
        for line in &copied {
            body.push_str(line);
            body.push('\n');
        }
        file.write_all(body.as_bytes())
            .map_err(|e| format!("writing {}: {e}", new_log.display()))?;
        // The saved per-turn change reports of the turns before the cut.
        let changes_dir = original_dir.join("changes");
        let mut changes_copied = false;
        for n in 1..turn {
            let src = changes_dir.join(format!("turn-{n}.json"));
            if !src.exists() {
                continue;
            }
            if !changes_copied {
                ensure_dir_0700(&new_dir.join("changes"))?;
                changes_copied = true;
            }
            let data =
                std::fs::read(&src).map_err(|e| format!("reading {}: {e}", src.display()))?;
            let dest = new_dir.join("changes").join(format!("turn-{n}.json"));
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&dest)
                .map_err(|e| format!("opening {}: {e}", dest.display()))?;
            if out
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .is_err()
            {
                return Err(format!(
                    "setting 0600 on {}: permission failed",
                    dest.display()
                ));
            }
            out.write_all(&data)
                .map_err(|e| format!("writing {}: {e}", dest.display()))?;
        }
        // The title: the original's custom title, else its label, followed
        // by " (fork)"; never archived.
        let title = read_meta(&log)
            .title
            .or_else(|| build_summary(&log).map(|summary| summary.label))
            .map(|label| format!("{label} (fork)"));
        write_meta(&new_log, &SessionMeta {
            title,
            archived: false,
        })
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&new_dir);
        return Err(e);
    }
    Ok(new_id)
}

/// Every event of one session as parsed JSON, the header excluded. A line
/// that does not parse is skipped (see the module docs); the endpoint never
/// fails on a killed log's tail.
pub fn read_events(root: &Path, session_id: &str) -> Result<Vec<Value>, String> {
    let path = find_session_log(root, session_id)?;
    let file = File::open(&path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    let mut events = Vec::new();
    let mut saw_header = false;
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if !saw_header {
            saw_header = true;
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(&line) {
            events.push(value);
        }
    }
    Ok(events)
}

/// Piece 11: the saved per-turn change reports of one session, in turn
/// order. Each report is the `session.changes` payload the server saved
/// beside the session log (`changes/turn-N.json`), so a client that
/// reopens an old session shows its cards again. A session with no reports
/// (or a directory that cannot be read) gives an empty list: the endpoint
/// never fails on one.
pub fn read_turn_changes(root: &Path, session_id: &str) -> Vec<Value> {
    let Ok(log) = find_session_log(root, session_id) else {
        return Vec::new();
    };
    let Some(session_dir) = log.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(session_dir.join("changes")) else {
        return Vec::new();
    };
    let mut reports: Vec<(u64, Value)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Only `turn-N.json` files; anything else in the directory is left
        // alone, as a hand-edited directory should be.
        let Some(turn) = name
            .strip_prefix("turn-")
            .and_then(|rest| rest.strip_suffix(".json"))
            .and_then(|digits| digits.parse::<u64>().ok())
        else {
            continue;
        };
        let Ok(data) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&data) else {
            continue;
        };
        reports.push((turn, value));
    }
    reports.sort_by_key(|(turn, _)| *turn);
    reports.into_iter().map(|(_, value)| value).collect()
}

/// A dangling tool call of a killed log: the call, whether a `tool/call`
/// recorded it as started, and the turn and step the assistant message
/// registered it in (dsh's closers carry those, not the open tail's).
pub struct CallCloser {
    pub call_id: String,
    pub started: bool,
    pub turn: u64,
    pub step: u64,
}

/// What [`replay_log`] rebuilds from one log.
pub struct Replay {
    /// The conversation after the developer message, in log order, with
    /// compaction splices applied and the dangling calls still open.
    pub messages: Vec<Message>,
    /// The source kind of every message, in the same order as `messages`: a
    /// `user/message` event carries its `source.kind` (`user` when the field
    /// is missing, the ledger's title rule), every other message an empty
    /// string, and a compaction checkpoint splices in as `"checkpoint"`.
    /// [`opening_count`] walks it to count a session's opening messages.
    pub kinds: Vec<String>,
    /// The closers the open tail needs (dsh's `openTurnClosers`): one per
    /// dangling call in registration order, empty when the log's tail turn
    /// closed.
    pub closers: Vec<CallCloser>,
    /// The turn and step of the open tail, when the log ends inside a turn.
    pub open_turn: Option<u64>,
    pub open_step: Option<u64>,
    /// The highest event seq in the log: the resumed writer continues after
    /// it.
    pub last_seq: u64,
    /// The highest turn number seen: the resumed session's next prompt is
    /// the turn after it.
    pub last_turn: u64,
    /// The session's ledger of user-typed messages (piece 9b), rebuilt
    /// from the `user/message` events whose `source.kind` is `user` (or
    /// missing, the module's title rule): the resumed session's compactions
    /// write the same verbatim blocks the live ones did.
    pub user_ledger: UserLedger,
    /// The session's notebook (2026-12-24), folded from every event of the
    /// log: files shadowed by a compaction are still in it.
    pub notebook: Notebook,
}

/// Rebuilds one log's conversation (see the module docs). Errors name what
/// is missing: the caller (`session/resume`) answers them and creates
/// nothing.
pub fn replay_log(path: &Path) -> Result<Replay, String> {
    let file = File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    let mut lines = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| format!("reading {}: {e}", path.display()))?;
        lines.push(line);
    }

    let mut messages: Vec<Message> = Vec::new();
    // Parallel to `messages`: the source kind of every message, so a resume
    // can count the opening messages the log really carries.
    let mut kinds: Vec<String> = Vec::new();
    // Dangling tool calls, in registration order (dsh's ToolCallRecovery):
    // an assistant tool-call block registers a call with its turn and step;
    // a tool/call marks it started; a tool/result of the same turn and step
    // closes it. Closed steps and turn boundaries discard the pending calls,
    // exactly as dsh's observe() does.
    let mut pending: Vec<(String, u64, u64, bool)> = Vec::new();
    let mut open_turn: Option<u64> = None;
    let mut open_step: Option<u64> = None;
    let mut last_seq: u64 = 0;
    let mut last_turn: u64 = 0;
    let mut saw_header = false;
    // Piece 9b: the ledger of user-typed messages, rebuilt in log order.
    let mut user_ledger = UserLedger::new();
    let mut notebook = Notebook::new(Path::new("/"));

    for (index, line) in lines.iter().enumerate() {
        let line_no = index + 1;
        if line.trim().is_empty() {
            continue;
        }
        let record = match parse_line(line) {
            Ok(record) => record,
            // Only an empty input fails to parse; the blank check above
            // already skipped those.
            Err(_) => continue,
        };
        match record {
            Record::Header(header) => {
                notebook = Notebook::new(Path::new(header.cwd.as_deref().unwrap_or("/")));
                if saw_header {
                    return Err(format!(
                        "{}: a second session header at line {line_no}",
                        path.display()
                    ));
                }
                saw_header = true;
            }
            Record::Raw(_) => {
                if index + 1 == lines.len() {
                    // A killed writer can leave the last line half-written:
                    // ignore it, as dsh's loader ignores a crash tail.
                    continue;
                }
                return Err(format!(
                    "{}: line {line_no} is not valid JSON and is not the last line",
                    path.display()
                ));
            }
            Record::Event(event) => {
                last_seq = last_seq.max(event.seq);
                // Pair events (two-agent turn) replay as nothing: no
                // message, no notebook fold, no turn state change. The
                // pair turn's user message and final assistant text are
                // ordinary events and replay as usual, so a resumed
                // session keeps them and the next prompt knows what the
                // pair did.
                if event.ty.starts_with("pair/") {
                    continue;
                }
                notebook.fold(&event.ty, &event.data);
                match &event.data {
                    EventData::TurnStart(data) => {
                        last_turn = data.turn;
                        open_turn = Some(data.turn);
                        open_step = None;
                        pending.clear();
                    }
                    EventData::TurnEnd(_) => {
                        open_turn = None;
                        open_step = None;
                        pending.clear();
                    }
                    EventData::StepStart(data) => {
                        open_step = Some(data.step);
                    }
                    EventData::StepEnd(_) => {
                        open_step = None;
                        pending.clear();
                    }
                    EventData::UserMessage(data) => {
                        let text = block_text(&data.content);
                        messages.push(Message::User(text.clone()));
                        // The kind rides parallel to the message: `user` or
                        // missing counts as `user` (the ledger's title rule);
                        // the producer kinds stay as logged, so the opening
                        // count can tell them apart from later messages.
                        let kind =
                            data.source.get("kind").and_then(Value::as_str).unwrap_or("user");
                        kinds.push(kind.to_string());
                        // The ledger takes what the user typed — the same
                        // `source.kind` rule as the title above: `user` or
                        // missing counts, producer kinds (agent
                        // instructions, runtime context, time line, and the
                        // loop's `auto-continue` message) do not. The turn
                        // is the one the event belongs to.
                        match data.source.get("kind").and_then(Value::as_str) {
                            Some("user") | None => user_ledger.push(last_turn, &text),
                            Some(_) => {}
                        }
                    }
                    EventData::AssistantMessage(data) => {
                        let (content, reasoning_content, tool_calls) = assistant_parts(&data.message);
                        for call in &tool_calls {
                            if !pending.iter().any(|(id, _, _, _)| id == &call.id) {
                                pending.push((
                                    call.id.clone(),
                                    data.turn,
                                    data.step,
                                    false,
                                ));
                            }
                        }
                        // The loop's own rule: every reply enters the
                        // conversation before the turn ends (agent_loop
                        // pushes the final and cut replies like any reply),
                        // so the replay rebuilds every assistant message
                        // that carries content or tool calls — a resumed
                        // request equals the one the original process would
                        // send. A message with neither is skipped, as dsh's
                        // wire skips empty assistant messages
                        // (pi-ai openai-completions.js), matching the loop,
                        // which does not push them either. An interrupted
                        // reply is the exception: `end_interrupted` pushes
                        // the partial as it accumulated it — a reasoning-only
                        // partial included — so the replay rebuilds every
                        // interrupted message, or a resumed session of an
                        // interrupted turn would lose the message and shift
                        // every later index.
                        let interrupted = data.interrupted == Some(true);
                        if interrupted || content.is_some() || !tool_calls.is_empty() {
                            messages.push(Message::Assistant {
                                content,
                                reasoning_content,
                                tool_calls,
                            });
                            kinds.push(String::new());
                        }
                    }
                    EventData::ToolCall(data) => {
                        if let Some(entry) =
                            pending.iter_mut().find(|(id, _, _, _)| id == &data.call_id)
                        {
                            entry.3 = true;
                        }
                    }
                    EventData::ToolResult(data) => {
                        let tool_call_id = data
                            .message
                            .get("source")
                            .and_then(|source| source.get("callId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let content = block_text(
                            data.message
                                .get("content")
                                .unwrap_or(&Value::Null),
                        );
                        messages.push(Message::ToolResult {
                            content,
                            tool_call_id: tool_call_id.clone(),
                        });
                        kinds.push(String::new());
                        // dsh closes a call only on a result of the same
                        // turn and step; a mismatched result leaves it open.
                        pending.retain(|(id, turn, step, _)| {
                            id != &tool_call_id || *turn != data.turn || *step != data.step
                        });
                    }
                    EventData::CompactionSummary(data) => {
                        apply_checkpoint(
                            &mut messages,
                            &mut kinds,
                            data,
                            event.seq,
                            path,
                        )?;
                    }
                    EventData::CompactionPrune(data) => {
                        apply_prune(&mut messages, &mut kinds, data, event.seq, path)?;
                    }
                    _ => {}
                }
            }
        }
    }

    if !saw_header {
        return Err(format!("{}: no session header", path.display()));
    }

    // The open tail (dsh's openTurnClosers): every call still pending when
    // the log ends inside a turn gets a closer, in registration order.
    let mut closers = Vec::new();
    if open_turn.is_some() {
        for (call_id, turn, step, started) in &pending {
            closers.push(CallCloser {
                call_id: call_id.clone(),
                started: *started,
                turn: *turn,
                step: *step,
            });
        }
    }

    Ok(Replay {
        messages,
        kinds,
        closers,
        open_turn,
        open_step,
        last_seq,
        last_turn,
        user_ledger,
        notebook,
    })
}

/// The kinds a session's opening messages carry, in the order
/// [`crate::live::opening_conversation`] writes them: the user's first prompt,
/// then the producer messages that open a session — the workspace
/// instructions, the runtime context, the time line.
const OPENING_KINDS: [&str; 4] =
    ["user", "agent-instructions", "runtime-context", "time-context"];

/// The number of opening messages at the head of a replayed conversation:
/// the leading run of opening kinds, stopping at the first message that is
/// not one — a checkpoint, an assistant reply, or any later message. A log
/// that already lost its opening counts what is really there: a checkpoint
/// and the messages after it are never opening messages, and the lost
/// messages are never re-inserted.
pub fn opening_count(kinds: &[String]) -> usize {
    kinds
        .iter()
        .take_while(|kind| OPENING_KINDS.contains(&kind.as_str()))
        .count()
}

/// Splices one `compaction/summary` into the replayed conversation: the
/// `shadowedRange` (dsh-rs message indices) is replaced in place by dsh-rs's
/// checkpoint message, byte-for-byte what the in-process compactor builds.
/// A range the log cannot carry (missing, malformed, backwards, or past the
/// messages seen so far) is an error naming what is missing.
fn apply_checkpoint(
    messages: &mut Vec<Message>,
    kinds: &mut Vec<String>,
    data: &dsh_protocol::CompactionSummaryData,
    seq: u64,
    path: &Path,
) -> Result<(), String> {
    let summary = match data.extra.get("summary") {
        Some(value @ Value::Array(_)) => block_text(value),
        _ => {
            return Err(format!(
                "{}: compaction/summary at seq {seq} carries no summary text — \
                 the log does not say what replaced the shadowed messages",
                path.display()
            ));
        }
    };
    let (start, end) = match (
        data.shadowed_range.get("start").and_then(Value::as_u64),
        data.shadowed_range.get("end").and_then(Value::as_u64),
    ) {
        (Some(start), Some(end)) if start <= end => (start as usize, end as usize),
        _ => {
            return Err(format!(
                "{}: compaction/summary at seq {seq}: shadowedRange is missing or \
                 malformed — the log does not say which messages were replaced",
                path.display()
            ));
        }
    };
    if end >= messages.len() {
        return Err(format!(
            "{}: compaction/summary at seq {seq}: shadowedRange {start}..={end} is past \
             the log's {} messages — the log does not carry the replaced messages",
            path.display(),
            messages.len()
        ));
    }
    // Piece 9b: the checkpoint's verbatim user-messages block rode along on
    // the event, so the rebuilt checkpoint is byte-for-byte what the live
    // compactor spliced — no re-derivation from the ledger.
    let block = data
        .extra
        .get("userMessagesBlock")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut checkpoint_text =
        format!("{CHECKPOINT_PREAMBLE}\n\n{SUMMARY_OPEN_TAG}{summary}{SUMMARY_CLOSE_TAG}");
    if !block.is_empty() {
        checkpoint_text.push_str("\n\n");
        checkpoint_text.push_str(block);
    }
    let checkpoint = Message::User(checkpoint_text);
    messages.drain(start..=end);
    messages.insert(start, checkpoint);
    // The kinds follow the messages: the checkpoint is not an opening
    // message, whatever it replaced.
    kinds.drain(start..=end);
    kinds.insert(start, "checkpoint".to_string());
    Ok(())
}

/// Rebuilds one rewritten tool result of a `compaction/prune` (piece 9c):
/// the message at the `shadowedRange`'s single index is rewritten in place —
/// with [`crate::compaction::prune_text`] at the event's `headChars`/
/// `tailChars` budgets when the event's `mode` is `"trim"`, with
/// [`crate::compaction::mask_text`] at its `headChars` budget when the mode
/// is `"mask"` — the same functions the live rewrite used, so the resumed
/// session's request is byte-identical to the live one. An event without
/// `mode` is a log written before masking existed: it rebuilds as a trim. An
/// index out of range, a range that is not one message, or a message that is
/// not a tool result is an error naming what is missing, as
/// [`apply_checkpoint`] does. The `tool_call_id` stays as logged: the
/// rewritten message keeps the call id.
fn apply_prune(
    messages: &mut Vec<Message>,
    kinds: &mut Vec<String>,
    data: &dsh_protocol::CompactionPruneData,
    seq: u64,
    path: &Path,
) -> Result<(), String> {
    let (start, end) = match (
        data.shadowed_range.get("start").and_then(Value::as_u64),
        data.shadowed_range.get("end").and_then(Value::as_u64),
    ) {
        (Some(start), Some(end)) if start <= end => (start as usize, end as usize),
        _ => {
            return Err(format!(
                "{}: compaction/prune at seq {seq}: shadowedRange is missing or \
                 malformed — the log does not say which message was pruned",
                path.display()
            ));
        }
    };
    // The mode: "trim" prunes, "mask" masks. A log written before masking
    // existed carries no mode and rebuilds as a trim. Forget by use has three
    // more, and their events carry the text itself. The fold of applied edits
    // (2026-12-26) is a fourth: the only prune that shadows more than one
    // message, because one user note replaces a whole range.
    let mode = data.extra.get("mode").and_then(Value::as_str).unwrap_or("trim");
    if mode == APPLIED_MODE {
        // The fold of applied edits: the whole range leaves and one user note
        // takes its place. The note is not a message the user typed, so it
        // carries its own kind and never reaches the user ledger.
        let note = data
            .extra
            .get("note")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                format!(
                    "{}: compaction/prune at seq {seq} carries no note — the log does not \
                     say what the range became",
                    path.display()
                )
            })?;
        if end >= messages.len() {
            return Err(format!(
                "{}: compaction/prune at seq {seq}: message {end} is past the log's {} \
                 messages — the log does not carry the folded range",
                path.display(),
                messages.len()
            ));
        }
        messages.splice(start..=end, [Message::User(note.to_string())]);
        kinds.drain(start..=end);
        kinds.insert(start, APPLIED_MODE.to_string());
        return Ok(());
    }
    if start != end {
        return Err(format!(
            "{}: compaction/prune at seq {seq}: shadowedRange {start}..={end} shadows \
             more than one message — a prune rewrites a single message",
            path.display()
        ));
    }
    if start >= messages.len() {
        return Err(format!(
            "{}: compaction/prune at seq {seq}: message {start} is past the log's {} \
             messages — the log does not carry the pruned message",
            path.display(),
            messages.len()
        ));
    }
    if matches!(mode, CARD_MODE | THINKING_MODE | NOTES_MODE) {
        let text = data.extra.get("content").and_then(Value::as_str);
        let old = match &mut messages[start] {
            Message::ToolResult { content, .. } if mode == CARD_MODE => content,
            Message::Assistant { reasoning_content, .. } if mode == THINKING_MODE => reasoning_content,
            Message::User(content) if mode == NOTES_MODE => content,
            _ => {
                return Err(format!(
                    "{}: compaction/prune at seq {seq}: message {start} is not what the mode \
                     '{mode}' rewrites",
                    path.display()
                ));
            }
        };
        let Some(text) = text else {
            return Err(format!(
                "{}: compaction/prune at seq {seq} carries no content — the log does not say \
                 what the message became",
                path.display()
            ));
        };
        *old = text.to_string();
        return Ok(());
    }
    let (Some(head), Some(tail)) = (
        data.extra.get("headChars").and_then(Value::as_u64),
        data.extra.get("tailChars").and_then(Value::as_u64),
    ) else {
        return Err(format!(
            "{}: compaction/prune at seq {seq} carries no headChars/tailChars — the log \
             does not say how the rewritten message was cut",
            path.display()
        ));
    };
    match &mut messages[start] {
        Message::ToolResult { content, .. } => match mode {
            "trim" => {
                *content = crate::compaction::prune_text(content, head as usize, tail as usize);
            }
            "mask" => {
                *content = crate::compaction::mask_text(content, head as usize);
            }
            other => {
                return Err(format!(
                    "{}: compaction/prune at seq {seq} carries unknown mode '{other}' — \
                     the log does not say how the message was rewritten",
                    path.display()
                ));
            }
        },
        _ => {
            return Err(format!(
                "{}: compaction/prune at seq {seq}: message {start} is not a tool result — \
                 a prune rewrites a tool result",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Rebuilds one assistant message from its logged wire message: reasoning
/// and text (last block wins, empty text is no text) and the tool-call
/// blocks in order — the same shape [`crate::agent_loop`] builds in
/// memory, so a resumed request carries the same bytes.
pub(crate) fn assistant_parts(message: &Value) -> (Option<String>, String, Vec<ToolCall>) {
    let mut text = String::new();
    let mut reasoning_content = String::new();
    let mut tool_calls = Vec::new();
    if let Some(Value::Array(blocks)) = message.get("content") {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("reasoning") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        reasoning_content = text.to_string();
                    }
                }
                // Last text block wins, as the in-process builder's loop
                // does (an empty text leaves no text).
                Some("text") if block.get("text").is_some() => {
                    text = text_of(block).to_string();
                }
                Some("tool-call") => tool_calls.push(ToolCall {
                    id: block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    name: block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    arguments: block
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                }),
                _ => {}
            }
        }
    }
    let content = if text.is_empty() { None } else { Some(text) };
    (content, reasoning_content, tool_calls)
}

/// The text of one content block, empty when it carries none.
fn text_of(block: &Value) -> &str {
    block.get("text").and_then(Value::as_str).unwrap_or("")
}

/// The text of a content value: one string as it is, an array of blocks as
/// their text blocks joined by newlines (dsh's `extractTextContent`).
pub(crate) fn block_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let mut text = String::new();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(block_text) = block.get("text").and_then(Value::as_str)
                {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(block_text);
                }
            }
            text
        }
        _ => String::new(),
    }
}

/// The raw opening of an image marker: `[image: ` (the same text
/// app/src/attachments.rs writes).
const IMAGE_MARKER_PREFIX: &str = "[image: ";
/// The raw opening of a file marker: `[file: ` (the same text
/// app/src/attachments.rs writes).
const FILE_MARKER_PREFIX: &str = "[file: ";

/// The earliest marker span of either kind at or after `from`, with its
/// prefix: the span runs from the opening raw text to the next `]` (an
/// image name holds no `]`, and a file body escapes its own `]` as `%5D`,
/// so the next `]` ends the marker). `None` when no marker is there or the
/// marker never closes.
fn next_marker(text: &str, from: usize) -> Option<(&'static str, usize, usize)> {
    let rest = &text[from..];
    let image = rest.find(IMAGE_MARKER_PREFIX);
    let file = rest.find(FILE_MARKER_PREFIX);
    let (prefix, rel) = match (image, file) {
        (None, None) => return None,
        (Some(image), None) => (IMAGE_MARKER_PREFIX, image),
        (None, Some(file)) => (FILE_MARKER_PREFIX, file),
        (Some(image), Some(file)) if image <= file => (IMAGE_MARKER_PREFIX, image),
        (Some(_), Some(file)) => (FILE_MARKER_PREFIX, file),
    };
    let start = from + rel;
    let body = start + prefix.len();
    let close_rel = text[body..].find(']')?;
    Some((prefix, start, body + close_rel + 1))
}

/// The text with every marker span out: what is left is the user's own text
/// (the title and the label rules must never see a marker). A marker that
/// never closes is not a marker: it stays.
fn strip_markers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut from = 0usize;
    while let Some((_prefix, start, end)) = next_marker(text, from) {
        out.push_str(&text[copied..start]);
        copied = end;
        from = end;
    }
    out.push_str(&text[copied..]);
    out
}

/// A file marker's body escapes `%` as `%25` and `]` as `%5D` (as
/// app/src/attachments.rs writes it); the decode gives the real path back.
/// Any other `%` sequence stays as it is.
fn unescape_file_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(index) = rest.find('%') {
        out.push_str(&rest[..index]);
        let tail = &rest[index + 1..];
        if let Some(after) = tail.strip_prefix("25") {
            out.push('%');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("5D") {
            out.push(']');
            rest = after;
        } else {
            out.push('%');
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// The title of a prompt whose text leaves no line once the markers are out:
/// the first marker decides — "Image" for an image marker, else the file
/// marker's own name: its body decoded (`%25` is `%`, `%5D` is `]`) and the
/// path's file name taken. `None` when no marker is there.
fn marker_only_title(text: &str) -> Option<String> {
    let (prefix, start, end) = next_marker(text, 0)?;
    if prefix == IMAGE_MARKER_PREFIX {
        return Some("Image".to_string());
    }
    let decoded = unescape_file_body(&text[start + prefix.len()..end - 1]);
    let name = Path::new(&decoded)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or(decoded);
    Some(name)
}

/// The title of one prompt's full text: the first line that still has text
/// once the attachment markers (`[image: ...]`, `[file: ...]`) are out,
/// trimmed and cut at [`TITLE_MAX_CHARS`]. A prompt of only markers has no
/// line left: [`marker_only_title`] serves — "Image" for an image, the
/// file's own name for a file. `None` when the text carries neither a line
/// nor a marker. The stored message is not touched: the markers stay in the
/// log; only the title skips them.
fn title_from_text(text: &str) -> Option<String> {
    let stripped = strip_markers(text);
    if let Some(first_line) = stripped
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
    {
        return Some(first_line.chars().take(TITLE_MAX_CHARS).collect());
    }
    let fallback = marker_only_title(text)?;
    Some(fallback.chars().take(TITLE_MAX_CHARS).collect())
}

/// The session header of one log: id, `createdAt` and `cwd`. `None` when
/// the file cannot be opened, its first non-blank line is not a session
/// header, or the header does not parse.
pub fn read_header(path: &Path) -> Option<(String, u64, String)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return None,
            Ok(_) => {}
            Err(_) => return None,
        }
        if line.trim().is_empty() {
            continue;
        }
        break;
    }
    let Record::Header(header) = parse_line(&line).ok()? else {
        return None;
    };
    Some((
        header.id.clone(),
        header.created_at,
        header.cwd.clone().unwrap_or_default(),
    ))
}

/// Every `session.v4.jsonl` under `root`, recursively, in a deterministic
/// order (directory entries sorted by name at every level). A root that
/// cannot be read yields nothing.
fn collect_logs(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut children: Vec<std::fs::DirEntry> = entries.flatten().collect();
    children.sort_by_key(|entry| entry.file_name());
    for entry in children {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            collect_logs(&path, out);
        } else if file_type.is_file() && path.file_name() == Some(OsStr::new(FILE_NAME)) {
            out.push(path);
        }
    }
}

/// The interrupted text of one closer: dsh's `CLOSER_TEXT.interrupted`, the
/// same constants the in-process interrupt path uses.
pub fn closer_text(started: bool) -> &'static str {
    if started {
        INTERRUPTED_STARTED
    } else {
        INTERRUPTED_NOT_STARTED
    }
}

// ---------------------------------------------------------------------------
// Sessions task STEP 2: meta.json, session/search, session/export
// ---------------------------------------------------------------------------

/// The meta file beside each session log: a small JSON object carrying the
/// session's custom title and archive flag. Written to a temporary file and
/// renamed, so a reader never sees half of one. A missing or broken file
/// means no title and not archived.
pub const META_FILE_NAME: &str = "meta.json";

/// What one session's `meta.json` says.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct SessionMeta {
    /// The custom title, when the session carries one.
    pub title: Option<String>,
    /// Whether the session is archived.
    pub archived: bool,
}

/// Reads one session's `meta.json` — the file beside the log `log_path`.
/// A missing, unreadable or broken file gives the default (no title, not
/// archived), and a field of the wrong type is that field's default on its
/// own: a title that is not a string, or is blank, counts as no title.
pub fn read_meta(log_path: &Path) -> SessionMeta {
    let Some(dir) = log_path.parent() else {
        return SessionMeta::default();
    };
    let Ok(data) = std::fs::read(dir.join(META_FILE_NAME)) else {
        return SessionMeta::default();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&data) else {
        return SessionMeta::default();
    };
    let Some(object) = value.as_object() else {
        return SessionMeta::default();
    };
    SessionMeta {
        title: object
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_string),
        archived: object
            .get("archived")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

/// The counter that keeps temporary meta file names distinct within a
/// process.
static META_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Writes one session's `meta.json`: the JSON goes to a temporary file in
/// the log's folder and is renamed over the target, so the file is never
/// seen half-written and an existing one is never left broken. The file
/// carries `archived` always and `title` only when the session has one.
pub fn write_meta(log_path: &Path, meta: &SessionMeta) -> Result<(), String> {
    let Some(dir) = log_path.parent() else {
        return Err(format!(
            "{}: the log has no folder",
            log_path.display()
        ));
    };
    let mut object = serde_json::Map::new();
    if let Some(title) = &meta.title {
        object.insert("title".to_string(), Value::String(title.clone()));
    }
    object.insert("archived".to_string(), Value::Bool(meta.archived));
    let body = serde_json::to_string_pretty(&Value::Object(object))
        .map_err(|e| format!("serializing the meta of {}: {e}", log_path.display()))?;
    let seq = META_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(
        ".{}-{}-{}.tmp",
        META_FILE_NAME,
        std::process::id(),
        seq
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(body.as_bytes())?;
        file.flush()
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("writing {}: {e}", temp.display()));
    }
    std::fs::rename(&temp, dir.join(META_FILE_NAME))
        .map_err(|e| format!("renaming {} into place: {e}", temp.display()))?;
    Ok(())
}

/// One hit of `session/search` (the sessions task).
#[derive(Debug)]
pub struct SearchHit {
    pub session_id: String,
    /// The label to show: the custom title when the session carries one,
    /// else the title of its first user message.
    pub label: String,
    pub cwd: String,
    /// The log's mtime in milliseconds, as `session/list`'s `updatedAt`.
    pub updated_at: u64,
    /// One snippet of at most [`SNIPPET_MAX_CHARS`] characters around the
    /// session's first match.
    pub snippet: String,
}

/// The snippet cap: at most this many characters around the first match.
pub const SNIPPET_MAX_CHARS: usize = 120;

/// What one log scan found for `session/search`.
struct SearchFound {
    snippet: String,
    /// The title of the first eligible user message the scan passed: the
    /// hit's label when the session carries no custom title.
    first_title: Option<String>,
}

/// `session/search` (the sessions task): the sessions under `root` whose
/// user messages or assistant text carry `query`, case-insensitively, newest
/// first (the log's mtime, ties by session id ascending), up to `limit` of
/// them. Reasoning, tool output and producer text never match: only
/// `user/message` events the user typed and the `text` blocks of assistant
/// messages are searched. Each hit carries one snippet of at most
/// [`SNIPPET_MAX_CHARS`] characters around the session's first match.
///
/// The scan gates on the raw line first: a line is parsed only when its raw
/// text carries the query in one of the forms a writer may have escaped it
/// into — as it is, lower-cased, and JSON-escaped (quotes and backslashes
/// escaped, non-ASCII characters as `\uXXXX`) — so a word the JSON escaped,
/// a `ñ` written as `\u00f1` or a quote as `\"`, is never missed, and the
/// tens of megabytes of lines a root carries are not parsed for nothing.
pub fn search_sessions(root: &Path, query: &str, limit: usize) -> Vec<SearchHit> {
    let mut logs = Vec::new();
    collect_logs(root, &mut logs);
    // Newest first, as `list_sessions` orders: the log's mtime descending,
    // ties by session id ascending. The header gives the id and the cwd.
    let mut candidates: Vec<(SystemTime, String, PathBuf, String)> = Vec::new();
    for path in &logs {
        let Ok(metadata) = std::fs::metadata(path) else {
            continue;
        };
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let Some((id, _, cwd)) = read_header(path) else {
            continue;
        };
        candidates.push((modified, id, path.clone(), cwd));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let probes = search_probes(query);
    let mut hits = Vec::new();
    for (modified, session_id, path, cwd) in candidates {
        if hits.len() >= limit {
            break;
        }
        let Some(found) = scan_log_for_search(&path, &probes, query) else {
            continue;
        };
        let updated_at = modified
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|age| age.as_millis() as u64)
            .unwrap_or(0);
        let meta = read_meta(&path);
        hits.push(SearchHit {
            session_id,
            label: meta.title.or(found.first_title).unwrap_or_default(),
            cwd,
            updated_at,
            snippet: found.snippet,
        });
    }
    hits
}

/// One log's scan for `session/search`: `None` when no searched line
/// matches. The raw-line gate comes first (the probes), the parse decides:
/// only the text of a `user/message` the user typed and of an assistant
/// message's `text` blocks are searched, and the first match ends the scan —
/// a session needs one snippet, around its first match.
fn scan_log_for_search(path: &Path, probes: &[String], query: &str) -> Option<SearchFound> {
    let file = File::open(path).ok()?;
    let mut first_title: Option<String> = None;
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            // A half-written last line ends the scan, as everywhere here.
            break;
        };
        if !probes.iter().any(|probe| contains_insensitive(&line, probe)) {
            continue;
        }
        let Ok(Record::Event(event)) = parse_line(&line) else {
            continue;
        };
        let text = match &event.data {
            EventData::UserMessage(data) => {
                // Only what the user typed: producer kinds (injected
                // context, auto-continue) never match, as in the title rule.
                match data.source.get("kind").and_then(Value::as_str) {
                    Some("user") | None => {}
                    Some(_) => continue,
                }
                let text = block_text(&data.content);
                if first_title.is_none() {
                    first_title = title_from_text(&text);
                }
                text
            }
            EventData::AssistantMessage(data) => {
                // Only the text blocks: no reasoning, no tool-call blocks.
                let Some(blocks) = data.message.get("content").and_then(Value::as_array) else {
                    continue;
                };
                blocks
                    .iter()
                    .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            _ => continue,
        };
        let Some(start) = find_case_insensitive(&text, query) else {
            continue;
        };
        return Some(SearchFound {
            snippet: snippet_around(&text, start, query.chars().count()),
            first_title,
        });
    }
    None
}

/// The raw-line gate's probe forms of one query: the query as it is and
/// lower-cased, their JSON-escaped forms, and — while the query carries at
/// most two non-ASCII characters — the case-swapped variants with their
/// escaped forms. The comparison folds ASCII case on both sides, so one
/// escaped form covers `\u00f1` and `\u00F1` alike.
fn search_probes(query: &str) -> Vec<String> {
    let mut probes = Vec::new();
    let push = |probe: String, probes: &mut Vec<String>| {
        if !probes.contains(&probe) {
            probes.push(probe);
        }
    };
    let lower = query.to_lowercase();
    push(query.to_string(), &mut probes);
    push(lower.clone(), &mut probes);
    push(json_escape_probe(query), &mut probes);
    push(json_escape_probe(&lower), &mut probes);
    let non_ascii: Vec<char> = query.chars().filter(|c| !c.is_ascii()).collect();
    if non_ascii.len() <= 2 {
        for swapped in case_swaps(query, &non_ascii) {
            push(swapped.clone(), &mut probes);
            push(json_escape_probe(&swapped), &mut probes);
        }
    }
    probes
}

/// The queries that swap each non-ASCII character of `query` for its other
/// case, one swap at a time (a character whose two cases are the same yields
/// nothing). At most `2 * chars.len()` results, deduplicated.
fn case_swaps(query: &str, chars: &[char]) -> Vec<String> {
    let mut swaps = Vec::new();
    for target in chars {
        for other in [target.to_lowercase().next(), target.to_uppercase().next()] {
            let Some(other) = other else {
                continue;
            };
            if other == *target {
                continue;
            }
            let swapped: String = query
                .chars()
                .map(|c| if c == *target { other } else { c })
                .collect();
            if !swaps.contains(&swapped) {
                swaps.push(swapped);
            }
        }
    }
    swaps
}

/// The JSON-escaped form of one probe: the characters a JSON writer escapes
/// come out escaped — `"` and `\` and the control characters — and every
/// non-ASCII character as `\uXXXX` with lower-case hex digits (a character
/// outside the BMP as its UTF-16 surrogate pair, the form the common writers
/// use for it).
fn json_escape_probe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if !c.is_ascii() => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Case-insensitive containment on one raw line: ASCII case folds on both
/// sides, non-ASCII bytes compare as they are — the probe forms carry the
/// case variants the query needs. The first byte of the needle (in either
/// case) locates the candidate starts with [`memchr`].
fn contains_insensitive(hay: &str, needle: &str) -> bool {
    let hb = hay.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return true;
    }
    if nb.len() > hb.len() {
        return false;
    }
    let folded: Vec<u8> = nb.iter().map(u8::to_ascii_lowercase).collect();
    let first = folded[0];
    let upper = first.to_ascii_uppercase();
    let mut at = 0;
    while let Some(found) = if first == upper {
        memchr::memchr(first, &hb[at..])
    } else {
        memchr::memchr2(first, upper, &hb[at..])
    } {
        let pos = at + found;
        if pos + nb.len() > hb.len() {
            // Every later start is closer to the end: none can fit.
            return false;
        }
        if hb[pos..pos + nb.len()]
            .iter()
            .zip(folded.iter())
            .all(|(h, n)| h.to_ascii_lowercase() == *n)
        {
            return true;
        }
        at = pos + 1;
    }
    false
}

/// Whether two characters match case-insensitively: equal, ASCII case, or
/// both sides lower-case to the same single character (the accented Latin
/// the sessions carry). Full Unicode folding — a `ß` matching an `ss` — is
/// out of scope: a search query is one word of a conversation.
fn chars_eq_ignore_case(a: char, b: char) -> bool {
    if a == b || a.eq_ignore_ascii_case(&b) {
        return true;
    }
    let a: String = a.to_lowercase().collect();
    let b: String = b.to_lowercase().collect();
    a == b
}

/// The character index of the first case-insensitive occurrence of `query`
/// in `text`, or `None` when it carries none.
fn find_case_insensitive(text: &str, query: &str) -> Option<usize> {
    let text: Vec<char> = text.chars().collect();
    let query: Vec<char> = query.chars().collect();
    if query.is_empty() {
        return Some(0);
    }
    if query.len() > text.len() {
        return None;
    }
    (0..=text.len() - query.len()).find(|start| {
        text[*start..*start + query.len()]
            .iter()
            .zip(query.iter())
            .all(|(t, q)| chars_eq_ignore_case(*t, *q))
    })
}

/// One snippet of at most [`SNIPPET_MAX_CHARS`] characters around the match
/// starting at character `start` of `text`, the match `match_chars`
/// characters long: the window centres on the match when it fits, else it
/// takes the text from the match on, so the match is always inside. The
/// edges are trimmed; newlines stay (the row renders the snippet on one
/// line).
fn snippet_around(text: &str, start: usize, match_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let cap = SNIPPET_MAX_CHARS;
    let before = cap.saturating_sub(match_chars.min(cap)) / 2;
    let from = start.saturating_sub(before);
    let to = (from + cap).min(chars.len());
    chars[from..to].iter().collect::<String>().trim().to_string()
}

/// The automatic title of one log: the title of its first eligible user
/// message. `None` when the log carries none.
fn export_title(log: &Path) -> Option<String> {
    let file = File::open(log).ok()?;
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            break;
        };
        let Ok(Record::Event(event)) = parse_line(&line) else {
            continue;
        };
        let EventData::UserMessage(data) = &event.data else {
            continue;
        };
        match data.source.get("kind").and_then(Value::as_str) {
            Some("user") | None => {}
            Some(_) => continue,
        }
        if let Some(title) = title_from_text(&block_text(&data.content)) {
            return Some(title);
        }
    }
    None
}

/// `session/export` (the sessions task): the Markdown body of one session —
/// the title, the folder and the dates, then the user messages and the
/// assistant text in log order and each tool call as one line (its name and
/// its description, path or command). No reasoning and no tool output. The
/// log is only read, never rewritten.
pub fn export_markdown(log: &Path) -> Result<String, String> {
    let Some((id, created_at, cwd)) = read_header(log) else {
        return Err(format!(
            "session/export: the log {} carries no header",
            log.display()
        ));
    };
    let meta = read_meta(log);
    let title = meta
        .title
        .or_else(|| export_title(log))
        .unwrap_or(id);
    let updated_at = std::fs::metadata(log)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|age| age.as_millis() as u64)
        .unwrap_or(0);

    let mut body = String::new();
    body.push_str(&format!("# {title}\n\n"));
    body.push_str(&format!("- Folder: {cwd}\n"));
    body.push_str(&format!("- Created: {}\n", format_utc_ms(created_at)));
    body.push_str(&format!("- Updated: {}\n", format_utc_ms(updated_at)));
    body.push('\n');

    let file = File::open(log).map_err(|e| format!("opening {}: {e}", log.display()))?;
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            // A half-written last line ends the walk, as everywhere here.
            break;
        };
        let Ok(Record::Event(event)) = parse_line(&line) else {
            continue;
        };
        match &event.data {
            EventData::UserMessage(data) => {
                // Only what the user typed, as in the title and search rules.
                match data.source.get("kind").and_then(Value::as_str) {
                    Some("user") | None => {}
                    Some(_) => continue,
                }
                let text = block_text(&data.content);
                if text.trim().is_empty() {
                    continue;
                }
                body.push_str("## User\n\n");
                body.push_str(text.trim_end());
                body.push_str("\n\n");
            }
            EventData::AssistantMessage(data) => {
                // Only the text blocks: no reasoning, no tool-call blocks.
                let Some(blocks) = data.message.get("content").and_then(Value::as_array) else {
                    continue;
                };
                let texts: Vec<&str> = blocks
                    .iter()
                    .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect();
                if texts.is_empty() {
                    continue;
                }
                body.push_str("## Assistant\n\n");
                body.push_str(&texts.join("\n\n"));
                body.push_str("\n\n");
            }
            EventData::ToolCall(data) => {
                body.push_str(&format!(
                    "- Tool call: `{}` — {}\n\n",
                    data.name,
                    tool_call_detail(&data.arguments)
                ));
            }
            _ => {}
        }
    }
    Ok(body)
}

/// `session/export` (the sessions task): writes [`export_markdown`] to
/// `path`. Never overwrites: the file is created with `create_new`, and a
/// name that is taken gains `-2`, `-3`, ... before its extension; the final
/// path comes back.
pub fn export_session(root: &Path, session_id: &str, path: &Path) -> Result<PathBuf, String> {
    let log = find_session_log(root, session_id)?;
    let body = export_markdown(&log)?;
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let mut candidate = path.to_path_buf();
    let mut n = 2u32;
    loop {
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(mut file) => {
                file.write_all(body.as_bytes())
                    .map_err(|e| format!("writing {}: {e}", candidate.display()))?;
                file.flush().ok();
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                candidate = numbered_variant(path, n);
                n += 1;
            }
            Err(e) => return Err(format!("creating {}: {e}", candidate.display())),
        }
    }
}

/// The name `path` with `-N` before its extension: `notes.md` becomes
/// `notes-2.md`, and a name without an extension becomes `notes-2`.
fn numbered_variant(path: &Path, n: u32) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match path.extension() {
        Some(ext) => format!("{stem}-{n}.{}", ext.to_string_lossy()),
        None => format!("{stem}-{n}"),
    };
    parent.join(name)
}

/// One line of detail for a tool call: its `description`, else its `path`,
/// `file_path` or `command` (first line), else the arguments cut at 100
/// characters. The arguments are a JSON object the tools agree on; one that
/// does not parse yields the raw string cut.
fn tool_call_detail(arguments: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(arguments) {
        for key in ["description", "path", "file_path", "command"] {
            if let Some(text) = value.get(key).and_then(Value::as_str) {
                let first_line = text.trim().lines().next().unwrap_or_default().trim();
                if !first_line.is_empty() {
                    return first_line.chars().take(100).collect();
                }
            }
        }
    }
    arguments.chars().take(100).collect()
}

/// Formats milliseconds since the Unix epoch as UTC `YYYY-MM-DD HH:MM:SS`,
/// the export's date lines. The engine has no date crate (as the app has
/// none), so the conversion is the same civil-from-days the app's clock
/// uses.
fn format_utc_ms(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let secs_of_day = secs % 86_400;
    let (year, month, mday) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{mday:02} {:02}:{:02}:{:02}",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Days since the Unix epoch to a civil date (Howard Hinnant's
/// `civil_from_days`): (year, month 1..=12, day 1..=31).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    // The era starts in March, so January and February belong to the next
    // calendar year.
    (y + i64::from(m <= 2), m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_name_ignores_a_quote_that_does_not_follow_the_word() {
        // "commit" carries a hash, not a quote near it; the quoted command on
        // a later line is the session's own text, not a commit name.
        let prompt = "(search_notice.rs, commit bd74a19)\nRun \"cargo test\" and report.";
        assert_eq!(commit_name(prompt), None);
        // The label falls to the first sentence of the prompt.
        assert_eq!(
            session_label(&[prompt.to_string()], ""),
            "(search_notice.rs, commit bd74a19)"
        );
    }

    #[test]
    fn commit_name_takes_the_commit_as_quote() {
        let prompt = "Commit as \"Window: useful sidebar rows and draggable widths\" and push.";
        assert_eq!(
            commit_name(prompt).as_deref(),
            Some("Window: useful sidebar rows and draggable widths")
        );
        assert_eq!(
            session_label(&[prompt.to_string()], ""),
            "Window: useful sidebar rows and draggable widths"
        );
    }
}
