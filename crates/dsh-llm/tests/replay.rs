//! Replay the recorded Basalt streams: each fixture must parse into exactly
//! the assistant message dsh recorded for it.

use std::fs;
use std::path::PathBuf;

use dsh_llm::parse_stream;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn check_fixture(step: u8) {
    let dir = fixtures_dir();
    let raw_path = dir.join(format!("{step:03}-response.raw"));
    let raw =
        fs::read(&raw_path).unwrap_or_else(|e| panic!("reading {}: {e}", raw_path.display()));
    let expected_path = dir.join(format!("{step:03}-expected.json"));
    let expected_text = fs::read_to_string(&expected_path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", expected_path.display()));
    let expected: serde_json::Value = serde_json::from_str(&expected_text)
        .unwrap_or_else(|e| panic!("parsing {}: {e}", expected_path.display()));

    let turn = parse_stream(&raw)
        .unwrap_or_else(|e| panic!("step {step:03}: parse_stream failed: {e}"));
    let got = turn.turn_to_json();
    assert_eq!(
        got, expected,
        "step {step:03}: parser output differs from what dsh recorded\ngot:\n{got:#}\nexpected:\n{expected:#}"
    );
}

#[test]
fn step_001_matches_dsh() {
    check_fixture(1);
}

#[test]
fn step_002_matches_dsh() {
    check_fixture(2);
}

#[test]
fn step_003_matches_dsh() {
    check_fixture(3);
}
