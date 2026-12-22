//! The background command API: spawn returns immediately, output is read
//! from the stream files while the command runs, and kill stops it. These
//! run real commands in the sandbox, exactly like the `bash` tool does; the
//! live tests carry the same `needs systemd-run and bwrap` ignore as
//! `dsh-agent`'s live tool tests, so they run where the sandbox works.

use std::time::{Duration, Instant};

use dsh_exec::{ExecSpec, spawn_background};

fn spec(command: &str) -> ExecSpec {
    ExecSpec {
        command: command.to_string(),
        cwd: std::env::current_dir().expect("cwd"),
        writable_roots: vec![std::env::current_dir().expect("cwd")],
        env: dsh_exec::target_env(std::env::vars()),
        timeout: Duration::from_secs(30),
        confined: true,
    }
}

/// Read a stream until it holds at least `want` bytes or the budget runs
/// out; returns the bytes read from 0.
fn read_until(cmd: &dsh_exec::BackgroundCommand, stderr: bool, want: u64, budget: Duration) -> Vec<u8> {
    let start = Instant::now();
    loop {
        let (out_total, err_total) = cmd.totals();
        let total = if stderr { err_total } else { out_total };
        if total >= want {
            return cmd.read_stream(stderr, 0, total).expect("read");
        }
        if start.elapsed() >= budget {
            return cmd.read_stream(stderr, 0, total).expect("read");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn spawn(command: &str) -> dsh_exec::BackgroundCommand {
    spawn_background(&spec(command)).expect("spawn")
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn a_completed_job_is_read_and_collected() {
    let mut cmd = spawn("echo hello; echo world");
    let status = cmd.wait_timeout(Duration::from_secs(30)).expect("exit");
    assert!(status.success(), "exit status: {status}");
    let stdout = cmd.captured(false);
    assert_eq!(stdout.text, "hello\nworld\n");
    assert!(!stdout.truncated);
    let stderr = cmd.captured(true);
    assert_eq!(stderr.text, "");
    assert!(!stderr.truncated);
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn output_is_readable_while_the_job_runs() {
    let mut cmd = spawn("echo early; sleep 2; echo late");
    // The first line lands well before the command ends.
    let early = read_until(&cmd, false, 6, Duration::from_secs(20));
    assert_eq!(String::from_utf8_lossy(&early), "early\n");
    // While it runs, the job has not exited.
    assert!(cmd.poll().expect("poll").is_none(), "job ended too early");
    let status = cmd.wait_timeout(Duration::from_secs(30)).expect("exit");
    assert!(status.success());
    let full = cmd.captured(false);
    assert_eq!(full.text, "early\nlate\n");
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn the_two_streams_stay_separate() {
    let mut cmd = spawn("echo to-out; echo to-err 1>&2");
    let status = cmd.wait_timeout(Duration::from_secs(30)).expect("exit");
    assert!(status.success());
    assert_eq!(cmd.captured(false).text, "to-out\n");
    assert_eq!(cmd.captured(true).text, "to-err\n");
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn a_failing_job_reports_its_exit_code() {
    let mut cmd = spawn("exit 3");
    let status = cmd.wait_timeout(Duration::from_secs(30)).expect("exit");
    assert_eq!(status.code(), Some(3));
    assert_eq!(cmd.captured(false).text, "");
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn kill_stops_the_job_with_sigterm() {
    let mut cmd = spawn("sleep 60");
    // Give the job a moment to be running.
    std::thread::sleep(Duration::from_millis(300));
    assert!(cmd.poll().expect("poll").is_none(), "job ended too early");
    cmd.kill();
    let status = cmd.wait_timeout(Duration::from_secs(30)).expect("exit after kill");
    assert!(!status.success(), "killed job must not report success");
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(15), "SIGTERM: {status}");
    }
}
