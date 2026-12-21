//! dsh-web CLI (piece W1 + piece W2):
//!   `dsh-web fetch URL [--query TEXT]`
//!   `dsh-web search QUERY [--max N]`  (piece W2: search over the chosen keyless engines)
//!
//! stdout: the focused text and the `[web_fetch]` render line (fetch), or numbered results and the
//! `[web_search]` last line (search): `[web_search] engines used, engines failed and why, time`.
//! stderr: one clear line on failure. fetch exits: 0 ok, 1 network/HTTP, 2 bad args, 3 body not text.
//! search exits: 0 ok, 1 every engine failed, 2 bad args, 4 engines answered but found nothing.
//!
//! Transport mirrors the local fetch provider (web-fetch-http): http/https only, no credentials,
//! URL ≤ 2048 chars, same-origin redirects ≤ 5 hops, 20 s total budget across hops (fetch),
//! 10 MiB body cap, Content-Type classification and charset decoding with WHATWG labels.
//!
//! For search, the first two engines (keenable, exa) run at the same time (6 s each); if one
//! of them fails or is empty, the next engines in the frozen order (bing-rss, then parallel)
//! are asked one at a time until two engines have results or the list ends. The whole search
//! is bounded by a 10 s total budget.

use std::io::Read;
use std::process::ExitCode;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use url::Url;

use dsh_web::search::{cap_chars, merge_results, Engine, WebResult};
use dsh_web::Mode;

type Resp = ureq::http::Response<ureq::Body>;

/// (exit code, message): fetch — 1 network/HTTP, 2 bad args, 3 body not text; search — 1 every engine failed, 2 wrong args, 4 answered but found nothing.
type Fail = (u8, String);

const MAX_URL_LEN: usize = 2048;
const MAX_REDIRECTS: usize = 5;
const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
const USER_AGENT: &str = "deepseek-harness/0.0.1 (+https://github.com/deepseek-ai)";
const ACCEPT: &str = "text/html,application/xhtml+xml,text/*;q=0.9,application/json;q=0.8";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, msg)) => {
            eprintln!("dsh-web: {msg}");
            ExitCode::from(code)
        }
    }
}

fn run() -> Result<(), Fail> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args)? {
        Command::Fetch { url, query } => fetch_cmd(&url, query),
        Command::Search { query, max_results, skip } => search_cmd(&query, max_results, skip),
    }
}

fn fetch_cmd(url_arg: &str, query: Option<String>) -> Result<(), Fail> {
    let start = Url::parse(url_arg)
        .map_err(|e| (2, format!("invalid URL \"{url_arg}\": {e}")))?;
    check_url_policy(&start)?;

    let deadline = Instant::now() + TIMEOUT;
    let (resp, final_url) = fetch(&start, deadline)?;

    let status = resp.status().as_u16();
    let content_type = header_str(&resp, "content-type");
    let kind = classify(content_type.as_deref()).ok_or_else(|| {
        (
            3,
            format!(
                "unsupported content type \"{}\"",
                content_type.as_deref().unwrap_or("unknown")
            ),
        )
    })?;
    let bytes = read_body(resp)?;
    let charset = parse_charset(content_type.as_deref());
    let text = decode_body(&bytes, charset.as_deref()).ok_or_else(|| {
        (
            3,
            format!(
                "unsupported charset \"{}\"",
                charset.as_deref().unwrap_or("")
            ),
        )
    })?;

    let mut focused = dsh_web::process_body(kind, &text, query.as_deref());
    // The 2026-12-21 audit: a GitHub API fetch returned 99,560 characters,
    // because raw JSON was only cut at the 800,000-character source cap.
    // Raw mode is cut like a page: 10,500 characters at a character
    // boundary, then the marker line.
    if focused.mode == Mode::Raw {
        focused.text = cut_raw_json(&focused.text);
    }
    print!(
        "{}\n\n[web_fetch] {} — HTTP {} — secciones omitidas: {} de {}\n",
        focused.text, final_url, status, focused.omitted, focused.total
    );
    Ok(())
}

/// The raw JSON cap: 10,500 characters (the 2026-12-21 audit), then the
/// marker line that tells the caller to ask for a narrower URL.
const RAW_JSON_MAX_CHARS: usize = 10_500;
const RAW_JSON_MARKER: &str = "[... JSON cut at 10500 characters; ask for a narrower URL]";

/// Cuts raw JSON text to [`RAW_JSON_MAX_CHARS`] characters — at a character
/// boundary, never inside a character — and appends [`RAW_JSON_MARKER`] as
/// its own line. Text that fits passes through unchanged.
fn cut_raw_json(text: &str) -> String {
    let mut chars = text.chars();
    let kept: String = (&mut chars).take(RAW_JSON_MAX_CHARS).collect();
    if chars.next().is_none() {
        return kept;
    }
    format!("{kept}\n{RAW_JSON_MARKER}")
}

// ---------------------------------------------------------------------------
// dsh-web search (piece W2)
// ---------------------------------------------------------------------------

const SEARCH_TIMEOUT: Duration = Duration::from_secs(6);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESULTS_CAP: usize = 20;

/// One engine's answer.
struct EngineOutcome {
    engine: Engine,
    /// Ok(list) — answered with an HTTP 2xx and produced a parseable list;
    /// Err(why) — answered nothing usable.
    result: Result<Vec<WebResult>, String>,
    /// Did the engine answer with an HTTP 2xx?
    responded: bool,
}

fn session_id() -> String {
    Engine::session_id()
}

/// Per-call budget: at most SEARCH_TIMEOUT, and bounded by the 10 s total budget.
fn call_timeout(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() { None } else { Some(remaining.min(SEARCH_TIMEOUT)) }
}

fn fetch_engine(
    engine: Engine,
    query: &str,
    session_id: &str,
    max_results: usize,
    deadline: Instant,
) -> EngineOutcome {
    let Some(timeout) = call_timeout(deadline) else {
        return EngineOutcome {
            engine,
            result: Err("total time limit (10 s)".to_string()),
            responded: false,
        };
    };
    let req = engine.request(query, session_id, max_results);
    let agent = ureq::Agent::from(
        ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .max_redirects(0)
            .user_agent(if engine == Engine::Parallel {
                "dsh-free-search (+https://github.com/DDDMUC/dsh-free-search)"
            } else {
                "deepseek-harness/0.0.1 (+https://github.com/deepseek-ai)"
            })
            .build(),
    );
    let send = match req.method {
        "GET" => {
            let mut r = agent.get(&req.url);
            for (name, value) in &req.headers {
                r = r.header(*name, value.as_str());
            }
            r.call()
        }
        _ => {
            let mut r = agent.post(&req.url);
            for (name, value) in &req.headers {
                r = r.header(*name, value.as_str());
            }
            match &req.body {
                Some(body) => r.send(body),
                None => r.send_empty(),
            }
        }
    };
    let mut resp = match send {
        Ok(resp) => resp,
        Err(e) => {
            return EngineOutcome {
                engine,
                result: Err(format!("{e}")),
                responded: false,
            }
        }
    };
    let status = resp.status().as_u16();
    if !matches!(status, 200..300) {
        return EngineOutcome {
            engine,
            result: Err(format!("HTTP {status}")),
            responded: false,
        };
    }
    let mut reader = resp.body_mut().as_reader();
    let mut buf = Vec::new();
    let read = reader
        .by_ref()
        .take((MAX_BODY_BYTES + 1) as u64)
        .read_to_end(&mut buf);
    if read.is_err() {
        return EngineOutcome {
            engine,
            result: Err("body read failed".to_string()),
            responded: true,
        };
    }
    if buf.len() > MAX_BODY_BYTES {
        buf.truncate(MAX_BODY_BYTES);
    }
    let body = String::from_utf8_lossy(&buf).into_owned();
    EngineOutcome {
        engine,
        result: engine.parse(&body),
        responded: true,
    }
}

/// Run `engines` at the same time; each gets at most SEARCH_TIMEOUT and the 10 s total budget.
fn run_concurrent(
    engines: &[Engine],
    query: &str,
    session_id: &str,
    max_results: usize,
    deadline: Instant,
) -> Vec<EngineOutcome> {
    let mut outcomes = Vec::with_capacity(engines.len());
    std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(engines.len());
        for &engine in engines {
            handles.push(s.spawn(move || fetch_engine(engine, query, session_id, max_results, deadline)));
        }
        for handle in handles {
            outcomes.push(handle.join().expect("engine thread"));
        }
    });
    outcomes
}

fn search_cmd(query: &str, max_results: usize, skip: Option<Engine>) -> Result<(), Fail> {
    let started = Instant::now();
    let deadline = started + TOTAL_TIMEOUT;
    let session_id = session_id();
    let max_results = max_results.min(MAX_RESULTS_CAP);

    // Phase 1: the first two engines at the same time (keenable, exa), unless skipped.
    let first_two: Vec<Engine> = [Engine::Keenable, Engine::Exa]
        .into_iter()
        .filter(|&e| Some(e) != skip)
        .collect();
    let mut outcomes = run_concurrent(&first_two, query, &session_id, max_results, deadline);

    let mut lists: Vec<Vec<WebResult>> = outcomes
        .iter()
        .filter_map(|o| o.result.as_ref().ok().cloned())
        .collect();

    // Phase 2: if one of the first two engines fails or is empty, ask the next engines in the
    // frozen order (bing-rss, then parallel) until two engines have results or the list ends.
    if lists.len() < 2 {
        for engine in [Engine::BingRss, Engine::Parallel] {
            if lists.len() >= 2 || started.elapsed() >= TOTAL_TIMEOUT {
                break;
            }
            if Some(engine) == skip {
                continue;
            }
            let outcome = fetch_engine(engine, query, &session_id, max_results, deadline);
            if let Ok(list) = outcome.result.as_ref()
                && !list.is_empty()
            {
                lists.push(list.clone());
            }
            outcomes.push(outcome);
        }
    }

    let elapsed = started.elapsed();
    if !lists.is_empty() {
        let merged = merge_results(&lists);
        let shown = merged.into_iter().take(max_results).collect::<Vec<_>>();
        print_results(&shown);
        print_last_line(&outcomes, elapsed);
        return Ok(());
    }

    let any_responded = outcomes.iter().any(|o| o.responded);
    print_last_line(&outcomes, elapsed);
    if any_responded {
        // engines answered (2xx) but found nothing: exit 4
        Err((4, "engines answered but found nothing".to_string()))
    } else {
        // every engine failed: exit 1
        Err((1, "every engine failed".to_string()))
    }
}

fn print_results(shown: &[dsh_web::search::MergedResult]) {
    for (i, item) in shown.iter().enumerate() {
        println!("{}. {}", i + 1, item.title.as_deref().unwrap_or("(no title)"));
        println!("   {}", item.url);
        if let Some(snippet) = item.snippet.as_deref() {
            println!("   {}", cap_chars(snippet, 200));
        }
        println!();
    }
}

fn print_last_line(outcomes: &[EngineOutcome], elapsed: Duration) {
    let used: Vec<&str> = outcomes
        .iter()
        .filter(|o| o.result.is_ok())
        .map(|o| o.engine.id())
        .collect();
    let failed: Vec<String> = outcomes
        .iter()
        .filter(|o| o.result.is_err())
        .map(|o| {
            let reason = o.result.as_ref().unwrap_err();
            let reason = reason.chars().take(140).collect::<String>();
            format!("{} ({})", o.engine.id(), reason)
        })
        .collect();
    println!(
        "[web_search] engines used: {}; engines failed: {}; time: {:.2}s",
        if used.is_empty() { "none".to_string() } else { used.join(", ") },
        if failed.is_empty() { "none".to_string() } else { failed.join(", ") },
        elapsed.as_secs_f64()
    );
}

/// A parsed invocation.
enum Command {
    Fetch { url: String, query: Option<String> },
    Search { query: String, max_results: usize, skip: Option<Engine> },
}

/// `dsh-web fetch URL [--query TEXT]` / `dsh-web search QUERY [--max N]` — anything else is a
/// usage error (exit 2).
fn parse_args(args: &[String]) -> Result<Command, Fail> {
    let usage = "usage: dsh-web fetch URL [--query TEXT] | dsh-web search QUERY [--max N]";
    let Some(first) = args.first() else {
        return Err((2, usage.to_string()));
    };
    match first.as_str() {
        "fetch" => {
            if args.len() < 2 {
                return Err((2, format!("missing URL. {usage}")));
            }
            let url = args[1].clone();
            let mut query: Option<String> = None;
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--query" {
                    if i + 1 >= args.len() {
                        return Err((2, "--query requires a value".to_string()));
                    }
                    query = Some(args[i + 1].clone());
                    i += 2;
                } else {
                    return Err((2, format!("unknown argument \"{}\". {usage}", args[i])));
                }
            }
            Ok(Command::Fetch { url, query })
        }
        "search" => {
            let mut query: Option<String> = None;
            let mut max_results: usize = 8;
            // hidden option: --skip ENGINE — leaves an exhausted engine out of a run
            let mut skip: Option<Engine> = None;
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--max" {
                    if i + 1 >= args.len() {
                        return Err((2, "--max requires a value".to_string()));
                    }
                    let value = args[i + 1].parse::<usize>().map_err(|_| {
                        (2, format!("--max value \"{}\" is not an integer", args[i + 1]))
                    })?;
                    if value == 0 || value > 20 {
                        return Err((2, format!("--max must be between 1 and 20 (got {value})")));
                    }
                    max_results = value;
                    i += 2;
                } else if args[i] == "--skip" {
                    if i + 1 >= args.len() {
                        return Err((2, "--skip requires a value".to_string()));
                    }
                    skip = Some(Engine::from_id(&args[i + 1]).ok_or_else(|| {
                        (2, format!("unknown engine \"{}\". {usage}", args[i + 1]))
                    })?);
                    i += 2;
                } else if args[i].starts_with("--") {
                    return Err((2, format!("unknown argument \"{}\". {usage}", args[i])));
                } else {
                    if query.is_some() {
                        return Err((2, format!("unexpected argument \"{}\". {usage}", args[i])));
                    }
                    query = Some(args[i].clone());
                    i += 1;
                }
            }
            let Some(query) = query else {
                return Err((2, format!("missing query. {usage}")));
            };
            Ok(Command::Search { query, max_results, skip })
        }
        _ => Err((2, usage.to_string())),
    }
}

/// The provider's pre-network URL policy: bounded length, http/https only, no credentials.
fn check_url_policy(url: &Url) -> Result<(), Fail> {
    if url.as_str().len() > MAX_URL_LEN {
        return Err((2, format!("URL exceeds the maximum length of {MAX_URL_LEN}")));
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err((
            2,
            format!(
                "unsupported URL scheme \"{}:\" (only http and https are allowed)",
                url.scheme()
            ),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err((2, "credentials in URLs are not allowed".to_string()));
    }
    Ok(())
}

/// GET with the provider's redirect policy: manual, same-origin only, at most MAX_REDIRECTS
/// hops, one total time budget. Returns the final response and the final URL.
fn fetch(start: &Url, deadline: Instant) -> Result<(Resp, String), Fail> {
    let mut current = start.clone();
    let mut redirects = 0usize;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err((1, format!("fetch timed out after {}s", TIMEOUT.as_secs())));
        }
        let agent = ureq::Agent::from(
            ureq::Agent::config_builder()
                .timeout_global(Some(remaining))
                .max_redirects(0)
                .user_agent(USER_AGENT)
                .accept(ACCEPT)
                .build(),
        );
        let resp = agent
            .get(current.as_str())
            .call()
            .map_err(|e| (1, format!("request to {current} failed: {e}")))?;
        let status = resp.status().as_u16();
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok((resp, current.as_str().to_string()));
        }
        if redirects >= MAX_REDIRECTS {
            return Err((1, format!("exceeded the maximum of {MAX_REDIRECTS} redirects")));
        }
        let location = header_str(&resp, "location").ok_or_else(|| {
            (1, format!("redirect response (HTTP {status}) without a Location header"))
        })?;
        let target = current
            .join(&location)
            .map_err(|_| (1, format!("invalid redirect Location \"{location}\"")))?;
        // A refused redirect target surfaces as a fetch error (exit 1), like the provider.
        check_url_policy(&target).map_err(|(_, m)| (1, m))?;
        if !same_origin(&target, &current) {
            return Err((
                1,
                format!(
                    "cross-origin redirect to {} is not followed automatically; retry against that URL directly",
                    target.origin().ascii_serialization()
                ),
            ));
        }
        redirects += 1;
        current = target;
    }
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

fn header_str(resp: &Resp, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Read at most MAX_BODY_BYTES (+1 to detect the cap); the provider truncates past its cap.
fn read_body(resp: Resp) -> Result<Vec<u8>, Fail> {
    let mut body = resp.into_body();
    let mut reader = body.as_reader();
    let mut buf = Vec::new();
    reader
        .by_ref()
        .take((MAX_BODY_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| (1, format!("body read failed: {e}")))?;
    if buf.len() > MAX_BODY_BYTES {
        buf.truncate(MAX_BODY_BYTES);
    }
    Ok(buf)
}

/// classifyContentType: text/html and application/xhtml+xml are html; other text/* plus
/// application/json, application/xml, +json and +xml are text; everything else is unsupported.
fn classify(content_type: Option<&str>) -> Option<&'static str> {
    let mime = content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime == "text/html" || mime == "application/xhtml+xml" {
        Some("html")
    } else if mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/xml"
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
    {
        Some("text")
    } else {
        None
    }
}

/// parseCharset: the lower-cased charset parameter of the Content-Type, JavaScript `\s` included.
fn parse_charset(content_type: Option<&str>) -> Option<String> {
    static CHARSET_RE: LazyLock<Regex> = LazyLock::new(|| {
        let ws = dsh_web::JS_WS_CLASS;
        Regex::new(&format!(r#"(?i);{ws}*charset{ws}*="?([^";]+)"?"#)).expect("charset regex")
    });
    let cap = CHARSET_RE.captures(content_type?)?.get(1)?;
    Some(cap.as_str().trim().to_lowercase())
}

/// Decode with the declared charset (WHATWG label via encoding_rs), defaulting to UTF-8.
/// An unknown label is unsupported (exit 3), like the provider's decoderForCharset.
fn decode_body(bytes: &[u8], charset: Option<&str>) -> Option<String> {
    let label = charset.unwrap_or("utf-8");
    let enc = encoding_rs::Encoding::for_label(label.as_bytes())?;
    let (text, _, _) = enc.decode(bytes);
    Some(text.into_owned())
}
