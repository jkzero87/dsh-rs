//! Forget by use (2026-12-24): what a prune lets go and what stays, how far it
//! goes, the cards, the thinking rule, and that a resume rebuilds every byte.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use dsh_agent::agent_loop::SessionLog;
use dsh_agent::compaction::{Compactor, MASK_MARKER, Summarizer, THOUGHT_MARKER};
use dsh_agent::conversation::Conversation;
use dsh_agent::forget::{CardKind, HARNESS_NOTE_LINE, NOTES_MODE, PRUNE_MESSAGE_MAX_CHARS};
use dsh_agent::notebook::{NOTEBOOK_HEAD, Notebook};
use dsh_agent::read_output::render_read;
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

/// These prunes are enough alone: a summary is a failure of the test.
struct NoSummary;

impl Summarizer for NoSummary {
    fn summarize(&mut self, _request: &str) -> Result<Turn, String> {
        panic!("no summary is due");
    }
}

/// A summarizer that replays scripted replies and records every request it
/// was asked with, so a test can see the note's request and know when the
/// summarizer was never called.
struct ScriptedSummary {
    replies: Vec<Result<Turn, String>>,
    requests: Vec<String>,
}

impl ScriptedSummary {
    fn new(replies: Vec<Result<Turn, String>>) -> Self {
        ScriptedSummary { replies, requests: Vec::new() }
    }
}

impl Summarizer for ScriptedSummary {
    fn summarize(&mut self, request: &str) -> Result<Turn, String> {
        self.requests.push(request.to_string());
        if self.replies.is_empty() {
            panic!("the note asked for more replies than scripted");
        }
        self.replies.remove(0)
    }
}

/// One reply that is only a findings block, the shape the note asks for.
fn findings_turn(lines: &[&str]) -> Turn {
    let mut text = String::new();
    text.push_str("<findings>\n");
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str("</findings>");
    Turn { content: vec![Block::Text(text)], stop_reason: "stop".to_string(), usage: Value::Null }
}

/// One session at one token per byte: the log and the conversation get the
/// same messages, as the loop gives them. The folder goes away when the
/// session ends, also when the test fails.
struct Session {
    cwd: PathBuf,
    live: Conversation,
    log: SessionWriter,
    notebook: Rc<RefCell<Notebook>>,
    steps: u64,
    _folder: TempFolder,
}

/// A temp folder that removes itself when it is dropped, even on failure.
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

impl std::fmt::Debug for TempFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

impl Session {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos();
        let cwd = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "forget-{name}-{}-{}-{nanos}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&cwd).expect("the test folder is created");
        let cwd = cwd.canonicalize().expect("the test folder is there");
        let mut log = SessionWriter::open(WriterOptions {
            sessions_root: Some(&cwd.join("sessions")),
            cwd: &cwd,
            model: "test-model",
            reasoning_effort: "low",
            max_completion_tokens: 16384,
            session_id: None,
        });
        let notebook = Rc::new(RefCell::new(Notebook::new(&cwd)));
        log.set_notebook(Some(Rc::clone(&notebook)));
        log.turn_start(1);
        let mut live = Conversation::new(&head());
        log.user_message(1, "the task", "user");
        live.push(&Message::User("the task".to_string()));
        let folder = TempFolder::new(cwd.clone());
        Session {
            cwd,
            live,
            log,
            notebook,
            steps: 0,
            _folder: folder,
        }
    }

    /// One reply that thinks and calls a tool, and the tool's result.
    fn step(&mut self, thought: &str, name: &str, arguments: Value, result: &str) {
        self.steps += 1;
        let id = format!("call-{}", self.steps);
        let call = ToolCall { id: id.clone(), name: name.to_string(), arguments: arguments.to_string() };
        let mut content = vec![Block::Reasoning(thought.to_string())];
        content.push(Block::ToolCall {
            id: id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        });
        let reply = Turn { content, stop_reason: "tool_calls".to_string(), usage: Value::Null };
        self.log.step_start(1, self.steps);
        self.log.assistant_message(1, self.steps, &reply);
        self.log.tool_call(1, self.steps, &call);
        self.log.tool_result(1, self.steps, &id, result, false);
        self.live.push(&Message::Assistant {
            content: None,
            reasoning_content: thought.to_string(),
            tool_calls: vec![call],
        });
        self.live.push(&Message::ToolResult { content: result.to_string(), tool_call_id: id });
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.cwd.join(file), text).expect("the file is written");
    }

    fn read(&mut self, file: &str) {
        let path = self.cwd.join(file);
        let text = std::fs::read_to_string(&path).expect("the file is there");
        let path = path.to_string_lossy();
        let result = render_read(&path, file, &text, None, None).expect("the read is valid");
        self.step("", "read", json!({"file_path": file}), &result);
    }

    /// Ten small steps that hold a fifth of the conversation: more than the
    /// tail, and slow enough for the 75% target to hold.
    fn quiet_steps(&mut self) {
        let each = self.live.request().len() / 40;
        for _ in 0..10 {
            self.step("", "bash", json!({"command": "x".repeat(each)}), "ok");
        }
    }

    /// Prunes with a trigger just under what the conversation holds, and
    /// returns that trigger.
    fn prune_with(&mut self, compactor: impl Fn(Compactor) -> Compactor) -> f64 {
        let bytes = self.live.request().len();
        let mut compactor = compactor(Compactor::new(1, bytes as u64 - 1));
        let usage = json!({"inputTokens": bytes, "cacheReadTokens": 0, "outputTokens": 0});
        compactor.on_response(bytes, self.live.messages_end(), &usage);
        compactor
            .before_call(&mut self.live, &mut NoSummary, &mut self.log, 1, None)
            .expect("the prune is enough");
        assert!(compactor.conversation_changed());
        bytes as f64 - 1.0
    }

    fn prune(&mut self) -> f64 {
        let notebook = Rc::clone(&self.notebook);
        self.prune_with(|compactor| compactor.with_notebook(Some(Rc::clone(&notebook))))
    }

    /// Prunes with the notebook on, a fixed note coin and a scripted
    /// summarizer: the note path of [`Compactor::before_call`].
    fn prune_with_summarizer(&mut self, summarizer: &mut dyn Summarizer, notes: Option<bool>) {
        let bytes = self.live.request().len();
        let notebook = Rc::clone(&self.notebook);
        let mut compactor = Compactor::new(1, bytes as u64 - 1)
            .with_notebook(Some(Rc::clone(&notebook)))
            .with_notes(notes);
        let usage = json!({"inputTokens": bytes, "cacheReadTokens": 0, "outputTokens": 0});
        compactor.on_response(bytes, self.live.messages_end(), &usage);
        compactor
            .before_call(&mut self.live, summarizer, &mut self.log, 1, None)
            .expect("the prune is enough");
        assert!(compactor.conversation_changed());
    }

    fn messages(&mut self) -> Vec<Value> {
        let request: Value = serde_json::from_str(self.live.request()).expect("JSON");
        request["messages"].as_array().expect("messages")[1..].to_vec()
    }

    /// The results of the calls that read this file, oldest first.
    fn reads(&mut self, file: &str) -> Vec<String> {
        let path = format!("{}/{file}", self.cwd.display());
        let texts = self.messages().into_iter().filter(|message| message["role"] == "tool");
        let texts = texts.map(|message| message["content"].as_str().expect("text").to_string());
        texts.filter(|text| text.lines().next().is_some_and(|line| line.contains(&path))).collect()
    }

    /// The events of one type, from the log on disk.
    fn events(&self, ty: &str) -> Vec<Value> {
        let log = std::fs::read_to_string(self.log.path().expect("the log is open")).expect("a log");
        let events = log.lines().map(|line| serde_json::from_str::<Value>(line).expect("JSON"));
        events.filter(|event| event["type"] == ty).map(|mut event| event["data"].take()).collect()
    }

    /// One engine message at the end — a notebook delivery or a task-list
    /// reminder — logged with its kind as the loop logs it and pushed to the
    /// conversation, so the ledger knows from the logged event what it is.
    fn engine_message(&mut self, text: &str, kind: &str) {
        self.log.user_message(1, text, kind);
        self.live.push(&Message::User(text.to_string()));
    }

    /// One reply with several calls and their results, in order: the
    /// assistant message goes into the conversation first, then each result
    /// as its call runs. Each entry is `(name, arguments, result, is_error)`.
    fn calls(&mut self, thought: &str, calls: &[(&str, Value, &str, bool)]) {
        self.steps += 1;
        let step = self.steps;
        let mut blocks = vec![Block::Reasoning(thought.to_string())];
        let mut ids = Vec::new();
        let mut tool_calls = Vec::new();
        for (index, (name, arguments, _, _)) in calls.iter().enumerate() {
            let id = format!("call-{step}-{index}");
            blocks.push(Block::ToolCall {
                id: id.clone(),
                name: (*name).to_string(),
                arguments: arguments.to_string(),
            });
            ids.push(id);
            tool_calls.push(ToolCall {
                id: format!("call-{step}-{index}"),
                name: (*name).to_string(),
                arguments: arguments.to_string(),
            });
        }
        let reply = Turn { content: blocks, stop_reason: "tool_calls".to_string(), usage: Value::Null };
        self.log.step_start(1, step);
        self.log.assistant_message(1, step, &reply);
        self.live.push(&Message::Assistant {
            content: None,
            reasoning_content: thought.to_string(),
            tool_calls,
        });
        for (id, (name, arguments, result, is_error)) in ids.iter().zip(calls) {
            let logged = ToolCall {
                id: id.clone(),
                name: (*name).to_string(),
                arguments: arguments.to_string(),
            };
            self.log.tool_call(1, step, &logged);
            self.log.tool_result(1, step, id, result, *is_error);
            self.live
                .push(&Message::ToolResult { content: result.to_string(), tool_call_id: id.clone() });
        }
    }
}

/// `count` functions of ten lines, `fn {prefix}_NN`.
fn functions(prefix: &str, count: usize) -> String {
    let body = "    let value = compute(1, 2, 3);\n".repeat(8);
    (0..count).map(|n| format!("fn {prefix}_{n:02}() {{\n{body}}}\n")).collect()
}

fn is_card(text: &str) -> bool {
    text.starts_with("[card of an earlier read: ")
}

#[test]
fn copies_go_first_then_other_files_and_it_stops_at_the_target() {
    let mut session = Session::new("order");
    for file in ["work", "copy", "one", "two", "three", "four"] {
        session.write(&format!("{file}.rs"), &functions(file, 20));
    }
    for file in ["work.rs", "one.rs", "copy.rs", "two.rs", "three.rs", "copy.rs", "four.rs"] {
        session.read(file);
    }
    let edit = json!({"file_path": "work.rs", "old_string": "fn work_03() {", "new_string": "fn work_03() {"});
    session.step("", "edit", edit, "updated");
    session.quiet_steps();
    let trigger = session.prune();

    // The older copy, then the oldest of the files that are not worked on.
    let cards = |session: &mut Session, file: &str| -> Vec<bool> {
        session.reads(file).iter().map(|text| is_card(text)).collect()
    };
    assert_eq!(cards(&mut session, "copy.rs"), [true, false]);
    assert_eq!(cards(&mut session, "one.rs"), [true]);
    assert_eq!(cards(&mut session, "work.rs"), [false], "edited: it goes last");
    assert_eq!(cards(&mut session, "four.rs"), [false], "the target was reached before");
    // Under the target, by less than one of these files.
    let after = session.live.request().len() as f64;
    let file = functions("one", 20).len() as f64;
    assert!(after <= 0.75 * trigger && after > 0.75 * trigger - 1.3 * file, "{after} of {trigger}");
}

#[test]
fn a_function_the_model_named_stays_whole_and_the_rest_become_signatures() {
    let mut session = Session::new("used");
    session.write("a.rs", &functions("alpha", 99));
    session.read("a.rs");
    session.step("alpha_07 is the one to change", "bash", json!({"command": "true"}), "ok");
    session.quiet_steps();
    session.prune();
    let card = session.reads("a.rs").remove(0);
    assert!(is_card(&card), "{card}");
    assert!(card.lines().next().unwrap().contains("lines 1-990. Whole: lines 71-80."), "{card}");
    // Its ten lines, one line for each of the others, and the heading.
    assert_eq!(card.lines().count(), 10 + 98 + 1);
    assert!(card.contains("71: fn alpha_07() {\n72:     let value"));
    assert!(card.contains("\n61: fn alpha_06() {\n71: "));
}

#[test]
fn what_is_read_again_after_it_was_forgotten_stays_until_it_is_edited() {
    let mut session = Session::new("again");
    session.write("a.rs", &functions("alpha", 99));
    session.write("b.rs", &functions("beta", 99));
    session.read("a.rs");
    session.quiet_steps();
    session.prune();
    assert!(is_card(&session.reads("a.rs")[0]));
    // Read again, it outlasts a file read after it.
    session.read("a.rs");
    session.read("b.rs");
    session.quiet_steps();
    session.prune();
    assert!(is_card(&session.reads("b.rs")[0]));
    assert!(!is_card(&session.reads("a.rs")[1]), "pinned");
    // Written over, the pin is gone and nothing else holds it.
    session.step("", "write", json!({"file_path": "a.rs", "content": "new"}), "written");
    session.quiet_steps();
    session.prune();
    assert!(is_card(&session.reads("a.rs")[1]));
}

#[test]
fn when_all_is_in_use_the_least_recent_goes_and_a_fast_session_goes_deeper() {
    let mut session = Session::new("guard");
    session.write("a.rs", &functions("alpha", 40));
    session.read("a.rs");
    let named: Vec<String> = (0..40).map(|n| format!("alpha_{n:02}")).collect();
    // The last named are the first functions of the file.
    for name in named.iter().rev() {
        session.step(name, "bash", json!({"command": "true"}), "ok");
    }
    session.quiet_steps();
    let trigger = session.prune();
    let card = session.reads("a.rs").remove(0);
    assert!(card.contains("Whole: lines 1-"), "{card}");
    let batch = session.events("compaction/batch").remove(0);
    assert!(batch["usedLetGo"].as_u64().unwrap() > 0 && batch["pinnedLetGo"] == 0, "{batch}");
    assert_eq!(batch["targetShare"], 0.75);
    assert!(session.live.request().len() as f64 <= 0.75 * trigger);

    // Reads in the last ten steps: at 75% the next prune would come soon.
    for n in 0..12 {
        let file = format!("f{n}.rs");
        session.write(&file, &functions("gamma", 12));
        session.read(&file);
    }
    let trigger = session.prune();
    let batch = session.events("compaction/batch").remove(1);
    assert_eq!(batch["targetShare"], 0.65, "{batch}");
    assert_eq!(batch["stepsSinceLast"], 12);
    assert!(session.live.request().len() as f64 <= 0.65 * trigger);
}

#[test]
fn a_card_shows_whole_signatures_structs_enums_and_constants() {
    let mut session = Session::new("card");
    let filler = "    // what the body does\n".repeat(150);
    let source = format!(
        "use std::fmt;\n\npub const LIMIT: usize = 8_000;\n\n/// Doc.\n#[derive(Debug)]\npub struct Point {{\n    pub x: i64,\n    pub y: i64,\n}}\n\nenum Kind {{\n    One,\n    Two(u8),\n}}\n\nimpl Point {{\n    pub fn moved(\n        &self,\n        by: i64,\n    ) -> Self {{\n{filler}    }}\n}}\n"
    );
    session.write("a.rs", &source);
    session.read("a.rs");
    session.quiet_steps();
    session.prune();
    let card = session.reads("a.rs").remove(0);
    let (head, body) = card.split_once('\n').expect("a heading and a body");
    assert!(head.ends_with("Signatures only. For more, read only the lines you need]"), "{head}");
    assert_eq!(
        body,
        "3: pub const LIMIT: usize = 8_000;\n7: pub struct Point {\n8:     pub x: i64,\n9:     pub y: i64,\n10: }\n12: enum Kind {\n13:     One,\n14:     Two(u8),\n15: }\n17: impl Point {\n18:     pub fn moved(\n19:         &self,\n20:         by: i64,\n21:     ) -> Self {"
    );
}

/// A session with a card, a masked output and shortened thoughts.
fn mixed(name: &str) -> (Session, String) {
    let mut session = Session::new(name);
    let long = format!("{} The tests fail in parse. So I read it.", "I think about this. ".repeat(150));
    session.step("a short thought", "bash", json!({"command": "ls"}), "a.rs");
    session.step(&long, "bash", json!({"command": "echo \"é\\n\" | cat"}), &"out ".repeat(1_000));
    session.write("a.rs", &functions("alpha", 30));
    session.read("a.rs");
    session.quiet_steps();
    (session, long)
}

#[test]
fn a_long_old_thought_is_shortened_and_nothing_else_of_its_message() {
    let (mut session, long) = mixed("thinking");
    // One more long thought, inside the last ten steps.
    session.step(&long, "bash", json!({"command": "true"}), "ok");
    let before = session.messages();
    session.prune();
    let after = session.messages();
    assert_eq!(after[1], before[1], "a short thought stays");
    let thought = after[3]["reasoning_content"].as_str().expect("text");
    let end = thought.strip_prefix(THOUGHT_MARKER).expect("the marker opens it");
    assert!(long.ends_with(end) && end.starts_with("I think about this. "), "{end}");
    assert!(end.chars().count() <= 400);
    assert_eq!(after[3]["tool_calls"], before[3]["tool_calls"]);
    assert_eq!(after[3]["content"], before[3]["content"]);
    assert_eq!(after[after.len() - 2], before[before.len() - 2], "a recent thought stays");
    // The log keeps the original.
    assert_eq!(session.events("assistant/message")[1]["message"]["content"][0]["text"], long);
}

#[test]
fn keep_thinking_turns_off_only_the_thinking_rule() {
    let (mut session, long) = mixed("keep-thinking");
    let notebook = Rc::clone(&session.notebook);
    session.prune_with(|compactor| {
        compactor.with_notebook(Some(Rc::clone(&notebook))).with_keep_thinking(true)
    });
    assert_eq!(session.messages()[3]["reasoning_content"], long);
    assert!(is_card(&session.reads("a.rs")[0]));
}

#[test]
fn a_resume_rebuilds_every_byte_and_the_same_choice() {
    let (mut session, _) = mixed("resume");
    session.prune();
    let modes: Vec<Value> =
        session.events("compaction/prune").iter().map(|event| event["mode"].clone()).collect();
    for mode in ["thinking", "mask", "card"] {
        assert!(modes.contains(&json!(mode)), "{mode} in {modes:?}");
    }
    let rebuild = |session: &Session| {
        let replay = replay_log(session.log.path().expect("the log is open")).expect("it replays");
        let mut resumed = Conversation::new(&head());
        for message in &replay.messages {
            resumed.push(message);
        }
        (resumed, replay.notebook)
    };
    let (mut resumed, notebook) = rebuild(&session);
    assert_eq!(resumed.request(), session.live.request());
    assert_eq!(notebook.delivery(), session.notebook.borrow().delivery());

    // The next prune of the resumed session is the one of the live session.
    session.read("a.rs");
    session.write("b.rs", &functions("beta", 30));
    session.read("b.rs");
    session.quiet_steps();
    let (resumed, notebook) = rebuild(&session);
    let live = std::mem::replace(&mut session.live, resumed);
    let live_notebook = std::mem::replace(&mut session.notebook, Rc::new(RefCell::new(notebook)));
    session.log.set_notebook(None);
    session.prune();
    let resumed_request = session.live.request().to_string();
    session.live = live;
    session.notebook = live_notebook;
    session.prune();
    assert_eq!(resumed_request, session.live.request());
}

#[test]
fn after_a_prune_the_model_is_told_what_stands_and_what_does_not() {
    let (mut session, _) = mixed("message");
    session.write("b.rs", &functions("beta", 3));
    session.read("b.rs");
    session.prune();
    let text = session.notebook.borrow().delivery().expect("a prune makes it due");
    let text = text.strip_prefix(NOTEBOOK_HEAD).expect("the head opens it").trim_start();
    assert_eq!(
        text,
        "Older results above were shortened to free context. Nothing was summarized.\n\n\
         Still whole above, no need to read again:\n- b.rs lines 1-30\n\n\
         Now a card, or cut; for more, read only the lines you need:\n- a.rs lines 1-300\n\n\
         1 other old outputs are cut.\nYour older long thoughts were shortened to their last lines."
    );
    // Many files: it stays small and counts what it leaves out.
    for n in 0..80 {
        let file = format!("{}{n}.rs", "long_file_name_".repeat(3));
        session.write(&file, &functions("many", 10));
        session.read(&file);
    }
    session.prune();
    let text = session.notebook.borrow().delivery().expect("due again");
    assert!(text.chars().count() <= PRUNE_MESSAGE_MAX_CHARS, "{}", text.chars().count());
    assert_eq!(text.matches(" more files)").count(), 2, "{text}");
}

#[test]
fn without_the_notebook_the_prune_is_the_old_one() {
    let (mut session, long) = mixed("off");
    let before = session.messages();
    session.prune_with(|compactor| compactor);
    let after = session.messages();
    assert_eq!(after[3]["reasoning_content"], long);
    assert!(session.reads("a.rs").is_empty() || !is_card(&session.reads("a.rs")[0]));
    // Every old result over the limit is cut to its head, and logged as before.
    for (before, after) in before.iter().zip(&after) {
        let old = before["content"].as_str().unwrap_or_default();
        let new = after["content"].as_str().unwrap_or_default();
        if before["role"] == "tool" && old.len() > 600 {
            assert!(new.contains(MASK_MARKER) || new.contains("tool result middle pruned"), "{new}");
        } else {
            assert_eq!(before, after);
        }
    }
    for event in session.events("compaction/prune") {
        let keys: Vec<&String> = event.as_object().expect("an object").keys().collect();
        assert!(!keys.iter().any(|key| *key == "content" || *key == "kept"), "{keys:?}");
    }
    assert!(session.events("compaction/batch").is_empty());
}

#[test]
fn older_engine_notes_give_way_to_the_newest_and_a_resume_rebuilds_them() {
    let mut session = Session::new("notes");
    session.write("a.rs", &functions("alpha", 30));
    session.read("a.rs");
    // The first engine messages, both older than the newest of their kind.
    session.engine_message(
        "notebook delivery one: the map of the session and the findings gathered so far",
        "notebook",
    );
    session.engine_message(
        "todo reminder one: the task list is unfinished and this is the injected reminder",
        "todo-reminder",
    );
    session.write("b.rs", &functions("beta", 30));
    session.read("b.rs");
    // A message the user typed among them: never replaced.
    session.log.user_message(1, "a typed question", "user");
    session.live.push(&Message::User("a typed question".to_string()));
    session.write("c.rs", &functions("gamma", 30));
    session.read("c.rs");
    // The newest engine messages, one of each kind.
    session.engine_message(
        "notebook delivery two: the map of the session and the findings gathered so far",
        "notebook",
    );
    session.engine_message(
        "todo reminder two: the task list is unfinished and this is the injected reminder",
        "todo-reminder",
    );
    session.quiet_steps();

    session.prune();
    let after = session.messages();

    // The older notebook and reminder are gone, each one short line; the
    // newest of each kind, the typed message and the opening stand as they were.
    let replaced = after
        .iter()
        .filter(|message| message["content"].as_str() == Some(HARNESS_NOTE_LINE))
        .count();
    assert_eq!(replaced, 2, "the older notebook and reminder became the short line");
    let gone = [
        "notebook delivery one: the map of the session and the findings gathered so far",
        "todo reminder one: the task list is unfinished and this is the injected reminder",
    ];
    for text in gone {
        assert!(!after.iter().any(|m| m["content"].as_str() == Some(text)), "{text} was replaced");
    }
    let kept = [
        "notebook delivery two: the map of the session and the findings gathered so far",
        "todo reminder two: the task list is unfinished and this is the injected reminder",
        "a typed question",
        "the task",
    ];
    for text in kept {
        assert!(after.iter().any(|m| m["content"].as_str() == Some(text)), "{text} was kept");
    }

    // The notes are logged as their own mode, with the line that replaces them.
    let prunes = session.events("compaction/prune");
    let notes: Vec<&Value> = prunes
        .iter()
        .filter(|event| event["mode"].as_str() == Some(NOTES_MODE))
        .collect();
    assert_eq!(notes.len(), 2, "one notes event per replaced message");
    for event in &notes {
        assert_eq!(event["content"].as_str(), Some(HARNESS_NOTE_LINE), "{event}");
    }

    // A resume rebuilds every byte, the notes included.
    let replay = replay_log(session.log.path().expect("the log is open")).expect("it replays");
    let mut resumed = Conversation::new(&head());
    for message in &replay.messages {
        resumed.push(message);
    }
    assert_eq!(resumed.request(), session.live.request());
}

/// The fold of applied edits (2026-12-26): old `edit` and `write` calls that
/// already applied leave the context, call and result together, and one short
/// note takes their place. On by default — the live trial passed;
/// `--no-fold-edits` turns it off. These tests turn it on explicitly, which
/// is now the default.
fn has_fold_note(message: &Value) -> bool {
    message["role"] == "user"
        && message["content"].as_str().is_some_and(|content| content.contains("Already applied"))
}

fn fold_note_text(messages: &[Value]) -> String {
    messages
        .iter()
        .find(|message| has_fold_note(message))
        .and_then(|message| message["content"].as_str().map(str::to_string))
        .expect("a note replaced the range")
}

fn has_reasoning(messages: &[Value], marker: &str) -> bool {
    messages.iter().any(|message| message["reasoning_content"].as_str() == Some(marker))
}

fn applied_events(session: &Session) -> Vec<Value> {
    session
        .events("compaction/prune")
        .into_iter()
        .filter(|event| event["mode"].as_str() == Some("applied"))
        .collect()
}

#[test]
fn two_neighbouring_applied_edits_become_one_note() {
    let mut session = Session::new("fold-neighbour");
    session.write("a.rs", &functions("alpha", 30));
    session.write("b.rs", &functions("beta", 30));
    // Two neighbouring steps, one edit and one write, both applied. The results
    // are long enough that folding the pair is what makes the prune stand alone.
    let result_a = "applied-a ".repeat(300);
    let result_b = "applied-b ".repeat(300);
    session.calls("", &[("edit", json!({"file_path": "a.rs"}), result_a.as_str(), false)]);
    session.calls("", &[("write", json!({"file_path": "b.rs"}), result_b.as_str(), false)]);
    session.quiet_steps();
    let notebook = Rc::clone(&session.notebook);
    session.prune_with(|compactor| {
        compactor.with_notebook(Some(Rc::clone(&notebook))).with_fold_edits(true)
    });
    let after = session.messages();
    // The whole range — both assistant messages and both results — became one
    // user note.
    let notes = after.iter().filter(|message| has_fold_note(message)).count();
    assert_eq!(notes, 1, "one note replaced the two steps");
    let note = fold_note_text(&after);
    assert!(note.contains("a.rs (1 edit)"), "{note}");
    assert!(note.contains("b.rs (1 write)"), "{note}");
    // Neither call nor result is left in the context.
    for gone in ["applied-a ", "applied-b "] {
        assert!(
            !after.iter().any(|message| message["role"] == "tool"
                && message["content"].as_str().is_some_and(|content| content.contains(gone))),
            "{gone} left the context"
        );
    }
    // Logged as one `compaction/prune` in mode applied, with the real range
    // and the note's text.
    let applied = applied_events(&session);
    assert_eq!(applied.len(), 1, "one applied event for the range");
    assert_eq!(applied[0]["note"].as_str(), Some(note.as_str()), "the event carries the note");
    let range = &applied[0]["shadowedRange"];
    let start = range["start"].as_u64().expect("a start");
    let end = range["end"].as_u64().expect("an end");
    assert!(start < end, "a real range {start}..={end}");
    // The batch counts the folded steps.
    let batch = session.events("compaction/batch");
    assert_eq!(batch.len(), 1, "one batch");
    assert_eq!(batch[0]["folded"].as_u64(), Some(2), "two steps folded");
}

#[test]
fn a_failed_edit_stays() {
    let mut session = Session::new("fold-failed");
    session.write("a.rs", &functions("alpha", 30));
    session.write("b.rs", &functions("beta", 30));
    // A successful edit that folds, so the prune has enough to stand alone.
    let applied = "applied ".repeat(1000);
    session.calls("applied-edit-marker", &[("edit", json!({"file_path": "a.rs"}), applied.as_str(), false)]);
    // One edit that did not apply: the fold never takes a failed edit away.
    session
        .calls("failed-edit-marker", &[("edit", json!({"file_path": "b.rs"}), "the edit did not apply", true)]);
    session.quiet_steps();
    let notebook = Rc::clone(&session.notebook);
    session.prune_with(|compactor| {
        compactor.with_notebook(Some(Rc::clone(&notebook))).with_fold_edits(true)
    });
    let after = session.messages();
    assert!(has_reasoning(&after, "failed-edit-marker"), "the failed edit stays");
    assert!(!has_reasoning(&after, "applied-edit-marker"), "the applied edit folded away");
    // The note is for the applied file, not the failed one.
    let note = fold_note_text(&after);
    assert!(note.contains("a.rs"), "{note}");
    assert!(!note.contains("b.rs"), "{note}");
}

#[test]
fn an_edit_in_the_last_ten_steps_stays() {
    let mut session = Session::new("fold-recent");
    session.write("a.rs", &functions("alpha", 30));
    // An old edit, older than the last ten steps: it can go. Its result is long
    // enough that folding it is what makes the prune stand alone.
    let old_result = "old-edit ".repeat(900);
    session.calls("old-edit-marker", &[("edit", json!({"file_path": "a.rs"}), old_result.as_str(), false)]);
    session.quiet_steps();
    // A recent edit, inside the last ten steps: it stays.
    let recent_result = "recent-edit ".repeat(30);
    session
        .calls("recent-edit-marker", &[("edit", json!({"file_path": "a.rs"}), recent_result.as_str(), false)]);
    let notebook = Rc::clone(&session.notebook);
    session.prune_with(|compactor| {
        compactor.with_notebook(Some(Rc::clone(&notebook))).with_fold_edits(true)
    });
    let after = session.messages();
    assert!(has_reasoning(&after, "recent-edit-marker"), "the recent edit stays");
    assert!(after.iter().any(has_fold_note), "the old edit folded into a note");
}

#[test]
fn a_step_that_mixes_edit_and_read_stays() {
    let mut session = Session::new("fold-mixed");
    session.write("a.rs", &functions("alpha", 30));
    session.write("b.rs", &functions("beta", 30));
    // A successful edit that folds, so the prune has enough to stand alone.
    let applied = "applied ".repeat(1000);
    session.calls("applied-edit-marker", &[("edit", json!({"file_path": "a.rs"}), applied.as_str(), false)]);
    // One step whose calls are not all edit or write: the fold never takes it.
    let edit_result = "mixed-edit ".repeat(30);
    let read_result = "mixed-read ".repeat(30);
    session.calls(
        "mixed-step-marker",
        &[
            ("edit", json!({"file_path": "b.rs"}), edit_result.as_str(), false),
            ("read", json!({"file_path": "b.rs"}), read_result.as_str(), false),
        ],
    );
    session.quiet_steps();
    let notebook = Rc::clone(&session.notebook);
    session.prune_with(|compactor| {
        compactor.with_notebook(Some(Rc::clone(&notebook))).with_fold_edits(true)
    });
    let after = session.messages();
    assert!(has_reasoning(&after, "mixed-step-marker"), "the mixed step stays");
    // The mixed step is not folded; the note is for the applied edit only.
    let note = fold_note_text(&after);
    assert!(note.contains("a.rs"), "{note}");
    assert!(!note.contains("b.rs"), "{note}");
}

#[test]
fn with_the_flag_off_the_request_is_byte_identical() {
    let mut session = Session::new("fold-off");
    session.write("a.rs", &functions("alpha", 30));
    session.write("b.rs", &functions("beta", 30));
    // The same two edits the fold would take away with the flag on.
    let result_a = "applied-a ".repeat(300);
    let result_b = "applied-b ".repeat(300);
    session.calls("edit-a-marker", &[("edit", json!({"file_path": "a.rs"}), result_a.as_str(), false)]);
    session.calls("edit-b-marker", &[("write", json!({"file_path": "b.rs"}), result_b.as_str(), false)]);
    session.quiet_steps();
    // The flag is off (`--no-fold-edits`, since the live trial the engine
    // defaults to on): the prune is the one of today.
    let notebook = Rc::clone(&session.notebook);
    session.prune_with(|compactor| {
        compactor
            .with_notebook(Some(Rc::clone(&notebook)))
            .with_fold_edits(false)
    });
    let after = session.messages();
    assert!(!after.iter().any(has_fold_note), "no note with the flag off");
    assert!(applied_events(&session).is_empty(), "no applied event with the flag off");
    assert!(has_reasoning(&after, "edit-a-marker"), "the first edit stands");
    assert!(has_reasoning(&after, "edit-b-marker"), "the second edit stands");
    let batch = session.events("compaction/batch");
    assert!(batch.iter().all(|batch| batch["folded"].as_u64() == Some(0)), "no folded steps");
}

#[test]
fn a_resume_after_a_fold_has_the_same_bytes() {
    let mut session = Session::new("fold-resume");
    session.write("a.rs", &functions("alpha", 30));
    session.write("b.rs", &functions("beta", 30));
    let result_a = "applied-a ".repeat(300);
    let result_b = "applied-b ".repeat(300);
    session.calls("", &[("edit", json!({"file_path": "a.rs"}), result_a.as_str(), false)]);
    session.calls("", &[("write", json!({"file_path": "b.rs"}), result_b.as_str(), false)]);
    session.quiet_steps();
    let notebook = Rc::clone(&session.notebook);
    session.prune_with(|compactor| {
        compactor.with_notebook(Some(Rc::clone(&notebook))).with_fold_edits(true)
    });
    assert!(!applied_events(&session).is_empty(), "a fold happened");
    // A resume rebuilds the conversation byte for byte, the note included.
    let replay = replay_log(session.log.path().expect("the log is open")).expect("it replays");
    let mut resumed = Conversation::new(&head());
    for message in &replay.messages {
        resumed.push(message);
    }
    assert_eq!(resumed.request(), session.live.request(), "the resume rebuilds every byte");
    // The ledger replaced the range the same way: the rebuilt notebook reads
    // the same as the live one.
    assert_eq!(replay.notebook.delivery(), session.notebook.borrow().delivery());
    // The note is not a message the user typed: it never entered the user
    // ledger, which holds only the task.
    assert_eq!(replay.user_ledger.entries().len(), 1, "the note is not in the user ledger");
    assert!(
        replay.user_ledger.entries().iter().all(|entry| !entry.text.contains("Already applied")),
        "the note is not a user message"
    );
}

/// A session that read a file whose function the model never named: one line
/// of its body holds `widget_count`, a name the model wrote after the read,
/// and ten quiet steps stand between the name and the prune. The read is big
/// enough for the prune to land alone.
fn served_session(name: &str) -> Session {
    let mut session = Session::new(name);
    let mut body = String::new();
    for n in 0..800 {
        body.push_str(&format!("    let fill_{n:03} = {n};\n"));
    }
    session.write(
        "a.rs",
        &format!("fn quiet_fn() {{\n    let widget_count = 1;\n{body}}}\n"),
    );
    session.read("a.rs");
    session.step("the widget_count is what to change", "bash", json!({"command": "true"}), "ok");
    session.quiet_steps();
    session
}

/// Prunes a session with the cards of one kind; `None` is the coin.
fn prune_cards(session: &mut Session, kind: Option<CardKind>) {
    let notebook = Rc::clone(&session.notebook);
    session.prune_with(move |compactor| {
        compactor
            .with_notebook(Some(Rc::clone(&notebook)))
            .with_cards(kind)
    });
}

/// The model wrote a name that stands on one line inside a function it never
/// named: with [`CardKind::UsedLines`] the card has that numbered line, with
/// [`CardKind::Signatures`] it does not.
#[test]
fn the_card_keeps_the_line_that_served_and_signatures_do_not() {
    let mut used = served_session("served-yes");
    prune_cards(&mut used, Some(CardKind::UsedLines));
    let card = used.reads("a.rs").remove(0);
    assert!(is_card(&card), "{card}");
    assert!(card.contains("\n2:     let widget_count = 1;"), "{card}");

    let mut plain = served_session("served-no");
    prune_cards(&mut plain, Some(CardKind::Signatures));
    let card = plain.reads("a.rs").remove(0);
    assert!(is_card(&card), "{card}");
    assert!(!card.contains("widget_count"), "{card}");
}

/// A name that stands on 3 lines of the read brings none of them.
#[test]
fn a_name_on_three_lines_brings_none_of_them() {
    let mut session = Session::new("three-lines");
    let mut body = String::new();
    for n in 0..800 {
        body.push_str(&format!("    let fill_{n:03} = {n};\n"));
    }
    session.write(
        "a.rs",
        &format!(
            "fn quiet_fn() {{\n    let widget_count = 1;\n    let widget_count = 2;\n    let widget_count = 3;\n{body}}}\n"
        ),
    );
    session.read("a.rs");
    session.step("the widget_count is what to change", "bash", json!({"command": "true"}), "ok");
    session.quiet_steps();
    prune_cards(&mut session, Some(CardKind::UsedLines));
    let card = session.reads("a.rs").remove(0);
    assert!(is_card(&card), "{card}");
    assert!(!card.contains("widget_count"), "{card}");
}

/// A name that stands three times on one line of the read still stands on 1
/// line — the count is of lines, not occurrences — so the model writing it
/// after the read brings that line to the card.
#[test]
fn a_name_three_times_on_one_line_stands_on_one_line() {
    let mut session = Session::new("three-on-one");
    let mut body = String::new();
    for n in 0..800 {
        body.push_str(&format!("    let fill_{n:03} = {n};\n"));
    }
    session.write(
        "a.rs",
        &format!(
            "fn quiet_fn() {{\n    let widget_total = widget_count + widget_count + widget_count;\n{body}}}\n"
        ),
    );
    session.read("a.rs");
    session.step("the widget_count is what to change", "bash", json!({"command": "true"}), "ok");
    session.quiet_steps();
    prune_cards(&mut session, Some(CardKind::UsedLines));
    let card = session.reads("a.rs").remove(0);
    assert!(is_card(&card), "{card}");
    assert!(card.contains("widget_count"), "{card}");
}

/// `count` functions, each with one served line: `fn quiet_fn_NNN` — a name
/// the model never writes — and a body line holding `{prefix}_NNN`, padded so
/// the line stands past 100 characters.
fn served_functions(count: usize, prefix: &str) -> String {
    (0..count)
        .map(|n| {
            format!("fn quiet_fn_{n:03}() {{\n    let {prefix}_{n:03} = {};\n}}\n", "7".repeat(90))
        })
        .collect()
}

/// The characters a read of `source` lets go when every unit goes: each
/// numbered line counts as its JSON string, and none of the lines escapes.
fn lets_go_of(source: &str) -> usize {
    source
        .lines()
        .enumerate()
        .map(|(n, line)| format!("{}: {}", n + 1, line).len() + 2)
        .sum()
}

/// The two limits hold when every line has its own name and the model wrote
/// all of them, and the newest uses win.
#[test]
fn the_two_limits_hold_and_the_newest_uses_win() {
    // The 15% of the read binds: 100 functions, the model wrote all the names
    // in 20 batches of 5, the newest batch last.
    let mut session = Session::new("limits-15");
    let source = served_functions(100, "served");
    session.write("a.rs", &source);
    session.read("a.rs");
    for batch in 0..20 {
        let names = (batch * 5..batch * 5 + 5).map(|n| format!("served_{n:03}")).collect::<Vec<_>>();
        session.step(&names.join(" "), "bash", json!({"command": "true"}), "ok");
    }
    session.quiet_steps();
    prune_cards(&mut session, Some(CardKind::UsedLines));
    let lets_go = lets_go_of(&source);
    let batch = session.events("compaction/batch").remove(0);
    let used_chars = batch["usedChars"].as_u64().expect("the characters");
    assert_eq!(batch["cards"], json!("used-lines"));
    assert!(used_chars > 0, "{batch}");
    assert!(used_chars * 100 <= lets_go as u64 * 15, "{used_chars} of {lets_go}");
    let card = session.reads("a.rs").remove(0);
    assert!(card.contains("served_099"), "{card}");
    assert!(!card.contains("served_000"), "{card}");

    // The total of all the cards holds at 9,000 characters: two reads, each
    // with its own names, and the model wrote them all — alpha first, omega
    // last, so the newest uses win across the two cards. The two allowances
    // together pass 9,000, so the total is what cuts.
    let mut big = Session::new("limits-9000");
    big.write("a.rs", &served_functions(320, "alpha"));
    big.write("b.rs", &served_functions(200, "omega"));
    big.read("a.rs");
    big.read("b.rs");
    for batch in 0..64 {
        let names = (batch * 5..batch * 5 + 5).map(|n| format!("alpha_{n:03}")).collect::<Vec<_>>();
        big.step(&names.join(" "), "bash", json!({"command": "true"}), "ok");
    }
    for batch in 0..40 {
        let names = (batch * 5..batch * 5 + 5).map(|n| format!("omega_{n:03}")).collect::<Vec<_>>();
        big.step(&names.join(" "), "bash", json!({"command": "true"}), "ok");
    }
    big.quiet_steps();
    prune_cards(&mut big, Some(CardKind::UsedLines));
    let batch = big.events("compaction/batch").remove(0);
    let used_chars = batch["usedChars"].as_u64().expect("the characters");
    assert!(used_chars > 0 && used_chars <= 9_000, "{batch}");
    let card_a = big.reads("a.rs").remove(0);
    assert!(is_card(&card_a), "{card_a}");
    // The newest use of alpha stands on its card — the last batch was one
    // message, so alpha_295 is its first line in file order — and the oldest
    // is left out.
    assert!(card_a.contains("alpha_295"), "{card_a}");
    assert!(!card_a.contains("alpha_000"), "{card_a}");
    let card_b = big.reads("b.rs").remove(0);
    assert!(is_card(&card_b), "{card_b}");
    assert!(card_b.contains("omega_199"), "{card_b}");
}

/// A resume after a prune with [`CardKind::UsedLines`] has the same bytes.
#[test]
fn a_resume_after_a_used_lines_prune_has_the_same_bytes() {
    let mut session = served_session("used-resume");
    prune_cards(&mut session, Some(CardKind::UsedLines));
    let card = session.reads("a.rs").remove(0);
    assert!(card.contains("widget_count"), "{card}");
    let replay = replay_log(session.log.path().expect("the log is open")).expect("it replays");
    let mut resumed = Conversation::new(&head());
    for message in &replay.messages {
        resumed.push(message);
    }
    assert_eq!(resumed.request(), session.live.request());
    assert_eq!(replay.notebook.delivery(), session.notebook.borrow().delivery());
}

/// The batch event says the kind of card, the lines and the characters; with
/// `None`, the kind is one of the two.
#[test]
fn the_batch_says_the_kind_of_card_and_the_lines_and_chars() {
    let mut used = served_session("batch-used");
    prune_cards(&mut used, Some(CardKind::UsedLines));
    let batch = used.events("compaction/batch").remove(0);
    assert_eq!(batch["cards"], json!("used-lines"));
    assert!(batch["usedLines"].as_u64().expect("the lines") > 0, "{batch}");
    assert!(batch["usedChars"].as_u64().expect("the characters") > 0, "{batch}");

    let mut plain = served_session("batch-signatures");
    prune_cards(&mut plain, Some(CardKind::Signatures));
    let batch = plain.events("compaction/batch").remove(0);
    assert_eq!(batch["cards"], json!("signatures"));
    assert_eq!(batch["usedLines"], json!(0));
    assert_eq!(batch["usedChars"], json!(0));

    let mut coin = served_session("batch-coin");
    prune_cards(&mut coin, None);
    let batch = coin.events("compaction/batch").remove(0);
    let cards = batch["cards"].as_str().expect("a kind");
    assert!(cards == "signatures" || cards == "used-lines", "{cards}");
}

/// A note before the prune (2026-12-27): with the coin on, the model writes
/// its note while everything is still in view, and the note's lines come back
/// in the message after the prune. The request asks no thought and keeps the
/// conversation's bytes, so the prompt cache matches.
#[test]
fn the_note_comes_back_after_the_prune_and_asks_no_thought() {
    let mut session = served_session("note-on");
    let conversation = session.live.request().to_string();
    let messages_end = session.live.messages_end();
    let lines = [
        "Decided: use the card, because it keeps the line that served.",
        "OPEN: whether the second coin is worth its cost.",
    ];
    let mut summarizer = ScriptedSummary::new(vec![Ok(findings_turn(&lines))]);
    session.prune_with_summarizer(&mut summarizer, Some(true));
    assert_eq!(summarizer.requests.len(), 1, "the note is asked once");
    let request = summarizer.requests.remove(0);
    // The request keeps the conversation's bytes and asks no thought.
    assert!(request.starts_with(&conversation[..messages_end]), "the note keeps the conversation's bytes");
    assert!(request.contains("\"skip_thought\":true"), "{request}");
    // The note's lines come back in the message after the prune.
    let text = session.notebook.borrow().delivery().expect("a prune makes it due");
    assert!(text.contains("Findings, in your own words"), "{text}");
    for line in lines {
        assert!(text.contains(line), "{text}");
    }
    let batch = session.events("compaction/batch").remove(0);
    assert_eq!(batch["note"], json!(true));
    assert_eq!(batch["noteLines"], json!(2));
}

/// With the coin off the summarizer is never called and the message keeps
/// today's bytes: no note section, and the batch says so.
#[test]
fn the_coin_off_leaves_the_message_as_today() {
    let mut session = served_session("note-off");
    let mut summarizer = ScriptedSummary::new(vec![]);
    session.prune_with_summarizer(&mut summarizer, Some(false));
    assert!(summarizer.requests.is_empty(), "the summarizer is never called");
    let text = session.notebook.borrow().delivery().expect("a prune makes it due");
    assert!(text.starts_with(NOTEBOOK_HEAD), "{text}");
    assert!(!text.contains("Findings, in your own words"), "{text}");
    let batch = session.events("compaction/batch").remove(0);
    assert_eq!(batch["note"], json!(false));
    assert_eq!(batch["noteLines"], json!(0));
}

/// A note that fails — a reply without the block, an error — leaves the prune
/// done and no note; the batch says the coin was on and no line came.
#[test]
fn a_note_that_fails_leaves_the_prune_done_and_no_note() {
    // A reply without the block.
    let mut session = served_session("note-noblock");
    let mut summarizer = ScriptedSummary::new(vec![Ok(Turn {
        content: vec![Block::Text("no block here".to_string())],
        stop_reason: "stop".to_string(),
        usage: Value::Null,
    })]);
    session.prune_with_summarizer(&mut summarizer, Some(true));
    assert_eq!(summarizer.requests.len(), 1);
    let batch = session.events("compaction/batch").remove(0);
    assert_eq!(batch["note"], json!(true));
    assert_eq!(batch["noteLines"], json!(0));
    let text = session.notebook.borrow().delivery().expect("a prune makes it due");
    assert!(!text.contains("Findings, in your own words"), "{text}");

    // An error.
    let mut session = served_session("note-error");
    let mut summarizer = ScriptedSummary::new(vec![Err("the note call failed".to_string())]);
    session.prune_with_summarizer(&mut summarizer, Some(true));
    let batch = session.events("compaction/batch").remove(0);
    assert_eq!(batch["note"], json!(true));
    assert_eq!(batch["noteLines"], json!(0));
    let text = session.notebook.borrow().delivery().expect("a prune makes it due");
    assert!(!text.contains("Findings, in your own words"), "{text}");
}

/// A resume after a prune with a note has the same bytes and the same
/// delivery: the note's findings are in the log, so the fold rebuilds them.
#[test]
fn a_resume_after_a_prune_with_a_note_has_the_same_bytes_and_delivery() {
    let mut session = served_session("note-resume");
    let lines = ["Decided: the decision, and its reason."];
    let mut summarizer = ScriptedSummary::new(vec![Ok(findings_turn(&lines))]);
    session.prune_with_summarizer(&mut summarizer, Some(true));
    let replay = replay_log(session.log.path().expect("the log is open")).expect("it replays");
    let mut resumed = Conversation::new(&head());
    for message in &replay.messages {
        resumed.push(message);
    }
    assert_eq!(resumed.request(), session.live.request());
    assert_eq!(replay.notebook.delivery(), session.notebook.borrow().delivery());
}
