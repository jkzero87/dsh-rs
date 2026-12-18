//! `dsh-exec` — run one command in dsh's sandbox and print the outcome as one
//! JSON object. Usage:
//!
//! `dsh-exec --cwd DIR [--root DIR]... [--timeout-ms N] [--print-argv] -- COMMAND`
//!
//! The target environment is the scrubbed parent environment plus dsh's
//! terminal overrides. With `--print-argv` the argv is printed as a JSON array
//! and nothing runs.

use dsh_exec::{build_argv, run, target_env, unit_name, ExecSpec};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const DEFAULT_TIMEOUT_MS: u64 = 30_000;

fn main() -> ExitCode {
    match main_inner() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("dsh-exec: {message}");
            ExitCode::from(2)
        }
    }
}

fn main_inner() -> Result<ExitCode, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cwd: Option<PathBuf> = None;
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut timeout_ms = DEFAULT_TIMEOUT_MS;
    let mut print_argv = false;
    let mut command: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--cwd" => cwd = Some(PathBuf::from(next_value(&args, &mut index, "--cwd")?)),
            "--root" => roots.push(PathBuf::from(next_value(&args, &mut index, "--root")?)),
            "--timeout-ms" => {
                let raw = next_value(&args, &mut index, "--timeout-ms")?;
                timeout_ms = raw
                    .parse::<u64>()
                    .map_err(|_| format!("--timeout-ms expects a number of milliseconds, got {raw:?}"))?;
            }
            "--print-argv" => print_argv = true,
            "--" => {
                command = Some(args[index + 1..].join(" "));
                break;
            }
            other => {
                return Err(format!(
                    "unknown argument {other:?} (usage: dsh-exec --cwd DIR [--root DIR]... [--timeout-ms N] [--print-argv] -- COMMAND)"
                ))
            }
        }
        index += 1;
    }
    let command = command.ok_or("missing COMMAND after --")?;
    let cwd = cwd.ok_or("missing --cwd DIR")?;
    let spec = ExecSpec {
        command,
        cwd,
        writable_roots: roots,
        env: target_env(std::env::vars()),
        timeout: Duration::from_millis(timeout_ms),
        confined: true,
    };
    if print_argv {
        let argv = build_argv(&spec, &unit_name()?);
        println!("{}", serde_json::json!(argv));
        return Ok(ExitCode::SUCCESS);
    }
    match run(&spec) {
        Ok(result) => {
            println!(
                "{}",
                serde_json::json!({
                    "exit_code": result.exit_code,
                    "signal": result.signal,
                    "stdout": result.stdout.text,
                    "stderr": result.stderr.text,
                    "timed_out": result.timed_out,
                })
            );
            Ok(ExitCode::SUCCESS)
        }
        Err(message) => {
            println!("{}", serde_json::json!({ "error": message }));
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Take the value that follows an option, advancing the index past it.
fn next_value(args: &[String], index: &mut usize, option: &str) -> Result<String, String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{option} expects a value"))
}
