//! Compaction (piece 9) against a scripted model and a scripted summarizer.
//!
//! The five cases the task lists: below the trigger the requests stay
//! byte-identical to a plain run; above it the opening and the retained tail
//! stay byte-identical around one checkpoint; the summary request is the
//! previous request's exact bytes up to the range end plus dsh's instruction;
//! a second compaction still leaves one checkpoint in the final request; and
//! bad summaries are retried before the run continues, with a stop only when
//! the request no longer fits the window.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use dsh_agent::agent_loop::{
    ApprovalAskInfo, ApprovalRecord, Model, RetryRecord, SessionLog, Stop, ToolOutcome, Tools,
    TurnEnd, run_logged, run_logged_compacting,
};
use dsh_agent::compaction::{
    CHECKPOINT_PREAMBLE, COMPACTION_RETRIES, Compactor, CompactNow, CONTEXT_WINDOW, MASK_HEAD_CHARS,
    MASK_MARKER, PRUNE_HEAD_CHARS, PRUNE_MARKER, PRUNE_TAIL_CHARS, PRUNE_THRESHOLD_CHARS, Summarizer,
    SUMMARY_CLOSE_TAG, SUMMARY_MAX_TOKENS, SUMMARY_MIN_ROOM, SUMMARY_OPEN_TAG,
    SUMMARY_RETRY_GROWTH_TOKENS,
    USER_MESSAGES_HEADING, USER_MESSAGES_LIMIT, UserEntry, UserLedger, mask_text, prune_text,
    user_messages_block,
};
use dsh_agent::conversation::Conversation;
use dsh_agent::live::OpeningMessage;
use dsh_agent::{Message, RequestHead, ToolCall};
use dsh_llm::{Block, Turn};
use serde_json::{Value, json};

/// Every request the loop made and every request the summarizer got, in the
/// order they happened: the tests locate the pairs around a compaction by
/// scanning this log instead of hardcoding indices.
#[derive(Clone)]
enum Event {
    Model(String),
    Summary(String),
}

#[derive(Clone)]
struct Events(Arc<Mutex<Vec<Event>>>);

impl Events {
    fn new() -> Self {
        Events(Arc::new(Mutex::new(Vec::new())))
    }
    fn push(&self, event: Event) {
        self.0.lock().expect("events lock").push(event);
    }
    fn snapshot(&self) -> Vec<Event> {
        self.0.lock().expect("events lock").clone()
    }
}

enum Scripted {
    Turn(Turn),
    Error(String),
}

struct ScriptModel {
    script: VecDeque<Scripted>,
    events: Events,
    /// Every request the model received, in order.
    requests: Vec<String>,
}

impl Model for ScriptModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.events.push(Event::Model(request.to_string()));
        self.requests.push(request.to_string());
        match self.script.pop_front() {
            Some(Scripted::Turn(turn)) => Ok(turn),
            Some(Scripted::Error(error)) => Err(error),
            None => panic!("the model script ran out"),
        }
    }
}

/// Records every request; when the script runs out it keeps answering with
/// an empty turn, which the compactor rejects as a bad summary.
struct ScriptSummarizer {
    script: VecDeque<Turn>,
    events: Events,
    /// Every request the summarizer received, in order.
    requests: Vec<String>,
}

impl Summarizer for ScriptSummarizer {
    fn summarize(&mut self, request: &str) -> Result<Turn, String> {
        self.events.push(Event::Summary(request.to_string()));
        self.requests.push(request.to_string());
        Ok(self.script.pop_front().unwrap_or_else(empty_turn))
    }
}

fn empty_turn() -> Turn {
    Turn {
        content: Vec::new(),
        stop_reason: "stop".to_string(),
        usage: usage(0, 0),
    }
}

fn summary_turn(text: &str) -> Turn {
    Turn {
        content: vec![Block::Text(text.to_string())],
        stop_reason: "stop".to_string(),
        usage: usage(0, 0),
    }
}

/// A summary reply cut by the token limit: an incomplete checkpoint — a
/// rejection that ends the attempts at once, because asking again would only
/// produce the same cut reply.
fn length_turn(text: &str) -> Turn {
    Turn {
        content: vec![Block::Text(text.to_string())],
        stop_reason: "length".to_string(),
        usage: usage(0, 0),
    }
}

/// A summary reply that called a tool: not checkpoint text — a rejection,
/// and one that is retried like the other rejections.
fn tool_call_summary_turn() -> Turn {
    Turn {
        content: vec![Block::ToolCall {
            id: "call-summary-tool".to_string(),
            name: "read".to_string(),
            arguments: "{}".to_string(),
        }],
        stop_reason: "toolUse".to_string(),
        usage: usage(0, 0),
    }
}

fn usage(input: i64, output: i64) -> Value {
    json!({
        "inputTokens": input,
        "cacheReadTokens": 0,
        "outputTokens": output,
        "totalTokens": input + output,
    })
}

fn tool_step(step: u32) -> Scripted {
    Scripted::Turn(Turn {
        content: vec![
            Block::Text(format!("working on step {step}")),
            Block::ToolCall {
                id: format!("call-{step}"),
                name: "read".to_string(),
                arguments: "{}".to_string(),
            },
        ],
        stop_reason: "toolUse".to_string(),
        usage: usage(30_000, 0),
    })
}

fn finish_step(text: &str) -> Scripted {
    Scripted::Turn(Turn {
        content: vec![Block::Text(text.to_string())],
        stop_reason: "stop".to_string(),
        usage: usage(30_000, 0),
    })
}

fn error_step(error: &str) -> Scripted {
    Scripted::Error(error.to_string())
}

/// A step with the 80k prompt the window-sandwiching phases need: the
/// estimate only counts what the last response was followed by, so a big
/// prompt plus uneven groups is what pushes one check under the window and
/// the next over it.

/// The server's context-window rejection, in the shape Basalt returns it.
const LENGTH_REJECTION: &str = "HTTP 400: request exceeds the context window: prompt (300000 tokens) leaves no room to answer in the context (131072); requests are never truncated";

/// One tool result is ~4 KB, so two groups after the opening overflow the
/// 17% tail budget of a 12k trigger and leave a non-empty compacted range.
const RESULT_FILLER: usize = 4000;

struct EchoTools {
    calls: Vec<String>,
    /// The filler size per tool call, in order; the default when it runs out.
    filler: VecDeque<usize>,
}

impl Tools for EchoTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        self.calls.push(call.id.clone());
        let filler = self.filler.pop_front().unwrap_or(RESULT_FILLER);
        ToolOutcome {
            content: format!("RESULT-{}-{}", call.id, "x".repeat(filler)),
            is_error: false,
            approvals: Vec::new(),
        }
    }
}

struct CountingLog {
    events: Vec<String>,
}

impl CountingLog {
    fn count(&self, event: &str) -> usize {
        self.events
            .iter()
            .filter(|e| e.starts_with(event))
            .count()
    }
}

impl SessionLog for CountingLog {
    fn turn_start(&mut self, turn: u64) {
        self.events.push(format!("turn/start {turn}"));
    }
    fn user_message(&mut self, _turn: u64, _content: &str, _kind: &str) {
        self.events.push("user/message".to_string());
    }
    fn request_header(&mut self) {
        self.events.push("request/header".to_string());
    }
    fn step_start(&mut self, _turn: u64, _step: u64) {
        self.events.push("step/start".to_string());
    }
    fn assistant_message(&mut self, _turn: u64, _step: u64, _reply: &Turn) {
        self.events.push("assistant/message".to_string());
    }
    fn tool_call(&mut self, _turn: u64, _step: u64, _call: &ToolCall) {
        self.events.push("tool/call".to_string());
    }
    fn tool_result(&mut self, _turn: u64, _step: u64, _call_id: &str, _content: &str, _is_error: bool) {
        self.events.push("tool/result".to_string());
    }
    fn approval_asked(&mut self, _ask: &ApprovalAskInfo) {
        self.events.push("approval/asked".to_string());
    }
    fn approval_decided(&mut self, _record: &ApprovalRecord) {
        self.events.push("approval/decided".to_string());
    }
    fn compaction_start(&mut self, _turn: u64, _compaction_id: &str) {
        self.events.push("compaction/start".to_string());
    }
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
        self.events.push("compaction/summary".to_string());
    }
    fn compaction_end(&mut self, _turn: u64, _compaction_id: &str) {
        self.events.push("compaction/end".to_string());
    }
    fn compaction_end_error(&mut self, _turn: u64, _compaction_id: &str, _error: &str) {
        self.events.push("compaction/end-error".to_string());
    }
    fn compaction_prune(
        &mut self,
        message_index: u64,
        _shadowed_token_count: u64,
        _head_chars: u64,
        _tail_chars: u64,
        mode: &str,
    ) {
        self.events.push(format!("compaction/prune {message_index} {mode}"));
    }
    fn llm_retry(&mut self, _turn: u64, _step: u64, record: &RetryRecord) {
        self.events.push(format!("llm/retry {}", record.retry));
    }
    fn step_end(&mut self, _turn: u64, _step: u64) {
        self.events.push("step/end".to_string());
    }
    fn turn_end(&mut self, _turn: u64, end: TurnEnd) {
        let kind = match end {
            TurnEnd::Completed => "completed",
            TurnEnd::MaxTokens => "max-tokens",
            TurnEnd::StepLimit => "step-limit",
            TurnEnd::Error(_) => "error",
            TurnEnd::Aborted => "aborted",
        };
        self.events.push(format!("turn/end {kind}"));
    }
}

fn head() -> RequestHead {
    RequestHead {
        model: "test-model".to_string(),
        max_completion_tokens: 16384,
        reasoning_effort: "low".to_string(),
    }
}

const OPENING: [&str; 3] = ["TASK-1", "CTX-1", "TIME-1"];

fn opening_messages() -> Vec<OpeningMessage> {
    OPENING
        .iter()
        .map(|text| OpeningMessage {
            text: text.to_string(),
            kind: "user",
        })
        .collect()
}

fn opened_conversation() -> Conversation {
    let mut conversation = Conversation::new(&head());
    for text in OPENING {
        conversation.push(&Message::User(text.to_string()));
    }
    conversation
}

/// The head plus the three opening messages, up to (not including) the tail:
/// the bytes every request must start with, compaction or not.
fn opening_prefix() -> String {
    let mut conversation = opened_conversation();
    let request = conversation.request();
    let tail_at = request
        .find("],\"stream\":true")
        .expect("the request has a tail");
    request[..tail_at].to_string()
}

/// Every tool result in a request keeps its call: each `tool_call_id` has an
/// assistant message earlier in the same request that carries the id.
fn tool_results_keep_their_calls(request: &str) {
    let body: Value = serde_json::from_str(request).expect("the request is valid JSON");
    let messages = body["messages"].as_array().expect("messages");
    let mut calls: Vec<String> = Vec::new();
    for message in messages {
        if message["role"] == "assistant"
            && let Some(list) = message["tool_calls"].as_array()
        {
            for call in list {
                calls.push(call["id"].as_str().expect("call id").to_string());
            }
        }
        if message["role"] == "tool" {
            let id = message["tool_call_id"]
                .as_str()
                .expect("tool_call_id");
            assert!(
                calls.contains(&id.to_string()),
                "tool result {id} lost its call"
            );
        }
    }
}

/// The model request right before the first summary call, and the one right
/// after it: the pair a compaction happened between.
fn around_first_compaction(events: &[Event]) -> (String, String, String) {
    let at = events
        .iter()
        .position(|e| matches!(e, Event::Summary(_)))
        .expect("a summary happened");
    let summary = match &events[at] {
        Event::Summary(request) => request.clone(),
        Event::Model(_) => unreachable!(),
    };
    let before = events[..at]
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::Model(request) => Some(request.clone()),
            Event::Summary(_) => None,
        })
        .expect("a model request before the summary");
    let after = events[at + 1..]
        .iter()
        .find_map(|e| match e {
            Event::Model(request) => Some(request.clone()),
            Event::Summary(_) => None,
        })
        .expect("a model request after the summary");
    (before, summary, after)
}

/// The trigger and the tail budget both scale with the request's token-per-
/// byte ratio, which the basis prices by the request the last response
/// answered — by the rejection, that is the second request, longer than the
/// first. The test measures both requests and one group, and picks a trigger
/// that (a) stays above the third call's estimate, so the rejection happens
/// before any pre-call compaction, and (b) keeps the 17% tail budget under
/// the last group's result, so the rejected request still has a range.
fn measured_compact_at() -> u64 {
    let r1_len = opened_conversation().request().len();
    let (group_bytes, r2_len) = {
        let mut conversation = opened_conversation();
        let r1_len = conversation.request().len();
        conversation.push(&Message::Assistant {
            content: Some("working on step 1".to_string()),
            reasoning_content: String::new(),
            tool_calls: vec![ToolCall {
                id: "call-1".to_string(),
                name: "read".to_string(),
                arguments: "{}".to_string(),
            }],
        });
        conversation.push(&Message::ToolResult {
            content: format!("RESULT-call-1-{}", "x".repeat(RESULT_FILLER)),
            tool_call_id: "call-1".to_string(),
        });
        let before = conversation.request().len();
        (before - r1_len, before)
    };
    let ratio2 = 30_000.0 / r2_len as f64;
    let estimate3 = 30_000.0 + group_bytes as f64 * ratio2;
    let compact_at = (estimate3 * 1.2) as u64;
    assert!(
        compact_at as f64 > estimate3,
        "the trigger must stay above the third call's estimate"
    );
    assert!(
        (0.17 * compact_at as f64) < RESULT_FILLER as f64 * ratio2,
        "the tail budget must stay under the last group's result (ratio {ratio2}, r1 {r1_len}, r2 {r2_len})"
    );
    compact_at
}

/// Case 1: below the trigger, a compacting run is byte-identical to a plain
/// one — same requests, same outcome, no compaction events.
#[test]
fn below_the_trigger_the_requests_are_byte_identical() {
    let events = Events::new();
    let mut plain_conversation = opened_conversation();
    let mut plain_model = ScriptModel {
        script: VecDeque::from([
            tool_step(1),
            tool_step(2),
            tool_step(3),
            finish_step("done"),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut plain_tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
    let mut plain_log = CountingLog { events: Vec::new() };
    let plain = run_logged(
        &mut plain_conversation,
        &mut plain_model,
        &mut plain_tools,
        10,
        &opening_messages(),
        &mut plain_log,
    )
    .expect("the plain loop runs");

    let mut compacting_conversation = opened_conversation();
    let mut compacting_model = ScriptModel {
        script: VecDeque::from([
            tool_step(1),
            tool_step(2),
            tool_step(3),
            finish_step("done"),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut compacting_tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
    let mut compacting_log = CountingLog { events: Vec::new() };
    let mut compactor = Compactor::new(3, u64::MAX);
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("never asked")]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let compacted = run_logged_compacting(
        &mut compacting_conversation,
        &mut compacting_model,
        &mut compacting_tools,
        10,
        1,
        &opening_messages(),
        &mut compacting_log,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the compacting loop runs");

    assert_eq!(plain.stop, Stop::Finished);
    assert_eq!(compacted.stop, plain.stop);
    assert_eq!(compacted.steps, plain.steps);
    assert_eq!(compacted.text, plain.text);
    assert_eq!(
        plain_tools.calls, compacting_tools.calls,
        "the same tool calls ran in the same order"
    );
    let all_events = events.snapshot();
    let model_requests: Vec<&String> = all_events
        .iter()
        .filter_map(|e| match e {
            Event::Model(request) => Some(request),
            Event::Summary(_) => None,
        })
        .collect();
    assert_eq!(model_requests.len(), 8, "four requests from each run");
    for (i, request) in model_requests.iter().enumerate().take(4) {
        assert_eq!(
            *request, &plain_model.requests[i],
            "request {i} of the compacting run differs from the plain one"
        );
    }
    for (i, request) in model_requests.iter().enumerate().skip(4) {
        assert_eq!(
            *request, &compacting_model.requests[i - 4],
            "request {i} of the compacting run differs from the plain one"
        );
    }
    assert!(summarizer.requests.is_empty(), "the summarizer was never asked");
    assert_eq!(compacting_log.count("compaction/"), 0, "no compaction events");
}

/// Case 2: above the trigger, the opening and the retained tail stay
/// byte-identical around exactly one checkpoint, the request is valid JSON,
/// and every tool result keeps its call.
#[test]
fn above_the_trigger_one_checkpoint_sits_between_the_untouched_opening_and_tail() {
    let events = Events::new();
    let mut conversation = opened_conversation();
    let mut model = ScriptModel {
        script: VecDeque::from([
            tool_step(1),
            tool_step(2),
            tool_step(3),
            finish_step("done"),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
    let mut log = CountingLog { events: Vec::new() };
    let mut compactor = Compactor::new(3, 12_000);
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([
            summary_turn("Read the files; two steps are done."),
            summary_turn("Read the files; five steps are done."),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        1,
        &opening_messages(),
        &mut log,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert!(
        log.count("compaction/start") >= 1,
        "at least one compaction happened"
    );

    // The 2026-12-31 fix: the trigger fired before the second call, when
    // the conversation held the opening plus exactly the first group. The
    // tail walk kept the whole group (the 17% tail budget at this ratio
    // leaves no range), so the summary had nothing to shadow: the pre-call
    // check shortened the largest tool result — the first group's, the
    // newest — before the request went out, and the summary spliced the
    // checkpoint at the third call.
    let (loop_before, _summary, after) = around_first_compaction(&events.snapshot());
    assert!(
        loop_before.contains(MASK_MARK),
        "the newest result was masked before the request went out: {loop_before}"
    );
    assert!(
        !loop_before.contains(&"x".repeat(RESULT_FILLER)),
        "the masked result carries none of the filler"
    );

    // The opening is byte-identical: every request starts with the same
    // head plus the three opening messages.
    let opening = opening_prefix();
    assert!(after.starts_with(&opening), "the post-request kept the opening");

    // Exactly one checkpoint sits between the opening and the tail, and the
    // tail's result survived — masked by the shortening, its head whole.
    assert_eq!(
        after.matches(SUMMARY_OPEN_TAG).count(),
        1,
        "exactly one checkpoint sits after the opening"
    );
    assert!(after.contains(SUMMARY_CLOSE_TAG));
    assert!(after.contains(CHECKPOINT_PREAMBLE));
    assert!(after.contains("Read the files; two steps are done."));
    assert!(
        after.contains("RESULT-call-2-"),
        "the retained tail kept the second group's result"
    );

    // The final request: valid JSON, one checkpoint, every tool result keeps
    // its call.
    let final_request = model.requests.last().expect("a final request");
    assert_eq!(
        final_request.matches(SUMMARY_OPEN_TAG).count(),
        1,
        "the final request carries exactly one checkpoint"
    );
    tool_results_keep_their_calls(final_request);
}

/// Case 3: the summary request starts with the exact bytes of the previous
/// request up to the end of the compacted range, then dsh's instruction as
/// the final user message, then the same tail with the summary's token cap.
#[test]
fn the_summary_request_is_the_previous_request_prefix_plus_the_instruction() {
    let events = Events::new();
    let mut conversation = opened_conversation();
    let mut model = ScriptModel {
        script: VecDeque::from([
            tool_step(1),
            tool_step(2),
            tool_step(3),
            finish_step("done"),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    // The results stay under the mask threshold (600 characters), so the
    // pre-call plan is empty. The conversation fits the window, so the
    // summary continues the last routed request: it starts with the previous
    // request's exact bytes up to that request's messages end.
    let mut tools = EchoTools {
        calls: Vec::new(),
        filler: VecDeque::from(vec![500; 8]),
    };
    let mut log = CountingLog { events: Vec::new() };
    let mut compactor = Compactor::new(3, 12_000);
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([
            summary_turn("Read the files; two steps are done."),
            summary_turn("Read the files; five steps are done."),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        1,
        &opening_messages(),
        &mut log,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);

    let (before, summary, _after) = around_first_compaction(&events.snapshot());

    // The conversation fits, so the summary continues the last routed
    // request: it starts with that request's exact bytes up to the end of its
    // messages array. The conversation only grew by appending between the two
    // requests, so that prefix is byte-identical.
    let before_msgs_end = before
        .find("],\"stream\":true")
        .expect("the previous request has a messages array");
    assert!(before_msgs_end > 0, "the opening is before the messages end");
    assert_eq!(
        &summary[..before_msgs_end],
        &before[..before_msgs_end],
        "the summary request starts with the previous request's exact bytes up to its messages end"
    );

    // The tail: the same tools and effort, the summary's token cap instead
    // of the model's (SUMMARY_MAX_TOKENS; equal to the model's cap here, so
    // the replace is the identity), and the request is valid JSON.
    let tail_marker = "],\"stream\":true";
    let before_tail = before
        .rfind(tail_marker)
        .expect("the previous request has a tail");
    let summary_tail = summary.rfind(tail_marker).expect("a tail");
    assert_eq!(
        before[before_tail..].replace(
            &format!("\"max_completion_tokens\":{}", head().max_completion_tokens),
            &format!("\"max_completion_tokens\":{}", SUMMARY_MAX_TOKENS),
        ),
        summary[summary_tail..],
        "the summary request carries the same tail with the summary's cap"
    );
    serde_json::from_str::<Value>(&summary).expect("the summary request is valid JSON");
}

/// The real cause of the 2026-12-21 audit's slow summaries: Qwen4's chat
/// template puts "Reasoning effort is set to X." in the FIRST system message
/// (crates/engine-prompt/src/encoder.rs), so a summary request with a
/// different effort shares no prefix with the session and the provider
/// re-reads the whole conversation. The summary request keeps the session's
/// effort: with the session on "high", the conversation fits, so the summary
/// continues the last routed request — the session's exact bytes up to its
/// messages end, then the instruction as the final user message, then the
/// session's own tail with the summary's token cap.
#[test]
fn the_summary_request_keeps_the_session_effort_so_it_stays_a_prefix() {
    let events = Events::new();
    let high_head = RequestHead {
        model: "test-model".to_string(),
        max_completion_tokens: 16384,
        reasoning_effort: "high".to_string(),
    };
    let mut conversation = Conversation::new(&high_head);
    for text in OPENING {
        conversation.push(&Message::User(text.to_string()));
    }
    let mut model = ScriptModel {
        script: VecDeque::from([
            tool_step(1),
            tool_step(2),
            tool_step(3),
            finish_step("done"),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    // The results stay under the mask threshold (600 characters), so the
    // pre-call plan is empty and the summary request stays a prefix of the
    // session's last one: the masking tests below carry the mask scenarios.
    let mut tools = EchoTools {
        calls: Vec::new(),
        filler: VecDeque::from(vec![500; 8]),
    };
    let mut log = CountingLog { events: Vec::new() };
    let mut compactor = Compactor::new(3, 12_000);
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([
            summary_turn("Read the files; two steps are done."),
            summary_turn("Read the files; five steps are done."),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        1,
        &opening_messages(),
        &mut log,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert!(
        log.count("compaction/start") >= 1,
        "at least one compaction happened"
    );
    assert!(!summarizer.requests.is_empty(), "the summarizer was asked");

    // With the session on "high", the summary request is a genuine prefix of
    // the last session request: the session's exact bytes up to the end of its
    // messages array (the conversation only grew by appending), then the
    // instruction.
    let (last_request, summary, _after) = around_first_compaction(&events.snapshot());
    let last_msgs_end = last_request
        .find("],\"stream\":true")
        .expect("the last session request has a messages array");
    assert!(
        summary.starts_with(&last_request[..last_msgs_end]),
        "the summary request starts with the last session request's exact bytes up to its messages end"
    );
    // The effort lives in the request (Qwen4 renders it into the first
    // system message): the summary request must carry the session's, or it
    // shares no prefix with the session at all.
    assert!(
        summary.contains("\"reasoning_effort\":\"high\""),
        "the summary request keeps the session's effort"
    );
    // The summary's tail is the session's own tail: same effort, and the
    // summary's cap (SUMMARY_MAX_TOKENS) equals the session's cap here, so
    // the bytes are identical end to end.
    let tail_marker = "],\"stream\":true";
    let last_tail = &last_request[last_request.rfind(tail_marker).expect("the tail")..];
    let summary_tail = &summary[summary.rfind(tail_marker).expect("the tail")..];
    assert_eq!(
        summary_tail, last_tail,
        "the summary's tail is byte-identical to the last session request's tail"
    );
    // A resumed session — a fresh conversation from the same head — gives
    // byte-identical request tails, so the cache survives a resume too.
    let after = conversation.request();
    assert!(
        after.contains("\"reasoning_effort\":\"high\""),
        "the session's own requests keep the session's effort after the compaction"
    );
    let mut resumed = Conversation::new(&high_head);
    let resumed_request = resumed.request();
    let after_tail = &after[after.rfind(tail_marker).expect("the tail")..];
    let resumed_tail =
        &resumed_request[resumed_request.rfind(tail_marker).expect("the tail")..];
    assert_eq!(
        resumed_tail, after_tail,
        "a resumed session's request tail is byte-identical to the session's own"
    );
}

/// Case 4: a second compaction still leaves one checkpoint in the final
/// request — the later checkpoints shadow the earlier ones.
#[test]
fn a_second_compaction_still_leaves_one_checkpoint() {
    let events = Events::new();
    let mut conversation = opened_conversation();
    let mut script = VecDeque::new();
    for step in 1..=6 {
        script.push_back(tool_step(step));
    }
    script.push_back(finish_step("done"));
    let mut model = ScriptModel {
        script,
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
    let mut log = CountingLog { events: Vec::new() };
    let mut compactor = Compactor::new(3, 12_000);
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from(
            (0..8)
                .map(|i| summary_turn(&format!("checkpoint {i}")))
                .collect::<Vec<Turn>>(),
        ),
        events: events.clone(),
        requests: Vec::new(),
    };
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        20,
        1,
        &opening_messages(),
        &mut log,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert!(
        log.count("compaction/start") >= 2,
        "at least two compactions happened: {}",
        log.count("compaction/start")
    );
    assert_eq!(
        log.count("compaction/summary"),
        log.count("compaction/start"),
        "every transaction closed with a summary"
    );

    let final_request = model.requests.last().expect("a final request");
    assert_eq!(
        final_request.matches(SUMMARY_OPEN_TAG).count(),
        1,
        "the final request carries exactly one checkpoint"
    );
    tool_results_keep_their_calls(final_request);
}

/// Case 5: bad summaries are retried, then the run continues; the loop only
/// stops with an error when the request no longer fits the window. The last
/// phase is requirement 7: a server length rejection compacts once, retries
/// once, and the retry carries the checkpoint.
#[test]
fn bad_summaries_are_retried_then_continue_and_only_an_unfittable_request_stops() {
    // Phase A: the first two summaries are empty, the third lands. The run
    // completes, the summarizer was asked exactly three times for the one
    // compaction, and the final request carries one checkpoint.
    {
        let events = Events::new();
        let mut conversation = opened_conversation();
        let mut model = ScriptModel {
            script: VecDeque::from([tool_step(1), tool_step(2), finish_step("done")]),
            events: events.clone(),
            requests: Vec::new(),
        };
        let mut tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
        let mut log = CountingLog { events: Vec::new() };
        let mut compactor = Compactor::new(3, 12_000);
        let mut summarizer = ScriptSummarizer {
            script: VecDeque::from([
                empty_turn(),
                empty_turn(),
                summary_turn("Read the files; two steps are done."),
            ]),
            events: events.clone(),
            requests: Vec::new(),
        };
        let outcome = run_logged_compacting(
            &mut conversation,
            &mut model,
            &mut tools,
            10,
            1,
            &opening_messages(),
            &mut log,
            None,
            &mut compactor,
            &mut summarizer,
        )
        .expect("the loop runs");
        assert_eq!(outcome.stop, Stop::Finished);
        assert_eq!(
            summarizer.requests.len(),
            3,
            "two rejected summaries, then the one that landed"
        );
        assert_eq!(log.count("compaction/start"), 1);
        assert_eq!(log.count("compaction/summary"), 1);
        assert_eq!(log.count("compaction/end"), 1);
        assert_eq!(log.count("compaction/end-error"), 0);
        let final_request = model.requests.last().expect("a final request");
        assert_eq!(final_request.matches(SUMMARY_OPEN_TAG).count(), 1);
        tool_results_keep_their_calls(final_request);
    }

    // Phase B: the prompt alone is over the window (the usage prices it at
    // 200k) and the only result sits under the mask threshold, so neither
    // the model-free pass nor the 2026-12-31 shortening has anything to
    // trim, and at this ratio the tail holds the whole group: the summary
    // has no range, and the loop stops with a clear error. (Before the
    // shortening, an 8k result over an 80k prompt stopped here too; the
    // shortening now masks that result and the request fits — the stop is
    // for what no result can fix.)
    {
        let events = Events::new();
        let mut conversation = opened_conversation();
        let mut model = ScriptModel {
            script: VecDeque::from([Scripted::Turn(Turn {
                content: vec![
                    Block::Text("working on step 1".to_string()),
                    Block::ToolCall {
                        id: "call-1".to_string(),
                        name: "read".to_string(),
                        arguments: "{}".to_string(),
                    },
                ],
                stop_reason: "toolUse".to_string(),
                usage: usage(200_000, 0),
            })]),
            events: events.clone(),
            requests: Vec::new(),
        };
        let mut tools = EchoTools {
            calls: Vec::new(),
            filler: VecDeque::from([500]),
        };
        let mut log = CountingLog { events: Vec::new() };
        let mut compactor = Compactor::new(3, 12_000);
        let mut summarizer = ScriptSummarizer {
            script: VecDeque::new(),
            events: events.clone(),
            requests: Vec::new(),
        };
        let error = run_logged_compacting(
            &mut conversation,
            &mut model,
            &mut tools,
            10,
            1,
            &opening_messages(),
            &mut log,
            None,
            &mut compactor,
            &mut summarizer,
        )
        .expect_err("the loop stops once the request does not fit");
        assert!(
            error.contains("context window"),
            "the stop names the window: {error}"
        );
        assert_eq!(
            summarizer.requests.len(),
            0,
            "the tail held the whole group: no summary ran"
        );
        assert_eq!(log.count("compaction/start"), 0);
        assert_eq!(log.count("compaction/end-error"), 0);
        assert_eq!(log.count("compaction/summary"), 0);
        assert_eq!(
            model.requests.len(),
            1,
            "it stopped before the second call"
        );
        assert!(
            model
                .requests
                .iter()
                .all(|request| !request.contains(SUMMARY_OPEN_TAG)),
            "no checkpoint ever landed"
        );
    }

    // Phase C: the same bad summaries, but the request still fits the
    // window. The run continues and finishes without any checkpoint — one
    // failed transaction, the 2026-12-31 shortening trims the newest
    // result, then the wait holds the steps that follow it (the
    // conversation never grows by the retry wait before the run ends).
    {
        let events = Events::new();
        let mut conversation = opened_conversation();
        let mut model = ScriptModel {
            script: VecDeque::from([
                tool_step(1),
                tool_step(2),
                tool_step(3),
                finish_step("done"),
            ]),
            events: events.clone(),
            requests: Vec::new(),
        };
        let mut tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
        let mut log = CountingLog { events: Vec::new() };
        let mut compactor = Compactor::new(3, 12_000);
        let mut summarizer = ScriptSummarizer {
            script: VecDeque::new(),
            events: events.clone(),
            requests: Vec::new(),
        };
        let outcome = run_logged_compacting(
            &mut conversation,
            &mut model,
            &mut tools,
            10,
            1,
            &opening_messages(),
            &mut log,
            None,
            &mut compactor,
            &mut summarizer,
        )
        .expect("the loop continues without compacting");
        assert_eq!(outcome.stop, Stop::Finished);
        assert_eq!(
            summarizer.requests.len(),
            3,
            "one failed transaction; the wait holds the steps after it"
        );
        assert_eq!(log.count("compaction/end-error"), 1);
        assert_eq!(log.count("compaction/summary"), 0);
        assert!(
            model
                .requests
                .iter()
                .all(|request| !request.contains(SUMMARY_OPEN_TAG)),
            "the run finished without compacting"
        );
    }

    // Phase D (requirement 7): the server rejects a request for length. The
    // loop compacts once, retries once, and the retry carries the
    // checkpoint; the rejected request never did.
    {
        let events = Events::new();
        let compact_at = measured_compact_at();
        let mut conversation = opened_conversation();
        let mut model = ScriptModel {
            script: VecDeque::from([
                tool_step(1),
                tool_step(2),
                error_step(LENGTH_REJECTION),
                tool_step(3),
                finish_step("done"),
            ]),
            events: events.clone(),
            requests: Vec::new(),
        };
        let mut tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
        let mut log = CountingLog { events: Vec::new() };
        let mut compactor = Compactor::new(3, compact_at);
        let mut summarizer = ScriptSummarizer {
            script: VecDeque::from([summary_turn("Read the files; two steps are done.")]),
            events: events.clone(),
            requests: Vec::new(),
        };
        let outcome = run_logged_compacting(
            &mut conversation,
            &mut model,
            &mut tools,
            20,
            1,
            &opening_messages(),
            &mut log,
            None,
            &mut compactor,
            &mut summarizer,
        )
        .expect("the retried request runs");
        assert_eq!(outcome.stop, Stop::Finished);
        assert_eq!(
            model.requests.len(),
            5,
            "four scripted steps plus the retry of the rejected one"
        );
        assert_eq!(summarizer.requests.len(), 1, "compaction ran once");
        assert_eq!(log.count("compaction/start"), 1);
        assert_eq!(log.count("compaction/end"), 1);
        assert_eq!(log.count("compaction/end-error"), 0);
        assert!(
            !model.requests[2].contains(SUMMARY_OPEN_TAG),
            "the rejected request had no checkpoint"
        );
        assert!(
            model.requests[3].contains(SUMMARY_OPEN_TAG),
            "the retry carries the checkpoint"
        );
        let final_request = model.requests.last().expect("a final request");
        assert_eq!(final_request.matches(SUMMARY_OPEN_TAG).count(), 1);
        tool_results_keep_their_calls(final_request);
    }
}

/// The piece: the stop cuts the automatic summary, and a summary cut by the
/// token limit is not asked for again — the attempts end at once with the
/// rejection, and the run continues (the request still fits the window). The
/// second script entry would land if the loop asked again; it must stay
/// untouched.
#[test]
fn a_summary_cut_by_the_token_limit_is_asked_once() {
    let events = Events::new();
    let mut conversation = opened_conversation();
    let mut model = ScriptModel {
        script: VecDeque::from([tool_step(1), tool_step(2), finish_step("done")]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
    let mut log = CountingLog { events: Vec::new() };
    let mut compactor = Compactor::new(3, 12_000);
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([
            length_turn("A summary cut mid-sentence"),
            summary_turn("Read the files; two steps are done."),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        1,
        &opening_messages(),
        &mut log,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!(
        summarizer.requests.len(),
        1,
        "the length reply ends the attempts: no second ask"
    );
    assert_eq!(log.count("compaction/start"), 1);
    assert_eq!(log.count("compaction/summary"), 0);
    assert_eq!(log.count("compaction/end-error"), 1);
    // The transaction failed: no checkpoint in the final request, and the
    // run continued with the conversation as it was.
    let final_request = model.requests.last().expect("a final request");
    assert!(!final_request.contains(SUMMARY_OPEN_TAG));
}

/// The other rejections keep their retries: a summary that called a tool is
/// asked for again, and the second summary lands.
#[test]
fn a_summary_that_called_a_tool_is_still_retried() {
    let events = Events::new();
    let mut conversation = opened_conversation();
    let mut model = ScriptModel {
        script: VecDeque::from([tool_step(1), tool_step(2), finish_step("done")]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
    let mut log = CountingLog { events: Vec::new() };
    let mut compactor = Compactor::new(3, 12_000);
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([
            tool_call_summary_turn(),
            summary_turn("Read the files; two steps are done."),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        1,
        &opening_messages(),
        &mut log,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!(
        summarizer.requests.len(),
        2,
        "the tool-call summary is retried once, then the good one lands"
    );
    assert_eq!(log.count("compaction/start"), 1);
    assert_eq!(log.count("compaction/summary"), 1);
    assert_eq!(log.count("compaction/end-error"), 0);
    let final_request = model.requests.last().expect("a final request");
    assert_eq!(final_request.matches(SUMMARY_OPEN_TAG).count(), 1);
    tool_results_keep_their_calls(final_request);
}

// ---------------------------------------------------------------------------
// Piece 9b: the ledger of user-typed messages and the checkpoint's
// verbatim user-messages block.

/// A tool step whose usage prices the estimate: `input` tokens for the
/// request the step answers. The estimate right after one such response is
/// `input` plus a positive amount, so with `input` at the trigger the next
/// pre-call check is over it whatever the request's byte size; with a tiny
/// `input` the estimate stays far below and no compaction can fire.
fn priced_tool_step(step: u32, input: i64) -> Scripted {
    Scripted::Turn(Turn {
        content: vec![
            Block::Text(format!("working on step {step}")),
            Block::ToolCall {
                id: format!("call-{step}"),
                name: "read".to_string(),
                arguments: "{}".to_string(),
            },
        ],
        stop_reason: "toolUse".to_string(),
        usage: usage(input, 0),
    })
}

/// A turn-1 opening with the production kinds: the task is the user's, the
/// injected openings are not, so only the task enters the ledger.
fn typed_opening(task: &str) -> Vec<OpeningMessage> {
    vec![
        OpeningMessage {
            text: task.to_string(),
            kind: "user",
        },
        OpeningMessage {
            text: "runtime context".to_string(),
            kind: "runtime-context",
        },
        OpeningMessage {
            text: "time context".to_string(),
            kind: "time-context",
        },
    ]
}

fn push_opening(conversation: &mut Conversation, opening: &[OpeningMessage]) {
    for message in opening {
        conversation.push(&Message::User(message.text.clone()));
    }
}

fn summarizer_with_checkpoints() -> ScriptSummarizer {
    ScriptSummarizer {
        script: VecDeque::from(
            (0..8)
                .map(|i| summary_turn(&format!("checkpoint {i}")))
                .collect::<Vec<Turn>>(),
        ),
        events: Events::new(),
        requests: Vec::new(),
    }
}

/// The block region of a request: from the heading on. The checkpoint is
/// the only place the heading appears, and the tail holds only tool text,
/// so everything from the heading to the request's end is the block.
fn block_region(request: &str) -> &str {
    let at = request
        .find(USER_MESSAGES_HEADING)
        .unwrap_or_else(|| panic!("the request carries no user-messages block"));
    &request[at..]
}

#[test]
fn the_block_is_numbered_turn_stamped_and_verbatim() {
    let entries = vec![
        UserEntry {
            turn: 1,
            text: "do the thing".to_string(),
        },
        UserEntry {
            turn: 2,
            text: "now the second thing".to_string(),
        },
    ];
    assert_eq!(
        user_messages_block(&entries),
        format!(
            "{USER_MESSAGES_HEADING}\n\n1. (turn 1) do the thing\n\n2. (turn 2) now the second thing"
        ),
        "the block is the heading plus numbered, turn-stamped entries"
    );
    assert!(user_messages_block(&[]).is_empty(), "no entries, no block");
}

#[test]
fn the_block_limit_cuts_the_oldest_messages_and_keeps_every_entry() {
    // Ten long entries (2908 characters each) plus ten short ones: the
    // whole block stands over the 24,000-character limit, and the oldest
    // entries are the ones cut — to their first and last 500 characters
    // with a cut mark between them. No entry is ever dropped.
    let mut entries = Vec::new();
    for i in 1..=10 {
        entries.push(UserEntry {
            turn: i,
            text: format!("H{i:02}-{}-T{i:02}", "L".repeat(2900)),
        });
    }
    for i in 1..=10 {
        entries.push(UserEntry {
            turn: 100 + i,
            text: format!("short prompt {i}"),
        });
    }
    let block = user_messages_block(&entries);
    assert!(
        block.chars().count() <= USER_MESSAGES_LIMIT,
        "the block respects the character limit: {} > {USER_MESSAGES_LIMIT}",
        block.chars().count()
    );
    // Every entry is still in the block: none dropped.
    for n in 1..=20 {
        assert!(
            block.contains(&format!("{n}. (turn ")),
            "entry {n} is in the block"
        );
    }
    // Intact entries carry their full text; cut ones carry their first and
    // last 500 characters around a cut mark, and the marks count.
    let mut cuts = 0;
    for entry in &entries {
        if block.contains(&entry.text) {
            continue;
        }
        cuts += 1;
        let chars: Vec<char> = entry.text.chars().collect();
        let head: String = chars[..500].iter().collect();
        let tail: String = chars[chars.len() - 500..].iter().collect();
        assert!(block.contains(&head), "a cut entry keeps its first 500 characters");
        assert!(block.contains(&tail), "a cut entry keeps its last 500 characters");
    }
    assert!(cuts >= 1, "the over-limit block cuts at least one entry");
    assert_eq!(
        block.matches("[... ").count(),
        cuts,
        "every cut carries exactly one cut mark"
    );
    assert_eq!(
        block.matches(" characters cut ...]").count(),
        cuts,
        "the cut marks close"
    );
    // The newest stay whole: the last entry is intact, and the cuts land
    // on the oldest end — the first short prompt is untouched.
    assert!(block.contains(entries[19].text.as_str()), "the newest entry is whole");
    assert!(
        block.contains("short prompt 1"),
        "the cuts land on the oldest long entries, not on the short ones"
    );
}

#[test]
fn short_entries_are_never_cut_even_over_the_limit() {
    // Entries of exactly the two kept parts' length are never cut: the
    // limit may stand when only such entries remain — the block is never
    // shortened by dropping a message.
    let entries: Vec<UserEntry> = (0..25)
        .map(|i| UserEntry {
            turn: i as u64 + 1,
            text: "m".repeat(1000),
        })
        .collect();
    let block = user_messages_block(&entries);
    assert!(
        !block.contains("[... "),
        "a 1000-character entry is never cut"
    );
    let region = &block[USER_MESSAGES_HEADING.len()..];
    assert_eq!(
        region.matches('m').count(),
        25 * 1000,
        "every character of every entry survives"
    );
}

#[test]
fn a_single_message_run_adds_no_block() {
    // exec runs one user message: the task. The ledger holds one entry,
    // which the block skips as the protected first message, so even a run
    // that compacts never grows a block.
    let events = Events::new();
    let mut conversation = Conversation::new(&head());
    let opening = typed_opening("ZEBRA-TASK-ONE");
    push_opening(&mut conversation, &opening);
    let mut ledger = UserLedger::new();
    let mut model = ScriptModel {
        script: VecDeque::from(vec![
            priced_tool_step(1, 12_000),
            priced_tool_step(2, 12_000),
            finish_step("done"),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools = EchoTools {
        calls: Vec::new(),
        filler: VecDeque::new(),
    };
    let mut log = CountingLog { events: Vec::new() };
    let mut compactor = Compactor::new(3, 12_000);
    let mut summarizer = summarizer_with_checkpoints();
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        1,
        &opening,
        &mut log,
        Some(&mut ledger),
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!(ledger.entries().len(), 1, "only the task entered the ledger");
    assert!(
        log.count("compaction/start") >= 1,
        "the run compacted: {}",
        log.count("compaction/start")
    );
    for request in &model.requests {
        assert!(
            !request.contains(USER_MESSAGES_HEADING),
            "a single-message run never carries a user-messages block"
        );
    }
}

#[test]
fn the_checkpoint_carries_the_verbatim_block_of_later_prompts() {
    // Two prompts: the task opens turn 1 (no compaction there), a second
    // prompt opens turn 2, which crosses the trigger. The checkpoint's
    // block holds the second prompt verbatim, stamped with its turn — and
    // not the task, which the conversation keeps as the protected first
    // message.
    let events = Events::new();
    let mut conversation = Conversation::new(&head());
    let opening_one = typed_opening("ZEBRA-TASK-ONE");
    push_opening(&mut conversation, &opening_one);
    let mut ledger = UserLedger::new();
    let mut log = CountingLog { events: Vec::new() };
    let mut summarizer = summarizer_with_checkpoints();

    // Turn 1: one cheap step and the answer — far below the trigger.
    let mut model_one = ScriptModel {
        script: VecDeque::from(vec![priced_tool_step(1, 1), finish_step("turn one done")]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools_one = EchoTools {
        calls: Vec::new(),
        filler: VecDeque::new(),
    };
    let mut compactor_one = Compactor::new(3, 12_000);
    run_logged_compacting(
        &mut conversation,
        &mut model_one,
        &mut tools_one,
        10,
        1,
        &opening_one,
        &mut log,
        Some(&mut ledger),
        &mut compactor_one,
        &mut summarizer,
    )
    .expect("turn one runs");
    assert_eq!(
        ledger.entries().len(),
        1,
        "only the task entered the ledger: {:?}",
        ledger.entries()
    );
    assert_eq!(
        log.count("compaction/start"),
        0,
        "turn one stayed below the trigger"
    );

    // Turn 2: the second prompt, then steps priced at the trigger — the
    // next pre-call check is over it, and the compaction lands.
    let prompt_two = "ZEBRA-PROMPT-BETA";
    conversation.push(&Message::User(prompt_two.to_string()));
    let opening_two = vec![OpeningMessage {
        text: prompt_two.to_string(),
        kind: "user",
    }];
    let mut model_two = ScriptModel {
        script: VecDeque::from(vec![
            priced_tool_step(2, 12_000),
            priced_tool_step(3, 12_000),
            finish_step("turn two done"),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools_two = EchoTools {
        calls: Vec::new(),
        filler: VecDeque::new(),
    };
    let mut compactor_two = Compactor::new(1, 12_000);
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model_two,
        &mut tools_two,
        10,
        2,
        &opening_two,
        &mut log,
        Some(&mut ledger),
        &mut compactor_two,
        &mut summarizer,
    )
    .expect("turn two runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!(ledger.entries().len(), 2, "the second prompt entered the ledger");
    assert!(
        log.count("compaction/start") >= 1,
        "turn two compacted: {}",
        log.count("compaction/start")
    );

    let final_request = model_two.requests.last().expect("a final request");
    let region = block_region(final_request);
    assert!(
        region.contains(&format!("1. (turn 2) {prompt_two}")),
        "the block holds the second prompt verbatim, stamped with its turn: {region}"
    );
    assert!(
        !region.contains("ZEBRA-TASK-ONE"),
        "the block skips the task, which the conversation keeps"
    );
    assert!(
        final_request.contains(CHECKPOINT_PREAMBLE),
        "the checkpoint still carries its summary"
    );
}

#[test]
fn two_compactions_keep_every_user_message_exactly_once() {
    // Three prompts, at least two compactions: every user message appears
    // exactly once in the final request — the task as the protected first
    // message, the shadowed prompts once each in the last checkpoint's
    // block. Nothing is duplicated, nothing is missing.
    let events = Events::new();
    let mut conversation = Conversation::new(&head());
    let opening_one = typed_opening("ZEBRA-TASK-ONE");
    push_opening(&mut conversation, &opening_one);
    let mut ledger = UserLedger::new();
    let mut log = CountingLog { events: Vec::new() };
    let mut summarizer = summarizer_with_checkpoints();

    // Turn 1: cheap, no compaction.
    let mut model_one = ScriptModel {
        script: VecDeque::from(vec![priced_tool_step(1, 1), finish_step("turn one done")]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools_one = EchoTools {
        calls: Vec::new(),
        filler: VecDeque::new(),
    };
    let mut compactor_one = Compactor::new(3, 12_000);
    run_logged_compacting(
        &mut conversation,
        &mut model_one,
        &mut tools_one,
        10,
        1,
        &opening_one,
        &mut log,
        Some(&mut ledger),
        &mut compactor_one,
        &mut summarizer,
    )
    .expect("turn one runs");
    assert_eq!(log.count("compaction/start"), 0, "turn one did not compact");

    // Turn 2: the second prompt, priced steps, a compaction.
    let prompt_two = "ZEBRA-PROMPT-BETA";
    conversation.push(&Message::User(prompt_two.to_string()));
    let opening_two = vec![OpeningMessage {
        text: prompt_two.to_string(),
        kind: "user",
    }];
    let mut model_two = ScriptModel {
        script: VecDeque::from(vec![
            priced_tool_step(2, 12_000),
            priced_tool_step(3, 12_000),
            finish_step("turn two done"),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools_two = EchoTools {
        calls: Vec::new(),
        filler: VecDeque::new(),
    };
    let mut compactor_two = Compactor::new(1, 12_000);
    run_logged_compacting(
        &mut conversation,
        &mut model_two,
        &mut tools_two,
        10,
        2,
        &opening_two,
        &mut log,
        Some(&mut ledger),
        &mut compactor_two,
        &mut summarizer,
    )
    .expect("turn two runs");

    // Turn 3: the third prompt, priced steps, another compaction.
    let prompt_three = "ZEBRA-PROMPT-GAMMA";
    conversation.push(&Message::User(prompt_three.to_string()));
    let opening_three = vec![OpeningMessage {
        text: prompt_three.to_string(),
        kind: "user",
    }];
    let mut model_three = ScriptModel {
        script: VecDeque::from(vec![
            priced_tool_step(3, 12_000),
            priced_tool_step(4, 12_000),
            finish_step("turn three done"),
        ]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools_three = EchoTools {
        calls: Vec::new(),
        filler: VecDeque::new(),
    };
    let mut compactor_three = Compactor::new(1, 12_000);
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model_three,
        &mut tools_three,
        10,
        3,
        &opening_three,
        &mut log,
        Some(&mut ledger),
        &mut compactor_three,
        &mut summarizer,
    )
    .expect("turn three runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!(ledger.entries().len(), 3);
    assert!(
        log.count("compaction/start") >= 2,
        "at least two compactions happened: {}",
        log.count("compaction/start")
    );

    let final_request = model_three.requests.last().expect("a final request");
    assert_eq!(
        final_request.matches(SUMMARY_OPEN_TAG).count(),
        1,
        "the final request carries exactly one checkpoint"
    );
    assert_eq!(
        final_request.matches("ZEBRA-TASK-ONE").count(),
        1,
        "the task appears exactly once"
    );
    assert_eq!(
        final_request.matches(prompt_two).count(),
        1,
        "the second prompt appears exactly once across both checkpoints"
    );
    assert_eq!(
        final_request.matches(prompt_three).count(),
        1,
        "the third prompt appears exactly once"
    );
    let region = block_region(final_request);
    assert!(
        region.contains(&format!("1. (turn 2) {prompt_two}"))
            && region.contains(&format!("2. (turn 3) {prompt_three}")),
        "the last checkpoint's block holds both later prompts, in order: {region}"
    );
}

// ---------------------------------------------------------------------------
// Piece 9c: pruning long tool results before summarizing. The pre-call check
// prices the model-free prune plan first: when the pruned conversation alone
// lands at or below 80% of the trigger the plan lands and no summary is
// asked for; otherwise the plan lands anyway and the summary runs on what
// remains.
// ---------------------------------------------------------------------------

/// The marker as it lands in a request: the conversation text is JSON and
/// the marker's newlines are escaped there, so tests search the bracketed
/// core.
const PRUNE_MARK: &str = "[... tool result middle pruned ...]";
/// The mask marker's bracketed core, as [`PRUNE_MARK`] is the prune's.
const MASK_MARK: &str =
    "[... output masked to save context; run the command again or read the file if you need it]";

/// The piece 9c scenario: the opening, two tool-call/result groups with big
/// results, and the user message closing the priced request; the basis
/// prices that request with 3000 prompt tokens and the next user message is
/// what the estimate counts. `pick` chooses the trigger from the measured
/// estimate and the savings the first big result alone would give. Returns
/// the conversation, the compactor, the estimate and the savings.
fn prune_scenario(
    pick: impl Fn(f64, f64) -> f64,
    big_chars: usize,
    prompt_tokens: i64,
) -> (Conversation, Compactor, f64, f64) {
    let mut conversation = opened_conversation();
    conversation.push(&Message::Assistant {
        content: Some("working on 1".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-1".to_string(),
            name: "read".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    let before_r1 = conversation.request().len();
    conversation.push(&Message::ToolResult {
        content: "x".repeat(big_chars),
        tool_call_id: "call-1".to_string(),
    });
    let r1_bytes = conversation.request().len() - before_r1;
    conversation.push(&Message::Assistant {
        content: Some("working on 2".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-2".to_string(),
            name: "read".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    conversation.push(&Message::ToolResult {
        content: "y".repeat(big_chars),
        tool_call_id: "call-2".to_string(),
    });
    conversation.push(&Message::User("both read".to_string()));

    // Price the request the way the loop does after the response.
    let bytes = conversation.request().len();
    let messages_end = conversation.messages_end();
    conversation.push(&Message::User("next".to_string()));

    // The savings the first big result alone would give: its message bytes
    // minus the pruned message's bytes, at the request's tokens-per-byte
    // ratio — the same price `prune_savings` computes.
    let pruned = Message::ToolResult {
        content: prune_text(&"x".repeat(big_chars), PRUNE_HEAD_CHARS, PRUNE_TAIL_CHARS),
        tool_call_id: "call-1".to_string(),
    };
    let mut scratch = opened_conversation();
    let before_pruned = scratch.request().len();
    scratch.push(&pruned);
    let pruned_bytes = scratch.request().len() - before_pruned;
    let ratio = prompt_tokens as f64 / bytes as f64;
    let savings = (r1_bytes - pruned_bytes) as f64 * ratio;

    // The estimate of the next call, from a provisional compactor with the
    // same basis, before the trigger is chosen.
    let provisional = {
        let mut c = Compactor::new(3, 1);
        c.on_response(bytes, messages_end, &usage(prompt_tokens, 5));
        c
    };
    let estimate = provisional
        .estimate(&conversation)
        .expect("the basis prices the estimate");
    let compact_at = pick(estimate, savings) as u64;
    let mut compactor = Compactor::new(3, compact_at);
    compactor.on_response(bytes, messages_end, &usage(prompt_tokens, 5));
    (conversation, compactor, estimate, savings)
}

// ---------------------------------------------------------------------------
// The mask follow-up (arXiv 2508.21433 — observation masking matches LLM
// summarization at about half the cost): the same pre-call pass also masks
// the tool results between the opening and the tail that are over
// MASK_THRESHOLD_CHARS characters but not over the prune threshold — the
// first MASK_HEAD_CHARS of each, then MASK_MARKER. The plan is priced like
// the prune's: when it alone lands the estimate at or below 80% of the
// trigger no summary is asked for; otherwise it lands anyway and the summary
// runs on what remains.
// ---------------------------------------------------------------------------

/// The mask scenario: the same shape as [`prune_scenario`], but the savings
/// price the mask replacement ([`mask_text`] at [`MASK_HEAD_CHARS`]) instead
/// of the prune's, and `big_chars` must sit between the two thresholds for
/// the plan to mask rather than prune.
fn mask_scenario(
    pick: impl Fn(f64, f64) -> f64,
    big_chars: usize,
    prompt_tokens: i64,
) -> (Conversation, Compactor, f64, f64) {
    let mut conversation = opened_conversation();
    conversation.push(&Message::Assistant {
        content: Some("working on 1".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-1".to_string(),
            name: "read".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    let before_r1 = conversation.request().len();
    conversation.push(&Message::ToolResult {
        content: "x".repeat(big_chars),
        tool_call_id: "call-1".to_string(),
    });
    let r1_bytes = conversation.request().len() - before_r1;
    conversation.push(&Message::Assistant {
        content: Some("working on 2".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-2".to_string(),
            name: "read".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    conversation.push(&Message::ToolResult {
        content: "y".repeat(big_chars),
        tool_call_id: "call-2".to_string(),
    });
    conversation.push(&Message::User("both read".to_string()));

    // Price the request the way the loop does after the response.
    let bytes = conversation.request().len();
    let messages_end = conversation.messages_end();
    conversation.push(&Message::User("next".to_string()));

    // The savings the first big result alone would give under the mask: its
    // message bytes minus the masked message's bytes, at the request's
    // tokens-per-byte ratio — the same price `prune_savings` computes.
    let masked = Message::ToolResult {
        content: mask_text(&"x".repeat(big_chars), MASK_HEAD_CHARS),
        tool_call_id: "call-1".to_string(),
    };
    let mut scratch = opened_conversation();
    let before_masked = scratch.request().len();
    scratch.push(&masked);
    let masked_bytes = scratch.request().len() - before_masked;
    let ratio = prompt_tokens as f64 / bytes as f64;
    let savings = (r1_bytes - masked_bytes) as f64 * ratio;

    // The estimate of the next call, from a provisional compactor with the
    // same basis, before the trigger is chosen.
    let provisional = {
        let mut c = Compactor::new(3, 1);
        c.on_response(bytes, messages_end, &usage(prompt_tokens, 5));
        c
    };
    let estimate = provisional
        .estimate(&conversation)
        .expect("the basis prices the estimate");
    let compact_at = pick(estimate, savings) as u64;
    let mut compactor = Compactor::new(3, compact_at);
    compactor.on_response(bytes, messages_end, &usage(prompt_tokens, 5));
    (conversation, compactor, estimate, savings)
}

/// The pruned conversation alone lands under 80% of the trigger: the plan
/// lands, no summary is asked for, and the tail's big result survives whole.
#[test]
fn prune_alone_lands_under_eighty_percent_without_a_summary() {
    let (mut conversation, mut compactor, estimate, savings) =
        prune_scenario(|est, sav| ((est - sav) / 0.8 + est) / 2.0, 43_000, 3000);
    assert!(
        estimate > (estimate - savings) / 0.8,
        "the prune window must be non-empty (estimate {estimate}, savings {savings})"
    );
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::new(),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    let before = conversation.request().to_string();
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the pruned conversation lands under 80% of the trigger");
    assert_eq!(
        log.count("compaction/prune"),
        1,
        "one result pruned: {:?}",
        log.events
    );
    assert_eq!(
        log.count("compaction/start"),
        0,
        "no compaction transaction ran: {:?}",
        log.events
    );
    assert!(
        summarizer.requests.is_empty(),
        "the summary was not asked for"
    );
    let request = conversation.request();
    assert!(
        request.contains(PRUNE_MARK),
        "the pruned result carries the marker"
    );
    assert!(
        request.contains(&"x".repeat(PRUNE_HEAD_CHARS)),
        "the pruned head survived"
    );
    assert!(
        !request.contains(&"x".repeat(43_000)),
        "the pruned middle is gone"
    );
    assert!(
        request.contains(&"y".repeat(43_000)),
        "the tail's result survived whole"
    );
    assert!(
        !request.contains(CHECKPOINT_PREAMBLE),
        "no checkpoint was spliced"
    );
    // The opening is byte-identical: the same head plus the three opening
    // messages start every request, pruned or not.
    let opening = opening_prefix();
    assert!(
        request.starts_with(&opening),
        "the opening survived byte-identical"
    );
    // The tail is byte-identical: from the second assistant message's text
    // on, the request carries the same bytes as before the prune — only the
    // pruned result's region differs.
    let a2 = before
        .find("working on 2")
        .expect("A2 in the request before the prune");
    assert!(
        request.ends_with(&before[a2..]),
        "the tail survived byte-identical"
    );
    // The pruned result keeps its tool_call_id: the request's JSON carries
    // "call-1" on the message that holds the marker.
    let value: Value = serde_json::from_str(request).expect("the request is valid JSON");
    let messages = value["messages"]
        .as_array()
        .expect("the request carries a messages array");
    let pruned = messages
        .iter()
        .find(|m| {
            m["content"]
                .as_str()
                .is_some_and(|c| c.contains(PRUNE_MARK))
        })
        .expect("the pruned result is in the request");
    assert_eq!(
        pruned["tool_call_id"],
        json!("call-1"),
        "the pruned result kept its tool_call_id"
    );
}

/// Pruning alone is not enough — the trigger stays above the pruned
/// estimate — so the plan lands anyway and the summary runs on what remains:
/// the summary request carries the pruned result, not the whole one.
#[test]
fn prune_not_enough_falls_through_to_the_summary() {
    let (mut conversation, mut compactor, estimate, savings) =
        prune_scenario(|est, sav| (est - sav) / 0.9 - 300.0, 43_000, 126_000);
    assert!(
        estimate - savings > 0.9 * ((estimate - savings) / 0.9 - 300.0),
        "pruning alone must not land the trigger (estimate {estimate}, savings {savings})"
    );
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("the summary")]),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the summary lands the trigger");
    assert_eq!(
        log.count("compaction/prune"),
        1,
        "the plan landed before the summary: {:?}",
        log.events
    );
    assert!(
        log.events.iter().any(|e| e.ends_with(" trim")),
        "the event says the mode is trim: {:?}",
        log.events
    );
    assert_eq!(summarizer.requests.len(), 1, "one summary call");
    assert_eq!(log.count("compaction/start"), 1);
    assert_eq!(log.count("compaction/end"), 1);
    let request = conversation.request();
    assert!(
        request.contains(CHECKPOINT_PREAMBLE),
        "the checkpoint was spliced"
    );
    assert!(
        !request.contains(PRUNE_MARK),
        "the range was replaced by the checkpoint, not pruned"
    );
    // The summary ran on what remains: the pruned result's head, marker and
    // tail, not the whole 43,000 characters.
    let summary_request = &summarizer.requests[0];
    assert!(
        summary_request.contains(PRUNE_MARK),
        "the summary saw the pruned result"
    );
    assert!(
        !summary_request.contains(&"x".repeat(43_000)),
        "the summary did not see the whole result"
    );
}

/// A non-empty plan that is not enough and a conversation that fits the
/// window: the plan does NOT land. The summary continues the last routed
/// request — it starts with the conversation's exact bytes up to its messages
/// end — and no prune or mask event is logged.
#[test]
fn a_plan_that_is_not_enough_but_fits_lets_the_summary_continue_the_conversation() {
    let (mut conversation, mut compactor, estimate, savings) =
        prune_scenario(|est, sav| (est - sav) / 0.9 - 300.0, 43_000, 60_000);
    assert!(
        estimate - savings > 0.9 * ((estimate - savings) / 0.9 - 300.0),
        "pruning alone must not land the trigger (estimate {estimate}, savings {savings})"
    );
    assert!(
        estimate <= CONTEXT_WINDOW as f64 - SUMMARY_MIN_ROOM as f64,
        "the conversation must fit the window for the whole-conversation summary (estimate {estimate})"
    );
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("the summary")]),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    let before = conversation.request().to_string();
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the summary lands the trigger");
    assert_eq!(
        log.count("compaction/prune"),
        0,
        "the conversation fits, so the plan did not land: {:?}",
        log.events
    );
    assert_eq!(summarizer.requests.len(), 1, "one summary call");
    // The summary request starts with the conversation's exact bytes up to its
    // messages end: the plan did not rewrite anything, so the prefix is the
    // conversation's own bytes.
    let summary_request = &summarizer.requests[0];
    let before_msgs_end = before
        .find("],\"stream\":true")
        .expect("the conversation request has a tail");
    assert!(
        summary_request.starts_with(&before[..before_msgs_end]),
        "the summary request starts with the conversation's exact bytes up to its messages end"
    );
    // The instruction tells the model the last messages stay in the
    // conversation, so it summarizes what comes before them.
    assert!(
        summary_request.contains("stay in the conversation word for word"),
        "the instruction carries the tail line"
    );
}

/// The same plan that is not enough, but the conversation does NOT fit the
/// window: the plan lands first and the summary request ends at the range end
/// — the recent tail after the range is not in it — as before the change.
#[test]
fn a_plan_that_is_not_enough_and_does_not_fit_lands_before_a_truncated_summary() {
    let (mut conversation, mut compactor, estimate, savings) =
        prune_scenario(|est, sav| (est - sav) / 0.9 - 300.0, 43_000, 126_000);
    assert!(
        estimate - savings > 0.9 * ((estimate - savings) / 0.9 - 300.0),
        "pruning alone must not land the trigger (estimate {estimate}, savings {savings})"
    );
    assert!(
        estimate + SUMMARY_MIN_ROOM as f64 > CONTEXT_WINDOW as f64,
        "the conversation must not fit for the plan to land first (estimate {estimate})"
    );
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("the summary")]),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the summary lands the trigger");
    assert_eq!(
        log.count("compaction/prune"),
        1,
        "the conversation does not fit, so the plan landed before the summary: {:?}",
        log.events
    );
    assert_eq!(summarizer.requests.len(), 1, "one summary call");
    // The plan landed first: the summary ran on the pruned conversation.
    let summary_request = &summarizer.requests[0];
    assert!(
        summary_request.contains(PRUNE_MARK),
        "the summary saw the pruned result: the plan landed first"
    );
    // The request ends at the range end: the recent tail after the range is
    // not in it (it does not continue the whole conversation).
    assert!(
        !summary_request.contains("\"content\":\"next\""),
        "the summary request ends at the range end, not the messages end"
    );
}

/// The summary fails: the plan lands after the failure, the run is
/// re-estimated, and the pruned conversation fits the window, so it goes on.
#[test]
fn a_failed_summary_lands_the_plan_after_the_failure() {
    let (mut conversation, mut compactor, _estimate, _savings) =
        prune_scenario(|est, sav| (est - sav) / 0.9 - 300.0, 43_000, 3000);
    // An empty script: every attempt answers with an empty turn, which the
    // compactor rejects as a bad summary.
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::new(),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the pruned conversation fits the window after the failure");
    assert_eq!(
        summarizer.requests.len(),
        1 + COMPACTION_RETRIES as usize,
        "every summary attempt was made"
    );
    assert_eq!(
        log.count("compaction/prune"),
        2,
        "the plan landed after the failure and the 2026-12-31 shortening \
         trimmed the largest result left: {:?}",
        log.events
    );
    assert_eq!(log.count("compaction/start"), 1);
    assert_eq!(log.count("compaction/end-error"), 1);
    let request = conversation.request();
    assert!(
        request.contains(PRUNE_MARK),
        "the pruned result carries the marker"
    );
    assert!(
        !request.contains(CHECKPOINT_PREAMBLE),
        "the failed summary spliced nothing"
    );
}

/// The thresholds separate the rewrites: a result over
/// [`PRUNE_THRESHOLD_CHARS`] characters is pruned, one over
/// [`MASK_THRESHOLD_CHARS`] is masked — 8192 characters (at the prune
/// threshold, over the mask threshold) mask, while 8193 characters prune.
#[test]
fn the_prune_threshold_separates_8192_from_8193_characters() {
    // At the threshold: under the prune threshold and over the mask
    // threshold, so the result is masked — and the mask alone lands under
    // 90% of the trigger, with no summary.
    let (mut conversation, mut compactor, _estimate, _savings) =
        mask_scenario(|est, sav| ((est - sav) / 0.9 + est) / 2.0, PRUNE_THRESHOLD_CHARS, 3000);
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("the summary")]),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the mask lands under 90% of the trigger");
    assert_eq!(
        log.count("compaction/prune"),
        1,
        "8192 characters mask, they are not pruned: {:?}",
        log.events
    );
    assert!(
        log.events.iter().any(|e| e.ends_with(" mask")),
        "the event says the mode is mask: {:?}",
        log.events
    );
    assert!(
        summarizer.requests.is_empty(),
        "the summary was not asked for"
    );
    let request = conversation.request();
    assert!(
        request.contains(MASK_MARK),
        "the masked result carries the marker"
    );
    assert!(
        !request.contains(PRUNE_MARKER),
        "8192 characters were not pruned"
    );
    assert!(
        !request.contains(CHECKPOINT_PREAMBLE),
        "no checkpoint was spliced"
    );

    // Over the threshold by enough that the prune alone lands under 80% of
    // the trigger: PRUNE_ALONE_SHARE is 0.8, so the prune must free a fifth of
    // the estimate, and a single result one character over the threshold does
    // not — its pruned form still keeps PRUNE_HEAD_CHARS plus PRUNE_TAIL_CHARS.
    let (mut conversation, mut compactor, estimate, savings) =
        prune_scenario(|est, sav| ((est - sav) / 0.8 + est) / 2.0, 14_000, 3000);
    assert!(
        estimate > (estimate - savings) / 0.8,
        "the prune window must be non-empty (estimate {estimate}, savings {savings})"
    );
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::new(),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the pruned conversation lands under 80% of the trigger");
    assert_eq!(
        log.count("compaction/prune"),
        1,
        "the over-threshold result is pruned: {:?}",
        log.events
    );
    assert!(
        summarizer.requests.is_empty(),
        "the summary was not asked for"
    );
    let request = conversation.request();
    assert!(
        request.contains(PRUNE_MARK),
        "the pruned result carries the marker"
    );
    assert!(
        !request.contains(&"x".repeat(14_000)),
        "the full run is gone"
    );
}

/// `prune_text` counts characters, so a multibyte result is pruned on
/// character boundaries: the head, the marker and the tail stay whole, and
/// budgets that swallow the text leave it intact with one marker.
#[test]
fn prune_text_keeps_character_boundaries_on_multibyte_text() {
    let text = "á".repeat(10_000); // two bytes per character
    let pruned = prune_text(&text, PRUNE_HEAD_CHARS, PRUNE_TAIL_CHARS);
    let head: String = pruned.chars().take(PRUNE_HEAD_CHARS).collect();
    assert_eq!(
        head,
        text.chars().take(PRUNE_HEAD_CHARS).collect::<String>(),
        "the head is the first 4096 characters, whole"
    );
    assert!(pruned.contains(PRUNE_MARKER), "the marker sits between");
    assert!(
        pruned.ends_with(&"á".repeat(PRUNE_TAIL_CHARS)),
        "the tail is the last 1024 characters, whole"
    );
    let expected_chars = PRUNE_HEAD_CHARS + PRUNE_MARKER.chars().count() + PRUNE_TAIL_CHARS;
    assert_eq!(
        pruned.chars().count(),
        expected_chars,
        "head + marker + tail characters only"
    );

    // Budgets that swallow the whole text: the tail side is empty and the
    // text survives with the marker after it.
    assert_eq!(prune_text("ab", 100, 100), format!("ab{PRUNE_MARKER}"));
    // Budgets that exactly fill the text: no overlap, no duplication.
    assert_eq!(
        prune_text(&"c".repeat(20), 10, 10),
        format!("{}{PRUNE_MARKER}{}", "c".repeat(10), "c".repeat(10))
    );
}

/// A pruned result is never pruned again: its 5159 characters are under the
/// threshold, so the next call's plan skips it — and when that call's
/// summary fails, the (empty) plan lands nothing.
#[test]
fn a_pruned_result_is_never_pruned_again() {
    let (mut conversation, mut compactor, _estimate, _savings) =
        prune_scenario(|est, sav| ((est - sav) / 0.9 + est) / 2.0, 43_000, 3000);
    // An empty script: the second call's summary fails, and the failed
    // summary's plan (empty — the pruned result carries the marker) lands
    // nothing. The 2026-12-31 shortening then trims the largest result left
    // — the second one, the newest, inside the tail — so the second prune
    // event is the shortening's, not a re-prune of the first.
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::new(),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the first call prunes alone");
    assert_eq!(log.count("compaction/prune"), 1);
    assert!(
        summarizer.requests.is_empty(),
        "the first call asked for no summary"
    );

    // Price the pruned conversation again and push the next message.
    let bytes = conversation.request().len();
    let messages_end = conversation.messages_end();
    compactor.on_response(bytes, messages_end, &usage(3000, 5));
    conversation.push(&Message::User("again".to_string()));
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 2, None)
        .expect("the pruned conversation fits the window");
    assert_eq!(
        log.count("compaction/prune"),
        2,
        "the first call pruned the first result and the shortening trimmed \
         the second — the pruned one was not pruned again: {:?}",
        log.events
    );
    assert_eq!(
        summarizer.requests.len(),
        1 + COMPACTION_RETRIES as usize,
        "the second call ran the summary — the plan was empty"
    );
    let request = conversation.request();
    assert_eq!(
        request.matches(PRUNE_MARK).count(),
        2,
        "both results carry the marker"
    );
    assert!(
        !request.contains(CHECKPOINT_PREAMBLE),
        "the failed summary spliced nothing"
    );
}

/// The masked conversation alone lands under 80% of the trigger: the mask
/// lands, no summary is asked for, and the tail's result survives whole. The
/// opening and the tail are byte-identical; only the masked result's region
/// differs.
#[test]
fn masking_alone_lands_under_eighty_percent_without_a_summary() {
    let (mut conversation, mut compactor, estimate, savings) =
        mask_scenario(|est, sav| ((est - sav) / 0.8 + est) / 2.0, 8000, 3000);
    assert!(
        estimate > (estimate - savings) / 0.8,
        "the mask window must be non-empty (estimate {estimate}, savings {savings})"
    );
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::new(),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    let before = conversation.request().to_string();
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the masked conversation lands under 80% of the trigger");
    assert_eq!(
        log.count("compaction/prune"),
        1,
        "one result masked: {:?}",
        log.events
    );
    assert!(
        log.events.iter().any(|e| e.ends_with(" mask")),
        "the event says the mode is mask: {:?}",
        log.events
    );
    assert_eq!(
        log.count("compaction/start"),
        0,
        "no compaction transaction ran: {:?}",
        log.events
    );
    assert!(
        summarizer.requests.is_empty(),
        "the summary was not asked for"
    );
    let request = conversation.request();
    assert!(
        request.contains(MASK_MARK),
        "the masked result carries the marker"
    );
    assert!(
        request.contains(&"x".repeat(MASK_HEAD_CHARS)),
        "the masked head survived"
    );
    assert!(
        !request.contains(&"x".repeat(8000)),
        "the masked tail is gone"
    );
    assert!(
        request.contains(&"y".repeat(8000)),
        "the tail's result survived whole"
    );
    assert!(
        !request.contains(PRUNE_MARKER),
        "under the prune threshold: nothing was pruned"
    );
    assert!(
        !request.contains(CHECKPOINT_PREAMBLE),
        "no checkpoint was spliced"
    );
    // The opening is byte-identical: the same head plus the three opening
    // messages start every request, masked or not.
    let opening = opening_prefix();
    assert!(
        request.starts_with(&opening),
        "the opening survived byte-identical"
    );
    // The tail is byte-identical: from the second assistant message's text
    // on, the request carries the same bytes as before the mask — only the
    // masked result's region differs.
    let a2 = before
        .find("working on 2")
        .expect("A2 in the request before the mask");
    assert!(
        request.ends_with(&before[a2..]),
        "the tail survived byte-identical"
    );
    // The masked result keeps its tool_call_id: the request's JSON carries
    // "call-1" on the message that holds the marker.
    let value: Value = serde_json::from_str(request).expect("the request is valid JSON");
    let messages = value["messages"]
        .as_array()
        .expect("the request carries a messages array");
    let masked = messages
        .iter()
        .find(|m| {
            m["content"]
                .as_str()
                .is_some_and(|c| c.contains(MASK_MARKER))
        })
        .expect("the masked result is in the request");
    assert_eq!(
        masked["tool_call_id"],
        json!("call-1"),
        "the masked result kept its tool_call_id"
    );
}

/// Masking alone is not enough — the trigger stays above the masked
/// estimate — so the plan lands anyway and the summary runs on what remains:
/// the summary request carries the masked result's head and marker, not the
/// whole result.
#[test]
fn masking_not_enough_lands_the_plan_and_summarizes_what_remains() {
    let (mut conversation, mut compactor, estimate, savings) =
        mask_scenario(|est, sav| (est - sav) / 0.9 - 300.0, 8000, 126_000);
    assert!(
        estimate - savings > 0.9 * ((estimate - savings) / 0.9 - 300.0),
        "masking alone must not land the trigger (estimate {estimate}, savings {savings})"
    );
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("the summary")]),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the summary lands the trigger");
    assert_eq!(
        log.count("compaction/prune"),
        1,
        "the mask landed before the summary: {:?}",
        log.events
    );
    assert!(
        log.events.iter().any(|e| e.ends_with(" mask")),
        "the event says the mode is mask: {:?}",
        log.events
    );
    assert_eq!(summarizer.requests.len(), 1, "one summary call");
    assert_eq!(log.count("compaction/start"), 1);
    assert_eq!(log.count("compaction/end"), 1);
    // The summary ran on what remains: the masked result's head and marker,
    // not the whole 8000 characters.
    let summary_request = &summarizer.requests[0];
    assert!(
        summary_request.contains(MASK_MARK),
        "the summary saw the masked result"
    );
    assert!(
        !summary_request.contains(&"x".repeat(8000)),
        "the summary did not see the whole result"
    );
    let request = conversation.request();
    assert!(
        request.contains(CHECKPOINT_PREAMBLE),
        "the checkpoint was spliced"
    );
}

/// The 2026-12-21 audit: after a failed summary the loop retried at every
/// step above the trigger, spending minutes on summaries that kept failing.
/// Now it waits — until the conversation has grown by
/// [`SUMMARY_RETRY_GROWTH_TOKENS`] since the failure it asks for another one.
/// Two steps in a row above the trigger after a failure make no second
/// summary call; once the growth lands, the wait lifts and the summary runs
/// again.
///
/// The scenario carries no tool result, so the rewrite plan stays empty on
/// every call and the estimate moves only with the bytes pushed after the
/// basis. The basis prices the request at one token per byte (prompt tokens
/// equal the request's bytes), which makes the 8192-token wait easy to span
/// with messages of a known size.
#[test]
fn after_a_failed_summary_two_steps_in_a_row_make_no_second_summary() {
    let mut conversation = opened_conversation();
    // Enough messages after the opening that the compacted range is never
    // empty: the tail (17% of the trigger) anchors on the last messages and
    // everything before it is the range the summary would replace.
    for index in 0..60 {
        conversation.push(&Message::User(format!(
            "message {index} keeps the conversation growing past the tail"
        )));
    }
    // Price the request the way the loop does after the response, then push
    // the message that takes the next call over the trigger.
    let bytes = conversation.request().len();
    let messages_end = conversation.messages_end();
    conversation.push(&Message::User("the next message".to_string()));

    let provisional = {
        let mut c = Compactor::new(3, 1);
        c.on_response(bytes, messages_end, &usage(bytes as i64, 0));
        c
    };
    let estimate = provisional
        .estimate(&conversation)
        .expect("the basis prices the estimate");
    // The trigger sits one token under the first call's estimate, so the
    // first call is above it and every later call that pushes at least one
    // byte stays above it.
    let compact_at = (estimate - 1.0) as u64;
    let mut compactor = Compactor::new(3, compact_at);
    compactor.on_response(bytes, messages_end, &usage(bytes as i64, 0));
    assert!(
        compactor
            .estimate(&conversation)
            .expect("the estimate is priced")
            > compact_at as f64,
        "the first call must be above the trigger"
    );

    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::new(),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };

    // Step 1: above the trigger, the summary is asked for and fails — the
    // empty script answers with empty turns, which the loop rejects. The
    // failure is marked at this call's estimate.
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the failed summary continues the loop");
    let tried = 1 + COMPACTION_RETRIES as usize;
    assert_eq!(
        summarizer.requests.len(),
        tried,
        "the first call ran the summary with its retries"
    );
    assert_eq!(
        log.count("compaction/start"),
        1,
        "the first call opened one compaction"
    );

    // Steps 2 and 3: two steps in a row above the trigger whose growth since
    // the failure stays under the wait ask for no second summary — this is
    // the audit's fix.
    for (step, text) in [(2, "a little more"), (3, "a bit more still")] {
        conversation.push(&Message::User(text.to_string()));
        let now = compactor
            .estimate(&conversation)
            .expect("the estimate is priced");
        assert!(
            now > compact_at as f64,
            "step {step} must stay above the trigger (estimate {now}, trigger {compact_at})"
        );
        assert!(
            now - estimate < SUMMARY_RETRY_GROWTH_TOKENS,
            "step {step}'s growth must be under the wait (growth {}, wait {SUMMARY_RETRY_GROWTH_TOKENS})",
            now - estimate
        );
        compactor
            .before_call(&mut conversation, &mut summarizer, &mut log, step, None)
            .expect("the wait continues the loop");
        assert_eq!(
            summarizer.requests.len(),
            tried,
            "step {step} made no second summary call: {} calls so far",
            summarizer.requests.len()
        );
    }
    assert_eq!(
        log.count("compaction/start"),
        1,
        "the wait opened no second compaction"
    );

    // Step 4: once the conversation has grown by the wait, the summary is
    // asked for again — the wait lifts with the growth.
    let growth = SUMMARY_RETRY_GROWTH_TOKENS as usize + 512;
    conversation.push(&Message::User("z".repeat(growth)));
    let lifted = compactor
        .estimate(&conversation)
        .expect("the estimate is priced");
    assert!(
        lifted - estimate >= SUMMARY_RETRY_GROWTH_TOKENS,
        "step 4 must grow by at least the wait (growth {}, wait {SUMMARY_RETRY_GROWTH_TOKENS})",
        lifted - estimate
    );
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 4, None)
        .expect("the lifted wait runs the summary");
    assert!(
        summarizer.requests.len() > tried,
        "the growth lifted the wait and the summary ran again: {} calls",
        summarizer.requests.len()
    );
}

/// A masked result is never masked again: its masked text carries the mask
/// marker and stays under the threshold, so the next call's plan skips it —
/// and when that call's summary fails, the (empty) plan lands nothing.
#[test]
fn a_masked_result_is_never_masked_again() {
    let (mut conversation, mut compactor, _estimate, _savings) =
        mask_scenario(|est, sav| ((est - sav) / 0.9 + est) / 2.0, 8000, 3000);
    // An empty script: the second call's summary fails, and the failed
    // summary's plan (empty — the masked result carries the marker) lands
    // nothing. The 2026-12-31 shortening then masks the largest result
    // left — the second one, the newest, inside the tail — so the second
    // prune event is the shortening's, not a re-mask of the first.
    let events = Events::new();
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::new(),
        events,
        requests: Vec::new(),
    };
    let mut log = CountingLog {
        events: Vec::new(),
    };
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 1, None)
        .expect("the first call masks alone");
    assert_eq!(log.count("compaction/prune"), 1);
    assert!(
        summarizer.requests.is_empty(),
        "the first call asked for no summary"
    );

    // Price the masked conversation again and push the next message.
    let bytes = conversation.request().len();
    let messages_end = conversation.messages_end();
    compactor.on_response(bytes, messages_end, &usage(3000, 5));
    conversation.push(&Message::User("again".to_string()));
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 2, None)
        .expect("the masked conversation fits the window");
    assert_eq!(
        log.count("compaction/prune"),
        2,
        "the first call masked the first result and the shortening masked \
         the second — the masked one was not masked again: {:?}",
        log.events
    );
    assert_eq!(
        summarizer.requests.len(),
        1 + COMPACTION_RETRIES as usize,
        "the second call ran the summary — the plan was empty"
    );
    let request = conversation.request();
    assert_eq!(
        request.matches(MASK_MARK).count(),
        2,
        "both results carry the marker"
    );
    assert!(
        !request.contains(CHECKPOINT_PREAMBLE),
        "the failed summary spliced nothing"
    );
}

/// 2026-12-31 (incident B): the newest tool result alone is over the
/// trigger — it sits in the retained tail, so the summary's range never
/// reaches it, and one job output put about 107,000 tokens in the
/// conversation. The summary lands on the old range, the estimate stands
/// over the trigger, and the 2026-12-31 shortening trims the newest result
/// before the request goes out.
#[test]
fn the_newest_tool_result_alone_over_the_trigger_is_shortened_before_the_request() {
    let events = Events::new();
    let mut conversation = opened_conversation();
    // An old step with a result under the prune threshold...
    conversation.push(&Message::Assistant {
        content: Some("working on step 1".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-1".to_string(),
            name: "read".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    conversation.push(&Message::ToolResult {
        content: format!("RESULT-call-1-{}", "x".repeat(2_000)),
        tool_call_id: "call-1".to_string(),
    });
    // ...and the newest result: 43,000 characters, alone over the trigger.
    conversation.push(&Message::Assistant {
        content: Some("working on step 2".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-2".to_string(),
            name: "read".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    conversation.push(&Message::ToolResult {
        content: format!("RESULT-call-2-{}", "x".repeat(43_000)),
        tool_call_id: "call-2".to_string(),
    });
    let mut model = ScriptModel {
        script: VecDeque::from([finish_step("done")]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let mut tools = EchoTools { calls: Vec::new(), filler: VecDeque::new() };
    let mut log = CountingLog { events: Vec::new() };
    let mut compactor = Compactor::new(3, 12_000);
    price(&mut compactor, &mut conversation, 30_000);
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("Progress: two files were read.")]),
        events: events.clone(),
        requests: Vec::new(),
    };
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        1,
        &opening_messages(),
        &mut log,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!(model.requests.len(), 1, "the request went out once");
    assert_eq!(
        summarizer.requests.len(),
        1,
        "the summary ran on the old range — the newest result is in the tail"
    );
    let request = model.requests.last().expect("the request");
    assert_eq!(
        request.matches(SUMMARY_OPEN_TAG).count(),
        1,
        "the checkpoint landed on the old range"
    );
    assert!(
        request.contains(PRUNE_MARK),
        "the newest result carries the prune marker: {}",
        &request[..400.min(request.len())]
    );
    assert!(
        !request.contains(&"x".repeat(20_000)),
        "the newest result's middle is gone"
    );
    assert_eq!(
        log.count("compaction/prune"),
        1,
        "the shortening logged the trimmed result: {:?}",
        log.events
    );
}

/// The estimate counts the last reply once (2026-12-24): the loop moves the
/// basis offset past the reply with `reply_entered`, so the reply's bytes
/// leave the growth and only its tokens remain; a skipped reply (empty text,
/// never pushed) leaves neither — the prompt alone.
#[test]
fn estimate_counts_the_last_reply_once() {
    let mut conversation = opened_conversation();
    let bytes = conversation.request().len();
    let messages_end = conversation.messages_end();
    let prompt_tokens = 40_000i64;

    let mut compactor = Compactor::new(3, 1);
    compactor.on_response(bytes, messages_end, &usage(prompt_tokens, 1_000));

    // The reply enters the conversation: its bytes leave the growth, so the
    // estimate stays the prompt plus the reply's 1,000 tokens.
    conversation.push(&Message::Assistant {
        content: Some("the answer".to_string()),
        reasoning_content: String::new(),
        tool_calls: Vec::new(),
    });
    compactor.reply_entered(conversation.messages_end(), true);
    let entered = compactor
        .estimate(&conversation)
        .expect("the basis prices the estimate");
    let expected = prompt_tokens as f64 + 1_000.0;
    assert!(
        (entered - expected).abs() < 1e-9,
        "the reply must count once, as its tokens: expected {expected}, got {entered}"
    );

    // A tool result after the reply grows the estimate only by its bytes.
    let before = conversation.messages_end();
    conversation.push(&Message::ToolResult {
        content: "the result text".to_string(),
        tool_call_id: "call-1".to_string(),
    });
    let after = conversation.messages_end();
    let ratio = prompt_tokens as f64 / bytes as f64;
    let grown = compactor
        .estimate(&conversation)
        .expect("the basis prices the estimate");
    let expected = expected + (after - before) as f64 * ratio;
    assert!(
        (grown - expected).abs() < 1e-9,
        "the tool result must grow the estimate only by its bytes: expected {expected}, got {grown}"
    );

    // A skipped reply (empty text, never pushed) leaves neither its bytes nor
    // its tokens in the estimate: the prompt alone.
    let mut skipped_conversation = opened_conversation();
    let mut skipped = Compactor::new(3, 1);
    skipped.on_response(
        skipped_conversation.request().len(),
        skipped_conversation.messages_end(),
        &usage(prompt_tokens, 1_000),
    );
    skipped.reply_entered(skipped_conversation.messages_end(), false);
    let alone = skipped
        .estimate(&skipped_conversation)
        .expect("the basis prices the estimate");
    assert!(
        (alone - prompt_tokens as f64).abs() < 1e-9,
        "a skipped reply must leave the prompt alone: expected {}, got {alone}",
        prompt_tokens as f64
    );
}

// ---------------------------------------------------------------------------
// The on-demand compaction (the window's `/compact`): compact_now applies
// the plan and runs the summary whatever the estimate — below the trigger,
// with no estimate at all — and returns Done with the tokens before and
// after, NothingToCompact without a model call, or Failed with the reason.
// ---------------------------------------------------------------------------

/// The opening plus `groups` tool groups: each group is one assistant message
/// with a `read` call and a [`RESULT_FILLER`]-character result, over the mask
/// threshold and under the prune threshold, so the plan masks them.
fn groups_conversation(groups: usize) -> Conversation {
    let mut conversation = opened_conversation();
    for step in 1..=groups {
        conversation.push(&Message::Assistant {
            content: Some(format!("working on step {step}")),
            reasoning_content: String::new(),
            tool_calls: vec![ToolCall {
                id: format!("call-{step}"),
                name: "read".to_string(),
                arguments: "{}".to_string(),
            }],
        });
        conversation.push(&Message::ToolResult {
            content: format!("RESULT-call-{step}-{}", "x".repeat(RESULT_FILLER)),
            tool_call_id: format!("call-{step}"),
        });
    }
    conversation
}

/// Prices the conversation the way the loop prices it after a response.
fn price(compactor: &mut Compactor, conversation: &mut Conversation, prompt_tokens: i64) {
    let bytes = conversation.request().len();
    let messages_end = conversation.messages_end();
    compactor.on_response(bytes, messages_end, &usage(prompt_tokens, 0));
}

/// Below the trigger the on-demand compaction still runs: the conversation
/// fits, so the summary continues it (the plan does not land first), splices
/// the checkpoint, and the estimate drops.
#[test]
fn compact_now_compacts_below_the_trigger() {
    let events = Events::new();
    let mut conversation = groups_conversation(8);
    // The trigger sits above the estimate: the automatic path would never
    // compact here, the on-demand one does.
    let mut compactor = Compactor::new(3, 40_000);
    price(&mut compactor, &mut conversation, 30_000);
    let estimate = compactor
        .estimate(&conversation)
        .expect("the basis prices the estimate");
    assert!(
        estimate < 40_000.0,
        "the test needs the estimate below the trigger: {estimate}"
    );
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = events.clone();
    let mut log = CountingLog { events: Vec::new() };
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    match outcome {
        CompactNow::Done { before, after, estimated } => {
            assert!(
                (before - estimate).abs() < 1.0,
                "before is the estimate at the call: {before} vs {estimate}"
            );
            assert!(
                after < before - 1000.0,
                "the estimate dropped: {before} -> {after}"
            );
            assert!(
                !estimated,
                "a valid basis priced the figures: {before} -> {after}"
            );
        }
        other => panic!("the on-demand compaction compacted below the trigger: {other:?}"),
    }
    assert_eq!(
        summarizer.requests.len(),
        1,
        "the summary ran exactly once on what remained"
    );
    assert_eq!(log.count("compaction/start"), 1);
    assert_eq!(log.count("compaction/summary"), 1);
    assert_eq!(log.count("compaction/end"), 1);
    assert_eq!(
        log.count("compaction/prune"),
        0,
        "the conversation fits, so the plan did not land before the summary: {:?}",
        log.events
    );
    assert!(
        compactor.conversation_changed(),
        "the conversation changed"
    );
    let request = conversation.request();
    assert!(request.contains(CHECKPOINT_PREAMBLE), "the checkpoint landed");
    assert!(request.contains("checkpoint 0"), "the summary text landed");
    assert!(request.contains("TASK-1"), "the opening is untouched");
    assert!(
        request.contains("RESULT-call-6-"),
        "the retained tail kept the last group's result"
    );
    assert!(
        !request.contains("RESULT-call-1-"),
        "the compacted range's result is gone"
    );
    tool_results_keep_their_calls(request);
}

/// With nothing before the tail to summarize — a bare opening, or an opening
/// whose whole body fits the tail — the on-demand compaction makes no model
/// call and logs no event, with or without a basis.
#[test]
fn compact_now_with_nothing_to_compact_makes_no_model_call() {
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::new(),
        events: Events::new(),
        requests: Vec::new(),
    };
    let mut log = CountingLog { events: Vec::new() };

    // (a) The bare opening, no basis at all — a session just reopened.
    let mut conversation = opened_conversation();
    let mut compactor = Compactor::new(3, 12_000);
    assert!(
        compactor.estimate(&conversation).is_none(),
        "the reopened session has no estimate yet"
    );
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    assert!(
        matches!(outcome, CompactNow::NothingToCompact),
        "the bare opening has nothing to compact: {outcome:?}"
    );
    assert!(summarizer.requests.is_empty(), "no model call");
    assert_eq!(log.count("compaction/start"), 0, "no events at all");
    assert_eq!(log.count("compaction/prune"), 0);

    // (b) The opening plus one small group that fits the tail, still no
    // basis: the fallback ratio prices the tail, everything fits it.
    let mut conversation = opened_conversation();
    conversation.push(&Message::Assistant {
        content: Some("working".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-1".to_string(),
            name: "read".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    conversation.push(&Message::ToolResult {
        content: "ok".to_string(),
        tool_call_id: "call-1".to_string(),
    });
    let mut compactor = Compactor::new(3, 12_000);
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    assert!(
        matches!(outcome, CompactNow::NothingToCompact),
        "the small group fits the tail: {outcome:?}"
    );
    assert!(summarizer.requests.is_empty(), "no model call");
    assert_eq!(log.count("compaction/start"), 0, "no events at all");
    let request = conversation.request();
    assert!(request.contains("ok"), "the conversation is untouched");
}

/// A failed on-demand compaction leaves the conversation usable: the plan
/// already landed, the tool results keep their calls, and the failure mark
/// it sets holds the automatic path's growth wait until a success clears it.
#[test]
fn compact_now_failure_leaves_the_conversation_usable() {
    let mut conversation = groups_conversation(6);
    // A small trigger: the estimate stays above it before and after the
    // failure, so the mark — not the trigger — decides what the automatic
    // path does next.
    let mut compactor = Compactor::new(3, 5_000);
    price(&mut compactor, &mut conversation, 30_000);
    let mut log = CountingLog { events: Vec::new() };

    // (1) The summary fails: every attempt answers with an empty turn.
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::new(),
        events: Events::new(),
        requests: Vec::new(),
    };
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    match outcome {
        CompactNow::Failed(reason) => assert!(
            reason.contains("no text summary content"),
            "the reason is the last rejection: {reason}"
        ),
        other => panic!("the empty summaries must fail: {other:?}"),
    }
    assert_eq!(
        summarizer.requests.len(),
        1 + COMPACTION_RETRIES as usize,
        "every attempt was made"
    );
    assert_eq!(log.count("compaction/start"), 1);
    assert_eq!(log.count("compaction/end-error"), 1);
    assert_eq!(log.count("compaction/summary"), 0);
    // The conversation is usable: valid JSON, every tool result keeps its
    // call, the opening and the tail intact, the plan already landed.
    let request = conversation.request();
    tool_results_keep_their_calls(request);
    assert!(request.contains("TASK-1"), "the opening is untouched");
    assert!(request.contains("RESULT-call-6-"), "the tail is intact");
    assert!(
        log.count("compaction/prune") >= 1,
        "the plan landed before the summary failed"
    );
    let prune_after_failure = log.count("compaction/prune");

    // (2) The failure set the mark: the automatic path above the trigger
    // waits for growth instead of asking for another summary.
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 2, None)
        .expect("the conversation fits the window");
    assert_eq!(
        summarizer.requests.len(),
        1 + COMPACTION_RETRIES as usize,
        "the growth wait held: no new summary was asked for"
    );
    assert_eq!(log.count("compaction/start"), 1, "no second compaction");
    assert_eq!(
        log.count("compaction/prune"),
        prune_after_failure,
        "the marked results were not rewritten again"
    );

    // (3) A success clears the mark: the next on-demand compaction lands.
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("Read the files; five steps are done.")]),
        events: Events::new(),
        requests: Vec::new(),
    };
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        2,
        None,
        None,
    );
    assert!(
        matches!(outcome, CompactNow::Done { .. }),
        "the second on-demand compaction landed: {outcome:?}"
    );
    assert_eq!(summarizer.requests.len(), 1);
    assert_eq!(log.count("compaction/summary"), 1);

    // (4) The mark is gone: above the trigger again, the automatic path
    // asks for a summary instead of waiting. A big user message and one
    // group give the range substance.
    conversation.push(&Message::User("z".repeat(6_000)));
    conversation.push(&Message::Assistant {
        content: Some("working on step 7".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-7".to_string(),
            name: "read".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    conversation.push(&Message::ToolResult {
        content: format!("RESULT-call-7-{}", "x".repeat(RESULT_FILLER)),
        tool_call_id: "call-7".to_string(),
    });
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("Step seven is done.")]),
        events: Events::new(),
        requests: Vec::new(),
    };
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut log, 3, None)
        .expect("the compaction lands");
    assert_eq!(
        summarizer.requests.len(),
        1,
        "the cleared mark let the automatic path compact"
    );
    assert_eq!(log.count("compaction/summary"), 2, "two summaries landed");
}

/// The text the user asked to preserve in particular reaches the summary
/// request alone: the conversation's own requests never carry it, and
/// without text the instruction is byte-identical to the automatic path's.
#[test]
fn compact_now_text_reaches_only_the_summary_request() {
    let text = "the migration order and the ZEBRA-DETAIL decisions";

    // (a) With text: the summary request carries it at the end of dsh's
    // instruction, the conversation does not.
    let mut conversation = groups_conversation(8);
    let mut compactor = Compactor::new(3, 40_000);
    price(&mut compactor, &mut conversation, 30_000);
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = Events::new();
    let mut log = CountingLog { events: Vec::new() };
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        Some(text),
    );
    assert!(
        matches!(outcome, CompactNow::Done { .. }),
        "the compaction landed: {outcome:?}"
    );
    assert_eq!(summarizer.requests.len(), 1);
    let summary_request = &summarizer.requests[0];
    assert!(
        summary_request.contains("You are performing a CONTEXT CHECKPOINT COMPACTION"),
        "the summary request carries dsh's instruction"
    );
    assert!(
        summary_request.contains(&format!(
            "The user asked to preserve in particular: {text}"
        )),
        "the text sits at the end of the instruction"
    );
    let request = conversation.request();
    assert!(
        !request.contains("The user asked to preserve in particular"),
        "the conversation never carries the ask"
    );
    assert!(!request.contains(text), "the conversation never carries the text");

    // (b) Without text: the instruction is byte-identical — no ask line.
    let mut conversation = groups_conversation(8);
    let mut compactor = Compactor::new(3, 40_000);
    price(&mut compactor, &mut conversation, 30_000);
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = Events::new();
    let mut log = CountingLog { events: Vec::new() };
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    assert!(matches!(outcome, CompactNow::Done { .. }));
    let summary_request = &summarizer.requests[0];
    assert!(
        summary_request.contains("You are performing a CONTEXT CHECKPOINT COMPACTION"),
        "the summary request carries dsh's instruction"
    );
    assert!(
        !summary_request.contains("The user asked to preserve in particular"),
        "without text the instruction is byte-identical"
    );

    // (c) Blank text counts as no text.
    let mut conversation = groups_conversation(8);
    let mut compactor = Compactor::new(3, 40_000);
    price(&mut compactor, &mut conversation, 30_000);
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = Events::new();
    let mut log = CountingLog { events: Vec::new() };
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        Some("   \n  "),
    );
    assert!(matches!(outcome, CompactNow::Done { .. }));
    assert!(
        !summarizer.requests[0].contains("The user asked to preserve in particular"),
        "blank text adds nothing to the instruction"
    );
}

/// A session just reopened has no estimate yet: the on-demand compaction
/// prices the conversation at the fallback ratio and compacts it anyway.
#[test]
fn compact_now_works_without_an_estimate() {
    let mut conversation = groups_conversation(8);
    let mut compactor = Compactor::new(3, 12_000);
    assert!(
        compactor.estimate(&conversation).is_none(),
        "the reopened session has no basis yet"
    );
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = Events::new();
    let mut log = CountingLog { events: Vec::new() };
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    match outcome {
        CompactNow::Done { before, after, estimated } => {
            let expected = conversation.messages_end() as f64;
            assert!(
                before > 0.0 && after < before,
                "the fallback estimate dropped: {before} -> {after} (end {expected})"
            );
            assert!(
                estimated,
                "no basis: the figures are the fallback and say so: {before} -> {after}"
            );
        }
        other => panic!("the reopened session compacted: {other:?}"),
    }
    assert_eq!(summarizer.requests.len(), 1, "the summary ran once");
    assert_eq!(log.count("compaction/start"), 1);
    assert_eq!(log.count("compaction/end"), 1);
    let request = conversation.request();
    assert!(request.contains(CHECKPOINT_PREAMBLE), "the checkpoint landed");
    assert!(request.contains("TASK-1"), "the opening is untouched");
    tool_results_keep_their_calls(request);
}

/// A message large enough on its own to fill the tail budget: it anchors the
/// tail right after the opening, so a compaction leaves it as the only
/// message after the checkpoint. Models "only the previous checkpoint sits
/// before the tail".
const TAIL_ANCHOR_CHARS: usize = 50_000;

/// A second /compact right after the first finds only the previous
/// checkpoint before the tail. Summarizing that checkpoint would condense
/// the summary again and lose detail for nothing, so the second call makes
/// no model call: the large tail message keeps anchoring the tail just past
/// the checkpoint, and the range holds the checkpoint alone.
#[test]
fn compact_now_twice_in_a_row_makes_one_model_call() {
    let events = Events::new();
    // The opening, three work groups, then one large message that alone
    // fills the tail budget: the first compaction shadows the three groups
    // and leaves [opening, checkpoint, large message].
    let mut conversation = groups_conversation(3);
    conversation.push(&Message::User("x".repeat(TAIL_ANCHOR_CHARS)));
    let mut compactor = Compactor::new(3, 12_000);
    price(&mut compactor, &mut conversation, 30_000);
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = events.clone();
    let mut log = CountingLog { events: Vec::new() };

    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    assert!(
        matches!(outcome, CompactNow::Done { .. }),
        "the first on-demand compaction landed: {outcome:?}"
    );
    assert_eq!(summarizer.requests.len(), 1, "the first summary ran once");
    assert!(
        conversation.request().contains(CHECKPOINT_PREAMBLE),
        "the checkpoint landed"
    );

    // The second /compact right after: only the checkpoint sits before the
    // tail, so there is nothing new to condense and no model call.
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        2,
        None,
        None,
    );
    assert!(
        matches!(outcome, CompactNow::NothingToCompact),
        "a second /compact right after the first has nothing to compact: {outcome:?}"
    );
    assert_eq!(
        summarizer.requests.len(),
        1,
        "the second /compact made no model call"
    );
    assert_eq!(log.count("compaction/start"), 1, "only one compaction started");
    assert_eq!(log.count("compaction/end"), 1, "only one compaction ended");
}

/// One new exchange that still fits in the tail: the large message keeps
/// anchoring the tail, the range still holds only the checkpoint, and the
/// second /compact makes no model call.
#[test]
fn compact_now_with_a_new_exchange_in_the_tail_stays_nothing_to_compact() {
    let events = Events::new();
    let mut conversation = groups_conversation(3);
    conversation.push(&Message::User("x".repeat(TAIL_ANCHOR_CHARS)));
    let mut compactor = Compactor::new(3, 12_000);
    price(&mut compactor, &mut conversation, 30_000);
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = events.clone();
    let mut log = CountingLog { events: Vec::new() };
    compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    assert_eq!(summarizer.requests.len(), 1, "the first summary ran once");

    // One new exchange after the checkpoint, small enough to stay inside
    // the tail the large message anchors.
    conversation.push(&Message::User("a short follow-up question".to_string()));
    conversation.push(&Message::Assistant {
        content: Some("a short answer".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![],
    });

    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        2,
        None,
        None,
    );
    assert!(
        matches!(outcome, CompactNow::NothingToCompact),
        "the new exchange still fits in the tail: {outcome:?}"
    );
    assert_eq!(
        summarizer.requests.len(),
        1,
        "the second /compact made no model call"
    );
    assert_eq!(log.count("compaction/start"), 1, "only one compaction started");
}

/// Once enough new messages push the large message out of the tail, the
/// range holds the checkpoint plus newer messages: the second /compact
/// compacts again, and the earlier checkpoint is merged into the new one —
/// the second summary saw it, and exactly one checkpoint is left.
#[test]
fn compact_now_compacts_again_when_older_messages_leave_the_tail() {
    let events = Events::new();
    let mut conversation = groups_conversation(3);
    conversation.push(&Message::User("x".repeat(TAIL_ANCHOR_CHARS)));
    let mut compactor = Compactor::new(3, 12_000);
    price(&mut compactor, &mut conversation, 30_000);
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = events.clone();
    let mut log = CountingLog { events: Vec::new() };
    compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    assert_eq!(summarizer.requests.len(), 1, "the first summary ran once");

    // Enough new messages to overflow the tail budget on their own: the
    // walk breaks before the large message, so the checkpoint and the large
    // message fall out of the tail into the range.
    conversation.push(&Message::User("y".repeat(6_000)));
    conversation.push(&Message::User("z".repeat(6_000)));
    conversation.push(&Message::User("w".repeat(6_000)));

    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        2,
        None,
        None,
    );
    assert!(
        matches!(outcome, CompactNow::Done { .. }),
        "the second /compact compacted once the tail overflowed: {outcome:?}"
    );
    assert_eq!(summarizer.requests.len(), 2, "the second summary ran once");
    assert_eq!(log.count("compaction/start"), 2, "two compactions started");

    // The earlier checkpoint was merged: the second summary request carried
    // it (it sat in the summarized range), and the final conversation holds
    // exactly one checkpoint — the merged one.
    assert!(
        summarizer.requests[1].contains(CHECKPOINT_PREAMBLE),
        "the second summary saw the earlier checkpoint"
    );
    let request = conversation.request();
    assert_eq!(
        request.matches(CHECKPOINT_PREAMBLE).count(),
        1,
        "the merged checkpoint is the only one left"
    );
}

/// A session reopened after a /compact has no basis yet. The same guard
/// holds at the fallback ratio: the reopened conversation's range is the
/// checkpoint alone, so /compact makes no model call — unless the user gave
/// text to preserve, which steps the guard aside.
#[test]
fn compact_now_on_a_reopened_session_skips_only_the_checkpoint() {
    // The reopened conversation: the opening, a checkpoint from the earlier
    // /compact, and a few recent messages. No basis — the fallback ratio
    // prices the tail, and the recent messages overflow it just past the
    // checkpoint, so the range is the checkpoint alone.
    let mut conversation = opened_conversation();
    conversation.push(&Message::User(format!(
        "{CHECKPOINT_PREAMBLE}\n\n{SUMMARY_OPEN_TAG}the migration order is settled and the ZEBRA-DETAIL decisions are final, so the team can proceed with the rollout in the order discussed earlier without revisiting them{SUMMARY_CLOSE_TAG}"
    )));
    for i in 0..3 {
        conversation.push(&Message::User(format!(
            "recent message {i} {}",
            "x".repeat(3_200)
        )));
    }
    let mut compactor = Compactor::new(3, 12_000);
    assert!(
        compactor.estimate(&conversation).is_none(),
        "the reopened session has no basis yet"
    );

    // Without text: the range is the checkpoint alone, nothing new to
    // condense, no model call.
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = Events::new();
    let mut log = CountingLog { events: Vec::new() };
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        1,
        None,
        None,
    );
    assert!(
        matches!(outcome, CompactNow::NothingToCompact),
        "the reopened session's range is the checkpoint alone: {outcome:?}"
    );
    assert!(summarizer.requests.is_empty(), "no model call");
    assert_eq!(log.count("compaction/start"), 0, "no events at all");

    // With text to preserve: the guard steps aside and the compaction runs.
    let mut summarizer = summarizer_with_checkpoints();
    summarizer.events = Events::new();
    let mut log = CountingLog { events: Vec::new() };
    let outcome = compactor.compact_now(
        &mut conversation,
        &mut summarizer,
        &mut log,
        2,
        None,
        Some("the migration order"),
    );
    assert!(
        matches!(outcome, CompactNow::Done { .. }),
        "the text to preserve made the compaction run: {outcome:?}"
    );
    assert_eq!(summarizer.requests.len(), 1, "the summary ran once");
}
