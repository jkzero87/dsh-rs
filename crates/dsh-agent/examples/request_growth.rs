//! Cost of producing one request per step while a conversation grows.
//! Compare with tools/request_growth.mjs, which does the same in Node.
//! Usage: request_growth rebuild|append STEPS OUT

use dsh_agent::conversation::Conversation;
use dsh_agent::{Message, RequestHead, ToolCall, build_request};
use serde_json::Value;
use std::time::Instant;

const RECORDING: &str = include_str!("../tests/fixtures/minimal-005-request.json");

fn message(recorded: &Value) -> Message {
    let text = |value: &Value| value.as_str().expect("string").to_string();
    match recorded["role"].as_str().expect("role") {
        "user" => Message::User(text(&recorded["content"])),
        "tool" => Message::ToolResult {
            content: text(&recorded["content"]),
            tool_call_id: text(&recorded["tool_call_id"]),
        },
        "assistant" => Message::Assistant {
            content: recorded["content"].as_str().map(str::to_string),
            reasoning_content: text(&recorded["reasoning_content"]),
            tool_calls: recorded["tool_calls"]
                .as_array()
                .expect("tool calls")
                .iter()
                .map(|call| ToolCall {
                    id: text(&call["id"]),
                    name: text(&call["function"]["name"]),
                    arguments: text(&call["function"]["arguments"]),
                })
                .collect(),
        },
        other => panic!("unexpected role {other}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let steps: usize = args[2].parse().expect("steps");
    let body: Value = serde_json::from_str(RECORDING).expect("recording");
    let recorded = body["messages"].as_array().expect("messages");
    let head = RequestHead {
        model: body["model"].as_str().expect("model").to_string(),
        max_completion_tokens: body["max_completion_tokens"].as_u64().expect("tokens") as u32,
        reasoning_effort: body["reasoning_effort"].as_str().expect("effort").to_string(),
    };
    // Messages 1-3 open the conversation; 4-11 are four (assistant, tool) pairs.
    let added = |step: usize| {
        let at = 4 + 2 * (step % 4);
        [message(&recorded[at]), message(&recorded[at + 1])]
    };

    let mut rounds = Vec::new();
    let mut last = String::new();
    for _ in 0..12 {
        let pairs: Vec<_> = (0..steps).map(added).collect();
        let mut history: Vec<Message> = recorded[1..4].iter().map(message).collect();
        let start = Instant::now();
        if args[1] == "append" {
            let mut conversation = Conversation::new(&head);
            history.iter().for_each(|message| conversation.push(message));
            for pair in &pairs {
                pair.iter().for_each(|message| conversation.push(message));
                std::hint::black_box(conversation.request());
            }
            rounds.push(start.elapsed().as_secs_f64() * 1e3);
            last = conversation.request().to_string();
        } else {
            for pair in pairs {
                history.extend(pair);
                last = std::hint::black_box(build_request(&history, &head));
            }
            rounds.push(start.elapsed().as_secs_f64() * 1e3);
        }
    }
    std::fs::write(&args[3], &last).expect("write last request");
    let mut warm = rounds[4..].to_vec();
    warm.sort_by(f64::total_cmp);
    println!(
        "Rust {} {steps} steps: first {:.2} ms, warm median {:.2} ms, last request {} bytes",
        args[1],
        rounds[0],
        warm[4],
        last.len()
    );
}
