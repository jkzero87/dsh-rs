//! The pairturn pump against a fake `dsh-pair`, never a real engine: the
//! whole wire in order with the final line as the outcome, the approval ask
//! relayed and answered back with the right agent and id, the stop flag
//! ending the run aborted with the final line, and the two faults (a missing
//! binary, a child ending without a final line) as an Err carrying the last
//! stderr lines.
//!
//! The pump runs the fake through a wrapper script of the test's own
//! temporary folder: the wrapper sets the fake's environment variables and
//! execs the fake script, so no test ever calls std::env::set_var — the
//! tests run at the same time.

use dsh_agent::pairturn::{PairLine, PairRun, run_pair_turn};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// The fake dsh-pair script, beside this test file.
fn fake() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_dsh_pair.sh"))
}

/// A temp folder, removed when the test ends.
struct Temp {
    root: PathBuf,
}

impl Temp {
    fn new(name: &str) -> Temp {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "dsh-agent-pairturn-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Temp { root }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The wrapper the pump runs in place of dsh-pair: it exports the fake's
/// environment variables and execs the fake script with the same arguments.
fn wrapper(t: &Temp, envs: &[&str]) -> PathBuf {
    let path = t.root.join("fake_pair.sh");
    let mut text = String::from("#!/bin/sh\n");
    for line in envs {
        text.push_str("export ");
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&format!("exec {} \"$@\"\n", fake().display()));
    fs::write(&path, text).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    // This machine keeps a just-written file briefly busy, so the exec right
    // after the write races it (ETXTBSY): the wrapper is exec'd once here,
    // retrying while it is busy, so the pump's exec cannot race the write.
    // With no argument the fake exits at once with its usage, so the trial
    // has no side effect in any mode.
    for _ in 0..100 {
        match std::process::Command::new(&path).output() {
            Ok(_) => break,
            Err(e) if e.raw_os_error() == Some(26) => continue,
            Err(e) => panic!("the wrapper will not run: {e}"),
        }
    }
    path
}

/// One line of the turn as text, for the failure messages (PairLine has no
/// Debug of its own).
fn describe(line: &PairLine) -> String {
    match line {
        PairLine::Plan(v) => format!("plan {v}"),
        PairLine::Step {
            agent,
            task,
            title,
            step,
            started,
        } => format!("step {agent} {task} {title} {step} started={started}"),
        PairLine::Frame { agent, task, frame } => {
            format!("frame {agent} {task:?} {frame}")
        }
        PairLine::Final { ok, text } => format!("final ok={ok} {text}"),
    }
}

/// The fields of a step line, or a panic naming the line that arrived.
fn step_fields(line: &PairLine) -> (String, usize, String, String, bool) {
    match line {
        PairLine::Step {
            agent,
            task,
            title,
            step,
            started,
        } => (agent.clone(), *task, title.clone(), step.clone(), *started),
        other => panic!("expected a step line, got {}", describe(other)),
    }
}

/// The fields of a frame line, or a panic naming the line that arrived.
fn frame_fields(line: &PairLine) -> (String, Option<usize>, &Value) {
    match line {
        PairLine::Frame { agent, task, frame } => (agent.clone(), *task, frame),
        other => panic!("expected a frame line, got {}", describe(other)),
    }
}

/// The request: "a whole wire is reported through on_line in order and the
/// final line becomes the outcome". The fake's wire mode prints the plan,
/// the two agent blocks (step, three frames, step) and the final line: all
/// twelve lines must arrive in that order, and the outcome must carry the
/// final line.
#[test]
fn the_whole_wire_is_reported_in_order_and_the_final_line_is_the_outcome() {
    let t = Temp::new("wire");
    let bin = wrapper(&t, &["FAKE_PAIR_MODE=wire"]);
    let run = PairRun {
        bin,
        cwd: t.root.clone(),
        goal: "ship it".to_string(),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let mut lines: Vec<PairLine> = Vec::new();
    let outcome = run_pair_turn(&run, &mut |line| lines.push(line), &mut |_, _| None)
        .expect("the wire ends with the final line");
    assert_eq!(lines.len(), 12, "the whole wire must arrive: {}", lines.len());
    // The plan first: the plan JSON itself.
    match &lines[0] {
        PairLine::Plan(plan) => {
            assert_eq!(plan["goal"], json!("ship it"));
            assert_eq!(plan["tasks"].as_array().map(|a| a.len()), Some(2));
            assert_eq!(plan["tasks"][0]["title"], json!("one"));
            assert_eq!(plan["tasks"][1]["title"], json!("two"));
        }
        other => panic!("the first line is not the plan: {}", describe(other)),
    }
    // The three frames of one agent step, verbatim.
    let ev = json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"fake","event":{"type":"tool_call","data":{"name":"bash"}}}});
    let delta = json!({"jsonrpc":"2.0","method":"session.delta","params":{"sessionId":"fake","text":"working"}});
    let status = json!({"jsonrpc":"2.0","method":"session.status","params":{"sessionId":"fake","status":"working"}});
    // Agent A task 0, then agent B task 1: step, the three frames, step.
    assert_eq!(step_fields(&lines[1]), ("A".into(), 0, "one".into(), "write".into(), true));
    assert_eq!(frame_fields(&lines[2]), ("A".into(), Some(0), &ev));
    assert_eq!(frame_fields(&lines[3]), ("A".into(), Some(0), &delta));
    assert_eq!(frame_fields(&lines[4]), ("A".into(), Some(0), &status));
    assert_eq!(step_fields(&lines[5]), ("A".into(), 0, "one".into(), "write".into(), false));
    assert_eq!(step_fields(&lines[6]), ("B".into(), 1, "two".into(), "write".into(), true));
    assert_eq!(frame_fields(&lines[7]), ("B".into(), Some(1), &ev));
    assert_eq!(frame_fields(&lines[8]), ("B".into(), Some(1), &delta));
    assert_eq!(frame_fields(&lines[9]), ("B".into(), Some(1), &status));
    assert_eq!(step_fields(&lines[10]), ("B".into(), 1, "two".into(), "write".into(), false));
    // The final line last, and the outcome carries it.
    match &lines[11] {
        PairLine::Final { .. } => {}
        other => panic!("the last line is not the final: {}", describe(other)),
    }
    assert!(outcome.ok, "the fake's final line is ok");
    assert_eq!(outcome.text, "done: one, two");
    assert!(!outcome.aborted, "nothing stopped this run");
}

/// The request: "an approval frame reaches on_approval and its result is
/// written back as an approval line with the right agent and id". The fake
/// asks with an approval/request frame of id 7 from agent A and accepts
/// only the answer `{"kind":"approval","agent":"A","id":7,"outcome":TEXT}`;
/// the run ending with the text `approved: approved once` proves the
/// write-back carried that agent and that id.
#[test]
fn the_approval_frame_reaches_on_approval_and_its_result_is_written_back() {
    let t = Temp::new("approval");
    let bin = wrapper(&t, &["FAKE_PAIR_MODE=approval"]);
    let run = PairRun {
        bin,
        cwd: t.root.clone(),
        goal: "ship".to_string(),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let mut asked: Vec<(Value, String)> = Vec::new();
    let outcome = run_pair_turn(&run, &mut |_| {}, &mut |frame, agent| {
        asked.push((frame.clone(), agent.to_string()));
        Some(json!({"outcome": "approved once"}))
    })
    .expect("the answer ends the run with the final line");
    assert_eq!(asked.len(), 1, "the one approval must be asked once");
    let (frame, agent) = &asked[0];
    assert_eq!(agent, "A", "the ask names the agent it comes from");
    assert_eq!(frame["method"], json!("approval/request"));
    assert_eq!(frame["id"], json!(7));
    assert!(outcome.ok, "the approved run is ok");
    assert_eq!(outcome.text, "approved: approved once");
    assert!(!outcome.aborted);
}

/// The request: "setting stop SIGTERMs the group, waits for the final line
/// and returns aborted". The fake's slow mode sleeps until TERM, and its
/// trap prints the final `{"kind":"final","ok":false,"text":"interrupted"}`
/// at once; the test raises stop as soon as the plan line arrives, so the
/// turn must end aborted with that final text.
#[test]
fn setting_stop_sigterms_the_group_and_returns_aborted_with_the_final_line() {
    let t = Temp::new("stop");
    let bin = wrapper(&t, &["FAKE_PAIR_MODE=slow", "FAKE_PAIR_SLOW_SECS=30"]);
    let stop = Arc::new(AtomicBool::new(false));
    let run = PairRun {
        bin,
        cwd: t.root.clone(),
        goal: "ship".to_string(),
        stop: stop.clone(),
    };
    let outcome = run_pair_turn(
        &run,
        &mut |line| {
            // The plan has arrived, so the fake is in its wait: SIGTERM
            // now ends it at once with the final line.
            if matches!(line, PairLine::Plan(_)) {
                stop.store(true, Ordering::SeqCst);
            }
        },
        &mut |_, _| None,
    )
    .expect("the final line of the trap ends the turn");
    assert!(outcome.aborted, "the interrupted turn is aborted");
    assert_eq!(outcome.text, "interrupted");
}

/// The request: "a missing binary ... is an Err". The bin names a file that
/// does not exist in the temp folder.
#[test]
fn a_missing_binary_is_an_err() {
    let t = Temp::new("missing");
    let run = PairRun {
        bin: t.root.join("no-such-dsh-pair"),
        cwd: t.root.clone(),
        goal: "ship".to_string(),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let result = run_pair_turn(&run, &mut |_| {}, &mut |_, _| None);
    assert!(result.is_err(), "the missing binary is an Err");
}

/// The request: "a child ending without a final line is an Err carrying
/// the last stderr lines". The fake's nofinal mode ends with no final line
/// after two lines on stderr.
#[test]
fn a_child_ending_without_a_final_line_is_an_err_carrying_the_last_stderr_lines() {
    let t = Temp::new("nofinal");
    let bin = wrapper(&t, &["FAKE_PAIR_MODE=nofinal"]);
    let run = PairRun {
        bin,
        cwd: t.root.clone(),
        goal: "ship".to_string(),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let err = match run_pair_turn(&run, &mut |_| {}, &mut |_, _| None) {
        Err(e) => e,
        Ok(_) => panic!("no final line is an Err"),
    };
    assert!(
        err.contains("fake dsh-pair: last line"),
        "the last stderr line is missing: {err}"
    );
    assert!(
        err.contains("fake dsh-pair: boom"),
        "the stderr lines are missing: {err}"
    );
}