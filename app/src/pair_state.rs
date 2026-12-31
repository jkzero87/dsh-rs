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
mod tests;
