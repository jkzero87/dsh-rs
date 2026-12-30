//! Two-agent turns in the main chat: one line per agent step.
//!
//! A pair turn arrives as `pair/plan`, `pair/step` and `pair/event`
//! envelopes whose `data` is the pair line (agent and task added by
//! `pair_event`), plus `session.delta` / `approval/request` frames that
//! carry an `agent`. Each step is a fresh inner session, so the inner
//! events go to a step's own [`ChatState`] — the same reader as the main
//! chat — and the main list only grows with one `ItemKind::AgentStep`
//! item per step, its title as text. The step itself lives in
//! [`ChatState::pair_steps`], keyed by the item's index.

use serde_json::Value;
use std::time::Instant;

use crate::state::{
    AppMsg, Changes, ChatState, DeltaEffect, Item, ItemKind, TodoEntry, TodoStatus,
};

/// One step of a two-agent turn: the agent, its task, the word of the
/// step (`write`, `review`, `fix`, `join`, or `plan` for the planner's
/// implicit step), the task title, the start and end times in epoch
/// milliseconds, whether it is still running, and its own inner session
/// state with the session's cwd.
pub struct AgentStep {
    pub agent: String,
    pub task: Option<usize>,
    pub word: String,
    pub title: String,
    pub start: Option<u64>,
    pub end: Option<u64>,
    pub running: bool,
    /// The person opened the block by hand. A running block is open
    /// regardless; when the step ends it folds unless this is set.
    pub user_expanded: bool,
    /// The person clicked "N earlier rows": show every inner row, not
    /// only the last [`AGENT_BLOCK_LAST_ROWS`].
    pub show_all: bool,
    pub inner: Box<crate::state::ChatState>,
    /// The inner `Changes` of the last `pair/event` applied to this
    /// step, for the UI to sync inner markdown states. Taken by `sync`.
    pub(crate) pending_inner: Changes,
}

/// A running block shows its last this many rendered rows.
pub const AGENT_BLOCK_LAST_ROWS: usize = 8;

impl AgentStep {
    /// How long the step took, when both times are known.
    pub fn duration_ms(&self) -> Option<u64> {
        let (start, end) = (self.start?, self.end?);
        end.checked_sub(start)
    }

    /// Whether the block is open: a running step always is, a finished
    /// one only when the person opened it.
    pub fn is_open(&self) -> bool {
        self.running || self.user_expanded
    }

    /// The inner item index the block starts drawing at: the last
    /// [`AGENT_BLOCK_LAST_ROWS`] rendered rows while the step runs
    /// (unless the person showed them all), everything once it ends
    /// or when `show_all` is set. Hidden members of a closed run do
    /// not count as rows.
    pub fn inner_window_start(&self) -> usize {
        if !self.running || self.show_all {
            return 0;
        }
        let rendered: Vec<usize> = (0..self.inner.items.len())
            .filter(|&index| !self.inner_hidden().contains(&index))
            .collect();
        if rendered.len() <= AGENT_BLOCK_LAST_ROWS {
            0
        } else {
            rendered[rendered.len() - AGENT_BLOCK_LAST_ROWS]
        }
    }

    /// How many rendered rows sit above the window — the count the
    /// "N earlier rows" line says. Zero when the window starts at 0.
    pub fn earlier_inner_rows(&self) -> usize {
        let start = self.inner_window_start();
        if start == 0 {
            0
        } else {
            (0..start)
                .filter(|index| !self.inner_hidden().contains(index))
                .count()
        }
    }

    /// Inner item indices hidden inside a closed run.
    fn inner_hidden(&self) -> std::collections::HashSet<usize> {
        let mut hidden = std::collections::HashSet::new();
        for run in crate::state::agent_step_runs(&self.inner.items, self.running) {
            if !self.inner.step_run_open(run.start) {
                for index in run.start + 1..run.start + run.len {
                    hidden.insert(index);
                }
            }
        }
        hidden
    }
}

impl crate::state::ChatState {
    /// The step behind the `AgentStep` item at `index`, if any.
    pub(crate) fn agent_step(&self, index: usize) -> Option<&AgentStep> {
        self.pair_steps.get(&index)
    }

    pub(crate) fn agent_step_mut(&mut self, index: usize) -> Option<&mut AgentStep> {
        self.pair_steps.get_mut(&index)
    }

    /// A click on a step's line: toggle the person's open mark. A
    /// running block stays open regardless; the mark decides whether
    /// it stays open when the step ends.
    pub(crate) fn toggle_agent_step(&mut self, index: usize) -> bool {
        let Some(step) = self.pair_steps.get_mut(&index) else {
            return false;
        };
        step.user_expanded = !step.user_expanded;
        step.user_expanded
    }

    /// A click on "N earlier rows": show every inner row.
    pub(crate) fn toggle_agent_show_all(&mut self, index: usize) {
        if let Some(step) = self.pair_steps.get_mut(&index) {
            step.show_all = !step.show_all;
        }
    }

    /// The context tokens of the open step of each agent, in item order
    /// (the order the steps opened), each with the window of the step's
    /// last `context/parts` event (2026-12-29): `None` while its events
    /// carry none — the caller falls back to the default. `None` tokens
    /// for a step with no usage yet.
    pub fn open_agent_context_tokens(&self) -> Vec<(String, Option<u64>, Option<u64>)> {
        let mut open: Vec<(usize, String, Option<u64>, Option<u64>)> = self
            .pair_open
            .iter()
            .filter_map(|(agent, &index)| {
                self.pair_steps
                    .get(&index)
                    .map(|step| {
                        (
                            index,
                            agent.clone(),
                            step.inner.context_tokens,
                            step.inner.context_parts.map(|parts| parts.window),
                        )
                    })
            })
            .collect();
        open.sort_by_key(|(index, _, _, _)| *index);
        open.into_iter()
            .map(|(_, agent, tokens, window)| (agent, tokens, window))
            .collect()
    }

    fn note_agent_step_changed(ch: &mut Changes, index: usize) {
        if !ch.agent_steps_changed.contains(&index) {
            ch.agent_steps_changed.push(index);
        }
    }

    /// Open a step for `agent` and append its one main-list item.
    /// A step already open for the agent closes first.
    fn open_agent_step(
        &mut self,
        agent: &str,
        task: Option<usize>,
        word: &str,
        title: &str,
        ch: &mut Changes,
    ) -> usize {
        if self.pair_open.contains_key(agent) {
            self.close_agent_step_for(agent, ch);
        }
        let index = self.items.len();
        self.push_item(
            Item {
                kind: ItemKind::AgentStep,
                text: title.to_string(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: self.last_event_millis,
            },
            ch,
        );
        let step = AgentStep {
            agent: agent.to_string(),
            task,
            word: word.to_string(),
            title: title.to_string(),
            start: self.last_event_millis,
            end: None,
            running: true,
            user_expanded: false,
            show_all: false,
            inner: Box::new(crate::state::ChatState::new(self.cwd.clone())),
            pending_inner: Changes::default(),
        };
        self.pair_steps.insert(index, step);
        self.pair_open.insert(agent.to_string(), index);
        Self::note_agent_step_changed(ch, index);
        index
    }

    /// Close the open step of `agent`, stamping its end time.
    fn close_agent_step_for(&mut self, agent: &str, ch: &mut Changes) {
        let Some(index) = self.pair_open.remove(agent) else {
            return;
        };
        if let Some(step) = self.pair_steps.get_mut(&index) {
            step.running = false;
            step.end = self.last_event_millis;
        }
        Self::note_agent_step_changed(ch, index);
    }

    /// Close every open step: `turn/end` and the death of the server.
    pub(crate) fn close_all_agent_steps(&mut self, ch: &mut Changes) {
        let indices: Vec<usize> = self.pair_open.values().cloned().collect();
        self.pair_open.clear();
        for index in indices {
            if let Some(step) = self.pair_steps.get_mut(&index) {
                step.running = false;
                step.end = self.last_event_millis;
            }
            Self::note_agent_step_changed(ch, index);
        }
    }

    fn close_plan_steps(&mut self, ch: &mut Changes) {
        let agents: Vec<String> = self
            .pair_open
            .iter()
            .filter(|(_, &index)| {
                self.pair_steps
                    .get(&index)
                    .is_some_and(|step| step.word == "plan")
            })
            .map(|(agent, _)| agent.clone())
            .collect();
        for agent in agents {
            self.close_agent_step_for(&agent, ch);
        }
    }

    fn set_todo_status(&mut self, task: usize, status: TodoStatus, ch: &mut Changes) {
        if let Some(todos) = self.todos.as_mut() {
            if let Some(entry) = todos.get_mut(task) {
                if entry.status != status {
                    entry.status = status;
                    ch.todos_changed = true;
                }
            }
        }
    }

    /// One `pair/step`: started opens a step; not started closes it.
    /// A write, review or fix starting puts its task in progress; the
    /// end of a join puts it completed.
    pub(crate) fn apply_pair_step(&mut self, data: &Value, ch: &mut Changes) {
        let Some(agent) = data
            .get("agent")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let Some(word) = data.get("step").and_then(Value::as_str) else {
            return;
        };
        let started = data.get("started").and_then(Value::as_bool).unwrap_or(false);
        let task = data.get("task").and_then(Value::as_u64).map(|n| n as usize);
        let title = data.get("title").and_then(Value::as_str).unwrap_or_default();
        if started {
            if matches!(word, "write" | "review" | "fix") {
                if let Some(task) = task {
                    self.set_todo_status(task, TodoStatus::InProgress, ch);
                }
            }
            self.open_agent_step(agent, task, word, title, ch);
        } else {
            self.close_agent_step_for(agent, ch);
            if word == "join" {
                if let Some(task) = task {
                    self.set_todo_status(task, TodoStatus::Completed, ch);
                }
            }
        }
    }

    /// One `pair/plan`: close the plan step and fill the main todos
    /// with the tasks' titles, all pending.
    pub(crate) fn apply_pair_plan(&mut self, data: &Value, ch: &mut Changes) {
        self.close_plan_steps(ch);
        let tasks = data
            .get("tasks")
            .and_then(Value::as_array)
            .or_else(|| data.get("plan").and_then(|plan| plan.get("tasks")).and_then(Value::as_array));
        let Some(tasks) = tasks else {
            return;
        };
        self.todos = Some(
            tasks
                .iter()
                .filter_map(|task| {
                    task.get("title")
                        .and_then(Value::as_str)
                        .map(|title| TodoEntry {
                            content: title.to_string(),
                            status: TodoStatus::Pending,
                        })
                })
                .collect(),
        );
        self.todos_stale = false;
        ch.todos_changed = true;
    }

    /// One `pair/event`: a `session.event` frame goes to the open step
    /// of its agent — with no open step, a plan step opens, but only
    /// for a frame with `task: null` (the planner's frames); a frame
    /// carrying a task with no open step, such as one that arrives
    /// after its step ended, is ignored. `user/message`, the agent's
    /// instructions, is dropped. Other methods are ignored. An inner
    /// `assistant/message` also adds its usage to the main token
    /// totals, once.
    pub(crate) fn apply_pair_event(&mut self, data: &Value, ch: &mut Changes) {
        let Some(agent) = data
            .get("agent")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        if data.get("method").and_then(Value::as_str) != Some("session.event") {
            return;
        }
        let Some(inner_env) = data
            .get("params")
            .and_then(|params| params.get("event"))
            .cloned()
        else {
            return;
        };
        let Some(inner_ty) = inner_env.get("type").and_then(Value::as_str) else {
            return;
        };
        if inner_ty == "user/message" {
            return;
        }
        let index = match self.pair_open.get(agent) {
            Some(&index) => index,
            None => {
                // Only a frame with `task: null` may open the implicit
                // plan step; a frame with a task and no open step is
                // late and is ignored.
                let task_is_null = matches!(data.get("task"), None | Some(Value::Null));
                if !task_is_null {
                    return;
                }
                self.open_agent_step(agent, None, "plan", "Planning", ch)
            }
        };
        if let Some(step) = self.pair_steps.get_mut(&index) {
            step.pending_inner = step.inner.apply(AppMsg::Event(inner_env.clone()));
        }
        if inner_ty == "assistant/message" {
            if let Some(inner_data) = inner_env.get("data") {
                self.fold_usage_totals(inner_data);
            }
        }
        Self::note_agent_step_changed(ch, index);
    }

    /// One `session.delta` of an agent: it goes to the inner state of
    /// the agent's open step, opening a plan step when there is none —
    /// only when `task` is `None` (`task: null`), the same rule as
    /// `pair/event`. A delta with a task and no open step is late and
    /// is ignored. Returns the step's main item index, the main
    /// `Changes` (an appended plan step, or an `agent_steps_changed`
    /// mark) and the inner delta's effect, or `None` when the delta
    /// was ignored.
    pub fn apply_agent_delta(
        &mut self,
        agent: &str,
        task: Option<usize>,
        step: u64,
        kind: &str,
        text: &str,
        now: Instant,
    ) -> Option<(usize, Changes, DeltaEffect)> {
        let mut ch = Changes::default();
        if agent.is_empty() {
            return None;
        }
        let index = match self.pair_open.get(agent) {
            Some(&index) => index,
            None => {
                if task.is_some() {
                    return None;
                }
                self.open_agent_step(agent, None, "plan", "Planning", &mut ch)
            }
        };
        let (inner_ch, effect) = match self.pair_steps.get_mut(&index) {
            Some(agent_step) => agent_step.inner.apply_delta(step, kind, text, now),
            None => return None,
        };
        if !matches!(effect, DeltaEffect::Ignored) || inner_ch.appended > 0 {
            Self::note_agent_step_changed(&mut ch, index);
        }
        Some((index, ch, effect))
    }
}

/// The dock's values for one open agent step: the agent's name and its
/// live numbers. A value the events do not carry is `None` — the dock
/// shows a dash, never invents one.
pub struct AgentDockValues {
    pub agent: String,
    pub speed: Option<f32>,
    pub context: Option<u64>,
    pub context_window: Option<u64>,
    pub cache: Option<u8>,
    pub steps: Option<u64>,
}

/// One entry per open step of `state`, taken from `pair_open` /
/// `pair_steps`: speed from the step's inner `live_rate(now)`, context
/// and window from the inner usage, cache from the inner cache
/// percent, steps from the inner step counter. Sorted by agent name so
/// A comes first. An empty `pair_open` gives an empty vec.
pub fn open_agent_dock_values(state: &ChatState, now: Instant) -> Vec<AgentDockValues> {
    let mut rows: Vec<AgentDockValues> = state
        .pair_steps
        .iter()
        .filter(|(_, step)| step.is_open())
        .map(|(_, step)| AgentDockValues {
            agent: step.agent.clone(),
            speed: step.inner.live_rate(now),
            context: step.inner.context_tokens,
            context_window: step.inner.context_parts.map(|parts| parts.window),
            cache: step.inner.cache_percent,
            steps: Some(step.inner.step),
        })
        .collect();
    rows.sort_by(|a, b| a.agent.cmp(&b.agent));
    rows
}

/// The pair of adjacent items the chat draws side by side:
/// `Some((first, second))` when the items at `index` and `index + 1`
/// are both `AgentStep` items
/// whose steps are open (`is_open`) and belong to different agents, the
/// agent named "A" first. Not adjacent, the same agent, or a closed
/// step gives `None`.
pub fn agent_step_pair(state: &ChatState, index: usize) -> Option<(usize, usize)> {
    let first = agent_step_at(state, index)?;
    let second = agent_step_at(state, index + 1)?;
    if !first.is_open() || !second.is_open() || first.agent == second.agent {
        return None;
    }
    if first.agent <= second.agent {
        Some((index, index + 1))
    } else {
        Some((index + 1, index))
    }
}

/// The open-or-not step behind the `AgentStep` item at `index`, if any.
fn agent_step_at(state: &ChatState, index: usize) -> Option<&AgentStep> {
    let item = state.items.get(index)?;
    if item.kind != ItemKind::AgentStep {
        return None;
    }
    state.agent_step(index)
}

/// The narrowest a pair block may be to stay readable: below twice
/// this, two blocks stack instead of sitting side by side.
pub const PAIR_BLOCK_MIN_WIDTH: f32 = 340.;

/// Whether the reading width fits two pair blocks side by side:
/// `reading_width >= 2.0 * PAIR_BLOCK_MIN_WIDTH`. The default reading
/// width (760) is side by side; the minimum (640) stacks.
pub fn pair_side_by_side(reading_width: f32) -> bool {
    reading_width >= 2.0 * PAIR_BLOCK_MIN_WIDTH
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AppMsg, ApprovalStatus, ChatState, ItemKind, TodoStatus};
    use serde_json::json;
    use std::time::Duration;

    fn env(time: u64, ty: &str, data: Value) -> Value {
        json!({ "type": ty, "seq": 1, "time": time, "data": data })
    }

    fn inner_env(ty: &str, data: Value) -> Value {
        json!({ "type": ty, "seq": 1, "time": 1000, "data": data })
    }

    fn pair_event(time: u64, agent: &str, task: Option<usize>, inner: Value) -> Value {
        let task = match task {
            Some(task) => json!(task),
            None => Value::Null,
        };
        env(
            time,
            "pair/event",
            json!({
                "method": "session.event",
                "params": { "sessionId": "dsh-pair", "event": inner },
                "agent": agent,
                "task": task,
            }),
        )
    }

    fn pair_step(time: u64, agent: &str, task: usize, title: &str, word: &str, started: bool) -> Value {
        env(
            time,
            "pair/step",
            json!({
                "agent": agent, "task": task, "title": title, "step": word, "started": started,
            }),
        )
    }

    fn assistant(text: &str, input: u64, output: u64, cached: u64) -> Value {
        inner_env(
            "assistant/message",
            json!({
                "message": { "content": [{ "type": "text", "text": text }] },
                "usage": { "inputTokens": input, "outputTokens": output, "cacheReadTokens": cached },
            }),
        )
    }

    fn tool_call(call_id: &str, name: &str, step: u64) -> Value {
        inner_env(
            "tool/call",
            json!({ "turn": 1, "step": step, "callId": call_id, "name": name, "arguments": {} }),
        )
    }

    fn summary(state: &ChatState) -> Vec<(ItemKind, String)> {
        state
            .items
            .iter()
            .map(|item| (item.kind, item.text.clone()))
            .collect()
    }

    fn agent_summaries(state: &ChatState) -> Vec<(String, String, String, Option<usize>, bool)> {
        state
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, _item)| {
                state.agent_step(index).map(|step| {
                    (
                        step.agent.clone(),
                        step.word.clone(),
                        step.title.clone(),
                        step.task,
                        step.running,
                    )
                })
            })
            .collect()
    }

    #[test]
    fn two_agents_at_once_keep_their_own_rows() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        // Same call id and step number in both agents, mixed.
        st.apply(AppMsg::Event(pair_event(
            400,
            "A",
            Some(0),
            inner_env("step/start", json!({ "step": 1 })),
        )));
        st.apply(AppMsg::Event(pair_event(
            500,
            "B",
            Some(1),
            inner_env("step/start", json!({ "step": 1 })),
        )));
        st.apply(AppMsg::Event(pair_event(600, "A", Some(0), tool_call("c1", "read", 1))));
        st.apply(AppMsg::Event(pair_event(700, "B", Some(1), tool_call("c1", "bash", 1))));
        st.apply(AppMsg::Event(pair_event(800, "A", Some(0), assistant("A text", 10, 20, 5))));
        st.apply(AppMsg::Event(pair_event(900, "B", Some(1), assistant("B text", 30, 40, 7))));

        assert_eq!(
            agent_summaries(&st),
            vec![
                ("A".into(), "write".into(), "one".into(), Some(0), true),
                ("B".into(), "write".into(), "two".into(), Some(1), true),
            ]
        );
        let a = st.agent_step(0).unwrap();
        assert_eq!(
            summary(&a.inner),
            vec![
                (ItemKind::ToolCall, String::new()),
                (ItemKind::AssistantText, "A text".into()),
            ]
        );
        assert_eq!(a.inner.items[0].tool.as_ref().unwrap().name, "read");
        let b = st.agent_step(1).unwrap();
        assert_eq!(
            summary(&b.inner),
            vec![
                (ItemKind::ToolCall, String::new()),
                (ItemKind::AssistantText, "B text".into()),
            ]
        );
        assert_eq!(b.inner.items[0].tool.as_ref().unwrap().name, "bash");
        // Each inner usage counted in the main totals exactly once.
        assert_eq!(st.tokens_read, 40);
        assert_eq!(st.tokens_written, 60);
        assert_eq!(st.tokens_cached, 12);
        assert_eq!(
            st.open_agent_context_tokens(),
            vec![
                ("A".to_string(), Some(35), None),
                ("B".to_string(), Some(77), None),
            ]
        );
    }

    #[test]
    fn planner_plan_and_one_task_run_through_join() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_event(
            200,
            "A",
            None,
            inner_env(
                "user/message",
                json!({ "content": [{ "type": "text", "text": "plan it" }] }),
            ),
        )));
        st.apply(AppMsg::Event(pair_event(
            300,
            "A",
            None,
            assistant("planning done", 1, 2, 0),
        )));
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.items[0].kind, ItemKind::AgentStep);
        assert_eq!(st.agent_step(0).unwrap().word, "plan");
        assert_eq!(st.agent_step(0).unwrap().inner.items.len(), 1);
        st.apply(AppMsg::Event(env(
            400,
            "pair/plan",
            json!({ "goal": "ship", "tasks": [{ "title": "one" }], "agent": "", "task": null }),
        )));
        assert!(!st.agent_step(0).unwrap().running);
        assert_eq!(st.agent_step(0).unwrap().end, Some(400));
        assert_eq!(
            st.todos.as_ref().unwrap()[0].status,
            TodoStatus::Pending
        );
        for (time, agent, word, started) in [
            (500, "A", "write", true),
            (600, "A", "write", false),
            (700, "B", "review", true),
            (800, "B", "review", false),
            (900, "A", "fix", true),
            (1000, "A", "fix", false),
            (1100, "B", "join", true),
            (1200, "B", "join", false),
        ] {
            st.apply(AppMsg::Event(pair_step(time, agent, 0, "one", word, started)));
            if started {
                assert_eq!(
                    st.todos.as_ref().unwrap()[0].status,
                    TodoStatus::InProgress
                );
            }
        }
        assert_eq!(
            agent_summaries(&st),
            vec![
                ("A".into(), "plan".into(), "Planning".into(), None, false),
                ("A".into(), "write".into(), "one".into(), Some(0), false),
                ("B".into(), "review".into(), "one".into(), Some(0), false),
                ("A".into(), "fix".into(), "one".into(), Some(0), false),
                ("B".into(), "join".into(), "one".into(), Some(0), false),
            ]
        );
        assert_eq!(st.todos.as_ref().unwrap()[0].status, TodoStatus::Completed);
    }

    #[test]
    fn planner_with_no_plan_leaves_a_plan_step_and_final_message() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_event(
            200,
            "A",
            None,
            assistant("just an answer", 1, 1, 0),
        )));
        st.apply(AppMsg::Event(env(
            300,
            "assistant/message",
            json!({ "message": { "content": [{ "type": "text", "text": "just an answer" }] } }),
        )));
        st.apply(AppMsg::Event(env(
            400,
            "turn/end",
            json!({ "reason": { "kind": "completed" } }),
        )));
        assert_eq!(
            summary(&st),
            vec![
                (ItemKind::AgentStep, "Planning".into()),
                (ItemKind::AssistantText, "just an answer".into()),
            ]
        );
        assert!(!st.agent_step(0).unwrap().running);
        assert_eq!(st.todos, None);
    }

    #[test]
    fn turn_end_closes_an_open_step() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(env(
            300,
            "turn/end",
            json!({ "reason": { "kind": "completed" } }),
        )));
        let step = st.agent_step(0).unwrap();
        assert!(!step.running);
        assert_eq!(step.start, Some(200));
        assert_eq!(step.end, Some(300));
        assert!(st.pair_open.is_empty());
    }

    #[test]
    fn folded_without_deltas_matches_live() {
        let mut live = ChatState::new("/work");
        live.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        live.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        live.apply(AppMsg::Event(pair_event(300, "A", Some(0), tool_call("c1", "read", 1))));
        let now = Instant::now();
        live.apply_agent_delta("A", Some(0), 1, "text", "don", now);
        live.apply_agent_delta("A", Some(0), 1, "text", "e", now);
        live.apply(AppMsg::Event(pair_event(400, "A", Some(0), assistant("done", 5, 5, 0))));

        let mut folded = ChatState::new("/work");
        folded.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        folded.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        folded.apply(AppMsg::Event(pair_event(300, "A", Some(0), tool_call("c1", "read", 1))));
        folded.apply(AppMsg::Event(pair_event(400, "A", Some(0), assistant("done", 5, 5, 0))));

        assert_eq!(summary(&live), summary(&folded));
        assert_eq!(
            summary(&live.agent_step(0).unwrap().inner),
            summary(&folded.agent_step(0).unwrap().inner)
        );
        assert_eq!(live.tokens_written, folded.tokens_written);
    }

    #[test]
    fn one_agent_turn_is_unchanged() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(env(
            200,
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [{ "type": "text", "text": "hi" }] }),
        )));
        st.apply(AppMsg::Event(env(
            300,
            "assistant/message",
            json!({ "message": { "content": [{ "type": "text", "text": "hello" }] } }),
        )));
        st.apply(AppMsg::Event(env(
            400,
            "turn/end",
            json!({ "reason": { "kind": "completed" } }),
        )));
        assert_eq!(
            summary(&st),
            vec![
                (ItemKind::User, "hi".into()),
                (ItemKind::AssistantText, "hello".into()),
            ]
        );
        assert!(st.pair_steps.is_empty());
    }

    #[test]
    fn approval_names_its_agent() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::ApprovalRequest {
            id: 7,
            params: json!({
                "toolName": "bash", "target": "ls", "mode": "sandbox",
                "justification": "need it", "rule": "defer.x", "agent": "B",
            }),
        });
        let info = st.items[0].approval.as_ref().unwrap();
        assert_eq!(info.agent.as_deref(), Some("B"));
        assert_eq!(info.status, ApprovalStatus::Pending);
        let mut plain = ChatState::new("/work");
        plain.apply(AppMsg::ApprovalRequest {
            id: 8,
            params: json!({
                "toolName": "bash", "target": "ls", "mode": "sandbox",
                "justification": "need it", "rule": "defer.x",
            }),
        });
        assert_eq!(plain.items[0].approval.as_ref().unwrap().agent, None);
    }

    #[test]
    fn live_rate_sums_the_open_steps() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        let start = Instant::now();
        for (agent, step) in [("A", 1u64), ("B", 1u64)] {
            st.apply_agent_delta(agent, Some(0), step, "text", "abcd", start);
            st.apply_agent_delta(
                agent,
                Some(0),
                step,
                "text",
                "abcd",
                start + Duration::from_millis(300),
            );
        }
        let rate = st
            .live_rate(start + Duration::from_millis(300))
            .expect("both steps stream");
        // Each step: 8 chars over 300 ms at the default 0.28 tokens/char.
        assert!((rate - 2.0 * 8.0 * 0.28 / 0.3).abs() < 0.01);
    }

    #[test]
    fn a_late_frame_with_a_task_opens_nothing() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "A", 0, "one", "write", false)));
        // A frame for the ended step, and a delta for it, open nothing.
        st.apply(AppMsg::Event(pair_event(
            400,
            "A",
            Some(0),
            assistant("late", 1, 1, 0),
        )));
        assert_eq!(st.items.len(), 1);
        assert!(
            st.apply_agent_delta("A", Some(0), 1, "text", "late", Instant::now())
                .is_none()
        );
        assert_eq!(st.items.len(), 1);
        // A task-null frame still opens the implicit plan step.
        st.apply(AppMsg::Event(pair_event(
            500,
            "B",
            None,
            assistant("planning", 1, 1, 0),
        )));
        assert_eq!(st.items.len(), 2);
        assert_eq!(st.agent_step(1).unwrap().word, "plan");
    }

    #[test]
    fn a_running_block_shows_the_last_8_rows_and_counts_the_earlier() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        let now = Instant::now();
        for i in 0..12 {
            // Each delta step starts a fresh text row in the inner state.
            let (idx, _ch, _effect) = st
                .apply_agent_delta("A", Some(0), (i + 1) as u64, "text", "x", now)
                .expect("open step takes the delta");
            assert_eq!(idx, 0);
        }
        let step = st.agent_step(0).unwrap();
        assert_eq!(step.inner.items.len(), 12);
        assert_eq!(step.inner_window_start(), 4);
        assert_eq!(step.earlier_inner_rows(), 4);
        // Showing them all drops the window.
        st.toggle_agent_show_all(0);
        assert_eq!(st.agent_step(0).unwrap().inner_window_start(), 0);
        assert_eq!(st.agent_step(0).unwrap().earlier_inner_rows(), 0);
    }

    #[test]
    fn a_step_folds_when_it_ends_and_one_opened_stays_open() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        assert!(st.agent_step(0).unwrap().is_open());
        assert!(st.agent_step(1).unwrap().is_open());
        // The person opens B's block while it runs.
        st.toggle_agent_step(1);
        st.apply(AppMsg::Event(pair_step(400, "A", 0, "one", "write", false)));
        st.apply(AppMsg::Event(pair_step(500, "B", 1, "two", "write", false)));
        assert!(!st.agent_step(0).unwrap().is_open());
        assert!(st.agent_step(1).unwrap().is_open());
        // A click on the folded line opens it, and another folds it.
        st.toggle_agent_step(0);
        assert!(st.agent_step(0).unwrap().is_open());
        st.toggle_agent_step(0);
        assert!(!st.agent_step(0).unwrap().is_open());
    }

    #[test]
    fn agent_step_pair_pairs_two_open_adjacent_steps_a_first() {
        let mut st = ChatState::new("/work");
        // Three plain items first, so the two steps open at 3 and 4.
        st.apply(AppMsg::Event(env(
            100,
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [{ "type": "text", "text": "hi" }] }),
        )));
        st.apply(AppMsg::Event(env(
            150,
            "assistant/message",
            json!({ "message": { "content": [{ "type": "text", "text": "one" }] } }),
        )));
        st.apply(AppMsg::Event(env(
            160,
            "assistant/message",
            json!({ "message": { "content": [{ "type": "text", "text": "two" }] } }),
        )));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        assert_eq!(agent_step_pair(&st, 3), Some((3, 4)));
        // Not an AgentStep item, and past the end: None.
        assert_eq!(agent_step_pair(&st, 2), None);
        assert_eq!(agent_step_pair(&st, 4), None);
    }

    #[test]
    fn agent_step_pair_refuses_a_finished_or_non_adjacent_step() {
        // B open while A finished: None.
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        st.apply(AppMsg::Event(pair_step(400, "A", 0, "one", "write", false)));
        assert!(!st.agent_step(0).unwrap().is_open());
        assert!(st.agent_step(1).unwrap().is_open());
        assert_eq!(agent_step_pair(&st, 0), None);
        // A plain item between two open steps: None.
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(env(
            250,
            "assistant/message",
            json!({ "message": { "content": [{ "type": "text", "text": "plain" }] } }),
        )));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        assert_eq!(agent_step_pair(&st, 0), None);
        assert_eq!(agent_step_pair(&st, 1), None);
    }

    #[test]
    fn open_agent_dock_values_reports_each_open_step() {
        let mut st = ChatState::new("/work");
        assert!(open_agent_dock_values(&st, Instant::now()).is_empty());
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        let now = Instant::now();
        // No deltas yet: speed is None, never invented.
        let rows = open_agent_dock_values(&st, now);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].agent, "A");
        assert_eq!(rows[1].agent, "B");
        assert_eq!(rows[0].speed, None);
        assert_eq!(rows[1].speed, None);
        assert_eq!(rows[0].context, None);
        // Usage fills context and cache; step/start fills the counter.
        st.apply(AppMsg::Event(pair_event(
            400,
            "A",
            Some(0),
            inner_env("step/start", json!({ "step": 2 })),
        )));
        st.apply(AppMsg::Event(pair_event(
            410,
            "A",
            Some(0),
            assistant("A text", 10, 20, 5),
        )));
        st.apply(AppMsg::Event(pair_event(
            420,
            "B",
            Some(1),
            assistant("B text", 30, 40, 7),
        )));
        let rows = open_agent_dock_values(&st, now);
        assert_eq!(rows[0].context, Some(35));
        assert_eq!(rows[0].cache, Some(33));
        assert_eq!(rows[0].steps, Some(2));
        assert_eq!(rows[1].context, Some(77));
        assert_eq!(rows[1].cache, Some(18));
        assert_eq!(rows[1].steps, Some(0));
        assert_eq!(rows[0].context_window, None);
        // Deltas give the speed; the other agent still has none.
        let later = now + Duration::from_millis(300);
        st.apply_agent_delta("A", Some(0), 1, "text", "abcd", now);
        st.apply_agent_delta("A", Some(0), 1, "text", "abcd", later);
        let rows = open_agent_dock_values(&st, later);
        assert!(rows[0].speed.is_some());
        assert_eq!(rows[1].speed, None);
        // A finished step the person opened by hand still counts.
        st.apply(AppMsg::Event(pair_step(500, "A", 0, "one", "write", false)));
        st.toggle_agent_step(0);
        let rows = open_agent_dock_values(&st, later);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].agent, "A");
    }

    #[test]
    fn pair_side_by_side_at_the_thresholds() {
        assert!(pair_side_by_side(760.0));
        assert!(!pair_side_by_side(640.0));
    }
}
