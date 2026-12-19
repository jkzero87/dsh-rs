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
    ApprovalRecord, Model, SessionLog, Stop, ToolOutcome, Tools, TurnEnd, run_logged,
    run_logged_compacting,
};
use dsh_agent::compaction::{
    CHECKPOINT_PREAMBLE, Compactor, Summarizer, SUMMARY_CLOSE_TAG, SUMMARY_OPEN_TAG,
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
fn big_usage_step(step: u32) -> Scripted {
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
        usage: usage(80_000, 0),
    })
}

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
    fn approval_asked(&mut self, _record: &ApprovalRecord) {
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
    ) {
        self.events.push("compaction/summary".to_string());
    }
    fn compaction_end(&mut self, _turn: u64, _compaction_id: &str) {
        self.events.push("compaction/end".to_string());
    }
    fn compaction_end_error(&mut self, _turn: u64, _compaction_id: &str, _error: &str) {
        self.events.push("compaction/end-error".to_string());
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

fn common_prefix_len(a: &str, b: &str) -> usize {
    a.bytes()
        .zip(b.bytes())
        .position(|(x, y)| x != y)
        .unwrap_or_else(|| a.len().min(b.len()))
}

/// The common suffix of two requests that share a prefix: searched only in
/// what the prefix did not cover, so the two regions never overlap.
fn common_suffix_len(a: &str, b: &str, prefix_len: usize) -> usize {
    let a = &a.as_bytes()[prefix_len..];
    let b = &b.as_bytes()[prefix_len..];
    a.iter()
        .rev()
        .zip(b.iter().rev())
        .position(|(x, y)| x != y)
        .unwrap_or_else(|| a.len().min(b.len()))
}

/// A request up to (not including) its tail: the head plus the messages.
fn body_of(request: &str) -> &str {
    &request[..request.rfind("],\"stream\":true").expect("the tail")]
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
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert!(
        log.count("compaction/start") >= 1,
        "at least one compaction happened"
    );

    // The state before the first compaction: the trigger fired before the
    // third call, when the conversation held the opening plus exactly the
    // two groups the script had pushed so far. The reference request is
    // what that conversation looked like without the compaction.
    let mut reference = opened_conversation();
    for step in 1..=2 {
        reference.push(&Message::Assistant {
            content: Some(format!("working on step {step}")),
            reasoning_content: String::new(),
            tool_calls: vec![ToolCall {
                id: format!("call-{step}"),
                name: "read".to_string(),
                arguments: "{}".to_string(),
            }],
        });
        reference.push(&Message::ToolResult {
            content: format!("RESULT-call-{step}-{}", "x".repeat(RESULT_FILLER)),
            tool_call_id: format!("call-{step}"),
        });
    }
    let before = reference.request();

    // The loop's own last request went out one push earlier: the same head,
    // opening and first group — proof the compaction fired at that point.
    let (loop_before, _summary, after) = around_first_compaction(&events.snapshot());
    assert!(
        body_of(before).starts_with(body_of(&loop_before)),
        "the loop's last request was the reference minus the tail group"
    );

    // The opening is byte-identical: every request starts with the same
    // head plus the three opening messages.
    let opening = opening_prefix();
    assert!(before.starts_with(&opening), "the reference kept the opening");
    assert!(after.starts_with(&opening), "the post-request kept the opening");

    // Everything before the compacted range and everything from the retained
    // tail on is byte-identical; only the region between differs.
    let prefix_len = common_prefix_len(before, &after);
    let suffix_len = common_suffix_len(before, &after, prefix_len);
    let before_mid = &before[prefix_len..before.len() - suffix_len];
    let after_mid = &after[prefix_len..after.len() - suffix_len];
    assert!(
        before_mid.contains("RESULT-call-1-"),
        "the shadowed region held the first group"
    );
    assert!(
        !before_mid.contains(SUMMARY_OPEN_TAG),
        "the shadowed region held no checkpoint"
    );
    assert_eq!(
        after_mid.matches(SUMMARY_OPEN_TAG).count(),
        1,
        "exactly one checkpoint sits between the two regions"
    );
    assert!(after_mid.contains(SUMMARY_CLOSE_TAG));
    assert!(after_mid.contains(CHECKPOINT_PREAMBLE));
    assert!(after_mid.contains("Read the files; two steps are done."));

    // The retained tail is byte-identical: the identical suffix holds the
    // tail json, and the second group's result is in it, on both sides.
    let tail_marker = "],\"stream\":true";
    let after_tail = after.rfind(tail_marker).expect("the tail json");
    assert!(
        after_tail >= after.len() - suffix_len,
        "the whole tail json is inside the identical suffix"
    );
    assert!(
        after[after.len() - suffix_len..].contains("RESULT-call-2-"),
        "the retained tail kept the second group's result"
    );
    assert!(
        before[before.len() - suffix_len..].contains("RESULT-call-2-"),
        "the pre-compaction request had the same tail"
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
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);

    let (before, summary, _after) = around_first_compaction(&events.snapshot());

    // dsh's instruction is the final user message of the summary request:
    // everything before it must be the previous request's exact bytes, up to
    // the end of the compacted range.
    let marker =
        ",{\"role\":\"user\",\"content\":\"You are performing a CONTEXT CHECKPOINT COMPACTION.";
    let instruction_at = summary
        .find(marker)
        .expect("the instruction is the final user message");
    assert!(instruction_at > 0, "the range end is after the opening");
    assert!(
        before.len() > instruction_at,
        "the previous request continued past the range end"
    );
    assert_eq!(
        &before[..instruction_at],
        &summary[..instruction_at],
        "the summary request starts with the previous request's exact bytes up to the range end"
    );

    // The tail: the same tools and effort, the summary's token cap instead
    // of the model's, and the request is valid JSON.
    let tail_marker = "],\"stream\":true";
    let before_tail = before
        .rfind(tail_marker)
        .expect("the previous request has a tail");
    let summary_tail = summary.rfind(tail_marker).expect("a tail");
    assert_eq!(
        before[before_tail..].replace(
            "\"max_completion_tokens\":16384",
            "\"max_completion_tokens\":8192"
        ),
        summary[summary_tail..],
        "the summary request carries the same tail with the summary's cap"
    );
    serde_json::from_str::<Value>(&summary).expect("the summary request is valid JSON");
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

    // Phase B: the prompt is 80k and the groups are uneven, so the check
    // after the small group still fits the window (the loop continues
    // without compacting) while the check after the big one does not. Every
    // summary is empty: the loop retries, then stops with a clear error.
    {
        let events = Events::new();
        let mut conversation = opened_conversation();
        let mut model = ScriptModel {
            script: VecDeque::from([big_usage_step(1), big_usage_step(2)]),
            events: events.clone(),
            requests: Vec::new(),
        };
        let mut tools = EchoTools {
            calls: Vec::new(),
            filler: VecDeque::from([1500, 8000]),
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
            3,
            "one transaction, retried to the limit"
        );
        assert_eq!(log.count("compaction/start"), 1);
        assert_eq!(log.count("compaction/end-error"), 1);
        assert_eq!(log.count("compaction/summary"), 0);
        assert_eq!(
            model.requests.len(),
            2,
            "it stopped before the third call"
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
    // window. The run continues and finishes without any checkpoint.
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
            &mut compactor,
            &mut summarizer,
        )
        .expect("the loop continues without compacting");
        assert_eq!(outcome.stop, Stop::Finished);
        assert_eq!(
            summarizer.requests.len(),
            6,
            "two failed transactions of three attempts each"
        );
        assert_eq!(log.count("compaction/end-error"), 2);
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
