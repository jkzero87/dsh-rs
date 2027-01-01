//! The session writer (piece 8 step 11): one dsh-format line per event, so
//! a dsh-rs run leaves a session log the dsh readers understand.
//!
//! Format: dsh's `session.v4.jsonl`, written through the typed records of
//! [`dsh_protocol`] (reuse, never a second format definition): build the
//! typed struct, set its key skeleton to dsh's key order, [`to_line`] writes
//! it. One `write_all` per line, in append mode, so a killed run leaves a
//! log whose last line is complete. The file is plain (dsh's compression
//! `none`); no zstd here.
//!
//! Layout: `<root>/<projectKey(cwd)>/session-<uuid>/session.v4.jsonl`,
//! where `<root>` defaults to `~/.local/share/dsh-rs/sessions` and
//! `projectKey`/`encodeSegment` port dsh's `format.ts` exactly, so a
//! `/home/jkzero/dsh-rs` run lands in `--home-jkzero-dsh-rs--` like dsh's
//! own. The root is refused when it sits inside `~/.local/share/deepseek-
//! harness`: dsh-rs never writes into the dsh tree. Directories are created
//! 0700 and the log file 0600 (the open mode is umask-masked, so 0600 is
//! re-pinned with `set_permissions`, as the grep spill does).
//!
//! Failure policy: if the log cannot be opened or a write fails, one warning
//! goes to stderr and the writer goes silent; the task continues. The loop
//! never fails because of the log.
//!
//! Fields dsh records that dsh-rs has no source for are omitted, never
//! invented:
//!
//! - header: `parentSession`, `origin`, `agentPreset` (no parent, no preset);
//! - `request/header`: `provider` in config (no provider name), and
//!   `adapterDefaults` entirely;
//! - assistant message: `provider` and `replayState` in `source`, and
//!   `interrupted` on every message except the interrupted ones (piece 10
//!   step 1 records it as `true` on a stopped call's partial message);
//! - `assistant/message`: `stream` is always an empty array (dsh-rs does not
//!   record stream chunks);
//! - user message: `rpcId` and `clientTimeZone` in `source` (no client);
//! - tool result: `id` in the message (dsh-rs has no result id to record),
//!   `meta`, and the envelope `surfaceOp`/`sourceEventSeqs`;
//! - `turn/end` reasons dsh has but dsh-rs never produces: `interrupted`,
//!   `blocked`. dsh-rs adds one kind dsh does not have, `step-limit`, for
//!   [`crate::agent_loop::Stop::StepLimit`]; `aborted` is produced by
//!   `session/interrupt` (piece 10 step 1) with dsh's user-cancel reason.
//!
//! Message ids (`user/message` `id`, assistant `id`) are generated v4 uuids:
//! dsh generates them per message too, and dsh-rs has no inbox to take ids
//! from. The `user/message` id would be empty only if `/dev/urandom` could
//! not be read, which already failed the log open.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::cell::RefCell;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use dsh_protocol::{
    ApprovalAskedData, ApprovalDecidedData, AssistantMessageData, CompactionEndData,
    CompactionPruneData, CompactionStartData, CompactionSummaryData, Event, EventData, Extra,
    Record, SessionHeader, SessionRecordType, Skeleton, StepEndData, StepStartData, ToolCallData,
    ToolResultData, TurnEndData, TurnEndReason, TurnStartData, Usage, UserMessageData, to_line,
};
use serde_json::{Value, json};

use crate::agent_loop::{ApprovalAskInfo, ApprovalRecord, DecidedBy, RetryRecord, SessionLog, TurnEnd};
use crate::conversation::{split_tokens, ContextParts};
use crate::ToolCall;
use crate::compaction::Batch;
use crate::forget::{APPLIED_MODE, CardKind};
use crate::notebook::{FINDINGS_EVENT, Notebook};
use dsh_llm::{Block, Turn};

/// The dsh format generation this writer produces.
const VERSION: u64 = 4;
/// The log file name inside a session directory.
/// The log file name inside a session directory. The store (piece 10 step
/// 4a) walks the root for this name; one definition, both users.
pub const FILE_NAME: &str = "session.v4.jsonl";
/// The default session root under the home directory.
const DEFAULT_ROOT: &str = ".local/share/dsh-rs/sessions";
/// The dsh tree dsh-rs must never write into.
const DSH_TREE: &str = ".local/share/deepseek-harness";

/// What one run tells the writer about itself.
pub struct WriterOptions<'a> {
    /// The session root; `None` selects `~/.local/share/dsh-rs/sessions`.
    pub sessions_root: Option<&'a Path>,
    /// The run's working directory: the header `cwd` and the project
    /// directory key. Must be absolute.
    pub cwd: &'a Path,
    /// The model name, recorded in the request header and the assistant
    /// message source.
    pub model: &'a str,
    /// The reasoning effort of the run.
    pub reasoning_effort: &'a str,
    /// The token budget of the run, as `maxTokens`.
    pub max_completion_tokens: u32,
    /// The session id the client sent with the prompt (piece 10 step 4b).
    /// When it has the `session-<uuid v4>` form the log takes it as its id,
    /// so the client's id and the listing agree; any other value (or `None`)
    /// leaves the id to [`build`], which generates a fresh v4 uuid.
    pub session_id: Option<&'a str>,
}

/// Whether `id` is a session id in the form `session-<uuid v4>`: the prefix
/// plus 8-4-4-4-12 hex digits with version nibble `4` and variant nibble
/// one of `8`, `9`, `a`, `b` (piece 10 step 4b).
pub fn is_session_v4_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("session-") else {
        return false;
    };
    let bytes = rest.as_bytes();
    // 36 characters: 8-4-4-4-12 with hyphens at 8, 13, 18, 23.
    if bytes.len() != 36 {
        return false;
    }
    for (i, b) in bytes.iter().enumerate() {
        let hyphen = matches!(i, 8 | 13 | 18 | 23);
        if hyphen {
            if *b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    // Version 4: the first nibble of the third group.
    if bytes[14] != b'4' {
        return false;
    }
    // Variant: the first nibble of the fourth group is 8, 9, a or b.
    matches!(bytes[19], b'8' | b'9' | b'a' | b'b')
}

/// What [`SessionWriter::attach`] needs to resume one existing log: its
/// path, the seq to continue after, and the head the resumed conversation
/// runs on (the writer records the model in every `request/header`, so the
/// resumed head is the client's current one).
pub struct AttachOptions<'a> {
    /// The existing `session.v4.jsonl`, found by
    /// [`crate::session_store::find_session_log`].
    pub path: &'a Path,
    /// The highest event seq in the log; the first written event is the one
    /// after it.
    pub last_seq: u64,
    pub model: &'a str,
    pub reasoning_effort: &'a str,
    pub max_completion_tokens: u32,
}

/// The per-line callback a [`SessionWriter`] streams events to (piece 8 step
/// 13): the event line without its trailing newline, built once by the
/// writer, so the log and the listener see the same bytes.
type LineListener = Box<dyn FnMut(&str)>;

/// The session writer: owns the log file and appends one line per event.
///
/// Implements [`SessionLog`], the hook [`crate::agent_loop::run_logged`]
/// calls at the points dsh records its events. A writer whose log could not
/// be opened is silent: every method is a no-op and [`SessionWriter::path`]
/// returns `None`.
pub struct SessionWriter {
    /// The open log file; `None` once the log failed (open or write).
    file: Option<File>,
    /// The log path, for the run to print at the end.
    path: Option<PathBuf>,
    /// The next event seq; events start at 0, the header carries no seq.
    seq: u64,
    /// Whether `request/header` was already written (once per run).
    header_logged: bool,
    model: String,
    reasoning_effort: String,
    max_completion_tokens: u32,
    /// The listener every event line goes to, in addition to the log file
    /// (piece 8 step 13): `serve` streams each line to the client as a
    /// `session.event` notification. Set once, after `open`.
    listener: Option<LineListener>,
    /// The session notebook, when it is on: a fold of the logged events.
    notebook: Option<Rc<RefCell<Notebook>>>,
}

impl SessionWriter {
    /// Opens the log for one run and writes the session header.
    ///
    /// On any failure (root inside the dsh tree, no home, no urandom,
    /// directory or file errors) prints one warning to stderr and returns a
    /// silent writer: the task continues without a log.
    pub fn open(options: WriterOptions) -> SessionWriter {
        match build(options) {
            Ok(writer) => writer,
            Err(e) => {
                eprintln!("dsh-rs: session log disabled: {e}");
                SessionWriter::silent()
            }
        }
    }
}

/// The failure detail of [`SessionWriter::open`]: resolves the root, guards
/// the dsh tree, creates the session directory, opens the log 0600 and
/// writes the session header.
fn build(options: WriterOptions) -> Result<SessionWriter, String> {
    let root = resolve_root(options.sessions_root)?;

    let cwd = options.cwd;
    // Piece 10 step 4b: a client that sent a `session-<uuid v4>` sessionId
    // keeps its own id for the log, so `session/list` shows the id the
    // client already knows. Any other id (or none) gets a fresh uuid.
    let session_id = match options.session_id {
        Some(id) if is_session_v4_id(id) => id.to_string(),
        _ => format!(
            "session-{}",
            uuid_v4().ok_or("cannot read /dev/urandom for a session id")?
        ),
    };
    let session_dir = root
        .join(project_key(&cwd.to_string_lossy()))
        .join(encode_segment(&session_id));
    ensure_dir_0700(&session_dir)?;

    let file_path = session_dir.join(FILE_NAME);
    let mut file = OpenOptions::new()
        .create(true)
        // Append implies write.
        .append(true)
        .mode(0o600)
        .open(&file_path)
        .map_err(|e| format!("opening {}: {e}", file_path.display()))?;
    // The lock the resume path checks: a new writer holds the log for as
    // long as it lives, so no second process can resume (or open) the same
    // session while this one runs. A new session's directory carries a fresh
    // uuid (piece 10 step 4b: the client's own `session-<uuid v4>` id when it
    // sent one), so this cannot conflict in practice; a failure falls back
    // to the silent writer like any other open failure.
    if let Err(e) = file.try_lock() {
        return Err(format!(
            "session log {} is open in another process: {e}",
            file_path.display()
        ));
    }
    // The create mode is masked by umask; pin 0600 like the grep spill does.
    if file.set_permissions(std::fs::Permissions::from_mode(0o600)).is_err() {
        return Err(format!("setting 0600 on {}: permission failed", file_path.display()));
    }

    let header = Record::Header(Box::new(SessionHeader {
        record_type: SessionRecordType::Session,
        version: VERSION,
        id: session_id,
        created_at: now_ms(),
        cwd: Some(cwd.to_string_lossy().into_owned()),
        // No parent session, no origin, no preset: dsh-rs has none.
        parent_session: None,
        is_seeded: false,
        origin: None,
        delegation_depth: Some(0),
        agent_preset: None,
        extra: Extra::new(),
        keys: vec![
            "type".into(),
            "version".into(),
            "id".into(),
            "createdAt".into(),
            "cwd".into(),
            "isSeeded".into(),
            "delegationDepth".into(),
        ],
    }));
    let mut line = to_line(&header);
    line.push('\n');
    file.write_all(line.as_bytes())
        .map_err(|e| format!("writing the header to {}: {e}", file_path.display()))?;

    Ok(SessionWriter {
        file: Some(file),
        path: Some(file_path),
        seq: 0,
        header_logged: false,
        model: options.model.to_string(),
        reasoning_effort: options.reasoning_effort.to_string(),
        max_completion_tokens: options.max_completion_tokens,
        listener: None,
        notebook: None,
    })
}

impl SessionWriter {
    /// Resumes an existing log (piece 10 step 4a): opens it for append,
    /// takes its file lock, continues the seq after `last_seq`, and writes
    /// no second header — the header the killed writer left is the session's
    /// one and only header.
    ///
    /// The lock is `flock(LOCK_EX | LOCK_NB)` on the open file description:
    /// it is held for as long as the writer lives (the whole `serve` process,
    /// since the runtime keeps the writer) and released when the process
    /// exits. A second server — even in the same process, where two open
    /// file descriptions conflict — that resumes the same session gets a
    /// clear error here instead of two writers interleaving lines.
    pub fn attach(options: AttachOptions) -> Result<SessionWriter, String> {
        let file = OpenOptions::new()
            // Append implies write; the log keeps its size and gains lines.
            .append(true)
            .open(options.path)
            .map_err(|e| format!("opening {}: {e}", options.path.display()))?;
        if let Err(e) = file.try_lock() {
            return Err(format!(
                "session log {} is open in another process: {e}",
                options.path.display()
            ));
        }
        Ok(SessionWriter {
            file: Some(file),
            path: Some(options.path.to_path_buf()),
            // The seq continues after the killed writer's last event.
            seq: options.last_seq + 1,
            // No second header: `turn_start` resets this flag so the next
            // turn logs its `request/header` like any continuing session.
            header_logged: true,
            model: options.model.to_string(),
            reasoning_effort: options.reasoning_effort.to_string(),
            max_completion_tokens: options.max_completion_tokens,
            listener: None,
            notebook: None,
        })
    }

    /// A writer with no log: every method is a no-op, `path` is `None`.
    fn silent() -> SessionWriter {
        SessionWriter {
            file: None,
            path: None,
            seq: 0,
            header_logged: true,
            model: String::new(),
            reasoning_effort: String::new(),
            max_completion_tokens: 0,
            listener: None,
            notebook: None,
        }
    }

    /// The log path, when the log is open. The run prints it at the end.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Streams every event line to `listener` in addition to the log file:
    /// the listener receives the line without its trailing newline, built
    /// once by the writer, so the log and the listener see the same bytes.
    /// The header line never reaches it.
    pub fn set_listener(&mut self, listener: LineListener) {
        self.listener = Some(listener);
    }

    /// Folds every event this writer logs into the session's notebook too,
    /// the same fold a resume runs over the log. Without one nothing changes.
    pub fn set_notebook(&mut self, notebook: Option<Rc<RefCell<Notebook>>>) {
        self.notebook = notebook;
    }

    /// Piece 10 step 6: the effort the next turn's `request/header` records.
    /// The flag reset in `turn_start` makes the writer log the header again
    /// on the next turn, so a session that changed its effort mid-run logs
    /// the new value from that turn on.
    pub fn set_reasoning_effort(&mut self, effort: &str) {
        self.reasoning_effort = effort.to_string();
    }

    /// Writes one record as one line. A write failure warns once on stderr
    /// and silences the writer: the task never fails on the log.
    fn emit(&mut self, record: Record) {
        let mut line = to_line(&record);
        if let Some(file) = self.file.as_mut() {
            line.push('\n');
            if let Err(e) = file.write_all(line.as_bytes()) {
                eprintln!("dsh-rs: session log write failed, logging stopped: {e}");
                self.file = None;
            }
        }
        // The listener fires even with no log file: `serve` streams every
        // event to the client whether or not the log opened.
        if let Some(listener) = self.listener.as_mut() {
            listener(&line);
        }
    }

    /// Builds one event record and writes it: envelope keys in dsh's order
    /// (`type`, `seq`, `time`, `data`), seq from the writer's counter, time
    /// now in milliseconds.
    fn event(&mut self, ty: &str, data: EventData, data_keys: Vec<String>) {
        if let Some(notebook) = &self.notebook {
            notebook.borrow_mut().fold(ty, &data);
        }
        let seq = self.seq;
        self.seq += 1;
        let record = Record::Event(Box::new(Event {
            ty: ty.to_string(),
            seq,
            time: now_ms(),
            data,
            extra: Extra::new(),
            top_keys: vec![
                "type".into(),
                "seq".into(),
                "time".into(),
                "data".into(),
            ],
            data_keys,
        }));
        self.emit(record);
    }

    /// A pair event (two-agent turn): a dsh-rs own `pair/*` type, the data
    /// raw with the agent and the task the wire line rides on added to it,
    /// in the data's own key order. The listener streams every logged line
    /// as `session.event`, so these reach the client too; the replay skips
    /// every `pair/` event ([`crate::session_store::replay_log`]).
    pub fn pair_event(&mut self, ty: &str, agent: &str, task: Option<usize>, mut data: Value) {
        if let Some(object) = data.as_object_mut() {
            object.insert("agent".to_string(), json!(agent));
            object.insert(
                "task".to_string(),
                match task {
                    Some(task) => json!(task),
                    None => Value::Null,
                },
            );
        }
        let keys: Vec<String> = data
            .as_object()
            .map(|object| object.keys().cloned().collect())
            .unwrap_or_default();
        self.event(ty, EventData::Unknown(data), keys);
    }

    /// The one assistant message of a pair turn: the pair's final text as a
    /// single text block, the turn's reply in the log the way a model turn's
    /// reply is, so a resumed session keeps it and the next prompt knows
    /// what was done. A pair turn has no steps: the message carries step 0.
    pub fn pair_assistant_message(&mut self, turn: u64, text: &str) {
        let message = json!({
            "role": "assistant",
            "content": [{"type": "text", "text": text}],
            // No provider and no replayState: dsh-rs has neither.
            "source": {"kind": "model", "model": self.model},
            "id": uuid_v4().unwrap_or_default(),
        });
        let data_keys = vec![
            "turn".into(),
            "step".into(),
            "message".into(),
            // Not interrupted: the pair's final text is the whole reply, and
            // an abort rides the turn/end reason. stream is empty: dsh-rs
            // does not record chunks.
            "stream".into(),
        ];
        let data = AssistantMessageData {
            turn,
            step: 0,
            message,
            usage: None,
            interrupted: None,
            stream: json!([]),
            extra: Extra::new(),
            keys: data_keys.clone(),
        };
        self.event("assistant/message", EventData::AssistantMessage(data), data_keys);
    }
}

impl SessionLog for SessionWriter {
    fn turn_start(&mut self, turn: u64) {
        // dsh logs `request/header` once per turn: each turn's sequence is
        // turn/start, the inbox user messages, request/header, then the
        // steps. Reset the once-per-run flag so a continuing session (serve)
        // logs the header again on its next turn; a single-turn run (exec)
        // calls turn_start once, so this changes nothing for it.
        self.header_logged = false;
        let data = TurnStartData {
            turn,
            extra: Extra::new(),
            keys: vec!["turn".into()],
        };
        self.event("turn/start", EventData::TurnStart(data), vec!["turn".into()]);
    }

    fn user_message(&mut self, _turn: u64, content: &str, kind: &str) {
        let data = UserMessageData {
            role: "user".into(),
            content: json!([{"type": "text", "text": content}]),
            // No rpcId or clientTimeZone: dsh-rs has no client.
            // `kind` is dsh's source vocabulary: "user" for what the user
            // typed, producer kinds for injected context (agent-instructions,
            // runtime-context, time-context). Consumers hide by it.
            source: json!({"kind": kind}),
            id: uuid_v4().unwrap_or_default(),
            extra: Extra::new(),
            keys: vec![
                "content".into(),
                "source".into(),
                "role".into(),
                "id".into(),
            ],
        };
        self.event(
            "user/message",
            EventData::UserMessage(data),
            vec!["content".into(), "source".into(), "role".into(), "id".into()],
        );
    }

    fn request_header(&mut self) {
        if self.header_logged {
            return;
        }
        self.header_logged = true;
        // No provider in the config and no adapterDefaults: dsh-rs has
        // neither. Tools keep dsh's entry shape: name, description,
        // parameters.
        let tools_json: Value =
            serde_json::from_str(include_str!("assets/tools.json")).expect("tools.json is JSON");
        let tools = tools_json
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .map(|tool| {
                        let function = &tool["function"];
                        json!({
                            "name": function["name"],
                            "description": function["description"],
                            "parameters": function["parameters"],
                        })
                    })
                    .collect::<Vec<Value>>()
            })
            .unwrap_or_default();
        let data = json!({
            "header": {
                "config": {
                    "model": self.model,
                    "reasoningEffort": self.reasoning_effort,
                    "maxTokens": self.max_completion_tokens,
                },
                "tools": tools,
            },
            // dsh-rs always starts a new session, so the reason is always
            // the initial one.
            "reason": "initial",
        });
        self.event(
            "request/header",
            EventData::Unknown(data),
            vec!["header".into(), "reason".into()],
        );
    }

    fn step_start(&mut self, turn: u64, step: u64) {
        let data = StepStartData {
            turn,
            step,
            extra: Extra::new(),
            keys: vec!["turn".into(), "step".into()],
        };
        self.event(
            "step/start",
            EventData::StepStart(data),
            vec!["turn".into(), "step".into()],
        );
    }

    fn assistant_message(&mut self, turn: u64, step: u64, reply: &Turn) {
        // Content blocks in stream order, as dsh records them.
        let content: Vec<Value> = reply
            .content
            .iter()
            .map(|block| match block {
                Block::Reasoning(text) => json!({"type": "reasoning", "text": text}),
                Block::Text(text) => json!({"type": "text", "text": text}),
                Block::ToolCall {
                    id, name, arguments,
                } => json!({"type": "tool-call", "id": id, "name": name, "arguments": arguments}),
            })
            .collect();
        let message = json!({
            "role": "assistant",
            "content": content,
            // No provider and no replayState: dsh-rs has neither.
            "source": {"kind": "model", "model": self.model},
            "id": uuid_v4().unwrap_or_default(),
        });
        let usage = usage_of(&reply.usage);
        let mut data_keys = vec![
            "turn".into(),
            "step".into(),
            "message".into(),
        ];
        if usage.is_some() {
            data_keys.push("usage".into());
        }
        // Not interrupted: only [`SessionLog::assistant_interrupted`] marks
        // a message as such. stream is empty: dsh-rs does not record chunks.
        data_keys.push("stream".into());
        let data = AssistantMessageData {
            turn,
            step,
            message,
            usage,
            interrupted: None,
            stream: json!([]),
            extra: Extra::new(),
            keys: data_keys.clone(),
        };
        self.event("assistant/message", EventData::AssistantMessage(data), data_keys);
    }

    // The task (2026-12-24) adds `results` to `context_parts`: eight
    // arguments are what the event needs.
    #[allow(clippy::too_many_arguments)]
    fn context_parts(
        &mut self,
        turn: u64,
        step: u64,
        total: u64,
        compact_at: u64,
        window: u64,
        parts: &ContextParts,
        results: &[(usize, usize)],
    ) {
        // The context count (this task): a dsh-rs-only event of its own,
        // after the `assistant/message` of the reply it prices. `parts` are
        // the whole tokens per category, in proportion to the bytes of the
        // request the reply answered, and they add up exactly to `total`.
        let tokens = split_tokens(parts, total);
        // What weighs the most in the context now: the tool results of the
        // conversation, grouped by their label and summed in bytes, the six
        // largest first, each priced in tokens the same way the parts are —
        // its bytes over the whole request's bytes, times `total`. Only what
        // stands in the context counts: a result a prune cut or turned into
        // a card weighs what is left of it. Without a notebook there are no
        // labels: the list is empty.
        let mut largest: Vec<Value> = Vec::new();
        if let Some(notebook) = &self.notebook {
            let borrowed = notebook.borrow();
            let ledger = borrowed.ledger();
            let mut bytes_by_label: Vec<(String, usize)> = Vec::new();
            for (index, bytes) in results {
                if let Some(label) = ledger.label(*index) {
                    match bytes_by_label.iter_mut().find(|(name, _)| name == &label) {
                        Some(entry) => entry.1 += bytes,
                        None => bytes_by_label.push((label, *bytes)),
                    }
                }
            }
            // The whole request's bytes: the six figures of `parts` add up
            // to them (piece 9), and the engine keeps a tail, so never zero.
            let request_bytes = parts.rules
                + parts.yours
                + parts.notes
                + parts.thinking
                + parts.actions
                + parts.files;
            bytes_by_label.sort_by_key(|entry| std::cmp::Reverse(entry.1));
            bytes_by_label.truncate(6);
            largest = bytes_by_label
                .into_iter()
                .map(|(label, bytes)| {
                    json!({"label": label, "tokens": bytes as u64 * total / request_bytes as u64})
                })
                .collect();
        }
        self.event(
            "context/parts",
            EventData::Unknown(json!({
                "turn": turn,
                "step": step,
                "total": total,
                "compactAt": compact_at,
                "window": window,
                "parts": {
                    "files": tokens.files,
                    "thinking": tokens.thinking,
                    "actions": tokens.actions,
                    "yours": tokens.yours,
                    "notes": tokens.notes,
                    "rules": tokens.rules,
                },
                "largest": largest,
            })),
            vec![
                "turn".into(),
                "step".into(),
                "total".into(),
                "compactAt".into(),
                "window".into(),
                "parts".into(),
                "largest".into(),
            ],
        );
    }

    fn assistant_interrupted(&mut self, turn: u64, step: u64, reasoning: &str, text: &str) {
        // dsh's shape for an interrupted assistant message (agent.ts): the
        // partial blocks in stream order — reasoning first, then text — no
        // tool calls, no usage (the call never reached the usage chunk),
        // and `interrupted: true`.
        let mut content: Vec<Value> = Vec::new();
        if !reasoning.is_empty() {
            content.push(json!({"type": "reasoning", "text": reasoning}));
        }
        if !text.is_empty() {
            content.push(json!({"type": "text", "text": text}));
        }
        let message = json!({
            "role": "assistant",
            "content": content,
            // No provider and no replayState: dsh-rs has neither.
            "source": {"kind": "model", "model": self.model},
            "id": uuid_v4().unwrap_or_default(),
        });
        let data_keys = vec![
            "turn".into(),
            "step".into(),
            "message".into(),
            "interrupted".into(),
            "stream".into(),
        ];
        let data = AssistantMessageData {
            turn,
            step,
            message,
            usage: None,
            interrupted: Some(true),
            stream: json!([]),
            extra: Extra::new(),
            keys: data_keys.clone(),
        };
        self.event("assistant/message", EventData::AssistantMessage(data), data_keys);
    }

    fn tool_call(&mut self, turn: u64, step: u64, call: &ToolCall) {
        let data = ToolCallData {
            turn,
            step,
            call_id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            extra: Extra::new(),
            keys: vec![
                "turn".into(),
                "step".into(),
                "callId".into(),
                "name".into(),
                "arguments".into(),
            ],
        };
        self.event(
            "tool/call",
            EventData::ToolCall(data),
            vec![
                "turn".into(),
                "step".into(),
                "callId".into(),
                "name".into(),
                "arguments".into(),
            ],
        );
    }

    fn tool_result(
        &mut self,
        turn: u64,
        step: u64,
        call_id: &str,
        content: &str,
        is_error: bool,
    ) {
        // dsh's createToolResultMessage shape: the message always carries
        // `isError` (llm/message.ts). No `id` in the message and no meta:
        // dsh-rs has no result id to record.
        let message = json!({
            "role": "tool",
            "source": {"kind": "tool", "callId": call_id},
            "toolCallId": call_id,
            "content": [{"type": "text", "text": content}],
            "isError": is_error,
        });
        let data = ToolResultData {
            turn,
            step,
            message,
            error: None,
            meta: None,
            extra: Extra::new(),
            keys: vec!["turn".into(), "step".into(), "message".into()],
        };
        self.event(
            "tool/result",
            EventData::ToolResult(data),
            vec!["turn".into(), "step".into(), "message".into()],
        );
    }

    fn approval_asked(&mut self, ask: &ApprovalAskInfo) {
        // dsh's approval/asked shape (user-approval/src/index.ts): the id,
        // the tool name, the call id the ask attaches to, and the audit
        // reason. dsh-rs always has a call id and a reason. This task: the
        // event is written at the moment the question is shown to the user,
        // not at the call's end, so the wait for the answer is the gap to
        // the `approval/decided` that follows it.
        let keys: Vec<String> =
            ["id", "toolName", "callId", "reason"].iter().map(|k| k.to_string()).collect();
        let data = ApprovalAskedData {
            id: ask.id.clone(),
            tool_name: ask.tool_name.clone(),
            call_id: Some(ask.call_id.clone()),
            reason: Some(ask.reason.clone()),
            extra: Extra::new(),
            keys: keys.clone(),
        };
        self.event("approval/asked", EventData::ApprovalAsked(data), keys);
    }

    fn approval_decided(&mut self, record: &ApprovalRecord) {
        // dsh's approval/decided shape is { id, outcome }; dsh-rs adds
        // `decidedBy` (judge / user / no-terminal) and, for a judge
        // decision, the exact `rule` the judge claimed the ask with.
        let mut extra = Extra::new();
        extra.insert(
            "decidedBy".to_string(),
            Value::String(record.decided_by.as_str().to_string()),
        );
        let mut keys: Vec<String> =
            ["id", "outcome", "decidedBy"].iter().map(|k| k.to_string()).collect();
        if let DecidedBy::Judge(rule) = &record.decided_by {
            extra.insert("rule".to_string(), Value::String(rule.clone()));
            keys.push("rule".to_string());
        }
        let data = ApprovalDecidedData {
            id: record.id.clone(),
            outcome: record.outcome.as_str().to_string(),
            extra,
            keys: keys.clone(),
        };
        self.event("approval/decided", EventData::ApprovalDecided(data), keys);
    }

    fn job_event(&mut self, ty: &str, data: &Value) {
        // Job lifecycle events (piece: background commands), dsh's
        // `job/registered` and `job/settled` shapes: the data rides raw, and
        // the data keys ride the event in the order the registry built them
        // (serde_json keeps insertion order here).
        let keys: Vec<String> = data
            .as_object()
            .map(|object| object.keys().cloned().collect())
            .unwrap_or_default();
        self.event(ty, EventData::Unknown(data.clone()), keys);
    }

    fn compaction_start(&mut self, turn: u64, compaction_id: &str) {
        // dsh's shape: { compactionId, turn } (region.ts's transaction start;
        // no sourceCommandId — dsh-rs has no source command).
        let data = CompactionStartData {
            compaction_id: compaction_id.to_string(),
            source_command_id: None,
            turn: Some(turn),
            extra: Extra::new(),
            keys: vec!["compactionId".into(), "turn".into()],
        };
        self.event(
            "compaction/start",
            EventData::CompactionStart(data),
            vec!["compactionId".into(), "turn".into()],
        );
    }

    fn compaction_summary(
        &mut self,
        compaction_id: &str,
        summary: &str,
        shadowed_first: u64,
        shadowed_last: u64,
        shadowed_token_count: u64,
        max_tokens: u64,
        usage: &Value,
        user_block: &str,
    ) {
        // dsh records the summary as text blocks; dsh-rs produces one text
        // block per checkpoint. `rawOutput`, `llmStreamCall`, `provider`,
        // `model` and `diagnostics` are omitted: dsh-rs has no source for
        // them. `shadowedRange`/`shadowedSeqs` carry the conversation's
        // message indices (dsh carries session seqs).
        //
        // Piece 9b: the checkpoint's verbatim user-messages block rides
        // along as `userMessagesBlock`, a dsh-rs-only field dsh readers
        // ignore, so a resumed session rebuilds its checkpoints
        // byte-identically. Absent when the block is empty.
        let mut extra = Extra::new();
        extra.insert(
            "summary".to_string(),
            json!([{"type": "text", "text": summary}]),
        );
        let mut keys: Vec<String> = vec!["compactionId".into(), "summary".into()];
        if !user_block.is_empty() {
            extra.insert("userMessagesBlock".to_string(), json!(user_block));
            keys.push("userMessagesBlock".into());
        }
        keys.extend([
            "shadowedRange".into(),
            "shadowedSeqs".into(),
            "shadowedTokenCount".into(),
            "maxTokens".into(),
            "usage".into(),
        ]);
        let data = CompactionSummaryData {
            compaction_id: compaction_id.to_string(),
            source_command_id: None,
            shadowed_range: json!({"start": shadowed_first, "end": shadowed_last}),
            shadowed_seqs: json!((shadowed_first..=shadowed_last).collect::<Vec<u64>>()),
            shadowed_token_count,
            max_tokens,
            usage: usage_of(usage),
            extra,
            keys: keys.clone(),
        };
        self.event(
            "compaction/summary",
            EventData::CompactionSummary(data),
            keys,
        );
    }

    fn compaction_findings(&mut self, compaction_id: &str, findings: &Value) {
        // A dsh-rs-only event, before the `compaction/summary` it belongs to:
        // the summary's text goes without the block, so a resumed session
        // rebuilds the same checkpoint and the same notebook.
        self.event(
            FINDINGS_EVENT,
            EventData::Unknown(json!({"compactionId": compaction_id, "findings": findings})),
            vec!["compactionId".into(), "findings".into()],
        );
    }

    fn compaction_end(&mut self, turn: u64, compaction_id: &str) {
        let data = CompactionEndData {
            compaction_id: compaction_id.to_string(),
            source_command_id: None,
            turn: Some(turn),
            extra: Extra::new(),
            keys: vec!["compactionId".into(), "turn".into()],
        };
        self.event(
            "compaction/end",
            EventData::CompactionEnd(data),
            vec!["compactionId".into(), "turn".into()],
        );
    }

    fn compaction_end_error(&mut self, turn: u64, compaction_id: &str, error: &str) {
        // A transaction whose every summary was rejected closes with dsh's
        // `compaction/end` carrying an `error` (region.ts closes the
        // transaction with the failure).
        let mut extra = Extra::new();
        extra.insert("error".to_string(), json!(error));
        let data = CompactionEndData {
            compaction_id: compaction_id.to_string(),
            source_command_id: None,
            turn: Some(turn),
            extra,
            keys: vec!["compactionId".into(), "turn".into(), "error".into()],
        };
        self.event(
            "compaction/end",
            EventData::CompactionEnd(data),
            vec!["compactionId".into(), "turn".into(), "error".into()],
        );
    }

    fn compaction_prune(
        &mut self,
        message_index: u64,
        shadowed_token_count: u64,
        head_chars: u64,
        tail_chars: u64,
        mode: &str,
    ) {
        // Piece 9c: dsh's shadow-price event for one rewritten tool result
        // (compaction-tool-result-pruner's `compaction/prune`). dsh carries
        // session seqs; dsh-rs carries the conversation's message indices,
        // as `compaction/summary` does. `mode` ("trim" or "mask"),
        // `headChars` and `tailChars` are dsh-rs-only fields dsh readers
        // ignore, so a resumed session rebuilds the rewritten message
        // byte-identically. The log keeps the full original `tool/result` —
        // dsh replaces the event, dsh-rs does not (a documented divergence).
        let mut extra = Extra::new();
        extra.insert("mode".to_string(), json!(mode));
        extra.insert("headChars".to_string(), json!(head_chars));
        extra.insert("tailChars".to_string(), json!(tail_chars));
        let keys: Vec<String> = vec![
            "shadowedRange".into(),
            "shadowedSeqs".into(),
            "shadowedTokenCount".into(),
            "mode".into(),
            "headChars".into(),
            "tailChars".into(),
        ];
        let data = CompactionPruneData {
            shadowed_range: json!({"start": message_index, "end": message_index}),
            shadowed_seqs: json!([message_index]),
            shadowed_token_count,
            extra,
            keys: keys.clone(),
        };
        self.event("compaction/prune", EventData::CompactionPrune(data), keys);
    }

    fn compaction_rewrite(
        &mut self,
        message_index: u64,
        shadowed_token_count: u64,
        mode: &str,
        content: &str,
        lines: &[(usize, usize)],
    ) {
        let mut extra = Extra::new();
        extra.insert("mode".to_string(), json!(mode));
        extra.insert("content".to_string(), json!(content));
        extra.insert("kept".to_string(), json!(lines));
        let keys: Vec<String> = [
            "shadowedRange",
            "shadowedSeqs",
            "shadowedTokenCount",
            "mode",
            "content",
            "kept",
        ]
        .map(String::from)
        .to_vec();
        let data = CompactionPruneData {
            shadowed_range: json!({"start": message_index, "end": message_index}),
            shadowed_seqs: json!([message_index]),
            shadowed_token_count,
            extra,
            keys: keys.clone(),
        };
        self.event("compaction/prune", EventData::CompactionPrune(data), keys);
    }

    fn compaction_fold(&mut self, first: u64, last: u64, shadowed_token_count: u64, note: &str) {
        // The fold of applied edits (2026-12-26): a `compaction/prune` that
        // carries the whole folded range — `first` and `last` in the
        // `shadowedRange` — and the note's text, because one user note
        // replaces the range and no budget rebuilds it. The log keeps the full
        // original assistant messages and tool results, so a resumed session
        // rebuilds the fold from the range and the note.
        let mut extra = Extra::new();
        extra.insert("mode".to_string(), json!(APPLIED_MODE));
        extra.insert("note".to_string(), json!(note));
        let keys: Vec<String> =
            ["shadowedRange", "shadowedSeqs", "shadowedTokenCount", "mode", "note"]
                .map(String::from)
                .to_vec();
        let data = CompactionPruneData {
            shadowed_range: json!({"start": first, "end": last}),
            shadowed_seqs: json!((first..=last).collect::<Vec<u64>>()),
            shadowed_token_count,
            extra,
            keys: keys.clone(),
        };
        self.event("compaction/prune", EventData::CompactionPrune(data), keys);
    }

    fn compaction_batch(&mut self, batch: &Batch) {
        let fields = [
            ("targetShare", json!(batch.target_share)),
            ("thoughts", json!(batch.thoughts)),
            ("results", json!(batch.results)),
            (
                "cards",
                json!(match batch.cards {
                    CardKind::Signatures => "signatures",
                    CardKind::UsedLines => "used-lines",
                }),
            ),
            ("usedLines", json!(batch.used_lines)),
            ("usedChars", json!(batch.used_chars)),
            ("folded", json!(batch.folded)),
            ("usedLetGo", json!(batch.used_let_go)),
            ("pinnedLetGo", json!(batch.pinned_let_go)),
            ("note", json!(batch.note)),
            ("noteLines", json!(batch.note_lines)),
            ("noteMs", json!(batch.note_ms)),
            ("stepsSinceLast", json!(batch.steps_since_last)),
            ("tokensBefore", json!(batch.tokens_before)),
            ("tokensAfter", json!(batch.tokens_after)),
        ];
        let keys = fields.iter().map(|(key, _)| key.to_string()).collect();
        let data = fields.into_iter().map(|(key, value)| (key.to_string(), value)).collect();
        self.event("compaction/batch", EventData::Unknown(Value::Object(data)), keys);
    }

    fn llm_retry(&mut self, turn: u64, step: u64, record: &RetryRecord) {
        // Piece 9d: one `llm/retry` per failed model attempt the live model
        // retried. dsh's llm-retry plugin writes the event before the wait;
        // dsh-rs's model records the attempts and the loop writes them after
        // the call, in the same order, the last attempt's failure included.
        // `failure` carries the message; the other dsh fields (provider,
        // policyKey, retryId, mode) have no dsh-rs source. Untyped: the
        // replay ignores events it has no typed handler for.
        let data = json!({
            "turn": turn,
            "step": step,
            "retry": record.retry,
            "maxRetries": record.max_retries,
            "delayMs": record.delay_ms,
            "failure": {"message": record.failure},
        });
        self.event(
            "llm/retry",
            EventData::Unknown(data),
            vec![
                "turn".into(),
                "step".into(),
                "retry".into(),
                "maxRetries".into(),
                "delayMs".into(),
                "failure".into(),
            ],
        );
    }

    fn step_end(&mut self, turn: u64, step: u64) {
        let data = StepEndData {
            turn,
            step,
            extra: Extra::new(),
            keys: vec!["turn".into(), "step".into()],
        };
        self.event(
            "step/end",
            EventData::StepEnd(data),
            vec!["turn".into(), "step".into()],
        );
    }

    fn turn_end(&mut self, turn: u64, end: TurnEnd) {
        let (kind, extra, keys) = match end {
            TurnEnd::Completed => ("completed", Extra::new(), vec!["kind".into()]),
            TurnEnd::MaxTokens => ("max-tokens", Extra::new(), vec!["kind".into()]),
            // dsh has no step limit; this kind is dsh-rs's own.
            TurnEnd::StepLimit => ("step-limit", Extra::new(), vec!["kind".into()]),
            TurnEnd::Error(message) => {
                // dsh's shape for a non-LlmError failure: the message and
                // code UNKNOWN (agent.ts, turn/end error reason).
                let mut extra = Extra::new();
                extra.insert(
                    "error".into(),
                    json!({"message": message, "code": "UNKNOWN"}),
                );
                ("error", extra, vec!["kind".into(), "error".into()])
            }
            TurnEnd::Aborted => {
                // dsh's reason for a user-initiated stop (agent.ts, abort
                // reason { kind: 'user' }): session/interrupt (piece 10).
                let mut extra = Extra::new();
                extra.insert("reason".into(), json!({"kind": "user"}));
                ("aborted", extra, vec!["kind".into(), "reason".into()])
            }
        };
        let reason = TurnEndReason {
            kind: kind.to_string(),
            extra,
            keys,
        };
        let data = TurnEndData {
            turn,
            reason,
            extra: Extra::new(),
            keys: vec!["turn".into(), "reason".into()],
        };
        self.event(
            "turn/end",
            EventData::TurnEnd(data),
            vec!["turn".into(), "reason".into()],
        );
    }
}

/// Parses a reply's usage object into the typed record, keeping the source
/// key order; `None` when the reply carries no usable usage.
fn usage_of(usage: &Value) -> Option<Usage> {
    let object = usage.as_object()?;
    let mut typed: Usage = serde_json::from_value(usage.clone()).ok()?;
    typed.set_keys(object.keys().cloned().collect());
    Some(typed)
}

/// Milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A random v4 uuid, as dsh's message and session ids are.
pub(crate) fn uuid_v4() -> Option<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .ok()?
        .read_exact(&mut bytes)
        .ok()?;
    // Version 4 and the 10b variant, as RFC 4122 requires.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = b"0123456789abcdef";
    let mut out = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 3 | 5 | 7 | 9) {
            out.push('-');
        }
        out.push(hex[usize::from(byte >> 4)] as char);
        out.push(hex[usize::from(byte & 0x0f)] as char);
    }
    Some(out)
}

/// The home directory from the environment.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// Refuses a session root inside the dsh tree: dsh-rs never writes into
/// `~/.local/share/deepseek-harness`. The check is on the absolute path; a
/// symlink out of the tree is not followed here.
fn guard_not_dsh_tree(root: &Path) -> Result<(), String> {
    let Some(home) = home_dir() else {
        return Ok(());
    };
    let dsh_tree = home.join(DSH_TREE);
    let root = std::path::absolute(root)
        .map_err(|e| format!("resolving {}: {e}", root.display()))?;
    if root == dsh_tree || root.starts_with(&dsh_tree) {
        return Err(format!(
            "the session root {} is inside the dsh tree {}; pass --sessions-dir DIR",
            root.display(),
            dsh_tree.display()
        ));
    }
    Ok(())
}

/// The session root a run uses: `--sessions-dir DIR`, or
/// `~/.local/share/dsh-rs/sessions` when none is given. The writer opens
/// logs under it and the store (piece 10 step 4a: `session/list`,
/// `session/events`, `session/resume`) reads them through the same
/// resolution, so the dsh-tree guard and the default apply to both exactly.
pub fn resolve_root(sessions_root: Option<&Path>) -> Result<PathBuf, String> {
    let root = match sessions_root {
        Some(root) => root.to_path_buf(),
        None => home_dir()
            .ok_or("no home directory; pass --sessions-dir DIR")?
            .join(DEFAULT_ROOT),
    };
    guard_not_dsh_tree(&root)?;
    Ok(root)
}

/// Creates `path` and every missing parent with mode 0700. `create_dir_all`
/// would leave the mode to the umask, so each level is created here; an
/// existing level is left as it is.
pub(crate) fn ensure_dir_0700(path: &Path) -> Result<(), String> {
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut current = path;
    while !current.exists() {
        missing.push(current.to_path_buf());
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    for dir in missing.iter().rev() {
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("creating {}: {e}", dir.display())),
        }
    }
    Ok(())
}

/// Whether one UTF-16 code unit is a literal character in a dsh path
/// segment: `[A-Za-z0-9._-]` (`~` is not in the set and is always escaped).
fn is_safe_unit(unit: u16) -> bool {
    matches!(
        unit,
        // A-Z, a-z, 0-9, '.', '_', '-'
        0x41..=0x5A | 0x61..=0x7A | 0x30..=0x39 | 0x2E | 0x5F | 0x2D
    )
}

/// Port of dsh's `encodeSegment` (session-persistence-jsonl format.ts):
/// safe code units stay literal, every other one becomes `~XXXX` with the
/// upper-case hex code unit. Operates on UTF-16 code units as dsh does.
pub(crate) fn encode_segment(raw: &str) -> String {
    if raw == "." {
        return "~002E".to_string();
    }
    if raw == ".." {
        return "~002E~002E".to_string();
    }
    let mut out = String::with_capacity(raw.len());
    for unit in raw.encode_utf16() {
        if is_safe_unit(unit) {
            out.push(char::from_u32(u32::from(unit)).expect("a safe unit is a BMP char"));
        } else {
            out.push_str(&format!("~{:04X}", unit));
        }
    }
    out
}

/// Port of dsh's `projectKey` (session-persistence-jsonl format.ts):
/// separators (`/`, `\`, `:`) become one `-` per run, safe code units stay
/// literal, every other one becomes `~XXXX`; leading dashes are stripped,
/// the slug is capped at 251 code units, and the result is wrapped in `--`.
fn project_key(cwd: &str) -> String {
    let mut readable = String::with_capacity(cwd.len() + 2);
    let mut separator_run = false;
    for unit in cwd.encode_utf16() {
        // '/', '\' and ':' are separators.
        if matches!(unit, 0x2F | 0x5C | 0x3A) {
            if !separator_run {
                readable.push('-');
            }
            separator_run = true;
        } else if is_safe_unit(unit) {
            readable.push(char::from_u32(u32::from(unit)).expect("a safe unit is a BMP char"));
            separator_run = false;
        } else {
            readable.push_str(&format!("~{:04X}", unit));
            separator_run = false;
        }
    }
    let mut slug = readable.trim_start_matches('-').to_string();
    if slug.is_empty() {
        slug = "root".to_string();
    }
    // dsh caps the slug at 251 code units.
    let mut units = 0;
    let mut end = slug.len();
    for (index, ch) in slug.char_indices() {
        units += ch.len_utf16();
        if units > 251 {
            end = index;
            break;
        }
    }
    slug.truncate(end);
    format!("--{slug}--")
}
