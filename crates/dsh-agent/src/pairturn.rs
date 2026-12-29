//! pairturn — a two-agent turn of a session: the session's goal runs as a
//! pair, the two agents spawned from `bin` in `cwd` over the JSON wire of
//! `dsh-pair`, whose Out frames are mirrored here as [`PairLine`] with
//! owned strings, until the run ends with [`PairOutcome`]. `stop` is the
//! session's interrupt flag: when it is set, the turn ends aborted. The
//! approval asks of the pair go to `on_approval`, which answers them with
//! the JSON of the answer, or None when there is no answerer (the ask
//! fails closed).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// One pair turn: the agent binary, the working directory, the goal, and
/// the interrupt flag shared with the session.
pub struct PairRun {
    pub bin: std::path::PathBuf,
    pub cwd: std::path::PathBuf,
    pub goal: String,
    pub stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// How the pair turn ended: whether it is ok, its final text, and whether
/// it was aborted (the interrupt flag was set).
pub struct PairOutcome {
    pub ok: bool,
    pub text: String,
    pub aborted: bool,
}

/// One line of the pair wire as it reaches the turn: the mirror of the
/// wire's Out frames, with owned strings.
pub enum PairLine {
    /// The plan: the plan JSON itself.
    Plan(serde_json::Value),
    /// One step line: the agent (`"A"` or `"B"`), the task id, its title,
    /// the word of the step and whether it started.
    Step {
        agent: String,
        task: usize,
        title: String,
        step: String,
        started: bool,
    },
    /// One frame of an agent, verbatim: the agent, the task it is about
    /// (null while planning), and the frame JSON.
    Frame {
        agent: String,
        task: Option<usize>,
        frame: serde_json::Value,
    },
    /// The end of the run: whether it is ok, and the final text.
    Final { ok: bool, text: String },
}

/// How long the turn waits for one wire event before it checks the
/// interrupt flag again: the same 50 ms slice the rest of dsh polls on.
const POLL_SLICE: Duration = Duration::from_millis(50);

/// How long the abort waits for the final line after the SIGTERM, before
/// the SIGKILL to the group.
const ABORT_WAIT: Duration = Duration::from_secs(5);

/// How many stderr lines the tail keeps for the fault text.
const TAIL_LINES: usize = 20;

/// What one read of the child's stdout delivers to the turn: a parsed
/// wire line to report, the final line that ends the turn, or the close
/// of the stream.
enum Event {
    /// One wire line, already mirrored as a [`PairLine`].
    Line(PairLine),
    /// The final line: the turn remembers it and stops reporting.
    Final { ok: bool, text: String },
    /// The child's stdout closed.
    Eof,
}

/// One parsed wire frame, as the pump reads it from stdout before it is
/// mirrored: the `kind` of the object picks the frame.
enum Wire {
    Plan(Value),
    Step {
        agent: String,
        task: usize,
        title: String,
        step: String,
        started: bool,
    },
    Frame {
        agent: String,
        task: Option<usize>,
        frame: Value,
    },
    Final {
        ok: bool,
        text: String,
    },
}

/// Reads one line of stdout as one wire frame. The plan is the `plan`
/// field when the line carries it in one, else the line without its
/// `kind`. A line that is blank, not an object, of an unknown kind, or of
/// the wrong shape is None: the pump skips it and reports only whole
/// frames.
fn parse_wire_line(text: &str) -> Option<Wire> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(text) else {
        return None;
    };
    let kind = obj.get("kind").and_then(Value::as_str)?;
    match kind {
        "plan" => {
            let plan = obj.get("plan").cloned().unwrap_or_else(|| {
                let mut whole = Value::Object(obj.clone());
                if let Some(map) = whole.as_object_mut() {
                    map.remove("kind");
                }
                whole
            });
            Some(Wire::Plan(plan))
        }
        "step" => Some(Wire::Step {
            agent: field_str(&obj, "agent").ok()?,
            task: field_usize(&obj, "task").ok()?,
            title: field_str(&obj, "title").ok()?,
            step: field_str(&obj, "step").ok()?,
            started: field_bool(&obj, "started").ok()?,
        }),
        "frame" => {
            let task = match obj.get("task") {
                None | Some(Value::Null) => None,
                Some(_) => Some(field_usize(&obj, "task").ok()?),
            };
            Some(Wire::Frame {
                agent: field_str(&obj, "agent").ok()?,
                task,
                frame: obj.get("frame").cloned()?,
            })
        }
        "final" => Some(Wire::Final {
            ok: field_bool(&obj, "ok").ok()?,
            text: field_str(&obj, "text").ok()?,
        }),
        _ => None,
    }
}

/// One string field of a wire object: None when missing or not a string.
fn field_str(obj: &serde_json::Map<String, Value>, name: &str) -> Result<String, String> {
    obj.get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("the {name} field is missing or not a string"))
}

/// One number field as usize: None when missing or not a number.
fn field_usize(obj: &serde_json::Map<String, Value>, name: &str) -> Result<usize, String> {
    obj.get(name)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| format!("the {name} field is missing or not a number"))
}

/// One bool field: None when missing or not a bool.
fn field_bool(obj: &serde_json::Map<String, Value>, name: &str) -> Result<bool, String> {
    obj.get(name)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("the {name} field is missing or not a bool"))
}

/// The reader of the child's stdout: one line at a time, each parsed wire
/// line mirrored and sent; after the final line the rest is drained and
/// dropped; the close of the stream sends [`Event::Eof`].
fn spawn_out_reader(
    stdout: std::process::ChildStdout,
    tx: mpsc::Sender<Event>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut ended = false;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if ended {
                        continue;
                    }
                    match parse_wire_line(&line) {
                        Some(Wire::Final { ok, text }) => {
                            ended = true;
                            let _ = tx.send(Event::Final { ok, text });
                        }
                        Some(Wire::Plan(plan)) => {
                            let _ = tx.send(Event::Line(PairLine::Plan(plan)));
                        }
                        Some(Wire::Step {
                            agent,
                            task,
                            title,
                            step,
                            started,
                        }) => {
                            let _ = tx.send(Event::Line(PairLine::Step {
                                agent,
                                task,
                                title,
                                step,
                                started,
                            }));
                        }
                        Some(Wire::Frame { agent, task, frame }) => {
                            let _ = tx.send(Event::Line(PairLine::Frame {
                                agent,
                                task,
                                frame,
                            }));
                        }
                        None => {}
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(Event::Eof);
    })
}

/// The reader of the child's stderr: the last [`TAIL_LINES`] lines, the
/// tail a fault text carries when the turn ends without a final line.
fn spawn_err_tail(
    stderr: std::process::ChildStderr,
    tail: Arc<Mutex<VecDeque<String>>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let mut guard = tail.lock().unwrap_or_else(|p| p.into_inner());
                    if guard.len() >= TAIL_LINES {
                        guard.pop_front();
                    }
                    guard.push_back(line.trim_end_matches(['\n', '\r']).to_string());
                }
                Err(_) => break,
            }
        }
    })
}

/// Sends one signal to the child's process group (the `kill` command, as
/// the rest of dsh kills a group): `-{pid}` is the group, the child leads
/// it. A failed kill is ignored: the group may be gone already.
fn signal_group(pid: u32, signal: &str) {
    let _ = Command::new("kill")
        .args([signal, "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// The tail as it stands: the last lines of stderr, oldest first.
fn tail_snapshot(tail: &Mutex<VecDeque<String>>) -> Vec<String> {
    tail.lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .cloned()
        .collect()
}

/// The fault when the child ends without a final line: the last lines of
/// its stderr, the only trace it left.
fn no_final(tail: Vec<String>) -> String {
    let detail = if tail.is_empty() {
        String::from("(nothing on stderr)")
    } else {
        tail.join("\n")
    };
    format!("the pair ended without a final line; its stderr ends with:\n{detail}")
}

/// The abort of [`run_pair_turn`]: SIGTERM to the group, up to
/// [`ABORT_WAIT`] for the final line, then SIGKILL to the group. Ok
/// carries the final text when one arrived (aborted true); Err carries
/// the stderr tail when none did. The two readers are joined at the end:
/// after the SIGKILL the pipes are closed and they end.
fn abort_turn(
    pid: u32,
    child: &mut Child,
    rx: &mpsc::Receiver<Event>,
    tail: &Mutex<VecDeque<String>>,
    out_reader: thread::JoinHandle<()>,
    err_reader: thread::JoinHandle<()>,
) -> Result<PairOutcome, String> {
    signal_group(pid, "-TERM");
    let deadline = Instant::now() + ABORT_WAIT;
    let mut final_line = None;
    while Instant::now() < deadline {
        match rx.recv_timeout(POLL_SLICE) {
            Ok(Event::Final { ok, text }) => {
                final_line = Some((ok, text));
                break;
            }
            Ok(Event::Eof) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Event::Line(_)) | Err(RecvTimeoutError::Timeout) => {}
        }
    }
    signal_group(pid, "-KILL");
    drop(child.stdin.take());
    let _ = child.wait();
    let _ = out_reader.join();
    let _ = err_reader.join();
    match final_line {
        Some((ok, text)) => Ok(PairOutcome {
            ok,
            text,
            aborted: true,
        }),
        None => Err(no_final(tail_snapshot(tail))),
    }
}

/// Runs the pair turn of `run`: spawns the two agents and relays every
/// wire line to `on_line`; each approval ask goes to `on_approval` with
/// its JSON and the agent it comes from, and Some(JSON) is the answer sent
/// back (None leaves the ask unanswered, and it fails closed). Ok carries
/// how the turn ended; Err names the fault.
pub fn run_pair_turn(
    run: &PairRun,
    on_line: &mut dyn FnMut(PairLine),
    on_approval: &mut dyn FnMut(&serde_json::Value, &str) -> Option<serde_json::Value>,
) -> Result<PairOutcome, String> {
    // The pair binary beside the running program.
    let exe = std::env::current_exe()
        .map_err(|e| format!("dsh-pair: the running program is unknown: {e}"))?;
    let bin = exe
        .parent()
        .map(|dir| dir.join("dsh-pair"))
        .ok_or_else(|| format!("dsh-pair: {} has no folder", exe.display()))?;
    if !bin.is_file() {
        return Err(format!(
            "dsh-pair is not beside the running program: {}",
            bin.display()
        ));
    }

    // The child: `dsh-pair go --repo <cwd> <goal>` in its own process
    // group, the three pipes through, the turn reading them.
    let mut child = Command::new(&bin)
        .arg("go")
        .arg("--repo")
        .arg(&run.cwd)
        .arg(&run.goal)
        .current_dir(&run.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("cannot spawn {}: {e}", bin.display()))?;
    let pid = child.id();

    let (tx, rx) = mpsc::channel();
    let stdout = child.stdout.take().expect("stdout was piped above");
    let out_reader = spawn_out_reader(stdout, tx);
    let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let stderr = child.stderr.take().expect("stderr was piped above");
    let err_reader = spawn_err_tail(stderr, Arc::clone(&tail));

    // The turn: one event at a time, the interrupt flag checked between
    // events. The final line ends it; the close of stdout without one is
    // the fault with the stderr tail; the flag set is the abort.
    let final_line = loop {
        if run.stop.load(Ordering::SeqCst) {
            return abort_turn(pid, &mut child, &rx, &tail, out_reader, err_reader);
        }
        match rx.recv_timeout(POLL_SLICE) {
            Ok(Event::Line(line)) => {
                // The line is reported first; the approval ask of a frame
                // then goes to on_approval: some result is written back to
                // the child's stdin, none leaves the ask unanswered and it
                // fails closed.
                let ask = match &line {
                    PairLine::Frame { agent, frame, .. }
                        if frame.get("method").and_then(Value::as_str)
                            == Some("approval/request") =>
                    {
                        Some((agent.clone(), frame.clone()))
                    }
                    _ => None,
                };
                on_line(line);
                if let Some((agent, frame)) = ask
                    && let Some(answer) = on_approval(&frame, &agent)
                {
                    let reply = json!({
                        "kind": "approval",
                        "agent": agent,
                        "id": frame.get("id").cloned().unwrap_or(Value::Null),
                        "outcome": answer.get("outcome").cloned().unwrap_or(Value::Null),
                    });
                    if let Some(stdin) = child.stdin.as_mut() {
                        let _ = writeln!(stdin, "{reply}");
                        let _ = stdin.flush();
                    }
                }
            }
            Ok(Event::Final { ok, text }) => break (ok, text),
            Ok(Event::Eof) | Err(RecvTimeoutError::Disconnected) => {
                drop(child.stdin.take());
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                return Err(no_final(tail_snapshot(&tail)));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    };

    // The final line arrived: the child ends the run and exits; drop our
    // end of its stdin, wait for it, and join the two readers.
    drop(child.stdin.take());
    let _ = child.wait();
    let _ = out_reader.join();
    let _ = err_reader.join();
    let (ok, text) = final_line;
    Ok(PairOutcome {
        ok,
        text,
        aborted: false,
    })
}