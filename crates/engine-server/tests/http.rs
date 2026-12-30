//! E4c-2: the HTTP server in front of the driver, tested over real sockets.
//!
//! Each test starts the `engine-server` binary on 127.0.0.1:8297 with
//! `tools/replay_engine.py` as the engine and a test key file in Cargo's
//! temporary folder (CARGO_TARGET_TMPDIR),
//! then drives it over TCP:
//!
//! a) `http_sse_identical_129`: every complete stream=true pair, POSTed with
//!    the same headers dsh-rs sends (crates/dsh-llm/src/client.rs); the
//!    response body, after the normalization of recorded_sse_real.rs, equals
//!    `resp.raw`. Prints compared / identical / first difference, plus the
//!    time from request sent to first response byte (median and max).
//! b) `http_dsh_llm_client_5`: the first 5 pairs through dsh-llm's own client
//!    (`dsh_llm::client::call`); each reply must parse with no error and
//!    carry the recording's finish_reason (mapped) and usage figures.
//! c) `http_client_disconnect_cancel`: with a dripped engine, a long reply is
//!    cut after its first data chunk; the replay engine's stdin log must show
//!    BSTOP for that slot and PFREE, and the next request must still be
//!    served identically.
//! d) `http_disconnect_during_prefill`: with the engine waiting in prefill,
//!    a client that closes after the response headers must get a STOP (never
//!    BSTOP — the run is in prefill) in the engine's stdin log within 500 ms
//!    of the close, and the next request must still be served identically.
//! e) `http_disconnect_while_queued`: while a long reply runs, a client that
//!    closes after the response headers must never reach the engine — the
//!    queued job is skipped — and the running and following requests must be
//!    served identically.
//! f) `http_engine_death_exits`: when the engine dies mid-stream, the response
//!    body ends without `[DONE]` and the server exits with a non-zero code,
//!    even while a second client that got one 404 answer keeps its socket open.
//!
//! The tests share port 8297, so each holds a process-wide mutex for its
//! whole run.
//!
//! Ignored because they read the recordings and the real tokenizer:
//!   cargo test --release -p engine-server --test http -- --ignored

use dsh_llm::client;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const LISTEN: &str = "127.0.0.1:8297";
/// The test key: written to test-key-e4c2 in Cargo's temporary folder
/// (CARGO_TARGET_TMPDIR), handed to the server with --api-key-file, and
/// (test b) to the dsh-llm client through a HOME pointed at test-home-e4c2
/// in the same folder.
const TEST_KEY: &str = "e4c2-test-key-do-not-use";
/// The recorded requests all carry this model; --model-name is only a
/// fallback, so the name never reaches the wire in these tests.
const MODEL_NAME: &str = "qwen4-35b-a3b-nvfp4";

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

fn oracle_dir() -> PathBuf {
    workspace("scratch/e4/oracle-2")
}

/// The small invented recording the three daily-use (E5h) tests run on: the
/// layout replay_engine.py reads, one pair, no private data — so those tests
/// run in public. The ignored tests keep [`oracle_dir`].
fn fixtures_oracle_dir() -> PathBuf {
    workspace("crates/engine-server/tests/fixtures/oracle")
}

fn key_file() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("test-key-e4c2")
}

/// DSH_TOKENIZER_DIR for the server binary, passed through Command::env.
fn tokenizer_dir() -> PathBuf {
    workspace("assets/qwen4-tokenizer")
}

/// The three tests share 127.0.0.1:8297; each holds this for its whole run.
fn port_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// The server child
// ---------------------------------------------------------------------------

struct Server {
    child: Child,
    stdin_log: PathBuf,
}

impl Server {
    /// Start the server binary on LISTEN with the replay engine (dripped at
    /// `drip_ms` when given) and wait for its "listening" line on stdout —
    /// an event, never a sleep. The child's stderr is collected for the
    /// failure message.
    fn start(drip_ms: Option<f64>, tag: &str) -> Server {
        Server::start_with(drip_ms, &[], tag)
    }

    /// Like [`start`](Self::start), with extra arguments handed to the replay
    /// engine (tests d and f: --prefill-ms, --die-after).
    fn start_with(drip_ms: Option<f64>, engine_extra: &[&str], tag: &str) -> Server {
        Server::start_with_oracle(drip_ms, engine_extra, tag, &oracle_dir())
    }

    /// Like [`start_with`](Self::start_with), with the replay engine on the
    /// recording `oracle` names instead of the oracle-2 folder.
    fn start_with_oracle(
        drip_ms: Option<f64>,
        engine_extra: &[&str],
        tag: &str,
        oracle: &Path,
    ) -> Server {
        fs::write(key_file(), format!("{TEST_KEY}\n"))
            .unwrap_or_else(|e| panic!("cannot write {}: {e}", key_file().display()));
        let stdin_log =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("http-stdin-{tag}.log"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_engine-server"));
        cmd.args(["--listen", LISTEN])
            .arg("--api-key-file")
            .arg(key_file())
            .arg("--model-name")
            .arg(MODEL_NAME)
            .arg("--")
            .arg("python3")
            .arg(workspace("tools/replay_engine.py"))
            .arg("--oracle")
            .arg(oracle)
            .arg("--stdin-log")
            .arg(&stdin_log);
        if let Some(ms) = drip_ms {
            cmd.args(["--drip-ms"]).arg(ms.to_string());
        }
        cmd.args(engine_extra);
        cmd.env("DSH_TOKENIZER_DIR", tokenizer_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("cannot spawn engine-server: {e}"));

        let stderr_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let slog = Arc::clone(&stderr_log);
        let stderr = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Ok(mut v) = slog.lock() {
                    v.push(line);
                }
            }
        });

        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        loop {
            let line = match lines.next() {
                Some(Ok(line)) => line,
                Some(Err(e)) => panic!("server stdout error before listening: {e}"),
                None => panic!(
                    "the server exited before listening; stderr: {}",
                    stderr_log
                        .lock()
                        .map(|v| v.join("\n"))
                        .unwrap_or_default()
                ),
            };
            if line.starts_with("engine-server: listening on ") {
                break;
            }
        }
        Server { child, stdin_log }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// Normalization: the recorded_sse_real.rs rules (copied from tests/replay.rs)
// ---------------------------------------------------------------------------

/// Print bytes with escapes: printable ASCII as-is, \n \r \t named, the rest
/// as \xNN. (From engine-wire/tests/recorded_sse_real.rs.)
fn escape(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in bytes {
        match b {
            b'\n' => s.push_str("\\n"),
            b'\r' => s.push_str("\\r"),
            b'\t' => s.push_str("\\t"),
            0x20..=0x7e => s.push(b as char),
            _ => s.push_str(&format!("\\x{b:02x}")),
        }
    }
    s
}

/// Up to 120 bytes centred on `off` (60 before, 60 after), clamped.
/// (From engine-wire/tests/recorded_sse_real.rs.)
fn window(bytes: &[u8], off: usize) -> &[u8] {
    let start = off.saturating_sub(60);
    let end = (start + 120).min(bytes.len());
    &bytes[start..end]
}

fn replace_all(raw: &mut Vec<u8>, needle: &[u8], replacement: &[u8]) {
    let mut found = false;
    let mut i = 0usize;
    let mut kept: Vec<u8> = Vec::with_capacity(raw.len());
    while i < raw.len() {
        if !needle.is_empty() && raw[i..].starts_with(needle) {
            kept.extend_from_slice(replacement);
            i += needle.len();
            found = true;
        } else {
            kept.push(raw[i]);
            i += 1;
        }
    }
    assert!(found, "normalization: needle not found: {}", escape(needle));
    *raw = kept;
}

fn replace_span(raw: &mut Vec<u8>, value: &str, placeholder: &[u8]) {
    let needle = format!("\"id\": \"{value}\"").into_bytes();
    let mut replacement = b"\"id\": \"".to_vec();
    replacement.extend_from_slice(placeholder);
    replacement.push(b'"');
    replace_all(raw, &needle, &replacement);
}

fn replace_created(raw: &mut Vec<u8>, created: &serde_json::Value) {
    let needle = format!("\"created\": {created}").into_bytes();
    let replacement = b"\"created\": \x00CREATED\x00".to_vec();
    replace_all(raw, &needle, &replacement);
}

/// The normalization of notes-e4b.md STEP 3, step by step, on raw bytes:
/// 1. drop SSE comment events (start with `:`, e.g. `: keep-alive`, plus the
///    blank line that closes the event);
/// 2. in every `data: {...}` line that is not `data: [DONE]`, replace in order
///    of first appearance: the top-level `"id": "<chatcmpl-…>"`, the top-level
///    `"created": <n>`, and every tool-call `"id": "<call_…>"`, each with a
///    NUL placeholder. (From engine-wire/tests/recorded_sse_real.rs.)
fn normalize(bytes: &[u8]) -> Vec<u8> {
    let lines: Vec<&[u8]> = bytes.split_inclusive(|b| *b == b'\n').collect();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.starts_with(b":") {
            if i < lines.len() && lines[i] == b"\n" {
                i += 1;
            }
            continue;
        }
        let Some(payload) = line.strip_prefix(b"data: ") else {
            out.extend_from_slice(line);
            continue;
        };
        if payload.starts_with(b"[DONE]") {
            out.extend_from_slice(line);
            continue;
        }
        let text = std::str::from_utf8(payload)
            .unwrap_or_else(|e| panic!("recorded SSE line is not UTF-8: {e}"));
        let v: serde_json::Value = serde_json::from_str(text.trim_end_matches('\n'))
            .unwrap_or_else(|e| panic!("recorded SSE line is not JSON: {e}"));
        let mut raw = payload.to_vec();
        if let Some(id) = v.get("id").and_then(|v| v.as_str()) {
            if id.starts_with("chatcmpl-") {
                replace_span(&mut raw, id, b"\x00CID\x00");
            }
        }
        if let Some(created) = v.get("created") {
            replace_created(&mut raw, created);
        }
        if let Some(calls) = v
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|ch| ch.get("delta"))
            .and_then(|d| d.get("tool_calls"))
            .and_then(|v| v.as_array())
        {
            for tc in calls {
                if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                    if id.starts_with("call_") {
                        replace_span(&mut raw, id, b"\x00TCID\x00");
                    }
                }
            }
        }
        out.extend_from_slice(b"data: ");
        out.extend_from_slice(&raw);
    }
    out
}

// ---------------------------------------------------------------------------
// stdin.log parsing (copied from tests/replay.rs)
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
struct Cmd {
    kind: String,
    line: Vec<u8>,
    body: Option<Vec<u8>>,
}

fn parse_stdin_commands(data: &[u8]) -> Vec<Cmd> {
    let mut cmds: Vec<Cmd> = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let (line, after) = match data[pos..].iter().position(|b| *b == b'\n') {
            Some(off) => (&data[pos..pos + off][..], pos + off + 1),
            None => (&data[pos..][..], data.len()),
        };
        if line.is_empty() {
            pos = after;
            continue;
        }
        if line.starts_with(b"PROMPT ") {
            let parts: Vec<&[u8]> = line.splitn(3, |b| *b == b' ').collect();
            assert_eq!(parts.len(), 3, "PROMPT line without body size: {}", escape(line));
            let nbytes: usize = std::str::from_utf8(parts[1])
                .unwrap()
                .parse()
                .unwrap_or_else(|e| panic!("PROMPT body size: {e}"));
            let body = data
                .get(after..after + nbytes)
                .unwrap_or_else(|| {
                    panic!("PROMPT at offset {pos} announced {nbytes} bytes, stream has fewer")
                });
            assert_eq!(body.len(), nbytes, "PROMPT body truncated");
            cmds.push(Cmd {
                kind: "PROMPT".to_string(),
                line: line.to_vec(),
                body: Some(body.to_vec()),
            });
            pos = after + nbytes;
        } else {
            let kind = line
                .split(|b| *b == b' ')
                .next()
                .unwrap()
                .to_vec();
            cmds.push(Cmd {
                kind: String::from_utf8_lossy(&kind).to_string(),
                line: line.to_vec(),
                body: None,
            });
            pos = after;
        }
    }
    cmds
}

/// Parse as much of the stdin log as has landed completely. Tests d and e
/// watch the log while the engine is still writing to it, so the scan must
/// end at the first incomplete command — a line without its newline yet, or
/// a PROMPT whose body has not fully landed — instead of panicking the way
/// [`parse_stdin_commands`] does on a truncated log.
fn parse_stdin_commands_so_far(data: &[u8]) -> Vec<Cmd> {
    let mut cmds: Vec<Cmd> = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let (line, after) = match data[pos..].iter().position(|b| *b == b'\n') {
            Some(off) => (&data[pos..pos + off][..], pos + off + 1),
            None => break, // a line without its newline yet: not complete
        };
        if line.is_empty() {
            pos = after;
            continue;
        }
        if line.starts_with(b"PROMPT ") {
            let parts: Vec<&[u8]> = line.splitn(3, |b| *b == b' ').collect();
            if parts.len() != 3 {
                break;
            }
            let Ok(nbytes) = std::str::from_utf8(parts[1])
                .map(|s| s.parse::<usize>())
                .unwrap_or(Ok(0))
            else {
                break;
            };
            let Some(body) = data.get(after..after + nbytes) else {
                break; // the body has not fully landed
            };
            cmds.push(Cmd {
                kind: "PROMPT".to_string(),
                line: line.to_vec(),
                body: Some(body.to_vec()),
            });
            pos = after + nbytes;
        } else {
            let kind = line
                .split(|b| *b == b' ')
                .next()
                .unwrap()
                .to_vec();
            cmds.push(Cmd {
                kind: String::from_utf8_lossy(&kind).to_string(),
                line: line.to_vec(),
                body: None,
            });
            pos = after;
        }
    }
    cmds
}

/// The indices of the PROMPT commands within `cmds`.
fn prompt_positions(cmds: &[Cmd]) -> Vec<usize> {
    cmds
        .iter()
        .enumerate()
        .filter(|(_, c)| c.kind == "PROMPT")
        .map(|(i, _)| i)
        .collect()
}

/// Wait until the engine's stdin log satisfies `pred` on the commands that
/// have landed completely, and return how long the wait took. The log is the
/// event source: the loop ends on the condition, never on a fixed sleep. The
/// cap only bounds a wait that would never end.
fn wait_log_condition(
    log: &Path,
    cap: Duration,
    pred: impl Fn(&[Cmd]) -> bool,
) -> Duration {
    let started = Instant::now();
    loop {
        let data = fs::read(log).unwrap_or_default();
        let cmds = parse_stdin_commands_so_far(&data);
        if pred(&cmds) {
            return started.elapsed();
        }
        if started.elapsed() >= cap {
            panic!(
                "the engine's stdin log never satisfied the condition within {} ms",
                cap.as_millis()
            );
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

// ---------------------------------------------------------------------------
// The recordings
// ---------------------------------------------------------------------------

struct Pair {
    request_dir: String,
    handle: u64,
    /// The token count of the recorded BDONE line (`BDONE 0 <n> …`).
    bdone_n: usize,
}

fn load_pairs(oracle: &Path) -> Vec<Pair> {
    let pairs_path = oracle.join("pairs.jsonl");
    let text = fs::read_to_string(&pairs_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", pairs_path.display()));
    let mut pairs: Vec<Pair> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("pairs.jsonl line {}: {e}", i + 1));
        // The complete stream=true pairs: the engine sent every BT id and a
        // BDONE, and the body is a full SSE stream ending in "data: [DONE]".
        if v["status"] != "ok" || v["complete"] != true || v["stream"] != true {
            continue;
        }
        let engine_lines: Vec<String> = serde_json::from_value(v["engine_lines"].clone())
            .unwrap_or_else(|e| panic!("pairs.jsonl line {}: engine_lines: {e}", i + 1));
        let bdone = engine_lines
            .iter()
            .find(|l| l.starts_with("BDONE "))
            .unwrap_or_else(|| panic!("pairs.jsonl line {}: no BDONE", i + 1));
        let bdone_n: usize = bdone
            .split_whitespace()
            .nth(2)
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("BDONE line without a token count: {bdone}"));
        pairs.push(Pair {
            request_dir: v["request_dir"]
                .as_str()
                .unwrap_or_else(|| panic!("pairs.jsonl line {}: no request_dir", i + 1))
                .to_string(),
            handle: v["handle"].as_u64().expect("handle"),
            bdone_n,
        });
    }
    assert!(!pairs.is_empty(), "no complete stream=true pairs in {}", pairs_path.display());
    pairs.sort_by_key(|p| p.handle);
    pairs
}

// ---------------------------------------------------------------------------
// The dsh-rs-style HTTP client
// ---------------------------------------------------------------------------

struct Resp {
    status_line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// Request sent to first response byte.
    ttfb: Duration,
    /// Request sent to the first body byte carrying `data:` (None if the body
    /// carries none).
    first_data: Option<Duration>,
}

/// POST `body` to /v1/chat/completions with exactly the headers the dsh-llm
/// client sends (crates/dsh-llm/src/client.rs): Host, Authorization Bearer,
/// Content-Type, Accept, Content-Length, Connection: close. The response is
/// de-chunked when the server frames it chunked, otherwise read to EOF
/// (the client sends Connection: close either way).
fn post_dsh_style(body: &[u8]) -> Resp {
    let stream = TcpStream::connect(LISTEN)
        .unwrap_or_else(|e| panic!("cannot connect to {LISTEN}: {e}"));
    stream
        .set_nodelay(true)
        .unwrap_or_else(|e| panic!("set_nodelay: {e}"));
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
    let started = Instant::now();
    stream
        .write_all(head.as_bytes())
        .unwrap_or_else(|e| panic!("sending request: {e}"));
    stream
        .write_all(body)
        .unwrap_or_else(|e| panic!("sending request body: {e}"));
    stream.flush().unwrap();

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .unwrap_or_else(|e| panic!("try_clone: {e}")),
    );
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .unwrap_or_else(|e| panic!("reading the status line: {e}"));
    assert!(n > 0, "the connection closed with no status line");
    let ttfb = started.elapsed();
    status_line.truncate(status_line.trim_end().len());

    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("reading a header line: {e}"));
        assert!(n > 0, "the connection closed inside the headers");
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    let chunked = headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding") && value.to_ascii_lowercase().contains("chunked")
    });
    let mut first_data = None;
    let body = if chunked {
        read_chunked(&mut reader, started, &mut first_data)
    } else {
        let mut b = Vec::new();
        reader
            .read_to_end(&mut b)
            .unwrap_or_else(|e| panic!("reading the body: {e}"));
        if b.windows(5).any(|w| w == b"data:") {
            first_data = Some(started.elapsed());
        }
        b
    };
    Resp {
        status_line,
        headers,
        body,
        ttfb,
        first_data,
    }
}

/// Read a chunked body, noting when the first `data:` bytes land.
fn read_chunked(
    reader: &mut BufReader<TcpStream>,
    started: Instant,
    first_data: &mut Option<Duration>,
) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader
            .read_line(&mut size_line)
            .unwrap_or_else(|e| panic!("reading a chunk size: {e}"));
        assert!(n > 0, "the connection closed mid-chunk");
        let size_str = size_line.trim_end_matches(['\r', '\n']);
        let size = usize::from_str_radix(size_str, 16)
            .unwrap_or_else(|e| panic!("chunk size {size_str:?}: {e}"));
        if size == 0 {
            break;
        }
        let mut buf = vec![0u8; size];
        reader
            .read_exact(&mut buf)
            .unwrap_or_else(|e| panic!("reading a chunk: {e}"));
        if first_data.is_none() && buf.windows(5).any(|w| w == b"data:") {
            *first_data = Some(started.elapsed());
        }
        out.extend_from_slice(&buf);
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .unwrap_or_else(|e| panic!("reading the chunk trailer: {e}"));
        assert_eq!(&crlf, b"\r\n", "chunk not followed by CRLF");
    }
    out
}

/// Send a request and read nothing: used by the disconnect test, which reads
/// until the first `data:` chunk and then closes the socket.
fn send_request_only(body: &[u8]) -> TcpStream {
    let stream = TcpStream::connect(LISTEN)
        .unwrap_or_else(|e| panic!("cannot connect to {LISTEN}: {e}"));
    stream
        .set_nodelay(true)
        .unwrap_or_else(|e| panic!("set_nodelay: {e}"));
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
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body))
        .and_then(|_| stream.flush())
        .unwrap_or_else(|e| panic!("sending request: {e}"));
    stream
}

/// Read the response's status line and headers up to the blank line: the
/// receipt that the server took the request. Used by the disconnect tests,
/// which close the socket right after. The reader is a clone of the stream;
/// dropping both the reader and the original stream closes the connection.
fn read_headers_up_to(stream: &TcpStream) {
    let mut reader = BufReader::new(
        stream
            .try_clone()
            .unwrap_or_else(|e| panic!("try_clone: {e}")),
    );
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("reading the response headers: {e}"));
        assert!(
            n > 0,
            "the connection closed inside the response headers"
        );
        if line.trim_end_matches(['\r', '\n']).is_empty() {
            return;
        }
    }
}

/// The recorded body's last finish_reason and its last non-null usage chunk
/// (prompt_tokens, completion_tokens, cached_tokens).
fn recorded_finish_usage(resp_raw: &[u8]) -> (String, (i64, i64, i64)) {
    let mut finish: Option<String> = None;
    let mut usage: Option<(i64, i64, i64)> = None;
    for line in resp_raw.split(|b| *b == b'\n') {
        let Some(payload) = line.strip_prefix(b"data: ") else {
            continue;
        };
        if payload.starts_with(b"[DONE]") {
            continue;
        }
        let v: serde_json::Value = serde_json::from_slice(payload)
            .unwrap_or_else(|e| panic!("recorded SSE line is not JSON: {e}"));
        if let Some(fr) = v
            .pointer("/choices/0/finish_reason")
            .and_then(|v| v.as_str())
        {
            finish = Some(fr.to_string());
        }
        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
            let p = u
                .get("prompt_tokens")
                .and_then(|v| v.as_i64())
                .expect("usage chunk without prompt_tokens");
            let c = u
                .get("completion_tokens")
                .and_then(|v| v.as_i64())
                .expect("usage chunk without completion_tokens");
            let cached = u
                .pointer("/prompt_tokens_details/cached_tokens")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            usage = Some((p, c, cached));
        }
    }
    (
        finish.unwrap_or_else(|| panic!("the recorded body carries no finish_reason")),
        usage.unwrap_or_else(|| panic!("the recorded body carries no usage chunk")),
    )
}

// ---------------------------------------------------------------------------
// a) every complete stream=true pair, byte-identical after normalization
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn http_sse_identical_129() {
    let _lock = port_lock();
    let server = Server::start(None, "a");
    let pairs = load_pairs(&oracle_dir());
    assert_eq!(pairs.len(), 129, "expected 129 complete stream=true pairs");

    let mut compared = 0usize;
    let mut identical = 0usize;
    let mut first: Option<(String, usize, Vec<u8>, Vec<u8>)> = None;
    let mut ttfbs: Vec<Duration> = Vec::new();
    let mut first_data: Vec<Duration> = Vec::new();
    for p in &pairs {
        let http_dir = oracle_dir().join("http").join(&p.request_dir);
        let body =
            fs::read(http_dir.join("req.json"))
                .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
        let resp = post_dsh_style(&body);
        ttfbs.push(resp.ttfb);
        if let Some(d) = resp.first_data {
            first_data.push(d);
        }
        assert_eq!(
            resp.status_line, "HTTP/1.1 200 OK",
            "handle {}: {}",
            p.handle, resp.status_line
        );
        let ctype = resp
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        assert!(
            ctype.contains("text/event-stream"),
            "handle {}: content-type is {ctype:?}",
            p.handle
        );
        let resp_raw = fs::read(http_dir.join("resp.raw"))
            .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
        let expected = normalize(&resp_raw);
        let got = normalize(&resp.body);
        compared += 1;
        if got == expected {
            identical += 1;
        } else if first.is_none() {
            let min = got.len().min(expected.len());
            let off = (0..min)
                .find(|&i| got[i] != expected[i])
                .unwrap_or(min);
            first = Some((p.request_dir.clone(), off, expected, got));
        }
    }
    println!("compared: {compared}");
    println!("identical: {identical}");
    match first {
        None => println!(
            "all {compared} response bodies identical to resp.raw after normalization"
        ),
        Some((d, off, exp, got)) => {
            println!("first difference: {d}, byte offset {off}");
            println!("  expected ({} bytes): {}", exp.len(), escape(window(&exp, off)));
            println!("  got      ({} bytes): {}", got.len(), escape(window(&got, off)));
        }
    }
    ttfbs.sort_unstable();
    first_data.sort_unstable();
    let median = ttfbs[ttfbs.len() / 2];
    let max = *ttfbs.last().unwrap();
    println!(
        "time from request sent to first response byte: median {:.3} ms, max {:.3} ms",
        median.as_secs_f64() * 1e3,
        max.as_secs_f64() * 1e3
    );
    if !first_data.is_empty() {
        let fd_median = first_data[first_data.len() / 2];
        let fd_max = *first_data.last().unwrap();
        println!(
            "first SSE data byte: median {:.3} ms, max {:.3} ms ({} of {compared} bodies)",
            fd_median.as_secs_f64() * 1e3,
            fd_max.as_secs_f64() * 1e3,
            first_data.len()
        );
    }
    assert_eq!(
        identical, compared,
        "{} of {compared} response bodies differ; see the first difference above",
        compared - identical
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// b) dsh-rs's own client against the server
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn http_dsh_llm_client_5() {
    let _lock = port_lock();
    let server = Server::start(None, "b");

    // The dsh-llm client reads its key from $HOME/.config/llama/api_key.
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("test-home-e4c2");
    fs::create_dir_all(home.join(".config/llama"))
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", home.display()));
    fs::write(
        home.join(".config/llama/api_key"),
        format!("{TEST_KEY}\n"),
    )
    .unwrap_or_else(|e| panic!("cannot write the key file: {e}"));
    // The port lock makes this the only thread touching HOME right now.
    std::env::set_var("HOME", &home);

    let pairs = load_pairs(&oracle_dir());
    let mut compared = 0usize;
    let mut identical = 0usize;
    let mut first: Option<(u64, String)> = None;
    for p in pairs.iter().take(5) {
        let http_dir = oracle_dir().join("http").join(&p.request_dir);
        let body =
            fs::read(http_dir.join("req.json"))
                .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
        let resp_raw = fs::read(http_dir.join("resp.raw"))
            .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
        let (exp_finish, (exp_p, exp_c, exp_cached)) = recorded_finish_usage(&resp_raw);
        let exp_stop = match exp_finish.as_str() {
            "stop" => "stop",
            "tool_calls" => "toolUse",
            "length" => "length",
            other => panic!("recorded finish_reason {other} has no mapping"),
        };
        compared += 1;
        let result = client::call(&body, &format!("http://{LISTEN}/v1"));
        match result {
            Err(f) => {
                if first.is_none() {
                    first = Some((
                        p.handle,
                        format!(
                            "the client failed: {} (status {:?}, excerpt {:?})",
                            f.message,
                            f.status_line,
                            &f.excerpt[..f.excerpt.len().min(200)]
                        ),
                    ));
                }
            }
            Ok((turn, _stats)) => {
                let usage_ok = turn.usage["inputTokens"]
                    == serde_json::json!(exp_p - exp_cached)
                    && turn.usage["outputTokens"] == serde_json::json!(exp_c)
                    && turn.usage["totalTokens"] == serde_json::json!(exp_p + exp_c)
                    && (exp_cached == 0
                        || turn.usage["cacheReadTokens"] == serde_json::json!(exp_cached));
                if turn.stop_reason == exp_stop && usage_ok {
                    identical += 1;
                } else if first.is_none() {
                    first = Some((
                        p.handle,
                        format!(
                            "stop_reason {} != {} (recorded finish_reason {exp_finish}); \
                             usage {} != prompt {} completion {} cached {}",
                            turn.stop_reason,
                            exp_stop,
                            turn.usage,
                            exp_p,
                            exp_c,
                            exp_cached
                        ),
                    ));
                }
            }
        }
    }
    println!("pairs compared: {compared}");
    println!("identical: {identical}");
    match first {
        None => println!(
            "the dsh-llm client parsed all {compared} replies with the recording's \
             finish_reason and usage"
        ),
        Some((h, detail)) => println!("first difference: handle {h}: {detail}"),
    }
    assert_eq!(
        identical, compared,
        "{} of {compared} replies differ; see the first difference above",
        compared - identical
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// c) client disconnect cancels the run; the next request still works
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn http_client_disconnect_cancel() {
    let _lock = port_lock();
    // The engine drips its generation lines, so the long reply is still
    // running when the client closes the socket.
    let server = Server::start(Some(20.0), "c");
    let pairs = load_pairs(&oracle_dir());

    // 1. One complete request first: it must be served identically, and the
    //    tests below start from a known, warm state.
    let p1 = &pairs[0];
    let dir1 = oracle_dir().join("http").join(&p1.request_dir);
    let body1 = fs::read(dir1.join("req.json")).unwrap();
    let resp1 = post_dsh_style(&body1);
    assert_eq!(resp1.status_line, "HTTP/1.1 200 OK", "{}", resp1.status_line);
    let expected1 = normalize(&fs::read(dir1.join("resp.raw")).unwrap());
    assert_eq!(
        normalize(&resp1.body),
        expected1,
        "handle {}: the first request is not served identically",
        p1.handle
    );

    // 2. The longest reply: read until the first data chunk, then close.
    let p2 = pairs
        .iter()
        .max_by_key(|p| p.bdone_n)
        .expect("a complete pair");
    let dir2 = oracle_dir().join("http").join(&p2.request_dir);
    let body2 = fs::read(dir2.join("req.json")).unwrap();
    let mut stream = send_request_only(&body2);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream
            .read(&mut chunk)
            .unwrap_or_else(|e| panic!("reading the opening of the long reply: {e}"));
        assert!(n > 0, "the server closed the stream before the first data chunk");
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(5).any(|w| w == b"data:") {
            break;
        }
    }
    drop(stream);

    // 3. The next request must still be served correctly.
    let p3 = &pairs[2];
    let dir3 = oracle_dir().join("http").join(&p3.request_dir);
    let body3 = fs::read(dir3.join("req.json")).unwrap();
    let resp3 = post_dsh_style(&body3);
    assert_eq!(resp3.status_line, "HTTP/1.1 200 OK", "{}", resp3.status_line);
    let expected3 = normalize(&fs::read(dir3.join("resp.raw")).unwrap());
    assert_eq!(
        normalize(&resp3.body),
        expected3,
        "handle {}: the request after the disconnect is not served identically",
        p3.handle
    );

    // 4. The engine's stdin log: the disconnected request's block must carry
    //    BSTOP (slot 0) and its PFREE. The next request's response above can
    //    only exist after the driver finished the cancel path, so the log is
    //    complete by now. The driver is strictly sequential, so the requests
    //    arrive as PROMPT blocks in order: p1, p2 (the disconnected one), p3.
    //    (The PROMPT body is the rendered wire body, not req.json, so the
    //    block is found by position.)
    let cmds = parse_stdin_commands(
        &fs::read(&server.stdin_log)
            .unwrap_or_else(|e| panic!("{}: {e}", server.stdin_log.display())),
    );
    let prompts: Vec<usize> = cmds
        .iter()
        .enumerate()
        .filter(|(_, c)| c.kind == "PROMPT")
        .map(|(i, _)| i)
        .collect();
    assert!(
        prompts.len() >= 2,
        "the stdin log has {} PROMPTs, expected at least 2",
        prompts.len()
    );
    let start = prompts[1];
    let end = prompts
        .get(2)
        .copied()
        .unwrap_or(cmds.len());
    let block = &cmds[start..end];
    let bstop = block
        .iter()
        .position(|c| c.kind == "BSTOP")
        .unwrap_or_else(|| {
            panic!(
                "no BSTOP reached the engine for the disconnected request; block: {}",
                block
                    .iter()
                    .map(|c| String::from_utf8_lossy(&c.line).to_string())
                    .collect::<Vec<_>>()
                    .join(" | ")
            )
        });
    let bgen = block
        .iter()
        .position(|c| c.kind == "BGEN")
        .expect("the block has no BGEN");
    assert!(bstop > bgen, "BSTOP before the BGEN of the disconnected request");
    assert!(
        block[bstop + 1..].iter().any(|c| c.kind == "PFREE"),
        "no PFREE after the BSTOP of the disconnected request"
    );
    println!(
        "disconnect: read the first data chunk of handle {} ({} recorded tokens), \
         closed; the engine saw BSTOP and PFREE; the next request is identical",
        p2.handle, p2.bdone_n
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// d) disconnect during prefill: STOP at once, the next request still works
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn http_disconnect_during_prefill() {
    let _lock = port_lock();
    // The engine waits 5 s after BGEN before its first generation line: the
    // request is in prefill when the client closes the socket.
    let server = Server::start_with(None, &["--prefill-ms", "5000"], "d");
    let pairs = load_pairs(&oracle_dir());

    // 1. One complete request first: it must be served identically, and the
    //    tests below start from a known, warm state.
    let p1 = &pairs[0];
    let dir1 = oracle_dir().join("http").join(&p1.request_dir);
    let body1 = fs::read(dir1.join("req.json")).unwrap();
    let resp1 = post_dsh_style(&body1);
    assert_eq!(resp1.status_line, "HTTP/1.1 200 OK", "{}", resp1.status_line);
    let expected1 = normalize(&fs::read(dir1.join("resp.raw")).unwrap());
    assert_eq!(
        normalize(&resp1.body),
        expected1,
        "handle {}: the first request is not served identically",
        p1.handle
    );

    // 2. The next request: wait for the response headers — the receipt that
    //    the job was queued — then for the receipt that the run has started:
    //    the driver's BGEN for this request landing in the engine's stdin
    //    log. The engine now waits in prefill (5 s) before its first
    //    generation line. Only then close the socket.
    let p2 = &pairs[1];
    let dir2 = oracle_dir().join("http").join(&p2.request_dir);
    let body2 = fs::read(dir2.join("req.json")).unwrap();
    let stream2 = send_request_only(&body2);
    read_headers_up_to(&stream2);
    wait_log_condition(&server.stdin_log, Duration::from_secs(8), |cmds| {
        let prompts = prompt_positions(cmds);
        prompts.len() > 1 && cmds[prompts[1] + 1..].iter().any(|c| c.kind == "BGEN")
    });
    drop(stream2);

    // 3. STOP must reach the engine's stdin log less than 500 ms after the
    //    close: the request is in prefill (its BADM has not come), so the
    //    response body's drop cancels it with STOP — never BSTOP. The log is
    //    the event source; the wait ends on the STOP, never on a fixed sleep.
    let elapsed = wait_log_condition(&server.stdin_log, Duration::from_secs(8), |cmds| {
        let prompts = prompt_positions(cmds);
        prompts.len() > 1 && cmds[prompts[1] + 1..].iter().any(|c| c.kind == "STOP")
    });
    assert!(
        elapsed < Duration::from_millis(500),
        "the STOP reached the engine {} ms after the close, not within 500 ms",
        elapsed.as_millis()
    );

    // 4. The next request must still be served identically.
    let p3 = &pairs[2];
    let dir3 = oracle_dir().join("http").join(&p3.request_dir);
    let body3 = fs::read(dir3.join("req.json")).unwrap();
    let resp3 = post_dsh_style(&body3);
    assert_eq!(resp3.status_line, "HTTP/1.1 200 OK", "{}", resp3.status_line);
    let expected3 = normalize(&fs::read(dir3.join("resp.raw")).unwrap());
    assert_eq!(
        normalize(&resp3.body),
        expected3,
        "handle {}: the request after the disconnect is not served identically",
        p3.handle
    );

    // 5. The disconnected request's block: STOP then PFREE, in that order,
    //    and no BSTOP anywhere in it — the run was in prefill, so the engine
    //    ends it with "BADM 0 0" and no BDONE, and the driver closes it with
    //    PFREE (the E5 recording's cancel during prefill).
    let cmds = parse_stdin_commands(
        &fs::read(&server.stdin_log)
            .unwrap_or_else(|e| panic!("{}: {e}", server.stdin_log.display())),
    );
    let prompts = prompt_positions(&cmds);
    assert_eq!(
        prompts.len(),
        3,
        "the stdin log has {} PROMPTs, expected 3",
        prompts.len()
    );
    let block = &cmds[prompts[1]..prompts[2]];
    let stop = block
        .iter()
        .position(|c| c.kind == "STOP")
        .unwrap_or_else(|| panic!("no STOP in the disconnected request's block"));
    assert!(
        block[stop + 1..].iter().any(|c| c.kind == "PFREE"),
        "no PFREE after the STOP of the disconnected request"
    );
    assert!(
        !block.iter().any(|c| c.kind == "BSTOP"),
        "a prefill cancel must not send BSTOP; the block holds a BSTOP"
    );
    println!(
        "prefill disconnect: closed during the 5 s prefill of handle {}; \
         the STOP reached the engine {} ms after the close (no BSTOP); the \
         next request is identical",
        p2.handle,
        elapsed.as_millis()
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// e) disconnect while queued: the queued job is skipped, nothing reaches the
//    engine for it
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn http_disconnect_while_queued() {
    let _lock = port_lock();
    // The engine drips its generation lines: the long reply is still running
    // when the next requests arrive, so they queue behind it.
    let server = Server::start(Some(20.0), "e");
    let pairs = load_pairs(&oracle_dir());

    // 1. Request 1: the longest reply. It is served on its own thread so the
    //    main thread can send request 2 while request 1 is still running.
    //    The driver's start for request 1 is the event: its PROMPT landing in
    //    the engine's stdin log.
    let p1 = pairs
        .iter()
        .max_by_key(|p| p.bdone_n)
        .expect("a complete pair");
    let dir1 = oracle_dir().join("http").join(&p1.request_dir);
    let body1 = fs::read(dir1.join("req.json")).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let resp = post_dsh_style(&body1);
        done_tx.send(resp).unwrap();
    });
    wait_log_condition(&server.stdin_log, Duration::from_secs(10), |cmds| {
        !prompt_positions(cmds).is_empty()
    });

    // 2. Request 2: queued behind request 1 (the driver is inside it). Wait
    //    for its response headers — the receipt that the job is queued — then
    //    close: the client is gone while the job waits.
    let p2 = pairs
        .iter()
        .find(|p| p.handle != p1.handle)
        .expect("another pair");
    let dir2 = oracle_dir().join("http").join(&p2.request_dir);
    let body2 = fs::read(dir2.join("req.json")).unwrap();
    let stream2 = send_request_only(&body2);
    read_headers_up_to(&stream2);
    drop(stream2);

    // 3. Request 1 must be complete and identical.
    let resp1 = done_rx.recv().unwrap_or_else(|e| panic!("the first request: {e}"));
    assert_eq!(resp1.status_line, "HTTP/1.1 200 OK", "{}", resp1.status_line);
    let expected1 = normalize(&fs::read(dir1.join("resp.raw")).unwrap());
    assert_eq!(
        normalize(&resp1.body),
        expected1,
        "handle {}: the running request is not served identically",
        p1.handle
    );

    // 4. Request 3 follows and must be served identically.
    let p3 = pairs
        .iter()
        .find(|p| p.handle != p1.handle && p.handle != p2.handle)
        .expect("a third pair");
    let dir3 = oracle_dir().join("http").join(&p3.request_dir);
    let body3 = fs::read(dir3.join("req.json")).unwrap();
    let resp3 = post_dsh_style(&body3);
    assert_eq!(resp3.status_line, "HTTP/1.1 200 OK", "{}", resp3.status_line);
    let expected3 = normalize(&fs::read(dir3.join("resp.raw")).unwrap());
    assert_eq!(
        normalize(&resp3.body),
        expected3,
        "handle {}: the request after the queued one is not served identically",
        p3.handle
    );

    // 5. The engine's stdin log: exactly two PROMPT blocks — request 1's and
    //    request 3's, each ending with BSTOP and PFREE. The disconnected,
    //    skipped job wrote nothing: no PROMPT for it, and no BSTOP or PFREE
    //    of its own. The engine logs the commands after the driver writes
    //    them, and request 3's PFREE is logged after its body ends (the
    //    driver writes it before dropping the pieces), so the wait ends on
    //    the log event — never on a fixed sleep.
    wait_log_condition(&server.stdin_log, Duration::from_secs(8), |cmds| {
        let prompts = prompt_positions(cmds);
        prompts.len() == 2
            && cmds.iter().filter(|c| c.kind == "BSTOP").count() == 2
            && cmds.iter().filter(|c| c.kind == "PFREE").count() == 2
    });
    let cmds = parse_stdin_commands(
        &fs::read(&server.stdin_log)
            .unwrap_or_else(|e| panic!("{}: {e}", server.stdin_log.display())),
    );
    let prompts = prompt_positions(&cmds);
    assert_eq!(
        prompts.len(),
        2,
        "the stdin log has {} PROMPTs, expected 2: the disconnected request \
         must not reach the engine",
        prompts.len()
    );
    let bstop_count = cmds.iter().filter(|c| c.kind == "BSTOP").count();
    let pfree_count = cmds.iter().filter(|c| c.kind == "PFREE").count();
    assert_eq!(bstop_count, 2, "the stdin log has {bstop_count} BSTOPs, expected 2");
    assert_eq!(pfree_count, 2, "the stdin log has {pfree_count} PFREEs, expected 2");
    println!(
        "queued disconnect: closed handle {} while handle {} ({} dripped \
         tokens) was running; the engine saw only 2 PROMPT blocks; the running \
         and following requests are identical",
        p2.handle,
        p1.handle,
        p1.bdone_n
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// f) engine death: the body ends without [DONE], the server exits non-zero
//    even while a 404 client keeps its socket open
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn http_engine_death_exits() {
    let _lock = port_lock();
    // The engine exits with code 3 when the second BGEN arrives.
    let mut server = Server::start_with(None, &["--die-after", "2"], "f");
    let pairs = load_pairs(&oracle_dir());

    // 1. The first request: served completely and identically (BGEN #1).
    let p1 = &pairs[0];
    let dir1 = oracle_dir().join("http").join(&p1.request_dir);
    let body1 = fs::read(dir1.join("req.json")).unwrap();
    let resp1 = post_dsh_style(&body1);
    assert_eq!(resp1.status_line, "HTTP/1.1 200 OK", "{}", resp1.status_line);
    let expected1 = normalize(&fs::read(dir1.join("resp.raw")).unwrap());
    assert_eq!(
        normalize(&resp1.body),
        expected1,
        "handle {}: the first request is not served identically",
        p1.handle
    );

    // 2. A second client, while the server is still alive: it gets one 404
    //    answer and then keeps its socket open. The server must still exit
    //    while this socket is open — a connection that is never closed
    //    cannot hold the exit path (the server ends every connection right
    //    after its answer).
    let mut kept = TcpStream::connect(LISTEN)
        .unwrap_or_else(|e| panic!("cannot connect to {LISTEN}: {e}"));
    kept.set_nodelay(true).unwrap();
    kept
        .write_all(
            format!("GET /nope HTTP/1.1\r\nHost: {LISTEN}\r\n\r\n").as_bytes(),
        )
        .unwrap_or_else(|e| panic!("sending the 404 request: {e}"));
    kept.flush().unwrap();
    let mut kept_reader = BufReader::new(
        kept.try_clone()
            .unwrap_or_else(|e| panic!("try_clone: {e}")),
    );
    let mut status_line = String::new();
    let n = kept_reader
        .read_line(&mut status_line)
        .unwrap_or_else(|e| panic!("reading the 404 status line: {e}"));
    assert!(n > 0, "the 404 client got no status line");
    assert_eq!(
        status_line.trim_end(),
        "HTTP/1.1 404 Not Found",
        "the second client did not get a 404: {}",
        status_line.trim_end()
    );
    // `kept` stays alive here: the socket is open through the exit window.

    // 3. The second request: the engine dies when its BGEN arrives. The body
    //    must end — the server ends it when the engine closes its stdout —
    //    and carry no [DONE].
    let p2 = &pairs[1];
    let dir2 = oracle_dir().join("http").join(&p2.request_dir);
    let body2 = fs::read(dir2.join("req.json")).unwrap();
    let resp2 = post_dsh_style(&body2);
    assert_eq!(resp2.status_line, "HTTP/1.1 200 OK", "{}", resp2.status_line);
    assert!(
        !resp2.body.windows(7).any(|w| w == b"[DONE]"),
        "the body of the request after the engine's death carries [DONE]"
    );

    // 4. The server process must exit with a non-zero code within 2 s of the
    //    body ending — with the 404 client's socket still open.
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        match server.child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                assert!(
                    Instant::now() < deadline,
                    "the server was still running 2 s after the body ended"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("waiting for the server: {e}"),
        }
    };
    let code = status
        .code()
        .unwrap_or_else(|| panic!("the server did not exit with a code: {status}"));
    assert_ne!(code, 0, "the server exited with code 0 after the engine died");
    println!(
        "engine death: the second request's body ended without [DONE]; \
         the server exited with code {code} while the 404 client's socket \
         was still open"
    );
    drop(kept);
    drop(server);
}

// ---------------------------------------------------------------------------
// E5h: daily use — the three guards around a request
// ---------------------------------------------------------------------------

/// E5h/E6d: an image request whose image is not a data: URL answers 400 with
/// the error's text before it is queued (the engine never sees it), and the
/// next request is served. (E6d: a data: URL with base64 data is served;
/// an http:// URL is not.)
#[test]
fn http_image_request_400() {
    let _lock = port_lock();
    let server = Server::start_with_oracle(None, &[], "img", &fixtures_oracle_dir());
    let image = serde_json::json!({
        "model": MODEL_NAME,
        "stream": true,
        "messages": [{ "role": "user", "content": [
            { "type": "text", "text": "hola" },
            { "type": "image_url",
              "image_url": { "url": "http://example.com/a.png" } }
        ] }]
    });
    let resp = post_dsh_style(&serde_json::to_vec(&image).unwrap());
    assert_eq!(
        resp.status_line,
        "HTTP/1.1 400 Bad Request",
        "an image request must answer 400: {}",
        resp.status_line
    );
    let body: serde_json::Value = serde_json::from_slice(&resp.body)
        .unwrap_or_else(|e| panic!("the 400 body is not JSON: {e}: {}", String::from_utf8_lossy(&resp.body)));
    let message = body["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("the 400 body carries no error message: {body}"));
    assert!(
        message.contains("image"),
        "the 400 message must say why the image was rejected: {message}"
    );
    // The next request is served: the first recorded pair.
    let pairs = load_pairs(&fixtures_oracle_dir());
    let p = &pairs[0];
    let http_dir = fixtures_oracle_dir().join("http").join(&p.request_dir);
    let body = fs::read(http_dir.join("req.json"))
        .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
    let resp = post_dsh_style(&body);
    assert_eq!(
        resp.status_line,
        "HTTP/1.1 200 OK",
        "the request after the image one failed: {}",
        resp.status_line
    );
    assert!(
        resp.body.windows(12).any(|w| w == b"data: [DONE]"),
        "the request after the image one did not end with [DONE]"
    );
    drop(server);
}

/// E5h: an ERR line in place of a BGEN reply ends that request only — the
/// driver deactivates the run, frees the slot and returns the error — and the
/// next request is served. The fake engine answers the 1st BGEN with ERR
/// (--err-on-bgen 1).
#[test]
fn http_err_line_ends_request() {
    let _lock = port_lock();
    let server =
        Server::start_with_oracle(None, &["--err-on-bgen", "1"], "errbgen", &fixtures_oracle_dir());
    let pairs = load_pairs(&fixtures_oracle_dir());
    let p = &pairs[0];
    let http_dir = fixtures_oracle_dir().join("http").join(&p.request_dir);
    let body = fs::read(http_dir.join("req.json"))
        .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
    // 1. The request whose BGEN the engine answered with ERR: the body ends
    //    without [DONE] (no BDONE came for it).
    let resp = post_dsh_style(&body);
    assert_eq!(
        resp.status_line,
        "HTTP/1.1 200 OK",
        "the ERR request failed at the status line: {}",
        resp.status_line
    );
    assert!(
        !resp.body.windows(12).any(|w| w == b"data: [DONE]"),
        "the ERR request must not carry [DONE]: {:?}",
        escape(&resp.body)
    );
    // 2. The driver freed the slot it answered ERR for (event, never sleep).
    let stdin_log = server.stdin_log.clone();
    wait_log_condition(&stdin_log, Duration::from_secs(10), |cmds| {
        cmds.iter().filter(|c| c.kind == "PFREE").count() >= 1
    });
    // 3. The next request is served identically to the recording.
    let resp = post_dsh_style(&body);
    assert_eq!(
        resp.status_line,
        "HTTP/1.1 200 OK",
        "the request after the ERR one failed: {}",
        resp.status_line
    );
    assert!(
        resp.body.windows(12).any(|w| w == b"data: [DONE]"),
        "the request after the ERR one did not end with [DONE]"
    );
    let expected = {
        let resp_raw = fs::read(http_dir.join("resp.raw"))
            .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
        normalize(&resp_raw)
    };
    assert_eq!(normalize(&resp.body), expected, "the second request's body differs from the recording");
    drop(server);
}

/// GET /v1/models with or without the key; the body is read to EOF (the
/// request carries Connection: close).
fn get_models(with_key: bool) -> Resp {
    let stream = TcpStream::connect(LISTEN)
        .unwrap_or_else(|e| panic!("cannot connect to {LISTEN}: {e}"));
    let auth = if with_key {
        format!("Authorization: Bearer {TEST_KEY}\r\n")
    } else {
        String::new()
    };
    let head = format!(
        "GET /v1/models HTTP/1.1\r\nHost: {LISTEN}\r\n{auth}Connection: close\r\n\r\n"
    );
    let mut stream = stream;
    stream
        .write_all(head.as_bytes())
        .unwrap_or_else(|e| panic!("sending the request: {e}"));
    stream.flush().unwrap();
    let mut reader = BufReader::new(
        stream
            .try_clone()
            .unwrap_or_else(|e| panic!("try_clone: {e}")),
    );
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .unwrap_or_else(|e| panic!("reading the status line: {e}"));
    assert!(n > 0, "the connection closed with no status line");
    status_line.truncate(status_line.trim_end().len());
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("reading a header line: {e}"));
        assert!(n > 0, "the connection closed inside the headers");
        if line.trim_end_matches(['\r', '\n']).is_empty() {
            break;
        }
    }
    let mut body = Vec::new();
    reader
        .read_to_end(&mut body)
        .unwrap_or_else(|e| panic!("reading the body: {e}"));
    Resp {
        status_line,
        headers: Vec::new(),
        body,
        ttfb: Duration::ZERO,
        first_data: None,
    }
}

/// E5h: GET /v1/models answers the key with the model list — carrying the
/// context the engine reported at its start — and 401 without it.
#[test]
fn http_models_endpoint() {
    let _lock = port_lock();
    let server = Server::start_with_oracle(None, &[], "models", &fixtures_oracle_dir());
    // Without the key: 401.
    let resp = get_models(false);
    assert_eq!(
        resp.status_line,
        "HTTP/1.1 401 Unauthorized",
        "GET /v1/models without the key: {}",
        resp.status_line
    );
    // With the key: the list.
    let resp = get_models(true);
    assert_eq!(
        resp.status_line,
        "HTTP/1.1 200 OK",
        "GET /v1/models with the key: {}",
        resp.status_line
    );
    let body: serde_json::Value = serde_json::from_slice(&resp.body)
        .unwrap_or_else(|e| panic!("the models body is not JSON: {e}: {}", String::from_utf8_lossy(&resp.body)));
    assert_eq!(body["object"], serde_json::json!("list"));
    // The replay engine's recording reports context=131072: the listing
    // carries it as context_length.
    assert_eq!(
        body["data"],
        serde_json::json!([ { "id": MODEL_NAME, "object": "model", "context_length": 131072 } ]),
        "the model list differs: {body}"
    );
    drop(server);
}
