//! The four checks of the serve protocol, all against the fake E5Api the conversation tests use plus the
//! prepare call and a way to cancel: the fake engine feeds `STOP` and `BSTOP` through a channel-backed reader
//! from its own calls (never a sleep), the test reads every reply line, and the fourth check is `#[ignore]` and
//! runs over the live data of scratch/e4/live.

use engine_core::{serve, Engine, E5Api, E5Sampling};
use engine_tokenizer::Tokenizer;
use std::ffi::{c_char, c_void, CStr, CString};
use std::io::{BufRead as _, Read as _};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc;

/// The fake model's vocabulary: the logits ramp of the fake decode runs over it.
const VOCAB: i32 = 300;

/// The size the fake's running state holds: every snapshot is this many bytes of a position pattern.
const STATE_BYTES: usize = 6;

/// The context the serve checks run over.
const CONTEXT: i64 = 4096;

/// The end token the fake emits: a run ends with it.
const EOS: i32 = 200;

/// The rows the fake's image_encode gives, and the grid it reports.
const IMG_N_ROWS: i32 = 4;
const IMG_NX: i32 = 2;
const IMG_NY: i32 = 2;
const IMG_WIDTH: i32 = 8;

/// What the read of a run saw, in order: a prefill of tokens, or the wholesale image of `pos` with the grid
/// encode_image gave them.
#[derive(Debug, Clone, PartialEq)]
enum PhaseCall {
    Prefill(Vec<i32>),
    PrefillImage {
        pos: i64,
        n_rows: i32,
        width: i32,
        nx: i32,
        ny: i32,
    },
}

/// The fake engine: answers max_window with its own number, hands one token per row from `emit` (cycling over
/// it), keeps every state it saved by position, and can cancel a chosen prefill or decode: the cancel goes
/// through the reader channel as `STOP` or `BSTOP 0`, and the fake then spins until the flag the listener sets
/// is up, so no sleep is involved.
struct Fake {
    error: String,
    max_window: i32,
    emit: Vec<i32>,
    emit_next: usize,
    states: Vec<(i64, Vec<u8>)>,
    /// The reader channel the fake feeds STOP/BSTOP through.
    reader_tx: Option<mpsc::Sender<Vec<u8>>>,
    /// The stop pointer of the last prefill (the i32 under the caller's AtomicI32), for the fake to wait on.
    stop_ptr: *const i32,
    /// Send STOP during the prefill with this 1-based number, once.
    stop_on_prefill: Option<usize>,
    /// Send BSTOP during the decode with this 1-based number, once.
    stop_on_decode: Option<usize>,
    stop_sent: bool,
    prefill_count: usize,
    decode_count: usize,
    /// The sampling of every decode call, in order: None the greedy calls, Some the sampled ones.
    samplings: Vec<Option<E5Sampling>>,
    /// What the read saw, in order: the prefills and the wholesale images.
    phase_calls: Vec<PhaseCall>,
    /// The image files encode_image saw, in order.
    encoded: Vec<Vec<u8>>,
    /// When up, the next image_encode fails: the error text is `error`'s.
    fail_image: AtomicBool,
    /// The (n_rows, width) the last successful image_encode wrote, for image_rows to check.
    last_rows: (i32, i32),
    /// The prompt ids grammar_begin saw, in order.
    grammar_begins: Vec<Vec<i32>>,
    /// When up, grammar_begin answers the guard on.
    grammar_on: bool,
    /// The picks every grammar_scan saw, in order, and the token the guard refuses.
    grammar_scans: Vec<Vec<i32>>,
    grammar_refuses: Option<i32>,
    /// How many times grammar_end ran on this fake, in order: one run ends the grammar once.
    grammar_ends: usize,
    /// What the api saw from the run, in order: a decode window and the word penalty calls (Some: set with the
    /// list, None: cleared).
    calls: Vec<FakeCall>,
    /// When up, the next decode fails: the error text is `error`'s.
    fail_decode: bool,
}

/// What the run saw from the api, in order: one decode window, or the word penalty set (`Some` with the list)
/// or cleared (`None`).
#[derive(Debug, Clone, PartialEq)]
enum FakeCall {
    Decode,
    Bias(Option<String>),
}

extern "C" fn fake_prepare(ctx: *mut c_void, _slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let _ = ctx;
    0
}

extern "C" fn fake_max_window(ctx: *mut c_void, _slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.max_window
}

extern "C" fn fake_kv_back(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn fake_round_begin(_ctx: *mut c_void, _slot: i32, _running: i32) -> i32 {
    0
}

extern "C" fn fake_prefill(
    ctx: *mut c_void,
    _slot: i32,
    tokens: *const i32,
    n: i32,
    _pos: i64,
    _rows_after: i64,
    _total: i32,
    _more: i32,
    stop: *const i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: tokens is the caller's own slice of n ids for the call; an empty n reads nothing.
    let seen: &[i32] = if n > 0 {
        unsafe { std::slice::from_raw_parts(tokens, n as usize) }
    } else {
        &[]
    };
    fake.phase_calls.push(PhaseCall::Prefill(seen.to_vec()));
    if !stop.is_null() {
        fake.stop_ptr = stop;
    }
    fake.prefill_count += 1;
    if !fake.stop_sent && fake.stop_on_prefill == Some(fake.prefill_count) && !fake.stop_ptr.is_null() {
        let ptr = fake.stop_ptr;
        // SAFETY: the pointer is the flag the caller owns for the call; the fake only reads it.
        send_control(fake, "STOP\n");
        while unsafe { (*(ptr as *const AtomicI32)).load(Ordering::SeqCst) } == 0 {
            std::hint::spin_loop();
        }
        fake.stop_sent = true;
    }
    0
}

extern "C" fn fake_state_bytes(_ctx: *mut c_void, _slot: i32) -> i64 {
    STATE_BYTES as i64
}

extern "C" fn fake_state_save(ctx: *mut c_void, _slot: i32, pos: i64, buf: *mut u8, cap: i64, len: *mut i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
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

extern "C" fn fake_state_restore(ctx: *mut c_void, _slot: i32, _pos: i64, buf: *const u8, len: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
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

extern "C" fn fake_end_prompt(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn fake_decode(
    ctx: *mut c_void,
    _slot: i32,
    _tokens: *const i32,
    n: i32,
    _pos: i64,
    row_tokens: *mut i32,
    logits: *mut f32,
    _own_drafts: i32,
    sampling: *const E5Sampling,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    if fake.fail_decode {
        fake.error = "the fake cannot decode".to_string();
        return 1;
    }
    fake.decode_count += 1;
    fake.calls.push(FakeCall::Decode);
    // SAFETY: sampling is null or one E5Sampling the caller owns for the call.
    fake.samplings.push(if sampling.is_null() {
        None
    } else {
        Some(unsafe { *sampling })
    });
    if !fake.stop_sent && fake.stop_on_decode == Some(fake.decode_count) && !fake.stop_ptr.is_null() {
        let ptr = fake.stop_ptr;
        // SAFETY: the pointer is the flag the caller owns for the call; the fake only reads it.
        send_control(fake, "BSTOP 0\n");
        while unsafe { (*(ptr as *const AtomicI32)).load(Ordering::SeqCst) } == 0 {
            std::hint::spin_loop();
        }
        fake.stop_sent = true;
    }
    // SAFETY: the caller gives n row_tokens slots and, when logits is not null, the vocabulary's floats.
    unsafe {
        for (index, row) in std::slice::from_raw_parts_mut(row_tokens, n as usize)
            .iter_mut()
            .enumerate()
        {
            *row = fake.emit
                .get((fake.emit_next + index) % fake.emit.len())
                .copied()
                .unwrap_or(-1);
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

extern "C" fn fake_kept(_ctx: *mut c_void, _slot: i32, _rows: i32) -> i32 {
    0
}

// The fake model has no drafter: the draft call answers with no drafts, like the C side does when the session
// answers Status::NotImplemented, and own_window is never reached (there are no drafts to weigh).
extern "C" fn fake_draft(_ctx: *mut c_void, _slot: i32, _anchor: i32, _pos: i64, _want: i32, _ids: *mut i32,
                         _chance: *mut f32, _cap: i32, n: *mut i32) -> i32 {
    // SAFETY: n points at one live i32 the caller owns for the call.
    unsafe { *n = 0 };
    0
}

extern "C" fn fake_own_window(_ctx: *mut c_void, _slot: i32, _chance: *const f32, _n: i32) -> i32 {
    0
}

extern "C" fn fake_kv_trim(_ctx: *mut c_void, _slot: i32, _positions: i64) -> i32 {
    0
}

extern "C" fn fake_trim_kv(_ctx: *mut c_void, _slot: i32, _keep: i64) -> i32 {
    0
}

extern "C" fn fake_kv_room_take(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

/// The fake image encode: it records the bytes; when `fail_image` is up it fails with the fake's error text,
/// otherwise it gives the fixed rows and grid.
extern "C" fn fake_image_encode(
    ctx: *mut c_void,
    _slot: i32,
    bytes: *const u8,
    len: i64,
    n_rows: *mut i32,
    nx: *mut i32,
    ny: *mut i32,
    width: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: bytes is the caller's own slice of len bytes for the call only.
    let bytes: &[u8] = unsafe { std::slice::from_raw_parts(bytes, len.max(0) as usize) };
    fake.encoded.push(bytes.to_vec());
    if fake.fail_image.load(Ordering::SeqCst) {
        fake.error = "the fake cannot encode this image".to_string();
        return 1;
    }
    // SAFETY: the four counts are the caller's own outputs for the call.
    unsafe {
        *n_rows = IMG_N_ROWS;
        *nx = IMG_NX;
        *ny = IMG_NY;
        *width = IMG_WIDTH;
    }
    fake.last_rows = (IMG_N_ROWS, IMG_WIDTH);
    0
}

/// The fake image rows: it fills the caller's buffer with a position pattern and checks the capacity against
/// what the last encode wrote.
extern "C" fn fake_image_rows(ctx: *mut c_void, out: *mut f32, cap: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    let (n_rows, width) = fake.last_rows;
    if cap != n_rows as i64 * width as i64 {
        fake.error = format!(
            "the fake image holds {} rows of width {}",
            n_rows, width
        );
        return 1;
    }
    // SAFETY: out is the caller's own buffer of cap floats, which the call fills for the caller.
    unsafe {
        for (index, slot) in std::slice::from_raw_parts_mut(out, cap as usize)
            .iter_mut()
            .enumerate()
        {
            *slot = index as f32;
        }
    }
    0
}

extern "C" fn fake_images_done(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

/// The fake prefill_image: it records the wholesale image at its position.
extern "C" fn fake_prefill_image(
    ctx: *mut c_void,
    _slot: i32,
    _rows: *const f32,
    n_rows: i32,
    width: i32,
    pos: i64,
    nx: i32,
    ny: i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.phase_calls.push(PhaseCall::PrefillImage {
        pos,
        n_rows,
        width,
        nx,
        ny,
    });
    0
}

/// The fake grammar: begin answers the guard off, like a start without a vocabulary, so the run goes without
/// grammar calls; the ends it took are counted on the fake itself, so each test sees its own.
extern "C" fn fake_grammar_begin(
    ctx: *mut c_void,
    _json: *const c_char,
    _len: i64,
    prompt: *const i32,
    n: i32,
    on: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: prompt is the caller's own slice of n ids for the call; an empty n reads nothing.
    let seen: &[i32] = if n > 0 {
        unsafe { std::slice::from_raw_parts(prompt, n as usize) }
    } else {
        &[]
    };
    fake.grammar_begins.push(seen.to_vec());
    // SAFETY: on is the caller's own output pointer.
    unsafe { *on = i32::from(fake.grammar_on) };
    0
}

extern "C" fn fake_grammar_scan(
    ctx: *mut c_void,
    picks: *const i32,
    rows: i32,
    first: i32,
    _count_window: i32,
    miss: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: picks is the caller's own slice of rows ids for the call.
    let seen = unsafe { std::slice::from_raw_parts(picks, rows as usize) }[first as usize..].to_vec();
    let refused = seen.iter().position(|id| Some(*id) == fake.grammar_refuses);
    fake.grammar_scans.push(seen);
    // SAFETY: miss is the caller's own output pointer.
    unsafe { *miss = refused.map_or(-1, |at| at as i32 + first) };
    0
}

extern "C" fn fake_grammar_end(ctx: *mut c_void) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.grammar_ends += 1;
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

/// The fake word penalty: it records the list (null: the call cleared it) and answers ok; the fake parses
/// nothing, like the test's own eye on the list.
extern "C" fn fake_logit_bias(ctx: *mut c_void, _slot: i32, list: *const c_char) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: list is null or a NUL-terminated string the caller owns for the call.
    let text = if list.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(list) }.to_string_lossy().into_owned())
    };
    fake.calls.push(FakeCall::Bias(text));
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

/// Feeds one control line (STOP or BSTOP) to the reader channel, when the fake has one.
fn send_control(fake: &Fake, line: &str) {
    if let Some(tx) = &fake.reader_tx {
        let _ = tx.send(line.as_bytes().to_vec());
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
        grammar_begin: Some(fake_grammar_begin),
        grammar_end: Some(fake_grammar_end),
        grammar_scan: Some(fake_grammar_scan),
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
        logit_bias: Some(fake_logit_bias),
    };
    (api, ptr)
}

fn fake_with(emit: Vec<i32>) -> Fake {
    Fake {
        error: String::new(),
        max_window: 21,
        emit,
        emit_next: 0,
        states: Vec::new(),
        reader_tx: None,
        stop_ptr: std::ptr::null(),
        stop_on_prefill: None,
        stop_on_decode: None,
        stop_sent: false,
        prefill_count: 0,
        decode_count: 0,
        samplings: Vec::new(),
        phase_calls: Vec::new(),
        encoded: Vec::new(),
        fail_image: AtomicBool::new(false),
        last_rows: (0, 0),
        grammar_begins: Vec::new(),
        grammar_on: false,
        grammar_scans: Vec::new(),
        grammar_refuses: None,
        grammar_ends: 0,
        calls: Vec::new(),
        fail_decode: false,
    }
}

/// The fake engine's ctx is a raw pointer, so the Engine is not Send on its own. The test owns the fake and
/// touches neither the fake nor the engine while serve runs, so the wrapper is safe to send to the serve thread.
struct SendEngine(Engine);
unsafe impl Send for SendEngine {}

/// The tokenizer folder the repo uses for the tokenizer tests.
fn tokenizer_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/qwen4-tokenizer")
}

/// A reader fed by a channel: the fake engine sends STOP/BSTOP through it, the test sends the commands.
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
                Err(_) => self.closed = true,
            }
        }
        Ok(&self.buf)
    }

    fn consume(&mut self, amount: usize) {
        self.buf.drain(..amount);
    }
}

/// A writer that sends each flushed line to a channel as one message.
struct ChanWriter {
    tx: mpsc::Sender<Vec<u8>>,
    buf: Vec<u8>,
}

impl std::io::Write for ChanWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            let line = std::mem::take(&mut self.buf);
            self.tx.send(line).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the test reader is gone")
            })?;
        }
        Ok(())
    }
}

/// The lines serve wrote, one per channel message (every flush is one line).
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
        String::from_utf8_lossy(&line)
            .trim_end_matches(['\n', '\r'])
            .to_string()
    }
}

/// Compares a reply against the expected words: a word starting with '<' is a millisecond slot, checked to be a
/// non-negative number.
fn check_line(line: &str, expected: &[&str]) {
    let words: Vec<&str> = line.split(' ').collect();
    assert_eq!(
        words.len(),
        expected.len(),
        "the line {line:?} has {} words, expected {}",
        words.len(),
        expected.len()
    );
    for (word, want) in words.iter().zip(expected) {
        if want.starts_with('<') {
            let value: f64 = word
                .parse()
                .unwrap_or_else(|_| panic!("the line {line:?} carries {word:?}, not a number"));
            assert!(value >= 0.0, "the line {line:?} carries a negative millisecond");
        } else {
            assert_eq!(word, want, "the line {line:?}");
        }
    }
}

/// A PROMPT command with no header words: the line, the newline and exactly <len> bytes of body.
fn prompt_cmd(body: &str) -> Vec<u8> {
    let mut command = format!("PROMPT {}\n", body.len()).into_bytes();
    command.extend_from_slice(body.as_bytes());
    command
}

/// A MORE command for the handle: the line with the body's length, the newline and the body itself.
fn more_cmd(handle: u64, body: &str) -> Vec<u8> {
    let mut command = format!("MORE {handle} {}\n", body.len()).into_bytes();
    command.extend_from_slice(body.as_bytes());
    command
}

/// Spawns serve over the fake engine with channel-backed reader and writer: returns the command sender, the
/// line reader and the join handle. The fake stays with the test.
fn spawn_serve(fake: &mut Fake) -> (mpsc::Sender<Vec<u8>>, Lines, std::thread::JoinHandle<Result<(), String>>) {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (out_tx, out_rx) = mpsc::channel();
    fake.reader_tx = Some(cmd_tx.clone());
    let (api, _ptr) = fake_api(fake);
    let engine = SendEngine(Engine::new(api));
    let handle = std::thread::spawn(move || {
        // The whole wrapper moves into the thread: a borrow of the inner Engine would not be Send.
        let engine = engine;
        let mut tokenizer = Tokenizer::load(tokenizer_dir()).expect("the tokenizer loads");
        serve(
            &engine.0,
            &mut tokenizer,
            ChanReader { rx: cmd_rx, buf: Vec::new(), closed: false },
            ChanWriter { tx: out_tx, buf: Vec::new() },
            CONTEXT,
            &[EOS],
            true,
        )
    });
    (cmd_tx, Lines { rx: out_rx, acc: Vec::new() }, handle)
}

/// The two start lines every serve prints, over the given context: the fake carries the logit_bias call, so
/// the INFO line carries the vocabulary size the word bias test suite's engine-server checks against.
fn check_start(lines: &mut Lines, context: &str) {
    check_line(
        &lines.next(),
        &[
            "INFO",
            &format!("logit_bias={VOCAB}"),
            &format!("context={context}"),
            "batch_slots=1",
            "engine=dsh-e5",
            "more_grammar=1",
        ],
    );
    check_line(&lines.next(), &["READY", context, "stop"]);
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

/// An IMAGE command: the line with the body's length, the newline and the body itself.
fn image_cmd(bytes: &[u8]) -> Vec<u8> {
    let mut command = format!("IMAGE {}\n", bytes.len()).into_bytes();
    command.extend_from_slice(bytes);
    command
}

/// A PROMPT command with one `images=` header word: the cache keys in order, comma separated.
fn prompt_images_cmd(body: &str, keys: &[String]) -> Vec<u8> {
    let command = format!("PROMPT {} images={}\n", body.len(), keys.join(","));
    let mut command = command.into_bytes();
    command.extend_from_slice(body.as_bytes());
    command
}

/// The key of one image's bytes: the FNV-1a 64 hash as 16 lower-case hex digits, the way serve hashes them.
fn fnv1a_key(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325; // the FNV-1a 64 offset basis
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3); // the FNV-1a 64 prime
    }
    format!("{hash:016x}")
}

/// The <|image_pad|> id: one special segment in this vocabulary.
fn image_pad_id() -> i32 {
    let mut counter = Tokenizer::load(tokenizer_dir()).expect("the tokenizer loads");
    let literal = counter.encode([("<|image_pad|>", true)].into_iter());
    assert_eq!(literal.len(), 1, "<|image_pad|> is one token in this vocabulary");
    literal[0] as i32
}

/// The `</think>` id: one special segment in this vocabulary, the way serve looks it up at start.
fn think_close_id() -> i32 {
    let mut counter = Tokenizer::load(tokenizer_dir()).expect("the tokenizer loads");
    let literal = counter.encode([("</think>", true)].into_iter());
    assert_eq!(literal.len(), 1, "</think> is one token in this vocabulary");
    literal[0] as i32
}

/// The five lines a BGEN run over the fake's emit writes: RESUME, DONE, BADM, the one BT and BDONE, with `n`
/// the prompt's length.
fn check_run_lines(lines: &mut Lines, n: usize) {
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "1", "stop", "<ms>", "0", "0", "1", "0", "0", "0", "0"]);
}

#[test]
fn one_prompt_pmatch_bgen_pfree_and_a_second_prompt_reusing_the_first() {
    // The expectations: the test encodes the body with its own tokenizer, the same call serve makes. The body
    // carries three <|im_start|> tokens; the second sits below 2048, so there is no first stop and the run has
    // the last <|im_start|> as its only stop.
    let body = "a <|im_start|> b <|im_start|> c <|im_start|> d";
    let input = encode_body(body);
    let n = input.len();
    let mut counter = Tokenizer::load(tokenizer_dir()).expect("the tokenizer loads");
    let literal = counter.encode([("<|im_start|>", true)].into_iter());
    assert_eq!(literal.len(), 1, "<|im_start|> is one token in this vocabulary");
    let literal = literal[0] as i32;
    let positions: Vec<usize> = input
        .iter()
        .enumerate()
        .filter(|(_, token)| **token == literal)
        .map(|(position, _)| position)
        .collect();
    assert!(positions.len() >= 2, "the body carries at least two <|im_start|> tokens");
    let last_stop = positions[positions.len() - 1];

    let mut fake = fake_with(vec![100, 101, EOS, 100, 101, EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);

    check_start(&mut lines, "4096");

    // PROMPT, PMATCH, BGEN, PFREE: the exact lines, ending with an end token.
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    cmd_tx.send(b"PMATCH 1\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["PMATCH", "1", "0:0"]);
    cmd_tx.send(b"BGEN 0 10 temperature=0.0 #1\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BT", "0", "101"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "3", "stop", "<ms>", "0", "0", "3", "0", "0", "0", "0"]);
    cmd_tx.send(b"PFREE 1\n".to_vec()).expect("the command goes through");

    // A second prompt over the same body: the first run left a snapshot at the last <|im_start|>, so RESUME
    // shows it is reused.
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "2", &n.to_string()]);
    cmd_tx.send(b"BGEN 0 10 temperature=0.0 #2\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["RESUME", &last_stop.to_string(), &n.to_string(), "10"]);
    let read = n - last_stop;
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &read.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BT", "0", "101"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "3", "stop", "<ms>", "0", "0", "3", "0", "0", "0", "0"]);

    // End of input: serve ends well.
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

/// The BGEN sampling keys: the good ones reach every window, the out of range or not-a-number ones answer
/// ERR BGEN and make no run, clip passes in silence and the other keys that would change the text never reach
/// the run.
#[test]
fn bgen_sampling_keys_are_checked_and_reach_the_windows() {
    let body = "a <|im_start|> b <|im_start|> c <|im_start|> d";
    let n = encode_body(body).len();
    let mut fake = fake_with(vec![100, 101, EOS, 100, 101, EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);

    // The bad keys: each one answers ERR BGEN <h>: <key>: <why> and runs nothing (no decode call follows).
    let bad: [(&str, &str); 10] = [
        ("temperature=abc", "temperature: not a number"),
        ("temperature=-1", "temperature: negative"),
        ("temperature=inf", "temperature: not finite"),
        ("temperature=nan", "temperature: not finite"),
        ("top_p=0", "top_p: outside (0, 1]"),
        ("top_p=1.5", "top_p: outside (0, 1]"),
        ("top_k=-2", "top_k: below -1"),
        ("min_p=-0.1", "min_p: outside [0, 1]"),
        ("min_p=1.5", "min_p: outside [0, 1]"),
        ("seed=x", "seed: not a number"),
    ];
    for (keys, why) in bad {
        cmd_tx
            .send(format!("BGEN 0 10 {keys} #1\n").into_bytes())
            .expect("the command goes through");
        assert_eq!(lines.next(), format!("ERR BGEN 1: {why}"), "the keys {keys:?}");
    }

    // The good run: temperature, top_p, top_k, min_p and seed parse, clip passes in silence and grammar is read
    // (the fake answers the guard off, like a start without a vocabulary): the run goes and every window carries
    // the sampling.
    cmd_tx
        .send(b"BGEN 0 10 temperature=1.0 top_p=0.95 top_k=20 min_p=0.0 seed=7 clip=1 grammar=x #1\n".to_vec())
        .expect("the command goes through");
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BT", "0", "101"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "3", "stop", "<ms>", "0", "0", "3", "0", "0", "0", "0"]);

    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");

    // The three windows of the run carried the sampling; the bad BGENs made no decode call.
    assert_eq!(fake.samplings.len(), 3, "the run decoded three windows");
    let want = [
        E5Sampling { seed: 7, counter: 0, temperature: 1.0, top_p: 0.95, min_p: 0.0, top_k: 20, draw_drafts: 0, reserved: 0 },
        E5Sampling { seed: 7, counter: 1, temperature: 1.0, top_p: 0.95, min_p: 0.0, top_k: 20, draw_drafts: 0, reserved: 0 },
        E5Sampling { seed: 7, counter: 2, temperature: 1.0, top_p: 0.95, min_p: 0.0, top_k: 20, draw_drafts: 0, reserved: 0 },
    ];
    for (got, want) in fake.samplings.iter().zip(want) {
        assert_eq!(got.as_ref(), Some(&want), "the window sampling");
    }
    // The grammar key went to grammar_begin and the Guard went after the run: the end belongs to this fake.
    assert_eq!(fake.grammar_ends, 1, "the guard goes after the run");
}

/// The stop rule as a pure function, over small id lists: IM_START=1, SYSTEM=2, ASSISTANT=3, USER=4 and a
/// filler 9. The scan walks the positions from index 1 up, skips the system turns, takes the first other one
/// only at or past the minimum and when it does not open the reply, and keeps the last position above 0.
#[test]
fn the_stop_rule_walks_the_im_start_positions() {
    let ids = engine_core::StopIds {
        im_start: 1,
        system: Some(2),
        assistant: Some(3),
    };
    // Two system turns: the scan skips both, the root sits at the user turn that follows, and the last turn
    // after it is the last stop.
    let two_system_turns = [1, 2, 9, 1, 2, 9, 1, 4, 9, 1, 4, 9];
    assert_eq!(engine_core::im_start_stops(&two_system_turns, &ids, 2), vec![6, 9]);
    // The same, with no turn after the user one: the first and the last stop are the same position, once.
    let two_system_turns_one_after = [1, 2, 9, 1, 2, 9, 1, 4, 9];
    assert_eq!(engine_core::im_start_stops(&two_system_turns_one_after, &ids, 2), vec![6]);
    // A short system prompt: the boundary sits below the minimum, so there is no first stop and the last one
    // stays.
    let short_system_prompt = [1, 2, 9, 1, 4, 9];
    assert_eq!(engine_core::im_start_stops(&short_system_prompt, &ids, 4), vec![3]);
    // An assistant turn right after the system: it opens the reply, so there is no first stop.
    let assistant_after_system = [1, 2, 9, 1, 3, 9, 1, 4, 9];
    assert_eq!(engine_core::im_start_stops(&assistant_after_system, &ids, 2), vec![6]);
    // One single turn: no position above 0, so no stops.
    let single_turn = [1, 2, 9];
    assert_eq!(engine_core::im_start_stops(&single_turn, &ids, 2), Vec::<i64>::new());
}

#[test]
fn stop_during_the_read_cancels_and_the_next_request_works() {
    let body = "hello world this is a test";
    let input = encode_body(body);
    let n = input.len();
    assert!(n >= 3, "the body reads in at least three tokens");

    let mut fake = fake_with(vec![100, 101, EOS]);
    // The first prefill sends STOP through the reader and waits for the flag.
    fake.stop_on_prefill = Some(1);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);

    check_start(&mut lines, "4096");

    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    cmd_tx.send(b"BGEN 0 10 temperature=0.0 #1\n".to_vec()).expect("the command goes through");
    // The read was cancelled: RESUME, then the DONE line with cancel instead of length, then BADM 0 0, and no
    // BT and no BDONE.
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "cancel", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "0"]);
    // The next request works: the cancelled read left no live and no snapshot, so the run starts at 0.
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "2", &n.to_string()]);
    cmd_tx.send(b"BGEN 0 10 temperature=0.0 #2\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BT", "0", "101"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "3", "stop", "<ms>", "0", "0", "3", "0", "0", "0", "0"]);

    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

#[test]
fn bstop_while_writing_cancels_the_run_and_a_later_bstop_leaves_the_next_alone() {
    let body = "hello world this is a test";
    let input = encode_body(body);
    let n = input.len();
    assert!(n >= 3, "the body reads in at least three tokens");

    let mut fake = fake_with(vec![100, 101, 102, EOS]);
    // The first decode sends BSTOP through the reader and waits for the flag.
    fake.stop_on_decode = Some(1);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);

    check_start(&mut lines, "4096");

    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    cmd_tx.send(b"BGEN 0 10 temperature=0.0 #1\n".to_vec()).expect("the command goes through");
    // The read went on: DONE with length, then BADM 0 2. The decode made one token before the cancel landed.
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BDONE", "0", "1", "cancel", "<ms>", "0", "0", "1", "0", "0", "0", "0"]);
    // A BSTOP after a BDONE does not touch the next request: each BGEN gets its own new flag.
    cmd_tx.send(b"BSTOP 0\n".to_vec()).expect("the command goes through");
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "2", &n.to_string()]);
    cmd_tx.send(b"BGEN 0 10 temperature=0.0 #2\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "101"]);
    check_line(&lines.next(), &["BT", "0", "102"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "3", "stop", "<ms>", "0", "0", "3", "0", "0", "0", "0"]);

    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

#[test]
#[ignore]
fn the_live_prompts_encode_to_the_recorded_counts() {
    let tok_dir = std::env::var("DSH_TOKENIZER_DIR").expect("DSH_TOKENIZER_DIR is not set");
    let live = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scratch/e4/live");
    let mut pairs: Vec<std::path::PathBuf> = std::fs::read_dir(&live)
        .expect("scratch/e4/live exists")
        .filter_map(|entry| entry.map(|entry| entry.path()).ok())
        .filter(|path| path.is_dir())
        .collect();
    pairs.sort();
    let mut total = 0usize;
    let mut matched = 0usize;
    let mut mismatches: Vec<String> = Vec::new();
    for pair in &pairs {
        let (pair_matched, pair_total) = one_pair(pair, &tok_dir, &mut mismatches);
        println!(
            "{}: {} of {} match",
            pair.file_name().unwrap().to_string_lossy(),
            pair_matched,
            pair_total
        );
        matched += pair_matched;
        total += pair_total;
    }
    println!("live prompts: {matched} of {total} match");
    for first in mismatches.iter().take(5) {
        println!("{first}");
    }
    assert_eq!(matched, total, "every live prompt must match its recorded token count");
}

/// Sends every PROMPT of one pair's stdin.log through serve and compares each reply's token count with the
/// "PROMPT <h> <n>" line of stdout.log under the handle Basalt gave that command. The recorded header line goes
/// through unchanged, so the plain and cut words reach serve as Basalt sent them. A PROMPTI line consumes a
/// Basalt handle too, so the handles line up; serve does not implement PROMPTI and the test does not send it.
/// Every mismatch, with its header, goes into `mismatches` for the caller to print.
fn one_pair(pair: &std::path::Path, tok_dir: &str, mismatches: &mut Vec<String>) -> (usize, usize) {
    // The recorded replies: the token count of every "PROMPT <h> <n>" line of stdout.log, in order.
    let stdout_text = std::fs::read_to_string(pair.join("stdout.log")).expect("stdout.log is UTF-8");
    let recorded: Vec<usize> = stdout_text
        .lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split(' ').collect();
            if words.len() == 3 && words[0] == "PROMPT" {
                words[1].parse::<usize>().ok()?;
                words[2].parse().ok()
            } else {
                None
            }
        })
        .collect();

    // The fake engine answers prepare only: the test sends PROMPT commands, no run.
    let mut fake = fake_with(vec![]);
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (out_tx, out_rx) = mpsc::channel();
    fake.reader_tx = Some(cmd_tx.clone());
    let (api, _ptr) = fake_api(&mut fake);
    let engine = SendEngine(Engine::new(api));
    let tok_dir = tok_dir.to_string();
    let serve_handle = std::thread::spawn(move || {
        // The whole wrapper moves into the thread: a borrow of the inner Engine would not be Send.
        let engine = engine;
        let mut tokenizer = Tokenizer::load(tok_dir).expect("the tokenizer loads");
        serve(
            &engine.0,
            &mut tokenizer,
            ChanReader { rx: cmd_rx, buf: Vec::new(), closed: false },
            ChanWriter { tx: out_tx, buf: Vec::new() },
            131072,
            &[248044, 248046],
            true,
        )
    });
    let mut lines = Lines { rx: out_rx, acc: Vec::new() };
    check_start(&mut lines, "131072");

    let mut file = std::io::BufReader::new(std::fs::File::open(pair.join("stdin.log")).expect("stdin.log exists"));
    let mut line: Vec<u8> = Vec::new();
    let mut matched = 0usize;
    let mut total = 0usize;
    // The handle Basalt gave the command being read: PROMPT and PROMPTI both consume one, in order.
    let mut basalt_handle = 0usize;
    loop {
        line.clear();
        if file.read_until(b'\n', &mut line).expect("stdin.log reads") == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&line).trim_end_matches(['\n', '\r']).to_string();
        if text.starts_with("PROMPTI") {
            basalt_handle += 1;
            continue;
        }
        let Some(rest) = text.strip_prefix("PROMPT ") else {
            continue;
        };
        // The length is the first word that parses whole and carries no '='.
        let len: usize = rest
            .split_whitespace()
            .filter(|word| !word.contains('='))
            .find_map(|word| word.parse().ok())
            .expect("the PROMPT header carries a length");
        let mut body = vec![0u8; len];
        file.read_exact(&mut body).expect("the body is whole");
        basalt_handle += 1;
        let handle = basalt_handle;
        // The recorded header line, unchanged (the newline included), then exactly <len> bytes of body.
        let mut command = line.clone();
        command.extend_from_slice(&body);
        cmd_tx.send(command).expect("the command goes through");
        let reply = lines.next();
        let words: Vec<&str> = reply.split(' ').collect();
        assert_eq!(words.len(), 3, "the reply {reply:?} is a PROMPT reply");
        assert_eq!(words[0], "PROMPT", "the reply {reply:?} is a PROMPT reply");
        assert_eq!(
            words[1].parse::<usize>(),
            Ok(total + 1),
            "serve hands the handles in order"
        );
        let mine: usize = words[2].parse().expect("the reply carries the token count");
        match recorded.get(handle - 1) {
            Some(&theirs) if theirs == mine => matched += 1,
            other => mismatches.push(format!(
                "  handle {handle}: serve says {mine}, stdout.log says {other:?}, header: {text}"
            )),
        }
        total += 1;
        // Free the handle so the held prompts stay small; the handle counter goes on, as Basalt's does.
        cmd_tx
            .send(format!("PFREE {total}\n").into_bytes())
            .expect("the command goes through");
    }
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
    (matched, total)
}

/// MORE extends the held prompt with the last run's tokens without its end token and the added text as a
/// special segment: the reply carries the new prompt length and the added text's ids, and a BGEN on the
/// handle resumes at the end of live, which holds the whole conversation.
#[test]
fn more_extends_the_held_prompt_and_a_bgen_resumes_at_the_end_of_live() {
    // The expectations: the test encodes the body and the closing text with its own tokenizer, the same
    // calls serve makes. The run keeps two tokens (its three minus the end token) and the closing text is
    // one token, so the held prompt grows by three and the second run reads exactly that one token.
    let body = "hello world";
    let n = encode_body(body).len();
    let think = encode_body("</think>");
    assert_eq!(think.len(), 1, "</think> is one token in this vocabulary");

    let mut fake = fake_with(vec![100, 101, EOS, 102, 103, EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    // The first run: three tokens, ending with the end token (stop).
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    cmd_tx.send(b"PMATCH 1\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["PMATCH", "1", "0:0"]);
    cmd_tx.send(b"BGEN 0 10 temperature=0.0 #1\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BT", "0", "101"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "3", "stop", "<ms>", "0", "0", "3", "0", "0", "0", "0"]);

    // MORE with the closing text: the reply carries the new prompt length (the old one, the run's two kept
    // tokens and the closing token) and the added text's id.
    cmd_tx.send(more_cmd(1, "</think>")).expect("the command goes through");
    let new_n = n + 2 + think.len();
    check_line(
        &lines.next(),
        &["MORE", "1", &new_n.to_string(), &think[0].to_string()],
    );

    // The run for the handle has already been extended: a second MORE on it answers the ERR line.
    cmd_tx.send(more_cmd(1, "</think>")).expect("the command goes through");
    check_line(
        &lines.next(),
        &["ERR", "MORE", "1:", "the", "run", "for", "that", "handle", "has", "already", "been", "extended"],
    );

    // The second BGEN on the handle: live holds the old prompt plus the run's tokens without its end
    // token (n + 2), the held prompt starts with it, so the run resumes at the end of live and reads
    // only the closing token (new_n - (n + 2) = 1).
    cmd_tx.send(b"BGEN 0 10 temperature=0.0 #1\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["RESUME", &(n + 2).to_string(), &new_n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &new_n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", "1", "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "102"]);
    check_line(&lines.next(), &["BT", "0", "103"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "3", "stop", "<ms>", "0", "0", "3", "0", "0", "0", "0"]);

    cmd_tx.send(b"PFREE 1\n".to_vec()).expect("the command goes through");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

/// MORE on a handle whose last run was for another handle: the ERR line names the handle the run was for.
#[test]
fn more_answers_err_when_the_last_run_was_for_another_handle() {
    let body = "hello world";
    let n = encode_body(body).len();

    let mut fake = fake_with(vec![100, EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    // The first prompt and its run, ending with stop: the last run is for handle 1.
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    cmd_tx.send(b"BGEN 0 10 temperature=0.0 #1\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "2", "stop", "<ms>", "0", "0", "2", "0", "0", "0", "0"]);

    // A second prompt under handle 2, then MORE on it: the held prompt exists, but the last run was for
    // handle 1, so the ERR line names handle 1.
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "2", &n.to_string()]);
    cmd_tx.send(more_cmd(2, "</think>")).expect("the command goes through");
    check_line(
        &lines.next(),
        &["ERR", "MORE", "2:", "the", "last", "run", "was", "for", "handle", "1"],
    );

    cmd_tx.send(b"PFREE 1\n".to_vec()).expect("the command goes through");
    cmd_tx.send(b"PFREE 2\n".to_vec()).expect("the command goes through");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

/// MORE after a run that ended with length: every token is kept (there is no end token to drop), the added
/// text goes in after them, and an empty text (len 0) is allowed.
#[test]
fn more_after_length_keeps_every_token() {
    let body = "hello world";
    let n = encode_body(body).len();
    let think = encode_body("</think>");
    assert_eq!(think.len(), 1, "</think> is one token in this vocabulary");

    // The run makes two tokens and ends with length: both are kept.
    let mut fake = fake_with(vec![100, 101]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    // The first run: two tokens, no end token (length).
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    cmd_tx.send(b"BGEN 0 2 temperature=0.0 #1\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "2"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BT", "0", "101"]);
    check_line(&lines.next(), &["BDONE", "0", "2", "length", "<ms>", "0", "0", "2", "0", "0", "0", "0"]);

    // MORE with the closing text: the new prompt length carries the old one, both run tokens (kept: the
    // run ended with length, there is no end token to drop) and the closing token.
    cmd_tx.send(more_cmd(1, "</think>")).expect("the command goes through");
    let new_n = n + 2 + think.len();
    check_line(
        &lines.next(),
        &["MORE", "1", &new_n.to_string(), &think[0].to_string()],
    );

    // The run for the handle has already been extended: a second MORE on it answers the ERR line.
    cmd_tx.send(more_cmd(1, "</think>")).expect("the command goes through");
    check_line(
        &lines.next(),
        &["ERR", "MORE", "1:", "the", "run", "for", "that", "handle", "has", "already", "been", "extended"],
    );

    // The second BGEN: live holds the old prompt and the first run token (the last one was never fed), so
    // the run resumes at n + 1 and reads the second run token and the closing one.
    cmd_tx.send(b"BGEN 0 1 temperature=0.0 #1\n".to_vec()).expect("the command goes through");
    check_line(&lines.next(), &["RESUME", &(n + 1).to_string(), &new_n.to_string(), "1"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &new_n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", "2", "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BDONE", "0", "1", "length", "<ms>", "0", "0", "1", "0", "0", "0", "0"]);

    // An empty text is allowed: the reply carries the new prompt length (the old one plus the run's one
    // kept token) and no ids.
    cmd_tx.send(more_cmd(1, "")).expect("the command goes through");
    check_line(&lines.next(), &["MORE", "1", &(new_n + 1).to_string()]);

    cmd_tx.send(b"PFREE 1\n".to_vec()).expect("the command goes through");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

/// One request in two runs with a MORE of `text` between them, the grammar key only on the second: what
/// grammar_begin and grammar_scan saw, with a guard that refuses the token `refuses`.
fn grammar_after_more(text: &str, refuses: Option<i32>) -> (Vec<Vec<i32>>, Vec<Vec<i32>>) {
    let mut fake = fake_with(vec![100, 101]);
    fake.grammar_on = true;
    fake.grammar_refuses = refuses;
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");
    cmd_tx.send(prompt_cmd("hello world")).expect("the command goes through");
    lines.next();
    cmd_tx.send(b"BGEN 0 2 #1\n".to_vec()).expect("the command goes through");
    while !lines.next().starts_with("BDONE ") {}
    cmd_tx.send(more_cmd(1, text)).expect("the command goes through");
    lines.next();
    cmd_tx.send(b"BGEN 0 1 grammar={} #1\n".to_vec()).expect("the command goes through");
    while !lines.next().starts_with("BDONE ") {}
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle.join().expect("the serve thread ends").expect("serve ends well");
    (fake.grammar_begins, fake.grammar_scans)
}

/// After a MORE the grammar begins on the prompt alone and is then fed the reply so far, the added text included:
/// it goes on in the state the reply had. The run's own window is scanned after that.
#[test]
fn the_grammar_goes_on_from_the_reply_after_a_more() {
    let prompt = encode_body("hello world");
    let think = encode_body("</think>");
    let (begins, scans) = grammar_after_more("", None);
    assert_eq!(begins, std::slice::from_ref(&prompt));
    assert_eq!(scans, [vec![100, 101], vec![100]]);
    let (begins, scans) = grammar_after_more("</think>", None);
    assert_eq!(begins, std::slice::from_ref(&prompt));
    assert_eq!(scans, [vec![100, 101, think[0]], vec![100]]);
}

/// A guard that refuses a token the reply already has starts afresh over the whole input, and the run goes on.
#[test]
fn a_refused_replay_starts_the_grammar_afresh() {
    let prompt = encode_body("hello world");
    let (begins, scans) = grammar_after_more("", Some(101));
    assert_eq!(begins, [prompt.clone(), [prompt, vec![100, 101]].concat()]);
    assert_eq!(scans, [vec![100, 101], vec![100]]);
}

/// The IMAGE command: the key is the FNV-1a 64 of the bytes as 16 hex digits and the rows the fake gives; the
/// second time the same image the cache answers and the engine encoded once. A bad header answers IMAGE ERR and
/// the loop goes on.
#[test]
fn image_answers_the_key_and_the_rows_and_the_cache_avoids_a_second_encode() {
    let bytes = b"the fake image of the serve test";
    let key = fnv1a_key(bytes);
    let mut fake = fake_with(vec![EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    cmd_tx.send(image_cmd(bytes)).expect("the command goes through");
    check_line(&lines.next(), &["IMAGE", &key, &IMG_N_ROWS.to_string()]);

    // The second time: the cache answers, the engine encoded once.
    cmd_tx.send(image_cmd(bytes)).expect("the command goes through");
    check_line(&lines.next(), &["IMAGE", &key, &IMG_N_ROWS.to_string()]);
    assert_eq!(fake.encoded.len(), 1, "the second IMAGE came from the cache");
    assert_eq!(fake.encoded[0], bytes.to_vec());

    // A bad header: IMAGE ERR on one line, and the next request still works.
    cmd_tx.send(b"IMAGE not-a-length\n".to_vec()).expect("the command goes through");
    let line = lines.next();
    assert!(line.starts_with("IMAGE ERR "), "the line {line:?}");
    cmd_tx.send(image_cmd(bytes)).expect("the command goes through");
    check_line(&lines.next(), &["IMAGE", &key, &IMG_N_ROWS.to_string()]);

    // End of input: serve ends well.
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

/// An encode error answers IMAGE ERR with the engine's text on one line; nothing enters the cache and the next
/// request works.
#[test]
fn an_image_encode_error_answers_image_err_and_the_next_request_works() {
    let bytes = b"an image the fake cannot encode";
    let key = fnv1a_key(bytes);
    let mut fake = fake_with(vec![EOS]);
    fake.fail_image.store(true, Ordering::SeqCst);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    cmd_tx.send(image_cmd(bytes)).expect("the command goes through");
    check_line(
        &lines.next(),
        &["IMAGE", "ERR", "the", "fake", "cannot", "encode", "this", "image"],
    );

    // The next request works: the same bytes encode now, and the cache answers the time after.
    fake.fail_image.store(false, Ordering::SeqCst);
    cmd_tx.send(image_cmd(bytes)).expect("the command goes through");
    check_line(&lines.next(), &["IMAGE", &key, &IMG_N_ROWS.to_string()]);
    assert_eq!(fake.encoded.len(), 2, "the error left nothing in the cache");
    cmd_tx.send(image_cmd(bytes)).expect("the command goes through");
    check_line(&lines.next(), &["IMAGE", &key, &IMG_N_ROWS.to_string()]);
    assert_eq!(fake.encoded.len(), 2, "the cached answer encoded nothing");

    // End of input: serve ends well.
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

/// A PROMPT with images= replaces the <|image_pad|> id with the image's marks: the reply carries the new
/// length, and the run reads text, image, text in order.
#[test]
fn a_prompt_with_one_image_has_the_right_length_and_reads_text_image_text() {
    // The body has text after the image that the read reaches (the last token alone stays text and does not).
    let body = "a <|image_pad|> b c";
    let bytes = b"the one image of the prompt";
    let key = fnv1a_key(bytes);
    let pad = image_pad_id();
    let mark = engine_core::image_mark(bytes);
    let ids = encode_body(body);
    assert_eq!(
        ids.iter().filter(|&&id| id == pad).count(),
        1,
        "the body carries one <|image_pad|> token"
    );
    let pad_at = ids.iter().position(|&id| id == pad).expect("the pad sits in the ids");
    // The expected ids: the text before, the image's marks, the text after.
    let mut expected = ids[..pad_at].to_vec();
    for _ in 0..IMG_N_ROWS {
        expected.push(mark);
    }
    expected.extend_from_slice(&ids[pad_at + 1..]);
    let n = expected.len();

    let mut fake = fake_with(vec![EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    cmd_tx.send(image_cmd(bytes)).expect("the command goes through");
    check_line(&lines.next(), &["IMAGE", &key, &IMG_N_ROWS.to_string()]);

    cmd_tx
        .send(prompt_images_cmd(body, &[key]))
        .expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    cmd_tx
        .send(b"BGEN 0 10 temperature=0.0 #1\n".to_vec())
        .expect("the command goes through");
    check_run_lines(&mut lines, n);

    // The read: the text before the image, the image wholesale at its position, the text after (the last token
    // stays text, so it is not read).
    assert_eq!(
        fake.phase_calls,
        vec![
            PhaseCall::Prefill(ids[..pad_at].to_vec()),
            PhaseCall::PrefillImage {
                pos: pad_at as i64,
                n_rows: IMG_N_ROWS,
                width: IMG_WIDTH,
                nx: IMG_NX,
                ny: IMG_NY,
            },
            PhaseCall::Prefill(expected[pad_at + IMG_N_ROWS as usize..n - 1].to_vec()),
        ],
        "the read goes prefill, prefill_image, prefill in order"
    );

    // End of input: serve ends well.
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

/// A PROMPT whose images= key is not in the cache, or whose pads and keys differ in number, answers PROMPT
/// ERR and holds no prompt; the loop goes on.
#[test]
fn an_unknown_key_or_a_wrong_pad_count_answers_prompt_err() {
    let bytes_a = b"the first image";
    let bytes_b = b"the second image";
    let key_a = fnv1a_key(bytes_a);
    let key_b = fnv1a_key(bytes_b);
    let mut fake = fake_with(vec![EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    cmd_tx.send(image_cmd(bytes_a)).expect("the command goes through");
    check_line(&lines.next(), &["IMAGE", &key_a, &IMG_N_ROWS.to_string()]);
    cmd_tx.send(image_cmd(bytes_b)).expect("the command goes through");
    check_line(&lines.next(), &["IMAGE", &key_b, &IMG_N_ROWS.to_string()]);

    // The key is not in the cache.
    cmd_tx
        .send(prompt_images_cmd("a <|image_pad|> b", &["deadbeefdeadbeef".to_string()]))
        .expect("the command goes through");
    let line = lines.next();
    assert!(line.starts_with("PROMPT ERR "), "the line {line:?}");

    // One pad, two keys: the numbers differ.
    cmd_tx
        .send(prompt_images_cmd("a <|image_pad|> b", &[key_a.clone(), key_b.clone()]))
        .expect("the command goes through");
    let line = lines.next();
    assert!(line.starts_with("PROMPT ERR "), "the line {line:?}");

    // One key, no pad: the numbers differ too.
    cmd_tx
        .send(prompt_images_cmd("a b", std::slice::from_ref(&key_a)))
        .expect("the command goes through");
    let line = lines.next();
    assert!(line.starts_with("PROMPT ERR "), "the line {line:?}");

    // The loop goes on: a good prompt still works.
    let body = "a <|image_pad|> b";
    let mark = engine_core::image_mark(bytes_a);
    let ids = encode_body(body);
    let pad = image_pad_id();
    let pad_at = ids.iter().position(|&id| id == pad).expect("the pad sits in the ids");
    let n = ids.len() - 1 + IMG_N_ROWS as usize;
    cmd_tx
        .send(prompt_images_cmd(body, &[key_a]))
        .expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    let _ = (mark, pad_at);

    // End of input: serve ends well.
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

/// The grammar must never see a negative id: with images it gets a copy of the ids with every mark replaced by
/// the <|image_pad|> id; without images it gets the ids as today.
#[test]
fn the_grammar_never_sees_a_negative_id() {
    let body = "a <|image_pad|> b";
    let bytes = b"the image for the grammar";
    let key = fnv1a_key(bytes);
    let ids = encode_body(body);
    let pad = image_pad_id();
    let mut fake = fake_with(vec![EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    cmd_tx.send(image_cmd(bytes)).expect("the command goes through");
    check_line(&lines.next(), &["IMAGE", &key, &IMG_N_ROWS.to_string()]);

    // With the image: one pad of four rows becomes four marks, and the copy gives every mark back as the pad
    // id, so the grammar sees the pad four times and never a negative id.
    let pad_at = ids.iter().position(|&id| id == pad).expect("the pad sits in the ids");
    let mut expected_grammar = ids[..pad_at].to_vec();
    for _ in 0..IMG_N_ROWS {
        expected_grammar.push(pad);
    }
    expected_grammar.extend_from_slice(&ids[pad_at + 1..]);
    let n = expected_grammar.len();
    cmd_tx
        .send(prompt_images_cmd(body, &[key]))
        .expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    cmd_tx
        .send(b"BGEN 0 10 grammar=fake #1\n".to_vec())
        .expect("the command goes through");
    check_run_lines(&mut lines, n);
    assert_eq!(fake.grammar_begins.len(), 1);
    assert_eq!(
        fake.grammar_begins[0], expected_grammar,
        "every mark came back as the <|image_pad|> id"
    );

    // Without images: the grammar sees the ids as today.
    let body2 = "a b c";
    let ids2 = encode_body(body2);
    cmd_tx.send(prompt_cmd(body2)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "2", &ids2.len().to_string()]);
    cmd_tx
        .send(b"BGEN 0 10 grammar=fake #2\n".to_vec())
        .expect("the command goes through");
    check_run_lines(&mut lines, ids2.len());
    assert_eq!(fake.grammar_begins.len(), 2);
    assert_eq!(fake.grammar_begins[1], ids2);
    assert!(
        fake.grammar_begins.iter().all(|seen| seen.iter().all(|&id| id >= 0)),
        "the grammar never saw a negative id"
    );

    // End of input: serve ends well.
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}

/// The word penalty (logit_bias=LIST): the key sets it before the run and the run's end clears it - a stop
/// included - while a request without the key never reaches the call at all. The fake has no drafter, so
/// every window holds one token; the calls are read after the serve thread ends, when every call landed.
#[test]
fn word_bias_sets_on_the_key_and_leaves_at_the_end_of_the_request() {
    let body = "a <|im_start|> b";
    let n = encode_body(body).len();
    let body2 = "a b c";
    let n2 = encode_body(body2).len();
    let mut fake = fake_with(vec![EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    // Without the key: the run goes and no word penalty call happens at all.
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    cmd_tx.send(b"BGEN 0 10 #1\n".to_vec()).expect("the command goes through");
    check_run_lines(&mut lines, n);
    assert!(
        !fake.calls.iter().any(|call| matches!(call, FakeCall::Bias(_))),
        "no key, no call"
    );
    fake.calls.clear();

    // With the key: the set comes before the run's only window and the clear after it; the run ends with
    // stop, and the clear is the request's end.
    let list = "5:-4,7:-2";
    cmd_tx.send(prompt_cmd(body2)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "2", &n2.to_string()]);
    cmd_tx
        .send(format!("BGEN 0 10 logit_bias={list} #2\n").into_bytes())
        .expect("the command goes through");
    check_run_lines(&mut lines, n2);

    // End of input: serve ends well; then the calls are whole.
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
    assert_eq!(
        fake.calls,
        vec![
            FakeCall::Bias(Some(list.to_string())),
            FakeCall::Decode,
            FakeCall::Bias(None),
        ],
        "set before the run, cleared at its stop"
    );
}

/// The penalty holds only while the model thinks: when the thinking's end token is kept in a window, the
/// clear comes before the windows that follow it. The fake has no drafter, so one token is one window.
#[test]
fn word_bias_leaves_when_the_end_of_the_thinking_is_kept() {
    let body = "a b";
    let n = encode_body(body).len();
    let tag = think_close_id();
    let mut fake = fake_with(vec![100, tag, 102, EOS]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    let list = "5:-4";
    cmd_tx
        .send(format!("BGEN 0 10 logit_bias={list} #1\n").into_bytes())
        .expect("the command goes through");

    // The run: one token per window - 100, the thinking's end, 102 and the end token.
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    check_line(&lines.next(), &["BT", "0", "100"]);
    check_line(&lines.next(), &["BT", "0", &tag.to_string()]);
    check_line(&lines.next(), &["BT", "0", "102"]);
    check_line(&lines.next(), &["BT", "0", &EOS.to_string()]);
    check_line(&lines.next(), &["BDONE", "0", "4", "stop", "<ms>", "0", "0", "4", "0", "0", "0", "0"]);

    // End of input: serve ends well; then the calls are whole: the set came before the first window, the
    // clear right after the window that kept the thinking's end, and the two windows that follow it decoded
    // without it.
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
    assert_eq!(
        fake.calls,
        vec![
            FakeCall::Bias(Some(list.to_string())),
            FakeCall::Decode,
            FakeCall::Decode,
            FakeCall::Bias(None),
            FakeCall::Decode,
            FakeCall::Decode,
        ],
        "the penalty left with the thinking's end, before the windows that follow"
    );
}

/// An engine error ends the run: the penalty leaves too, and a request without the key that follows never
/// sees it. The PMATCH reply is the barrier: it answers once the worker ended the errored request.
#[test]
fn word_bias_leaves_after_an_error() {
    let body = "a b";
    let n = encode_body(body).len();
    let mut fake = fake_with(vec![EOS]);
    fake.fail_decode = true;
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    check_line(&lines.next(), &["PROMPT", "1", &n.to_string()]);
    let list = "5:-4";
    cmd_tx
        .send(format!("BGEN 0 10 logit_bias={list} #1\n").into_bytes())
        .expect("the command goes through");
    check_line(&lines.next(), &["RESUME", "0", &n.to_string(), "10"]);
    check_line(
        &lines.next(),
        &["DONE", "0", &n.to_string(), "<ms>", "0.0", "length", "0", "0", "0", "0", "0", "0", "0", "0.0", &n.to_string(), "0", "0", "<ms>"],
    );
    check_line(&lines.next(), &["BADM", "0", "2"]);
    assert_eq!(lines.next(), "ERR the fake cannot decode", "the run ends with the engine's error");

    // The barrier: the worker answers PMATCH once the errored request ended, penalty and all.
    cmd_tx.send(b"PMATCH 1\n".to_vec()).expect("the command goes through");
    assert!(lines.next().starts_with("PMATCH 1 "), "the barrier answers");
    assert_eq!(
        fake.calls,
        vec![FakeCall::Bias(Some(list.to_string())), FakeCall::Bias(None)],
        "the penalty left at the end of the errored request"
    );

    // The loop goes on: a request without the key runs - the errored one left no conversation to reuse -
    // and never calls the penalty.
    fake.fail_decode = false;
    cmd_tx.send(b"BGEN 0 10 #1\n".to_vec()).expect("the command goes through");
    check_run_lines(&mut lines, n);

    // End of input: serve ends well; then the calls are whole.
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
    assert_eq!(
        fake.calls,
        vec![
            FakeCall::Bias(Some(list.to_string())),
            FakeCall::Bias(None),
            FakeCall::Decode,
        ],
        "the errored request left no penalty for the one that follows"
    );
}
