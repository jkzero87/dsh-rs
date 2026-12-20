//! Borrow check: with one user message, one assistant message with reasoning
//! and text, one tool call and one tool result, every segment must be
//! `Cow::Borrowed` from the request body except the tool schema and the
//! tool-call body, which are built.

use std::borrow::Cow;

use serde_json::Value;

const BODY: &str = r#"{
  "messages": [
    {"role": "system", "content": "You are a careful assistant."},
    {"role": "user", "content": "What is the weather in Bogota?"},
    {"role": "assistant", "content": "Let me check.",
     "reasoning_content": "  The user asked about weather.  ",
     "tool_calls": [{"id": "call_1", "type": "function",
                     "function": {"name": "get_weather",
                                  "arguments": "{\"city\": \"Bogota\"}"}}]},
    {"role": "tool", "tool_call_id": "call_1", "content": "Sunny, 25C."},
    {"role": "user", "content": "Thanks!"}
  ],
  "tools": [{"type": "function", "function": {"name": "get_weather",
              "description": "Get the weather",
              "parameters": {"type": "object",
                             "properties": {"city": {"type": "string"}},
                             "required": ["city"]}}}],
  "reasoning_effort": "high"
}"#;

#[test]
fn segments_borrow_from_the_request() {
    let body: Value = serde_json::from_str(BODY).expect("test body is valid JSON");
    let segs = engine_prompt::render(&body).expect("render succeeds");

    let mut owned = 0;
    let mut schemas = 0;
    let mut call_bodies = 0;
    for s in &segs {
        if let Cow::Owned(t) = &s.text {
            owned += 1;
            if t.starts_with("{\"type\": \"function\"") {
                schemas += 1;
            }
            if t.starts_with("<function=get_weather>") {
                call_bodies += 1;
            }
        }
    }
    // The tool schema and the tool-call body are the only built segments.
    assert_eq!(
        owned, 2,
        "only the tool schema and the tool-call body may be owned"
    );
    assert_eq!(schemas, 1, "the tool schema is owned (built)");
    assert_eq!(call_bodies, 1, "the tool-call body is owned (built)");

    // The request's own text is borrowed, not copied.
    for want in [
        "You are a careful assistant.",
        "What is the weather in Bogota?",
        "Let me check.",
        "Sunny, 25C.",
        "Thanks!",
        // Reasoning is borrowed and outer-whitespace-trimmed.
        "The user asked about weather.",
    ] {
        assert!(
            segs.iter()
                .any(|s| matches!(&s.text, Cow::Borrowed(t) if *t == want)),
            "expected a borrowed segment {want:?}"
        );
    }
    // Fixed protocol text is borrowed too.
    assert!(segs
        .iter()
        .any(|s| s.special && matches!(&s.text, Cow::Borrowed(t) if *t == "<|im_start|>user\n")));
}