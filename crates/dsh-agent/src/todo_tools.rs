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

use crate::agent_loop::{ApprovalMoment, ToolOutcome, Tools};
use crate::todo::{
    TodoReminderConfig, parse_todos, render_reminder, todo_write_error, todo_write_result,
    TodoState, TODO_WRITE_NAME,
};
use crate::ToolCall;

/// A [`Tools`] wrapper that owns the session's `todo_write`.
pub struct TodoTools<T: Tools> {
    inner: T,
    state: Rc<RefCell<TodoState>>,
    reminder_config: TodoReminderConfig,
}

impl<T: Tools> TodoTools<T> {
    /// Wraps `inner`, sharing the session's todo state. The advisory
    /// reminder stays off: every request is byte-identical, as the recorded
    /// fixtures prove.
    pub fn new(inner: T, state: Rc<RefCell<TodoState>>) -> Self {
        Self {
            inner,
            state,
            reminder_config: TodoReminderConfig::default(),
        }
    }

    /// Wraps `inner`, sharing the session's todo state and the reminder
    /// policy the binary deploys (the 2026-12-21 task): with the policy
    /// enabled the loop folds the assistant messages and the compactions
    /// through it and takes the reminder text when one is due.
    pub fn with_reminder(
        inner: T,
        state: Rc<RefCell<TodoState>>,
        reminder_config: TodoReminderConfig,
    ) -> Self {
        Self {
            inner,
            state,
            reminder_config,
        }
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

    /// Forward to the inner tools, so the approval moments of an escalated
    /// call reach the loop as they happen (this task).
    fn call_with_approval_moments(
        &mut self,
        call: &ToolCall,
        on_moment: &mut dyn FnMut(ApprovalMoment<'_>),
    ) -> ToolOutcome {
        if call.name == TODO_WRITE_NAME {
            return self.todo_write(call);
        }
        self.inner.call_with_approval_moments(call, on_moment)
    }

    fn drain_job_events(&mut self) -> Vec<(String, Value)> {
        self.inner.drain_job_events()
    }

    fn todo_assistant_message(&mut self) {
        self.state.borrow_mut().reminder_mut().on_assistant_message();
    }

    fn todo_compacted(&mut self) {
        self.state.borrow_mut().reminder_mut().on_compaction();
    }

    fn todo_reminder(&mut self) -> Option<String> {
        let text = {
            let state = self.state.borrow();
            if !state.reminder().should_inject(&self.reminder_config) {
                return None;
            }
            let unfinished = state.reminder().unfinished()?;
            render_reminder(unfinished, self.reminder_config.max_reminder_chars)
        };
        // Taking the reminder is the anchor: the loop pushes it at the END
        // of the conversation and logs it as dsh logs its `todo-reminder`
        // message, and the count starts from zero again.
        self.state.borrow_mut().reminder_mut().on_reminder_injected();
        Some(text)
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