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
//! worker fails, leaves no commit or leaves uncommitted files, the copy is
//! reset to the commit the step started from and the task is dropped; the
//! second time for the same task, the run stops. When update gives on_top
//! false, the run stops: it needs a person.
//!
//! The join thread takes [`Board::next_join`] and turns its entries into
//! commits (count, open, tip). Done joins the tasks and takes their entries
//! off the line; Conflict or Red fail the join and the files or the tail
//! become the report for the fix of the last task of that join; Blocked
//! stops the run.
//!
//! A write or a fix updates the line and a join replays it, so the two never
//! run on the same line at once: an agent marks itself busy when it takes a
//! write or a fix order and waits for the joins of its line to finish and
//! leave the line; the join thread waits for the agent to be idle before it
//! takes a join. An update never replays a commit that main already took.
//!
//! Stop means: no new orders, let running work end, and return with the
//! reason. The run also ends when nothing runs and nothing can start: every
//! task Joined, or some Stuck.

use std::path::Path;
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::hands::{Check, Hands, Joined};
use crate::{Agent, Board, Join, Order, State, Task};

/// What the model behind a pair does. The three calls block: the loop runs
/// them with the lock released.
pub trait Worker: Sync {
    /// Writes the task in the agent's copy.
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<(), String>;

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
    fn fix(&self, agent: Agent, copy: &Path, task: &Task, report: &str) -> Result<(), String>;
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
    /// The task the step is about.
    pub id: usize,
    /// The title of that task.
    pub title: String,
}

/// What the run ends with: the board, how many joins, reviews and fixes
/// ran, and the reason when the run stopped.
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
    /// The reason when the run stopped; None when it ran to its end.
    pub stopped: Option<String>,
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
    /// Per task: how many times its worker failed.
    fails: Vec<usize>,
    /// Per task: the report a fix starts from, left by a review or a join.
    reports: Vec<Option<String>>,
    /// How many threads are in a step now.
    running: usize,
    /// Why the run stopped.
    stop: Option<String>,
    joins: usize,
    reviews: usize,
    fixes: usize,
}

impl Shared {
    fn new(board: Board) -> Shared {
        let n = board.len();
        Shared {
            board,
            tips: [None, None],
            entries: [Vec::new(), Vec::new()],
            joins_running: [0, 0],
            busy: [false, false],
            fails: vec![0; n],
            reports: vec![None; n],
            running: 0,
            stop: None,
            joins: 0,
            reviews: 0,
            fixes: 0,
        }
    }

    /// How many commits the line of `agent` holds now.
    fn open_commits(&self, agent: Agent) -> usize {
        self.entries[agent.index()].iter().map(|(_, c)| *c).sum()
    }

    /// True when the run is over: nothing runs and nothing can start — every
    /// task Joined, or some Stuck, or no order is left.
    fn over(&self) -> bool {
        if self.running > 0 {
            return false;
        }
        if (0..self.board.len()).all(|t| self.board.state(t) == State::Joined) {
            return true;
        }
        if (0..self.board.len()).any(|t| self.board.state(t) == State::Stuck) {
            return true;
        }
        self.board.next(Agent::A) == Order::Wait
            && self.board.next(Agent::B) == Order::Wait
            && self.board.next_join().is_none()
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
}

/// What a write or a fix ended with.
enum Outcome {
    /// The worker committed: the new tip and what the commits touched.
    Ok {
        commits: usize,
        files: Vec<String>,
        head: String,
    },
    /// The worker failed, left no commit or left uncommitted files: the
    /// copy was reset to the commit the step started from.
    Bad(String),
    /// The hands broke in a way a retry cannot fix: the run stops.
    Fatal(String),
}

/// The name of an agent, in a reason or an event line.
fn word(agent: Agent) -> &'static str {
    match agent {
        Agent::A => "A",
        Agent::B => "B",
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
    let lock = Mutex::new(Shared::new(board));
    let cv = Condvar::new();
    thread::scope(|s| {
        s.spawn(|| agent_thread(Agent::A, hands, worker, &lock, &cv, &on_event));
        s.spawn(|| agent_thread(Agent::B, hands, worker, &lock, &cv, &on_event));
        s.spawn(|| join_thread(hands, checks, limit, &lock, &cv, &on_event));
    });
    // The scope joined all threads: the lock is free and no thread holds it.
    let Shared {
        board,
        joins,
        reviews,
        fixes,
        stop,
        ..
    } = lock.into_inner().expect("no thread is left to hold the lock");
    Ok(Summary {
        board,
        joins,
        reviews,
        fixes,
        stopped: stop,
    })
}

/// One agent thread: orders from the board, work from the worker.
fn agent_thread<E>(
    agent: Agent,
    hands: &Hands,
    worker: &dyn Worker,
    lock: &Mutex<Shared>,
    cv: &Condvar,
    on_event: &E,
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
                        st = cv
                            .wait_while(st, |st| {
                                st.stop.is_none()
                                    && !st.over()
                                    && st.board.next(agent) == Order::Wait
                            })
                            .expect("a thread panicked while holding the lock");
                    }
                    Order::Write(id) => {
                        st.board
                            .start(agent, Order::Write(id))
                            .expect("next gave this order");
                        st.running += 1;
                        // The step updates the line: no join of this line
                        // runs while the step does.
                        st.busy[agent.index()] = true;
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
                    id,
                    title: task.title.clone(),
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
                let outcome = write_or_fix(agent, hands, worker, &task, open, None, lock, cv);
                {
                    let mut st = lock.lock().unwrap();
                    st.running -= 1;
                    st.busy[agent.index()] = false;
                    match outcome {
                        Outcome::Ok {
                            commits,
                            files,
                            head,
                        } => {
                            st.entries[agent.index()].push((id, commits));
                            st.tips[agent.index()] = Some(head);
                            st.board
                                .written(id, files)
                                .expect("a Writing task closes");
                        }
                        Outcome::Bad(why) => fail(&mut st, agent, id, &task.title, &why),
                        Outcome::Fatal(why) => st.stop = Some(why),
                    }
                }
                on_event(&Event {
                    agent,
                    what: What::Write,
                    started: false,
                    id,
                    title: task.title,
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
                    id,
                    title: task.title.clone(),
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
                let outcome = write_or_fix(agent, hands, worker, &task, open, Some(&report), lock, cv);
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
                        Outcome::Bad(why) => fail(&mut st, agent, id, &task.title, &why),
                        Outcome::Fatal(why) => st.stop = Some(why),
                    }
                }
                on_event(&Event {
                    agent,
                    what: What::Fix,
                    started: false,
                    id,
                    title: task.title,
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
                    id,
                    title: task.title.clone(),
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
                    id,
                    title: task.title,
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
    let written = match report {
        Some(report) => worker.fix(agent, &copy, task, report),
        None => worker.write(agent, &copy, task),
    };
    if let Err(e) = written {
        let _ = hands.reset(agent, &start.commit);
        return Outcome::Bad(format!("the worker failed: {e}"));
    }
    let work = match hands.work(agent, &start.commit) {
        Ok(work) => work,
        Err(e) => {
            let _ = hands.reset(agent, &start.commit);
            return Outcome::Bad(format!("the work after the worker: {e}"));
        }
    };
    if work.commits == 0 {
        let _ = hands.reset(agent, &start.commit);
        return Outcome::Bad("the worker left no commit".to_string());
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

/// The job the join thread takes under the lock: the join and what its line
/// entries turn into.
struct Job {
    join: Join,
    /// The commits of the line now.
    open: usize,
    /// The tip of the line: the last commit its caller counted.
    tip: String,
    /// The first task of the join, for the event line.
    head: usize,
    title: String,
    /// The last task of the join: the one a failed join reports to.
    last: usize,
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
    loop {
        // Under the lock: check the stop, take the join and turn its line
        // entries into commits. The lock is released before the git runs.
        let job = {
            let mut st = lock.lock().unwrap();
            loop {
                if st.stop.is_some() || st.over() {
                    return;
                }
                match st.board.next_join() {
                    // next_join gives count >= 1, and the entries mirror the
                    // board's line, so both ends of the start are there.
                    Some(join) if st.busy[join.agent.index()] => {
                        // The agent is in a write or a fix step on this
                        // line: wait for it to end, then look again.
                        st = cv
                            .wait_while(st, |st| {
                                st.stop.is_none() && st.busy[join.agent.index()]
                            })
                            .expect("a thread panicked while holding the lock");
                    }
                    Some(join) => {
                        st.running += 1;
                        st.joins_running[join.agent.index()] += 1;
                        cv.notify_all();
                        let entries = &st.entries[join.agent.index()];
                        let (head, _) = entries[0];
                        let (last, _) = entries[join.count - 1];
                        let title = st.board.task(head).title.clone();
                        break Job {
                            join,
                            open: st.open_commits(join.agent),
                            tip: st.tips[join.agent.index()]
                                .clone()
                                .expect("a line with a join has a tip"),
                            head,
                            title,
                            last,
                        };
                    }
                    None => {
                        st = cv
                            .wait_while(st, |st| {
                                st.stop.is_none()
                                    && !st.over()
                                    && st.board.next_join().is_none()
                            })
                            .expect("a thread panicked while holding the lock");
                    }
                }
            }
        };
        // The join runs with the lock released.
        on_event(&Event {
            agent: job.join.agent,
            what: What::Join,
            started: true,
            id: job.head,
            title: job.title.clone(),
        });
        let result = hands.join(
            job.join.agent,
            job.join.count,
            job.open,
            &job.tip,
            checks,
            limit,
        );
        {
            let mut st = lock.lock().unwrap();
            st.running -= 1;
            st.joins_running[job.join.agent.index()] -= 1;
            match result {
                Ok(Joined::Done) => {
                    st.board
                        .joined(job.join)
                        .expect("a ToJoin start joins");
                    st.entries[job.join.agent.index()].drain(..job.join.count);
                    st.joins += 1;
                }
                Ok(Joined::Conflict(files)) => {
                    st.board
                        .join_failed(job.join)
                        .expect("a ToJoin start fails the join");
                    // The files become the report for the fix of the last
                    // task of that join.
                    st.reports[job.last] = Some(files.join(", "));
                }
                Ok(Joined::Red { tail, .. }) => {
                    st.board
                        .join_failed(job.join)
                        .expect("a ToJoin start fails the join");
                    // The tail becomes the report for the fix of the last
                    // task of that join.
                    st.reports[job.last] = Some(tail);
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
            agent: job.join.agent,
            what: What::Join,
            started: false,
            id: job.head,
            title: job.title,
        });
        cv.notify_all();
    }
}