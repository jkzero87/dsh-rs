//! dsh-protocol — typed DeepSeek Harness session events.
//!
//! Session logs are JSONL: a header line (`{"type":"session",...}`) followed
//! by event lines (`{"type":...,"seq":...,"time":...,"data":{...}}`). dsh
//! writes each line as `JSON.stringify(encodeCurrentEvent(event))` (see
//! packages/session/session-persistence-jsonl/src/format.ts); the files are
//! zstd-compressed on disk, this crate deals with the decoded lines.
//!
//! The public API is two functions, plus a read-only fast path:
//!
//! - [`parse_line`]: one line -> [`Record`] (header, event, or raw passthrough)
//! - [`to_line`]: a [`Record`] -> one line, byte-identical to the input
//! - [`fast::parse_fast`]: one line -> [`fast::FastEvent`], borrowing only the
//!   fields dsh needs when it opens a session (see the [`fast`] module)
//!
//! Byte fidelity comes from keeping the original key order of every object
//! (a `keys` skeleton on each typed struct, extras in an ordered map) and
//! keeping numbers as exact source text (serde_json `arbitrary_precision`).
//! Lines serde_json cannot parse — in practice lines containing lone surrogate
//! escapes like `\ud83c`, which `JSON.stringify` emits and Node accepts but
//! serde_json rejects — are kept verbatim as [`Record::Raw`], so no real log
//! line is ever lost or altered. Event types without a typed variant become
//! [`EventData::Unknown`] and round-trip the same way; unknown types never
//! fail.

pub mod fast;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// An ordered JSON object: keys in source order.
pub type Extra = Map<String, Value>;

/// One parsed session-log line.
#[derive(Debug, Clone)]
pub enum Record {
    /// The first line of a session log: `{"type":"session", ...}`.
    /// Boxed: a SessionHeader is much larger than the other variants.
    Header(Box<SessionHeader>),
    /// One event line: `{"type":..., "seq":..., "time":..., "data":{...}, ...}`.
    /// Boxed: an Event is much larger than the other variants.
    Event(Box<Event>),
    /// A line serde_json cannot parse (e.g. one containing a lone surrogate
    /// escape). Kept verbatim so round-trips never lose or alter a line.
    Raw(String),
}

/// Why [`parse_line`] failed. Only empty input fails; every other line is
/// returned as a [`Record`] (unparseable shapes as [`Record::Raw`]).
#[derive(Debug, Clone)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ParseError {}

/// Parses one session-log line, with or without its trailing newline.
///
/// Never fails on unknown event types or shapes: unparseable JSON becomes
/// [`Record::Raw`], untyped events become [`EventData::Unknown`]. Only empty
/// input is an error.
pub fn parse_line(line: &str) -> Result<Record, ParseError> {
    let trimmed = line.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return Err(ParseError("empty line".to_string()));
    }
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => return Ok(Record::Raw(trimmed.to_string())),
    };
    let top_keys: Vec<String> = match &value {
        Value::Object(m) => m.keys().cloned().collect(),
        _ => return Ok(Record::Raw(trimmed.to_string())),
    };

    // Header: type "session" and no seq.
    let header_like = matches!(&value, Value::Object(m)
        if m.get("type").and_then(Value::as_str) == Some("session") && !m.contains_key("seq"));
    if header_like {
        return match serde_json::from_value::<SessionHeader>(value) {
            Ok(mut header) => {
                header.keys = top_keys;
                Ok(Record::Header(Box::new(header)))
            }
            Err(_) => Ok(Record::Raw(trimmed.to_string())),
        };
    }

    // Event envelope: type (string), seq and time (integers) are required.
    let Value::Object(map) = &value else {
        return Ok(Record::Raw(trimmed.to_string()));
    };
    let Some(ty) = map.get("type").and_then(Value::as_str) else {
        return Ok(Record::Raw(trimmed.to_string()));
    };
    let (Some(seq), Some(time)) = (
        map.get("seq").and_then(Value::as_u64),
        map.get("time").and_then(Value::as_u64),
    ) else {
        return Ok(Record::Raw(trimmed.to_string()));
    };
    let ty = ty.to_string();

    let (data_keys, data) = match map.get("data") {
        Some(dv @ Value::Object(dm)) => {
            let keys: Vec<String> = dm.keys().cloned().collect();
            let data = parse_event_data(&ty, dv);
            (keys, data)
        }
        Some(other) => (Vec::new(), EventData::Unknown(other.clone())),
        None => (Vec::new(), EventData::Unknown(Value::Null)),
    };

    let extra: Extra = map
        .iter()
        .filter(|(k, _)| {
            k.as_str() != "type" && k.as_str() != "seq" && k.as_str() != "time" && k.as_str() != "data"
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    Ok(Record::Event(Box::new(Event {
        ty,
        seq,
        time,
        data,
        extra,
        top_keys,
        data_keys,
    })))
}

/// Serializes one record back to a line, byte-identical to the parsed input
/// (without a trailing newline).
pub fn to_line(record: &Record) -> String {
    let mut out = String::with_capacity(256);
    match record {
        Record::Raw(s) => out.push_str(s),
        Record::Header(h) => h.write_json(&mut out),
        Record::Event(e) => e.write_json(&mut out),
    }
    out
}

/// One event line: the envelope (`type`, `seq`, `time`, `data`, plus extras
/// such as `surfaceOp` / `sourceEventSeqs`) and the parsed data.
#[derive(Debug, Clone)]
pub struct Event {
    /// Event type, e.g. `"tool/call"`.
    pub ty: String,
    pub seq: u64,
    pub time: u64,
    pub data: EventData,
    /// Envelope keys beyond type/seq/time/data, in source order.
    pub extra: Extra,
    /// Original key order of the line (round-trip skeleton).
    pub top_keys: Vec<String>,
    /// Original key order of the data object (round-trip skeleton); empty
    /// when data is not an object.
    pub data_keys: Vec<String>,
}

/// Parsed event data: a typed variant for the known event types, the raw
/// value for anything else (unknown type, or fields that did not match).
#[derive(Debug, Clone)]
pub enum EventData {
    TurnStart(TurnStartData),
    TurnEnd(TurnEndData),
    StepStart(StepStartData),
    StepEnd(StepEndData),
    UserMessage(UserMessageData),
    AssistantMessage(AssistantMessageData),
    ToolCall(ToolCallData),
    ToolResult(ToolResultData),
    ApprovalAsked(ApprovalAskedData),
    ApprovalDecided(ApprovalDecidedData),
    CompactionStart(CompactionStartData),
    CompactionSummary(CompactionSummaryData),
    CompactionEnd(CompactionEndData),
    CompactionPrune(CompactionPruneData),
    /// Any event type without a typed variant, or a typed variant whose
    /// fields did not match: kept as the raw JSON value.
    Unknown(Value),
}

/// The first line of a session log.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHeader {
    #[serde(rename = "type")]
    pub record_type: SessionRecordType,
    pub version: u64,
    pub id: String,
    pub created_at: u64,
    pub cwd: Option<String>,
    pub parent_session: Option<String>,
    pub is_seeded: bool,
    pub origin: Option<String>,
    pub delegation_depth: Option<u64>,
    pub agent_preset: Option<String>,
    /// Keys beyond the known header fields, in source order.
    #[serde(flatten)]
    pub extra: Extra,
    /// Original key order of the header line (filled by the parser).
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub enum SessionRecordType {
    #[serde(rename = "session")]
    Session,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnStartData {
    pub turn: u64,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEndData {
    pub turn: u64,
    pub reason: TurnEndReason,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEndReason {
    /// `"completed"`, `"aborted"`, `"error"`, `"max-tokens"`, `"interrupted"`.
    pub kind: String,
    /// Extra fields of the reason object (e.g. `reason` for aborted turns,
    /// `error` for error turns).
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepStartData {
    pub turn: u64,
    pub step: u64,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepEndData {
    pub turn: u64,
    pub step: u64,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserMessageData {
    pub role: String,
    pub content: Value,
    /// dsh always writes a source; a hand-built log may omit it, and the
    /// session listing counts a source-less message as user (dsh-rs's
    /// rule for `session/list`).
    #[serde(default)]
    pub source: Value,
    pub id: String,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessageData {
    pub turn: u64,
    pub step: u64,
    pub message: Value,
    pub usage: Option<Usage>,
    pub interrupted: Option<bool>,
    pub stream: Value,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: u64,
    pub cache_read_tokens: Option<u64>,
    pub output_tokens: u64,
    /// `totalTokens` and any future fields.
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallData {
    pub turn: u64,
    pub step: u64,
    pub call_id: String,
    pub name: String,
    pub arguments: String,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultData {
    pub turn: u64,
    pub step: u64,
    pub message: Value,
    pub error: Option<ToolError>,
    pub meta: Option<Value>,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolError {
    pub name: String,
    pub code: String,
    pub reason: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalAskedData {
    pub id: String,
    pub tool_name: String,
    pub call_id: Option<String>,
    pub reason: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalDecidedData {
    pub id: String,
    pub outcome: String,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionStartData {
    pub compaction_id: String,
    pub source_command_id: Option<String>,
    /// Null on the lines that carry a `sourceCommandId`.
    pub turn: Option<u64>,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionSummaryData {
    pub compaction_id: String,
    pub source_command_id: Option<String>,
    pub shadowed_range: Value,
    pub shadowed_seqs: Value,
    pub shadowed_token_count: u64,
    pub max_tokens: u64,
    pub usage: Option<Usage>,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionEndData {
    pub compaction_id: String,
    pub source_command_id: Option<String>,
    /// Null on the lines that carry a `sourceCommandId`.
    pub turn: Option<u64>,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionPruneData {
    pub shadowed_range: Value,
    pub shadowed_seqs: Value,
    pub shadowed_token_count: u64,
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(skip)]
    pub keys: Vec<String>,
}

/// Typed objects keep their original JSON key order so [`to_line`] can
/// reproduce it exactly (serde's flatten would reorder known fields first).
pub trait Skeleton {
    fn set_keys(&mut self, keys: Vec<String>);
    fn obj_keys(&self) -> &[String];
}

macro_rules! impl_skeleton {
    ($($t:ty),* $(,)?) => {
        $(
            impl Skeleton for $t {
                fn set_keys(&mut self, keys: Vec<String>) { self.keys = keys; }
                fn obj_keys(&self) -> &[String] { &self.keys }
            }
        )*
    };
}

impl_skeleton!(
    SessionHeader, TurnStartData, TurnEndData, TurnEndReason, StepStartData,
    StepEndData, UserMessageData, AssistantMessageData, Usage, ToolCallData,
    ToolResultData, ToolError, ApprovalAskedData, ApprovalDecidedData,
    CompactionStartData, CompactionSummaryData, CompactionEndData,
    CompactionPruneData,
);

/// One value slot of a typed object, used by the skeleton writer.
enum Field<'a> {
    U64(u64),
    Str(&'a str),
    Bool(bool),
    Null,
    Value(&'a Value),
    Nested(&'a dyn WriteJson),
}

trait WriteJson {
    fn write_json(&self, out: &mut String);
}

/// Writes an object from its key-order skeleton: every key in `keys` is
/// written with the value `lookup` returns for it. A key that is in the
/// skeleton but has no source (typed or extra) is written as `null`; this
/// cannot happen for records produced by [`parse_line`].
fn write_object<'a, F>(out: &mut String, keys: &'a [String], lookup: F)
where
    F: Fn(&str) -> Option<Field<'a>>,
{
    out.push('{');
    for (i, key) in keys.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_string(out, key);
        out.push(':');
        match lookup(key) {
            Some(Field::U64(n)) => push_u64(out, n),
            Some(Field::Str(s)) => push_json_string(out, s),
            Some(Field::Bool(b)) => out.push_str(if b { "true" } else { "false" }),
            Some(Field::Null) => out.push_str("null"),
            Some(Field::Value(v)) => push_value(out, v),
            Some(Field::Nested(n)) => n.write_json(out),
            None => out.push_str("null"),
        }
    }
    out.push('}');
}

fn push_json_string(out: &mut String, s: &str) {
    out.push_str(
        &serde_json::to_string(s).expect("serializing a &str cannot fail"),
    );
}

fn push_value(out: &mut String, v: &Value) {
    out.push_str(
        &serde_json::to_string(v).expect("serializing a Value cannot fail"),
    );
}

fn push_u64(out: &mut String, n: u64) {
    out.push_str(&n.to_string());
}

impl WriteJson for SessionHeader {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "type" => Some(Field::Str("session")),
            "version" => Some(Field::U64(self.version)),
            "id" => Some(Field::Str(&self.id)),
            "createdAt" => Some(Field::U64(self.created_at)),
            "cwd" => Some(match &self.cwd {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            "parentSession" => Some(match &self.parent_session {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            "isSeeded" => Some(Field::Bool(self.is_seeded)),
            "origin" => Some(match &self.origin {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            "delegationDepth" => Some(match self.delegation_depth {
                Some(v) => Field::U64(v),
                None => Field::Null,
            }),
            "agentPreset" => Some(match &self.agent_preset {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for Event {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.top_keys, |key| match key {
            "type" => Some(Field::Str(&self.ty)),
            "seq" => Some(Field::U64(self.seq)),
            "time" => Some(Field::U64(self.time)),
            "data" => Some(Field::Nested(&self.data)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for EventData {
    fn write_json(&self, out: &mut String) {
        match self {
            EventData::Unknown(v) => push_value(out, v),
            EventData::TurnStart(d) => d.write_json(out),
            EventData::TurnEnd(d) => d.write_json(out),
            EventData::StepStart(d) => d.write_json(out),
            EventData::StepEnd(d) => d.write_json(out),
            EventData::UserMessage(d) => d.write_json(out),
            EventData::AssistantMessage(d) => d.write_json(out),
            EventData::ToolCall(d) => d.write_json(out),
            EventData::ToolResult(d) => d.write_json(out),
            EventData::ApprovalAsked(d) => d.write_json(out),
            EventData::ApprovalDecided(d) => d.write_json(out),
            EventData::CompactionStart(d) => d.write_json(out),
            EventData::CompactionSummary(d) => d.write_json(out),
            EventData::CompactionEnd(d) => d.write_json(out),
            EventData::CompactionPrune(d) => d.write_json(out),
        }
    }
}

impl WriteJson for TurnStartData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "turn" => Some(Field::U64(self.turn)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for TurnEndData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "turn" => Some(Field::U64(self.turn)),
            "reason" => Some(Field::Nested(&self.reason)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for TurnEndReason {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "kind" => Some(Field::Str(&self.kind)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for StepStartData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "turn" => Some(Field::U64(self.turn)),
            "step" => Some(Field::U64(self.step)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for StepEndData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "turn" => Some(Field::U64(self.turn)),
            "step" => Some(Field::U64(self.step)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for UserMessageData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "role" => Some(Field::Str(&self.role)),
            "content" => Some(Field::Value(&self.content)),
            "source" => Some(Field::Value(&self.source)),
            "id" => Some(Field::Str(&self.id)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for AssistantMessageData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "turn" => Some(Field::U64(self.turn)),
            "step" => Some(Field::U64(self.step)),
            "message" => Some(Field::Value(&self.message)),
            "usage" => Some(match &self.usage {
                Some(u) => Field::Nested(u),
                None => Field::Null,
            }),
            "interrupted" => Some(match self.interrupted {
                Some(b) => Field::Bool(b),
                None => Field::Null,
            }),
            "stream" => Some(Field::Value(&self.stream)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for Usage {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "inputTokens" => Some(Field::U64(self.input_tokens)),
            "cacheReadTokens" => Some(match self.cache_read_tokens {
                Some(v) => Field::U64(v),
                None => Field::Null,
            }),
            "outputTokens" => Some(Field::U64(self.output_tokens)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for ToolCallData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "turn" => Some(Field::U64(self.turn)),
            "step" => Some(Field::U64(self.step)),
            "callId" => Some(Field::Str(&self.call_id)),
            "name" => Some(Field::Str(&self.name)),
            "arguments" => Some(Field::Str(&self.arguments)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for ToolResultData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "turn" => Some(Field::U64(self.turn)),
            "step" => Some(Field::U64(self.step)),
            "message" => Some(Field::Value(&self.message)),
            "error" => Some(match &self.error {
                Some(e) => Field::Nested(e),
                None => Field::Null,
            }),
            "meta" => Some(match &self.meta {
                Some(v) => Field::Value(v),
                None => Field::Null,
            }),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for ToolError {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "name" => Some(Field::Str(&self.name)),
            "code" => Some(Field::Str(&self.code)),
            "reason" => Some(match &self.reason {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for ApprovalAskedData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "id" => Some(Field::Str(&self.id)),
            "toolName" => Some(Field::Str(&self.tool_name)),
            "callId" => Some(match &self.call_id {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            "reason" => Some(match &self.reason {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for ApprovalDecidedData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "id" => Some(Field::Str(&self.id)),
            "outcome" => Some(Field::Str(&self.outcome)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for CompactionStartData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "compactionId" => Some(Field::Str(&self.compaction_id)),
            "sourceCommandId" => Some(match &self.source_command_id {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            "turn" => Some(match self.turn {
                Some(v) => Field::U64(v),
                None => Field::Null,
            }),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for CompactionSummaryData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "compactionId" => Some(Field::Str(&self.compaction_id)),
            "sourceCommandId" => Some(match &self.source_command_id {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            "shadowedRange" => Some(Field::Value(&self.shadowed_range)),
            "shadowedSeqs" => Some(Field::Value(&self.shadowed_seqs)),
            "shadowedTokenCount" => Some(Field::U64(self.shadowed_token_count)),
            "maxTokens" => Some(Field::U64(self.max_tokens)),
            "usage" => Some(match &self.usage {
                Some(u) => Field::Nested(u),
                None => Field::Null,
            }),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for CompactionEndData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "compactionId" => Some(Field::Str(&self.compaction_id)),
            "sourceCommandId" => Some(match &self.source_command_id {
                Some(s) => Field::Str(s),
                None => Field::Null,
            }),
            "turn" => Some(match self.turn {
                Some(v) => Field::U64(v),
                None => Field::Null,
            }),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

impl WriteJson for CompactionPruneData {
    fn write_json(&self, out: &mut String) {
        write_object(out, &self.keys, |key| match key {
            "shadowedRange" => Some(Field::Value(&self.shadowed_range)),
            "shadowedSeqs" => Some(Field::Value(&self.shadowed_seqs)),
            "shadowedTokenCount" => Some(Field::U64(self.shadowed_token_count)),
            _ => self.extra.get(key).map(Field::Value),
        });
    }
}

/// Parses a typed variant from a data object, filling its key skeleton.
fn typed_data<T: Skeleton + DeserializeOwned>(data: &Value) -> Option<T> {
    let mut v: T = serde_json::from_value(data.clone()).ok()?;
    if let Value::Object(o) = data {
        v.set_keys(o.keys().cloned().collect());
    }
    Some(v)
}

/// Fills the skeleton of a nested optional typed object from the source.
fn fill_nested<T: Skeleton>(source: &Value, field: &str, slot: &mut Option<T>) {
    if let (Some(t), Some(Value::Object(o))) = (slot.as_mut(), source.get(field)) {
        t.set_keys(o.keys().cloned().collect());
    }
}

/// Fills the skeleton of a nested required typed object from the source.
fn fill_nested_req<T: Skeleton>(source: &Value, field: &str, t: &mut T) {
    if let Some(Value::Object(o)) = source.get(field) {
        t.set_keys(o.keys().cloned().collect());
    }
}

fn parse_event_data(ty: &str, data: &Value) -> EventData {
    match ty {
        "turn/start" => match typed_data::<TurnStartData>(data) {
            Some(d) => EventData::TurnStart(d),
            None => EventData::Unknown(data.clone()),
        },
        "turn/end" => match typed_data::<TurnEndData>(data) {
            Some(mut d) => {
                fill_nested_req(data, "reason", &mut d.reason);
                EventData::TurnEnd(d)
            }
            None => EventData::Unknown(data.clone()),
        },
        "step/start" => match typed_data::<StepStartData>(data) {
            Some(d) => EventData::StepStart(d),
            None => EventData::Unknown(data.clone()),
        },
        "step/end" => match typed_data::<StepEndData>(data) {
            Some(d) => EventData::StepEnd(d),
            None => EventData::Unknown(data.clone()),
        },
        "user/message" => match typed_data::<UserMessageData>(data) {
            Some(d) => EventData::UserMessage(d),
            None => EventData::Unknown(data.clone()),
        },
        "assistant/message" => match typed_data::<AssistantMessageData>(data) {
            Some(mut d) => {
                fill_nested(data, "usage", &mut d.usage);
                EventData::AssistantMessage(d)
            }
            None => EventData::Unknown(data.clone()),
        },
        "tool/call" => match typed_data::<ToolCallData>(data) {
            Some(d) => EventData::ToolCall(d),
            None => EventData::Unknown(data.clone()),
        },
        "tool/result" => match typed_data::<ToolResultData>(data) {
            Some(mut d) => {
                fill_nested(data, "error", &mut d.error);
                EventData::ToolResult(d)
            }
            None => EventData::Unknown(data.clone()),
        },
        "approval/asked" => match typed_data::<ApprovalAskedData>(data) {
            Some(d) => EventData::ApprovalAsked(d),
            None => EventData::Unknown(data.clone()),
        },
        "approval/decided" => match typed_data::<ApprovalDecidedData>(data) {
            Some(d) => EventData::ApprovalDecided(d),
            None => EventData::Unknown(data.clone()),
        },
        "compaction/start" => match typed_data::<CompactionStartData>(data) {
            Some(d) => EventData::CompactionStart(d),
            None => EventData::Unknown(data.clone()),
        },
        "compaction/summary" => match typed_data::<CompactionSummaryData>(data) {
            Some(mut d) => {
                fill_nested(data, "usage", &mut d.usage);
                EventData::CompactionSummary(d)
            }
            None => EventData::Unknown(data.clone()),
        },
        "compaction/end" => match typed_data::<CompactionEndData>(data) {
            Some(d) => EventData::CompactionEnd(d),
            None => EventData::Unknown(data.clone()),
        },
        "compaction/prune" => match typed_data::<CompactionPruneData>(data) {
            Some(d) => EventData::CompactionPrune(d),
            None => EventData::Unknown(data.clone()),
        },
        _ => EventData::Unknown(data.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(line: &str) -> String {
        to_line(&parse_line(line).expect("parse"))
    }

    #[test]
    fn round_trips_an_event_line() {
        let line = r#"{"type":"tool/call","seq":7,"time":1791814610767,"data":{"turn":3,"step":1,"callId":"c1","name":"bash","arguments":"{\"cmd\":\"ls\"}"},"surfaceOp":"x"}"#;
        assert_eq!(rt(line), line);
        assert_eq!(rt(&format!("{line}\n")), line);
    }

    #[test]
    fn keeps_key_order_and_untyped_data_keys() {
        // "step" is not a typed field of turn/start: it lands in extra, and
        // the original key order must survive.
        let line = r#"{"type":"turn/start","seq":1,"time":2,"data":{"step":9,"turn":3},"surfaceOp":"y"}"#;
        assert_eq!(rt(line), line);
    }

    #[test]
    fn lone_surrogate_line_passes_through_raw() {
        let line = "{\"type\":\"tool/result\",\"seq\":1,\"time\":2,\"data\":{\"message\":\"\\ud83c\"}}";
        match parse_line(line).expect("parse") {
            Record::Raw(s) => assert_eq!(s, line),
            other => panic!("expected Raw, got {other:?}"),
        }
        assert_eq!(rt(line), line);
    }

    #[test]
    fn unknown_event_type_is_not_a_failure() {
        let line = r#"{"type":"future/thing","seq":1,"time":2,"data":{"a":[1,2,{"b":null}]},"surfaceOp":"z"}"#;
        assert_eq!(rt(line), line);
        match parse_line(line).expect("parse") {
            Record::Event(e) => assert!(matches!(e.data, EventData::Unknown(_))),
            other => panic!("expected Event, got {other:?}"),
        }
    }

    #[test]
    fn header_round_trips_and_typed() {
        let line = r#"{"type":"session","version":4,"id":"s1","createdAt":1791814610767,"cwd":"/tmp","isSeeded":false,"delegationDepth":0}"#;
        assert_eq!(rt(line), line);
        match parse_line(line).expect("parse") {
            Record::Header(h) => {
                assert_eq!(h.version, 4);
                assert_eq!(h.id, "s1");
                assert_eq!(h.cwd.as_deref(), Some("/tmp"));
                assert_eq!(h.delegation_depth, Some(0));
            }
            other => panic!("expected Header, got {other:?}"),
        }
    }

    #[test]
    fn usage_fields_are_typed() {
        let line = r#"{"type":"assistant/message","seq":1,"time":2,"data":{"turn":1,"step":2,"message":{},"usage":{"cacheReadTokens":5,"inputTokens":10,"outputTokens":3,"totalTokens":13},"stream":{}}}"#;
        assert_eq!(rt(line), line);
        match parse_line(line).expect("parse") {
            Record::Event(e) => match e.data {
                EventData::AssistantMessage(d) => {
                    let u = d.usage.expect("usage");
                    assert_eq!(u.input_tokens, 10);
                    assert_eq!(u.cache_read_tokens, Some(5));
                    assert_eq!(u.output_tokens, 3);
                    assert_eq!(u.extra.get("totalTokens"), Some(&Value::from(13)));
                    assert_eq!(
                        u.keys,
                        vec!["cacheReadTokens", "inputTokens", "outputTokens", "totalTokens"]
                    );
                }
                other => panic!("expected AssistantMessage, got {other:?}"),
            },
            other => panic!("expected Event, got {other:?}"),
        }
    }

    #[test]
    fn null_turn_and_missing_optional_keys() {
        // compaction/start with turn: null (the sourceCommandId shape).
        let line = r#"{"type":"compaction/start","seq":1,"time":2,"data":{"compactionId":"c1","sourceCommandId":"cmd1","turn":null}}"#;
        assert_eq!(rt(line), line);
        match parse_line(line).expect("parse") {
            Record::Event(e) => match e.data {
                EventData::CompactionStart(d) => {
                    assert_eq!(d.source_command_id.as_deref(), Some("cmd1"));
                    assert_eq!(d.turn, None);
                }
                other => panic!("expected CompactionStart, got {other:?}"),
            },
            other => panic!("expected Event, got {other:?}"),
        }
    }

    #[test]
    fn empty_line_is_an_error() {
        assert!(parse_line("").is_err());
        assert!(parse_line("\n").is_err());
    }
}
