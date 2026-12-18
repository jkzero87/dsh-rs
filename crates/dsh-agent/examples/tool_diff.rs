//! The Rust bash/read formatters over the cases that tools/tool_diff_oracle.mjs
//! runs through dsh's own code.
//! Usage: tool_diff diff|bench CASES [OUT]

use dsh_agent::bash_output::{BashResult, Exit, Stream, render_bash};
use dsh_agent::read_output::render_read;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::time::Instant;

fn stream(value: &Value) -> Stream<'_> {
    Stream {
        text: value["text"].as_str().expect("text"),
        truncated: value["truncated"].as_bool().expect("truncated"),
        spill_path: value["spillPath"].as_str(),
    }
}

fn render(case: &Value, files: &HashMap<&str, Vec<u8>>) -> String {
    if case["kind"] == "bash" {
        return render_bash(&BashResult {
            stdout: stream(&case["stdout"]),
            stderr: stream(&case["stderr"]),
            exit: match case["signal"].as_str() {
                Some(name) => Exit::Signal(name),
                None => Exit::Code(case["exitCode"].as_i64().expect("exit code") as i32),
            },
            timed_out_ms: case["timeoutMs"].as_u64(),
            stopped: case["stopped"].as_str(),
            // No recorded case carries a sandbox denial (piece 8 step 12).
            denied_mode: None,
        });
    }
    let path = case["path"].as_str().expect("path");
    let text = std::str::from_utf8(&files[path]).expect("UTF-8");
    // dsh's TextDecoder drops a leading byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let number = |name: &str| case[name].as_u64().map(|n| n as usize);
    render_read(path, path, text, number("offset"), number("limit"))
        .unwrap_or_else(|error| format!("ERR {error}"))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let source = fs::read_to_string(&args[2]).expect("read cases");
    let cases: Vec<Value> = source
        .lines()
        .map(|line| serde_json::from_str(line).expect("case"))
        .collect();
    let mut files = HashMap::new();
    for path in cases.iter().filter_map(|case| case["path"].as_str()) {
        files
            .entry(path)
            .or_insert_with(|| fs::read(path).expect("read file"));
    }

    if args[1] == "diff" {
        let mut out = String::new();
        for case in &cases {
            out.push_str(&serde_json::to_string(&render(case, &files)).expect("JSON"));
            out.push('\n');
        }
        fs::write(&args[3], out).expect("write output");
        return;
    }
    let real: Vec<&Value> = cases.iter().filter(|case| case["kind"] == "real").collect();
    let mut rounds = Vec::new();
    let mut bytes = 0;
    for _ in 0..12 {
        let start = Instant::now();
        for case in &real {
            bytes += render(case, &files).len();
        }
        rounds.push(start.elapsed().as_secs_f64() * 1e6 / real.len() as f64);
    }
    let mut warm = rounds[4..].to_vec();
    warm.sort_by(f64::total_cmp);
    println!(
        "Rust first {:.2} us/read, warm median {:.2} us/read ({} reads, {bytes} bytes)",
        rounds[0],
        warm[4],
        real.len()
    );
}
