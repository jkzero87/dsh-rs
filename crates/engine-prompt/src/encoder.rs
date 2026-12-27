//! Mirrors `serve/models/qwen4_encoding.py`'s `Qwen4ChatEncoder`: internal
//! messages + tools + effort -> ordered segments. Only the text and the
//! `allow_special` flag matter for the oracle comparison.
//!
//! Segment text borrows from the request body: contents, text parts, reasoning
//! and the fixed protocol text are borrowed (`Cow::Borrowed`); only the tool
//! schemas and the tool-call bodies are owned, because they are built here.

use std::borrow::Cow;

use serde_json::Value;

use crate::frontend::{
    Args, ArgVal, Content, Effort, IntMsg, MixPart, Role, ToolCall, ToolSpec,
};
use crate::pyfmt;
use crate::Segment;

fn sp<'a>(segs: &mut Vec<Segment<'a>>, text: &'a str) {
    if text.is_empty() {
        return;
    }
    segs.push(Segment {
        text: Cow::Borrowed(text),
        special: true,
    });
}

fn dt<'a>(segs: &mut Vec<Segment<'a>>, text: Cow<'a, str>) {
    if text.is_empty() {
        return;
    }
    segs.push(Segment { text, special: false });
}

/// serve/models/qwen4_encoding.py's _render_content: an image part renders,
/// in its place among the texts, as one special segment.
const VISION_IMAGE: &str = "<|vision_start|><|image_pad|><|vision_end|>";

fn push_content<'a>(
    segs: &mut Vec<Segment<'a>>,
    content: &Content<'a>,
    sources: &mut Vec<Cow<'a, str>>,
) {
    match content {
        Content::Text(t) => dt(segs, t.clone()),
        Content::Parts(ps) => {
            for p in ps {
                dt(segs, p.clone());
            }
        }
        Content::Mixed(parts) => {
            for p in parts {
                match p {
                    MixPart::Text(t) => dt(segs, t.clone()),
                    MixPart::Image(src) => {
                        sp(segs, VISION_IMAGE);
                        // The source goes out in render order: tool results
                        // may be reordered, so it is collected while the
                        // prompt renders, not taken from the body.
                        sources.push(src.clone());
                    }
                }
            }
        }
    }
}

pub fn render<'a>(
    effort: Effort,
    skip_thought: bool,
    msgs: &[IntMsg<'a>],
    tools: Option<&[ToolSpec]>,
) -> Result<Vec<Segment<'a>>, String> {
    // The image sources are of no use here; render_with_images collects them.
    let mut sources = Vec::new();
    render_all(effort, skip_thought, msgs, tools, &mut sources)
}

/// The segments and the image sources, the sources in the order they were
/// rendered (see [`push_content`]).
pub fn render_with_images<'a>(
    effort: Effort,
    skip_thought: bool,
    msgs: &[IntMsg<'a>],
    tools: Option<&[ToolSpec]>,
    sources: &mut Vec<Cow<'a, str>>,
) -> Result<Vec<Segment<'a>>, String> {
    render_all(effort, skip_thought, msgs, tools, sources)
}

fn render_all<'a>(
    effort: Effort,
    skip_thought: bool,
    msgs: &[IntMsg<'a>],
    tools: Option<&[ToolSpec]>,
    sources: &mut Vec<Cow<'a, str>>,
) -> Result<Vec<Segment<'a>>, String> {
    // normalize_messages: role validation (developer -> system already applied).
    for m in msgs {
        if let Role::Other(r) = &m.role {
            let mut repr = String::new();
            pyfmt::py_repr_str(r, &mut repr);
            return Err(format!(
                "unsupported message role: {repr}, expected ('system', 'user', 'assistant', 'tool')"
            ));
        }
    }
    let mut segs = Vec::new();
    // The effort instruction is always present for the supported levels and is
    // inserted as the first system message; tools_target is therefore always 0.
    let instruction = match effort {
        Effort::Off => "Reasoning effort is set to off.",
        Effort::Low => "Reasoning effort is set to low.",
        Effort::High => "Reasoning effort is set to high.",
        Effort::Xhigh => "Reasoning effort is set to xhigh.",
    };
    let tools_norm: Vec<String> = tools
        .map(|ts| ts.iter().map(render_tool_spec).collect())
        .unwrap_or_default();
    render_system(
        &mut segs,
        &Content::Text(Cow::Borrowed(instruction)),
        if tools_norm.is_empty() {
            None
        } else {
            Some(tools_norm)
        },
        sources,
    );
    for m in msgs {
        match m.role {
            Role::System => render_system(&mut segs, &m.content, None, sources),
            Role::User => {
                sp(&mut segs, "<|im_start|>user\n");
                push_content(&mut segs, &m.content, sources);
                sp(&mut segs, "<|im_end|>\n");
            }
            Role::Assistant => render_assistant(&mut segs, m, sources),
            Role::Tool => {
                sp(&mut segs, "<|im_start|>tool\n");
                push_content(&mut segs, &m.content, sources);
                sp(&mut segs, "\n<|im_end|>\n");
            }
            Role::Other(_) => unreachable!("validated above"),
        }
    }
    // add_generation_prompt: the next token may be </think> or reasoning; with
    // thinking off the empty think block is pre-filled. The request's
    // skip_thought pre-fills it the same way, without touching the effort
    // line, so the prompt cache of the conversation still matches; with
    // thinking off it changes nothing (one </think>, not two). No padding
    // newline.
    sp(&mut segs, "<|im_start|>assistant\n");
    sp(&mut segs, "<think>");
    if effort == Effort::Off || skip_thought {
        sp(&mut segs, "</think>");
    }
    Ok(segs)
}

fn render_system<'a>(
    segs: &mut Vec<Segment<'a>>,
    content: &Content<'a>,
    tools: Option<Vec<String>>,
    sources: &mut Vec<Cow<'a, str>>,
) {
    sp(segs, "<|im_start|>system\n");
    let content_segs: Vec<Segment<'a>> = {
        let mut v = Vec::new();
        push_content(&mut v, content, sources);
        v // only non-empty parts are pushed, so !is_empty() == any(text)
    };
    let any_content = !content_segs.is_empty();
    segs.extend(content_segs);
    if let Some(tools) = tools {
        // Zero-text cache anchors must not introduce a separator.
        if any_content {
            sp(segs, "\n\n");
        }
        render_tools_block(segs, tools);
    }
    sp(segs, "<|im_end|>\n");
}

fn render_assistant<'a>(
    segs: &mut Vec<Segment<'a>>,
    m: &IntMsg<'a>,
    sources: &mut Vec<Cow<'a, str>>,
) {
    sp(segs, "<|im_start|>assistant\n");
    // The content block is canonicalized at its outer data-text boundaries:
    // leading whitespace of the first non-empty segment, trailing whitespace of
    // the last. Special segments never appear here (data only), so the
    // allow_special break in Basalt's loops is unreachable.
    let mut block: Vec<Segment<'a>> = Vec::new();
    push_content(&mut block, &m.content, sources);
    for s in &mut block {
        if s.text.is_empty() {
            continue;
        }
        trim_front(&mut s.text);
        if !s.text.is_empty() {
            break;
        }
    }
    for s in block.iter_mut().rev() {
        if s.text.is_empty() {
            continue;
        }
        trim_back(&mut s.text);
        if !s.text.is_empty() {
            break;
        }
    }
    // Every historical assistant turn has exactly one tight think block; empty
    // reasoning is <think></think>. Reasoning outer whitespace is normalized.
    sp(segs, "<think>");
    let reasoning: Cow<'a, str> = match m.reasoning.as_ref() {
        Some(Cow::Borrowed(s)) => Cow::Borrowed(pyfmt::py_strip(s)),
        Some(Cow::Owned(s)) => Cow::Owned(pyfmt::py_strip(s).to_string()),
        None => Cow::Borrowed(""),
    };
    dt(segs, reasoning);
    sp(segs, "</think>");
    // Emptied segments are kept in Basalt (cache flags) but carry no text; the
    // oracle filters text-less segments, so this crate never pushes them.
    for s in block {
        if !s.text.is_empty() {
            segs.push(s);
        }
    }
    for tc in &m.tool_calls {
        render_tool_call(segs, tc);
    }
    sp(segs, "<|im_end|>");
    sp(segs, "\n");
}

/// Outer-whitespace trims that keep the borrow when the text comes from the
/// request body: a trimmed `&str` is still a borrow of the same string.
fn trim_front(text: &mut Cow<'_, str>) {
    match text {
        Cow::Borrowed(t) => {
            let cur = *t;
            *t = pyfmt::py_lstrip(cur);
        }
        Cow::Owned(t) => {
            *t = pyfmt::py_lstrip(t).to_string();
        }
    }
}

fn trim_back(text: &mut Cow<'_, str>) {
    match text {
        Cow::Borrowed(t) => {
            let cur = *t;
            *t = pyfmt::py_rstrip(cur);
        }
        Cow::Owned(t) => {
            *t = pyfmt::py_rstrip(t).to_string();
        }
    }
}

fn render_tool_call<'a>(segs: &mut Vec<Segment<'a>>, tc: &ToolCall<'a>) {
    // The whole body is one data segment so its token IDs are exactly those of
    // continuously tokenizing the rendered text.
    sp(segs, "<tool_call>\n");
    dt(segs, Cow::Owned(tool_call_body(tc)));
    sp(segs, "</tool_call>");
}

fn tool_call_body(tc: &ToolCall<'_>) -> String {
    let mut body = String::new();
    body.push_str("<function=");
    body.push_str(&tc.name);
    body.push_str(">\n");
    if let Args::Pairs(pairs) = &tc.args {
        for (k, v) in pairs {
            body.push_str("<parameter=");
            body.push_str(k);
            body.push_str(">\n");
            match v {
                ArgVal::Raw(s) => body.push_str(s),
                ArgVal::Parsed(val) => push_arg_value(val, &mut body),
                ArgVal::FromBody(val) => push_arg_value(val, &mut body),
            }
            body.push_str("\n</parameter>\n");
        }
    }
    body.push_str("</function>\n");
    body
}

fn push_arg_value(val: &Value, body: &mut String) {
    match val.as_str() {
        Some(s) => body.push_str(s),
        None => body.push_str(&pyfmt::py_json(val)),
    }
}

fn render_tools_block<'a>(segs: &mut Vec<Segment<'a>>, tools: Vec<String>) {
    sp(
        segs,
        "# Tools\n\n\
You may call one or more functions to assist with the user query.\n\n\
You are provided with function signatures within <tools></tools> XML tags:\n\
<tools>\n",
    );
    for schema in tools {
        dt(segs, Cow::Owned(schema));
        sp(segs, "\n");
    }
    sp(
        segs,
        "</tools>\n\nIf you choose to call a function, use exactly this format:\n",
    );
    sp(segs, "<tool_call>\n");
    dt(
        segs,
        Cow::Borrowed(
            "<function={function-name}>\n\
<parameter={parameter-name}>\n\
{parameter-value}\n\
</parameter>\n\
</function>\n",
        ),
    );
    sp(segs, "</tool_call>");
}

fn render_tool_spec(ts: &ToolSpec) -> String {
    match ts {
        ToolSpec::AsIs(v) => pyfmt::py_json(v),
        ToolSpec::Wrapped(v) => {
            let mut s = String::from("{\"type\": \"function\", \"function\": ");
            pyfmt::py_json_write(v, &mut s);
            s.push('}');
            s
        }
    }
}