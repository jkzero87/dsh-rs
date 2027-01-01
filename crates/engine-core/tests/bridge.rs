//! The checks of the bridge, all against one fake E5Api written in Rust: the call sequence `generate` makes for
//! a twelve-token input, the text of a decode that fails, the comparison line e5_main writes for a request whose
//! third token differs, and the agree mode's counts, windows and skips.

use engine_core::{agree_run_with, e5_main, generate, Engine, E5Api, E5Sampling};
use std::ffi::{c_char, c_void, CString};
use std::io::Write;
use std::path::Path;

/// The fake model's vocabulary: the logits ramp of the fake decode runs over it.
const VOCAB: i32 = 300;

/// One call the fake engine saw, with the fields that matter to the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    MaxWindow { slot: i32 },
    Prepare { slot: i32 },
    KvBack { slot: i32, positions: i64 },
    RoundBegin { slot: i32, running: i32 },
    Prefill { slot: i32, tokens: Vec<i32>, pos: i64, rows_after: i64, total: i32, more: bool },
    EndPrompt { slot: i32 },
    Decode { slot: i32, tokens: Vec<i32>, pos: i64, logits: bool, own_drafts: bool },
    Kept { slot: i32, rows: i32 },
    Draft { slot: i32, anchor: i32, pos: i64, want: i32 },
    KvTrim { slot: i32, positions: i64 },
    TrimKv { slot: i32, keep: i64 },
    KvRoomTake { slot: i32 },
    ImageEncode { slot: i32 },
    ImageRows { cap: i64 },
    ImagesDone { slot: i32 },
    PrefillImage { slot: i32, pos: i64, n_rows: i32, width: i32, nx: i32, ny: i32 },
}

/// The fake engine: records every call, answers max_window with its own number, hands one token per row from
/// `emit`, encodes two rows of three floats for the image calls, and can fail decode or the image encode on
/// purpose.
struct Fake {
    calls: Vec<Call>,
    error: String,
    max_window: i32,
    fail_decode: bool,
    emit: Vec<i32>,
    emit_next: usize,
    encoded: Vec<f32>,
    fail_image_encode: bool,
}

extern "C" fn fake_max_window(ctx: *mut c_void, slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::MaxWindow { slot });
    fake.max_window
}

extern "C" fn fake_prepare(ctx: *mut c_void, slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::Prepare { slot });
    0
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
    logits: *mut f32,
    own_drafts: i32,
    _sampling: *const E5Sampling,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: tokens points at n live i32 the caller owns for the call.
    let tokens = unsafe { std::slice::from_raw_parts(tokens, n as usize) }.to_vec();
    fake.calls.push(Call::Decode {
        slot,
        tokens,
        pos,
        logits: !logits.is_null(),
        own_drafts: own_drafts != 0,
    });
    if fake.fail_decode {
        fake.error = "fake decode blew up".to_string();
        return 1;
    }
    // SAFETY: the caller gives n row_tokens slots and, when logits is not null, the vocabulary's floats.
    unsafe {
        for (index, row) in std::slice::from_raw_parts_mut(row_tokens, n as usize)
            .iter_mut()
            .enumerate()
        {
            *row = fake.emit.get(fake.emit_next + index).copied().unwrap_or(-1);
        }
        fake.emit_next += n.max(0) as usize;
        if !logits.is_null() {
            for (id, logit) in std::slice::from_raw_parts_mut(logits, VOCAB as usize)
                .iter_mut()
                .enumerate()
            {
                *logit = id as f32;
            }
        }
    }
    0
}

extern "C" fn fake_kept(ctx: *mut c_void, slot: i32, rows: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::Kept { slot, rows });
    0
}

// The fake model has no drafter: the draft call answers with no drafts, like the C side does when the session
// answers Status::NotImplemented, and own_window is never reached (there are no drafts to weigh).
extern "C" fn fake_draft(
    ctx: *mut c_void,
    slot: i32,
    anchor: i32,
    pos: i64,
    want: i32,
    _ids: *mut i32,
    _chance: *mut f32,
    _cap: i32,
    n: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::Draft { slot, anchor, pos, want });
    // SAFETY: n points at one live i32 the caller owns for the call.
    unsafe { *n = 0 };
    0
}

extern "C" fn fake_own_window(_ctx: *mut c_void, _slot: i32, _chance: *const f32, _n: i32) -> i32 {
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

// The four image calls the bridge carries: the fake encodes two rows of three floats, image_rows copies them
// out and frees them, images_done only records the call, and prefill_image records what it was given.
extern "C" fn fake_image_encode(
    ctx: *mut c_void,
    slot: i32,
    _bytes: *const u8,
    _len: i64,
    n_rows: *mut i32,
    nx: *mut i32,
    ny: *mut i32,
    width: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::ImageEncode { slot });
    if fake.fail_image_encode {
        fake.error = "fake encode blew up".to_string();
        return 1;
    }
    // SAFETY: the four counts point at one live i32 each the caller owns for the call.
    unsafe {
        *n_rows = 2;
        *nx = 1;
        *ny = 2;
        *width = 3;
    }
    fake.encoded = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    0
}

extern "C" fn fake_image_rows(ctx: *mut c_void, out: *mut f32, cap: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::ImageRows { cap });
    if cap < 0 || (cap > 0 && out.is_null()) {
        fake.error = "fake image_rows: null buffer".to_string();
        return 1;
    }
    if fake.encoded.len() as i64 > cap {
        fake.error = "the buffer is smaller than the rows".to_string();
        return 1;
    }
    // SAFETY: out points at cap live floats the caller owns for the call.
    unsafe {
        std::ptr::copy_nonoverlapping(fake.encoded.as_ptr(), out, fake.encoded.len());
    }
    fake.encoded.clear(); // the rows are out: the fake frees them
    0
}

extern "C" fn fake_images_done(ctx: *mut c_void, slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::ImagesDone { slot });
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

// The three state calls the bridge carries: generate never makes them (a single run takes no snapshot), so the
// stubs answer with nothing for the checks in this file; tests/conversation.rs gives them their own fake.
extern "C" fn fake_state_bytes(_ctx: *mut c_void, _slot: i32) -> i64 {
    0
}

extern "C" fn fake_state_save(_ctx: *mut c_void, _slot: i32, _pos: i64, _buf: *mut u8, _cap: i64, _len: *mut i64) -> i32 {
    0
}

extern "C" fn fake_state_restore(_ctx: *mut c_void, _slot: i32, _pos: i64, _buf: *const u8, _len: i64) -> i32 {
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
fn fake_api(fake: &mut Fake) -> (E5Api, *mut Fake) {
    // The test owns the Fake; the api points at it and the test keeps it alive for the call.
    let ptr = fake as *mut Fake;
    let api = E5Api {
        ctx: ptr as *mut c_void,
        n_sessions: 4,
        n_vocab: VOCAB,
        max_context: 4096,
        max_window: Some(fake_max_window),
        prepare: Some(fake_prepare),
        kv_back: Some(fake_kv_back),
        prefill: Some(fake_prefill),
        end_prompt: Some(fake_end_prompt),
        decode: Some(fake_decode),
        kept: Some(fake_kept),
        draft: Some(fake_draft),
        own_window: Some(fake_own_window),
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
        image_encode: Some(fake_image_encode),
        image_rows: Some(fake_image_rows),
        images_done: Some(fake_images_done),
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

fn fake_with(emit: Vec<i32>, fail_decode: bool) -> Fake {
    Fake {
        calls: Vec::new(),
        error: String::new(),
        max_window: 21,
        fail_decode,
        emit,
        emit_next: 0,
        encoded: Vec::new(),
        fail_image_encode: false,
    }
}

#[test]
fn generate_sends_the_right_calls_for_a_twelve_token_input() {
    // The one-row window over the last token hands back 15, so the first pick is 15; the one-token windows
    // hand back 16 and 17.
    let mut fake = fake_with(vec![15, 16, 17], false);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let input: Vec<i32> = (1..=12).collect();
    let made = generate(&engine, 0, &input, 3).expect("the fake engine serves");
    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    let calls = unsafe { &(*ptr).calls };
    // The full list of calls, in the order Basalt's scheduler runs one request: max_window, then kv_back of
    // n + w, trim_kv of n + 4096, kv_trim of n + w and kv_room_take; the prefill of the first eleven tokens;
    // end_prompt; then the three windows, each one preceded by kv_back of pos + 1 - the second and third also by
    // round_begin(1) - and followed by kept, and the draft of the next window's rows after every kept but the
    // last one (the fake model has no drafter, so it offers no drafts); and kv_trim(0) after the last token.
    assert_eq!(
        calls,
        &vec![
            Call::MaxWindow { slot: 0 },
            Call::KvBack {
                slot: 0,
                positions: 12 + 21
            },
            Call::TrimKv {
                slot: 0,
                keep: 12 + 4096
            },
            Call::KvTrim {
                slot: 0,
                positions: 12 + 21
            },
            Call::KvRoomTake { slot: 0 },
            Call::Prefill {
                slot: 0,
                tokens: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
                pos: 0,
                rows_after: 0,
                total: 11,
                more: false
            },
            Call::EndPrompt { slot: 0 },
            Call::KvBack { slot: 0, positions: 12 },
            Call::Decode {
                slot: 0,
                tokens: vec![12],
                pos: 11,
                logits: true,
                own_drafts: false
            },
            Call::Kept { slot: 0, rows: 1 },
            Call::Draft {
                slot: 0,
                anchor: 15,
                pos: 12,
                want: 20
            },
            Call::KvBack { slot: 0, positions: 13 },
            Call::RoundBegin { slot: 0, running: 1 },
            Call::Decode {
                slot: 0,
                tokens: vec![15],
                pos: 12,
                logits: false,
                own_drafts: false
            },
            Call::Kept { slot: 0, rows: 1 },
            Call::Draft {
                slot: 0,
                anchor: 16,
                pos: 13,
                want: 20
            },
            Call::KvBack { slot: 0, positions: 14 },
            Call::RoundBegin { slot: 0, running: 1 },
            Call::Decode {
                slot: 0,
                tokens: vec![16],
                pos: 13,
                logits: false,
                own_drafts: false
            },
            Call::Kept { slot: 0, rows: 1 },
            Call::KvTrim { slot: 0, positions: 0 },
        ]
    );
    assert_eq!(made.tokens, vec![15, 16, 17]);
    // The logits ramp runs over the vocabulary, so the top 20 are the highest ids, highest first.
    assert_eq!(made.top20, (280..=299).rev().collect::<Vec<i32>>());
}

#[test]
fn an_error_from_decode_comes_back_with_its_text() {
    let mut fake = fake_with(vec![0], true);
    let (api, _ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let input: Vec<i32> = (1..=12).collect();
    let error = generate(&engine, 0, &input, 3).expect_err("the fake decode fails");
    assert_eq!(error, "fake decode blew up");
}

#[test]
fn e5_main_writes_the_comparison_line_for_a_third_token_that_differs() {
    // The name carries the nanoseconds of the clock, so a folder left by an
    // old run never collides, and the folder is removed when the test ends,
    // also when it fails.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("e5-bridge-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the temp dir");
    struct TempFolder(std::path::PathBuf);
    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _folder = TempFolder(dir.clone());
    let requests = dir.join("requests.jsonl");
    let out = dir.join("out.jsonl");
    std::fs::write(
        &requests,
        "{\"name\": \"r1\", \"input\": [1, 2, 3], \"output\": [10, 20, 30]}\n",
    )
    .expect("the requests file");

    // Input of three tokens: prefill reads the first two, the one-row window over the last hands back 10, then
    // the one-token windows hand back 20 and 31: the run is [10, 20, 31], two tokens equal from the start and
    // the third different.
    let mut fake = fake_with(vec![10, 20, 31], false);
    let (api, _ptr) = fake_api(&mut fake);

    std::env::set_var("E5_REQUESTS", &requests);
    std::env::set_var("E5_NAMES", "r1");
    std::env::set_var("E5_OUT", &out);
    // SAFETY: api is this test's E5Api and its ctx points at the Fake it owns.
    let code = unsafe { e5_main(&api as *const E5Api) };
    std::env::remove_var("E5_REQUESTS");
    std::env::remove_var("E5_NAMES");
    std::env::remove_var("E5_OUT");
    assert_eq!(code, 0);

    let text = std::fs::read_to_string(&out).expect("the output file");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1);
    let value: serde_json::Value = serde_json::from_str(lines[0]).expect("the line is JSON");
    assert_eq!(value["name"], serde_json::json!("r1"));
    assert_eq!(value["equal"], serde_json::json!(2));
    assert_eq!(value["total"], serde_json::json!(3));
    assert_eq!(value["first_diff"], serde_json::json!(2));
    assert_eq!(value["output"], serde_json::json!([10, 20, 31]));
    assert_eq!(value["top20"].as_array().map(|a| a.len()), Some(20));
    assert!(value["prompt_ms"].is_number());
    assert!(value["decode_ms"].is_number());
}

#[test]
fn encode_image_returns_the_rows_and_calls_images_done_once() {
    let mut fake = fake_with(vec![], false);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let made = engine
        .encode_image(0, &[0x01, 0x02, 0x03, 0x04])
        .expect("the fake engine serves the image");
    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    let calls = unsafe { &(*ptr).calls };
    assert_eq!(
        calls,
        &vec![
            Call::ImageEncode { slot: 0 },
            Call::ImageRows { cap: 6 },
            Call::ImagesDone { slot: 0 },
        ]
    );
    assert_eq!(made.n_rows, 2);
    assert_eq!(made.nx, 1);
    assert_eq!(made.ny, 2);
    assert_eq!(made.width, 3);
    assert_eq!(made.rows, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
}

#[test]
fn when_image_encode_fails_images_done_is_still_called_and_the_error_is_its_text() {
    let mut fake = fake_with(vec![], false);
    fake.fail_image_encode = true;
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let error = engine
        .encode_image(0, &[0x01, 0x02])
        .expect_err("the fake encode fails");
    assert_eq!(error, "fake encode blew up");
    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    let calls = unsafe { &(*ptr).calls };
    assert_eq!(
        calls,
        &vec![Call::ImageEncode { slot: 0 }, Call::ImagesDone { slot: 0 }]
    );
}

/// One agree sequence: session, ids and spans.
type AgreeRequest = (&'static str, Vec<i32>, Vec<(i64, i64)>);

/// The agree sequences of one test: session, ids and spans, written to `path` as the jsonl capture reads.
fn write_agree_requests(path: &Path, sequences: &[AgreeRequest]) {
    let mut file = std::fs::File::create(path).unwrap();
    for (session, ids, spans) in sequences {
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        let spans: Vec<String> = spans.iter().map(|(s, e)| format!("[{s}, {e}]")).collect();
        writeln!(
            file,
            "{{\"session\": \"{session}\", \"kind\": \"agent\", \"ids\": [{}], \"spans\": [{}]}}",
            ids.join(", "),
            spans.join(", ")
        )
        .unwrap();
    }
}

/// A fresh scratch folder for one agree test, emptied first.
fn agree_scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The agree run of one test: the fake with the given picks, the requests file and the out path; the calls the
/// fake saw and the lines of the out file.
fn agree_run(emit: Vec<i32>, sequences: &[AgreeRequest], scratch: &str) -> (Vec<Call>, String) {
    let mut fake = fake_with(emit, false);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let dir = agree_scratch(scratch);
    let requests = dir.join("requests.jsonl");
    let out = dir.join("out.jsonl");
    write_agree_requests(&requests, sequences);
    agree_run_with(&engine, &requests, &out).expect("the fake engine serves the agree run");
    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    let calls = unsafe { (*ptr).calls.clone() };
    let lines = std::fs::read_to_string(&out).unwrap();
    (calls, lines)
}

/// One thousand region tokens after a seven-hundred-token prefix: the ids run 1..=1700, so the token at index
/// v is v + 1, and the region [700, 1700) is 1000 tokens wide.
fn agree_ids() -> Vec<i32> {
    (1..=1700).collect()
}

#[test]
fn agree_counts_a_pick_equal_to_the_next_token_and_a_shift_would_miss() {
    // The picks the fake hands over equal the region token one step ahead (emit[k] = ids[701 + k] = 702 + k),
    // so the right comparison counts every one of the 999 predictions that land inside the region; a
    // comparison one step off (against ids[700 + k] instead) would find no match at all, and this test would
    // fail on the equal count.
    let emit: Vec<i32> = (702..=1700).chain(std::iter::once(42)).collect();
    let ids = agree_ids();
    let (calls, lines) = agree_run(
        emit,
        &[("agree-one", ids, vec![(700, 1700)])],
        "engine-core-agree-equal",
    );
    assert_eq!(
        lines,
        "{\"session\": \"agree-one\", \"start\": 700, \"total\": 999, \"equal\": 999}\n"
    );
    // The region runs 125 windows of 8 rows: the first window follows the prefill and end_prompt, every later
    // window follows a round_begin, and the last window is kept whole.
    let decodes = calls.iter().filter(|c| matches!(c, Call::Decode { .. })).count();
    let rounds = calls.iter().filter(|c| matches!(c, Call::RoundBegin { .. })).count();
    assert_eq!(decodes, 125);
    assert_eq!(rounds, 124);
}

#[test]
fn agree_windows_carry_the_text_tokens_in_order() {
    let emit: Vec<i32> = vec![-1; 1000];
    let ids = agree_ids();
    let (calls, _lines) = agree_run(
        emit,
        &[("agree-two", ids.clone(), vec![(700, 1700)])],
        "engine-core-agree-text",
    );
    // The preamble: prepare and max_window once, then the room for everything the run consumes plus the window
    // (1700 + 21), the slot cut to it, the experts taking the room; the prefill of the whole prefix at pos 0
    // and end_prompt closing it.
    assert_eq!(calls[0], Call::Prepare { slot: 0 });
    assert_eq!(calls[1], Call::MaxWindow { slot: 0 });
    assert_eq!(calls[2], Call::KvBack { slot: 0, positions: 1721 });
    assert_eq!(calls[3], Call::KvTrim { slot: 0, positions: 1721 });
    assert_eq!(calls[4], Call::KvRoomTake { slot: 0 });
    assert_eq!(
        calls[5],
        Call::Prefill { slot: 0, tokens: ids[..700].to_vec(), pos: 0, rows_after: 0, total: 700, more: false }
    );
    assert_eq!(calls[6], Call::EndPrompt { slot: 0 });
    // Every window carries the text's own tokens at its own position: window j holds ids[700 + 8j .. 700 + 8j
    // + 8] at pos 700 + 8j, with no logits and no own drafts; the picks never come back into a window.
    let mut pos = 700i64;
    let mut windows = 0;
    for call in &calls[7..calls.len() - 1] {
        if let Call::Decode { tokens, pos: at, logits, own_drafts, .. } = call {
            assert_eq!(*at, pos);
            assert_eq!(tokens, &ids[pos as usize..pos as usize + 8]);
            assert!(!logits);
            assert!(!own_drafts);
            pos += 8;
            windows += 1;
        }
    }
    assert_eq!(windows, 125);
    // The slot leaves the card after the last window, as Conversation::close does.
    assert_eq!(calls[calls.len() - 1], Call::KvTrim { slot: 0, positions: 0 });
}

#[test]
fn agree_keeps_every_window_in_full() {
    let emit: Vec<i32> = vec![-1; 1000];
    let ids = agree_ids();
    let (calls, _lines) = agree_run(
        emit,
        &[("agree-three", ids, vec![(700, 1700)])],
        "engine-core-agree-kept",
    );
    // One decode_kept per window, each keeping all 8 of its rows: the model's recurrent state moves on every
    // row of the text, none is dropped.
    let kept: Vec<i32> = calls
        .iter()
        .filter_map(|c| match c {
            Call::Kept { rows, .. } => Some(*rows),
            _ => None,
        })
        .collect();
    assert_eq!(kept, vec![8; 125]);
}

#[test]
fn agree_skips_a_sequence_without_a_long_span() {
    let emit: Vec<i32> = vec![-1; 700];
    let ids = agree_ids();
    // "short" carries no span of at least 600 tokens (599): it is skipped, so it writes no line and makes no
    // engine call at all. "last" has two spans and the region is the last one that qualifies: [800, 1500),
    // 700 tokens, so 699 predictions land inside the region.
    let (calls, lines) = agree_run(
        emit,
        &[
            ("short", ids.clone(), vec![(10, 609)]),
            ("last", ids, vec![(0, 700), (800, 1500)]),
        ],
        "engine-core-agree-skip",
    );
    assert_eq!(
        lines,
        "{\"session\": \"last\", \"start\": 800, \"total\": 699, \"equal\": 0}\n"
    );
    // The skipped sequence made no prefill: the only prefill is the one of "last", which starts at 800.
    let prefills = calls.iter().filter(|c| matches!(c, Call::Prefill { .. })).count();
    assert_eq!(prefills, 1);
    // "last" runs 88 windows: 87 of 8 rows and a last one of 4, each kept in full.
    let kept: Vec<i32> = calls
        .iter()
        .filter_map(|c| match c {
            Call::Kept { rows, .. } => Some(*rows),
            _ => None,
        })
        .collect();
    assert_eq!(kept.len(), 88);
    assert_eq!(kept[..87], vec![8; 87]);
    assert_eq!(kept[87], 4);
}