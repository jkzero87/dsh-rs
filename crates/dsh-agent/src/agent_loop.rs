//! The agent loop: ask the model with the conversation's request, split the
//! reply into text, reasoning and tool calls, and either stop or push the
//! assistant message, run the calls and push one tool result per call.
//!
//! The session-log side (piece 8 step 11): [`run_logged`] calls one
//! [`SessionLog`] method per event dsh records while the loop runs, at the
//! same points dsh records it. [`run`] is the same loop with a log that
//! does nothing, so the existing callers and tests are unchanged.
//!
//! Tool calls run one at a time (parallel reads are piece 8b). Known gap:
//! dsh re-serializes tool-call arguments before sending them back
//! (packages/llm/llm-pi-ai/src/stream.ts:318), while this sends the model's
//! text unchanged; both are equal in this recording.

use dsh_llm::{Block, Turn};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::conversation::{Conversation, ContextParts};
use crate::compaction::{self, Compactor, Summarizer, UserLedger};
use crate::live::{OpeningMessage, usage_field};
use crate::notebook::NOTEBOOK_KIND;
use crate::repeat::{FailureRepeater, RepeatGuard};
use crate::{Message, ToolCall};

/// The model side of the loop: one call produces one turn from a request.
pub trait Model {
    fn turn(&mut self, request: &str) -> Result<Turn, String>;

    /// Piece 10 step 1: attach the turn's stop state — the session's
    /// interrupt flag and the live-text channel. A live model checks the
    /// flag between socket reads and feeds the channel from its parser's
    /// delta hook; a model that does not stream keeps the default, which
    /// does nothing, so the scripted models of the tests are unaffected.
    fn attach_deltas(&mut self, _attachment: DeltaAttachment) {}

    /// Piece 9d: the retries the last [`Model::turn`] call made — one
    /// record per failed attempt, in order, including the last attempt's
    /// failure when no retry follows it. The loop drains them after the
    /// call and writes one `llm/retry` event each. The default is empty:
    /// a model that does not retry keeps it.
    fn take_retries(&mut self) -> Vec<RetryRecord> {
        Vec::new()
    }
}

/// Piece 10 step 1: the stop state a model receives through
/// [`Model::attach_deltas`]: the session's interrupt flag and the turn's
/// live-text channel.
pub struct DeltaAttachment {
    /// The session's interrupt flag: a live model checks it between socket
    /// reads and closes the connection when it is set.
    pub interrupted: Arc<AtomicBool>,
    /// The turn's live-text channel: the model feeds the parser's pieces
    /// here during a call.
    pub channel: Rc<RefCell<dyn DeltaChannel>>,
    /// Piece 9d: the retry waits for this turn's model calls. `serve`
    /// carries them from [`ServeConfig`](crate::serve::ServeConfig); a
    /// model without an attachment uses its own default schedule.
    pub retry_delays: Vec<Duration>,
}

/// Piece 9d: one failed model attempt of a retried call. `retry` counts
/// the attempts (1 is the first); `delay_ms` is the wait that followed it,
/// 0 when no attempt follows (the last attempt failed). `failure` is the
/// error text the attempt ended with. The loop records them through
/// [`Model::take_retries`] and writes one `llm/retry` event each; dsh's
/// llm-retry plugin writes the event before the wait, and carries fields
/// (provider, policyKey, retryId, mode) that have no dsh-rs source.
pub struct RetryRecord {
    pub retry: u32,
    pub max_retries: u32,
    pub delay_ms: u64,
    pub failure: String,
}

/// Piece 10 step 1: the live-text channel of one turn. The model feeds the
/// parser's pieces here during a call ([`DeltaChannel::piece`]); the
/// channel coalesces them into `session.delta` notifications (serve's
/// implementation), stamps them with the current step, and keeps the
/// accumulated text for the interrupt path.
pub trait DeltaChannel {
    /// One parsed piece: `"reasoning"`, `"text"`, `"tool"` (a tool
    /// name, once per call when its block opens), or `"tool-args"`
    /// (every non-empty arguments piece, after the name).
    fn piece(&mut self, kind: &'static str, text: &str);
    /// The step the notifications carry from now on. Also clears the
    /// accumulated text: the interrupt path reports the current step only.
    fn set_step(&mut self, step: u64);
    /// Send every pending piece now — before the assistant/message event
    /// and before the interrupt path records the partial state.
    fn flush(&mut self);
    /// Drop the pending pieces and the accumulation and report a `"reset"`
    /// notification, so the window drops the partial text of a retried
    /// model call: the length-rejection retry and the transient-failure
    /// retries of piece 9d.
    fn reset(&mut self);
    /// The reasoning and text accumulated from every piece of the current
    /// step, in arrival order: `(reasoning, text)`.
    fn accumulated(&self) -> (String, String);
}

/// The stop state of one turn (piece 10 step 1), as the loop sees it: the
/// session's interrupt flag and the turn's live-text channel. The loop
/// checks the flag at its boundaries and ends the turn with
/// [`TurnEnd::Aborted`] when it is set. The steer inbox (the 2026-12-26
/// task) rides the same struct: the loop reaches it the way it reaches the
/// interrupt flag.
pub struct StopState {
    /// Set by `session/interrupt` for this session; the worker clears it at
    /// the start of every turn.
    pub interrupted: Arc<AtomicBool>,
    /// The turn's live-text channel.
    pub deltas: Rc<RefCell<dyn DeltaChannel>>,
    /// The session's steer inbox: the texts `session/steer` queued while
    /// the turn runs, in order. The worker clears it at the start of every
    /// turn and at its end; the loop takes all the texts before every
    /// model call and, when a reply without tool calls would end the turn,
    /// at the reply's end.
    pub inbox: Arc<Mutex<Vec<String>>>,
}

/// dsh's interrupted tool-result texts (repair.ts's CLOSER_TEXT): the
/// result of a call that was started but produced no durable result, and
/// of a call that never started. The loop closes interrupted calls with
/// these; the conversation stays valid because every tool call keeps a
/// result.
pub const INTERRUPTED_STARTED: &str = "The tool call was interrupted after it was recorded, but no result was durably recorded. Its outcome is unknown. Decide whether to retry from the tool semantics: retry only if the operation is read-only or idempotent; if it may have side effects, first verify external state or ask the user. Do not retry blindly.";
pub const INTERRUPTED_NOT_STARTED: &str = "The tool call was interrupted before the Harness recorded it as started. Retry it if it is still needed.";

/// The tool side of the loop. A tool failure is text for the model, not a
/// loop error: `call` always returns the text to send back for that call.
///
/// The outcome carries three things (piece 8 step 12): the text, whether the
/// call failed (`is_error`, dsh's `isError` on the tool result message), and
/// the approval audit records the call produced — an escalated call asks the
/// judge and possibly the user before it runs, and every ask is logged.
pub trait Tools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome;

    /// This task: the same call with the escalation approval moments
    /// reported through `on_moment` as they happen — [`ApprovalMoment::Asked`]
    /// when the question is shown to the user, [`ApprovalMoment::Decided`]
    /// when the answer arrives — so the loop logs `approval/asked` and
    /// `approval/decided` at those two moments and the wait for the answer
    /// is measurable in the log. The default runs [`Tools::call`] and
    /// reports every record it returns as one asked/decided pair each, at
    /// the call's end, as before this task.
    fn call_with_approval_moments(
        &mut self,
        call: &ToolCall,
        on_moment: &mut dyn FnMut(ApprovalMoment<'_>),
    ) -> ToolOutcome {
        let outcome = self.call(call);
        for record in &outcome.approvals {
            on_moment(ApprovalMoment::Asked(&ApprovalAskInfo::from_record(record)));
            on_moment(ApprovalMoment::Decided(record));
        }
        outcome
    }

    /// The job lifecycle events the last call queued (piece: background
    /// commands): dsh logs `job/registered` at the start of a job and
    /// `job/settled` at its settlement; an implementation with a job registry
    /// hands them over so the loop can log them between the call and its
    /// result. The default is empty.
    fn drain_job_events(&mut self) -> Vec<(String, Value)> {
        Vec::new()
    }

    /// The fold of one recorded assistant message into the task-list
    /// reminder's counter (the 2026-12-21 task): dsh counts the messages
    /// since the last anchor while a list is unfinished. The default does
    /// nothing, so a session without a task list keeps its requests
    /// byte-identical.
    fn todo_assistant_message(&mut self) {}

    /// The fold of one compaction, mask or summary that rewrote the
    /// conversation: the task-list reminder fires once after it, whatever
    /// the counter. The default does nothing.
    fn todo_compacted(&mut self) {}

    /// The advisory reminder text when one is due (todo on, a list
    /// unfinished, the interval reached or a compaction pending), and the
    /// anchor reset that comes with taking it. The loop pushes it at the
    /// END of the conversation and logs it like dsh logs its `todo-reminder`
    /// message; earlier messages are never rewritten, so the prompt cache
    /// keeps its prefix. The default is no text: with todo off every
    /// request stays byte-identical.
    fn todo_reminder(&mut self) -> Option<String> {
        None
    }
}

/// What one tool call produced.
pub struct ToolOutcome {
    /// The text sent back to the model for this call.
    pub content: String,
    /// True when the call failed (invalid arguments, a refused escalation,
    /// an executor failure); false for every ran call, including non-zero
    /// exits and sandbox denials, whose markers ride the content (dsh's
    /// rule: non-zero exits are reported, not errored).
    pub is_error: bool,
    /// The escalation approval records this call produced, in ask order.
    /// Empty for every call that did not ask for an escalation.
    pub approvals: Vec<ApprovalRecord>,
}

/// Who decided one escalation ask, as recorded on `approval/decided`.
#[derive(Debug)]
pub enum DecidedBy {
    /// The guard judge claimed the ask; the payload is the exact rule string
    /// (`allow.escalation-inside-home`, ...).
    Judge(String),
    /// A user at a terminal answered the approval prompt.
    User,
    /// A turn grant covered the ask ("Allow for this task"): the user's
    /// grant from earlier in the same turn answered it, without asking.
    TurnGrant,
    /// No answerer could ask (no terminal): the ask failed closed.
    NoTerminal,
}

impl DecidedBy {
    /// The `decidedBy` value the session log records.
    pub fn as_str(&self) -> &'static str {
        match self {
            DecidedBy::Judge(_) => "judge",
            DecidedBy::User => "user",
            DecidedBy::TurnGrant => "turn-grant",
            DecidedBy::NoTerminal => "no-terminal",
        }
    }
}

/// How one escalation ask ended. dsh's `EscalationOutcome` minus
/// `cancelled`: dsh-rs has no mid-call abort, so an ask ends granted,
/// rejected by the user, or unavailable (no channel could ask).
pub enum ApprovalOutcome {
    AllowedOnce,
    Rejected,
    Unavailable,
}

impl ApprovalOutcome {
    /// The `outcome` value the session log records (dsh's vocabulary).
    pub fn as_str(&self) -> &'static str {
        match self {
            ApprovalOutcome::AllowedOnce => "allowed-once",
            ApprovalOutcome::Rejected => "rejected",
            ApprovalOutcome::Unavailable => "unavailable",
        }
    }
}

/// One escalation approval: the audit pair the loop logs as `approval/asked`
/// then `approval/decided` around the call it belongs to (piece 8 step 12).
/// The id links the pair; dsh generates it per ask, dsh-rs too.
pub struct ApprovalRecord {
    /// The approval id, a v4 uuid shared by the asked and decided events.
    pub id: String,
    /// The tool name the escalation was asked for.
    pub tool_name: String,
    /// The tool-call id the approval attaches to.
    pub call_id: String,
    /// The audit reason: `escalate sandbox to <mode>: <justification>`.
    pub reason: String,
    /// How the ask ended.
    pub outcome: ApprovalOutcome,
    /// Who decided it.
    pub decided_by: DecidedBy,
}

/// The audit fields of one escalation ask, as they stand when the question
/// is shown to the user (this task): the id, the tool, the call and the
/// reason. `approval/asked` carries them; `approval/decided` completes the
/// pair with the outcome ([`ApprovalRecord`]).
pub struct ApprovalAskInfo {
    /// The approval id, a v4 uuid shared by the asked and decided events.
    pub id: String,
    /// The tool name the escalation was asked for.
    pub tool_name: String,
    /// The tool-call id the approval attaches to.
    pub call_id: String,
    /// The audit reason: `escalate sandbox to <mode>: <justification>`.
    pub reason: String,
}

impl ApprovalAskInfo {
    /// The ask fields of a record that already carries them: the loop's
    /// default reports a record as one asked/decided pair, and a tool's
    /// no-question branches build the pair from the record they have.
    pub fn from_record(record: &ApprovalRecord) -> Self {
        ApprovalAskInfo {
            id: record.id.clone(),
            tool_name: record.tool_name.clone(),
            call_id: record.call_id.clone(),
            reason: record.reason.clone(),
        }
    }
}

/// The two audit moments of one escalation ask, as a tool reports them to
/// the loop while its call runs (this task): [`ApprovalMoment::Asked`] when
/// the question is shown to the user and [`ApprovalMoment::Decided`] when
/// the answer arrives. The loop logs each where it happens, so the wait for
/// the answer is the gap between the two events, and a session that stops
/// while a question is open leaves `approval/asked` with no
/// `approval/decided`.
pub enum ApprovalMoment<'a> {
    /// The question is shown to the user: log `approval/asked`.
    Asked(&'a ApprovalAskInfo),
    /// The answer arrived (or the decision was made without a question):
    /// log `approval/decided`.
    Decided(&'a ApprovalRecord),
}

/// The session-log side of the loop: one method per event dsh records while
/// the loop runs, called at the point dsh records it (agent.ts: turn/start
/// before the step loop, step/start before each model call, the inbox user
/// messages and request/header after the first step starts, assistant/message
/// after each reply, tool/call and tool/result around each call, step/end in
/// the step's finally, turn/end with the reason after the loop).
///
/// The loop never fails on the log: implementations swallow their own
/// failures (the session writer warns once on stderr and goes silent).
pub trait SessionLog {
    fn turn_start(&mut self, turn: u64);
    fn user_message(&mut self, turn: u64, content: &str, kind: &str);
    fn request_header(&mut self);
    fn step_start(&mut self, turn: u64, step: u64);
    fn assistant_message(&mut self, turn: u64, step: u64, reply: &Turn);
    /// The context count (this task): one `context/parts` event per model
    /// reply that entered the conversation — what the request the reply
    /// answered was filled with, in bytes per category ([`ContextParts`]),
    /// and `total` is the reply's real token usage (`inputTokens` +
    /// `cacheReadTokens` + `outputTokens`). `compact_at` is the compactor's
    /// trigger and `window` the context window, and `results` are the
    /// tool results the conversation holds now — each message index and its
    /// bytes ([`crate::conversation::Conversation::result_sizes`]) — for the
    /// event's largest list. The loop calls it only with a compactor and a
    /// reply with usable usage. Default: records nothing.
    // The task (2026-12-24) adds `results` to this method: eight arguments
    // are what the event needs.
    #[allow(clippy::too_many_arguments)]
    fn context_parts(
        &mut self,
        _turn: u64,
        _step: u64,
        _total: u64,
        _compact_at: u64,
        _window: u64,
        _parts: &ContextParts,
        _results: &[(usize, usize)],
    ) {
    }
    fn tool_call(&mut self, turn: u64, step: u64, call: &ToolCall);
    fn tool_result(
        &mut self,
        turn: u64,
        step: u64,
        call_id: &str,
        content: &str,
        is_error: bool,
    );
    /// The escalation approval pair (piece 8 step 12, this task): `asked`
    /// is called at the moment the question is shown to the user and
    /// `decided` at the moment the answer arrives, both between the call's
    /// `tool/call` and `tool/result`; a session that stops while a question
    /// is open leaves `asked` with no `decided`.
    fn approval_asked(&mut self, ask: &ApprovalAskInfo);
    fn approval_decided(&mut self, record: &ApprovalRecord);
    /// The compaction transaction (piece 9): `compaction/start` before the
    /// summarization call, `compaction/summary` with the checkpoint that
    /// landed, and `compaction/end` closing the transaction — at the points
    /// dsh records them (region.ts's transaction). A transaction whose every
    /// summary was rejected closes with [`SessionLog::compaction_end_error`],
    /// dsh's `compaction/end` with an `error`.
    fn compaction_start(&mut self, turn: u64, compaction_id: &str);
    /// Piece 9b: `user_block` is the checkpoint's verbatim user-messages
    /// block (empty when the block is disabled or empty); the writer
    /// records it on the `compaction/summary` event so a resumed session
    /// rebuilds its checkpoints byte-identically.
    #[allow(clippy::too_many_arguments)]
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
    );
    /// The notebook (2026-12-24): the lines of the summary's findings block,
    /// each with the file it names and its hash
    /// ([`crate::notebook::Notebook::findings_record`]). Default: records
    /// nothing.
    fn compaction_findings(&mut self, _compaction_id: &str, _findings: &Value) {}
    fn compaction_end(&mut self, turn: u64, compaction_id: &str);
    fn compaction_end_error(&mut self, turn: u64, compaction_id: &str, error: &str);
    /// Piece 9c: `compaction/prune` for one tool result the pre-call rewrite
    /// changed — `message_index` in the `shadowedRange`/`shadowedSeqs`
    /// (message indices, as `compaction/summary` carries), its estimated
    /// token price, the character budgets the rewritten content keeps, and
    /// the mode: `"trim"` for the prune, `"mask"` for observation masking.
    /// The log keeps the full original tool/result: no replacement event is
    /// written (a documented divergence from dsh, which replaces the event),
    /// so a resumed session rebuilds the rewritten message from the mode and
    /// the budgets.
    fn compaction_prune(
        &mut self,
        message_index: u64,
        shadowed_token_count: u64,
        head_chars: u64,
        tail_chars: u64,
        mode: &str,
    );
    /// Forget by use: a `compaction/prune` that carries its new text, because
    /// no budget rebuilds it. `mode` is `card` (a tool result, with the file
    /// `lines` that stand whole on it), `thinking` (the reasoning of a
    /// reply), or `notes` (an engine message a newer one replaces, the 2026-12-25
    /// audit). Default: records nothing.
    fn compaction_rewrite(
        &mut self,
        _message_index: u64,
        _shadowed_token_count: u64,
        _mode: &str,
        _content: &str,
        _lines: &[(usize, usize)],
    ) {
    }
    /// The fold of applied edits (2026-12-26): a `compaction/prune` that
    /// carries the whole folded range — `first` and `last` in the
    /// `shadowedRange`, and the note's text in `note` — because one user note
    /// replaces the range and no budget rebuilds it. `mode` is `applied`. The
    /// log keeps the full original assistant messages and tool results, so a
    /// resumed session rebuilds the fold from the range and the note. Default:
    /// records nothing.
    fn compaction_fold(&mut self, _first: u64, _last: u64, _shadowed_token_count: u64, _note: &str) {
    }
    /// Forget by use: what one prune batch did, after its events. Default:
    /// records nothing.
    fn compaction_batch(&mut self, _batch: &compaction::Batch) {}
    /// Piece 9d: `llm/retry` for one failed model attempt the live model
    /// retried — `record` carries the attempt number, the wait before the
    /// next attempt (0 when no attempt follows), and the failure text.
    /// The loop drains them after [`Model::turn`] and writes them here,
    /// so the events land before the assistant/message event, and before
    /// the step end and turn end when the last attempt failed.
    fn llm_retry(&mut self, turn: u64, step: u64, record: &RetryRecord);
    fn step_end(&mut self, turn: u64, step: u64);
    fn turn_end(&mut self, turn: u64, end: TurnEnd);
    /// The partial reply of a model call interrupted mid-stream (piece 10
    /// step 1): the text and reasoning the stream produced before the stop,
    /// recorded as dsh's interrupted assistant message (`interrupted:
    /// true`, partial blocks, no tool calls). Called only when at least one
    /// of the two is non-empty. Default: records nothing.
    fn assistant_interrupted(&mut self, _turn: u64, _step: u64, _reasoning: &str, _text: &str) {}
    /// The job lifecycle events (piece: background commands), dsh's
    /// `job/registered` and `job/settled`, logged as session events between
    /// the call and its result. Default: records nothing.
    fn job_event(&mut self, _ty: &str, _data: &Value) {}
}

/// Why a turn ended, as dsh records it on turn/end. dsh's kinds are
/// `completed`, `max-tokens` and `error`; `StepLimit` has no dsh equivalent
/// (dsh turns end on completion, abort, error, token limit or interrupt), so
/// the writer records it as dsh-rs's own kind, `step-limit`.
pub enum TurnEnd {
    Completed,
    MaxTokens,
    StepLimit,
    Error(String),
    /// `session/interrupt` stopped the turn (piece 10 step 1): dsh records
    /// `{ kind: "aborted", reason: { kind: "user" } }`.
    Aborted,
}

/// Why the loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The model answered without tool calls.
    Finished,
    /// The model's reply was cut by the token limit; its tool calls were
    /// not run, because the arguments may be cut.
    TokenLimit,
    /// The loop reached its step limit.
    StepLimit,
    /// `session/interrupt` stopped the turn (piece 10 step 1).
    Interrupted,
}

/// How the loop ended and what the last reply said.
#[derive(Debug)]
pub struct Outcome {
    pub stop: Stop,
    pub steps: u32,
    /// The text of the last reply, empty if it had none.
    pub text: String,
}

/// Runs the loop over one conversation, up to `max_steps` model steps, with
/// no session log.
///
/// Each step asks the model with [`Conversation::request`]; an error from
/// the model ends the loop with that error. Every reply — final or cut —
/// enters the conversation before the turn ends, as dsh appends the
/// assistant/message event before its max-tokens and completed checks
/// (agent.ts). A reply cut by the token limit goes on by itself while fewer
/// than two continues happened in a row in this turn: the cut reply enters
/// the conversation with its text and reasoning only, one user message —
/// logged with kind `auto-continue` — tells the model to take the next
/// action now, and the turn goes on with its next step. The third cut reply
/// in a row stops with [`Stop::TokenLimit`]. dsh's assembler drops the tool
/// calls of a max-tokens-truncated reply (assembler.ts), and so does this
/// loop: a cut reply's tool calls never run. A reply without tool calls
/// stops with [`Stop::Finished`]; otherwise the calls are run in order and
/// one tool result is pushed per call. A reply with neither text nor tool
/// calls is not pushed: dsh's wire skips assistant messages with no content
/// and no tool calls (pi-ai openai-completions.js). After `max_steps` steps:
/// [`Stop::StepLimit`].
///
/// This is [`run_logged`] with a log that does nothing; see there for what
/// the loop records and when.
pub fn run(
    conversation: &mut Conversation,
    model: &mut impl Model,
    tools: &mut impl Tools,
    max_steps: u32,
) -> Result<Outcome, String> {
    run_logged(conversation, model, tools, max_steps, &[], &mut SilentLog)
}

/// The loop with a session log: same steps and same outcome as [`run`], and
/// at the points dsh records them (agent.ts) the [`SessionLog`] methods are
/// called. The run is one turn (turn 1).
///
/// `opening_user_messages` are the conversation's opening user messages:
/// dsh claims its inbox at the first step and records each message there, so
/// they are logged after the first `step/start` and before `request/header`.
///
/// The log never changes the outcome: a model error ends the loop with the
/// error after `step/end` and a `turn/end` whose reason carries it (dsh's
/// step loop closes the step in its finally, then the turn ends with the
/// error). A reply cut by the token limit goes on by itself while fewer
/// than two continues happened in a row in this turn — each continue is one
/// `user/message` logged with kind `auto-continue` after the step's
/// `step/end` — and ends the turn with `max-tokens` after `step/end` on the
/// third; a finished reply with `completed`; the step limit with
/// `step-limit`.
pub fn run_logged(
    conversation: &mut Conversation,
    model: &mut impl Model,
    tools: &mut impl Tools,
    max_steps: u32,
    opening_user_messages: &[OpeningMessage],
    log: &mut impl SessionLog,
) -> Result<Outcome, String> {
    // dsh-rs exec runs one turn per process, as dsh's exec entry does; the
    // serve entry runs one turn per prompt with a continuing turn number.
    run_logged_from(
        conversation,
        model,
        tools,
        max_steps,
        1,
        opening_user_messages,
        log,
    )
}

/// Like [`run_logged`], but the turn number starts at `start_turn` instead
/// of 1: `serve` runs one turn per prompt of a session, and the session
/// log's seq and the turn numbers stay continuous across them.
pub fn run_logged_from(
    conversation: &mut Conversation,
    model: &mut impl Model,
    tools: &mut impl Tools,
    max_steps: u32,
    start_turn: u64,
    opening_user_messages: &[OpeningMessage],
    log: &mut impl SessionLog,
) -> Result<Outcome, String> {
    run_logged_inner(
        conversation,
        model,
        tools,
        max_steps,
        start_turn,
        opening_user_messages,
        log,
        None,
        None,
        None,
    )
}

/// The loop with compaction (piece 9): same steps and same outcome as
/// [`run_logged_from`], plus a [`Compactor`] checked before every model call
/// and a server length-rejection path that compacts once and retries once.
///
/// The compactor prices the conversation's opening message count (the
/// messages dsh protects from compaction); it is the caller's job to pass
/// the same count it used to build the conversation. Without a compactor
/// the loop behaves exactly as before: the requests are byte-identical and
/// no compaction event is logged.
///
/// `user_ledger` is the session's ledger of user-typed messages
/// (piece 9b): `Some` to record the opening user messages of the turn and
/// write each checkpoint's verbatim user-messages block, `None`
/// (`--no-keep-user-messages`) to leave checkpoints as the summary alone.
#[allow(clippy::too_many_arguments)]
pub fn run_logged_compacting(
    conversation: &mut Conversation,
    model: &mut impl Model,
    tools: &mut impl Tools,
    max_steps: u32,
    start_turn: u64,
    opening_user_messages: &[OpeningMessage],
    log: &mut impl SessionLog,
    user_ledger: Option<&mut UserLedger>,
    compactor: &mut Compactor,
    summarizer: &mut impl Summarizer,
) -> Result<Outcome, String> {
    run_logged_inner(
        conversation,
        model,
        tools,
        max_steps,
        start_turn,
        opening_user_messages,
        log,
        user_ledger,
        Some((compactor, summarizer as &mut dyn Summarizer)),
        None,
    )
}

/// The loop with compaction and interruption (piece 10 step 1): same steps
/// and same outcome as [`run_logged_compacting`], plus the stop state — the
/// session's interrupt flag and the turn's live-text channel. The loop
/// checks the flag at its boundaries and ends the turn with
/// [`TurnEnd::Aborted`] and [`Stop::Interrupted`]:
///
/// The steer inbox (the 2026-12-26 task) rides the same stop state: every
/// text it holds enters at the END of the conversation before every model
/// call, and a reply without tool calls that would end the turn goes on
/// with its next step while the inbox is not empty.
/// * a stop before the model call ends the turn without one;
/// * a stop during a failed call records the partial text and reasoning the
///   stream produced as an interrupted assistant message, when there are
///   any;
/// * a stop as a call completes records the completed reply and closes its
///   tool calls with interrupted results without running them;
/// * a stop inside the tool loop closes the started call with its outcome
///   and every remaining call with [`INTERRUPTED_NOT_STARTED`].
///
/// The delta channel is stamped with the step at its start, flushed before
/// every assistant/message, reset before a length-rejection retry, and
/// flushed again before the partial state is recorded.
#[allow(clippy::too_many_arguments)]
pub fn run_logged_interruptible(
    conversation: &mut Conversation,
    model: &mut impl Model,
    tools: &mut impl Tools,
    max_steps: u32,
    start_turn: u64,
    opening_user_messages: &[OpeningMessage],
    log: &mut impl SessionLog,
    user_ledger: Option<&mut UserLedger>,
    compactor: &mut Compactor,
    summarizer: &mut impl Summarizer,
    stop: &mut StopState,
) -> Result<Outcome, String> {
    run_logged_inner(
        conversation,
        model,
        tools,
        max_steps,
        start_turn,
        opening_user_messages,
        log,
        user_ledger,
        Some((compactor, summarizer as &mut dyn Summarizer)),
        Some(stop),
    )
}

/// The limit of automatic continues per turn: while fewer than two replies
/// cut by the token limit happened in a row in this turn, the turn goes on
/// by itself once more; the third cut reply in a row ends the turn as
/// today, with the token limit.
const AUTO_CONTINUE_MAX: u32 = 2;

/// One automatic continue: the user message added after a reply cut by the
/// token limit. The cut reply may carry no text past its step, and the
/// next step would start from nothing, so the message tells the model to
/// take the next action now, in a small step. When the cut reply had no
/// text but had reasoning, the tail of that reasoning follows — its last
/// 1500 characters, cut at a character boundary — so the work up to the
/// cut is not lost.
fn auto_continue_notice(text: &str, reasoning: &str) -> String {
    let mut notice = String::from(
        "Your last reply was cut by the token limit and nothing after it ran. \
Do not plan again: take the next action now, in a small step.",
    );
    if text.is_empty() && !reasoning.is_empty() {
        const NOTES_MAX_CHARS: usize = 1500;
        let tail: String = {
            let chars: Vec<char> = reasoning.chars().collect();
            if chars.len() > NOTES_MAX_CHARS {
                chars[chars.len() - NOTES_MAX_CHARS..].iter().collect()
            } else {
                reasoning.to_string()
            }
        };
        notice.push_str("\n\nThe end of your notes was:\n");
        notice.push_str(&tail);
    }
    notice
}

/// The advisory reminder at the END of the conversation (the 2026-12-21
/// task): when the session's task list asks for one — todo on, a list
/// unfinished, the interval reached or a compaction, mask or summary that
/// rewrote the conversation since the last anchor — its text enters as one
/// more user message appended at the end, and is logged like dsh logs its
/// `todo-reminder` message. Earlier messages are never rewritten, so the
/// prompt cache keeps its prefix. The loop calls it before every model
/// call, the main one and the length-rejection retry alike — the one shared
/// place of the entry points; with todo off the tools hand no text back and
/// every request stays byte-identical. `newest` (the 2026-12-31 incident)
/// carries the user's newest message while the model has not answered it:
/// when the reminder is the last thing the position pushes, the lines
/// naming it end the reminder, so the model answers the newest message
/// and not an older one. The loop decides whether `newest` is Some once
/// for the position, and the notebook takes the same lines only when the
/// reminder does not fire, so the lines enter exactly once.
fn inject_todo_reminder(
    conversation: &mut Conversation,
    text: Option<String>,
    turn: u64,
    log: &mut impl SessionLog,
    newest: Option<&str>,
) {
    if let Some(text) = text {
        let text = match newest {
            Some(newest) => format!("{text}\n\n{}", newest_note_lines(newest)),
            None => text,
        };
        conversation.push(&Message::User(text.clone()));
        log.user_message(turn, &text, "todo-reminder");
    }
}

/// The notebook at the END of the conversation (2026-12-24): after a
/// compaction rewrote the conversation, the session's own map and findings
/// enter as one more user message, logged with kind [`NOTEBOOK_KIND`]. It
/// goes before the task-list reminder, in the same two places. Without a
/// notebook, or without a compaction, nothing is pushed. `newest` (the
/// 2026-12-31 incident) carries the user's newest message while the model
/// has not answered it: the lines naming it end the notes, so the model
/// answers the newest message and not an older one.
fn inject_notebook(
    conversation: &mut Conversation,
    compactor: &Compactor,
    turn: u64,
    log: &mut impl SessionLog,
    newest: Option<&str>,
) {
    if let Some(text) = compactor.notebook_delivery() {
        let text = match newest {
            Some(newest) => format!("{text}\n\n{}", newest_note_lines(newest)),
            None => text,
        };
        conversation.push(&Message::User(text.clone()));
        log.user_message(turn, &text, NOTEBOOK_KIND);
    }
}

/// Whether a note pushed now names the user's newest message (the
/// 2026-12-31 incident): while the model has not answered the user's
/// message the newest text rides the note; once a reply has entered — a
/// compaction in the middle of a turn — the notes stay byte-identical to
/// before the incident.
fn newest_note(newest: Option<&str>, answered: bool) -> Option<&str> {
    if answered {
        None
    } else {
        newest
    }
}

/// The lines that end a note when the user's newest message has no
/// assistant reply after it yet (the 2026-12-31 incident): a compaction at
/// the start of a turn pushed the harness notes after the user's new
/// message, and the model followed an older unanswered message. The
/// newest text rides the note, cut to its first 400 characters, quoted as
/// it is.
fn newest_note_lines(newest: &str) -> String {
    const NEWEST_MAX_CHARS: usize = 400;
    let cut: String = newest.chars().take(NEWEST_MAX_CHARS).collect();
    format!(
        "The user's newest message came right before these notes. \
Answer that message now; older requests above are not the current one. It says:\n\"{cut}\""
    )
}

/// The steer inbox (the 2026-12-26 task): take every text the session's
/// inbox holds, in order, and push each one as a user message at the END of
/// the conversation. Nothing before it is rewritten, so the prompt cache
/// keeps its prefix. The loop reaches the inbox the way it reaches the
/// interrupt flag — at its boundaries, before every model call — and an
/// interrupt stops the turn whatever the inbox holds; `exec` has no inbox.
/// Each text is logged with kind "user" and joins the user ledger, like the
/// opening user messages of the turn, so a resume rebuilds it. The texts
/// ride back (the 2026-12-31 incident): a text that joined the running turn
/// is the user's newest message too, so the position's notes name it.
fn drain_steering(
    conversation: &mut Conversation,
    turn: u64,
    log: &mut impl SessionLog,
    mut user_ledger: Option<&mut UserLedger>,
    stop: Option<&StopState>,
) -> Vec<String> {
    let Some(stop) = stop else {
        return Vec::new();
    };
    let texts: Vec<String> = {
        let mut inbox = stop.inbox.lock().unwrap_or_else(|p| p.into_inner());
        inbox.drain(..).collect()
    };
    for text in &texts {
        conversation.push(&Message::User(text.clone()));
        log.user_message(turn, text, "user");
        if let Some(ledger) = user_ledger.as_deref_mut() {
            ledger.push(turn, text);
        }
    }
    texts
}

/// Whether the steer inbox still holds texts: a reply without tool calls
/// normally ends the turn, but a text that joined the running task keeps it
/// going — the loop takes the texts at the next step's boundary.
fn steering_pending(stop: Option<&StopState>) -> bool {
    stop.is_some_and(|stop| !stop.inbox.lock().unwrap_or_else(|p| p.into_inner()).is_empty())
}

#[allow(clippy::too_many_arguments)]
fn run_logged_inner(
    conversation: &mut Conversation,
    model: &mut impl Model,
    tools: &mut impl Tools,
    max_steps: u32,
    start_turn: u64,
    opening_user_messages: &[OpeningMessage],
    log: &mut impl SessionLog,
    mut user_ledger: Option<&mut UserLedger>,
    mut compaction: Option<(&mut Compactor, &mut dyn Summarizer)>,
    stop: Option<&mut StopState>,
) -> Result<Outcome, String> {
    // The text of the last reply that carried tool calls, for a StepLimit
    // outcome; a reply that ends the loop returns its text directly.
    let mut last_text = String::new();
    // The automatic continues of this turn: replies cut by the token limit
    // go on by themselves up to two times in a row. A reply that is not cut
    // resets the run, and every turn starts a fresh one.
    let mut continues = 0u32;
    // The repeat-call guard of this turn (the 2026-12-23 task): one chain
    // per turn, started empty; a reminder at a threshold enters after the
    // step's tool results, never between them.
    let mut repeat_guard = RepeatGuard::default();
    // The failure repeater of this turn: one per turn, started empty. A
    // failed bash result whose error line keeps coming back under different
    // commands notes it at count 3 and 6, in the same slot as the repeat
    // reminder — and when both fire in one step, only the note enters.
    let mut failure_repeater = FailureRepeater::default();
    let turn = start_turn;
    // The user's newest typed message of the turn (the 2026-12-31
    // incident): the text of the newest opening of kind "user", replaced
    // by every steer text that joins the turn. `answered` says whether the
    // model has replied since: a compaction after the reply leaves the
    // harness notes byte-identical — the user's message is not the last
    // one then. A harness message (notes, reminders, instructions, time
    // context) is never the newest user message.
    let mut newest_user: Option<String> = None;
    let mut answered = false;
    log.turn_start(turn);
    for step in 1..=max_steps {
        let step = step as u64;
        log.step_start(turn, step);
        if step == 1 {
            // dsh claims the inbox at the first step and records each
            // message as user/message, then the first request's header.
            for message in opening_user_messages {
                log.user_message(turn, &message.text, message.kind);
                // Piece 9b: the user-typed messages of the ledger. The
                // injected openings (agent instructions, runtime context,
                // time line) are not the user's, so they never enter it.
                if message.kind == "user" && let Some(ledger) = user_ledger.as_deref_mut() {
                    ledger.push(turn, &message.text);
                }
                // The 2026-12-31 incident: the newest opening of kind
                // "user" is the user's newest message. A later opening of
                // kind "user" replaces it; every other kind never is it.
                if message.kind == "user" {
                    newest_user = Some(message.text.clone());
                }
            }
            log.request_header();
        }
        // Piece 10 step 1: stamp the delta channel with the step and check
        // the stop before anything of the step starts: an interrupt that
        // landed while the session waited (a rejected approval, a previous
        // step's tool) ends the turn without a model call.
        if let Some(stop) = stop.as_ref() {
            stop.deltas.borrow_mut().set_step(step);
            if stop.interrupted.load(Ordering::SeqCst) {
                return Ok(end_interrupted(conversation, turn, step, tools, log, &stop.deltas, None, last_text));
            }
        }
        // The pre-call compaction check (piece 9, requirement 5): once an
        // estimate exists, compact when the next request is estimated above
        // the trigger. A failed transaction continues the run when the next
        // request still fits the window; an over-window one ends the turn
        // with a clear error.
        if let Some((compactor, summarizer)) = compaction.as_mut()
            && let Err(error) =
                compactor.before_call(conversation, *summarizer, log, turn, user_ledger.as_deref_mut())
        {
            // A stop during the compaction (the summarization call was
            // interrupted) ends the turn as interrupted, not as an error.
            if let Some(stop) = stop.as_ref() && stop.interrupted.load(Ordering::SeqCst) {
                return Ok(end_interrupted(conversation, turn, step, tools, log, &stop.deltas, None, last_text));
            }
            log.step_end(turn, step);
            log.turn_end(turn, TurnEnd::Error(error.clone()));
            return Err(error);
        }
        // A stop that landed during the compaction (the summary call was
        // cut) ends the turn as interrupted before any new model call:
        // `before_call` can return Ok after the failed summary — the
        // request still fits the window — and the loop would build the
        // next request and call the model. The flag is checked right
        // after `before_call`, before the reminder and the request.
        if let Some(stop) = stop.as_ref() && stop.interrupted.load(Ordering::SeqCst) {
            return Ok(end_interrupted(conversation, turn, step, tools, log, &stop.deltas, None, last_text));
        }
        // The task-list reminder (the 2026-12-21 task): a compaction, mask
        // or summary above rewrote the conversation — the list may have
        // left the model's view — and every 40 steps without a `todo_write`
        // the reminder fires once. It enters at the END of the conversation
        // before the request is built; with todo off no text comes back and
        // the request stays byte-identical.
        if let Some((compactor, _)) = compaction.as_ref()
            && compactor.conversation_changed()
        {
            tools.todo_compacted();
        }
        // The notes of the position decide their suffix together (the
        // 2026-12-31 incident): when the user's newest message has no
        // assistant reply after it yet, the lines naming it end the LAST
        // message the position pushes — the reminder when it fires, the
        // notebook otherwise — so the lines enter exactly once. Taking the
        // reminder text here is its anchor; it enters after the steer
        // inbox, as before, and the reminder's suffix follows the steer
        // texts that join the turn.
        let reminder = tools.todo_reminder();
        if let Some((compactor, _)) = compaction.as_ref() {
            inject_notebook(
                conversation,
                compactor,
                turn,
                log,
                // The lines enter exactly once: on the reminder when it
                // fires — it is the last message the position pushes — and
                // on the notebook only when the reminder does not fire.
                if reminder.is_some() {
                    None
                } else {
                    newest_note(newest_user.as_deref(), answered)
                },
            );
        }
        // The steer inbox (the 2026-12-26 task): every text the session
        // queued with `session/steer` enters at the END of the conversation
        // before the request is built — the main path, just before the
        // task-list reminder. Nothing before it is rewritten, so the prompt
        // cache keeps its prefix. A text that joined the running turn is
        // the user's newest message too (the 2026-12-31 incident).
        for text in drain_steering(
            conversation,
            turn,
            log,
            user_ledger.as_deref_mut(),
            stop.as_deref(),
        ) {
            newest_user = Some(text);
            answered = false;
        }
        inject_todo_reminder(
            conversation,
            reminder,
            turn,
            log,
            newest_note(newest_user.as_deref(), answered),
        );
        let mut request_messages_end = conversation.messages_end();
        let request = conversation.request();
        let mut request_bytes = request.len();
        let mut reply = model.turn(request);
        // Requirement 7: the server rejected the request for length — compact
        // once and retry once. Without a compactor, or when the conversation
        // cannot shrink, the server's error ends the turn as before.
        if let Err(error) = &reply
            && let Some((compactor, summarizer)) = compaction.as_mut()
            && compaction::is_length_rejection(error)
        {
            // The 2026-12-31 gap (46d7628 left): the byte fallback
            // underpriced the refused request — dense text prices under the
            // trigger — so the estimate and the ratio the rejection path
            // works with are the fallback's, not the real one. The refusal
            // names the prompt's tokens: price the compactor with that real
            // size and the refused request's bytes (the window stands in
            // when the text carries no number), so estimate() and ratio()
            // are the real ones for the shortening that follows.
            let prompt_tokens = compaction::rejection_prompt_tokens(error)
                .unwrap_or_else(|| compactor.window() as i64);
            compactor.set_rejection_basis(prompt_tokens, request_bytes, request_messages_end);
            // Requirement 6 (piece 10): the retried call starts clean — the
            // window drops the failed attempt's partial text with a reset.
            if let Some(stop) = stop.as_ref() {
                stop.deltas.borrow_mut().reset();
            }
            let compacted =
                compactor.compact_after_rejection(conversation, *summarizer, log, turn, user_ledger.as_deref_mut());
            reply = if compacted {
                // The summary spliced a checkpoint: the task-list reminder
                // fires once after it, at the END of the conversation, then
                // the retried request is built. The notes of the position
                // decide their suffix together (the 2026-12-31 incident):
                // when the user's newest message has no assistant reply
                // after it yet, the lines naming it end the LAST message
                // the position pushes — the reminder when it fires, the
                // notebook otherwise — so the lines enter exactly once.
                tools.todo_compacted();
                let reminder = tools.todo_reminder();
                let newest = newest_note(newest_user.as_deref(), answered);
                // The lines enter exactly once: on the reminder when it
                // fires — it is the last message the position pushes — and
                // on the notebook only when the reminder does not fire.
                inject_notebook(
                    conversation,
                    compactor,
                    turn,
                    log,
                    if reminder.is_some() { None } else { newest },
                );
                inject_todo_reminder(conversation, reminder, turn, log, newest);
                request_messages_end = conversation.messages_end();
                let request = conversation.request();
                request_bytes = request.len();
                model.turn(request)
            } else {
                Err(format!(
                    "the server rejected the request for length, and compaction could not shrink it: {error}"
                ))
            };
        }
        // Piece 9d: the retries this step's call made, one `llm/retry`
        // each. Drained here so the events cover both calls above (the
        // first, and the length-rejection retry) and land before the stop
        // check, the step end and the turn end below.
        for record in model.take_retries() {
            log.llm_retry(turn, step, &record);
        }
        // Piece 10 step 1: the stop check after the model call. A stop
        // during a failed call records the partial state from the delta
        // channel; a stop as the call completes records the completed reply.
        let reply = if let Some(stop) = stop.as_ref() && stop.interrupted.load(Ordering::SeqCst) {
            return Ok(end_interrupted(
                conversation,
                turn,
                step,
                tools,
                log,
                &stop.deltas,
                reply.ok(),
                last_text,
            ));
        } else {
            reply
        };
        let mut reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                // dsh closes the failed step (its finally) and ends the
                // turn with the error as the reason.
                log.step_end(turn, step);
                log.turn_end(turn, TurnEnd::Error(error.clone()));
                return Err(error);
            }
        };
        // The estimate basis for the next call (piece 9): this response's
        // usage prices the bytes pushed since the request that asked it.
        if let Some((compactor, _)) = compaction.as_mut() {
            compactor.on_response(request_bytes, request_messages_end, &reply.usage);
        }
        // Requirement 4 (piece 10): every piece of the reply reached the
        // window before the assistant/message event that seals the step.
        if let Some(stop) = stop.as_ref() {
            stop.deltas.borrow_mut().flush();
        }
        // Piece 9b point 5: a reply cut by the token limit drops its tool
        // calls before it is logged or enters the conversation, as dsh's
        // assembler does (packages/llm/llm/src/assembler.ts,
        // `assembled()`: "max-token truncation drops tool calls that
        // cannot be executed safely" — their arguments may be cut
        // mid-JSON). The logged message and the conversation both carry
        // the reply's text and reasoning only, so the next request never
        // sees a tool call without a result.
        if reply.stop_reason == "length" {
            reply
                .content
                .retain(|block| !matches!(block, Block::ToolCall { .. }));
        }
        log.assistant_message(turn, step, &reply);
        // The model has replied since the user's newest message (the
        // 2026-12-31 incident): the next compaction's notes stay
        // byte-identical — the user's message is not the last one then.
        answered = true;
        // The context count (this task): one `context/parts` event of its
        // own per reply that entered the conversation — what the request
        // the reply answered was filled with, in bytes per category, and
        // `total` is the reply's real usage (`inputTokens` +
        // `cacheReadTokens` + `outputTokens`). No event without a compactor
        // or without usable usage.
        if let Some((compactor, _)) = compaction.as_ref() {
            let total = usage_field(&reply.usage, "inputTokens")
                + usage_field(&reply.usage, "cacheReadTokens")
                + usage_field(&reply.usage, "outputTokens");
            if total > 0 {
                log.context_parts(
                    turn,
                    step,
                    total as u64,
                    compactor.compact_at,
                    compactor.window(),
                    &conversation.parts(),
                    &conversation.result_sizes(),
                );
            }
        }
        // The task-list reminder's counter folds this reply, like dsh folds
        // its `assistant/message` event while a list is unfinished.
        tools.todo_assistant_message();
        // Split the reply by moving the strings out of the blocks, without
        // cloning: the parser produces at most one text and one reasoning
        // block, so assigning each string out is the whole content.
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut calls = Vec::new();
        for block in reply.content {
            match block {
                Block::Reasoning(t) => reasoning = t,
                Block::Text(t) => text = t,
                Block::ToolCall {
                    id, name, arguments,
                } => calls.push(ToolCall {
                    id,
                    name,
                    arguments,
                }),
            }
        }
        // A reply cut by the token limit may have cut tool-call arguments:
        // never run them. dsh appends the reply to the session before the
        // max-tokens check (agent.ts), so the cut reply enters the
        // conversation like any reply — its text and its reasoning; its tool
        // calls were dropped above, as dsh's assembler drops them, and the
        // next request sees them no more.
        if reply.stop_reason == "length" {
            // The turn goes on by itself: while fewer than two continues
            // happened in a row in this turn, the agent adds one user
            // message — logged with kind "auto-continue" — and goes on with
            // the next step of the same turn. The cut reply stays as today:
            // its text if any, no tool calls.
            if continues < AUTO_CONTINUE_MAX {
                let notice = auto_continue_notice(&text, &reasoning);
                if !text.is_empty() {
                    conversation.push(&Message::Assistant {
                        content: Some(text.clone()),
                        reasoning_content: reasoning,
                        tool_calls: Vec::new(),
                    });
                }
                // The reply has entered (or been skipped): the basis moves
                // past it, so its bytes leave the estimate's growth and its
                // tokens count it once (2026-12-24). Before the notice below.
                if let Some((compactor, _)) = compaction.as_mut() {
                    compactor.reply_entered(conversation.messages_end(), !text.is_empty());
                }
                log.step_end(turn, step);
                log.user_message(turn, &notice, "auto-continue");
                conversation.push(&Message::User(notice));
                continues += 1;
                continue;
            }
            // Two continues in a row already happened: the turn ends as
            // today, with the token limit.
            if !text.is_empty() {
                conversation.push(&Message::Assistant {
                    content: Some(text.clone()),
                    reasoning_content: reasoning,
                    tool_calls: Vec::new(),
                });
            }
            // The reply has entered (or been skipped): the basis moves past
            // it, so its bytes leave the estimate's growth and its tokens
            // count it once (2026-12-24).
            if let Some((compactor, _)) = compaction.as_mut() {
                compactor.reply_entered(conversation.messages_end(), !text.is_empty());
            }
            log.step_end(turn, step);
            log.turn_end(turn, TurnEnd::MaxTokens);
            return Ok(Outcome {
                stop: Stop::TokenLimit,
                steps: step as u32,
                text,
            });
        }
        // A reply that is not cut resets the run of cut replies in a row.
        continues = 0;
        if calls.is_empty() {
            // dsh appends the assistant/message event before the completed
            // check (agent.ts), so the final answer enters the conversation
            // and the next prompt of the session sees it. An empty text is
            // not pushed: dsh's wire skips assistant messages with no
            // content and no tool calls (pi-ai openai-completions.js), so
            // dsh-rs keeps them out of the conversation the same way.
            if !text.is_empty() {
                conversation.push(&Message::Assistant {
                    content: Some(text.clone()),
                    reasoning_content: reasoning,
                    tool_calls: Vec::new(),
                });
            }
            // The reply has entered (or been skipped): the basis moves past
            // it, so its bytes leave the estimate's growth and its tokens
            // count it once (2026-12-24).
            if let Some((compactor, _)) = compaction.as_mut() {
                compactor.reply_entered(conversation.messages_end(), !text.is_empty());
            }
            log.step_end(turn, step);
            // The steer inbox (the 2026-12-26 task): a reply without tool
            // calls normally ends the turn. If the inbox is not empty here,
            // the reply has entered the conversation as today and the step
            // has ended — the turn goes on with its next step of the same
            // turn instead: the next step takes the texts before its model
            // call.
            if steering_pending(stop.as_deref()) {
                continue;
            }
            log.turn_end(turn, TurnEnd::Completed);
            return Ok(Outcome {
                stop: Stop::Finished,
                steps: step as u32,
                text,
            });
        }
        // The assistant message owns the reply's parts; push it, then take
        // the parts back out: run the calls in order, and keep the reply's
        // text for a possible StepLimit outcome.
        let assistant = Message::Assistant {
            content: if text.is_empty() {
                None
            } else {
                Some(text)
            },
            reasoning_content: reasoning,
            tool_calls: calls,
        };
        conversation.push(&assistant);
        // The reply has entered (its tool calls are in, its text may be
        // empty): the basis moves past it, so its bytes leave the estimate's
        // growth and its tokens count it once (2026-12-24). Before the tool
        // results below.
        if let Some((compactor, _)) = compaction.as_mut() {
            compactor.reply_entered(conversation.messages_end(), true);
        }
        // The last repeat reminder this step's calls produce, for the point
        // after ALL the step's tool results (the 2026-12-23 task). The
        // failure repeater's note waits in the same slot and wins it: when
        // both fire in one step, only the failure note enters.
        let mut repeat_text: Option<String> = None;
        let mut failure_text: Option<String> = None;
        match assistant {
            Message::Assistant {
                content,
                tool_calls,
                ..
            } => {
                for (index, call) in tool_calls.iter().enumerate() {
                    // Piece 10 step 1: the stop check before the call: the
                    // call never runs; dsh's not-started interrupted text
                    // closes it and every call after it.
                    if let Some(stop) = stop.as_ref() && stop.interrupted.load(Ordering::SeqCst) {
                        close_interrupted_calls(
                            conversation,
                            turn,
                            step,
                            log,
                            &tool_calls[index..],
                        );
                        log.step_end(turn, step);
                        log.turn_end(turn, TurnEnd::Aborted);
                        return Ok(Outcome {
                            stop: Stop::Interrupted,
                            steps: step as u32,
                            text: content.clone().unwrap_or_default(),
                        });
                    }
                    log.tool_call(turn, step, call);
                    // The escalation audit pair (piece 8 step 12, this
                    // task): the tool reports the ask moments as they
                    // happen — approval/asked when the question is shown to
                    // the user, approval/decided when the answer arrives —
                    // so the pair still goes between tool/call and
                    // tool/result, and the wait for the answer is the gap
                    // between the two events.
                    let mut on_moment = |moment: ApprovalMoment<'_>| match moment {
                        ApprovalMoment::Asked(info) => log.approval_asked(info),
                        ApprovalMoment::Decided(record) => log.approval_decided(record),
                    };
                    let outcome = tools.call_with_approval_moments(call, &mut on_moment);
                    // Job lifecycle events (piece: background commands): dsh
                    // logs job/registered at the start of a job and
                    // job/settled at its settlement, between the call and
                    // its result; the tool's registry queues them and they
                    // drain here.
                    for (ty, data) in tools.drain_job_events() {
                        log.job_event(&ty, &data);
                    }
                    // Piece 10 step 1: the stop check after the call: the
                    // tool was killed by the interrupt (its outcome is
                    // dsh's started interrupted text) or its approval was
                    // rejected by it. The result is logged as it came, and
                    // every remaining call is closed without running.
                    if let Some(stop) = stop.as_ref() && stop.interrupted.load(Ordering::SeqCst) {
                        log.tool_result(turn, step, &call.id, &outcome.content, outcome.is_error);
                        conversation.push(&Message::ToolResult {
                            content: outcome.content,
                            tool_call_id: call.id.clone(),
                        });
                        close_interrupted_calls(
                            conversation,
                            turn,
                            step,
                            log,
                            &tool_calls[index + 1..],
                        );
                        log.step_end(turn, step);
                        log.turn_end(turn, TurnEnd::Aborted);
                        return Ok(Outcome {
                            stop: Stop::Interrupted,
                            steps: step as u32,
                            text: content.clone().unwrap_or_default(),
                        });
                    }
                    log.tool_result(turn, step, &call.id, &outcome.content, outcome.is_error);
                    // The failure repeater: a bash result that failed with an
                    // error line that keeps coming back. It never blocks a
                    // call; its note waits in the repeat slot and wins it.
                    // Observed here, while the result text still borrows:
                    // the content moves into the message below.
                    if let Some(text) = failure_repeater.observe(&call.name, &outcome.content) {
                        failure_text = Some(text);
                    }
                    conversation.push(&Message::ToolResult {
                        content: outcome.content,
                        tool_call_id: call.id.clone(),
                    });
                    // The repeat-call guard (the 2026-12-23 task): advance
                    // this step's chain; the last Some text waits for the
                    // point after every tool result of the step.
                    if let Some(text) = repeat_guard.observe(&call.name, &call.arguments, outcome.is_error) {
                        repeat_text = Some(text);
                    }
                }
                last_text = content.unwrap_or_default();
            }
            Message::User(_) | Message::ToolResult { .. } => {
                unreachable!("the assistant message was just built above")
            }
        }
        // The repeat-call reminder (the 2026-12-23 task): entered after ALL
        // the step's tool results, never between them, before the step ends.
        // When the failure repeater fired in the same step, only its note
        // enters, with the same log kind.
        if let Some(text) = failure_text.or(repeat_text) {
            conversation.push(&Message::User(text.clone()));
            log.user_message(turn, &text, "repeat-tool-reminder");
        }
        log.step_end(turn, step);
    }
    log.turn_end(turn, TurnEnd::StepLimit);
    Ok(Outcome {
        stop: Stop::StepLimit,
        steps: max_steps,
        text: last_text,
    })
}

/// Piece 10 step 1: end the turn as interrupted after the model call. The
/// delta channel is flushed first (the window must see the partial text
/// before the turn's end), then the reply state is recorded:
///
/// * `None` — the call failed or was stopped before producing a reply: the
///   partial text and reasoning from the channel are recorded as an
///   interrupted assistant message (dsh's shape) when there are any, and
///   pushed to the conversation so the next turn stays valid;
/// * `Some(reply)` — the call completed as the stop landed: the reply is
///   recorded like any reply and pushed, and its tool calls are closed
///   with [`INTERRUPTED_NOT_STARTED`] results without being run.
///
/// Ends with [`TurnEnd::Aborted`] and [`Stop::Interrupted`].
#[allow(clippy::too_many_arguments)]
fn end_interrupted(
    conversation: &mut Conversation,
    turn: u64,
    step: u64,
    tools: &mut impl Tools,
    log: &mut impl SessionLog,
    deltas: &Rc<RefCell<dyn DeltaChannel>>,
    reply: Option<Turn>,
    last_text: String,
) -> Outcome {
    deltas.borrow_mut().flush();
    let text = match reply {
        None => {
            let (reasoning, partial) = deltas.borrow().accumulated();
            if !reasoning.is_empty() || !partial.is_empty() {
                log.assistant_interrupted(turn, step, &reasoning, &partial);
                conversation.push(&Message::Assistant {
                    content: if partial.is_empty() {
                        None
                    } else {
                        Some(partial)
                    },
                    reasoning_content: reasoning,
                    tool_calls: Vec::new(),
                });
            }
            last_text
        }
        Some(reply) => {
            log.assistant_message(turn, step, &reply);
            // The task-list reminder's counter folds this reply too: dsh
            // folds every `assistant/message` event, interrupted turns
            // included.
            tools.todo_assistant_message();
            let mut text = String::new();
            let mut reasoning = String::new();
            let mut calls = Vec::new();
            for block in reply.content {
                match block {
                    Block::Reasoning(t) => reasoning = t,
                    Block::Text(t) => text = t,
                    Block::ToolCall {
                        id, name, arguments,
                    } => calls.push(ToolCall {
                        id,
                        name,
                        arguments,
                    }),
                }
            }
            conversation.push(&Message::Assistant {
                content: if text.is_empty() {
                    None
                } else {
                    Some(text.clone())
                },
                reasoning_content: reasoning,
                tool_calls: calls.clone(),
            });
            close_interrupted_calls(conversation, turn, step, log, &calls);
            text
        }
    };
    log.step_end(turn, step);
    log.turn_end(turn, TurnEnd::Aborted);
    Outcome {
        stop: Stop::Interrupted,
        steps: step as u32,
        text,
    }
}

/// Piece 10 step 1: close tool calls that never ran: dsh's not-started
/// interrupted text as the result of each, so every tool call in the
/// conversation keeps a result.
fn close_interrupted_calls(
    conversation: &mut Conversation,
    turn: u64,
    step: u64,
    log: &mut impl SessionLog,
    calls: &[ToolCall],
) {
    for call in calls {
        log.tool_call(turn, step, call);
        log.tool_result(turn, step, &call.id, INTERRUPTED_NOT_STARTED, true);
        conversation.push(&Message::ToolResult {
            content: INTERRUPTED_NOT_STARTED.to_string(),
            tool_call_id: call.id.clone(),
        });
    }
}

/// The log of [`run`]: records nothing.
struct SilentLog;

impl SessionLog for SilentLog {
    fn turn_start(&mut self, _turn: u64) {}
    fn user_message(&mut self, _turn: u64, _content: &str, _kind: &str) {}
    fn request_header(&mut self) {}
    fn step_start(&mut self, _turn: u64, _step: u64) {}
    fn assistant_message(&mut self, _turn: u64, _step: u64, _reply: &Turn) {}
    fn tool_call(&mut self, _turn: u64, _step: u64, _call: &ToolCall) {}
    fn tool_result(
        &mut self,
        _turn: u64,
        _step: u64,
        _call_id: &str,
        _content: &str,
        _is_error: bool,
    ) {
    }
    fn approval_asked(&mut self, _ask: &ApprovalAskInfo) {}
    fn approval_decided(&mut self, _record: &ApprovalRecord) {}
    fn compaction_start(&mut self, _turn: u64, _compaction_id: &str) {}
    fn compaction_summary(
        &mut self,
        _compaction_id: &str,
        _summary: &str,
        _shadowed_first: u64,
        _shadowed_last: u64,
        _shadowed_token_count: u64,
        _max_tokens: u64,
        _usage: &Value,
        _user_block: &str,
    ) {
    }
    fn compaction_end(&mut self, _turn: u64, _compaction_id: &str) {}
    fn compaction_end_error(&mut self, _turn: u64, _compaction_id: &str, _error: &str) {}
    fn compaction_prune(
        &mut self,
        _message_index: u64,
        _shadowed_token_count: u64,
        _head_chars: u64,
        _tail_chars: u64,
        _mode: &str,
    ) {
    }
    fn llm_retry(&mut self, _turn: u64, _step: u64, _record: &RetryRecord) {}
    fn step_end(&mut self, _turn: u64, _step: u64) {}
    fn turn_end(&mut self, _turn: u64, _end: TurnEnd) {}
}
