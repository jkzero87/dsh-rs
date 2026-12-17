//! dsh-rs Linux subprocess runner (piece 4b): the IO flow around the pure
//! logic in error.rs / protocol.rs / exec.rs. Observable contract:
//! docs/runner-contract.md; oracle: scratch/runner4b/oracle.json.
//! Mirrors deepseek-harness packages/subprocess/subprocess-local (bin.ts,
//! spawn-runner.ts, runner-launch.ts, runner-protocol.ts, linux-execve.ts).
//! Linux-only: the "windows" selector is an ordinary locator here, so it is
//! invalid and produces the same observable outcome (127, no file) as the JS
//! standalone path (no IPC transport).

mod error;
mod exec;
mod io;
mod protocol;

#[cfg(test)]
mod tests;

use std::ffi::OsStr;

use serde_json::Value;

use crate::error::StartupError;
use crate::io::{chdir_and_exec, read_file, unlink_file, write_startup_error};
use crate::protocol::ValidRequest;

const CONTROL_FD: i32 = 7;

fn main() {
    let code = run();
    std::process::exit(code);
}

fn errno() -> i32 {
    unsafe { *libc::__errno_location() }
}

fn run() -> i32 {
    // bin.ts: consumeRunnerSelection reads and removes DSH_SUBPROCESS_RUNNER;
    // no selector -> exit 127, no output, no file (bin.ts:20-25).
    let selection_os = std::env::var_os(protocol::RUNNER_ENV);
    // Safety: single-threaded process startup; no other thread reads env.
    unsafe { std::env::remove_var(protocol::RUNNER_ENV) };
    let Some(selection_os) = selection_os else { return 127 };
    // Node decodes env values lossily as UTF-8; mirror that.
    let selection = os_to_lossy(&selection_os);

    // runSpawnRunner -> parseRunnerTargetArgv over process.argv.slice(2).
    let args: Vec<String> =
        std::env::args_os().skip(1).map(|a| os_to_lossy(&a)).collect();
    let target_argv = match protocol::parse_runner_target_argv(&args) {
        Some(t) => t,
        None => {
            // reportSpawnRunnerFailure(selection, delimiter error): writes
            // only through a valid locator (oracle case missing-delimiter).
            report_startup_failure(
                &selection,
                StartupError::plain(protocol::DELIMITER_MESSAGE),
            );
            return 127;
        }
    };
    run_linux(&selection, &target_argv)
}

fn os_to_lossy(s: &OsStr) -> String {
    s.to_string_lossy().into_owned()
}

fn run_linux(selection: &str, target_argv: &[String]) -> i32 {
    // runLinux: derive sibling paths from the locator. An invalid locator
    // throws here and again inside reportSpawnRunnerFailure, where it is
    // swallowed: no file, exit 127 (oracle case bad-locator).
    let files = match protocol::linux_launch_files_from_locator(selection) {
        Ok(f) => f,
        Err(()) => {
            report_startup_failure(selection, protocol::locator_error());
            return 127;
        }
    };
    // consume: read -> unlink -> parse -> validate; any failure publishes a
    // startup error and exits 127 (spawn-runner.ts:183-190).
    let request = match consume_request(&files.request_path) {
        Ok(r) => r,
        Err(e) => return publish_and_exit(selection, &files, e),
    };
    // chdir + exec; failures reshape through asSpawnError (:191-201).
    match chdir_and_exec(&request, target_argv) {
        Ok(()) => 0, // unreachable: execve replaces the process image
        Err(failure) => {
            let startup = StartupError::spawn(&target_argv[0], failure.code);
            publish_and_exit(selection, &files, startup)
        }
    }
}

fn publish_and_exit(selection: &str, files: &protocol::LaunchFiles, startup: StartupError) -> i32 {
    if write_startup_error(&files.startup_error_path, &startup.to_json()).is_err() {
        // JS lets a failed write propagate to reportSpawnRunnerFailure, which
        // retries once through the locator and swallows the outcome.
        report_startup_failure(selection, startup);
    }
    127
}

fn report_startup_failure(selection: &str, startup: StartupError) {
    if let Ok(files) = protocol::linux_launch_files_from_locator(selection) {
        let _ = write_startup_error(&files.startup_error_path, &startup.to_json());
    }
}

fn consume_request(path: &str) -> Result<ValidRequest, StartupError> {
    let text = match read_file(path) {
        Ok(t) => t,
        Err(e) => return Err(StartupError::fs(e, "open", Some(path))),
    };
    // One-shot: unlink before parsing (runner-protocol.ts:141-142).
    if let Err(e) = unlink_file(path) {
        return Err(StartupError::fs(e, "unlink", Some(path)));
    }
    let value: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            return Err(StartupError::syntax(&protocol::syntax_error_message(&text, &e)))
        }
    };
    protocol::validate_request(&value)
        .map_err(|()| StartupError::plain(protocol::INVALID_REQUEST_MESSAGE))
}
