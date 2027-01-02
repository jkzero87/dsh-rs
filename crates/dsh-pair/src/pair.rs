//! The loop that ties the Board and the hands: one thread for A, one for B
//! and one that joins, under one Mutex and one Condvar. No sleeping and no
//! polling: every change wakes the others.
//!
//! An agent thread takes [`Board::next`] under the lock, starts the order,
//! copies what the step needs and releases the lock; no git, no worker and
//! no check ever runs under the lock. A write or a fix updates the line
//! first, calls the worker, counts the work, pushes the entry, sets the tip
//! to the new head and tells the board written or fixed. A review shows the
//! writer's commits at the tip its caller counted and hides always. When the
//! worker fails, leaves uncommitted files, or a write leaves no commit, the
//! copy is reset to the commit the step started from and the task is dropped;
//! a fix that answers and leaves no commit leaves the piece to its join
//! again, and the checks decide. The second time for the same task, the run
//! stops. When update gives on_top false, the run stops: it needs a person.
//!
//! An early write: when [`Worker::writes_early`] is true, a free agent may
//! start for real a Ready piece whose needs are done or are being written
//! by the other agent, and also on top of the early work the other agent
//! kept while it waits for its base; the agent that begins the piece keeps
//! it and the piece is never cut. When its worker ends, the agent waits on
//! the condvar until every piece the piece is built on is Joined or closed.
//! No two waits can hold each other: the base of a piece is fixed when it
//! starts — the piece the other agent was writing then, and the entries of
//! its line then — and every piece of a base was started before the piece
//! itself, since the other agent's writing and its line were there before
//! the start. A piece that is begun on top of a waiting piece still waits
//! only for pieces that were started before it: the piece the other agent
//! waits on is Writing with it then, so it is in the base, and it was
//! started before the start on top of the wait. A piece of a base that
//! fails is written again at once by the agent that is free, and that write
//! waits for no early write: it is a normal write of a Ready piece, so the
//! waits still follow the order in which pieces were started. A wait ends
//! when its piece is Joined or closed, and joins run the whole time: the
//! waiting thread holds no lock, and the join thread waits for no agent's
//! wait but the busy rules, which follow the same start order. So the waits
//! follow the order in which pieces were started: a piece waits only for
//! earlier pieces, never for a later one, and no cycle of waits forms. The
//! stop of the run ends every wait.
//!
//! The join thread takes the parts of [`join_parts`] — the longest start of
//! every line whose agent is not busy, the lower first id first — and turns
//! their entries into commits (count, open, tip). A join that could start
//! now waits while both agents have work ([`Board::join_waits`]); a line
//! whose agent is busy is left out and the other line joins alone, and when
//! no line has a start the two parts that prove each other join only when
//! neither agent is busy. Done joins the
//! tasks and takes their entries off the line; Conflict or Red fail the join
//! and the files or the tail become the report for the fix of the last task
//! of that join — unless the join is a group with more than one line entry
//! and a shorter start of a single line exists, when the tasks of the group
//! are tried in smaller joins, one line at a time, from the shortest valid
//! start; Blocked stops the run. A join of one part that ends Red, when its
//! agent writes another piece now or its line has more entries than the join
//! took, holds its count instead of failing: the join thread waits while the
//! agent writes and its next join carries no more entries, and the longer
//! join or the same join then runs.
//!
//! A write or a fix updates the line and a join replays it, so the two never
//! run on the same line at once: an agent marks itself busy when it takes a
//! write or a fix order and waits for the joins of its line to finish and
//! leave the line; the join thread waits for the agent to be idle before it
//! takes a join. An update never replays a commit that main already took.
//!
//! Stop means: no new orders, let running work end, and return with the
//! reason. The run also ends when nothing runs and nothing can start: every
//! task Joined, or no order and no join is left; a Stuck piece ends the run
//! only when nothing else can start.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::hands::{Check, Hands, Joined, Kept, Part, Start};
use crate::{Agent, Board, Join, Order, State, Task};

/// What the model behind a pair does. The three calls block: the loop runs
/// them with the lock released. The Ok value of a write or a fix is the
/// agent's answer text for that step, empty when there is none.
pub trait Worker: Sync {
    /// Writes the task in the agent's copy. `ahead` is what the other agent
    /// kept of its work ahead on this piece — its commits are fetched into
    /// the copy, nothing applied — None when there was none.
    fn write(&self, agent: Agent, copy: &Path, task: &Task, ahead: Option<&Kept>)
        -> Result<String, String>;

    /// Writes the task early: the agent begins the piece on top of the
    /// unfinished work of the other agent. `base` are the pieces the piece
    /// is built on, in the order the plan gives them. The default body is
    /// the write with nothing ahead: a worker that does not write early
    /// keeps the work ahead as it is.
    fn write_early(&self, agent: Agent, copy: &Path, task: &Task, _base: &[usize]) -> Result<String, String> {
        self.write(agent, copy, task, None)
    }

    /// Reviews the diff of the task in the agent's copy. None is clean;
    /// Some(report) has faults, and the report is kept for the fix.
    fn review(
        &self,
        agent: Agent,
        copy: &Path,
        task: &Task,
        diff: &str,
    ) -> Result<Option<String>, String>;

    /// Fixes the task in the agent's copy, from the report a review or a
    /// join left.
    fn fix(&self, agent: Agent, copy: &Path, task: &Task, report: &str) -> Result<String, String>;

    /// True when the agent can work ahead on the piece the other agent is
    /// writing while it has no order of its own.
    fn works_ahead(&self) -> bool {
        false
    }

    /// Works ahead on `task`, the piece the other agent is writing, in the
    /// agent's own copy, while this agent waits. `stop` is set as soon as
    /// the wait ends: this agent gets an order, the run ends or stops, or
    /// the other agent is no longer writing that piece. Return soon after
    /// `stop` is set. Some(text) is what was done ahead; None is nothing.
    fn ahead(&self, _agent: Agent, _copy: &Path, _task: &Task, _stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// True when the agent that begins a piece keeps it: a free agent may
    /// start for real a Ready piece that shares files with the open work of
    /// the other agent, when all its needs are done or are being written by
    /// the other; the piece is then Writing with this writer, as any write,
    /// and it is never cut. False by default: the work ahead stays as it is.
    fn writes_early(&self) -> bool {
        false
    }

    /// Settles an early write that could not land clean: the copy is on its
    /// updated main — the line of the agent on top of what main has now,
    /// without the early commits — and the early commits are reachable
    /// under `refs/early/<id>`. `conflict` are the files the cherry-pick
    /// named when it conflicted, empty when a piece the piece was built on
    /// ended Stuck. What the worker commits here is the piece. The default
    /// body returns Err, and an Err follows the way of a failed write: the
    /// piece is tried again, as a normal write.
    fn settle(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _kept: &Kept,
        _conflict: &[String],
    ) -> Result<String, String> {
        Err("the worker cannot settle an early write".to_string())
    }
}

/// What a step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Write,
    Review,
    Fix,
    Join,
}

impl What {
    /// The word of the step, for an event line.
    pub fn word(self) -> &'static str {
        match self {
            What::Write => "write",
            What::Review => "review",
            What::Fix => "fix",
            What::Join => "join",
        }
    }
}

/// One short line of the run: agent, what, id, title, and whether the step
/// started or ended. A join carries the first task of the join.
#[derive(Debug, Clone)]
pub struct Event {
    /// The agent of the step, or the agent whose line joins.
    pub agent: Agent,
    /// What the step is.
    pub what: What,
    /// True when the step started, false when it ended.
    pub started: bool,
    /// True when the step is an early write: the agent began the piece on
    /// top of the unfinished work of the other one. False in every other
    /// event.
    pub early: bool,
    /// The task the step is about.
    pub id: usize,
    /// The title of that task.
    pub title: String,
    /// The tasks that a join has just put in main; empty in every other
    /// event.
    pub joined: Vec<usize>,
}

/// How one call of [`Worker::ahead`] ended.
#[derive(Debug, Clone)]
pub enum AheadEnd {
    /// The call returned Some(text) before stop was set.
    Ready(Option<String>),
    /// Stop was set before the call returned; Some(text) keeps its text,
    /// because a half-done thing can still be useful.
    Cut(Option<String>),
    /// The call returned None before stop was set.
    Nothing,
    /// The call returned Err.
    Failed(String),
}

/// One call of [`Worker::ahead`]: the agent, the id of the piece it worked
/// ahead on, the seconds it took, how it ended, and what the hands saved
/// of the work.
#[derive(Debug, Clone)]
pub struct AheadRecord {
    /// The agent that worked ahead.
    pub agent: Agent,
    /// The id of the piece it worked ahead on.
    pub id: usize,
    /// The seconds the call took.
    pub seconds: f64,
    /// How the call ended.
    pub end: AheadEnd,
    /// What [`Hands::keep`] saved under `refs/ahead/<id>`; None when the
    /// work ahead changed nothing, or peek or keep failed.
    pub kept: Option<Kept>,
    /// True when the piece was being written by the other agent when the
    /// work ahead started: the work was done at the same time, never handed
    /// over. False when nobody had started the piece.
    pub same: bool,
}

/// How an early write landed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Land {
    /// The cherry-pick of the early commits was clean: the piece went to
    /// its join as any piece, and the checks decide.
    Clean,
    /// The cherry-pick conflicted, or a piece it was built on ended Stuck:
    /// [`Worker::settle`] committed there, and its commit is the piece.
    Settled,
    /// Settle returned Err: the piece was tried again, as a normal write.
    Retried,
}

/// One early write: the agent that began the piece, the id of the piece,
/// the seconds of its write, the seconds of its wait for the base, and how
/// it landed.
#[derive(Debug, Clone)]
pub struct EarlyRecord {
    /// The agent that began the piece.
    pub agent: Agent,
    /// The id of the piece it began.
    pub id: usize,
    /// The seconds of its write step.
    pub write_seconds: f64,
    /// The seconds it waited for the pieces it was built on.
    pub wait_seconds: f64,
    /// How it landed.
    pub land: Land,
}

/// What the run ends with: the board, how many joins, reviews and fixes
/// ran, the time of each agent, what each check ended with, and the reason
/// when the run stopped.
#[derive(Debug)]
pub struct Summary {
    /// The board as the run left it.
    pub board: Board,
    /// Joins that ran to Done.
    pub joins: usize,
    /// Reviews that ran, clean or with faults.
    pub reviews: usize,
    /// Fixes that ran.
    pub fixes: usize,
    /// The minutes of each agent: index 0 for A, index 1 for B. None for an
    /// agent with no step of any kind; both None when the run emitted no
    /// event.
    pub times: [Option<AgentTime>; 2],
    /// The time of each piece, one per task in order: the agent that wrote
    /// the task and the seconds of its write, review and fix steps. None
    /// for a task that never started.
    pub pieces: Vec<Option<PieceTime>>,
    /// One record for each call of [`Worker::ahead`], in the order the calls
    /// ended. Empty when no agent works ahead.
    pub ahead: Vec<AheadRecord>,
    /// One record for each early write, in the order the early writes
    /// landed. Empty when no agent writes early.
    pub early: Vec<EarlyRecord>,
    /// The id and the word of the answer for each piece that was written
    /// after a work ahead on it and whose answer ends with an `AHEAD:`
    /// line: the word after it — "all", "part" or "nothing" — in piece
    /// order. A piece whose answer says no such line is not here.
    pub ahead_used: Vec<(usize, String)>,
    /// What each check of the run ended with, in the order pair::run got
    /// them: the state of its last run in a join — passed or failed — or,
    /// when no join ever ran it, not needed. A check that passed at the
    /// end after failing before carries its count of failures.
    pub checks: Vec<CheckEnd>,
    /// The id and title of each piece that ends Stuck, in board order.
    pub set_aside: Vec<(usize, String)>,
    /// The id and the answer of each piece that ended with nothing to
    /// change, in board order: the whole answer as one line, cut as the
    /// answer rules cut it, None when the answer has no non-empty line.
    pub no_change: Vec<(usize, Option<String>)>,
    /// The reason when the run stopped; None when it ran to its end.
    pub stopped: Option<String>,
}

/// What one check of a run ended with: the state of its last run in a
/// join — it passed or it failed — or, when no join ever ran it — a check
/// with paths the change never needed — it is not needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckEnd {
    /// It never ran in any join.
    NotNeeded,
    /// Its last run passed and it never failed.
    Passed,
    /// Its last run passed and it failed before: the count of its failures
    /// before that run.
    PassedAfterFail(usize),
    /// Its last run failed.
    Failed,
}

/// The minutes one agent spent in the run: working in write, review and fix
/// steps, and waiting for the rest of the span.
#[derive(Debug, Clone, Copy)]
pub struct AgentTime {
    /// Minutes in write, review and fix steps.
    pub work: f64,
    /// Minutes waiting: the span of the run minus the work.
    pub waited: f64,
}

/// The time of one piece: the agent that wrote it, and the seconds of its
/// write, review and fix steps, from the start to the end of each one. A
/// join and a build never count.
#[derive(Debug, Clone, Copy)]
pub struct PieceTime {
    /// The agent that wrote the task.
    pub agent: Agent,
    /// The seconds of its write, review and fix steps.
    pub seconds: f64,
}

/// The state the three threads share, under one Mutex.
struct Shared {
    board: Board,
    /// Per agent: the tip of its line and its line entries, (id, commits).
    tips: [Option<String>; 2],
    entries: [Vec<(usize, usize)>; 2],
    /// Per agent: how many joins of its line run now.
    joins_running: [usize; 2],
    /// Per agent: true while its thread is in a write or a fix step.
    busy: [bool; 2],
    /// Per agent: true from the start to the end of a Write step; unlike
    /// `busy`, it is not lifted when the update leaves the line on top.
    writing: [bool; 2],
    /// Per agent: true while its thread waits in step 3 of an early write,
    /// for the pieces the piece is built on. An agent in this wait needs the
    /// joins to run to make progress, so the join thread does not hold a
    /// join on `join_waits` while any agent is here.
    early_waiting: [bool; 2],
    /// Per agent: the tip its early work kept, under `refs/early/<id>` in
    /// its copy, while it waits for its base in an early write; None
    /// otherwise. A free agent may begin a piece on top of it.
    early_tip: [Option<String>; 2],
    /// Per agent: the base of the early write it has now — the pieces the
    /// piece is built on — empty when no early write runs. A piece of a
    /// base that fails is written again at once by the agent that is free.
    early_base: [Vec<usize>; 2],
    /// Per agent: the count of a single-part join that ended Red while the
    /// agent was writing another piece or its line had more entries; 0 when
    /// no count is held.
    held: [usize; 2],
    /// Per agent: the ids of the pieces it has worked ahead on already.
    /// Working ahead happens once per piece.
    ahead_done: [Vec<usize>; 2],
    /// Per agent: the piece it is working ahead on now, None when no work
    /// ahead runs. The writer of a piece waits on the condvar while the
    /// other agent works ahead on that piece.
    ahead_now: [Option<usize>; 2],
    /// Per agent: the pieces whose work ahead ended — the id and what keep
    /// saved, None when it failed or kept nothing. The writer of a piece
    /// reads its entry when the work ahead on it has ended.
    ahead_kept: [Vec<(usize, Option<Kept>)>; 2],
    /// Per task: how many times its worker failed.
    fails: Vec<usize>,
    /// The pieces closed with nothing to change: (id, the answer as one
    /// line), pushed as each piece closes. run() sorts it into board order.
    no_change: Vec<(usize, Option<String>)>,
    /// The id and the word of the answer for each piece written after a
    /// work ahead on it whose answer ends with an `AHEAD:` line: pushed as
    /// each such write ends.
    ahead_used: Vec<(usize, String)>,
    /// Per task: the report a fix starts from, left by a review or a join.
    reports: Vec<Option<String>>,
    /// How many threads are in a step now.
    running: usize,
    /// Why the run stopped.
    stop: Option<String>,
    joins: usize,
    reviews: usize,
    fixes: usize,
    /// Per check, in the order pair::run got them: how many joins ran it,
    /// how many of those runs it failed, and the result of its last run —
    /// None when no join ran it.
    check_runs: Vec<usize>,
    check_fails: Vec<usize>,
    check_last: Vec<Option<bool>>,
}

impl Shared {
    fn new(board: Board, checks: usize) -> Shared {
        let n = board.len();
        Shared {
            board,
            tips: [None, None],
            entries: [Vec::new(), Vec::new()],
            joins_running: [0, 0],
            busy: [false, false],
            writing: [false, false],
            early_waiting: [false, false],
            early_tip: [None, None],
            early_base: [Vec::new(), Vec::new()],
            held: [0, 0],
            ahead_done: [Vec::new(), Vec::new()],
            ahead_now: [None, None],
            ahead_kept: [Vec::new(), Vec::new()],
            fails: vec![0; n],
            no_change: Vec::new(),
            ahead_used: Vec::new(),
            reports: vec![None; n],
            running: 0,
            stop: None,
            joins: 0,
            reviews: 0,
            fixes: 0,
            check_runs: vec![0; checks],
            check_fails: vec![0; checks],
            check_last: vec![None; checks],
        }
    }

    /// How many commits the line of `agent` holds now.
    fn open_commits(&self, agent: Agent) -> usize {
        self.entries[agent.index()].iter().map(|(_, c)| *c).sum()
    }

    /// True when the run is over: nothing runs and nothing can start — every
    /// task Joined or closed with nothing to change, or no order is left and
    /// no join. A Stuck piece ends the run only when nothing else can start.
    fn over(&self) -> bool {
        if self.running > 0 {
            return false;
        }
        if (0..self.board.len())
            .all(|t| matches!(self.board.state(t), State::Joined | State::NoChange))
        {
            return true;
        }
        self.board.next(Agent::A) == Order::Wait
            && self.board.next(Agent::B) == Order::Wait
            && self.board.next_joins().is_none()
    }
}

/// What an agent thread copies under the lock to run a step.
enum Step {
    Write {
        id: usize,
        task: Task,
    },
    Fix {
        id: usize,
        task: Task,
        report: String,
    },
    Review {
        id: usize,
        task: Task,
        /// The writer's tip and the commits the review shows.
        tip: String,
        back: usize,
        commits: usize,
        /// The tip the reviewer's copy started from, for a reset.
        own_tip: Option<String>,
    },
    /// Work ahead on the piece the other agent is writing. Not a step: it
    /// counts in nothing and never holds a join. `same` is when the piece
    /// was being written by the other agent when the work ahead started;
    /// false when nobody had started it.
    Ahead {
        id: usize,
        task: Task,
        same: bool,
    },
    /// An early write: the agent began a Ready piece for real and keeps it.
    /// `base` is what the piece is built on — the piece the other agent was
    /// writing and the entries of its line that were not joined yet, when
    /// the early write started. `from` is the tip the early work of the
    /// other agent kept, when the other agent waits for its base: the piece
    /// is begun on top of it; None otherwise.
    Early {
        id: usize,
        task: Task,
        base: Vec<usize>,
        from: Option<String>,
    },
}

/// What a write or a fix ended with.
enum Outcome {
    /// The worker committed, or a fix answered and left nothing to change:
    /// the new tip and what the commits touched — no files and head at the
    /// start commit for a fix with no commit. `answer` is the whole answer
    /// of the worker.
    Ok {
        commits: usize,
        files: Vec<String>,
        head: String,
        answer: String,
    },
    /// A write that ended well with a clean copy and no commit: the piece
    /// has nothing to change. Carries the whole answer of the worker.
    NoCommit(String),
    /// The worker failed, or either left uncommitted files: the copy was
    /// reset to the commit the step started from.
    Bad(String),
    /// The hands broke in a way a retry cannot fix: the run stops.
    Fatal(String),
}

/// What an early write ended with, and the seconds of its write and of its
/// wait for the base. The landing of the record rides in [`Land`].
type EarlyWriteResult = (EarlyOutcome, f64, f64);

/// What an early write ended with.
enum EarlyOutcome {
    /// The piece is written: the new tip and what the commits touched. An
    /// early write has no delivery, so it carries no answer.
    Ok {
        commits: usize,
        files: Vec<String>,
        head: String,
        land: Land,
    },
    /// The worker committed nothing: as any write, nothing to change.
    NoCommit(String),
    /// The worker failed, or either left uncommitted files: the copy was
    /// reset to the commit the step started from.
    Bad(String),
    /// Settle returned Err: the piece is tried again, as a normal write.
    Retried(String),
    /// The hands broke in a way a retry cannot fix: the run stops.
    Fatal(String),
    /// The run stopped while the agent waited for the base: the step ends
    /// without landing.
    Stopped,
}

/// The name of an agent, in a reason or an event line.
fn word(agent: Agent) -> &'static str {
    match agent {
        Agent::A => "A",
        Agent::B => "B",
    }
}

/// The Instant recorder of a run: the span of the run, the work minutes of
/// each agent and the time of each piece, read off the events the three
/// threads emit. The span runs from the first started event to the last
/// event seen; an agent's work is the time in its write, review and fix
/// steps, and its wait is the rest of the span. A piece is the task an agent
/// wrote: its time is the sum of the write, review and fix steps of that
/// task, and its agent is the one that wrote it. A join is never work and
/// never counts in a piece.
struct Timer {
    /// The Instant of the first started event, whatever it is.
    start: Option<Instant>,
    /// The Instant of the last event seen, whatever it is.
    end: Option<Instant>,
    /// Per agent: the seconds of its write, review and fix steps.
    work: [f64; 2],
    /// Per agent: true when at least one event of that agent was seen.
    seen: [bool; 2],
    /// Per agent: the step running now — what, id and start Instant — for
    /// the write, review and fix events; a join leaves it alone.
    current: [Option<(What, usize, Instant)>; 2],
    /// Per task, in board order: the agent that wrote it and the seconds of
    /// its write, review and fix steps so far.
    pieces: Vec<PieceAcc>,
}

/// The accumulation of one piece while the run goes: the agent that wrote
/// the task, the seconds of its steps so far, and the Instant of the step
/// of the task running now. Steps of one task never run at once.
#[derive(Default, Clone)]
struct PieceAcc {
    /// The agent of the task's write step, the last one seen.
    agent: Option<Agent>,
    /// The seconds of its write, review and fix steps so far.
    seconds: f64,
    /// The Instant of the step of the task running now, if any.
    current: Option<Instant>,
}

impl Timer {
    /// A recorder for a board of `tasks` tasks.
    fn new(tasks: usize) -> Timer {
        Timer {
            start: None,
            end: None,
            work: [0.0, 0.0],
            seen: [false, false],
            current: [None, None],
            pieces: vec![PieceAcc::default(); tasks],
        }
    }

    /// Notes one event: the span, the agent's seen flag, the work of a
    /// write, review or fix step at its end, and the piece of the task.
    fn note(&mut self, event: &Event) {
        let now = Instant::now();
        let idx = event.agent.index();
        self.seen[idx] = true;
        self.end = Some(now);
        let counts = !matches!(event.what, What::Join);
        if event.started {
            if self.start.is_none() {
                self.start = Some(now);
            }
            if counts {
                self.current[idx] = Some((event.what, event.id, now));
                if let Some(piece) = self.pieces.get_mut(event.id) {
                    if piece.current.is_none() {
                        piece.current = Some(now);
                    }
                    if matches!(event.what, What::Write) {
                        piece.agent = Some(event.agent);
                    }
                }
            }
        } else if counts {
            if let Some((what, id, start)) = self.current[idx]
                && what == event.what
                && id == event.id
            {
                self.work[idx] += now.duration_since(start).as_secs_f64();
                self.current[idx] = None;
            }
            if let Some(piece) = self.pieces.get_mut(event.id)
                && let Some(start) = piece.current
            {
                piece.seconds += now.duration_since(start).as_secs_f64();
                piece.current = None;
            }
        }
    }

    /// The minutes of each agent: the span in minutes, the work of the agent
    /// in minutes, and the wait as the rest. None for an agent no event ever
    /// named.
    fn finish(&self) -> [Option<AgentTime>; 2] {
        let span = match (self.start, self.end) {
            (Some(start), Some(end)) => end.duration_since(start).as_secs_f64() / 60.0,
            _ => 0.0,
        };
        let mut times = [None, None];
        for idx in 0..2 {
            if self.seen[idx] {
                let work = self.work[idx] / 60.0;
                times[idx] = Some(AgentTime {
                    work,
                    waited: span - work,
                });
            }
        }
        times
    }

    /// The time of each piece, one per task in order: the writer of the task
    /// and the seconds of its write, review and fix steps. None for a task
    /// no step ever named — a task that never started.
    fn pieces(&self) -> Vec<Option<PieceTime>> {
        self.pieces
            .iter()
            .map(|piece| match piece.agent {
                Some(agent) => Some(PieceTime {
                    agent,
                    seconds: piece.seconds,
                }),
                None => None,
            })
            .collect()
    }
}

/// Runs the pair: one thread for A, one for B and one that joins, tied by
/// one Mutex and one Condvar.
pub fn run(
    hands: &Hands,
    board: Board,
    worker: &dyn Worker,
    checks: &[Check],
    limit: Duration,
    on_event: impl Fn(&Event) + Sync,
) -> Result<Summary, String> {
    let n = board.len();
    let lock = Mutex::new(Shared::new(board, checks.len()));
    let cv = Condvar::new();
    // The on_event of the three threads, wrapped with the Instant recorder:
    // it notes the event, then the caller sees it as before.
    let timer = Arc::new(Mutex::new(Timer::new(n)));
    let record = {
        let timer = Arc::clone(&timer);
        move |event: &Event| {
            timer.lock().unwrap().note(event);
            on_event(event);
        }
    };
    // The records of the work-ahead calls, one per call, in the order the
    // calls ended.
    let ahead = Mutex::new(Vec::new());
    // The records of the early writes, one per early write, in the order
    // the early writes landed.
    let early = Mutex::new(Vec::new());
    thread::scope(|s| {
        s.spawn(|| agent_thread(Agent::A, hands, worker, &lock, &cv, &record, &ahead, &early));
        s.spawn(|| agent_thread(Agent::B, hands, worker, &lock, &cv, &record, &ahead, &early));
        s.spawn(|| join_thread(hands, checks, limit, &lock, &cv, &record));
    });
    let (times, pieces) = {
        let timer = timer.lock().unwrap();
        (timer.finish(), timer.pieces())
    };
    let ahead = ahead.into_inner().expect("no thread is left to push a record");
    let early = early.into_inner().expect("no thread is left to push a record");
    // The scope joined all threads: the lock is free and no thread holds it.
    let Shared {
        board,
        joins,
        reviews,
        fixes,
        stop,
        check_fails,
        check_last,
        mut no_change,
        ahead_used,
        ..
    } = lock.into_inner().expect("no thread is left to hold the lock");
    // The pieces closed with nothing to change, in board order.
    no_change.sort_by_key(|(id, _)| *id);
    // What each check ended with: the state of its last run in a join —
    // passed or failed; a check that never ran in any join is not needed.
    // A check that passed at the end after failing before carries its
    // count of failures: they all ran before its last run, which passed.
    let checks = (0..check_last.len())
        .map(|i| match check_last[i] {
            None => CheckEnd::NotNeeded,
            Some(false) => CheckEnd::Failed,
            Some(true) if check_fails[i] > 0 => CheckEnd::PassedAfterFail(check_fails[i]),
            Some(true) => CheckEnd::Passed,
        })
        .collect();
    // The pieces that end Stuck, in board order.
    let set_aside = (0..board.len())
        .filter(|&t| board.state(t) == State::Stuck)
        .map(|t| (t, board.task(t).title.clone()))
        .collect();
    Ok(Summary {
        board,
        joins,
        reviews,
        fixes,
        times,
        pieces,
        ahead,
        early,
        ahead_used,
        checks,
        set_aside,
        no_change,
        stopped: stop,
    })
}

/// True when `agent` is A and the write it would take is B's first: B's
/// next order is that same `Order::Write`, so A waits and B takes it. A
/// busy B gives `Wait`, never that same Write, and then A takes the task
/// as today. Used in the match on the order and in its wait condition.
fn yields_write(agent: Agent, st: &Shared) -> bool {
    agent == Agent::A
        && matches!(st.board.next(agent), Order::Write(id) if st.board.next(Agent::B) == Order::Write(id))
}

/// True when the join thread waits for `agent`: a count is held for it, it
/// is still writing, and its next join — a join of one part — carries no
/// more entries than the held count. The wait ends when the line grows
/// past the held count or the writing ends.
fn held_wait(agent: Agent, st: &Shared) -> bool {
    st.writing[agent.index()]
        && st.held[agent.index()] != 0
        && join_parts(st)
            .map(|ps| {
                ps.len() == 1 && ps[0].agent == agent && ps[0].count <= st.held[agent.index()]
            })
            .unwrap_or(false)
}

/// True when the join thread should hold a join: the board says the join
/// waits while both agents have work, and no agent sits in the base wait of
/// an early write. An agent in that wait (step 3) needs the joins to run to
/// make progress, so the hold is lifted while any agent is there.
fn join_waits_shared(st: &Shared) -> bool {
    st.board.join_waits() && !st.early_waiting[0] && !st.early_waiting[1]
}

/// The piece this agent works ahead on now, with whether the piece was
/// being written by the other agent when the work ahead started (`same`),
/// when this agent can work ahead and has no order of its own; None
/// otherwise. In this order: the first piece in board order that nobody
/// has started, that this agent cannot take now — every Ready piece is one,
/// since `next` gave this agent Wait — and whose needs are all done or
/// being written by the other agent; when there is none, the piece the
/// other agent is writing. Once per piece: the ids worked ahead on already
/// are in `ahead_done`.
fn ahead_piece(st: &Shared, agent: Agent, worker: &dyn Worker) -> Option<(usize, bool)> {
    if !worker.works_ahead() || st.board.next(agent) != Order::Wait {
        return None;
    }
    let other = agent.other();
    // While a piece of the base of the other agent's early write is Ready,
    // begin nothing: that piece has nobody to write it but this agent, and
    // the retry of it comes first.
    if st
        .early_base[other.index()]
        .iter()
        .any(|&t| st.board.state(t) == State::Ready)
    {
        return None;
    }
    // Start when the other agent is writing and no longer busy: busy is
    // lifted when the update of its line has ended, and before that its
    // copy can be in the middle of a rebase. Also when the other agent
    // waits for its base with its early work kept (early_tip): the piece
    // is begun on top of what it kept — only in form a, only when the
    // worker writes early, and never the piece the other agent writes.
    let writing = st.writing[other.index()] && !st.busy[other.index()];
    let waiting = st.early_waiting[other.index()] && st.early_tip[other.index()].is_some();
    if !writing && !waiting {
        return None;
    }
    if waiting && !worker.writes_early() {
        return None;
    }
    // A need is done when the piece is closed, or the other agent is
    // writing it now.
    let need_done = |n: &usize| {
        matches!(st.board.state(*n), State::Joined | State::NoChange)
            || (st.board.state(*n) == State::Writing && st.board.writer(*n) == Some(other))
    };
    // a) A piece nobody has started whose needs are all done or being
    // written by the other agent.
    if let Some(t) = (0..st.board.len()).find(|&t| {
        st.board.state(t) == State::Ready
            && !st.ahead_done[agent.index()].contains(&t)
            && st.board.task(t).needs.iter().all(|n| need_done(n))
    }) {
        return Some((t, false));
    }
    // b) When there is none, the piece the other agent is writing — never
    // while it waits for its base.
    if !writing {
        return None;
    }
    (0..st.board.len())
        .find(|&t| {
            st.board.state(t) == State::Writing
                && st.board.writer(t) == Some(other)
                && !st.ahead_done[agent.index()].contains(&t)
        })
        .map(|t| (t, true))
}

/// The piece `agent` writes again now: the lowest Ready piece that is in
/// the base of the early write `other` has now, when `other` has no entry
/// on its line yet and `next` gives `agent` Wait. None otherwise. While
/// `entries[other]` is not empty, what that piece needs is not joined yet:
/// wait for it. A piece of a base that fails is written again at once by
/// the agent that is free, and this write waits for no early write.
fn retry_piece(st: &Shared, agent: Agent) -> Option<usize> {
    if st.board.next(agent) != Order::Wait {
        return None;
    }
    let other = agent.other();
    if !st.entries[other.index()].is_empty() {
        return None;
    }
    (0..st.board.len()).find(|&t| {
        st.board.state(t) == State::Ready && st.early_base[other.index()].contains(&t)
    })
}

/// True when the work-ahead wait on piece `id` ends. `same` is when the
/// piece was being written by the other agent when the work ahead started.
/// The wait ends when this agent gets an order, the run is over or stopped,
/// or — for a piece nobody had started — somebody starts that piece: the
/// other agent ending its own piece does not end it. For a piece the other
/// agent was writing, it also ends when the other agent no longer writes
/// that piece.
fn stop_ahead(st: &Shared, agent: Agent, other: Agent, id: usize, same: bool) -> bool {
    if st.stop.is_some() || st.over() || st.board.next(agent) != Order::Wait {
        return true;
    }
    match st.board.state(id) {
        // Nobody had started it: it ends when somebody starts it.
        State::Ready => st.board.writer(id).is_some(),
        // Being written: with `same`, when the other agent no longer writes
        // it; without, the piece was started by somebody else.
        State::Writing => !same || st.board.writer(id) != Some(other),
        _ => true,
    }
}

/// True while a piece of the base is still open: the wait ends when ALL are closed.
fn base_open(states: &[State]) -> bool {
    states.iter().any(|s| !matches!(s, State::Joined | State::NoChange | State::Stuck))
}

/// One agent thread: orders from the board, work from the worker.
fn agent_thread<E>(
    agent: Agent,
    hands: &Hands,
    worker: &dyn Worker,
    lock: &Mutex<Shared>,
    cv: &Condvar,
    on_event: &E,
    ahead: &Mutex<Vec<AheadRecord>>,
    early: &Mutex<Vec<EarlyRecord>>,
) where
    E: Fn(&Event) + Sync,
{
    loop {
        // Under the lock: check the stop, take the order, start it and copy
        // what the step needs. The lock is released before any git, worker
        // or check runs.
        let step = {
            let mut st = lock.lock().unwrap();
            loop {
                if st.stop.is_some() || st.over() {
                    return;
                }
                match st.board.next(agent) {
                    Order::Wait => {
                        // A piece of the base of the other agent's early
                        // write failed: write it again at once, as a normal
                        // write. This write waits for no early write.
                        if let Some(id) = retry_piece(&st, agent) {
                            st.board
                                .start_early(agent, id)
                                .expect("retry_piece chose a Ready piece");
                            st.running += 1;
                            st.busy[agent.index()] = true;
                            st.writing[agent.index()] = true;
                            cv.notify_all();
                            break Step::Write {
                                id,
                                task: st.board.task(id).clone(),
                            };
                        }
                        // This agent can work ahead on the next piece — a
                        // piece nobody has started that it cannot take now,
                        // or, when there is none, the piece the other agent
                        // is writing: take it and work ahead, once per piece.
                        if let Some((id, same)) = ahead_piece(&st, agent, worker) {
                            st.ahead_done[agent.index()].push(id);
                            // Form a with writes_early: the agent that
                            // begins the piece keeps it. The board starts
                            // it for real; the base of the piece is kept
                            // with the step. No work ahead, no cut.
                            if !same && worker.writes_early() {
                                st.board
                                    .start_early(agent, id)
                                    .expect("ahead_piece chose a Ready piece");
                                st.running += 1;
                                st.busy[agent.index()] = true;
                                st.writing[agent.index()] = true;
                                let other = agent.other();
                                let mut base: Vec<usize> = (0..st.board.len())
                                    .filter(|&t| {
                                        st.board.state(t) == State::Writing
                                            && st.board.writer(t) == Some(other)
                                    })
                                    .collect();
                                base.extend(
                                    st.entries[other.index()]
                                        .iter()
                                        .map(|(t, _)| *t),
                                );
                                // The tip the early work of the other agent
                                // kept, when it waits for its base: the piece
                                // is begun on top of it. Read under the lock.
                                let from = if st.early_waiting[other.index()] {
                                    st.early_tip[other.index()].clone()
                                } else {
                                    None
                                };
                                // The base of this early write: a piece of it
                                // that fails is written again at once by the
                                // agent that is free.
                                st.early_base[agent.index()] = base.clone();
                                cv.notify_all();
                                break Step::Early {
                                    id,
                                    task: st.board.task(id).clone(),
                                    base,
                                    from,
                                };
                            }
                            st.ahead_now[agent.index()] = Some(id);
                            cv.notify_all();
                            break Step::Ahead {
                                id,
                                task: st.board.task(id).clone(),
                                same,
                            };
                        }
                        // Otherwise wait as today, and wake to work ahead as
                        // soon as the other agent starts writing a piece this
                        // agent has not worked ahead on.
                        st = cv
                            .wait_while(st, |st| {
                                st.stop.is_none()
                                    && !st.over()
                                    && st.board.next(agent) == Order::Wait
                                    && retry_piece(st, agent).is_none()
                                    && ahead_piece(st, agent, worker).is_none()
                            })
                            .expect("a thread panicked while holding the lock");
                    }
                    Order::Write(id) => {
                        // The write is B's first when both agents are free
                        // on it: A waits and B takes it.
                        if yields_write(agent, &st) {
                            st = cv
                                .wait_while(st, |st| {
                                    st.stop.is_none()
                                        && !st.over()
                                        && yields_write(agent, st)
                                })
                                .expect("a thread panicked while holding the lock");
                            continue;
                        }
                        st.board
                            .start(agent, Order::Write(id))
                            .expect("next gave this order");
                        st.running += 1;
                        // The step updates the line: no join of this line
                        // runs while the step does. Writing runs from the
                        // start to the end of the step: busy is lifted
                        // earlier, when the update leaves the line on top.
                        st.busy[agent.index()] = true;
                        st.writing[agent.index()] = true;
                        cv.notify_all();
                        break Step::Write {
                            id,
                            task: st.board.task(id).clone(),
                        };
                    }
                    Order::Fix(id) => {
                        st.board
                            .start(agent, Order::Fix(id))
                            .expect("next gave this order");
                        st.running += 1;
                        // The step updates the line: no join of this line
                        // runs while the step does.
                        st.busy[agent.index()] = true;
                        cv.notify_all();
                        break Step::Fix {
                            id,
                            task: st.board.task(id).clone(),
                            report: st.reports[id].clone().unwrap_or_default(),
                        };
                    }
                    Order::Review(id) => {
                        st.board
                            .start(agent, Order::Review(id))
                            .expect("next gave this order");
                        st.running += 1;
                        cv.notify_all();
                        let writer =
                            st.board.writer(id).expect("a task to review has a writer");
                        // The review shows the commits after that task's
                        // last entry, at the writer's tip.
                        let line = &st.entries[writer.index()];
                        let pos = line
                            .iter()
                            .rposition(|(i, _)| *i == id)
                            .expect("a written task is on its writer's line");
                        let back: usize = line[pos + 1..].iter().map(|(_, c)| *c).sum();
                        let commits = line[pos].1;
                        let tip = st.tips[writer.index()]
                            .clone()
                            .expect("a written agent has a tip");
                        break Step::Review {
                            id,
                            task: st.board.task(id).clone(),
                            tip,
                            back,
                            commits,
                            own_tip: st.tips[agent.index()].clone(),
                        };
                    }
                }
            }
        };
        // The step runs with the lock released.
        match step {
            Step::Write { id, task } => {
                on_event(&Event {
                    agent,
                    what: What::Write,
                    started: true,
                    early: false,
                    id,
                    title: task.title.clone(),
                    joined: Vec::new(),
                });
                // The other agent may have worked ahead on this piece: wait
                // until that work has been cut and kept, on the condvar. The
                // wait cannot lock: it ends as soon as the work ahead ends —
                // and a work ahead that failed or kept nothing ends it with
                // nothing — so the write starts as today.
                let ahead = {
                    let mut st = lock.lock().unwrap();
                    while st.ahead_now[agent.other().index()] == Some(id) {
                        st = cv
                            .wait(st)
                            .expect("a thread panicked while holding the lock");
                    }
                    st.ahead_kept[agent.other().index()]
                        .iter()
                        .find(|(t, _)| *t == id)
                        .and_then(|(_, kept)| kept.clone())
                };
                // A join of this line runs to its end and leaves the line
                // before the update: the update must not replay a commit
                // that main already took. The count is read after the wait:
                // a join that ended during it has left the line.
                let open = {
                    let mut st = lock.lock().unwrap();
                    while st.joins_running[agent.index()] > 0 {
                        st = cv
                            .wait_while(st, |st| st.joins_running[agent.index()] > 0)
                            .expect("a thread panicked while holding the lock");
                    }
                    st.open_commits(agent)
                };
                let outcome =
                    write_or_fix(agent, hands, worker, &task, open, None, ahead.as_ref(), lock, cv);
                {
                    let mut st = lock.lock().unwrap();
                    st.running -= 1;
                    st.busy[agent.index()] = false;
                    // The Write step ends here: the held count of the join
                    // thread reads writing until now.
                    st.writing[agent.index()] = false;
                    match outcome {
                        Outcome::Ok {
                            commits,
                            files,
                            head,
                            answer,
                        } => {
                            st.entries[agent.index()].push((id, commits));
                            st.tips[agent.index()] = Some(head);
                            st.board
                                .written(id, files)
                                .expect("a Writing task closes");
                            // The answer ends with an AHEAD: line when the
                            // worker had a work ahead to judge: the word
                            // goes to the final text, next to the line of
                            // the work ahead.
                            if let Some(word) = ahead_answer_word(&answer) {
                                st.ahead_used.push((id, word));
                            }
                        }
                        Outcome::NoCommit(answer) => {
                            if st.fails[id] == 0 {
                                // The first attempt: Bad as today, one retry.
                                fail(
                                    &mut st,
                                    agent,
                                    id,
                                    &task.title,
                                    &match answer_summary(&answer) {
                                        Some(line) => {
                                            format!("the worker left no commit; it said: {line}")
                                        }
                                        None => "the worker left no commit".to_string(),
                                    },
                                );
                            } else {
                                // The retry ended well with nothing to
                                // change too: the piece is closed as having
                                // nothing to change. It counts as done and
                                // adds nothing to any join.
                                st.board
                                    .no_change(id)
                                    .expect("a Writing task closes");
                                st.no_change.push((id, answer_summary(&answer)));
                            }
                        }
                        Outcome::Bad(why) => fail(&mut st, agent, id, &task.title, &why),
                        Outcome::Fatal(why) => st.stop = Some(why),
                    }
                }
                on_event(&Event {
                    agent,
                    what: What::Write,
                    started: false,
                    early: false,
                    id,
                    title: task.title,
                    joined: Vec::new(),
                });
                cv.notify_all();
            }
            Step::Fix {
                id,
                task,
                report,
            } => {
                on_event(&Event {
                    agent,
                    what: What::Fix,
                    started: true,
                    early: false,
                    id,
                    title: task.title.clone(),
                    joined: Vec::new(),
                });
                // A join of this line runs to its end and leaves the line
                // before the update: the update must not replay a commit
                // that main already took. The count is read after the wait:
                // a join that ended during it has left the line.
                let open = {
                    let mut st = lock.lock().unwrap();
                    while st.joins_running[agent.index()] > 0 {
                        st = cv
                            .wait_while(st, |st| st.joins_running[agent.index()] > 0)
                            .expect("a thread panicked while holding the lock");
                    }
                    st.open_commits(agent)
                };
                let outcome = write_or_fix(agent, hands, worker, &task, open, Some(&report), None, lock, cv);
                {
                    let mut st = lock.lock().unwrap();
                    st.running -= 1;
                    st.busy[agent.index()] = false;
                    match outcome {
                        Outcome::Ok { commits, head, .. } => {
                            st.entries[agent.index()].push((id, commits));
                            st.tips[agent.index()] = Some(head);
                            st.board.fixed(id).expect("a Fixing task closes");
                            st.fixes += 1;
                        }
                        // A fix never ends with no commit: it always goes to
                        // its join again.
                        Outcome::NoCommit(_) => {
                            unreachable!("a fix with no commit ends Ok")
                        }
                        Outcome::Bad(why) => fail(&mut st, agent, id, &task.title, &why),
                        Outcome::Fatal(why) => st.stop = Some(why),
                    }
                }
                on_event(&Event {
                    agent,
                    what: What::Fix,
                    started: false,
                    early: false,
                    id,
                    title: task.title,
                    joined: Vec::new(),
                });
                cv.notify_all();
            }
            Step::Review {
                id,
                task,
                tip,
                back,
                commits,
                own_tip,
            } => {
                on_event(&Event {
                    agent,
                    what: What::Review,
                    started: true,
                    early: false,
                    id,
                    title: task.title.clone(),
                    joined: Vec::new(),
                });
                let copy = hands.copy(agent);
                let verdict = match hands.show(agent, &tip, back, commits) {
                    Ok(diff) => worker.review(agent, &copy, &task, &diff),
                    Err(e) => Err(format!("show: {e}")),
                };
                // hide, always: the copy goes back to main whatever the
                // verdict was.
                let hidden = hands.hide(agent);
                let result = match (verdict, hidden) {
                    (Ok(Some(report)), Ok(())) => Ok(Some(report)),
                    (Ok(None), Ok(())) => Ok(None),
                    (Err(e), _) => Err(format!("the review failed: {e}")),
                    (_, Err(e)) => Err(format!("hide after the review: {e}")),
                };
                if result.is_err() {
                    // A review that failed: the copy goes back to the tip it
                    // started from, when the reviewer has a line.
                    if let Some(t) = own_tip {
                        let _ = hands.reset(agent, &t);
                    }
                }
                {
                    let mut st = lock.lock().unwrap();
                    st.running -= 1;
                    match result {
                        Ok(Some(report)) => {
                            st.reports[id] = Some(report);
                            st.board
                                .reviewed(id, true)
                                .expect("a Reviewing task closes");
                            st.reviews += 1;
                        }
                        Ok(None) => {
                            st.board
                                .reviewed(id, false)
                                .expect("a Reviewing task closes");
                            st.reviews += 1;
                        }
                        Err(why) => fail(&mut st, agent, id, &task.title, &why),
                    }
                }
                on_event(&Event {
                    agent,
                    what: What::Review,
                    started: false,
                    early: false,
                    id,
                    title: task.title,
                    joined: Vec::new(),
                });
                cv.notify_all();
            }
            Step::Ahead { id, task, same } => {
                // Work ahead with the lock released, in the agent's own
                // copy: peek puts the other's right-now state in it, ahead
                // works there, and keep saves what was done under
                // refs/ahead/<id> and brings the copy back to main
                // whatever happened. A scoped watcher sets stop as soon as
                // the wait ends — this agent gets an order, the run ends or
                // stops, somebody starts the piece, or, when the piece was
                // being written, the other agent stops writing it — by
                // waiting on the condvar, never polling or sleeping.
                // ahead returns soon after stop is set; then it sees
                // finished and the scope ends. Working ahead counts in
                // nothing and never holds a join. An Err of peek or keep
                // ends the record Failed and never stops the run.
                let other = agent.other();
                let copy = hands.copy(agent);
                let stop = Arc::new(AtomicBool::new(false));
                let finished = Arc::new(AtomicBool::new(false));
                thread::scope(|s| {
                    let stop_w = Arc::clone(&stop);
                    let finished_w = Arc::clone(&finished);
                    s.spawn(move || {
                        let mut st = lock.lock().unwrap();
                        loop {
                            if finished_w.load(Ordering::SeqCst) {
                                return;
                            }
                            if stop_ahead(&st, agent, other, id, same) {
                                stop_w.store(true, Ordering::SeqCst);
                                return;
                            }
                            st = cv.wait(st).unwrap();
                        }
                    });
                    let mut kept: Option<Kept> = None;
                    let seconds;
                    let mut cut = false;
                    let result = match hands.peek(agent) {
                        Err(e) => {
                            seconds = 0.0;
                            Err(format!("peek: {e}"))
                        }
                        Ok(peeked) => {
                            let started = Instant::now();
                            let ahead = worker.ahead(agent, &copy, &task, &stop);
                            seconds = started.elapsed().as_secs_f64();
                            // stop as ahead ended it, read before keep runs:
                            // a call that ended by itself must not be cut.
                            cut = stop.load(Ordering::SeqCst);
                            // keep runs whatever ahead returned.
                            match hands.keep(agent, id, &peeked) {
                                Ok(k) => {
                                    kept = k;
                                    ahead
                                }
                                Err(e) => Err(format!("keep: {e}")),
                            }
                        }
                    };
                    finished.store(true, Ordering::SeqCst);
                    cv.notify_all();
                    let end = match result {
                        Ok(text) => {
                            if cut {
                                AheadEnd::Cut(text)
                            } else if text.is_some() {
                                AheadEnd::Ready(text)
                            } else {
                                AheadEnd::Nothing
                            }
                        }
                        Err(why) => AheadEnd::Failed(why),
                    };
                    // The work ahead ended: the writer of the piece, if it
                    // comes to it now, wakes here with what was kept.
                    {
                        let mut st = lock.lock().unwrap();
                        st.ahead_now[agent.index()] = None;
                        st.ahead_kept[agent.index()].push((id, kept.clone()));
                    }
                    ahead.lock().unwrap().push(AheadRecord {
                        agent,
                        id,
                        seconds,
                        end,
                        kept,
                        same,
                    });
                    cv.notify_all();
                });
            }
            Step::Early {
                id,
                task,
                base,
                from,
            } => {
                // The early write: peek puts in the copy what the other
                // agent has now, the worker writes the piece there, and keep
                // saves its commits under refs/early/<id>. Then the agent
                // waits for the pieces the piece is built on, brings the
                // copy back to its line, and picks the early commits on top;
                // the checks and the settle decide. Busy is up while peek
                // runs — the other agent must not peek a copy that is
                // changing — down while the worker writes, so the finished
                // entries of this line can join, and up again from keep on.
                on_event(&Event {
                    agent,
                    what: What::Write,
                    started: true,
                    early: true,
                    id,
                    title: task.title.clone(),
                    joined: Vec::new(),
                });
                let (outcome, write_seconds, wait_seconds) =
                    early_write(agent, hands, worker, &task, id, &base, from.as_deref(), lock, cv);
                // The landing of the record: clean, settled or retried.
                let land = match &outcome {
                    EarlyOutcome::Ok { land, .. } => Some(*land),
                    EarlyOutcome::Retried(_) => Some(Land::Retried),
                    _ => None,
                };
                {
                    let mut st = lock.lock().unwrap();
                    st.running -= 1;
                    st.busy[agent.index()] = false;
                    st.writing[agent.index()] = false;
                    st.early_base[agent.index()] = Vec::new();
                    match outcome {
                        EarlyOutcome::Ok {
                            commits,
                            files,
                            head,
                            ..
                        } => {
                            st.entries[agent.index()].push((id, commits));
                            st.tips[agent.index()] = Some(head);
                            st.board
                                .written(id, files)
                                .expect("a Writing task closes");
                        }
                        EarlyOutcome::NoCommit(answer) => {
                            if st.fails[id] == 0 {
                                fail(
                                    &mut st,
                                    agent,
                                    id,
                                    &task.title,
                                    &match answer_summary(&answer) {
                                        Some(line) => {
                                            format!("the worker left no commit; it said: {line}")
                                        }
                                        None => "the worker left no commit".to_string(),
                                    },
                                );
                            } else {
                                st.board
                                    .no_change(id)
                                    .expect("a Writing task closes");
                                st.no_change.push((id, answer_summary(&answer)));
                            }
                        }
                        EarlyOutcome::Bad(why) => fail(&mut st, agent, id, &task.title, &why),
                        EarlyOutcome::Retried(why) => fail(&mut st, agent, id, &task.title, &why),
                        EarlyOutcome::Fatal(why) => st.stop = Some(why),
                        EarlyOutcome::Stopped => {}
                    }
                }
                if let Some(land) = land {
                    early.lock().unwrap().push(EarlyRecord {
                        agent,
                        id,
                        write_seconds,
                        wait_seconds,
                        land,
                    });
                }
                on_event(&Event {
                    agent,
                    what: What::Write,
                    started: false,
                    early: true,
                    id,
                    title: task.title,
                    joined: Vec::new(),
                });
                cv.notify_all();
            }
        }
    }
}

/// A write or a fix, with the lock released: update the line, call the
/// worker, count the work. A step that failed is reset to the commit it
/// started from, here, before the lock is taken again.
///
/// The lock and the condvar come in so the busy flag can be lifted the
/// moment the update leaves the line on top of main, before the worker runs:
/// a join of this line may then run while the worker works. That is safe,
/// the join works from the tip, count and open it copied under the lock,
/// not from the end of the branch.
#[allow(clippy::too_many_arguments)]
fn write_or_fix(
    agent: Agent,
    hands: &Hands,
    worker: &dyn Worker,
    task: &Task,
    open: usize,
    report: Option<&str>,
    ahead: Option<&Kept>,
    lock: &Mutex<Shared>,
    cv: &Condvar,
) -> Outcome {
    let start = match hands.update(agent, open) {
        Ok(start) => start,
        Err(e) => return Outcome::Fatal(format!("update: {e}")),
    };
    if !start.on_top {
        // The rebase conflicted: the line needs a person.
        return Outcome::Fatal(format!(
            "the line of {} needs a person: the rebase conflicted",
            word(agent)
        ));
    }
    // The line is on top of main: a join of it no longer has to wait for
    // this write or fix to finish. Lift busy and wake the join thread.
    {
        let mut st = lock.lock().unwrap();
        st.busy[agent.index()] = false;
        cv.notify_all();
    }
    let copy = hands.copy(agent);
    if ahead.is_some() {
        // The commits the other agent kept of its work ahead on this
        // piece: fetched into the copy after the update of the line and
        // before the worker runs. Nothing is applied by the program: the
        // worker decides what to take of them.
        if let Err(e) = hands.fetch_ahead(agent, task.id) {
            return Outcome::Fatal(format!("the work ahead fetch: {e}"));
        }
    }
    let written = match report {
        Some(report) => worker.fix(agent, &copy, task, report),
        None => worker.write(agent, &copy, task, ahead),
    };
    let answer = match written {
        Ok(answer) => answer,
        Err(e) => {
            let _ = hands.reset(agent, &start.commit);
            return Outcome::Bad(format!("the worker failed: {e}"));
        }
    };
    let work = match hands.work(agent, &start.commit) {
        Ok(work) => work,
        Err(e) => {
            let _ = hands.reset(agent, &start.commit);
            return Outcome::Bad(format!("the work after the worker: {e}"));
        }
    };
    if report.is_some() && !work.left.is_empty() {
        // A fix that leaves uncommitted files stays Bad; the check runs
        // before the no-commit case.
        let _ = hands.reset(agent, &start.commit);
        return Outcome::Bad(format!(
            "the worker left uncommitted files: {}",
            work.left.join(", ")
        ));
    }
    if work.commits == 0 {
        if report.is_some() {
            // A fix that answers and commits nothing found nothing to
            // change: the piece is already right. It goes to its join
            // again, with the commits it had before the fix, and the
            // checks decide.
            return Outcome::Ok {
                commits: 0,
                files: Vec::new(),
                head: start.commit,
                answer: answer.clone(),
            };
        }
        if !work.left.is_empty() {
            // Uncommitted files are never the nothing-to-change case: the
            // write stays Bad as today.
            let _ = hands.reset(agent, &start.commit);
            return Outcome::Bad(format!(
                "the worker left uncommitted files: {}",
                work.left.join(", ")
            ));
        }
        // A write that ended well with a clean copy and no commit: the
        // piece has nothing to change. The answer goes to the caller.
        return Outcome::NoCommit(answer);
    }
    if !work.left.is_empty() {
        let _ = hands.reset(agent, &start.commit);
        return Outcome::Bad(format!(
            "the worker left uncommitted files: {}",
            work.left.join(", ")
        ));
    }
    Outcome::Ok {
        commits: work.commits,
        files: work.files,
        head: work.head,
        answer: answer.clone(),
    }
}

/// The early write, with the lock released: peek — or peek_at on top of
/// what the other agent kept, when `from` is Some — puts in the copy what
/// the other agent has now, the worker writes the piece there, and keep
/// saves its commits under `refs/early/<id>`. Then the agent waits on the
/// condvar until every piece the piece is built on is Joined or closed,
/// brings the copy back to its line, and picks the early commits on top.
/// Busy is up while peek runs — the other agent must not peek a copy that
/// is changing — down while the worker writes, so the finished entries of
/// this line can join, and up again from keep on, so no join of this line
/// runs while the line is updated and the pick changes the copy. Returns
/// the outcome and the seconds of the write and of the wait for the base.
#[allow(clippy::too_many_arguments)]
fn early_write(
    agent: Agent,
    hands: &Hands,
    worker: &dyn Worker,
    task: &Task,
    id: usize,
    base: &[usize],
    from: Option<&str>,
    lock: &Mutex<Shared>,
    cv: &Condvar,
) -> EarlyWriteResult {
    let copy = hands.copy(agent);
    // A test may arm a gate here: the peek waits until it is open, so the
    // other agent's base is capturable when the peek runs.
    if let Some(gate) = hands.early_gate() {
        gate.wait();
    }
    let peeked = match from {
        Some(commit) => hands.peek_at(agent, commit),
        None => hands.peek(agent),
    };
    let peeked = match peeked {
        Ok(p) => p,
        Err(e) => return (EarlyOutcome::Bad(format!("peek: {e}")), 0.0, 0.0),
    };
    // The copy is captured: the agent is no longer writing it. Busy goes
    // down so the finished entries of this line can join while the worker
    // writes; it goes back up before keep_early, and the end of the step
    // lowers both again.
    {
        let mut st = lock.lock().unwrap();
        st.busy[agent.index()] = false;
        cv.notify_all();
    }
    let write_started = Instant::now();
    let answer = match worker.write_early(agent, &copy, task, base) {
        Ok(a) => a,
        Err(e) => {
            let _ = hands.reset(agent, &peeked.main);
            return (
                EarlyOutcome::Bad(format!("the worker failed: {e}")),
                write_started.elapsed().as_secs_f64(),
                0.0,
            );
        }
    };
    let write_seconds = write_started.elapsed().as_secs_f64();
    // The pick changes the copy again: busy up from here on, so no join of
    // this line runs while the line is updated and the pick changes it.
    {
        let mut st = lock.lock().unwrap();
        st.busy[agent.index()] = true;
        cv.notify_all();
    }
    let kept = match hands.keep_early(agent, id, &peeked) {
        Ok(k) => k,
        Err(e) => {
            let _ = hands.reset(agent, &peeked.main);
            return (EarlyOutcome::Bad(format!("keep: {e}")), write_seconds, 0.0);
        }
    };
    let Some(kept) = kept else {
        // The worker committed nothing: as any write, nothing to change.
        return (EarlyOutcome::NoCommit(answer), write_seconds, 0.0);
    };
    // The copy is back on main and clean: a join of this line may run while
    // the agent waits for the base, so busy is lifted for the wait — and so
    // is writing, since the agent is waiting, not writing: the other agent's
    // work ahead does not fire on this piece while it waits. Both go back up
    // for step 4, which changes the copy again.
    {
        let mut st = lock.lock().unwrap();
        st.busy[agent.index()] = false;
        st.writing[agent.index()] = false;
        cv.notify_all();
    }
    // The wait: until every piece the piece is built on is Joined or closed,
    // or the run stops. Joins run the whole time — the lock is released and
    // the join thread does not hold a join while an agent is in this wait.
    let wait_started = Instant::now();
    let stopped = {
        let mut st = lock.lock().unwrap();
        st.early_waiting[agent.index()] = true;
        // The tip the early work kept: a free agent may begin a piece on
        // top of it while this wait runs.
        st.early_tip[agent.index()] = Some(kept.tip.clone());
        cv.notify_all();
        st = cv
            .wait_while(st, |st| {
                st.stop.is_none()
                    && base_open(&base.iter().map(|n| st.board.state(*n)).collect::<Vec<State>>())
            })
            .expect("a thread panicked while holding the lock");
        st.early_waiting[agent.index()] = false;
        st.early_tip[agent.index()] = None;
        st.stop.is_some()
    };
    let wait_seconds = wait_started.elapsed().as_secs_f64();
    cv.notify_all();
    if stopped {
        return (EarlyOutcome::Stopped, write_seconds, wait_seconds);
    }
    // Step 4 changes the copy: busy and writing again, so no join of this
    // line runs while the line is updated and the early commits are picked
    // on top, and the other agent's work ahead does not fire meanwhile.
    {
        let mut st = lock.lock().unwrap();
        st.busy[agent.index()] = true;
        st.writing[agent.index()] = true;
        cv.notify_all();
    }
    let stuck_base = {
        let st = lock.lock().unwrap();
        base.iter().any(|n| st.board.state(*n) == State::Stuck)
    };
    // The line on top of what main has now, as before any write. The busy
    // flag stays up: no join of this line runs while the pick changes it.
    let open = {
        let mut st = lock.lock().unwrap();
        while st.joins_running[agent.index()] > 0 {
            st = cv
                .wait_while(st, |st| st.joins_running[agent.index()] > 0)
                .expect("a thread panicked while holding the lock");
        }
        st.open_commits(agent)
    };
    // The line on top of what main has now, as before any write. With no
    // open commit the rebase has nothing to replay and the copy stays
    // where it was — behind main — so the copy is brought to what main has
    // now and the line reset to it, and the early commits are picked on
    // top of main.
    let start = if open == 0 {
        let commit = match hands.fetch_main(agent) {
            Ok(c) => c,
            Err(e) => {
                return (
                    EarlyOutcome::Fatal(format!("update: {e}")),
                    write_seconds,
                    wait_seconds,
                )
            }
        };
        if let Err(e) = hands.reset(agent, &commit) {
            return (
                EarlyOutcome::Fatal(format!("update: {e}")),
                write_seconds,
                wait_seconds,
            );
        }
        Start {
            commit,
            on_top: true,
        }
    } else {
        match hands.update(agent, open) {
            Err(e) => {
                return (
                    EarlyOutcome::Fatal(format!("update: {e}")),
                    write_seconds,
                    wait_seconds,
                )
            }
            Ok(s) if !s.on_top => {
                return (
                    EarlyOutcome::Fatal(format!(
                        "the line of {} needs a person: the rebase conflicted",
                        word(agent)
                    )),
                    write_seconds,
                    wait_seconds,
                );
            }
            Ok(s) => s,
        }
    };
    // The settle: what the worker commits on the updated line is the piece.
    let settle = |conflict: &[String]| -> EarlyOutcome {
        match worker.settle(agent, &copy, task, &kept, conflict) {
            Ok(answer) => {
                let work = match hands.work(agent, &start.commit) {
                    Ok(w) => w,
                    Err(e) => {
                        let _ = hands.reset(agent, &start.commit);
                        return EarlyOutcome::Bad(format!("the work after the settle: {e}"));
                    }
                };
                if work.commits == 0 && work.left.is_empty() {
                    EarlyOutcome::NoCommit(answer)
                } else if !work.left.is_empty() {
                    let _ = hands.reset(agent, &start.commit);
                    EarlyOutcome::Bad(format!(
                        "the settle left uncommitted files: {}",
                        work.left.join(", ")
                    ))
                } else {
                    EarlyOutcome::Ok {
                        commits: work.commits,
                        files: work.files,
                        head: work.head,
                        land: Land::Settled,
                    }
                }
            }
            Err(e) => {
                let _ = hands.reset(agent, &start.commit);
                EarlyOutcome::Retried(format!("the settle failed: {e}"))
            }
        }
    };
    if stuck_base {
        // A piece the piece was built on ended Stuck: settle without a pick.
        return (settle(&[]), write_seconds, wait_seconds);
    }
    let picked = hands.pick_early(agent, &kept.start, &kept.tip);
    match picked {
        Ok(None) => {
            // Clean: the piece is written, as any piece, and goes to its
            // join; the checks decide.
            let work = match hands.work(agent, &start.commit) {
                Ok(w) => w,
                Err(e) => {
                    let _ = hands.reset(agent, &start.commit);
                    return (
                        EarlyOutcome::Bad(format!("the work after the pick: {e}")),
                        write_seconds,
                        wait_seconds,
                    );
                }
            };
            if !work.left.is_empty() {
                let _ = hands.reset(agent, &start.commit);
                return (
                    EarlyOutcome::Bad(format!(
                        "the worker left uncommitted files: {}",
                        work.left.join(", ")
                    )),
                    write_seconds,
                    wait_seconds,
                );
            }
            if work.commits == 0 {
                return (EarlyOutcome::NoCommit(answer), write_seconds, wait_seconds);
            }
            (
                EarlyOutcome::Ok {
                    commits: work.commits,
                    files: work.files,
                    head: work.head,
                    land: Land::Clean,
                },
                write_seconds,
                wait_seconds,
            )
        }
        Ok(Some(files)) => (settle(&files), write_seconds, wait_seconds),
        Err(e) => {
            // The pick broke in a way the abort cannot cover: the abort ran
            // in the pick, the copy is reset to the commit it started from,
            // and the piece goes back as any write (the way of Retried): it
            // is retried as a normal write. Only an Err of update stays
            // fatal.
            let _ = hands.reset(agent, &start.commit);
            (
                EarlyOutcome::Retried(format!("the early pick: {e}")),
                write_seconds,
                wait_seconds,
            )
        }
    }
}

/// The whole answer as one line: first the non-empty lines whose trimmed
/// text starts with "ASK:" or "LEFT:", whole and never cut, in the order
/// they appear in the answer; then the other non-empty lines, trimmed,
/// joined with one space and cut to at most 300 characters. None when the
/// answer has no non-empty line.
fn answer_summary(answer: &str) -> Option<String> {
    let mut flagged = Vec::new();
    let mut rest = Vec::new();
    for line in answer.lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        if line.starts_with("ASK:") || line.starts_with("LEFT:") {
            flagged.push(line);
        } else {
            rest.push(line);
        }
    }
    if flagged.is_empty() && rest.is_empty() {
        return None;
    }
    let rest = rest.join(" ").chars().take(300).collect::<String>();
    let mut parts = flagged;
    if !rest.is_empty() {
        parts.push(rest.as_str());
    }
    Some(parts.join(" "))
}

/// The word after "AHEAD:" in the last line of an answer that ends with
/// one — "all", "part" or "nothing" — None otherwise. The line is the one
/// the work-ahead block of the write asks for: "AHEAD: all", a few words
/// why, and nothing after it.
fn ahead_answer_word(answer: &str) -> Option<String> {
    let line = answer.lines().last()?.trim();
    let rest = line.strip_prefix("AHEAD:")?.trim();
    let word = rest.split_whitespace().next()?;
    match word {
        "all" | "part" | "nothing" => Some(word.to_string()),
        _ => None,
    }
}

/// A worker failure: drop the task and count it. The second time for the
/// same task, the run stops. The reset of the copy already ran.
fn fail(st: &mut Shared, agent: Agent, id: usize, title: &str, why: &str) {
    st.board.dropped(agent);
    st.fails[id] += 1;
    if st.fails[id] >= 2 {
        st.stop = Some(format!(
            "{} failed twice on task {id} ({title}): {why}",
            word(agent)
        ));
    }
}

/// One part of the job the join thread takes under the lock: the agent, the
/// entries it joins and what they turn into.
struct PartJob {
    agent: Agent,
    /// The number of entries of this part.
    count: usize,
    /// The commits of those entries: what the hands take.
    commits: usize,
    /// The commits of the line now.
    open: usize,
    /// The tip of the line: the last commit its caller counted.
    tip: String,
    /// The first task of the part, for the event line.
    head: usize,
    title: String,
}

/// The job the join thread takes under the lock: a join, a list of parts, at
/// most one part per line. A normal join is a list of one part.
struct Job {
    parts: Vec<PartJob>,
}

/// The note a failed join gives the fix of a proving task: it replaces, for
/// this fix only, the two rules of the house that block the fix from
/// touching what it proves.
fn proves_note(n: usize) -> String {
    format!(
        "THIS TASK PROVES TASK {n}\n\
         This fix replaces, for this fix only, the two rules \"Change only these files\" and \"Never write the code of task {n}\".\n\
         For each failing test, first quote the sentence of the request or the gives of task {n} that supports what the test expects.\n\
         If no sentence supports it, the test is wrong: correct the test. If a sentence supports it, the code is wrong: correct the code.\n\
         Never weaken a test only to make it pass."
    )
}

/// Puts the proves note at the start of the report when the task that takes
/// it proves another. The note is only for a failed join, never for a review.
fn with_proves_note(board: &Board, target: usize, body: String) -> String {
    match board.task(target).proves {
        Some(n) => format!("{}\n{}", proves_note(n), body),
        None => body,
    }
}

/// One line of a group retry: the agent, the ids of the entries of the
/// failed join still to try, in line order, and the walk of the smaller
/// joins.
struct GroupRetry {
    /// The lines of the group, in the order of the parts of the failed join.
    lines: Vec<(Agent, Vec<usize>)>,
    /// The index of the line being walked.
    line: usize,
    /// The count of the start being tried, or 0 when the next start is not
    /// chosen yet.
    count: usize,
    /// The count of the shortest start that ended Red and its tail, while
    /// the walk tries the next longer start of the same line.
    red: Option<(usize, String)>,
}

impl GroupRetry {
    /// The group retry of a failed join: the tasks of the group, one line at
    /// a time, in the order of the parts.
    fn new(st: &Shared, joins: &[Join]) -> GroupRetry {
        GroupRetry {
            lines: joins
                .iter()
                .map(|j| {
                    (
                        j.agent,
                        st.entries[j.agent.index()][..j.count]
                            .iter()
                            .map(|(id, _)| *id)
                            .collect(),
                    )
                })
                .collect(),
            line: 0,
            count: 0,
            red: None,
        }
    }
}

/// True when the first `count` entries of the agent's line are a valid start:
/// all ToJoin, no id of the start again after it in the line, and every
/// proving task has what it proves Joined or in the start.
fn start_ok(board: &Board, agent: Agent, count: usize) -> bool {
    let line = board.line(agent);
    count <= line.len()
        && line[..count].iter().all(|id| board.state(*id) == State::ToJoin)
        && !line[count..].iter().any(|id| line[..count].contains(id))
        && line[..count].iter().all(|id| match board.task(*id).proves {
            None => true,
            Some(n) => board.state(n) == State::Joined || line[..count].contains(&n),
        })
}

/// The longest start of the agent's line: the longest prefix that is a valid
/// start ([`start_ok`]), or 0 when the line has no start.
fn longest_start_of(board: &Board, agent: Agent) -> usize {
    (1..=board.line(agent).len())
        .filter(|&k| start_ok(board, agent, k))
        .max()
        .unwrap_or(0)
}

/// The parts the join thread takes now, from the Shared state: the longest
/// start of every line whose agent is not busy, the part whose first id is
/// lower first. When no line at all has a start, the two parts that prove
/// each other, as [`Board::next_joins`] gives them, only when neither agent
/// is busy. None when no join can start now. The join thread and all its
/// waits use this one function, so a wait never ends and starts again at
/// once on a different answer.
fn join_parts(st: &Shared) -> Option<Vec<Join>> {
    let mut parts: Vec<Join> = Vec::new();
    for agent in [Agent::A, Agent::B] {
        if st.busy[agent.index()] {
            continue;
        }
        let k = longest_start_of(&st.board, agent);
        if k > 0 {
            parts.push(Join { agent, count: k });
        }
    }
    if !parts.is_empty() {
        if parts.len() == 2
            && st.board.line(parts[0].agent)[0] > st.board.line(parts[1].agent)[0]
        {
            parts.swap(0, 1);
        }
        return Some(parts);
    }
    if st.busy[0] || st.busy[1] {
        return None;
    }
    st.board.next_joins()
}

/// True when the join is a group: more than one line entry in it.
fn is_group(joins: &[Join]) -> bool {
    joins.iter().map(|j| j.count).sum::<usize>() > 1
}

/// True when a shorter start of a single line exists in the group: a part of
/// the join with more than one entry has a valid shorter start. With two
/// parts the whole start of one line is already a smaller join than the
/// group, so 1..=count; with one part only a shorter one is, 1..count. Two
/// parts that prove each other have no valid start alone, so they still fail
/// as today, without a loop.
fn shorter_start(st: &Shared, joins: &[Join]) -> bool {
    joins.iter().any(|j| {
        let end = if joins.len() == 2 { j.count } else { j.count.saturating_sub(1) };
        (1..=end).any(|k| start_ok(&st.board, j.agent, k))
    })
}

/// The next smaller join of the group retry: the shortest valid start of the
/// rest of the line being walked, or the next longer start of that line
/// after a Red. None when every task of the group is Joined, and the normal
/// grouping comes back.
fn group_job(st: &Shared, g: &mut GroupRetry) -> Option<Job> {
    while g.line < g.lines.len() {
        let agent = g.lines[g.line].0;
        let len = g.lines[g.line].1.len();
        if len == 0 {
            g.line += 1;
            g.count = 0;
            g.red = None;
            continue;
        }
        if g.count == 0 {
            // The shortest valid start of the rest of the line.
            match (1..=len).find(|&k| start_ok(&st.board, agent, k)) {
                Some(k) => g.count = k,
                // No valid start at all: the line is left to the normal
                // grouping.
                None => {
                    g.line += 1;
                    g.red = None;
                    continue;
                }
            }
        }
        let count = g.count;
        let entries = &st.entries[agent.index()];
        let (head, _) = entries[0];
        let title = st.board.task(head).title.clone();
        let part = PartJob {
            agent,
            count,
            commits: entries[..count].iter().map(|(_, c)| *c).sum(),
            open: st.open_commits(agent),
            tip: st.tips[agent.index()]
                .clone()
                .expect("a line with a join has a tip"),
            head,
            title,
        };
        return Some(Job {
            parts: vec![part],
        });
    }
    None
}

/// The agent of the line the group retry would take next, read off the walk
/// of [`group_job`] without touching it: the line being walked when a count
/// is held, else the first line of the walk that has entries and a valid
/// start. None when the walk would take no line.
fn group_takes(st: &Shared, g: &GroupRetry) -> Option<Agent> {
    let mut i = g.line;
    while i < g.lines.len() {
        let (agent, ids) = &g.lines[i];
        if ids.is_empty() {
            i += 1;
            continue;
        }
        if g.count == 0 && !(1..=ids.len()).any(|k| start_ok(&st.board, *agent, k)) {
            i += 1;
            continue;
        }
        return Some(*agent);
    }
    None
}

/// What the group retry does with the line it would take next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retry {
    /// The agent of the line is not busy: the join takes the line now.
    Take,
    /// The agent of the line is busy: no join of this line runs while the
    /// step updates it, so the join thread waits for that agent.
    Wait,
}

/// The decision of the group retry on the line it would take: Wait when the
/// agent of the line is busy, Take when it is not. Pure: the busy flags come
/// in, the state does not.
fn retry_line(agent: Agent, busy: [bool; 2]) -> Retry {
    if busy[agent.index()] {
        Retry::Wait
    } else {
        Retry::Take
    }
}

/// The join thread: joins the lines.
fn join_thread<E>(
    hands: &Hands,
    checks: &[Check],
    limit: Duration,
    lock: &Mutex<Shared>,
    cv: &Condvar,
    on_event: &E,
) where
    E: Fn(&Event) + Sync,
{
    // The report of each check that runs in a join: how many joins ran it,
    // how many of those runs it failed, and the result of its last run.
    // The lock is free while the join runs, so the closure takes it.
    let report = |index: usize, passed: bool| {
        let mut st = lock.lock().unwrap();
        st.check_runs[index] += 1;
        st.check_last[index] = Some(passed);
        if !passed {
            st.check_fails[index] += 1;
        }
    };
    // The group retry of a failed join: set when the join is a group — more
    // than one line entry in it — and a shorter start of a single line
    // exists, when no task takes the failure yet and the tasks of the group
    // are tried in smaller joins, one line at a time, from the shortest
    // valid start. The held count is not used inside them.
    let mut group: Option<GroupRetry> = None;
    loop {
        // Under the lock: check the stop, take the join and turn its line
        // entries into commits. The lock is released before the git runs.
        let job = {
            let mut st = lock.lock().unwrap();
            loop {
                if st.stop.is_some() {
                    return;
                }
                // A group retry runs its smaller joins at once; normal
                // grouping comes back when every task of the group is Joined
                // or one took a failure. When the line it would take belongs
                // to a busy agent, no join of this line runs while the step
                // updates it: the thread waits for that agent to not be busy
                // or the run to stop, the group is kept during the wait —
                // busy is not "every task of the group is Joined" — and the
                // job is built from the state after the wait. busy is lifted
                // right after the update, so this wait is short.
                if let Some(g) = group.as_mut() {
                    if let Some(agent) = group_takes(&st, g)
                        && retry_line(agent, st.busy) == Retry::Wait
                    {
                        st = cv
                            .wait_while(st, |st| {
                                st.stop.is_none() && st.busy[agent.index()]
                            })
                            .expect("a thread panicked while holding the lock");
                        continue;
                    }
                    if let Some(job) = group_job(&st, g) {
                        for p in &job.parts {
                            st.running += 1;
                            st.joins_running[p.agent.index()] += 1;
                        }
                        cv.notify_all();
                        break job;
                    }
                }
                if group.is_some() {
                    // Every task of the group is Joined.
                    group = None;
                }
                if st.over() {
                    return;
                }
                match join_parts(&st) {
                    // A join that could start now waits while both agents
                    // have work; it runs as soon as one agent is idle or
                    // another piece needs it — or an agent sits in the base
                    // wait of an early write, which needs this join.
                    Some(_) if join_waits_shared(&st) => {
                        st = cv
                            .wait_while(st, |st| {
                                st.stop.is_none()
                                    && join_parts(st).is_some()
                                    && join_waits_shared(st)
                            })
                            .expect("a thread panicked while holding the lock");
                    }
                    // A line whose agent is busy is left out by join_parts,
                    // and the other line joins alone.
                    Some(parts) => {
                        // A join of one part whose count was held while its
                        // agent wrote: the join waits while the agent writes
                        // and its next join carries no more entries than the
                        // held count. When the line grows the longer join
                        // runs; when the writing ends and the line did not
                        // grow, the same join runs once more.
                        if parts.len() == 1 && held_wait(parts[0].agent, &st) {
                            st = cv
                                .wait_while(st, |st| {
                                    st.stop.is_none()
                                        && join_parts(st)
                                            .map(|ps| {
                                                ps.len() == 1 && held_wait(ps[0].agent, st)
                                            })
                                            .unwrap_or(false)
                                })
                                .expect("a thread panicked while holding the lock");
                            continue;
                        }
                        // Mark a join as running on the line of every part.
                        for j in &parts {
                            st.running += 1;
                            st.joins_running[j.agent.index()] += 1;
                        }
                        cv.notify_all();
                        let part_jobs = parts
                            .iter()
                            .map(|j| {
                                let entries = &st.entries[j.agent.index()];
                                let (head, _) = entries[0];
                                let title = st.board.task(head).title.clone();
                                PartJob {
                                    agent: j.agent,
                                    count: j.count,
                                    commits: entries[..j.count].iter().map(|(_, c)| *c).sum(),
                                    open: st.open_commits(j.agent),
                                    tip: st.tips[j.agent.index()]
                                        .clone()
                                        .expect("a line with a join has a tip"),
                                    head,
                                    title,
                                }
                            })
                            .collect();
                        break Job { parts: part_jobs };
                    }
                    None => {
                        st = cv
                            .wait_while(st, |st| {
                                st.stop.is_none()
                                    && !st.over()
                                    && join_parts(st).is_none()
                            })
                            .expect("a thread panicked while holding the lock");
                    }
                }
            }
        };
        // The join runs with the lock released.
        let head = &job.parts[0];
        // The tasks the join puts in main, read when it ends Done.
        let mut joined: Vec<usize> = Vec::new();
        on_event(&Event {
            agent: head.agent,
            what: What::Join,
            started: true,
            early: false,
            id: head.head,
            title: head.title.clone(),
            joined: Vec::new(),
        });
        let result = hands.join_parts(
            &job
                .parts
                .iter()
                .map(|p| Part {
                    agent: p.agent,
                    commits: p.commits,
                    open: p.open,
                    tip: p.tip.clone(),
                })
                .collect::<Vec<Part>>(),
            checks,
            limit,
            &report,
        );
        {
            let mut st = lock.lock().unwrap();
            for p in &job.parts {
                st.running -= 1;
                st.joins_running[p.agent.index()] -= 1;
            }
            let joins: Vec<Join> = job
                .parts
                .iter()
                .map(|p| Join {
                    agent: p.agent,
                    count: p.count,
                })
                .collect();
            // The group retry, taken out to walk it or to end it.
            let mut g = group.take();
            match result {
                Ok(Joined::Done) => {
                    // Read the tasks of the join before their entries leave
                    // the line.
                    joined = job
                        .parts
                        .iter()
                        .flat_map(|p| {
                            st.entries[p.agent.index()][..p.count]
                                .iter()
                                .map(|(id, _)| *id)
                        })
                        .collect();
                    st.board
                        .joined_parts(&joins)
                        .expect("a ToJoin start joins");
                    for p in &job.parts {
                        st.entries[p.agent.index()].drain(..p.count);
                        // A join that ends Done clears the held count of
                        // its agents: their lines are taken.
                        st.held[p.agent.index()] = 0;
                    }
                    st.joins += 1;
                    // In a group retry: the start joined; go on with the
                    // rest of its line, from the shortest valid start.
                    if let Some(mut g) = g {
                        g.lines[g.line].1.drain(..job.parts[0].count);
                        g.count = 0;
                        g.red = None;
                        group = Some(g);
                    }
                }
                Ok(Joined::Conflict(files)) => match g.as_mut() {
                    // A smaller join of the group ends Conflict: the last
                    // task of that start takes the failure, as today, and
                    // the group ends.
                    Some(_) => {
                        let target = st
                            .board
                            .join_failed_parts(&joins)
                            .expect("a ToJoin start fails the join");
                        st.reports[target] =
                            Some(with_proves_note(&st.board, target, files.join(", ")));
                    }
                    // No task takes the failure yet, if a shorter start of
                    // a single line exists: the tasks of the group are tried
                    // in smaller joins.
                    None if is_group(&joins) && shorter_start(&st, &joins) => {
                        group = Some(GroupRetry::new(&st, &joins));
                    }
                    // When no shorter start exists, the failure goes to a
                    // task as today.
                    None => {
                        let target = st
                            .board
                            .join_failed_parts(&joins)
                            .expect("a ToJoin start fails the join");
                        st.reports[target] =
                            Some(with_proves_note(&st.board, target, files.join(", ")));
                    }
                },
                Ok(Joined::Red { tail, .. }) => {
                    if let Some(mut g) = g {
                        // Inside a group retry the held count is not used:
                        // the walk tries the next longer start of the same
                        // line.
                        if g.red.is_none() {
                            g.red = Some((job.parts[0].count, tail));
                        }
                        g.count += 1;
                        if g.count > g.lines[g.line].1.len() {
                            // No longer start of the line passes: the last
                            // task of the shortest start that was Red takes
                            // the failure, with the report of that Red, and
                            // the group ends.
                            let (kr, rtail) = g.red.take().expect("a Red is held");
                            let target = st
                                .board
                                .join_failed_parts(&[Join {
                                    agent: job.parts[0].agent,
                                    count: kr,
                                }])
                                .expect("a ToJoin start fails the join");
                            st.reports[target] =
                                Some(with_proves_note(&st.board, target, rtail));
                        } else {
                            group = Some(g);
                        }
                    } else {
                        // The held count, for a join of one part that ends
                        // in Red only: when the agent is writing another
                        // piece now, or its line already has more entries
                        // than the join took, and this same count was not
                        // held before, no fix runs — the count is held for
                        // that agent and the join thread waits for the line
                        // to grow or the writing to end. The same join then
                        // runs once more, and a failure of it goes to a fix
                        // as today. A group ends and no task takes the
                        // failure yet, if a shorter start of a single line
                        // exists: its tasks are tried in smaller joins.
                        let p = &job.parts[0];
                        let idx = p.agent.index();
                        let hold = job.parts.len() == 1
                            && (st.writing[idx] || st.entries[idx].len() > p.count)
                            && st.held[idx] != p.count;
                        if hold {
                            st.held[idx] = p.count;
                        } else if is_group(&joins) && shorter_start(&st, &joins) {
                            group = Some(GroupRetry::new(&st, &joins));
                        } else {
                            // Only one task takes the failure, and the tail
                            // becomes its report.
                            let target = st
                                .board
                                .join_failed_parts(&joins)
                                .expect("a ToJoin start fails the join");
                            st.reports[target] = Some(with_proves_note(&st.board, target, tail));
                        }
                    }
                }
                Ok(Joined::Blocked(why)) => {
                    // The main repo could not take the join: stop.
                    st.stop = Some(why);
                }
                Err(e) => {
                    st.stop = Some(format!("join: {e}"));
                }
            }
        }
        on_event(&Event {
            agent: head.agent,
            what: What::Join,
            started: false,
            early: false,
            id: head.head,
            title: head.title.clone(),
            joined,
        });
        cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decision of the group retry on its line: a busy line waits, a
    /// free line takes, whatever the other agent does.
    #[test]
    fn retry_line_waits_for_busy_and_takes_free() {
        // The retry's line belongs to a busy agent: wait.
        assert_eq!(retry_line(Agent::A, [true, false]), Retry::Wait);
        assert_eq!(retry_line(Agent::B, [false, true]), Retry::Wait);
        // Both agents busy: the retry's line still waits.
        assert_eq!(retry_line(Agent::A, [true, true]), Retry::Wait);
        assert_eq!(retry_line(Agent::B, [true, true]), Retry::Wait);
        // The retry's line belongs to a free agent while the other agent is
        // busy: take — only the line of the busy agent waits.
        assert_eq!(retry_line(Agent::A, [false, true]), Retry::Take);
        assert_eq!(retry_line(Agent::B, [true, false]), Retry::Take);
        // No agent busy: take.
        assert_eq!(retry_line(Agent::A, [false, false]), Retry::Take);
        assert_eq!(retry_line(Agent::B, [false, false]), Retry::Take);
    }

    /// The base-open predicate: the wait ends when every piece is closed.
    #[test]
    fn base_open_is_true_while_any_piece_is_open() {
        // One open piece: the base is open.
        assert!(base_open(&[State::Joined, State::ToJoin]));
        // Every piece closed: the base is not open.
        assert!(!base_open(&[State::Joined, State::Stuck, State::NoChange]));
        // No piece: the base is not open.
        assert!(!base_open(&[]));
    }
}