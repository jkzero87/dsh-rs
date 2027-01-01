//! The live-run parts shared by `dsh-rs exec` and `dsh-rs serve` (piece 8
//! step 13): the opening user messages (the task, the workspace instructions
//! baseline when any file loads, the runtime context, the time line), the
//! model and tool wrappers with their step state and totals, and the Bogota
//! clock. `exec` builds one run in the process; `serve` builds one per
//! prompt, per session. Neither entry point copies the other's code.
//!
//! The wrappers carry an interrupt flag (`Arc<AtomicBool>`): `exec` passes a
//! flag that is never set; `serve` sets it when stdin closes, and then the
//! model stops before the next call and a tool stops before running (the
//! loop logs the step and the turn end around it).

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dsh_llm::Turn;

use crate::agent_loop::{ApprovalMoment, DeltaAttachment, Model, RetryRecord, ToolOutcome, Tools};
use crate::compaction::{self, Summarizer};
use crate::conversation::Conversation;
use crate::escalation;
use crate::instructions;
use crate::local_tools::LocalTools;
use crate::{Message, RequestHead, ToolCall, time_line};

/// The model and token budget of the live run, as recorded in dsh.
pub const MODEL: &str = "qwen4-35b-a3b-nvfp4";
pub const MAX_COMPLETION_TOKENS: u32 = 32768;
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8094/v1";
pub const DEFAULT_MAX_STEPS: u32 = 50;
/// `serve` gets its own default (Juan 2026-12-21): a server turn runs up to
/// this many steps per turn. `exec` keeps [`DEFAULT_MAX_STEPS`], and
/// `--max-steps` overrides both defaults.
pub const SERVE_DEFAULT_MAX_STEPS: u32 = 1000;
/// The reasoning effort both entry points default to (initialize may
/// override it for a serve session).
pub const DEFAULT_EFFORT: &str = "low";

/// Piece 9d: the default retry waits — 0.5, 1, 2, 4 and 8 seconds — so a
/// failed model call gets five retries (six attempts) before the step ends
/// with the last error.
pub fn default_retry_delays() -> Vec<Duration> {
    vec![
        Duration::from_millis(500),
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(4),
        Duration::from_secs(8),
    ]
}

/// What one step cost: the model call and the tools it ran.
#[derive(Default)]
pub struct StepState {
    pub model_ms: f64,
    pub tool_ms: f64,
    /// The step's first tool call, for the stderr line.
    pub tool_name: Option<String>,
    pub tool_args: Option<String>,
}

/// The whole run's totals: summed over every step and never reset. The token
/// counts are Basalt's raw numbers: prompt tokens are `inputTokens` plus
/// `cacheReadTokens` (the usage chunk splits the prompt that way), completion
/// tokens are `outputTokens`.
#[derive(Default)]
pub struct Totals {
    pub model_ms: f64,
    pub tool_ms: f64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

/// One integer field of a turn's usage object; missing or null counts as 0.
pub fn usage_field(usage: &serde_json::Value, key: &str) -> i64 {
    usage.get(key).and_then(|v| v.as_i64()).unwrap_or(0)
}

/// The model side of the loop: one Basalt call per step, through the same
/// client module `dsh-llm-call` uses. Logs the previous step before asking.
pub struct LiveModel {
    base_url: String,
    /// Steps started so far; also the number of the step being asked.
    pub current: u32,
    shared: Rc<RefCell<StepState>>,
    totals: Rc<RefCell<Totals>>,
    /// Set when the client's stdin closed: the next call never starts.
    interrupted: Arc<AtomicBool>,
    /// Piece 10 step 1: the turn's stop state — the session's interrupt flag
    /// and the live-text channel — attached by serve's run_turn before the
    /// turn through [`Model::attach_deltas`]. `None` for `exec` and the
    /// tests, which do not stream: the call is then the piece 8 one,
    /// byte-for-byte unchanged.
    deltas: Option<DeltaAttachment>,
    /// Piece 9d: the retry waits for failed model calls, in order — after
    /// the Nth failed attempt the model waits this long before attempt N+1;
    /// the last attempt failed ends the step without waiting. The schedule
    /// `exec` uses; serve's turns carry one through
    /// [`DeltaAttachment::retry_delays`].
    retry_delays: Vec<Duration>,
    /// Piece 9d: the retry records of the last [`Model::turn`] call, in
    /// order; [`Model::take_retries`] drains them for the loop.
    retries: Vec<RetryRecord>,
}

impl LiveModel {
    /// A model with its own step state and totals (what `serve` builds per
    /// prompt; the totals then cover one prompt).
    pub fn new(base_url: String, interrupted: Arc<AtomicBool>) -> Self {
        Self::with_state(
            base_url,
            Rc::new(RefCell::new(StepState::default())),
            Rc::new(RefCell::new(Totals::default())),
            interrupted,
        )
    }

    /// A model sharing the run's step state and totals (what `exec` builds,
    /// so the stderr line and the summary can read them).
    pub fn with_state(
        base_url: String,
        shared: Rc<RefCell<StepState>>,
        totals: Rc<RefCell<Totals>>,
        interrupted: Arc<AtomicBool>,
    ) -> Self {
        LiveModel {
            base_url,
            current: 0,
            shared,
            totals,
            interrupted,
            deltas: None,
            retry_delays: default_retry_delays(),
            retries: Vec::new(),
        }
    }

    /// Piece 9d: replace the retry waits — the tests build short schedules
    /// (a few milliseconds) so a retry does not stretch the test.
    pub fn with_retry_delays(mut self, retry_delays: Vec<Duration>) -> Self {
        self.retry_delays = retry_delays;
        self
    }
}

impl Model for LiveModel {
    /// Piece 10 step 1: store the turn's stop state (the session's interrupt
    /// flag and the live-text channel) so [`LiveModel::turn`] can make the
    /// live call. serve's run_turn attaches it before every turn; `exec` and
    /// the tests never do, so their calls stay the piece 8 ones.
    fn attach_deltas(&mut self, attachment: DeltaAttachment) {
        self.deltas = Some(attachment);
    }

    /// Piece 9d: drain the retry records of the last call.
    fn take_retries(&mut self) -> Vec<RetryRecord> {
        std::mem::take(&mut self.retries)
    }

    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        // Images: the `[image: <file>]` markers of the user messages become
        // `image_url` parts in the bytes that go to the server; the
        // conversation and the session log keep the markers.
        let request = crate::images::expand_images(request);
        // stdin closed: stop before the next model step; the loop logs the
        // step end and the turn end around this error (serve's exit path).
        if self.interrupted.load(Ordering::SeqCst) {
            return Err("stdin closed: stopped before the next model step".to_string());
        }
        if self.current > 0 {
            log_step(self.current, &self.shared);
        }
        self.current += 1;
        *self.shared.borrow_mut() = StepState::default();
        // Piece 9d: the call, retried while the failure is retryable. The
        // step counter and the step log above run once per step, not per
        // attempt. The waits come from the turn's attachment when there is
        // one (serve carries them from ServeConfig), else from the field.
        // Piece 10 step 1: with the stop state attached, the call is the
        // live one — the session's interrupt flag closes the socket between
        // reads when `session/interrupt` lands, and every parsed piece feeds
        // the turn's channel. Without an attachment the call is the piece 8
        // one.
        let delays: &Vec<Duration> = match &self.deltas {
            Some(attachment) => &attachment.retry_delays,
            None => &self.retry_delays,
        };
        let max_retries = delays.len() as u32;
        let mut attempt = 0u32;
        loop {
            let result = match &self.deltas {
                Some(attachment) => {
                    let channel = Rc::clone(&attachment.channel);
                    let hook: dsh_llm::DeltaHook = Box::new(move |kind, text| {
                        channel.borrow_mut().piece(kind, text);
                    });
                    dsh_llm::client::call_live(
                        request.as_bytes(),
                        &self.base_url,
                        &attachment.interrupted,
                        hook,
                    )
                }
                None => dsh_llm::client::call(request.as_bytes(), &self.base_url),
            };
            match result {
                Ok((turn, stats)) => {
                    self.shared.borrow_mut().model_ms = stats.total_ms;
                    {
                        let mut t = self.totals.borrow_mut();
                        t.model_ms += stats.total_ms;
                        t.prompt_tokens += usage_field(&turn.usage, "inputTokens")
                            + usage_field(&turn.usage, "cacheReadTokens");
                        t.completion_tokens += usage_field(&turn.usage, "outputTokens");
                    }
                    return Ok(turn);
                }
                Err(failure) => {
                    let retryable = failure.retryable;
                    let error = client_error(failure);
                    // A length rejection is never retried here: the loop
                    // handles that one (compaction, then one retry). Neither
                    // is a failure the client marked unretryable.
                    if !retryable || compaction::is_length_rejection(&error) {
                        return Err(error);
                    }
                    // The last allowed attempt failed: record it (no wait
                    // follows) and end the step with the error.
                    if attempt >= max_retries {
                        self.retries.push(RetryRecord {
                            retry: attempt + 1,
                            max_retries,
                            delay_ms: 0,
                            failure: error.clone(),
                        });
                        return Err(error);
                    }
                    let delay = delays[attempt as usize];
                    self.retries.push(RetryRecord {
                        retry: attempt + 1,
                        max_retries,
                        delay_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                        failure: error.clone(),
                    });
                    // Drop the failed attempt's partial text before the
                    // retry, so the window shows the retry alone.
                    if let Some(attachment) = &self.deltas {
                        attachment.channel.borrow_mut().reset();
                    }
                    // Wait the delay; either stop flag — the session's or
                    // stdin closed — ends the wait at once, with the last
                    // error.
                    if !self.wait_for_retry(delay) {
                        return Err(error);
                    }
                    attempt += 1;
                }
            }
        }
    }
}

impl LiveModel {
    /// The wait before one retry (piece 9d): checks both stop flags — the
    /// session's interrupt flag and stdin closed — at least every 100 ms,
    /// and returns false at once when one of them is set.
    fn wait_for_retry(&self, delay: Duration) -> bool {
        let deadline = Instant::now() + delay;
        loop {
            if self.interrupted.load(Ordering::SeqCst) {
                return false;
            }
            if let Some(attachment) = &self.deltas
                && attachment.interrupted.load(Ordering::SeqCst)
            {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            let until = std::cmp::min(now + Duration::from_millis(100), deadline);
            std::thread::sleep(until - now);
        }
    }
}

/// The client's failure as the loop's error text (piece 9): the message,
/// plus the server's excerpt when there is one. A length rejection names the
/// context window in the body, not the status line, so the excerpt is what
/// the loop's rejection check reads.
fn client_error(failure: dsh_llm::client::Failure) -> String {
    if failure.excerpt.is_empty() {
        failure.message
    } else {
        format!("{}: {}", failure.message, failure.excerpt)
    }
}

/// The summarization side of the loop (piece 9): one Basalt call per
/// compaction, through the same client as [`LiveModel`]. It logs the
/// summarizing seconds and the summary request's usage on stderr — the
/// numbers the live check reports.
pub struct LiveSummarizer {
    base_url: String,
    /// Set when the client's stdin closed: the next call never starts.
    interrupted: Arc<AtomicBool>,
    /// The session's interrupt flag (piece 10 step 1): `Some` for the serve
    /// paths — the on-demand `/compact` and the automatic summary of a
    /// session ([`LiveSummarizer::automatic`]) — and then the call goes
    /// through [`call_live`], which drops the socket when the flag is set
    /// mid-call, so `session/interrupt` cancels a summary that is already
    /// running. `None` only for `exec` ([`LiveSummarizer::new`]): the plain
    /// [`call`], whose run is one turn of one process and whose flag is
    /// never set.
    live: Option<Arc<AtomicBool>>,
}

impl LiveSummarizer {
    /// The summarizer of `exec` (piece 8): the plain call — `exec` runs one
    /// turn of one process and its flag is never set. The serve entry points
    /// use [`LiveSummarizer::automatic`] and [`LiveSummarizer::on_demand`].
    pub fn new(base_url: String, interrupted: Arc<AtomicBool>) -> Self {
        LiveSummarizer { base_url, interrupted, live: None }
    }

    /// The on-demand summarizer: every call (and the pre-call check) watches
    /// `interrupted`, so an interrupt cancels the summary mid-flight.
    pub fn on_demand(base_url: String, interrupted: Arc<AtomicBool>) -> Self {
        LiveSummarizer {
            base_url,
            interrupted: Arc::clone(&interrupted),
            live: Some(interrupted),
        }
    }

    /// The automatic summarizer of a serve session: both flags ride the
    /// pre-call check — stdin closing and the session's interrupt — and the
    /// call goes through [`call_live`] with the session's flag, as
    /// [`LiveSummarizer::on_demand`] does, so `session/interrupt` cuts an
    /// automatic summary mid-flight.
    pub fn automatic(
        base_url: String,
        stdin_closed: Arc<AtomicBool>,
        session_flag: Arc<AtomicBool>,
    ) -> Self {
        LiveSummarizer {
            base_url,
            interrupted: stdin_closed,
            live: Some(session_flag),
        }
    }
}

impl LiveSummarizer {
    /// The pre-call interrupt reason: the session's flag stops because the
    /// session was interrupted; the stdin flag stops because stdin closed.
    /// The on-demand path carries one flag in both places — the session's —
    /// so its stop is always the interrupted one.
    fn interrupted_message(&self) -> String {
        if self.live.as_ref().is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            "interrupted: stopped before the summarization call".to_string()
        } else {
            "stdin closed: stopped before the summarization call".to_string()
        }
    }
}

impl Summarizer for LiveSummarizer {
    fn summarize(&mut self, request: &str) -> Result<Turn, String> {
        // The pre-call stop: the stdin flag stops every path when stdin
        // closed; the session's flag (the on-demand path, and the automatic
        // path of a serve session) stops the call when the session was
        // interrupted. `exec`'s flag is never set, so its path is unchanged.
        if self.interrupted.load(Ordering::SeqCst)
            || self
                .live
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            return Err(self.interrupted_message());
        }
        // Images: expand the markers in the bytes that go to the server.
        let request = crate::images::expand_images(request);
        let started = Instant::now();
        let result = match &self.live {
            // The serve paths (on-demand, and the automatic path of a
            // session): the session's flag cuts the call mid-flight.
            Some(flag) => {
                let hook: dsh_llm::DeltaHook = Box::new(|_, _| {});
                dsh_llm::client::call_live(request.as_bytes(), &self.base_url, flag, hook)
            }
            // `exec`: the plain call — the run is one turn of one process
            // and its flag is never set.
            None => dsh_llm::client::call(request.as_bytes(), &self.base_url),
        };
        let (turn, _stats) = result.map_err(client_error)?;
        let elapsed = started.elapsed().as_secs_f64();
        let prompt = usage_field(&turn.usage, "inputTokens")
            + usage_field(&turn.usage, "cacheReadTokens");
        let cached = usage_field(&turn.usage, "cacheReadTokens");
        let completion = usage_field(&turn.usage, "outputTokens");
        eprintln!(
            "compaction: summary in {elapsed:.1}s prompt_tokens={prompt} cache_read_tokens={cached} completion_tokens={completion}",
        );
        Ok(turn)
    }

    /// Whether either flag is set: the attempts loop ends at once when a
    /// failed summary was a stop, not a rejection to retry.
    fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
            || self
                .live
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
    }
}

/// The tool side of the loop: the real tools, timed.
pub struct TimedTools {
    inner: LocalTools,
    shared: Rc<RefCell<StepState>>,
    totals: Rc<RefCell<Totals>>,
    /// Set when the client's stdin closed: the next tool never runs.
    interrupted: Arc<AtomicBool>,
}

impl TimedTools {
    /// Tools with their own step state and totals (what `serve` builds per
    /// prompt).
    pub fn new(inner: LocalTools, interrupted: Arc<AtomicBool>) -> Self {
        Self::with_state(
            inner,
            Rc::new(RefCell::new(StepState::default())),
            Rc::new(RefCell::new(Totals::default())),
            interrupted,
        )
    }

    /// Tools sharing the run's step state and totals (what `exec` builds).
    pub fn with_state(
        inner: LocalTools,
        shared: Rc<RefCell<StepState>>,
        totals: Rc<RefCell<Totals>>,
        interrupted: Arc<AtomicBool>,
    ) -> Self {
        TimedTools {
            inner,
            shared,
            totals,
            interrupted,
        }
    }
}

impl Tools for TimedTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        self.call_with_approval_moments(call, &mut |_| {})
    }

    /// Forward to the inner tools, so the approval moments of an escalated
    /// call reach the loop as they happen (this task); the step timing still
    /// rides the whole call.
    fn call_with_approval_moments(
        &mut self,
        call: &ToolCall,
        on_moment: &mut dyn FnMut(ApprovalMoment<'_>),
    ) -> ToolOutcome {
        // stdin closed: stop before the next tool step. The call never
        // runs; the text goes back to the model, and the loop's next model
        // call stops the turn with the turn end logged.
        if self.interrupted.load(Ordering::SeqCst) {
            return ToolOutcome {
                content: "Error: stdin closed; the tool did not run".to_string(),
                is_error: true,
                approvals: Vec::new(),
            };
        }
        let started = Instant::now();
        let result = self.inner.call_with_approval_moments(call, on_moment);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.totals.borrow_mut().tool_ms += elapsed_ms;
        let mut state = self.shared.borrow_mut();
        state.tool_ms += elapsed_ms;
        if state.tool_name.is_none() {
            state.tool_name = Some(call.name.clone());
            state.tool_args = Some(call.arguments.chars().take(100).collect());
        }
        result
    }

    fn drain_job_events(&mut self) -> Vec<(String, serde_json::Value)> {
        self.inner.drain_job_events()
    }
}

/// One line per step: step number, the step's first tool call with the first
/// 100 characters of its arguments, and the two timings.
pub fn log_step(step: u32, shared: &Rc<RefCell<StepState>>) {
    let state = shared.borrow();
    match (&state.tool_name, &state.tool_args) {
        (Some(name), Some(args)) => eprintln!(
            "step {step}: {name} {args} model_ms={:.1} tool_ms={:.1}",
            state.model_ms, state.tool_ms
        ),
        _ => eprintln!(
            "step {step}: (no tool calls) model_ms={:.1} tool_ms={:.1}",
            state.model_ms, state.tool_ms
        ),
    }
}

/// One opening user message of a session: the text the conversation and the
/// session log carry, and dsh's `source.kind` for it (see
/// [`opening_conversation`]).
#[derive(Clone, Debug)]
pub struct OpeningMessage {
    pub text: String,
    pub kind: &'static str,
}

/// The opening conversation of a new session: dsh's user messages after the
/// developer one — the task, then the workspace instructions baseline when
/// any AGENTS.md-class file loads (dsh folds it right after the claimed
/// batch), then the runtime context, then the time line. Returns the
/// conversation and the opening messages as text, which is what the session
/// log records as `user/message` at the first step. `exec` calls this once
/// for its task; `serve` calls it for the first prompt of every session.
/// Each opening message carries dsh's `source.kind` vocabulary: the task is
/// `"user"`, the workspace instructions baseline is `"agent-instructions"`,
/// the runtime context is `"runtime-context"` (dsh's system-prompt producer,
/// renamed in the v3-to-v4 source migration), and the time line is
/// `"time-context"`. Consumers that show only what the user typed keep the
/// `"user"` kind and hide the rest by it.
pub fn opening_conversation(
    head: &RequestHead,
    cwd: &Path,
    task: &str,
    library: Option<&Path>,
    todo: bool,
    background_jobs: bool,
) -> Result<(Conversation, Vec<OpeningMessage>), String> {
    let context = runtime_context(cwd);
    let (year, month, day, hour, minute, second) = bogota_now_civil();
    // Colombia does not observe daylight saving: the offset is -05:00 all
    // year, so the local time is the UTC time minus 5 hours.
    let timestamp =
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}-05:00");
    let timeline_text = time_line(1, 1, &timestamp, "America/Bogota");
    let instructions_text = instructions::load_baseline(cwd)?;
    // Piece B3: `library` is the library folder the binary resolved (never
    // `$HOME` read here): it only reaches the developer message of the
    // returned conversation, so `None` keeps the opening messages — and the
    // requests built without it — byte-identical to today. `todo` is the task
    // list flag the binary turned on and `background_jobs` the background
    // commands flag: `false` keeps the tools array — and every request —
    // byte-identical to today.
    let mut conversation = Conversation::new_with_exe(
        head,
        std::env::current_exe().ok().as_deref(),
        library,
        todo,
        background_jobs,
    );
    conversation.push(&Message::User(task.to_string()));
    let mut opening = vec![OpeningMessage {
        text: task.to_string(),
        kind: "user",
    }];
    if let Some(text) = instructions_text {
        conversation.push(&Message::User(text.clone()));
        opening.push(OpeningMessage { text, kind: "agent-instructions" });
    }
    conversation.push(&Message::User(context.clone()));
    conversation.push(&Message::User(timeline_text.clone()));
    opening.push(OpeningMessage { text: context, kind: "runtime-context" });
    opening.push(OpeningMessage { text: timeline_text, kind: "time-context" });
    Ok((conversation, opening))
}

/// The runtime context of the session: the three sections dsh's
/// runtime-context service snapshots, built from the real system in dsh's
/// order — the working directory, the file policy, the approval policy —
/// joined as dsh joins them and framed as dsh frames them. dsh-rs runs one
/// sandbox mode (`workspace-write`, the escalation module's effective mode)
/// and one approval policy (`ask`), and it has no additional writable roots,
/// so the policy section carries no extra grant and the approval sentence is
/// always the ask one.
pub fn runtime_context(cwd: &Path) -> String {
    let directory = crate::json_string(&cwd.to_string_lossy());
    let working_directory = format!("Current working directory: {directory}.");
    let file_policy = format!(
        "Current DSH file policy: {mode}. Any available operation enforced by the DSH file sandbox may modify files under the session workspace: {directory}. Some platform temporary areas may also be writable.",
        mode = escalation::EFFECTIVE_MODE
    );
    let approval_policy = "Approval prompts are enabled in this session: operations that require approval may ask through the configured answerers; without an available answerer, the request fails closed.";
    let body = [working_directory, file_policy, approval_policy.to_string()].join("\n\n");
    let body = escape_context_body(&body);
    format!(
        "<system-reminder>\nThe following information describes your current session:\n\n{body}\n</system-reminder>"
    )
}

/// dsh's context escaping: a literal closing tag inside the body is escaped
/// by a backslash after the `<` (the regex `/<\/system-reminder\s*>/gi`:
/// case-insensitive, whitespace allowed before the `>`).
fn escape_context_body(body: &str) -> String {
    let mut result = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(open) = rest.find('<') {
        result.push_str(&rest[..open]);
        let after = &rest[open..];
        match closing_tag_len(after) {
            Some(len) => {
                result.push_str("<\\");
                result.push_str(&after[..len]);
                rest = &after[len..];
            }
            None => {
                result.push('<');
                rest = &after[1..];
            }
        }
    }
    result.push_str(rest);
    result
}

/// The length of a case-insensitive `</system-reminder`, optional whitespace,
/// and `>` at the start of `text`, or None when it does not start one.
fn closing_tag_len(text: &str) -> Option<usize> {
    const TAG: &str = "</system-reminder";
    let lower = text.to_ascii_lowercase();
    if !lower.starts_with(TAG) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut end = TAG.len();
    while end < bytes.len() && matches!(bytes[end], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') {
        end += 1;
    }
    if end < bytes.len() && bytes[end] == b'>' {
        Some(end + 1)
    } else {
        None
    }
}

/// The current local time (America/Bogota, UTC-5 all year) as a civil date
/// and clock time.
pub fn bogota_now_civil() -> (i64, u32, u32, u32, u32, u32) {
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before 1970")
        .as_secs() as i64;
    let local = unix - 5 * 3600;
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    (
        year,
        month,
        day,
        (secs / 3600) as u32,
        (secs % 3600 / 60) as u32,
        (secs % 60) as u32,
    )
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (year + i64::from(month <= 2), month, day)
}
