//! `dsh-rs serve`: the NDJSON JSON-RPC 2.0 server on stdio (piece 8 step
//! 13), the same wire protocol `dsh --profile sdk` speaks. One line per
//! frame, compact JSON, nothing else on stdout.
//!
//! The subset this server implements, and only this:
//!
//! - `initialize`: records the route (cwd, provider, model, reasoning
//!   effort, token cap, whether server-to-client approval requests are
//!   enabled). `cwd` must exist; the route is overwritten by a second
//!   `initialize` (dsh allows re-initialization too).
//! - `session/prompt`: text content blocks only. The first prompt of a
//!   session id creates it and opens its conversation with dsh's three
//!   user messages (the prompt is the task); later prompts append one user
//!   message to the same conversation and the same session log, whose seq
//!   stays continuous across turns. The receipt `{messageId}` returns as
//!   soon as the prompt is queued — dsh returns the receipt the moment the
//!   message is admitted, before the turn runs.
//!   Two optional params (piece 10 step 6) route a single session without
//!   re-initializing: `cwd` names the session's folder — it must exist, the
//!   first prompt of a session id records it, a later prompt may repeat the
//!   same folder but a different one is refused — and `reasoningEffort`
//!   sets the session's effort (`off`, `low`, `high` or `xhigh`) from the
//!   prompt's turn on. Both validate before anything is created or queued:
//!   an invalid value answers the request and leaves the session map, the
//!   queue and the notifications untouched. Without them the wire is
//!   byte-identical to before the step.
//! - `session/wait`: resolves when the session has no queued prompt and no
//!   turn is running (dsh's whenIdle). Waits run on their own thread: the
//!   reader never blocks, so approval answers keep arriving mid-turn.
//! - `session/pulse` (the 2026-12-26 task): the session's live pulse —
//!   `running`, the phase (`model`, `tool`, `approval`, `compacting` or
//!   `idle`), `phaseMs`, the tool call's `detail`, `quietMs` and
//!   `workerAlive`. The reader thread answers it at once, also while a turn
//!   runs: the session's worker keeps the phase in a small shared struct it
//!   updates around the model call, every tool call, the approval wait, the
//!   compaction and the turn's end. Nothing of it reaches the session log.
//! - `session/working-directory/get`: returns the session's directory; an
//!   unknown id creates the session (dsh's rule).
//! - `session/interrupt` (piece 10 step 1): stops the session's running
//!   turn. It sets the session's interrupt flag and rejects the session's
//!   pending approval asks, then answers `{}` right away — it never waits on
//!   the worker. The worker notices the flag at the turn's next boundary and
//!   ends the turn with a `turn/end` of kind `aborted`; a model call in
//!   flight is cut (its connection closed) and a running tool is killed, each
//!   leaving dsh's interrupted tool-result text in the conversation. An
//!   interrupt of an idle session is not an error, and the flag is cleared
//!   before the session's next turn, so a later prompt runs normally.
//! - Notifications out: `session.status` (idle/running), `session.event`
//!   (the full session-log event envelope), and — when `initialize` set
//!   `deltas` — `session.delta` (piece 10 step 1: the live text of the turn
//!   in flight, coalesced, stamped with the step and a kind of `reasoning`,
//!   `text`, `tool`, `tool-args`, or `reset`). Deltas are transient: they are
//!   never written to the session log, and with `deltas` off the wire is
//!   byte-identical to before the piece. The event object is built once by
//!   the session writer and goes to the log file and the client as the same
//!   bytes.
//! - Server-to-client request `approval/request` when `initialize` set
//!   `approvalRequests`: an escalated call the judge deferred is put to the
//!   client; an error answer, a closed stdin, or an unknown outcome rejects
//!   it (the ask fails closed, as dsh does without an answerer). The request
//!   carries `canGrantTurn`: true only when the turn-grant rule may cover
//!   this ask, and the client may then answer `allowed-turn` — the ask runs
//!   and later coverable asks of the same turn run without asking, until the
//!   turn ends or `approval/revoke` drops the grant.
//! - `approval/revoke`: drops the session's turn grant at once. The reader
//!   clears the session's grant flag and answers `{}` right away — it never
//!   waits on the worker. Revoking a session with no active grant is not an
//!   error, as an interrupt of an idle session is not.
//!
//! - `session/resume` (piece 10 step 4a): reopens a killed session by id,
//!   with dsh's name and params: `sessionId` (a non-empty string) and an
//!   optional `permissionMode`. dsh-rs has no permission-presets service, so
//!   a resume that carries one is an error, as dsh's is without the service.
//!   The reader validates the frame, refuses a session this server already
//!   has open, and enqueues the resume; the worker finds the session's log
//!   under the session root, replays it into a conversation (dsh's repair
//!   contract: a dangling tool call of an open tail turn is closed with
//!   dsh's interrupted text in the conversation and the log, and the open
//!   step and turn get their closing events), attaches to the log for append
//!   under its file lock, and answers `{}`. The seq continues after the last
//!   event, the next prompt is the turn after the last logged one, and no
//!   second header is written. A log that cannot be rebuilt (no header, a
//!   corrupt middle line, a compaction range the log does not carry) answers
//!   an error naming what is missing; so do an unknown id, a session folder
//!   that no longer exists, and a log another process holds open — and
//!   nothing is created on any of those paths. The resumed session keeps its
//!   logged directory, not the current route's, and a log that never opened
//!   a turn takes its fresh opening at the first prompt.
//!   A resumed session also keeps its last logged effort (piece 10 step 6):
//!   the last `request/header` of its log seeds the session's effort, so
//!   the route's current default does not silently change how it runs.
//! - `session/list` and `session/events` (piece 10 step 4a): dsh-rs
//!   extensions dsh does not have. `session/list` takes an optional `cwd`
//!   and lists the session root's sessions, optionally filtered by that
//!   exact directory, newest first: id, title (the first line of the first
//!   user-typed message, cut at 80 characters), cwd, createdAt, updatedAt
//!   (the log's mtime). Every item also carries `archived` and `customTitle`
//!   from the session's `meta.json` (the sessions task), and `label` is the
//!   custom title when the session carries one. Unreadable logs and logs
//!   without a user-typed message are skipped, never fatal. `session/events`
//!   takes a `sessionId` and returns the session's log events as JSON,
//!   header excluded; an unparseable line is skipped, so a killed log's
//!   half-written tail never fails it. Neither needs `initialize`: they only
//!   read the session root.
//! - `session/update` (the sessions task): `{sessionId, title?, archived?}`
//!   writes the session's `meta.json` — a small file beside the log, written
//!   to a temporary file and renamed, never the log itself, so the log stays
//!   append-only and a resume is byte-identical. `title` is trimmed, must be
//!   one line of at most 120 characters, and an empty one removes the custom
//!   title; `archived` sets the archive flag. It works while the session
//!   runs: the meta is independent of the log.
//! - `session/search` (the sessions task): `{query, limit?}` searches user
//!   messages and assistant text only — no reasoning, no tool output, no
//!   producer text — case-insensitively, at least 3 characters, newest first,
//!   up to 30 sessions, each with one snippet of at most 120 characters
//!   around the first match. It runs on its own thread, like `files/list`.
//! - `session/export` (the sessions task): `{sessionId, path}` writes the
//!   session as Markdown — title, folder, dates, then user messages and
//!   assistant text in order and each tool call as one line; no reasoning
//!   and no tool output. It never overwrites: a taken name gains `-2`, `-3`,
//!   ... and the final path comes back.
//!
//! Everything else — `session/query`, `session/working-directory/set`,
//! `shutdown`, image content blocks, subagents — answers a JSON-RPC error
//! with dsh's unsupported-method code -32601, never a silent success. A
//! malformed line answers `-32700` and the server keeps running (dsh
//! ignores malformed lines; dsh-rs answers them, as the task requires).
//!
//! Threading: one reader thread parses and routes (requests to the
//! dispatcher, responses to the id waiters, never blocks on a turn); one
//! dispatcher thread forwards every WorkItem to the session's worker, and
//! one worker thread per session runs its turns — the first item of a
//! session creates its queue and spawns its worker, the dispatcher never
//! waits for a turn, so different sessions run their turns at the same
//! time. Inside a session one worker claims one prompt at a time, and a
//! prompt that arrives during a turn is queued and claimed by the next turn
//! boundary without an idle in between (dsh's inbox rule: the driver keeps
//! running while the inbox holds pending work). `session/wait` gets one
//! short-lived thread per call. All stdout writes go through one locked
//! writer, one full line per message, flushed.
//!
//! stdin close: pending approvals are rejected, queued prompts are dropped,
//! every running turn stops before its next model or tool step with its
//! `turn/end` logged; the dispatcher then drops the workers' queues, joins
//! every worker, and shuts the state down once, and the process exits 0.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::agent_loop::{
    ApprovalMoment, DeltaAttachment, DeltaChannel, Model, RetryRecord, SessionLog, StopState,
    ToolOutcome, Tools, TurnEnd, run_logged_interruptible,
};
use crate::approval::{Approver, AskOutcome, DenyAllApprover, EscalationAsk};
use crate::compaction::{
    Basis, CONTEXT_WINDOW, CompactNow, Compactor, Summarizer, UserLedger, effective_compact_at,
};
use crate::conversation::Conversation;
use crate::escalation::escalation_reason;
use crate::forget::CardKind;
use crate::jobs::JobRegistry;
use crate::live::{self, LiveSummarizer, TimedTools};
use crate::local_tools::LocalTools;
use crate::repeat_notice::{RepeatRuns, seed};
use crate::session_log::{AttachOptions, SessionWriter, WriterOptions, resolve_root};
use crate::session_store;
use crate::snapshot::{Snapshotter, SNAPSHOT_TIMEOUT};
use crate::todo::{deployed_reminder_config, TodoState};
use crate::notebook::Notebook;
use crate::pairturn::{PairLine, PairRun, run_pair_turn};
use crate::todo_tools::TodoTools;
use crate::{Message, RequestHead, ToolCall};
use dsh_guard::driver::system_change;
use dsh_protocol::{EventData, Record, parse_line};

/// JSON-RPC error codes, as dsh's transport uses them.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INTERNAL_ERROR: i64 = -32603;

/// The reasoning efforts a prompt may carry (piece 10 step 6): the four
/// dsh accepts, the same list `initialize` takes.
const PROMPT_EFFORTS: [&str; 4] = ["off", "low", "high", "xhigh"];

/// The one locked writer for every stdout message: one compact JSON line
/// per message, flushed. Nothing else may print to stdout while it lives.
pub struct OutWriter {
    inner: Mutex<Box<dyn Write + Send>>,
}

impl OutWriter {
    pub fn new(write: Box<dyn Write + Send>) -> Self {
        OutWriter {
            inner: Mutex::new(write),
        }
    }

    /// Writes one frame as one line. A failed write is ignored: the client
    /// is gone, and the process exits on stdin close anyway.
    pub fn send(&self, frame: &Value) {
        let Ok(line) = serde_json::to_string(frame) else {
            return;
        };
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let _ = guard.write_all(line.as_bytes());
        let _ = guard.write_all(b"\n");
        let _ = guard.flush();
    }
}

/// The route an `initialize` recorded: what every session of this server
/// runs on.
#[derive(Clone)]
struct Route {
    cwd: PathBuf,
    #[allow(dead_code)]
    provider: String,
    model: String,
    effort: String,
    max_tokens: u32,
    approval_requests: bool,
}

/// The state every thread shares. Mutations happen under `state`; anything
/// that can unblock a waiter is followed by a `cv` notification.
struct State {
    initialized: bool,
    route: Option<Route>,
    /// Client session id -> the session's working directory.
    sessions: HashMap<String, PathBuf>,
    /// Client session id -> the session's current reasoning effort (piece
    /// 10 step 6). A prompt carrying `reasoningEffort` sets it when the
    /// worker claims the prompt; a resume seeds it from the log's last
    /// `request/header`. Absent means the route's effort.
    efforts: HashMap<String, String>,
    /// Prompts accepted but not yet claimed by the worker.
    pending: HashMap<String, usize>,
    /// Sessions with a turn running (or a queued prompt continuing it).
    running: HashSet<String>,
    /// Piece 10 step 1: client session id -> the session's interrupt flag.
    /// `session/interrupt` sets it; the worker clears it at the start of
    /// every turn, so an interrupt that lands while a session waits cannot
    /// abort the session's next prompt.
    interrupts: HashMap<String, Arc<AtomicBool>>,
    /// The 2026-12-26 task: client session id -> the session's steer inbox.
    /// `session/steer` appends its texts while the session has a turn
    /// running; the worker clears the inbox at the start of every turn and
    /// at its end, and the loop takes the texts at its boundaries. A steer
    /// to an idle session keeps nothing.
    steer_inboxes: HashMap<String, Arc<Mutex<Vec<String>>>>,
    /// The turn grant ("Allow for this task"): client session id -> the
    /// session's grant flag. `approval/revoke` clears it at once; the worker
    /// clears it at the start of every turn, so a grant never crosses turns.
    /// The worker's approver is the only other writer: it sets the flag when
    /// the user answers `allowed-turn`.
    turn_grants: HashMap<String, Arc<AtomicBool>>,
    /// The 2026-12-26 task: client session id -> the session's pulse. The
    /// session's worker thread updates it around every phase of its turn;
    /// the reader thread answers `session/pulse` from it.
    pulses: HashMap<String, Arc<Mutex<Pulse>>>,
    /// The 2026-12-26 task: client session id -> whether the session's
    /// worker thread is alive. The dispatcher sets the flag true when it
    /// spawns the worker and false when the thread ends, so a pulse says
    /// `workerAlive: false` once the thread that runs the turns has ended.
    worker_alive: HashMap<String, Arc<AtomicBool>>,
    /// The two-agent turn's control: client session id -> the pair control
    /// the running pair turn shares with `session/interrupt`. The entry is
    /// made when a pair turn starts; its stop flag is cleared at the start
    /// of every turn, so a stale interrupt cannot abort a pair turn.
    pair_controls: HashMap<String, Arc<Mutex<PairControl>>>,
    /// Piece 10 step 1: whether the client asked for live deltas
    /// (`initialize`'s `deltas`). Off means no `session.delta` notifications
    /// go out and the rest of the wire is byte-identical to before.
    deltas: bool,
    stdin_closed: bool,
}

/// The two-agent turn's control, shared with the reader: the stop flag the
/// pair pump polls — and `session/interrupt` sets — and the process group
/// id of the pair child, which the interrupt SIGTERMs at once. The pump
/// leads its own group and SIGTERMs it within its poll slice when `stop` is
/// set, so an unknown `pid` only delays the kill by that slice.
struct PairControl {
    stop: Arc<AtomicBool>,
    pid: Option<u32>,
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
    /// The model name the engine listed in its `/v1/models` at start (the
    /// binary's lookup): it wins over the name the app sends in `initialize`.
    /// `None` keeps the app's name. Set once before any reader thread starts.
    engine_model: Option<String>,
    /// The engine's listed context window (2026-12-29): the last answer
    /// of the lookup — the start's one, then each turn's — behind its own
    /// mutex. `None` while no engine ever listed one: the default window
    /// ([`CONTEXT_WINDOW`]) rules.
    engine_window: Mutex<Option<u64>>,
    /// STEP 3 (`@` file mentions): the per-cwd workspace file index cache.
    /// Shared by every `files/list` thread; behind its own mutex so a walk or
    /// a git listing never holds the session state.
    file_indexes: Arc<FileIndexCache>,
}

impl Shared {
    fn new(engine_model: Option<String>) -> Self {
        Shared {
            state: Mutex::new(State {
                initialized: false,
                route: None,
                sessions: HashMap::new(),
                efforts: HashMap::new(),
                pending: HashMap::new(),
                running: HashSet::new(),
                interrupts: HashMap::new(),
                steer_inboxes: HashMap::new(),
                turn_grants: HashMap::new(),
                pulses: HashMap::new(),
                worker_alive: HashMap::new(),
                pair_controls: HashMap::new(),
                deltas: false,
                stdin_closed: false,
            }),
            cv: Condvar::new(),
            engine_model,
            engine_window: Mutex::new(None),
            file_indexes: Arc::new(FileIndexCache::new()),
        }
    }
}

/// A pending server-to-client request: the session that owns it and the
/// sender the reader answers through. Each waiter remembers its session, so
/// `session/interrupt` (piece 10) can reject exactly the asks of the session
/// it interrupts.
type Waiter = (String, Sender<Result<Value, ()>>);

/// The waiters of the server's own requests (`approval/request`): the
/// worker registers a sender per id, the reader delivers the client's
/// response (or rejects it: error answer, closed stdin, unknown outcome).
struct PendingCalls {
    next_id: AtomicU64,
    waiters: Mutex<HashMap<Value, Waiter>>,
}

/// What the reader admits for the worker: a prompt to run as a turn, a
/// resume to rebuild (piece 10 step 4a), or a compact to apply on demand. All
/// name a session, and the session's worker claims them in arrival order, so
/// a resume or a compact queued before a prompt of the same session runs
/// first, and a prompt queued after a compact waits for it. The dispatcher
/// routes every item to the queue of the session it names (piece 8c).
enum WorkItem {
    /// `effort` (piece 10 step 6) is the prompt's `reasoningEffort` when it
    /// carried one: the worker applies it at claim time, so a running turn
    /// keeps its own and the new effort starts with this prompt's turn.
    Prompt {
        session_id: String,
        text: String,
        effort: Option<String>,
        /// The number of agents the prompt runs with (1 or 2): `2` runs the
        /// turn as a pair turn — `dsh-pair` plans and runs without stopping
        /// over the wire, no model call — `1` (the default, when the prompt
        /// carries no `agents`) runs the model turn as before.
        agents: u8,
    },
    Resume { session_id: String, request_id: Value },
    /// `session/compact`: the worker applies [`Compactor::compact_now`] to the
    /// session's conversation. It is not a user turn — nothing joins the
    /// conversation or the user ledger, and the turn number does not advance.
    /// `instructions` is the optional "preserve in particular" text the user
    /// typed after `/compact`.
    Compact {
        session_id: String,
        request_id: Value,
        instructions: Option<String>,
    },
}

/// The 2026-12-26 task: the phase of a session's running turn — what
/// `session/pulse` reports.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PulsePhase {
    Model,
    Tool,
    Approval,
    Compacting,
    Idle,
}

impl PulsePhase {
    fn as_str(self) -> &'static str {
        match self {
            PulsePhase::Model => "model",
            PulsePhase::Tool => "tool",
            PulsePhase::Approval => "approval",
            PulsePhase::Compacting => "compacting",
            PulsePhase::Idle => "idle",
        }
    }
}

/// The tool detail's cap, in characters (the task: at most 80).
const PULSE_DETAIL_MAX: usize = 80;

/// The 2026-12-26 task: the pulse of one session — the phase its turn is
/// in, when the phase began, the tool call's detail and the model's last
/// stream piece. The session's worker thread updates it around the model
/// call, every tool call, the approval wait, the compaction and the turn's
/// end; the reader thread answers `session/pulse` from it, at once, while
/// the turn runs. Nothing of it reaches the session log.
struct Pulse {
    phase: PulsePhase,
    /// When the current phase began, on the process's monotonic clock.
    phase_started: Instant,
    /// The tool phase's detail: the call's name and its description, cut
    /// to [`PULSE_DETAIL_MAX`] characters. Empty outside the tool phase.
    detail: String,
    /// The model phase's last stream piece; `None` when the call has sent
    /// no piece yet, and then `quietMs` counts from the phase's start.
    last_piece: Option<Instant>,
}

impl Pulse {
    /// The phase begins now: the clock restarts, and the detail and the
    /// last piece go with the phase before.
    fn enter(&mut self, phase: PulsePhase) {
        self.phase = phase;
        self.phase_started = Instant::now();
        self.detail.clear();
        self.last_piece = None;
    }

    /// The answer's fields for `session/pulse`: `phaseMs` is how long the
    /// phase has run; `quietMs` is the model phase's silence — the time
    /// since the last stream piece, or since the call began with no piece
    /// yet. Every other phase answers 0.
    fn snapshot(&self, now: Instant) -> (PulsePhase, u64, String, u64) {
        let phase_ms = now.duration_since(self.phase_started).as_millis() as u64;
        let quiet_ms = match self.phase {
            PulsePhase::Model => match self.last_piece {
                Some(last) => now.duration_since(last).as_millis() as u64,
                None => phase_ms,
            },
            _ => 0,
        };
        (self.phase, phase_ms, self.detail.clone(), quiet_ms)
    }
}

/// The 2026-12-26 task: the session's pulse, creating it when the session
/// is seen for the first time. The caller holds the state lock.
fn pulse_for(state: &mut State, session_id: &str) -> Arc<Mutex<Pulse>> {
    state
        .pulses
        .entry(session_id.to_string())
        .or_insert_with(|| {
            Arc::new(Mutex::new(Pulse {
                phase: PulsePhase::Idle,
                phase_started: Instant::now(),
                detail: String::new(),
                last_piece: None,
            }))
        })
        .clone()
}

/// The 2026-12-26 task (repaired): the worker-alive guard. Created at the
/// start of the worker thread; its Drop clears the session's flag whether
/// `worker_loop` returns or panics. A panic unwinds the thread and the
/// code after the call never runs, so the first version — the clear after
/// `worker_loop` — skipped it on every panic.
struct WorkerAliveGuard {
    shared: Arc<Shared>,
    session: String,
}

impl WorkerAliveGuard {
    fn new(shared: Arc<Shared>, session: &str) -> Self {
        Self {
            shared,
            session: session.to_string(),
        }
    }
}

impl Drop for WorkerAliveGuard {
    fn drop(&mut self) {
        let state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(flag) = state.worker_alive.get(&self.session) {
            flag.store(false, Ordering::SeqCst);
        }
    }
}

/// The 2026-12-26 task: the session's worker-alive flag, creating it when
/// the session is seen for the first time. The caller holds the state lock.
fn alive_for(state: &mut State, session_id: &str) -> Arc<AtomicBool> {
    state
        .worker_alive
        .entry(session_id.to_string())
        .or_default()
        .clone()
}

/// The 2026-12-26 task: cut `text` at `max` characters — never
/// mid-character — with a "…" tail when anything was cut.
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

impl WorkItem {
    fn session_id(&self) -> &str {
        match self {
            WorkItem::Prompt { session_id, .. }
            | WorkItem::Resume { session_id, .. }
            | WorkItem::Compact { session_id, .. } => session_id,
        }
    }
}

/// The engine's answer to `GET /v1/models` (2026-12-29): the first listed
/// model's name and the context it carries (`context_length`, else
/// `meta.n_ctx`). The binary's lookup builds it — once at its start, then
/// at the start of every turn through [`ServeConfig::engine_lookup`] —
/// and the worker reads the context from it.
pub struct EngineListing {
    pub model: String,
    pub context: Option<u64>,
}

/// What `serve` needs beyond the wire: the model endpoint, the step cap,
/// the session root, and the model factory (tests script the model; the
/// live binary builds a [`LiveModel`] per prompt).
pub struct ServeConfig {
    pub base_url: String,
    pub max_steps: u32,
    /// The compaction trigger (piece 9): compact before a model call whose
    /// next request is estimated above this many tokens. `exec` and the
    /// binary set it from `--compact-at`; the default is the preset's
    /// threshold ([`crate::compaction::DEFAULT_COMPACT_AT`]).
    pub compact_at: u64,
    /// Whether `--compact-at` was given (2026-12-29): the engine's listed
    /// window moves the trigger only when it was not; the window itself
    /// always follows the engine.
    pub compact_at_given: bool,
    /// The binary's lookup of the engine's `/v1/models` (2026-12-29): the
    /// worker asks it at the start of every turn — the 1/2 switch mounts
    /// another engine under a live serve — with the lookup's own short
    /// timeout; when the engine does not answer, the last answer stays.
    /// `None` never asks: the tests keep the start's window.
    pub engine_lookup: Option<Arc<dyn Fn() -> Option<EngineListing> + Send + Sync>>,
    /// The model name the engine listed in its `/v1/models` at start (the
    /// binary's lookup, 2026-12-29): when set, it wins over the name the app
    /// sends in `initialize`, in the request head and the session log alike.
    /// `None` keeps the app's name, as today. The library and its tests never
    /// make the request themselves.
    pub engine_model: Option<String>,
    /// The session root; `None` selects `~/.local/share/dsh-rs/sessions`.
    pub sessions_root: Option<PathBuf>,
    /// One model per prompt (the live binary closes over the base URL).
    pub model_factory: Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>,
    /// Set by the reader when stdin closes; the wrappers stop at the next
    /// model or tool step.
    pub interrupted: Arc<AtomicBool>,
    /// Piece 9b: keep the session's user-typed messages in a ledger and
    /// write them into every checkpoint verbatim. `--no-keep-user-messages`
    /// turns it off for measurement; the default is on.
    pub keep_user_messages: bool,
    /// The session notebook (2026-12-24): after a compaction the model gets
    /// its own map of the session as one user message. `--no-notebook` turns
    /// it off; every request is then what it was before.
    pub notebook: bool,
    /// Forget by use without its thinking rule (`--keep-thinking`): a prune
    /// never shortens an old thought.
    pub keep_thinking: bool,
    /// The fold of applied edits (2026-12-26): old edit and write calls
    /// that already applied leave the context, call and result together,
    /// and one short note takes their place. On by default — the live
    /// trial passed; `--no-fold-edits` turns it off.
    pub fold_edits: bool,
    /// The kind of card a prune writes (2026-12-27): `Some` fixes it, `None`
    /// is the coin — every plan draws one, logged in `compaction/batch`, so
    /// real work compares the two kinds. The binary passes `None`; the
    /// tests pass `Some(CardKind::Signatures)` and their requests stay
    /// byte-identical.
    pub cards: Option<CardKind>,
    /// A note before the prune (2026-12-27): `Some` fixes it, `None` is the
    /// coin — a separate call of its own, logged in `compaction/batch`. The
    /// binary passes `None`; the tests pass `Some(false)`.
    pub notes: Option<bool>,
    /// Piece 9d: the retry waits for failed model calls, carried to every
    /// turn's model through [`DeltaAttachment::retry_delays`]. The tests
    /// build short schedules so a retry does not stretch the test; the live
    /// binary uses [`crate::live::default_retry_delays`].
    pub retry_delays: Vec<Duration>,
    /// Piece B3: the library folder the binary resolved (`$DSH_RS_LIBRARY`,
    /// else `$HOME/biblioteca`, only when `src/cli.py` sits in it; an empty
    /// `$DSH_RS_LIBRARY` turns it off). The binary decides where the library
    /// is and passes it down; `None` keeps every request byte-identical to
    /// today and starts no refresh. The folder's `src/cli.py` reaches the
    /// developer message, and the folder's `src/refresh.py` is refreshed in
    /// the background at serve start and after each turn ends.
    pub library: Option<PathBuf>,
    /// The task list (`todo_write`) flag: the binary turns it on for `serve`
    /// and passes it down, the way it does for the library. When it is off,
    /// the tool stays out of every request and the requests stay byte-identical
    /// to today; when it is on, the tool joins the tools array and each session
    /// keeps its own list.
    pub todo: bool,
    /// The background commands flag (piece: background commands): the binary
    /// turns it on for `serve` and `exec`. When it is off, the three job tools
    /// stay out of every request and the requests stay byte-identical to
    /// today; when it is on, the tools join the tools array and each session
    /// keeps its own job registry.
    pub background_jobs: bool,
    /// Piece 11: the root of the per-turn file-change snapshots. `None`
    /// selects [`crate::snapshot::DEFAULT_SNAPSHOT_ROOT`] under the home;
    /// the tests point it at a temporary folder so a test run never writes
    /// into the real home. A root that cannot be built disables the reports
    /// (one line on stderr); the turns themselves never fail for it.
    pub snapshot_root: Option<PathBuf>,
    /// The protected folder (`--protect DIR`, the two-agent run): when
    /// set, every session's local tools refuse an escalated call that
    /// points into it before the guard judge — not judged, not sent to the
    /// user, not run. `None` changes nothing.
    pub protect_dir: Option<PathBuf>,
}

/// Runs the server until stdin closes: blocks until the reader and the
/// dispatcher are done (the dispatcher joins every worker first). Exits
/// through this call; the caller then exits 0.
pub fn serve(input: Box<dyn Read + Send>, output: Arc<OutWriter>, config: ServeConfig) {
    let shared = Arc::new(Shared::new(config.engine_model.clone()));
    let pending_calls = Arc::new(PendingCalls {
        next_id: AtomicU64::new(1),
        waiters: Mutex::new(HashMap::new()),
    });
    // Piece 8c: the config is shared by every session's worker, so it
    // travels as an `Arc`.
    let config = Arc::new(config);
    // Piece B3: when a library is set, keep its index fresh in the
    // background — one refresh now (serve start) and one after each turn
    // ends, asked through the refresher below. Nothing ever waits for one.
    let refresher = match config.library.as_deref() {
        Some(library) => {
            let refresher = Arc::new(LibraryRefresher::new(library));
            refresher.request();
            Some(refresher)
        }
        None => None,
    };
    // Piece 11: the per-turn file-change snapshots. One snapshotter for the
    // whole server: every session's worker snapshots its own folder against
    // it, and the private git dirs never touch the projects' own `.git`.
    let snapshots = build_snapshotter(&config);
    let (prompt_tx, prompt_rx) = mpsc::channel::<WorkItem>();

    let reader_out = Arc::clone(&output);
    let reader_shared = Arc::clone(&shared);
    let reader_pending = Arc::clone(&pending_calls);
    let reader_interrupted = Arc::clone(&config.interrupted);
    // `session/list` and `session/events` read the session root on the
    // reader thread, so the root travels with it (piece 10 step 4a).
    let reader_sessions_root = config.sessions_root.clone();
    let reader = thread::spawn(move || {
        reader_loop(
            input,
            reader_out,
            reader_shared,
            reader_pending,
            prompt_tx,
            reader_interrupted,
            reader_sessions_root,
        )
    });

    // Piece 8c: the dispatcher thread. Every WorkItem arrives here; the
    // first item of a session creates its queue and spawns its worker, and
    // later items of the session forward to the same queue. The dispatcher
    // never waits for a turn, so sessions run their turns at the same time.
    let dispatcher_out = Arc::clone(&output);
    let dispatcher_shared = Arc::clone(&shared);
    let dispatcher_pending = Arc::clone(&pending_calls);
    let dispatcher_config = Arc::clone(&config);
    let dispatcher_snapshots = snapshots.clone();
    let dispatcher = thread::spawn(move || {
        dispatcher_loop(
            prompt_rx,
            dispatcher_shared,
            dispatcher_out,
            dispatcher_pending,
            dispatcher_config,
            refresher,
            dispatcher_snapshots,
        )
    });

    // The dispatcher ends first (it joins the workers, and they end only
    // when stdin closed), then the reader. A panic in any of them is a bug;
    // the process dies with the panic.
    let _ = dispatcher.join();
    let _ = reader.join();
}

/// Piece 11: the server's file-change snapshotter. The configured root when
/// the config carries one (the tests do, so they never write into the real
/// home), the default under the home otherwise. `None` when neither can be
/// built: turns then simply carry no file-change reports, and the one line
/// below is the whole trace.
fn build_snapshotter(config: &ServeConfig) -> Option<Arc<Snapshotter>> {
    match &config.snapshot_root {
        Some(root) => Some(Arc::new(Snapshotter::new(
            root.clone(),
            SNAPSHOT_TIMEOUT,
        ))),
        None => match Snapshotter::from_home(SNAPSHOT_TIMEOUT) {
            Ok(snapshotter) => Some(Arc::new(snapshotter)),
            Err(e) => {
                eprintln!("dsh-rs serve: file-change snapshots disabled: {e}");
                None
            }
        },
    }
}

// ---------------------------------------------------------------------------
// Piece B3: the library index refresher
// ---------------------------------------------------------------------------

/// How long one refresh may run before it is killed (piece B3).
const REFRESH_TIMEOUT: Duration = Duration::from_secs(60);

/// The library index refresher (piece B3): runs the library's
/// `src/refresh.py` in the background — at serve start and after each turn
/// ends — so the library's search stays fresh. It never runs two at once: a
/// request that arrives while one runs queues exactly one more behind it.
/// The output is discarded, a failure is one line on stderr and never
/// touches the session, and nothing waits for a refresh: the worker thread
/// is detached, so stopping the server or closing the window never waits
/// for one either.
pub struct LibraryRefresher {
    script: PathBuf,
    state: Arc<Mutex<RefresherState>>,
}

/// The running/queued state of one refresher, shared by every request.
struct RefresherState {
    running: bool,
    queued: bool,
}

impl LibraryRefresher {
    /// The refresher of one library folder: its `src/refresh.py`.
    pub fn new(library: &Path) -> Self {
        LibraryRefresher {
            script: library.join("src").join("refresh.py"),
            state: Arc::new(Mutex::new(RefresherState {
                running: false,
                queued: false,
            })),
        }
    }

    /// Asks for one refresh: now when none runs, or one more right after the
    /// running one — never two at once, and never more than one behind it.
    pub fn request(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.running {
            state.queued = true;
            return;
        }
        state.running = true;
        drop(state);
        let script = self.script.clone();
        let state = Arc::clone(&self.state);
        // Detached on purpose: no one joins the refresh, so a stop or a
        // closed window never waits for it.
        thread::spawn(move || loop {
            run_refresh(&script);
            let mut state = state.lock().unwrap_or_else(|p| p.into_inner());
            if state.queued {
                state.queued = false;
            } else {
                state.running = false;
                break;
            }
        });
    }
}

/// One refresh run: `python3 <script>`, output discarded. A zero exit is
/// silent; every failure — a spawn error, a non-zero exit, the 60 s limit —
/// is one line on stderr and never touches the session.
fn run_refresh(script: &Path) {
    let child = match Command::new("python3")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            eprintln!("dsh-rs serve: library index refresh failed: {e}");
            return;
        }
    };
    let mut child = child;
    let deadline = Instant::now() + REFRESH_TIMEOUT;
    loop {
        match child.try_wait() {
            // Exited: a zero exit is silent, any other one is one line.
            Ok(Some(status)) => {
                if !status.success() {
                    let code = status
                        .code()
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "signal".to_string());
                    eprintln!(
                        "dsh-rs serve: library index refresh failed: {}: exit {code}",
                        script.display()
                    );
                }
                return;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    eprintln!(
                        "dsh-rs serve: library index refresh failed: {}: the 60 s limit passed",
                        script.display()
                    );
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                eprintln!("dsh-rs serve: library index refresh failed: {e}");
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The reader thread: parse, route, never block on a turn
// ---------------------------------------------------------------------------

fn reader_loop(
    mut input: Box<dyn Read + Send>,
    output: Arc<OutWriter>,
    shared: Arc<Shared>,
    pending_calls: Arc<PendingCalls>,
    prompt_tx: Sender<WorkItem>,
    interrupted: Arc<AtomicBool>,
    sessions_root: Option<PathBuf>,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut line_reader = LineBuffer::new(&mut input);
    loop {
        buf.clear();
        match line_reader.read_line(&mut buf) {
            // EOF or a read error: the client is gone.
            Ok(false) | Err(_) => {
                // 1. Stop the worker at its next boundary.
                interrupted.store(true, Ordering::SeqCst);
                // 2. Reject every pending approval ask (fail closed).
                let waiters: Vec<Sender<Result<Value, ()>>> = {
                    let mut guard =
                        pending_calls.waiters.lock().unwrap_or_else(|p| p.into_inner());
                    guard.drain().map(|(_, (_, tx))| tx).collect()
                };
                for tx in waiters {
                    let _ = tx.send(Err(()));
                }
                // 3. Wake every waiter and note the close; then drop the
                // prompt channel so the worker sees the end of the queue.
                {
                    let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                    state.stdin_closed = true;
                }
                shared.cv.notify_all();
                drop(prompt_tx);
                return;
            }
            Ok(true) => {}
        }
        let text = String::from_utf8_lossy(&buf);
        let trimmed = text.trim_end_matches(['\n', '\r']);
        if trimmed.trim().is_empty() {
            continue;
        }
        let frame = match serde_json::from_str::<Value>(trimmed) {
            Ok(frame) => frame,
            // A malformed line: a parse error, and the server keeps running
            // (dsh ignores such lines; dsh-rs answers them, as the task
            // requires).
            Err(_) => {
                output.send(&error_frame(Value::Null, PARSE_ERROR, "parse error".to_string()));
                continue;
            }
        };
        // A valid JSON value that is not an object cannot carry a frame:
        // dropped, as dsh's transport drops it.
        let Some(obj) = frame.as_object() else {
            continue;
        };
        let id = obj.get("id").cloned();
        let method = obj.get("method").and_then(Value::as_str);
        let params = obj.get("params").cloned();
        match (id, method) {
            (Some(id), Some(method)) => {
                handle_request(
                    id,
                    params,
                    method,
                    &output,
                    &shared,
                    &prompt_tx,
                    &pending_calls,
                    &sessions_root,
                );
            }
            (Some(id), None) => {
                // A response to one of the server's requests.
                let waiter = pending_calls
                    .waiters
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                if let Some((_, tx)) = waiter {
                    let outcome = if obj.contains_key("error") {
                        Err(())
                    } else {
                        Ok(obj.get("result").cloned().unwrap_or(Value::Null))
                    };
                    let _ = tx.send(outcome);
                }
                // An unknown id: ignored, as dsh ignores it.
            }
            (None, Some(_method)) => {
                // A client notification: dsh's server does not handle any,
                // so it drops them too.
            }
            (None, None) => {
                output.send(&error_frame(
                    Value::Null,
                    INVALID_REQUEST,
                    "invalid request".to_string(),
                ));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_request(
    id: Value,
    params: Option<Value>,
    method: &str,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
    prompt_tx: &Sender<WorkItem>,
    pending_calls: &Arc<PendingCalls>,
    sessions_root: &Option<PathBuf>,
) {
    match method {
        "initialize" => handle_initialize(id, params, output, shared),
        "session/prompt" => handle_prompt(id, params, output, shared, prompt_tx),
        "session/wait" => handle_wait(id, params, output, shared),
        "session/working-directory/get" => handle_working_directory_get(id, params, output, shared),
        // Piece 10 step 1: stop the session's running turn. The reader
        // answers it directly — it never waits on the worker.
        "session/interrupt" => handle_interrupt(id, params, output, shared, pending_calls),
        // The 2026-12-26 task: join the session's running turn. The reader
        // answers it directly — it never waits on the worker.
        "session/steer" => handle_steer(id, params, output, shared),
        // The 2026-12-26 task: the session's live pulse. The reader answers
        // it directly, also while a turn runs — it never waits on the worker.
        "session/pulse" => handle_pulse(id, params, output, shared),
        // The turn grant: drop the session's grant at once. The reader
        // answers it directly — it never waits on the worker.
        "approval/revoke" => handle_revoke(id, params, output, shared),
        // Piece 10 step 4a: resume is enqueued for the worker (it rebuilds
        // the session and answers the request); list and events read the
        // session root and are answered by the reader directly.
        "session/resume" => handle_resume(id, params, output, shared, prompt_tx),
        // `session/compact`: the on-demand `/compact`. The reader enqueues it
        // for the worker (it applies the compaction and answers the request);
        // the request is answered once, when the compact finishes.
        "session/compact" => handle_compact(id, params, output, shared, prompt_tx),
        "session/list" => handle_list(id, params, output, sessions_root),
        // The sessions task: the three session tools. `session/update` and
        // `session/export` read and write beside the log (meta.json, a
        // Markdown file) — the reader answers them directly; `session/search`
        // scans every log, so it runs on its own thread, like `files/list`.
        "session/update" => handle_update(id, params, output, sessions_root),
        "session/search" => handle_search(id, params, output, sessions_root),
        "session/export" => handle_export(id, params, output, sessions_root),
        "session/events" => handle_events(id, params, output, sessions_root),
        "session/fork" => handle_fork(id, params, output, sessions_root),
        // The `@` file mentions (STEP 3): the workspace file index. Answered
        // on its own thread so the reader never blocks on the walk or the
        // git listing.
        "files/list" => handle_files_list(id, params, output, shared),
        // Everything else: dsh's unsupported-method code, never a silent
        // success. `shutdown` is among them: dsh-rs serve exits on stdin
        // close instead.
        _ => output.send(&error_frame(
            id,
            METHOD_NOT_FOUND,
            format!("method not found: {method}"),
        )),
    }
}

fn handle_initialize(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
) {
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "initialize: params are required".to_string(),
        ));
        return;
    };
    let require_str = |key: &str| -> Result<String, Value> {
        match params.get(key).and_then(Value::as_str) {
            Some(value) if !value.is_empty() => Ok(value.to_string()),
            _ => Err(error_frame(
                id.clone(),
                INTERNAL_ERROR,
                format!("initialize: {key} is required"),
            )),
        }
    };
    let cwd = match require_str("cwd") {
        Ok(value) => value,
        Err(frame) => {
            output.send(&frame);
            return;
        }
    };
    let provider = match require_str("provider") {
        Ok(value) => value,
        Err(frame) => {
            output.send(&frame);
            return;
        }
    };
    let model = match require_str("model") {
        Ok(value) => value,
        Err(frame) => {
            output.send(&frame);
            return;
        }
    };
    // The engine's name wins over the app's (2026-12-29): the binary's start
    // lookup of the engine's /v1/models; `None` keeps the app's name.
    let model = shared.engine_model.clone().unwrap_or(model);
    // approvalRequests: a boolean when present; omission leaves the
    // server's own answerers in control (dsh-rs has none, so the asks fail
    // closed with the deny-all approver).
    let approval_requests = match params.get("approvalRequests") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "initialize: approvalRequests must be a boolean".to_string(),
            ));
            return;
        }
    };
    // Piece 10 step 1: deltas — a boolean when present; off by default, so a
    // client that does not ask for it gets no `session.delta` notifications
    // and the rest of the wire is byte-identical to before.
    let deltas = match params.get("deltas") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "initialize: deltas must be a boolean".to_string(),
            ));
            return;
        }
    };
    let effort = match params.get("reasoningEffort") {
        None | Some(Value::Null) => live::DEFAULT_EFFORT.to_string(),
        Some(Value::String(value)) if !value.is_empty() => value.clone(),
        Some(_) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "initialize: reasoningEffort must be a non-empty string".to_string(),
            ));
            return;
        }
    };
    let max_tokens = match params.get("maxTokens") {
        None | Some(Value::Null) => live::MAX_COMPLETION_TOKENS,
        Some(value) => match value.as_i64() {
            Some(value) if value > 0 && value <= u32::MAX as i64 => value as u32,
            _ => {
                output.send(&error_frame(
                    id,
                    INTERNAL_ERROR,
                    "initialize: maxTokens must be a positive integer".to_string(),
                ));
                return;
            }
        },
    };
    // The cwd must exist: every session runs its tools there, and the
    // session log keys its directory by it.
    let mut cwd_path = PathBuf::from(&cwd);
    if cwd_path.is_relative() {
        cwd_path = std::env::current_dir()
            .unwrap_or_default()
            .join(cwd_path);
    }
    let cwd_path = match cwd_path.canonicalize() {
        Ok(path) => path,
        Err(e) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!("initialize: cwd {cwd}: {e}"),
            ));
            return;
        }
    };

    let route = Route {
        cwd: cwd_path,
        provider,
        model,
        effort,
        max_tokens,
        approval_requests,
    };
    {
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state.route = Some(route);
        state.initialized = true;
        state.deltas = deltas;
    }
    // dsh's serverInfo names the wire-stable runtime; dsh-rs names itself
    // and carries its own version (a reported divergence).
    output.send(&response_frame(
        id,
        json!({"serverInfo": {"name": "dsh-rs", "version": env!("CARGO_PKG_VERSION")}}),
    ));
}

fn handle_prompt(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
    prompt_tx: &Sender<WorkItem>,
) {
    let mut state_guard = shared.state.lock().unwrap_or_else(|p| p.into_inner());
    if !state_guard.initialized {
        drop(state_guard);
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "SDK server is not initialized".to_string(),
        ));
        return;
    }
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        drop(state_guard);
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/prompt: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            drop(state_guard);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/prompt: sessionId is required".to_string(),
            ));
            return;
        }
    };
    // timeZone: type-checked, value not used (dsh-rs records no client
    // time zone; a reported omission).
    let bad_time_zone = params
        .get("timeZone")
        .is_some_and(|v| !v.is_null() && v.as_str().is_none());
    if bad_time_zone {
        drop(state_guard);
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/prompt: timeZone must be a string".to_string(),
        ));
        return;
    }
    // Text content blocks only; an image or any other block type answers
    // the unsupported-method code (the task lists images among them).
    let mut texts = Vec::new();
    match params.get("contentBlocks") {
        Some(Value::Array(blocks)) if !blocks.is_empty() => {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => match block.get("text").and_then(Value::as_str) {
                        Some(text) => texts.push(text.to_string()),
                        None => {
                            drop(state_guard);
                            output.send(&error_frame(
                                id,
                                INTERNAL_ERROR,
                                "session/prompt: a text block needs a text".to_string(),
                            ));
                            return;
                        }
                    },
                    Some(other) => {
                        drop(state_guard);
                        output.send(&error_frame(
                            id,
                            METHOD_NOT_FOUND,
                            format!("unsupported content block type: {other}"),
                        ));
                        return;
                    }
                    None => {
                        drop(state_guard);
                        output.send(&error_frame(
                            id,
                            INTERNAL_ERROR,
                            "session/prompt: a content block needs a type".to_string(),
                        ));
                        return;
                    }
                }
            }
        }
        _ => {
            drop(state_guard);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/prompt: contentBlocks must be a non-empty array".to_string(),
            ));
            return;
        }
    }

    let route = match state_guard.route.clone() {
        Some(route) => route,
        None => {
            drop(state_guard);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "SDK server is not initialized".to_string(),
            ));
            return;
        }
    };
    // Piece 10 step 6: the optional per-session folder and effort. Both
    // validate before anything is created or queued: an invalid value
    // answers the request and leaves the session map, the queue and the
    // notifications untouched.
    let requested_cwd = match params.get("cwd") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) if !value.is_empty() => {
            let mut path = PathBuf::from(value);
            if path.is_relative() {
                path = std::env::current_dir().unwrap_or_default().join(path);
            }
            match path.canonicalize() {
                Ok(path) if path.is_dir() => Some(path),
                Ok(_) => {
                    drop(state_guard);
                    output.send(&error_frame(
                        id,
                        INTERNAL_ERROR,
                        format!("session/prompt: cwd {value} is not a directory"),
                    ));
                    return;
                }
                Err(e) => {
                    drop(state_guard);
                    output.send(&error_frame(
                        id,
                        INTERNAL_ERROR,
                        format!("session/prompt: cwd {value}: {e}"),
                    ));
                    return;
                }
            }
        }
        Some(_) => {
            drop(state_guard);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/prompt: cwd must be a string".to_string(),
            ));
            return;
        }
    };
    let requested_effort = match params.get("reasoningEffort") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) if PROMPT_EFFORTS.contains(&value.as_str()) => {
            Some(value.clone())
        }
        Some(_) => {
            drop(state_guard);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/prompt: reasoningEffort must be one of off, low, high, xhigh"
                    .to_string(),
            ));
            return;
        }
    };
    // The two-agent turn: the optional `agents` count. It validates before
    // anything is created or queued, like the folder and the effort: any
    // value but 1 or 2 answers the error and leaves the session map, the
    // queue and the notifications untouched. Absent means 1 — the wire and
    // the log stay byte-identical to the single-agent turn.
    let agents = match params.get("agents") {
        None | Some(Value::Null) => 1,
        Some(Value::Number(value)) if value.as_u64() == Some(1) => 1,
        Some(Value::Number(value)) if value.as_u64() == Some(2) => 2,
        Some(_) => {
            drop(state_guard);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/prompt: agents must be 1 or 2".to_string(),
            ));
            return;
        }
    };
    // The first prompt of a session id creates it (dsh creates the session
    // on the first prompt too); the worker opens the conversation and the
    // log when it claims the prompt. The folder (piece 10 step 6): the
    // request's `cwd` when it carries one, else the route's. A later prompt
    // may repeat the same folder; a different one is refused — a session
    // runs where it ran.
    let is_new = !state_guard.sessions.contains_key(&session_id);
    if let Some(requested) = requested_cwd.as_ref() {
        if is_new {
            state_guard.sessions.insert(session_id.clone(), requested.clone());
        } else if state_guard.sessions.get(&session_id) != Some(requested) {
            let recorded = state_guard
                .sessions
                .get(&session_id)
                .cloned()
                .unwrap_or_default();
            drop(state_guard);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!(
                    "session/prompt: the session runs in {}, not {}",
                    recorded.display(),
                    requested.display()
                ),
            ));
            return;
        }
    } else if is_new {
        state_guard.sessions
            .insert(session_id.clone(), route.cwd.clone());
    }
    let pending = state_guard.pending.entry(session_id.clone()).or_insert(0);
    *pending += 1;
    // dsh wakes the agent inside the prompt handler: the running status
    // goes out before the receipt. A prompt during a running turn only
    // queues (the driver claims queued work itself), so no second status.
    let was_idle = !state_guard.running.contains(&session_id);
    if was_idle {
        state_guard.running.insert(session_id.clone());
        drop(state_guard);
        output.send(&notification(
            "session.status",
            json!({"sessionId": session_id, "status": "running"}),
        ));
    } else {
        drop(state_guard);
    }

    let item = WorkItem::Prompt {
        session_id: session_id.clone(),
        text: texts.join("\n"),
        effort: requested_effort,
        agents,
    };
    // The receipt goes out before the worker is woken. Waking it first lets a
    // fast turn race ahead and put its first event in front of the receipt;
    // dsh's order is status, receipt, then events, so the receipt is sent
    // here and the worker is only notified once it is on the wire.
    output.send(&response_frame(
        id.clone(),
        json!({"messageId": crate::session_log::uuid_v4().unwrap_or_default()}),
    ));
    if prompt_tx.send(item).is_err() {
        // The dispatcher is gone (stdin closed): nothing can run this prompt.
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/prompt: the server is shutting down".to_string(),
        ));
    }
}

fn handle_wait(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
) {
    let session_id = match wait_target(id.clone(), params, output, shared) {
        Ok(session_id) => session_id,
        Err(()) => return,
    };
    // The wait runs on its own thread: the reader never blocks on a turn,
    // so approval answers and later requests keep flowing.
    let waiter_id = id;
    let waiter_output = Arc::clone(output);
    let waiter_shared = Arc::clone(shared);
    thread::spawn(move || {
        let mut state = waiter_shared.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let queued = state.pending.get(&session_id).copied().unwrap_or(0);
            if queued == 0 && !state.running.contains(&session_id) {
                break;
            }
            state = waiter_shared
                .cv
                .wait(state)
                .unwrap_or_else(|p| p.into_inner());
        }
        drop(state);
        waiter_output.send(&response_frame(waiter_id, json!({})));
    });
}

/// The 2026-12-26 task: `session/pulse` — the session's live pulse. The
/// reader thread answers it at once, also while a turn runs: it never
/// touches the worker, the queue or the session log. The answer carries
/// `running`, the phase, `phaseMs`, the tool call's `detail`, `quietMs`
/// and `workerAlive`.
fn handle_pulse(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
) {
    let initialized = {
        let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state.initialized
    };
    if !initialized {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "SDK server is not initialized".to_string(),
        ));
        return;
    }
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/pulse: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/pulse: sessionId is required".to_string(),
            ));
            return;
        }
    };
    // One short lock of the state and of the pulse: the answer is a
    // snapshot, never a wait on the worker.
    let (running, phase, phase_ms, detail, quiet_ms, alive) = {
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        let running = state.running.contains(&session_id);
        let alive = alive_for(&mut state, &session_id).load(Ordering::SeqCst);
        let pulse = pulse_for(&mut state, &session_id);
        let now = Instant::now();
        let (phase, phase_ms, detail, quiet_ms) =
            pulse.lock().unwrap_or_else(|p| p.into_inner()).snapshot(now);
        (running, phase, phase_ms, detail, quiet_ms, alive)
    };
    output.send(&response_frame(
        id,
        json!({
            "running": running,
            "phase": phase.as_str(),
            "phaseMs": phase_ms,
            "detail": detail,
            "quietMs": quiet_ms,
            "workerAlive": alive,
        }),
    ));
}

/// Piece 10 step 1: `session/interrupt`. Sets the session's interrupt flag
/// and rejects the session's pending approval asks, then answers `{}` right
/// away — it never waits on the worker. The worker notices the flag at its
/// next boundary and ends the turn as interrupted. An interrupt of an idle
/// (or never-prompted) session is not an error: the flag is set here and the
/// worker clears it before the session's next turn runs.
fn handle_interrupt(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
    pending_calls: &Arc<PendingCalls>,
) {
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/interrupt: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/interrupt: sessionId is required".to_string(),
            ));
            return;
        }
    };
    // Set the session's interrupt flag, creating it when the session has
    // never run a turn.
    {
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .interrupts
            .entry(session_id.clone())
            .or_default()
            .store(true, Ordering::SeqCst);
        // The two-agent turn's control: when the session has one (a pair
        // turn is running), set its stop flag so the pair pump SIGTERMs the
        // group at its next poll, and SIGTERM the group at once when the
        // id is known.
        if let Some(control) = state.pair_controls.get(&session_id) {
            let control = control.lock().unwrap_or_else(|p| p.into_inner());
            control.stop.store(true, Ordering::SeqCst);
            if let Some(pid) = control.pid {
                let _ = Command::new("kill")
                    .args(["-TERM", "--", &format!("-{pid}")])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
    // Reject the session's pending approval asks, so a tool waiting on an
    // answer fails closed and the loop's stop check ends the turn.
    {
        let mut waiters = pending_calls
            .waiters
            .lock().unwrap_or_else(|p| p.into_inner());
        let doomed: Vec<Value> = waiters
            .iter()
            .filter(|(_, waiter)| waiter.0 == session_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in doomed {
            if let Some((_, tx)) = waiters.remove(&id) {
                let _ = tx.send(Err(()));
            }
        }
    }
    output.send(&response_frame(id, json!({})));
}

/// The 2026-12-26 task: `session/steer` — a text that joins the session's
/// running turn at its next step, without cutting it. Validated like
/// `session/prompt` (text blocks only) and answered by the reader at once,
/// like `session/interrupt`: under the shared state's lock, a session with
/// a turn running takes the texts at the end of its inbox and is answered
/// `{"accepted": true}`; an idle session is answered `{"accepted": false}`
/// and keeps nothing. The worker empties the inbox when the turn starts
/// and when it ends; the loop takes the texts at its boundaries.
fn handle_steer(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
) {
    let initialized = {
        let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state.initialized
    };
    if !initialized {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "SDK server is not initialized".to_string(),
        ));
        return;
    }
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/steer: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/steer: sessionId is required".to_string(),
            ));
            return;
        }
    };
    // Text content blocks only, as `session/prompt` validates them: an
    // image or any other block type answers the unsupported-method code.
    let mut texts = Vec::new();
    match params.get("contentBlocks") {
        Some(Value::Array(blocks)) if !blocks.is_empty() => {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => match block.get("text").and_then(Value::as_str) {
                        Some(text) => texts.push(text.to_string()),
                        None => {
                            output.send(&error_frame(
                                id,
                                INTERNAL_ERROR,
                                "session/steer: a text block needs a text".to_string(),
                            ));
                            return;
                        }
                    },
                    Some(other) => {
                        output.send(&error_frame(
                            id,
                            METHOD_NOT_FOUND,
                            format!("unsupported content block type: {other}"),
                        ));
                        return;
                    }
                    None => {
                        output.send(&error_frame(
                            id,
                            INTERNAL_ERROR,
                            "session/steer: a content block needs a type".to_string(),
                        ));
                        return;
                    }
                }
            }
        }
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/steer: contentBlocks must be a non-empty array".to_string(),
            ));
            return;
        }
    }
    // Under the shared state's lock: a session with a turn running takes
    // the texts at the end of its inbox; an idle one keeps nothing.
    let accepted = {
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.running.contains(&session_id) {
            false
        } else {
            let inbox = state
                .steer_inboxes
                .entry(session_id.clone())
                .or_default()
                .clone();
            let mut inbox = inbox.lock().unwrap_or_else(|p| p.into_inner());
            inbox.extend(texts);
            true
        }
    };
    output.send(&response_frame(id, json!({ "accepted": accepted })));
}

/// The turn grant ("Allow for this task"): `approval/revoke` drops the
/// session's grant at once. The reader clears the session's grant flag, so
/// the next covered ask asks again; the worker clears the same flag at the
/// start of every turn. Revoking a session with no active grant — or one the
/// server never saw — is not an error, as an interrupt of an idle session is
/// not: the answer is `{}` either way.
fn handle_revoke(id: Value, params: Option<Value>, output: &Arc<OutWriter>, shared: &Arc<Shared>) {
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "approval/revoke: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "approval/revoke: sessionId is required".to_string(),
            ));
            return;
        }
    };
    {
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .turn_grants
            .entry(session_id)
            .or_default()
            .store(false, Ordering::SeqCst);
    }
    output.send(&response_frame(id, json!({})));
}

/// Piece 10 step 4a: `session/resume`, the reader half. dsh's wire contract
/// (server.ts): `sessionId` a non-empty string, `permissionMode` an optional
/// non-empty string, no other keys — dsh validates the params first, then
/// refuses an uninitialized server and an already-open session; this follows
/// the same order. The frame is enqueued for the worker, which rebuilds the
/// session and answers the request (`{}` or an error frame); the reader sends
/// no receipt.
fn handle_resume(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
    prompt_tx: &Sender<WorkItem>,
) {
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/resume: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/resume: sessionId is required".to_string(),
            ));
            return;
        }
    };
    // dsh rejects unknown keys; same answer here.
    if let Some(key) = params
        .keys()
        .find(|key| key.as_str() != "sessionId" && key.as_str() != "permissionMode")
    {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!(
                "session/resume: unknown parameter {key:?}; expected sessionId and optional permissionMode"
            ),
        ));
        return;
    }
    // dsh-rs has no permission-presets service, so a resume that carries one
    // fails as dsh's does without the service.
    if params.contains_key("permissionMode") {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/resume permissionMode requires the permission-presets service".to_string(),
        ));
        return;
    }
    {
        let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.initialized {
            drop(state);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "SDK server is not initialized".to_string(),
            ));
            return;
        }
        // A session this server has open (prompted or resumed) is dsh's
        // "already open or opening" error; the worker re-checks its own map
        // when it claims the resume.
        if state.sessions.contains_key(&session_id) {
            drop(state);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!("SDK session is already open or opening: {session_id}"),
            ));
            return;
        }
    }
    if prompt_tx
        .send(WorkItem::Resume {
            session_id: session_id.clone(),
            request_id: id.clone(),
        })
        .is_err()
    {
        // The dispatcher is gone (stdin closed): nothing can rebuild it.
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/resume: the server is shutting down".to_string(),
        ));
    }
}

/// `session/compact`: the on-demand `/compact`. The reader validates the
/// params, marks the session busy (so `session/wait` waits for it and the
/// status order matches a prompt's), and enqueues the frame for the worker.
/// The worker applies [`Compactor::compact_now`] and answers the request once
/// with the outcome; the reader sends no receipt. Like a prompt, the item goes
/// through the session's work queue, so a compact queued behind a running turn
/// waits for that turn and a prompt queued after it waits for the compact.
fn handle_compact(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
    prompt_tx: &Sender<WorkItem>,
) {
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/compact: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/compact: sessionId is required".to_string(),
            ));
            return;
        }
    };
    // The optional "preserve in particular" text. A non-string is an error;
    // an empty or whitespace-only string is passed through and `compact_now`
    // treats it as no text.
    let instructions = match params.get("instructions") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_str() {
            Some(text) => Some(text.to_string()),
            None => {
                output.send(&error_frame(
                    id,
                    INTERNAL_ERROR,
                    "session/compact: instructions must be a string".to_string(),
                ));
                return;
            }
        },
    };
    {
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.initialized {
            drop(state);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "SDK server is not initialized".to_string(),
            ));
            return;
        }
        // Mark the session busy before the worker is woken: the compact is
        // queued work, so `session/wait` waits for it and the running status
        // goes out before the worker can claim it. A compact during a running
        // turn only queues (the worker claims queued work itself), so no
        // second status.
        let pending = state.pending.entry(session_id.clone()).or_insert(0);
        *pending += 1;
        let was_idle = !state.running.contains(&session_id);
        if was_idle {
            state.running.insert(session_id.clone());
            drop(state);
            output.send(&notification(
                "session.status",
                json!({"sessionId": session_id.as_str(), "status": "running"}),
            ));
        } else {
            drop(state);
        }
    }
    if prompt_tx
        .send(WorkItem::Compact {
            session_id: session_id.clone(),
            request_id: id.clone(),
            instructions,
        })
        .is_err()
    {
        // The dispatcher is gone (stdin closed): nothing can run this compact.
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/compact: the server is shutting down".to_string(),
        ));
    }
}

/// Piece 10 step 4a: `session/list`, a dsh-rs extension dsh does not have.
/// Params: none, or an object with an optional `cwd` (an exact directory
/// match); unknown keys are rejected. No `initialize` needed: it only reads
/// the session root.
fn handle_list(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    sessions_root: &Option<PathBuf>,
) {
    let cwd_filter = match params {
        None | Some(Value::Null) => None,
        Some(params) => {
            let Some(object) = params.as_object() else {
                output.send(&error_frame(
                    id,
                    INTERNAL_ERROR,
                    "session/list: params must be an object".to_string(),
                ));
                return;
            };
            if let Some(key) = object.keys().find(|key| key.as_str() != "cwd") {
                output.send(&error_frame(
                    id,
                    INTERNAL_ERROR,
                    format!("session/list: unknown parameter {key:?}; expected optional cwd"),
                ));
                return;
            }
            match object.get("cwd") {
                None | Some(Value::Null) => None,
                Some(value) => match value.as_str() {
                    Some(cwd) => Some(cwd.to_string()),
                    None => {
                        output.send(&error_frame(
                            id,
                            INTERNAL_ERROR,
                            "session/list: cwd must be a string".to_string(),
                        ));
                        return;
                    }
                },
            }
        }
    };
    let root = match resolve_root(sessions_root.as_deref()) {
        Ok(root) => root,
        Err(e) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!("session/list: {e}"),
            ));
            return;
        }
    };
    let list = session_store::list_sessions(&root, cwd_filter.as_deref());
    let items: Vec<Value> = list
        .entries
        .into_iter()
        .map(|entry| {
            let mut item = json!({
                "sessionId": entry.session_id,
                "title": entry.title,
                "cwd": entry.cwd,
                "createdAt": entry.created_at,
                "updatedAt": entry.updated_at,
                "label": entry.label,
                // The sessions task: the meta.json beside the log rides
                // every item, read fresh (never from the summary cache).
                "archived": entry.archived,
                "customTitle": entry.custom_title,
                "lastEnd": entry.last_end,
                "workedMs": entry.worked_ms,
                "turns": entry.turns,
            });
            // The change figures only when the session has saved reports.
            if let (Some(files_changed), Some(added), Some(removed)) =
                (entry.files_changed, entry.added, entry.removed)
            {
                item["filesChanged"] = json!(files_changed);
                item["added"] = json!(added);
                item["removed"] = json!(removed);
            }
            item
        })
        .collect();
    // STEP 2 of the status strip task: the time-estimate sample rides the
    // list at the top level — every completed turn of 10 minutes or more in
    // all sessions, oldest first, newest 60. The cwd filter does not touch
    // it.
    output.send(&response_frame(
        id,
        json!({"items": items, "taskMinutes": list.task_minutes}),
    ));
}

// ---- Sessions task: session/update, session/search, session/export ----
//
// The three session tools. `session/update` writes the small `meta.json`
// beside a session log — never the log itself, so the log stays append-only
// and a resume of the session is byte-identical. `session/search` scans the
// logs and runs on its own thread, like `files/list`. `session/export` reads
// one log and writes a Markdown file, never overwriting.

/// The custom title cap of `session/update`: at most this many characters.
const UPDATE_TITLE_MAX_CHARS: usize = 120;

/// `session/search` (the sessions task): the query must carry at least this
/// many characters, and the answer carries at most this many sessions.
const SEARCH_MIN_QUERY_CHARS: usize = 3;
const SEARCH_MAX_LIMIT: usize = 30;

/// `session/update {sessionId, title?, archived?}` (the sessions task):
/// writes the session's `meta.json`, the small file beside the log. The log
/// is never touched, so it stays append-only. `title` is trimmed, must be
/// one line of at most [`UPDATE_TITLE_MAX_CHARS`] characters, and an empty
/// one removes the custom title; `archived` sets the archive flag. It works
/// while the session runs: the meta is independent of the log.
fn handle_update(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    sessions_root: &Option<PathBuf>,
) {
    let Some(object) = params.as_ref().and_then(Value::as_object) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/update: params must be an object".to_string(),
        ));
        return;
    };
    if let Some(key) = object.keys().find(|key| {
        key.as_str() != "sessionId" && key.as_str() != "title" && key.as_str() != "archived"
    }) {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!(
                "session/update: unknown parameter {key:?}; expected sessionId, title or archived"
            ),
        ));
        return;
    }
    let Some(Value::String(session_id)) = object.get("sessionId") else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/update: sessionId must be a string".to_string(),
        ));
        return;
    };
    if session_id.is_empty() {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/update: sessionId must not be empty".to_string(),
        ));
        return;
    }
    // The nested option: the outer one says the `title` field is present at
    // all, the inner one says what to set (`None` of the inner removes the
    // custom title, an empty one after trimming being the task's rule).
    let title: Option<Option<String>> = match object.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.contains('\n') {
                output.send(&error_frame(
                    id,
                    INTERNAL_ERROR,
                    "session/update: title must be one line".to_string(),
                ));
                return;
            }
            if trimmed.chars().count() > UPDATE_TITLE_MAX_CHARS {
                output.send(&error_frame(
                    id,
                    INTERNAL_ERROR,
                    format!(
                        "session/update: title must be at most {UPDATE_TITLE_MAX_CHARS} characters"
                    ),
                ));
                return;
            }
            Some(if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            })
        }
        Some(_) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/update: title must be a string".to_string(),
            ));
            return;
        }
    };
    let archived = match object.get("archived") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/update: archived must be a boolean".to_string(),
            ));
            return;
        }
    };
    if title.is_none() && archived.is_none() {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/update: nothing to update; expected title or archived".to_string(),
        ));
        return;
    }
    let root = match resolve_root(sessions_root.as_deref()) {
        Ok(root) => root,
        Err(e) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!("session/update: {e}"),
            ));
            return;
        }
    };
    let log = match session_store::find_session_log(&root, session_id) {
        Ok(log) => log,
        Err(e) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!("session/update: {e}"),
            ));
            return;
        }
    };
    let mut meta = session_store::read_meta(&log);
    if let Some(title) = title {
        meta.title = title;
    }
    if let Some(archived) = archived {
        meta.archived = archived;
    }
    if let Err(e) = session_store::write_meta(&log, &meta) {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!("session/update: {e}"),
        ));
        return;
    }
    output.send(&response_frame(id, json!({})));
}

/// `session/search {query, limit?}` (the sessions task): answers the
/// sessions whose user messages or assistant text carry `query`
/// (case-insensitive, at least [`SEARCH_MIN_QUERY_CHARS`] characters),
/// newest first, up to [`SEARCH_MAX_LIMIT`] of them, each with one snippet
/// of at most 120 characters around the first match. The scan runs on its
/// own thread — like `files/list` — so the reader never blocks. No
/// `initialize` needed: it only reads the session root.
fn handle_search(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    sessions_root: &Option<PathBuf>,
) {
    let Some(object) = params.as_ref().and_then(Value::as_object) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/search: params must be an object".to_string(),
        ));
        return;
    };
    if let Some(key) = object
        .keys()
        .find(|key| key.as_str() != "query" && key.as_str() != "limit")
    {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!(
                "session/search: unknown parameter {key:?}; expected query or limit"
            ),
        ));
        return;
    }
    let query = match object.get("query") {
        Some(Value::String(value)) => value.trim().to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/search: query must be a string".to_string(),
            ));
            return;
        }
    };
    if query.chars().count() < SEARCH_MIN_QUERY_CHARS {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!(
                "session/search: query must be at least {SEARCH_MIN_QUERY_CHARS} characters"
            ),
        ));
        return;
    }
    let limit = match object.get("limit") {
        None | Some(Value::Null) => SEARCH_MAX_LIMIT,
        Some(Value::Number(value)) => match value.as_u64() {
            Some(value) if value >= 1 => (value as usize).min(SEARCH_MAX_LIMIT),
            _ => {
                output.send(&error_frame(
                    id,
                    INTERNAL_ERROR,
                    "session/search: limit must be a positive integer".to_string(),
                ));
                return;
            }
        },
        Some(_) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/search: limit must be a number".to_string(),
            ));
            return;
        }
    };
    let root = match resolve_root(sessions_root.as_deref()) {
        Ok(root) => root,
        Err(e) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!("session/search: {e}"),
            ));
            return;
        }
    };
    let output = Arc::clone(output);
    thread::spawn(move || {
        let hits = session_store::search_sessions(&root, &query, limit);
        let items: Vec<Value> = hits
            .into_iter()
            .map(|hit| {
                json!({
                    "sessionId": hit.session_id,
                    "label": hit.label,
                    "cwd": hit.cwd,
                    "updatedAt": hit.updated_at,
                    "snippet": hit.snippet,
                })
            })
            .collect();
        output.send(&response_frame(id, json!({"items": items})));
    });
}

/// `session/export {sessionId, path}` (the sessions task): writes the
/// session as Markdown — title, folder, dates, then user messages and
/// assistant text in order and each tool call as one line; no reasoning and
/// no tool output. It never overwrites: a taken name gains `-2`, `-3`, ...
/// before its extension, and the final path comes back. No `initialize`
/// needed: it only reads the session root.
fn handle_export(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    sessions_root: &Option<PathBuf>,
) {
    let Some(object) = params.as_ref().and_then(Value::as_object) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/export: params must be an object".to_string(),
        ));
        return;
    };
    if let Some(key) = object
        .keys()
        .find(|key| key.as_str() != "sessionId" && key.as_str() != "path")
    {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!(
                "session/export: unknown parameter {key:?}; expected sessionId and path"
            ),
        ));
        return;
    }
    let Some(Value::String(session_id)) = object.get("sessionId") else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/export: sessionId must be a string".to_string(),
        ));
        return;
    };
    if session_id.is_empty() {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/export: sessionId must not be empty".to_string(),
        ));
        return;
    }
    let Some(Value::String(path)) = object.get("path") else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/export: path must be a string".to_string(),
        ));
        return;
    };
    if path.is_empty() {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/export: path must not be empty".to_string(),
        ));
        return;
    }
    let root = match resolve_root(sessions_root.as_deref()) {
        Ok(root) => root,
        Err(e) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!("session/export: {e}"),
            ));
            return;
        }
    };
    match session_store::export_session(&root, session_id, Path::new(path)) {
        Ok(final_path) => output.send(&response_frame(
            id,
            json!({"path": final_path.display().to_string()}),
        )),
        Err(e) => output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!("session/export: {e}"),
        )),
    }
}

// ---- STEP 3: the `@` file mentions — the `files/list` workspace index ----
//
// dsh's file-reference search, ported: a workspace is indexed once (a git
// listing in a repo, a walk otherwise), the index is cached per cwd and
// rebuilt in the background past a 10-second age while the old one keeps
// answering, and a query ranks the candidates exactly as dsh's
// `file-reference-local` does. The whole answer runs on its own thread, so
// the reader never blocks on a walk and approval answers keep arriving.

/// A workspace index stops here: a workspace with more entries is truncated
/// at build time, so the index never grows without bound.
const FILE_INDEX_MAX_ENTRIES: usize = 50_000;
/// The results one `files/list` query returns (dsh's `maxResults`).
const FILE_LIST_MAX_RESULTS: usize = 20;
/// An index older than this is rebuilt in the background; the old one keeps
/// answering until the replacement lands.
const FILE_INDEX_FRESH: Duration = Duration::from_secs(10);
/// The directories dsh's file search skips, and the walk skips too: build
/// artifacts, dependency caches and virtual environments.
const FILE_SEARCH_EXCLUDED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "dist",
    "build",
    "out",
    "coverage",
    "target",
    ".next",
    ".nuxt",
    ".turbo",
    ".venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".gradle",
];

/// One workspace-index candidate: a path relative to the cwd (no trailing
/// slash) and whether it is a directory.
#[derive(Clone)]
struct FileEntry {
    path: String,
    is_dir: bool,
}

/// A cached workspace index. `entries` sits behind an `Arc` so query threads
/// read it without holding the cache lock; `built_at` drives the freshness
/// rule and `rebuilding` keeps one background rebuild per cwd at most.
struct CachedIndex {
    entries: Arc<Vec<FileEntry>>,
    built_at: Instant,
    rebuilding: bool,
}

/// The per-cwd file index cache every `files/list` thread shares.
struct FileIndexCache {
    inner: Mutex<HashMap<PathBuf, CachedIndex>>,
}

impl FileIndexCache {
    fn new() -> Self {
        FileIndexCache {
            inner: Mutex::new(HashMap::new()),
        }
    }
}

/// `files/list { cwd, query }`: answers with at most
/// [`FILE_LIST_MAX_RESULTS`] candidates ranked by `query`. The answer is
/// computed on its own thread — index build and ranking alike — so the reader
/// never blocks. No `initialize` needed: it only reads the workspace.
fn handle_files_list(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
) {
    let (cwd, query) = match parse_files_list_params(params) {
        Ok(value) => value,
        Err(message) => {
            output.send(&error_frame(id, INTERNAL_ERROR, message));
            return;
        }
    };
    let output = Arc::clone(output);
    let cache = Arc::clone(&shared.file_indexes);
    thread::spawn(move || {
        let candidates = list_files(&cache, Path::new(&cwd), &query);
        let items: Vec<Value> = candidates
            .iter()
            .map(|entry| {
                json!({
                    "path": entry.path,
                    "kind": if entry.is_dir { "directory" } else { "file" },
                })
            })
            .collect();
        output.send(&response_frame(id, json!({ "candidates": items })));
    });
}

/// The `files/list` params: `cwd` and `query` are both required strings and
/// no other key is allowed.
fn parse_files_list_params(params: Option<Value>) -> Result<(String, String), String> {
    let Some(object) = params.as_ref().and_then(Value::as_object) else {
        return Err("files/list: params must be an object".to_string());
    };
    if let Some(key) = object.keys().find(|key| key.as_str() != "cwd" && key.as_str() != "query") {
        return Err(format!(
            "files/list: unknown parameter {key:?}; expected cwd and query"
        ));
    }
    let cwd = match object.get("cwd") {
        Some(Value::String(value)) => value.clone(),
        _ => return Err("files/list: cwd must be a string".to_string()),
    };
    let query = match object.get("query") {
        Some(Value::String(value)) => value.clone(),
        _ => return Err("files/list: query must be a string".to_string()),
    };
    if cwd.is_empty() {
        return Err("files/list: cwd must not be empty".to_string());
    }
    Ok((cwd, query))
}

/// One `files/list` query. dsh's rule: backslashes become slashes, and an
/// empty query or one carrying a slash is directory-scoped (the part before
/// the last slash is the directory, the rest the fragment); anything else is
/// a global search over the whole index.
fn list_files(cache: &Arc<FileIndexCache>, cwd: &Path, query: &str) -> Vec<FileEntry> {
    let normalized = query.replace('\\', "/");
    if normalized.is_empty() || normalized.contains('/') {
        let split = normalized.rfind('/');
        let (directory, fragment) = match split {
            None => ("", normalized.as_str()),
            Some(index) => (&normalized[..index + 1], &normalized[index + 1..]),
        };
        list_directory(cache, cwd, directory, fragment)
    } else {
        global_search(cache, cwd, &normalized)
    }
}

/// The directory-scoped answer: the direct children of `directory` whose
/// names match `fragment`, ranked by it.
fn list_directory(
    cache: &Arc<FileIndexCache>,
    cwd: &Path,
    directory: &str,
    fragment: &str,
) -> Vec<FileEntry> {
    // A directory whose path crosses an excluded directory lists nothing.
    if directory
        .split('/')
        .any(|segment| FILE_SEARCH_EXCLUDED_DIRS.contains(&segment))
    {
        return Vec::new();
    }
    let entries = index_for(cache, cwd);
    let mut candidates: Vec<FileEntry> = Vec::new();
    for entry in entries.iter() {
        // Direct children only: the path starts with `directory` and the
        // remainder carries no further slash.
        let Some(rest) = entry.path.strip_prefix(directory) else {
            continue;
        };
        if rest.is_empty() || rest.contains('/') {
            continue;
        }
        // Dotfiles stay hidden unless the fragment asks for them.
        if rest.starts_with('.') && !fragment.starts_with('.') {
            continue;
        }
        if entry.is_dir && FILE_SEARCH_EXCLUDED_DIRS.contains(&rest) {
            continue;
        }
        candidates.push(entry.clone());
    }
    rank_candidates(&candidates, fragment)
}

/// The global answer: every indexed entry visible to the query, ranked.
fn global_search(cache: &Arc<FileIndexCache>, cwd: &Path, query: &str) -> Vec<FileEntry> {
    let entries = index_for(cache, cwd);
    let candidates: Vec<FileEntry> = entries
        .iter()
        .filter(|entry| visible_for_global_query(&entry.path, query))
        .cloned()
        .collect();
    rank_candidates(&candidates, query)
}

/// dsh's `visibleForGlobalQuery`: a query that opens with a dot or a `/.`
/// sees dotfiles; otherwise any path with a dot segment stays hidden.
fn visible_for_global_query(path: &str, query: &str) -> bool {
    if query.starts_with('.') || query.contains("/.") {
        return true;
    }
    !path.split('/').any(|segment| segment.starts_with('.'))
}

/// The index for `cwd`, building it on this thread the first time and
/// scheduling a background rebuild once it is past [`FILE_INDEX_FRESH`]. The
/// old entries keep answering while a rebuild runs.
fn index_for(cache: &Arc<FileIndexCache>, cwd: &Path) -> Arc<Vec<FileEntry>> {
    let (entries, start_rebuild) = {
        let mut map = cache.inner.lock().unwrap_or_else(|p| p.into_inner());
        match map.get_mut(cwd) {
            Some(index) => {
                let stale = index.built_at.elapsed() > FILE_INDEX_FRESH;
                let mut start = false;
                if stale && !index.rebuilding {
                    index.rebuilding = true;
                    start = true;
                }
                (Some(Arc::clone(&index.entries)), start)
            }
            None => (None, false),
        }
    };
    if start_rebuild {
        let cwd = cwd.to_path_buf();
        let cache = Arc::clone(cache);
        thread::spawn(move || {
            let built = Arc::new(build_index(&cwd));
            let mut map = cache.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(index) = map.get_mut(&cwd) {
                index.entries = built;
                index.built_at = Instant::now();
                index.rebuilding = false;
            }
        });
    }
    match entries {
        Some(entries) => entries,
        None => {
            // The first query for this cwd builds on this thread — the
            // reader is already unblocked; this is the query's own thread.
            let built = Arc::new(build_index(cwd));
            let mut map = cache.inner.lock().unwrap_or_else(|p| p.into_inner());
            map.entry(cwd.to_path_buf()).or_insert_with(|| CachedIndex {
                entries: Arc::clone(&built),
                built_at: Instant::now(),
                rebuilding: false,
            });
            Arc::clone(&map.get(cwd).expect("the index was just inserted").entries)
        }
    }
}

/// Builds one workspace index: a git repo's candidates come from
/// `git ls-files -co --exclude-standard`; anything else gets a walk that
/// skips dsh's excluded directories and never follows a link.
fn build_index(cwd: &Path) -> Vec<FileEntry> {
    match git_ls_files(cwd) {
        Some(files) => entries_from_git_files(&files),
        None => walk_index(cwd),
    }
}

/// `true` with the listed files when `cwd` is inside a git work tree, else
/// `None`. Uses `-z` so a non-ASCII or unusual path is never quoted.
fn git_ls_files(cwd: &Path) -> Option<Vec<String>> {
    let inside = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--is-inside-work-tree"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return None;
    }
    let listing = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !listing.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&listing.stdout);
    Some(
        text.split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// The files from `git ls-files`, plus every parent directory of each file
/// as a directory candidate, deduplicated and capped.
fn entries_from_git_files(files: &[String]) -> Vec<FileEntry> {
    let mut entries: Vec<FileEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for file in files {
        if entries.len() >= FILE_INDEX_MAX_ENTRIES {
            break;
        }
        if seen.insert(file.clone()) {
            entries.push(FileEntry {
                path: file.clone(),
                is_dir: false,
            });
        }
        let Some(parent) = Path::new(file).parent() else {
            continue;
        };
        let mut ancestor = PathBuf::new();
        for component in parent.components() {
            ancestor.push(component);
            let key = ancestor.to_string_lossy().to_string();
            if seen.insert(key.clone()) {
                entries.push(FileEntry { path: key, is_dir: true });
            }
            if entries.len() >= FILE_INDEX_MAX_ENTRIES {
                return entries;
            }
        }
    }
    entries
}

/// The walk for a non-git workspace: files and directories, skipping dsh's
/// excluded directories. A symlink is never followed and never listed, so a
/// link out of the cwd can never enter the index.
fn walk_index(cwd: &Path) -> Vec<FileEntry> {
    let mut entries: Vec<FileEntry> = Vec::new();
    let mut queue: Vec<String> = vec![String::new()];
    while let Some(rel_dir) = queue.pop() {
        let absolute = if rel_dir.is_empty() {
            cwd.to_path_buf()
        } else {
            cwd.join(&rel_dir)
        };
        let Ok(read) = std::fs::read_dir(&absolute) else {
            continue;
        };
        for entry in read.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let rel = if rel_dir.is_empty() {
                name.clone()
            } else {
                format!("{rel_dir}/{name}")
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if FILE_SEARCH_EXCLUDED_DIRS.contains(&name.as_str()) {
                    continue;
                }
                entries.push(FileEntry {
                    path: rel.clone(),
                    is_dir: true,
                });
                if entries.len() >= FILE_INDEX_MAX_ENTRIES {
                    return entries;
                }
                queue.push(rel);
            } else {
                entries.push(FileEntry { path: rel, is_dir: false });
                if entries.len() >= FILE_INDEX_MAX_ENTRIES {
                    return entries;
                }
            }
        }
    }
    entries
}

/// dsh's `rankCandidates`: score every candidate, drop the unscored ones,
/// then sort by score (high first), directory before file, shorter path first
/// (only when there is a query), and finally alphabetically. Takes the top
/// [`FILE_LIST_MAX_RESULTS`].
fn rank_candidates(entries: &[FileEntry], query: &str) -> Vec<FileEntry> {
    let needle = query.to_lowercase();
    let mut scored: Vec<(i64, FileEntry)> = Vec::new();
    for entry in entries {
        if let Some(score) = score_candidate(entry, &needle) {
            scored.push((score, entry.clone()));
        }
    }
    scored.sort_by(|left, right| {
        let (score_left, entry_left) = left;
        let (score_right, entry_right) = right;
        score_right
            .cmp(score_left)
            .then_with(|| directory_rank(entry_left).cmp(&directory_rank(entry_right)))
            .then_with(|| {
                if query.is_empty() {
                    std::cmp::Ordering::Equal
                } else {
                    entry_left.path.len().cmp(&entry_right.path.len())
                }
            })
            .then_with(|| entry_left.path.cmp(&entry_right.path))
    });
    scored
        .into_iter()
        .map(|(_, entry)| entry)
        .take(FILE_LIST_MAX_RESULTS)
        .collect()
}

/// dsh's `kindRank`: a directory sorts before a file.
fn directory_rank(entry: &FileEntry) -> u8 {
    if entry.is_dir {
        0
    } else {
        1
    }
}

/// dsh's `scoreCandidate`, with the query already lowercased: exact name,
/// then name prefix, then name contains, then path contains, then the query
/// as a subsequence of the path; a directory earns a 25-point bonus.
fn score_candidate(entry: &FileEntry, needle: &str) -> Option<i64> {
    if needle.is_empty() {
        return Some(0);
    }
    let path = entry.path.to_lowercase();
    let name = &path[path.rfind('/').map(|index| index + 1).unwrap_or(0)..];
    let bonus: i64 = if entry.is_dir { 25 } else { 0 };
    if name == needle {
        return Some(1000 + bonus);
    }
    if name.starts_with(needle) {
        return Some(900 + bonus);
    }
    if name.contains(needle) {
        return Some(700 + bonus);
    }
    if path.contains(needle) {
        return Some(500 + bonus);
    }
    subsequence_score(&path, needle).map(|score| 300 + score + bonus)
}

/// dsh's `subsequenceScore`: the query's characters in order inside the
/// target; the score is `max(0, 100 - gap)`, the gap being the characters
/// skipped between matched ones. `None` when a character is missing.
fn subsequence_score(target: &str, query: &str) -> Option<i64> {
    let target_chars: Vec<char> = target.chars().collect();
    let mut target_index = 0usize;
    let mut gap = 0i64;
    for character in query.chars() {
        let found = target_chars[target_index..]
            .iter()
            .position(|candidate| *candidate == character)
            .map(|offset| target_index + offset)?;
        gap += found as i64 - target_index as i64;
        target_index = found + 1;
    }
    Some((100 - gap).max(0))
}

/// Piece 10 step 4a: `session/events`, a dsh-rs extension dsh does not have.
/// Params: `sessionId` (a non-empty string), no other keys. Returns the
/// session's log events as JSON, the header excluded. No `initialize`
/// needed: it only reads the session root.
fn handle_events(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    sessions_root: &Option<PathBuf>,
) {
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/events: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/events: sessionId is required".to_string(),
            ));
            return;
        }
    };
    if let Some(key) = params.keys().find(|key| key.as_str() != "sessionId") {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!("session/events: unknown parameter {key:?}; expected sessionId"),
        ));
        return;
    }
    let root = match resolve_root(sessions_root.as_deref()) {
        Ok(root) => root,
        Err(e) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!("session/events: {e}"),
            ));
            return;
        }
    };
    match session_store::read_events(&root, &session_id) {
        Ok(events) => {
            // Piece 11: the saved per-turn change reports, so reopening an
            // old session shows its cards again. An unreadable or missing
            // report directory is simply no cards — the endpoint never fails
            // on one.
            let changes = session_store::read_turn_changes(&root, &session_id);
            output.send(&response_frame(
                id,
                json!({"events": events, "changes": changes}),
            ))
        }
        Err(e) => output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!("session/events: {e}"),
        )),
    }
}

/// `session/fork`: a new session with everything that happened before one
/// turn of an existing session. The reader answers it directly, like
/// `session/events` — the copy is built beside the log, no worker involved.
fn handle_fork(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    sessions_root: &Option<PathBuf>,
) {
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/fork: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/fork: sessionId is required".to_string(),
            ));
            return;
        }
    };
    let turn = match params.get("turn").and_then(Value::as_u64) {
        Some(value) => value,
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/fork: turn is required".to_string(),
            ));
            return;
        }
    };
    if let Some(key) = params
        .keys()
        .find(|key| key.as_str() != "sessionId" && key.as_str() != "turn")
    {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!("session/fork: unknown parameter {key:?}; expected sessionId and turn"),
        ));
        return;
    }
    let root = match resolve_root(sessions_root.as_deref()) {
        Ok(root) => root,
        Err(e) => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                format!("session/fork: {e}"),
            ));
            return;
        }
    };
    match session_store::fork_session(&root, &session_id, turn) {
        Ok(new_id) => output.send(&response_frame(id, json!({"sessionId": new_id}))),
        Err(e) => output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!("session/fork: {e}"),
        )),
    }
}

fn handle_working_directory_get(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
) {
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/working-directory/get: params are required".to_string(),
        ));
        return;
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/working-directory/get: sessionId is required".to_string(),
            ));
            return;
        }
    };
    let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
    if !state.initialized {
        drop(state);
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "SDK server is not initialized".to_string(),
        ));
        return;
    }
    let route = match state.route.clone() {
        Some(route) => route,
        None => {
            drop(state);
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "SDK server is not initialized".to_string(),
            ));
            return;
        }
    };
    // An unknown id creates the session (dsh's rule for this method).
    let cwd = state
        .sessions
        .entry(session_id)
        .or_insert_with(|| route.cwd.clone())
        .clone();
    drop(state);
    output.send(&response_frame(id, json!({"cwd": cwd.to_string_lossy()})));
}

/// The shared checks of `session/wait`: initialized, a sessionId, and a
/// session that exists (wait never creates one, as dsh's does not).
fn wait_target(
    id: Value,
    params: Option<Value>,
    output: &Arc<OutWriter>,
    shared: &Arc<Shared>,
) -> Result<String, ()> {
    let Some(params) = params.and_then(|p| p.as_object().cloned()) else {
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "session/wait: params are required".to_string(),
        ));
        return Err(());
    };
    let session_id = match params.get("sessionId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            output.send(&error_frame(
                id,
                INTERNAL_ERROR,
                "session/wait: sessionId is required".to_string(),
            ));
            return Err(());
        }
    };
    let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
    if !state.initialized {
        drop(state);
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            "SDK server is not initialized".to_string(),
        ));
        return Err(());
    }
    if !state.sessions.contains_key(&session_id) {
        drop(state);
        output.send(&error_frame(
            id,
            INTERNAL_ERROR,
            format!("unknown SDK session: {session_id}"),
        ));
        return Err(());
    }
    Ok(session_id)
}

// ---------------------------------------------------------------------------
// The dispatcher thread: one worker per session, never waiting on a turn
// ---------------------------------------------------------------------------

/// Piece 8c: the dispatcher. Every WorkItem the reader admits arrives here,
/// in arrival order. The map holds one queue per session: the first item of
/// a session creates its channel and spawns that session's worker, and every
/// later item of the session forwards to the same queue. The dispatcher only
/// forwards — it never runs a turn and never waits for one, so two sessions'
/// turns run at the same time.
///
/// The loop ends when the reader drops its end, which it does on stdin
/// close — after setting the global stop flag, so every running turn ends at
/// its next boundary. The dispatcher then drops the workers' senders (their
/// queued prompts drop with them), joins every worker, and shuts the state
/// down once: a worker must not call [`shutdown_state`] itself, because one
/// worker ending would silence the others.
fn dispatcher_loop(
    item_rx: Receiver<WorkItem>,
    shared: Arc<Shared>,
    output: Arc<OutWriter>,
    pending_calls: Arc<PendingCalls>,
    config: Arc<ServeConfig>,
    refresher: Option<Arc<LibraryRefresher>>,
    snapshots: Option<Arc<Snapshotter>>,
) {
    // Session id -> the session's worker queue.
    let mut senders: HashMap<String, Sender<WorkItem>> = HashMap::new();
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
    while let Ok(item) = item_rx.recv() {
        let session_id = item.session_id().to_string();
        let tx = match senders.get(&session_id) {
            Some(tx) => tx.clone(),
            None => {
                let (tx, rx) = mpsc::channel::<WorkItem>();
                let worker_shared = Arc::clone(&shared);
                let worker_output = Arc::clone(&output);
                let worker_pending = Arc::clone(&pending_calls);
                let worker_config = Arc::clone(&config);
                // Piece B3: every worker of the server asks through the one
                // refresher, so two sessions never refresh at once.
                let worker_refresher = refresher.clone();
                // Piece 11: every worker snapshots its own session's folder
                // through the one snapshotter.
                let worker_snapshots = snapshots.clone();
                // The 2026-12-26 task: this thread is about to run the
                // session's turns — the pulse says the worker is alive.
                {
                    let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                    alive_for(&mut state, &session_id).store(true, Ordering::SeqCst);
                }
                // The thread's own copy of the id: the map below keeps the
                // original.
                let worker_session_id = session_id.clone();
                let handle = thread::spawn(move || {
                    // The 2026-12-26 task (repaired): the guard clears the
                    // session's flag when the thread ends — panic or return.
                    let _guard = WorkerAliveGuard::new(Arc::clone(&worker_shared), &worker_session_id);
                    worker_loop(
                        rx,
                        worker_shared.clone(),
                        worker_output,
                        worker_pending,
                        worker_config,
                        worker_refresher,
                        worker_snapshots,
                    );
                });
                workers.push(handle);
                senders.insert(session_id.clone(), tx.clone());
                tx
            }
        };
        if tx.send(item).is_err() {
            // The session's worker is gone: shutdown is already under way.
            // Forget the queue, so a later item would start a fresh worker.
            senders.remove(&session_id);
        }
    }
    // stdin closed: drop every queue (the workers parked on one wake with a
    // disconnected channel; the running turns already stopped at their next
    // boundary), join every worker, then shut the state down once.
    drop(senders);
    for worker in workers {
        let _ = worker.join();
    }
    shutdown_state(&shared);
}

// ---------------------------------------------------------------------------
// The session's worker: one session at a time, prompts queue between turns
// ---------------------------------------------------------------------------

/// One session's live state, owned by the worker: the conversation, the
/// session writer (whose listener streams every event to the client), the
/// turn number, and the opening messages of turn 1.
struct SessionRuntime {
    conversation: Conversation,
    writer: SessionWriter,
    turn: u64,
    opening: Vec<live::OpeningMessage>,
    /// The number of opening messages at the head of the conversation: a new
    /// session's turn-1 opening length, or — for a resumed session — the
    /// opening messages the replayed log really carries. Compaction never
    /// summarizes the messages before this index.
    opening_count: usize,
    /// The session's ledger of user-typed messages (piece 9b): lives with
    /// the session, not with the per-prompt compactor, so entries shadowed
    /// by earlier compactions and by earlier prompts are still there.
    user_ledger: UserLedger,
    /// The session's notebook, shared with the writer that feeds it and with
    /// every compactor; `None` when it is off.
    notebook: Option<Rc<RefCell<Notebook>>>,
    /// The session's task list (`todo_write`): lives with the session, shared
    /// with the per-turn tools wrapper, rebuilt from the log on resume.
    todo: Rc<RefCell<TodoState>>,
    /// The session's background job registry (piece: background commands):
    /// lives with the session, shared with every turn's tools wrapper; the
    /// job list belongs to the session, never to a turn.
    jobs: Rc<RefCell<JobRegistry>>,
    /// The session's repeat-run counter (repeat notice): counts the failed
    /// runs of each test key in a row; lives with the session, shared with
    /// every turn's tools wrapper, seeded from the replayed log on resume,
    /// so a compaction or a restart does not put the count back to 0.
    repeat_runs: Rc<RefCell<RepeatRuns>>,
    /// The estimate basis of the session's last turn (STEP 3): the last
    /// priced response's usage and the request offset it answered. A later
    /// `/compact` prices its figures with it; `None` when no response has
    /// been priced — a resumed session, or a turn that ended without one.
    last_basis: Option<Basis>,
}

/// Bridges the boxed model the factory produces to the loop's `impl Model`
/// parameter: `dyn Model` is unsized, so it cannot go through a generic
/// bound on its own.
struct BoxedModel(Box<dyn Model>);

impl Model for BoxedModel {
    fn turn(&mut self, request: &str) -> Result<dsh_llm::Turn, String> {
        self.0.turn(request)
    }

    /// Piece 10 step 1: forward to the inner model, so serve's attach of the
    /// stop state reaches a live model (a scripted model keeps the default,
    /// which does nothing, and never streams deltas).
    fn attach_deltas(&mut self, attachment: DeltaAttachment) {
        self.0.attach_deltas(attachment)
    }

    /// Piece 9d: forward to the inner model, so the loop's drain of the
    /// retried attempts reaches a live model (a scripted model keeps the
    /// default, which drains nothing).
    fn take_retries(&mut self) -> Vec<RetryRecord> {
        self.0.take_retries()
    }
}

/// The 2026-12-26 task: the model-phase wrapper — every model call is a
/// pulse phase of its own: the phase enters at the call's start, and the
/// phase clock restarts with it.
struct PulseModel {
    inner: BoxedModel,
    pulse: Arc<Mutex<Pulse>>,
}

impl Model for PulseModel {
    fn turn(&mut self, request: &str) -> Result<dsh_llm::Turn, String> {
        self.pulse
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .enter(PulsePhase::Model);
        self.inner.turn(request)
    }

    /// Forward to the inner model, so serve's attach of the stop state
    /// reaches a live model.
    fn attach_deltas(&mut self, attachment: DeltaAttachment) {
        self.inner.attach_deltas(attachment)
    }

    /// Forward to the inner model, so the loop's drain of the retried
    /// attempts reaches a live model.
    fn take_retries(&mut self) -> Vec<RetryRecord> {
        self.inner.take_retries()
    }
}

/// The 2026-12-26 task: the tool-phase wrapper — every tool call is a
/// pulse phase of its own: the phase enters at the call's start, and the
/// detail carries the call's name and its description.
struct PulseTools<T: Tools> {
    inner: TodoTools<T>,
    pulse: Arc<Mutex<Pulse>>,
}

impl<T: Tools> Tools for PulseTools<T> {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        self.call_with_approval_moments(call, &mut |_| {})
    }

    /// Forward to the inner tools, so the approval moments of an escalated
    /// call reach the loop as they happen (this task); the pulse phase still
    /// rides the whole call.
    fn call_with_approval_moments(
        &mut self,
        call: &ToolCall,
        on_moment: &mut dyn FnMut(ApprovalMoment<'_>),
    ) -> ToolOutcome {
        // The detail: the call's name and its description, at most
        // [`PULSE_DETAIL_MAX`] characters. A call without a description
        // carries its name alone.
        let description = call
            .arguments
            .parse::<Value>()
            .ok()
            .and_then(|args| {
                args.get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let detail = if description.is_empty() {
            call.name.clone()
        } else {
            format!("{}: {description}", call.name)
        };
        {
            let mut pulse = self.pulse.lock().unwrap_or_else(|p| p.into_inner());
            pulse.enter(PulsePhase::Tool);
            pulse.detail = truncate_chars(&detail, PULSE_DETAIL_MAX);
        }
        self.inner.call_with_approval_moments(call, on_moment)
    }

    fn drain_job_events(&mut self) -> Vec<(String, Value)> {
        self.inner.drain_job_events()
    }

    fn todo_assistant_message(&mut self) {
        self.inner.todo_assistant_message()
    }

    fn todo_compacted(&mut self) {
        self.inner.todo_compacted()
    }

    fn todo_reminder(&mut self) -> Option<String> {
        self.inner.todo_reminder()
    }
}

/// The 2026-12-26 task: the approval-phase wrapper — the ask puts the
/// session in the approval phase while Juan decides, and the phase before
/// the ask (the tool call that escalated) comes back when it ends.
struct PulseApprover {
    inner: Box<dyn Approver>,
    pulse: Arc<Mutex<Pulse>>,
}

impl Approver for PulseApprover {
    fn ask(&mut self, ask: &EscalationAsk) -> AskOutcome {
        let before = {
            let mut pulse = self.pulse.lock().unwrap_or_else(|p| p.into_inner());
            let before = (
                pulse.phase,
                pulse.phase_started,
                pulse.detail.clone(),
                pulse.last_piece,
            );
            pulse.enter(PulsePhase::Approval);
            before
        };
        let outcome = self.inner.ask(ask);
        {
            let mut pulse = self.pulse.lock().unwrap_or_else(|p| p.into_inner());
            pulse.phase = before.0;
            pulse.phase_started = before.1;
            pulse.detail = before.2;
            pulse.last_piece = before.3;
        }
        outcome
    }
}

/// The 2026-12-26 task: the compaction-phase wrapper — the summary call
/// puts the session in the compaction phase, automatic or on-demand.
struct PulseSummarizer<S: Summarizer> {
    inner: S,
    pulse: Arc<Mutex<Pulse>>,
}

impl<S: Summarizer> Summarizer for PulseSummarizer<S> {
    fn summarize(&mut self, request: &str) -> Result<dsh_llm::Turn, String> {
        self.pulse
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .enter(PulsePhase::Compacting);
        self.inner.summarize(request)
    }
}

/// Piece 10 step 1: the coalescing window. A kind of piece produces at most
/// one `session.delta` per this; a burst is merged into one notification.
const DELTA_COALESCE: Duration = Duration::from_millis(30);

/// Piece: background commands: the idle poll of a session's job registry
/// while a job still runs — dsh's registry pump is 150ms, and the worker
/// matches it so settlements reach the client at dsh's pace.
const IDLE_JOB_POLL: Duration = Duration::from_millis(150);

/// Piece 10 step 1: the live-text channel of one turn. The model feeds it the
/// parser's pieces during a call ([`DeltaChannel::piece`]); it coalesces them
/// into `session.delta` notifications, stamps them with the current step, and
/// keeps the accumulated reasoning and text for the interrupt path.
///
/// With `deltas` off it sends nothing — it only accumulates, so the interrupt
/// path still records the partial state — and the wire carries no
/// `session.delta`, byte-identical to before the piece.
struct DeltaSink {
    out: Arc<OutWriter>,
    session_id: String,
    /// The 2026-12-26 task: the session's pulse. A stream piece ends the
    /// model phase's silence: `quietMs` counts from the last piece.
    pulse: Arc<Mutex<Pulse>>,
    /// Whether `initialize` asked for deltas; off means no notifications.
    enabled: bool,
    /// The step the notifications carry (stamped by `set_step`).
    step: u64,
    /// Buffered pieces waiting to go out, in arrival order.
    pending: Vec<(&'static str, String)>,
    /// The last time anything went out; the coalescing window.
    last_flush: Option<Instant>,
    /// The reasoning and text of the current step, in arrival order.
    acc_reasoning: String,
    acc_text: String,
}

impl DeltaSink {
    fn new(out: Arc<OutWriter>, session_id: String, enabled: bool, pulse: Arc<Mutex<Pulse>>) -> Self {
        DeltaSink {
            out,
            session_id,
            pulse,
            enabled,
            step: 0,
            pending: Vec::new(),
            last_flush: None,
            acc_reasoning: String::new(),
            acc_text: String::new(),
        }
    }

    /// Send every pending piece now, one notification per kind, kinds in
    /// first-arrival order and each kind's text concatenated in arrival order.
    fn send_pending(&mut self) {
        self.last_flush = Some(Instant::now());
        if !self.enabled || self.pending.is_empty() {
            self.pending.clear();
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        let mut kinds: Vec<&'static str> = Vec::new();
        let mut buffers: HashMap<&'static str, String> = HashMap::new();
        for (kind, text) in pending {
            if !buffers.contains_key(kind) {
                kinds.push(kind);
            }
            buffers.entry(kind).or_default().push_str(&text);
        }
        for kind in kinds {
            let text = buffers.remove(kind).unwrap_or_default();
            self.out.send(&notification(
                "session.delta",
                json!({
                    "sessionId": self.session_id,
                    "step": self.step,
                    "kind": kind,
                    "text": text,
                }),
            ));
        }
    }
}

impl DeltaChannel for DeltaSink {
    fn piece(&mut self, kind: &'static str, text: &str) {
        // The 2026-12-26 task: a stream piece ends the model phase's
        // silence — `quietMs` counts from the last piece.
        self.pulse
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .last_piece = Some(Instant::now());
        // Accumulate for the interrupt path, whether or not deltas go out.
        match kind {
            "reasoning" => self.acc_reasoning.push_str(text),
            "text" => self.acc_text.push_str(text),
            // A tool name and the tool-args pieces ride deltas but are not
            // part of the accumulation.
            _ => {}
        }
        if !self.enabled {
            return;
        }
        self.pending.push((kind, text.to_string()));
        // Coalesce: let the buffer go out when the window has passed (or on
        // the first piece), so a burst is one notification, not one per piece.
        let due = match self.last_flush {
            Some(last) => last.elapsed() >= DELTA_COALESCE,
            None => true,
        };
        if due {
            self.send_pending();
        }
    }

    fn set_step(&mut self, step: u64) {
        self.step = step;
        // The interrupt path reports the current step only.
        self.acc_reasoning.clear();
        self.acc_text.clear();
    }

    fn flush(&mut self) {
        self.send_pending();
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.acc_reasoning.clear();
        self.acc_text.clear();
        if self.enabled {
            self.out.send(&notification(
                "session.delta",
                json!({
                    "sessionId": self.session_id,
                    "step": self.step,
                    "kind": "reset",
                }),
            ));
        }
    }

    fn accumulated(&self) -> (String, String) {
        (self.acc_reasoning.clone(), self.acc_text.clone())
    }
}

/// Piece 8c — one session's worker. The dispatcher gave this queue to a
/// single session: every item is the session's, claimed in arrival order.
/// The worker owns the session's runtime map — which then holds at most one
/// session — builds the model per prompt inside the worker, and runs one
/// turn at a time for its session; different sessions' workers run at the
/// same time. It never shuts the state down: the dispatcher does that once,
/// after joining every worker.
fn worker_loop(
    prompt_rx: Receiver<WorkItem>,
    shared: Arc<Shared>,
    output: Arc<OutWriter>,
    pending_calls: Arc<PendingCalls>,
    config: Arc<ServeConfig>,
    refresher: Option<Arc<LibraryRefresher>>,
    snapshots: Option<Arc<Snapshotter>>,
) {
    // One session per worker: the map holds at most one runtime.
    let mut sessions: HashMap<String, SessionRuntime> = HashMap::new();
    let interrupted = Arc::clone(&config.interrupted);

    // The first prompt blocks; later ones are claimed one at a time.
    let mut next = match prompt_rx.recv() {
        Ok(item) => item,
        // The dispatcher dropped this queue: stdin closed, every worker is
        // about to be joined, and the dispatcher shuts the state down once.
        Err(_) => return,
    };

    loop {
        // stdin closed: drop the queued prompts and exit; the running turn
        // already stopped at its next boundary.
        if interrupted.load(Ordering::SeqCst) {
            break;
        }
        let session_id = next.session_id().to_string();
        // Piece: background commands: the runtime the prompt's turn used, so
        // the `follow_up` after the match can poll the session's job registry
        // while the session idles. `None` for a resume and a skipped turn.
        let mut runtime_ref: Option<&mut SessionRuntime> = None;

        match next {
            // Piece 10 step 4a: the worker half of `session/resume`. The
            // resume answers its own request (`{}` or an error frame); no
            // turn runs, so the queue decides what happens next right after.
            WorkItem::Resume {
                session_id,
                request_id,
            } => {
                resume_session(
                    &session_id,
                    &request_id,
                    &mut sessions,
                    &shared,
                    &output,
                    &config,
                );
            }
            // `session/compact`: the worker half. It claims the compact like a
            // prompt — so a compact queued behind a running turn waits for that
            // turn, and prompts queued after it wait for the compact — applies
            // the compaction to the session's conversation, and answers the
            // request once with the outcome. It is not a user turn: the turn
            // number does not advance and nothing joins the conversation or
            // the user ledger.
            WorkItem::Compact {
                session_id,
                request_id,
                instructions,
            } => {
                // The compact left the queue: it is claimed now. A stale
                // interrupt is cleared here, as a turn's start clears it, so an
                // interrupt meant for the turn before does not cancel this one.
                let (session_flag, pulse) = {
                    let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(pending) = state.pending.get_mut(&session_id) {
                        *pending = pending.saturating_sub(1);
                    }
                    let flag = state
                        .interrupts
                        .entry(session_id.clone())
                        .or_default()
                        .clone();
                    flag.store(false, Ordering::SeqCst);
                    // The 2026-12-26 task: the compact's pulse — the summary
                    // call is the compaction phase.
                    let pulse = pulse_for(&mut state, &session_id);
                    (flag, pulse)
                };
                shared.cv.notify_all();
                // A compact needs the session's open runtime. A session the
                // server does not have open answers an error — never
                // "nothing": a "nothing" reply reads as success and hides
                // that the session was never opened (a window that just
                // restarted compacts a reopened session only after its
                // resume; a compact that beats the resume must say so).
                match sessions.get_mut(&session_id) {
                    None => output.send(&error_frame(
                        request_id,
                        INTERNAL_ERROR,
                        "session/compact: the session is not open".to_string(),
                    )),
                    Some(runtime) => {
                        let reply = apply_compact(
                            runtime,
                            session_flag,
                            &config,
                            &shared,
                            instructions,
                            &pulse,
                        );
                        output.send(&response_frame(request_id, reply));
                        // The 2026-12-26 task: the compact's end — the pulse
                        // goes idle; the next prompt's turn opens the model
                        // phase.
                        pulse
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .enter(PulsePhase::Idle);
                        runtime_ref = Some(runtime);
                    }
                }
            }
            WorkItem::Prompt {
                session_id,
                text,
                effort,
                agents,
            } => {
                // The prompt left the queue: it is claimed now.
                {
                    let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(pending) = state.pending.get_mut(&session_id) {
                        *pending = pending.saturating_sub(1);
                    }
                    // Piece 10 step 6: the prompt's effort applies from this
                    // turn on. Each session's worker claims one item at a
                    // time, so a turn already running keeps the effort it was
                    // claimed with; a queued prompt changes the session's
                    // effort only when it is itself claimed. Other sessions'
                    // workers never see this session's effort.
                    if let Some(effort) = &effort {
                        state.efforts.insert(session_id.clone(), effort.clone());
                    }
                }
                // An open runtime follows the effort now: the conversation's
                // tail and the writer's header carry it from this turn on.
                if let (Some(effort), Some(runtime)) =
                    (effort.as_ref(), sessions.get_mut(&session_id))
                {
                    runtime.conversation.set_reasoning_effort(effort);
                    runtime.writer.set_reasoning_effort(effort);
                }
                shared.cv.notify_all();

                // The session's runtime: opened at the first prompt.
                let runtime = match ensure_runtime(
                    &mut sessions,
                    &session_id,
                    &text,
                    &shared,
                    &output,
                    &config,
                ) {
                    Ok(runtime) => runtime,
                    Err(message) => {
                        // Unreachable without a broken fixture or clock; the
                        // turn is skipped and the session goes idle again.
                        eprintln!("dsh-rs serve: {message}");
                        match follow_up(
                            &prompt_rx,
                            &session_id,
                            &shared,
                            &output,
                            &interrupted,
                            None,
                        ) {
                            Some(item) => {
                                next = item;
                                continue;
                            }
                            None => break,
                        }
                    }
                };

                // The turn number: every prompt of a session is one turn,
                // and the session log's seq stays continuous across them.
                runtime.turn += 1;
                let turn = runtime.turn;
                if turn > 1 {
                    // dsh appends the new prompt to the same conversation;
                    // the log keeps appending to the same file.
                    runtime.conversation.push(&Message::User(text.clone()));
                }
                let opening = match turn_opening(runtime, &session_id, turn, &text, &shared) {
                    Ok(opening) => opening,
                    Err(message) => {
                        eprintln!("dsh-rs serve: {message}");
                        match follow_up(
                            &prompt_rx,
                            &session_id,
                            &shared,
                            &output,
                            &interrupted,
                            Some(runtime),
                        ) {
                            Some(item) => {
                                next = item;
                                continue;
                            }
                            None => break,
                        }
                    }
                };

                // Piece 11: the turn's file-change snapshots. The start tree
                // is taken here — before the first model call, so before the
                // first tool runs — and the end tree right after the turn,
                // also when the turn is stopped or fails. A failure of either
                // snapshot is one line on stderr and the turn simply carries
                // no report: a turn never fails for it.
                //
                // The two-agent turn runs no model and no tools here: the
                // pair does the work in its own process, so the turn carries
                // no snapshots either.
                if agents == 2 {
                    run_pair_turn_for_session(
                        runtime,
                        &session_id,
                        turn,
                        &text,
                        &shared,
                        &output,
                        &config,
                        &pending_calls,
                    );
                } else {
                    let turn_folder = session_folder(&shared, &session_id);
                    let start_tree =
                        take_turn_snapshot(snapshots.as_deref(), turn_folder.as_deref(), "start");

                    run_turn(
                        runtime,
                        &session_id,
                        turn,
                        &opening,
                        &shared,
                        &output,
                        &config,
                        &pending_calls,
                        &interrupted,
                    );

                    // Without a start tree there is nothing to diff, and the
                    // start's failure line already told the story: no end
                    // snapshot, no second line.
                    let end_tree = if start_tree.is_some() {
                        take_turn_snapshot(snapshots.as_deref(), turn_folder.as_deref(), "end")
                    } else {
                        None
                    };
                    if let (Some(snapshotter), Some(folder), Some(start), Some(end)) = (
                        snapshots.as_deref(),
                        turn_folder.as_deref(),
                        start_tree.as_deref(),
                        end_tree.as_deref(),
                    ) {
                        report_turn_changes(
                            snapshotter,
                            folder,
                            start,
                            end,
                            &session_id,
                            turn,
                            runtime,
                            &output,
                        );
                    }
                }

                // Piece: background commands: the runtime the turn used, kept
                // so `follow_up` can poll the session's job registry while
                // the session idles.
                runtime_ref = Some(runtime);

                // Piece B3: the turn ended — ask for one background refresh
                // of the library index. It never waits and never touches the
                // session; a failure is one line on stderr. The skipped-turn
                // paths above ran no turn, so they ask for none.
                if let Some(refresher) = &refresher {
                    refresher.request();
                }
            }
        }

        // After the turn: the queue decides what happens next.
        match follow_up(
            &prompt_rx,
            &session_id,
            &shared,
            &output,
            &interrupted,
            runtime_ref,
        ) {
            Some(item) => next = item,
            None => break,
        }
    }

    // Piece: background commands: the worker ends only on stdin close or a
    // dropped queue — dsh disposes the session's owner then: every running
    // job is killed, settled with `owner disposed`, and the settlement is
    // logged before the process goes, so no job outlives the session.
    for runtime in sessions.values_mut() {
        runtime.jobs.borrow_mut().teardown();
        let events = runtime.jobs.borrow_mut().take_events();
        for event in events {
            runtime.writer.job_event(&event.ty, &event.data);
        }
    }

    // The worker ends only on stdin close or a dropped queue: the running
    // turn already stopped at its next boundary. The dispatcher shuts the
    // state down once, after joining every worker.
}

/// Piece 11: the folder a session's tools run in — the cwd its route
/// recorded, or the route's own cwd when the session is not in the state
/// yet (the same lookup [`run_turn`] makes). `None` when neither exists:
/// the turn carries no reports.
fn session_folder(shared: &Arc<Shared>, session_id: &str) -> Option<PathBuf> {
    let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
    match state.sessions.get(session_id) {
        Some(cwd) => Some(cwd.clone()),
        None => state.route.as_ref().map(|route| route.cwd.clone()),
    }
}

/// Piece 11: one snapshot of the session's folder — the turn's `start` or
/// `end` tree. `None` on any failure (timeout, git error, a folder that is
/// `$HOME` or `/`), after one line on stderr: the turn goes on without a
/// report, and never fails for it.
fn take_turn_snapshot(
    snapshotter: Option<&Snapshotter>,
    folder: Option<&Path>,
    which: &str,
) -> Option<String> {
    let (snapshotter, folder) = (snapshotter?, folder?);
    match snapshotter.snapshot(folder) {
        Ok(snapshot) => Some(snapshot.tree),
        Err(e) => {
            eprintln!("dsh-rs serve: {which} snapshot failed: {e}");
            None
        }
    }
}

/// Piece 11: diff the turn's two trees and, when files changed, publish the
/// report: a `session.changes` notification on the wire, and the same
/// payload saved beside the session log (`changes/turn-N.json`, mode 0600)
/// so an old session shows its cards again. Nothing of this reaches the
/// model — the conversation is untouched, and the requests stay byte for
/// byte what they were before the piece.
#[allow(clippy::too_many_arguments)]
fn report_turn_changes(
    snapshotter: &Snapshotter,
    folder: &Path,
    start: &str,
    end: &str,
    session_id: &str,
    turn: u64,
    runtime: &SessionRuntime,
    output: &Arc<OutWriter>,
) {
    let changes = match snapshotter.diff(folder, start, end) {
        Ok(changes) => changes,
        Err(e) => {
            eprintln!("dsh-rs serve: turn change diff failed: {e}");
            return;
        }
    };
    if changes.is_empty() {
        return;
    }
    let mut payload = changes.payload();
    payload["sessionId"] = json!(session_id);
    payload["turn"] = json!(turn);
    // Save beside the session log first: a client that closes before the
    // notification lands still finds the report when it reopens the session.
    if let Some(log) = runtime.writer.path() {
        save_turn_changes(log, turn, &payload);
    }
    output.send(&notification("session.changes", payload));
}

/// Piece 11: the saved report beside the session log: `<session dir>/
/// changes/turn-N.json`, the directory 0700 and the file 0600 like the log
/// itself. A failure is one line on stderr; the notification still goes out.
fn save_turn_changes(log_path: &Path, turn: u64, payload: &Value) {
    let Some(session_dir) = log_path.parent() else {
        return;
    };
    let changes_dir = session_dir.join("changes");
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    builder.mode(0o700);
    if let Err(e) = builder.create(&changes_dir) {
        eprintln!("dsh-rs serve: changes dir failed: {e}");
        return;
    }
    let file = changes_dir.join(format!("turn-{turn}.json"));
    let data = match serde_json::to_vec(payload) {
        Ok(data) => data,
        Err(e) => {
            eprintln!("dsh-rs serve: changes payload failed: {e}");
            return;
        }
    };
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    options.create(true);
    options.truncate(true);
    options.mode(0o600);
    match options.open(&file) {
        Ok(mut file) => {
            if let Err(e) = file.write_all(&data) {
                eprintln!("dsh-rs serve: changes write failed: {e}");
            }
        }
        Err(e) => eprintln!("dsh-rs serve: changes file failed: {e}"),
    }
}

/// What the session's worker does after a turn (or a skipped one): the
/// queue's head when it continues the activity, or `None` when stdin closed
/// and the queue drained.
///
/// An empty queue idles the session and parks on the next prompt: the
/// server lives until stdin closes, so `session/wait` gets its idle and
/// the answer, and a later prompt still starts a new turn of the same
/// session.
///
/// Piece: background commands: when the session's registry still holds a
/// live job, the worker does not park on the next prompt alone: it polls the
/// registry every [`IDLE_JOB_POLL`] so settlements reach the client (dsh's
/// pump), the job list stays current, and the idle answer does not land
/// while a job still runs. A queued prompt ends the polling at once.
fn follow_up(
    prompt_rx: &Receiver<WorkItem>,
    session_id: &str,
    shared: &Arc<Shared>,
    output: &Arc<OutWriter>,
    interrupted: &AtomicBool,
    runtime: Option<&mut SessionRuntime>,
) -> Option<WorkItem> {
    // Piece 8c: the queue carries this worker's session alone — every item
    // is the session's, in arrival order, so the "another session's prompt"
    // branch of the old single worker cannot happen here.
    match prompt_rx.try_recv() {
        Ok(item) => return Some(item),
        Err(mpsc::TryRecvError::Empty) => {}
        Err(mpsc::TryRecvError::Disconnected) => return None,
    }
    // Nothing queued: the session goes quiet (a prompt already counted in
    // `pending` keeps it running — mark_idle checks), then the worker parks
    // on the session's next prompt. A closed channel means the dispatcher
    // dropped the queue: stdin closed and the queue drained.
    mark_idle(session_id, shared, output);
    if interrupted.load(Ordering::SeqCst) {
        return None;
    }
    if let Some(runtime) = runtime {
        let jobs = &runtime.jobs;
        loop {
            if !jobs.borrow().has_active() {
                break;
            }
            if let Ok(item) = prompt_rx.try_recv() {
                return Some(item);
            }
            if interrupted.load(Ordering::SeqCst) {
                return None;
            }
            jobs.borrow_mut().sweep();
            let events = jobs.borrow_mut().take_events();
            for event in events {
                runtime.writer.job_event(&event.ty, &event.data);
            }
            thread::sleep(IDLE_JOB_POLL);
        }
    }
    prompt_rx.recv().ok()
}

/// Opens (once) and returns the session's runtime.
fn ensure_runtime<'a>(
    sessions: &'a mut HashMap<String, SessionRuntime>,
    session_id: &str,
    first_text: &str,
    shared: &Arc<Shared>,
    output: &Arc<OutWriter>,
    config: &ServeConfig,
) -> Result<&'a mut SessionRuntime, String> {
    if !sessions.contains_key(session_id) {
        let (route, session_cwd, effort) = {
            let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            let route = state
                .route
                .clone()
                .ok_or("the server lost its route".to_string())?;
            // Piece 10 step 6: the session's folder and effort — the first
            // prompt's folder (recorded by `session/prompt`), else the
            // route's; the session's effort (a resume seeds it from the
            // log), else the route's.
            let cwd = state
                .sessions
                .get(session_id)
                .cloned()
                .unwrap_or_else(|| route.cwd.clone());
            let effort = state
                .efforts
                .get(session_id)
                .cloned()
                .unwrap_or_else(|| route.effort.clone());
            (route, cwd, effort)
        };
        let head = RequestHead {
            model: route.model.clone(),
            max_completion_tokens: route.max_tokens,
            reasoning_effort: effort.clone(),
        };
        // Piece B3: the library the binary resolved reaches the developer
        // message of every new session's conversation. The task list flag
        // and the background commands flag reach the tools array the same
        // way.
        let (conversation, opening) = live::opening_conversation(
            &head,
            &session_cwd,
            first_text,
            config.library.as_deref(),
            config.todo,
            config.background_jobs,
        )?;
        // The session writer streams every event to the client: the line it
        // builds once is written to the log and sent as the session.event
        // notification, the same bytes both places. Piece 10 step 4b: when
        // the client's sessionId has the `session-<uuid v4>` form, the log
        // takes that id, so the listing shows the id the client sent.
        let mut writer = SessionWriter::open(WriterOptions {
            sessions_root: config.sessions_root.as_deref(),
            cwd: &session_cwd,
            model: &route.model,
            reasoning_effort: &effort,
            max_completion_tokens: route.max_tokens,
            session_id: Some(session_id),
        });
        if let Some(path) = writer.path() {
            eprintln!("dsh-rs serve: session {session_id} log: {}", path.display());
        }
        let event_output = Arc::clone(output);
        let event_session = session_id.to_string();
        writer.set_listener(Box::new(move |line: &str| {
            // The log line is the event envelope; parse it back so the
            // notification carries exactly what the log recorded.
            let event: Value = match serde_json::from_str(line) {
                Ok(event) => event,
                Err(_) => return,
            };
            event_output.send(&notification(
                "session.event",
                json!({"sessionId": event_session, "event": event}),
            ));
        }));
        let notebook = config
            .notebook
            .then(|| Rc::new(RefCell::new(Notebook::new(&session_cwd))));
        writer.set_notebook(notebook.clone());
        sessions.insert(
            session_id.to_string(),
            SessionRuntime {
                conversation,
                writer,
                turn: 0,
                opening_count: opening.len(),
                opening,
                user_ledger: UserLedger::new(),
                notebook,
                // The session's task list: empty until the first `todo_write`.
                todo: Rc::new(RefCell::new(TodoState::new())),
                // The session's job registry: empty until the first
                // background job. The owner is the session id, the way dsh's
                // registry keys a session's jobs.
                jobs: Rc::new(RefCell::new(JobRegistry::new(session_id.to_string()))),
                // The session's repeat-run counter: a new session starts at
                // zero failed runs of every key.
                repeat_runs: Rc::new(RefCell::new(RepeatRuns::default())),
                // STEP 3: a session starts without a priced basis; its first
                // turn's last priced response fills it in.
                last_basis: None,
            },
        );
    }
    Ok(sessions.get_mut(session_id).expect("just inserted"))
}

/// The step-1 opening messages of a turn: a later prompt's single user
/// message, a new session's three, or — for a resumed log that never opened
/// a turn (killed between the header and the first event) — a fresh opening
/// built now from this prompt. The fresh opening is pushed into the
/// conversation and remembered, exactly as [`ensure_runtime`] does for a new
/// session, so the step logs it and the next turn builds on it.
fn turn_opening(
    runtime: &mut SessionRuntime,
    session_id: &str,
    turn: u64,
    text: &str,
    shared: &Arc<Shared>,
) -> Result<Vec<live::OpeningMessage>, String> {
    if turn > 1 {
        return Ok(vec![live::OpeningMessage {
            text: text.to_string(),
            kind: "user",
        }]);
    }
    if !runtime.opening.is_empty() {
        return Ok(runtime.opening.clone());
    }
    // The resumed-log edge: the session was resumed from a log that holds
    // no turn, so its first prompt opens it fresh.
    let (route, cwd, effort) = {
        let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        let route = state
            .route
            .clone()
            .ok_or("the server lost its route".to_string())?;
        let cwd = state
            .sessions
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| route.cwd.clone());
        // Piece 10 step 6: the session's effort, else the route's.
        let effort = state
            .efforts
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| route.effort.clone());
        (route, cwd, effort)
    };
    let head = RequestHead {
        model: route.model.clone(),
        max_completion_tokens: route.max_tokens,
        reasoning_effort: effort,
    };
    // `None` for the library (piece B3): only the opening messages are used
    // here — the returned conversation is dropped — and the runtime's
    // conversation already carries the library from `ensure_runtime` or
    // `resume_session`. The task list flag and the background commands flag
    // are dropped with the conversation.
    let (_, opening) = live::opening_conversation(&head, &cwd, text, None, false, false)?;
    for message in &opening {
        runtime
            .conversation
            .push(&Message::User(message.text.clone()));
    }
    runtime.opening = opening.clone();
    // A log that never opened a turn takes its fresh opening now: the
    // opening count follows it, like a new session's.
    runtime.opening_count = opening.len();
    Ok(opening)
}

/// Piece 10 step 4a: the worker half of `session/resume`. Rebuilds one
/// killed session and answers its request: `{}` when the session is open
/// again, an error frame naming what is missing when it is not. Every
/// failure path creates nothing.
fn resume_session(
    session_id: &str,
    request_id: &Value,
    sessions: &mut HashMap<String, SessionRuntime>,
    shared: &Arc<Shared>,
    output: &Arc<OutWriter>,
    config: &ServeConfig,
) {
    let fail = |message: String| {
        output.send(&error_frame(request_id.clone(), INTERNAL_ERROR, message));
    };
    // The route: the reader checked initialization; the resumed conversation
    // runs on the current head (the writer records the model of every
    // `request/header`, so the head is the client's current one).
    let route = {
        let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        match state.route.clone() {
            Some(route) => route,
            None => {
                fail("SDK server is not initialized".to_string());
                return;
            }
        }
    };
    // The reader refused a session this server has open; the worker's map is
    // authoritative (a resume queued behind a prompt of the same session
    // lands here).
    if sessions.contains_key(session_id) {
        fail(format!("SDK session is already open or opening: {session_id}"));
        return;
    }
    // The log: found under the session root, by its header id.
    let root = match resolve_root(config.sessions_root.as_deref()) {
        Ok(root) => root,
        Err(e) => {
            fail(format!("session/resume: {e}"));
            return;
        }
    };
    let path = match session_store::find_session_log(&root, session_id) {
        Ok(path) => path,
        Err(e) => {
            fail(format!("session/resume: {e}"));
            return;
        }
    };
    // The session's own directory, from its header: a session runs its tools
    // where it ran them, not wherever this server's route points now. A
    // folder that no longer exists is an error (dsh's rule).
    let Some((_, _, cwd_text)) = session_store::read_header(&path) else {
        fail(format!(
            "session/resume: {} has no readable session header",
            path.display()
        ));
        return;
    };
    let cwd = PathBuf::from(&cwd_text);
    if !cwd.is_dir() {
        fail(format!(
            "session/resume: the session folder {cwd_text} no longer exists"
        ));
        return;
    }
    // Piece 10 step 6: the effort the log last recorded. A resumed session
    // continues with it, not with the route's current default: the log is
    // the session's memory of how it ran.
    let effort = last_logged_effort(&path).unwrap_or_else(|| route.effort.clone());
    // The replay: the conversation, the closers of an open tail, the seq and
    // the turn to continue after.
    let replay = match session_store::replay_log(&path) {
        Ok(replay) => replay,
        Err(e) => {
            fail(format!("session/resume: {e}"));
            return;
        }
    };
    // The repeat counter, seeded from the replayed bash calls and results:
    // a compaction or a restart does not put the count back to 0.
    let mut repeat_runs = RepeatRuns::default();
    seed(&mut repeat_runs, &replay.messages);
    let repeat_runs = Rc::new(RefCell::new(repeat_runs));
    // The writer: append mode, the seq continues after the last event, and
    // the log's file lock is taken. A log another process holds open is an
    // error, not a second writer.
    let mut writer = match SessionWriter::attach(AttachOptions {
        path: &path,
        last_seq: replay.last_seq,
        model: &route.model,
        reasoning_effort: &effort,
        max_completion_tokens: route.max_tokens,
    }) {
        Ok(writer) => writer,
        Err(e) => {
            fail(format!("session/resume: {e}"));
            return;
        }
    };
    // The conversation: the developer message, then the replayed messages.
    // Piece B3: the library the binary resolved reaches the developer
    // message here too, so a resumed session gives the same bytes as the
    // session it resumes.
    let head = RequestHead {
        model: route.model.clone(),
        max_completion_tokens: route.max_tokens,
        reasoning_effort: effort.clone(),
    };
    let mut conversation = Conversation::new_with_exe(
        &head,
        std::env::current_exe().ok().as_deref(),
        config.library.as_deref(),
        config.todo,
        config.background_jobs,
    );
    for message in &replay.messages {
        conversation.push(message);
    }
    // The notebook before the closers too: it folds every event of the log.
    let notebook = config
        .notebook
        .then(|| Rc::new(RefCell::new(replay.notebook)));
    writer.set_notebook(notebook.clone());
    // The listener before the closers: the closers are session events like
    // any other and stream to the client.
    let event_output = Arc::clone(output);
    let event_session = session_id.to_string();
    writer.set_listener(Box::new(move |line: &str| {
        // The log line is the event envelope; parse it back so the
        // notification carries exactly what the log recorded.
        let event: Value = match serde_json::from_str(line) {
            Ok(event) => event,
            Err(_) => return,
        };
        event_output.send(&notification(
            "session.event",
            json!({"sessionId": event_session, "event": event}),
        ));
    }));
    // The open tail's closers (dsh's repair contract): every dangling call
    // gets dsh's interrupted text — in the conversation and the log — then
    // the open step and turn close.
    for closer in &replay.closers {
        let text = session_store::closer_text(closer.started);
        writer.tool_result(closer.turn, closer.step, &closer.call_id, text, true);
        conversation.push(&Message::ToolResult {
            content: text.to_string(),
            tool_call_id: closer.call_id.clone(),
        });
    }
    if let (Some(open_turn), Some(open_step)) = (replay.open_turn, replay.open_step) {
        writer.step_end(open_turn, open_step);
    }
    if let Some(open_turn) = replay.open_turn {
        writer.turn_end(open_turn, TurnEnd::Aborted);
    }
    // Register: the worker's runtime — the next prompt is the turn after the
    // last logged one, and a log that never opened a turn takes its fresh
    // opening at the first prompt — the session directory for the tools, and
    // the server's session map.
    sessions.insert(
        session_id.to_string(),
        SessionRuntime {
            conversation,
            writer,
            turn: replay.last_turn,
            opening: Vec::new(),
            // The opening count comes from the log's source kinds: the
            // leading run of opening kinds on the rebuilt conversation. A
            // log that already lost its opening counts what is really there.
            opening_count: session_store::opening_count(&replay.kinds),
            user_ledger: replay.user_ledger,
            notebook,
            // The task list, rebuilt from the replayed log the way dsh's
            // restore folds the last successful `todo/write`: the last valid
            // `todo_write` call in the log wins. The reminder's counter is
            // rebuilt from the same messages, so a resumed session fires the
            // advisory reminder like dsh folds its events (2026-12-21 task).
            todo: Rc::new(RefCell::new(TodoState::restored(&replay.messages))),
            // The job registry: a resumed session starts with an empty list —
            // dsh's jobs never survive a restart, so nothing replays here.
            jobs: Rc::new(RefCell::new(JobRegistry::new(session_id.to_string()))),
            // The repeat-run counter: seeded from the log's bash calls and
            // results, so the counts continue across the resume.
            repeat_runs,
            // STEP 3: a session starts without a priced basis; its first
            // turn's last priced response fills it in.
            last_basis: None,
        },
    );
    {
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state.sessions.insert(session_id.to_string(), cwd);
        // Piece 10 step 6: the resumed effort seeds the session, so the
        // next prompt's `ensure_runtime`-free turn keeps it too.
        state.efforts.insert(session_id.to_string(), effort);
    }
    shared.cv.notify_all();
    output.send(&response_frame(request_id.clone(), json!({})));
}

/// The worker half of `session/compact`: apply [`Compactor::compact_now`] to
/// the session's conversation and turn the outcome into the reply's value.
///
/// The summary runs on the session's own model and effort — the conversation's
/// head carries them into the summary request, exactly as the automatic
/// summary does — and the session's interrupt flag cuts it, so
/// `session/interrupt` cancels a compact that is already summarizing. The
/// compactor prices the conversation at the fallback ratio when no response
/// has been priced yet, so a session just reopened still compacts.
fn apply_compact(
    runtime: &mut SessionRuntime,
    session_flag: Arc<AtomicBool>,
    config: &ServeConfig,
    shared: &Shared,
    instructions: Option<String>,
    pulse: &Arc<Mutex<Pulse>>,
) -> Value {
    // The opening messages define the tail start: the session's opening
    // count — the length of a new session's turn-1 opening, or the opening
    // the replayed log really carries. A log that already lost its opening
    // counts what is really there; a checkpoint or a later message is never
    // protected, and nothing lost is re-inserted.
    let opening_len = runtime.opening_count;
    let turn = runtime.turn;
    // The window and the trigger (2026-12-29): the last engine answer —
    // a compact is not a turn, so it does not ask — and the trigger from
    // it, unless `--compact-at` was given.
    let window = shared
        .engine_window
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .unwrap_or(CONTEXT_WINDOW);
    let compact_at = effective_compact_at(config.compact_at, config.compact_at_given, Some(window));
    let mut compactor = Compactor::new(opening_len, compact_at)
        .with_window(window)
        .with_notebook(runtime.notebook.clone())
        .with_keep_thinking(config.keep_thinking)
        .with_fold_edits(config.fold_edits)
        .with_cards(config.cards)
        .with_notes(config.notes);
    // STEP 3: the basis the session's last turn left, when it left one —
    // the on-demand figures then follow the last priced response instead of
    // the byte fallback. Only compact_now ever sees it: the automatic
    // trigger prices its own responses and stays as it is.
    if let Some(basis) = runtime.last_basis {
        compactor = compactor.with_basis(basis);
    }
    // The on-demand summarizer: every call watches the session's flag.
    // The 2026-12-26 task: the summary call is the compaction phase of the
    // pulse — the lamp says "Compacting" while it runs.
    let mut summarizer = PulseSummarizer {
        inner: LiveSummarizer::on_demand(config.base_url.clone(), Arc::clone(&session_flag)),
        pulse: Arc::clone(pulse),
    };
    let result = compactor.compact_now(
        &mut runtime.conversation,
        &mut summarizer,
        &mut runtime.writer,
        turn,
        Some(&mut runtime.user_ledger),
        instructions.as_deref(),
    );
    match result {
        CompactNow::Done {
            before,
            after,
            estimated,
        } => {
            let mut reply = json!({
                "outcome": "done",
                "tokensBefore": before.max(0.0).round() as u64,
                "tokensAfter": after.max(0.0).round() as u64,
            });
            if estimated {
                // No valid basis priced the figures (a resumed session, or a
                // compaction the last response never priced): the window
                // renders them as "Compacted: about X → Y tokens".
                reply["estimated"] = json!(true);
            }
            reply
        }
        CompactNow::NothingToCompact => json!({"outcome": "nothing"}),
        CompactNow::Failed(reason) => json!({"outcome": "failed", "reason": reason}),
    }
}

/// Piece 10 step 6: the effort the last `request/header` of a log recorded
/// — the session's memory of how it ran. `None` when the log holds no
/// request header yet (a writer killed between the header and the first
/// step): the caller falls back to the route's effort.
fn last_logged_effort(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut last = None;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let Ok(Record::Event(event)) = parse_line(&line) else {
            continue;
        };
        if event.ty != "request/header" {
            continue;
        }
        let EventData::Unknown(data) = &event.data else {
            continue;
        };
        if let Some(effort) = data
            .get("header")
            .and_then(|header| header.get("config"))
            .and_then(|config| config.get("reasoningEffort"))
            .and_then(Value::as_str)
        {
            last = Some(effort.to_string());
        }
    }
    last
}

/// The window of one turn (2026-12-29): ask the engine through the
/// binary's lookup at the start of every turn — the 1/2 switch mounts
/// another engine under a live serve — and keep the last answer when the
/// engine does not answer; the default window ([`CONTEXT_WINDOW`]) rules
/// while no engine ever listed one. The lookup's patience is its own: a
/// short timeout, and a turn never fails for it.
fn turn_window(shared: &Shared, config: &ServeConfig) -> u64 {
    if let Some(lookup) = config.engine_lookup.as_ref()
        && let Some(context) = lookup().and_then(|listing| listing.context)
    {
        let mut last = shared.engine_window.lock().unwrap_or_else(|p| p.into_inner());
        *last = Some(context);
        return context;
    }
    shared
        .engine_window
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .unwrap_or(CONTEXT_WINDOW)
}

/// Runs one prompt as one turn of its session.
#[allow(clippy::too_many_arguments)]
fn run_turn(
    runtime: &mut SessionRuntime,
    session_id: &str,
    turn: u64,
    opening: &[live::OpeningMessage],
    shared: &Arc<Shared>,
    output: &Arc<OutWriter>,
    config: &ServeConfig,
    pending_calls: &Arc<PendingCalls>,
    interrupted: &Arc<AtomicBool>,
) {
    let route = {
        let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state.route.clone()
    };
    let Some(route) = route else {
        return;
    };
    let cwd = {
        let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .sessions
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| route.cwd.clone())
    };
    // Piece 10 step 1: the session's interrupt flag. The worker clears it at
    // the start of every turn, so an interrupt that lands while the session
    // waits cannot abort its next prompt. The same flag stops the model call
    // (LiveModel), kills a running tool (LocalTools), and ends the turn at
    // the loop's boundaries (StopState).
    //
    // The turn grant's flag rides the same path: the worker clears it at the
    // start of every turn, so a grant never crosses turns. The reader clears
    // it at once on `approval/revoke`; the approver shares it, so a revoke
    // lands on the next ask.
    let (session_flag, deltas_enabled, grant_flag, steer_inbox, pulse) = {
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        let flag = state
            .interrupts
            .entry(session_id.to_string())
            .or_default()
            .clone();
        flag.store(false, Ordering::SeqCst);
        let grant = state
            .turn_grants
            .entry(session_id.to_string())
            .or_default()
            .clone();
        grant.store(false, Ordering::SeqCst);
        // The 2026-12-26 task: the steer inbox empties when the turn
        // starts, so a text that queued for a turn that never ran is never
        // joined.
        let inbox = state
            .steer_inboxes
            .entry(session_id.to_string())
            .or_default()
            .clone();
        inbox.lock().unwrap_or_else(|p| p.into_inner()).clear();
        // The 2026-12-26 task: the session's pulse — the turn begins in
        // the model phase: it heads for its first model call, and the
        // phase clock starts with the turn.
        let pulse = pulse_for(&mut state, session_id);
        pulse
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .enter(PulsePhase::Model);
        (flag, state.deltas, grant, inbox, pulse)
    };
    // The approver: the client when initialize enabled approval requests,
    // the deny-all approver otherwise (the ask then fails closed, as dsh
    // does without an answerer).
    let approver: Box<dyn Approver> = if route.approval_requests {
        // The 2026-12-26 task: the approval wait is a pulse phase of its
        // own — the lamp says the turn waits for Juan, not for the model.
        Box::new(PulseApprover {
            inner: Box::new(JsonRpcApprover {
                session_id: session_id.to_string(),
                cwd: cwd.to_string_lossy().into_owned(),
                out: Arc::clone(output),
                pending: Arc::clone(pending_calls),
                // The turn grant starts empty every turn: the flag is
                // cleared above, and `approval/revoke` is the only other
                // clearer.
                home: std::env::var("HOME").unwrap_or_default(),
                grant: grant_flag,
            }),
            pulse: Arc::clone(&pulse),
        })
    } else {
        Box::new(DenyAllApprover)
    };
    // The live-text channel of this turn. It is attached even with deltas off
    // (a silent sink), so the interrupt path can still record the partial
    // state; with deltas off it sends no `session.delta` and the wire stays
    // byte-identical to before the piece.
    let channel: Rc<RefCell<dyn DeltaChannel>> = Rc::new(RefCell::new(DeltaSink::new(
        Arc::clone(output),
        session_id.to_string(),
        deltas_enabled,
        Arc::clone(&pulse),
    )));
    // The 2026-12-26 task: the model phase wraps the model call — the
    // pulse enters it at every call, and the stream's pieces end its
    // silence.
    let mut model = PulseModel {
        inner: BoxedModel((config.model_factory)()),
        pulse: Arc::clone(&pulse),
    };
    model.attach_deltas(DeltaAttachment {
        interrupted: Arc::clone(&session_flag),
        channel: Rc::clone(&channel),
        retry_delays: config.retry_delays.clone(),
    });
    // The tools: `todo_write` is owned by the session's task list, which the
    // wrapper shares; every other call goes to the local tools as before.
    // Piece: background commands: with the flag on, the session's job
    // registry rides the tools, so every turn starts, reads, and stops the
    // session's jobs. The advisory reminder deploys with the task-list flag
    // (2026-12-21 task): with it off the wrapper hands the loop no text and
    // every request stays byte-identical.
    let mut local = LocalTools::with_approver(cwd, approver, true)
        .with_interrupt_flag(Arc::clone(&session_flag))
        // The session's repeat counter: one per session, so the count of
        // failed runs of a test key counts across turns.
        .with_repeat_runs(Rc::clone(&runtime.repeat_runs));
    if config.background_jobs {
        local = local.with_jobs(Rc::clone(&runtime.jobs));
    }
    // The protected folder (--protect DIR, the two-agent run): the tools
    // refuse an escalated call that points into it before the judge.
    if let Some(dir) = &config.protect_dir {
        local = local.with_protect_dir(dir.clone());
    }
    // The 2026-12-26 task: the tool phase wraps every tool call — the
    // pulse enters it at the call's start, with the call's name and its
    // description as the detail.
    let mut tools = PulseTools {
        inner: TodoTools::with_reminder(
            TimedTools::new(local, Arc::clone(interrupted)),
            Rc::clone(&runtime.todo),
            deployed_reminder_config(config.todo),
        ),
        pulse: Arc::clone(&pulse),
    };
    // Compaction (piece 9): one compactor per prompt, priced by the
    // conversation's opening messages; the summarizer goes through the same
    // endpoint as the model. The opening count is the session's — the length
    // of its turn-1 opening, or the opening the resumed log carries — not
    // the one message a later turn adds.
    //
    // Piece: the stop cuts the automatic summary too — the summarizer of
    // this turn is the session's: it carries the stdin flag and the session's
    // interrupt flag, and the call goes through `call_live` with the session
    // flag, so `session/interrupt` cuts an automatic summary mid-flight like
    // it cuts the on-demand compact (`apply_compact`, which carries the
    // session flag too).
    //
    // The window and the trigger (2026-12-29): the engine's listing at
    // the start of the turn — the last answer when it does not answer —
    // and the trigger from it, unless `--compact-at` was given.
    let window = turn_window(shared, config);
    let compact_at = effective_compact_at(config.compact_at, config.compact_at_given, Some(window));
    let mut compactor = Compactor::new(runtime.opening_count, compact_at)
        .with_window(window)
        .with_notebook(runtime.notebook.clone())
        .with_keep_thinking(config.keep_thinking)
        .with_fold_edits(config.fold_edits)
        .with_cards(config.cards)
        .with_notes(config.notes);
    // 2026-12-31: the session's last priced basis prices the turn's first
    // check — a session of 220,598 tokens continued on a 131,072-window
    // engine and the fresh compactor had no basis, so the first request of
    // the turn went out uncompacted. A reopened session leaves none: the
    // byte fallback prices that first check (compaction.rs).
    if let Some(basis) = runtime.last_basis {
        compactor = compactor.with_basis(basis);
    }
    // The 2026-12-26 task: the automatic summary is the compaction phase
    // of the pulse, like the on-demand one.
    let mut summarizer = PulseSummarizer {
        inner: LiveSummarizer::automatic(
            config.base_url.clone(),
            Arc::clone(interrupted),
            Arc::clone(&session_flag),
        ),
        pulse: Arc::clone(&pulse),
    };
    let mut stop = StopState {
        interrupted: Arc::clone(&session_flag),
        deltas: Rc::clone(&channel),
        inbox: Arc::clone(&steer_inbox),
    };
    let result = run_logged_interruptible(
        &mut runtime.conversation,
        &mut model,
        &mut tools,
        config.max_steps,
        turn,
        opening,
        &mut runtime.writer,
        if config.keep_user_messages {
            Some(&mut runtime.user_ledger)
        } else {
            None
        },
        &mut compactor,
        &mut summarizer,
        &mut stop,
    );
    if let Err(error) = result {
        // The loop logged the step end and the turn end around it; the
        // stderr line keeps the client's side debuggable.
        eprintln!("dsh-rs serve: turn {turn} of {session_id} ended with an error: {error}");
    }
    // The 2026-12-26 task: the turn's end — the pulse goes idle, whatever
    // the turn ended with.
    pulse
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .enter(PulsePhase::Idle);
    // Piece: background commands: the loop drained the job events at every
    // tool-call boundary; whatever the turn left behind (a settlement that
    // landed between the last call and the turn's end) drains here, before
    // the worker idles or parks on the next prompt.
    for (ty, data) in tools.drain_job_events() {
        runtime.writer.job_event(&ty, &data);
    }
    // STEP 3: the session keeps the turn's last priced basis, so a later
    // /compact figures its reply from the responses that really ran. A turn
    // that priced no response leaves the session without one: the on-demand
    // compact then prices by the byte fallback and flags the figures.
    runtime.last_basis = compactor.last_basis();
    // The 2026-12-26 task: the steer inbox empties when the turn ends, so
    // a text that queued for a turn that is over is never joined.
    steer_inbox.lock().unwrap_or_else(|p| p.into_inner()).clear();
}

/// Runs one prompt as a two-agent turn: the turn's log is the ordinary
/// `turn/start` and the user message, then `dsh-pair` plans and runs the
/// goal in the session folder over the wire — its lines ride the log as
/// `pair/` events, its deltas and approval asks go to the client, and the
/// turn ends with the pair's final text as the one assistant message and a
/// `turn/end` of the outcome. The model is never called.
#[allow(clippy::too_many_arguments)]
fn run_pair_turn_for_session(
    runtime: &mut SessionRuntime,
    session_id: &str,
    turn: u64,
    text: &str,
    shared: &Arc<Shared>,
    output: &Arc<OutWriter>,
    _config: &ServeConfig,
    pending_calls: &Arc<PendingCalls>,
) {
    // The pair control of this turn: a fresh stop flag and no group id, so
    // an interrupt that landed while the session waited cannot abort it.
    // The session's interrupt flag clears too, like every turn's start.
    let (stop, approval_enabled, cwd) = {
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        let flag = state
            .interrupts
            .entry(session_id.to_string())
            .or_default()
            .clone();
        flag.store(false, Ordering::SeqCst);
        let control = state
            .pair_controls
            .entry(session_id.to_string())
            .or_insert_with(|| {
                Arc::new(Mutex::new(PairControl {
                    stop: Arc::new(AtomicBool::new(false)),
                    pid: None,
                }))
            })
            .clone();
        let stop = {
            let mut control = control.lock().unwrap_or_else(|p| p.into_inner());
            control.stop.store(false, Ordering::SeqCst);
            control.pid = None;
            Arc::clone(&control.stop)
        };
        let approval_enabled = state
            .route
            .as_ref()
            .map(|route| route.approval_requests)
            .unwrap_or(false);
        let cwd = state
            .sessions
            .get(session_id)
            .cloned()
            .or_else(|| state.route.as_ref().map(|route| route.cwd.clone()))
            .unwrap_or_default();
        (stop, approval_enabled, cwd)
    };

    // The goal: the session's earlier messages, the new message prepended
    // after them, the whole prefix capped keeping the newest.
    let history = pair_history(&mut runtime.conversation, turn);
    let goal = build_pair_goal(&history, text, 8000);

    // The turn opens as every turn does: `turn/start`, then the user
    // message. The pair's work follows, over the wire.
    runtime.writer.turn_start(turn);
    runtime.writer.user_message(turn, text, "user");

    // The pair binary: the pump finds it beside the running program; the
    // run carries the same path.
    let bin = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("dsh-pair")))
        .unwrap_or_else(|| PathBuf::from("dsh-pair"));
    let run = PairRun {
        bin,
        cwd,
        goal,
        stop: Arc::clone(&stop),
    };

    // The wire lines as they come: the plan and the steps ride the log as
    // `pair/plan` and `pair/step` (the listener streams them to the client),
    // an agent's delta goes out as a `session.delta` notification — never
    // logged — and every other frame rides the log as `pair/event`. An
    // approval ask leaves nothing here: [`run_pair_turn`] calls
    // `on_approval` right after the line, and the ask goes to the client
    // there.
    let mut on_line = |line: PairLine| match line {
        PairLine::Plan(plan) => {
            runtime.writer.pair_event("pair/plan", "", None, plan);
        }
        PairLine::Step {
            agent,
            task,
            title,
            step,
            started,
        } => {
            runtime.writer.pair_event(
                "pair/step",
                &agent,
                Some(task),
                json!({"title": title, "step": step, "started": started}),
            );
        }
        PairLine::Frame { agent, task, frame } => {
            match frame.get("method").and_then(Value::as_str) {
                Some("approval/request") => {}
                Some("session.delta") => {
                    let mut params = frame
                        .get("params")
                        .cloned()
                        .filter(|params| params.is_object())
                        .unwrap_or_else(|| json!({}));
                    if let Some(object) = params.as_object_mut() {
                        object.insert("sessionId".to_string(), json!(session_id));
                        object.insert("agent".to_string(), json!(agent));
                        object.insert(
                            "task".to_string(),
                            match task {
                                Some(task) => json!(task),
                                None => Value::Null,
                            },
                        );
                    }
                    output.send(&notification("session.delta", params));
                }
                _ => {
                    runtime.writer.pair_event("pair/event", &agent, task, frame);
                }
            }
        }
        // The final line ends the run; the outcome is logged after it.
        PairLine::Final { .. } => {}
    };

    // The answer of an approval ask: the server's `approval/request` with
    // the inner frame's params and the session id and the agent added,
    // answered through [`PendingCalls`] like [`JsonRpcApprover`]; the answer
    // rides back to the pair as the result value. Without an answerer, or on
    // a rejection (stdin closed, an error frame, an interrupt), the ask
    // fails closed, as dsh does without an answerer.
    let mut on_approval = |frame: &serde_json::Value, agent: &str| -> Option<serde_json::Value> {
        if !approval_enabled {
            return None;
        }
        let id = Value::Number(pending_calls.next_id.fetch_add(1, Ordering::SeqCst).into());
        let (tx, rx) = mpsc::channel();
        pending_calls
            .waiters
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), (session_id.to_string(), tx));
        let mut params = frame
            .get("params")
            .cloned()
            .filter(|params| params.is_object())
            .unwrap_or_else(|| json!({}));
        if let Some(object) = params.as_object_mut() {
            object.insert("sessionId".to_string(), json!(session_id));
            object.insert("agent".to_string(), json!(agent));
        }
        output.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "approval/request",
            "params": params,
        }));
        match rx.recv() {
            Ok(Ok(result)) => Some(result),
            Ok(Err(())) | Err(_) => None,
        }
    };

    let result = run_pair_turn(&run, &mut on_line, &mut on_approval);

    match result {
        Ok(outcome) => {
            // The pair's final text is the turn's one assistant message,
            // whatever the outcome was; the turn/end says how it ended:
            // `completed` when ok, `error` with the reason otherwise,
            // `aborted` when the interrupt stopped it.
            runtime.writer.pair_assistant_message(turn, &outcome.text);
            // The reply also enters the conversation the way a model turn's
            // does (agent_loop pushes the assistant message): the next
            // prompt's goal carries what the pair did. An empty final text
            // stays out, as the model turn's empty reply does.
            if !outcome.text.is_empty() {
                runtime.conversation.push(&Message::Assistant {
                    content: Some(outcome.text.clone()),
                    reasoning_content: String::new(),
                    tool_calls: Vec::new(),
                });
            }
            let end = if outcome.aborted {
                TurnEnd::Aborted
            } else if outcome.ok {
                TurnEnd::Completed
            } else {
                TurnEnd::Error(outcome.text)
            };
            runtime.writer.turn_end(turn, end);
        }
        Err(fault) => {
            eprintln!("dsh-rs serve: pair turn {turn} of {session_id} ended with an error: {fault}");
            runtime.writer.turn_end(turn, TurnEnd::Error(fault));
        }
    }

    // The pair control ends with the turn: its stop flag is cleared and its
    // group id dropped, so the next turn starts fresh.
    {
        let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(control) = state.pair_controls.get(session_id) {
            let mut control = control.lock().unwrap_or_else(|p| p.into_inner());
            control.stop.store(false, Ordering::SeqCst);
            control.pid = None;
        }
    }
}

/// The session's earlier messages for a pair goal, in order: the user
/// message texts and the assistant text blocks of `conversation`. The new
/// message of the turn is excluded: at the first turn it is the task inside
/// the opening, so nothing is earlier; at a later turn it is the last
/// message of the conversation.
fn pair_history(conversation: &mut Conversation, turn: u64) -> Vec<(String, String)> {
    let mut history: Vec<(String, String)> = Vec::new();
    if turn == 1 {
        return history;
    }
    let Ok(request) = serde_json::from_str::<Value>(conversation.request()) else {
        return history;
    };
    let Some(messages) = request.get("messages").and_then(Value::as_array) else {
        return history;
    };
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or_default();
        let Some(content) = message.get("content").and_then(Value::as_str) else {
            continue;
        };
        match role {
            "user" => history.push(("user".to_string(), content.to_string())),
            "assistant" => history.push(("assistant".to_string(), content.to_string())),
            _ => {}
        }
    }
    // The new message is the last user entry: the turn pushed it last.
    if history.last().is_some_and(|(role, _)| role == "user") {
        history.pop();
    }
    history
}

/// Builds the goal sent to `dsh-pair`: the session's earlier messages —
/// the user texts and the assistant texts of `history`, in order —
/// prepended before the new message `text`, one line each with the role
/// first, the whole prefix capped at `max_chars` characters keeping the
/// newest.
pub fn build_pair_goal(history: &[(String, String)], text: &str, max_chars: usize) -> String {
    let lines: Vec<String> = history
        .iter()
        .map(|(role, item)| format!("{role}: {item}"))
        .collect();
    // The newest entries first, while the prefix fits the cap.
    let mut prefix = String::new();
    let mut used = 0usize;
    for line in lines.iter().rev() {
        let extra = line.chars().count() + usize::from(!prefix.is_empty());
        if used + extra > max_chars {
            break;
        }
        prefix = if prefix.is_empty() {
            line.clone()
        } else {
            format!("{line}\n{prefix}")
        };
        used += extra;
    }
    if prefix.is_empty() {
        text.to_string()
    } else {
        format!("{prefix}\n{text}")
    }
}

/// The session's turn ended: idle when nothing is queued for it. A session
/// with a queued prompt stays running — the worker claims it next, with no
/// idle in between (dsh's inbox rule).
fn mark_idle(session_id: &str, shared: &Arc<Shared>, output: &Arc<OutWriter>) {
    let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
    let queued = state.pending.get(session_id).copied().unwrap_or(0);
    if queued == 0 {
        state.running.remove(session_id);
        // Under the lock, so the wire order of statuses is the state order.
        output.send(&notification(
            "session.status",
            json!({"sessionId": session_id, "status": "idle"}),
        ));
    }
    // A `session/wait` sleeps on this condvar until the session is quiet:
    // every state change that can end a wait must notify it.
    shared.cv.notify_all();
}

/// stdin closed: every session goes quiet and every waiter wakes.
fn shutdown_state(shared: &Arc<Shared>) {
    let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
    let session_ids: Vec<String> = state.sessions.keys().cloned().collect();
    for session_id in session_ids {
        state.pending.insert(session_id.clone(), 0);
        state.running.remove(&session_id);
    }
    drop(state);
    shared.cv.notify_all();
}

// ---------------------------------------------------------------------------
// The approval approver: the client answers, or the ask fails closed
// ---------------------------------------------------------------------------

/// The answerer of escalated asks over the wire (piece 8 step 13): an
/// `approval/request` goes to the client, and the answer decides. An error
/// answer, a closed stdin, or any outcome other than `allowed-once` (or an
/// `allowed-turn` the rule may cover) rejects: the ask fails closed, as dsh
/// does without an answerer.
///
/// The turn grant ("Allow for this task"): when the rule
/// ([`crate::approval::may_grant_turn`]) says an ask may be covered, the
/// request carries `canGrantTurn: true` and the client may answer
/// `allowed-turn`. The grant is a shared per-session flag — the worker clears
/// it at the start of every turn and the reader clears it on
/// `approval/revoke` — so it is dropped when the turn ends, is stopped or
/// fails, is revoked at once, and never reaches another session or another
/// turn. While it is active, a covered ask ends in [`AskOutcome::Covered`]
/// without a wire request; the loop still logs the asked/decided pair with
/// decidedBy `turn-grant`.
struct JsonRpcApprover {
    session_id: String,
    /// The session folder, shown on the client's approval card.
    cwd: String,
    out: Arc<OutWriter>,
    pending: Arc<PendingCalls>,
    /// $HOME, which the turn-grant scan judges paths against — the same
    /// source [`crate::local_tools::LocalTools`] uses for the judge.
    home: String,
    /// The session's turn grant, once the user answered `allowed-turn` to an
    /// ask the rule may cover. Shared with the reader thread so
    /// `approval/revoke` can drop it while the turn runs. In memory only,
    /// per session, per turn.
    grant: Arc<AtomicBool>,
}

impl Approver for JsonRpcApprover {
    fn ask(&mut self, ask: &EscalationAsk) -> AskOutcome {
        // The turn-grant rule: may this ask be covered by a grant? The scan
        // reads the whole raw command text (heredoc bodies included), so a
        // dangerous command behind an "unparseable" or "target-unknown" defer
        // is never coverable.
        let command = ask
            .arguments
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let can_grant = crate::approval::may_grant_turn(
            ask.tool_name,
            ask.mode,
            ask.rule,
            command,
            &self.home,
        );
        // A covered call runs without asking: the active grant answers it
        // here, and the loop logs the asked/decided pair (decidedBy
        // `turn-grant`) around it.
        if self.grant.load(Ordering::SeqCst) && can_grant {
            return AskOutcome::Covered;
        }
        let id = Value::Number(
            self.pending
                .next_id
                .fetch_add(1, Ordering::SeqCst)
                .into(),
        );
        let (tx, rx) = mpsc::channel();
        self.pending
            .waiters
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), (self.session_id.clone(), tx));
        // dsh's ask shape: session, tool, the exact call, the audit reason.
        let reason = escalation_reason(ask.mode, ask.justification);
        let mut params = json!({
            "sessionId": self.session_id,
            "toolName": ask.tool_name,
            "callId": ask.call_id,
            "reason": reason,
            // The card's fields (piece 10 step 3): the exact target, the
            // requested mode, the model's justification verbatim, the
            // judge rule that deferred, and the session folder.
            "target": ask.target,
            "mode": ask.mode,
            "justification": ask.justification,
            "rule": ask.rule,
            "cwd": self.cwd,
            // The call's arguments (piece 10 step 3): the client's card
            // shows what will be done from them, never by reading files.
            "arguments": ask.arguments,
            // The turn grant (piece: allow for this task): true only
            // when the rule says this ask may be covered by a grant the
            // user makes now. An `allowed-turn` answer to a false card is
            // rejected, as dsh treats every unknown outcome.
            "canGrantTurn": can_grant,
        });
        // The red warning of the whole plan: a bash command that changes
        // the NVIDIA driver or the kernel carries `SystemChange::warning`
        // in params; without a change the field stays out of the message.
        if ask.tool_name == "bash"
            && let Some(change) = system_change(command)
        {
            params["warning"] = json!(change.warning());
        }
        self.out.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "approval/request",
            "params": params,
        }));
        match rx.recv() {
            // The reader rejects (Err) when stdin closed or the answer was
            // an error frame; either way the ask fails closed.
            Ok(Ok(result)) => match result.get("outcome").and_then(Value::as_str) {
                Some("allowed-once") => AskOutcome::Allowed,
                // `allowed-turn`: this call allowed and the turn granted —
                // but only when the card said the ask may be covered; an
                // old client never sends it, and a false card treats it as
                // rejected.
                Some("allowed-turn") if can_grant => {
                    self.grant.store(true, Ordering::SeqCst);
                    AskOutcome::AllowedTurn
                }
                _ => AskOutcome::Rejected,
            },
            Ok(Err(())) | Err(_) => AskOutcome::Rejected,
        }
    }
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

fn response_frame(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error_frame(id: Value, code: i64, message: String) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

// ---------------------------------------------------------------------------
// stdin reading
// ---------------------------------------------------------------------------

/// Reads one line at a time from a `Read`: a helper because the reader is
/// a `Box<dyn Read>` (a pipe in production, a duplex stream in tests) and
/// `BufReader` cannot be built over a borrowed `dyn Read` that the loop also
/// needs to drop.
struct LineBuffer<'a> {
    source: &'a mut Box<dyn Read + Send>,
    pending: Vec<u8>,
}

impl<'a> LineBuffer<'a> {
    fn new(source: &'a mut Box<dyn Read + Send>) -> Self {
        LineBuffer {
            source,
            pending: Vec::new(),
        }
    }

    /// Reads into `buf` up to and including the next `\n`; returns false at
    /// EOF. Leftover bytes carry over to the next call.
    fn read_line(&mut self, buf: &mut Vec<u8>) -> Result<bool, std::io::Error> {
        loop {
            if let Some(position) = self.pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=position).collect();
                buf.extend_from_slice(&line);
                return Ok(true);
            }
            let mut chunk = [0u8; 8192];
            match self.source.read(&mut chunk) {
                Ok(0) => {
                    // EOF: hand back whatever is left as one line.
                    if self.pending.is_empty() {
                        return Ok(false);
                    }
                    let line = std::mem::take(&mut self.pending);
                    buf.extend_from_slice(&line);
                    return Ok(true);
                }
                Ok(count) => self.pending.extend_from_slice(&chunk[..count]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Ordering, Shared, WorkerAliveGuard, alive_for};
    use std::thread;

    /// The 2026-12-26 task (repaired): a worker thread that panics must
    /// still leave the session's worker-alive flag false — the clear lives
    /// in the guard's Drop, not in the code after `worker_loop`, which a
    /// panic skips.
    #[test]
    fn a_panicked_worker_thread_leaves_worker_alive_false() {
        let shared = Arc::new(Shared::new(None));
        {
            let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            alive_for(&mut state, "s").store(true, Ordering::SeqCst);
        }
        let handle = thread::spawn({
            let shared = Arc::clone(&shared);
            move || {
                let _guard = WorkerAliveGuard::new(Arc::clone(&shared), "s");
                panic!("the worker loop died");
            }
        });
        // The join swallows the panic: what matters is the flag afterwards.
        let _ = handle.join();
        let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        assert!(!state
            .worker_alive
            .get("s")
            .expect("the flag was created")
            .load(Ordering::SeqCst));
    }
}
