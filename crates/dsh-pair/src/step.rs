//! step — one agent process: one step of the work, killed with its group
//! after every exit, so a process the agent leaves behind never holds the
//! pipes past it.

use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// One agent step: `setpriv --pdeathsig KILL -- bin exec --cwd cwd --effort
/// high --base-url url --max-steps 1000 task`, the task as the last
/// argument, in its own process group. The agent is started through
/// `setpriv` (util-linux) with `--pdeathsig KILL`, so it dies with dsh-pair:
/// a Ctrl+C or a kill of dsh-pair leaves no agent working and holding the
/// model. setpriv execs the agent, so the pid stays the agent's and the
/// group kill keeps working; a missing setpriv is an Err. Ok(text) only when
/// the exit code is 0; text is stdout. Err on a spawn failure; on a non-zero
/// exit, the message carries the exit code and the last 400 characters of
/// stderr; and when `limit` is Some and the step has not finished by then —
/// the whole group is killed with `kill -KILL -- -<pid>` and the message is
/// "the step passed its limit". `limit` None waits with no time bound. The
/// whole group is killed after every exit too, before joining the readers:
/// an agent that exits by itself can leave a process behind that holds the
/// pipes.
pub fn agent_step(
    bin: &Path,
    cwd: &Path,
    url: &str,
    task: &str,
    limit: Option<Duration>,
) -> Result<String, String> {
    let mut child = Command::new("setpriv")
        .arg("--pdeathsig")
        .arg("KILL")
        .arg("--")
        .arg(bin)
        .arg("exec")
        .arg("--cwd")
        .arg(cwd)
        .arg("--effort")
        .arg("high")
        .arg("--base-url")
        .arg(url)
        .arg("--max-steps")
        .arg("1000")
        .arg(task)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| {
            format!(
                "cannot spawn setpriv --pdeathsig KILL -- {}: {e}",
                bin.display()
            )
        })?;
    let pid = child.id();
    // The two pipes are read in their own threads while the process runs, so
    // a long output never blocks it.
    let out = child
        .stdout
        .take()
        .map(reader)
        .expect("stdout was piped above");
    let err = child
        .stderr
        .take()
        .map(reader)
        .expect("stderr was piped above");

    // Wait for the step, with or without the limit.
    let start = Instant::now();
    let mut past_limit = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(e) => return Err(format!("cannot wait for the step: {e}")),
        }
        if let Some(limit) = limit
            && start.elapsed() >= limit
        {
            // The step passed its limit: stop waiting; the group kill below
            // kills it with everything it started.
            past_limit = true;
            break None;
        }
        thread::sleep(Duration::from_millis(5));
    };
    // Kill the whole group with `kill -KILL -- -<pid>`, after every exit and
    // before joining the readers: an agent that exits by itself can leave a
    // process behind that holds the pipes, and the readers end only when
    // every holder is dead. On the limit the kill takes the step itself; on
    // a normal exit the agent is already dead and the kill only takes what
    // it left behind.
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.wait();
    // The readers end when every pipe holder is dead.
    let stdout = out.join().expect("the stdout reader thread died");
    let stderr = err.join().expect("the stderr reader thread died");
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    let stderr = String::from_utf8_lossy(&stderr).into_owned();

    if past_limit {
        return Err("the step passed its limit".to_string());
    }
    let status = status.expect("an exited status, or the limit message returns above");
    match status.code() {
        Some(0) => Ok(stdout),
        Some(code) => Err(format!(
            "the agent exited with code {code}: {}",
            last(&stderr, 400)
        )),
        None => Err(format!(
            "the agent died from signal {}: {}",
            status.signal().unwrap_or(0),
            last(&stderr, 400)
        )),
    }
}

/// Reads one pipe to the end in its own thread.
fn reader<T: Read + Send + 'static>(mut pipe: T) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    })
}

/// The last `n` characters of `text`.
fn last(text: &str, n: usize) -> String {
    let chars = text.chars().count();
    if chars <= n {
        text.to_string()
    } else {
        text.chars().skip(chars - n).collect()
    }
}