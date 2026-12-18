use dsh_agent::{build_first_request, time_line, RequestInput};
use std::fs;

/// Split the first line of a time-line message:
/// `Time sampled while preparing turn 1, step 1: 2026-12-18T01:02:01-05:00[America/Bogota]`
fn split_time_line(text: &str) -> (u32, u32, String, String) {
    let line = text.lines().next().expect("time line has a first line");
    let rest = line
        .strip_prefix("Time sampled while preparing turn ")
        .expect("time line prefix");
    let (turn, rest) = rest.split_once(", step ").expect("step separator");
    let (step, rest) = rest.split_once(": ").expect("timestamp separator");
    let (timestamp, rest) = rest.split_once('[').expect("zone opening bracket");
    let zone = rest.strip_suffix(']').expect("zone closing bracket");
    (
        turn.parse().expect("turn is a number"),
        step.parse().expect("step is a number"),
        timestamp.to_string(),
        zone.to_string(),
    )
}

#[test]
fn first_request_matches_fixture_byte_for_byte() {
    let fixture_path =
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/minimal-001-request.json");
    let fixture = fs::read_to_string(fixture_path).expect("read fixture");

    // All input values are taken from the fixture itself.
    let body: serde_json::Value = serde_json::from_str(&fixture).expect("fixture parses");
    let model = body["model"].as_str().expect("model string").to_string();
    let messages = body["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 4, "fixture has 4 messages");
    let task = messages[1]["content"].as_str().expect("task string").to_string();
    let runtime_context = messages[2]["content"]
        .as_str()
        .expect("runtime context string")
        .to_string();
    let (turn, step, timestamp, zone) =
        split_time_line(messages[3]["content"].as_str().expect("time line string"));
    let max_completion_tokens = body["max_completion_tokens"]
        .as_u64()
        .expect("max_completion_tokens number") as u32;
    let reasoning_effort = body["reasoning_effort"]
        .as_str()
        .expect("reasoning_effort string")
        .to_string();

    let input = RequestInput {
        model,
        task,
        runtime_context,
        time_line: time_line(turn, step, &timestamp, &zone),
        max_completion_tokens,
        reasoning_effort,
    };

    let built = build_first_request(&input);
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
            "built != fixture\nfirst differing byte offset: {off}\nbuilt   [{lo}..{hi_b}]: {}\nfixture [{lo}..{hi_f}]: {}",
            String::from_utf8_lossy(&b[lo..hi_b]),
            String::from_utf8_lossy(&f[lo..hi_f]),
        );
    }
}
