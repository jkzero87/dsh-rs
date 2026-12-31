//! The pair loop on small temp repos with a scripted worker: the four
//! tests of piece 12b — three tasks with two on one file, a review with a
//! fault, a check that fails once, and a worker that fails twice.

use dsh_pair::hands::{Check, Hands};
use dsh_pair::pair::{Event, What, Worker, run};
use dsh_pair::{Agent, Board, State, Task};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

/// A temp folder, removed when the test ends.
struct Temp {
    root: PathBuf,
}

impl Temp {
    fn new(name: &str) -> Temp {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "dsh-pair-pair-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Temp { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Runs git in `dir`; panics when it fails, and carries its stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("cannot run git in {}: {e}", dir.display()));
    assert!(
        out.status.success(),
        "git {args:?} in {} failed: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A small repo on branch main with an initial commit, identity set.
fn repo(t: &Temp, name: &str) -> PathBuf {
    let dir = t.path(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    identity(&dir);
    std::fs::write(dir.join("README.md"), "# repo\n").unwrap();
    git(&dir, &["add", "README.md"]);
    git(&dir, &["commit", "-qm", "base"]);
    dir
}

/// The git identity every test repo needs.
fn identity(dir: &Path) {
    git(dir, &["config", "user.name", "tester"]);
    git(dir, &["config", "user.email", "tester@example.com"]);
}

/// Appends a line to `file` in `dir`, then stages and commits it: the
/// scripted worker always leaves exactly one commit.
fn append(dir: &Path, file: &str, line: &str) {
    let path = dir.join(file);
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    text.push_str(line);
    std::fs::write(&path, text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-qm", line.trim()]);
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// The main repo and the hands every test of this file starts from: the
/// main repo on branch main, the three copies with their identity set.
fn setup(t: &Temp) -> (PathBuf, Hands) {
    let main_repo = repo(t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for dir in [
        hands.copy(Agent::A),
        hands.copy(Agent::B),
        home.join("join"),
    ] {
        identity(&dir);
    }
    (main_repo, hands)
}

/// An event sink: the events it keeps, and the sink itself.
fn events() -> (Arc<Mutex<Vec<Event>>>, impl Fn(&Event) + Sync) {
    let keep = Arc::new(Mutex::new(Vec::new()));
    let sink = {
        let keep = Arc::clone(&keep);
        move |e: &Event| keep.lock().unwrap().push(e.clone())
    };
    (keep, sink)
}

/// The scripted worker: how many calls of each task fail, what a review
/// answers, and everything it saw — agent, what, task id, and a detail
/// (the diff for a review, the report for a fix).
struct Script {
    fails: Mutex<Vec<usize>>,
    verdicts: Vec<Option<String>>,
    saw: Mutex<Vec<(Agent, What, usize, String)>>,
}

impl Script {
    fn new(tasks: usize) -> Script {
        Script {
            fails: Mutex::new(vec![0; tasks]),
            verdicts: vec![None; tasks],
            saw: Mutex::new(Vec::new()),
        }
    }

    /// True when this call must fail: the per task count goes down.
    fn take_fail(&self, id: usize) -> bool {
        let mut fails = self.fails.lock().unwrap();
        if fails[id] > 0 {
            fails[id] -= 1;
            true
        } else {
            false
        }
    }

    fn note(&self, agent: Agent, what: What, id: usize, detail: String) {
        self.saw.lock().unwrap().push((agent, what, id, detail));
    }

    /// The calls of one kind for one task, in order.
    fn calls(&self, what: What, id: usize) -> Vec<(Agent, String)> {
        self.saw
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, w, i, _)| *w == what && *i == id)
            .map(|(a, _, _, d)| (*a, d.clone()))
            .collect()
    }
}

impl Worker for Script {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<String, String> {
        if self.take_fail(task.id) {
            return Err("scripted failure".into());
        }
        self.note(agent, What::Write, task.id, String::new());
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(
        &self,
        agent: Agent,
        _copy: &Path,
        task: &Task,
        diff: &str,
    ) -> Result<Option<String>, String> {
        self.note(agent, What::Review, task.id, diff.to_string());
        Ok(self.verdicts[task.id].clone())
    }

    fn fix(&self, agent: Agent, copy: &Path, task: &Task, report: &str) -> Result<String, String> {
        if self.take_fail(task.id) {
            return Err("scripted failure".into());
        }
        self.note(agent, What::Fix, task.id, report.to_string());
        append(
            copy,
            &task.files[0],
            &format!("{} fixed by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }
}

#[test]
fn three_tasks_two_on_the_same_file_all_join_and_nobody_reviews_its_own() {
    let t = Temp::new("three-tasks");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], true).unwrap();
    board.add("one again", vec!["one.txt".into()], vec![], true).unwrap();
    let script = Script::new(3);
    let (_saw, on_event) = events();
    let summary = run(
        &hands,
        board,
        &script,
        &[],
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    // All three tasks joined.
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert!(summary.joins >= 1, "no join ran");
    // Both agents worked: the writers are not one agent.
    let writers: Vec<_> = (0..3).map(|id| summary.board.writer(id)).collect();
    assert!(writers.contains(&Some(Agent::A)), "writers: {writers:?}");
    assert!(writers.contains(&Some(Agent::B)), "writers: {writers:?}");
    // Nobody reviewed its own: every review is of a task its writer did
    // not write, and each task was written once.
    for id in 0..3 {
        for (agent, _) in script.calls(What::Review, id) {
            assert_ne!(
                agent,
                summary.board.writer(id).expect("a reviewed task has a writer"),
                "task {id} was reviewed by its own writer"
            );
        }
    }
    let written: Vec<usize> = (0..3)
        .map(|id| script.calls(What::Write, id).len())
        .collect();
    assert_eq!(written, vec![1, 1, 1], "writes per task: {written:?}");
    // The file both tasks share has both lines in main.
    let text = read(&main_repo.join("one.txt"));
    assert!(text.contains("0 written"), "one.txt was: {text}");
    assert!(text.contains("2 written"), "one.txt was: {text}");
}

#[test]
fn a_review_with_a_fault_sends_the_report_to_the_fix_and_main_gets_both_commits() {
    let t = Temp::new("review-fault");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], true).unwrap();
    let mut script = Script::new(1);
    script.verdicts[0] = Some("fault: the line is not indented".into());
    let base = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let (_saw, on_event) = events();
    let summary = run(
        &hands,
        board,
        &script,
        &[],
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined);
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.reviews, 1);
    assert_eq!(summary.fixes, 1);
    assert_eq!(summary.joins, 1);
    // The fix got the report the review left.
    let fixes = script.calls(What::Fix, 0);
    assert_eq!(fixes.len(), 1, "fixes: {fixes:?}");
    assert_eq!(fixes[0].1, "fault: the line is not indented");
    // The review saw the diff of the write.
    let reviews = script.calls(What::Review, 0);
    assert_eq!(reviews.len(), 1, "reviews: {reviews:?}");
    assert!(reviews[0].1.contains("one.txt"), "diff was: {}", reviews[0].1);
    // Main got both commits: the write and the fix.
    let count = git(
        &main_repo,
        &["rev-list", "--count", &format!("{base}..HEAD")],
    )
    .trim()
    .parse::<usize>()
    .unwrap();
    assert_eq!(count, 2, "main took {count} commits");
    let text = read(&main_repo.join("one.txt"));
    assert!(text.contains("written"), "one.txt was: {text}");
    assert!(text.contains("fixed"), "one.txt was: {text}");
}

#[test]
fn a_check_that_fails_once_gives_its_tail_to_the_fix_then_it_joins() {
    let t = Temp::new("check-fails-once");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let script = Script::new(1);
    let (_saw, on_event) = events();
    // The check fails the first time it runs and passes the second: a
    // counter file outside the join copy, which the join cleans each time.
    let counter = t.root.join("counter");
    let check = Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "if [ -f {} ]; then echo check passed; exit 0; \
                 else touch {}; echo 'check failed on purpose' >&2; exit 1; fi",
                counter.display(),
                counter.display()
            ),
        ],
        paths: vec![],
    };
    let base = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let summary = run(
        &hands,
        board,
        &script,
        std::slice::from_ref(&check),
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined);
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.fixes, 1);
    assert_eq!(summary.joins, 1, "only the second join was Done");
    // The fix got the tail of the failed check.
    let fixes = script.calls(What::Fix, 0);
    assert_eq!(fixes.len(), 1, "fixes: {fixes:?}");
    assert!(
        fixes[0].1.contains("check failed on purpose"),
        "report was: {}",
        fixes[0].1
    );
    // Main got the write and the fix.
    let count = git(
        &main_repo,
        &["rev-list", "--count", &format!("{base}..HEAD")],
    )
    .trim()
    .parse::<usize>()
    .unwrap();
    assert_eq!(count, 2, "main took {count} commits");
}

#[test]
fn a_worker_that_fails_twice_on_a_task_stops_the_run_without_hanging() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let t = Temp::new("fails-twice");
        let (main_repo, hands) = setup(&t);
        let mut board = Board::new();
        board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
        let base = git(&main_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let script = Script::new(1);
        // The write of task 0 always fails.
        script.fails.lock().unwrap()[0] = 100;
        let summary = run(&hands, board, &script, &[], Duration::from_secs(60), |_| {}).unwrap();
        // Main never moved: no join ran.
        let head = git(&main_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        tx.send((summary, base, head)).unwrap();
    });
    let (summary, base, head) = match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(v) => v,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("the run did not end in 60s"),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the run thread died"),
    };
    assert_eq!(head, base, "main moved");
    assert_eq!(summary.board.state(0), State::Ready, "task 0");
    let stopped = summary.stopped.expect("the run did not stop");
    assert!(
        stopped.contains("failed twice on task 0"),
        "reason was: {stopped}"
    );
}

/// A worker whose write answers the given text and commits nothing: the
/// no-commit reason names the last non-empty line of the answer.
struct NoCommitWorker {
    answer: String,
}

impl Worker for NoCommitWorker {
    fn write(&self, _agent: Agent, _copy: &Path, _task: &Task) -> Result<String, String> {
        Ok(self.answer.clone())
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// The run of a [`NoCommitWorker`] on one task, in its own thread, with the
/// channel of the fails-twice test: a hang cannot block the suite.
fn no_commit_run(answer: String, name: &'static str) -> String {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let t = Temp::new(name);
        let (_main_repo, hands) = setup(&t);
        let mut board = Board::new();
        board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
        let worker = NoCommitWorker { answer };
        let summary = run(&hands, board, &worker, &[], Duration::from_secs(60), |_| {}).unwrap();
        tx.send(summary).unwrap();
    });
    let summary = match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(v) => v,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("the run did not end in 60s"),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the run thread died"),
    };
    summary.stopped.expect("the run did not stop")
}

#[test]
fn the_no_commit_reason_names_the_whole_answer() {
    let stopped = no_commit_run(
        "all set, nothing to commit\n".to_string(),
        "no-commit-short",
    );
    assert!(
        stopped.contains("the worker left no commit; it said: all set, nothing to commit"),
        "reason was: {stopped}"
    );
}

#[test]
fn the_no_commit_reason_keeps_three_lines_on_one_line() {
    let stopped = no_commit_run(
        "one\ntwo\nthree\n".to_string(),
        "no-commit-three-lines",
    );
    assert!(
        stopped.contains("the worker left no commit; it said: one two three"),
        "reason was: {stopped}"
    );
}

#[test]
fn the_no_commit_reason_carries_only_300_characters_of_a_long_answer() {
    let stopped = no_commit_run(format!("first line\n{}", "x".repeat(400)), "no-commit-long");
    // "first line " is 11 characters, so the cut leaves 289 x's.
    assert!(
        stopped.contains(&format!("it said: first line {}", "x".repeat(289))),
        "reason was: {stopped}"
    );
    assert!(
        !stopped.contains(&"x".repeat(301)),
        "the reason carries more than 300 characters: {stopped}"
    );
}

#[test]
fn the_no_commit_reason_stays_when_the_answer_has_no_line() {
    let stopped = no_commit_run("\n   \n".to_string(), "no-commit-empty");
    assert!(
        stopped.contains("the worker left no commit"),
        "reason was: {stopped}"
    );
    assert!(
        !stopped.contains("it said"),
        "the reason names an empty answer: {stopped}"
    );
}

#[test]
fn the_no_commit_reason_puts_ask_and_left_lines_first_whole() {
    // 500 characters of prose: enough to be cut when it comes last, so the
    // ASK: and LEFT: lines must be moved before it to stay whole.
    let prose = "word ".repeat(100);
    let stopped = no_commit_run(
        format!("{prose}\nASK: may I change the fake server?\nLEFT: the docs\n"),
        "no-commit-ask-left",
    );
    assert!(
        stopped.contains("ASK: may I change the fake server?"),
        "reason was: {stopped}"
    );
    assert!(
        stopped.contains("LEFT: the docs"),
        "reason was: {stopped}"
    );
    let ask_at = stopped.find("ASK:").expect("no ASK line in the reason");
    let prose_at = stopped
        .find("word word")
        .expect("no prose in the reason");
    assert!(
        ask_at < prose_at,
        "the ASK line does not come before the rest of the summary: {stopped}"
    );
}

/// A gate that opens once: waiters block on the event, never on time; the
/// limit only keeps a broken run from hanging the test.
struct Gate {
    mu: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn new() -> Gate {
        Gate {
            mu: Mutex::new(false),
            cv: Condvar::new(),
        }
    }
    fn open(&self) {
        *self.mu.lock().unwrap() = true;
        self.cv.notify_all();
    }
    /// Waits until the gate is open; false when the limit came first.
    fn wait(&self, limit: Duration) -> bool {
        let mut g = self.mu.lock().unwrap();
        let deadline = Instant::now() + limit;
        while !*g {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (g2, res) = self.cv.wait_timeout(g, deadline - now).unwrap();
            g = g2;
            if res.timed_out() && !*g {
                return false;
            }
        }
        true
    }
}

/// The worker of the join-window test. The two tasks share one file, so the
/// board keeps them on the same agent's line. The review of task 0 waits for
/// the write of task 1 to start, so task 0 turns ToJoin only once the agent
/// is busy. The write of task 1 waits for the join of task 0 to end.
struct JoinWindow {
    review_gate: Arc<Gate>,
    join_done: Arc<Gate>,
    /// The outcome of the first write of task 1: Some(true) when the join of
    /// task 0 ended before the 10s limit.
    first: Mutex<Option<bool>>,
}

impl Worker for JoinWindow {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<String, String> {
        if task.id == 1 {
            let first = self.first.lock().unwrap().is_none();
            if first {
                let got = self.join_done.wait(Duration::from_secs(10));
                *self.first.lock().unwrap() = Some(got);
                if !got {
                    return Err("the join of task 0 did not end in time".into());
                }
            }
        }
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        if task.id == 0 {
            self.review_gate.wait(Duration::from_secs(60));
        }
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

#[test]
fn a_join_of_an_approved_task_does_not_wait_for_the_workers_next_task() {
    let t = Temp::new("join-window");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Task 0 is reviewed by the other agent; task 1 shares its file, so the
    // board keeps both on one agent's line.
    board.add("approved", vec!["shared.txt".into()], vec![], true).unwrap();
    board.add("next", vec!["shared.txt".into()], vec![], false).unwrap();
    let review_gate = Arc::new(Gate::new());
    let join_done = Arc::new(Gate::new());
    let worker = JoinWindow {
        review_gate: Arc::clone(&review_gate),
        join_done: Arc::clone(&join_done),
        first: Mutex::new(None),
    };
    let on_event = {
        let review_gate = Arc::clone(&review_gate);
        let join_done = Arc::clone(&join_done);
        move |e: &Event| match (e.what, e.started, e.id) {
            (What::Write, true, 1) => review_gate.open(),
            (What::Join, false, 0) => join_done.open(),
            _ => {}
        }
    };
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    let first = *worker.first.lock().unwrap();
    assert_eq!(
        first,
        Some(true),
        "the write of the next task waited for the join instead of the other way"
    );
    // Main really took both commits: the base and the two task writes, in
    // order. Which agent wrote them is a race, so it is not checked here.
    let log = git(&main_repo, &["log", "--format=%s", "--reverse"]);
    let msgs: Vec<&str> = log.lines().collect();
    assert_eq!(msgs.len(), 3, "main log was:\n{log}");
    assert!(msgs[1].starts_with("0 written by "), "log: {log}");
    assert!(msgs[2].starts_with("1 written by "), "log: {log}");
}

/// A worker that leaves two commits in the one task it is given.
struct TwoCommitWorker;

impl Worker for TwoCommitWorker {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<String, String> {
        append(
            copy,
            &task.files[0],
            &format!("first line of {} written by {agent:?}\n", task.id),
        );
        append(
            copy,
            &task.files[0],
            &format!("second line of {} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

#[test]
fn a_task_with_two_commits_joins_both_of_them() {
    let t = Temp::new("two-commits");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let base = git(&main_repo, &["rev-parse", "HEAD"]).trim().to_string();
    let summary = run(
        &hands,
        board,
        &TwoCommitWorker,
        &[],
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined);
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // The line entry carries two commits; main must take both of them.
    let count = git(&main_repo, &["rev-list", "--count", &format!("{base}..HEAD")])
        .trim()
        .parse::<usize>()
        .unwrap();
    assert_eq!(count, 2, "main took {count} commits of the task");
    let text = read(&main_repo.join("one.txt"));
    assert!(text.contains("first line"), "one.txt was: {text}");
    assert!(text.contains("second line"), "one.txt was: {text}");
}
// Fault 3: a failed join gives the fix of a proving task a note that
// replaces, for this fix only, the two house rules; a review with faults does
// not. The worker of the first half leaves a marker the check rejects, so the
// join of the proving task fails once, and its fix removes the marker.
struct NoteWorker {
    reports: Mutex<Vec<String>>,
}

impl Worker for NoteWorker {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<String, String> {
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        if task.id == 1 {
            append(copy, "fail.marker", "x\n");
        }
        Ok(String::new())
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, copy: &Path, _task: &Task, report: &str) -> Result<String, String> {
        self.reports.lock().unwrap().push(report.to_string());
        // The fix removes the marker, so the join passes the second time.
        let marker = copy.join("fail.marker");
        if marker.exists() {
            std::fs::remove_file(&marker).unwrap();
            git(copy, &["add", "-A"]);
            git(copy, &["commit", "-qm", "remove marker"]);
        }
        Ok(String::new())
    }
}

#[test]
fn a_failed_join_gives_the_note_and_a_review_with_faults_does_not() {
    // The failed join: the proving task's join fails, its fix gets the note.
    let t = Temp::new("join-note");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("code", vec!["code.txt".into()], vec![], false).unwrap();
    board.add("tests", vec!["tests.txt".into()], vec![], false).unwrap();
    board.set_proves(1, 0).unwrap();
    let worker = NoteWorker {
        reports: Mutex::new(Vec::new()),
    };
    let check = Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            "if [ -f fail.marker ]; then echo marker present >&2; exit 1; else exit 0; fi"
                .into(),
        ],
        paths: vec![],
    };
    let (_saw, on_event) = events();
    let summary = run(
        &hands,
        board,
        &worker,
        std::slice::from_ref(&check),
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined);
    assert_eq!(summary.board.state(1), State::Joined);
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    let reports = worker.reports.lock().unwrap().clone();
    assert_eq!(reports.len(), 1, "fixes: {reports:?}");
    assert!(
        reports[0].starts_with("THIS TASK PROVES TASK 0"),
        "report was: {}",
        reports[0]
    );
    // The review with faults: the fix gets the report, without the note.
    let t2 = Temp::new("review-note");
    let (_main2, hands2) = setup(&t2);
    let mut board2 = Board::new();
    board2.add("code", vec!["code.txt".into()], vec![], false).unwrap();
    board2.add("tests", vec!["tests.txt".into()], vec![], true).unwrap();
    board2.set_proves(1, 0).unwrap();
    let mut script = Script::new(2);
    script.verdicts[1] = Some("fault: the test is wrong".into());
    let (_saw2, on_event2) = events();
    let summary2 = run(&hands2, board2, &script, &[], Duration::from_secs(60), on_event2).unwrap();
    assert_eq!(summary2.board.state(1), State::Joined);
    let fixes = script.calls(What::Fix, 1);
    assert_eq!(fixes.len(), 1, "fixes: {fixes:?}");
    assert_eq!(fixes[0].1, "fault: the test is wrong");
    assert!(
        !fixes[0].1.contains("THIS TASK PROVES"),
        "report was: {}",
        fixes[0].1
    );
}

/// A worker whose write naps longer for A than for B, then commits one line:
/// the steps of A run longer than the steps of B, so their work minutes do.
struct SleepyWorker {
    slow: Duration,
    fast: Duration,
}

impl Worker for SleepyWorker {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<String, String> {
        let nap = if agent == Agent::A {
            self.slow
        } else {
            self.fast
        };
        std::thread::sleep(nap);
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

#[test]
fn the_times_give_each_agent_its_work_and_wait_minutes() {
    let t = Temp::new("times");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Two free tasks: each agent writes one of them, A the slower one.
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], false).unwrap();
    let worker = SleepyWorker {
        slow: Duration::from_millis(200),
        fast: Duration::from_millis(30),
    };
    let summary = run(&hands, board, &worker, &[], Duration::from_secs(60), |_| {}).unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    let a = summary.times[0].expect("agent A carries no time");
    let b = summary.times[1].expect("agent B carries no time");
    // A's steps are longer than B's, so A worked more than B.
    assert!(
        a.work > b.work,
        "A worked {:.6} min, B worked {:.6} min",
        a.work,
        b.work
    );
    // The span — work plus wait — is the same total for both agents, and it
    // is positive.
    let span_a = a.work + a.waited;
    let span_b = b.work + b.waited;
    assert!(
        (span_a - span_b).abs() < 1e-6,
        "the spans differ: {span_a} vs {span_b}"
    );
    assert!(span_a > 0.0, "the span is not positive: {span_a}");
}

#[test]
fn the_times_of_a_stopped_run_end_at_the_stop() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let t = Temp::new("times-stopped");
        let (_main_repo, hands) = setup(&t);
        let mut board = Board::new();
        board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
        // The fail-twice worker: the write of task 0 always fails.
        let script = Script::new(1);
        script.fails.lock().unwrap()[0] = 100;
        let before = Instant::now();
        let summary = run(&hands, board, &script, &[], Duration::from_secs(60), |_| {}).unwrap();
        let elapsed = before.elapsed().as_secs_f64() / 60.0;
        tx.send((summary, elapsed)).unwrap();
    });
    let (summary, elapsed) = match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(v) => v,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("the run did not end in 60s"),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the run thread died"),
    };
    assert!(summary.stopped.is_some(), "the run did not stop");
    // At least one agent ran a step, so it carries a time; every time has a
    // positive span that ends by the stop — no larger than the wall time of
    // the run.
    let mut any = false;
    for time in summary.times.iter().flatten() {
        any = true;
        assert!(time.work >= 0.0, "negative work: {}", time.work);
        assert!(time.waited >= 0.0, "negative wait: {}", time.waited);
        let span = time.work + time.waited;
        assert!(span > 0.0, "the span is not positive: {span}");
        assert!(
            span <= elapsed,
            "the span {span} outlasts the run {elapsed}"
        );
    }
    assert!(any, "no agent carries a time");
}

/// A worker whose write naps a per-task duration: the piece of the task with
/// the longer nap carries the longer time, and each piece names its writer.
struct NapPerTask {
    naps: [Duration; 2],
}

impl Worker for NapPerTask {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<String, String> {
        std::thread::sleep(self.naps[task.id]);
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

#[test]
fn the_pieces_name_each_writer_and_give_the_longer_task_more_time() {
    let t = Temp::new("pieces");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Two free tasks on files of their own, no review: each agent writes one,
    // and the write of task 1 naps longer than the write of task 0.
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], false).unwrap();
    let worker = NapPerTask {
        naps: [Duration::from_millis(30), Duration::from_millis(200)],
    };
    let summary = run(&hands, board, &worker, &[], Duration::from_secs(60), |_| {}).unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.pieces.len(), 2, "one piece per task");
    // Both tasks started: each piece names the agent that wrote it.
    for id in 0..2 {
        let piece = summary.pieces[id].expect("both tasks started");
        assert_eq!(
            piece.agent,
            summary.board.writer(id).expect("a written task has a writer"),
            "piece {id} names the wrong agent"
        );
    }
    // Task 1 naps longer than task 0, so its piece carries more time.
    let short = summary.pieces[0].expect("task 0 started").seconds;
    let long = summary.pieces[1].expect("task 1 started").seconds;
    assert!(long > short, "task 1 took {long}s, task 0 took {short}s");
}

#[test]
fn with_two_free_tasks_b_writes_task_zero_and_a_writes_task_one() {
    let t = Temp::new("b-first-two");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Two free tasks, no need and no shared file: both agents are free on
    // both, and B takes task 0 first while A takes task 1.
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], false).unwrap();
    let script = Script::new(2);
    let (_saw, on_event) = events();
    let summary = run(
        &hands,
        board,
        &script,
        &[],
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    let writes0 = script.calls(What::Write, 0);
    assert_eq!(writes0.len(), 1, "writes of task 0: {writes0:?}");
    assert_eq!(writes0[0].0, Agent::B, "writes of task 0: {writes0:?}");
    let writes1 = script.calls(What::Write, 1);
    assert_eq!(writes1.len(), 1, "writes of task 1: {writes1:?}");
    assert_eq!(writes1[0].0, Agent::A, "writes of task 1: {writes1:?}");
}

/// The worker of the held-count test: the write of task 1 waits for the
/// join of task 0 to start, so the join of piece 1 alone ends Red while
/// the agent writes piece 2. A fix call is counted, never expected.
struct HeldJoin {
    join_started: Arc<Gate>,
    fixes: Mutex<usize>,
}

impl Worker for HeldJoin {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<String, String> {
        if task.id == 1 {
            // The join of piece 1 has started: the agent is writing piece 2
            // while the join runs its check.
            if !self.join_started.wait(Duration::from_secs(60)) {
                return Err("the join of task 0 did not start in time".into());
            }
        }
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        *self.fixes.lock().unwrap() += 1;
        Ok(String::new())
    }
}

#[test]
fn a_red_join_of_piece_one_holds_its_count_and_the_two_pieces_join_with_no_fix() {
    let t = Temp::new("held-join");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Two tasks on one file: the board keeps them on one agent's line, and
    // the same agent writes both.
    board.add("one", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["shared.txt".into()], vec![], false).unwrap();
    let join_started = Arc::new(Gate::new());
    let worker = HeldJoin {
        join_started: Arc::clone(&join_started),
        fixes: Mutex::new(0),
    };
    let on_event = {
        let join_started = Arc::clone(&join_started);
        move |e: &Event| {
            if e.what == What::Join && e.started && e.id == 0 {
                join_started.open();
            }
        }
    };
    // The check is red with only piece 1 and green with both pieces: it
    // wants the line piece 2 writes.
    let check = Check {
        dir: ".".into(),
        args: vec!["/bin/sh".into(), "-c".into(), "grep -q '1 written' shared.txt".into()],
        paths: vec![],
    };
    let summary = run(
        &hands,
        board,
        &worker,
        std::slice::from_ref(&check),
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // Both pieces are on the same agent's line.
    let writer = summary.board.writer(0).expect("task 0 has a writer");
    assert_eq!(
        summary.board.writer(1),
        Some(writer),
        "the two pieces are on different agents"
    );
    // Zero fixes: the red join held its count instead of failing.
    assert_eq!(*worker.fixes.lock().unwrap(), 0, "a fix ran");
    assert_eq!(summary.fixes, 0, "the summary counts a fix");
    // Only the longer join ran to Done.
    assert_eq!(summary.joins, 1, "joins that ran to Done");
}

#[test]
fn with_one_task_b_writes_it_and_a_reviews_it() {
    let t = Temp::new("b-first-one");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], true).unwrap();
    let script = Script::new(1);
    let (_saw, on_event) = events();
    let summary = run(
        &hands,
        board,
        &script,
        &[],
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.board.state(0), State::Joined);
    let writes = script.calls(What::Write, 0);
    assert_eq!(writes.len(), 1, "writes: {writes:?}");
    assert_eq!(writes[0].0, Agent::B, "writes: {writes:?}");
    let reviews = script.calls(What::Review, 0);
    assert_eq!(reviews.len(), 1, "reviews: {reviews:?}");
    assert_eq!(reviews[0].0, Agent::A, "reviews: {reviews:?}");
}

/// A worker whose write commits one line and whose fix answers and commits
/// nothing: the fix found nothing to change. It keeps the report of every
/// fix call.
struct FixNothing {
    reports: Mutex<Vec<String>>,
}

impl Worker for FixNothing {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<String, String> {
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, report: &str) -> Result<String, String> {
        self.reports.lock().unwrap().push(report.to_string());
        Ok(String::new())
    }
}

#[test]
fn a_fix_that_leaves_no_commit_goes_to_its_join_again_and_the_checks_decide() {
    let t = Temp::new("fix-no-commit");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let worker = FixNothing {
        reports: Mutex::new(Vec::new()),
    };
    // The check fails the first time it runs and passes the second, as the
    // check-fails-once test: the counter file lives outside the join copy.
    let counter = t.root.join("counter");
    let check = Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "if [ -f {} ]; then echo check passed; exit 0; \
                 else touch {}; echo 'check failed on purpose' >&2; exit 1; fi",
                counter.display(),
                counter.display()
            ),
        ],
        paths: vec![],
    };
    let base = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let summary = run(
        &hands,
        board,
        &worker,
        std::slice::from_ref(&check),
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert!(
        summary.set_aside.is_empty(),
        "set_aside: {:?}",
        summary.set_aside
    );
    // The fix ran once, got the tail of the failed check and left no
    // commit: main took the write of the piece only.
    assert_eq!(summary.fixes, 1, "fixes counted: {}", summary.fixes);
    let reports = worker.reports.lock().unwrap().clone();
    assert_eq!(reports.len(), 1, "fix calls: {reports:?}");
    assert!(
        reports[0].contains("check failed on purpose"),
        "report was: {}",
        reports[0]
    );
    let count = git(
        &main_repo,
        &["rev-list", "--count", &format!("{base}..HEAD")],
    )
    .trim()
    .parse::<usize>()
    .unwrap();
    assert_eq!(count, 1, "main took {count} commits");
}

/// The worker of the set-aside test: the write of task 0 leaves a marker
/// the check rejects and its fix commits nothing, so task 0 fails its join
/// twice and ends Stuck. The write of task 1 — the independent piece —
/// waits for the end of the second join of task 0: task 1 has not started
/// when task 0 is Stuck.
struct SetAsideWorker {
    stuck: Arc<Gate>,
}

impl Worker for SetAsideWorker {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<String, String> {
        if task.id == 1 && !self.stuck.wait(Duration::from_secs(60)) {
            return Err("the second join of task 0 did not end in time".into());
        }
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        if task.id == 0 {
            append(copy, "fail.marker", "x\n");
        }
        Ok(String::new())
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

#[test]
fn a_piece_stuck_on_its_second_join_failure_does_not_stop_an_independent_piece() {
    let t = Temp::new("set-aside");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Two independent tasks, on files of their own.
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], false).unwrap();
    let stuck = Arc::new(Gate::new());
    let worker = SetAsideWorker {
        stuck: Arc::clone(&stuck),
    };
    // The gate opens at the end of the second join of task 0.
    let joins = Arc::new(Mutex::new(0usize));
    let on_event = {
        let stuck = Arc::clone(&stuck);
        let joins = Arc::clone(&joins);
        move |e: &Event| {
            if e.what == What::Join && !e.started && e.id == 0 {
                let mut n = joins.lock().unwrap();
                *n += 1;
                if *n >= 2 {
                    drop(n);
                    stuck.open();
                }
            }
        }
    };
    let check = Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            "if [ -f fail.marker ]; then echo marker present >&2; exit 1; else exit 0; fi"
                .into(),
        ],
        paths: vec![],
    };
    let summary = run(
        &hands,
        board,
        &worker,
        std::slice::from_ref(&check),
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Stuck, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(
        summary.set_aside,
        vec![(0, "one".to_string())],
        "set_aside: {:?}",
        summary.set_aside
    );
    // The final text carries the set-aside line right after the tasks line.
    let plan = dsh_pair::plan::Plan::parse(
        r#"{"goal": "ship", "tasks": [
            {"title": "one", "request": "r", "files": ["one.txt"], "minutes": 1, "review": false},
            {"title": "two", "request": "r", "files": ["two.txt"], "minutes": 1, "review": false}
        ]}"#,
    )
    .unwrap();
    let text = dsh_pair::gocmd::build_final_text(
        &plan,
        &summary,
        &[],
        &[],
        1.0,
        &summary.stopped,
        &[],
    );
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("tasks done:"))
        .unwrap_or_else(|| panic!("no tasks line in: {text}"));
    assert_eq!(lines[at + 1], "set aside: one: one.txt", "text was:\n{text}");
}
