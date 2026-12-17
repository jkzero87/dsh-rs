//! fast — the read path for dsh session logs.
//!
//! [`parse_fast`] borrows the few fields dsh needs when it opens a session
//! (event type, seq, time, and per-type data fields) straight out of the line
//! text: strings are `Cow<str>` that point into the input when they contain no
//! escapes, and every other field is skipped without being stored. This is the
//! counterpart of [`crate::parse_line`] + [`crate::to_line`], which keep every
//! byte for lossless round-trips; the two agree on all fields read here (the
//! oracle binary checks that on every real log line).
//!
//! Lines the fast path cannot read return [`Err`]: the session header (no
//! `seq`/`time` to report) and lines serde_json rejects before the borrowed
//! fields — e.g. a lone-surrogate escape (`\ud83c`) inside one of the fields
//! the fast path reads. A lone surrogate inside a field the fast path skips
//! does not fail it: serde_json does not validate strings it skips, and
//! Node's `JSON.parse` accepts those lines too (the three real-log
//! `tool/result` lines with a surrogate in `data.message` are read, while the
//! lossless path keeps them [`Record::Raw`](crate::Record::Raw)).

use crate::ParseError;
use serde::Deserialize;
use std::borrow::Cow;

/// One session event, read-only: the envelope plus the fields dsh needs per
/// event type. Fields are only set for the type that owns them:
///
/// - `tool/call`: [`call_id`](`FastEvent::call_id`), [`name`](`FastEvent::name`)
/// - `assistant/message`: [`input_tokens`](`FastEvent::input_tokens`),
///   [`cache_read_tokens`](`FastEvent::cache_read_tokens`),
///   [`output_tokens`](`FastEvent::output_tokens`) (all `None` when the line
///   carries no `usage` object, as `cache_read_tokens` is when the key is absent)
/// - `approval/asked`: [`tool_name`](`FastEvent::tool_name`)
/// - `approval/decided`: [`outcome`](`FastEvent::outcome`)
///
/// Every other event type carries only `ty`, `seq` and `time`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastEvent<'a> {
    /// Event type, e.g. `"tool/call"`.
    pub ty: Cow<'a, str>,
    pub seq: u64,
    pub time: u64,
    /// `tool/call`
    pub call_id: Option<Cow<'a, str>>,
    /// `tool/call`
    pub name: Option<Cow<'a, str>>,
    /// `assistant/message` (`usage.inputTokens`)
    pub input_tokens: Option<u64>,
    /// `assistant/message` (`usage.cacheReadTokens`; absent in some lines)
    pub cache_read_tokens: Option<u64>,
    /// `assistant/message` (`usage.outputTokens`)
    pub output_tokens: Option<u64>,
    /// `approval/asked`
    pub tool_name: Option<Cow<'a, str>>,
    /// `approval/decided`
    pub outcome: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct FastLine<'a> {
    #[serde(rename = "type")]
    ty: Cow<'a, str>,
    seq: u64,
    time: u64,
    #[serde(borrow, default)]
    data: FastData<'a>,
}

/// Only the keys the read path needs; serde skips every other key without
/// storing it. Field names were checked against every event type in the real
/// logs (`scratch/fastprobe.mjs`): `callId`, `name`, `toolName`, `outcome` are
/// always strings where they appear, and `usage` always has the same shape.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct FastData<'a> {
    #[serde(borrow, default)]
    call_id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    tool_name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    outcome: Option<Cow<'a, str>>,
    #[serde(default)]
    usage: Option<FastUsage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FastUsage {
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

/// Parses one session-log line, with or without its trailing newline, into a
/// [`FastEvent`]. Errs on empty input, on lines that do not carry `type`,
/// `seq` and `time` (the session header is one), and on lines serde_json
/// rejects before the borrowed fields (e.g. a lone-surrogate escape inside a
/// read field). Strings in skipped fields are not validated: a lone surrogate
/// in a skipped field reads fine, as it does in Node.
pub fn parse_fast(line: &str) -> Result<FastEvent<'_>, ParseError> {
    let trimmed = line.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return Err(ParseError("empty line".to_string()));
    }
    let env: FastLine<'_> = serde_json::from_str(trimmed)
        .map_err(|e| ParseError(format!("fast parse failed: {e}")))?;
    let mut ev = FastEvent {
        ty: env.ty,
        seq: env.seq,
        time: env.time,
        call_id: None,
        name: None,
        input_tokens: None,
        cache_read_tokens: None,
        output_tokens: None,
        tool_name: None,
        outcome: None,
    };
    match ev.ty.as_ref() {
        "tool/call" => {
            ev.call_id = env.data.call_id;
            ev.name = env.data.name;
        }
        "assistant/message" => {
            if let Some(u) = env.data.usage {
                ev.input_tokens = u.input_tokens;
                ev.cache_read_tokens = u.cache_read_tokens;
                ev.output_tokens = u.output_tokens;
            }
        }
        "approval/asked" => {
            ev.tool_name = env.data.tool_name;
        }
        "approval/decided" => {
            ev.outcome = env.data.outcome;
        }
        _ => {}
    }
    Ok(ev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_call_borrows_call_id_and_name() {
        let line = r#"{"type":"tool/call","seq":3,"time":17,"data":{"turn":1,"step":2,"callId":"c1","name":"bash","arguments":"{}"}}"#;
        let ev = parse_fast(line).expect("parse");
        assert_eq!(ev.ty, "tool/call");
        assert_eq!(ev.seq, 3);
        assert_eq!(ev.time, 17);
        assert_eq!(ev.call_id.as_deref(), Some("c1"));
        assert_eq!(ev.name.as_deref(), Some("bash"));
        assert!(ev.call_id.as_deref().unwrap().as_ptr() != ev.name.as_deref().unwrap().as_ptr());
    }

    #[test]
    fn assistant_message_reads_usage() {
        let line = r#"{"type":"assistant/message","seq":4,"time":17,"data":{"turn":1,"step":1,"message":{},"usage":{"inputTokens":10,"cacheReadTokens":5,"outputTokens":2,"totalTokens":12},"stream":[]}}"#;
        let ev = parse_fast(line).expect("parse");
        assert_eq!(ev.input_tokens, Some(10));
        assert_eq!(ev.cache_read_tokens, Some(5));
        assert_eq!(ev.output_tokens, Some(2));
    }

    #[test]
    fn assistant_message_without_usage_or_cache_read() {
        let line = r#"{"type":"assistant/message","seq":5,"time":17,"data":{"turn":1,"step":1,"message":{},"usage":{"inputTokens":1,"outputTokens":0},"interrupted":true,"stream":[]}}"#;
        let ev = parse_fast(line).expect("parse");
        assert_eq!(ev.input_tokens, Some(1));
        assert_eq!(ev.cache_read_tokens, None);
        assert_eq!(ev.output_tokens, Some(0));
        let line2 = r#"{"type":"assistant/message","seq":6,"time":17,"data":{"turn":1,"step":1,"message":{},"interrupted":true,"stream":[]}}"#;
        let ev2 = parse_fast(line2).expect("parse");
        assert_eq!(ev2.input_tokens, None);
    }

    #[test]
    fn approval_types_read_their_fields() {
        let asked = parse_fast(
            r#"{"type":"approval/asked","seq":7,"time":17,"data":{"id":"a1","toolName":"exec","callId":"c1","reason":null}}"#,
        )
        .expect("parse");
        assert_eq!(asked.tool_name.as_deref(), Some("exec"));
        let decided = parse_fast(
            r#"{"type":"approval/decided","seq":8,"time":17,"data":{"id":"a1","outcome":"allow"}}"#,
        )
        .expect("parse");
        assert_eq!(decided.outcome.as_deref(), Some("allow"));
    }

    #[test]
    fn other_types_carry_only_envelope() {
        let ev = parse_fast(
            r#"{"type":"turn/start","seq":9,"time":17,"data":{"turn":1}}"#,
        )
        .expect("parse");
        assert_eq!(ev.ty, "turn/start");
        assert_eq!(ev.seq, 9);
        assert_eq!(ev.time, 17);
        assert!(ev.call_id.is_none() && ev.name.is_none());
    }

    #[test]
    fn lone_surrogate_in_a_read_field_errs() {
        // serde_json validates strings it deserializes into the target type.
        assert!(
            parse_fast(
                r#"{"type":"tool/call","seq":1,"time":2,"data":{"turn":1,"step":1,"callId":"\ud83c","name":"x","arguments":"{}"}}"#
            )
            .is_err()
        );
    }

    #[test]
    fn lone_surrogate_in_a_skipped_field_is_read() {
        // serde_json does not validate strings it skips, so a surrogate in
        // data.message does not fail the fast path (real-log case: the three
        // tool/result lines the lossless path keeps Raw; Node reads them).
        let ev = parse_fast(
            r#"{"type":"tool/result","seq":55,"time":2,"data":{"turn":1,"step":4,"message":{"role":"tool","content":"\ud83c"},"meta":null}}"#,
        )
        .expect("parse");
        assert_eq!(ev.ty, "tool/result");
        assert_eq!(ev.seq, 55);
        assert_eq!(ev.time, 2);
    }

    #[test]
    fn header_and_empty_lines_err() {
        // Session header: no seq/time.
        assert!(parse_fast(r#"{"type":"session","version":1,"id":"s"}"#).is_err());
        assert!(parse_fast("").is_err());
        assert!(parse_fast("\n").is_err());
    }
}
