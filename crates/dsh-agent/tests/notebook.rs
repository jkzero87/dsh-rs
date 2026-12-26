//! The notebook at the seams its design names (2026-12-24): what the map
//! says, when it is delivered, what stays byte-identical without it, and what
//! a resumed session rebuilds.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use dsh_agent::agent_loop::{Model, SessionLog, run_logged_compacting};
use dsh_agent::compaction::{
    CHECKPOINT_PREAMBLE, CompactNow, Compactor, Summarizer, USER_MESSAGES_HEADING, UserLedger,
};
use dsh_agent::conversation::Conversation;
use dsh_agent::live::OpeningMessage;
use dsh_agent::local_tools::LocalTools;
use dsh_agent::notebook::{NOTEBOOK_HEAD, NOTEBOOK_KIND, NOTEBOOK_MAX_CHARS, Notebook, symbols};
use dsh_agent::session_log::{SessionWriter, WriterOptions};
use dsh_agent::session_store::{opening_count, replay_log};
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
        "notebook-{name}-{}-{}-{nanos}",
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
    ToolCall { id: id.to_string(), name: name.to_string(), arguments: arguments.to_string() }
}

/// Logs one call and its result, as the loop does.
fn log_call(log: &mut SessionWriter, name: &str, arguments: Value, result: &str) {
    log.step_start(1, 1);
    log.tool_call(1, 1, &call("c", name, arguments));
    log.tool_result(1, 1, "c", result, false);
}

fn log_summary(log: &mut SessionWriter) {
    log.compaction_summary("id", "summary", 0, 0, 1, 1, &Value::Null, "");
}

struct ScriptModel {
    script: VecDeque<Turn>,
    requests: Vec<String>,
}

impl Model for ScriptModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.requests.push(request.to_string());
        self.script.pop_front().ok_or("the script ended".to_string())
    }
}

struct ScriptSummarizer {
    replies: VecDeque<String>,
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

fn reply(blocks: Vec<Block>, input_tokens: i64) -> Turn {
    Turn {
        content: blocks,
        stop_reason: "stop".to_string(),
        usage: json!({"inputTokens": input_tokens, "cacheReadTokens": 0, "outputTokens": 1}),
    }
}

fn read_step(id: &str, file: &str, input_tokens: i64) -> Turn {
    let call = call(id, "read", json!({"file_path": file}));
    let block = Block::ToolCall { id: call.id, name: call.name, arguments: call.arguments };
    reply(vec![block], input_tokens)
}

const SUMMARY: &str = "the summary\n\n<findings>\n- `a.rs` `a7`: empty, so nothing calls it\n- OPEN: is b.rs used?\n</findings>";

struct Run {
    live: Conversation,
    requests: Vec<String>,
    summary_requests: Vec<String>,
    log: PathBuf,
    notebook: Option<Shared>,
}

/// One turn that reads three files; the third reply reports `input_tokens`,
/// so the fourth step compacts when that is above the trigger of 2,000.
fn run_session(cwd: &Path, input_tokens: i64, on: bool) -> Run {
    for name in ["a.rs", "b.rs", "c.rs"] {
        let body: String = (1..=60).map(|n| format!("fn {}{n}() {{}}\n", &name[..1])).collect();
        std::fs::write(cwd.join(name), body).expect("the source is written");
    }
    let notebook = on.then(|| Rc::new(RefCell::new(Notebook::new(cwd))));
    let mut log = writer(cwd, notebook.clone());
    let opening = [
        OpeningMessage { text: "the task".to_string(), kind: "user" },
        OpeningMessage { text: "the context".to_string(), kind: "runtime-context" },
    ];
    let mut live = Conversation::new(&head());
    for message in &opening {
        live.push(&Message::User(message.text.clone()));
    }
    let mut model = ScriptModel {
        script: VecDeque::from([
            read_step("r1", "a.rs", 100),
            read_step("r2", "b.rs", 100),
            read_step("r3", "c.rs", input_tokens),
            reply(vec![Block::Text("done".to_string())], 100),
        ]),
        requests: Vec::new(),
    };
    let mut summarizer = ScriptSummarizer::new(&[SUMMARY]);
    let mut compactor = Compactor::new(opening.len(), 2_000).with_notebook(notebook.clone());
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
    let path = log.path().expect("the log is open").to_path_buf();
    Run {
        live,
        requests: model.requests,
        summary_requests: summarizer.requests,
        log: path,
        notebook,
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

#[test]
fn the_scanner_finds_the_symbols_and_landmarks_of_a_real_file() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/src/main.rs");
    let content = std::fs::read_to_string(&path).expect("app/src/main.rs is there");
    let lines: Vec<&str> = content.lines().collect();
    let found = symbols(&path, &content);
    for symbol in &found {
        let words: Vec<&str> = symbol.label.split(' ').collect();
        let line = lines[symbol.line - 1];
        assert!(words.iter().all(|word| line.contains(word)), "{symbol:?}: {line}");
    }
    let render = found
        .iter()
        .filter(|symbol| symbol.label == "fn render")
        .map(|symbol| symbol.line)
        .max_by_key(|start| {
            let after = found.iter().filter(|symbol| symbol.line > *start);
            after.take_while(|symbol| symbol.label.starts_with("let ")).count()
        })
        .expect("main.rs has a render function");
    let landmarks = found
        .iter()
        .filter(|symbol| symbol.line > render)
        .take_while(|symbol| symbol.label.starts_with("let "))
        .count();
    assert!(landmarks >= 10, "the long render lists its lets: {landmarks}");
    // A method without a body is no long function: nothing below it is its own,
    // and no line comes twice.
    let lets: String = (0..250).map(|n| format!("        let v{n} = 0;\n")).collect();
    let source = format!(
        "trait T {{\n    fn one(\n        &self,\n    );\n    fn two(&self);\n    fn long() {{\n{lets}    }}\n}}\n"
    );
    let found = symbols(Path::new("x.rs"), &source);
    let labels: Vec<&str> = found.iter().take(5).map(|symbol| symbol.label.as_str()).collect();
    assert_eq!(labels, ["trait T", "fn one", "fn two", "fn long", "let v0"]);
    assert_eq!(found.len(), 4 + 250);
    let python = symbols(Path::new("x.py"), "class A:\n    async def b(self):\n        pass\n");
    assert_eq!(python.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["class A", "def b"]);
    let markdown = symbols(Path::new("x.md"), "# One\n```\n# not\n```\n## Two\n");
    assert_eq!(markdown.iter().map(|s| s.line).collect::<Vec<_>>(), [1, 5]);
}

#[test]
fn the_symbols_carry_the_line_numbers_of_now() {
    let cwd = folder("lines");
    let file = cwd.join("a.rs");
    std::fs::write(&file, "fn first() {}\n\nfn second() {}\nfn unseen() {}\n").unwrap();
    let notebook = Rc::new(RefCell::new(Notebook::new(&cwd)));
    let mut log = writer(&cwd, Some(Rc::clone(&notebook)));
    log_call(&mut log, "bash", json!({"command": "sed -n '1,4p' a.rs"}), "fn first() {}\n...");
    log_call(&mut log, "edit", json!({"file_path": "a.rs", "old_string": "x"}), "updated");
    std::fs::write(&file, "// new\nfn first() {}\n\nfn second() {}\nfn unseen() {}\n").unwrap();
    assert!(notebook.borrow().delivery().is_none(), "nothing is due without a compaction");
    log_summary(&mut log);
    let text = notebook.borrow().delivery().expect("a compaction makes it due");
    assert!(text.starts_with(NOTEBOOK_HEAD));
    assert!(text.ends_with("- a.rs (edited) lines 1-4\n  2 fn first, 4 fn second"), "{text}");
    // Gone and binary files leave the map.
    std::fs::write(&file, b"\0\x01").unwrap();
    assert!(notebook.borrow().delivery().is_none());
}

/// A file of 400 functions, `fn long_name_of_function_NNN` on line NNN.
fn many_functions() -> String {
    (1..=400).map(|n| format!("fn long_name_of_function_{n:03}() {{ {n}; }}\n")).collect()
}

#[test]
fn a_file_with_many_symbols_shows_the_ones_last_used() {
    let cwd = folder("recent");
    std::fs::write(cwd.join("a.rs"), many_functions()).unwrap();
    let notebook = Rc::new(RefCell::new(Notebook::new(&cwd)));
    let mut log = writer(&cwd, Some(Rc::clone(&notebook)));
    for range in ["1,200", "380,400"] {
        let command = format!("sed -n '{range}p' a.rs");
        log_call(&mut log, "bash", json!({"command": command}), "fn");
    }
    let render = || notebook.borrow().render(true).expect("there is a map").text;
    let has = |text: &str, n: usize| text.contains(&format!("{n} fn long_name_of_function_{n:03}"));
    let text = render();
    assert!((380..=400).all(|n| has(&text, n)), "{text}");
    // The room that is left goes to the older range, and line order stays.
    assert!(has(&text, 1) && !has(&text, 100), "{text}");
    assert!(text.find("1 fn long").unwrap() < text.find("380 fn long").unwrap());
    // Read again, the top is the most recent range.
    log_call(&mut log, "bash", json!({"command": "sed -n '1,200p' a.rs"}), "fn");
    assert!(!has(&render(), 380));
}

#[test]
fn an_edit_is_the_most_recent_place_when_its_text_occurs_once() {
    let cwd = folder("edit-place");
    let file = cwd.join("a.rs");
    std::fs::write(&file, many_functions()).unwrap();
    let notebook = Rc::new(RefCell::new(Notebook::new(&cwd)));
    let mut log = writer(&cwd, Some(Rc::clone(&notebook)));
    let edit = json!({"file_path": "a.rs", "old_string": "x", "new_string": "{ 300; }"});
    log_call(&mut log, "edit", edit, "updated");
    log_call(&mut log, "bash", json!({"command": "sed -n '1,200p' a.rs"}), "fn");
    let render = || notebook.borrow().render(true).expect("there is a map").text;
    assert!(render().contains("300 fn long_name_of_function_300"), "{}", render());
    // Moved by later lines, it is found where it is now.
    std::fs::write(&file, format!("// top\n{}", many_functions())).unwrap();
    assert!(render().contains("301 fn long_name_of_function_300"), "{}", render());
    // Twice in the file: no guess.
    std::fs::write(&file, format!("{}// {{ 300; }}\n", many_functions())).unwrap();
    assert!(!render().contains("function_300"), "{}", render());
    // Inside a function it brings the function it sits in.
    std::fs::write(&file, "fn one() {}\nfn two() {\n    { 300; }\n}\n").unwrap();
    assert!(render().contains("2 fn two"), "{}", render());
}

#[test]
fn a_large_map_drops_whole_files_from_the_end_and_counts_them() {
    let cwd = folder("limit");
    let notebook = Rc::new(RefCell::new(Notebook::new(&cwd)));
    let mut log = writer(&cwd, Some(Rc::clone(&notebook)));
    let long = "f".repeat(60);
    for n in 0..150 {
        let name = format!("{long}{n:03}.rs");
        std::fs::write(cwd.join(&name), "fn one() {}\nfn two() {}\n").unwrap();
        log_call(&mut log, "bash", json!({"command": format!("cat {name}")}), "fn one() {}");
    }
    log_call(&mut log, "edit", json!({"file_path": format!("{long}000.rs")}), "updated");
    let rendered = notebook.borrow().render(true).expect("there is a map");
    assert!(rendered.text.chars().count() <= NOTEBOOK_MAX_CHARS);
    let kept = rendered.files.len();
    let left_out = format!("({} more files left out, the least recent ones)", 150 - kept);
    assert!(kept > 80 && rendered.text.ends_with(&left_out), "{kept} files kept");
    // The edited file first, then the most recent ones.
    assert!(rendered.files[0].ends_with(format!("{long}000.rs")));
    assert!(rendered.files[1].ends_with(format!("{long}149.rs")));
}

/// Trap 1: a message the engine wrote, sitting in the tail, is not one of the
/// user's. Before the fix every one of them pushed a real message out of the
/// verbatim block.
#[test]
fn injected_messages_in_the_tail_do_not_cost_a_user_message() {
    let filler = |size: usize| Message::Assistant {
        content: Some("x".repeat(size)),
        reasoning_content: String::new(),
        tool_calls: Vec::new(),
    };
    for injected in [
        "<system-reminder>\nAn open task list\n</system-reminder>",
        "You are repeating the exact same tool call",
        NOTEBOOK_HEAD,
    ] {
        let mut conversation = Conversation::new(&head());
        let mut ledger = UserLedger::new();
        for (turn, text) in ["the task", "second prompt", "third prompt"].iter().enumerate() {
            conversation.push(&Message::User(text.to_string()));
            ledger.push(turn as u64 + 1, text);
            conversation.push(&filler(if turn == 2 { 100 } else { 4_000 }));
        }
        conversation.push(&Message::User(injected.to_string()));
        conversation.push(&filler(700));
        let cwd = folder("trap1");
        let result = Compactor::new(1, 2_000).compact_now(
            &mut conversation,
            &mut ScriptSummarizer::new(&["the summary"]),
            &mut writer(&cwd, None),
            3,
            Some(&mut ledger),
            None,
        );
        assert!(matches!(result, CompactNow::Done { .. }), "{result:?}");
        let messages = user_messages(conversation.request());
        let checkpoint = &messages[1];
        assert!(checkpoint.starts_with(CHECKPOINT_PREAMBLE));
        let block = checkpoint.split(USER_MESSAGES_HEADING).nth(1).expect("the block is there");
        assert_eq!(block, "\n\n1. (turn 2) second prompt", "with {injected:?} in the tail");
        assert_eq!(messages[2..], ["third prompt", injected]);
    }
}

/// Trap 2: a checkpoint and a notebook message are nothing new to compact.
#[test]
fn a_second_compact_finds_nothing_behind_a_checkpoint_and_a_notebook() {
    let mut conversation = Conversation::new(&head());
    for text in ["the task", CHECKPOINT_PREAMBLE, NOTEBOOK_HEAD] {
        conversation.push(&Message::User(text.to_string()));
    }
    conversation.push(&Message::Assistant {
        content: Some("x".repeat(9_000)),
        reasoning_content: String::new(),
        tool_calls: Vec::new(),
    });
    let mut summarizer = ScriptSummarizer::new(&[]);
    let cwd = folder("trap2");
    let result = Compactor::new(1, 2_000).compact_now(
        &mut conversation,
        &mut summarizer,
        &mut writer(&cwd, None),
        1,
        None,
        None,
    );
    assert!(matches!(result, CompactNow::NothingToCompact), "{result:?}");
    assert!(summarizer.requests.is_empty());
}

#[test]
fn without_a_compaction_or_with_the_switch_off_no_byte_changes() {
    let cwd = folder("identical");
    let on = run_session(&cwd, 100, true);
    let off = run_session(&cwd, 100, false);
    assert_eq!(on.requests.len(), 4);
    assert_eq!(on.requests, off.requests);

    // With a compaction and the switch off: the summary asks what it always
    // asked, and nothing follows the retained tail.
    let off = run_session(&cwd, 3_000, false);
    assert_eq!(off.summary_requests.len(), 1);
    let asked = user_messages(&off.summary_requests[0]);
    let instruction = asked.last().expect("the instruction is there");
    assert!(instruction.starts_with(dsh_agent::compaction::COMPACTION_INSTRUCTION));
    assert!(!instruction.contains("<findings>"));
    let after = user_messages(&off.requests[3]);
    assert_eq!(after.len(), 3, "the opening and the checkpoint: {after:?}");
    assert!(after[2].contains(SUMMARY), "the summary stays as it came");
    // With it on, the findings leave the checkpoint (trap 5) and one message
    // goes to the end.
    let on = run_session(&cwd, 3_000, true);
    assert!(on.summary_requests[0].contains("<findings>"));
    let messages = user_messages(&on.requests[3]);
    assert_eq!(messages.len(), 4);
    assert!(messages[2].contains("<compacted-summary>the summary</compacted-summary>"));
    assert_eq!(on.requests[3].matches("nothing calls it").count(), 1);
    assert!(messages[3].starts_with(NOTEBOOK_HEAD), "{}", messages[3]);
    for file in ["a.rs", "b.rs", "c.rs"] {
        assert!(messages[3].contains(&format!("- {file} lines 1-60\n")), "{}", messages[3]);
    }
}

#[test]
fn findings_stay_word_for_word_and_say_when_their_file_changed() {
    let cwd = folder("findings");
    std::fs::create_dir(cwd.join("src")).unwrap();
    std::fs::write(cwd.join("src/a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(cwd.join("b.rs"), "fn b() {}\n").unwrap();
    let notebook = Rc::new(RefCell::new(Notebook::new(&cwd)));
    let mut log = writer(&cwd, Some(Rc::clone(&notebook)));
    log_call(&mut log, "bash", json!({"command": "cat src/a.rs"}), "fn a() {}");
    let mut note = |lines: &[String]| {
        let record = notebook.borrow().findings_record(lines);
        log.compaction_findings("id", &record);
    };
    // The first is named by the end of its path only.
    let lines = ["- `a.rs:1` `a`: one", "- `b.rs` `b`: two", "- OPEN: three"].map(String::from);
    note(&lines);
    note(&lines[1..]);
    std::fs::write(cwd.join("src/a.rs"), "fn a() { b() }\n").unwrap();
    let text = notebook.borrow().render(true).expect("there is a message").text;
    let expected = "- `a.rs:1` `a`: one (file changed since this note)\n- `b.rs` `b`: two\n- OPEN: three\n\n";
    assert!(text.contains(&format!("in your own words:\n{expected}")), "{text}");
    // Many findings: the newest stay, the rest is counted, the map keeps room.
    let many: Vec<String> = (0..60).map(|n| format!("- {n} {}", "y".repeat(200))).collect();
    note(&many);
    let text = notebook.borrow().render(true).expect("there is a message").text;
    assert!(text.chars().count() <= NOTEBOOK_MAX_CHARS);
    assert!(text.contains("older findings left out)") && text.contains("- 59 yyy"));
    assert!(!text.contains("- 0 yyy") && text.contains("- src/a.rs lines 1-1"));
}

#[test]
fn a_resumed_session_rebuilds_the_same_request_and_the_same_notebook() {
    let cwd = folder("resume");
    let mut run = run_session(&cwd, 3_000, true);
    let replay = replay_log(&run.log).expect("the log replays");
    let mut resumed = Conversation::new(&head());
    for message in &replay.messages {
        resumed.push(message);
    }
    assert!(run.live.request().contains(NOTEBOOK_HEAD));
    assert!(run.live.request().contains("- OPEN: is b.rs used?"));
    assert_eq!(resumed.request(), run.live.request());

    // Trap 3: the notebook is neither typed by the user nor an opening.
    assert_eq!(replay.kinds.iter().filter(|kind| *kind == NOTEBOOK_KIND).count(), 1);
    assert_eq!(replay.user_ledger.entries().len(), 1);
    assert_eq!(opening_count(&replay.kinds), 2);
    assert_eq!(opening_count(&["user".into(), NOTEBOOK_KIND.into()]), 1);

    // The next compaction finds the same notebook in both, the order the
    // ranges were used in included.
    let live = run.notebook.expect("the notebook is on");
    let render = |notebook: &Notebook| notebook.render(true).expect("there is a map").text;
    assert_eq!(render(&replay.notebook), render(&live.borrow()));
    assert_eq!(replay.notebook.due(), live.borrow().due());
}
