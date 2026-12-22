//! dsh's `todo_write` tool: the task list the agent keeps (ported from
//! `~/deepseek-harness/packages/todo/tool-todo`).
//!
//! The model replaces a whole list with one call; the list belongs to the
//! session. This module is the pure part: parsing and validation with dsh's
//! exact messages, the result text, the session list, the advisory reminder
//! and its text, and the restore text. The tool execution lives in
//! [`crate::todo_tools`], the request schema in [`crate::conversation`].
//!
//! The parallel policy is baked in as dsh's real deployment runs it: several
//! todos may be `in_progress` at once (`allowParallelInProgress: true`, the
//! standard preset), so the description is the parallel variant and no
//! "at most one in_progress" check runs.

use serde_json::Value;

use crate::Message;

/// The model-facing tool name (dsh `TODO_WRITE_TOOL_NAME`).
pub const TODO_WRITE_NAME: &str = "todo_write";

/// The exact tool definition dsh sends, compact, in the request's tools array
/// (name, description and schema byte for byte; the parallel description
/// variant, as the standard preset runs). Key order matches the asset.
pub const TODO_TOOL_JSON: &str = r#"{"type":"function","function":{"name":"todo_write","description":"Record and update a task list to plan multi-step work and show progress; skip it for trivial single-step tasks. Add one todo per concrete step before you start. While work remains, keep the todos being worked on `in_progress`, several only when work runs in parallel. Mark each todo `completed` as soon as it is done.","parameters":{"type":"object","properties":{"todos":{"type":"array","description":"The COMPLETE task list, replacing any previous list.","items":{"type":"object","additionalProperties":false,"properties":{"content":{"type":"string","description":"What the task is — a short imperative line."},"status":{"type":"string","description":"pending (not started) | in_progress (now) | completed (done).","enum":["pending","in_progress","completed"]}},"required":["content","status"]}}},"required":["todos"]}}}"#;

/// A todo item's status. The wire vocabulary is dsh's: `pending`,
/// `in_progress`, `completed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            TodoStatus::Pending => "pending",
            TodoStatus::InProgress => "in_progress",
            TodoStatus::Completed => "completed",
        }
    }

    /// The wire name, or `None` when it is not one of the three.
    pub fn from_wire(value: &str) -> Option<TodoStatus> {
        match value {
            "pending" => Some(TodoStatus::Pending),
            "in_progress" => Some(TodoStatus::InProgress),
            "completed" => Some(TodoStatus::Completed),
            _ => None,
        }
    }
}

/// One todo item: the trimmed content and the status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
}

impl TodoItem {
    /// The reminder line for one item at its 1-based position.
    fn reminder_line(&self, index: usize) -> String {
        format!("{}. [{}] {}", index + 1, self.status.as_str(), json_quote(&self.content))
    }
}

/// Quotes a string the way `JSON.stringify` does for the reminder and the
/// duplicate message: compact, standard escapes, non-ASCII left raw.
fn json_quote(s: &str) -> String {
    serde_json::to_string(s).expect("a &str is always JSON-encodable")
}

/// Parse and validate a `todo_write` arguments object into the stored list.
///
/// Mirrors dsh in two passes: the schema validation first (every violation
/// collected, in schema-walk order), then — only when the schema is clean —
/// the `toTodoList` checks (trim, non-empty, no duplicates). The returned
/// violations are the parts after `invalid arguments: `; the caller renders
/// [`todo_write_error`]. The parallel policy allows several `in_progress`, so
/// no count check runs.
pub fn parse_todos(args: &Value) -> Result<Vec<TodoItem>, Vec<String>> {
    if !args.is_object() {
        return Err(vec!["\"arguments\" must be an object".to_string()]);
    }
    let Some(todos_value) = args.get("todos") else {
        return Err(vec!["missing required property \"todos\"".to_string()]);
    };
    let Some(items) = todos_value.as_array() else {
        return Err(vec!["\"todos\" must be an array".to_string()]);
    };
    // The schema pass: every item checked before any `toTodoList` check.
    let mut violations: Vec<String> = Vec::new();
    let mut parsed: Vec<TodoItem> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            violations.push(format!("\"todos[{index}]\" must be an object"));
            parsed.push(TodoItem {
                content: String::new(),
                status: TodoStatus::Pending,
            });
            continue;
        };
        let mut item_ok = true;
        // content: present, a string.
        let content = match object.get("content") {
            None => {
                violations.push(format!("missing required property \"todos[{index}].content\""));
                item_ok = false;
                None
            }
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => {
                violations.push(format!("\"todos[{index}].content\" must be a string"));
                item_ok = false;
                None
            }
        };
        // status: present, a string, one of the three.
        let status = match object.get("status") {
            None => {
                violations.push(format!("missing required property \"todos[{index}].status\""));
                item_ok = false;
                None
            }
            Some(Value::String(wire)) => match TodoStatus::from_wire(wire) {
                Some(status) => Some(status),
                None => {
                    violations.push(format!(
                        "\"todos[{index}].status\" must be one of [\"pending\",\"in_progress\",\"completed\"]"
                    ));
                    item_ok = false;
                    None
                }
            },
            Some(_) => {
                violations.push(format!("\"todos[{index}].status\" must be a string"));
                item_ok = false;
                None
            }
        };
        // additionalProperties: false — no key beyond the two.
        for key in object.keys() {
            if key != "content" && key != "status" {
                violations.push(format!(
                    "\"todos[{index}].{key}\" is not a declared property (additionalProperties: false)"
                ));
                item_ok = false;
            }
        }
        if item_ok {
            parsed.push(TodoItem {
                content: content.expect("content checked above"),
                status: status.expect("status checked above"),
            });
        }
    }
    if !violations.is_empty() {
        return Err(violations);
    }
    // The `toTodoList` pass: trim, non-empty, no duplicates.
    let mut seen: Vec<String> = Vec::with_capacity(parsed.len());
    let mut stored: Vec<TodoItem> = Vec::with_capacity(parsed.len());
    for (index, item) in parsed.iter().enumerate() {
        let content = item.content.trim();
        if content.is_empty() {
            return Err(vec![format!(
                "todos[{index}].content must be a non-empty string"
            )]);
        }
        if seen.contains(&content.to_string()) {
            return Err(vec![format!(
                "todos[{index}].content duplicates {}",
                json_quote(content)
            )]);
        }
        seen.push(content.to_string());
        stored.push(TodoItem {
            content: content.to_string(),
            status: item.status,
        });
    }
    Ok(stored)
}

/// The tool result text for one invalid call: dsh's `Error: invalid
/// arguments: ` prefix over the joined violations.
pub fn todo_write_error(violations: &[String]) -> String {
    format!("Error: invalid arguments: {}", violations.join("; "))
}

/// The tool result text for one successful call: the counts sentence dsh
/// renders.
pub fn todo_write_result(todos: &[TodoItem]) -> String {
    let pending = todos
        .iter()
        .filter(|item| item.status == TodoStatus::Pending)
        .count();
    let in_progress = todos
        .iter()
        .filter(|item| item.status == TodoStatus::InProgress)
        .count();
    let completed = todos
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    format!(
        "Updated todo list: {pending} pending, {in_progress} in progress, {completed} completed."
    )
}

/// The session's task list: the latest whole replacement. An empty list is a
/// list the agent cleared; the window shows the card only when there is at
/// least one item.
#[derive(Debug, Default, Clone)]
pub struct TodoState {
    pub todos: Vec<TodoItem>,
    reminder: TodoReminderState,
}

impl TodoState {
    /// A session that has not written a list yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// A session whose list was rebuilt from a log (resume): the list is the
    /// one the last successful `todo_write` recorded.
    pub fn with_todos(todos: Vec<TodoItem>) -> Self {
        let mut state = Self::new();
        state.apply(todos);
        state
    }

    /// A session resumed from a log: the list is the one the last successful
    /// `todo_write` recorded, and the reminder's counter is rebuilt by
    /// folding the replayed messages (every assistant message counts, every
    /// valid write re-anchors, every injected reminder re-anchors), so a
    /// resumed session fires the reminder like dsh folds its events.
    pub fn restored(messages: &[Message]) -> Self {
        let mut state = Self::new();
        state.todos = rebuild_from_messages(messages);
        state.reminder = rebuild_reminder_state(messages);
        state
    }

    /// One successful `todo_write`: replace the list and re-anchor the
    /// reminder.
    pub fn apply(&mut self, todos: Vec<TodoItem>) {
        self.reminder.on_write(&todos);
        self.todos = todos;
    }

    /// The list as stored.
    pub fn todos(&self) -> &[TodoItem] {
        &self.todos
    }

    /// The reminder state, for the loop's anchor tracking.
    pub fn reminder(&self) -> &TodoReminderState {
        &self.reminder
    }

    /// The reminder state mutably.
    pub fn reminder_mut(&mut self) -> &mut TodoReminderState {
        &mut self.reminder
    }
}

/// Steps without a `todo_write` after which the advisory reminder enters the
/// conversation (the 2026-12-21 task): 40 is the interval the binary deploys
/// with the task list on. The real 170-step session that motivated the task —
/// where the model stopped updating the list at step 2 of 4 — predates the
/// reminder: it was not wired then, so no interval, dsh's 64 included, could
/// have fired in it.
pub const REMINDER_INTERVAL_STEPS: u32 = 40;

/// The advisory reminder (dsh `todo-reminder`): an unfinished list that stays
/// unchanged across model steps gets a maintenance note injected. Off by
/// default, as in dsh.
#[derive(Debug, Clone, Copy)]
pub struct TodoReminderConfig {
    pub enabled: bool,
    pub interval_steps: u32,
    pub max_reminder_chars: usize,
}

/// The reminder policy dsh-rs deploys with the task list on: the
/// [`REMINDER_INTERVAL_STEPS`] interval and dsh's 16 KiB cap. `enabled` is
/// the binary's task-list flag: with it off the reminder never fires and
/// every request stays byte-identical.
pub fn deployed_reminder_config(enabled: bool) -> TodoReminderConfig {
    TodoReminderConfig {
        enabled,
        interval_steps: REMINDER_INTERVAL_STEPS,
        max_reminder_chars: 16 * 1024,
    }
}

impl Default for TodoReminderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_steps: 64,
            max_reminder_chars: 16 * 1024,
        }
    }
}

/// The reminder's folded state: the unfinished list (or none) and the count
/// of assistant messages since the last anchor.
#[derive(Debug, Default, Clone)]
pub struct TodoReminderState {
    unfinished: Option<Vec<TodoItem>>,
    since_anchor: u32,
    /// A compaction, mask or summary rewrote the conversation since the last
    /// anchor: the list may have left the model's view, so the reminder
    /// fires once after it whatever the counter (the 2026-12-21 task).
    compact_pending: bool,
}

impl TodoReminderState {
    /// The fold of one `todo/write`: an unfinished list re-anchors; an
    /// all-completed (or empty) list clears it. Every write resets the count.
    pub fn on_write(&mut self, todos: &[TodoItem]) {
        self.unfinished = todos
            .iter()
            .any(|item| item.status != TodoStatus::Completed)
            .then(|| todos.to_vec());
        self.since_anchor = 0;
        self.compact_pending = false;
    }

    /// The fold of one assistant message: the count grows while a list is
    /// unfinished.
    pub fn on_assistant_message(&mut self) {
        if self.unfinished.is_some() {
            self.since_anchor += 1;
        }
    }

    /// The fold of one injected reminder: it is the next anchor.
    pub fn on_reminder_injected(&mut self) {
        self.since_anchor = 0;
        self.compact_pending = false;
    }

    /// The fold of one compaction, mask or summary that rewrote the
    /// conversation: the reminder fires once after it, whatever the counter.
    pub fn on_compaction(&mut self) {
        self.compact_pending = true;
    }

    /// Whether the reminder fires before the next model call: a list is
    /// unfinished and the interval has passed, or a compaction rewrote the
    /// conversation since the last anchor.
    pub fn should_inject(&self, config: &TodoReminderConfig) -> bool {
        config.enabled
            && self.unfinished.is_some()
            && (self.since_anchor >= config.interval_steps || self.compact_pending)
    }

    /// The list the reminder would render, when there is one.
    pub fn unfinished(&self) -> Option<&[TodoItem]> {
        self.unfinished.as_deref()
    }

    /// The assistant-message count since the last anchor.
    pub fn since_anchor(&self) -> u32 {
        self.since_anchor
    }
}

/// The reminder's fixed parts, joined as dsh joins them.
const REMINDER_GUIDANCE: &str = "An open task list has remained unchanged while the work continued. Reconcile it with actual progress before proceeding when the list is still useful. Invoke `todo_write` with `todos` set to the entire replacement array: move finished work to `completed` as soon as it finishes, mark work currently underway `in_progress`, and leave later work `pending`. Rebuild the array when its items no longer match the task. If tracking adds no value, clear the recorded list with `todos: []`. Keep this maintenance note out of the response to the user.";
const REMINDER_TRUNCATION_NOTICE: &str =
    "[todo items outside this excerpt omitted; rebuild or clear the list instead of guessing their contents]";

fn reminder_prefix() -> String {
    format!("<system-reminder>\n{REMINDER_GUIDANCE}\n\nCurrent todo list:")
}

/// The character length of the fixed reminder (guidance plus truncation
/// notice plus closing tag), the floor `max_chars` must clear. dsh counts
/// JavaScript string length (UTF-16 code units); `encode_utf16` matches it.
fn min_reminder_chars() -> usize {
    format!("{}\n{}\n</system-reminder>", reminder_prefix(), REMINDER_TRUNCATION_NOTICE)
        .encode_utf16()
        .count()
}

/// Render one reminder for an unfinished list, truncated to `max_chars` the
/// way dsh does: the first unfinished line is the anchor; the line before it
/// and the lines around it are kept while they fit, the rest are replaced by
/// the truncation notice.
pub fn render_reminder(todos: &[TodoItem], max_chars: usize) -> String {
    let lines: Vec<String> = todos
        .iter()
        .enumerate()
        .map(|(index, item)| item.reminder_line(index))
        .collect();
    let prefix = reminder_prefix();
    let complete = format!("{}\n</system-reminder>", join_lines(&prefix, &lines));
    if complete.encode_utf16().count() <= max_chars {
        return complete;
    }
    // The anchor: the first unfinished line. The reminder only renders for an
    // unfinished list, so there is one.
    let Some(first_unfinished) = todos
        .iter()
        .position(|item| item.status != TodoStatus::Completed)
    else {
        return complete;
    };
    let before: Vec<&String> = lines[..first_unfinished].iter().collect();
    let anchor = &lines[first_unfinished];
    let after: Vec<&String> = lines[first_unfinished + 1..].iter().collect();
    let mut kept: Vec<String> = Vec::new();
    let mut chars = min_reminder_chars();
    let mut before = before;
    let take = |kept: &mut Vec<String>,
                chars: &mut usize,
                line: &str,
                prepend: bool| {
        let line_chars = format!("\n{line}").encode_utf16().count();
        if *chars + line_chars > max_chars {
            return false;
        }
        if prepend {
            kept.insert(0, line.to_string());
        } else {
            kept.push(line.to_string());
        }
        *chars += line_chars;
        true
    };
    if take(&mut kept, &mut chars, anchor, false) {
        if let Some(adjacent) = before.last() {
            if take(&mut kept, &mut chars, adjacent, true) {
                before.pop();
            } else {
                before.clear();
            }
        }
        for line in &after {
            if !take(&mut kept, &mut chars, line, false) {
                break;
            }
        }
        for line in before.iter().rev() {
            if !take(&mut kept, &mut chars, line, true) {
                break;
            }
        }
    }
    let mut parts = vec![prefix];
    parts.extend(kept);
    parts.push(REMINDER_TRUNCATION_NOTICE.to_string());
    parts.push("</system-reminder>".to_string());
    parts.join("\n")
}

fn join_lines(prefix: &str, lines: &[String]) -> String {
    let mut out = prefix.to_string();
    for line in lines {
        out.push('\n');
        out.push_str(line);
    }
    out
}

/// The restore text dsh injects when compaction removed the list from view
/// (`todo-restore`), verbatim.
pub fn restore_text(todos: &[TodoItem]) -> String {
    let completed = todos
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    let in_progress = todos
        .iter()
        .filter(|item| item.status == TodoStatus::InProgress)
        .count();
    let pending = todos
        .iter()
        .filter(|item| item.status == TodoStatus::Pending)
        .count();
    let mut out = String::from(
        "Context compaction removed your todo list from view. Its last state was:",
    );
    for item in todos {
        out.push_str(&format!("\n- [{}] {}", item.status.as_str(), item.content));
    }
    out.push_str(
        "\nCompare it with the work already done, then call todo_write with the complete corrected list. Before your final answer, mark every finished todo `completed`.",
    );
    let _ = (completed, in_progress, pending);
    out
}

/// Rebuild the session's list from a replayed conversation: the last
/// `todo_write` call whose arguments validate wins, exactly as dsh's `todos`
/// projection folds the last successful `todo/write`. Invalid calls never
/// changed the list in dsh, so they are skipped here too.
pub fn rebuild_from_messages(messages: &[Message]) -> Vec<TodoItem> {
    let mut todos: Vec<TodoItem> = Vec::new();
    for message in messages {
        let Message::Assistant { tool_calls, .. } = message else {
            continue;
        };
        for call in tool_calls {
            if call.name != TODO_WRITE_NAME {
                continue;
            }
            let Ok(args) = serde_json::from_str::<Value>(&call.arguments) else {
                continue;
            };
            if let Ok(parsed) = parse_todos(&args) {
                todos = parsed;
            }
        }
    }
    todos
}

/// Rebuild the reminder's folded state from a replayed conversation
/// (resume), folding the messages the way the loop folds them: every
/// assistant message counts once while the list is unfinished, every
/// successful `todo_write` call re-anchors (and an all-completed write
/// clears), and every injected reminder — recognized by its prefix —
/// re-anchors. The counter a resumed session starts from is the one the
/// session had when it stopped, as dsh's projections rebuild theirs.
pub fn rebuild_reminder_state(messages: &[Message]) -> TodoReminderState {
    let mut state = TodoReminderState::default();
    let prefix = reminder_prefix();
    for message in messages {
        match message {
            Message::Assistant { tool_calls, .. } => {
                // The reply counts first, like the loop's fold of the
                // assistant/message event; the step's writes re-anchor after.
                state.on_assistant_message();
                for call in tool_calls {
                    if call.name != TODO_WRITE_NAME {
                        continue;
                    }
                    let Ok(args) = serde_json::from_str::<Value>(&call.arguments) else {
                        continue;
                    };
                    if let Ok(parsed) = parse_todos(&args) {
                        state.on_write(&parsed);
                    }
                }
            }
            Message::User(text) => {
                if text.starts_with(&prefix) {
                    state.on_reminder_injected();
                }
            }
            Message::ToolResult { .. } => {}
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_tool_definition_is_compact_and_parses() {
        let value: Value =
            serde_json::from_str(TODO_TOOL_JSON).expect("the tool definition parses");
        assert_eq!(value["type"], "function");
        assert_eq!(value["function"]["name"], TODO_WRITE_NAME);
        // Compact and in key order: re-serializing the parsed value with the
        // default compact separators and the preserved key order changes
        // nothing, so the bytes are exactly dsh's compact definition.
        assert_eq!(
            serde_json::to_string(&value).expect("re-serialize"),
            TODO_TOOL_JSON,
            "compact: re-serializing the parsed definition changes nothing"
        );
        // The schema dsh sends.
        let parameters = &value["function"]["parameters"];
        assert_eq!(parameters["type"], "object");
        assert_eq!(parameters["required"][0], "todos");
        let todos = &parameters["properties"]["todos"];
        assert_eq!(todos["type"], "array");
        assert_eq!(todos["description"], "The COMPLETE task list, replacing any previous list.");
        assert_eq!(todos["items"]["additionalProperties"], false);
        assert_eq!(todos["items"]["required"][0], "content");
        assert_eq!(todos["items"]["required"][1], "status");
    }

    #[test]
    fn a_valid_list_parses_and_trims() {
        let args = json!({"todos": [
            {"content": "  read the sources  ", "status": "completed"},
            {"content": "write the port", "status": "in_progress"},
            {"content": "run the tests", "status": "pending"}
        ]});
        let todos = parse_todos(&args).expect("valid");
        assert_eq!(todos[0].content, "read the sources");
        assert_eq!(todos[0].status, TodoStatus::Completed);
        assert_eq!(todos[1].status, TodoStatus::InProgress);
        assert_eq!(todos[2].status, TodoStatus::Pending);
    }

    #[test]
    fn the_result_text_counts() {
        let todos = vec![
            TodoItem { content: "a".into(), status: TodoStatus::Pending },
            TodoItem { content: "b".into(), status: TodoStatus::InProgress },
            TodoItem { content: "c".into(), status: TodoStatus::Completed },
        ];
        assert_eq!(
            todo_write_result(&todos),
            "Updated todo list: 1 pending, 1 in progress, 1 completed."
        );
        assert_eq!(
            todo_write_result(&[]),
            "Updated todo list: 0 pending, 0 in progress, 0 completed."
        );
    }

    #[test]
    fn several_in_progress_is_allowed() {
        let args = json!({"todos": [
            {"content": "a", "status": "in_progress"},
            {"content": "b", "status": "in_progress"}
        ]});
        let todos = parse_todos(&args).expect("parallel policy allows it");
        assert_eq!(todos.len(), 2);
        assert_eq!(todo_write_result(&todos), "Updated todo list: 0 pending, 2 in progress, 0 completed.");
    }

    #[test]
    fn the_error_texts_match_dsh() {
        // Missing todos.
        assert_eq!(
            todo_write_error(&violations_of(&json!({}))),
            "Error: invalid arguments: missing required property \"todos\""
        );
        // todos not an array.
        assert_eq!(
            todo_write_error(&violations_of(&json!({"todos": "x"}))),
            "Error: invalid arguments: \"todos\" must be an array"
        );
        // Item missing status.
        assert_eq!(
            todo_write_error(&violations_of(&json!({"todos": [{"content": "a"}]}))),
            "Error: invalid arguments: missing required property \"todos[0].status\""
        );
        // Unknown item key.
        assert_eq!(
            todo_write_error(&violations_of(&json!({"todos": [{"content": "a", "status": "pending", "extra": 1}]}))),
            "Error: invalid arguments: \"todos[0].extra\" is not a declared property (additionalProperties: false)"
        );
        // Bad status.
        assert_eq!(
            todo_write_error(&violations_of(&json!({"todos": [{"content": "a", "status": "done"}]}))),
            "Error: invalid arguments: \"todos[0].status\" must be one of [\"pending\",\"in_progress\",\"completed\"]"
        );
        // Empty content.
        assert_eq!(
            todo_write_error(&violations_of(&json!({"todos": [{"content": "   ", "status": "pending"}]}))),
            "Error: invalid arguments: todos[0].content must be a non-empty string"
        );
        // Duplicate content.
        assert_eq!(
            todo_write_error(&violations_of(&json!({"todos": [{"content": "a", "status": "pending"}, {"content": "a", "status": "completed"}]}))),
            "Error: invalid arguments: todos[1].content duplicates \"a\""
        );
    }

    fn violations_of(args: &Value) -> Vec<String> {
        parse_todos(args).expect_err("invalid")
    }

    #[test]
    fn an_empty_list_is_a_list() {
        let todos = parse_todos(&json!({"todos": []})).expect("empty is valid");
        assert!(todos.is_empty());
        assert_eq!(todo_write_result(&todos), "Updated todo list: 0 pending, 0 in progress, 0 completed.");
    }

    #[test]
    fn rebuild_takes_the_last_valid_write() {
        let messages = vec![
            Message::Assistant {
                content: None,
                reasoning_content: String::new(),
                tool_calls: vec![crate::ToolCall {
                    id: "1".into(),
                    name: TODO_WRITE_NAME.into(),
                    arguments: json!({"todos": [{"content": "first", "status": "in_progress"}]}).to_string(),
                }],
            },
            Message::Assistant {
                content: None,
                reasoning_content: String::new(),
                tool_calls: vec![crate::ToolCall {
                    id: "2".into(),
                    name: TODO_WRITE_NAME.into(),
                    arguments: json!({"todos": [{"content": "bad", "status": "done"}]}).to_string(),
                }],
            },
            Message::Assistant {
                content: None,
                reasoning_content: String::new(),
                tool_calls: vec![crate::ToolCall {
                    id: "3".into(),
                    name: TODO_WRITE_NAME.into(),
                    arguments: json!({"todos": [{"content": "second", "status": "completed"}]}).to_string(),
                }],
            },
        ];
        let todos = rebuild_from_messages(&messages);
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].content, "second");
        assert_eq!(todos[0].status, TodoStatus::Completed);
    }

    #[test]
    fn the_reminder_renders_and_truncates() {
        let todos = vec![
            TodoItem { content: "done".into(), status: TodoStatus::Completed },
            TodoItem { content: "now".into(), status: TodoStatus::InProgress },
            TodoItem { content: "later".into(), status: TodoStatus::Pending },
        ];
        let full = render_reminder(&todos, 16 * 1024);
        assert!(full.starts_with("<system-reminder>\n"));
        assert!(full.contains("Current todo list:\n1. [completed] \"done\"\n2. [in_progress] \"now\"\n3. [pending] \"later\"\n</system-reminder>"));
        // A list long enough that the full text clears any reasonable cap
        // forces the truncation path: the fixed notice rides in, and the
        // result never exceeds the cap (the cap must clear the fixed minimum,
        // which is what `min_reminder_chars` is).
        let long: Vec<TodoItem> = (0..6)
            .map(|i| TodoItem {
                content: format!("task number {i}, long enough that the reminder exceeds the cap"),
                status: if i == 0 { TodoStatus::Completed } else { TodoStatus::Pending },
            })
            .collect();
        let cap = min_reminder_chars() + 40;
        let full_long = render_reminder(&long, 16 * 1024);
        assert!(
            full_long.encode_utf16().count() > cap,
            "the long list exceeds the cap, so truncation must run"
        );
        let truncated = render_reminder(&long, cap);
        assert!(truncated.contains(REMINDER_TRUNCATION_NOTICE));
        assert!(truncated.encode_utf16().count() <= cap);
    }

    #[test]
    fn the_reminder_folds_like_dsh() {
        let mut state = TodoReminderState::default();
        let config = TodoReminderConfig { enabled: true, interval_steps: 2, max_reminder_chars: 16 * 1024 };
        // No list: nothing fires.
        assert!(!state.should_inject(&config));
        // An unfinished write anchors.
        state.on_write(&[TodoItem { content: "a".into(), status: TodoStatus::InProgress }]);
        assert!(!state.should_inject(&config));
        state.on_assistant_message();
        assert!(!state.should_inject(&config));
        state.on_assistant_message();
        assert!(state.should_inject(&config));
        // An injected reminder re-anchors.
        state.on_reminder_injected();
        assert!(!state.should_inject(&config));
        // An all-completed write clears the list.
        state.on_write(&[TodoItem { content: "a".into(), status: TodoStatus::Completed }]);
        assert!(state.unfinished().is_none());
        assert!(!state.should_inject(&config));
        // Off by default.
        let off = TodoReminderConfig::default();
        assert!(!off.enabled);
        assert_eq!(off.interval_steps, 64);
        assert_eq!(off.max_reminder_chars, 16 * 1024);
    }

    #[test]
    fn the_restore_text_matches_dsh() {
        let todos = vec![
            TodoItem { content: "done".into(), status: TodoStatus::Completed },
            TodoItem { content: "now".into(), status: TodoStatus::InProgress },
        ];
        let text = restore_text(&todos);
        assert!(text.starts_with("Context compaction removed your todo list from view. Its last state was:\n- [completed] done\n- [in_progress] now\n"));
        assert!(text.ends_with("Compare it with the work already done, then call todo_write with the complete corrected list. Before your final answer, mark every finished todo `completed`."));
    }
}