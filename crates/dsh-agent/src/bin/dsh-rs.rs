//! `dsh-rs`: the headless agent and the NDJSON server (piece 8).
//!
//! `exec` (step 8): runs the agent loop against a live model — one turn,
//! dsh's three user messages (task, runtime context, time line), Basalt
//! through `dsh_llm::client`, the real `LocalTools` — prints one line per
//! step to stderr and only the final text to stdout. Exit code 0 only when
//! the loop ends with `Stop::Finished`. The run is also logged as a dsh
//! session (step 11): one `session.v4.jsonl` line per event under the
//! session root.
//!
//! `serve` (step 13): runs the SDK server — the NDJSON JSON-RPC 2.0 wire
//! `dsh --profile sdk` speaks — on stdio. Text prompts run the same loop,
//! one turn per prompt per session, with the session log streamed to the
//! client as `session.event` notifications and deferred escalations put to
//! the client as `approval/request`. See [`dsh_agent::serve`] for the
//! subset and the divergences from dsh.
//!
//! The model wrappers, the opening conversation and the clock live in
//! [`dsh_agent::live`], shared by both commands; neither copies the other.

use std::cell::RefCell;
use std::io::{BufRead, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use dsh_agent::agent_loop::{self, SessionLog, Stop, Tools};
use dsh_agent::compaction::{
    Compactor, CONTEXT_WINDOW, DEFAULT_COMPACT_AT, UserLedger, effective_compact_at,
};
use dsh_agent::jobs::JobRegistry;
use dsh_agent::local_tools::LocalTools;
use dsh_agent::notebook::Notebook;
use dsh_agent::live::{
    self, LiveModel, LiveSummarizer, TimedTools, DEFAULT_BASE_URL, DEFAULT_MAX_STEPS,
    MAX_COMPLETION_TOKENS, SERVE_DEFAULT_MAX_STEPS,
};
use dsh_agent::serve::{self, EngineListing, OutWriter, ServeConfig};
use dsh_agent::session_log::{self, SessionWriter};
use dsh_agent::todo::{deployed_reminder_config, TodoState};
use dsh_agent::todo_tools::TodoTools;
use dsh_agent::RequestHead;

fn main() {
    if let Err(e) = run() {
        eprintln!("dsh-rs: {e}");
        std::process::exit(1);
    }
}

#[derive(Clone, Copy)]
enum Command {
    Exec,
    Serve,
}

struct Args {
    command: Command,
    cwd: PathBuf,
    effort: String,
    max_steps: u32,
    base_url: String,
    sessions_dir: Option<PathBuf>,
    /// The compaction trigger (piece 9): `--compact-at TOKENS`.
    compact_at: u64,
    /// Whether `--compact-at` was given: the engine's listed context moves
    /// the trigger only when it was not (2026-12-29).
    compact_at_given: bool,
    /// Piece 9b: write the session's user-typed messages into every
    /// checkpoint verbatim. On by default; `--no-keep-user-messages` turns
    /// it off for measurement.
    keep_user_messages: bool,
    /// The session notebook (2026-12-24): after a compaction the model gets
    /// its own map of the session. On by default; `--no-notebook` turns it
    /// off, and the prune forgets by age and size as it did before.
    notebook: bool,
    /// `--keep-thinking`: a prune never shortens an old thought.
    keep_thinking: bool,
    /// The fold of applied edits (2026-12-26): old edit and write calls
    /// that already applied leave the context, call and result together,
    /// and one short note takes their place. On by default — the live
    /// trial passed; `--no-fold-edits` turns it off. `--fold-edits` is
    /// still accepted and changes nothing.
    fold_edits: bool,
    /// `--model NAME` (2026-12-29, exec only): the model name the request
    /// carries and the session log records. Without it the run keeps
    /// [`live::MODEL`], so the request bytes and the log stay as they were.
    model: Option<String>,
    /// `--protect DIR` (serve only, the two-agent run): the folder the
    /// escalated calls may not point into — the original repo. Without it
    /// nothing changes.
    protect: Option<PathBuf>,
    task: String,
}

/// The model name the run asks for and logs: `--model NAME` when given, else
/// the engine's own listing when the start lookup found one, else
/// [`live::MODEL`], so a run without the flag and without an answer keeps the
/// bytes it had.
fn model_name<'a>(model: Option<&'a str>, listed: Option<&'a str>) -> &'a str {
    model.or(listed).unwrap_or(live::MODEL)
}

/// The lookup's patience: a connect and a read of 2 s each. When the engine
/// does not answer within it, everything stays as today.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

/// `GET {base_url}/models` once over a plain socket — the same raw HTTP the
/// model calls use, so no new dependency — with the API key from the same
/// file they read. Every failure is `None`: the lookup never fails a run, and
/// the library and its tests never make this request.
fn lookup_engine(base_url: &str) -> Option<EngineListing> {
    let rest = base_url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    let path = format!("{}/models", path.trim_end_matches('/'));
    let api_key = std::fs::read_to_string(
        std::path::PathBuf::from(std::env::var_os("HOME")?).join(".config/llama/api_key"),
    )
        .ok()?
        .trim()
        .to_string();
    let mut stream = TcpStream::connect_timeout(
        &authority.to_socket_addrs().ok()?.next()?,
        LOOKUP_TIMEOUT,
    )
    .ok()?;
    stream.set_read_timeout(Some(LOOKUP_TIMEOUT)).ok()?;
    let request = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {authority}\r\n\
         Authorization: Bearer {api_key}\r\n\
         Accept: application/json\r\n\
         Connection: close\r\n\
         \r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut reader = std::io::BufReader::new(stream);
    let mut status = String::new();
    if reader.read_line(&mut status).ok()? == 0 {
        return None;
    }
    if status.split_whitespace().nth(1) != Some("200") {
        return None;
    }
    let mut length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().ok();
            }
        }
    }
    let mut body = Vec::new();
    match length {
        Some(n) => {
            if reader.take(n).read_to_end(&mut body).is_err() {
                return None;
            }
        }
        None => {
            if reader.read_to_end(&mut body).is_err() {
                return None;
            }
        }
    }
    let value: serde_json::Value = serde_json::from_slice(&body).ok()?;
    let list = value
        .get("data")
        .and_then(|d| d.as_array())
        .or_else(|| value.get("models").and_then(|m| m.as_array()))?;
    let first = list.first()?;
    let model = first.get("id")?.as_str()?.to_string();
    let context = first
        .get("context_length")
        .and_then(serde_json::Value::as_u64)
        .or_else(|| {
            first
                .get("meta")
                .and_then(|m| m.get("n_ctx"))
                .and_then(serde_json::Value::as_u64)
        });
    Some(EngineListing { model, context })
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    match args.command {
        Command::Exec => run_exec(&args),
        Command::Serve => run_serve(&args),
    }
}

/// Where the library is (piece B3): `$DSH_RS_LIBRARY` when it names a
/// folder with `src/cli.py`, else `$HOME/biblioteca` under the same test.
/// An empty `$DSH_RS_LIBRARY` turns the library off. Only the binary reads
/// the environment for this — `Conversation::new` and the tests never look
/// at `$HOME` themselves — and the folder is passed down as it is: its
/// `src/cli.py` reaches the developer message, and its `src/refresh.py` is
/// refreshed in the background by `serve`.
fn library_folder() -> Option<PathBuf> {
    let folder = match std::env::var_os("DSH_RS_LIBRARY") {
        None => {
            let home = std::env::var_os("HOME")?;
            PathBuf::from(home).join("biblioteca")
        },
        Some(value) => {
            if value.is_empty() {
                return None;
            }
            PathBuf::from(value)
        }
    };
    if !folder.join("src").join("cli.py").is_file() {
        return None;
    }
    // The text carries an absolute path: resolve the folder once, and keep
    // the given path when it cannot be resolved.
    Some(folder.canonicalize().unwrap_or(folder))
}

/// `dsh-rs serve`: the server until stdin closes. One [`LiveModel`] per
/// prompt, built by the factory the config carries; the interrupt flag the
/// reader sets on stdin close stops the running turn at its next boundary.
fn run_serve(args: &Args) -> Result<(), String> {
    // The engine's own name and context (2026-12-29): ask /v1/models once at
    // the start. The name the engine lists wins over the one the app sends in
    // `initialize`, in the request head and the session log alike; the listed
    // context is the window the trigger follows (2026-12-29: window less the
    // reserve and the safety margin, 82 percent under the default window)
    // unless `--compact-at` was given. The worker asks the same lookup at
    // the start of every turn — the 1/2 switch mounts another engine under a
    // live serve — and keeps the last answer when the engine does not
    // answer. When no engine ever answers, every byte stays as today.
    let listing = lookup_engine(&args.base_url);
    let compact_at =
        effective_compact_at(args.compact_at, args.compact_at_given, listing.as_ref().and_then(|l| l.context));
    let engine_model = listing.map(|l| l.model);
    let interrupted = Arc::new(AtomicBool::new(false));
    // The factory outlives `args`: it owns its copies.
    let base_url = args.base_url.clone();
    let factory_interrupted = Arc::clone(&interrupted);
    // The per-turn lookup (2026-12-29): the same `lookup_engine` over the
    // same base URL, in the worker's hands from the first turn on.
    let lookup_url = base_url.clone();
    let config = ServeConfig {
        base_url: args.base_url.clone(),
        max_steps: args.max_steps,
        compact_at,
        compact_at_given: args.compact_at_given,
        engine_model,
        engine_lookup: Some(Arc::new(move || lookup_engine(&lookup_url))),
        sessions_root: args.sessions_dir.clone(),
        model_factory: Arc::new(move || {
            Box::new(LiveModel::new(
                base_url.clone(),
                Arc::clone(&factory_interrupted),
            ))
        }),
        interrupted: Arc::clone(&interrupted),
        keep_user_messages: args.keep_user_messages,
        notebook: args.notebook,
        keep_thinking: args.keep_thinking,
        fold_edits: args.fold_edits,
        // The coin (2026-12-27): every plan draws a kind of card and the
        // batch logs it, so real work compares the two kinds.
        cards: None,
        // A note before the prune (2026-12-27): the coin decides, apart
        // from the cards' coin.
        notes: None,
        // Piece 9d: the default retry waits (0.5, 1, 2, 4 and 8 seconds).
        retry_delays: live::default_retry_delays(),
        // Piece B3: the binary decides where the library is and passes it
        // down; `serve` refreshes its index in the background when set.
        library: library_folder(),
        // The task list: the binary turns it on for serve and passes it down.
        todo: true,
        // Background commands: the binary turns them on for serve and passes
        // them down, the way it does for the task list.
        background_jobs: true,
        // Piece 11: the default snapshot root under the home; the binary
        // does not override it.
        snapshot_root: None,
        // The protected folder (--protect DIR, the two-agent run): the
        // binary passes it down; None keeps every request as today.
        protect_dir: args.protect.clone(),
    };
    // stdin behind a mutex: the reader thread owns it, and `Stdin` itself
    // is not `Send`.
    let input: Box<dyn Read + Send> =
        Box::new(StdinSource {
            stdin: Mutex::new(std::io::stdin()),
        });
    let output = Arc::new(OutWriter::new(Box::new(std::io::stdout())));
    serve::serve(input, output, config);
    Ok(())
}

struct StdinSource {
    stdin: Mutex<std::io::Stdin>,
}

impl Read for StdinSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stdin
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .read(buf)
    }
}

/// `dsh-rs exec`: one turn against the live model, as piece 8 steps 8 to
/// 11 built it.
fn run_exec(args: &Args) -> Result<(), String> {
    let cwd = args
        .cwd
        .canonicalize()
        .map_err(|e| format!("--cwd {}: {e}", args.cwd.display()))?;

    // The three user messages (task, runtime context, time line) and the
    // conversation they open; the same helper `serve` uses per session.
    // Piece B3: the binary decides where the library is and passes it down.
    let library = library_folder();
    // The engine's own name and window (2026-12-29): when `--model` is not
    // given, ask the engine for /v1/models once; the name it lists wins
    // over the default, in the request head and the session log alike, and
    // the context it lists is the compactor's window — it moves the
    // trigger (window less the reserve and the safety margin, 82 percent
    // under the default window) unless `--compact-at` was given. When the
    // engine does not answer, every byte stays as today.
    let listing = if args.model.is_none() {
        lookup_engine(&args.base_url)
    } else {
        None
    };
    let model = model_name(args.model.as_deref(), listing.as_ref().map(|l| l.model.as_str()));
    let window = listing.as_ref().and_then(|l| l.context).unwrap_or(CONTEXT_WINDOW);
    let compact_at =
        effective_compact_at(args.compact_at, args.compact_at_given, listing.as_ref().and_then(|l| l.context));
    let head = RequestHead {
        model: model.to_string(),
        max_completion_tokens: MAX_COMPLETION_TOKENS,
        reasoning_effort: args.effort.clone(),
    };
    let (mut conversation, opening_user_messages) =
        live::opening_conversation(&head, &cwd, &args.task, library.as_deref(), true, true)?;

    // The step state is shared by the model and the tools wrappers so the
    // stderr line of a step can carry both timings.
    let shared = Rc::new(RefCell::new(live::StepState::default()));
    // The run totals are shared the same way and never reset.
    let totals = Rc::new(RefCell::new(live::Totals::default()));
    // exec never gets interrupted; the flag stays unset.
    let interrupted = Arc::new(AtomicBool::new(false));
    // The session log (piece 8 step 11), opened before the loop so the
    // header exists even if the model fails on the first step. A log that
    // cannot be written warns once and stays silent: the task continues.
    let mut log = SessionWriter::open(session_log::WriterOptions {
        sessions_root: args.sessions_dir.as_deref(),
        cwd: &cwd,
        model,
        reasoning_effort: &args.effort,
        max_completion_tokens: MAX_COMPLETION_TOKENS,
        session_id: None,
    });
    let mut model = LiveModel::with_state(
        args.base_url.clone(),
        Rc::clone(&shared),
        Rc::clone(&totals),
        Arc::clone(&interrupted),
    );
    // Compaction (piece 9): one compactor per run, priced by the opening
    // messages; the summarizer goes through the same endpoint as the model.
    let notebook = args
        .notebook
        .then(|| Rc::new(RefCell::new(Notebook::new(&cwd))));
    log.set_notebook(notebook.clone());
    let mut compactor = Compactor::new(opening_user_messages.len(), compact_at)
        // The engine's window (2026-12-29): what the window errors and the
        // `context/parts` event carry; the default when it listed none.
        .with_window(window)
        .with_notebook(notebook)
        .with_keep_thinking(args.keep_thinking)
        .with_fold_edits(args.fold_edits)
        // The coin (2026-12-27): as in serve, every plan draws a kind.
        .with_cards(None)
        // A note before the prune (2026-12-27): the coin decides.
        .with_notes(None);
    let mut summarizer = LiveSummarizer::new(args.base_url.clone(), Arc::clone(&interrupted));
    // Piece 9b: the run's ledger of user-typed messages. A single-message
    // exec run keeps one entry — the task — which the block skips as the
    // protected first message, so no block ever appears.
    let mut user_ledger = UserLedger::new();
    // The session's task list: the wrapper owns `todo_write`, the state is
    // shared the way serve shares it per session. Exec always runs with the
    // task list on, so the advisory reminder deploys with it (2026-12-21
    // task): the loop folds the steps and fires the reminder at the END of
    // the conversation when the list stays unfinished.
    let todo_state = Rc::new(RefCell::new(TodoState::new()));
    // Piece: background commands: the run's job registry — the job list
    // belongs to the run, like the task list belongs to the session.
    let jobs = Rc::new(RefCell::new(JobRegistry::new("exec".to_string())));
    let mut tools = TodoTools::with_reminder(
        TimedTools::with_state(
            LocalTools::new(cwd).with_jobs(Rc::clone(&jobs)),
            Rc::clone(&shared),
            Rc::clone(&totals),
            interrupted,
        ),
        Rc::clone(&todo_state),
        deployed_reminder_config(true),
    );
    let outcome = agent_loop::run_logged_compacting(
        &mut conversation,
        &mut model,
        &mut tools,
        args.max_steps,
        1,
        &opening_user_messages,
        &mut log,
        if args.keep_user_messages {
            Some(&mut user_ledger)
        } else {
            None
        },
        &mut compactor,
        &mut summarizer,
    );
    // Piece: background commands: drain the job events the turn left, then
    // tear the registry down — the run ends, so every job of the run ends
    // with it (dsh disposes the owner), and the settlements are logged.
    for (ty, data) in tools.drain_job_events() {
        log.job_event(&ty, &data);
    }
    jobs.borrow_mut().teardown();
    for event in jobs.borrow_mut().take_events() {
        log.job_event(&event.ty, &event.data);
    }
    // The log path goes to stderr at the end, also when the run failed.
    if let Some(path) = log.path() {
        eprintln!("session log: {}", path.display());
    }
    let outcome = outcome?;
    if model.current > 0 {
        live::log_step(model.current, &shared);
    }
    // One final stderr line: the run's totals (piece 8 step 10 measures them).
    {
        let t = totals.borrow();
        eprintln!(
            "summary: steps={} model_ms={:.1} tool_ms={:.1} prompt_tokens={} completion_tokens={}",
            outcome.steps, t.model_ms, t.tool_ms, t.prompt_tokens, t.completion_tokens
        );
    }

    // stdout carries only the final text.
    if !outcome.text.is_empty() {
        println!("{}", outcome.text);
    }
    match outcome.stop {
        Stop::Finished => Ok(()),
        Stop::TokenLimit => Err("the reply was cut by the token limit".to_string()),
        Stop::StepLimit => Err(format!("step limit {} reached", args.max_steps)),
        // exec runs one turn per process and never interrupts; the variant
        // exists for serve (piece 10 step 1).
        Stop::Interrupted => Err("the turn was interrupted".to_string()),
    }
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1))
}

/// [`parse_args`] over an explicit argv, so the tests can check the
/// per-command step defaults without touching the process's own arguments.
fn parse_args_from(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let Some(command) = args.next() else {
        return Err(usage());
    };
    let command = match command.as_str() {
        "exec" => Command::Exec,
        "serve" => Command::Serve,
        other => return Err(format!("unknown command: {other}\n{}", usage())),
    };
    let mut parsed = Args {
        command,
        cwd: std::env::current_dir().map_err(|e| format!("current dir: {e}"))?,
        effort: live::DEFAULT_EFFORT.to_string(),
        max_steps: DEFAULT_MAX_STEPS,
        base_url: DEFAULT_BASE_URL.to_string(),
        sessions_dir: None,
        compact_at: DEFAULT_COMPACT_AT,
        compact_at_given: false,
        keep_user_messages: true,
        notebook: true,
        keep_thinking: false,
        fold_edits: true,
        model: None,
        protect: None,
        task: String::new(),
    };
    let mut task_given = false;
    let mut max_steps_given = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--no-keep-user-messages" => {
                parsed.keep_user_messages = false;
            }
            "--keep-thinking" => {
                parsed.keep_thinking = true;
            }
            "--fold-edits" => {
                // Still accepted, changes nothing: the fold is on by
                // default and the live trial passed.
                parsed.fold_edits = true;
            }
            "--no-fold-edits" => {
                // In the style of `--no-notebook`: turns the fold off.
                parsed.fold_edits = false;
            }
            "--no-notebook" => {
                parsed.notebook = false;
            }
            "--cwd" | "--effort" | "--max-steps" | "--base-url" | "--sessions-dir"
            | "--compact-at" | "--model" | "--protect" => {
                let Some(value) = args.next() else {
                    return Err(format!("{arg} needs a value"));
                };
                match arg.as_str() {
                    "--cwd" => parsed.cwd = PathBuf::from(value),
                    "--effort" => parsed.effort = value,
                    "--model" => parsed.model = Some(value),
                    "--protect" => parsed.protect = Some(PathBuf::from(value)),
                    "--max-steps" => {
                        max_steps_given = true;
                        parsed.max_steps = value
                            .parse()
                            .map_err(|e| format!("--max-steps {value:?}: {e}"))?
                    }
                    "--compact-at" => {
                        parsed.compact_at = value
                            .parse()
                            .map_err(|e| format!("--compact-at {value:?}: {e}"))?;
                        parsed.compact_at_given = true;
                    }
                    "--sessions-dir" => parsed.sessions_dir = Some(PathBuf::from(value)),
                    _ => parsed.base_url = value,
                }
            }
            other => {
                if matches!(command, Command::Serve) {
                    return Err(format!("serve takes no positional argument: {other}"));
                }
                if task_given {
                    return Err(format!("unexpected argument: {other}"));
                }
                parsed.task = other.to_string();
                task_given = true;
            }
        }
    }
    if matches!(command, Command::Exec) && !task_given {
        return Err("exec needs a TASK".to_string());
    }
    // `--model` is exec's (2026-12-29): serve keeps its sessions on the
    // default model, so the flag there is an error, not a silence.
    if matches!(command, Command::Serve) && parsed.model.is_some() {
        return Err("--model is for exec".to_string());
    }
    // `--protect` is serve's (the two-agent run): exec has no copies to
    // protect, so the flag there is an error, not a silence.
    if matches!(command, Command::Exec) && parsed.protect.is_some() {
        return Err("--protect is for serve".to_string());
    }
    // `serve` gets its own step default; `--max-steps` overrides both.
    if !max_steps_given && matches!(command, Command::Serve) {
        parsed.max_steps = SERVE_DEFAULT_MAX_STEPS;
    }
    Ok(parsed)
}

fn usage() -> String {
    "usage: dsh-rs exec [--cwd DIR] [--effort low] [--model NAME] [--max-steps 50] \
     [--base-url http://127.0.0.1:8094/v1] [--sessions-dir DIR] \
     [--compact-at 107520] [--no-keep-user-messages] [--no-notebook] [--keep-thinking] \
     [--no-fold-edits] \"TASK\"\n\
     \x20      dsh-rs serve [--base-url http://127.0.0.1:8094/v1] \
     [--max-steps 1000] [--sessions-dir DIR] [--compact-at 107520] [--protect DIR] \
     [--no-keep-user-messages] [--no-notebook] [--keep-thinking] [--no-fold-edits]"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::{lookup_engine, live, model_name, parse_args_from, DEFAULT_COMPACT_AT};
    use dsh_agent::compaction::effective_compact_at;
    use std::io::{BufRead, Write};

    fn argv(args: &[&str]) -> impl Iterator<Item = String> {
        args.iter().map(|s| s.to_string())
    }

    /// A small local server for the lookup tests: it answers `GET /models`
    /// once with the body given; `None` is the engine that does not answer —
    /// it accepts the connection and closes it without a byte. Returns the
    /// port it listens on.
    fn spawn_models_server(body: Option<&'static str>) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let Some(body) = body else {
                return; // no answer: the connection closes at once
            };
            // Read the request's head, then answer once.
            let mut reader = std::io::BufReader::new(&stream);
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let body = body.as_bytes();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        });
        port
    }

    #[test]
    fn exec_keeps_the_fifty_step_default() {
        let args = parse_args_from(argv(&["exec", "task"])).unwrap();
        assert_eq!(args.max_steps, 50);
    }

    #[test]
    fn serve_defaults_to_a_thousand_steps() {
        let args = parse_args_from(argv(&["serve"])).unwrap();
        assert_eq!(args.max_steps, 1000);
    }

    #[test]
    fn max_steps_overrides_both_defaults() {
        let serve = parse_args_from(argv(&["serve", "--max-steps", "7"])).unwrap();
        assert_eq!(serve.max_steps, 7);
        let exec = parse_args_from(argv(&["exec", "--max-steps", "9", "task"])).unwrap();
        assert_eq!(exec.max_steps, 9);
    }

    /// Without `--model` the run keeps [`live::MODEL`]: the request head and
    /// the session log carry the same name as before, so the bytes do not
    /// change.
    #[test]
    fn exec_without_model_keeps_the_default() {
        let args = parse_args_from(argv(&["exec", "task"])).unwrap();
        assert_eq!(model_name(args.model.as_deref(), None), live::MODEL);
    }

    /// With `--model NAME` the name goes into the request head and the
    /// session log (both read [`model_name`]), so both carry NAME.
    #[test]
    fn exec_with_model_names_it_in_request_and_log() {
        let args =
            parse_args_from(argv(&["exec", "--model", "inkling-2-mini-basalt", "task"])).unwrap();
        assert_eq!(model_name(args.model.as_deref(), None), "inkling-2-mini-basalt");
    }

    /// The engine answers `/v1/models`: the name it lists is the name the run
    /// asks for and logs, and a context smaller than the window moves the
    /// compaction trigger to 82 percent of it.
    #[test]
    fn lookup_uses_the_listed_name_and_context() {
        let port = spawn_models_server(Some(
            r#"{"object":"list","data":[{"id":"muse-glimmer-1.5-30b","context_length":65536}]}"#,
        ));
        let listing =
            lookup_engine(&format!("http://127.0.0.1:{port}/v1")).expect("the engine answers");
        assert_eq!(listing.model, "muse-glimmer-1.5-30b");
        assert_eq!(listing.context, Some(65536));
        assert_eq!(model_name(None, Some(&listing.model)), "muse-glimmer-1.5-30b");
        assert_eq!(
            effective_compact_at(DEFAULT_COMPACT_AT, false, Some(65536)),
            65536 * 82 / 100
        );
    }

    /// The engine does not answer: the lookup is `None`, and the run keeps
    /// the default name and the default trigger, as today.
    #[test]
    fn lookup_without_an_answer_keeps_the_defaults() {
        let port = spawn_models_server(None);
        assert!(lookup_engine(&format!("http://127.0.0.1:{port}/v1")).is_none());
        assert_eq!(model_name(None, None), live::MODEL);
        assert_eq!(
            effective_compact_at(DEFAULT_COMPACT_AT, false, None),
            DEFAULT_COMPACT_AT
        );
    }

    /// The trigger from the engine's window (2026-12-29): the window less
    /// the reserve and the safety margin — 107,520 for 131,072 (the default
    /// window's own trigger), 238,592 for 262,144; `--compact-at` wins; no
    /// listing keeps the default, as today.
    #[test]
    fn trigger_follows_the_listed_window() {
        assert_eq!(
            effective_compact_at(DEFAULT_COMPACT_AT, false, Some(131_072)),
            107_520
        );
        assert_eq!(
            effective_compact_at(DEFAULT_COMPACT_AT, false, Some(262_144)),
            238_592
        );
        assert_eq!(
            effective_compact_at(99_999, true, Some(262_144)),
            99_999
        );
        assert_eq!(
            effective_compact_at(DEFAULT_COMPACT_AT, false, None),
            DEFAULT_COMPACT_AT
        );
    }
}
