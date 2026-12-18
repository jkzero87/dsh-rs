use dsh_agent::{build_request, Message, RequestHead, ToolCall};
use std::fs;

/// Reads fixture `minimal-NNN-request.json` and returns its raw text and
/// parsed body.
fn load_fixture(n: u32) -> (String, serde_json::Value) {
    let path = format!(
        "{}/tests/fixtures/minimal-{:03}-request.json",
        env!("CARGO_MANIFEST_DIR"),
        n
    );
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let body: serde_json::Value =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {path}: {e}"));
    (raw, body)
}

/// Converts a fixture body's messages into the typed history, skipping the
/// developer message (a built-in asset that build_request writes itself).
fn history_from(body: &serde_json::Value) -> Vec<Message> {
    let messages = body["messages"]
        .as_array()
        .expect("messages is an array");
    let mut history = Vec::new();
    for m in messages {
        match m["role"].as_str().expect("role string") {
            "developer" => {}
            "user" => history.push(Message::User(
                m["content"].as_str().expect("user content").to_string(),
            )),
            "assistant" => {
                let content = if m["content"].is_null() {
                    None
                } else {
                    Some(m["content"].as_str().expect("assistant content").to_string())
                };
                let reasoning_content = m["reasoning_content"]
                    .as_str()
                    .expect("reasoning_content")
                    .to_string();
                let mut tool_calls = Vec::new();
                for tc in m["tool_calls"].as_array().expect("tool_calls array") {
                    tool_calls.push(ToolCall {
                        id: tc["id"].as_str().expect("tool_call id").to_string(),
                        name: tc["function"]["name"]
                            .as_str()
                            .expect("function name")
                            .to_string(),
                        arguments: tc["function"]["arguments"]
                            .as_str()
                            .expect("function arguments")
                            .to_string(),
                    });
                }
                history.push(Message::Assistant {
                    content,
                    reasoning_content,
                    tool_calls,
                });
            }
            "tool" => history.push(Message::ToolResult {
                content: m["content"].as_str().expect("tool content").to_string(),
                tool_call_id: m["tool_call_id"]
                    .as_str()
                    .expect("tool_call_id")
                    .to_string(),
            }),
            other => panic!("unexpected role: {other}"),
        }
    }
    history
}

/// Rebuilds request N from its own fixture and asserts byte equality.
fn assert_rebuild(n: u32) {
    let (fixture, body) = load_fixture(n);
    let head = RequestHead {
        model: body["model"].as_str().expect("model string").to_string(),
        max_completion_tokens: body["max_completion_tokens"]
            .as_u64()
            .expect("max_completion_tokens number") as u32,
        reasoning_effort: body["reasoning_effort"]
            .as_str()
            .expect("reasoning_effort string")
            .to_string(),
    };
    let history = history_from(&body);
    let built = build_request(&history, &head);
    if built != fixture {
        let (b, f) = (built.as_bytes(), fixture.as_bytes());
        let min_len = b.len().min(f.len());
        let off = (0..min_len)
            .find(|&i| b[i] != f[i])
            .unwrap_or(min_len);
        let lo = off.saturating_sub(40);
        let hi_b = (off + 40).min(b.len());
        let hi_f = (off + 40).min(f.len());
        panic!(
            "request {n:03}: built != fixture\nfirst differing byte offset: {off}\nbuilt   [{lo}..{hi_b}]: {}\nfixture [{lo}..{hi_f}]: {}",
            String::from_utf8_lossy(&b[lo..hi_b]),
            String::from_utf8_lossy(&f[lo..hi_f]),
        );
    }
}

#[test]
fn request_001_rebuilds_byte_for_byte() {
    assert_rebuild(1);
}

#[test]
fn request_002_rebuilds_byte_for_byte() {
    assert_rebuild(2);
}

#[test]
fn request_003_rebuilds_byte_for_byte() {
    assert_rebuild(3);
}

#[test]
fn request_004_rebuilds_byte_for_byte() {
    assert_rebuild(4);
}

#[test]
fn request_005_rebuilds_byte_for_byte() {
    assert_rebuild(5);
}