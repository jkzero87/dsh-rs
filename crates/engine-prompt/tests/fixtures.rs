//! Committed oracle expectations: tests/fixtures/cases.jsonl (request bodies)
//! and tests/fixtures/expected.jsonl (the output of tools/prompt_oracle.py
//! running Basalt 0.9.0's own openai_to_messages + Qwen4ChatEncoder over the
//! same bodies). Every case must match: either the same segments (text +
//! special) or the same error message (Basalt's "ValueError: " prefix aside).
//!
//! Regenerate after a Basalt change:
//!   python3 tools/prompt_oracle.py ~/engines/basalt-0.9.0 \
//!     < crates/engine-prompt/tests/fixtures/cases.jsonl \
//!     > crates/engine-prompt/tests/fixtures/expected.jsonl

use serde_json::Value;
use std::path::PathBuf;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn read_lines(name: &str) -> Vec<Value> {
    let path = fixtures_dir().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("fixture line is valid JSON"))
        .collect()
}

fn segments_of(v: &Value) -> Vec<(String, bool)> {
    v.get("segments")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|s| {
                    let t = s.get(0).and_then(Value::as_str).unwrap_or("").to_string();
                    let sp = s.get(1).and_then(Value::as_bool).unwrap_or(false);
                    (t, sp)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn every_case_matches_the_committed_oracle_output() {
    let cases = read_lines("cases.jsonl");
    let expected = read_lines("expected.jsonl");
    assert_eq!(
        cases.len(),
        expected.len(),
        "cases.jsonl and expected.jsonl must have the same number of lines"
    );
    assert!(!cases.is_empty());
    let mut n_seg = 0;
    let mut n_err = 0;
    for (i, (body, exp)) in cases.iter().zip(&expected).enumerate() {
        let got = engine_prompt::render(body);
        if let Some(err) = exp.get("error").and_then(Value::as_str) {
            n_err += 1;
            let msg = match got {
                Err(msg) => msg,
                Ok(_) => panic!("case {i}: expected error {err:?}, got Ok"),
            };
            let want = err
                .strip_prefix("ValueError: ")
                .unwrap_or(err);
            assert_eq!(msg, want, "case {i} error message");
        } else {
            n_seg += 1;
            let segs = match got {
                Ok(s) => s,
                Err(e) => panic!("case {i}: expected segments, got Err({e})"),
            };
            let want = segments_of(exp);
            assert_eq!(
                segs.len(),
                want.len(),
                "case {i}: segment count {} vs {}",
                segs.len(),
                want.len()
            );
            for (k, (s, w)) in segs.iter().zip(&want).enumerate() {
                assert_eq!(
                    (&*s.text, s.special),
                    (w.0.as_str(), w.1),
                    "case {i}: segment {k} differs\n  got:  {:?}\n  want: {:?}",
                    (&*s.text, s.special),
                    w
                );
            }
        }
    }
    eprintln!(
        "{} cases: {} segment outputs, {} error outputs",
        cases.len(),
        n_seg,
        n_err
    );
}