//! The real `read` and `bash` tools. The tests marked `ignore` need the
//! systemd user manager and bwrap: run them with `-- --ignored`.

use dsh_agent::agent_loop::Tools;
use dsh_agent::ToolCall;
use dsh_agent::local_tools::LocalTools;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

/// A fresh directory under target/, unique per test.
fn workspace(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("workspace");
    dir.canonicalize().expect("real path")
}

fn call(tools: &mut LocalTools, name: &str, arguments: Value) -> String {
    tools.call(&ToolCall {
        id: "call".to_string(),
        name: name.to_string(),
        arguments: arguments.to_string(),
    })
}

fn bash(tools: &mut LocalTools, command: &str) -> String {
    call(tools, "bash", json!({ "description": "test", "command": command }))
}

#[test]
fn read_resolves_paths_and_shows_the_real_one() {
    let dir = workspace("read-paths");
    fs::create_dir(dir.join("sub")).expect("sub");
    fs::write(dir.join("a.txt"), "one\ntwo\n").expect("write");
    std::os::unix::fs::symlink(dir.join("a.txt"), dir.join("link.txt")).expect("link");
    let expected = format!(
        "<path>{}/a.txt</path>\n<type>file</type>\n<content>\n1: one\n2: two\n\n(End of file - total 2 lines)\n</content>",
        dir.display()
    );
    let mut tools = LocalTools::new(dir.clone());
    for path in ["a.txt", "link.txt", "sub/../a.txt", &format!("{}/a.txt", dir.display())] {
        assert_eq!(call(&mut tools, "read", json!({ "file_path": path })), expected, "{path}");
    }
    let window = call(&mut tools, "read", json!({ "file_path": "a.txt", "offset": 2, "limit": 1 }));
    assert!(window.contains("\n2: two\n\n(End of file - total 2 lines)"), "{window}");
}

#[test]
fn read_failures_are_text_for_the_model() {
    let dir = workspace("read-failures");
    fs::write(dir.join("binary"), b"a\0b").expect("write");
    fs::write(dir.join("latin1"), b"caf\xe9").expect("write");
    fs::write(dir.join("late-nul"), [vec![b'a'; 8192], vec![0]].concat()).expect("write");
    fs::write(dir.join("bom"), "\u{feff}hi\n").expect("write");
    let at = |name: &str| format!("{}/{name}", dir.display());
    let mut tools = LocalTools::new(dir.clone());
    let mut read = |arguments: Value| call(&mut tools, "read", arguments);
    let failure = |name: &str, why: &str| format!("Error: cannot read \"{}\": {why}", at(name));

    assert_eq!(read(json!({ "file_path": "no" })), failure("no", "not found"));
    assert_eq!(read(json!({ "file_path": "bom/x" })), failure("bom/x", "not found"));
    assert_eq!(read(json!({ "file_path": dir })), format!("Error: cannot read \"{}\": not a regular file", dir.display()));
    assert_eq!(read(json!({ "file_path": "binary" })), failure("binary", "binary file"));
    assert_eq!(read(json!({ "file_path": "latin1" })), failure("latin1", "invalid UTF-8 text"));
    assert!(read(json!({ "file_path": "late-nul" })).contains("total 1 lines"), "only the first 8192 bytes are checked for NUL");
    assert!(read(json!({ "file_path": "bom" })).contains("\n1: hi\n"), "the byte order mark is dropped");
    assert_eq!(
        read(json!({ "file_path": "bom", "offset": 9 })),
        format!("Error: offset 9 is out of range for \"{}\" (1 lines)", at("bom"))
    );
    assert_eq!(read(json!({ "file_path": " " })), "Error: invalid arguments: file_path must be a non-empty string");
    assert_eq!(read(json!({})), "Error: invalid arguments: missing required property \"file_path\"");
    for bad in [json!(0), json!(-1), json!(1.5)] {
        assert_eq!(
            read(json!({ "file_path": "bom", "offset": bad })),
            "Error: invalid arguments: offset must be a positive integer"
        );
    }
}

#[test]
fn bad_calls_never_run_anything() {
    let mut tools = LocalTools::new(workspace("bad-calls"));
    assert_eq!(
        call(&mut tools, "bash", json!({ "description": "x", "command": " " })),
        "Error: invalid arguments: invalid command: expected a non-empty string"
    );
    assert_eq!(
        call(&mut tools, "bash", json!({ "description": "", "command": "ls" })),
        "Error: invalid arguments: invalid description: expected a non-empty string"
    );
    assert_eq!(
        call(&mut tools, "bash", json!({ "description": "x", "command": "ls", "timeoutMs": 0 })),
        "Error: invalid arguments: invalid timeoutMs: expected a positive number, got 0"
    );
    for option in ["run_in_background", "sandbox_permissions"] {
        let value = if option == "run_in_background" { json!(true) } else { json!("danger-full-access") };
        let mut arguments = json!({ "description": "x", "command": "ls" });
        arguments[option] = value;
        assert_eq!(
            call(&mut tools, "bash", arguments),
            format!("Error: invalid arguments: {option} is not available in dsh-rs yet")
        );
    }
    assert_eq!(call(&mut tools, "grep", json!({ "pattern": "x" })), "Error: tool \"grep\" is not available in dsh-rs yet");
    let broken = ToolCall { id: "c".to_string(), name: "bash".to_string(), arguments: "{\"command\":".to_string() };
    assert!(tools.call(&broken).starts_with("Error: invalid arguments: "));
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_bash_runs_in_the_workspace() {
    let dir = workspace("live-bash");
    fs::create_dir(dir.join("sub")).expect("sub");
    let mut tools = LocalTools::new(dir.clone());
    assert_eq!(bash(&mut tools, "pwd"), format!("{}\n", dir.display()));
    assert_eq!(bash(&mut tools, "echo out; echo err >&2; exit 3"), "out\n[stderr]\nerr\n[exit code: 3]");
    assert_eq!(bash(&mut tools, "true"), "(no output)");
    let inside = call(&mut tools, "bash", json!({ "description": "x", "command": "pwd", "workdir": "sub" }));
    assert_eq!(inside, format!("{}/sub\n", dir.display()));
    assert_eq!(bash(&mut tools, "echo hi > made.txt"), "(no output)");
    assert_eq!(fs::read_to_string(dir.join("made.txt")).expect("made"), "hi\n");
    let outside = bash(&mut tools, "echo x > /etc/dsh-rs-probe");
    assert!(outside.contains("Read-only file system") && outside.ends_with("[exit code: 1]"), "{outside}");
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_long_output_keeps_the_tail_and_saves_the_rest() {
    let mut tools = LocalTools::new(workspace("live-long"));
    let result = bash(&mut tools, "seq 1 30000");
    let (tail, note) = result.split_once("\n[output truncated; full output: ").expect("truncation note");
    // The tail keeps seq's last newline; the note starts on its own line.
    assert!(tail.len() >= 63_999 && tail.ends_with("29999\n30000\n"), "tail of {} bytes", tail.len());
    let saved = note.strip_suffix(']').expect("note end");
    let first = call(&mut tools, "read", json!({ "file_path": saved, "limit": 2 }));
    assert!(first.contains("\n1: 1\n2: 2\n"), "the model can read the saved start: {first}");
    assert_eq!(fs::read_to_string(saved).expect("saved").lines().count(), 30_000);
    fs::remove_file(saved).expect("clean up");
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_timeout_kills_the_command() {
    let mut tools = LocalTools::new(workspace("live-timeout"));
    let arguments = json!({ "description": "x", "command": "echo start; sleep 30", "timeoutMs": 500 });
    let start = std::time::Instant::now();
    let result = call(&mut tools, "bash", arguments);
    assert!(result.starts_with("start\n[timed out after 500ms]"), "{result}");
    assert!(start.elapsed().as_secs() < 10);
}
