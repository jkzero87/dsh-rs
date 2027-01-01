//! The 2026-12-31 incident (session-94010406, turn 16): a compaction at the
//! start of a turn pushed the harness notes after the user's new message, and
//! the model followed an older unanswered message. While the user's newest
//! typed message has no assistant reply after it, the notes of the position —
//! the notebook, or the task-list reminder when it is the last thing pushed —
//! end with the lines naming that message. A compaction in the middle of a
//! turn leaves the notes byte-identical to before the incident. The session
//! log carries the exact text sent, so a reopened session replays the same
//! conversation.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use dsh_agent::agent_loop::{Model, run_logged_compacting};
use dsh_agent::compaction::{CHECKPOINT_PREAMBLE, Compactor, Summarizer, UserLedger};
use dsh_agent::conversation::Conversation;
use dsh_agent::live::OpeningMessage;
use dsh_agent::local_tools::LocalTools;
use dsh_agent::notebook::{NOTEBOOK_HEAD, Notebook};
use dsh_agent::session_log::{SessionWriter, WriterOptions};
use dsh_agent::session_store::replay_log;
use dsh_agent::{Message, RequestHead, ToolCall};
use dsh_llm::{Block, Turn};
use serde_json::{Value, json};

fn head() -> RequestHead {
    RequestHead {
        model: "test-model".to_string(),
        max_completion_tokens: 16384,
        reasoning_effort: "low".to_string(),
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
        let _ = std::fs::remove_dir_all(&self.0);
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

/// A fresh folder of this test under the target's temporary one: the name
/// carries the nanoseconds of the clock, so an old run that left a folder
/// behind never collides, and the folder goes away when the test ends.
fn folder(name: &str) -> TempFolder {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "newest-note-{name}-{}-{}-{nanos}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("the test folder is created");
    TempFolder::new(dir.canonicalize().expect("the test folder is there"))
}

type Shared = Rc<RefCell<Notebook>>;

fn writer(cwd: &Path, notebook: Option<Shared>) -> SessionWriter {
    let mut writer = SessionWriter::open(WriterOptions {
        sessions_root: Some(&cwd.join("sessions")),
        cwd,
        model: "test-model",
        reasoning_effort: "low",
        max_completion_tokens: 16384,
        session_id: None,
    });
    writer.set_notebook(notebook);
    writer
}

fn call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments: arguments.to_string(),
    }
}

/// The texts of a request's user messages.
fn user_messages(request: &str) -> Vec<String> {
    let request: Value = serde_json::from_str(request).expect("the request is JSON");
    let messages = request["messages"].as_array().expect("messages").iter();
    messages
        .filter(|message| message["role"] == "user")
        .map(|message| message["content"].as_str().expect("text").to_string())
        .collect()
}

/// The lines the notes must end with when the user's newest message has no
/// assistant reply after it yet (the incident's wording, built here on its
/// own): the newest text quoted as it is, cut to its first 400 characters.
fn expected_suffix(newest: &str) -> String {
    const NEWEST_MAX_CHARS: usize = 400;
    let cut: String = newest.chars().take(NEWEST_MAX_CHARS).collect();
    format!(
        "The user's newest message came right before these notes. \
Answer that message now; older requests above are not the current one. It says:\n\"{cut}\""
    )
}

enum Scripted {
    Turn(Turn),
    Error(String),
}

struct ScriptModel {
    script: VecDeque<Scripted>,
    /// Every request the model received, in order.
    requests: Vec<String>,
}

impl Model for ScriptModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.requests.push(request.to_string());
        match self.script.pop_front() {
            Some(Scripted::Turn(turn)) => Ok(turn),
            Some(Scripted::Error(error)) => Err(error),
            None => panic!("the model script ran out"),
        }
    }
}

struct ScriptSummarizer {
    replies: VecDeque<String>,
    /// Every request the summarizer received, in order.
    requests: Vec<String>,
}

impl ScriptSummarizer {
    fn new(replies: &[&str]) -> Self {
        ScriptSummarizer {
            replies: replies.iter().map(|text| text.to_string()).collect(),
            requests: Vec::new(),
        }
    }
}

impl Summarizer for ScriptSummarizer {
    fn summarize(&mut self, request: &str) -> Result<Turn, String> {
        self.requests.push(request.to_string());
        let text = self.replies.pop_front().ok_or("no summary left")?;
        Ok(Turn {
            content: vec![Block::Text(text)],
            stop_reason: "stop".to_string(),
            usage: Value::Null,
        })
    }
}

fn usage(input: i64, output: i64) -> Value {
    json!({
        "inputTokens": input,
        "cacheReadTokens": 0,
        "outputTokens": output,
        "totalTokens": input + output,
    })
}

fn read_step(id: &str, file: &str, input_tokens: i64) -> Scripted {
    let call = call(id, "read", json!({"file_path": file}));
    Scripted::Turn(Turn {
        content: vec![Block::ToolCall {
            id: call.id,
            name: call.name,
            arguments: call.arguments,
        }],
        stop_reason: "toolUse".to_string(),
        usage: usage(input_tokens, 0),
    })
}

fn finish_step(text: &str, input_tokens: i64) -> Scripted {
    Scripted::Turn(Turn {
        content: vec![Block::Text(text.to_string())],
        stop_reason: "stop".to_string(),
        usage: usage(input_tokens, 0),
    })
}

/// The server's context-window rejection, in the shape Basalt returns it.
const LENGTH_REJECTION: &str = "HTTP 400: request exceeds the context window: prompt (300000 tokens) leaves no room to answer in the context (131072); requests are never truncated";

/// A summary with a findings block: the notebook delivers it, so the notes
/// of the position are there to carry the suffix.
const SUMMARY: &str = "the summary\n\n<findings>\n- OPEN: is b.rs used?\n</findings>";

/// The opening of a fresh session's turn 1: the task the user typed, and the
/// two harness messages. Only the task is a message of the user's.
fn opening() -> Vec<OpeningMessage> {
    vec![
        OpeningMessage { text: "the task".to_string(), kind: "user" },
        OpeningMessage { text: "the context".to_string(), kind: "runtime-context" },
        OpeningMessage { text: "the time".to_string(), kind: "time-context" },
    ]
}

fn opened_conversation() -> Conversation {
    let mut conversation = Conversation::new(&head());
    for message in &opening() {
        conversation.push(&Message::User(message.text.clone()));
    }
    conversation
}

fn write_source(cwd: &Path, name: &str) {
    let body: String = (1..=20).map(|n| format!("fn {}{n}() {{}}\n", &name[..1])).collect();
    std::fs::write(cwd.join(name), body).expect("the source is written");
}

/// The incident's turn pair: turn 1 reads one file and finishes, both priced,
/// and never compacts — it leaves the history and the priced basis. Turn 2
/// carries that basis over the trigger, so its first request is compacted
/// before it goes out, and the user's newest message — the prompt that opened
/// turn 2 — must ride the notes.
struct TurnPair {
    live: Conversation,
    /// Turn 2's model requests, in order.
    requests: Vec<String>,
    summary_requests: Vec<String>,
    log: PathBuf,
    prompt: String,
}

fn run_turn_pair(cwd: &Path) -> TurnPair {
    write_source(cwd, "a.rs");
    let notebook = Rc::new(RefCell::new(Notebook::new(cwd)));
    let mut log = writer(cwd, Some(Rc::clone(&notebook)));
    let opening = opening();
    let mut live = opened_conversation();
    // Turn 1: the trigger stays above every estimate the turn can reach —
    // one small read and a priced finish — so the turn ends with the history
    // and the basis, and no compaction. The finish reply is long on purpose:
    // the tail walk of turn 2 must reach its budget on the reply itself, or
    // it rounds back to the first message after the opening and nothing
    // compacts.
    let mut model = ScriptModel {
        script: VecDeque::from([
            read_step("r1", "a.rs", 30_000),
            finish_step(&"z".repeat(1_250), 30_000),
        ]),
        requests: Vec::new(),
    };
    let mut summarizer = ScriptSummarizer::new(&[]);
    let mut compactor = Compactor::new(opening.len(), 60_000).with_notebook(Some(notebook.clone()));
    let mut ledger = UserLedger::new();
    run_logged_compacting(
        &mut live,
        &mut model,
        &mut LocalTools::new(cwd.to_path_buf()),
        10,
        1,
        &opening,
        &mut log,
        Some(&mut ledger),
        &mut compactor,
        &mut summarizer,
    )
    .expect("turn 1 ends");
    assert!(summarizer.requests.is_empty(), "turn 1 never compacts");
    let basis = compactor.last_basis().expect("turn 1 priced a basis");
    // Turn 2: the basis carries the session's real prompt tokens over the
    // trigger, so the turn's first request is compacted before it goes out.
    let prompt = "Do not run any tool. Answer with one word: ready".to_string();
    live.push(&Message::User(prompt.clone()));
    let opening_two = vec![OpeningMessage { text: prompt.clone(), kind: "user" }];
    let mut model = ScriptModel {
        script: VecDeque::from([finish_step("ready", 100)]),
        requests: Vec::new(),
    };
    let mut summarizer = ScriptSummarizer::new(&[SUMMARY]);
    let mut compactor = Compactor::new(opening.len(), 12_000)
        .with_notebook(Some(notebook.clone()))
        .with_basis(basis);
    assert!(
        compactor.estimate(&live).expect("the basis prices the turn") > 12_000.0,
        "the turn's first request must be above the trigger"
    );
    run_logged_compacting(
        &mut live,
        &mut model,
        &mut LocalTools::new(cwd.to_path_buf()),
        10,
        2,
        &opening_two,
        &mut log,
        Some(&mut ledger),
        &mut compactor,
        &mut summarizer,
    )
    .expect("turn 2 ends");
    TurnPair {
        live,
        requests: model.requests,
        summary_requests: summarizer.requests,
        log: log.path().expect("the log is open").to_path_buf(),
        prompt,
    }
}

/// Test 1: a turn whose first request is compacted — the last message of the
/// request the model receives ends with the user's newest text.
#[test]
fn a_compaction_at_the_start_of_a_turn_ends_the_notes_with_the_newest_message() {
    let cwd = folder("turn-start");
    let run = run_turn_pair(&cwd);
    assert_eq!(run.requests.len(), 1, "the compacted request is the turn's only call");
    assert_eq!(run.summary_requests.len(), 1, "the compaction asked for one summary");
    let request = &run.requests[0];
    assert!(request.contains(CHECKPOINT_PREAMBLE), "the checkpoint is there");
    let messages = user_messages(request);
    let last = messages.last().expect("a last user message");
    assert!(last.starts_with(NOTEBOOK_HEAD), "the notes end the conversation: {last}");
    assert!(
        last.ends_with(&format!("\n\n{}", expected_suffix(&run.prompt))),
        "the notes name the newest message: {last}"
    );
    assert!(last.contains(&format!("\"{}\"", run.prompt)), "the message is quoted as it is");
}

/// Test 2: the same after a length rejection — the request goes out (no basis
/// yet prices it), the server refuses it, the conversation is shortened, and
/// the retried request's last message ends with the user's newest text, cut
/// to its first 400 characters.
#[test]
fn the_length_rejection_retry_ends_the_notes_with_the_newest_message() {
    let cwd = folder("rejection");
    write_source(&cwd, "a.rs");
    let notebook = Rc::new(RefCell::new(Notebook::new(&cwd)));
    let mut log = writer(&cwd, Some(notebook.clone()));
    // The conversation of a late turn: the opening, a past group with a big
    // result, and the user's newest message — a message over the 400-character
    // cut, so the quoted text is the cut itself.
    let prompt = "x".repeat(450);
    let mut live = opened_conversation();
    live.push(&Message::Assistant {
        content: Some("working".to_string()),
        reasoning_content: String::new(),
        tool_calls: vec![call("h1", "read", json!({"file_path": "a.rs"}))],
    });
    live.push(&Message::ToolResult {
        content: format!("RESULT-h1-{}", "x".repeat(4_000)),
        tool_call_id: "h1".to_string(),
    });
    live.push(&Message::User(prompt.clone()));
    let opening_two = vec![OpeningMessage { text: prompt.clone(), kind: "user" }];
    // A fresh compactor, no basis: the first request goes out and the server
    // refuses it for length.
    let mut model = ScriptModel {
        script: VecDeque::from([
            Scripted::Error(LENGTH_REJECTION.to_string()),
            finish_step("ready", 100),
        ]),
        requests: Vec::new(),
    };
    let mut summarizer = ScriptSummarizer::new(&[SUMMARY]);
    let mut compactor = Compactor::new(3, 12_000).with_notebook(Some(notebook));
    let mut ledger = UserLedger::new();
    run_logged_compacting(
        &mut live,
        &mut model,
        &mut LocalTools::new(cwd.to_path_buf()),
        10,
        2,
        &opening_two,
        &mut log,
        Some(&mut ledger),
        &mut compactor,
        &mut summarizer,
    )
    .expect("the turn ends");
    assert_eq!(model.requests.len(), 2, "the refused request and its retry");
    assert_eq!(summarizer.requests.len(), 1, "the shortening asked for one summary");
    assert!(model.requests[1].contains(CHECKPOINT_PREAMBLE), "the checkpoint is there");
    let messages = user_messages(&model.requests[1]);
    let last = messages.last().expect("a last user message");
    assert!(last.starts_with(NOTEBOOK_HEAD), "the notes end the conversation: {last}");
    assert!(
        last.ends_with(&format!("\n\n{}", expected_suffix(&prompt))),
        "the notes name the newest message: {last}"
    );
    // The cut: the first 400 characters, quoted as they are.
    assert!(last.contains(&format!("\"{}\"", "x".repeat(400))), "the first 400 characters are quoted");
    assert!(!last.contains(&"x".repeat(401)), "the quote stops at 400 characters");
}

/// Test 3: a compaction in the middle of a turn — the model has replied since
/// the user's newest message, so the notes are byte-identical to before the
/// incident: delivered as they always were, with no suffix.
#[test]
fn a_compaction_in_the_middle_of_a_turn_leaves_the_notes_as_they_were() {
    let cwd = folder("mid-turn");
    for name in ["a.rs", "b.rs", "c.rs"] {
        write_source(&cwd, name);
    }
    let notebook = Rc::new(RefCell::new(Notebook::new(&cwd)));
    let mut log = writer(&cwd, Some(notebook.clone()));
    let opening = opening();
    let mut live = opened_conversation();
    // One turn: three reads — the third priced at 3,000 input tokens — and a
    // finish. The fourth step's pre-call check is above the trigger of 2,000,
    // so the compaction lands mid-turn, after the model has replied.
    let mut model = ScriptModel {
        script: VecDeque::from([
            read_step("r1", "a.rs", 100),
            read_step("r2", "b.rs", 100),
            read_step("r3", "c.rs", 3_000),
            finish_step("done", 100),
        ]),
        requests: Vec::new(),
    };
    let mut summarizer = ScriptSummarizer::new(&[SUMMARY]);
    let mut compactor = Compactor::new(opening.len(), 2_000).with_notebook(Some(notebook));
    let mut ledger = UserLedger::new();
    run_logged_compacting(
        &mut live,
        &mut model,
        &mut LocalTools::new(cwd.to_path_buf()),
        10,
        1,
        &opening,
        &mut log,
        Some(&mut ledger),
        &mut compactor,
        &mut summarizer,
    )
    .expect("the turn ends");
    assert_eq!(model.requests.len(), 4, "three reads and the finish");
    assert_eq!(summarizer.requests.len(), 1, "the compaction asked for one summary");
    let request = &model.requests[3];
    assert!(request.contains(CHECKPOINT_PREAMBLE), "the checkpoint is there");
    let messages = user_messages(request);
    let last = messages.last().expect("a last user message");
    assert!(last.starts_with(NOTEBOOK_HEAD), "the notes are delivered as they always were: {last}");
    assert!(!last.contains("The user's newest message"), "the notes carry no suffix: {last}");
    assert!(!last.contains("It says:"), "the notes carry no suffix: {last}");
}

/// Test 4: a reopened session replays test 1 byte-identical — the log keeps
/// the exact text that was sent, suffix and all.
#[test]
fn a_reopened_session_replays_the_compacted_turn_byte_identically() {
    let cwd = folder("replay");
    let mut run = run_turn_pair(&cwd);
    let replay = replay_log(&run.log).expect("the log replays");
    let mut resumed = Conversation::new(&head());
    for message in &replay.messages {
        resumed.push(message);
    }
    assert_eq!(
        resumed.request(),
        run.live.request(),
        "the reopened session replays the same conversation"
    );
    let messages = user_messages(&resumed.request());
    let last = messages.last().expect("a last user message");
    assert!(
        last.ends_with(&format!("\n\n{}", expected_suffix(&run.prompt))),
        "the replayed notes carry the exact text that was sent: {last}"
    );
}