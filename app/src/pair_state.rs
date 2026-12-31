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
use std::time::{Duration, Instant};

use crate::state::{
    AppMsg, ApprovalStatus, Changes, ChatState, ContextParts, DeltaEffect, Item, ItemKind,
    TodoEntry, TodoStatus, ToolStatus,
};

/// One step of a two-agent turn: the agent, its task, the word of the
/// step (`write`, `review`, `fix`, `join`, `build`, or the implicit
/// `plan` for the planner and `check` for the checker —
/// [`implicit_step`]), the
/// task title, the turn it opened in, the start and end times in epoch
/// milliseconds, whether it is still running, and its own inner
/// session state with the session's cwd.
pub struct AgentStep {
    pub agent: String,
    pub task: Option<usize>,
    pub word: String,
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
            #[cfg(test)]
            task,
            word: word.to_string(),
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
    /// join is: it never moves a task's state.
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
                self.open_agent_step(agent, None, word, title, ch)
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
                self.open_agent_step(agent, None, word, title, &mut ch)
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

/// The dock's values for one agent of a two-agent turn: the agent's
/// name and its live numbers. A value the events do not carry is
/// `None` — the dock shows a dash, never invents one.
pub struct AgentDockValues {
    pub agent: String,
    pub now: Option<&'static str>,
    pub speed: Option<f32>,
    #[cfg(test)]
    pub context: Option<u64>,
    #[cfg(test)]
    pub context_window: Option<u64>,
    pub cache: Option<u8>,
    pub steps: Option<u64>,
}

/// The agents of a two-agent turn — "A" first, "B" second, each once —
/// whether or not they have had a step: the pair's two agents are fixed,
/// so the dock's values and the context tokens always return both, an
/// agent with no step carrying `None` in every value (the planner's
/// frames arrive before A's first step).
fn pair_agents() -> Vec<String> {
    vec!["A".to_string(), "B".to_string()]
}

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

/// The dock's values for a two-agent turn: one entry per agent of the
/// turn ([`pair_agents`], "A" first, "B" second), both always listed
/// wherever the turn sits, even while one of them has had no step, from
/// the agent's current step ([`current_agent_step`]): speed from the
/// inner `live_rate(now)`, context and window from the inner usage,
/// cache from the inner cache percent, steps from the inner step
/// counter. An agent with no current step has `None` in every value. An
/// empty `pair_open` gives an empty vec.
pub fn open_agent_dock_values(state: &ChatState, now: Instant) -> Vec<AgentDockValues> {
    if state.pair_open.is_empty() {
        return Vec::new();
    }
    pair_agents()
        .into_iter()
        .map(|agent| {
            // The word an agent does now ([`agent_now_word`]): "waits" with
            // no current step. Computed before `agent` moves into the row.
            let word = agent_now_word(state, &agent, now);
            match current_agent_step(state, &agent) {
                None => AgentDockValues {
                    agent,
                    now: Some(word),
                    speed: None,
                    #[cfg(test)]
                    context: None,
                    #[cfg(test)]
                    context_window: None,
                    cache: None,
                    steps: None,
                },
                Some((_, step)) => AgentDockValues {
                    agent,
                    now: Some(word),
                    speed: step.inner.live_rate(now),
                    #[cfg(test)]
                    context: step.inner.context_tokens,
                    #[cfg(test)]
                    context_window: step.inner.context_parts.map(|parts| parts.window),
                    cache: step.inner.cache_percent,
                    steps: Some(step.inner.step),
                },
            }
        })
        .collect()
}

/// The word an agent does now:
///
/// - `"asks you"` while a pending approval of the agent waits in the main
///   list — an approval/request frame puts its card in `state.items`, not
///   in the step's inner session — the dock draws it in
///   [`crate::theme::nn_amber`]. It wins over every other word, also when
///   the agent has no current step;
/// - `"tool"` while a tool call of the step runs;
/// - `"writes"` while the stream has a live rate;
/// - `"reads"` while the step runs and none of those holds;
/// - `"waits"` when the agent has no current step — the dock draws it in
///   the muted colour.
pub fn agent_now_word(state: &ChatState, agent: &str, now: Instant) -> &'static str {
    if state
        .items
        .iter()
        .any(|item| {
            item.approval.as_ref().is_some_and(|a| {
                a.agent.as_deref() == Some(agent) && a.status == ApprovalStatus::Pending
            })
        })
    {
        return "asks you";
    }
    let Some((_, step)) = current_agent_step(state, agent) else {
        return "waits";
    };
    if step
        .inner
        .items
        .iter()
        .any(|item| item.tool.as_ref().is_some_and(|t| t.status == ToolStatus::Running))
    {
        return "tool";
    }
    if step.inner.live_rate(now).is_some() {
        return "writes";
    }
    "reads"
}

/// The now-word clock of one agent: the word it shows and the instant the
/// shown duration started. A word that comes back within one second after
/// it was left takes its old start back, so the number never flickers over
/// a brief flip; any other change starts at the moment of the change.
#[derive(Debug, Clone)]
pub struct NowWordClock {
    /// The word the agent shows now.
    pub word: &'static str,
    /// The instant the shown duration started.
    pub start: Instant,
    /// The word before the current one, and the start it had: kept so the
    /// current word can take them back when it comes back within one
    /// second after it was left.
    prev_word: &'static str,
    prev_start: Instant,
}

impl NowWordClock {
    /// A clock for a first word at `now`.
    pub fn new(word: &'static str, now: Instant) -> Self {
        Self {
            word,
            start: now,
            prev_word: word,
            prev_start: now,
        }
    }

    /// Feed the agent's word at `now`: the same word keeps the start; a
    /// word that comes back within one second after it was left takes its
    /// old start back; any other change starts at the moment of the change.
    pub fn update(&mut self, word: &'static str, now: Instant) {
        if word != self.word {
            if word == self.prev_word && now.duration_since(self.start) < Duration::from_secs(1) {
                self.start = self.prev_start;
            } else {
                self.prev_word = self.word;
                self.prev_start = self.start;
                self.start = now;
            }
        }
        self.word = word;
    }

    /// How long the shown word has been doing.
    pub fn elapsed(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.start)
    }
}

/// How long an agent has been doing its word, the dock's way: seconds under
/// a minute ("12s"), minutes and seconds from one ("3m 18s").
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// What the CONTEXT cell remembers for an agent between two steps: its last
/// context parts and tokens, so the bar and the percent stay while the agent
/// has no current step.
#[derive(Clone, Copy)]
pub struct PairContextMemory {
    pub parts: ContextParts,
    pub tokens: u64,
}

/// One agent's zone in the two-agent wide dock: the word it does now and how
/// long, its average tok/s, its context bar parts and percent, and the values
/// the tooltip carries out of the main view (cache, steps, exact context
/// tokens, live tok/s).
pub struct PairAgentRow {
    pub agent: String,
    pub now_word: &'static str,
    pub now_elapsed: Duration,
    pub avg: Option<u32>,
    pub parts: Option<ContextParts>,
    pub percent: Option<u64>,
    pub cache: Option<u8>,
    pub steps: Option<u64>,
    pub context_tokens: Option<u64>,
    pub live_rate: Option<f32>,
}

/// The agent's average tok/s: its output tokens over its writing time, added
/// up over its steps of the current turn only — finished and running — each
/// inner state's `rate_tokens` and `rate_ms`, then [`crate::state::avg_rate`].
/// A new step of the turn never resets it; the steps of the earlier turns do
/// not join. `None` (a dash) until there is a sample.
pub fn agent_avg_rate(state: &ChatState, agent: &str) -> Option<u32> {
    let mut tokens = 0u64;
    let mut ms = 0u64;
    for step in state.pair_steps.values() {
        if step.agent == agent && step.turn == state.current_turn {
            let (t, m) = step.inner.rate_totals();
            tokens = tokens.saturating_add(t);
            ms = ms.saturating_add(m);
        }
    }
    crate::state::avg_rate(tokens, ms)
}

/// Whether the two-agent wide dock is on screen: `pair_open` not empty
/// (a step runs now), or the now-word clocks not empty (the dock drew
/// during this turn — between two steps the idle agent reads "waits"),
/// or the turn ended (`turn/end` or the death of the server) and the
/// last-context memory is kept — the dock stays until the next turn
/// starts. `false` outside: a turn whose pair dock never drew leaves
/// clocks and memory empty (a one-agent turn is unchanged), and the
/// next turn's `turn/start` closes the dock (`turn_running` true with
/// no open step and no clocks).
pub fn pair_dock_shown(state: &ChatState) -> bool {
    !state.pair_open.is_empty()
        || !state.pair_now_clocks.is_empty()
        || (!state.turn_running() && !state.pair_context_memory.is_empty())
}

/// The two agents' dock rows for the wide dock, "A" first and "B" second,
/// updating the state's now-word clocks and last-context memory: a clock
/// restarts on a new word (never on a pause under one second), and an agent
/// between two steps keeps its last bar and percent. The rows list both
/// agents wherever the turn sits: while a step runs and between two steps
/// of the turn (the clocks non-empty — an agent with no current step
/// reads "waits" as today, its bar and percent from the memory, its cache
/// and steps a dash). With neither an open step nor a clock, an empty vec.
pub fn open_pair_rows(state: &mut ChatState, now: Instant) -> Vec<PairAgentRow> {
    if state.pair_open.is_empty() {
        // Between two steps of the turn: no agent works, every agent
        // reads "waits" as today, with its last bar and percent from the
        // memory and its cache and steps a dash. The clocks are there
        // (the dock drew); without them, no rows.
        if state.pair_now_clocks.is_empty() {
            return Vec::new();
        }
        return pair_agents()
            .into_iter()
            .map(|agent| {
                let word = agent_now_word(state, &agent, now);
                // The clock: the mutable borrow of the map ends with
                // the update.
                state
                    .pair_now_clocks
                    .entry(agent.clone())
                    .or_insert_with(|| NowWordClock::new(word, now))
                    .update(word, now);
                let elapsed = state
                    .pair_now_clocks
                    .get(&agent)
                    .map_or(Duration::ZERO, |clock| clock.elapsed(now));
                let (parts, tokens) = state
                    .pair_context_memory
                    .get(&agent)
                    .map(|m| (Some(m.parts), Some(m.tokens)))
                    .unwrap_or((None, None));
                let percent = match (tokens, parts) {
                    (Some(tokens), Some(parts)) => {
                        crate::state::context_percent(Some(tokens), parts.window)
                            .map(|(percent, _)| percent)
                    }
                    _ => None,
                };
                // Computed before `agent` moves into the row.
                let avg = agent_avg_rate(state, &agent);
                PairAgentRow {
                    agent,
                    now_word: word,
                    now_elapsed: elapsed,
                    avg,
                    parts,
                    percent,
                    cache: None,
                    steps: None,
                    context_tokens: tokens,
                    live_rate: None,
                }
            })
            .collect();
    }
    let values = open_agent_dock_values(state, now);
    values
        .into_iter()
        .map(|v| {
            let agent = v.agent.clone();
            let word = v.now.unwrap_or("waits");
            // The clock: the mutable borrow of the map ends with the update.
            state
                .pair_now_clocks
                .entry(agent.clone())
                .or_insert_with(|| NowWordClock::new(word, now))
                .update(word, now);
            let elapsed = state
                .pair_now_clocks
                .get(&agent)
                .map_or(Duration::ZERO, |clock| clock.elapsed(now));
            // The current step's parts and tokens, read as copies so the
            // borrow ends before the memory is written.
            let current = current_agent_step(state, &agent)
                .map(|(_, step)| (step.inner.context_parts, step.inner.context_tokens));
            let (parts, tokens) = match current {
                Some((Some(parts), tokens)) => {
                    state.pair_context_memory.insert(
                        agent.clone(),
                        PairContextMemory {
                            parts,
                            tokens: tokens.unwrap_or(0),
                        },
                    );
                    (Some(parts), tokens)
                }
                _ => state
                    .pair_context_memory
                    .get(&agent)
                    .map(|m| (Some(m.parts), Some(m.tokens)))
                    .unwrap_or((None, None)),
            };
            let percent = match (tokens, parts) {
                (Some(tokens), Some(parts)) => {
                    crate::state::context_percent(Some(tokens), parts.window)
                        .map(|(percent, _)| percent)
                }
                _ => None,
            };
            // Computed before `agent` moves into the row.
            let avg = agent_avg_rate(state, &agent);
            PairAgentRow {
                agent,
                now_word: word,
                now_elapsed: elapsed,
                avg,
                parts,
                percent,
                cache: v.cache,
                steps: v.steps,
                context_tokens: tokens,
                live_rate: v.speed,
            }
        })
        .collect()
}

/// The two agents' dock rows after the turn ended (`turn/end` or the
/// death of the server, until the next turn starts), "A" first and "B"
/// second, from what the turn left: the steps and the last-context
/// memory survive the end. Each agent reads "done" beside the frozen sum
/// of its write, review and fix steps' durations of the ended turn only —
/// the steps of the earlier turns are not counted; the sum never grows
/// after the end, and is 0 when the agent had no such step in the turn;
/// its average is [`agent_avg_rate`]'s, the turn's one; its bar and
/// percent are the last [`PairContextMemory`] kept for it, an empty bar
/// and a dash when the events carry none; cache and steps are `None` —
/// a dash — the events carry nothing after the end.
pub fn ended_pair_rows(state: &ChatState) -> Vec<PairAgentRow> {
    pair_agents()
        .into_iter()
        .map(|agent| {
            let elapsed_ms = state
                .pair_steps
                .values()
                .filter(|step| {
                    step.agent == agent
                        && step.turn == state.current_turn
                        && matches!(step.word.as_str(), "write" | "review" | "fix")
                })
                .filter_map(|step| step.duration_ms())
                .sum::<u64>();
            let memory = state.pair_context_memory.get(&agent).copied();
            let (parts, tokens) = match memory {
                Some(memory) => (Some(memory.parts), Some(memory.tokens)),
                None => (None, None),
            };
            let percent = match (tokens, parts) {
                (Some(tokens), Some(parts)) => {
                    crate::state::context_percent(Some(tokens), parts.window)
                        .map(|(percent, _)| percent)
                }
                _ => None,
            };
            // Computed before `agent` moves into the row.
            let avg = agent_avg_rate(state, &agent);
            PairAgentRow {
                agent,
                now_word: "done",
                now_elapsed: Duration::from_millis(elapsed_ms),
                avg,
                parts,
                percent,
                cache: None,
                steps: None,
                context_tokens: tokens,
                live_rate: None,
            }
        })
        .collect()
}

/// The pair's task line: the main task list's joined and total counts and the
/// segment bar's figures — (completed, the half-lit segment or `None`,
/// total). `None` while the plan is not ready (no task list to count).
pub fn pair_task_count(state: &ChatState) -> Option<(usize, Option<usize>, usize)> {
    let todos = state.todos.as_deref()?;
    let count = crate::state::step_count(todos, state.todos_stale)?;
    Some((count.completed, count.half, count.total))
}

/// The running join's time: how long the earliest running step whose word
/// is `join` has been running — a join is not agent work, the agents' own
/// words never change ([`agent_now_word`] never sees a join step), and the
/// wide dock's task line reads "joining" and this time while one runs.
/// The time is from the join's start event time (epoch milliseconds,
/// [`AgentStep::start`]) to now. `None` when no join runs — between two
/// joins and after the turn's end, which closes every open step.
pub fn join_elapsed(state: &ChatState) -> Option<Duration> {
    let start = state
        .pair_steps
        .values()
        .filter(|step| step.running && step.word == "join")
        .filter_map(|step| step.start)
        .min()?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Some(Duration::from_millis(now_ms.saturating_sub(start)))
}

/// The running build's time: how long the earliest running step whose
/// word is `build` has been running — a build is not agent work, like a
/// join ([`join_elapsed`]): the agents' own words never change
/// ([`agent_now_word`] never sees a build step), and the wide dock's
/// task line reads "building" and this time while one runs — a join
/// running at the same time wins. The time is from the build's start
/// event time (epoch milliseconds, [`AgentStep::start`]) to now. `None`
/// when no build runs — between two builds and after the turn's end,
/// which closes every open step.
pub fn build_elapsed(state: &ChatState) -> Option<Duration> {
    let start = state
        .pair_steps
        .values()
        .filter(|step| step.running && step.word == "build")
        .filter_map(|step| step.start)
        .min()?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Some(Duration::from_millis(now_ms.saturating_sub(start)))
}

/// The time of one task's piece: the agent that writes it, its time in the
/// current turn, and whether a step of it runs now. The time is the sum of
/// the task's write, review and fix steps of the current turn, each from its
/// start to its end; a running step counts up to now from its start in epoch
/// milliseconds, as [`join_elapsed`] does. A join and a build never count.
/// The agent is the one that writes the task. `None` when the task never
/// started in this turn.
pub fn piece_time(state: &ChatState, task: usize) -> Option<(String, Duration, bool)> {
    let steps: Vec<&AgentStep> = state
        .pair_steps
        .values()
        .filter(|step| {
            step.task == Some(task)
                && step.turn == state.current_turn
                && matches!(step.word.as_str(), "write" | "review" | "fix")
        })
        .collect();
    if steps.is_empty() {
        return None;
    }
    // The agent that writes the task: its write step, or — when no write
    // step sits here — the earliest step of the task.
    let agent = steps
        .iter()
        .find(|step| step.word == "write")
        .or_else(|| steps.iter().min_by_key(|step| step.start.unwrap_or(u64::MAX)))
        .map(|step| step.agent.clone())?;
    let running = steps.iter().any(|step| step.running);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut ms = 0u64;
    for step in &steps {
        match (step.start, step.end) {
            (Some(start), Some(end)) => ms = ms.saturating_add(end.saturating_sub(start)),
            (Some(start), None) => ms = ms.saturating_add(now_ms.saturating_sub(start)),
            (None, _) => {}
        }
    }
    Some((agent, Duration::from_millis(ms), running))
}

/// The tooltip of one agent's rows — the values out of the main view: the
/// cache share, the step counter, the exact context tokens and the live tok/s.
pub fn pair_tooltip_text(row: &PairAgentRow) -> String {
    let cache = row.cache.map_or_else(|| "—".to_string(), |c| format!("{c}%"));
    let steps = row.steps.map_or_else(|| "—".to_string(), |s| s.to_string());
    let tokens = row
        .context_tokens
        .map_or_else(|| "—".to_string(), |t| t.to_string());
    let live = row
        .live_rate
        .map_or_else(|| "—".to_string(), |r| format!("{} tok/s", r.round() as u32));
    format!(
        "cache {cache}\nsteps {steps}\n{tokens} context tokens\n{live} live"
    )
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
            "B",
            None,
            inner_env(
                "user/message",
                json!({ "content": [{ "type": "text", "text": "plan it" }] }),
            ),
        )));
        st.apply(AppMsg::Event(pair_event(
            300,
            "B",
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
                ("B".into(), "plan".into(), "Planning".into(), None, false),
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
            "B",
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
    fn ended_rows_read_done_the_frozen_sum_and_the_last_average() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A writes task 0 (200-700) then fixes it (800-1100); B reviews
        // task 0 (300-1000) then joins it (1200-1400) — the join does
        // not count in the sum.
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 0, "one", "review", true)));
        // A's step carries a context and a rate sample: 1000 tokens over
        // 5 s — the average 200. B's events carry no rate.
        let parts = ContextParts {
            files: 300,
            thinking: 100,
            actions: 50,
            yours: 30,
            notes: 0,
            rules: 20,
            compact_at: 900,
            window: 1000,
        };
        {
            let a = st.agent_step_mut(0).unwrap();
            a.inner.context_parts = Some(parts);
            a.inner.context_tokens = Some(500);
            a.inner.note_rate(1000, Duration::from_secs(5));
        }
        // The dock draws while the steps run: the clocks and the memory
        // fill (A's bar from its step; B has none to remember).
        let rows = open_pair_rows(&mut st, Instant::now());
        assert_eq!(rows.len(), 2);
        // The steps end: A's write 700, A's fix 800-1100, B's review
        // 1000, B's join 1200-1400.
        st.apply(AppMsg::Event(pair_step(700, "A", 0, "one", "write", false)));
        st.apply(AppMsg::Event(pair_step(800, "A", 0, "one", "fix", true)));
        st.apply(AppMsg::Event(pair_step(1000, "B", 0, "one", "review", false)));
        st.apply(AppMsg::Event(pair_step(1100, "A", 0, "one", "fix", false)));
        st.apply(AppMsg::Event(pair_step(1200, "B", 0, "one", "join", true)));
        st.apply(AppMsg::Event(pair_step(1400, "B", 0, "one", "join", false)));
        // The turn ends: the clocks clear, the memory stays.
        st.apply(AppMsg::Event(env(
            1500,
            "turn/end",
            json!({ "reason": { "kind": "completed" } }),
        )));
        assert!(st.pair_now_clocks.is_empty());
        assert!(!st.pair_context_memory.is_empty());
        // The gate holds after the end, and the next turn closes it.
        assert!(pair_dock_shown(&st));
        // The ended rows: "done", the frozen sum of the write/review/fix
        // durations, the last average kept, cache and steps a dash. The
        // dock reads them only between the end and the next turn's
        // start — while the turn is not running.
        let rows = ended_pair_rows(&st);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].agent, "A");
        assert_eq!(rows[0].now_word, "done");
        // A: write 500 ms + fix 300 ms; the average 200; the memory's
        // bar and its percent (500 of 1000).
        assert_eq!(rows[0].now_elapsed, Duration::from_millis(800));
        assert_eq!(rows[0].avg, Some(200));
        assert_eq!(rows[0].parts, Some(parts));
        assert_eq!(rows[0].percent, Some(50));
        assert_eq!(rows[0].cache, None);
        assert_eq!(rows[0].steps, None);
        // B: review 700 ms — the join's 200 ms do not count; the events
        // carry no rate and no context: average, bar and percent a dash.
        assert_eq!(rows[1].agent, "B");
        assert_eq!(rows[1].now_word, "done");
        assert_eq!(rows[1].now_elapsed, Duration::from_millis(700));
        assert_eq!(rows[1].avg, None);
        assert_eq!(rows[1].parts, None);
        assert_eq!(rows[1].percent, None);
        assert_eq!(rows[1].cache, None);
        assert_eq!(rows[1].steps, None);
        st.apply(AppMsg::Event(env(1600, "turn/start", json!({ "turn": 2 }))));
        assert!(!pair_dock_shown(&st));
    }

    #[test]
    fn the_second_two_agent_turn_shows_only_its_own_time_and_average() {
        let mut st = ChatState::new("/work");
        // ---- Turn 1 ----
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A writes task 0 (200-700), B reviews it (300-1000), A fixes it
        // (800-1100).
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 0, "one", "review", true)));
        // A's step carries a context and a rate sample: 1000 tokens over
        // 5 s — the average 200.
        let parts1 = ContextParts {
            files: 300,
            thinking: 100,
            actions: 50,
            yours: 30,
            notes: 0,
            rules: 20,
            compact_at: 900,
            window: 1000,
        };
        {
            let a = st.agent_step_mut(0).unwrap();
            a.inner.context_parts = Some(parts1);
            a.inner.context_tokens = Some(500);
            a.inner.note_rate(1000, Duration::from_secs(5));
        }
        assert_eq!(agent_avg_rate(&st, "A"), Some(200));
        st.apply(AppMsg::Event(pair_step(700, "A", 0, "one", "write", false)));
        st.apply(AppMsg::Event(pair_step(800, "A", 0, "one", "fix", true)));
        st.apply(AppMsg::Event(pair_step(1000, "B", 0, "one", "review", false)));
        st.apply(AppMsg::Event(pair_step(1100, "A", 0, "one", "fix", false)));
        st.apply(AppMsg::Event(env(
            1200,
            "turn/end",
            json!({ "reason": { "kind": "completed" } }),
        )));
        // After turn 1: the frozen sum of its own steps — A write 500 +
        // fix 300 = 800; the average 200; B's review 700.
        let rows = ended_pair_rows(&st);
        assert_eq!(rows[0].now_elapsed, Duration::from_millis(800));
        assert_eq!(rows[0].avg, Some(200));
        assert_eq!(rows[1].now_elapsed, Duration::from_millis(700));
        // ---- Turn 2 ----
        st.apply(AppMsg::Event(env(1300, "turn/start", json!({ "turn": 2 }))));
        // The new turn starts with empty bars: nothing remembered from
        // turn 1.
        assert!(st.pair_context_memory.is_empty());
        // A writes task 0 again (1400-2100), B reviews it (1500-2400),
        // A fixes it (2200-2700). Turn 1's steps stay in the chat but
        // leave the sums.
        st.apply(AppMsg::Event(pair_step(1400, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(1500, "B", 0, "one", "review", true)));
        // A's new step (item 3) carries no context yet and a rate sample
        // of its own: 2000 tokens over 4 s — the average 500, and only
        // turn 2's step joins it: no parts or percent from turn 1.
        st.agent_step_mut(3).unwrap().inner.note_rate(2000, Duration::from_secs(4));
        let rows = open_pair_rows(&mut st, Instant::now());
        assert_eq!(rows.len(), 2);
        assert_eq!(agent_avg_rate(&st, "A"), Some(500));
        assert_eq!(rows[0].avg, Some(500));
        assert_eq!(rows[0].parts, None);
        assert_eq!(rows[0].percent, None);
        // A's step carries its own context: its own bar and percent.
        let parts2 = ContextParts {
            files: 100,
            thinking: 50,
            actions: 50,
            yours: 50,
            notes: 0,
            rules: 0,
            compact_at: 900,
            window: 1000,
        };
        {
            let a = st.agent_step_mut(3).unwrap();
            a.inner.context_parts = Some(parts2);
            a.inner.context_tokens = Some(400);
        }
        let rows = open_pair_rows(&mut st, Instant::now());
        assert_eq!(rows[0].parts, Some(parts2));
        assert_eq!(rows[0].percent, Some(40));
        st.apply(AppMsg::Event(pair_step(2100, "A", 0, "one", "write", false)));
        st.apply(AppMsg::Event(pair_step(2200, "A", 0, "one", "fix", true)));
        st.apply(AppMsg::Event(pair_step(2400, "B", 0, "one", "review", false)));
        st.apply(AppMsg::Event(pair_step(2700, "A", 0, "one", "fix", false)));
        st.apply(AppMsg::Event(env(
            2800,
            "turn/end",
            json!({ "reason": { "kind": "completed" } }),
        )));
        // After turn 2: the frozen sum of turn 2's own steps only —
        // A write 700 + fix 500 = 1200, not turn 1's 800; the average
        // 500, not turn 1's 200; B's review 900 and no rate.
        let rows = ended_pair_rows(&st);
        assert_eq!(rows[0].now_elapsed, Duration::from_millis(1200));
        assert_eq!(rows[0].avg, Some(500));
        assert_eq!(rows[1].now_elapsed, Duration::from_millis(900));
        assert_eq!(rows[1].avg, None);
    }

    #[test]
    fn a_turn_whose_dock_never_drew_leaves_nothing_after_the_end() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A one-agent turn: no pair step ever — the clocks and the
        // memory stay empty, so the end leaves nothing and the gate
        // never opens.
        st.apply(AppMsg::Event(env(
            200,
            "assistant/message",
            json!({ "message": { "content": [{ "type": "text", "text": "one" }] } }),
        )));
        st.apply(AppMsg::Event(env(
            300,
            "turn/end",
            json!({ "reason": { "kind": "completed" } }),
        )));
        assert!(st.pair_now_clocks.is_empty());
        assert!(st.pair_context_memory.is_empty());
        assert!(!pair_dock_shown(&st));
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
    fn the_pending_approval_of_the_main_list_makes_its_agent_ask_you() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        let now = Instant::now();
        // Both agents stream: both write.
        for (agent, task) in [("A", Some(0)), ("B", Some(1))] {
            st.apply_agent_delta(agent, task, 1, "text", "abcd", now);
            st.apply_agent_delta(agent, task, 1, "text", "abcd", now + Duration::from_millis(300));
        }
        let at = now + Duration::from_millis(300);
        assert_eq!(agent_now_word(&st, "A", at), "writes");
        assert_eq!(agent_now_word(&st, "B", at), "writes");
        // An approval/request frame puts its card in the main list: B
        // asks you, A keeps writing.
        st.apply(AppMsg::ApprovalRequest {
            id: 7,
            params: json!({
                "toolName": "bash", "target": "ls", "mode": "sandbox",
                "justification": "need it", "rule": "defer.x", "agent": "B",
            }),
        });
        assert_eq!(agent_now_word(&st, "B", at), "asks you");
        assert_eq!(agent_now_word(&st, "A", at), "writes");
        // Answered: B is no longer "asks you".
        assert!(st.answer_approval(7, true));
        assert_eq!(agent_now_word(&st, "B", at), "writes");
    }

    #[test]
    fn live_rate_sums_the_open_steps() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        let start = Instant::now();
        // Each agent's deltas carry its own step's task — a delta with a
        // task and no open step is late and is ignored.
        for (agent, task) in [("A", 0usize), ("B", 1)] {
            st.apply_agent_delta(agent, Some(task), 1, "text", "abcd", start);
            st.apply_agent_delta(
                agent,
                Some(task),
                1,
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
        // A task-null frame opens its implicit check step.
        st.apply(AppMsg::Event(pair_event(
            500,
            "A",
            None,
            assistant("planning", 1, 1, 0),
        )));
        assert_eq!(st.items.len(), 2);
        assert_eq!(st.agent_step(1).unwrap().word, "check");
    }

    #[test]
    fn each_agents_task_null_frame_opens_its_own_implicit_step() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // B plans, A checks the plan: each opens its own implicit step.
        st.apply(AppMsg::Event(pair_event(
            200,
            "B",
            None,
            assistant("planning", 1, 1, 0),
        )));
        st.apply(AppMsg::Event(pair_event(
            300,
            "A",
            None,
            assistant("checking", 1, 1, 0),
        )));
        assert_eq!(
            agent_summaries(&st),
            vec![
                ("B".into(), "plan".into(), "Planning".into(), None, true),
                (
                    "A".into(),
                    "check".into(),
                    "Checking the plan".into(),
                    None,
                    true
                ),
            ]
        );
    }

    #[test]
    fn pair_plan_closes_both_agents_implicit_steps() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_event(
            200,
            "A",
            None,
            assistant("planning", 1, 1, 0),
        )));
        st.apply(AppMsg::Event(pair_event(
            300,
            "B",
            None,
            assistant("checking", 1, 1, 0),
        )));
        st.apply(AppMsg::Event(env(
            400,
            "pair/plan",
            json!({ "goal": "ship", "tasks": [{ "title": "one" }], "agent": "", "task": null }),
        )));
        // Both the plan step of B and the check step of A are closed.
        for index in [0, 1] {
            let step = st.agent_step(index).unwrap();
            assert!(!step.running);
            assert_eq!(step.end, Some(400));
        }
        assert!(st.pair_open.is_empty());
    }

    #[test]
    fn a_second_check_after_a_correction_opens_no_third_step() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // B plans, A checks; a correction round follows and each agent's
        // frames arrive in its own open step — no third step opens.
        st.apply(AppMsg::Event(pair_event(
            200,
            "B",
            None,
            assistant("plan one", 1, 1, 0),
        )));
        st.apply(AppMsg::Event(pair_event(
            300,
            "A",
            None,
            assistant("check one", 1, 1, 0),
        )));
        st.apply(AppMsg::Event(pair_event(
            400,
            "B",
            None,
            assistant("plan two", 1, 1, 0),
        )));
        st.apply(AppMsg::Event(pair_event(
            500,
            "A",
            None,
            assistant("check two", 1, 1, 0),
        )));
        assert_eq!(st.items.len(), 2);
        assert_eq!(
            agent_summaries(&st),
            vec![
                ("B".into(), "plan".into(), "Planning".into(), None, true),
                (
                    "A".into(),
                    "check".into(),
                    "Checking the plan".into(),
                    None,
                    true
                ),
            ]
        );
        // Each step's inner state holds both of its agent's messages.
        let texts = |index: usize| {
            st.agent_step(index)
                .unwrap()
                .inner
                .items
                .iter()
                .map(|item| item.text.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(texts(0), vec!["plan one".to_string(), "plan two".to_string()]);
        assert_eq!(
            texts(1),
            vec!["check one".to_string(), "check two".to_string()]
        );
        // A following pair/plan closes both.
        st.apply(AppMsg::Event(env(
            600,
            "pair/plan",
            json!({ "goal": "ship", "tasks": [{ "title": "one" }], "agent": "", "task": null }),
        )));
        for index in [0, 1] {
            let step = st.agent_step(index).unwrap();
            assert!(!step.running);
            assert_eq!(step.end, Some(600));
        }
        assert!(st.pair_open.is_empty());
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
    fn agent_step_pair_pairs_the_two_current_steps_wherever_they_sit() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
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
        // The pair is the current step of A and of B, A first — adjacent
        // here, and still so with steps between them (the real-order test
        // below pairs 0 and 3).
        assert_eq!(agent_step_pair(&st), Some((3, 4)));
    }

    #[test]
    fn agent_step_pair_refuses_when_an_agent_has_no_current_step() {
        // B open while A finished: A has no current step, None.
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
        st.apply(AppMsg::Event(pair_step(400, "A", 0, "one", "write", false)));
        assert!(!st.agent_step(0).unwrap().is_open());
        assert!(st.agent_step(1).unwrap().is_open());
        assert_eq!(agent_step_pair(&st), None);
        // A hand-opened finished step never counts either.
        st.toggle_agent_step(0);
        assert!(st.agent_step(0).unwrap().is_open());
        assert_eq!(agent_step_pair(&st), None);
        // Only B works: B has a current step, A none — still None.
        let mut only_b = ChatState::new("/work");
        only_b.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        only_b.apply(AppMsg::Event(pair_step(200, "B", 1, "two", "write", true)));
        assert_eq!(agent_step_pair(&only_b), None);
    }

    #[test]
    fn a_join_keeps_the_writing_step_and_the_pair_skips_the_rows_between() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A writes task 1 while B reviews task 0.
        st.apply(AppMsg::Event(pair_step(200, "A", 1, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 0, "zero", "review", true)));
        // B ends its review.
        st.apply(AppMsg::Event(pair_step(400, "B", 0, "zero", "review", false)));
        // A joins task 0 while still writing task 1: the join closes
        // only its own key, the writing step stays open.
        st.apply(AppMsg::Event(pair_step(500, "A", 0, "zero", "join", true)));
        // An event for A task 1 arrives during the join, and another
        // after the join ends: both reach the step of task 1.
        st.apply(AppMsg::Event(pair_event(
            600,
            "A",
            Some(1),
            assistant("during", 1, 2, 0),
        )));
        st.apply(AppMsg::Event(pair_step(700, "A", 0, "zero", "join", false)));
        st.apply(AppMsg::Event(pair_event(800, "A", Some(1), assistant("after", 3, 4, 0))));
        // The step of task 1 stays open and holds both.
        let a1 = st.agent_step(0).unwrap();
        assert!(a1.running);
        assert_eq!(
            a1.inner
                .items
                .iter()
                .map(|item| item.text.clone())
                .collect::<Vec<_>>(),
            vec!["during".to_string(), "after".to_string()]
        );
        // The review and the join ended; only the writing step is open.
        assert!(!st.agent_step(1).unwrap().running);
        assert!(!st.agent_step(2).unwrap().running);
        assert_eq!(
            st.pair_open.keys().cloned().collect::<Vec<_>>(),
            vec![("A".to_string(), Some(1))]
        );
        // Then B writes task 2: A task 1 and B task 2 are the pair,
        // although other steps sit between them — and both rows are
        // marked, so the list measures them again.
        let ch = st.apply(AppMsg::Event(pair_step(900, "B", 2, "two", "write", true)));
        assert!(
            ch.agent_steps_changed.contains(&0) && ch.agent_steps_changed.contains(&3),
            "the pair rows were not marked: {:?}",
            ch.agent_steps_changed
        );
        assert_eq!(agent_step_pair(&st), Some((0, 3)));
        // The pair ends when B's write ends: both rows marked again.
        let ch = st.apply(AppMsg::Event(pair_step(1000, "B", 2, "two", "write", false)));
        assert!(
            ch.agent_steps_changed.contains(&0) && ch.agent_steps_changed.contains(&3),
            "the ending pair rows were not marked: {:?}",
            ch.agent_steps_changed
        );
        assert_eq!(agent_step_pair(&st), None);
    }

    #[test]
    fn join_elapsed_reads_the_running_join_and_the_words_never_move() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A writes task 1, B reviews task 0 and ends it.
        st.apply(AppMsg::Event(pair_step(200, "A", 1, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 0, "zero", "review", true)));
        st.apply(AppMsg::Event(pair_step(400, "B", 0, "zero", "review", false)));
        let now = Instant::now();
        // No join runs: the task line keeps "tasks joined".
        assert_eq!(join_elapsed(&st), None);
        // A joins task 0 while still writing task 1.
        st.apply(AppMsg::Event(pair_step(500, "A", 0, "zero", "join", true)));
        // The agents' words never change — a join is not agent work: A
        // keeps its writing step, B waits.
        assert_ne!(agent_now_word(&st, "A", now), "waits");
        assert_eq!(agent_now_word(&st, "B", now), "waits");
        // The join's start is an epoch millisecond: set it back 42 s, so
        // the elapsed reads a real join time.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        st.agent_step_mut(2).unwrap().start = Some(now_ms - 42_000);
        let elapsed = join_elapsed(&st).expect("a join runs");
        let secs = elapsed.as_secs();
        assert!(
            (42..=43).contains(&secs),
            "the join's time is {elapsed:?}, not 42s"
        );
        // The join ends: between joins the line keeps "tasks joined".
        st.apply(AppMsg::Event(pair_step(600, "A", 0, "zero", "join", false)));
        assert_eq!(join_elapsed(&st), None);
        // A join running when the turn ends: the end closes every step,
        // and after the end the line keeps "tasks joined".
        st.apply(AppMsg::Event(pair_step(700, "A", 0, "zero", "join", true)));
        st.apply(AppMsg::Event(env(
            800,
            "turn/end",
            json!({ "reason": { "kind": "completed" } }),
        )));
        assert_eq!(join_elapsed(&st), None);
    }

    #[test]
    fn build_elapsed_reads_the_running_build_and_nothing_moves() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A writes task 1, B reviews task 0 and ends it.
        st.apply(AppMsg::Event(pair_step(200, "A", 1, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "B", 0, "zero", "review", true)));
        st.apply(AppMsg::Event(pair_step(400, "B", 0, "zero", "review", false)));
        // A's step carries a rate sample: the average is 200 before any
        // build, and no build moves it.
        st.agent_step_mut(0).unwrap().inner.note_rate(1000, Duration::from_secs(5));
        assert_eq!(agent_avg_rate(&st, "A"), Some(200));
        // The plan: two tasks, both pending.
        st.apply(AppMsg::Event(env(
            450,
            "pair/plan",
            json!({
                "goal": "ship",
                "tasks": [{ "title": "zero" }, { "title": "one" }],
                "agent": "",
                "task": null,
            }),
        )));
        let all_pending = |st: &ChatState| {
            st.todos.as_ref().unwrap().iter().all(|t| t.status == TodoStatus::Pending)
        };
        assert!(all_pending(&st));
        let now = Instant::now();
        // No build runs: the task line keeps "tasks joined".
        assert_eq!(build_elapsed(&st), None);
        // B builds the last task while A still writes: a build is not
        // agent work, as a join is — the agents' words never change.
        st.apply(AppMsg::Event(pair_step(500, "B", 1, "cargo build --release", "build", true)));
        assert_ne!(agent_now_word(&st, "A", now), "waits");
        assert_eq!(agent_now_word(&st, "B", now), "waits");
        // The tasks' state never moves with a build: neither starting
        // nor ending puts a task in progress or completed.
        assert!(all_pending(&st));
        assert_eq!(agent_avg_rate(&st, "A"), Some(200));
        // The build's start is an epoch millisecond: set it back 42 s, so
        // the elapsed reads a real build time.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let build_index = st
            .pair_steps
            .iter()
            .find(|(_, step)| step.word == "build")
            .map(|(index, _)| *index)
            .expect("the build step is open");
        st.agent_step_mut(build_index).unwrap().start = Some(now_ms - 42_000);
        let elapsed = build_elapsed(&st).expect("a build runs");
        let secs = elapsed.as_secs();
        assert!(
            (42..=43).contains(&secs),
            "the build's time is {elapsed:?}, not 42s"
        );
        // The build ends: between builds the line keeps "tasks joined",
        // the tasks never moved and the average never moved.
        st.apply(AppMsg::Event(pair_step(600, "B", 1, "cargo build --release", "build", false)));
        assert_eq!(build_elapsed(&st), None);
        assert!(all_pending(&st));
        assert_eq!(agent_avg_rate(&st, "A"), Some(200));
        // A build running when the turn ends: the end closes every step,
        // and after the end the line keeps "tasks joined".
        st.apply(AppMsg::Event(pair_step(700, "B", 1, "cargo build --release", "build", true)));
        st.apply(AppMsg::Event(env(
            800,
            "turn/end",
            json!({ "reason": { "kind": "completed" } }),
        )));
        assert_eq!(build_elapsed(&st), None);
    }

    #[test]
    fn piece_time_sums_the_write_and_the_fix_and_not_the_join() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A writes task 0 (200-700) and fixes it (800-1100); B joins it
        // (1200-1400) — the join does not count in the piece's time.
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(700, "A", 0, "one", "write", false)));
        st.apply(AppMsg::Event(pair_step(800, "A", 0, "one", "fix", true)));
        st.apply(AppMsg::Event(pair_step(1100, "A", 0, "one", "fix", false)));
        st.apply(AppMsg::Event(pair_step(1200, "B", 0, "one", "join", true)));
        st.apply(AppMsg::Event(pair_step(1400, "B", 0, "one", "join", false)));
        // The task never started: None.
        assert_eq!(piece_time(&st, 5), None);
        let (agent, time, running) = piece_time(&st, 0).expect("task 0 ran");
        // A wrote it: write 500 ms + fix 300 ms; the join's 200 ms are
        // not counted, and nothing runs now.
        assert_eq!(agent, "A");
        assert_eq!(time, Duration::from_millis(800));
        assert!(!running);
    }

    #[test]
    fn only_b_working_gives_none_to_a() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A wrote a step that ended; now only B works.
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "A", 0, "one", "write", false)));
        st.apply(AppMsg::Event(pair_step(400, "B", 1, "two", "write", true)));
        st.apply(AppMsg::Event(pair_event(
            500,
            "B",
            Some(1),
            assistant("B text", 30, 40, 7),
        )));
        let now = Instant::now();
        let rows = open_agent_dock_values(&st, now);
        // Two entries, A first; A has no current step, so every value
        // of A is None, and B carries its own.
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].agent, "A");
        assert_eq!(rows[0].speed, None);
        assert_eq!(rows[0].context, None);
        assert_eq!(rows[0].context_window, None);
        assert_eq!(rows[0].cache, None);
        assert_eq!(rows[0].steps, None);
        assert_eq!(rows[1].agent, "B");
        assert_eq!(rows[1].context, Some(77));
        assert_eq!(rows[1].cache, Some(18));
        assert_eq!(rows[1].steps, Some(0));
        assert_eq!(
            st.open_agent_context_tokens(),
            vec![
                ("A".to_string(), None, None),
                ("B".to_string(), Some(77), None),
            ]
        );
    }

    #[test]
    fn only_a_planning_lists_both_agents_with_b_all_none() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A task-null frame: only A has a step so far — B never had one.
        st.apply(AppMsg::Event(pair_event(
            200,
            "A",
            None,
            assistant("planning", 1, 2, 0),
        )));
        let now = Instant::now();
        let rows = open_agent_dock_values(&st, now);
        // Two entries, A first and B second: B has no step, so every
        // value of B is None; A carries its implicit step's.
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].agent, "A");
        assert_eq!(rows[1].agent, "B");
        assert_eq!(rows[1].speed, None);
        assert_eq!(rows[1].context, None);
        assert_eq!(rows[1].context_window, None);
        assert_eq!(rows[1].cache, None);
        assert_eq!(rows[1].steps, None);
        // The context tokens too: A's implicit step's, B none.
        assert_eq!(
            st.open_agent_context_tokens(),
            vec![
                ("A".to_string(), Some(3), None),
                ("B".to_string(), None, None),
            ]
        );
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

    #[test]
    fn the_average_adds_two_steps_of_the_same_agent_and_not_the_other() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A has two steps (task 0 and task 1); B has one (task 2).
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_step(300, "A", 1, "two", "write", true)));
        st.apply(AppMsg::Event(pair_step(400, "B", 2, "three", "write", true)));
        // Each step folds a rate sample into its own inner state.
        st.agent_step_mut(0).unwrap().inner.note_rate(500, Duration::from_millis(2000));
        st.agent_step_mut(1).unwrap().inner.note_rate(300, Duration::from_millis(1000));
        st.agent_step_mut(2).unwrap().inner.note_rate(900, Duration::from_millis(9000));
        // A adds its two steps — (500 + 300) over (2000 + 1000) ≈ 267 — and
        // B's sample is not counted in A's average.
        assert_eq!(agent_avg_rate(&st, "A"), Some(267));
        // B alone: 900 over 9000 = 100.
        assert_eq!(agent_avg_rate(&st, "B"), Some(100));
    }

    #[test]
    fn the_now_time_restarts_on_a_new_word_and_not_on_a_short_pause() {
        let t0 = Instant::now();
        // Two minutes of "writes", 0.7 s of "reads", then "writes" again:
        // the word comes back within one second after it was left, so its
        // old start comes back — two minutes or more.
        let mut clock = NowWordClock::new("writes", t0);
        clock.update("reads", t0 + Duration::from_secs(120));
        let back = t0 + Duration::from_secs(120) + Duration::from_millis(700);
        clock.update("writes", back);
        assert!(
            clock.elapsed(back) >= Duration::from_secs(120),
            "the old start must come back: {}",
            clock.elapsed(back).as_secs_f32()
        );
        // With 1.5 s of "reads" the word does not come back within one
        // second: the change starts at the moment of the change.
        let mut clock = NowWordClock::new("writes", t0);
        clock.update("reads", t0 + Duration::from_secs(120));
        let back = t0 + Duration::from_secs(120) + Duration::from_millis(1500);
        clock.update("writes", back);
        assert_eq!(clock.elapsed(back), Duration::ZERO);
    }

    #[test]
    fn the_word_is_waits_when_the_agent_has_no_step() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        // A has a step; B never had one — B waits.
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        let now = Instant::now();
        assert_eq!(agent_now_word(&st, "B", now), "waits");
        // A has a current step, so it is not waiting.
        assert_ne!(agent_now_word(&st, "A", now), "waits");
    }

    #[test]
    fn the_running_tool_call_makes_the_agent_tool() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        st.apply(AppMsg::Event(pair_event(300, "A", Some(0), tool_call("c1", "read", 1))));
        let now = Instant::now();
        assert_eq!(agent_now_word(&st, "A", now), "tool");
    }

    #[test]
    fn the_running_step_without_tool_and_rate_makes_the_agent_reads() {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
        let now = Instant::now();
        assert_eq!(agent_now_word(&st, "A", now), "reads");
    }
}
