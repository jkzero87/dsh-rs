//! The agent loop replayed against a real dsh conversation: 5 model steps,
//! 4 tool calls. The recorded model replies and tool results go in; every
//! request the loop produces must equal dsh's recorded request byte for byte.

use dsh_agent::agent_loop::{
    ApprovalAskInfo, ApprovalRecord, Model, RetryRecord, SessionLog, Stop, ToolOutcome, Tools,
    TurnEnd, run, run_logged, run_logged_from,
};
use dsh_agent::conversation::Conversation;
use dsh_agent::session_log::{SessionWriter, WriterOptions};
use dsh_agent::session_store::{list_sessions, replay_log};
use dsh_agent::{Message, RequestHead, ToolCall};
use dsh_llm::{Block, Turn, parse_stream};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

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
    // The cut reply goes on by itself twice (two automatic continues), then
    // the turn ends at the token limit; across all three cut replies no tool
    // call ran.
    let mut model = ScriptedModel::new(vec![
        turn("length", vec![tool_call("cut")]),
        turn("length", vec![]),
        turn("length", vec![]),
    ]);
    let mut tools = EchoTools::default();
    let outcome = run(&mut opened_conversation(), &mut model, &mut tools, 10).expect("loop runs");
    assert_eq!((outcome.stop, outcome.steps), (Stop::TokenLimit, 3));
    assert!(tools.0.is_empty());
}

/// Piece 9b point 5: a reply cut by the token limit keeps its text and
/// reasoning — in the session log and in the conversation — but never its
/// tool calls. dsh's assembler drops tool calls that max-token truncation
/// may have cut mid-JSON (packages/llm/llm/src/assembler.ts), so the next
/// request never sees a call without a result. The cut reply goes on by
/// itself twice (two empty cut replies end the turn at the limit), and the
/// conversation carries the cut reply and both automatic-continue messages.
#[test]
fn a_cut_reply_keeps_its_text_and_drops_its_tool_calls() {
    let mut conversation = opened_conversation();
    let mut model = ScriptedModel::new(vec![
        Ok(Turn {
            content: vec![
                Block::Reasoning("thinking about the cut".to_string()),
                Block::Text("half a thought".to_string()),
                tool_call("cut"),
            ],
            stop_reason: "length".to_string(),
            usage: Value::Null,
        }),
        turn("length", vec![]),
        turn("length", vec![]),
    ]);
    let mut tools = EchoTools::default();
    let mut log = CapturingLog::default();
    let outcome =
        run_logged(&mut conversation, &mut model, &mut tools, 10, &[], &mut log)
            .expect("loop runs");
    assert_eq!(outcome.stop, Stop::TokenLimit);
    assert_eq!(outcome.text, "", "the last cut reply carries no text");
    assert!(tools.0.is_empty(), "the cut tool call never ran");

    // The logged cut reply carries the text and the reasoning, and
    // no tool-call block.
    let logged = &log.replies[0];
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

    // The conversation carries the cut reply without its calls (the next
    // request would see text and empty tool_calls) and the two automatic
    // continues; the cut call id appears nowhere.
    let request: Value =
        serde_json::from_str(conversation.request()).expect("the request is valid JSON");
    let messages = request["messages"].as_array().expect("messages");
    let cut = messages
        .iter()
        .find(|message| message["role"] == "assistant" && message["content"] == "half a thought")
        .expect("the cut reply sits in the conversation");
    assert_eq!(cut["reasoning_content"], "thinking about the cut");
    assert_eq!(cut["tool_calls"], serde_json::json!([]));
    let continues: Vec<&Value> = messages
        .iter()
        .filter(|message| {
            message["role"] == "user"
                && message["content"]
                    .as_str()
                    .is_some_and(|text| text.contains("take the next action now"))
        })
        .collect();
    assert_eq!(continues.len(), 2, "two automatic continues entered the conversation");
    assert!(
        !conversation.request().contains("\"cut\""),
        "the cut call id appears nowhere in the next request"
    );
}

/// Records every logged reply and user message, so a test can check what
/// the session log saw; the other events are ignored.
#[derive(Default)]
struct CapturingLog {
    replies: Vec<Turn>,
    /// Every `user/message` as `(kind, content)`, in order.
    user_messages: Vec<(String, String)>,
    /// Every `turn/end` as its wire kind, in order.
    turn_ends: Vec<&'static str>,
}

impl SessionLog for CapturingLog {
    fn turn_start(&mut self, _turn: u64) {}
    fn user_message(&mut self, _turn: u64, content: &str, kind: &str) {
        self.user_messages.push((kind.to_string(), content.to_string()));
    }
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
    fn turn_end(&mut self, _turn: u64, end: TurnEnd) {
        let kind = match end {
            TurnEnd::Completed => "completed",
            TurnEnd::MaxTokens => "max-tokens",
            TurnEnd::StepLimit => "step-limit",
            TurnEnd::Error(_) => "error",
            TurnEnd::Aborted => "aborted",
        };
        self.turn_ends.push(kind);
    }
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

// ---------------------------------------------------------------------------
// The automatic continues of a reply cut by the token limit
// ---------------------------------------------------------------------------

/// The exact text of an automatic continue of a cut reply that had text.
const CUT_BASE: &str = "Your last reply was cut by the token limit and nothing after it ran. \
Do not plan again: take the next action now, in a small step.";

fn cut_turn(text: &str) -> Result<Turn, String> {
    turn("length", vec![Block::Text(text.to_string())])
}

fn continues_of(log: &CapturingLog) -> Vec<&str> {
    log.user_messages
        .iter()
        .filter(|(kind, _)| kind == "auto-continue")
        .map(|(_, content)| content.as_str())
        .collect()
}

/// (a) One cut reply, then a normal one: the turn goes on by itself and
/// ends "completed". A cut reply with no text and reasoning carries the end
/// of its notes — the last 1500 characters, cut at a character boundary.
#[test]
fn one_cut_reply_then_a_normal_one_goes_on_by_itself_and_completes() {
    // Part 1: a cut reply with text, then a normal reply.
    let mut conversation = opened_conversation();
    let mut model = ScriptedModel::new(vec![
        cut_turn("half a thought"),
        turn("stop", vec![Block::Text("done".to_string())]),
    ]);
    let mut tools = EchoTools::default();
    let mut log = CapturingLog::default();
    let outcome =
        run_logged(&mut conversation, &mut model, &mut tools, 10, &[], &mut log).expect("loop runs");
    assert_eq!(
        (outcome.stop, outcome.steps, outcome.text.as_str()),
        (Stop::Finished, 2, "done"),
        "the turn went on by itself and completed"
    );
    assert_eq!(model.requests.len(), 2, "one request per step");
    assert!(tools.0.is_empty());
    // The automatic continue: logged with kind "auto-continue" and the exact
    // text, and it sits in the conversation after the cut reply.
    let continues = continues_of(&log);
    assert_eq!(continues, [CUT_BASE], "one logged automatic continue");
    let request: Value = serde_json::from_str(&model.requests[1]).expect("valid JSON");
    let messages = request["messages"].as_array().expect("messages");
    let last = messages.last().expect("a message");
    assert_eq!(last["role"], "user");
    assert_eq!(last["content"], CUT_BASE);
    let second_last = &messages[messages.len() - 2];
    assert_eq!(second_last["role"], "assistant");
    assert_eq!(second_last["content"], "half a thought");
    assert_eq!(log.turn_ends, ["completed"]);

    // Part 2: a cut reply with no text and reasoning carries the end of its
    // notes. The reasoning is longer than 1500 characters and every
    // character is two bytes: taking the last 1500 characters must not cut
    // one in half.
    let reasoning = "ñ".repeat(2000);
    let tail: String = "ñ".repeat(1500);
    let mut conversation = opened_conversation();
    let mut model = ScriptedModel::new(vec![
        Ok(Turn {
            content: vec![Block::Reasoning(reasoning.clone())],
            stop_reason: "length".to_string(),
            usage: Value::Null,
        }),
        turn("stop", vec![Block::Text("done".to_string())]),
    ]);
    let mut log = CapturingLog::default();
    let outcome = run_logged(&mut conversation, &mut model, &mut tools, 10, &[], &mut log)
        .expect("loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    let continues = continues_of(&log);
    assert_eq!(
        continues,
        [format!("{CUT_BASE}\n\nThe end of your notes was:\n{tail}").as_str()],
        "the continue carries the end of the notes"
    );
    // No text: no assistant message was pushed, so the continue is the only
    // message after the opening.
    let request: Value = serde_json::from_str(&model.requests[1]).expect("valid JSON");
    let messages = request["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 5, "opening (4) + the automatic continue");
    assert_eq!(messages[4]["role"], "user");
}

/// (b) Three cut replies in a row: two automatic continues, then the turn
/// ends as today with the token limit.
#[test]
fn three_cut_replies_give_two_continues_then_the_turn_ends_at_the_limit() {
    let mut model = ScriptedModel::new(vec![
        cut_turn("first cut"),
        turn("length", vec![]),
        cut_turn("last cut"),
    ]);
    let mut tools = EchoTools::default();
    let mut log = CapturingLog::default();
    let outcome =
        run_logged(&mut opened_conversation(), &mut model, &mut tools, 10, &[], &mut log)
            .expect("loop runs");
    assert_eq!((outcome.stop, outcome.steps), (Stop::TokenLimit, 3));
    assert_eq!(model.requests.len(), 3, "one request per cut reply");
    let continues = continues_of(&log);
    assert_eq!(
        continues,
        [CUT_BASE, CUT_BASE],
        "exactly two automatic continues, both with the same text"
    );
    assert_eq!(log.turn_ends, ["max-tokens"], "the turn ends at the limit");
    assert_eq!(outcome.text, "last cut", "the last cut reply's text");
}

/// (c) The count is per turn and goes back to 0 after a reply that is not
/// cut: a tool reply inside a turn resets the run, and the next turn of the
/// session starts a fresh run.
#[test]
fn the_continue_count_is_per_turn_and_resets_after_a_reply_that_is_not_cut() {
    // Part 1: cut, tool reply, cut, stop — the tool reply resets the run, so
    // both cuts continue and the turn completes.
    let mut conversation = opened_conversation();
    let mut model = ScriptedModel::new(vec![
        cut_turn("cut one"),
        turn("toolUse", vec![tool_call("t1")]),
        cut_turn("cut two"),
        turn("stop", vec![Block::Text("done".to_string())]),
    ]);
    let mut tools = EchoTools::default();
    let mut log = CapturingLog::default();
    let outcome =
        run_logged(&mut conversation, &mut model, &mut tools, 10, &[], &mut log).expect("loop runs");
    assert_eq!((outcome.stop, outcome.steps), (Stop::Finished, 4));
    assert_eq!(tools.0, ["t1"], "the tool reply ran between the two cuts");
    assert_eq!(
        continues_of(&log).len(),
        2,
        "the reset let the second cut continue as well"
    );
    assert_eq!(log.turn_ends, ["completed"]);

    // Part 2: the next turn of the same session starts at 0 — one cut and a
    // normal reply complete, even though the previous turn spent its two.
    let mut model = ScriptedModel::new(vec![
        cut_turn("cut after"),
        turn("stop", vec![Block::Text("next turn".to_string())]),
    ]);
    let mut tools = EchoTools::default();
    let mut log = CapturingLog::default();
    let outcome = run_logged_from(&mut conversation, &mut model, &mut tools, 10, 2, &[], &mut log)
        .expect("loop runs");
    assert_eq!((outcome.stop, outcome.steps), (Stop::Finished, 2));
    assert_eq!(
        continues_of(&log),
        [CUT_BASE],
        "the fresh turn continued its cut reply once"
    );
    assert_eq!(log.turn_ends, ["completed"]);
}

/// (f) A cut reply that had tool calls: none of them runs.
#[test]
fn a_cut_reply_that_had_tool_calls_runs_none_of_them() {
    let mut model = ScriptedModel::new(vec![
        turn(
            "length",
            vec![
                Block::Text("half a thought".to_string()),
                tool_call("cut1"),
                tool_call("cut2"),
            ],
        ),
        turn("stop", vec![Block::Text("done".to_string())]),
    ]);
    let mut tools = EchoTools::default();
    let outcome = run(&mut opened_conversation(), &mut model, &mut tools, 10).expect("loop runs");
    assert_eq!(
        (outcome.stop, outcome.steps, outcome.text.as_str()),
        (Stop::Finished, 2, "done")
    );
    assert!(tools.0.is_empty(), "none of the cut reply's calls ran");
    assert!(
        !model.requests[1].contains("cut1") && !model.requests[1].contains("cut2"),
        "the cut call ids appear nowhere in the next request"
    );
}

/// The three session_store rules for the loop's `auto-continue` message: a
/// log with one automatic continue replays it into the conversation like
/// the live one, never titles the session, and never keeps it in the ledger
/// of user-typed messages.
#[test]
fn an_auto_continue_message_replays_without_titling_or_ledgering() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("dsh-rs-auto-continue-{nanos}"));
    fs::create_dir_all(&root).unwrap();

    let mut writer = SessionWriter::open(WriterOptions {
        sessions_root: Some(&root),
        cwd: Path::new("/home/jkzero/dsh-rs"),
        model: "qwen4-35b-a3b-nvfp4",
        reasoning_effort: "low",
        max_completion_tokens: 32768,
        session_id: None,
    });
    writer.turn_start(1);
    writer.user_message(1, "the real question", "user");
    writer.user_message(1, CUT_BASE, "auto-continue");
    writer.turn_end(1, TurnEnd::Completed);
    let path = writer.path().expect("the log was written").to_path_buf();
    drop(writer);

    // Replay: the automatic continue is in the conversation, right after the
    // user message, like the live one; the ledger holds only what the user
    // typed.
    let replay = replay_log(&path).expect("the log replays");
    let users: Vec<&str> = replay
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::User(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        users,
        ["the real question", CUT_BASE],
        "the automatic continue replays into the conversation like the live one"
    );
    let ledger: Vec<&str> = replay
        .user_ledger
        .entries()
        .iter()
        .map(|entry| entry.text.as_str())
        .collect();
    assert_eq!(
        ledger, ["the real question"],
        "the automatic continue is never kept as a message typed by the user"
    );

    // Title: the automatic continue never titles; the real question does.
    let entries = list_sessions(&root, None).entries;
    assert_eq!(entries.len(), 1, "one session under the root");
    assert_eq!(
        entries[0].title, "the real question",
        "the automatic continue never titles the session"
    );
}
