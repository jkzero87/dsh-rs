//! The 2026-12-26 task: a tool call's arguments stream out through the
//! live-text hook as `"tool-args"` pieces — after the name, in arrival
//! order — while the parsed turn stays exactly what it was without a hook.

use std::cell::RefCell;
use std::rc::Rc;

use dsh_llm::{Block, DeltaHook, StreamParser};

/// One `data: {...}` SSE line for a chat-completion chunk.
fn sse_line(payload: serde_json::Value) -> String {
    format!("data: {}\n\n", payload)
}

/// One chunk carrying a tool-call delta piece.
fn tool_chunk(index: i64, id: Option<&str>, name: Option<&str>, arguments: &str) -> String {
    let mut function = serde_json::Map::new();
    if let Some(name) = name {
        function.insert("name".into(), serde_json::json!(name));
    }
    function.insert("arguments".into(), serde_json::json!(arguments));
    let mut call = serde_json::Map::new();
    call.insert("index".into(), serde_json::json!(index));
    if let Some(id) = id {
        call.insert("id".into(), serde_json::json!(id));
    }
    call.insert("function".into(), serde_json::Value::Object(function));
    sse_line(serde_json::json!({
        "choices": [{"delta": {"tool_calls": [call]}, "finish_reason": null}],
    }))
}

/// The closing chunk: the finish reason plus the usage the parser requires.
fn final_chunk() -> String {
    sse_line(serde_json::json!({
        "choices": [{"delta": {}, "finish_reason": "tool_calls"}],
        "usage": {"prompt_tokens": 7, "completion_tokens": 3, "cached_tokens": 0},
    }))
}

/// The stream under test: one `read` call, its arguments in three pieces
/// (the first delta carries the empty arguments of a real stream), then the
/// closing chunk.
fn tool_stream() -> String {
    let mut stream = String::new();
    stream.push_str(&tool_chunk(0, Some("call_1"), Some("read"), ""));
    stream.push_str(&tool_chunk(0, None, None, "{\"file_"));
    stream.push_str(&tool_chunk(0, None, None, "path\":\"seed.txt"));
    stream.push_str(&tool_chunk(0, None, None, "\"}"));
    stream.push_str(&final_chunk());
    stream
}

#[test]
fn arguments_reach_the_hook_in_order_after_the_name() {
    let mut parser = StreamParser::new();
    // Rc<RefCell> so the closure and the test share one vector — a plain
    // RefCell clone would hand the closure a copy of the empty vector.
    let pieces: Rc<RefCell<Vec<(&'static str, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&pieces);
    let hook: DeltaHook = Box::new(move |kind, text| {
        sink.borrow_mut().push((kind, text.to_string()));
    });
    parser.set_delta_hook(hook);

    parser
        .feed(tool_stream().as_bytes())
        .expect("the stream feeds");
    parser.finish().expect("the stream finishes");

    // The name first, then every non-empty arguments piece in order; the
    // first delta's empty arguments never reach the hook.
    let got = pieces.borrow().clone();
    let expected = vec![
        ("tool", "read".to_string()),
        ("tool-args", "{\"file_".to_string()),
        ("tool-args", "path\":\"seed.txt".to_string()),
        ("tool-args", "\"}".to_string()),
    ];
    assert_eq!(got, expected, "the hook's pieces, in order");
}

#[test]
fn the_hook_does_not_change_the_parsed_turn() {
    let raw = tool_stream();

    let without = StreamParser::new();
    let mut without = without;
    without.feed(raw.as_bytes()).expect("the stream feeds");
    let turn = without.finish().expect("the stream finishes");

    let mut with = StreamParser::new();
    let hook: DeltaHook = Box::new(|_, _| {});
    with.set_delta_hook(hook);
    with.feed(raw.as_bytes()).expect("the stream feeds");
    let hooked = with.finish().expect("the stream finishes");

    // The final tool call is the same as before: one call, the name, and
    // the whole arguments joined in order.
    assert_eq!(
        turn.content,
        vec![Block::ToolCall {
            id: "call_1".to_string(),
            name: "read".to_string(),
            arguments: "{\"file_path\":\"seed.txt\"}".to_string(),
        }],
        "the parsed tool call"
    );
    assert_eq!(hooked.content, turn.content, "the hook changes no block");
    assert_eq!(
        hooked.turn_to_json(),
        turn.turn_to_json(),
        "the hook changes no rendered turn"
    );
}