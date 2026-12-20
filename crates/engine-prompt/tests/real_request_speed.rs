//! Rendering speed on one real request body (ignored by default; needs a file):
//!   PROMPT_BODY=scratch/engine-ab/req-E.json \
//!     cargo test --release -p engine-prompt --test real_request_speed -- --ignored --nocapture
//!
//! Parses the body once, then times only render() 200 times. Prints the median
//! and min in milliseconds, plus the number of segments and total bytes.
//! Informational: timing numbers belong in RESULTS.md, not in a gate.

use serde_json::Value;
use std::time::Instant;

const ROUNDS: usize = 200;

#[test]
#[ignore]
fn real_request_speed() {
    let path = std::env::var("PROMPT_BODY").expect("PROMPT_BODY not set");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    let body: Value =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path} is valid JSON: {e}"));

    let mut times: Vec<f64> = Vec::with_capacity(ROUNDS);
    let mut segs = engine_prompt::render(&body).expect("render succeeds");
    for _ in 0..ROUNDS {
        let t = Instant::now();
        segs = engine_prompt::render(&body).expect("render succeeds");
        times.push(t.elapsed().as_secs_f64());
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let med = (times[ROUNDS / 2 - 1] + times[ROUNDS / 2]) / 2.0;
    let min = times[0];
    let bytes: usize = segs.iter().map(|s| s.text.len()).sum();

    println!("median: {:.4} ms over {ROUNDS} renders", med * 1e3);
    println!("min: {:.4} ms", min * 1e3);
    println!("segments: {}", segs.len());
    println!("total bytes: {bytes}");
}