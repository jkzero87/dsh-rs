//! E5: the thinking-close tests — the driver's ended_thinking flow against
//! the stdlib-only thinking engine (tools/thinking_engine.py), whose scripts
//! make the model end inside <think>. Not ignored: the engine is a fixed
//! script, not a recording.
//!
//! The tests of the task:
//! - a reply that ends in the thinking and then answers with a tool call:
//!   the driver sends MORE with the closing text, the second pass answers
//!   with the tool call, and the stream ends with tool_calls;
//! - a request whose max_completion_tokens is over the budget that ends in
//!   the thinking: the second BGEN carries the request's own room — the
//!   request's max minus the first pass's tokens, not the budget's left;
//! - a second ending in the thinking: the thinking is closed once per
//!   request, so no third pass runs and the reply ends at the second
//!   pass's BDONE;
//! - a normal reply sends no MORE;
//! - a client that leaves between the passes: the run closes as in the
//!   first pass (the drain ends on the pass's BDONE) and no reply completes;
//! - the thinking budget clipping the run inside the reasoning: the driver
//!   wraps up with the wrap text (a sentence and the closing tag) and the
//!   second pass answers with a tool call;
//! - the budget clipping the run in the answer: the reply just goes on — the
//!   MORE carries the empty text and nothing is added to it;
//! - a request whose own max_new is at or under the budget: the BGEN's max
//!   is the request's own, the run ends with length and no MORE comes.

use engine_server::{CancelToken, Driver};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// The wrap text the driver sends when the budget clips a reply inside the
/// reasoning (engine-server's THINKING_WRAP_TEXT): the tests fix it here.
const WRAP_TEXT: &str =
    "\n\nI have thought about this long enough; time to give my answer.</think>";

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

/// DSH_TOKENIZER_DIR for the whole test binary, set once (the Driver loads the
/// tokenizer from it at spawn).
fn set_tokenizer_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        std::env::set_var("DSH_TOKENIZER_DIR", workspace("scratch/e2/tok"));
    });
}

/// Spawn the thinking engine with the scenario and the stdin log.
fn spawn_engine(scenario: &str, stdin_log: &Path) -> Driver {
    set_tokenizer_env();
    let _ = fs::remove_file(stdin_log);
    let cmd: Vec<String> = vec![
        "python3".to_string(),
        workspace("tools/thinking_engine.py").display().to_string(),
        "--scenario".to_string(),
        scenario.to_string(),
        "--stdin-log".to_string(),
        stdin_log.display().to_string(),
        "--vocab".to_string(),
        workspace("scratch/e2/tok").display().to_string(),
    ];
    Driver::spawn(&cmd).unwrap_or_else(|e| panic!("cannot spawn the thinking engine: {e}"))
}

/// Split a stdin log into the command kinds seen so far. PROMPT and MORE
/// announce their body size: the body follows the line's newline and is not a
/// command of its own.
fn parse_stdin(data: &[u8]) -> Vec<String> {
    let mut kinds: Vec<String> = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let Some(nl) = data[pos..].iter().position(|b| *b == b'\n') else {
            break; // a partial line: not yet a command
        };
        let line = String::from_utf8_lossy(&data[pos..pos + nl]).into_owned();
        let words: Vec<&str> = line.split(' ').collect();
        if words.is_empty() {
            pos += nl + 1;
            continue;
        }
        let kind = words[0].to_string();
        let body_len: Option<usize> = match kind.as_str() {
            "PROMPT" => words.get(1).and_then(|w| w.parse().ok()),
            "MORE" => words.get(2).and_then(|w| w.parse().ok()),
            _ => None,
        };
        kinds.push(kind);
        pos = match body_len {
            Some(n) => {
                let body_end = pos + nl + 1 + n;
                if body_end > data.len() {
                    break; // a partial body: the log stops here for now
                }
                body_end
            }
            None => pos + nl + 1,
        };
    }
    kinds
}

/// The command kinds in the stdin log, waiting for the PFREE that closes the
/// request: the tests wait for events, never for time.
fn stdin_kinds(path: &Path) -> Vec<String> {
    for _ in 0..15_000 {
        let data = fs::read(path).unwrap_or_default();
        let kinds = parse_stdin(&data);
        if kinds.last().map(String::as_str) == Some("PFREE") {
            return kinds;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the engine never logged the PFREE that closes the request");
}

/// The MORE commands' announced body lengths, in order: a line "MORE <h> <n>"
/// announces n body bytes. A body with newlines inside spans log lines, but
/// none of them starts with "MORE ", so the scan stays sound.
fn more_lens(path: &Path) -> Vec<usize> {
    let data = fs::read(path).unwrap_or_default();
    let mut lens = Vec::new();
    for line in data.split(|b| *b == b'\n') {
        if line.starts_with(b"MORE ") {
            if let Some(word) = line.split(|b| *b == b' ').nth(2) {
                lens.push(String::from_utf8_lossy(word).parse().unwrap_or(usize::MAX));
            }
        }
    }
    lens
}

/// The max word of every BGEN command in the stdin log, in order: the walk
/// skips the bodies — PROMPT and MORE announce their size — so a body's bytes
/// never read as a command (a MORE body has no trailing newline, so the line
/// after it would otherwise fuse with it).
fn bgen_maxes(path: &Path) -> Vec<i64> {
    let data = fs::read(path).unwrap_or_default();
    let mut maxes = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let Some(nl) = data[pos..].iter().position(|b| *b == b'\n') else {
            break; // a partial line: not yet a command
        };
        let line = String::from_utf8_lossy(&data[pos..pos + nl]).into_owned();
        let words: Vec<&str> = line.split(' ').collect();
        let kind = words.first().copied().unwrap_or("");
        let body_len: Option<usize> = match kind {
            "PROMPT" => words.get(1).and_then(|w| w.parse().ok()),
            "MORE" => words.get(2).and_then(|w| w.parse().ok()),
            // "BGEN 0 <max><keys> #<handle>": every key starts with a space,
            // so the third word is the max alone.
            "BGEN" => {
                maxes.push(words.get(2).and_then(|w| w.parse().ok()).unwrap_or(i64::MIN));
                None
            }
            _ => None,
        };
        pos = match body_len {
            Some(n) => {
                let body_end = pos + nl + 1 + n;
                if body_end > data.len() {
                    break; // a partial body: the log stops here for now
                }
                body_end
            }
            None => pos + nl + 1,
        };
    }
    maxes
}

/// The request of the thinking scenarios: a user message, a stream, a budget
/// far above what the scripts emit.
fn request(extra: serde_json::Value) -> serde_json::Value {
    let mut req = json!({
        "model": "fake",
        "messages": [{"role": "user", "content": "hi"}],
        "stream": true,
        "max_tokens": 100,
    });
    for (k, v) in extra.as_object().expect("an object of extras") {
        req[k] = v.clone();
    }
    req
}

/// A reply that ends in the thinking and then answers with a tool call: the
/// driver closes the thinking with MORE, the second pass answers with the
/// tool call, and the stream ends with tool_calls. One MORE, two passes.
#[test]
fn a_reply_that_ends_in_the_thinking_then_answers_with_a_tool_call() {
    let stdin_log = workspace("scratch/e5/thinking-stdin-tool-call.log");
    let mut driver = spawn_engine("tool_call", &stdin_log);
    let req = request(json!({
        "tools": [{
            "type": "function",
            "function": {
                "name": "get_weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }
        }]
    }));
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect("the reply completes");
    assert!(ran, "the reply completed");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(
        text.contains("tool_calls"),
        "the stream carries the tool call: {text}"
    );
    assert!(
        text.contains("\"finish_reason\": \"tool_calls\""),
        "the reply ends with tool_calls: {text}"
    );
    assert!(text.contains("data: [DONE]"), "the stream ends: {text}");
    let kinds = stdin_kinds(&stdin_log);
    assert_eq!(
        kinds,
        vec!["PROMPT", "PMATCH", "BGEN", "MORE", "BGEN", "BSTOP", "PFREE"],
        "one MORE between the two passes, then the run closes"
    );
}

/// A request whose max_completion_tokens is over the thinking budget and the
/// model ends inside the thinking: the second pass keeps the request's own
/// room — the request's max minus the first pass's tokens — as the budget
/// case does, not what is left of the thinking budget.
#[test]
fn ending_inside_the_thinking_keeps_the_requests_room() {
    let stdin_log = workspace("scratch/e5/thinking-stdin-room.log");
    let mut driver = spawn_engine("tool_call", &stdin_log);
    let req = request(json!({
        "max_completion_tokens": 100,
        "reasoning_budget": 20,
        "tools": [{
            "type": "function",
            "function": {
                "name": "get_weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }
        }]
    }));
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect("the reply completes");
    assert!(ran, "the reply completed");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(
        text.contains("\"finish_reason\": \"tool_calls\""),
        "the reply ends with tool_calls: {text}"
    );
    assert!(text.contains("data: [DONE]"), "the stream ends: {text}");
    let kinds = stdin_kinds(&stdin_log);
    assert_eq!(
        kinds,
        vec!["PROMPT", "PMATCH", "BGEN", "MORE", "BGEN", "BSTOP", "PFREE"],
        "one MORE between the two passes, then the run closes"
    );
    // The first pass: the 12 bytes of "let me think" and the stop — 13
    // tokens. The BGEN's max was the budget (20), under the request's own
    // max (100): the second BGEN carries the request's room, 100 - 13.
    assert_eq!(
        bgen_maxes(&stdin_log),
        vec![20, 100 - 13],
        "the second BGEN carries the request's max minus the first pass's tokens"
    );
}

/// A second ending in the thinking: the thinking is closed once per request,
/// so no third pass runs — one MORE, two BGENs — and the reply ends at the
/// second pass's BDONE with stop.
#[test]
fn a_second_ending_in_the_thinking_runs_no_third_pass() {
    let stdin_log = workspace("scratch/e5/thinking-stdin-twice.log");
    let mut driver = spawn_engine("thinking_twice", &stdin_log);
    let req = request(json!({}));
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect("the reply completes");
    assert!(ran, "the reply completed");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(
        text.contains("\"finish_reason\": \"stop\""),
        "the reply ends with stop: {text}"
    );
    assert!(text.contains("data: [DONE]"), "the stream ends: {text}");
    let kinds = stdin_kinds(&stdin_log);
    assert_eq!(
        kinds,
        vec!["PROMPT", "PMATCH", "BGEN", "MORE", "BGEN", "BSTOP", "PFREE"],
        "the thinking closed once: one MORE, two passes, no third"
    );
}

/// A normal reply sends no MORE: the reply ends with stop on its only pass.
#[test]
fn a_normal_reply_sends_no_more() {
    let stdin_log = workspace("scratch/e5/thinking-stdin-normal.log");
    let mut driver = spawn_engine("normal", &stdin_log);
    // Thinking off: the parser never opens a reasoning block, so a stop
    // token ends the reply inside the content — the check is false.
    let req = request(json!({"enable_thinking": false}));
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect("the reply completes");
    assert!(ran, "the reply completed");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(
        text.contains("\"finish_reason\": \"stop\""),
        "the reply ends with stop: {text}"
    );
    assert!(text.contains("data: [DONE]"), "the stream ends: {text}");
    let kinds = stdin_kinds(&stdin_log);
    assert_eq!(
        kinds,
        vec!["PROMPT", "PMATCH", "BGEN", "BSTOP", "PFREE"],
        "no MORE on a normal reply"
    );
}

/// A client that leaves between the passes: the sink returns false once the
/// engine has seen the MORE — the first pass-2 event is the last the client
/// takes. The run closes as in the first pass (BSTOP, the drain ends on the
/// pass's BDONE, PFREE) and no reply completes.
#[test]
fn a_client_that_leaves_between_the_passes() {
    let stdin_log = workspace("scratch/e5/thinking-stdin-leaves.log");
    let mut driver = spawn_engine("leaves", &stdin_log);
    let req = request(json!({}));
    let token = Arc::new(CancelToken::new());
    let log = stdin_log.clone();
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            // The client leaves once the engine has seen the MORE: the first
            // pass-2 event is the last the client takes.
            let data = fs::read(&log).unwrap_or_default();
            let gone = parse_stdin(&data).iter().any(|k| k == "MORE");
            !gone
        })
        .expect("the reply ends when the client leaves");
    assert!(ran, "the reply ended when the client left");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(
        !text.contains("data: [DONE]"),
        "the client left before the reply completed: {text}"
    );
    let last = driver
        .last_engine_line()
        .expect("the driver kept the last engine line");
    assert!(
        last.starts_with("BDONE "),
        "the drain ended on the pass's BDONE: {last}"
    );
    let kinds = stdin_kinds(&stdin_log);
    assert_eq!(
        kinds,
        vec!["PROMPT", "PMATCH", "BGEN", "MORE", "BGEN", "BSTOP", "PFREE"],
        "the MORE went out, then the client's BSTOP closed the run"
    );
}

/// The thinking budget clipped the run inside the reasoning: the reply is
/// inside the thinking with nothing held back, so the driver wraps up — MORE
/// with the wrap text, a sentence and the closing tag — and the second pass
/// answers with the tool call; the stream ends with tool_calls. One MORE, two
/// passes.
#[test]
fn a_budget_reached_inside_the_thinking_wraps_up_then_tool_calls() {
    let stdin_log = workspace("scratch/e5/thinking-stdin-budget-tool-call.log");
    let mut driver = spawn_engine("budget_tool_call", &stdin_log);
    let req = request(json!({
        "reasoning_budget": 10,
        "tools": [{
            "type": "function",
            "function": {
                "name": "get_weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }
        }]
    }));
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect("the reply completes");
    assert!(ran, "the reply completed");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(
        text.contains("\"finish_reason\": \"tool_calls\""),
        "the reply ends with tool_calls: {text}"
    );
    assert!(text.contains("data: [DONE]"), "the stream ends: {text}");
    let kinds = stdin_kinds(&stdin_log);
    assert_eq!(
        kinds,
        vec!["PROMPT", "PMATCH", "BGEN", "MORE", "BGEN", "BSTOP", "PFREE"],
        "one MORE between the two passes, then the run closes"
    );
    // The MORE carried the wrap text, byte for byte.
    assert_eq!(
        more_lens(&stdin_log),
        vec![WRAP_TEXT.len()],
        "the MORE announced the wrap text"
    );
    let data = fs::read(&stdin_log).unwrap_or_default();
    assert!(
        String::from_utf8_lossy(&data).contains(WRAP_TEXT),
        "the MORE body is the wrap text: {data:?}"
    );
}

/// The thinking budget clipped the run in the answer: the reply is not inside
/// the reasoning, so the MORE carries the empty text — the reply just goes on,
/// nothing is added to it — and the second pass finishes the answer.
#[test]
fn a_budget_reached_in_the_answer_goes_on_with_nothing_added() {
    let stdin_log = workspace("scratch/e5/thinking-stdin-budget-answer.log");
    let mut driver = spawn_engine("budget_answer", &stdin_log);
    let req = request(json!({"reasoning_budget": 16}));
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect("the reply completes");
    assert!(ran, "the reply completed");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(
        text.contains("\"finish_reason\": \"stop\""),
        "the reply ends with stop: {text}"
    );
    assert!(text.contains("data: [DONE]"), "the stream ends: {text}");
    let kinds = stdin_kinds(&stdin_log);
    assert_eq!(
        kinds,
        vec!["PROMPT", "PMATCH", "BGEN", "MORE", "BGEN", "BSTOP", "PFREE"],
        "one MORE between the two passes, then the run closes"
    );
    assert_eq!(
        more_lens(&stdin_log),
        vec![0],
        "the MORE carried the empty text"
    );
    let data = fs::read(&stdin_log).unwrap_or_default();
    assert!(
        !String::from_utf8_lossy(&data).contains(WRAP_TEXT),
        "no wrap text on a reply that is not inside the reasoning"
    );
}

/// A request whose own max_new is at or under the budget: the BGEN's max is
/// the request's own, so a length run is not the budget's clipping — the
/// reply ends with length and no MORE comes.
#[test]
fn a_request_at_or_under_the_budget_ends_with_length() {
    let stdin_log = workspace("scratch/e5/thinking-stdin-budget-own-max.log");
    let mut driver = spawn_engine("budget_own_max", &stdin_log);
    let req = request(json!({"max_tokens": 10, "reasoning_budget": 100}));
    let token = Arc::new(CancelToken::new());
    let mut out: Vec<u8> = Vec::new();
    let ran = driver
        .chat_stream_token(&req, token, &mut |piece: &[u8]| {
            out.extend_from_slice(piece);
            true
        })
        .expect("the reply completes");
    assert!(ran, "the reply completed");
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(
        text.contains("\"finish_reason\": \"length\""),
        "the reply ends with length: {text}"
    );
    assert!(text.contains("data: [DONE]"), "the stream ends: {text}");
    let kinds = stdin_kinds(&stdin_log);
    assert_eq!(
        kinds,
        vec!["PROMPT", "PMATCH", "BGEN", "BSTOP", "PFREE"],
        "no MORE: the BGEN's max was the request's own"
    );
    assert!(more_lens(&stdin_log).is_empty(), "no MORE came");
}