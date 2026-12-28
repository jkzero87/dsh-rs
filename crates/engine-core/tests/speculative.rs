//! Piece E5f: speculative decoding against one strict fake model. The fake's true text is a fixed list: its
//! decode answers every row with the true next token only when that row and all the rows before it in the window
//! match the true text, and 9999 otherwise; its kept moves its position by the kept rows and fails the test when
//! a kept row does not match the true text or when the next window does not start at its position; its draft
//! answers with scripted proposals. Four checks: drafts all right, some wrong, all wrong and none all give the
//! true text with the kept counts the windows make; an end token in the middle of an accepted window sends
//! nothing after it and live plus two tokens continues from live with no restore; max_new reached in the middle
//! of a window does the same; and with w = 1 or drafts = false there is not a single draft or own_window call.

use engine_core::{Conversation, Engine, Event, Finish, RunOptions, Run, E5Api, E5Sampling, Sampling};
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CString};

/// The fake model's vocabulary: the logits ramp of the fake decode runs over it.
const VOCAB: i32 = 300;

/// The true text: the token TT[k] belongs at position k. The input is its first eight tokens; the generated text
/// is the rest, in order.
const TT: [i32; 40] = {
    let mut t = [0i32; 40];
    let mut i = 0;
    while i < 40 {
        t[i] = 1000 + i as i32;
        i += 1;
    }
    t
};

/// The true text's token at position k, or 9999 past the list's end.
fn tt(k: i64) -> i32 {
    if k >= 0 && (k as usize) < TT.len() {
        TT[k as usize]
    } else {
        9999
    }
}

/// The eight-token input: TT[0..8], so the first window decodes TT[7] at position 7.
fn input() -> Vec<i32> {
    TT[..8].to_vec()
}

/// The true text's slice [a, b).
fn slice(a: usize, b: usize) -> Vec<i32> {
    TT[a..b].to_vec()
}

/// One call the strict fake saw, with the fields the checks need. (No Eq: a decode carries sampling, and its
/// floats are not Eq.)
#[derive(Debug, Clone, PartialEq)]
enum Call {
    Decode { pos: i64, rows: usize, own_drafts: bool, logits: bool, sampling: Option<E5Sampling> },
    Draft { pos: i64, anchor: i32, want: i32 },
    OwnWindow { n: i32 },
    Kept { rows: i32 },
    Prefill { pos: i64, rows: usize },
    StateRestore { pos: i64 },
}

/// The strict fake: its true text, its window size, its scripted drafts, the calls it saw, the position the
/// engine committed to, the last window it decoded, and the first violation of the true text it found.
struct Strict {
    max_window: i32,
    script: VecDeque<Vec<i32>>,
    calls: Vec<Call>,
    pos: i64,
    last_decode: Option<(i64, Vec<i32>)>,
    error: Option<String>,
    /// The true text when a test needs one that is not the global `TT`; `None` reads `TT`.
    text: Option<Vec<i32>>,
}

impl Strict {
    fn new(max_window: i32, script: Vec<Vec<i32>>) -> Strict {
        Strict {
            max_window,
            script: VecDeque::from(script),
            calls: Vec::new(),
            pos: 0,
            last_decode: None,
            error: None,
            text: None,
        }
    }

    /// The true text this fake checks against.
    fn with_text(mut self, text: Vec<i32>) -> Strict {
        self.text = Some(text);
        self
    }

    /// The true text's token at position k, or 9999 past the list's end.
    fn tt(&self, k: i64) -> i32 {
        match &self.text {
            Some(text) => {
                if k >= 0 && (k as usize) < text.len() {
                    text[k as usize]
                } else {
                    9999
                }
            }
            None => tt(k),
        }
    }

    /// Records the first violation of the true text; the checks below fail on it.
    fn fail(&mut self, msg: String) {
        if self.error.is_none() {
            self.error = Some(msg);
        }
    }

    fn kept_counts(&self) -> Vec<i32> {
        self.calls
            .iter()
            .filter_map(|c| match c {
                Call::Kept { rows } => Some(*rows),
                _ => None,
            })
            .collect()
    }

    fn decodes(&self) -> Vec<(usize, bool, bool)> {
        self.calls
            .iter()
            .filter_map(|c| match c {
                Call::Decode { rows, own_drafts, logits, .. } => Some((*rows, *own_drafts, *logits)),
                _ => None,
            })
            .collect()
    }

    fn has_draft_or_own_window(&self) -> bool {
        self.calls
            .iter()
            .any(|c| matches!(c, Call::Draft { .. } | Call::OwnWindow { .. }))
    }

    fn has_restore(&self) -> bool {
        self.calls.iter().any(|c| matches!(c, Call::StateRestore { .. }))
    }
}

extern "C" fn strict_max_window(ctx: *mut c_void, _slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Strict fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Strict) };
    fake.max_window
}

extern "C" fn strict_kv_back(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn strict_round_begin(_ctx: *mut c_void, _slot: i32, _running: i32) -> i32 {
    0
}

extern "C" fn strict_prefill(
    ctx: *mut c_void,
    _slot: i32,
    tokens: *const i32,
    n: i32,
    pos: i64,
    _rows_after: i64,
    _total: i32,
    _more: i32,
    _stop: *const i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Strict fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Strict) };
    // SAFETY: tokens points at n live i32 the caller owns for the call.
    let tokens = unsafe { std::slice::from_raw_parts(tokens, n.max(0) as usize) };
    fake.calls.push(Call::Prefill { pos, rows: tokens.len() });
    if pos != fake.pos {
        fake.fail(format!(
            "the read starts at {} but the engine committed to {}",
            pos, fake.pos
        ));
    }
    for (j, token) in tokens.iter().enumerate() {
        if *token != fake.tt(pos + j as i64) {
            fake.fail(format!(
                "the read's token {} at {} does not match the true text {}",
                token,
                pos + j as i64,
                fake.tt(pos + j as i64)
            ));
        }
    }
    fake.pos += n.max(0) as i64;
    0
}

extern "C" fn strict_end_prompt(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn strict_decode(
    ctx: *mut c_void,
    _slot: i32,
    tokens: *const i32,
    n: i32,
    pos: i64,
    row_tokens: *mut i32,
    logits: *mut f32,
    own_drafts: i32,
    sampling: *const E5Sampling,
) -> i32 {
    // SAFETY: ctx is the pointer to the Strict fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Strict) };
    // SAFETY: tokens points at n live i32 the caller owns for the call.
    let tokens = unsafe { std::slice::from_raw_parts(tokens, n.max(0) as usize) }.to_vec();
    // SAFETY: sampling is null or one E5Sampling the caller owns for the call.
    let sampling = if sampling.is_null() {
        None
    } else {
        Some(unsafe { *sampling })
    };
    fake.calls.push(Call::Decode {
        pos,
        rows: tokens.len(),
        own_drafts: own_drafts != 0,
        logits: !logits.is_null(),
        sampling,
    });
    if pos != fake.pos {
        fake.fail(format!(
            "the window starts at {} but the engine committed to {}",
            pos, fake.pos
        ));
    }
    // SAFETY: the caller gives n row_tokens slots and, when logits is not null, the vocabulary's floats.
    unsafe {
        for (i, row) in std::slice::from_raw_parts_mut(row_tokens, n.max(0) as usize)
            .iter_mut()
            .enumerate()
        {
            // The true next token only when this row and all the rows before it match the true text.
            let mut matches = true;
            for (j, token) in tokens.iter().enumerate() {
                if j > i {
                    break;
                }
                if *token != fake.tt(pos + j as i64) {
                    matches = false;
                    break;
                }
            }
            *row = if matches { fake.tt(pos + i as i64 + 1) } else { 9999 };
        }
        if !logits.is_null() {
            for (id, logit) in std::slice::from_raw_parts_mut(logits, VOCAB as usize)
                .iter_mut()
                .enumerate()
            {
                *logit = id as f32;
            }
        }
    }
    fake.last_decode = Some((pos, tokens));
    0
}

extern "C" fn strict_kept(ctx: *mut c_void, _slot: i32, rows: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Strict fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Strict) };
    fake.calls.push(Call::Kept { rows });
    if let Some((pos, tokens)) = fake.last_decode.take() {
        for (j, token) in tokens.iter().enumerate().take(rows.max(0) as usize) {
            if *token != fake.tt(pos + j as i64) {
                fake.fail(format!(
                    "kept row {} ({}) does not match the true text {}",
                    j,
                    token,
                    fake.tt(pos + j as i64)
                ));
            }
        }
        // The next window starts where the kept rows end.
        fake.pos = pos + rows.max(0) as i64;
    }
    0
}

extern "C" fn strict_draft(
    ctx: *mut c_void,
    _slot: i32,
    anchor: i32,
    pos: i64,
    want: i32,
    ids: *mut i32,
    chance: *mut f32,
    cap: i32,
    n: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Strict fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Strict) };
    fake.calls.push(Call::Draft { pos, anchor, want });
    if pos != fake.pos {
        fake.fail(format!(
            "the draft starts at {} but the engine committed to {}",
            pos, fake.pos
        ));
    }
    if anchor != fake.tt(pos) {
        fake.fail(format!(
            "the draft's anchor {} is not the token at {} ({})",
            anchor,
            pos,
            fake.tt(pos)
        ));
    }
    let next = fake.script.front().cloned();
    let count = next
        .as_ref()
        .map(|entry| {
            entry
                .len()
                .min(want.max(0) as usize)
                .min(cap.max(0) as usize)
        })
        .unwrap_or(0);
    if let Some(entry) = &next {
        for (i, id) in entry.iter().enumerate().take(count) {
            // SAFETY: ids and chance are the engine's buffers, at least cap long, and count is at most cap.
            unsafe {
                *ids.add(i) = *id;
                *chance.add(i) = 0.5;
            }
        }
    }
    // SAFETY: n points at one live i32 the caller owns for the call.
    unsafe { *n = count as i32 };
    if count > 0 {
        fake.script.pop_front();
    }
    0
}

extern "C" fn strict_own_window(ctx: *mut c_void, _slot: i32, _chance: *const f32, n: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Strict fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Strict) };
    fake.calls.push(Call::OwnWindow { n });
    // The drafter's own window holds the carried token plus all of its n drafts.
    n + 1
}

extern "C" fn strict_kv_trim(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn strict_trim_kv(_ctx: *mut c_void, _slot: i32, _keep: i64) -> i32 {
    0
}

extern "C" fn strict_kv_room_take(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn strict_state_bytes(_ctx: *mut c_void, _slot: i32) -> i64 {
    6
}

extern "C" fn strict_state_save(
    _ctx: *mut c_void,
    _slot: i32,
    _pos: i64,
    buf: *mut u8,
    _cap: i64,
    len: *mut i64,
) -> i32 {
    // SAFETY: the caller gives cap bytes and a live i64; this fake's state is six bytes of a pattern.
    unsafe {
        for (i, byte) in std::slice::from_raw_parts_mut(buf, 6).iter_mut().enumerate() {
            *byte = i as u8;
        }
        *len = 6;
    }
    0
}

extern "C" fn strict_state_restore(ctx: *mut c_void, _slot: i32, pos: i64, _buf: *const u8, _len: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Strict fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Strict) };
    fake.calls.push(Call::StateRestore { pos });
    fake.pos = pos;
    0
}

/// The fake has no drafter: capture_on always accepts, capture_rows always refuses with no rows.
extern "C" fn fake_capture_on(_ctx: *mut c_void, _on: i32) -> i32 {
    0
}

extern "C" fn fake_capture_rows(
    _ctx: *mut c_void,
    _out: *mut f32,
    _cap: i64,
    _pos: *mut i64,
    _n: *mut i32,
    _width: *mut i32,
) -> i32 {
    1
}

extern "C" fn strict_last_error(ctx: *mut c_void) -> *const c_char {
    // SAFETY: ctx is the pointer to the Strict fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Strict) };
    match fake.error.as_ref() {
        None => std::ptr::null(),
        Some(text) => match CString::new(text.clone()) {
            // The text must outlive the call: a leaked copy; the test process ends soon after.
            Ok(text) => text.into_raw(),
            Err(_) => std::ptr::null(),
        },
    }
}

/// The api the strict fake answers through, and the pointer to the fake itself.
fn fake_api(fake: &mut Strict) -> (E5Api, *mut Strict) {
    // The test owns the Strict; the api points at it and the test keeps it alive for the call.
    let ptr = fake as *mut Strict;
    let api = E5Api {
        ctx: ptr as *mut c_void,
        n_sessions: 4,
        n_vocab: VOCAB,
        max_context: 4096,
        max_window: Some(strict_max_window),
        prepare: None,
        kv_back: Some(strict_kv_back),
        prefill: Some(strict_prefill),
        end_prompt: Some(strict_end_prompt),
        decode: Some(strict_decode),
        kept: Some(strict_kept),
        draft: Some(strict_draft),
        own_window: Some(strict_own_window),
        kv_trim: Some(strict_kv_trim),
        trim_kv: Some(strict_trim_kv),
        kv_room_take: Some(strict_kv_room_take),
        state_bytes: Some(strict_state_bytes),
        state_save: Some(strict_state_save),
        state_restore: Some(strict_state_restore),
        grammar_begin: None,
        grammar_end: None,
        grammar_scan: None,
        grammar_redraw: None,
        grammar_refine: None,
        round_begin: Some(strict_round_begin),
        image_encode: None,
        image_rows: None,
        images_done: None,
        prefill_image: None,
        last_error: Some(strict_last_error),
        capture_on: Some(fake_capture_on),
        capture_rows: Some(fake_capture_rows),
    };
    (api, ptr)
}

/// One run of `input` over `conv` with these stops, eos, drafts, sampling, copy_min and log_windows word: the
/// run, and every window's sent tokens as events saw them.
#[allow(clippy::too_many_arguments)]
fn serve(
    conv: &mut Conversation,
    fake: &mut Strict,
    input: &[i32],
    eos: &[i32],
    max_new: usize,
    drafts: bool,
    sampling: Option<Sampling>,
    copy_min: usize,
    log_windows: bool,
) -> (Run, Vec<Vec<i32>>) {
    let (api, _ptr) = fake_api(fake);
    let engine = Engine::new(api);
    let mut events: Vec<Vec<i32>> = Vec::new();
    let run = conv
        .run(
            &engine,
            input,
            RunOptions {
                stops: &[],
                images: &[],
                max_new,
                eos,
                cancel: None,
                top20: true,
                drafts,
                grammar: false,
                sampling,
                copy_min,
                log_windows,
            },
            &mut |event| {
                if let Event::Tokens(tokens) = event {
                    events.push(tokens);
                }
            },
        )
        .expect("the strict fake serves");
    (run, events)
}

#[test]
fn drafts_all_right_some_wrong_all_wrong_and_none_all_give_the_true_text() {
    // All right: the first window carries one token, the second holds it plus the four drafts and accepts all.
    let mut fake = Strict::new(5, vec![slice(9, 13)]);
    let mut conv = Conversation::new(0);
    let (run, events) = serve(&mut conv, &mut fake, &input(), &[], 6, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Length);
    assert_eq!(run.tokens, slice(8, 14));
    assert_eq!(fake.kept_counts(), vec![1, 5]);
    assert_eq!(run.windows, 2);
    assert_eq!(run.drafts_offered, 4);
    assert_eq!(run.drafts_accepted, 4);
    assert_eq!(events, vec![vec![1008], vec![1009, 1010, 1011, 1012, 1013]]);

    // Some wrong: the third draft is wrong, so the second window keeps its first three rows and the third
    // window is cut to two rows by max_new; the text is still the true text.
    let mut fake = Strict::new(5, vec![vec![1009, 1010, 5555, 1012], slice(12, 16)]);
    let mut conv = Conversation::new(0);
    let (run, events) = serve(&mut conv, &mut fake, &input(), &[], 6, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Length);
    assert_eq!(run.tokens, slice(8, 14));
    assert_eq!(fake.kept_counts(), vec![1, 3, 2]);
    assert_eq!(run.windows, 3);
    assert_eq!(run.drafts_offered, 5);
    assert_eq!(run.drafts_accepted, 3);
    assert_eq!(events, vec![vec![1008], vec![1009, 1010, 1011], vec![1012, 1013]]);

    // All wrong: every window keeps one row, the carried token alone; six single-row windows give the text.
    let mut fake = Strict::new(
        5,
        vec![
            vec![5555, 5556, 5557, 5558],
            vec![6666, 6667, 6668, 6669],
            vec![7777, 7778, 7779, 7780],
            vec![8888, 8889, 8890, 8891],
            vec![9991, 9992, 9993, 9994],
        ],
    );
    let mut conv = Conversation::new(0);
    let (run, _) = serve(&mut conv, &mut fake, &input(), &[], 6, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Length);
    assert_eq!(run.tokens, slice(8, 14));
    assert_eq!(fake.kept_counts(), vec![1, 1, 1, 1, 1, 1]);
    assert_eq!(run.windows, 6);
    assert_eq!(run.drafts_offered, 10);
    assert_eq!(run.drafts_accepted, 0);

    // None: the drafter offers nothing, so every window is one row and the text is still the true text.
    let mut fake = Strict::new(5, vec![]);
    let mut conv = Conversation::new(0);
    let (run, _) = serve(&mut conv, &mut fake, &input(), &[], 6, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Length);
    assert_eq!(run.tokens, slice(8, 14));
    assert_eq!(fake.kept_counts(), vec![1, 1, 1, 1, 1, 1]);
    assert_eq!(run.windows, 6);
    assert_eq!(run.drafts_offered, 0);
    assert_eq!(run.drafts_accepted, 0);
}

#[test]
fn an_end_token_in_the_middle_of_an_accepted_window_sends_nothing_after_it() {
    // TT[10] = 1010 is the end token: the second window accepts all four drafts, but the keep stops after it.
    let mut fake = Strict::new(5, vec![slice(9, 13)]);
    let mut conv = Conversation::new(0);
    let eos = vec![1010];
    let (run, events) = serve(&mut conv, &mut fake, &input(), &eos, 10, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Stop);
    assert_eq!(run.tokens, vec![1008, 1009, 1010]);
    assert_eq!(fake.kept_counts(), vec![1, 2]);
    assert_eq!(run.windows, 2);
    assert_eq!(run.drafts_offered, 4);
    assert_eq!(run.drafts_accepted, 1);
    // Nothing after the end token is sent: the events stop with it, and no second draft was asked for.
    assert_eq!(events, vec![vec![1008], vec![1009, 1010]]);
    assert!(!fake.calls.iter().any(|c| matches!(c, Call::Draft { pos, .. } if *pos > 8)));
    // live is the input plus every sent token but the last one.
    assert_eq!(conv.live(), &TT[..10]);
    // Live plus two tokens continues from live with no restore: the resume point is live.len(), where the
    // engine already holds the state.
    let mut input2 = conv.live().to_vec();
    input2.extend_from_slice(&TT[10..12]);
    fake.calls.clear();
    let (run2, _) = serve(&mut conv, &mut fake, &input2, &eos, 1, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run2.resumed_at, 10);
    assert_eq!(run2.tokens, vec![1012]);
    assert!(!fake.has_restore());
}

#[test]
fn max_new_reached_in_the_middle_of_a_window() {
    // The second window accepts all four drafts; max_new then leaves room for one row, so the third window
    // holds the carried token alone although the drafter offered four.
    let mut fake = Strict::new(5, vec![slice(9, 13), slice(14, 18)]);
    let mut conv = Conversation::new(0);
    let (run, events) = serve(&mut conv, &mut fake, &input(), &[], 7, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Length);
    assert_eq!(run.tokens, slice(8, 15));
    assert_eq!(fake.kept_counts(), vec![1, 5, 1]);
    assert_eq!(run.windows, 3);
    assert_eq!(run.drafts_offered, 4);
    assert_eq!(run.drafts_accepted, 4);
    assert_eq!(events, vec![vec![1008], vec![1009, 1010, 1011, 1012, 1013], vec![1014]]);
    // The windows: one row, five rows with drafts, one row again; logits only in the first.
    assert_eq!(
        fake.decodes(),
        vec![
            (1, false, true),
            (5, true, false),
            (1, false, false),
        ]
    );
    // live is the input plus every sent token but the last one.
    assert_eq!(conv.live(), &TT[..14]);
    // Live plus two tokens continues from live with no restore.
    let mut input2 = conv.live().to_vec();
    input2.extend_from_slice(&TT[14..16]);
    fake.calls.clear();
    let (run2, _) = serve(&mut conv, &mut fake, &input2, &[], 1, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run2.resumed_at, 14);
    assert_eq!(run2.tokens, vec![1016]);
    assert!(!fake.has_restore());
}

#[test]
fn w_one_makes_no_draft_and_no_own_window_call() {
    let mut fake = Strict::new(1, vec![slice(9, 13)]);
    let mut conv = Conversation::new(0);
    let (run, events) = serve(&mut conv, &mut fake, &input(), &[], 3, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Length);
    assert_eq!(run.tokens, slice(8, 11));
    assert_eq!(fake.kept_counts(), vec![1, 1, 1]);
    assert_eq!(run.windows, 3);
    assert_eq!(run.drafts_offered, 0);
    assert_eq!(run.drafts_accepted, 0);
    assert_eq!(events, vec![vec![1008], vec![1009], vec![1010]]);
    // Not a single draft or own_window call, and three single-row windows with no drafts drawn.
    assert!(!fake.has_draft_or_own_window());
    assert_eq!(
        fake.decodes(),
        vec![(1, false, true), (1, false, false), (1, false, false)]
    );
    // The same with drafts = false over window 8: no draft and no own_window call, and the same text.
    let mut fake = Strict::new(8, vec![slice(9, 13)]);
    let mut conv = Conversation::new(0);
    let (run, events) = serve(&mut conv, &mut fake, &input(), &[], 3, false, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Length);
    assert_eq!(run.tokens, slice(8, 11));
    assert_eq!(fake.kept_counts(), vec![1, 1, 1]);
    assert_eq!(run.windows, 3);
    assert_eq!(run.drafts_offered, 0);
    assert_eq!(run.drafts_accepted, 0);
    assert_eq!(events, vec![vec![1008], vec![1009], vec![1010]]);
    assert!(!fake.has_draft_or_own_window());
    assert_eq!(
        fake.decodes(),
        vec![(1, false, true), (1, false, false), (1, false, false)]
    );
}

#[test]
fn sampled_windows_carry_the_run_seed_and_a_counter_of_kept_rows() {
    // Drafts partly accepted: the first window keeps one row, the second its first three, the third two. The
    // counter of each window is the sum of the kept rows before it, and the seed never changes inside the run.
    let mut fake = Strict::new(5, vec![vec![1009, 1010, 5555, 1012], slice(12, 16)]);
    let mut conv = Conversation::new(0);
    let sampling = Sampling {
        temperature: 0.7,
        top_p: 0.95,
        min_p: 0.0,
        top_k: 20,
        seed: Some(42),
    };
    let (run, _) = serve(&mut conv, &mut fake, &input(), &[], 6, true, Some(sampling), 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.tokens, slice(8, 14));
    assert_eq!(fake.kept_counts(), vec![1, 3, 2]);
    // Walk the calls in order: the kept rows before each decode sum to that decode's counter.
    let mut kept_before = 0i64;
    let mut saw = 0;
    for call in &fake.calls {
        match call {
            Call::Kept { rows } => kept_before += *rows as i64,
            Call::Decode { sampling, .. } => {
                let s = sampling.as_ref().expect("the sampled run carries sampling on every window");
                assert_eq!(s.counter as i64, kept_before, "the window counter");
                assert_eq!(s.seed, 42, "the seed never changes inside a run");
                assert_eq!(s.draw_drafts, 0, "a given seed draws no drafts");
                assert_eq!(s.temperature, 0.7);
                assert_eq!(s.top_p, 0.95);
                assert_eq!(s.min_p, 0.0);
                assert_eq!(s.top_k, 20);
                assert_eq!(s.reserved, 0);
                saw += 1;
            }
            _ => {}
        }
    }
    assert_eq!(saw, 3, "the run had three windows");
}

#[test]
fn no_seed_draws_drafts_and_a_given_seed_does_not() {
    // No seed: every window draws drafts, and two runs take two different seeds from the clock.
    let sampling = Sampling {
        temperature: 0.7,
        top_p: 0.95,
        min_p: 0.0,
        top_k: 20,
        seed: None,
    };
    let decodes = |fake: &Strict| -> Vec<E5Sampling> {
        fake.calls
            .iter()
            .filter_map(|c| match c {
                Call::Decode { sampling, .. } => sampling.as_ref().copied(),
                _ => None,
            })
            .collect()
    };
    let mut fake = Strict::new(5, vec![]);
    let mut conv = Conversation::new(0);
    let (run, _) = serve(&mut conv, &mut fake, &input(), &[], 3, true, Some(sampling), 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.tokens, slice(8, 11));
    let first = decodes(&fake);
    assert_eq!(first.len(), 3, "three single-row windows");
    for s in &first {
        assert_eq!(s.draw_drafts, 1, "no seed draws drafts");
    }
    let seed1 = first[0].seed;
    assert_ne!(seed1, 0, "the run took a seed from the clock");
    assert_eq!(first[1].seed, seed1, "the seed never changes inside a run");
    assert_eq!(first[2].seed, seed1, "the seed never changes inside a run");

    let mut fake = Strict::new(5, vec![]);
    let mut conv = Conversation::new(0);
    let (run, _) = serve(&mut conv, &mut fake, &input(), &[], 3, true, Some(sampling), 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.tokens, slice(8, 11));
    let second = decodes(&fake);
    assert_eq!(second.len(), 3);
    let seed2 = second[0].seed;
    assert_ne!(seed1, seed2, "two runs take different seeds from the clock");

    // A given seed: every window draws no drafts and carries the given seed.
    let sampling = Sampling {
        temperature: 0.7,
        top_p: 0.95,
        min_p: 0.0,
        top_k: 20,
        seed: Some(9),
    };
    let mut fake = Strict::new(5, vec![]);
    let mut conv = Conversation::new(0);
    let (run, _) = serve(&mut conv, &mut fake, &input(), &[], 3, true, Some(sampling), 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.tokens, slice(8, 11));
    let third = decodes(&fake);
    assert_eq!(third.len(), 3);
    for s in &third {
        assert_eq!(s.draw_drafts, 0, "a given seed draws no drafts");
        assert_eq!(s.seed, 9, "the run carries the given seed");
    }
}

/// The text whose generated part repeats the prompt twice and then ends: the copy path fires on the second
/// repetition, where the prompt's tail quotes the passage before it.
fn copy_text() -> Vec<i32> {
    vec![
        10, 11, 12, 13, 14, 15, 16, 17, // the prompt
        10, 11, 12, 13, 14, 15, 16, 17, // the first repetition
        10, 11, 12, 13, 14, 15, 16, 17, // the second repetition
        18, 19, 20,
    ]
}

/// The drafts the fake drafter answers with at each draft call of the copy run: the second call's drafts go
/// unused, the copied window takes its tokens from the lookup.
fn copy_script() -> Vec<Vec<i32>> {
    vec![vec![11, 12, 13, 14, 15, 16, 17], vec![99], vec![19, 20]]
}

/// The drafts of the drafter-only run (copy_min 0): every window takes its tokens from the drafter.
fn copy_script_off() -> Vec<Vec<i32>> {
    vec![
        vec![11, 12, 13, 14, 15, 16, 17],
        vec![11, 12, 13, 14, 15, 16, 17],
        vec![19, 20],
    ]
}

#[test]
fn copy_min_on_gives_the_same_tokens_as_copy_min_off() {
    let text = copy_text();
    let generated = &text[8..];

    let mut fake_off = Strict::new(8, copy_script_off()).with_text(text.clone());
    let mut conv_off = Conversation::new(0);
    let (run_off, events_off) = serve(&mut conv_off, &mut fake_off, &text[..8], &[], 19, true, None, 0, false);
    assert!(fake_off.error.is_none(), "{}", fake_off.error.take().unwrap_or_default());
    assert_eq!(run_off.finish, Finish::Length);
    assert_eq!(run_off.tokens, generated);

    let mut fake_on = Strict::new(8, copy_script()).with_text(text.clone());
    let mut conv_on = Conversation::new(0);
    let (run_on, events_on) = serve(&mut conv_on, &mut fake_on, &text[..8], &[], 19, true, None, 3, false);
    assert!(fake_on.error.is_none(), "{}", fake_on.error.take().unwrap_or_default());
    assert_eq!(run_on.finish, Finish::Length);
    assert_eq!(run_on.tokens, run_off.tokens);
    assert_eq!(events_on, events_off);
    assert_eq!(run_on.copy_windows, 1, "the repeated passage copies once");
    assert_eq!(run_on.copy_offered, 7);
    assert_eq!(run_on.copy_accepted, 7);
    assert_eq!(run_on.drafts_offered, run_off.drafts_offered);
    assert_eq!(run_on.drafts_accepted, run_off.drafts_accepted);
}

#[test]
fn a_copied_window_verifies_with_own_drafts_false_and_makes_no_own_window_call() {
    let text = copy_text();
    let mut fake = Strict::new(8, copy_script()).with_text(text.clone());
    let mut conv = Conversation::new(0);
    let (run, _) = serve(&mut conv, &mut fake, &text[..8], &[], 19, true, None, 3, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.tokens, &text[8..]);

    // The copied window is the one at position 16: it goes with own_drafts = false, and no own_window call
    // comes between its draft call and its decode. The other two windows are drafter windows as usual.
    let decodes: Vec<&Call> = fake
        .calls
        .iter()
        .filter(|c| matches!(c, Call::Decode { .. }))
        .collect();
    assert_eq!(decodes.len(), 4);
    assert_eq!(decodes[0], &Call::Decode { pos: 7, rows: 1, own_drafts: false, logits: true, sampling: None });
    assert_eq!(decodes[1], &Call::Decode { pos: 8, rows: 8, own_drafts: true, logits: false, sampling: None });
    assert_eq!(decodes[2], &Call::Decode { pos: 16, rows: 8, own_drafts: false, logits: false, sampling: None });
    assert_eq!(decodes[3], &Call::Decode { pos: 24, rows: 2, own_drafts: true, logits: false, sampling: None });
    let own_windows: Vec<usize> = fake
        .calls
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c, Call::OwnWindow { .. }))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(own_windows.len(), 2, "only the two drafter windows ask for their own window");
    // No OwnWindow between the draft at position 16 and the decode at position 16.
    let draft_idx = fake
        .calls
        .iter()
        .position(|c| matches!(c, Call::Draft { pos: 16, .. }))
        .unwrap();
    let decode_idx = fake
        .calls
        .iter()
        .position(|c| matches!(c, Call::Decode { pos: 16, .. }))
        .unwrap();
    assert!(
        !fake.calls[draft_idx..decode_idx].iter().any(|c| matches!(c, Call::OwnWindow { .. })),
        "the copied window makes no own_window call"
    );
    // engine.draft is still called after the copied window.
    assert!(
        fake.calls
            .iter()
            .any(|c| matches!(c, Call::Draft { pos: 24, .. })),
        "the draft call after the copied window still goes"
    );
}

#[test]
fn a_wrong_copied_token_is_rejected_and_the_text_stays_right() {
    // The second repetition diverges from the first at its last token: the copy offers [11,12,13,14,15,16,17]
    // where the true text says [11,12,13,14,15,16,98]. The window rejects the wrong token and keeps the seven
    // right ones; the text is still the true text.
    let mut text = copy_text();
    text[23] = 98;
    let mut fake = Strict::new(8, vec![vec![11, 12, 13, 14, 15, 16, 17], vec![99], vec![18, 19, 20]]).with_text(text.clone());
    let mut conv = Conversation::new(0);
    let (run, events) = serve(&mut conv, &mut fake, &text[..8], &[], 19, true, None, 3, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.tokens, &text[8..]);
    // The copied window keeps seven rows: the carried token plus the six copies before the wrong one.
    assert_eq!(fake.kept_counts(), vec![1, 8, 7, 3]);
    assert_eq!(run.copy_windows, 1);
    assert_eq!(run.copy_offered, 7);
    assert_eq!(run.copy_accepted, 6);
    assert_eq!(events[2].len(), 7);
}

#[test]
fn a_copied_proposal_is_cut_before_an_image_mark() {
    // The first repetition's fifth token is an image mark: it lands inside the copy proposal of the window at
    // position 15, whose proposal is [10,11,12,13,-7,15,16,17]. The copy cuts the proposal at the mark, so
    // that window copies the four tokens before it and never offers the mark.
    let mut text = copy_text();
    text[12] = -7;
    let mut fake = Strict::new(
        8,
        vec![vec![11, 12, 13, -7, 15, 16], vec![99], vec![15, 16, 17, 18, 19, 20]],
    )
    .with_text(text.clone());
    let mut conv = Conversation::new(0);
    let (run, events) = serve(&mut conv, &mut fake, &text[..8], &[], 19, true, None, 3, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.tokens, &text[8..]);
    // Two copies: the window at position 15 offers the four tokens before the mark, the window at position 20
    // offers five clean ones. Without the cut the first window would have offered seven.
    assert_eq!(run.copy_windows, 2);
    assert_eq!(run.copy_offered, 9);
    assert_eq!(run.copy_accepted, 7);
    // The copied window's sent tokens carry no mark: the four copied ones and the model's pick.
    assert_eq!(events[2], vec![10, 11, 12, 13, 14]);
    assert!(events[2].iter().all(|t| *t >= 0));
}

#[test]
fn copy_min_zero_keeps_the_call_list_of_the_drafter_only_loop() {
    // With copy_min 0 the loop makes the calls it makes today: the drafter's windows and nothing else.
    let text = copy_text();
    let mut fake = Strict::new(8, copy_script_off()).with_text(text.clone());
    let mut conv = Conversation::new(0);
    let (run, _) = serve(&mut conv, &mut fake, &text[..8], &[], 19, true, None, 0, false);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.tokens, &text[8..]);
    assert_eq!(run.copy_windows, 0);
    assert_eq!(run.copy_offered, 0);
    assert_eq!(run.copy_accepted, 0);
    let kinds: Vec<&str> = fake
        .calls
        .iter()
        .map(|c| match c {
            Call::Decode { .. } => "decode",
            Call::Draft { .. } => "draft",
            Call::OwnWindow { .. } => "own_window",
            Call::Kept { .. } => "kept",
            Call::Prefill { .. } => "prefill",
            Call::StateRestore { .. } => "restore",
        })
        .collect();
    assert_eq!(
        kinds,
        ["prefill", "decode", "kept", "draft", "own_window", "decode", "kept", "draft", "own_window", "decode", "kept", "draft", "own_window", "decode", "kept"]
    );
    // The copied windows go with own_drafts = false only when a copy fires; here every window after the first
    // carries the drafter's drafts.
    assert!(
        fake.calls
            .iter()
            .filter(|c| matches!(c, Call::Decode { .. }))
            .skip(1)
            .all(|c| matches!(c, Call::Decode { own_drafts: true, .. })),
        "every drafter window carries own_drafts = true"
    );
}

#[test]
fn the_window_log_notes_every_window_and_off_keeps_the_call_list() {
    // Partly wrong drafts: three windows, kept [1, 3, 2], five drafts offered and three accepted.
    let script = || vec![vec![1009, 1010, 5555, 1012], slice(12, 16)];
    let kinds = |fake: &Strict| -> Vec<&str> {
        fake.calls
            .iter()
            .map(|c| match c {
                Call::Decode { .. } => "decode",
                Call::Draft { .. } => "draft",
                Call::OwnWindow { .. } => "own_window",
                Call::Kept { .. } => "kept",
                Call::Prefill { .. } => "prefill",
                Call::StateRestore { .. } => "restore",
            })
            .collect()
    };

    // Off: the call list is the one the loop always made and window_log is empty.
    let mut fake_off = Strict::new(5, script());
    let mut conv_off = Conversation::new(0);
    let (run_off, events_off) = serve(&mut conv_off, &mut fake_off, &input(), &[], 6, true, None, 0, false);
    assert!(fake_off.error.is_none(), "{}", fake_off.error.take().unwrap_or_default());
    assert_eq!(run_off.tokens, slice(8, 14));
    assert!(run_off.window_log.is_empty(), "the log off notes no window");
    assert_eq!(
        kinds(&fake_off),
        ["prefill", "decode", "kept", "draft", "own_window", "decode", "kept", "draft", "own_window", "decode", "kept"]
    );

    // On: the same text and the same calls, every draft offered, and the notes right.
    let mut fake_on = Strict::new(5, script());
    let mut conv_on = Conversation::new(0);
    let (run_on, events_on) = serve(&mut conv_on, &mut fake_on, &input(), &[], 6, true, None, 0, true);
    assert!(fake_on.error.is_none(), "{}", fake_on.error.take().unwrap_or_default());
    assert_eq!(run_on.tokens, run_off.tokens);
    assert_eq!(events_on, events_off);
    assert_eq!(kinds(&fake_on), kinds(&fake_off));
    assert_eq!(run_on.drafts_offered, 5, "every draft is offered");
    assert_eq!(run_on.window_log.len(), 3, "one note per window");
    // The first window carries no drafts: no chances, no own_window answer, nothing offered.
    let n0 = &run_on.window_log[0];
    assert!(n0.chances.is_empty());
    assert_eq!(n0.own, 0);
    assert_eq!(n0.offered, 0);
    assert_eq!(n0.accepted, 0);
    assert!(!n0.pruned);
    assert!(!n0.ended);
    // The second: the four drafts, own_window's 5, two accepted, not ended (max_new leaves four more).
    let n1 = &run_on.window_log[1];
    assert_eq!(n1.chances, vec![0.5; 4]);
    assert_eq!(n1.own, 5);
    assert_eq!(n1.offered, 4);
    assert_eq!(n1.accepted, 2);
    assert!(!n1.pruned);
    assert!(!n1.ended);
    // The third: max_new leaves room for two rows, so one draft is offered and accepted; it ends at max_new.
    let n2 = &run_on.window_log[2];
    assert_eq!(n2.chances, vec![0.5]);
    assert_eq!(n2.own, 2);
    assert_eq!(n2.offered, 1);
    assert_eq!(n2.accepted, 1);
    assert!(!n2.pruned);
    assert!(n2.ended);
    for note in &run_on.window_log {
        assert!(note.ms >= 0.0, "the window's ms is measured");
    }

    // An end token ends the window: the note says so.
    let mut fake = Strict::new(5, vec![slice(9, 13)]);
    let mut conv = Conversation::new(0);
    let eos = vec![1010];
    let (run, _) = serve(&mut conv, &mut fake, &input(), &eos, 10, true, None, 0, true);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.tokens, vec![1008, 1009, 1010]);
    assert_eq!(run.window_log.len(), 2);
    assert!(!run.window_log[0].ended);
    assert!(run.window_log[1].ended, "the window stopped at the end token");
    assert_eq!(run.window_log[1].offered, 4);
    assert_eq!(run.window_log[1].accepted, 1);
}
