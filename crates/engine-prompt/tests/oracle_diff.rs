//! Live oracle diff (ignored by default; needs the Basalt tree):
//!   PROMPT_ORACLE_BASALT=~/engines/basalt-0.9.0 \
//!     cargo test --release -p engine-prompt --test oracle_diff -- --ignored --nocapture
//!
//! Runs tools/prompt_oracle.py over tests/fixtures/cases.jsonl and compares
//! three ways: this crate vs the fresh oracle output, and the fresh oracle
//! output vs the committed expected.jsonl (the second catches Basalt drift).

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn cases_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/cases.jsonl")
}

fn expected_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/expected.jsonl")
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

fn same_output(
    got: Result<Vec<engine_prompt::Segment<'_>>, String>,
    exp: &Value,
) -> Result<(), String> {
    if let Some(err) = exp.get("error").and_then(Value::as_str) {
        let want = err.strip_prefix("ValueError: ").unwrap_or(err);
        return match got {
            Ok(_) => Err(format!("expected error {want:?}, got segments")),
            Err(msg) if msg == want => Ok(()),
            Err(msg) => Err(format!("error differs:\n  got:  {msg}\n  want: {want}")),
        };
    }
    let want = segments_of(exp);
    let segs = match got {
        Ok(s) => s,
        Err(e) => return Err(format!("expected segments, got Err({e})")),
    };
    if segs.len() != want.len() {
        return Err(format!(
            "segment count {} vs {}",
            segs.len(),
            want.len()
        ));
    }
    for (k, (s, w)) in segs.iter().zip(&want).enumerate() {
        if (&*s.text, s.special) != (w.0.as_str(), w.1) {
            return Err(format!(
                "segment {k} differs:\n  got:  {:?}\n  want: {:?}",
                (&*s.text, s.special),
                w
            ));
        }
    }
    Ok(())
}

#[test]
#[ignore]
fn crate_vs_live_oracle() {
    let basalt = match std::env::var("PROMPT_ORACLE_BASALT") {
        Ok(b) => b,
        Err(_) => {
            eprintln!("PROMPT_ORACLE_BASALT not set; skipping");
            return;
        }
    };
    let oracle = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/prompt_oracle.py");
    let cases = std::fs::read_to_string(cases_path()).expect("read cases.jsonl");

    let out = Command::new("python3")
        .arg(&oracle)
        .arg(&basalt)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(cases.as_bytes())?;
            child.wait_with_output()
        })
        .expect("run prompt_oracle.py");
    if !out.status.success() {
        panic!(
            "oracle failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let fresh: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("oracle line is valid JSON"))
        .collect();
    let bodies: Vec<Value> = cases
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("case line is valid JSON"))
        .collect();
    assert_eq!(bodies.len(), fresh.len(), "oracle answered every case");

    // Fresh oracle vs the committed expectations (Basalt drift detector).
    let committed = std::fs::read_to_string(expected_path()).expect("read expected.jsonl");
    let committed: Vec<Value> = committed
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("expected line is valid JSON"))
        .collect();
    let mut drift = 0;
    for (i, (f, c)) in fresh.iter().zip(&committed).enumerate() {
        if f != c {
            drift += 1;
            eprintln!("case {i}: fresh oracle differs from committed expected.jsonl");
        }
    }

    // This crate vs the fresh oracle.
    let mut bad = 0;
    for (i, (body, exp)) in bodies.iter().zip(&fresh).enumerate() {
        if let Err(msg) = same_output(engine_prompt::render(body), exp) {
            bad += 1;
            eprintln!("case {i}: {msg}");
        }
    }
    eprintln!(
        "{} cases: {} crate-vs-oracle mismatches, {} oracle-vs-committed drifts",
        bodies.len(),
        bad,
        drift
    );
    assert_eq!(bad, 0, "crate differs from the live oracle");
    assert_eq!(drift, 0, "Basalt output drifted from the committed expectations");
}