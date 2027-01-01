//! Piece E5g: the tool grammar against one strict fake model with a fake Guard. The fake's true text is a fixed
//! list like the speculative tests'; the fake Guard allows only the tokens of a fixed list at each position
//! (the true token by default, a list the test sets for the positions it wants to refuse). The strict position
//! checks of the speculative tests apply to all four checks: a prefill, a window or a draft that does not start
//! where the engine committed fails the test, and kept moves the position by the kept rows. The kept rows need
//! not match the true text once the grammar redrawn a token, so the token match stays off; the positions stay
//! strict. Four checks: a miss in the middle of an accepted window ends the window at the redrawn token and the
//! text goes on from it; refine shortens the window before it is built; a dead end empties the conversation and
//! the next request works over it; and serve answers a refused grammar with ERR and runs the next request.

use engine_core::{serve as serve_engine, Conversation, Engine, Finish, RunOptions, Run, E5Api, E5Sampling};
use engine_tokenizer::Tokenizer;
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CString};
use std::io::BufRead as _;
use std::sync::mpsc;

/// The fake model's vocabulary: the logits ramp of the fake decode runs over it.
const VOCAB: i32 = 300;

/// The true text: the token TT[k] belongs at position k. The input is its first eight tokens; the generated text
/// is the rest, in order, until the grammar redraws one off the list.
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

/// One call the strict fake saw, with the fields the checks need.
#[derive(Debug, Clone, PartialEq)]
enum Call {
    Decode { pos: i64, rows: usize, own_drafts: bool },
    Draft { pos: i64, anchor: i32, want: i32 },
    OwnWindow { n: i32 },
    Kept { rows: i32 },
    Prefill { pos: i64, rows: usize },
    Refine { n: i32, kept: i32 },
    Scan { rows: i32, first: i32, miss: i32 },
    Redraw { row: i32, verdict: i32, token: i32 },
}

/// The strict fake with its Guard: its true text, its window size, its scripted drafts, the calls it saw, the
/// position the engine committed to, the last window it decoded, the first violation of the positions it found,
/// and the Guard's state: the allowed list per position, how many drafts refine keeps, the token and verdict a
/// redraw answers with, and whether a dead verdict left the fake waiting for the next read to start over at 0.
struct GFake {
    max_window: i32,
    script: VecDeque<Vec<i32>>,
    calls: Vec<Call>,
    pos: i64,
    last_decode: Option<(i64, usize)>,
    error: Option<String>,
    /// Position k -> the tokens the Guard allows there: Some(list) only the list (an empty list allows
    /// nothing), and a position outside the list the true token TT[k] alone.
    spots: Vec<Option<Vec<i32>>>,
    /// How many drafts refine keeps: None keeps all of them.
    refine_keep: Option<usize>,
    /// The token and verdict the redraw answers with.
    redraw_token: i32,
    redraw_verdict: i32,
    /// A dead verdict happened: the conversation emptied, so the next read must start over at position 0.
    dead: bool,
}

impl GFake {
    fn new(max_window: i32, script: Vec<Vec<i32>>) -> GFake {
        GFake {
            max_window,
            script: VecDeque::from(script),
            calls: Vec::new(),
            pos: 0,
            last_decode: None,
            error: None,
            spots: Vec::new(),
            refine_keep: None,
            redraw_token: 0,
            redraw_verdict: 0,
            dead: false,
        }
    }

    /// Records the first violation of the positions; the checks below fail on it.
    fn fail(&mut self, msg: String) {
        if self.error.is_none() {
            self.error = Some(msg);
        }
    }

    /// Sets what the Guard allows at position k: Some(list) only the list, None nothing at all. Positions
    /// outside the list allow the true token alone.
    fn spot(&mut self, k: i64, allowed: Option<Vec<i32>>) {
        while self.spots.len() <= k as usize {
            self.spots.push(None);
        }
        self.spots[k as usize] = Some(allowed.unwrap_or_default());
    }

    /// Whether the Guard allows `token` at position k: the list set for the position, or the true token alone.
    fn allows(&self, k: i64, token: i32) -> bool {
        match self.spots.get(k.max(0) as usize) {
            Some(Some(list)) => list.contains(&token),
            _ => token == tt(k),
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

    fn decodes(&self) -> Vec<(i64, usize, bool)> {
        self.calls
            .iter()
            .filter_map(|c| match c {
                Call::Decode { pos, rows, own_drafts } => Some((*pos, *rows, *own_drafts)),
                _ => None,
            })
            .collect()
    }

    fn refines(&self) -> Vec<i32> {
        self.calls
            .iter()
            .filter_map(|c| match c {
                Call::Refine { n, .. } => Some(*n),
                _ => None,
            })
            .collect()
    }

    fn scans(&self) -> Vec<(i32, i32)> {
        self.calls
            .iter()
            .filter_map(|c| match c {
                Call::Scan { rows, miss, .. } => Some((*rows, *miss)),
                _ => None,
            })
            .collect()
    }

    fn redraws(&self) -> Vec<(i32, i32)> {
        self.calls
            .iter()
            .filter_map(|c| match c {
                Call::Redraw { row, verdict, .. } => Some((*row, *verdict)),
                _ => None,
            })
            .collect()
    }
}

extern "C" fn gfake_max_window(ctx: *mut c_void, _slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    fake.max_window
}

extern "C" fn gfake_kv_back(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn gfake_round_begin(_ctx: *mut c_void, _slot: i32, _running: i32) -> i32 {
    0
}

extern "C" fn gfake_prefill(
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
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    // SAFETY: tokens points at n live i32 the caller owns for the call.
    let tokens = unsafe { std::slice::from_raw_parts(tokens, n.max(0) as usize) };
    fake.calls.push(Call::Prefill { pos, rows: tokens.len() });
    if pos != fake.pos {
        if pos == 0 && fake.dead {
            // The dead end emptied the conversation: the next read starts over at position 0, and the check
            // stays strict about exactly that.
            fake.pos = 0;
            fake.dead = false;
        } else {
            fake.fail(format!(
                "the read starts at {} but the engine committed to {}",
                pos, fake.pos
            ));
        }
    }
    for (j, token) in tokens.iter().enumerate() {
        if *token != tt(pos + j as i64) {
            fake.fail(format!(
                "the read's token {} at {} does not match the true text {}",
                token,
                pos + j as i64,
                tt(pos + j as i64)
            ));
        }
    }
    fake.pos += n.max(0) as i64;
    0
}

extern "C" fn gfake_end_prompt(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn gfake_decode(
    ctx: *mut c_void,
    _slot: i32,
    _tokens: *const i32,
    n: i32,
    pos: i64,
    row_tokens: *mut i32,
    logits: *mut f32,
    own_drafts: i32,
    _sampling: *const E5Sampling,
) -> i32 {
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    fake.calls.push(Call::Decode {
        pos,
        rows: n.max(0) as usize,
        own_drafts: own_drafts != 0,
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
            // The true next token of the row: the grammar, not the model, decides what goes out.
            *row = tt(pos + i as i64 + 1);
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
    fake.last_decode = Some((pos, n.max(0) as usize));
    0
}

extern "C" fn gfake_kept(ctx: *mut c_void, _slot: i32, rows: i32) -> i32 {
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    fake.calls.push(Call::Kept { rows });
    if let Some((pos, _)) = fake.last_decode.take() {
        // The grammar may have redrawn a token off the true text, so the kept rows need not match it; the
        // next window starts where the kept rows end, and that position stays strict.
        fake.pos = pos + rows.max(0) as i64;
    }
    0
}

extern "C" fn gfake_draft(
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
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    fake.calls.push(Call::Draft { pos, anchor, want });
    if pos != fake.pos {
        fake.fail(format!(
            "the draft starts at {} but the engine committed to {}",
            pos, fake.pos
        ));
    }
    let next = fake.script.front().cloned();
    let count = next
        .as_ref()
        .map(|entry| entry.len().min(want.max(0) as usize).min(cap.max(0) as usize))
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

extern "C" fn gfake_own_window(ctx: *mut c_void, _slot: i32, _chance: *const f32, n: i32) -> i32 {
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    fake.calls.push(Call::OwnWindow { n });
    // The drafter's own window holds the carried token plus all of its n drafts.
    n + 1
}

extern "C" fn gfake_grammar_refine(ctx: *mut c_void, _drafts: *mut i32, n: i32, kept: *mut i32) -> i32 {
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    let keep = match fake.refine_keep {
        Some(k) => (k as i32).min(n),
        None => n,
    };
    fake.calls.push(Call::Refine { n, kept: keep });
    // SAFETY: kept is the caller's own output pointer.
    unsafe { *kept = keep };
    0
}

extern "C" fn gfake_grammar_scan(
    ctx: *mut c_void,
    picks: *const i32,
    rows: i32,
    first: i32,
    _count_window: i32,
    miss: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    let mut found = -1;
    for i in first..rows {
        // SAFETY: picks points at rows live i32 the caller owns for the call.
        let token = unsafe { *picks.add(i as usize) };
        // Pick i is the token the row at the window's position i predicts: the token at position pos + i + 1.
        let k = fake.pos + i as i64 + 1;
        if !fake.allows(k, token) {
            found = i;
            break;
        }
    }
    fake.calls.push(Call::Scan { rows, first, miss: found });
    // SAFETY: miss is the caller's own output pointer.
    unsafe { *miss = found };
    0
}

extern "C" fn gfake_grammar_redraw(
    ctx: *mut c_void,
    _slot: i32,
    row: i32,
    token: *mut i32,
    verdict: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    let v = fake.redraw_verdict;
    if v != 2 && !fake.allows(fake.pos + row as i64 + 1, fake.redraw_token) {
        fake.fail(format!(
            "the redraw's token {} at row {} (position {}) is not one the Guard allows",
            fake.redraw_token,
            row,
            fake.pos + row as i64 + 1
        ));
    }
    if v == 2 {
        fake.dead = true;
    }
    fake.calls.push(Call::Redraw { row, verdict: v, token: fake.redraw_token });
    // SAFETY: token and verdict are the caller's own output pointers.
    unsafe {
        *token = fake.redraw_token;
        *verdict = v;
    }
    0
}

extern "C" fn gfake_kv_trim(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn gfake_trim_kv(_ctx: *mut c_void, _slot: i32, _keep: i64) -> i32 {
    0
}

extern "C" fn gfake_kv_room_take(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn gfake_state_bytes(_ctx: *mut c_void, _slot: i32) -> i64 {
    6
}

extern "C" fn gfake_state_save(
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

extern "C" fn gfake_state_restore(_ctx: *mut c_void, _slot: i32, _pos: i64, _buf: *const u8, _len: i64) -> i32 {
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

extern "C" fn gfake_last_error(ctx: *mut c_void) -> *const c_char {
    // SAFETY: ctx is the pointer to the GFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut GFake) };
    match fake.error.as_ref() {
        None => std::ptr::null(),
        Some(text) => match CString::new(text.clone()) {
            // The text must outlive the call: a leaked copy; the test process ends soon after.
            Ok(text) => text.into_raw(),
            Err(_) => std::ptr::null(),
        },
    }
}

/// The api the strict fake with its Guard answers through, and the pointer to the fake itself.
fn fake_api(fake: &mut GFake) -> (E5Api, *mut GFake) {
    // The test owns the GFake; the api points at it and the test keeps it alive for the call.
    let ptr = fake as *mut GFake;
    let api = E5Api {
        ctx: ptr as *mut c_void,
        n_sessions: 4,
        n_vocab: VOCAB,
        max_context: 4096,
        max_window: Some(gfake_max_window),
        prepare: None,
        kv_back: Some(gfake_kv_back),
        prefill: Some(gfake_prefill),
        end_prompt: Some(gfake_end_prompt),
        decode: Some(gfake_decode),
        kept: Some(gfake_kept),
        draft: Some(gfake_draft),
        own_window: Some(gfake_own_window),
        kv_trim: Some(gfake_kv_trim),
        trim_kv: Some(gfake_trim_kv),
        kv_room_take: Some(gfake_kv_room_take),
        state_bytes: Some(gfake_state_bytes),
        state_save: Some(gfake_state_save),
        state_restore: Some(gfake_state_restore),
        grammar_begin: None,
        grammar_end: None,
        grammar_scan: Some(gfake_grammar_scan),
        grammar_redraw: Some(gfake_grammar_redraw),
        grammar_refine: Some(gfake_grammar_refine),
        round_begin: Some(gfake_round_begin),
        image_encode: None,
        image_rows: None,
        images_done: None,
        prefill_image: None,
        last_error: Some(gfake_last_error),
        capture_on: Some(fake_capture_on),
        capture_rows: Some(fake_capture_rows),
        cells_bytes: None,
        cells_save: None,
        cells_restore: None,
        cells_drop: None,
        set_history: None,
        vram_keep: None,
        logit_bias: None,
    };
    (api, ptr)
}

/// One run of `input` over `conv` with these stops, eos, max_new and drafts, and the Guard on: the run, and
/// every window's sent tokens as events saw them.
fn serve(
    conv: &mut Conversation,
    fake: &mut GFake,
    input: &[i32],
    eos: &[i32],
    max_new: usize,
    drafts: bool,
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
                grammar: true,
                sampling: None,
                log_windows: false,
            },
            &mut |event| {
                if let engine_core::Event::Tokens(tokens) = event {
                    events.push(tokens);
                }
            },
        )
        .expect("the strict fake with its Guard serves");
    (run, events)
}

#[test]
fn a_miss_in_the_middle_of_an_accepted_window_ends_the_window_at_the_redrawn_token() {
    // The second window accepts both drafts (a = 2) and the scan refuses its third pick, the true token at
    // position 11: the redraw draws 1013, the pick is replaced and the window ends there, keeping all three
    // rows. The next window starts at position 11, where the redrawn token sits, and the text goes on from it.
    let mut fake = GFake::new(4, vec![slice(9, 11)]);
    fake.spot(11, Some(vec![1013]));
    fake.redraw_token = 1013;
    fake.redraw_verdict = 0;
    let mut conv = Conversation::new(0);
    let (run, events) = serve(&mut conv, &mut fake, &input(), &[], 5, true);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Length);
    // The window keeps 1 + 3 rows; the redrawn 1013 stands where the true 1011 would have been, and the text
    // goes on from it.
    assert_eq!(run.tokens, vec![1008, 1009, 1010, 1013, 1012]);
    assert_eq!(events, vec![vec![1008], vec![1009, 1010, 1013], vec![1012]]);
    // The kept counts: one row, the three-row window that ended at the redrawn token, then one row.
    assert_eq!(fake.kept_counts(), vec![1, 3, 1]);
    assert_eq!(run.windows, 3);
    assert_eq!(run.grammar_redraws, 1);
    // The windows: one row at 7, the accepted three-row window at 8 (its own drafts, pruned to all), and the
    // next window starting at 11, the redrawn token's position.
    assert_eq!(fake.decodes(), vec![(7, 1, false), (8, 3, true), (11, 1, false)]);
    // The refine saw the window's two drafts and kept both; the scan missed only the second window's third
    // pick; one redraw, verdict drawn.
    assert_eq!(fake.refines(), vec![2]);
    assert_eq!(fake.scans(), vec![(1, -1), (3, 2), (1, -1)]);
    assert_eq!(fake.redraws(), vec![(2, 0)]);
}

#[test]
fn refine_shortens_the_window_before_it_is_built() {
    // The drafter offers three drafts and its own window holds four rows; the Guard keeps one draft, so the
    // window is built with two rows and the drafts stay the drafter's own.
    let mut fake = GFake::new(4, vec![slice(9, 12)]);
    fake.refine_keep = Some(1);
    let mut conv = Conversation::new(0);
    let (run, _) = serve(&mut conv, &mut fake, &input(), &[], 6, true);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Length);
    // The window carried two rows and kept both; the first window kept its one row, the remaining windows are
    // single-row and the text is whole.
    assert_eq!(run.tokens, slice(8, 14));
    assert_eq!(fake.kept_counts(), vec![1, 2, 1, 1, 1]);
    assert_eq!(run.windows, 5);
    assert_eq!(run.grammar_redraws, 0, "every pick was allowed, so nothing was redrawn");
    // The first window is one row; the second holds the carried token plus the one draft refine kept, and it
    // is still the drafter's own.
    assert_eq!(fake.decodes(), vec![(7, 1, false), (8, 2, true), (10, 1, false), (11, 1, false), (12, 1, false)]);
    // The refine saw the window's three drafts (T was four before it) and kept one.
    assert_eq!(fake.refines(), vec![3]);
    assert!(fake.redraws().is_empty());
}

#[test]
fn a_dead_end_empties_the_conversation_and_the_next_request_works() {
    // The Guard allows nothing at position 10: the second window's second pick misses and the redraw is dead.
    // The picks before the miss are sent, the run ends with Error and the conversation is emptied, because its
    // state no longer matches live. The next request starts over at position 0 and works.
    let mut fake = GFake::new(2, vec![slice(9, 10)]);
    fake.spot(10, None);
    fake.redraw_verdict = 2;
    let mut conv = Conversation::new(0);
    let (run, events) = serve(&mut conv, &mut fake, &input(), &[], 4, true);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run.finish, Finish::Error);
    // The first window sent its pick; the dead window sent the pick before the miss, 1009, and nothing after.
    assert_eq!(run.tokens, vec![1008, 1009]);
    assert_eq!(events, vec![vec![1008], vec![1009]]);
    assert_eq!(run.grammar_redraws, 1);
    assert_eq!(fake.redraws(), vec![(1, 2)]);
    // The conversation is empty: live and snapshots, because its state no longer matches live.
    assert!(conv.live().is_empty());
    assert!(conv.snapshots().is_empty());
    // The dead window committed the row before the miss: one kept row there, one in the first window.
    assert_eq!(fake.kept_counts(), vec![1, 1]);

    // The next request over the same conversation: the Guard now allows 1010 at position 10, and the run
    // starts over at position 0 and gives the text.
    fake.calls.clear();
    fake.spot(10, Some(vec![1010]));
    let (run2, _) = serve(&mut conv, &mut fake, &input(), &[], 3, true);
    assert!(fake.error.is_none(), "{}", fake.error.take().unwrap_or_default());
    assert_eq!(run2.finish, Finish::Length);
    assert_eq!(run2.resumed_at, 0);
    assert_eq!(run2.tokens, vec![1008, 1009, 1010]);
    assert!(!fake.dead);
}

// ---------------------------------------------------------------------------
// The serve check: a refused grammar answers ERR and the next request works.

/// The end token the serve fake emits: never, in this check.
const EOS: i32 = 200;

/// The serve fake: a plain greedy run over a cycling emit list with strict positions, and a Guard that refuses
/// with its text when the json carries "bogus" and answers the guard off otherwise.
struct SFake {
    /// The text the refusal carries, set when grammar_begin refuses.
    error: String,
    /// The refusal text the fake carries in its json.
    refusal: String,
    /// The grammar_end calls it took.
    ends: usize,
    /// The tokens the fake decode hands out, cycling.
    emit: Vec<i32>,
    emit_next: usize,
    /// The position the engine committed to.
    pos: i64,
    /// The first position violation, if any.
    violation: Option<String>,
}

extern "C" fn sfake_prepare(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn sfake_max_window(_ctx: *mut c_void, _slot: i32) -> i32 {
    1
}

extern "C" fn sfake_kv_back(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn sfake_round_begin(_ctx: *mut c_void, _slot: i32, _running: i32) -> i32 {
    0
}

extern "C" fn sfake_prefill(ctx: *mut c_void, _slot: i32, _tokens: *const i32, n: i32, pos: i64, _rows_after: i64, _total: i32, _more: i32, _stop: *const i32) -> i32 {
    // SAFETY: ctx is the pointer to the SFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut SFake) };
    if pos != fake.pos && fake.violation.is_none() {
        fake.violation = Some(format!(
            "the read starts at {} but the engine committed to {}",
            pos, fake.pos
        ));
    }
    fake.pos += n.max(0) as i64;
    0
}

extern "C" fn sfake_end_prompt(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn sfake_decode(ctx: *mut c_void, _slot: i32, _tokens: *const i32, n: i32, pos: i64, row_tokens: *mut i32, _logits: *mut f32, _own_drafts: i32, _sampling: *const E5Sampling) -> i32 {
    // SAFETY: ctx is the pointer to the SFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut SFake) };
    if pos != fake.pos && fake.violation.is_none() {
        fake.violation = Some(format!(
            "the window starts at {} but the engine committed to {}",
            pos, fake.pos
        ));
    }
    // SAFETY: the caller gives n row_tokens slots.
    unsafe {
        for row in std::slice::from_raw_parts_mut(row_tokens, n.max(0) as usize).iter_mut() {
            *row = fake.emit[fake.emit_next % fake.emit.len()];
            fake.emit_next += 1;
        }
    }
    0
}

extern "C" fn sfake_kept(ctx: *mut c_void, _slot: i32, rows: i32) -> i32 {
    // SAFETY: ctx is the pointer to the SFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut SFake) };
    fake.pos += rows.max(0) as i64;
    0
}

extern "C" fn sfake_draft(_ctx: *mut c_void, _slot: i32, _anchor: i32, _pos: i64, _want: i32, _ids: *mut i32, _chance: *mut f32, _cap: i32, n: *mut i32) -> i32 {
    // SAFETY: n points at one live i32 the caller owns for the call.
    unsafe { *n = 0 };
    0
}

extern "C" fn sfake_own_window(_ctx: *mut c_void, _slot: i32, _chance: *const f32, _n: i32) -> i32 {
    0
}

extern "C" fn sfake_kv_trim(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn sfake_trim_kv(_ctx: *mut c_void, _slot: i32, _keep: i64) -> i32 {
    0
}

extern "C" fn sfake_kv_room_take(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn sfake_state_bytes(_ctx: *mut c_void, _slot: i32) -> i64 {
    6
}

extern "C" fn sfake_state_save(_ctx: *mut c_void, _slot: i32, _pos: i64, buf: *mut u8, _cap: i64, len: *mut i64) -> i32 {
    // SAFETY: the caller gives cap bytes and a live i64; this fake's state is six bytes.
    unsafe {
        std::slice::from_raw_parts_mut(buf, 6).fill(0);
        *len = 6;
    }
    0
}

extern "C" fn sfake_state_restore(_ctx: *mut c_void, _slot: i32, _pos: i64, _buf: *const u8, _len: i64) -> i32 {
    0
}

extern "C" fn sfake_grammar_begin(ctx: *mut c_void, json: *const c_char, len: i64, _prompt: *const i32, _n: i32, on: *mut i32) -> i32 {
    // SAFETY: ctx is the pointer to the SFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut SFake) };
    // SAFETY: json points at len live bytes the caller owns for the call; on is the caller's own output.
    let text = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(json as *const u8, len.max(0) as usize) });
    if text.contains("bogus") {
        fake.error = fake.refusal.clone();
        // SAFETY: on is the caller's own output pointer.
        unsafe { *on = 0 };
        return 1;
    }
    // SAFETY: on is the caller's own output pointer.
    unsafe { *on = 0 };
    0
}

extern "C" fn sfake_grammar_end(ctx: *mut c_void) -> i32 {
    // SAFETY: ctx is the pointer to the SFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut SFake) };
    fake.ends += 1;
    0
}

extern "C" fn sfake_last_error(ctx: *mut c_void) -> *const c_char {
    // SAFETY: ctx is the pointer to the SFake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut SFake) };
    if fake.error.is_empty() {
        return std::ptr::null();
    }
    match CString::new(fake.error.clone()) {
        // The text must outlive the call: a leaked copy; the test process ends soon after.
        Ok(text) => text.into_raw(),
        Err(_) => std::ptr::null(),
    }
}

/// The api the serve fake answers through, and the pointer to the fake itself.
fn sfake_api(fake: &mut SFake) -> (E5Api, *mut SFake) {
    let ptr = fake as *mut SFake;
    let api = E5Api {
        ctx: ptr as *mut c_void,
        n_sessions: 4,
        n_vocab: VOCAB,
        max_context: 4096,
        max_window: Some(sfake_max_window),
        prepare: Some(sfake_prepare),
        kv_back: Some(sfake_kv_back),
        prefill: Some(sfake_prefill),
        end_prompt: Some(sfake_end_prompt),
        decode: Some(sfake_decode),
        kept: Some(sfake_kept),
        draft: Some(sfake_draft),
        own_window: Some(sfake_own_window),
        kv_trim: Some(sfake_kv_trim),
        trim_kv: Some(sfake_trim_kv),
        kv_room_take: Some(sfake_kv_room_take),
        state_bytes: Some(sfake_state_bytes),
        state_save: Some(sfake_state_save),
        state_restore: Some(sfake_state_restore),
        grammar_begin: Some(sfake_grammar_begin),
        grammar_end: Some(sfake_grammar_end),
        grammar_scan: None,
        grammar_redraw: None,
        grammar_refine: None,
        round_begin: Some(sfake_round_begin),
        image_encode: None,
        image_rows: None,
        images_done: None,
        prefill_image: None,
        last_error: Some(sfake_last_error),
        capture_on: Some(fake_capture_on),
        capture_rows: Some(fake_capture_rows),
        cells_bytes: None,
        cells_save: None,
        cells_restore: None,
        cells_drop: None,
        set_history: None,
        vram_keep: None,
        logit_bias: None,
    };
    (api, ptr)
}

/// The fake engine's ctx is a raw pointer, so the Engine is not Send on its own. The test owns the fake and
/// touches neither the fake nor the engine while serve runs, so the wrapper is safe to send to the serve thread.
struct SendEngine(Engine);
unsafe impl Send for SendEngine {}

/// A reader fed by a channel: the test sends the commands, serve reads them.
struct ChanReader {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    closed: bool,
}

impl std::io::Read for ChanReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let amount = {
            let filled = self.fill_buf()?;
            let amount = filled.len().min(buf.len());
            buf[..amount].copy_from_slice(&filled[..amount]);
            amount
        };
        self.consume(amount);
        Ok(amount)
    }
}

impl std::io::BufRead for ChanReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        while self.buf.is_empty() && !self.closed {
            match self.rx.recv() {
                Ok(chunk) => self.buf = chunk,
                Err(_) => {
                    self.closed = true;
                    break;
                }
            }
        }
        Ok(&self.buf)
    }

    fn consume(&mut self, amt: usize) {
        self.buf.drain(..amt);
    }
}

/// A writer that feeds a channel: the test reads the lines back.
struct ChanWriter {
    tx: mpsc::Sender<Vec<u8>>,
    buf: Vec<u8>,
}

impl std::io::Write for ChanWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            let line = std::mem::take(&mut self.buf);
            self.tx.send(line).map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the reader is gone"))?;
        }
        Ok(())
    }
}

/// The line reader over the writer's channel.
struct Lines {
    rx: mpsc::Receiver<Vec<u8>>,
    acc: Vec<u8>,
}

impl Lines {
    /// The next line, without its newline.
    fn next(&mut self) -> String {
        while !self.acc.ends_with(b"\n") {
            match self.rx.recv() {
                Ok(chunk) => self.acc.extend_from_slice(&chunk),
                Err(_) => panic!("serve closed its output before the test asked for more"),
            }
        }
        let line = std::mem::take(&mut self.acc);
        String::from_utf8_lossy(&line).trim_end().to_string()
    }
}

/// The tokenizer folder the repo uses for the tokenizer tests.
fn tokenizer_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/qwen4-tokenizer")
}

/// Encodes `body` the way serve encodes a prompt without plain spans or cuts: one special segment.
fn encode_body(body: &str) -> Vec<i32> {
    let mut counter = Tokenizer::load(tokenizer_dir()).expect("the tokenizer loads");
    counter
        .encode([(body, true)].into_iter())
        .iter()
        .map(|&id| id as i32)
        .collect()
}

fn prompt_cmd(body: &str) -> Vec<u8> {
    let mut command = format!("PROMPT {}\n", body.len()).into_bytes();
    command.extend_from_slice(body.as_bytes());
    command
}

#[test]
fn serve_answers_a_refused_grammar_with_err_and_the_next_request_works() {
    let body = "hola mundo";
    let input = encode_body(body);
    let n = input.len();
    let mut fake = SFake {
        error: String::new(),
        refusal: "the grammar kind is not one I know".to_string(),
        ends: 0,
        emit: vec![100, 101, 102],
        emit_next: 0,
        pos: 0,
        violation: None,
    };
    let (cmd_tx, cmd_rx) = mpsc::channel::<Vec<u8>>();
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
    let (api, _ptr) = sfake_api(&mut fake);
    let engine = SendEngine(Engine::new(api));
    let handle = std::thread::spawn(move || {
        let engine = engine;
        let mut tokenizer = Tokenizer::load(tokenizer_dir()).expect("the tokenizer loads");
        serve_engine(
            &engine.0,
            &mut tokenizer,
            ChanReader { rx: cmd_rx, buf: Vec::new(), closed: false },
            ChanWriter { tx: out_tx, buf: Vec::new() },
            4096,
            &[EOS],
            false,
        )
    });
    let mut lines = Lines { rx: out_rx, acc: Vec::new() };

    // The start lines, then the prompt.
    assert_eq!(lines.next(), "INFO context=4096 batch_slots=1 engine=dsh-e5 more_grammar=1");
    assert_eq!(lines.next(), "READY 4096 stop");
    cmd_tx.send(prompt_cmd(body)).expect("the prompt goes through");
    assert_eq!(lines.next(), format!("PROMPT 1 {n}"));

    // The refused grammar: ERR grammar with the Guard's text, and no run at all.
    cmd_tx
        .send(b"BGEN 0 4 grammar={\"kind\":\"bogus\"} #1\n".to_vec())
        .expect("the command goes through");
    assert_eq!(lines.next(), "ERR grammar: the grammar kind is not one I know");
    assert_eq!(fake.ends, 0, "a refused Guard was never taken, so there is no end");

    // The next request works: the Guard begins and answers off, the run goes without grammar calls, and the
    // Guard is dropped after it.
    cmd_tx
        .send(b"BGEN 0 4 grammar={\"kind\":\"tools\"} #1\n".to_vec())
        .expect("the command goes through");
    assert_eq!(lines.next(), format!("RESUME 0 {n} 4"));
    let read = lines.next();
    assert!(read.starts_with(&format!("DONE 0 {n} ")), "the read's DONE line: {read}");
    assert!(read.contains(" length "), "the read ends at the run's end: {read}");
    assert_eq!(lines.next(), "BADM 0 2");
    assert_eq!(lines.next(), "BT 0 100");
    assert_eq!(lines.next(), "BT 0 101");
    assert_eq!(lines.next(), "BT 0 102");
    assert_eq!(lines.next(), "BT 0 100");
    let done = lines.next();
    assert!(done.starts_with("BDONE 0 4 length "), "the run ends at max_new: {done}");
    assert!(done.ends_with(" 0 0 4 0 0 0 0"), "no drafts, four single-row windows: {done}");

    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle.join().expect("the serve thread joins").expect("serve ends well");
    // The Guard goes after every run, also after an error or a cancel: the join above proves the serve thread
    // is through it, so the end is counted here and not right after the BDONE line (the run and the end are
    // two steps on the serve thread, and the line only proves the first).
    assert_eq!(fake.ends, 1, "the Guard went after the run");
    assert!(fake.violation.is_none(), "{}", fake.violation.take().unwrap_or_default());
}