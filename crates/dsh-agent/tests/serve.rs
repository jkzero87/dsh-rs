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
use dsh_agent::forget::CardKind;
use dsh_agent::live::LiveModel;
use dsh_agent::serve::{EngineListing, OutWriter, ServeConfig, serve};
use dsh_llm::{Block, Turn};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Condvar, Mutex, OnceLock};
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

/// A reply cut by the token limit: text only, `stop_reason` "length".
fn cut_turn(text: &str) -> Turn {
    Turn {
        content: vec![Block::Text(text.to_string())],
        stop_reason: "length".to_string(),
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
    // Piece 11: the per-turn file-change snapshots run `git add -A` over
    // the workspace, and the test session roots live inside it. Real
    // deployments keep the sessions outside the project; the test workspace
    // says so through its .gitignore — the same mechanism the snapshot
    // respects in production.
    fs::write(dir.join(".gitignore"), "sessions/\nsessions-c/\n").expect("the test .gitignore");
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
// Piece 8c: the gate harness — overlap proved by channels, never by sleeps
// ---------------------------------------------------------------------------

/// The coordination point of the parallel tests. Every model call built by
/// the factory announces its request on `entry_tx` before answering; the
/// calls whose 1-based number (shared across every model the factory built,
/// in call order) is in `gated_calls` then wait for one value on `go_rx`
/// before answering. The test side holds `go_tx` and reads the entries, so
/// "two sessions inside a model call at the same time" is proved by two
/// entries received while neither model has returned — never by a sleep.
///
/// `closed` mirrors the process's stdin close: a gated call released after
/// the test set it ends the turn the way [`LiveModel`] does when stdin
/// closes mid-call ("stdin closed: stopped before the next model step").
///
/// The wait inside a model call is bounded: a test that failed must not
/// hang the worker (and the suite) forever.
struct Gate {
    calls: AtomicUsize,
    entry_tx: Sender<String>,
    go_rx: Mutex<Receiver<()>>,
    gated_calls: Mutex<HashSet<usize>>,
    closed: AtomicBool,
}

/// Builds a gate and returns its handles for the test side.
fn make_gate(gated_calls: &[usize]) -> (Arc<Gate>, Receiver<String>, Sender<()>) {
    let (entry_tx, entry_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let gate = Arc::new(Gate {
        calls: AtomicUsize::new(0),
        entry_tx,
        go_rx: Mutex::new(go_rx),
        gated_calls: Mutex::new(gated_calls.iter().copied().collect()),
        closed: AtomicBool::new(false),
    });
    (gate, entry_rx, go_tx)
}

/// Receives the next gate entry with the suite's frame timeout.
fn recv_entry(entry_rx: &Receiver<String>) -> String {
    match entry_rx.recv_timeout(RECV) {
        Ok(request) => request,
        Err(RecvTimeoutError::Timeout) => {
            panic!("timed out after {RECV:?} waiting for a model-call entry")
        }
        Err(RecvTimeoutError::Disconnected) => {
            panic!("the gate closed before the model-call entry arrived")
        }
    }
}

/// A scripted model that routes through the gate: it records the request,
/// announces it, waits for the release when its call number is gated, and
/// then answers with the next scripted turn (or ends the call as an error
/// when the gate says stdin closed, like [`LiveModel`] does).
struct GatedScriptModel {
    turns: Arc<Mutex<VecDeque<Turn>>>,
    requests: Arc<Mutex<Vec<String>>>,
    gate: Arc<Gate>,
}

impl Model for GatedScriptModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(request.to_string());
        let call = self.gate.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.gate.entry_tx.send(request.to_string());
        if self
            .gate
            .gated_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&call)
        {
            let guard = self.gate.go_rx.lock().unwrap_or_else(|p| p.into_inner());
            // Safety net: a failed test releases nothing; the bounded wait
            // lets the worker finish and the suite move on.
            let _ = guard.recv_timeout(Duration::from_secs(25));
        }
        if self.gate.closed.load(Ordering::SeqCst) {
            return Err("stdin closed: stopped before the next model step".to_string());
        }
        self.turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .ok_or_else(|| "script exhausted".to_string())
    }
}

/// Spawns a server whose every model is a [`GatedScriptModel`]: the test
/// holds the gate handles and decides when (and whether) each call answers.
fn spawn_gated_server(
    gate: Arc<Gate>,
    script: Vec<Turn>,
    sessions_root: PathBuf,
) -> (Server, Arc<Mutex<Vec<String>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let turns = Arc::new(Mutex::new(VecDeque::from(script)));
    let factory_turns = Arc::clone(&turns);
    let factory_requests = Arc::clone(&requests);
    let factory_gate = Arc::clone(&gate);
    let server = spawn_with_factory(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(GatedScriptModel {
                turns: Arc::clone(&factory_turns),
                requests: Arc::clone(&factory_requests),
                gate: Arc::clone(&factory_gate),
            }) as Box<dyn Model>
        }),
        Arc::clone(&requests),
        Arc::new(AtomicBool::new(false)),
        sessions_root,
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        // Piece 9d: a scripted model never retries.
        dsh_agent::live::default_retry_delays(),
        None,
    );
    (server, requests)
}

/// The model of the stdin-close test (e): the calls route by their prompt,
/// never by a shared script. Session A's first call returns the escalated
/// write right away, so its turn runs on to the approval ask and blocks
/// there; when the ask is rejected at the close, A's second call ends as an
/// error once the gate says stdin closed. Session B's call announces itself
/// on the gate and waits for the release, ending the call the same way —
/// exactly how [`LiveModel`] ends a call when stdin closed mid-call.
struct StdinCloseModel {
    requests: Arc<Mutex<Vec<String>>>,
    target: PathBuf,
    gate: Arc<Gate>,
    calls: usize,
}

impl Model for StdinCloseModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.requests
            .lock()
           .unwrap_or_else(|p| p.into_inner())
            .push(request.to_string());
        self.calls += 1;
        if request.contains("ALPHA-MARK") {
            if self.calls == 1 {
                return Ok(write_escalation_turn(&self.target, "never written"));
            }
            // The ask was rejected: the loop came back for the next call.
            // Once stdin closed, the call ends at its boundary, as a live
            // call does.
            if self.gate.closed.load(Ordering::SeqCst) {
                return Err("stdin closed: stopped before the next model step".to_string());
            }
            return Ok(text_turn("a reply"));
        }
        if request.contains("GAMMA-MARK") {
            let _ = self.gate.entry_tx.send(request.to_string());
            let guard = self.gate.go_rx.lock().unwrap_or_else(|p| p.into_inner());
            // Safety net: a failed test releases nothing; the bounded wait
            // lets the worker finish and the suite move on.
            let _ = guard.recv_timeout(Duration::from_secs(25));
            if self.gate.closed.load(Ordering::SeqCst) {
                return Err("stdin closed: stopped before the next model step".to_string());
            }
            return Ok(text_turn("b reply"));
        }
        Err(format!("unexpected request: {request}"))
    }
}

/// The model of the approval test: one instance per prompt, so its call
/// counter is the session's. The first call for a session returns the
/// escalated write (the judge defers it, the ask goes to the client), and
/// the second call returns the final text — each session's turn waits on
/// its own approval request.
struct ApprovalModel {
    requests: Arc<Mutex<Vec<String>>>,
    target_a: PathBuf,
    target_b: PathBuf,
    calls: usize,
}

impl Model for ApprovalModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(request.to_string());
        self.calls += 1;
        if request.contains("ESC-A") {
            if self.calls == 1 {
                Ok(write_escalation_turn(&self.target_a, "a content"))
            } else {
                Ok(text_turn("a-done"))
            }
        } else if request.contains("ESC-B") {
            if self.calls == 1 {
                Ok(write_escalation_turn(&self.target_b, "b content"))
            } else {
                Ok(text_turn("b-done"))
            }
        } else {
            Err(format!("unexpected request: {request}"))
        }
    }
}

/// Every session log under the root, however deep the project key sits,
/// sorted by path (piece 8c: two sessions produce two logs, so the tests
/// read them all instead of asserting exactly one).
fn find_session_logs(root: &Path) -> Vec<PathBuf> {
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
    found.sort();
    found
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
            }) as Box<dyn Model>
        }),
        Arc::clone(&requests),
        interrupted,
        sessions_root,
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        // Piece 9d: a scripted model never retries, so the schedule is
        // irrelevant here.
        dsh_agent::live::default_retry_delays(),
        None,
    )
}

/// Piece 10 step 1: a `serve` whose model is a [`LiveModel`] pointed at a
/// test SSE server, so deltas and interrupts run over a real socket. The
/// worker's global stop flag is shared with every `LiveModel` the factory
/// hands out, exactly as the binary wires it.
fn spawn_server_live(base_url: String, sessions_root: PathBuf) -> Server {
    spawn_server_live_with(
        base_url,
        sessions_root,
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        // Piece 9d: the test schedule — five retries with millisecond waits,
        // so a retry does not stretch the test.
        vec![Duration::from_millis(5); 5],
    )
}

/// Piece 9d: the same live server with the trigger and the retry schedule
/// the test scripts — the retry tests wait out long schedules through an
/// interrupt, the length-rejection test needs the default trigger.
fn spawn_server_live_with(
    base_url: String,
    sessions_root: PathBuf,
    compact_at: u64,
    retry_delays: Vec<Duration>,
) -> Server {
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
        compact_at,
        retry_delays,
        None,
    )
}

/// The shared body of the two spawn helpers: two in-memory channels, `serve`
/// in one thread, the wire turned into frames in another. `model_factory` is
/// called once per turn; `interrupted` is the worker's global stop flag.
// Piece B3 added the `library` argument: 8 in total. The threshold is for
// production code; this is the test harness every spawn helper shares.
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
    // The harness hands the trigger over explicitly (2026-12-29): as
    // `--compact-at` given, so the engine's window does not move it.
    spawn_with_factory_and_lookup(
        base_url,
        model_factory,
        requests,
        interrupted,
        sessions_root,
        compact_at,
        true,
        retry_delays,
        library,
        None,
    )
}

/// [`spawn_with_factory`] with the engine lookup and the trigger's given
/// flag the test scripts (2026-12-29): the worker asks the lookup at the
/// start of every turn, so the test can change the engine's answer
/// between turns; `compact_at_given` false lets the window move the
/// trigger.
#[allow(clippy::too_many_arguments)]
fn spawn_with_factory_and_lookup(
    base_url: String,
    model_factory: Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>,
    requests: Arc<Mutex<Vec<String>>>,
    interrupted: Arc<AtomicBool>,
    sessions_root: PathBuf,
    compact_at: u64,
    compact_at_given: bool,
    retry_delays: Vec<Duration>,
    library: Option<PathBuf>,
    engine_lookup: Option<Arc<dyn Fn() -> Option<EngineListing> + Send + Sync>>,
) -> Server {
    pin_empty_instructions_home();
    // The snapshot root is one fixed folder shared by every server test,
    // and its git dirs are hashed per session folder, so each run would
    // add a fresh set. Sweep what older runs left, once per process and
    // before any server starts writing (get_or_init blocks the others).
    static SNAPSHOT_SWEEP: OnceLock<PathBuf> = OnceLock::new();
    let _ = SNAPSHOT_SWEEP.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("snapshots-serve");
        let _ = fs::remove_dir_all(&root);
        root
    });
    let (client_end, server_in) = Chan::pair();
    let (server_out, client_read_end) = Chan::pair();

    let config = ServeConfig {
        base_url,
        max_steps: 50,
        compact_at,
        compact_at_given,
        engine_lookup,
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
        // The kind of card stays fixed in these tests (2026-12-27): the
        // requests stay byte-identical, the coin is for real work only.
        cards: Some(CardKind::Signatures),
        // A note before the prune stays off in these tests (2026-12-27):
        // the requests stay byte-identical, the coin is for real work only.
        notes: Some(false),
        retry_delays,
        // Piece B3: the library the test sets; `None` keeps the requests
        // byte-identical to before the piece.
        library,
        // The task list stays off in these tests: the requests stay
        // byte-identical to before the piece.
        todo: false,
        // Background commands stay off in these tests: the requests stay
        // byte-identical to before the piece.
        background_jobs: false,
        // Piece 11: the per-turn file-change snapshots land under the
        // target tmpdir, never the real home. Git dirs are hashed per
        // session folder, so the parallel tests never share one.
        snapshot_root: Some(
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("snapshots-serve"),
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

/// `session/compact` with no instructions: compact the session on demand.
fn compact(server: &Server, id: i64, session: &str) {
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/compact",
        "params": {"sessionId": session},
    }));
}

/// `session/compact` carrying the "preserve in particular" text.
fn compact_with(server: &Server, id: i64, session: &str, instructions: &str) {
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/compact",
        "params": {"sessionId": session, "instructions": instructions},
    }));
}

/// Waits for the `session/compact` answer and returns its `result` object.
/// The compact answers once, when it finishes — never a receipt.
fn compact_reply(server: &Server, id: i64) -> Value {
    let frame = drain_until_response(server, id);
    frame["result"].clone()
}

/// Collects frames until the session emits the named event type, so a test
/// can act at a precise point of a compaction — here, right after the
/// `compaction/start` event, before the summary's socket is cut.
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
    // inbox messages and the request header, the answer, the context count
    // of the request it answered, the step end, turn/end.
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
            "context/parts",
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
    // The first model call is gated: turn one stays inside its call until
    // the test releases it. Releasing before the second prompt's receipt
    // could end the first turn into an idle before prompt 3 is admitted,
    // and the run would end before the second receipt is ever sent — the
    // race this test hit when the model was fast. The gate proves the
    // first call is still running when both receipts arrive; no sleeps.
    let (gate, entry_rx, go_tx) = make_gate(&[1]);
    let (mut server, _requests) = spawn_gated_server(
        Arc::clone(&gate),
        vec![text_turn("first reply"), text_turn("second reply")],
        sessions_root.clone(),
    );
    initialize(&mut server, &dir, false);

    // Both prompts and the wait go in up front: the second prompt is
    // admitted while the first turn is still starting, so it queues with
    // no idle in between.
    prompt(&server, 2, "s1", "one");
    prompt(&server, 3, "s1", "two");
    wait(&server, 4, "s1");

    // Turn one is inside its model call: the entry proves it, and the
    // call waits here until both receipts have arrived.
    let first = recv_entry(&entry_rx);
    assert!(first.contains("one"), "the first call announced: {first}");

    // Collect everything until the run goes idle (or the wait answers).
    // The gate releases only once both receipts (ids 2 and 3) prove the
    // reader admitted both prompts.
    let mut statuses = Vec::new();
    let mut event_types = Vec::new();
    let mut receipts = Vec::new();
    let mut saw_wait = false;
    let mut released = false;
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
                    if !released && receipts.len() == 2 {
                        released = true;
                        let _ = go_tx.send(());
                    }
                } else {
                    panic!("unexpected response frame: {frame}");
                }
            }
        }
    }
    assert!(released, "the gate released after both receipts");
    assert_eq!(receipts, vec![json!(2), json!(3)], "both receipts");

    // Exactly one running and one idle: the queued prompt continues the
    // activity, with no idle between the turns.
    assert_eq!(statuses, vec!["running", "idle"], "the status sequence");

    // Turn one is the full opening; turn two carries only its own user
    // message (the conversation is already there) and its request header.
    // Each reply carries usage and the session has a compactor, so a
    // context/parts event follows each assistant/message.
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
            "context/parts",
            "step/end",
            "turn/end",
            "turn/start",
            "step/start",
            "user/message",
            "request/header",
            "assistant/message",
            "context/parts",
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

/// The window comes from the engine at the start of every turn
/// (2026-12-29): the 1/2 switch mounts another engine under a live
/// serve, so the lookup answers 131,072 for the first turn and 262,144
/// for the second — and the second turn's `context/parts` event carries
/// the new window and its trigger, 238,592.
#[test]
fn second_turn_sees_the_new_window() {
    let dir = workspace("serve-new-window");
    let sessions_root = dir.join("sessions");
    let requests = Arc::new(Mutex::new(Vec::new()));
    // The engine's answer changes between the turns: the lookup hands
    // out 131,072 on the first call, then 262,144 — one call per turn's
    // start.
    let calls = Arc::new(AtomicUsize::new(0));
    let engine_lookup: Arc<dyn Fn() -> Option<EngineListing> + Send + Sync> =
        Arc::new(move || {
            let context = match calls.fetch_add(1, Ordering::SeqCst) {
                0 => Some(131_072u64),
                _ => Some(262_144),
            };
            Some(EngineListing {
                model: "qwen4-35b-a3b-nvfp4".to_string(),
                context,
            })
        });
    let script = Arc::new(Mutex::new(VecDeque::from(vec![
        text_turn("first reply"),
        text_turn("second reply"),
    ])));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let mut server = spawn_with_factory_and_lookup(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        Arc::new(AtomicBool::new(false)),
        sessions_root,
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        // The trigger follows the engine's window (2026-12-29):
        // `--compact-at` was not given.
        false,
        dsh_agent::live::default_retry_delays(),
        None,
        Some(engine_lookup),
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 2, "s1", "one");
    wait(&server, 3, "s1");
    let first = collect_until_idle(&server, "s1");
    prompt(&server, 4, "s1", "two");
    wait(&server, 5, "s1");
    let second = collect_until_idle(&server, "s1");

    // The one `context/parts` event of each turn: the first carries the
    // window the engine answered with at the start of the turn and its
    // trigger; the second carries the new window and its trigger.
    let parts_of = |frames: &[Value]| -> Value {
        for frame in frames {
            if frame["method"] == json!("session.event")
                && frame["params"]["event"]["type"] == json!("context/parts")
            {
                return frame["params"]["event"]["data"].clone();
            }
        }
        panic!("no context/parts event among the frames");
    };
    let first = parts_of(&first);
    assert_eq!(first["window"], json!(131_072), "the first turn's window: {first}");
    assert_eq!(
        first["compactAt"],
        json!(107_520),
        "the first turn's trigger: {first}"
    );
    let second = parts_of(&second);
    assert_eq!(second["window"], json!(262_144), "the second turn's window: {second}");
    assert_eq!(
        second["compactAt"],
        json!(238_592),
        "the second turn's trigger: {second}"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn the_second_prompt_sends_the_models_first_answer() {
    let dir = workspace("serve-final-answer");
    let sessions_root = dir.join("sessions");
    let mut server = spawn_server(
        vec![text_turn("first answer"), text_turn("second answer")],
        sessions_root.clone(),
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 2, "s1", "one");
    wait(&server, 3, "s1");
    collect_until_idle(&server, "s1");
    prompt(&server, 4, "s1", "two");
    wait(&server, 5, "s1");
    collect_until_idle(&server, "s1");

    // dsh appends the assistant/message event before the turn ends
    // (agent-loop/src/agent.ts), so every reply — final included — is in
    // the session when the next prompt builds its request. The second
    // request must carry the first answer between the two prompts.
    let requests = server.request_log();
    assert_eq!(requests.len(), 2, "one request per prompt");
    let body: Value = serde_json::from_str(&requests[1]).expect("the request JSON");
    let messages = body["messages"].as_array().expect("the messages array");
    let roles: Vec<&str> = messages
        .iter()
        .map(|m| m["role"].as_str().expect("every message has a role"))
        .collect();
    assert_eq!(
        roles,
        ["developer", "user", "user", "user", "assistant", "user"],
        "the first answer sits between the first prompt's user messages and the second prompt"
    );
    assert_eq!(messages[4]["content"], json!("first answer"));
    assert!(
        messages[5]["content"].as_str().expect("the text").contains("two"),
        "the second prompt follows the answer"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn a_cut_reply_stays_in_the_conversation_like_dsh_does_it() {
    let dir = workspace("serve-cut-reply");
    let sessions_root = dir.join("sessions");
    let mut server = spawn_server(
        vec![
            Turn {
                content: vec![Block::Text("cut here".to_string())],
                stop_reason: "length".to_string(),
                usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
            },
            text_turn("second answer"),
        ],
        sessions_root.clone(),
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 2, "s1", "one");
    wait(&server, 3, "s1");
    collect_until_idle(&server, "s1");
    prompt(&server, 4, "s1", "two");
    wait(&server, 5, "s1");
    collect_until_idle(&server, "s1");

    // A reply cut by the token limit ends its step without running its tool
    // calls, and the turn goes on by itself: the agent adds one automatic
    // continue and the next scripted reply completes the turn. dsh appends
    // the cut reply to the session before the max-tokens check (agent.ts),
    // so the second prompt's request carries the cut reply, the automatic
    // continue and the completed answer, in order.
    let requests = server.request_log();
    assert_eq!(requests.len(), 3, "two for the first prompt, one for the second");
    let body: Value = serde_json::from_str(&requests[2]).expect("the request JSON");
    let messages = body["messages"].as_array().expect("the messages array");
    let roles: Vec<&str> = messages
        .iter()
        .map(|m| m["role"].as_str().expect("every message has a role"))
        .collect();
    assert_eq!(
        roles,
        [
            "developer",
            "user",
            "user",
            "user",
            "assistant",
            "user",
            "assistant",
            "user"
        ],
        "the cut reply, the automatic continue and the answer sit between the two prompts"
    );
    assert_eq!(messages[4]["content"], json!("cut here"));
    assert_eq!(messages[5]["role"], json!("user"));
    assert!(
        messages[5]["content"]
            .as_str()
            .is_some_and(|text| text.contains("take the next action now")),
        "the automatic continue carries the cut's instruction"
    );
    assert_eq!(messages[6]["content"], json!("second answer"));

    server.close_stdin();
    server.join();
}

/// The model of the auto-continue interrupt test: the first call returns a
/// cut reply; the second — the automatic continue's call — announces itself
/// on the gate and holds until the test releases it, which it does only
/// after `session/interrupt` has landed. The model holds the worker's stop
/// flag so the test can prove the turn ends as interrupted even though the
/// call it was waiting on completed.
struct CutHoldModel {
    calls: usize,
    requests: Arc<Mutex<Vec<String>>>,
    gate: Arc<Gate>,
}

impl Model for CutHoldModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(request.to_string());
        self.calls += 1;
        if self.calls == 1 {
            return Ok(Turn {
                content: vec![Block::Text("cut here".to_string())],
                stop_reason: "length".to_string(),
                usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
            });
        }
        // The continued call: announce it, then hold. The bounded wait keeps
        // a failed test from hanging the suite, like [`GatedScriptModel`].
        let _ = self.gate.entry_tx.send(request.to_string());
        let guard = self.gate.go_rx.lock().unwrap_or_else(|p| p.into_inner());
        let _ = guard.recv_timeout(Duration::from_secs(25));
        Ok(text_turn("continued"))
    }
}

/// (d) Stop during the continued request: the turn ends as interrupted and
/// the loop goes on no further — no third request, no second continue.
#[test]
fn a_stop_during_the_continued_request_ends_the_turn_interrupted() {
    let dir = workspace("serve-cut-interrupt");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let (gate, entry_rx, go_tx) = make_gate(&[]);
    let factory_requests = Arc::clone(&requests);
    let factory_gate = Arc::clone(&gate);
    let mut server = spawn_with_factory(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(CutHoldModel {
                calls: 0,
                requests: Arc::clone(&factory_requests),
                gate: Arc::clone(&factory_gate),
            }) as Box<dyn Model>
        }),
        Arc::clone(&requests),
        Arc::clone(&interrupted),
        dir.join("sessions"),
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 2, "s1", "one");
    // The cut reply landed and the turn went on by itself: the continued
    // call is in flight and holding.
    let _entry = recv_entry(&entry_rx);

    // Stop during the continued request; the answer goes out right away.
    server.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));
    // Collect every frame up to the interrupt's answer: the events of the
    // cut reply and the automatic continue it logged land here too.
    let mut frames = Vec::new();
    loop {
        let frame = server.recv();
        let answered = frame.get("id") == Some(&json!(3));
        frames.push(frame);
        if answered {
            break;
        }
    }
    let answer = frames.last().cloned().expect("the interrupt answer");
    assert_eq!(answer["result"], json!({}), "the interrupt answers {{}}: {answer}");

    // Release the held call: it completes, and the loop's stop check ends
    // the turn as interrupted instead of going on.
    go_tx.send(()).expect("the release");
    frames.extend(collect_until_idle(&server, "s1"));

    let turn_ends: Vec<Value> = frames
        .iter()
        .filter(|f| f["method"] == json!("session.event"))
        .filter(|f| f["params"]["event"]["type"] == json!("turn/end"))
        .map(|f| f["params"]["event"]["data"].clone())
        .collect();
    assert_eq!(turn_ends.len(), 1, "the turn ends exactly once: {turn_ends:?}");
    assert_eq!(
        turn_ends[0]["reason"]["kind"], json!("aborted"),
        "the turn ends as interrupted"
    );
    // The one automatic continue of the cut reply was logged before the
    // interrupt; no further continue follows the interrupted call.
    let continues: Vec<Value> = frames
        .iter()
        .filter(|f| f["method"] == json!("session.event"))
        .filter(|f| f["params"]["event"]["type"] == json!("user/message"))
        .filter(|f| {
            f["params"]["event"]["data"]["source"]["kind"] == json!("auto-continue")
        })
        .map(|f| f["params"]["event"]["data"].clone())
        .collect();
    assert_eq!(continues.len(), 1, "one automatic continue, none after the stop");
    let req = server.request_log();
    assert_eq!(req.len(), 2, "the cut reply and its continued call, no third: {req:#?}");

    server.close_stdin();
    server.join();
}

/// (e) A session with one automatic continue, resumed from its log: the
/// next request is byte-identical to the live process's — the replay
/// rebuilds the automatic continue like any user message.
#[test]
fn a_session_with_one_auto_continue_resumes_with_the_same_request_bytes() {
    let dir = workspace("serve-resume-auto-continue");
    let root_a = dir.join("sessions");
    let root_c = dir.join("sessions-c");

    // A: one prompt — the cut reply, the automatic continue, the answer —
    // then the process ends.
    let mut server_a =
        spawn_server(vec![cut_turn("cut here"), text_turn("first answer")], root_a.clone());
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 2, "s1", "one");
    wait(&server_a, 3, "s1");
    collect_until_idle(&server_a, "s1");
    let req_a = server_a.request_log();
    assert_eq!(req_a.len(), 2, "the cut turn went on by itself: {req_a:#?}");
    server_a.close_stdin();
    server_a.join();
    let id_a = only_session_id(&root_a);

    // C: the reference — the same first prompt in one process, then the
    // second prompt. Its second request is the bytes B must reproduce.
    let mut script_c = vec![cut_turn("cut here"), text_turn("first answer")];
    script_c.push(text_turn("second answer"));
    let mut server_c = spawn_server(script_c, root_c.clone());
    initialize(&mut server_c, &dir, false);
    prompt(&server_c, 2, "s1", "one");
    wait(&server_c, 3, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 4, "s1", "two");
    wait(&server_c, 5, "s1");
    collect_until_idle(&server_c, "s1");
    let req_c = server_c.request_log();
    assert_eq!(req_c.len(), 3, "C sent three model requests: {req_c:#?}");
    server_c.close_stdin();
    server_c.join();

    // B: resume A's log, then the second prompt.
    let mut server_b = spawn_server(vec![text_turn("second answer-b")], root_a.clone());
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&server_b, 2, &id_a, "two");
    wait(&server_b, 3, &id_a);
    drain_until_response(&server_b, 3);
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    server_b.close_stdin();
    server_b.join();

    // The resumed request equals the reference's, apart from the wall clock
    // of the opening's time-context line.
    assert_eq!(
        normalize_time_line(&req_b[0]),
        normalize_time_line(&req_c[2]),
        "the resumed request differs from the reference"
    );
    // The request carries the cut reply and the automatic continue the
    // replay rebuilt from the log.
    assert!(
        req_b[0].contains("cut here"),
        "the resumed request carries the cut reply"
    );
    assert!(
        req_b[0].contains("take the next action now"),
        "the resumed request carries the automatic continue"
    );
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
    assert_eq!(
        frame["params"]["canGrantTurn"],
        json!(false),
        "a write ask is never covered by a turn grant: {frame}"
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

// ---------------------------------------------------------------------------
// 3a. The warning of the approval card: a system-changing bash command
// ---------------------------------------------------------------------------

/// The warning field of the ask: a bash command that changes the NVIDIA
/// driver carries `SystemChange::warning` in params. The command is text
/// only — the undefined `$DRIVER_VAR` makes the judge defer (an ask goes
/// out), and the test rejects it, so nothing ever runs. The session's
/// first driver-change call is stopped once (deny.system-change-first-try)
/// without an ask on the wire, so the script burns that first try and the
/// second call is the one that carries the warning.
#[test]
fn a_bash_command_that_changes_the_driver_carries_the_warning() {
    let dir = workspace("serve-approval-warning-driver");
    let mut server = spawn_server(
        vec![
            bash_escalation_turn("call-driver-first", "apt install -y nvidia-driver-$DRIVER_VAR"),
            bash_escalation_turn("call-driver", "apt install -y nvidia-driver-$DRIVER_VAR"),
            text_turn("done"),
        ],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "s1", "install the driver");
    wait(&server, 3, "s1");

    // The status and the receipt come first.
    let frame = server.recv();
    assert_eq!(frame["method"], "session.status");
    let frame = server.recv();
    assert_eq!(frame["id"], json!(2));

    // The ask carries the red warning of the driver change.
    let frame = loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            break frame;
        }
    };
    assert_eq!(frame["params"]["toolName"], "bash");
    assert_eq!(
        frame["params"]["warning"],
        json!("This changes the NVIDIA driver. A local patch of the driver would be lost."),
        "the driver warning is on the wire: {frame}"
    );
    let approval_id = frame["id"].clone();

    // rejected: the command never runs, and the turn ends.
    server.send(json!({
        "jsonrpc": "2.0", "id": approval_id,
        "result": {"outcome": "rejected"},
    }));

    let mut saw_wait = false;
    while !saw_wait {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") | Some("session.event") => {}
            _ => {
                assert_eq!(frame["id"], json!(3), "the wait answer: {frame}");
                saw_wait = true;
            }
        }
    }

    server.close_stdin();
    server.join();
}

/// A plain bash command has no system change: params keep no "warning"
/// field at all. The undefined `$PLAIN_VAR` makes the judge defer, so the
/// ask goes out; the test rejects it, so nothing runs.
#[test]
fn a_plain_bash_command_carries_no_warning() {
    let dir = workspace("serve-approval-warning-plain");
    let mut server = spawn_server(
        vec![bash_escalation_turn("call-plain", "ls $PLAIN_VAR"), text_turn("done")],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "s1", "list a folder");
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
    assert_eq!(frame["params"]["toolName"], "bash");
    assert!(
        frame["params"].get("warning").is_none(),
        "a plain command carries no warning field: {frame}"
    );
    let approval_id = frame["id"].clone();

    server.send(json!({
        "jsonrpc": "2.0", "id": approval_id,
        "result": {"outcome": "rejected"},
    }));

    let mut saw_wait = false;
    while !saw_wait {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") | Some("session.event") => {}
            _ => {
                assert_eq!(frame["id"], json!(3), "the wait answer: {frame}");
                saw_wait = true;
            }
        }
    }

    server.close_stdin();
    server.join();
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
// 3b. The turn grant: "Allow for this task" (canGrantTurn / allowed-turn)
// ---------------------------------------------------------------------------

/// A turn that calls `bash` with the escalation arguments. The command is
/// what makes the judge defer with a grantable rule: `$GRANT_VAR` never
/// resolves, so the judge defers `defer.escalation-target-unknown`, and the
/// turn-grant scan finds nothing dangerous in the command — the card may
/// offer the grant. (Escalated bash runs through systemd-run, which this
/// sandbox has no user bus for: the tool result is an error, and the ask
/// flow — what these tests assert — is independent of that.)
fn bash_escalation_turn(id: &str, command: &str) -> Turn {
    Turn {
        content: vec![Block::ToolCall {
            id: id.to_string(),
            name: "bash".to_string(),
            arguments: json!({
                "command": command,
                "description": "the test's escalated command",
                "sandbox_permissions": "danger-full-access",
                "justification": "the test needs a command outside the workspace",
            })
            .to_string(),
        }],
        stop_reason: "toolUse".to_string(),
        usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
    }
}

/// The model of the turn-grant tests: the factory builds one instance per
/// prompt, so `calls` counts the current turn's model calls. The mark in
/// the prompt selects the script; `hold`, when set, makes the mark's second
/// call announce itself on the gate and hold until the test releases it,
/// which keeps the turn — and its grant — open while the test acts.
struct TurnGrantModel {
    calls: usize,
    hold: Option<Arc<Gate>>,
}

impl Model for TurnGrantModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.calls += 1;
        // The mark order matters: a later turn's request carries the earlier
        // turn's mark in its history, so the later mark is checked first.
        if request.contains("COVER-MARK") {
            // One turn: two escalating bash asks; the second is covered by
            // the grant the first answer creates.
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_ONE")),
                2 => Ok(bash_escalation_turn("call-2", "ls $GRANT_VAR_TWO")),
                _ => Ok(text_turn("done")),
            }
        } else if request.contains("G2-MARK") {
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_THREE")),
                _ => Ok(text_turn("second done")),
            }
        } else if request.contains("G1-MARK") {
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_ONE")),
                2 => Ok(bash_escalation_turn("call-2", "ls $GRANT_VAR_TWO")),
                _ => Ok(text_turn("first done")),
            }
        } else if request.contains("AGAIN-MARK") {
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_THREE")),
                _ => Ok(text_turn("again done")),
            }
        } else if request.contains("STOP-MARK") {
            // Call 2 holds on the gate; the interrupt lands while it does.
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_ONE")),
                2 => {
                    let gate = self.hold.as_ref().expect("the stop test has a gate");
                    let _ = gate.entry_tx.send(request.to_string());
                    let guard = gate.go_rx.lock().unwrap_or_else(|p| p.into_inner());
                    // Safety net: a failed test releases nothing; the bounded
                    // wait lets the worker finish and the suite move on.
                    let _ = guard.recv_timeout(Duration::from_secs(25));
                    Ok(text_turn("held done"))
                }
                _ => Ok(text_turn("stop done")),
            }
        } else if request.contains("ERR-MARK") {
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_ONE")),
                _ => Err("model exploded".to_string()),
            }
        } else if request.contains("S1-MARK") {
            // Call 2 holds on the gate: s1's turn — and its grant — stay
            // open while s2 asks.
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_ONE")),
                2 => {
                    let gate = self.hold.as_ref().expect("the sessions test has a gate");
                    let _ = gate.entry_tx.send(request.to_string());
                    let guard = gate.go_rx.lock().unwrap_or_else(|p| p.into_inner());
                    let _ = guard.recv_timeout(Duration::from_secs(25));
                    Ok(text_turn("held done"))
                }
                _ => Ok(text_turn("s1 done")),
            }
        } else if request.contains("S2-MARK") {
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_TWO")),
                _ => Ok(text_turn("s2 done")),
            }
        } else if request.contains("DANGER-MARK") {
            // Call 2 is dangerous behind an unknown target: the judge
            // defers it (dangerous rule), and the grant rule says no.
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_ONE")),
                2 => Ok(bash_escalation_turn("call-2", "rm -rf $GRANT_VAR_TWO")),
                _ => Ok(text_turn("danger done")),
            }
        } else if request.contains("REVOKE-MARK") {
            // Ask 1 creates the grant; ask 2 is covered by it (no wire
            // request); call 3 holds on the gate so the test revokes between
            // the covered call and the next ask; ask 3 then asks again.
            match self.calls {
                1 => Ok(bash_escalation_turn("call-1", "ls $GRANT_VAR_ONE")),
                2 => Ok(bash_escalation_turn("call-2", "ls $GRANT_VAR_TWO")),
                3 => {
                    let gate = self.hold.as_ref().expect("the revoke test has a gate");
                    let _ = gate.entry_tx.send(request.to_string());
                    let guard = gate.go_rx.lock().unwrap_or_else(|p| p.into_inner());
                    let _ = guard.recv_timeout(Duration::from_secs(25));
                    Ok(bash_escalation_turn("call-3", "ls $GRANT_VAR_THREE"))
                }
                _ => Ok(text_turn("revoke done")),
            }
        } else {
            Err(format!("the test never marks a prompt: {request}"))
        }
    }
}

/// A turn-grant server: one factory per prompt, the model of the marks
/// above. Returns the server and the handles the tests drain with.
struct TurnGrantServer {
    server: Server,
    entry_rx: Option<Receiver<String>>,
    go_tx: Option<Sender<()>>,
}

fn spawn_turn_grant_server(
    port: u16,
    dir: &Path,
    hold: bool,
) -> TurnGrantServer {
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let (gate, entry_rx, go_tx) = make_gate(&[]);
    let hold_gate = if hold { Some(Arc::clone(&gate)) } else { None };
    let server = spawn_with_factory(
        format!("http://127.0.0.1:{port}/v1"),
        Arc::new(move || {
            Box::new(TurnGrantModel {
                calls: 0,
                hold: hold_gate.clone(),
            }) as Box<dyn Model>
        }),
        Arc::clone(&requests),
        Arc::clone(&interrupted),
        dir.join("sessions"),
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    TurnGrantServer {
        server,
        entry_rx: if hold { Some(entry_rx) } else { None },
        go_tx: if hold { Some(go_tx) } else { None },
    }
}

/// Drains frames until the next `approval/request`, returning it. Status,
/// events and receipts on the way are ignored.
fn recv_approval_request(server: &Server) -> Value {
    loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request")
        {
            return frame;
        }
    }
}

/// Drains frames until the answer to `wait_id` arrives; counts every
/// `approval/request` seen on the way and skips the `receipt_id` receipt.
fn drain_to_wait(server: &Server, receipt_id: i64, wait_id: i64) -> usize {
    let mut requests_seen = 0;
    loop {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("approval/request") => requests_seen += 1,
            Some("session.status") | Some("session.event") => {}
            _ => {
                if frame["id"] == json!(receipt_id) {
                    continue;
                }
                assert_eq!(frame["id"], json!(wait_id), "the wait answer: {frame}");
                return requests_seen;
            }
        }
    }
}

/// The approval events of every session log under the root, in log order:
/// (type, data) for each `approval/asked` and `approval/decided`.
fn approval_log_events(root: &Path) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for log in find_session_logs(root) {
        let text = fs::read_to_string(&log).expect("the log reads");
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let event: Value = serde_json::from_str(line).expect("every line parses");
            let ty = event["type"].as_str().unwrap_or_default();
            if ty == "approval/asked" || ty == "approval/decided" {
                out.push((ty.to_string(), event["data"].clone()));
            }
        }
    }
    out
}

/// The grant covers a second ask of the same turn: the second ask never
/// goes out on the wire, its call runs, and the log's second pair says the
/// grant decided it.
#[test]
fn a_turn_grant_covers_the_second_ask_of_the_turn() {
    let dir = workspace("serve-turn-grant-cover");
    let mut tg = spawn_turn_grant_server(8094, &dir, false);
    let server = &mut tg.server;
    initialize(server, &dir, true);

    prompt(server, 2, "s1", "COVER-MARK");
    wait(server, 3, "s1");

    // The first ask: the rule says it may be covered.
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["sessionId"], "s1");
    assert_eq!(frame["params"]["toolName"], "bash");
    assert_eq!(frame["params"]["rule"], "defer.escalation-target-unknown");
    assert_eq!(
        frame["params"]["canGrantTurn"],
        json!(true),
        "the rule may cover this ask: {frame}"
    );
    let first_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": first_id,
        "result": {"outcome": "allowed-turn"},
    }));

    // The second ask never goes out: the grant covers it. Drain to the wait
    // answer; exactly one approval/request crossed the wire.
    let requests_seen = drain_to_wait(server, 2, 3);
    assert_eq!(
        requests_seen, 0,
        "the covered ask went out on the wire: {requests_seen}"
    );

    // The log carries both pairs: the creating answer is the user's, the
    // covered call is the grant's.
    let events = approval_log_events(&dir.join("sessions"));
    let asked: Vec<&Value> = events
        .iter()
        .filter(|(ty, _)| ty == "approval/asked")
        .map(|(_, data)| data)
        .collect();
    let decided: Vec<&Value> = events
        .iter()
        .filter(|(ty, _)| ty == "approval/decided")
        .map(|(_, data)| data)
        .collect();
    assert_eq!(asked.len(), 2, "both asks are logged: {events:?}");
    assert_ne!(asked[0]["id"], asked[1]["id"], "the pairs have own ids");
    assert_eq!(asked[0]["callId"], "call-1");
    assert_eq!(asked[1]["callId"], "call-2");
    assert_eq!(decided.len(), 2, "both decisions are logged: {events:?}");
    assert_eq!(decided[0]["id"], asked[0]["id"]);
    assert_eq!(decided[0]["outcome"], "allowed-once");
    assert_eq!(decided[0]["decidedBy"], "user", "the creating answer is the user's");
    assert_eq!(decided[1]["id"], asked[1]["id"]);
    assert_eq!(decided[1]["outcome"], "allowed-once");
    assert_eq!(decided[1]["decidedBy"], "turn-grant", "the grant decided the covered call");

    tg.server.close_stdin();
    tg.server.join();
}

/// The grant lives for one turn: the next turn asks again.
#[test]
fn a_turn_grant_asks_again_in_the_next_turn() {
    let dir = workspace("serve-turn-grant-next");
    let mut tg = spawn_turn_grant_server(8095, &dir, false);
    let server = &mut tg.server;
    initialize(server, &dir, true);

    // Turn 1: the first ask may be covered; the user grants the turn.
    prompt(server, 2, "s1", "G1-MARK");
    wait(server, 3, "s1");
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["canGrantTurn"], json!(true));
    let first_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": first_id,
        "result": {"outcome": "allowed-turn"},
    }));
    let requests_seen = drain_to_wait(server, 2, 3);
    assert_eq!(requests_seen, 0, "turn 1's second ask is covered");

    // Turn 2: the grant is gone with turn 1 — the session asks again.
    prompt(server, 4, "s1", "G2-MARK");
    wait(server, 5, "s1");
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["sessionId"], "s1");
    assert_eq!(
        frame["params"]["canGrantTurn"],
        json!(true),
        "the next turn asks again: {frame}"
    );
    let second_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": second_id,
        "result": {"outcome": "allowed-once"},
    }));
    drain_to_wait(server, 4, 5);

    tg.server.close_stdin();
    tg.server.join();
}

/// The grant dies when the turn is stopped: an interrupt after the grant
/// ended the turn, and the next prompt asks again.
#[test]
fn a_turn_grant_dies_when_the_turn_is_interrupted() {
    let dir = workspace("serve-turn-grant-stop");
    let mut tg = spawn_turn_grant_server(8096, &dir, true);
    let server = &mut tg.server;
    initialize(server, &dir, true);

    prompt(server, 2, "s1", "STOP-MARK");
    wait(server, 3, "s1");

    // The first ask: allowed-turn creates the grant.
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["canGrantTurn"], json!(true));
    let first_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": first_id,
        "result": {"outcome": "allowed-turn"},
    }));

    // The turn's next model call holds on the gate: the turn — and its
    // grant — are open while the test stops the session.
    let entry_rx = tg.entry_rx.as_ref().expect("the hold test has a gate");
    let _entry = recv_entry(entry_rx);

    server.send(json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));

    // The interrupt's answer proves the flag is set before the held call is
    // released: the loop then sees the stop at its boundary.
    loop {
        let frame = server.recv();
        if frame["id"] == json!(4) {
            break;
        }
    }

    let go_tx = tg.go_tx.take().expect("the hold test has a release");

    // Release the held call: the loop's stop check ends the turn as aborted.
    go_tx.send(()).expect("the release");
    let mut saw_abort = false;
    let mut saw_wait_answer = false;
    while !(saw_abort && saw_wait_answer) {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.event") => {
                if frame["params"]["event"]["type"] == json!("turn/end") {
                    assert_eq!(
                        frame["params"]["event"]["data"]["reason"]["kind"],
                        "aborted",
                        "the interrupted turn ends aborted: {frame}"
                    );
                    saw_abort = true;
                }
            }
            Some("session.status") => {}
            _ => {
                if frame["id"] == json!(3) {
                    saw_wait_answer = true;
                }
            }
        }
    }
    assert!(saw_abort && saw_wait_answer);

    // The next prompt asks again: the grant died with the interrupted turn.
    prompt(server, 5, "s1", "AGAIN-MARK");
    wait(server, 6, "s1");
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["sessionId"], "s1");
    assert_eq!(
        frame["params"]["canGrantTurn"],
        json!(true),
        "the next prompt asks again: {frame}"
    );
    let second_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": second_id,
        "result": {"outcome": "allowed-once"},
    }));
    drain_to_wait(server, 5, 6);

    tg.server.close_stdin();
    tg.server.join();
}

/// The grant dies when the turn fails: a model error ended the turn after
/// the grant, and the next prompt asks again.
#[test]
fn a_turn_grant_dies_when_the_turn_ends_with_an_error() {
    let dir = workspace("serve-turn-grant-error");
    let mut tg = spawn_turn_grant_server(8097, &dir, false);
    let server = &mut tg.server;
    initialize(server, &dir, true);

    // Turn 1: allowed-turn creates the grant; the next model call errors.
    prompt(server, 2, "s1", "ERR-MARK");
    wait(server, 3, "s1");
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["canGrantTurn"], json!(true));
    let first_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": first_id,
        "result": {"outcome": "allowed-turn"},
    }));
    drain_to_wait(server, 2, 3);

    // Turn 2: the grant is gone with the failed turn — the session asks again.
    prompt(server, 4, "s1", "AGAIN-MARK");
    wait(server, 5, "s1");
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["sessionId"], "s1");
    assert_eq!(
        frame["params"]["canGrantTurn"],
        json!(true),
        "the next prompt asks again: {frame}"
    );
    let second_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": second_id,
        "result": {"outcome": "allowed-once"},
    }));
    drain_to_wait(server, 4, 5);

    tg.server.close_stdin();
    tg.server.join();
}

/// The grant never reaches another session: s2 asks its own card while
/// s1's grant is active and s1's turn is still open.
#[test]
fn a_turn_grant_never_reaches_another_session() {
    let dir = workspace("serve-turn-grant-sessions");
    let mut tg = spawn_turn_grant_server(8098, &dir, true);
    let server = &mut tg.server;
    initialize(server, &dir, true);

    // s1: allowed-turn creates the grant; s1's next model call holds, so
    // s1's turn — and its grant — stay open.
    prompt(server, 2, "s1", "S1-MARK");
    wait(server, 3, "s1");
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["sessionId"], "s1");
    assert_eq!(frame["params"]["canGrantTurn"], json!(true));
    let first_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": first_id,
        "result": {"outcome": "allowed-turn"},
    }));
    let entry_rx = tg.entry_rx.as_ref().expect("the hold test has a gate");
    let _entry = recv_entry(entry_rx);

    // s2 asks while s1's grant is active: s2 gets its own card, not s1's
    // grant.
    prompt(server, 4, "s2", "S2-MARK");
    wait(server, 5, "s2");
    let frame = recv_approval_request(server);
    assert_eq!(
        frame["params"]["sessionId"], "s2",
        "s2 asks its own ask: {frame}"
    );
    assert_eq!(
        frame["params"]["canGrantTurn"],
        json!(true),
        "s2's own ask may be covered: {frame}"
    );
    let second_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": second_id,
        "result": {"outcome": "allowed-once"},
    }));
    drain_to_wait(server, 4, 5);

    // Release s1's held call; its turn finishes with the grant unused.
    let go_tx = tg.go_tx.take().expect("the hold test has a release");
    go_tx.send(()).expect("the release");
    loop {
        let frame = server.recv();
        if frame["id"] == json!(3) {
            break;
        }
    }

    tg.server.close_stdin();
    tg.server.join();
}

/// A dangerous command still asks while a grant is active: its card says
/// `canGrantTurn: false`, and an `allowed-turn` answer to it is rejected.
#[test]
fn a_dangerous_command_asks_even_while_a_turn_grant_is_active() {
    let dir = workspace("serve-turn-grant-danger");
    let mut tg = spawn_turn_grant_server(8099, &dir, false);
    let server = &mut tg.server;
    initialize(server, &dir, true);

    // The clean first ask: allowed-turn creates the grant.
    prompt(server, 2, "s1", "DANGER-MARK");
    wait(server, 3, "s1");
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["canGrantTurn"], json!(true));
    let first_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": first_id,
        "result": {"outcome": "allowed-turn"},
    }));

    // The dangerous ask goes out even with the grant active, and its card
    // says no grant: canGrantTurn false.
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["toolName"], "bash");
    assert_eq!(
        frame["params"]["canGrantTurn"],
        json!(false),
        "the dangerous ask is not coverable: {frame}"
    );
    // An allowed-turn answer to a false card is treated as rejected.
    let second_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": second_id,
        "result": {"outcome": "allowed-turn"},
    }));

    // The rejection rides the tool result; drain to the wait answer and
    // find it among the events.
    let mut saw_rejection = false;
    loop {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") => {}
            Some("session.event") => {
                let event = frame["params"]["event"].to_string();
                if event.contains("the user rejected escalating this command") {
                    saw_rejection = true;
                }
            }
            _ => {
                if frame["id"] == json!(2) {
                    continue;
                }
                assert_eq!(frame["id"], json!(3), "the wait answer: {frame}");
                break;
            }
        }
    }
    assert!(saw_rejection, "the rejection text rides the tool result");

    // The log: the second pair is the user's rejection, not the grant's.
    let events = approval_log_events(&dir.join("sessions"));
    let decided: Vec<&Value> = events
        .iter()
        .filter(|(ty, _)| ty == "approval/decided")
        .map(|(_, data)| data)
        .collect();
    assert_eq!(decided.len(), 2, "both asks are logged: {events:?}");
    assert_eq!(decided[0]["decidedBy"], "user");
    assert_eq!(decided[0]["outcome"], "allowed-once");
    assert_eq!(decided[1]["decidedBy"], "user", "the false card rejected, not granted");
    assert_eq!(decided[1]["outcome"], "rejected");

    tg.server.close_stdin();
    tg.server.join();
}

/// Revoke drops the grant at once: the covered ask runs while the grant is
/// active, then `approval/revoke` clears it, and the next covered ask asks
/// again. Revoking a session with no active grant is not an error, as an
/// interrupt of an idle session is not.
#[test]
fn a_revoke_drops_the_turn_grant_at_once() {
    let dir = workspace("serve-turn-grant-revoke");
    let mut tg = spawn_turn_grant_server(8100, &dir, true);
    let server = &mut tg.server;
    initialize(server, &dir, true);

    prompt(server, 2, "s1", "REVOKE-MARK");
    wait(server, 3, "s1");

    // The first ask: allowed-turn creates the grant.
    let frame = recv_approval_request(server);
    assert_eq!(frame["params"]["canGrantTurn"], json!(true));
    let first_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": first_id,
        "result": {"outcome": "allowed-turn"},
    }));

    // The second ask is covered: no wire request. The third model call holds
    // on the gate, which proves the covered call finished before the test
    // acts. A stray ask for the covered call would cross the wire before the
    // gate entry — the next ask below would then carry the wrong variable.
    let entry_rx = tg.entry_rx.as_ref().expect("the revoke test has a gate");
    let _entry = recv_entry(entry_rx);

    // Revoke the grant — and revoke a session that never had one: both
    // answer {}, before the held call is released.
    server.send(json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "approval/revoke",
        "params": {"sessionId": "s1"},
    }));
    server.send(json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "approval/revoke",
        "params": {"sessionId": "s2"},
    }));
    let mut saw_s1 = false;
    let mut saw_s2 = false;
    while !(saw_s1 && saw_s2) {
        let frame = server.recv();
        if frame.get("result").is_none() {
            continue;
        }
        if frame["id"] == json!(4) {
            saw_s1 = true;
        } else if frame["id"] == json!(5) {
            saw_s2 = true;
        }
    }

    // Release the held call: its ask goes out again — the grant is gone.
    let go_tx = tg.go_tx.take().expect("the revoke test has a release");
    go_tx.send(()).expect("the release");
    let frame = recv_approval_request(server);
    assert_eq!(
        frame["params"]["rule"], "defer.escalation-target-unknown",
        "the ask after the revoke: {frame}"
    );
    assert_eq!(
        frame["params"]["canGrantTurn"],
        json!(true),
        "the ask after the revoke is coverable again: {frame}"
    );
    let third_id = frame["id"].clone();
    server.send(json!({
        "jsonrpc": "2.0",
        "id": third_id,
        "result": {"outcome": "allowed-once"},
    }));
    drain_to_wait(server, 2, 3);

    // The log carries three pairs: the creating answer is the user's, the
    // covered call is the grant's, the ask after the revoke is the user's.
    let events = approval_log_events(&dir.join("sessions"));
    let asked: Vec<&Value> = events
        .iter()
        .filter(|(ty, _)| ty == "approval/asked")
        .map(|(_, data)| data)
        .collect();
    let decided: Vec<&Value> = events
        .iter()
        .filter(|(ty, _)| ty == "approval/decided")
        .map(|(_, data)| data)
        .collect();
    assert_eq!(asked.len(), 3, "three asks are logged: {events:?}");
    assert_eq!(asked[0]["callId"], "call-1");
    assert_eq!(asked[1]["callId"], "call-2", "the covered call is logged");
    assert_eq!(asked[2]["callId"], "call-3");
    assert_eq!(decided.len(), 3, "three decisions are logged: {events:?}");
    assert_eq!(decided[0]["decidedBy"], "user");
    assert_eq!(decided[1]["decidedBy"], "turn-grant");
    assert_eq!(decided[1]["outcome"], "allowed-once");
    assert_eq!(decided[2]["decidedBy"], "user");

    tg.server.close_stdin();
    tg.server.join();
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
    // (`session/resume` left this list in piece 10 step 4a: it is implemented
    // now, with its own tests below.)
    for (id, method) in [
        (4, "session/query"),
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
#[derive(Clone)]
struct SseScript {
    chunks: Vec<String>,
    hold: bool,
}

/// Piece 9d: one scripted connection behavior. `Sse` is the scripted
/// response; `Drop` reads the request and closes without answering (the
/// client sees the stream end before a status line — a retryable failure);
/// `Status` answers with a non-200 code and a body the client excerpts.
#[derive(Clone)]
enum Behavior {
    Sse(SseScript),
    Drop,
    Status { code: u16, reason: &'static str, body: String },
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

/// The 2026-12-26 task: one tool-call delta piece. The first delta of an
/// index carries the id and the name; later deltas carry only their piece of
/// the arguments.
fn tool_call_chunk(index: i64, id: Option<&str>, name: Option<&str>, arguments: &str) -> String {
    let mut function = json!({});
    if let Some(name) = name {
        function["name"] = json!(name);
    }
    function["arguments"] = json!(arguments);
    let mut call = json!({"index": index, "function": function});
    if let Some(id) = id {
        call["id"] = json!(id);
    }
    sse_line(&json!({"choices": [{"delta": {"tool_calls": [call]}, "finish_reason": null}]}))
}

/// The 2026-12-26 task: the session log without the fields that vary run to
/// run — the header (session id, created time, cwd), every event's `time`,
/// the message ids, and the workspace path (the runtime-context message, the
/// tool result's `<path>` and the context parts' labels all carry it). What
/// remains must be identical between two runs of the same turn.
fn normalize_log(path: &Path, cwd: &Path) -> Vec<Value> {
    let text = fs::read_to_string(path).expect("the session log");
    let cwd_str = cwd.to_string_lossy().into_owned();
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.replace(&cwd_str, "<cwd>");
        let mut value: Value = serde_json::from_str(&line).expect("a log line parses");
        if value.get("type").and_then(Value::as_str) == Some("session") {
            continue;
        }
        if let Some(obj) = value.as_object_mut() {
            obj.remove("time");
        }
        if let Some(data) = value.get_mut("data").and_then(Value::as_object_mut) {
            data.remove("id");
            if let Some(message) = data.get_mut("message").and_then(Value::as_object_mut) {
                message.remove("id");
            }
            // The time-context message carries the sampling instant, which
            // can cross a second between the two runs: it is environment,
            // not session content.
            if data.get("source").and_then(|s| s.get("kind")).and_then(Value::as_str)
                == Some("time-context")
            {
                data.insert("content".into(), json!([]));
            }
        }
        out.push(value);
    }
    out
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
    /// Every request body the server received, in order.
    requests: Arc<Mutex<Vec<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl ModelServer {
    fn spawn(scripts: Vec<SseScript>) -> ModelServer {
        ModelServer::spawn_behaviors(scripts.into_iter().map(Behavior::Sse).collect())
    }

    /// Piece 9d: the same server with per-connection failure behaviors, so
    /// the retry tests can script drops and error statuses between good
    /// responses.
    fn spawn_behaviors(behaviors: Vec<Behavior>) -> ModelServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the model server");
        let port = listener.local_addr().expect("the port").port();
        let base_url = format!("http://127.0.0.1:{port}/v1");
        let behaviors = Arc::new(Mutex::new(VecDeque::from(behaviors)));
        let connections = Arc::new(AtomicUsize::new(0));
        let client_dropped = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let shared = (
            Arc::clone(&behaviors),
            Arc::clone(&connections),
            Arc::clone(&client_dropped),
            Arc::clone(&shutdown),
            Arc::clone(&requests),
        );
        let thread = thread::spawn(move || {
            let (behaviors, connections, client_dropped, shutdown, requests) = shared;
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
                        let behavior = behaviors
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .pop_front();
                        let Some(behavior) = behavior else { break };
                        serve_one(
                            &mut stream,
                            behavior,
                            &client_dropped,
                            &shutdown,
                            &requests,
                        );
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
            requests,
            thread: Some(thread),
        }
    }

    /// How many model calls the server has accepted.
    fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Every request body the server received, in order.
    fn request_log(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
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

/// Serve one connection by behavior: read the request and record it, then
/// answer with the scripted SSE (close, or hold and watch for the client's
/// drop), close without answering, or write a non-200 status and body.
fn serve_one(
    stream: &mut TcpStream,
    behavior: Behavior,
    client_dropped: &AtomicBool,
    shutdown: &AtomicBool,
    requests: &Arc<Mutex<Vec<String>>>,
) {
    let request = read_request(stream);
    requests
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(request);
    match behavior {
        Behavior::Drop => {
            // Piece 9d: close without answering. The client's read ends
            // before a status line — the failure the retry schedule answers.
            // Returning drops the stream: the connection closes.
        }
        Behavior::Status { code, reason, body } => {
            let head = format!(
                "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
        Behavior::Sse(script) => {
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
            // Hold: keep the connection open until the client drops it (an
            // interrupt) or the test ends. A read that returns 0 or errors
            // is the client's close.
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
    }
}

/// Read one HTTP request: the headers up to the blank line, then the body the
/// Content-Length names. The server does not parse it; it returns the body so
/// tests can compare requests, and drains it so the client's write completes
/// and the socket is clean.
fn read_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") && buf.len() < 65536 {
        match stream.read(&mut byte) {
            Ok(0) | Err(_) => return String::new(),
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
    let mut body = Vec::with_capacity(content_length);
    while remaining > 0 {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let n = n.min(remaining);
                body.extend_from_slice(&chunk[..n]);
                remaining -= n;
            }
        }
    }
    String::from_utf8_lossy(&body).into_owned()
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

/// The 2026-12-26 task: a tool call's arguments stream out as `"tool-args"`
/// deltas like every other kind, and the session log is the same with and
/// without them — the pieces are transient, the log carries the reassembled
/// call. One turn over two servers: a `read` call whose arguments arrive in
/// three pieces, then a text turn that closes it.
#[test]
fn tool_args_pieces_go_out_as_deltas_and_the_log_stays_the_same() {
    let script = || {
        vec![
            SseScript {
                chunks: vec![
                    tool_call_chunk(0, Some("call_1"), Some("read"), ""),
                    tool_call_chunk(0, None, None, "{\"file_"),
                    tool_call_chunk(0, None, None, "path\":\"seed.txt"),
                    tool_call_chunk(0, None, None, "\"}"),
                    final_chunk("tool_calls"),
                    SSE_DONE.to_string(),
                ],
                hold: false,
            },
            SseScript {
                chunks: vec![text_chunk("done"), final_chunk("stop"), SSE_DONE.to_string()],
                hold: false,
            },
        ]
    };

    // Run A: deltas on.
    let dir_a = workspace("serve-gauge-args-deltas");
    fs::write(dir_a.join("seed.txt"), "seed content\n").expect("seed.txt");
    let server_a = ModelServer::spawn(script());
    let mut client_a = spawn_server_live(server_a.base_url.clone(), dir_a.join("sessions"));
    initialize_with_deltas(&mut client_a, &dir_a, false, true);
    prompt(&client_a, 2, "s1", "read the seed");
    let frames_a = collect_until_idle(&client_a, "s1");

    // The name went out once, then every arguments piece as "tool-args";
    // joined, they are the call's arguments.
    let mut saw_tool = false;
    let mut args = String::new();
    for frame in &frames_a {
        if frame["method"] == json!("session.delta") {
            match frame["params"]["kind"].as_str().unwrap_or("") {
                "tool" => saw_tool = true,
                "tool-args" => args.push_str(frame["params"]["text"].as_str().unwrap_or("")),
                _ => {}
            }
        }
    }
    assert!(saw_tool, "the tool name went out as a delta: {frames_a:?}");
    assert_eq!(args, "{\"file_path\":\"seed.txt\"}", "the joined tool-args deltas");

    // The pieces are transient: the log carries the reassembled call, never
    // a "tool-args" notification.
    let contents_a = fs::read_to_string(find_session_log(&dir_a.join("sessions"))).expect("the log");
    assert!(
        !contents_a.contains("tool-args"),
        "the log carries no tool-args notification"
    );
    let norm_a = normalize_log(&find_session_log(&dir_a.join("sessions")), &dir_a);
    let reassembled = norm_a.iter().find_map(|event| {
        let message = event.get("data")?.get("message")?;
        let blocks = message.get("content")?.as_array()?;
        blocks
            .iter()
            .find(|block| block["type"] == json!("tool-call"))
            .cloned()
    });
    let reassembled = reassembled.expect("the log carries the tool call");
    assert_eq!(
        reassembled["arguments"],
        json!("{\"file_path\":\"seed.txt\"}"),
        "the log carries the reassembled arguments"
    );

    client_a.close_stdin();
    client_a.join();

    // Run B: deltas off — the same turn on a second server.
    let dir_b = workspace("serve-gauge-args-off");
    fs::write(dir_b.join("seed.txt"), "seed content\n").expect("seed.txt");
    let server_b = ModelServer::spawn(script());
    let mut client_b = spawn_server_live(server_b.base_url.clone(), dir_b.join("sessions"));
    initialize(&mut client_b, &dir_b, false);
    prompt(&client_b, 2, "s1", "read the seed");
    collect_until_idle(&client_b, "s1");
    client_b.close_stdin();
    client_b.join();

    // The two logs are the same, minus the fields that vary run to run.
    let norm_b = normalize_log(&find_session_log(&dir_b.join("sessions")), &dir_b);
    assert_eq!(
        norm_a, norm_b,
        "the session log is the same with and without the deltas"
    );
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
    // The socket was dropped: the server sees the client's close only in its
    // 20 ms read loop, so wait (bounded) for the flag instead of asserting at once.
    let drop_deadline = Instant::now() + Duration::from_secs(5);
    while !server.client_dropped.load(Ordering::SeqCst) && Instant::now() < drop_deadline {
        thread::sleep(Duration::from_millis(5));
    }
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

// ---------------------------------------------------------------------------
// Piece 10 step 4a: session/list, session/events, session/resume
// ---------------------------------------------------------------------------

/// Sends `session/resume` and returns its answer frame, draining the
/// notifications the resume streams first (the closers, the open step and
/// turn closing, the writer's own events).
fn resume(server: &Server, id: i64, session: &str) -> Value {
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/resume",
        "params": {"sessionId": session},
    }));
    loop {
        let frame = server.recv();
        if frame.get("id") == Some(&json!(id)) {
            return frame;
        }
    }
}

/// Collects the `session.event` notifications up to and including the
/// frame with `id`, returning the events in wire order.
fn resume_events(server: &Server, id: i64, session: &str) -> Vec<Value> {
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
        if frame.get("method").and_then(Value::as_str) == Some("session.event")
            && let Some(event) = frame["params"].get("event").cloned()
        {
            events.push(event);
        }
    }
}

/// Receives frames until the one with `id` arrives (the resume's trailing
/// idle notification must not cut this short: it belongs to the resume's
/// own follow-up, before the prompt ran).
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

/// The wall clock of the opening's time-context line: two processes'
/// openings can differ by a second, so the byte-identity comparisons
/// normalize exactly that one line and compare everything else byte for
/// byte.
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

/// The session id of the only log under a fresh root: the writer names the
/// session directory `session-<uuid>` and the header id matches. A resume
/// finds a log by that id, not by the client's prompt key.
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
    let name = sessions[0]
        .file_name()
        .expect("the file name")
        .to_string_lossy()
        .into_owned();
    let (id, _, _) = dsh_agent::session_store::read_header(&sessions[0].join("session.v4.jsonl"))
        .expect("the session header");
    assert_eq!(id, name, "the header id is the session directory name");
    id
}

/// Writes one hand-crafted session log under `root/<key>/<dir>/`, each line
/// JSON plus a newline, and returns the path. `tail` is written without a
/// newline: the half-written line of a killed writer.
fn write_log(root: &Path, key: &str, dir: &str, lines: &[Value], tail: Option<&str>) -> PathBuf {
    let dir = root.join(key).join(dir);
    fs::create_dir_all(&dir).expect("the session directory");
    let path = dir.join("session.v4.jsonl");
    let mut text = String::new();
    for line in lines {
        text.push_str(&serde_json::to_string(line).expect("the line serializes"));
        text.push('\n');
    }
    if let Some(tail) = tail {
        text.push_str(tail);
    }
    fs::write(&path, text).expect("the log writes");
    path
}

/// The header line of a hand-crafted log.
fn header_line(id: &str, created_at: u64, cwd: &Path) -> Value {
    json!({
        "type": "session", "version": 4, "id": id,
        "createdAt": created_at, "cwd": cwd.to_string_lossy(),
        "isSeeded": false, "delegationDepth": 0,
    })
}

/// One turn of the plain byte-identity script: a reasoning block plus a
/// `read` of `seed.txt` (a relative path, so the two processes' arguments
/// and results are identical), then the tool turn.
fn read_then_text_turns() -> Vec<Turn> {
    vec![
        Turn {
            content: vec![
                Block::Reasoning("I should read the seed file.".to_string()),
                Block::ToolCall {
                    id: "call-read-1".to_string(),
                    name: "read".to_string(),
                    arguments: "{\"file_path\":\"seed.txt\"}".to_string(),
                },
            ],
            stop_reason: "toolUse".to_string(),
            usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
        },
        text_turn("I read it"),
    ]
}

/// The write turn of the plain script: `other.txt` exists on disk and was
/// never read, so the tool refuses in every process with the same error —
/// a deterministic result for the conversation.
fn write_refused_then_done_turns() -> Vec<Turn> {
    vec![
        Turn {
            content: vec![
                Block::Reasoning("Now I will write the note.".to_string()),
                Block::ToolCall {
                    id: "call-write-1".to_string(),
                    name: "write".to_string(),
                    arguments: "{\"file_path\":\"other.txt\",\"content\":\"x\"}".to_string(),
                },
            ],
            stop_reason: "toolUse".to_string(),
            usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
        },
        text_turn("tried to write"),
        Turn {
            content: vec![
                Block::Reasoning("Nothing left to do.".to_string()),
                Block::Text("done".to_string()),
            ],
            stop_reason: "stop".to_string(),
            usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
        },
    ]
}

/// A turn with the given content and a fixed usage.
fn usage_turn(content: Vec<Block>, usage: Value, stop: &str) -> Turn {
    Turn {
        content,
        stop_reason: stop.to_string(),
        usage,
    }
}

/// A `read` tool-call turn of one big file.
fn read_big_turn(file: &str, call_id: &str, usage: Value) -> Turn {
    usage_turn(
        vec![Block::ToolCall {
            id: call_id.to_string(),
            name: "read".to_string(),
            arguments: format!("{{\"file_path\":\"{file}\"}}"),
        }],
        usage,
        "toolUse",
    )
}

#[test]
fn resume_replays_the_log_and_the_next_request_matches_the_original_process() {
    // One workspace, three servers: A runs three prompts and dies; C runs
    // the same four prompts without any resume; B resumes A's log and runs
    // the fourth prompt. B's fourth request must be the fourth request C
    // would have sent: the replay rebuilt the conversation exactly.
    let dir = workspace("serve-resume-plain");
    fs::write(dir.join("seed.txt"), "seed content\nline two\n").expect("seed.txt");
    fs::write(dir.join("other.txt"), "do not touch\n").expect("other.txt");
    let root_a = dir.join("sessions");
    let root_c = dir.join("sessions-c");

    let plain_script = || {
        let mut script = read_then_text_turns();
        script.extend(write_refused_then_done_turns());
        script
    };

    // A: three prompts, then the process ends.
    let mut server_a = spawn_server(plain_script(), root_a.clone());
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 1, "s1", "first");
    wait(&server_a, 2, "s1");
    collect_until_idle(&server_a, "s1");
    prompt(&server_a, 3, "s1", "second");
    wait(&server_a, 4, "s1");
    collect_until_idle(&server_a, "s1");
    prompt(&server_a, 5, "s1", "third");
    wait(&server_a, 6, "s1");
    collect_until_idle(&server_a, "s1");
    let req_a = server_a.request_log();
    assert_eq!(req_a.len(), 5, "A sent five model requests: {req_a:#?}");
    server_a.close_stdin();
    server_a.join();
    let id_a = only_session_id(&root_a);

    // C: the same four prompts in one process, the reference.
    let mut script_c = plain_script();
    script_c.push(text_turn("fourth"));
    let mut server_c = spawn_server(script_c, root_c.clone());
    initialize(&mut server_c, &dir, false);
    prompt(&server_c, 1, "s1", "first");
    wait(&server_c, 2, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 3, "s1", "second");
    wait(&server_c, 4, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 5, "s1", "third");
    wait(&server_c, 6, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 7, "s1", "fourth");
    wait(&server_c, 8, "s1");
    collect_until_idle(&server_c, "s1");
    let req_c = server_c.request_log();
    assert_eq!(req_c.len(), 6, "C sent six model requests: {req_c:#?}");
    server_c.close_stdin();
    server_c.join();

    // B: resume A's log, then the fourth prompt.
    let mut server_b = spawn_server(vec![text_turn("fourth-b")], root_a.clone());
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&server_b, 2, &id_a, "fourth");
    wait(&server_b, 3, &id_a);
    drain_until_response(&server_b, 3);
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    server_b.close_stdin();
    server_b.join();

    // The fourth request of the resumed process equals the fourth request
    // of the process that never resumed — apart from the wall clock of the
    // opening's time-context line, which is normalized.
    assert_eq!(
        normalize_time_line(&req_b[0]),
        normalize_time_line(&req_c[5]),
        "the resumed fourth request differs from the reference"
    );
    // The conversation really carries the replayed turns: the refused
    // write's error and the read's content are both in it.
    assert!(
        req_b[0].contains("file has not been read"),
        "the resumed request carries the replayed tool result"
    );
    assert!(
        req_b[0].contains("seed content"),
        "the resumed request carries the replayed read result"
    );
    // And the final answers: dsh appends every reply to the session before
    // the turn ends, so the next prompt's request — the resumed one
    // included — carries the assistant messages of the prior prompts.
    let body_b: Value = serde_json::from_str(&req_b[0]).expect("B's request JSON");
    let messages_b = body_b["messages"].as_array().expect("the messages array");
    let answers_b: Vec<&str> = messages_b
        .iter()
        .filter(|m| m["role"] == json!("assistant"))
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(
        answers_b,
        ["I read it", "tried to write", "done"],
        "the resumed request carries every final answer of the prior prompts"
    );
}

#[test]
fn fork_before_a_turn_matches_the_original_request() {
    // The fork variant: A runs three prompts (one model request each) and
    // dies; B forks A's session just before turn 3, resumes the fork and
    // sends the same third prompt. B's request must be A's third request,
    // byte for byte: the copy carries everything before the turn and the
    // existing resume replays it exactly. The original log is only read.
    let dir = workspace("serve-fork-plain");
    let root = dir.join("sessions");

    // A: three prompts, then the process ends.
    let mut server_a = spawn_server(
        vec![text_turn("one"), text_turn("two"), text_turn("three")],
        root.clone(),
    );
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 1, "s1", "first");
    wait(&server_a, 2, "s1");
    collect_until_idle(&server_a, "s1");
    prompt(&server_a, 3, "s1", "second");
    wait(&server_a, 4, "s1");
    collect_until_idle(&server_a, "s1");
    prompt(&server_a, 5, "s1", "third");
    wait(&server_a, 6, "s1");
    collect_until_idle(&server_a, "s1");
    let req_a = server_a.request_log();
    assert_eq!(req_a.len(), 3, "A sent three model requests: {req_a:#?}");
    server_a.close_stdin();
    server_a.join();
    let id_a = only_session_id(&root);
    let log_a =
        dsh_agent::session_store::find_session_log(&root, &id_a).expect("the original log");
    let bytes_before = fs::read(&log_a).expect("the original log reads");

    // B: the fork request — answered by the reader directly — then the
    // resume of the fork and the same third prompt.
    let mut server_b = spawn_server(vec![text_turn("third-b")], root.clone());
    initialize(&mut server_b, &dir, false);
    server_b.send(json!({
        "jsonrpc": "2.0", "id": 10, "method": "session/fork",
        "params": {"sessionId": id_a, "turn": 3},
    }));
    let fork_frame = loop {
        let frame = server_b.recv();
        if frame.get("id") == Some(&json!(10)) {
            break frame;
        }
    };
    assert!(
        fork_frame.get("error").is_none(),
        "the fork answers with an error: {fork_frame}"
    );
    let id_fork = fork_frame["result"]["sessionId"]
        .as_str()
        .expect("the fork result carries the new id")
        .to_string();
    assert_ne!(id_fork, id_a, "the fork carries a fresh id");
    // The original log is only read: its bytes are the same after the fork.
    let bytes_after = fs::read(&log_a).expect("the original log reads");
    assert_eq!(
        bytes_before, bytes_after,
        "the fork only reads the original log"
    );
    // The fork's header carries the parent session.
    let fork_log =
        dsh_agent::session_store::find_session_log(&root, &id_fork).expect("the fork log");
    let fork_header: Value = {
        let text = fs::read_to_string(&fork_log).expect("the fork log reads");
        let line = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .expect("the fork log has a header");
        serde_json::from_str(line).expect("the header parses")
    };
    assert_eq!(fork_header["id"], json!(id_fork), "the fork header's id");
    assert_eq!(
        fork_header["parentSession"],
        json!(id_a),
        "the fork header carries the parent"
    );

    // The resume of the fork, then the same third prompt.
    let frame = resume(&server_b, 11, &id_fork);
    assert_eq!(frame["result"], json!({}), "the resume answers {}: {frame}", frame);
    prompt(&server_b, 12, &id_fork, "third");
    wait(&server_b, 13, &id_fork);
    drain_until_response(&server_b, 13);
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    server_b.close_stdin();
    server_b.join();

    // B's request is A's third request, byte for byte: the copy cut before
    // turn 3 replays to the same conversation the third request saw.
    assert_eq!(
        req_b[0], req_a[2],
        "the forked third request differs from the original third request"
    );
}

#[test]
fn fork_errors_create_nothing() {
    // One session with one turn, then three failed fork requests: turn 1 is
    // below the cut floor, a turn that does not exist and an unknown session
    // each answer an error. The number of session logs under the root does
    // not change: a failed fork creates nothing.
    let dir = workspace("serve-fork-errors");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![text_turn("one")], root.clone());
    initialize(&mut server, &dir, false);
    prompt(&server, 1, "s1", "first");
    wait(&server, 2, "s1");
    collect_until_idle(&server, "s1");
    let id = only_session_id(&root);

    let send_fork = |server: &Server, params: Value, req_id: i64| -> Value {
        server.send(json!({
            "jsonrpc": "2.0", "id": req_id, "method": "session/fork",
            "params": params,
        }));
        loop {
            let frame = server.recv();
            if frame.get("id") == Some(&json!(req_id)) {
                return frame;
            }
        }
    };

    // Turn 1: below the cut floor.
    let frame = send_fork(&server, json!({"sessionId": id, "turn": 1}), 10);
    assert!(frame.get("error").is_some(), "turn 1 answers an error: {frame}");
    assert_eq!(
        frame["error"]["message"], "session/fork: turn must be 2 or more",
        "the error names the floor"
    );
    only_session_id(&root);

    // A turn that does not exist: the error names the turn.
    let frame = send_fork(&server, json!({"sessionId": id, "turn": 99}), 11);
    let message = frame["error"]["message"]
        .as_str()
        .expect("the error message");
    assert!(
        message.starts_with("session/fork: "),
        "the error carries the method name: {message}"
    );
    assert!(message.contains("99"), "the error names the turn: {message}");
    only_session_id(&root);

    // An unknown session: the error names the root walk.
    let frame = send_fork(
        &server,
        json!({"sessionId": "session-no-such-session", "turn": 3}),
        12,
    );
    let message = frame["error"]["message"]
        .as_str()
        .expect("the error message");
    assert!(
        message.starts_with("session/fork: "),
        "the error carries the method name: {message}"
    );
    assert!(
        message.contains("session-no-such-session"),
        "the error names the session: {message}"
    );
    only_session_id(&root);

    server.close_stdin();
    server.join();
}

#[test]
fn resume_after_compaction_replays_the_checkpoint_and_the_next_request_matches() {
    // The compaction variant: A's second turn compacts at its second call
    // (the compactor is per prompt: the first call prices the basis at 3000
    // input tokens, the second call's pre-check is above the trigger), so
    // the log carries a `compaction/summary`. B resumes that log and runs a
    // fourth prompt; its request must equal C's fourth request — the replay
    // spliced the same checkpoint the in-process compactor built. The
    // summary answers come from a test SSE server; the model is scripted.
    let dir = workspace("serve-resume-compact");
    // The results are big enough that the tail budget keeps only the last
    // tool pair: the second prompt sits inside the compacted range, so the
    // checkpoint's block carries it (piece 9b).
    let big = format!("{}{}\n", "x".repeat(20_000), "tail");
    fs::write(dir.join("big1.txt"), &big).expect("big1.txt");
    fs::write(dir.join("big2.txt"), &big).expect("big2.txt");
    let root_a = dir.join("sessions");
    let root_c = dir.join("sessions-c");
    let compact_at = 2000u64;

    // The script: turn 1 reads two big files and answers. Turn 2's first
    // call reads big1 with the usage that prices the next call above the
    // trigger; its second call is the compacted one. Turn 3 is cheap.
    let small = json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15});
    let priced = json!({"inputTokens": 3000, "outputTokens": 5, "totalTokens": 3005});
    let compact_script = || vec![
        read_big_turn("big1.txt", "call-read-1", small.clone()),
        read_big_turn("big2.txt", "call-read-2", small.clone()),
        usage_turn(vec![Block::Text("both read".to_string())], small.clone(), "stop"),
        read_big_turn("big1.txt", "call-read-3", priced.clone()),
        usage_turn(vec![Block::Text("second done".to_string())], small.clone(), "stop"),
        usage_turn(vec![Block::Text("third".to_string())], small.clone(), "stop"),
    ];
    let summary_script = || vec![SseScript {
        chunks: vec![
            text_chunk("Progress: two big files were read in turn one."),
            final_chunk("stop"),
            SSE_DONE.to_string(),
        ],
        hold: false,
    }];

    // A: three prompts, one compaction, one summary call.
    let model_a = ModelServer::spawn(summary_script());
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let interrupted_a = Arc::new(AtomicBool::new(false));
    let factory_a = {
        let script = Arc::new(Mutex::new(VecDeque::from(compact_script())));
        let requests = Arc::clone(&requests_a);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_a = spawn_with_factory(
        model_a.base_url.clone(),
        factory_a,
        Arc::clone(&requests_a),
        Arc::clone(&interrupted_a),
        root_a.clone(),
        compact_at,
        // Piece 9d: the test schedule — millisecond waits.
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 1, "s1", "first");
    wait(&server_a, 2, "s1");
    collect_until_idle(&server_a, "s1");
    prompt(&server_a, 3, "s1", "second");
    wait(&server_a, 4, "s1");
    collect_until_idle(&server_a, "s1");
    prompt(&server_a, 5, "s1", "third");
    wait(&server_a, 6, "s1");
    collect_until_idle(&server_a, "s1");
    let req_a = server_a.request_log();
    assert_eq!(req_a.len(), 6, "A sent six model requests: {req_a:#?}");
    assert_eq!(
        model_a.connection_count(),
        1,
        "exactly one summary call reached the SSE server"
    );
    assert!(
        req_a[4].contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE),
        "A's compacted second-turn request carries the checkpoint"
    );
    // Piece 9b: the checkpoint carries the session's user-typed messages
    // verbatim — the second prompt, stamped with its turn; the task stays
    // out of the block because the conversation keeps it.
    assert!(
        req_a[4].contains(dsh_agent::compaction::USER_MESSAGES_HEADING),
        "A's compacted request carries the user-messages block"
    );
    assert!(
        req_a[4].contains("(turn 2) second"),
        "the block holds the second prompt verbatim: {}",
        &req_a[4][req_a[4].find(dsh_agent::compaction::USER_MESSAGES_HEADING).expect("the heading")..]
    );
    server_a.close_stdin();
    server_a.join();
    drop(model_a);
    let id_a = only_session_id(&root_a);

    // C: the same four prompts without any resume — the reference.
    let model_c = ModelServer::spawn(summary_script());
    let mut script_c = compact_script();
    script_c.push(usage_turn(
        vec![Block::Text("fourth".to_string())],
        json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
        "stop",
    ));
    let requests_c = Arc::new(Mutex::new(Vec::new()));
    let interrupted_c = Arc::new(AtomicBool::new(false));
    let factory_c = {
        let script = Arc::new(Mutex::new(VecDeque::from(script_c)));
        let requests = Arc::clone(&requests_c);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_c = spawn_with_factory(
        model_c.base_url.clone(),
        factory_c,
        Arc::clone(&requests_c),
        Arc::clone(&interrupted_c),
        root_c.clone(),
        compact_at,
        // Piece 9d: the test schedule — millisecond waits.
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_c, &dir, false);
    prompt(&server_c, 1, "s1", "first");
    wait(&server_c, 2, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 3, "s1", "second");
    wait(&server_c, 4, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 5, "s1", "third");
    wait(&server_c, 6, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 7, "s1", "fourth");
    wait(&server_c, 8, "s1");
    collect_until_idle(&server_c, "s1");
    let req_c = server_c.request_log();
    assert_eq!(req_c.len(), 7, "C sent seven model requests: {req_c:#?}");
    server_c.close_stdin();
    server_c.join();
    drop(model_c);

    // B: resume A's compacted log, then the fourth prompt. The summarizer
    // URL points at an SSE server with no scripts: any summary call would
    // fail the turn, so B's run proves the replay needed no compaction.
    let model_b = ModelServer::spawn(vec![]);
    let requests_b = Arc::new(Mutex::new(Vec::new()));
    let interrupted_b = Arc::new(AtomicBool::new(false));
    let factory_b = {
        let script = Arc::new(Mutex::new(VecDeque::from(vec![text_turn(
            "fourth-b",
        )])));
        let requests = Arc::clone(&requests_b);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_b = spawn_with_factory(
        model_b.base_url.clone(),
        factory_b,
        Arc::clone(&requests_b),
        Arc::clone(&interrupted_b),
        root_a.clone(),
        compact_at,
        // Piece 9d: the test schedule — millisecond waits.
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&server_b, 2, &id_a, "fourth");
    wait(&server_b, 3, &id_a);
    drain_until_response(&server_b, 3);
    assert_eq!(
        model_b.connection_count(),
        0,
        "the resumed run needed no summary call"
    );
    server_b.close_stdin();
    server_b.join();
    drop(model_b);

    // B's request equals C's fourth request: the replayed conversation —
    // checkpoint included — produced the same bytes.
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    assert!(
        req_b[0].contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE),
        "B's request carries the replayed checkpoint"
    );
    assert!(
        req_b[0].contains(dsh_agent::compaction::USER_MESSAGES_HEADING),
        "B's replayed checkpoint carries the user-messages block"
    );
    assert!(
        req_b[0].contains("(turn 2) second"),
        "the replayed block matches the one the live session wrote"
    );
    assert_eq!(
        normalize_time_line(&req_b[0]),
        normalize_time_line(&req_c[6]),
        "the resumed fourth request differs from the reference"
    );
}

/// 2026-12-31 (incident A): a session whose last priced basis is over the
/// trigger of a smaller window — built on a 262,144 engine, continued on a
/// 131,072 one — compacts before its first request: the turn's compactor
/// takes the session's last basis, the turn's first check prices with it
/// (the fresh compactor had no basis, so the first request went out
/// uncompacted), and the summary lands before the request goes out.
#[test]
fn a_basis_over_the_smaller_windows_trigger_compacts_before_the_first_request() {
    let dir = workspace("serve-basis-smaller-window");
    let sessions_root = dir.join("sessions");
    let big = format!("{}{}\n", "x".repeat(20_000), "tail");
    fs::write(dir.join("big1.txt"), &big).expect("big1.txt");
    fs::write(dir.join("big2.txt"), &big).expect("big2.txt");
    // The engine's answer changes between the turns: 262,144 for the first
    // (trigger 238,592 — the 220,000 basis stays under it), 131,072 for the
    // second (trigger 107,520 — the basis is over it).
    let calls = Arc::new(AtomicUsize::new(0));
    let engine_lookup: Arc<dyn Fn() -> Option<EngineListing> + Send + Sync> =
        Arc::new(move || {
            let context = match calls.fetch_add(1, Ordering::SeqCst) {
                0 => Some(262_144u64),
                _ => Some(131_072),
            };
            Some(EngineListing {
                model: "qwen4-35b-a3b-nvfp4".to_string(),
                context,
            })
        });
    let small = json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15});
    let priced = json!({"inputTokens": 220_000, "outputTokens": 5, "totalTokens": 220_005});
    let script = Arc::new(Mutex::new(VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", small.clone()),
        read_big_turn("big2.txt", "call-read-2", small.clone()),
        usage_turn(vec![Block::Text("both read".to_string())], priced, "stop"),
        usage_turn(vec![Block::Text("second done".to_string())], small, "stop"),
    ])));
    let factory_script = Arc::clone(&script);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let factory_requests = Arc::clone(&requests);
    let model = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("Progress: two big files were read."),
            final_chunk("stop"),
            SSE_DONE.to_string(),
        ],
        hold: false,
    }]);
    let mut server = spawn_with_factory_and_lookup(
        model.base_url.clone(),
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        Arc::new(AtomicBool::new(false)),
        sessions_root,
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        // The trigger follows the engine's window (2026-12-29).
        false,
        dsh_agent::live::default_retry_delays(),
        None,
        Some(engine_lookup),
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 1, "s1", "one");
    wait(&server, 2, "s1");
    collect_until_idle(&server, "s1");
    prompt(&server, 3, "s1", "two");
    wait(&server, 4, "s1");
    collect_until_idle(&server, "s1");

    // Turn one stayed under its trigger: none of its requests carries a
    // checkpoint. Turn two's first request does: the basis (220,000) is
    // over the 107,520 trigger, so the turn compacted before sending.
    let reqs = server.request_log();
    assert_eq!(reqs.len(), 4, "three requests in turn one, one in turn two");
    for (index, request) in reqs.iter().take(3).enumerate() {
        assert!(
            !request.contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE),
            "turn one's request {index} stayed uncompacted"
        );
    }
    assert!(
        reqs[3].contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE),
        "turn two's first request carries the checkpoint: {}",
        &reqs[3][..400.min(reqs[3].len())]
    );
    assert_eq!(
        model.connection_count(),
        1,
        "exactly one summary call reached the SSE server"
    );

    server.close_stdin();
    server.join();
}

/// 2026-12-31 (incident A, reopened shape): a resumed session carries no
/// basis — its first check prices by the byte fallback, and a conversation
/// over the fallback trigger compacts before its first request.
#[test]
fn a_reopened_session_without_a_basis_compacts_before_its_first_request() {
    let dir = workspace("serve-reopened-no-basis");
    let root_a = dir.join("sessions");
    // 24 lines of 1800 chars: the read tool's per-line cap keeps them all,
    // one read result carries ~43k chars.
    let big_line = "x".repeat(1800);
    let big = format!(
        "{}\n",
        std::iter::repeat_n(big_line.as_str(), 24)
            .collect::<Vec<&str>>()
            .join("\n")
    );
    fs::write(dir.join("big1.txt"), &big).expect("big1.txt");
    fs::write(dir.join("big2.txt"), &big).expect("big2.txt");
    let compact_at = 2400u64;
    let small = json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15});

    // A: one prompt, two big reads, a small reply — the basis stays tiny,
    // so A's run compacts nothing and the log is a plain conversation.
    let model_a = ModelServer::spawn(vec![]);
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let factory_a = {
        let script = Arc::new(Mutex::new(VecDeque::from(vec![
            read_big_turn("big1.txt", "call-read-1", small.clone()),
            read_big_turn("big2.txt", "call-read-2", small.clone()),
            usage_turn(vec![Block::Text("both read".to_string())], small, "stop"),
        ])));
        let requests = Arc::clone(&requests_a);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_a = spawn_with_factory(
        model_a.base_url.clone(),
        factory_a,
        requests_a,
        Arc::new(AtomicBool::new(false)),
        root_a.clone(),
        compact_at,
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 1, "s1", "one");
    wait(&server_a, 2, "s1");
    collect_until_idle(&server_a, "s1");
    server_a.close_stdin();
    server_a.join();
    drop(model_a);
    let id_a = only_session_id(&root_a);

    // B resumes A's log: no basis, and the fallback estimate of the
    // ~43 KB conversation (~10,900 tokens) is over the 2,400 trigger — the
    // first request carries a checkpoint, and one summary call ran.
    let model_b = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("Progress: two big files were read."),
            final_chunk("stop"),
            SSE_DONE.to_string(),
        ],
        hold: false,
    }]);
    let requests_b = Arc::new(Mutex::new(Vec::new()));
    let factory_b = {
        let script = Arc::new(Mutex::new(VecDeque::from(vec![text_turn(
            "second-b",
        )])));
        let requests = Arc::clone(&requests_b);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_b = spawn_with_factory(
        model_b.base_url.clone(),
        factory_b,
        requests_b,
        Arc::new(AtomicBool::new(false)),
        root_a.clone(),
        compact_at,
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&server_b, 2, &id_a, "two");
    wait(&server_b, 3, &id_a);
    drain_until_response(&server_b, 3);
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    assert!(
        req_b[0].contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE),
        "the reopened session compacted before its first request: {}",
        &req_b[0][..400.min(req_b[0].len())]
    );
    assert_eq!(
        model_b.connection_count(),
        1,
        "exactly one summary call reached the SSE server"
    );
    server_b.close_stdin();
    server_b.join();
}

#[test]
fn a_resumed_session_after_an_interrupted_turn_sends_the_same_request_as_the_original_process() {
    // One workspace, three servers. A interrupts its first prompt mid-call
    // (the partial reply lands in the log as an interrupted assistant
    // message), then runs two more prompts; the process ends. C runs the
    // same four prompts without any resume — with the same answers, so its
    // first turn completes with the text A's first turn was cut to. B
    // resumes A's log and runs the fourth prompt. B's request must equal C's
    // fourth request: the replay rebuilt the interrupted turn exactly.
    let dir = workspace("serve-interrupt-resume");
    let root = dir.join("sessions");
    let root_c = dir.join("sessions-c");
    let server_a = ModelServer::spawn(vec![
        SseScript {
            chunks: vec![text_chunk("partial ")],
            hold: true,
        },
        SseScript {
            chunks: vec![text_chunk("second reply"), final_chunk("stop"), SSE_DONE.to_string()],
            hold: false,
        },
        SseScript {
            chunks: vec![text_chunk("third reply"), final_chunk("stop"), SSE_DONE.to_string()],
            hold: false,
        },
    ]);

    // A: first prompt interrupted mid-call, two more prompts, then the end.
    let mut client_a = spawn_server_live(server_a.base_url.clone(), root.clone());
    initialize_with_deltas(&mut client_a, &dir, false, true);
    prompt(&client_a, 2, "s1", "first");
    // Wait until the partial text has streamed: interrupting on a received
    // delta makes the interrupted message deterministic — the log carries
    // the partial reply, and so does the replay.
    loop {
        let frame = client_a.recv();
        if frame["method"] == json!("session.delta")
            && frame["params"]["kind"] == json!("text")
            && frame["params"]["text"] == json!("partial ")
        {
            break;
        }
    }
    client_a.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));
    collect_until_idle(&client_a, "s1");
    prompt(&client_a, 4, "s1", "second");
    collect_until_idle(&client_a, "s1");
    prompt(&client_a, 6, "s1", "third");
    collect_until_idle(&client_a, "s1");
    let req_a = server_a.request_log();
    assert_eq!(req_a.len(), 3, "A sent three model requests: {req_a:#?}");
    client_a.close_stdin();
    client_a.join();
    let id_a = only_session_id(&root);

    // A's own requests carry the interrupted partial reply from the in-
    // process conversation: the second and third prompts see it.
    assert!(
        req_a[1].contains("partial"),
        "A's second request carries the interrupted partial reply: {req_a:#?}"
    );

    // C: the same four prompts in one process, the reference. Its first
    // turn completes with the text A's first turn was cut to, so the logs
    // describe the same conversation.
    let mut server_c = spawn_server(
        vec![
            text_turn("partial "),
            text_turn("second reply"),
            text_turn("third reply"),
            text_turn("fourth"),
        ],
        root_c.clone(),
    );
    initialize(&mut server_c, &dir, false);
    for (id, text) in [(1, "first"), (3, "second"), (5, "third"), (7, "fourth")] {
        prompt(&server_c, id, "s1", text);
        wait(&server_c, id + 1, "s1");
        collect_until_idle(&server_c, "s1");
    }
    let req_c = server_c.request_log();
    assert_eq!(req_c.len(), 4, "C sent four model requests: {req_c:#?}");
    server_c.close_stdin();
    server_c.join();

    // B: resume A's log, then the fourth prompt.
    let server_b = ModelServer::spawn(vec![SseScript {
        chunks: vec![text_chunk("fourth-b"), final_chunk("stop"), SSE_DONE.to_string()],
        hold: false,
    }]);
    let mut client_b = spawn_server_live(server_b.base_url.clone(), root.clone());
    initialize(&mut client_b, &dir, false);
    let frame = resume(&client_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&client_b, 2, &id_a, "fourth");
    wait(&client_b, 3, &id_a);
    // The wait answers when the session is quiet again; a resume's follow-up
    // can emit a stray idle status before the prompt lands, so drain to the
    // answer instead of collecting to an idle.
    drain_until_response(&client_b, 3);
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    client_b.close_stdin();
    client_b.join();

    // B's request equals C's fourth request apart from the wall clock of
    // the opening's time-context line.
    assert_eq!(
        normalize_time_line(&req_b[0]),
        normalize_time_line(&req_c[3]),
        "the resumed fourth request differs from the reference"
    );
    // The conversation really carries the interrupted turn: the partial
    // reply sits between the first prompt and the second, as an assistant
    // message like any reply.
    let body_b: Value = serde_json::from_str(&req_b[0]).expect("B's request JSON");
    let messages_b = body_b["messages"].as_array().expect("the messages array");
    let roles_b: Vec<&str> = messages_b
        .iter()
        .map(|m| m["role"].as_str().expect("every message has a role"))
        .collect();
    assert_eq!(
        roles_b,
        [
            "developer",
            "user",
            "user",
            "user",
            "assistant",
            "user",
            "assistant",
            "user",
            "assistant",
            "user"
        ],
        "the interrupted partial reply sits in the resumed conversation"
    );
    let answers_b: Vec<&str> = messages_b
        .iter()
        .filter(|m| m["role"] == json!("assistant"))
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(
        answers_b,
        ["partial ", "second reply", "third reply"],
        "the resumed request carries every reply, the interrupted one first"
    );
}

#[test]
fn a_file_read_before_a_restart_is_not_read_after_resume_until_read_again() {
    // A reads seed.txt and replies; B resumes A's log and the model writes
    // the file without reading it. The read-before-edit state lives in the
    // tool process, so the write is refused — until B's model reads the
    // file and the write goes through.
    let dir = workspace("serve-read-before-restart");
    fs::write(dir.join("seed.txt"), "seed content\n").expect("seed.txt");
    let root = dir.join("sessions");
    let usage = json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15});
    let read_turn = |call_id: &str| Turn {
        content: vec![Block::ToolCall {
            id: call_id.to_string(),
            name: "read".to_string(),
            arguments: "{\"file_path\":\"seed.txt\"}".to_string(),
        }],
        stop_reason: "toolUse".to_string(),
        usage: usage.clone(),
    };
    let write_turn = |call_id: &str| Turn {
        content: vec![Block::ToolCall {
            id: call_id.to_string(),
            name: "write".to_string(),
            arguments: "{\"file_path\":\"seed.txt\",\"content\":\"new\"}".to_string(),
        }],
        stop_reason: "toolUse".to_string(),
        usage: usage.clone(),
    };

    // A: reads the file, replies, the process ends.
    let mut server_a = spawn_server(vec![read_turn("call-read-a"), text_turn("I read it")], root.clone());
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 2, "s1", "read the seed");
    wait(&server_a, 3, "s1");
    collect_until_idle(&server_a, "s1");
    let req_a = server_a.request_log();
    assert_eq!(req_a.len(), 2, "A sent two model requests: {req_a:#?}");
    assert!(
        req_a[1].contains("seed content"),
        "A's second request carries the read result"
    );
    server_a.close_stdin();
    server_a.join();
    let id_a = only_session_id(&root);

    // B: resumes; the model writes without reading, reads, writes again.
    let mut server_b = spawn_server(
        vec![
            write_turn("call-write-1"),
            read_turn("call-read-b"),
            write_turn("call-write-2"),
            text_turn("done"),
        ],
        root.clone(),
    );
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&server_b, 2, &id_a, "write the seed");
    wait(&server_b, 3, &id_a);
    // The wait answers when the session is quiet again: the turn ran to
    // its end. (A resume's `follow_up` can emit a stray idle status before
    // the prompt lands; draining to the answer skips it.)
    drain_until_response(&server_b, 3);
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 4, "B sent four model requests: {req_b:#?}");
    assert!(
        req_b[1].contains("file has not been read"),
        "the write after resume is refused until the file is read again"
    );
    assert!(
        req_b[2].contains("seed content"),
        "the re-read result is in the conversation"
    );
    assert!(
        req_b[3].contains("Updated file"),
        "the second write goes through after the re-read"
    );

    server_b.close_stdin();
    server_b.join();
}

#[test]
fn resume_of_a_killed_log_closes_the_open_tail_and_continues_the_seq() {
    // A hand-crafted log that ends inside a turn: an assistant message
    // registered a `read`, a `tool/call` marked it started, and then the
    // writer died (the half-written last line is the crash tail). The
    // resume closes the call with dsh's interrupted text, closes the open
    // step and turn, continues the seq, writes no second header, and the
    // next prompt is the turn after the last logged one.
    let dir = workspace("serve-resume-killed");
    fs::write(dir.join("seed.txt"), "seed content\n").expect("seed.txt");
    let root = dir.join("sessions");
    let path = write_log(
        &root,
        "proj-key",
        "session-killed-1",
        &[
            header_line("session-killed-1", 1_700_000_000_000, &dir),
            json!({"type": "turn/start", "seq": 0, "time": 1, "data": {"turn": 1}}),
            json!({"type": "step/start", "seq": 1, "time": 1, "data": {"turn": 1, "step": 1}}),
            json!({"type": "user/message", "seq": 2, "time": 1, "data": {
                "content": [{"type": "text", "text": "hello killed world"}],
                "source": {"kind": "user"},
                "role": "user",
                "id": "msg-1",
            }}),
            json!({"type": "assistant/message", "seq": 3, "time": 1, "data": {
                "turn": 1, "step": 1,
                "stream": [],
                "message": {"role": "assistant", "content": [
                    {"type": "text", "text": "let me read"},
                    {"type": "tool-call", "id": "call-9", "name": "read",
                     "arguments": "{\"file_path\":\"seed.txt\"}"},
                ]},
            }}),
            json!({"type": "tool/call", "seq": 4, "time": 1, "data": {
                "turn": 1, "step": 1, "callId": "call-9", "name": "read",
                "arguments": "{\"file_path\":\"seed.txt\"}"
            }}),
        ],
        // The killed writer's half-written last line: ignored by the replay.
        Some("{\"type\":\"tool/result\",\"seq\":5,\"time\":1700000000999,\"data\":{\"turn\":1,\"st"),
    );

    let mut server = spawn_server(vec![text_turn("after resume")], root.clone());
    initialize(&mut server, &dir, false);
    let events = resume_events(&server, 1, "session-killed-1");

    // The closers in wire order: the interrupted result of the started
    // call, the open step closing, the open turn ending as aborted.
    assert_eq!(events.len(), 3, "three closing events, got {events:#?}");
    assert_eq!(events[0]["type"], json!("tool/result"));
    assert_eq!(events[0]["data"]["turn"], json!(1));
    assert_eq!(events[0]["data"]["step"], json!(1));
    let message = &events[0]["data"]["message"];
    assert_eq!(message["toolCallId"], json!("call-9"));
    assert_eq!(message["isError"], json!(true));
    assert_eq!(
        message["content"][0]["text"],
        json!(dsh_agent::agent_loop::INTERRUPTED_STARTED),
        "a started call closes with the started interrupted text"
    );
    assert_eq!(events[1]["type"], json!("step/end"));
    assert_eq!(events[1]["data"]["turn"], json!(1));
    assert_eq!(events[1]["data"]["step"], json!(1));
    assert_eq!(events[2]["type"], json!("turn/end"));
    assert_eq!(events[2]["data"]["turn"], json!(1));
    assert_eq!(events[2]["data"]["reason"]["kind"], json!("aborted"));
    assert_eq!(events[2]["data"]["reason"]["reason"]["kind"], json!("user"));

    // The next prompt is the turn after the last logged one, the seq
    // continues after the last parsed event, and the log carries one
    // header. The request carries the closer's text.
    prompt(&server, 2, "session-killed-1", "next");
    wait(&server, 3, "session-killed-1");
    drain_until_response(&server, 3);
    server.close_stdin();
    server.join();

    let req = server.request_log();
    assert_eq!(req.len(), 1, "the resumed prompt sent one request");
    assert!(
        req[0].contains(dsh_agent::agent_loop::INTERRUPTED_STARTED),
        "the next request carries the closer's interrupted text"
    );

    let text = fs::read_to_string(&path).expect("the log reads back");
    let lines: Vec<&str> = text.lines().collect();
    let headers = lines
        .iter()
        .filter(|line| line.trim_start().starts_with("{\"type\":\"session\""))
        .count();
    assert_eq!(headers, 1, "the resumed log carries exactly one header");
    let turn_starts: Vec<(u64, u64)> = lines
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|value| value.get("type").and_then(Value::as_str) == Some("turn/start"))
        .filter_map(|value| {
            Some((
                value.get("seq").and_then(Value::as_u64)?,
                value["data"]["turn"].as_u64()?,
            ))
        })
        .collect();
    assert_eq!(
        turn_starts,
        vec![(0, 1), (8, 2)],
        "the seq continued after the last parsed event (4): the three \
         closers took 5-7 and the new turn started at 8, turn 2"
    );
}

#[test]
fn resume_of_a_killed_log_closes_an_unstarted_call() {
    // The same killed tail, but the call was never marked started (no
    // `tool/call`): the closer is dsh's not-started interrupted text.
    let dir = workspace("serve-resume-killed-unstarted");
    let root = dir.join("sessions");
    write_log(
        &root,
        "proj-key",
        "session-killed-2",
        &[
            header_line("session-killed-2", 1_700_000_000_000, &dir),
            json!({"type": "turn/start", "seq": 0, "time": 1, "data": {"turn": 1}}),
            json!({"type": "step/start", "seq": 1, "time": 1, "data": {"turn": 1, "step": 1}}),
            json!({"type": "user/message", "seq": 2, "time": 1, "data": {
                "content": [{"type": "text", "text": "hello again"}],
                "source": {"kind": "user"},
                "role": "user",
                "id": "msg-1",
            }}),
            json!({"type": "assistant/message", "seq": 3, "time": 1, "data": {
                "turn": 1, "step": 1,
                "stream": [],
                "message": {"role": "assistant", "content": [
                    {"type": "tool-call", "id": "call-8", "name": "read",
                     "arguments": "{\"file_path\":\"seed.txt\"}"},
                ]},
            }}),
        ],
        None,
    );

    let mut server = spawn_server(vec![text_turn("after resume")], root.clone());
    initialize(&mut server, &dir, false);
    let events = resume_events(&server, 1, "session-killed-2");
    assert_eq!(events.len(), 3, "three closing events, got {events:#?}");
    assert_eq!(events[0]["type"], json!("tool/result"));
    assert_eq!(
        events[0]["data"]["message"]["content"][0]["text"],
        json!(dsh_agent::agent_loop::INTERRUPTED_NOT_STARTED),
        "an unstarted call closes with the not-started interrupted text"
    );
    assert_eq!(events[2]["data"]["reason"]["kind"], json!("aborted"));
    server.close_stdin();
    server.join();
}

#[test]
fn resume_errors_name_what_is_missing() {
    // dsh's wire contract (server.ts): params validated first, then the
    // initialization check, then the already-open check. Every failure
    // answers an error frame and creates nothing.
    let dir = workspace("serve-resume-errors");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![text_turn("x")], root.clone());

    // Not initialized: the resume fails before it looks at anything.
    let frame = resume(&server, 1, "s1");
    assert_eq!(frame["error"]["message"], json!("SDK server is not initialized"));

    initialize(&mut server, &dir, false);

    // The params: sessionId required and non-empty, no unknown keys, and a
    // permissionMode fails as dsh's does without the permission-presets
    // service.
    server.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/resume", "params": {},
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(2));
    assert_eq!(
        frame["error"]["message"],
        json!("session/resume: sessionId is required")
    );

    server.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/resume",
        "params": {"sessionId": ""},
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(3));
    assert_eq!(
        frame["error"]["message"],
        json!("session/resume: sessionId is required")
    );

    server.send(json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/resume",
        "params": {"sessionId": "s1", "extra": 1},
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(4));
    assert_eq!(
        frame["error"]["message"],
        json!(
            "session/resume: unknown parameter \"extra\"; expected sessionId and optional permissionMode"
        )
    );

    server.send(json!({
        "jsonrpc": "2.0", "id": 5, "method": "session/resume",
        "params": {"sessionId": "s1", "permissionMode": "default"},
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(5));
    assert_eq!(
        frame["error"]["message"],
        json!("session/resume permissionMode requires the permission-presets service")
    );

    // An unknown id: the error names it, and nothing is created.
    let before: Vec<_> = match fs::read_dir(&root) {
        Ok(entries) => entries.map(|e| e.expect("entry").path()).collect(),
        Err(_) => Vec::new(),
    };
    server.send(json!({
        "jsonrpc": "2.0", "id": 6, "method": "session/resume",
        "params": {"sessionId": "no-such-session"},
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(6));
    assert!(
        frame["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("no session log for no-such-session")),
        "the unknown id error names the id: {frame}"
    );
    let after: Vec<_> = match fs::read_dir(&root) {
        Ok(entries) => entries.map(|e| e.expect("entry").path()).collect(),
        Err(_) => Vec::new(),
    };
    assert_eq!(before.len(), after.len(), "the failed resume created nothing");

    // A session the server has open: the dsh "already open or opening"
    // error. The prompt below opens s1.
    prompt(&server, 7, "s1", "hello");
    wait(&server, 8, "s1");
    collect_until_idle(&server, "s1");
    let frame = resume(&server, 9, "s1");
    assert_eq!(
        frame["error"]["message"],
        json!("SDK session is already open or opening: s1")
    );

    server.close_stdin();
    server.join();
}

#[test]
fn a_second_process_cannot_resume_a_log_the_first_holds_open() {
    // The session log carries a file lock: while one server holds a
    // session's writer open, another server's resume of the same session
    // fails naming the lock. When the first server exits, the lock is
    // released and the resume works.
    let dir = workspace("serve-resume-lock");
    let root = dir.join("sessions");

    // A: one prompt opens the session; the writer stays open with the server.
    let mut server_a = spawn_server(vec![text_turn("lock test")], root.clone());
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 1, "s-lock", "hold");
    wait(&server_a, 2, "s-lock");
    collect_until_idle(&server_a, "s-lock");
    let id_a = only_session_id(&root);

    // B: the same root, the same session: the lock refuses it.
    let mut server_b = spawn_server(vec![text_turn("b")], root.clone());
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert!(
        frame["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("is open in another process")),
        "the locked log refuses the resume: {frame}"
    );
    server_b.close_stdin();
    server_b.join();

    // A exits: the lock goes with it, and a third server can resume.
    server_a.close_stdin();
    server_a.join();
    let mut server_c = spawn_server(vec![text_turn("c")], root.clone());
    initialize(&mut server_c, &dir, false);
    let frame = resume(&server_c, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the released log resumes: {frame}");
    server_c.close_stdin();
    server_c.join();
}

#[test]
fn session_list_orders_titles_filters_and_skips() {
    // `session/list` is dsh-rs's own extension: every readable log under
    // the root becomes one entry — title from the first eligible user
    // message, cwd and createdAt from the header, updatedAt from the file's
    // mtime — sorted by updatedAt descending (ties: session id ascending).
    // Unreadable logs, headerless logs and titleless logs are skipped.
    let dir = workspace("serve-resume-list");
    let root = dir.join("sessions");
    let w1 = dir.join("w1");
    let w2 = dir.join("w2");
    fs::create_dir_all(&w1).expect("w1");
    fs::create_dir_all(&w2).expect("w2");

    // One user/message line of a hand-crafted log.
    let user_msg = |seq: u64, text: &str, source: Option<Value>| {
        let mut data = json!({
            "content": [{"type": "text", "text": text}],
            "role": "user",
            "id": format!("msg-{seq}"),
        });
        if let Some(source) = source {
            data["source"] = source;
        }
        json!({"type": "user/message", "seq": seq, "time": 1, "data": data})
    };

    // Written oldest first, so the mtimes order the listing; the sleeps
    // keep the order deterministic on any filesystem.
    let write = |id: &str, cwd: &Path, title_lines: Option<(&str, Option<Value>)>| {
        let mut lines = vec![header_line(id, 1_600_000_000_000, cwd)];
        if let Some((text, source)) = title_lines {
            lines.push(user_msg(1, text, source));
        }
        write_log(&root, "proj-key", id, &lines, None);
        thread::sleep(Duration::from_millis(15));
    };
    write("s-alpha", &w1, Some(("Alpha first\nsecond line", Some(json!({"kind": "user"})))));
    write("s-beta", &w1, Some(("Beta session", Some(json!({"kind": "user"})))));
    write("s-gamma", &w2, Some(("Gamma", Some(json!({"kind": "user"})))));
    // No user message at all: skipped.
    write("s-notitle", &w1, None);
    // A log whose first line is not a header: skipped.
    write_log(&root, "proj-key", "s-corrupt", &[json!({"type": "nonsense"})], None);
    thread::sleep(Duration::from_millis(15));
    // The first user message is not eligible (agent-instructions); the
    // second one titles the session.
    write_log(
        &root,
        "proj-key",
        "s-agenttitle",
        &[
            header_line("s-agenttitle", 1_600_000_000_000, &w1),
            user_msg(1, "ignore me", Some(json!({"kind": "agent-instructions"}))),
            user_msg(2, "Real title", Some(json!({"kind": "user"}))),
        ],
        None,
    );
    thread::sleep(Duration::from_millis(15));
    // A user message without a source: eligible (dsh's loader reads the
    // source as optional).
    write("s-missing", &w1, Some(("Missing source title", None)));

    let mut server = spawn_server(vec![], root.clone());
    // No initialize: the list only reads the session root.
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/list",
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(1), "the list answer: {frame}");
    let items = frame["result"]["items"].as_array().expect("the items");
    let ids: Vec<&str> = items
        .iter()
        .map(|item| item["sessionId"].as_str().expect("the id"))
        .collect();
    // updatedAt descending: the newest written first; s-notitle and
    // s-corrupt are skipped.
    assert_eq!(
        ids,
        vec!["s-missing", "s-agenttitle", "s-gamma", "s-beta", "s-alpha"],
        "the listing orders by updatedAt descending"
    );
    assert_eq!(items[0]["title"], json!("Missing source title"));
    assert_eq!(items[1]["title"], json!("Real title"));
    assert_eq!(items[2]["title"], json!("Gamma"));
    assert_eq!(items[3]["title"], json!("Beta session"));
    assert_eq!(items[4]["title"], json!("Alpha first"));
    assert_eq!(items[0]["cwd"], json!(w1.to_string_lossy()));
    assert_eq!(items[0]["createdAt"], json!(1_600_000_000_000u64));
    assert!(items[0]["updatedAt"].as_u64().is_some(), "the updatedAt is set");

    // The cwd filter: an exact directory match.
    server.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/list",
        "params": {"cwd": w2.to_string_lossy()},
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(2));
    let ids: Vec<&str> = frame["result"]["items"]
        .as_array()
        .expect("the items")
        .iter()
        .map(|item| item["sessionId"].as_str().expect("the id"))
        .collect();
    assert_eq!(ids, vec!["s-gamma"], "the cwd filter keeps one session");

    // A cwd with no sessions: an empty list, not an error.
    server.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/list",
        "params": {"cwd": "/nonexistent-directory"},
    }));
    let frame = server.recv();
    assert_eq!(frame["result"]["items"], json!([]));

    // Unknown parameters and non-object params are errors.
    server.send(json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/list",
        "params": {"limit": 5},
    }));
    let frame = server.recv();
    assert_eq!(
        frame["error"]["message"],
        json!("session/list: unknown parameter \"limit\"; expected optional cwd")
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 5, "method": "session/list",
        "params": 5,
    }));
    let frame = server.recv();
    assert_eq!(
        frame["error"]["message"],
        json!("session/list: params must be an object")
    );

    server.close_stdin();
    server.join();
}

#[test]
fn session_list_carries_the_sidebar_fields() {
    // The sidebar rows task: every item carries what the session did —
    // label, lastEnd, workedMs, turns — plus the change figures when the
    // session directory has saved reports.
    let dir = workspace("serve-list-sidebar-fields");
    let root = dir.join("sessions");
    let log = write_log(
        &root,
        "proj-key",
        "s-fields",
        &[
            header_line("s-fields", 1_600_000_000_000, &dir),
            json!({
                "type": "user/message", "seq": 1, "time": 1000,
                "data": {
                    "content": [{"type": "text",
                        "text": "GOAL: a useful thing\nCommit as \"Named commit\" and push."}],
                    "role": "user", "id": "m1", "source": {"kind": "user"},
                },
            }),
            json!({"type": "turn/start", "seq": 2, "time": 2000, "data": {"turn": 1}}),
            json!({"type": "turn/end", "seq": 3, "time": 5000,
                "data": {"turn": 1, "reason": {"kind": "completed"}}}),
        ],
        None,
    );
    // A change report beside the log.
    let changes = log.parent().expect("the session dir").join("changes");
    fs::create_dir_all(&changes).expect("the changes dir");
    fs::write(
        changes.join("turn-1.json"),
        serde_json::to_vec(&json!({
            "files": [{"path": "a.rs", "added": 4, "removed": 1}],
            "added": 4, "removed": 1,
        }))
        .expect("the report serializes"),
    )
    .expect("the report writes");
    // A second session without reports: the three fields stay out.
    write_log(
        &root,
        "proj-key",
        "s-plain",
        &[
            header_line("s-plain", 1_600_000_000_000, &dir),
            json!({
                "type": "user/message", "seq": 1, "time": 1000,
                "data": {
                    "content": [{"type": "text", "text": "GOAL: plain goal"}],
                    "role": "user", "id": "m1", "source": {"kind": "user"},
                },
            }),
        ],
        None,
    );

    let mut server = spawn_server(vec![], root.clone());
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/list",
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(1), "the list answer: {frame}");
    let items = frame["result"]["items"].as_array().expect("the items");
    assert_eq!(items.len(), 2, "both sessions list");
    let fields = |id: &str| {
        items
            .iter()
            .find(|item| item["sessionId"] == json!(id))
            .cloned()
            .expect("the session")
    };
    let rich = fields("s-fields");
    assert_eq!(rich["title"], json!("GOAL: a useful thing"));
    assert_eq!(rich["label"], json!("Named commit"));
    assert_eq!(rich["lastEnd"], json!("completed"));
    assert_eq!(rich["workedMs"], json!(3000));
    assert_eq!(rich["turns"], json!(1));
    assert_eq!(rich["filesChanged"], json!(1));
    assert_eq!(rich["added"], json!(4));
    assert_eq!(rich["removed"], json!(1));
    let plain = fields("s-plain");
    assert_eq!(plain["label"], json!("plain goal"));
    assert_eq!(plain["lastEnd"], json!("open"));
    assert_eq!(plain["workedMs"], json!(0));
    assert_eq!(plain["turns"], json!(0));
    assert!(
        plain.get("filesChanged").is_none(),
        "no reports: filesChanged stays out: {plain}"
    );
    assert!(plain.get("added").is_none(), "no reports: added stays out");
    assert!(plain.get("removed").is_none(), "no reports: removed stays out");
    server.close_stdin();
    server.join();
}

#[test]
fn session_list_carries_task_minutes() {
    // STEP 2 of the status strip task: the top-level `taskMinutes` — the
    // durations in minutes of every completed turn of 1 minute or more in
    // all sessions, oldest first, newest 12. The cwd filter does not affect
    // it, and a turn under 1 minute or not completed never joins.
    let dir = workspace("serve-list-task-minutes");
    let root = dir.join("sessions");
    let w1 = dir.join("w1");
    let w2 = dir.join("w2");
    fs::create_dir_all(&w1).expect("w1");
    fs::create_dir_all(&w2).expect("w2");

    let user_msg = |seq: u64, text: &str| {
        json!({"type": "user/message", "seq": seq, "time": 1,
            "data": {"content": [{"type": "text", "text": text}],
                     "role": "user", "id": format!("msg-{seq}"),
                     "source": {"kind": "user"}}})
    };
    let turn = |kind: &str, _start: u64, end: u64, turn_no: u64, seq: u64| {
        json!({"type": "turn/end", "seq": seq, "time": end,
            "data": {"turn": turn_no, "reason": {"kind": kind}}})
    };
    let start = |time: u64, turn_no: u64, seq: u64| {
        json!({"type": "turn/start", "seq": seq, "time": time, "data": {"turn": turn_no}})
    };
    // Session A (w1): a 5-minute completed turn (in), an exactly 10-minute
    // completed turn (in), a 20-minute completed turn (in) and a 30-minute
    // turn that did not complete (out).
    write_log(
        &root,
        "proj-key",
        "s-a",
        &[
            header_line("s-a", 1_600_000_000_000, &w1),
            user_msg(1, "GOAL: session a"),
            start(0, 1, 2),
            turn("completed", 0, 300_000, 1, 3),
            start(300_000, 2, 4),
            turn("completed", 300_000, 900_000, 2, 5),
            start(900_000, 3, 6),
            turn("completed", 900_000, 2_100_000, 3, 7),
            start(2_100_000, 4, 8),
            turn("aborted", 2_100_000, 3_900_000, 4, 9),
        ],
        None,
    );
    // Session B (w2): one 12-minute completed turn ending before A's last.
    write_log(
        &root,
        "proj-key",
        "s-b",
        &[
            header_line("s-b", 1_600_000_000_000, &w2),
            user_msg(1, "GOAL: session b"),
            start(0, 1, 2),
            turn("completed", 0, 720_000, 1, 3),
        ],
        None,
    );

    let mut server = spawn_server(vec![], root.clone());
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/list",
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(1), "the list answer: {frame}");
    // Oldest first by turn end: A's 5m, B's 12m, A's 10m, A's 20m.
    assert_eq!(
        frame["result"]["taskMinutes"],
        json!([5.0, 12.0, 10.0, 20.0]),
        "the sample orders by turn end, 1 minute or more, completed only"
    );

    // The cwd filter narrows the items but never the sample.
    server.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/list",
        "params": {"cwd": w2.to_string_lossy()},
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(2));
    let ids: Vec<&str> = frame["result"]["items"]
        .as_array()
        .expect("the items")
        .iter()
        .map(|item| item["sessionId"].as_str().expect("the id"))
        .collect();
    assert_eq!(ids, vec!["s-b"], "the cwd filter keeps one session");
    assert_eq!(
        frame["result"]["taskMinutes"],
        json!([5.0, 12.0, 10.0, 20.0]),
        "the cwd filter does not affect taskMinutes"
    );
    server.close_stdin();
    server.join();
}

#[test]
fn session_list_holds_the_new_session_after_the_first_step_start() {
    // Correction 1a: the window asks for the sidebar list while a turn
    // runs, not at dispatch time. At dispatch time the engine answers
    // `session/list` on its reader thread before the worker has written the
    // user message to the log, so a new running session is still missing.
    // Dock-polish task STEP 2 moved the window's ask to the first
    // `request/header` (see the next test); this one pins the server-side
    // property behind it: from the first step on, the user message is in
    // the log before the model call, so the list holds the new session with
    // its label while the turn runs. Real serve code, scripted model: the
    // first model call is gated, so the turn stays open.
    pin_empty_instructions_home();
    let dir = workspace("serve-list-at-step-start");
    let root = dir.join("sessions");
    let (gate, _entry_rx, go_tx) = make_gate(&[1]);
    let (mut server, _requests) = spawn_gated_server(
        Arc::clone(&gate),
        vec![text_turn("the reply")],
        root.clone(),
    );
    initialize(&mut server, &dir, false);

    // The client's own v4 id: the log keeps it, so the list entry matches.
    let session = "session-12345678-1234-4123-8123-123456789abc";
    prompt(
        &server,
        2,
        session,
        "GOAL: the list holds the new session",
    );

    // Drain until the first `step/start`, watching that no idle arrived:
    // the gated model call keeps the turn open.
    let mut saw_idle = false;
    loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("session.status")
            && frame["params"]["status"] == "idle"
        {
            saw_idle = true;
            break;
        }
        if frame.get("method").and_then(Value::as_str) == Some("session.event")
            && frame["params"]["event"]["type"] == "step/start"
        {
            break;
        }
    }
    assert!(
        !saw_idle,
        "the turn ended before its first step/start"
    );

    // The list request goes out at the first step/start, while the turn is
    // still open.
    server.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/list",
    }));
    let frame = loop {
        let frame = server.recv();
        if frame.get("method").is_none() && frame["id"] == json!(3) {
            break frame;
        }
        assert!(
            !(frame.get("method").and_then(Value::as_str) == Some("session.status")
                && frame["params"]["status"] == "idle"),
            "the turn ended while the list was requested"
        );
    };
    let items = frame["result"]["items"]
        .as_array()
        .expect("the items");
    let entry = items
        .iter()
        .find(|item| item["sessionId"] == json!(session))
        .unwrap_or_else(|| panic!("the new session is missing from the list: {items:?}"));
    assert_eq!(
        entry["label"],
        json!("the list holds the new session"),
        "the entry carries the session's label"
    );

    // Teardown: release the gate, close stdin, let the process end.
    let _ = go_tx.send(());
    gate.closed.store(true, Ordering::SeqCst);
    server.close_stdin();
    server.join();
}

#[test]
fn session_list_holds_the_new_session_at_the_first_request_header() {
    // Dock-polish task STEP 2: the window asks for the sidebar list at the
    // first `request/header` of every turn, not at the first `step/start`.
    // The log's order is turn/start, step/start, user/message, ...,
    // request/header: at the first step the worker has not written the
    // user message to the log yet, so a list answer asked for then can
    // miss the running session. `request/header` is logged right after the
    // user messages, so the answer asked for then always holds the session.
    // Real serve code, scripted model: the first model call is gated, so
    // the turn stays open. At the first `request/header` the list must hold
    // the new session with its label while the turn runs.
    pin_empty_instructions_home();
    let dir = workspace("serve-list-at-request-header");
    let root = dir.join("sessions");
    let (gate, _entry_rx, go_tx) = make_gate(&[1]);
    let (mut server, _requests) = spawn_gated_server(
        Arc::clone(&gate),
        vec![text_turn("the reply")],
        root.clone(),
    );
    initialize(&mut server, &dir, false);

    // The client's own v4 id: the log keeps it, so the list entry matches.
    let session = "session-12345678-1234-4123-8123-123456789abc";
    prompt(
        &server,
        2,
        session,
        "GOAL: the list holds the new session",
    );

    // Drain until the first `request/header`, watching that no idle arrived:
    // the gated model call keeps the turn open.
    let mut saw_idle = false;
    loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("session.status")
            && frame["params"]["status"] == "idle"
        {
            saw_idle = true;
            break;
        }
        if frame.get("method").and_then(Value::as_str) == Some("session.event")
            && frame["params"]["event"]["type"] == "request/header"
        {
            break;
        }
    }
    assert!(
        !saw_idle,
        "the turn ended before its first request/header"
    );

    // The list request goes out at the first request/header, while the turn
    // is still open.
    server.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/list",
    }));
    let frame = loop {
        let frame = server.recv();
        if frame.get("method").is_none() && frame["id"] == json!(3) {
            break frame;
        }
        assert!(
            !(frame.get("method").and_then(Value::as_str) == Some("session.status")
                && frame["params"]["status"] == "idle"),
            "the turn ended while the list was requested"
        );
    };
    let items = frame["result"]["items"]
        .as_array()
        .expect("the items");
    let entry = items
        .iter()
        .find(|item| item["sessionId"] == json!(session))
        .unwrap_or_else(|| panic!("the new session is missing from the list: {items:?}"));
    assert_eq!(
        entry["label"],
        json!("the list holds the new session"),
        "the entry carries the session's label"
    );

    // Teardown: release the gate, close stdin, let the process end.
    let _ = go_tx.send(());
    gate.closed.store(true, Ordering::SeqCst);
    server.close_stdin();
    server.join();
}

#[test]
fn session_events_returns_the_log_without_the_header() {
    // `session/events` is dsh-rs's own extension too: the session's log
    // events as parsed JSON, the header excluded, unparseable lines skipped
    // (a killed log's tail never fails the endpoint).
    let dir = workspace("serve-resume-events");
    let root = dir.join("sessions");
    let path = write_log(
        &root,
        "proj-key",
        "session-ev",
        &[
            header_line("session-ev", 1_600_000_000_000, &dir),
            json!({"type": "turn/start", "seq": 0, "time": 1, "data": {"turn": 1}}),
            json!({"type": "user/message", "seq": 1, "time": 1, "data": {
                "content": [{"type": "text", "text": "events please"}],
                "source": {"kind": "user"},
                "role": "user",
                "id": "msg-1",
            }}),
            // A line that does not parse: skipped, never fatal.
            json!({"type": "step/start", "seq": 2, "time": 1, "data": {"turn": 1, "step": 1}}),
        ],
        Some("{\"type\":\"step/end\",\"seq\":3,\"time\":1,\"data\":{\"tu"),
    );
    assert!(path.exists());

    let mut server = spawn_server(vec![], root.clone());
    // No initialize: the events endpoint only reads the session root.
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/events",
        "params": {"sessionId": "session-ev"},
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(1), "the events answer: {frame}");
    let events = frame["result"]["events"].as_array().expect("the events");
    let types: Vec<&str> = events
        .iter()
        .map(|event| event["type"].as_str().expect("the type"))
        .collect();
    assert_eq!(
        types,
        vec!["turn/start", "user/message", "step/start"],
        "the header is excluded and the killed tail is skipped"
    );
    assert_eq!(events[1]["data"]["content"][0]["text"], json!("events please"));

    // The params: sessionId required, no unknown keys. An unknown id is an
    // error naming it.
    server.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/events",
        "params": {},
    }));
    let frame = server.recv();
    assert_eq!(
        frame["error"]["message"],
        json!("session/events: sessionId is required")
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/events",
        "params": {"sessionId": "session-ev", "limit": 1},
    }));
    let frame = server.recv();
    assert_eq!(
        frame["error"]["message"],
        json!("session/events: unknown parameter \"limit\"; expected sessionId")
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/events",
        "params": {"sessionId": "no-such-session"},
    }));
    let frame = server.recv();
    assert!(
        frame["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("no session log for no-such-session")),
        "the unknown id error names the id: {frame}"
    );

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// Piece 10 step 4b: the client's sessionId becomes the log id when it has
// the `session-<uuid v4>` form, so the id the client sent is the id the
// listing shows. Any other id leaves the log to a fresh uuid.
// ---------------------------------------------------------------------------

#[test]
fn a_uuid_form_session_id_from_the_client_is_the_listed_id() {
    let dir = workspace("serve-client-session-id");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![text_turn("hi there")], root.clone());
    initialize(&mut server, &dir, false);

    let sent = "session-550e8400-e29b-41d4-a716-446655440000";
    prompt(&server, 2, sent, "hello");
    wait(&server, 3, sent);
    collect_until_idle(&server, sent);
    let frame = server.recv();
    assert_eq!(frame["id"], json!(3), "the wait answer: {frame}");
    assert!(frame.get("error").is_none(), "the wait answered clean: {frame}");

    server.send(json!({"jsonrpc": "2.0", "id": 4, "method": "session/list"}));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(4), "the list answer: {frame}");
    let items = frame["result"]["items"].as_array().expect("the items");
    assert_eq!(items.len(), 1, "the one session of the run: {frame}");
    assert_eq!(items[0]["sessionId"], json!(sent), "the listed id is the sent id");
    assert_eq!(
        items[0]["cwd"],
        json!(dir.to_string_lossy().as_ref()),
        "the entry carries the run's cwd"
    );
    let title = items[0]["title"].as_str().unwrap_or_default();
    assert!(!title.is_empty(), "the entry carries a title: {}", items[0]);
    // The log directory is the one the id names.
    let log = find_session_log(&root);
    assert!(
        log.to_string_lossy().contains("550e8400"),
        "the log lives under the sent id: {}",
        log.display()
    );

    server.close_stdin();
    server.join();
}

#[test]
fn a_plain_session_id_gets_a_fresh_log_id_in_the_list() {
    let dir = workspace("serve-plain-session-id");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![text_turn("a"), text_turn("b")], root.clone());
    initialize(&mut server, &dir, false);

    // The app's old shape and a near miss: both leave the log id to the
    // writer, which generates a fresh `session-<uuid v4>`.
    prompt(&server, 2, "app-1734576000000", "first");
    collect_until_idle(&server, "app-1734576000000");
    prompt(&server, 3, "session-not-a-uuid", "second");
    collect_until_idle(&server, "session-not-a-uuid");

    server.send(json!({"jsonrpc": "2.0", "id": 4, "method": "session/list"}));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(4), "the list answer: {frame}");
    let items = frame["result"]["items"].as_array().expect("the items");
    assert_eq!(items.len(), 2, "both runs listed: {frame}");
    let ids: Vec<String> = items
        .iter()
        .map(|item| item["sessionId"].as_str().expect("the id").to_string())
        .collect();
    for id in &ids {
        assert!(
            id.starts_with("session-"),
            "the listed id is a fresh session id: {id}"
        );
        assert_ne!(id, "app-1734576000000", "the sent id is not reused");
        assert_ne!(id, "session-not-a-uuid", "the sent id is not reused");
    }
    assert_ne!(ids[0], ids[1], "the two logs carry different ids");

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// Piece 10 step 6: the prompt's per-session folder and effort
// ---------------------------------------------------------------------------

/// A prompt frame carrying the optional piece-10-step-6 params: `cwd`
/// names the session's folder, `effort` the session's reasoning effort.
/// `None` leaves the key off the frame, so a prompt without them is
/// byte-identical to before the step.
fn prompt_with(
    server: &Server,
    id: i64,
    session: &str,
    text: &str,
    cwd: Option<&Path>,
    effort: Option<&str>,
) {
    let mut params = json!({
        "sessionId": session,
        "contentBlocks": [{"type": "text", "text": text}],
    });
    if let Some(cwd) = cwd {
        params["cwd"] = json!(cwd.to_string_lossy());
    }
    if let Some(effort) = effort {
        params["reasoningEffort"] = json!(effort);
    }
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/prompt",
        "params": params,
    }));
}

/// True when the session root does not exist or holds no entry.
fn root_is_empty(root: &Path) -> bool {
    match fs::read_dir(root) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => true,
    }
}

/// The first line of a session log: the session header.
fn log_header(log: &Path) -> Value {
    let body = fs::read_to_string(log).expect("the log reads");
    let line = body.lines().next().expect("the log carries a header line");
    serde_json::from_str(line).expect("the header line parses")
}

/// Test 1 — the prompt without the new params: the wire is byte-identical
/// to before the step, the route's effort drives the request, and the
/// session runs in the route's folder.
#[test]
fn a_prompt_without_the_new_params_uses_the_route_effort_and_folder() {
    let dir = workspace("serve-step6-default");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![text_turn("hi")], root.clone());
    initialize(&mut server, &dir, false);

    prompt(&server, 1, "s1", "hello");
    wait(&server, 2, "s1");
    collect_until_idle(&server, "s1");

    let requests = server.request_log();
    assert_eq!(requests.len(), 1, "one request per prompt");
    assert!(
        requests[0].ends_with(r#","reasoning_effort":"low"}"#),
        "the request ends with the route effort: {}",
        &requests[0][requests[0].len().saturating_sub(60)..]
    );

    // The log: the session runs in the route's folder, and the
    // request/header carries the same effort.
    let log = find_session_log(&root);
    let header = log_header(&log);
    assert_eq!(
        header["cwd"],
        Value::String(dir.to_string_lossy().into_owned()),
        "the session header names the route's folder"
    );
    let body = fs::read_to_string(&log).expect("the log reads");
    assert!(
        body.contains(r#""reasoningEffort":"low""#),
        "the log's request/header carries the route effort"
    );

    server.close_stdin();
    server.join();
}

/// Test 2 — the effort from the prompt's param and from the route: same
/// folder, same script, same effort value — the two processes' requests
/// are byte-identical apart from the opening's wall clock (normalized).
#[test]
fn a_prompt_effort_and_a_route_effort_produce_identical_requests() {
    let dir = workspace("serve-step6-identity");
    fs::write(dir.join("seed.txt"), "seed content\nline two\n").expect("seed.txt");
    let root_a = dir.join("sessions-a");
    let root_b = dir.join("sessions-b");
    let script = || read_then_text_turns();

    // A: the route is low, the prompt carries high.
    let mut server_a = spawn_server(script(), root_a.clone());
    initialize(&mut server_a, &dir, false);
    prompt_with(&server_a, 1, "s1", "read the seed", None, Some("high"));
    wait(&server_a, 2, "s1");
    collect_until_idle(&server_a, "s1");

    // B: the route carries high at initialize; the prompt carries nothing.
    let mut server_b = spawn_server(script(), root_b.clone());
    let mut params = init_params(&dir, false);
    params["reasoningEffort"] = json!("high");
    server_b.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": params,
    }));
    let frame = server_b.recv();
    assert_eq!(frame["id"], json!(1), "the initialize answer: {frame}");
    prompt(&server_b, 2, "s1", "read the seed");
    wait(&server_b, 3, "s1");
    collect_until_idle(&server_b, "s1");

    let req_a = server_a.request_log();
    let req_b = server_b.request_log();
    assert_eq!(req_a.len(), 2, "A sent two model requests");
    assert_eq!(req_b.len(), 2, "B sent two model requests");
    for (a, b) in req_a.iter().zip(&req_b) {
        assert_eq!(
            normalize_time_line(a),
            normalize_time_line(b),
            "the two processes' requests differ"
        );
    }
    assert!(
        req_a[0].ends_with(r#","reasoning_effort":"high"}"#),
        "A's request carries the prompt's effort"
    );

    server_a.close_stdin();
    server_a.join();
    server_b.close_stdin();
    server_b.join();
}

/// Test 3 — an invalid effort: the prompt answers an error and creates
/// nothing — no session, no log, no queue entry; the route stays usable.
#[test]
fn an_invalid_effort_answers_and_creates_nothing() {
    let dir = workspace("serve-step6-bad-effort");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![text_turn("x")], root.clone());
    initialize(&mut server, &dir, false);

    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/prompt",
        "params": {
            "sessionId": "s1",
            "contentBlocks": [{"type": "text", "text": "hello"}],
            "reasoningEffort": "medium",
        },
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(1));
    assert_eq!(frame["error"]["code"], json!(-32603));
    assert_eq!(
        frame["error"]["message"],
        json!("session/prompt: reasoningEffort must be one of off, low, high, xhigh")
    );
    assert!(root_is_empty(&root), "the refused prompt created nothing");

    // The route stays usable: a valid prompt runs and reaches the model.
    prompt(&server, 2, "s1", "hello");
    wait(&server, 3, "s1");
    collect_until_idle(&server, "s1");
    let requests = server.request_log();
    assert_eq!(requests.len(), 1, "only the valid prompt reached the model");
    assert!(requests[0].ends_with(r#","reasoning_effort":"low"}"#));

    server.close_stdin();
    server.join();
}

/// Test 4 — a cwd that is not a folder: the prompt answers an error and
/// creates nothing; a file is not a folder either.
#[test]
fn a_cwd_that_is_not_a_directory_answers_and_creates_nothing() {
    let dir = workspace("serve-step6-bad-cwd");
    fs::write(dir.join("seed.txt"), "seed\n").expect("seed.txt");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![text_turn("x")], root.clone());
    initialize(&mut server, &dir, false);

    // A path that does not exist.
    let missing = dir.join("no-such-folder");
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/prompt",
        "params": {
            "sessionId": "s1",
            "contentBlocks": [{"type": "text", "text": "hello"}],
            "cwd": missing.to_string_lossy(),
        },
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(1));
    assert_eq!(frame["error"]["code"], json!(-32603));
    assert!(
        frame["error"]["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("session/prompt: cwd ")),
        "the error names the cwd: {frame}"
    );
    assert!(root_is_empty(&root), "the refused prompt created nothing");

    // A file: not a folder.
    server.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/prompt",
        "params": {
            "sessionId": "s1",
            "contentBlocks": [{"type": "text", "text": "hello"}],
            "cwd": dir.join("seed.txt").to_string_lossy(),
        },
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(2));
    assert_eq!(frame["error"]["code"], json!(-32603));
    assert_eq!(
        frame["error"]["message"],
        json!(format!(
            "session/prompt: cwd {} is not a directory",
            dir.join("seed.txt").to_string_lossy()
        ))
    );
    assert!(root_is_empty(&root), "the refused prompt created nothing");

    server.close_stdin();
    server.join();
}

/// Test 5 — the folder of a session: the first prompt names it, the same
/// folder again is fine, a different one is refused — and the session
/// keeps running where it ran.
#[test]
fn a_session_keeps_its_folder_and_refuses_a_switch() {
    let dir = workspace("serve-step6-switch");
    let folder_a = dir.join("folder-a");
    let folder_b = dir.join("folder-b");
    fs::create_dir_all(&folder_a).expect("folder-a");
    fs::create_dir_all(&folder_b).expect("folder-b");
    let root = dir.join("sessions");
    let mut server = spawn_server(
        vec![text_turn("one"), text_turn("two"), text_turn("three")],
        root.clone(),
    );
    initialize(&mut server, &dir, false);

    // The first prompt names the session's folder.
    prompt_with(&server, 1, "s1", "hello", Some(&folder_a), None);
    wait(&server, 2, "s1");
    collect_until_idle(&server, "s1");
    drain_until_response(&server, 2);

    // The same folder again: fine.
    prompt_with(&server, 3, "s1", "again", Some(&folder_a), None);
    wait(&server, 4, "s1");
    collect_until_idle(&server, "s1");
    // The second prompt's wait answer lands before the refusal's frame.
    drain_until_response(&server, 4);

    // A different folder: refused with both folders named.
    server.send(json!({
        "jsonrpc": "2.0", "id": 5, "method": "session/prompt",
        "params": {
            "sessionId": "s1",
            "contentBlocks": [{"type": "text", "text": "move"}],
            "cwd": folder_b.to_string_lossy(),
        },
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(5));
    assert_eq!(frame["error"]["code"], json!(-32603));
    assert_eq!(
        frame["error"]["message"],
        json!(format!(
            "session/prompt: the session runs in {}, not {}",
            folder_a.display(),
            folder_b.display()
        ))
    );

    // The session keeps running in its folder: a third prompt, without a
    // cwd, still runs — and the log names folder A.
    prompt(&server, 6, "s1", "third");
    wait(&server, 7, "s1");
    collect_until_idle(&server, "s1");
    assert_eq!(server.request_log().len(), 3, "the refusal left no request");
    let header = log_header(&find_session_log(&root));
    assert_eq!(
        header["cwd"],
        Value::String(folder_a.to_string_lossy().into_owned()),
        "the session header names the first folder"
    );

    server.close_stdin();
    server.join();
}

/// Test 6 — the resumed session starts with the effort its log last
/// recorded: A ran with high through the prompt's param; B, initialized
/// with the low route, resumes and its next prompt carries high.
#[test]
fn a_resumed_session_starts_with_the_last_logged_effort() {
    let dir = workspace("serve-step6-resume-effort");
    let root = dir.join("sessions");

    // A: the route is low, the prompt carries high.
    let mut server_a = spawn_server(vec![text_turn("a")], root.clone());
    initialize(&mut server_a, &dir, false);
    prompt_with(&server_a, 1, "s1", "hello", None, Some("high"));
    wait(&server_a, 2, "s1");
    collect_until_idle(&server_a, "s1");
    server_a.close_stdin();
    server_a.join();
    let id = only_session_id(&root);

    // B: the route is low; the resume finds the log, and the next prompt
    // carries the effort the log last recorded.
    let mut server_b = spawn_server(vec![text_turn("b")], root.clone());
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id);
    assert_eq!(frame["result"], json!({}), "the resume answers ok: {frame}");
    prompt(&server_b, 2, &id, "again");
    wait(&server_b, 3, &id);
    drain_until_response(&server_b, 3);
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request");
    assert!(
        req_b[0].ends_with(r#","reasoning_effort":"high"}"#),
        "the resumed request carries the logged effort: {}",
        &req_b[0][req_b[0].len().saturating_sub(60)..]
    );
    server_b.close_stdin();
    server_b.join();
}

/// Test 7 — two sessions in two folders: each tool runs in its session's
/// folder, so a relative read of `marker.txt` finds a different file per
/// session.
#[test]
fn two_sessions_read_their_own_folders() {
    let dir = workspace("serve-step6-two-folders");
    let folder_a = dir.join("folder-a");
    let folder_b = dir.join("folder-b");
    fs::create_dir_all(&folder_a).expect("folder-a");
    fs::create_dir_all(&folder_b).expect("folder-b");
    fs::write(folder_a.join("marker.txt"), "content-a\n").expect("marker-a");
    fs::write(folder_b.join("marker.txt"), "content-b\n").expect("marker-b");
    let root = dir.join("sessions");

    // A turn that reads the relative `marker.txt` in the session's folder.
    let read_marker = |call_id: &str| Turn {
        content: vec![
            Block::Reasoning("I should read the marker file.".to_string()),
            Block::ToolCall {
                id: call_id.to_string(),
                name: "read".to_string(),
                arguments: "{\"file_path\":\"marker.txt\"}".to_string(),
            },
        ],
        stop_reason: "toolUse".to_string(),
        usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
    };
    // One server, two sessions: the script's turns run in prompt order —
    // A's read, A's answer, B's read, B's answer.
    let script = vec![
        read_marker("call-read-a"),
        text_turn("read a"),
        read_marker("call-read-b"),
        text_turn("read b"),
    ];
    let mut server = spawn_server(script, root.clone());
    initialize(&mut server, &dir, false);

    prompt_with(&server, 1, "sa", "read A", Some(&folder_a), None);
    wait(&server, 2, "sa");
    collect_until_idle(&server, "sa");
    prompt_with(&server, 3, "sb", "read B", Some(&folder_b), None);
    wait(&server, 4, "sb");
    collect_until_idle(&server, "sb");

    let requests = server.request_log();
    assert_eq!(requests.len(), 4, "two turns per session");
    // A's tool result carries A's marker, and never B's.
    assert!(
        requests[1].contains("content-a"),
        "session A's tool result carries its folder's marker"
    );
    assert!(
        !requests[1].contains("content-b"),
        "session A's request never sees B's folder"
    );
    // B's tool result carries B's marker, and never A's.
    assert!(
        requests[3].contains("content-b"),
        "session B's tool result carries its folder's marker"
    );
    assert!(
        !requests[3].contains("content-a"),
        "session B's request never sees A's folder"
    );

    server.close_stdin();
    server.join();
}

// ---------------------------------------------------------------------------
// Piece 8c: sessions run their turns at the same time; one worker per session
// ---------------------------------------------------------------------------

#[test]
fn two_sessions_run_their_turns_at_the_same_time() {
    // (a) Both sessions sit inside a model call at the same time: the gate
    // holds each call until the test releases it, so two entries received
    // with neither model returned prove the overlap — no sleep anywhere.
    let dir = workspace("serve-parallel-turns");
    let (gate, entry_rx, go_tx) = make_gate(&[1, 2]);
    let (mut server, requests) = spawn_gated_server(
        Arc::clone(&gate),
        vec![text_turn("a reply"), text_turn("b reply")],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 2, "sa", "alpha");
    wait(&server, 3, "sa");
    prompt(&server, 4, "sb", "beta");
    wait(&server, 5, "sb");

    // Two entries: one per session. While both are held, neither model has
    // returned — the two sessions are inside their turns at the same time.
    let mut first = recv_entry(&entry_rx);
    let mut second = recv_entry(&entry_rx);
    if first.contains("beta") {
        std::mem::swap(&mut first, &mut second);
    }
    assert!(first.contains("alpha"), "session A's call announced: {first}");
    assert!(second.contains("beta"), "session B's call announced: {second}");

    // Release both calls; both turns run to completion.
    let _ = go_tx.send(());
    let _ = go_tx.send(());

    let mut saw_a = false;
    let mut saw_b = false;
    let mut turn_ends = 0;
    while !saw_a || !saw_b {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.event") => {
                let event = &frame["params"]["event"];
                if event["type"] == json!("turn/end") {
                    assert_eq!(
                        event["data"]["reason"]["kind"],
                        json!("completed"),
                        "the turn completed: {frame}"
                    );
                    turn_ends += 1;
                }
            }
            Some("session.status") => {}
            _ => {
                // The prompt receipts (ids 2 and 4) are bare result frames
                // like the wait answers; skip them.
                if frame["id"] == json!(2) || frame["id"] == json!(4) {
                    continue;
                }
                assert!(
                    frame["id"] == json!(3) || frame["id"] == json!(5),
                    "unexpected frame: {frame}"
                );
                assert_eq!(frame["result"], json!({}));
                if frame["id"] == json!(3) {
                    saw_a = true;
                } else {
                    saw_b = true;
                }
            }
        }
    }
    assert_eq!(turn_ends, 2, "both turns ended");
    assert_eq!(requests.lock().unwrap().len(), 2, "one request per session");

    server.close_stdin();
    server.join();
}

#[test]
fn one_session_two_prompts_run_in_order_without_an_idle_between() {
    // (b) The first turn is gated, and the second prompt's receipt confirms
    // it is queued while the turn runs. The second request carries the first
    // turn's reply — it was built after the first model call returned (no
    // overlap), and the session never went idle between the two turns.
    let dir = workspace("serve-parallel-order");
    let (gate, entry_rx, go_tx) = make_gate(&[1]);
    let (mut server, requests) = spawn_gated_server(
        Arc::clone(&gate),
        vec![text_turn("first reply"), text_turn("second reply")],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 2, "sa", "one");
    wait(&server, 3, "sa");
    let first = recv_entry(&entry_rx);
    assert!(first.contains("one"), "the first call announced: {first}");

    // Queued while the first turn is inside its model call. The receipt
    // confirms the reader admitted it before the gate releases: releasing
    // earlier could end the first turn into an idle before the prompt is
    // admitted, and the wait would resolve between the two turns.
    prompt(&server, 4, "sa", "two");

    let mut statuses = Vec::new();
    let mut turn_ends = 0;
    loop {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") => {
                assert_eq!(frame["params"]["sessionId"], "sa");
                statuses.push(frame["params"]["status"].as_str().unwrap().to_string());
            }
            Some("session.event") => {
                if frame["params"]["event"]["type"] == json!("turn/end") {
                    turn_ends += 1;
                }
            }
            _ => {
                // The first prompt's receipt (id 2) is a bare result frame
                // like the wait answer; skip it until the second one (id 4)
                // confirms the prompt is admitted.
                assert!(
                    frame["id"] == json!(2) || frame["id"] == json!(4),
                    "unexpected frame: {frame}"
                );
                if frame["id"] == json!(4) {
                    break;
                }
            }
        }
    }

    let _ = go_tx.send(());

    // The second call announces only after the first model call returned:
    // its request carries the first reply.
    let second = recv_entry(&entry_rx);
    assert!(
        second.contains("first reply"),
        "the second request extends the first turn's reply: {second}"
    );
    assert!(second.contains("two"), "the second prompt is in the request");

    let mut saw_wait = false;
    while !saw_wait {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") => {
                assert_eq!(frame["params"]["sessionId"], "sa");
                statuses.push(frame["params"]["status"].as_str().unwrap().to_string());
            }
            Some("session.event") => {
                if frame["params"]["event"]["type"] == json!("turn/end") {
                    turn_ends += 1;
                }
            }
            _ => {
                // The receipts (ids 2 and 4) are bare result frames like the
                // wait answer; skip them.
                if frame["id"] == json!(2) || frame["id"] == json!(4) {
                    continue;
                }
                assert_eq!(frame["id"], json!(3), "the wait answer: {frame}");
                assert_eq!(frame["result"], json!({}));
                saw_wait = true;
            }
        }
    }
    // No idle between the turns: exactly one running, then idle.
    assert_eq!(statuses, ["running", "idle"], "no idle between the turns");
    assert_eq!(turn_ends, 2, "both turns ended");
    let log = requests.lock().unwrap().clone();
    assert_eq!(log.len(), 2, "one request per turn");
    assert!(log[1].contains("first reply"), "the second request extends the first");

    server.close_stdin();
    server.join();
}

#[test]
fn an_interrupt_of_one_session_leaves_the_other_session_running() {
    // (c) Both sessions are inside model calls; session A is interrupted
    // while session B is running. A's turn ends aborted at its next
    // boundary; B's turn completes normally.
    let dir = workspace("serve-parallel-interrupt");
    let (gate, entry_rx, go_tx) = make_gate(&[1, 2]);
    let (mut server, _requests) = spawn_gated_server(
        Arc::clone(&gate),
        vec![text_turn("a reply"), text_turn("b reply")],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 2, "sa", "alpha");
    wait(&server, 3, "sa");
    prompt(&server, 4, "sb", "beta");
    wait(&server, 5, "sb");

    // Both sessions are inside their model calls; B is running.
    let mut first = recv_entry(&entry_rx);
    let mut second = recv_entry(&entry_rx);
    if first.contains("beta") {
        std::mem::swap(&mut first, &mut second);
    }
    assert!(first.contains("alpha") && second.contains("beta"), "both calls announced");

    // Interrupt A while B runs: the answer arrives without touching B.
    server.send(json!({
        "jsonrpc": "2.0", "id": 6, "method": "session/interrupt",
        "params": {"sessionId": "sa"},
    }));
    // The earlier statuses and receipts may still be queued; scan to the
    // interrupt's answer.
    loop {
        let frame = server.recv();
        if frame["id"] == json!(6) {
            assert_eq!(frame["result"], json!({}), "the interrupt answer: {frame}");
            break;
        }
    }

    let _ = go_tx.send(());
    let _ = go_tx.send(());

    // Drain to both wait answers, collecting each session's turn/end kind.
    let mut kinds: HashMap<String, String> = HashMap::new();
    let mut saw_a = false;
    let mut saw_b = false;
    while !saw_a || !saw_b {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.event") => {
                let event = &frame["params"]["event"];
                if event["type"] == json!("turn/end") {
                    let session = frame["params"]["sessionId"].as_str().unwrap().to_string();
                    kinds.insert(session, event["data"]["reason"]["kind"].as_str().unwrap().to_string());
                }
            }
            Some("session.status") => {}
            _ => {
                // The prompt receipts (ids 2 and 4) are bare result frames
                // like the wait answers; skip them.
                if frame["id"] == json!(2) || frame["id"] == json!(4) {
                    continue;
                }
                assert_eq!(frame["result"], json!({}), "unexpected frame: {frame}");
                if frame["id"] == json!(3) {
                    saw_a = true;
                } else if frame["id"] == json!(5) {
                    saw_b = true;
                } else {
                    panic!("unexpected frame: {frame}");
                }
            }
        }
    }
    assert_eq!(
        kinds.get("sa").map(String::as_str),
        Some("aborted"),
        "the interrupted session's turn ended aborted: {kinds:?}"
    );
    assert_eq!(
        kinds.get("sb").map(String::as_str),
        Some("completed"),
        "the other session's turn completed: {kinds:?}"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn answering_one_session_approval_unblocks_only_that_session() {
    // (d) Both sessions wait on their own escalated write. Answering B's
    // ask first unblocks only B: B's turn completes (its second request is
    // on the wire, its file exists) while A's ask is still unanswered (its
    // turn made no second request and its file was never created).
    let dir = workspace("serve-parallel-approvals");
    let target_a = tmp_target("parallel-a");
    let target_b = tmp_target("parallel-b");
    let _ = fs::remove_file(&target_a);
    let _ = fs::remove_file(&target_b);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let factory_requests = Arc::clone(&requests);
    let factory_a = target_a.clone();
    let factory_b = target_b.clone();
    let mut server = spawn_with_factory(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(ApprovalModel {
                requests: Arc::clone(&factory_requests),
                target_a: factory_a.clone(),
                target_b: factory_b.clone(),
                calls: 0,
            }) as Box<dyn Model>
        }),
        Arc::clone(&requests),
        Arc::new(AtomicBool::new(false)),
        dir.join("sessions"),
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        // Piece 9d: a scripted model never retries.
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "sa", "ESC-A");
    wait(&server, 3, "sa");
    prompt(&server, 4, "sb", "ESC-B");
    wait(&server, 5, "sb");

    // Collect both approval requests; each carries its own session id.
    let mut asks: HashMap<String, Value> = HashMap::new();
    while asks.len() < 2 {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            let session = frame["params"]["sessionId"].as_str().unwrap().to_string();
            assert!(
                session == "sa" || session == "sb",
                "the ask names a known session: {frame}"
            );
            asks.insert(session, frame["id"].clone());
        }
    }
    assert!(
        asks.contains_key("sa") && asks.contains_key("sb"),
        "both sessions have an ask: {asks:?}"
    );

    // Answer B first.
    server.send(json!({
        "jsonrpc": "2.0", "id": asks["sb"],
        "result": {"outcome": "allowed-once"},
    }));

    // B completes: drain to B's wait answer.
    let mut saw_b = false;
    while !saw_b {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") | Some("session.event") => {}
            _ => {
                assert_eq!(frame["id"], json!(5), "B's wait answer: {frame}");
                assert_eq!(frame["result"], json!({}));
                saw_b = true;
            }
        }
    }

    // Only B unblocked: B's second request is on the wire and its file
    // exists; A made no second request and its file was never created.
    let log = requests.lock().unwrap().clone();
    let a_requests = log.iter().filter(|r| r.contains("ESC-A")).count();
    let b_requests = log.iter().filter(|r| r.contains("ESC-B")).count();
    assert_eq!(b_requests, 2, "B's turn ran its second model call: {log:?}");
    assert_eq!(a_requests, 1, "A is still waiting on its ask: {log:?}");
    assert_eq!(
        fs::read_to_string(&target_b).expect("B's file was written"),
        "b content"
    );
    assert!(!target_a.exists(), "A's file was never created");

    // Now answer A: it completes too.
    server.send(json!({
        "jsonrpc": "2.0", "id": asks["sa"],
        "result": {"outcome": "allowed-once"},
    }));
    let mut saw_a = false;
    while !saw_a {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") | Some("session.event") => {}
            _ => {
                assert_eq!(frame["id"], json!(3), "A's wait answer: {frame}");
                assert_eq!(frame["result"], json!({}));
                saw_a = true;
            }
        }
    }
    assert_eq!(
        fs::read_to_string(&target_a).expect("A's file was written"),
        "a content"
    );
    let _ = fs::remove_file(&target_a);
    let _ = fs::remove_file(&target_b);

    server.close_stdin();
    server.join();
}

#[test]
fn closing_stdin_with_two_running_turns_ends_both_and_returns() {
    // (e) Two turns are running: A is blocked on its approval ask, B is
    // inside a model call; A's second prompt is queued behind the running
    // turn. stdin closes with both running. The reader sets the global stop
    // flag before it rejects the asks, so A's rejection — and the turn/end
    // that follows it — proves the close was processed: the queued prompt
    // is then dropped unclaimed, B's call ends at its boundary, both logs
    // end with turn/end, and the server returns.
    let dir = workspace("serve-parallel-stdin-close");
    let target = tmp_target("parallel-stdin-close");
    let _ = fs::remove_file(&target);
    let (gate, entry_rx, go_tx) = make_gate(&[]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let factory_requests = Arc::clone(&requests);
    let factory_gate = Arc::clone(&gate);
    let factory_target = target.clone();
    let mut server = spawn_with_factory(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(StdinCloseModel {
                requests: Arc::clone(&factory_requests),
                target: factory_target.clone(),
                gate: Arc::clone(&factory_gate),
                calls: 0,
            }) as Box<dyn Model>
        }),
        Arc::clone(&requests),
        Arc::new(AtomicBool::new(false)),
        dir.join("sessions"),
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        // Piece 9d: a scripted model never retries.
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "sa", "ALPHA-MARK");
    prompt(&server, 3, "sa", "BETA-QUEUED-MARK");
    prompt(&server, 4, "sb", "GAMMA-MARK");
    wait(&server, 5, "sa");
    wait(&server, 6, "sb");

    // A is blocked on its ask (the request is on the wire) and B is inside
    // its model call (the gate announced it): two turns are running.
    loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            assert_eq!(frame["params"]["sessionId"], "sa", "A's ask: {frame}");
            break;
        }
    }
    let entry = recv_entry(&entry_rx);
    assert!(entry.contains("GAMMA-MARK"), "B's call announced: {entry}");

    // Close stdin with both turns running. The reader sets the stop flag
    // before it rejects the ask, so A's turn ends at its next boundary and
    // the queued prompt is dropped unclaimed.
    gate.closed.store(true, Ordering::SeqCst);
    server.close_stdin();

    // A's turn/end on the wire: the close was processed, so every later
    // claim sees the stop flag. Now release B's call: it ends at its
    // boundary the way a live call does.
    loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("session.event")
            && frame["params"]["sessionId"] == json!("sa")
            && frame["params"]["event"]["type"] == json!("turn/end")
        {
            break;
        }
    }
    let _ = go_tx.send(());

    // The server returns: the dispatcher joined every worker.
    server.join();

    // Two logs; each ends with a turn/end event.
    let logs = find_session_logs(&dir.join("sessions"));
    assert_eq!(logs.len(), 2, "two session logs");
    for log in &logs {
        let contents = fs::read_to_string(log).expect("the log reads");
        let last = contents
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<Value>(line).ok())
            .expect("a parseable line");
        assert_eq!(
            last["type"],
            json!("turn/end"),
            "the log ends with turn/end: {log:?}"
        );
    }

    // The queued prompt was dropped, never claimed: A's two calls (the
    // escalation and the boundary end after the rejection) plus B's one.
    let log = requests.lock().unwrap().clone();
    assert_eq!(log.len(), 3, "the queued prompt was dropped: {log:?}");
    assert!(
        log.iter().all(|r| !r.contains("BETA-QUEUED-MARK")),
        "the queued prompt never reached a model call: {log:?}"
    );
    assert!(!target.exists(), "the rejected file was not created");
}

// ---------------------------------------------------------------------------
// Piece 9d: the retry schedule — failures between good responses, over a
// real socket. The scripted server fails a call (a dropped connection or an
// error status); the live model retries on the schedule the turn carries,
// the loop writes one `llm/retry` per retried attempt, and the window gets
// a reset delta before every wait.
// ---------------------------------------------------------------------------

/// Every event of the one session log under `root`, in file order.
fn session_log_events(root: &Path) -> Vec<Value> {
    let log = find_session_log(root);
    let contents = fs::read_to_string(&log).expect("the session log reads");
    contents
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

/// The `llm/retry` events of the session log under `root`, in order.
fn llm_retry_events(root: &Path) -> Vec<Value> {
    session_log_events(root)
        .into_iter()
        .filter(|event| event["type"] == json!("llm/retry"))
        .collect()
}

/// The `assistant/message` events of the session log under `root`.
fn assistant_message_events(root: &Path) -> Vec<Value> {
    session_log_events(root)
        .into_iter()
        .filter(|event| event["type"] == json!("assistant/message"))
        .collect()
}

/// A good SSE response as a [`Behavior`].
fn good_sse(text: &str) -> Behavior {
    Behavior::Sse(SseScript {
        chunks: vec![text_chunk(text), final_chunk("stop"), SSE_DONE.to_string()],
        hold: false,
    })
}

/// The `session.delta` frames carrying a reset among `frames`.
fn reset_delta_frames(frames: &[Value]) -> Vec<&Value> {
    frames
        .iter()
        .filter(|frame| {
            frame["method"] == json!("session.delta")
                && frame["params"]["kind"] == json!("reset")
        })
        .collect()
}

/// The reason kind of the turn's `turn/end` event among `frames`.
fn turn_end_kind(frames: &[Value]) -> Value {
    for frame in frames {
        if frame["method"] == json!("session.event")
            && frame["params"]["event"]["type"] == json!("turn/end")
        {
            return frame["params"]["event"]["data"]["reason"]["kind"].clone();
        }
    }
    panic!("no turn/end event among the frames: {frames:#?}");
}

#[test]
fn a_dropped_connection_then_a_good_reply_completes_the_turn_once() {
    let dir = workspace("serve-retry-drop");
    let sessions = dir.join("sessions");
    let server = ModelServer::spawn_behaviors(vec![
        Behavior::Drop,
        good_sse("hello after retry"),
    ]);
    let mut client = spawn_server_live(server.base_url.clone(), sessions.clone());
    initialize_with_deltas(&mut client, &dir, false, true);

    prompt(&client, 1, "s1", "hello");
    let frames = collect_until_idle(&client, "s1");

    // The turn completed over the retry: the drop ended one call, the good
    // reply ended the next.
    assert_eq!(
        turn_end_kind(&frames),
        json!("completed"),
        "the retried turn completed: {frames:#?}"
    );
    assert_eq!(
        server.connection_count(),
        2,
        "two model calls: the drop and the good reply"
    );

    // The window saw the failed attempt's partial state dropped: one reset
    // delta before the wait.
    assert_eq!(
        reset_delta_frames(&frames).len(),
        1,
        "one reset delta before the retry wait: {frames:#?}"
    );

    // The reply landed once, and the retried attempt is one `llm/retry`.
    let replies = assistant_message_events(&sessions);
    assert_eq!(replies.len(), 1, "the reply was logged once: {replies:#?}");
    let contents = fs::read_to_string(find_session_log(&sessions)).expect("the log");
    assert_eq!(
        contents.matches("hello after retry").count(),
        1,
        "the reply text landed once: {contents}"
    );
    let retries = llm_retry_events(&sessions);
    assert_eq!(retries.len(), 1, "one llm/retry for the dropped call: {retries:#?}");
    assert_eq!(retries[0]["data"]["retry"], json!(1));
    assert_eq!(retries[0]["data"]["maxRetries"], json!(5));
    assert_eq!(retries[0]["data"]["delayMs"], json!(5));
    assert!(
        retries[0]["data"]["failure"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "the retry event names the failure: {retries:#?}"
    );

    client.close_stdin();
    client.join();
}

#[test]
fn two_transient_statuses_then_a_good_reply_retry_twice() {
    let dir = workspace("serve-retry-503");
    let sessions = dir.join("sessions");
    let server = ModelServer::spawn_behaviors(vec![
        Behavior::Status {
            code: 503,
            reason: "Service Unavailable",
            body: "upstream busy".to_string(),
        },
        Behavior::Status {
            code: 503,
            reason: "Service Unavailable",
            body: "upstream busy again".to_string(),
        },
        good_sse("third time"),
    ]);
    let mut client = spawn_server_live(server.base_url.clone(), sessions.clone());
    initialize_with_deltas(&mut client, &dir, false, true);

    prompt(&client, 1, "s1", "hello");
    let frames = collect_until_idle(&client, "s1");

    assert_eq!(
        turn_end_kind(&frames),
        json!("completed"),
        "the twice-retried turn completed: {frames:#?}"
    );
    assert_eq!(server.connection_count(), 3, "three model calls");
    assert_eq!(
        reset_delta_frames(&frames).len(),
        2,
        "a reset delta before each of the two waits: {frames:#?}"
    );
    assert_eq!(assistant_message_events(&sessions).len(), 1);

    let retries = llm_retry_events(&sessions);
    assert_eq!(retries.len(), 2, "two llm/retry events: {retries:#?}");
    assert_eq!(retries[0]["data"]["retry"], json!(1));
    assert_eq!(retries[1]["data"]["retry"], json!(2));
    assert_eq!(retries[0]["data"]["delayMs"], json!(5));
    assert_eq!(retries[1]["data"]["delayMs"], json!(5));
    assert!(
        retries[1]["data"]["failure"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("503")),
        "the status line names the failure: {retries:#?}"
    );

    client.close_stdin();
    client.join();
}

#[test]
fn a_bad_request_status_ends_the_turn_without_retrying() {
    let dir = workspace("serve-retry-400");
    let sessions = dir.join("sessions");
    // A 400 is not on the transient list: the turn ends with the server's
    // error, no retry, no reset.
    let server = ModelServer::spawn_behaviors(vec![Behavior::Status {
        code: 400,
        reason: "Bad Request",
        body: "invalid model".to_string(),
    }]);
    let mut client = spawn_server_live(server.base_url.clone(), sessions.clone());
    initialize_with_deltas(&mut client, &dir, false, true);

    prompt(&client, 1, "s1", "hello");
    let frames = collect_until_idle(&client, "s1");

    assert_eq!(
        turn_end_kind(&frames),
        json!("error"),
        "the turn ended with the error: {frames:#?}"
    );
    assert_eq!(
        server.connection_count(),
        1,
        "the non-retryable status was called once"
    );
    assert!(
        reset_delta_frames(&frames).is_empty(),
        "no reset delta: the call never entered a retry wait: {frames:#?}"
    );
    assert!(
        llm_retry_events(&sessions).is_empty(),
        "no llm/retry for a non-retryable status"
    );
    // The error the turn ended with names the server's status and body.
    let error = frames
        .iter()
        .find_map(|frame| {
            (frame["method"] == json!("session.event")
                && frame["params"]["event"]["type"] == json!("turn/end"))
                .then(|| {
                    frame["params"]["event"]["data"]["reason"]["error"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .to_string()
                })
        })
        .expect("the turn/end error");
    assert!(
        error.contains("400") && error.contains("invalid model"),
        "the error names the status and the body: {error}"
    );

    client.close_stdin();
    client.join();
}

#[test]
fn a_length_rejection_ends_the_turn_without_a_model_retry() {
    let dir = workspace("serve-retry-length");
    let sessions = dir.join("sessions");
    // The first turn completes; the second is rejected for length. The loop
    // owns that one: it compacts instead of retrying the model. The
    // conversation is small, so compaction finds no range to shrink — the
    // turn ends with the length error, one model call per prompt, and no
    // `llm/retry` (the live model never retried it).
    let server = ModelServer::spawn_behaviors(vec![
        good_sse("first done"),
        Behavior::Status {
            code: 400,
            reason: "Bad Request",
            body: "request exceeds the context window: prompt (300000 tokens) leaves no room to answer".to_string(),
        },
    ]);
    let mut client = spawn_server_live(server.base_url.clone(), sessions.clone());
    initialize_with_deltas(&mut client, &dir, false, true);

    prompt(&client, 1, "s1", "first");
    let frames = collect_until_idle(&client, "s1");
    assert_eq!(turn_end_kind(&frames), json!("completed"));

    prompt(&client, 2, "s1", "second");
    let frames = collect_until_idle(&client, "s1");
    assert_eq!(
        turn_end_kind(&frames),
        json!("error"),
        "the length rejection ended the turn: {frames:#?}"
    );
    assert_eq!(
        server.connection_count(),
        2,
        "one model call per prompt; no model retry and no summary call"
    );
    assert!(
        llm_retry_events(&sessions).is_empty(),
        "the length rejection is not a model retry"
    );
    // The loop's rejection path resets the window before compacting.
    assert!(
        !reset_delta_frames(&frames).is_empty(),
        "the rejection path reset the window: {frames:#?}"
    );
    let error = frames
        .iter()
        .find_map(|frame| {
            (frame["method"] == json!("session.event")
                && frame["params"]["event"]["type"] == json!("turn/end"))
                .then(|| {
                    frame["params"]["event"]["data"]["reason"]["error"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .to_string()
                })
        })
        .expect("the turn/end error");
    assert!(
        error.contains("rejected the request for length"),
        "the error names the length rejection: {error}"
    );

    client.close_stdin();
    client.join();
}

/// The 2026-12-31 gap 46d7628 left: a reopened session's newest tool result
/// is dense hex — the byte fallback (0.25 tokens per byte) prices the
/// conversation under the trigger, the request goes out, and the server
/// refuses it for length. The shared body of the two tests: `refusal` is
/// the status body the server answers the reopened session's first prompt
/// with — carrying "prompt (N tokens)" or not.
///
/// The loop must price the refusal with the real size (N, or the window
/// when it names none), compact, and — the summary splices a checkpoint
/// but the estimate stands over the trigger — shorten the largest result,
/// the newest included, so the one retry goes out under the trigger and
/// the turn completes.
fn dense_result_refused_shortens_and_retries(name: &str, refusal: &str) {
    let dir = workspace(name);
    let root = dir.join("sessions");
    // Dense lines: decimal digits for the older file, hex for the big one,
    // so the markers below tell the two apart. The read tool keeps both
    // files whole (under the 51,200-byte output cap and the line cap).
    let decimal_line = "0123456789".repeat(200);
    let hex_line = "0123456789abcdef".repeat(125);
    let decimal = std::iter::repeat_n(decimal_line.as_str(), 4)
        .collect::<Vec<&str>>()
        .join("\n");
    let big = std::iter::repeat_n(hex_line.as_str(), 25)
        .collect::<Vec<&str>>()
        .join("\n");
    fs::write(dir.join("mid.txt"), &decimal).expect("mid.txt");
    fs::write(dir.join("big.txt"), &big).expect("big.txt");
    // The markers: the decimal run never sits in hex text (hex breaks it
    // with "abcdef"), the hex run never sits in decimal text.
    let decimal_marker = "01234567890123456789";
    let hex_marker = "abcdef0123456789abcdef";
    let compact_at = dsh_agent::compaction::DEFAULT_COMPACT_AT;
    let small = json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15});

    // A: two prompts — the older one reads mid.txt and answers, the newer
    // one reads big.txt and answers. The basis stays tiny (the usage is
    // small), so A compacts nothing and the log is a plain conversation.
    let model_a = ModelServer::spawn(vec![]);
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let factory_a = {
        let script = Arc::new(Mutex::new(VecDeque::from(vec![
            read_big_turn("mid.txt", "call-mid", small.clone()),
            read_big_turn("big.txt", "call-big", small.clone()),
            usage_turn(vec![Block::Text("noted".to_string())], small.clone(), "stop"),
            usage_turn(vec![Block::Text("done".to_string())], small.clone(), "stop"),
        ])));
        let requests = Arc::clone(&requests_a);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_a = spawn_with_factory(
        model_a.base_url.clone(),
        factory_a,
        requests_a,
        Arc::new(AtomicBool::new(false)),
        root.clone(),
        compact_at,
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 1, "s1", "old");
    wait(&server_a, 2, "s1");
    collect_until_idle(&server_a, "s1");
    prompt(&server_a, 3, "s1", "one");
    wait(&server_a, 4, "s1");
    collect_until_idle(&server_a, "s1");
    assert_eq!(
        server_a.request_log().len(),
        4,
        "A sent four model requests, none compacted"
    );
    server_a.close_stdin();
    server_a.join();
    drop(model_a);
    let id_a = only_session_id(&root);

    // B resumes A's log: no basis, and the fallback estimate of the
    // ~62 KB conversation (~15,500 tokens) sits under the 107,520
    // trigger — the first request goes out whole and the server refuses
    // it for length. The summary and the retry ride the same server:
    // refusal, summary, retry — three connections.
    let model_b = ModelServer::spawn_behaviors(vec![
        Behavior::Status {
            code: 400,
            reason: "Bad Request",
            body: refusal.to_string(),
        },
        good_sse("Progress: the files were read."),
        good_sse("done"),
    ]);
    let mut server_b = spawn_server_live(model_b.base_url.clone(), root.clone());
    // Deltas on: the rejection path's window reset is one of the frames
    // the test reads.
    initialize_with_deltas(&mut server_b, &dir, false, true);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&server_b, 2, &id_a, "two");
    wait(&server_b, 3, &id_a);
    // Everything up to the wait's answer: the resume's trailing idle, the
    // prompt's receipt and the turn's events.
    let mut frames = Vec::new();
    loop {
        let frame = server_b.recv();
        if frame.get("id") == Some(&json!(3)) {
            assert!(frame.get("error").is_none(), "the wait answered: {frame}");
            break;
        }
        frames.push(frame);
    }

    assert_eq!(
        turn_end_kind(&frames),
        json!("completed"),
        "the retried request completed the turn: {frames:#?}"
    );
    assert_eq!(
        model_b.connection_count(),
        3,
        "refusal, summary and retry — one retry only"
    );
    let reqs = model_b.request_log();
    assert_eq!(reqs.len(), 3, "three requests reached the server: {reqs:#?}");
    // The refused request went out whole: the fallback underpriced the
    // dense result and the big text sits in it, unpruned.
    assert!(
        reqs[0].contains(hex_marker) && reqs[0].contains(decimal_marker),
        "the refused request carried the whole conversation"
    );
    // The markers as they sit inside the request's JSON (the constants
    // carry newlines the request escapes; the text between them does not).
    let prune_text = "[... tool result middle pruned ...]";
    assert!(
        !reqs[0].contains(prune_text),
        "the refused request carried no prune marker"
    );
    // The summary request: the conversation up to the range end (mid.txt
    // included) plus the instruction — the big result stays out of it.
    assert!(
        reqs[1].contains("CONTEXT CHECKPOINT COMPACTION")
            && reqs[1].contains(decimal_marker)
            && !reqs[1].contains(hex_marker),
        "the summary request covers the older range alone"
    );
    // The retry: the checkpoint spliced the older range, the newest result
    // shortened with the plan's trim — the request sits far under the
    // trigger the fallback never priced it at.
    assert!(
        reqs[2].contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE)
            && reqs[2].contains(prune_text)
            && !reqs[2].contains(decimal_marker),
        "the retry carries the checkpoint and the shortened result"
    );
    assert!(
        reqs[2].len() < 30_000,
        "the retry request is far under the trigger: {} bytes",
        reqs[2].len()
    );
    assert!(
        llm_retry_events(&root).is_empty(),
        "the length rejection is not a model retry"
    );
    assert!(
        !reset_delta_frames(&frames).is_empty(),
        "the rejection path reset the window: {frames:#?}"
    );

    server_b.close_stdin();
    server_b.join();
}

/// 2026-12-31 (the gap 46d7628 left), refusal with the count: the server
/// names "prompt (N tokens)" over the window; the loop prices the
/// compactor with N and the refused request's bytes, the summary lands,
/// the newest result shortens, and the one retry completes the turn.
#[test]
fn a_dense_result_refused_with_its_token_count_shortens_and_the_retry_completes() {
    dense_result_refused_shortens_and_retries(
        "serve-dense-refusal-count",
        "request exceeds the context window: prompt (131553 tokens), context (131072)",
    );
}

/// The same with a refusal that carries no number: the window stands in
/// for the refused request's size, and the rest is the same.
#[test]
fn a_dense_result_refused_without_a_number_shortens_and_the_retry_completes() {
    dense_result_refused_shortens_and_retries(
        "serve-dense-refusal-no-count",
        "request exceeds the context window: the prompt is too long for the context (131072); requests are never truncated",
    );
}

#[test]
fn six_dropped_connections_end_the_turn_in_error_after_six_calls() {
    let dir = workspace("serve-retry-exhausted");
    let sessions = dir.join("sessions");
    // Five retries with millisecond waits, then the sixth call ends the
    // step: six connections, six `llm/retry` events, the last with no wait.
    let server = ModelServer::spawn_behaviors(vec![Behavior::Drop; 6]);
    let mut client = spawn_server_live(server.base_url.clone(), sessions.clone());
    initialize_with_deltas(&mut client, &dir, false, true);

    prompt(&client, 1, "s1", "hello");
    let frames = collect_until_idle(&client, "s1");

    assert_eq!(
        turn_end_kind(&frames),
        json!("error"),
        "the exhausted schedule ended the turn: {frames:#?}"
    );
    assert_eq!(
        server.connection_count(),
        6,
        "six calls: the five retries and the last attempt"
    );
    let retries = llm_retry_events(&sessions);
    assert_eq!(retries.len(), 6, "one llm/retry per failed attempt: {retries:#?}");
    for (index, retry) in retries.iter().enumerate() {
        assert_eq!(retry["data"]["retry"], json!(index as u64 + 1));
        assert_eq!(retry["data"]["maxRetries"], json!(5));
    }
    assert!(
        retries[..5].iter().all(|r| r["data"]["delayMs"] == json!(5)),
        "the five waits came from the schedule: {retries:#?}"
    );
    assert_eq!(
        retries[5]["data"]["delayMs"],
        json!(0),
        "the last attempt's failure records no wait"
    );
    assert_eq!(
        reset_delta_frames(&frames).len(),
        5,
        "a reset delta before each of the five waits"
    );

    client.close_stdin();
    client.join();
}

#[test]
fn an_interrupt_during_a_long_retry_wait_ends_the_turn_quickly() {
    let dir = workspace("serve-retry-interrupt");
    let sessions = dir.join("sessions");
    // The schedule's first wait is a minute long. The interrupt lands inside
    // the wait: the turn ends as aborted within the poll interval, not after
    // the minute — and the failed attempt is still one `llm/retry`.
    let server = ModelServer::spawn_behaviors(vec![Behavior::Drop; 6]);
    let mut client = spawn_server_live_with(
        server.base_url.clone(),
        sessions.clone(),
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        vec![Duration::from_secs(60); 5],
    );
    initialize_with_deltas(&mut client, &dir, false, true);

    prompt(&client, 1, "s1", "hello");
    // Wait for the reset delta: it proves the first call failed, the attempt
    // was recorded, and the long wait began.
    let mut saw_reset = false;
    while !saw_reset {
        let frame = client.recv();
        saw_reset = frame["method"] == json!("session.delta")
            && frame["params"]["kind"] == json!("reset");
    }
    assert!(
        server.connection_count() >= 1,
        "the first call reached the server"
    );

    let interrupted_at = Instant::now();
    client.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));
    let frames = collect_until_idle(&client, "s1");
    let waited = interrupted_at.elapsed();

    assert_eq!(
        turn_end_kind(&frames),
        json!("aborted"),
        "the interrupt ended the waiting turn: {frames:#?}"
    );
    assert!(
        waited < Duration::from_secs(1),
        "the turn ended within the poll interval, not after the 60 s wait: {waited:?}"
    );
    assert_eq!(
        server.connection_count(),
        1,
        "the interrupt ended the wait; no second call"
    );
    let retries = llm_retry_events(&sessions);
    assert_eq!(retries.len(), 1, "the failed attempt is recorded: {retries:#?}");
    assert_eq!(retries[0]["data"]["delayMs"], json!(60_000));

    client.close_stdin();
    client.join();
}

// ---------------------------------------------------------------------------
// Piece 9c: resume after a prune — the second prompt's pre-check prunes the
// first prompt's big read result instead of summarizing (the pruned
// conversation lands under 90% of the trigger on its own). A's log carries
// the `compaction/prune` event; B resumes that log and runs a fourth prompt;
// its request must equal C's fourth request — the replay rebuilt the pruned
// result exactly.
//
// The script: prompt 1 reads two big files (24 lines of 1800 chars each —
// over the 8192-char prune threshold, under the read tool's caps) and
// answers. Prompt 2's first call reads a small file with the usage that
// prices the next call above the trigger; its second call is the pruned one:
// the plan prunes the first big result, the savings land the estimate under
// 90% of the trigger, and no summary is asked for. Prompt 3 is cheap.
// ---------------------------------------------------------------------------

// The marker as it lands in a request: the conversation text is JSON, and
// the marker's newlines are escaped there, so the search string is the
// bracketed core.
const PRUNE_MARK: &str = "[... tool result middle pruned ...]";

#[test]
fn resume_after_pruning_replays_the_pruned_results_and_the_next_request_matches() {
    let dir = workspace("serve-resume-prune");
    // The big files: 24 lines of 1800 chars. One read result carries them
    // all (~43k chars, over the threshold, under the read tool's 2000-char
    // per-line and 51200-byte caps).
    let big_line = "x".repeat(1800);
    let big = format!(
        "{}\n",
        std::iter::repeat_n(big_line.as_str(), 24)
            .collect::<Vec<&str>>()
            .join("\n")
    );
    fs::write(dir.join("big1.txt"), &big).expect("big1.txt");
    fs::write(dir.join("big2.txt"), &big).expect("big2.txt");
    fs::write(dir.join("small.txt"), "small file\n").expect("small.txt");
    let root_a = dir.join("sessions");
    let root_c = dir.join("sessions-c");
    let compact_at = 2400u64;

    let small = json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15});
    let priced = json!({"inputTokens": 3000, "outputTokens": 5, "totalTokens": 3005});
    let prune_script = || vec![
        read_big_turn("big1.txt", "call-read-1", small.clone()),
        read_big_turn("big2.txt", "call-read-2", small.clone()),
        usage_turn(vec![Block::Text("both read".to_string())], small.clone(), "stop"),
        read_big_turn("small.txt", "call-read-3", priced.clone()),
        usage_turn(vec![Block::Text("second done".to_string())], small.clone(), "stop"),
        usage_turn(vec![Block::Text("third".to_string())], small.clone(), "stop"),
    ];

    // A: three prompts. Each summarizer URL points at an SSE server with one
    // answerable turn: a summary call would be answered, splice a checkpoint
    // and fail the request assertions below — so A's run proves the pre-check
    // pruned without summarizing.
    let model_a = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("unused summary"),
            final_chunk("stop"),
            SSE_DONE.to_string(),
        ],
        hold: false,
    }]);
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let interrupted_a = Arc::new(AtomicBool::new(false));
    let factory_a = {
        let script = Arc::new(Mutex::new(VecDeque::from(prune_script())));
        let requests = Arc::clone(&requests_a);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_a = spawn_with_factory(
        model_a.base_url.clone(),
        factory_a,
        Arc::clone(&requests_a),
        Arc::clone(&interrupted_a),
        root_a.clone(),
        compact_at,
        // Piece 9d: the test schedule — millisecond waits.
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 1, "s1", "first");
    wait(&server_a, 2, "s1");
    collect_until_idle(&server_a, "s1");
    prompt(&server_a, 3, "s1", "second");
    wait(&server_a, 4, "s1");
    collect_until_idle(&server_a, "s1");
    prompt(&server_a, 5, "s1", "third");
    wait(&server_a, 6, "s1");
    collect_until_idle(&server_a, "s1");
    let req_a = server_a.request_log();
    assert_eq!(req_a.len(), 6, "A sent six model requests: {req_a:#?}");
    assert_eq!(
        model_a.connection_count(),
        0,
        "the pre-check pruned; no summary call was made"
    );
    // The pruned second-turn request: the first big result carries the
    // marker and lost its middle (the request shrank by the pruned bytes);
    // no checkpoint replaced anything.
    assert_eq!(
        req_a[4].matches(PRUNE_MARK).count(),
        1,
        "the pruned result carries the marker: {}",
        &req_a[4][..400.min(req_a[4].len())]
    );
    assert!(
        req_a[3].len() - req_a[4].len() > 30_000,
        "the request lost the pruned middle: {} -> {}",
        req_a[3].len(),
        req_a[4].len()
    );
    assert!(
        !req_a[4].contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE),
        "the prune replaced no range with a checkpoint"
    );
    server_a.close_stdin();
    server_a.join();
    drop(model_a);

    // A's log: one prune event, no compaction transaction.
    let events = session_log_events(&root_a);
    let prunes: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == json!("compaction/prune"))
        .collect();
    assert_eq!(prunes.len(), 1, "one pruned result in the log: {events:#?}");
    assert!(
        events.iter().all(|e| e["type"] != json!("compaction/start")),
        "no compaction transaction ran: {events:#?}"
    );
    let id_a = only_session_id(&root_a);

    // C: the same four prompts without any resume — the reference.
    let model_c = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("unused summary"),
            final_chunk("stop"),
            SSE_DONE.to_string(),
        ],
        hold: false,
    }]);
    let mut script_c = prune_script();
    script_c.push(usage_turn(
        vec![Block::Text("fourth".to_string())],
        small.clone(),
        "stop",
    ));
    let requests_c = Arc::new(Mutex::new(Vec::new()));
    let interrupted_c = Arc::new(AtomicBool::new(false));
    let factory_c = {
        let script = Arc::new(Mutex::new(VecDeque::from(script_c)));
        let requests = Arc::clone(&requests_c);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_c = spawn_with_factory(
        model_c.base_url.clone(),
        factory_c,
        Arc::clone(&requests_c),
        Arc::clone(&interrupted_c),
        root_c.clone(),
        compact_at,
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_c, &dir, false);
    prompt(&server_c, 1, "s1", "first");
    wait(&server_c, 2, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 3, "s1", "second");
    wait(&server_c, 4, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 5, "s1", "third");
    wait(&server_c, 6, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 7, "s1", "fourth");
    wait(&server_c, 8, "s1");
    collect_until_idle(&server_c, "s1");
    let req_c = server_c.request_log();
    assert_eq!(req_c.len(), 7, "C sent seven model requests: {req_c:#?}");
    assert_eq!(
        model_c.connection_count(),
        0,
        "C pruned too; no summary call"
    );
    server_c.close_stdin();
    server_c.join();
    drop(model_c);

    // B: resume A's pruned log, then the fourth prompt.
    let model_b = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("unused summary"),
            final_chunk("stop"),
            SSE_DONE.to_string(),
        ],
        hold: false,
    }]);
    let requests_b = Arc::new(Mutex::new(Vec::new()));
    let interrupted_b = Arc::new(AtomicBool::new(false));
    let factory_b = {
        let script = Arc::new(Mutex::new(VecDeque::from(vec![text_turn(
            "fourth-b",
        )])));
        let requests = Arc::clone(&requests_b);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    // B's trigger sits above the byte-fallback estimate of the resumed
    // conversation (~13.5k tokens for ~54k bytes, 2026-12-31: a reopened
    // session's first check prices by the fallback and at the shared 2,400
    // trigger B would compact before its first request): this test checks
    // the replay's bytes, not a compaction decision.
    let mut server_b = spawn_with_factory(
        model_b.base_url.clone(),
        factory_b,
        Arc::clone(&requests_b),
        Arc::clone(&interrupted_b),
        root_a.clone(),
        100_000,
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&server_b, 2, &id_a, "fourth");
    wait(&server_b, 3, &id_a);
    drain_until_response(&server_b, 3);
    assert_eq!(
        model_b.connection_count(),
        0,
        "the resumed run needed no summary call"
    );
    server_b.close_stdin();
    server_b.join();
    drop(model_b);

    // B's request equals C's fourth request: the replayed pruned result —
    // head, marker and tail rebuilt from the log — produced the same bytes.
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    assert_eq!(
        req_b[0].matches(PRUNE_MARK).count(),
        1,
        "the replayed request carries the pruned result"
    );
    assert!(
        !req_b[0].contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE),
        "the replay carried no checkpoint"
    );
    assert_eq!(
        normalize_time_line(&req_b[0]),
        normalize_time_line(&req_c[6]),
        "the resumed fourth request differs from the reference"
    );
}

// Piece W3 step 3: the agent can search and read the web through bash.
// The tests need the normal sandbox (systemd-run + bwrap), so they are
// ignored; the real search needs the network too.

/// The built `dsh-web` binary: the tests need it built
/// (`cargo build --release -p dsh-web`).
fn dsh_web_binary() -> PathBuf {
    let binary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("release")
        .join("dsh-web");
    assert!(binary.is_file(), "dsh-web is not built: {binary:?}");
    binary
}

/// Serves `body` on 127.0.0.1 and returns (body, port). The thread runs
/// until it answers the first connection.
fn tiny_page(body: &str) -> (u16, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the tiny page");
    let port = listener.local_addr().expect("local addr").port();
    let body = body.to_string();
    let payload_body = body.clone();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept the tiny page");
        let mut buf = [0u8; 8192];
        let _ = stream.read(&mut buf);
        let mut payload = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload_body.len()
        );
        payload.push_str(&payload_body);
        let _ = stream.write_all(payload.as_bytes());
    });
    (port, body)
}

/// Runs one scripted `bash` call of `dsh-web` and returns the tool result.
fn run_web_command(command: &str, prompt_text: &str) -> (Vec<Value>, String) {
    let arguments = json!({
        "command": command,
        "description": "run a dsh-web command",
    })
    .to_string();
    let script = vec![
        Turn {
            content: vec![Block::ToolCall {
                id: "call-bash-1".to_string(),
                name: "bash".to_string(),
                arguments,
            }],
            stop_reason: "toolUse".to_string(),
            usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
        },
        text_turn("done"),
    ];
    let dir = workspace("web-e2e");
    let mut server = spawn_server(script, dir.join("sessions"));
    initialize(&mut server, &dir, false);
    prompt(&server, 2, "s1", prompt_text);
    let frames = collect_until_idle(&server, "s1");
    server.close_stdin();
    server.join();
    for frame in &frames {
        let method = frame.get("method").and_then(Value::as_str);
        assert_ne!(
            method,
            Some("approval/request"),
            "no approval request: {frame}"
        );
    }
    let requests = server.request_log();
    assert!(
        requests.len() >= 2,
        "the turn asked the model twice so the tool result is in the log: {requests:#?}"
    );
    let r2: Value = serde_json::from_str(&requests[1]).expect("request JSON");
    let tool_result = r2["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("a tool message after the scripted call");
    let content = tool_result["content"].as_str().expect("tool content").to_string();
    (frames, content)
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn bash_fetches_a_page_inside_the_normal_sandbox() {
    let body = "dsh-web page body";
    let (port, body) = tiny_page(body);
    let url = format!("http://127.0.0.1:{port}/page");
    let binary = dsh_web_binary();
    let command = format!("{} fetch {url} --query \"body\"", binary.display());
    let (_frames, content) = run_web_command(&command, "fetch the page");
    assert!(
        content.contains(body.as_str()),
        "the tool result must contain the page text: {content}"
    );
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn real_dsh_web_search_through_the_sandboxed_bash_path() {
    let binary = dsh_web_binary();
    let command = format!("{} search \"rust programming\" --zh \"rust 编程\"", binary.display());
    let (_frames, content) = run_web_command(&command, "search the web");
    println!("{content}");
    assert!(
        content.contains("[web_search]"),
        "the tool result must carry the [web_search] line: {content}"
    );
    assert!(
        content.lines().any(|line| line.starts_with("1. ")),
        "the tool result must carry a numbered result: {content}"
    );
}

// ---------------------------------------------------------------------------
// Piece B3: the library index stays fresh
// ---------------------------------------------------------------------------

/// Waits until `path` carries at least `count` lines, or fails after the
/// timeout naming what the file held. The refresh writes files, not wire
/// frames: this is a bounded condition wait, so a broken test never hangs
/// the suite forever.
fn wait_for_lines(path: &Path, count: usize, timeout: Duration) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    loop {
        let lines: Vec<String> = fs::read_to_string(path)
            .ok()
            .map(|text| text.lines().map(str::to_string).collect())
            .unwrap_or_default();
        if lines.len() >= count {
            return lines;
        }
        if Instant::now() >= deadline {
            panic!(
                "{} never reached {count} lines within {timeout:?}: {lines:?}",
                path.display()
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// A fake library folder for the refresh tests: `src/cli.py` — the file the
/// binary's test requires — and a `src/refresh.py` that proves its own runs
/// through a marker file. The script holds an `O_EXCL` lock while it runs:
/// a second run at the same time appends `OVERLAP` instead of `RUN`, then
/// sleeps a moment and releases the lock. With `fail` it exits non-zero
/// without writing a `RUN` line. Returns the folder guard and the marker
/// file; the folder name carries the nanoseconds of the clock, so an old
/// leftover never collides, and it is removed when the test ends.
fn fake_library_for_refresh(name: &str, fail: bool) -> (TempFolder, PathBuf) {
    let dir =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}-{}", std::process::id(), nanos()));
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("library src");
    fs::write(src.join("cli.py"), "# the library CLI\n").expect("cli.py");
    let marker = dir.join("refresh.log");
    let lock = dir.join("refresh.lock");
    let py_fail = if fail { "True" } else { "False" };
    fs::write(
        src.join("refresh.py"),
        format!(
            r#"import os, sys, time
MARKER = r"{marker}"
LOCK = r"{lock}"
try:
    fd = os.open(LOCK, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
except FileExistsError:
    with open(MARKER, "a") as f:
        f.write("OVERLAP\n")
    sys.exit(1)
os.close(fd)
if {fail}:
    os.unlink(LOCK)
    sys.exit(1)
with open(MARKER, "a") as f:
    f.write("RUN\n")
time.sleep(0.3)
os.unlink(LOCK)
"#,
            marker = marker.display(),
            lock = lock.display(),
            fail = py_fail,
        ),
    )
    .expect("refresh.py");
    (TempFolder::new(dir), marker)
}

/// Starts `serve` over the in-memory channels with a scripted model and a
/// library folder (piece B3).
fn spawn_server_with_library(
    script: Vec<Turn>,
    sessions_root: PathBuf,
    library: PathBuf,
) -> Server {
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
        dsh_agent::compaction::DEFAULT_COMPACT_AT,
        // Piece 9d: a scripted model never retries, so the schedule is
        // irrelevant here.
        dsh_agent::live::default_retry_delays(),
        Some(library),
    )
}

#[test]
fn the_library_refreshes_at_start_and_after_a_turn() {
    let (library, marker) = fake_library_for_refresh("b3-refresh-turns-lib", false);
    let dir = workspace("b3-refresh-turns");
    let mut server = spawn_server_with_library(
        vec![text_turn("hi there")],
        dir.join("sessions"),
        library.to_path_buf(),
    );
    initialize(&mut server, &dir, false);
    prompt(&server, 1, "s1", "hello");
    wait(&server, 2, "s1");
    collect_until_idle(&server, "s1");

    // One refresh at serve start, one after the turn ended: exactly two
    // `RUN` lines. The request asked while the first refresh ran queued one
    // more behind it, so an `OVERLAP` line would fail the test here.
    let lines = wait_for_lines(&marker, 2, Duration::from_secs(20));
    assert_eq!(
        lines,
        ["RUN", "RUN"],
        "serve start and the ended turn each refresh once, never at once: {lines:?}"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn a_failing_refresh_changes_nothing_in_the_answers() {
    let (library, _marker) = fake_library_for_refresh("b3-refresh-fail-lib", true);
    let dir = workspace("b3-refresh-fail");
    let mut server = spawn_server_with_library(
        vec![text_turn("hi there")],
        dir.join("sessions"),
        library.to_path_buf(),
    );
    initialize(&mut server, &dir, false);
    prompt(&server, 1, "s1", "hello");
    wait(&server, 2, "s1");

    // The turn answers exactly as it would without a library: the failing
    // refresh is one line on stderr and never touches the session.
    let frames = collect_until_idle(&server, "s1");
    let answer = frames
        .iter()
        .filter(|frame| frame["method"] == json!("session.event"))
        .filter_map(|frame| {
            let event = &frame["params"]["event"];
            if event["type"] != json!("assistant/message") {
                return None;
            }
            event["data"]["message"]["content"][0]["text"]
                .as_str()
                .map(str::to_string)
        })
        .next()
        .expect("an assistant/message event carrying the answer");
    assert_eq!(answer, "hi there", "the failing refresh left the answer alone");

    server.close_stdin();
    server.join();
}

#[test]
fn the_refresher_never_runs_two_at_once() {
    let (library, marker) = fake_library_for_refresh("b3-refresher-queue-lib", false);
    let refresher = dsh_agent::serve::LibraryRefresher::new(&library);
    // One runs now; the two requests behind it queue exactly one more —
    // `request` sets the running flag before it returns, so the order below
    // is fixed no matter how fast the thread starts.
    refresher.request();
    refresher.request();
    refresher.request();

    // The running refresh and the one queued behind it, and no third: a
    // queued flag is consumed once per finished run. Two `RUN` lines and no
    // `OVERLAP` prove no two ran at once.
    let lines = wait_for_lines(&marker, 2, Duration::from_secs(20));
    assert_eq!(
        lines,
        ["RUN", "RUN"],
        "the running refresh and the one queued behind it, never two at once: {lines:?}"
    );
}

// ---------------------------------------------------------------------------
// Piece 11: the per-turn file-change reports on the wire
// ---------------------------------------------------------------------------

/// A turn whose model writes one new file, then finishes: the shape every
/// change-report test scripts.
fn write_new_file_turns(file: &str, content: &str) -> Vec<Turn> {
    vec![
        Turn {
            content: vec![Block::ToolCall {
                id: "call-write-note".to_string(),
                name: "write".to_string(),
                arguments: json!({"file_path": file, "content": content}).to_string(),
            }],
            stop_reason: "toolUse".to_string(),
            usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
        },
        text_turn("done"),
    ]
}

/// Finds the one `session.changes` notification of a frame batch, or None.
fn changes_notification(frames: &[Value]) -> Option<&Value> {
    frames.iter().find(|frame| {
        frame.get("method").and_then(Value::as_str) == Some("session.changes")
    })
}

/// The saved report of one turn under the sessions root, found by walking:
/// the project-key directory layer between the root and the session dir is
/// not known ahead of time (the same walk the store does).
fn find_saved_change(dir: &Path, turn: u64) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                stack.push(path);
            } else if name == format!("turn-{turn}.json") && path.parent().map(|p| p.ends_with("changes")).unwrap_or(false) {
                return Some(path);
            }
        }
    }
    None
}

#[test]
fn session_changes_reports_files_changed_by_the_turn() {
    let dir = workspace("serve-changes-report");
    fs::write(dir.join("seed.txt"), "seed\n").expect("seed");
    // The sessions root sits outside the snapshot folder, as in production
    // (`~/.local/share/dsh-rs/sessions`): a log growing inside the folder
    // would itself look like a change to the next turn.
    let sessions_root =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("serve-changes-sessions");
    let _ = fs::remove_dir_all(&sessions_root);
    fs::create_dir_all(&sessions_root).expect("sessions root");

    // The session id in the v4 form the client uses, so the log keeps it.
    let session = "session-12345678-1234-4123-8123-123456789abc";
    assert!(dsh_agent::session_log::is_session_v4_id(session));

    // Turn 1 writes a new file; turn 2 changes nothing.
    let mut script = write_new_file_turns("noted.txt", "noted\n");
    script.push(text_turn("nothing to do"));
    let mut server = spawn_server(script, sessions_root.clone());
    initialize(&mut server, &dir, false);

    prompt(&server, 2, session, "write the note");
    let frames = collect_until_idle(&server, session);

    // The notification: session, turn, and the file with its status.
    let notification = changes_notification(&frames)
        .expect("a session.changes notification after the turn");
    let params = &notification["params"];
    assert_eq!(params["sessionId"], json!(session));
    assert_eq!(params["turn"], json!(1));
    let files = params["files"].as_array().expect("files array");
    let noted = files
        .iter()
        .find(|f| f["path"] == json!("noted.txt"))
        .expect("the written file in the report");
    assert_eq!(noted["status"], json!("added"));
    assert_eq!(noted["added"], json!(1));
    assert!(
        noted["diff"].as_str().is_some_and(|d| d.contains("+noted")),
        "the unified diff travels with the report: {}",
        noted["diff"]
    );

    // The saved report beside the session log: same payload, mode 0600.
    let saved = find_saved_change(&sessions_root, 1)
        .expect("the saved turn-1 report under the sessions root");
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(&saved).expect("metadata").permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "the saved report must be 0600");
    let saved_value: Value =
        serde_json::from_str(&fs::read_to_string(&saved).expect("read the report"))
            .expect("the report is JSON");
    assert_eq!(saved_value["sessionId"], json!(session));
    assert_eq!(saved_value["turn"], json!(1));
    assert_eq!(saved_value["files"][0]["path"], json!("noted.txt"));

    // The second turn changes nothing: no second notification, and only
    // one saved report.
    prompt(&server, 3, session, "do nothing");
    let frames2 = collect_until_idle(&server, session);
    assert!(
        changes_notification(&frames2).is_none(),
        "a turn without file changes sends no session.changes: {frames2:#?}"
    );
    assert!(
        find_saved_change(&sessions_root, 2).is_none(),
        "a turn without file changes saves no report"
    );
    assert!(find_saved_change(&sessions_root, 1).is_some());

    // The session log carries no new event type: every line is still a
    // known record (the wire notification is not a log event).
    let events = dsh_agent::session_store::read_events(&sessions_root, session)
        .expect("the session log reads");
    assert!(
        !events.iter().any(|e| e.get("type").and_then(Value::as_str) == Some("session.changes")),
        "no new event type in the session log"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn session_events_returns_the_saved_changes_for_reopened_sessions() {
    let dir = workspace("serve-changes-replay");
    fs::write(dir.join("seed.txt"), "seed\n").expect("seed");

    let script = write_new_file_turns("noted.txt", "noted\n");
    let mut server = spawn_server(script, dir.join("sessions"));
    initialize(&mut server, &dir, false);
    let session = "session-12345678-1234-4123-8123-123456789abc";
    prompt(&server, 2, session, "write the note");
    let _frames = collect_until_idle(&server, session);
    server.close_stdin();
    server.join();

    // A fresh server reads the old session's log: the events response
    // carries the saved change reports, so the window shows the cards.
    let root = dir.join("sessions");
    let changes = dsh_agent::session_store::read_turn_changes(&root, session);
    assert_eq!(changes.len(), 1, "one saved report for the turn");
    assert_eq!(changes[0]["turn"], json!(1));
    assert!(
        changes[0]["files"]
            .as_array()
            .expect("files")
            .iter()
            .any(|f| f["path"] == json!("noted.txt")),
        "the written file is in the saved report: {}",
        changes[0]["files"]
    );

    // A session with no reports gives an empty list, never an error.
    assert!(dsh_agent::session_store::read_turn_changes(&root, "no-such-session").is_empty());
}

// ---------------------------------------------------------------------------
// On-demand compaction: the session/compact engine method
// ---------------------------------------------------------------------------

fn big_files(dir: &Path) {
    fs::write(
        dir.join("big1.txt"),
        "lorem ipsum dolor sit amet ".repeat(1200),
    )
    .expect("big1.txt");
    fs::write(
        dir.join("big2.txt"),
        "consectetur adipiscing elit sed do ".repeat(1200),
    )
    .expect("big2.txt");
}

/// The idle-session case: a session that is not running a turn accepts
/// `session/compact`, the summary runs on the range before the tail, and the
/// reply carries the tokens before and after. The session stays usable.
#[test]
fn compact_on_an_idle_session_reports_the_tokens() {
    pin_empty_instructions_home();
    let dir = workspace("serve-compact-idle");
    big_files(&dir);
    fs::write(dir.join("note.txt"), "keep this\n").expect("note.txt");

    // The summary model: one good summary, no retries.
    let summary = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);

    let base_url = summary.base_url.clone();
    let script = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        text_turn("both read"),
        text_turn("after the compact"),
    ]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(script));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let mut server = spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        interrupted,
        dir.join("sessions"),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );

    initialize(&mut server, &dir, false);
    let session = "session-compact-idle";
    prompt(&server, 1, session, "read the files");
    let frames = collect_until_idle(&server, session);
    assert!(
        !frames.iter().any(|f| f["params"]["method"] == json!("compaction/start")),
        "the prompt must not trigger the automatic compaction"
    );

    compact_with(&server, 10, session, "the exact file sizes");
    let reply = compact_reply(&server, 10);
    assert_eq!(reply["outcome"], json!("done"), "reply: {}", reply);
    let before = reply["tokensBefore"].as_u64().expect("tokensBefore");
    let after = reply["tokensAfter"].as_u64().expect("tokensAfter");
    assert!(before > 0, "tokens before: {}", before);
    assert!(after < before, "tokens after {} < before {}", after, before);
    assert_eq!(
        summary.connection_count(),
        1,
        "the on-demand compact is the one summary call"
    );
    // The user's preserve-text rides along in the summary request only.
    let summary_requests = summary.request_log();
    assert!(
        summary_requests[0].contains("the exact file sizes"),
        "the summary request carries the instructions: {}",
        summary_requests[0]
    );

    // The session stays usable: another turn runs on the compacted state.
    prompt(&server, 11, session, "continue");
    collect_until_idle(&server, session);

    server.close_stdin();
    server.join();
    drop(summary);
}

/// The interrupt case: a `session/interrupt` that lands while the summary is
/// in flight cancels the compact. The reply says failed, and the conversation
/// stays valid — the next turn still runs.
#[test]
fn an_interrupt_during_the_summary_cancels_the_compact() {
    pin_empty_instructions_home();
    let dir = workspace("serve-compact-interrupt");
    big_files(&dir);
    fs::write(dir.join("note.txt"), "keep this\n").expect("note.txt");

    // The summary model holds the call open: no finish reason, so the summary
    // waits until the interrupt lands.
    let summary = ModelServer::spawn(vec![SseScript {
        chunks: vec![text_chunk("partial summary")],
        hold: true,
    }]);

    let base_url = summary.base_url.clone();
    let script = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        text_turn("both read"),
        text_turn("after the interrupt"),
    ]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(script));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let mut server = spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        interrupted,
        dir.join("sessions"),
        2000,
        vec![Duration::from_millis(5); 5],
        None,
    );

    initialize(&mut server, &dir, false);
    let session = "session-compact-interrupt";
    prompt(&server, 1, session, "read the files");
    collect_until_idle(&server, session);

    compact(&server, 10, session);
    // The compact reaches the summary: wait for its start event, then cut it.
    wait_for_event(&server, session, "compaction/start");
    server.send(json!({
        "jsonrpc": "2.0", "id": 11, "method": "session/interrupt",
        "params": {"sessionId": session},
    }));

    let reply = compact_reply(&server, 10);
    assert_eq!(reply["outcome"], json!("failed"), "reply: {}", reply);
    assert!(
        reply["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "the failure carries a reason: {}",
        reply
    );

    // The conversation stays valid: the next turn runs to completion.
    prompt(&server, 12, session, "continue");
    collect_until_idle(&server, session);

    server.close_stdin();
    server.join();
    drop(summary);
}

/// A stop during the AUTOMATIC summary: the turn's own compaction asks for
/// the summary while it streams; `session/interrupt` cuts the call, the
/// compaction closes with its error, the turn ends as aborted well under two
/// seconds, and no later request reaches the server — the cut summary is not
/// asked for again, and no model call follows the stop.
#[test]
fn a_stop_during_the_automatic_summary_ends_the_turn_aborted() {
    let dir = workspace("serve-auto-summary-stop");
    // The same sizes the automatic-compaction resume test uses: the results
    // are big enough that the second prompt of the turn prices the basis
    // above the trigger, and the prune plan does not land the request alone.
    let big = format!("{}{}\n", "x".repeat(20_000), "tail");
    fs::write(dir.join("big1.txt"), &big).expect("big1.txt");
    fs::write(dir.join("big2.txt"), &big).expect("big2.txt");
    let root = dir.join("sessions");

    // The summary model holds the call open: no finish reason, so the
    // summary streams until the interrupt lands.
    let summary = ModelServer::spawn(vec![SseScript {
        chunks: vec![text_chunk("partial summary")],
        hold: true,
    }]);

    let base_url = summary.base_url.clone();
    // Turn 1 reads the two big files with a small usage: no compaction.
    // Turn 2's first call reads big1 with the usage that prices the basis
    // above the trigger, so its second call's before-call check asks for
    // the automatic summary — the call that holds here. The safety turn
    // never runs: the stop must cut the summary before any further model
    // call.
    let small = json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15});
    let priced = json!({"inputTokens": 3000, "outputTokens": 5, "totalTokens": 3005});
    let script = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", small.clone()),
        read_big_turn("big2.txt", "call-read-2", small.clone()),
        usage_turn(vec![Block::Text("both read".to_string())], small.clone(), "stop"),
        read_big_turn("big1.txt", "call-read-3", priced.clone()),
        usage_turn(
            vec![Block::Text("never reached".to_string())],
            small.clone(),
            "stop",
        ),
    ]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(script));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let mut server = spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        interrupted,
        root.clone(),
        2000,
        vec![Duration::from_millis(5); 5],
        None,
    );

    initialize(&mut server, &dir, false);
    prompt(&server, 1, "s1", "first");
    collect_until_idle(&server, "s1");

    // Turn 2: the first call prices the basis; the second call's
    // before-call check asks for the automatic summary. Wait for the
    // summary's request to be read by the holding server — the call is
    // streaming when the stop lands. (The connection count rises at
    // accept, before the request is read, so the request log is the wait.)
    prompt(&server, 2, "s1", "second");
    let deadline = Instant::now() + Duration::from_secs(5);
    while summary.request_log().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    let held_request = summary.request_log();
    assert_eq!(
        held_request.len(),
        1,
        "one summary call reached the server: {}",
        held_request.len()
    );
    assert!(
        held_request[0].contains("CONTEXT CHECKPOINT COMPACTION"),
        "the held request is the summary of the whole conversation"
    );
    assert!(
        held_request[0].contains("call-read-1"),
        "the summary carries turn 1's conversation: {}",
        held_request[0].len()
    );

    // Stop the session while the summary streams.
    let started = Instant::now();
    server.send(json!({
        "jsonrpc": "2.0", "id": 11, "method": "session/interrupt",
        "params": {"sessionId": "s1"},
    }));

    // The compaction closes with its error, then the turn ends as aborted.
    let mut saw_compaction_end = false;
    let mut saw_abort = false;
    while !(saw_compaction_end && saw_abort) {
        let frame = server.recv();
        if frame["method"] != json!("session.event") {
            continue;
        }
        let event = &frame["params"]["event"];
        match event["type"].as_str() {
            Some("compaction/end") => {
                assert!(
                    event["data"]["error"]
                        .as_str()
                        .is_some_and(|error| !error.is_empty()),
                    "the compaction closes with its error: {frame}"
                );
                saw_compaction_end = true;
            }
            Some("turn/end") => {
                assert_eq!(
                    event["data"]["reason"]["kind"],
                    json!("aborted"),
                    "the interrupted turn ends aborted: {frame}"
                );
                saw_abort = true;
            }
            _ => {}
        }
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "the turn closed as aborted in {elapsed:?}, not under two seconds"
    );

    // No later request: the run made four model calls (three in turn 1, one
    // in turn 2 before the summary), and the summary server saw one
    // connection — the cut call was not asked for again.
    let req = server.request_log();
    assert_eq!(req.len(), 4, "no model call after the cut summary: {req:#?}");
    assert_eq!(
        summary.connection_count(),
        1,
        "the cut summary was not asked for again"
    );

    server.close_stdin();
    server.join();

    // The session log carries the two closers.
    let events = session_log_events(&root);
    let compaction_ends: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == json!("compaction/end"))
        .collect();
    assert_eq!(
        compaction_ends.len(),
        1,
        "one compaction/end in the log: {events:#?}"
    );
    assert!(
        compaction_ends[0]["data"]["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "the logged compaction/end carries the error: {compaction_ends:#?}"
    );
    let turn_ends: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == json!("turn/end"))
        .filter(|e| e["data"]["turn"] == json!(2))
        .collect();
    assert_eq!(turn_ends.len(), 1, "one turn/end for turn 2: {events:#?}");
    assert_eq!(
        turn_ends[0]["data"]["reason"]["kind"],
        json!("aborted"),
        "the logged turn/end is aborted: {turn_ends:#?}"
    );

    drop(summary);
}

/// Two sessions on one server: each `/compact` runs on its own conversation,
/// neither touches the other's log, and both answer with their own outcome.
#[test]
fn two_sessions_compact_independently() {
    pin_empty_instructions_home();
    let dir = workspace("serve-compact-two");
    big_files(&dir);
    fs::write(dir.join("note.txt"), "keep this\n").expect("note.txt");

    let summary = ModelServer::spawn(vec![
        SseScript {
            chunks: vec![text_chunk("Summary of A."), final_chunk("stop")],
            hold: false,
        },
        SseScript {
            chunks: vec![text_chunk("Summary of B."), final_chunk("stop")],
            hold: false,
        },
    ]);

    let base_url = summary.base_url.clone();
    let usage = text_turn("x").usage;
    let script = VecDeque::from(vec![
        // Session A's turn.
        read_big_turn("big1.txt", "a-read-1", usage.clone()),
        read_big_turn("big2.txt", "a-read-2", usage.clone()),
        text_turn("A done"),
        // Session B's turn.
        read_big_turn("big1.txt", "b-read-1", usage.clone()),
        read_big_turn("big2.txt", "b-read-2", usage.clone()),
        text_turn("B done"),
    ]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(script));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let mut server = spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        interrupted,
        dir.join("sessions"),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );

    initialize(&mut server, &dir, false);
    let a = "session-compact-a";
    let b = "session-compact-b";
    prompt(&server, 1, a, "A read the files");
    collect_until_idle(&server, a);
    prompt(&server, 2, b, "B read the files");
    collect_until_idle(&server, b);

    compact(&server, 10, a);
    let reply_a = compact_reply(&server, 10);
    assert_eq!(reply_a["outcome"], json!("done"), "A reply: {}", reply_a);

    compact(&server, 11, b);
    let reply_b = compact_reply(&server, 11);
    assert_eq!(reply_b["outcome"], json!("done"), "B reply: {}", reply_b);

    assert_eq!(
        summary.connection_count(),
        2,
        "one summary per session compact"
    );
    // Each session answered its own tokens; neither borrowed the other's.
    assert!(reply_a["tokensBefore"].as_u64().unwrap_or(0) > 0);
    assert!(reply_b["tokensBefore"].as_u64().unwrap_or(0) > 0);

    server.close_stdin();
    server.join();
    drop(summary);
}

/// After an on-demand `/compact`, a resumed session's next request is
/// byte-identical to the live session's: the replay splices the same
/// checkpoint the in-process `compact_now` built. One workspace, three
/// servers — A compacts and dies, C is the live reference, B resumes A.
#[test]
fn a_resumed_session_after_an_on_demand_compact_sends_the_same_request() {
    let dir = workspace("serve-resume-on-demand-compact");
    // Big enough that the tail keeps only the last tool pair, so the
    // checkpoint's range is real and the block carries the user messages.
    let big = format!("{}{}\n", "x".repeat(20_000), "tail");
    fs::write(dir.join("big1.txt"), &big).expect("big1.txt");
    fs::write(dir.join("big2.txt"), &big).expect("big2.txt");
    let root_a = dir.join("sessions");
    let root_c = dir.join("sessions-c");
    let compact_at = 2000u64;

    let small = json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15});
    // Turn one reads two big files and answers; turn two is a cheap reply.
    let turn_one = || vec![
        read_big_turn("big1.txt", "call-read-1", small.clone()),
        read_big_turn("big2.txt", "call-read-2", small.clone()),
        usage_turn(vec![Block::Text("both read".to_string())], small.clone(), "stop"),
    ];
    let summary_script = || vec![SseScript {
        chunks: vec![
            text_chunk("Progress: two big files were read in turn one."),
            final_chunk("stop"),
            SSE_DONE.to_string(),
        ],
        hold: false,
    }];

    // A: one prompt, then an on-demand compact, then the process ends.
    let model_a = ModelServer::spawn(summary_script());
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let interrupted_a = Arc::new(AtomicBool::new(false));
    let factory_a = {
        let script = Arc::new(Mutex::new(VecDeque::from(turn_one())));
        let requests = Arc::clone(&requests_a);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_a = spawn_with_factory(
        model_a.base_url.clone(),
        factory_a,
        Arc::clone(&requests_a),
        Arc::clone(&interrupted_a),
        root_a.clone(),
        compact_at,
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 1, "s1", "first");
    collect_until_idle(&server_a, "s1");
    compact(&server_a, 2, "s1");
    let reply_a = compact_reply(&server_a, 2);
    assert_eq!(reply_a["outcome"], json!("done"), "A compact reply: {}", reply_a);
    server_a.close_stdin();
    server_a.join();
    drop(model_a);
    let id_a = only_session_id(&root_a);

    // C: the same prompt, the same compact, then the next prompt — the
    // reference for the next request.
    let model_c = ModelServer::spawn(summary_script());
    let mut script_c = turn_one();
    script_c.push(usage_turn(
        vec![Block::Text("second".to_string())],
        small.clone(),
        "stop",
    ));
    let requests_c = Arc::new(Mutex::new(Vec::new()));
    let interrupted_c = Arc::new(AtomicBool::new(false));
    let factory_c = {
        let script = Arc::new(Mutex::new(VecDeque::from(script_c)));
        let requests = Arc::clone(&requests_c);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_c = spawn_with_factory(
        model_c.base_url.clone(),
        factory_c,
        Arc::clone(&requests_c),
        Arc::clone(&interrupted_c),
        root_c.clone(),
        compact_at,
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_c, &dir, false);
    prompt(&server_c, 1, "s1", "first");
    collect_until_idle(&server_c, "s1");
    compact(&server_c, 2, "s1");
    let reply_c = compact_reply(&server_c, 2);
    assert_eq!(reply_c["outcome"], json!("done"), "C compact reply: {}", reply_c);
    // The compact's trailing idle is drained before the next prompt, so the
    // next `collect_until_idle` waits for that prompt, not the compact's.
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 3, "s1", "second");
    collect_until_idle(&server_c, "s1");
    let req_c = server_c.request_log();
    // Three turn-one requests plus the next-prompt request.
    assert_eq!(req_c.len(), 4, "C sent four model requests: {req_c:#?}");
    server_c.close_stdin();
    server_c.join();
    drop(model_c);

    // B: resume A's compacted log, then the next prompt. The summarizer URL
    // points at an SSE server with no scripts: any summary call would fail,
    // so B's run proves the replay needed no compaction.
    let model_b = ModelServer::spawn(vec![]);
    let requests_b = Arc::new(Mutex::new(Vec::new()));
    let interrupted_b = Arc::new(AtomicBool::new(false));
    let factory_b = {
        let script = Arc::new(Mutex::new(VecDeque::from(vec![text_turn(
            "second-b",
        )])));
        let requests = Arc::clone(&requests_b);
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&script),
                requests: Arc::clone(&requests),
            }) as Box<dyn Model>
        }) as Arc<dyn Fn() -> Box<dyn Model> + Send + Sync>
    };
    let mut server_b = spawn_with_factory(
        model_b.base_url.clone(),
        factory_b,
        Arc::clone(&requests_b),
        Arc::clone(&interrupted_b),
        root_a.clone(),
        compact_at,
        vec![Duration::from_millis(5); 5],
        None,
    );
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    // The resume's trailing idle is drained before the next prompt, so the
    // next `collect_until_idle` waits for that prompt, not the resume's.
    collect_until_idle(&server_b, &id_a);
    prompt(&server_b, 2, &id_a, "second");
    collect_until_idle(&server_b, &id_a);
    assert_eq!(
        model_b.connection_count(),
        0,
        "the resumed run needed no summary call"
    );
    server_b.close_stdin();
    server_b.join();
    drop(model_b);

    // B's next request equals C's: the replayed conversation — checkpoint
    // included — produced the same bytes.
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    assert!(
        req_b[0].contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE),
        "B's request carries the replayed checkpoint"
    );
    assert_eq!(
        normalize_time_line(&req_b[0]),
        normalize_time_line(&req_c[3]),
        "the resumed next request differs from the live reference"
    );
}

/// The queued-behind-a-turn case: with a turn running, `session/compact`
/// waits for that turn in the work queue, and a prompt sent after the
/// compact waits for the compact. The compact's summary runs only once the
/// stuck turn is released — never while the turn holds the worker.
#[test]
fn a_compact_queued_behind_a_running_turn_waits_for_that_turn() {
    pin_empty_instructions_home();
    let dir = workspace("serve-compact-queued");
    big_files(&dir);
    fs::write(dir.join("note.txt"), "keep this\n").expect("note.txt");

    // The summary model: one good summary, no retries.
    let summary = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);

    // The turn model routes through a gate. Prompt one reads the two big
    // files (three model calls), then prompt two's first model call (call 4)
    // is held, so its turn runs but stays stuck while the compact queues.
    let (gate, entry_rx, go_tx) = make_gate(&[4]);
    let script = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        text_turn("both read"),
        text_turn("second response"),
        text_turn("third response"),
    ]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(script));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let factory_gate = Arc::clone(&gate);
    let mut server = spawn_with_factory(
        summary.base_url.clone(),
        Arc::new(move || {
            Box::new(GatedScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
                gate: Arc::clone(&factory_gate),
            }) as Box<dyn Model>
        }),
        requests,
        interrupted,
        dir.join("sessions"),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );

    initialize(&mut server, &dir, false);
    let session = "session-compact-queued";

    // Prompt one reads the files and finishes: three model calls, three gate
    // entries. The session goes idle.
    prompt(&server, 1, session, "read the files");
    collect_until_idle(&server, session);

    // Prompt two's first model call is the gated one: its turn is running
    // but stuck at the gate. Drain the four entries so the test is positioned
    // exactly at the stuck turn.
    prompt(&server, 2, session, "second");
    for _ in 0..4 {
        let _entry = recv_entry(&entry_rx);
    }

    // The compact and a later prompt queue behind the stuck turn.
    compact(&server, 10, session);
    prompt(&server, 11, session, "third");

    // While the turn is stuck the compact has not run: no summary call yet.
    assert_eq!(
        summary.connection_count(),
        0,
        "the compact waits for the running turn"
    );

    // Release the turn: it finishes, then the compact runs, then the prompt.
    go_tx.send(()).expect("release the gate");
    let reply = compact_reply(&server, 10);
    assert_eq!(reply["outcome"], json!("done"), "reply: {}", reply);
    assert_eq!(
        summary.connection_count(),
        1,
        "the compact ran after the turn, as the one summary call"
    );

    // The prompt after the compact ran too: the session goes idle again.
    collect_until_idle(&server, session);

    server.close_stdin();
    server.join();
    drop(summary);
}

/// STEP 1, engine half: a `session/compact` for a session the server does not
/// have open answers an error, never "nothing". A "nothing" reply reads as
/// success and hides that the session was never opened — the window's
/// reopened-session fix resumes first, and a compact that beats the resume
/// must say so.
#[test]
fn a_compact_of_a_session_the_server_never_opened_answers_an_error() {
    pin_empty_instructions_home();
    let dir = workspace("serve-compact-not-open");
    big_files(&dir);

    // The summary model never gets a call: the compact answers before the
    // worker sees it.
    let summary = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);

    let base_url = summary.base_url.clone();
    let script = VecDeque::from(vec![text_turn("unused")]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(script));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let mut server = spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        interrupted,
        dir.join("sessions"),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );

    initialize(&mut server, &dir, false);

    // The session id was never seen by this server: the compact answers an
    // error naming the situation, and no result object rides along.
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/compact",
        "params": {"sessionId": "never-opened"},
    }));
    let frame = loop {
        let frame = server.recv();
        if frame.get("id") == Some(&json!(1)) {
            break frame;
        }
    };
    assert!(
        frame.get("result").is_none(),
        "the error carries no result: {frame}"
    );
    assert_eq!(
        frame["error"]["message"],
        json!("session/compact: the session is not open"),
        "the unknown session answers an error: {frame}"
    );
    assert_eq!(
        summary.connection_count(),
        0,
        "the compact never reached the summary"
    );

    server.close_stdin();
    server.join();
    drop(summary);
}

/// STEP 1, end to end with the real serve code and a scripted model: the
/// window restarted on an old session (Juan's case). Process A writes a long
/// log and exits; process B is a fresh server. The compact that beats the
/// resume answers the not-open error; after the resume opens the session the
/// same compact answers "done" with real tokens.
#[test]
fn a_reopened_session_compacts_after_the_resume_opens_it() {
    pin_empty_instructions_home();
    let dir = workspace("serve-compact-reopen");
    big_files(&dir);
    fs::write(dir.join("note.txt"), "keep this\n").expect("note.txt");
    let root = dir.join("sessions");

    // A: the original process writes the log — one prompt that reads the two
    // big files (three model calls with usage), then idle. A never compacts.
    let script_a = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        text_turn("both read"),
    ]);
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let interrupted_a = Arc::new(AtomicBool::new(false));
    let script_a = Arc::new(Mutex::new(script_a));
    let factory_script_a = Arc::clone(&script_a);
    let factory_requests_a = Arc::clone(&requests_a);
    let mut server_a = spawn_with_factory(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script_a),
                requests: Arc::clone(&factory_requests_a),
            }) as Box<dyn Model>
        }),
        requests_a,
        interrupted_a,
        root.clone(),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server_a, &dir, false);
    let session = "session-compact-reopen";
    prompt(&server_a, 1, session, "read the files");
    collect_until_idle(&server_a, session);
    let id_a = only_session_id(&root);
    server_a.close_stdin();
    server_a.join();

    // B: a fresh server — the session is not in its map.
    let summary_b = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);
    let base_url = summary_b.base_url.clone();
    let script_b = VecDeque::from(vec![text_turn("after the compact")]);
    let requests_b = Arc::new(Mutex::new(Vec::new()));
    let interrupted_b = Arc::new(AtomicBool::new(false));
    let script_b = Arc::new(Mutex::new(script_b));
    let factory_script_b = Arc::clone(&script_b);
    let factory_requests_b = Arc::clone(&requests_b);
    let mut server_b = spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script_b),
                requests: Arc::clone(&factory_requests_b),
            }) as Box<dyn Model>
        }),
        requests_b,
        interrupted_b,
        root.clone(),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server_b, &dir, false);

    // The compact that beats the resume: the error, not "nothing".
    server_b.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/compact",
        "params": {"sessionId": id_a},
    }));
    let frame = loop {
        let frame = server_b.recv();
        if frame.get("id") == Some(&json!(2)) {
            break frame;
        }
    };
    assert_eq!(
        frame["error"]["message"],
        json!("session/compact: the session is not open"),
        "the fresh server does not have the session: {frame}"
    );

    // The resume opens the session: the compact now answers "done" with
    // tokens, and the one summary call ran.
    let frame = resume(&server_b, 3, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    collect_until_idle(&server_b, &id_a);
    compact(&server_b, 4, &id_a);
    let reply = compact_reply(&server_b, 4);
    assert_eq!(reply["outcome"], json!("done"), "the compact answered: {reply}");
    let before = reply["tokensBefore"].as_u64().expect("tokensBefore");
    let after = reply["tokensAfter"].as_u64().expect("tokensAfter");
    assert!(before > 0, "tokens before: {}", before);
    assert!(after < before, "tokens after {} < before {}", after, before);
    assert_eq!(
        summary_b.connection_count(),
        1,
        "the compact ran the one summary call"
    );

    server_b.close_stdin();
    server_b.join();
    drop(summary_b);
}

/// The `shadowedRange.start` of the log's last `compaction/summary`: the
/// first message index a compaction replaced. The opening sits before it:
/// a start inside the opening (1, the bug) means the compaction summarized
/// the session's opening away.
fn last_compaction_start(log: &Path) -> Option<u64> {
    let text = fs::read_to_string(log).expect("the log reads");
    let mut start = None;
    for line in text.lines() {
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if obj["type"] == json!("compaction/summary") {
            start = obj["data"]["shadowedRange"]["start"].as_u64();
        }
    }
    start
}

/// A priced usage: 3000 input tokens, enough to price the compactor's basis
/// and trip the trigger on the next call's pre-check.
fn priced_usage() -> Value {
    json!({"inputTokens": 3000, "outputTokens": 12, "totalTokens": 3012})
}

/// The marker the workspace instructions carry: it must survive every
/// compaction, from any turn, live or resumed.
const OPENING_MARKER: &str = "OPENING-MARKER-KEEP-ME";

fn workspace_with_agents_md(name: &str) -> TempFolder {
    let dir = workspace(name);
    fs::write(
        dir.join("AGENTS.md"),
        format!("# Workspace instructions\n\n{OPENING_MARKER}: these lines are the session's opening and a compaction never summarizes them.\n"),
    )
    .expect("AGENTS.md");
    dir
}

/// Automatic compaction in turn 2 starts after the opening: the four opening
/// messages (first prompt, workspace instructions, session information,
/// time) stay out of the shadowed range, and the instructions stay
/// byte-identical in the requests after the compaction. The bug this
/// guards: `run_turn` built the compactor from THIS turn's opening — one
/// message after turn 1 — so the range started at 1.
#[test]
fn automatic_compaction_from_turn_two_starts_after_the_opening() {
    pin_empty_instructions_home();
    let dir = workspace_with_agents_md("serve-compact-opening-auto");
    big_files(&dir);
    let root = dir.join("sessions");

    // The summary model: one good summary, no retries.
    let summary = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files, then asked again."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);
    let base_url = summary.base_url.clone();

    // Turn 1 reads the big files and answers; turn 2's first call prices the
    // basis at 3000 input tokens and the second call's pre-check is over the
    // trigger: the compaction runs inside turn 2.
    let script = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        text_turn("both read"),
        read_big_turn("big1.txt", "call-read-3", priced_usage()),
        text_turn("second done"),
        text_turn("third"),
    ]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(script));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let mut server = spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        interrupted,
        root.clone(),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );

    initialize(&mut server, &dir, false);
    let session = "session-compact-opening-auto";
    prompt(&server, 1, session, "read the files");
    collect_until_idle(&server, session);
    prompt(&server, 2, session, "second");
    collect_until_idle(&server, session);
    prompt(&server, 3, session, "third");
    collect_until_idle(&server, session);

    let requests = server.request_log();
    assert_eq!(requests.len(), 6, "the script ran one turn per call: {requests:#?}");
    // Turn 1's requests carry the opening, as today.
    for (i, req) in requests.iter().take(3).enumerate() {
        assert!(
            req.contains(OPENING_MARKER),
            "turn 1 request {i} carries the workspace instructions"
        );
    }
    // The compaction's range starts after the four opening messages: not at 1.
    let id = only_session_id(&root);
    let log = find_session_logs(&root)
        .into_iter()
        .find(|p| {
            dsh_agent::session_store::read_header(p)
                .map(|(sid, _, _)| sid == id)
                .unwrap_or(false)
        })
        .expect("the session's log");
    assert_eq!(
        last_compaction_start(&log),
        Some(4),
        "the compaction starts after the opening (4), not inside it: {}",
        log.display()
    );
    // The instructions stay byte-identical in the requests after the
    // compaction: turn 2's second call and turn 3.
    assert!(
        requests[4].contains(OPENING_MARKER),
        "the request after the compaction carries the workspace instructions"
    );
    assert!(
        requests[5].contains(OPENING_MARKER),
        "turn 3's request carries the workspace instructions"
    );

    server.close_stdin();
    server.join();
    drop(summary);
}

/// Automatic compaction after a resume starts after the opening too: the
/// resumed session's opening count comes from the log's source kinds, not
/// from the empty in-memory opening (which fell back to 1).
#[test]
fn automatic_compaction_after_a_resume_starts_after_the_opening() {
    pin_empty_instructions_home();
    let dir = workspace_with_agents_md("serve-compact-opening-resume");
    big_files(&dir);
    let root = dir.join("sessions");

    // A: one turn (reads the two big files, answers), then the process ends.
    let script_a = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        text_turn("both read"),
    ]);
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let interrupted_a = Arc::new(AtomicBool::new(false));
    let script_a = Arc::new(Mutex::new(script_a));
    let factory_script_a = Arc::clone(&script_a);
    let factory_requests_a = Arc::clone(&requests_a);
    let mut server_a = spawn_with_factory(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script_a),
                requests: Arc::clone(&factory_requests_a),
            }) as Box<dyn Model>
        }),
        requests_a,
        interrupted_a,
        root.clone(),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server_a, &dir, false);
    let session = "session-compact-opening-resume";
    prompt(&server_a, 1, session, "read the files");
    wait(&server_a, 2, session);
    collect_until_idle(&server_a, session);
    server_a.close_stdin();
    server_a.join();
    let id_a = only_session_id(&root);

    // B: resume the log, then a turn whose second call trips the trigger:
    // the compaction runs inside the resumed turn.
    let summary = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);
    let base_url = summary.base_url.clone();
    let script_b = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-3", priced_usage()),
        text_turn("second done"),
    ]);
    let requests_b = Arc::new(Mutex::new(Vec::new()));
    let interrupted_b = Arc::new(AtomicBool::new(false));
    let script_b = Arc::new(Mutex::new(script_b));
    let factory_script_b = Arc::clone(&script_b);
    let factory_requests_b = Arc::clone(&requests_b);
    let mut server_b = spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script_b),
                requests: Arc::clone(&factory_requests_b),
            }) as Box<dyn Model>
        }),
        requests_b,
        interrupted_b,
        root.clone(),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&server_b, 2, &id_a, "second");
    wait(&server_b, 3, &id_a);
    drain_until_response(&server_b, 3);

    let requests_b = server_b.request_log();
    assert_eq!(requests_b.len(), 2, "the resumed turn sent two requests: {requests_b:#?}");
    // The log's compaction (the resumed turn's) starts after the opening.
    let log = find_session_logs(&root)
        .into_iter()
        .find(|p| {
            dsh_agent::session_store::read_header(p)
                .map(|(sid, _, _)| sid == id_a)
                .unwrap_or(false)
        })
        .expect("the session's log");
    assert_eq!(
        last_compaction_start(&log),
        Some(4),
        "the resumed compaction starts after the opening (4), not inside it: {}",
        log.display()
    );
    // The instructions stay byte-identical: the first request (the replay)
    // and the one after the compaction.
    assert!(
        requests_b[0].contains(OPENING_MARKER),
        "the resumed request carries the workspace instructions"
    );
    assert!(
        requests_b[1].contains(OPENING_MARKER),
        "the request after the resumed compaction carries the workspace instructions"
    );

    server_b.close_stdin();
    server_b.join();
    drop(summary);
}

/// `/compact` keeps the opening both in a live session and in a resumed
/// one: the on-demand range starts after the opening messages. The live
/// part already held (the runtime keeps turn 1's opening); the resumed
/// part was the bug: `apply_compact` fell back to 1 on the empty opening.
#[test]
fn on_demand_compact_keeps_the_opening_live_and_resumed() {
    pin_empty_instructions_home();

    // The live part: one turn, then /compact.
    let dir_live = workspace_with_agents_md("serve-compact-opening-live");
    big_files(&dir_live);
    let root_live = dir_live.join("sessions");
    let summary_live = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);
    let base_url_live = summary_live.base_url.clone();
    let script_live = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        text_turn("both read"),
        text_turn("after the compact"),
    ]);
    let requests_live = Arc::new(Mutex::new(Vec::new()));
    let interrupted_live = Arc::new(AtomicBool::new(false));
    let script_live = Arc::new(Mutex::new(script_live));
    let factory_script_live = Arc::clone(&script_live);
    let factory_requests_live = Arc::clone(&requests_live);
    let mut server_live = spawn_with_factory(
        base_url_live,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script_live),
                requests: Arc::clone(&factory_requests_live),
            }) as Box<dyn Model>
        }),
        requests_live,
        interrupted_live,
        root_live.clone(),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server_live, &dir_live, false);
    let session_live = "session-compact-opening-live";
    prompt(&server_live, 1, session_live, "read the files");
    wait(&server_live, 2, session_live);
    collect_until_idle(&server_live, session_live);
    compact(&server_live, 10, session_live);
    let reply_live = compact_reply(&server_live, 10);
    assert_eq!(
        reply_live["outcome"],
        json!("done"),
        "the live compact answers done: {reply_live}"
    );
    let log_live = find_session_logs(&root_live)
        .into_iter()
        .next()
        .expect("the live session's log");
    assert_eq!(
        last_compaction_start(&log_live),
        Some(4),
        "the live compact starts after the opening (4): {}",
        log_live.display()
    );
    server_live.close_stdin();
    server_live.join();
    drop(summary_live);

    // The resumed part: A runs one turn and dies; B resumes the log and
    // compacts. The opening count comes from the log's source kinds.
    let dir_res = workspace_with_agents_md("serve-compact-opening-resumed");
    big_files(&dir_res);
    let root_res = dir_res.join("sessions");
    let script_a = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        text_turn("both read"),
    ]);
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let interrupted_a = Arc::new(AtomicBool::new(false));
    let script_a = Arc::new(Mutex::new(script_a));
    let factory_script_a = Arc::clone(&script_a);
    let factory_requests_a = Arc::clone(&requests_a);
    let mut server_a = spawn_with_factory(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script_a),
                requests: Arc::clone(&factory_requests_a),
            }) as Box<dyn Model>
        }),
        requests_a,
        interrupted_a,
        root_res.clone(),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server_a, &dir_res, false);
    let session_a = "session-compact-opening-resumed";
    prompt(&server_a, 1, session_a, "read the files");
    wait(&server_a, 2, session_a);
    collect_until_idle(&server_a, session_a);
    server_a.close_stdin();
    server_a.join();
    let id_a = only_session_id(&root_res);

    let summary_b = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);
    let base_url_b = summary_b.base_url.clone();
    let script_b = VecDeque::from(vec![text_turn("after the resumed compact")]);
    let requests_b = Arc::new(Mutex::new(Vec::new()));
    let interrupted_b = Arc::new(AtomicBool::new(false));
    let script_b = Arc::new(Mutex::new(script_b));
    let factory_script_b = Arc::clone(&script_b);
    let factory_requests_b = Arc::clone(&requests_b);
    let mut server_b = spawn_with_factory(
        base_url_b,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script_b),
                requests: Arc::clone(&factory_requests_b),
            }) as Box<dyn Model>
        }),
        requests_b,
        interrupted_b,
        root_res.clone(),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server_b, &dir_res, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    compact(&server_b, 10, &id_a);
    let reply_b = compact_reply(&server_b, 10);
    assert_eq!(
        reply_b["outcome"],
        json!("done"),
        "the resumed compact answers done: {reply_b}"
    );
    // The session stays usable: the next request carries the opening. The
    // wait answer is the sync point: it comes only after the turn is quiet,
    // so a stale idle from the resume cannot cut the wait short.
    prompt(&server_b, 11, &id_a, "continue");
    wait(&server_b, 12, &id_a);
    drain_until_response(&server_b, 12);
    let requests_b = server_b.request_log();
    assert_eq!(
        requests_b.len(),
        1,
        "the resumed session sent one request: {requests_b:#?}"
    );
    let log_b = find_session_logs(&root_res)
        .into_iter()
        .find(|p| {
            dsh_agent::session_store::read_header(p)
                .map(|(sid, _, _)| sid == id_a)
                .unwrap_or(false)
        })
        .expect("the resumed session's log");
    assert_eq!(
        last_compaction_start(&log_b),
        Some(4),
        "the resumed compact starts after the opening (4), not inside it: {}",
        log_b.display()
    );
    assert!(
        requests_b[0].contains(OPENING_MARKER),
        "the request after the resumed compact carries the workspace instructions"
    );

    server_b.close_stdin();
    server_b.join();
    drop(summary_b);
}

/// An old log — written by a version that compacted from message 1, so a
/// compaction summarized away the workspace instructions — resumes without
/// error: the checkpoint is not an opening message, the task message that
/// survived is, and the resume counts what the log really carries. Nothing
/// lost is re-inserted.
#[test]
fn an_old_log_compacted_from_one_resumes_without_error() {
    pin_empty_instructions_home();
    let dir = workspace("serve-compact-opening-old-log");
    let root = dir.join("sessions");
    fs::create_dir_all(&root).expect("the sessions root");

    // The old version's log: turn 1 opens with the four opening messages;
    // turn 2's compaction shadows 1..=4 — everything after the task message,
    // the opening included. The task message at index 0 survives.
    let old_id = "session-11111111-1111-4111-8111-111111111111";
    {
        use dsh_agent::agent_loop::{SessionLog, TurnEnd};
        use dsh_agent::session_log::{SessionWriter, WriterOptions};
        let mut writer = SessionWriter::open(WriterOptions {
            sessions_root: Some(&root),
            cwd: &dir,
            model: "qwen4-35b-a3b-nvfp4",
            reasoning_effort: "low",
            max_completion_tokens: 32768,
            session_id: Some(old_id),
        });
        writer.turn_start(1);
        writer.user_message(1, "read the files", "user");
        writer.user_message(1, "the workspace instructions", "agent-instructions");
        writer.user_message(1, "the runtime context", "runtime-context");
        writer.user_message(1, "the time line", "time-context");
        writer.assistant_message(1, 1, &text_turn("first answer"));
        writer.step_end(1, 1);
        writer.turn_end(1, TurnEnd::Completed);
        // Turn 2: the user asks again; the old compaction runs before the
        // reply, shadowing messages 1..=5 — the conversation at that point
        // carries the four opening messages, turn 1's reply, and the new
        // prompt. Everything after the task message goes.
        writer.turn_start(2);
        writer.user_message(2, "second", "user");
        writer.compaction_summary(
            "compact-old-1",
            "The user asked to read the files.",
            1,
            5,
            500,
            2000,
            &text_turn("x").usage,
            "",
        );
        writer.compaction_end(2, "compact-old-1");
        writer.assistant_message(2, 1, &text_turn("second answer"));
        writer.step_end(2, 1);
        writer.turn_end(2, TurnEnd::Completed);
    }

    // The replay: the checkpoint replaced the three producer messages and the
    // second prompt; the kinds say what is really there.
    let path = find_session_logs(&root)
        .into_iter()
        .find(|p| {
            dsh_agent::session_store::read_header(p)
                .map(|(sid, _, _)| sid == old_id)
                .unwrap_or(false)
        })
        .expect("the old log");
    let replay = dsh_agent::session_store::replay_log(&path).expect("the old log replays");
    assert_eq!(
        replay.kinds,
        ["user", "checkpoint", ""],
        "the checkpoint is not an opening kind: {:?}",
        replay.kinds
    );
    assert_eq!(
        dsh_agent::session_store::opening_count(&replay.kinds),
        1,
        "the old log counts the one opening message it really carries"
    );
    match &replay.messages[0] {
        dsh_agent::Message::User(text) => assert_eq!(
            text, "read the files",
            "the task message survived the old compaction"
        ),
        _ => panic!("the first message is the task"),
    }
    match &replay.messages[1] {
        dsh_agent::Message::User(text) => assert!(
            text.contains(dsh_agent::compaction::CHECKPOINT_PREAMBLE),
            "the checkpoint spliced where the opening was: {text}"
        ),
        _ => panic!("the second message is the checkpoint"),
    }

    // The resume: the old log opens without error — no fabricated opening,
    // no re-inserted messages.
    let script = VecDeque::from(Vec::new());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(script));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let mut server = spawn_with_factory(
        "http://127.0.0.1:8094/v1".to_string(),
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        interrupted,
        root.clone(),
        2000,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server, &dir, false);
    let frame = resume(&server, 1, old_id);
    assert_eq!(frame["result"], json!({}), "the old log resumes: {frame}");
    server.close_stdin();
    server.join();
}

/// STEP 3: a session whose last turn ended with a priced response answers
/// /compact with the figures that basis implies — the prompt and completion
/// tokens of the response, priced over the conversation as it is now. The
/// reply carries no "estimated" flag, and the before figure sits at the
/// basis's own floor (30012) plus the few bytes the turn pushed after its
/// last request: the byte fallback would price the same conversation at
/// about 2127, an order of magnitude below the floor.
#[test]
fn the_ondemand_figures_come_from_the_last_priced_response() {
    pin_empty_instructions_home();
    let dir = workspace("serve-compact-figures");
    big_files(&dir);
    let root = dir.join("sessions");

    // The summary model: one good summary, no retries.
    let summary = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);

    // One process the whole way: turn 1 reads the two big files — the first
    // two responses price the trigger low (10/5 keeps the pre-checks far
    // under the trigger) — and the LAST response is priced at 30000/12, the
    // basis the session keeps when the turn ends. No pre-check runs after
    // the last response, so the big figure prices the compact alone; its
    // ratio keeps the tail small enough to leave a range.
    let script = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        Turn {
            content: vec![Block::Text("both read".to_string())],
            stop_reason: "stop".to_string(),
            usage: json!({"inputTokens": 30000, "outputTokens": 12, "totalTokens": 30012}),
        },
    ]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let interrupted = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(script));
    let factory_script = Arc::clone(&script);
    let factory_requests = Arc::clone(&requests);
    let mut server = spawn_with_factory(
        summary.base_url.clone(),
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script),
                requests: Arc::clone(&factory_requests),
            }) as Box<dyn Model>
        }),
        requests,
        interrupted,
        root.clone(),
        // Over the pre-check estimates (about 16 at the 10/5 basis), so
        // turn 1 never compacts by itself; small enough that the tail —
        // priced by the big basis ratio — leaves a range for /compact.
        3200,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server, &dir, false);
    let session = "session-compact-figures";
    prompt(&server, 1, session, "read the files");
    collect_until_idle(&server, session);

    compact(&server, 2, session);
    let reply = compact_reply(&server, 2);
    assert_eq!(reply["outcome"], json!("done"), "the compact answered: {reply}");
    assert!(
        reply.get("estimated").is_none(),
        "a priced session flagged its figures as estimated: {reply}"
    );
    // The basis: 30000 prompt + 12 completion of the last response. The
    // before figure is that floor plus what the turn pushed after its last
    // request — one short assistant message, a few hundred tokens at the
    // basis's own ratio. The byte fallback (no basis) prices this
    // conversation at about 2127, far below the floor: only the basis lands
    // at or above 30012.
    let before = reply["tokensBefore"].as_u64().expect("tokensBefore");
    assert!(
        (30012..=30500).contains(&before),
        "the before figure did not follow the priced basis: {before}"
    );
    let after = reply["tokensAfter"].as_u64().expect("tokensAfter");
    assert!(
        after < before,
        "the after figure did not shrink under the basis ratio: {reply}"
    );
    assert_eq!(
        summary.connection_count(),
        1,
        "the on-demand compact is the one summary call"
    );

    server.close_stdin();
    server.join();
    drop(summary);
}

/// STEP 3: a resumed session has no priced basis — its figures come from the
/// byte fallback, and the reply says so: "estimated": true, which the window
/// renders as "Compacted: about X → Y tokens".
#[test]
fn an_ondemand_compact_without_a_basis_flags_the_figures_as_estimated() {
    pin_empty_instructions_home();
    let dir = workspace("serve-compact-estimated");
    big_files(&dir);
    let root = dir.join("sessions");

    // A: writes the log — turn 1 reads the two big files, never compacts.
    let script_a = VecDeque::from(vec![
        read_big_turn("big1.txt", "call-read-1", text_turn("x").usage),
        read_big_turn("big2.txt", "call-read-2", text_turn("x").usage),
        text_turn("both read"),
    ]);
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let interrupted_a = Arc::new(AtomicBool::new(false));
    let script_a = Arc::new(Mutex::new(script_a));
    let factory_script_a = Arc::clone(&script_a);
    let factory_requests_a = Arc::clone(&requests_a);
    let mut server_a = spawn_with_factory(
        "http://127.0.0.1:8095/v1".to_string(),
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script_a),
                requests: Arc::clone(&factory_requests_a),
            }) as Box<dyn Model>
        }),
        requests_a,
        interrupted_a,
        root.clone(),
        3200,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server_a, &dir, false);
    let session = "session-compact-estimated";
    prompt(&server_a, 1, session, "read the files");
    collect_until_idle(&server_a, session);
    let id_a = only_session_id(&root);
    server_a.close_stdin();
    server_a.join();

    // B: a fresh server — it never saw a priced response, so the compact
    // prices by the fallback and flags the figures.
    let summary_b = ModelServer::spawn(vec![SseScript {
        chunks: vec![
            text_chunk("The user asked to read the files."),
            final_chunk("stop"),
        ],
        hold: false,
    }]);
    let base_url = summary_b.base_url.clone();
    let script_b = VecDeque::from(vec![text_turn("after the compact")]);
    let requests_b = Arc::new(Mutex::new(Vec::new()));
    let interrupted_b = Arc::new(AtomicBool::new(false));
    let script_b = Arc::new(Mutex::new(script_b));
    let factory_script_b = Arc::clone(&script_b);
    let factory_requests_b = Arc::clone(&requests_b);
    let mut server_b = spawn_with_factory(
        base_url,
        Arc::new(move || {
            Box::new(ScriptModel {
                turns: Arc::clone(&factory_script_b),
                requests: Arc::clone(&factory_requests_b),
            }) as Box<dyn Model>
        }),
        requests_b,
        interrupted_b,
        root.clone(),
        3200,
        dsh_agent::live::default_retry_delays(),
        None,
    );
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 2, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    collect_until_idle(&server_b, &id_a);
    compact(&server_b, 3, &id_a);
    let reply = compact_reply(&server_b, 3);
    assert_eq!(reply["outcome"], json!("done"), "the compact answered: {reply}");
    assert_eq!(
        reply["estimated"],
        json!(true),
        "a resumed session has no priced basis: {reply}"
    );

    server_b.close_stdin();
    server_b.join();
    drop(summary_b);
}

// ---- STEP 3: `files/list` — the `@` file mentions workspace index ----

/// A private directory under /tmp for a `files/list` test. /tmp sits outside
/// any git work tree, so a walk test really walks; the name carries the
/// process id and the nanosecond clock so parallel tests never collide.
fn files_list_dir(name: &str) -> TempFolder {
    let dir = std::env::temp_dir().join(format!(
        "dsh-files-list-{name}-{}-{}",
        std::process::id(),
        nanos()
    ));
    fs::create_dir_all(&dir).expect("the files/list workspace is created");
    TempFolder::new(dir)
}

/// One `files/list` request and its answer, sent and received in order so the
/// assertions stay deterministic even though every answer runs on its thread.
fn files_list(server: &Server, id: i64, cwd: &Path, query: &str) -> Value {
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "files/list",
        "params": {"cwd": cwd.to_string_lossy(), "query": query},
    }));
    let frame = server.recv();
    assert_eq!(frame["id"], json!(id), "the files/list answer: {frame}");
    frame
}

/// The candidates of a `files/list` answer as (path, is_dir) pairs.
fn candidates_of(frame: &Value) -> Vec<(String, bool)> {
    frame["result"]["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("the candidates: {frame}"))
        .iter()
        .map(|item| {
            (
                item["path"].as_str().expect("the path").to_string(),
                item["kind"].as_str().expect("the kind") == "directory",
            )
        })
        .collect()
}

fn paths_of(frame: &Value) -> Vec<String> {
    candidates_of(frame)
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

#[test]
fn files_list_ranks_and_scopes_a_walked_workspace() {
    let root = files_list_dir("walk");
    fs::write(root.join("cat.rs"), "fn cat() {}").expect("cat.rs");
    fs::write(root.join("catalog.rs"), "fn catalog() {}").expect("catalog.rs");
    fs::write(root.join("dog.rs"), "fn dog() {}").expect("dog.rs");
    fs::write(root.join(".secret"), "hidden").expect(".secret");
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}").expect("lib.rs");
    // An excluded directory: the walk never enters it.
    fs::create_dir_all(root.join("node_modules")).expect("node_modules");
    fs::write(root.join("node_modules/foo.js"), "x").expect("foo.js");

    let sessions = files_list_dir("walk-sessions");
    let mut server = spawn_server(vec![], sessions.clone());

    // A prefix match: the shorter path leads between equal scores.
    let frame = files_list(&server, 1, &root, "cat");
    assert_eq!(
        paths_of(&frame),
        vec!["cat.rs", "catalog.rs"],
        "prefix ranking puts the shorter path first"
    );

    // An exact file name.
    let frame = files_list(&server, 2, &root, "lib.rs");
    assert_eq!(paths_of(&frame), vec!["src/lib.rs"], "the exact name");

    // A directory ranks before the file under it, and is flagged.
    let frame = files_list(&server, 3, &root, "src");
    assert_eq!(
        candidates_of(&frame),
        vec![
            ("src".to_string(), true),
            ("src/lib.rs".to_string(), false)
        ],
        "the directory leads and carries kind=directory"
    );

    // A dotfile answers only a query that opens with a dot.
    let frame = files_list(&server, 4, &root, ".sec");
    assert_eq!(paths_of(&frame), vec![".secret"], "a dot query sees dotfiles");
    let frame = files_list(&server, 5, &root, "sec");
    assert_eq!(
        paths_of(&frame),
        Vec::<String>::new(),
        "a plain query hides dotfiles"
    );

    // An excluded directory is never indexed.
    let frame = files_list(&server, 6, &root, "foo");
    assert_eq!(
        paths_of(&frame),
        Vec::<String>::new(),
        "node_modules is excluded from the walk"
    );

    // A trailing slash scopes to the directory's children.
    let frame = files_list(&server, 7, &root, "src/");
    assert_eq!(paths_of(&frame), vec!["src/lib.rs"], "the directory scope");
    let frame = files_list(&server, 8, &root, "src/li");
    assert_eq!(
        paths_of(&frame),
        vec!["src/lib.rs"],
        "the scoped fragment still ranks"
    );

    // An empty query lists the workspace root: directories first, then files.
    let frame = files_list(&server, 9, &root, "");
    assert_eq!(
        candidates_of(&frame),
        vec![
            ("src".to_string(), true),
            ("cat.rs".to_string(), false),
            ("catalog.rs".to_string(), false),
            ("dog.rs".to_string(), false),
        ],
        "the root listing"
    );

    server.close_stdin();
    server.join();
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&sessions);
}

#[test]
fn files_list_uses_git_ls_files_in_a_repository() {
    let root = files_list_dir("git");
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        assert!(
            status.map(|s| s.success()).unwrap_or(false),
            "git {args:?} succeeds"
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    fs::write(root.join(".gitignore"), "gamma.rs\n").expect(".gitignore");
    fs::write(root.join("alpha.rs"), "fn alpha() {}").expect("alpha.rs");
    fs::write(root.join("beta.rs"), "fn beta() {}").expect("beta.rs");
    fs::write(root.join("gamma.rs"), "fn gamma() {}").expect("gamma.rs");
    git(&["add", "alpha.rs", ".gitignore"]);
    git(&["commit", "-qm", "init"]);

    let sessions = files_list_dir("git-sessions");
    let mut server = spawn_server(vec![], sessions.clone());

    // A tracked file comes from the cached list.
    let frame = files_list(&server, 1, &root, "alpha");
    assert_eq!(paths_of(&frame), vec!["alpha.rs"], "the tracked file");

    // An untracked file comes from the others list (`-co`).
    let frame = files_list(&server, 2, &root, "beta");
    assert_eq!(paths_of(&frame), vec!["beta.rs"], "the untracked file");

    // An ignored file is dropped by `--exclude-standard`.
    let frame = files_list(&server, 3, &root, "gamma");
    assert_eq!(
        paths_of(&frame),
        Vec::<String>::new(),
        "the ignored file is excluded"
    );

    // The root listing shows the tracked and untracked files together.
    let frame = files_list(&server, 4, &root, "");
    assert_eq!(
        paths_of(&frame),
        vec!["alpha.rs", "beta.rs"],
        "tracked and untracked share the root listing"
    );

    server.close_stdin();
    server.join();
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&sessions);
}

#[test]
fn files_list_rejects_bad_params() {
    let root = files_list_dir("params");
    let sessions = files_list_dir("params-sessions");
    let mut server = spawn_server(vec![], sessions.clone());

    // A missing cwd.
    server.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "files/list",
        "params": {"query": "x"},
    }));
    let frame = server.recv();
    assert_eq!(
        frame["error"]["message"],
        json!("files/list: cwd must be a string"),
        "the missing cwd: {frame}"
    );

    // A missing query.
    server.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "files/list",
        "params": {"cwd": root.to_string_lossy()},
    }));
    let frame = server.recv();
    assert_eq!(
        frame["error"]["message"],
        json!("files/list: query must be a string"),
        "the missing query: {frame}"
    );

    // An unknown parameter.
    server.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "files/list",
        "params": {"cwd": root.to_string_lossy(), "query": "", "limit": 5},
    }));
    let frame = server.recv();
    assert_eq!(
        frame["error"]["message"],
        json!("files/list: unknown parameter \"limit\"; expected cwd and query"),
        "the unknown parameter: {frame}"
    );

    // Params that are not an object.
    server.send(json!({
        "jsonrpc": "2.0", "id": 4, "method": "files/list",
    }));
    let frame = server.recv();
    assert_eq!(
        frame["error"]["message"],
        json!("files/list: params must be an object"),
        "the missing params: {frame}"
    );

    server.close_stdin();
    server.join();
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&sessions);
}


// ---------------------------------------------------------------------------
// Sessions task STEP 2: session/update, the session/list meta fields,
// session/search and session/export
// ---------------------------------------------------------------------------

/// One `user/message` event line. `kind` None writes no `source` at all
/// (counts as user, the module's rule).
fn user_msg_line(seq: u64, time: u64, text: &str, kind: Option<&str>) -> Value {
    let mut data = json!({
        "role": "user",
        "content": [{"type": "text", "text": text}],
        "id": format!("msg-{seq}"),
    });
    if let Some(kind) = kind {
        data["source"] = json!({"kind": kind});
    }
    json!({"type": "user/message", "seq": seq, "time": time, "data": data})
}

/// One `tool/call` event line.
fn tool_call_line(
    seq: u64,
    time: u64,
    turn: u64,
    step: u64,
    call_id: &str,
    name: &str,
    arguments: &str,
) -> Value {
    json!({
        "type": "tool/call", "seq": seq, "time": time,
        "data": {
            "turn": turn, "step": step, "callId": call_id,
            "name": name, "arguments": arguments,
        },
    })
}

/// One raw `user/message` line whose text carries placeholders: after
/// serialization each `(placeholder, escaped)` pair is replaced in the line,
/// so a hand-crafted log can carry the escaped forms (`\u00f1`, `\"`) a JSON
/// writer escapes text into — forms serde would never write from a Value.
fn raw_user_line(seq: u64, text: &str, escapes: &[(&str, &str)]) -> String {
    let data = json!({
        "role": "user",
        "content": [{"type": "text", "text": text}],
        "source": {"kind": "user"},
        "id": format!("msg-{seq}"),
    });
    let line = json!({"type": "user/message", "seq": seq, "time": 1, "data": data});
    let mut out = serde_json::to_string(&line).expect("the line serializes");
    for (placeholder, escaped) in escapes {
        out = out.replace(placeholder, escaped);
    }
    out
}

/// Writes one raw log — the header line first, then the given lines, each
/// with its newline — under `root/proj-key/<id>/session.v4.jsonl`, and
/// returns the log's path.
fn write_raw_log(root: &Path, id: &str, lines: &[String]) -> PathBuf {
    let dir = root.join("proj-key").join(format!("session-{id}"));
    fs::create_dir_all(&dir).expect("the session directory");
    let header =
        serde_json::to_string(&header_line(id, 1, Path::new("/tmp"))).expect("the header serializes");
    let mut text = header;
    text.push('\n');
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    let path = dir.join("session.v4.jsonl");
    fs::write(&path, text).expect("the log writes");
    path
}

/// Sets one log's mtime, so the search order (newest first) is the test's.
fn set_mtime(path: &Path, secs: u64) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("the log opens");
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .expect("the mtime sets");
}

/// The frame with `id`, asserting it carries an error, and its message.
fn error_reply(server: &Server, id: i64) -> String {
    loop {
        let frame = server.recv();
        if frame.get("id") == Some(&json!(id)) {
            let message = frame["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            assert!(!message.is_empty(), "the error frame: {frame}");
            return message;
        }
    }
}

/// `session/list` over the wire: the items, in the server's order.
fn wire_list(server: &Server, id: i64) -> Vec<Value> {
    server.send(json!({"jsonrpc": "2.0", "id": id, "method": "session/list"}));
    let frame = drain_until_response(server, id);
    frame["result"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn session_update_sets_a_title_the_list_uses_and_an_empty_one_removes_it() {
    let dir = workspace("serve-update-title");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![text_turn("hi there")], root.clone());
    initialize(&mut server, &dir, false);

    prompt(&server, 1, "s1", "hello world");
    wait(&server, 2, "s1");
    collect_until_idle(&server, "s1");

    let id = only_session_id(&root);
    let log = find_session_log(&root);
    let bytes_before = fs::read(&log).expect("the log reads");

    // The automatic label rides the first list.
    let items = wire_list(&server, 3);
    let auto_label = items
        .iter()
        .find(|item| item["sessionId"] == json!(id))
        .expect("the session in the list")["label"]
        .as_str()
        .expect("the label")
        .to_string();
    assert!(
        !auto_label.is_empty(),
        "the session carries an automatic label: {auto_label:?}"
    );

    // The rename: a padded title lands trimmed in meta.json beside the log.
    server.send(json!({
        "jsonrpc": "2.0", "id": 10, "method": "session/update",
        "params": {"sessionId": id, "title": "  Renamed session  "},
    }));
    let frame = drain_until_response(&server, 10);
    assert_eq!(frame["result"], json!({}), "the update answers: {frame}");

    let meta = dsh_agent::session_store::read_meta(&log);
    assert_eq!(
        meta.title.as_deref(),
        Some("Renamed session"),
        "the title lands trimmed"
    );
    assert!(!meta.archived, "the archive flag is untouched");

    // The meta file itself: beside the log, valid JSON, no temporary left.
    let meta_path = log.parent().expect("the log has a folder").join("meta.json");
    let meta_value: Value =
        serde_json::from_slice(&fs::read(&meta_path).expect("the meta reads"))
            .expect("the meta parses");
    assert_eq!(meta_value["title"], json!("Renamed session"));
    assert_eq!(meta_value["archived"], json!(false));
    let temps: Vec<String> = fs::read_dir(log.parent().expect("the folder"))
        .expect("the folder reads")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(temps.is_empty(), "no temporary file is left: {temps:?}");

    // The log stays untouched: append-only, never rewritten.
    assert_eq!(
        fs::read(&log).expect("the log reads"),
        bytes_before,
        "the rename never touches the log"
    );

    // The list uses the custom title.
    let items = wire_list(&server, 11);
    let item = items
        .iter()
        .find(|item| item["sessionId"] == json!(id))
        .expect("the session in the list");
    assert_eq!(item["customTitle"], json!("Renamed session"));
    assert_eq!(item["label"], json!("Renamed session"));
    assert_eq!(item["archived"], json!(false));

    // An empty title removes it: the automatic label comes back.
    server.send(json!({
        "jsonrpc": "2.0", "id": 12, "method": "session/update",
        "params": {"sessionId": id, "title": ""},
    }));
    drain_until_response(&server, 12);
    let meta = dsh_agent::session_store::read_meta(&log);
    assert_eq!(meta.title, None, "the empty title removes the custom one");
    let items = wire_list(&server, 13);
    let item = items
        .iter()
        .find(|item| item["sessionId"] == json!(id))
        .expect("the session in the list");
    assert_eq!(
        item["customTitle"],
        Value::Null,
        "the custom title is gone from the list"
    );
    assert_eq!(
        item["label"],
        json!(auto_label),
        "the automatic label comes back"
    );

    // The archive flag.
    server.send(json!({
        "jsonrpc": "2.0", "id": 14, "method": "session/update",
        "params": {"sessionId": id, "archived": true},
    }));
    drain_until_response(&server, 14);
    assert!(
        dsh_agent::session_store::read_meta(&log).archived,
        "the archive flag lands"
    );
    let items = wire_list(&server, 15);
    let item = items
        .iter()
        .find(|item| item["sessionId"] == json!(id))
        .expect("the session in the list");
    assert_eq!(item["archived"], json!(true));

    server.close_stdin();
    server.join();
}

#[test]
fn session_update_rejects_bad_params_and_unknown_sessions() {
    let dir = workspace("serve-update-bad");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![text_turn("hi there")], root.clone());
    initialize(&mut server, &dir, false);
    prompt(&server, 1, "s1", "hello world");
    wait(&server, 2, "s1");
    collect_until_idle(&server, "s1");
    let id = only_session_id(&root);
    let log = find_session_log(&root);

    // No params at all.
    server.send(json!({
        "jsonrpc": "2.0", "id": 10, "method": "session/update",
    }));
    assert!(
        error_reply(&server, 10).contains("params must be an object"),
        "the missing params"
    );

    // An unknown session.
    server.send(json!({
        "jsonrpc": "2.0", "id": 11, "method": "session/update",
        "params": {"sessionId": "nope", "title": "x"},
    }));
    let message = error_reply(&server, 11);
    assert!(message.contains("no session log for nope"), "{message}");

    // A missing or empty sessionId.
    server.send(json!({
        "jsonrpc": "2.0", "id": 12, "method": "session/update",
        "params": {"title": "x"},
    }));
    assert!(
        error_reply(&server, 12).contains("sessionId must be a string"),
        "the missing sessionId"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 13, "method": "session/update",
        "params": {"sessionId": "", "title": "x"},
    }));
    assert!(
        error_reply(&server, 13).contains("sessionId must not be empty"),
        "the empty sessionId"
    );

    // A title of the wrong type, more than one line, or too long.
    server.send(json!({
        "jsonrpc": "2.0", "id": 14, "method": "session/update",
        "params": {"sessionId": id, "title": 5},
    }));
    assert!(
        error_reply(&server, 14).contains("title must be a string"),
        "the numeric title"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 15, "method": "session/update",
        "params": {"sessionId": id, "title": "a\nb"},
    }));
    assert!(
        error_reply(&server, 15).contains("title must be one line"),
        "the multi-line title"
    );
    let long = "x".repeat(121);
    server.send(json!({
        "jsonrpc": "2.0", "id": 16, "method": "session/update",
        "params": {"sessionId": id, "title": long},
    }));
    assert!(
        error_reply(&server, 16).contains("at most 120 characters"),
        "the long title"
    );

    // An archive flag of the wrong type, an unknown key, nothing to update.
    server.send(json!({
        "jsonrpc": "2.0", "id": 17, "method": "session/update",
        "params": {"sessionId": id, "archived": "yes"},
    }));
    assert!(
        error_reply(&server, 17).contains("archived must be a boolean"),
        "the string archive flag"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 18, "method": "session/update",
        "params": {"sessionId": id, "archived": true, "bogus": 1},
    }));
    assert!(
        error_reply(&server, 18).contains("unknown parameter"),
        "the unknown key"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 19, "method": "session/update",
        "params": {"sessionId": id},
    }));
    assert!(
        error_reply(&server, 19).contains("nothing to update"),
        "neither field"
    );

    // None of the errors wrote a meta file.
    let meta_path = log.parent().expect("the folder").join("meta.json");
    assert!(!meta_path.exists(), "no error wrote the meta");

    // A broken meta file is rewritten cleanly: the update still works.
    fs::write(&meta_path, "not json{").expect("the broken meta writes");
    server.send(json!({
        "jsonrpc": "2.0", "id": 20, "method": "session/update",
        "params": {"sessionId": id, "archived": true},
    }));
    drain_until_response(&server, 20);
    let meta = dsh_agent::session_store::read_meta(&log);
    assert!(
        meta.archived,
        "the archive flag lands over the broken meta"
    );
    assert_eq!(meta.title, None, "the broken title is gone");

    server.close_stdin();
    server.join();
}

#[test]
fn session_update_works_while_the_session_runs() {
    let dir = workspace("serve-update-running");
    let root = dir.join("sessions");
    let (gate, entry_rx, go_tx) = make_gate(&[1]);
    let (mut server, _requests) = spawn_gated_server(gate, vec![text_turn("done")], root.clone());
    initialize(&mut server, &dir, false);

    prompt(&server, 1, "s1", "tell me about the zebra");
    // The model call is in flight and blocked: the session runs.
    recv_entry(&entry_rx);
    let id = only_session_id(&root);

    // The rename lands while the turn runs.
    server.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/update",
        "params": {"sessionId": id, "title": "Running rename"},
    }));
    drain_until_response(&server, 2);

    // The list and the search answer while the turn runs.
    let items = wire_list(&server, 3);
    let item = items.first().expect("the session in the list");
    assert_eq!(item["customTitle"], json!("Running rename"));
    server.send(json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/search",
        "params": {"query": "zebra"},
    }));
    let frame = drain_until_response(&server, 4);
    let hits = frame["result"]["items"]
        .as_array()
        .expect("the hits array");
    assert_eq!(
        hits.len(),
        1,
        "the running session carries the prompt: {hits:?}"
    );

    // Release the model call and let the turn end.
    go_tx.send(()).expect("the release");
    wait(&server, 5, "s1");
    collect_until_idle(&server, "s1");

    server.close_stdin();
    server.join();
}

#[test]
fn session_list_adds_archived_and_custom_title() {
    let dir = workspace("serve-list-meta");
    let root = dir.join("sessions");

    // Three hand-built sessions: a custom title and archive, a broken meta
    // file, and no meta file at all.
    let custom = write_log(
        &root,
        "proj",
        "session-s-cust",
        &[
            header_line("s-cust", 1, &dir),
            user_msg_line(1, 1, "the custom session", Some("user")),
        ],
        None,
    );
    fs::write(
        custom.parent().expect("the folder").join("meta.json"),
        r#"{"title": "Custom", "archived": true}"#,
    )
    .expect("the custom meta");
    let broken = write_log(
        &root,
        "proj",
        "session-s-broken",
        &[
            header_line("s-broken", 1, &dir),
            user_msg_line(1, 1, "the broken meta session", Some("user")),
        ],
        None,
    );
    fs::write(
        broken.parent().expect("the folder").join("meta.json"),
        "not json{",
    )
    .expect("the broken meta");
    write_log(
        &root,
        "proj",
        "session-s-none",
        &[
            header_line("s-none", 1, &dir),
            user_msg_line(1, 1, "the plain session", Some("user")),
        ],
        None,
    );

    let mut server = spawn_server(vec![], root.clone());
    let items = wire_list(&server, 1);
    assert_eq!(items.len(), 3, "three sessions in the list: {items:?}");

    let by_id = |id: &str| {
        items
            .iter()
            .find(|item| item["sessionId"] == json!(id))
            .unwrap_or_else(|| panic!("the session {id} in the list"))
            .clone()
    };
    let custom = by_id("s-cust");
    assert_eq!(custom["customTitle"], json!("Custom"));
    assert_eq!(custom["label"], json!("Custom"));
    assert_eq!(custom["archived"], json!(true));
    let broken = by_id("s-broken");
    assert_eq!(
        broken["customTitle"],
        Value::Null,
        "a broken meta means no title"
    );
    assert_eq!(broken["archived"], json!(false), "a broken meta means not archived");
    assert_eq!(
        broken["label"],
        json!("the broken meta session"),
        "the automatic label serves a broken meta"
    );
    let plain = by_id("s-none");
    assert_eq!(plain["customTitle"], Value::Null, "no meta means no title");
    assert_eq!(plain["archived"], json!(false), "no meta means not archived");
    assert_eq!(
        plain["label"],
        json!("the plain session"),
        "the automatic label serves no meta"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn session_search_finds_user_and_assistant_text_only() {
    let dir = workspace("serve-search-text-only");
    let root = dir.join("sessions");

    // s1: the user message carries the word.
    let s1 = write_log(
        &root,
        "proj",
        "session-s1",
        &[
            header_line("s1", 1, &dir),
            user_msg_line(1, 1, "the fox jumps over", Some("user")),
        ],
        None,
    );
    set_mtime(&s1, 5);

    // s2: only a reasoning block carries the word.
    let s2 = write_log(
        &root,
        "proj",
        "session-s2",
        &[
            header_line("s2", 1, &dir),
            json!({"type": "assistant/message", "seq": 1, "time": 1, "data": {
                "turn": 1, "step": 1,
                "message": {"role": "assistant", "content": [
                    {"type": "reasoning", "text": "I think about the fox"},
                ]},
                "stream": [],
            }}),
        ],
        None,
    );
    set_mtime(&s2, 4);

    // s3: only a tool call and its result carry the word.
    let s3 = write_log(
        &root,
        "proj",
        "session-s3",
        &[
            header_line("s3", 1, &dir),
            tool_call_line(1, 1, 1, 1, "c1", "grep", "{\"pattern\":\"fox\"}"),
            json!({"type": "tool/result", "seq": 2, "time": 1, "data": {
                "turn": 1, "step": 1,
                "message": {"role": "tool", "content": "the fox is here"},
            }}),
        ],
        None,
    );
    set_mtime(&s3, 3);

    // s4: only a producer (non-user) message carries the word.
    let s4 = write_log(
        &root,
        "proj",
        "session-s4",
        &[
            header_line("s4", 1, &dir),
            user_msg_line(1, 1, "the injected fox context", Some("agent")),
        ],
        None,
    );
    set_mtime(&s4, 2);

    // s5: a user message plus an assistant text block carrying the word in
    // another case.
    let s5 = write_log(
        &root,
        "proj",
        "session-s5",
        &[
            header_line("s5", 1, &dir),
            user_msg_line(1, 1, "what did the wolf say", Some("user")),
            json!({"type": "assistant/message", "seq": 2, "time": 1, "data": {
                "turn": 1, "step": 1,
                "message": {"role": "assistant", "content": [
                    {"type": "text", "text": "The FOX waited by the river."},
                ]},
                "stream": [],
            }}),
        ],
        None,
    );
    set_mtime(&s5, 6);

    // s6: a long user message — the snippet stays within its cap.
    let long_text = format!("{} needle {}", "a".repeat(100), "b".repeat(200));
    let s6 = write_log(
        &root,
        "proj",
        "session-s6",
        &[
            header_line("s6", 1, &dir),
            user_msg_line(1, 1, &long_text, Some("user")),
        ],
        None,
    );
    set_mtime(&s6, 7);

    let hits = dsh_agent::session_store::search_sessions(&root, "fox", 30);
    let ids: Vec<&str> = hits.iter().map(|hit| hit.session_id.as_str()).collect();
    assert_eq!(
        ids,
        ["s5", "s1"],
        "only user text and assistant text match, newest first: {ids:?}"
    );
    // The snippet: at most 120 characters, around the first match, the match
    // as written.
    let s5_hit = hits.iter().find(|hit| hit.session_id == "s5").expect("the s5 hit");
    assert!(
        s5_hit.snippet.contains("FOX"),
        "the snippet keeps the match: {:?}",
        s5_hit.snippet
    );
    assert!(
        s5_hit.snippet.chars().count() <= 120,
        "the snippet stays within its cap: {:?}",
        s5_hit.snippet
    );
    // The label: the title of the first user message.
    let s1_hit = hits.iter().find(|hit| hit.session_id == "s1").expect("the s1 hit");
    assert_eq!(
        s1_hit.label, "the fox jumps over",
        "the label is the first user message title"
    );

    // The limit and the snippet cap on a long text.
    let hits = dsh_agent::session_store::search_sessions(&root, "fox", 1);
    assert_eq!(
        hits.len(),
        1,
        "the limit cuts the hits: {hits:?}"
    );
    assert_eq!(hits[0].session_id, "s5", "the newest hit first");
    let hits = dsh_agent::session_store::search_sessions(&root, "needle", 30);
    assert_eq!(hits.len(), 1, "the long-text session: {hits:?}");
    assert!(
        hits[0].snippet.contains("needle"),
        "the snippet carries the match: {:?}",
        hits[0].snippet
    );
    assert!(
        hits[0].snippet.chars().count() <= 120,
        "the snippet stays within its cap: {:?}",
        hits[0].snippet
    );

    // The cap: 31 matching sessions, at most 30 of them, newest first.
    let root2 = dir.join("sessions-cap");
    for n in 0..31 {
        let id = format!("s-{n:02}");
        let log = write_log(
            &root2,
            "proj",
            &format!("session-{id}"),
            &[
                header_line(&id, 1, &dir),
                user_msg_line(1, 1, "the common word here", Some("user")),
            ],
            None,
        );
        set_mtime(&log, 100 + n);
    }
    let hits = dsh_agent::session_store::search_sessions(&root2, "common", 30);
    assert_eq!(hits.len(), 30, "the cap holds at 30: {}", hits.len());
    assert!(
        hits.iter().all(|hit| hit.session_id != "s-00"),
        "the oldest of the 31 is cut: {:?}",
        hits.iter().map(|hit| &hit.session_id).collect::<Vec<_>>()
    );
    assert_eq!(hits[0].session_id, "s-30", "the newest first");
}

#[test]
fn session_search_handles_escaped_words() {
    let dir = workspace("serve-search-escaped");
    let root = dir.join("sessions");

    // A `ñ` written as the `\u00f1` escape: the raw-line gate must carry the
    // escaped form of the query, or the line is never parsed.
    write_raw_log(
        &root,
        "s-n",
        &[raw_user_line(1, "la ni{E}ita llego tarde", &[("{E}", "\\u00f1")])],
    );
    // An upper-case escape `\u00D1` against a lower-case query.
    write_raw_log(
        &root,
        "s-m",
        &[raw_user_line(
            1,
            "ma{E}ana llovi{O}",
            &[("{E}", "\\u00D1"), ("{O}", "\\u00f3")],
        )],
    );
    // A quoted word: serde escapes the quotes itself, so the raw line
    // carries `dijo \"hola\"`.
    write_log(
        &root,
        "proj",
        "session-s-q",
        &[
            header_line("s-q", 1, &dir),
            user_msg_line(1, 1, "el dijo \"hola\" fuerte", Some("user")),
        ],
        None,
    );

    let hits = dsh_agent::session_store::search_sessions(&root, "niñita", 30);
    assert_eq!(hits.len(), 1, "the escaped ñ matches: {hits:?}");
    assert_eq!(hits[0].session_id, "s-n");
    assert!(
        hits[0].snippet.contains("niñita"),
        "the snippet decodes the escape: {:?}",
        hits[0].snippet
    );

    let hits = dsh_agent::session_store::search_sessions(&root, "mañana", 30);
    assert_eq!(hits.len(), 1, "the upper-case escape matches: {hits:?}");
    assert_eq!(hits[0].session_id, "s-m");
    assert!(
        hits[0].snippet.to_lowercase().contains("mañana"),
        "the snippet decodes the escape: {:?}",
        hits[0].snippet
    );

    let hits = dsh_agent::session_store::search_sessions(&root, "dijo \"hola\"", 30);
    assert_eq!(hits.len(), 1, "the escaped quotes match: {hits:?}");
    assert_eq!(hits[0].session_id, "s-q");
}

#[test]
fn session_search_rejects_bad_params() {
    let dir = workspace("serve-search-bad");
    let root = dir.join("sessions");
    let mut server = spawn_server(vec![], root.clone());

    // No params.
    server.send(json!({"jsonrpc": "2.0", "id": 10, "method": "session/search"}));
    assert!(
        error_reply(&server, 10).contains("params must be an object"),
        "the missing params"
    );

    // A query shorter than 3 characters, of any type.
    server.send(json!({
        "jsonrpc": "2.0", "id": 11, "method": "session/search",
        "params": {"query": "ab"},
    }));
    assert!(
        error_reply(&server, 11).contains("at least 3 characters"),
        "the short query"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 12, "method": "session/search",
        "params": {"query": "  ab  "},
    }));
    assert!(
        error_reply(&server, 12).contains("at least 3 characters"),
        "the short query after trimming"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 13, "method": "session/search",
        "params": {"query": 5},
    }));
    assert!(
        error_reply(&server, 13).contains("query must be a string"),
        "the numeric query"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 14, "method": "session/search",
        "params": {"limit": 5},
    }));
    assert!(
        error_reply(&server, 14).contains("query must be a string"),
        "the missing query"
    );

    // A bad limit.
    server.send(json!({
        "jsonrpc": "2.0", "id": 15, "method": "session/search",
        "params": {"query": "zebra", "limit": 0},
    }));
    assert!(
        error_reply(&server, 15).contains("positive integer"),
        "the zero limit"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 16, "method": "session/search",
        "params": {"query": "zebra", "limit": -1},
    }));
    assert!(
        error_reply(&server, 16).contains("positive integer"),
        "the negative limit"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 17, "method": "session/search",
        "params": {"query": "zebra", "limit": "x"},
    }));
    assert!(
        error_reply(&server, 17).contains("limit must be a number"),
        "the string limit"
    );

    // An unknown key.
    server.send(json!({
        "jsonrpc": "2.0", "id": 18, "method": "session/search",
        "params": {"query": "zebra", "bogus": 1},
    }));
    assert!(
        error_reply(&server, 18).contains("unknown parameter"),
        "the unknown key"
    );

    // A valid query over an empty root: no hits, and a limit over the cap
    // clamps to it.
    server.send(json!({
        "jsonrpc": "2.0", "id": 19, "method": "session/search",
        "params": {"query": "zebra", "limit": 100},
    }));
    let frame = drain_until_response(&server, 19);
    assert_eq!(
        frame["result"]["items"],
        json!([]),
        "the empty root has no hits: {frame}"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn session_search_on_a_running_session() {
    let dir = workspace("serve-search-running");
    let root = dir.join("sessions");
    let (gate, entry_rx, go_tx) = make_gate(&[1]);
    let (mut server, _requests) = spawn_gated_server(gate, vec![text_turn("done")], root.clone());
    initialize(&mut server, &dir, false);

    prompt(&server, 1, "s1", "the zebra crossing");
    recv_entry(&entry_rx);

    // The prompt is in the log while the model call is blocked.
    server.send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/search",
        "params": {"query": "zebra"},
    }));
    let frame = drain_until_response(&server, 2);
    let hits = frame["result"]["items"]
        .as_array()
        .expect("the hits array");
    assert_eq!(
        hits.len(),
        1,
        "the running session's prompt is searchable: {hits:?}"
    );
    assert!(
        hits[0]["snippet"]
            .as_str()
            .expect("the snippet")
            .contains("zebra"),
        "the snippet carries the match: {hits:?}"
    );

    go_tx.send(()).expect("the release");
    wait(&server, 3, "s1");
    collect_until_idle(&server, "s1");

    server.close_stdin();
    server.join();
}

#[test]
fn session_export_writes_markdown_and_never_overwrites() {
    let dir = workspace("serve-export");
    fs::write(dir.join("seed.txt"), "seed content\nline two\n").expect("seed.txt");
    let root = dir.join("sessions");
    let mut server = spawn_server(read_then_text_turns(), root.clone());
    initialize(&mut server, &dir, false);

    prompt(&server, 1, "s1", "read the seed please");
    wait(&server, 2, "s1");
    collect_until_idle(&server, "s1");
    let id = only_session_id(&root);

    let export_dir = dir.join("exports");
    let target = export_dir.join("notes.md");
    server.send(json!({
        "jsonrpc": "2.0", "id": 10, "method": "session/export",
        "params": {"sessionId": id, "path": target.to_string_lossy()},
    }));
    let frame = drain_until_response(&server, 10);
    let written = frame["result"]["path"].as_str().expect("the final path");
    assert_eq!(
        written,
        target.to_string_lossy(),
        "the first export takes the name"
    );

    let body = fs::read_to_string(&target).expect("the export reads");
    // Title, folder and dates.
    assert!(
        body.starts_with("# read the seed please\n\n"),
        "the automatic title heads the export: {}",
        &body[..body.len().min(60)]
    );
    assert!(
        body.contains(&format!("- Folder: {}", dir.to_string_lossy())),
        "the folder line: {body}"
    );
    assert!(body.contains("- Created: "), "the created line: {body}");
    assert!(body.contains("- Updated: "), "the updated line: {body}");
    // The user message and the assistant text, in order; the tool call as
    // one line with its name and path.
    assert!(
        body.contains("## User\n\nread the seed please\n\n"),
        "the user message: {body}"
    );
    assert!(
        body.contains("## Assistant\n\nI read it\n\n"),
        "the assistant text: {body}"
    );
    assert!(
        body.contains("- Tool call: `read` — seed.txt\n\n"),
        "the tool call line: {body}"
    );
    // No reasoning, no tool output.
    assert!(
        !body.contains("I should read the seed file"),
        "no reasoning: {body}"
    );
    assert!(!body.contains("seed content"), "no tool output: {body}");

    // Never overwrites: the second and third exports gain -2 and -3.
    for (req_id, name) in [(11, "notes-2.md"), (12, "notes-3.md")] {
        server.send(json!({
            "jsonrpc": "2.0", "id": req_id, "method": "session/export",
            "params": {"sessionId": id, "path": target.to_string_lossy()},
        }));
        let frame = drain_until_response(&server, req_id);
        let expected = export_dir.join(name);
        assert_eq!(
            frame["result"]["path"].as_str(),
            expected.to_str(),
            "the numbered export"
        );
    }
    assert_eq!(
        fs::read_to_string(&target).expect("the first export reads"),
        body,
        "the first export is untouched"
    );

    // A custom title wins over the automatic one.
    server.send(json!({
        "jsonrpc": "2.0", "id": 13, "method": "session/update",
        "params": {"sessionId": id, "title": "My exported session"},
    }));
    drain_until_response(&server, 13);
    server.send(json!({
        "jsonrpc": "2.0", "id": 14, "method": "session/export",
        "params": {"sessionId": id, "path": export_dir.join("titled.md").to_string_lossy()},
    }));
    drain_until_response(&server, 14);
    let titled =
        fs::read_to_string(export_dir.join("titled.md")).expect("the titled export reads");
    assert!(
        titled.starts_with("# My exported session\n\n"),
        "the custom title heads the export: {}",
        &titled[..titled.len().min(60)]
    );

    // A broken meta file falls back to the automatic title.
    let log = find_session_log(&root);
    fs::write(
        log.parent().expect("the folder").join("meta.json"),
        "not json{",
    )
    .expect("the broken meta");
    server.send(json!({
        "jsonrpc": "2.0", "id": 15, "method": "session/export",
        "params": {"sessionId": id, "path": export_dir.join("broken.md").to_string_lossy()},
    }));
    drain_until_response(&server, 15);
    let broken =
        fs::read_to_string(export_dir.join("broken.md")).expect("the broken-meta export reads");
    assert!(
        broken.starts_with("# read the seed please\n\n"),
        "the automatic title over a broken meta: {}",
        &broken[..broken.len().min(60)]
    );

    // Bad params: an unknown session, a missing sessionId, a missing or
    // empty path, a non-string, an unknown key.
    server.send(json!({
        "jsonrpc": "2.0", "id": 16, "method": "session/export",
        "params": {"sessionId": "nope", "path": "/tmp/x.md"},
    }));
    assert!(
        error_reply(&server, 16).contains("no session log for nope"),
        "the unknown session"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 17, "method": "session/export",
        "params": {"path": "/tmp/x.md"},
    }));
    assert!(
        error_reply(&server, 17).contains("sessionId must be a string"),
        "the missing sessionId"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 18, "method": "session/export",
        "params": {"sessionId": id},
    }));
    assert!(
        error_reply(&server, 18).contains("path must be a string"),
        "the missing path"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 19, "method": "session/export",
        "params": {"sessionId": id, "path": ""},
    }));
    assert!(
        error_reply(&server, 19).contains("path must not be empty"),
        "the empty path"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 20, "method": "session/export",
        "params": {"sessionId": id, "path": 5},
    }));
    assert!(
        error_reply(&server, 20).contains("path must be a string"),
        "the numeric path"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 21, "method": "session/export",
        "params": {"sessionId": id, "path": "/tmp/x.md", "bogus": 1},
    }));
    assert!(
        error_reply(&server, 21).contains("unknown parameter"),
        "the unknown key"
    );
    server.send(json!({
        "jsonrpc": "2.0", "id": 22, "method": "session/export",
    }));
    assert!(
        error_reply(&server, 22).contains("params must be an object"),
        "the missing params"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn session_export_works_while_the_session_runs() {
    let dir = workspace("serve-export-running");
    fs::write(dir.join("seed.txt"), "seed content\nline two\n").expect("seed.txt");
    let root = dir.join("sessions");
    let (gate, entry_rx, go_tx) = make_gate(&[1]);
    let (mut server, _requests) =
        spawn_gated_server(gate, read_then_text_turns(), root.clone());
    initialize(&mut server, &dir, false);

    prompt(&server, 1, "s1", "read the seed please");
    recv_entry(&entry_rx);

    // The log carries the prompt while the model call is blocked: the
    // export writes what is there.
    let id = only_session_id(&root);
    let target = dir.join("exports").join("partial.md");
    server.send(json!({
        "jsonrpc": "2.0", "id": 10, "method": "session/export",
        "params": {"sessionId": id, "path": target.to_string_lossy()},
    }));
    let frame = drain_until_response(&server, 10);
    let written = frame["result"]["path"].as_str().expect("the final path");
    let body = fs::read_to_string(written).expect("the partial export reads");
    assert!(
        body.contains("## User\n\nread the seed please\n\n"),
        "the prompt is in the partial export: {body}"
    );
    assert!(
        !body.contains("## Assistant"),
        "the turn has not answered yet: {body}"
    );

    go_tx.send(()).expect("the release");
    wait(&server, 11, "s1");
    collect_until_idle(&server, "s1");

    server.close_stdin();
    server.join();
}

#[test]
fn a_rename_leaves_the_log_untouched_so_a_resume_is_byte_identical() {
    // A runs one prompt and dies; B renames A's session, resumes it and
    // runs the second prompt; C runs both prompts in one process without
    // any rename. B's second request must equal C's: the rename wrote only
    // the meta file, and the log stayed append-only.
    let dir = workspace("serve-rename-resume");
    fs::write(dir.join("seed.txt"), "seed content\nline two\n").expect("seed.txt");
    let root_a = dir.join("sessions");
    let root_c = dir.join("sessions-c");

    // A: one prompt, then the process ends.
    let mut server_a = spawn_server(read_then_text_turns(), root_a.clone());
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 1, "s1", "first");
    wait(&server_a, 2, "s1");
    collect_until_idle(&server_a, "s1");
    server_a.close_stdin();
    server_a.join();
    let id_a = only_session_id(&root_a);
    let log_a = find_session_log(&root_a);
    let bytes_before = fs::read(&log_a).expect("the log reads");

    // C: the same two prompts in one process, the reference.
    let mut script_c = read_then_text_turns();
    script_c.push(text_turn("done-c"));
    let mut server_c = spawn_server(script_c, root_c.clone());
    initialize(&mut server_c, &dir, false);
    prompt(&server_c, 1, "s1", "first");
    wait(&server_c, 2, "s1");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 3, "s1", "second");
    wait(&server_c, 4, "s1");
    collect_until_idle(&server_c, "s1");
    let req_c = server_c.request_log();
    assert_eq!(req_c.len(), 3, "C sent three model requests: {req_c:#?}");
    server_c.close_stdin();
    server_c.join();

    // B: rename A's session, then resume it and run the second prompt.
    let mut server_b = spawn_server(vec![text_turn("done-b")], root_a.clone());
    initialize(&mut server_b, &dir, false);
    server_b.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/update",
        "params": {"sessionId": id_a, "title": "Renamed session"},
    }));
    let frame = drain_until_response(&server_b, 1);
    assert_eq!(frame["result"], json!({}), "the rename answers: {frame}");

    // The rename never touches the log.
    assert_eq!(
        fs::read(&log_a).expect("the log reads"),
        bytes_before,
        "the rename leaves the log untouched"
    );

    let frame = resume(&server_b, 2, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers: {frame}");
    prompt(&server_b, 3, &id_a, "second");
    wait(&server_b, 4, &id_a);
    drain_until_response(&server_b, 4);
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    server_b.close_stdin();
    server_b.join();

    // B's request equals C's second request — the rename changed nothing
    // but the meta file.
    assert_eq!(
        normalize_time_line(&req_b[0]),
        normalize_time_line(&req_c[2]),
        "the resumed request after the rename differs from the reference"
    );
}

// ---------------------------------------------------------------------------
// The 2026-12-26 task: `session/steer` — a text joins the running turn at
// its next step, without cutting it
// ---------------------------------------------------------------------------

/// Sends `session/steer` with one text block and returns the answer frame.
fn steer(server: &Server, id: i64, session: &str, text: &str) -> Value {
    server.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/steer",
        "params": {"sessionId": session, "contentBlocks": [{"type": "text", "text": text}]},
    }));
    drain_until_response(server, id)
}

/// Drains frames until the wait answer (`wait_id`) arrives and the session
/// reports idle, so a test can act at the end of a turn.
fn drain_to_wait_and_idle(server: &Server, wait_id: i64) {
    let mut saw_wait = false;
    let mut saw_idle = false;
    while !(saw_wait && saw_idle) {
        let frame = server.recv();
        match frame.get("method").and_then(Value::as_str) {
            Some("session.status") => {
                if frame["params"]["status"] == "idle" {
                    saw_idle = true;
                }
            }
            Some("session.event") => {}
            _ => {
                assert_eq!(frame["id"], json!(wait_id), "the wait answer: {frame}");
                assert_eq!(frame["result"], json!({}), "the wait answers {{}}: {frame}");
                saw_wait = true;
            }
        }
    }
}

#[test]
fn a_steer_during_a_tool_call_enters_after_the_result_and_before_the_next_call() {
    let dir = workspace("serve-steer-tool");
    let target = tmp_target("steer-tool");
    let _ = fs::remove_file(&target);
    let mut server = spawn_server(
        vec![write_escalation_turn(&target, "escalated"), text_turn("done")],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "s1", "write the file");
    wait(&server, 3, "s1");

    // The tool call is pending on the approval ask: drain to it.
    let frame = loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            break frame;
        }
    };
    let approval_id = frame["id"].clone();

    // A steer while the tool call waits joins the running turn.
    let frame = steer(&server, 4, "s1", "join one");
    assert_eq!(frame["result"], json!({"accepted": true}), "the steer is accepted: {frame}");

    // allowed-once: the tool runs, its result enters, then the steer takes
    // the next step's boundary before the second model call.
    server.send(json!({
        "jsonrpc": "2.0", "id": approval_id, "result": {"outcome": "allowed-once"},
    }));
    drain_to_wait_and_idle(&server, 3);
    let _ = fs::remove_file(&target);

    // The second request extends the first: the same head and opening bytes,
    // then the tool call, its result, and the steer at the end. Nothing
    // before the steer is rewritten, so the prompt cache keeps its prefix.
    let requests = server.request_log();
    assert_eq!(requests.len(), 2, "one request per model call");
    let marker = r#"],"stream":true"#;
    let cut = requests[0]
        .find(marker)
        .expect("the request carries the stream flag");
    assert!(
        requests[1].starts_with(&requests[0][..cut]),
        "the steer did not rewrite the bytes before it"
    );
    let result_pos = requests[1]
        .find("Created file")
        .expect("the tool result is in the request");
    let steer_pos = requests[1]
        .find("join one")
        .expect("the steer text is in the request");
    assert!(
        steer_pos > result_pos,
        "the steer enters after the tool result"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn two_steers_keep_their_order() {
    let dir = workspace("serve-steer-order");
    let target = tmp_target("steer-order");
    let _ = fs::remove_file(&target);
    let mut server = spawn_server(
        vec![write_escalation_turn(&target, "escalated"), text_turn("done")],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, true);

    prompt(&server, 2, "s1", "write the file");
    wait(&server, 3, "s1");

    let frame = loop {
        let frame = server.recv();
        if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
            break frame;
        }
    };
    let approval_id = frame["id"].clone();

    // Two steers while the tool call waits: both are accepted, in order.
    let frame = steer(&server, 4, "s1", "join one");
    assert_eq!(frame["result"], json!({"accepted": true}), "the first steer: {frame}");
    let frame = steer(&server, 5, "s1", "join two");
    assert_eq!(frame["result"], json!({"accepted": true}), "the second steer: {frame}");

    server.send(json!({
        "jsonrpc": "2.0", "id": approval_id, "result": {"outcome": "allowed-once"},
    }));
    drain_to_wait_and_idle(&server, 3);
    let _ = fs::remove_file(&target);

    let requests = server.request_log();
    assert_eq!(requests.len(), 2, "one request per model call");
    let one_pos = requests[1]
        .find("join one")
        .expect("the first steer is in the request");
    let two_pos = requests[1]
        .find("join two")
        .expect("the second steer is in the request");
    assert!(one_pos < two_pos, "the steers keep their order");

    server.close_stdin();
    server.join();
}

#[test]
fn a_steer_during_the_final_reply_keeps_the_turn_going() {
    let dir = workspace("serve-steer-final");
    let (gate, entry_rx, go_tx) = make_gate(&[1]);
    let (mut server, _requests) = spawn_gated_server(
        gate,
        vec![text_turn("first reply"), text_turn("second reply")],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 2, "s1", "go");
    // The first model call is in flight: it answers a text reply with no
    // tool calls, which normally ends the turn.
    let _entry = recv_entry(&entry_rx);

    // A steer while the reply is in flight joins the running turn.
    let frame = steer(&server, 4, "s1", "join me");
    assert_eq!(frame["result"], json!({"accepted": true}), "the steer is accepted: {frame}");

    // Release the call: the reply enters and the step ends, but the inbox is
    // not empty, so the turn goes on with a second model call.
    go_tx.send(()).expect("the release");
    collect_until_idle(&server, "s1");

    let requests = server.request_log();
    assert_eq!(
        requests.len(),
        2,
        "the steer kept the turn going to a second model call"
    );
    assert!(
        requests[1].contains("join me"),
        "the steer enters the next request"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn a_steer_to_an_idle_session_is_not_accepted() {
    let dir = workspace("serve-steer-idle");
    let mut server = spawn_server(vec![text_turn("done")], dir.join("sessions"));
    initialize(&mut server, &dir, false);

    // Run a turn to completion so the session is idle.
    prompt(&server, 2, "s1", "hello");
    wait(&server, 3, "s1");
    collect_until_idle(&server, "s1");

    // The session is idle: the steer is refused and nothing is kept.
    let frame = steer(&server, 4, "s1", "join me");
    assert_eq!(
        frame["result"],
        json!({"accepted": false}),
        "an idle session refuses the steer: {frame}"
    );

    let requests = server.request_log();
    assert_eq!(
        requests.len(),
        1,
        "the refused steer added no model call"
    );
    assert!(
        !requests[0].contains("join me"),
        "the refused steer left nothing behind"
    );

    server.close_stdin();
    server.join();
}

#[test]
fn resume_rebuilds_a_request_with_a_mid_turn_steered_message() {
    // A runs one turn with a steer in the middle and dies; C runs the same
    // turn plus a second prompt without any resume; B resumes A's log and
    // runs the second prompt. B's request must equal C's second-prompt
    // request: the replay rebuilt the conversation, steer message included.
    let dir = workspace("serve-steer-resume");
    let root_a = dir.join("sessions");
    let root_c = dir.join("sessions-c");

    // A: one turn with a steer during the first model call, then the process
    // ends.
    let (gate_a, entry_rx_a, go_tx_a) = make_gate(&[1]);
    let (mut server_a, _requests) = spawn_gated_server(
        gate_a,
        vec![text_turn("reply one"), text_turn("reply two")],
        root_a.clone(),
    );
    initialize(&mut server_a, &dir, false);
    prompt(&server_a, 2, "s1", "go");
    let _entry = recv_entry(&entry_rx_a);
    let frame = steer(&server_a, 4, "s1", "join one");
    assert_eq!(frame["result"], json!({"accepted": true}), "A's steer: {frame}");
    go_tx_a.send(()).expect("the release");
    collect_until_idle(&server_a, "s1");
    let req_a = server_a.request_log();
    assert_eq!(req_a.len(), 2, "A sent two model requests: {req_a:#?}");
    server_a.close_stdin();
    server_a.join();
    let id_a = only_session_id(&root_a);

    // C: the same turn plus a second prompt in one process, the reference.
    let (gate_c, entry_rx_c, go_tx_c) = make_gate(&[1]);
    let (mut server_c, _requests) = spawn_gated_server(
        gate_c,
        vec![
            text_turn("reply one"),
            text_turn("reply two"),
            text_turn("second-c"),
        ],
        root_c.clone(),
    );
    initialize(&mut server_c, &dir, false);
    prompt(&server_c, 2, "s1", "go");
    let _entry = recv_entry(&entry_rx_c);
    let frame = steer(&server_c, 4, "s1", "join one");
    assert_eq!(frame["result"], json!({"accepted": true}), "C's steer: {frame}");
    go_tx_c.send(()).expect("the release");
    collect_until_idle(&server_c, "s1");
    prompt(&server_c, 5, "s1", "second");
    wait(&server_c, 6, "s1");
    collect_until_idle(&server_c, "s1");
    let req_c = server_c.request_log();
    assert_eq!(req_c.len(), 3, "C sent three model requests: {req_c:#?}");
    server_c.close_stdin();
    server_c.join();

    // B: resume A's log, then the second prompt.
    let mut server_b = spawn_server(vec![text_turn("second-b")], root_a.clone());
    initialize(&mut server_b, &dir, false);
    let frame = resume(&server_b, 1, &id_a);
    assert_eq!(frame["result"], json!({}), "the resume answers {{}}: {frame}");
    prompt(&server_b, 2, &id_a, "second");
    wait(&server_b, 3, &id_a);
    drain_until_response(&server_b, 3);
    let req_b = server_b.request_log();
    assert_eq!(req_b.len(), 1, "B sent one model request: {req_b:#?}");
    server_b.close_stdin();
    server_b.join();

    // B's second-prompt request equals C's: the replay carried the steered
    // message that joined the turn in the middle.
    assert!(
        req_c[2].contains("join one"),
        "the reference carries the steered message"
    );
    assert_eq!(
        normalize_time_line(&req_b[0]),
        normalize_time_line(&req_c[2]),
        "the resumed request differs from the reference"
    );
}

// ---------------------------------------------------------------------------
// The 2026-12-26 task: `session/pulse` during a running tool call
// ---------------------------------------------------------------------------

/// A turn that calls `bash` with a command that keeps the tool phase open
/// long enough for a `session/pulse` to arrive while the call still runs.
/// The `description` is what the lamp's detail carries.
fn bash_slow_turn(id: &str, description: &str) -> Turn {
    Turn {
        content: vec![Block::ToolCall {
            id: id.to_string(),
            name: "bash".to_string(),
            arguments: json!({
                "command": "sleep 2",
                "description": description,
            })
            .to_string(),
        }],
        stop_reason: "toolUse".to_string(),
        usage: json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}),
    }
}

/// The pulse answers at once from the reader thread, also while a turn
/// runs: asked during a `bash` call that is still running (a `sleep`), the
/// answer says `running`, the phase is `"tool"`, and the detail carries the
/// call's name and description. Nothing waits on the worker.
#[test]
fn session_pulse_answers_during_a_running_tool_call_with_phase_tool() {
    let dir = workspace("serve-pulse-tool");
    // Two turns: the bash call (step 1), then a text reply (step 2). The
    // pulse is read during step 1's call; the second turn keeps the script
    // from exhausting if the worker reaches step 2 before stdin closes.
    let mut server = spawn_server(
        vec![
            bash_slow_turn("call-sleep", "the lamp's test command"),
            text_turn("done"),
        ],
        dir.join("sessions"),
    );
    initialize(&mut server, &dir, false);

    prompt(&server, 2, "s1", "run a slow command");
    // The prompt's receipt: the admitted message id.
    drain_until_response(&server, 2);

    // The `tool/call` event is logged before the call runs; wait for it,
    // then ask the pulse while the call (`sleep 2`) is still running.
    wait_for_event(&server, "s1", "tool/call");
    server.send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/pulse",
        "params": {"sessionId": "s1"},
    }));
    let frame = drain_until_response(&server, 3);
    let result = &frame["result"];

    // The answer: running, the tool phase, the live worker, and the detail
    // "name: description" cut to 80 characters.
    assert_eq!(result["running"], json!(true), "the pulse: {frame}");
    assert_eq!(result["phase"], json!("tool"), "the pulse: {frame}");
    assert_eq!(result["workerAlive"], json!(true), "the pulse: {frame}");
    let detail = result["detail"].as_str().expect("the detail is a string");
    assert!(
        detail.contains("bash"),
        "the detail names the tool: {detail}"
    );
    assert!(
        detail.contains("the lamp's test command"),
        "the detail carries the description: {detail}"
    );
    assert!(
        detail.chars().count() <= 80,
        "the detail is cut to 80 characters: {detail}"
    );

    server.close_stdin();
    server.join();
}
