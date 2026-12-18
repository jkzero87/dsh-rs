//! A parse error in the middle of a stream must not leave the parser with an
//! inconsistent buffer: after an error, feeding more data must not panic.

use std::fs;
use std::path::PathBuf;

use dsh_llm::StreamParser;

#[test]
fn feed_after_error_does_not_panic() {
    let mut parser = StreamParser::new();

    // A malformed JSON chunk must make feed fail...
    let err = parser
        .feed(b"data: {not json}\n")
        .expect_err("invalid JSON must fail the feed");
    assert!(
        err.contains("invalid JSON"),
        "unexpected error message: {err}"
    );

    // ...and feeding a whole valid stream into the same parser afterwards
    // must work: no panic, and the fixture parses as a tool-use turn.
    let raw = fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/002-response.raw"),
    )
    .expect("reading fixture 002-response.raw");
    parser.feed(&raw).expect("feed after error must not panic");

    let turn = parser.finish().expect("finish after error");
    assert_eq!(turn.stop_reason, "toolUse");
}