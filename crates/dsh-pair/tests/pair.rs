//! The pair loop on small temp repos with a scripted worker: the four
//! tests of piece 12b — three tasks with two on one file, a review with a
//! fault, a check that fails once, and a worker that fails twice.

use dsh_pair::hands::{Check, Hands, Kept};
use dsh_pair::pair::{AheadEnd, CheckEnd, Event, Summary, What, Worker, run};
use dsh_pair::{Agent, Board, State, Task};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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

/// The state of a check is the one of its last run in a join: this check
/// fails once and the fix makes it pass, so it ends passed with its count
/// of failures.
#[test]
fn a_check_that_fails_once_then_passes_ends_passed_with_its_count() {
    let t = Temp::new("check-ends-passed");
    let (_main_repo, hands) = setup(&t);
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
    assert_eq!(
        summary.checks,
        vec![CheckEnd::PassedAfterFail(1)],
        "checks: {:?}",
        summary.checks
    );
}

/// A check that fails in its last run ends failed, whatever it did before.
#[test]
fn a_check_that_fails_in_its_last_run_ends_failed() {
    let t = Temp::new("check-ends-failed");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let script = Script::new(1);
    let (_saw, on_event) = events();
    // The check fails every time it runs: the join goes Red, the fix takes
    // the failure, and the second join — its last run — fails again, so the
    // task ends Stuck and the check ends failed.
    let check = Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo 'check failed on purpose' >&2; exit 1".into(),
        ],
        paths: vec![],
    };
    let summary = run(
        &hands,
        board,
        &script,
        std::slice::from_ref(&check),
        Duration::from_secs(60),
        on_event,
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Stuck);
    assert_eq!(
        summary.checks,
        vec![CheckEnd::Failed],
        "checks: {:?}",
        summary.checks
    );
}

/// The final text says a check that passed at the end after failing before
/// "passed (failed N times before)", with its count; the order of the
/// checks stays.
#[test]
fn the_final_text_says_passed_with_the_count_of_before_failures() {
    let plan = dsh_pair::plan::Plan::parse(
        r#"{"goal": "ship", "tasks": [{"title": "one", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false}]}"#,
    )
    .unwrap();
    let summary = Summary {
        board: Board::new(),
        joins: 0,
        reviews: 0,
        fixes: 0,
        times: [None, None],
        pieces: vec![],
        ahead: vec![],
        early: vec![],
        ahead_used: vec![],
        checks: vec![
            CheckEnd::PassedAfterFail(1),
            CheckEnd::PassedAfterFail(2),
            CheckEnd::Failed,
        ],
        set_aside: vec![],
        no_change: vec![],
        stopped: None,
    };
    let checks = vec![
        dsh_pair::defaults::FileCheck {
            run: "one".to_string(),
            paths: vec![],
        },
        dsh_pair::defaults::FileCheck {
            run: "two".to_string(),
            paths: vec![],
        },
        dsh_pair::defaults::FileCheck {
            run: "three".to_string(),
            paths: vec![],
        },
    ];
    let text =
        dsh_pair::gocmd::build_final_text(&plan, &summary, &checks, &[], 1.0, &None, &[]);
    let line = text
        .lines()
        .find(|l| l.starts_with("checks:"))
        .unwrap_or_else(|| panic!("no checks line in: {text}"));
    assert_eq!(
        line,
        "checks: one — passed (failed 1 time before); \
         two — passed (failed 2 times before); \
         three — failed"
    );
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
/// piece closes with nothing to change and the record names the answer.
struct NoCommitWorker {
    answer: String,
}

impl Worker for NoCommitWorker {
    fn write(&self, _agent: Agent, _copy: &Path, _task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
/// channel of the fails-twice test: a hang cannot block the suite. The run
/// ends well: the piece closes with nothing to change.
fn no_commit_run(answer: String, name: &'static str) -> Summary {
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
    assert_eq!(summary.stopped, None, "the run stopped");
    summary
}

#[test]
fn the_no_change_record_names_the_whole_answer() {
    let summary = no_commit_run(
        "all set, nothing to commit\n".to_string(),
        "no-commit-short",
    );
    assert_eq!(
        summary.no_change,
        vec![(0, Some("all set, nothing to commit".to_string()))],
        "the record was: {:?}",
        summary.no_change
    );
}

#[test]
fn the_no_change_record_keeps_three_lines_on_one_line() {
    let summary = no_commit_run(
        "one\ntwo\nthree\n".to_string(),
        "no-commit-three-lines",
    );
    assert_eq!(
        summary.no_change,
        vec![(0, Some("one two three".to_string()))],
        "the record was: {:?}",
        summary.no_change
    );
}

#[test]
fn the_no_change_record_carries_only_300_characters_of_a_long_answer() {
    let summary = no_commit_run(format!("first line\n{}", "x".repeat(400)), "no-commit-long");
    // "first line " is 11 characters, so the cut leaves 289 x's.
    let want = format!("first line {}", "x".repeat(289));
    assert_eq!(
        summary.no_change,
        vec![(0, Some(want))],
        "the record was: {:?}",
        summary.no_change
    );
}

#[test]
fn the_no_change_record_has_no_answer_when_the_answer_has_no_line() {
    let summary = no_commit_run("\n   \n".to_string(), "no-commit-empty");
    assert_eq!(
        summary.no_change,
        vec![(0, None)],
        "the record was: {:?}",
        summary.no_change
    );
}

#[test]
fn the_no_change_record_puts_ask_and_left_lines_first_whole() {
    // 500 characters of prose: enough to be cut when it comes last, so the
    // ASK: and LEFT: lines must be moved before it to stay whole.
    let prose = "word ".repeat(100);
    let summary = no_commit_run(
        format!("{prose}\nASK: may I change the fake server?\nLEFT: the docs\n"),
        "no-commit-ask-left",
    );
    let record = summary
        .no_change
        .first()
        .and_then(|(_, answer)| answer.clone())
        .expect("no record");
    // The two flagged lines stay whole and first; the 500 characters of
    // prose come last, cut to their 300.
    assert!(
        record.starts_with("ASK: may I change the fake server? LEFT: the docs "),
        "record was: {record}"
    );
    let ask_at = record.find("ASK:").expect("no ASK line in the record");
    let prose_at = record
        .find("word word")
        .expect("no prose in the record");
    assert!(
        ask_at < prose_at,
        "the ASK line does not come before the rest of the record: {record}"
    );
    // 34 + 1 + 14 + 1 characters of the two flagged lines, then the cut
    // prose: 350 characters in all.
    assert_eq!(
        record.chars().count(),
        350,
        "the record is not the flagged lines plus the cut prose: {record}"
    );
}

/// A worker that commits nothing and answers the given text for one task,
/// and commits for the others; it counts the writes of each task.
struct MiddleNoCommit {
    calls: Mutex<Vec<usize>>,
    answer: String,
}

impl Worker for MiddleNoCommit {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        self.calls.lock().unwrap()[task.id] += 1;
        if task.id == 1 {
            return Ok(self.answer.clone());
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
        Ok(String::new())
    }
}

#[test]
fn a_middle_piece_with_nothing_to_change_closes_and_the_pieces_that_need_it_join() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let t = Temp::new("middle-no-change");
        let (_main_repo, hands) = setup(&t);
        let mut board = Board::new();
        board.add("one", vec!["a.txt".into()], vec![], false).unwrap();
        board.add("two", vec!["b.txt".into()], vec![], false).unwrap();
        board.add("three", vec!["c.txt".into()], vec![1], false).unwrap();
        let worker = MiddleNoCommit {
            calls: Mutex::new(vec![0; 3]),
            answer: "nothing to change here".to_string(),
        };
        let summary = run(&hands, board, &worker, &[], Duration::from_secs(60), |_| {}).unwrap();
        let calls = worker.calls.lock().unwrap().clone();
        tx.send((summary, calls)).unwrap();
    });
    let (summary, calls) = match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(v) => v,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("the run did not end in 60s"),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the run thread died"),
    };
    assert_eq!(summary.stopped, None, "the run stopped");
    // The middle piece closed with nothing to change; the other two joined.
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::NoChange, "task 1");
    assert_eq!(summary.board.state(2), State::Joined, "task 2");
    assert!(summary.joins >= 1, "no join ran");
    // The middle is the no-change record, and its worker ran twice.
    assert_eq!(
        summary.no_change,
        vec![(1, Some("nothing to change here".to_string()))],
        "the record was: {:?}",
        summary.no_change
    );
    assert_eq!(calls[1], 2, "the middle worker ran {} times", calls[1]);
    // The no-change piece adds nothing to any line.
    assert!(
        summary.board.line(Agent::A).is_empty() && summary.board.line(Agent::B).is_empty(),
        "a line kept an entry after the joins"
    );
}

/// A worker whose write leaves a file uncommitted and ends Ok: uncommitted
/// files are never the nothing-to-change case, so the run stops on the
/// second time, as today.
struct UncommittedWorker;

impl Worker for UncommittedWorker {
    fn write(&self, _agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        std::fs::write(copy.join(&task.files[0]), format!("{} draft\n", task.id)).unwrap();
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
fn a_worker_that_leaves_uncommitted_files_twice_stops_the_run() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let t = Temp::new("uncommitted-twice");
        let (_main_repo, hands) = setup(&t);
        let mut board = Board::new();
        board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
        let summary =
            run(&hands, board, &UncommittedWorker, &[], Duration::from_secs(60), |_| {}).unwrap();
        tx.send(summary).unwrap();
    });
    let summary = match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(v) => v,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("the run did not end in 60s"),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the run thread died"),
    };
    let stopped = summary.stopped.expect("the run did not stop");
    assert!(
        stopped.contains("failed twice on task 0") && stopped.contains("uncommitted files"),
        "reason was: {stopped}"
    );
    assert_eq!(summary.board.state(0), State::Ready, "task 0");
    assert_eq!(summary.no_change, Vec::new(), "a piece closed with nothing to change");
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
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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

// The joins in a group: the pieces of both agents join in one run of the
// checks, a finished piece waits while both agents work and joins when one
// is idle, a piece another module needs joins at once, and a group that
// fails is tried in smaller joins before any task takes the failure.

/// A check that appends one line to `counter` wherever it runs and passes:
/// the counter tells how many times the check ran.
fn counting_check(counter: &Path, paths: Vec<String>) -> Check {
    Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("echo run >> {}; exit 0", counter.display()),
        ],
        paths,
    }
}

/// A gate that opens at the `count`-th event of one kind for one task,
/// started or ended: the tests wait for events, never for time.
struct EventGate {
    /// The count of the events seen, and whether the gate is open.
    mu: Mutex<(usize, bool)>,
    cv: Condvar,
    what: What,
    id: usize,
    count: usize,
    /// True: the gate counts started events; false: ended events.
    started: bool,
}

impl EventGate {
    fn new(what: What, id: usize, count: usize, started: bool) -> EventGate {
        EventGate {
            mu: Mutex::new((0, false)),
            cv: Condvar::new(),
            what,
            id,
            count,
            started,
        }
    }
    /// The sink: notes one event and opens the gate at the count.
    fn sink(&self) -> impl Fn(&Event) + Sync + '_ {
        move |e: &Event| {
            if e.what == self.what && e.id == self.id && e.started == self.started {
                let mut g = self.mu.lock().unwrap();
                g.0 += 1;
                if g.0 >= self.count && !g.1 {
                    g.1 = true;
                    self.cv.notify_all();
                }
            }
        }
    }
    /// Waits until the gate is open; false when the limit came first.
    fn wait(&self, limit: Duration) -> bool {
        let mut g = self.mu.lock().unwrap();
        let deadline = Instant::now() + limit;
        while !g.1 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (g2, res) = self.cv.wait_timeout(g, deadline - now).unwrap();
            g = g2;
            if res.timed_out() && !g.1 {
                return false;
            }
        }
        true
    }
}

/// The worker of the one-join test: plain writes and clean reviews. B
/// writes the decoy task 2 after task 0. The join of tasks 0 and 1 runs when
/// A's write of task 1 ends: the sink of the test holds B past its own write
/// end, until that join has ended, so the join thread never finds B busy with
/// the decoy while A's piece is off its line, and never finds an agent idle
/// with a joinable line before both pieces are on their lines.
struct OneJoinWorker {
    write1: Arc<EventGate>,
    decoy: Arc<EventGate>,
}

impl Worker for OneJoinWorker {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 1 && !self.write1.wait(Duration::from_secs(60)) {
            return Err("the write of task 0 did not end in time".into());
        }
        if task.id == 2 && !self.decoy.wait(Duration::from_secs(60)) {
            return Err("the write of task 1 did not end in time".into());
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
        Ok(String::new())
    }
}

#[test]
fn both_agents_finish_independent_pieces_in_one_join_with_one_run_of_the_checks() {
    let t = Temp::new("one-join");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into(), "mod.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], false).unwrap();
    board.add("three", vec!["mod.txt".into(), "three.txt".into()], vec![], false).unwrap();
    // The check runs only for a join that changes one.txt or two.txt: it
    // counts the runs of the checks. The decoy task 2 shares mod.txt with
    // task 0, the same module, so no Ready task of another module is tied
    // to a ToJoin one. A's write of task 1 waits for the end of the write
    // of task 0, so B's piece is on its line first. The join runs when A's
    // write of task 1 ends: the sink holds B past its own write end until
    // that join has ended, so the join thread finds both agents not busy
    // and both lines with a start, and the group carries tasks 0 and 1 in
    // one join. The decoy's own join, if it runs apart, changes three.txt
    // and runs only the second check.
    let counter = t.root.join("counter");
    let check = counting_check(&counter, vec!["one.txt".into(), "two.txt".into()]);
    // A second check whose paths are the decoy's file: the decoy's join, if
    // it runs apart, runs only this check and not the counted one.
    let decoy_check = Check {
        dir: ".".into(),
        args: vec!["/bin/sh".into(), "-c".into(), "exit 0".into()],
        paths: vec!["mod.txt".into()],
    };
    // A's write of task 1 waits for the end of the write of task 0, so
    // B's piece is on its line first; the decoy of B waits for the end of
    // the write of task 1, so B is busy until both pieces are on the lines.
    let write1 = Arc::new(EventGate::new(What::Write, 0, 1, false));
    let decoy = Arc::new(EventGate::new(What::Write, 1, 1, false));
    // The gate of the hold: it opens at the end of the join of task 0.
    let join_end = Arc::new(EventGate::new(What::Join, 0, 1, false));
    let worker = OneJoinWorker {
        write1: Arc::clone(&write1),
        decoy: Arc::clone(&decoy),
    };
    let write1_sink = write1.sink();
    let decoy_sink = decoy.sink();
    let join_end_sink = join_end.sink();
    let keep = Arc::new(Mutex::new(Vec::new()));
    let keep_sink = {
        let keep = Arc::clone(&keep);
        move |e: &Event| keep.lock().unwrap().push(e.clone())
    };
    let join_hold = Arc::clone(&join_end);
    let checks = [check, decoy_check];
    let summary = run(
        &hands,
        board,
        &worker,
        &checks,
        Duration::from_secs(60),
        move |e: &Event| {
            keep_sink(e);
            write1_sink(e);
            decoy_sink(e);
            join_end_sink(e);
            // The end of the write of task 0, in B: hold B here until the
            // join of task 0 has ended. The hold is on the event, never on
            // time; when the limit came first the run ends and the
            // assertions below report it.
            if e.what == What::Write && !e.started && e.id == 0 && e.agent == Agent::B {
                let _ = join_hold.wait(Duration::from_secs(60));
            }
        },
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert_eq!(summary.board.state(2), State::Joined, "task 2");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // The checks ran once: the pieces joined in one join, with one run of
    // the checks, not one after another.
    let ran = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(ran.lines().count(), 1, "check runs: {ran}");
    // The one join carried both pieces: the join of task 0 ends with tasks
    // 0 and 1 joined in it.
    let saw = keep.lock().unwrap();
    let group = saw
        .iter()
        .find(|e| e.what == What::Join && !e.started && e.id == 0)
        .expect("the join of task 0 ended");
    assert_eq!(group.joined, vec![0, 1], "the join of task 0");
    // Main has the pieces.
    assert!(read(&main_repo.join("one.txt")).contains("written"));
    assert!(read(&main_repo.join("two.txt")).contains("written"));
}

/// The worker of the idle-wait test: the write of task 2 waits for the end
/// of the join of task 0, so piece 0 is ToJoin while both agents write, and
/// its join runs only when one agent is idle.
struct IdleWait {
    join_end: Arc<EventGate>,
}

impl Worker for IdleWait {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 2 && !self.join_end.wait(Duration::from_secs(60)) {
            return Err("the join of task 0 did not end in time".into());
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
        Ok(String::new())
    }
}

#[test]
fn a_finished_piece_waits_while_both_agents_write_and_joins_when_one_is_idle() {
    let t = Temp::new("idle-wait");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], true).unwrap();
    board.add("three", vec!["three.txt".into()], vec![], false).unwrap();
    // Piece 0 is ToJoin while both agents write: the join waits, and runs
    // when the writer of piece 1 becomes idle.
    let join_end = Arc::new(EventGate::new(What::Join, 0, 1, false));
    let worker = IdleWait {
        join_end: Arc::clone(&join_end),
    };
    let join_sink = join_end.sink();
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        move |e: &Event| join_sink(e),
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert_eq!(summary.board.state(2), State::Joined, "task 2");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // Main has the pieces: the join of piece 0 ran while both agents
    // wrote, and the rest joined after.
    assert!(read(&main_repo.join("one.txt")).contains("written"));
    assert!(read(&main_repo.join("two.txt")).contains("written"));
    assert!(read(&main_repo.join("three.txt")).contains("written"));
}

/// The worker of the needs-now test: the write of task 2 waits for the end
/// of the join of task 1, so the join of piece 1 — which the Ready task 3
/// needs — runs while both agents write.
struct NeedsNow {
    join_end: Arc<EventGate>,
}

impl Worker for NeedsNow {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 2 && !self.join_end.wait(Duration::from_secs(60)) {
            return Err("the join of task 0 did not end in time".into());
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
        Ok(String::new())
    }
}

#[test]
fn a_piece_that_another_module_needs_joins_at_once_while_both_agents_write() {
    let t = Temp::new("needs-now");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], false).unwrap();
    board.add("three", vec!["three.txt".into()], vec![], false).unwrap();
    // Task 3 needs task 1: it is Ready and tied to the ToJoin piece of
    // another module while both agents write.
    board.add("needs one", vec!["four.txt".into()], vec![1], false).unwrap();
    let join_end = Arc::new(EventGate::new(What::Join, 0, 1, false));
    let worker = NeedsNow {
        join_end: Arc::clone(&join_end),
    };
    let join_sink = join_end.sink();
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        move |e: &Event| join_sink(e),
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert_eq!(summary.board.state(2), State::Joined, "task 2");
    assert_eq!(summary.board.state(3), State::Joined, "task 3");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // The join of task 1 ran while task 2 was still being written: the
    // piece the Ready task 3 needs joined at once.
    assert!(read(&main_repo.join("two.txt")).contains("written"));
    assert!(read(&main_repo.join("four.txt")).contains("written"));
}

/// The worker of the bad-group test: the write of task 1 leaves a marker
/// the check rejects, and its fix removes the marker, so the good pieces of
/// the group reach main and only the bad one goes to a fix.
struct BadPiece {
    reports: Mutex<Vec<String>>,
}

impl Worker for BadPiece {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
fn a_group_with_one_bad_piece_sends_only_the_bad_one_to_a_fix() {
    let t = Temp::new("bad-group");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Three tasks on one file: the board keeps them on one agent's line,
    // and the group of their pieces fails as one join. Task 3 is on a file
    // of its own: the other agent writes it, so both agents have work while
    // the group is written, and the join runs on the group.
    board.add("one", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("three", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("four", vec!["four.txt".into()], vec![], false).unwrap();
    let worker = BadPiece {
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
    assert_eq!(summary.board.state(2), State::Joined, "task 2");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert_eq!(summary.board.state(3), State::Joined, "task 3");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // Only the bad piece went to a fix, and its fix got the report.
    assert_eq!(summary.fixes, 1, "fixes: {}", summary.fixes);
    let reports = worker.reports.lock().unwrap().clone();
    assert_eq!(reports.len(), 1, "fix calls: {reports:?}");
    assert!(
        reports[0].contains("marker present"),
        "report was: {}",
        reports[0]
    );
}

/// The worker of the red-alone test: the write of task 2 leaves a marker
/// the check rejects, and the write of task 3 waits for the end of the
/// write of task 2, so B's line [0, 1, 2] is whole before the group join
/// runs. The fix removes the marker, so the piece that takes the failure
/// joins again.
struct RedAlone {
    gate: Arc<EventGate>,
    fixed: Mutex<Vec<usize>>,
}

impl Worker for RedAlone {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 3 && !self.gate.wait(Duration::from_secs(60)) {
            return Err("the write of task 2 did not end in time".into());
        }
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        if task.id == 2 {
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

    fn fix(&self, agent: Agent, copy: &Path, task: &Task, _report: &str) -> Result<String, String> {
        self.fixed.lock().unwrap().push(task.id);
        // The fix removes the marker, so the join passes the second time.
        let marker = copy.join("fail.marker");
        if marker.exists() {
            std::fs::remove_file(&marker).unwrap();
            git(copy, &["add", "-A"]);
            git(copy, &["commit", "-qm", "remove marker"]);
        }
        append(
            copy,
            &task.files[0],
            &format!("{} fixed by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }
}

#[test]
fn a_piece_red_alone_and_green_with_the_next_piece_of_its_line_join_with_no_fix() {
    let t = Temp::new("red-alone");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Three tasks on one file: B's line carries the three pieces. Task 3 is
    // on a file of its own: A writes it, so A has work while B writes. The
    // check is red with the piece of task 0 alone (0 written, 1 not) and
    // with the marker of task 2; it is green with the pieces of tasks 0 and
    // 1 together. The group join of B's line ends Red; the walk tries the
    // shortest start [0] (red), then [0, 1] (green), and the two pieces join
    // with no fix; the piece of task 2 takes the failure and its fix removes
    // the marker.
    board.add("one", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("three", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("four", vec!["other.txt".into()], vec![], false).unwrap();
    let gate = Arc::new(EventGate::new(What::Write, 2, 1, false));
    let worker = RedAlone {
        gate: Arc::clone(&gate),
        fixed: Mutex::new(Vec::new()),
    };
    let gate_sink = gate.sink();
    let check = Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            "if (grep -q '0 written' shared.txt && ! grep -q '1 written' shared.txt) || [ -f fail.marker ]; then echo red >&2; exit 1; else exit 0; fi".into(),
        ],
        paths: vec![],
    };
    let summary = run(
        &hands,
        board,
        &worker,
        std::slice::from_ref(&check),
        Duration::from_secs(60),
        move |e: &Event| gate_sink(e),
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert_eq!(summary.board.state(2), State::Joined, "task 2");
    assert_eq!(summary.board.state(3), State::Joined, "task 3");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // The pieces of tasks 0 and 1 joined with no fix: the walk found the
    // longer start of their line green. Only the piece of task 2 took the
    // failure, and its fix removed the marker.
    assert_eq!(summary.fixes, 1, "fixes: {}", summary.fixes);
    assert_eq!(*worker.fixed.lock().unwrap(), vec![2], "fixes ran for: {:?}", worker.fixed);
}

/// The worker of the no-shorter test: the write of task 2 (the decoy, a
/// reviewed piece) waits for the end of the write of task 1, so the pieces
/// of tasks 0 and 1 are on their lines — one per line — when the group join
/// runs. The write of task 1 leaves a marker the check rejects; the fix
/// removes the marker, so the piece that takes the failure joins again.
struct NoShorter {
    gate: Arc<EventGate>,
    fixed: Mutex<Vec<usize>>,
}

impl Worker for NoShorter {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 2 && !self.gate.wait(Duration::from_secs(60)) {
            return Err("the write of task 1 did not end in time".into());
        }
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

    fn fix(&self, agent: Agent, copy: &Path, task: &Task, _report: &str) -> Result<String, String> {
        self.fixed.lock().unwrap().push(task.id);
        // The fix removes the marker, so the join passes the second time.
        let marker = copy.join("fail.marker");
        if marker.exists() {
            std::fs::remove_file(&marker).unwrap();
            git(copy, &["add", "-A"]);
            git(copy, &["commit", "-qm", "remove marker"]);
        }
        append(
            copy,
            &task.files[0],
            &format!("{} fixed by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }
}

#[test]
fn a_group_of_one_piece_per_line_is_tried_apart_and_gives_one_fix_without_a_loop() {
    let t = Temp::new("no-shorter");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Task 0 is written by B and task 1 by A: the group is one piece per
    // line. Under the rule a two-part group has a smaller join whenever a
    // part has a valid start of 1..=count, and a single ToJoin piece is such
    // a start, so the group is tried apart: task 0 joins alone, then task 1 —
    // whose write left a marker the check rejects — ends Red alone and takes
    // the failure. The decoy task 2 is a reviewed piece of B, written after
    // the write of task 1, so it is ToReview and adds no start. One fix runs
    // and the run ends without a loop of smaller joins.
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], false).unwrap();
    board.add("three", vec!["three.txt".into()], vec![], true).unwrap();
    let gate = Arc::new(EventGate::new(What::Write, 1, 1, false));
    let worker = NoShorter {
        gate: Arc::clone(&gate),
        fixed: Mutex::new(Vec::new()),
    };
    let gate_sink = gate.sink();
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
        move |e: &Event| {
            gate_sink(e)
        },
    )
    .unwrap();
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert_eq!(summary.board.state(2), State::Joined, "task 2");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert!(summary.set_aside.is_empty(), "set_aside: {:?}", summary.set_aside);
    // The group was tried apart: task 0 joined alone and task 1 took the
    // failure, so one fix ran and the run ended without a loop.
    assert_eq!(summary.fixes, 1, "fixes: {}", summary.fixes);
    assert_eq!(*worker.fixed.lock().unwrap(), vec![1], "fixes ran for: {:?}", worker.fixed);
}

// The two faults of the review of eab9317: a group of one piece from each
// agent must be tried apart before any piece goes to a fix, and a busy line
// must not block the other line from joining alone.

/// The worker of the one-piece-each tests: the write of task 1 waits for the
/// end of the write of task 0, and the decoy write of task 2 waits for the
/// end of the write of task 1, so the pieces of tasks 0 and 1 are on their
/// lines when the group join runs. The write of task `bad` leaves a marker
/// the check rejects; the fix removes the marker, so the piece that takes the
/// failure joins again. The fixed ids and the reports are recorded.
struct OneEach {
    g0: Arc<EventGate>,
    g1: Arc<EventGate>,
    bad: usize,
    fixed: Mutex<Vec<usize>>,
    reports: Mutex<Vec<String>>,
}

impl Worker for OneEach {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 1 && !self.g0.wait(Duration::from_secs(20)) {
            return Err("the write of task 0 did not end in time".into());
        }
        if task.id == 2 && !self.g1.wait(Duration::from_secs(20)) {
            return Err("the write of task 1 did not end in time".into());
        }
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        if task.id == self.bad {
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

    fn fix(&self, agent: Agent, copy: &Path, task: &Task, report: &str) -> Result<String, String> {
        self.fixed.lock().unwrap().push(task.id);
        self.reports.lock().unwrap().push(report.to_string());
        // The fix removes the marker, so the join passes the second time.
        let marker = copy.join("fail.marker");
        if marker.exists() {
            std::fs::remove_file(&marker).unwrap();
            git(copy, &["add", "-A"]);
            git(copy, &["commit", "-qm", "remove marker"]);
        }
        append(
            copy,
            &task.files[0],
            &format!("{} fixed by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }
}

/// Runs the one-piece-each group with the given bad task and checks that the
/// good piece reaches main and only the bad one goes to a fix.
fn one_each(bad: usize) -> (Summary, Vec<usize>, Vec<String>) {
    let t = Temp::new(&format!("one-each-{bad}"));
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // One piece per agent: the pieces of tasks 0 and 1 are the group of the
    // join. The decoy task 2 is a reviewed piece of B, written after the
    // write of task 1, so it keeps B busy while the two pieces are written
    // and adds no start of its own before the group runs.
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![], false).unwrap();
    board.add("three", vec!["three.txt".into()], vec![], true).unwrap();
    let g0 = Arc::new(EventGate::new(What::Write, 0, 1, false));
    let g1 = Arc::new(EventGate::new(What::Write, 1, 1, false));
    let worker = OneEach {
        g0: Arc::clone(&g0),
        g1: Arc::clone(&g1),
        bad,
        fixed: Mutex::new(Vec::new()),
        reports: Mutex::new(Vec::new()),
    };
    let g0_sink = g0.sink();
    let g1_sink = g1.sink();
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
        move |e: &Event| {
            g0_sink(e);
            g1_sink(e)
        },
    )
    .unwrap();
    let fixed = worker.fixed.lock().unwrap().clone();
    let reports = worker.reports.lock().unwrap().clone();
    // The good piece reaches main whatever the bad one does.
    assert!(
        read(&main_repo.join(if bad == 0 { "two.txt" } else { "one.txt" })).contains("written"),
        "the good piece did not reach main"
    );
    (summary, fixed, reports)
}

#[test]
fn two_pieces_one_from_each_agent_the_lower_id_bad_only_the_bad_one_is_fixed() {
    let (summary, fixed, reports) = one_each(0);
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.fixes, 1, "fixes: {}", summary.fixes);
    // Only the bad piece (the lower id) went to a fix, with the report.
    assert_eq!(fixed, vec![0], "fixes ran for: {fixed:?}");
    assert_eq!(reports.len(), 1, "fix calls: {reports:?}");
    assert!(reports[0].contains("marker present"), "report was: {}", reports[0]);
}

#[test]
fn two_pieces_one_from_each_agent_the_higher_id_bad_only_the_bad_one_is_fixed() {
    let (summary, fixed, reports) = one_each(1);
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.fixes, 1, "fixes: {}", summary.fixes);
    // Only the bad piece (the higher id) went to a fix, with the report.
    assert_eq!(fixed, vec![1], "fixes ran for: {fixed:?}");
    assert_eq!(reports.len(), 1, "fix calls: {reports:?}");
    assert!(reports[0].contains("marker present"), "report was: {}", reports[0]);
}

/// The worker of the proves-pair test: the write of task 0 leaves a marker
/// the check rejects, and the fix removes the marker so the piece that takes
/// the failure joins again. The fixed ids are recorded.
struct ProvesPair {
    fixed: Mutex<Vec<usize>>,
}

impl Worker for ProvesPair {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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

    fn fix(&self, agent: Agent, copy: &Path, task: &Task, _report: &str) -> Result<String, String> {
        self.fixed.lock().unwrap().push(task.id);
        // The fix removes the marker, so the join passes the second time.
        let marker = copy.join("fail.marker");
        if marker.exists() {
            std::fs::remove_file(&marker).unwrap();
            git(copy, &["add", "-A"]);
            git(copy, &["commit", "-qm", "remove marker"]);
        }
        append(
            copy,
            &task.files[0],
            &format!("{} fixed by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }
}

#[test]
fn a_proves_chain_failure_gives_one_fix_without_a_loop() {
    let t = Temp::new("proves-pair");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // A proves chain: task 1 proves task 0, task 2 proves task 1. The write
    // of task 0 leaves a marker the check rejects. B takes task 0 first and
    // A takes tasks 1 and 2, so B's line is [0] and A's is [1, 2]; task 0
    // joins alone and ends Red, and — the chain having no shorter single-line
    // start that is valid on its own — the failure goes to one task as today:
    // one fix, no loop of smaller joins. The chain then joins with task 0
    // Joined.
    board.add("code", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("tests", vec!["two.txt".into()], vec![], false).unwrap();
    board.add("more tests", vec!["three.txt".into()], vec![], false).unwrap();
    board.set_proves(1, 0).unwrap();
    board.set_proves(2, 1).unwrap();
    let worker = ProvesPair {
        fixed: Mutex::new(Vec::new()),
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
        |_| {},
    )
    .unwrap();
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert!(summary.set_aside.is_empty(), "set_aside: {:?}", summary.set_aside);
    // One failure went to one task, and the run ended without a loop.
    assert_eq!(summary.fixes, 1, "fixes: {}", summary.fixes);
    assert_eq!(*worker.fixed.lock().unwrap(), vec![0], "fixes ran for: {:?}", worker.fixed);
}

/// The worker of the busy-line test: task 1 is a reviewed piece — A's write
/// of it waits for B's write of task 0 to end, and B's write of task 2 waits
/// for the join of task 0 to end, so task 0 joins first and task 2 is the
/// piece on B's line. The review of task 1 is clean — the older ToJoin piece
/// on A's line — and the review of task 3 finds a fault, so A is in its fix
/// step with task 1, the lower first id, on its line, and B's piece of task 2
/// joins before A's fix ends.
struct BusyLine {
    write0_end: Arc<EventGate>,
    join0_end: Arc<EventGate>,
    join2_end: Arc<EventGate>,
}

impl Worker for BusyLine {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 1 && !self.write0_end.wait(Duration::from_secs(20)) {
            return Err("the write of task 0 did not end in time".into());
        }
        if task.id == 2 && !self.join0_end.wait(Duration::from_secs(20)) {
            return Err("the join of task 0 did not end in time".into());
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
        match task.id {
            1 => Ok(None),
            3 => Ok(Some("fault: the fix step must wait".into())),
            _ => Ok(None),
        }
    }

    fn fix(&self, _agent: Agent, copy: &Path, task: &Task, _report: &str) -> Result<String, String> {
        if task.id == 3 && !self.join2_end.wait(Duration::from_secs(20)) {
            return Err("the join of task 2 did not end in time".into());
        }
        append(
            copy,
            &task.files[0],
            &format!("{} fixed\n", task.id),
        );
        Ok(String::new())
    }
}

#[test]
fn a_busy_agent_older_piece_does_not_block_the_other_line_s_piece_from_joining() {
    let t = Temp::new("busy-line");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    // Four tasks. B takes task 0 first (A yields the write); A's write of
    // task 1 (a reviewed piece) waits for B's write of task 0 to end, and B's
    // write of task 2 waits for the join of task 0 to end, so task 0 joins
    // first. B reviews task 1 clean — the older ToJoin piece on A's line —
    // and reviews task 3 with a fault, so A is in its fix step (gated on the
    // join of task 2) with task 1 on its line, while B is idle with its
    // ToJoin piece of task 2. B's piece joins before A's fix ends.
    board.add("one", vec!["a.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["b.txt".into()], vec![], true).unwrap();
    board.add("three", vec!["c.txt".into()], vec![], false).unwrap();
    board.add("four", vec!["b.txt".into()], vec![], true).unwrap();
    let write0_end = Arc::new(EventGate::new(What::Write, 0, 1, false));
    let join0_end = Arc::new(EventGate::new(What::Join, 0, 1, false));
    let join2_end = Arc::new(EventGate::new(What::Join, 2, 1, false));
    let worker = BusyLine {
        write0_end: Arc::clone(&write0_end),
        join0_end: Arc::clone(&join0_end),
        join2_end: Arc::clone(&join2_end),
    };
    let write0_sink = write0_end.sink();
    let join0_sink = join0_end.sink();
    let join2_sink = join2_end.sink();
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        move |e: &Event| {
            write0_sink(e);
            join0_sink(e);
            join2_sink(e)
        },
    )
    .unwrap();
    for id in 0..4 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // B's piece of task 2 joined while A was in its fix step: A's fix ended
    // only after the join of task 2, which the gate proves, and A's older
    // piece of task 1 was on its line the whole time.
    assert!(read(&main_repo.join("a.txt")).contains("0 written"));
    assert!(read(&main_repo.join("b.txt")).contains("1 written"));
    assert!(read(&main_repo.join("c.txt")).contains("2 written"));
    assert!(read(&main_repo.join("b.txt")).contains("fixed"));
}

// The work ahead: an agent with no piece works on the piece the other agent
// is writing while it waits. The moment of it — when it starts and when it
// is cut. No real agent uses it yet, so every run behaves as before.

/// The worker of the one-piece test: the free agent works ahead on the piece
/// the other writes. The write waits for the work-ahead to end, so the
/// work-ahead returns before the cut and ends Ready.
struct AheadDone {
    ahead_done: Arc<Gate>,
    calls: Mutex<Vec<(Agent, usize)>>,
}

impl Worker for AheadDone {
    fn works_ahead(&self) -> bool {
        true
    }

    fn ahead(&self, agent: Agent, _copy: &Path, task: &Task, _stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        self.calls.lock().unwrap().push((agent, task.id));
        self.ahead_done.open();
        Ok(Some("ahead text".into()))
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if !self.ahead_done.wait(Duration::from_secs(60)) {
            return Err("the work-ahead did not end in time".into());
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
        Ok(String::new())
    }
}

#[test]
fn the_free_agent_works_ahead_on_the_one_piece_and_the_run_ends_done() {
    let t = Temp::new("ahead-one");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let ahead_done = Arc::new(Gate::new());
    let worker = AheadDone {
        ahead_done: Arc::clone(&ahead_done),
        calls: Mutex::new(Vec::new()),
    };
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    // The free agent worked ahead on the piece once, before the cut.
    let calls = worker.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "ahead calls: {calls:?}");
    assert_eq!(calls[0].1, 0, "the ahead piece id");
    let writer = summary.board.writer(0).expect("task 0 has a writer");
    assert_eq!(calls[0].0, writer.other(), "the free agent worked ahead");
    assert_eq!(summary.ahead.len(), 1, "ahead records");
    assert_eq!(summary.ahead[0].id, 0);
    assert_eq!(summary.ahead[0].agent, writer.other());
    match &summary.ahead[0].end {
        AheadEnd::Ready(Some(text)) => assert_eq!(text, "ahead text"),
        other => panic!("the ahead ended {other:?}"),
    }
    // The board is the same as without the work ahead: the piece is in main.
    assert!(read(&main_repo.join("one.txt")).contains("written"));
}

/// The worker of the cut test: the free agent works ahead on piece 1 — the
/// piece nobody has started, whose need piece 0 the other agent writes —
/// and blocks until piece 1's write starts; the cut is then set and the
/// work-ahead returns Cut. Piece 1 needs piece 0, so it starts when piece 0
/// is ready.
struct AheadCut {
    write1_start: Arc<EventGate>,
    calls: Mutex<Vec<(Agent, usize)>>,
}

impl Worker for AheadCut {
    fn works_ahead(&self) -> bool {
        true
    }

    fn ahead(&self, agent: Agent, _copy: &Path, task: &Task, stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        self.calls.lock().unwrap().push((agent, task.id));
        if task.id == 1 {
            // Block until piece 1's write starts.
            if !self.write1_start.wait(Duration::from_secs(60)) {
                return Err("the write of piece 1 did not start in time".into());
            }
            // The cut is set as soon as the piece is started: wait for it,
            // bounded.
            let deadline = Instant::now() + Duration::from_secs(60);
            while !stop.load(Ordering::SeqCst) {
                if Instant::now() >= deadline {
                    return Err("the cut was not set in time".into());
                }
                std::thread::yield_now();
            }
            return Ok(Some("ahead text".into()));
        }
        Ok(None)
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
fn the_work_ahead_is_cut_when_the_first_piece_is_ready_and_the_second_starts() {
    let t = Temp::new("ahead-cut");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![0], false).unwrap();
    let write1_start = Arc::new(EventGate::new(What::Write, 1, 1, true));
    let worker = AheadCut {
        write1_start: Arc::clone(&write1_start),
        calls: Mutex::new(Vec::new()),
    };
    let write1_sink = write1_start.sink();
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        move |e: &Event| write1_sink(e),
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // The free agent worked ahead on piece 1 (the piece nobody had started,
    // whose need piece 0 the other agent writes), and it was cut when piece
    // 1 was started.
    let calls = worker.calls.lock().unwrap().clone();
    let on1 = calls.iter().filter(|(_, id)| *id == 1).count();
    assert_eq!(on1, 1, "ahead calls on piece 1: {calls:?}");
    let rec = summary
        .ahead
        .iter()
        .find(|r| r.id == 1)
        .expect("a record for piece 1");
    match &rec.end {
        AheadEnd::Cut(Some(text)) => assert_eq!(text, "ahead text"),
        other => panic!("the ahead on piece 1 ended {other:?}"),
    }
    // The second piece started: it was written and both pieces joined.
    assert!(summary.board.writer(1).is_some(), "piece 1 was never written");
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert!(read(&main_repo.join("one.txt")).contains("written"));
    assert!(read(&main_repo.join("two.txt")).contains("written"));
}

/// The worker of the works_ahead-false test: ahead records its calls, so the
/// test can prove it was never called.
struct AheadNever {
    calls: Mutex<Vec<(Agent, usize)>>,
}

impl Worker for AheadNever {
    fn works_ahead(&self) -> bool {
        false
    }

    fn ahead(&self, agent: Agent, _copy: &Path, task: &Task, _stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        self.calls.lock().unwrap().push((agent, task.id));
        Ok(Some("never".into()))
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
fn with_works_ahead_false_ahead_is_never_called() {
    let t = Temp::new("ahead-never");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let worker = AheadNever {
        calls: Mutex::new(Vec::new()),
    };
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    let calls = worker.calls.lock().unwrap();
    assert!(calls.is_empty(), "ahead was called: {calls:?}");
    assert!(summary.ahead.is_empty(), "a record was kept: {:?}", summary.ahead);
}

/// The worker of the Err test: ahead fails; the run still ends Done and the
/// record says Failed.
struct AheadErr {
    calls: Mutex<Vec<usize>>,
}

impl Worker for AheadErr {
    fn works_ahead(&self) -> bool {
        true
    }

    fn ahead(&self, _agent: Agent, _copy: &Path, task: &Task, _stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        self.calls.lock().unwrap().push(task.id);
        Err("ahead failed on purpose".into())
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
fn an_ahead_that_returns_err_ends_the_run_done_and_the_record_says_failed() {
    let t = Temp::new("ahead-err");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let worker = AheadErr {
        calls: Mutex::new(Vec::new()),
    };
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    let calls = worker.calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "ahead calls: {calls:?}");
    assert_eq!(summary.ahead.len(), 1, "ahead records");
    match &summary.ahead[0].end {
        AheadEnd::Failed(why) => assert_eq!(why, "ahead failed on purpose"),
        other => panic!("the ahead ended {other:?}"),
    }
    // The Err did not fail the piece: it is in main.
    assert!(read(&main_repo.join("one.txt")).contains("written"));
}

/// The worker of the early-return test: ahead answers the first time and
/// panics if called again; the loop must not call it again for the same piece.
struct AheadEarly {
    first: Mutex<bool>,
    calls: Mutex<Vec<usize>>,
}

impl Worker for AheadEarly {
    fn works_ahead(&self) -> bool {
        true
    }

    fn ahead(&self, _agent: Agent, _copy: &Path, task: &Task, _stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        self.calls.lock().unwrap().push(task.id);
        let mut first = self.first.lock().unwrap();
        if *first {
            // The first call already happened: a second call for the same
            // piece must never reach here.
            panic!("ahead was called again for the same piece");
        }
        *first = true;
        Ok(Some("first".into()))
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
fn an_ahead_that_returns_early_is_not_called_again_for_the_same_piece() {
    let t = Temp::new("ahead-early");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let worker = AheadEarly {
        first: Mutex::new(false),
        calls: Mutex::new(Vec::new()),
    };
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    let calls = worker.calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "ahead was called again: {calls:?}");
    assert_eq!(calls[0], 0, "the ahead piece id");
}

/// The worker of the real-place test: the free agent works ahead on piece 1
/// — the piece nobody has started, whose need piece 0 the other agent
/// writes — and blocks until piece 1's write starts; the cut is then set and
/// the agent leaves an uncommitted file in its copy, so keep saves it under
/// refs/ahead/1. Piece 1 needs piece 0, so it starts when piece 0 is ready.
struct AheadReal {
    write1_start: Arc<EventGate>,
    calls: Mutex<Vec<(Agent, usize)>>,
}

impl Worker for AheadReal {
    fn works_ahead(&self) -> bool {
        true
    }

    fn ahead(&self, agent: Agent, copy: &Path, task: &Task, stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        self.calls.lock().unwrap().push((agent, task.id));
        if task.id == 1 {
            // Block until piece 1's write starts, then the cut is set.
            if !self.write1_start.wait(Duration::from_secs(60)) {
                return Err("the write of piece 1 did not start in time".into());
            }
            let deadline = Instant::now() + Duration::from_secs(60);
            while !stop.load(Ordering::SeqCst) {
                if Instant::now() >= deadline {
                    return Err("the cut was not set in time".into());
                }
                std::thread::yield_now();
            }
            // The work ahead: a file left uncommitted in the copy; keep
            // saves it under refs/ahead/1.
            std::fs::write(copy.join("ahead.txt"), "done ahead\n")
                .map_err(|e| format!("cannot write ahead.txt: {e}"))?;
            return Ok(Some("ahead text".into()));
        }
        Ok(None)
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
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
fn the_work_ahead_works_in_the_copy_and_what_was_done_lives_in_refs_ahead() {
    let t = Temp::new("ahead-real");
    let (main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["two.txt".into()], vec![0], false).unwrap();
    let write1_start = Arc::new(EventGate::new(What::Write, 1, 1, true));
    let worker = AheadReal {
        write1_start: Arc::clone(&write1_start),
        calls: Mutex::new(Vec::new()),
    };
    let write1_sink = write1_start.sink();
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        move |e: &Event| write1_sink(e),
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // The free agent worked ahead on piece 1 (the piece nobody had started,
    // whose need piece 0 the other agent writes), and it was cut when piece
    // 1 was started.
    let calls = worker.calls.lock().unwrap().clone();
    let on1 = calls.iter().filter(|(_, id)| *id == 1).count();
    assert_eq!(on1, 1, "ahead calls on piece 1: {calls:?}");
    let writer = summary.board.writer(0).expect("task 0 has a writer");
    let free = writer.other();
    assert!(
        calls.iter().any(|(a, id)| *a == free && *id == 1),
        "the free agent worked ahead: {calls:?}"
    );
    let rec = summary
        .ahead
        .iter()
        .find(|r| r.id == 1)
        .expect("a record for piece 1");
    match &rec.end {
        AheadEnd::Cut(Some(text)) => assert_eq!(text, "ahead text"),
        other => panic!("the ahead on piece 1 ended {other:?}"),
    }
    // What was done ahead lives in refs/ahead/1 of the free agent's copy.
    let copy = hands.copy(free);
    let kept = rec.kept.as_ref().expect("the work ahead was kept");
    assert!(
        kept.files.iter().any(|f| f == "ahead.txt"),
        "kept files: {:?}",
        kept.files
    );
    let tip = git(&copy, &["rev-parse", "refs/ahead/1"]).trim().to_string();
    assert_eq!(tip, kept.tip, "the ref holds the kept tip");
    assert!(
        git(&copy, &["show", "refs/ahead/1:ahead.txt"]).contains("done ahead"),
        "ahead.txt is in the ref"
    );
    // The copy is back on main, and the agent wrote the second piece there.
    assert_eq!(git(&copy, &["branch", "--show-current"]).trim(), "main");
    assert_eq!(summary.board.state(0), State::Joined, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    // The joined repo holds only the two pieces, never the work ahead.
    assert!(read(&main_repo.join("one.txt")).contains("written"));
    assert!(read(&main_repo.join("two.txt")).contains("written"));
    assert!(
        !main_repo.join("ahead.txt").exists(),
        "the work ahead reached main"
    );
}

// The work ahead on the next piece: the free agent works on a piece nobody
// has started — one it cannot take now and whose needs are done — while the
// other writes; and the delivery: the writer of a worked-ahead piece waits
// for the keep and receives the commits.

/// The board of the next-piece tests: three pieces on one shared file, no
/// needs, no review — one module, so the writer of the first keeps the
/// other two and the free agent cannot take any of them.
fn shared_three() -> Board {
    let mut board = Board::new();
    board.add("one", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("three", vec!["shared.txt".into()], vec![], false).unwrap();
    board
}

/// The worker of the selection test: the free agent's work ahead records
/// its calls and answers at once; the writer of the first piece waits for
/// the first work-ahead call, so the choice is made and seen before the
/// writer ends.
struct AheadSelect {
    first_call: Arc<Gate>,
    calls: Mutex<Vec<(Agent, usize)>>,
}

impl Worker for AheadSelect {
    fn works_ahead(&self) -> bool {
        true
    }

    fn ahead(&self, agent: Agent, _copy: &Path, task: &Task, _stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        self.calls.lock().unwrap().push((agent, task.id));
        self.first_call.open();
        Ok(Some("ahead text".into()))
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 0 && !self.first_call.wait(Duration::from_secs(60)) {
            return Err("the work ahead never started".into());
        }
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// "three pieces that share a file, A writing the first and B free: B works
/// ahead on the second, and not on the first."
#[test]
fn the_free_agent_works_ahead_on_the_second_piece_and_not_on_the_first() {
    let t = Temp::new("ahead-select");
    let (_main_repo, hands) = setup(&t);
    let first_call = Arc::new(Gate::new());
    let worker = AheadSelect {
        first_call: Arc::clone(&first_call),
        calls: Mutex::new(Vec::new()),
    };
    let summary = run(
        &hands,
        shared_three(),
        &worker,
        &[],
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    let calls = worker.calls.lock().unwrap().clone();
    // The first piece has a writer; the free agent is the other, and its
    // first work ahead is on the second piece.
    let writer = summary.board.writer(0).expect("task 0 has a writer");
    let free = writer.other();
    assert_eq!(
        calls.first(),
        Some(&(free, 1)),
        "the first work ahead is not on the second piece: {calls:?}"
    );
    // The first piece is never the choice while the others wait: a work
    // ahead on it can only come after the second and the third are done.
    if let Some(pos) = calls.iter().position(|(_, id)| *id == 0) {
        assert!(
            pos > 2,
            "the first piece was chosen before the others were done: {calls:?}"
        );
    }
    // All three pieces joined.
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
}

/// The worker of the on-itself test: the free agent's work ahead commits
/// "ahead one" / "ahead two" in its copy and answers at once — it never
/// waits for the cut. The writer of the first piece waits for the first
/// call, and the writer of the second piece waits for the second work-ahead
/// call, so each work ahead ends by itself before the next piece is started.
struct AheadOn {
    first_call: Arc<Gate>,
    second_call: Arc<Gate>,
    calls: Mutex<Vec<(Agent, usize)>>,
}

impl Worker for AheadOn {
    fn works_ahead(&self) -> bool {
        true
    }

    fn ahead(&self, agent: Agent, copy: &Path, task: &Task, _stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        if task.id == 0 {
            // The form-b call on the first piece, once the others are done:
            // it keeps nothing and is not part of this test.
            return Ok(None);
        }
        self.calls.lock().unwrap().push((agent, task.id));
        if task.id == 1 {
            self.first_call.open();
        } else {
            self.second_call.open();
        }
        let line = if task.id == 1 { "ahead one" } else { "ahead two" };
        append(copy, &task.files[0], &format!("{line}\n"));
        Ok(Some("ahead text".into()))
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        // The first piece waits for the first work-ahead call; the second
        // piece waits for the second, so the work ahead of each ends by
        // itself before the next piece is started.
        let gate = match task.id {
            0 => Some(&self.first_call),
            1 => Some(&self.second_call),
            _ => None,
        };
        if let Some(gate) = gate
            && !gate.wait(Duration::from_secs(60))
        {
            return Err(format!("the work ahead of piece {} never started", task.id));
        }
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// "B ends the second ahead by itself and goes on with the third."
#[test]
fn the_work_ahead_ends_by_itself_and_goes_on_with_the_next_piece() {
    let t = Temp::new("ahead-on");
    let (main_repo, hands) = setup(&t);
    let first_call = Arc::new(Gate::new());
    let second_call = Arc::new(Gate::new());
    let worker = AheadOn {
        first_call: Arc::clone(&first_call),
        second_call: Arc::clone(&second_call),
        calls: Mutex::new(Vec::new()),
    };
    let summary = run(
        &hands,
        shared_three(),
        &worker,
        &[],
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    let writer = summary.board.writer(0).expect("task 0 has a writer");
    let free = writer.other();
    // The two work-aheads: the second piece, then the third — the call on
    // the third piece is there only when the work ahead on the second ended
    // and the agent went on with the next choice.
    let calls = worker.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![(free, 1), (free, 2)],
        "the work-aheads are not the second and the third: {calls:?}"
    );
    // The work ahead on the second piece ended and the agent went on with
    // the third: the call on piece 2 is there only after piece 1's work
    // ahead ended. It ended by itself (Ready) or was cut when the writer
    // reached it — either way it kept its commit.
    let rec1 = summary
        .ahead
        .iter()
        .find(|r| r.id == 1)
        .expect("no record for piece 1");
    match &rec1.end {
        AheadEnd::Ready(_) | AheadEnd::Cut(_) => {}
        other => panic!("the work ahead on piece 1 did not end: {other:?}"),
    }
    assert!(!rec1.same, "the work ahead on piece 1 was on a piece being written");
    assert!(rec1.kept.is_some(), "the work ahead on piece 1 kept nothing");
    // All three pieces joined, and the work ahead never reached main.
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    let text = read(&main_repo.join("shared.txt"));
    assert!(!text.contains("ahead one") && !text.contains("ahead two"), "the work ahead reached main: {text}");
}

/// The worker of the cut-next test: the free agent's work ahead on the
/// second piece leaves an uncommitted file and blocks until the write of
/// that piece starts; the cut is then set and the work ahead ends Cut,
/// kept. The writer of the second piece records what its write received.
struct AheadCutNext {
    write1_start: Arc<EventGate>,
    calls: Mutex<Vec<(Agent, usize)>>,
    received: Mutex<Vec<(usize, Option<String>)>>,
}

impl Worker for AheadCutNext {
    fn works_ahead(&self) -> bool {
        true
    }

    fn ahead(&self, agent: Agent, copy: &Path, task: &Task, stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        self.calls.lock().unwrap().push((agent, task.id));
        if task.id == 1 {
            // An uncommitted file in the copy: keep saves it.
            std::fs::write(copy.join("ahead.txt"), "done ahead\n")
                .map_err(|e| format!("cannot write ahead.txt: {e}"))?;
            // Block until the write of piece 1 starts.
            if !self.write1_start.wait(Duration::from_secs(60)) {
                return Err("the write of piece 1 did not start in time".into());
            }
            // The cut is set as soon as the piece is started: wait for it,
            // bounded.
            let deadline = Instant::now() + Duration::from_secs(60);
            while !stop.load(Ordering::SeqCst) {
                if Instant::now() >= deadline {
                    return Err("the cut was not set in time".into());
                }
                std::thread::yield_now();
            }
            return Ok(Some("ahead text".into()));
        }
        Ok(None)
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, ahead: Option<&Kept>) -> Result<String, String> {
        self.received
            .lock()
            .unwrap()
            .push((task.id, ahead.map(|k| k.tip.clone())));
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// "A reaches the second while B is still on it: B is cut, A's write starts
/// after keep, and it receives the commits."
#[test]
fn the_writer_of_a_worked_ahead_piece_waits_for_the_keep_and_gets_the_commits() {
    let t = Temp::new("ahead-cut-next");
    let (main_repo, hands) = setup(&t);
    let write1_start = Arc::new(EventGate::new(What::Write, 1, 1, true));
    let worker = AheadCutNext {
        write1_start: Arc::clone(&write1_start),
        calls: Mutex::new(Vec::new()),
        received: Mutex::new(Vec::new()),
    };
    let write1_sink = write1_start.sink();
    let summary = run(
        &hands,
        shared_three(),
        &worker,
        &[],
        Duration::from_secs(60),
        move |e: &Event| write1_sink(e),
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // The work ahead on piece 1 was cut when piece 1 was started, and kept.
    let rec = summary
        .ahead
        .iter()
        .find(|r| r.id == 1)
        .expect("a record for piece 1");
    match &rec.end {
        AheadEnd::Cut(Some(text)) => assert_eq!(text, "ahead text"),
        other => panic!("the ahead on piece 1 ended {other:?}"),
    }
    let kept = rec.kept.as_ref().expect("the work ahead was kept");
    assert!(
        kept.files.iter().any(|f| f == "ahead.txt"),
        "kept files: {:?}",
        kept.files
    );
    // The writer of piece 1 received the kept commits: its write saw the
    // tip of the work ahead.
    let received = worker.received.lock().unwrap().clone();
    let got = received
        .iter()
        .find(|(id, _)| *id == 1)
        .map(|(_, tip)| tip.clone())
        .flatten();
    assert_eq!(
        got.as_ref(),
        Some(&kept.tip),
        "the write of piece 1 did not receive the kept commits: {received:?}"
    );
    // The write started after the keep: the piece joined and the work
    // ahead itself is not in main.
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
    assert!(
        !main_repo.join("ahead.txt").exists(),
        "the work ahead reached main"
    );
}

/// The worker of the none test: the free agent's work ahead fails on the
/// second piece and keeps nothing on the third; both writes start as today
/// and receive None.
struct AheadNone {
    first_call: Arc<Gate>,
    calls: Mutex<Vec<(Agent, usize)>>,
    received: Mutex<Vec<(usize, Option<String>)>>,
}

impl Worker for AheadNone {
    fn works_ahead(&self) -> bool {
        true
    }

    fn ahead(&self, agent: Agent, _copy: &Path, task: &Task, _stop: &Arc<AtomicBool>) -> Result<Option<String>, String> {
        self.calls.lock().unwrap().push((agent, task.id));
        self.first_call.open();
        if task.id == 1 {
            return Err("ahead failed on purpose".into());
        }
        Ok(None)
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 0 && !self.first_call.wait(Duration::from_secs(60)) {
            return Err("the work ahead never started".into());
        }
        self.received
            .lock()
            .unwrap()
            .push((task.id, ahead.map(|k| k.tip.clone())));
        append(
            copy,
            &task.files[0],
            &format!("{} written by {agent:?}\n", task.id),
        );
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// "the work ahead fails or keeps nothing: A's write starts and receives
/// None."
#[test]
fn a_work_ahead_that_fails_or_keeps_nothing_leaves_the_write_with_none() {
    let t = Temp::new("ahead-none");
    let (_main_repo, hands) = setup(&t);
    let first_call = Arc::new(Gate::new());
    let worker = AheadNone {
        first_call: Arc::clone(&first_call),
        calls: Mutex::new(Vec::new()),
        received: Mutex::new(Vec::new()),
    };
    let summary = run(
        &hands,
        shared_three(),
        &worker,
        &[],
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // The records: piece 1 failed, piece 2 kept nothing.
    let rec1 = summary.ahead.iter().find(|r| r.id == 1).expect("piece 1");
    match &rec1.end {
        AheadEnd::Failed(why) => assert_eq!(why, "ahead failed on purpose"),
        other => panic!("the ahead on piece 1 ended {other:?}"),
    }
    assert!(rec1.kept.is_none(), "the failed work ahead kept something");
    let rec2 = summary.ahead.iter().find(|r| r.id == 2).expect("piece 2");
    // The work ahead on piece 2 kept nothing: it ends Nothing, or Cut when
    // the writer had already started the piece — either way it kept nothing.
    match &rec2.end {
        AheadEnd::Nothing | AheadEnd::Cut(None) => {}
        other => panic!("the ahead on piece 2 ended {other:?}"),
    }
    assert!(rec2.kept.is_none(), "the work ahead that kept nothing kept something");
    // The writes of pieces 1 and 2 started and received None.
    let received = worker.received.lock().unwrap().clone();
    for id in [1, 2] {
        let got = received
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, tip)| tip.clone())
            .flatten();
        assert_eq!(got, None, "the write of piece {id} received a work ahead: {received:?}");
    }
}

/// "one piece only: as today, and the final text says 'not delivered'."
#[test]
fn the_final_text_says_not_delivered_for_work_ahead_on_the_piece_being_written() {
    let t = Temp::new("ahead-not-delivered");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["one.txt".into()], vec![], false).unwrap();
    let ahead_done = Arc::new(Gate::new());
    let worker = AheadDone {
        ahead_done: Arc::clone(&ahead_done),
        calls: Mutex::new(Vec::new()),
    };
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        |_| {},
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    assert_eq!(summary.ahead.len(), 1, "ahead records");
    assert!(
        summary.ahead[0].same,
        "the work ahead was not on the piece being written"
    );
    let plan = dsh_pair::plan::Plan::parse(
        r#"{"goal": "ship", "tasks": [{"title": "one", "request": "r", "files": ["one.txt"], "minutes": 1, "review": false}]}"#,
    )
    .unwrap();
    let text = dsh_pair::gocmd::build_final_text(&plan, &summary, &[], &[], 1.0, &None, &[]);
    let line = text
        .lines()
        .find(|l| l.starts_with("- A: one,"))
        .unwrap_or_else(|| panic!("no work-ahead line in: {text}"));
    assert!(
        line.contains(", not delivered"),
        "the line does not say not delivered: {line}"
    );
}

// The early write: the agent that begins a piece keeps it. A free agent may
// start for real a Ready piece that shares files with the open work of the
// other agent, when all its needs are done or are being written by the
// other; the piece is Writing with this writer, as any write, and it is
// never cut. These tests use real git copies and events, never time.

/// The worker of the early-write tests: it writes early, and each write
/// appends one line "{id} line" to the piece's first file — the same text
/// whatever the agent, so a run with early writes can be compared with a run
/// without them.
struct EarlyLine;

impl Worker for EarlyLine {
    fn works_ahead(&self) -> bool {
        true
    }

    fn writes_early(&self) -> bool {
        true
    }

    fn write(&self, _agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        append(copy, &task.files[0], &format!("{} line\n", task.id));
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// The worker of the run without early writes: the same line, but no work
/// ahead and no early write — the plain baseline to compare against.
struct PlainLine;

impl Worker for PlainLine {
    fn write(&self, _agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        append(copy, &task.files[0], &format!("{} line\n", task.id));
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// The worker of the gated test: the writer of the first piece stages its
/// line as the other's draft (uncommitted), opens the hands gate so the free
/// agent's peek sees it, waits for the free agent's write, then commits. The
/// free agent writes the second piece on top of the draft.
struct EarlyGated {
    gate: Arc<dsh_pair::hands::Gate>,
    x_done: Arc<Gate>,
    calls: Mutex<Vec<(Agent, usize)>>,
}

impl Worker for EarlyGated {
    fn works_ahead(&self) -> bool {
        true
    }

    fn writes_early(&self) -> bool {
        true
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        self.calls.lock().unwrap().push((agent, task.id));
        if task.id == 0 {
            // The writer of the first piece: stage "0 line" as the other's
            // draft, open the gate so the peek sees it, wait for the free
            // agent's write, then commit.
            let path = copy.join(&task.files[0]);
            std::fs::write(&path, "0 line\n").unwrap();
            git(copy, &["add", &task.files[0]]);
            self.gate.open();
            if !self.x_done.wait(Duration::from_secs(60)) {
                return Err("the free agent never wrote".into());
            }
            git(copy, &["commit", "-qm", "0 line"]);
            return Ok(String::new());
        }
        // The free agent's write of the second piece, on top of the draft.
        append(copy, &task.files[0], &format!("{} line\n", task.id));
        self.x_done.open();
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// "three pieces on one file, each on its own lines; Y writes the first, X
/// begins the second early, Y ends and takes the third or waits by the rule.
/// All three are joined, in main with the content of a run without early
/// writes, and nobody was cut."
#[test]
fn three_pieces_early_write_join_with_the_content_of_a_run_without_early_writes() {
    // The run without early writes: the baseline content of the shared file.
    let t_ref = Temp::new("early-ref");
    let (ref_repo, ref_hands) = setup(&t_ref);
    let ref_summary = run(&ref_hands, shared_three(), &PlainLine, &[], Duration::from_secs(60), |_| {})
        .unwrap();
    assert!(ref_summary.stopped.is_none(), "reference stopped: {:?}", ref_summary.stopped);
    let mut want: Vec<String> = read(&ref_repo.join("shared.txt")).lines().map(str::to_string).collect();
    want.sort();

    // The run with early writes: the gate holds the free agent's peek until
    // the first piece is staged as the other's draft.
    let t = Temp::new("early-three");
    let (main_repo, hands) = setup(&t);
    let gate = hands.arm_early_gate();
    let x_done = Arc::new(Gate::new());
    let worker = EarlyGated {
        gate: Arc::clone(&gate),
        x_done: Arc::clone(&x_done),
        calls: Mutex::new(Vec::new()),
    };
    let summary = run(&hands, shared_three(), &worker, &[], Duration::from_secs(60), |_| {})
        .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // All three pieces joined. The early-written piece was not cut — it is
    // in the early records, landed clean (form b, which does not change, may
    // keep its own record and is not part of this).
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    // The early write: piece 1, landed clean.
    let rec = summary.early.iter().find(|r| r.id == 1).expect("an early record for piece 1");
    assert_eq!(rec.land, dsh_pair::pair::Land::Clean, "the early piece did not land clean");
    // The shared file in main holds the same lines as the run without early
    // writes (the order of the joins may differ, so the lines are compared
    // as a set).
    let mut got: Vec<String> = read(&main_repo.join("shared.txt")).lines().map(str::to_string).collect();
    got.sort();
    assert_eq!(got, want, "the content differs");
}

/// The worker of the draft test: the writer of the first piece leaves an
/// extra file uncommitted (the draft) so the free agent's peek captures it,
/// waits until the free agent has written (so its peek is done), then removes
/// the draft and commits its line — its own write ends clean. The draft was
/// uncommitted only while the free agent peeked; it is never committed and
/// never reaches main.
struct EarlyDraft {
    gate: Arc<dsh_pair::hands::Gate>,
    x_peeked: Arc<Gate>,
    x_done: Arc<Gate>,
}

impl Worker for EarlyDraft {
    fn works_ahead(&self) -> bool {
        true
    }

    fn writes_early(&self) -> bool {
        true
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 0 {
            // The writer of the first piece: write "0 line" and leave
            // draft.txt uncommitted, open the gate so the free agent peeks.
            std::fs::write(copy.join(&task.files[0]), "0 line\n").unwrap();
            std::fs::write(copy.join("draft.txt"), "draft\n").unwrap();
            self.gate.open();
            // Wait for the free agent's write (its peek is done), then drop
            // the draft and commit the line, so this write ends clean.
            if !self.x_peeked.wait(Duration::from_secs(60)) {
                return Err("the free agent never wrote".into());
            }
            let _ = std::fs::remove_file(copy.join("draft.txt"));
            git(copy, &["add", &task.files[0]]);
            git(copy, &["commit", "-qm", "0 line", "--", &task.files[0]]);
            return Ok(String::new());
        }
        // The free agent's write of the second piece, on top of the draft:
        // its peek is already done, so signal the writer, then write.
        self.x_peeked.open();
        append(copy, &task.files[0], &format!("{} line\n", task.id));
        self.x_done.open();
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// "the unfinished draft of Y never reaches main through the commits of X."
/// Y leaves draft.txt uncommitted; the free agent's peek takes it as the
/// draft commit, which is below start, so the cherry-pick never carries it.
#[test]
fn the_unfinished_draft_of_y_never_reaches_main_through_the_commits_of_x() {
    let t = Temp::new("early-draft");
    let (main_repo, hands) = setup(&t);
    let gate = hands.arm_early_gate();
    let x_peeked = Arc::new(Gate::new());
    let x_done = Arc::new(Gate::new());
    let worker = EarlyDraft {
        gate: Arc::clone(&gate),
        x_peeked: Arc::clone(&x_peeked),
        x_done: Arc::clone(&x_done),
    };
    let summary = run(&hands, shared_three(), &worker, &[], Duration::from_secs(60), |_| {})
        .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    // The draft never reached main: draft.txt is not there, and the shared
    // file carries only the pieces' lines.
    assert!(
        !main_repo.join("draft.txt").exists(),
        "the draft reached main"
    );
    let text = read(&main_repo.join("shared.txt"));
    assert!(text.contains("0 line") && text.contains("1 line"), "the pieces are not in main: {text}");
    assert!(!text.contains("draft"), "the draft text reached main: {text}");
}

/// The worker of the conflict test: the free agent's early write builds on
/// the base with no shared file (it creates shared.txt "one"), and the other
/// agent creates shared.txt "zero" — the cherry-pick of the early commit on
/// top of main conflicts. settle records the files and commits its own line.
struct ConflictSettle {
    a_wrote: Arc<Gate>,
    settled_files: Mutex<Vec<String>>,
    settle_answer: Result<String, String>,
}

impl Worker for ConflictSettle {
    fn works_ahead(&self) -> bool {
        true
    }

    fn writes_early(&self) -> bool {
        true
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        match task.id {
            1 => {
                // The free agent's early write: create shared.txt "one" on
                // the base, then let the other agent go.
                std::fs::write(copy.join(&task.files[0]), "one\n").unwrap();
                git(copy, &["add", &task.files[0]]);
                git(copy, &["commit", "-qm", "one"]);
                self.a_wrote.open();
                Ok(String::new())
            }
            0 => {
                // The other agent: wait for the free agent's peek+write, then
                // create shared.txt "zero".
                if !self.a_wrote.wait(Duration::from_secs(60)) {
                    return Err("the free agent never wrote".into());
                }
                std::fs::write(copy.join(&task.files[0]), "zero\n").unwrap();
                git(copy, &["add", &task.files[0]]);
                git(copy, &["commit", "-qm", "zero"]);
                Ok(String::new())
            }
            _ => {
                // A normal write (a retry after settle Err): append.
                append(copy, &task.files[0], &format!("{} line\n", task.id));
                Ok(String::new())
            }
        }
    }

    fn settle(
        &self,
        _agent: Agent,
        copy: &Path,
        task: &Task,
        _kept: &Kept,
        conflict: &[String],
    ) -> Result<String, String> {
        self.settled_files.lock().unwrap().extend(conflict.iter().cloned());
        match &self.settle_answer {
            Ok(_) => {
                std::fs::write(copy.join(&task.files[0]), format!("settled {}\n", task.id)).unwrap();
                git(copy, &["add", &task.files[0]]);
                git(copy, &["commit", "-qm", "settled"]);
                self.settle_answer.clone()
            }
            Err(e) => Err(e.clone()),
        }
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// "a conflict: settle is called with the right files, and its commit is what
/// is joined."
#[test]
fn a_conflict_sends_the_files_to_settle_and_its_commit_is_what_is_joined() {
    let t = Temp::new("early-conflict");
    let (main_repo, hands) = setup(&t);
    let a_wrote = Arc::new(Gate::new());
    let worker = ConflictSettle {
        a_wrote: Arc::clone(&a_wrote),
        settled_files: Mutex::new(Vec::new()),
        settle_answer: Ok("settled".into()),
    };
    let summary = run(&hands, shared_three(), &worker, &[], Duration::from_secs(60), |_| {})
        .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // settle was called with the conflicted file.
    let files = worker.settled_files.lock().unwrap().clone();
    assert!(files.iter().any(|f| f == "shared.txt"), "settle files: {files:?}");
    // The early write landed settled.
    let rec = summary.early.iter().find(|r| r.id == 1).expect("an early record for piece 1");
    assert_eq!(rec.land, dsh_pair::pair::Land::Settled, "the early piece did not land settled");
    // settle's commit is what is joined: main carries "settled".
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    let text = read(&main_repo.join("shared.txt"));
    assert!(text.contains("settled"), "settle's commit is not in main: {text}");
}

/// "settle returns Err: the piece is written again and the run ends well."
#[test]
fn a_settle_that_returns_err_rewrites_the_piece_and_the_run_ends() {
    let t = Temp::new("early-settle-err");
    let (main_repo, hands) = setup(&t);
    let a_wrote = Arc::new(Gate::new());
    let worker = ConflictSettle {
        a_wrote: Arc::clone(&a_wrote),
        settled_files: Mutex::new(Vec::new()),
        settle_answer: Err("settle failed on purpose".into()),
    };
    let summary = run(&hands, shared_three(), &worker, &[], Duration::from_secs(60), |_| {})
        .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    // The early write of piece 1 landed retried: settle returned Err, so the
    // piece was tried again, as a normal write.
    let rec1 = summary
        .early
        .iter()
        .find(|r| r.id == 1)
        .expect("an early record for piece 1");
    assert_eq!(rec1.land, dsh_pair::pair::Land::Retried, "the early piece did not land retried");
    // The piece was written again and joined: all three Joined, run ends well.
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    assert!(main_repo.join("shared.txt").exists(), "the piece was not rewritten");
}

/// The worker of the Stuck-base test: the first piece is written and fixed,
/// and a check that fails while "0 line" is in the file makes it end Stuck.
/// The free agent's early write of the second piece waits for the first; when
/// the first ends Stuck, the early write is settled (settle is called, its
/// commit is the piece). settle appends "settled".
struct StuckBase {
    settled: Mutex<Vec<Vec<String>>>,
}

impl Worker for StuckBase {
    fn works_ahead(&self) -> bool {
        true
    }

    fn writes_early(&self) -> bool {
        true
    }

    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        append(copy, &task.files[0], &format!("{} line\n", task.id));
        Ok(String::new())
    }

    fn fix(&self, _agent: Agent, copy: &Path, task: &Task, _report: &str) -> Result<String, String> {
        append(copy, &task.files[0], "fixed\n");
        Ok(String::new())
    }

    fn settle(
        &self,
        _agent: Agent,
        copy: &Path,
        task: &Task,
        _kept: &Kept,
        conflict: &[String],
    ) -> Result<String, String> {
        self.settled.lock().unwrap().push(conflict.to_vec());
        append(copy, &task.files[0], "settled\n");
        Ok("settled".into())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// "the first piece ends Stuck: P is settled, and the run ends."
#[test]
fn the_first_piece_ending_stuck_settles_the_early_piece_and_the_run_ends() {
    let t = Temp::new("early-stuck-base");
    let (_main_repo, hands) = setup(&t);
    let mut board = Board::new();
    board.add("one", vec!["shared.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["shared.txt".into()], vec![], false).unwrap();
    // A check that fails while "0 line" is in shared.txt: the first piece's
    // join goes Red, its fix goes Red again, and it ends Stuck.
    let check = Check {
        dir: ".".into(),
        args: vec!["/bin/sh".into(), "-c".into(), "! grep -q '0 line' shared.txt".into()],
        paths: vec![],
    };
    let worker = StuckBase {
        settled: Mutex::new(Vec::new()),
    };
    let summary = run(&hands, board, &worker, &[check], Duration::from_secs(60), |_| {})
        .unwrap();
    // settle was called with no conflict files (the base ended Stuck).
    let settled = worker.settled.lock().unwrap().clone();
    assert_eq!(settled.len(), 1, "settle calls: {settled:?}");
    assert!(settled[0].is_empty(), "settle conflict files: {:?}", settled[0]);
    // The early write landed settled.
    let rec = summary.early.iter().find(|r| r.id == 1).expect("an early record for piece 1");
    assert_eq!(rec.land, dsh_pair::pair::Land::Settled, "the early piece did not land settled");
    // The first piece ends Stuck; the run ends.
    assert_eq!(summary.board.state(0), State::Stuck, "task 0");
    assert_eq!(summary.board.state(1), State::Joined, "task 1");
}

/// The worker of the chain test: the write of piece 0 waits for the start of
/// the write of 1, the write of piece 1 for the start of the write of 2, and
/// the write of piece 2 for the end of the join of 0. Each write then
/// replaces line 5 + 10 * id of far.txt with "piece ID" and commits.
struct ChainEarly {
    write1_started: Arc<EventGate>,
    write2_started: Arc<EventGate>,
    join0_ended: Arc<EventGate>,
}

impl Worker for ChainEarly {
    fn works_ahead(&self) -> bool {
        true
    }

    fn writes_early(&self) -> bool {
        true
    }

    fn write(&self, _agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        let limit = Duration::from_secs(20);
        if task.id == 0 && !self.write1_started.wait(limit) {
            return Err("the write of piece 1 never started".into());
        }
        if task.id == 1 && !self.write2_started.wait(limit) {
            return Err("the write of piece 2 never started".into());
        }
        if task.id == 2 && !self.join0_ended.wait(limit) {
            return Err("the join of piece 0 never ended".into());
        }
        let path = copy.join(&task.files[0]);
        let mut lines: Vec<String> = read(&path).lines().map(str::to_string).collect();
        lines[5 + 10 * task.id - 1] = format!("piece {}", task.id);
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        git(copy, &["add", &task.files[0]]);
        git(copy, &["commit", "-qm", &format!("piece {}", task.id)]);
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, copy: &Path, task: &Task, _report: &str) -> Result<String, String> {
        append(copy, &task.files[0], &format!("{} line\n", task.id));
        Ok(String::new())
    }
}

/// "two early writes in a chain land in order": three pieces on one file, no
/// needs, no review. The write of piece 0 holds until the write of 1 has
/// started; the early writes of pieces 1 and 2 wait for each other's start,
/// so the chain runs in order and both land clean.
#[test]
fn two_early_writes_in_a_chain_land_in_order() {
    let t = Temp::new("early-chain");
    let (main_repo, hands) = setup(&t);
    // far.txt with 30 lines, committed in the main repo before the run.
    let far: String = (1..=30).map(|n| format!("line {n}\n")).collect();
    std::fs::write(main_repo.join("far.txt"), far).unwrap();
    git(&main_repo, &["add", "far.txt"]);
    git(&main_repo, &["commit", "-qm", "far.txt"]);
    let mut board = Board::new();
    board.add("one", vec!["far.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["far.txt".into()], vec![], false).unwrap();
    board.add("three", vec!["far.txt".into()], vec![], false).unwrap();
    // The gates: the write of 0 waits for the start of the write of 1; the
    // write of 1 for the start of the write of 2; the write of 2 for the end
    // of the join of 0. Each with a limit of 20 seconds.
    let write1_started = Arc::new(EventGate::new(What::Write, 1, 1, true));
    let write2_started = Arc::new(EventGate::new(What::Write, 2, 1, true));
    let join0_ended = Arc::new(EventGate::new(What::Join, 0, 1, false));
    let worker = ChainEarly {
        write1_started: Arc::clone(&write1_started),
        write2_started: Arc::clone(&write2_started),
        join0_ended: Arc::clone(&join0_ended),
    };
    let s0 = join0_ended.sink();
    let s1 = write1_started.sink();
    let s2 = write2_started.sink();
    // Piece 0 is an entry of B's own line: count the Join events that carry it.
    let piece0_joins = Arc::new(AtomicUsize::new(0));
    let piece0_joins_seen = Arc::clone(&piece0_joins);
    let summary = run(
        &hands,
        board,
        &worker,
        &[],
        Duration::from_secs(60),
        move |e: &Event| {
            s0(e);
            s1(e);
            s2(e);
            if e.what == What::Join && e.joined.contains(&0) {
                piece0_joins_seen.fetch_add(1, Ordering::SeqCst);
            }
        },
    )
    .unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    // The two early writes: pieces 1 and 2, both clean.
    let mut early = summary.early.clone();
    early.sort_by_key(|r| r.id);
    assert_eq!(early.len(), 2, "early records: {:?}", summary.early);
    assert_eq!(early[0].id, 1, "the early pieces: {:?}", early);
    assert_eq!(early[1].id, 2, "the early pieces: {:?}", early);
    for rec in &early {
        assert_eq!(rec.land, dsh_pair::pair::Land::Clean, "the early piece {} did not land clean", rec.id);
    }
    // far.txt in main: the three changed lines and the other 27 intact.
    let far = read(&main_repo.join("far.txt"));
    let lines: Vec<&str> = far.lines().collect();
    assert_eq!(lines.len(), 30, "far.txt: {far:?}");
    assert_eq!(lines[4], "piece 0", "far.txt: {far:?}");
    assert_eq!(lines[14], "piece 1", "far.txt: {far:?}");
    assert_eq!(lines[24], "piece 2", "far.txt: {far:?}");
    for n in 1..=30 {
        if n == 5 || n == 15 || n == 25 {
            continue;
        }
        assert_eq!(lines[n - 1], &format!("line {n}"), "far.txt line {n}: {far:?}");
    }
    // Piece 0 is an entry of B's own line: it appears once in far.txt, and
    // it is in the joined list of exactly one Join event, while B writes
    // piece 2 early.
    assert_eq!(lines.iter().filter(|l| **l == "piece 0").count(), 1, "far.txt: {far:?}");
    assert_eq!(
        piece0_joins.load(Ordering::SeqCst),
        1,
        "piece 0 is in the joined list of {} Join events",
        piece0_joins.load(Ordering::SeqCst)
    );
}

/// The worker of the free-agent test: the write of piece 0 waits for the
/// gate "one is written", then writes and commits; the write of piece 1
/// writes, commits and opens that gate as its last act; the write of piece
/// 2 creates the FLAG file as its first act, then writes and commits. Each
/// write replaces line 5 + 10 * id of far.txt with "piece ID".
struct FreeAgent {
    one_written: Arc<Gate>,
    flag: PathBuf,
}

impl Worker for FreeAgent {
    fn works_ahead(&self) -> bool {
        true
    }

    fn writes_early(&self) -> bool {
        true
    }

    fn write(&self, _agent: Agent, copy: &Path, task: &Task, _ahead: Option<&Kept>) -> Result<String, String> {
        if task.id == 0 && !self.one_written.wait(Duration::from_secs(20)) {
            return Err("the write of piece 1 never ended".into());
        }
        if task.id == 2 {
            std::fs::write(&self.flag, "flag\n").unwrap();
        }
        let path = copy.join(&task.files[0]);
        let mut lines: Vec<String> = read(&path).lines().map(str::to_string).collect();
        lines[5 + 10 * task.id - 1] = format!("piece {}", task.id);
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        git(copy, &["add", &task.files[0]]);
        git(copy, &["commit", "-qm", &format!("piece {}", task.id)]);
        if task.id == 1 {
            self.one_written.open();
        }
        Ok(String::new())
    }

    fn review(&self, _agent: Agent, _copy: &Path, _task: &Task, _diff: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn fix(&self, _agent: Agent, copy: &Path, task: &Task, _report: &str) -> Result<String, String> {
        append(copy, &task.files[0], &format!("{} line\n", task.id));
        Ok(String::new())
    }
}

/// "a free agent begins early while the other waits for its base": three
/// pieces on one file, no needs, no review. The write of piece 0 waits for
/// the write of piece 1 to end; piece 1 is an early write and piece 2 the
/// early write of the other agent, begun on top of what the first kept
/// while it waits. The join of piece 0 carries a check that waits for a
/// FLAG file the write of piece 2 creates, so the join cannot end before
/// the write of 2 has begun, and that can only begin while the first is
/// in its wait.
#[test]
fn a_free_agent_begins_early_while_the_other_waits_for_its_base() {
    let t = Temp::new("early-free-agent");
    let (main_repo, hands) = setup(&t);
    // far.txt with 30 lines, committed in the main repo before the run.
    let far: String = (1..=30).map(|n| format!("line {n}\n")).collect();
    std::fs::write(main_repo.join("far.txt"), far).unwrap();
    git(&main_repo, &["add", "far.txt"]);
    git(&main_repo, &["commit", "-qm", "far.txt"]);
    let mut board = Board::new();
    board.add("one", vec!["far.txt".into()], vec![], false).unwrap();
    board.add("two", vec!["far.txt".into()], vec![], false).unwrap();
    board.add("three", vec!["far.txt".into()], vec![], false).unwrap();
    // The FLAG file of the check, in the temp folder, which does not exist
    // at the start; the check waits for it, up to 20 seconds.
    let flag = t.root.join("FLAG");
    assert!(!flag.exists());
    let check = Check {
        dir: t.root.clone(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            "i=0; while [ ! -e FLAG ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done; [ -e FLAG ]".into(),
        ],
        paths: vec![],
    };
    let one_written = Arc::new(Gate::new());
    let worker = FreeAgent {
        one_written: Arc::clone(&one_written),
        flag: flag.clone(),
    };
    let summary = run(&hands, board, &worker, &[check], Duration::from_secs(60), |_| {}).unwrap();
    assert!(summary.stopped.is_none(), "stopped: {:?}", summary.stopped);
    for id in 0..3 {
        assert_eq!(summary.board.state(id), State::Joined, "task {id}");
    }
    // The two early writes: pieces 1 and 2, both clean.
    let mut early = summary.early.clone();
    early.sort_by_key(|r| r.id);
    assert_eq!(early.len(), 2, "early records: {:?}", summary.early);
    assert_eq!(early[0].id, 1, "the early pieces: {:?}", early);
    assert_eq!(early[1].id, 2, "the early pieces: {:?}", early);
    for rec in &early {
        assert_eq!(rec.land, dsh_pair::pair::Land::Clean, "the early piece {} did not land clean", rec.id);
    }
    // far.txt in main: the three changed lines and the other 27 intact.
    let far = read(&main_repo.join("far.txt"));
    let lines: Vec<&str> = far.lines().collect();
    assert_eq!(lines.len(), 30, "far.txt: {far:?}");
    assert_eq!(lines[4], "piece 0", "far.txt: {far:?}");
    assert_eq!(lines[14], "piece 1", "far.txt: {far:?}");
    assert_eq!(lines[24], "piece 2", "far.txt: {far:?}");
    for n in 1..=30 {
        if n == 5 || n == 15 || n == 25 {
            continue;
        }
        assert_eq!(lines[n - 1], &format!("line {n}"), "far.txt line {n}: {far:?}");
    }
    assert!(flag.exists(), "the write of piece 2 never created the FLAG");
}
