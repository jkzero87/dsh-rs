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
//!
//! And the replies that run in slices (`Driver::set_think_stop`), at the end.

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
        std::env::set_var("DSH_TOKENIZER_DIR", workspace("assets/qwen4-tokenizer"));
    });
}

/// Spawn the thinking engine with the scenario and the stdin log.
fn spawn_engine(scenario: &str, stdin_log: &Path) -> Driver {
    spawn_engine_with(scenario, stdin_log, &[])
}

fn spawn_engine_with(scenario: &str, stdin_log: &Path, extra: &[&str]) -> Driver {
    set_tokenizer_env();
    let _ = fs::remove_file(stdin_log);
    let mut cmd: Vec<String> = vec![
        "python3".to_string(),
        workspace("tools/thinking_engine.py").display().to_string(),
        "--scenario".to_string(),
        scenario.to_string(),
        "--stdin-log".to_string(),
        stdin_log.display().to_string(),
        "--vocab".to_string(),
        workspace("assets/qwen4-tokenizer").display().to_string(),
    ];
    cmd.extend(extra.iter().map(|word| word.to_string()));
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
    let stdin_log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-tool-call.log");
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
    let stdin_log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-room.log");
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
    let stdin_log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-twice.log");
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
    let stdin_log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-normal.log");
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
    let stdin_log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-leaves.log");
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
    let stdin_log =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-budget-tool-call.log");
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
    let stdin_log =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-budget-answer.log");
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
    let stdin_log =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-budget-own-max.log");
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

/// What the client gets of one reply, without the ids and the times.
#[derive(Debug, PartialEq)]
struct Reply {
    reasoning: String,
    content: String,
    arguments: String,
    finish: String,
    usage: serde_json::Value,
    windows: i64,
    bgens: Vec<i64>,
    mores: Vec<usize>,
    stdin: Vec<u8>,
}

/// One reply of a long scenario. `think_stop` is the switch, `sliced` whether
/// the engine announces more_grammar=1.
fn long_reply(scenario: &str, name: &str, think_stop: bool, sliced: bool, extra: serde_json::Value) -> Reply {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("thinking-stdin-{name}.log"));
    let flags: &[&str] = if sliced { &["--more-grammar"] } else { &[] };
    let mut driver = spawn_engine_with(scenario, &log, flags);
    assert_eq!(driver.set_think_stop(think_stop), sliced);
    let mut req = request(json!({
        "max_tokens": 32768,
        "reasoning_effort": "low",
        "tools": [{
            "type": "function",
            "function": {
                "name": "get_weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }
        }]
    }));
    for (k, v) in extra.as_object().expect("an object of extras") {
        req[k] = v.clone();
    }
    let out = driver.chat(&req).expect("the reply completes");
    let text = String::from_utf8(out).expect("the stream is UTF-8");
    assert!(text.ends_with("data: [DONE]\n\n"), "the stream ends");
    let mut reply = Reply {
        reasoning: String::new(),
        content: String::new(),
        arguments: String::new(),
        finish: String::new(),
        usage: json!(null),
        windows: 0,
        bgens: Vec::new(),
        mores: Vec::new(),
        stdin: Vec::new(),
    };
    for data in text.split("\n\n").filter_map(|e| e.strip_prefix("data: ")).filter(|d| *d != "[DONE]") {
        let chunk: serde_json::Value = serde_json::from_str(data).expect("a JSON chunk");
        let choice = &chunk["choices"][0];
        let delta = &choice["delta"];
        reply.reasoning += delta["reasoning_content"].as_str().unwrap_or("");
        reply.content += delta["content"].as_str().unwrap_or("");
        reply.arguments += delta["tool_calls"][0]["function"]["arguments"].as_str().unwrap_or("");
        reply.finish += choice["finish_reason"].as_str().unwrap_or("");
        if !chunk["usage"].is_null() {
            reply.usage = chunk["usage"].clone();
            reply.windows = chunk["timings"]["decode_windows"].as_i64().expect("the windows");
        }
    }
    assert_eq!(stdin_kinds(&log).last().map(String::as_str), Some("PFREE"));
    reply.bgens = bgen_maxes(&log);
    reply.mores = more_lens(&log);
    reply.stdin = fs::read(&log).expect("the stdin log");
    reply
}

/// A thought that repeats itself is closed with the wrap text at the end of a
/// slice, keeps what it wrote, and the answer has all the room left. Effort
/// high too; xhigh, medium, a seed and the switch off leave it to the budget.
#[test]
fn a_repeating_thought_is_closed_at_low_and_high_only() {
    let budget_run = [16384, 32768 - 16384];
    for (n, (extra, closed)) in [
        (json!({}), true),
        (json!({"reasoning_effort": "high"}), true),
        (json!({"reasoning_effort": "xhigh"}), false),
        (json!({"reasoning_effort": "medium"}), false),
        (json!({"seed": 7}), false),
    ]
    .into_iter()
    .enumerate()
    {
        let r = long_reply("repeats", &format!("repeats-{n}"), true, true, extra.clone());
        if !closed {
            // The script is 16,000 characters, so it ends before the budget.
            assert_eq!(r.bgens, budget_run[..1], "one run up to the budget: {extra}");
            assert!(r.mores.is_empty(), "{extra}");
            continue;
        }
        // One token is one character here: the first slices reach the 6,000
        // characters, and the thought closes at the end of the one that has
        // the second poor window past them.
        let last = r.bgens.len() - 1;
        assert_eq!(r.bgens[0], 1536, "{extra}");
        assert!(r.bgens[1..last].iter().all(|max| *max == 512), "{:?}", r.bgens);
        let made = 1536 + 512 * (last as i64 - 1);
        assert!((6000..8000).contains(&made), "closed after {made} tokens: {extra}");
        assert_eq!(r.bgens[last], 32768 - made, "the answer has the room left");
        assert_eq!(r.mores[last - 1], WRAP_TEXT.len());
        assert!(r.mores[..last - 1].iter().all(|len| *len == 0), "{:?}", r.mores);
        assert_eq!(r.reasoning.len() as i64, made + (WRAP_TEXT.len() - "</think>".len()) as i64);
        assert_eq!((r.content.as_str(), r.finish.as_str()), ("the answer is 42", "stop"));
    }
}

/// A reply that does not repeat itself goes on through its slices exactly as
/// without them, whatever they end in: a thought that keeps adding, the
/// answer, a tool call. The usage adds up to the same, cached tokens included.
#[test]
fn slices_change_nothing_else() {
    for (scenario, bgens) in [
        // 12,000 characters of thought: the slices end with the thought.
        ("adds", None),
        ("long_answer", Some(vec![1536, 32768 - 1536])),
        ("long_call", Some(vec![1536, 32768 - 1536])),
    ] {
        let whole = long_reply(scenario, &format!("{scenario}-off"), false, true, json!({}));
        let sliced = long_reply(scenario, &format!("{scenario}-on"), true, true, json!({}));
        assert_eq!(whole.bgens, [16384]);
        match bgens {
            Some(bgens) => assert_eq!(sliced.bgens, bgens, "{scenario}"),
            None => assert_eq!(sliced.bgens.len(), 1 + (12018usize - 1536).div_ceil(512), "{:?}", sliced.bgens),
        }
        assert!(sliced.mores.iter().all(|len| *len == 0), "nothing is added: {:?}", sliced.mores);
        let same = Reply { bgens: whole.bgens.clone(), mores: Vec::new(), stdin: whole.stdin.clone(), ..sliced };
        assert_eq!(same, whole, "{scenario}");
        assert_eq!(whole.usage["completion_tokens"], whole.windows, "the fake makes one token per window");
        if scenario == "long_call" {
            assert_eq!(whole.finish, "tool_calls");
            assert!(whole.arguments.len() > 3000, "the call is whole: {}", whole.arguments.len());
        }
    }
}

/// The budget is still the last limit: slices never pass it, and it wraps up.
#[test]
fn the_budget_still_ends_a_sliced_thought() {
    let r = long_reply("adds", "adds-budget", true, true, json!({"reasoning_budget": 2300}));
    assert_eq!(r.bgens, [1536, 512, 2300 - 1536 - 512, 32768 - 2300]);
    assert_eq!(r.mores, [0, 0, WRAP_TEXT.len()]);
    assert_eq!(r.content, "the answer is 42");
}

/// With the switch off, or an engine that cannot carry the grammar on, the
/// engine gets byte for byte what a driver that never heard of it sends.
#[test]
fn off_sends_the_same_bytes() {
    for scenario in ["repeats", "adds"] {
        let extra = json!({"reasoning_budget": 9000});
        let today = long_reply(scenario, &format!("{scenario}-today"), false, false, extra.clone());
        assert_eq!(today.mores, [WRAP_TEXT.len()]);
        let off = long_reply(scenario, &format!("{scenario}-switch"), false, true, extra.clone());
        let old = long_reply(scenario, &format!("{scenario}-old"), true, false, extra);
        assert!(today.stdin == off.stdin && today.stdin == old.stdin, "{scenario}");
    }
}

/// A cancel that lands as a slice ends: no MORE follows, the reply closes.
#[test]
fn a_cancel_at_the_end_of_a_slice_ends_the_reply() {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-cancel-slice.log");
    let mut driver = spawn_engine_with("adds", &log, &["--more-grammar"]);
    driver.set_think_stop(true);
    let token = Arc::new(CancelToken::new());
    let (canceller, mine) = (driver.clone(), Arc::clone(&token));
    let req = request(json!({"max_tokens": 32768, "reasoning_effort": "low"}));
    // One character is one token and one piece: the slice's last one cancels.
    let mut seen = 0;
    let ran = driver.chat_stream_token(&req, token, &mut |piece: &[u8]| {
        let now = String::from_utf8_lossy(piece).matches("reasoning_content").count();
        seen += now;
        if now > 0 && seen == 1536 {
            canceller.cancel_run(&mine);
        }
        true
    });
    assert!(ran.expect("the reply ends"));
    assert_eq!(seen, 1536);
    assert_eq!(stdin_kinds(&log), ["PROMPT", "PMATCH", "BGEN", "BSTOP", "BSTOP", "PFREE"]);
}

/// A cancel between two slices, after the MORE went out: the next run gets its
/// STOP as it starts and the reply closes; nothing hangs.
#[test]
fn a_cancel_between_two_slices_stops_the_next_run() {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("thinking-stdin-cancel-more.log");
    let mut driver = spawn_engine_with("cancel_in_more", &log, &["--more-grammar"]);
    driver.set_think_stop(true);
    let token = Arc::new(CancelToken::new());
    let (canceller, mine, path) = (driver.clone(), Arc::clone(&token), log.clone());
    // The engine answers the MORE only once it has the cancel's BSTOP.
    let cancel = std::thread::spawn(move || {
        for _ in 0..15_000 {
            if parse_stdin(&fs::read(&path).unwrap_or_default()).iter().any(|k| k == "MORE") {
                return canceller.cancel_run(&mine);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("the engine never logged a MORE");
    });
    let req = request(json!({"max_tokens": 32768, "reasoning_effort": "low"}));
    let ran = driver.chat_stream_token(&req, token, &mut |_: &[u8]| true);
    assert!(ran.expect("the reply ends"));
    assert!(cancel.join().expect("the cancel thread ends"), "the run was the active one");
    assert_eq!(stdin_kinds(&log), ["PROMPT", "PMATCH", "BGEN", "MORE", "BSTOP", "BGEN", "STOP", "PFREE"]);
}
