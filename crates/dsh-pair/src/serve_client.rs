//! serve_client — one step through `dsh-rs serve`: the server (`bin`) is
//! spawned with the working directory, the model URL and the session root
//! of [`ServeStep`], the task goes to it as the prompt, and its frames are
//! relayed to `on_frame` and its approval requests to `on_approval` until
//! the turn ends. The text the step ends with is the Ok; an Err names the
//! fault (a spawn failure, a non-zero exit, the limit, the cut, a broken
//! wire).

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The provider and the model `initialize` carries: the same two the driver
/// and the probe use against the live endpoint.
const PROVIDER: &str = "basalt-local";
const MODEL: &str = "qwen4-35b-a3b-nvfp4";

/// The session id of the step's one prompt.
const SESSION_ID: &str = "dsh-pair";

/// How the step uses the serve session: [`SessionUse::New`] sends the prompt
/// under an id that opens a new session; [`SessionUse::Resume`] sends
/// `session/resume` for the id first — reopening the session its log
/// carries — and then the prompt under the same id.
pub enum SessionUse {
    New(String),
    Resume(String),
}

/// One step through `dsh-rs serve`: the binary, the working directory, the
/// model URL, the session root, and the time limit of the step (None waits
/// with no time bound), as [`crate::step::agent_step`] takes its limit.
pub struct ServeStep {
    pub bin: std::path::PathBuf,
    pub cwd: std::path::PathBuf,
    pub url: String,
    pub sessions_dir: std::path::PathBuf,
    pub limit: Option<std::time::Duration>,
    /// The protected folder (the original repo of a two-agent run): when
    /// set, the serve child carries `--protect DIR`, and the agent's
    /// escalated calls that point into it are refused before the guard
    /// judge. `None` changes nothing.
    pub protected: Option<std::path::PathBuf>,
    /// The finish nudge (None sends none): once the step has run for
    /// `after`, or the context "total" has grown by `tokens`, one steer
    /// goes to the child — never before the prompt was sent.
    pub nudge: Option<Nudge>,
    /// The cut (None changes nothing): when the flag becomes true, the
    /// step ends its child at once, in the same way as the limit does, and
    /// returns an Err that starts with `cut: `.
    pub stop: Option<Arc<AtomicBool>>,
}

/// The finish nudge of a step: once the step has run for `after`, or the
/// "total" of a `context/parts` event has grown by `tokens` since the first
/// one of this step, one `session/steer` carries `text` to the child.
#[derive(Clone)]
pub struct Nudge {
    pub after: Duration,
    pub tokens: u64,
    pub text: String,
}

/// Runs one step on a new session: sends `task` as the prompt of the
/// session and relays every frame to `on_frame` (the agent, the task it is
/// about — null while planning — and the frame JSON) and every approval
/// request to `on_approval`, whose answer is the JSON sent back. Ok carries
/// the text the step ends with; Err names the fault.
pub fn serve_step(
    step: &ServeStep,
    task: &str,
    on_frame: &dyn Fn(&str, Option<usize>, &serde_json::Value),
    on_approval: &dyn Fn(&serde_json::Value) -> serde_json::Value,
) -> Result<String, String> {
    serve_step_in(
        step,
        &SessionUse::New(SESSION_ID.to_string()),
        task,
        on_frame,
        on_approval,
    )
}

/// Runs one step in the session `session` names: a [`SessionUse::New`] id
/// takes the prompt and opens the session; a [`SessionUse::Resume`] id first
/// goes as `session/resume` — the step waits for its answer, and an error
/// answer ends the step with an Err that starts with `resume: ` — and then
/// the prompt goes under the same id. The rest is as [`serve_step`]: the
/// frames relay to `on_frame`, the approval requests to `on_approval`, Ok
/// carries the text the step ends with, Err names the fault.
pub fn serve_step_in(
    step: &ServeStep,
    session: &SessionUse,
    task: &str,
    on_frame: &dyn Fn(&str, Option<usize>, &serde_json::Value),
    on_approval: &dyn Fn(&serde_json::Value) -> serde_json::Value,
) -> Result<String, String> {
    let session_id = match session {
        SessionUse::New(id) | SessionUse::Resume(id) => id.as_str(),
    };
    let resume = matches!(session, SessionUse::Resume(_));
    let mut command = Command::new("setpriv");
    command
        .arg("--pdeathsig")
        .arg("KILL")
        .arg("--")
        .arg(&step.bin)
        .arg("serve")
        .arg("--cwd")
        .arg(&step.cwd)
        .arg("--effort")
        .arg("high")
        .arg("--base-url")
        .arg(&step.url)
        .arg("--sessions-dir")
        .arg(&step.sessions_dir)
        .arg("--max-steps")
        .arg("1000");
    // The protected folder rides the child only when the step carries one.
    if let Some(protected) = &step.protected {
        command.arg("--protect").arg(protected);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| {
            format!(
                "cannot spawn setpriv --pdeathsig KILL -- {}: {e}",
                step.bin.display()
            )
        })?;
    let pid = child.id();
    let mut stdin = child.stdin.take().expect("stdin was piped above");
    let child_stdout = child.stdout.take().expect("stdout was piped above");
    let child_stderr = child.stderr.take().expect("stderr was piped above");
    // The two pipes are read in their own threads while the process runs, so
    // a long output never blocks it; the stdout lines go to the main loop
    // through a channel, which keeps the arrival order and the relay on this
    // thread (the callbacks are not `Send`).
    let (line_tx, line_rx) = mpsc::channel::<Option<Vec<u8>>>();
    let out = thread::spawn(move || {
        let mut reader = BufReader::new(child_stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => {
                    let _ = line_tx.send(None);
                    return;
                }
                Ok(_) => {
                    if line_tx.send(Some(line.clone())).is_err() {
                        return;
                    }
                }
                Err(_) => {
                    let _ = line_tx.send(None);
                    return;
                }
            }
        }
    });
    let err = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut reader = BufReader::new(child_stderr);
        let _ = reader.read_to_end(&mut buf);
        buf
    });

    // The route: `initialize` with the folder, the effort, the deltas and
    // the approval requests on; the resume (when the session is resumed) or
    // the prompt goes once its answer arrives.
    if let Err(e) = write_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "cwd": step.cwd.to_string_lossy(),
                "provider": PROVIDER,
                "model": MODEL,
                "reasoningEffort": "high",
                "deltas": true,
                "approvalRequests": true,
            },
        }),
    ) {
        return Err(format!("cannot send initialize to the serve child: {e}"));
    }

    // Wait for the turn, with or without the limit: the frames of the child
    // arrive through the channel, the limit and the exit are polled every
    // 5 ms, as [`crate::step::agent_step`] polls them.
    let start = Instant::now();
    let mut past_limit = false;
    let mut past_stop = false;
    let mut exited: Option<ExitStatus> = None;
    let mut fault: Option<String> = None;
    let mut done = false;
    let mut turn_end: Option<String> = None;
    let mut last_assistant: Option<String> = None;
    // The nudge state: the prompt has gone, the steer was sent once, and
    // the "total" of the first `context/parts` event is the base the grown
    // total is measured from.
    let mut prompt_sent = false;
    let mut nudged = false;
    let mut first_total: Option<u64> = None;
    let mut grown = 0u64;
    'wait: loop {
        if let Some(limit) = step.limit
            && start.elapsed() >= limit
        {
            past_limit = true;
            break;
        }
        // The cut: the step ends at once, in the same way as the limit.
        if let Some(stop) = &step.stop
            && stop.load(Ordering::SeqCst)
        {
            past_stop = true;
            break;
        }
        // The nudge of the step, once per step and never before the prompt
        // went: [`nudge_due`] decides on the time run and the grown total.
        if !nudged
            && prompt_sent
            && let Some(nudge) = &step.nudge
            && nudge_due(nudge, start.elapsed(), grown)
        {
            nudged = true;
            if let Err(e) = write_line(
                &mut stdin,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "session/steer",
                    "params": {
                        "sessionId": session_id,
                        "contentBlocks": [{"type": "text", "text": nudge.text}],
                    },
                }),
            ) {
                fault = Some(format!("cannot send session/steer: {e}"));
                break;
            }
            eprintln!("nudged the serve child: {}", nudge.text);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                exited = Some(status);
                break;
            }
            Ok(None) => {}
            Err(e) => {
                fault = Some(format!("cannot wait for the serve child: {e}"));
                break;
            }
        }
        let line = match line_rx.recv_timeout(Duration::from_millis(5)) {
            Ok(Some(line)) => line,
            // EOF: the child closed its stdout; keep polling its exit.
            Ok(None) | Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                continue;
            }
        };
        let text = String::from_utf8_lossy(&line);
        let frame: Value = match serde_json::from_str(text.trim()) {
            Ok(frame) => frame,
            Err(_) => {
                fault = Some(format!("a frame of the serve child is not JSON: {}", text.trim()));
                break;
            }
        };
        // Every frame goes to the relay first, in arrival order.
        on_frame("", None, &frame);
        let method = frame.get("method").and_then(Value::as_str).unwrap_or("");
        let id = frame.get("id");
        if method == "approval/request" {
            // The answer of the callback is the JSON-RPC result of the
            // frame's id.
            let answer = on_approval(&frame);
            let reply = json!({
                "jsonrpc": "2.0",
                "id": id.cloned().unwrap_or(Value::Null),
                "result": answer,
            });
            if let Err(e) = write_line(&mut stdin, &reply) {
                fault = Some(format!("cannot answer the approval request: {e}"));
                break;
            }
            continue;
        }
        if method.is_empty() && id == Some(&json!(1)) {
            // The answer of `initialize`: its fault ends the step; its
            // receipt lets the resume or the prompt go.
            if let Some(error) = frame.get("error") {
                fault = Some(format!(
                    "initialize failed: {}",
                    error.get("message").and_then(Value::as_str).unwrap_or("unknown")
                ));
                break;
            }
            if resume {
                // A resumed step reopens the session first: the resume goes
                // as id 2 and its answer decides the prompt.
                if let Err(e) = write_line(
                    &mut stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "session/resume",
                        "params": {"sessionId": session_id},
                    }),
                ) {
                    fault = Some(format!("cannot send session/resume: {e}"));
                    break;
                }
            } else {
                if let Err(e) = write_line(
                    &mut stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "session/prompt",
                        "params": {
                            "sessionId": session_id,
                            "contentBlocks": [{"type": "text", "text": task}],
                        },
                    }),
                ) {
                    fault = Some(format!("cannot send session/prompt: {e}"));
                    break;
                }
                prompt_sent = true;
            }
            continue;
        }
        if method.is_empty() && id == Some(&json!(2)) {
            if resume {
                // The answer of `session/resume`: an error ends the step
                // with `resume: `; its result lets the prompt go under the
                // same session id.
                if let Some(error) = frame.get("error") {
                    fault = Some(format!(
                        "resume: {}",
                        error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                    ));
                    break;
                }
                if let Err(e) = write_line(
                    &mut stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "session/prompt",
                        "params": {
                            "sessionId": session_id,
                            "contentBlocks": [{"type": "text", "text": task}],
                        },
                    }),
                ) {
                    fault = Some(format!("cannot send session/prompt: {e}"));
                    break;
                }
                prompt_sent = true;
            }
            // Otherwise it is the receipt of `session/prompt`: it arrives
            // before the turn runs and does not end the step.
            continue;
        }
        // The receipt of the resumed prompt (id 3) likewise does not end the
        // step.
        if method.is_empty() && resume && id == Some(&json!(3)) {
            continue;
        }
        // The answer of the nudge (id 4), an error alike, never ends the
        // step.
        if method.is_empty() && id == Some(&json!(4)) {
            continue;
        }
        if method == "session.event" {
            let Some(event) = frame
                .get("params")
                .and_then(|p| p.get("event"))
            else {
                continue;
            };
            match event.get("type").and_then(Value::as_str) {
                Some("turn/end") => {
                    let reason = event.get("data").and_then(|d| d.get("reason"));
                    let kind = reason
                        .and_then(|r| r.get("kind"))
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    if kind == "completed" {
                        done = true;
                        break 'wait;
                    }
                    let why = if kind == "error" {
                        reason
                            .and_then(|r| r.get("error"))
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    } else {
                        ""
                    };
                    turn_end = Some(if kind == "error" && !why.is_empty() {
                        format!("the turn ended in error: {why}")
                    } else {
                        format!("the turn ended: {kind}")
                    });
                    break 'wait;
                }
                Some("assistant/message") => {
                    // The text of the message: its text blocks, in order.
                    let texts: Vec<String> = event
                        .get("data")
                        .and_then(|d| d.get("message"))
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_array)
                        .map(|blocks| {
                            blocks
                                .iter()
                                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                                .filter_map(|b| b.get("text").and_then(Value::as_str))
                                .map(String::from)
                                .collect()
                        })
                        .unwrap_or_default();
                    if !texts.is_empty() {
                        last_assistant = Some(texts.join("\n"));
                    }
                }
                Some("context/parts") => {
                    // The "total" of the event: the first one of the step is
                    // the base the grown total is measured from.
                    if let Some(total) =
                        event.get("data").and_then(|d| d.get("total")).and_then(Value::as_u64)
                    {
                        let base = *first_total.get_or_insert(total);
                        grown = total.saturating_sub(base);
                    }
                }
                _ => {}
            }
        }
    }

    // Kill the whole group with `kill -KILL -- -<pid>`, after every exit and
    // before joining the readers, as [`crate::step::agent_step`] does; on
    // the limit the kill takes the step itself, and on a completed turn it
    // ends the process.
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.wait();
    let _ = out.join();
    let stderr = err.join().expect("the stderr reader thread died");
    // The frames the channel still holds after the kill: forward them too,
    // in arrival order.
    while let Ok(Some(line)) = line_rx.try_recv() {
        let text = String::from_utf8_lossy(&line);
        if let Ok(frame) = serde_json::from_str::<Value>(text.trim()) {
            on_frame("", None, &frame);
        }
    }
    let stderr = String::from_utf8_lossy(&stderr).into_owned();

    if let Some(fault) = fault {
        return Err(fault);
    }
    if past_limit {
        return Err("the step passed its limit".to_string());
    }
    if past_stop {
        return Err("cut: the step was cut".to_string());
    }
    if let Some(why) = turn_end {
        return Err(why);
    }
    if done {
        return Ok(last_assistant.unwrap_or_default());
    }
    let status = exited.expect("the loop ends only on a fault, the limit or an exit");
    match status.code() {
        Some(0) => Err("the serve child exited without a completed turn".to_string()),
        Some(code) => Err(format!(
            "the serve child exited with code {code}: {}",
            last(&stderr, 400)
        )),
        None => Err(format!(
            "the serve child died from signal {}: {}",
            status.signal().unwrap_or(0),
            last(&stderr, 400)
        )),
    }
}

/// The nudge decision: true when the step has run for `after` or the
/// context "total" has grown by `tokens` — either one sends the steer.
pub fn nudge_due(nudge: &Nudge, elapsed: Duration, grown: u64) -> bool {
    elapsed >= nudge.after || grown >= nudge.tokens
}

/// Writes one frame as one line to the child's stdin.
fn write_line(stdin: &mut impl Write, frame: &Value) -> Result<(), String> {
    let line = serde_json::to_string(frame).map_err(|e| e.to_string())?;
    stdin
        .write_all(line.as_bytes())
        .and_then(|_| stdin.write_all(b"\n"))
        .and_then(|_| stdin.flush())
        .map_err(|e| e.to_string())
}

/// The last `n` characters of `text`.
fn last(text: &str, n: usize) -> String {
    let chars = text.chars().count();
    if chars <= n {
        text.to_string()
    } else {
        text.chars().skip(chars - n).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nudge_due_fires_on_the_time_or_the_growth() {
        let nudge = Nudge {
            after: Duration::from_secs(30),
            tokens: 1000,
            text: "finish the step".to_string(),
        };
        // Neither the time nor the growth has come: no nudge.
        assert!(!nudge_due(&nudge, Duration::from_secs(29), 999));
        // The time alone fires it.
        assert!(nudge_due(&nudge, Duration::from_secs(30), 0));
        // The growth alone fires it.
        assert!(nudge_due(&nudge, Duration::from_secs(0), 1000));
    }
}