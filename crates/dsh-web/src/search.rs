//! Search result parsing and merging (piece W2).
//!
//! Everything here is offline: parsers take a raw response body and return structured results;
//! the CLI does the network. Blocked, empty, or unrecognizable responses are an error, never a
//! silent empty list. The same three rules the probe applies:
//!  - normalization: host + path, lowercase, no scheme, no www., no query string, no trailing slash;
//!  - one entry per normalized URL after merging (score = sum of 1/(60 + rank), rank 1-based);
//!  - entities decoded in titles and snippets; URL shown exactly as the engine published it.

use std::borrow::Cow;

use regex::Regex;
use serde_json::Value;
use url::Url;

/// One search result.
#[derive(Debug, Clone, PartialEq)]
pub struct WebResult {
    pub title: Option<String>,
    pub url: String,
    pub snippet: Option<String>,
}

// ---------------------------------------------------------------------------
// URL normalization (host + path, no scheme/www/query/final slash)
// ---------------------------------------------------------------------------

pub fn normalize_url(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return None;
    }
    let mut host = u.host_str()?.to_lowercase();
    if let Some(stripped) = host.strip_prefix("www.") {
        host = stripped.to_string();
    }
    let path = u.path().trim_end_matches('/');
    Some(if path.is_empty() { host } else { format!("{host}{path}") })
}

/// Keep the engine's URL exactly as published (http/https only).
pub fn clean_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let u = Url::parse(raw).ok()?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return None;
    }
    Some(u.to_string())
}

// ---------------------------------------------------------------------------
// Entities (named ASCII + numeric, unknown kept as written — same convention as the extraction oracle)
// ---------------------------------------------------------------------------

pub fn decode_entities(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        let before = &rest[..i];
        // scan the entity: &[#xX0-9][a-zA-Z0-9]*;  or  &#...; style
        let after = &rest[i + 1..];
        let entity_end = after.find(';').map(|e| i + 1 + e); // index of ';'
        let Some(semi) = entity_end else {
            out.push_str(before);
            out.push('&');
            rest = &rest[i + 1..];
            continue;
        };
        let entity = &rest[i + 1..semi];
        let replacement = decode_one_entity(entity);
        match replacement {
            Some(rep) => {
                out.push_str(before);
                out.push_str(&rep);
                rest = &rest[semi + 1..];
            }
            None => {
                // unknown or malformed: keep the '&' and re-scan after it
                out.push_str(before);
                out.push('&');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    if out == text {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(out)
    }
}

fn decode_one_entity(entity: &str) -> Option<String> {
    if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        let n = u32::from_str_radix(hex, 16).ok()?;
        char::from_u32(n).map(|c| c.to_string())
    } else if let Some(dec) = entity.strip_prefix('#') {
        let n = dec.parse::<u32>().ok()?;
        char::from_u32(n).map(|c| c.to_string())
    } else {
        match entity {
            "amp" => Some("&".to_string()),
            "lt" => Some("<".to_string()),
            "gt" => Some(">".to_string()),
            "quot" => Some("\"".to_string()),
            "apos" => Some("'".to_string()),
            "nbsp" => Some(" ".to_string()),
            _ => None,
        }
    }
}

/// Trim to at most `max` characters (chars, not bytes).
pub fn cap_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

/// One line, at most 120 characters, whitespace-flattened — for errors that quote the
/// engine's own answer instead of hiding it.
fn one_line_120(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect()
}

/// The engine answered 200 with text we cannot turn into results: the error must carry
/// the first 120 characters of that text (one line).
fn unparseable(engine_label: &str, text: &str) -> String {
    format!("{engine_label} returned no parseable results: {}", one_line_120(text))
}

/// Parsed nothing we can use: call the answer blocked only when the body looks like a
/// block page, otherwise quote what the engine actually said (first 120 characters).
fn blocked_or_unparseable(engine_label: &str, body: &str, text: &str) -> String {
    if looks_blocked(body) {
        format!("blocked page: {engine_label} did not answer")
    } else {
        unparseable(engine_label, text)
    }
}

// ---------------------------------------------------------------------------
// Blocked / empty detection
// ---------------------------------------------------------------------------

/// A block page is one with no parseable results whose body looks like a block page.
/// Checked only after a parse that found nothing, so a result whose text mentions
/// "blocked" is never mistaken for a block.
fn looks_blocked(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("captcha")
        || lower.contains("unlike in the past")
        || lower.contains("bots use")
        || lower.contains("unavailable")
        || lower.contains("blocked")
}

// ---------------------------------------------------------------------------
// bing-rss: GET search?q=…&format=rss — <item><title>/<link>/<description>
// ---------------------------------------------------------------------------

pub fn parse_bing_rss(body: &str) -> Result<Vec<WebResult>, String> {
    if body.trim().is_empty() {
        return Err("Bing returned an empty response".to_string());
    }
    let item_re = Regex::new(r"<item>([\s\S]*?)</item>").unwrap();
    let items = item_re.captures_iter(body).collect::<Vec<_>>();
    if items.is_empty() {
        return Err(if looks_blocked(body) {
            "blocked page: Bing did not answer".to_string()
        } else {
            "Bing returned no results".to_string()
        });
    }
    let title_re = Regex::new(r"<title>([\s\S]*?)</title>").unwrap();
    let link_re = Regex::new(r"<link>([\s\S]*?)</link>").unwrap();
    let desc_re = Regex::new(r"<description>([\s\S]*?)</description>").unwrap();

    let mut out = Vec::new();
    for cap in items {
        let item = cap.get(1).unwrap().as_str();
        let Some(url_m) = link_re.captures(item) else {
            return Err("Bing item had no <link>".to_string());
        };
        let Some(url) = clean_url(decode_entities(url_m.get(1).unwrap().as_str().trim()).as_ref()) else {
            return Err("Bing item had no real URL".to_string());
        };
        let title = title_re
            .captures(item)
            .map(|c| decode_entities(c.get(1).unwrap().as_str().trim()).into_owned())
            .filter(|t| !t.is_empty());
        let snippet = desc_re
            .captures(item)
            .map(|c| decode_entities(c.get(1).unwrap().as_str().trim()).into_owned())
            .filter(|s| !s.is_empty());
        out.push(WebResult { title, url, snippet });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// exa (keyless MCP): SSE stream — one `data:` line with the JSON-RPC envelope
// ---------------------------------------------------------------------------

pub fn parse_exa(body: &str) -> Result<Vec<WebResult>, String> {
    if body.trim().is_empty() {
        return Err("Exa returned an empty response".to_string());
    }
    let envelope = sse_or_json(body).ok_or_else(|| blocked_or_unparseable("Exa", body, body))?;
    if let Some(e) = envelope.get("error") {
        let msg = e.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error");
        return Err(format!("Exa MCP error: {msg}"));
    }
    let content = envelope
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    let text = content
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return Err("Exa returned no results".to_string());
    }
    let re_title = Regex::new(r"(?m)^Title: (.+)$").unwrap();
    let re_url = Regex::new(r"(?m)^URL: (\S+)$").unwrap();

    let mut out = Vec::new();
    for block in split_blocks(&text) {
        let Some(url_m) = re_url.captures(block) else { continue };
        let Some(url) = clean_url(decode_entities(url_m.get(1).unwrap().as_str().trim()).as_ref()) else { continue };
        let title = re_title
            .captures(block)
            .map(|c| decode_entities(c.get(1).unwrap().as_str().trim()).into_owned())
            .filter(|t| !t.is_empty());
        let snippet = block
            .split("\nHighlights:\n")
            .nth(1)
            .map(|s| {
                s.lines()
                    .filter(|l| l.trim().chars().count() > 2 && !l.trim().starts_with("..."))
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .map(|s| decode_entities(&s).into_owned())
            .filter(|s| !s.is_empty());
        out.push(WebResult { title, url, snippet });
    }
    if out.is_empty() {
        return Err(blocked_or_unparseable("Exa", body, &text));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// keenable (keyless MCP): JSON body, one text block per search
// ---------------------------------------------------------------------------

pub fn parse_keenable(body: &str) -> Result<Vec<WebResult>, String> {
    if body.trim().is_empty() {
        return Err("Keenable returned an empty response".to_string());
    }
    let envelope: Value = serde_json::from_str(body)
        .map_err(|_| blocked_or_unparseable("Keenable", body, body))?;
    if let Some(e) = envelope.get("error") {
        let msg = e.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error");
        return Err(format!("Keenable MCP error: {msg}"));
    }
    let content = envelope
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    if let Some(is_error) = envelope.get("result").and_then(|r| r.get("isError")).and_then(|v| v.as_bool())
        && is_error
    {
        let msg = content
            .iter()
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(format!("Keenable MCP error: {}", msg.chars().take(200).collect::<String>()));
    }
    let text = content
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return Err("Keenable returned no results".to_string());
    }
    let re_title = Regex::new(r"(?m)^Title: (.+)$").unwrap();
    let re_url = Regex::new(r"(?m)^URL: (\S+)$").unwrap();

    let mut out = Vec::new();
    for block in split_blocks(&text) {
        let Some(url_m) = re_url.captures(block) else { continue };
        let Some(url) = clean_url(decode_entities(url_m.get(1).unwrap().as_str().trim()).as_ref()) else { continue };
        let title = re_title
            .captures(block)
            .map(|c| decode_entities(c.get(1).unwrap().as_str().trim()).into_owned())
            .filter(|t| !t.is_empty());
        let snippet = block
            .split("\nSnippets:\n")
            .nth(1)
            .map(|s| {
                s.lines()
                    .filter(|l| l.trim().chars().count() > 2)
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .map(|s| decode_entities(&s).into_owned())
            .filter(|s| !s.is_empty());
        out.push(WebResult { title, url, snippet });
    }
    if out.is_empty() {
        return Err(blocked_or_unparseable("Keenable", body, &text));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// parallel (keyless MCP): JSON body, content text is itself a JSON payload
// ---------------------------------------------------------------------------

pub fn parse_parallel(body: &str) -> Result<Vec<WebResult>, String> {
    if body.trim().is_empty() {
        return Err("Parallel returned an empty response".to_string());
    }
    let envelope: Value = serde_json::from_str(body)
        .map_err(|_| blocked_or_unparseable("Parallel", body, body))?;
    if let Some(e) = envelope.get("error") {
        let msg = e.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error");
        return Err(format!("Parallel MCP error: {msg}"));
    }
    let content = envelope
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    let blocks = content
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>();
    let text = blocks.join("\n");
    if text.trim().is_empty() {
        return Err("Parallel returned no results".to_string());
    }
    if let Some(is_error) = envelope.get("result").and_then(|r| r.get("isError")).and_then(|v| v.as_bool())
        && is_error
    {
        let msg = blocks.join(" ");
        return Err(format!("Parallel MCP error: {}", msg.chars().take(200).collect::<String>()));
    }
    for block in blocks {
        let Ok(payload) = serde_json::from_str::<Value>(block) else { continue };
        let Some(results) = payload.get("results").and_then(|r| r.as_array()) else { continue };
        let mut out = Vec::new();
        for r in results {
            let Some(url) = r.get("url").and_then(|u| u.as_str()).and_then(clean_url) else { continue };
            let title = r
                .get("title")
                .and_then(|t| t.as_str())
                .map(|t| decode_entities(t.trim()).into_owned())
                .filter(|t| !t.is_empty());
            let snippet = r
                .get("excerpts")
                .and_then(|e| e.as_array())
                .and_then(|e| e.iter().find_map(|x| x.as_str()))
                .map(|s| decode_entities(s.trim()).into_owned())
                .filter(|s| !s.is_empty());
            out.push(WebResult { title, url, snippet });
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }
    Err(blocked_or_unparseable("Parallel", body, &text))
}

// ---------------------------------------------------------------------------
// csdn site search (keyless): JSON body, result_vos list; titles/snippets carry <em> marks
// ---------------------------------------------------------------------------

/// Drop the `<em>`…`</em>` highlight marks the site wraps around matched words.
fn strip_em(text: &str) -> String {
    text.replace("<em>", "").replace("</em>", "")
}

pub fn parse_csdn(body: &str) -> Result<Vec<WebResult>, String> {
    if body.trim().is_empty() {
        return Err("Csdn returned an empty response".to_string());
    }
    let data: Value = serde_json::from_str(body)
        .map_err(|_| blocked_or_unparseable("Csdn", body, body))?;
    let vos = data
        .get("result_vos")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for vo in &vos {
        let Some(raw_url) = vo.get("url_location").and_then(|u| u.as_str()) else { continue };
        let Some(url) = clean_url(decode_entities(raw_url).as_ref()) else { continue };
        let title = vo
            .get("title")
            .and_then(|t| t.as_str())
            .map(|t| strip_em(decode_entities(t.trim()).as_ref()).trim().to_string())
            .filter(|t| !t.is_empty());
        let snippet = vo
            .get("digest")
            .and_then(|d| d.as_str())
            .map(|d| strip_em(decode_entities(d.trim()).as_ref()).trim().to_string())
            .filter(|s| !s.is_empty());
        out.push(WebResult { title, url, snippet });
    }
    if out.is_empty() {
        return Err(if looks_blocked(body) {
            "blocked page: Csdn did not answer".to_string()
        } else {
            "Csdn returned no results".to_string()
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// juejin site search (keyless): JSON body, err_no + data list
// ---------------------------------------------------------------------------

pub fn parse_juejin(body: &str) -> Result<Vec<WebResult>, String> {
    if body.trim().is_empty() {
        return Err("Juejin returned an empty response".to_string());
    }
    let data: Value = serde_json::from_str(body)
        .map_err(|_| blocked_or_unparseable("Juejin", body, body))?;
    if data.get("err_no").and_then(|v| v.as_i64()) != Some(0) {
        let msg = data
            .get("err_msg")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown error");
        return Err(format!("Juejin API error: {}", msg.chars().take(200).collect::<String>()));
    }
    let items = data
        .get("data")
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in &items {
        let model = &item["result_model"];
        let Some(article_id) = model.get("article_id").and_then(|v| v.as_str()) else { continue };
        let url = format!("https://juejin.cn/post/{article_id}");
        let Some(url) = clean_url(&url) else { continue };
        let title = item
            .get("title_highlight")
            .and_then(|t| t.as_str())
            .map(|t| strip_em(decode_entities(t.trim()).as_ref()).trim().to_string())
            .filter(|t| !t.is_empty());
        let snippet = item
            .get("content_highlight")
            .and_then(|d| d.as_str())
            .map(|d| strip_em(decode_entities(d.trim()).as_ref()).trim().to_string())
            .filter(|s| !s.is_empty());
        out.push(WebResult { title, url, snippet });
    }
    if out.is_empty() {
        return Err(if looks_blocked(body) {
            "blocked page: Juejin did not answer".to_string()
        } else {
            "Juejin returned no results".to_string()
        });
    }
    Ok(out)
}


/// Split an MCP text block into "Title: X"-delimited blocks without look-around
/// (the `regex` crate does not support it).
fn split_blocks(text: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut start = 0;
    while let Some(pos) = text[start..].find("\nTitle: ") {
        let abs = start + pos;
        blocks.push(&text[start..abs]);
        start = abs + 1;
    }
    blocks.push(&text[start..]);
    blocks
        .into_iter()
        .filter(|b| b.trim_start().starts_with("Title:"))
        .collect()
}

/// MCP envelope: try a plain JSON body, then SSE frames.
fn sse_or_json(body: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        return Some(v);
    }
    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data: ")
            && let Ok(v) = serde_json::from_str::<Value>(rest)
        {
            return Some(v);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Merging: reciprocal rank fusion, one entry per normalized URL
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct MergedResult {
    pub title: Option<String>,
    pub url: String,
    pub snippet: Option<String>,
    pub score: f64,
}

pub fn merge_results(lists: &[Vec<WebResult>]) -> Vec<MergedResult> {
    let mut entries: Vec<(String, MergedResult, usize)> = Vec::new();
    // each entry: key, best-merged result, best rank seen (lower wins title/snippet/url)
    for list in lists {
        for (rank, item) in list.iter().enumerate() {
            let Some(key) = normalize_url(&item.url) else { continue };
            let rrf = 1.0 / (60.0 + (rank + 1) as f64);
            if let Some(idx) = entries.iter().position(|(k, _, _)| *k == key) {
                let (_, m, best_rank) = &mut entries[idx];
                m.score += rrf;
                if rank < *best_rank {
                    m.title = item.title.clone();
                    m.url = item.url.clone();
                    m.snippet = item.snippet.clone();
                    *best_rank = rank;
                }
            } else {
                entries.push((key.clone(), MergedResult {
                    title: item.title.clone(),
                    url: item.url.clone(),
                    snippet: item.snippet.clone(),
                    score: rrf,
                }, rank));
            }
        }
    }
    let mut out: Vec<MergedResult> = entries.into_iter().map(|(_, m, _)| m).collect();
    out.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    out
}

// ---------------------------------------------------------------------------
// Chinese pages: the --zh list shows them first
// ---------------------------------------------------------------------------

/// True when the text carries at least one CJK unified ideograph.
pub fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF))
}

/// True when the term carries at least one Latin letter.
pub fn term_has_latin(term: &str) -> bool {
    term.chars().any(|c| c.is_ascii_alphabetic())
}

/// A word character for the term match: ASCII letters and digits. The underscore is a
/// separator, not a word character.
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphabetic() || c.is_ascii_digit()
}

/// True when `text` contains `term`, any case. A term with Latin letters matches as a
/// whole word: the character before it is not a word character (an underscore separates),
/// and the character after it is not a letter — digits may follow, so "Qwen" matches
/// "Qwen3.5" while "go" does not match "google". A term without Latin letters matches as
/// a plain substring.
pub fn text_contains_term(text: &str, term: &str) -> bool {
    let term = term.to_lowercase();
    let text = text.to_lowercase();
    if !term_has_latin(&term) {
        return text.contains(&term);
    }
    let mut i = 0;
    while i < text.len() {
        if text[i..].starts_with(&term) {
            let end = i + term.len();
            let before_ok = i == 0 || !is_word_char(text[..i].chars().next_back().unwrap());
            // after the term a digit is allowed ("Qwen3.5"); a letter is not ("google")
            let after_ok = end >= text.len() || !text[end..].chars().next().unwrap().is_ascii_alphabetic();
            if before_ok && after_ok {
                return true;
            }
        }
        // advance one whole character, so a multi-byte character is never split
        i += text[i..].chars().next().unwrap().len_utf8();
    }
    false
}

/// How many of `terms` the title or the snippet contains (see [`text_contains_term`]).
pub fn matched_terms(title: Option<&str>, snippet: Option<&str>, terms: &[String]) -> usize {
    let mut text = String::new();
    if let Some(t) = title {
        text.push_str(t);
        text.push(' ');
    }
    if let Some(s) = snippet {
        text.push_str(s);
    }
    terms.iter().filter(|t| text_contains_term(&text, t)).count()
}

// ---------------------------------------------------------------------------
// Engine definitions: request shape and parser for each chosen engine
// ────────────────-----------------------------------------------------------

/// The four engines the W2 task keeps, in the frozen priority order (hits, then time):
/// keenable, exa, bing-rss, parallel.
pub const CHOSEN_ENGINES: [Engine; 4] = [
    Engine::Keenable,
    Engine::Exa,
    Engine::BingRss,
    Engine::Parallel,
];

/// The keyless engines added for the Chinese half of `--zh` (measured 2027-01-01):
/// site searches that answer a Chinese query with Chinese pages.
/// Request shapes follow github.com/Aas-ee/open-webSearch (Apache-2.0).
pub const ZH_ENGINES: [Engine; 2] = [Engine::Csdn, Engine::Juejin];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Keenable,
    Exa,
    BingRss,
    Parallel,
    Csdn,
    Juejin,
}

#[derive(Debug, Clone)]
pub struct EngineRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<String>,
}

impl Engine {
    pub fn id(&self) -> &'static str {
        match self {
            Engine::Keenable => "keenable",
            Engine::Exa => "exa",
            Engine::BingRss => "bing-rss",
            Engine::Parallel => "parallel",
            Engine::Csdn => "csdn",
            Engine::Juejin => "juejin",
        }
    }

    /// The exact request shape dsh-free-search uses (see lib/engines/*.js).
    /// `max_results` is used only by the exa request, which publishes numResults.
    pub fn request(&self, query: &str, session_id: &str, max_results: usize) -> EngineRequest {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        match self {
            Engine::Keenable => EngineRequest {
                method: "POST",
                url: "https://api.keenable.ai/mcp".to_string(),
                headers: vec![
                    ("content-type", "application/json".to_string()),
                    ("accept", "application/json, text/event-stream".to_string()),
                ],
                body: Some(serde_json::json!({
                    "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": { "name": "search_web_pages", "arguments": { "query": query } }
                }).to_string()),
            },
            Engine::Exa => EngineRequest {
                method: "POST",
                url: "https://mcp.exa.ai/mcp".to_string(),
                headers: vec![
                    ("content-type", "application/json".to_string()),
                    ("accept", "application/json, text/event-stream".to_string()),
                ],
                body: Some(serde_json::json!({
                    "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": { "name": "web_search_exa", "arguments": { "query": query, "numResults": max_results.min(10) } }
                }).to_string()),
            },
            Engine::BingRss => EngineRequest {
                method: "GET",
                url: {
                    let mut url = url::Url::parse("https://www.bing.com/search").unwrap();
                    url.query_pairs_mut()
                        .append_pair("q", query)
                        .append_pair("format", "rss");
                    url.to_string()
                },
                headers: vec![
                    ("accept", "application/rss+xml, application/xml, text/xml".to_string()),
                ],
                body: None,
            },
            Engine::Parallel => EngineRequest {
                method: "POST",
                url: "https://search.parallel.ai/mcp".to_string(),
                headers: vec![
                    ("content-type", "application/json".to_string()),
                    ("accept", "application/json, text/event-stream".to_string()),
                    ("user-agent", "dsh-free-search (+https://github.com/DDDMUC/dsh-free-search)".to_string()),
                ],
                body: Some(serde_json::json!({
                    "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": { "name": "web_search", "arguments": { "objective": query, "search_queries": [query], "session_id": session_id } }
                }).to_string()),
            },
            Engine::Csdn => EngineRequest {
                method: "GET",
                url: {
                    let mut url = url::Url::parse("https://so.csdn.net/api/v3/search").unwrap();
                    url.query_pairs_mut()
                        .append_pair("q", query)
                        .append_pair("p", "1");
                    url.to_string()
                },
                headers: vec![("accept", "*/*".to_string())],
                body: None,
            },
            Engine::Juejin => EngineRequest {
                method: "GET",
                url: {
                    let mut url = url::Url::parse("https://api.juejin.cn/search_api/v1/search").unwrap();
                    url.query_pairs_mut()
                        .append_pair("aid", "2608")
                        .append_pair("uuid", "7259393293459605051")
                        .append_pair("spider", "0")
                        .append_pair("query", query)
                        .append_pair("id_type", "0")
                        .append_pair("cursor", "0")
                        .append_pair("limit", &max_results.min(20).to_string())
                        .append_pair("search_type", "0")
                        .append_pair("sort_type", "0")
                        .append_pair("version", "1");
                    url.to_string()
                },
                headers: vec![("accept", "*/*".to_string())],
                body: None,
            },
        }
    }

    pub fn parse(&self, body: &str) -> Result<Vec<WebResult>, String> {
        match self {
            Engine::Keenable => parse_keenable(body),
            Engine::Exa => parse_exa(body),
            Engine::BingRss => parse_bing_rss(body),
            Engine::Parallel => parse_parallel(body),
            Engine::Csdn => parse_csdn(body),
            Engine::Juejin => parse_juejin(body),
        }
    }

    /// Parse the engine id (the `--skip` flag value).
    pub fn from_id(id: &str) -> Option<Engine> {
        match id {
            "keenable" => Some(Engine::Keenable),
            "exa" => Some(Engine::Exa),
            "bing-rss" => Some(Engine::BingRss),
            "parallel" => Some(Engine::Parallel),
            "csdn" => Some(Engine::Csdn),
            "juejin" => Some(Engine::Juejin),
            _ => None,
        }
    }

    /// 32 hex chars, the session_id shape the reference engine uses.
    pub fn session_id() -> String {
        use std::io::Read;
        let mut bytes = [0u8; 16];
        let mut file = match std::fs::File::open("/dev/urandom") {
            Ok(f) => f,
            Err(_) => return "0".repeat(32),
        };
        if file.read_exact(&mut bytes).is_err() {
            return "0".repeat(32);
        }
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}

