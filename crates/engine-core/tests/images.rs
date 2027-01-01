//! E6b: a conversation reads images. The checks over the smallest fake E5Api of the bridge tests plus the
//! prefill_image call: the exact order and arguments of a text, image, text read, two images with a stop between
//! them, a second run that does not read the image again, the same prompt with another image of the same size,
//! every check_images error with no engine call, and no negative id ever reaching prefill or decode.

use engine_core::{
    image_mark, Conversation, Engine, Event, Finish, ImageBlock, ImageRows, RunOptions,
};
use std::ffi::{c_char, c_void, CString};

/// The fake model's vocabulary: the logits ramp of the fake decode runs over it.
const VOCAB: i32 = 300;

/// The size the fake's running state holds: every snapshot is this many bytes of a position pattern.
const STATE_BYTES: usize = 6;

/// One call the fake engine saw, with the fields that matter to the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    MaxWindow { slot: i32 },
    KvBack { slot: i32, positions: i64 },
    RoundBegin { slot: i32, running: i32 },
    Prefill { slot: i32, tokens: Vec<i32>, pos: i64, rows_after: i64, total: i32, more: bool },
    PrefillImage { slot: i32, pos: i64, n_rows: i32, width: i32, nx: i32, ny: i32 },
    StateBytes { slot: i32 },
    StateSave { slot: i32, pos: i64 },
    StateRestore { slot: i32, pos: i64 },
    EndPrompt { slot: i32 },
    Decode { slot: i32, tokens: Vec<i32>, pos: i64 },
    Kept { slot: i32, rows: i32 },
    KvTrim { slot: i32, positions: i64 },
    TrimKv { slot: i32, keep: i64 },
    KvRoomTake { slot: i32 },
}

/// The fake engine: records every call, answers max_window with its own number, hands one token per row from
/// `emit`, and keeps every state it saved by position.
struct Fake {
    calls: Vec<Call>,
    error: String,
    max_window: i32,
    emit: Vec<i32>,
    emit_next: usize,
    states: Vec<(i64, Vec<u8>)>,
}

extern "C" fn fake_max_window(ctx: *mut c_void, slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::MaxWindow { slot });
    fake.max_window
}

extern "C" fn fake_kv_back(ctx: *mut c_void, slot: i32, positions: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::KvBack { slot, positions });
    0
}

extern "C" fn fake_round_begin(ctx: *mut c_void, slot: i32, running: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::RoundBegin { slot, running });
    0
}

extern "C" fn fake_prefill(
    ctx: *mut c_void,
    slot: i32,
    tokens: *const i32,
    n: i32,
    pos: i64,
    rows_after: i64,
    total: i32,
    more: i32,
    _stop: *const i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: tokens points at n live i32 the caller owns for the call.
    let tokens = unsafe { std::slice::from_raw_parts(tokens, n as usize) }.to_vec();
    fake.calls.push(Call::Prefill {
        slot,
        tokens,
        pos,
        rows_after,
        total,
        more: more != 0,
    });
    0
}

extern "C" fn fake_prefill_image(
    ctx: *mut c_void,
    slot: i32,
    _rows: *const f32,
    n_rows: i32,
    width: i32,
    pos: i64,
    nx: i32,
    ny: i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::PrefillImage {
        slot,
        pos,
        n_rows,
        width,
        nx,
        ny,
    });
    0
}

extern "C" fn fake_state_bytes(ctx: *mut c_void, slot: i32) -> i64 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::StateBytes { slot });
    STATE_BYTES as i64
}

extern "C" fn fake_state_save(ctx: *mut c_void, slot: i32, pos: i64, buf: *mut u8, cap: i64, len: *mut i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::StateSave { slot, pos });
    if cap < STATE_BYTES as i64 {
        fake.error = format!(
            "the fake state is {} bytes, the buffer holds {}",
            STATE_BYTES, cap
        );
        return 1;
    }
    let pattern: Vec<u8> = (0..STATE_BYTES).map(|i| (pos as u8).wrapping_add(i as u8)).collect();
    // SAFETY: buf holds cap >= STATE_BYTES live bytes the caller owns for the call, and len is the caller's own.
    unsafe {
        std::slice::from_raw_parts_mut(buf, STATE_BYTES).copy_from_slice(&pattern);
        if !len.is_null() {
            *len = STATE_BYTES as i64;
        }
    }
    match fake.states.iter_mut().find(|(p, _)| *p == pos) {
        Some(entry) => entry.1 = pattern,
        None => fake.states.push((pos, pattern)),
    }
    0
}

extern "C" fn fake_state_restore(ctx: *mut c_void, slot: i32, pos: i64, buf: *const u8, len: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::StateRestore { slot, pos });
    if len != STATE_BYTES as i64 {
        fake.error = format!(
            "the fake state is {} bytes, the buffer holds {}",
            STATE_BYTES, len
        );
        return 1;
    }
    // The bytes are the caller's own: the fake only checks the size, the pattern is its own bookkeeping.
    let _ = buf;
    0
}

extern "C" fn fake_end_prompt(ctx: *mut c_void, slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::EndPrompt { slot });
    0
}

extern "C" fn fake_decode(
    ctx: *mut c_void,
    slot: i32,
    tokens: *const i32,
    n: i32,
    pos: i64,
    row_tokens: *mut i32,
    _logits: *mut f32,
    _own_drafts: i32,
    _sampling: *const engine_core::E5Sampling,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: tokens points at n live i32 the caller owns for the call.
    let tokens = unsafe { std::slice::from_raw_parts(tokens, n as usize) }.to_vec();
    fake.calls.push(Call::Decode { slot, tokens, pos });
    // SAFETY: the caller gives n row_tokens slots.
    unsafe {
        for (index, row) in std::slice::from_raw_parts_mut(row_tokens, n as usize)
            .iter_mut()
            .enumerate()
        {
            *row = fake.emit.get(fake.emit_next + index).copied().unwrap_or(-1);
        }
        fake.emit_next += n.max(0) as usize;
    }
    0
}

extern "C" fn fake_kept(ctx: *mut c_void, slot: i32, rows: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::Kept { slot, rows });
    0
}

extern "C" fn fake_kv_trim(ctx: *mut c_void, slot: i32, positions: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::KvTrim { slot, positions });
    0
}

extern "C" fn fake_trim_kv(ctx: *mut c_void, slot: i32, keep: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::TrimKv { slot, keep });
    0
}

extern "C" fn fake_kv_room_take(ctx: *mut c_void, slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::KvRoomTake { slot });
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

extern "C" fn fake_last_error(ctx: *mut c_void) -> *const c_char {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    if fake.error.is_empty() {
        return std::ptr::null();
    }
    // The text must outlive the call: a leaked copy; the test process ends soon after.
    match CString::new(fake.error.clone()) {
        Ok(text) => text.into_raw(),
        Err(_) => std::ptr::null(),
    }
}

/// The api the fake answers through, and the pointer to the fake itself.
fn fake_api(fake: &mut Fake) -> (engine_core::E5Api, *mut Fake) {
    // The test owns the Fake; the api points at it and the test keeps it alive for the call.
    let ptr = fake as *mut Fake;
    let api = engine_core::E5Api {
        ctx: ptr as *mut c_void,
        n_sessions: 4,
        n_vocab: VOCAB,
        max_context: 4096,
        max_window: Some(fake_max_window),
        prepare: None,
        kv_back: Some(fake_kv_back),
        prefill: Some(fake_prefill),
        end_prompt: Some(fake_end_prompt),
        decode: Some(fake_decode),
        kept: Some(fake_kept),
        draft: None,
        own_window: None,
        kv_trim: Some(fake_kv_trim),
        trim_kv: Some(fake_trim_kv),
        kv_room_take: Some(fake_kv_room_take),
        state_bytes: Some(fake_state_bytes),
        state_save: Some(fake_state_save),
        state_restore: Some(fake_state_restore),
        grammar_begin: None,
        grammar_end: None,
        grammar_scan: None,
        grammar_redraw: None,
        grammar_refine: None,
        round_begin: Some(fake_round_begin),
        image_encode: None,
        image_rows: None,
        images_done: None,
        prefill_image: Some(fake_prefill_image),
        last_error: Some(fake_last_error),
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

fn fake_with(emit: Vec<i32>) -> Fake {
    Fake {
        calls: Vec::new(),
        error: String::new(),
        max_window: 21,
        emit,
        emit_next: 0,
        states: Vec::new(),
    }
}

/// One image's rows: `n_rows` rows of width 2, a grid one cell across and `n_rows` down.
fn rows_of(n_rows: i32) -> ImageRows {
    ImageRows {
        n_rows,
        nx: 1,
        ny: n_rows,
        width: 2,
        rows: vec![1.0; n_rows as usize * 2],
    }
}

/// The mark the tests feed: negative by construction, the same bytes give the same mark.
fn mark(word: &[u8]) -> i32 {
    let value = image_mark(word);
    assert!(value < 0, "the mark of {word:?} must be negative, got {value}");
    value
}

/// Runs `input` on `conv` with these stops and images, no eos and no cancel.
fn run_images(
    conv: &mut Conversation,
    engine: &Engine,
    input: &[i32],
    stops: &[i64],
    images: &[ImageBlock<'_>],
    max_new: usize,
) -> Result<engine_core::Run, String> {
    conv.run(
        engine,
        input,
        RunOptions {
            stops,
            images,
            max_new,
            eos: &[],
            cancel: None,
            top20: false,
            drafts: false,
            grammar: false,
            sampling: None,
            log_windows: false,
        },
        &mut |_event: Event| {},
    )
}

#[test]
fn the_mark_of_the_same_bytes_is_the_same_negative_id() {
    // Same bytes, same mark; different bytes mark differently; the mark is never 0 or positive.
    let first = image_mark(b"the same bytes");
    assert_eq!(first, image_mark(b"the same bytes"));
    assert!(first < 0, "the mark must be negative, got {first}");
    let other = image_mark(b"other bytes");
    assert_ne!(first, other);
    assert!(other < 0, "the mark must be negative, got {other}");
    // The empty input still marks, negative like every other mark.
    let empty = image_mark(b"");
    assert!(empty < 0, "the mark of no bytes must be negative, got {empty}");
}

#[test]
fn text_image_text_reads_the_exact_calls_in_order() {
    let ma = mark(b"first image");
    let rows = rows_of(2);
    let input = vec![10, 11, 12, ma, ma, 13, 14, 15];
    let images = [ImageBlock { at: 3, rows: &rows }];
    let mut fake = fake_with(vec![100]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);

    let run = run_images(&mut conv, &engine, &input, &[], &images, 1).expect("the fake engine serves");
    assert_eq!(run.resumed_at, 0);
    assert_eq!(run.tokens, vec![100]);
    assert_eq!(run.finish, Finish::Length);

    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    let calls = unsafe { &(*ptr).calls };
    assert_eq!(
        calls,
        &vec![
            Call::MaxWindow { slot: 0 },
            Call::KvBack { slot: 0, positions: 29 },
            Call::TrimKv { slot: 0, keep: 4104 },
            Call::KvTrim { slot: 0, positions: 29 },
            Call::KvRoomTake { slot: 0 },
            // The text before the image: [0, 3) at 0, total 7 (all but the last token), another part follows.
            Call::Prefill {
                slot: 0,
                tokens: vec![10, 11, 12],
                pos: 0,
                rows_after: 0,
                total: 7,
                more: true
            },
            // The image whole at its position: 2 rows of width 2, the grid encode_image would give.
            Call::PrefillImage {
                slot: 0,
                pos: 3,
                n_rows: 2,
                width: 2,
                nx: 1,
                ny: 2
            },
            // The text after the image: [5, 7) at 5, total 2, no part follows (the last token is text).
            Call::Prefill {
                slot: 0,
                tokens: vec![13, 14],
                pos: 5,
                rows_after: 0,
                total: 2,
                more: false
            },
            Call::EndPrompt { slot: 0 },
            Call::KvBack { slot: 0, positions: 8 },
            Call::Decode { slot: 0, tokens: vec![15], pos: 7 },
            Call::Kept { slot: 0, rows: 1 },
        ]
    );
}

#[test]
fn two_images_with_a_stop_between_them_take_a_snapshot_at_the_stop() {
    let m1 = mark(b"first image");
    let m2 = mark(b"second image");
    let rows1 = rows_of(2);
    let rows2 = rows_of(2);
    // The first image at 2 (positions 2 and 3), the stop at 4, the second image at 6 (positions 6 and 7).
    let input = vec![1, 2, m1, m1, 3, 4, m2, m2, 5];
    let images = [
        ImageBlock { at: 2, rows: &rows1 },
        ImageBlock { at: 6, rows: &rows2 },
    ];
    let mut fake = fake_with(vec![100]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);

    let run = run_images(&mut conv, &engine, &input, &[4], &images, 1).expect("the fake engine serves");
    assert_eq!(run.resumed_at, 0);
    // The snapshot at the stop: the read ends there and the state goes there.
    assert_eq!(
        conv.snapshots().iter().map(|s| s.pos).collect::<Vec<i64>>(),
        vec![4]
    );

    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    let calls = unsafe { &(*ptr).calls };
    let shapes: Vec<String> = calls
        .iter()
        .map(|call| match call {
            Call::Prefill { tokens, pos, total, more, .. } => format!(
                "prefill {tokens:?} at {pos} total {total} more {more}"
            ),
            Call::PrefillImage { pos, n_rows, .. } => format!("prefill_image at {pos} ({n_rows} rows)"),
            Call::StateSave { pos, .. } => format!("state_save at {pos}"),
            Call::EndPrompt { .. } => "end_prompt".to_string(),
            _ => "other".to_string(),
        })
        .collect();
    assert_eq!(
        shapes,
        vec![
            "other", "other", "other", "other", "other",
            "prefill [1, 2] at 0 total 8 more true",
            "prefill_image at 2 (2 rows)",
            "other",
            "state_save at 4",
            "prefill [3, 4] at 4 total 4 more true",
            "prefill_image at 6 (2 rows)",
            "end_prompt",
            "other", "other", "other",
        ]
    );
}

#[test]
fn a_second_run_adding_text_after_the_image_does_not_read_it_again() {
    let ma = mark(b"first image");
    let rows = rows_of(2);
    let input = vec![10, 11, ma, ma, 20, 21];
    let images = [ImageBlock { at: 2, rows: &rows }];
    let mut fake = fake_with(vec![100, 101]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);

    let first = run_images(&mut conv, &engine, &input, &[], &images, 1).expect("the first run serves");
    assert_eq!(first.resumed_at, 0);
    // live is the input: the one generated token was never fed.
    assert_eq!(conv.live(), input.as_slice());

    // The second run adds text after the image: it resumes at live.len(), past the image, and reads nothing.
    let mut input2 = input.clone();
    input2.push(201);
    unsafe {
        (*ptr).calls.clear();
    }
    let second = run_images(&mut conv, &engine, &input2, &[], &images, 1).expect("the second run serves");
    assert_eq!(second.resumed_at, 6);
    let calls = unsafe { &(*ptr).calls };
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::Prefill { .. } | Call::PrefillImage { .. })),
        "the image and its text must not be read again, got {calls:?}"
    );
    assert!(calls.iter().any(|call| matches!(call, Call::EndPrompt { .. })));
}

#[test]
fn the_same_prompt_with_another_image_of_the_same_size_resumes_before_the_image_and_reads_it() {
    let ma = mark(b"first image");
    let mb = mark(b"second image");
    assert_ne!(ma, mb, "two images of different bytes must mark differently");
    let rows_a = rows_of(2);
    let rows_b = rows_of(2);
    let input = vec![10, 11, ma, ma, 20, 21];
    let images_a = [ImageBlock { at: 2, rows: &rows_a }];
    let images_b = [ImageBlock { at: 2, rows: &rows_b }];
    let mut fake = fake_with(vec![100, 101]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);

    // The first run stops before the image, so the snapshot at 2 holds.
    let first = run_images(&mut conv, &engine, &input, &[2], &images_a, 1).expect("the first run serves");
    assert_eq!(first.resumed_at, 0);
    assert_eq!(conv.live(), input.as_slice());
    assert_eq!(
        conv.snapshots().iter().map(|s| s.pos).collect::<Vec<i64>>(),
        vec![2]
    );

    // The second run: the same prompt with another image of the same size plus text. The marks differ at 2, so
    // the common prefix ends there and the snapshot at 2 holds: the run resumes before the image and reads it.
    let input2 = vec![10, 11, mb, mb, 20, 21, 22];
    unsafe {
        (*ptr).calls.clear();
    }
    let second = run_images(&mut conv, &engine, &input2, &[], &images_b, 1).expect("the second run serves");
    assert_eq!(second.resumed_at, 2);
    let calls = unsafe { &(*ptr).calls };
    assert!(
        calls.iter().any(|call| matches!(
            call,
            Call::PrefillImage { pos: 2, n_rows: 2, .. }
        )),
        "the second run must read the image at 2, got {calls:?}"
    );
    assert!(
        calls.iter().any(|call| matches!(call, Call::StateRestore { pos: 2, .. })),
        "the snapshot at 2 must be restored, got {calls:?}"
    );
    assert!(
        !calls.iter().any(|call| matches!(
            call,
            Call::Prefill { tokens, .. } if tokens == &vec![10, 11]
        )),
        "the text before the image must not be read again, got {calls:?}"
    );
}

#[test]
fn every_check_error_comes_back_with_no_engine_call() {
    let m = mark(b"an image");
    // (a) an image with no rows.
    let mut fake = fake_with(vec![100]);
    let (api, _ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);
    let empty = rows_of(0);
    let error = run_images(
        &mut conv,
        &engine,
        &[1, 2, 3, 4, 5],
        &[],
        &[ImageBlock { at: 2, rows: &empty }],
        1,
    )
    .expect_err("an image with no rows is an error");
    assert!(error.contains("has no rows"), "{error}");
    assert!(unsafe { &(*_ptr).calls }.is_empty(), "no engine call may come");

    // (b) an image that ends past the last input token.
    let mut fake = fake_with(vec![100]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);
    let rows = rows_of(2);
    let error = run_images(
        &mut conv,
        &engine,
        &[1, 2, 3, 4],
        &[],
        &[ImageBlock { at: 2, rows: &rows }],
        1,
    )
    .expect_err("an image ending past the last token is an error");
    assert!(error.contains("past the last input token"), "{error}");
    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    assert!(unsafe { &(*ptr).calls }.is_empty(), "no engine call may come");

    // (c) an image that starts before the previous one ends.
    let mut fake = fake_with(vec![100]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);
    let wide = rows_of(3);
    let narrow = rows_of(2);
    let error = run_images(
        &mut conv,
        &engine,
        &[1, 2, m, m, m, 5, 6],
        &[],
        &[
            ImageBlock { at: 2, rows: &wide },
            ImageBlock { at: 4, rows: &narrow },
        ],
        1,
    )
    .expect_err("an image starting before the previous ends is an error");
    assert!(error.contains("before the previous image"), "{error}");
    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    assert!(unsafe { &(*ptr).calls }.is_empty(), "no engine call may come");

    // (d) a position of an image that is not negative.
    let mut fake = fake_with(vec![100]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);
    let error = run_images(
        &mut conv,
        &engine,
        &[1, 2, 5, 7, 9, 11],
        &[],
        &[ImageBlock { at: 2, rows: &rows }],
        1,
    )
    .expect_err("an image position that is not negative is an error");
    assert!(error.contains("holds the id"), "{error}");
    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    assert!(unsafe { &(*ptr).calls }.is_empty(), "no engine call may come");

    // (e) a negative id outside every image.
    let mut fake = fake_with(vec![100]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);
    let error = run_images(
        &mut conv,
        &engine,
        &[1, -7, m, m, 5],
        &[],
        &[ImageBlock { at: 2, rows: &rows }],
        1,
    )
    .expect_err("a negative id outside every image is an error");
    assert!(error.contains("outside every image"), "{error}");
    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    assert!(unsafe { &(*ptr).calls }.is_empty(), "no engine call may come");

    // (f) a stop that falls strictly inside an image.
    let mut fake = fake_with(vec![100]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);
    let error = run_images(
        &mut conv,
        &engine,
        &[1, 2, m, m, 5, 6],
        &[3],
        &[ImageBlock { at: 2, rows: &rows }],
        1,
    )
    .expect_err("a stop strictly inside an image is an error");
    assert!(error.contains("strictly inside the image"), "{error}");
    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    assert!(unsafe { &(*ptr).calls }.is_empty(), "no engine call may come");
}

#[test]
fn no_prefill_or_decode_call_receives_a_negative_id() {
    let ma = mark(b"first image");
    let mb = mark(b"second image");
    let rows1 = rows_of(2);
    let rows2 = rows_of(2);
    let input = vec![10, 11, ma, ma, 12, mb, mb, 13];
    let images = [
        ImageBlock { at: 2, rows: &rows1 },
        ImageBlock { at: 5, rows: &rows2 },
    ];
    let mut fake = fake_with(vec![100]);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let mut conv = Conversation::new(0);

    let run = run_images(&mut conv, &engine, &input, &[4], &images, 2).expect("the fake engine serves");
    assert_eq!(run.tokens.len(), 2);

    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    let calls = unsafe { &(*ptr).calls };
    for call in calls {
        match call {
            Call::Prefill { tokens, .. } => {
                assert!(
                    tokens.iter().all(|&id| id >= 0),
                    "a prefill received a negative id: {tokens:?}"
                );
            }
            Call::Decode { tokens, .. } => {
                assert!(
                    tokens.iter().all(|&id| id >= 0),
                    "a decode received a negative id: {tokens:?}"
                );
            }
            _ => {}
        }
    }
}