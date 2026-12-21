//! Test (b) of piece E3a: real replies, identical to Basalt 0.9.0.
//!
//! NOT run by default (`#[ignore]`). Run with:
//!   cargo test --release -p engine-reply --test real_replies -- --ignored
//!
//! The replies are every assistant message in the last step's msgs of the six runs
//! (scratch/engine-ab/runs/{A-1,A-2,A-3,B-1,B-2,B-3}): 223 replies, 187,550 tokens. Each was
//! encoded with Basalt's own
//! chat encoder (tools/prompt_oracle.py), cut to what follows its `<think>` up to (not
//! incl.) `<|im_end|>`, and tokenised with Basalt's tokenizer (tools/token_oracle.py), so
//! `scratch/e3/real.jsonl` holds {"ids", "tools", "thinking", "capped"} per reply and
//! `scratch/e3/real_out.jsonl` holds what Basalt's Qwen4 reply parser emits for each
//! (tools/reply_oracle.py). This test drives ReplyParser over the same ids and requires the
//! merged reasoning, the merged content, and the ordered tool calls (name + arguments) to be
//! exactly the oracle's. tool_start/tool_args are E3c's events and are ignored here. If a
//! case fails, the cause is in the crate, never in the data.

use engine_reply::{Event, ReplyParser};
use engine_tokenizer::Tokenizer;
use serde_json::Value;

fn workspace(rel: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

fn read_jsonl(path: &std::path::Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("parse {l:.60}: {e}")))
        .collect()
}

/// Merge a reply's events the way the oracle's are merged: every Reasoning into one string,
/// every Text into one string, and the tool calls (name + arguments) in arrival order.
fn merge_events(events: Vec<Event>) -> (String, String, Vec<(String, Value)>) {
    let mut reason = String::new();
    let mut content = String::new();
    let mut calls = Vec::new();
    for ev in events {
        match ev {
            Event::Reasoning(s) => reason.push_str(&s),
            Event::Text(s) => content.push_str(&s),
            Event::ToolStart { .. } | Event::ToolArgs(_) => {} // E3c: compared in STEP 3b
            Event::ToolCall { name, arguments } => calls.push((name, arguments)),
        }
    }
    (reason, content, calls)
}

/// The same merge over the oracle's per-token steps. Each step is a list of events
/// [kind, ..]; reasoning/content neighbours are concatenated, tool_start/tool_args skipped.
fn merge_oracle(steps: &Value) -> (String, String, Vec<(String, Value)>) {
    let mut reason = String::new();
    let mut content = String::new();
    let mut calls = Vec::new();
    for st in steps.as_array().expect("steps is an array") {
        for ev in st.as_array().expect("a step is an array") {
            let kind = ev.get(0).and_then(Value::as_str).expect("event kind");
            match kind {
                "reasoning" => reason.push_str(ev[1].as_str().expect("reasoning text")),
                "content" => content.push_str(ev[1].as_str().expect("content text")),
                "tool_call" => calls.push((
                    ev[1].as_str().expect("tool name").to_string(),
                    ev[2].clone(),
                )),
                _ => {} // tool_start / tool_args: E3c's events, ignored
            }
        }
    }
    (reason, content, calls)
}

/// Arguments compare by value: numbers by value (see num_eq), objects key-wise in any
/// order, everything else structurally.
fn vals_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => num_eq(x, y),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| vals_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter().all(|(k, v)| {
                    y.get_key_value(k).is_some_and(|(_, w)| vals_eq(v, w))
                })
        }
        _ => a == b,
    }
}

/// Numbers compare by value, not by text: integer literals (any size -- arbitrary_precision
/// keeps them) compare as i128, everything else as f64.
fn num_eq(a: &serde_json::Number, b: &serde_json::Number) -> bool {
    let (sa, sb) = (a.to_string(), b.to_string());
    let is_int = |s: &str| {
        let t = s.strip_prefix('-').unwrap_or(s);
        !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit())
    };
    if is_int(&sa) && is_int(&sb) {
        match (sa.parse::<i128>(), sb.parse::<i128>()) {
            (Ok(x), Ok(y)) => x == y,
            _ => num_f64(a, b),
        }
    } else {
        num_f64(a, b)
    }
}

fn num_f64(a: &serde_json::Number, b: &serde_json::Number) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        (None, None) => a.to_string() == b.to_string(),
        _ => false,
    }
}

#[test]
#[ignore]
fn real_replies() {
    let tok = Tokenizer::load(workspace("scratch/e2/tok"))
        .unwrap_or_else(|e| panic!("tokenizer load: {e}"));
    let real = read_jsonl(&workspace("scratch/e3/real.jsonl"));
    let oracle = read_jsonl(&workspace("scratch/e3/real_out.jsonl"));
    assert!(!real.is_empty(), "real.jsonl is empty");
    assert_eq!(
        real.len(),
        oracle.len(),
        "real.jsonl and real_out.jsonl must have one line per reply"
    );

    for (i, (r, o)) in real.iter().zip(oracle.iter()).enumerate() {
        let ids = r["ids"].as_array().unwrap_or_else(|| panic!("reply {i}: ids"));
        let thinking = r["thinking"].as_bool().unwrap_or(true);
        let capped = r["capped"].as_bool().unwrap_or(false);
        let tools = r["tools"].as_array().unwrap_or_else(|| panic!("reply {i}: tools"));

        let mut parser = ReplyParser::new(&tok, thinking, tools)
            .unwrap_or_else(|e| panic!("reply {i}: ReplyParser::new: {e}"));
        let mut events = Vec::new();
        for id in ids {
            events.extend(parser.push(id.as_u64().expect("id is a u64") as u32));
        }
        events.extend(parser.finish(capped));
        let (reason, content, calls) = merge_events(events);

        let (e_reason, e_content, e_calls) = merge_oracle(&o["steps"]);
        assert_eq!(reason, e_reason, "reply {i}: merged reasoning");
        assert_eq!(content, e_content, "reply {i}: merged content");
        assert_eq!(calls.len(), e_calls.len(), "reply {i}: tool call count");
        for (j, ((got_name, got_args), (exp_name, exp_args))) in
            calls.iter().zip(e_calls.iter()).enumerate()
        {
            assert_eq!(got_name, exp_name, "reply {i}: tool call {j} name");
            assert!(
                vals_eq(got_args, exp_args),
                "reply {i}: tool {exp_name} arguments: got {got_args}, expected {exp_args}"
            );
        }
    }
}