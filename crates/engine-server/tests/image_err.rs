//! The image-error piece over HTTP. The engine-server binary is put in front of
//! the fake image engine (`tools/image_engine.py`, the one `tests/images.rs`
//! uses), told to fail on the 1st image. The failed request's body must be the
//! one error chunk of the task (a `data:` line, an empty line after it, no
//! `[DONE]`), and the next request must be served. The read is raw HTTP so the
//! exact bytes of the chunk are checked, not just what a parser makes of them.

use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const LISTEN: &str = "127.0.0.1:8298";
const TEST_KEY: &str = "image-err-http-key";

/// The exact chunk the task asks for, for the 1st image of the fake engine.
const EXPECTED_ERROR_CHUNK: &str = "data: {\"error\":{\"message\":\"the engine could not read an image: the fake engine was told to fail on image 1\",\"type\":\"invalid_request_error\",\"code\":400}}\n\n";

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn key_file() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("test-key-image-err")
}

fn tokenizer_dir() -> PathBuf {
    workspace("assets/qwen4-tokenizer")
}

fn stdin_log() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("image-err-http-stdin.log")
}

/// Base64 of a tiny PNG (copied from tests/images.rs).
fn b64(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(CHARS[(n >> 18) as usize] as char);
        out.push(CHARS[(n >> 12 & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(CHARS[(n >> 6 & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(CHARS[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// A chat request carrying one image, like the ones tests/images.rs sends.
fn image_request() -> Value {
    let image = [0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    serde_json::json!({
        "model": "fake",
        "stream": true,
        "max_tokens": 100,
        "enable_thinking": false,
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "hola"},
                {"type": "image_url",
                 "image_url": format!("data:image/png;base64,{}", b64(&image))}
            ]
        }]
    })
}

/// The server child: the binary in front of the image engine, waiting for the
/// "listening" line it prints once it binds (an event, never a sleep).
struct Server {
    child: Child,
}

fn start_server() -> Server {
    fs::write(key_file(), format!("{TEST_KEY}\n")).expect("cannot write the key file");
    let _ = fs::remove_file(stdin_log());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_engine-server"));
    cmd.args(["--listen", LISTEN])
        .arg("--api-key-file")
        .arg(key_file())
        .arg("--model-name")
        .arg("fake")
        .arg("--")
        .arg("python3")
        .arg(workspace("tools/image_engine.py"))
        .arg("--stdin-log")
        .arg(stdin_log())
        .arg("--vocab")
        .arg(tokenizer_dir())
        .arg("--err-on-image")
        .arg("1");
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

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// POST the body to /v1/chat/completions and read the whole response. The
/// status line and the body come back; chunked encoding is unwrapped when the
/// response carries it, otherwise the body is read to the end of the
/// connection (the request asks for Connection: close).
fn post(body: &[u8]) -> (String, Vec<u8>) {
    let stream = TcpStream::connect(LISTEN).expect("cannot connect");
    stream.set_nodelay(true).ok();
    let head = format!(
        "POST /v1/chat/completions HTTP/1.1\r\n\
         Host: {LISTEN}\r\n\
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

/// The 1st image fails with IMAGE ERR: the failed request's body is the one
/// error chunk of the task (no [DONE]), and the next request is served.
#[test]
fn image_err_reaches_the_client_and_the_next_request_works() {
    let _server = start_server();
    let body = serde_json::to_vec(&image_request()).expect("serialize the request");

    // The request the engine fails on.
    let (status, chunk) = post(&body);
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "the failed request must still be a 200 stream, got {status:?}"
    );
    let chunk = String::from_utf8_lossy(&chunk).into_owned();
    assert_eq!(
        chunk, EXPECTED_ERROR_CHUNK,
        "the failed request must carry exactly the error chunk"
    );
    assert!(
        !chunk.contains("[DONE]"),
        "the error chunk must not be followed by [DONE]"
    );

    // The next request: the engine's 2nd image, which it answers.
    let (status, reply) = post(&body);
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "the next request must be a 200 stream, got {status:?}"
    );
    let reply = String::from_utf8_lossy(&reply).into_owned();
    assert!(
        reply.contains("data: [DONE]"),
        "the next request must finish with [DONE], got {reply:?}"
    );
    assert!(
        !reply.contains("\"error\""),
        "the next request must not carry an error, got {reply:?}"
    );
}