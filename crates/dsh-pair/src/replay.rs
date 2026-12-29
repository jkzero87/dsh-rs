//! replay — runs a list of tasks over a Board with a virtual clock, so the
//! rules can be tested on whole runs and the example can replay the repo's
//! real history.
//!
//! At minute 0 the first task starts its preparation. A task takes
//! [`PREP_MIN`] minutes to prepare, one at a time, and only while fewer than
//! [`READY_LIMIT`] tasks are Ready. Writing and reviewing take the task's own
//! minutes, a fix takes [`FIX_MIN`], a join takes [`JOIN_MIN`], one join at a
//! time. At each instant: first close what ended (join, new task, A, B),
//! then give orders (A, B), then start a join, then start preparing a task.
//!
//! The clock is virtual: minutes are f64 and only event times are visited.
//! The caller decides through [`Choices`]: which reviews find faults, which
//! tasks touch an extra file, which joins fail and which sessions die. A
//! dead session comes back [`BACK_MIN`] minutes later; a person resolves a
//! Stuck task [`RESOLVE_MIN`] minutes after it became Stuck.
//!
//! The run also measures the time: per agent, the minutes working, waiting
//! and dead, and the waits of each agent by [`Cause`], with the count, the
//! median and the state split of the behind_other waits, and every
//! behind_other wait segment with its waiting task and holders
//! ([`BehindOtherWait`]). The rules are only read to measure, never changed.

use crate::{Agent, Board, Join, Order, State};

/// Minutes a task takes to prepare before it can be written.
pub const PREP_MIN: f64 = 3.3;
/// Minutes a fix takes.
pub const FIX_MIN: f64 = 3.0;
/// Minutes a join takes.
pub const JOIN_MIN: f64 = 1.5;
/// A preparation starts only while fewer than this many tasks are Ready.
pub const READY_LIMIT: usize = 2;
/// Minutes a dead session is gone before it comes back.
pub const BACK_MIN: f64 = 5.0;
/// Minutes after a task is Stuck before a person resolves it.
pub const RESOLVE_MIN: f64 = 10.0;

/// One task of a replay run.
#[derive(Debug, Clone)]
pub struct ReplayTask {
    pub title: String,
    pub files: Vec<String>,
    pub needs: Vec<usize>,
    pub review: bool,
    /// Minutes the writing takes.
    pub write_min: f64,
    /// Minutes the review takes (unused when review is false).
    pub review_min: f64,
}

/// What the caller decides during a run.
#[derive(Debug, Clone)]
pub struct Choices {
    /// Per task id: does the review of this task find faults.
    pub faults: Vec<bool>,
    /// Per task id: files this task touches on top of its declared ones.
    pub extra_files: Vec<Vec<String>>,
    /// Join failures, consumed in order, one per join: when the entry for a
    /// join is true, that join fails. When the pool runs out, joins no
    /// longer fail. The example passes an empty pool.
    pub join_fails: Vec<bool>,
    /// Sessions that die: (agent, minute). A dead session comes back
    /// [`BACK_MIN`] minutes later.
    pub deaths: Vec<(Agent, f64)>,
}

impl Choices {
    /// A run where nothing goes wrong.
    pub fn quiet(tasks: usize) -> Choices {
        Choices {
            faults: vec![false; tasks],
            extra_files: vec![Vec::new(); tasks],
            join_fails: Vec::new(),
            deaths: Vec::new(),
        }
    }
}

/// What one logged event is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Write,
    Review,
    Join,
}

impl Kind {
    /// The word the log prints.
    pub fn word(self) -> &'static str {
        match self {
            Kind::Write => "writes",
            Kind::Review => "reviews",
            Kind::Join => "joins",
        }
    }
}

/// One logged event: an agent finished writing or reviewing a task, or a
/// join closed.
#[derive(Debug, Clone)]
pub struct Event {
    pub minute: f64,
    pub agent: Agent,
    pub kind: Kind,
    pub ids: Vec<usize>,
    pub subject: String,
}

/// Why an alive agent that is not writing, reviewing or fixing waits. The
/// first cause that applies, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// A Ready task it could write, tied to an open task of the other agent.
    BehindOther,
    /// A Ready task held back by an older Ready or Stuck task, or a need.
    InOrder,
    /// No task is Ready and some are left to prepare.
    NoReady,
    /// No task is Ready and none is left to prepare.
    TheEnd,
}

impl Cause {
    /// The word the report prints.
    pub fn word(self) -> &'static str {
        match self {
            Cause::BehindOther => "behind_other",
            Cause::InOrder => "in_order",
            Cause::NoReady => "no_ready",
            Cause::TheEnd => "the_end",
        }
    }

    /// The place of the cause in the per-cause arrays.
    pub fn index(self) -> usize {
        match self {
            Cause::BehindOther => 0,
            Cause::InOrder => 1,
            Cause::NoReady => 2,
            Cause::TheEnd => 3,
        }
    }
}

/// The state group of the open task a behind_other wait is about: Writing,
/// ToReview or Reviewing, ToFix or Fixing, or ToJoin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitState {
    Writing,
    Review,
    Fix,
    ToJoin,
}

impl WaitState {
    /// The word the report prints.
    pub fn word(self) -> &'static str {
        match self {
            WaitState::Writing => "Writing",
            WaitState::Review => "ToReview/Reviewing",
            WaitState::Fix => "ToFix/Fixing",
            WaitState::ToJoin => "ToJoin",
        }
    }

    /// The place of the group in the per-state arrays.
    pub fn index(self) -> usize {
        match self {
            WaitState::Writing => 0,
            WaitState::Review => 1,
            WaitState::Fix => 2,
            WaitState::ToJoin => 3,
        }
    }

    /// The group of a task state; an open state only.
    pub fn of(state: State) -> WaitState {
        match state {
            State::Writing => WaitState::Writing,
            State::ToReview | State::Reviewing => WaitState::Review,
            State::ToFix | State::Fixing => WaitState::Fix,
            _ => WaitState::ToJoin,
        }
    }
}

/// One behind_other wait segment: the agent that waits, its minutes, the
/// Ready task it waits for and the open tasks of the other agent that hold
/// it. The minutes of the segments of an agent add up to its behind_other
/// total.
#[derive(Debug, Clone)]
pub struct BehindOtherWait {
    /// The agent that waits.
    pub agent: Agent,
    /// The minutes of the segment.
    pub minutes: f64,
    /// The waiting task: the lowest-id Ready task held by open tasks of the
    /// other agent.
    pub task: usize,
    /// The open tasks of the other agent that hold the waiting task.
    pub holders: Vec<usize>,
    /// The state group of the lowest-id holder.
    pub state: WaitState,
}

/// The waits of one agent: the minutes per cause, and for behind_other the
/// number of separate waits, their median length, and the minutes split by
/// the state of the task it waits for.
#[derive(Debug, Clone, Default)]
pub struct Waits {
    /// The minutes per cause, in the order of [`Cause`].
    pub minutes: [f64; 4],
    /// How many separate behind_other waits there were.
    pub behind_other_waits: usize,
    /// The median length, in minutes, of the behind_other waits.
    pub behind_other_median: f64,
    /// The minutes of behind_other per state group, in the order of
    /// [`WaitState`].
    pub behind_other_states: [f64; 4],
    /// The lengths of the behind_other waits, for the median.
    lengths: Vec<f64>,
}

impl Waits {
    /// The total minutes waiting.
    pub fn total(&self) -> f64 {
        self.minutes.iter().sum()
    }

    /// One wait segment of `minutes` minutes: the cause, and for
    /// behind_other the state group of the open task it waits for.
    fn add(&mut self, cause: Cause, minutes: f64, state: Option<WaitState>) {
        self.minutes[cause.index()] += minutes;
        if let Some(state) = state {
            self.behind_other_states[state.index()] += minutes;
        }
    }

    /// A new behind_other wait begins.
    fn begin(&mut self) {
        self.behind_other_waits += 1;
    }

    /// A behind_other wait ends: its length goes to the median.
    fn note_wait(&mut self, length: f64) {
        self.lengths.push(length);
    }

    /// The median of the behind_other wait lengths, once the run is over.
    fn finish(&mut self) {
        self.lengths.sort_by(|a, b| a.total_cmp(b));
        self.behind_other_median = match self.lengths.len() {
            0 => 0.0,
            n if n % 2 == 1 => self.lengths[n / 2],
            n => (self.lengths[n / 2 - 1] + self.lengths[n / 2]) / 2.0,
        };
    }
}

/// What one agent did during a run, in minutes.
#[derive(Debug, Clone, Copy, Default)]
pub struct AgentTime {
    /// Minutes writing, reviewing and fixing.
    pub working: f64,
    /// Minutes waiting, the sum of the causes.
    pub waiting: f64,
    /// Minutes dead.
    pub dead: f64,
}

/// The result of a run.
#[derive(Debug)]
pub struct Run {
    pub board: Board,
    pub events: Vec<Event>,
    /// Minutes the run took.
    pub minutes: f64,
    pub joins: usize,
    pub join_failures: usize,
    pub deaths: usize,
    pub resolved: usize,
    /// Per agent (A then B): the minutes working, waiting and dead.
    pub agent_time: [AgentTime; 2],
    /// Per agent (A then B): the waits and their causes.
    pub waits: [Waits; 2],
    /// Every behind_other wait segment of the run, in the order it closed.
    pub behind_other_segments: Vec<BehindOtherWait>,
}

#[derive(Debug, Clone, Copy)]
enum WorkKind {
    Write,
    Review,
    Fix,
}

#[derive(Debug, Clone, Copy)]
struct Doing {
    id: usize,
    kind: WorkKind,
    end: f64,
}

/// Runs `tasks` over a board with the rules and the virtual clock, and
/// returns the board, the event log and the totals.
pub fn run(tasks: &[ReplayTask], choices: &Choices) -> Run {
    // Tasks enter the board one by one, as their preparation ends.
    let mut board = Board::new();
    assert_eq!(choices.faults.len(), tasks.len());
    assert_eq!(choices.extra_files.len(), tasks.len());

    let mut next_prep = 0usize;
    let mut prep_end: Option<f64> = None;
    let mut doing: [Option<Doing>; 2] = [None, None];
    let mut join: Option<(Join, f64)> = None;
    let mut dead_until = [f64::NEG_INFINITY; 2];
    let mut deaths = choices.deaths.clone();
    deaths.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut resolves: Vec<(usize, f64)> = Vec::new();
    let mut join_pool = choices.join_fails.clone();
    let mut events: Vec<Event> = Vec::new();
    let mut joins = 0usize;
    let mut join_failures = 0usize;
    let mut deaths_done = 0usize;
    let mut resolved = 0usize;
    let mut now = 0.0;

    // The time accounting, one slot per agent. work_from: when the work of
    // the slot started. wait_seg: the open wait segment, (start, cause,
    // state group). wait_run: the open wait run, (start, cause), a run is a
    // maximal stretch of the same cause. dead_from: when the dead spell of
    // the slot started. The sums end in agent_time and waits.
    let mut work_from = [f64::NAN; 2];
    // At minute 0 the board is empty and no task is Ready: both agents wait
    // from the start, until the first instant gives them an order. The first
    // instant can be later than 0 when an event is pending there.
    let init_cause = if tasks.is_empty() {
        Cause::TheEnd
    } else {
        Cause::NoReady
    };
    let mut wait_seg: [Option<(f64, Cause, Option<WaitState>, Option<(usize, Vec<usize>)>)>; 2] =
        [
            Some((0.0, init_cause, None, None)),
            Some((0.0, init_cause, None, None)),
        ];
    let mut wait_run: [Option<(f64, Cause)>; 2] = [Some((0.0, init_cause)), Some((0.0, init_cause))];
    let mut dead_from = [f64::NAN; 2];
    let mut agent_time = [AgentTime::default(); 2];
    let mut waits = [Waits::default(), Waits::default()];
    let mut behind_other_segments: Vec<BehindOtherWait> = Vec::new();

    // Close the open wait segment of `slot` at minute `at`: its minutes go
    // to the cause the segment began with, and a behind_other segment is
    // listed with its waiting task and holders.
    macro_rules! close_seg {
        ($slot:expr, $at:expr) => {
            if let Some((start, cause, state, detail)) = wait_seg[$slot].as_ref() {
                let (start, cause, state, detail) = (*start, *cause, *state, detail.clone());
                waits[$slot].add(cause, $at - start, state);
                if cause == Cause::BehindOther {
                    let (task, holders) = detail.expect("a behind_other segment names its task");
                    behind_other_segments.push(BehindOtherWait {
                        agent: [Agent::A, Agent::B][$slot],
                        minutes: $at - start,
                        task,
                        holders,
                        state: state.expect("a behind_other segment has a state"),
                    });
                }
                wait_seg[$slot] = None;
            }
        };
    }
    // Close the open wait run of `slot` at minute `at`: the length of a
    // behind_other run goes to its median, and the run ends here.
    macro_rules! close_run {
        ($slot:expr, $at:expr) => {
            if let Some((start, cause)) = wait_run[$slot] {
                if cause == Cause::BehindOther {
                    waits[$slot].note_wait($at - start);
                }
                wait_run[$slot] = None;
            }
        };
    }

    loop {
        let all_joined = (0..board.len())
            .all(|id| board.state(id) == State::Joined);
        let done = all_joined
            && next_prep >= tasks.len()
            && prep_end.is_none()
            && doing.iter().all(|d| d.is_none())
            && join.is_none()
            && resolves.is_empty()
            && deaths.is_empty();
        if done {
            // The open waits and the open dead spell end at the end of the
            // run: there is no next event.
            for slot in 0..2 {
                close_seg!(slot, now);
                close_run!(slot, now);
                if !dead_from[slot].is_nan() {
                    agent_time[slot].dead += now.min(dead_until[slot]) - dead_from[slot];
                    dead_from[slot] = f64::NAN;
                }
                agent_time[slot].waiting = waits[slot].total();
                waits[slot].finish();
            }
            break;
        }
        // The next instant: the earliest pending event.
        let mut pending: Vec<f64> = Vec::new();
        if let Some(t) = prep_end {
            pending.push(t);
        }
        for d in doing.iter().flatten() {
            pending.push(d.end);
        }
        for &until in dead_until.iter() {
            if now < until {
                pending.push(until);
            }
        }
        if let Some((_, t)) = join {
            pending.push(t);
        }
        for (_, t) in &resolves {
            pending.push(*t);
        }
        for (_, t) in &deaths {
            pending.push(*t);
        }
        let t = match pending.iter().min_by(|a, b| a.total_cmp(b)) {
            Some(&t) => t,
            // Nothing pending: either the run is done or the first instant
            // (minute 0) has not run yet.
            None if now == 0.0 => 0.0,
            None => panic!(
                "the replay is stuck at minute {now} with {} tasks not Joined",
                (0..board.len())
                    .filter(|id| board.state(*id) != State::Joined)
                    .count()
            ),
        };
        now = t.max(now);

        // A dead spell that ended at this minute counts its minutes: the
        // agent is no longer dead when now reaches dead_until.
        for slot in 0..2 {
            if !dead_from[slot].is_nan() && now >= dead_until[slot] {
                agent_time[slot].dead += dead_until[slot] - dead_from[slot];
                dead_from[slot] = f64::NAN;
            }
        }

        // First close what ended: join, new task, A, B. A person resolves a
        // Stuck task RESOLVE_MIN minutes after it became Stuck.
        resolves.retain(|(id, at)| {
            if *at <= now {
                board.resolved(*id).expect("a Stuck task resolves");
                resolved += 1;
                false
            } else {
                true
            }
        });
        if let Some((j, at)) = join && at <= now {
            join = None;
            let ids: Vec<usize> = board.line(j.agent)[..j.count].to_vec();
            let fail = join_pool.first().copied().unwrap_or(false);
            if !join_pool.is_empty() {
                join_pool.remove(0);
            }
            if fail {
                board.join_failed(j).expect("a ToJoin start fails the join");
                join_failures += 1;
                let last = ids[ids.len() - 1];
                if board.state(last) == State::Stuck {
                    resolves.push((last, now + RESOLVE_MIN));
                }
            } else {
                board.joined(j).expect("a ToJoin start joins");
                joins += 1;
                events.push(Event {
                    minute: now,
                    agent: j.agent,
                    kind: Kind::Join,
                    subject: board.task(ids[0]).title.clone(),
                    ids,
                });
            }
        }
        if prep_end.is_some_and(|at| at <= now) {
            prep_end = None;
            let task = &tasks[next_prep];
            board
                .add(
                    &task.title,
                    task.files.clone(),
                    task.needs.clone(),
                    task.review,
                )
                .expect("a preparation adds a task with lower needs");
            next_prep += 1;
        }
        for (agent, slot) in [(Agent::A, 0usize), (Agent::B, 1)] {
            if let Some(d) = doing[slot] && d.end <= now {
                doing[slot] = None;
                agent_time[slot].working += now - work_from[slot];
                work_from[slot] = f64::NAN;
                match d.kind {
                    WorkKind::Write => {
                        let task = &tasks[d.id];
                        let mut touched = task.files.clone();
                        touched.extend(choices.extra_files[d.id].iter().cloned());
                        board
                            .written(d.id, touched)
                            .expect("a Writing task is written");
                        events.push(Event {
                            minute: now,
                            agent,
                            kind: Kind::Write,
                            ids: vec![d.id],
                            subject: task.title.clone(),
                        });
                    }
                    WorkKind::Review => {
                        board
                            .reviewed(d.id, choices.faults[d.id])
                            .expect("a Reviewing task is reviewed");
                        events.push(Event {
                            minute: now,
                            agent,
                            kind: Kind::Review,
                            ids: vec![d.id],
                            subject: tasks[d.id].title.clone(),
                        });
                    }
                    WorkKind::Fix => {
                        board.fixed(d.id).expect("a Fixing task is fixed");
                    }
                }
            }
        }

        // Sessions that died at this minute: their work went back. The wait
        // and the work that were open end at the death, and the dead spell
        // starts here.
        deaths.retain(|(agent, at)| {
            if *at <= now {
                let slot = agent.index();
                board.dropped(*agent);
                close_seg!(slot, now);
                close_run!(slot, now);
                if doing[slot].is_some() {
                    agent_time[slot].working += now - work_from[slot];
                    work_from[slot] = f64::NAN;
                }
                doing[slot] = None;
                let was_dead = now < dead_until[slot];
                dead_until[slot] = (*at + BACK_MIN).max(dead_until[slot]);
                if !was_dead {
                    dead_from[slot] = now;
                }
                deaths_done += 1;
                false
            } else {
                true
            }
        });

        // Then give orders: A, then B.
        for (agent, slot) in [(Agent::A, 0usize), (Agent::B, 1)] {
            if now < dead_until[slot] || doing[slot].is_some() {
                continue;
            }
            let order = board.next(agent);
            let (id, kind, minutes) = match order {
                Order::Write(id) => (id, WorkKind::Write, tasks[id].write_min),
                Order::Review(id) => (id, WorkKind::Review, tasks[id].review_min),
                Order::Fix(id) => (id, WorkKind::Fix, FIX_MIN),
                Order::Wait => {
                    // The agent waits until the next event: the minutes of
                    // this segment go to the first cause that applies.
                    let prep_left = next_prep < tasks.len() || prep_end.is_some();
                    let (cause, state, detail) = classify(&board, agent, prep_left);
                    close_seg!(slot, now);
                    let new_run = match wait_run[slot] {
                        None => true,
                        Some((_, c)) => c != cause,
                    };
                    if new_run {
                        // The run of another cause ends here: its length,
                        // when it was behind_other, goes to the median.
                        close_run!(slot, now);
                        wait_run[slot] = Some((now, cause));
                        if cause == Cause::BehindOther {
                            waits[slot].begin();
                        }
                    }
                    wait_seg[slot] = Some((now, cause, state, detail));
                    continue;
                }
            };
            // The wait ended here: the agent takes an order.
            close_seg!(slot, now);
            close_run!(slot, now);
            // The rules keep two writes off the same declared file: a task
            // that shares a file with an open task is writable only by the
            // agent that wrote it, and an agent that writes gets no order.
            if let Order::Write(id) = order {
                for other in 0..board.len() {
                    if other != id && board.state(other) == State::Writing {
                        let clash = board.task(other)
                            .files
                            .iter()
                            .any(|f| board.task(id).files.contains(f));
                        assert!(
                            !clash,
                            "two tasks being written share a declared file"
                        );
                    }
                }
            }
            board.start(agent, order).expect("next gives a startable order");
            doing[slot] = Some(Doing {
                id,
                kind,
                end: now + minutes,
            });
            work_from[slot] = now;
        }

        // Then start a join, one at a time.
        if join.is_none() && let Some(j) = board.next_join() {
            join = Some((j, now + JOIN_MIN));
        }

        // Then start preparing a task, one at a time, while fewer than
        // READY_LIMIT are Ready.
        if prep_end.is_none() && next_prep < tasks.len() {
            let ready = (0..board.len())
                .filter(|id| board.state(*id) == State::Ready)
                .count();
            if ready < READY_LIMIT {
                prep_end = Some(now + PREP_MIN);
            }
        }
    }

    Run {
        board,
        events,
        minutes: now,
        joins,
        join_failures,
        deaths: deaths_done,
        resolved,
        agent_time,
        waits,
        behind_other_segments,
    }
}

/// The cause of the wait of `agent`, which is alive and takes no order, and
/// for behind_other the state group of the open task it waits for, the
/// waiting task and its holders. `prep_left`: a task is still to be
/// prepared or is being prepared now. The rules of the board are only read
/// here, to measure, never changed.
fn classify(
    board: &Board,
    agent: Agent,
    prep_left: bool,
) -> (Cause, Option<WaitState>, Option<(usize, Vec<usize>)>) {
    let ready = (0..board.len()).filter(|t| board.state(*t) == State::Ready).count();
    if ready == 0 {
        return if prep_left {
            (Cause::NoReady, None, None)
        } else {
            (Cause::TheEnd, None, None)
        };
    }
    // behind_other: a Ready task this agent could write if it were not tied
    // to an open task written by the other agent. The task it waits for is
    // the open task of the other with the lowest id; the waiting task is the
    // lowest-id Ready task held by open tasks of the other agent, and its
    // holders are those open tasks.
    let mut waited_for: Option<usize> = None;
    let mut waiting: Option<(usize, Vec<usize>)> = None;
    for t in 0..board.len() {
        if board.state(t) != State::Ready || blocked(board, t) {
            continue;
        }
        let holders: Vec<usize> = tied(board, t)
            .into_iter()
            .filter(|u| board.state(*u).is_open() && board.writer(*u) == Some(agent.other()))
            .collect();
        if holders.is_empty() {
            continue;
        }
        if waiting.as_ref().is_none_or(|(w, _)| t < *w) {
            waiting = Some((t, holders.clone()));
        }
        for u in holders {
            waited_for = Some(waited_for.map_or(u, |w: usize| w.min(u)));
        }
    }
    if let Some(u) = waited_for {
        let detail = waiting.expect("a behind_other wait names its task");
        return (Cause::BehindOther, Some(WaitState::of(board.state(u))), Some(detail));
    }
    // A Ready task is left and none is behind_other: an older Ready or
    // Stuck task, or a need, holds it back.
    (Cause::InOrder, None, None)
}

/// True when a Ready task must wait: something it needs is Ready or Stuck,
/// or an older task that is Ready or Stuck shares a file with it. The same
/// rule the board applies, read here to measure, never changed.
fn blocked(board: &Board, id: usize) -> bool {
    let task = board.task(id);
    if task
        .needs
        .iter()
        .any(|n| matches!(board.state(*n), State::Ready | State::Stuck))
    {
        return true;
    }
    (0..id).any(|u| {
        matches!(board.state(u), State::Ready | State::Stuck)
            && board
                .task(u)
                .files
                .iter()
                .any(|f| task.files.contains(f))
    })
}

/// The tasks tied to `id`: they share a file or one needs the other. The
/// same rule the board applies, read here to measure, never changed.
fn tied(board: &Board, id: usize) -> Vec<usize> {
    (0..board.len())
        .filter(|u| {
            *u != id
                && (board.task(*u)
                    .files
                    .iter()
                    .any(|f| board.task(id).files.contains(f))
                    || board.task(id).needs.contains(u)
                    || board.task(*u).needs.contains(&id))
        })
        .collect()
}