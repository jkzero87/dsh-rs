//! Two-agent turns in serve, proved over the wire: `session/prompt` with
//! `"agents": 2` runs the session's goal as a pair of agents through the
//! fake `dsh-pair` (tests/fake_dsh_pair.sh), never a real engine.
//!
//! The request this file proves (task 4):
//! 1. a whole two-agent turn logs `turn/start`, the user message,
//!    `pair/plan`, `pair/step` and `pair/event` events, the final assistant
//!    message and `turn/end` completed, and the client sees `session.event`
//!    types `pair/plan`, `pair/step`, `pair/event` plus inner
//!    `session.delta` notifications carrying agent and task;
//! 2. the log replays by skipping every `pair/` event while keeping the
//!    user message and final text, and the next prompt (with `agents: 1`)
//!    receives a goal/context that knows what was done;
//! 3. an inner approval goes out as `approval/request` with `agent` and its
//!    answer reaches the fake `dsh-pair`;
//! 4. `session/interrupt` during a pair turn ends the turn `aborted`;
//! 5. a prompt without `agents` (and with `agents: 1`) stays byte-identical
//!    to the existing serve wire and log.
//!
//! The harness runs `serve` in a thread over two in-memory channels (one
//! direction each), so the test speaks the exact wire the binary speaks —
//! the same harness as tests/serve.rs. The fake `dsh-pair` runs beside the
//! test binary, where the pump finds it, steered only by environment
//! variables in a wrapper planted under a single lock. Temporary session
//! roots and homes only.

use dsh_agent::agent_loop::Model;
use dsh_agent::compaction::DEFAULT_COMPACT_AT;
use dsh_agent::forget::CardKind;
use dsh_agent::live::default_retry_delays;
use dsh_agent::serve::{OutWriter, ServeConfig, serve};
use dsh_llm::{Block, Turn};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

// ---------------------------------------------------------------------------
// Temp folders and the pinned instruction home
// ---------------------------------------------------------------------------

/// A temp folder that removes itself when the test ends, even on failure.
struct TempFolder(PathBuf);

impl TempFolder {
    fn new(path: PathBuf) -> Self {
        TempFolder(path)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TempFolder {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl std::fmt::Debug for TempFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

impl AsRef<Path> for TempFolder {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for TempFolder {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

/// The nanoseconds of the clock: they keep the folder name unique across
/// runs, so an old leftover never collides with a fresh test.
fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos()
}

fn workspace(name: &str) -> TempFolder {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", nanos()));
    // The AGENTS.md search walks up from the working directory and stops at
    // a .git. The empty one here ends the walk inside the test folder, so
    // this repo's AGENTS.md (and any home above it) never enters the test
    // sessions and changes their event sequences.
    fs::create_dir_all(dir.join(".git")).expect("the test .git");
    // The per-turn file-change snapshots run `git add -A` over the
    // workspace, and the test session roots live inside it: the test
    // workspace says so through its .gitignore — the same mechanism the
    // snapshot respects in production.
    fs::write(dir.join(".gitignore"), "sessions/\n").expect("the test .gitignore");
    TempFolder::new(dir.canonicalize().expect("real path"))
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
        // The pin lives for this process only: sweep the homes older runs
        // left behind, so target/tmp does not grow one folder per run.
        if let Ok(entries) = fs::read_dir(PathBuf::from(env!("CARGO_TARGET_TMPDIR"))) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with("instructions-empty-home-") {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
        let dir =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("instructions-empty-home-{}", nanos()));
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

// ---------------------------------------------------------------------------
// The fake dsh-pair, planted beside the test binary
// ---------------------------------------------------------------------------

/// One lock guards the fake's slot: the pump finds `dsh-pair` beside the
/// running program — for a test binary that is the folder cargo put it in —
/// so a test that runs a pair turn writes its wrapper there and removes it
/// at the end, and two pair tests never plant at the same time.
static PAIR_BIN_LOCK: Mutex<()> = Mutex::new(());

fn fake_script() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_dsh_pair.sh"))
}

/// Removes the planted fake when the test ends, even on failure.
struct PairBinGuard {
    path: PathBuf,
}

impl Drop for PairBinGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Writes the fake `dsh-pair` wrapper beside the test binary with the given
/// env exports baked in, and returns the guard that removes it. The caller
/// holds `PAIR_BIN_LOCK` for the whole test. The fake never uses a real
/// engine and never writes any file; its mode is one of `wire`, `approval`,
/// `slow`, `nofinal` (see the script's header).
fn plant_fake_pair(envs: &[(&str, &str)]) -> PairBinGuard {
    let exe = std::env::current_exe().expect("the test binary path");
    let path = exe.parent().expect("the test binary folder").join("dsh-pair");
    let mut text = String::from("#!/bin/sh\n");
    for (key, value) in envs {
        text.push_str("export ");
        text.push_str(key);
        text.push('=');
        text.push_str(value);
        text.push('\n');
    }
    text.push_str("exec ");
    text.push_str(&fake_script().display().to_string());
    text.push_str(" \"$@\"\n");
    fs::write(&path, text).expect("the fake dsh-pair wrapper");
    let mut perms = fs::metadata(&path).expect("the wrapper").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("the wrapper mode");
    PairBinGuard { path }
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

    /// Sends one raw line.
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
/// pair turns never call the model, so the script stays empty there; the
/// one-agent prompts of the byte-identity and resume tests run on it.
#[allow(clippy::too_many_arguments)]
fn spawn_with_factory(
    base_url: String,
    model_factory: Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>,
    requests: Arc<Mutex<Vec<String>>>,
    interrupted: Arc<AtomicBool>,
    sessions_root: PathBuf,
    compact_at: u64,
    retry_delays: Vec<Duration>,
    library: Option<PathBuf>,
) -> Server {
    pin_empty_instructions_home();
    // The snapshot root is one fixed folder shared by every server test in
    // this file, and its git dirs are hashed per session folder, so each
    // run would add a fresh set. Sweep what older runs left, once per
    // process and before any server starts writing (get_or_init blocks the
    // others).
    static SNAPSHOT_SWEEP: OnceLock<PathBuf> = OnceLock::new();
    let _ = SNAPSHOT_SWEEP.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("snapshots-pair");
        let _ = fs::remove_dir_all(&root);
        root
    });
    let (client_end, server_in) = Chan::pair();
    let (server_out, client_read_end) = Chan::pair();

    let config = ServeConfig {
        base_url,
        max_steps: 50,
        compact_at,
        // The harness hands the trigger over explicitly (2026-12-29): as
        // `--compact-at` given, so the engine's window does not move it.
        compact_at_given: true,
        // No lookup hook, so the window stays the start's.
        engine_lookup: None,
        engine_model: None,
        sessions_root: Some(sessions_root),
        model_factory,
        interrupted: Arc::clone(&interrupted),
        keep_user_messages: true,
        notebook: true,
        keep_thinking: false,
        // Fold applied edits stays off in these tests: the requests stay
        // byte-identical to before the piece.
        fold_edits: false,
        // The kind of card stays fixed in these tests: the requests stay
        // byte-identical, the coin is for real work only.
        cards: Some(CardKind::Signatures),
        // A note before the prune stays off in these tests: the requests
        // stay byte-identical, the coin is for real work only.
        notes: Some(false),
        retry_delays,
        library,
        todo: false,
        background_jobs: false,
        // The per-turn file-change snapshots land under the target tmpdir,
        // never the real home. Git dirs are hashed per session folder, so
        // the parallel tests never share one.
        snapshot_root: Some(
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("snapshots-pair"),
        ),
        // The protected folder stays off in these tests: nothing changes.
        protect_dir: None,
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
            }) as Box<dyn Model>
        }),
        Arc::clone(&requests),
        interrupted,
        sessions_root,
        DEFAULT_COMPACT_AT,
        default_retry_delays(),
        None,
    )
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
    frame
}

/// Initializes with the `deltas` flag on: the `session.delta`
/// notifications ride only when the client asks for them.
fn initialize_with_deltas(
    server: &mut Server,
    dir: &Path,
    approval_requests: bool,
    deltas: bool,
) -> Value {
    let mut params = init_params(dir, approval_requests);
    params["deltas"] = json!(deltas);
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": params,
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(1), "the initialize answer: {frame}");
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

/// One `session/prompt` carrying the `agents` choice: `None` leaves the
/// field out (the wire and the log stay byte-identical), `Some(n)` asks
/// for n agents.
fn prompt_agents(server: &Server, id: i64, session: &str, text: &str, agents: Option<u8>) {
    let mut params = json!({
        "sessionId": session,
        "contentBlocks": [{"type": "text", "text": text}],
    });
    if let Some(agents) = agents {
        params["agents"] = json!(agents);
    }
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/prompt",
        "params": params,
    }));
}

fn wait(server: &Server, id: i64, session: &str) {
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/wait",
        "params": {"sessionId": session},
    }));
}

/// Collects frames until the session reports idle, in wire order. Every
/// frame on the way, receipts and events alike, lands in the vector.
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

/// Waits for the `session.event` of `event_type` of `session`, dropping
/// every frame on the way.
fn wait_for_event(server: &Server, session: &str, event_type: &str) {
    loop {
        let frame = server.recv();
        if frame["method"] == json!("session.event")
            && frame["params"]["sessionId"] == json!(session)
            && frame["params"]["event"]["type"] == json!(event_type)
        {
            return;
        }
    }
}

/// Drains frames until the answer to `wait_id` arrives; asserts the frame
/// carries no error.
fn drain_until_response(server: &Server, id: i64) -> Value {
    loop {
        let frame = server.recv();
        if frame.get("id") == Some(&json!(id)) {
            assert!(
                frame.get("error").is_none(),
                "the frame answered with an error: {frame}"
            );
            return frame;
        }
    }
}

/// Resumes `session` and returns the frames the resume streamed before its
/// answer, in wire order.
fn resume_with_events(server: &Server, id: i64, session: &str) -> Vec<Value> {
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/resume",
        "params": {"sessionId": session},
    }));
    let mut events = Vec::new();
    loop {
        let frame = server.recv();
        if frame.get("id") == Some(&json!(id)) {
            assert!(
                frame.get("error").is_none(),
                "the resume answered with an error: {frame}"
            );
            return events;
        }
        events.push(frame);
    }
}

fn only_session_id(root: &Path) -> String {
    let projects: Vec<PathBuf> = fs::read_dir(root)
        .expect("the session root")
        .map(|e| e.expect("the entry").path())
        .collect();
    assert_eq!(projects.len(), 1, "one project key under the root");
    let sessions: Vec<PathBuf> = fs::read_dir(&projects[0])
        .expect("the project directory")
        .map(|e| e.expect("the entry").path())
        .collect();
    assert_eq!(sessions.len(), 1, "one session under the project");
    sessions[0]
        .file_name()
        .expect("the file name")
        .to_string_lossy()
        .into_owned()
}

// ---------------------------------------------------------------------------
// Normalization: what a log and a wire carry that cannot be compared raw
// ---------------------------------------------------------------------------

/// The marker of the time-context message: the whole stamp after it is the
/// wall clock, replaced by "TS" so two runs compare equal.
fn normalize_time_line(body: &str) -> String {
    let marker = "Time sampled while preparing turn 1, step 1: ";
    let Some(start) = body.find(marker) else {
        return body.to_string();
    };
    let ts_start = start + marker.len();
    let Some(rel) = body[ts_start..].find('[') else {
        return body.to_string();
    };
    let mut out = String::with_capacity(body.len());
    out.push_str(&body[..ts_start]);
    out.push_str("TS");
    out.push_str(&body[ts_start + rel..]);
    out
}

/// dsh's generated ids (session_log::uuid_v4): 36 chars, hex with the
/// dashes at 6, 11, 16 and 21 — the 6-4-4-4-14 shape of the house uuid.
fn looks_like_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 36
        && [6, 11, 16, 21].iter().all(|&i| bytes[i] == b'-')
        && bytes
            .iter()
            .enumerate()
            .all(|(i, c)| c.is_ascii_hexdigit() || [6, 11, 16, 21].contains(&i))
}

/// One value with the wall-clock stamps, the generated ids and the time
/// context's stamp removed: `time` and `createdAt` numbers go, uuid
/// strings become "<uuid>", and the time-context line is normalized.
fn normalize_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, item) in map {
                if (key == "time" || key == "createdAt") && item.is_number() {
                    continue;
                }
                out.insert(key.clone(), normalize_value(item));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(normalize_value).collect()),
        Value::String(s) => {
            let s = normalize_time_line(s);
            if looks_like_uuid(&s) {
                Value::String("<uuid>".to_string())
            } else if let Some(rest) = s.strip_prefix("session-")
                && looks_like_uuid(rest)
            {
                // The session id: the house uuid behind the `session-` prefix.
                Value::String("session-<uuid>".to_string())
            } else {
                Value::String(s)
            }
        }
        other => other.clone(),
    }
}

/// The log's lines as normalized values: the workspace path replaced by
/// "<ws>", then every stamp, id and time context removed.
fn normalized_log_lines(path: &Path, ws: &Path) -> Vec<Value> {
    let text = fs::read_to_string(path).expect("the log reads");
    let ws_text = ws.to_string_lossy().to_string();
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let line = line.replace(&ws_text, "<ws>");
            let value: Value =
                serde_json::from_str(&line).expect("every log line is JSON");
            normalize_value(&value)
        })
        .collect()
}

/// The frames with the workspace path replaced by "<ws>", parsed back.
fn frames_with_ws(frames: &[Value], ws: &Path) -> Vec<Value> {
    let ws_text = ws.to_string_lossy().to_string();
    frames
        .iter()
        .map(|frame| {
            let line = serde_json::to_string(frame).expect("the frame serializes");
            let line = line.replace(&ws_text, "<ws>");
            serde_json::from_str(&line).expect("the frame is JSON")
        })
        .collect()
}

/// The event types of the `session.event` frames, in wire order.
fn event_types(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .filter(|frame| frame["method"] == json!("session.event"))
        .map(|frame| {
            frame["params"]["event"]["type"]
                .as_str()
                .expect("the event carries a type")
                .to_string()
        })
        .collect()
}

/// The text of one conversation message: a string, or its blocks joined.
fn message_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// 1. A whole two-agent turn: the wire, the log, the deltas
// ---------------------------------------------------------------------------

/// The request: "a whole two-agent turn logs `turn/start`, the user
/// message, `pair/plan`, `pair/step` and `pair/event` events, the final
/// assistant message and `turn/end` completed, and the client sees
/// `session.event` types `pair/plan`, `pair/step`, `pair/event` plus
/// inner `session.delta` notifications carrying agent and task".
#[test]
fn a_whole_two_agent_turn_logs_the_pair_wire_and_streams_the_deltas() {
    let _lock = PAIR_BIN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _fake = plant_fake_pair(&[("FAKE_PAIR_MODE", "wire")]);
    let dir = workspace("pair-serve-wire");
    let mut server = spawn_server(vec![], dir.join("sessions"));
    // deltas on: the client asks for the session.delta notifications.
    initialize_with_deltas(&mut server, &dir, false, true);

    const PAIR_TEXT: &str = "PAIRGOAL-ALPHA";
    prompt_agents(&server, 2, "s1", PAIR_TEXT, Some(2));

    // Everything until idle: the running status goes out before the
    // receipt (dsh's order), then the events, then idle.
    let frames = collect_until_idle(&server, "s1");
    assert_eq!(
        frames[0]["method"],
        json!("session.status"),
        "the first frame: {}",
        frames[0]
    );
    assert_eq!(
        frames[1]["id"],
        json!(2),
        "the prompt receipt: {}",
        frames[1]
    );
    assert!(
        frames[1]["result"]["messageId"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "the receipt carries a messageId: {}",
        frames[1]
    );
    // The statuses: running before the events, idle at the end.
    let statuses: Vec<String> = frames
        .iter()
        .filter(|frame| frame["method"] == json!("session.status"))
        .map(|frame| {
            frame["params"]["status"]
                .as_str()
                .expect("the status carries a status")
                .to_string()
        })
        .collect();
    assert_eq!(statuses, ["running", "idle"], "the status sequence");

    // The client's events, in wire order: turn/start, the user message,
    // the plan, the four step lines, the four pair/event lines (each
    // agent's tool_call event and status frame; its delta goes as a
    // `session.delta` notification instead), the final assistant message
    // and the turn end.
    assert_eq!(
        event_types(&frames),
        [
            "turn/start",
            "user/message",
            "pair/plan",
            "pair/step",
            "pair/event",
            "pair/event",
            "pair/step",
            "pair/step",
            "pair/event",
            "pair/event",
            "pair/step",
            "assistant/message",
            "turn/end",
        ],
        "the event order of the pair turn"
    );
    let events: Vec<Value> = frames
        .iter()
        .filter(|frame| frame["method"] == json!("session.event"))
        .map(|frame| frame["params"]["event"].clone())
        .collect();
    // The turn number and the user message: the text the client typed.
    assert_eq!(events[0]["data"]["turn"], json!(1), "turn/start turn");
    assert_eq!(
        events[1]["data"]["content"][0]["text"],
        json!(PAIR_TEXT),
        "the user message carries the prompt text"
    );
    // The plan: its data carries the goal the pair runs.
    assert!(
        events[2]["data"].to_string().contains(PAIR_TEXT),
        "pair/plan carries the goal: {}",
        events[2]
    );
    // The step lines carry the agent and the task in their data.
    for (index, (agent, task)) in [(3, ("A", 0)), (6, ("A", 0)), (7, ("B", 1)), (10, ("B", 1))] {
        assert_eq!(
            events[index]["data"]["agent"],
            json!(agent),
            "pair/step at {index} carries the agent"
        );
        assert_eq!(
            events[index]["data"]["task"],
            json!(task),
            "pair/step at {index} carries the task"
        );
    }
    // The pair/event lines: each agent's inner tool_call event and inner
    // status frame, with the agent and task in the data.
    for (index, (agent, task)) in [(4, ("A", 0)), (5, ("A", 0)), (8, ("B", 1)), (9, ("B", 1))] {
        assert_eq!(
            events[index]["data"]["agent"],
            json!(agent),
            "pair/event at {index} carries the agent"
        );
        assert_eq!(
            events[index]["data"]["task"],
            json!(task),
            "pair/event at {index} carries the task"
        );
    }
    assert!(
        events[4]["data"].to_string().contains("tool_call"),
        "pair/event at 4 carries the inner tool_call event: {}",
        events[4]
    );
    assert!(
        events[5]["data"].to_string().contains("\"status\""),
        "pair/event at 5 carries the inner status frame: {}",
        events[5]
    );
    assert!(
        events[8]["data"].to_string().contains("tool_call"),
        "pair/event at 8 carries the inner tool_call event: {}",
        events[8]
    );
    assert!(
        events[9]["data"].to_string().contains("\"status\""),
        "pair/event at 9 carries the inner status frame: {}",
        events[9]
    );
    // The final assistant message: the fake's final text, one text block.
    assert_eq!(
        events[11]["data"]["message"]["content"],
        json!([{"type": "text", "text": "done: one, two"}]),
        "the final assistant message"
    );
    // The turn end: completed.
    assert_eq!(
        events[12]["data"]["reason"]["kind"],
        json!("completed"),
        "the pair turn ends completed"
    );

    // The inner session.delta frames: one per agent, as session.delta
    // notifications carrying agent and task (the fake's delta text rides
    // along), never as events.
    let deltas: Vec<&Value> = frames
        .iter()
        .filter(|frame| frame["method"] == json!("session.delta"))
        .collect();
    assert_eq!(deltas.len(), 2, "one session.delta per agent: {deltas:?}");
    assert_eq!(deltas[0]["params"]["agent"], json!("A"), "delta one agent");
    assert_eq!(deltas[0]["params"]["task"], json!(0), "delta one task");
    assert_eq!(deltas[1]["params"]["agent"], json!("B"), "delta two agent");
    assert_eq!(deltas[1]["params"]["task"], json!(1), "delta two task");
    for delta in &deltas {
        assert!(
            delta["params"].to_string().contains("working"),
            "the delta carries the inner text: {delta}"
        );
    }

    // The log: the same events, and the inner session.delta frames never
    // logged.
    let log = find_session_log(&dir.join("sessions"));
    let lines: Vec<Value> = fs::read_to_string(&log)
        .expect("the log reads")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("the log line is JSON"))
        .collect();
    let log_events: Vec<&Value> = lines
        .iter()
        .filter(|line| line.get("seq").is_some())
        .collect();
    assert_eq!(
        log_events
            .iter()
            .map(|event| event["type"].as_str().expect("the type"))
            .collect::<Vec<_>>(),
        [
            "turn/start",
            "user/message",
            "pair/plan",
            "pair/step",
            "pair/event",
            "pair/event",
            "pair/step",
            "pair/step",
            "pair/event",
            "pair/event",
            "pair/step",
            "assistant/message",
            "turn/end",
        ],
        "the logged event order"
    );
    for event in &log_events {
        assert!(
            !event["data"].to_string().contains("session.delta"),
            "the inner session.delta is never logged: {event}"
        );
    }

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// 2. The replay skips every pair/ event; the next prompt knows what was done
// ---------------------------------------------------------------------------

/// The request: "the log replays by skipping every `pair/` event while
/// keeping the user message and final text, and the next prompt (with
/// `agents: 1`) receives a goal/context that knows what was done".
#[test]
fn the_pair_log_replays_without_the_pair_events_and_the_next_prompt_knows_it() {
    let _lock = PAIR_BIN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _fake = plant_fake_pair(&[("FAKE_PAIR_MODE", "wire")]);
    let dir = workspace("pair-serve-replay");
    let root = dir.join("sessions");
    let mut server_a = spawn_server(vec![], root.clone());
    initialize(&mut server_a, &dir, false);

    const PAIR_TEXT: &str = "PAIRGOAL-ALPHA";
    prompt_agents(&server_a, 2, "s1", PAIR_TEXT, Some(2));
    let frames = collect_until_idle(&server_a, "s1");
    assert!(
        event_types(&frames).contains(&"pair/plan".to_string()),
        "the pair turn ran: {frames:?}"
    );
    server_a.close_stdin();
    server_a.join();

    // The log keeps the user message and the final text; the pair events
    // are in it (they are skipped at replay, not at log).
    let log = find_session_log(&root);
    let logged: Vec<Value> = fs::read_to_string(&log)
        .expect("the log reads")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("the log line is JSON"))
        .collect();
    let user_texts: Vec<String> = logged
        .iter()
        .filter(|event| event["type"] == json!("user/message"))
        .map(|event| event["data"]["content"][0]["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(user_texts, [PAIR_TEXT], "the log keeps the user message");

    // A second server resumes the session: the replay streams no pair/
    // event, and the next prompt (agents: 1) asks the model with a
    // context that knows what was done.
    let dir_b = workspace("pair-serve-replay-b");
    let mut server_b = spawn_server(vec![text_turn("reply")], root);
    initialize(&mut server_b, &dir_b, false);
    let id = only_session_id(&dir.join("sessions"));
    let streamed = resume_with_events(&server_b, 1, &id);
    for frame in &streamed {
        if frame["method"] == json!("session.event") {
            let ty = frame["params"]["event"]["type"]
                .as_str()
                .unwrap_or_default();
            assert!(
                !ty.starts_with("pair/"),
                "the resume streams no pair/ event: {frame}"
            );
        }
    }

    const NEXT_TEXT: &str = "NEXT-STEP-BRAVO";
    prompt_agents(&server_b, 2, &id, NEXT_TEXT, Some(1));
    wait(&server_b, 3, &id);
    collect_until_idle(&server_b, &id);
    let answer = drain_until_response(&server_b, 3);
    assert_eq!(answer["result"], json!({}), "the wait answer: {answer}");

    // The next request: one, with the pair's history in it.
    let requests = server_b.request_log();
    assert_eq!(requests.len(), 1, "one model request of the next turn");
    let body: Value = serde_json::from_str(&requests[0]).expect("the request");
    let messages = body["messages"].as_array().expect("the messages");
    let texts: Vec<String> = messages.iter().map(message_text).collect();
    let joined = texts.join("\u{1}");
    assert!(
        joined.contains(PAIR_TEXT),
        "the context knows the user's goal: {texts:?}"
    );
    assert!(
        joined.contains("done: one, two"),
        "the context knows what the pair did: {texts:?}"
    );
    assert!(
        joined.contains(NEXT_TEXT),
        "the new prompt is in the context: {texts:?}"
    );
    for marker in ["tool_call", "\"tasks\"", "pair/plan"] {
        assert!(
            !joined.contains(marker),
            "no pair/ event leaked into the context ({marker}): {texts:?}"
        );
    }
    // The one assistant message of the replay: the pair's final text.
    let assistant: Vec<String> = messages
        .iter()
        .filter(|message| message["role"] == json!("assistant"))
        .map(message_text)
        .collect();
    assert_eq!(assistant, ["done: one, two"], "the replayed assistant text");

    server_b.close_stdin();
    server_b.join();
}

// ---------------------------------------------------------------------------
// 3. The inner approval: out with the agent, the answer back to the pair
// ---------------------------------------------------------------------------

/// The request: "an inner approval goes out as `approval/request` with
/// `agent` and its answer reaches the fake `dsh-pair`". The fake's
/// approval mode waits for the answer line and ends with the text
/// `approved: <TEXT>`.
#[test]
fn the_inner_approval_goes_out_with_the_agent_and_its_answer_reaches_the_pair() {
    let _lock = PAIR_BIN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _fake = plant_fake_pair(&[("FAKE_PAIR_MODE", "approval")]);
    let dir = workspace("pair-serve-approval");
    let mut server = spawn_server(vec![], dir.join("sessions"));
    initialize(&mut server, &dir, true);

    prompt_agents(&server, 2, "s1", "PAIRGOAL-ALPHA", Some(2));

    // Drain until the approval/request: the turn opens and the plan and
    // the first step precede it, and the request carries the session,
    // the agent and the inner ask's tool name.
    let mut before = Vec::new();
    let ask = loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            break frame;
        }
        before.push(frame);
    };
    assert_eq!(
        event_types(&before),
        ["turn/start", "user/message", "pair/plan", "pair/step"],
        "the events before the ask"
    );
    assert_eq!(ask["params"]["sessionId"], json!("s1"), "the ask session");
    assert_eq!(ask["params"]["agent"], json!("A"), "the ask agent");
    assert_eq!(
        ask["params"]["toolName"],
        json!("bash"),
        "the ask carries the inner tool name"
    );

    // The answer: the result value reaches the fake as the outcome.
    server.send(json!({
        "jsonrpc": "2.0", "id": ask["id"], "result": {"outcome": "yes write it"},
    }));

    let frames = collect_until_idle(&server, "s1");
    // After the ask: the final assistant message and the turn end — the
    // fake's final text proves the answer reached it.
    assert_eq!(
        event_types(&frames),
        ["assistant/message", "turn/end"],
        "the events after the approval frame"
    );
    let events: Vec<Value> = frames
        .iter()
        .filter(|frame| frame["method"] == json!("session.event"))
        .map(|frame| frame["params"]["event"].clone())
        .collect();
    assert_eq!(
        events[0]["data"]["message"]["content"],
        json!([{"type": "text", "text": "approved: yes write it"}]),
        "the final text carries the answer"
    );
    assert_eq!(
        events[1]["data"]["reason"]["kind"],
        json!("completed"),
        "the turn ends completed"
    );

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// 4. Interrupt during a pair turn ends the turn aborted
// ---------------------------------------------------------------------------

/// The request: "`session/interrupt` during a pair turn ends the turn
/// `aborted`". The fake's slow mode sleeps after its plan line under a
/// TERM trap that ends it at once with the text "interrupted".
#[test]
fn a_session_interrupt_during_a_pair_turn_ends_the_turn_aborted() {
    let _lock = PAIR_BIN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _fake = plant_fake_pair(&[("FAKE_PAIR_MODE", "slow")]);
    let dir = workspace("pair-serve-interrupt");
    let mut server = spawn_server(vec![], dir.join("sessions"));
    initialize(&mut server, &dir, false);

    prompt_agents(&server, 2, "s1", "PAIRGOAL-ALPHA", Some(2));
    // The turn is running: the plan has gone out, the fake now sleeps.
    wait_for_event(&server, "s1", "pair/plan");

    server.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));

    // The interrupt answers, the turn ends aborted with the final text,
    // then idle.
    let frames = collect_until_idle(&server, "s1");
    let interrupt: Option<&Value> = frames
        .iter()
        .find(|frame| frame.get("id") == Some(&json!(3)));
    let interrupt = interrupt.expect("the interrupt answered");
    assert!(
        interrupt.get("error").is_none(),
        "the interrupt answered with an error: {interrupt}"
    );
    assert_eq!(interrupt["result"], json!({}), "the interrupt answer");
    let events: Vec<Value> = frames
        .iter()
        .filter(|frame| frame["method"] == json!("session.event"))
        .map(|frame| frame["params"]["event"].clone())
        .collect();
    let last = events.last().expect("the turn ended");
    assert_eq!(last["type"], json!("turn/end"), "the last event: {last}");
    assert_eq!(
        last["data"]["reason"]["kind"],
        json!("aborted"),
        "the turn ends aborted"
    );
    // The final text of the interrupted turn: the fake's trap line.
    let assistant: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == json!("assistant/message"))
        .collect();
    assert_eq!(assistant.len(), 1, "one assistant message: {events:?}");
    assert_eq!(
        assistant[0]["data"]["message"]["content"],
        json!([{"type": "text", "text": "interrupted"}]),
        "the interrupted final text"
    );

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// 5. Without `agents`, and with `agents: 1`: the one-agent wire and log
// ---------------------------------------------------------------------------

/// The request: "a prompt without `agents` (and with `agents: 1`) stays
/// byte-identical to the existing serve wire and log". Two servers run
/// the same one-agent prompt — one without the field, one with
/// `agents: 1` — and their whole wire frames, their model request and
/// their log compare equal, modulo the wall clock stamps, the generated
/// ids and the time context's stamp.
#[test]
fn a_prompt_without_agents_and_one_agent_stay_byte_identical() {
    let dir_x = workspace("pair-serve-plain");
    let dir_y = workspace("pair-serve-agents1");
    let script = || vec![text_turn("reply")];
    let mut server_x = spawn_server(script(), dir_x.join("sessions"));
    let mut server_y = spawn_server(script(), dir_y.join("sessions"));
    let init_x = initialize(&mut server_x, &dir_x, false);
    let init_y = initialize(&mut server_y, &dir_y, false);

    const TEXT: &str = "SAME-TEXT";
    prompt(&server_x, 2, "s1", TEXT);
    prompt_agents(&server_y, 2, "s1", TEXT, Some(1));
    wait(&server_x, 3, "s1");
    wait(&server_y, 3, "s1");

    // The whole wire of both runs: the initialize answer, then the
    // frames up to idle, then the wait answer.
    let mut frames_x = vec![init_x];
    frames_x.extend(collect_until_idle(&server_x, "s1"));
    frames_x.push(drain_until_response(&server_x, 3));
    let mut frames_y = vec![init_y];
    frames_y.extend(collect_until_idle(&server_y, "s1"));
    frames_y.push(drain_until_response(&server_y, 3));

    // The wire frames compare equal, stamp for stamp, id for id, path
    // for path (each server runs in its own folder).
    let normalized_x: Vec<Value> =
        frames_with_ws(&frames_x, &dir_x).iter().map(normalize_value).collect();
    let normalized_y: Vec<Value> =
        frames_with_ws(&frames_y, &dir_y).iter().map(normalize_value).collect();
    assert_eq!(
        normalized_x, normalized_y,
        "the wire of the two prompts is byte-identical"
    );

    // The model request: one each, equal after the time stamp and the
    // workspace path (each server runs in its own folder).
    let requests_x = server_x.request_log();
    let requests_y = server_y.request_log();
    assert_eq!(requests_x.len(), 1, "one request of the plain prompt");
    assert_eq!(requests_y.len(), 1, "one request of the agents: 1 prompt");
    let req_x = requests_x[0].replace(&dir_x.to_string_lossy().to_string(), "<ws>");
    let req_y = requests_y[0].replace(&dir_y.to_string_lossy().to_string(), "<ws>");
    assert_eq!(
        normalize_time_line(&req_x),
        normalize_time_line(&req_y),
        "the requests are byte-identical"
    );

    // The logs: equal line for line after the path, the stamps and the
    // generated ids.
    let log_x = normalized_log_lines(&find_session_log(&dir_x.join("sessions")), &dir_x);
    let log_y = normalized_log_lines(&find_session_log(&dir_y.join("sessions")), &dir_y);
    assert_eq!(log_x, log_y, "the logs are byte-identical");

    server_x.close_stdin();
    server_x.join();
    server_y.close_stdin();
    server_y.join();
}

// ---------------------------------------------------------------------------
// 6. The second pair turn's goal carries the first turn's final text
// ---------------------------------------------------------------------------

/// The request: "the pair reply folds into the conversation, so the next
/// goal carries it". Two two-agent turns of one session: the second turn's
/// goal — the plan the pair runs, which the fake carries in its plan line —
/// keeps the first turn's user message, the first turn's final text as the
/// assistant reply, and the new prompt.
#[test]
fn the_second_pair_turns_goal_carries_the_first_turns_final_text() {
    let _lock = PAIR_BIN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _fake = plant_fake_pair(&[
        ("FAKE_PAIR_MODE", "wire"),
        ("FAKE_PAIR_FINAL_TEXT", "FIRST-PAIR-FINAL"),
    ]);
    let dir = workspace("pair-serve-goal2");
    let mut server = spawn_server(vec![], dir.join("sessions"));
    initialize(&mut server, &dir, false);

    const FIRST: &str = "PAIRGOAL-ALPHA";
    const SECOND: &str = "PAIRGOAL-BRAVO";
    prompt_agents(&server, 2, "s1", FIRST, Some(2));
    collect_until_idle(&server, "s1");

    // The second turn of the same session: its pair/plan carries the goal.
    prompt_agents(&server, 4, "s1", SECOND, Some(2));
    let frames = collect_until_idle(&server, "s1");
    let plan: Option<&Value> = frames
        .iter()
        .filter(|frame| frame["method"] == json!("session.event"))
        .map(|frame| &frame["params"]["event"])
        .find(|event| event["type"] == json!("pair/plan"));
    let plan = match plan {
        Some(plan) => plan,
        None => panic!("the second turn ran a pair: {:?}", event_types(&frames)),
    };
    // The plan's data is the plan JSON: its goal is the goal the pair runs.
    let goal = plan["data"]["goal"]
        .as_str()
        .expect("the plan carries a goal");
    assert!(
        goal.contains(FIRST),
        "the second goal keeps the first user message: {goal}"
    );
    assert!(
        goal.contains("FIRST-PAIR-FINAL"),
        "the second goal carries the first turn's final text: {goal}"
    );
    assert!(
        goal.contains(SECOND),
        "the second goal carries the new prompt: {goal}"
    );

    server.close_stdin();
    server.join();
}