//! The program against the fake agent, never a model: the usage with no
//! argument and with an unknown subcommand, -h and --help with the usage and
//! exit 0, `run` missing --repo with a dsh-pair error, and one test that
//! runs the real binary from start to end: `plan` writes a plan and `run`
//! takes that same file and joins it.

use dsh_pair::plan::Plan;
use std::path::PathBuf;
use std::process::Command;

/// The real binary of the tests.
fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dsh-pair"))
}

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

/// No arguments prints the usage on stderr and exits 1.
#[test]
fn no_arguments_print_the_usage_and_exit_1() {
    let out = Command::new(bin()).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("usage: dsh-pair plan"), "{stderr}");
    assert!(stderr.contains("dsh-pair run --repo DIR --home DIR"), "{stderr}");
}

/// An unknown subcommand exits 1 with the usage.
#[test]
fn an_unknown_subcommand_exits_1() {
    let out = Command::new(bin()).arg("bogus").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: dsh-pair"));
}

/// -h and --help print the usage and exit 0.
#[test]
fn help_prints_the_usage_and_exits_0() {
    for flag in ["-h", "--help"] {
        let out = Command::new(bin()).arg(flag).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{flag} did not exit 0");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("usage: dsh-pair plan"), "{flag}: {stdout}");
        assert!(stdout.contains("dsh-pair run --repo DIR --home DIR"), "{flag}: {stdout}");
    }
}

/// `run` missing --repo exits 1 with a dsh-pair error.
#[test]
fn run_missing_repo_exits_1() {
    let out = Command::new(bin())
        .args(["run", "--home", "/tmp/none", "--agent-bin", "/bin/true"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("dsh-pair: "), "{stderr}");
}

/// The real binary from start to end with the fake agent: `plan` writes a
/// plan, and `run` takes that same file and joins it: the main repo ends
/// with the two agent commits.
#[test]
fn plan_then_run_from_start_to_end() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("dsh-pair-cli-{}-{nanos}", std::process::id()));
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

    // plan: the fake:plan agent answers with the plan in JSON.
    let plan_file = root.join("plan.json");
    let out = Command::new(bin())
        .args([
            "plan",
            "--repo", main.to_str().unwrap(),
            "--agent-bin", fake().to_str().unwrap(),
            "--url", "fake:plan",
            "--out", plan_file.to_str().unwrap(),
            "ship the thing",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "plan failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(&plan_file).unwrap();
    let plan = Plan::parse(&text).unwrap_or_else(|faults| panic!("the plan has faults: {faults:?}"));
    assert_eq!(plan.tasks.len(), 2, "the plan is not the one of the fake");

    // run: the same file, and the two agents write their own files.
    let out = Command::new(bin())
        .args([
            "run",
            "--repo", main.to_str().unwrap(),
            "--home", root.join("home").to_str().unwrap(),
            "--agent-bin", fake().to_str().unwrap(),
            "--url-a", "fake:write",
            "--url-b", "fake:write",
            plan_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let count: usize = git(&main, &["rev-list", "--count", "HEAD"]).trim().parse().unwrap();
    assert_eq!(count, 3, "the two agent commits are missing");
    let files = git(&main, &["ls-tree", "--name-only", "HEAD"]);
    assert!(files.contains("a.txt"), "a.txt is missing from main");
    assert!(files.contains("b.txt"), "b.txt is missing from main");
    let _ = std::fs::remove_dir_all(&root);
}