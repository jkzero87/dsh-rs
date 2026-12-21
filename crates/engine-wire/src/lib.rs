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
//! Scope: the text path (the engine printed `INFO text_prompt=1`) of a chat
//! request. `gent` panics when the request body does not render (image parts,
//! bad tool schemas, ...): the recorded requests all render, and the signature
//! has no `Result`.

use serde_json::Value;

mod sse;
pub use sse::ChatStream;

/// What comes from the server flags and the model, not from the request.
///
/// The sampling fields are the model file's defaults
/// (`sampling_defaults_from_config`, serve/config.py:630-650: temperature,
/// top_p, top_k, min_p, the penalties, penalty_last_n, seed); a request field
/// that is present and not null wins over its default (service_core.py:471-481
/// `with_defaults`).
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
    let segments = engine_prompt::render(request)
        .unwrap_or_else(|e| panic!("engine-wire: request does not render: {e}"));

    // Body and spans: the segments joined, the plain spans and the cuts of the
    // model's render_spans (serve/models/qwen4.py:54-63). Empty segments are
    // skipped everywhere; cuts drop the last segment's end (cuts[:-1]).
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

    let keys = sampling_keys(request, cfg);

    let mut out: Vec<u8> = Vec::with_capacity(body.len() + keys.len() + 128);
    out.extend_from_slice(b"GENT ");
    out.extend_from_slice(max_new.to_string().as_bytes());
    out.extend_from_slice(keys.as_bytes());
    if clip_text {
        out.extend_from_slice(b" clip=1");
    }
    out.push(b' ');
    out.extend_from_slice(body.len().to_string().as_bytes());
    // header_words (serve/prompt.py:97-100): each word carries its leading
    // space; a word is left out when its list is empty.
    if !plain.is_empty() {
        out.extend_from_slice(b" plain=");
        for (i, (a, b)) in plain.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(a.to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(b.to_string().as_bytes());
        }
    }
    if !cuts.is_empty() {
        out.extend_from_slice(b" cut=");
        for (i, c) in cuts.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(c.to_string().as_bytes());
        }
    }
    out.push(b'\n');
    out.extend_from_slice(&body);
    out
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
