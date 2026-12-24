//! The four checks of the serve protocol, all against the fake E5Api the conversation tests use plus the
//! prepare call and a way to cancel: the fake engine feeds `STOP` and `BSTOP` through a channel-backed reader
//! from its own calls (never a sleep), the test reads every reply line, and the fourth check is `#[ignore]` and
//! runs over the live data of scratch/e4/live.

use engine_core::{serve, Engine, E5Api, E5Sampling};
use engine_tokenizer::Tokenizer;
use std::ffi::{c_char, c_void, CString};
use std::io::{BufRead as _, Read as _};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc;

/// The fake model's vocabulary: the logits ramp of the fake decode runs over it.
const VOCAB: i32 = 300;

/// The size the fake's running state holds: every snapshot is this many bytes of a position pattern.
const STATE_BYTES: usize = 6;

/// The context the serve checks run over.
const CONTEXT: i64 = 4096;

/// The end token the fake emits: a run ends with it.
const EOS: i32 = 200;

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
    _tokens: *const i32,
    _n: i32,
    _pos: i64,
    _rows_after: i64,
    _total: i32,
    _more: i32,
    stop: *const i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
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
    fake.decode_count += 1;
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

/// The fake grammar: begin answers the guard off, like a start without a vocabulary, so the run goes without
/// grammar calls; the ends it took are counted for the keys the engine reads.
static GRAMMAR_ENDS: AtomicI32 = AtomicI32::new(0);

extern "C" fn fake_grammar_begin(
    _ctx: *mut c_void,
    _json: *const c_char,
    _len: i64,
    _prompt: *const i32,
    _n: i32,
    on: *mut i32,
) -> i32 {
    // SAFETY: on is the caller's own output pointer.
    unsafe { *on = 0 };
    0
}

extern "C" fn fake_grammar_end(_ctx: *mut c_void) -> i32 {
    GRAMMAR_ENDS.fetch_add(1, Ordering::SeqCst);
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
        grammar_scan: None,
        grammar_redraw: None,
        grammar_refine: None,
        round_begin: Some(fake_round_begin),
        image_encode: None,
        image_rows: None,
        images_done: None,
        prefill_image: None,
        last_error: Some(fake_last_error),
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
    }
}

/// The fake engine's ctx is a raw pointer, so the Engine is not Send on its own. The test owns the fake and
/// touches neither the fake nor the engine while serve runs, so the wrapper is safe to send to the serve thread.
struct SendEngine(Engine);
unsafe impl Send for SendEngine {}

/// The tokenizer folder the repo uses for the tokenizer tests.
fn tokenizer_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scratch/e2/tok")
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

/// The two start lines every serve prints, over the given context.
fn check_start(lines: &mut Lines, context: &str) {
    check_line(
        &lines.next(),
        &["INFO", &format!("context={context}"), "batch_slots=1", "engine=dsh-e5"],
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
    // The grammar key went to grammar_begin and the Guard went after the run.
    assert_eq!(GRAMMAR_ENDS.load(Ordering::SeqCst), 1, "the guard goes after the run");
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

/// MORE on a handle whose last run ended with length: the run did not end with stop, so the ERR line says
/// so and the held prompt stays.
#[test]
fn more_answers_err_when_the_last_run_ended_with_length() {
    let body = "hello world";
    let n = encode_body(body).len();

    // The fake emits two tokens and the run's cap is two: the run ends with length, not stop.
    let mut fake = fake_with(vec![100, 101]);
    let (cmd_tx, mut lines, serve_handle) = spawn_serve(&mut fake);
    check_start(&mut lines, "4096");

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

    cmd_tx.send(more_cmd(1, "</think>")).expect("the command goes through");
    check_line(
        &lines.next(),
        &["ERR", "MORE", "1:", "the", "last", "run", "ended", "with", "length"],
    );

    cmd_tx.send(b"PFREE 1\n".to_vec()).expect("the command goes through");
    cmd_tx.send(b"QUIT\n".to_vec()).expect("QUIT goes through");
    drop(cmd_tx);
    serve_handle
        .join()
        .expect("the serve thread ends")
        .expect("serve ends well");
}