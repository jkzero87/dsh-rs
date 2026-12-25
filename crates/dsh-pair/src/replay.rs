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

        // Sessions that died at this minute: their work went back.
        deaths.retain(|(agent, at)| {
            if *at <= now {
                let slot = agent.index();
                board.dropped(*agent);
                doing[slot] = None;
                dead_until[slot] = (*at + BACK_MIN).max(dead_until[slot]);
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
                Order::Wait => continue,
            };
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
    }
}