//! E4b STEP 4: tiny SSE tests for rules the 63 recordings never exercise.
//!
//! Every recording ends with a five-word DONE line (`DONE <n> <bytes> 1.0 1.0
//! stop`), every request carries `stream_options.include_usage: true`, and no
//! recording ends with a tool call mid-flight. Three rules therefore have no
//! recording behind them; each test below pins one, with the expected values
//! taken from Basalt's code (file:line in each test).
//!
//! Run with: cargo test --release -p engine-wire --test tiny_sse -- --ignored

use engine_tokenizer::Tokenizer;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

// The three per-run fields, as NUL placeholders — the same scheme as
// recorded_sse.rs's normalize (notes-e4b.md): the chatcmpl id, the created
// second, and the tool call ids.
const CID: &str = "\x00CID\x00";
const CREATED: &str = "\x00CREATED\x00";
const TCID: &str = "\x00TCID\x00";

/// Print bytes with escapes: printable ASCII as-is, \n \r \t named, the rest
/// as \xNN (recorded_sse.rs).
fn escape(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in bytes {
        match b {
            b'\n' => s.push_str("\\n"),
            b'\r' => s.push_str("\\r"),
            b'\t' => s.push_str("\\t"),
            0x20..=0x7e => s.push(b as char),
            _ => s.push_str(&format!("\\x{b:02x}")),
        }
    }
    s
}

/// Replace every occurrence of `needle` with `replacement`; panic when the
/// needle is absent (recorded_sse.rs: normalization must never pass a line
/// through silently).
fn replace_all(raw: &mut Vec<u8>, needle: &[u8], replacement: &[u8]) {
    let mut found = false;
    let mut i = 0usize;
    let mut kept: Vec<u8> = Vec::with_capacity(raw.len());
    while i < raw.len() {
        if !needle.is_empty() && raw[i..].starts_with(needle) {
            kept.extend_from_slice(replacement);
            i += needle.len();
            found = true;
        } else {
            kept.push(raw[i]);
            i += 1;
        }
    }
    assert!(found, "placeholderize: needle not found: {}", escape(needle));
    *raw = kept;
}

/// Replace the per-run fields of every `data: {...}` line with placeholders,
/// reading the values from the parsed line and replacing the exact spans in
/// the raw bytes (recorded_sse.rs's normalize, minus the keep-alive lines
/// ChatStream never emits).
fn placeholderize(bytes: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        let Some(payload) = line.strip_prefix(b"data: ") else {
            out.extend_from_slice(line);
            continue;
        };
        if payload.starts_with(b"[DONE]") {
            out.extend_from_slice(line);
            continue;
        }
        let text =
            std::str::from_utf8(payload).expect("tiny SSE line is not UTF-8");
        let v: Value = serde_json::from_str(text.trim_end_matches('\n'))
            .unwrap_or_else(|e| panic!("tiny SSE line is not JSON: {e}"));
        let mut raw = payload.to_vec();
        if let Some(id) = v.get("id").and_then(Value::as_str) {
            if id.starts_with("chatcmpl-") {
                replace_all(
                    &mut raw,
                    format!("\"id\": \"{id}\"").as_bytes(),
                    format!("\"id\": \"{CID}\"").as_bytes(),
                );
            }
        }
        if let Some(created) = v.get("created") {
            replace_all(
                &mut raw,
                format!("\"created\": {created}").as_bytes(),
                "\"created\": \x00CREATED\x00".as_bytes(),
            );
        }
        if let Some(calls) = v
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|ch| ch.get("delta"))
            .and_then(|d| d.get("tool_calls"))
            .and_then(Value::as_array)
        {
            for tc in calls {
                if let Some(id) = tc.get("id").and_then(Value::as_str) {
                    if id.starts_with("call_") {
                        replace_all(
                            &mut raw,
                            format!("\"id\": \"{id}\"").as_bytes(),
                            format!("\"id\": \"{TCID}\"").as_bytes(),
                        );
                    }
                }
            }
        }
        out.extend_from_slice(b"data: ");
        out.extend_from_slice(&raw);
    }
    out
}

/// Feed one T line per id, then the DONE line; collect the bytes with the
/// per-run fields placeholderized.
fn run(ids: &[u32], done: &str, request: Value, prompt_count: usize) -> Vec<u8> {
    let tok = Tokenizer::load(workspace("scratch/e2/tok"))
        .expect("load the real vocabulary from scratch/e2/tok");
    let mut stream =
        engine_wire::ChatStream::with_tokenizer(&tok, &request, prompt_count, "qwen4");
    let mut out: Vec<u8> = Vec::new();
    for id in ids {
        out.extend_from_slice(&stream.line(&format!("T {id}")));
    }
    out.extend_from_slice(&stream.line(done));
    placeholderize(&out)
}

// ── expected-chunk builders ────────────────────────────────────────────────
// Transcribed from sse.rs's format! strings and checked byte-for-byte against
// scratch/e4/rec/000.sse (event chunk: rec line 1; final chunk and usage
// chunk: rec tail). The dynamic payloads (delta contents, usage, timings) are
// literals in each test, derived from Basalt's code as noted there.

/// event_chunk (sse.rs, openai.py:70-77): a delta with a null finish_reason.
fn ev(delta: &str) -> String {
    format!(
        "data: {{\"id\": \"{CID}\", \"object\": \"chat.completion.chunk\", \"created\": {CREATED}, \
\"model\": \"qwen4\", \"choices\": [{{\"index\": 0, \"delta\": {delta}, \"finish_reason\": null}}]}}\n\n"
    )
}

/// final_chunk (sse.rs, openai.py:160-164): the done branch's chunk — empty
/// delta, the finish, usage (null when include_usage) and timings.
fn last_chunk(usage: Option<&str>, timings: &str) -> String {
    format!(
        "data: {{\"id\": \"{CID}\", \"object\": \"chat.completion.chunk\", \"created\": {CREATED}, \
\"model\": \"qwen4\", \"choices\": [{{\"index\": 0, \"delta\": {{}}, \"finish_reason\": \"length\"}}], \
\"usage\": {}, \"timings\": {}}}\n\n",
        usage.unwrap_or("null"),
        timings,
    )
}

/// usage_chunk (sse.rs, openai.py:166-168): the counts in a chunk of their
/// own — empty choices, no finish.
fn usage_chunk(usage: &str) -> String {
    format!(
        "data: {{\"id\": \"{CID}\", \"object\": \"chat.completion.chunk\", \"created\": {CREATED}, \
\"model\": \"qwen4\", \"choices\": [], \"usage\": {}}}\n\n",
        usage,
    )
}

fn assert_sse(name: &str, got: &[u8], expected: &str) {
    let expected = expected.as_bytes();
    if got == expected {
        return;
    }
    let min = got.len().min(expected.len());
    let off = (0..min).find(|&i| got[i] != expected[i]).unwrap_or(min);
    panic!(
        "{name}: SSE bytes differ at offset {off}\n  expected ({} bytes): {}\n  got      ({} bytes): {}",
        expected.len(),
        escape(&expected[off.min(expected.len())..]),
        got.len(),
        escape(&got[off.min(got.len())..]),
    );
}

/// The bash tool schema for test 1: `command` is a string property, so the
/// scan opens the value with a quote event (engine-reply is_string_prop,
/// lib.rs:753; ReplyParser::new reads parameters.properties, lib.rs:169-196).
fn bash_tool() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "bash",
            "description": "Run a shell command.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The command to run."}
                },
                "required": ["command"]
            }
        }
    })
}

/// A reply that ends mid-call: the call is announced and its `command`
/// parameter opened, but no value and no `</parameter>` or `</tool_call>` ever
/// arrives before the DONE line.
///
/// Expected (Basalt): output_parser.py:811-838 finish() — state==call, the
/// call announced, ss != "done": NO tool_call event, the held buf is dropped.
/// The final scan emits nothing (the value region is empty). openai.py:159:
/// the announced call never reached `finished`, so `whole` is false and the
/// finish stays finish_reason("length") = "length" (openai.py:52-55;
/// service.py:88 — the engine's finish word never reaches the body; sse.rs
/// push_done ignores f[4]). The DONE line's five figures drive timings only
/// (process.py:665): prompt_ms 1.0, decode_ms 2.0, no drafts group.
///
/// Events during the stream (raw granularity, engine-reply):
///   ToolStart bash  -> the tool_calls chunk with id/type/name
///   ToolArgs "{"    -> the opening brace
///   ToolArgs "\"command\":" -> the key chunk
///   ToolArgs "\""   -> the opening quote (command is a string)
///
/// Figures: prompt_token_count 4, 10 T tokens. timings = request_timings
/// (service_core.py:156-181) with cache_n 0, prompt_n 4:
///   prompt_per_token_ms   round(1.0/4, 3) = 0.25
///   prompt_per_second     round(4/(1.0/1000), 1) = 4000.0
///   predicted_n           10 (the T-token count)
///   predicted_per_token_ms round(2.0/10, 3) = 0.2
///   predicted_per_second  round(10/(2.0/1000), 1) = 5000.0
/// usage (openai.py:151-158): completion 10, cached 0 (no reused),
/// reasoning 0 (reasoning_effort "none" -> thinking off).
#[test]
#[ignore]
fn cut_call_dropped() {
    let request = json!({
        "model": "qwen4",
        "stream": true,
        "stream_options": {"include_usage": true},
        "reasoning_effort": "none",
        "tools": [bash_tool()],
    });
    // ids from tools/token_oracle.py encode over scratch/e2/tok:
    //   <tool_call> (special)            -> 248058
    //   <function=bash><parameter=command> -> 27 1628 21402 956 1721 15704 28 5454 29
    //     (< function =b ash >< parameter = command >)
    let ids = [248058u32, 27, 1628, 21402, 956, 1721, 15704, 28, 5454, 29];
    let got = run(&ids, "DONE 10 4 1.0 2.0 stop", request, 4);

    let mut expected = String::new();
    // openai.py:99 — the opening chunk goes out before any event.
    expected.push_str(&ev("{\"role\": \"assistant\", \"content\": \"\"}"));
    // openai.py:129-133 — tool_start: index, id, type, name, empty arguments.
    expected.push_str(&ev(&format!(
        "{{\"tool_calls\": [{{\"index\": 0, \"id\": \"{TCID}\", \"type\": \"function\", \
\"function\": {{\"name\": \"bash\", \"arguments\": \"\"}}}}]}}"
    )));
    // openai.py:134-135 — tool_args, raw granularity: the brace, the key,
    // then the opening quote (the value never arrives).
    for args in ["{", "\\\"command\\\":", "\\\""] {
        expected.push_str(&ev(&format!(
            "{{\"tool_calls\": [{{\"index\": 0, \"function\": {{\"arguments\": \"{args}\"}}}}]}}"
        )));
    }
    // output_parser.py:811-838 — the cut call emits nothing more.
    let timings = "{\"cache_n\": 0, \"prompt_n\": 4, \"prompt_ms\": 1.0, \"prompt_per_token_ms\": 0.25, \
\"prompt_per_second\": 4000.0, \"predicted_n\": 10, \"predicted_ms\": 2.0, \"predicted_per_token_ms\": 0.2, \
\"predicted_per_second\": 5000.0}";
    // include_usage true: the final chunk carries usage null (openai.py:162).
    expected.push_str(&last_chunk(None, timings));
    let usage = "{\"prompt_tokens\": 4, \"completion_tokens\": 10, \"total_tokens\": 14, \
\"prompt_tokens_details\": {\"cached_tokens\": 0}, \"completion_tokens_details\": {\"reasoning_tokens\": 0}}";
    // openai.py:166-168 — the counts in a chunk of their own.
    expected.push_str(&usage_chunk(usage));
    // handler_chat.py:71.
    expected.push_str("data: [DONE]\n\n");

    assert_sse("cut_call_dropped", &got, &expected);
}

/// The reply is plain text ("hello world" -> tokens 14556 "hello", 1814
/// " world"), thinking off (reasoning_effort "none" -> reasoning_tokens 0),
/// and the request carries NO stream_options, so include_usage is false
/// (openai.py:34-49 checked_stream_options; sse.rs include_usage).
///
/// Expected (Basalt): openai.py:162 `last["usage"] = None if include_usage
/// else usage` — the usage dict rides the final chunk — and openai.py:166-168
/// yields NO usage-only chunk. The finish stays "length" (openai.py:52-55,
/// service.py:88). DONE `2 4 1.0 2.0 stop`: prompt_ms 1.0, decode_ms 2.0.
///
/// timings (service_core.py:156-181), cache_n 0, prompt_n 4:
///   prompt_per_token_ms   round(1.0/4, 3) = 0.25
///   prompt_per_second     round(4/(1.0/1000), 1) = 4000.0
///   predicted_per_token_ms round(2.0/2, 3) = 1.0
///   predicted_per_second  round(2/(2.0/1000), 1) = 1000.0
/// usage (openai.py:151-158): prompt 4, completion 2, total 6, cached 0,
/// reasoning 0.
#[test]
#[ignore]
fn usage_not_asked() {
    let request = json!({
        "model": "qwen4",
        "stream": true,
        "reasoning_effort": "none",
    });
    // ids from tools/token_oracle.py encode over scratch/e2/tok:
    //   hello world -> 14556 ("hello"), 1814 (" world")
    let ids = [14556u32, 1814];
    let got = run(&ids, "DONE 2 4 1.0 2.0 stop", request, 4);

    let mut expected = String::new();
    expected.push_str(&ev("{\"role\": \"assistant\", \"content\": \"\"}"));
    // openai.py:127-128 — each token's text as a content chunk.
    expected.push_str(&ev("{\"content\": \"hello\"}"));
    expected.push_str(&ev("{\"content\": \" world\"}"));
    let timings = "{\"cache_n\": 0, \"prompt_n\": 4, \"prompt_ms\": 1.0, \"prompt_per_token_ms\": 0.25, \
\"prompt_per_second\": 4000.0, \"predicted_n\": 2, \"predicted_ms\": 2.0, \"predicted_per_token_ms\": 1.0, \
\"predicted_per_second\": 1000.0}";
    let usage = "{\"prompt_tokens\": 4, \"completion_tokens\": 2, \"total_tokens\": 6, \
\"prompt_tokens_details\": {\"cached_tokens\": 0}, \"completion_tokens_details\": {\"reasoning_tokens\": 0}}";
    // openai.py:162 — include_usage false: the usage rides the final chunk.
    expected.push_str(&last_chunk(Some(usage), timings));
    // NO usage-only chunk (openai.py:166-168), then handler_chat.py:71.
    expected.push_str("data: [DONE]\n\n");

    assert_sse("usage_not_asked", &got, &expected);
}

/// The same plain-text reply and DONE figures as usage_not_asked, but the
/// request asks for the usage chunk and the DONE line carries the drafts
/// group: `DONE 2 300 1.0 2.0 stop 3 5 250` (process.py:665 _parse_done:
/// words 5-7 are drafts_accepted, drafts_offered, reused; sse.rs push_done
/// reads them when the line has >= 8 words). prompt_token_count is 300.
///
/// Expected (Basalt):
/// - usage (openai.py:151-158): cached_tokens = min(reused, len(ids)) =
///   min(250, 300) = 250 (openai.py:156); prompt 300, completion 2, total
///   302, reasoning 0 (thinking off).
/// - timings (service_core.py:156-181): cache_n = reused = 250; prompt_n =
///   max(0, 300-250) = 50; prompt_per_token_ms round(1.0/50, 3) = 0.02;
///   prompt_per_second round(50/(1.0/1000), 1) = 50000.0; predicted_n 2,
///   predicted_per_token_ms round(2.0/2, 3) = 1.0; predicted_per_second
///   round(2/(2.0/1000), 1) = 1000.0; and the draft counts only when
///   reported (service_core.py:180-181): draft_n = drafts_offered = 5,
///   draft_n_accepted = drafts_accepted = 3.
/// - include_usage true: the final chunk carries usage null and the counts
///   ride a usage-only chunk after it (openai.py:162, 166-168).
#[test]
#[ignore]
fn reused_reported() {
    let request = json!({
        "model": "qwen4",
        "stream": true,
        "stream_options": {"include_usage": true},
        "reasoning_effort": "none",
    });
    let ids = [14556u32, 1814];
    let got = run(&ids, "DONE 2 300 1.0 2.0 stop 3 5 250", request, 300);

    let mut expected = String::new();
    expected.push_str(&ev("{\"role\": \"assistant\", \"content\": \"\"}"));
    expected.push_str(&ev("{\"content\": \"hello\"}"));
    expected.push_str(&ev("{\"content\": \" world\"}"));
    let timings = "{\"cache_n\": 250, \"prompt_n\": 50, \"prompt_ms\": 1.0, \"prompt_per_token_ms\": 0.02, \
\"prompt_per_second\": 50000.0, \"predicted_n\": 2, \"predicted_ms\": 2.0, \"predicted_per_token_ms\": 1.0, \
\"predicted_per_second\": 1000.0, \"draft_n\": 5, \"draft_n_accepted\": 3}";
    let usage = "{\"prompt_tokens\": 300, \"completion_tokens\": 2, \"total_tokens\": 302, \
\"prompt_tokens_details\": {\"cached_tokens\": 250}, \"completion_tokens_details\": {\"reasoning_tokens\": 0}}";
    expected.push_str(&last_chunk(None, timings));
    expected.push_str(&usage_chunk(usage));
    expected.push_str("data: [DONE]\n\n");

    assert_sse("reused_reported", &got, &expected);
}