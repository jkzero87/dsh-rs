//! Piece E5c: serve one request at a time over Basalt's line protocol.
//!
//! The protocol is the one `crates/engine-server`'s `Driver::chat_stream_token` speaks and `crates/engine-wire`'s
//! sse.rs parses: `INFO` and `READY` at start, `PROMPT <len>` followed by exactly `<len>` bytes of body (not by
//! a line), `IMAGE <len>` followed by exactly `<len>` bytes of the image file, `PMATCH`, `PFREE`,
//! `MORE <handle> <len>` followed by `<len>` bytes of text, `BGEN 0 <max> <keys>
//! #<handle>`, `STOP`/`BSTOP` and `QUIT`. The calling thread is
//! the worker and the only one that touches the engine; a listener thread owns the reader, parses commands and
//! sets the current cancel flag for `STOP` and `BSTOP` at once (they are never queued), sending everything else
//! to the worker in arrival order. `QUIT` or end of input sets the current flag and closes the channel. A bad
//! command or an engine error answers `ERR <text on one line>` and the loop goes on.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, Write};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use engine_tokenizer::Tokenizer;

use crate::api::{Engine, ImageRows};
use crate::conversation::{
    image_mark, resume_at, Conversation, Event, Finish, ImageBlock, Run, RunOptions, Sampling,
};
use crate::park::{self, Drawer, Parked};

/// The most bytes one IMAGE body may carry: past it the listener reads and drops the bytes and the worker answers
/// `IMAGE ERR <why>`.
const IMAGE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// The most bytes the image cache holds in total: past it the oldest entries leave, never the newest one.
const CACHE_MAX_BYTES: usize = 512 * 1024 * 1024;

/// The key of one image file's bytes: its FNV-1a 64 hash as 16 lower-case hex digits.
fn image_key(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325; // the FNV-1a 64 offset basis
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3); // the FNV-1a 64 prime
    }
    format!("{hash:016x}")
}

/// The image cache: key -> the rows and the mark of the bytes, in the order of last use. When the rows pass
/// `CACHE_MAX_BYTES` in total the oldest leave, never the newest one. A held prompt keeps its own Rc, so its
/// rows stay alive after the cache forgets the key.
struct ImageCache {
    entries: HashMap<String, Rc<ImageRows>>,
    marks: HashMap<String, i32>,
    order: VecDeque<String>,
    total: usize,
}

impl ImageCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            marks: HashMap::new(),
            order: VecDeque::new(),
            total: 0,
        }
    }

    /// The bytes one image's rows hold.
    fn bytes(rows: &ImageRows) -> usize {
        (rows.n_rows.max(0) as usize)
            .saturating_mul(rows.width.max(0) as usize)
            .saturating_mul(4)
    }

    /// The rows and the mark of `key` as the last use: `None` when the cache does not hold it.
    fn get(&mut self, key: &str) -> Option<(Rc<ImageRows>, i32)> {
        let rows = Rc::clone(self.entries.get(key)?);
        let mark = *self.marks.get(key)?;
        if let Some(position) = self.order.iter().position(|held| held == key) {
            self.order.remove(position);
        }
        self.order.push_back(key.to_string());
        Some((rows, mark))
    }

    /// Puts `key` in as the last use and lets the oldest entries leave while the total passes the limit (never
    /// the newest one).
    fn insert(&mut self, key: String, mark: i32, rows: Rc<ImageRows>) {
        if let Some(old) = self.entries.remove(&key) {
            self.total -= Self::bytes(&old);
        }
        self.marks.insert(key.clone(), mark);
        self.total += Self::bytes(&rows);
        self.entries.insert(key.clone(), rows);
        self.order.push_back(key);
        while self.total > CACHE_MAX_BYTES && self.order.len() > 1 {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(rows) = self.entries.remove(&oldest) {
                    self.total -= Self::bytes(&rows);
                }
                self.marks.remove(&oldest);
            }
        }
    }
}

/// The images of one prompt: the position each image's marks start (sorted by position) and the rows.
type PromptImages = Vec<(usize, Rc<ImageRows>)>;

/// One held prompt: its ids and its images. The rows stay alive through the Rc even when the cache forgets the
/// key.
#[derive(Clone)]
struct HeldPrompt {
    ids: Vec<i32>,
    /// Where the reply starts in `ids`: the length of the prompt as PROMPT gave it. MORE appends past it.
    reply_from: usize,
    images: PromptImages,
    /// The thinking of this handle ended in an earlier run: its end token was kept, drawn in a run or appended
    /// by a MORE's text. The word penalty never sets on a later run of the handle, and the answer goes on
    /// without it.
    thinking_over: bool,
}

/// The images of one PROMPT: `None` keys (no `images=` header) leave the ids as they are. Otherwise each key is
/// looked up in the cache (touched as the last use), its mark replaces one `<|image_pad|>` id in order, and the
/// image blocks come out sorted by position. An unknown key, a pad count that differs from the key count or a
/// tokenizer without `<|image_pad|>` is the error text.
fn with_images(
    ids: Vec<i32>,
    keys: Option<&[String]>,
    cache: &mut ImageCache,
    image_pad_id: Option<i32>,
) -> Result<(Vec<i32>, PromptImages), String> {
    let Some(keys) = keys else {
        return Ok((ids, Vec::new()));
    };
    let pad_id =
        image_pad_id.ok_or_else(|| "the tokenizer has no <|image_pad|> token".to_string())?;
    let mut looked: Vec<(Rc<ImageRows>, i32)> = Vec::with_capacity(keys.len());
    for key in keys {
        match cache.get(key) {
            Some(entry) => looked.push(entry),
            None => return Err(format!("image '{key}' is not in the cache")),
        }
    }
    let pads: Vec<usize> = ids
        .iter()
        .enumerate()
        .filter(|(_, &id)| id == pad_id)
        .map(|(position, _)| position)
        .collect();
    if pads.len() != looked.len() {
        return Err(format!(
            "the prompt has {} <|image_pad|> tokens and {} image keys",
            pads.len(),
            looked.len()
        ));
    }
    let mut new_ids: Vec<i32> = Vec::with_capacity(ids.len());
    let mut blocks: Vec<(usize, Rc<ImageRows>)> = Vec::with_capacity(looked.len());
    let mut previous = 0usize;
    let mut shift: i64 = 0;
    for (index, &position) in pads.iter().enumerate() {
        let (rows, mark) = &looked[index];
        new_ids.extend_from_slice(&ids[previous..position]);
        let at = (position as i64 + shift) as usize;
        for _ in 0..rows.n_rows {
            new_ids.push(*mark);
        }
        shift += rows.n_rows as i64 - 1;
        previous = position + 1;
        blocks.push((at, Rc::clone(rows)));
    }
    new_ids.extend_from_slice(&ids[previous..]);
    Ok((new_ids, blocks))
}

/// One command the listener sends to the worker, in arrival order.
enum Command {
    /// A `PROMPT` whose header parsed: the plain byte spans, the cut offsets, the body bytes and the
    /// `images=` keys (`None` when the header had no such word).
    Prompt {
        plain: Vec<(usize, usize)>,
        cuts: Vec<usize>,
        body: Vec<u8>,
        images: Option<Vec<String>>,
    },
    /// A `PROMPT` whose header did not parse: the worker answers `PROMPT ERR <text>`.
    PromptFail(String),
    /// `IMAGE <len>` followed by `<len>` bytes of the image file: the worker hashes the bytes, reuses the cache
    /// rows or calls `engine.encode_image(0, bytes)`, and answers `IMAGE <key> <n_rows>` or `IMAGE ERR <text>`.
    Image { body: Vec<u8> },
    /// An `IMAGE` the listener could not carry (a bad header or more than 64 MiB, read and dropped): the worker
    /// answers `IMAGE ERR <text>`.
    ImageFail(String),
    /// `PMATCH <handle>`: the worker answers `PMATCH <handle> 0:<tokens a run would reuse>`.
    Pmatch(u64),
    /// `PFREE <handle>`: the worker forgets it, no reply.
    Pfree(u64),
    /// `BGEN 0 <max> <keys> #<handle>`: the listener already made the fresh cancel flag the current one.
    Bgen {
        max: i64,
        keys: String,
        handle: u64,
        cancel: Arc<AtomicI32>,
    },
    /// `MORE <handle> <len>` followed by `<len>` bytes of text: extend the handle's held prompt with the last
    /// run's tokens and the text as a special segment. Valid only when the last run was for that handle and
    /// ended with stop or length: after stop the run's tokens lose their end token, after length every token
    /// is kept (there is no end token to drop), and an empty text (len 0) is allowed.
    More {
        handle: u64,
        body: Vec<u8>,
    },
    /// Anything else: the worker answers `ERR <text>`.
    Unknown(String),
}

/// The last run that ended, for the MORE command: the handle it ran for, its tokens (the end token included, as
/// the engine counted them), why it ended and whether MORE already extended the handle's prompt with them. A run
/// that failed to end (an engine error) clears it.
struct LastRun {
    handle: u64,
    tokens: Vec<i32>,
    finish: Finish,
    more_done: bool,
}

/// The drawer's move when a run's input does not continue the conversation now live: the current conversation
/// parks before it is replaced or cut below half of its length, the parked one `brings_back` admits comes back,
/// and the answer says whether the flow ran (the prefix drop after the run follows it). A park saves the cells,
/// then the running state, the order of session_swap.cpp's swap_out (save_cells, then the state copy); the save
/// is a copy, so the card keeps the conversation as it is and a run that does not continue it still resumes at
/// the shared beginning or at a snapshot, exactly as today. A bring back restores the cells, then the running
/// state, then set_history over the last two tokens of live, the order of session_swap.cpp's swap_in
/// (restore_cells, running_restored, set_history). A failed save is one line on stderr and the run goes on
/// without parking; a failed restore is one line on stderr, drops the entry, empties the conversation, and the
/// whole input is read.
fn park_flow(engine: &Engine, conversation: &mut Conversation, drawer: &mut Drawer, input: &[i32]) -> bool {
    let live_len = conversation.live().len();
    let cur = resume_at(conversation.live(), conversation.snapshots(), input);
    // The parked one that brings_back admits, if any: it comes back.
    let bring = drawer.best_resume(input, cur);
    if cur == live_len && bring.is_none() {
        // The input continues the conversation and nothing parked resumes it later: the common case, and
        // exactly what is done today happens.
        return false;
    }
    // The current conversation parks before it is replaced or cut below half of its length, when it holds at
    // least MIN_PARK_TOKENS.
    let parks_now = drawer.budget_bytes() > 0 && live_len >= park::MIN_PARK_TOKENS && (bring.is_some() || cur < live_len / 2);
    if parks_now {
        park_current(engine, conversation, drawer);
    }
    if let Some((_, at)) = bring {
        let entry = drawer.take(at);
        let start = Instant::now();
        let tail = entry.live.len().saturating_sub(2);
        let restored = engine
            .cells_restore(0, entry.cells_id, entry.live.len() as i64)
            .and_then(|()| engine.state_restore(0, entry.live.len() as i64, &entry.state))
            .and_then(|()| engine.set_history(0, &entry.live[tail..]));
        match restored {
            Ok(()) => {
                let ms = start.elapsed().as_secs_f64() * 1000.0;
                eprintln!("e5: back {} tokens in {:.1} ms", entry.live.len(), ms);
                conversation.take_back(entry.live, entry.snapshots);
            }
            Err(why) => {
                // The restore failed: the entry leaves, the conversation empties, the whole input is read.
                eprintln!("e5: cannot bring back: {}", oneline(&why));
                conversation.empty();
            }
        }
        // The cells leave the drawer's RAM whether the restore was good or not: the card holds them now, or the
        // conversation empties and reads the whole input.
        let _ = engine.cells_drop(entry.cells_id);
    }
    true
}

/// Parks the conversation now live: its cells at live.len() and its running state into RAM under a fresh id,
/// the order of session_swap.cpp swap_out (save_cells, then the running state). The save is a copy: the card
/// keeps the conversation as it is, no kv_trim. The size comes first and it counts everything the entry
/// holds: the cells, the running state and the bytes of the snapshots the conversation carries. An entry
/// larger than the whole budget never parks and then no save happens at all. A failed save is one line on
/// stderr and the caller goes on without parking.
fn park_current(engine: &Engine, conversation: &mut Conversation, drawer: &mut Drawer) {
    let live = conversation.live().to_vec();
    let snapshots = conversation.snapshots().to_vec();
    // The bytes the snapshots hold: the drawer keeps them with the entry, so they count in the budget too.
    let snapshots_bytes: usize = snapshots.iter().map(|s| s.bytes.len()).sum();
    let pos = live.len() as i64;
    let start = Instant::now();
    let sized = engine
        .cells_bytes(0, pos)
        .and_then(|cells| engine.state_bytes(0).map(|state| (cells, state)));
    let (cells, state_size) = match sized {
        Ok(pair) => pair,
        Err(why) => {
            eprintln!("e5: cannot park: {why}");
            return;
        }
    };
    if (cells as usize)
        .saturating_add(state_size as usize)
        .saturating_add(snapshots_bytes)
        > drawer.budget_bytes()
    {
        // Larger than the whole budget: not parked, and no save at all.
        return;
    }
    let id = match engine.cells_save(0, pos) {
        Ok(id) => id,
        Err(why) => {
            eprintln!("e5: cannot park: {why}");
            return;
        }
    };
    let mut state = vec![0u8; state_size as usize];
    let written = match engine.state_save(0, pos, &mut state) {
        Ok(written) => written,
        Err(why) => {
            eprintln!("e5: cannot park: {why}");
            // The cells the save gave leave: the park fails and no entry holds them.
            let _ = engine.cells_drop(id);
            return;
        }
    };
    if written < 0 || written as usize > state.len() {
        eprintln!(
            "e5: cannot park: state_save: wrote {written} bytes into a buffer of {}",
            state.len()
        );
        // The same: the cells the save gave leave.
        let _ = engine.cells_drop(id);
        return;
    }
    state.truncate(written as usize);
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let bytes = state.len() + cells as usize + snapshots_bytes;
    let tokens = live.len();
    let entry = Parked {
        live,
        snapshots,
        state,
        cells_id: id,
        bytes,
        tick: 0,
    };
    match drawer.admit(entry) {
        park::Admitted::In { evicted } => {
            eprintln!(
                "e5: parked {tokens} tokens, {:.1} MiB, in {:.1} ms",
                bytes as f64 / (1i64 << 20) as f64,
                ms
            );
            for gone in evicted {
                if let Err(why) = engine.cells_drop(gone.cells_id) {
                    eprintln!("e5: cannot drop the evicted cells: {why}");
                }
                eprintln!("e5: dropped a parked conversation of {} tokens", gone.live.len());
            }
        }
        park::Admitted::TooBig => {
            // Cannot happen: the size was checked before the save. The cells would leave.
            let _ = engine.cells_drop(id);
        }
    }
}

/// Serves one request at a time: `engine` on slot 0 over `reader`/`writer`, `tokenizer` for the prompt bodies,
/// `context` the slot's room, `eos` the end tokens and `drafts` whether the decode loop drafts. The listener
/// thread owns `reader`; the worker (this thread) owns `writer` and the engine. Returns when `QUIT` or end of
/// input closes the channel, or on a write failure or a listener panic.
pub fn serve<R, W>(
    engine: &Engine,
    tokenizer: &mut Tokenizer,
    reader: R,
    mut writer: W,
    context: i64,
    eos: &[i32],
    drafts: bool,
) -> Result<(), String>
where
    R: BufRead + Send + 'static,
    W: Write,
{
    engine.prepare(0)?;
    // more_grammar=1: a run after a MORE carries the grammar on from where the reply was, so a caller may cut a
    // reply anywhere and go on. logit_bias=<n_vocab>: the engine carries the word penalty call (e5_api.h's
    // logit_bias), the vocabulary size a request's list is checked against - the word Basalt's own print_info
    // prints. A missing call leaves the line as today.
    let mut info = String::from("INFO");
    if engine.has_logit_bias() {
        info.push_str(&format!(" logit_bias={}", engine.n_vocab()));
    }
    info.push_str(&format!(" context={context} batch_slots=1 engine=dsh-e5 more_grammar=1"));
    reply(&mut writer, &info).map_err(|e| format!("serve: cannot write stdout: {e}"))?;
    reply(&mut writer, &format!("READY {context} stop"))
        .map_err(|e| format!("serve: cannot write stdout: {e}"))?;

    let (tx, rx) = mpsc::channel();
    let current: Arc<Mutex<Option<Arc<AtomicI32>>>> = Arc::new(Mutex::new(None));
    let listener = std::thread::Builder::new()
        .name("e5-listener".to_string())
        .spawn(move || listen(reader, tx, current))
        .map_err(|e| format!("serve: cannot start the listener thread: {e}"))?;

    // The worker: the calling thread, the only one that touches the engine, one Conversation on slot 0.
    let mut conversation = Conversation::new(0);
    // The drawer: conversations parked in RAM when another one takes the card's place. E5_PARK_MIB is the budget:
    // missing means 4096, and 0 turns parking off - the drawer stays empty and no engine call is ever made for
    // it, so the calls are the ones of today, in the same order.
    let mut drawer = Drawer::new(park::park_budget_mib());
    let mut held: HashMap<u64, HeldPrompt> = HashMap::new();
    let mut next_handle: u64 = 1;
    // The last run that ended, for MORE: it is cleared when a run fails to end.
    let mut last_run: Option<LastRun> = None;
    let mut write_ok = true;
    // The keys already noticed on stderr: one notice per key per process.
    let mut noticed_keys: HashSet<String> = HashSet::new();
    // The stop ids are looked up once, when serve starts, not in every request.
    let stop_ids = StopIds::lookup(tokenizer);
    // The window log's path is read once, when serve starts: missing or empty means off. When it holds a
    // path, every run that ends appends one JSON line to that file.
    let window_log_path: Option<String> = std::env::var("E5_WINDOW_LOG")
        .ok()
        .filter(|raw| !raw.is_empty());
    // E5_IDLE_VRAM_MIB: the idle engine gives VRAM back when the desktop grows. The mark is read once, when serve
    // starts: missing, empty, 0 or not a number means off, and then rx.recv() stays exactly as today.
    let idle_vram_mib: Option<i64> = std::env::var("E5_IDLE_VRAM_MIB")
        .ok()
        .and_then(|raw| raw.parse::<i64>().ok())
        .filter(|mib| *mib > 0);
    // The check runs only while it has not failed: one line on stderr ends it for this process.
    let mut idle_check = idle_vram_mib.is_some();
    // The image cache: key -> the rows and the mark of the bytes, in the order of last use.
    let mut cache = ImageCache::new();
    // The <|image_pad|> id is looked up once, when serve starts, not in every request.
    let image_pad_id: Option<i32> = {
        let made = tokenizer.encode([("<|image_pad|>", true)].into_iter());
        if made.len() == 1 {
            i32::try_from(made[0]).ok()
        } else {
            None
        }
    };
    // The thinking's end token id, looked up once too, the way the stop rule looks `<|im_start|>` up:
    // "</think>" as a special segment, exactly one token. None when the tokenizer lacks it: then the loop
    // cannot see the end of the thinking in a reply, the word penalty holds for the whole run and leaves at
    // its end.
    let think_close_id: Option<i32> = {
        let made = tokenizer.encode([("</think>", true)].into_iter());
        if made.len() == 1 {
            i32::try_from(made[0]).ok()
        } else {
            None
        }
    };

    while write_ok {
        let command = match idle_vram_mib {
            Some(mib) if idle_check => {
                // Between commands only, on this worker thread: an idle engine gives VRAM back when the desktop
                // grew, half a second at a time; the check never runs during a run.
                match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                    Ok(command) => command,
                    Err(mpsc::RecvTimeoutError::Timeout) => match engine.vram_keep(0, mib) {
                        Ok(_) => continue,
                        Err(text) => {
                            eprintln!("e5: the idle VRAM check ended: {}", oneline(&text));
                            idle_check = false;
                            continue;
                        }
                    },
                    // The channel is closed: QUIT or end of input set the current flag and dropped the sender.
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            _ => match rx.recv() {
                Ok(command) => command,
                // The channel is closed: QUIT or end of input set the current flag and dropped the sender.
                Err(_) => break,
            },
        };
        match command {
            Command::Prompt {
                plain,
                cuts,
                body,
                images,
            } => {
                let prompt = match encode_prompt(tokenizer, &plain, &cuts, &body)
                    .and_then(|ids| with_images(ids, images.as_deref(), &mut cache, image_pad_id))
                {
                    Ok((ids, images)) => HeldPrompt {
                        reply_from: ids.len(),
                        ids,
                        images,
                        thinking_over: false,
                    },
                    // The driver reads a PROMPT reply or a PROMPT ERR; a plain ERR here would hang it.
                    Err(text) => {
                        send(
                            &mut writer,
                            &mut write_ok,
                            &format!("PROMPT ERR {}", oneline(&text)),
                        );
                        continue;
                    }
                };
                let handle = next_handle;
                next_handle += 1;
                let n = prompt.ids.len();
                held.insert(handle, prompt);
                send(&mut writer, &mut write_ok, &format!("PROMPT {handle} {n}"));
            }
            Command::PromptFail(text) => send(&mut writer, &mut write_ok, &format!("PROMPT ERR {}", oneline(&text))),
            Command::Image { body } => {
                let key = image_key(&body);
                match cache.get(&key) {
                    Some((rows, _)) => {
                        eprintln!("e5: image {key} cached");
                        send(
                            &mut writer,
                            &mut write_ok,
                            &format!("IMAGE {key} {}", rows.n_rows),
                        );
                    }
                    None => {
                        let start = Instant::now();
                        match engine.encode_image(0, &body) {
                            Ok(rows) => {
                                let ms = start.elapsed().as_secs_f64() * 1000.0;
                                let n_rows = rows.n_rows;
                                eprintln!(
                                    "e5: image {key} {n_rows} rows {}x{} in {:.1} ms",
                                    rows.nx, rows.ny, ms
                                );
                                let line = format!("IMAGE {key} {n_rows}");
                                cache.insert(key, image_mark(&body), Rc::new(rows));
                                send(&mut writer, &mut write_ok, &line);
                            }
                            Err(why) => send(
                                &mut writer,
                                &mut write_ok,
                                &format!("IMAGE ERR {}", oneline(&why)),
                            ),
                        }
                    }
                }
            }
            Command::ImageFail(why) => send(
                &mut writer,
                &mut write_ok,
                &format!("IMAGE ERR {}", oneline(&why)),
            ),
            Command::Pmatch(handle) => match held.get(&handle) {
                Some(prompt) => {
                    let mut reuse = resume_at(conversation.live(), conversation.snapshots(), &prompt.ids);
                    // The best point among the current one and the parked ones: the driver reads PMATCH before
                    // BGEN, so a parked conversation that resumes the input later must show its point here, under
                    // the same brings_back rule the run follows. The drawer is pure RAM: no engine call, and an
                    // empty drawer changes nothing.
                    if let Some((point, _)) = drawer.best_resume(&prompt.ids, reuse) {
                        reuse = reuse.max(point);
                    }
                    send(&mut writer, &mut write_ok, &format!("PMATCH {handle} 0:{reuse}"));
                }
                None => send(
                    &mut writer,
                    &mut write_ok,
                    &format!("ERR PMATCH {handle}: no prompt is held under that handle"),
                ),
            },
            Command::Pfree(handle) => {
                held.remove(&handle);
            }
            Command::More { handle, body } => {
                // MORE extends the handle's held prompt with the last run's tokens and the text as a special
                // segment. It is valid only when the last run was for that handle and ended with stop or
                // length, once per run; otherwise the reply is the ERR line.
                let why = match held.get(&handle) {
                    None => Some("no prompt is held under that handle".to_string()),
                    Some(_) => match &last_run {
                        None => Some("no run has ended".to_string()),
                        Some(last) => match (last.handle == handle, last.more_done, last.finish) {
                            (false, _, _) => Some(format!("the last run was for handle {}", last.handle)),
                            (_, true, _) => {
                                Some("the run for that handle has already been extended".to_string())
                            }
                            (_, _, Finish::Stop | Finish::Length) => None,
                            (_, _, Finish::Cancel) => Some("the last run ended with cancel".to_string()),
                            (_, _, Finish::Error) => Some("the last run ended with error".to_string()),
                        },
                    },
                };
                match why {
                    Some(why) => send(
                        &mut writer,
                        &mut write_ok,
                        &format!("ERR MORE {handle}: {}", oneline(&why)),
                    ),
                    None => {
                        let text = match std::str::from_utf8(&body) {
                            Ok(text) => text,
                            Err(_) => {
                                send(
                                    &mut writer,
                                    &mut write_ok,
                                    &format!("ERR MORE {handle}: the body is not UTF-8"),
                                );
                                continue;
                            }
                        };
                        // The text encodes as a special segment, the way a prompt span does.
                        let ids: Vec<i32> = tokenizer
                            .encode([(text, true)].into_iter())
                            .iter()
                            .map(|&id| id as i32)
                            .collect();
                        // The new held prompt: the old one (its images stay as they are), the run's tokens and
                        // the added text's ids. A run that ended with stop loses its end token; a run that
                        // ended with length keeps every token (there is no end token to drop). A BGEN on the
                        // handle then resumes at the end of live, which holds the whole conversation.
                        let last = last_run.as_ref().expect("MORE checked the last run");
                        let kept = match last.finish {
                            Finish::Length => last.tokens.len(),
                            _ => last.tokens.len().saturating_sub(1),
                        };
                        let mut prompt = held
                            .get(&handle)
                            .expect("MORE checked the held prompt")
                            .clone();
                        prompt.ids.extend_from_slice(&last.tokens[..kept]);
                        prompt.ids.extend_from_slice(&ids);
                        // The added text's ids carry the thinking's end (the driver closed the thought with
                        // its wrap text): the handle's thinking is over, and no later run of the handle sets
                        // the word penalty.
                        if think_close_id.is_some_and(|id| ids.contains(&id)) {
                            prompt.thinking_over = true;
                        }
                        let n = prompt.ids.len();
                        held.insert(handle, prompt);
                        last_run.as_mut().expect("MORE checked the last run").more_done = true;
                        // The reply: the new prompt length and the ids of the added text.
                        let id_words: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
                        let mut line = format!("MORE {handle} {n}");
                        if !id_words.is_empty() {
                            line.push(' ');
                            line.push_str(&id_words.join(" "));
                        }
                        send(&mut writer, &mut write_ok, &line);
                    }
                }
            }
            Command::Bgen {
                max,
                keys,
                handle,
                cancel,
            } => {
                let sampling = match sampling_of(&keys, &mut noticed_keys) {
                    Ok(sampling) => sampling,
                    Err(why) => {
                        send(&mut writer, &mut write_ok, &format!("ERR BGEN {handle}: {why}"));
                        continue;
                    }
                };
                let prompt = match held.get(&handle) {
                    Some(prompt) => prompt,
                    None => {
                        send(
                            &mut writer,
                            &mut write_ok,
                            &format!("ERR BGEN {handle}: no prompt is held under that handle"),
                        );
                        continue;
                    }
                };
                let input = &prompt.ids;
                // The grammar key, passed to grammar_begin before the run. The grammar must never see a
                // negative id: when the prompt has images it gets a copy of the ids with every mark replaced
                // by the image_pad id; without images it gets the ids as today, with no copy. A refusal answers
                // ERR grammar and no run happens; the conversation is not touched.
                let grammar_json = grammar_of(&keys);
                let gram_copy: Vec<i32>;
                let gram_input: &[i32] = if grammar_json.is_none() || prompt.images.is_empty() {
                    input
                } else {
                    let pad =
                        image_pad_id.expect("a prompt with images was checked for <|image_pad|>");
                    gram_copy = input
                        .iter()
                        .map(|&id| if id < 0 { pad } else { id })
                        .collect();
                    &gram_copy
                };
                let grammar_on = match grammar_json {
                    Some(json) => match grammar_start(engine, json.as_bytes(), gram_input, prompt.reply_from) {
                        Ok(on) => on,
                        Err(why) => {
                            send(&mut writer, &mut write_ok, &format!("ERR grammar: {}", oneline(&why)));
                            continue;
                        }
                    },
                    None => false,
                };
                // The word penalty (logit_bias=LIST): set before the run, while the handle's thinking is not
                // over yet. A bad list answers ERR BGEN like the other keys, and a missing call is a refusal of
                // the same line. The penalty holds only while the model thinks: it leaves when the end of the
                // thinking is kept (the run's event below) and at the end of every request.
                let mut bias_on = false;
                let mut thinking_over_now = false;
                if let Some(list) = bias_of(&keys) {
                    if !prompt.thinking_over {
                        match engine.set_word_bias(0, Some(list)) {
                            Ok(()) => bias_on = true,
                            Err(why) => {
                                send(
                                    &mut writer,
                                    &mut write_ok,
                                    &format!("ERR BGEN {handle}: logit_bias: {}", oneline(&why)),
                                );
                                continue;
                            }
                        }
                    }
                }
                let n = input.len();
                let cap = max.min(context - n as i64).max(0) as usize;
                let stops = match &stop_ids {
                    Some(ids) => im_start_stops(input, ids, FIRST_STOP_MIN),
                    None => Vec::new(),
                };
                // The run's images: the held prompt's, each at the position its marks start.
                let blocks: Vec<ImageBlock> = prompt
                    .images
                    .iter()
                    .map(|(at, rows)| ImageBlock {
                        at: *at,
                        rows,
                    })
                    .collect();
                // The drawer's move, before anything of the current conversation is cut: when the input
                // continues it, no new call happens at all.
                let parked_flow = park_flow(engine, &mut conversation, &mut drawer, input);
                let run_start = Instant::now();
                let mut read_done = false;
                let mut resumed = 0usize;
                let run = conversation.run(
                    engine,
                    input,
                    RunOptions {
                        stops: &stops,
                        images: &blocks,
                        max_new: cap,
                        eos,
                        cancel: Some(&cancel),
                        top20: false,
                        drafts,
                        grammar: grammar_on,
                        sampling,
                        log_windows: window_log_path.is_some(),
                    },
                    &mut |event| match event {
                        Event::Resumed(position) => {
                            resumed = position;
                            send(&mut writer, &mut write_ok, &format!("RESUME {position} {n} {cap}"));
                        }
                        Event::ReadDone => {
                            read_done = true;
                            let ms = run_start.elapsed().as_secs_f64() * 1000.0;
                            send(&mut writer, &mut write_ok, &done_line(n, n - resumed, ms, "length"));
                            send(&mut writer, &mut write_ok, "BADM 0 2");
                        }
                        Event::Tokens(ids) => {
                            // The end of the thinking kept in the window: the word penalty leaves at once, the
                            // draws that follow go on without it, and the handle's thinking is over - no later
                            // run of the handle sets it again.
                            if bias_on && think_close_id.is_some_and(|id| ids.contains(&id)) {
                                bias_on = false;
                                thinking_over_now = true;
                                if let Err(why) = engine.set_word_bias(0, None) {
                                    eprintln!("e5: cannot clear the word penalty: {}", oneline(&why));
                                }
                            }
                            let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
                            send(&mut writer, &mut write_ok, &format!("BT 0 {}", ids.join(" ")));
                        }
                    },
                );
                match run {
                    Ok(run) => {
                        if !read_done {
                            // The read was cancelled: the DONE line with cancel instead of length, then
                            // BADM 0 0, and no BDONE.
                            let ms = run_start.elapsed().as_secs_f64() * 1000.0;
                            send(&mut writer, &mut write_ok, &done_line(n, n - resumed, ms, "cancel"));
                            send(&mut writer, &mut write_ok, "BADM 0 0");
                        } else {
                            let word = match run.finish {
                                Finish::Stop => "stop",
                                Finish::Length => "length",
                                Finish::Cancel => "cancel",
                                Finish::Error => "error",
                            };
                            let tokens = run.tokens.len();
                            send(
                                &mut writer,
                                &mut write_ok,
                                &format!(
                                    "BDONE 0 {tokens} {word} {:.1} {} {} {} 0 0 0 0",
                                    run.decode_ms, run.drafts_accepted, run.drafts_offered, run.windows
                                ),
                            );
                        }
                        // E5h: one line on stderr after every run, a cancelled read included.
                        eprintln!(
                            "{}",
                            run_line(&run, n, conversation.snapshots().len())
                        );
                        // The window log: one JSON line per logged run, appended to the path E5_WINDOW_LOG
                        // gave. A write error is one line on stderr and never stops the server.
                        if let Some(path) = &window_log_path {
                            if let Err(why) = append_window_log(path, &window_log_line(&run, n)) {
                                eprintln!("e5: cannot write the window log: {why}");
                            }
                        }
                        // The run ended: MORE may extend its handle's prompt with its tokens.
                        last_run = Some(LastRun {
                            handle,
                            tokens: run.tokens.clone(),
                            finish: run.finish,
                            more_done: false,
                        });
                    }
                    Err(text) => {
                        send(&mut writer, &mut write_ok, &format!("ERR {}", oneline(&text)));
                        // E5h: an engine error is one line on stderr.
                        eprintln!("e5: error {}", oneline(&text));
                        // The run never ended: MORE has no last run to extend.
                        last_run = None;
                    }
                }
                // The penalty holds only while the model thinks: it leaves at the end of every request too - a
                // stop, a length, a cancel or an error - so no other request inherits it.
                if bias_on {
                    if let Err(why) = engine.set_word_bias(0, None) {
                        eprintln!("e5: cannot clear the word penalty: {}", oneline(&why));
                    }
                }
                // The thinking ended in the run (its end token was kept): the handle's later runs go on
                // without the penalty, even when their keys carry the list.
                if thinking_over_now {
                    if let Some(prompt) = held.get_mut(&handle) {
                        prompt.thinking_over = true;
                    }
                }
                // A parked one that is a prefix of the conversation now live is dropped: the run read past it.
                if parked_flow {
                    for gone in drawer.drop_prefixes(conversation.live()) {
                        if let Err(why) = engine.cells_drop(gone.cells_id) {
                            eprintln!("e5: cannot drop the cells: {why}");
                        }
                        eprintln!("e5: dropped a parked conversation of {} tokens", gone.live.len());
                    }
                }
                // The Guard goes after every run, also after an error or a cancel.
                if grammar_json.is_some() {
                    if let Err(why) = engine.grammar_end() {
                        send(&mut writer, &mut write_ok, &format!("ERR grammar: {}", oneline(&why)));
                    }
                }
            }
            Command::Unknown(text) => send(&mut writer, &mut write_ok, &format!("ERR {}", oneline(&text))),
        }
    }

    if !write_ok {
        // stdout is gone: the listener stays blocked on its read until the process ends; do not join it.
        return Err("serve: stdout is gone".to_string());
    }
    listener
        .join()
        .map_err(|_| "serve: the listener thread panicked".to_string())?;
    Ok(())
}

/// The listener thread: owns the reader, parses commands, sets the current cancel flag for `STOP` and `BSTOP`
/// at once (they are never queued) and sends everything else to the worker in arrival order. `QUIT` or end of
/// input sets the current flag and drops the sender, which closes the channel.
fn listen<R: BufRead>(
    mut reader: R,
    tx: mpsc::Sender<Command>,
    current: Arc<Mutex<Option<Arc<AtomicI32>>>>,
) {
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break, // end of input
            Ok(_) => {}
            Err(_) => break, // a read error ends the input too
        }
        let text = line.trim_end_matches(['\n', '\r']);
        if text.is_empty() {
            continue;
        }
        if text == "QUIT" {
            break;
        }
        if text == "STOP" || text.starts_with("BSTOP ") {
            set_current(&current);
            continue;
        }
        if let Some(rest) = text.strip_prefix("PROMPT ") {
            match parse_prompt_header(rest) {
                Ok((plain, cuts, len, images)) => {
                    let mut body = vec![0u8; len];
                    if reader.read_exact(&mut body).is_err() {
                        break; // the body was cut short: end of input
                    }
                    if tx
                        .send(Command::Prompt {
                            plain,
                            cuts,
                            body,
                            images,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(why) => {
                    if tx.send(Command::PromptFail(why)).is_err() {
                        break;
                    }
                }
            }
            continue;
        }
        if let Some(rest) = text.strip_prefix("IMAGE ") {
            let command = match parse_image_len(rest) {
                Ok(len) if len > IMAGE_MAX_BYTES => {
                    // Over the limit: the bytes are read and dropped, then the error goes to the worker.
                    let mut scratch = vec![0u8; 64 * 1024];
                    let mut left = len;
                    let mut cut = false;
                    while left > 0 {
                        let n = left.min(scratch.len());
                        if reader.read_exact(&mut scratch[..n]).is_err() {
                            cut = true;
                            break;
                        }
                        left -= n;
                    }
                    if cut {
                        break; // the body was cut short: end of input
                    }
                    Command::ImageFail(format!(
                        "the image of {len} bytes is over the 64 MiB limit"
                    ))
                }
                Ok(len) => {
                    let mut body = vec![0u8; len];
                    if reader.read_exact(&mut body).is_err() {
                        break; // the body was cut short: end of input
                    }
                    Command::Image { body }
                }
                Err(why) => Command::ImageFail(why),
            };
            if tx.send(command).is_err() {
                break;
            }
            continue;
        }
        if let Some(rest) = text.strip_prefix("PMATCH ") {
            let command = match parse_handle(rest) {
                Ok(handle) => Command::Pmatch(handle),
                Err(why) => Command::Unknown(why),
            };
            if tx.send(command).is_err() {
                break;
            }
            continue;
        }
        if let Some(rest) = text.strip_prefix("PFREE ") {
            let command = match parse_handle(rest) {
                Ok(handle) => Command::Pfree(handle),
                Err(why) => Command::Unknown(why),
            };
            if tx.send(command).is_err() {
                break;
            }
            continue;
        }
        if let Some(rest) = text.strip_prefix("MORE ") {
            // MORE <handle> <len> followed by <len> bytes of text, not by a line.
            let mut words = rest.split_whitespace();
            let command = match (
                words.next().and_then(|w| w.parse().ok()),
                words.next().and_then(|w| w.parse().ok()),
            ) {
                (Some(handle), Some(len)) => {
                    let mut body = vec![0u8; len];
                    if reader.read_exact(&mut body).is_err() {
                        break; // the body was cut short: end of input
                    }
                    Command::More { handle, body }
                }
                _ => Command::Unknown("MORE needs a handle and a length".to_string()),
            };
            if tx.send(command).is_err() {
                break;
            }
            continue;
        }
        if let Some(rest) = text.strip_prefix("BGEN ") {
            match parse_bgen(rest) {
                Ok((max, keys, handle)) => {
                    // Each BGEN gets its own new flag, kept as the current one.
                    let cancel = Arc::new(AtomicI32::new(0));
                    if let Ok(mut guard) = current.lock() {
                        *guard = Some(Arc::clone(&cancel));
                    }
                    if tx.send(Command::Bgen {
                        max,
                        keys,
                        handle,
                        cancel,
                    })
                    .is_err()
                    {
                        break;
                    }
                }
                Err(why) => {
                    if tx.send(Command::Unknown(why)).is_err() {
                        break;
                    }
                }
            }
            continue;
        }
        if tx
            .send(Command::Unknown(format!("unknown command: {text}")))
            .is_err()
        {
            break;
        }
    }
    // QUIT or end of input: set the current flag and close the channel (tx drops here).
    set_current(&current);
}

/// A parsed `PROMPT` header: the plain spans, the cut positions, the body length and the `images=` keys (`None`
/// when the header carried no such word).
type PromptHeader = (Vec<(usize, usize)>, Vec<usize>, usize, Option<Vec<String>>);

/// The `PROMPT` header after the command word: `<len> [plain=a:b,...] [cut=c,...] [images=k,k] [head words]`.
/// Mirrors Basalt's scan: the length is the first word that parses whole and carries no '='; `plain=`/`cut=`
/// carry the spans, `images=` the cache keys in order; any other word with '=' is a head word and is ignored.
fn parse_prompt_header(rest: &str) -> Result<PromptHeader, String> {
    let mut plain = Vec::new();
    let mut cuts = Vec::new();
    let mut images: Option<Vec<String>> = None;
    let mut len: Option<usize> = None;
    for word in rest.split_whitespace() {
        if let Some(spans) = word.strip_prefix("plain=") {
            if !spans.is_empty() {
                for span in spans.split(',') {
                    let (a, b) = span
                        .split_once(':')
                        .ok_or_else(|| format!("plain span '{span}' is not a:b"))?;
                    let a: usize = a
                        .parse()
                        .map_err(|_| format!("plain span '{span}' start is not a number"))?;
                    let b: usize = b
                        .parse()
                        .map_err(|_| format!("plain span '{span}' end is not a number"))?;
                    plain.push((a, b));
                }
            }
        } else if let Some(list) = word.strip_prefix("cut=") {
            if !list.is_empty() {
                for cut in list.split(',') {
                    let cut: usize = cut
                        .parse()
                        .map_err(|_| format!("cut '{cut}' is not a number"))?;
                    cuts.push(cut);
                }
            }
        } else if let Some(list) = word.strip_prefix("images=") {
            let mut keys = Vec::new();
            for key in list.split(',') {
                if !key.is_empty() {
                    keys.push(key.to_string());
                }
            }
            images = Some(keys);
        } else if !word.contains('=') && len.is_none() {
            if let Ok(parsed) = word.parse::<usize>() {
                len = Some(parsed);
            }
        }
    }
    let len = len.ok_or_else(|| "PROMPT header carries no length".to_string())?;
    if len > (1usize << 31) {
        return Err(format!("PROMPT length {len} is too large"));
    }
    // The cuts are ascending byte offsets into the body (Basalt rejects a cut that is not above the previous
    // one or past the body).
    let mut previous: Option<usize> = None;
    for &cut in &cuts {
        if cut > len {
            return Err(format!("cut {cut} is past the body of {len} bytes"));
        }
        if let Some(previous) = previous {
            if cut <= previous {
                return Err(format!("cut {cut} is not above the previous cut"));
            }
        }
        previous = Some(cut);
    }
    Ok((plain, cuts, len, images))
}

/// The length of an `IMAGE <len>` line: the first whitespace-separated word, all digits.
fn parse_image_len(rest: &str) -> Result<usize, String> {
    let word = rest
        .split_whitespace()
        .next()
        .ok_or_else(|| "no length".to_string())?;
    word.parse()
        .map_err(|_| format!("length '{word}' is not a number"))
}

/// The handle of a `PMATCH`/`PFREE` line: the first whitespace-separated word, all digits.
fn parse_handle(rest: &str) -> Result<u64, String> {
    let word = rest
        .split_whitespace()
        .next()
        .ok_or_else(|| "no handle".to_string())?;
    word.parse()
        .map_err(|_| format!("handle '{word}' is not a number"))
}

/// `BGEN 0 <max> <keys> #<handle>` after the command word: slot 0, the max_new, the keys and the handle after
/// the last '#'.
fn parse_bgen(rest: &str) -> Result<(i64, String, u64), String> {
    let hash = rest
        .rfind('#')
        .ok_or_else(|| "BGEN carries no #handle".to_string())?;
    let (head, handle_text) = rest.split_at(hash);
    let handle_text = &handle_text[1..];
    let handle: u64 = handle_text
        .trim()
        .parse()
        .map_err(|_| format!("BGEN handle '{handle_text}' is not a number"))?;
    let mut words = head.split_whitespace();
    let slot: i64 = words
        .next()
        .ok_or_else(|| "BGEN carries no slot".to_string())?
        .parse()
        .map_err(|_| "BGEN slot is not a number".to_string())?;
    if slot != 0 {
        return Err(format!("BGEN: slot {slot} is not 0"));
    }
    let max: i64 = words
        .next()
        .ok_or_else(|| "BGEN carries no max_new".to_string())?
        .parse()
        .map_err(|_| "BGEN max_new is not a number".to_string())?;
    let keys = words.collect::<Vec<_>>().join(" ");
    Ok((max, keys, handle))
}

/// Encodes one PROMPT body: the segments are the ranges between 0, the cuts and len; a segment is plain text
/// when its exact range is in `plain`, special otherwise. Special segments let token type 3/4 literals (like
/// `<|im_start|>`) through; each segment is pre-tokenized on its own (the doc comment of `encode`).
fn encode_prompt(
    tokenizer: &mut Tokenizer,
    plain: &[(usize, usize)],
    cuts: &[usize],
    body: &[u8],
) -> Result<Vec<i32>, String> {
    let text = std::str::from_utf8(body).map_err(|_| "the prompt body is not UTF-8".to_string())?;
    let len = body.len();
    let mut bounds = vec![0usize];
    bounds.extend_from_slice(cuts);
    bounds.push(len);
    let mut ids: Vec<i32> = Vec::new();
    for pair in bounds.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start == end {
            continue;
        }
        let segment = text
            .get(start..end)
            .ok_or_else(|| format!("the cut at {start} splits a character"))?;
        let special = !plain.contains(&(start, end));
        let made = tokenizer.encode([(segment, special)].into_iter());
        for id in made {
            ids.push(
                i32::try_from(id)
                    .map_err(|_| format!("token id {id} does not fit an i32"))?,
            );
        }
    }
    if ids.is_empty() {
        return Err("empty prompt".to_string());
    }
    Ok(ids)
}

/// The ids the stop rule reads, looked up once when serve starts: the `<|im_start|>` token as a special segment
/// and "system" and "assistant" as plain ones, each exactly one token. A token that is not one token gives
/// `None` and that part of the rule is off: without a system id no turn is skipped, without an assistant id no
/// turn is excluded.
pub struct StopIds {
    /// The `<|im_start|>` token id.
    pub im_start: i32,
    /// The "system" token id, None when it is not one token.
    pub system: Option<i32>,
    /// The "assistant" token id, None when it is not one token.
    pub assistant: Option<i32>,
}

impl StopIds {
    /// Looks the three ids up in the tokenizer: "<|im_start|>" as a special segment, "system" and "assistant" as
    /// plain ones, each exactly one token. None when "<|im_start|>" is not one token: then there are no stops at
    /// all.
    fn lookup(tokenizer: &mut Tokenizer) -> Option<Self> {
        fn one(tokenizer: &mut Tokenizer, text: &str, special: bool) -> Option<i32> {
            let made = tokenizer.encode([(text, special)].into_iter());
            if made.len() != 1 {
                return None;
            }
            i32::try_from(made[0]).ok()
        }
        let im_start = one(tokenizer, "<|im_start|>", true)?;
        Some(Self {
            im_start,
            system: one(tokenizer, "system", false),
            assistant: one(tokenizer, "assistant", false),
        })
    }
}

/// The least tokens before the first stop: the end of the system prompt counts only at or past it.
const FIRST_STOP_MIN: usize = 2048;

/// The stops of a run over `input`, as `root_boundary` in Basalt's prompt_parts.hpp finds the first one: the scan
/// walks the positions of the `<|im_start|>` token from index 1 up and skips one whose next token is
/// `ids.system` (a run of leading system turns is one system prompt); at the first other one the stop is taken
/// only when it sits at or past `min_tokens` tokens and does not open the reply (`ids.assistant`), else there is
/// no first stop. The last stop is the last `<|im_start|>`, taken when its position is above 0, also when there
/// is no first stop. No repeats.
pub fn im_start_stops(input: &[i32], ids: &StopIds, min_tokens: usize) -> Vec<i64> {
    let positions: Vec<usize> = input
        .iter()
        .enumerate()
        .filter(|(_, token)| **token == ids.im_start)
        .map(|(position, _)| position)
        .collect();
    let mut first: Option<i64> = None;
    for &position in &positions {
        if position == 0 {
            continue; // the scan walks from index 1 up
        }
        let next = input.get(position + 1).copied();
        if ids.system.is_some_and(|system| next == Some(system)) {
            continue; // a system turn does not end the system prompt
        }
        let opens_reply = ids.assistant.is_some_and(|assistant| next == Some(assistant));
        if position >= min_tokens && !opens_reply {
            first = Some(position as i64);
        }
        break;
    }
    let mut stops: Vec<i64> = Vec::new();
    if let Some(first) = first {
        stops.push(first);
    }
    if let Some(&last) = positions.last() {
        if last > 0 && stops.last() != Some(&(last as i64)) {
            stops.push(last as i64);
        }
    }
    stops
}

/// Starts the grammar for a run over `input`. After a MORE the input holds the start of the reply too, from
/// `reply_from` on: grammar_begin sees the prompt alone and the reply is then fed to the guard token by token, so
/// the run goes on in the state the reply had, inside a tool call too. grammar_begin over the whole input would
/// only find the last think tag and start the grammar afresh. A token the guard refuses (none should: it let every
/// one of them through before) falls back to that, with one line on stderr.
fn grammar_start(engine: &Engine, json: &[u8], input: &[i32], reply_from: usize) -> Result<bool, String> {
    let (prompt, reply) = input.split_at(reply_from.min(input.len()));
    let on = engine.grammar_begin(json, prompt)?;
    if !on || reply.is_empty() {
        return Ok(on);
    }
    let rows = i32::try_from(reply.len()).map_err(|_| "more reply tokens than i32::MAX".to_string())?;
    let miss = engine.grammar_scan(reply, rows, 0, false)?;
    if miss < 0 {
        return Ok(true);
    }
    eprintln!("e5: the grammar refused token {miss} of the {rows} the reply already has; it starts afresh");
    engine.grammar_end()?;
    engine.grammar_begin(json, input)
}

/// The value of the `grammar=` key as it came: the compact grammar json the BGEN carries, passed on to
/// grammar_begin unchanged. None when the keys carry no grammar.
fn grammar_of(keys: &str) -> Option<&str> {
    keys.split_whitespace().find_map(|word| word.strip_prefix("grammar="))
}

/// The value of the `logit_bias=` key as it came: the word penalty list the BGEN carries, passed on to the
/// engine's logit_bias call (parse_logit_bias on the C side). None when the keys carry no logit_bias.
fn bias_of(keys: &str) -> Option<&str> {
    keys.split_whitespace().find_map(|word| word.strip_prefix("logit_bias="))
}

/// The sampling the BGEN keys ask for, or the `<key>: <why>` of the first bad key. The five keys are
/// temperature, top_p, top_k, min_p and seed; absent ones keep today's defaults: temperature 0 (greedy),
/// top_p 1, top_k 0, min_p 0 and no seed. `clip` is accepted silently, and `grammar` and `logit_bias` are read
/// by the BGEN branch; any other key that would change the text is ignored, with one notice per key on stderr (`noticed`
/// is the process's set of noticed keys). A temperature of 0 or less leaves the run greedy: `None`, the calls
/// it always made.
fn sampling_of(keys: &str, noticed: &mut HashSet<String>) -> Result<Option<Sampling>, String> {
    let mut temperature: Option<f32> = None;
    let mut top_p: Option<f32> = None;
    let mut top_k: Option<i32> = None;
    let mut min_p: Option<f32> = None;
    let mut seed: Option<u64> = None;
    for word in keys.split_whitespace() {
        let (name, value) = word.split_once('=').unwrap_or((word, ""));
        match name {
            "temperature" => temperature = Some(value.parse().map_err(|_| "temperature: not a number".to_string())?),
            "top_p" => top_p = Some(value.parse().map_err(|_| "top_p: not a number".to_string())?),
            "top_k" => top_k = Some(value.parse().map_err(|_| "top_k: not a number".to_string())?),
            "min_p" => min_p = Some(value.parse().map_err(|_| "min_p: not a number".to_string())?),
            "seed" => seed = Some(value.parse().map_err(|_| "seed: not a number".to_string())?),
            "clip" => {}
            "grammar" => {}   // the BGEN branch reads the value and passes it to grammar_begin
            "logit_bias" => {} // the BGEN branch reads the list and sets the word penalty
            _ => {
                if noticed.insert(name.to_string()) {
                    eprintln!(
                        "e5 serve: key '{name}' is ignored: this engine changes its text with temperature, \
                         top_p, top_k, min_p and seed only (once)"
                    );
                }
            }
        }
    }
    if let Some(t) = temperature {
        if !t.is_finite() {
            return Err("temperature: not finite".to_string());
        }
        if t < 0.0 {
            return Err("temperature: negative".to_string());
        }
    }
    if let Some(p) = top_p {
        if !(p > 0.0 && p <= 1.0) {
            return Err("top_p: outside (0, 1]".to_string());
        }
    }
    if let Some(k) = top_k {
        if k < -1 {
            return Err("top_k: below -1".to_string());
        }
    }
    if let Some(m) = min_p {
        if !(0.0..=1.0).contains(&m) {
            return Err("min_p: outside [0, 1]".to_string());
        }
    }
    let temperature = temperature.unwrap_or(0.0);
    if temperature <= 0.0 {
        return Ok(None);
    }
    Ok(Some(Sampling {
        temperature,
        top_p: top_p.unwrap_or(1.0),
        min_p: min_p.unwrap_or(0.0),
        top_k: top_k.unwrap_or(0),
        seed,
    }))
}

/// The DONE line of the read: eighteen words in all, the finish word `length` or `cancel`, the tokens the read
/// took and the read's milliseconds in the protocol's two read-time slots.
fn done_line(n: usize, tokens_read: usize, ms: f64, finish: &str) -> String {
    format!("DONE 0 {n} {ms:.1} 0.0 {finish} 0 0 0 0 0 0 0 0.0 {tokens_read} 0 0 {ms:.1}")
}

/// E5h: the one stderr line after every run — a cancelled read included:
/// "e5: <finish> prompt <n> = <reused> reused + <read> read in <ms> ms, <tokens> tokens in <ms> ms
/// (<tok/s> tok/s), drafts <accepted>/<offered> in <windows> windows, grammar redraws <r>, snapshots <k>".
fn run_line(run: &Run, n: usize, snapshots: usize) -> String {
    let word = match run.finish {
        Finish::Stop => "stop",
        Finish::Length => "length",
        Finish::Cancel => "cancel",
        Finish::Error => "error",
    };
    let tokens = run.tokens.len();
    let tok_s = if run.decode_ms > 0.0 {
        tokens as f64 / (run.decode_ms / 1000.0)
    } else {
        0.0
    };
    format!(
        "e5: {word} prompt {n} = {} reused + {} read in {:.1} ms, {tokens} tokens in {:.1} ms ({tok_s:.1} tok/s), drafts {}/{} in {} windows, grammar redraws {}, snapshots {snapshots}",
        run.resumed_at,
        n - run.resumed_at,
        run.prompt_ms,
        run.decode_ms,
        run.drafts_accepted,
        run.drafts_offered,
        run.windows,
        run.grammar_redraws
    )
}

/// The one JSON line a logged run appends to the window log: `{"prompt": n, "tokens": t, "decode_ms": x,
/// "windows": [...]}`, one object per window note in the order of the windows.
fn window_log_line(run: &Run, n: usize) -> String {
    let mut s = format!(
        "{{\"prompt\": {n}, \"tokens\": {}, \"decode_ms\": {:.1}, \"windows\": [",
        run.tokens.len(),
        run.decode_ms
    );
    for (index, note) in run.window_log.iter().enumerate() {
        if index > 0 {
            s.push_str(", ");
        }
        let chances: Vec<String> = note.chances.iter().map(|c| format!("{c}")).collect();
        s.push_str(&format!(
            "{{\"chances\": [{}], \"own\": {}, \"offered\": {}, \"accepted\": {}, \"pruned\": {}, \
             \"ended\": {}, \"ms\": {:.3}}}",
            chances.join(", "),
            note.own,
            note.offered,
            note.accepted,
            note.pruned,
            note.ended,
            note.ms
        ));
    }
    s.push_str("]}");
    s
}

/// Appends one line to the window log's file, creating it when it does not exist yet; the failure text goes
/// back for the caller's stderr line.
fn append_window_log(path: &str, line: &str) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("{path}: {e}"))?;
    std::io::Write::write_all(&mut file, line.as_bytes())
        .and_then(|()| std::io::Write::write_all(&mut file, b"\n"))
        .map_err(|e| format!("{path}: {e}"))
}

/// Writes one line and flushes: the driver reads line by line, so every line must reach it at once.
fn reply<W: Write>(writer: &mut W, line: &str) -> std::io::Result<()> {
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// Writes one line; a write failure (stdout is gone) is recorded in `write_ok` and the worker stops after the
/// current command.
fn send<W: Write>(writer: &mut W, write_ok: &mut bool, line: &str) {
    if reply(writer, line).is_err() {
        *write_ok = false;
    }
}

/// The text of an ERR line on one line.
fn oneline(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

/// Sets the current cancel flag (STOP and BSTOP do it at once; QUIT or end of input does it before the channel
/// closes). With no BGEN in flight there is nothing to set.
fn set_current(current: &Mutex<Option<Arc<AtomicI32>>>) {
    if let Ok(guard) = current.lock() {
        if let Some(flag) = guard.as_ref() {
            flag.store(1, Ordering::SeqCst);
        }
    }
}