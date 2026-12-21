//! Piece E3a of the dsh-rs engine: turn the token ids Qwen4 writes into reply events
//! (reasoning, text, finished tool calls) while the tokens arrive, identical to
//! Basalt 0.9.0's Qwen4 output parser for the E3a subset.
//!
//! The pipeline is one token at a time, like Basalt's `Detokenizer` + output parser:
//!
//! - [`ReplyParser::new`] scans the vocabulary for the four control tags (`<think>`,
//!   `</think>`, `<tool_call>`, `</tool_call>`), by their raw bytes, and reads the tool
//!   schemas. A vocabulary without one of the tags, or a tool whose `parameters` use
//!   `oneOf`/`anyOf`/`allOf`/`$ref` anywhere, is an error.
//! - [`ReplyParser::push`] takes one token id and returns the events it produced:
//!   the token's bytes are decoded incrementally (an incomplete UTF-8 tail is held; at a
//!   control token it is flushed as a single U+FFFD, never at [`ReplyParser::finish`]),
//!   then the text (or the control action) runs through the state machine.
//! - [`ReplyParser::finish`] ends the reply: a pending `<tool_call>` rest resolves as
//!   plain text, a call in progress is parsed when its name and a function close are
//!   there and dropped otherwise (`capped` decides the unannounced case).
//!
//! States: `Reasoning` (initial when `thinking`), `Content`, `Call`. `think_open` marks
//! the window where a call opened from reasoning: content events are reasoning until
//! `</think>` closes it. `lead` strips leading newlines from the first content after a
//! call ends.
//!
//! A `<tool_call>` mark at the start of a line (outside a code fence) opens a *pending*
//! window: the following text is held until it starts with `<function=` (the call opens,
//! the held text becomes the call body), is a proper prefix of `<function=` (hold more),
//! or anything else (the mark plus the rest is emitted as reasoning text). Any control
//! token while pending resolves the window as plain text first.
//!
//! Tool calls are parsed when complete: `</tool_call>` in the call state, or `finish`.
//! A body that does not parse is emitted as tagged text (`<tool_call>` + body +
//! `</tool_call>`), except at `finish` with an announced name and a function close,
//! which yields a tool call with empty arguments. Parameter values are decoded against
//! the tool schema: a `string` property takes the value as-is; a typed or unknown
//! property takes the JSON parse of the value when it parses and the raw string when it
//! does not. Duplicate keys: last wins.
//!
//! Not here (E3c): `ToolStart`/`ToolArgs` streaming events, the streaming parameter
//! scan (`_param_end_info`), and stop tokens (E4's job).

use engine_tokenizer::Tokenizer;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::io::Read;

const TAG_THINK_OPEN: &str = "<think>";
const TAG_THINK_CLOSE: &str = "</think>";
const TAG_CALL_OPEN: &str = "<tool_call>";
const TAG_CALL_CLOSE: &str = "</tool_call>";
const FUNC_OPEN: &str = "<function=";
const PARAM_OPEN: &str = "<parameter=";
const PARAM_CLOSE: &str = "</parameter>";
const FUNC_CLOSE: &str = "</function>";

/// The scan state within a call body (Basalt's `ss`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Inactive,
    Name,
    Between,
    Str,
    Raw,
    Done,
}

/// Schema keywords E3a rejects: the parser has no union variants to resolve.
const FORBIDDEN: [&str; 4] = ["oneOf", "anyOf", "allOf", "$ref"];

/// Scan far enough for any Qwen4 vocabulary (the real one stops near 248k); the scan
/// stops early once all four tags are found.
const ID_SCAN_MAX: u32 = 1 << 21;

/// One event of a reply, in arrival order.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Reasoning(String),
    Text(String),
    /// A tool call opened: the name is announced, `id` is a fresh call id.
    ToolStart { name: String, id: String },
    /// A chunk of the tool call's JSON arguments text, streamed as the scan confirms it.
    ToolArgs(String),
    ToolCall {
        name: String,
        arguments: Value,
    },
}

#[derive(Debug)]
pub enum ReplyError {
    /// The vocabulary has no token whose bytes spell the control tag.
    MissingControlTag(&'static str),
    /// A tool's parameters use a schema keyword this parser cannot resolve.
    ForbiddenSchema { tool: String, keyword: &'static str },
}

impl std::fmt::Display for ReplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingControlTag(tag) => write!(f, "the vocabulary has no literal token for {tag:?}"),
            Self::ForbiddenSchema { tool, keyword } => {
                write!(f, "tool {tool:?} uses {keyword} in its parameters")
            }
        }
    }
}

impl std::error::Error for ReplyError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Reasoning,
    Content,
    Call,
}

/// The reply state machine. One per reply; [`ReplyParser::push`] feeds it token ids.
pub struct ReplyParser<'a> {
    tok: &'a Tokenizer,
    id_think_open: u32,
    id_think_close: u32,
    id_call_open: u32,
    id_call_close: u32,
    state: State,
    /// The window after a call opened from reasoning: content events are reasoning.
    think_open: bool,
    /// Set after a call ends: content strips leading newlines while it holds.
    lead: bool,
    /// The held rest of a pending `<tool_call>` mark (None: not pending).
    pending: Option<String>,
    /// The call body, accumulated in the call state.
    body: String,
    /// Held incomplete UTF-8 tail bytes, flushed as one U+FFFD at the next control token.
    held: Vec<u8>,
    /// Line and fence tracking for the pending-open check.
    tracker: Tracker,
    /// Tool name -> parameter name -> JSON type.
    tools: HashMap<String, HashMap<String, String>>,
    // --- E3c call scan state ---
    ss: ScanState,
    /// Scan position in body (bytes consumed by the scan).
    sp: usize,
    /// Announced call name and id (set when the Name state finds `>`).
    scall_name: Option<String>,
    scall_id: Option<String>,
    /// Whether this is the first parameter (for the comma prefix).
    sfirst: bool,
    /// Value start position in body (Str/Raw states).
    svstart: usize,
    /// Current parameter name (Str/Raw states).
    spname: String,
    /// Whether the current parameter is a string type.
    s_is_str: bool,
    /// A string value closed and its closing quote is not emitted yet: Basalt joins it to
    /// the next chunk (`","name":"` or the final `"}`), never emits it alone.
    squote_pending: bool,
    /// A raw (non-string) value closed and its JSON text is not emitted yet: Basalt joins
    /// it to the next chunk (`260,"limit":` or the final `200}`), never emits it alone.
    sraw_pending: Option<String>,
    /// Whether end_call appended the call-close tag to the scan view. Basalt appends it as a
    /// single non-`>` mark, so the appended tag's own `>` must never terminate a name.
    call_close_appended: bool,
}

impl ReplyParser<'_> {
    /// Build a parser. `tools` is the list of tool schemas (each `{"function": ...}` or
    /// the function object itself); nameless entries are skipped, and a `parameters`
    /// schema using `oneOf`/`anyOf`/`allOf`/`$ref` anywhere is an error.
    pub fn new<'a>(
        tok: &'a Tokenizer,
        thinking: bool,
        tools: &[Value],
    ) -> Result<ReplyParser<'a>, ReplyError> {
        let [id_think_open, id_think_close, id_call_open, id_call_close] = scan_control_ids(tok)?;
        let mut tool_map: HashMap<String, HashMap<String, String>> = HashMap::new();
        for entry in tools {
            let func = entry.get("function").unwrap_or(entry);
            let Some(name) = func.get("name").and_then(Value::as_str) else {
                continue; // nameless: unreachable through a name lookup
            };
            let params = func.get("parameters");
            if let Some(p) = params {
                if let Some(keyword) = find_forbidden(p) {
                    return Err(ReplyError::ForbiddenSchema {
                        tool: name.to_string(),
                        keyword,
                    });
                }
            }
            tool_map.insert(name.to_string(), params.map(properties_of).unwrap_or_default());
        }
        Ok(ReplyParser {
            tok,
            id_think_open,
            id_think_close,
            id_call_open,
            id_call_close,
            state: if thinking { State::Reasoning } else { State::Content },
            think_open: false,
            lead: false,
            pending: None,
            body: String::new(),
            held: Vec::new(),
            tracker: Tracker::new(),
            tools: tool_map,
            ss: ScanState::Inactive,
            sp: 0,
            scall_name: None,
            scall_id: None,
            sfirst: false,
            svstart: 0,
            spname: String::new(),
            s_is_str: false,
            squote_pending: false,
            sraw_pending: None,
            call_close_appended: false,
        })
    }

    /// Feed one token id; return the events it produced. An unknown id (outside the
    /// vocabulary) produces nothing, like Basalt's detokenizer.
    pub fn push(&mut self, id: u32) -> Vec<Event> {
        let mut events = Vec::new();
        let control = if id == self.id_think_open {
            Some(TAG_THINK_OPEN)
        } else if id == self.id_think_close {
            Some(TAG_THINK_CLOSE)
        } else if id == self.id_call_open {
            Some(TAG_CALL_OPEN)
        } else if id == self.id_call_close {
            Some(TAG_CALL_CLOSE)
        } else {
            None
        };
        if let Some(tag) = control {
            // A split character held from earlier tokens flushes as text first.
            if !self.held.is_empty() {
                self.held.clear();
                self.feed_text("\u{FFFD}", &mut events);
            }
            self.control(tag, &mut events);
        } else if let Some(bytes) = self.tok.token_bytes(id) {
            let text = decode_utf8_inc(&mut self.held, bytes);
            if !text.is_empty() {
                self.feed_text(&text, &mut events);
            }
        }
        events
    }

    /// End the reply. `capped` marks a reply cut by the token limit. Held UTF-8 bytes
    /// are never flushed here (Basalt has no final decode): they are lost.
    pub fn finish(&mut self, capped: bool) -> Vec<Event> {
        let mut events = Vec::new();
        // A pending rest resolves as plain text at the end.
        if let Some(rest) = self.pending.take() {
            events.push(self.marked_event(TAG_CALL_OPEN, &rest));
        }
        if self.state == State::Call {
            // E3c: final scan on the body (no close tag appended).
            self.call_close_appended = false;
            self.scan(true, &mut events);
            if self.scall_name.is_some() && self.ss != ScanState::Done {
                // End of output with an unfinished call: Basalt still emits the pending
                // closer -- a raw value's JSON or a string value's quote -- never a `}`.
                // A value still in progress (Str/Raw, never confirmed) emits nothing.
                if let Some(raw) = self.sraw_pending.take() {
                    events.push(Event::ToolArgs(raw));
                }
                if self.squote_pending {
                    self.squote_pending = false;
                    events.push(Event::ToolArgs("\"".to_string()));
                }
            }
            // Announced and scan reached Done: parse for the ToolCall event.
            if let Some(name) = self.scall_name.as_ref() {
                if self.ss == ScanState::Done {
                    match parse_tool_call(&self.body, &self.tools) {
                        Ok((parsed, args)) => events.push(Event::ToolCall {
                            name: parsed,
                            arguments: args,
                        }),
                        Err(()) => events.push(Event::ToolCall {
                            name: name.clone(),
                            arguments: Value::Object(Map::new()),
                        }),
                    }
                }
            }
            // Announced but not Done: dropped (unfinished scan, like Basalt).
            // Not announced and capped: dropped.
            // Not announced and not capped: text fallback.
            if self.scall_name.is_none() && !capped {
                events.push(Event::Text(format!("{TAG_CALL_OPEN}{}", self.body)));
            }
            self.body.clear();
            self.reset_scan();
            self.state = State::Content;
            self.tracker.reset();
        }
        // Reasoning and content text was already emitted as it arrived; nothing to flush.
        events
    }

    /// Reasoning-kind events: the reasoning state, or the content window after a call
    /// opened from reasoning.
    fn kind(&self) -> bool {
        self.state == State::Reasoning || self.think_open
    }

    fn marked_event(&self, mark: &str, rest: &str) -> Event {
        let mut s = String::with_capacity(mark.len() + rest.len());
        s.push_str(mark);
        s.push_str(rest);
        if self.kind() {
            Event::Reasoning(s)
        } else {
            Event::Text(s)
        }
    }

    fn feed_text(&mut self, text: &str, events: &mut Vec<Event>) {
        if self.state == State::Call {
            self.body.push_str(text);
            self.call_close_appended = false;
            self.scan(false, events);
            return;
        }
        self.tracker.feed(text);
        if let Some(rest) = self.pending.as_mut() {
            rest.push_str(text);
            self.resolve_pending(events);
            return;
        }
        let mut t = text;
        if self.state == State::Content && self.lead {
            let stripped = t.trim_start_matches('\n');
            if !stripped.is_empty() {
                self.lead = false;
            }
            t = stripped;
        }
        if !t.is_empty() {
            events.push(self.kind_event(t));
        }
    }

    fn kind_event(&self, text: &str) -> Event {
        if self.kind() {
            Event::Reasoning(text.to_string())
        } else {
            Event::Text(text.to_string())
        }
    }

    /// A control token arrived. While pending, the token acts as non-prefix rest: the
    /// window resolves as plain text first, then the control acts.
    fn control(&mut self, tag: &'static str, events: &mut Vec<Event>) {
        if self.pending.is_some() {
            let rest = self.pending.take().unwrap_or_default();
            events.push(self.marked_event(TAG_CALL_OPEN, &rest));
        }
        match tag {
            TAG_THINK_OPEN => self.inert(tag, events),
            TAG_THINK_CLOSE => {
                if self.state == State::Reasoning || (self.state == State::Content && self.think_open)
                {
                    // Emitting Reasoning(buf): this port emits text as it arrives, so buf is empty.
                    self.state = State::Content;
                    self.think_open = false;
                    self.lead = false;
                    self.tracker.feed("\n");
                    self.tracker.reset_keep_fence();
                } else {
                    self.inert(tag, events);
                }
            }
            TAG_CALL_OPEN => {
                if self.state == State::Content && !self.think_open {
                    self.open_call(String::new(), false);
                } else if self.tracker.opens() {
                    // Marks never enter buf: only the line/fence state gates the window.
                    self.pending = Some(String::new());
                } else {
                    // Not at a line start (or inside a fence): literal text.
                    self.inert(TAG_CALL_OPEN, events);
                }
            }
            TAG_CALL_CLOSE => {
                if self.state == State::Call {
                    self.end_call(events);
                } else {
                    self.inert(tag, events);
                }
            }
            _ => unreachable!("control tags are the four constants"),
        }
    }

    /// A control token that is inert here: its literal tag text joins the event it lands
    /// in (the call body in the call state). Inert marks still track: the tag text is what
    /// the next line sees, so a `<think>` or a quoted `<tool_call>` counts as line text.
    fn inert(&mut self, tag: &'static str, events: &mut Vec<Event>) {
        if self.state == State::Call {
            self.body.push_str(tag);
        } else {
            self.tracker.feed(tag);
            events.push(self.kind_event(tag));
        }
    }

    /// The held rest of a pending `<tool_call>` grew: decide what it is.
    fn resolve_pending(&mut self, events: &mut Vec<Event>) {
        let Some(rest) = self.pending.take() else { return };
        let trimmed = rest.trim_start_matches(char::is_whitespace);
        if trimmed.starts_with(FUNC_OPEN) {
            self.open_call(trimmed.to_string(), true);
        } else if trimmed.len() < FUNC_OPEN.len() && FUNC_OPEN.starts_with(trimmed) {
            self.pending = Some(rest);
        } else {
            events.push(self.marked_event(TAG_CALL_OPEN, &rest));
        }
    }

    fn open_call(&mut self, body: String, from_reasoning: bool) {
        self.body = body;
        self.state = State::Call;
        self.think_open = from_reasoning;
        self.lead = false;
        self.tracker.reset();
        self.reset_scan();
        self.ss = ScanState::Name;
    }

    fn end_call(&mut self, events: &mut Vec<Event>) {
        // E3c: append TAG_CALL_CLOSE to the scan view, run the final scan, then close.
        self.body.push_str(TAG_CALL_CLOSE);
        self.call_close_appended = true;
        self.scan(true, events);
        self.close_scan(events);
        let body = std::mem::take(&mut self.body);
        let body = body.strip_suffix(TAG_CALL_CLOSE).unwrap_or(&body);
        match parse_tool_call(body, &self.tools) {
            Ok((name, args)) => events.push(Event::ToolCall {
                name,
                arguments: args,
            }),
            Err(()) => {
                let mut s =
                    String::with_capacity(TAG_CALL_OPEN.len() + body.len() + TAG_CALL_CLOSE.len());
                s.push_str(TAG_CALL_OPEN);
                s.push_str(body);
                s.push_str(TAG_CALL_CLOSE);
                events.push(if self.kind() {
                    Event::Reasoning(s)
                } else {
                    Event::Text(s)
                });
            }
        }
        self.reset_scan();
        self.state = State::Content;
        self.lead = true;
        self.tracker.reset();
    }

    // ─── E3c streaming scan ───────────────────────────────────────────────

    /// Run the streaming scan on `self.body`. Emits ToolStart/ToolArgs as confirmed.
    fn scan(&mut self, at_end: bool, events: &mut Vec<Event>) {
        loop {
            let progressed = match self.ss {
                ScanState::Inactive | ScanState::Done => false,
                ScanState::Name => self.scan_name(events),
                ScanState::Between => self.scan_between(events),
                ScanState::Str => self.scan_str(at_end, events),
                ScanState::Raw => self.scan_raw(at_end, events),
            };
            if !progressed {
                break;
            }
        }
    }

    /// Body index up to which structural `>` searches look. end_call appends the call-close tag
    /// for the scan; Basalt appends it as a single non-`>` mark, so the appended tag's own `>`
    /// must never terminate a parameter or function name.
    fn structural_scan_end(&self) -> usize {
        if self.call_close_appended {
            self.body.len().saturating_sub(TAG_CALL_CLOSE.len())
        } else {
            self.body.len()
        }
    }

    /// Name state: find `<function=NAME>` and emit ToolStart + ToolArgs("{").
    fn scan_name(&mut self, events: &mut Vec<Event>) -> bool {
        let rest = &self.body[self.sp..];
        let Some(pos) = rest.find(FUNC_OPEN) else {
            return false;
        };
        let after = &rest[pos + FUNC_OPEN.len()..];
        let Some(gt) = find_name_gt(after) else {
            return false;
        };
        let name = &after[..gt];
        let id = call_id();
        events.push(Event::ToolStart {
            name: name.to_string(),
            id: id.clone(),
        });
        events.push(Event::ToolArgs("{".to_string()));
        self.scall_name = Some(name.to_string());
        self.scall_id = Some(id);
        self.sfirst = true;
        self.sp += pos + FUNC_OPEN.len() + gt + 1;
        self.ss = ScanState::Between;
        true
    }

    /// Between state: recognize the next `<parameter=` or `</function>` only at the start of the
    /// rest. Basalt lstrips and checks the prefix; it never skips ahead over junk, so a stray
    /// close or prose leaves the scan waiting.
    fn scan_between(&mut self, events: &mut Vec<Event>) -> bool {
        // Consume leading whitespace, then require a structural element at the start.
        let mut i = self.sp;
        let blen = self.body.len();
        while i < blen && self.body.as_bytes()[i].is_ascii_whitespace() {
            i += 1;
        }
        self.sp = i;

        let rest = &self.body[self.sp..];
        if let Some(after_open) = rest.strip_prefix(PARAM_OPEN) {
            let after_start = self.sp + PARAM_OPEN.len();
            // The call-close tag end_call appends must not lend its `>` to a parameter
            // name: Basalt appends it as a single non-`>` mark.
            let limit = self.structural_scan_end().saturating_sub(after_start);
            let Some(gt) = after_open[..limit.min(after_open.len())].find('>') else {
                return false; // wait for the closing >
            };
            let pname = &after_open[..gt];
            let is_str = self.is_string_prop(pname);
            // Emit key chunk: [,] "pname": ["]
            let mut chunk = String::with_capacity(pname.len() + 8);
            // A closed raw value's JSON joins this chunk, never stands alone.
            if let Some(raw) = self.sraw_pending.take() {
                chunk.push_str(&raw);
            }
            // A closed string value's quote joins this chunk, never stands alone.
            if self.squote_pending {
                chunk.push('"');
                self.squote_pending = false;
            }
            if !self.sfirst {
                chunk.push(',');
            }
            chunk.push('"');
            chunk.push_str(&json_escape_inner(pname));
            chunk.push('"');
            chunk.push(':');
            if is_str {
                chunk.push('"');
            }
            events.push(Event::ToolArgs(chunk));
            self.sfirst = false;
            self.sp += PARAM_OPEN.len() + gt + 1;
            self.svstart = self.sp;
            self.spname = pname.to_string();
            self.s_is_str = is_str;
            self.ss = if is_str { ScanState::Str } else { ScanState::Raw };
            true
        } else if rest.starts_with(FUNC_CLOSE) {
            // The last value's closer joins this `}` in one chunk: a raw value's JSON,
            // then a string value's quote (`200}` / `"}`), then the `}`.
            let mut chunk = String::new();
            if let Some(raw) = self.sraw_pending.take() {
                chunk.push_str(&raw);
            }
            if self.squote_pending {
                chunk.push('"');
                self.squote_pending = false;
            }
            chunk.push('}');
            events.push(Event::ToolArgs(chunk));
            self.sp += FUNC_CLOSE.len();
            self.ss = ScanState::Done;
            true
        } else {
            false // a tag still arriving, or junk before the next element: wait
        }
    }

    /// Str state: stream a string parameter value with holdback, or close it.
    fn scan_str(&mut self, at_end: bool, events: &mut Vec<Event>) -> bool {
        // Structural check: look for a confirmed </parameter> in the value region.
        if let Some(at) = self.find_structural_param_close(at_end) {
            // Confirmed: emit unstreamed tail + closing quote.
            let value_end = self.svstart + at;
            let value = &self.body[self.svstart..value_end];
            let trimmed = trim_value_newlines(value);
            // How much of trimmed has been streamed?
            let leading_skip = if value.starts_with('\n') { 1 } else { 0 };
            let emitted = self.sp.saturating_sub(self.svstart + leading_skip);
            let emitted = emitted.min(trimmed.len());
            if emitted < trimmed.len() {
                let tail = &trimmed[emitted..];
                events.push(Event::ToolArgs(json_escape_inner(tail)));
            }
            // The closing quote is not emitted alone: it joins the next key chunk or `"}`.
            self.squote_pending = true;
            self.sp = value_end + PARAM_CLOSE.len();
            self.ss = ScanState::Between;
            return true;
        }

        // Streaming path: emit unstreamed text minus holdback.
        let unstreamed = &self.body[self.sp..];
        let mut offset = 0usize;

        // Skip leading newline at value start (not part of the trimmed value).
        if self.sp == self.svstart && unstreamed.starts_with('\n') {
            offset = 1;
        }

        // Holdback: trailing proper prefix of </parameter> (up to 11 chars).
        let available = &unstreamed[offset..];
        let hold = hold_param_close(available);

        // Holdback: a complete </parameter> at the end that is not yet confirmed structural.
        let full_close_hold = if !at_end && available.ends_with(PARAM_CLOSE) {
            PARAM_CLOSE.len()
        } else {
            0
        };

        // Holdback: don't stream past an unresolved </parameter> (Basalt's end == -2).
        // Also hold the \n right before it (will be trimmed at close).
        let wait_limit = if !at_end {
            find_stream_hold(available, self.current_param_span(), &self.spname).map(|w| {
                if w > 0 && available.as_bytes()[w - 1] == b'\n' {
                    w - 1
                } else {
                    w
                }
            })
        } else {
            None
        };

        let effective_hold = hold + full_close_hold;
        // Holdback: trailing newline before the holdback (might be trimmed before close).
        let mut trail_nl_hold = 0usize;
        if !at_end {
            let check = if effective_hold > 0 {
                &available[..available.len() - effective_hold]
            } else {
                available
            };
            if check.ends_with('\n') {
                trail_nl_hold = 1;
            }
        }

        let mut safe = available.len().saturating_sub(effective_hold + trail_nl_hold);
        // Don't stream past an unresolved </parameter>.
        if let Some(wait_at) = wait_limit {
            safe = safe.min(wait_at);
        }
        if safe > 0 {
            let text = &available[..safe];
            events.push(Event::ToolArgs(json_escape_inner(text)));
            self.sp += offset + safe;
        } else if offset > 0 {
            self.sp += offset;
        }
        false // no state change; wait for more text or structural close
    }

    /// Raw state: wait for a confirmed </parameter>, then emit the decoded value.
    fn scan_raw(&mut self, at_end: bool, _events: &mut Vec<Event>) -> bool {
        if let Some(at) = self.find_structural_param_close(at_end) {
            let value_end = self.svstart + at;
            let value = &self.body[self.svstart..value_end];
            // The value is not emitted alone: Basalt joins it to the next chunk (the next
            // key chunk or the final `}`). Format it as Basalt's raw tool_args path:
            // json.dumps of the decoded value (ensure_ascii=False) after stripping one
            // leading/trailing newline.
            self.sraw_pending = Some(py_format_raw(value));
            self.sp = value_end + PARAM_CLOSE.len();
            self.ss = ScanState::Between;
            return true;
        }
        // Wait for more text.
        let _ = at_end;
        false
    }

    /// Find the first confirmed structural </parameter> in the current value region.
    /// Returns the offset from svstart, or None if not confirmed yet.
    fn find_structural_param_close(&self, at_end: bool) -> Option<usize> {
        let value_region = &self.body[self.svstart..];
        let close = PARAM_CLOSE.as_bytes();
        let bytes = value_region.as_bytes();
        // A string/unknown property may reopen a same-name parameter: the value spans the
        // close (q8_dup), so a same-name `<parameter=` tail is not a close here either.
        let span = self.current_param_span();
        let mut from = 0usize;
        // Basalt keeps the first guard-rejected candidate as a fallback: "an unclosed
        // quoted function must not hide the enclosing call at end of output" (p22b: a
        // spaced `</function >` counts as no closer, yet at the end the outer close ends
        // the value). Streaming keeps waiting (None); only at_end resolves to it.
        let mut fallback: Option<usize> = None;
        while let Some(rel) = find_subslice(&bytes[from..], close) {
            let at = from + rel;
            let after_close = &value_region[at + PARAM_CLOSE.len()..];
            if span && reopens_same_param(after_close, &self.spname) {
                from = at + PARAM_CLOSE.len();
                continue;
            }
            if check_param_close(after_close, at_end) == CloseCheck::Yes {
                let openers = count_quoted_openers(value_region, at);
                let closers = value_region[..at].matches(FUNC_CLOSE).count();
                if openers <= closers {
                    return Some(at);
                }
                if fallback.is_none() {
                    fallback = Some(at);
                }
            }
            from = at + PARAM_CLOSE.len();
        }
        if at_end {
            return fallback;
        }
        None
    }

    /// Whether the current parameter is a string or unknown type, so a same-name
    /// `<parameter=` tag reopens its value instead of ending it (Basalt's `_may_reopen`).
    fn current_param_span(&self) -> bool {
        let ptype = self
            .scall_name
            .as_ref()
            .and_then(|name| self.tools.get(name))
            .and_then(|props| props.get(&self.spname));
        ptype.map(|t| t.as_str() == "string").unwrap_or(true)
    }

    /// Close any open scan state (called at end_call after the final scan).
    fn close_scan(&mut self, events: &mut Vec<Event>) {
        match self.ss {
            ScanState::Str => {
                // Emit remaining value tail + closing quote.
                let value = &self.body[self.svstart..];
                let trimmed = trim_value_newlines(value);
                let leading_skip = if value.starts_with('\n') { 1 } else { 0 };
                let emitted = self.sp.saturating_sub(self.svstart + leading_skip);
                let emitted = emitted.min(trimmed.len());
                if emitted < trimmed.len() {
                    events.push(Event::ToolArgs(json_escape_inner(&trimmed[emitted..])));
                }
                events.push(Event::ToolArgs("\"".to_string()));
                self.ss = ScanState::Between;
            }
            ScanState::Raw => {
                let value = &self.body[self.svstart..];
                let decoded = decode_param(value, None);
                let json = serde_json::to_string(&decoded).unwrap_or_else(|_| format!("\"{}\"", value));
                // Joins the `}` emitted below, never stands alone.
                self.sraw_pending = Some(json);
                self.ss = ScanState::Between;
            }
            _ => {}
        }
        // If we announced a call and the scan ended in Between (not Done),
        // emit } to close the JSON object.
        if self.ss == ScanState::Between && self.scall_name.is_some() {
            let mut chunk = String::new();
            if let Some(raw) = self.sraw_pending.take() {
                chunk.push_str(&raw);
            }
            if self.squote_pending {
                chunk.push('"');
                self.squote_pending = false;
            }
            chunk.push('}');
            events.push(Event::ToolArgs(chunk));
        }
    }

    /// Reset scan state for a new call.
    fn reset_scan(&mut self) {
        self.ss = ScanState::Inactive;
        self.sp = 0;
        self.scall_name = None;
        self.scall_id = None;
        self.sfirst = false;
        self.svstart = 0;
        self.spname.clear();
        self.s_is_str = false;
        self.squote_pending = false;
        self.sraw_pending = None;
    }

    /// Check if a parameter name is a string type in the announced tool.
    fn is_string_prop(&self, pname: &str) -> bool {
        match &self.scall_name {
            Some(name) => self.tools.get(name).and_then(|props| props.get(pname)).map(|t| t == "string").unwrap_or(false),
            None => false,
        }
    }
}

// ─── E3c scan helpers ─────────────────────────────────────────────────────

/// JSON-escape a string without outer quotes (ensure_ascii=True, like Python's json.dumps).
fn json_escape_inner(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c if (c as u32) > 0x7f => {
                let cp = c as u32;
                if cp <= 0xFFFF {
                    out.push_str(&format!("\\u{:04x}", cp));
                } else {
                    let cp = cp - 0x10000;
                    let hi = 0xD800 + (cp >> 10);
                    let lo = 0xDC00 + (cp & 0x3FF);
                    out.push_str(&format!("\\u{:04x}\\u{:04x}", hi, lo));
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Generate a call id: "call_" + 12 random bytes as hex (like Basalt's uuid4().hex[:24]).
fn call_id() -> String {
    let mut bytes = [0u8; 12];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut bytes);
    }
    let hex: String = bytes.iter().map(|b| format!("{:02x}", b)).collect();
    format!("call_{}", hex)
}

/// Find the `>` that ends the function name in the Name state, skipping inert tags.
/// Inert tags (literal text in the Rust port) are skipped: `</think>`, `<think>`, `<tool_call>`.
fn find_name_gt(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'>' {
            return Some(i);
        }
        if bytes[i] == b'<' {
            let remaining = &s[i..];
            if remaining.starts_with(TAG_THINK_CLOSE) {
                i += TAG_THINK_CLOSE.len();
                continue;
            } else if remaining.starts_with(TAG_THINK_OPEN) {
                i += TAG_THINK_OPEN.len();
                continue;
            } else if remaining.starts_with(TAG_CALL_OPEN) {
                i += TAG_CALL_OPEN.len();
                continue;
            }
            // Not an inert tag: the `<` is just text, continue scanning.
        }
        i += 1;
    }
    None
}

/// Length of the longest proper prefix of `</parameter>` that is a suffix of `s`.
/// Used as holdback in the Str state: don't stream a partial close tag.
fn hold_param_close(s: &str) -> usize {
    let target = PARAM_CLOSE.as_bytes();
    let max_hold = target.len().saturating_sub(1); // proper prefix: up to 11 chars
    let s_bytes = s.as_bytes();
    let check_len = max_hold.min(s_bytes.len());
    for len in (1..=check_len).rev() {
        let suffix = &s_bytes[s_bytes.len() - len..];
        if suffix == &target[..len] {
            return len;
        }
    }
    0
}

/// Tri-state result of checking whether text after `</parameter>` is structural.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseCheck {
    /// Confirmed structural close.
    Yes,
    /// Confirmed not structural (other text follows).
    No,
    /// Not enough text to decide (empty tail or proper prefix of a structural marker).
    Wait,
}

/// Whether the text right after a `</parameter>` close reopens the same parameter name with a
/// complete `<parameter=NAME>` tag, so the value spans this close (q8_dup). A tag with no `>`
/// yet is not a confirmed reopen. Mirrors find_param_value's same-name branch.
fn reopens_same_param(after_close: &str, pname: &str) -> bool {
    let tl = lstrip_ascii_ws(after_close);
    match tl.strip_prefix(PARAM_OPEN) {
        Some(after) => matches!(after.find('>'), Some(gt) if &after[..gt] == pname),
        None => false,
    }
}

/// Check the text after a `</parameter>` close: structural, not structural, or wait.
fn check_param_close(after: &str, at_end: bool) -> CloseCheck {
    // Basalt lstrips the text after the close before checking the prefix, so a newline
    // between `</parameter>` and the next `<parameter=`/`</function>` does not hide it.
    let after = lstrip_ascii_ws(after);
    if after.is_empty() {
        return if at_end { CloseCheck::Yes } else { CloseCheck::Wait };
    }
    if let Some(after_open) = after.strip_prefix(PARAM_OPEN) {
        // A `<parameter=` tag only decides once its `>` arrives (Basalt's -2 wait); a
        // same-name reopen is filtered by the caller via reopens_same_param.
        return if after_open.contains('>') || at_end {
            CloseCheck::Yes
        } else {
            CloseCheck::Wait
        };
    }
    if let Some(after_close) = after.strip_prefix(FUNC_CLOSE) {
        // Basalt: what follows the `</function>` decides -- "the </tool_call> may still be
        // arriving: what follows it decides". An empty tail while streaming is undecided
        // (Wait); at the end of output, or with any tail, this close.
        let tail = lstrip_ascii_ws(after_close);
        return if tail.is_empty() && !at_end {
            CloseCheck::Wait
        } else {
            CloseCheck::Yes
        };
    }
    // A `</tool_call>` tail is never a close (Basalt: candidate -1): a quoted whole call in
    // the value, or the end_call append after a body that ended at its `</parameter>`.
    // A proper prefix of <parameter= or </function> is undecided while the tag arrives; at the
    // end of output it resolves to this close (Basalt's final fallback).
    if is_proper_prefix(after, PARAM_OPEN) || is_proper_prefix(after, FUNC_CLOSE) {
        return if at_end { CloseCheck::Yes } else { CloseCheck::Wait };
    }
    CloseCheck::No
}

/// Basalt's `end == -2` holdback decision: when the unstreamed text holds a candidate
/// `</parameter>` that is not confirmed -- undecided (Wait), or structural but rejected by
/// the quoted-open guard (find_structural_param_close(false) returned None, so every Yes
/// candidate here was rejected) -- Basalt holds from the first `</parameter>` in the rest.
/// None (end == -1): no candidate; stream with the prefix holdback.
fn find_stream_hold(text: &str, span: bool, spname: &str) -> Option<usize> {
    let close = PARAM_CLOSE.as_bytes();
    let bytes = text.as_bytes();
    let first = find_subslice(bytes, close)?;
    let mut from = 0usize;
    while let Some(rel) = find_subslice(&bytes[from..], close) {
        let at = from + rel;
        let after_close = &text[at + PARAM_CLOSE.len()..];
        if span && reopens_same_param(after_close, spname) {
            from = at + PARAM_CLOSE.len();
            continue;
        }
        match check_param_close(after_close, false) {
            CloseCheck::Wait | CloseCheck::Yes => return Some(first),
            CloseCheck::No => {}
        }
        from = at + PARAM_CLOSE.len();
    }
    None
}

/// Trim exactly one leading newline and one trailing newline from a parameter value.
fn trim_value_newlines(value: &str) -> &str {
    let v = value.strip_prefix('\n').unwrap_or(value);
    v.strip_suffix('\n').unwrap_or(v)
}

/// Find the id whose raw bytes spell each control tag, in tag order.
fn scan_control_ids(tok: &Tokenizer) -> Result<[u32; 4], ReplyError> {
    let tags = [TAG_THINK_OPEN, TAG_THINK_CLOSE, TAG_CALL_OPEN, TAG_CALL_CLOSE];
    let mut found = [None, None, None, None];
    for id in 0..ID_SCAN_MAX {
        let Some(bytes) = tok.token_bytes(id) else { continue };
        for (i, tag) in tags.iter().enumerate() {
            if found[i].is_none() && bytes == tag.as_bytes() {
                found[i] = Some(id);
            }
        }
        if found.iter().all(Option::is_some) {
            break;
        }
    }
    let mut out = [0u32; 4];
    for (i, tag) in tags.iter().enumerate() {
        out[i] = found[i].ok_or(ReplyError::MissingControlTag(tag))?;
    }
    Ok(out)
}

/// The first forbidden schema keyword anywhere in `v`, if any.
fn find_forbidden(v: &Value) -> Option<&'static str> {
    match v {
        Value::Object(map) => {
            for (key, val) in map {
                for keyword in FORBIDDEN {
                    if key == keyword {
                        return Some(keyword);
                    }
                }
                if let Some(found) = find_forbidden(val) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(find_forbidden),
        _ => None,
    }
}

/// Property name -> JSON type, from a `parameters` schema. Properties without a string
/// `type` are left out: they decode as unknown (raw scan, JSON parse).
fn properties_of(params: &Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(props) = params.get("properties").and_then(Value::as_object) else {
        return out;
    };
    for (name, spec) in props {
        if let Some(t) = spec.get("type").and_then(Value::as_str) {
            out.insert(name.clone(), t.to_string());
        }
    }
    out
}

/// Decode `bytes` as UTF-8 incrementally, like CPython's incremental decoder with
/// errors="replace": complete sequences decode, an invalid one becomes one U+FFFD and
/// rescans from the offending byte, and a valid but incomplete tail is held.
fn decode_utf8_inc(held: &mut Vec<u8>, bytes: &[u8]) -> String {
    let mut combined: Vec<u8>;
    let src: &[u8] = if held.is_empty() {
        bytes
    } else {
        combined = Vec::with_capacity(held.len() + bytes.len());
        combined.extend_from_slice(held);
        combined.extend_from_slice(bytes);
        held.clear();
        &combined
    };
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        let b = src[i];
        if b < 0x80 {
            out.push(b as char);
            i += 1;
            continue;
        }
        // Lead byte: sequence length and the allowed range of the second byte.
        let (len, lo2, hi2) = match b {
            0xC2..=0xDF => (2, 0x80, 0xBF),
            0xE0 => (3, 0xA0, 0xBF),
            0xE1..=0xEC => (3, 0x80, 0xBF),
            0xED => (3, 0x80, 0x9F),
            0xEE..=0xEF => (3, 0x80, 0xBF),
            0xF0 => (4, 0x90, 0xBF),
            0xF1..=0xF3 => (4, 0x80, 0xBF),
            0xF4 => (4, 0x80, 0x8F),
            // C0, C1, F5..=FF and stray continuation bytes: invalid leads.
            _ => {
                out.push('\u{FFFD}');
                i += 1;
                continue;
            }
        };
        let mut k = 1;
        let mut status = 0; // 0: complete, 1: invalid, 2: incomplete tail
        while k < len {
            if i + k >= src.len() {
                status = 2;
                break;
            }
            let c = src[i + k];
            let ok = if k == 1 {
                (lo2..=hi2).contains(&c)
            } else {
                (0x80..=0xBF).contains(&c)
            };
            if !ok {
                status = 1;
                break;
            }
            k += 1;
        }
        match status {
            1 => {
                // One U+FFFD for the consumed prefix; rescan from the offending byte.
                out.push('\u{FFFD}');
                i += k;
            }
            2 => {
                held.extend_from_slice(&src[i..]);
                break;
            }
            _ => {
                // The ranges above admit only valid sequences.
                match std::str::from_utf8(&src[i..i + len]) {
                    Ok(s) => out.push_str(s),
                    Err(_) => out.push('\u{FFFD}'),
                }
                i += len;
            }
        }
    }
    out
}

/// Line and fence tracking for the pending-open check, ported from Basalt's `CodeTracker`:
/// a `<tool_call>` mark opens a pending window only outside code (a fence or an indented
/// block) and on a line whose text is whitespace. Fences, indented blocks and backtick
/// spans all count as code; a fence left open by the thinking only closes on the answer's
/// own lines.
struct Tracker {
    /// The open fence marker (```` ``` ````, `~~~`, or a longer run); empty when none is open.
    fence: String,
    /// A fence left open by the thinking: only the answer's own non-blank lines close it.
    fence_inherited: bool,
    /// The current (partial) line, without its newline.
    line: String,
    /// Backtick runs seen in the current paragraph.
    par_runs: usize,
    /// Whether the run that most recently opened a backtick span ended its line.
    par_open: bool,
    /// The previous finished line was blank.
    prev_blank: bool,
    /// The current line sits in an indented code block.
    indented: bool,
    /// The answer wrote a line of the inherited block (starts with whitespace).
    block_cont: bool,
}

impl Tracker {
    fn new() -> Self {
        Tracker {
            fence: String::new(),
            fence_inherited: false,
            line: String::new(),
            par_runs: 0,
            par_open: false,
            prev_blank: false,
            indented: false,
            block_cont: false,
        }
    }

    fn feed(&mut self, text: &str) {
        for c in text.chars() {
            if c == '\n' {
                let line = std::mem::take(&mut self.line);
                self.eval_line(&line);
            } else {
                self.line.push(c);
            }
        }
    }

    /// One finished line, mirroring Basalt's `_track` body.
    fn eval_line(&mut self, line: &str) {
        let chars: Vec<char> = line.chars().collect();
        // s = line.lstrip()
        let s_start = chars
            .iter()
            .position(|c| !c.is_whitespace())
            .unwrap_or(chars.len());
        let s: Vec<char> = chars[s_start..].to_vec();
        let was_fenced = !self.fence.is_empty();

        if !self.fence.is_empty() {
            let fc = self.fence.chars().next().unwrap();
            let run = s.iter().take_while(|c| **c == fc).count();
            let rest_ws = s[run..].iter().all(|c| c.is_whitespace());
            let closes = run >= self.fence.chars().count() && rest_ws;
            if closes && (!self.fence_inherited || self.block_cont) {
                self.fence.clear();
                self.fence_inherited = false;
            } else if starts_with_3(&s, '`') || starts_with_3(&s, '~') {
                let sc = s[0];
                let opener = s.iter().take_while(|c| **c == sc).count();
                if !contains_run(&s[opener..], sc, 3) {
                    self.fence = std::iter::repeat_n(sc, opener).collect();
                    self.fence_inherited = false;
                }
            }
        } else if starts_with_3(&s, '`') || starts_with_3(&s, '~') {
            let sc = s[0];
            let run = s.iter().take_while(|c| **c == sc).count();
            if !contains_run(&s[run..], sc, 3) {
                self.fence = std::iter::repeat_n(sc, run).collect();
                self.fence_inherited = false;
            }
        } else if s.is_empty() {
            self.par_runs = 0;
            self.par_open = false;
        } else if line.contains('`') {
            let runs = backtick_runs(line);
            self.par_runs += runs;
            if runs > 0 {
                self.par_open = line.ends_with('`');
            }
        }

        if self.fence_inherited && !s.is_empty() {
            self.block_cont = line.chars().next().is_some_and(|c| c.is_whitespace());
        }

        if was_fenced || !self.fence.is_empty() {
            self.prev_blank = false;
            self.indented = false;
        } else if s.is_empty() {
            self.prev_blank = true;
        } else if line.starts_with("    ") || line.starts_with('\t') {
            self.indented = self.prev_blank || self.indented;
            self.prev_blank = false;
        } else {
            self.prev_blank = false;
            self.indented = false;
        }
    }

    /// Whether the cursor sits inside code: an open (non-inherited) fence, an indented
    /// block, or an unfinished inline backtick span.
    fn in_code(&self, fences: bool) -> bool {
        if (fences && !self.fence.is_empty() && !self.fence_inherited) || self.in_indented_block()
        {
            return true;
        }
        let line_runs = backtick_runs(&self.line);
        if self.par_runs % 2 == 1 && self.par_open {
            return line_runs.is_multiple_of(2);
        }
        line_runs % 2 == 1
    }

    fn in_indented_block(&self) -> bool {
        (self.prev_blank || self.indented)
            && (self.line.starts_with("    ") || self.line.starts_with('\t'))
    }

    fn opens(&self) -> bool {
        !self.in_code(true) && self.line.trim().is_empty()
    }

    fn reset(&mut self) {
        self.reset_track(false);
    }

    fn reset_keep_fence(&mut self) {
        self.reset_track(true);
    }

    fn reset_track(&mut self, keep_fence: bool) {
        if !keep_fence {
            self.fence.clear();
        }
        self.fence_inherited = !self.fence.is_empty();
        self.line.clear();
        self.par_runs = 0;
        self.par_open = false;
        self.prev_blank = false;
        self.indented = false;
        self.block_cont = false;
    }
}

/// Whether `s` starts with three copies of `c` (a fence opener such as ```` ``` ````).
fn starts_with_3(s: &[char], c: char) -> bool {
    s.len() >= 3 && s[0] == c && s[1] == c && s[2] == c
}

/// Whether `s` contains `n` consecutive copies of `c` (a later fence run that would make an
/// opener ambiguous).
fn contains_run(s: &[char], c: char, n: usize) -> bool {
    s.windows(n).any(|w| w.iter().all(|&x| x == c))
}

/// The number of maximal runs of backticks in `line` (Basalt's `_BACKTICK_RUN.findall`).
fn backtick_runs(line: &str) -> usize {
    let mut count = 0;
    let mut in_run = false;
    for c in line.chars() {
        if c == '`' {
            if !in_run {
                count += 1;
                in_run = true;
            }
        } else {
            in_run = false;
        }
    }
    count
}

/// Parse a complete call body: `<function=NAME>` then `<parameter=P>value</parameter>`
/// pairs. Returns the name and the arguments object, or Err when the body does not
/// start with `<function=` or has no `>` after the name.
fn parse_tool_call(
    body: &str,
    tools: &HashMap<String, HashMap<String, String>>,
) -> Result<(String, Value), ()> {
    let s = body.trim();
    let Some(rest0) = s.strip_prefix(FUNC_OPEN) else {
        return Err(());
    };
    let Some(gt) = rest0.find('>') else {
        return Err(());
    };
    let name = &rest0[..gt];
    let mut rest = &rest0[gt + 1..];
    let mut args = Map::new();
    // Text before a `<parameter=` is skipped (Basalt's scan skips between values).
    while let Some(p) = rest.find(PARAM_OPEN) {
        let after_open = &rest[p + PARAM_OPEN.len()..];
        let Some(gt2) = after_open.find('>') else {
            // An unclosed parameter tag makes the body malformed: no tool call (w group).
            return Err(());
        };
        let pname = &after_open[..gt2];
        let value_src = &after_open[gt2 + 1..];
        let ptype = tools.get(name).and_then(|props| props.get(pname));
        // A string or unknown property may reopen a same-name parameter (the value spans
        // it); a typed non-string property cuts at the first close (Basalt's `_may_reopen`
        // passes `name=None`, so any `<parameter=` tail ends the value).
        let span = ptype.map(|t| t.as_str() == "string").unwrap_or(true);
        let (value, end) = find_param_value(value_src, pname, span);
        // Exactly one newline right after the tag and one right before the close are
        // trimmed (q1/q25/w14) -- not every newline on each side.
        let value = value.strip_prefix('\n').unwrap_or(value);
        let value = value.strip_suffix('\n').unwrap_or(value);
        // Duplicate keys: last wins (the map keeps the first position).
        args.insert(pname.to_string(), decode_param(value, ptype));
        rest = &value_src[end..];
    }
    Ok((name.to_string(), Value::Object(args)))
}

/// Where a parameter value ends: the structural `</parameter>`. `span` says whether a
/// same-name `<parameter=` tag reopens the value (string/unknown) or ends it (typed).
///
/// Every property scans the same way (Basalt's `_param_end_info` / `_param_has_end`):
/// after a close, a `<parameter=` tag with the same name is not the end -- the value
/// spans it (q8_dup) -- while a tag with another name, a function close, an empty tail,
/// or a proper prefix of `<parameter=`/`</function>` is the end; other trailing text
/// keeps the scan going (v10/v12). A function close that starts a nested chain closing
/// again (`</function></tool_call>` whose rest holds the value's own `</parameter>`
/// before any `<tool_call>`) is not the end either. With no structural close at all,
/// the value runs to the end of the body. Returns (value, offset past the close).
fn find_param_value<'a>(value_src: &'a str, pname: &str, span: bool) -> (&'a str, usize) {
    let close = PARAM_CLOSE.as_bytes();
    let bytes = value_src.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = find_subslice(&bytes[from..], close) {
        let at = from + rel;
        let close_end = at + close.len();
        let tail = &value_src[close_end..];
        let tl = lstrip_ascii_ws(tail);
        if let Some(after) = tl.strip_prefix(PARAM_OPEN) {
            match after.find('>') {
                // No `>` yet: the final candidate.
                None => return (&value_src[..at], close_end),
                Some(gt) => {
                    // Another name: the end. The same name: the value spans this close.
                    if !span || &after[..gt] != pname {
                        return (&value_src[..at], close_end);
                    }
                    from = close_end;
                    continue;
                }
            }
        }
        if let Some(stripped) = tl.strip_prefix(FUNC_CLOSE) {
            // A function close with a call close right after it: a nested chain that
            // closes again is not this value's end.
            let after_fn = lstrip_ascii_ws(stripped);
            if after_fn.starts_with(TAG_CALL_CLOSE)
                && closes_again(&after_fn[TAG_CALL_CLOSE.len()..])
            {
                from = close_end;
                continue;
            }
            return (&value_src[..at], close_end);
        }
        if tl.is_empty() || is_proper_prefix(tl, PARAM_OPEN) || is_proper_prefix(tl, FUNC_CLOSE) {
            return (&value_src[..at], close_end);
        }
        // Other text after the close (a stray tag, junk): not structural; keep scanning.
        from = close_end;
    }
    (value_src, value_src.len())
}

/// Strip the whitespace Basalt's scans lstrip: space, tab, CR, LF, VT, FF.
fn lstrip_ascii_ws(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', '\r', '\n', '\u{b}', '\u{c}'])
}

/// Count Basalt's `_QUOTED_OPEN` matches in `text[..upto]`: a `<function=NAME>` tag (NAME
/// with no `<`, `>` or whitespace) immediately followed by `<parameter=` or `</function>`.
/// These are quoted function openers marking a nested/quoted call.
fn count_quoted_openers(text: &str, upto: usize) -> usize {
    // Byte-level scan: the region can hold multi-byte UTF-8 (a value with an em dash),
    // and stepping i by one byte must never slice at a non-char boundary.
    let region = &text.as_bytes()[..upto.min(text.len())];
    let open = FUNC_OPEN.as_bytes();
    let param = PARAM_OPEN.as_bytes();
    let fn_close = FUNC_CLOSE.as_bytes();
    let mut count = 0usize;
    let mut i = 0usize;
    while i + open.len() <= region.len() {
        if region[i..].starts_with(open) {
            let mut j = i + open.len();
            let name_start = j;
            while j < region.len() && region[j] != b'<' && region[j] != b'>' && !region[j].is_ascii_whitespace() {
                j += 1;
            }
            if j > name_start && j < region.len() && region[j] == b'>' {
                let mut k = j + 1;
                while k < region.len() && region[k].is_ascii_whitespace() {
                    k += 1;
                }
                if region[k..].starts_with(param) || region[k..].starts_with(fn_close) {
                    count += 1;
                }
            }
        }
        i += 1;
    }
    count
}

/// Whether a nested chain after a skipped close closes again: a `</parameter>` before
/// any `<tool_call>` opener, followed by a `</function>`.
fn closes_again(after: &str) -> bool {
    let t = after.trim_start_matches(char::is_whitespace);
    if t.is_empty() {
        return false;
    }
    let Some(p) = t.find(PARAM_CLOSE) else {
        return false;
    };
    if let Some(o) = t.find(TAG_CALL_OPEN) {
        if o < p {
            return false;
        }
    }
    t[p + PARAM_CLOSE.len()..].contains(FUNC_CLOSE)
}

fn is_proper_prefix(s: &str, full: &str) -> bool {
    s.len() < full.len() && full.starts_with(s)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).position(|i| &haystack[i..i + needle.len()] == needle)
}

/// Decode one parameter value against its schema. A `string` property takes the value
/// as-is. Every other property (typed, or unknown to the schema) takes the JSON parse
/// of the value when it parses -- the parsed value, whatever its type: Basalt's type
/// checks never change the outcome (a `number` property keeps `true`, `[1]` and the
/// parsed `"x"`; probes q3/q4/q5/q7) -- and the raw string when it does not (p4).
fn decode_param(value: &str, ptype: Option<&String>) -> Value {
    match ptype.map(String::as_str) {
        Some("string") => Value::String(value.to_string()),
        _ => match serde_json::from_str::<Value>(value) {
            Ok(v) => v,
            Err(_) => Value::String(value.to_string()),
        },
    }
}

/// Python-compatible JSON string escaping (json.dumps ensure_ascii=False): escapes quote,
/// backslash and control chars < 0x20; leaves every other character (including non-ASCII)
/// literal. Basalt emits raw parameter values with ensure_ascii=False.
fn py_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Classify `t` as a JSON number literal. Returns Some(false) for an integer, Some(true) for a
/// float (has a fraction or an exponent); None when `t` is not a JSON number. This mirrors
/// json.loads' acceptance, including the no-leading-zero rule for integers.
fn json_number_kind(t: &str) -> Option<bool> {
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && b[i] == b'-' {
        i += 1;
    }
    if i >= b.len() {
        return None;
    }
    if b[i] == b'0' {
        i += 1;
    } else if b[i].is_ascii_digit() {
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    } else {
        return None;
    }
    let mut is_float = false;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        if i >= b.len() || !b[i].is_ascii_digit() {
            return None;
        }
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        is_float = true;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        if i >= b.len() || !b[i].is_ascii_digit() {
            return None;
        }
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        is_float = true;
    }
    if i != b.len() {
        return None;
    }
    Some(is_float)
}

/// Python repr of a finite f64 (json.dumps default). Uses the shortest round-trip digits (Rust's
/// `{:e}`), then picks the notation the way Python does: scientific when the decimal exponent puts
/// the point at <= -4 or > 16, otherwise fixed. A scientific exponent is always signed with at
/// least two digits (`1e-05`, `1e+30`); fixed notation always keeps a fractional part (`1000.0`).
fn py_float_repr(x: f64) -> String {
    let neg = x.is_sign_negative();
    let ax = x.abs();
    let sci = format!("{:e}", ax);
    let (mant, exp_s) = sci.split_once('e').expect("float {:e} carries an exponent");
    let exp10: i32 = exp_s.parse().expect("the exponent is an integer");
    let (int_part, frac_part) = match mant.split_once('.') {
        Some((a, b)) => (a, b),
        None => (mant, ""),
    };
    let digits = format!("{int_part}{frac_part}");
    let decpt = exp10 + 1; // position of the decimal point within `digits`
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if decpt <= -4 || decpt > 16 {
        out.push_str(int_part);
        if !frac_part.is_empty() {
            out.push('.');
            out.push_str(frac_part);
        }
        out.push('e');
        if exp10 < 0 {
            out.push('-');
        } else {
            out.push('+');
        }
        let ae = exp10.unsigned_abs();
        if ae < 10 {
            out.push('0');
        }
        out.push_str(&ae.to_string());
    } else if decpt <= 0 {
        out.push_str("0.");
        for _ in 0..(-decpt) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        let decpt_u = decpt as usize;
        if decpt_u <= digits.len() {
            out.push_str(&digits[..decpt_u]);
            let frac = &digits[decpt_u..];
            if frac.is_empty() {
                out.push_str(".0");
            } else {
                out.push('.');
                out.push_str(frac);
            }
        } else {
            out.push_str(&digits);
            for _ in 0..(decpt_u - digits.len()) {
                out.push('0');
            }
            out.push_str(".0");
        }
    }
    out
}

/// Recursively render a parsed JSON value as Python's json.dumps(value, ensure_ascii=False):
/// `, ` between items and `: ` between a key and its value.
fn py_value(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => py_number(n),
        Value::String(s) => format!("\"{}\"", py_escape_str(s)),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(py_value).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, val)| format!("\"{}\": {}", py_escape_str(k), py_value(val)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// Render one JSON number as Python: integers keep their exact value at any size, floats go
/// through py_float_repr.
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

/// Format a raw parameter value exactly as Basalt's raw tool_args path does: strip one leading and
/// one trailing newline, then json.dumps of the decoded value with ensure_ascii=False. Integer
/// literals keep their exact digits (arbitrary precision, so `1180591620717411303424` survives);
/// `-0` becomes `0`; floats use Python repr; objects and arrays use Python separators; anything
/// that is not valid JSON is kept as a string.
fn py_format_raw(value: &str) -> String {
    let v = value.strip_prefix('\n').unwrap_or(value);
    let v = v.strip_suffix('\n').unwrap_or(v);
    let t = v.trim();
    if let Some(is_float) = json_number_kind(t) {
        if !is_float {
            return if t == "-0" { "0".to_string() } else { t.to_string() };
        }
        if let Ok(x) = t.parse::<f64>() {
            return py_float_repr(x);
        }
    }
    if let Ok(val) = serde_json::from_str::<Value>(t) {
        return py_value(&val);
    }
    format!("\"{}\"", py_escape_str(v))
}
