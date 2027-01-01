//! engine-wire — piece E4a: build the Basalt engine request (GENT line + body)
//! from a dsh-rs chat request, byte-identical to Basalt 0.9.0.
//!
//! `gent` renders the request body with `engine_prompt::render` (the same
//! segments Basalt's Qwen4 encoder produces), then writes the GENT line and the
//! body exactly as `EngineSolo._generate_once` does
//! (`~/engines/basalt-0.9.0/serve/engine/process_solo.py:59-63`):
//!
//! ```text
//! GENT {int(max_new)}{sampling_keys}{clip} {nbytes}{header_words}\n{body}
//! ```
//!
//! The rules are written up in `scratch/e4/notes-e4a.md`; the oracle is the 63
//! recordings in `scratch/e4/rec` (`tests/recorded.rs`, ignored).
//!
//! Piece E4a2 adds the SLOT protocol's two commands (`scratch/e4/notes-e4a2.md`):
//! `prompt_cmd` — the PROMPT line + body (process_slots.py:277-284) — and
//! `bgen_cmd` — the BGEN line with sampling keys, the grammar key and the token
//! cap (process_batch.py:45-73, 311-330). The oracle is the 24 recorded chat
//! requests in scratch/e4/oracle-1 (`tests/recorded_slots.rs`, ignored).
//!
//! Scope: the text path (the engine printed `INFO text_prompt=1`) of a chat
//! request. Images (E6d) travel as the `images=` keys of the PROMPT line;
//! [`images`] decodes their bytes. `gent` panics when the request body does
//! not render (bad tool schemas, ...): the recorded requests all render, and
//! the signature has no `Result`.

use serde_json::{json, Value};

mod sse;
pub use sse::{ChatStream, PromptInfo};

/// What comes from the server flags and the model, not from the request.
///
/// The sampling fields are the model file's defaults
/// (`sampling_defaults_from_config`, serve/config.py:630-650: temperature,
/// top_p, top_k, min_p, the penalties, penalty_last_n, seed); a request field
/// that is present and not null wins over its default (service_core.py:471-481
/// `with_defaults`).
#[derive(Clone)]
pub struct WireConfig {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<i64>,
    pub min_p: Option<f64>,
    pub presence_penalty: Option<f64>,
    pub frequency_penalty: Option<f64>,
    pub repetition_penalty: Option<f64>,
    pub penalty_last_n: Option<i64>,
    pub seed: Option<i64>,
    /// `--max-context` the server was started with.
    pub max_context: u32,
    /// `--fit-max-tokens`: text.clip = unset or fit_max_tokens
    /// (service_prompt.py:257).
    pub fit_max_tokens: bool,
    /// The grammar system on: the server's `grammar` flag, whose default is
    /// True (config.py:36, flag_table default), and `grammar_engine`, which
    /// defaults on with it (service.py:58).
    pub grammar: bool,
    /// The server's default thinking budget (`--reasoning-budget-tokens`,
    /// service_core.py:384 read at 462), used when the request names none.
    pub reasoning_budget_tokens: Option<i64>,
    /// The server's default effort when the request names no effort and no
    /// thinking switch (`--reasoning-effort`; thinking_kwargs,
    /// service_prompt.py:147-153). None: the server names no default.
    pub default_reasoning_effort: Option<&'static str>,
    /// The server's `--word-bias` list, `id:value,id:value`, carried on the
    /// request line as the `logit_bias` key (request_parse.cpp:87). None: the
    /// option is off and the line is built byte for byte as before.
    pub word_bias: Option<String>,
}

/// The values Basalt 0.9.0 used for this model in the E4 recordings: the
/// recorder started the server with no sampling flags, so the GENT lines carry
/// the model file's defaults (temperature=1.0 top_p=0.95 top_k=20) plus
/// `--max-context 131072 --fit-max-tokens` (scratch/e4/notes.md item 1,
/// scratch/e4/notes-e4a.md).
pub const RECORDED_SERVER: WireConfig = WireConfig {
    temperature: Some(1.0),
    top_p: Some(0.95),
    top_k: Some(20),
    min_p: None,
    presence_penalty: None,
    frequency_penalty: None,
    repetition_penalty: None,
    penalty_last_n: None,
    seed: None,
    max_context: 131072,
    fit_max_tokens: true,
    grammar: true,
    reasoning_budget_tokens: None,
    default_reasoning_effort: None,
    word_bias: None,
};

/// The server that produced scratch/e4/oracle-1: manifiestate_qwen4 starts
/// Basalt 0.9.0 with `--max-context 131072 --reasoning-effort medium
/// --reasoning-budget-tokens 16384 --answer-room 0 --fit-max-tokens`
/// (~/bin/manifiestate_qwen4:57-63), so the model file's sampling defaults
/// (temperature=1.0 top_p=0.95 top_k=20) stand. `--answer-room` is not needed:
/// answer_budget runs only for unclipped prompts (service.py:218), and every
/// recorded request is clipped.
pub const ORACLE_SERVER: WireConfig = WireConfig {
    temperature: Some(1.0),
    top_p: Some(0.95),
    top_k: Some(20),
    min_p: None,
    presence_penalty: None,
    frequency_penalty: None,
    repetition_penalty: None,
    penalty_last_n: None,
    seed: None,
    max_context: 131072,
    fit_max_tokens: true,
    grammar: true,
    reasoning_budget_tokens: Some(16384),
    default_reasoning_effort: Some("medium"),
    word_bias: None,
};

/// The engine rejects prompt + max_new + 8 > context (serve/prompt.py:12).
const CTX_SLACK: i64 = 8;
/// The penalty window of a request that sets a penalty but no penalty_last_n
/// (serve/engine/process.py:107).
const PENALTY_LAST_N_DEFAULT: i64 = 64;
/// The engine stores the closing token IDs as int32_t (serve/util/text.py:11).
const THINK_CLOSE_MAX: i64 = (1 << 31) - 1;

/// Build the full engine request (GENT line, newline, body).
pub fn gent(request: &Value, cfg: &WireConfig) -> Vec<u8> {
    let (body, plain, cuts) = render_spans(request);

    // max_new (notes-e4a.md "max_new"): the request's first truthy
    // max_completion_tokens / max_tokens, else ctx - CTX_SLACK.
    let checked = checked_max_tokens(request);
    let unset = checked <= 0;
    let max_new = if unset {
        i64::from(cfg.max_context) - CTX_SLACK
    } else {
        checked
    };
    // process_solo.py:61: " clip=1" iff text.clip; text.clip = unset or
    // fit_max_tokens (service_prompt.py:257).
    let clip_text = unset || cfg.fit_max_tokens;

    let mut keys = sampling_keys(request, cfg);
    keys.push_str(&bias_key(cfg, thinking_on(request, cfg)));

    let mut out: Vec<u8> = Vec::with_capacity(body.len() + keys.len() + 128);
    out.extend_from_slice(b"GENT ");
    out.extend_from_slice(max_new.to_string().as_bytes());
    out.extend_from_slice(keys.as_bytes());
    if clip_text {
        out.extend_from_slice(b" clip=1");
    }
    out.push(b' ');
    out.extend_from_slice(body.len().to_string().as_bytes());
    out.extend_from_slice(header_words(&plain, &cuts).as_bytes());
    out.push(b'\n');
    out.extend_from_slice(&body);
    out
}

/// Body and spans of the request (serve/prompt.py:79-100): the segments joined,
/// the plain spans and the cuts of the model's render_spans
/// (serve/models/qwen4.py:54-63). Empty segments are skipped everywhere; cuts
/// drop the last segment's end (cuts[:-1]).
fn render_spans(request: &Value) -> (Vec<u8>, Vec<(usize, usize)>, Vec<usize>) {
    let segments = engine_prompt::render(request)
        .unwrap_or_else(|e| panic!("engine-wire: request does not render: {e}"));
    let mut body: Vec<u8> = Vec::new();
    let mut plain: Vec<(usize, usize)> = Vec::new();
    let mut cuts: Vec<usize> = Vec::new();
    let mut at = 0usize;
    for seg in &segments {
        if seg.text.is_empty() {
            continue;
        }
        let start = at;
        at += seg.text.len();
        body.extend_from_slice(seg.text.as_bytes());
        if !seg.special {
            plain.push((start, at));
        }
        cuts.push(at);
    }
    cuts.pop();
    // byte_cuts: sorted set of byte offsets (serve/prompt.py:91-94). Segment
    // boundaries are already ascending, so the sort is a no-op here; the dedup
    // guards a hypothetical zero-length gap.
    cuts.sort_unstable();
    cuts.dedup();
    (body, plain, cuts)
}

/// header_words (serve/prompt.py:97-100): " plain=a:b,c:d cut=x,y,z"; each word
/// carries its leading space and a word is left out when its list is empty.
fn header_words(plain: &[(usize, usize)], cuts: &[usize]) -> String {
    let mut s = String::new();
    if !plain.is_empty() {
        s.push_str(" plain=");
        for (i, (a, b)) in plain.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&a.to_string());
            s.push(':');
            s.push_str(&b.to_string());
        }
    }
    if !cuts.is_empty() {
        s.push_str(" cut=");
        for (i, c) in cuts.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&c.to_string());
        }
    }
    s
}

/// E4a2: the PROMPT command Basalt 0.9.0 sends to the SLOT engine for a chat
/// request (process_slots.py:277-284 `_hold_prompt`):
///
/// ```text
/// PROMPT {len(body)}{header_words}{images}\n{body}
/// ```
///
/// E6d: `images` is `" images={key},{key}"` when the request carries image
/// keys, in the order the images render; empty otherwise.
///
/// No sampling keys and no max_new on the line; the body has no trailing
/// newline — the next command byte follows it directly. The engine answers
/// `PROMPT <handle> <ntok>`; `#<handle>` is the BGEN ref. `cfg` carries nothing
/// the PROMPT line needs; it is kept for symmetry with `bgen_cmd`.
pub fn prompt_cmd(request: &Value, cfg: &WireConfig, image_keys: &[String]) -> Vec<u8> {
    let _ = cfg;
    let (body, plain, cuts) = render_spans(request);
    let mut out: Vec<u8> = Vec::with_capacity(body.len() + 64);
    out.extend_from_slice(b"PROMPT ");
    out.extend_from_slice(body.len().to_string().as_bytes());
    out.extend_from_slice(header_words(&plain, &cuts).as_bytes());
    if !image_keys.is_empty() {
        out.extend_from_slice(b" images=");
        for (i, key) in image_keys.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(key.as_bytes());
        }
    }
    out.push(b'\n');
    out.extend_from_slice(&body);
    out
}

/// E4a2: the BGEN command Basalt 0.9.0 sends for the prompt held under
/// `handle` (process_batch.py:325-330):
///
/// ```text
/// BGEN 0 {left}{keys} #{handle}
/// ```
///
/// Slot 0: the recorded server ran one slot (INFO batch_slots=1). Keys are the
/// sampling keys plus the grammar key (process.py:784) plus ` clip=1` when
/// ids.clip (process_batch.py:47-49: unset max_new or --fit-max-tokens).
/// `left` is the first run's: min(cap_limit - len(out), slot room) with
/// out = [] (process_batch.py:313-320). The room clamp needs the engine's
/// prompt token count — the PROMPT reply — which this signature does not take,
/// so only the n=0 ceiling is applied here (scratch/e4/notes-e4a2.md); no
/// recorded request is near it. `more=1` (another request waits) and the
/// continuation ref `+ids` never occur in the oracle and are not built.
pub fn bgen_cmd(request: &Value, cfg: &WireConfig, handle: i64) -> Vec<u8> {
    let thinking = thinking_on(request, cfg);
    let checked = checked_max_tokens(request);
    let unset = checked <= 0;
    let ctx = i64::from(cfg.max_context);
    // service_prompt.py:254-256: max_new = the request's first truthy
    // max_completion_tokens / max_tokens, else ctx - CTX_SLACK.
    let mut cap = if unset { ctx - CTX_SLACK } else { checked };
    // service.py:221-226 (first pass, thought = 0): a thinking budget under
    // the cap becomes the cap; without thinking there is no budget (service.py:65).
    if thinking {
        if let Some(budget) = budget_of(request, cfg) {
            cap = cap.min(budget);
        }
    }
    // prompt.py:106-117 (settle) clamps against the engine's prompt token count;
    // bgen_cmd does not receive it, so only the n=0 ceiling is applied.
    let left = cap.min(ctx - CTX_SLACK);
    // process_batch.py:47-49: keys, then clip=1 when ids.clip.
    let clip_text = unset || cfg.fit_max_tokens;
    let mut keys = sampling_keys(request, cfg);
    keys.push_str(&bias_key(cfg, thinking));
    keys.push_str(&grammar_key(request, cfg, thinking));
    if clip_text {
        keys.push_str(" clip=1");
    }
    format!("BGEN 0 {left}{keys} #{handle}").into_bytes()
}

/// The ` logit_bias=<list>` key (request_parse.cpp:87): the server's `--word-bias`
/// list, carried only by a request that thinks. Empty when the option is off or
/// the request does not think (an effort-off reply).
fn bias_key(cfg: &WireConfig, thinking: bool) -> String {
    match &cfg.word_bias {
        Some(bias) if thinking => format!(" logit_bias={bias}"),
        _ => String::new(),
    }
}

/// Basalt's `parse_logit_bias` (core/logit_bias.hpp) as a check: the server's
/// `--word-bias` list, `id:value,id:value`, validated against the engine's
/// vocabulary before the first request. Returns each pair's id and the value as
/// written (for the startup log); a bad list is the `Err` carrying Basalt's text.
pub fn check_word_bias(text: &str, vocab: usize) -> Result<Vec<(u32, String)>, String> {
    if text.is_empty() || vocab == 0 {
        return Err("empty logit_bias or invalid vocabulary".to_string());
    }
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut seen = vec![false; vocab];
    let mut out: Vec<(u32, String)> = Vec::new();
    let mut banned = 0usize;
    loop {
        // The id starts with a digit (logit_bias.hpp:23).
        if pos >= bytes.len() || !bytes[pos].is_ascii_digit() {
            return Err("invalid logit_bias token id".to_string());
        }
        let id_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        // The id is followed by ':', lies inside the vocabulary and is not repeated.
        if pos >= bytes.len() || bytes[pos] != b':' {
            return Err("logit_bias id outside the vocabulary, repeated, or missing ':'".to_string());
        }
        let id: u64 = text[id_start..pos]
            .parse()
            .map_err(|_| "logit_bias id outside the vocabulary, repeated, or missing ':'".to_string())?;
        pos += 1;
        if id as usize >= vocab || seen[id as usize] {
            return Err("logit_bias id outside the vocabulary, repeated, or missing ':'".to_string());
        }
        // The value is a finite number in -100..100, followed by ',' or the end.
        let val_start = pos;
        scan_float(bytes, &mut pos);
        if pos == val_start {
            return Err("invalid logit_bias value (expected -100..100)".to_string());
        }
        let raw = &text[val_start..pos];
        let value: f64 = raw
            .parse()
            .map_err(|_| "invalid logit_bias value (expected -100..100)".to_string())?;
        if !value.is_finite() || !(-100.0..=100.0).contains(&value) {
            return Err("invalid logit_bias value (expected -100..100)".to_string());
        }
        if pos < bytes.len() && bytes[pos] != b',' {
            return Err("invalid logit_bias value (expected -100..100)".to_string());
        }
        seen[id as usize] = true;
        banned += (value == -100.0) as usize;
        out.push((id as u32, raw.to_string()));
        if pos >= bytes.len() {
            break;
        }
        pos += 1;
    }
    if banned == vocab {
        return Err("logit_bias bans the entire vocabulary".to_string());
    }
    Ok(out)
}

/// Scan a C `strtof`-style float from `bytes[*pos..]`, advancing `pos`: an
/// optional sign, digits with at most one '.', and an optional exponent. It
/// stops at the first byte that cannot continue the number (strtof leaves its
/// `end` there); a value with no digit consumes nothing.
fn scan_float(bytes: &[u8], pos: &mut usize) {
    let mut p = *pos;
    if p < bytes.len() && (bytes[p] == b'+' || bytes[p] == b'-') {
        p += 1;
    }
    let mut digits = 0;
    while p < bytes.len() && bytes[p].is_ascii_digit() {
        p += 1;
        digits += 1;
    }
    if p < bytes.len() && bytes[p] == b'.' {
        p += 1;
        while p < bytes.len() && bytes[p].is_ascii_digit() {
            p += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return; // strtof consumed nothing: the caller sees pos unchanged
    }
    if p < bytes.len() && (bytes[p] == b'e' || bytes[p] == b'E') {
        let mut q = p + 1;
        if q < bytes.len() && (bytes[q] == b'+' || bytes[q] == b'-') {
            q += 1;
        }
        let mut edigits = 0;
        while q < bytes.len() && bytes[q].is_ascii_digit() {
            q += 1;
            edigits += 1;
        }
        if edigits > 0 {
            p = q;
        }
    }
    *pos = p;
}

/// The request's own max_new: the value the request asks for, capped by the
/// context room, before the thinking budget narrows it — what `bgen_cmd`
/// computes as `cap` before the budget. The server reads it when a length
/// BDONE comes to check whether the BGEN's max was the budget (under this
/// value) or the request's own.
pub fn request_max_tokens(request: &Value, cfg: &WireConfig) -> i64 {
    let ctx = i64::from(cfg.max_context) - CTX_SLACK;
    let checked = checked_max_tokens(request);
    let cap = if checked <= 0 { ctx } else { checked };
    cap.min(ctx)
}

/// E5h: validate a request before the builders run on it: the checks the
/// request-time code makes as panics, with the same rules and the same texts
/// as `Err` instead. The server calls it before queueing a request, so a bad
/// field answers 400 instead of aborting the process. Render (the prompt body)
/// is checked apart: see `engine_prompt::render`.
pub fn validate(request: &Value, cfg: &WireConfig) -> Result<(), String> {
    // The order bgen_cmd makes its checks: thinking_on first (its own fields),
    // then checked_max_tokens, then the budget (only when thinking is on),
    // then the grammar key (tool_choice, the schema, the tools).
    if let Some(b) = request.get("reasoning_budget").filter(|v| !v.is_null()) {
        if int_of(b).is_none() {
            return Err(format!("reasoning_budget: expected a whole number, not {b}"));
        }
    }
    let eff = request
        .get("reasoning_effort")
        .filter(|v| !v.is_null())
        .or_else(|| {
            request
                .get("reasoning")
                .and_then(|r| r.get("effort"))
                .filter(|v| !v.is_null())
        });
    check_effort(eff)?;
    if let Some(t) = request.get("chat_template_kwargs").and_then(|v| v.as_object()) {
        check_effort(t.get("reasoning_effort"))?;
    }
    for key in ["max_completion_tokens", "max_tokens"] {
        let v = match request.get(key) {
            Some(v) if !v.is_null() => v,
            _ => continue,
        };
        let n = match int_of(v) {
            Some(n) => n,
            None => return Err(format!("{key}: expected an integer, not {v}")),
        };
        if n < -1 {
            return Err(format!("{key}: expected an integer >= -1, not {v}"));
        }
    }
    if thinking_on(request, cfg) {
        check_budget(request)?;
    }
    check_grammar(request, cfg)?;
    // E6d: the images decode here too, so a bad image answers 400 like any
    // other bad field.
    images(request)?;
    Ok(())
}

/// E6d: the bytes of every image the request carries, in the order they
/// render — the render order, which a reordering of tool results can change,
/// so the sources come from [`engine_prompt::render_with_images`], not from
/// the body. Only data: URLs with base64 data are accepted; any other source
/// is an error that says so.
pub fn images(request: &Value) -> Result<Vec<Vec<u8>>, String> {
    let (_segs, sources) = engine_prompt::render_with_images(request)?;
    let mut out: Vec<Vec<u8>> = Vec::with_capacity(sources.len());
    for src in &sources {
        out.push(image_bytes(src)?);
    }
    Ok(out)
}

/// One image source's bytes: a `data:` URL whose media type carries the
/// `base64` parameter, as `urllib.parse` reads it.
fn image_bytes(src: &str) -> Result<Vec<u8>, String> {
    let rest = src
        .strip_prefix("data:")
        .ok_or_else(|| format!("image source is not a data: URL: {src}"))?;
    let (meta, data) = rest
        .split_once(',')
        .ok_or_else(|| format!("image source is not a data: URL: {src}"))?;
    if !meta.ends_with(";base64") && meta != "base64" {
        return Err(format!("image source is not base64 data: {src}"));
    }
    b64_decode(data).map_err(|e| format!("image source: {e}"))
}

/// A small strict base64 decoder: the standard alphabet, `=` padding only at
/// the end, 0, 1 or 2 padding characters. No new dependency.
fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    let pad = bytes.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 {
        return Err("base64 has more than two padding characters".to_string());
    }
    let core = &bytes[..bytes.len() - pad];
    if core.len() % 4 == 1 {
        return Err("base64 has an invalid length".to_string());
    }
    let mut out: Vec<u8> = Vec::with_capacity(core.len() / 4 * 3 + 2);
    for chunk in core.chunks(4) {
        let mut acc: u32 = 0;
        for &c in chunk {
            let v = val(c).ok_or_else(|| {
                format!(
                    "base64 has a character outside the alphabet: '{}'",
                    c as char
                )
            })?;
            acc = (acc << 6) | v as u32;
        }
        // A 2-, 3- or 4-character chunk carries 12, 18 or 24 bits; the
        // leading 8, 16 or 24 of them are the decoded bytes.
        let total = chunk.len() * 6;
        let nout = chunk.len() * 3 / 4;
        for i in 0..nout {
            out.push(((acc >> (total - 8 * (i + 1))) & 0xff) as u8);
        }
    }
    Ok(out)
}

/// `apply_effort` (serve/frontend.py:121-133) as a check: the same rules, the
/// same text as its panic.
fn check_effort(v: Option<&Value>) -> Result<(), String> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    if v.as_str() == Some("") {
        return Ok(()); // frontend.py:123: None or "" names nothing
    }
    if v.is_boolean() {
        // frontend.py:125-126: False turns thinking off; True is not a level.
        if v.as_bool() == Some(false) {
            return Ok(());
        }
        return Err(format!("unknown reasoning effort {v}"));
    }
    let key = if let Some(s) = v.as_str() {
        s.trim().to_lowercase()
    } else if let Some(i) = int_of(v) {
        i.to_string()
    } else {
        return Err(format!("unknown reasoning effort {v}"));
    };
    if !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = key.parse::<i64>() {
            if (1..=100).contains(&n) {
                return Ok(());
            }
        }
    }
    match key.as_str() {
        "none" | "off" | "disabled" | "false" | "no_think" | "minimal" | "low" | "medium"
        | "high" | "xhigh" | "max" | "maximum" => Ok(()),
        _ => Err(format!("unknown reasoning effort {v}")),
    }
}

/// `budget_of` (service_core.py:448-469) as a check: the request's budget
/// fields, the same whole-number rules and text as its panic. The server
/// default is a number and needs no check.
fn check_budget(request: &Value) -> Result<(), String> {
    let mut value = None;
    for key in [
        "reasoning_budget_tokens",
        "thinking_budget_tokens",
        "reasoning_budget",
    ] {
        if let Some(v) = request.get(key).filter(|v| !v.is_null()) {
            value = Some(v);
            break;
        }
    }
    if value.is_none() {
        value = request
            .get("thinking")
            .and_then(|t| t.get("budget_tokens"))
            .filter(|v| !v.is_null());
    }
    let Some(v) = value else {
        return Ok(());
    };
    if v.is_boolean() {
        return Err(format!("reasoning budget: expected a whole number, not {v}"));
    }
    if int_of(v).is_none() {
        match v.as_f64() {
            // service_core.py:465-466: a float is taken when it is whole.
            Some(f) if f == f.trunc() => {}
            _ => return Err(format!("reasoning budget: expected a whole number, not {v}")),
        }
    }
    Ok(())
}

/// `tool_choice_of` (serve/tool_calls.py:161-185) as a check: the same rules,
/// the same texts as its two panics; the choice kind on success.
fn check_tool_choice(v: Option<&Value>) -> Result<&'static str, String> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok("auto");
    };
    if let Some(s) = v.as_str() {
        match s {
            "auto" => return Ok("auto"),
            "none" => return Ok("none"),
            "required" => return Ok("required"),
            _ => {}
        }
    }
    if let Some(obj) = v.as_object() {
        let kind = obj.get("type").and_then(|t| t.as_str());
        if kind == Some("auto") {
            return Ok("auto");
        }
        if kind == Some("none") {
            return Ok("none");
        }
        if matches!(kind, Some("any") | Some("required")) {
            return Ok("required");
        }
        if matches!(kind, Some("function") | Some("tool") | Some("custom")) {
            let name = obj
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .or_else(|| obj.get("name").and_then(|n| n.as_str()))
                .filter(|n| !n.is_empty());
            if name.is_some() {
                return Ok("named");
            }
            return Err("tool_choice: a named choice needs the tool's name".to_string());
        }
    }
    Err("tool_choice: unsupported value".to_string())
}

/// `grammar_spec` (serve/api/grammar.py:54-79) as a check: the schema the
/// json_schema answer needs, the tool_choice and the tool objects `as_function`
/// reads — the same rules and texts as their panics.
fn check_grammar(request: &Value, cfg: &WireConfig) -> Result<(), String> {
    let response_format = request.get("response_format").filter(|v| v.is_object());
    let mut answer = false;
    let kind = response_format
        .and_then(|rf| rf.get("type"))
        .and_then(|t| t.as_str());
    if kind == Some("json_schema") {
        let spec = response_format
            .and_then(|rf| rf.get("json_schema"))
            .filter(|v| truthy(Some(v)) && v.is_object());
        let fallback = Value::Object(serde_json::Map::new());
        let spec = spec.unwrap_or(&fallback);
        let strict = spec.get("strict") == Some(&Value::Bool(true));
        if cfg.grammar || strict {
            if spec.get("schema").is_none() {
                return Err("response_format.json_schema: missing schema".to_string());
            }
            answer = true;
        }
    } else if kind == Some("json_object") && cfg.grammar {
        answer = true;
    }
    let kind_tc = check_tool_choice(request.get("tool_choice"))?;
    let tools: Option<&Vec<Value>> = match kind_tc {
        "none" => None,
        _ => request
            .get("tools")
            .and_then(|t| t.as_array())
            .filter(|a| !a.is_empty()),
    };
    let Some(tools) = tools else {
        return Ok(());
    };
    // grammar.py:70-72: the tools are only read when the grammar keeps them.
    let use_answer = answer && kind_tc == "auto";
    if !use_answer && !cfg.grammar && !strict_tools(request.get("tools").unwrap_or(&Value::Null))
    {
        return Ok(());
    }
    // as_function reads every tool as an object (grammar.py:43).
    for tool in tools {
        if !tool.is_object() {
            return Err(format!("tool: expected an object, not {tool}"));
        }
    }
    Ok(())
}

/// `_checked_max_tokens` (serve/handler_body.py:26-38): the first key present
/// with a truthy int value; int, not bool, >= -1. 0 when none.
fn checked_max_tokens(request: &Value) -> i64 {
    let mut picked = 0i64;
    for key in ["max_completion_tokens", "max_tokens"] {
        let v = match request.get(key) {
            Some(v) if !v.is_null() => v,
            _ => continue,
        };
        let n = int_of(v)
            .unwrap_or_else(|| panic!("{key}: expected an integer, not {v}"));
        if n < -1 {
            panic!("{key}: expected an integer >= -1, not {v}");
        }
        if picked == 0 && n != 0 {
            picked = n;
        }
    }
    picked
}

/// `sampling_keys` (serve/engine/process.py:706-794): the GENT line's sampling
/// keys in Basalt's order, each ` name=value` with a leading space; a field
/// left out is not sent. The value of each field is the request's when it is
/// present and not null, else the model default (with_defaults,
/// service_core.py:471-481); a request temperature of 0 drops the default
/// penalties (GREEDY_DROPS, service_core.py:32).
///
/// The grammar/gprompt/reply/script_filter/projection/bias/logprobs keys are
/// built by helpers outside the range read for this piece; they are unset for
/// the recorded chat requests, so they are left out here (see the report).
fn sampling_keys(request: &Value, cfg: &WireConfig) -> String {
    // A greedy request (its own temperature 0) takes no default penalty.
    let greedy = request
        .get("temperature")
        .filter(|v| !v.is_null())
        .is_some_and(|v| number(v).is_some_and(|f| f == 0.0));

    let mut keys = String::new();
    // clip=1 first when the sampling dict asks for it (CLIP_KEY, serve/prompt.py:14).
    if truthy(request.get("_clip")) {
        keys.push_str(" clip=1");
    }
    let t = field(request, "temperature", cfg.temperature.map(json_f64));
    if let Some(f) = number(&t).filter(|f| *f > 0.0) {
        keys.push_str(&format!(" temperature={}", py_float_repr(f)));
    }
    let tp = field(request, "top_p", cfg.top_p.map(json_f64));
    if let Some(f) = number(&tp) {
        keys.push_str(&format!(" top_p={}", py_float_repr(f)));
    }
    let tk = field(request, "top_k", cfg.top_k.map(json_i64));
    if let Some(s) = int_field(&tk) {
        keys.push_str(&format!(" top_k={s}"));
    }
    let mp = field(request, "min_p", cfg.min_p.map(json_f64));
    if let Some(f) = number(&mp) {
        keys.push_str(&format!(" min_p={}", py_float_repr(f)));
    }
    let rp = field(request, "repetition_penalty", (if greedy { None } else { cfg.repetition_penalty }).map(json_f64));
    let pf = field(request, "frequency_penalty", (if greedy { None } else { cfg.frequency_penalty }).map(json_f64));
    let pp = field(request, "presence_penalty", (if greedy { None } else { cfg.presence_penalty }).map(json_f64));
    let rp_on = number(&rp).is_some_and(|f| f != 1.0);
    let pf_on = number(&pf).is_some_and(|f| f != 0.0);
    let pp_on = number(&pp).is_some_and(|f| f != 0.0);
    if rp_on {
        keys.push_str(&format!(" penalty_repeat={}", py_float_repr(number(&rp).unwrap())));
    }
    if pf_on {
        keys.push_str(&format!(" penalty_freq={}", py_float_repr(number(&pf).unwrap())));
    }
    if pp_on {
        keys.push_str(&format!(" penalty_present={}", py_float_repr(number(&pp).unwrap())));
    }
    if rp_on || pf_on || pp_on {
        // The window the penalties count over: the request's, else llama.cpp's default.
        let pln = field(request, "penalty_last_n", (if greedy { None } else { cfg.penalty_last_n }).map(json_i64));
        let n = if number(&pln).is_some() {
            py_int_repr(&pln).unwrap_or_default()
        } else {
            PENALTY_LAST_N_DEFAULT.to_string()
        };
        keys.push_str(&format!(" penalty_last_n={n}"));
    }
    let tt = field(request, "thinking_temperature", None);
    let tc = field(request, "think_close", None);
    if number(&tt).is_some_and(|f| f >= 0.0)
        && valid_think_close(&tc)
        && number(&tc).is_some_and(|f| f >= 0.0)
    {
        let close = py_int_repr(&tc).unwrap_or_default();
        keys.push_str(&format!(" think_temp={} think_close={}", py_float_repr(number(&tt).unwrap()), close));
        let seq = field(request, "think_close_seq", None);
        if valid_think_close_seq(&seq) {
            keys.push_str(&format!(" think_close_seq={}", seq.as_str().unwrap_or_default()));
        }
    }
    let seed = field(request, "seed", cfg.seed.map(json_i64));
    if let Some(s) = int_field(&seed) {
        keys.push_str(&format!(" seed={s}"));
    }
    let z = field(request, "tfs", None);
    if let Some(f) = number(&z).filter(|f| *f > 0.0 && *f < 1.0) {
        keys.push_str(&format!(" tfs={}", py_float_repr(f)));
    }
    let ty = field(request, "typical", None);
    if let Some(f) = number(&ty).filter(|f| *f > 0.0 && *f < 1.0) {
        keys.push_str(&format!(" typ={}", py_float_repr(f)));
    }
    let ta = field(request, "top_a", None);
    if let Some(f) = number(&ta).filter(|f| *f > 0.0) {
        keys.push_str(&format!(" top_a={}", py_float_repr(f)));
    }
    let xp = field(request, "xtc_probability", None);
    if let Some(f) = number(&xp).filter(|f| *f > 0.0) {
        keys.push_str(&format!(" xtc_p={}", py_float_repr(f)));
        let xt = field(request, "xtc_threshold", None);
        if let Some(g) = number(&xt).filter(|g| *g > 0.0) {
            keys.push_str(&format!(" xtc_t={}", py_float_repr(g)));
        }
    }
    let lo = field(request, "dynatemp_min", None);
    let hi = field(request, "dynatemp_max", None);
    let (lo_n, hi_n) = (number(&lo), number(&hi));
    if let (Some(a), Some(b)) = (lo_n, hi_n) {
        if a != b {
            keys.push_str(&format!(" dyna_lo={} dyna_hi={}", py_float_repr(a), py_float_repr(b)));
            let ex = field(request, "dynatemp_exponent", None);
            if let Some(f) = number(&ex).filter(|f| *f > 0.0) {
                keys.push_str(&format!(" dyna_exp={}", py_float_repr(f)));
            }
        }
    }
    let sf = field(request, "smoothing_factor", None);
    if let Some(f) = number(&sf).filter(|f| *f > 0.0) {
        keys.push_str(&format!(" sm_f={}", py_float_repr(f)));
        let sc = field(request, "smoothing_curve", None);
        if number(&sc).is_some() {
            keys.push_str(&format!(" sm_c={}", py_float_repr(number(&sc).unwrap())));
        }
    }
    // relaxed_drafting: 0 or false for exact sampling.
    let rd = field(request, "relaxed_drafting", None);
    if rd.is_boolean() && !rd.as_bool().unwrap_or(false) {
        keys.push_str(" relax=0");
    } else if let Some(f) = number(&rd) {
        keys.push_str(&format!(" relax={}", py_float_repr(f)));
    }
    if keys.contains('\r') || keys.contains('\n') || keys.contains('\0') {
        panic!("engine sampling keys must not contain line breaks or NUL bytes");
    }
    keys
}

/// An effort level a request (or the server default) names: `minimal` is its
/// own case for a template without that level, every other level thinks.
enum Effort {
    Minimal,
    Thinks,
}

/// The effort of a request whose thought may be closed early: "low" or "high" when the request (or the server's
/// default) names exactly that and the reply may think, else `None`. The fields are the ones [`thinking_on`]
/// reads, in its order. `check_request` has passed, so nothing here panics.
pub fn early_close_effort(request: &Value, cfg: &WireConfig) -> Option<&'static str> {
    if !thinking_on(request, cfg) {
        return None;
    }
    let named = [
        request.get("chat_template_kwargs").and_then(|t| t.get("reasoning_effort")),
        request.get("reasoning_effort"),
        request.get("reasoning").and_then(|r| r.get("effort")),
    ];
    let named = named.into_iter().flatten().find(|v| !v.is_null() && v.as_str() != Some(""));
    let named = match named {
        Some(v) => v.as_str()?.trim().to_lowercase(),
        None => cfg.default_reasoning_effort?.to_string(),
    };
    ["low", "high"].into_iter().find(|effort| *effort == named)
}

/// Whether the reply may open a thinking block, as the server decides it
/// (service_prompt.py:133-153 `thinking_on`/`minimal_off`/`thinking_kwargs` +
/// frontend.py:724-745): the request's own `skip_thought` field (exactly
/// true) wins before all of them — the answer is plain text from its first
/// token — then an off from any field wins; else the effort level decides.
/// Qwen4 (qwen4.py:125 extends Qwen, qwen.py:22-34): minimal_effort
/// =false and none_effort=false (models/__init__.py:42-43), so `minimal` and
/// `enable_thinking: false` both turn thinking off. With no field at all the
/// server's default effort applies (service_prompt.py:151-153).
fn thinking_on(request: &Value, cfg: &WireConfig) -> bool {
    // skip_thought (dsh-rs's own field, not Basalt's): exactly true means the
    // answer is plain text from its first token; it wins before any other
    // field is read. Any other value, or no field, changes nothing.
    if request.get("skip_thought") == Some(&Value::Bool(true)) {
        return false;
    }
    // None = not named; the template's default is on (service_prompt.py:137).
    let mut enable_thinking: Option<bool> = None;
    let mut effort: Option<Effort> = None;
    // llama_budget(reasoning_budget) (frontend.py:734, 146-158): 0 is thinking
    // off, a negative is unbounded (the top level), N > 0 is a token level.
    if let Some(b) = request.get("reasoning_budget").filter(|v| !v.is_null()) {
        let n = int_of(b).unwrap_or_else(|| panic!("reasoning_budget: expected a whole number, not {b}"));
        if n == 0 {
            enable_thinking = Some(false);
        } else {
            effort = Some(Effort::Thinks);
        }
    }
    // effort_kwargs(reasoning_effort or reasoning.effort) (frontend.py:735).
    let eff = request
        .get("reasoning_effort")
        .filter(|v| !v.is_null())
        .or_else(|| request.get("reasoning").and_then(|r| r.get("effort")).filter(|v| !v.is_null()));
    apply_effort(eff, &mut enable_thinking, &mut effort);
    // The generic off switches (frontend.py:736-739).
    if request.get("reasoning").and_then(|r| r.get("enabled")) == Some(&Value::Bool(false)) {
        enable_thinking = Some(false);
    }
    if request.get("enable_thinking") == Some(&Value::Bool(false)) {
        enable_thinking = Some(false);
    }
    // chat_template_kwargs (frontend.py:740-745): "thinking" is Qwen4's own
    // name for enable_thinking and wins over it.
    if let Some(t) = request.get("chat_template_kwargs").and_then(|v| v.as_object()) {
        apply_effort(t.get("reasoning_effort"), &mut enable_thinking, &mut effort);
        let switch_off = t.contains_key("enable_thinking") && !t.contains_key("thinking") && !truthy(t.get("enable_thinking"));
        let thinking_off = t.contains_key("thinking") && !truthy(t.get("thinking"));
        if switch_off || thinking_off {
            enable_thinking = Some(false);
        }
    }
    // minimal_off (service_prompt.py:141-145): Qwen4 has no minimal level, so
    // minimal turns thinking off.
    if matches!(effort, Some(Effort::Minimal)) {
        effort = None;
        enable_thinking = Some(false);
    }
    // thinking_kwargs (service_prompt.py:147-153): the server's default effort
    // when the request names no effort and no thinking switch.
    if effort.is_none() && enable_thinking.is_none() {
        if let Some(d) = cfg.default_reasoning_effort {
            apply_effort(Some(&Value::String(d.to_string())), &mut enable_thinking, &mut effort);
        }
    }
    // thinking_on (service_prompt.py:133-139): enable_thinking not False -> on;
    // none_effort=false, so an off stays off.
    enable_thinking != Some(false)
}

/// `effort_kwargs` (serve/frontend.py:121-133) applied to one field: None or ""
/// names nothing, False turns thinking off, a level names it, unknown is a 400.
fn apply_effort(v: Option<&Value>, et: &mut Option<bool>, effort: &mut Option<Effort>) {
    let Some(v) = v.filter(|v| !v.is_null()) else { return };
    if v.as_str() == Some("") {
        return; // frontend.py:123: None or "" names nothing
    }
    if v.is_boolean() {
        // frontend.py:125-126: False turns thinking off; True reaches str(value)
        // = "true", which is not in EFFORT: a 400.
        if v.as_bool() == Some(false) {
            *et = Some(false);
        } else {
            panic!("unknown reasoning effort {v}");
        }
        return;
    }
    // frontend.py:127: str(value).strip().lower().
    let key = if let Some(s) = v.as_str() {
        s.trim().to_lowercase()
    } else if let Some(i) = int_of(v) {
        i.to_string()
    } else {
        // str(float) is never a digit string or an EFFORT key: a 400.
        panic!("unknown reasoning effort {v}");
    };
    // frontend.py:128-129: a digit string 1..100 is a level the dialect takes.
    if !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = key.parse::<i64>() {
            if (1..=100).contains(&n) {
                *effort = Some(Effort::Thinks);
                return;
            }
        }
    }
    // EFFORT (frontend.py:116-117).
    match key.as_str() {
        "none" | "off" | "disabled" | "false" | "no_think" => *et = Some(false),
        "minimal" => *effort = Some(Effort::Minimal),
        "low" | "medium" | "high" | "xhigh" | "max" | "maximum" => *effort = Some(Effort::Thinks),
        _ => panic!("unknown reasoning effort {v}"),
    }
}

/// `Service.reasoning_budget` (service_core.py:448-469): the request's thinking
/// budget, else the server's default (use_default, service.py:65); 0 or less is
/// none. Fields: reasoning_budget_tokens, thinking_budget_tokens,
/// reasoning_budget, then Anthropic's thinking.budget_tokens.
fn budget_of(request: &Value, cfg: &WireConfig) -> Option<i64> {
    let mut value = None;
    for key in ["reasoning_budget_tokens", "thinking_budget_tokens", "reasoning_budget"] {
        if let Some(v) = request.get(key).filter(|v| !v.is_null()) {
            value = Some(v);
            break;
        }
    }
    if value.is_none() {
        value = request.get("thinking").and_then(|t| t.get("budget_tokens")).filter(|v| !v.is_null());
    }
    let Some(v) = value else {
        return cfg.reasoning_budget_tokens;
    };
    let n = if v.is_boolean() {
        panic!("reasoning budget: expected a whole number, not {v}");
    } else if let Some(i) = int_of(v) {
        i
    } else {
        match v.as_f64() {
            Some(f) if f == f.trunc() => f as i64, // service_core.py:465-466
            _ => panic!("reasoning budget: expected a whole number, not {v}"),
        }
    };
    (n > 0).then_some(n)
}

/// The ` grammar=<JSON>` key (process.py:784 -> api/grammar.py:119-124
/// `engine_key`): compact, ASCII, no literal space. Thinking off appends
/// "think": false to a grammar dict (service.py:57-64).
fn grammar_key(request: &Value, cfg: &WireConfig, thinking: bool) -> String {
    let mut spec = grammar_spec(request, cfg);
    // service.py:57-64: thinking off and the grammar system on, a dict spec gets
    // dict(spec, think=False). Qwen4: thinks_in_blocks=false
    // (models/__init__.py:40) and grammar_bans_thinking=true (qwen.py:30), so a
    // reply without a grammar spec gets no grammar key at all.
    if !thinking && cfg.grammar {
        if let Some(s) = spec.as_mut() {
            s.as_object_mut()
                .expect("grammar spec is an object")
                .insert("think".into(), Value::Bool(false));
        }
    }
    match spec {
        None => String::new(),
        Some(v) => format!(" grammar={}", py_json_ascii(&v).replace(' ', "\\u0020")),
    }
}

/// `grammar_spec` (serve/api/grammar.py:54-79): the request's grammar value, or
/// None. `enabled` is the server's grammar flag. The tools are the request's as
/// received: the server's normalization (frontend.py:722-723) unwraps
/// {"type":"function"} tools and `_as_function` rewraps them (grammar.py:38-51),
/// so the calls come out the same.
fn grammar_spec(request: &Value, cfg: &WireConfig) -> Option<Value> {
    let response_format = request.get("response_format").filter(|v| v.is_object());
    let mut answer: Option<Value> = None;
    let kind = response_format.and_then(|rf| rf.get("type")).and_then(|t| t.as_str());
    if kind == Some("json_schema") {
        // grammar.py:62: `response_format.get("json_schema") or {}` — a falsy
        // value is the empty spec; a truthy non-object is malformed (the server
        // checks the shape earlier, handler_chat.py:36).
        let spec = response_format
            .and_then(|rf| rf.get("json_schema"))
            .filter(|v| truthy(Some(v)) && v.is_object());
        let fallback = Value::Object(serde_json::Map::new());
        let spec = spec.unwrap_or(&fallback);
        let strict = spec.get("strict") == Some(&Value::Bool(true));
        if cfg.grammar || strict {
            let schema = spec.get("schema").unwrap_or_else(|| panic!("response_format.json_schema: missing schema"));
            answer = Some(json!({"kind": "json_schema", "schema": schema.clone()}));
        }
    } else if kind == Some("json_object") && cfg.grammar {
        answer = Some(json!({"kind": "json_object"}));
    }
    // grammar.py:67-68: no tools offered -> the answer alone. tool_choice "none"
    // offers no tools (handler_chat.py:35, tool_calls.py:188-190).
    let (kind_tc, forced_name) = tool_choice_of(request.get("tool_choice"));
    let tools: Option<&Vec<Value>> = match kind_tc {
        "none" => None,
        _ => request.get("tools").and_then(|t| t.as_array()).filter(|a| !a.is_empty()),
    };
    let Some(tools) = tools else { return answer };
    // grammar.py:70-72: a JSON format under tool_choice auto holds the answer;
    // with the grammar flag off, only strict tools keep a grammar.
    let use_answer = answer.is_some() && kind_tc == "auto";
    if !use_answer && !cfg.grammar && !strict_tools(request.get("tools").unwrap_or(&Value::Null)) {
        return None;
    }
    let calls: Vec<Value> = tools.iter().map(as_function).collect();
    if use_answer {
        // grammar.py:74-75: dict(answer, tools=calls) - the tools key is appended.
        let mut a = answer.take().expect("use_answer needs an answer");
        a.as_object_mut().expect("answer is an object").insert("tools".into(), Value::Array(calls));
        return Some(a);
    }
    // grammar.py:76-78: the request's tool_choice as received, "auto" when
    // absent; a namespaced named choice is the bare function object.
    let tc = match request.get("tool_choice").filter(|v| !v.is_null()) {
        None => Value::String("auto".into()),
        Some(v) if kind_tc == "named" && v.is_object() && truthy(v.get("namespace")) => {
            // tool_choice_of returns the name for a named choice or panics.
            json!({"type": "function", "function": {"name": forced_name.expect("named choice has a name")}})
        }
        Some(v) => v.clone(),
    };
    Some(json!({"kind": "tools", "tools": calls, "tool_choice": tc}))
}

/// `tool_choice_of` (serve/tool_calls.py:161-185): a client's tool_choice in any
/// API's shape -> ("auto" | "none" | "required" | "named", the forced name). An
/// unknown value is a 400.
fn tool_choice_of(v: Option<&Value>) -> (&'static str, Option<String>) {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return ("auto", None);
    };
    if let Some(s) = v.as_str() {
        match s {
            "auto" => return ("auto", None),
            "none" => return ("none", None),
            "required" => return ("required", None),
            _ => {}
        }
    }
    if let Some(obj) = v.as_object() {
        let kind = obj.get("type").and_then(|t| t.as_str());
        if kind == Some("auto") {
            return ("auto", None);
        }
        if kind == Some("none") {
            return ("none", None);
        }
        if matches!(kind, Some("any") | Some("required")) {
            return ("required", None);
        }
        if matches!(kind, Some("function") | Some("tool") | Some("custom")) {
            let name = obj
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .or_else(|| obj.get("name").and_then(|n| n.as_str()))
                .filter(|n| !n.is_empty());
            if let Some(name) = name {
                let full = match obj.get("namespace").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) {
                    Some(space) => format!("{space}.{name}"),
                    None => name.to_string(),
                };
                return ("named", Some(full));
            }
            panic!("tool_choice: a named choice needs the tool's name");
        }
    }
    panic!("tool_choice: unsupported value");
}

/// `_as_function` (serve/api/grammar.py:38-51): a tool in the OpenAI
/// function-object shape, opening non-strict parameters without mutating the
/// tool. Key order kept: `parameters` replaces in place, appended when absent.
fn as_function(tool: &Value) -> Value {
    let wrapped = tool.get("type").and_then(|t| t.as_str()) == Some("function")
        && tool.get("function").is_some_and(Value::is_object);
    let src = if wrapped {
        tool.get("function").expect("wrapped tool has a function object")
    } else {
        tool
    };
    // grammar.py:43: `if not fn.get("strict")` - any falsy strict is normalised.
    if truthy(src.get("strict")) {
        return if wrapped {
            tool.clone()
        } else {
            json!({"type": "function", "function": src})
        };
    }
    let mut fn_obj = src
        .as_object()
        .unwrap_or_else(|| panic!("tool: expected an object, not {src}"))
        .clone();
    match fn_obj.get("parameters") {
        // grammar.py:44-47: no parameters -> {"additionalProperties": true}.
        None => {
            fn_obj.insert("parameters".into(), json!({"additionalProperties": true}));
        }
        // grammar.py:48-50: a parameters dict without additionalProperties gets it.
        Some(p) if p.is_object() && p.get("additionalProperties").is_none() => {
            let mut p = p.as_object().expect("parameters is an object").clone();
            p.insert("additionalProperties".into(), Value::Bool(true));
            fn_obj.insert("parameters".into(), Value::Object(p));
        }
        _ => {}
    }
    if wrapped {
        let mut t = tool.as_object().expect("tool is an object").clone();
        t.insert("function".into(), Value::Object(fn_obj));
        Value::Object(t)
    } else {
        json!({"type": "function", "function": Value::Object(fn_obj)})
    }
}

/// `_strict` (serve/api/grammar.py:21-35): True when a tool list (any API shape)
/// or a schema spec has strict: true.
fn strict_tools(v: &Value) -> bool {
    match v {
        Value::Object(map) => {
            if map.get("strict") == Some(&Value::Bool(true)) {
                return true;
            }
            if let Some(f) = map.get("function") {
                if strict_tools(f) {
                    return true;
                }
            }
            match map.get("tools") {
                Some(t) if !t.is_null() => strict_tools(t),
                _ => false,
            }
        }
        Value::Array(arr) => arr.iter().any(strict_tools),
        _ => false,
    }
}

/// json.dumps(spec, ensure_ascii=True, allow_nan=False, separators=(",",":"))
/// (api/grammar.py:119-124): compact, ASCII-only — every non-ASCII char as
/// \\uXXXX (UTF-16 units, surrogate pairs for the rest) — Python's string
/// escapes. Key order is the Value's (preserve_order).
fn py_json_ascii(v: &Value) -> String {
    let mut s = String::new();
    write_py_json(v, &mut s);
    s
}

fn write_py_json(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else {
                let f = n.as_f64().expect("finite number");
                if f.is_nan() || f.is_infinite() {
                    panic!("allow_nan=False: {f}");
                }
                out.push_str(&py_float_repr(f));
            }
        }
        Value::String(s) => write_py_str(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_py_json(x, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_py_str(k, out);
                out.push(':');
                write_py_json(x, out);
            }
            out.push('}');
        }
    }
}

fn write_py_str(s: &str, out: &mut String) {
    out.push('"');
    let mut buf = [0u16; 2];
    for c in s.chars() {
        let u = c as u32;
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _c if u < 0x20 => out.push_str(&format!("\\u{u:04x}")),
            c if u < 0x80 => out.push(c), // 0x20..=0x7f: ensure_ascii leaves these
            _ => {
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// The request's value for a sampling field when present and not null, else
/// the model default (with_defaults, service_core.py:471-481).
fn field(request: &Value, key: &str, default: Option<Value>) -> Value {
    match request.get(key) {
        Some(v) if !v.is_null() => v.clone(),
        _ => default.unwrap_or(Value::Null),
    }
}

/// `_number` (serve/engine/process.py:110-112): int/float, not bool, finite.
fn number(v: &Value) -> Option<f64> {
    if v.is_boolean() || v.is_null() {
        return None;
    }
    let f = v
        .as_i64()
        .map(|n| n as f64)
        .or_else(|| v.as_u64().map(|n| n as f64))
        .or_else(|| v.as_f64())?;
    f.is_finite().then_some(f)
}

/// Python truthiness of a JSON value (None/False/0/""/[]/{} are falsy).
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// An exact integer from a JSON value (not a bool).
fn int_of(v: &Value) -> Option<i64> {
    if v.is_boolean() {
        return None;
    }
    v.as_i64().or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
}

/// A sampling field sent as an integer: present, _number, and integral
/// (top_k, seed).
fn int_field(v: &Value) -> Option<String> {
    number(v)
        .filter(|f| *f == f.trunc())
        .and_then(|_| py_int_repr(v))
}

/// Python's repr of a float: the shortest round-trip spelling, with ".0" on
/// an integral value (1.0 -> "1.0"). Values outside Python's fixed-point
/// window (|x| >= 1e16 or tiny) would need its exponent form; sampling values
/// never get there (see the report).
fn py_float_repr(f: f64) -> String {
    let mut s = format!("{f}");
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        s.push_str(".0");
    }
    s
}

/// `int(v)` of a JSON number, as the GENT line sends it (top_k, seed,
/// penalty_last_n, think_close).
fn py_int_repr(v: &Value) -> Option<String> {
    if let Some(i) = int_of(v) {
        return Some(i.to_string());
    }
    v.as_f64().map(|f| f.trunc() as i64).map(|i| i.to_string())
}

/// `valid_think_close` (serve/util/text.py:14-17): integral, -1..2^31-1.
fn valid_think_close(v: &Value) -> bool {
    number(v).is_some_and(|f| (-1.0..=THINK_CLOSE_MAX as f64).contains(&f) && f == f.trunc())
}

/// `valid_think_close_seq` (serve/util/text.py:20-22): 1-4 comma-separated
/// decimal groups of at most 10 digits, each int <= 2^31-1; sent as written.
fn valid_think_close_seq(v: &Value) -> bool {
    let Some(s) = v.as_str() else { return false };
    let mut groups = 0usize;
    let mut total = 0usize;
    for (i, part) in s.split(',').enumerate() {
        if i > 3 {
            return false;
        }
        if part.is_empty() || part.len() > 10 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        total += part.len();
        groups += 1;
        if part.parse::<i64>().map(|n| n > THINK_CLOSE_MAX).unwrap_or(true) {
            return false;
        }
    }
    groups >= 1 && total + groups - 1 == s.len()
}

fn json_f64(v: f64) -> Value {
    Value::from(v)
}

fn json_i64(v: i64) -> Value {
    Value::from(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    // grammar.py:61-64 + service.py:57-64: a json_schema answer with thinking
    // off gets "think": false appended; engine_key (grammar.py:119-124) sends it
    // compact and ASCII.
    #[test]
    fn json_schema_answer_gets_think_false() {
        let req = json!({
            "messages": [],
            "response_format": {"type": "json_schema", "json_schema": {"schema": {"type": "object"}}}
        });
        let spec = grammar_spec(&req, &ORACLE_SERVER).unwrap();
        assert_eq!(spec, json!({"kind": "json_schema", "schema": {"type": "object"}}));
        assert_eq!(
            grammar_key(&req, &ORACLE_SERVER, false),
            " grammar={\"kind\":\"json_schema\",\"schema\":{\"type\":\"object\"},\"think\":false}"
        );
        // Thinking on: no think key (service.py:58: `if not thinking ...`).
        assert_eq!(
            grammar_key(&req, &ORACLE_SERVER, true),
            " grammar={\"kind\":\"json_schema\",\"schema\":{\"type\":\"object\"}}"
        );
    }

    // A request without grammar and without tools gets no grammar key: the title
    // request's BGEN line carries none (service.py:58-59, Qwen4 spec is None).
    #[test]
    fn no_grammar_no_key() {
        let req = json!({"messages": [{"role": "user", "content": "hi"}]});
        assert_eq!(grammar_key(&req, &ORACLE_SERVER, false), "");
        assert_eq!(grammar_key(&req, &ORACLE_SERVER, true), "");
    }

    // grammar.py:38-51: a non-strict tool's parameters open with
    // additionalProperties: true, in place; a strict tool is kept as-is.
    #[test]
    fn as_function_opens_parameters() {
        let tool = json!({"type": "function", "function": {
            "name": "x", "parameters": {"type": "object", "properties": {}}}});
        assert_eq!(
            as_function(&tool),
            json!({"type": "function", "function": {"name": "x", "parameters": {
                "type": "object", "properties": {}, "additionalProperties": true}}})
        );
        // Key order: parameters stays where it was ({**fn, "parameters": ...}).
        let got = serde_json::to_string(&as_function(&tool)).unwrap();
        assert!(got.contains("\"name\":\"x\",\"parameters\":"), "{got}");
        // No parameters at all: a fresh {"additionalProperties": true}.
        let bare = json!({"type": "function", "function": {"name": "y"}});
        assert_eq!(
            as_function(&bare),
            json!({"type": "function", "function": {"name": "y", "parameters": {"additionalProperties": true}}})
        );
        // strict: true (grammar.py:43): kept as-is.
        let strict = json!({"type": "function", "function": {"name": "z", "strict": true}});
        assert_eq!(as_function(&strict), strict);
    }

    // grammar.py:54-79: tools with an answer under tool_choice auto hold
    // dict(answer, tools=calls); without one, the tools grammar alone.
    #[test]
    fn tools_with_answer() {
        let req = json!({
            "messages": [],
            "tools": [{"type": "function", "function": {"name": "x"}}],
            "response_format": {"type": "json_object"}
        });
        let spec = grammar_spec(&req, &ORACLE_SERVER).unwrap();
        // dict(answer, tools=calls) (grammar.py:75): the tools key is appended to
        // the answer; no tool_choice key in this shape.
        assert_eq!(
            serde_json::to_string(&spec).unwrap(),
            "{\"kind\":\"json_object\",\"tools\":[{\"type\":\"function\",\"function\":{\"name\":\"x\",\"parameters\":{\"additionalProperties\":true}}}]}"
        );
        // Without the answer, the tools grammar alone: tool_choice "auto" when
        // the request names none (grammar.py:76).
        let req = json!({"messages": [],
                         "tools": [{"type": "function", "function": {"name": "x"}}]});
        assert_eq!(
            serde_json::to_string(&grammar_spec(&req, &ORACLE_SERVER).unwrap()).unwrap(),
            "{\"kind\":\"tools\",\"tools\":[{\"type\":\"function\",\"function\":{\"name\":\"x\",\"parameters\":{\"additionalProperties\":true}}}],\"tool_choice\":\"auto\"}"
        );
    }

    // frontend.py:116-117 EFFORT + service_prompt.py:133-153: the levels.
    #[test]
    fn thinking_levels() {
        let cfg = ORACLE_SERVER;
        let req = |eff: &str| json!({"reasoning_effort": eff});
        assert!(thinking_on(&req("high"), &cfg));
        assert!(thinking_on(&req("medium"), &cfg));
        assert!(thinking_on(&req("xhigh"), &cfg));
        assert!(!thinking_on(&req("none"), &cfg));
        assert!(!thinking_on(&req("off"), &cfg));
        assert!(!thinking_on(&req("minimal"), &cfg)); // minimal_effort=false, models/__init__.py:42
        assert!(thinking_on(&json!({"enable_thinking": true}), &cfg));
        assert!(!thinking_on(&json!({"enable_thinking": false}), &cfg));
        // No field: the server's default effort (medium) keeps thinking on.
        assert!(thinking_on(&json!({}), &cfg));
    }

    /// Only low and high, from whichever field names the effort, and only when the reply may think.
    #[test]
    fn early_close_efforts() {
        let of = |v: Value| early_close_effort(&v, &ORACLE_SERVER);
        assert_eq!(of(json!({"reasoning_effort": "low"})), Some("low"));
        assert_eq!(of(json!({"reasoning": {"effort": " High "}})), Some("high"));
        assert_eq!(of(json!({"reasoning_effort": "low", "chat_template_kwargs": {"reasoning_effort": "xhigh"}})), None);
        for other in ["xhigh", "medium", "max", "none", "minimal"] {
            assert_eq!(of(json!({"reasoning_effort": other})), None, "{other}");
        }
        assert_eq!(of(json!({"reasoning_effort": "low", "enable_thinking": false})), None);
        assert_eq!(of(json!({})), None, "the server's default is medium");
    }

    // skip_thought (dsh-rs's own field): exactly true turns thinking off
    // before any other field is read, so the reply is plain text from its
    // first token and early_close_effort gives None by itself. Every other
    // value is ignored.
    #[test]
    fn skip_thought() {
        let cfg = ORACLE_SERVER;
        for eff in ["low", "high"] {
            let req = json!({"reasoning_effort": eff, "skip_thought": true});
            assert!(!thinking_on(&req, &cfg), "{eff}");
            assert_eq!(early_close_effort(&req, &cfg), None, "{eff}");
        }
        // Not exactly true: today's behaviour.
        assert!(thinking_on(&json!({"reasoning_effort": "low", "skip_thought": false}), &cfg));
        assert!(thinking_on(&json!({"reasoning_effort": "high", "skip_thought": "true"}), &cfg));
    }

    // service_core.py:448-469: the budget fields and the server default.
    #[test]
    fn budget_fields() {
        let cfg = ORACLE_SERVER; // reasoning_budget_tokens: Some(16384)
        assert_eq!(budget_of(&json!({}), &cfg), Some(16384));
        assert_eq!(budget_of(&json!({"reasoning_budget_tokens": 500}), &cfg), Some(500));
        assert_eq!(budget_of(&json!({"reasoning_budget_tokens": 0}), &cfg), None);
        assert_eq!(budget_of(&json!({"thinking": {"budget_tokens": 300}}), &cfg), Some(300));
        assert_eq!(budget_of(&json!({}), &RECORDED_SERVER), None);
    }

    // service.py:221-226 + process_batch.py:313-320: the first BGEN's left.
    #[test]
    fn bgen_left_and_keys() {
        // max_tokens under the budget stands (oracle-1 #3: BGEN 0 80).
        let req = json!({"messages": [], "max_tokens": 80, "reasoning_effort": "none"});
        let line = String::from_utf8(bgen_cmd(&req, &ORACLE_SERVER, 3)).unwrap();
        assert!(line.starts_with("BGEN 0 80 "), "{line}");
        assert!(line.ends_with(" clip=1 #3"), "{line}");
        // max_tokens over the budget with thinking on: the budget caps (oracle-1 #16).
        let req = json!({"messages": [], "max_tokens": 23552, "reasoning_effort": "high"});
        assert!(String::from_utf8(bgen_cmd(&req, &ORACLE_SERVER, 12)).unwrap().starts_with("BGEN 0 16384 "));
        // Thinking off: no budget, max_new stands.
        let req = json!({"messages": [], "max_tokens": 500, "reasoning_effort": "off"});
        assert!(String::from_utf8(bgen_cmd(&req, &ORACLE_SERVER, 1)).unwrap().starts_with("BGEN 0 500 "));
    }

    // process_slots.py:282: PROMPT {nbytes}{header_words}\n{body} - no keys.
    #[test]
    fn prompt_line_has_no_keys() {
        let req = json!({"messages": [{"role": "user", "content": "hola"}]});
        let cmd = String::from_utf8(prompt_cmd(&req, &ORACLE_SERVER, &[])).unwrap();
        let (line, body) = cmd.split_once('\n').unwrap();
        assert!(line.starts_with("PROMPT "), "{line}");
        assert!(!line.contains("temperature"), "{line}");
        let nbytes: usize = line["PROMPT ".len()..].split_whitespace().next().unwrap().parse().unwrap();
        assert_eq!(nbytes, body.len());
    }

    // grammar.py:119-124: compact, ASCII, no literal space.
    #[test]
    fn engine_key_ascii_no_spaces() {
        assert_eq!(py_json_ascii(&json!({"kind": "json_object"})), "{\"kind\":\"json_object\"}");
        let v = json!({"s": "a\u{2019}b c\td\u{1f600}"});
        // Non-ASCII as \uXXXX (UTF-16 units: the emoji is a surrogate pair),
        // tab escaped, space literal here: the \u0020 spelling is grammar_key's
        // replace (grammar.py:124).
        assert_eq!(py_json_ascii(&v), "{\"s\":\"a\\u2019b c\\td\\ud83d\\ude00\"}");
        let key = format!(" grammar={}", py_json_ascii(&v).replace(' ', "\\u0020"));
        assert!(!key[" grammar=".len()..].contains(' '), "{key}");
    }

    // --word-bias: Basalt's logit_bias rules (core/logit_bias.hpp) as the
    // check_word_bias the server runs at startup. The checked list (the 18
    // forms of tools/word-bias.example) parses to its pairs, ids and values as
    // written.
    #[test]
    fn word_bias_parses_the_checked_list() {
        let list = "50821:-4,32645:-4,3404:-4,77264:-4,85152:-4,84485:-4,13784:-4,13428:-4,3850:-4,1921:-4,20734:-4,10380:-4,6970:-4,37781:-4,73071:-4,62586:-4,88842:-4,37201:-4";
        let pairs = check_word_bias(list, 248320).expect("a valid list");
        assert_eq!(pairs.len(), 18);
        assert_eq!(pairs[0], (50821u32, "-4".to_string()));
        assert_eq!(pairs[17], (37201u32, "-4".to_string()));
        // A value outside the -4 set is kept as written, and 0 and -100 parse.
        let pairs = check_word_bias("1:0,2:-100,3:2.5e1", 100).unwrap();
        assert_eq!(pairs[0].1, "0");
        assert_eq!(pairs[1].1, "-100");
        assert_eq!(pairs[2].1, "2.5e1");
    }

    // One failure per rule of Basalt's parser, each with its text.
    #[test]
    fn word_bias_rejects_bad_lists() {
        assert_eq!(check_word_bias("", 100), Err("empty logit_bias or invalid vocabulary".into()));
        assert_eq!(check_word_bias("1:-4", 0), Err("empty logit_bias or invalid vocabulary".into()));
        assert_eq!(check_word_bias("abc:-4", 100), Err("invalid logit_bias token id".into()));
        assert_eq!(check_word_bias("50821-4", 100), Err("logit_bias id outside the vocabulary, repeated, or missing ':'".into()));
        assert_eq!(check_word_bias("999999:-4", 100), Err("logit_bias id outside the vocabulary, repeated, or missing ':'".into()));
        assert_eq!(check_word_bias("5:-4,5:-2", 100), Err("logit_bias id outside the vocabulary, repeated, or missing ':'".into()));
        assert_eq!(check_word_bias("5:-101", 100), Err("invalid logit_bias value (expected -100..100)".into()));
        assert_eq!(check_word_bias("5:101", 100), Err("invalid logit_bias value (expected -100..100)".into()));
        assert_eq!(check_word_bias("5:x", 100), Err("invalid logit_bias value (expected -100..100)".into()));
        assert_eq!(check_word_bias("5:-4 ", 100), Err("invalid logit_bias value (expected -100..100)".into()));
        // -100 on every entry of a two-entry vocabulary bans the whole vocabulary.
        assert_eq!(check_word_bias("0:-100,1:-100", 2), Err("logit_bias bans the entire vocabulary".into()));
        // One -100 among others is a ban of that token only, not the vocabulary.
        assert!(check_word_bias("0:-100,1:-4", 2).is_ok());
        // The bounds -100 and 100 themselves are values, not errors.
        assert!(check_word_bias("0:-100,1:100", 3).is_ok());
    }

    // --word-bias on the request line: a thinking request's BGEN carries the
    // logit_bias key, an effort-off request's does not, and with the option off
    // the line is the one built before — removing the bias key from the
    // with-bias line leaves it byte for byte equal to the plain one.
    #[test]
    fn bgen_word_bias_thinking_only() {
        let list = "50821:-4,32645:-4";
        let mut cfg = ORACLE_SERVER.clone();
        cfg.word_bias = Some(list.to_string());
        let thinking = json!({"messages": [{"role": "user", "content": "hi"}]});
        let effort_off = json!({"messages": [{"role": "user", "content": "hi"}], "reasoning_effort": "off"});
        let with = String::from_utf8(bgen_cmd(&thinking, &cfg, 3)).unwrap();
        let off = String::from_utf8(bgen_cmd(&effort_off, &cfg, 3)).unwrap();
        assert!(with.contains(&format!(" logit_bias={list}")), "{with}");
        assert!(!off.contains("logit_bias"), "{off}");
        // With the option off the line carries no bias, and the bias is the only
        // difference the option makes.
        let plain = String::from_utf8(bgen_cmd(&thinking, &ORACLE_SERVER, 3)).unwrap();
        assert!(!plain.contains("logit_bias"), "{plain}");
        assert_eq!(with.replace(&format!(" logit_bias={list}"), ""), plain);
    }

    // The same on the solo GENT line (the path engine-wire's gent builds).
    #[test]
    fn gent_word_bias_thinking_only() {
        let list = "50821:-4";
        let mut cfg = ORACLE_SERVER.clone();
        cfg.word_bias = Some(list.to_string());
        let thinking = json!({"messages": [{"role": "user", "content": "hi"}]});
        let with = String::from_utf8(gent(&thinking, &cfg)).unwrap();
        let plain = String::from_utf8(gent(&thinking, &ORACLE_SERVER)).unwrap();
        assert!(with.contains(&format!(" logit_bias={list}")), "{with}");
        assert!(!plain.contains("logit_bias"), "{plain}");
        let (with_line, with_body) = with.split_once('\n').unwrap();
        let (plain_line, plain_body) = plain.split_once('\n').unwrap();
        assert_eq!(with_body, plain_body);
        assert_eq!(with_line.replace(&format!(" logit_bias={list}"), ""), plain_line);
    }
}
