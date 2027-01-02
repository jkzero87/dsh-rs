//! The dock's values and rows of a two-agent turn: what the dock shows, and the time helpers around it.
use super::*;
use crate::state::{ApprovalStatus, ContextParts, ToolStatus};
use std::time::Duration;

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
pub(super) fn pair_agents() -> Vec<String> {
    vec!["A".to_string(), "B".to_string()]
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
/// - `"ahead"` while the agent's current step works ahead on the piece the
///   other agent writes — the work ahead is the agent's activity, never the
///   piece's progress, and the zone shows it in place of the waiting text;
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
    if step.word == "ahead" {
        return "ahead";
    }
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

/// Tool call time piece 3: the row's word with the running tool call's own
/// time. Only the "tool" word carries it: the earliest running call of the
/// agent's step, its start from piece 1's state field (`started_at`) to
/// `now_ms` (epoch milliseconds) through [`crate::state::tool_time_text`] —
/// "tool 34 s", from one minute "tool 1m 05s"; under 5 s (or no start) the
/// word stays "tool". Every other word is unchanged.
pub(super) fn agent_now_word_with_tool_time(
    state: &ChatState,
    agent: &str,
    word: &'static str,
    now_ms: u64,
) -> String {
    if word != "tool" {
        return word.to_string();
    }
    let tool = super::current_agent_step(state, agent).and_then(|(_, step)| {
        step.inner
            .items
            .iter()
            .filter_map(|item| item.tool.as_ref())
            .filter(|t| t.status == ToolStatus::Running)
            .min_by_key(|t| t.started_at.unwrap_or(u64::MAX))
    });
    match tool.and_then(|t| crate::state::tool_time_text(t, Some(now_ms))) {
        Some(time) => format!("tool {time}"),
        None => word.to_string(),
    }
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
    /// Tool call time piece 3: the word of what the agent does now, a
    /// `String` so the "tool" word can carry the running call's own time
    /// ("tool 34 s"). The clock keeps the plain word — [`agent_now_word`] —
    /// so its elapsed never restarts on the ticking figures.
    pub now_word: String,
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
/// not join. A step that works ahead is the agent's activity, never the
/// piece's progress, and its time and tokens never join the average: the
/// average stays as if the ahead step did not exist. `None` (a dash) until
/// there is a sample.
pub fn agent_avg_rate(state: &ChatState, agent: &str) -> Option<u32> {
    let mut tokens = 0u64;
    let mut ms = 0u64;
    for step in state.pair_steps.values() {
        if step.agent == agent
            && step.turn == state.current_turn
            && step.word != "ahead"
        {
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
///
/// Tool call time piece 3: `now_ms` is the current epoch milliseconds — the
/// row's "tool" word carries the running call's own time from `started_at`
/// to it ([`agent_now_word_with_tool_time`]); the clocks keep the plain word.
pub fn open_pair_rows(
    state: &mut ChatState,
    now: Instant,
    now_ms: u64,
) -> Vec<PairAgentRow> {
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
                // The row's word: the plain word with the tool's own time
                // when the word is "tool" (piece 3).
                let now_word = agent_now_word_with_tool_time(state, &agent, word, now_ms);
                PairAgentRow {
                    agent,
                    now_word,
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
            // The row's word: the plain word with the tool's own time
            // when the word is "tool" (piece 3).
            let now_word = agent_now_word_with_tool_time(state, &agent, word, now_ms);
            PairAgentRow {
                agent,
                now_word,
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
                now_word: "done".to_string(),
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

/// Whether one task's piece was written early: a write step of the task
/// in the current turn with `early` true — the agent began it on top of
/// the other agent's unfinished work. The same turn filter as
/// [`piece_time`]: only the current turn's steps count.
pub fn piece_early(state: &ChatState, task: usize) -> bool {
    state
        .pair_steps
        .values()
        .any(|step| {
            step.task == Some(task)
                && step.turn == state.current_turn
                && step.word == "write"
                && step.early
        })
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

