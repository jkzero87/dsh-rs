//! The session log of a run (piece 8 step 11): the replayed conversation
//! written through the real `SessionWriter` must come out dsh-shaped, in
//! dsh's event order, with continuous seq numbers; a model error mid-run
//! must keep the log and end the turn with dsh's error reason.
//!
//! The layout is checked against dsh's own rules: the session directory is
//! `<root>/<projectKey(cwd)>/session-<uuid>/session.v4.jsonl`, directories
//! 0700 and the file 0600.

use dsh_agent::agent_loop::{
    Model, SessionLog, Stop, ToolOutcome, Tools, TurnEnd, run_logged, run_logged_compacting,
};
use dsh_agent::compaction::{
    MASK_HEAD_CHARS, MASK_THRESHOLD_CHARS, PRUNE_HEAD_CHARS, PRUNE_THRESHOLD_CHARS, PRUNE_TAIL_CHARS,
    Compactor, CONTEXT_WINDOW, Summarizer, mask_text, prune_text,
};
use dsh_agent::conversation::Conversation;
use dsh_agent::forget::cut_text;
use dsh_agent::live::OpeningMessage;
use dsh_agent::notebook::Notebook;
use dsh_agent::read_output::render_read;
use dsh_agent::session_log::{SessionWriter, WriterOptions};
use dsh_agent::session_store::replay_log;
use dsh_agent::{Message, RequestHead, ToolCall};
use dsh_llm::{Block, Turn, parse_stream};
use dsh_protocol::{EventData, Record, parse_line};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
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
/// The replay passes them all as kind "user": this test replays raw user
/// messages, not the opening conversation builder.
fn opening_messages() -> Vec<OpeningMessage> {
    recorded_messages(1)[1..]
        .iter()
        .map(|message| OpeningMessage {
            text: message["content"].as_str().expect("user text").to_string(),
            kind: "user",
        })
        .collect()
}

/// Checks each request against the recording, then answers with the recorded stream.
struct RecordedModel {
    step: usize,
}

impl Model for RecordedModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.step += 1;
        let expected = request_fixture(self.step);
        assert_eq!(request, expected, "request {} differs from the recording", self.step);
        parse_stream(&fixture(&format!("minimal-{:03}-response.raw", self.step)))
    }
}

/// Answers each call with the result dsh recorded for that call id.
struct RecordedTools {
    results: HashMap<String, String>,
}

impl Tools for RecordedTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        ToolOutcome {
            content: self.results.remove(&call.id).expect("a recorded result, used once"),
            is_error: false,
            approvals: Vec::new(),
        }
    }
}

/// A model that answers from a list.
struct ScriptedModel {
    turns: Vec<Result<Turn, String>>,
}

impl ScriptedModel {
    fn new(mut turns: Vec<Result<Turn, String>>) -> Self {
        turns.reverse();
        ScriptedModel { turns }
    }
}

impl Model for ScriptedModel {
    fn turn(&mut self, _request: &str) -> Result<Turn, String> {
        self.turns.pop().expect("a scripted turn")
    }
}

/// Echoes the call id.
#[derive(Default)]
struct EchoTools;

impl Tools for EchoTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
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

/// The cached tokens of a recorded stream, as the writer would see them:
/// `None` when the stream reports no cache reads (the writer omits the key).
fn fixture_cache(step: usize) -> Option<u64> {
    let text = String::from_utf8(fixture(&format!("minimal-{step:03}-response.raw"))).unwrap();
    let mut cached = None;
    for line in text.lines() {
        let Some(payload) = line.strip_prefix("data: ") else { continue };
        let Ok(chunk) = serde_json::from_str::<Value>(payload) else { continue };
        if let Some(value) = chunk["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64() {
            cached = Some(value);
        }
    }
    cached.filter(|value| *value > 0)
}

/// A temp folder that removes itself when the test ends, even on failure.
struct TempFolder(PathBuf);

impl TempFolder {
    fn new(path: PathBuf) -> Self {
        TempFolder(path)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TempFolder {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for TempFolder {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for TempFolder {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl std::fmt::Debug for TempFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

/// A unique temp root for one test; the folder is removed when the test
/// ends, also when it fails.
fn temp_root(name: &str) -> TempFolder {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root =
        std::env::temp_dir().join(format!("dsh-rs-session-log-{name}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    TempFolder::new(root)
}

fn writer_options<'a>(root: &'a Path) -> WriterOptions<'a> {
    WriterOptions {
        sessions_root: Some(root),
        // Not a real directory on this machine: the log only records the
        // path, and dsh's projectKey rules are what the layout check needs.
        cwd: Path::new("/home/jkzero/dsh-rs"),
        model: "qwen4-35b-a3b-nvfp4",
        reasoning_effort: "low",
        max_completion_tokens: 32768,
        session_id: None,
    }
}

/// The one session directory under the temp root, and its log file.
fn sole_session(root: &Path) -> (PathBuf, PathBuf) {
    let project = root.join("--home-jkzero-dsh-rs--");
    assert!(project.is_dir(), "the project directory exists: {project:?}");
    let mut sessions: Vec<PathBuf> =
        fs::read_dir(&project).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(sessions.len(), 1, "exactly one session directory under {project:?}");
    let session = sessions.pop().unwrap();
    assert!(
        session.file_name().unwrap().to_string_lossy().starts_with("session-"),
        "the session directory is named after the session id: {session:?}"
    );
    let file = session.join("session.v4.jsonl");
    assert!(file.is_file(), "the log file exists: {file:?}");
    (session, file)
}

/// Every line of the log, parsed; the header separate from the events.
fn read_log(file: &Path) -> (dsh_protocol::SessionHeader, Vec<dsh_protocol::Event>) {
    let text = fs::read_to_string(file).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(!lines.is_empty(), "the log is not empty");
    let header = match parse_line(lines[0]).expect("line 0 parses") {
        Record::Header(header) => *header,
        other => panic!("line 0 is not a header: {other:?}"),
    };
    let events = lines[1..]
        .iter()
        .enumerate()
        .map(|(index, line)| match parse_line(line) {
            Ok(Record::Event(event)) => *event,
            Ok(other) => panic!("line {} is not an event: {other:?}", index + 2),
            Err(error) => panic!("line {} does not parse: {error}", index + 2),
        })
        .collect();
    (header, events)
}

#[test]
fn the_replay_run_writes_a_dsh_shaped_log() {
    let root = temp_root("replay");
    let opening = opening_messages();
    assert_eq!(opening.len(), 3);

    // The expected calls and results, straight from the recording.
    let calls: Vec<(String, String, String)> = recorded_messages(5)
        .iter()
        .filter(|message| message["role"] == "assistant")
        .filter_map(|message| message["tool_calls"].as_array().cloned())
        .flatten()
        .map(|call| {
            let text = |key: &str| call[key].as_str().expect("tool call field").to_string();
            let arguments = call["function"]["arguments"].as_str().expect("arguments").to_string();
            let name = call["function"]["name"].as_str().expect("name").to_string();
            (text("id"), name, arguments)
        })
        .collect();
    assert_eq!(calls.len(), 4);
    let results: HashMap<String, String> = recorded_messages(5)
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            let text = |key: &str| message[key].as_str().expect("tool message").to_string();
            (text("tool_call_id"), text("content"))
        })
        .collect();
    assert_eq!(results.len(), 4);
    let expected_results = results.clone();

    let mut conversation = Conversation::new(&head());
    for message in &opening {
        conversation.push(&Message::User(message.text.clone()));
    }

    let mut writer = SessionWriter::open(writer_options(&root));
    let path = writer.path().expect("the log opened").to_path_buf();
    let outcome = run_logged(
        &mut conversation,
        &mut RecordedModel { step: 0 },
        &mut RecordedTools { results },
        10,
        &opening,
        &mut writer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!(outcome.steps, 5);
    drop(writer);

    // The layout: <root>/<projectKey(cwd)>/session-<uuid>/session.v4.jsonl,
    // directories 0700 and the file 0600.
    let (session, file) = sole_session(&root);
    assert_eq!(file, path);
    assert_eq!(fs::metadata(&session).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);

    let (header, events) = read_log(&file);
    assert_eq!(header.version, 4);
    assert!(header.id.starts_with("session-"));
    assert_eq!(header.cwd.as_deref(), Some("/home/jkzero/dsh-rs"));
    assert!(!header.is_seeded);
    assert_eq!(header.delegation_depth, Some(0));
    assert!(header.parent_session.is_none());
    assert!(header.origin.is_none());
    assert!(header.agent_preset.is_none());
    assert_eq!(
        header.keys,
        ["type", "version", "id", "createdAt", "cwd", "isSeeded", "delegationDepth"]
    );

    // The event sequence, in dsh's order: turn/start; the first step carries
    // the inbox user messages and the request header; each tool step is
    // step/start, assistant/message, tool/call, tool/result, step/end; the
    // last step has no calls; turn/end closes.
    let expected = [
        "turn/start",
        "step/start", "user/message", "user/message", "user/message", "request/header",
        "assistant/message", "tool/call", "tool/result", "step/end",
        "step/start", "assistant/message", "tool/call", "tool/result", "step/end",
        "step/start", "assistant/message", "tool/call", "tool/result", "step/end",
        "step/start", "assistant/message", "tool/call", "tool/result", "step/end",
        "step/start", "assistant/message", "step/end",
        "turn/end",
    ];
    assert_eq!(events.len(), expected.len());
    for (index, (event, ty)) in events.iter().zip(expected).enumerate() {
        assert_eq!(event.ty, ty, "event {index}");
        assert_eq!(event.seq, index as u64, "seq is continuous from 0");
        assert_eq!(event.top_keys, ["type", "seq", "time", "data"], "envelope keys");
    }

    // turn/start and the first step.
    match &events[0].data {
        EventData::TurnStart(data) => {
            assert_eq!(data.turn, 1);
            assert_eq!(data.keys, ["turn"]);
        }
        other => panic!("event 0: {other:?}"),
    }
    match &events[1].data {
        EventData::StepStart(data) => {
            assert_eq!((data.turn, data.step), (1, 1));
        }
        other => panic!("event 1: {other:?}"),
    }

    // The three user messages, in order.
    for (offset, message) in opening.iter().enumerate() {
        match &events[2 + offset].data {
            EventData::UserMessage(data) => {
                assert_eq!(data.role, "user");
                assert_eq!(data.content[0]["type"], "text");
                assert_eq!(data.content[0]["text"], message.text);
                assert_eq!(data.source, serde_json::json!({"kind": "user"}));
                assert!(!data.id.is_empty());
                assert_eq!(data.keys, ["content", "source", "role", "id"]);
            }
            other => panic!("event {}: {other:?}", 2 + offset),
        }
    }

    // request/header: the config without a provider, the tools in dsh's
    // entry shape, and the initial reason. No typed variant exists for this
    // event, so it stays as raw JSON.
    match &events[5].data {
        EventData::Unknown(data) => {
            assert_eq!(events[5].data_keys, ["header", "reason"]);
            let config = &data["header"]["config"];
            assert_eq!(config["model"], "qwen4-35b-a3b-nvfp4");
            assert_eq!(config["reasoningEffort"], "low");
            assert_eq!(config["maxTokens"], 32768);
            assert_eq!(
                config.as_object().unwrap().keys().collect::<Vec<_>>(),
                ["model", "reasoningEffort", "maxTokens"]
            );
            let tools = data["header"]["tools"].as_array().expect("tools");
            assert_eq!(tools.len(), 7);
            for tool in tools {
                assert_eq!(
                    tool.as_object().unwrap().keys().collect::<Vec<_>>(),
                    ["name", "description", "parameters"]
                );
            }
            assert_eq!(data["reason"], "initial");
        }
        other => panic!("event 5: {other:?}"),
    }

    // Each tool step: the assistant message, the call, the result. The
    // recorded replies carry reasoning and a tool call; step 2 also carries
    // a text block, in the order the stream produced them.
    let tool_steps = [6usize, 11, 16, 21];
    let expected_types = [
        vec!["reasoning", "tool-call"],
        vec!["reasoning", "text", "tool-call"],
        vec!["reasoning", "tool-call"],
        vec!["reasoning", "tool-call"],
    ];
    for (index, step) in tool_steps.iter().enumerate() {
        let call = &calls[index];
        match &events[*step].data {
            EventData::AssistantMessage(data) => {
                assert_eq!((data.turn, data.step), (1, index as u64 + 1));
                assert_eq!(data.message["role"], "assistant");
                assert_eq!(data.message["source"]["kind"], "model");
                assert_eq!(data.message["source"]["model"], "qwen4-35b-a3b-nvfp4");
                assert!(!data.message["id"].as_str().unwrap().is_empty());
                let content = data.message["content"].as_array().expect("content");
                let types: Vec<&str> =
                    content.iter().map(|b| b["type"].as_str().expect("block type")).collect();
                assert_eq!(types, expected_types[index], "block order of step {}", index + 1);
                let call_block = content
                    .iter()
                    .find(|b| b["type"] == "tool-call")
                    .expect("a tool-call block");
                assert_eq!(call_block["id"], call.0);
                assert_eq!(call_block["name"], call.1);
                assert_eq!(call_block["arguments"], call.2);
                let usage = data.usage.as_ref().expect("the reply carries usage");
                assert!(usage.input_tokens > 0);
                assert!(usage.output_tokens > 0);
                // Steps 2 to 4 read the prompt from cache; step 1 does not.
                let expected_cache = fixture_cache(index + 1);
                assert_eq!(usage.cache_read_tokens, expected_cache);
                let total = usage.extra.get("totalTokens").and_then(Value::as_u64).expect("totalTokens");
                assert_eq!(
                    usage.input_tokens + usage.output_tokens + usage.cache_read_tokens.unwrap_or(0),
                    total
                );
                let expected_keys: Vec<String> = if expected_cache.is_some() {
                    ["inputTokens", "outputTokens", "totalTokens", "cacheReadTokens"]
                        .map(String::from)
                        .to_vec()
                } else {
                    ["inputTokens", "outputTokens", "totalTokens"].map(String::from).to_vec()
                };
                assert_eq!(usage.keys, expected_keys);
                assert_eq!(data.stream, serde_json::json!([]));
                assert_eq!(data.interrupted, None);
                assert_eq!(data.keys, ["turn", "step", "message", "usage", "stream"]);
            }
            other => panic!("event {step}: {other:?}"),
        }
        match &events[*step + 1].data {
            EventData::ToolCall(data) => {
                assert_eq!((data.turn, data.step), (1, index as u64 + 1));
                assert_eq!((data.call_id.as_str(), data.name.as_str()), (call.0.as_str(), call.1.as_str()));
                assert_eq!(data.arguments, call.2);
                assert_eq!(data.keys, ["turn", "step", "callId", "name", "arguments"]);
            }
            other => panic!("event {}: {other:?}", *step + 1),
        }
        match &events[*step + 2].data {
            EventData::ToolResult(data) => {
                assert_eq!((data.turn, data.step), (1, index as u64 + 1));
                assert_eq!(data.message["role"], "tool");
                assert_eq!(data.message["toolCallId"], call.0);
                assert_eq!(data.message["source"]["kind"], "tool");
                assert_eq!(data.message["source"]["callId"], call.0);
                assert_eq!(data.message["content"][0]["type"], "text");
                let expected = expected_results.get(&call.0).expect("a recorded result");
                assert_eq!(data.message["content"][0]["text"], *expected);
                assert!(data.error.is_none());
                assert!(data.meta.is_none());
                assert_eq!(data.keys, ["turn", "step", "message"]);
            }
            other => panic!("event {}: {other:?}", *step + 2),
        }
        match &events[*step + 3].data {
            EventData::StepEnd(data) => {
                assert_eq!((data.turn, data.step), (1, index as u64 + 1));
            }
            other => panic!("event {}: {other:?}", *step + 3),
        }
    }

    // The last step: reasoning and the final text, no calls.
    match &events[26].data {
        EventData::AssistantMessage(data) => {
            assert_eq!((data.turn, data.step), (1, 5));
            let content = data.message["content"].as_array().expect("content");
            let types: Vec<&str> =
                content.iter().map(|b| b["type"].as_str().expect("block type")).collect();
            assert_eq!(types, ["reasoning", "text"]);
            assert!(!content[1]["text"].as_str().unwrap().is_empty());
        }
        other => panic!("event 26: {other:?}"),
    }

    // turn/end: completed, the reason with only its kind.
    match &events[28].data {
        EventData::TurnEnd(data) => {
            assert_eq!(data.turn, 1);
            assert_eq!(data.reason.kind, "completed");
            assert!(data.reason.extra.is_empty());
            assert_eq!(data.reason.keys, ["kind"]);
            assert_eq!(data.keys, ["turn", "reason"]);
        }
        other => panic!("event 28: {other:?}"),
    }

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_mid_run_error_keeps_the_log_and_ends_the_turn_with_the_error() {
    let root = temp_root("error");
    let opening = vec![OpeningMessage {
        text: "the task".to_string(),
        kind: "user",
    }];

    let mut conversation = Conversation::new(&head());
    conversation.push(&Message::User(opening[0].text.clone()));

    let mut writer = SessionWriter::open(writer_options(&root));
    let path = writer.path().expect("the log opened").to_path_buf();
    let mut model = ScriptedModel::new(vec![
        turn("toolUse", vec![tool_call("a")]),
        Err("connection closed".to_string()),
    ]);
    let error = run_logged(
        &mut conversation,
        &mut model,
        &mut EchoTools,
        10,
        &opening,
        &mut writer,
    )
    .expect_err("the model error ends the loop");
    assert_eq!(error, "connection closed");
    drop(writer);

    let (_, file) = sole_session(&root);
    assert_eq!(file, path);
    let (header, events) = read_log(&file);
    assert_eq!(header.version, 4);

    // The events up to the error survive: the first step ran one call, then
    // the second step failed at the model. dsh closes the failed step and
    // ends the turn with the error as the reason.
    let expected = [
        "turn/start",
        "step/start", "user/message", "request/header",
        "assistant/message", "tool/call", "tool/result", "step/end",
        "step/start", "step/end",
        "turn/end",
    ];
    assert_eq!(events.len(), expected.len());
    for (index, (event, ty)) in events.iter().zip(expected).enumerate() {
        assert_eq!(event.ty, ty, "event {index}");
        assert_eq!(event.seq, index as u64, "seq is continuous from 0");
    }

    // The first step's reply carries no usable usage, so the key is omitted.
    match &events[4].data {
        EventData::AssistantMessage(data) => {
            assert!(data.usage.is_none(), "no usable usage in the scripted reply");
            assert_eq!(data.keys, ["turn", "step", "message", "stream"]);
            let content = data.message["content"].as_array().expect("content");
            assert_eq!(content.len(), 1);
            assert_eq!(content[0]["type"], "tool-call");
        }
        other => panic!("event 4: {other:?}"),
    }
    match &events[6].data {
        EventData::ToolResult(data) => {
            assert_eq!(data.message["content"][0]["text"], "result of a");
        }
        other => panic!("event 6: {other:?}"),
    }

    // turn/end: the error reason with dsh's message and UNKNOWN code.
    match &events[10].data {
        EventData::TurnEnd(data) => {
            assert_eq!(data.turn, 1);
            assert_eq!(data.reason.kind, "error");
            assert_eq!(data.reason.keys, ["kind", "error"]);
            let error = &data.reason.extra["error"];
            assert_eq!(error["message"], "connection closed");
            assert_eq!(error["code"], "UNKNOWN");
        }
        other => panic!("event 10: {other:?}"),
    }

    fs::remove_dir_all(&root).unwrap();
}

// ---------------------------------------------------------------------------
// Piece 10 step 4b: the client's sessionId becomes the log id when it has
// the `session-<uuid v4>` form; anything else leaves the id to the writer.
// ---------------------------------------------------------------------------

#[test]
fn is_session_v4_id_accepts_only_the_uuid_form() {
    use dsh_agent::session_log::is_session_v4_id;
    // The app's own id shape: lowercase, version 4, variant 8/9/a/b.
    assert!(is_session_v4_id("session-550e8400-e29b-41d4-a716-446655440000"));
    assert!(is_session_v4_id("session-00000000-0000-4000-8000-000000000000"));
    assert!(is_session_v4_id("session-ffffffff-ffff-4fff-bfff-ffffffffffff"));
    // Not the form: no prefix, wrong length, non-hex, wrong version,
    // wrong variant, uppercase.
    assert!(!is_session_v4_id("550e8400-e29b-41d4-a716-446655440000"));
    assert!(!is_session_v4_id("app-550e8400-e29b-41d4-a716-446655440000"));
    assert!(!is_session_v4_id("session-550e8400-e29b-41d4-a716-44665544000"));
    assert!(!is_session_v4_id("session-550e8400-e29b-41d4-a716-4466554400000"));
    assert!(!is_session_v4_id("session-550e8400-e29b-41d4-a716-44665544000g"));
    assert!(!is_session_v4_id("session-550e8400-e29b-31d4-a716-446655440000"));
    assert!(!is_session_v4_id("session-550e8400-e29b-41d4-c716-446655440000"));
    assert!(!is_session_v4_id("session-550E8400-e29b-41D4-A716-446655440000"));
    assert!(!is_session_v4_id("session-"));
    assert!(!is_session_v4_id(""));
}

#[test]
fn the_client_session_id_of_uuid_form_becomes_the_log_id() {
    let root = temp_root("client-id-kept");
    let sent = "session-550e8400-e29b-41d4-a716-446655440000";
    let mut options = writer_options(&root);
    options.session_id = Some(sent);
    let writer = SessionWriter::open(options);
    assert!(writer.path().is_some(), "the log opened");
    let (session, file) = sole_session(&root);
    // The directory carries the sent id (encoded), the header too.
    assert!(
        session.file_name().unwrap().to_string_lossy().contains("550e8400"),
        "the session directory carries the sent id: {session:?}"
    );
    let (header, _events) = read_log(&file);
    assert_eq!(header.id, sent, "the header id is the one the client sent");
    assert!(writer.path().is_some());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_plain_client_session_id_gets_a_fresh_uuid_log_id() {
    let root = temp_root("client-id-replaced");
    // The app's old shape ("app-<millis>") and a near miss both leave the
    // id to the writer: a fresh `session-<uuid v4>`.
    for sent in ["app-1734576000000", "session-not-a-uuid", ""] {
        let mut options = writer_options(&root);
        options.session_id = if sent.is_empty() {
            None
        } else {
            Some(sent)
        };
        let writer = SessionWriter::open(options);
        assert!(writer.path().is_some(), "the log opened for {sent:?}");
    }
    let mut ids: Vec<String> = Vec::new();
    for entry in fs::read_dir(root.join("--home-jkzero-dsh-rs--")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        ids.push(name);
    }
    assert_eq!(ids.len(), 3, "three logs under the project directory");
    for id in &ids {
        // The writer mints its own id for every non-conforming value.
        assert!(
            id.starts_with("session-"),
            "the directory id is a fresh session id: {id}"
        );
    }
    let unique: HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), 3, "the three fresh ids differ");
    fs::remove_dir_all(&root).unwrap();
}

// ---------------------------------------------------------------------------
// Piece 9c: the resume rebuild of a rewritten tool result. The log keeps the
// full original tool/result and carries the rewrite as a `compaction/prune`
// event with the mode and the character budgets, so a resumed session
// rebuilds the rewritten message — and its next request, byte-identically.
// ---------------------------------------------------------------------------

/// Removes the `mode` key from every `compaction/prune` data object in one
/// log line, and reports whether it removed one: the shape a log written
/// before masking existed has.
fn strip_mode_from_prune_events(value: &mut Value) -> bool {
    let mut removed = false;
    match value {
        Value::Object(map) => {
            if map.contains_key("shadowedRange") && map.remove("mode").is_some() {
                removed = true;
            }
            for inner in map.values_mut() {
                if strip_mode_from_prune_events(inner) {
                    removed = true;
                }
            }
        }
        Value::Array(items) => {
            for inner in items {
                if strip_mode_from_prune_events(inner) {
                    removed = true;
                }
            }
       }
        _ => {}
    }
    removed
}

/// Drives a real `SessionWriter` through one two-step turn whose first tool
/// result the pre-call rewrite rewrote: the log keeps the original result
/// and carries the rewrite as a `compaction/prune` event with `mode`,
/// `headChars` and `tailChars`. Returns the log file and the original
/// result's content.
fn write_pruned_session_log(root: &Path, original: &str, second: &str, head: u64, tail: u64, mode: &str) -> PathBuf {
    let opening = [
        OpeningMessage { text: "the task".to_string(), kind: "user" },
        OpeningMessage { text: "the context".to_string(), kind: "user" },
        OpeningMessage { text: "the time".to_string(), kind: "user" },
    ];
    let mut writer = SessionWriter::open(writer_options(root));
    let path = writer.path().expect("the log opened").to_path_buf();
    writer.turn_start(1);
    for message in &opening {
        writer.user_message(1, &message.text, "user");
    }
    writer.request_header();
    writer.step_start(1, 1);
    writer.assistant_message(
        1,
        1,
        &Turn {
            content: vec![
                Block::Text("working on 1".to_string()),
                Block::ToolCall {
                    id: "call-1".to_string(),
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            ],
            stop_reason: "toolUse".to_string(),
            usage: Value::Null,
        },
    );
    writer.tool_call(
        1,
        1,
        &ToolCall { id: "call-1".to_string(), name: "bash".to_string(), arguments: "{}".to_string() },
    );
    writer.tool_result(1, 1, "call-1", original, false);
    writer.step_end(1, 1);
    writer.step_start(1, 2);
    writer.assistant_message(
        1,
        2,
        &Turn {
            content: vec![
                Block::Text("working on 2".to_string()),
                Block::ToolCall {
                    id: "call-2".to_string(),
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            ],
            stop_reason: "toolUse".to_string(),
            usage: Value::Null,
        },
    );
    writer.tool_call(
        1,
        2,
        &ToolCall { id: "call-2".to_string(), name: "bash".to_string(), arguments: "{}".to_string() },
    );
    writer.tool_result(1, 2, "call-2", second, false);
    writer.step_end(1, 2);
    // The rewrite of the first result (message index 4: the three openings,
    // the first assistant reply, then the result), then the next prompt.
    writer.compaction_prune(4, 1234, head, tail, mode);
    writer.user_message(1, "both read", "user");
    writer.turn_end(1, TurnEnd::Completed);
    drop(writer);
    path
}

/// The live conversation the log above stands for: the same messages, with
/// the first result already rewritten the way the pre-call pass rewrote it.
fn live_pruned_conversation(original: &str, second: &str, rewrite: impl Fn(&str) -> String) -> Conversation {
    let mut conversation = Conversation::new(&head());
    for text in ["the task", "the context", "the time"] {
        conversation.push(&Message::User(text.to_string()));
    }
    conversation.push(&Message::Assistant {
        content: Some("working on 1".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-1".to_string(),
            name: "bash".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    conversation.push(&Message::ToolResult {
        content: rewrite(original),
        tool_call_id: "call-1".to_string(),
    });
    conversation.push(&Message::Assistant {
        content: Some("working on 2".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-2".to_string(),
            name: "bash".to_string(),
            arguments: "{}".to_string(),
        }],
    });
    conversation.push(&Message::ToolResult {
        content: second.to_string(),
        tool_call_id: "call-2".to_string(),
    });
    conversation.push(&Message::User("both read".to_string()));
    conversation
}

#[test]
fn a_resumed_session_rebuilds_a_masked_result_byte_identically() {
    let root = temp_root("resume-mask");
    let original = "x".repeat(2000);
    let second = "y".repeat(200);
    let file = write_pruned_session_log(
        &root,
        &original,
        &second,
        MASK_HEAD_CHARS as u64,
        0,
        "mask",
    );

    // The live side: the conversation with the masked result, as the loop
    // left it. Its request is what the next call would have sent.
    let mut live = live_pruned_conversation(&original, &second, |content| {
        mask_text(content, MASK_HEAD_CHARS)
    });
    let live_request = live.request().to_string();

    // The resumed side: the log replays, the prune event rebuilds the
    // masked result from the mode and the head budget, and the next request
    // comes out byte-identical.
    let replay = replay_log(&file).expect("the log replays");
    assert_eq!(replay.messages.len(), 8, "eight messages rebuilt");
    let rebuilt = match &replay.messages[4] {
        Message::ToolResult { content, tool_call_id } => {
            assert_eq!(tool_call_id, "call-1");
            content
        }
        other => panic!("message 4 is not a tool result: {:?}", std::mem::discriminant(other)),
    };
    assert_eq!(
        rebuilt,
        &mask_text(&original, MASK_HEAD_CHARS),
        "the masked result is rebuilt from the mode and the head budget"
    );
    let mut resumed = Conversation::new(&head());
    for message in &replay.messages {
        resumed.push(message);
    }
    assert_eq!(
        resumed.request(),
        live_request,
        "the resumed session's next request is byte-identical"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_old_prune_event_without_mode_still_rebuilds_as_a_trim() {
    let root = temp_root("resume-old-prune");
    let original = "x".repeat(5000);
    let second = "y".repeat(200);
    let file = write_pruned_session_log(
        &root,
        &original,
        &second,
        PRUNE_HEAD_CHARS as u64,
        PRUNE_TAIL_CHARS as u64,
        "trim",
    );

    // The log as it was written before masking existed: the same event
    // without the mode key.
    let text = fs::read_to_string(&file).unwrap();
    let mut stripped = String::new();
    let mut prunes = 0;
    for line in text.lines() {
        let mut value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                stripped.push_str(line);
                stripped.push('\n');
                continue;
            }
        };
        if strip_mode_from_prune_events(&mut value) {
            prunes += 1;
            stripped.push_str(&serde_json::to_string(&value).expect("re-serialize"));
        } else {
            stripped.push_str(line);
        }
        stripped.push('\n');
    }
    assert_eq!(prunes, 1, "the log carried one prune event to strip");
    fs::write(&file, stripped).unwrap();

    // The replay reads the mode-less event as the trim it was: the app
    // keeps reading old logs.
    let replay = replay_log(&file).expect("the mode-less log replays");
    let rebuilt = match &replay.messages[4] {
        Message::ToolResult { content, .. } => content,
        other => panic!("message 4 is not a tool result: {:?}", std::mem::discriminant(other)),
    };
    assert_eq!(
        rebuilt,
        &prune_text(&original, PRUNE_HEAD_CHARS, PRUNE_TAIL_CHARS),
        "the mode-less event rebuilds as a trim"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_interrupted_reasoning_reply_rebuilds_on_resume() {
    let root = temp_root("interrupted-rebuild");
    let mut writer = SessionWriter::open(writer_options(&root));
    let path = writer.path().expect("the log opened").to_path_buf();
    writer.turn_start(1);
    writer.user_message(1, "the task", "user");
    writer.request_header();
    writer.step_start(1, 1);
    // The interrupted turn: the model streamed reasoning, the user stopped
    // it before any text. The loop pushed the partial reply into the
    // conversation (end_interrupted) and logged it with interrupted: true.
    writer.assistant_interrupted(1, 1, "thinking hard", "");
    writer.step_end(1, 1);
    writer.turn_end(1, TurnEnd::Aborted);
    drop(writer);

    let replay = replay_log(&path).expect("the log replays");
    assert_eq!(
        replay.messages.len(),
        2,
        "the interrupted reply is a conversation message, like the loop's push"
    );
    match &replay.messages[1] {
        Message::Assistant {
            content,
            reasoning_content,
            tool_calls,
        } => {
            assert_eq!(*content, None, "no text: the partial carried reasoning alone");
            assert_eq!(reasoning_content, "thinking hard");
            assert!(tool_calls.is_empty(), "an interrupted partial carries no calls");
        }
        other => panic!(
            "message 1 is not an assistant message: {:?}",
            std::mem::discriminant(other)
        ),
    }
}

/// The summarizer of a run that never compacts: it must never be asked.
struct NoSummary;

impl Summarizer for NoSummary {
    fn summarize(&mut self, _request: &str) -> Result<Turn, String> {
        panic!("the summarizer was asked: the run compacted unexpectedly")
    }
}

/// The context count (this task): a scripted run with a compactor logs one
/// `context/parts` event per model reply — the reply's real usage priced
/// over the request the reply answered — and a resumed session reads the
/// log without errors and rebuilds the same request, byte for byte.
#[test]
fn the_run_logs_one_context_parts_per_reply_and_resumes_byte_identical() {
    let root = temp_root("context-parts");
    let opening = vec![
        OpeningMessage {
            text: "TASK-1".to_string(),
            kind: "user",
        },
        OpeningMessage {
            text: "CTX-1".to_string(),
            kind: "user",
        },
        OpeningMessage {
            text: "TIME-1".to_string(),
            kind: "user",
        },
    ];
    let mut conversation = Conversation::new(&head());
    for message in &opening {
        conversation.push(&Message::User(message.text.clone()));
    }

    // Two replies with usage: a tool step and the finish.
    let mut model = ScriptedModel::new(vec![
        Ok(Turn {
            content: vec![
                Block::Text("working on step 1".to_string()),
                Block::ToolCall {
                    id: "call-1".to_string(),
                    name: "read".to_string(),
                    arguments: "{}".to_string(),
                },
            ],
            stop_reason: "toolUse".to_string(),
            usage: json!({"inputTokens": 1000, "cacheReadTokens": 200, "outputTokens": 50}),
        }),
        Ok(Turn {
            content: vec![Block::Text("done".to_string())],
            stop_reason: "stop".to_string(),
            usage: json!({"inputTokens": 2000, "cacheReadTokens": 0, "outputTokens": 30}),
        }),
    ]);
    let mut tools = EchoTools;
    let mut writer = SessionWriter::open(writer_options(&root));
    let path = writer.path().expect("the log opened").to_path_buf();
    // A trigger far above the usage: no compaction, so the summarizer is
    // never asked, and the event's compactAt is this trigger.
    let mut compactor = Compactor::new(3, 100_000);
    let mut summarizer = NoSummary;
    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        1,
        &opening,
        &mut writer,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);
    drop(writer);

    let (_session, file) = sole_session(&root);
    assert_eq!(file, path);
    let (_header, events) = read_log(&file);

    // One context/parts per reply, right after the assistant/message of
    // the reply, and no other event of its kind.
    let mut replies = 0;
    for pair in events.windows(2) {
        if pair[0].ty == "assistant/message" {
            replies += 1;
            assert_eq!(
                pair[1].ty, "context/parts",
                "the context count follows its reply"
            );
        }
    }
    assert_eq!(replies, 2, "the run had two replies");
    let parts_events: Vec<&dsh_protocol::Event> = events
        .iter()
        .filter(|event| event.ty == "context/parts")
        .collect();
    assert_eq!(parts_events.len(), 2, "one context/parts event per reply");

    // The figures of each event: the turn and the step of the reply, its
    // real total (inputTokens + cacheReadTokens + outputTokens), the
    // compactor's trigger and the window, and the six token figures —
    // which add up exactly to the total.
    let totals = [1250u64, 2030u64];
    for (index, (event, total)) in parts_events.iter().zip(totals).enumerate() {
        let EventData::Unknown(data) = &event.data else {
            panic!("context/parts carries raw JSON: {:?}", event.data);
        };
        assert_eq!(data["turn"], 1);
        assert_eq!(data["step"], index as u64 + 1);
        assert_eq!(data["total"], total);
        assert_eq!(data["compactAt"], 100_000);
        assert_eq!(data["window"], CONTEXT_WINDOW);
        let parts = &data["parts"];
        let sum = parts["files"].as_u64().expect("files")
            + parts["thinking"].as_u64().expect("thinking")
            + parts["actions"].as_u64().expect("actions")
            + parts["yours"].as_u64().expect("yours")
            + parts["notes"].as_u64().expect("notes")
            + parts["rules"].as_u64().expect("rules");
        assert_eq!(sum, total, "the six token figures add up to the total");
    }

    // The resume: the log replays without errors — the new event is read
    // and ignored like any other unknown type — and the rebuilt
    // conversation gives the same request, byte for byte.
    let replay = replay_log(&file).expect("the log replays without errors");
    let mut resumed = Conversation::new(&head());
    for message in &replay.messages {
        resumed.push(message);
    }
    assert_eq!(
        resumed.request(),
        conversation.request(),
        "the resumed session rebuilds the same request"
    );
    fs::remove_dir_all(&root).unwrap();
}

/// The bytes the JSON encoding of `text` carries inside a request: its own
/// bytes plus one per escaped newline — the read outputs hold no other
/// character JSON escapes, so this is exact.
fn json_bytes(text: &str) -> usize {
    text.len() + text.matches('\n').count()
}

/// What weighs the most in the context (this task): two reads of the same
/// file and one bash call, laid out by hand in the loop's event order, with
/// the compactor's trigger derived from the real sizes before the first
/// event is written — so a prune cuts the first read between the second and
/// third `context/parts` events. The file appears once in the largest list
/// with both reads' bytes added, largest first; after the cut its weight
/// goes down with what is left of it.
#[test]
fn the_largest_list_groups_the_reads_and_the_cut_lowers_the_weight() {
    let root = temp_root("context-largest");
    let file = "/home/jkzero/dsh-rs/crates/dsh-agent/src/agent_loop.rs";

    // The two reads of the file: the first over the prune threshold — the
    // prune can cut it — and the second under the mask threshold, a small
    // read the prune leaves whole. The filler holds no character JSON
    // escapes beyond the newlines between its lines.
    let filler = (1..=500)
        .map(|n| format!("fn filler_{n}() -> usize {{ {n} }}"))
        .collect::<Vec<_>>()
        .join("\n");
    let read1 = render_read(file, file, &filler, Some(1), Some(500)).expect("the first read");
    let read2 = render_read(file, file, &filler, Some(221), Some(9)).expect("the second read");
    assert!(
        read1.chars().count() > PRUNE_THRESHOLD_CHARS,
        "the first read must cross the prune threshold"
    );
    assert!(
        read2.chars().count() <= MASK_THRESHOLD_CHARS,
        "the second read must stay under the mask threshold"
    );

    let read1_call = ToolCall {
        id: "call-1".to_string(),
        name: "read".to_string(),
        arguments: json!({"file_path": file}).to_string(),
    };
    let read2_call = ToolCall {
        id: "call-2".to_string(),
        name: "read".to_string(),
        arguments: json!({"file_path": file}).to_string(),
    };
    let bash1_call = ToolCall {
        id: "call-3".to_string(),
        name: "bash".to_string(),
        arguments: json!({"command": "cargo test --release -p dsh-agent"}).to_string(),
    };
    let bash2_call = ToolCall {
        id: "call-4".to_string(),
        name: "bash".to_string(),
        arguments: json!({"command": "cargo build --release -p dsh-agent"}).to_string(),
    };
    let reply1_text = "I will read the file and run the tests.";
    let reply2_text = "The tests pass; now the release build. ".repeat(166);

    let assistant1 = Message::Assistant {
        content: Some(reply1_text.to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![read1_call.clone(), read2_call.clone(), bash1_call.clone()],
    };
    let result1 = Message::ToolResult {
        content: read1.clone(),
        tool_call_id: "call-1".to_string(),
    };
    let result2 = Message::ToolResult {
        content: read2.clone(),
        tool_call_id: "call-2".to_string(),
    };
    let result3 = Message::ToolResult {
        content: "ok (331 passed)".to_string(),
        tool_call_id: "call-3".to_string(),
    };
    let assistant2 = Message::Assistant {
        content: Some(reply2_text.clone()),
        reasoning_content: String::new(),
        tool_calls: vec![bash2_call.clone()],
    };
    let result4 = Message::ToolResult {
        content: "ok".to_string(),
        tool_call_id: "call-4".to_string(),
    };
    // The opening: three user messages big enough that the first reply's
    // ratio stays small — the trigger math below needs the estimate to grow
    // across the steps, not fall when the basis changes.
    let opening = [
        format!("task: {}", "read the file and run the tests. ".repeat(70)),
        format!("context: {}", "the repository at /home/jkzero/dsh-rs. ".repeat(70)),
        format!("time: {}", "the turn begins on 2026-12-24. ".repeat(70)),
    ];

    // A measuring conversation: the same head and the same messages as the
    // run below. The trigger must exist before the first event is written —
    // every `context/parts` event carries it — so the sizes it depends on
    // are measured here first; the run asserts it passes through the same
    // states.
    let mut probe = Conversation::new(&head());
    for text in &opening {
        probe.push(&Message::User(text.clone()));
    }
    let end_open = probe.messages_end();
    let bytes1 = probe.request().len();
    probe.push(&assistant1);
    probe.push(&result1);
    probe.push(&result2);
    probe.push(&result3);
    let end1 = probe.messages_end();
    let bytes2 = probe.request().len();
    let end2 = probe.messages_end();
    probe.push(&assistant2);
    probe.push(&result4);
    let spans = probe.message_spans();
    let last_group = (spans[8].end - spans[8].start) + (spans[7].end - spans[7].start);
    let pushed = probe.messages_end() - end2;

    // The usage of the three replies and the trigger the run needs: step 2's
    // estimate stays at or under it (no prune before the second count) and
    // step 3's crosses it (the prune lands between the two counts); the
    // prune's savings land the estimate at or below 80% of it (the plan
    // lands without a summary); the tail budget — 17% of the trigger, priced
    // at the request's ratio — is filled by the last group alone, so the
    // reads stay out of the tail and the plan can reach them.
    let ratio1 = 100.0 / bytes1 as f64;
    let estimate2 = 110.0 + (end1 - end_open) as f64 * ratio1;
    let ratio2 = 1000.0 / bytes2 as f64;
    let estimate3 = 1010.0 + pushed as f64 * ratio2;
    let cut1 = cut_text(&read1);
    let savings = (json_bytes(&read1) - json_bytes(&cut1)) as f64 * ratio2;
    let low = ((estimate3 - savings) / 0.8).ceil() as u64;
    let high = ((last_group as f64 * ratio2 - 2.0) / 0.17).floor() as u64;
    assert!(
        estimate3 as u64 > low,
        "the trigger window is empty: {low} above the estimate {estimate3}"
    );
    let top = high.min(estimate3 as u64 - 1);
    assert!(
        low <= top,
        "no trigger leaves room for the prune: estimate2={estimate2} estimate3={estimate3} savings={savings} last_group={last_group} ratio2={ratio2} bytes1={bytes1} bytes2={bytes2} pushed={pushed} low={low} high={high}"
    );
    let compact_at = (low + top) / 2;
    assert!(
        estimate2 <= compact_at as f64,
        "step 2 must not prune: estimate {estimate2}, trigger {compact_at}"
    );
    assert!(
        estimate3 > compact_at as f64,
        "step 3 must prune: estimate {estimate3}, trigger {compact_at}"
    );

    // The run, in the loop's event order.
    let mut conversation = Conversation::new(&head());
    for text in &opening {
        conversation.push(&Message::User(text.clone()));
    }
    let mut writer = SessionWriter::open(writer_options(&root));
    let path = writer.path().expect("the log opened").to_path_buf();
    // The notebook the log folds into: the labels come from its ledger.
    writer.set_notebook(Some(Rc::new(RefCell::new(Notebook::new(Path::new(
        "/home/jkzero/dsh-rs",
    ))))));
    let mut summarizer = NoSummary;
    let mut compactor = Compactor::new(3, compact_at);

    writer.turn_start(1);
    writer.step_start(1, 1);
    for text in &opening {
        writer.user_message(1, text, "user");
    }
    writer.request_header();
    // Step 1: the pre-call check without a basis; the three calls run.
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut writer, 1, None)
        .expect("step 1 fits");
    let bytes1_real = conversation.request().len();
    let end_open_real = conversation.messages_end();
    assert_eq!(bytes1_real, bytes1, "the probe prices the same opening");
    let reply1 = Turn {
        content: vec![
            Block::Text(reply1_text.to_string()),
            Block::ToolCall {
                id: read1_call.id.clone(),
                name: read1_call.name.clone(),
                arguments: read1_call.arguments.clone(),
            },
            Block::ToolCall {
                id: read2_call.id.clone(),
                name: read2_call.name.clone(),
                arguments: read2_call.arguments.clone(),
            },
            Block::ToolCall {
                id: bash1_call.id.clone(),
                name: bash1_call.name.clone(),
                arguments: bash1_call.arguments.clone(),
            },
        ],
        stop_reason: "toolUse".to_string(),
        usage: json!({"inputTokens": 100, "cacheReadTokens": 0, "outputTokens": 10}),
    };
    compactor.on_response(bytes1_real, end_open_real, &reply1.usage);
    writer.assistant_message(1, 1, &reply1);
    // The first count: no result stands in the context yet — the list is
    // empty, the detail shows "Nothing yet.".
    writer.context_parts(
        1,
        1,
        110,
        compact_at,
        CONTEXT_WINDOW,
        &conversation.parts(),
        &conversation.result_sizes(),
    );
    conversation.push(&assistant1);
    writer.tool_call(1, 1, &read1_call);
    writer.tool_result(1, 1, "call-1", &read1, false);
    conversation.push(&result1);
    writer.tool_call(1, 1, &read2_call);
    writer.tool_result(1, 1, "call-2", &read2, false);
    conversation.push(&result2);
    writer.tool_call(1, 1, &bash1_call);
    writer.tool_result(1, 1, "call-3", "ok (331 passed)", false);
    conversation.push(&result3);
    writer.step_end(1, 1);

    // Step 2: the pre-call check stays at or under the trigger; the second
    // count sees the three results of step 1.
    writer.step_start(1, 2);
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut writer, 1, None)
        .expect("step 2 fits under the trigger");
    let bytes2_real = conversation.request().len();
    let end2_real = conversation.messages_end();
    assert_eq!(
        (bytes2_real, end2_real),
        (bytes2, end2),
        "the probe prices the same step 1"
    );
    let reply2 = Turn {
        content: vec![
            Block::Text(reply2_text.clone()),
            Block::ToolCall {
                id: bash2_call.id.clone(),
                name: bash2_call.name.clone(),
                arguments: bash2_call.arguments.clone(),
            },
        ],
        stop_reason: "toolUse".to_string(),
        usage: json!({"inputTokens": 1000, "cacheReadTokens": 0, "outputTokens": 10}),
    };
    compactor.on_response(bytes2_real, end2_real, &reply2.usage);
    writer.assistant_message(1, 2, &reply2);
    let parts2 = conversation.parts();
    let sizes2 = conversation.result_sizes();
    writer.context_parts(1, 2, 1010, compact_at, CONTEXT_WINDOW, &parts2, &sizes2);
    conversation.push(&assistant2);
    writer.tool_call(1, 2, &bash2_call);
    writer.tool_result(1, 2, "call-4", "ok", false);
    conversation.push(&result4);
    writer.step_end(1, 2);

    // Step 3: the pre-call check crosses the trigger — the prune cuts the
    // first read, the plan lands without a summary — and the third count
    // sees what is left of it.
    writer.step_start(1, 3);
    compactor
        .before_call(&mut conversation, &mut summarizer, &mut writer, 1, None)
        .expect("the prune lands without a summary");
    let parts3 = conversation.parts();
    let sizes3 = conversation.result_sizes();
    let reply3 = Turn {
        content: vec![Block::Text("done".to_string())],
        stop_reason: "stop".to_string(),
        usage: json!({"inputTokens": 1000, "cacheReadTokens": 0, "outputTokens": 10}),
    };
    writer.assistant_message(1, 3, &reply3);
    writer.context_parts(1, 3, 1010, compact_at, CONTEXT_WINDOW, &parts3, &sizes3);
    conversation.push(&Message::Assistant {
        content: Some("done".to_string()),
        reasoning_content: String::new(),
        tool_calls: Vec::new(),
    });
    writer.step_end(1, 3);
    writer.turn_end(1, TurnEnd::Completed);
    drop(writer);

    let (_session, logged) = sole_session(&root);
    assert_eq!(logged, path);
    let (_header, events) = read_log(&logged);
    let parts_events: Vec<&dsh_protocol::Event> = events
        .iter()
        .filter(|event| event.ty == "context/parts")
        .collect();
    assert_eq!(parts_events.len(), 3, "one context/parts event per reply");
    fn data(event: &dsh_protocol::Event) -> &Value {
        match &event.data {
            EventData::Unknown(data) => data,
            other => panic!("context/parts carries raw JSON: {other:?}"),
        }
    }

    // The first count: the list is empty.
    assert_eq!(
        data(parts_events[0])["largest"],
        json!([]),
        "the first count has no results"
    );

    // The second count: the file appears once with both reads' bytes added,
    // largest first — over the bash call's own line.
    assert_eq!(
        sizes2.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
        vec![4, 5, 6],
        "the three results stand at their indices"
    );
    let bytes2_total = parts2.rules
        + parts2.yours
        + parts2.notes
        + parts2.thinking
        + parts2.actions
        + parts2.files;
    let (b4, b5, b6) = (sizes2[0].1, sizes2[1].1, sizes2[2].1);
    let file_tokens2 = (b4 + b5) as u64 * 1010 / bytes2_total as u64;
    let test_tokens2 = b6 as u64 * 1010 / bytes2_total as u64;
    let expected2 = json!([
        {"label": file, "tokens": file_tokens2},
        {"label": "cargo test --release -p dsh-agent", "tokens": test_tokens2},
    ]);
    let largest2 = data(parts_events[1])["largest"]
        .as_array()
        .expect("the largest list");
    assert_eq!(
        largest2,
        expected2.as_array().expect("an array"),
        "the file appears once with both sizes added, largest first"
    );
    // The file's line prices both reads, not the larger one alone.
    assert!(
        file_tokens2 > b4 as u64 * 1010 / bytes2_total as u64,
        "the file prices both reads, not one"
    );

    // The cut: the prune landed between the two counts.
    assert!(
        events
            .iter()
            .any(|event| event.ty == "compaction/prune"),
        "the prune landed"
    );

    // The third count: the cut read weighs what is left of it — the file's
    // line went down, the bash lines keep their bytes.
    assert_eq!(
        sizes3.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
        vec![4, 5, 6, 8],
        "the four results stand at their indices"
    );
    let bytes3_total = parts3.rules
        + parts3.yours
        + parts3.notes
        + parts3.thinking
        + parts3.actions
        + parts3.files;
    let (b4p, b5p, b6p, b8p) = (sizes3[0].1, sizes3[1].1, sizes3[2].1, sizes3[3].1);
    let file_tokens3 = (b4p + b5p) as u64 * 1010 / bytes3_total as u64;
    let test_tokens3 = b6p as u64 * 1010 / bytes3_total as u64;
    let build_tokens3 = b8p as u64 * 1010 / bytes3_total as u64;
    let expected3 = json!([
        {"label": file, "tokens": file_tokens3},
        {"label": "cargo test --release -p dsh-agent", "tokens": test_tokens3},
        {"label": "cargo build --release -p dsh-agent", "tokens": build_tokens3},
    ]);
    let largest3 = data(parts_events[2])["largest"]
        .as_array()
        .expect("the largest list");
    assert_eq!(
        largest3,
        expected3.as_array().expect("an array"),
        "the cut read lowered the file's line"
    );
    assert!(
        file_tokens3 < file_tokens2,
        "the cut read lowered the file's weight"
    );
    fs::remove_dir_all(&root).unwrap();
}
