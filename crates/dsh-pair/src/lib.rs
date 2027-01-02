//! dsh-pair — piece 12a: the rules two agents share while they work at the
//! same time, each in its own copy of the repo. The board only decides: no
//! git, no model, no files, no threads, no clock. The hands (piece 12b) obey
//! it.
//!
//! An *agent* is A or B. A *task* has an id (its place in the queue, from 0),
//! a title, the files it will touch, the lower ids it needs (usually none),
//! and whether it is reviewed. The *state* of a task runs Ready, Writing,
//! ToReview, Reviewing, ToFix, Fixing, ToJoin, Joined, Stuck. From Writing on
//! the task has a writer that does not change; it is *open* from Writing to
//! ToJoin. Two tasks are *tied* when they share a file or one needs the
//! other. Each agent has a *line*: the ids it finished writing, in order; a
//! fix adds the id again at the end. The line mirrors that agent's commits
//! that are not joined yet.
//!
//! [`Board::next`] gives one order per agent, the first rule that applies:
//!
//! 1. Fix(id): a task this agent wrote is ToFix.
//! 2. Review(id): a task the other agent wrote is ToReview.
//! 3. Write(id): among the Ready tasks the agent may write — a task tied to
//!    open tasks, all of them written by this agent, or a task tied to no
//!    open task — first one of the module where it wrote its last piece, then
//!    one of a module nobody has started, then any other, and within each the
//!    lowest id. A task whose proves partner this agent wrote falls to the
//!    end: it is taken only when nothing else is.
//! 4. Wait.
//!
//! A module is what the pieces share: the tasks that share a declared file,
//! directly or through other tasks, are one module, counting from 0 in the
//! order of their first task; the files [`Board::written`] adds later do not
//! change it. Nobody waits because of the module order: an agent with nothing
//! better takes a piece of the other's module.
//!
//! In 3 a Ready task is skipped when something it needs or proves is
//! Ready or Stuck, or when an older task that is Ready or Stuck shares a file
//! with it: tasks on the same file keep their order. The writer of a Stuck
//! task gets only Review or Wait. An agent that is writing, reviewing or
//! fixing gets Wait.
//!
//! A task that proves another (its tests) is offered to the agent that did
//! not write what it proves, and a proved task to the agent that did not
//! write its tests; the agent that wrote one side gets the other side only
//! when it has nothing else to write, so nobody is ever blocked by this rule.
//! The proved task never ties a proving task in 3 and 4: a proving task waits
//! while what it proves is Ready or Stuck, then is written and reviewed while
//! what it proves is still open. A proving task joins only after what it
//! proves has joined, or anywhere in the same join:
//! the order inside one join does not matter, because the checks run once at
//! the end ([`Board::next_joins`]). When no single line has a start, two
//! parts, one per line, that prove each other can join together.
//!
//! A join that could start now waits while both agents have work; it runs
//! as soon as one agent is idle — in no step and [`Board::next`] gives it
//! Wait — or a Ready task of another module is tied to a ToJoin task, so
//! another piece needs it ([`Board::join_waits`]). The pair loop's join
//! thread takes the longest start of both lines as two parts when both lines
//! have a start, and leaves out a line whose agent is busy.

pub mod args;
pub mod defaults;
pub mod direct;
pub mod hands;
pub mod kit;
pub mod pair;
pub mod plan;
pub mod replay;
pub mod checks;
pub mod events;
pub mod gocmd;
pub mod plancmd;
pub mod reportcmd;
pub mod runcmd;
pub mod serve_client;
pub mod states;
pub mod step;
pub mod wire;
pub mod worker;

/// One of the two agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Agent {
    A,
    B,
}

impl Agent {
    /// The other agent.
    pub fn other(self) -> Agent {
        match self {
            Agent::A => Agent::B,
            Agent::B => Agent::A,
        }
    }

    fn index(self) -> usize {
        match self {
            Agent::A => 0,
            Agent::B => 1,
        }
    }
}

/// The state of a task. From Writing on it has a writer that does not
/// change; it is open from Writing to ToJoin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Ready,
    Writing,
    ToReview,
    Reviewing,
    ToFix,
    Fixing,
    ToJoin,
    Joined,
    /// A piece the worker closed with nothing to change: terminal, never
    /// open and never on a line; it counts as done.
    NoChange,
    Stuck,
}

impl State {
    /// True from Writing to ToJoin.
    pub fn is_open(self) -> bool {
        matches!(
            self,
            State::Writing
                | State::ToReview
                | State::Reviewing
                | State::ToFix
                | State::Fixing
                | State::ToJoin
        )
    }
}

/// The order [`Board::next`] gives an agent. Wait means nothing to do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Fix(usize),
    Review(usize),
    Write(usize),
    Wait,
}

impl Order {
    /// The task the order is about, if any.
    pub fn task(self) -> Option<usize> {
        match self {
            Order::Fix(id) | Order::Review(id) | Order::Write(id) => Some(id),
            Order::Wait => None,
        }
    }
}

/// One task of the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub id: usize,
    pub title: String,
    /// The files the task will touch. [`Board::written`] adds what it really
    /// touched.
    pub files: Vec<String>,
    /// Lower ids that must exist before this task.
    pub needs: Vec<usize>,
    /// Whether the other agent reviews it after it is written.
    pub review: bool,
    /// The id of the task whose code this task tests, set by
    /// [`Board::set_proves`]; none by default.
    pub proves: Option<usize>,
}

/// A join: the first `count` entries of one agent's line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Join {
    pub agent: Agent,
    pub count: usize,
}

/// Why a call did not fit the board; it carries the task id and its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardError {
    /// add: the need is not a lower id.
    Need(usize),
    /// set_proves: the proved task is not a lower id.
    Prove(usize),
    /// The task is in this state and the call does not fit it.
    State { id: usize, state: State },
    /// start was given Wait, which cannot be started.
    Wait,
}

/// The board: every task with its state and writer, and one line per agent.
#[derive(Debug, Clone, Default)]
pub struct Board {
    tasks: Vec<Task>,
    states: Vec<State>,
    writers: Vec<Option<Agent>>,
    lines: [Vec<usize>; 2],
    /// How many times each task failed a join.
    join_fails: Vec<usize>,
    /// The files each task declared when it was added; [`Board::module`]
    /// reads them, and [`Board::written`] never touches them.
    declared: Vec<Vec<String>>,
    /// The module of every task, recomputed at every add.
    modules: Vec<usize>,
}

impl Board {
    /// An empty board.
    pub fn new() -> Board {
        Board::default()
    }

    /// Adds a task with the next id. Err when a need is not a lower id.
    pub fn add(
        &mut self,
        title: &str,
        files: Vec<String>,
        needs: Vec<usize>,
        review: bool,
    ) -> Result<usize, BoardError> {
        let id = self.tasks.len();
        if let Some(&bad) = needs.iter().find(|n| **n >= id) {
            return Err(BoardError::Need(bad));
        }
        self.tasks.push(Task {
            id,
            title: title.to_string(),
            files: files.clone(),
            needs,
            review,
            proves: None,
        });
        self.states.push(State::Ready);
        self.writers.push(None);
        self.join_fails.push(0);
        self.declared.push(files);
        self.recompute_modules();
        Ok(id)
    }

    /// The module of a task: the tasks that share a declared file, directly
    /// or through other tasks, are one module. Modules count from 0, in the
    /// order of their first task. The files [`Board::written`] adds later
    /// do not change it.
    pub fn module(&self, id: usize) -> usize {
        self.modules[id]
    }

    /// Recomputes the module of every task from the declared files: a task
    /// joins the component of a task it shares a file with. The component
    /// of the lowest id not yet numbered takes the next number, so the
    /// modules count from 0 in the order of their first task.
    fn recompute_modules(&mut self) {
        let n = self.tasks.len();
        let mut modules = vec![usize::MAX; n];
        let mut count = 0usize;
        for start in 0..n {
            if modules[start] != usize::MAX {
                continue;
            }
            modules[start] = count;
            let mut stack = vec![start];
            while let Some(t) = stack.pop() {
                for u in 0..n {
                    if modules[u] != usize::MAX {
                        continue;
                    }
                    let shares = self.declared[t]
                        .iter()
                        .any(|f| self.declared[u].iter().any(|g| f == g));
                    if shares {
                        modules[u] = count;
                        stack.push(u);
                    }
                }
            }
            count += 1;
        }
        self.modules = modules;
    }

    /// Sets the task `id` proves: the id of the task whose code it tests.
    /// Err when `by` is not a lower id. [`Board::add`] stays as it is and
    /// leaves proves none.
    pub fn set_proves(&mut self, id: usize, by: usize) -> Result<(), BoardError> {
        if by >= id {
            return Err(BoardError::Prove(by));
        }
        self.tasks[id].proves = Some(by);
        Ok(())
    }

    pub fn task(&self, id: usize) -> &Task {
        &self.tasks[id]
    }

    pub fn state(&self, id: usize) -> State {
        self.states[id]
    }

    pub fn writer(&self, id: usize) -> Option<Agent> {
        self.writers[id]
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// The line of one agent: the ids it finished writing, in order.
    pub fn line(&self, agent: Agent) -> &[usize] {
        &self.lines[agent.index()]
    }

    /// The order `agent` takes now: the first rule that applies; the write
    /// rule goes by module — the module of the last piece, then a module
    /// nobody has started, then any other — and within each the lowest id.
    /// Wait when nothing applies.
    pub fn next(&self, agent: Agent) -> Order {
        // An agent that is writing, reviewing or fixing gets Wait.
        if self.busy(agent) {
            return Order::Wait;
        }
        // The writer of a Stuck task gets only Review or Wait.
        let stuck = (0..self.tasks.len()).any(|t| {
            self.states[t] == State::Stuck && self.writers[t] == Some(agent)
        });
        // 1. Fix: a task this agent wrote is ToFix.
        if !stuck
            && let Some(id) = self.lowest(|t| {
                self.states[t] == State::ToFix && self.writers[t] == Some(agent)
            })
        {
            return Order::Fix(id);
        }
        // 2. Review: a task the other agent wrote is ToReview.
        if let Some(id) = self.lowest(|t| {
            self.states[t] == State::ToReview && self.writers[t] == Some(agent.other())
        }) {
            return Order::Review(id);
        }
        if stuck {
            return Order::Wait;
        }
        // 3 and 4 over the Ready tasks: a task the agent may write is tied to
        // open tasks, all of them written by this agent, or tied to no open
        // task. A proves partner never ties a task. The agent that wrote one
        // side of the proves relation of a task gets that task only when it
        // has nothing else to write: the last group of the written scan takes
        // the ones it wrote for. Within the groups the write goes by module:
        // first the module where this agent wrote its last piece, then a
        // module nobody has started, then any other — an agent with nothing
        // better takes a piece of the other's module rather than wait — and
        // within each the lowest id.
        let last_module = self.lines[agent.index()]
            .last()
            .map(|id| self.modules[*id]);
        let mut started = vec![false; self.modules.iter().copied().max().map_or(0, |m| m + 1)];
        for t in 0..self.tasks.len() {
            if self.writers[t].is_some() {
                started[self.modules[t]] = true;
            }
        }
        let mut groups: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut written_groups: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for t in 0..self.tasks.len() {
            if self.states[t] != State::Ready || self.blocked(t) {
                continue;
            }
            let open: Vec<usize> = self
                .tied(t)
                .into_iter()
                .filter(|u| self.states[*u].is_open() && self.proves_partner(t) != Some(*u))
                .collect();
            if !open.is_empty() && !open.iter().all(|u| self.writers[*u] == Some(agent)) {
                continue;
            }
            let written = self.proves_partner(t).is_some_and(|u| self.writers[u] == Some(agent));
            let group = if last_module == Some(self.modules[t]) {
                0
            } else if !started[self.modules[t]] {
                1
            } else {
                2
            };
            if written {
                written_groups[group].push(t);
            } else {
                groups[group].push(t);
            }
        }
        for g in groups.iter().chain(written_groups.iter()) {
            if let Some(&id) = g.first() {
                return Order::Write(id);
            }
        }
        Order::Wait
    }

    /// Starts the order when `next` gives that same order now, and nothing
    /// else. Write makes this agent the writer of the task; Review and Fix
    /// keep the writer that is.
    pub fn start(&mut self, agent: Agent, order: Order) -> Result<(), BoardError> {
        let id = match order.task() {
            Some(id) => id,
            None => return Err(BoardError::Wait),
        };
        if self.next(agent) != order {
            return Err(BoardError::State {
                id,
                state: self.states[id],
            });
        }
        match order {
            Order::Write(id) => {
                self.states[id] = State::Writing;
                self.writers[id] = Some(agent);
            }
            Order::Review(id) => self.states[id] = State::Reviewing,
            Order::Fix(id) => self.states[id] = State::Fixing,
            Order::Wait => {}
        }
        Ok(())
    }

    /// Starts `id` as an early write of `agent`: the piece is Ready and
    /// nobody has started it, and it becomes Writing with this agent the
    /// writer. The base of the early write — what the piece is built on —
    /// is kept by the pair, not here.
    pub fn start_early(&mut self, agent: Agent, id: usize) -> Result<(), BoardError> {
        if self.states[id] != State::Ready {
            return Err(BoardError::State {
                id,
                state: self.states[id],
            });
        }
        self.states[id] = State::Writing;
        self.writers[id] = Some(agent);
        Ok(())
    }

    /// Closes a writing: the files also get what it really touched, the id
    /// goes to the end of its writer's line, and the task is ToReview, or
    /// ToJoin when review is false.
    pub fn written(&mut self, id: usize, touched: Vec<String>) -> Result<(), BoardError> {
        if self.states[id] != State::Writing {
            return Err(BoardError::State {
                id,
                state: self.states[id],
            });
        }
        for file in touched {
            if !self.tasks[id].files.contains(&file) {
                self.tasks[id].files.push(file);
            }
        }
        self.push_to_line(id);
        self.states[id] = if self.tasks[id].review {
            State::ToReview
        } else {
            State::ToJoin
        };
        Ok(())
    }

    /// Closes a writing with nothing to change: the task is NoChange, a
    /// terminal state; it goes to no line and its files stay as declared.
    /// The writer stays: the piece had one.
    pub fn no_change(&mut self, id: usize) -> Result<(), BoardError> {
        if self.states[id] != State::Writing {
            return Err(BoardError::State {
                id,
                state: self.states[id],
            });
        }
        self.states[id] = State::NoChange;
        Ok(())
    }

    /// Closes a review that ran: ToFix when it found faults, else ToJoin.
    pub fn reviewed(&mut self, id: usize, faults: bool) -> Result<(), BoardError> {
        if self.states[id] != State::Reviewing {
            return Err(BoardError::State {
                id,
                state: self.states[id],
            });
        }
        self.states[id] = if faults { State::ToFix } else { State::ToJoin };
        Ok(())
    }

    /// Closes a fix: the id goes again to the end of its writer's line, and
    /// the task is ToJoin. There is no second review: the join runs every
    /// test.
    pub fn fixed(&mut self, id: usize) -> Result<(), BoardError> {
        if self.states[id] != State::Fixing {
            return Err(BoardError::State {
                id,
                state: self.states[id],
            });
        }
        self.push_to_line(id);
        self.states[id] = State::ToJoin;
        Ok(())
    }

    /// The joins to run now, as a list of parts, at most one per line. When a
    /// line has a start it is that one part, exactly as [`Board::next_join`]
    /// gives; only when no line has a start are two parts looked for, one per
    /// line, that prove each other. A normal join is a list of one part.
    pub fn next_joins(&self) -> Option<Vec<Join>> {
        let starts = [
            longest_start(&self.lines[0], &self.states, &self.tasks),
            longest_start(&self.lines[1], &self.states, &self.tasks),
        ];
        match starts {
            [0, 0] => self.two_parts(),
            [ka, 0] => Some(vec![Join {
                agent: Agent::A,
                count: ka,
            }]),
            [0, kb] => Some(vec![Join {
                agent: Agent::B,
                count: kb,
            }]),
            [ka, kb] => {
                let agent = if self.lines[0][0] <= self.lines[1][0] {
                    Agent::A
                } else {
                    Agent::B
                };
                Some(vec![Join {
                    agent,
                    count: if agent == Agent::A { ka } else { kb },
                }])
            }
        }
    }

    /// True when a join that could start now must wait: both agents have work
    /// — each is in a step or [`Board::next`] gives it an order — and no
    /// Ready task is tied to a ToJoin task of a different module, so no
    /// other piece needs it. The join runs as soon as one agent is idle — in
    /// no step and [`Board::next`] gives it Wait — or a Ready task of another
    /// module is tied to a ToJoin task. It never waits when no agent is in a
    /// step and no agent can start one.
    pub fn join_waits(&self) -> bool {
        let idle = [Agent::A, Agent::B]
            .into_iter()
            .any(|agent| !self.busy(agent) && self.next(agent) == Order::Wait);
        if idle {
            return false;
        }
        // A Ready task tied to a ToJoin task of a different module: another
        // piece needs it, so the join of that task runs now.
        !(0..self.tasks.len()).any(|t| {
            self.states[t] == State::Ready
                && self.tied(t).iter().any(|u| {
                    self.states[*u] == State::ToJoin && self.modules[*u] != self.modules[t]
                })
        })
    }

    /// Keeps its signature: the single part of [`Board::next_joins`], or None
    /// when only a two-part join is possible or none is.
    pub fn next_join(&self) -> Option<Join> {
        match self.next_joins()? {
            parts if parts.len() == 1 => Some(parts[0]),
            _ => None,
        }
    }

    /// Two parts, one per line, that join together: a start of each line with
    /// at least one entry, every task ToJoin, no id repeated after its start
    /// in its line, and every proving task has what it proves Joined or in
    /// either part. The pair with the fewest entries in total, the part whose
    /// first id is lower put first.
    fn two_parts(&self) -> Option<Vec<Join>> {
        let mut best: Option<(usize, usize, usize)> = None; // (total, ka, kb)
        for ka in 1..=self.lines[0].len() {
            if !self.part_ok(Agent::A, ka) {
                continue;
            }
            for kb in 1..=self.lines[1].len() {
                if !self.part_ok(Agent::B, kb) || !self.pair_ok(ka, kb) {
                    continue;
                }
                let total = ka + kb;
                if best.map(|(t, _, _)| total < t).unwrap_or(true) {
                    best = Some((total, ka, kb));
                }
            }
        }
        let (_, ka, kb) = best?;
        let a = Join {
            agent: Agent::A,
            count: ka,
        };
        let b = Join {
            agent: Agent::B,
            count: kb,
        };
        // The part whose first id is lower goes first.
        if self.lines[0][0] <= self.lines[1][0] {
            Some(vec![a, b])
        } else {
            Some(vec![b, a])
        }
    }

    /// True when the first `count` entries of the agent's line are a part: all
    /// ToJoin and no id of the part again after it in the line.
    fn part_ok(&self, agent: Agent, count: usize) -> bool {
        let line = &self.lines[agent.index()];
        line[..count].iter().all(|id| self.states[*id] == State::ToJoin)
            && !line[count..].iter().any(|id| line[..count].contains(id))
    }

    /// True when every proving task of the two parts has what it proves Joined
    /// or in either part.
    fn pair_ok(&self, ka: usize, kb: usize) -> bool {
        let a = &self.lines[0][..ka];
        let b = &self.lines[1][..kb];
        a.iter().chain(b.iter()).all(|id| match self.tasks[*id].proves {
            None => true,
            Some(n) => self.states[n] == State::Joined || a.contains(&n) || b.contains(&n),
        })
    }

    /// Joins the tasks of the join and takes their entries off the line,
    /// which may have grown since. Err when a task of the start is no longer
    /// ToJoin.
    pub fn joined(&mut self, join: Join) -> Result<(), BoardError> {
        self.joined_parts(&[join])
    }

    /// Joins the tasks of every part and takes their entries off the lines,
    /// which may have grown since. Err when a task of a start is no longer
    /// ToJoin.
    pub fn joined_parts(&mut self, parts: &[Join]) -> Result<(), BoardError> {
        for join in parts {
            // The line can only have grown since the join was taken, so its
            // first `count` entries are still the tasks of the join.
            debug_assert!(join.count <= self.lines[join.agent.index()].len());
            let mut ids = Vec::with_capacity(join.count);
            for i in 0..join.count {
                let id = self.lines[join.agent.index()][i];
                if self.states[id] != State::ToJoin {
                    return Err(BoardError::State {
                        id,
                        state: self.states[id],
                    });
                }
                ids.push(id);
            }
            self.lines[join.agent.index()].drain(..join.count);
            for id in ids {
                self.states[id] = State::Joined;
            }
        }
        Ok(())
    }

    /// A join failed: the last task of that start goes to ToFix, or to
    /// Stuck on its second failure. The other tasks of the start stay ToJoin.
    pub fn join_failed(&mut self, join: Join) -> Result<(), BoardError> {
        self.join_failed_parts(&[join]).map(|_| ())
    }

    /// A join failed: only one task takes it, to ToFix or to Stuck on its
    /// second failure, and the others stay ToJoin. For one part it is the
    /// last task of the start, as before; for two parts it is the last
    /// proving task of the parts. Returns the task that takes the failure.
    pub fn join_failed_parts(&mut self, parts: &[Join]) -> Result<usize, BoardError> {
        let target = if parts.len() == 1 {
            let join = &parts[0];
            debug_assert!(join.count >= 1);
            self.lines[join.agent.index()][join.count - 1]
        } else {
            let mut ids = Vec::new();
            for join in parts {
                ids.extend_from_slice(&self.lines[join.agent.index()][..join.count]);
            }
            ids.iter()
                .rev()
                .find(|id| self.tasks[**id].proves.is_some())
                .copied()
                .unwrap_or_else(|| *ids.last().expect("a join carries a task"))
        };
        if self.states[target] != State::ToJoin {
            return Err(BoardError::State {
                id: target,
                state: self.states[target],
            });
        }
        self.join_fails[target] += 1;
        self.states[target] = if self.join_fails[target] == 1 {
            State::ToFix
        } else {
            State::Stuck
        };
        Ok(target)
    }

    /// A person fixed a Stuck task in its writer's copy: the same as
    /// [`Board::fixed`].
    pub fn resolved(&mut self, id: usize) -> Result<(), BoardError> {
        if self.states[id] != State::Stuck {
            return Err(BoardError::State {
                id,
                state: self.states[id],
            });
        }
        self.push_to_line(id);
        self.states[id] = State::ToJoin;
        Ok(())
    }

    /// The session of `agent` died: its Writing goes back to Ready without
    /// writer, its Reviewing to ToReview, its Fixing to ToFix.
    pub fn dropped(&mut self, agent: Agent) {
        for t in 0..self.tasks.len() {
            match self.states[t] {
                State::Writing if self.writers[t] == Some(agent) => {
                    self.states[t] = State::Ready;
                    self.writers[t] = None;
                }
                // The reviewer of a task is the agent that did not write it.
                State::Reviewing if self.writers[t] == Some(agent.other()) => {
                    self.states[t] = State::ToReview;
                }
                State::Fixing if self.writers[t] == Some(agent) => {
                    self.states[t] = State::ToFix;
                }
                _ => {}
            }
        }
    }

    /// True when this agent is writing, reviewing or fixing now.
    fn busy(&self, agent: Agent) -> bool {
        (0..self.tasks.len()).any(|t| match self.states[t] {
            State::Writing | State::Fixing => self.writers[t] == Some(agent),
            State::Reviewing => self.writers[t] == Some(agent.other()),
            _ => false,
        })
    }

    /// The lowest task id whose predicate holds.
    fn lowest(&self, pred: impl Fn(usize) -> bool) -> Option<usize> {
        (0..self.tasks.len()).find(|t| pred(*t))
    }

    /// True when a Ready task must wait: something it needs or proves is
    /// Ready or Stuck — a proving task waits for the code it tests to start,
    /// never written ahead of it — or an older task that is Ready or Stuck
    /// shares a file with it, so tasks on the same file keep their order.
    fn blocked(&self, id: usize) -> bool {
        let task = &self.tasks[id];
        if task
            .needs
            .iter()
            .chain(task.proves.iter())
            .any(|n| matches!(self.states[*n], State::Ready | State::Stuck))
        {
            return true;
        }
        (0..id).any(|u| {
            matches!(self.states[u], State::Ready | State::Stuck)
                && self.tasks[u]
                    .files
                    .iter()
                    .any(|f| task.files.contains(f))
        })
    }

    /// The tasks tied to `id`: they share a file or one needs the other.
    fn tied(&self, id: usize) -> Vec<usize> {
        (0..self.tasks.len())
            .filter(|u| {
                *u != id
                    && (self.tasks[*u]
                        .files
                        .iter()
                        .any(|f| self.tasks[id].files.contains(f))
                        || self.tasks[id].needs.contains(u)
                        || self.tasks[*u].needs.contains(&id))
            })
            .collect()
    }

    /// The proves partner of `id`: the task it proves, or the task that
    /// proves it. A plan never gives a task both roles.
    fn proves_partner(&self, id: usize) -> Option<usize> {
        if let Some(n) = self.tasks[id].proves {
            return Some(n);
        }
        (0..self.tasks.len()).find(|u| self.tasks[*u].proves == Some(id))
    }

    fn push_to_line(&mut self, id: usize) {
        let writer = self.writers[id].expect("a written task has a writer");
        self.lines[writer.index()].push(id);
    }
}

/// The longest start of the line where every task is ToJoin, no id appears
/// again after the start, and a proving task has what it proves Joined or
/// anywhere in the start: the order inside one join does not matter, because
/// the checks run once at the end.
fn longest_start(line: &[usize], states: &[State], tasks: &[Task]) -> usize {
    (0..=line.len())
        .filter(|&count| {
            line[..count].iter().all(|id| states[*id] == State::ToJoin)
                && !line[count..]
                    .iter()
                    .any(|id| line[..count].contains(id))
                && line[..count].iter().all(|id| match tasks[*id].proves {
                    None => true,
                    Some(n) => states[n] == State::Joined || line[..count].contains(&n),
                })
        })
        .max()
        .unwrap_or(0)
}