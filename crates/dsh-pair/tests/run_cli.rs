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

/// The real binary of the tests.
fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dsh-pair"))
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

/// Runs git in `dir` and carries the output; the caller decides success.
fn git_raw(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

/// Puts one state of a home cut halfway in the copy `dir`:
/// - "detached": a detached HEAD, as a review cut left it.
/// - "rebase": a rebase in progress that conflicted: a branch with a commit
///   that changes a line of README.md, main with a different change to the
///   same line, then the rebase, stopped on the conflict.
/// - "cherry-pick": the same branch, then the cherry-pick of it on main,
///   stopped on the conflict.
/// - "dirty": uncommitted changes and a new file.
/// Every setup step fails the test when git fails; only the op that has to
/// conflict carries its output. After the cut the state is asserted to be
/// really there: rebase-merge or rebase-apply, CHERRY_PICK_HEAD, an empty
/// branch name, or the two files in git status --porcelain.
fn cut(dir: &std::path::Path, state: &str) {
    match state {
        "detached" => {
            git(dir, &["checkout", "-q", "--detach"]);
            assert!(
                git(dir, &["branch", "--show-current"]).trim().is_empty(),
                "the detached cut left the copy on a branch"
            );
        }
        "rebase" | "cherry-pick" => {
            let branch = if state == "rebase" { "side" } else { "cp" };
            // The branch, with a commit that changes a line of README.md.
            git(dir, &["checkout", "-q", "-b", branch]);
            std::fs::write(dir.join("README.md"), format!("{state}\n")).unwrap();
            git(dir, &["commit", "-qam", state]);
            // Back to main, with a different change to the same line.
            git(dir, &["checkout", "-q", "main"]);
            std::fs::write(dir.join("README.md"), "main\n").unwrap();
            git(dir, &["commit", "-qam", "mainline"]);
            // The op, which has to stop on the conflict.
            let op = if state == "rebase" { "rebase" } else { "cherry-pick" };
            let out = git_raw(dir, &[op, branch]);
            assert!(!out.status.success(), "the {state} did not conflict");
            // The state is really there, not only that the command failed.
            let git_dir = dir.join(".git");
            if state == "rebase" {
                assert!(
                    git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists(),
                    "no rebase is in progress in {}",
                    dir.display()
                );
            } else {
                assert!(
                    git_dir.join("CHERRY_PICK_HEAD").exists(),
                    "no cherry-pick is in progress in {}",
                    dir.display()
                );
            }
        }
        "dirty" => {
            std::fs::write(dir.join("README.md"), "dirty\n").unwrap();
            std::fs::write(dir.join("untracked.txt"), "new\n").unwrap();
            let status = git(dir, &["status", "--porcelain"]);
            assert!(
                status.contains("README.md"),
                "the changed file is not in the status: {status}"
            );
            assert!(
                status.contains("untracked.txt"),
                "the new file is not in the status: {status}"
            );
        }
        _ => unreachable!(),
    }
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

/// The run leaves run.json and result.json in the home. run.json holds the
/// start moment, the pid of the run — the test process, since cmd runs
/// in-process — and the plan as read from the plan file. result.json holds
/// the minutes, the joined ids, the counts and no stopped text.
#[test]
fn run_json_and_result_json_hold_the_plan_ids_and_the_pid() {
    let t = Temp::new("json-files");
    let plan = t.plan("p", &[("one", "a.txt", false), ("two", "b.txt", false)]);
    cmd(t.args("fake:write", "fake:write", &plan)).unwrap();
    let run_text = std::fs::read_to_string(t.home().join("run.json")).expect("no run.json");
    let run: serde_json::Value = serde_json::from_str(&run_text).expect("run.json does not parse");
    assert!(
        run["started_at_ms"].as_u64().is_some(),
        "no started_at_ms: {run}"
    );
    assert_eq!(
        run["pid"].as_u64(),
        Some(std::process::id() as u64),
        "the pid is not the run's: {run}"
    );
    assert_eq!(run["plan"]["goal"], "ship", "the plan goal is missing: {run}");
    let titles: Vec<String> = run["plan"]["tasks"]
        .as_array()
        .expect("no plan tasks")
        .iter()
        .map(|task| task["title"].as_str().expect("no title").to_string())
        .collect();
    assert_eq!(
        titles,
        vec!["one".to_string(), "two".to_string()],
        "the plan tasks are not the plan's: {run}"
    );
    let result_text = std::fs::read_to_string(t.home().join("result.json"))
        .expect("no result.json");
    let result: serde_json::Value =
        serde_json::from_str(&result_text).expect("result.json does not parse");
    assert!(
        result["minutes"].as_f64().is_some(),
        "no minutes: {result}"
    );
    assert_eq!(result["joined"], serde_json::json!([0, 1]), "the joined ids are wrong: {result}");
    assert_eq!(result["joins"], serde_json::json!(2), "the joins count is wrong: {result}");
    assert_eq!(result["reviews"], serde_json::json!(0), "the reviews count is wrong: {result}");
    assert_eq!(result["fixes"], serde_json::json!(0), "the fixes count is wrong: {result}");
    assert!(result["stopped"].is_null(), "the stopped text is not null: {result}");
}

/// The old result.json is gone when the run fails before pair::run returns
/// Ok: the second run cannot empty events.jsonl — a folder sits in its
/// place — so the run fails at that point, before any pair runs, and the
/// result of the first run is already removed.
#[test]
fn an_old_result_json_is_gone_when_the_run_fails_before_pair_run() {
    let t = Temp::new("stale-result");
    let plan = t.plan("p", &[("one", "a.txt", false)]);
    cmd(t.args("fake:write", "fake:write", &plan)).unwrap();
    assert!(
        t.home().join("result.json").exists(),
        "the first run left no result.json"
    );
    std::fs::remove_file(t.home().join("events.jsonl")).unwrap();
    std::fs::create_dir(t.home().join("events.jsonl")).unwrap();
    let err = cmd(t.args("fake:write", "fake:write", &plan)).unwrap_err();
    assert!(
        err.contains("events.jsonl"),
        "the run did not fail at the events: {err}"
    );
    assert!(
        !t.home().join("result.json").exists(),
        "the old result.json is still there"
    );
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

/// A review answered badly once is asked again: the reviewer answers two
/// review calls — the bad one and the retry — and the run goes on: the
/// task joins and main takes its commit. The fake counts the review
/// calls in home/.fake-reviews, beside the copies, because hide()
/// cleans a copy after the review.
#[test]
fn a_review_answered_badly_once_is_asked_again_and_the_run_goes_on() {
    let t = Temp::new("review-retry");
    let plan = t.plan("p", &[("one", "a.txt", true)]);
    cmd(t.args("fake:review-once-bad", "fake:review-once-bad", &plan)).unwrap();
    assert_eq!(commits(&t.main_repo()), 2, "the task did not join");
    let calls: usize = std::fs::read_to_string(t.home().join(".fake-reviews"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(calls, 2, "the review was not asked again");
}

/// A review answered badly twice stops the run with the Err: the review
/// fails, the task is dropped and counted, the second failure of the same
/// task stops the run, and main takes nothing.
#[test]
fn a_review_answered_badly_twice_stops_the_run() {
    let t = Temp::new("review-bad-twice");
    let plan = t.plan("p", &[("one", "a.txt", true)]);
    let err = cmd(t.args("fake:review-twice-bad", "fake:review-twice-bad", &plan)).unwrap_err();
    assert!(err.contains("failed twice"), "the run did not stop: {err}");
    assert!(err.contains("the review failed"), "the reason is missing: {err}");
    assert_eq!(commits(&t.main_repo()), 1, "main took the work of the dropped task");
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

/// The arguments of run: every option is optional with the default of
/// `defaults`, and the positional is optional too — none is home/plan.json.
/// Two positionals give an Err naming the second; a word that starts with
/// "--" and is not a known option is an Err naming it with the usage; an
/// option without its value is the usage; and options may come after the
/// positional.
#[test]
fn the_arguments_are_the_one_parser() {
    let t = Temp::new("args");
    let usage = "usage: dsh-pair run [--repo DIR] [--home DIR] [--agent-bin FILE] [--url-a URL] [--url-b URL] [--check \"COMMAND\"]... [--limit-min N] [PLAN]";
    let plan = t.plan("p", &[("one", "a.txt", false)]);
    // No positional: the plan is home/plan.json — missing, the run names
    // the path; there, the plan runs.
    let mut args = t.args("fake:write", "fake:write", &plan);
    args.pop();
    let want = t.home().join("plan.json").display().to_string();
    let err = cmd(args).unwrap_err();
    assert!(err.contains(&want), "the plan path is not named: {err}");
    std::fs::create_dir_all(t.home()).unwrap();
    std::fs::write(
        t.home().join("plan.json"),
        std::fs::read_to_string(&plan).unwrap(),
    )
    .unwrap();
    // There, the plan runs: home/plan.json is read and the task joins.
    let args = t.args("fake:write", "fake:write", &plan);
    cmd(args[0..args.len() - 1].to_vec()).unwrap();
    // Two positionals: an Err naming the second, with the usage.
    let mut args = t.args("fake:write", "fake:write", &plan);
    args.push("extra.json".into());
    let err = cmd(args).unwrap_err();
    assert!(err.contains("extra.json"), "the second is not named: {err}");
    assert!(err.contains("usage: dsh-pair run"), "the usage is missing: {err}");
    // An unknown option: an Err naming it, with the usage.
    let mut args = t.args("fake:write", "fake:write", &plan);
    args.push("--bogus".into());
    let err = cmd(args).unwrap_err();
    assert!(err.contains("--bogus"), "the option is not named: {err}");
    assert!(err.contains("usage: dsh-pair run"), "the usage is missing: {err}");
    // An option without its value: the usage.
    let mut args = t.args("fake:write", "fake:write", &plan);
    args.truncate(args.len() - 1);
    args.push("--home".into());
    assert_eq!(cmd(args).unwrap_err(), usage);
    // Options after the positional: the plan runs and joins — the second
    // successful run of this test, so three commits: initial, the run
    // without positional, and this one.
    let mut args = t.args("fake:write", "fake:write", &plan);
    args.pop(); // the positional, moved to the front
    args.insert(0, plan.clone());
    cmd(args).unwrap();
    assert_eq!(commits(&t.main_repo()), 3, "an agent commit is missing");
}

/// No global identity in sight: git config user.email exits 1 when nothing
/// is set, and the run sets the identity of dsh-pair in the copies instead
/// of failing. The binary runs as a child process with HOME,
/// XDG_CONFIG_HOME and GIT_CONFIG_NOSYSTEM scrubbed, so no global identity
/// is seen; any other git error stays an Err.
#[test]
fn no_identity_is_set_in_the_copies_not_an_error() {
    let t = Temp::new("identity");
    let plan = t.plan("p", &[("one", "a.txt", false)]);
    let nohome = t.root.join("nohome");
    std::fs::create_dir_all(&nohome).unwrap();
    let out = Command::new(bin())
        .args([
            "run",
            "--repo",
            t.main_repo().to_str().unwrap(),
            "--home",
            t.home().to_str().unwrap(),
            "--agent-bin",
            fake().to_str().unwrap(),
            "--url-a",
            "fake:write",
            "--url-b",
            "fake:write",
            plan.as_str(),
        ])
        .env("HOME", &nohome)
        .env("XDG_CONFIG_HOME", nohome.join(".config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The commits of the run carry the identity the copies set.
    let author = git(&t.main_repo(), &["log", "--pretty=format:%an <%ae>", "-1"]);
    assert_eq!(
        author.trim(),
        "dsh-pair <dsh-pair@localhost>",
        "the identity of the commits is not the one set"
    );
}

/// A home cut halfway must start clean: before the pair starts, a and b
/// come back to branch main at what the main repo has now, with nothing
/// left over, and ignored files such as target/ stay. Each of the three
/// states of the cut — detached HEAD (cut during a review), a rebase or a
/// cherry-pick in progress, uncommitted and new files — in both copies,
/// and a dirty join copy, which starts clean by itself. Every run ends
/// with every task Joined, or cmd is Err.
#[test]
fn a_home_cut_halfway_starts_clean() {
    for state in ["detached", "rebase", "cherry-pick", "dirty"] {
        let t = Temp::new(&format!("cut-{state}"));
        // The first run makes the home and joins one task.
        let plan1 = t.plan("p1", &[("one", "a.txt", false)]);
        cmd(t.args("fake:write", "fake:write", &plan1)).unwrap();
        // The main repo gains a .gitignore, so target/ is ignored.
        std::fs::write(t.main_repo().join(".gitignore"), "target/\n").unwrap();
        git(&t.main_repo(), &["add", ".gitignore"]);
        git(&t.main_repo(), &["commit", "-qm", "ignore"]);
        // An ignored file in both copies: it must stay through the reset.
        for name in ["a", "b"] {
            let dir = t.home().join(name);
            std::fs::create_dir_all(dir.join("target")).unwrap();
            std::fs::write(dir.join("target").join("keep.txt"), "keep\n").unwrap();
        }
        // The cut, in both copies.
        cut(&t.home().join("a"), state);
        cut(&t.home().join("b"), state);
        // The join copy starts clean by itself: dirty it and the run must
        // still end with every task Joined.
        std::fs::write(t.home().join("join").join("README.md"), "dirty\n").unwrap();
        std::fs::write(t.home().join("join").join("untracked.txt"), "new\n").unwrap();
        // The second run over the same home.
        let plan2 = t.plan("p2", &[("x", "x.txt", false)]);
        cmd(t.args("fake:write", "fake:write", &plan2)).unwrap();
        // Every task Joined — or cmd is Err — and main has the work of
        // both plans, the ignore commit, and the second run's task.
        assert_eq!(commits(&t.main_repo()), 4, "the commits of the two runs and the ignore");
        let files = git(&t.main_repo(), &["ls-tree", "--name-only", "HEAD"]);
        assert!(files.contains("x.txt"), "x.txt is missing from main");
        // Nothing left over in the copies: branch main, clean, and the
        // ignored file stayed.
        for name in ["a", "b", "join"] {
            let dir = t.home().join(name);
            let status = git(&dir, &["status", "--porcelain"]);
            assert!(status.trim().is_empty(), "{name} has leftovers: {status}");
        }
        for name in ["a", "b"] {
            assert_eq!(
                git(&t.home().join(name), &["branch", "--show-current"]).trim(),
                "main",
                "{name} is not on branch main"
            );
            assert!(
                t.home().join(name).join("target").join("keep.txt").exists(),
                "{name} lost the ignored file"
            );
            assert!(!t.home().join(name).join("untracked.txt").exists(), "{name} kept the new file");
        }
    }
}

/// With a listener for A and a closed port for B, the run stops before
/// anything starts: the error names B and its URL, and the home folder is
/// not created. The closed port is 1 of 127.0.0.1, fixed: a parallel test
/// cannot take it, unlike a port 0 that the kernel frees again.
#[test]
fn a_run_stops_when_the_engine_of_one_agent_does_not_answer() {
    let t = Temp::new("engine");
    let plan = t.plan("p", &[("one", "a.txt", false)]);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url_a = format!("http://127.0.0.1:{}/v1", listener.local_addr().unwrap().port());
    let url_b = "http://127.0.0.1:1/v1".to_string();
    let err = cmd(t.args(&url_a, &url_b, &plan)).unwrap_err();
    assert!(err.contains("B"), "{err}");
    assert!(err.contains(&url_b), "{err}");
    assert!(!err.contains(&url_a), "{err}");
    assert!(!t.home().exists(), "the home folder was created");
}

/// With both ports closed, the error names both agents and both URLs. The
/// closed ports are 1 and 2 of 127.0.0.1, fixed, for the reason above.
#[test]
fn a_run_stops_when_both_engines_do_not_answer_and_names_both() {
    let t = Temp::new("engines");
    let plan = t.plan("p", &[("one", "a.txt", false)]);
    let url_a = "http://127.0.0.1:1/v1".to_string();
    let url_b = "http://127.0.0.1:2/v1".to_string();
    let err = cmd(t.args(&url_a, &url_b, &plan)).unwrap_err();
    assert!(err.contains("A"), "{err}");
    assert!(err.contains("B"), "{err}");
    assert!(err.contains(&url_a), "{err}");
    assert!(err.contains(&url_b), "{err}");
}