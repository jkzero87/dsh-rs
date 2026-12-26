//! Sandbox escalation (piece 8 step 12): a `sandbox_permissions` request
//! rides the guard judge first, then an approver; the session log records
//! the ask as an `approval/asked` + `approval/decided` pair and the tool
//! result carries dsh's `isError`.
//!
//! The escalation tests use the `write` tool only — `bash` escalation runs
//! through systemd-run, which needs a user manager this sandbox lacks. The
//! judge-defer cases write under /tmp (outside $HOME, so the judge defers);
//! the judge-allow case writes inside the workspace (inside $HOME).

use dsh_agent::agent_loop::{
    ApprovalOutcome, DecidedBy, Model, Stop, ToolOutcome, Tools, run_logged,
};
use dsh_agent::approval::{Approver, AskOutcome, EscalationAsk};
use dsh_agent::conversation::Conversation;
use dsh_agent::live::OpeningMessage;
use dsh_agent::local_tools::LocalTools;
use dsh_agent::session_log::{SessionWriter, WriterOptions};
use dsh_agent::{Message, RequestHead, ToolCall};
use dsh_llm::{Block, Turn};
use dsh_protocol::{EventData, Record, parse_line};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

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

impl std::fmt::Debug for TempFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

/// A fresh directory under target/ (inside $HOME, so the judge allows).
fn workspace(name: &str) -> TempFolder {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{nanos}"));
    fs::create_dir_all(&dir).expect("workspace");
    TempFolder::new(dir.canonicalize().expect("real path"))
}

/// A unique /tmp path: outside $HOME, so the judge defers the ask.
fn tmp_target(name: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    std::env::temp_dir().join(format!(
        "dsh-rs-escalation-{name}-{}-{nanos}.txt",
        std::process::id()
    ))
}

fn head() -> RequestHead {
    RequestHead {
        model: "qwen4-35b-a3b-nvfp4".to_string(),
        max_completion_tokens: 32768,
        reasoning_effort: "low".to_string(),
    }
}

fn write_call(tools: &mut LocalTools, arguments: Value) -> ToolOutcome {
    tools.call(&ToolCall {
        id: "call".to_string(),
        name: "write".to_string(),
        arguments: arguments.to_string(),
    })
}

fn escalation_args(target: &Path, content: &str) -> Value {
    json!({
        "file_path": target.to_string_lossy(),
        "content": content,
        "sandbox_permissions": "danger-full-access",
        "justification": "the test needs a file outside the workspace",
    })
}

/// One captured ask, owned so the test can inspect it after the call.
#[derive(Clone)]
struct CapturedAsk {
    tool_name: String,
    target: String,
    mode: String,
    justification: String,
    rule: String,
}

/// An approver that answers from a scripted list and records every ask.
/// Cloning shares the state, so the test keeps a handle to inspect it.
#[derive(Clone, Default)]
struct ScriptedApprover {
    state: Rc<RefCell<ApproverState>>,
}

#[derive(Default)]
struct ApproverState {
    answers: VecDeque<bool>,
    asked: Vec<CapturedAsk>,
}

impl ScriptedApprover {
    fn new(answers: Vec<bool>) -> Self {
        ScriptedApprover {
            state: Rc::new(RefCell::new(ApproverState {
                answers: answers.into(),
                asked: Vec::new(),
            })),
        }
    }

    fn count(&self) -> usize {
        self.state.borrow().asked.len()
    }

    fn asks(&self) -> Vec<CapturedAsk> {
        self.state.borrow().asked.clone()
    }
}

impl Approver for ScriptedApprover {
    fn ask(&mut self, ask: &EscalationAsk) -> AskOutcome {
        self.state.borrow_mut().asked.push(CapturedAsk {
            tool_name: ask.tool_name.to_string(),
            target: ask.target.to_string(),
            mode: ask.mode.to_string(),
            justification: ask.justification.to_string(),
            rule: ask.rule.to_string(),
        });
        match self.state.borrow_mut().answers.pop_front() {
            Some(true) => AskOutcome::Allowed,
            _ => AskOutcome::Rejected,
        }
    }
}

/// Test 1: the judge claims an ask inside $HOME: the approver is never
/// called, the record says the judge decided, and the write runs.
#[test]
fn judge_allow_runs_without_asking() {
    let dir = workspace("escalation-judge-allow");
    let target = dir.join("out.txt");
    let approver = ScriptedApprover::new(Vec::new());
    let mut tools =
        LocalTools::with_scripted_approver(dir.clone(), Box::new(approver.clone()));

    let outcome = write_call(&mut tools, escalation_args(&target, "hello"));
    assert_eq!(
        outcome.content,
        format!(
            "<path>{}</path>\n<type>file</type>\n<content>\nCreated file\n</content>",
            target.to_string_lossy()
        ),
        "the write ran and reported success"
    );
    assert!(!outcome.is_error, "a granted call is not an error");
    assert_eq!(fs::read_to_string(&target).unwrap(), "hello", "the file exists");
    assert_eq!(approver.count(), 0, "the judge allowed: the user was not asked");
    assert_eq!(outcome.approvals.len(), 1, "the judge's record is kept");
    assert!(
        matches!(
            &outcome.approvals[0].decided_by,
            DecidedBy::Judge(rule) if rule == "allow.escalation-inside-home"
        ),
        "the record names the judge rule: {:?}",
        outcome.approvals[0].decided_by
    );
    assert!(matches!(outcome.approvals[0].outcome, ApprovalOutcome::AllowedOnce));
    let _ = fs::remove_dir_all(&dir);
}

/// Test 2: the judge defers (target outside $HOME) and the user rejects:
/// the call stays denied with dsh's rejection text, the file is never
/// created, and the ask is recorded with the defer rule.
#[test]
fn defer_reject_denies_the_write() {
    let dir = workspace("escalation-defer-reject");
    let target = tmp_target("reject");
    let justification = "the test needs a file outside the workspace";
    let approver = ScriptedApprover::new(vec![false]);
    let mut tools =
        LocalTools::with_scripted_approver(dir.clone(), Box::new(approver.clone()));

    let outcome = write_call(&mut tools, escalation_args(&target, "x"));
    assert_eq!(
        outcome.content,
        "Error: the user rejected escalating this operation to \"danger-full-access\"; \
         it stays denied, so stop and explain instead of working around it",
        "dsh's rejection text (escalation.ts)"
    );
    assert!(outcome.is_error, "a rejected call is an error");
    assert!(!target.exists(), "the write did not run");
    assert_eq!(approver.count(), 1, "the user was asked once");
    let ask = &approver.asks()[0];
    assert_eq!(ask.tool_name, "write");
    assert_eq!(ask.mode, "danger-full-access");
    assert_eq!(ask.justification, justification, "the reason rides the ask");
    assert_eq!(ask.rule, "defer.escalation-outside-home", "the judge's defer rule");
    assert_eq!(
        ask.target,
        target.to_string_lossy(),
        "the ask names the write's display path"
    );
    assert_eq!(outcome.approvals.len(), 1);
    assert!(matches!(outcome.approvals[0].outcome, ApprovalOutcome::Rejected));
    assert!(matches!(outcome.approvals[0].decided_by, DecidedBy::User));
    let _ = fs::remove_dir_all(&dir);
}

/// Test 3: the judge defers and the user approves: the write runs, and the
/// next identical call asks again — one grant never carries over.
#[test]
fn defer_approve_runs_and_asks_again() {
    let dir = workspace("escalation-defer-approve");
    let target = tmp_target("approve");
    let approver = ScriptedApprover::new(vec![true, true]);
    let mut tools =
        LocalTools::with_scripted_approver(dir.clone(), Box::new(approver.clone()));

    let first = write_call(&mut tools, escalation_args(&target, "one"));
    assert!(first.content.starts_with("<path>"), "the write ran: {}", first.content);
    assert!(!first.is_error);
    assert_eq!(fs::read_to_string(&target).unwrap(), "one", "the file exists");
    assert_eq!(approver.count(), 1, "the first call asked once");

    // The same call again: the grant from the first ask does not carry over.
    let second = write_call(&mut tools, escalation_args(&target, "two"));
    assert!(second.content.starts_with("<path>"), "the write ran: {}", second.content);
    assert_eq!(fs::read_to_string(&target).unwrap(), "two", "the file was rewritten");
    assert_eq!(approver.count(), 2, "the second call asked again");
    let _ = fs::remove_file(&target);
    let _ = fs::remove_dir_all(&dir);
}

/// Test 4: a malformed escalation request is an error before anything
/// runs: the pairing rule, the sentence rule, the mode vocabulary, and the
/// no-op rule for a target that is already the effective mode.
#[test]
fn invalid_requests_never_run_or_ask() {
    let dir = workspace("escalation-invalid");
    let target = dir.join("out.txt");
    let approver = ScriptedApprover::new(Vec::new());
    let mut tools =
        LocalTools::with_scripted_approver(dir.clone(), Box::new(approver.clone()));

    // sandbox_permissions without the paired justification.
    assert_eq!(
        write_call(
            &mut tools,
            json!({ "file_path": target.to_string_lossy(), "content": "x",
                    "sandbox_permissions": "danger-full-access" })
        )
        .content,
        "Error: invalid escalation: sandbox_permissions requires a justification"
    );
    // A justification without sandbox_permissions.
    assert_eq!(
        write_call(
            &mut tools,
            json!({ "file_path": target.to_string_lossy(), "content": "x",
                    "justification": "orphan" })
        )
        .content,
        "Error: invalid escalation: justification is only valid together with sandbox_permissions"
    );
    // A blank justification.
    assert_eq!(
        write_call(
            &mut tools,
            json!({ "file_path": target.to_string_lossy(), "content": "x",
                    "sandbox_permissions": "danger-full-access", "justification": "   " })
        )
        .content,
        "Error: invalid justification: expected a non-empty sentence"
    );
    // A mode outside the closed vocabulary.
    assert_eq!(
        write_call(
            &mut tools,
            json!({ "file_path": target.to_string_lossy(), "content": "x",
                    "sandbox_permissions": "require", "justification": "x" })
        )
        .content,
        "Error: \"sandbox_permissions\" must be one of \
         [\"workspace-write\",\"danger-full-access\"]"
    );
    assert!(!target.exists(), "nothing ran");
    assert_eq!(approver.count(), 0, "nothing was asked");

    // A target that is the effective mode is a no-op: the call runs
    // normally, with no judge ask and no approval events.
    let noop = write_call(
        &mut tools,
        json!({ "file_path": target.to_string_lossy(), "content": "fine",
                "sandbox_permissions": "workspace-write", "justification": "same as effective" }),
    );
    assert!(noop.content.starts_with("<path>"), "the no-op call ran: {}", noop.content);
    assert_eq!(fs::read_to_string(&target).unwrap(), "fine");
    assert_eq!(approver.count(), 0, "the no-op branch never asked");
    assert!(noop.approvals.is_empty(), "the no-op branch records nothing");
    let _ = fs::remove_dir_all(&dir);
}

/// Test 5: without an answerer (no terminal), a deferred ask fails closed
/// with dsh's unavailable text; the file is never created.
#[test]
fn deny_all_approver_is_unavailable() {
    let dir = workspace("escalation-deny-all");
    let target = tmp_target("deny-all");
    let mut tools = LocalTools::with_deny_all_approver(dir.clone());

    let outcome = write_call(&mut tools, escalation_args(&target, "x"));
    assert_eq!(
        outcome.content,
        "Error: sandbox escalation to \"danger-full-access\" requires approval, \
         but no approval channel is available",
        "dsh's unavailable text (escalation.ts)"
    );
    assert!(outcome.is_error, "an unavailable ask is an error");
    assert!(!target.exists(), "the write did not run");
    assert_eq!(outcome.approvals.len(), 1);
    assert!(matches!(outcome.approvals[0].outcome, ApprovalOutcome::Unavailable));
    assert!(matches!(outcome.approvals[0].decided_by, DecidedBy::NoTerminal));
    let _ = fs::remove_dir_all(&dir);
}

/// A model that answers from a list of turns.
struct ScriptedModel {
    turns: Vec<Result<Turn, String>>,
}

impl Model for ScriptedModel {
    fn turn(&mut self, _request: &str) -> Result<Turn, String> {
        self.turns.pop().expect("a scripted turn")
    }
}

fn turn(stop_reason: &str, content: Vec<Block>) -> Result<Turn, String> {
    Ok(Turn { content, stop_reason: stop_reason.to_string(), usage: Value::Null })
}

/// Test 6: the logged run: a rejected escalation writes the
/// approval/asked + approval/decided pair around the tool call, and the
/// tool result carries dsh's `isError: true`.
#[test]
fn run_logged_records_the_rejected_escalation() {
    let root = tmp_root("run-logged");
    let dir = workspace("escalation-run-logged");
    let target = tmp_target("run-logged");
    let justification = "the test needs a file outside the workspace";

    let mut conversation = Conversation::new(&head());
    let opening = vec![OpeningMessage {
        text: "write a file outside the workspace".to_string(),
        kind: "user",
    }];
    for message in &opening {
        let text = &message.text;
        conversation.push(&Message::User(text.clone()));
    }

    let arguments = escalation_args(&target, "x");
    // The model pops from the back: the text turn first in the list.
    let mut model = ScriptedModel {
        turns: vec![
            turn("end_turn", vec![Block::Text("done".to_string())]),
            turn("tool_use", vec![Block::ToolCall {
                id: "w1".to_string(),
                name: "write".to_string(),
                arguments: arguments.to_string(),
            }]),
        ],
    };

    let approver = ScriptedApprover::new(vec![false]);
    let mut tools =
        LocalTools::with_scripted_approver(dir.clone(), Box::new(approver.clone()));

    let mut writer = SessionWriter::open(WriterOptions {
        sessions_root: Some(&root),
        cwd: Path::new("/home/jkzero/dsh-rs"),
        model: "qwen4-35b-a3b-nvfp4",
        reasoning_effort: "low",
        max_completion_tokens: 32768,
        session_id: None,
    });
    let outcome = run_logged(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        &opening,
        &mut writer,
    )
    .expect("the loop runs");
    assert!(matches!(outcome.stop, Stop::Finished));
    assert_eq!(outcome.steps, 2, "the tool step, then the text step");
    drop(writer);

    let (_, file) = sole_session(&root);
    let (_, events) = read_log(&file);
    let kinds: Vec<&str> = events.iter().map(|event| event.ty.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "turn/start",
            "step/start", "user/message", "request/header",
            "assistant/message", "tool/call",
            "approval/asked", "approval/decided",
            "tool/result",
            "step/end",
            "step/start", "assistant/message", "step/end",
            "turn/end",
        ],
        "the approval pair sits between tool/call and tool/result"
    );

    let asked = match &events[6].data {
        EventData::ApprovalAsked(data) => data,
        other => panic!("event 6 is not approval/asked: {other:?}"),
    };
    assert_eq!(asked.tool_name, "write");
    assert_eq!(asked.call_id.as_deref(), Some("w1"));
    assert_eq!(
        asked.reason.as_deref(),
        Some(format!(
            "escalate sandbox to danger-full-access: {justification}"
        )
        .as_str()),
        "dsh's audit reason format"
    );
    assert_eq!(
        events[6].data_keys,
        ["id", "toolName", "callId", "reason"],
        "dsh's key order for approval/asked"
    );
    assert_eq!(events[6].top_keys, ["type", "seq", "time", "data"], "envelope keys");

    let decided = match &events[7].data {
        EventData::ApprovalDecided(data) => data,
        other => panic!("event 7 is not approval/decided: {other:?}"),
    };
    assert_eq!(decided.id, asked.id, "the pair shares one id");
    assert_eq!(decided.outcome, "rejected");
    assert_eq!(
        decided.extra.get("decidedBy").and_then(Value::as_str),
        Some("user"),
        "the user decided"
    );
    assert_eq!(
        events[7].data_keys, ["id", "outcome", "decidedBy"],
        "dsh's key order for approval/decided"
    );

    let result = match &events[8].data {
        EventData::ToolResult(data) => data,
        other => panic!("event 8 is not tool/result: {other:?}"),
    };
    assert_eq!(
        result.message["isError"].as_bool(),
        Some(true),
        "dsh's tool result carries isError: true"
    );
    assert_eq!(
        result.message["content"][0]["text"].as_str(),
        Some(
            "Error: the user rejected escalating this operation to \"danger-full-access\"; \
             it stays denied, so stop and explain instead of working around it"
        ),
        "the rejection text rides the tool result"
    );

    assert_eq!(approver.count(), 1, "the ask went to the approver once");
    let _ = fs::remove_file(&target);
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&root);
}

/// A unique temp root for one test; it is removed when the test ends, also
/// when it fails.
fn tmp_root(name: &str) -> TempFolder {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir()
        .join(format!("dsh-rs-escalation-{name}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    TempFolder::new(root)
}

/// The one session directory under the temp root, and its log file.
fn sole_session(root: &Path) -> (PathBuf, PathBuf) {
    let mut projects: Vec<PathBuf> =
        fs::read_dir(root).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(projects.len(), 1, "exactly one project directory under {root:?}");
    let project = projects.pop().unwrap();
    let mut sessions: Vec<PathBuf> =
        fs::read_dir(&project).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(sessions.len(), 1, "exactly one session directory under {project:?}");
    let session = sessions.pop().unwrap();
    let file = session.join("session.v4.jsonl");
    assert!(file.is_file(), "the log file exists: {file:?}");
    (session, file)
}

/// Every line of the log, parsed; the header separate from the events.
fn read_log(file: &Path) -> (dsh_protocol::SessionHeader, Vec<dsh_protocol::Event>) {
    let text = fs::read_to_string(file).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(!lines.is_empty(), "the log is not empty");
    let header = match parse_line(lines[0]).expect("line 0 parses") {
        Record::Header(header) => *header,
        other => panic!("line 0 is not a header: {other:?}"),
    };
    let events = lines[1..]
        .iter()
        .enumerate()
        .map(|(index, line)| match parse_line(line) {
            Ok(Record::Event(event)) => *event,
            Ok(other) => panic!("line {} is not an event: {other:?}", index + 2),
            Err(error) => panic!("line {} does not parse: {error}", index + 2),
        })
        .collect();
    (header, events)
}
