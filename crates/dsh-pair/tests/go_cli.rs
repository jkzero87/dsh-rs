//! go_cli — the `go` subcommand against the fake `dsh-rs serve`, never a
//! real engine: the built `dsh-pair go` runs with `--agent-bin` pointing at
//! `tests/fake_serve.sh`, a temporary `--home` and a temporary repo on
//! branch main. Every test spawns the binary as a child and reads the wire
//! off its stdout: stdout carries only the wire, one JSON object per line.
//! The fake is steered only by the environment variables of the child
//! (`Command::env`, inherited by the serve children), never with
//! std::env::set_var — the tests run at the same time. Every git command of
//! these tests is `git -C` with the full path, in a temporary folder only.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The fake serve script of task 5, beside this test file.
fn fake() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_serve.sh"))
}

/// The real binary of the tests.
fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dsh-pair"))
}

/// Runs git with -C and the full path of `dir`, and panics when it fails.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git -C {} {args:?}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The count of commits on HEAD of a repo.
fn commits(dir: &Path) -> usize {
    git(dir, &["rev-list", "--count", "HEAD"])
        .trim()
        .parse()
        .unwrap()
}

/// A temp folder with a repo on branch main (one commit) and an empty home
/// folder beside it, removed when the test ends.
struct Temp {
    root: PathBuf,
}

impl Temp {
    fn new(name: &str) -> Temp {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "dsh-pair-go-cli-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "tester"]);
        git(&repo, &["config", "user.email", "tester@localhost"]);
        std::fs::write(repo.join("README.md"), "read me\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-qm", "initial"]);
        std::fs::create_dir_all(root.join("home")).unwrap();
        Temp { root }
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// The `go` command of this temp: the temp repo on main, the temp home,
    /// the fake serve as the agent bin, the two fake URLs (a non-http URL
    /// skips the engine precheck, and no real engine is touched) and the
    /// goal. The caller sets the fake's mode with env and the stdios it
    /// needs.
    fn go(&self) -> Command {
        self.go_with("ship")
    }

    /// The `go` command of this temp with the goal of the caller.
    fn go_with(&self, goal: &str) -> Command {
        let mut cmd = Command::new(bin());
        cmd.arg("go")
            .arg("--repo")
            .arg(self.repo())
            .arg("--home")
            .arg(self.home())
            .arg("--agent-bin")
            .arg(fake())
            .arg("--url-a")
            .arg("fake:a")
            .arg("--url-b")
            .arg("fake:b")
            .arg(goal);
        cmd
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Every line of go's stdout as one JSON object; a line that is not one
/// panics — stdout carries only the wire, one JSON object per line.
fn wire_lines<R: BufRead>(reader: R) -> Vec<Value> {
    let mut out = Vec::new();
    for line in reader.lines() {
        let line = line.unwrap();
        if line.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("the wire line is not JSON: {line}: {e}"));
        assert!(v.is_object(), "the wire line is not an object: {line}");
        out.push(v);
    }
    out
}

/// The kind word of one wire line.
fn kind(v: &Value) -> &str {
    v["kind"]
        .as_str()
        .unwrap_or_else(|| panic!("the wire line has no kind: {v}"))
}

/// The lines of one kind, in order.
fn of_kind<'a>(lines: &'a [Value], want: &str) -> Vec<&'a Value> {
    lines.iter().filter(|v| kind(v) == want).collect()
}

/// "a plan of two tasks emits a `plan` line, `step` lines at each start and
/// end for write/review/fix/join, `frame` lines from the fake serve, and
/// exactly one last `final` line with `ok:true` and a text naming the done
/// tasks, files, checks, minutes and stopped reason."
#[test]
fn the_two_task_plan_emits_the_wire_and_ends_ok() {
    let t = Temp::new("full");
    let mut child = t
        .go()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // Every line is a wire line of one kind: stdout carries only the wire.
    for v in &lines {
        assert!(
            matches!(kind(v), "plan" | "step" | "frame" | "final"),
            "the wire line is not of a kind: {v}"
        );
    }

    // The plan line: the two tasks of the plan, and no task in a need.
    let plans = of_kind(&lines, "plan");
    assert_eq!(plans.len(), 1, "not one plan line: {lines:?}");
    let tasks = plans[0]["plan"]["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no tasks in the plan line: {}", plans[0]));
    assert_eq!(tasks.len(), 2, "the plan is not of two tasks: {}", plans[0]);
    for (i, title) in ["one", "two"].iter().enumerate() {
        assert_eq!(
            tasks[i]["title"], *title,
            "the plan task {i} is not {title}: {}",
            plans[0]
        );
        let needs = &tasks[i]["needs"];
        assert!(
            needs.is_null() || needs.as_array().is_none_or(Vec::is_empty),
            "the plan task carries a need: {}",
            tasks[i]
        );
    }

    // The step lines: write, review, fix and join, each started and ended,
    // and paired per agent, task and word.
    let steps = of_kind(&lines, "step");
    assert!(!steps.is_empty(), "no step line: {lines:?}");
    let mut counts: HashMap<(String, usize, String), [usize; 2]> = HashMap::new();
    for s in &steps {
        let agent = s["agent"].as_str().unwrap_or_else(|| panic!("no agent: {s}"));
        assert!(agent == "A" || agent == "B", "the step names {agent}: {s}");
        let task = s["task"].as_u64().unwrap_or_else(|| panic!("no task: {s}")) as usize;
        let word = s["step"].as_str().unwrap_or_else(|| panic!("no step word: {s}"));
        assert!(
            matches!(word, "write" | "review" | "fix" | "join"),
            "the step word is {word}: {s}"
        );
        let started = s["started"].as_bool().unwrap_or_else(|| panic!("no started: {s}"));
        *counts
            .entry((agent.to_string(), task, word.to_string()))
            .or_default()
            .get_mut(started as usize)
            .unwrap() += 1;
    }
    let words: HashSet<&str> = steps
        .iter()
        .map(|s| s["step"].as_str().unwrap())
        .collect();
    for word in ["write", "review", "fix", "join"] {
        assert!(words.contains(word), "no {word} step line: {steps:?}");
    }
    for ((_, _, word), [starts, ends]) in &counts {
        assert_eq!(
            starts, ends,
            "the {word} steps do not pair at each start and end: {steps:?}"
        );
    }
    let write_tasks: HashSet<usize> = steps
        .iter()
        .filter(|s| s["step"] == "write" && s["started"] == true)
        .map(|s| s["task"].as_u64().unwrap() as usize)
        .collect();
    assert!(
        write_tasks.contains(&0) && write_tasks.contains(&1),
        "the two tasks were not both written: {steps:?}"
    );

    // The frame lines from the fake serve: the planner's frames with no
    // task, and the run steps' frames with their task, every frame an
    // object as it came.
    let frames = of_kind(&lines, "frame");
    assert!(!frames.is_empty(), "no frame line: {lines:?}");
    assert!(
        frames
            .iter()
            .any(|f| f["agent"] == "B" && f["task"].is_null()),
        "no planner frame of agent B: {frames:?}"
    );
    assert!(
        frames.iter().any(|f| f["task"].is_number()),
        "no frame of a run step: {frames:?}"
    );
    for f in &frames {
        assert!(f["frame"].is_object(), "the frame is not an object: {f}");
    }

    // Exactly one final line, last, with ok:true and a text naming the done
    // tasks, their files, the checks, the minutes and why it stopped.
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(
        kind(lines.last().unwrap()),
        "final",
        "the final line is not the last: {lines:?}"
    );
    let last = finals[0];
    assert_eq!(last["ok"], true, "the final is not ok: {last}");
    let text = last["text"].as_str().unwrap_or_else(|| panic!("no final text: {last}"));
    for piece in [
        "tasks done",
        "one",
        "two",
        "a.txt",
        "b.txt",
        "checks",
        "minutes:",
        "work:",
        "waited",
        "ran to its end",
    ] {
        assert!(
            text.contains(piece),
            "the final text does not name {piece}: {text}"
        );
    }
}

/// "a divided goal plans itself." The goal carries an introduction and
/// two TASK blocks, TASK 1 on a.txt and TASK 2 on b.txt: go builds the
/// plan itself — zero planner calls (`planner_replies` is 0) and zero
/// coverage checks (no frame of agent A with task null) — the plan line
/// carries the goal's two titles, one final line ok:true, and the repo
/// committed.
#[test]
fn a_divided_goal_plans_itself_and_reaches_its_end() {
    let t = Temp::new("divided");
    let goal = "Ship the lamp.\n\n\
 TASK 1: write a\n\
 FILES: a.txt\n\
 Write a.txt with the word a.\n\n\
 TASK 2: write b\n\
 FILES: b.txt\n\
 Write b.txt with the word b.";
    let mut child = t
        .go_with(goal)
        .env("FAKE_SERVE_MODE", "auto")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The plan line carries the goal's two titles, and the goal is the introduction.
    let plans = of_kind(&lines, "plan");
    assert_eq!(plans.len(), 1, "not one plan line: {lines:?}");
    let tasks = plans[0]["plan"]["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no tasks in the plan line: {}", plans[0]));
    assert_eq!(tasks.len(), 2, "the plan is not of two tasks: {}", plans[0]);
    assert_eq!(
        tasks[0]["title"], "write a",
        "the plan task 0 is not write a: {}",
        plans[0]
    );
    assert_eq!(
        tasks[1]["title"], "write b",
        "the plan task 1 is not write b: {}",
        plans[0]
    );
    assert_eq!(
        plans[0]["plan"]["goal"], "Ship the lamp.",
        "the goal is not the introduction: {}",
        plans[0]
    );

    // Zero planner calls and zero coverage checks: no frame of agent B
    // with no task, and none of agent A with no task either.
    assert_eq!(
        planner_replies(&lines),
        0,
        "the planner was called: {lines:?}"
    );
    let frames = of_kind(&lines, "frame");
    assert!(
        !frames.iter().any(|f| f["agent"] == "A" && f["task"].is_null()),
        "a coverage frame of agent A: {frames:?}"
    );

    // One final line ok:true, and the repo committed.
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    assert!(commits(&t.repo()) > 1, "the run did not commit");
}

/// "a divided goal with a broken line stops at once: the request with two
/// tasks whose READ names no spec ends with one final line ok:false, the
/// text naming the broken line and its reason — and nothing was started:
/// no plan line and no frame."
#[test]
fn a_divided_goal_with_a_broken_line_stops_at_once() {
    let t = Temp::new("broken-line");
    let goal = "Ship the lamp.\n\n\
 TASK 1: write a\n\
 FILES: a.txt\n\
 Write a.txt with the word a.\n\n\
 TASK 2: write b\n\
 FILES: b.txt\n\
 READ: nothing here\n\
 Write b.txt with the word b.";
    let mut child = t
        .go_with(goal)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(!status.success(), "go ended Ok on a broken line: {stderr}\n{lines:?}");

    // Nothing was started: no plan line and no frame of any agent.
    assert!(
        of_kind(&lines, "plan").is_empty(),
        "a plan line was emitted for a broken line: {lines:?}"
    );
    assert!(
        of_kind(&lines, "frame").is_empty(),
        "a frame was emitted for a broken line: {lines:?}"
    );

    // One final line, ok:false, and its text is the stop naming the
    // broken line and its reason.
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], false, "the final is ok: {finals:?}");
    assert_eq!(
        finals[0]["text"],
        "the divided request has a broken line, nothing was started: \
         TASK 2: spec 'nothing here' has no '#', it must be path#name",
        "the final text does not name the broken line: {finals:?}"
    );
}

/// "a planner answer `{"answer":TEXT}` ends with that text and no run."
#[test]
fn the_planner_answer_ends_the_run_with_that_text_and_no_run() {
    let t = Temp::new("answer");
    let answer = "nothing to do here";
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "answer")
        .env("FAKE_SERVE_ANSWER", format!("{{\"answer\":\"{answer}\"}}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The planner frames only: no plan line, no step line, every frame of
    // the planner with no task.
    assert!(
        of_kind(&lines, "plan").is_empty(),
        "a plan line was emitted for an answer: {lines:?}"
    );
    assert!(
        of_kind(&lines, "step").is_empty(),
        "a run ran for an answer: {lines:?}"
    );
    let frames = of_kind(&lines, "frame");
    assert!(!frames.is_empty(), "no planner frame: {lines:?}");
    for f in &frames {
        assert!(f["task"].is_null(), "a frame of a run step: {f}");
    }

    // Exactly one final line, ok, and its text is the answer text.
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(
        kind(lines.last().unwrap()),
        "final",
        "the final line is not the last: {lines:?}"
    );
    let last = finals[0];
    assert_eq!(last["ok"], true, "the final is not ok: {last}");
    assert_eq!(
        last["text"], answer,
        "the final text is not the answer text: {last}"
    );

    // No run: the repo keeps its one commit and the home holds no copy.
    assert_eq!(commits(&t.repo()), 1, "the run committed into the repo");
    assert!(!t.home().join("a").exists(), "the copies were made");
}

/// "two replies with no JSON end with the text of the second." The fake's
/// text mode answers every prompt with plain text: the first reply has no
/// JSON and go asks once again, the second reply has none either, so the
/// run ends with the second reply's text as the answer, ok:true, and no
/// plan and no run.
#[test]
fn two_replies_with_no_json_end_with_the_second_text() {
    let t = Temp::new("no-json");
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "text")
        .env("FAKE_SERVE_TEXT_FIRST", "first plain text")
        .env("FAKE_SERVE_TEXT_SECOND", "second plain text")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // No plan and no run: the planner answered twice and nothing ran.
    assert!(
        of_kind(&lines, "plan").is_empty(),
        "a plan line was emitted: {lines:?}"
    );
    assert!(
        of_kind(&lines, "step").is_empty(),
        "a run ran: {lines:?}"
    );

    // Exactly one final line, ok, and its text is the second reply.
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    let last = finals[0];
    assert_eq!(last["ok"], true, "the final is not ok: {last}");
    assert_eq!(
        last["text"], "second plain text",
        "the final text is not the second reply: {last}"
    );

    // No run: the repo keeps its one commit and the home holds no copy.
    assert_eq!(commits(&t.repo()), 1, "the run committed into the repo");
    assert!(!t.home().join("a").exists(), "the copies were made");
}

/// "a plan with one task runs." The fake answers the planner with a one
/// task plan (FAKE_SERVE_PLAN): go accepts it — a plan that cannot be
/// split runs as it is — and the run ends ok.
#[test]
fn a_plan_with_one_task_runs() {
    let t = Temp::new("one-task");
    let plan = json!({
        "goal": "ship",
        "tasks": [{
            "title": "one",
            "request": "write a.txt",
            "files": ["a.txt"],
            "minutes": 10,
            "review": true
        }]
    })
    .to_string();
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_PLAN", plan)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The plan line carries the one task, and the run ran: step lines at
    // the start and the end of write/review/fix/join.
    let plans = of_kind(&lines, "plan");
    assert_eq!(plans.len(), 1, "not one plan line: {lines:?}");
    let tasks = plans[0]["plan"]["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no tasks in the plan line: {}", plans[0]));
    assert_eq!(tasks.len(), 1, "the plan is not of one task: {}", plans[0]);
    assert!(!of_kind(&lines, "step").is_empty(), "no step line: {lines:?}");

    // Exactly one final line, ok, and the run committed into the repo.
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    assert!(commits(&t.repo()) > 1, "the run did not commit");
}

/// "run_phase rescues unjoined commits before the reset." The first go run
/// ends; then the main repo gets a change of its own while home/a still
/// has the old README, and home/a gets one new commit and one commit that
/// repeats the main repo's change. The second go run saves the new commit
/// in refs/rescue and says the rescue on stderr; the repeat is already in
/// main with the same change, so it is not saved.
#[test]
fn the_second_run_rescues_the_unjoined_commits_of_a_copy() {
    let t = Temp::new("rescue");
    let plan = json!({
        "goal": "ship",
        "tasks": [{
            "title": "one",
            "request": "write a.txt",
            "files": ["a.txt"],
            "minutes": 10,
            "review": false
        }]
    })
    .to_string();
    // The first run ends.
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_PLAN", plan.clone())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    assert!(status.success(), "the first run did not end Ok: {lines:?}");

    // The main repo gets a change of its own: the README gains one line.
    std::fs::write(t.repo().join("README.md"), "read me\nline\n").unwrap();
    git(&t.repo(), &["add", "README.md"]);
    git(&t.repo(), &["commit", "-qm", "main change"]);

    // home/a: one new commit, then the same change as the main repo's —
    // home/a's README is still the old one, so the patch is the same.
    let a = t.home().join("a");
    std::fs::write(a.join("new.txt"), "new\n").unwrap();
    git(&a, &["add", "new.txt"]);
    git(&a, &["commit", "-qm", "new change"]);
    let new_short = git(&a, &["rev-parse", "--short", "HEAD"])
        .trim()
        .to_string();
    std::fs::write(a.join("README.md"), "read me\nline\n").unwrap();
    git(&a, &["add", "README.md"]);
    git(&a, &["commit", "-qm", "repeat change"]);
    let repeat_short = git(&a, &["rev-parse", "--short", "HEAD"])
        .trim()
        .to_string();

    // The second run ends.
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_PLAN", plan)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "the second run did not end Ok: {stderr}\n{lines:?}");

    // The copy holds the rescue ref of the new commit only.
    let refs = git(&a, &["for-each-ref", "--format=%(refname)", "refs/rescue/"]);
    assert!(
        refs.contains(&format!("refs/rescue/{new_short}")),
        "no rescue ref of the new commit in: {refs}"
    );
    assert!(
        !refs.contains(&format!("refs/rescue/{repeat_short}")),
        "the repeat, already in main with the same change, was rescued: {refs}"
    );
    // The rescue line names the copy and the saved commits.
    let line = stderr
        .lines()
        .find(|l| l.starts_with("rescue:"))
        .unwrap_or_else(|| panic!("no rescue line in stderr: {stderr}"));
    assert!(
        line.contains(a.display().to_string().as_str()) && line.contains(&new_short),
        "the rescue line does not name the copy and the commit: {line}"
    );
}

/// "a one-task plan over two files is sent back once, and the two-task plan
/// that follows runs." The fake answers the first planner reply with a one
/// task plan over a.txt and b.txt (FAKE_SERVE_PLAN) and the next with the
/// two-task plan (FAKE_SERVE_PLAN_SECOND): go sends the one-task plan back
/// — one agent would write everything while the other waits — and the run
/// uses the two-task plan.
#[test]
fn a_one_task_plan_over_two_files_is_sent_back_then_the_split_plan_runs() {
    let t = Temp::new("split-two");
    let one = json!({
        "goal": "ship",
        "tasks": [{
            "title": "one",
            "request": "write a.txt and b.txt",
            "files": ["a.txt", "b.txt"],
            "minutes": 10,
            "review": true
        }]
    })
    .to_string();
    let two = json!({
        "goal": "ship",
        "tasks": [{
            "title": "one",
            "request": "write a.txt",
            "files": ["a.txt"],
            "minutes": 10,
            "review": true
        }, {
            "title": "two",
            "request": "write b.txt",
            "files": ["b.txt"],
            "minutes": 10,
            "review": true
        }]
    })
    .to_string();
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_PLAN", one)
        .env("FAKE_SERVE_PLAN_SECOND", two)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The run used the two-task plan, not the one-task plan that came first.
    let plans = of_kind(&lines, "plan");
    assert_eq!(plans.len(), 1, "not one plan line: {lines:?}");
    let tasks = plans[0]["plan"]["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no tasks in the plan line: {}", plans[0]));
    assert_eq!(
        tasks.len(),
        2,
        "the run did not use the two-task plan: {}",
        plans[0]
    );

    // The planner was asked twice: the one-task plan went back, the
    // two-task plan came back and ran.
    let replies = planner_replies(&lines);
    assert_eq!(replies, 2, "the planner was not asked twice: {lines:?}");

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    assert!(commits(&t.repo()) > 1, "the run did not commit");
}

/// "a one-task plan over two files both times is sent back exactly once,
/// then it runs with one task." The fake answers both planner replies with
/// the same one-task plan over a.txt and b.txt: go sends it back once — the
/// next one-task reply is accepted, never sent back twice for this — and
/// the run uses the one task.
#[test]
fn a_one_task_plan_over_two_files_is_sent_back_once_then_runs() {
    let t = Temp::new("split-once");
    let one = json!({
        "goal": "ship",
        "tasks": [{
            "title": "one",
            "request": "write a.txt and b.txt",
            "files": ["a.txt", "b.txt"],
            "minutes": 10,
            "review": true
        }]
    })
    .to_string();
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_PLAN", one.clone())
        .env("FAKE_SERVE_PLAN_SECOND", one)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The planner was asked exactly twice — sent back exactly once — and
    // the run used the one task, accepted the second time.
    let replies = planner_replies(&lines);
    assert_eq!(
        replies, 2,
        "the one-task plan was not sent back once: {lines:?}"
    );
    let plans = of_kind(&lines, "plan");
    assert_eq!(plans.len(), 1, "not one plan line: {lines:?}");
    let tasks = plans[0]["plan"]["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no tasks in the plan line: {}", plans[0]));
    assert_eq!(tasks.len(), 1, "the run did not use one task: {}", plans[0]);

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    assert!(commits(&t.repo()) > 1, "the run did not commit");
}

/// "a plan in the divided form wrapped in the answer object runs." The fake
/// answers the planner with {"answer": TEXT}, TEXT a divided form of two
/// tasks, a.txt and b.txt, the second with NEEDS: 1: go reads TEXT through
/// cut as an answer in the divided form — a plan of the divided form is
/// never sent back for waiting — the planner is asked once, both tasks run
/// and the final is ok.
#[test]
fn a_divided_plan_wrapped_in_an_answer_object_runs() {
    let t = Temp::new("wrapped-divided");
    let text = "TASK 1: write a\nFILES: a.txt\nWrite a.txt with the word a.\n\nTASK 2: write b\nFILES: b.txt\nNEEDS: 1\nWrite b.txt with the word b.";
    let plan = json!({ "answer": text }).to_string();
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_PLAN", plan)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The plan line carries the two tasks of the divided form, and the
    // second needs the first.
    let plans = of_kind(&lines, "plan");
    assert_eq!(plans.len(), 1, "not one plan line: {lines:?}");
    let tasks = plans[0]["plan"]["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no tasks in the plan line: {}", plans[0]));
    assert_eq!(tasks.len(), 2, "the plan is not of two tasks: {}", plans[0]);
    assert_eq!(
        tasks[1]["needs"],
        json!([0]),
        "the second task does not need the first: {}",
        plans[0]
    );

    // The planner was asked once: the wrapped divided plan went on as it
    // is, never sent back for waiting.
    let replies = planner_replies(&lines);
    assert_eq!(replies, 1, "the planner was not asked once: {lines:?}");

    // Both tasks ran: a write step for each.
    let steps = of_kind(&lines, "step");
    let write_tasks: HashSet<usize> = steps
        .iter()
        .filter(|s| s["step"] == "write" && s["started"] == true)
        .map(|s| s["task"].as_u64().unwrap() as usize)
        .collect();
    assert!(
        write_tasks.contains(&0) && write_tasks.contains(&1),
        "the two tasks were not both written: {steps:?}"
    );

    // Exactly one final line, ok, and the run committed into the repo.
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    assert!(commits(&t.repo()) > 1, "the run did not commit");
}

/// The planner replies on the wire: one `assistant/message` frame of agent
/// B with no task per planner call, the run steps carrying a task.
fn planner_replies(lines: &[Value]) -> usize {
    of_kind(lines, "frame")
        .iter()
        .filter(|f| {
            f["agent"] == "B"
                && f["task"].is_null()
                && f["frame"]["method"] == "session.event"
                && f["frame"]["params"]["event"]["type"] == "assistant/message"
        })
        .count()
}

/// "an approval is read from stdin and answered to the fake serve." The
/// fake's approval mode asks an approval/request before every turn and
/// completes the turn only after one stdin line carries its result: with
/// stdin kept open and every ask answered as it arrives on the wire, the
/// turns complete — the fake's completion text reaches the wire — and go
/// ends. Had go not read stdin, the ask would wait forever and no turn
/// would complete.
#[test]
fn the_approval_is_read_from_stdin_and_answered_to_the_fake_serve() {
    let t = Temp::new("approval");
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "approval")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let done = Arc::new(AtomicBool::new(false));
    // The watchdog: a go that never ends cannot hang the test.
    {
        let done = Arc::clone(&done);
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(120));
            if !done.load(Ordering::SeqCst) {
                let _ = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
            }
        });
    }
    let mut stdin = child.stdin.take().unwrap();
    let reader = BufReader::new(child.stdout.take().unwrap());
    let mut answered = 0;
    let mut completed = 0;
    let mut final_line: Option<Value> = None;
    for line in reader.lines() {
        let line = line.unwrap();
        if line.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(&line).expect("the wire line is not JSON");
        match kind(&v) {
            "frame" => {
                let frame = &v["frame"];
                if frame["method"] == "approval/request" {
                    // The answer on stdin: the agent the frame names, the
                    // id of the request, and an outcome.
                    writeln!(
                        stdin,
                        "{}",
                        json!({"kind": "approval", "agent": v["agent"], "id": frame["id"], "outcome": "approved"})
                    )
                    .unwrap();
                    answered += 1;
                }
                // The fake completes a turn with this text only after the
                // stdin answer reached it: its arrival proves the ask was
                // answered to the fake serve.
                if line.contains("done after approval") {
                    completed += 1;
                }
            }
            "final" => {
                assert!(final_line.is_none(), "two final lines: {v}");
                final_line = Some(v);
            }
            _ => {}
        }
    }
    done.store(true, Ordering::SeqCst);
    let status = child.wait().unwrap();
    assert!(status.success(), "go did not end Ok");

    // Every ask of the wire was answered from stdin, and the fake served
    // turns after the answers: the wire carries its completion text.
    assert!(answered >= 1, "no approval/request was asked on the wire");
    assert!(completed >= 1, "no turn completed after an approval");
    let last = final_line.expect("no final line");
    // In approval mode the planner answers plain text, never a plan: the
    // first reply has no JSON and the second has none either, so the run
    // ends with the second reply's text as the answer, ok:true.
    assert_eq!(last["ok"], true, "the final is not ok: {last}");
    let text = last["text"].as_str().unwrap_or_else(|| panic!("no final text: {last}"));
    assert_eq!(
        text, "done after approval",
        "the final text is not the second reply: {text}"
    );
}

/// "a failed turn stops the run with `ok:false`." The fake's error mode
/// ends the planner's turn in error: go stops there with the one final
/// line, ok:false, naming the reason.
#[test]
fn a_failed_turn_stops_the_run_with_ok_false() {
    let t = Temp::new("error");
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "error")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();

    // No plan line, no step line: the failed turn stopped the run.
    assert!(
        of_kind(&lines, "plan").is_empty(),
        "a plan line was emitted for a failed turn: {lines:?}"
    );
    assert!(
        of_kind(&lines, "step").is_empty(),
        "a run ran for a failed turn: {lines:?}"
    );
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(
        kind(lines.last().unwrap()),
        "final",
        "the final line is not the last: {lines:?}"
    );
    let last = finals[0];
    assert_eq!(last["ok"], false, "the final is ok: {last}");
    let text = last["text"].as_str().unwrap_or_else(|| panic!("no final text: {last}"));
    assert!(
        text.contains("fake boom"),
        "the final text does not name the reason: {text}"
    );
    // The Err of main: the process exits 1, with the reason on stderr.
    assert_eq!(status.code(), Some(1), "go did not exit 1: {stderr}");
}

/// "the parser of the coverage answer: an empty list, two parts, and no
/// JSON." [`dsh_pair::gocmd::parse_missing`] reads the JSON `{"missing":
/// [...]}` of the answer, with or without text around it, and errs on an
/// answer with no JSON.
#[test]
fn the_coverage_answer_parser_reads_the_missing_parts() {
    use dsh_pair::gocmd::{MissingPart, parse_missing};
    // An empty list: every part has its task.
    assert_eq!(
        parse_missing("{\"missing\":[]}").unwrap(),
        Vec::<MissingPart>::new()
    );
    // Two parts, with text around the JSON.
    let two = parse_missing(
        "here it is: {\"missing\":[{\"part\":\"a\",\"why\":\"b\"},{\"part\":\"c\",\"why\":\"d\"}]} done",
    )
    .unwrap();
    assert_eq!(
        two,
        vec![
            MissingPart {
                part: "a".to_string(),
                why: "b".to_string()
            },
            MissingPart {
                part: "c".to_string(),
                why: "d".to_string()
            },
        ]
    );
    // No JSON: an Err.
    assert!(parse_missing("no JSON at all").is_err());
}

/// "a missing part goes back to the planner and the corrected plan runs."
/// The fake answers the first planner reply with a two-task plan and the
/// coverage check with one missing part: go sends the plan back — one fault
/// per missing part — and the run uses the corrected plan of the second
/// reply. The coverage frames go on the wire as agent A with no task.
#[test]
fn a_missing_part_goes_back_to_the_planner_and_the_corrected_plan_runs() {
    let t = Temp::new("coverage-fault");
    let first = json!({
        "goal": "ship",
        "tasks": [{
            "title": "one",
            "request": "write a.txt",
            "files": ["a.txt"],
            "minutes": 10,
            "review": true
        }, {
            "title": "two",
            "request": "write b.txt",
            "files": ["b.txt"],
            "minutes": 10,
            "review": true
        }]
    })
    .to_string();
    let second = json!({
        "goal": "ship",
        "tasks": [{
            "title": "one-fixed",
            "request": "write a.txt",
            "files": ["a.txt"],
            "minutes": 10,
            "review": true
        }, {
            "title": "two-fixed",
            "request": "write b.txt",
            "files": ["b.txt"],
            "minutes": 10,
            "review": true
        }]
    })
    .to_string();
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_PLAN", first)
        .env("FAKE_SERVE_PLAN_SECOND", second)
        .env(
            "FAKE_SERVE_COVER",
            "{\"missing\":[{\"part\":\"the lamp row\",\"why\":\"no task computes it\"}]}",
        )
        .env("FAKE_SERVE_COVER_SECOND", "{\"missing\":[]}")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The planner was asked twice: the plan with the missing part went
    // back, the corrected plan came back.
    assert_eq!(
        planner_replies(&lines),
        2,
        "the planner was not asked twice: {lines:?}"
    );
    // The run used the corrected plan.
    let plans = of_kind(&lines, "plan");
    assert_eq!(plans.len(), 1, "not one plan line: {lines:?}");
    let tasks = plans[0]["plan"]["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no tasks in the plan line: {}", plans[0]));
    let titles: Vec<&str> = tasks
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        vec!["one-fixed", "two-fixed"],
        "the run did not use the corrected plan: {lines:?}"
    );
    // The coverage frames: agent A with no task on the wire.
    let frames = of_kind(&lines, "frame");
    assert!(
        frames
            .iter()
            .any(|f| f["agent"] == "A" && f["task"].is_null()),
        "no coverage frame of agent A: {frames:?}"
    );

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    assert!(commits(&t.repo()) > 1, "the run did not commit");
}

/// "a divided plan whose first task reads a name that does not exist runs
/// with that READ skipped." The fake answers the first planner reply with
/// the divided form of two tasks, a.txt and b.txt, whose first task carries
/// "READ: nope.rs#nothing", a name the repo does not have:
/// [`dsh_pair::direct::cut`] skips it with one line on stderr, "dsh-pair:
/// TASK 1: READ skipped: <reason>", and the run uses that same first
/// reply. The planner is asked once.
#[test]
fn a_divided_plan_with_a_missing_read_runs_with_the_read_skipped() {
    let t = Temp::new("cut-fault");
    let first = "TASK 1: one\nFILES: a.txt\nREAD: nope.rs#nothing\nWrite a.txt.\n\nTASK 2: two\nFILES: b.txt\nWrite b.txt.";
    let second = "TASK 1: one\nFILES: a.txt\nWrite a.txt.\n\nTASK 2: two\nFILES: b.txt\nWrite b.txt.";
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_PLAN", first)
        .env("FAKE_SERVE_PLAN_SECOND", second)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The planner was asked once: the divided plan with the missing read
    // ran as it came, the READ skipped with a line on stderr.
    assert_eq!(
        planner_replies(&lines),
        1,
        "the planner was not asked once: {lines:?}"
    );
    assert!(
        stderr.contains("dsh-pair: TASK 1: READ skipped:"),
        "no READ skipped line on stderr: {stderr}"
    );
    // The run used the first plan, with its two titles.
    let plans = of_kind(&lines, "plan");
    assert_eq!(plans.len(), 1, "not one plan line: {lines:?}");
    let tasks = plans[0]["plan"]["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no tasks in the plan line: {}", plans[0]));
    let titles: Vec<&str> = tasks
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        vec!["one", "two"],
        "the plan line does not carry the two titles: {lines:?}"
    );

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    assert!(commits(&t.repo()) > 1, "the run did not commit");
}

/// "a second coverage check that still finds a missing part names it in
/// the final text." Both coverage answers carry the same one missing part
/// of the two-task plan the fake answers: the part goes back once, the
/// corrected plan runs, and the final text carries one more line, "not
/// covered by the plan: <part>", on a line of its own.
#[test]
fn a_second_coverage_check_that_still_finds_a_part_names_it_in_the_final_text() {
    let t = Temp::new("coverage-final");
    let missing = "{\"missing\":[{\"part\":\"the lamp row\",\"why\":\"no task computes it\"}]}";
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_COVER", missing)
        .env("FAKE_SERVE_COVER_SECOND", missing)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The planner was asked twice: the missing part went back once.
    assert_eq!(
        planner_replies(&lines),
        2,
        "the planner was not asked twice: {lines:?}"
    );

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    let text = finals[0]["text"].as_str().unwrap_or_else(|| panic!("no final text: {finals:?}"));
    assert!(
        text.lines().any(|l| l == "not covered by the plan: the lamp row"),
        "the final text has no line of its own for the missing part: {text}"
    );
    assert!(commits(&t.repo()) > 1, "the run did not commit");
}

/// "a failed coverage check does not stop the run." The fake answers the
/// coverage check with plain text and no JSON: go prints one warning on
/// stderr and the plan runs as it is, ok.
#[test]
fn a_failed_coverage_check_does_not_stop_the_run() {
    let t = Temp::new("coverage-failed");
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_COVER", "plain text with no JSON")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The planner was asked once: the failed check sent nothing back.
    assert_eq!(
        planner_replies(&lines),
        1,
        "the failed check asked the planner: {lines:?}"
    );
    // One warning on stderr about the check.
    assert!(
        stderr.contains("coverage check"),
        "no warning about the check on stderr: {stderr}"
    );

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    // Coverage found nothing: the final text has no "not covered" line.
    let text = finals[0]["text"].as_str().unwrap_or_else(|| panic!("no final text: {finals:?}"));
    assert!(
        !text.contains("not covered"),
        "the final text names coverage that found nothing: {text}"
    );
    assert!(commits(&t.repo()) > 1, "the run did not commit");
}

/// "SIGTERM to `go` while a step runs still prints the final line with
/// `ok:false` and the process exits." The fake's slow mode sleeps 30
/// seconds before answering a prompt: the signal lands while the planner
/// step sleeps, the run stops and the final line still goes.
#[test]
fn sigterm_during_a_step_still_prints_the_final_line_and_exits() {
    let t = Temp::new("sigterm");
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "slow")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    // Wait for the lock file: go passed the prechecks and is planning, so a
    // step runs now — the slow child is asleep in its 30-second answer.
    let lock = t.home().join("go.lock");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !lock.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(lock.exists(), "go never took the home lock");
    thread::sleep(Duration::from_millis(500));
    let out = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .output()
        .unwrap();
    assert!(out.status.success(), "the kill failed");
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();

    // No plan line, no step line: the signal stopped the run.
    assert!(
        of_kind(&lines, "plan").is_empty(),
        "a plan line was emitted for a stopped run: {lines:?}"
    );
    assert!(
        of_kind(&lines, "step").is_empty(),
        "a run ran for a stopped run: {lines:?}"
    );
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(
        kind(lines.last().unwrap()),
        "final",
        "the final line is not the last: {lines:?}"
    );
    let last = finals[0];
    assert_eq!(last["ok"], false, "the final is ok: {last}");
    let text = last["text"].as_str().unwrap_or_else(|| panic!("no final text: {last}"));
    assert!(
        text.contains("SIGTERM"),
        "the final text does not name the stop: {text}"
    );
    // The process exits: the Err of main, exit 1.
    assert_eq!(status.code(), Some(1), "the process did not exit");
}
/// The final text of a run: every check carries the verdict of the run —
/// passed for the check that ran in some join and never failed, not needed
/// for the check no join ever needed — not one verdict for the whole line.
#[test]
fn the_final_text_lists_a_check_that_never_ran_as_not_needed() {
    let plan = dsh_pair::plan::Plan::parse(
        r#"{"goal": "ship", "tasks": [{"title": "one", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false}]}"#,
    )
    .unwrap();
    let summary = dsh_pair::pair::Summary {
        board: dsh_pair::Board::new(),
        joins: 0,
        reviews: 0,
        fixes: 0,
        times: [None, None],
        pieces: vec![],
        ahead: vec![],
        early: vec![],
        ahead_used: vec![],
        checks: vec![
            dsh_pair::pair::CheckEnd::NotNeeded,
            dsh_pair::pair::CheckEnd::Passed,
        ],
        set_aside: vec![],
        no_change: vec![],
        stopped: None,
    };
    let checks = vec![
        dsh_pair::defaults::FileCheck {
            run: "cargo test --offline -p dsh-pair".to_string(),
            paths: vec!["crates/dsh-pair/".to_string()],
        },
        dsh_pair::defaults::FileCheck {
            run: "cd app && cargo test --offline".to_string(),
            paths: vec!["app/".to_string()],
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
        "checks: cargo test --offline -p dsh-pair — not needed; \
         cd app && cargo test --offline — passed"
    );
    // A run that stopped does not change the verdict of a check that never
    // ran: the line still says not needed.
    let summary = dsh_pair::pair::Summary {
        stopped: Some("a join conflicted".to_string()),
        ..summary
    };
    let text = dsh_pair::gocmd::build_final_text(
        &plan,
        &summary,
        &checks,
        &[],
        1.0,
        &summary.stopped,
        &[],
    );
    let line = text
        .lines()
        .find(|l| l.starts_with("checks:"))
        .unwrap_or_else(|| panic!("no checks line in: {text}"));
    assert_eq!(
        line,
        "checks: cargo test --offline -p dsh-pair — not needed; \
         cd app && cargo test --offline — passed"
    );
}

/// The final text names the pieces that ended with nothing to change on a
/// line of their own, right after the tasks line: the title of the plan's
/// task and the answer when the record carries one. The done list never
/// carries them. The Summary is made by hand; no server runs.
#[test]
fn the_final_text_names_the_pieces_with_no_change() {
    let plan = dsh_pair::plan::Plan::parse(
        r#"{"goal": "ship", "tasks": [{"title": "run the test 30 times", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false}]}"#,
    )
    .unwrap();
    let summary = dsh_pair::pair::Summary {
        board: dsh_pair::Board::new(),
        joins: 0,
        reviews: 0,
        fixes: 0,
        times: [None, None],
        pieces: vec![],
        ahead: vec![],
        early: vec![],
        ahead_used: vec![],
        checks: vec![],
        set_aside: vec![],
        no_change: vec![(0, Some("30 of 30, nothing to commit".to_string()))],
        stopped: None,
    };
    let text =
        dsh_pair::gocmd::build_final_text(&plan, &summary, &[], &[], 1.0, &None, &[]);
    let line = text
        .lines()
        .find(|l| l.starts_with("no change:"))
        .unwrap_or_else(|| panic!("no no-change line in: {text}"));
    assert_eq!(
        line,
        "no change: run the test 30 times; it said: 30 of 30, nothing to commit"
    );
    // The line comes right after the tasks line.
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("tasks done:"))
        .unwrap_or_else(|| panic!("no tasks line in: {text}"));
    assert_eq!(
        lines[at + 1], line,
        "the no-change line is not after the tasks line: {text}"
    );
    // The done list never carries a no-change piece.
    assert!(
        !lines[at].contains("run the test 30 times"),
        "the done list names a no-change piece: {}",
        lines[at]
    );
}

/// The build lines go one after another right after the `checks:` line, in
/// the order of the commands, and before the rest of the text.
#[test]
fn the_build_lines_go_after_the_checks_line() {
    let plan = dsh_pair::plan::Plan::parse(
        r#"{"goal": "ship", "tasks": [{"title": "one", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false}]}"#,
    )
    .unwrap();
    let summary = dsh_pair::pair::Summary {
        board: dsh_pair::Board::new(),
        joins: 0,
        reviews: 0,
        fixes: 0,
        times: [None, None],
        pieces: vec![],
        ahead: vec![],
        early: vec![],
        ahead_used: vec![],
        checks: vec![],
        set_aside: vec![],
        no_change: vec![],
        stopped: None,
    };
    let builds = vec![
        "built: cargo build --release --offline -p dsh-pair (2 s)".to_string(),
        "build failed: false: no output".to_string(),
    ];
    let text =
        dsh_pair::gocmd::build_final_text(&plan, &summary, &[], &builds, 1.0, &None, &[]);
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("checks:"))
        .unwrap_or_else(|| panic!("no checks line in: {text}"));
    assert_eq!(lines[at + 1], builds[0], "the first build line: {text}");
    assert_eq!(lines[at + 2], builds[1], "the second build line: {text}");
    assert!(
        lines[at + 3].starts_with("faults found and fixed:"),
        "the build lines are not after the checks line: {text}"
    );
}

/// The pieces in the final text: one line per piece after the `work:` line,
/// the longest first — "- 2m 36s B: one" for 156 seconds, "- 48s A: two"
/// under a minute — and "- not started: three" for a task that never ran.
/// The Summary is made by hand; no server runs.
#[test]
fn the_final_text_lists_the_pieces_longest_first_after_the_work_line() {
    let plan = dsh_pair::plan::Plan::parse(
        r#"{"goal": "ship", "tasks": [
            {"title": "one", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false},
            {"title": "two", "request": "r", "files": ["b.txt"], "minutes": 1, "review": false},
            {"title": "three", "request": "r", "files": ["c.txt"], "minutes": 1, "review": false}
        ]}"#,
    )
    .unwrap();
    let summary = dsh_pair::pair::Summary {
        board: dsh_pair::Board::new(),
        joins: 0,
        reviews: 0,
        fixes: 0,
        times: [
            Some(dsh_pair::pair::AgentTime {
                work: 3.4,
                waited: 0.6,
            }),
            Some(dsh_pair::pair::AgentTime {
                work: 0.8,
                waited: 3.2,
            }),
        ],
        pieces: vec![
            Some(dsh_pair::pair::PieceTime {
                agent: dsh_pair::Agent::B,
                seconds: 156.0,
            }),
            Some(dsh_pair::pair::PieceTime {
                agent: dsh_pair::Agent::A,
                seconds: 48.0,
            }),
            None,
        ],
        ahead: vec![],
        early: vec![],
        ahead_used: vec![],
        checks: vec![],
        set_aside: vec![],
        no_change: vec![],
        stopped: None,
    };
    let text =
        dsh_pair::gocmd::build_final_text(&plan, &summary, &[], &[], 1.0, &None, &[]);
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("work:"))
        .unwrap_or_else(|| panic!("no work line in: {text}"));
    assert_eq!(lines[at + 1], "- 2m 36s B: one", "the longest piece: {text}");
    assert_eq!(lines[at + 2], "- 48s A: two", "the short piece: {text}");
    assert_eq!(
        lines[at + 3],
        "- not started: three",
        "the task that never started: {text}"
    );
    assert!(
        lines[at + 4].starts_with("ran to its end"),
        "the piece lines are not before the end line: {text}"
    );
}

/// The early writes in the final text: one line per record after the lines
/// of the pieces — the agent, the title, the seconds of the write and of
/// the wait for the pieces below it, and the landing: clean, settled or
/// written again. No line when there is no record. The Summary is made by
/// hand; no server runs.
#[test]
fn the_final_text_lines_the_early_writes_after_the_pieces() {
    let plan = dsh_pair::plan::Plan::parse(
        r#"{"goal": "ship", "tasks": [
            {"title": "one", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false},
            {"title": "two", "request": "r", "files": ["b.txt"], "minutes": 1, "review": false},
            {"title": "three", "request": "r", "files": ["c.txt"], "minutes": 1, "review": false}
        ]}"#,
    )
    .unwrap();
    let summary = dsh_pair::pair::Summary {
        board: dsh_pair::Board::new(),
        joins: 0,
        reviews: 0,
        fixes: 0,
        times: [None, None],
        pieces: vec![],
        ahead: vec![],
        early: vec![
            dsh_pair::pair::EarlyRecord {
                agent: dsh_pair::Agent::A,
                id: 0,
                write_seconds: 130.0,
                wait_seconds: 15.0,
                land: dsh_pair::pair::Land::Clean,
            },
            dsh_pair::pair::EarlyRecord {
                agent: dsh_pair::Agent::A,
                id: 1,
                write_seconds: 48.0,
                wait_seconds: 3.0,
                land: dsh_pair::pair::Land::Settled,
            },
            dsh_pair::pair::EarlyRecord {
                agent: dsh_pair::Agent::B,
                id: 2,
                write_seconds: 61.0,
                wait_seconds: 2.0,
                land: dsh_pair::pair::Land::Retried,
            },
        ],
        ahead_used: vec![],
        checks: vec![],
        set_aside: vec![],
        no_change: vec![],
        stopped: None,
    };
    let text =
        dsh_pair::gocmd::build_final_text(&plan, &summary, &[], &[], 1.0, &None, &[]);
    assert!(
        text.lines().any(|l| l
            == "- A began early: one, wrote 2m 10s, waited 15s for the pieces below it, landed clean"),
        "the clean line: {text}"
    );
    assert!(
        text.lines().any(|l| l
            == "- A began early: two, wrote 48s, waited 3s for the pieces below it, settled"),
        "the settled line: {text}"
    );
    assert!(
        text.lines().any(|l| l
            == "- B began early: three, wrote 1m 1s, waited 2s for the pieces below it, written again"),
        "the written-again line: {text}"
    );
    // No record, no line.
    let summary = dsh_pair::pair::Summary {
        early: vec![],
        ..summary
    };
    let text =
        dsh_pair::gocmd::build_final_text(&plan, &summary, &[], &[], 1.0, &None, &[]);
    assert!(
        !text.lines().any(|l| l.contains("began early")),
        "an early line is in without records: {text}"
    );
}

/// "an after command whose path changed runs once in the original repo; one
/// whose path did not change does not run." A one-task plan writes a.txt;
/// the "after" list carries one command with paths ["a.txt"] that appends to
/// a counter and one with paths ["b.txt"] that would leave a marker. The run
/// joins, the first command runs once in the original repo, the second never
/// runs, and the final text carries one `built:` line for the first.
#[test]
fn an_after_command_runs_when_its_path_changed_and_not_otherwise() {
    let t = Temp::new("after-paths");
    std::fs::write(
        t.repo().join(".dsh-pair.json"),
        r#"{"after": [
            {"run": "echo ran >> counter.txt", "paths": ["a.txt"]},
            {"run": "echo ran > nomarker.txt", "paths": ["b.txt"]}
        ]}"#,
    )
    .unwrap();
    let plan = json!({
        "goal": "ship",
        "tasks": [{
            "title": "one",
            "request": "write a.txt",
            "files": ["a.txt"],
            "minutes": 10,
            "review": true
        }]
    })
    .to_string();
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .env("FAKE_SERVE_PLAN", plan)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The command whose path changed ran once in the original repo: the
    // counter holds one line. The one whose path did not change never ran.
    let counter = t.repo().join("counter.txt");
    assert!(counter.exists(), "the after command did not run in the repo");
    let text_of = std::fs::read_to_string(&counter).unwrap();
    assert_eq!(
        text_of.lines().count(),
        1,
        "the after command did not run once: {text_of}"
    );
    assert!(
        !t.repo().join("nomarker.txt").exists(),
        "an after command ran whose path did not change"
    );

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    let text = finals[0]["text"].as_str().unwrap_or_else(|| panic!("no final text"));
    assert!(
        text.lines()
            .any(|l| l.starts_with("built: echo ran >> counter.txt")),
        "no built line for the command that ran: {text}"
    );
    assert!(
        !text.contains("nomarker"),
        "a line for the command that did not run: {text}"
    );
}

/// "a failed after build keeps the run ok and shows its line." The "after"
/// list is the string "false", which always runs and always fails: the run
/// still ends ok — the work is already joined — and the final text carries
/// one `build failed: false:` line.
#[test]
fn a_failed_after_build_keeps_the_run_ok_and_shows_its_line() {
    let t = Temp::new("after-failed");
    std::fs::write(t.repo().join(".dsh-pair.json"), r#"{"after": ["false"]}"#).unwrap();
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    let text = finals[0]["text"].as_str().unwrap_or_else(|| panic!("no final text"));
    assert!(
        text.lines().any(|l| l.starts_with("build failed: false:")),
        "no build failed line: {text}"
    );
    assert!(text.contains("ran to its end"), "the run: {text}");
}

/// "the build on the wire: the two step lines around each "after" command,
/// in order, even when the build fails." The after list carries one command
/// that works and one that always fails; the run joins and ends ok, and the
/// wire carries two build lines per command — agent B, the last task of the
/// plan, the command as the title, started true then false — one pair per
/// command, after the last join and before the final line.
#[test]
fn the_build_step_lines_go_around_each_after_command() {
    let t = Temp::new("after-build-wire");
    std::fs::write(
        t.repo().join(".dsh-pair.json"),
        r#"{"after": ["echo ran > build-marker.txt", "false"]}"#,
    )
    .unwrap();
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "auto")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();
    let stderr = String::from_utf8(
        BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(|l| l.unwrap())
            .collect::<Vec<String>>()
            .join("\n")
            .into_bytes(),
    )
    .unwrap();
    assert!(status.success(), "go did not end Ok: {stderr}\n{lines:?}");

    // The build lines: agent B, the last task of the plan (the default fake
    // plan has two tasks, so task 1), the command as the title, and started
    // true then false — one pair per command, in the order of the commands.
    let steps = of_kind(&lines, "step");
    let builds: Vec<&Value> = steps
        .iter()
        .copied()
        .filter(|s| s["step"] == "build")
        .collect();
    assert_eq!(
        builds.len(),
        4,
        "the build lines are not two per command: {lines:?}"
    );
    for (i, command) in ["echo ran > build-marker.txt", "false"].iter().enumerate() {
        let (start, end) = (&builds[i * 2], &builds[i * 2 + 1]);
        for s in [start, end] {
            assert_eq!(s["agent"], "B", "the build is not agent B: {s}");
            assert_eq!(s["task"], 1, "the build is not the last task: {s}");
            assert_eq!(
                s["title"],
                *command,
                "the build does not carry the command: {s}"
            );
        }
        assert_eq!(
            start["started"], true,
            "the build start is not started: {start}"
        );
        assert_eq!(end["started"], false, "the build end is not ended: {end}");
    }

    // The pairs go around the commands: after the last join and before the
    // final line.
    let last_join = lines
        .iter()
        .rposition(|v| kind(v) == "step" && v["step"] == "join")
        .expect("no join step line");
    let first_build = lines
        .iter()
        .position(|v| kind(v) == "step" && v["step"] == "build")
        .expect("no build step line");
    assert!(
        first_build > last_join,
        "the build lines come before the joins: {lines:?}"
    );

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
}

/// "a stopped run runs none." The "after" list carries a command that would
/// leave a marker in the repo; SIGTERM stops the run while the planner is
/// slow, and the marker never appears: a stopped run builds nothing.
#[test]
fn a_stopped_run_runs_no_after_command() {
    let t = Temp::new("after-stopped");
    std::fs::write(
        t.repo().join(".dsh-pair.json"),
        r#"{"after": ["echo ran > stopped-marker.txt"]}"#,
    )
    .unwrap();
    let mut child = t
        .go()
        .env("FAKE_SERVE_MODE", "slow")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    // Wait for the lock file: go passed the prechecks and is planning, so a
    // step runs now — the slow child is asleep in its 30-second answer.
    let lock = t.home().join("go.lock");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !lock.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(lock.exists(), "go never took the home lock");
    thread::sleep(Duration::from_millis(500));
    let out = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .output()
        .unwrap();
    assert!(out.status.success(), "the kill failed");
    let lines = wire_lines(BufReader::new(child.stdout.take().unwrap()));
    let status = child.wait().unwrap();

    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    let last = finals[0];
    assert_eq!(last["ok"], false, "the final is ok: {last}");
    let text = last["text"].as_str().unwrap_or_else(|| panic!("no final text"));
    assert!(text.contains("SIGTERM"), "the stop is not named: {text}");
    assert!(
        !text.contains("built:") && !text.contains("build failed:"),
        "a stopped run carries a build line: {text}"
    );
    // No build line on the wire either: no command ran, so none of the two
    // step lines go.
    assert!(
        !of_kind(&lines, "step").iter().any(|s| s["step"] == "build"),
        "a build step line was emitted for a stopped run: {lines:?}"
    );
    assert!(
        !t.repo().join("stopped-marker.txt").exists(),
        "a stopped run ran an after command"
    );
    assert_eq!(status.code(), Some(1), "the process did not exit");
}

/// The (session id, prompt text) of every `session/prompt` the client sent,
/// in order, read off the record file of the fake serve.
fn sent_prompts(record: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(record).unwrap_or_else(|e| panic!("cannot read the record: {e}"));
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(line).unwrap();
        if v["method"].as_str() == Some("session/prompt") {
            let session = v["params"]["sessionId"]
                .as_str()
                .unwrap_or_else(|| panic!("a prompt has no sessionId: {line}"))
                .to_string();
            let text = v["params"]["contentBlocks"][0]["text"]
                .as_str()
                .unwrap_or_else(|| panic!("a prompt has no text: {line}"))
                .to_string();
            out.push((session, text));
        }
    }
    out
}

/// The session ids of every `session/resume` the client sent, in order.
fn sent_resumes(record: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(record).unwrap_or_else(|e| panic!("cannot read the record: {e}"));
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(line).unwrap();
        if v["method"].as_str() == Some("session/resume") {
            out.push(
                v["params"]["sessionId"]
                    .as_str()
                    .unwrap_or_else(|| panic!("a resume has no sessionId: {line}"))
                    .to_string(),
            );
        }
    }
    out
}

/// The agent write prompts — the prompts whose text holds `YOUR TASK:` — as
/// (session id, text), in order; the planner and the coverage prompts carry
/// no `YOUR TASK:` and never pass.
fn writes(prompts: &[(String, String)]) -> Vec<(String, String)> {
    prompts
        .iter()
        .filter(|(_, text)| text.contains("YOUR TASK:"))
        .cloned()
        .collect()
}

/// The plan of the one-session test: `one` on a.txt is reviewed, `two` on
/// b.txt and `three` on c.txt are not. B writes `one` (a piece of module 0),
/// the review finds a fault, and B fixes `one` (the piece that goes on in the
/// session of the module); the fix lists the file the other agent's task
/// joined between the two pieces.
const SESSION_PLAN: &str = r#"{"goal":"ship","tasks":[{"title":"one","request":"write a.txt","files":["a.txt"],"minutes":10,"review":true},{"title":"two","request":"write b.txt","files":["b.txt"],"minutes":10,"review":false},{"title":"three","request":"write c.txt","files":["c.txt"],"minutes":10,"review":false}]}"#;

/// The plan of the failed-resume test: `one` and `three` are pieces of module
/// 0 (three needs 0), `two` on b.txt is module 1. The same agent writes `one`
/// then `three`, so `three` resumes the session of `one`.
const RESUME_PLAN: &str = r#"{"goal":"ship","tasks":[{"title":"one","request":"write a.txt","files":["a.txt"],"minutes":20,"review":false,"gives":"gives one"},{"title":"two","request":"write b.txt","files":["b.txt"],"minutes":20,"review":false},{"title":"three","request":"write a.txt again","files":["a.txt"],"minutes":10,"review":false,"needs":[0]}]}"#;

/// The agent write and fix prompts — the ones that begin with the brief or
/// with the resume block — in order; the review, the planner and the coverage
/// prompts begin differently and never pass.
fn pieces(prompts: &[(String, String)]) -> Vec<(String, String)> {
    // A prompt may begin with a STATES block: its first line starts with
    // 'STATES ' and the block ends at the first empty line. Drop the block
    // before the two checks; a prompt without it passes unchanged.
    prompts
        .iter()
        .filter_map(|(name, text)| {
            let rest = if text.starts_with("STATES ") {
                text.split_once("\n\n").map_or(text.as_str(), |(_, rest)| rest)
            } else {
                text.as_str()
            };
            if rest.starts_with("GOAL OF THE WHOLE PLAN")
                || rest.starts_with("You go on in the same folder")
            {
                Some((name.clone(), rest.to_string()))
            } else {
                None
            }
        })
        .collect()
}

/// "two pieces of one module in one session, with the list of changed
/// files": B writes `one` and then fixes it — both pieces of module 0 go on
/// in one session — and the fix carries the block with the files that changed
/// since the write, the file the other agent's task joined between them.
#[test]
fn two_pieces_of_one_module_go_on_in_one_session() {
    let t = Temp::new("module-one-session");
    let record = t.home().join("sent.jsonl");
    let out = t
        .go()
        .env("FAKE_SERVE_PLAN", SESSION_PLAN)
        .env("FAKE_SERVE_RECORD", &record)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go did not end ok: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let finals: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|v| kind(v) == "final")
        .collect();
    assert_eq!(finals.len(), 1, "not one final line");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {}", finals[0]);

    let all = pieces(&sent_prompts(&record));
    let write = all
        .iter()
        .find(|(_, text)| text.starts_with("GOAL OF THE WHOLE PLAN") && text.contains("YOUR TASK: one"))
        .unwrap_or_else(|| panic!("no write of one: {all:?}"));
    let fix = all
        .iter()
        .find(|(_, text)| text.starts_with("You go on in the same folder"))
        .unwrap_or_else(|| panic!("no fix of one: {all:?}"));
    // The write and the fix of the module are in one session.
    assert_eq!(
        write.0, fix.0,
        "the pieces of the module are not in one session: {all:?}"
    );
    // The write opens the session with the normal prompt; the fix carries the
    // block, and the block names the file that changed between the pieces.
    assert!(
        !write.1.contains("Read a file again"),
        "the first piece carries a resume block: {}",
        write.1
    );
    assert!(
        fix.1.contains("Read a file again only when it is in this list"),
        "the fix has no list: {}",
        fix.1
    );
    assert!(
        fix.1.contains("- b.txt") || fix.1.contains("- c.txt"),
        "the list names no changed file: {}",
        fix.1
    );
    // One resume was sent, under the session of the write.
    assert_eq!(
        sent_resumes(&record),
        vec![write.0.clone()],
        "the resumes are not one under the first session"
    );
}

/// "two modules in two sessions": the two tasks share no file, so each is
/// a module and each opens its own session; no resume is sent.
#[test]
fn two_modules_open_two_sessions() {
    let t = Temp::new("module-two-sessions");
    let record = t.home().join("sent.jsonl");
    let plan = r#"{"goal":"ship","tasks":[{"title":"one","request":"write a.txt","files":["a.txt"],"minutes":10,"review":false},{"title":"two","request":"write b.txt","files":["b.txt"],"minutes":10,"review":false}]}"#;
    let out = t
        .go()
        .env("FAKE_SERVE_PLAN", plan)
        .env("FAKE_SERVE_RECORD", &record)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go did not end ok: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let wrote = writes(&sent_prompts(&record));
    assert_eq!(wrote.len(), 2, "not two write prompts: {wrote:?}");
    assert_ne!(
        wrote[0].0, wrote[1].0,
        "the two modules share a session: {wrote:?}"
    );
    assert!(
        sent_resumes(&record).is_empty(),
        "a resume was sent for two first pieces: {}",
        sent_resumes(&record).join(", ")
    );
}

/// "a failed resume goes on in a new session": the resume of `three` (the
/// second piece of module 0) fails; the piece runs again in a new session
/// with the normal prompt, one line on stderr says the resume failed, and the
/// run ends ok.
#[test]
fn a_failed_resume_goes_on_in_a_new_session() {
    let t = Temp::new("module-resume-failed");
    let record = t.home().join("sent.jsonl");
    let out = t
        .go()
        .env("FAKE_SERVE_PLAN", RESUME_PLAN)
        .env("FAKE_SERVE_RESUME", "error")
        .env("FAKE_SERVE_RECORD", &record)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go did not end ok: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let finals: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|v| kind(v) == "final")
        .collect();
    assert_eq!(finals.len(), 1, "not one final line");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {}", finals[0]);
    // One line on stderr says the resume failed and the piece goes on in a
    // new session, naming the why.
    let resume_lines: Vec<&str> = stderr
        .lines()
        .filter(|l| l.contains("goes on in a new session"))
        .collect();
    assert_eq!(
        resume_lines.len(),
        1,
        "not one line on stderr names the resume failure: {stderr}"
    );
    assert!(
        resume_lines[0].contains("fake resume boom"),
        "the line does not name the why: {}",
        resume_lines[0]
    );
    let wrote = writes(&sent_prompts(&record));
    let find = |title: &str| {
        wrote
            .iter()
            .find(|(_, text)| text.contains(&format!("YOUR TASK: {title}")))
            .unwrap_or_else(|| panic!("no prompt for {title}: {wrote:?}"))
    };
    let one = find("one");
    // The resume of three was tried (with the block) and failed; the piece
    // then went on in a new session with the normal prompt — the last prompt
    // for three, the one without the block.
    let three = wrote
        .iter()
        .rev()
        .find(|(_, text)| text.contains("YOUR TASK: three"))
        .unwrap_or_else(|| panic!("no prompt for three: {wrote:?}"));
    // The piece goes on in a new session, with the normal prompt.
    assert_ne!(
        one.0, three.0,
        "the failed resume kept the session: {wrote:?}"
    );
    assert!(
        !three.1.contains("Read a file again"),
        "the new session carries a resume block: {}",
        three.1
    );
    // The resume was tried once, under the session of the first piece.
    assert_eq!(
        sent_resumes(&record),
        vec![one.0.clone()],
        "the resumes are not one under the first session"
    );
}

// The work ahead with the real worker, behind the "ahead" switch of
// .dsh-pair.json: one piece, the writer takes it, the free agent works ahead
// on it with the card of the piece. The fake serve child carries the ahead
// prompt, whose approval is rejected at once, and whose cut ends it.

/// The plan of the work-ahead tests: one piece, `one` on a.txt, no review.
/// B writes it; A is free and works ahead on it.
const AHEAD_PLAN: &str =
    r#"{"goal":"ship","tasks":[{"title":"one","request":"write a.txt","files":["a.txt"],"minutes":10,"review":false}]}"#;

/// The work-ahead prompt of the record: the one that begins with its first
/// line — either form; the planner, the coverage and the write prompts begin
/// differently.
fn ahead_prompts(prompts: &[(String, String)]) -> Vec<(String, String)> {
    prompts
        .iter()
        .filter(|(_, text)| {
            text.starts_with("Another agent is writing a piece of work right now")
                || text.starts_with("Nobody has started this piece")
        })
        .cloned()
        .collect()
}

/// "with the switch on, one piece and a free agent, the child gets a prompt
/// with the card": the ahead prompt carries the plan brief of the piece the
/// other agent writes and the word "none" under PIECES THAT WAIT FOR THAT
/// ONE; its frames go on the wire with the id of that piece; the run ends
/// ok and the final text has the line of the work ahead.
#[test]
fn with_the_switch_on_the_free_agent_gets_the_card_of_the_piece() {
    let t = Temp::new("ahead-card");
    std::fs::write(t.repo().join(".dsh-pair.json"), r#"{"ahead": true}"#).unwrap();
    let record = t.home().join("sent.jsonl");
    let out = t
        .go()
        .env("FAKE_SERVE_PLAN", AHEAD_PLAN)
        .env("FAKE_SERVE_RECORD", &record)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go did not end ok: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // The child got the prompt with the card of the piece: the brief of the
    // plan under THE CARD OF THE OTHER AGENT, and "none" where no task
    // waits for the piece.
    let ahead = ahead_prompts(&sent_prompts(&record));
    assert_eq!(ahead.len(), 1, "not one work-ahead prompt: {ahead:?}");
    let text = &ahead[0].1;
    assert!(
        text.contains("THE CARD OF THE OTHER AGENT (its orders, not yours)\nGOAL OF THE WHOLE PLAN\nship"),
        "the card is not the brief of the piece: {text}"
    );
    assert!(
        text.contains("YOUR TASK: one\nwrite a.txt"),
        "the card does not carry the task: {text}"
    );
    assert!(
        text.contains("PIECES THAT WAIT FOR THAT ONE\nnone\n"),
        "no piece waits for the one: {text}"
    );
    // The frames of the child go on the wire like the frames of a piece:
    // agent A, the id of the piece the other agent writes.
    let frames = of_kind(&lines, "frame");
    assert!(
        frames.iter().any(|f| f["agent"] == "A" && f["task"] == 0 && f["frame"].is_object()),
        "no frame of the work ahead with the piece id: {frames:?}"
    );
    // The run ends ok and the final text has the line of the work ahead,
    // after the line of the piece.
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    let text = finals[0]["text"].as_str().unwrap_or_else(|| panic!("no final text: {finals:?}"));
    let ahead_line = text
        .lines()
        .find(|l| l.starts_with("- A: one,"))
        .unwrap_or_else(|| panic!("no work-ahead line in: {text}"));
    let piece_line = text
        .lines()
        .find(|l| l.contains("B: one"))
        .unwrap_or_else(|| panic!("no piece line in: {text}"));
    let ahead_at = text.lines().position(|l| l == ahead_line).unwrap();
    let piece_at = text.lines().position(|l| l == piece_line).unwrap();
    assert!(
        ahead_at > piece_at,
        "the work-ahead line is not after the piece line: {text}"
    );
    assert!(
        ["ready", "cut", "nothing", "failed"]
            .iter()
            .any(|w| ahead_line.contains(&format!(", {w}"))),
        "the line does not say how it ended: {ahead_line}"
    );
}

/// "an approval request of that child is answered rejected at once and no
/// approval frame is emitted": the ahead child asks; dsh-pair answers it
/// `{"outcome":"rejected"}` without asking the window, so the ask goes on no
/// frame, and the child completes after its answer — the run ends ok with
/// the line of the work ahead. The write is slow, so the ask of the child
/// reaches dsh-pair before the cut.
#[test]
fn the_approval_of_the_work_ahead_child_is_rejected_at_once_and_goes_on_no_frame() {
    let t = Temp::new("ahead-approval");
    std::fs::write(t.repo().join(".dsh-pair.json"), r#"{"ahead": true}"#).unwrap();
    let record = t.home().join("sent.jsonl");
    let out = t
        .go()
        .env("FAKE_SERVE_PLAN", AHEAD_PLAN)
        .env("FAKE_SERVE_AHEAD", "approval")
        .env("FAKE_SERVE_WRITE_SLOW", "1")
        .env("FAKE_SERVE_RECORD", &record)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go did not end ok: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // No approval/request on the wire at all: the window never sees it.
    let frames = of_kind(&lines, "frame");
    assert!(
        !frames
            .iter()
            .any(|f| f["frame"]["method"] == json!("approval/request")),
        "an approval frame went on the wire: {frames:?}"
    );
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    let text = finals[0]["text"].as_str().unwrap_or_else(|| panic!("no final text: {finals:?}"));
    // The child completed after its rejected answer: the line says ready.
    assert!(
        text.lines().any(|l| l.starts_with("- A: one,") && l.contains(", ready")),
        "the work-ahead line does not say ready: {text}"
    );
}

/// "a cut ends the child and the run ends ok; the final text has the
/// line": the ahead child sleeps past the cut; the cut ends it, the run
/// ends ok, and the final text has the line of the work ahead, saying cut.
#[test]
fn the_cut_ends_the_work_ahead_child_and_the_run_ends_ok_with_the_line() {
    let t = Temp::new("ahead-cut");
    std::fs::write(t.repo().join(".dsh-pair.json"), r#"{"ahead": true}"#).unwrap();
    let record = t.home().join("sent.jsonl");
    let out = t
        .go()
        .env("FAKE_SERVE_PLAN", AHEAD_PLAN)
        .env("FAKE_SERVE_AHEAD", "slow")
        .env("FAKE_SERVE_RECORD", &record)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go did not end ok: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    let text = finals[0]["text"].as_str().unwrap_or_else(|| panic!("no final text: {finals:?}"));
    assert!(
        text.lines()
            .any(|l| l.starts_with("- A: one,") && l.contains(", cut")),
        "the work-ahead line does not say cut: {text}"
    );
    // The child got the prompt before the cut took it.
    assert_eq!(
        ahead_prompts(&sent_prompts(&record)).len(),
        1,
        "the work-ahead child never got its prompt"
    );
}

/// "with the switch off nothing of this happens and the final text is as
/// before": no .dsh-pair.json at all — no work-ahead prompt, no frame of a
/// free agent, and no work-ahead line in the final text.
#[test]
fn with_the_switch_off_nothing_works_ahead_and_the_final_text_is_as_before() {
    let t = Temp::new("ahead-off");
    let record = t.home().join("sent.jsonl");
    let out = t
        .go()
        .env("FAKE_SERVE_PLAN", AHEAD_PLAN)
        .env("FAKE_SERVE_RECORD", &record)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go did not end ok: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // No work-ahead prompt was sent.
    assert!(
        ahead_prompts(&sent_prompts(&record)).is_empty(),
        "the work ahead ran with the switch off"
    );
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    let text = finals[0]["text"].as_str().unwrap_or_else(|| panic!("no final text: {finals:?}"));
    // No work-ahead line, and the text carries no verdict of one.
    assert!(
        !text.lines().any(|l| l.starts_with("- A: one,")),
        "a work-ahead line is in: {text}"
    );
    for word in ["ready", "cut", "nothing", "failed"] {
        assert!(
            !text.lines().any(|l| l.contains(&format!(", {word}"))),
            "a work-ahead verdict {word} is in: {text}"
        );
    }
    // The piece still ran and joined.
    assert!(
        text.contains("tasks done: one"),
        "the piece is not in: {text}"
    );
}

/// "the two step lines go out around the frames, also in the run where it
/// is cut": the work ahead carries one step line started and one not
/// started — agent A, the id and the title of the piece the other agent
/// writes — and the frames of the child sit between them; the cut run
/// carries both lines too.
#[test]
fn the_two_ahead_step_lines_go_around_the_frames_also_when_cut() {
    for (name, ahead_mode) in [("normal", None), ("cut", Some("slow"))] {
        let t = Temp::new(&format!("ahead-step-lines-{name}"));
        std::fs::write(t.repo().join(".dsh-pair.json"), r#"{"ahead": true}"#).unwrap();
        let mut cmd = t.go();
        cmd.env("FAKE_SERVE_PLAN", AHEAD_PLAN);
        if let Some(mode) = ahead_mode {
            cmd.env("FAKE_SERVE_AHEAD", mode);
        }
        let out = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "go did not end ok ({name}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let lines: Vec<Value> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // The two step lines of the work ahead: started first, not
        // started after, agent A, the id and title of the piece.
        let ahead_steps: Vec<&Value> = of_kind(&lines, "step")
            .into_iter()
            .filter(|s| s["step"] == "ahead")
            .collect();
        assert_eq!(
            ahead_steps.len(),
            2,
            "not the two ahead step lines ({name}): {lines:?}"
        );
        assert_eq!(
            ahead_steps[0]["started"],
            json!(true),
            "the first ahead line does not open ({name}): {ahead_steps:?}"
        );
        assert_eq!(
            ahead_steps[1]["started"],
            json!(false),
            "the second ahead line does not close ({name}): {ahead_steps:?}"
        );
        for s in &ahead_steps {
            assert_eq!(s["agent"], json!("A"), "not agent A ({name}): {s}");
            assert_eq!(s["task"], json!(0), "not the piece id ({name}): {s}");
            assert_eq!(s["title"], json!("one"), "not the piece title ({name}): {s}");
        }
        let at = |want: &Value| {
            lines
                .iter()
                .position(|l| std::ptr::eq(l, want))
                .unwrap()
        };
        let start_at = at(ahead_steps[0]);
        let end_at = at(ahead_steps[1]);
        assert!(start_at < end_at, "the lines are out of order ({name})");
        if name == "normal" {
            // The frames of the child sit between the two lines.
            let frames: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| {
                    kind(l) == "frame" && l["agent"] == json!("A") && l["task"] == json!(0)
                })
                .map(|(i, _)| i)
                .collect();
            assert!(!frames.is_empty(), "no frame of the work ahead ({name})");
            assert!(
                frames.iter().all(|i| *i > start_at && *i < end_at),
                "the frames are not between the two lines ({name}): {start_at} {end_at} {frames:?}"
            );
        }
    }
}

/// The plan of the delivery test: five pieces, all on the one shared file,
/// no needs, no review — one module, so the writer of `one` keeps the rest
/// and the free agent stays free. B writes `one`; A works ahead on `two`,
/// `three`, `four`, `five` — the pieces nobody has started. B then writes
/// them, one after another, and each of its answers ends with a different
/// AHEAD word.
const FIVE_PLAN: &str = r#"{"goal":"ship","tasks":[
    {"title":"one","request":"write shared.txt","files":["shared.txt"],"minutes":10,"review":false},
    {"title":"two","request":"write shared.txt","files":["shared.txt"],"minutes":10,"review":false},
    {"title":"three","request":"write shared.txt","files":["shared.txt"],"minutes":10,"review":false},
    {"title":"four","request":"write shared.txt","files":["shared.txt"],"minutes":10,"review":false},
    {"title":"five","request":"write shared.txt","files":["shared.txt"],"minutes":10,"review":false}]}"#;

/// "the prompt of the real worker has the block with the real commits, the
/// commits exist in its copy, and each of the four endings gives its 'used'
/// text." The write of `two` carries the DONE AHEAD block with the real
/// start, tip and subjects of the work ahead; those commits are in the
/// writer's copy; and the final text says used all, part, nothing and not
/// said next to the lines of the work aheads.
#[test]
fn the_real_worker_gets_the_block_with_the_real_commits_and_each_ending_says_its_used() {
    let t = Temp::new("ahead-deliver");
    std::fs::write(t.repo().join(".dsh-pair.json"), r#"{"ahead": true}"#).unwrap();
    let record = t.home().join("sent.jsonl");
    let out = t
        .go()
        .env("FAKE_SERVE_PLAN", FIVE_PLAN)
        // go runs the planner twice; both replies must be the five-piece
        // plan, or the second one defaults to two pieces.
        .env("FAKE_SERVE_PLAN_SECOND", FIVE_PLAN)
        // The write of `one` is slow, so the free agent's window opens
        // while B writes it and the work aheads of the next pieces happen.
        .env("FAKE_SERVE_WRITE_SLOW", "1")
        // The writes in order: one (no work ahead), two, three, four, five.
        // The last AHEAD word repeats for `five`, which gets no AHEAD line.
        .env("FAKE_SERVE_WRITE_ENDS", "done,all,part,nothing,done")
        .env("FAKE_SERVE_RECORD", &record)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go did not end ok: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");

    // The write of `two` carries the DONE AHEAD block with the real commits.
    let all_prompts = sent_prompts(&record);
    let two = all_prompts
        .iter()
        .find(|(_, text)| text.contains("DONE AHEAD") && text.contains("YOUR TASK: two"))
        .unwrap_or_else(|| panic!("no DONE AHEAD write of two in the record"));
    let block = two.1.split_once("Its commits are ")
        .and_then(|(_, rest)| rest.split_once(":"))
        .unwrap_or_else(|| panic!("no commit range in the block: {}", two.1));
    let range = block.0.trim();
    assert!(
        range.contains(".."),
        "the commit range is not start..tip: {range}"
    );
    assert!(
        two.1.contains("git cherry-pick") && two.1.contains("AHEAD: all, AHEAD: part, or AHEAD: nothing"),
        "the block is not the DONE AHEAD text: {}",
        two.1
    );

    // The commits of the work ahead on `two` — the block's own tip — exist
    // in the writer's copy (home/b), fetched from the free agent's copy.
    let b = t.home().join("b");
    let tip = range.split_once("..").map(|(_, tip)| tip.trim()).unwrap_or("");
    assert!(!tip.is_empty(), "no tip in the commit range: {range}");
    let exists = std::process::Command::new("git")
        .arg("-C")
        .arg(&b)
        .args(["cat-file", "-e", tip])
        .status()
        .unwrap()
        .success();
    assert!(exists, "the block's tip is not in the writer's copy: {tip}");
    assert!(
        git(&b, &["log", "-1", "--format=%s", tip]).contains("ahead work"),
        "the block's tip is not the work-ahead commit"
    );

    // The final text says each ending next to the line of the work ahead.
    let text = finals[0]["text"].as_str().unwrap_or_else(|| panic!("no final text: {finals:?}"));
    for (id, used) in [(2, "all"), (3, "part"), (4, "nothing"), (5, "not said")] {
        let line = text
            .lines()
            .find(|l| l.starts_with(&format!("- A: {},", ["", "", "two", "three", "four", "five"][id])))
            .unwrap_or_else(|| panic!("no work-ahead line for piece {id} in: {text}"));
        assert!(
            line.contains(&format!(", used: {used}")),
            "the line for piece {id} does not say used: {used}: {line}"
        );
    }
}

/// "what was done ahead never reaches main by itself: a worker that ignores
/// the block leaves main without it." The fake write does not cherry-pick
/// the work ahead, so main carries the write's `fake` line and never the
/// work ahead's `ahead work`.
#[test]
fn a_worker_that_ignores_the_block_leaves_main_without_the_work_ahead() {
    let t = Temp::new("ahead-ignored");
    std::fs::write(t.repo().join(".dsh-pair.json"), r#"{"ahead": true}"#).unwrap();
    let plan = r#"{"goal":"ship","tasks":[
        {"title":"one","request":"write shared.txt","files":["shared.txt"],"minutes":10,"review":false},
        {"title":"two","request":"write shared.txt","files":["shared.txt"],"minutes":10,"review":false}]}"#;
    let out = t
        .go()
        .env("FAKE_SERVE_PLAN", plan)
        .env("FAKE_SERVE_PLAN_SECOND", plan)
        // The write of `one` is slow, so the free agent works ahead on
        // `two` while B writes `one`.
        .env("FAKE_SERVE_WRITE_SLOW", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go did not end ok: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let finals = of_kind(&lines, "final");
    assert_eq!(finals.len(), 1, "not one final line: {lines:?}");
    assert_eq!(finals[0]["ok"], true, "the final is not ok: {finals:?}");
    // The work ahead on `two` happened and was kept in the free agent's
    // copy, but main carries only the write's line, never the work ahead.
    let txt = std::fs::read_to_string(t.repo().join("shared.txt")).unwrap_or_default();
    assert!(txt.contains("fake"), "main's shared.txt has no write: {txt}");
    assert!(
        !txt.contains("ahead work"),
        "the work ahead reached main by itself: {txt}"
    );
    let a = t.home().join("a");
    let refs = git(&a, &["for-each-ref", "--format=%(refname)", "refs/ahead/"]);
    assert!(
        refs.contains("refs/ahead/1"),
        "the work ahead on two (piece 1) was not kept: {refs}"
    );
}
