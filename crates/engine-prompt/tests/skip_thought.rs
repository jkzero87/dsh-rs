//! skip_thought: the field counts only when its value is exactly true — the
//! prompt keeps the effort line of the request's effort and the think block
//! opens closed (`</think>` right after `<think>` at the end), so the
//! conversation's prompt cache still matches. Any other value, or no field,
//! changes nothing; with effort off it changes nothing either.

use serde_json::{json, Value};

/// The rendered prompt as one text: the segments joined in order.
fn text(body: &Value) -> String {
    engine_prompt::render(body)
        .expect("render succeeds")
        .into_iter()
        .map(|s| s.text.into_owned())
        .collect()
}

/// The rendered prompt through `render_with_images`, the same text.
fn text_with_images(body: &Value) -> String {
    let (segs, _src) = engine_prompt::render_with_images(body).expect("render succeeds");
    segs.into_iter()
        .map(|s| s.text.into_owned())
        .collect()
}

/// The body with one extra field.
fn with(body: &Value, key: &str, value: Value) -> Value {
    let mut obj = body.as_object().expect("body is an object").clone();
    obj.insert(key.to_string(), value);
    Value::Object(obj)
}

/// One body with messages and one tool, at the given effort.
fn body(effort: &str) -> Value {
    json!({
        "messages": [
            {"role": "user", "content": "hola"},
            {"role": "assistant", "content": null,
             "tool_calls": [{"id": "c1", "function": {"name": "x", "arguments": "{\"a\": 1}"}}]},
            {"role": "tool", "tool_call_id": "c1", "content": "ok"},
            {"role": "user", "content": "adios"}
        ],
        "tools": [{"type": "function",
                   "function": {"name": "x",
                                "parameters": {"type": "object", "properties": {"a": {"type": "integer"}}}}}],
        "reasoning_effort": effort,
    })
}

/// With the field, at low and at high: the text equals the text without the
/// field plus "</think>" at the end, and nothing else; the effort line stays
/// the one of the request's effort. `render_with_images` does the same.
#[test]
fn field_adds_only_the_closing_think() {
    for effort in ["low", "high"] {
        let base = body(effort);
        let skip = with(&base, "skip_thought", json!(true));
        let line = format!("Reasoning effort is set to {effort}.");
        assert!(text(&base).contains(&line), "{effort}");
        assert!(text(&skip).contains(&line), "{effort}");
        assert_eq!(text(&skip), format!("{}{}", text(&base), "</think>"), "{effort}");
        assert_eq!(
            text_with_images(&skip),
            format!("{}{}", text_with_images(&base), "</think>"),
            "{effort}"
        );
    }
}

/// With effort off, the field changes nothing: one "</think>" at the end of
/// the prompt, not two.
#[test]
fn effort_off_unchanged() {
    let base = body("off");
    let skip = with(&base, "skip_thought", json!(true));
    assert_eq!(text(&skip), text(&base));
    assert!(text(&base).ends_with("<think></think>"));
    assert!(!text(&base).ends_with("<think></think></think>"));
}

/// "skip_thought": false and "skip_thought": "true" change nothing: only the
/// exact boolean true counts.
#[test]
fn other_values_change_nothing() {
    let base = body("low");
    for value in [json!(false), json!("true")] {
        let other = with(&base, "skip_thought", value.clone());
        assert_eq!(text(&other), text(&base), "{value}");
    }
}