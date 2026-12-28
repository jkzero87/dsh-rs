//! The C entry point: reads the requests the environment names, drives `generate` on slot 0 for every name and
//! writes one comparison line per name; with E5_MODE=resume it runs the resume check of one slot instead (its
//! lines go to stdout and to E5_OUT alike). The release profile panics on abort, so nothing here unwraps, expects
//! or indexes unchecked on data that comes from files or from C++: every step returns its error text and
//! `e5_main` puts it on stderr and returns 1.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::api::{generate, Engine, E5Api};
use crate::conversation::{Conversation, Event, Finish, RunOptions};
use crate::serve::serve;
use engine_tokenizer::Tokenizer;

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

/// The resume check of E5_MODE=resume: one conversation per name on slot 0. With the input I of n tokens and
/// K = n / 2: A runs I with the one stop [K] over 128 tokens; B runs I again with no stops and must resume at K;
/// snapshot_here takes L from live. C runs I2 = I + B's tokens + the first 200 tokens of I with no stops and must
/// resume at L from live; D runs I2 again with no stops and must resume at the snapshot L; the first conversation
/// closes. E then runs on a second new conversation on slot 0: E1 runs I with the stop [K] and the cancel flag a
/// thread sets after 75% of A's prompt_ms, E2 runs I again with no cancel. One stdout line and one E5_OUT line
/// per name: B equals A and D equals C (each a count of 128 when they are the same), the four resumed_at, the
/// four prompt_ms, the snapshot position and its bytes, and the cancel's finish, ms and live, E2's resumed_at and
/// E2 against A.
fn run_resume(
    engine: &Engine,
    requests: &HashMap<String, Request>,
    names: &[String],
    out: &mut File,
) -> Result<(), String> {
    const MAX_NEW: usize = 128;
    const TAIL: usize = 200;
    engine.prepare(0)?;
    for name in names {
        let request = requests.get(name).ok_or_else(|| {
            format!("e5_main: E5_NAMES names '{name}', which E5_REQUESTS does not carry")
        })?;
        let input = &request.input;
        if input.is_empty() {
            return Err(format!("e5_main: the request '{name}' has an empty input"));
        }
        let k = input.len() / 2;
        let mut conversation = Conversation::new(0);
        // A: a new conversation, the one stop at K.
        let a = conversation.run(
            engine,
            input,
            RunOptions {
                stops: &[k as i64],
                images: &[],
                max_new: MAX_NEW,
                eos: &[],
                cancel: None,
                top20: true,
                drafts: true,
                grammar: false,
                sampling: None,
                copy_min: 0,
                log_windows: false,
            },
            &mut |_event: Event| {},
        )?;
        // B: the same input again, no stops: it resumes at the snapshot at K.
        let b = conversation.run(
            engine,
            input,
            RunOptions {
                stops: &[],
                images: &[],
                max_new: MAX_NEW,
                eos: &[],
                cancel: None,
                top20: true,
                drafts: true,
                grammar: false,
                sampling: None,
                copy_min: 0,
                log_windows: false,
            },
            &mut |_event: Event| {},
        )?;
        // The snapshot of where B left live: the position L and the bytes it holds.
        let l = conversation.snapshot_here(engine)?;
        let snapshot_bytes = conversation
            .snapshots()
            .iter()
            .find(|s| s.pos == l)
            .map_or(0, |s| s.bytes.len());
        // C: I2 = I + B's tokens + the first 200 tokens of I: it resumes at L from live.
        let mut i2 = input.clone();
        i2.extend_from_slice(&b.tokens);
        i2.extend_from_slice(&input[..TAIL.min(input.len())]);
        let c = conversation.run(
            engine,
            &i2,
            RunOptions {
                stops: &[],
                images: &[],
                max_new: MAX_NEW,
                eos: &[],
                cancel: None,
                top20: true,
                drafts: true,
                grammar: false,
                sampling: None,
                copy_min: 0,
                log_windows: false,
            },
            &mut |_event: Event| {},
        )?;
        // D: I2 again, no stops: it resumes at the snapshot L.
        let d = conversation.run(
            engine,
            &i2,
            RunOptions {
                stops: &[],
                images: &[],
                max_new: MAX_NEW,
                eos: &[],
                cancel: None,
                top20: true,
                drafts: true,
                grammar: false,
                sampling: None,
                copy_min: 0,
                log_windows: false,
            },
            &mut |_event: Event| {},
        )?;
        // The first conversation closes before E's second one opens on the same slot.
        conversation.close(engine)?;
        // E: a second new conversation on slot 0. E1 runs I with the stop [K] and the cancel flag; a thread sets
        // the flag after 75% of A's prompt_ms. E2 runs I again with no cancel and resumes where E1 left live.
        let mut e_conversation = Conversation::new(0);
        let flag = Arc::new(AtomicI32::new(0));
        let set_at = Arc::new(AtomicU64::new(0));
        let t0 = Instant::now();
        let delay = Duration::from_secs_f64(a.prompt_ms * 0.75 / 1000.0);
        let flag_bg = Arc::clone(&flag);
        let set_at_bg = Arc::clone(&set_at);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(delay);
            flag_bg.store(1, Ordering::SeqCst);
            set_at_bg.store(t0.elapsed().as_micros() as u64, Ordering::SeqCst);
        });
        let e1 = e_conversation.run(
            engine,
            input,
            RunOptions {
                stops: &[k as i64],
                images: &[],
                max_new: MAX_NEW,
                eos: &[],
                cancel: Some(&*flag),
                top20: true,
                drafts: true,
                grammar: false,
                sampling: None,
                copy_min: 0,
                log_windows: false,
            },
            &mut |_event: Event| {},
        );
        let e1_return = Instant::now();
        handle
            .join()
            .map_err(|_| "e5_main: the cancel thread panicked".to_string())?;
        let e1 = e1?;
        let cancel_live = e_conversation.live().len();
        let cancel_ms =
            (e1_return.duration_since(t0).as_micros() as f64 - set_at.load(Ordering::SeqCst) as f64) / 1000.0;
        let cancel_finish = match e1.finish {
            Finish::Cancel => "cancel",
            Finish::Length => "length",
            Finish::Stop => "stop",
            Finish::Error => "error",
        };
        // E2: the same input and stop, no cancel: it resumes where E1's cancel left live.
        let e2 = e_conversation.run(
            engine,
            input,
            RunOptions {
                stops: &[k as i64],
                images: &[],
                max_new: MAX_NEW,
                eos: &[],
                cancel: None,
                top20: true,
                drafts: true,
                grammar: false,
                sampling: None,
                copy_min: 0,
                log_windows: false,
            },
            &mut |_event: Event| {},
        )?;
        e_conversation.close(engine)?;
        let line = resume_line(
            name,
            equal_count(&b.tokens, &a.tokens),
            equal_count(&d.tokens, &c.tokens),
            &[a.resumed_at, b.resumed_at, c.resumed_at, d.resumed_at],
            &[a.prompt_ms, b.prompt_ms, c.prompt_ms, d.prompt_ms],
            l,
            snapshot_bytes,
            cancel_finish,
            cancel_ms,
            cancel_live,
            e2.resumed_at,
            equal_count(&e2.tokens, &a.tokens),
        )?;
        writeln!(out, "{line}").map_err(|e| format!("e5_main: cannot write the output line: {e}"))?;
        writeln!(std::io::stdout(), "{line}")
            .map_err(|e| format!("e5_main: cannot write stdout: {e}"))?;
    }
    Ok(())
}

/// The count of equal tokens from the start of both lists; the first missing one counting as the difference.
fn equal_count(a: &[i32], b: &[i32]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

/// One resume-check line, as JSON, to the millisecond like the comparison line.
#[allow(clippy::too_many_arguments)]
fn resume_line(
    name: &str,
    b_eq_a: usize,
    d_eq_c: usize,
    resumed_at: &[usize],
    prompt_ms: &[f64],
    snapshot_at: i64,
    snapshot_bytes: usize,
    cancel_finish: &str,
    cancel_ms: f64,
    cancel_live: usize,
    e_resumed_at: usize,
    e_eq_a: usize,
) -> Result<String, String> {
    let mut line = String::new();
    line.push_str("{\"name\": ");
    line.push_str(&json_string(name)?);
    line.push_str(", \"b_eq_a\": ");
    line.push_str(&b_eq_a.to_string());
    line.push_str(", \"d_eq_c\": ");
    line.push_str(&d_eq_c.to_string());
    line.push_str(", \"resumed_at\": ");
    let positions: Vec<String> = resumed_at.iter().map(|pos| pos.to_string()).collect();
    line.push_str(&format!("[{}]", positions.join(", ")));
    line.push_str(", \"prompt_ms\": ");
    let times: Result<Vec<String>, String> = prompt_ms.iter().map(|ms| json_number(*ms)).collect();
    line.push_str(&format!("[{}]", times?.join(", ")));
    line.push_str(", \"snapshot_at\": ");
    line.push_str(&snapshot_at.to_string());
    line.push_str(", \"snapshot_bytes\": ");
    line.push_str(&snapshot_bytes.to_string());
    line.push_str(", \"cancel_finish\": ");
    line.push_str(&json_string(cancel_finish)?);
    line.push_str(", \"cancel_ms\": ");
    line.push_str(&json_number(cancel_ms)?);
    line.push_str(", \"cancel_live\": ");
    line.push_str(&cancel_live.to_string());
    line.push_str(", \"e_resumed_at\": ");
    line.push_str(&e_resumed_at.to_string());
    line.push_str(", \"e_eq_a\": ");
    line.push_str(&e_eq_a.to_string());
    line.push('}');
    Ok(line)
}

/// One request of E5_REQUESTS.
struct Request {
    input: Vec<i32>,
    output: Vec<i32>,
}

fn env_or_err(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("e5_main: {name} is not set"))
}

/// E5_MODE=serve: the tokenizer of DSH_TOKENIZER_DIR and the end tokens of E5_EOS (default 248044,248046), then
/// `serve` over stdin and stdout. The drafts follow E5_DRAFTS: the loop drafts unless the environment has
/// E5_DRAFTS=0, and then no draft and no own_window call is made at all.
fn run_serve(engine: &Engine) -> Result<(), String> {
    let dir = env_or_err("DSH_TOKENIZER_DIR")?;
    let mut tokenizer = Tokenizer::load(&dir)?;
    let eos_raw = std::env::var("E5_EOS").unwrap_or_else(|_| "248044,248046".to_string());
    let mut eos: Vec<i32> = Vec::new();
    for word in eos_raw.split(',').map(str::trim).filter(|word| !word.is_empty()) {
        let id: i32 = word
            .parse()
            .map_err(|_| format!("e5_main: E5_EOS word '{word}' is not a token id"))?;
        eos.push(id);
    }
    if eos.is_empty() {
        return Err("e5_main: E5_EOS carries no token id".to_string());
    }
    let stdin = std::io::stdin();
    let reader = std::io::BufReader::new(stdin);
    let stdout = std::io::stdout();
    let drafts = std::env::var("E5_DRAFTS").map_or(true, |value| value != "0");
    serve(engine, &mut tokenizer, reader, stdout.lock(), engine.max_context(), &eos, drafts)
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

    // E5_MODE=serve answers Basalt's line protocol on stdin/stdout, one request at a time; the other modes do
    // not change and nothing else writes stdout in this mode.
    if std::env::var("E5_MODE").map(|mode| mode == "serve").unwrap_or(false) {
        return run_serve(&engine);
    }

    // E5_MODE=capture saves the draft model's training rows over E5_REQUESTS into E5_OUT (its own env and its own
    // schema) and stops before the comparison reads E5_NAMES.
    if std::env::var("E5_MODE").map(|mode| mode == "capture").unwrap_or(false) {
        return crate::capture::run(&engine);
    }

    // E5_MODE=agree measures how often the model's own pick equals the next token of the text over
    // E5_REQUESTS' sequences and writes the counts to E5_OUT; it has its own env and its own schema, like capture.
    if std::env::var("E5_MODE").map(|mode| mode == "agree").unwrap_or(false) {
        return crate::agree::run(&engine);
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

    // E5_MODE=resume runs the resume check of one slot instead of the comparison; without it nothing changes.
    if std::env::var("E5_MODE").map(|mode| mode == "resume").unwrap_or(false) {
        return run_resume(&engine, &requests, &names, &mut out);
    }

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