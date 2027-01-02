//! defaults — the pure default functions, the reader of .dsh-pair.json and
//! the planning.json lifecycle of plan. Every test passes a temp folder as
//! home, fake URLs and the fake agent as --agent-bin: no test reads $HOME
//! or ~/dsh-pair-home, no test touches a real engine, and no test runs
//! chao or any manifiestate_* command.

use dsh_pair::plancmd::cmd as plan_cmd;
use dsh_pair::runcmd::cmd as run_cmd;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The fake agent of the tests.
fn fake() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_agent.sh"))
}

/// Runs git in `dir` and panics when it fails.
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A temp folder with a git repo on branch main and one commit, removed
/// when the test ends.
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
            "dsh-pair-defaults-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.name", "tester"]);
        git(&root, &["config", "user.email", "tester@localhost"]);
        std::fs::write(root.join("README.md"), "read me\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-qm", "initial"]);
        Temp { root }
    }

    fn repo(&self) -> &Path {
        &self.root
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// Writes a plan file with one task and returns its path.
    fn plan(&self) -> String {
        let path = self.root.join("p.json");
        std::fs::write(
            &path,
            r#"{"goal": "ship", "tasks": [{"title": "one", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false}]}"#,
        )
        .unwrap();
        path.display().to_string()
    }

    /// The args of plan_cmd: --repo the temp repo, --home `home`, the fake
    /// agent, the fake URL, --out `out` and the goal "ship it".
    fn plan_args(&self, home: &Path, url: &str, out: &Path) -> Vec<String> {
        vec![
            "--repo".into(),
            self.repo().display().to_string(),
            "--home".into(),
            home.display().to_string(),
            "--agent-bin".into(),
            fake().display().to_string(),
            "--url".into(),
            url.into(),
            "--out".into(),
            out.display().to_string(),
            "ship it".into(),
        ]
    }

    /// The args of run_cmd: --repo the temp repo, --home the temp home, the
    /// fake agent, the two fake URLs and the positional `plan`.
    fn run_args(&self, plan: &str) -> Vec<String> {
        vec![
            "--repo".into(),
            self.repo().display().to_string(),
            "--home".into(),
            self.home().display().to_string(),
            "--agent-bin".into(),
            fake().display().to_string(),
            "--url-a".into(),
            "fake:write".into(),
            "--url-b".into(),
            "fake:write".into(),
            plan.into(),
        ]
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The JSON of `path`.
fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The defaults are pure: each takes its input as a parameter, so no test
/// ever reads $HOME or ~/dsh-pair-home.
#[test]
fn the_defaults_are_pure() {
    assert_eq!(
        dsh_pair::defaults::default_home(Some("/tmp/x".into())).unwrap(),
        PathBuf::from("/tmp/x/dsh-pair-home")
    );
    // A missing $HOME is an Err naming it; an empty one is missing too.
    let err = dsh_pair::defaults::default_home(None).unwrap_err();
    assert!(err.contains("HOME"), "HOME is not named: {err}");
    assert!(dsh_pair::defaults::default_home(Some("".into())).is_err());
    // The agent-bin: the file dsh-rs in the directory of the program.
    assert_eq!(
        dsh_pair::defaults::default_agent_bin(Path::new("/opt/bin/dsh-rs-x")),
        PathBuf::from("/opt/bin/dsh-rs")
    );
    // The repo: the current folder.
    assert_eq!(
        dsh_pair::defaults::default_repo(Path::new("/work")),
        PathBuf::from("/work")
    );
    // The plan file: plan.json in the home.
    assert_eq!(
        dsh_pair::defaults::default_plan_out(Path::new("/h")),
        PathBuf::from("/h/plan.json")
    );
    // The URLs and the default limit.
    assert_eq!(
        dsh_pair::defaults::DEFAULT_URL,
        "http://127.0.0.1:8094/v1"
    );
    assert_eq!(
        dsh_pair::defaults::DEFAULT_URL_A,
        "http://127.0.0.1:8094/v1"
    );
    assert_eq!(
        dsh_pair::defaults::DEFAULT_URL_B,
        "http://127.0.0.1:8095/v1"
    );
    assert_eq!(dsh_pair::defaults::DEFAULT_LIMIT_MIN, 60);
}

/// A good .dsh-pair.json: the checks, each a string check with no paths,
/// the limit_min, and the "ahead" switch off when the file has none.
#[test]
fn the_checks_file_is_read() {
    let t = Temp::new("checks-good");
    std::fs::write(
        t.repo().join(".dsh-pair.json"),
        r#"{"checks": ["cargo test --offline -p dsh-pair", "cd app && cargo test --offline"], "limit_min": 30}"#,
    )
    .unwrap();
    let (checks, limit, ahead) = dsh_pair::defaults::read_checks(t.repo()).unwrap();
    assert!(!ahead, "the switch is off when the file has none");
    assert_eq!(
        checks,
        vec![
            dsh_pair::defaults::FileCheck {
                run: "cargo test --offline -p dsh-pair".to_string(),
                paths: vec![],
            },
            dsh_pair::defaults::FileCheck {
                run: "cd app && cargo test --offline".to_string(),
                paths: vec![],
            },
        ]
    );
    assert_eq!(limit, Some(30));
}

/// The two forms of a check — the string, which always runs, and the object
/// {"run", "paths"}, whose object with no paths also always runs — and the
/// wrong ones: an object with no run, a run that is not a string, paths
/// that are not a list, a path that is not a string, and an item that is
/// neither a string nor an object. Every Err names the file path.
#[test]
fn a_check_is_a_string_or_an_object_with_paths() {
    let t = Temp::new("checks-forms");
    let path = t.repo().join(".dsh-pair.json");
    std::fs::write(
        &path,
        r#"{"checks": [
            "cargo test --offline",
            {"run": "cd app && cargo test --offline", "paths": ["app/", "crates/dsh-guard/"]},
            {"run": "cargo test --offline -p dsh-pair"}
        ]}"#,
    )
    .unwrap();
    let (checks, _, _) = dsh_pair::defaults::read_checks(t.repo()).unwrap();
    assert_eq!(checks.len(), 3);
    // The string: no paths, it always runs.
    assert_eq!(checks[0].run, "cargo test --offline");
    assert!(checks[0].paths.is_empty());
    // The object with paths: its paths, as they are.
    assert_eq!(checks[1].run, "cd app && cargo test --offline");
    assert_eq!(checks[1].paths, vec!["app/", "crates/dsh-guard/"]);
    // The object with no paths: it always runs, its paths are empty.
    assert_eq!(checks[2].run, "cargo test --offline -p dsh-pair");
    assert!(checks[2].paths.is_empty());
    let want = path.display().to_string();
    for bad in [
        r#"{"checks": [{"paths": ["app/"]}]}"#,
        r#"{"checks": [{"run": 5, "paths": ["app/"]}]}"#,
        r#"{"checks": [{"run": "x", "paths": "app/"}]}"#,
        r#"{"checks": [{"run": "x", "paths": [5]}]}"#,
        r#"{"checks": [5]}"#,
    ] {
        std::fs::write(&path, bad).unwrap();
        let err = dsh_pair::defaults::read_checks(t.repo()).unwrap_err();
        assert!(err.contains(&want), "the path is not named: {err}");
    }
}

/// A missing file means no checks, no limit and the switch off.
#[test]
fn a_missing_checks_file_means_no_checks() {
    let t = Temp::new("checks-missing");
    let (checks, limit, ahead) = dsh_pair::defaults::read_checks(t.repo()).unwrap();
    assert!(checks.is_empty());
    assert_eq!(limit, None);
    assert!(!ahead);
}

/// The "ahead" switch next to limit_min: absent or false is off, true is
/// on, and anything else — a string, a number, null — is an Err naming the
/// file path, as limit_min does.
#[test]
fn the_ahead_switch_reads_true_and_false_and_errs_on_anything_else() {
    let t = Temp::new("ahead-switch");
    let path = t.repo().join(".dsh-pair.json");
    std::fs::write(&path, r#"{"ahead": true}"#).unwrap();
    assert!(dsh_pair::defaults::read_checks(t.repo()).unwrap().2);
    std::fs::write(&path, r#"{"ahead": false}"#).unwrap();
    assert!(!dsh_pair::defaults::read_checks(t.repo()).unwrap().2);
    std::fs::write(&path, r#"{"checks": []}"#).unwrap();
    assert!(!dsh_pair::defaults::read_checks(t.repo()).unwrap().2);
    let want = path.display().to_string();
    for bad in [
        r#"{"ahead": "yes"}"#,
        r#"{"ahead": 1}"#,
        r#"{"ahead": null}"#,
        r#"{"ahead": {}}"#,
    ] {
        std::fs::write(&path, bad).unwrap();
        let err = dsh_pair::defaults::read_checks(t.repo()).unwrap_err();
        assert!(err.contains(&want), "the path is not named: {err}");
        assert!(err.contains("ahead"), "the Err names the switch: {err}");
    }
}

/// The "early" switch next to "ahead", with the same rules: absent or false
/// is off, true is on, and anything else — a string, a number, null — is an
/// Err naming the file path.
#[test]
fn the_early_switch_reads_true_and_false_and_errs_on_anything_else() {
    let t = Temp::new("early-switch");
    let path = t.repo().join(".dsh-pair.json");
    std::fs::write(&path, r#"{"early": true}"#).unwrap();
    assert!(dsh_pair::defaults::read_early(t.repo()).unwrap());
    std::fs::write(&path, r#"{"early": false}"#).unwrap();
    assert!(!dsh_pair::defaults::read_early(t.repo()).unwrap());
    std::fs::write(&path, r#"{"checks": []}"#).unwrap();
    assert!(!dsh_pair::defaults::read_early(t.repo()).unwrap());
    let want = path.display().to_string();
    for bad in [
        r#"{"early": "yes"}"#,
        r#"{"early": 1}"#,
        r#"{"early": null}"#,
        r#"{"early": {}}"#,
    ] {
        std::fs::write(&path, bad).unwrap();
        let err = dsh_pair::defaults::read_early(t.repo()).unwrap_err();
        assert!(err.contains(&want), "the path is not named: {err}");
        assert!(err.contains("early"), "the Err names the switch: {err}");
    }
}

/// A file that exists but cannot be read or parsed is an Err naming the
/// file path: broken JSON, a checks that is not a list, a limit_min that
/// is not a number, and a directory at the path.
#[test]
fn a_broken_checks_file_names_the_path() {
    let t = Temp::new("checks-broken");
    let path = t.repo().join(".dsh-pair.json");
    let want = path.display().to_string();
    std::fs::write(&path, "{not json").unwrap();
    let err = dsh_pair::defaults::read_checks(t.repo()).unwrap_err();
    assert!(err.contains(&want), "the path is not named: {err}");
    std::fs::write(&path, r#"{"checks": "no"}"#).unwrap();
    let err = dsh_pair::defaults::read_checks(t.repo()).unwrap_err();
    assert!(err.contains(&want), "the path is not named: {err}");
    std::fs::write(&path, r#"{"checks": [], "limit_min": "no"}"#).unwrap();
    let err = dsh_pair::defaults::read_checks(t.repo()).unwrap_err();
    assert!(err.contains(&want), "the path is not named: {err}");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let err = dsh_pair::defaults::read_checks(t.repo()).unwrap_err();
    assert!(err.contains(&want), "the path is not named: {err}");
}

/// The "after" list reads with the same code as "checks": the two forms —
/// the string, which always runs, and the object {"run", "paths"} — a
/// missing list is an empty one, and the wrong ones Err naming the file
/// path, as the checks do.
#[test]
fn the_after_list_reads_with_the_checks_code() {
    let t = Temp::new("after-forms");
    let path = t.repo().join(".dsh-pair.json");
    std::fs::write(
        &path,
        r#"{"after": [
            "cargo build --release --offline",
            {"run": "cd app && cargo build --release --offline", "paths": ["app/"]},
            {"run": "cargo build --release --offline -p dsh-pair"}
        ]}"#,
    )
    .unwrap();
    let after = dsh_pair::defaults::read_after(t.repo()).unwrap();
    assert_eq!(after.len(), 3);
    assert_eq!(after[0].run, "cargo build --release --offline");
    assert!(after[0].paths.is_empty());
    assert_eq!(after[1].run, "cd app && cargo build --release --offline");
    assert_eq!(after[1].paths, vec!["app/"]);
    assert_eq!(after[2].run, "cargo build --release --offline -p dsh-pair");
    assert!(after[2].paths.is_empty());
    // A missing list is an empty one.
    std::fs::write(&path, r#"{"checks": []}"#).unwrap();
    assert!(dsh_pair::defaults::read_after(t.repo()).unwrap().is_empty());
    // The wrong ones Err naming the path.
    let want = path.display().to_string();
    for bad in [
        r#"{"after": [{"paths": ["app/"]}]}"#,
        r#"{"after": [{"run": 5}]}"#,
        r#"{"after": [5]}"#,
        r#"{"after": "no"}"#,
    ] {
        std::fs::write(&path, bad).unwrap();
        let err = dsh_pair::defaults::read_after(t.repo()).unwrap_err();
        assert!(err.contains(&want), "the path is not named: {err}");
    }
}

/// planning.json in the home: ready when the plan is written, with the
/// goal, the pid of the process, the start time in milliseconds and no
/// error; the home is made when missing, and the plan itself parses.
#[test]
fn planning_json_goes_planning_then_ready() {
    let t = Temp::new("plan-ready");
    let home = t.home();
    let out = t.root.join("plan.json");
    plan_cmd(t.plan_args(&home, "fake:plan", &out)).unwrap();
    let planning = read_json(&home.join("planning.json"));
    assert_eq!(planning["state"], "ready");
    assert_eq!(planning["goal"], "ship it");
    assert_eq!(planning["pid"].as_u64().unwrap(), std::process::id() as u64);
    assert!(planning["error"].is_null());
    assert!(planning["started_at_ms"].as_u64().unwrap() > 0);
    let plan =
        dsh_pair::plan::Plan::parse(&std::fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(plan.goal, "ship");
}

/// An answer that is never JSON: the state goes to failed with the error
/// text, the goal and the pid still there, and cmd is Err as today.
#[test]
fn planning_json_goes_planning_then_failed() {
    let t = Temp::new("plan-failed");
    let home = t.home();
    let out = t.root.join("plan.json");
    let err = plan_cmd(t.plan_args(&home, "fake:other", &out)).unwrap_err();
    assert!(
        err.contains("expected value"),
        "the faults are missing: {err}"
    );
    let planning = read_json(&home.join("planning.json"));
    assert_eq!(planning["state"], "failed");
    assert_eq!(planning["error"].as_str().unwrap(), err);
    assert_eq!(planning["goal"], "ship it");
    assert_eq!(planning["pid"].as_u64().unwrap(), std::process::id() as u64);
}

/// A home that cannot be made — a file at the path: the planning.json
/// write fails with one warning on stderr and the command goes on; the
/// plan is still written.
#[test]
fn a_home_that_cannot_be_made_is_one_warning() {
    let t = Temp::new("plan-warning");
    let homefile = t.root.join("homefile");
    std::fs::write(&homefile, "not a dir\n").unwrap();
    let out = t.root.join("plan.json");
    plan_cmd(t.plan_args(&homefile, "fake:plan", &out)).unwrap();
    assert!(out.exists(), "the plan was not written");
}

/// A run with no --check reads the checks of .dsh-pair.json in the repo
/// root: with no file the run joins; with a check that always fails in the
/// file, the join runs it — a check that fails fails wherever it runs — so
/// the task does not join and the run is Err.
#[test]
fn a_run_without_check_reads_the_checks_file() {
    let t = Temp::new("run-checks");
    let plan = t.plan();
    // No .dsh-pair.json: no checks, the run joins.
    run_cmd(t.run_args(&plan)).unwrap();
    // The file, with a check that always fails: the run is Err.
    std::fs::write(
        t.repo().join(".dsh-pair.json"),
        r#"{"checks": ["false"], "limit_min": 30}"#,
    )
    .unwrap();
    assert!(run_cmd(t.run_args(&plan)).is_err());
}