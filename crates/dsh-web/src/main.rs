//! dsh-web CLI (piece W1): `dsh-web fetch URL [--query TEXT]`.
//!
//! stdout: the focused text, a blank line, and the same `[web_fetch]` render line the plugin
//! produces: `[web_fetch] {final url} — HTTP {status} — secciones omitidas: {omitted} de {total}`.
//! stderr: one clear line on failure. Exits: 0 ok, 1 network/HTTP, 2 bad args, 3 body not text.
//!
//! Transport mirrors the local fetch provider (web-fetch-http): http/https only, no credentials,
//! URL ≤ 2048 chars, same-origin redirects ≤ 5 hops, 20 s total budget across hops, 10 MiB body
//! cap, Content-Type classification and charset decoding with WHATWG labels (encoding_rs).

use std::io::Read;
use std::process::ExitCode;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use url::Url;

type Resp = ureq::http::Response<ureq::Body>;

/// (exit code, message): 1 network/HTTP, 2 bad args, 3 body not text.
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
    let (url_arg, query) = parse_args(&args)?;
    let start = Url::parse(&url_arg)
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

    let focused = dsh_web::process_body(kind, &text, query.as_deref());
    print!(
        "{}\n\n[web_fetch] {} — HTTP {} — secciones omitidas: {} de {}\n",
        focused.text, final_url, status, focused.omitted, focused.total
    );
    Ok(())
}

/// `dsh-web fetch URL [--query TEXT]` — anything else is a usage error (exit 2).
fn parse_args(args: &[String]) -> Result<(String, Option<String>), Fail> {
    let usage = "usage: dsh-web fetch URL [--query TEXT]";
    if args.len() < 2 || args[0] != "fetch" {
        return Err((2, usage.to_string()));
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
    Ok((url, query))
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
