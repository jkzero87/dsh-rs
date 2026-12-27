//! Mirrors `serve/frontend.py`'s `openai_to_messages`: request body -> internal
//! messages, unwrapped tool specs and the thinking effort. Error messages are
//! the same strings Basalt's ValueError would carry.
//!
//! Everything the request body already holds (message contents, text parts,
//! reasoning, ids and names) is carried as `Cow<'a, str>` / `&'a Value` with
//! `'a` the lifetime of the body, so the encoder borrows it without copying.
//! Only decoded values (a list or arguments sent as a JSON string) and the
//! tool specs are owned.

use std::borrow::Cow;

use serde_json::Value;

use crate::pyfmt;

// ---------------------------------------------------------------- roles

pub enum Role<'a> {
    System,
    User,
    Assistant,
    Tool,
    /// Any other string; the encoder rejects it (validate first, like Basalt).
    Other(Cow<'a, str>),
}

// -------------------------------------------------------------- content

pub enum Content<'a> {
    /// One text blob (`_text_of` joining a one-part list, or a plain string).
    Text(Cow<'a, str>),
    /// Several text parts (`TextParts`), rendered one data segment each.
    Parts(Vec<Cow<'a, str>>),
    /// A list holding at least one image part: every part in its place, so
    /// an image renders among the texts (E6d).
    Mixed(Vec<MixPart<'a>>),
}

/// One part of a [`Content::Mixed`] list: a text part or an image part with
/// its source, in the shapes of `serve/frontend.py`'s `_image_source`.
pub enum MixPart<'a> {
    Text(Cow<'a, str>),
    /// The image's source as `_image_source` yields it: a data: URL, an
    /// http(s) URL or a local path.
    Image(Cow<'a, str>),
}

// ----------------------------------------------------------- tool calls

pub enum ArgVal<'a> {
    /// A value parsed from a JSON-string argument (built, owned).
    Parsed(Value),
    /// A value taken straight from the request body (never copied).
    FromBody(&'a Value),
    /// A raw unparsable argument string (rendered verbatim).
    Raw(Cow<'a, str>),
}

pub enum Args<'a> {
    Empty,
    Pairs(Vec<(Cow<'a, str>, ArgVal<'a>)>),
}

pub struct ToolCall<'a> {
    /// `c.get("id")`, kept only when a non-empty string (reordering key).
    pub id: Option<Cow<'a, str>>,
    pub name: Cow<'a, str>,
    pub args: Args<'a>,
}

// ----------------------------------------------------------------- msg

pub struct IntMsg<'a> {
    pub role: Role<'a>,
    pub content: Content<'a>,
    pub reasoning: Option<Cow<'a, str>>,
    pub tool_calls: Vec<ToolCall<'a>>,
    /// Tool messages: `tool_call_id`, kept only when a non-empty string.
    pub call_id: Option<Cow<'a, str>>,
}

// --------------------------------------------------------------- owning
//
// Messages whose text was borrowed from the request body stay borrowed. The
// only messages that must be owned are the ones decoded from a list or
// argument sent as a JSON string, where the parsed values outlive the body;
// those are deep-owned here.

impl Role<'_> {
    fn own_deep(self) -> Role<'static> {
        match self {
            Role::System => Role::System,
            Role::User => Role::User,
            Role::Assistant => Role::Assistant,
            Role::Tool => Role::Tool,
            Role::Other(c) => Role::Other(Cow::Owned(c.into_owned())),
        }
    }
}

impl Content<'_> {
    fn own_deep(self) -> Content<'static> {
        match self {
            Content::Text(c) => Content::Text(Cow::Owned(c.into_owned())),
            Content::Parts(ps) => Content::Parts(
                ps.into_iter()
                    .map(|c| Cow::Owned(c.into_owned()))
                    .collect(),
            ),
            Content::Mixed(ps) => Content::Mixed(
                ps.into_iter()
                    .map(|p| match p {
                        MixPart::Text(c) => MixPart::Text(Cow::Owned(c.into_owned())),
                        MixPart::Image(c) => MixPart::Image(Cow::Owned(c.into_owned())),
                    })
                    .collect(),
            ),
        }
    }
}

impl Content<'_> {
    /// True when the content list holds at least one image part: only a
    /// `Mixed` list can.
    fn has_images(&self) -> bool {
        matches!(self, Content::Mixed(_))
    }
}

impl ArgVal<'_> {
    fn own_deep(self) -> ArgVal<'static> {
        match self {
            ArgVal::Parsed(v) => ArgVal::Parsed(v),
            ArgVal::FromBody(v) => ArgVal::Parsed(v.clone()),
            ArgVal::Raw(c) => ArgVal::Raw(Cow::Owned(c.into_owned())),
        }
    }
}

impl Args<'_> {
    fn own_deep(self) -> Args<'static> {
        match self {
            Args::Empty => Args::Empty,
            Args::Pairs(pairs) => Args::Pairs(
                pairs
                    .into_iter()
                    .map(|(k, v)| (Cow::Owned(k.into_owned()), v.own_deep()))
                    .collect(),
            ),
        }
    }
}

impl ToolCall<'_> {
    fn own_deep(self) -> ToolCall<'static> {
        ToolCall {
            id: self.id.map(|c| Cow::Owned(c.into_owned())),
            name: Cow::Owned(self.name.into_owned()),
            args: self.args.own_deep(),
        }
    }
}

impl IntMsg<'_> {
    fn own_deep(self) -> IntMsg<'static> {
        IntMsg {
            role: self.role.own_deep(),
            content: self.content.own_deep(),
            reasoning: self.reasoning.map(|c| Cow::Owned(c.into_owned())),
            tool_calls: self.tool_calls.into_iter().map(|tc| tc.own_deep()).collect(),
            call_id: self.call_id.map(|c| Cow::Owned(c.into_owned())),
        }
    }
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

/// (internal messages, tool specs or None, thinking effort, skip_thought).
/// The messages borrow their text from the request body. `skip_thought` is
/// the body's own field, not Basalt's: it counts only when its value is
/// exactly the boolean true; any other value, or no field, is false.
pub type Converted<'a> = (Vec<IntMsg<'a>>, Option<Vec<ToolSpec>>, Effort, bool);

pub fn convert<'a>(body: &'a Value) -> Result<Converted<'a>, String> {
    let msgs = convert_messages(body)?;
    let tools = convert_tools(body)?;
    let effort = thinking_effort(body)?;
    let skip_thought = body.get("skip_thought") == Some(&Value::Bool(true));
    Ok((msgs, tools, effort, skip_thought))
}

// ------------------------------------------------------------- messages

fn convert_messages<'a>(body: &'a Value) -> Result<Vec<IntMsg<'a>>, String> {
    let list = object_list(body.get("messages"), "messages")?;
    let mut msgs: Vec<IntMsg<'a>> = Vec::with_capacity(list.len());
    match list {
        MsgList::Borrowed(items) => {
            for m in items {
                msgs.push(convert_msg(m)?);
            }
        }
        MsgList::Owned(items) => {
            // A list sent as a JSON string is decoded here, so its messages
            // are owned too.
            for m in &items {
                msgs.push(convert_msg(m)?.own_deep());
            }
        }
    }
    order_tool_results(&mut msgs);
    late_system_to_user(&mut msgs);
    Ok(msgs)
}

fn convert_msg<'a>(m: &'a Value) -> Result<IntMsg<'a>, String> {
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
        other => Role::Other(Cow::Borrowed(other)),
    };
    let content = parts_of(m.get("content"))?;
    // E6d: Basalt renders images in every role; this crate allows them in
    // user and tool messages only. The declared role decides: a late
    // "system" message is still a system message here.
    if matches!(role, Role::System | Role::Assistant) && content.has_images() {
        let name = if matches!(role, Role::System) {
            "system"
        } else {
            "assistant"
        };
        return Err(format!("image parts are not allowed in {name} messages"));
    }
    let call_id = if matches!(role, Role::Tool) {
        id_str(m.get("tool_call_id"))
    } else {
        None
    };
    let reasoning: Option<Cow<'a, str>> = match m.get("reasoning_content") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(Cow::Borrowed(s)),
        Some(_) => return Err("reasoning_content must be a string".to_string()),
    };
    let tool_calls = if pyfmt::py_truthy(m.get("tool_calls").unwrap_or(&Value::Null)) {
        let tc_list = object_list(m.get("tool_calls"), "tool_calls")?;
        let mut calls: Vec<ToolCall<'a>> = Vec::with_capacity(tc_list.len());
        match tc_list {
            MsgList::Borrowed(items) => {
                for c in items {
                    calls.push(tool_call_of(c)?);
                }
            }
            MsgList::Owned(items) => {
                for c in &items {
                    calls.push(tool_call_of(c)?.own_deep());
                }
            }
        }
        calls
    } else {
        Vec::new()
    };
    Ok(IntMsg {
        role,
        content,
        reasoning,
        tool_calls,
        call_id,
    })
}

fn tool_call_of<'a>(c: &'a Value) -> Result<ToolCall<'a>, String> {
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
    Ok(ToolCall {
        id: id_str(c.get("id")),
        name: Cow::Borrowed(name),
        args,
    })
}

/// `_parts_of` + `_text_of`: the one form of message content in every API.
/// Image parts are carried (E6d); video, audio and document parts stay
/// errors — Basalt renders them, this crate refuses (documented deviation).
fn parts_of<'a>(content: Option<&'a Value>) -> Result<Content<'a>, String> {
    let content = match content {
        // _parts_of: None (missing key or JSON null) -> _text_of(None) -> "".
        None | Some(Value::Null) => return Ok(Content::Text(Cow::Borrowed(""))),
        Some(c) => c,
    };
    match content {
        Value::Object(_) => {
            let one = [content];
            parts_from_list(&one)
        }
        Value::String(s) => Ok(Content::Text(Cow::Borrowed(s))),
        Value::Array(a) => {
            let parts: Vec<&'a Value> = a.iter().collect();
            parts_from_list(&parts)
        }
        _ => Err("content must be a string, list, or object".to_string()),
    }
}

fn parts_from_list<'a>(parts: &[&'a Value]) -> Result<Content<'a>, String> {
    // has_document: Basalt expands document parts to text + page images.
    for p in parts {
        if let Some(t) = p.get("type").and_then(Value::as_str) {
            if matches!(t, "document" | "file" | "input_file") {
                return Err("document parts are not supported".to_string());
            }
        }
    }
    // Video parts become vision segments in Basalt too; this crate still
    // refuses them (documented deviation), as it refuses audio.
    for p in parts {
        if let Some(t) = p.get("type").and_then(Value::as_str) {
            if matches!(t, "video_url" | "input_video" | "video") {
                return Err("video parts are not supported".to_string());
            }
        }
    }
    // Audio: Basalt drops audio parts silently; this crate refuses them.
    for p in parts {
        if let Some(t) = p.get("type").and_then(Value::as_str) {
            if matches!(t, "audio" | "audio_url") {
                return Err("audio parts are not supported".to_string());
            }
        }
    }
    // E6d: an image part renders in its place among the texts as one
    // vision segment (serve/models/qwen4_encoding.py's _render_content).
    // A list without images keeps the old text-only shape; with one, every
    // part keeps its place in a Mixed list.
    let has_image = parts.iter().any(|p| {
        matches!(
            p.get("type").and_then(Value::as_str),
            Some("image_url") | Some("input_image") | Some("image")
        )
    });
    if !has_image {
        // _text_of: text parts only; anything else is dropped.
        let mut out: Vec<Cow<'a, str>> = Vec::new();
        for p in parts {
            if let Some(obj) = p.as_object() {
                let is_text = match obj.get("type") {
                    None | Some(Value::Null) => true,
                    Some(v) => v.as_str() == Some("text") || v.as_str() == Some("input_text"),
                };
                if is_text {
                    match obj.get("text") {
                        None | Some(Value::Null) => out.push(Cow::Borrowed("")),
                        Some(Value::String(s)) => out.push(Cow::Borrowed(s)),
                        Some(_) => return Err("content text must be a string".to_string()),
                    }
                }
            }
        }
        if out.len() > 1 {
            return Ok(Content::Parts(out));
        }
        // _text_of joins the parts; a 0- or 1-part list joins to the empty
        // string or to its only element, which needs no new allocation.
        return Ok(Content::Text(
            out.into_iter().next().unwrap_or(Cow::Borrowed("")),
        ));
    }
    let mut mixed: Vec<MixPart<'a>> = Vec::new();
    for p in parts {
        let Some(obj) = p.as_object() else { continue };
        if matches!(
            obj.get("type").and_then(Value::as_str),
            Some("image_url") | Some("input_image") | Some("image")
        ) {
            mixed.push(MixPart::Image(image_source(p)));
            continue;
        }
        let is_text = match obj.get("type") {
            None | Some(Value::Null) => true,
            Some(v) => v.as_str() == Some("text") || v.as_str() == Some("input_text"),
        };
        if is_text {
            match obj.get("text") {
                None | Some(Value::Null) => mixed.push(MixPart::Text(Cow::Borrowed(""))),
                Some(Value::String(s)) => mixed.push(MixPart::Text(Cow::Borrowed(s))),
                Some(_) => return Err("content text must be a string".to_string()),
            }
        }
    }
    Ok(Content::Mixed(mixed))
}

/// An image part's source, in the shapes of `serve/frontend.py`'s
/// `_image_source`: an `image_url` part carries a string or `{"url"}`, an
/// `input_image` part its `image_url` the same way, and an `image` part a
/// `source` dict — base64 becomes a data: URL, else url or path. A value
/// that is not a non-empty string counts as missing, as Python's `or` does.
fn nonempty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn image_source(part: &Value) -> Cow<'_, str> {
    if part.get("type").and_then(Value::as_str) == Some("image") {
        let src = part.get("source").filter(|s| s.is_object());
        let Some(src) = src else {
            return Cow::Borrowed("");
        };
        if src.get("type").and_then(Value::as_str) == Some("base64") {
            let media = nonempty_str(src.get("media_type")).unwrap_or("image/png");
            let data = nonempty_str(src.get("data")).unwrap_or("");
            return Cow::Owned(format!("data:{media};base64,{data}"));
        }
        return nonempty_str(src.get("url"))
            .or_else(|| nonempty_str(src.get("path")))
            .map(Cow::Borrowed)
            .unwrap_or(Cow::Borrowed(""));
    }
    let url = match part.get("image_url") {
        Some(Value::Object(o)) => o.get("url"),
        other => other,
    };
    nonempty_str(url).map(Cow::Borrowed).unwrap_or(Cow::Borrowed(""))
}

/// `_checked_tool_call` argument normalization plus the frontend's string
/// arguments decoding: None/missing -> {}, a blank string -> {}, a JSON string
/// -> parsed (dict kept as pairs, non-dict wrapped as {"arguments": ...},
/// "null" -> {}), an unparsable string kept verbatim as {"arguments": raw}.
fn normalize_args<'a>(args: Option<&'a Value>) -> Args<'a> {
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
                            .map(|(k, v)| (Cow::Owned(k), ArgVal::Parsed(v)))
                            .collect(),
                    ),
                    Ok(Value::Null) => Args::Empty,
                    Ok(other) => {
                        Args::Pairs(vec![(Cow::Borrowed("arguments"), ArgVal::Parsed(other))])
                    }
                    Err(_) => {
                        Args::Pairs(vec![(
                            Cow::Borrowed("arguments"),
                            ArgVal::Raw(Cow::Borrowed(s)),
                        )])
                    }
                }
            } else if let Some(obj) = v.as_object() {
                Args::Pairs(
                    obj.iter()
                        .map(|(k, val)| (Cow::Borrowed(k.as_str()), ArgVal::FromBody(val)))
                        .collect(),
                )
            } else {
                Args::Pairs(vec![(Cow::Borrowed("arguments"), ArgVal::FromBody(v))])
            }
        }
    }
}

/// A tool-call / tool-result association id, usable for reordering only when a
/// non-empty string (Basalt's `isinstance(cid, str) and cid`).
fn id_str<'a>(v: Option<&'a Value>) -> Option<Cow<'a, str>> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(Cow::Borrowed(s)),
        _ => None,
    }
}

/// `_order_chat_tool_results`: restore a complete, unambiguous run of tool
/// results to its assistant's call order. A complete run = same number of
/// results as the preceding assistant's calls, every id a non-empty string,
/// no duplicates on either side, identical id sets.
fn order_tool_results(msgs: &mut Vec<IntMsg<'_>>) {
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
        // Cloned as Cows: borrowed ids copy nothing.
        let calls: Vec<Option<Cow<'_, str>>> =
            if i > 0 && matches!(msgs[i - 1].role, Role::Assistant) {
                msgs[i - 1]
                    .tool_calls
                    .iter()
                    .map(|c| c.id.clone())
                    .collect()
            } else {
                Vec::new()
            };
        let results: Vec<Option<Cow<'_, str>>> =
            msgs[i..j].iter().map(|m| m.call_id.clone()).collect();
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
                let mut run: Vec<IntMsg<'_>> = msgs.drain(i..j).collect();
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
fn late_system_to_user(msgs: &mut [IntMsg<'_>]) {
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
    for (i, t) in list.as_slice().iter().enumerate() {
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

/// `_object_list` result: a list already in the body is borrowed; a list sent
/// as a JSON string is decoded and owned (the decoded values outlive the body).
enum MsgList<'a> {
    Borrowed(&'a [Value]),
    Owned(Vec<Value>),
}

impl MsgList<'_> {
    fn len(&self) -> usize {
        match self {
            MsgList::Borrowed(b) => b.len(),
            MsgList::Owned(o) => o.len(),
        }
    }

    fn as_slice(&self) -> &[Value] {
        match self {
            MsgList::Borrowed(b) => b,
            MsgList::Owned(o) => o,
        }
    }
}

/// `_object_list`: a list of objects; a double-encoded JSON string is decoded;
/// None is empty. A list already in the body is borrowed, so messages keep
/// borrowing their text; only a decoded string list is owned.
fn object_list<'a>(value: Option<&'a Value>, name: &str) -> Result<MsgList<'a>, String> {
    // None (missing key or JSON null) is empty.
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(MsgList::Borrowed(&[]));
    };
    if let Some(s) = value.as_str() {
        let parsed: Value = serde_json::from_str::<Value>(s).map_err(|_| {
            format!("{name} must be a list of objects (a string was sent that is not JSON)")
        })?;
        let arr = parsed
            .as_array()
            .ok_or_else(|| format!("{name} must be a list of objects"))?;
        if !arr.iter().all(Value::is_object) {
            return Err(format!("{name} must be a list of objects"));
        }
        return Ok(MsgList::Owned(arr.clone()));
    }
    let arr = value
        .as_array()
        .ok_or_else(|| format!("{name} must be a list of objects"))?;
    if !arr.iter().all(Value::is_object) {
        return Err(format!("{name} must be a list of objects"));
    }
    Ok(MsgList::Borrowed(arr))
}
