//! Subprocess client for `dsh-rs serve`: NDJSON JSON-RPC 2.0 over stdio.
//!
//! Three threads per server process:
//! - **writer**: owns the child and its stdin; sends `initialize` at spawn,
//!   then requests queued by the UI (`session/prompt`, `session/interrupt`).
//!   On `Shutdown` (or a write error) it drops stdin, waits up to 3s, kills.
//! - **reader**: stdout lines -> [`ServerMsg`] on the event channel; the
//!   first EOF sends [`ServerMsg::Died`] (the UI must never close silently).
//! - **stderr**: drains the server's stderr into a log file
//!   (`~/.local/state/dsh-app/serve.log`) and a ring buffer the UI shows in
//!   the death banner. Without this reader a chatty server could fill the
//!   pipe buffer and block.
//!
//! The UI owns a [`Client`] and drains [`Client::events`] from a GPUI task
//! (std mpsc `Receiver` is `Send + 'static`, so the pump task owns it).

use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    /// stdout reached EOF: the server process is gone (or its pipe closed).
    Died { reason: String },
}

/// Commands from the UI to the writer thread.
enum Cmd {
    Prompt { id: i64, text: String },
    Interrupt { id: i64 },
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
    events_rx: Option<Receiver<ServerMsg>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    init_id: i64,
    next_id: AtomicI64,
}

/// Keep this many stderr lines for the death banner.
const STDERR_RING: usize = 120;

impl Client {
    /// Spawn `program serve` with the given options.
    pub fn spawn(program: &str, opts: &ClientOpts) -> std::io::Result<Self> {
        Self::spawn_with(program, &["serve"], opts)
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

        let session_id = format!("app-{}", now_millis());
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        // Request ids: 1 is initialize; prompts and interrupts follow.
        let init_id: i64 = 1;
        let next_id = AtomicI64::new(2);

        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (ev_tx, ev_rx) = mpsc::channel::<ServerMsg>();

        spawn_writer(cmd_rx, child, stdin, opts.clone(), session_id.clone(), init_id);
        spawn_reader(stdout, ev_tx);
        spawn_stderr(stderr, stderr_tail.clone());

        Ok(Self {
            cmd_tx,
            events_rx: Some(ev_rx),
            stderr_tail,
            init_id,
            next_id,
        })
    }

    /// Take the event receiver for the UI's pump task (once per client).
    pub fn events(&mut self) -> Receiver<ServerMsg> {
        self.events_rx
            .take()
            .expect("Client::events called twice")
    }

    /// The id the client's `initialize` request used.
    pub fn init_id(&self) -> i64 {
        self.init_id
    }

    /// Queue a prompt; returns the request id (matched on the response).
    pub fn prompt(&self, text: &str) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let _ = self
            .cmd_tx
            .send(Cmd::Prompt { id, text: text.to_string() });
        id
    }

    /// Queue an interrupt; returns the request id.
    pub fn interrupt(&self) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(Cmd::Interrupt { id });
        id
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

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn spawn_writer(
    cmd_rx: Receiver<Cmd>,
    child: Child,
    mut stdin: std::process::ChildStdin,
    opts: ClientOpts,
    session_id: String,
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
                "approvalRequests": false,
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
                Cmd::Prompt { id, text } => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/prompt",
                    "params": {
                        "sessionId": session_id,
                        "contentBlocks": [ { "type": "text", "text": text } ],
                    }
                }),
                Cmd::Interrupt { id } => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/interrupt",
                    "params": { "sessionId": session_id },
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

fn spawn_reader(stdout: std::process::ChildStdout, ev_tx: Sender<ServerMsg>) {
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            // Unparseable line: the server should not send any; skip.
            if let Some(msg) = parse_line(&line) {
                if ev_tx.send(msg).is_err() {
                    return; // UI gone
                }
            }
        }
        let _ = ev_tx.send(ServerMsg::Died {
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
/// `id` plus `result` or `error`. Pure, so tests can feed recorded frames.
pub fn parse_line(line: &str) -> Option<ServerMsg> {
    let v: Value = serde_json::from_str(line).ok()?;
    if let Some(method) = v.get("method").and_then(Value::as_str) {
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
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(ServerMsg::Died { .. }) => return, // success
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "no Died event within 5s"
                    );
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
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
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                panic!("stalled: response={got_response} died={got_died}");
            }
            match rx.recv_timeout(remaining.min(Duration::from_millis(200))) {
                Ok(ServerMsg::Response { id, result: Some(_), .. }) if id == client.init_id() => {
                    got_response = true;
                }
                Ok(ServerMsg::Died { .. }) => got_died = true,
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("channel closed: response={got_response} died={got_died}");
                }
            }
        }
    }
}
