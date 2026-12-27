//! engine-wire — piece E4b: the SSE body Basalt 0.9.0 returns to dsh-rs.
//!
//! `ChatStream` turns what the engine prints on stdout — one `T <id>` line per
//! reply token, then the `DONE` line (the fake engine of the E4b recordings),
//! or `BT <slot> <id>...` lines and a `BDONE` line (the real slot protocol of
//! Basalt 0.9.0, oracle-2) — into the OpenAI-style SSE chunks of a streaming
//! chat completion, byte-identical to Basalt 0.9.0's body except for the
//! fields that change every run (see scratch/e4/notes-e4b.md and
//! scratch/e4/notes-e4b2.md). The oracles are the 63 recordings in
//! `scratch/e4/rec` (`tests/recorded_sse.rs`) and the 129 complete
//! stream=true pairs of `scratch/e4/oracle-2` (`tests/recorded_sse_real.rs`),
//! both ignored.
//!
//! Every rule cites the Basalt 0.9.0 source it comes from; the rules written
//! in scratch/e4/notes-e4b.md STEP 3 are the same ones, derived from the data.
//! What ChatStream does not model (the stop branch's three special cases,
//! stop strings, logprobs, prompt_progress, ToolMarkupHold, the DONE words
//! error/room/cancel, PT lines) is listed in scratch/e4/notes-e4b2.md and in
//! the report.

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

/// The real protocol's pre-generation prompt figures: what the engine said
/// about the prompt before the first BT line ([`ChatStream::with_prompt_info`]).
pub struct PromptInfo {
    /// The engine's token count of the prompt ("PROMPT <handle> <ntok>"
    /// reply): usage.prompt_tokens.
    pub ntok: usize,
    /// Tokens the slot already held ("REUSED <n>" line): the
    /// cached_tokens source, min-ed with ntok (openai.py:156).
    pub reused: usize,
}

/// The real protocol's prompt-phase DONE line: `DONE 0 <prompt_tokens>
/// <prompt_ms> <decode_ms> <finish> ...` — generated == 0 because the slot
/// generates the reply and the solo run only reads the prompt (all 139
/// oracle-2 blocks). It carries the prompt figures the finish chunk's timings
/// dict takes (service_core.py:156-181); ChatStream saves them at the DONE
/// line and the BDONE line spends them.
struct DoneStats {
    prompt_ms: f64,
    prompt_read: i64,
    read_ms: Option<f64>,
}

/// The streaming reply state machine: one per request. Engine lines in
/// (`T <id>` and the `DONE` line, or `BT`/`BP`/`BDONE` for the real slot
/// protocol), SSE events out.
pub struct ChatStream<'a> {
    parser: ReplyParser<'a>,
    /// Whether the reply may open a thinking block (see [`thinking_on`]).
    thinking: bool,
    /// The `</think>` control token id. The reply parser leaves the Reasoning
    /// state only at this token (engine-reply lib.rs:356-367), which emits no
    /// event, and never returns: service.py:312 counts `thinking_n` before
    /// each feed, so reasoning_tokens (openai.py:158) is the index of the
    /// first `</think>` T line, or n when none arrives. The parser now also
    /// reports its state ([`ReplyParser::in_reasoning_holding_nothing`], the
    /// ended_thinking check); this id stays for the reasoning_tokens scan.
    think_close_id: Option<u32>,
    /// len(ids): the prompt's token count (openai.py:152). The caller supplies
    /// it (with_prompt_info), or the block's "PROMPT <handle> <ntok>" reply
    /// line sets it (line()).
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
    /// REUSED: the prefix tokens the slot already held (the real protocol's
    /// cached_tokens source). None on the fake engine, whose reused figure
    /// arrives in the DONE words instead (push_done).
    prompt_reused: Option<i64>,
    /// The prompt-phase DONE line's figures, saved when it arrives (the real
    /// protocol) and spent by the BDONE line's timings. None until then.
    done_stats: Option<DoneStats>,
    /// The dialect's stop token ids (service_core.py:269-273): a reply token
    /// in this set ends the reply — counted, never fed (service.py:285-320).
    stop_ids: Vec<u32>,
    /// A stop id was seen: the reply ended, no token may follow.
    stopped: bool,
    /// The first pass's figures when the reply continued after the thinking
    /// closed ([`ChatStream::continue_after_thinking_end`]): the last BDONE
    /// sums the tokens, ms, drafts and windows with them, and the prompt
    /// figures stay the first pass's.
    continued: Option<ContinuedFigures>,
    /// The reasoning since the last [`ChatStream::take_reasoning`], when the caller asked for it.
    reasoning: Option<String>,
}

/// The figures of the passes before this one, added up, kept when the reply
/// continued.
struct ContinuedFigures {
    /// The reply's count when this pass began: the earlier passes' tokens
    /// with the end token taken out (a stop BDONE) or all of them (a length
    /// one), and the added ids counted in.
    tokens: i64,
    decode_ms: f64,
    drafts_accepted: i64,
    drafts_offered: i64,
    windows: i64,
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
        // service_core.py:269-273: stop_ids = the dialect's stop_texts, each
        // encoded as a special token; the Qwen dialect stops on ("<|im_end|>",
        // "<|endoftext|>") (qwen.py:24). A text the vocabulary lacks yields
        // no id, as encode() would yield none.
        let stop_ids: Vec<u32> = [b"<|im_end|>".as_slice(), b"<|endoftext|>".as_slice()]
            .into_iter()
            .filter_map(|tag| scan_tag(tok, tag))
            .collect();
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
            prompt_reused: None,
            done_stats: None,
            stop_ids,
            stopped: false,
            continued: None,
            reasoning: None,
        }
    }

    /// Build a stream for the real slot protocol: the request plus what the
    /// engine reported about the prompt before the first BT line — the
    /// "PROMPT <handle> <ntok>" reply and the "REUSED <n>" line of the run
    /// (oracle-2 stdout.log; the pairing tool records both per pair).
    /// Feeding the PROMPT/RESUME/REUSED lines to [`ChatStream::line`] sets
    /// the same figures from the engine's own words.
    pub fn with_prompt_info(
        tok: &'a Tokenizer,
        request: &Value,
        info: PromptInfo,
        model_name: &str,
    ) -> Self {
        let mut stream =
            Self::with_tokenizer(tok, request, info.ntok, model_name);
        stream.prompt_reused = Some(info.reused as i64);
        stream
    }

    /// Feed one engine line (`T <id>`, `DONE`, or the real protocol's
    /// `BT <slot> <id>...`, `BP ...`, `BDONE ...`); return the SSE bytes it
    /// produces (possibly more than one event).
    pub fn line(&mut self, engine_line: &str) -> Vec<u8> {
        assert!(!self.done, "engine-wire: line() after the DONE line: {engine_line:?}");
        let mut out: Vec<u8> = Vec::new();
        if let Some(rest) = engine_line.strip_prefix("T ") {
            let id: u32 = rest.trim().parse().unwrap_or_else(|e| {
                panic!("engine-wire: T line {engine_line:?}: {e}")
            });
            let events = self.push_token(id).unwrap_or_default();
            self.push_events(&events, &mut out);
            return out;
        }
        if let Some(rest) = engine_line.strip_prefix("DONE") {
            // The second pass's DONE adds nothing: the prompt figures are the
            // first pass's (the reply continued after an ended thinking).
            if self.continued.is_some() {
                return out;
            }
            // The real slot protocol's prompt-phase DONE (generated == 0,
            // 17 words): the prompt figures the BDONE line's timings needs
            // (service_core.py:156-181); it yields no chunk — the service's
            // token loop is still running. The fake engine's DONE (recorded
            // by tests/recorded_sse.rs) generates the whole reply
            // (generated > 0, 5 words) and ends the stream there.
            let f: Vec<&str> = rest.split_whitespace().collect();
            if f.first() == Some(&"0") && f.len() >= 17 {
                self.done_stats = Some(DoneStats {
                    prompt_ms: f[2]
                        .parse()
                        .unwrap_or_else(|e| panic!("engine-wire: DONE prompt_ms {:?}: {e}", f[2])),
                    prompt_read: f[13]
                        .parse()
                        .unwrap_or_else(|e| panic!("engine-wire: DONE prompt_read {:?}: {e}", f[13])),
                    read_ms: Some(
                        f[16]
                            .parse()
                            .unwrap_or_else(|e| panic!("engine-wire: DONE read_ms {:?}: {e}", f[16])),
                    ),
                });
                return out;
            }
            self.push_done(rest, &mut out);
            return out;
        }
        if let Some(rest) = engine_line.strip_prefix("BT ") {
            // BT <slot> <id> <id>...: one slot (0), many ids per line. Every
            // id is a token of the reply exactly like a T line; the ids are
            // fed in order, and the block's id count equals the BDONE n (the
            // pairing tool checks it over all 139 recordings).
            let mut words = rest.split_whitespace();
            let slot: u32 = words
                .next()
                .and_then(|w| w.parse().ok())
                .unwrap_or_else(|| panic!("engine-wire: BT line without a slot: {engine_line:?}"));
            assert_eq!(slot, 0, "engine-wire: BT line for slot {slot}, only slot 0 exists: {engine_line:?}");
            let mut events: Vec<Event> = Vec::new();
            for word in words {
                let id: u32 = word
                    .parse()
                    .unwrap_or_else(|e| panic!("engine-wire: BT line {engine_line:?}: {e}"));
                // service.py:285-320: a stop id ends the reply (counted,
                // never fed); the engine stops generating there too, so no
                // token follows it — the stop id is the last token of all
                // 129 oracle-2 replies.
                match self.push_token(id) {
                    Some(ev) => events.extend(ev),
                    None => break,
                }
            }
            self.push_events(&events, &mut out);
            return out;
        }
        if engine_line.starts_with("BP ") || engine_line == "BP" {
            // BP lines: engine prompt-batch telemetry; they carry no reply
            // token and Basalt turns them into no SSE chunk (STEP 4 confirms).
            return out;
        }
        // The real protocol's run lines around the block (the pairing tool
        // records them per pair): the PROMPT reply carries the prompt's token
        // count, RESUME/REUSED the prefix the slot already held — the same
        // figures with_prompt_info sets up front. PMATCH/BADM and the
        // PP/PL/BWAIT/YIELDED diagnostics carry nothing the body needs.
        if let Some(rest) = engine_line.strip_prefix("PROMPT ") {
            let ntok: usize = rest
                .split_whitespace()
                .nth(1)
                .and_then(|w| w.parse().ok())
                .unwrap_or_else(|| panic!("engine-wire: PROMPT reply without ntok: {engine_line:?}"));
            self.prompt_token_count = ntok;
            return out;
        }
        if let Some(rest) = engine_line.strip_prefix("RESUME ") {
            // The second pass's RESUME adds nothing: the prompt figures are
            // the first pass's (the reply continued after the thinking
            // closed).
            if self.continued.is_some() {
                return out;
            }
            // "RESUME <reused> <prompt> <cap>": the reused count is the first
            // word after the prefix.
            let reused: i64 = rest
                .split_whitespace()
                .next()
                .and_then(|w| w.parse().ok())
                .unwrap_or_else(|| panic!("engine-wire: RESUME line without reused: {engine_line:?}"));
            self.prompt_reused = Some(reused);
            return out;
        }
        if let Some(rest) = engine_line.strip_prefix("REUSED ") {
            if self.continued.is_some() {
                return out;
            }
            let reused: i64 = rest
                .split_whitespace()
                .next()
                .and_then(|w| w.parse().ok())
                .unwrap_or_else(|| panic!("engine-wire: REUSED line without count: {engine_line:?}"));
            self.prompt_reused = Some(reused);
            return out;
        }
        if engine_line.starts_with("PMATCH ")
            || engine_line.starts_with("BADM ")
            || engine_line.starts_with("PP ")
            || engine_line.starts_with("PL ")
            || engine_line.starts_with("BWAIT ")
            || engine_line.starts_with("YIELDED ")
        {
            return out;
        }
        if let Some(rest) = engine_line.strip_prefix("BDONE") {
            self.push_bdone(rest, &mut out);
            return out;
        }
        panic!("engine-wire: unexpected engine line {engine_line:?}");
    }

    /// Whether this BDONE line says stop and the reply is still inside the
    /// reasoning with nothing held back: the model ended its reply inside
    /// `<think>` (service.py:297-300: the parser is in the reasoning state
    /// with nothing in its buffer and nothing pending). The caller may then
    /// close the thinking and let the model go on
    /// ([`ChatStream::continue_after_thinking_end`]), once per request; the
    /// driver makes that once decision.
    pub fn bdone_stops_inside_thinking(&self, bdone: &str) -> bool {
        // The whole line: BDONE <slot> <n> <finish> <ms> <drafts accepted> ...
        let words: Vec<&str> = bdone.split_whitespace().collect();
        words.len() >= 4
            && words[3] == "stop"
            && self.parser.in_reasoning_holding_nothing()
    }

    /// Whether the reply is inside the reasoning with nothing held back,
    /// whatever the BDONE's finish word: the ended-in-thinking check asks it
    /// with a stop BDONE ([`ChatStream::bdone_stops_inside_thinking`]), and
    /// the budget wrap asks it with a length one to choose its text.
    pub fn in_reasoning_holding_nothing(&self) -> bool {
        self.parser.in_reasoning_holding_nothing()
    }

    /// Whether the reply is inside the reasoning, whatever it holds back.
    pub fn in_reasoning(&self) -> bool {
        self.parser.in_reasoning()
    }

    /// Keep the reasoning's text from here on, for [`ChatStream::take_reasoning`].
    pub fn keep_reasoning(&mut self) {
        self.reasoning = Some(String::new());
    }

    /// The reasoning since the last call; empty when it is not kept.
    pub fn take_reasoning(&mut self) -> String {
        self.reasoning.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Continue the reply after the thinking closed: the end token leaves the
    /// count, `ids` — the ids the engine's MORE line answered with, the text
    /// added to the prompt, the closing `</think>` — are fed as reply tokens,
    /// and the first pass's figures are kept for the sums the last BDONE
    /// makes. Returns the SSE bytes the added ids produce. From here the
    /// second pass's RESUME, DONE and BADM lines add nothing to the stream,
    /// and the last BDONE's tokens, ms, drafts and windows are the sums of
    /// both passes while the prompt figures stay the first pass's.
    ///
    /// Two BDONEs open this: a stop inside the reasoning
    /// ([`ChatStream::bdone_stops_inside_thinking`]) and a length run the
    /// thinking budget or the end of a slice clipped (the driver decides which
    /// and what to add). The stop case drops the end token from the count; the
    /// length case has no end token, so no token leaves it. A reply may go on
    /// any number of times: the figures of every pass add up.
    pub fn continue_after_thinking_end(&mut self, bdone: &str, ids: &[u32]) -> Vec<u8> {
        // The whole line: BDONE <slot> <n> <finish> <ms> <drafts accepted> <draft_n> <windows> ...
        let words: Vec<&str> = bdone.split_whitespace().collect();
        assert!(
            words.len() >= 8,
            "engine-wire: BDONE line without its figures: {bdone:?}"
        );
        // The finish word opens the continuation: a stop inside the reasoning
        // or a length the budget clipped.
        assert!(
            words[3] == "stop" || words[3] == "length",
            "engine-wire: continued a reply whose BDONE is neither stop nor length: {bdone:?}"
        );
        if words[3] == "stop" {
            assert!(
                self.parser.in_reasoning_holding_nothing(),
                "engine-wire: continued a reply whose BDONE did not stop inside the reasoning: {bdone:?}"
            );
        }
        let decode_ms: f64 = words[4]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE ms {:?}: {e}", words[4]));
        let drafts_accepted: i64 = words[5]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE drafts_accepted {:?}: {e}", words[5]));
        let drafts_offered: i64 = words[6]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE draft_n {:?}: {e}", words[6]));
        let windows: i64 = words[7]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE decode_windows {:?}: {e}", words[7]));
        if words[3] == "stop" {
            // The end token was counted when its BT line came: it is not part
            // of the reply, it leaves the count, and the stop flag leaves
            // with it. The length case has no end token: no token leaves the
            // count.
            self.n = self.n.saturating_sub(1);
            self.stopped = false;
        }
        // The added ids are reply tokens: the parser sees the closing
        // </think> (which emits no event of its own) and every count moves
        // with them.
        let mut out: Vec<u8> = Vec::new();
        for &id in ids {
            let events = self.push_token(id).unwrap_or_default();
            self.push_events(&events, &mut out);
        }
        let before = self.continued.take();
        let sum = |of: fn(&ContinuedFigures) -> i64, now: i64| before.as_ref().map_or(0, of) + now;
        self.continued = Some(ContinuedFigures {
            tokens: self.n as i64,
            decode_ms: before.as_ref().map_or(0.0, |b| b.decode_ms) + decode_ms,
            drafts_accepted: sum(|b| b.drafts_accepted, drafts_accepted),
            drafts_offered: sum(|b| b.drafts_offered, drafts_offered),
            windows: sum(|b| b.windows, windows),
        });
        out
    }

    /// One reply token: count it, scan for the `</think>` boundary, feed the
    /// parser. Returns None when the token is a stop id (service.py:285-320:
    /// counted, never fed, the reply ends). Shared by the `T <id>` and
    /// `BT <slot> <id>...` lines.
    fn push_token(&mut self, id: u32) -> Option<Vec<Event>> {
        assert!(
            !self.stopped,
            "engine-wire: a reply token arrived after the stop id: {id}"
        );
        self.n += 1;
        if self.stop_ids.contains(&id) {
            // service.py:285-320: the stop id ends the reply. The default
            // case counts it (n += 1 above), appends it to raw_ids and
            // breaks: finish "stop", and the token never reaches the parser
            // or the detokenizer, so it yields no chunk. The three special
            // cases un-count it (n -= 1): the thinking end, a block-dialect
            // reopen, a quoted marker. None occurred in oracle-2 —
            // completion_tokens equals the BDONE n in all 129 pairs, and the
            // stop id is the last token of every reply — so ChatStream keeps
            // the counted default (notes-e4b2.md STEP 4).
            self.stopped = true;
            return None;
        }
        // service.py:312 counts the token as thinking before feeding it:
        // the state is Reasoning until the first `</think>` (which emits
        // no event), so that token's index is reasoning_tokens.
        if self.thinking && self.reasoning_n.is_none() && self.think_close_id == Some(id) {
            self.reasoning_n = Some(self.n);
        }
        Some(self.parser.push(id))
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
            if let (Event::Reasoning(t), Some(kept)) = (ev, self.reasoning.as_mut()) {
                kept.push_str(t);
            }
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
        let timings =
            self.timings_json(generated, prompt_ms, decode_ms, drafts, prompt_read, read_ms, None);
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

    /// The BDONE line: the real protocol's closing line,
    /// `BDONE <slot> <n> <finish> <ms> <drafts_accepted> <draft_n>
    /// <decode_windows> ...`. Same closing shape as the fake DONE line: the
    /// parser's closing events, the finish chunk, the usage chunk when asked
    /// for, then `data: [DONE]` (handler_chat.py:71). Field meanings are
    /// pinned against the recordings in scratch/e4/notes-e4b2.md (STEP 4).
    fn push_bdone(&mut self, rest: &str, out: &mut Vec<u8>) {
        self.done = true;
        let f: Vec<&str> = rest.split_whitespace().collect();
        if f.len() < 8 {
            panic!("engine-wire: BDONE line without its figures: {rest:?}");
        }
        let _slot: u32 = f[0]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE slot {:?}: {e}", f[0]));
        let n: i64 = f[1]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE n {:?}: {e}", f[1]));
        let finish_word = f[2];
        let decode_ms: f64 = f[3]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE ms {:?}: {e}", f[3]));
        let drafts_accepted: i64 = f[4]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE drafts_accepted {:?}: {e}", f[4]));
        let drafts_offered: i64 = f[5]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE draft_n {:?}: {e}", f[5]));
        let windows: i64 = f[6]
            .parse()
            .unwrap_or_else(|e| panic!("engine-wire: BDONE decode_windows {:?}: {e}", f[6]));
        // The count check: without a continuation the line's n is the reply's
        // whole count; with one the line carries the second pass's count and
        // the first pass's — kept when the reply continued — stands beside it.
        let pass1 = self.continued.take();
        let expected = match &pass1 {
            Some(pass1) => self.n as i64 - pass1.tokens,
            None => self.n as i64,
        };
        if n != expected {
            panic!(
                "engine-wire: BDONE n={n} but {expected} reply tokens fed in the BT lines"
            );
        }
        // The last BDONE's figures: the sums of both passes when the reply
        // continued, this pass's alone otherwise. The prompt figures — the
        // prompt-phase DONE's stats, prompt_reused and the prompt's token
        // count — stay the first pass's (the second pass's lines add nothing).
        let (decode_ms, drafts_accepted, drafts_offered, windows) = match &pass1 {
            Some(pass1) => (
                pass1.decode_ms + decode_ms,
                pass1.drafts_accepted + drafts_accepted,
                pass1.drafts_offered + drafts_offered,
                pass1.windows + windows,
            ),
            None => (decode_ms, drafts_accepted, drafts_offered, windows),
        };
        let stats = self.done_stats.take().unwrap_or_else(|| {
            panic!("engine-wire: BDONE line without the block's prompt-phase DONE line")
        });
        // "length" caps the parser: a call the cap cut is dropped, not sent
        // as text (the DONE line's rule, service.py:582). finish_reason
        // (openai.py:52-55): "length" stays, everything else reads "stop";
        // the done branch (openai.py:148-150) upgrades to "tool_calls" only
        // when every announced call finished and the engine said "stop".
        let capped = finish_word == "length";
        let finish_events = self.parser.finish(capped);
        self.push_events(&finish_events, out);

        let usage = self.usage_json(self.prompt_reused);
        let drafts = Some((
            drafts_accepted,
            drafts_offered,
            self.prompt_reused.unwrap_or(0),
        ));
        // decode_windows/decode_window_tokens (service_finish.py:141 →
        // service_core.py:176-178): the slot's draft windows and the tokens
        // they span; the keys appear only when windows is nonzero, as in all
        // 129 oracle-2 pairs. prompt_ms/read_ms come from the block's
        // prompt-phase DONE line (service_core.py:163-165).
        let win = if windows != 0 { Some((windows, self.n as i64)) } else { None };
        let timings = self.timings_json(
            self.n as i64,
            stats.prompt_ms,
            decode_ms,
            drafts,
            stats.prompt_read,
            stats.read_ms,
            win,
        );
        let whole = self.calls > 0 && self.announced.iter().all(|b| *b);
        let finish_reason = if capped {
            "length"
        } else if whole && finish_word == "stop" {
            "tool_calls"
        } else {
            "stop"
        };
        let last = self.final_chunk(
            finish_reason,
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
    /// `windows` is the BDONE line's decode_windows figure with the block's n
    /// as its token span (service_finish.py:141); None on the fake engine,
    /// whose replies carry no decode_windows keys. One argument per timings
    /// dict input (service_core.py:156-181): the count stays beside its figure.
    #[allow(clippy::too_many_arguments)]
    fn timings_json(
        &self,
        generated: i64,
        prompt_ms_raw: f64,
        decode_ms_raw: f64,
        drafts: Option<(i64, i64, i64)>,
        prompt_read: i64,
        read_ms: Option<f64>,
        windows: Option<(i64, i64)>,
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
        // decode_windows/decode_window_tokens: the keys only when windows is
        // nonzero (service_core.py:176-178).
        if let Some((windows, window_tokens)) = windows {
            s.push_str(&format!(
                ", \"decode_windows\": {windows}, \"decode_window_tokens\": {window_tokens}"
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
/// recordings all carry a reasoning_effort, so thinking is on in every one;
/// oracle-2 adds the off side: 124 pairs with "high" (thinking on) and 5 with
/// "off" (thinking off, reasoning_tokens 0).
fn thinking_on(request: &Value) -> bool {
    // skip_thought (dsh-rs's own field, not Basalt's): exactly true means the
    // reply is plain text from its first token; it wins before any other
    // field is read. Any other value, or no field, changes nothing.
    if request.get("skip_thought") == Some(&Value::Bool(true)) {
        return false;
    }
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
    // The real recordings carry "high" (thinking on, reasoning_tokens > 0 in
    // all 124) and "off" (thinking off, reasoning_tokens 0 in all 5); which
    // words turn thinking off is pinned against the source in STEP 4
    // (notes-e4b2.md).
    if request
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .is_some_and(|s| s == "none" || s == "off")
    {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // skip_thought (dsh-rs's own field): exactly true means the reply is
    // plain text from its first token; it wins before any other field is
    // read. Every other value is ignored.
    #[test]
    fn skip_thought() {
        for eff in ["low", "high"] {
            let req = json!({"reasoning_effort": eff, "skip_thought": true});
            assert!(!thinking_on(&req), "{eff}");
        }
        // Not exactly true: today's behaviour.
        assert!(thinking_on(&json!({"reasoning_effort": "low", "skip_thought": false})));
        assert!(thinking_on(&json!({"reasoning_effort": "high", "skip_thought": "true"})));
    }
}
