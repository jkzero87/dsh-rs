//! `dsh-rs exec`: the headless agent on a live model (piece 8, step 8).
//!
//! Opens a Conversation with dsh's three user messages (task, runtime
//! context, time line), runs `agent_loop::run_logged` against Basalt through
//! `dsh_llm::client` and the real `LocalTools`, prints one line per step to
//! stderr and only the final text to stdout. Exit code 0 only when the loop
//! ends with `Stop::Finished`.
//!
//! The run is also logged as a dsh session (piece 8 step 11): one
//! `session.v4.jsonl` line per event under the session root, printed to
//! stderr at the end. A log that cannot be written warns once and never
//! fails the task.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use dsh_agent::agent_loop::{self, Model, Stop, ToolOutcome, Tools};
use dsh_agent::conversation::Conversation;
use dsh_agent::local_tools::LocalTools;
use dsh_agent::session_log::{self, SessionWriter};
use dsh_agent::{Message, RequestHead, ToolCall, time_line};
use dsh_llm::Turn;

/// The model and token budget of the live run, as recorded in dsh.
const MODEL: &str = "qwen4-35b-a3b-nvfp4";
const MAX_COMPLETION_TOKENS: u32 = 16384;
const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8094/v1";
const DEFAULT_MAX_STEPS: u32 = 50;

/// The recorded request the runtime-context text is taken from (message 2).
const FIXTURE_REQUEST: &str = include_str!("../../tests/fixtures/minimal-001-request.json");
/// The working directory baked into that recording; only this is replaced.
const FIXTURE_DIR: &str = "/home/jkzero/dsh-rs";

/// What one step cost: the model call and the tools it ran.
#[derive(Default)]
struct StepState {
    model_ms: f64,
    tool_ms: f64,
    /// The step's first tool call, for the stderr line.
    tool_name: Option<String>,
    tool_args: Option<String>,
}

/// The whole run's totals: summed over every step and never reset. The token
/// counts are Basalt's raw numbers: prompt tokens are `inputTokens` plus
/// `cacheReadTokens` (the usage chunk splits the prompt that way), completion
/// tokens are `outputTokens`.
#[derive(Default)]
struct Totals {
    model_ms: f64,
    tool_ms: f64,
    prompt_tokens: i64,
    completion_tokens: i64,
}

/// One integer field of a turn's usage object; missing or null counts as 0.
fn usage_field(usage: &serde_json::Value, key: &str) -> i64 {
    usage.get(key).and_then(|v| v.as_i64()).unwrap_or(0)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("dsh-rs: {e}");
        std::process::exit(1);
    }
}

struct Args {
    cwd: PathBuf,
    effort: String,
    max_steps: u32,
    base_url: String,
    sessions_dir: Option<PathBuf>,
    task: String,
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let cwd = args
        .cwd
        .canonicalize()
        .map_err(|e| format!("--cwd {}: {e}", args.cwd.display()))?;

    // The three user messages, in dsh's order: task, runtime context, time
    // line. The runtime context is the recorded one with the directory
    // replaced; the time line is sampled now.
    let context = runtime_context(&cwd)?;
    let (year, month, day, hour, minute, second) = bogota_now_civil();
    // Colombia does not observe daylight saving: the offset is -05:00 all
    // year, so the local time is the UTC time minus 5 hours.
    let timestamp =
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}-05:00");

    let head = RequestHead {
        model: MODEL.to_string(),
        max_completion_tokens: MAX_COMPLETION_TOKENS,
        reasoning_effort: args.effort.clone(),
    };
    let mut conversation = Conversation::new(&head);
    // The same three messages, kept as text for the session log: dsh-rs
    // records them as user/message events at the first step.
    let timeline_text = time_line(1, 1, &timestamp, "America/Bogota");
    let opening_user_messages = vec![args.task.clone(), context.clone(), timeline_text.clone()];
    conversation.push(&Message::User(args.task.clone()));
    conversation.push(&Message::User(context));
    conversation.push(&Message::User(timeline_text));

    // The step state is shared by the model and the tools wrappers so the
    // stderr line of a step can carry both timings.
    let shared = Rc::new(RefCell::new(StepState::default()));
    // The run totals are shared the same way and never reset.
    let totals = Rc::new(RefCell::new(Totals::default()));
    // The session log (piece 8 step 11), opened before the loop so the
    // header exists even if the model fails on the first step. A log that
    // cannot be written warns once and stays silent: the task continues.
    let mut log = SessionWriter::open(session_log::WriterOptions {
        sessions_root: args.sessions_dir.as_deref(),
        cwd: &cwd,
        model: MODEL,
        reasoning_effort: &args.effort,
        max_completion_tokens: MAX_COMPLETION_TOKENS,
    });
    let mut model = LiveModel {
        base_url: args.base_url.clone(),
        current: 0,
        shared: Rc::clone(&shared),
        totals: Rc::clone(&totals),
    };
    let mut tools = TimedTools {
        inner: LocalTools::new(cwd),
        shared,
        totals: Rc::clone(&totals),
    };
    let outcome = agent_loop::run_logged(
        &mut conversation,
        &mut model,
        &mut tools,
        args.max_steps,
        &opening_user_messages,
        &mut log,
    );
    // The log path goes to stderr at the end, also when the run failed.
    if let Some(path) = log.path() {
        eprintln!("session log: {}", path.display());
    }
    let outcome = outcome?;
    if model.current > 0 {
        log_step(model.current, &model.shared);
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
    }
}

/// The model side of the loop: one Basalt call per step, through the same
/// client module `dsh-llm-call` uses. Logs the previous step before asking.
struct LiveModel {
    base_url: String,
    /// Steps started so far; also the number of the step being asked.
    current: u32,
    shared: Rc<RefCell<StepState>>,
    totals: Rc<RefCell<Totals>>,
}

impl Model for LiveModel {
    fn turn(&mut self, request: &str) -> Result<Turn, String> {
        if self.current > 0 {
            log_step(self.current, &self.shared);
        }
        self.current += 1;
        *self.shared.borrow_mut() = StepState::default();
        let (turn, stats) =
            dsh_llm::client::call(request.as_bytes(), &self.base_url).map_err(|e| e.message)?;
        self.shared.borrow_mut().model_ms = stats.total_ms;
        {
            let mut t = self.totals.borrow_mut();
            t.model_ms += stats.total_ms;
            t.prompt_tokens += usage_field(&turn.usage, "inputTokens")
                + usage_field(&turn.usage, "cacheReadTokens");
            t.completion_tokens += usage_field(&turn.usage, "outputTokens");
        }
        Ok(turn)
    }
}

/// The tool side of the loop: the real tools, timed.
struct TimedTools {
    inner: LocalTools,
    shared: Rc<RefCell<StepState>>,
    totals: Rc<RefCell<Totals>>,
}

impl Tools for TimedTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        let started = Instant::now();
        let result = self.inner.call(call);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.totals.borrow_mut().tool_ms += elapsed_ms;
        let mut state = self.shared.borrow_mut();
        state.tool_ms += elapsed_ms;
        if state.tool_name.is_none() {
            state.tool_name = Some(call.name.clone());
            state.tool_args = Some(call.arguments.chars().take(100).collect());
        }
        result
    }
}

/// One line per step: step number, the step's first tool call with the first
/// 100 characters of its arguments, and the two timings.
fn log_step(step: u32, shared: &Rc<RefCell<StepState>>) {
    let state = shared.borrow();
    match (&state.tool_name, &state.tool_args) {
        (Some(name), Some(args)) => eprintln!(
            "step {step}: {name} {args} model_ms={:.1} tool_ms={:.1}",
            state.model_ms, state.tool_ms
        ),
        _ => eprintln!(
            "step {step}: (no tool calls) model_ms={:.1} tool_ms={:.1}",
            state.model_ms, state.tool_ms
        ),
    }
}

fn parse_args() -> Result<Args, String> {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(usage());
    };
    if command != "exec" {
        return Err(format!("unknown command: {command}\n{}", usage()));
    }
    let mut parsed = Args {
        cwd: std::env::current_dir().map_err(|e| format!("current dir: {e}"))?,
        effort: "low".to_string(),
        max_steps: DEFAULT_MAX_STEPS,
        base_url: DEFAULT_BASE_URL.to_string(),
        sessions_dir: None,
        task: String::new(),
    };
    let mut task_given = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cwd" | "--effort" | "--max-steps" | "--base-url" | "--sessions-dir" => {
                let Some(value) = args.next() else {
                    return Err(format!("{arg} needs a value"));
                };
                match arg.as_str() {
                    "--cwd" => parsed.cwd = PathBuf::from(value),
                    "--effort" => parsed.effort = value,
                    "--max-steps" => {
                        parsed.max_steps = value
                            .parse()
                            .map_err(|e| format!("--max-steps {value:?}: {e}"))?
                    }
                    "--sessions-dir" => parsed.sessions_dir = Some(PathBuf::from(value)),
                    _ => parsed.base_url = value,
                }
            }
            other => {
                if task_given {
                    return Err(format!("unexpected argument: {other}"));
                }
                parsed.task = other.to_string();
                task_given = true;
            }
        }
    }
    if !task_given {
        return Err("exec needs a TASK".to_string());
    }
    Ok(parsed)
}

fn usage() -> String {
    "usage: dsh-rs exec [--cwd DIR] [--effort low] [--max-steps 50] \
     [--base-url http://127.0.0.1:8094/v1] [--sessions-dir DIR] \"TASK\""
        .to_string()
}

/// The runtime context of the recording (message 2 of the fixture request),
/// with only the working directory replaced by `cwd`.
fn runtime_context(cwd: &Path) -> Result<String, String> {
    let request: serde_json::Value = serde_json::from_str(FIXTURE_REQUEST)
        .map_err(|e| format!("parsing the recorded request fixture: {e}"))?;
    let context = request["messages"][2]["content"]
        .as_str()
        .ok_or("fixture message 2 has no text content")?;
    Ok(context.replace(FIXTURE_DIR, &cwd.to_string_lossy()))
}

/// The current local time (America/Bogota, UTC-5 all year) as a civil date
/// and clock time.
fn bogota_now_civil() -> (i64, u32, u32, u32, u32, u32) {
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before 1970")
        .as_secs() as i64;
    let local = unix - 5 * 3600;
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    (
        year,
        month,
        day,
        (secs / 3600) as u32,
        (secs % 3600 / 60) as u32,
        (secs % 60) as u32,
    )
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (year + i64::from(month <= 2), month, day)
}
