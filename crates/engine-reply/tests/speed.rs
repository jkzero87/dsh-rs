//! Piece E3a's speed test: reply parsing over the 223 real replies, release build, 20 runs,
//! median microseconds per token for push() plus finish(). Parser construction and the
//! vocabulary load are reported on their own and are not timed. Ignored by default; run it,
//! then run scratch/e3/speed_py.py on the same replies, so both sides parse one to one:
//!
//!   cargo test --release -p engine-reply --test speed -- --ignored speed_replies --nocapture
//!   ~/engines/basalt-0.9.0/.venv/bin/python scratch/e3/speed_py.py ~/engines/basalt-0.9.0 scratch/e2/tok

use engine_reply::ReplyParser;
use engine_tokenizer::Tokenizer;

fn median_us(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    let n = samples.len();
    (samples[n / 2 - 1] + samples[n / 2]) / 2.0
}

const RUNS: usize = 20;

#[test]
#[ignore]
fn speed_replies() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    // The vocabulary load, counted once and reported on its own (not timed).
    let t = std::time::Instant::now();
    let tok = Tokenizer::load(root.join("scratch/e2/tok")).expect("load the real vocabulary");
    let load_ms = t.elapsed().as_secs_f64() * 1e3;

    // The 223 real replies, read once.
    let text =
        std::fs::read_to_string(root.join("scratch/e3/real.jsonl")).expect("read real.jsonl");
    let replies: Vec<serde_json::Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("real.jsonl line is valid JSON"))
        .collect();
    assert!(!replies.is_empty(), "real.jsonl is empty");
    let total_tokens: usize = replies
        .iter()
        .map(|r| r["ids"].as_array().map_or(0, Vec::len))
        .sum();

    // Each run parses every reply: a fresh parser per reply (built outside the timed
    // region), then push() + finish() over all of its ids (timed).
    let mut samples: Vec<f64> = Vec::with_capacity(RUNS);
    let mut events = 0usize;
    for _ in 0..RUNS {
        let t = std::time::Instant::now();
        let mut n = 0usize;
        for r in &replies {
            let ids = r["ids"].as_array().expect("ids");
            let thinking = r["thinking"].as_bool().unwrap_or(true);
            let capped = r["capped"].as_bool().unwrap_or(false);
            let tools = r["tools"].as_array().expect("tools");
            let mut parser =
                ReplyParser::new(&tok, thinking, tools).expect("ReplyParser::new");
            for id in ids {
                n += parser.push(id.as_u64().expect("id is a u64") as u32).len();
            }
            n += parser.finish(capped).len();
        }
        samples.push(t.elapsed().as_secs_f64() * 1e6 / total_tokens as f64);
        events = n;
    }

    println!(
        "replies: {}, tokens: {}, events: {}",
        replies.len(),
        total_tokens,
        events
    );
    println!("vocabulary load: {:.1} ms", load_ms);
    println!(
        "median: {:.3} µs/token over {RUNS} runs (push() + finish())",
        median_us(&mut samples)
    );
}