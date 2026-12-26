//! E6d: the image tests — the driver's IMAGE step before the PROMPT against
//! the stdlib-only image engine (tools/image_engine.py), whose scripts make
//! the engine read images. Not ignored: the engine is a fixed script, not a
//! recording.
//!
//! The two tests of the task:
//! - a request with an image sends IMAGE before PROMPT with the right key,
//!   and the reply completes;
//! - an IMAGE ERR ends that request with its text, and the next request is
//!   served.

use engine_server::{CancelToken, Driver};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

/// DSH_TOKENIZER_DIR for the whole test binary, set once (the Driver loads the
/// tokenizer from it at spawn).
fn set_tokenizer_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        std::env::set_var("DSH_TOKENIZER_DIR", workspace("assets/qwen4-tokenizer"));
    });
}

/// Spawn the image engine with the stdin log; --err-on-image N when asked.
fn spawn_engine(err_on_image: Option<u32>, stdin_log: &Path) -> Driver {
    set_tokenizer_env();
    let _ = fs::remove_file(stdin_log);
    let mut cmd: Vec<String> = vec![
        "python3".to_string(),
        workspace("tools/image_engine.py")
            .display()
            .to_string(),
        "--stdin-log".to_string(),
        stdin_log.display().to_string(),
        "--vocab".to_string(),
        workspace("assets/qwen4-tokenizer").display().to_string(),
    ];
    if let Some(n) = err_on_image {
        cmd.push("--err-on-image".to_string());
        cmd.push(n.to_string());
    }
    Driver::spawn(&cmd).unwrap_or_else(|e| panic!("cannot spawn the image engine: {e}"))
}

/// One stdin log entry: the command kind, its line and its body (the IMAGE
/// and PROMPT bodies follow the line's newline and are not commands of their
/// own).
struct Entry {
    kind: String,
    line: String,
    body: Vec<u8>,
}

fn parse_stdin(data: &[u8]) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let Some(nl) = data[pos..].iter().position(|b| *b == b'\n') else {
            break; // a partial line: not yet a command
        };
        let line = String::from_utf8_lossy(&data[pos..pos + nl]).into_owned();
        let words: Vec<&str> = line.split(' ').collect();
        if words.is_empty() {
            pos += nl + 1;
            continue;
        }
        let kind = words[0].to_string();
        let body_len: Option<usize> = match kind.as_str() {
            "PROMPT" | "IMAGE" => words.get(1).and_then(|w| w.parse().ok()),
            "MORE" => words.get(2).and_then(|w| w.parse().ok()),
            _ => None,
        };
        let body_start = pos + nl + 1;
        let body_end = match body_len {
            Some(n) => body_start + n,
            None => body_start,
        };
        if body_end > data.len() {
            break; // a partial body: the log stops here for now
        }
        entries.push(Entry {
            kind,
            line,
            body: data[body_start..body_end].to_vec(),
        });
        pos = body_end;
    }
    entries
}

/// The entries in the stdin log, waiting for the PFREE that closes the
/// request: the tests wait for events, never for time.
fn stdin_entries(path: &Path) -> Vec<Entry> {
    for _ in 0..15_000 {
        let data = fs::read(path).unwrap_or_default();
        let entries = parse_stdin(&data);
        if entries.last().map(|e| e.kind.as_str()) == Some("PFREE") {
            return entries;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the engine never logged the PFREE that closes the request");
}

/// The fake engine's image key: the FNV-1a 64 hash of the bytes as 16
/// lower-case hex digits, as serve.rs's image_key computes it.
fn image_key(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325; // the FNV-1a 64 offset basis
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3); // the FNV-1a 64 prime
    }
    format!("{hash:016x}")
}

/// Base64-encode bytes for the data: URL: the standard alphabet, `=` padding.
fn b64(data: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let acc = (b0 << 16) | (b1 << 8) | b2;
        out.push(A[(acc >> 18) as usize & 63] as char);
        out.push(A[(acc >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(A[(acc >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(A[acc as usize & 63] as char);
        }
    }
    match data.len() % 3 {
        1 => out.push_str("=="),
        2 => out.push('='),
        _ => {}
    }
    out
}

/// A chat request with one image: a user message whose content list holds a
/// text and the image as a data: URL, thinking off (one pass, no MORE).
fn image_request(image: &[u8]) -> Value {
    json!({
        "model": "fake",
        "stream": true,
        "max_tokens": 100,
        "enable_thinking": false,
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "hola"},
            {"type": "image_url", "image_url":
                format!("data:image/png;base64,{}", b64(image))}
        ]}]
    })
}

/// A request with an image sends IMAGE before PROMPT: the IMAGE body is the
/// request's image bytes, the PROMPT line carries its key in the images=
/// word, and the reply completes.
#[test]
fn an_image_request_sends_image_before_prompt() {
    let stdin_log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("image-stdin-ok.log");
    let mut driver = spawn_engine(None, &stdin_log);
    let png = b"\x89PNG\r\n\x1a\n fake image bytes".to_vec();
    let req = image_request(&png);
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect("the reply completes");
    assert!(ran, "the reply completed");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(
        text.contains("data: [DONE]"),
        "the stream ends: {text}"
    );
    let entries = stdin_entries(&stdin_log);
    let kinds: Vec<&str> = entries.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        ["IMAGE", "PROMPT", "PMATCH", "BGEN", "BSTOP", "PFREE"],
        "IMAGE goes before PROMPT"
    );
    assert_eq!(
        entries[0].line,
        format!("IMAGE {}", png.len()),
        "the IMAGE line announces the body length"
    );
    assert_eq!(entries[0].body, png, "the IMAGE body is the image's bytes");
    let prompt = &entries[1];
    assert!(
        prompt.line.contains(&format!(" images={}", image_key(&png))),
        "the PROMPT line carries the image's key: {}",
        prompt.line
    );
    assert!(
        String::from_utf8_lossy(&prompt.body)
            .contains("<|vision_start|><|image_pad|><|vision_end|>"),
        "the PROMPT body holds the vision segment: {}",
        String::from_utf8_lossy(&prompt.body)
    );
}

/// An IMAGE ERR ends that request with the engine's text: nothing reaches the
/// stream and nothing is held (no PFREE follows); the next request is served.
#[test]
fn an_image_err_ends_that_request_and_the_next_works() {
    let stdin_log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("image-stdin-err.log");
    // The engine answers the 1st image (1-based) with IMAGE ERR.
    let mut driver = spawn_engine(Some(1), &stdin_log);
    let req = image_request(b"first image");
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let err = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect_err("the IMAGE ERR ends the request");
    let text = err.to_string();
    assert!(
        text.contains("IMAGE ERR"),
        "the error carries the engine's line: {text}"
    );
    assert!(
        out.is_empty(),
        "nothing reached the stream: {}",
        String::from_utf8_lossy(&out)
    );
    // The next request works: its image is the engine's 2nd, which stands.
    let req = image_request(b"second image");
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect("the next request completes");
    assert!(ran, "the next request completed");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(text.contains("data: [DONE]"), "the stream ends: {text}");
    let entries = stdin_entries(&stdin_log);
    let kinds: Vec<&str> = entries.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "IMAGE",
            "IMAGE",
            "PROMPT",
            "PMATCH",
            "BGEN",
            "BSTOP",
            "PFREE"
        ],
        "the first request ends on its IMAGE ERR; the next one runs"
    );
    assert_eq!(
        entries[1].body,
        b"second image",
        "the second request's image is the engine's 2nd"
    );
}