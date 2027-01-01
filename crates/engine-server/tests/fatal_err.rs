//! 2026-12-31: the broken-card fault over HTTP, against the fixture
//! engine (`tests/fixtures/fatal_engine.py`, the slot protocol with the
//! prompt length and the run's answer under control).
//!
//! Test 5 (FIX 4): an illegal memory access line gives the client the error
//! and the server exits with code 3; another ERR line leaves it alive.

use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const TEST_KEY: &str = "fatal-err-http-key";

/// The exact chunk the window error renders to (error_chunk: any text that
/// is not "IMAGE ERR " is the message itself, server_error, code 500).
fn error_chunk(message: &str) -> String {
    format!(
        "data: {{\"error\":{{\"message\":\"{message}\",\"type\":\"server_error\",\"code\":500}}}}\n\n"
    )
}

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn key_file(tag: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("test-key-{tag}"))
}

fn tokenizer_dir() -> PathBuf {
    workspace("assets/qwen4-tokenizer")
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fatal_engine.py")
}

/// A chat request, like the ones tests/image_err.rs sends.
fn chat_request() -> Value {
    serde_json::json!({
        "model": "fake",
        "stream": true,
        "max_tokens": 100,
        "enable_thinking": false,
        "messages": [{"role": "user", "content": "hola"}]
    })
}

/// The server child: the binary in front of the fixture engine with `extra`
/// as its arguments, waiting for the "listening" line it prints once it binds
/// (an event, never a sleep).
struct Server {
    child: Child,
}

fn start_server(listen: &str, tag: &str, extra: &[&str]) -> Server {
    fs::write(key_file(tag), format!("{TEST_KEY}\n")).expect("cannot write the key file");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_engine-server"));
    cmd.args(["--listen", listen])
        .arg("--api-key-file")
        .arg(key_file(tag))
        .arg("--model-name")
        .arg("fake")
        .arg("--")
        .arg("python3")
        .arg(fixture())
        .arg("--vocab")
        .arg(tokenizer_dir());
    cmd.args(extra);
    cmd.env("DSH_TOKENIZER_DIR", tokenizer_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("cannot spawn engine-server");
    // Drain stderr so the child never blocks on it; surface it on a failure.
    let stderr = child.stderr.take().expect("no stderr pipe");
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("engine-server stderr: {line}");
        }
    });
    let stdout = child.stdout.take().expect("no stdout pipe");
    let mut lines = BufReader::new(stdout).lines();
    loop {
        match lines.next() {
            Some(Ok(line)) => {
                if line.starts_with("engine-server: listening on ") {
                    break;
                }
            }
            Some(Err(e)) => panic!("the server's stdout errored: {e}"),
            None => panic!("the server exited before it listened"),
        }
    }
    Server { child }
}

impl Server {
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }
    fn wait(&mut self) -> std::process::ExitStatus {
        self.child.wait().expect("the child waits")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// POST the body to /v1/chat/completions and read the whole response (the
/// shape tests/image_err.rs reads: the status line and the body, chunked
/// encoding unwrapped).
fn post(listen: &str, body: &[u8]) -> (String, Vec<u8>) {
    let stream = TcpStream::connect(listen).expect("cannot connect");
    stream.set_nodelay(true).ok();
    let head = format!(
        "POST /v1/chat/completions HTTP/1.1\r\n\
         Host: {listen}\r\n\
         Authorization: Bearer {TEST_KEY}\r\n\
         Content-Type: application/json\r\n\
         Accept: text/event-stream\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n",
        body.len()
    );
    let mut stream = stream;
    stream.write_all(head.as_bytes()).expect("send the head");
    stream.write_all(body).expect("send the body");
    stream.flush().expect("flush");
    let mut reader = BufReader::new(stream.try_clone().expect("clone the socket"));
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("read the status line");
    let mut chunked = false;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read a header");
        assert!(n > 0, "the connection closed inside the headers");
        let line = line.trim_end_matches(['\r', '\n']).to_string();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }
    let mut out: Vec<u8> = Vec::new();
    if chunked {
        loop {
            let mut size_line = String::new();
            let n = reader.read_line(&mut size_line).expect("read a chunk size");
            assert!(n > 0, "the connection closed mid-chunk");
            let size_str = size_line.trim_end_matches(['\r', '\n']);
            let size = usize::from_str_radix(size_str, 16).expect("parse a chunk size");
            if size == 0 {
                break;
            }
            let mut buf = vec![0u8; size];
            reader.read_exact(&mut buf).expect("read a chunk");
            out.extend_from_slice(&buf);
            let mut crlf = [0u8; 2];
            reader
                .read_exact(&mut crlf)
                .expect("read the chunk trailer");
            assert_eq!(&crlf, b"\r\n", "a chunk is not followed by CRLF");
        }
    } else {
        reader.read_to_end(&mut out).expect("read the body");
    }
    (status_line.trim_end().to_string(), out)
}

/// Test 5 (FIX 4), the broken card: the run answers an ERR line naming an
/// illegal memory access. The client gets the error, then the server stops
/// the engine and takes its dead-engine path: it exits with code 3, which
/// tools/engine_watch.sh restarts on.
#[test]
fn an_illegal_memory_access_line_ends_the_server_with_code_3() {
    let listen = "127.0.0.1:8300";
    let mut server = start_server(
        listen,
        "fatal-illegal",
        &[
            "--context",
            "4096",
            "--err-bgen",
            "zeroing slot 0's state: an illegal memory access was encountered",
        ],
    );

    let body = serde_json::to_vec(&chat_request()).expect("serialize the request");
    let (status, chunk) = post(listen, &body);
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "the failed request must still be a 200 stream, got {status:?}"
    );
    let chunk = String::from_utf8_lossy(&chunk).into_owned();
    assert_eq!(
        chunk,
        error_chunk(
            "ERR zeroing slot 0's state: an illegal memory access was encountered"
        ),
        "the client must get the engine's error line"
    );

    // The server exits with code 3 once the bodies in flight have ended.
    let exit = server.wait();
    assert_eq!(exit.code(), Some(3), "the server must exit with code 3");
}

/// Test 5 (FIX 4), any other ERR line: the client gets the error and the
/// server stays alive — the next request is served.
#[test]
fn another_err_line_keeps_the_server_alive() {
    let listen = "127.0.0.1:8301";
    let mut server = start_server(
        listen,
        "fatal-alive",
        &[
            "--context",
            "4096",
            "--err-bgen",
            "BGEN 1: forced error for the test",
        ],
    );

    let body = serde_json::to_vec(&chat_request()).expect("serialize the request");
    let (status, chunk) = post(listen, &body);
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "the failed request must still be a 200 stream, got {status:?}"
    );
    let chunk = String::from_utf8_lossy(&chunk).into_owned();
    assert_eq!(
        chunk,
        error_chunk("ERR BGEN 1: forced error for the test"),
        "the client must get the engine's error line"
    );

    // The server is alive: it serves the next request, which runs.
    assert!(
        server.try_wait().expect("try_wait").is_none(),
        "an ERR line that is not a broken card must leave the server alive"
    );
    let (status, reply) = post(listen, &body);
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "the next request must be a 200 stream, got {status:?}"
    );
    let reply = String::from_utf8_lossy(&reply).into_owned();
    assert!(
        reply.contains("data: [DONE]"),
        "the next request must finish with [DONE], got {reply:?}"
    );
}