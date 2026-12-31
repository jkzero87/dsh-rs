//! The program against the fake agent, never a model: the usage with no
//! argument and with an unknown subcommand, -h and --help with the usage and
//! exit 0, `run` with closed engine ports exits 1 with a dsh-pair error, and
//! one test that runs the real binary from start to end: `plan` writes a
//! plan and `run` takes that same file and joins it.

use dsh_pair::plan::Plan;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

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

/// True when the process `pid` is an agent of a step: its command line has
/// a "--cwd" argument and one that holds `marker`. The dsh-pair process
/// itself has no --cwd, so it never matches.
fn is_agent(pid: u32, marker: &str) -> bool {
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let args: Vec<String> = cmdline
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .filter_map(|b| String::from_utf8(b.to_vec()).ok())
        .collect();
    args.iter().any(|a| a == "--cwd") && args.iter().any(|a| a.contains(marker))
}

/// The pid of the first agent process whose command line holds `marker`.
fn find_agent(marker: &str) -> Option<u32> {
    std::fs::read_dir("/proc")
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|s| s.parse::<u32>().ok())
        .find(|pid| is_agent(*pid, marker))
}

/// True while the process `pid` still runs as setpriv: the command line
/// holds "--pdeathsig" and the death signal is not yet in place. A pid
/// whose cmdline cannot be read counts as not yet started.
fn is_setpriv(pid: u32) -> bool {
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return true;
    };
    cmdline.split(|b| *b == 0).any(|a| a == b"--pdeathsig")
}

/// When dsh-pair dies, its agents die too: the agent is started through
/// `setpriv --pdeathsig KILL`, so a SIGKILL of dsh-pair takes the agent
/// within 2 s. The child the fake itself leaves behind is outside this test.
#[test]
fn the_agent_dies_when_dsh_pair_is_killed() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("dsh-pair-kill-{}-{nanos}", std::process::id()));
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
    let plan_file = root.join("plan.json");
    std::fs::write(
        &plan_file,
        "{\"goal\": \"ship\", \"tasks\": [\
{\"title\": \"one\", \"request\": \"r\", \"files\": [\"a.txt\"], \"minutes\": 1, \"review\": false}]}",
    )
    .unwrap();

    // The run starts the slow fake: it sleeps 10 s, so dsh-pair can be
    // killed while the agent works.
    let mut dsh = Command::new(bin())
        .args([
            "run",
            "--repo",
            main.to_str().unwrap(),
            "--home",
            root.join("home").to_str().unwrap(),
            "--agent-bin",
            fake().to_str().unwrap(),
            "--url-a",
            "fake:slow",
            "--url-b",
            "fake:slow",
            plan_file.to_str().unwrap(),
        ])
        .spawn()
        .unwrap();

    // Wait for the agent to start; the fake sleeps 10 s, so there is time.
    // Accept it only once setpriv has execed it: while the process still
    // runs setpriv the command line holds "--pdeathsig" and the death
    // signal the SIGKILL below relies on is not yet in place.
    let marker = root.display().to_string();
    let mut agent_pid = None;
    for _ in 0..200 {
        if let Some(pid) = find_agent(&marker) {
            if !is_setpriv(pid) {
                agent_pid = Some(pid);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let agent_pid = agent_pid.expect("the agent never started");

    // SIGKILL of dsh-pair: the agent dies with it, within 2 s.
    dsh.kill().unwrap();
    let _ = dsh.wait();
    let start = Instant::now();
    let gone = loop {
        if find_agent(&marker).is_none() {
            break true;
        }
        if start.elapsed() >= Duration::from_secs(2) {
            break false;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        gone,
        "the agent {} survived the SIGKILL of dsh-pair",
        agent_pid
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// No arguments prints the usage on stderr and exits 1.
#[test]
fn no_arguments_print_the_usage_and_exit_1() {
    let out = Command::new(bin()).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("usage: dsh-pair plan"), "{stderr}");
    assert!(
        stderr.contains("dsh-pair run [--repo DIR] [--home DIR]"),
        "{stderr}"
    );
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
        assert!(
            stdout.contains("dsh-pair run [--repo DIR] [--home DIR]"),
            "{flag}: {stdout}"
        );
    }
}

/// `run` exits 1 with a dsh-pair error when neither engine answers: the
/// fixed closed ports 1 and 2 of 127.0.0.1 that tests/run_cli.rs uses, and
/// a temporary home, so the test never reaches the real ports 8094 and
/// 8095 nor writes in ~/dsh-pair-home. --repo is missing — the default repo
/// is the current folder — but the engine check comes first, so nothing is
/// touched and the home is never made.
#[test]
fn run_with_closed_engine_ports_exits_1() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let home = std::env::temp_dir().join(format!("dsh-pair-noengine-{}-{nanos}", std::process::id()));
    let out = Command::new(bin())
        .args([
            "run",
            "--home",
            home.to_str().unwrap(),
            "--agent-bin",
            "/bin/true",
            "--url-a",
            "http://127.0.0.1:1/v1",
            "--url-b",
            "http://127.0.0.1:2/v1",
        ])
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

    // plan: the fake:plan agent answers with the plan in JSON. The home is
    // the temporary one of the test, never the real ~/dsh-pair-home.
    let plan_file = root.join("plan.json");
    let out = Command::new(bin())
        .args([
            "plan",
            "--repo", main.to_str().unwrap(),
            "--home", root.join("home").to_str().unwrap(),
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