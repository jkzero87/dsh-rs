//! Mirrors `serve/frontend.py`'s `openai_to_messages`: request body -> internal
//! messages, unwrapped tool specs and the thinking effort. Error messages are
//! the same strings Basalt's ValueError would carry.

use serde_json::Value;

use crate::pyfmt;

// ---------------------------------------------------------------- roles

pub enum Role {
    System,
    User,
    Assistant,
    Tool,
    /// Any other string; the encoder rejects it (validate first, like Basalt).
    Other(String),
}

// -------------------------------------------------------------- content

pub enum Content {
    /// One text blob (`_text_of` joining a one-part list, or a plain string).
    Text(String),
    /// Several text parts (`TextParts`), rendered one data segment each.
    Parts(Vec<String>),
}

// ----------------------------------------------------------- tool calls

pub enum ArgVal {
    /// A parsed or literal JSON value (rendered with py_json unless a string).
    J(Value),
    /// A raw unparsable argument string (rendered verbatim).
    R(String),
}

pub enum Args {
    Empty,
    Pairs(Vec<(String, ArgVal)>),
}

pub struct ToolCall {
    /// `c.get("id")`, kept only when a non-empty string (reordering key).
    pub id: Option<String>,
    pub name: String,
    pub args: Args,
}

// ----------------------------------------------------------------- msg

pub struct IntMsg {
    pub role: Role,
    pub content: Content,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    /// Tool messages: `tool_call_id`, kept only when a non-empty string.
    pub call_id: Option<String>,
}

// ---------------------------------------------------------------- tools

pub enum ToolSpec {
    /// Already in `{type: function, function: ...}` shape: render as-is.
    AsIs(Value),
    /// A function schema: render as `{"type": "function", "function": ...}`.
    Wrapped(Value),
}

// -------------------------------------------------------------- effort

#[derive(PartialEq, Clone, Copy)]
pub enum Effort {
    Off,
    Low,
    High,
    Xhigh,
}

// ------------------------------------------------------------- convert

/// (internal messages, tool specs or None, thinking effort).
pub type Converted = (Vec<IntMsg>, Option<Vec<ToolSpec>>, Effort);

pub fn convert(body: &Value) -> Result<Converted, String> {
    let msgs = convert_messages(body)?;
    let tools = convert_tools(body)?;
    let effort = thinking_effort(body)?;
    Ok((msgs, tools, effort))
}

// ------------------------------------------------------------- messages

fn convert_messages(body: &Value) -> Result<Vec<IntMsg>, String> {
    let list = object_list(body.get("messages"), "messages")?;
    let mut msgs: Vec<IntMsg> = Vec::with_capacity(list.len());
    for m in &list {
        let role_raw = m
            .get("role")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("each message must have a string role")?;
        let role = match role_raw {
            "developer" | "system" => Role::System,
            "user" => Role::User,
            "assistant" => Role::Assistant,
            "tool" => Role::Tool,
            other => Role::Other(other.to_string()),
        };
        let content = parts_of(m.get("content"))?;
        let call_id = if matches!(role, Role::Tool) {
            id_str(m.get("tool_call_id"))
        } else {
            None
        };
        let reasoning = match m.get("reasoning_content") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err("reasoning_content must be a string".to_string()),
        };
        let tool_calls = if pyfmt::py_truthy(m.get("tool_calls").unwrap_or(&Value::Null)) {
            let tc_list = object_list(m.get("tool_calls"), "tool_calls")?;
            let mut calls = Vec::with_capacity(tc_list.len());
            for c in &tc_list {
                let fn_ = c.get("function").unwrap_or(c);
                if !fn_.is_object() {
                    return Err(
                        "tool_calls must be a list of objects (each with a \"function\" object)"
                            .to_string(),
                    );
                }
                let name = fn_
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or("each tool call must have a string name")?;
                let args = normalize_args(fn_.get("arguments"));
                calls.push(ToolCall {
                    id: id_str(c.get("id")),
                    name: name.to_string(),
                    args,
                });
            }
            calls
        } else {
            Vec::new()
        };
        msgs.push(IntMsg {
            role,
            content,
            reasoning,
            tool_calls,
            call_id,
        });
    }
    order_tool_results(&mut msgs);
    late_system_to_user(&mut msgs);
    Ok(msgs)
}

/// `_parts_of` + `_text_of`: the one form of message content in every API.
/// Media and document parts are outside this piece's text-only scope; Basalt
/// renders them, this crate errors (documented deviation).
fn parts_of(content: Option<&Value>) -> Result<Content, String> {
    let content = match content {
        // _parts_of: None (missing key or JSON null) -> _text_of(None) -> "".
        None | Some(Value::Null) => return Ok(Content::Text(String::new())),
        Some(c) => c,
    };
    match content {
        Value::Object(_) => {
            let one = vec![content.clone()];
            parts_from_list(&one)
        }
        Value::String(s) => Ok(Content::Text((*s).to_string())),
        Value::Array(a) => parts_from_list(a),
        _ => Err("content must be a string, list, or object".to_string()),
    }
}

fn parts_from_list(list: &[Value]) -> Result<Content, String> {
    // has_document: Basalt expands document parts to text + page images.
    for p in list {
        if let Some(t) = p.get("type").and_then(Value::as_str) {
            if matches!(t, "document" | "file" | "input_file") {
                return Err("document parts are not supported".to_string());
            }
        }
    }
    // _has_image: image and video parts become vision segments in Basalt.
    for p in list {
        if let Some(t) = p.get("type").and_then(Value::as_str) {
            if matches!(t, "image_url" | "input_image" | "image") {
                return Err("image parts are not supported".to_string());
            }
            if matches!(t, "video_url" | "input_video" | "video") {
                return Err("video parts are not supported".to_string());
            }
        }
    }
    // Audio: Basalt drops audio parts silently; this crate refuses them.
    for p in list {
        if let Some(t) = p.get("type").and_then(Value::as_str) {
            if matches!(t, "audio" | "audio_url") {
                return Err("audio parts are not supported".to_string());
            }
        }
    }
    // _text_of: text parts only; anything else is dropped.
    let mut out: Vec<String> = Vec::new();
    for p in list {
        if let Some(obj) = p.as_object() {
            let is_text = match obj.get("type") {
                None | Some(Value::Null) => true,
                Some(v) => v.as_str() == Some("text") || v.as_str() == Some("input_text"),
            };
            if is_text {
                match obj.get("text") {
                    None | Some(Value::Null) => out.push(String::new()),
                    Some(Value::String(s)) => out.push(s.clone()),
                    Some(_) => return Err("content text must be a string".to_string()),
                }
            }
        }
    }
    if out.len() > 1 {
        Ok(Content::Parts(out))
    } else {
        Ok(Content::Text(out.join("")))
    }
}

/// `_checked_tool_call` argument normalization plus the frontend's string
/// arguments decoding: None/missing -> {}, a blank string -> {}, a JSON string
/// -> parsed (dict kept as pairs, non-dict wrapped as {"arguments": ...},
/// "null" -> {}), an unparsable string kept verbatim as {"arguments": raw}.
fn normalize_args(args: Option<&Value>) -> Args {
    match args {
        None => Args::Empty,
        Some(Value::Null) => Args::Empty,
        Some(v) => {
            if let Some(s) = v.as_str() {
                if pyfmt::py_strip(s).is_empty() {
                    return Args::Empty;
                }
                match serde_json::from_str::<Value>(s) {
                    Ok(Value::Object(map)) => Args::Pairs(
                        map.into_iter()
                            .map(|(k, v)| (k, ArgVal::J(v)))
                            .collect(),
                    ),
                    Ok(Value::Null) => Args::Empty,
                    Ok(other) => Args::Pairs(vec![("arguments".to_string(), ArgVal::J(other))]),
                    Err(_) => {
                        Args::Pairs(vec![("arguments".to_string(), ArgVal::R(s.to_string()))])
                    }
                }
            } else if let Some(obj) = v.as_object() {
                Args::Pairs(
                    obj.iter()
                        .map(|(k, val)| (k.clone(), ArgVal::J(val.clone())))
                        .collect(),
                )
            } else {
                Args::Pairs(vec![("arguments".to_string(), ArgVal::J(v.clone()))])
            }
        }
    }
}

/// A tool-call / tool-result association id, usable for reordering only when a
/// non-empty string (Basalt's `isinstance(cid, str) and cid`).
fn id_str(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// `_order_chat_tool_results`: restore a complete, unambiguous run of tool
/// results to its assistant's call order. A complete run = same number of
/// results as the preceding assistant's calls, every id a non-empty string,
/// no duplicates on either side, identical id sets.
fn order_tool_results(msgs: &mut Vec<IntMsg>) {
    use std::collections::{HashMap, HashSet};
    let mut i = 0;
    while i < msgs.len() {
        if !matches!(msgs[i].role, Role::Tool) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < msgs.len() && matches!(msgs[j].role, Role::Tool) {
            j += 1;
        }
        let calls: Vec<Option<String>> = if i > 0 && matches!(msgs[i - 1].role, Role::Assistant) {
            msgs[i - 1].tool_calls.iter().map(|c| c.id.clone()).collect()
        } else {
            Vec::new()
        };
        let results: Vec<Option<String>> = msgs[i..j].iter().map(|m| m.call_id.clone()).collect();
        if calls.len() == results.len()
            && !calls.is_empty()
            && calls.iter().all(|c| c.is_some())
            && results.iter().all(|c| c.is_some())
        {
            let cs: Vec<&str> = calls.iter().map(|c| c.as_deref().unwrap()).collect();
            let rs: Vec<&str> = results.iter().map(|c| c.as_deref().unwrap()).collect();
            let set_c: HashSet<&str> = cs.iter().copied().collect();
            let set_r: HashSet<&str> = rs.iter().copied().collect();
            if set_c.len() == cs.len()
                && set_r.len() == rs.len()
                && set_c.len() == set_r.len()
                && rs.iter().all(|r| set_c.contains(r))
            {
                let rank: HashMap<&str, usize> =
                    cs.iter().enumerate().map(|(n, c)| (*c, n)).collect();
                let mut run: Vec<IntMsg> = msgs.drain(i..j).collect();
                run.sort_by(|a, b| {
                    let ka = rank[a.call_id.as_deref().unwrap()];
                    let kb = rank[b.call_id.as_deref().unwrap()];
                    ka.cmp(&kb) // stable, like Python's sorted()
                });
                msgs.splice(i..i, run);
            }
        }
        i = j;
    }
}

/// `_late_system_to_user`: the template allows system only first.
fn late_system_to_user(msgs: &mut [IntMsg]) {
    for (i, m) in msgs.iter_mut().enumerate() {
        if i > 0 && matches!(m.role, Role::System) {
            m.role = Role::User;
        }
    }
}

// ---------------------------------------------------------------- tools

const TOOL_SHAPE: &str = r#"{"type": "function", "function": {"name": ..., "parameters": {...}}}"#;

fn convert_tools(body: &Value) -> Result<Option<Vec<ToolSpec>>, String> {
    let Some(value) = body.get("tools") else {
        return Ok(None);
    };
    if !pyfmt::py_truthy(value) {
        // `if not value: return []` -> `or None` in openai_to_messages.
        return Ok(None);
    }
    // _tool_list wraps every _object_list failure in its own message.
    let list = match object_list(Some(value), "tools") {
        Ok(l) => l,
        Err(_) => {
            return Err(format!(
                "tools must be a list of tool objects, each {TOOL_SHAPE}"
            ))
        }
    };
    let mut specs = Vec::with_capacity(list.len());
    for (i, t) in list.iter().enumerate() {
        let fn_ = if t.get("type").and_then(Value::as_str) == Some("function") {
            t.get("function").unwrap_or(t)
        } else {
            t
        };
        let name = fn_
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if !fn_.is_object() || name.is_none() {
            return Err(format!("tools[{i}] has no name: each tool must be {TOOL_SHAPE}"));
        }
        let name = name.unwrap();
        if let Some(schema) = fn_.get("parameters") {
            if !schema.is_null() && !schema.is_object() {
                return Err(format!(
                    "tools[{i}] ({name}): \"parameters\" must be an object (the JSON schema of its parameters), not {}",
                    pyfmt::py_type_name(schema)
                ));
            }
        }
        // stable_tool_order is skipped (process-level memory; same order is a
        // no-op, a reordered set renders as sent) - documented deviation.
        let spec = if fn_.get("type").and_then(Value::as_str) == Some("function")
            && fn_.get("function").is_some()
        {
            ToolSpec::AsIs(fn_.clone())
        } else if let Some(inner) = fn_.get("function") {
            ToolSpec::Wrapped(inner.clone())
        } else {
            ToolSpec::Wrapped(fn_.clone())
        };
        specs.push(spec);
    }
    Ok(Some(specs))
}

// --------------------------------------------------------------- effort

/// `EFFORT`: client spellings -> template level (None = thinking off).
const EFFORT: &[(&str, EffortName)] = &[
    ("none", EffortName::Off),
    ("off", EffortName::Off),
    ("minimal", EffortName::Level("minimal")),
    ("disabled", EffortName::Off),
    ("false", EffortName::Off),
    ("no_think", EffortName::Off),
    ("low", EffortName::Level("low")),
    ("medium", EffortName::Level("medium")),
    ("high", EffortName::Level("high")),
    ("xhigh", EffortName::Level("max")),
    ("max", EffortName::Level("max")),
    ("maximum", EffortName::Level("max")),
];

enum EffortName {
    Off,
    Level(&'static str),
}

/// The whole thinking chain of `openai_to_messages` plus the oracle's
/// `effort_level` + the encoder's `normalize_thinking_controls`, collapsed to
/// the four effective levels Basalt's Qwen4 route can reach.
pub fn thinking_effort(body: &Value) -> Result<Effort, String> {
    let mut off = false; // kwargs["enable_thinking"] = False
    let mut level: Option<String> = None; // kwargs["reasoning_effort"]

    // kwargs = {**llama_budget(req.get("reasoning_budget")),
    //           **effort_kwargs(req.get("reasoning_effort") or reasoning.get("effort"))}
    if let Some(rb) = body.get("reasoning_budget").filter(|v| !v.is_null()) {
        match budget_effect(rb)? {
            Budget::Off => off = true,
            Budget::Max => level = Some("max".to_string()),
            Budget::Level(l) => level = Some(l.to_string()),
        }
    }
    let reasoning = body.get("reasoning").filter(|v| v.is_object());
    let re = body.get("reasoning_effort");
    let effective = if re.map(pyfmt::py_truthy).unwrap_or(false) {
        re
    } else {
        reasoning.and_then(|r| r.get("effort"))
    };
    if let Some(v) = effective {
        apply_effort(v, &mut off, &mut level)?;
    }
    if reasoning.and_then(|r| r.get("enabled")) == Some(&Value::Bool(false)) {
        off = true;
    }
    if body.get("enable_thinking") == Some(&Value::Bool(false)) {
        off = true;
    }
    if let Some(ctk) = body.get("chat_template_kwargs").filter(|v| !v.is_null()) {
        if !ctk.is_object() {
            return Err("chat_template_kwargs must be an object".to_string());
        }
        if let Some(v) = ctk.get("reasoning_effort") {
            apply_effort(v, &mut off, &mut level)?;
        }
        let has_thinking = ctk.get("thinking").is_some();
        // enable_thinking (when "thinking" is absent) or a falsy "thinking"
        // both turn thinking off.
        let et_off = !has_thinking
            && ctk.get("enable_thinking").is_some()
            && !pyfmt::py_truthy(ctk.get("enable_thinking").unwrap());
        let th_off = has_thinking && !pyfmt::py_truthy(ctk.get("thinking").unwrap());
        if et_off || th_off {
            off = true;
        }
    }
    // Collapse: thinking off from any field wins over everything else.
    if off {
        level = None;
    }
    // preserve_kwargs(template_kw.get("preserve_reasoning")): the value is
    // filtered out of the oracle's kwargs (never reaches the encoder), so only
    // the validation is mirrored here.
    if let Some(ctk) = body.get("chat_template_kwargs").filter(|v| v.is_object()) {
        if let Some(v) = ctk.get("preserve_reasoning") {
            if !v.is_null() && !v.is_boolean() {
                return Err(format!(
                    "preserve_reasoning: expected true or false, not {}",
                    pyfmt::py_repr(v)
                ));
            }
        }
    }
    // effort_level (qwen4.py): medium is high; max/xhigh are xhigh; unknown
    // levels pass through and are refused by normalize_thinking_controls.
    let mapped: Option<String> = level.map(|l| match l.as_str() {
        "max" | "xhigh" => "xhigh".to_string(),
        "high" | "medium" => "high".to_string(),
        "low" => "low".to_string(),
        other => other.to_string(),
    });
    // normalize_thinking_controls: SUPPORTED = ("xhigh", "high", "low", "off")
    if let Some(l) = mapped.as_deref() {
        if !matches!(l, "xhigh" | "high" | "low" | "off") {
            let mut r = String::new();
            pyfmt::py_repr_str(l, &mut r);
            return Err(format!(
                "unsupported reasoning_effort value: {r}, expected one of ('xhigh', 'high', 'low', 'off')"
            ));
        }
    }
    match (off, mapped.as_deref()) {
        (false, None) => Ok(Effort::High),
        (true, None) => Ok(Effort::Off),
        (false, Some("low")) => Ok(Effort::Low),
        (false, Some("high")) => Ok(Effort::High),
        (false, Some("xhigh")) => Ok(Effort::Xhigh),
        (true, Some("off")) => Ok(Effort::Off),
        (false, Some("off")) => Ok(Effort::Off),
        // THINKING_MAPPING maps (False, low/high/xhigh) to None -> "conflict";
        // unreachable through the frontend (the collapse wipes the level).
        _ => {
            let et = if off { "False" } else { "None" };
            let re = match mapped.as_deref() {
                Some(l) => {
                    let mut r = String::new();
                    pyfmt::py_repr_str(l, &mut r);
                    r
                }
                None => "None".to_string(),
            };
            Err(format!(
                "conflict thinking settings: enable_thinking={et} reasoning_effort={re} "
            ))
        }
    }
}

/// The effect of `llama_budget` on the thinking level: 0 turns it off, a
/// negative is unbounded (max), positive values go through budget_effort's
/// tiers. Compared against the thresholds directly, so arbitrarily large
/// values behave like Python's arbitrary-precision ints.
enum Budget {
    Off,
    Max,
    Level(&'static str),
}

fn budget_effect(rb: &Value) -> Result<Budget, String> {
    let bad = || {
        format!(
            "reasoning_budget: expected a whole number (0 = off, -1 = unbounded), not {}",
            pyfmt::py_repr(rb)
        )
    };
    match rb {
        Value::Bool(_) => Err(bad()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(budget_level_i64(i))
            } else if let Some(u) = n.as_u64() {
                Ok(if u == 0 {
                    Budget::Off
                } else if u <= 2048 {
                    Budget::Level("low")
                } else if u <= 8192 {
                    Budget::Level("medium")
                } else {
                    Budget::Level("high")
                })
            } else {
                let f = n.as_f64().unwrap_or_default();
                if f.is_finite() && f.fract() == 0.0 {
                    Ok(budget_level_f64(f))
                } else {
                    Err(bad())
                }
            }
        }
        _ => Err(bad()),
    }
}

fn budget_level_i64(n: i64) -> Budget {
    if n == 0 {
        Budget::Off
    } else if n < 0 {
        Budget::Max
    } else if n <= 2048 {
        Budget::Level("low")
    } else if n <= 8192 {
        Budget::Level("medium")
    } else {
        Budget::Level("high")
    }
}

fn budget_level_f64(f: f64) -> Budget {
    if f == 0.0 {
        Budget::Off
    } else if f < 0.0 {
        Budget::Max
    } else if f <= 2048.0 {
        Budget::Level("low")
    } else if f <= 8192.0 {
        Budget::Level("medium")
    } else {
        Budget::Level("high")
    }
}

/// `effort_kwargs`: a client's reasoning effort as template kwargs.
fn apply_effort(v: &Value, off: &mut bool, level: &mut Option<String>) -> Result<(), String> {
    if v.is_null() {
        return Ok(()); // value is None
    }
    if v.as_str() == Some("") {
        return Ok(()); // value == ""
    }
    if v.is_boolean() && !v.as_bool().unwrap() {
        *off = true; // value is False
        return Ok(());
    }
    let s = pyfmt::py_str(v);
    let key = pyfmt::py_strip(&s).to_lowercase();
    // A numeric key in 1..=100 becomes an int level, which effort_level
    // always refuses; the message uses the bare int.
    if !key.is_empty() && key.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(n) = key.parse::<i64>() {
            if (1..=100).contains(&n) {
                return Err(format!(
                    "unknown reasoning effort {n}: use none, low, medium, high or max"
                ));
            }
        }
    }
    match EFFORT.iter().find(|(k, _)| *k == key.as_str()) {
        None => Err(format!(
            "unknown reasoning effort {}: use none, low, medium, high or max",
            pyfmt::py_repr(v)
        )),
        Some((_, EffortName::Off)) => {
            *off = true;
            Ok(())
        }
        Some((_, EffortName::Level(l))) => {
            *level = Some(l.to_string());
            Ok(())
        }
    }
}

// --------------------------------------------------------- object lists

/// `_object_list`: a list of objects; a double-encoded JSON string is decoded;
/// None is empty. Elements are cloned (the string case needs ownership; Basalt
/// deep-copies messages in the encoder anyway).
fn object_list(value: Option<&Value>, name: &str) -> Result<Vec<Value>, String> {
    // None (missing key or JSON null) is empty.
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let v: Value = if let Some(s) = value.as_str() {
        serde_json::from_str::<Value>(s).map_err(|_| {
            format!("{name} must be a list of objects (a string was sent that is not JSON)")
        })?
    } else {
        value.clone()
    };
    let arr = v
        .as_array()
        .ok_or_else(|| format!("{name} must be a list of objects"))?;
    if !arr.iter().all(Value::is_object) {
        return Err(format!("{name} must be a list of objects"));
    }
    Ok(arr.clone())
}