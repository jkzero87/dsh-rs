//! The run subcommand against the fake agent, never a model: the plan runs
//! through pair::run and both tasks join, a review fault sends the task to
//! fix and it joins, a plan with faults is refused, the main repo is checked
//! before anything starts, and a home of a run that stopped halfway is used
//! again: the second run gives main only the work of the second plan.

use dsh_pair::runcmd::cmd;
use std::path::PathBuf;
use std::process::Command;

/// The fake agent of the tests.
fn fake() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_agent.sh"))
}

/// Runs git in `dir` and panics when it fails.
fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A temp folder with a main repo on main and a home folder, removed when
/// the test ends.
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
            "dsh-pair-run-cli-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main");
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["config", "user.name", "tester"]);
        git(&main, &["config", "user.email", "tester@localhost"]);
        std::fs::write(main.join("README.md"), "read me\n").unwrap();
        git(&main, &["add", "README.md"]);
        git(&main, &["commit", "-qm", "initial"]);
        Temp { root }
    }

    fn main_repo(&self) -> PathBuf {
        self.root.join("main")
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// Writes a plan file with the tasks of `tasks` (each: title, file,
    /// review) and returns its path.
    fn plan(&self, name: &str, tasks: &[(&str, &str, bool)]) -> String {
        let tasks: Vec<String> = tasks
            .iter()
            .map(|(title, file, review)| {
                format!(
                    "{{\"title\": \"{title}\", \"request\": \"r\", \"files\": [\"{file}\"], \"minutes\": 1, \"review\": {review}}}"
                )
            })
            .collect();
        let path = self.root.join(format!("{name}.json"));
        std::fs::write(
            &path,
            format!("{{\"goal\": \"ship\", \"tasks\": [{}]}}", tasks.join(", ")),
        )
        .unwrap();
        path.display().to_string()
    }

    fn args(&self, url_a: &str, url_b: &str, plan: &str) -> Vec<String> {
        vec![
            "--repo".into(),
            self.main_repo().display().to_string(),
            "--home".into(),
            self.home().display().to_string(),
            "--agent-bin".into(),
            fake().display().to_string(),
            "--url-a".into(),
            url_a.into(),
            "--url-b".into(),
            url_b.into(),
            plan.into(),
        ]
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The count of commits on HEAD of a repo.
fn commits(dir: &std::path::Path) -> usize {
    git(dir, &["rev-list", "--count", "HEAD"]).trim().parse().unwrap()
}

/// The plan runs: both tasks join, and the main repo has the two agent
/// commits, each on its own file. events.jsonl holds the events of the run.
#[test]
fn the_plan_runs_and_both_tasks_join() {
    let t = Temp::new("join");
    let plan = t.plan("p", &[("one", "a.txt", false), ("two", "b.txt", false)]);
    cmd(t.args("fake:write", "fake:write", &plan)).unwrap();
    assert_eq!(commits(&t.main_repo()), 3, "the two agent commits are missing");
    let files = git(&t.main_repo(), &["ls-tree", "--name-only", "HEAD"]);
    assert!(files.contains("a.txt"), "a.txt is missing from main");
    assert!(files.contains("b.txt"), "b.txt is missing from main");
    let events = std::fs::read_to_string(t.home().join("events.jsonl")).unwrap();
    assert!(!events.trim().is_empty(), "events.jsonl is empty");
}

/// A review fault sends the task to fix and it joins: the fix event is in
/// events.jsonl and the task joins. Both URLs are the fault-write fake: it
/// writes like write and reviews with a fault, so whichever agent wins the
/// write the run never depends on it.
#[test]
fn the_review_fault_sends_the_task_to_fix_and_it_joins() {
    let t = Temp::new("fix");
    let path = t.root.join("p.json");
    std::fs::write(
        &path,
        "{\"goal\": \"ship\", \"tasks\": [\
{\"title\": \"one\", \"request\": \"r\", \"files\": [\"a.txt\"], \"minutes\": 1, \"review\": true, \"gives\": \"gives it\"},\
{\"title\": \"two\", \"request\": \"r\", \"files\": [\"b.txt\"], \"minutes\": 1, \"review\": false, \"needs\": [0]}]}",
    )
    .unwrap();
    cmd(t.args("fake:fault-write", "fake:fault-write", &path.display().to_string())).unwrap();
    let events = std::fs::read_to_string(t.home().join("events.jsonl")).unwrap();
    let fixes: Vec<serde_json::Value> = events
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| v["step"] == "fix" && v["started"] == true)
        .collect();
    assert_eq!(fixes.len(), 1, "the fix did not run: {events}");
    assert_eq!(fixes[0]["id"], 0, "the fix is not of task 0: {events}");
    assert_eq!(commits(&t.main_repo()), 4, "the write, the fix and task 1 commits are missing");
}

/// A plan file with faults returns Err naming them.
#[test]
fn a_plan_with_faults_is_refused() {
    let t = Temp::new("faults");
    let path = t.root.join("bad.json");
    std::fs::write(&path, "{\"goal\": \"ship\", \"tasks\": [{\"title\": \"one\", \"request\": \"r\", \"files\": [], \"minutes\": 1, \"review\": false}]}").unwrap();
    let err = cmd(t.args("fake:write", "fake:write", &path.display().to_string())).unwrap_err();
    assert!(err.contains("no files"), "the fault is missing: {err}");
    assert!(!t.home().exists(), "something was spent before the plan was read");
}

/// The main repo is checked before anything starts: not on main, or changes
/// in tracked files, naming them; then nothing has been spent.
#[test]
fn the_main_repo_is_checked_before_anything() {
    let t = Temp::new("checked");
    let plan = t.plan("p", &[("one", "a.txt", false)]);
    // Not on branch main.
    git(&t.main_repo(), &["checkout", "-q", "-b", "other"]);
    let err = cmd(t.args("fake:write", "fake:write", &plan)).unwrap_err();
    assert!(err.contains("not on branch main"), "the branch fault is missing: {err}");
    assert!(!t.home().exists(), "home was made: something was spent");
    git(&t.main_repo(), &["checkout", "-q", "main"]);
    // Changes in tracked files.
    std::fs::write(t.main_repo().join("README.md"), "changed\n").unwrap();
    let err = cmd(t.args("fake:write", "fake:write", &plan)).unwrap_err();
    assert!(err.contains("changes in tracked files"), "the change fault is missing: {err}");
    assert!(err.contains("README.md"), "the file is not named: {err}");
    assert!(!t.home().exists(), "home was made: something was spent");
}

/// A home of a run that stopped halfway is used again: the first run leaves
/// commits in a and b that main never took, and the second run gives main
/// only the work of the second plan. events.jsonl starts empty in each run.
#[test]
fn a_home_of_a_run_that_stopped_is_used_again() {
    let t = Temp::new("reuse");
    // The first run: two reviewed tasks, with the write-once fake. Each
    // agent writes one task and leaves its commit on main of its copy; the
    // reviews and the rewrites fail from the second call on, and the run
    // stops after the second failure of a task. Whoever writes which task,
    // both copies end with one reachable commit and main with none.
    let plan1 = t.plan("p1", &[("one", "a.txt", true), ("two", "b.txt", true)]);
    let err = cmd(t.args("fake:write-once", "fake:write-once", &plan1)).unwrap_err();
    assert!(err.contains("failed twice"), "the run did not stop: {err}");
    // Commits left in a and b by the first one, none taken by main.
    assert_eq!(commits(&t.home().join("a")), 2, "a has no commit left");
    assert_eq!(commits(&t.home().join("b")), 2, "b has no commit left");
    assert_eq!(commits(&t.main_repo()), 1, "main took the commits of the first run");
    // The second run over the same home, with the write fake.
    let plan2 = t.plan("p2", &[("x", "x.txt", false)]);
    cmd(t.args("fake:write", "fake:write", &plan2)).unwrap();
    // Main gets only the work of the second plan.
    assert_eq!(commits(&t.main_repo()), 2, "main did not take exactly the second commit");
    let files = git(&t.main_repo(), &["ls-tree", "--name-only", "HEAD"]);
    assert!(files.contains("x.txt"), "x.txt is missing from main");
    assert!(!files.contains("a.txt"), "main took the work of the first plan");
    assert!(!files.contains("b.txt"), "main took the work of the first plan");
    // events.jsonl holds only the events of the second run.
    let events = std::fs::read_to_string(t.home().join("events.jsonl")).unwrap();
    assert!(!events.trim().is_empty(), "events.jsonl is empty");
    assert!(!events.contains("one"), "the events of the first run are still there");
    assert!(!events.contains("two"), "the events of the first run are still there");
}