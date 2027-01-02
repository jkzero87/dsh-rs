//! The sink: one terminal line and one JSON line per event, the home made
//! when it is missing, and the one warning when a line cannot be written.
//! The terminal and the stderr are captured by re-executing the test in a
//! child process, so the parent can read them.

use dsh_pair::events::sink;
use dsh_pair::pair::{Event, What};
use dsh_pair::Agent;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

/// The env var that marks the child of a re-exec.
const CHILD: &str = "DSH_PAIR_EVENTS_CHILD";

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
            "dsh-pair-events-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Temp { root }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Runs this test in a child process and returns its captured output.
fn child(name: &str) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap_or_else(|e| panic!("cannot run the child: {e}"))
}

/// The events of the sink test: A writes one, B reviews two, the line of B
/// joins.
fn events() -> Vec<Event> {
    vec![
        Event { agent: Agent::A, what: What::Write, started: true, early: false, id: 0, title: "one".into(), joined: Vec::new() },
        Event { agent: Agent::A, what: What::Write, started: false, early: false, id: 0, title: "one".into(), joined: Vec::new() },
        Event { agent: Agent::B, what: What::Review, started: true, early: false, id: 1, title: "two".into(), joined: Vec::new() },
        Event { agent: Agent::B, what: What::Join, started: false, early: false, id: 1, title: "two".into(), joined: Vec::new() },
    ]
}

/// One terminal line per event with the minute, the agent, the step, the
/// start or the end and the title, and one JSON line per event in
/// home/events.jsonl with the same fields. The sink makes the home folder
/// when it is missing.
#[test]
fn one_line_per_event_on_the_terminal_and_in_the_file() {
    if std::env::var_os(CHILD).is_none() {
        let out = child("one_line_per_event_on_the_terminal_and_in_the_file");
        assert!(
            out.status.success(),
            "the child failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        // The harness prints its own lines too: keep only the event lines.
        let lines: Vec<&str> = stdout
            .lines()
            .filter(|line| matches!(line.split(' ').nth(1), Some("A") | Some("B")))
            .collect();
        assert_eq!(lines.len(), 4, "the terminal lines in {stdout}");
        let expected = [
            ("A", "write", "start", "one"),
            ("A", "write", "end", "one"),
            ("B", "review", "start", "two"),
            ("B", "join", "end", "two"),
        ];
        for (line, want) in lines.iter().zip(expected) {
            let mut parts = line.split(' ');
            let minute = parts.next().unwrap().parse::<f64>().unwrap();
            assert!(minute >= 0.0);
            assert_eq!(parts.next(), Some(want.0));
            assert_eq!(parts.next(), Some(want.1));
            assert_eq!(parts.next(), Some(want.2));
            assert_eq!(parts.next(), Some(want.3));
            assert_eq!(parts.next(), None);
        }
        return;
    }
    // The child: a home that does not exist yet, nested two levels deep.
    let t = Temp::new("main");
    let home = t.root.join("deep").join("home");
    let sink = sink(&home, Instant::now());
    for event in events() {
        sink(&event);
    }
    let text = std::fs::read_to_string(home.join("events.jsonl")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4);
    let expected = [
        ("A", "write", true, 0, "one"),
        ("A", "write", false, 0, "one"),
        ("B", "review", true, 1, "two"),
        ("B", "join", false, 1, "two"),
    ];
    for (line, want) in lines.iter().zip(expected) {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["agent"], serde_json::json!(want.0));
        assert_eq!(value["step"], serde_json::json!(want.1));
        assert_eq!(value["started"], serde_json::json!(want.2));
        assert_eq!(value["id"], serde_json::json!(want.3));
        assert_eq!(value["title"], serde_json::json!(want.4));
        assert!(value["minute"].as_f64().unwrap() >= 0.0);
    }
}

/// A line that cannot be written to the file is one warning on stderr, the
/// first time only, and the run goes on.
#[test]
fn the_warning_comes_once_and_the_run_goes_on() {
    if std::env::var_os(CHILD).is_none() {
        let out = child("the_warning_comes_once_and_the_run_goes_on");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stderr.matches("dsh-pair: cannot write").count(),
            1,
            "the warnings in {stderr}"
        );
        assert!(out.status.success(), "the child failed: {stderr}");
        return;
    }
    // The child: home is a plain file, so no event line can be written and
    // the three events must still go through.
    let t = Temp::new("warn");
    std::fs::write(t.root.join("blocker"), "x").unwrap();
    let blocker = t.root.join("blocker");
    let sink = sink(&blocker, Instant::now());
    for _ in 0..3 {
        sink(&Event {
            agent: Agent::A,
            what: What::Write,
            started: true,
            early: false,
            id: 0,
            title: "one".into(),
            joined: Vec::new(),
        });
    }
}