use dsh_agent::compaction::CHECKPOINT_PREAMBLE;
use dsh_agent::conversation::{ContextParts, ContextTokens, Conversation, split_tokens};
use dsh_agent::notebook::NOTEBOOK_HEAD;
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

/// One message of every kind the count knows: every category of
/// `Conversation::parts` carries its bytes, the six add up to the length of
/// the whole request, and the same holds after a splice.
#[test]
fn parts_count_every_kind_and_add_up_to_the_request() {
    let head = RequestHead {
        model: "test-model".to_string(),
        max_completion_tokens: 16384,
        reasoning_effort: "low".to_string(),
    };
    let mut conversation = Conversation::new(&head);
    // yours: what the user typed.
    conversation.push(&Message::User("fix the build please".to_string()));
    // rules: the engine's todo reminder.
    conversation.push(&Message::User(
        "<system-reminder>\nCurrent todo list:\n- [ ] fix the build\n</system-reminder>"
            .to_string(),
    ));
    // rules: the engine's time line.
    conversation.push(&Message::User(
        "Time sampled while preparing turn 1, step 1: 2026-12-24T12:00:00-05:00[America/Bogota]\nBrowser time zone for this request: unavailable. Ask the user to clarify otherwise-unqualified dates and times.\nElapsed since the preceding model-visible message: unavailable."
            .to_string(),
    ));
    // thinking + actions: the first assistant reply.
    conversation.push(&Message::Assistant {
        content: Some("let me look at the build file".to_string()),
        reasoning_content: "the build fails because of a missing import".to_string(),
        tool_calls: vec![ToolCall {
            id: "call_1".to_string(),
            name: "read".to_string(),
            arguments: "{\"path\":\"Cargo.toml\"}".to_string(),
        }],
    });
    // files: the tool result.
    conversation.push(&Message::ToolResult {
        content: "the manifest lists the workspace members".to_string(),
        tool_call_id: "call_1".to_string(),
    });
    // notes: the checkpoint.
    conversation.push(&Message::User(format!(
        "{CHECKPOINT_PREAMBLE}\n\n<compacted-summary># Handoff\n</compacted-summary>"
    )));
    // thinking + actions: the second assistant reply, no tool calls.
    conversation.push(&Message::Assistant {
        content: Some("the build is fixed".to_string()),
        reasoning_content: "the import was missing".to_string(),
        tool_calls: vec![],
    });
    // notes: the notebook.
    conversation.push(&Message::User(format!(
        "{NOTEBOOK_HEAD}\n\n- the build was broken by a missing import"
    )));

    let parts = conversation.parts();
    let request = conversation.request();
    assert!(parts.rules > 0, "rules carries bytes: {parts:?}");
    assert!(parts.yours > 0, "yours carries bytes: {parts:?}");
    assert!(parts.notes > 0, "notes carries bytes: {parts:?}");
    assert!(parts.thinking > 0, "thinking carries bytes: {parts:?}");
    assert!(parts.actions > 0, "actions carries bytes: {parts:?}");
    assert!(parts.files > 0, "files carries bytes: {parts:?}");
    let sum =
        parts.rules + parts.yours + parts.notes + parts.thinking + parts.actions + parts.files;
    assert_eq!(sum, request.len(), "the six add up to the request length");
    // The thinking figure is exactly the serialized reasoning values.
    let quoted = |text: &str| serde_json::to_string(text).unwrap().len();
    assert_eq!(
        parts.thinking,
        quoted("the build fails because of a missing import")
            + quoted("the import was missing")
    );

    // After a splice: the first assistant reply is replaced by another one,
    // and the count holds again.
    let span = conversation.message_spans()[3];
    conversation.splice(
        span.start,
        span.end,
        &Message::Assistant {
            content: Some("spliced in place".to_string()),
            reasoning_content: "the spliced reply thinks".to_string(),
            tool_calls: vec![],
        },
    );
    let parts = conversation.parts();
    let request = conversation.request();
    assert!(
        parts.rules > 0 && parts.yours > 0 && parts.notes > 0,
        "after the splice: {parts:?}"
    );
    assert!(
        parts.thinking > 0 && parts.actions > 0 && parts.files > 0,
        "after the splice: {parts:?}"
    );
    let sum =
        parts.rules + parts.yours + parts.notes + parts.thinking + parts.actions + parts.files;
    assert_eq!(sum, request.len(), "the six still add up after the splice");
    assert_eq!(
        parts.thinking,
        quoted("the spliced reply thinks") + quoted("the import was missing")
    );
}

/// The tokens split: the six whole tokens add up exactly to the step's real
/// total, and the rounding rest goes to the largest category.
#[test]
fn split_tokens_add_up_exactly_to_the_total() {
    let parts = ContextParts {
        rules: 1000,
        yours: 300,
        notes: 200,
        thinking: 150,
        actions: 250,
        files: 100,
    };
    // The split holds for every total, whatever the bytes.
    for total in [0u64, 1, 2, 7, 100, 999, 1000, 10_000, 131_072, 1_000_000] {
        let tokens = split_tokens(&parts, total);
        let sum = tokens.rules
            + tokens.yours
            + tokens.notes
            + tokens.thinking
            + tokens.actions
            + tokens.files;
        assert_eq!(sum, total, "total {total}: {tokens:?}");
    }
    // The rounding rest goes to the largest one: rules has the most bytes,
    // so with total 10 — floors 5/1/1/0/1/0, rest 2 — rules carries the
    // rest and the six add up.
    let tokens = split_tokens(&parts, 10);
    assert_eq!(
        tokens,
        ContextTokens {
            rules: 7,
            yours: 1,
            notes: 1,
            thinking: 0,
            actions: 1,
            files: 0,
        }
    );
    // No bytes at all stays all zero, whatever the total.
    assert_eq!(split_tokens(&ContextParts::default(), 1000), ContextTokens::default());
}