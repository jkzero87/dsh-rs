//! The C entry point: reads the requests the environment names, drives `generate` on slot 0 for every name and
//! writes one comparison line per name. The release profile panics on abort, so nothing here unwraps, expects or
//! indexes unchecked on data that comes from files or from C++: every step returns its error text and `e5_main`
//! puts it on stderr and returns 1.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;

use crate::api::{generate, Engine, E5Api};

/// The C entry point of native/e5/e5_api.h: 0 when ok; on an error its text goes to stderr and the return is 1.
/// Reads E5_REQUESTS (jsonl: name, input, output), E5_NAMES (comma separated) and E5_OUT.
///
/// # Safety
/// `api` must point at a live E5Api the caller owns, and the api's calls and ctx must stay valid for the call.
#[no_mangle]
pub unsafe extern "C" fn e5_main(api: *const E5Api) -> i32 {
    match run(api) {
        Ok(()) => 0,
        Err(text) => {
            eprintln!("{text}");
            1
        }
    }
}

/// One request of E5_REQUESTS.
struct Request {
    input: Vec<i32>,
    output: Vec<i32>,
}

fn env_or_err(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("e5_main: {name} is not set"))
}

fn run(api: *const E5Api) -> Result<(), String> {
    if api.is_null() {
        return Err("e5_main: null api".to_string());
    }
    // SAFETY: the caller (Basalt's run_session) owns the E5Api for this call and keeps its ctx alive; the struct
    // is only copied here, the calls happen through the Engine over the same pointers.
    let engine = Engine::new(unsafe { *api });
    if engine.n_sessions() < 1 {
        return Err(format!("e5_main: the engine holds {} sessions", engine.n_sessions()));
    }

    let requests_path = env_or_err("E5_REQUESTS")?;
    let names_raw = env_or_err("E5_NAMES")?;
    let out_path = env_or_err("E5_OUT")?;

    let requests = read_requests(&requests_path)?;
    let names = split_names(&names_raw);
    if names.is_empty() {
        return Err("e5_main: E5_NAMES names no request".to_string());
    }

    let mut out = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&out_path)
        .map_err(|e| format!("e5_main: cannot open {out_path}: {e}"))?;

    // Once before the first request, as Basalt prepares the session once: generate no longer prepares.
    engine.prepare(0)?;

    // Every name of E5_NAMES runs on slot 0, one after another; each starts at pos 0.
    for name in &names {
        let request = requests.get(name).ok_or_else(|| {
            format!("e5_main: E5_NAMES names '{name}', which {requests_path} does not carry")
        })?;
        let made = generate(&engine, 0, &request.input, request.output.len())?;
        // equal: the count of equal tokens from the start; first_diff: the index of the first different token,
        // the first missing one counting as the difference, and null when all are equal.
        let equal = made
            .tokens
            .iter()
            .zip(request.output.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let first_diff = if equal == made.tokens.len() && equal == request.output.len() {
            None
        } else {
            Some(equal)
        };
        let line = comparison_line(
            name,
            equal,
            request.output.len(),
            first_diff,
            &made.top20,
            made.prompt_ms,
            made.decode_ms,
            Some(&made.tokens),
        )?;
        writeln!(out, "{line}").map_err(|e| format!("e5_main: cannot write {out_path}: {e}"))?;
        let stdout_line = comparison_line(
            name,
            equal,
            request.output.len(),
            first_diff,
            &made.top20,
            made.prompt_ms,
            made.decode_ms,
            None,
        )?;
        writeln!(std::io::stdout(), "{stdout_line}")
            .map_err(|e| format!("e5_main: cannot write stdout: {e}"))?;
    }
    out.flush().map_err(|e| format!("e5_main: cannot flush {out_path}: {e}"))
}

/// The requests of the jsonl file: one object per line with name, input and output. A line that is not one is
/// an error naming the line.
fn read_requests(path: &str) -> Result<HashMap<String, Request>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("e5_main: cannot read {path}: {e}"))?;
    let mut requests: HashMap<String, Request> = HashMap::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| format!("e5_main: {path} line {}: {e}", number + 1))?;
        let name = value
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("e5_main: {path} line {}: no name", number + 1))?
            .to_string();
        let input = tokens_field(&value, "input", path, number + 1)?;
        let output = tokens_field(&value, "output", path, number + 1)?;
        requests.insert(name, Request { input, output });
    }
    if requests.is_empty() {
        return Err(format!("e5_main: {path} carries no request"));
    }
    Ok(requests)
}

/// One array of token ids of a request's line.
fn tokens_field(value: &serde_json::Value, key: &str, path: &str, number: usize) -> Result<Vec<i32>, String> {
    let array = value
        .get(key)
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("e5_main: {path} line {number}: no {key} array"))?;
    let mut tokens = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let id = item
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| format!("e5_main: {path} line {number}: {key}[{index}] is not a token id"))?;
        tokens.push(id);
    }
    Ok(tokens)
}

/// E5_NAMES comma separated, trimmed, empty words dropped.
fn split_names(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// One comparison line, the fields in the order the bridge promises: name, equal, total, first_diff, top20,
/// prompt_ms, decode_ms and (for the file only) output.
#[allow(clippy::too_many_arguments)]
fn comparison_line(
    name: &str,
    equal: usize,
    total: usize,
    first_diff: Option<usize>,
    top20: &[i32],
    prompt_ms: f64,
    decode_ms: f64,
    output: Option<&[i32]>,
) -> Result<String, String> {
    let mut line = String::new();
    line.push_str("{\"name\": ");
    line.push_str(&json_string(name)?);
    line.push_str(", \"equal\": ");
    line.push_str(&equal.to_string());
    line.push_str(", \"total\": ");
    line.push_str(&total.to_string());
    line.push_str(", \"first_diff\": ");
    match first_diff {
        Some(index) => line.push_str(&index.to_string()),
        None => line.push_str("null"),
    }
    line.push_str(", \"top20\": ");
    line.push_str(&json_array(top20));
    line.push_str(", \"prompt_ms\": ");
    line.push_str(&json_number(prompt_ms)?);
    line.push_str(", \"decode_ms\": ");
    line.push_str(&json_number(decode_ms)?);
    if let Some(tokens) = output {
        line.push_str(", \"output\": ");
        line.push_str(&json_array(tokens));
    }
    line.push('}');
    Ok(line)
}

fn json_string(text: &str) -> Result<String, String> {
    serde_json::to_string(text).map_err(|e| format!("e5_main: cannot write a name as JSON: {e}"))
}

fn json_array(tokens: &[i32]) -> String {
    let parts: Vec<String> = tokens.iter().map(|token| token.to_string()).collect();
    format!("[{}]", parts.join(", "))
}

/// A timing as JSON, to the millisecond: a time that is not a finite number is an error, never a panic.
fn json_number(value: f64) -> Result<String, String> {
    let rounded = (value * 1000.0).round() / 1000.0;
    serde_json::Number::from_f64(rounded)
        .map(|number| number.to_string())
        .ok_or_else(|| format!("e5_main: a timing is not a finite number: {value}"))
}