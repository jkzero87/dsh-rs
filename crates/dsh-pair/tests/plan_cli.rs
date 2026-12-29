//! The plan subcommand against the fake agent, never a model: the plan that
//! passes is written and parses, the faults go back once when the first
//! answer is bad, the answer inside a fence is taken from its braces, the
//! second prompt holds the first answer and its faults, an answer that is
//! never JSON faults after 3 sends, the chained plan that leaves one agent
//! waiting is repaired by the second answer or accepted with the warning
//! when it never improves, and an option without its value is the usage —
//! every option is optional with the default of `defaults`.

use dsh_pair::plancmd::cmd;
use std::path::PathBuf;

/// The fake agent of the tests.
fn fake() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_agent.sh"))
}

/// The real binary of the tests.
fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dsh-pair"))
}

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
            "dsh-pair-plan-cli-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // The plan command compares git status before and after every call:
        // the repo is a git repo, and the fake's own files are ignored so
        // they never read as a change of the repo.
        let st = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(st.success());
        std::fs::write(
            root.join(".gitignore"),
            ".fake-count\n.fake-prompts\nfake.txt\n",
        )
        .unwrap();
        // The home of the tests, temporary: never the real ~/dsh-pair-home.
        std::fs::create_dir_all(root.join("home")).unwrap();
        Temp { root }
    }

    fn arg(&self, name: &str) -> String {
        self.root.join(name).display().to_string()
    }

    fn args(&self, url: &str) -> Vec<String> {
        vec![
            "--repo".into(),
            self.root.display().to_string(),
            "--home".into(),
            self.root.join("home").display().to_string(),
            "--agent-bin".into(),
            fake().display().to_string(),
            "--url".into(),
            url.into(),
            "--out".into(),
            self.arg("plan.json"),
            "ship it".into(),
        ]
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The plan that passes: written to --out, parses with Plan::parse, and the
/// goal of the plan is the goal of the file.
#[test]
fn the_plan_that_passes_is_written() {
    let t = Temp::new("plan");
    cmd(t.args("fake:plan")).unwrap();
    let text = std::fs::read_to_string(t.root.join("plan.json")).unwrap();
    let plan = dsh_pair::plan::Plan::parse(&text).unwrap();
    assert_eq!(plan.goal, "ship");
    assert_eq!(plan.tasks.len(), 2);
}

/// The answer inside a fence with words around it: the program takes it from
/// the first { to the last } and the plan passes.
#[test]
fn the_answer_inside_a_fence_is_taken() {
    let t = Temp::new("fenced");
    cmd(t.args("fake:plan-fenced")).unwrap();
    let text = std::fs::read_to_string(t.root.join("plan.json")).unwrap();
    let plan = dsh_pair::plan::Plan::parse(&text).unwrap();
    assert_eq!(plan.goal, "ship");
}

/// The faults of the first answer go back once: the plan written is valid.
#[test]
fn the_faults_go_back_once() {
    let t = Temp::new("once-bad");
    cmd(t.args("fake:plan-once-bad")).unwrap();
    let text = std::fs::read_to_string(t.root.join("plan.json")).unwrap();
    dsh_pair::plan::Plan::parse(&text).unwrap();
    // The second prompt holds the first answer and its faults, and asks for
    // the whole plan corrected.
    let prompts = std::fs::read_to_string(t.root.join(".fake-prompts")).unwrap();
    let mut calls: Vec<&str> = prompts.split("\n@@@\n").collect();
    calls.pop(); // the empty part after the last @@@
    assert_eq!(calls.len(), 2, "the loop ran {} times", calls.len());
    assert!(calls[1].contains("{"), "the first answer is missing");
    assert!(
        calls[1].contains("the answer has no JSON"),
        "the faults are missing: {}",
        calls[1]
    );
    assert!(
        calls[1].contains("Correct the whole plan"),
        "the correction ask is missing"
    );
}

/// An answer that is never JSON: Err carrying the faults after 3 sends.
/// The fake prints the task text, which is the prompt; the schema inside it
/// is taken as the JSON and faults as invalid JSON.
#[test]
fn the_faults_go_back_three_times() {
    let t = Temp::new("other");
    let err = cmd(t.args("fake:other")).unwrap_err();
    assert!(
        err.contains("expected value"),
        "the faults are missing: {err}"
    );
}

/// The chained plan — two tasks of one minute each, the second needing the
/// first — parses with only the waiting fault: the fault goes back once
/// with the chain named and the repair guidance, and the second answer,
/// the normal plan, is accepted.
#[test]
fn the_chained_plan_is_repaired_in_the_second_try() {
    let t = Temp::new("chained-once");
    cmd(t.args("fake:plan-chained-once")).unwrap();
    let text = std::fs::read_to_string(t.root.join("plan.json")).unwrap();
    let plan = dsh_pair::plan::Plan::parse(&text).unwrap();
    assert_eq!(plan.goal, "ship");
    assert_eq!(plan.tasks.len(), 2);
    let prompts = std::fs::read_to_string(t.root.join(".fake-prompts")).unwrap();
    let mut calls: Vec<&str> = prompts.split("\n@@@\n").collect();
    calls.pop(); // the empty part after the last @@@
    assert_eq!(calls.len(), 2, "the loop ran {} times", calls.len());
    assert!(
        calls[1].contains("task 0 (one)") && calls[1].contains("task 1 (two)"),
        "the fault does not name the chain: {}",
        calls[1]
    );
    assert!(
        calls[1].contains("empty bodies"),
        "the repair guidance is missing: {}",
        calls[1]
    );
}

/// The chained plan every time: the loop keeps the candidate and, when the
/// tries run out, accepts it with one warning line on stderr — the plan
/// written is the chained plan. The same temp repo then runs the real
/// binary, which ends the same way.
#[test]
fn the_plan_that_never_improves_is_accepted_with_the_warning() {
    let t = Temp::new("chained");
    cmd(t.args("fake:plan-chained")).unwrap();
    let prompts = std::fs::read_to_string(t.root.join(".fake-prompts")).unwrap();
    let mut calls: Vec<&str> = prompts.split("\n@@@\n").collect();
    calls.pop(); // the empty part after the last @@@
    assert_eq!(calls.len(), 4, "the loop ran {} times", calls.len());
    let text = std::fs::read_to_string(t.root.join("plan.json")).unwrap();
    let plan = dsh_pair::plan::Plan::parse(&text).unwrap();
    assert_eq!(plan.goal, "ship");
    assert_eq!(plan.tasks.len(), 2);
    assert_eq!(plan.tasks[1].needs, vec![0]);
    // The real binary in the same temp repo: exit success, the one warning
    // line on stderr, and the plan it writes parses.
    let out = std::process::Command::new(bin())
        .args([
            "plan",
            "--repo",
            t.root.to_str().unwrap(),
            "--home",
            t.root.join("home").to_str().unwrap(),
            "--agent-bin",
            fake().to_str().unwrap(),
            "--url",
            "fake:plan-chained",
            "--out",
            t.arg("plan.json").as_str(),
            "ship it",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "plan failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stderr.trim(),
        "dsh-pair: the plan leaves one agent waiting, accepted anyway at best 1.00x",
        "the one warning line is missing or there is more: {stderr}"
    );
    let text = std::fs::read_to_string(t.root.join("plan.json")).unwrap();
    dsh_pair::plan::Plan::parse(&text).unwrap();
}

/// Every option of plan is optional; an option without its value is the
/// usage, and the GOAL is still required.
#[test]
fn an_option_without_its_value_is_the_usage() {
    let t = Temp::new("usage");
    let mut args = t.args("fake:plan");
    let at = args.iter().position(|a| a == "--out").unwrap();
    args.drain(at..at + 2);
    args.push("--out".into());
    let err = cmd(args).unwrap_err();
    assert_eq!(
        err,
        "usage: dsh-pair plan [--repo DIR] [--home DIR] [--agent-bin FILE] [--url URL] [--out FILE] \"GOAL\""
    );
}

/// The arguments of plan: the positional is the one word that is not an
/// option or its value — none is the usage, two is an Err naming the
/// second; a word that starts with "--" and is not a known option is an
/// Err naming it with the usage; an option without its value is the usage;
/// and options may come after the positional.
#[test]
fn the_arguments_are_the_one_parser() {
    let t = Temp::new("args");
    let usage = "usage: dsh-pair plan [--repo DIR] [--home DIR] [--agent-bin FILE] [--url URL] [--out FILE] \"GOAL\"";
    // No positional: the usage.
    let mut args = t.args("fake:plan");
    args.pop();
    assert_eq!(cmd(args).unwrap_err(), usage);
    // Two positionals: an Err naming the second, with the usage.
    let mut args = t.args("fake:plan");
    args.push("ship it two".into());
    let err = cmd(args).unwrap_err();
    assert!(err.contains("ship it two"), "the second is not named: {err}");
    assert!(err.contains("usage: dsh-pair plan"), "the usage is missing: {err}");
    // An unknown option: an Err naming it, with the usage.
    let mut args = t.args("fake:plan");
    args.push("--bogus".into());
    let err = cmd(args).unwrap_err();
    assert!(err.contains("--bogus"), "the option is not named: {err}");
    assert!(err.contains("usage: dsh-pair plan"), "the usage is missing: {err}");
    // An option without its value: the usage.
    let mut args = t.args("fake:plan");
    args.truncate(args.len() - 1);
    args.push("--out".into());
    assert_eq!(cmd(args).unwrap_err(), usage);
    // Options after the positional: the plan is written.
    let mut args = t.args("fake:plan");
    args.pop(); // the positional, moved to the front
    args.insert(0, "ship it".to_string());
    cmd(args).unwrap();
    let text = std::fs::read_to_string(t.root.join("plan.json")).unwrap();
    dsh_pair::plan::Plan::parse(&text).unwrap();
}