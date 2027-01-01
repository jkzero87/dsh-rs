//! Title-bar status (Juan 2026-12-23): the git state of the active
//! session's folder, the state of the graphics cards and the state of the
//! model server (Juan 2026-12-24). Plain [`std::process::Command`] for the
//! first two and plain [`std::net::TcpStream`] for the model — no shell, no
//! new crates. The refresh loop lives in `ChatView::start_title_status`
//! (main.rs).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::time::{Duration, Instant};

/// One graphics card: memory used and total in MiB and the GPU temperature
/// in degrees Celsius, as `nvidia-smi` reports them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GpuCard {
    pub used_mb: u32,
    pub total_mb: u32,
    pub temp_c: u32,
}

/// The model server's state (Juan 2026-12-24): the connection could not
/// be made ([`ModelState::Off`]), the server answered with something that
/// is not a model list ([`ModelState::NotAnswering`]), or it is up with a
/// model and the engine that serves it ([`ModelState::Up`]).
///
/// The 2026-12-31 task: `Up` also carries what the model list reports
/// beside the id — `model_file` (the engine's model file name), `cards`
/// (how many cards the engine lists) and `context` (the context length) —
/// each `None` when the server left it out.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ModelState {
    Off,
    NotAnswering,
    Up {
        model: String,
        engine: String,
        model_file: Option<String>,
        cards: Option<u32>,
        context: Option<u64>,
    },
}

/// What the title bar reads for one refresh: the git text of the folder on
/// screen (`None` when it is not a repo or the command fails), the
/// graphics cards (empty when `nvidia-smi` fails) and the state of the
/// model server.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TitleStatus {
    pub git: Option<String>,
    pub gpus: Vec<GpuCard>,
    pub model: ModelState,
    /// The yin-yang task (Juan 2026-12-28): whether the engine serves one
    /// card per engine — true when `127.0.0.1:8095` accepts a connection,
    /// the tensor-mode "both" engine's own port. Read in the background
    /// with the model state, never on the UI thread.
    pub separate: bool,
}

const TIMEOUT: &str = "timeout";
const TIMEOUT_SECS: &str = "2";

/// Whether the title status reads now (Juan 2026-12-25), so the figures
/// stay current while a turn runs even with another window active:
///
/// - the window just became active (`active` and not `was_active`):
///   `true` at once,
/// - else `true` when `since_last` — the time since the end of the last
///   read — reached `interval` and the window is active or a session is
///   running,
/// - else `false`: an inactive window with nothing running keeps its
///   figures until the window becomes active again.
pub fn should_read(
    active: bool,
    was_active: bool,
    running: bool,
    since_last: Duration,
    interval: Duration,
) -> bool {
    if active && !was_active {
        return true;
    }
    since_last >= interval && (active || running)
}

/// The git state of `folder` as title text, or `None` when the folder is
/// not a repo or the command fails:
///
/// - `"<branch> · N changed"` when there are changed or untracked files,
/// - else `"<branch> · N to push"` when the branch is ahead,
/// - else `"<branch> · up to date"` when a `# branch.ab` line exists,
/// - else `"<branch>"`.
pub fn git_status(folder: &str) -> Option<String> {
    let out = Command::new(TIMEOUT)
        .arg(TIMEOUT_SECS)
        .arg("git")
        .arg("-C")
        .arg(folder)
        .arg("status")
        .arg("--porcelain=v2")
        .arg("--branch")
        // The read must not lock the index: a concurrent `git` in the
        // folder stays fast.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let mut branch: Option<String> = None;
    let mut ahead: Option<i64> = None;
    let mut changed = 0u32;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            branch = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            ahead = rest.split_whitespace().next().and_then(|n| n.parse().ok());
        } else if line.starts_with("1 ")
            || line.starts_with("2 ")
            || line.starts_with("? ")
            || line.starts_with("u ")
        {
            // Porcelain v2: `1 ` modified, `2 ` name-status change, `? `
            // untracked, `u ` unmerged. `! ` (ignored) never counts.
            changed += 1;
        }
    }
    let branch = branch?;
    if changed > 0 {
        return Some(format!("{branch} · {changed} changed"));
    }
    match ahead {
        Some(ahead) if ahead > 0 => Some(format!("{branch} · {ahead} to push")),
        Some(_) => Some(format!("{branch} · up to date")),
        None => Some(branch),
    }
}

/// The error text of a failed read: the first non-empty line `nvidia-smi`
/// printed, stdout first and then stderr; with no output at all,
/// "nvidia-smi did not answer".
fn gpu_error_text(stdout: &str, stderr: &str) -> String {
    stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("nvidia-smi did not answer")
        .to_string()
}

/// The graphics cards, one entry per `nvidia-smi` line (two cards give two
/// entries); `Err` with [`gpu_error_text`] — the first non-empty line the
/// command printed — on any error: no `timeout`, no `nvidia-smi`, a failed
/// exit, an unparseable line or an answer with no card that can be read.
pub fn gpu_cards() -> Result<Vec<GpuCard>, String> {
    let out = match Command::new(TIMEOUT)
        .arg(TIMEOUT_SECS)
        .arg("nvidia-smi")
        .args([
            "--query-gpu=memory.used,memory.total,temperature.gpu",
            "--format=csv,noheader,nounits",
        ])
        .output()
    {
        Ok(out) => out,
        Err(_) => return Err(gpu_error_text("", "")),
    };
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let cards: Vec<GpuCard> = stdout
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(',');
            let used_mb = fields.next()?.trim().parse().ok()?;
            let total_mb = fields.next()?.trim().parse().ok()?;
            let temp_c = fields.next()?.trim().parse().ok()?;
            Some(GpuCard {
                used_mb,
                total_mb,
                temp_c,
            })
        })
        .collect();
    if !out.status.success() || cards.is_empty() {
        return Err(gpu_error_text(&stdout, &stderr));
    }
    Ok(cards)
}

/// The model server's address (Juan 2026-12-24): engine-server and Basalt
/// both listen there.
const MODEL_ADDR: &str = "127.0.0.1:8094";
/// The connection limit: a connect that takes longer answers [`ModelState::Off`].
const CONNECT_LIMIT: Duration = Duration::from_millis(500);
/// The read limit in total: the whole reply read has two seconds.
const READ_LIMIT: Duration = Duration::from_secs(2);

/// The api key both servers expect: the first line of
/// `~/.config/llama/api_key`, empty when the file is missing or unreadable.
/// The key only ever goes into the request's `Authorization` header —
/// never into a log, an error text or a command line.
fn api_key() -> String {
    let path = match std::env::var_os("HOME") {
        Some(home) => std::path::Path::new(&home).join(".config/llama/api_key"),
        None => return String::new(),
    };
    std::fs::read_to_string(path)
        .map(|text| text.lines().next().unwrap_or("").trim().to_string())
        .unwrap_or_default()
}

/// The state of the model server at [`MODEL_ADDR`], std only:
///
/// - the connect fails within [`CONNECT_LIMIT`]: [`ModelState::Off`],
/// - else `GET /v1/models` goes out with the api key and the reply goes
///   through [`parse_models`]. The read has [`READ_LIMIT`] in total; a
///   timeout or a failed read answers with whatever arrived, and a failed
///   write — the connection was live — answers [`ModelState::NotAnswering`].
pub fn model_state() -> ModelState {
    let addr: SocketAddr = match MODEL_ADDR.parse() {
        Ok(addr) => addr,
        Err(_) => return ModelState::Off,
    };
    let mut stream = match TcpStream::connect_timeout(&addr, CONNECT_LIMIT) {
        Ok(stream) => stream,
        Err(_) => return ModelState::Off,
    };
    let key = api_key();
    let request = format!(
        "GET /v1/models HTTP/1.1\r\n\
         Host: {MODEL_ADDR}\r\n\
         Authorization: Bearer {key}\r\n\
         Connection: close\r\n\
         \r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() || stream.flush().is_err() {
        return ModelState::NotAnswering;
    }
    let deadline = Instant::now() + READ_LIMIT;
    let mut reply = Vec::new();
    let mut buffer = [0u8; 4096];
    // The read stops at the total limit, at the server's close (Connection:
    // close) or at a timeout or failed read — whatever arrived stays.
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if stream.set_read_timeout(Some(remaining)).is_err() {
            break;
        }
        match stream.read(&mut buffer) {
            Ok(0) => break, // the server closed the connection
            Ok(count) => reply.extend_from_slice(&buffer[..count]),
            Err(_) => break, // a timeout or a failed read: use what arrived
        }
    }
    let reply = String::from_utf8_lossy(&reply);
    parse_models(&reply)
}

/// The tensor-mode engine's own address (Juan 2026-12-28): the "both"
/// engine (`--gpu 0,1 --gpu-mode tensor`) listens there, one engine per
/// card. The yin-yang reads it to know when the two cards run apart.
const ENGINE_ADDR: &str = "127.0.0.1:8095";

/// Whether the engine serves one card per engine (Juan 2026-12-28): true
/// when [`ENGINE_ADDR`] accepts a TCP connection within
/// [`CONNECT_LIMIT`], false when the connect fails. The yin-yang then moves
/// the two halves apart. Read in the background with the model state —
/// never on the UI thread.
pub fn engine_apart() -> bool {
    let addr: SocketAddr = match ENGINE_ADDR.parse() {
        Ok(addr) => addr,
        Err(_) => return false,
    };
    match TcpStream::connect_timeout(&addr, CONNECT_LIMIT) {
        Ok(_stream) => true,
        Err(_) => false,
    }
}

/// The reply split into its header block and its body at the first empty
/// line; `None` when the reply carries no header terminator.
fn split_headers_body(reply: &str) -> Option<(&str, &str)> {
    let index = reply.find("\r\n\r\n")?;
    Some((&reply[..index], &reply[index + 4..]))
}

/// A chunked body as plain text: every chunk is `<hex size>\r\n<data>\r\n`
/// and the body ends with a `0` chunk. A malformed chunk ends the decode
/// there — what decoded before it stays.
fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some(index) = rest.find("\r\n") {
        let size_line = &rest[..index];
        let data = &rest[index + 2..];
        // A chunk extension (`;name=value`) never carries data; the size
        // is what stands before it.
        let size_text = size_line.trim().split(';').next().unwrap_or("");
        let size = match usize::from_str_radix(size_text, 16) {
            Ok(size) => size,
            Err(_) => break,
        };
        if size == 0 {
            break;
        }
        if data.len() < size {
            // The body ended mid-chunk: keep what is there.
            out.push_str(data);
            break;
        }
        out.push_str(&data[..size]);
        match data.get(size..).and_then(|after| after.strip_prefix("\r\n")) {
            Some(next) => rest = next,
            None => break,
        }
    }
    out
}

/// The model state a `/v1/models` reply describes (Juan 2026-12-24):
///
/// - a status line that is not `200`, a body without a model or JSON that
///   does not parse: [`ModelState::NotAnswering`],
/// - else [`ModelState::Up`] with `model` from `data[0].id` and `engine`
///   from `data[0].owned_by`: `"basalt"` is "Basalt", `"llamacpp"` is
///   "llama.cpp", missing is "Rust engine" (our engine-server sends no
///   owned_by), anything else is shown as it is. The 2026-12-31 task:
///   `model_file` from `data[0].model_file`, `cards` from `data[0].cards`
///   and `context` from `data[0].context_length`, each `None` when the
///   field is missing or not of its type.
///
/// The JSON comes from the first '{' to the last '}' of the body, so a
/// chunked body also works: the body is decoded from its chunk framing
/// first — framing between the braces would break the JSON.
pub fn parse_models(reply: &str) -> ModelState {
    let status_line = match reply.lines().next() {
        Some(line) => line,
        None => return ModelState::NotAnswering,
    };
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok());
    if code != Some(200) {
        return ModelState::NotAnswering;
    }
    let (headers, body) = match split_headers_body(reply) {
        Some(parts) => parts,
        None => return ModelState::NotAnswering,
    };
    let chunked = headers.lines().any(|line| match line.split_once(':') {
        Some((name, value)) => {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
        }
        None => false,
    });
    let body = if chunked { dechunk(body) } else { body.to_string() };
    let start = match body.find('{') {
        Some(index) => index,
        None => return ModelState::NotAnswering,
    };
    let end = match body.rfind('}') {
        Some(index) if index > start => index,
        _ => return ModelState::NotAnswering,
    };
    let value: serde_json::Value = match serde_json::from_str(&body[start..=end]) {
        Ok(value) => value,
        Err(_) => return ModelState::NotAnswering,
    };
    let first = value
        .get("data")
        .and_then(|data| data.as_array())
        .and_then(|data| data.first());
    let model = match first.and_then(|first| first.get("id")).and_then(|id| id.as_str()) {
        Some(model) => model,
        None => return ModelState::NotAnswering,
    };
    let engine =
        match first.and_then(|first| first.get("owned_by")).and_then(|owned| owned.as_str()) {
            Some("basalt") => "Basalt".to_string(),
            Some("llamacpp") => "llama.cpp".to_string(),
            None => "Rust engine".to_string(),
            Some(other) => other.to_string(),
        };
    let model_file = first
        .and_then(|first| first.get("model_file"))
        .and_then(|file| file.as_str())
        .map(str::to_string);
    let cards = first
        .and_then(|first| first.get("cards"))
        .and_then(|cards| cards.as_u64())
        .and_then(|cards| u32::try_from(cards).ok());
    let context = first
        .and_then(|first| first.get("context_length"))
        .and_then(|context| context.as_u64());
    ModelState::Up {
        model: model.to_string(),
        engine,
        model_file,
        cards,
        context,
    }
}

/// The identity of an up model the change notice compares (2026-12-31):
/// the model file, the cards and the context. The model id stays for the
/// short name when no file is there. [`ModelState::Up`] carries it; any
/// other state is not up and has no identity.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct UpIdentity {
    pub model: String,
    pub model_file: Option<String>,
    pub cards: Option<u32>,
    pub context: Option<u64>,
}

impl UpIdentity {
    /// The identity of `state` when it is up, `None` otherwise.
    pub fn of(state: &ModelState) -> Option<UpIdentity> {
        match state {
            ModelState::Up {
                model,
                model_file,
                cards,
                context,
                ..
            } => Some(UpIdentity {
                model: model.clone(),
                model_file: model_file.clone(),
                cards: *cards,
                context: *context,
            }),
            ModelState::Off | ModelState::NotAnswering => None,
        }
    }
}

/// The compaction trigger of a context (2026-12-31): the rule of
/// `effective_compact_at` in `crates/dsh-agent/src/compaction.rs` with
/// `given` false — the app never passes `--compact-at`. A context under
/// the default window triggers at 82 percent of it; else the window less
/// the output reserve and the safety margin; no context, the default
/// window's trigger.
pub fn compact_trigger(context: Option<u64>) -> u64 {
    /// The default context window (dsh-agent's `CONTEXT_WINDOW`).
    const CONTEXT_WINDOW: u64 = 131_072;
    /// The output reserve (dsh-agent's `OUTPUT_RESERVE_TOKENS`).
    const OUTPUT_RESERVE: u64 = 2_048;
    /// The safety margin (dsh-agent's `SAFETY_MARGIN_TOKENS`).
    const SAFETY_MARGIN: u64 = 21_504;
    match context {
        Some(ctx) if ctx < CONTEXT_WINDOW => ctx * 82 / 100,
        Some(ctx) => ctx - OUTPUT_RESERVE - SAFETY_MARGIN,
        None => CONTEXT_WINDOW - OUTPUT_RESERVE - SAFETY_MARGIN,
    }
}

/// One side of the change notice: the short name, the cards and the
/// context, joined ("Swift, 2 cards, 262K context"). A missing card or
/// context drops its part.
fn describe_up(id: &UpIdentity) -> String {
    let short =
        crate::model_control::file_short_name(id.model_file.as_deref(), &id.model);
    let mut parts = vec![short];
    if let Some(cards) = id.cards {
        parts.push(format!("{cards} card{}", if cards == 1 { "" } else { "s" }));
    }
    if let Some(context) = id.context {
        parts.push(format!("{} context", crate::state::short_number(context)));
    }
    parts.join(", ")
}

/// The model-change watch (2026-12-31): it keeps the last up model and
/// answers the notice text when a later up model differs (file, cards or
/// context). The first read is the baseline — nothing shows — and the
/// same model going off and on shows nothing, since only up reads reach
/// it.
#[derive(Default)]
pub struct ModelChangeWatch {
    last: Option<UpIdentity>,
}

impl ModelChangeWatch {
    /// One up read: the notice text when the model changed, `None` on the
    /// first read and when it did not.
    pub fn observe(&mut self, now: &UpIdentity) -> Option<String> {
        let prev = self.last.replace(now.clone())?;
        let same = prev.model_file == now.model_file
            && prev.cards == now.cards
            && prev.context == now.context;
        if same {
            return None;
        }
        Some(format!(
            "Model changed: {} (was {}).",
            describe_up(now),
            describe_up(&prev)
        ))
    }
}

/// The 2026-12-31 task: the notice the watch answers, with the summarizing
/// sentence when the conversation on screen is over the new context's
/// trigger: "This conversation will be summarized before its next answer."
/// The conversation's tokens are the active session's `context_tokens`.
pub fn change_notice(
    watch: &mut ModelChangeWatch,
    up: &UpIdentity,
    conversation_tokens: Option<u64>,
) -> Option<String> {
    let text = watch.observe(up)?;
    let over = conversation_tokens
        .is_some_and(|tokens| tokens >= compact_trigger(up.context));
    if over {
        Some(format!(
            "{text} This conversation will be summarized before its next answer."
        ))
    } else {
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::{ModelState, gpu_error_text, parse_models, should_read};
    use super::{ModelChangeWatch, UpIdentity, change_notice, compact_trigger};
    use std::time::Duration;

    /// An up identity from its parts (2026-12-31): the model id, file,
    /// cards and context.
    fn up(model: &str, file: Option<&str>, cards: Option<u32>, context: Option<u64>) -> UpIdentity {
        UpIdentity {
            model: model.into(),
            model_file: file.map(Into::into),
            cards,
            context,
        }
    }

    /// The error text of a failed read: the first non-empty line, stdout
    /// first and then stderr; empty lines never win, and with no output at
    /// all the text is "nvidia-smi did not answer".
    #[test]
    fn gpu_error_text_takes_the_first_non_empty_line() {
        // No output at all: the fixed text.
        assert_eq!(gpu_error_text("", ""), "nvidia-smi did not answer");
        // Only empty lines: the fixed text too.
        assert_eq!(gpu_error_text("  \n\t\n", "\r\n"), "nvidia-smi did not answer");
        // Today's failure: the error stands in stderr, stdout is empty.
        assert_eq!(
            gpu_error_text(
                "",
                "Failed to initialize NVML: Driver/library version mismatch\n"
            ),
            "Failed to initialize NVML: Driver/library version mismatch"
        );
        // Both carry lines: stdout wins, the first non-empty one.
        assert_eq!(
            gpu_error_text("\nfirst\nsecond", "ignored"),
            "first"
        );
    }

    /// The read decision (Juan 2026-12-25): a just-activated window reads
    /// at once; an active window reads on the interval; an inactive window
    /// reads only while a turn runs, and only on the interval; an inactive
    /// window with nothing running never reads.
    #[test]
    fn should_read_tells_when_to_read() {
        let interval = Duration::from_secs(5);
        // Just became active: read at once, before any interval passed.
        assert!(should_read(true, false, false, Duration::ZERO, interval));
        // Active before and after the interval: no before, yes after.
        assert!(!should_read(true, true, false, Duration::from_secs(4), interval));
        assert!(should_read(true, true, false, interval, interval));
        // Not active with a turn running: before the interval, no; after,
        // yes.
        assert!(!should_read(false, false, true, Duration::from_secs(4), interval));
        assert!(should_read(false, false, true, interval, interval));
        // Not active and nothing running: never, however long it passed.
        assert!(!should_read(false, false, false, Duration::from_secs(60), interval));
    }

    /// The model-state parse (Juan 2026-12-24) with four replies: our
    /// engine-server (no owned_by), Basalt, a 401 and a chunked body —
    /// the JSON split over two chunks, as hyper frames a body it does not
    /// size upfront.
    #[test]
    fn parse_models_reads_the_four_replies() {
        // Our engine-server: 200, the model list without owned_by.
        let ours = "HTTP/1.1 200 OK\r\n\
                    content-type: application/json\r\n\
                    \r\n\
                    {\"object\":\"list\",\"data\":[{\"id\":\"qwen4-35b-a3b-nvfp4\",\"object\":\"model\"}]}";
        assert_eq!(
            parse_models(ours),
            ModelState::Up {
                model: "qwen4-35b-a3b-nvfp4".into(),
                engine: "Rust engine".into(),
                model_file: None,
                cards: None,
                context: None,
            }
        );
        // Basalt: 200 with owned_by "basalt".
        let basalt = "HTTP/1.1 200 OK\r\n\
                      content-type: application/json\r\n\
                      \r\n\
                      {\"object\":\"list\",\"data\":[{\"id\":\"llama-3-8b\",\"object\":\"model\",\"created\":1766500000,\"owned_by\":\"basalt\"}]}";
        assert_eq!(
            parse_models(basalt),
            ModelState::Up {
                model: "llama-3-8b".into(),
                engine: "Basalt".into(),
                model_file: None,
                cards: None,
                context: None,
            }
        );
        // A 401: the key is wrong or missing.
        let unauthorized = "HTTP/1.1 401 Unauthorized\r\n\
                            content-type: application/json\r\n\
                            \r\n\
                            {\"error\":{\"message\":\"invalid bearer token\"}}";
        assert_eq!(parse_models(unauthorized), ModelState::NotAnswering);
        // A chunked body: the JSON split over two chunks, owned_by
        // "llamacpp".
        let json = "{\"object\":\"list\",\"data\":[{\"id\":\"qwen4-35b\",\"owned_by\":\"llamacpp\"}]}";
        let (first, second) = json.split_at(json.len() / 2);
        let chunked = format!(
            "HTTP/1.1 200 OK\r\n\
             transfer-encoding: chunked\r\n\
             \r\n\
             {:x}\r\n\
             {first}\r\n\
             {:x}\r\n\
             {second}\r\n\
             0\r\n\
             \r\n",
            first.len(),
            second.len()
        );
        assert_eq!(
            parse_models(&chunked),
            ModelState::Up {
                model: "qwen4-35b".into(),
                engine: "llama.cpp".into(),
                model_file: None,
                cards: None,
                context: None,
            }
        );
    }

    /// The 2026-12-31 task: the parse reads the two fields the engine
    /// command line feeds — `model_file` and `cards` — and the context
    /// length, and leaves them None when the reply carries none.
    #[test]
    fn parse_models_reads_the_model_file_cards_and_context() {
        let reply = "HTTP/1.1 200 OK\r\n\
                     content-type: application/json\r\n\
                     \r\n\
                     {\"object\":\"list\",\"data\":[{\"id\":\"qwen4-35b-a3b-nvfp4\",\"object\":\"model\",\"context_length\":131072,\"model_file\":\"Swift-35B.gguf\",\"cards\":2}]}";
        assert_eq!(
            parse_models(reply),
            ModelState::Up {
                model: "qwen4-35b-a3b-nvfp4".into(),
                engine: "Rust engine".into(),
                model_file: Some("Swift-35B.gguf".into()),
                cards: Some(2),
                context: Some(131072),
            }
        );
    }

    /// The 2026-12-31 task: a change from Swift on 2 cards to Libre on 1
    /// shows the notice once; off and on with the same model shows none;
    /// a long conversation adds the second sentence.
    #[test]
    fn model_change_watch_shows_once_and_reads_the_conversation() {
        // Swift on 2 cards, 262K context.
        let swift = up("qwen4-35b-a3b-nvfp4", Some("Swift-35B.gguf"), Some(2), Some(262_144));
        // Libre on 1 card, 131K context.
        let libre = up("qwen4-35b-a3b-nvfp4", Some("mistral-uncensored.gguf"), Some(1), Some(131_072));
        let mut watch = ModelChangeWatch::default();

        // The first read is the baseline: nothing shows.
        assert_eq!(watch.observe(&swift), None);
        // The same model again: nothing shows.
        assert_eq!(watch.observe(&swift), None);
        // Off and on with the same model: the watch only sees up reads, so
        // observing the same model once more shows nothing.
        assert_eq!(watch.observe(&swift), None);
        // The change to Libre: the notice, once.
        assert_eq!(
            watch.observe(&libre),
            Some("Model changed: Libre, 1 card, 131K context (was Swift, 2 cards, 262K context).".into())
        );
        // Observing Libre again: it is now the baseline, nothing shows.
        assert_eq!(watch.observe(&libre), None);

        // A long conversation adds the second sentence: over the new
        // context's trigger (131072 -> 131072 - 2048 - 21504 = 107520).
        let mut watch = ModelChangeWatch::default();
        watch.observe(&swift);
        let notice = change_notice(&mut watch, &libre, Some(120_000));
        assert_eq!(
            notice,
            Some(
                "Model changed: Libre, 1 card, 131K context (was Swift, 2 cards, 262K context). This conversation will be summarized before its next answer.".into()
            )
        );
        // A short conversation: the base notice, no second sentence.
        let mut watch = ModelChangeWatch::default();
        watch.observe(&swift);
        assert_eq!(
            change_notice(&mut watch, &libre, Some(50_000)),
            Some("Model changed: Libre, 1 card, 131K context (was Swift, 2 cards, 262K context).".into())
        );
        // No conversation sample: the base notice.
        let mut watch = ModelChangeWatch::default();
        watch.observe(&swift);
        assert_eq!(
            change_notice(&mut watch, &libre, None),
            Some("Model changed: Libre, 1 card, 131K context (was Swift, 2 cards, 262K context).".into())
        );
    }

    /// The compaction trigger rule (2026-12-31), the app's copy of
    /// dsh-agent's effective_compact_at with given false.
    #[test]
    fn compact_trigger_follows_the_agent_rule() {
        // A context under the default window: 82 percent of it.
        assert_eq!(compact_trigger(Some(65_536)), 65_536 * 82 / 100);
        // The default window and above: less the reserve and the margin.
        assert_eq!(compact_trigger(Some(131_072)), 131_072 - 2_048 - 21_504);
        assert_eq!(compact_trigger(Some(262_144)), 262_144 - 2_048 - 21_504);
        // No context: the default window's trigger.
        assert_eq!(compact_trigger(None), 131_072 - 2_048 - 21_504);
    }
}