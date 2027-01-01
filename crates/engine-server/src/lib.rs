//! E4c-1: the engine driver.
//!
//! Starts an engine process and speaks the slot protocol it recorded on
//! stdout/stdin (scratch/e4/notes-e4c1.md): PROMPT with the request body, the
//! PROMPT reply naming the slot and the prompt length, PMATCH, BGEN, then
//! every engine line fed to `engine_wire::ChatStream` until BDONE, closed
//! with BSTOP and PFREE — the same sequence Basalt 0.9.0 ran on the oracle
//! recording.
//!
//! One request at a time, blocking: `chat` returns the SSE body. Cancelling a
//! running chat (the E5 recording, scratch/e5/c2/python): while the request
//! is still in prefill — its BADM not in yet — a cancel sends STOP, and the
//! engine ends the run with `BADM 0 0` and no BDONE; after the BADM a cancel
//! sends BSTOP, and the engine answers with a cancelled BDONE. `chat` returns
//! the cut SSE either way, and PFREE only ever follows `BADM 0 0` or BDONE.
//!
//! E4c-2b: [`chat_stream_token`](Driver::chat_stream_token) ties a run to a
//! [`CancelToken`] shared with the HTTP response body: a job whose token was
//! cancelled before it starts is skipped (nothing reaches the engine — a
//! stop line before its BGEN would be ignored, scratch/e4/notes-e4c2b.md
//! STEP 1(b)), and a token cancelled while its run is the active one gets
//! its STOP or BSTOP at once ([`cancel_run`](Driver::cancel_run)), decided
//! under the same lock that protects the active run, so a late stop line can
//! never land on another request's run. [`engine_gone`](Driver::engine_gone)
//! reports the engine closing its stdout.
//!
//! The config is the oracle server's (engine_wire::ORACLE_SERVER) with the
//! context size parsed from the engine's INFO line at spawn. The tokenizer
//! loads from DSH_TOKENIZER_DIR at spawn.

mod repeat;

use engine_tokenizer::Tokenizer;
use engine_wire::{
    ChatStream, WireConfig, bgen_cmd, early_close_effort, images, prompt_cmd, request_max_tokens,
    ORACLE_SERVER,
};
use repeat::Repeats;
use serde_json::Value;
use std::io::{self, BufRead, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

/// The wrap text the budget sends when the reply is inside the reasoning with
/// nothing held back (Basalt's wrap-up at the budget): a sentence that ends
/// the thinking, the tag itself. Any other reply gets the empty text and
/// just goes on.
const THINKING_WRAP_TEXT: &str =
    "\n\nI have thought about this long enough; time to give my answer.</think>";

/// The tokens of a watched reply's first run: no thought is closed before
/// 6,000 characters (repeat.rs), about this many tokens.
const FIRST_SLICE: i64 = 1536;
/// The tokens of every later run while the reply is inside the reasoning. A
/// run costs a MORE and one window without drafts; a longer one closes later.
const SLICE: i64 = 512;

/// The driver handle. Cloning shares the engine process (the cancel test
/// clones to cancel from another thread); the process is quit when the last
/// clone drops.
pub struct Driver {
    inner: Arc<Inner>,
}

impl Clone for Driver {
    fn clone(&self) -> Self {
        Driver {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct Inner {
    stdin: Mutex<ChildStdin>,
    lines: Mutex<mpsc::Receiver<String>>,
    tok: Tokenizer,
    cfg: WireConfig,
    first_bt_waiters: Mutex<Vec<mpsc::Sender<()>>>,
    last_engine_line: Mutex<Option<String>>,
    reader: Mutex<Option<thread::JoinHandle<()>>>,
    child: Mutex<Option<Child>>,
    stderr: Arc<Mutex<Vec<String>>>,
    /// E4c-2b: the run a cancel may write a stop line for — set right after
    /// the run's BGEN is written, cleared when the chat ends on any path. A
    /// token cancels only while its own run is the active one, so a stop line
    /// never lands on another request's run. E5: the run's state (still in
    /// prefill or decoding) is guarded by this same lock.
    active_run: Mutex<Option<ActiveRun>>,
    /// E4c-2b: set when the engine closed its stdout (or a write to its
    /// stdin failed): the server exits non-zero once the bodies in flight
    /// have ended.
    engine_gone: AtomicBool,
    /// 2026-12-31: set when an engine ERR line named a broken card
    /// ([`is_fatal_engine_error`]): the engine process is stopped and the
    /// server takes its dead-engine path — the error still reaches the
    /// client, then the server exits with code 3.
    engine_fatal: AtomicBool,
    /// Close a thought that only repeats itself ([`Driver::set_think_stop`]).
    think_stop: AtomicBool,
    /// The engine's INFO line carries more_grammar=1: a run after a MORE goes
    /// on with the grammar where the reply was. Without it no reply is sliced.
    slices: bool,
    /// The engine's vocabulary size, from its INFO line (`logit_bias=<n_vocab>`),
    /// when the engine reports one: what `--word-bias` is checked against
    /// ([`Driver::set_word_bias`]). The fake engines of the test suite do not
    /// print it, so this is None there and word-bias is never set on them.
    vocab: Option<usize>,
    /// The server's `--word-bias` list, set once at startup
    /// ([`Driver::set_word_bias`]) and carried on every thinking request's BGEN.
    word_bias: Mutex<Option<String>>,
}

/// E5: the state of the driver's active run, guarded by [`Inner::active_run`].
/// A cancel (STOP in prefill, BSTOP once decoding) is decided under this one
/// lock, so the two can never disagree about the same run.
struct ActiveRun {
    token: Arc<CancelToken>,
    /// The request's BADM is in: the engine admitted the slot and decode
    /// follows (BADM 0 1/2). False while the request is still in prefill: a
    /// cancel then sends STOP, which ends the run with `BADM 0 0` and no
    /// BDONE (the E5 recording's cancel during prefill).
    decoding: bool,
}

/// E4c-2b: one request's cancel state, shared by the HTTP response body and
/// the driver thread. The body cancels it when it drops (the client is
/// gone); the driver checks it before a run starts and right after the run's
/// BGEN is written (activation).
pub struct CancelToken {
    cancelled: AtomicBool,
}

impl CancelToken {
    pub fn new() -> Self {
        CancelToken {
            cancelled: AtomicBool::new(false),
        }
    }

    /// True once cancelled: the body holding this token dropped (the client
    /// is gone), or a cancel raced in before the run was activated.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

/// E5h: how many engine stderr lines stay in memory (the rest are forwarded
/// to the server's stderr as they arrive and are gone).
const STDERR_KEEP: usize = 200;

/// Diagnostic line prefixes the engine interleaves on stdout; the protocol
/// lines never start with one (DIAG_PREFIXES in tools/pair_recordings.py).
fn is_diag(line: &str) -> bool {
    line.trim().is_empty()
        || [
            "INFO ",
            "CONV ",
            "XMAP ",
            "XSLOT ",
            "XGAP ",
            "VIDEO ",
            "TRACE ",
            "CACHE ",
            "ENC ",
            "VRAM ",
            "auto",
        ]
        .iter()
        .any(|p| line.starts_with(p))
}

/// 2026-12-31: the ERR lines that mean the engine itself is broken, not
/// just this request — a broken card answers "ERR prefill indexer: ... the
/// batch ends past the capacity" and every later request answers "ERR
/// zeroing slot 0's state: an illegal memory access was encountered". Such
/// a line ends the engine process too: the server takes its existing path
/// for a dead engine and exits with code 3, which `tools/engine_watch.sh`
/// restarts on. Any other ERR line keeps the server alive, as today.
fn is_fatal_engine_error(line: &str) -> bool {
    line.starts_with("ERR")
        && (line.contains("illegal memory access was encountered")
            || line.contains("unspecified launch failure")
            || line.contains("uncorrectable ECC error"))
}

/// Fires any first-BT waiter still waiting when a chat() ends on any path, so
/// a cancel thread never waits on a request that is no longer running.
struct FiresWaiters<'a>(&'a Mutex<Vec<mpsc::Sender<()>>>);

impl Drop for FiresWaiters<'_> {
    fn drop(&mut self) {
        let waiters = std::mem::take(&mut *self.0.lock().unwrap());
        for tx in waiters {
            let _ = tx.send(());
        }
    }
}

/// E4c-2b, E5: clears the driver's active run when a chat ends on any path,
/// so a cancel can never write a stop line for a run that is no longer
/// active. The run is also deactivated explicitly when its BDONE — or its
/// `BADM 0 0` — is read; this is the guard for the paths that end without
/// one (errors, the sink-false close).
struct DeactivateRun<'a>(&'a Mutex<Option<ActiveRun>>);

impl Drop for DeactivateRun<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.lock() {
            *active = None;
        }
    }
}

impl Driver {
    /// Start the engine process `cmd` (program plus args), wait for its READY
    /// line, and parse what the driver needs from the INFO lines around it:
    /// the context size. The tokenizer loads from DSH_TOKENIZER_DIR.
    pub fn spawn(cmd: &[String]) -> io::Result<Self> {
        let Some((program, args)) = cmd.split_first() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "spawn needs at least the program name",
            ));
        };
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("no engine stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("no engine stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("no engine stderr"))?;

        // The reader thread owns the engine's stdout and forwards whole lines;
        // chat() reads from the channel, so a slow consumer never blocks the
        // engine.
        let (tx, rx) = mpsc::channel::<String>();
        let reader = thread::spawn(move || {
            for line in io::BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // E5h: the stderr drain forwards the engine's lines to the server's
        // stderr as they arrive (the server's log then carries them, in order,
        // without waiting for a request to end) and keeps the last 200 in
        // memory (engine_stderr); it also keeps the engine's error pipe from
        // filling up.
        let stderr_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let slog = Arc::clone(&stderr_log);
        thread::spawn(move || {
            for line in io::BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("engine: {line}");
                if let Ok(mut v) = slog.lock() {
                    v.push(line);
                    if v.len() > STDERR_KEEP {
                        let drop_n = v.len() - STDERR_KEEP;
                        v.drain(0..drop_n);
                    }
                }
            }
        });

        // Startup: the lines up to and including READY, and the context size
        // from the INFO lines (`INFO logit_bias=… context=131072 …`).
        let mut context: Option<u32> = None;
        let mut vocab: Option<usize> = None;
        let mut slices = false;
        let lines = rx;
        loop {
            let line = match lines.recv() {
                Ok(line) => line,
                Err(_) => {
                    let log = stderr_log.lock().map(|v| v.join("\n")).unwrap_or_default();
                    return Err(io::Error::other(format!(
                        "the engine exited before READY: {log}"
                    )));
                }
            };
            if line.starts_with("READY") {
                break;
            }
            slices |= line.starts_with("INFO ") && line.split_whitespace().any(|w| w == "more_grammar=1");
            if context.is_none() {
                context = line
                    .split_whitespace()
                    .filter_map(|w| w.strip_prefix("context="))
                    .next()
                    .and_then(|v| v.parse().ok());
            }
            // The INFO line's `logit_bias=` word carries the engine's vocabulary
            // size (session_engine.cpp's print_info): what --word-bias is checked
            // against.
            if vocab.is_none() {
                vocab = line
                    .split_whitespace()
                    .filter_map(|w| w.strip_prefix("logit_bias="))
                    .next()
                    .and_then(|v| v.parse().ok());
            }
        }
        let context = context.ok_or_else(|| {
            io::Error::other("the engine's INFO lines carry no context= size")
        })?;
        // The vocabulary is optional: the real engine reports it, the fake test
        // engines do not. It is only needed to check --word-bias, which those
        // engines never carry.

        let tok_dir = std::env::var("DSH_TOKENIZER_DIR").map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "DSH_TOKENIZER_DIR is not set: the driver needs the tokenizer directory",
            )
        })?;
        let tok = Tokenizer::load(&tok_dir)
            .map_err(|e| io::Error::other(format!("tokenizer load failed: {e}")))?;

        // The oracle server's flags, with the context size the engine itself
        // reported.
        let mut cfg: WireConfig = ORACLE_SERVER;
        cfg.max_context = context;

        Ok(Driver {
            inner: Arc::new(Inner {
                stdin: Mutex::new(stdin),
                lines: Mutex::new(lines),
                tok,
                cfg,
                first_bt_waiters: Mutex::new(Vec::new()),
                last_engine_line: Mutex::new(None),
                reader: Mutex::new(Some(reader)),
                child: Mutex::new(Some(child)),
                stderr: stderr_log,
                active_run: Mutex::new(None),
                engine_gone: AtomicBool::new(false),
                engine_fatal: AtomicBool::new(false),
                think_stop: AtomicBool::new(false),
                slices,
                vocab,
                word_bias: Mutex::new(None),
            }),
        })
    }

    /// The context size the engine reported at its start (its INFO line,
    /// [`Driver::spawn`]): what `GET /v1/models` carries as
    /// `context_length`.
    pub fn max_context(&self) -> u32 {
        self.inner.cfg.max_context
    }

    /// Close a thought that only repeats itself, for the requests at effort
    /// low or high (off until this is called). Such a reply runs in slices:
    /// each BGEN carries a small max_new, and at every length BDONE the reply
    /// goes on after an empty MORE or, when the thought repeats itself, after
    /// one with the wrap text. Off, the engine gets the bytes it always got.
    /// Returns whether the engine can do it.
    pub fn set_think_stop(&self, on: bool) -> bool {
        self.inner.think_stop.store(on, Ordering::SeqCst);
        self.inner.slices
    }

    /// Sets the server's `--word-bias` list (`id:value,id:value`), checked
    /// against the engine's vocabulary by Basalt's logit_bias rules
    /// ([`engine_wire::check_word_bias`]). On success every later request that
    /// thinks carries `logit_bias=` on its BGEN line; an effort-off request does
    /// not. Returns each pair's id and value as written (for the startup log).
    /// A bad list is the `Err`.
    pub fn set_word_bias(&self, list: &str) -> io::Result<Vec<(u32, String)>> {
        let vocab = self.inner.vocab.ok_or_else(|| {
            io::Error::other("word-bias: the engine reports no vocabulary (no logit_bias= INFO word)")
        })?;
        let pairs = engine_wire::check_word_bias(list, vocab)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("word-bias: {e}")))?;
        if let Ok(mut wb) = self.inner.word_bias.lock() {
            *wb = Some(list.to_string());
        }
        Ok(pairs)
    }

    /// One chat request, start to finish, blocking: PROMPT -> reply -> PMATCH
    /// -> BGEN -> every engine line fed
    /// to ChatStream until BDONE -> BSTOP + PFREE. Returns the SSE body.
    /// A thin wrapper over [`chat_stream`](Self::chat_stream) collecting the
    /// pieces it was handed.
    pub fn chat(&mut self, request: &Value) -> io::Result<Vec<u8>> {
        let mut out: Vec<u8> = Vec::new();
        self.chat_stream(request, &mut |piece| {
            out.extend_from_slice(piece);
            true
        })?;
        Ok(out)
    }

    /// The streaming chat: same protocol as [`chat`](Self::chat), but every
    /// SSE piece is handed to `sink` as ChatStream produces it, instead of
    /// being collected. `sink` returns true to keep going; when it returns
    /// false (the client is gone) the driver closes the run itself: BSTOP,
    /// drain the engine lines to the (cancelled) BDONE — or to an ERR line
    /// the engine answers instead — PFREE, then return.
    /// A BSTOP after a BDONE that already arrived is a no-op on the engine,
    /// and the drain is skipped because that BDONE was already consumed.
    ///
    /// E4c-2b: this is [`chat_stream_token`](Self::chat_stream_token) with a
    /// throwaway token that is never cancelled — the behaviour is unchanged.
    pub fn chat_stream(
        &mut self,
        request: &Value,
        sink: &mut dyn FnMut(&[u8]) -> bool,
    ) -> io::Result<()> {
        self.chat_stream_token(request, Arc::new(CancelToken::new()), sink)
            .map(|_| ())
    }

    /// The streaming chat tied to a cancel token (E4c-2b, E5): same protocol
    /// as [`chat`](Self::chat), plus the run's life is tied to `token`:
    ///
    /// - a token already cancelled skips the job: nothing is written to the
    ///   engine (a stop line before its BGEN would be ignored — the slot is
    ///   rebuilt fresh at admission, notes-e4c2b.md STEP 1(b));
    /// - right after the BGEN is written the run is activated under the run
    ///   lock, still in prefill; a token cancelled before activation gets
    ///   its STOP there;
    /// - the run's BADM flips it to decoding under the same lock: a cancel
    ///   then sends BSTOP instead (the E5 recording's two cancel shapes);
    /// - the run is deactivated when its BDONE — or its `BADM 0 0`, the end
    ///   of a run the engine cancelled with STOP — is read, and by the guard
    ///   on every path that ends without one, so
    ///   [`cancel_run`](Self::cancel_run) can never write a stop line for
    ///   another request's run;
    /// - when a BDONE says stop and the reply is still inside the thinking
    ///   with nothing held back, and the token is not cancelled and the
    ///   max_new left is at least 2, the thinking is closed once per request
    ///   (service.py:297-300): MORE appends the run's tokens and the closing
    ///   `</think>` to the held prompt, a BGEN with the max_new left goes on,
    ///   and the last BDONE's figures are the sums of both passes;
    /// - with [`set_think_stop`](Self::set_think_stop) on, a reply at effort
    ///   low or high runs in slices until it leaves the thinking, and a
    ///   thought that repeats itself is closed at the end of one.
    ///
    /// Returns true when the run happened, false when the job was skipped.
    pub fn chat_stream_token(
        &mut self,
        request: &Value,
        token: Arc<CancelToken>,
        sink: &mut dyn FnMut(&[u8]) -> bool,
    ) -> io::Result<bool> {
        // A cancelled token skips the job: nothing reaches the engine.
        if token.is_cancelled() {
            return Ok(false);
        }

        let model = request
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the request carries no model",
                )
            })?;

        // Any first-BT waiter still waiting when this chat ends on any path
        // gets fired, so a cancel thread never waits on a dead request.
        let _guard = FiresWaiters(&self.inner.first_bt_waiters);
        // The active run is cleared when this chat ends on any path, so a
        // cancel never writes a stop line for a run that is no longer active.
        let _deactivate = DeactivateRun(&self.inner.active_run);

        // 0. IMAGE (E6d): before the PROMPT, the bytes of each image the
        //    request carries, one at a time; every one is answered with
        //    `IMAGE <key> <n_rows>`. An `IMAGE ERR <why>` line ends the
        //    request with that text: nothing is held yet, so there is nothing
        //    to free. The keys go to the PROMPT line in the render order.
        let mut image_keys: Vec<String> = Vec::new();
        for bytes in images(request).map_err(io::Error::other)? {
            let mut cmd = format!("IMAGE {}\n", bytes.len()).into_bytes();
            cmd.extend_from_slice(&bytes);
            self.write(&cmd)?;
            image_keys.push(self.read_image_reply()?);
        }

        // 1. PROMPT: the command line plus the request body; the reply names
        //    the slot and the prompt length.
        self.write(&prompt_cmd(request, &self.inner.cfg, &image_keys))?;
        let (handle, ntok) = self.read_prompt_reply()?;

        // 1b. 2026-12-31: the prompt's token count is known — before the run
        // goes to the engine, a prompt that leaves no room for at least one
        // output token ends the request with the window error and releases
        // what the prompt holds. dsh-agent's `is_length_rejection` recognizes
        // the text, compacts and retries once.
        let context = i64::from(self.inner.cfg.max_context);
        if ntok as i64 >= context {
            let _ = self.write(format!("PFREE {handle}\n").as_bytes());
            return Err(io::Error::other(format!(
                "request exceeds the context window: prompt ({ntok} tokens), context ({context})"
            )));
        }

        // 2. PMATCH — the driver asks once: the answer only says whether the
        //    slot holds this prompt already (the reused count the SSE carries
        //    comes from the RESUME/REUSED lines) — then BGEN.
        //    E5h: an ERR line here ends the request: the slot is held, so it
        //    is freed; the run is not active yet, nothing to deactivate.
        if let Err(e) = self.pmatch(handle) {
            let _ = self.write(format!("PFREE {handle}\n").as_bytes());
            return Err(e);
        }
        // The wire command carries no line terminator; the driver frames it
        // (the engine reads stdin line by line and would block without one).
        // The server's --word-bias rides on a thinking request's BGEN as the
        // logit_bias key (engine_wire::bias_key); the config copy carries it,
        // the engine's own cfg stays as it is.
        let mut bgen_cfg = self.inner.cfg.clone();
        {
            let wb = self.inner.word_bias.lock().unwrap();
            if let Some(bias) = wb.as_ref() {
                bgen_cfg.word_bias = Some(bias.clone());
            }
        }
        let mut bgen = bgen_cmd(request, &bgen_cfg, handle);
        bgen.push(b'\n');
        // The max_new the BGEN carries ("BGEN 0 <max><keys> #<handle>", every
        // key starting with a space, so the third word is the max alone): the
        // budget-clipping check counts against it.
        let bgen_max: i64 = String::from_utf8_lossy(&bgen)
            .split_whitespace()
            .nth(2)
            .and_then(|w| w.parse().ok())
            .unwrap_or(0);
        // 2026-12-31: prompt + max new tokens over the context — lower the
        // max new tokens to what fits. The BGEN's own ceiling is the n=0 one
        // (the context minus the engine's slack); the prompt-dependent clamp
        // is this — a request whose prompt leaves less room than its max_new.
        let bgen = if ntok as i64 + bgen_max > context {
            bgen_with_max(&bgen, context - ntok as i64)
        } else {
            bgen
        };
        // The request's own max_new, before the thinking budget narrows it:
        // the budget-wrap case checks the BGEN's max against it, and a reply
        // that ends inside the thinking keeps its room against it.
        let req_max = request_max_tokens(request, &self.inner.cfg);
        // The watch over the thought, for a reply that runs in slices. A seed
        // rules it out: every run draws from the seed's start again.
        let seeded = bgen.windows(6).any(|w| w == b" seed=");
        let mut watch = early_close_effort(request, &self.inner.cfg)
            .filter(|_| self.inner.slices && self.inner.think_stop.load(Ordering::SeqCst) && !seeded)
            .map(|effort| (effort, Repeats::default()));
        // The max_new of the run in flight, and the tokens the runs before it
        // made.
        let mut run_max = bgen_max;
        if watch.is_some() && FIRST_SLICE < bgen_max {
            run_max = FIRST_SLICE;
            self.write(&bgen_with_max(&bgen, run_max))?;
        } else {
            self.write(&bgen)?;
        }
        let mut made: i64 = 0;

        // 2b. Activate the run under the run lock, right after the BGEN is
        //     written: from here on a cancel of this token writes its stop
        //     line at once (cancel_run). The run is in prefill (its BADM is
        //     not in yet), so the stop line is STOP. A token cancelled before
        //     this point gets its STOP here — the cancel raced with the
        //     activation. Lock order: active_run -> stdin (the same order
        //     cancel_run uses).
        {
            let mut active = self.inner.active_run.lock().unwrap();
            *active = Some(ActiveRun {
                token: Arc::clone(&token),
                decoding: false,
            });
            if token.is_cancelled() {
                self.write(b"STOP\n")?;
            }
        }

        // 3. Feed every engine line to ChatStream until BDONE closes the
        //    block. Diagnostics are filtered; the PROMPT reply already served
        //    its purpose, so it is not fed again.
        let mut stream = ChatStream::with_tokenizer(&self.inner.tok, request, ntok, model);
        if watch.is_some() {
            stream.keep_reasoning();
        }
        let mut first_bt = false;
        // The run in flight has all the room the request has left (the
        // thinking was closed, by the model's end, the budget or the watch, or
        // the reply was past it at the end of a slice): it is the last one, and
        // a second closing closes the reply as any stop does.
        let mut last_run = false;
        loop {
            let line = self.read_protocol_line()?;
            // E5h: an ERR line ends the request where it lands: deactivate the
            // run, free the slot and return the error with the line's text.
            // The line is never fed to ChatStream.
            if line.starts_with("ERR") {
                if let Ok(mut active) = self.inner.active_run.lock() {
                    *active = None;
                }
                let _ = self.write(format!("PFREE {handle}\n").as_bytes());
                // 2026-12-31: an ERR line that names a broken card ends the
                // engine too — the error reaches the client first, then the
                // server takes its dead-engine path.
                if is_fatal_engine_error(&line) {
                    self.kill_engine();
                }
                return Err(io::Error::other(line));
            }
            if let Ok(mut last) = self.inner.last_engine_line.lock() {
                *last = Some(line.clone());
            }
            // The thinking closes once per request, by three rules: the model
            // ended inside it (service.py:297-300, the ended_thinking check:
            // a stop BDONE with the reply inside the reasoning and nothing
            // held back), or the thinking budget clipped the run (a length
            // BDONE when the BGEN's max_new was the budget, under the
            // request's own max_new — Basalt's wrap case), or the thought
            // repeats itself at the end of a slice. All send MORE with the
            // text and a BGEN with the room left, and the reply goes on. A
            // slice that ends any other way sends MORE with no text, as often
            // as it takes. The BDONE line that triggered it is not fed yet:
            // another pass follows, and the last BDONE closes the block.
            if line.starts_with("BDONE ") && !last_run {
                // The whole line: BDONE <slot> <n> <finish> ... — n is the
                // tokens the pass made.
                let words: Vec<&str> = line.split_whitespace().collect();
                let tokens_made: i64 = words
                    .get(2)
                    .and_then(|w| w.parse().ok())
                    .unwrap_or(0);
                let finish = words.get(3).copied().unwrap_or("");
                made += tokens_made;
                let left = req_max - made;
                // The end of a slice, and not of the thinking budget or (a run
                // shorter than its max) of the context.
                let slice_end = finish == "length" && made < bgen_max && tokens_made == run_max;
                if let Some((_, repeats)) = watch.as_mut() {
                    repeats.push(&stream.take_reasoning());
                }
                // The text, the max_new and whether the next run is the last
                // one, when this BDONE opens a continuation.
                let cont: Option<(&str, i64, bool)> = if token.is_cancelled() {
                    None
                } else if finish == "stop" && stream.bdone_stops_inside_thinking(&line) && left >= 2 {
                    eprintln!("engine-server: the model ended while thinking, closing it for an answer");
                    Some(("</think>", left, true))
                } else if slice_end {
                    let repeated = watch.as_ref().and_then(|(effort, repeats)| Some((effort, repeats.found()?)));
                    match repeated {
                        Some((effort, shares)) if stream.in_reasoning_holding_nothing() => {
                            let shares: Vec<String> = shares.iter().map(|s| format!("{:.0}%", s * 100.0)).collect();
                            eprintln!(
                                "engine-server: think-stop closed a thought: {made} tokens written, it repeats itself \
                                 (new in the last windows: {}), effort {effort}",
                                shares.join(", ")
                            );
                            Some((THINKING_WRAP_TEXT, left, true))
                        }
                        _ if stream.in_reasoning() => Some(("", SLICE.min(bgen_max - made), false)),
                        // Past the thinking there is nothing to watch.
                        _ => Some(("", left, true)),
                    }
                } else if finish == "length" && bgen_max < req_max {
                    // The budget clipped the run: the reply goes on with the
                    // request's own room. Inside the reasoning with nothing
                    // held back the wrap text closes the thinking; any other
                    // reply just goes on (empty text). Serve's MORE keeps
                    // every token of a length run: there is no end token.
                    if stream.in_reasoning_holding_nothing() {
                        eprintln!("engine-server: thinking budget reached, wrapping up");
                        Some((THINKING_WRAP_TEXT, left, true))
                    } else {
                        Some(("", left, true))
                    }
                } else {
                    None
                };
                if let Some((text, next_max, last)) = cont {
                    // MORE <handle> <len> followed by the text as the body.
                    self.write(format!("MORE {handle} {}\n", text.len()).as_bytes())?;
                    self.write(text.as_bytes())?;
                    match self.read_more_reply(handle)? {
                        Some(ids) => {
                            // The ids feed the stream as reply tokens and this
                            // pass's figures join the sums the last BDONE
                            // makes.
                            let evs = stream.continue_after_thinking_end(&line, &ids);
                            // The next pass: the same keys, its own max_new.
                            self.write(&bgen_with_max(&bgen, next_max))?;
                            run_max = next_max;
                            last_run = last;
                            // Activate the next pass under the run lock —
                            // the first pass's cancel shapes, again (2b): a
                            // token cancelled before the activation gets its
                            // STOP here.
                            {
                                let mut active = self.inner.active_run.lock().unwrap();
                                *active = Some(ActiveRun {
                                    token: Arc::clone(&token),
                                    decoding: false,
                                });
                                if token.is_cancelled() {
                                    self.write(b"STOP\n")?;
                                }
                            }
                            // The added ids' events (none for the closing
                            // </think>) go to the client as any event does.
                            if !evs.is_empty() && !sink(&evs) {
                                // The client is gone between the passes:
                                // close the run as the loop does. The next
                                // pass runs, so the drain has its BDONE (an
                                // ERR line ends it too, as anywhere).
                                self.write(b"BSTOP 0\n")?;
                                loop {
                                    let line = self.read_protocol_line()?;
                                    if let Ok(mut last) = self.inner.last_engine_line.lock() {
                                        *last = Some(line.clone());
                                    }
                                    if line.starts_with("BDONE ") || line.starts_with("ERR") {
                                        break;
                                    }
                                }
                                self.write(format!("PFREE {handle}\n").as_bytes())?;
                                if let Ok(mut active) = self.inner.active_run.lock() {
                                    *active = None;
                                }
                                return Ok(true);
                            }
                            continue;
                        }
                        None => {
                            // MORE answered ERR: end the reply as today —
                            // the BDONE line is fed below and the block
                            // closes as any stop closes it.
                        }
                    }
                }
            }
            let ev = stream.line(&line);
            if line.starts_with("BT ") && !first_bt {
                first_bt = true;
                let waiters = std::mem::take(&mut *self.inner.first_bt_waiters.lock().unwrap());
                for tx in waiters {
                    let _ = tx.send(());
                }
            }
            // E5: the request's BADM. Code 0 ends a run the engine cancelled
            // with STOP — no BDONE comes for it: deactivate under the run
            // lock and PFREE (the recording sends nothing else for the run
            // until "BADM 0 0", and the next request only after it). Code 1
            // or 2 admits the slot — decode follows — and from then on a
            // cancel sends BSTOP, not STOP. The flip happens under the same
            // lock that protects active_run, so cancel_run and this line can
            // never disagree about the run's shape.
            if let Some(code) = badm_code(&line) {
                if code == 0 {
                    if let Ok(mut active) = self.inner.active_run.lock() {
                        *active = None;
                    }
                    self.write(format!("PFREE {handle}\n").as_bytes())?;
                    return Ok(true);
                }
                if let Ok(mut active) = self.inner.active_run.lock() {
                    if let Some(ar) = active.as_mut() {
                        if Arc::ptr_eq(&ar.token, &token) {
                            ar.decoding = true;
                        }
                    }
                }
            }
            let is_bdone = line.starts_with("BDONE ");
            if !ev.is_empty() && !sink(&ev) {
                // The client is gone: close the run. The sink only fires on
                // BT/BP/BDONE events, every one of them after the request's
                // BADM — the run is decoding — so the cancel line is BSTOP:
                // the engine answers a running generation with a cancelled
                // BDONE. Then drain to the BDONE — unless the line that
                // killed the sink was the BDONE itself, already consumed.
                self.write(b"BSTOP 0\n")?;
                if !is_bdone {
                    // The drain ends on the cancelled BDONE — or on an ERR
                    // line: the engine can answer the BSTOP (or the run it
                    // ends) with an error instead of the BDONE, and waiting
                    // for a BDONE that never comes would block every later
                    // request.
                    loop {
                        let line = self.read_protocol_line()?;
                        if let Ok(mut last) = self.inner.last_engine_line.lock() {
                            *last = Some(line.clone());
                        }
                        if line.starts_with("BDONE ") || line.starts_with("ERR") {
                            break;
                        }
                    }
                }
                self.write(format!("PFREE {handle}\n").as_bytes())?;
                return Ok(true);
            }
            if line.starts_with("BDONE ") {
                // Deactivate under the run lock: this run is over; a cancel
                // can no longer write a stop line for it (the guard covers
                // the paths that end without a BDONE).
                if let Ok(mut active) = self.inner.active_run.lock() {
                    *active = None;
                }
                break;
            }
        }

        // 4. Close the slot as Basalt does in the recording: BSTOP, then
        //    PFREE. The engine answers neither.
        self.write(b"BSTOP 0\n")?;
        self.write(format!("PFREE {handle}\n").as_bytes())?;
        Ok(true)
    }

    /// Send BSTOP for the running slot: the engine closes the run with a
    /// cancelled BDONE, and the chat() blocked on it returns the cut SSE. A
    /// no-op when no run is in flight. Only meaningful while the run is
    /// decoding (after its BADM): a BSTOP during prefill is ignored by the
    /// engine — use [`cancel_run`](Self::cancel_run), which sends STOP there.
    pub fn cancel(&self) -> io::Result<()> {
        self.write(b"BSTOP 0\n")
    }

    /// E4c-2b, E5: cancel the run a token owns, at once. Called when the
    /// response body drops (the client is gone): the token is marked
    /// cancelled and, if its run is the driver's active one, the stop line is
    /// written right away — no waiting for the next SSE piece. The shape is
    /// decided under the one lock that protects the active run: STOP while
    /// the request is still in prefill (the engine ends the run with
    /// `BADM 0 0` and no BDONE), BSTOP once its BADM is in (the engine
    /// answers with a cancelled BDONE) — the E5 recording's two cancel
    /// shapes. The line is never written for a run that is not this token's
    /// (a stop line before its BGEN would be ignored by the engine; the job
    /// is skipped instead). Returns true when a stop line was written here.
    pub fn cancel_run(&self, token: &Arc<CancelToken>) -> bool {
        token.cancelled.store(true, Ordering::SeqCst);
        // Lock order: active_run -> stdin, the same order the activation
        // block in chat_stream_token uses. The shape decision (STOP or
        // BSTOP) is made under this lock, so it can never race the BADM
        // handler that flips the run to decoding.
        let active = self.inner.active_run.lock().unwrap();
        if let Some(ar) = active.as_ref() {
            if Arc::ptr_eq(&ar.token, token) {
                // The engine answers the stop line: BSTOP with a cancelled
                // BDONE, STOP with "BADM 0 0" — which the driver reads and
                // closes the run with (PFREE). A failed write means the
                // engine is gone; the driver sees it on its next read or
                // write.
                let cmd: &[u8] = if ar.decoding { b"BSTOP 0\n" } else { b"STOP\n" };
                if let Ok(mut stdin) = self.inner.stdin.lock() {
                    let _ = stdin.write_all(cmd);
                    let _ = stdin.flush();
                }
                return true;
            }
        }
        false
    }

    /// E4c-2b: true once the engine closed its stdout (or a write to its
    /// stdin failed): the server exits non-zero once the bodies in flight
    /// have ended (the engine's stderr lines were forwarded as they arrived).
    pub fn engine_gone(&self) -> bool {
        self.inner.engine_gone.load(Ordering::SeqCst)
    }

    /// 2026-12-31: true once an engine ERR line named a broken card
    /// ([`is_fatal_engine_error`]): the engine process is stopped and the
    /// server takes its dead-engine path — the error reached the client
    /// first, then the server exits with code 3.
    pub fn engine_fatal(&self) -> bool {
        self.inner.engine_fatal.load(Ordering::SeqCst)
    }

    /// 2026-12-31: stop the engine process on a fatal ERR line ([`is_fatal_engine_error`]):
    /// flag it, record the death so the server takes its dead-engine path,
    /// and kill the child. The reader thread ends on the stdout the process
    /// closes; [`Inner::drop`]'s QUIT then has no child left to wait on.
    fn kill_engine(&self) {
        self.inner.engine_fatal.store(true, Ordering::SeqCst);
        self.inner.engine_gone.store(true, Ordering::SeqCst);
        if let Ok(Some(mut child)) = self.inner.child.lock().map(|mut c| c.take()) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// The engine's last stderr lines (at most `n`), for the death report.
    /// Every line was forwarded to the server's stderr as it arrived; at most
    /// the last 200 are kept.
    pub fn engine_stderr_tail(&self, n: usize) -> Vec<String> {
        let v = self
            .inner
            .stderr
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default();
        let start = v.len().saturating_sub(n);
        v[start..].to_vec()
    }

    /// A receiver fired when chat() feeds the first BT line of the running
    /// request (and when a chat ends without one), so callers act on the
    /// event, never on a wait.
    pub fn on_first_bt(&self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        self.inner.first_bt_waiters.lock().unwrap().push(tx);
        rx
    }

    /// The last engine line fed to ChatStream (the cancel test reads it to see
    /// the cancelled BDONE itself).
    pub fn last_engine_line(&self) -> Option<String> {
        self.inner.last_engine_line.lock().unwrap().clone()
    }

    /// The engine's stderr lines kept in memory: the last 200 (every line was
    /// forwarded to the server's stderr as it arrived; they race with chat()
    /// returning, so no test asserts on their exact arrival).
    pub fn engine_stderr(&self) -> Vec<String> {
        self.inner
            .stderr
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default()
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let mut stdin = self.inner.stdin.lock().unwrap();
        stdin
            .write_all(bytes)
            .and_then(|()| stdin.flush())
            .inspect_err(|_| {
                // A write failure means the engine is gone (its stdin is
                // broken); record it so the server can exit once the bodies
                // in flight have ended.
                self.inner.engine_gone.store(true, Ordering::SeqCst);
            })
    }

    /// One non-diagnostic engine line, blocking.
    fn read_protocol_line(&self) -> io::Result<String> {
        loop {
            let line = {
                let rx = self.inner.lines.lock().unwrap();
                rx.recv().map_err(|_| {
                    // The engine closed its stdout: record it (the server
                    // exits non-zero once the bodies in flight have ended),
                    // then error.
                    self.inner.engine_gone.store(true, Ordering::SeqCst);
                    io::Error::other("the engine closed its stdout")
                })?
            };
            if is_diag(&line) {
                continue;
            }
            return Ok(line);
        }
    }

    /// The PROMPT reply: `PROMPT <handle> <ntok>`. The engine answers a body
    /// it cannot parse with `PROMPT ERR …`.
    fn read_prompt_reply(&self) -> io::Result<(i64, usize)> {
        loop {
            let line = self.read_protocol_line()?;
            // E5h: an ERR line ends the request where it lands. No slot
            // exists yet in this phase, so there is nothing to free.
            if line.starts_with("ERR") {
                // 2026-12-31: an ERR line that names a broken card ends the
                // engine too.
                if is_fatal_engine_error(&line) {
                    self.kill_engine();
                }
                return Err(io::Error::other(line));
            }
            if let Some(rest) = line.strip_prefix("PROMPT ERR ") {
                return Err(io::Error::other(format!(
                    "the engine rejected the prompt body: {rest}"
                )));
            }
            if let Some(rest) = line.strip_prefix("PROMPT ") {
                let mut parts = rest.split_whitespace();
                let handle: i64 = parts
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| {
                        io::Error::other(format!("malformed PROMPT reply: {line}"))
                    })?;
                let ntok: usize = parts
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| {
                        io::Error::other(format!("malformed PROMPT reply: {line}"))
                    })?;
                return Ok((handle, ntok));
            }
        }
    }

    /// The IMAGE reply: `IMAGE <key> <n_rows>`. The engine answers an image
    /// it cannot hold with `IMAGE ERR <text>`, which ends the request.
    fn read_image_reply(&self) -> io::Result<String> {
        loop {
            let line = self.read_protocol_line()?;
            // An ERR line ends the request where it lands; nothing is held
            // yet in this phase, so there is nothing to free.
            if line.starts_with("ERR") {
                // 2026-12-31: an ERR line that names a broken card ends the
                // engine too.
                if is_fatal_engine_error(&line) {
                    self.kill_engine();
                }
                return Err(io::Error::other(line));
            }
            if line.starts_with("IMAGE ERR") {
                return Err(io::Error::other(line));
            }
            if let Some(rest) = line.strip_prefix("IMAGE ") {
                let mut parts = rest.split_whitespace();
                let key = parts.next().unwrap_or("");
                let n_rows = parts.next().and_then(|v| v.parse::<usize>().ok());
                if key.is_empty() || n_rows.is_none() || parts.next().is_some() {
                    return Err(io::Error::other(format!("malformed IMAGE reply: {line}")));
                }
                return Ok(key.to_string());
            }
        }
    }

    /// PMATCH for the slot, reading the reply `PMATCH <handle> <lo>:<hi>`.
    /// The driver asks once. The answer only says whether the slot holds this
    /// prompt already; the reused count the SSE carries comes from the
    /// RESUME/REUSED lines, never from here. (The E5 recording's second PMATCH
    /// — Basalt re-asking when the slot epoch changed, E4c-3 B6 — served the
    /// request that was still running, not this one.)
    fn pmatch(&self, handle: i64) -> io::Result<()> {
        let cmd = format!("PMATCH {handle}\n").into_bytes();
        self.write(&cmd)?;
        self.read_pmatch_reply(handle)?;
        Ok(())
    }

    fn read_pmatch_reply(&self, handle: i64) -> io::Result<String> {
        let prefix = format!("PMATCH {handle} ");
        loop {
            let line = self.read_protocol_line()?;
            // E5h: an ERR line ends the request where it lands (the caller
            // frees the slot and returns the error with the line's text).
            if line.starts_with("ERR") {
                // 2026-12-31: an ERR line that names a broken card ends the
                // engine too.
                if is_fatal_engine_error(&line) {
                    self.kill_engine();
                }
                return Err(io::Error::other(line));
            }
            if let Some(rest) = line.strip_prefix(prefix.as_str()) {
                return Ok(rest.split_whitespace().next().unwrap_or("").to_string());
            }
        }
    }

    /// The engine's answer to the MORE line: `MORE <handle> <n> <id> <id>...`
    /// — the new prompt length and the ids of the added text — or the ERR
    /// line that ends the reply as today (None). Any other line is a protocol
    /// error. The lines are recorded as the loop records them.
    fn read_more_reply(&self, handle: i64) -> io::Result<Option<Vec<u32>>> {
        // The engine answers a MORE at once: one line, MORE or ERR.
        let line = self.read_protocol_line()?;
        if let Ok(mut last) = self.inner.last_engine_line.lock() {
            *last = Some(line.clone());
        }
        if line.starts_with("MORE ") {
            let words: Vec<&str> = line.split_whitespace().skip(1).collect();
            // MORE <handle> <n> <id> <id>...
            let got: i64 = words
                .first()
                .and_then(|w| w.parse().ok())
                .ok_or_else(|| {
                    io::Error::other(format!("the MORE reply {line:?} carries no handle"))
                })?;
            if got != handle {
                return Err(io::Error::other(format!(
                    "the MORE reply {line:?} names handle {got}, asked for {handle}"
                )));
            }
            let mut ids = Vec::new();
            for word in words.iter().skip(2) {
                let id: u32 = word.parse().map_err(|e| {
                    io::Error::other(format!("the MORE reply {line:?}: {e}"))
                })?;
                ids.push(id);
            }
            return Ok(Some(ids));
        }
        if line.starts_with("ERR") {
            // The engine refused: the caller ends the reply as today —
            // unless the line names a broken card (2026-12-31), which ends
            // the engine too.
            if is_fatal_engine_error(&line) {
                self.kill_engine();
                return Err(io::Error::other(line));
            }
            return Ok(None);
        }
        Err(io::Error::other(format!(
            "the engine answered the MORE with {line:?}"
        )))
    }
}

/// The code of a `BADM <slot> <code>` line — the engine's answer when the
/// request's prompt read ends (request_finish.cpp: the code is 0 when the run
/// was cancelled, else 1 or 2). 0 ends a cancelled run: no BDONE comes for
/// it. 1 or 2 admit the slot: decode follows.
fn badm_code(line: &str) -> Option<u32> {
    let rest = line.strip_prefix("BADM ")?;
    let code = rest.split_whitespace().nth(1)?;
    code.parse().ok()
}

/// The BGEN line of another pass: the same keys with its own max_new. The first line is "BGEN 0 <max><keys> #<handle>"
/// and every key starts with a space, so the keys and the handle follow the
/// max word verbatim (the trailing newline included).
fn bgen_with_max(bgen: &[u8], max: i64) -> Vec<u8> {
    let line = String::from_utf8_lossy(bgen);
    // "BGEN 0 <max> <keys...> #<handle>": drop "BGEN" and "0", then the old
    // max word — the space that follows the max stays with the keys, so the
    // line reads "BGEN 0 <max><keys...>" exactly as bgen_cmd writes it.
    let mut rest: &str = &line;
    for _ in 0..2 {
        rest = match rest.split_once(' ') {
            Some((_, r)) => r,
            None => return line.into_owned().into_bytes(),
        };
    }
    let tail = match rest.find(' ') {
        Some(i) => &rest[i..],
        None => "",
    };
    format!("BGEN 0 {max}{tail}").into_bytes()
}

impl Drop for Inner {
    fn drop(&mut self) {
        // QUIT, then wait for the process; the reader thread ends on the EOF
        // QUIT produces.
        if let Ok(mut stdin) = self.stdin.lock() {
            let _ = stdin.write_all(b"QUIT\n");
            let _ = stdin.flush();
        }
        if let Ok(Some(reader)) = self.reader.lock().map(|mut r| r.take()) {
            let _ = reader.join();
        }
        if let Ok(Some(mut child)) = self.child.lock().map(|mut c| c.take()) {
            let _ = child.wait();
        }
    }
}
