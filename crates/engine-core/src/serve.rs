//! Piece E5c: serve one request at a time over Basalt's line protocol.
//!
//! The protocol is the one `crates/engine-server`'s `Driver::chat_stream_token` speaks and `crates/engine-wire`'s
//! sse.rs parses: `INFO` and `READY` at start, `PROMPT <len>` followed by exactly `<len>` bytes of body (not by
//! a line), `PMATCH`, `PFREE`, `BGEN 0 <max> <keys> #<handle>`, `STOP`/`BSTOP` and `QUIT`. The calling thread is
//! the worker and the only one that touches the engine; a listener thread owns the reader, parses commands and
//! sets the current cancel flag for `STOP` and `BSTOP` at once (they are never queued), sending everything else
//! to the worker in arrival order. `QUIT` or end of input sets the current flag and closes the channel. A bad
//! command or an engine error answers `ERR <text on one line>` and the loop goes on.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use engine_tokenizer::Tokenizer;

use crate::api::Engine;
use crate::conversation::{resume_at, Conversation, Event, Finish, RunOptions};

/// One command the listener sends to the worker, in arrival order.
enum Command {
    /// A `PROMPT` whose header parsed: the plain byte spans, the cut offsets and the body bytes.
    Prompt {
        plain: Vec<(usize, usize)>,
        cuts: Vec<usize>,
        body: Vec<u8>,
    },
    /// A `PROMPT` whose header did not parse: the worker answers `PROMPT ERR <text>`.
    PromptFail(String),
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
    /// Anything else: the worker answers `ERR <text>`.
    Unknown(String),
}

/// Serves one request at a time: `engine` on slot 0 over `reader`/`writer`, `tokenizer` for the prompt bodies,
/// `context` the slot's room and `eos` the end tokens. The listener thread owns `reader`; the worker (this
/// thread) owns `writer` and the engine. Returns when `QUIT` or end of input closes the channel, or on a write
/// failure or a listener panic.
pub fn serve<R, W>(
    engine: &Engine,
    tokenizer: &mut Tokenizer,
    reader: R,
    mut writer: W,
    context: i64,
    eos: &[i32],
) -> Result<(), String>
where
    R: BufRead + Send + 'static,
    W: Write,
{
    engine.prepare(0)?;
    reply(&mut writer, &format!("INFO context={context} batch_slots=1 engine=dsh-e5"))
        .map_err(|e| format!("serve: cannot write stdout: {e}"))?;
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
    let mut held: HashMap<u64, Vec<i32>> = HashMap::new();
    let mut next_handle: u64 = 1;
    let mut write_ok = true;

    while write_ok {
        let command = match rx.recv() {
            Ok(command) => command,
            // The channel is closed: QUIT or end of input set the current flag and dropped the sender.
            Err(_) => break,
        };
        match command {
            Command::Prompt { plain, cuts, body } => match encode_prompt(tokenizer, &plain, &cuts, &body) {
                Ok(input) => {
                    let handle = next_handle;
                    next_handle += 1;
                    let n = input.len();
                    held.insert(handle, input);
                    send(&mut writer, &mut write_ok, &format!("PROMPT {handle} {n}"));
                }
                // The driver reads a PROMPT reply or a PROMPT ERR; a plain ERR here would hang it.
                Err(text) => send(&mut writer, &mut write_ok, &format!("PROMPT ERR {}", oneline(&text))),
            },
            Command::PromptFail(text) => send(&mut writer, &mut write_ok, &format!("PROMPT ERR {}", oneline(&text))),
            Command::Pmatch(handle) => match held.get(&handle) {
                Some(input) => {
                    let reuse = resume_at(conversation.live(), conversation.snapshots(), input);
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
            Command::Bgen {
                max,
                keys,
                handle,
                cancel,
            } => {
                notice_greedy(&keys);
                let input = match held.get(&handle) {
                    Some(input) => input,
                    None => {
                        send(
                            &mut writer,
                            &mut write_ok,
                            &format!("ERR BGEN {handle}: no prompt is held under that handle"),
                        );
                        continue;
                    }
                };
                let n = input.len();
                let cap = max.min(context - n as i64).max(0) as usize;
                let stops = im_start_stops(tokenizer, input);
                let run_start = Instant::now();
                let mut read_done = false;
                let mut resumed = 0usize;
                let run = conversation.run(
                    engine,
                    input,
                    RunOptions {
                        stops: &stops,
                        max_new: cap,
                        eos,
                        cancel: Some(&cancel),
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
                        Event::Token(id) => {
                            send(&mut writer, &mut write_ok, &format!("BT 0 {id}"));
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
                            };
                            let tokens = run.tokens.len();
                            send(
                                &mut writer,
                                &mut write_ok,
                                &format!(
                                    "BDONE 0 {tokens} {word} {:.1} 0 0 {tokens} 0 0 0 0",
                                    run.decode_ms
                                ),
                            );
                        }
                    }
                    Err(text) => send(&mut writer, &mut write_ok, &format!("ERR {}", oneline(&text))),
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
                Ok((plain, cuts, len)) => {
                    let mut body = vec![0u8; len];
                    if reader.read_exact(&mut body).is_err() {
                        break; // the body was cut short: end of input
                    }
                    if tx.send(Command::Prompt { plain, cuts, body }).is_err() {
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

/// A parsed `PROMPT` header: the plain spans, the cut positions and the body length.
type PromptHeader = (Vec<(usize, usize)>, Vec<usize>, usize);

/// The `PROMPT` header after the command word: `<len> [plain=a:b,...] [cut=c,...] [head words]`. Mirrors
/// Basalt's scan: the length is the first word that parses whole and carries no '='; `plain=`/`cut=` carry the
/// spans; any other word with '=' is a head word and is ignored.
fn parse_prompt_header(rest: &str) -> Result<PromptHeader, String> {
    let mut plain = Vec::new();
    let mut cuts = Vec::new();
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
    Ok((plain, cuts, len))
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

/// The stops of a run over `input`: the position of the second and of the last `<|im_start|>` token in it (none
/// when there are fewer than two). The id comes from the tokenizer: encoding the literal as a special segment
/// gives exactly one id when the vocabulary holds it.
fn im_start_stops(tokenizer: &mut Tokenizer, input: &[i32]) -> Vec<i64> {
    let made = tokenizer.encode([("<|im_start|>", true)].into_iter());
    let Some(&id) = made.first() else {
        return Vec::new();
    };
    if made.len() != 1 {
        return Vec::new();
    }
    let id = id as i32;
    let positions: Vec<usize> = input
        .iter()
        .enumerate()
        .filter(|(_, token)| **token == id)
        .map(|(position, _)| position)
        .collect();
    if positions.len() < 2 {
        return Vec::new();
    }
    vec![positions[1] as i64, positions[positions.len() - 1] as i64]
}

/// The greedy notice: this version is greedy, so a temperature above 0 or a grammar in the keys prints one
/// notice on stderr, once per process.
static GREEDY_NOTICED: AtomicBool = AtomicBool::new(false);

fn notice_greedy(keys: &str) {
    let mut hot = false;
    for word in keys.split_whitespace() {
        if let Some(value) = word.strip_prefix("temperature=") {
            if value.parse::<f64>().map(|temperature| temperature > 0.0).unwrap_or(false) {
                hot = true;
            }
        }
        if word.starts_with("grammar=") {
            hot = true;
        }
    }
    if hot && !GREEDY_NOTICED.swap(true, Ordering::Relaxed) {
        eprintln!("e5 serve: this version is greedy, so a temperature above 0 or a grammar is ignored (once)");
    }
}

/// The DONE line of the read: eighteen words in all, the finish word `length` or `cancel`, the tokens the read
/// took and the read's milliseconds in the protocol's two read-time slots.
fn done_line(n: usize, tokens_read: usize, ms: f64, finish: &str) -> String {
    format!("DONE 0 {n} {ms:.1} 0.0 {finish} 0 0 0 0 0 0 0 0.0 {tokens_read} 0 0 {ms:.1}")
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