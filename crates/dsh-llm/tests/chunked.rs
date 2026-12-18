//! Feed each recorded fixture through StreamParser in small pieces: no matter
//! where the piece boundaries fall, the parsed turn must equal the one from
//! parsing the whole stream at once.

use std::fs;
use std::path::PathBuf;

use dsh_llm::{parse_stream, StreamParser};

/// Split sizes: byte-at-a-time, pairs, an odd size, one SSE-ish chunk and one
/// larger than any fixture.
const SPLIT_SIZES: [usize; 5] = [1, 2, 7, 64, 4096];

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn check_fixture(step: u8) {
    let dir = fixtures_dir();
    let raw_path = dir.join(format!("{step:03}-response.raw"));
    let raw =
        fs::read(&raw_path).unwrap_or_else(|e| panic!("reading {}: {e}", raw_path.display()));
    let whole = parse_stream(&raw)
        .unwrap_or_else(|e| panic!("step {step:03}: parse_stream failed: {e}"));
    let whole_json = whole.turn_to_json();

    for size in SPLIT_SIZES {
        let mut parser = StreamParser::new();
        for (piece, bytes) in raw.chunks(size).enumerate() {
            parser.feed(bytes).unwrap_or_else(|e| {
                panic!("step {step:03}, split {size}, piece {piece}: feed failed: {e}")
            });
        }
        let turn = parser.finish().unwrap_or_else(|e| {
            panic!("step {step:03}, split {size}: finish failed: {e}")
        });
        assert_eq!(
            turn.turn_to_json(),
            whole_json,
            "step {step:03}, split {size}: chunked parse differs from whole-stream parse"
        );
    }
}

#[test]
fn step_001_matches_whole_stream_when_chunked() {
    check_fixture(1);
}

#[test]
fn step_002_matches_whole_stream_when_chunked() {
    check_fixture(2);
}

#[test]
fn step_003_matches_whole_stream_when_chunked() {
    check_fixture(3);
}