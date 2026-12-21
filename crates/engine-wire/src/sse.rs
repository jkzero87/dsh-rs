//! engine-wire — piece E4b: the SSE body Basalt 0.9.0 returns to dsh-rs.
//!
//! `ChatStream` turns what the engine prints on stdout — one `T <id>` line per
//! reply token, then the `DONE` line — into the OpenAI-style SSE chunks of a
//! streaming chat completion, byte-identical to Basalt 0.9.0's body except for
//! the fields that change every run (see scratch/e4/notes-e4b.md). The oracle
//! is the 63 recordings in `scratch/e4/rec` (`tests/recorded_sse.rs`, ignored).
//!
//! Every rule cites the Basalt 0.9.0 source it comes from; the rules written
//! in scratch/e4/notes-e4b.md STEP 3 are the same ones, derived from the data.
//! What ChatStream does not model (stop ids and stop strings, logprobs,
//! prompt_progress, ToolMarkupHold, the DONE words error/room/cancel, PT
//! lines) is listed in that file's last line and in the report.

use crate::py_float_repr;
use engine_reply::{Event, ReplyParser};
use engine_tokenizer::Tokenizer;
use serde_json::Value;
use std::io::Read;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// The tokenizer `ChatStream::new` loads, once per process. The reply parser
/// borrows it, and a `&'static Tokenizer` is the only way a constructor that
/// takes no tokenizer can hand one out: the first load is leaked and shared by
/// every stream. A tokenizer belongs to a model, not to a request — the serve
/// layer that loads one per model uses [`ChatStream::with_tokenizer`].
fn shared_tokenizer() -> &'static Tokenizer {
    static TOK: OnceLock<&'static Tokenizer> = OnceLock::new();
    TOK.get_or_init(|| {
        let dir = std::env::var("DSH_TOKENIZER_DIR").unwrap_or_else(|_| {
            panic!("engine-wire: DSH_TOKENIZER_DIR is not set; ChatStream::new needs it to load the tokenizer (or use ChatStream::with_tokenizer)")
        });
        Box::leak(
            Box::new(
                Tokenizer::load(&dir)
                    .unwrap_or_else(|e| panic!("engine-wire: tokenizer load from {dir}: {e}")),
            ),
        )
    })
}

/// The streaming reply state machine: one per request. Engine lines in
/// (`T <id>` and the `DONE` line), SSE events out.
pub struct ChatStream<'a> {
    parser: ReplyParser<'a>,
    /// Whether the reply may open a thinking block (see [`thinking_on`]).
    thinking: bool,
    /// The `</think>` control token id. The reply parser leaves the Reasoning
    /// state only at this token (engine-reply lib.rs:364-372), which emits no
    /// event, and never returns: service.py:312 counts `thinking_n` before
    /// each feed, so reasoning_tokens (openai.py:158) is the index of the
    /// first `</think>` T line, or n when none arrives. engine-reply has no
    /// public state accessor — that is the gap this scans around.
    think_close_id: Option<u32>,
    /// len(ids): the prompt's token count (openai.py:152). The caller supplies
    /// it — the engine's PT line is not read here (report).
    prompt_token_count: usize,
    /// checked_stream_options (openai.py:34-49).
    include_usage: bool,
    model: String,
    /// "chatcmpl-" + 24 hex (openai.py:61); changes every run.
    cid: String,
    /// int(time.time()) (openai.py:61); changes every run.
    created: i64,
    /// T lines seen: completion_tokens (service.py:599).
    n: usize,
    /// The index of the first `</think>` T line, once seen.
    reasoning_n: Option<usize>,
    /// openai.py:101: tool calls announced.
    calls: usize,
    /// One flag per announced call, false until its tool_call arrives
    /// (openai.py:102-103: streamed / finished).
    announced: Vec<bool>,
    /// The opening chunk (openai.py:99) went out.
    first_sent: bool,
    /// The DONE line went out: nothing may follow it.
    done: bool,
}

impl<'a> ChatStream<'a> {
    /// Build a stream for one request. The tokenizer is loaded from the
    /// directory `DSH_TOKENIZER_DIR` points at (vocab.json, merges.txt,
    /// token_type.json, tokenizer.json); callers that already hold a
    /// `Tokenizer` use [`ChatStream::with_tokenizer`] instead.
    pub fn new(request: &Value, prompt_token_count: usize, model_name: &str) -> Self {
        Self::with_tokenizer(shared_tokenizer(), request, prompt_token_count, model_name)
    }

    /// The same stream with a tokenizer the caller already loaded (the serve
    /// layer loads one per model, not one per request).
    pub fn with_tokenizer(
        tok: &'a Tokenizer,
        request: &Value,
        prompt_token_count: usize,
        model_name: &str,
    ) -> Self {
        let tools = request.get("tools").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let thinking = thinking_on(request);
        let parser = ReplyParser::new(tok, thinking, tools)
            .unwrap_or_else(|e| panic!("engine-wire: reply parser: {e}"));
        // ReplyParser::new has just scanned the vocabulary for the control
        // tags (engine-reply lib.rs:993); the id it found for `</think>` is
        // private, so scan it here the same way (notes-e4b.md STEP 3).
        let think_close_id = thinking.then(|| {
            scan_tag(tok, b"</think>")
                .expect("engine-wire: the parser opened, so the vocabulary has a </think> token")
        });
        Self {
            parser,
            thinking,
            think_close_id,
            prompt_token_count,
            include_usage: include_usage(request),
            model: model_name.to_string(),
            cid: chatcmpl_id(),
            created: now_secs(),
            n: 0,
            reasoning_n: None,
            calls: 0,
            announced: Vec::new(),
            first_sent: false,
            done: false,
        }
    }

    /// Feed one engine line (`T <id>` or the `DONE` line); return the SSE
    /// bytes it produces (possibly more than one event).
    pub fn line(&mut self, engine_line: &str) -> Vec<u8> {
        assert!(!self.done, "engine-wire: line() after the DONE line: {engine_line:?}");
        let mut out: Vec<u8> = Vec::new();
        if let Some(rest) = engine_line.strip_prefix("T ") {
            let id: u32 = rest.trim().parse().unwrap_or_else(|e| {
                panic!("engine-wire: T line {engine_line:?}: {e}")
            });
            self.n += 1;
            // service.py:312 counts the token as thinking before feeding it:
            // the state is Reasoning until the first `</think>` (which emits
            // no event), so that T line's index is reasoning_tokens.
            if self.thinking && self.reasoning_n.is_none() && self.think_close_id == Some(id) {
                self.reasoning_n = Some(self.n);
            }
            let events = self.parser.push(id);
            self.push_events(&events, &mut out);
            return out;
        }
        if let Some(rest) = engine_line.strip_prefix("DONE") {
            self.push_done(rest, &mut out);
            return out;
        }
        panic!("engine-wire: unexpected engine line {engine_line:?}");
    }

    /// One parser event -> the chunk Basalt yields for it (openai.py:124-145),
    /// after the opening chunk (openai.py:99), which goes out before any event.
    fn push_events(&mut self, events: &[Event], out: &mut Vec<u8>) {
        if !self.first_sent {
            self.first_sent = true;
            // chunk({"role": "assistant", "content": ""}) (openai.py:99)
            push_sse(out, &self.event_chunk("{\"role\": \"assistant\", \"content\": \"\"}"));
        }
        for ev in events {
            match ev {
                // openai.py:125-128: an empty text yields no chunk.
                Event::Reasoning(t) if !t.is_empty() => {
                    push_sse(
                        out,
                        &self.event_chunk(&format!("{{\"reasoning_content\": {}}}", py_json_string(t))),
                    );
                }
                Event::Text(t) if !t.is_empty() => {
                    push_sse(
                        out,
                        &self.event_chunk(&format!("{{\"content\": {}}}", py_json_string(t))),
                    );
                }
                // openai.py:125-128: an empty text yields no chunk.
                Event::Reasoning(_) | Event::Text(_) => {}
                // openai.py:129-133.
                Event::ToolStart { name, id } => {
                    let index = self.calls;
                    self.calls += 1;
                    self.announced.push(false);
                    push_sse(
                        out,
                        &self.event_chunk(&format!(
                            "{{\"tool_calls\": [{{\"index\": {index}, \"id\": {}, \"type\": \"function\", \"function\": {{\"name\": {}, \"arguments\": \"\"}}}}]}}",
                            py_json_string(id),
                            py_json_string(name),
                        )),
                    );
                }
                // openai.py:134-135: always, even when the text is empty.
                // Basalt looks the call up by id (streamed[ev.call.id]);
                // engine-reply's ToolArgs carries none, and calls open one at
                // a time, so the open call is the last announced one.
                Event::ToolArgs(t) => {
                    let index = self.calls.checked_sub(1).unwrap_or_else(|| {
                        panic!("engine-wire: ToolArgs with no announced call")
                    });
                    push_sse(
                        out,
                        &self.event_chunk(&format!(
                            "{{\"tool_calls\": [{{\"index\": {index}, \"function\": {{\"arguments\": {}}}}}]}}",
                            py_json_string(t),
                        )),
                    );
                }
                // openai.py:136-142: a call already announced during the
                // stream sends no chunk; one that never came sends the full
                // entry. engine-reply's ToolCall carries no id (the gap), and
                // its scan announces every call it parses (lib.rs:507-511
                // before the ToolCall at lib.rs:444-447), so the second
                // branch is unreachable here; kept for faithfulness, with a
                // fresh id where Basalt would use the parser's own.
                Event::ToolCall { name, arguments } => {
                    match self.announced.last_mut() {
                        Some(last) if !*last => *last = true,
                        _ => {
                            let index = self.calls;
                            self.calls += 1;
                            push_sse(
                                out,
                                &self.event_chunk(&format!(
                                    "{{\"tool_calls\": [{{\"index\": {index}, \"id\": {}, \"type\": \"function\", \"function\": {{\"name\": {}, \"arguments\": {}}}}}]}}",
                                    py_json_string(&call_id()),
                                    py_json_string(name),
                                    py_json_value(arguments),
                                )),
                            );
                        }
                    }
                }
            }
        }
    }

    /// The DONE line: the parser's closing events, the finish chunk, the
    /// usage chunk when asked for, then `data: [DONE]` (handler_chat.py:71).
    fn push_done(&mut self, rest: &str, out: &mut Vec<u8>) {
        self.done = true;
        // process.py:665 _parse_done: DONE <generated> <prompt_tokens>
        // <prompt_ms> <decode_ms> <finish> [drafts_accepted drafts_offered
        // reused ...]. The words after the five figures arrive in groups:
        // drafts/reused at >= 9 words, prompt_read at >= 15, read_ms at >= 18.
        let f: Vec<&str> = rest.split_whitespace().collect();
        if f.len() < 5 {
            panic!("engine-wire: DONE line without its five figures: {rest:?}");
        }
        let generated: i64 = f[0]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: DONE generated {:?}: {e}", f[0]));
        let _engine_prompt_tokens: i64 = f[1]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: DONE prompt_tokens {:?}: {e}", f[1]));
        // The engine's own prompt count (f[2]) never reaches the chat body:
        // usage.prompt_tokens is len(ids) (openai.py:152).
        let prompt_ms: f64 = f[2]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: DONE prompt_ms {:?}: {e}", f[2]));
        let decode_ms: f64 = f[3]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: DONE decode_ms {:?}: {e}", f[3]));
        // f[4]: the engine's finish word. Only error/room/cancel would change
        // anything here, and ChatStream does not model them (report).
        let _finish_word = f[4];
        let drafts = if f.len() >= 8 {
            Some((
                f[5].parse().unwrap_or_else(|e| panic!("engine-wire: DONE drafts_accepted {:?}: {e}", f[5])),
                f[6].parse().unwrap_or_else(|e| panic!("engine-wire: DONE drafts_offered {:?}: {e}", f[6])),
                f[7].parse().unwrap_or_else(|e| panic!("engine-wire: DONE reused {:?}: {e}", f[7])),
            ))
        } else {
            None
        };
        let prompt_read: i64 = if f.len() >= 14 {
            f[13]
                .parse()
                .unwrap_or_else(|e| panic!("engine-wire: DONE prompt_read {:?}: {e}", f[13]))
        } else {
            0
        };
        let read_ms: Option<f64> = if f.len() >= 17 {
            Some(
                f[16]
                    .parse()
                    .unwrap_or_else(|e| panic!("engine-wire: DONE read_ms {:?}: {e}", f[16])),
            )
        } else {
            None
        };

        // service.py:582: finish == "length" — the only finish ChatStream has
        // (service.py:88) — so the parser finishes capped: a call the cap cut
        // is dropped, not sent as text.
        let finish_events = self.parser.finish(true);
        self.push_events(&finish_events, out);

        // openai.py:151-168: the done branch.
        let usage = self.usage_json(drafts.map(|d| d.2));
        let timings = self.timings_json(generated, prompt_ms, decode_ms, drafts, prompt_read, read_ms);
        let last = self.final_chunk(
            "length", // finish_reason("length") (openai.py:52-55); service.py:88
            if self.include_usage { None } else { Some(&usage) },
            &timings,
        );
        push_sse(out, &last);
        if self.include_usage {
            // openai.py:166-168: OpenAI's shape — the counts in a chunk of
            // their own.
            push_sse(out, &self.usage_chunk(&usage));
        }
        // handler_chat.py:71: after the last chunk.
        out.extend_from_slice(b"data: [DONE]\n\n");
    }

    /// The usage dict (openai.py:151-158), in Python's key order.
    fn usage_json(&self, reused: Option<i64>) -> String {
        let p = self.prompt_token_count as i64;
        let c = self.n as i64;
        // min(x.get("reused") or 0, len(ids)) (openai.py:156)
        let cached = reused.unwrap_or(0).min(p);
        let reasoning = if self.thinking {
            self.reasoning_n.unwrap_or(self.n)
        } else {
            0
        };
        format!(
            "{{\"prompt_tokens\": {p}, \"completion_tokens\": {c}, \"total_tokens\": {total}, \
\"prompt_tokens_details\": {{\"cached_tokens\": {cached}}}, \
\"completion_tokens_details\": {{\"reasoning_tokens\": {reasoning}}}}}",
            total = p + c,
        )
    }

    /// request_timings (service_core.py:156-181), in Python's key order.
    /// `windows`/`window_tokens` are the service's drafter figures: ChatStream
    /// has none, so the decode_windows keys never appear (report).
    fn timings_json(
        &self,
        generated: i64,
        prompt_ms_raw: f64,
        decode_ms_raw: f64,
        drafts: Option<(i64, i64, i64)>,
        prompt_read: i64,
        read_ms: Option<f64>,
    ) -> String {
        // cache_n = int(last.get("reused") or 0); the done dict's "reused" is
        // this same cache_n (service.py:599).
        let cache_n = drafts.map_or(0, |d| d.2);
        let prompt_n = (self.prompt_token_count as i64 - cache_n).max(0) as usize;
        let decoded = if generated != 0 { generated } else { self.n as i64 };
        let mut s = format!(
            "{{\"cache_n\": {cache_n}, \"prompt_n\": {prompt_n}, \"prompt_ms\": {}, \
\"prompt_per_token_ms\": {}, \"prompt_per_second\": {}, \
\"predicted_n\": {}, \"predicted_ms\": {}, \"predicted_per_token_ms\": {}, \"predicted_per_second\": {}",
            py_float_repr(py_round(prompt_ms_raw, 1)),
            opt_num(|| prompt_n > 0, || py_round(prompt_ms_raw / prompt_n as f64, 3)),
            opt_num(|| prompt_n > 0 && prompt_ms_raw > 0.0, || py_round(prompt_n as f64 / (prompt_ms_raw / 1000.0), 1)),
            self.n,
            py_float_repr(py_round(decode_ms_raw, 1)),
            opt_num(|| decoded != 0, || py_round(decode_ms_raw / decoded as f64, 3)),
            opt_num(|| decoded != 0 && decode_ms_raw > 0.0, || py_round(decoded as f64 / (decode_ms_raw / 1000.0), 1)),
        );
        // read_ms/read_per_second: the engine's net read, or none
        // (service_core.py:174-177).
        if let Some(read_ms) = read_ms {
            let read_n = prompt_read; // service_core.py:165: read_n, else prompt_read or 0
            s.push_str(&format!(
                ", \"read_ms\": {}, \"read_per_second\": {}",
                py_float_repr(py_round(read_ms, 1)),
                opt_num(|| read_n != 0 && read_ms > 0.0, || py_round(read_n as f64 / (read_ms / 1000.0), 1)),
            ));
        }
        // draft_n/draft_n_accepted: only when reported (service_core.py:180-181)
        if let Some((drafts_accepted, drafts_offered, _)) = drafts {
            s.push_str(&format!(
                ", \"draft_n\": {drafts_offered}, \"draft_n_accepted\": {drafts_accepted}"
            ));
        }
        s.push('}');
        s
    }

    /// chunk(delta, finish) plus the done branch's extra keys (openai.py:70-77,
    /// 160-164): id, object, created, model, choices, usage, timings.
    fn final_chunk(&self, finish: &str, usage: Option<&str>, timings: &str) -> String {
        format!(
            "{{\"id\": {}, \"object\": \"chat.completion.chunk\", \"created\": {}, \"model\": {}, \
\"choices\": [{{\"index\": 0, \"delta\": {{}}, \"finish_reason\": {}}}], \"usage\": {}, \"timings\": {}}}",
            py_json_string(&self.cid),
            self.created,
            py_json_string(&self.model),
            py_json_string(finish),
            usage.unwrap_or("null"),
            timings,
        )
    }

    /// The usage-only chunk (openai.py:166-168): empty choices, no finish.
    fn usage_chunk(&self, usage: &str) -> String {
        format!(
            "{{\"id\": {}, \"object\": \"chat.completion.chunk\", \"created\": {}, \"model\": {}, \
\"choices\": [], \"usage\": {}}}",
            py_json_string(&self.cid),
            self.created,
            py_json_string(&self.model),
            usage,
        )
    }

    /// chunk(delta) with a null finish_reason (openai.py:70-77). No logprobs:
    /// want_lp needs the request's logprobs key, which ChatStream does not read
    /// (report).
    fn event_chunk(&self, delta: &str) -> String {
        format!(
            "{{\"id\": {}, \"object\": \"chat.completion.chunk\", \"created\": {}, \"model\": {}, \
\"choices\": [{{\"index\": 0, \"delta\": {delta}, \"finish_reason\": null}}]}}",
            py_json_string(&self.cid),
            self.created,
            py_json_string(&self.model),
        )
    }
}

/// Whether the reply may open a thinking block. Basalt reads it from the
/// request's template kwargs (service_prompt.py:133-139, set by
/// frontend.py:724-739); ChatStream keeps the main off switches. The 63
/// recordings all carry a reasoning_effort, so thinking is on in every one.
fn thinking_on(request: &Value) -> bool {
    if request.get("enable_thinking").and_then(Value::as_bool) == Some(false) {
        return false;
    }
    if request
        .get("reasoning")
        .and_then(|r| r.get("enabled"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return false;
    }
    if request.get("reasoning_budget").and_then(Value::as_i64) == Some(0) {
        return false;
    }
    if request.get("reasoning_effort").and_then(Value::as_str) == Some("none") {
        return false;
    }
    true
}

/// checked_stream_options (openai.py:34-49): stream_options.include_usage true
/// and the request streams. Basalt answers a malformed stream_options with a
/// 400 before streaming; the request ChatStream receives is already parsed.
fn include_usage(request: &Value) -> bool {
    if request.get("stream").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    request
        .get("stream_options")
        .and_then(|o| o.get("include_usage"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// "chatcmpl-" + 24 lowercase hex (openai.py:61: uuid4().hex[:24]). No uuid
/// crate here: 12 random bytes as hex, the source engine-reply's call_id uses
/// (lib.rs:846-854), with a clock fallback where /dev/urandom is unavailable.
fn chatcmpl_id() -> String {
    let mut bytes = [0u8; 12];
    let got = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !got {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock before 1970")
            .as_nanos()
            .to_le_bytes();
        bytes.copy_from_slice(&nanos[..12]);
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("chatcmpl-{hex}")
}

/// A fresh tool call id: "call_" + 24 hex, the shape Basalt's parser mints
/// (engine-reply lib.rs:846-854 does the same for its own calls).
fn call_id() -> String {
    let mut bytes = [0u8; 12];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut bytes);
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("call_{hex}")
}

/// int(time.time()) (openai.py:61).
fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before 1970")
        .as_secs() as i64
}

/// The id of the token whose bytes are `tag`, scanning the vocabulary the way
/// engine-reply's scan_control_ids does (lib.rs:993, ID_SCAN_MAX 2^21).
fn scan_tag(tok: &Tokenizer, tag: &[u8]) -> Option<u32> {
    (0..(1 << 21)).find(|&id| tok.token_bytes(id) == Some(tag))
}

/// Python's round(x, k): correctly rounded to k decimals, ties to even on the
/// exact binary value. Rust's {:.k} formatting rounds the same exact value the
/// same way (checked over all 63 recordings' timings); parsing the decimal
/// back gives the nearest f64 to it — Python's round result.
fn py_round(x: f64, k: usize) -> f64 {
    format!("{x:.0$}", k)
        .parse()
        .unwrap_or_else(|_| panic!("engine-wire: rounded {x} to {k} decimals"))
}

/// A number or null in a timings field (service_core.py:167-172: None when
/// the rate has no numerator).
fn opt_num<P: Fn() -> bool, F: Fn() -> f64>(cond: P, val: F) -> String {
    if cond() {
        py_float_repr(val())
    } else {
        "null".to_string()
    }
}

/// Python's json.dumps(ensure_ascii=False) string: quote and backslash
/// escaped, \n \r \t \b \f in short form, other control characters as \u00xx
/// (lowercase hex); everything else, non-ASCII included, as it is.
fn py_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Python's json.dumps(ensure_ascii=False) of a parsed value — a tool call's
/// arguments (openai.py:142): ", " and ": " separators, insertion order kept
/// (serde_json's preserve_order), integers as integers, floats by repr.
fn py_json_value(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(n) => py_number(n),
        Value::String(s) => py_json_string(s),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(py_json_value).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", py_json_string(k), py_json_value(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// One JSON number as Python writes it (the same rule engine-reply's private
/// py_number uses, lib.rs:1657-1669): integers exact at any size, floats by
/// repr.
fn py_number(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    match n.as_f64() {
        Some(f) => py_float_repr(f),
        None => n.to_string(),
    }
}

/// One SSE event: `data: ` + the chunk + a blank line (handler_chat.py:67-68).
fn push_sse(out: &mut Vec<u8>, json: &str) {
    out.extend_from_slice(b"data: ");
    out.extend_from_slice(json.as_bytes());
    out.extend_from_slice(b"\n\n");
}