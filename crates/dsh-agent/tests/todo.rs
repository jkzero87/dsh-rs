//! The `todo_write` task list, end to end at the seams the task names: the
//! tool's result, a full list update, a resumed session rebuilding its list
//! from the log, and the request with and without the tool. The byte-for-byte
//! tool definition itself is pinned by the unit tests in `src/todo.rs` against
//! dsh's oracle; here the seams are exercised through the public types.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::Value;

use dsh_agent::agent_loop::{ToolOutcome, Tools};
use dsh_agent::conversation::Conversation;
use dsh_agent::todo::{
    TodoItem, TodoState, TodoStatus, TODO_TOOL_JSON, TODO_WRITE_NAME, rebuild_from_messages,
    todo_write_result,
};
use dsh_agent::todo_tools::TodoTools;
use dsh_agent::{Message, RequestHead, ToolCall};

fn head() -> RequestHead {
    RequestHead {
        model: "test-model".to_string(),
        max_completion_tokens: 1000,
        reasoning_effort: "medium".to_string(),
    }
}

/// A tool that records nothing and answers with a marker, so a test can see
/// the wrapper only takes `todo_write` and delegates the rest.
struct EchoTools;

impl Tools for EchoTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        ToolOutcome {
            content: format!("echo:{}", call.name),
            is_error: false,
            approvals: Vec::new(),
        }
    }
}

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: "c1".into(),
        name: name.into(),
        arguments: arguments.into(),
    }
}

#[test]
fn the_tool_answers_with_dshs_result_text() {
    let state = Rc::new(RefCell::new(TodoState::new()));
    let mut tools = TodoTools::new(EchoTools, Rc::clone(&state));
    let outcome = tools.call(&call(
        TODO_WRITE_NAME,
        r#"{"todos":[
            {"content":"read the sources","status":"completed"},
            {"content":"write the port","status":"in_progress"},
            {"content":"run the tests","status":"pending"}]}"#,
    ));
    assert!(!outcome.is_error);
    assert_eq!(
        outcome.content,
        "Updated todo list: 1 pending, 1 in progress, 1 completed."
    );
    assert_eq!(state.borrow().todos().len(), 3);
}

#[test]
fn a_full_update_replaces_the_whole_list() {
    let state = Rc::new(RefCell::new(TodoState::new()));
    let mut tools = TodoTools::new(EchoTools, Rc::clone(&state));
    // The first write: three pending items.
    let outcome = tools.call(&call(
        TODO_WRITE_NAME,
        r#"{"todos":[
            {"content":"a","status":"pending"},
            {"content":"b","status":"pending"},
            {"content":"c","status":"pending"}]}"#,
    ));
    assert!(!outcome.is_error);
    assert_eq!(
        outcome.content,
        "Updated todo list: 3 pending, 0 in progress, 0 completed."
    );
    assert_eq!(state.borrow().todos().len(), 3);
    // The full update: the complete replacement array — a and b completed, c
    // in progress, and a new d. The previous list is gone, item by item.
    let outcome = tools.call(&call(
        TODO_WRITE_NAME,
        r#"{"todos":[
            {"content":"a","status":"completed"},
            {"content":"b","status":"completed"},
            {"content":"c","status":"in_progress"},
            {"content":"d","status":"pending"}]}"#,
    ));
    assert!(!outcome.is_error);
    assert_eq!(
        outcome.content,
        "Updated todo list: 1 pending, 1 in progress, 2 completed."
    );
    let guard = state.borrow();
    let todos = guard.todos();
    assert_eq!(todos.len(), 4);
    assert_eq!(todos[0].content, "a");
    assert_eq!(todos[0].status, TodoStatus::Completed);
    assert_eq!(todos[2].status, TodoStatus::InProgress);
    assert_eq!(todos[3].content, "d");
    assert_eq!(todos[3].status, TodoStatus::Pending);
}

#[test]
fn a_resumed_session_rebuilds_the_list_from_its_log() {
    // The messages a session log replays: the assistant's `todo_write` calls.
    // The last valid one is the list the resumed session keeps, exactly as
    // dsh's restore folds the last successful `todo/write`.
    let messages = vec![
        Message::User("do the task".into()),
        Message::Assistant {
            content: None,
            reasoning_content: String::new(),
            tool_calls: vec![ToolCall {
                id: "1".into(),
                name: TODO_WRITE_NAME.into(),
                arguments: r#"{"todos":[
                    {"content":"first","status":"in_progress"},
                    {"content":"second","status":"pending"}]}"#
                    .into(),
            }],
        },
        Message::ToolResult {
            content: todo_write_result(&[
                TodoItem {
                    content: "first".into(),
                    status: TodoStatus::InProgress,
                },
                TodoItem {
                    content: "second".into(),
                    status: TodoStatus::Pending,
                },
            ]),
            tool_call_id: "1".into(),
        },
        Message::Assistant {
            content: None,
            reasoning_content: String::new(),
            tool_calls: vec![ToolCall {
                id: "2".into(),
                name: TODO_WRITE_NAME.into(),
                arguments: r#"{"todos":[{"content":"only","status":"completed"}]}"#.into(),
            }],
        },
    ];
    let rebuilt = rebuild_from_messages(&messages);
    assert_eq!(rebuilt.len(), 1);
    assert_eq!(rebuilt[0].content, "only");
    assert_eq!(rebuilt[0].status, TodoStatus::Completed);
    // The resumed session seeds its state with the rebuilt list.
    let state = TodoState::with_todos(rebuilt);
    assert_eq!(state.todos().len(), 1);
    assert_eq!(state.todos()[0].content, "only");
}

#[test]
fn the_request_with_the_tool_carries_it_byte_for_byte() {
    let mut conversation = Conversation::new_with_exe(&head(), None, None, true, false);
    conversation.push(&Message::User("hello".into()));
    let request = conversation.request().to_string();
    // The tool definition rides in the request verbatim: it is inserted as
    // raw JSON, never re-serialized, so the exact bytes are there.
    assert!(
        request.contains(TODO_TOOL_JSON),
        "todo_write is in the tools array"
    );
    // And it parses to dsh's schema: the todos array, its required key, and
    // the items that reject undeclared properties.
    let body: Value = serde_json::from_str(&request).expect("request JSON");
    let tools = body["tools"].as_array().expect("tools array");
    let todo = tools
        .iter()
        .find(|t| t["function"]["name"] == TODO_WRITE_NAME)
        .expect("todo_write is in the tools array");
    assert_eq!(todo["type"], "function");
    let parameters = &todo["function"]["parameters"];
    assert_eq!(parameters["required"][0], "todos");
    let todos = &parameters["properties"]["todos"];
    assert_eq!(todos["type"], "array");
    assert_eq!(todos["items"]["additionalProperties"], false);
    assert_eq!(todos["items"]["required"][0], "content");
    assert_eq!(todos["items"]["required"][1], "status");
}

#[test]
fn without_the_tool_the_request_is_byte_identical() {
    let mut conversation = Conversation::new_with_exe(&head(), None, None, false, false);
    conversation.push(&Message::User("hello".into()));
    let request = conversation.request().to_string();
    // The tool is not there.
    assert!(
        !request.contains(TODO_TOOL_JSON),
        "no todo_write without the flag"
    );
    // The tools array is the asset byte for byte: every request stays exactly
    // as it was before the piece, so the recorded fixtures pass unchanged.
    let marker = ",\"tools\":";
    let start = request.find(marker).expect("tools marker") + marker.len();
    let end = request[start..]
        .find(",\"reasoning_effort\":")
        .map(|i| start + i)
        .expect("effort marker");
    let tools = &request[start..end];
    assert_eq!(tools, include_str!("../src/assets/tools.json"));
}