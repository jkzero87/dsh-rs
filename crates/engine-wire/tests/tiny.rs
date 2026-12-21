//! engine-wire tiny tests: the rules in scratch/e4/notes-e4a.md that the 63
//! recordings never exercise. Every expected value comes from the Basalt 0.9.0
//! code named in the comment.

use engine_wire::{gent, WireConfig, RECORDED_SERVER};
use serde_json::{json, Value};

fn base() -> Value {
    json!({"messages": [{"role": "user", "content": "hi"}]})
}

/// The GENT line of `gent`: everything before the first newline.
fn header(request: Value, cfg: &WireConfig) -> String {
    let out = gent(&request, cfg);
    let nl = out.iter().position(|b| *b == b'\n').expect("GENT line has a newline");
    String::from_utf8(out[..nl].to_vec()).expect("GENT line is UTF-8")
}

/// max_new when the request leaves it out: ctx - CTX_SLACK, and text.clip.
#[test]
fn unset_max_tokens_uses_context_minus_slack() {
    // service_prompt.py:250-255: unset -> max_new = ctx - CTX_SLACK;
    // prompt.py:12: CTX_SLACK = 8; 131072 - 8 = 131064.
    // service_prompt.py:257: clip = unset or fit_max_tokens.
    let h = header(base(), &RECORDED_SERVER);
    assert!(h.starts_with("GENT 131064 "), "got {h}");
    assert!(h.contains(" clip=1"), "got {h}");
}

/// A zero or -1 max_completion_tokens is falsy: the request is unset.
#[test]
fn zero_max_completion_tokens_is_unset() {
    // handler_body.py:31-34: `if not picked and v: picked = v` — 0 is falsy.
    let mut req = base();
    req["max_completion_tokens"] = json!(0);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.starts_with("GENT 131064 "), "got {h}");
}

/// max_tokens is the fallback; max_completion_tokens wins when both are set.
#[test]
fn max_tokens_fallback_and_precedence() {
    // handler_body.py:28-38: keys checked in order, `if not picked and v`:
    // the first truthy int wins. A truthy -1 in max_completion_tokens picks
    // -1 and blocks max_tokens; service_prompt.py:250-255 then treats <= 0
    // as unset (the docstring at handler_body.py:27: "None/0/-1 = rest of
    // context").
    let mut req = base();
    req["max_completion_tokens"] = json!(-1);
    req["max_tokens"] = json!(500);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.starts_with("GENT 131064 "), "got {h}");

    // max_tokens alone is the fallback.
    let mut req = base();
    req["max_tokens"] = json!(500);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.starts_with("GENT 500 "), "got {h}");

    // max_completion_tokens wins when both are set.
    let mut req = base();
    req["max_completion_tokens"] = json!(7);
    req["max_tokens"] = json!(500);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.starts_with("GENT 7 "), "got {h}");
}

/// clip=1 comes from the text only when max_new is unset or --fit-max-tokens.
#[test]
fn clip_only_when_unset_or_fit_max_tokens() {
    // service_prompt.py:257: clip = unset or self.fit_max_tokens;
    // process_solo.py:61: " clip=1" iff text.clip.
    let cfg = WireConfig {
        fit_max_tokens: false,
        ..RECORDED_SERVER
    };
    let mut req = base();
    req["max_completion_tokens"] = json!(1000);
    let h = header(req, &cfg);
    assert!(!h.contains(" clip=1"), "got {h}");
}

/// The text path sends max_new as it stands: no room clamp.
#[test]
fn max_new_is_not_clamped_on_the_text_path() {
    // process_solo.py:49-51: text.resolve() runs only for engines without a
    // text prompt; process_solo.py:62 sends int(max_new) straight through.
    let mut req = base();
    req["max_completion_tokens"] = json!(100000);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.starts_with("GENT 100000 "), "got {h}");
}

/// A greedy request: temperature 0 is not sent and drops the default penalties.
#[test]
fn greedy_request_drops_temperature_and_default_penalties() {
    // process.py:712-714: temperature sent only when _number and > 0.0.
    // service_core.py:32 GREEDY_DROPS + service_core.py:476-480: a request
    // temperature of 0 drops the default presence/frequency/repetition
    // penalties and penalty_last_n.
    let cfg = WireConfig {
        repetition_penalty: Some(1.2),
        frequency_penalty: Some(0.3),
        presence_penalty: Some(0.1),
        penalty_last_n: Some(64),
        ..RECORDED_SERVER
    };
    let mut req = base();
    req["temperature"] = json!(0);
    let h = header(req, &cfg);
    assert!(!h.contains(" temperature="), "got {h}");
    assert!(!h.contains(" penalty_repeat="), "got {h}");
    assert!(!h.contains(" penalty_freq="), "got {h}");
    assert!(!h.contains(" penalty_present="), "got {h}");

    // Without a request temperature the same defaults are sent.
    let h = header(base(), &cfg);
    assert!(h.contains(" temperature=1.0"), "got {h}");
    assert!(h.contains(" penalty_repeat=1.2"), "got {h}");
    assert!(h.contains(" penalty_freq=0.3"), "got {h}");
    assert!(h.contains(" penalty_present=0.1"), "got {h}");
    assert!(h.contains(" penalty_last_n=64"), "got {h}");
}

/// Request fields win over the model defaults; a null field falls back.
#[test]
fn request_values_win_over_defaults_and_null_falls_back() {
    // service_core.py:471-481 with_defaults: {**defaults, **{k: v for req if v is not None}}.
    let mut req = base();
    req["top_p"] = json!(0.5);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" top_p=0.5 "), "got {h}");
    assert!(!h.contains(" top_p=0.95"), "got {h}");

    let mut req = base();
    req["temperature"] = Value::Null;
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" temperature=1.0"), "got {h}");
}

/// top_k is sent only when integral, and then as an int.
#[test]
fn top_k_sent_only_as_an_integer() {
    // process.py:717-719: top_k when _number and tk == int(tk); int(tk) sent.
    let mut req = base();
    req["top_k"] = json!(20.5);
    let h = header(req, &RECORDED_SERVER);
    assert!(!h.contains(" top_k="), "got {h}");

    let mut req = base();
    req["top_k"] = json!(20.0);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" top_k=20 "), "got {h}");
}

/// min_p is sent whenever it is a number.
#[test]
fn min_p_sent_when_set() {
    // process.py:721-723: min_p when _number.
    let mut req = base();
    req["min_p"] = json!(0.05);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" min_p=0.05"), "got {h}");
}

/// The penalties, their off conditions, and their window.
#[test]
fn penalties_and_their_window() {
    // process.py:724-741: penalty_repeat when != 1.0, penalty_freq/penalty_present
    // when != 0.0; penalty_last_n = int(pln) or PENALTY_LAST_N_DEFAULT = 64
    // (process.py:107) whenever any penalty is on.
    let mut req = base();
    req["repetition_penalty"] = json!(1.1);
    req["frequency_penalty"] = json!(0.2);
    req["presence_penalty"] = json!(-0.3);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" penalty_repeat=1.1"), "got {h}");
    assert!(h.contains(" penalty_freq=0.2"), "got {h}");
    assert!(h.contains(" penalty_present=-0.3"), "got {h}");
    assert!(h.contains(" penalty_last_n=64"), "got {h}");

    let mut req = base();
    req["repetition_penalty"] = json!(1.1);
    req["penalty_last_n"] = json!(128);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" penalty_last_n=128"), "got {h}");

    // A repetition_penalty of 1.0 is off: nothing penalty-related is sent.
    let mut req = base();
    req["repetition_penalty"] = json!(1.0);
    let h = header(req, &RECORDED_SERVER);
    assert!(!h.contains(" penalty_repeat="), "got {h}");
    assert!(!h.contains(" penalty_last_n="), "got {h}");
}

/// The thinking keys and think_close_seq.
#[test]
fn think_keys_and_think_close_seq() {
    // process.py:743-751: think_temp+think_close when _number(tt),
    // valid_think_close(tc), tt >= 0.0 and tc >= 0; util/text.py:14-17:
    // tc integral in -1..2^31-1. think_close_seq (process.py:747-749,
    // util/text.py:20-22): 1-4 comma groups of <= 10 digits, each <= 2^31-1.
    let mut req = base();
    req["thinking_temperature"] = json!(0.5);
    req["think_close"] = json!(7);
    req["think_close_seq"] = json!("1,2");
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" think_temp=0.5 think_close=7 think_close_seq=1,2"), "got {h}");

    // think_close = -1: valid_think_close, but tc >= 0 fails: the pair is out.
    let mut req = base();
    req["thinking_temperature"] = json!(0.5);
    req["think_close"] = json!(-1);
    let h = header(req, &RECORDED_SERVER);
    assert!(!h.contains(" think_temp="), "got {h}");

    // think_close above 2^31-1: not valid_think_close.
    let mut req = base();
    req["thinking_temperature"] = json!(0.5);
    req["think_close"] = json!(2147483648i64);
    let h = header(req, &RECORDED_SERVER);
    assert!(!h.contains(" think_temp="), "got {h}");

    // Five groups: the seq is left out, the pair still goes.
    let mut req = base();
    req["thinking_temperature"] = json!(0.5);
    req["think_close"] = json!(7);
    req["think_close_seq"] = json!("1,2,3,4,5");
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" think_temp=0.5 think_close=7"), "got {h}");
    assert!(!h.contains(" think_close_seq="), "got {h}");

    // Zeroes are numbers: think_temp=0.0 and think_close=0 are sent.
    let mut req = base();
    req["thinking_temperature"] = json!(0);
    req["think_close"] = json!(0);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" think_temp=0.0 think_close=0"), "got {h}");
}

/// seed is sent only when integral.
#[test]
fn seed_sent_only_when_integral() {
    // process.py:752-754: seed when _number and seed == int(seed).
    let mut req = base();
    req["seed"] = json!(42);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" seed=42"), "got {h}");

    let mut req = base();
    req["seed"] = json!(1.5);
    let h = header(req, &RECORDED_SERVER);
    assert!(!h.contains(" seed="), "got {h}");
}

/// tfs/typical in (0,1), top_a > 0.
#[test]
fn tfs_typical_top_a_ranges() {
    // process.py:755-764: tfs and typ when 0 < v < 1; top_a when > 0.
    let mut req = base();
    req["tfs"] = json!(0.9);
    req["typical"] = json!(0.8);
    req["top_a"] = json!(0.05);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" tfs=0.9"), "got {h}");
    assert!(h.contains(" typ=0.8"), "got {h}");
    assert!(h.contains(" top_a=0.05"), "got {h}");

    let mut req = base();
    req["tfs"] = json!(1.0);
    req["typical"] = json!(0.0);
    req["top_a"] = json!(0);
    let h = header(req, &RECORDED_SERVER);
    assert!(!h.contains(" tfs="), "got {h}");
    assert!(!h.contains(" typ="), "got {h}");
    assert!(!h.contains(" top_a="), "got {h}");
}

/// xtc_t is sent only together with an xtc_p above 0.
#[test]
fn xtc_threshold_only_with_probability() {
    // process.py:765-771: xtc_p when > 0; xtc_t only then and when > 0.
    let mut req = base();
    req["xtc_probability"] = json!(0.5);
    req["xtc_threshold"] = json!(0.1);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" xtc_p=0.5 xtc_t=0.1"), "got {h}");

    let mut req = base();
    req["xtc_threshold"] = json!(0.1);
    let h = header(req, &RECORDED_SERVER);
    assert!(!h.contains(" xtc_t="), "got {h}");
}

/// dynatemp, smoothing and relaxed_drafting.
#[test]
fn dynatemp_smoothing_relax() {
    // process.py:772-790: dyna_lo+dyna_hi when both _number and lo != hi,
    // dyna_exp when > 0; sm_f when > 0 with sm_c when _number;
    // relax=0 for false, the float repr for a number.
    let mut req = base();
    req["dynatemp_min"] = json!(0.5);
    req["dynatemp_max"] = json!(0.9);
    req["dynatemp_exponent"] = json!(1.0);
    req["smoothing_factor"] = json!(0.4);
    req["smoothing_curve"] = json!(2.0);
    req["relaxed_drafting"] = json!(false);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" dyna_lo=0.5 dyna_hi=0.9 dyna_exp=1.0"), "got {h}");
    assert!(h.contains(" sm_f=0.4 sm_c=2.0"), "got {h}");
    assert!(h.contains(" relax=0"), "got {h}");

    // Equal bounds: nothing dynatemp-related is sent.
    let mut req = base();
    req["dynatemp_min"] = json!(0.5);
    req["dynatemp_max"] = json!(0.5);
    let h = header(req, &RECORDED_SERVER);
    assert!(!h.contains(" dyna_lo="), "got {h}");

    // A numeric relaxed_drafting: the float repr.
    let mut req = base();
    req["relaxed_drafting"] = json!(0.5);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" relax=0.5"), "got {h}");
}

/// The _clip sampling key comes first, before temperature.
#[test]
fn clip_key_comes_first() {
    // process.py:710-711: clip=1 first when sampling._clip is truthy;
    // CLIP_KEY = "_clip" (prompt.py:14).
    let mut req = base();
    req["_clip"] = json!(true);
    let h = header(req, &RECORDED_SERVER);
    assert!(
        h.starts_with("GENT 131064 clip=1 temperature=1.0"),
        "got {h}"
    );
}

/// Floats print as Python repr: an integral value keeps its ".0".
#[test]
fn float_repr_matches_python() {
    // process.py:712-716 and friends print float(t)!r: 1.0 -> "1.0", 0.5 -> "0.5".
    let mut req = base();
    req["temperature"] = json!(1.0);
    req["top_p"] = json!(0.5);
    let h = header(req, &RECORDED_SERVER);
    assert!(h.contains(" temperature=1.0 top_p=0.5 "), "got {h}");
}

/// A bool max_completion_tokens is refused (Basalt answers 400).
#[test]
#[should_panic]
fn bool_max_tokens_is_rejected() {
    // handler_body.py:29-31: isinstance(v, bool) or not isinstance(v, int)
    // raises ValueError, which the route turns into a 400.
    let mut req = base();
    req["max_completion_tokens"] = json!(true);
    let _ = gent(&req, &RECORDED_SERVER);
}