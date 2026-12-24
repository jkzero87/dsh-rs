//! Piece E5c: serve one request at a time over Basalt's line protocol.
//!
//! The protocol is the one `crates/engine-server`'s `Driver::chat_stream_token` speaks and `crates/engine-wire`'s
//! sse.rs parses: `INFO` and `READY` at start, `PROMPT <len>` followed by exactly `<len>` bytes of body (not by
//! a line), `PMATCH`, `PFREE`, `MORE <handle> <len>` followed by `<len>` bytes of text, `BGEN 0 <max> <keys>
//! #<handle>`, `STOP`/`BSTOP` and `QUIT`. The calling thread is
//! the worker and the only one that touches the engine; a listener thread owns the reader, parses commands and
//! sets the current cancel flag for `STOP` and `BSTOP` at once (they are never queued), sending everything else
//! to the worker in arrival order. `QUIT` or end of input sets the current flag and closes the channel. A bad
//! command or an engine error answers `ERR <text on one line>` and the loop goes on.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use engine_tokenizer::Tokenizer;

use crate::api::Engine;
use crate::conversation::{resume_at, Conversation, Event, Finish, Run, RunOptions, Sampling};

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
    /// `MORE <handle> <len>` followed by `<len>` bytes of text: extend the handle's held prompt with the last
    /// run's tokens (without its end token) and the text as a special segment. Valid only when the last run was
    /// for that handle and ended with stop.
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
    // The last run that ended, for MORE: it is cleared when a run fails to end.
    let mut last_run: Option<LastRun> = None;
    let mut write_ok = true;
    // The keys already noticed on stderr: one notice per key per process.
    let mut noticed_keys: HashSet<String> = HashSet::new();
    // The stop ids are looked up once, when serve starts, not in every request.
    let stop_ids = StopIds::lookup(tokenizer);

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
            Command::More { handle, body } => {
                // MORE extends the handle's held prompt with the last run's tokens (without its end token) and
                // the text as a special segment. It is valid only when the last run was for that handle and
                // ended with stop, once per run; otherwise the reply is the ERR line.
                let why = match held.get(&handle) {
                    None => Some("no prompt is held under that handle".to_string()),
                    Some(_) => match &last_run {
                        None => Some("no run has ended".to_string()),
                        Some(last) => match (last.handle == handle, last.more_done, last.finish) {
                            (false, _, _) => Some(format!("the last run was for handle {}", last.handle)),
                            (_, true, _) => {
                                Some("the run for that handle has already been extended".to_string())
                            }
                            (_, _, Finish::Stop) => None,
                            (_, _, Finish::Length) => Some("the last run ended with length".to_string()),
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
                        // The new held prompt: the old one, the run's tokens without the final end token, and
                        // the added text's ids. A BGEN on the handle then resumes at the end of live, which
                        // holds the whole conversation.
                        let last = last_run.as_ref().expect("MORE checked the last run");
                        let kept = last.tokens.len().saturating_sub(1);
                        let mut input = held
                            .get(&handle)
                            .expect("MORE checked the held prompt")
                            .clone();
                        input.extend_from_slice(&last.tokens[..kept]);
                        input.extend_from_slice(&ids);
                        let n = input.len();
                        held.insert(handle, input);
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
                // The grammar key, passed to grammar_begin unchanged with the prompt's ids, before the run. A
                // refusal answers ERR grammar and no run happens; the conversation is not touched.
                let grammar_json = grammar_of(&keys);
                let grammar_on = match grammar_json {
                    Some(json) => match engine.grammar_begin(json.as_bytes(), input) {
                        Ok(on) => on,
                        Err(why) => {
                            send(&mut writer, &mut write_ok, &format!("ERR grammar: {}", oneline(&why)));
                            continue;
                        }
                    },
                    None => false,
                };
                let n = input.len();
                let cap = max.min(context - n as i64).max(0) as usize;
                let stops = match &stop_ids {
                    Some(ids) => im_start_stops(input, ids, FIRST_STOP_MIN),
                    None => Vec::new(),
                };
                let run_start = Instant::now();
                let mut read_done = false;
                let mut resumed = 0usize;
                let run = conversation.run(
                    engine,
                    input,
                    RunOptions {
                        stops: &stops,
                        images: &[],
                        max_new: cap,
                        eos,
                        cancel: Some(&cancel),
                        top20: false,
                        drafts,
                        grammar: grammar_on,
                        sampling,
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

/// The value of the `grammar=` key as it came: the compact grammar json the BGEN carries, passed on to
/// grammar_begin unchanged. None when the keys carry no grammar.
fn grammar_of(keys: &str) -> Option<&str> {
    keys.split_whitespace().find_map(|word| word.strip_prefix("grammar="))
}

/// The sampling the BGEN keys ask for, or the `<key>: <why>` of the first bad key. The five keys are
/// temperature, top_p, top_k, min_p and seed; absent ones keep today's defaults: temperature 0 (greedy),
/// top_p 1, top_k 0, min_p 0 and no seed. `clip` is accepted silently and `grammar` is read by the BGEN
/// branch; any other key that would change the text is ignored, with one notice per key on stderr (`noticed`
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
            "grammar" => {} // the BGEN branch reads the value and passes it to grammar_begin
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