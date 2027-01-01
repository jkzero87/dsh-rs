//! The capture tests with the crate's fake engine: the fp8 conversion (0, 1.0, -1.0, 448, 1000 to 448, the
//! smallest value, a tie to even), a two-sequence capture whose .npy header and index are right (shortest first,
//! ids and spans cut), the resume after the first sequence and a wrong position as an error. The fake feeds the
//! drafter's rows itself: every prefill of n tokens appends n rows of 2048 ones at the prefill's pos (or one
//! after it when wrong_pos is set), and capture_rows hands them out and clears them.

use std::ffi::{c_char, c_void, CString};
use std::io::Write;
use std::path::Path;

use engine_core::{fp8_e4m3, run_with, Engine, E5Api};

/// The draft model's row width.
const WIDTH: i32 = 2048;

/// The fake: the error text, every prefill's (pos, n), the drafter's rows waiting for capture_rows (the rows and
/// the position of their first one), whether the rows come at the position after the prefill's, and the counts of
/// prepares and of hook installs.
struct Fake {
    error: String,
    prefills: Vec<(i64, usize)>,
    rows: Vec<f32>,
    rows_pos: i64,
    wrong_pos: bool,
    prepared: usize,
    captured_on: usize,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            error: String::new(),
            prefills: Vec::new(),
            rows: Vec::new(),
            rows_pos: 0,
            wrong_pos: false,
            prepared: 0,
            captured_on: 0,
        }
    }
}

extern "C" fn fake_max_window(_ctx: *mut c_void, _slot: i32) -> i32 {
    WIDTH
}

extern "C" fn fake_prepare(ctx: *mut c_void, _slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.prepared += 1;
    0
}

extern "C" fn fake_kv_back(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn fake_kv_trim(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn fake_kv_room_take(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn fake_prefill(
    ctx: *mut c_void,
    _slot: i32,
    _tokens: *const i32,
    n: i32,
    pos: i64,
    _rows_after: i64,
    _total: i32,
    _more: i32,
    _stop: *const i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.prefills.push((pos, n as usize));
    // The drafter's rows of this piece: n rows of WIDTH ones, at pos (or the position after it when wrong_pos).
    if fake.rows.is_empty() {
        fake.rows_pos = if fake.wrong_pos { pos + 1 } else { pos };
    }
    fake.rows
        .extend(std::iter::repeat_n(1.0f32, n as usize * WIDTH as usize));
    0
}

extern "C" fn fake_end_prompt(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn fake_capture_on(ctx: *mut c_void, on: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    if on != 0 {
        fake.captured_on += 1;
    }
    fake.rows.clear();
    fake.rows_pos = 0;
    0
}

extern "C" fn fake_capture_rows(
    ctx: *mut c_void,
    out: *mut f32,
    cap: i64,
    pos: *mut i64,
    n: *mut i32,
    width: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call; out is the caller's buffer
    // with cap floats, the rows at most as many.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    if fake.rows.is_empty() {
        fake.error = "fake: the drafter gave no rows".to_string();
        return 1;
    }
    if out.is_null() || cap < 0 {
        fake.error = "fake: null buffer".to_string();
        return 1;
    }
    let floats = fake.rows.len();
    if floats as i64 > cap {
        fake.error = format!("fake: the buffer holds {cap} floats, the rows {floats}");
        return 1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(fake.rows.as_ptr(), out, floats);
        *pos = fake.rows_pos;
        *n = (floats / WIDTH as usize) as i32;
        *width = WIDTH;
    }
    fake.rows.clear();
    0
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
fn fake_api(fake: &mut Fake) -> E5Api {
    // The test owns the Fake; the api points at it and the test keeps it alive for the call.
    let ptr = fake as *mut Fake;
    E5Api {
        ctx: ptr as *mut c_void,
        n_sessions: 1,
        n_vocab: 4096,
        max_context: 8192,
        max_window: Some(fake_max_window),
        prepare: Some(fake_prepare),
        kv_back: Some(fake_kv_back),
        prefill: Some(fake_prefill),
        end_prompt: Some(fake_end_prompt),
        decode: None,
        kept: None,
        draft: None,
        own_window: None,
        kv_trim: Some(fake_kv_trim),
        trim_kv: None,
        kv_room_take: Some(fake_kv_room_take),
        state_bytes: None,
        state_save: None,
        state_restore: None,
        grammar_begin: None,
        grammar_end: None,
        grammar_scan: None,
        grammar_redraw: None,
        grammar_refine: None,
        round_begin: None,
        image_encode: None,
        image_rows: None,
        images_done: None,
        prefill_image: None,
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
    }
}

/// One request line: session, kind, the ids count, the first id and the spans.
type Request = (&'static str, &'static str, usize, i32, Vec<(i64, i64)>);

/// The requests jsonl, one line per request.
fn write_requests(path: &Path, sequences: &[Request]) {
    let mut file = std::fs::File::create(path).unwrap();
    for (session, kind, count, first_id, spans) in sequences {
        let ids: Vec<String> = (*first_id..*first_id + *count as i32)
            .map(|id| id.to_string())
            .collect();
        let spans: Vec<String> = spans.iter().map(|(s, e)| format!("[{s}, {e}]")).collect();
        writeln!(
            file,
            "{{\"session\": \"{session}\", \"kind\": \"{kind}\", \"ids\": [{}], \"spans\": [{}]}}",
            ids.join(", "),
            spans.join(", ")
        )
        .unwrap();
    }
}

/// The .npy v1.0 header a [tokens, width] C-order uint8 array carries, as numpy writes it.
fn expected_header(tokens: usize, width: usize) -> Vec<u8> {
    let dict = format!("{{'descr': '|u1', 'fortran_order': False, 'shape': ({tokens}, {width}), }}");
    let pad = (64 - ((10 + dict.len() + 1) % 64)) % 64;
    let hlen = dict.len() + 1 + pad;
    let mut header = b"\x93NUMPY".to_vec();
    header.push(1);
    header.push(0);
    header.extend_from_slice(&(hlen as u16).to_le_bytes());
    header.extend_from_slice(dict.as_bytes());
    header.extend(std::iter::repeat_n(b' ', pad));
    header.push(b'\n');
    header
}

/// A fresh scratch folder, emptied first.
fn scratch_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn fp8_e4m3_rounds_clamps_and_ties() {
    assert_eq!(fp8_e4m3(0.0), 0x00);
    assert_eq!(fp8_e4m3(-0.0), 0x80);
    assert_eq!(fp8_e4m3(1.0), 0x38);
    assert_eq!(fp8_e4m3(-1.0), 0xb8);
    assert_eq!(fp8_e4m3(448.0), 0x7e);
    assert_eq!(fp8_e4m3(-448.0), 0xfe);
    // past 448 clamps to 448; the fn flavour has no infinities, and NaN is 0x7f.
    assert_eq!(fp8_e4m3(1000.0), 0x7e);
    assert_eq!(fp8_e4m3(-1000.0), 0xfe);
    assert_eq!(fp8_e4m3(f32::INFINITY), 0x7e);
    assert_eq!(fp8_e4m3(f32::NEG_INFINITY), 0xfe);
    assert_eq!(fp8_e4m3(f32::NAN), 0x7f);
    // the smallest value: 2^-9, the smallest subnormal; half of it ties to even and goes to zero.
    assert_eq!(fp8_e4m3(2f32.powi(-9)), 0x01);
    assert_eq!(fp8_e4m3(-2f32.powi(-9)), 0x81);
    assert_eq!(fp8_e4m3(2f32.powi(-10)), 0x00);
    assert_eq!(fp8_e4m3(2f32.powi(-11)), 0x00);
    // a tie to even on the mantissa: 1.0625 sits between 1.0 (m 0, even) and 1.125 (m 1).
    assert_eq!(fp8_e4m3(1.0625), 0x38);
    // 1.1875 sits between 1.125 (m 1) and 1.25 (m 2, even).
    assert_eq!(fp8_e4m3(1.1875), 0x3a);
    // 1.9375 sits between 1.875 (m 7) and 2.0 (the carry, m 0, even).
    assert_eq!(fp8_e4m3(1.9375), 0x40);
    // 447.9 rounds up to 448, the top of the range.
    assert_eq!(fp8_e4m3(447.9), 0x7e);
}

#[test]
fn two_sequences_write_the_npy_and_the_index() {
    let dir = scratch_dir("e5-capture-two");
    let requests = dir.join("requests.jsonl");
    // "long" first in the file, "short" second: the shortest goes first. long is cut to 8192 - 2048 = 6144.
    write_requests(
        &requests,
        &[
            ("long", "prefill", 8192, 1, vec![(0, 10000), (6000, 7000), (8192, 9000), (5, 2)]),
            ("short", "chat", 4096, 100, vec![(100, 5000), (4096, 4100)]),
        ],
    );
    let mut fake = Fake::new();
    let api = fake_api(&mut fake);
    let engine = Engine::new(api);
    run_with(&engine, &requests, &dir, None).unwrap();

    // short (4096 tokens) in two pieces, then long (cut to 6144) in three; prepare once, the hook once.
    assert_eq!(
        fake.prefills,
        [(0, 2048), (2048, 2048), (0, 2048), (2048, 2048), (4096, 2048)]
    );
    assert_eq!(fake.prepared, 1);
    assert_eq!(fake.captured_on, 1);

    // The .npy files: the header numpy writes, then the rows as 0x38 (fp8 of 1.0), C order, no .tmp left.
    for (session, tokens) in [("short", 4096usize), ("long", 6144)] {
        let path = dir.join(format!("{session}.npy"));
        let bytes = std::fs::read(&path).unwrap();
        let header = expected_header(tokens, WIDTH as usize);
        assert_eq!(&bytes[..header.len()], &header[..], "{session}");
        assert_eq!(bytes.len(), header.len() + tokens * WIDTH as usize, "{session}");
        assert!(bytes[header.len()..].iter().all(|byte| *byte == 0x38), "{session}");
        assert!(!dir.join(format!("{session}.npy.tmp")).exists(), "{session}");
    }

    // The index: one line per sequence, shortest first, ids cut to n and spans cut to it (empty ones dropped).
    let short_ids: Vec<String> = (100..4196).map(|id| id.to_string()).collect();
    let long_ids: Vec<String> = (1..=6144).map(|id| id.to_string()).collect();
    let index = std::fs::read_to_string(dir.join("index.jsonl")).unwrap();
    let expected = [
        format!(
            "{{\"file\": \"short.npy\", \"session\": \"short\", \"kind\": \"chat\", \"ids\": [{}], \
             \"spans\": [[100, 4096]]}}",
            short_ids.join(", ")
        ),
        format!(
            "{{\"file\": \"long.npy\", \"session\": \"long\", \"kind\": \"prefill\", \"ids\": [{}], \
             \"spans\": [[0, 6144], [6000, 6144]]}}",
            long_ids.join(", ")
        ),
    ];
    let lines: Vec<&str> = index.lines().collect();
    assert_eq!(lines, expected);
}

#[test]
fn resume_skips_the_done_sequence() {
    let dir = scratch_dir("e5-capture-resume");
    let requests = dir.join("requests.jsonl");
    write_requests(
        &requests,
        &[
            ("long", "prefill", 6144, 1, vec![]),
            ("short", "chat", 4096, 100, vec![]),
        ],
    );

    // The first run stops at the limit: only the shortest ("short") goes.
    let mut fake = Fake::new();
    let api = fake_api(&mut fake);
    let engine = Engine::new(api);
    run_with(&engine, &requests, &dir, Some(1)).unwrap();
    assert_eq!(fake.prefills, [(0, 2048), (2048, 2048)]);
    let short_bytes = std::fs::read(dir.join("short.npy")).unwrap();
    let index = std::fs::read_to_string(dir.join("index.jsonl")).unwrap();
    assert_eq!(index.lines().count(), 1);

    // The second run skips "short" (the index carries it) and captures "long" from pos 0.
    let mut fake2 = Fake::new();
    let api2 = fake_api(&mut fake2);
    let engine2 = Engine::new(api2);
    run_with(&engine2, &requests, &dir, None).unwrap();
    assert_eq!(fake2.prefills, [(0, 2048), (2048, 2048), (4096, 2048)]);
    // "short" is untouched: the same bytes as after the first run.
    assert_eq!(std::fs::read(dir.join("short.npy")).unwrap(), short_bytes);
    let index = std::fs::read_to_string(dir.join("index.jsonl")).unwrap();
    let lines: Vec<&str> = index.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("{\"file\": \"short.npy\""));
    assert!(lines[1].starts_with("{\"file\": \"long.npy\""));
}

#[test]
fn wrong_position_is_an_error() {
    let dir = scratch_dir("e5-capture-wrong");
    let requests = dir.join("requests.jsonl");
    write_requests(&requests, &[("only", "prefill", 4096, 7, vec![])]);
    let mut fake = Fake::new();
    fake.wrong_pos = true;
    let api = fake_api(&mut fake);
    let engine = Engine::new(api);
    let err = run_with(&engine, &requests, &dir, None).unwrap_err();
    // The error says what came and what was expected.
    assert!(err.contains("session 'only' at position 0"), "{err}");
    assert!(err.contains("the rows came at position 1 with 2048 rows of width 2048"), "{err}");
    assert!(err.contains("expected 2048 rows of width 2048 at position 0"), "{err}");
}