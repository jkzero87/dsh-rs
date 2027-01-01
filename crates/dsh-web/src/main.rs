//! dsh-web CLI (piece W1 + piece W2):
//!   `dsh-web fetch URL [--query TEXT]`
//!   `dsh-web search QUERY [--max N] [--zh "中文查询"]`  (piece W2: search over the chosen
//!   keyless engines; every search runs in both languages — `--zh` runs the English and the
//!   Chinese search at the same time and prints two lists, titled "English" and "Chinese",
//!   each with its own `[web_search]` line; the English list shows at most `--max` results,
//!   the Chinese list at most 5, so the output does not double)
//!
//! stdout: the focused text and the `[web_fetch]` render line (fetch), or numbered results and the
//! `[web_search]` last line (search): `[web_search] engines used, engines failed and why, time`.
//! A search with no `--zh` and a query that carries no Chinese text does not run: exit 2 and one
//! line on stderr that asks for the Chinese query. A query that carries Chinese text and no flag
//! searches as before.
//! stderr: one clear line on failure. fetch exits: 0 ok, 1 network/HTTP, 2 bad args, 3 body not text.
//! search exits: 0 ok, 1 every engine failed, 2 bad args (also no language asked), 4 engines
//! answered but found nothing.
//! With `--zh` the rule covers both runs: 0 when at least one language has results; the
//! failed language's list is replaced by one line that says why it failed.
//!
//! Transport mirrors the local fetch provider (web-fetch-http): http/https only, no credentials,
//! URL ≤ 2048 chars, same-origin redirects ≤ 5 hops, 20 s total budget across hops (fetch),
//! 10 MiB body cap, Content-Type classification and charset decoding with WHATWG labels.
//!
//! For search, the first two engines (keenable, exa) run at the same time (6 s each); if one
//! of them fails or is empty, the next engines in the frozen order (bing-rss, then parallel)
//! are asked one at a time until two engines have results or the list ends. The whole search
//! is bounded by a 10 s total budget.
//!
//! With `--zh`, the Chinese half runs keenable, exa and the keyless Chinese site searches
//! (csdn, juejin) at the same time; its list leaves out the pages the English list shows,
//! drops a csdn or juejin page no query term supports, and orders the list by how many
//! terms match (Chinese pages first on a tie).

use std::io::Read;
use std::process::ExitCode;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use url::Url;

use dsh_web::search::{
    cap_chars, has_cjk, matched_terms, merge_results, normalize_url, term_has_latin, Engine,
    WebResult, ZH_ENGINES,
};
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
        Command::Search { query, max_results, skip, zh } => {
            // The language gate runs before any engine: a search with no `--zh` runs only
            // when the query carries Chinese text; anything else does not run — the caller
            // must ask for the Chinese query.
            language_gate(&zh, &query)?;
            match zh {
                Some(zh) => search_bilingual(&query, &zh, max_results, skip),
                None => search_cmd(&query, max_results, skip),
            }
        }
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
/// The Chinese list of a `--zh` search shows at most this many results, so the output does
/// not double; `--max` still lowers both lists.
const ZH_MAX_RESULTS: usize = 5;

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

/// One language's search: the engines it asked, the lists that answered (each with the
/// engine that answered it), the time.
struct LangRun {
    outcomes: Vec<EngineOutcome>,
    lists: Vec<Vec<WebResult>>,
    /// The engine of each list in `lists` (parallel index).
    list_engines: Vec<Engine>,
    elapsed: Duration,
}

/// Why a language's search has no list: the reason the single search would end with.
fn lang_failure(run: &LangRun) -> &'static str {
    if run.outcomes.iter().any(|o| o.responded) {
        "engines answered but found nothing"
    } else {
        "every engine failed"
    }
}

/// One language's search: phase 1 asks the given engines at the same time, phase 2
/// walks the given fallback order until two lists answer. `fetch` is the transport
/// seam: the live search passes [`fetch_engine`], the offline tests pass fake answers.
fn gather(
    query: &str,
    max_results: usize,
    skip: Option<Engine>,
    fetch: &(dyn Fn(Engine, &str, &str, usize, Instant) -> EngineOutcome + Sync),
    phase1: &[Engine],
    phase2: &[Engine],
) -> LangRun {
    let started = Instant::now();
    let deadline = started + TOTAL_TIMEOUT;
    let session_id = session_id();
    // A `&str` of the session id: Copy, so the phase-1 closures borrow it instead of moving.
    let sid: &str = &session_id;

    // Phase 1: the given engines at the same time, unless skipped.
    let first: Vec<Engine> = phase1
        .iter()
        .copied()
        .filter(|&e| Some(e) != skip)
        .collect();
    let mut outcomes = Vec::with_capacity(first.len());
    std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(first.len());
        for &engine in &first {
            handles.push(s.spawn(move || fetch(engine, query, sid, max_results, deadline)));
        }
        for handle in handles {
            outcomes.push(handle.join().expect("engine thread"));
        }
    });

    let mut lists: Vec<Vec<WebResult>> = Vec::new();
    let mut list_engines: Vec<Engine> = Vec::new();
    for outcome in &outcomes {
        if let Ok(list) = outcome.result.as_ref() {
            lists.push(list.clone());
            list_engines.push(outcome.engine);
        }
    }

    // Phase 2: if fewer than two lists answered, ask the fallback engines one at a time
    // until two engines have results or the list ends.
    if lists.len() < 2 {
        for engine in phase2 {
            if lists.len() >= 2 || started.elapsed() >= TOTAL_TIMEOUT {
                break;
            }
            if Some(*engine) == skip {
                continue;
            }
            let outcome = fetch(*engine, query, sid, max_results, deadline);
            if let Ok(list) = outcome.result.as_ref()
                && !list.is_empty()
            {
                lists.push(list.clone());
                list_engines.push(outcome.engine);
            }
            outcomes.push(outcome);
        }
    }

    LangRun {
        outcomes,
        lists,
        list_engines,
        elapsed: started.elapsed(),
    }
}

/// The English half's engines, frozen (piece W2): keenable + exa at once, then bing-rss, parallel.
const EN_PHASE1: [Engine; 2] = [Engine::Keenable, Engine::Exa];
const EN_PHASE2: [Engine; 2] = [Engine::BingRss, Engine::Parallel];

fn search_cmd(query: &str, max_results: usize, skip: Option<Engine>) -> Result<(), Fail> {
    let max_results = max_results.min(MAX_RESULTS_CAP);
    let run = gather(query, max_results, skip, &fetch_engine, &EN_PHASE1, &EN_PHASE2);

    print!("{}", render_search(&run, max_results));
    if !run.lists.is_empty() {
        return Ok(());
    }
    let any_responded = run.outcomes.iter().any(|o| o.responded);
    if any_responded {
        // engines answered (2xx) but found nothing: exit 4
        Err((4, "engines answered but found nothing".to_string()))
    } else {
        // every engine failed: exit 1
        Err((1, "every engine failed".to_string()))
    }
}

/// The one stderr line a search with no `--zh` gets when the query carries no Chinese text:
/// nothing runs; the caller must add the Chinese query — every search runs in both languages.
const LANG_REQUIRED: &str =
    "add --zh \"the same question in Chinese\": every search runs in both languages";

/// The language gate, before any engine is asked: a search with `--zh` runs both languages;
/// a search without `--zh` runs only when the query carries Chinese text; anything else
/// exits 2 with [`LANG_REQUIRED`].
fn language_gate(zh: &Option<String>, query: &str) -> Result<(), Fail> {
    if zh.is_some() || has_cjk(query) {
        Ok(())
    } else {
        Err((2, LANG_REQUIRED.to_string()))
    }
}

/// The whole stdout of a plain search (a Chinese query with no flag), as text: the
/// numbered list — when the engines answered with results — and the `[web_search]` line last,
/// whether the search answered or failed.
fn render_search(run: &LangRun, max_results: usize) -> String {
    let mut out = String::new();
    if !run.lists.is_empty() {
        let merged = merge_results(&run.lists);
        let shown = merged.into_iter().take(max_results).collect::<Vec<_>>();
        out.push_str(&results_text(&shown));
    }
    out.push_str(&last_line_text(&run.outcomes, run.elapsed));
    out
}

/// The two-language search (`--zh`): both searches run at the same time, each with its own
/// 10 s budget; the two lists print one after the other, titled "English" and "Chinese",
/// each with its own `[web_search]` line. A language that failed prints its
/// `[web_search]` line plus one line that says why.
fn search_bilingual(
    query_en: &str,
    query_zh: &str,
    max_results: usize,
    skip: Option<Engine>,
) -> Result<(), Fail> {
    let max_results = max_results.min(MAX_RESULTS_CAP);
    // The Chinese half adds the keyless Chinese site searches (csdn, juejin) to the same
    // first-two engines; all four run at the same time, and there is no fallback phase.
    let zh_phase1: Vec<Engine> = [Engine::Keenable, Engine::Exa]
        .into_iter()
        .chain(ZH_ENGINES.into_iter())
        .collect();
    let (en, zh) = std::thread::scope(|s| {
        let en = s.spawn(|| gather(query_en, max_results, skip, &fetch_engine, &EN_PHASE1, &EN_PHASE2));
        let zh = s.spawn(|| gather(query_zh, max_results, skip, &fetch_engine, &zh_phase1, &[]));
        (
            en.join().expect("english search thread"),
            zh.join().expect("chinese search thread"),
        )
    });
    print!("{}", render_bilingual(&en, &zh, query_zh, max_results));
    if !en.lists.is_empty() || !zh.lists.is_empty() {
        return Ok(());
    }
    let any_responded = en
        .outcomes
        .iter()
        .chain(zh.outcomes.iter())
        .any(|o| o.responded);
    if any_responded {
        // engines answered (2xx) but found nothing, in both languages: exit 4
        Err((4, "engines answered but found nothing".to_string()))
    } else {
        // every engine failed, in both languages: exit 1
        Err((1, "every engine failed".to_string()))
    }
}

/// The whole stdout of a `--zh` search, as text: the tests check it without a terminal.
/// The Chinese list leaves out every page the English list shows, drops the csdn and juejin
/// pages no query term supports, orders the list by how many terms match, and stops at
/// `ZH_MAX_RESULTS` — `--max` still lowers both lists.
fn render_bilingual(en: &LangRun, zh: &LangRun, query_zh: &str, max_results: usize) -> String {
    let mut out = render_lang("English", en, max_results);
    out.push('\n');
    out.push_str(&render_lang_zh("Chinese", zh, en, query_zh, max_results.min(ZH_MAX_RESULTS)));
    out
}

/// The normalized URLs of the pages the English list shows: the Chinese list drops them.
fn en_shown_urls(en: &LangRun, max_results: usize) -> std::collections::HashSet<String> {
    merge_results(&en.lists)
        .into_iter()
        .take(max_results)
        .filter_map(|m| normalize_url(&m.url))
        .collect()
}

/// The Chinese list: merged, minus the pages the English list shows, minus the csdn and
/// juejin pages no query term supports (the keenable and exa pages stay: they rank by
/// meaning), ordered by how many terms match (most first; on a tie the pages with Chinese
/// text go first, then the merged order), at most `max_results` — few when few remain,
/// never filled. Returns the shown pages and how many the term filter dropped.
fn zh_list(
    zh: &LangRun,
    query_zh: &str,
    exclude: &std::collections::HashSet<String>,
    max_results: usize,
) -> (Vec<dsh_web::search::MergedResult>, usize) {
    let terms: Vec<String> = query_zh.split_whitespace().map(String::from).collect();
    let latin: Vec<String> = terms.iter().filter(|t| term_has_latin(t)).cloned().collect();
    // The pages the Chinese site searches gave, and the ones keenable and exa gave.
    let mut site_urls = std::collections::HashSet::new();
    let mut general_urls = std::collections::HashSet::new();
    for (list, engine) in zh.lists.iter().zip(zh.list_engines.iter()) {
        let target = match engine {
            Engine::Csdn | Engine::Juejin => &mut site_urls,
            _ => &mut general_urls,
        };
        for item in list {
            if let Some(key) = normalize_url(&item.url) {
                target.insert(key);
            }
        }
    }
    let merged = merge_results(&zh.lists);
    struct Candidate {
        m: dsh_web::search::MergedResult,
        matches: usize,
        zh: bool,
    }
    let mut kept = Vec::new();
    let mut dropped = 0;
    for m in merged {
        let key = normalize_url(&m.url).unwrap_or_default();
        if exclude.contains(&key) {
            continue;
        }
        let title = m.title.as_deref();
        let snippet = m.snippet.as_deref();
        let matches = matched_terms(title, snippet, &terms);
        let site_only = site_urls.contains(&key) && !general_urls.contains(&key);
        if site_only {
            // kept only when it matches a term with Latin letters; with no such term in
            // the query, when it matches at least one term
            let ok = if latin.is_empty() {
                matches > 0
            } else {
                matched_terms(title, snippet, &latin) > 0
            };
            if !ok {
                dropped += 1;
                continue;
            }
        }
        let is_zh = title.is_some_and(has_cjk) || snippet.is_some_and(has_cjk);
        kept.push(Candidate { m, matches, zh: is_zh });
    }
    // stable: equal keys keep the merged order
    kept.sort_by(|a, b| b.matches.cmp(&a.matches).then(b.zh.cmp(&a.zh)));
    let shown = kept.into_iter().take(max_results).map(|c| c.m).collect();
    (shown, dropped)
}

/// One language's block, Chinese version: the list goes through [`zh_list`], the rest is
/// [`render_lang`]; when the term filter dropped pages, the `[web_search]` line says how
/// many.
fn render_lang_zh(title: &str, run: &LangRun, en: &LangRun, query_zh: &str, max_results: usize) -> String {
    let mut out = format!("{title}\n");
    let mut dropped = 0;
    if run.lists.is_empty() {
        out.push_str(&format!("{title} search failed: {}\n", lang_failure(run)));
    } else {
        let (shown, n) = zh_list(run, query_zh, &en_shown_urls(en, max_results), max_results);
        dropped = n;
        out.push_str(&results_text(&shown));
    }
    let line = last_line_text(&run.outcomes, run.elapsed);
    let line = if dropped > 0 {
        format!("{}; dropped as unrelated: {dropped}\n", line.trim_end_matches('\n'))
    } else {
        line
    };
    out.push_str(&line);
    out
}

/// One language's block: its title, its numbered list — or the one line that says why a
/// failed search has none — and its own `[web_search]` line.
fn render_lang(title: &str, run: &LangRun, max_results: usize) -> String {
    let mut out = format!("{title}\n");
    if run.lists.is_empty() {
        out.push_str(&format!("{title} search failed: {}\n", lang_failure(run)));
    } else {
        let merged = merge_results(&run.lists);
        let shown = merged.into_iter().take(max_results).collect::<Vec<_>>();
        out.push_str(&results_text(&shown));
    }
    out.push_str(&last_line_text(&run.outcomes, run.elapsed));
    out
}

fn results_text(shown: &[dsh_web::search::MergedResult]) -> String {
    let mut out = String::new();
    for (i, item) in shown.iter().enumerate() {
        out.push_str(&format!(
            "{}. {}\n   {}\n",
            i + 1,
            item.title.as_deref().unwrap_or("(no title)"),
            item.url
        ));
        if let Some(snippet) = item.snippet.as_deref() {
            out.push_str(&format!("   {}\n", cap_chars(snippet, 200)));
        }
        out.push('\n');
    }
    out
}

fn last_line_text(outcomes: &[EngineOutcome], elapsed: Duration) -> String {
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
    format!(
        "[web_search] engines used: {}; engines failed: {}; time: {:.2}s\n",
        if used.is_empty() { "none".to_string() } else { used.join(", ") },
        if failed.is_empty() { "none".to_string() } else { failed.join(", ") },
        elapsed.as_secs_f64()
    )
}

/// A parsed invocation.
enum Command {
    Fetch { url: String, query: Option<String> },
    Search { query: String, max_results: usize, skip: Option<Engine>, zh: Option<String> },
}

/// `dsh-web fetch URL [--query TEXT]` / `dsh-web search QUERY [--max N] [--zh "中文查询"]` —
/// anything else is a usage error (exit 2).
fn parse_args(args: &[String]) -> Result<Command, Fail> {
    let usage = "usage: dsh-web fetch URL [--query TEXT] | dsh-web search QUERY [--max N] [--zh \"中文查询\"]";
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
            let mut zh: Option<String> = None;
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
                } else if args[i] == "--zh" {
                    if i + 1 >= args.len() {
                        return Err((2, "--zh requires a value".to_string()));
                    }
                    zh = Some(args[i + 1].clone());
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
            Ok(Command::Search { query, max_results, skip, zh })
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(engine: Engine, results: Vec<WebResult>) -> EngineOutcome {
        EngineOutcome { engine, result: Ok(results), responded: true }
    }

    fn bad(engine: Engine, why: &str) -> EngineOutcome {
        EngineOutcome { engine, result: Err(why.to_string()), responded: false }
    }

    fn res(title: &str, url: &str) -> WebResult {
        WebResult { title: Some(title.to_string()), url: url.to_string(), snippet: None }
    }

    /// Fake engine answers: one language run with one result, one language run with none.
    fn english_run() -> LangRun {
        LangRun {
            outcomes: vec![ok(Engine::Keenable, vec![res("English page", "https://en.example/a")])],
            lists: vec![vec![res("English page", "https://en.example/a")]],
            list_engines: vec![Engine::Keenable],
            elapsed: Duration::from_secs(1),
        }
    }

    fn chinese_run() -> LangRun {
        LangRun {
            outcomes: vec![ok(Engine::Exa, vec![res("中文页面", "https://zh.example/b")])],
            lists: vec![vec![res("中文页面", "https://zh.example/b")]],
            list_engines: vec![Engine::Exa],
            elapsed: Duration::from_millis(500),
        }
    }

    #[test]
    fn zh_prints_both_lists_with_their_own_web_search_line() {
        let text = render_bilingual(&english_run(), &chinese_run(), "查询", 8);
        assert_eq!(
            text,
            "English\n\
             1. English page\n\
             \x20  https://en.example/a\n\
             \n\
             [web_search] engines used: keenable; engines failed: none; time: 1.00s\n\
             \n\
             Chinese\n\
             1. 中文页面\n\
             \x20  https://zh.example/b\n\
             \n\
             [web_search] engines used: exa; engines failed: none; time: 0.50s\n"
        );
    }

    #[test]
    fn no_zh_without_chinese_exits_2_and_runs_no_engine() {
        // the gate decides before any engine runs: a non-Chinese query with no --zh
        // exits 2 with the one line that asks for the Chinese query
        let query = "gpui wayland paste".to_string();
        let err = language_gate(&None, &query).unwrap_err();
        assert_eq!(err.0, 2);
        assert_eq!(
            err.1,
            "add --zh \"the same question in Chinese\": every search runs in both languages"
        );
        // with --zh the gate passes, whatever the query carries
        assert!(language_gate(&Some("查询".to_string()), &query).is_ok());
    }

    #[test]
    fn a_chinese_query_alone_still_runs_the_plain_search() {
        // a Chinese query with no flag passes the gate and searches
        assert!(language_gate(&None, &"gpui 粘贴 无效".to_string()).is_ok());
        // the plain search prints the numbered list, then the [web_search] line last
        let text = render_search(&chinese_run(), 8);
        assert!(text.starts_with("1. 中文页面\n   https://zh.example/b\n"), "{text}");
        assert!(
            text.ends_with("[web_search] engines used: exa; engines failed: none; time: 0.50s\n"),
            "{text}"
        );
    }

    #[test]
    fn en_is_an_unknown_flag_and_zh_still_parses() {
        fn args(parts: &[&str]) -> Vec<String> {
            parts.iter().map(|s| s.to_string()).collect()
        }
        let ok = parse_args(&args(&["search", "rust", "--zh", "中文"])).expect("--zh parses");
        assert!(matches!(ok, Command::Search { zh: Some(_), .. }));
        let en = match parse_args(&args(&["search", "rust", "--en"])) {
            Err(e) => e,
            Ok(_) => panic!("--en is an unknown flag now"),
        };
        assert_eq!(en.0, 2);
        assert!(en.1.contains("--en"), "{}", en.1);
    }

    #[test]
    fn the_chinese_list_stops_at_five_results() {
        // six Chinese pages, --max 8: the Chinese list shows 5; --max 3 lowers both
        let six = LangRun {
            outcomes: vec![],
            lists: vec![vec![
                res("页面一", "https://zh.example/1"),
                res("页面二", "https://zh.example/2"),
                res("页面三", "https://zh.example/3"),
                res("页面四", "https://zh.example/4"),
                res("页面五", "https://zh.example/5"),
                res("页面六", "https://zh.example/6"),
            ]],
            list_engines: vec![Engine::Exa],
            elapsed: Duration::from_millis(400),
        };
        let text = render_bilingual(&english_run(), &six, "页面", 8);
        let chinese = text.split_once("Chinese\n").expect("Chinese block").1;
        let numbered = chinese.lines().filter(|l| l.starts_with(|c: char| c.is_ascii_digit())).count();
        assert_eq!(numbered, 5, "{text}");
        let text3 = render_bilingual(&english_run(), &six, "页面", 3);
        let chinese3 = text3.split_once("Chinese\n").expect("Chinese block").1;
        let numbered3 = chinese3.lines().filter(|l| l.starts_with(|c: char| c.is_ascii_digit())).count();
        assert_eq!(numbered3, 3, "{text3}");
    }

    #[test]
    fn zh_one_language_failing_still_prints_the_other() {
        let failed = LangRun {
            outcomes: vec![bad(Engine::Keenable, "HTTP 503"), bad(Engine::Exa, "HTTP 503")],
            lists: vec![],
            list_engines: vec![],
            elapsed: Duration::from_millis(900),
        };
        let text = render_bilingual(&english_run(), &failed, "查询", 8);
        // the English list is still printed, with its own [web_search] line …
        assert!(
            text.contains("English\n1. English page\n   https://en.example/a\n\n[web_search] engines used: keenable; engines failed: none; time: 1.00s"),
            "{text}"
        );
        // … and the Chinese failure is said: the line, then the reason.
        assert!(
            text.contains("Chinese\nChinese search failed: every engine failed\n[web_search] engines used: none; engines failed: keenable (HTTP 503), exa (HTTP 503); time: 0.90s\n"),
            "{text}"
        );
    }

    /// A Chinese run whose list carries one non-Chinese page first, one Chinese page second.
    fn chinese_mixed_run() -> LangRun {
        LangRun {
            outcomes: vec![],
            lists: vec![vec![
                res("English page in the zh run", "https://zh.example/e"),
                res("中文页面", "https://zh.example/b"),
            ]],
            list_engines: vec![Engine::Exa],
            elapsed: Duration::from_millis(400),
        }
    }

    #[test]
    fn zh_list_puts_chinese_pages_first() {
        // query "页面": 中文页面 matches it (1 term), the English page does not (0);
        // the page with more matching terms goes first.
        let en = english_run();
        let (shown, dropped) = zh_list(&chinese_mixed_run(), "页面", &en_shown_urls(&en, 8), 8);
        let urls: Vec<_> = shown.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls, ["https://zh.example/b", "https://zh.example/e"]);
        assert_eq!(dropped, 0);
    }

    #[test]
    fn zh_list_drops_pages_the_english_list_shows() {
        // english_run() shows https://en.example/a; the zh list carries the same page
        // (www + trailing slash: one normalized URL) and one Chinese page.
        let zh = LangRun {
            outcomes: vec![],
            lists: vec![vec![
                res("Dup", "https://www.en.example/a/"),
                res("中文页面", "https://zh.example/b"),
            ]],
            list_engines: vec![Engine::Exa],
            elapsed: Duration::from_millis(400),
        };
        let (shown, dropped) = zh_list(&zh, "中文", &en_shown_urls(&english_run(), 8), 8);
        let urls: Vec<_> = shown.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls, ["https://zh.example/b"]);
        assert_eq!(dropped, 0);
    }

    #[test]
    fn zh_failed_new_engine_still_shows_the_others_and_the_line_says_it() {
        // csdn (a new Chinese engine) fails; exa answers with a Chinese page: the list
        // still prints, and the [web_search] line names csdn as failed.
        let zh = LangRun {
            outcomes: vec![
                ok(Engine::Exa, vec![res("中文页面", "https://zh.example/b")]),
                bad(Engine::Csdn, "HTTP 403"),
            ],
            lists: vec![vec![res("中文页面", "https://zh.example/b")]],
            list_engines: vec![Engine::Exa],
            elapsed: Duration::from_millis(800),
        };
        let text = render_bilingual(&english_run(), &zh, "中文", 8);
        assert!(text.contains("Chinese\n1. 中文页面\n   https://zh.example/b"), "{text}");
        assert!(text.contains("engines failed: csdn (HTTP 403)"), "{text}");
    }

    #[test]
    fn zh_found_nothing_is_its_own_failure() {
        let empty = LangRun {
            outcomes: vec![ok(Engine::Keenable, vec![])],
            lists: vec![],
            list_engines: vec![],
            elapsed: Duration::from_millis(300),
        };
        let text = render_bilingual(&english_run(), &empty, "查询", 8);
        assert!(text.contains("Chinese search failed: engines answered but found nothing"), "{text}");
        assert!(text.contains("English\n1. English page"), "{text}");
    }

    // -----------------------------------------------------------------------
    // The query-term rule: a csdn or juejin page stays only when a query term
    // supports it; the list is ordered by how many terms match.
    // -----------------------------------------------------------------------

    const Q1: &str = "gpui wayland 剪贴板 粘贴 无效";

    /// A Chinese run of the q1 shape: a csdn page that matches only the Chinese term
    /// 粘贴 (filler), a juejin page that matches gpui + wayland, and a keenable page
    /// that matches nothing at all.
    fn q1_mixed_run() -> LangRun {
        LangRun {
            outcomes: vec![],
            lists: vec![
                vec![res("Vue 实现粘贴复制功能", "https://csdn.example/vue")],
                vec![res("wayland 下 gpui 粘贴无效", "https://juejin.example/gpui")],
                vec![res("普通页面", "https://en.example/c")],
            ],
            list_engines: vec![Engine::Csdn, Engine::Juejin, Engine::Keenable],
            elapsed: Duration::from_millis(400),
        }
    }

    #[test]
    fn zh_list_drops_a_site_page_with_no_latin_term_of_the_query() {
        let en = english_run();
        let (shown, dropped) = zh_list(&q1_mixed_run(), Q1, &en_shown_urls(&en, 8), 8);
        let urls: Vec<_> = shown.iter().map(|m| m.url.as_str()).collect();
        // the csdn filler (no Latin term) is dropped; the keenable page stays whatever
        // it is; the juejin page (4 matching terms) goes first
        assert_eq!(urls, ["https://juejin.example/gpui", "https://en.example/c"]);
        assert_eq!(dropped, 1);
    }

    #[test]
    fn zh_line_says_how_many_pages_the_filter_dropped() {
        let text = render_bilingual(&english_run(), &q1_mixed_run(), Q1, 8);
        assert!(text.contains("dropped as unrelated: 1"), "{text}");
        // a run that drops nothing keeps the line as it was
        let text2 = render_bilingual(&english_run(), &chinese_run(), "中文", 8);
        assert!(!text2.contains("dropped as unrelated"), "{text2}");
    }

    #[test]
    fn zh_list_puts_more_matching_terms_first_even_in_english() {
        // "GPUI Wayland paste fix" matches 2 terms, "中文剪贴板工具" matches 1:
        // the English page goes first even though the other has Chinese text.
        let zh = LangRun {
            outcomes: vec![],
            lists: vec![
                vec![res("GPUI Wayland paste fix", "https://csdn.example/g")],
                vec![res("中文剪贴板工具", "https://zh.example/c")],
            ],
            list_engines: vec![Engine::Csdn, Engine::Exa],
            elapsed: Duration::from_millis(400),
        };
        let (shown, dropped) = zh_list(&zh, "gpui wayland 剪贴板", &std::collections::HashSet::new(), 8);
        let urls: Vec<_> = shown.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls, ["https://csdn.example/g", "https://zh.example/c"]);
        assert_eq!(dropped, 0);
    }

    #[test]
    fn zh_list_tie_puts_chinese_pages_first() {
        // both pages match "gpui wayland" (2 terms): the Chinese page goes first,
        // even though the English page came first in the merged order.
        let zh = LangRun {
            outcomes: vec![],
            lists: vec![vec![
                res("gpui wayland", "https://en.example/e"),
                res("gpui wayland 指南", "https://zh.example/c"),
            ]],
            list_engines: vec![Engine::Exa],
            elapsed: Duration::from_millis(400),
        };
        let (shown, dropped) = zh_list(&zh, "gpui wayland", &std::collections::HashSet::new(), 8);
        let urls: Vec<_> = shown.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls, ["https://zh.example/c", "https://en.example/e"]);
        assert_eq!(dropped, 0);
    }

    #[test]
    fn zh_list_with_only_chinese_terms_keeps_site_pages_matching_one_term() {
        // no Latin term in the query: a site page stays only when it matches at
        // least one term.
        let zh = LangRun {
            outcomes: vec![],
            lists: vec![
                vec![res("剪贴板工具大全", "https://csdn.example/a")],
                vec![res("完全无关的页面", "https://juejin.example/b")],
            ],
            list_engines: vec![Engine::Csdn, Engine::Juejin],
            elapsed: Duration::from_millis(400),
        };
        let (shown, dropped) = zh_list(&zh, "剪贴板 粘贴 无效", &std::collections::HashSet::new(), 8);
        let urls: Vec<_> = shown.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls, ["https://csdn.example/a"]);
        assert_eq!(dropped, 1);
    }
}
