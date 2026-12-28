//! The step against the fake agent, never a model: the text of exit 0, the
//! exit code and stderr of a failure, the limit kill with the whole group,
//! and the group kill after an exit that leaves a process behind.

use dsh_pair::step::agent_step;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The fake agent of the tests.
fn fake() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_agent.sh"))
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
            "dsh-pair-step-{name}-{}-{nanos}",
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

/// The step of exit 0 returns its stdout text.
#[test]
fn ok_text_on_exit_0() {
    let t = Temp::new("ok");
    let text = agent_step(&fake(), &t.root, "fake:other", "do the thing", None).unwrap();
    assert_eq!(text, "do the thing\n");
}

/// A non-zero exit is an Err carrying the exit code and the stderr: the
/// "fail" fake writes "boom" on stderr and exits 3.
#[test]
fn err_carries_the_exit_code_and_stderr() {
    let t = Temp::new("fail");
    let err = agent_step(&fake(), &t.root, "fake:fail", "do the thing", None).unwrap_err();
    assert!(err.contains('3'), "the exit code is missing: {err}");
    assert!(err.contains("boom"), "the stderr is missing: {err}");
}

/// The limit kills the whole group: the step returns the limit message, and
/// the background child the fake left behind is dead too — its marker file
/// never appears.
#[test]
fn the_limit_kills_the_whole_group() {
    let t = Temp::new("slow");
    let start = Instant::now();
    let err = agent_step(&fake(), &t.root, "fake:slow", "do the thing", Some(Duration::from_millis(300)))
        .unwrap_err();
    // The return comes right after the group kill: the kill precedes the
    // wait for the readers, so the background child holding the pipes does
    // not delay it past its own 2 s sleep.
    assert!(start.elapsed() < Duration::from_millis(1500));
    assert_eq!(err, "the step passed its limit");
    // The group kill must return before the background child can write its
    // marker: wait past the 2 s it sleeps, then the marker must be absent.
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        !t.root.join("SLOW_DONE").exists(),
        "the background child survived the group kill"
    );
}

/// An agent that exits by itself but leaves a process behind that holds the
/// pipes: the group kill after the exit takes it, so the step returns its
/// text right away, well under the 30 s the background process sleeps.
#[test]
fn an_exit_leaves_no_process_holding_the_pipes() {
    let t = Temp::new("leaves");
    let start = Instant::now();
    let text = agent_step(&fake(), &t.root, "fake:leaves", "do the thing", None).unwrap();
    assert_eq!(text, "done\n");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "the step waited for the background process: {:?}",
        start.elapsed()
    );
}