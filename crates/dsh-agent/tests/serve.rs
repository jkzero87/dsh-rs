//! `dsh-rs serve` (piece 8 step 13): the NDJSON JSON-RPC server on stdio.
//!
//! One test per wire behaviour the task names:
//!
//! 1. The prompt run: `session/status` running before the receipt, the
//!    events of the turn in dsh's order, idle before the `session/wait`
//!    answer.
//! 2. Two prompts of one session: the second queues without an idle in
//!    between, the second request extends the first (same conversation),
//!    and the session log carries both turns with a continuous seq.
//! 3. An escalated write outside $HOME: `allowed-once` creates the file,
//!    `rejected` leaves it absent and says so in the result, and a stdin
//!    close mid-ask rejects the ask and ends the server.
//!    An `session/interrupt` mid-ask cancels the call, ends the turn as
//!    aborted, and the next prompt still works (piece 10 step 3).
//! 4. A malformed line draws a -32700 parse error; `session/query`,
//!    `session/resume`, `session/working-directory/set` and `shutdown` draw
//!    -32601; the server keeps running and serves a full prompt afterwards.
//!
//! The harness runs `serve` in a thread over two in-memory channels (one
//! direction each), so the test speaks the exact wire the binary speaks.

use dsh_agent::agent_loop::Model;
use dsh_agent::live::LiveModel;
use dsh_agent::serve::{OutWriter, ServeConfig, serve};
use dsh_llm::{Block, Turn};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Every wait on the wire has this long before the test fails.
const RECV: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// In-memory channels: one direction each, EOF on drop
// ---------------------------------------------------------------------------

struct ChanState {
    bytes: VecDeque<u8>,
    writer_closed: bool,
}

struct ChanShared {
    state: Mutex<ChanState>,
    cv: Condvar,
}

/// One end of an in-memory byte channel. Dropping an end closes it, so the
/// reader sees an EOF exactly like a closed pipe: that is how the tests
/// signal "stdin closed".
struct Chan {
    shared: Arc<ChanShared>,
}

impl Chan {
    fn pair() -> (Chan, Chan) {
        let shared = Arc::new(ChanShared {
            state: Mutex::new(ChanState {
                bytes: VecDeque::new(),
                writer_closed: false,
            }),
            cv: Condvar::new(),
        });
        (Chan { shared: Arc::clone(&shared) }, Chan { shared })
    }

    fn write_bytes(&self, bytes: &[u8]) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        state.bytes.extend(bytes);
        drop(state);
        self.shared.cv.notify_all();
    }

    fn close(&self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        state.writer_closed = true;
        drop(state);
        self.shared.cv.notify_all();
    }
}

impl Drop for Chan {
    fn drop(&mut self) {
        self.close();
    }
}

/// The reading end: a `Read` that blocks until bytes arrive or the writer
/// closes. `serve` takes exactly this shape for its stdin.
struct ChanReader {
    chan: Chan,
}

impl Read for ChanReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut state = self
            .chan
            .shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        loop {
            if !state.bytes.is_empty() {
                let take = buf.len().min(state.bytes.len());
                for (i, byte) in state.bytes.drain(..take).enumerate() {
                    buf[i] = byte;
                }
                return Ok(take);
            }
            if state.writer_closed {
                return Ok(0);
            }
            state = self
                .chan
                .shared
                .cv
                .wait(state)
                .unwrap_or_else(|p| p.into_inner());
        }
    }
}

/// The writing end: the `Write` shape `OutWriter` needs.
struct ChanWriter {
    chan: Chan,
}

impl Write for ChanWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.chan.write_bytes(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The scripted model
// ---------------------------------------------------------------------------

/// One turn per prompt, from a shared script; every request body is
/// recorded so a test can compare consecutive requests byte for byte.
struct ScriptModel {
    turns: Arc<Mutex<VecDeque<Turn>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Model for ScriptModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(request.to_string());
        self.turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .ok_or_else(|| "script exhausted".to_string())
    }
}

fn text_turn(text: &str) -> Turn {
    Turn {
        content: vec![Block::Text(text.to_string())],
        stop_reason: "stop".to_string(),
        usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
    }
}

/// A turn that calls `write` with the escalation arguments: the judge
/// defers the ask because the target is outside $HOME.
fn write_escalation_turn(target: &Path, content: &str) -> Turn {
    Turn {
        content: vec![Block::ToolCall {
            id: "call-write".to_string(),
            name: "write".to_string(),
            arguments: escalation_args(target, content).to_string(),
        }],
        stop_reason: "toolUse".to_string(),
        usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
    }
}

fn workspace(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("workspace");
    dir.canonicalize().expect("real path")
}

/// The instruction loader reads the user-global AGENTS.md from the harness
/// home (`$DSH_HOME` or `~/.dsh`) and the shared agents root. Pin both to
/// one empty directory before any server starts, so the tests' event
/// sequences never depend on the machine's real home files — the dsh
/// snapshot harness pins the same environment for the same reason.
fn pin_empty_instructions_home() {
    use std::sync::OnceLock;
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = HOME.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("instructions-empty-home");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("empty instructions home");
        dir
    });
    // Every test pins the same value, so a concurrent read sees either the
    // pinned home or nothing yet set, never a half-state.
    unsafe {
        std::env::set_var("DSH_HOME", home);
        std::env::set_var("DSH_AGENTS_HOME", home);
    }
}

/// A unique /tmp path: outside $HOME, so the judge defers the ask.
fn tmp_target(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "dsh-rs-serve-{name}-{}-{nanos}.txt",
        std::process::id()
    ))
}

fn escalation_args(target: &Path, content: &str) -> Value {
    json!({
        "file_path": target.to_string_lossy(),
        "content": content,
        "sandbox_permissions": "danger-full-access",
        "justification": "the test needs a file outside the workspace",
    })
}

// ---------------------------------------------------------------------------
// The server harness
// ---------------------------------------------------------------------------

/// A running `serve` plus the test side of its two channels.
struct Server {
    /// The client's stdin end; dropping it closes the server's stdin.
    writer: Option<Chan>,
    /// Parsed frames from the server, in wire order.
    frames: Receiver<Value>,
    serve_thread: Option<JoinHandle<()>>,
    reader_thread: Option<JoinHandle<()>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    /// Sends one frame as one line.
    fn send(&self, frame: Value) {
        let line = serde_json::to_string(&frame).expect("the frame serializes");
        self.send_raw(&line);
    }

    /// Sends one raw line, for the malformed-line test.
    fn send_raw(&self, line: &str) {
        let writer = self.writer.as_ref().expect("stdin is open");
        writer.write_bytes(line.as_bytes());
        writer.write_bytes(b"\n");
    }

    /// The next frame, or a panic that names the failure mode.
    fn recv(&self) -> Value {
        match self.frames.recv_timeout(RECV) {
            Ok(frame) => frame,
            Err(RecvTimeoutError::Timeout) => {
                panic!("timed out after {RECV:?} waiting for a frame")
            }
            Err(RecvTimeoutError::Disconnected) => {
                panic!("the server closed stdout before the frame arrived")
            }
        }
    }

    fn close_stdin(&mut self) {
        self.writer = None;
    }

    /// Closes stdin and waits for the server to exit. A server that stays
    /// up fails the test here instead of hanging the suite.
    fn join(&mut self) {
        let handle = self.serve_thread.take().expect("the serve thread");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = handle.join();
            let _ = tx.send(());
        });
        if rx.recv_timeout(RECV).is_err() {
            panic!("the server did not exit after stdin closed");
        }
        if let Some(reader) = self.reader_thread.take() {
            let _ = reader.join();
        }
    }

    /// Every request body the model received, in order.
    fn request_log(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

/// Starts `serve` over two in-memory channels with a scripted model. The
/// script hands out one turn per prompt; the sessions land under
/// `sessions_root`.
fn spawn_server(script: Vec<Turn>, sessions_root: PathBuf) -> Server {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let interrupted = Arc::new(AtomicBool::new(false));
    spawn_with_factory(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            })
        }),
        Arc::clone(&requests),
        interrupted,
        sessions_root,
    )
}

/// Piece 10 step 1: a `serve` whose model is a [`LiveModel`] pointed at a
/// test SSE server, so deltas and interrupts run over a real socket. The
/// worker's global stop flag is shared with every `LiveModel` the factory
/// hands out, exactly as the binary wires it.
fn spawn_server_live(base_url: String, sessions_root: PathBuf) -> Server {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let factory_interrupted = Arc::clone(&interrupted);
    let factory_url = base_url.clone();
    spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(LiveModel::new(
                factory_url.clone(),
                Arc::clone(&factory_interrupted),
            ))
        }),
        Arc::clone(&requests),
        interrupted,
        sessions_root,
    )
}

/// The shared body of the two spawn helpers: two in-memory channels, `serve`
/// in one thread, the wire turned into frames in another. `model_factory` is
/// called once per turn; `interrupted` is the worker's global stop flag.
fn spawn_with_factory(
    base_url: String,
    model_factory: Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>,
    requests: Arc<Mutex<Vec<String>>>,
    interrupted: Arc<AtomicBool>,
    sessions_root: PathBuf,
) -> Server {
    pin_empty_instructions_home();
    let (client_end, server_in) = Chan::pair();
    let (server_out, client_read_end) = Chan::pair();

    let config = ServeConfig {
        base_url,
        max_steps: 50,
        compact_at: dsh_agent::compaction::DEFAULT_COMPACT_AT,
        sessions_root: Some(sessions_root),
        model_factory,
        interrupted: Arc::clone(&interrupted),
    };

    let serve_thread = thread::spawn(move || {
        let input: Box<dyn Read + Send> = Box::new(ChanReader { chan: server_in });
        let output = Arc::new(OutWriter::new(Box::new(ChanWriter { chan: server_out })));
        serve(input, output, config);
    });

    // The test side of stdout: a thread turns every line into a frame on a
    // channel, so the test body never blocks on a pipe.
    let (tx, frames) = mpsc::channel();
    let reader_thread = thread::spawn(move || {
        let mut reader = std::io::BufReader::new(ChanReader {
            chan: client_read_end,
        });
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&line);
            let trimmed = text.trim_end_matches(['\n', '\r']);
            if trimmed.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(frame) => {
                    if tx.send(frame).is_err() {
                        break;
                    }
                }
                Err(_) => {
                    // The server never emits invalid JSON: surface it.
                    let _ = tx.send(json!({"__invalid_line": trimmed}));
                    break;
                }
            }
        }
    });

    Server {
        writer: Some(client_end),
        frames,
        serve_thread: Some(serve_thread),
        reader_thread: Some(reader_thread),
        requests,
    }
}

/// The one session log under the root, however deep the project key sits.
fn find_session_log(root: &Path) -> PathBuf {
    let mut found = Vec::new();
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
            } else if path.file_name().and_then(|n| n.to_str()) == Some("session.v4.jsonl") {
                found.push(path);
            }
        }
    }
    walk(root, &mut found);
    assert_eq!(found.len(), 1, "exactly one session log under {root:?}");
    found.remove(0)
}

fn init_params(dir: &Path, approval_requests: bool) -> Value {
    json!({
        "cwd": dir.to_string_lossy(),
        "provider": "basalt",
        "model": "qwen4-35b-a3b-nvfp4",
        "approvalRequests": approval_requests,
    })
}

/// Initializes, waits for the answer, and returns it.
fn initialize(server: &mut Server, dir: &Path, approval_requests: bool) -> Value {
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": init_params(dir, approval_requests),
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(1), "the initialize answer: {frame}");
    assert_eq!(
        frame["result"]["serverInfo"]["name"], "dsh-rs",
        "serverInfo names dsh-rs"
    );
    assert!(
        frame["result"]["serverInfo"]["version"]
            .as_str()
            .is_some_and(|v| !v.is_empty()),
        "serverInfo carries a version"
    );
    frame
}

fn prompt(server: &Server, id: i64, session: &str, text: &str) {
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/prompt",
        "params": {
            "sessionId": session,
            "contentBlocks": [{"type": "text", "text": text}],
        },
    }));
}

fn wait(server: &Server, id: i64, session: &str) {
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/wait",
        "params": {"sessionId": session},
    }));
}

// ---------------------------------------------------------------------------
// 1. The prompt run: status, receipt, events, idle, wait answer
// ---------------------------------------------------------------------------

#[test]
fn the_prompt_run_emits_status_events_and_answers_wait_in_dsh_order() {
    let dir = workspace("serve-order");
    let mut server = spawn_server(vec![text_turn("hi there")], dir.join("sessions"));
    initialize(&mut server, &dir, false);

    server.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/prompt",
        "params": {
            "sessionId": "s1",
            "contentBlocks": [{"type": "text", "text": "hello"}],
        },
    }));
    wait(&server, 3, "s1");

    // running goes out before the receipt: the worker wakes inside the
    // handler, and dsh's order is status, then receipt.
    let frame = server.recv();
    assert_eq!(frame["method"], "session.status", "the first frame: {frame}");
    assert_eq!(frame["params"]["sessionId"], "s1");
    assert_eq!(frame["params"]["status"], "running");

    // The receipt: the admitted prompt's message id.
    let frame = server.recv();
    assert_eq!(frame["id"], json!(2), "the prompt receipt: {frame}");
    let message_id = frame["result"]["messageId"]
        .as_str()
        .expect("the receipt carries a messageId");
    assert!(!message_id.is_empty());

    // The events of the run, then idle, then the wait answer.
    let mut event_types = Vec::new();
    loop {
        let frame = server.recv();
        if frame["method"] == "session.status" {
            assert_eq!(frame["params"]["sessionId"], "s1");
            assert_eq!(frame["params"]["status"], "idle");
            break;
        }
        assert_eq!(frame["method"], "session.event", "unexpected frame: {frame}");
        assert_eq!(frame["params"]["sessionId"], "s1");
        event_types.push(
            frame["params"]["event"]["type"]
                .as_str()
                .expect("the event carries a type")
                .to_string(),
        );
    }

    // idle before the wait answer: the wait sleeps until the session is
    // quiet, then answers with an empty result.
    let frame = server.recv();
    assert_eq!(frame["id"], json!(3), "the wait answer: {frame}");
    assert_eq!(frame["result"], json!({}));

    // dsh's event order for one text turn: turn/start, the step with the
    // inbox messages and the request header, the answer, the step end,
    // turn/end.
    assert_eq!(
        event_types,
        [
            "turn/start",
            "step/start",
            "user/message",
            "user/message",
            "user/message",
            "request/header",
            "assistant/message",
            "step/end",
            "turn/end",
        ],
        "the event order of the run"
    );

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// 2. Two prompts of one session: queueing, conversation, log
// ---------------------------------------------------------------------------

#[test]
fn two_prompts_of_one_session_share_the_conversation_and_the_log() {
    let dir = workspace("serve-two-prompts");
    let sessions_root = dir.join("sessions");
    let mut server = spawn_server(
        vec![text_turn("first reply"), text_turn("second reply")],
        sessions_root.clone(),
    );
    initialize(&mut server, &dir, false);

    // Both prompts and the wait go in up front: the second prompt is
    // admitted while the first turn is still starting, so it queues with
    // no idle in between. Sending it only after the first turn's first
    // event would race the turn's end — a fast model can finish the turn
    // and idle the session before the queued prompt is admitted, and the
    // run would end before the second receipt is ever sent.
    prompt(&server, 2, "s1", "one");
    prompt(&server, 3, "s1", "two");
    wait(&server, 4, "s1");

    // Collect everything until the run goes idle (or the wait answers).
    let mut statuses = Vec::new();
    let mut event_types = Vec::new();
    let mut receipts = Vec::new();
    let mut saw_wait = false;
    while !saw_wait {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") => {
                statuses.push(
                    frame["params"]["status"]
                        .as_str()
                        .expect("the status")
                        .to_string(),
                );
                if frame["params"]["status"] == "idle" {
                    break;
                }
            }
            Some("session.event") => {
                event_types.push(
                    frame["params"]["event"]["type"]
                        .as_str()
                        .expect("the event type")
                        .to_string(),
                );
            }
            _ => {
                if frame["id"] == json!(4) {
                    assert_eq!(frame["result"], json!({}), "the wait answer: {frame}");
                    saw_wait = true;
                } else if frame["id"] == json!(2) || frame["id"] == json!(3) {
                    receipts.push(frame["id"].clone());
                } else {
                    panic!("unexpected response frame: {frame}");
                }
            }
        }
    }
    assert_eq!(receipts, vec![json!(2), json!(3)], "both receipts");

    // Exactly one running and one idle: the queued prompt continues the
    // activity, with no idle between the turns.
    assert_eq!(statuses, vec!["running", "idle"], "the status sequence");

    // Turn one is the full opening; turn two carries only its own user
    // message (the conversation is already there) and its request header.
    assert_eq!(
        event_types,
        [
            "turn/start",
            "step/start",
            "user/message",
            "user/message",
            "user/message",
            "request/header",
            "assistant/message",
            "step/end",
            "turn/end",
            "turn/start",
            "step/start",
            "user/message",
            "request/header",
            "assistant/message",
            "step/end",
            "turn/end",
        ],
        "the event order of both turns"
    );

    // The second request extends the first: same head, one more message.
    let requests = server.request_log();
    assert_eq!(requests.len(), 2, "one request per prompt");
    let marker = r#"],"stream":true"#;
    let cut = requests[0]
        .find(marker)
        .expect("the request carries the stream flag");
    assert!(
        requests[1].starts_with(&requests[0][..cut]),
        "the second request starts with the first request's bytes"
    );
    assert!(requests[1][cut..].contains("two"), "the second request adds the new message");

    // The session log: both turns, a continuous seq, and the same events
    // the client saw on the wire.
    let log = find_session_log(&sessions_root);
    let lines = fs::read_to_string(&log).expect("the log reads");
    let mut log_events: Vec<(u64, String)> = Vec::new();
    for line in lines.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let (Some(seq), Some(ty)) = (value.get("seq"), value.get("type")) {
            log_events.push((
                seq.as_u64().expect("seq is a number"),
                ty.as_str().expect("type is a string").to_string(),
            ));
        }
    }
    assert_eq!(log_events.len(), event_types.len(), "the log carries every event");
    for (index, (seq, ty)) in log_events.iter().enumerate() {
        assert_eq!(*seq, index as u64, "seq is continuous from 0");
        assert_eq!(*ty, event_types[index], "the log event matches the wire");
    }

    // Both turns are in the log with their turn numbers, and the second
    // prompt's text is there as a user message.
    let mut turn_numbers = Vec::new();
    let mut saw_second_prompt = false;
    for line in lines.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value["type"] == "turn/start" {
            turn_numbers.push(value["data"]["turn"].as_u64().expect("turn number"));
        }
        if value["type"] == "user/message"
            && value["data"]["content"].as_array().is_some_and(|blocks| {
                blocks.iter().any(|b| b["text"] == "two")
            })
        {
            saw_second_prompt = true;
        }
    }
    assert_eq!(turn_numbers, vec![1, 2], "both turns are in the log");
    assert!(saw_second_prompt, "the second prompt is in the log");

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// 3. The escalated write: allowed, rejected, stdin closed
// ---------------------------------------------------------------------------

#[test]
fn an_escalated_write_runs_when_the_client_allows_it() {
    let dir = workspace("serve-approval-allow");
    let target = tmp_target("allow");
    let _ = fs::remove_file(&target);
    let mut server = spawn_server(
        vec![write_escalation_turn(&target, "escalated"), text_turn("done")],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "s1", "write the file");
    wait(&server, 3, "s1");

    // The status and the receipt come first.
    let frame = server.recv();
    assert_eq!(frame["method"], "session.status");
    let frame = server.recv();
    assert_eq!(frame["id"], json!(2));

    // The escalated call is put to the client when the tool call runs:
    // session, tool, the exact call, and the audit reason naming the mode.
    // The turn's events flow first.
    let frame = loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            break frame;
        }
    };
    assert_eq!(frame["params"]["sessionId"], "s1");
    assert_eq!(frame["params"]["toolName"], "write");
    assert_eq!(frame["params"]["callId"], "call-write");
    assert!(
        frame["params"]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("danger-full-access")),
        "the reason names the mode: {frame}"
    );
    // The call's arguments ride the ask (piece 10 step 3): the client's
    // card shows what will be done from them, never by reading files.
    assert_eq!(
        frame["params"]["arguments"]["content"],
        json!("escalated"),
        "the arguments are on the wire: {frame}"
    );
    let approval_id = frame["id"].clone();

    // allowed-once: the tool runs.
    server.send(json!({
        "jsonrpc": "2.0", "id": approval_id,
        "result": {"outcome": "allowed-once"},
    }));

    // Drain to the wait answer.
    let mut saw_idle = false;
    let mut saw_wait = false;
    while !saw_wait {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") => {
                if frame["params"]["status"] == "idle" {
                    saw_idle = true;
                }
            }
            Some("session.event") => {}
            _ => {
                assert_eq!(frame["id"], json!(3), "the wait answer: {frame}");
                assert_eq!(frame["result"], json!({}));
                saw_wait = true;
            }
        }
    }
    assert!(saw_idle, "the session went idle");
    assert_eq!(
        fs::read_to_string(&target).expect("the file was written"),
        "escalated"
    );
    let _ = fs::remove_file(&target);

    server.close_stdin();
    server.join();
}

#[test]
fn a_rejected_escalation_leaves_no_file_and_says_so() {
    let dir = workspace("serve-approval-reject");
    let target = tmp_target("reject");
    let _ = fs::remove_file(&target);
    let mut server = spawn_server(
        vec![write_escalation_turn(&target, "rejected content"), text_turn("stopped")],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "s1", "write the file");
    wait(&server, 3, "s1");

    let frame = server.recv();
    assert_eq!(frame["method"], "session.status");
    let frame = server.recv();
    assert_eq!(frame["id"], json!(2));
    let frame = loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            break frame;
        }
    };
    let approval_id = frame["id"].clone();

    // rejected: the tool does not run, and the result says the user
    // rejected the escalation.
    server.send(json!({
        "jsonrpc": "2.0", "id": approval_id,
        "result": {"outcome": "rejected"},
    }));

    let mut saw_rejection = false;
    let mut saw_wait = false;
    while !saw_wait {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") => {}
            Some("session.event") => {
                let event = frame["params"]["event"].to_string();
                if event.contains("the user rejected escalating") {
                    saw_rejection = true;
                }
            }
            _ => {
                assert_eq!(frame["id"], json!(3), "the wait answer: {frame}");
                saw_wait = true;
            }
        }
    }
    assert!(saw_rejection, "the result says the user rejected the escalation");
    assert!(!target.exists(), "the rejected file was not created");

    server.close_stdin();
    server.join();
}

#[test]
fn a_stdin_close_mid_ask_rejects_it_and_ends_the_server() {
    let dir = workspace("serve-approval-eof");
    let target = tmp_target("eof");
    let _ = fs::remove_file(&target);
    let mut server = spawn_server(vec![write_escalation_turn(&target, "never written")], dir.join("sessions"));
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "s1", "write the file");
    wait(&server, 3, "s1");

    let frame = server.recv();
    assert_eq!(frame["method"], "session.status");
    let frame = server.recv();
    assert_eq!(frame["id"], json!(2));
    loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            break;
        }
    }

    // The client closes stdin without answering: the ask fails closed, the
    // server exits, and no file appears.
    server.close_stdin();
    server.join();
    assert!(!target.exists(), "the interrupted file was not created");
}

#[test]
fn an_interrupt_while_an_approval_waits_cancels_the_call_and_the_next_prompt_works() {
    let dir = workspace("serve-approval-interrupt");
    let target = tmp_target("interrupt");
    let _ = fs::remove_file(&target);
    let mut server = spawn_server(
        vec![
            write_escalation_turn(&target, "never written"),
            text_turn("next works"),
        ],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "s1", "write the file");
    wait(&server, 3, "s1");

    // Drain to the approval request; do not answer it. The card's fields
    // (piece 10 step 3) are on the wire: target, mode, justification, rule,
    // and the session folder.
    let frame = loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            break frame;
        }
    };
    assert_eq!(frame["params"]["sessionId"], "s1");
    assert_eq!(frame["params"]["toolName"], "write");
    assert_eq!(frame["params"]["callId"], "call-write");
    assert_eq!(
        frame["params"]["target"],
        target.to_string_lossy().as_ref(),
        "the exact target is on the wire: {frame}"
    );
    assert_eq!(frame["params"]["mode"], "danger-full-access");
    assert_eq!(
        frame["params"]["justification"],
        "the test needs a file outside the workspace"
    );
    assert_eq!(frame["params"]["rule"], "defer.escalation-outside-home");
    assert_eq!(
        frame["params"]["cwd"],
        dir.to_string_lossy().as_ref(),
        "the session folder is on the wire: {frame}"
    );

    // Interrupt while the approval waits: the interrupt is answered, the
    // pending ask fails closed, and the turn ends as aborted.
    server.send(json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));

    let mut saw_abort = false;
    let mut saw_idle = false;
    while !(saw_abort && saw_idle) {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") => {
                if frame["params"]["status"] == "idle" {
                    saw_idle = true;
                }
            }
            Some("session.event") => {
                let event = &frame["params"]["event"];
                if event["type"] == "turn/end" {
                    assert_eq!(
                        event["data"]["reason"]["kind"], "aborted",
                        "the interrupted turn ends as aborted: {frame}"
                    );
                    saw_abort = true;
                }
            }
            _ => {
                assert_eq!(frame["id"], json!(4), "the interrupt answer: {frame}");
                assert_eq!(frame["result"], json!({}));
            }
        }
    }
    assert!(!target.exists(), "the interrupted write never created the file");

    // The next prompt works: the session is idle again and serves a full
    // turn after the interrupted one.
    prompt(&server, 5, "s1", "next");
    wait(&server, 6, "s1");
    let mut saw_prompt_receipt = false;
    let mut saw_wait = false;
    while !(saw_prompt_receipt && saw_wait) {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") | Some("session.event") => {}
            _ => {
                if frame["id"] == json!(5) {
                    saw_prompt_receipt = true;
                }
                if frame["id"] == json!(6) {
                    assert_eq!(frame["result"], json!({}));
                    saw_wait = true;
                }
            }
        }
    }

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// 4. Malformed lines and unsupported methods
// ---------------------------------------------------------------------------

#[test]
fn a_malformed_line_draws_a_parse_error_and_the_server_keeps_running() {
    let dir = workspace("serve-protocol");
    let mut server = spawn_server(vec![text_turn("still here")], dir.join("sessions"));

    // A malformed line: a -32700 parse error with a null id, and the server
    // keeps running (dsh ignores such lines; dsh-rs answers them).
    server.send_raw("{not json");
    let frame = server.recv();
    assert!(frame["id"].is_null(), "the parse error has a null id: {frame}");
    assert_eq!(frame["error"]["code"], -32700);
    assert_eq!(frame["error"]["message"], "parse error");

    // The methods this server does not implement: -32601, never a silent
    // success. `shutdown` is not one of them: stdin close ends the server.
    for (id, method) in [
        (4, "session/query"),
        (5, "session/resume"),
        (6, "session/working-directory/set"),
        (7, "shutdown"),
    ] {
        server.send(json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": {},
        }));
        let frame = server.recv();
        assert_eq!(frame["id"], json!(id), "the answer to {method}: {frame}");
        assert_eq!(frame["error"]["code"], -32601);
        assert_eq!(
            frame["error"]["message"],
            format!("method not found: {method}")
        );
    }

    // The server still serves: initialize, prompt, wait.
    initialize(&mut server, &dir, false);
    prompt(&server, 8, "s1", "hello");
    wait(&server, 9, "s1");

    let mut saw_running = false;
    let mut saw_receipt = false;
    let mut saw_wait = false;
    while !saw_wait {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") => {
                if frame["params"]["status"] == "running" {
                    saw_running = true;
                }
            }
            Some("session.event") => {}
            _ => {
                if frame["id"] == json!(8) {
                    saw_receipt = true;
                } else if frame["id"] == json!(9) {
                    assert_eq!(frame["result"], json!({}));
                    saw_wait = true;
                } else {
                    panic!("unexpected response frame: {frame}");
                }
            }
        }
    }
    assert!(saw_running && saw_receipt, "the prompt was admitted");

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// Piece 10 step 1: a scripted SSE model server over a real socket
// ---------------------------------------------------------------------------

/// Initializes and waits for the answer, asking for (or not) live deltas.
fn initialize_with_deltas(
    server: &mut Server,
    dir: &Path,
    approval_requests: bool,
    deltas: bool,
) -> Value {
    let mut params = init_params(dir, approval_requests);
    params["deltas"] = json!(deltas);
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": params,
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(1), "the initialize answer: {frame}");
    frame
}

/// Collects frames until the session reports idle, in wire order. Every frame
/// the server wrote is buffered, so a turn that already ended is still read.
fn collect_until_idle(server: &Server, session: &str) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = server.recv();
        let idle = frame["method"] == json!("session.status")
            && frame["params"]["sessionId"] == json!(session)
            && frame["params"]["status"] == json!("idle");
        frames.push(frame);
        if idle {
            return frames;
        }
    }
}

/// One scripted model response: the SSE lines to write, then either close the
/// connection (the call ends with EOF) or hold it open and watch for the
/// client dropping it, so an interrupt can be seen closing the socket.
struct SseScript {
    chunks: Vec<String>,
    hold: bool,
}

/// One `data: {...}` SSE line for a chat-completion chunk.
fn sse_line(payload: &Value) -> String {
    format!("data: {}\n\n", payload)
}

/// A chunk carrying one text piece.
fn text_chunk(text: &str) -> String {
    sse_line(&json!({"choices": [{"delta": {"content": text}, "finish_reason": null}]}))
}

/// A chunk carrying one reasoning piece.
fn reasoning_chunk(text: &str) -> String {
    sse_line(&json!({
        "choices": [{"delta": {"reasoning_content": text}, "finish_reason": null}],
    }))
}

/// The closing chunk: the finish reason plus the usage the parser requires.
fn final_chunk(finish_reason: &str) -> String {
    sse_line(&json!({
        "choices": [{"delta": {}, "finish_reason": finish_reason}],
        "usage": {"prompt_tokens": 7, "completion_tokens": 3, "cached_tokens": 0},
    }))
}

/// The SSE terminator.
const SSE_DONE: &str = "data: [DONE]\n\n";

/// A test model server: one TCP listener serving one scripted SSE response
/// per connection. A [`LiveModel`] pointed at it streams for real, so deltas
/// and interrupts run over a socket. When a script holds, the server keeps
/// the connection open and records that the client dropped it.
struct ModelServer {
    base_url: String,
    /// Model calls the server has accepted.
    connections: Arc<AtomicUsize>,
    /// Set once a held script's client closes the socket (an interrupt).
    client_dropped: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ModelServer {
    fn spawn(scripts: Vec<SseScript>) -> ModelServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the model server");
        let port = listener.local_addr().expect("the port").port();
        let base_url = format!("http://127.0.0.1:{port}/v1");
        let scripts = Arc::new(Mutex::new(VecDeque::from(scripts)));
        let connections = Arc::new(AtomicUsize::new(0));
        let client_dropped = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let shared = (
            Arc::clone(&scripts),
            Arc::clone(&connections),
            Arc::clone(&client_dropped),
            Arc::clone(&shutdown),
        );
        let thread = thread::spawn(move || {
            let (scripts, connections, client_dropped, shutdown) = shared;
            // Nonblocking accept, so the shutdown flag ends the loop.
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            loop {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        connections.fetch_add(1, Ordering::SeqCst);
                        let script = scripts
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .pop_front();
                        let Some(script) = script else { break };
                        serve_one(&mut stream, script, &client_dropped, &shutdown);
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        ModelServer {
            base_url,
            connections,
            client_dropped,
            shutdown,
            thread: Some(thread),
        }
    }

    /// How many model calls the server has accepted.
    fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for ModelServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Serve one connection: read the request, write the scripted SSE, then
/// either close (EOF ends the call) or hold and watch for the client's drop.
fn serve_one(
    stream: &mut TcpStream,
    script: SseScript,
    client_dropped: &AtomicBool,
    shutdown: &AtomicBool,
) {
    read_request(stream);
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    for chunk in &script.chunks {
        if stream.write_all(chunk.as_bytes()).is_err() {
            return;
        }
        let _ = stream.flush();
    }
    if !script.hold {
        // Returning closes the stream: the call ends with EOF.
        return;
    }
    // Hold: keep the connection open until the client drops it (an interrupt)
    // or the test ends. A read that returns 0 or errors is the client's close.
    let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = [0u8; 1024];
    while Instant::now() < deadline && !shutdown.load(Ordering::SeqCst) {
        match stream.read(&mut buf) {
            Ok(0) => {
                client_dropped.store(true, Ordering::SeqCst);
                break;
            }
            Ok(_) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => {
                client_dropped.store(true, Ordering::SeqCst);
                break;
            }
        }
    }
}

/// Read one HTTP request: the headers up to the blank line, then the body the
/// Content-Length names. The server does not parse it; it only drains it so
/// the client's write completes and the socket is clean.
fn read_request(stream: &mut TcpStream) {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") && buf.len() < 65536 {
        match stream.read(&mut byte) {
            Ok(0) | Err(_) => return,
            Ok(_) => buf.push(byte[0]),
        }
    }
    let headers = String::from_utf8_lossy(&buf);
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let mut remaining = content_length;
    let mut chunk = [0u8; 4096];
    while remaining > 0 {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => remaining -= n.min(remaining),
        }
    }
}

// ---------------------------------------------------------------------------
// Piece 10 step 1: live deltas and session/interrupt over a real socket
// ---------------------------------------------------------------------------

#[test]
fn deltas_stream_the_live_text_and_reasoning_over_a_socket() {
    let dir = workspace("serve-deltas");
    let server = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            reasoning_chunk("thinking "),
            reasoning_chunk("hard"),
            text_chunk("Hello"),
            text_chunk(", world"),
            final_chunk("stop"),
            SSE_DONE.to_string(),
        ],
        hold: false,
    }]);
    let mut client = spawn_server_live(server.base_url.clone(), dir.join("sessions"));
    initialize_with_deltas(&mut client, &dir, false, true);

    prompt(&client, 2, "s1", "hello");
    let frames = collect_until_idle(&client, "s1");

    // Join each kind's deltas and compare to what the stream carried.
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut delta_count = 0;
    for frame in &frames {
        if frame["method"] == json!("session.delta") {
            delta_count += 1;
            let kind = frame["params"]["kind"].as_str().unwrap_or("");
            let piece = frame["params"]["text"].as_str().unwrap_or("");
            match kind {
                "text" => text.push_str(piece),
                "reasoning" => reasoning.push_str(piece),
                _ => {}
            }
        }
    }
    assert!(
        delta_count > 0,
        "the turn streamed session.delta notifications: {frames:?}"
    );
    assert_eq!(text, "Hello, world", "the joined text deltas");
    assert_eq!(reasoning, "thinking hard", "the joined reasoning deltas");

    // The deltas are ephemeral: the session log carries the reassembled
    // message, not the pieces, and never a delta notification.
    let log = find_session_log(&dir.join("sessions"));
    let contents = fs::read_to_string(&log).expect("the session log");
    assert!(
        contents.contains("Hello, world"),
        "the log carries the reassembled text"
    );
    assert!(
        !contents.contains("session.delta"),
        "the log carries no delta notification"
    );

    client.close_stdin();
    client.join();
}

#[test]
fn deltas_off_sends_no_session_delta() {
    let dir = workspace("serve-deltas-off");
    let server = ModelServer::spawn(vec![SseScript {
        chunks: vec![text_chunk("hi there"), final_chunk("stop"), SSE_DONE.to_string()],
        hold: false,
    }]);
    // `deltas` defaults to off: initialize without the flag.
    let mut client = spawn_server_live(server.base_url.clone(), dir.join("sessions"));
    initialize(&mut client, &dir, false);

    prompt(&client, 2, "s1", "hello");
    let frames = collect_until_idle(&client, "s1");

    assert!(
        !frames
            .iter()
            .any(|f| f["method"] == json!("session.delta")),
        "with deltas off the wire carries no session.delta: {frames:?}"
    );

    client.close_stdin();
    client.join();
}

#[test]
fn an_interrupt_during_the_model_call_drops_the_socket_and_ends_the_turn() {
    let dir = workspace("serve-interrupt-model");
    let server = ModelServer::spawn(vec![SseScript {
        // No finish reason: the call stays open until the interrupt lands.
        chunks: vec![text_chunk("partial "), text_chunk("reply")],
        hold: true,
    }]);
    let mut client = spawn_server_live(server.base_url.clone(), dir.join("sessions"));
    initialize(&mut client, &dir, false);

    prompt(&client, 2, "s1", "hello");
    // Wait until the model call has started (the server accepted it).
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.connection_count() == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        server.connection_count() >= 1,
        "the model call never started"
    );

    client.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));
    let frames = collect_until_idle(&client, "s1");

    // The interrupt answers {} right away; it never waits on the worker.
    assert!(
        frames
            .iter()
            .any(|f| f["id"] == json!(3) && f["result"] == json!({})),
        "session/interrupt answers {{}}: {frames:?}"
    );
    // The socket was dropped: the server saw the client close it.
    assert!(
        server.client_dropped.load(Ordering::SeqCst),
        "the interrupt dropped the model connection"
    );

    client.close_stdin();
    client.join();
}

#[test]
fn a_second_prompt_after_an_interrupt_runs_to_completion() {
    let dir = workspace("serve-interrupt-again");
    let server = ModelServer::spawn(vec![
        SseScript {
            chunks: vec![text_chunk("partial ")],
            hold: true,
        },
        SseScript {
            chunks: vec![text_chunk("second reply"), final_chunk("stop"), SSE_DONE.to_string()],
            hold: false,
        },
    ]);
    let mut client = spawn_server_live(server.base_url.clone(), dir.join("sessions"));
    initialize(&mut client, &dir, false);

    // First prompt: interrupted mid-call.
    prompt(&client, 2, "s1", "first");
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.connection_count() == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(server.connection_count() >= 1, "the first call never started");
    client.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));
    collect_until_idle(&client, "s1");

    // Second prompt: the worker cleared the flag, so the turn runs to the end.
    prompt(&client, 4, "s1", "second");
    collect_until_idle(&client, "s1");

    let log = find_session_log(&dir.join("sessions"));
    let contents = fs::read_to_string(&log).expect("the session log");
    assert!(
        contents.contains("second reply"),
        "the second turn completed and was logged"
    );

    client.close_stdin();
    client.join();
}

#[test]
fn an_interrupt_of_a_session_with_no_running_turn_is_not_an_error() {
    let dir = workspace("serve-interrupt-idle");
    let mut client = spawn_server(vec![text_turn("hi")], dir.join("sessions"));
    initialize(&mut client, &dir, false);

    // The session has never run a turn: interrupting it is not an error.
    client.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));
    let frame = client.recv();
    assert_eq!(frame["id"], json!(2), "the interrupt answer: {frame}");
    assert_eq!(
        frame["result"],
        json!({}),
        "an interrupt of an idle session answers {{}}, not an error"
    );

    client.close_stdin();
    client.join();
}
