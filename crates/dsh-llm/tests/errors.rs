//! A parse error in the middle of a stream must not leave the parser with an
//! inconsistent buffer: after an error, feeding more data must not panic.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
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

/// A tiny model server: it takes one connection, drains the whole request (the
/// head up to the blank line, then the body the head declares, so the close is
/// clean), and answers with one SSE error chunk carrying the given message and
/// code. Returns the port it listens on.
fn serve_error_chunk(message: &str, code: i64) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the fake server");
    let port = listener.local_addr().expect("the fake server's port").port();
    let chunk = serde_json::json!({"error": {"message": message, "code": code}});
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {chunk}\n\n"
    );
    std::thread::spawn(move || {
        let Ok((mut stream, _peer)) = listener.accept() else {
            return;
        };
        let mut head: Vec<u8> = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(&b"\r\n\r\n"[..]) {
            match stream.read(&mut byte) {
                Ok(0) => return,
                Ok(_) => head.push(byte[0]),
                Err(_) => return,
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let mut length = 0usize;
        for line in head.lines() {
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0u8; length];
        let _ = stream.read_exact(&mut body);
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    });
    port
}

/// An error chunk ends the call with the model server's message, and the
/// retryability follows the code: 400 is not retryable, 500 is.
#[test]
fn server_error_chunks_carry_the_message_and_the_retryability() {
    // HOME with an API key: client::call reads ~/.config/llama/api_key. One
    // test function sets the environment once; the parser test above never
    // reads HOME. The name carries the nanoseconds of the clock, so a
    // folder left by an old run never collides, and the folder is removed
    // when the test ends, also when it fails.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let home = std::env::temp_dir().join(format!("dsh-llm-errors-home-{nanos}"));
    fs::create_dir_all(home.join(".config/llama")).expect("make the home dirs");
    fs::write(home.join(".config/llama/api_key"), "test-key\n").expect("write the key");
    struct TempFolder(std::path::PathBuf);
    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _folder = TempFolder(home.clone());
    std::env::set_var("HOME", &home);

    // Code 400: the message is the server's, and the call is not retryable.
    let port = serve_error_chunk("bad header", 400);
    let base = format!("http://127.0.0.1:{port}/v1");
    let err = dsh_llm::client::call(b"{}", &base)
        .err()
        .expect("the error chunk must fail the call");
    assert_eq!(err.message, "the model server: bad header");
    assert!(!err.retryable, "code 400 must not be retryable");

    // Code 500: the message is the server's, and the call is retryable.
    let port = serve_error_chunk("boom", 500);
    let base = format!("http://127.0.0.1:{port}/v1");
    let err = dsh_llm::client::call(b"{}", &base)
        .err()
        .expect("the error chunk must fail the call");
    assert_eq!(err.message, "the model server: boom");
    assert!(err.retryable, "code 500 must be retryable");
}