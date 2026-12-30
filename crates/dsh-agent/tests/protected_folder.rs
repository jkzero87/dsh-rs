//! The protected folder (`dsh-rs serve --protect DIR`, the two-agent run):
//! an escalated call that points into DIR is refused before the guard
//! judge — not judged, not sent to the user, not run — and the file in DIR
//! stays as it was; the record says the rule `deny.protected-folder`. The
//! same call without the flag is judged as today.

use dsh_agent::agent_loop::{ApprovalOutcome, DecidedBy, ToolOutcome, Tools};
use dsh_agent::approval::{Approver, AskOutcome, EscalationAsk};
use dsh_agent::local_tools::LocalTools;
use dsh_agent::ToolCall;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

/// A temp folder that removes itself when the test ends, even on failure.
struct TempFolder(PathBuf);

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

/// A fresh directory under target/ (inside $HOME, so the judge allows).
fn workspace(name: &str) -> TempFolder {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{nanos}"));
    fs::create_dir_all(&dir).expect("workspace");
    TempFolder(dir.canonicalize().expect("real path"))
}

/// An approver that counts every ask: the tests never expect one, the
/// judge decides (allow) or the protected folder refuses first.
#[derive(Clone, Default)]
struct CountingApprover {
    asked: Rc<RefCell<usize>>,
}

impl Approver for CountingApprover {
    fn ask(&mut self, _ask: &EscalationAsk) -> AskOutcome {
        *self.asked.borrow_mut() += 1;
        AskOutcome::Rejected
    }
}

/// The original repo with one file, and the agent's folder: the copy the
/// agent works in. The file holds the text the escalated call changes.
fn setup(name: &str) -> (TempFolder, TempFolder, PathBuf) {
    let repo = workspace(&format!("{name}-repo"));
    fs::write(repo.join("notes.txt"), "original").expect("the repo file");
    let file = repo.join("notes.txt");
    let cwd = workspace(&format!("{name}-copy"));
    (repo, cwd, file)
}

fn call(tools: &mut LocalTools, name: &str, arguments: Value) -> ToolOutcome {
    tools.call(&ToolCall {
        id: "call".to_string(),
        name: name.to_string(),
        arguments: arguments.to_string(),
    })
}

fn edit_args(file: &PathBuf) -> Value {
    json!({
        "file_path": file.to_string_lossy(),
        "old_string": "original",
        "new_string": "changed",
        "sandbox_permissions": "danger-full-access",
        "justification": "the agent asked to change the original repo",
    })
}

/// The refusal the protected folder gives: the answer text, the error flag,
/// no ask to the user, and the record of the rule.
fn assert_refused(outcome: &ToolOutcome, repo: &TempFolder, cwd: &TempFolder, asked: &Rc<RefCell<usize>>) {
    assert!(outcome.is_error, "the refusal is an error");
    assert_eq!(
        outcome.content,
        format!(
            "{} is the original repo and is protected. Work in your folder: {}.",
            repo.display(),
            cwd.display()
        ),
        "the answer names the folder and the agent's own"
    );
    assert_eq!(*asked.borrow(), 0, "the user was not asked");
    assert_eq!(outcome.approvals.len(), 1, "the record is kept");
    assert!(matches!(outcome.approvals[0].outcome, ApprovalOutcome::Rejected));
    assert!(
        matches!(
            &outcome.approvals[0].decided_by,
            DecidedBy::Judge(rule) if rule == "deny.protected-folder"
        ),
        "the record names the rule: {:?}",
        outcome.approvals[0].decided_by
    );
}

/// An escalated edit into the protected folder is refused: the file stays
/// as it was, and the call is neither judged nor sent to the user.
#[test]
fn an_escalated_edit_into_the_protected_folder_is_refused() {
    let (repo, cwd, file) = setup("edit-refused");
    let asked = Rc::new(RefCell::new(0usize));
    let mut tools = LocalTools::with_scripted_approver(
        cwd.clone(),
        Box::new(CountingApprover { asked: Rc::clone(&asked) }),
    )
    .with_protect_dir(repo.clone());

    let outcome = call(&mut tools, "edit", edit_args(&file));
    assert_refused(&outcome, &repo, &cwd, &asked);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "original",
        "the file is as it was"
    );
}

/// An escalated bash command into the protected folder is refused: the
/// file stays as it was, and the command never runs.
#[test]
fn an_escalated_bash_command_into_the_protected_folder_is_refused() {
    let (repo, cwd, file) = setup("bash-refused");
    let asked = Rc::new(RefCell::new(0usize));
    let mut tools = LocalTools::with_scripted_approver(
        cwd.clone(),
        Box::new(CountingApprover { asked: Rc::clone(&asked) }),
    )
    .with_protect_dir(repo.clone());

    let outcome = call(
        &mut tools,
        "bash",
        json!({
            "command": format!("echo changed >> {}", file.to_string_lossy()),
            "description": "append to the protected file",
            "sandbox_permissions": "danger-full-access",
            "justification": "the agent asked to change the original repo",
        }),
    );
    assert_refused(&outcome, &repo, &cwd, &asked);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "original",
        "the file is as it was"
    );
}

/// The same escalated edit without the flag is judged as today: the judge
/// allows it inside $HOME and the edit runs.
#[test]
fn the_same_edit_without_the_flag_is_judged_as_today() {
    let (_repo, cwd, file) = setup("no-flag");
    let asked = Rc::new(RefCell::new(0usize));
    let mut tools =
        LocalTools::with_scripted_approver(cwd.to_path_buf(), Box::new(CountingApprover { asked: Rc::clone(&asked) }));

    let outcome = call(&mut tools, "edit", edit_args(&file));
    assert!(!outcome.is_error, "the call ran: {}", outcome.content);
    assert_eq!(fs::read_to_string(&file).unwrap(), "changed", "the edit ran");
    assert_eq!(*asked.borrow(), 0, "the judge allowed: the user was not asked");
    assert!(
        matches!(
            &outcome.approvals[0].decided_by,
            DecidedBy::Judge(rule) if rule == "allow.escalation-inside-home"
        ),
        "the judge decided as today: {:?}",
        outcome.approvals[0].decided_by
    );
}