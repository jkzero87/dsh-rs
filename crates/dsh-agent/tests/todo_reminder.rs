//! The advisory task-list reminder at the seams the 2026-12-21 task names:
//! it fires after 40 steps without a `todo_write` and once after every
//! compaction, mask or summary; it never fires when the list is done or the
//! task list is off; it enters the conversation at the END, leaving the
//! earlier messages' bytes untouched (the prompt cache keeps its prefix);
//! it is logged like dsh logs its `todo-reminder` message; and a resumed
//! session rebuilds the counter from the replayed messages.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use dsh_agent::agent_loop::{
    ApprovalAskInfo, ApprovalRecord, Model, RetryRecord, SessionLog, Stop, ToolOutcome, Tools,
    TurnEnd, run_logged, run_logged_compacting,
};
use dsh_agent::compaction::{Compactor, Summarizer};
use dsh_agent::conversation::Conversation;
use dsh_agent::live::OpeningMessage;
use dsh_agent::todo::{
    REMINDER_INTERVAL_STEPS, TodoItem, TodoState, TodoStatus, TODO_WRITE_NAME,
    deployed_reminder_config, parse_todos, rebuild_reminder_state, render_reminder,
};
use dsh_agent::todo_tools::TodoTools;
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

fn usage(input: i64, output: i64) -> Value {
    json!({
        "inputTokens": input,
        "cacheReadTokens": 0,
        "outputTokens": output,
        "totalTokens": input + output,
    })
}

/// The three-item list of the real session that motivated the reminder:
/// one done, one underway, one waiting.
const TODO_ARGS: &str = r#"{"todos":[
    {"content": "read the sources", "status": "completed"},
    {"content": "wire the reminder", "status": "in_progress"},
    {"content": "run the suites", "status": "pending"}
]}"#;

fn todos() -> Vec<TodoItem> {
    let args: Value = serde_json::from_str(TODO_ARGS).expect("the arguments are JSON");
    parse_todos(&args).expect("the list is valid")
}

fn expected_reminder() -> String {
    render_reminder(&todos(), 16 * 1024)
}

fn todo_write_call(id: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        name: TODO_WRITE_NAME.to_string(),
        arguments: TODO_ARGS.to_string(),
    }
}

fn read_call(id: &str, step: u32) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        name: "read".to_string(),
        arguments: json!({ "path": format!("f{step}.rs") }).to_string(),
    }
}

fn reply_with_calls(calls: Vec<ToolCall>) -> Result<Turn, String> {
    Ok(Turn {
        content: calls
            .into_iter()
            .map(|c| Block::ToolCall {
                id: c.id,
                name: c.name,
                arguments: c.arguments,
            })
            .collect(),
        stop_reason: "toolUse".to_string(),
        usage: Value::Null,
    })
}

fn reply_text(text: &str) -> Result<Turn, String> {
    Ok(Turn {
        content: vec![Block::Text(text.to_string())],
        stop_reason: "stop".to_string(),
        usage: Value::Null,
    })
}

/// One ordered timeline of what happened: the requests the model got, the
/// requests the summarizer got, the prunes the compactor logged, and the
/// reminders the loop logged. The tests locate the reminder relative to the
/// compaction and the requests by scanning it.
#[derive(Clone, Debug)]
enum Ev {
    Model(String),
    Summary(String),
    Prune,
    Reminder(String),
}

#[derive(Clone)]
struct Events(Arc<Mutex<Vec<Ev>>>);

impl Events {
    fn new() -> Self {
        Events(Arc::new(Mutex::new(Vec::new())))
    }
    fn push(&self, event: Ev) {
        self.0.lock().expect("events lock").push(event);
    }
    fn snapshot(&self) -> Vec<Ev> {
        self.0.lock().expect("events lock").clone()
    }
    fn count_reminders(&self) -> usize {
        self.snapshot()
            .iter()
            .filter(|e| matches!(e, Ev::Reminder(_)))
            .count()
    }
}

struct ScriptModel {
    script: VecDeque<Result<Turn, String>>,
    events: Events,
    /// Every request the model received, in order.
    requests: Vec<String>,
}

impl Model for ScriptModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        self.events.push(Ev::Model(request.to_string()));
        self.requests.push(request.to_string());
        self.script
            .pop_front()
            .expect("the model script ran out")
    }
}

fn summary_turn(text: &str) -> Turn {
    Turn {
        content: vec![Block::Text(text.to_string())],
        stop_reason: "stop".to_string(),
        usage: usage(0, 0),
    }
}

struct ScriptSummarizer {
    script: VecDeque<Turn>,
    events: Events,
}

impl Summarizer for ScriptSummarizer {
    fn summarize(&mut self, request: &str) -> Result<Turn, String> {
        self.events.push(Ev::Summary(request.to_string()));
        Ok(self.script.pop_front().unwrap_or(summary_turn("the work so far.")))
    }
}

/// The tools under the task-list wrapper: every call gets a marker result.
#[derive(Default)]
struct MarkerTools;

impl Tools for MarkerTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        ToolOutcome {
            content: format!("ok:{}", call.id),
            is_error: false,
            approvals: Vec::new(),
        }
    }
}

/// The compaction test's tools: like tests/compaction.rs, a read result is
/// ~4 KB, so two groups after the opening overflow the 17% tail budget of
/// the 12k trigger. The `todo_write` result stays small.
struct FillerTools;

impl Tools for FillerTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        let content = if call.name == TODO_WRITE_NAME {
            "todo list updated".to_string()
        } else {
            format!("RESULT-{}-{}", call.id, "x".repeat(4000))
        };
        ToolOutcome {
            content,
            is_error: false,
            approvals: Vec::new(),
        }
    }
}

/// A tool-call reply carrying the usage the compactor's estimate needs
/// (tests/compaction.rs: `usage(30_000, 0)` per step).
fn reply_step(calls: Vec<ToolCall>) -> Result<Turn, String> {
    let mut reply = reply_with_calls(calls)?;
    reply.usage = usage(30_000, 0);
    Ok(reply)
}

/// The session log of these tests: the reminders (logged like dsh logs its
/// `todo-reminder` user message) and the prunes go into the shared timeline.
struct TimelineLog {
    events: Events,
    reminders: Vec<String>,
}

impl TimelineLog {
    fn new(events: Events) -> Self {
        TimelineLog {
            events,
            reminders: Vec::new(),
        }
    }
}

impl SessionLog for TimelineLog {
    fn turn_start(&mut self, _turn: u64) {}
    fn user_message(&mut self, _turn: u64, content: &str, kind: &str) {
        if kind == "todo-reminder" {
            self.reminders.push(content.to_string());
            self.events.push(Ev::Reminder(content.to_string()));
        }
    }
    fn request_header(&mut self) {}
    fn step_start(&mut self, _turn: u64, _step: u64) {}
    fn assistant_message(&mut self, _turn: u64, _step: u64, _reply: &Turn) {}
    fn assistant_interrupted(&mut self, _turn: u64, _step: u64, _reasoning: &str, _text: &str) {}
    fn tool_call(&mut self, _turn: u64, _step: u64, _call: &ToolCall) {}
    fn tool_result(
        &mut self,
        _turn: u64,
        _step: u64,
        _call_id: &str,
        _content: &str,
        _is_error: bool,
    ) {
    }
    fn approval_asked(&mut self, _ask: &ApprovalAskInfo) {}
    fn approval_decided(&mut self, _record: &ApprovalRecord) {}
    fn job_event(&mut self, _ty: &str, _data: &Value) {}
    fn compaction_start(&mut self, _turn: u64, _compaction_id: &str) {}
    fn compaction_summary(
        &mut self,
        _compaction_id: &str,
        _summary: &str,
        _shadowed_first: u64,
        _shadowed_last: u64,
        _shadowed_token_count: u64,
        _max_tokens: u64,
        _usage: &Value,
        _user_block: &str,
    ) {
    }
    fn compaction_end(&mut self, _turn: u64, _compaction_id: &str) {}
    fn compaction_end_error(&mut self, _turn: u64, _compaction_id: &str, _error: &str) {}
    fn compaction_prune(
        &mut self,
        _message_index: u64,
        _shadowed_token_count: u64,
        _head_chars: u64,
        _tail_chars: u64,
        _mode: &str,
    ) {
        self.events.push(Ev::Prune);
    }
    fn llm_retry(&mut self, _turn: u64, _step: u64, _record: &RetryRecord) {}
    fn step_end(&mut self, _turn: u64, _step: u64) {}
    fn turn_end(&mut self, _turn: u64, _end: TurnEnd) {}
}

fn opened_conversation(todo: bool) -> Conversation {
    let mut conversation = Conversation::new_with_exe(&head(), None, None, todo, false);
    conversation.push(&Message::User("do the task".to_string()));
    conversation
}

/// The reminder fires at the 40th step without a `todo_write`: the model
/// writes at step 1, then never again; the reminder enters the conversation
/// before step 42's request, logged once, and the list the reminder renders
/// is the one the write recorded.
#[test]
fn the_reminder_fires_after_forty_steps_without_a_todo_write() {
    let events = Events::new();
    let mut script = VecDeque::new();
    // Step 1: the list arrives with a todo_write call.
    script.push_back(reply_with_calls(vec![todo_write_call("tw"), read_call("r1", 1)]));
    // Steps 2..=42: work continues, the list never updates.
    for step in 2..=42u32 {
        script.push_back(reply_with_calls(vec![read_call(&format!("r{step}"), step)]));
    }
    // Step 43: the turn finishes.
    script.push_back(reply_text("done"));

    let mut model = ScriptModel {
        script,
        events: events.clone(),
        requests: Vec::new(),
    };
    let state = Rc::new(RefCell::new(TodoState::new()));
    let mut tools =
        TodoTools::with_reminder(MarkerTools, Rc::clone(&state), deployed_reminder_config(true));
    let mut conversation = opened_conversation(true);
    let mut log = TimelineLog::new(events.clone());

    let outcome =
        run_logged(&mut conversation, &mut model, &mut tools, 50, &[], &mut log).expect("the loop runs");

    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!(outcome.steps, 43, "the loop ran the whole script");
    assert_eq!(model.requests.len(), 43);

    // Exactly one reminder, between the 41st and the 42nd requests.
    let expected = expected_reminder();
    let timeline = events.snapshot();
    let reminder_at = timeline
        .iter()
        .position(|e| matches!(e, Ev::Reminder(_)))
        .expect("the reminder fired");
    assert!(
        matches!(&timeline[reminder_at], Ev::Reminder(text) if text == &expected),
        "the logged reminder is the rendered one"
    );
    assert_eq!(
        timeline
            .iter()
            .filter(|e| matches!(e, Ev::Reminder(_)))
            .count(),
        1,
        "one reminder per anchor"
    );
    assert!(
        matches!(timeline[reminder_at - 1], Ev::Model(_)),
        "the reminder follows a request"
    );
    let Ev::Model(next) = &timeline[reminder_at + 1] else {
        panic!("the reminder is followed by the next request");
    };

    // The reminder sits at the END of the conversation: the last message of
    // the request is the reminder, verbatim, and no other request carries
    // one. (The raw text is JSON-escaped inside the request, so the check
    // reads the parsed message.)
    let value: Value = serde_json::from_str(next).expect("the request is JSON");
    let messages = value["messages"].as_array().expect("messages");
    assert_eq!(messages.last().unwrap()["content"], expected.as_str());
    // The reminder enters at step 42's request (the 42nd, index 41) and
    // stays in the conversation from then on: no request before it carries
    // one, and the two that follow the injection do.
    let carrying: Vec<usize> = model
        .requests
        .iter()
        .enumerate()
        .filter(|(_, r)| r.contains("<system-reminder>"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(carrying, vec![41, 42], "the reminder enters at step 42 and stays");

    // Logged once, like dsh logs its `todo-reminder` message.
    assert_eq!(log.reminders, vec![expected.as_str()]);
    assert_eq!(events.count_reminders(), 1);
}

/// The reminder fires once after a compaction, mask or summary rewrote the
/// conversation, whatever the counter: the request that follows the
/// compaction carries it, and no request before the compaction does.
#[test]
fn the_reminder_fires_once_after_a_compaction() {
    let events = Events::new();
    let mut script = VecDeque::new();
    // Step 1: the list arrives with the first tool result of the run.
    script.push_back(reply_step(vec![todo_write_call("tw"), read_call("r1", 1)]));
    // Steps 2..=6: work continues; the 4 KB results push the estimate over
    // the trigger, as in tests/compaction.rs.
    for step in 2..=6u32 {
        script.push_back(reply_step(vec![read_call(&format!("r{step}"), step)]));
    }
    script.push_back(reply_text("done"));

    let mut model = ScriptModel {
        script,
        events: events.clone(),
        requests: Vec::new(),
    };
    let state = Rc::new(RefCell::new(TodoState::new()));
    let mut tools =
        TodoTools::with_reminder(FillerTools, Rc::clone(&state), deployed_reminder_config(true));
    let mut conversation = opened_conversation(true);
    let mut log = TimelineLog::new(events.clone());
    let opening: Vec<OpeningMessage> = ["TASK-1", "CTX-1", "TIME-1"]
        .iter()
        .map(|text| OpeningMessage {
            text: text.to_string(),
            kind: "user",
        })
        .collect();
    let mut compactor = Compactor::new(3, 12_000);
    let mut summarizer = ScriptSummarizer {
        script: VecDeque::from([summary_turn("the work so far.")]),
        events: events.clone(),
    };

    let outcome = run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        10,
        1,
        &opening,
        &mut log,
        None,
        &mut compactor,
        &mut summarizer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, Stop::Finished);

    let timeline = events.snapshot();
    let first_compaction = timeline
        .iter()
        .position(|e| matches!(e, Ev::Prune | Ev::Summary(_)))
        .expect("the script's sizes compact");

    // When the compaction opens with the summary, the event carries the
    // summary request: the conversation fits, so the plan did not land first
    // and the summarizer was asked with the checkpoint instruction.
    if let Ev::Summary(request) = &timeline[first_compaction] {
        assert!(
            request.contains("CONTEXT CHECKPOINT COMPACTION"),
            "the compaction opened with the summary request: the summarizer was asked"
        );
    }

    // No request before the compaction carries a reminder; every reminder
    // follows it.
    for e in &timeline[..first_compaction] {
        if let Ev::Model(request) = e {
            assert!(
                !request.contains("<system-reminder>"),
                "no reminder before the compaction"
            );
        }
    }
    for (index, e) in timeline.iter().enumerate() {
        if matches!(e, Ev::Reminder(_)) {
            assert!(index > first_compaction, "the reminder follows the compaction");
        }
    }

    // The first request after the compaction follows a reminder and carries
    // it at the END of the conversation.
    let after = &timeline[first_compaction..];
    let next_model = after
        .iter()
        .position(|e| matches!(e, Ev::Model(_)))
        .expect("the loop goes on after the compaction");
    assert!(
        matches!(after[next_model - 1], Ev::Reminder(_)),
        "the reminder sits between the compaction and the next request"
    );
    let Ev::Model(request) = &after[next_model] else {
        unreachable!("a Model event")
    };
    let expected = expected_reminder();
    let value: Value = serde_json::from_str(request).expect("the request is JSON");
    let messages = value["messages"].as_array().expect("messages");
    assert_eq!(messages.last().unwrap()["content"], expected.as_str());
    assert!(!log.reminders.is_empty(), "the reminder was logged");
}

/// A list with every item done never fires the reminder, however long the
/// session runs: the counter only counts while a list is unfinished.
#[test]
fn no_reminder_when_every_item_is_done() {
    let events = Events::new();
    let all_done = r#"{"todos":[
        {"content": "read the sources", "status": "completed"},
        {"content": "wire the reminder", "status": "completed"},
        {"content": "run the suites", "status": "completed"}
    ]}"#;
    let done_call = ToolCall {
        id: "tw".to_string(),
        name: TODO_WRITE_NAME.to_string(),
        arguments: all_done.to_string(),
    };
    let mut script = VecDeque::new();
    script.push_back(reply_with_calls(vec![done_call, read_call("r1", 1)]));
    for step in 2..=42u32 {
        script.push_back(reply_with_calls(vec![read_call(&format!("r{step}"), step)]));
    }
    script.push_back(reply_text("done"));

    let mut model = ScriptModel {
        script,
        events: events.clone(),
        requests: Vec::new(),
    };
    let state = Rc::new(RefCell::new(TodoState::new()));
    let mut tools =
        TodoTools::with_reminder(MarkerTools, Rc::clone(&state), deployed_reminder_config(true));
    let mut conversation = opened_conversation(true);
    let mut log = TimelineLog::new(events.clone());

    let outcome =
        run_logged(&mut conversation, &mut model, &mut tools, 50, &[], &mut log).expect("the loop runs");

    assert_eq!(outcome.stop, Stop::Finished);
    assert_eq!(outcome.steps, 43, "the loop ran past the interval");
    assert_eq!(events.count_reminders(), 0, "a done list never fires");
    assert!(log.reminders.is_empty());
    assert!(
        model
            .requests
            .iter()
            .all(|r| !r.contains("<system-reminder>")),
        "no request carries a reminder"
    );
    // The list itself is done.
    assert!(state.borrow().todos().iter().all(|t| t.status == TodoStatus::Completed));
}

/// With the task list off, every request stays byte-identical to a session
/// without the wiring at all — even with an unfinished list left in the
/// state — and no reminder is logged.
#[test]
fn with_todo_off_the_requests_stay_byte_identical() {
    // The script: no todo_write call (the tool is not in the array), the
    // same 43 steps as the firing test.
    let script = |events: Events| {
        let mut script = VecDeque::new();
        script.push_back(reply_with_calls(vec![read_call("r1", 1)]));
        for step in 2..=42u32 {
            script.push_back(reply_with_calls(vec![read_call(&format!("r{step}"), step)]));
        }
        script.push_back(reply_text("done"));
        ScriptModel {
            script,
            events,
            requests: Vec::new(),
        }
    };

    // Run A: no task-list wiring at all.
    let events_a = Events::new();
    let mut model_a = script(events_a.clone());
    let mut plain = MarkerTools;
    let mut conversation_a = opened_conversation(false);
    let mut log_a = TimelineLog::new(events_a.clone());
    let outcome_a =
        run_logged(&mut conversation_a, &mut model_a, &mut plain, 50, &[], &mut log_a)
            .expect("the loop runs");

    // Run B: the task list off — the wrapper is there, the state holds an
    // unfinished list, the reminder policy is disabled.
    let events_b = Events::new();
    let mut model_b = script(events_b.clone());
    let state = Rc::new(RefCell::new(TodoState::new()));
    state.borrow_mut().apply(todos());
    let mut tools = TodoTools::new(MarkerTools, Rc::clone(&state));
    let mut conversation_b = opened_conversation(false);
    let mut log_b = TimelineLog::new(events_b.clone());
    let outcome_b =
        run_logged(&mut conversation_b, &mut model_b, &mut tools, 50, &[], &mut log_b)
            .expect("the loop runs");

    assert_eq!(outcome_a.stop, outcome_b.stop);
    assert_eq!(outcome_a.steps, outcome_b.steps);
    assert_eq!(
        model_a.requests, model_b.requests,
        "with todo off every request is byte-identical"
    );
    assert_eq!(events_a.count_reminders(), 0);
    assert_eq!(events_b.count_reminders(), 0, "todo off: no reminder ever");
    assert!(log_b.reminders.is_empty());
    // The unfinished list is still in the state — the reminder stayed quiet
    // because the task list is off, not because there was nothing to
    // remind.
    assert!(state.borrow().reminder().unfinished().is_some());
    assert_eq!(REMINDER_INTERVAL_STEPS, 40, "the deployed interval");
}

/// The reminder enters the conversation as one more user message appended at
/// the END: the earlier messages keep their bytes and the tail stays put, so
/// the prompt cache keeps its prefix.
#[test]
fn the_reminder_is_appended_at_the_end_leaving_earlier_messages() {
    let mut conversation = Conversation::new_with_exe(&head(), None, None, true, false);
    conversation.push(&Message::User("first".to_string()));
    conversation.push(&Message::User("second".to_string()));
    let end = conversation.messages_end();
    let before = conversation.request().to_string();

    let reminder = expected_reminder();
    conversation.push(&Message::User(reminder.clone()));
    let new_end = conversation.messages_end();
    let after = conversation.request().to_string();
    let tail_len = before.len() - end;

    // The reminder sits inside the messages region, before the tail.
    assert_eq!(new_end, after.len() - tail_len, "the reminder is a message");

    // The earlier messages: the same bytes, and the same tail after them.
    assert_eq!(&after[..end], &before[..end], "earlier messages keep their bytes");
    assert_eq!(
        &after[after.len() - tail_len..],
        &before[before.len() - tail_len..],
        "the tail is untouched"
    );
    // The reminder is the one message appended at the end, verbatim.
    let appended = &after[end..after.len() - tail_len];
    assert!(appended.starts_with(','), "one message appended");
    let value: Value = serde_json::from_str(&after).expect("the request is JSON");
    let messages = value["messages"].as_array().expect("messages");
    // developer, first, second, reminder.
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[2]["content"], "second");
    assert_eq!(messages[3]["content"], reminder.as_str());
    assert_eq!(messages[3]["role"], "user");
}

/// How much the reminder costs: the advisory is one more user message at
/// the END of the conversation. The numbers come from the test run
/// (`--nocapture`): the text's size, its wire size in the request, and the
/// repo's own compaction estimator priced on this conversation's basis.
#[test]
fn the_reminder_is_small() {
    let text = expected_reminder();
    let chars = text.chars().count();
    assert!(chars < 2_000, "the advisory stays small ({chars} chars)");

    // The wire size: one more user message in the request, JSON-escaped.
    let mut conversation = Conversation::new_with_exe(&head(), None, None, true, false);
    conversation.push(&Message::User("do the task".to_string()));
    let before = conversation.request().to_string();
    let end_before = conversation.messages_end();
    conversation.push(&Message::User(text.clone()));
    let after = conversation.request().to_string();
    let wire = after.len() - before.len();
    assert!(wire < 2_000, "the message stays small ({wire} wire bytes)");

    // The repo's estimator on this conversation's basis: the same usage the
    // compaction test drives with, priced by the request's real bytes. The
    // conversation already carries one reminder (the wire measurement
    // above); pushing a second and taking the difference prices one.
    let mut compactor = Compactor::new(3, 12_000);
    compactor.on_response(before.len(), end_before, &usage(30_000, 0));
    let est_before = compactor.estimate(&conversation).expect("an estimate");
    conversation.push(&Message::User(text.clone()));
    let est_after = compactor.estimate(&conversation).expect("an estimate");
    let added = est_after - est_before;
    println!("reminder: {chars} chars, {wire} wire bytes, estimator +{added} tokens");
    assert!(added < 10_000.0, "the advisory never competes with the work");
}

/// A resumed session rebuilds the counter from the replayed messages: every
/// assistant message counts while the list is unfinished, every valid
/// `todo_write` re-anchors, every injected reminder re-anchors.
#[test]
fn the_counter_rebuilds_on_resume() {
    let config = deployed_reminder_config(true);
    let write = ToolCall {
        id: "w1".to_string(),
        name: TODO_WRITE_NAME.to_string(),
        arguments: TODO_ARGS.to_string(),
    };
    let working = |step: u32| Message::Assistant {
        content: Some(format!("working on step {step}")),
        reasoning_content: String::new(),
        tool_calls: vec![read_call(&format!("r{step}"), step)],
    };

    // The write at step 1, then 40 plain steps: the interval is reached.
    let messages = {
        let mut messages = vec![
            Message::User("do the task".to_string()),
            Message::Assistant {
                content: None,
                reasoning_content: String::new(),
                tool_calls: vec![write],
            },
        ];
        for step in 2..=41u32 {
            messages.push(working(step));
        }
        messages
    };
    let state = rebuild_reminder_state(&messages);
    assert_eq!(state.since_anchor(), 40);
    assert!(state.should_inject(&config), "a resumed session fires right away");
    assert!(state.unfinished().is_some());

    // The list rebuilds from the same messages (TodoState::restored).
    let restored = TodoState::restored(&messages);
    assert_eq!(restored.todos(), &todos());
    assert!(restored.reminder().should_inject(&config));

    // An injected reminder in the log re-anchors the counter.
    let mut after_injection = messages;
    after_injection.push(Message::User(expected_reminder()));
    let state = rebuild_reminder_state(&after_injection);
    assert_eq!(state.since_anchor(), 0);
    assert!(!state.should_inject(&config), "the anchor moved");

    // An all-completed write clears the list: no reminder whatever the count.
    let all_done = ToolCall {
        id: "w2".to_string(),
        name: TODO_WRITE_NAME.to_string(),
        arguments: r#"{"todos":[{"content": "done", "status": "completed"}]}"#.to_string(),
    };
    let mut done_messages = vec![Message::Assistant {
        content: None,
        reasoning_content: String::new(),
        tool_calls: vec![all_done],
    }];
    for step in 2..=60u32 {
        done_messages.push(working(step));
    }
    let state = rebuild_reminder_state(&done_messages);
    assert!(state.unfinished().is_none());
    assert!(!state.should_inject(&config), "a done list never fires");
}

/// The wrapper's own folds: the counter grows while the list is unfinished,
/// a write re-anchors, a compaction fires the reminder once whatever the
/// counter, and with the policy off nothing ever fires.
#[test]
fn the_todo_tools_fold_and_fire_on_their_own() {
    let config = deployed_reminder_config(true);
    let state = Rc::new(RefCell::new(TodoState::new()));
    let mut tools = TodoTools::with_reminder(MarkerTools, Rc::clone(&state), config);

    // The list arrives through the tool itself.
    let outcome = tools.call(&todo_write_call("tw"));
    assert!(!outcome.is_error);
    assert!(state.borrow().reminder().unfinished().is_some());

    // 39 folds: nothing due.
    for _ in 0..39 {
        tools.todo_assistant_message();
        assert!(tools.todo_reminder().is_none());
    }
    // The 40th: the reminder fires and is the next anchor.
    tools.todo_assistant_message();
    let text = tools.todo_reminder().expect("the 40th step fires the reminder");
    assert!(text.starts_with("<system-reminder>"));
    assert!(text.contains("wire the reminder"));
    assert!(tools.todo_reminder().is_none(), "one reminder per anchor");

    // A compaction fires it once, whatever the counter.
    tools.todo_compacted();
    let again = tools.todo_reminder().expect("a compaction fires the reminder");
    assert_eq!(again, text, "the same list renders the same reminder");
    assert!(tools.todo_reminder().is_none(), "once after it");

    // A new write re-anchors and clears the compaction flag.
    let outcome = tools.call(&todo_write_call("tw"));
    assert!(!outcome.is_error);
    assert!(tools.todo_reminder().is_none());

    // With the task list off, the same unfinished state never fires — the
    // counter may pass the interval, the reminder stays quiet.
    let mut off = TodoTools::new(MarkerTools, Rc::clone(&state));
    off.todo_compacted();
    for _ in 0..50 {
        off.todo_assistant_message();
    }
    assert!(off.todo_reminder().is_none(), "todo off: no reminder ever");
}