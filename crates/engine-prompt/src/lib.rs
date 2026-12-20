//! engine-prompt — piece E1: chat request -> Qwen4 prompt segments.
//!
//! `render` turns an OpenAI-style chat completion request body into the ordered
//! segment list Basalt 0.9.0's Qwen4 encoder produces for the same body: each
//! segment is text plus `special` (protocol delimiters recognize control tokens;
//! data segments cannot inject them).
//!
//! Segment text borrows from the request body (`Cow<'a, str>`): message
//! contents, text parts, reasoning and the fixed protocol text are borrowed;
//! only the tool schemas and the tool-call bodies are owned, because they are
//! built. `tests/borrow.rs` checks that split on a request with every message
//! kind.
//!
//! Verified against the Basalt oracle (`tools/prompt_oracle.py` runs Basalt's own
//! `serve.frontend` + `Qwen4ChatEncoder`): `tests/fixtures` holds committed
//! expectations, `tests/oracle_diff.rs` (ignored; needs `PROMPT_IN` and
//! `PROMPT_ORACLE` files) diffs against freshly generated oracle output.
//!
//! Text-only by design. Deliberate deviations from Basalt:
//! - image/video parts: Basalt renders vision placeholders; this crate errors
//!   ("image/video parts are not supported").
//! - audio parts: Basalt drops them silently; this crate errors.
//! - document parts: Basalt expands them to text + page images; this crate errors.
//! - `stable_tool_order`: Basalt's process-level tool-name memory is skipped; the
//!   same tool order renders identically, a reordered set renders as sent.
//! - `preserve_reasoning`: accepted and validated like Basalt but ignored; the
//!   oracle filters it out of the encoder kwargs, so it never reaches the prompt.
//! - Errors are message strings; the oracle prefixes them with "ValueError: ".
//! - Python `str.isdigit()` accepts Unicode digits; this crate treats only ASCII
//!   digits as numeric effort keys (other spellings hit the unknown-effort error).
//! - serde_json rejects NaN/Infinity; Basalt's json module accepts them. Not
//!   reachable from real request bodies.

mod encoder;
mod frontend;
mod pyfmt;

use std::borrow::Cow;

/// One rendered segment: `text` plus whether protocol delimiters in it are
/// recognized as control tokens (`special`) or must stay plain data.
/// `text` borrows from the request body unless it was built (a tool schema or
/// a tool-call body).
#[derive(Debug)]
pub struct Segment<'a> {
    pub text: Cow<'a, str>,
    pub special: bool,
}

/// Render a chat completion request body into Qwen4 prompt segments.
/// `Err` carries the same message Basalt's ValueError would carry.
pub fn render(body: &serde_json::Value) -> Result<Vec<Segment<'_>>, String> {
    if !body.is_object() {
        return Err("request body must be an object".to_string());
    }
    let (msgs, tools, effort) = frontend::convert(body)?;
    encoder::render(effort, &msgs, tools.as_deref())
}
