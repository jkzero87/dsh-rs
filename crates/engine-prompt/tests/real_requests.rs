//! Real-request diff (ignored by default; needs generated files):
//!   PROMPT_IN=scratch/e1/real.jsonl \
//!   PROMPT_EXPECTED=scratch/e1/real-expected.jsonl \
//!     cargo test --release -p engine-prompt --test real_requests -- --ignored --nocapture
//!
//! PROMPT_IN: one request body per line (the crate's input). PROMPT_EXPECTED:
//! the oracle output for those bodies ({"segments": [[text, special], ...]} or
//! {"error": ...}). Compares text and special for every segment; a line where
//! the oracle returned an error counts as an error, not as equal.

use serde_json::Value;

fn read_jsonl(path: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("line is valid JSON"))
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
#[ignore]
fn real_requests() {
    let in_path = std::env::var("PROMPT_IN").expect("PROMPT_IN not set");
    let exp_path = std::env::var("PROMPT_EXPECTED").expect("PROMPT_EXPECTED not set");
    let bodies = read_jsonl(&in_path);
    let expected = read_jsonl(&exp_path);
    assert_eq!(
        bodies.len(),
        expected.len(),
        "PROMPT_IN and PROMPT_EXPECTED must have the same number of lines"
    );

    let mut lines = 0;
    let mut segs_compared = 0;
    let mut errors = 0;
    let mut first_diff: Option<String> = None;
    for (i, (body, exp)) in bodies.iter().zip(&expected).enumerate() {
        lines += 1;
        if let Some(err) = exp.get("error").and_then(Value::as_str) {
            // An oracle error line counts as an error, not as equal.
            errors += 1;
            if first_diff.is_none() {
                first_diff = Some(format!("line {i}: oracle error: {err}"));
            }
            continue;
        }
        let want = segments_of(exp);
        match engine_prompt::render(body) {
            Ok(segs) => {
                segs_compared += segs.len();
                if segs.len() != want.len() {
                    errors += 1;
                    if first_diff.is_none() {
                        first_diff = Some(format!(
                            "line {i}: segment count {} vs {}",
                            segs.len(),
                            want.len()
                        ));
                    }
                } else {
                    for (k, (s, w)) in segs.iter().zip(&want).enumerate() {
                        if (&*s.text, s.special) != (w.0.as_str(), w.1) {
                            errors += 1;
                            if first_diff.is_none() {
                                first_diff = Some(format!(
                                    "line {i}: segment {k} differs\n  got:  ({:?}, {})\n  want: ({:?}, {})",
                                    &*s.text,
                                    s.special,
                                    w.0,
                                    w.1
                                ));
                            }
                            break; // one difference per line is enough
                        }
                    }
                }
            }
            Err(e) => {
                errors += 1;
                if first_diff.is_none() {
                    first_diff = Some(format!("line {i}: expected segments, got Err({e})"));
                }
            }
        }
    }
    println!("lines compared: {lines}");
    println!("segments compared: {segs_compared}");
    println!("errors: {errors}");
    match first_diff {
        Some(d) => println!("first difference: {d}"),
        None => println!("first difference: none"),
    }
    assert_eq!(errors, 0, "real requests differ from the oracle");
}