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

const TAG_THINK_OPEN: &str = "<think>";
const TAG_THINK_CLOSE: &str = "</think>";
const TAG_CALL_OPEN: &str = "<tool_call>";
const TAG_CALL_CLOSE: &str = "</tool_call>";
const FUNC_OPEN: &str = "<function=";
const PARAM_OPEN: &str = "<parameter=";
const PARAM_CLOSE: &str = "</parameter>";
const FUNC_CLOSE: &str = "</function>";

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
            if let Some(name) = announced_name(&self.body) {
                if body_is_done(&self.body) {
                    match parse_tool_call(&self.body, &self.tools) {
                        Ok((parsed, args)) => events.push(Event::ToolCall {
                            name: parsed,
                            arguments: args,
                        }),
                        // Announced and done but unparseable: empty arguments.
                        Err(()) => events.push(Event::ToolCall {
                            name,
                            arguments: Value::Object(Map::new()),
                        }),
                    }
                }
                // Announced but not done: dropped, like Basalt's unfinished scan.
            } else if capped {
                // Unannounced and capped: dropped.
            } else {
                events.push(Event::Text(format!("{TAG_CALL_OPEN}{}", self.body)));
            }
            self.body.clear();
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
    }

    fn end_call(&mut self, events: &mut Vec<Event>) {
        let body = std::mem::take(&mut self.body);
        match parse_tool_call(&body, &self.tools) {
            Ok((name, args)) => events.push(Event::ToolCall {
                name,
                arguments: args,
            }),
            Err(()) => {
                let mut s =
                    String::with_capacity(TAG_CALL_OPEN.len() + body.len() + TAG_CALL_CLOSE.len());
                s.push_str(TAG_CALL_OPEN);
                s.push_str(&body);
                s.push_str(TAG_CALL_CLOSE);
                events.push(if self.kind() {
                    Event::Reasoning(s)
                } else {
                    Event::Text(s)
                });
            }
        }
        self.state = State::Content;
        self.lead = true;
        self.tracker.reset();
    }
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

/// The announced call name: the text between `<function=` and the first `>`, or None
/// when the body has not announced a name.
fn announced_name(body: &str) -> Option<String> {
    let s = body.trim();
    let rest = s.strip_prefix(FUNC_OPEN)?;
    let gt = rest.find('>')?;
    // A `<` before the `>` means the name scan hit an open tag first, so the
    // `<function=` never announced a name (r_unann: `<function=bash</think>`).
    if let Some(lt) = rest.find('<') {
        if lt < gt {
            return None;
        }
    }
    Some(rest[..gt].to_string())
}

/// Whether the body is "done": a function close appears after the announced name.
/// This approximates Basalt's scan state `ss == "done"` (a function close seen between
/// parameter values).
fn body_is_done(body: &str) -> bool {
    let Some(_) = announced_name(body) else {
        return false;
    };
    let s = body.trim();
    let rest = &s[FUNC_OPEN.len()..];
    let Some(gt) = rest.find('>') else {
        return false;
    };
    rest[gt + 1..].contains(FUNC_CLOSE)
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
