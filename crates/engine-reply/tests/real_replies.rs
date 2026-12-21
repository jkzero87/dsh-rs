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
//! full ordered event list to be exactly the oracle's: only adjacent Reasoning with Reasoning
//! and adjacent Text with Text are merged; tool_start and tool_args are compared one by one
//! (same order, same strings, same count); ToolCall by name and arguments. If a case fails,
//! the cause is in the crate, never in the data.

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

/// One comparison item: the two ordered sides are reduced to these, and every item is
/// compared one by one. Only adjacent Reasoning with Reasoning and adjacent Text with Text
/// merge (into one string); tool_start, tool_args and ToolCall stay per-event. ToolStart
/// keeps the name only: the parser mints the call id, the oracle does not carry one.
#[derive(Debug)]
enum Item {
    Reasoning(String),
    Text(String),
    ToolStart(String),
    ToolArgs(String),
    ToolCall(String, Value),
}

/// Append an item, merging it into the previous item when both are Reasoning or both are
/// Text; everything else starts a new item.
fn push_item(items: &mut Vec<Item>, item: Item) {
    match (&item, items.last_mut()) {
        (Item::Reasoning(s), Some(Item::Reasoning(prev))) => prev.push_str(s),
        (Item::Text(s), Some(Item::Text(prev))) => prev.push_str(s),
        _ => items.push(item),
    }
}

/// The parser's events as comparison items, in arrival order.
fn items_from_events(events: Vec<Event>) -> Vec<Item> {
    let mut items = Vec::new();
    for ev in events {
        match ev {
            Event::Reasoning(s) => push_item(&mut items, Item::Reasoning(s)),
            Event::Text(s) => push_item(&mut items, Item::Text(s)),
            Event::ToolStart { name, .. } => items.push(Item::ToolStart(name)),
            Event::ToolArgs(s) => items.push(Item::ToolArgs(s)),
            Event::ToolCall { name, arguments } => {
                items.push(Item::ToolCall(name, arguments))
            }
        }
    }
    items
}

/// The oracle's per-token steps as comparison items, in arrival order. Each step is a list
/// of events [kind, ..]; the same adjacency merge applies.
fn items_from_oracle(steps: &Value) -> Vec<Item> {
    let mut items = Vec::new();
    for st in steps.as_array().expect("steps is an array") {
        for ev in st.as_array().expect("a step is an array") {
            let kind = ev.get(0).and_then(Value::as_str).expect("event kind");
            match kind {
                "reasoning" => push_item(
                    &mut items,
                    Item::Reasoning(ev[1].as_str().expect("reasoning text").to_string()),
                ),
                "content" => push_item(
                    &mut items,
                    Item::Text(ev[1].as_str().expect("content text").to_string()),
                ),
                "tool_start" => {
                    items.push(Item::ToolStart(ev[1].as_str().expect("tool name").to_string()))
                }
                "tool_args" => items.push(Item::ToolArgs(
                    ev[1].as_str().expect("tool args chunk").to_string(),
                )),
                "tool_call" => items.push(Item::ToolCall(
                    ev[1].as_str().expect("tool name").to_string(),
                    ev[2].clone(),
                )),
                other => panic!("unknown oracle event kind: {other}"),
            }
        }
    }
    items
}

/// Two items are equal when they are the same kind, their strings are the same, and for a
/// ToolCall the arguments compare by value (vals_eq below).
fn item_eq(a: &Item, b: &Item) -> bool {
    match (a, b) {
        (Item::Reasoning(x), Item::Reasoning(y)) => x == y,
        (Item::Text(x), Item::Text(y)) => x == y,
        (Item::ToolStart(x), Item::ToolStart(y)) => x == y,
        (Item::ToolArgs(x), Item::ToolArgs(y)) => x == y,
        (Item::ToolCall(xn, xa), Item::ToolCall(yn, ya)) => xn == yn && vals_eq(xa, ya),
        _ => false,
    }
}

/// A short rendering of an item for the first-difference report.
fn describe(item: &Item) -> String {
    match item {
        Item::Reasoning(s) => format!("Reasoning({s:.120})"),
        Item::Text(s) => format!("Text({s:.120})"),
        Item::ToolStart(name) => format!("ToolStart({name})"),
        Item::ToolArgs(s) => format!("ToolArgs({s:.120})"),
        Item::ToolCall(name, args) => format!("ToolCall({name}, {args:.120})"),
    }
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

    let mut tokens = 0usize;
    let mut raw_events = 0usize;
    let mut events_compared = 0usize;
    let mut differing = 0usize;
    let mut first_diff: Option<String> = None;

    for (i, (r, o)) in real.iter().zip(oracle.iter()).enumerate() {
        let ids = r["ids"].as_array().unwrap_or_else(|| panic!("reply {i}: ids"));
        let thinking = r["thinking"].as_bool().unwrap_or(true);
        let capped = r["capped"].as_bool().unwrap_or(false);
        let tools = r["tools"].as_array().unwrap_or_else(|| panic!("reply {i}: tools"));
        tokens += ids.len();

        let mut parser = ReplyParser::new(&tok, thinking, tools)
            .unwrap_or_else(|e| panic!("reply {i}: ReplyParser::new: {e}"));
        let mut events = Vec::new();
        for id in ids {
            let pushed = parser.push(id.as_u64().expect("id is a u64") as u32);
            raw_events += pushed.len();
            events.extend(pushed);
        }
        let finished = parser.finish(capped);
        raw_events += finished.len();
        events.extend(finished);
        let items = items_from_events(events);
        let expected = items_from_oracle(&o["steps"]);
        events_compared += items.len().min(expected.len());

        // Compare item by item over the common prefix; a count mismatch is a difference too.
        let common = items.len().min(expected.len());
        let mut diff_at = None;
        for j in 0..common {
            if !item_eq(&items[j], &expected[j]) {
                diff_at = Some(j);
                break;
            }
        }
        if items.len() != expected.len() || diff_at.is_some() {
            differing += 1;
            if first_diff.is_none() {
                first_diff = Some(match diff_at {
                    Some(j) => format!(
                        "reply {i}, item {j}: got {}, expected {}",
                        describe(&items[j]),
                        describe(&expected[j])
                    ),
                    None => {
                        let (more, fewer) = if items.len() > expected.len() {
                            (items.get(expected.len()), "got extra")
                        } else {
                            (expected.get(items.len()), "expected extra")
                        };
                        format!(
                            "reply {i}: item count: got {}, expected {}; {} item: {}",
                            items.len(),
                            expected.len(),
                            fewer,
                            more.map(describe).unwrap_or_default()
                        )
                    }
                });
            }
        }
    }

    println!("replies: {}", real.len());
    println!("tokens: {tokens}");
    println!("events compared: {events_compared} (raw parser events: {raw_events})");
    if differing > 0 {
        println!("replies differing: {differing}");
        println!("first difference: {}", first_diff.as_deref().unwrap_or("?"));
        panic!("{differing} replies differ from the oracle");
    }
}

