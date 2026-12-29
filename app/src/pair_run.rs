//! The data of the Two agents screen (Juan 2026-12-29): pure functions from
//! the texts of run.json, events.jsonl and result.json in the pair home —
//! plus "now" and "is the pid alive" — to what the screen shows. No GPUI in
//! this file: [`super::pair_view`] draws what [`screen`] computes. Any of
//! the three texts may be missing; a bad line of events.jsonl — the last
//! one half written, a run cut mid-line — is skipped, never fails the
//! screen.

use serde_json::Value;

/// The four steps of a pair run, in the order the legend shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Write,
    Review,
    Fix,
    Join,
}

impl Step {
    /// The four steps in legend order.
    pub const ALL: [Step; 4] = [Step::Write, Step::Review, Step::Fix, Step::Join];

    /// The word an event line carries.
    pub fn word(self) -> &'static str {
        match self {
            Step::Write => "write",
            Step::Review => "review",
            Step::Fix => "fix",
            Step::Join => "join",
        }
    }

    fn from_word(word: &str) -> Option<Step> {
        match word {
            "write" => Some(Step::Write),
            "review" => Some(Step::Review),
            "fix" => Some(Step::Fix),
            "join" => Some(Step::Join),
            _ => None,
        }
    }
}

/// One line of events.jsonl: the minute it happened, the agent, the step,
/// whether the step starts or ends, and the task it is about.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub minute: f64,
    pub agent: char,
    pub step: Step,
    pub started: bool,
    pub id: usize,
    pub title: String,
}

/// The lines of events.jsonl, in order. The last line may be half written —
/// a run cut mid-line — and any other bad line is skipped too: a bad line
/// never fails the screen.
pub fn parse_events(text: &str) -> Vec<Event> {
    text.lines().filter_map(parse_event).collect()
}

fn parse_event(line: &str) -> Option<Event> {
    let value: Value = serde_json::from_str(line).ok()?;
    let minute = value["minute"].as_f64()?;
    let agent = match value["agent"].as_str()? {
        "A" => 'A',
        "B" => 'B',
        _ => return None,
    };
    let step = Step::from_word(value["step"].as_str()?)?;
    let started = value["started"].as_bool()?;
    let id = value["id"].as_u64()? as usize;
    let title = value["title"].as_str()?.to_string();
    Some(Event {
        minute,
        agent,
        step,
        started,
        id,
        title,
    })
}

/// run.json: when the run started, its pid and the plan as read.
#[derive(Debug, Clone, PartialEq)]
pub struct RunInfo {
    pub started_at_ms: u64,
    pub pid: u32,
    pub goal: String,
    /// The task titles of the plan, in order.
    pub tasks: Vec<String>,
}

/// run.json, or None when the text is missing or does not parse. A missing
/// plan field leaves the goal empty and no tasks: the screen then takes the
/// tasks from the events.
pub fn parse_run_json(text: &str) -> Option<RunInfo> {
    let value: Value = serde_json::from_str(text).ok()?;
    let started_at_ms = value["started_at_ms"].as_u64()?;
    let pid = value["pid"].as_u64()? as u32;
    let goal = value["plan"]["goal"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let tasks = value["plan"]["tasks"]
        .as_array()
        .map(|tasks| {
            tasks
                .iter()
                .map(|task| task["title"].as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default();
    Some(RunInfo {
        started_at_ms,
        pid,
        goal,
        tasks,
    })
}

/// result.json: the minutes of the run, the ids that joined and the stopped
/// text or none.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultInfo {
    pub minutes: f64,
    pub joined: Vec<usize>,
    pub stopped: Option<String>,
}

/// result.json, or None when the text is missing or does not parse.
pub fn parse_result_json(text: &str) -> Option<ResultInfo> {
    let value: Value = serde_json::from_str(text).ok()?;
    let minutes = value["minutes"].as_f64()?;
    let joined = value["joined"]
        .as_array()
        .map(|ids| {
            ids
                .iter()
                .filter_map(|id| id.as_u64())
                .map(|id| id as usize)
                .collect()
        })
        .unwrap_or_default();
    let stopped = value["stopped"].as_str().map(str::to_string);
    Some(ResultInfo {
        minutes,
        joined,
        stopped,
    })
}

/// One block of a lane: the step, the task, its title and the minutes it
/// ran, from `from` to `to`. `open` says the step still runs — a start
/// without its end.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub step: Step,
    pub id: usize,
    pub title: String,
    pub from: f64,
    pub to: f64,
    pub open: bool,
}

/// The blocks of one agent among the steps `want` keeps: a start pairs with
/// the next end of the same agent, step and id; a block with no end runs to
/// the end of the time line.
fn blocks(agent: char, events: &[Event], end: f64, want: impl Fn(Step) -> bool) -> Vec<Block> {
    // Per (step, id): the starts left without an end, in order.
    let mut queues: Vec<((Step, usize), Vec<(f64, String)>)> = Vec::new();
    let mut blocks: Vec<Block> = Vec::new();
    for event in events
        .iter()
        .filter(|event| event.agent == agent && want(event.step))
    {
        let key = (event.step, event.id);
        if event.started {
            match queues.iter_mut().find(|(entry, _)| *entry == key) {
                Some((_, queue)) => queue.push((event.minute, event.title.clone())),
                None => queues.push((key, vec![(event.minute, event.title.clone())])),
            }
        } else if let Some((_, queue)) = queues.iter_mut().find(|(entry, _)| *entry == key) {
            if let Some((from, title)) = queue.first().cloned() {
                queue.remove(0);
                blocks.push(Block {
                    step: event.step,
                    id: event.id,
                    title,
                    from,
                    to: event.minute.max(from),
                    open: false,
                });
            }
        }
        // An end with no start is skipped.
    }
    // The starts left without an end run to the end of the time line.
    for ((step, id), queue) in queues {
        for (from, title) in queue {
            blocks.push(Block {
                step,
                id,
                title,
                from,
                to: end.max(from),
                open: true,
            });
        }
    }
    blocks.sort_by(|a, b| a.from.total_cmp(&b.from));
    blocks
}

/// The minutes of the union of the blocks: overlapping blocks count once.
fn working(blocks: &[Block]) -> f64 {
    let mut spans: Vec<(f64, f64)> = blocks
        .iter()
        .map(|block| (block.from, block.to))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut total = 0.0;
    let mut current: Option<(f64, f64)> = None;
    for (from, to) in spans {
        match current {
            Some((start, end)) if from <= end => {
                current = Some((start, end.max(to)));
            }
            _ => {
                if let Some((start, end)) = current {
                    total += end - start;
                }
                current = Some((from, to));
            }
        }
    }
    if let Some((start, end)) = current {
        total += end - start;
    }
    total
}

/// The state of the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// No result.json and the pid of run.json is alive.
    Running,
    /// result.json without a stopped text.
    Finished,
    /// result.json with a stopped text.
    Stopped,
    /// No result.json and the pid is gone or there is no run.json.
    Cut,
}

/// The state of one task.
#[derive(Debug, Clone, PartialEq)]
pub enum TaskState {
    /// Its id is in result.json.
    Joined,
    /// The step open now, with its agent.
    Open { agent: char, step: Step },
    /// The last step that ended.
    Ended(Step),
    /// Nothing seen yet.
    NotStarted,
}

/// One row of the task list: the number, the title, the state and the
/// agent that wrote it.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    /// The 1-based number in the list.
    pub number: usize,
    pub title: String,
    pub state: TaskState,
    /// The agent that wrote it — the agent of its first write event; none
    /// when the task has no write event.
    pub agent: Option<char>,
}

/// One agent's lane: its blocks and its working and waiting minutes.
#[derive(Debug, Clone, PartialEq)]
pub struct Lane {
    pub name: char,
    pub blocks: Vec<Block>,
    pub working: f64,
    pub waiting: f64,
}

/// The joins lane: the join blocks of both agents, in order of time, the
/// number of joins and the minutes they cover — a join is the work of the
/// join thread, not of an agent, so it is not in the lanes of A and B.
#[derive(Debug, Clone, PartialEq)]
pub struct JoinLane {
    pub blocks: Vec<Block>,
    pub count: usize,
    pub minutes: f64,
}

/// What the screen shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    /// False when events.jsonl is missing: the screen then shows one line,
    /// "No run yet. Start one with dsh-pair run."
    pub has_events: bool,
    pub state: RunState,
    /// The end of the time line, in minutes.
    pub minutes: f64,
    /// The stopped text when the run stopped.
    pub stopped: Option<String>,
    /// The goal of the plan; none when there is no run.json.
    pub goal: Option<String>,
    pub lanes: [Lane; 2],
    /// The joins of both agents, in order of time.
    pub joins: JoinLane,
    pub tasks: Vec<TaskRow>,
}

/// What the screen shows, from the texts of run.json, events.jsonl and
/// result.json — any of the three may be missing — "now" in unix
/// milliseconds, and whether the pid of run.json is alive.
pub fn screen(
    run_text: Option<&str>,
    events_text: Option<&str>,
    result_text: Option<&str>,
    now_ms: u64,
    pid_alive: impl Fn(u32) -> bool,
) -> Screen {
    let run = run_text.and_then(parse_run_json);
    let result = result_text.and_then(parse_result_json);
    let events = events_text.map(parse_events).unwrap_or_default();
    // The end of the time line: the minutes of result.json when it exists;
    // else, the pid alive, now minus started_at_ms; else the greatest
    // minute of the events.
    let minutes = if let Some(result) = &result {
        result.minutes
    } else if let Some(run) = &run {
        if pid_alive(run.pid) {
            now_ms.saturating_sub(run.started_at_ms) as f64 / 60_000.0
        } else {
            events
                .iter()
                .map(|event| event.minute)
                .fold(0.0, f64::max)
        }
    } else {
        events
            .iter()
            .map(|event| event.minute)
            .fold(0.0, f64::max)
    };
    // The state of the run.
    let state = match (&result, &run) {
        (Some(result), _) => {
            if result.stopped.is_some() {
                RunState::Stopped
            } else {
                RunState::Finished
            }
        }
        (None, Some(run)) if pid_alive(run.pid) => RunState::Running,
        (None, _) => RunState::Cut,
    };
    // The lanes: the blocks of each agent on the time line — write, review
    // and fix only, a join runs in its own thread — its working minutes and
    // its waiting minutes: the end of the time line minus the union of its
    // blocks, so blocks that overlap are not counted twice.
    let lanes = ['A', 'B'].map(|name| {
        let blocks = blocks(name, &events, minutes, |step| step != Step::Join);
        let working = working(&blocks);
        Lane {
            name,
            blocks,
            working,
            waiting: (minutes - working).max(0.0),
        }
    });
    // The joins lane: the join blocks of both agents, in order of time.
    let mut join_blocks = blocks('A', &events, minutes, |step| step == Step::Join);
    join_blocks.extend(blocks('B', &events, minutes, |step| step == Step::Join));
    join_blocks.sort_by(|a, b| a.from.total_cmp(&b.from));
    let joins = JoinLane {
        count: join_blocks.len(),
        minutes: working(&join_blocks),
        blocks: join_blocks,
    };
    // The tasks: every task of the plan in order, or only those seen in
    // events when there is no run.json.
    let task_ids: Vec<usize> = match &run {
        Some(run) => (0..run.tasks.len()).collect(),
        None => {
            let mut ids: Vec<usize> = Vec::new();
            for event in &events {
                if !ids.contains(&event.id) {
                    ids.push(event.id);
                }
            }
            ids
        }
    };
    let tasks = task_ids
        .iter()
        .enumerate()
        .map(|(ix, &id)| {
            let mine: Vec<&Event> = events.iter().filter(|event| event.id == id).collect();
            let state = if result
                .as_ref()
                .is_some_and(|result| result.joined.contains(&id))
            {
                TaskState::Joined
            } else {
                task_state(&mine)
            };
            let title = match &run {
                Some(run) => run.tasks.get(id).cloned(),
                None => None,
            }
            .or_else(|| mine.first().map(|event| event.title.clone()))
            .unwrap_or_default();
            TaskRow {
                number: ix + 1,
                title,
                state,
                agent: mine
                    .iter()
                    .filter(|event| event.step == Step::Write)
                    .map(|event| event.agent)
                    .next(),
            }
        })
        .collect();
    Screen {
        has_events: events_text.is_some(),
        state,
        minutes,
        stopped: result.and_then(|result| result.stopped),
        goal: run.map(|run| run.goal),
        lanes,
        joins,
        tasks,
    }
}

/// The state of a task that did not join: the step open now with its agent,
/// else the last step that ended, else not started.
fn task_state(mine: &[&Event]) -> TaskState {
    // Per (agent, step): the starts left without an end, in order.
    let mut queues: Vec<((char, Step), Vec<f64>)> = Vec::new();
    for event in mine {
        let key = (event.agent, event.step);
        if event.started {
            match queues.iter_mut().find(|(entry, _)| *entry == key) {
                Some((_, queue)) => queue.push(event.minute),
                None => queues.push((key, vec![event.minute])),
            }
        } else if let Some((_, queue)) = queues.iter_mut().find(|(entry, _)| *entry == key) {
            if !queue.is_empty() {
                queue.remove(0);
            }
        }
    }
    let open = queues
        .iter()
        .find_map(|((agent, step), queue)| queue.last().map(|_| (*agent, *step)));
    if let Some((agent, step)) = open {
        return TaskState::Open { agent, step };
    }
    match mine
        .iter()
        .filter(|event| !event.started)
        .max_by(|a, b| a.minute.total_cmp(&b.minute))
    {
        Some(event) => TaskState::Ended(event.step),
        None => TaskState::NotStarted,
    }
}

// ------------------------------------------------------------------
// The Two agents flow (Juan 2026-12-29): planning.json, plan.json, the
// phase decision and the run.log tail — pure, from the texts of the home.
// A bad or missing text never fails the screen.
// ------------------------------------------------------------------

/// planning.json: what the plan command is doing — planning, ready or
/// failed — when it started, its pid, the goal and the error or none.
#[derive(Debug, Clone, PartialEq)]
pub struct Planning {
    pub state: String,
    pub started_at_ms: u64,
    pub pid: i32,
    pub goal: String,
    pub error: Option<String>,
}

/// planning.json, or None when the text is missing or does not parse. A
/// missing state is no planning text: the screen falls to the next phase.
pub fn parse_planning_json(text: &str) -> Option<Planning> {
    let value: Value = serde_json::from_str(text).ok()?;
    let state = value["state"].as_str()?.to_string();
    let started_at_ms = value["started_at_ms"].as_u64().unwrap_or(0);
    let pid = value["pid"].as_i64().unwrap_or(0) as i32;
    let goal = value["goal"].as_str().unwrap_or_default().to_string();
    let error = value["error"].as_str().map(str::to_string);
    Some(Planning {
        state,
        started_at_ms,
        pid,
        goal,
        error,
    })
}

/// One task of plan.json, as the plan view shows it: its id in the
/// needs/proves lists, its title, its files, the ids it needs and the id
/// it proves. The 1-based number the view shows is the id plus one.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanRow {
    pub id: usize,
    pub title: String,
    pub files: Vec<String>,
    pub needs: Vec<usize>,
    pub proves: Option<usize>,
}

/// The tasks of plan.json, in order, as [`PlanRow`]s. A bad or missing
/// text gives none — the screen never fails.
pub fn parse_plan_json(text: &str) -> Vec<PlanRow> {
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return Vec::new(),
    };
    value["tasks"]
        .as_array()
        .map(|tasks| {
            tasks
                .iter()
                .enumerate()
                .map(|(id, task)| PlanRow {
                    id,
                    title: task["title"].as_str().unwrap_or_default().to_string(),
                    files: task["files"]
                        .as_array()
                        .map(|files| {
                            files
                                .iter()
                                .filter_map(|file| file.as_str())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    needs: task["needs"]
                        .as_array()
                        .map(|needs| {
                            needs
                                .iter()
                                .filter_map(|need| need.as_u64())
                                .map(|need| need as usize)
                                .collect()
                        })
                        .unwrap_or_default(),
                    proves: task["proves"].as_u64().map(|prove| prove as usize),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The measure of a plan, from the text of plan.json — the rule of
/// [`Plan::measure`] in crates/dsh-pair/src/plan.rs: a task waits for every
/// lower id that it needs or that shares a file with it, so a chain is a
/// path where each task waits for the one before it; the longest chain is
/// the one with the most minutes and on a tie the chain with the lower ids
/// wins; the best is total / max(longest, total / 2). Minutes are writing
/// only.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanMeasure {
    /// The sum of every task's minutes.
    pub total: f64,
    /// The most minutes along one chain of tasks that wait for each other.
    pub longest: f64,
    /// The ids of that chain, in order; on a tie, the chain with the lower
    /// ids.
    pub chain: Vec<usize>,
    /// The most that two agents can gain: `total / max(longest, total / 2)`.
    pub best: f64,
}

/// The measure of the text of plan.json, by the rule of [`PlanMeasure`]. A
/// task whose minutes are missing or not a number counts 0; an empty or bad
/// task list gives total 0, longest 0 and best 0. The function never fails
/// and never divides by zero.
pub fn plan_measure(text: &str) -> PlanMeasure {
    let zeros = || PlanMeasure {
        total: 0.0,
        longest: 0.0,
        chain: Vec::new(),
        best: 0.0,
    };
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return zeros(),
    };
    let tasks = match value["tasks"].as_array() {
        Some(tasks) if !tasks.is_empty() => tasks,
        _ => return zeros(),
    };
    // Per task: the minutes (0 when missing or not a number), the files and
    // the needs.
    let minutes: Vec<f64> = tasks
        .iter()
        .map(|task| task["minutes"].as_f64().unwrap_or(0.0))
        .collect();
    let files: Vec<Vec<&str>> = tasks
        .iter()
        .map(|task| {
            task["files"]
                .as_array()
                .map(|files| {
                    files
                        .iter()
                        .filter_map(|file| file.as_str())
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    let needs: Vec<Vec<usize>> = tasks
        .iter()
        .map(|task| {
            task["needs"]
                .as_array()
                .map(|needs| {
                    needs
                        .iter()
                        .filter_map(|need| need.as_u64())
                        .map(|need| need as usize)
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    let total: f64 = minutes.iter().sum();
    // ends[id] is the longest chain of minutes that ends at task id, and the
    // ids of it: a task waits for every lower id that it needs or that
    // shares a file with it.
    let mut ends: Vec<(f64, Vec<usize>)> = Vec::with_capacity(tasks.len());
    for (id, minutes) in minutes.iter().enumerate() {
        let mut best: Option<(f64, Vec<usize>)> = None;
        for u in 0..id {
            let waits = needs[id].contains(&u)
                || files[id].iter().any(|f| files[u].iter().any(|g| f == g));
            if waits {
                let (sum, mut chain) = ends[u].clone();
                chain.push(id);
                let cand = (sum + minutes, chain);
                if best.as_ref().is_none_or(|b| chain_better(&cand, b)) {
                    best = Some(cand);
                }
            }
        }
        match best {
            Some(pair) => ends.push(pair),
            None => ends.push((*minutes, vec![id])),
        }
    }
    let (longest, chain) = ends
        .into_iter()
        .reduce(|a, b| if chain_better(&b, &a) { b } else { a })
        .unwrap_or((0.0, Vec::new()));
    // The most that two agents can gain; a zero denominator gives 0.
    let denom = longest.max(total / 2.0);
    let best = if denom != 0.0 { total / denom } else { 0.0 };
    PlanMeasure {
        total,
        longest,
        chain,
        best,
    }
}

/// True when chain candidate `a` is the better one: more minutes, and on a
/// tie the chain with the lower ids.
fn chain_better(a: &(f64, Vec<usize>), b: &(f64, Vec<usize>)) -> bool {
    a.0 > b.0 || (a.0 == b.0 && a.1 < b.1)
}

/// The last `max` lines of a text, in order; fewer lines than `max` gives
/// them all. The run.log tail of a cut run: the screen shows these when
/// run.json exists, result.json is missing and the pid is gone. A missing
/// file is none — the caller passes no text and gets none.
pub fn log_tail(text: &str, max: usize) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max);
    lines[start..].iter().map(|line| line.to_string()).collect()
}

/// What the Two agents screen shows, in the order of precedence.
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// The run of run.json has no result.json and its pid is alive, or
    /// there is a run.json with result.json — the finished screen of
    /// today: the lanes, the agent cards, the task list, the header —
    /// plus Stop while the state is Running and New goal once it is
    /// finished. An events.jsonl without run.json keeps this screen too.
    Run,
    /// There is a run.json and result.json is missing: the last lines of
    /// run.log in the home instead of the lanes, plus New goal.
    Died { log: Vec<String> },
    /// planning.json is newer than run.json (or there is no run.json) and
    /// says "planning" with the planner's pid alive: the word "planning"
    /// and the minutes since its started_at_ms.
    Planning { started_at_ms: u64 },
    /// planning.json says "failed", or "planning" with the planner's pid
    /// gone — "the planner stopped": the error text, with the goal still
    /// in the goal box.
    Failed { error: String, goal: String },
    /// planning.json is newer than run.json (or there is no run.json) and
    /// says "ready": the tasks of plan.json in order, with the buttons
    /// Start and Discard — the old run files may be there still.
    Ready { rows: Vec<PlanRow> },
    /// Nothing of the above: the idle box — the goal, the repo folder and
    /// the Plan button.
    Idle,
}

/// The phase of the home, in the order of precedence: (1) the run of
/// run.json has no result.json and its pid is alive: [`Phase::Run`];
/// (2) planning.json is newer than run.json (started_at_ms), or there is
/// no run.json: Planning, Failed or Ready by its state — "planning" with
/// a pid that is gone is Failed, with the error "the planner stopped";
/// (3) there is a run.json: Run when result.json exists (the finished
/// screen of today), Died when it does not; (4) an events.jsonl without
/// run.json keeps the screen of today: [`Phase::Run`]; (5) nothing of
/// the above: [`Phase::Idle`]. Any of the texts may be missing; a bad or
/// missing text never fails the screen.
pub fn phase(
    run_text: Option<&str>,
    events_text: Option<&str>,
    planning_text: Option<&str>,
    plan_text: Option<&str>,
    result_text: Option<&str>,
    run_log: Option<&str>,
    pid_alive: impl Fn(u32) -> bool,
) -> Phase {
    let run = run_text.and_then(parse_run_json);
    let planning = planning_text.and_then(parse_planning_json);
    // (1) The run of run.json has no result.json and its pid is alive.
    if let Some(run) = &run {
        if result_text.is_none() && pid_alive(run.pid) {
            return Phase::Run;
        }
    }
    // (2) planning.json is newer than run.json, or there is no run.json.
    if let Some(planning) = &planning {
        let newer = match &run {
            Some(run) => planning.started_at_ms > run.started_at_ms,
            None => true,
        };
        if newer {
            match planning.state.as_str() {
                "planning" => {
                    let alive = planning.pid > 0 && pid_alive(planning.pid as u32);
                    if alive {
                        return Phase::Planning {
                            started_at_ms: planning.started_at_ms,
                        };
                    }
                    // The planner stopped: Failed with that error.
                    return Phase::Failed {
                        error: "the planner stopped".to_string(),
                        goal: planning.goal.clone(),
                    };
                }
                "failed" => {
                    return Phase::Failed {
                        error: planning.error.clone().unwrap_or_default(),
                        goal: planning.goal.clone(),
                    };
                }
                "ready" => {
                    return Phase::Ready {
                        rows: plan_text.map(parse_plan_json).unwrap_or_default(),
                    };
                }
                _ => {}
            }
        }
    }
    // (3) There is a run.json: Run when result.json exists, Died when it
    // does not — the last 10 lines of run.log instead of the lanes.
    if let Some(_run) = &run {
        if result_text.is_some() {
            return Phase::Run;
        }
        return Phase::Died {
            log: run_log.map(|text| log_tail(text, 10)).unwrap_or_default(),
        };
    }
    // (4) An events.jsonl without run.json keeps the screen of today.
    if events_text.is_some() {
        return Phase::Run;
    }
    // (5) Nothing of the above: the idle box.
    Phase::Idle
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events_text(lines: &[&str]) -> String {
        lines.join("\n")
    }

    /// A gap in the middle and one at the end count as waiting: the waiting
    /// minutes are the end of the time line minus the union of the blocks.
    #[test]
    fn a_gap_in_the_middle_and_one_at_the_end_count_as_waiting() {
        let text = events_text(&[
            r#"{"minute":0.0,"agent":"A","step":"write","started":true,"id":0,"title":"one"}"#,
            r#"{"minute":2.0,"agent":"A","step":"write","started":false,"id":0,"title":"one"}"#,
            r#"{"minute":5.0,"agent":"A","step":"write","started":true,"id":1,"title":"two"}"#,
            r#"{"minute":7.0,"agent":"A","step":"write","started":false,"id":1,"title":"two"}"#,
        ]);
        let result = r#"{"minutes":10.0,"joined":[0,1],"joins":2,"reviews":0,"fixes":0,"stopped":null}"#;
        let screen = screen(None, Some(&text), Some(result), 0, |_| false);
        // Union [0,2] + [5,7] = 4 worked; 10 - 4 = 6 waiting: the gap
        // 2..5 and the end 7..10.
        assert_eq!(screen.lanes[0].working, 4.0);
        assert_eq!(screen.lanes[0].waiting, 6.0);
    }

    /// Overlapping blocks count once: the union of [0,5] and [3,8] is [0,8].
    #[test]
    fn overlapping_blocks_count_once() {
        let text = events_text(&[
            r#"{"minute":0.0,"agent":"A","step":"write","started":true,"id":0,"title":"one"}"#,
            r#"{"minute":5.0,"agent":"A","step":"write","started":false,"id":0,"title":"one"}"#,
            r#"{"minute":3.0,"agent":"A","step":"fix","started":true,"id":0,"title":"one"}"#,
            r#"{"minute":8.0,"agent":"A","step":"fix","started":false,"id":0,"title":"one"}"#,
        ]);
        let result = r#"{"minutes":10.0,"joined":[0],"joins":1,"reviews":0,"fixes":0,"stopped":null}"#;
        let screen = screen(None, Some(&text), Some(result), 0, |_| false);
        assert_eq!(screen.lanes[0].working, 8.0);
        assert_eq!(screen.lanes[0].waiting, 2.0);
    }

    /// Joins are not work of an agent: an agent ends a write at minute 2,
    /// its join runs from 2 to 5 and nothing else until the end at 6 — it
    /// worked 2 and waited 4, and the joins lane holds the one block.
    #[test]
    fn a_join_is_not_work_of_an_agent() {
        let text = events_text(&[
            r#"{"minute":0.0,"agent":"A","step":"write","started":true,"id":0,"title":"one"}"#,
            r#"{"minute":2.0,"agent":"A","step":"write","started":false,"id":0,"title":"one"}"#,
            r#"{"minute":2.0,"agent":"A","step":"join","started":true,"id":0,"title":"one"}"#,
            r#"{"minute":5.0,"agent":"A","step":"join","started":false,"id":0,"title":"one"}"#,
        ]);
        let result = r#"{"minutes":6.0,"joined":[0],"joins":1,"reviews":0,"fixes":0,"stopped":null}"#;
        let screen = screen(None, Some(&text), Some(result), 0, |_| false);
        assert_eq!(screen.lanes[0].working, 2.0);
        assert_eq!(screen.lanes[0].waiting, 4.0);
        assert_eq!(screen.lanes[0].blocks.len(), 1);
        assert_eq!(screen.joins.count, 1);
        assert_eq!(screen.joins.blocks.len(), 1);
        assert_eq!(screen.joins.minutes, 3.0);
    }

    /// A half line at the end is skipped: the last full line stands and the
    /// open start runs to the end of the time line.
    #[test]
    fn a_half_line_at_the_end_is_skipped() {
        let text = "{\"minute\":1.0,\"agent\":\"A\",\"step\":\"write\",\"started\":true,\"id\":0,\"title\":\"one\"}\n{\"minute\":2.0,\"agent\":\"A\",\"step\":\"write\",\"started\":tru";
        let screen = screen(None, Some(text), None, 0, |_| false);
        // No run.json: cut, and the end of the time line is the greatest
        // minute of the events — the half line does not count.
        assert_eq!(screen.state, RunState::Cut);
        assert_eq!(screen.minutes, 1.0);
        assert_eq!(screen.lanes[0].blocks.len(), 1);
        assert_eq!(screen.lanes[0].blocks[0].to, 1.0);
    }

    /// No run.json: the run is cut, the end of the time line is the greatest
    /// minute of the events and the tasks are only those seen in events.
    #[test]
    fn no_run_json_is_cut_and_the_tasks_come_from_events() {
        let text = events_text(&[
            r#"{"minute":1.0,"agent":"A","step":"write","started":true,"id":0,"title":"one"}"#,
            r#"{"minute":2.0,"agent":"A","step":"write","started":false,"id":0,"title":"one"}"#,
            r#"{"minute":1.5,"agent":"B","step":"write","started":true,"id":1,"title":"two"}"#,
        ]);
        let screen = screen(None, Some(&text), None, u64::MAX, |_| true);
        assert_eq!(screen.state, RunState::Cut);
        assert!(screen.goal.is_none());
        assert_eq!(screen.minutes, 2.0);
        assert_eq!(screen.tasks.len(), 2);
        assert_eq!(screen.tasks[0].title, "one");
        assert_eq!(screen.tasks[1].title, "two");
    }

    /// A pid that is gone: no result.json and the pid of run.json is dead —
    /// the run is cut and the end of the time line is the greatest minute
    /// of the events, not now minus the start.
    #[test]
    fn a_pid_that_is_gone_is_cut() {
        let run = r#"{"started_at_ms":0,"pid":424242,"plan":{"goal":"ship","tasks":[{"title":"one"}]}}"#;
        let text = events_text(&[
            r#"{"minute":3.0,"agent":"A","step":"write","started":true,"id":0,"title":"one"}"#,
        ]);
        let screen = screen(Some(run), Some(&text), None, 1_000_000_000_000, |_| false);
        assert_eq!(screen.state, RunState::Cut);
        assert_eq!(screen.minutes, 3.0);
        assert_eq!(screen.lanes[0].blocks[0].to, 3.0);
    }

    // The measure of the plan, from plan.json — the rule of Plan::measure.

    /// "Three tasks with minutes 3, 3 and 2, the third needing the first
    /// two, gives total 8, longest 5 and best 8 / max(5, 4) = 1.6."
    #[test]
    fn the_measure_of_the_example() {
        let text = r#"{"goal":"g","tasks":[
            {"title":"one","files":["a.rs"],"needs":[],"minutes":3.0},
            {"title":"two","files":["b.rs"],"needs":[],"minutes":3.0},
            {"title":"three","files":["c.rs"],"needs":[0,1],"minutes":2.0}
        ]}"#;
        let measure = plan_measure(text);
        assert_eq!(measure.total, 8.0);
        assert_eq!(measure.longest, 5.0);
        assert_eq!(measure.best, 1.6);
    }

    /// "A task waits for every lower id it needs or that shares a file with
    /// it" — a chain made through a shared file and not needs: the two
    /// tasks share one file, so the chain is 2 + 3 = 5 and the best is
    /// 5 / max(5, 2.5) = 1.
    #[test]
    fn a_chain_made_through_a_shared_file_and_not_needs() {
        let text = r#"{"tasks":[
            {"title":"one","files":["same.rs"],"minutes":2.0},
            {"title":"two","files":["same.rs"],"minutes":3.0}
        ]}"#;
        let measure = plan_measure(text);
        assert_eq!(measure.total, 5.0);
        assert_eq!(measure.longest, 5.0);
        assert_eq!(measure.best, 1.0);
    }

    /// "On a tie the chain with the lower ids wins": both chains 3 + 2, so
    /// the chain [0, 2] wins over [1, 2].
    #[test]
    fn on_a_tie_the_chain_with_the_lower_ids_wins() {
        let text = r#"{"tasks":[
            {"title":"one","files":["a.rs"],"minutes":3.0},
            {"title":"two","files":["b.rs"],"minutes":3.0},
            {"title":"three","files":["c.rs"],"needs":[0,1],"minutes":2.0}
        ]}"#;
        let measure = plan_measure(text);
        assert_eq!(measure.chain, vec![0, 2]);
    }

    /// "A task whose minutes are missing or not a number counts 0": the
    /// first task has no minutes and the second a string — both count 0,
    /// and the chain of the third is 0 + 0 + 2 = 2.
    #[test]
    fn a_missing_or_bad_minutes_count_zero() {
        let text = r#"{"tasks":[
            {"title":"one","files":["a.rs"]},
            {"title":"two","files":["b.rs"],"minutes":"three"},
            {"title":"three","files":["c.rs"],"needs":[0,1],"minutes":2.0}
        ]}"#;
        let measure = plan_measure(text);
        assert_eq!(measure.total, 2.0);
        assert_eq!(measure.longest, 2.0);
        // 2 / max(2, 1) = 1.
        assert_eq!(measure.best, 1.0);
    }

    /// "An empty or bad task list gives total 0, longest 0 and best 0 — the
    /// function never fails and never divides by zero": an empty list, a
    /// missing list, a list that is not a list and broken text all give the
    /// three zeros.
    #[test]
    fn an_empty_or_bad_task_list_gives_the_three_zeros() {
        for text in [
            r#"{"tasks":[]}"#,
            r#"{"goal":"g"}"#,
            r#"{"tasks":5}"#,
            r#"not json at all"#,
        ] {
            let measure = plan_measure(text);
            assert_eq!(measure.total, 0.0, "text {text}");
            assert_eq!(measure.longest, 0.0, "text {text}");
            assert_eq!(measure.best, 0.0, "text {text}");
        }
    }
}