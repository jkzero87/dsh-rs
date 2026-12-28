//! The report subcommand against the real binary, on hand-made homes:
//! complete events give the task, agent, total and speed lines; an unclosed
//! last step counts to the last minute and carries a `*`; a broken final
//! line is skipped while a broken middle line is an Err naming it; a
//! missing --home and an extra word print the usage; and a missing events
//! file is an Err with its path.

use std::path::PathBuf;
use std::process::Command;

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
            "dsh-pair-report-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Temp { root }
    }

    /// Writes one line per event to events.jsonl in the home and carries
    /// the home as an argument string.
    fn events(&self, lines: &[&str]) -> String {
        let mut text = String::new();
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        std::fs::write(self.root.join("events.jsonl"), text).unwrap();
        self.root.display().to_string()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Runs `report --home home` and carries its output.
fn report(home: &str) -> std::process::Output {
    Command::new(bin())
        .args(["report", "--home", home])
        .output()
        .unwrap()
}

/// Runs `report` with the arguments and carries its output.
fn report_with(args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(bin());
    cmd.arg("report").args(args);
    cmd.output().unwrap()
}

/// Complete events: one line per task id in ascending order with the title,
/// the agent of its write event and the minutes of the four steps; then the
/// working and waiting minutes of A and B; then the total and the speed.
#[test]
fn complete_events_give_the_task_agent_total_and_speed_lines() {
    let t = Temp::new("complete");
    // A writes task 0 in 10 and B joins it in 1.5; B writes task 1 in 4 and
    // A joins it in 1.5; B reviews task 0 in 3.
    let home = t.events(&[
        r#"{"minute": 0.0, "agent": "A", "step": "write", "started": true, "id": 0, "title": "one"}"#,
        r#"{"minute": 2.0, "agent": "B", "step": "write", "started": true, "id": 1, "title": "two"}"#,
        r#"{"minute": 6.0, "agent": "B", "step": "write", "started": false, "id": 1, "title": "two"}"#,
        r#"{"minute": 10.0, "agent": "A", "step": "write", "started": false, "id": 0, "title": "one"}"#,
        r#"{"minute": 10.0, "agent": "B", "step": "review", "started": true, "id": 0, "title": "one"}"#,
        r#"{"minute": 13.0, "agent": "B", "step": "review", "started": false, "id": 0, "title": "one"}"#,
        r#"{"minute": 13.0, "agent": "B", "step": "join", "started": true, "id": 0, "title": "one"}"#,
        r#"{"minute": 14.5, "agent": "B", "step": "join", "started": false, "id": 0, "title": "one"}"#,
        r#"{"minute": 14.5, "agent": "A", "step": "join", "started": true, "id": 1, "title": "two"}"#,
        r#"{"minute": 16.0, "agent": "A", "step": "join", "started": false, "id": 1, "title": "two"}"#,
    ]);
    let out = report(&home);
    assert!(
        out.status.success(),
        "the report failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(
        lines,
        [
            // The join minutes belong to the id the join event carries.
            "one A 10.0 3.0 0.0 1.5",
            "two B 4.0 0.0 0.0 1.5",
            // A works 10.0 + 1.5, B works 4.0 + 3.0 + 1.5; the waiting is
            // the total minus the working.
            "A working 11.5 waiting 4.5",
            "B working 8.5 waiting 7.5",
            // The total is the greatest minute; the serial minutes are 20.
            "total 16.0",
            "speed 1.25x",
        ],
        "the report in {stdout}"
    );
}

/// An unclosed last step counts to the greatest minute in the file and
/// carries a `*` after its minutes; a task with no write event carries `-`.
#[test]
fn an_unclosed_last_step_counts_to_the_last_minute_with_a_star() {
    let t = Temp::new("running");
    let home = t.events(&[
        r#"{"minute": 0.0, "agent": "A", "step": "write", "started": true, "id": 0, "title": "one"}"#,
        r#"{"minute": 1.0, "agent": "B", "step": "review", "started": true, "id": 1, "title": "two"}"#,
        r#"{"minute": 4.0, "agent": "A", "step": "write", "started": false, "id": 0, "title": "one"}"#,
    ]);
    let out = report(&home);
    assert!(
        out.status.success(),
        "the report failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(
        lines,
        [
            // The review of task 1 has no end: it counts from minute 1.0 to
            // the greatest minute, 4.0, and carries the `*`.
            "one A 4.0 0.0 0.0 0.0",
            "two - 0.0 3.0* 0.0 0.0",
            "A working 4.0 waiting 0.0",
            "B working 3.0 waiting 1.0",
            "total 4.0",
            "speed 1.75x",
        ],
        "the report in {stdout}"
    );
}

/// A broken final line is skipped, because the file may be read while it is
/// written; a broken middle line is an Err naming the line number.
#[test]
fn a_broken_final_line_is_skipped_and_a_broken_middle_line_is_an_err() {
    let t = Temp::new("broken");
    let start = r#"{"minute": 1.0, "agent": "A", "step": "write", "started": true, "id": 0, "title": "one"}"#;
    let end = r#"{"minute": 4.0, "agent": "A", "step": "write", "started": false, "id": 0, "title": "one"}"#;
    // A broken final line: the report goes as if it were not there.
    let home = t.events(&[start, end, r#"{"minute": 5.0, "agent": "A"#]);
    let out = report(&home);
    assert!(
        out.status.success(),
        "the report failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("one A 3.0 0.0 0.0 0.0"), "{stdout}");
    assert!(stdout.contains("total 4.0"), "{stdout}");
    assert!(stdout.contains("speed 0.75x"), "{stdout}");
    // A broken middle line: an Err naming the line number.
    let home = t.events(&[start, "not json at all", end]);
    let out = report(&home);
    assert!(!out.status.success(), "the broken line passed: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("dsh-pair: "), "{stderr}");
    assert!(stderr.contains("line 2"), "{stderr}");
}

/// A missing --home and an extra word print the usage error; so does an
/// unknown option and a missing value.
#[test]
fn a_missing_home_and_an_extra_word_print_the_usage_error() {
    let usage = "usage: dsh-pair report --home DIR";
    // No --home at all.
    let out = report_with(&[]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(usage), "{stderr}");
    // --home with no value.
    let out = report_with(&["--home"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(usage), "{stderr}");
    // An extra word: named, with the usage.
    let out = report_with(&["extra"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("extra"), "{stderr}");
    assert!(stderr.contains(usage), "{stderr}");
    // An unknown option: named, with the usage.
    let out = report_with(&["--bogus"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--bogus"), "{stderr}");
    assert!(stderr.contains(usage), "{stderr}");
    // The last --home wins.
    let t = Temp::new("last-home");
    let empty = t.root.join("first");
    std::fs::create_dir_all(&empty).unwrap();
    let home = t.events(&[]);
    let out = report_with(&["--home", &empty.display().to_string(), "--home", &home]);
    assert!(
        out.status.success(),
        "the last --home did not win: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A missing events file is an Err carrying the path and the IO error.
#[test]
fn a_missing_events_file_is_an_err() {
    let t = Temp::new("missing");
    let out = report(&t.root.display().to_string());
    assert!(!out.status.success(), "the missing file passed: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("dsh-pair: "), "{stderr}");
    assert!(stderr.contains("events.jsonl"), "{stderr}");
    assert!(stderr.contains("No such file or directory"), "{stderr}");
}