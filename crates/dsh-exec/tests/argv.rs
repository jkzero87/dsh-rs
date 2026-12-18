//! Unit tests for dsh-exec's pure pieces: argv construction and target env.

use dsh_exec::{build_argv, target_env, ExecSpec};
use std::path::PathBuf;
use std::time::Duration;

fn spec(command: &str, roots: &[&str], env: &[(&str, &str)]) -> ExecSpec {
    ExecSpec {
        command: command.to_string(),
        cwd: PathBuf::from("/home/jkzero/dsh-rs"),
        writable_roots: roots.iter().map(|root| PathBuf::from(*root)).collect(),
        env: env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        timeout: Duration::from_secs(5),
        confined: true,
    }
}

#[test]
fn build_argv_matches_the_exact_expected_argv() {
    let spec = spec(
        "echo hi",
        &["/home/jkzero/dsh-rs", "/tmp/work"],
        &[("FOO", "bar"), ("TERM", "dumb")],
    );
    let argv = build_argv(&spec, "dsh-rs-exec-123-456");
    let expected: Vec<String> = vec![
        "systemd-run",
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--expand-environment=no",
        "--unit=dsh-rs-exec-123-456",
        "--",
        "bwrap",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--unshare-pid",
        "--proc",
        "/proc",
        "--die-with-parent",
        "--tmpfs",
        "/tmp",
        "--bind",
        "/home/jkzero/dsh-rs",
        "/home/jkzero/dsh-rs",
        "--bind",
        "/tmp/work",
        "/tmp/work",
        "--chdir",
        "/home/jkzero/dsh-rs",
        "--",
        "bash",
        "-c",
        "echo hi",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(argv, expected);
}

#[test]
fn build_argv_contains_no_env_values() {
    let spec = spec(
        "true",
        &[],
        &[("SECRET_LIKE_VALUE_NAME_X", "v4lu3-zz")],
    );
    let argv = build_argv(&spec, "dsh-rs-exec-123-456");
    assert!(
        !argv.iter().any(|element| element == "v4lu3-zz"),
        "env values must never appear on argv (other processes read /proc/<pid>/cmdline)"
    );
    assert!(
        !argv.iter().any(|element| element == "--setenv"),
        "--setenv must never appear on argv"
    );
}

#[test]
fn target_env_scrubs_drops_and_overrides() {
    let parent = vec![
        ("PATH".to_string(), "/usr/bin".to_string()),
        ("HOME".to_string(), "/home/jkzero".to_string()),
        ("DEEPSEEK_API_KEY".to_string(), "sk-1".to_string()),
        ("auth_token".to_string(), "tok".to_string()),
        ("DSH_SESSION_ID".to_string(), "abc".to_string()),
        ("dsh_lower_case".to_string(), "x".to_string()),
        ("LANG".to_string(), "C".to_string()),
        ("TERM".to_string(), "xterm-256color".to_string()),
    ];
    let env = target_env(parent.into_iter());
    let names: Vec<&str> = env.iter().map(|(name, _)| name.as_str()).collect();
    // Scrub: credential-shaped names and the DSH_ namespace are dropped.
    assert!(!names.contains(&"DEEPSEEK_API_KEY"), "KEY name must be dropped");
    assert!(!names.contains(&"auth_token"), "token name must be dropped");
    assert!(!names.contains(&"DSH_SESSION_ID"), "DSH_ name must be dropped");
    assert!(
        !names.contains(&"dsh_lower_case"),
        "the DSH_ scrub is case-insensitive"
    );
    // Kept.
    assert!(names.contains(&"PATH"), "PATH must survive");
    assert!(names.contains(&"HOME"), "HOME must survive");
    assert!(names.contains(&"LANG"), "locale must survive");
    // Every dsh terminal override with its exact value.
    let map: std::collections::HashMap<&str, &str> =
        env.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    assert_eq!(map.get("NO_COLOR"), Some(&"1"));
    assert_eq!(map.get("TERM"), Some(&"dumb"));
    assert_eq!(map.get("PAGER"), Some(&"cat"));
    assert_eq!(map.get("GIT_PAGER"), Some(&"cat"));
    // Sorted by name.
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "target_env must be sorted by name");
}

#[test]
fn command_with_spaces_quotes_and_home_stays_one_argv_element() {
    let command = "echo \"a b\" $HOME 'c d'";
    let spec = spec(command, &[], &[]);
    let argv = build_argv(&spec, "u");
    let position = argv
        .iter()
        .position(|element| element == "-c")
        .expect("argv must carry bash -c");
    assert_eq!(argv[position + 1], command, "the command is one element");
    assert_eq!(argv.len(), position + 2, "nothing may follow the command");
}

#[test]
fn an_unconfined_spec_keeps_the_scope_and_drops_bwrap() {
    // danger-full-access (piece 8 step 12): the systemd scope, the timeout
    // and the output capture stay; only the bwrap profile is lifted.
    let mut spec = spec("echo hi", &["/tmp/work"], &[("FOO", "bar")]);
    spec.confined = false;
    let argv = build_argv(&spec, "dsh-rs-exec-123-456");
    let scope: Vec<String> = vec![
        "systemd-run".into(),
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        "--collect".into(),
        "--expand-environment=no".into(),
        "--unit=dsh-rs-exec-123-456".into(),
        "--".into(),
    ];
    assert_eq!(argv[..scope.len()], scope[..], "the scope flags stay");
    for forbidden in ["bwrap", "--bind", "--chdir", "--tmpfs", "--ro-bind"] {
        assert!(
            !argv.iter().any(|element| element == forbidden),
            "the confinement must be gone, found {forbidden}"
        );
    }
    let tail: Vec<String> = ["bash", "-c", "echo hi"].iter().map(|s| s.to_string()).collect();
    assert_eq!(argv[argv.len() - 3..], tail[..], "bash -c command closes the argv");
}
