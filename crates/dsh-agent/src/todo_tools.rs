//! The `todo_write` tool execution: it intercepts the tool's calls, keeps the
//! session's task list, and delegates every other call to the inner tools.
//!
//! The list belongs to the session, so the state is an [`Rc<RefCell<..>>`]
//! the wrapper shares with whoever owns the session (the serve runtime holds
//! one per session; `exec` holds one for its single turn). The wrapper is
//! built per turn but the state outlives it, which is what lets a resumed
//! session rebuild the list from its log.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::Value;

use crate::agent_loop::{ToolOutcome, Tools};
use crate::todo::{
    parse_todos, todo_write_error, todo_write_result, TodoState, TODO_WRITE_NAME,
};
use crate::ToolCall;

/// A [`Tools`] wrapper that owns the session's `todo_write`.
pub struct TodoTools<T: Tools> {
    inner: T,
    state: Rc<RefCell<TodoState>>,
}

impl<T: Tools> TodoTools<T> {
    /// Wraps `inner`, sharing the session's todo state.
    pub fn new(inner: T, state: Rc<RefCell<TodoState>>) -> Self {
        Self { inner, state }
    }

    /// One `todo_write` call: parse, validate, update the list, and answer
    /// with dsh's result text or error text.
    fn todo_write(&self, call: &ToolCall) -> ToolOutcome {
        let args: Value = match serde_json::from_str(&call.arguments) {
            Ok(value) => value,
            Err(_) => {
                return ToolOutcome {
                    content: todo_write_error(&["\"arguments\" must be an object".to_string()]),
                    is_error: true,
                    approvals: Vec::new(),
                };
            }
        };
        match parse_todos(&args) {
            Ok(todos) => {
                self.state.borrow_mut().apply(todos.clone());
                ToolOutcome {
                    content: todo_write_result(&todos),
                    is_error: false,
                    approvals: Vec::new(),
                }
            }
            Err(violations) => ToolOutcome {
                content: todo_write_error(&violations),
                is_error: true,
                approvals: Vec::new(),
            },
        }
    }
}

impl<T: Tools> Tools for TodoTools<T> {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        if call.name == TODO_WRITE_NAME {
            return self.todo_write(call);
        }
        self.inner.call(call)
    }

    fn drain_job_events(&mut self) -> Vec<(String, Value)> {
        self.inner.drain_job_events()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool that records what it was asked and answers with a marker, so a
    /// test can see the wrapper only takes `todo_write`.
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
    fn a_todo_write_updates_the_list_and_answers() {
        let state = Rc::new(RefCell::new(TodoState::new()));
        let mut tools = TodoTools::new(EchoTools, Rc::clone(&state));
        let outcome = tools.call(&call(
            "todo_write",
            r#"{"todos":[{"content":"a","status":"in_progress"},{"content":"b","status":"pending"}]}"#,
        ));
        assert!(!outcome.is_error);
        assert_eq!(
            outcome.content,
            "Updated todo list: 1 pending, 1 in progress, 0 completed."
        );
        assert_eq!(state.borrow().todos().len(), 2);
    }

    #[test]
    fn an_invalid_todo_write_errors_without_changing_the_list() {
        let state = Rc::new(RefCell::new(TodoState::new()));
        let mut tools = TodoTools::new(EchoTools, Rc::clone(&state));
        let outcome = tools.call(&call("todo_write", r#"{"todos":[]}"#));
        assert!(!outcome.is_error);
        assert_eq!(state.borrow().todos().len(), 0);
        let outcome = tools.call(&call("todo_write", r#"{"todos":[{"content":"x","status":"done"}]}"#));
        assert!(outcome.is_error);
        assert_eq!(
            outcome.content,
            "Error: invalid arguments: \"todos[0].status\" must be one of [\"pending\",\"in_progress\",\"completed\"]"
        );
        // The invalid call left the previous (empty) list alone.
        assert_eq!(state.borrow().todos().len(), 0);
    }

    #[test]
    fn every_other_tool_delegates() {
        let state = Rc::new(RefCell::new(TodoState::new()));
        let mut tools = TodoTools::new(EchoTools, Rc::clone(&state));
        let outcome = tools.call(&call("read", "{}"));
        assert_eq!(outcome.content, "echo:read");
        assert!(state.borrow().todos().is_empty());
    }
}