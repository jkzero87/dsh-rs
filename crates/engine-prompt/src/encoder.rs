//! Mirrors `serve/models/qwen4_encoding.py`'s `Qwen4ChatEncoder`: internal
//! messages + tools + effort -> ordered segments. Only the text and the
//! `allow_special` flag matter for the oracle comparison.

use crate::frontend::{Args, ArgVal, Content, Effort, IntMsg, Role, ToolCall, ToolSpec};
use crate::pyfmt;
use crate::Segment;

fn sp(segs: &mut Vec<Segment>, text: &str) {
    if text.is_empty() {
        return;
    }
    segs.push(Segment {
        text: text.to_string(),
        special: true,
    });
}

fn dt(segs: &mut Vec<Segment>, text: &str) {
    if text.is_empty() {
        return;
    }
    segs.push(Segment {
        text: text.to_string(),
        special: false,
    });
}

fn push_content(segs: &mut Vec<Segment>, content: &Content) {
    match content {
        Content::Text(t) => dt(segs, t),
        Content::Parts(ps) => {
            for p in ps {
                dt(segs, p);
            }
        }
    }
}

pub fn render(
    effort: Effort,
    msgs: &[IntMsg],
    tools: Option<&[ToolSpec]>,
) -> Result<Vec<Segment>, String> {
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
        &Content::Text(instruction.to_string()),
        if tools_norm.is_empty() {
            None
        } else {
            Some(&tools_norm)
        },
    );
    for m in msgs {
        match m.role {
            Role::System => render_system(&mut segs, &m.content, None),
            Role::User => {
                sp(&mut segs, "<|im_start|>user\n");
                push_content(&mut segs, &m.content);
                sp(&mut segs, "<|im_end|>\n");
            }
            Role::Assistant => render_assistant(&mut segs, m),
            Role::Tool => {
                sp(&mut segs, "<|im_start|>tool\n");
                push_content(&mut segs, &m.content);
                sp(&mut segs, "\n<|im_end|>\n");
            }
            Role::Other(_) => unreachable!("validated above"),
        }
    }
    // add_generation_prompt: the next token may be </think> or reasoning; with
    // thinking off the empty think block is pre-filled. No padding newline.
    sp(&mut segs, "<|im_start|>assistant\n");
    sp(&mut segs, "<think>");
    if effort == Effort::Off {
        sp(&mut segs, "</think>");
    }
    Ok(segs)
}

fn render_system(segs: &mut Vec<Segment>, content: &Content, tools: Option<&[String]>) {
    sp(segs, "<|im_start|>system\n");
    let content_segs: Vec<Segment> = {
        let mut v = Vec::new();
        push_content(&mut v, content);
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

fn render_assistant(segs: &mut Vec<Segment>, m: &IntMsg) {
    sp(segs, "<|im_start|>assistant\n");
    // The content block is canonicalized at its outer data-text boundaries:
    // leading whitespace of the first non-empty segment, trailing whitespace of
    // the last. Special segments never appear here (data only), so the
    // allow_special break in Basalt's loops is unreachable.
    let mut block: Vec<Segment> = Vec::new();
    push_content(&mut block, &m.content);
    for s in &mut block {
        if s.text.is_empty() {
            continue;
        }
        s.text = pyfmt::py_lstrip(&s.text).to_string();
        if !s.text.is_empty() {
            break;
        }
    }
    for s in block.iter_mut().rev() {
        if s.text.is_empty() {
            continue;
        }
        s.text = pyfmt::py_rstrip(&s.text).to_string();
        if !s.text.is_empty() {
            break;
        }
    }
    // Every historical assistant turn has exactly one tight think block; empty
    // reasoning is <think></think>. Reasoning outer whitespace is normalized.
    sp(segs, "<think>");
    let reasoning = m
        .reasoning
        .as_deref()
        .map(pyfmt::py_strip)
        .unwrap_or("");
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

fn render_tool_call(segs: &mut Vec<Segment>, tc: &ToolCall) {
    // The whole body is one data segment so its token IDs are exactly those of
    // continuously tokenizing the rendered text.
    sp(segs, "<tool_call>\n");
    dt(segs, &tool_call_body(tc));
    sp(segs, "</tool_call>");
}

fn tool_call_body(tc: &ToolCall) -> String {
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
                ArgVal::R(s) => body.push_str(s),
                ArgVal::J(val) => match val.as_str() {
                    Some(s) => body.push_str(s),
                    None => body.push_str(&pyfmt::py_json(val)),
                },
            }
            body.push_str("\n</parameter>\n");
        }
    }
    body.push_str("</function>\n");
    body
}

fn render_tools_block(segs: &mut Vec<Segment>, tools: &[String]) {
    sp(
        segs,
        "# Tools\n\n\
You may call one or more functions to assist with the user query.\n\n\
You are provided with function signatures within <tools></tools> XML tags:\n\
<tools>\n",
    );
    for schema in tools {
        dt(segs, schema);
        sp(segs, "\n");
    }
    sp(
        segs,
        "</tools>\n\nIf you choose to call a function, use exactly this format:\n",
    );
    sp(segs, "<tool_call>\n");
    dt(
        segs,
        "<function={function-name}>\n\
<parameter={parameter-name}>\n\
{parameter-value}\n\
</parameter>\n\
</function>\n",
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