//! Subprocess client for `dsh-rs serve`: NDJSON JSON-RPC 2.0 over stdio.
//!
//! Three threads per server process:
//! - **writer**: owns the child and its stdin; sends `initialize` at spawn,
//!   then requests queued by the UI. Every request carries the session id
//!   the UI picked (piece 10 step 4b): prompts and interrupts name their
//!   session, and generic requests (`session/list`, `session/events`,
//!   `session/resume`) go through the same queue.
//!   On `Shutdown` (or a write error) it drops stdin, waits up to 3s, kills.
//! - **reader**: stdout lines -> [`ServerMsg`] on the event channel; the
//!   first EOF sends [`ServerMsg::Died`] (the UI must never close silently).
//! - **stderr**: drains the server's stderr into a log file
//!   (`~/.local/state/dsh-app/serve.log`) and a ring buffer the UI shows in
//!   the death banner. Without this reader a chatty server could fill the
//!   pipe buffer and block.
//!
//! The UI owns a [`Client`] and drains [`Client::events`] from a GPUI task
//! (an `async_channel::Receiver`: the pump awaits the next message instead
//! of polling on a timer, so an idle app wakes on nothing).

use async_channel::{Receiver as EventReceiver, Sender as EventSender};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// One decoded frame from the server's stdout.
#[derive(Debug)]
pub enum ServerMsg {
    Response {
        id: i64,
        result: Option<Value>,
        error: Option<String>,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// A server-to-client request (`method` plus `id`): the client must
    /// answer it with a response frame carrying the same `id`. The server
    /// sends these for approval requests (piece 10 step 3).
    Request {
        id: i64,
        method: String,
        params: Value,
    },
    /// stdout reached EOF: the server process is gone (or its pipe closed).
    Died { reason: String },
}

/// Commands from the UI to the writer thread.
enum Cmd {
    /// Piece 10 step 6: `cwd` and `effort` are the prompt's optional
    /// per-session params — `None` leaves the key off the frame, so a
    /// prompt without them is byte-identical to before the step. The
    /// two-agent switch: `agents` is `Some(2)` only for a two-agent turn;
    /// `None` (a one-agent prompt) leaves the key off the frame.
    Prompt {
        id: i64,
        session_id: String,
        text: String,
        cwd: Option<String>,
        effort: Option<String>,
        agents: Option<u8>,
    },
    Interrupt { id: i64, session_id: String },
    /// The 2026-12-26 task: "Send now" — `session/steer` joins the text to
    /// the session's running turn at its next step, without cutting it.
    /// Text blocks only, like `session/prompt`.
    Steer { id: i64, session_id: String, text: String },
    /// A generic client-to-server request (piece 10 step 4b): the writer
    /// sends `{id, method, params}` and the answer comes back on the event
    /// channel as `ServerMsg::Response` under the same `id`.
    Request { id: i64, method: String, params: Value },
    /// Answer a server-to-client request: `{"result": {"outcome": ...}}`
    /// under the request's `id`.
    Answer { id: i64, outcome: String },
    Shutdown,
}

#[derive(Clone)]
pub struct ClientOpts {
    pub cwd: String,
    pub provider: String,
    pub model: String,
    pub reasoning_effort: String,
    pub max_tokens: u64,
}

pub struct Client {
    cmd_tx: Sender<Cmd>,
    events_rx: Option<EventReceiver<ServerMsg>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    init_id: i64,
    next_id: AtomicI64,
    /// The approval request ids this client already answered. The UI guards
    /// on state; this is the wire-level guarantee that a second click (or a
    /// duplicated frame) sends nothing.
    answered: Mutex<HashSet<i64>>,
}

/// Keep this many stderr lines for the death banner.
const STDERR_RING: usize = 120;

impl Client {
    /// Spawn `program serve` with the given options; `extra` are the extra
    /// arguments for the engine, appended after `serve`.
    pub fn spawn(program: &str, extra: &[&str], opts: &ClientOpts) -> std::io::Result<Self> {
        let args: Vec<&str> = std::iter::once("serve").chain(extra.iter().copied()).collect();
        Self::spawn_with(program, &args, opts)
    }

    /// Spawn an arbitrary command line (tests use `/bin/sh -c ...`).
    pub fn spawn_with(
        program: &str,
        args: &[&str],
        opts: &ClientOpts,
    ) -> std::io::Result<Self> {
        let mut child = Command::new(program)
            .args(args)
            .current_dir(&opts.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| std::io::Error::other("no stderr"))?;

        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        // Request ids: 1 is initialize; prompts and interrupts follow.
        let init_id: i64 = 1;
        let next_id = AtomicI64::new(2);

        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        // Unbounded on purpose: the reader must never block on the UI, and
        // the pump drains the queue in one pass per wakeup.
        let (ev_tx, ev_rx) = async_channel::unbounded::<ServerMsg>();

        spawn_writer(cmd_rx, child, stdin, opts.clone(), init_id);
        spawn_reader(stdout, ev_tx);
        spawn_stderr(stderr, stderr_tail.clone());

        Ok(Self {
            cmd_tx,
            events_rx: Some(ev_rx),
            stderr_tail,
            init_id,
            next_id,
            answered: Mutex::new(HashSet::new()),
        })
    }

    /// Take the event receiver for the UI's pump task (once per client).
    pub fn events(&mut self) -> EventReceiver<ServerMsg> {
        self.events_rx
            .take()
            .expect("Client::events called twice")
    }

    /// The id the client's `initialize` request used.
    pub fn init_id(&self) -> i64 {
        self.init_id
    }

    /// Queue a prompt for `session_id`; returns the request id (matched on
    /// the response). The session id is the UI's: the server logs the run
    /// under it when it has the `session-<uuid v4>` form. `cwd` and
    /// `effort` ride the frame when present (piece 10 step 6): the first
    /// prompt of a created session names its folder, and every prompt
    /// carries the session's effort.
    pub fn prompt(
        &self,
        session_id: &str,
        text: &str,
        cwd: Option<&str>,
        effort: Option<&str>,
        agents: Option<u8>,
    ) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let _ = self
            .cmd_tx
            .send(Cmd::Prompt {
                id,
                session_id: session_id.to_string(),
                text: text.to_string(),
                cwd: cwd.map(str::to_string),
                effort: effort.map(str::to_string),
                agents,
            });
        id
    }

    /// Queue an interrupt for `session_id`; returns the request id.
    pub fn interrupt(&self, session_id: &str) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let _ = self
            .cmd_tx
            .send(Cmd::Interrupt {
                id,
                session_id: session_id.to_string(),
            });
        id
    }

    /// The 2026-12-26 task: queue a `session/steer` for `session_id` — the
    /// text joins the session's running turn at its next step, without
    /// cutting it; returns the request id the answer arrives under.
    pub fn steer(&self, session_id: &str, text: &str) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(Cmd::Steer {
            id,
            session_id: session_id.to_string(),
            text: text.to_string(),
        });
        id
    }

    /// Queue a generic request (`session/list`, `session/events`,
    /// `session/resume`, …); returns the request id the answer arrives
    /// under. The UI correlates the answer by id.
    pub fn request(&self, method: &str, params: Value) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(Cmd::Request {
            id,
            method: method.to_string(),
            params,
        });
        id
    }

    /// Answer a pending approval request with the wire outcome
    /// (`allowed-once`, `allowed-turn` or `rejected`). Returns false when
    /// this id was already answered, so a duplicated answer never reaches
    /// the wire.
    pub fn answer(&self, id: i64, outcome: &str) -> bool {
        {
            let mut answered = self.answered.lock().unwrap_or_else(|p| p.into_inner());
            if !answered.insert(id) {
                return false;
            }
        }
        let _ = self.cmd_tx.send(Cmd::Answer {
            id,
            outcome: outcome.to_string(),
        });
        true
    }

    /// The stderr lines kept so far (most recent last).
    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr_tail
            .lock()
            .map(|tail| tail.iter().cloned().collect())
            .unwrap_or_default()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Non-blocking: the writer thread does the waiting and the kill.
        let _ = self.cmd_tx.send(Cmd::Shutdown);
    }
}

/// One batch of server messages for the UI's pump task: waits for the
/// next message and keeps it as the batch's first element, then appends
/// everything already queued. `None` means the channel closed with
/// nothing left, so the client is gone.
///
/// The first message must not be dropped: `recv` *returns* it. An earlier
/// version of the pump awaited `recv` for the wake-up alone and discarded
/// the message, so every lone message was lost — the initialize response
/// included, which froze the window on "connecting…".
pub async fn next_batch(rx: &EventReceiver<ServerMsg>) -> Option<Vec<ServerMsg>> {
    let first = rx.recv().await.ok()?;
    let mut batch = Vec::with_capacity(1);
    batch.push(first);
    while let Ok(msg) = rx.try_recv() {
        batch.push(msg);
    }
    Some(batch)
}

#[cfg(test)]
fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn spawn_writer(
    cmd_rx: std::sync::mpsc::Receiver<Cmd>,
    child: Child,
    mut stdin: std::process::ChildStdin,
    opts: ClientOpts,
    init_id: i64,
) {
    thread::spawn(move || {
        // The server requires initialize before anything else; send it
        // immediately. The UI gates sending on the response anyway.
        let init = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "cwd": opts.cwd,
                "provider": opts.provider,
                "model": opts.model,
                "deltas": true,
                // The UI answers approvals itself (piece 10 step 3): the
                // server puts every escalated call on the wire.
                "approvalRequests": true,
                "reasoningEffort": opts.reasoning_effort,
                "maxTokens": opts.max_tokens,
            }
        });
        if write_line(&mut stdin, &init).is_err() {
            // Server already gone; the reader will report EOF.
            return;
        }

        let mut child = child;
        for cmd in cmd_rx {
            let req = match cmd {
                Cmd::Prompt {
                    id,
                    session_id,
                    text,
                    cwd,
                    effort,
                    agents,
                } => {
                    let mut params = json!({
                        "sessionId": session_id,
                        "contentBlocks": [ { "type": "text", "text": text } ],
                    });
                    // Piece 10 step 6: the optional keys appear only when
                    // the UI carries them.
                    if let Some(cwd) = cwd {
                        params["cwd"] = json!(cwd);
                    }
                    if let Some(effort) = effort {
                        params["reasoningEffort"] = json!(effort);
                    }
                    // The two-agent switch: the key appears only on a
                    // two-agent turn.
                    if let Some(agents) = agents {
                        params["agents"] = json!(agents);
                    }
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/prompt",
                        "params": params,
                    })
                }
                Cmd::Interrupt { id, session_id } => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/interrupt",
                    "params": { "sessionId": session_id },
                }),
                Cmd::Steer { id, session_id, text } => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/steer",
                    "params": {
                        "sessionId": session_id,
                        "contentBlocks": [ { "type": "text", "text": text } ],
                    },
                }),
                Cmd::Request { id, method, params } => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params,
                }),
                Cmd::Answer { id, outcome } => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "outcome": outcome },
                }),
                Cmd::Shutdown => break,
            };
            if write_line(&mut stdin, &req).is_err() {
                break;
            }
        }

        // Shutdown: drop stdin so the server sees EOF and exits on its own;
        // give it 3s, then kill.
        drop(stdin);
        let start = std::time::Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                    thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
    });
}

fn spawn_reader(stdout: std::process::ChildStdout, ev_tx: EventSender<ServerMsg>) {
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            // Unparseable line: the server should not send any; skip.
            if let Some(msg) = parse_line(&line) {
                if ev_tx.send_blocking(msg).is_err() {
                    return; // UI gone
                }
            }
        }
        let _ = ev_tx.send_blocking(ServerMsg::Died {
            reason: "the server closed the connection".into(),
        });
    });
}

fn spawn_stderr(stderr: std::process::ChildStderr, stderr_tail: Arc<Mutex<VecDeque<String>>>) {
    thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut log = open_log();
        for line in reader.lines().map_while(Result::ok) {
            if let Some(file) = &mut log {
                let _ = writeln!(file, "{line}");
            }
            if let Ok(mut tail) = stderr_tail.lock() {
                if tail.len() >= STDERR_RING {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        }
    });
}

/// Append-only log of everything the server writes to stderr.
fn open_log() -> Option<std::fs::File> {
    let home = std::env::var("HOME").ok()?;
    let dir = std::path::Path::new(&home).join(".local/state/dsh-app");
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("serve.log"))
        .ok()
}

/// Decode one stdout line. Notifications carry `method`; responses carry
/// `id` plus `result` or `error`; requests carry `method` plus `id`. Pure,
/// so tests can feed recorded frames.
pub fn parse_line(line: &str) -> Option<ServerMsg> {
    let v: Value = serde_json::from_str(line).ok()?;
    if let Some(method) = v.get("method").and_then(Value::as_str) {
        // A `method` with an `id` is a request: the client must answer it.
        if let Some(id) = v.get("id").and_then(Value::as_i64) {
            return Some(ServerMsg::Request {
                id,
                method: method.to_string(),
                params: v.get("params").cloned().unwrap_or(Value::Null),
            });
        }
        return Some(ServerMsg::Notification {
            method: method.to_string(),
            params: v.get("params").cloned().unwrap_or(Value::Null),
        });
    }
    let id = v.get("id").and_then(Value::as_i64)?;
    let result = v.get("result").cloned();
    let error = v.get("error").map(|e| {
        e.get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error")
            .to_string()
    });
    Some(ServerMsg::Response { id, result, error })
}

fn write_line(stdin: &mut std::process::ChildStdin, req: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(req).map_err(std::io::Error::other)?;
    line.push(b'\n');
    stdin.write_all(&line)?;
    stdin.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> ClientOpts {
        ClientOpts {
            cwd: "/tmp".into(),
            provider: "basalt-local".into(),
            model: "test-model".into(),
            reasoning_effort: "low".into(),
            max_tokens: 16384,
        }
    }

    /// Minimal synchronous driver for channel futures: polls until ready,
    /// yielding between polls. Plain `#[test]` only — no gpui scheduler, so
    /// the deterministic-scheduler thread rules do not apply here.
    fn spin_block_on<R>(future: impl std::future::Future<Output = R>) -> R {
        let mut future = std::pin::pin!(future);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match future.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(value) => return value,
                std::task::Poll::Pending => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "spin_block_on: the future never became ready"
                    );
                    std::thread::yield_now();
                }
            }
        }
    }

    // --- next_batch (piece 10 step 3) -------------------------------------
    //
    // The pump must never lose the message `recv` returned: an earlier
    // version awaited `recv` for the wake-up alone and dropped it, losing
    // every lone message (the initialize response included).

    #[test]
    fn next_batch_delivers_a_lone_message() {
        let (tx, rx) = async_channel::unbounded::<ServerMsg>();
        tx.try_send(ServerMsg::Response {
            id: 1,
            result: Some(serde_json::json!({ "ok": true })),
            error: None,
        })
        .unwrap();
        let batch = spin_block_on(async { next_batch(&rx).await })
            .expect("the lone queued message must arrive");
        assert_eq!(batch.len(), 1);
        assert!(matches!(batch[0], ServerMsg::Response { id: 1, .. }));
    }

    #[test]
    fn next_batch_delivers_100_messages_complete_and_in_order() {
        let (tx, rx) = async_channel::unbounded::<ServerMsg>();
        // All 100 queued before the pump wakes: one batch, in order.
        for i in 0..100 {
            tx.try_send(ServerMsg::Notification {
                method: format!("m{i}"),
                params: serde_json::json!({ "i": i }),
            })
            .unwrap();
        }
        let batch = spin_block_on(async { next_batch(&rx).await })
            .expect("queued messages must arrive");
        assert_eq!(batch.len(), 100);
        for (pos, msg) in batch.iter().enumerate() {
            match msg {
                ServerMsg::Notification { method, params } => {
                    assert_eq!(method, &format!("m{pos}"));
                    assert_eq!(params["i"], pos);
                }
                _ => panic!("expected notification at position {pos}"),
            }
        }
    }

    #[test]
    fn next_batch_handles_messages_arriving_one_by_one() {
        let (tx, rx) = async_channel::unbounded::<ServerMsg>();
        // A sender thread delivers the 100 messages one at a time while
        // the pump consumes them; every wake must keep what `recv`
        // returned, and the batches must cover 0..100 in order.
        let sender = std::thread::spawn(move || {
            for i in 0..100 {
                std::thread::sleep(Duration::from_millis(2));
                tx.try_send(ServerMsg::Notification {
                    method: format!("m{i}"),
                    params: serde_json::json!({ "i": i }),
                })
                .unwrap();
            }
            // The sender drops here, closing the channel.
        });
        let mut received: Vec<usize> = Vec::new();
        while received.len() < 100 {
            let batch = spin_block_on(async { next_batch(&rx).await });
            let Some(batch) = batch else { break }; // channel closed
            for msg in batch {
                match msg {
                    ServerMsg::Notification { params, .. } => {
                        received.push(params["i"].as_u64().unwrap() as usize);
                    }
                    _ => panic!("expected notification"),
                }
            }
        }
        sender.join().unwrap();
        assert_eq!(received, (0..100).collect::<Vec<_>>());
    }

    #[test]
    fn next_batch_returns_none_only_after_the_queue_drains() {
        let (tx, rx) = async_channel::unbounded::<ServerMsg>();
        for i in 0..3 {
            tx.try_send(ServerMsg::Notification {
                method: format!("m{i}"),
                params: serde_json::json!({}),
            })
            .unwrap();
        }
        drop(tx); // close the channel with three messages still queued
        // The queued messages still arrive first.
        let batch = spin_block_on(async { next_batch(&rx).await })
            .expect("queued messages must arrive before the close is felt");
        assert_eq!(batch.len(), 3);
        // Nothing left and the channel is closed: None.
        assert!(
            spin_block_on(async { next_batch(&rx).await })
                .is_none()
        );
    }

    #[test]
    fn parse_line_shapes() {
        // Frame shapes as sent by serve.rs / session_log.rs.
        let n = parse_line(
            r#"{"jsonrpc":"2.0","method":"session.status","params":{"sessionId":"s","status":"running"}}"#,
        )
        .expect("notification");
        match n {
            ServerMsg::Notification { method, params } => {
                assert_eq!(method, "session.status");
                assert_eq!(params["status"], "running");
            }
            _ => panic!("expected notification"),
        }

        let r = parse_line(r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#).expect("response");
        match r {
            ServerMsg::Response {
                id,
                result: Some(_),
                error: None,
            } => assert_eq!(id, 3),
            _ => panic!("expected result response"),
        }

        let e =
            parse_line(r#"{"jsonrpc":"2.0","id":4,"error":{"message":"bad route"}}"#)
                .expect("error response");
        match e {
            ServerMsg::Response {
                error: Some(msg), ..
            } => assert_eq!(msg, "bad route"),
            _ => panic!("expected error response"),
        }

        // A `method` with an `id` is a request the client must answer
        // (serve.rs sends approval/request this way).
        let q = parse_line(
            r#"{"jsonrpc":"2.0","id":7,"method":"approval/request","params":{"toolName":"write"}}"#,
        )
        .expect("request");
        match q {
            ServerMsg::Request {
                id,
                method,
                params,
            } => {
                assert_eq!(id, 7);
                assert_eq!(method, "approval/request");
                assert_eq!(params["toolName"], "write");
            }
            _ => panic!("expected request"),
        }

        assert!(parse_line("not json").is_none());
    }

    #[test]
    fn died_when_server_exits_at_once() {
        // A "server" that exits immediately must produce Died, not a hang.
        let mut client = Client::spawn_with("/bin/sh", &["-c", "exit 0"], &opts())
            .expect("spawn");
        let rx = client.events();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(ServerMsg::Died { .. }) => return, // success
                Ok(_) => continue,
                Err(async_channel::TryRecvError::Empty) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "no Died event within 5s"
                    );
                    thread::sleep(Duration::from_millis(20));
                }
                Err(async_channel::TryRecvError::Closed) => {
                    panic!("event channel closed without Died");
                }
            }
        }
    }

    #[test]
    fn initialize_round_trip_then_died() {
        // A fake server that answers the initialize line, then exits: the
        // client must deliver the response and the following Died.
        let script = concat!(
            "read _line; ",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}'",
        );
        let mut client =
            Client::spawn_with("/bin/sh", &["-c", script], &opts()).expect("spawn");
        let rx = client.events();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);

        let mut got_response = false;
        let mut got_died = false;
        while !(got_response && got_died) {
            assert!(
                std::time::Instant::now() < deadline,
                "stalled: response={got_response} died={got_died}"
            );
            match rx.try_recv() {
                Ok(ServerMsg::Response { id, result: Some(_), .. }) if id == client.init_id() => {
                    got_response = true;
                }
                Ok(ServerMsg::Died { .. }) => got_died = true,
                Ok(_) => {}
                Err(async_channel::TryRecvError::Empty) => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(async_channel::TryRecvError::Closed) => {
                    panic!("channel closed: response={got_response} died={got_died}");
                }
            }
        }
    }

    #[test]
    fn one_answer_per_request_reaches_the_server_once() {
        // A fake server that answers initialize, sends an approval request,
        // then records every line the client writes back. Answering twice
        // must put exactly one frame on the wire: the second answer sends
        // nothing (piece 10 step 3, "a second click sends nothing").
        let out = std::env::temp_dir().join(format!(
            "dsh-rs-client-answer-{}-{}.txt",
            std::process::id(),
            now_millis()
        ));
        let _ = std::fs::remove_file(&out);
        let out_arg = out.to_string_lossy().into_owned();
        let script = format!(
            "read _line; \
             printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"ok\":true}}}}'; \
             printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"approval/request\",\"params\":{{\"toolName\":\"write\"}}}}'; \
             read first; printf '%s\\n' \"$first\" > {out_arg}; \
             read second && printf '%s\\n' \"$second\" >> {out_arg}; \
             true"
        );
        let mut client =
            Client::spawn_with("/bin/sh", &["-c", &script], &opts()).expect("spawn");
        let rx = client.events();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);

        // Wait for the initialize answer, then the approval request.
        let mut got_request = false;
        while !got_request {
            assert!(
                std::time::Instant::now() < deadline,
                "no approval/request within 5s"
            );
            match rx.try_recv() {
                Ok(ServerMsg::Request {
                    id,
                    method,
                    params,
                }) => {
                    assert_eq!(id, 7);
                    assert_eq!(method, "approval/request");
                    assert_eq!(params["toolName"], "write");
                    got_request = true;
                }
                Ok(_) => {}
                Err(async_channel::TryRecvError::Empty) => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(async_channel::TryRecvError::Closed) => {
                    panic!("channel closed before the approval request");
                }
            }
        }

        // The first answer goes out; the second for the same id sends nothing.
        assert!(
            client.answer(7, "allowed-once"),
            "the first answer is sent"
        );
        assert!(!client.answer(7, "rejected"), "a second answer is refused");
        assert!(
            !client.answer(7, "allowed-turn"),
            "a third answer is refused"
        );

        // The recorded file must hold exactly one frame, with the right id
        // and outcome. Give the writer a moment, then check again after a
        // longer wait: a duplicate answer would land within that window.
        let read_lines = || {
            std::fs::read_to_string(&out)
                .map(|s| s.lines().map(str::to_string).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let mut lines = read_lines();
        while lines.is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the answer never reached the fake server"
            );
            thread::sleep(Duration::from_millis(20));
            lines = read_lines();
        }
        thread::sleep(Duration::from_millis(300));
        lines = read_lines();
        assert_eq!(lines.len(), 1, "exactly one frame on the wire: {lines:?}");
        let frame: Value = serde_json::from_str(&lines[0]).expect("valid JSON");
        assert_eq!(frame["id"], json!(7), "the answer carries the request id");
        assert_eq!(frame["result"]["outcome"], "allowed-once");

        let _ = std::fs::remove_file(&out);
        // Dropping the client closes stdin; the fake server then exits.
    }
}
