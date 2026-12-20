//! The agent loop replayed against a real dsh conversation: 5 model steps,
//! 4 tool calls. The recorded model replies and tool results go in; every
//! request the loop produces must equal dsh's recorded request byte for byte.

use dsh_agent::agent_loop::{
    ApprovalRecord, Model, RetryRecord, SessionLog, Stop, ToolOutcome, Tools, TurnEnd, run,
    run_logged,
};
use dsh_agent::conversation::Conversation;
use dsh_agent::{Message, RequestHead, ToolCall};
use dsh_llm::{Block, Turn, parse_stream};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;

fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    fs::read(&path).unwrap_or_else(|error| panic!("read {path}: {error}"))
}

fn request_fixture(step: usize) -> String {
    String::from_utf8(fixture(&format!("minimal-{step:03}-request.json"))).expect("UTF-8")
}

fn recorded_messages(step: usize) -> Vec<Value> {
    let body: Value = serde_json::from_str(&request_fixture(step)).expect("request JSON");
    body["messages"].as_array().expect("messages").clone()
}

fn head() -> RequestHead {
    let body: Value = serde_json::from_str(&request_fixture(1)).expect("request JSON");
    RequestHead {
        model: body["model"].as_str().expect("model").to_string(),
        max_completion_tokens: body["max_completion_tokens"].as_u64().expect("tokens") as u32,
        reasoning_effort: body["reasoning_effort"].as_str().expect("effort").to_string(),
    }
}

/// The three user messages that open the recorded conversation.
fn opened_conversation() -> Conversation {
    let mut conversation = Conversation::new(&head());
    for message in &recorded_messages(1)[1..] {
        let text = message["content"].as_str().expect("user text");
        conversation.push(&Message::User(text.to_string()));
    }
    conversation
}

/// Checks each request against the recording, then answers with the recorded stream.
struct RecordedModel {
    step: usize,
}

impl Model for RecordedModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.step += 1;
        let expected = request_fixture(self.step);
        if request != expected {
            let (a, b) = (request.as_bytes(), expected.as_bytes());
            let at = a.iter().zip(b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
            let around = |bytes: &[u8]| {
                let end = (at + 60).min(bytes.len());
                String::from_utf8_lossy(&bytes[at.saturating_sub(60).min(end)..end]).into_owned()
            };
            panic!(
                "request {} differs at byte {at}\n built: {}\n  dsh: {}",
                self.step,
                around(a),
                around(b)
            );
        }
        parse_stream(&fixture(&format!("minimal-{:03}-response.raw", self.step)))
    }
}

/// Answers each call with the result dsh recorded for that call id.
struct RecordedTools {
    results: HashMap<String, String>,
    calls: Vec<String>,
}

impl Tools for RecordedTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        self.calls.push(call.name.clone());
        ToolOutcome {
            content: self.results.remove(&call.id).expect("a recorded result, used once"),
            is_error: false,
            approvals: Vec::new(),
        }
    }
}

#[test]
fn recorded_conversation_replays_byte_for_byte() {
    let results = recorded_messages(5)
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            let text = |key: &str| message[key].as_str().expect("tool message").to_string();
            (text("tool_call_id"), text("content"))
        })
        .collect();
    let mut model = RecordedModel { step: 0 };
    let mut tools = RecordedTools { results, calls: Vec::new() };
    let mut conversation = opened_conversation();

    let outcome = run(&mut conversation, &mut model, &mut tools, 10).expect("loop runs");

    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!((outcome.steps, model.step), (5, 5));
    assert_eq!(tools.calls, ["read", "bash", "bash", "bash"]);
    assert!(tools.results.is_empty(), "every recorded result was used");
    let last = parse_stream(&fixture("minimal-005-response.raw")).expect("last reply");
    let text = last.content.iter().find_map(|block| match block {
        Block::Text(text) => Some(text.as_str()),
        _ => None,
    });
    assert_eq!(Some(outcome.text.as_str()), text);
}

/// A model that answers from a list and keeps the requests it received.
struct ScriptedModel {
    turns: Vec<Result<Turn, String>>,
    requests: Vec<String>,
}

impl ScriptedModel {
    fn new(mut turns: Vec<Result<Turn, String>>) -> Self {
        turns.reverse();
        ScriptedModel { turns, requests: Vec::new() }
    }
}

impl Model for ScriptedModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.requests.push(request.to_string());
        self.turns.pop().expect("a scripted turn")
    }
}

/// Echoes the call id and records the order of the calls.
#[derive(Default)]
struct EchoTools(Vec<String>);

impl Tools for EchoTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        self.0.push(call.id.clone());
        ToolOutcome {
            content: format!("result of {}", call.id),
            is_error: false,
            approvals: Vec::new(),
        }
    }
}

fn turn(stop_reason: &str, content: Vec<Block>) -> Result<Turn, String> {
    Ok(Turn { content, stop_reason: stop_reason.to_string(), usage: Value::Null })
}

fn tool_call(id: &str) -> Block {
    Block::ToolCall { id: id.to_string(), name: "bash".to_string(), arguments: "{}".to_string() }
}

#[test]
fn several_calls_in_one_turn_run_in_order() {
    let mut model = ScriptedModel::new(vec![
        turn("toolUse", vec![tool_call("a"), tool_call("b")]),
        turn("stop", vec![Block::Text("done".to_string())]),
    ]);
    let mut tools = EchoTools::default();
    let outcome = run(&mut opened_conversation(), &mut model, &mut tools, 10).expect("loop runs");
    assert_eq!((outcome.stop, outcome.steps, outcome.text.as_str()), (Stop::Finished, 2, "done"));
    assert_eq!(tools.0, ["a", "b"]);
    let request: Value = serde_json::from_str(&model.requests[1]).expect("valid JSON");
    let messages = request["messages"].as_array().expect("messages");
    let ids: Vec<_> = messages[messages.len() - 2..].iter().map(|m| &m["tool_call_id"]).collect();
    assert_eq!(ids, ["a", "b"]);
}

#[test]
fn a_reply_cut_by_the_token_limit_never_runs_its_tools() {
    let mut model = ScriptedModel::new(vec![turn("length", vec![tool_call("cut")])]);
    let mut tools = EchoTools::default();
    let outcome = run(&mut opened_conversation(), &mut model, &mut tools, 10).expect("loop runs");
    assert_eq!((outcome.stop, outcome.steps), (Stop::TokenLimit, 1));
    assert!(tools.0.is_empty());
}

/// Piece 9b point 5: a reply cut by the token limit keeps its text and
/// reasoning — in the session log and in the conversation — but never its
/// tool calls. dsh's assembler drops tool calls that max-token truncation
/// may have cut mid-JSON (packages/llm/llm/src/assembler.ts), so the next
/// request never sees a call without a result.
#[test]
fn a_cut_reply_keeps_its_text_and_drops_its_tool_calls() {
    let mut conversation = opened_conversation();
    let mut model = ScriptedModel::new(vec![Ok(Turn {
        content: vec![
            Block::Reasoning("thinking about the cut".to_string()),
            Block::Text("half a thought".to_string()),
            tool_call("cut"),
        ],
        stop_reason: "length".to_string(),
        usage: Value::Null,
    })]);
    let mut tools = EchoTools::default();
    let mut log = CapturingLog::default();
    let outcome =
        run_logged(&mut conversation, &mut model, &mut tools, 10, &[], &mut log)
            .expect("loop runs");
    assert_eq!(outcome.stop, Stop::TokenLimit);
    assert_eq!(outcome.text, "half a thought");
    assert!(tools.0.is_empty(), "the cut tool call never ran");

    // The logged assistant message carries the text and the reasoning, and
    // no tool-call block.
    let logged = log.replies.last().expect("one logged reply");
    let texts: Vec<&str> = logged
        .content
        .iter()
        .filter_map(|block| match block {
            Block::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["half a thought"], "the logged reply keeps its text");
    assert!(
        !logged
            .content
            .iter()
            .any(|block| matches!(block, Block::ToolCall { .. })),
        "the logged reply drops its tool calls"
    );
    let reasonings: Vec<&str> = logged
        .content
        .iter()
        .filter_map(|block| match block {
            Block::Reasoning(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasonings, ["thinking about the cut"], "the reasoning stays");

    // The conversation's last message is the cut reply without its calls:
    // the next request of the session would see text and empty tool_calls.
    let request: Value =
        serde_json::from_str(conversation.request()).expect("the request is valid JSON");
    let messages = request["messages"].as_array().expect("messages");
    let last = messages.last().expect("a message");
    assert_eq!(last["role"], "assistant");
    assert_eq!(last["content"], "half a thought");
    assert_eq!(last["reasoning_content"], "thinking about the cut");
    assert_eq!(last["tool_calls"], serde_json::json!([]));
    assert!(
        !conversation.request().contains("\"cut\""),
        "the cut call id appears nowhere in the next request"
    );
}

/// Records every logged reply, so a test can check what the session log
/// saw; every other event is ignored.
#[derive(Default)]
struct CapturingLog {
    replies: Vec<Turn>,
}

impl SessionLog for CapturingLog {
    fn turn_start(&mut self, _turn: u64) {}
    fn user_message(&mut self, _turn: u64, _content: &str, _kind: &str) {}
    fn request_header(&mut self) {}
    fn step_start(&mut self, _turn: u64, _step: u64) {}
    fn assistant_message(&mut self, _turn: u64, _step: u64, reply: &Turn) {
        self.replies.push(Turn {
            content: reply.content.clone(),
            stop_reason: reply.stop_reason.clone(),
            usage: reply.usage.clone(),
        });
    }
    fn tool_call(&mut self, _turn: u64, _step: u64, _call: &ToolCall) {}
    fn tool_result(&mut self, _turn: u64, _step: u64, _call_id: &str, _content: &str, _is_error: bool) {}
    fn approval_asked(&mut self, _record: &ApprovalRecord) {}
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
    ) {
    }
    fn llm_retry(&mut self, _turn: u64, _step: u64, _record: &RetryRecord) {}
    fn step_end(&mut self, _turn: u64, _step: u64) {}
    fn turn_end(&mut self, _turn: u64, _end: TurnEnd) {}
}

#[test]
fn the_step_limit_stops_the_loop() {
    let calls = (0..3).map(|n| turn("toolUse", vec![tool_call(&n.to_string())])).collect();
    let mut model = ScriptedModel::new(calls);
    let mut tools = EchoTools::default();
    let outcome = run(&mut opened_conversation(), &mut model, &mut tools, 3).expect("loop runs");
    assert_eq!((outcome.stop, outcome.steps), (Stop::StepLimit, 3));
    assert_eq!(model.requests.len(), 3);
}

#[test]
fn a_model_error_ends_the_loop() {
    let mut model = ScriptedModel::new(vec![Err("connection closed".to_string())]);
    let result = run(&mut opened_conversation(), &mut model, &mut EchoTools::default(), 10);
    assert_eq!(result.err().as_deref(), Some("connection closed"));
}

#[test]
fn asking_twice_for_the_request_gives_the_same_bytes() {
    let mut conversation = opened_conversation();
    let first = conversation.request().to_string();
    assert_eq!(first, request_fixture(1));
    assert_eq!(conversation.request(), first);
}
