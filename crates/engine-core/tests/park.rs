//! The drawer: parked conversations come back when a later input resumes there. The serve tests run against the
//! protocol with a fake engine that holds cells and running state, so a wrong restore gives wrong tokens; the
//! rules in park.rs are pure and tested without an engine.

use engine_core::{
    park_budget_mib, serve, Admitted, Drawer, E5Api, Parked, Snapshot, MIN_PARK_TOKENS,
};
use engine_tokenizer::Tokenizer;
use std::ffi::{c_char, c_void, CString};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::io::{BufRead, Read};

/// The fake model's vocabulary: the logits buffer is this many floats.
const VOCAB: i32 = 300;

/// The running state holds the last STATE_TAIL tokens, four bytes each.
const STATE_TAIL: usize = 6;
const STATE_BYTES: usize = STATE_TAIL * 4;

/// The context the serve checks run over.
const CONTEXT: i64 = 4096;

/// The end token: the fake never emits it, every run ends with length.
const _EOS: i32 = 200;

/// The tokens the fake decode emits, picked by the running state's mix: " beta" (13053) and " alpha" (8029).
/// Both round trip through the tokenizer alone and repeated, and both start with a space, so a body plus the
/// reply plus a new turn re-encodes to the old tokens plus the new ones.
const SAFE: [i32; 2] = [13053, 8029];

/// Every test takes this lock: the serve tests read E5_PARK_MIB when their serve starts, and the budget tests
/// change it, so no two tests may run at once.
static SERIAL: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The mix the fake decode turns the running state into: the emitted tokens depend on every token read and
/// generated so far, so a wrong restore gives wrong tokens.
fn mix(hist: &[i32], tail: &[i32]) -> i64 {
    hist.iter()
        .map(|&t| t as i64)
        .sum::<i64>()
        * 31
        + tail.iter().map(|&t| t as i64).sum::<i64>() * 7
        + hist.len() as i64
}

fn emit_for(hist: &[i32], tail: &[i32], n: usize) -> Vec<i32> {
    let idx = ((mix(hist, tail) % 2) + 2) % 2;
    vec![SAFE[idx as usize]; n]
}

/// The last STATE_TAIL tokens of hist, the running state.
fn tail_of(hist: &[i32]) -> Vec<i32> {
    let from = hist.len().saturating_sub(STATE_TAIL);
    hist[from..].to_vec()
}

/// The bytes the running state holds: the budget tests' knob, else STATE_BYTES.
fn state_size_of(fake: &Fake) -> usize {
    if fake.state_size > 0 {
        fake.state_size
    } else {
        STATE_BYTES
    }
}

/// The reply the fake gives over `input` when the run generates `n` tokens: the read fills the cells with the
/// input but the anchor, the first window takes the anchor, and the fake updates its state with every token it
/// emits, one window per token here (the drafter gives nothing).
fn simulate_reply(input: &[i32], n: usize) -> Vec<i32> {
    let mut hist = input.to_vec();
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let tail = tail_of(&hist);
        let token = emit_for(&hist, &tail, 1)[0];
        out.push(token);
        hist.push(token);
    }
    out
}

/// The conversation a run leaves: the input plus every generated token but the last one, which was never fed.
fn conv_live(input: &[i32], bt: &[i32]) -> Vec<i32> {
    input
        .iter()
        .chain(bt[..bt.len().saturating_sub(1)].iter())
        .copied()
        .collect()
}

/// The fake engine: it holds the tokens read so far as the cells, the last STATE_TAIL of them as the running
/// state, and emits tokens the state picks. Cells save under an id and restore by it; a wrong restore (a wrong
/// id, a save that failed, a restore that failed) leaves the tokens and the state apart, and the decode picks
/// differently.
struct Fake {
    /// The anchor of the run in read: the first window decodes it, so the cells take it then.
    anchor_pending: bool,
    error: String,
    max_window: i32,
    /// The tokens the cells hold, in order: every token read and generated so far.
    hist: Vec<i32>,
    /// The running state: the last STATE_TAIL tokens of hist.
    tail: Vec<i32>,
    /// The cells saved under each id.
    cells: Vec<(i64, Vec<i32>)>,
    next_id: i64,
    /// The tokens every prefill read, in order.
    prefills: Vec<Vec<i32>>,
    /// Every call the api saw, in order.
    calls: Vec<String>,
    /// The reader channel the fake feeds STOP through.
    reader_tx: Option<mpsc::Sender<Vec<u8>>>,
    stop_ptr: *const i32,
    stop_on_prefill: Option<usize>,
    stop_sent: bool,
    prefill_count: usize,
    /// When up, cells_save fails.
    fail_save: bool,
    /// When up, state_save fails after a good cells_save: the park fails with the cells already saved.
    fail_state_save: bool,
    /// When up, cells_restore fails.
    fail_restore: bool,
    /// When up, state_restore fails after cells_restore was good: the card holds a mix.
    fail_state_restore: bool,
    /// When positive, cells_bytes gives positions * this many MiB (for the budget tests).
    cells_mib_per_pos: i64,
    /// When positive, the running state and every snapshot hold this many bytes (the budget tests size the
    /// snapshots against the budget); 0 means STATE_BYTES.
    state_size: usize,
}

fn fake_new() -> Fake {
    Fake {
        error: String::new(),
        max_window: 21,
        hist: Vec::new(),
        anchor_pending: false,
        tail: Vec::new(),
        cells: Vec::new(),
        next_id: 0,
        prefills: Vec::new(),
        calls: Vec::new(),
        reader_tx: None,
        stop_ptr: std::ptr::null(),
        stop_on_prefill: None,
        stop_sent: false,
        prefill_count: 0,
        fail_save: false,
        fail_state_save: false,
        fail_restore: false,
        fail_state_restore: false,
        cells_mib_per_pos: 0,
        state_size: 0,
    }
}

extern "C" fn fake_prepare(_ctx: *mut c_void, _slot: i32) -> i32 {
    0
}

extern "C" fn fake_max_window(ctx: *mut c_void, _slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push("max_window".to_string());
    fake.max_window
}

extern "C" fn fake_kv_back(ctx: *mut c_void, _slot: i32, positions: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("kv_back {positions}"));
    0
}

extern "C" fn fake_round_begin(ctx: *mut c_void, _slot: i32, _running: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push("round_begin".to_string());
    0
}

extern "C" fn fake_prefill(
    ctx: *mut c_void,
    _slot: i32,
    tokens: *const i32,
    n: i32,
    pos: i64,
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
    fake.calls.push(format!("prefill {} {}", pos, seen.len()));
    fake.prefills.push(seen.to_vec());
    // The cells hold the tokens from pos on: the read overwrites what was below pos.
    fake.hist.truncate(pos.max(0) as usize);
    fake.hist.extend_from_slice(seen);
    fake.tail = tail_of(&fake.hist);
    fake.anchor_pending = true;
    fake.prefill_count += 1;
    if !fake.stop_sent && fake.stop_on_prefill == Some(fake.prefill_count) && !stop.is_null() {
        // SAFETY: the pointer is the flag the caller owns for the call; the fake only reads it.
        fake.stop_ptr = stop;
        send_control(fake, "STOP\n");
        while unsafe { (*(fake.stop_ptr as *const AtomicI32)).load(Ordering::SeqCst) } == 0 {
            std::hint::spin_loop();
        }
        fake.stop_sent = true;
    }
    0
}

extern "C" fn fake_state_bytes(ctx: *mut c_void, _slot: i32) -> i64 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push("state_bytes".to_string());
    state_size_of(fake) as i64
}

extern "C" fn fake_state_save(
    ctx: *mut c_void,
    _slot: i32,
    pos: i64,
    buf: *mut u8,
    cap: i64,
    len: *mut i64,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("state_save {pos}"));
    if fake.fail_state_save {
        fake.error = "the fake cannot save the state".to_string();
        return 1;
    }
    let size = state_size_of(fake);
    if cap < size as i64 {
        fake.error = format!("the fake state is {} bytes, the buffer holds {}", size, cap);
        return 1;
    }
    // The running state: the last STATE_TAIL tokens, four bytes each, zero-padded up to the state's size.
    let mut pattern = vec![0u8; size];
    for (at, value) in fake.tail.iter().take(STATE_TAIL).enumerate() {
        pattern[at * 4..at * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    // SAFETY: buf holds cap >= size live bytes the caller owns for the call, and len is the caller's own.
    unsafe {
        std::slice::from_raw_parts_mut(buf, size).copy_from_slice(&pattern);
        if !len.is_null() {
            *len = size as i64;
        }
    }
    0
}

extern "C" fn fake_state_restore(
    ctx: *mut c_void,
    _slot: i32,
    pos: i64,
    buf: *const u8,
    len: i64,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("state_restore {pos}"));
    if fake.fail_state_restore {
        fake.error = "the fake cannot restore the state".to_string();
        return 1;
    }
    let size = state_size_of(fake);
    if len != size as i64 {
        fake.error = format!("the fake state is {} bytes, the buffer holds {}", size, len);
        return 1;
    }
    // SAFETY: buf holds len live bytes the caller owns for the call.
    let bytes: &[u8] = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    let mut tail = Vec::with_capacity(STATE_TAIL);
    for chunk in bytes.chunks(4).take(STATE_TAIL) {
        tail.push(i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    fake.tail = tail;
    0
}

extern "C" fn fake_end_prompt(ctx: *mut c_void, _slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push("end_prompt".to_string());
    0
}

extern "C" fn fake_decode(
    ctx: *mut c_void,
    _slot: i32,
    tokens: *const i32,
    n: i32,
    _pos: i64,
    row_tokens: *mut i32,
    logits: *mut f32,
    _own_drafts: i32,
    _sampling: *const engine_core::E5Sampling,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("decode {n}"));
    // The first window of a run decodes the anchor, the last input token: the cells take it then, as the
    // conversation's live holds it.
    if fake.anchor_pending && n > 0 {
        // SAFETY: tokens is the caller's own window of n >= 1 ids for the call.
        let anchor = unsafe { *(tokens as *const i32) };
        fake.hist.push(anchor);
        fake.tail = tail_of(&fake.hist);
        fake.anchor_pending = false;
    }
    // The pick comes from the running state: a wrong restore gives wrong tokens.
    let emitted = emit_for(&fake.hist, &fake.tail, n.max(0) as usize);
    // SAFETY: the caller gives n row_tokens slots and, when logits is not null, the vocabulary's floats.
    unsafe {
        for (row, token) in std::slice::from_raw_parts_mut(row_tokens, n as usize).iter_mut().zip(emitted.iter()) {
            *row = *token;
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
    fake.hist.extend_from_slice(&emitted);
    fake.tail = tail_of(&fake.hist);
    0
}

/// The fake model has no drafter: the draft call answers with no drafts, and own_window is never reached.
extern "C" fn fake_draft(
    ctx: *mut c_void,
    _slot: i32,
    _anchor: i32,
    _pos: i64,
    _want: i32,
    _ids: *mut i32,
    _chance: *mut f32,
    _cap: i32,
    n: *mut i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push("draft".to_string());
    // SAFETY: n points at one live i32 the caller owns for the call.
    unsafe { *n = 0 };
    0
}

extern "C" fn fake_own_window(ctx: *mut c_void, _slot: i32, _chance: *const f32, _n: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push("own_window".to_string());
    0
}

extern "C" fn fake_kept(ctx: *mut c_void, _slot: i32, rows: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("kept {rows}"));
    0
}

extern "C" fn fake_kv_trim(ctx: *mut c_void, _slot: i32, positions: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("kv_trim {positions}"));
    0
}

extern "C" fn fake_trim_kv(ctx: *mut c_void, _slot: i32, keep: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("trim_kv {keep}"));
    0
}

extern "C" fn fake_kv_room_take(ctx: *mut c_void, _slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push("kv_room_take".to_string());
    0
}

extern "C" fn fake_cells_bytes(ctx: *mut c_void, _slot: i32, positions: i64) -> i64 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("cells_bytes {positions}"));
    if fake.cells_mib_per_pos > 0 {
        positions * fake.cells_mib_per_pos * (1i64 << 20)
    } else {
        positions * 4 + 1
    }
}

extern "C" fn fake_cells_save(ctx: *mut c_void, _slot: i32, positions: i64, id: *mut i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("cells_save {positions}"));
    if fake.fail_save {
        fake.error = "the fake cannot save the cells".to_string();
        return 1;
    }
    let fresh = fake.next_id;
    fake.next_id += 1;
    fake.cells.push((fresh, fake.hist.clone()));
    // SAFETY: id is the caller's own i64 for the call.
    unsafe { *id = fresh };
    0
}

extern "C" fn fake_cells_restore(ctx: *mut c_void, _slot: i32, id: i64, positions: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("cells_restore {id} {positions}"));
    if fake.fail_restore {
        fake.error = "the fake cannot restore the cells".to_string();
        return 1;
    }
    match fake.cells.iter().find(|(saved, _)| *saved == id) {
        Some((_, saved)) => {
            fake.hist = saved.clone();
            fake.tail = tail_of(&fake.hist);
            0
        }
        None => {
            fake.error = format!("the fake holds no cells under {id}");
            1
        }
    }
}

extern "C" fn fake_cells_drop(ctx: *mut c_void, id: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(format!("cells_drop {id}"));
    fake.cells.retain(|(saved, _)| *saved != id);
    0
}

extern "C" fn fake_set_history(ctx: *mut c_void, _slot: i32, _tokens: *const i32, _n: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push("set_history".to_string());
    // The running state after a restore: the last tokens of the cells just restored.
    fake.tail = tail_of(&fake.hist);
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

/// Feeds one control line (STOP) to the reader channel, when the fake has one.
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
        grammar_begin: None,
        grammar_end: None,
        grammar_scan: None,
        grammar_redraw: None,
        grammar_refine: None,
        round_begin: Some(fake_round_begin),
        image_encode: None,
        image_rows: None,
        images_done: None,
        prefill_image: None,
        last_error: Some(fake_last_error),
        capture_on: None,
        capture_rows: None,
        cells_bytes: Some(fake_cells_bytes),
        cells_save: Some(fake_cells_save),
        cells_restore: Some(fake_cells_restore),
        cells_drop: Some(fake_cells_drop),
        set_history: Some(fake_set_history),
        vram_keep: None,
        logit_bias: None,
    };
    (api, ptr)
}

/// The fake engine's ctx is a raw pointer, so the Engine is not Send on its own. The test owns the fake and
/// touches neither the fake nor the engine while serve runs, so the wrapper is safe to send to the serve thread.
struct SendEngine(engine_core::Engine);
unsafe impl Send for SendEngine {}

/// The tokenizer folder the repo uses for the tokenizer tests.
fn tokenizer_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/qwen4-tokenizer")
}

/// A reader fed by a channel: the fake engine sends STOP through it, the test sends the commands.
struct ChanReader {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    closed: bool,
}

impl Read for ChanReader {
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

impl BufRead for ChanReader {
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

/// A PROMPT command with no header words: the line, the newline and exactly <len> bytes of body.
fn prompt_cmd(body: &str) -> Vec<u8> {
    let mut command = format!("PROMPT {}\n", body.len()).into_bytes();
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
    let engine = SendEngine(engine_core::Engine::new(api));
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
            &[200],
            true,
        )
    });
    (cmd_tx, Lines { rx: out_rx, acc: Vec::new() }, handle)
}

/// The tokenizer, kept by the test so every body encodes over one load.
struct Tk(Tokenizer);

impl Tk {
    fn load() -> Tk {
        Tk(Tokenizer::load(tokenizer_dir()).expect("the tokenizer loads"))
    }

    fn encode(&mut self, body: &str) -> Vec<i32> {
        self.0
            .encode([(body, true)].into_iter())
            .iter()
            .map(|&id| id as i32)
            .collect()
    }

    /// The text of one token, as the reply would render it.
    fn text_of(&mut self, id: i32) -> String {
        let bytes = self
            .0
            .token_bytes(id as u32)
            .unwrap_or_else(|| panic!("token {id} has no bytes"))
            .to_vec();
        String::from_utf8_lossy(&bytes).to_string()
    }
}

/// One PROMPT, PMATCH and BGEN turn: the handle's prompt, the reuse point PMATCH answered, the resume point the
/// run read from, the tokens it generated, and how it ended.
struct Turn {
    pmatch: usize,
    resume: usize,
    bt: Vec<i32>,
}

fn turn(cmd_tx: &mpsc::Sender<Vec<u8>>, lines: &mut Lines, handle: u64, body: &str, max: i64) -> Turn {
    cmd_tx.send(prompt_cmd(body)).expect("the command goes through");
    let prom = lines.next();
    let words: Vec<&str> = prom.split(' ').collect();
    assert_eq!(words.len(), 3, "the PROMPT reply {prom:?}");
    assert_eq!(words[1], handle.to_string(), "the PROMPT reply {prom:?}");
    let n: usize = words[2].parse().expect("the prompt length");
    cmd_tx.send(format!("PMATCH {handle}\n").into_bytes()).expect("the command goes through");
    let pm = lines.next();
    assert!(pm.starts_with(&format!("PMATCH {handle} 0:")), "the PMATCH reply {pm:?}");
    let pmatch: usize = pm.rsplit(':').next().expect("the point").parse().expect("the point is a number");
    cmd_tx
        .send(format!("BGEN 0 {max} #{handle}\n").into_bytes())
        .expect("the command goes through");
    let resume_line = lines.next();
    let words: Vec<&str> = resume_line.split(' ').collect();
    assert_eq!(words.len(), 4, "the RESUME line {resume_line:?}");
    assert_eq!(words[2], n.to_string(), "the RESUME line {resume_line:?}");
    let resume: usize = words[1].parse().expect("the resume point");
    let done = lines.next();
    let words: Vec<&str> = done.split(' ').collect();
    assert_eq!(words.len(), 18, "the DONE line {done:?}");
    cmd_tx.send(format!("PFREE {handle}\n").into_bytes()).expect("the command goes through");
    let mut bt = Vec::new();
    loop {
        let line = lines.next();
        if line == "BADM 0 2" {
            continue;
        }
        if let Some(ids) = line.strip_prefix("BT 0 ") {
            bt.extend(ids.split(' ').map(|id| id.parse::<i32>().expect("a token")));
        } else {
            assert!(line.starts_with("BDONE 0 "), "the line after the BTs: {line:?}");
            let words: Vec<&str> = line.split(' ').collect();
            assert_eq!(words[3], "length", "the run ends with length: {line:?}");
            break;
        }
    }
    Turn { pmatch, resume, bt }
}

/// The bodies: each holds more than MIN_PARK_TOKENS tokens, and no two share a first token.
fn body_a(tk: &mut Tk) -> (String, Vec<i32>) {
    let body = "alpha ".repeat(2200);
    let ids = tk.encode(&body);
    assert!(ids.len() >= MIN_PARK_TOKENS, "body A holds {} tokens", ids.len());
    (body, ids)
}

fn body_b(tk: &mut Tk) -> (String, Vec<i32>) {
    let body = "beta ".repeat(2200);
    let ids = tk.encode(&body);
    assert!(ids.len() >= MIN_PARK_TOKENS, "body B holds {} tokens", ids.len());
    (body, ids)
}

/// The second turn of a chat: the first turn's body, the reply the first turn generated as text, and the new
/// text. The construction the test relies on: it re-encodes to the live tokens plus the new text.
fn next_body(tk: &mut Tk, first: &str, reply: &[i32], new: &str) -> String {
    let mut text = String::new();
    for &id in reply {
        text.push_str(&tk.text_of(id));
    }
    format!("{first}{text}{new}")
}

/// The budget tests and the pure rules.

#[test]
fn the_budget_comes_from_the_environment() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    assert_eq!(park_budget_mib(), 4096, "missing means the default");
    std::env::set_var("E5_PARK_MIB", "0");
    assert_eq!(park_budget_mib(), 0, "0 turns it off");
    std::env::set_var("E5_PARK_MIB", "123");
    assert_eq!(park_budget_mib(), 123, "the number parses");
    std::env::set_var("E5_PARK_MIB", "abc");
    assert_eq!(park_budget_mib(), 4096, "unparseable means the default");
    std::env::remove_var("E5_PARK_MIB");
}

#[test]
fn the_oldest_leaves_first_and_the_too_large_never_parks() {
    let _g = lock();
    let entry = |id: i64, bytes: usize| Parked {
        live: vec![id as i32],
        snapshots: Vec::<Snapshot>::new(),
        state: vec![0u8; 4],
        cells_id: id,
        bytes,
        tick: 0,
    };
    // Drawer::new takes MiB, so the pure rule is tested with a budget of 1 MiB and entries sized against it:
    // the budget holds two entries of half a MiB, and the third puts the oldest out.
    let meg = 1usize << 20;
    let mut drawer = Drawer::new(1);
    assert_eq!(drawer.budget_bytes(), meg);
    match drawer.admit(entry(1, meg / 2)) {
        Admitted::In { evicted } => assert!(evicted.is_empty()),
        Admitted::TooBig => panic!("half the budget parks"),
    }
    match drawer.admit(entry(2, meg / 2)) {
        Admitted::In { evicted } => assert!(evicted.is_empty(), "both fit"),
        Admitted::TooBig => panic!("half the budget parks"),
    }
    match drawer.admit(entry(3, meg / 2)) {
        Admitted::In { evicted } => {
            assert_eq!(evicted.len(), 1);
            assert_eq!(evicted[0].cells_id, 1, "the one parked longest ago leaves first");
        }
        Admitted::TooBig => panic!("the third fits once the oldest leaves"),
    }
    assert_eq!(drawer.entries().len(), 2);
    assert_eq!(drawer.entries()[0].cells_id, 2, "the entries keep the order they parked in");
    // Larger than the whole budget: not parked.
    match drawer.admit(entry(4, meg + 1)) {
        Admitted::TooBig => {}
        Admitted::In { .. } => panic!("one byte over the budget never parks"),
    }
    // The best resume point among the entries, and the prefixes that leave.
    let mut drawer = Drawer::new(1);
    let mut short = entry(1, 10);
    short.live = vec![1, 2, 3];
    let mut long = entry(2, 10);
    long.live = vec![1, 2, 3, 4, 5];
    drawer.admit(short);
    drawer.admit(long);
    let input = vec![1, 2, 3, 4, 5, 6];
    assert_eq!(drawer.best_resume(&input, 0), Some((5, 1)), "the later point wins");
    let live = vec![1, 2, 3, 4, 5, 6, 7];
    let gone = drawer.drop_prefixes(&live);
    assert_eq!(gone.len(), 2, "both are prefixes of the conversation now live");
    assert!(drawer.entries().is_empty());
    // The shared rule: a point at or below the current one never comes back, and a point below half of the
    // entry's own live never comes back either — a conversation parked for its beginning only would be cut.
    let mut drawer = Drawer::new(1);
    let mut whole = entry(1, 10);
    whole.live = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    whole.snapshots = vec![
        Snapshot { pos: 3, bytes: Vec::new() },
        Snapshot { pos: 6, bytes: Vec::new() },
    ];
    drawer.admit(whole);
    // The input shares 4 tokens with the entry: the point is the snapshot at 3, below half of 10.
    let input = vec![1, 2, 3, 4, 9, 9];
    assert_eq!(drawer.best_resume(&input, 0), None, "a point below half of its own live never comes back");
    assert_eq!(drawer.best_resume(&input, 4), None, "a point at or below the current one never comes back");
    // The input shares 6 tokens: the point is the snapshot at 6, half of 10.
    let input = vec![1, 2, 3, 4, 5, 6, 9];
    assert_eq!(drawer.best_resume(&input, 0), Some((6, 0)), "a point at half or more comes back");
}

/// The serve tests.

#[test]
fn alternating_chats_read_only_what_is_new_and_agree_with_themselves_alone() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    let (body_a, a1) = body_a(&mut tk);
    let (body_b, b1) = body_b(&mut tk);
    let suffix_a = tk.encode(" 2");
    let suffix_b = tk.encode(" 3");

    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    // The two start lines.
    let info = lines.next();
    assert!(info.starts_with("INFO context=4096"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY 4096"), "the READY line: {ready:?}");

    // Run 1: A alone on the card. It reads the whole body.
    let t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    assert_eq!(t1.pmatch, 0);
    assert_eq!(t1.resume, 0);
    assert_eq!(t1.bt, simulate_reply(&a1, 3), "the first reply");
    let live_a = conv_live(&a1, &t1.bt);

    // The second turn of A: the first turn's tokens plus the new text. The construction the test relies on.
    let body_a2 = next_body(&mut tk, &body_a, &t1.bt, " 2");
    let a2 = tk.encode(&body_a2);
    let mut want: Vec<i32> = a1.iter().chain(t1.bt.iter()).copied().collect();
    want.extend_from_slice(&suffix_a);
    assert_eq!(a2, want, "body A turn 2 re-encodes to the live tokens plus the new text");

    // Run 2: B takes the card. A parks; B reads the whole input.
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    assert_eq!(t2.pmatch, 0);
    assert_eq!(t2.resume, 0, "B reads the whole input");
    assert_eq!(fake.prefills.last().unwrap(), &b1[..b1.len() - 1], "B's prefill is the whole body B");
    assert_eq!(t2.bt, simulate_reply(&b1, 3), "the reply of B");
    let live_b = conv_live(&b1, &t2.bt);

    let body_b2 = next_body(&mut tk, &body_b, &t2.bt, " 3");
    let b2 = tk.encode(&body_b2);
    let mut want: Vec<i32> = b1.iter().chain(t2.bt.iter()).copied().collect();
    want.extend_from_slice(&suffix_b);
    assert_eq!(b2, want, "body B turn 2 re-encodes to the live tokens plus the new text");

    // Run 3: A returns. A parks B, A comes back, and only the new text is read.
    let t3 = turn(&cmd_tx, &mut lines, 3, &body_a2, 3);
    assert_eq!(t3.pmatch, live_a.len(), "PMATCH answers the parked point");
    assert_eq!(t3.resume, live_a.len(), "A resumes where it parked");
    assert_eq!(fake.prefills.last().unwrap(), &a2[live_a.len()..a2.len() - 1], "only what is new is read");
    assert_eq!(t3.bt, simulate_reply(&a2, 3), "the reply of A turn 2");
    let live_a2 = conv_live(&a2, &t3.bt);

    // Run 4: B returns the same way.
    let t4 = turn(&cmd_tx, &mut lines, 4, &body_b2, 3);
    assert_eq!(t4.pmatch, live_b.len());
    assert_eq!(t4.resume, live_b.len());
    assert_eq!(fake.prefills.last().unwrap(), &b2[live_b.len()..b2.len() - 1], "only what is new is read");
    assert_eq!(t4.bt, simulate_reply(&b2, 3), "the reply of B turn 2");
    let live_b2 = conv_live(&b2, &t4.bt);

    // The calls: every park saved the state and the cells (the save is a copy, the card is never trimmed);
    // every bring-back restored the cells, the state, set the history and freed the cells; A2 still parks.
    assert!(fake.calls.iter().filter(|c| c.starts_with("cells_save")).count() == 3, "the calls: {:?}", fake.calls);
    assert_eq!(fake.calls.iter().filter(|c| c.starts_with("cells_restore")).count(), 2);
    assert_eq!(fake.calls.iter().filter(|c| c.starts_with("cells_drop")).count(), 2, "each bring-back frees the cells: {:?}", fake.calls);
    assert!(!fake.calls.iter().any(|c| c.as_str() == "kv_trim 0"), "the save is a copy: {:?}", fake.calls);
    assert_eq!(fake.calls.iter().filter(|c| c.starts_with("state_save")).count(), 3);
    assert_eq!(fake.calls.iter().filter(|c| c.as_str() == "set_history").count(), 2);
    // The order of a bring-back, session_swap.cpp swap_in's: cells_restore, state_restore, set_history, and the
    // cells leave after it.
    let first_restore = fake.calls.iter().position(|c| c.starts_with("cells_restore")).expect("a cells_restore");
    assert!(fake.calls[first_restore..first_restore + 4]
        .iter()
        .zip(["cells_restore", "state_restore", "set_history", "cells_drop"])
        .all(|(c, want)| c.starts_with(want)), "the order: {:?}", &fake.calls[first_restore..first_restore + 4]);
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
    // The drawer holds A2: exactly the cells the drawer lists, no more.
    assert_eq!(fake.cells.len(), 1, "the cells held: {:?}", fake.cells.iter().map(|(id, c)| (*id, c.len())).collect::<Vec<_>>());

    // The same two chats alone on engines of their own: the replies are the same.
    let mut alone_a = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut alone_a);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");
    let s1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    assert_eq!(s1.bt, t1.bt, "A alone gives the same first reply");
    let s2 = turn(&cmd_tx, &mut lines, 2, &body_a2, 3);
    assert_eq!(s2.resume, live_a.len(), "A alone continues without a new call");
    assert_eq!(s2.bt, t3.bt, "A alone gives the same second reply");
    assert!(!alone_a.calls.iter().any(|c| c.starts_with("cells_")), "A alone never parks");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");

    let mut alone_b = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut alone_b);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");
    let s1 = turn(&cmd_tx, &mut lines, 1, &body_b, 3);
    assert_eq!(s1.bt, t2.bt, "B alone gives the same first reply");
    let s2 = turn(&cmd_tx, &mut lines, 2, &body_b2, 3);
    assert_eq!(s2.resume, live_b.len());
    assert_eq!(s2.bt, t4.bt, "B alone gives the same second reply");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
    let _ = live_a2;
    let _ = live_b2;
}

#[test]
fn a_conversation_that_only_grows_makes_no_new_call() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    let (body_a, a1) = body_a(&mut tk);
    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    let live_a = conv_live(&a1, &t1.bt);
    let body_a2 = next_body(&mut tk, &body_a, &t1.bt, " 2");
    let a2 = tk.encode(&body_a2);

    // The input continues the conversation: no new call at all, exactly what is done today.
    let before = fake.calls.len();
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_a2, 3);
    assert_eq!(t2.pmatch, live_a.len(), "PMATCH shows the reuse");
    assert_eq!(t2.resume, live_a.len(), "the run continues at the end");
    assert_eq!(fake.prefills.last().unwrap(), &a2[live_a.len()..a2.len() - 1], "only what is new is read");
    let new_calls = &fake.calls[before..];
    assert!(
        !new_calls.iter().any(|c| c.starts_with("cells_") || c.starts_with("state_save") || c.starts_with("state_bytes") || c.as_str() == "kv_trim 0"),
        "the growing run makes no new call: {new_calls:?}"
    );
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

#[test]
fn the_budget_off_makes_the_same_calls_in_the_same_order() {
    let _g = lock();
    std::env::set_var("E5_PARK_MIB", "0");
    let mut tk = Tk::load();
    let (body_a, _a1) = body_a(&mut tk);
    let (body_b, b1) = body_b(&mut tk);
    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    // The same A, B, A sequence as the drawer test: with the budget off, every run reads what today reads.
    let t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    assert_eq!(t1.resume, 0);
    let body_a2 = next_body(&mut tk, &body_a, &t1.bt, " 2");
    let a2 = tk.encode(&body_a2);
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    assert_eq!(t2.resume, 0, "B reads the whole input, as today");
    assert_eq!(fake.prefills.last().unwrap(), &b1[..b1.len() - 1]);
    let t3 = turn(&cmd_tx, &mut lines, 3, &body_a2, 3);
    assert_eq!(t3.resume, 0, "A turn 2 reads the whole input, as today: nothing parked");
    assert_eq!(fake.prefills.last().unwrap(), &a2[..a2.len() - 1]);
    assert_eq!(t3.pmatch, 0, "PMATCH sees the live conversation only");

    // No call a park would make: no cells call, no state save outside a snapshot, no kv_trim(0).
    assert!(!fake.calls.iter().any(|c| c.starts_with("cells_")), "the calls: {:?}", fake.calls);
    assert!(!fake.calls.iter().any(|c| c.starts_with("state_save") || c.starts_with("state_bytes")), "the calls: {:?}", fake.calls);
    assert!(!fake.calls.iter().any(|c| c.as_str() == "kv_trim 0"), "the calls: {:?}", fake.calls);
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    std::env::remove_var("E5_PARK_MIB");
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

#[test]
fn the_budget_drops_the_oldest_and_the_too_large_never_parks() {
    let _g = lock();
    // Every entry is positions MiB: a budget of 3000 MiB holds one 2201 MiB entry and no two.
    std::env::set_var("E5_PARK_MIB", "3000");
    let mut tk = Tk::load();
    let (body_a, _a1) = body_a(&mut tk);
    let (body_b, _b1) = body_b(&mut tk);
    let body_c = "gamma ".repeat(2200);
    let mut fake = fake_new();
    fake.cells_mib_per_pos = 1;
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let _t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    let _t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    // The third run parks B: the drawer passes the budget, and the one parked longest ago (A, id 0) leaves.
    let _t3 = turn(&cmd_tx, &mut lines, 3, &body_c, 3);
    assert!(fake.calls.iter().any(|c| c.as_str() == "cells_drop 0"), "the oldest left: {:?}", fake.calls);
    assert_eq!(fake.calls.iter().filter(|c| c.starts_with("cells_save")).count(), 2, "A and B parked: {:?}", fake.calls);
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    std::env::remove_var("E5_PARK_MIB");
    handle_join.join().expect("the serve thread ends").expect("serve ends well");

    // Larger than the whole budget: not parked, and no save happens at all.
    std::env::set_var("E5_PARK_MIB", "1");
    let mut fake = fake_new();
    fake.cells_mib_per_pos = 1;
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");
    let _t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    assert_eq!(t2.resume, 0, "the run reads the whole input");
    assert!(fake.calls.iter().any(|c| c.starts_with("cells_bytes")), "the size was asked");
    assert!(!fake.calls.iter().any(|c| c.starts_with("cells_save")), "no save: {:?}", fake.calls);
    assert!(!fake.calls.iter().any(|c| c.starts_with("state_save")), "no save: {:?}", fake.calls);
    assert!(!fake.calls.iter().any(|c| c.as_str() == "kv_trim 0"), "no trim: {:?}", fake.calls);
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    std::env::remove_var("E5_PARK_MIB");
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

/// The snapshots count in the budget: an entry whose cells and running state fit but whose snapshots push it
/// over never parks, and no save happens at all — the reply is correct and the run goes on.
#[test]
fn the_snapshots_count_in_the_budget_and_an_entry_over_it_never_parks() {
    let _g = lock();
    // The budget is 1 MiB and every state and every snapshot holds 700000 bytes: A's cells plus one state fit
    // the budget, but the state plus one snapshot does not, so A never parks.
    std::env::set_var("E5_PARK_MIB", "1");
    let mut tk = Tk::load();
    // A body with one <|im_start|> past 2048: the run leaves one snapshot at that position.
    let body_a = format!("{}<|im_start|>{}", "alpha ".repeat(2100), "beta ".repeat(100));
    let a1 = tk.encode(&body_a);
    assert!(a1.len() >= MIN_PARK_TOKENS, "body A holds {} tokens", a1.len());
    let (body_b, b1) = body_b(&mut tk);
    let mut fake = fake_new();
    fake.state_size = 700000;
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let _t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    // The run left exactly one snapshot: one state_save for it, the only one so far.
    assert_eq!(
        fake.calls.iter().filter(|c| c.starts_with("state_save")).count(),
        1,
        "the calls: {:?}",
        fake.calls
    );

    // B takes the card: A would park, but with its snapshot counted the entry is over the 1 MiB budget.
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    assert_eq!(t2.resume, 0, "the run reads the whole input");
    assert_eq!(fake.prefills.last().unwrap(), &b1[..b1.len() - 1], "the whole input is read");
    assert_eq!(t2.bt, simulate_reply(&b1, 3), "the reply is correct");
    assert!(fake.calls.iter().any(|c| c.starts_with("cells_bytes")), "the size was asked");
    assert!(!fake.calls.iter().any(|c| c.starts_with("cells_save")), "no save: {:?}", fake.calls);
    assert_eq!(
        fake.calls.iter().filter(|c| c.starts_with("state_save")).count(),
        1,
        "the park made no save: {:?}",
        fake.calls
    );
    assert!(!fake.calls.iter().any(|c| c.as_str() == "kv_trim 0"), "no trim: {:?}", fake.calls);
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    std::env::remove_var("E5_PARK_MIB");
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

/// An entry that parks counts its snapshots in its bytes, shown by the drawer's oldest-leaves-first rule: two
/// entries that fit apart are over the budget once their snapshots count, and the one parked longest ago
/// leaves when the second one enters.
#[test]
fn a_parked_entry_counts_its_snapshots_and_the_oldest_leaves_first() {
    let _g = lock();
    // The budget is 1 MiB and every state and every snapshot holds 400000 bytes: each entry with its snapshot
    // is about 800 KiB and parks alone, but the two together are over the budget once the snapshots count.
    std::env::set_var("E5_PARK_MIB", "1");
    let mut tk = Tk::load();
    // Two bodies, each with one <|im_start|> past 2048: every run leaves one snapshot, and no two bodies
    // share a first token.
    let body_a = format!("{}<|im_start|>{}", "alpha ".repeat(2100), "beta ".repeat(100));
    let body_b = format!("{}<|im_start|>{}", "beta ".repeat(2100), "gamma ".repeat(100));
    let body_c = "gamma ".repeat(2200);
    let c = tk.encode(&body_c);
    let mut fake = fake_new();
    fake.state_size = 400000;
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let _t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    // B takes the card: A parks with its snapshot and stays — one entry is under the budget.
    let _t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    assert!(fake.calls.iter().any(|c| c.starts_with("cells_save")), "A parked: {:?}", fake.calls);
    assert!(!fake.calls.iter().any(|c| c.starts_with("cells_drop")), "A stays: {:?}", fake.calls);
    // Three state saves: A's snapshot, A's park, and B's snapshot — both entries carry one snapshot.
    assert_eq!(
        fake.calls.iter().filter(|c| c.starts_with("state_save")).count(),
        3,
        "the calls: {:?}",
        fake.calls
    );

    // C takes the card: B parks too, and the two entries with their snapshots are over the budget: the one
    // parked longest ago (A, id 0) leaves.
    let t3 = turn(&cmd_tx, &mut lines, 3, &body_c, 3);
    assert_eq!(t3.resume, 0, "the run reads the whole input");
    assert_eq!(fake.prefills.last().unwrap(), &c[..c.len() - 1], "the whole input is read");
    assert_eq!(t3.bt, simulate_reply(&c, 3), "the reply is correct");
    assert_eq!(
        fake.calls.iter().filter(|c| c.starts_with("cells_save")).count(),
        2,
        "A and B parked: {:?}",
        fake.calls
    );
    assert!(fake.calls.iter().any(|c| c.as_str() == "cells_drop 0"), "the oldest left: {:?}", fake.calls);
    assert_eq!(
        fake.cells.len(),
        1,
        "the drawer holds B alone: {:?}",
        fake.cells.iter().map(|(id, c)| (*id, c.len())).collect::<Vec<_>>()
    );
    assert_eq!(fake.cells[0].0, 1, "the held cells are B's save");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    std::env::remove_var("E5_PARK_MIB");
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

#[test]
fn a_failed_save_goes_on_and_the_reply_is_correct() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    let (body_a, _a1) = body_a(&mut tk);
    let (body_b, b1) = body_b(&mut tk);
    let mut fake = fake_new();
    fake.fail_save = true;
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let _t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    // The save fails: one line on stderr and the run goes on without parking, reading the whole input.
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    assert_eq!(t2.resume, 0, "the whole input is read");
    assert_eq!(fake.prefills.last().unwrap(), &b1[..b1.len() - 1]);
    assert_eq!(t2.bt, simulate_reply(&b1, 3), "the reply is correct");
    assert!(!fake.calls.iter().any(|c| c.as_str() == "kv_trim 0"), "the card was not trimmed: {:?}", fake.calls);
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

#[test]
fn a_failed_restore_drops_the_entry_and_reads_the_whole_input() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    let (body_a, _a1) = body_a(&mut tk);
    let (body_b, _b1) = body_b(&mut tk);
    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    let _t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    let body_a2 = next_body(&mut tk, &body_a, &t1.bt, " 2");
    let a2 = tk.encode(&body_a2);

    // The restore fails: the entry drops, the conversation empties, and the whole input is read.
    fake.fail_restore = true;
    let t3 = turn(&cmd_tx, &mut lines, 3, &body_a2, 3);
    assert_eq!(t3.resume, 0, "the whole input is read");
    assert_eq!(fake.prefills.last().unwrap(), &a2[..a2.len() - 1]);
    assert_eq!(t3.bt, simulate_reply(&a2, 3), "the reply is correct");
    assert!(fake.calls.iter().any(|c| c.as_str() == "cells_drop 0"), "the entry left: {:?}", fake.calls);
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

#[test]
fn a_cancelled_read_right_after_a_restore_leaves_a_state_the_next_run_can_use() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    let (body_a, a1) = body_a(&mut tk);
    let (body_b, b1) = body_b(&mut tk);
    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    let live_a = conv_live(&a1, &t1.bt);
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    let live_b = conv_live(&b1, &t2.bt);
    let body_a2 = next_body(&mut tk, &body_a, &t1.bt, " 2");
    let a2 = tk.encode(&body_a2);

    // The third run: the parked A comes back, and the read is cancelled right after the restore.
    fake.stop_on_prefill = Some(3);
    cmd_tx.send(prompt_cmd(&body_a2)).expect("the command goes through");
    let prom = lines.next();
    assert!(prom.starts_with("PROMPT 3 "), "the PROMPT reply: {prom:?}");
    cmd_tx.send(b"PMATCH 3\n".to_vec()).expect("the command goes through");
    let pm = lines.next();
    assert_eq!(pm, format!("PMATCH 3 0:{}", live_a.len()), "the parked point: {pm:?}");
    cmd_tx.send(b"BGEN 0 3 #3\n".to_vec()).expect("the command goes through");
    let resume_line = lines.next();
    assert!(resume_line.starts_with(&format!("RESUME {} {}", live_a.len(), a2.len())), "the RESUME line: {resume_line:?}");
    let done = lines.next();
    let words: Vec<&str> = done.split(' ').collect();
    assert_eq!(words[5], "cancel", "the read was cancelled: {done:?}");
    let badm = lines.next();
    assert_eq!(badm, "BADM 0 0", "the cancel ends the run: {badm:?}");

    // The next run: B comes back from the drawer and answers well: the cancelled read left a state the next
    // run can use.
    let body_b2 = next_body(&mut tk, &body_b, &t2.bt, " 3");
    let b2 = tk.encode(&body_b2);
    fake.stop_on_prefill = None;
    let t4 = turn(&cmd_tx, &mut lines, 4, &body_b2, 3);
    assert_eq!(t4.resume, live_b.len(), "B comes back where it parked");
    assert_eq!(fake.prefills.last().unwrap(), &b2[live_b.len()..b2.len() - 1], "only what is new is read");
    assert_eq!(t4.bt, simulate_reply(&b2, 3), "the reply is correct");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

/// Correction 1: no leak. Six turns A, B, A, B, A, B: every bring back frees the cells it took, and at the end
/// the fake engine holds exactly the cells the drawer lists — one entry, the last parked conversation.
#[test]
fn six_turns_hold_exactly_the_cells_the_drawer_lists() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    let (body_a, a1) = body_a(&mut tk);
    let (body_b, b1) = body_b(&mut tk);
    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    let live_a = conv_live(&a1, &t1.bt);
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    let live_b = conv_live(&b1, &t2.bt);

    // Runs 3 to 6 alternate: each brings the parked one back, reads only what is new, and frees the cells.
    let body_a2 = next_body(&mut tk, &body_a, &t1.bt, " 2");
    let a2 = tk.encode(&body_a2);
    let t3 = turn(&cmd_tx, &mut lines, 3, &body_a2, 3);
    assert_eq!(t3.resume, live_a.len(), "A comes back where it parked");
    assert_eq!(t3.pmatch, live_a.len());
    assert_eq!(fake.prefills.last().unwrap(), &a2[live_a.len()..a2.len() - 1], "only what is new is read");
    assert_eq!(t3.bt, simulate_reply(&a2, 3), "the reply is correct");
    let live_a2 = conv_live(&a2, &t3.bt);

    let body_b2 = next_body(&mut tk, &body_b, &t2.bt, " 2");
    let b2 = tk.encode(&body_b2);
    let t4 = turn(&cmd_tx, &mut lines, 4, &body_b2, 3);
    assert_eq!(t4.resume, live_b.len(), "B comes back where it parked");
    assert_eq!(t4.pmatch, live_b.len());
    assert_eq!(fake.prefills.last().unwrap(), &b2[live_b.len()..b2.len() - 1]);
    assert_eq!(t4.bt, simulate_reply(&b2, 3), "the reply is correct");
    let live_b2 = conv_live(&b2, &t4.bt);

    let body_a3 = next_body(&mut tk, &body_a2, &t3.bt, " 3");
    let a3 = tk.encode(&body_a3);
    let t5 = turn(&cmd_tx, &mut lines, 5, &body_a3, 3);
    assert_eq!(t5.resume, live_a2.len(), "A comes back where it parked");
    assert_eq!(t5.pmatch, live_a2.len());
    assert_eq!(fake.prefills.last().unwrap(), &a3[live_a2.len()..a3.len() - 1]);
    assert_eq!(t5.bt, simulate_reply(&a3, 3), "the reply is correct");
    let live_a3 = conv_live(&a3, &t5.bt);

    let body_b3 = next_body(&mut tk, &body_b2, &t4.bt, " 3");
    let b3 = tk.encode(&body_b3);
    let t6 = turn(&cmd_tx, &mut lines, 6, &body_b3, 3);
    assert_eq!(t6.resume, live_b2.len(), "B comes back where it parked");
    assert_eq!(t6.pmatch, live_b2.len());
    assert_eq!(fake.prefills.last().unwrap(), &b3[live_b2.len()..b3.len() - 1]);
    assert_eq!(t6.bt, simulate_reply(&b3, 3), "the reply is correct");

    // Five saves, four frees: the drawer holds one entry, the cells of A's last turn, and the fake holds
    // exactly those.
    assert_eq!(fake.calls.iter().filter(|c| c.starts_with("cells_save")).count(), 5, "the calls: {:?}", fake.calls);
    assert_eq!(fake.calls.iter().filter(|c| c.starts_with("cells_drop")).count(), 4, "the calls: {:?}", fake.calls);
    assert_eq!(fake.cells.len(), 1, "the cells held: {:?}", fake.cells.iter().map(|(id, c)| (*id, c.len())).collect::<Vec<_>>());
    assert_eq!(fake.cells[0].0, fake.next_id - 1, "the held cells are the last save, A's");
    assert_eq!(fake.cells[0].1.len(), live_a3.len() + 1, "the cells hold A's live plus the last token the conversation never fed");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

/// Correction 2: a chat that shares only the beginning with a parked conversation never brings it back — the
/// point would be below half of the parked live and the run would cut it. A stays whole in the drawer, and
/// comes back intact when its own chat returns.
#[test]
fn a_chat_that_shares_only_the_beginning_never_brings_back_the_parked_one() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    let (body_a, a1) = body_a(&mut tk);
    let (body_b, _b1) = body_b(&mut tk);
    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    let live_a = conv_live(&a1, &t1.bt);
    let _t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    assert!(fake.calls.iter().any(|c| c.starts_with("cells_save")), "A parked: {:?}", fake.calls);

    // C shares the beginning with both chats and then goes its own way: the point it gives A is 0, below the
    // current point and below half of A's live. A stays; C reads the whole input and answers its own.
    let body_c = "alpha ".repeat(50) + "gamma";
    let c = tk.encode(&body_c);
    let t3 = turn(&cmd_tx, &mut lines, 3, &body_c, 3);
    assert_eq!(t3.resume, 0, "C reads the whole input");
    assert_eq!(t3.pmatch, 0, "PMATCH answers the same");
    assert_eq!(fake.prefills.last().unwrap(), &c[..c.len() - 1]);
    assert_eq!(t3.bt, simulate_reply(&c, 3), "C's reply is its own, not A's");

    // A's own second turn: the input starts with all of A's live, the point is at least half, and A comes
    // back whole, reading only what is new.
    let body_a2 = next_body(&mut tk, &body_a, &t1.bt, " 2");
    let a2 = tk.encode(&body_a2);
    let t4 = turn(&cmd_tx, &mut lines, 4, &body_a2, 3);
    assert_eq!(t4.resume, live_a.len(), "A comes back where it parked");
    assert_eq!(t4.pmatch, live_a.len(), "PMATCH sees the same point");
    assert_eq!(fake.prefills.last().unwrap(), &a2[live_a.len()..a2.len() - 1], "A is still whole");
    assert_eq!(t4.bt, simulate_reply(&a2, 3), "the reply is correct");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

/// Correction 3: after parking A, a chat that shares a beginning with A reads only from A's snapshot — the save
/// is a copy, the card is not emptied, and the run goes on from the point the shared beginning gives.
#[test]
fn after_parking_a_chat_sharing_the_beginning_reads_only_from_the_snapshot() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    // A body with one <|im_start|> past 2048: the run leaves a snapshot at that position.
    let body_a = format!("{}<|im_start|>{}", "alpha ".repeat(2100), "beta ".repeat(100));
    let a1 = tk.encode(&body_a);
    assert!(a1.len() >= MIN_PARK_TOKENS, "body A holds {} tokens", a1.len());
    let im_start = tk.0.encode([("<|im_start|>", true)].into_iter()).first().copied().expect("<|im_start|> is one token") as i32;
    let snap_pos = a1.iter().position(|&t| t == im_start).expect("the body carries <|im_start|>");
    assert!(snap_pos >= 2048, "the stop sits past FIRST_STOP_MIN");

    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let _t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);

    // A chat that shares nothing with A: A parks, the save is a copy, and this chat reads the whole input.
    let body_d = "gamma ".repeat(50);
    let d = tk.encode(&body_d);
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_d, 3);
    assert_eq!(t2.resume, 0, "the chat reads the whole input");
    assert_eq!(fake.prefills.last().unwrap(), &d[..d.len() - 1], "the whole input is read");
    assert!(fake.calls.iter().any(|c| c.starts_with("cells_save")), "A parked: {:?}", fake.calls);
    assert!(!fake.calls.iter().any(|c| c.as_str() == "kv_trim 0"), "the card was not trimmed: {:?}", fake.calls);

    // A chat that shares 2101 tokens with A, up to the snapshot: the point is A's snapshot, at least half of
    // A's live, so A comes back and the run reads only from the snapshot — not from 0, and not from the end
    // of A. The spaces keep the shared block one token longer, as in A, and two words after it so the read is
    // not empty.
    let body_y = "alpha ".repeat(2100) + " delta delta";
    let y = tk.encode(&body_y);
    let t3 = turn(&cmd_tx, &mut lines, 3, &body_y, 3);
    assert_eq!(t3.resume, snap_pos, "the run resumes at A's snapshot");
    assert_eq!(t3.pmatch, snap_pos, "PMATCH answers the same");
    assert_eq!(fake.prefills.last().unwrap(), &y[snap_pos..y.len() - 1], "only the shared beginning's end is read");
    assert_eq!(t3.bt, simulate_reply(&y, 3), "the reply is correct");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

/// Correction 6: state_restore fails after cells_restore was good. The entry leaves, the cells are freed, the
/// conversation empties, and the next run reads the whole input from 0 with a correct reply.
#[test]
fn a_failed_state_restore_drops_the_entry_and_reads_the_whole_input() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    let (body_a, _a1) = body_a(&mut tk);
    let (body_b, _b1) = body_b(&mut tk);
    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    let _t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    let body_a2 = next_body(&mut tk, &body_a, &t1.bt, " 2");
    let a2 = tk.encode(&body_a2);

    // The third run: the cells restore well, the state restore fails. No set_history follows it.
    fake.fail_state_restore = true;
    let t3 = turn(&cmd_tx, &mut lines, 3, &body_a2, 3);
    let restore_at = fake.calls.iter().position(|c| c.starts_with("cells_restore")).expect("a cells_restore");
    assert!(fake.calls[restore_at + 1].starts_with("state_restore"), "the state was restored next: {:?}", fake.calls);
    assert!(!fake.calls.get(restore_at + 2).is_some_and(|c| c.starts_with("set_history")), "no history over a failed restore: {:?}", fake.calls);
    assert_eq!(t3.resume, 0, "the conversation empties and the whole input is read");
    assert_eq!(fake.prefills.last().unwrap(), &a2[..a2.len() - 1]);
    assert_eq!(t3.bt, simulate_reply(&a2, 3), "the reply is correct");
    assert!(fake.calls.iter().any(|c| c.starts_with("cells_drop")), "the entry left: {:?}", fake.calls);
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
}

/// A park whose state save fails after the cells save was good: the cells the save gave leave the fake, the
/// drawer stays empty, and the run goes on with a correct reply.
#[test]
fn a_failed_state_save_frees_the_cells_and_the_reply_is_correct() {
    let _g = lock();
    std::env::remove_var("E5_PARK_MIB");
    let mut tk = Tk::load();
    let (body_a, _a1) = body_a(&mut tk);
    let (body_b, b1) = body_b(&mut tk);
    let mut fake = fake_new();
    let (cmd_tx, mut lines, handle_join) = spawn_serve(&mut fake);
    let info = lines.next();
    assert!(info.starts_with("INFO"), "the INFO line: {info:?}");
    let ready = lines.next();
    assert!(ready.starts_with("READY"), "the READY line: {ready:?}");

    let _t1 = turn(&cmd_tx, &mut lines, 1, &body_a, 3);
    // The park of A: the cells save is good, the state save fails.
    fake.fail_state_save = true;
    let t2 = turn(&cmd_tx, &mut lines, 2, &body_b, 3);
    assert_eq!(t2.resume, 0, "the whole input is read");
    assert_eq!(fake.prefills.last().unwrap(), &b1[..b1.len() - 1]);
    assert_eq!(t2.bt, simulate_reply(&b1, 3), "the reply is correct");
    assert!(!fake.calls.iter().any(|c| c.as_str() == "kv_trim 0"), "the card was not trimmed: {:?}", fake.calls);
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    handle_join.join().expect("the serve thread ends").expect("serve ends well");
    // The cells the save gave: freed, not held. Every drawer entry would hold cells in the fake, so an empty
    // fake is also an empty drawer.
    assert!(fake.calls.iter().any(|c| c.as_str() == "cells_drop 0"), "the cells left: {:?}", fake.calls);
    assert!(fake.cells.is_empty(), "the fake holds no cells: {:?}", fake.cells.iter().map(|(id, c)| (*id, c.len())).collect::<Vec<_>>());
}
