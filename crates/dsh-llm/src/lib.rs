//! Parse Basalt's streamed (SSE) responses into dsh's assistant-message shape.
//!
//! Piece 6, step 2. Each recorded Basalt stream (scratch/llm-rec/*.raw) is an
//! SSE body; this crate turns one such body into the same message dsh recorded
//! for it (tests/fixtures/*-expected.json are dsh's own output, step N paired
//! with response 00N).

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

/// A fully-parsed model turn, in dsh's shape.
pub struct Turn {
    /// Content blocks in the order they first appeared in the stream.
    pub content: Vec<Value>,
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
        obj.insert("content".to_string(), Value::Array(self.content.clone()));
        obj.insert(
            "stopReason".to_string(),
            Value::String(self.stop_reason.clone()),
        );
        obj.insert("usage".to_string(), self.usage.clone());
        Value::Object(obj)
    }
}

/// Parse one raw SSE body streamed by Basalt for a single turn.
pub fn parse_stream(raw: &[u8]) -> Result<Turn, String> {
    let text =
        std::str::from_utf8(raw).map_err(|e| format!("stream is not valid UTF-8: {e}"))?;

    let mut content: Vec<Value> = Vec::new();
    // In-progress tool calls, keyed by their stream "index".
    let mut tools: BTreeMap<i64, ToolCall> = BTreeMap::new();
    // Position of each tool-call block inside `content`.
    let mut tool_positions: BTreeMap<i64, usize> = BTreeMap::new();
    let mut stop_reason: Option<String> = None;
    // (prompt_tokens, completion_tokens, cached_tokens) of the last usage chunk.
    let mut usage: Option<(i64, i64, i64)> = None;

    for line in text.lines() {
        // Skip empty lines and keep-alive comments.
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let Some(payload) = line.strip_prefix("data: ") else {
            continue;
        };
        if payload == "[DONE]" {
            break;
        }
        let chunk: Value =
            serde_json::from_str(payload).map_err(|e| format!("invalid JSON chunk: {e}"))?;

        if let Some(choices) = chunk.get("choices").and_then(Value::as_array) {
            for choice in choices {
                if let Some(delta) = choice.get("delta") {
                    if let Some(piece) = delta.get("reasoning_content").and_then(Value::as_str) {
                        append_text(&mut content, "reasoning", piece);
                    }
                    if let Some(piece) = delta.get("content").and_then(Value::as_str) {
                        append_text(&mut content, "text", piece);
                    }
                    if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                        for call in calls {
                            merge_tool_call(call, &mut content, &mut tools, &mut tool_positions);
                        }
                    }
                }
                if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                    stop_reason = Some(match reason {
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
            usage = Some((prompt_tokens, completion_tokens, cached_tokens));
        }
    }

    let stop_reason =
        stop_reason.ok_or_else(|| "stream ended without a finish_reason".to_string())?;
    let (prompt_tokens, completion_tokens, cached_tokens) = usage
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

    Ok(Turn {
        content,
        stop_reason,
        usage: Value::Object(usage_json),
    })
}

/// In-progress tool call. Id and name arrive with the first delta of an
/// index; arguments accumulate across later deltas of the same index.
struct ToolCall {
    arguments: String,
}

fn merge_tool_call(
    call: &Value,
    content: &mut Vec<Value>,
    tools: &mut BTreeMap<i64, ToolCall>,
    tool_positions: &mut BTreeMap<i64, usize>,
) {
    let index = call.get("index").and_then(Value::as_i64).unwrap_or(0);
    // First delta of an index opens its block; later deltas only append.
    tools.entry(index).or_insert_with(|| {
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
        tool_positions.insert(index, content.len());
        content.push(json!({
            "type": "tool-call",
            "id": id,
            "name": name,
            "arguments": "",
        }));
        ToolCall {
            arguments: String::new(),
        }
    });
    if let Some(argument) = call
        .pointer("/function/arguments")
        .and_then(Value::as_str)
    {
        let tool = tools.get_mut(&index).expect("index inserted above");
        tool.arguments.push_str(argument);
        let position = tool_positions[&index];
        content[position]["arguments"] = Value::String(tool.arguments.clone());
    }
}

/// Concatenate a delta into the single block of `kind`, creating it on the
/// first non-empty delta (an empty delta never creates a block).
fn append_text(content: &mut Vec<Value>, kind: &str, piece: &str) {
    if piece.is_empty() {
        return;
    }
    for block in content.iter_mut() {
        if block.get("type").and_then(Value::as_str) == Some(kind) {
            let merged = format!(
                "{}{}",
                block.get("text").and_then(Value::as_str).unwrap_or_default(),
                piece
            );
            block["text"] = Value::String(merged);
            return;
        }
    }
    content.push(json!({ "type": kind, "text": piece }));
}
