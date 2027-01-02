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
#[cfg(test)]
use crate::state::ContextParts;

/// One step of a two-agent turn: the agent, its task, the word of the
/// step (`write`, `review`, `fix`, `join`, `build`, `ahead` — the free
/// agent working ahead on the piece the other agent writes — or the
/// implicit `plan` for the planner and `check` for the checker —
/// [`implicit_step`]), the
/// task title, the turn it opened in, the start and end times in epoch
/// milliseconds, whether it is still running, and its own inner
/// session state with the session's cwd.
pub struct AgentStep {
    pub agent: String,
    pub task: Option<usize>,
    pub word: String,
    /// The step began the piece early: a write on top of the other
    /// agent's unfinished work. Read from `early` in `pair/step`.
    pub early: bool,
    pub title: String,
    /// The turn the step opened in — [`ChatState::current_turn`] at open
    /// time. The dock's times and averages count the current turn's steps
    /// only, and this is the filter: [`agent_avg_rate`] and
    /// [`ended_pair_rows`] sum the steps whose turn is the current one.
    pub(crate) turn: u64,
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

    /// The context tokens of each agent of a two-agent turn — "A" first,
    /// "B" second, both always listed even while one of them has had no
    /// step ([`pair_agents`]) — from the agent's current step
    /// ([`current_agent_step`]): an agent with no current step carries
    /// `None` tokens, and the window is the step's last `context/parts`
    /// event window (2026-12-29), `None` while its events carry none —
    /// the caller falls back to the default. Empty outside a two-agent
    /// turn.
    pub fn open_agent_context_tokens(&self) -> Vec<(String, Option<u64>, Option<u64>)> {
        if self.pair_open.is_empty() {
            return Vec::new();
        }
        pair_agents()
            .into_iter()
            .map(|agent| match current_agent_step(self, &agent) {
                Some((_, step)) => (
                    agent,
                    step.inner.context_tokens,
                    step.inner.context_parts.map(|parts| parts.window),
                ),
                None => (agent, None, None),
            })
            .collect()
    }

    fn note_agent_step_changed(ch: &mut Changes, index: usize) {
        if !ch.agent_steps_changed.contains(&index) {
            ch.agent_steps_changed.push(index);
        }
    }

    /// Chat task: when a pair forms, changes or ends, mark both rows as
    /// changed so the list measures them again.
    fn note_pair_rows(
        ch: &mut Changes,
        before: Option<(usize, usize)>,
        after: Option<(usize, usize)>,
    ) {
        for pair in [before, after].into_iter().flatten() {
            Self::note_agent_step_changed(ch, pair.0);
            Self::note_agent_step_changed(ch, pair.1);
        }
    }

    /// Open a step for `agent` and task and append its one main-list
    /// item. An open step with the same `(agent, task)` closes first;
    /// steps of other tasks of the agent stay open (a join runs while
    /// the agent still writes).
    fn open_agent_step(
        &mut self,
        agent: &str,
        task: Option<usize>,
        word: &str,
        early: bool,
        title: &str,
        ch: &mut Changes,
    ) -> usize {
        let before = agent_step_pair(self);
        let key = (agent.to_string(), task);
        if self.pair_open.contains_key(&key) {
            self.close_agent_step_for(agent, task, ch);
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
            early,
            title: title.to_string(),
            turn: self.current_turn,
            start: self.last_event_millis,
            end: None,
            running: true,
            user_expanded: false,
            show_all: false,
            inner: Box::new(crate::state::ChatState::new(self.cwd.clone())),
            pending_inner: Changes::default(),
        };
        self.pair_steps.insert(index, step);
        self.pair_open.insert(key, index);
        Self::note_agent_step_changed(ch, index);
        Self::note_pair_rows(ch, before, agent_step_pair(self));
        index
    }

    /// Close the open step of `agent` and task, stamping its end time.
    /// Steps of other keys stay open.
    fn close_agent_step_for(
        &mut self,
        agent: &str,
        task: Option<usize>,
        ch: &mut Changes,
    ) {
        let before = agent_step_pair(self);
        let Some(index) = self.pair_open.remove(&(agent.to_string(), task)) else {
            return;
        };
        if let Some(step) = self.pair_steps.get_mut(&index) {
            step.running = false;
            step.end = self.last_event_millis;
        }
        Self::note_agent_step_changed(ch, index);
        Self::note_pair_rows(ch, before, agent_step_pair(self));
    }

    /// Close every open step: `turn/end` and the death of the server.
    pub(crate) fn close_all_agent_steps(&mut self, ch: &mut Changes) {
        let indices: Vec<usize> = self.pair_open.values().cloned().collect();
        self.pair_open.clear();
        // The turn ends: the now-word clocks clear as today. The
        // last-context memory stays while the dock drew during this turn
        // (the clocks non-empty) — the wide dock keeps the bars and the
        // percents until the next turn starts ([`pair_dock_shown`]). A
        // turn whose pair dock never drew leaves nothing, so a one-agent
        // turn is unchanged.
        let drew = !self.pair_now_clocks.is_empty();
        self.pair_now_clocks.clear();
        if !drew {
            self.pair_context_memory.clear();
        }
        for index in indices {
            if let Some(step) = self.pair_steps.get_mut(&index) {
                step.running = false;
                step.end = self.last_event_millis;
            }
            Self::note_agent_step_changed(ch, index);
        }
    }

    fn close_plan_steps(&mut self, ch: &mut Changes) {
        // `pair/plan` closes both agents' implicit steps: the plan
        // step of B and the check step of A ([`implicit_step`]).
        let keys: Vec<(String, Option<usize>)> = self
            .pair_open
            .iter()
            .filter(|(_, &index)| {
                self.pair_steps
                    .get(&index)
                    .is_some_and(|step| step.word == "plan" || step.word == "check")
            })
            .map(|(key, _)| key.clone())
            .collect();
        for (agent, task) in keys {
            self.close_agent_step_for(&agent, task, ch);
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
    /// end of a join puts it completed. A build is not agent work, as a
    /// join is: it never moves a task's state. An ahead step — the free
    /// agent working ahead on the piece the other agent writes — opens
    /// and closes like the others and never moves a task's state: it is
    /// the agent's activity, never the piece's progress.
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
        let early = data.get("early").and_then(Value::as_bool).unwrap_or(false);
        let task = data.get("task").and_then(Value::as_u64).map(|n| n as usize);
        let title = data.get("title").and_then(Value::as_str).unwrap_or_default();
        if started {
            if matches!(word, "write" | "review" | "fix") {
                if let Some(task) = task {
                    self.set_todo_status(task, TodoStatus::InProgress, ch);
                }
            }
            self.open_agent_step(agent, task, word, early, title, ch);
        } else {
            self.close_agent_step_for(agent, task, ch);
            if word == "join" {
                if let Some(task) = task {
                    self.set_todo_status(task, TodoStatus::Completed, ch);
                }
            }
        }
    }

    /// One `pair/plan`: close both agents' implicit steps — the plan
    /// step of B and the check step of A — and fill the main todos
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
    /// of its agent AND task — with no open step, an implicit step
    /// opens ([`implicit_step`]: `plan · Planning` for B,
    /// `check · Checking the plan` for A), but only for a frame with
    /// `task: null`; a frame carrying a task with no open step, such as
    /// one that arrives after its step ended, is ignored.
    /// `user/message`, the agent's instructions, is dropped. Other
    /// methods are ignored. An inner `assistant/message` also adds its
    /// usage to the main token totals, once.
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
        let task = data.get("task").and_then(Value::as_u64).map(|n| n as usize);
        let index = match self.pair_open.get(&(agent.to_string(), task)) {
            Some(&index) => index,
            None => {
                // Only a frame with `task: null` may open the implicit
                // step; a frame with a task and no open step is late
                // and is ignored.
                if task.is_some() {
                    return;
                }
                let (word, title) = implicit_step(agent);
                self.open_agent_step(agent, None, word, false, title, ch)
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
    /// the open step of its agent AND task, opening the implicit step
    /// ([`implicit_step`]) when there is none — only when `task` is
    /// `None` (`task: null`), the same rule as `pair/event`. A delta
    /// with a task and no open step is late and is ignored. Returns the
    /// step's main item index, the main `Changes` (an appended implicit
    /// step, or an `agent_steps_changed` mark) and the inner delta's
    /// effect, or `None` when the delta was ignored.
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
        let index = match self.pair_open.get(&(agent.to_string(), task)) {
            Some(&index) => index,
            None => {
                if task.is_some() {
                    return None;
                }
                let (word, title) = implicit_step(agent);
                self.open_agent_step(agent, None, word, false, title, &mut ch)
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

/// The word and title of the implicit step a task-null frame of
/// `agent` opens ([`ChatState::apply_pair_event`],
/// [`ChatState::apply_agent_delta`]): A checks the plan
/// (`check · Checking the plan`), every other agent plans it
/// (`plan · Planning`).
fn implicit_step(agent: &str) -> (&'static str, &'static str) {
    if agent == "A" {
        ("check", "Checking the plan")
    } else {
        ("plan", "Planning")
    }
}

mod dock;
pub use dock::{
    NowWordClock, PairAgentRow, PairContextMemory, build_elapsed, ended_pair_rows, format_duration,
    join_elapsed, open_agent_dock_values, open_pair_rows, pair_dock_shown, pair_task_count,
    pair_tooltip_text, piece_early, piece_time,
};
#[cfg(test)]
pub use dock::{agent_avg_rate, agent_now_word};
use dock::pair_agents;

/// The current step of `agent`: the item index and the step of its
/// latest running step whose word is not `join` nor `build` — the step
/// the agent works now — or `None` when it has none. A finished step
/// never counts, and neither does one the person opened by hand; a join
/// and a build are not agent work, so their steps never count either.
pub(crate) fn current_agent_step<'a>(
    state: &'a ChatState,
    agent: &str,
) -> Option<(usize, &'a AgentStep)> {
    state
        .pair_steps
        .iter()
        .filter(|(_, step)| {
            step.agent == agent
                && step.running
                && step.word != "join"
                && step.word != "build"
        })
        .max_by_key(|(index, _)| *index)
        .map(|(index, step)| (*index, step))
}

/// The pair a two-agent turn draws: the current step of A and the
/// current step of B, as item indices `(a, b)` — A's step first —
/// wherever they sit in the list. `None` when either agent has no
/// current step: a finished step, a join and a hand-opened finished
/// step never pair.
pub fn agent_step_pair(state: &ChatState) -> Option<(usize, usize)> {
    let agents = pair_agents();
    let first = agents.first()?;
    let second = agents.get(1)?;
    let (a, _) = current_agent_step(state, first)?;
    let (b, _) = current_agent_step(state, second)?;
    Some((a, b))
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
mod tests;
