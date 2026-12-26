//! Parse Basalt's streamed (SSE) responses into dsh's assistant-message shape.
//!
//! Piece 6, step 3. `StreamParser` is incremental: a live client feeds it
//! decoded body bytes as they arrive (`feed`), and `finish` turns what it has
//! seen into a `Turn`. Deltas are appended into `String`s with `push_str`, so
//! parsing a response of length n costs O(n); the step-2 parser rebuilt the
//! whole accumulated text (and every tool-call `arguments`) on each delta,
//! which was quadratic. `serde_json` values are built only when a turn is
//! rendered as JSON (`Turn::turn_to_json`), never during parsing.
//!
//! `parse_stream` remains the one-shot entry point: `new()` + `feed(raw)` +
//! `finish()`.
//!
//! [`client`] is the HTTP side of one call (piece 8, step 8): POST a request
//! body to Basalt and stream the reply into this parser, returning a [`Turn`].

pub mod client;

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

/// Piece 10 step 1: the live-text hook a streamed call feeds. It receives
/// the piece kind (`"reasoning"`, `"text"`, `"tool"` or `"tool-args"`) and
/// the piece: text for the text kinds, the tool name once when a
/// tool-call block opens, or every non-empty arguments piece as it lands
/// (`"tool-args"`, after the name). A type alias keeps the hook out of
/// every signature's way.
pub type DeltaHook = Box<dyn FnMut(&'static str, &str)>;

/// A fully-parsed model turn, in dsh's shape.
pub struct Turn {
    /// Content blocks in the order they first appeared in the stream.
    pub content: Vec<Block>,
    /// "stop", "toolUse" or "length".
    pub stop_reason: String,
    /// Token usage: inputTokens, outputTokens, totalTokens and
    /// cacheReadTokens (only when positive), in that key order.
    pub usage: Value,
}

impl Turn {
    /// Render as `{"content": [...], "stopReason": "...", "usage": {...}}`,
    /// the shape of dsh's recorded assistant message.
    pub fn turn_to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert(
            "content".to_string(),
            Value::Array(self.content.iter().map(Block::to_json).collect()),
        );
        obj.insert(
            "stopReason".to_string(),
            Value::String(self.stop_reason.clone()),
        );
        obj.insert("usage".to_string(), self.usage.clone());
        Value::Object(obj)
    }
}

/// One content block of a turn: reasoning text, answer text, or one tool
/// call. Text is accumulated with `push_str` while the stream is consumed;
/// the JSON shape is rendered by [`Block::to_json`] only when asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Reasoning(String),
    Text(String),
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
}

impl Block {
    /// The JSON shape of this block in dsh's recorded assistant message:
    /// `{"type":"reasoning","text":...}`, `{"type":"text","text":...}` or
    /// `{"type":"tool-call","id":...,"name":...,"arguments":...}`.
    fn to_json(&self) -> Value {
        match self {
            Block::Reasoning(text) => json!({ "type": "reasoning", "text": text }),
            Block::Text(text) => json!({ "type": "text", "text": text }),
            Block::ToolCall {
                id,
                name,
                arguments,
            } => json!({
                "type": "tool-call",
                "id": id,
                "name": name,
                "arguments": arguments,
            }),
        }
    }
}

/// The error object of a stream chunk that carries `"error"`: the message
/// and the numeric code. The parser keeps it in
/// [`StreamParser::server_error`] and ends the parse with an Err.
#[derive(Debug, Clone)]
pub struct ServerError {
    /// The error's message.
    pub message: String,
    /// The error's numeric code.
    pub code: i64,
}

/// Incremental parser for one Basalt SSE stream (one turn).
///
/// Feed the body bytes in any piece sizes: arbitrary slices are accepted,
/// multi-byte UTF-8 characters and lines may be split across pieces, and an
/// incomplete tail waits for the next `feed`. Only complete lines
/// (`"\n"`-terminated, one trailing `"\r"` stripped) are processed. Bytes
/// after `data: [DONE]` are ignored.
pub struct StreamParser {
    /// Bytes of the current, possibly incomplete line.
    line: Vec<u8>,
    /// Bytes of `line` already searched for `'\n'`; the search resumes here
    /// so buffered partial lines are not re-scanned on every feed.
    scanned: usize,
    /// True once `data: [DONE]` was seen; later bytes are ignored.
    done: bool,
    /// Content blocks in the order they first appeared.
    blocks: Vec<Block>,
    /// Position of the single reasoning / text block, by kind.
    text_positions: BTreeMap<&'static str, usize>,
    /// Position of each tool-call block, keyed by its stream "index".
    tool_positions: BTreeMap<i64, usize>,
    stop_reason: Option<String>,
    /// (prompt_tokens, completion_tokens, cached_tokens) of the last usage chunk.
    usage: Option<(i64, i64, i64)>,
    /// Piece 10 step 1: the live-text hook. When set, every non-empty text
    /// piece is reported here as it is appended (`"reasoning"` / `"text"`),
    /// every tool call is reported once, when its block opens with a
    /// non-empty name (`"tool"`), and every non-empty arguments piece is
    /// reported as it lands (`"tool-args"`, after the name). Default
    /// None: without a hook the parser behaves exactly as before.
    delta_hook: Option<DeltaHook>,
    /// A chunk that carried an "error" object: the message and code the
    /// server sent. The parse ends with an Err on that chunk; the field
    /// keeps what the server sent so the caller can report it. None until
    /// such a chunk arrives.
    pub server_error: Option<ServerError>,
}

impl Default for StreamParser {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamParser {
    pub fn new() -> Self {
        StreamParser {
            line: Vec::new(),
            scanned: 0,
            done: false,
            blocks: Vec::new(),
            text_positions: BTreeMap::new(),
            tool_positions: BTreeMap::new(),
            stop_reason: None,
            usage: None,
            delta_hook: None,
            server_error: None,
        }
    }

    /// Piece 10 step 1: install the live-text hook. The hook is called with
    /// the kind (`"reasoning"`, `"text"`, `"tool"` or `"tool-args"`) and the
    /// piece: text for the text kinds, the tool name once when a tool-call
    /// block opens, or every non-empty arguments piece as it lands.
    pub fn set_delta_hook(&mut self, hook: DeltaHook) {
        self.delta_hook = Some(hook);
    }

    /// Consume one piece of the stream body.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.done {
            return Ok(());
        }
        self.line.extend_from_slice(bytes);
        // Take the buffer out of the struct so complete lines can be
        // processed as slices of it, without copying each line out.
        let mut buf = std::mem::take(&mut self.line);
        // Only scan the bytes added since the last feed: `scanned`
        // remembers how far the buffered partial line was searched.
        let mut scan = self.scanned;
        let mut start = 0;
        while let Some(offset) = buf[scan..].iter().position(|&b| b == b'\n') {
            let newline = scan + offset;
            let end = if buf[..newline].ends_with(b"\r") {
                newline - 1
            } else {
                newline
            };
            // If a line fails to parse, keep the buffer consistent before
            // returning: drop the failing line (up to and including its '\n'),
            // reset `scanned` to 0 and put the buffer back, so a later feed
            // cannot index `buf[scan..]` past the end of the buffer.
            if let Err(err) = self.process_line(&buf[start..end]) {
                buf.drain(..newline + 1);
                self.scanned = 0;
                self.line = buf;
                return Err(err);
            }
            if self.done {
                // "data: [DONE]" ends the stream; later bytes are ignored.
                return Ok(());
            }
            start = newline + 1;
            scan = start;
        }
        // Drop the consumed prefix (keeping the allocation); the partial
        // line that remains has been searched up to its end.
        buf.drain(..start);
        self.scanned = buf.len();
        self.line = buf;
        Ok(())
    }

    /// Process the final unterminated line (if any), check the stream
    /// invariants, then build the `serde_json` values once. It borrows the
    /// parser so the caller can still read `server_error` when the last
    /// line ended the parse.
    pub fn finish(&mut self) -> Result<Turn, String> {
        if !self.done && !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.process_line(&line)?;
        }

        let stop_reason = self
            .stop_reason
            .take()
            .ok_or_else(|| "stream ended without a finish_reason".to_string())?;
        let (prompt_tokens, completion_tokens, cached_tokens) = self
            .usage
            .take()
            .ok_or_else(|| "stream ended without a usage chunk".to_string())?;

        let mut usage_json = Map::new();
        usage_json.insert(
            "inputTokens".to_string(),
            json!(prompt_tokens - cached_tokens),
        );
        usage_json.insert("outputTokens".to_string(), json!(completion_tokens));
        usage_json.insert(
            "totalTokens".to_string(),
            json!(prompt_tokens + completion_tokens),
        );
        if cached_tokens > 0 {
            usage_json.insert("cacheReadTokens".to_string(), json!(cached_tokens));
        }

        // The blocks move into the turn as they are; their JSON shape is
        // rendered on demand by Block::to_json.
        let content = std::mem::take(&mut self.blocks);

        Ok(Turn {
            content,
            stop_reason,
            usage: Value::Object(usage_json),
        })
    }

    /// Handle one complete line (without its "\n" or "\r\n" terminator).
    fn process_line(&mut self, line: &[u8]) -> Result<(), String> {
        let line =
            std::str::from_utf8(line).map_err(|e| format!("stream is not valid UTF-8: {e}"))?;

        // Skip empty lines and keep-alive comments.
        if line.is_empty() || line.starts_with(':') {
            return Ok(());
        }
        let Some(payload) = line.strip_prefix("data: ") else {
            return Ok(());
        };
        if payload == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let chunk: Value =
            serde_json::from_str(payload).map_err(|e| format!("invalid JSON chunk: {e}"))?;

        // A chunk with an "error" object ends the parse: keep the message
        // and code for the caller, then fail. Chunks without one are
        // unaffected.
        if let Some(error) = chunk.get("error").and_then(Value::as_object) {
            let server_error = ServerError {
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
            };
            let err = format!(
                "the model server sent an error chunk (code {}): {}",
                server_error.code, server_error.message
            );
            self.server_error = Some(server_error);
            return Err(err);
        }

        if let Some(choices) = chunk.get("choices").and_then(Value::as_array) {
            for choice in choices {
                if let Some(delta) = choice.get("delta") {
                    if let Some(piece) = delta.get("reasoning_content").and_then(Value::as_str) {
                        self.append_text("reasoning", piece);
                    }
                    if let Some(piece) = delta.get("content").and_then(Value::as_str) {
                        self.append_text("text", piece);
                    }
                    if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                        for call in calls {
                            self.merge_tool_call(call);
                        }
                    }
                }
                if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                    self.stop_reason = Some(match reason {
                        "tool_calls" => "toolUse".to_string(),
                        "stop" => "stop".to_string(),
                        "length" => "length".to_string(),
                        other => return Err(format!("unknown finish_reason: {other}")),
                    });
                }
            }
        }

        // The last chunk carries the usage; intermediate chunks may send null.
        if let Some(chunk_usage) = chunk.get("usage").filter(|u| !u.is_null()) {
            let prompt_tokens = chunk_usage
                .get("prompt_tokens")
                .and_then(Value::as_i64)
                .ok_or("usage chunk without prompt_tokens")?;
            let completion_tokens = chunk_usage
                .get("completion_tokens")
                .and_then(Value::as_i64)
                .ok_or("usage chunk without completion_tokens")?;
            let cached_tokens = chunk_usage
                .pointer("/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            self.usage = Some((prompt_tokens, completion_tokens, cached_tokens));
        }
        Ok(())
    }

    /// Concatenate a delta into the single block of `kind`, creating it on the
    /// first non-empty delta (an empty delta never creates a block).
    fn append_text(&mut self, kind: &'static str, piece: &str) {
        if piece.is_empty() {
            return;
        }
        if let Some(&position) = self.text_positions.get(kind) {
            let text = match &mut self.blocks[position] {
                Block::Reasoning(text) | Block::Text(text) => text,
                Block::ToolCall { .. } => {
                    unreachable!("a text kind never maps to a tool-call block")
                }
            };
            text.push_str(piece);
        } else {
            self.text_positions.insert(kind, self.blocks.len());
            self.blocks.push(if kind == "reasoning" {
                Block::Reasoning(piece.to_string())
            } else {
                Block::Text(piece.to_string())
            });
        }
        // Piece 10 step 1: report the piece as it lands, in both branches.
        if let Some(hook) = self.delta_hook.as_mut() {
            hook(kind, piece);
        }
    }

    /// Merge one tool-call delta. Id and name arrive with the first delta of
    /// an index; arguments accumulate across later deltas of the same index.
    fn merge_tool_call(&mut self, call: &Value) {
        let index = call.get("index").and_then(Value::as_i64).unwrap_or(0);
        // First delta of an index opens its block; later deltas only append.
        if !self.tool_positions.contains_key(&index) {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            self.tool_positions.insert(index, self.blocks.len());
            self.blocks.push(Block::ToolCall {
                id,
                name: name.clone(),
                arguments: String::new(),
            });
            // Piece 10 step 1: report the tool name once, when the block
            // opens with a name; the arguments pieces follow, as they land.
            if !name.is_empty() {
                if let Some(hook) = self.delta_hook.as_mut() {
                    hook("tool", &name);
                }
            }
        }
        if let Some(argument) = call
            .pointer("/function/arguments")
            .and_then(Value::as_str)
        {
            if !argument.is_empty() {
                let position = self.tool_positions[&index];
                if let Block::ToolCall { arguments, .. } = &mut self.blocks[position] {
                    arguments.push_str(argument);
                }
                // The 2026-12-26 task: the arguments stream out too, after
                // the name — the window counts their characters for the
                // live rate, and the step's output tokens include them.
                if let Some(hook) = self.delta_hook.as_mut() {
                    hook("tool-args", argument);
                }
            }
        }
    }
}

/// Parse one raw SSE body streamed by Basalt for a single turn.
pub fn parse_stream(raw: &[u8]) -> Result<Turn, String> {
    let mut parser = StreamParser::new();
    parser.feed(raw)?;
    parser.finish()
}
