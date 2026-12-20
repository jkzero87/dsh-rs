//! Rendering speed over the committed corpus. Informational: prints the
//! median and total of repeated full-corpus renders (run with --nocapture to
//! see them). The only assertion is that every case still renders without
//! panicking; timing numbers belong in RESULTS.md, not in a gate.

use serde_json::Value;
use std::path::PathBuf;
use std::time::Instant;

const ROUNDS: usize = 20;

#[test]
fn render_corpus_speed() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/cases.jsonl");
    let text = std::fs::read_to_string(&path).expect("read cases.jsonl");
    let bodies: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("case line is valid JSON"))
        .collect();

    let mut totals: Vec<f64> = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        let t = Instant::now();
        for body in &bodies {
            let _ = engine_prompt::render(body);
        }
        totals.push(t.elapsed().as_secs_f64());
    }
    totals.sort_by(|a, b| a.total_cmp(b));
    let med = totals[totals.len() / 2];
    let per_case_us = med * 1e6 / bodies.len() as f64;
    eprintln!(
        "{} cases x {} rounds: median {:.3} ms per corpus render ({per_case_us:.1} us/case), min {:.3} ms",
        bodies.len(),
        ROUNDS,
        med * 1e3,
        totals[0] * 1e3
    );
}