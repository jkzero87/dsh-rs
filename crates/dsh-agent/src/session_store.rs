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
//!   the first eligible user message, trimmed and cut at 80 characters.
//!   Title rule for `source.kind`: `user/message` events with a `source.kind`
//!   other than `"user"` (injected context, and the loop's own `auto-continue`
//!   message that goes on after a reply cut by the token limit) never title a
//!   session, as dsh does; a message with no `source.kind` at all counts as
//!   user (dsh-rs always writes a source, so this only matters for hand-built
//!   logs).
//!   Entries sort by `updatedAt` (the log file's mtime) descending, ties by
//!   session id ascending.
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

use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use dsh_protocol::{EventData, Record, parse_line};
use serde_json::Value;

use crate::agent_loop::{INTERRUPTED_NOT_STARTED, INTERRUPTED_STARTED};
use crate::compaction::{CHECKPOINT_PREAMBLE, SUMMARY_CLOSE_TAG, SUMMARY_OPEN_TAG, UserLedger};
use crate::session_log::FILE_NAME;
use crate::{Message, ToolCall};

/// The title length cap: the first line of the first eligible user message,
/// cut here (characters, not bytes).
const TITLE_MAX_CHARS: usize = 80;

/// One entry of `session/list`.
pub struct SessionEntry {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    /// The header's `createdAt`, milliseconds since the epoch.
    pub created_at: u64,
    /// The log file's mtime, milliseconds since the epoch.
    pub updated_at: u64,
}

/// Every readable session under `root`, sorted by `updatedAt` descending
/// (ties: session id ascending). `cwd_filter`, when given, keeps only the
/// sessions whose header `cwd` equals it exactly. Unreadable logs, logs
/// without a header, and logs without a title-eligible user message are
/// skipped, never fatal.
pub fn list_sessions(root: &Path, cwd_filter: Option<&str>) -> Vec<SessionEntry> {
    let mut logs = Vec::new();
    collect_logs(root, &mut logs);
    logs.sort();
    let mut entries = Vec::new();
    for path in logs {
        let Some((session_id, created_at, cwd)) = read_header(&path) else {
            continue;
        };
        if let Some(filter) = cwd_filter && cwd != filter {
            continue;
        }
        let Some(title) = read_title(&path) else {
            continue;
        };
        let updated_at = std::fs::metadata(&path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|age| age.as_millis() as u64)
            .unwrap_or(0);
        entries.push(SessionEntry {
            session_id,
            title,
            cwd,
            created_at,
            updated_at,
        });
    }
    entries.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    entries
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
            Record::Header(_) => {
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
                        // which does not push them either.
                        if content.is_some() || !tool_calls.is_empty() {
                            messages.push(Message::Assistant {
                                content,
                                reasoning_content,
                                tool_calls,
                            });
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
                        // dsh closes a call only on a result of the same
                        // turn and step; a mismatched result leaves it open.
                        pending.retain(|(id, turn, step, _)| {
                            id != &tool_call_id || *turn != data.turn || *step != data.step
                        });
                    }
                    EventData::CompactionSummary(data) => {
                        apply_checkpoint(&mut messages, &mut user_ledger, data, event.seq, path)?;
                    }
                    EventData::CompactionPrune(data) => {
                        apply_prune(&mut messages, data, event.seq, path)?;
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
        closers,
        open_turn,
        open_step,
        last_seq,
        last_turn,
        user_ledger,
    })
}

/// Splices one `compaction/summary` into the replayed conversation: the
/// `shadowedRange` (dsh-rs message indices) is replaced in place by dsh-rs's
/// checkpoint message, byte-for-byte what the in-process compactor builds.
/// A range the log cannot carry (missing, malformed, backwards, or past the
/// messages seen so far) is an error naming what is missing.
fn apply_checkpoint(
    messages: &mut Vec<Message>,
    user_ledger: &mut UserLedger,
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
    // The ledger remembers where the checkpoint landed: a later compaction
    // of the resumed session must not count it as a user-typed message in
    // its tail.
    user_ledger.checkpoint_index = Some(start);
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
    messages: &mut [Message],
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
    if start != end {
        return Err(format!(
            "{}: compaction/prune at seq {seq}: shadowedRange {start}..={end} shadows \
             more than one message — a prune rewrites a single tool result",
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
    // The mode: "trim" prunes, "mask" masks. A log written before masking
    // existed carries no mode and rebuilds as a trim.
    let mode = data.extra.get("mode").and_then(Value::as_str).unwrap_or("trim");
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
fn assistant_parts(message: &Value) -> (Option<String>, String, Vec<ToolCall>) {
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
fn block_text(content: &Value) -> String {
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

/// The first non-blank line of a title-eligible user message, trimmed and
/// cut at [`TITLE_MAX_CHARS`]. `None` when the message is blank.
fn title_of(content: &Value) -> Option<String> {
    let text = block_text(content);
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(first_line.chars().take(TITLE_MAX_CHARS).collect())
}

/// The title of one log: the first `user/message` whose `source.kind` is
/// `"user"` or missing (the module docs state the rule), blank messages
/// skipped. `None` when the log has none: the session does not list.
fn read_title(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { return None };
        let Ok(Record::Event(event)) = parse_line(&line) else {
            continue;
        };
        if event.ty != "user/message" {
            continue;
        }
        let EventData::UserMessage(data) = &event.data else {
            continue;
        };
        match data.source.get("kind").and_then(Value::as_str) {
            Some("user") | None => {}
            Some(_) => continue,
        }
        if let Some(title) = title_of(&data.content) {
            return Some(title);
        }
    }
    None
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
