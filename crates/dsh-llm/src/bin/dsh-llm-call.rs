//! Minimal live client for dsh-llm: POST one recorded dsh request to Basalt
//! and parse the streamed reply with the incremental StreamParser.
//!
//! Piece 6, step 3; the HTTP client moved into the `dsh_llm::client` module
//! in piece 8, step 8, so the agent crate drives the same code. The binary
//! keeps its behavior: it prints the status line, the first-body-byte and
//! total milliseconds, the body size and the parsed turn.

use dsh_llm::client;

const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8094/v1";

fn main() {
    if let Err(e) = run() {
        eprintln!("dsh-llm-call: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let (request_file, base_url) = parse_args()?;
    let body = std::fs::read(&request_file).map_err(|e| format!("reading {request_file}: {e}"))?;

    let (turn, stats) = match client::call(&body, &base_url) {
        Ok(ok) => ok,
        Err(failure) => {
            if !failure.status_line.is_empty() {
                // A non-200 answer: show the status line and the first 2000
                // bytes of the body, then fail.
                println!("status: {}", failure.status_line);
                println!("{}", failure.excerpt);
            }
            return Err(failure.message);
        }
    };

    println!("status: {}", stats.status_line);
    match stats.first_body_ms {
        Some(ms) => println!("first-body-byte-ms: {ms:.1}"),
        None => println!("first-body-byte-ms: (never)"),
    }
    println!("total-ms: {:.1}", stats.total_ms);
    println!("body-bytes: {}", stats.body_bytes);
    println!(
        "{}",
        serde_json::to_string_pretty(&turn.turn_to_json())
            .map_err(|e| format!("rendering turn: {e}"))?
    );
    Ok(())
}

fn parse_args() -> Result<(String, String), String> {
    let mut args = std::env::args().skip(1);
    let mut request_file: Option<String> = None;
    let mut base_url = DEFAULT_BASE_URL.to_string();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--request" | "--base-url" => {
                let Some(value) = args.next() else {
                    return Err(format!("{arg} needs a value"));
                };
                if arg == "--request" {
                    request_file = Some(value);
                } else {
                    base_url = value;
                }
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let request_file = request_file.ok_or("--request FILE is required".to_string())?;
    Ok((request_file, base_url))
}
