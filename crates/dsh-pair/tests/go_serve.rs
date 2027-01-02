//! The serve client against a fake `dsh-rs serve`, never a real engine: a
//! completed turn returns the last assistant message text and forwards every
//! frame in order, an approval/request is forwarded and the callback's result
//! is sent back and the turn completes, a turn ending `error` is an Err
//! naming the reason, a child exiting without a turn end is an Err, the
//! limit kills the step, a new session takes its prompt under its id, a
//! resumed session sends its resume before the prompt under the same id,
//! and an error answer to the resume ends the step with `resume: `.
//!
//! The client runs the fake through a wrapper script of the test's own
//! temporary folder: the wrapper sets the fake's environment variables and
//! execs the fake script, so no test ever calls std::env::set_var — the
//! tests run at the same time.

use dsh_pair::serve_client::{ServeStep, SessionUse, serve_step, serve_step_in};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The fake serve script, beside this test file.
fn fake() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_serve.sh"))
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
            "dsh-pair-goserve-{name}-{}-{nanos}",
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

/// The wrapper the client runs in place of dsh-rs: it exports the fake's
/// environment variables and execs the fake script with the same arguments.
fn wrapper(t: &Temp, envs: &[&str]) -> PathBuf {
    let path = t.root.join("fake_serve.sh");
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
    // retrying while it is busy, so the client's exec cannot race the write.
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

/// The step of the test's temp folder, with the fake's environment variables
/// in its wrapper and no time limit unless the test says.
fn step_of(t: &Temp, envs: &[&str], limit: Option<Duration>) -> ServeStep {
    ServeStep {
        bin: wrapper(t, envs),
        cwd: t.root.clone(),
        url: "http://127.0.0.1:1".to_string(),
        sessions_dir: t.root.join("sessions"),
        limit,
        protected: None,
        nudge: None,
        stop: None,
    }
}

/// The wrapper of [`wrapper`] that also records every argument the client
/// passes, one per line, in `args.txt` beside the wrapper.
fn wrapper_recording(t: &Temp, envs: &[&str]) -> PathBuf {
    let path = t.root.join("rec_serve.sh");
    let mut text = String::from("#!/bin/sh\n");
    for line in envs {
        text.push_str("export ");
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&format!(
        "printf '%s\\n' \"$@\" > {}\n",
        t.root.join("args.txt").display()
    ));
    text.push_str(&format!("exec {} \"$@\"\n", fake().display()));
    fs::write(&path, text).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    // The warmup of `wrapper`: this machine keeps a just-written file
    // briefly busy, so the exec is retried while it is busy. With no
    // argument the fake exits at once with its usage, and the empty args
    // file the trial writes is overwritten by the first real run.
    for _ in 0..100 {
        match std::process::Command::new(&path).output() {
            Ok(_) => break,
            Err(e) if e.raw_os_error() == Some(26) => continue,
            Err(e) => panic!("the wrapper will not run: {e}"),
        }
    }
    path
}

/// The request: "serve_client passes the flag only when it is set". The
/// step with a protected folder spawns its child with `--protect DIR`
/// carrying the folder; the step without it spawns no `--protect` at all.
/// The arguments are read from the recording wrapper's file, so the check
/// is on what the child really receives.
#[test]
fn the_step_passes_the_protect_flag_only_when_it_is_set() {
    let t = Temp::new("protect");
    let bin = wrapper_recording(&t, &["FAKE_SERVE_MODE=complete"]);
    let dir = t.root.join("repo");
    let mut step = step_of(&t, &["FAKE_SERVE_MODE=complete"], None);
    step.bin = bin;
    // The step with the protected folder: the flag and the folder ride.
    step.protected = Some(dir.clone());
    serve_step(&step, "write a.txt", &|_, _, _| {}, &|_| json!(null))
        .expect("the completed turn ends the step");
    let args = fs::read_to_string(t.root.join("args.txt")).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    let pos = lines
        .iter()
        .position(|line| *line == "--protect")
        .expect("the flag rides the child when the step carries a folder");
    assert_eq!(lines[pos + 1], dir.to_string_lossy(), "the flag carries the folder");
    // The step without it: no --protect among the arguments.
    step.protected = None;
    serve_step(&step, "write a.txt", &|_, _, _| {}, &|_| json!(null))
        .expect("the completed turn ends the step");
    let args = fs::read_to_string(t.root.join("args.txt")).unwrap();
    assert!(
        !args.lines().any(|line| line == "--protect"),
        "no flag without a folder: {args}"
    );
}

/// The frames of one turn after its receipt, in order: the status, the
/// delta, the assistant message with the text `$1` and the turn/end of `$2`,
/// as the fake emits them.
fn turn_frames(text: Value, end: Value) -> Vec<Value> {
    vec![
        json!({"jsonrpc":"2.0","method":"session.status","params":{"sessionId":"fake","status":"running"}}),
        json!({"jsonrpc":"2.0","method":"session.delta","params":{"sessionId":"fake","step":1,"kind":"text","text":"working"}}),
        json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"fake","event":{"type":"assistant/message","data":{"turn":1,"step":1,"message":{"role":"assistant","content":[{"type":"text","text":text}]}}}}}),
        // The turn/end as the fake emits it: the inner event wrapped in the
        // session.event frame, as the call sites pass it.
        json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"fake","event":end}}),
    ]
}

/// The request: "a completed turn returns the last assistant message text
/// and forwards every frame in order". The fake's complete mode answers every
/// prompt with the assistant text `done` and a completed turn/end: the step
/// must end Ok with that text, and every frame the child sends — the answer
/// of initialize, the receipt of the prompt, the status, the delta, the
/// assistant message and the turn end — must arrive in order.
#[test]
fn a_completed_turn_returns_the_last_assistant_text_and_forwards_every_frame_in_order() {
    let t = Temp::new("complete");
    let step = step_of(&t, &["FAKE_SERVE_MODE=complete"], None);
    // The relay is a plain `Fn`, so the frames go through a RefCell.
    let frames = RefCell::new(Vec::new());
    let text = serve_step(
        &step,
        "write a.txt",
        &|_, _, frame| frames.borrow_mut().push(frame.clone()),
        &|_| json!(null),
    )
    .expect("the completed turn ends the step");
    let frames = frames.into_inner();
    assert_eq!(text, "done", "the text of the last assistant message");
    assert_eq!(frames.len(), 6, "every frame arrives: {}", frames.len());
    assert_eq!(
        frames[0],
        json!({"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"fake-serve","version":"0"}}}),
        "the answer of initialize comes first"
    );
    assert_eq!(
        frames[1],
        json!({"jsonrpc":"2.0","id":2,"result":{"messageId":"fake"}}),
        "the receipt of the prompt comes next"
    );
    let want = turn_frames(json!("done"), json!({"type":"turn/end","data":{"turn":1,"reason":{"kind":"completed"}}}));
    for (i, frame) in want.iter().enumerate() {
        assert_eq!(
            &frames[i + 2], frame,
            "the frame {} of the turn is out of order",
            i
        );
    }
}

/// The request: "an `approval/request` is forwarded and the callback's result
/// is sent back and the turn completes". The fake's approval mode sends an
/// approval/request of id 99, reads one stdin line — it fails without a JSON
/// result for that id — then completes with the text `done after approval`:
/// the ask must reach the callback once, the run must end Ok with that text,
/// and the ask must be among the frames forwarded in order.
#[test]
fn the_approval_request_is_forwarded_and_its_result_sent_back_and_the_turn_completes() {
    let t = Temp::new("approval");
    let step = step_of(&t, &["FAKE_SERVE_MODE=approval"], None);
    // The relay is a plain `Fn`, so the frames go through a RefCell.
    let frames = RefCell::new(Vec::new());
    let asked = RefCell::new(Vec::new());
    let text = serve_step(
        &step,
        "write a.txt",
        &|_, _, frame| frames.borrow_mut().push(frame.clone()),
        &|frame| {
            asked.borrow_mut().push(frame.clone());
            json!({"outcome": "approved once"})
        },
    )
    .expect("the answer of the approval ends the turn");
    let asked = asked.into_inner();
    let frames = frames.into_inner();
    assert_eq!(asked.len(), 1, "the one approval is asked once");
    assert_eq!(asked[0]["method"], json!("approval/request"));
    assert_eq!(asked[0]["id"], json!(99), "the ask carries its id");
    assert_eq!(text, "done after approval", "the turn completes after the answer");
    assert_eq!(frames.len(), 7, "every frame arrives: {}", frames.len());
    // The ask is forwarded too, between the receipt and the turn frames.
    assert_eq!(
        frames[2],
        json!({"jsonrpc":"2.0","id":99,"method":"approval/request","params":{"sessionId":"fake","toolName":"bash","callId":"fake-call","reason":"fake","arguments":{}}}),
        "the approval/request is forwarded in arrival order"
    );
    let want = turn_frames(
        json!("done after approval"),
        json!({"type":"turn/end","data":{"turn":1,"reason":{"kind":"completed"}}}),
    );
    for (i, frame) in want.iter().enumerate() {
        assert_eq!(
            &frames[i + 3], frame,
            "the frame {} of the turn is out of order",
            i
        );
    }
}

/// The request: "a turn ending `error` is an Err naming the reason". The
/// fake's error mode ends the turn with turn/end kind `error` and the message
/// `fake boom`: the step must end Err carrying that message.
#[test]
fn a_turn_ending_error_is_an_err_naming_the_reason() {
    let t = Temp::new("error");
    let step = step_of(&t, &["FAKE_SERVE_MODE=error"], None);
    // The relay is a plain `Fn`, so the frames go through a RefCell.
    let frames = RefCell::new(Vec::new());
    let result = serve_step(
        &step,
        "write a.txt",
        &|_, _, frame| frames.borrow_mut().push(frame.clone()),
        &|_| json!(null),
    );
    let frames = frames.into_inner();
    match result {
        Ok(text) => panic!("a turn ending error is an Err, got Ok({text})"),
        Err(e) => assert!(
            e.contains("fake boom"),
            "the Err names the reason of the turn: {e}"
        ),
    }
    assert_eq!(frames.len(), 6, "the frames of the turn still arrive");
}

/// The request: "a child exiting without a turn end is an Err". The fake's
/// exit mode answers initialize and exits 3 with no turn/end.
#[test]
fn a_child_exiting_without_a_turn_end_is_an_err() {
    let t = Temp::new("exit");
    let step = step_of(&t, &["FAKE_SERVE_MODE=exit"], None);
    let result = serve_step(&step, "write a.txt", &|_, _, _| {}, &|_| json!(null));
    assert!(
        result.is_err(),
        "a child ending without a turn end is an Err, got {result:?}"
    );
}

/// The request: "a limit kills the step". The fake's slow mode sleeps 30
/// seconds before answering the prompt; a step with a short limit must end
/// Err — the kill takes the sleeping child before it answers.
#[test]
fn a_limit_kills_the_step() {
    let t = Temp::new("slow");
    let step = step_of(&t, &["FAKE_SERVE_MODE=slow"], Some(Duration::from_millis(500)));
    let result = serve_step(&step, "write a.txt", &|_, _, _| {}, &|_| json!(null));
    match result {
        Ok(text) => panic!("the limit ends the step with an Err, got Ok({text})"),
        Err(e) => assert!(e.contains("limit"), "the Err names the limit: {e}"),
    }
}

/// The request: "a serve step with stop set ends its child and returns
/// `cut: `". The fake's slow mode sleeps 30 seconds before answering the
/// prompt; the step cuts it when the first frame arrives — the answer of
/// initialize, an event, never a time — and must end Err starting with
/// `cut: `, the sleeping child killed at once as on the limit.
#[test]
fn a_step_with_stop_set_ends_its_child_and_returns_cut() {
    let t = Temp::new("cut");
    let stop = Arc::new(AtomicBool::new(false));
    let mut step = step_of(&t, &["FAKE_SERVE_MODE=slow"], None);
    step.stop = Some(Arc::clone(&stop));
    let stop_w = Arc::clone(&stop);
    let result = serve_step(
        &step,
        "write a.txt",
        &move |_, _, frame| {
            // The answer of initialize is the event that the child is
            // running: cut it then, never by time.
            if frame.get("id").and_then(Value::as_u64) == Some(1) {
                stop_w.store(true, Ordering::SeqCst);
            }
        },
        &|_| json!(null),
    );
    match result {
        Ok(text) => panic!("the cut ends the step with an Err, got Ok({text})"),
        Err(e) => assert!(
            e.starts_with("cut: "),
            "the Err starts with `cut: `: {e}"
        ),
    }
}

/// The request: "a new session takes its prompt under its id". The step in
/// a [`SessionUse::New`] id sends the prompt under that id and no resume:
/// the completed turn ends the step Ok, and the record of the lines the
/// client sends carries the prompt with the session id and no resume.
#[test]
fn a_new_session_sends_its_prompt_under_its_id() {
    let t = Temp::new("session-new");
    let record = t.root.join("lines.txt");
    let envs = vec![
        "FAKE_SERVE_MODE=complete".to_string(),
        format!("FAKE_SERVE_RECORD={}", record.display()),
    ];
    let env_refs: Vec<&str> = envs.iter().map(String::as_str).collect();
    let step = step_of(&t, &env_refs, None);
    let text = serve_step_in(
        &step,
        &SessionUse::New("sess-new".to_string()),
        "write a.txt",
        &|_, _, _| {},
        &|_| json!(null),
    )
    .expect("the completed turn ends the step");
    assert_eq!(text, "done", "the text of the last assistant message");
    let lines = fs::read_to_string(&record).unwrap();
    assert!(
        lines.contains(r#""method":"session/prompt""#)
            && lines.contains(r#""sessionId":"sess-new""#),
        "the prompt goes under the new session id: {lines}"
    );
    assert!(
        !lines.contains("session/resume"),
        "a new session sends no resume: {lines}"
    );
}

/// The request: "a resumed session sends its resume before the prompt under
/// the same id". The step in a [`SessionUse::Resume`] id sends
/// `session/resume` for the id, waits for its answer, and only then sends
/// the prompt under the same id: the record carries the resume line before
/// the prompt line, both with the session id, the completed turn ends the
/// step Ok, and the frames show the resume's answer arriving before the
/// receipt of the prompt.
#[test]
fn a_resumed_session_sends_its_resume_before_the_prompt_under_the_same_id() {
    let t = Temp::new("session-resume");
    let record = t.root.join("lines.txt");
    let envs = vec![
        "FAKE_SERVE_MODE=complete".to_string(),
        format!("FAKE_SERVE_RECORD={}", record.display()),
    ];
    let env_refs: Vec<&str> = envs.iter().map(String::as_str).collect();
    let step = step_of(&t, &env_refs, None);
    let frames = RefCell::new(Vec::new());
    let text = serve_step_in(
        &step,
        &SessionUse::Resume("sess-1".to_string()),
        "write a.txt",
        &|_, _, frame| frames.borrow_mut().push(frame.clone()),
        &|_| json!(null),
    )
    .expect("the completed turn ends the step");
    assert_eq!(text, "done", "the text of the last assistant message");
    let recorded = fs::read_to_string(&record).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    let resume = lines
        .iter()
        .position(|line| line.contains("session/resume"))
        .expect("the resume line is recorded");
    let prompt = lines
        .iter()
        .position(|line| line.contains("session/prompt"))
        .expect("the prompt line is recorded");
    assert!(
        resume < prompt,
        "the resume goes before the prompt: {lines:?}"
    );
    assert!(
        lines[resume].contains(r#""sessionId":"sess-1""#),
        "the resume carries the session id: {}",
        lines[resume]
    );
    assert!(
        lines[prompt].contains(r#""sessionId":"sess-1""#),
        "the prompt keeps the resumed session id: {}",
        lines[prompt]
    );
    let frames = frames.into_inner();
    assert_eq!(
        frames[1],
        json!({"jsonrpc":"2.0","id":2,"result":{}}),
        "the resume's answer arrives before the receipt of the prompt"
    );
}

/// The request: "an error answer to the resume ends the step". The fake
/// answers the resume with an error frame (`FAKE_SERVE_RESUME=error`): the
/// step ends Err, the message starts with `resume: ` and names the error.
#[test]
fn an_error_answer_to_the_resume_ends_the_step_with_resume() {
    let t = Temp::new("session-resume-error");
    let step = step_of(
        &t,
        &["FAKE_SERVE_MODE=complete", "FAKE_SERVE_RESUME=error"],
        None,
    );
    let result = serve_step_in(
        &step,
        &SessionUse::Resume("sess-1".to_string()),
        "write a.txt",
        &|_, _, _| {},
        &|_| json!(null),
    );
    match result {
        Ok(text) => panic!("an error answer to the resume is an Err, got Ok({text})"),
        Err(e) => {
            assert!(
                e.starts_with("resume: "),
                "the Err starts with `resume: `: {e}"
            );
            assert!(
                e.contains("fake resume boom"),
                "the Err names the error of the resume: {e}"
            );
        }
    }
}