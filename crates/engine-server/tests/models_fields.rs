//! 2026-12-31: the two fields `GET /v1/models` reads from the engine
//! command line — `model_file` (the file name of `--model`, no folder) and
//! `cards` (how many cards `--gpu` lists).
//!
//! Each test starts the `engine-server` binary with the fixture engine
//! (`tests/fixtures/models_engine.py`) carrying the arguments under test,
//! then reads the model list over TCP with the key. `id` and
//! `context_length` stay as they are; a field whose argument is missing is
//! left out.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const TEST_KEY: &str = "models-fields-key";
const MODEL_NAME: &str = "qwen4-35b-a3b-nvfp4";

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
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models_engine.py")
}

/// The server child on `listen` with the fixture engine carrying `extra`
/// (the `--model` / `--gpu` arguments under test), waiting for its
/// "listening" line (an event, never a sleep).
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
        .arg(MODEL_NAME)
        .arg("--")
        .arg("python3")
        .arg(fixture());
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
    let mut lines = BufReader::new(stdout);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let mut line = String::new();
        let n = lines.read_line(&mut line).expect("read the server's stdout");
        assert!(n > 0, "the server exited before it listened");
        if line.starts_with("engine-server: listening on ") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the server never listened"
        );
    }
    Server { child }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// GET /v1/models with the key; the body read to EOF (the request carries
/// Connection: close), parsed as JSON.
fn get_models(listen: &str) -> serde_json::Value {
    let stream = TcpStream::connect(listen).expect("cannot connect");
    let head = format!(
        "GET /v1/models HTTP/1.1\r\nHost: {listen}\r\n\
         Authorization: Bearer {TEST_KEY}\r\nConnection: close\r\n\r\n"
    );
    let mut stream = stream;
    stream.write_all(head.as_bytes()).expect("send the request");
    stream.flush().expect("flush");
    let mut reader = BufReader::new(stream.try_clone().expect("clone the socket"));
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("read the status line");
    assert!(
        status_line.starts_with("HTTP/1.1 200"),
        "the status line is not 200: {status_line}"
    );
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read a header");
        assert!(n > 0, "the connection closed inside the headers");
        if line.trim_end_matches(['\r', '\n']).is_empty() {
            break;
        }
    }
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("read the body");
    serde_json::from_slice(&body)
        .unwrap_or_else(|e| panic!("the models body is not JSON: {e}: {}", String::from_utf8_lossy(&body)))
}

/// One model object's assertions that stay as they are: the id and the
/// context the engine reported at its start.
fn assert_unchanged_fields(body: &serde_json::Value) {
    let first = &body["data"][0];
    assert_eq!(first["id"], serde_json::json!(MODEL_NAME), "the id changed: {body}");
    assert_eq!(
        first["context_length"],
        serde_json::json!(131072),
        "the context_length changed: {body}"
    );
}

/// `--gpu 1` is 1 card and `--model`'s file name stands without its folder.
#[test]
fn one_gpu_card_and_the_model_file_name() {
    let listen = "127.0.0.1:8302";
    let server = start_server(
        listen,
        "models-one",
        &["--model", "/mnt/trabajo/modelos/swift/Swift-35B.gguf", "--gpu", "1"],
    );
    let body = get_models(listen);
    assert_unchanged_fields(&body);
    let first = &body["data"][0];
    assert_eq!(
        first["model_file"],
        serde_json::json!("Swift-35B.gguf"),
        "the model file differs: {body}"
    );
    assert_eq!(first["cards"], serde_json::json!(1), "the cards differ: {body}");
    drop(server);
}

/// `--gpu 1,0` lists two cards.
#[test]
fn two_gpu_cards() {
    let listen = "127.0.0.1:8303";
    let server = start_server(
        listen,
        "models-two",
        &["--model", "/mnt/trabajo/modelos/x/qwen4.gguf", "--gpu", "1,0"],
    );
    let body = get_models(listen);
    assert_unchanged_fields(&body);
    let first = &body["data"][0];
    assert_eq!(
        first["model_file"],
        serde_json::json!("qwen4.gguf"),
        "the model file differs: {body}"
    );
    assert_eq!(first["cards"], serde_json::json!(2), "the cards differ: {body}");
    drop(server);
}

/// Without `--model` the field is left out; `--gpu` alone still carries
/// the cards.
#[test]
fn no_model_leaves_the_field_out() {
    let listen = "127.0.0.1:8304";
    let server = start_server(listen, "models-none", &["--gpu", "1"]);
    let body = get_models(listen);
    assert_unchanged_fields(&body);
    let first = &body["data"][0];
    assert!(
        first.get("model_file").is_none(),
        "model_file must be left out: {body}"
    );
    assert_eq!(first["cards"], serde_json::json!(1), "the cards differ: {body}");
    drop(server);
}