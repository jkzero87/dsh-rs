//! dsh-web library: the page-text pipeline of the `web_fetch` focus plugin, ported to Rust
//! (piece W1). The oracle is
//! ~/local-llm-lab/plugins/dsh-preset-standard-light/lib/web-fetch-focus.mjs (read only);
//! `tests/oracle.rs` proves the two agree on the frozen pages.
//!
//! JavaScript semantics that the budgets and the comparisons depend on:
//!  - string length and slice count UTF-16 code units, not bytes and not chars
//!    (`utf16_len`, `utf16_slice`);
//!  - `Array#sort` is stable (Rust's `sort_by` is stable too);
//!  - `\s` and `trim()` include U+00A0 and U+FEFF (`js_whitespace`, `js_trim`, `JS_WS_CLASS`);
//!  - `\b`, `\d` and the entity scanner are ASCII-based in JavaScript but Unicode-based in the
//!    regex crate, so those three are hand-written (`list_cue`, `junk_heading`, `scan_entity`).
//!
//! Known deviations from the oracle, all unreachable on the frozen corpus:
//!  - a UTF-16 boundary inside a surrogate pair rounds down to the pair start (`utf16_slice`);
//!    JavaScript would keep a lone surrogate;
//!  - `JSON.parse` accepts `1e999` (Infinity) and lone-surrogate escapes; `serde_json` rejects
//!    both, so such a body would go to the text pipeline instead of raw;
//!  - `Math.log` and Rust's `f64::ln` could differ by an ULP, which could reorder two sections
//!    with near-equal BM25 scores (the frozen corpus shows no such case).

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

pub mod search;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

/// A cleaned text block: a heading (`h`) or a paragraph (`p`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    H,
    P,
}

/// One text block of the page content in page order.
#[derive(Debug, Clone)]
pub struct Block<'a> {
    pub kind: BlockKind,
    pub level: u32,
    /// Borrowed from the page when no entity or white-space run forces a copy.
    pub text: Cow<'a, str>,
}

/// One h1-h4 section (or an item paragraph promoted to a heading): heading, level, body.
#[derive(Debug, Clone)]
pub struct Section {
    pub heading: String,
    pub level: u32,
    pub body: String,
}

/// Tunables of the focus algorithm; the plugin defaults (DEFAULTS in the oracle).
#[derive(Debug, Clone)]
pub struct Options {
    pub budget_tokens: usize,
    pub skim_budget_tokens: usize,
    pub fallback_tokens: usize,
    pub chars_per_token: f64,
    pub max_source_chars: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            budget_tokens: 1200,
            skim_budget_tokens: 1600,
            fallback_tokens: 3000,
            chars_per_token: 3.5,
            max_source_chars: 800_000,
        }
    }
}

/// How the text was produced (the oracle's `mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Focus,
    Skim,
    Fallback,
    Raw,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Focus => "focus",
            Mode::Skim => "skim",
            Mode::Fallback => "fallback",
            Mode::Raw => "raw",
        }
    }
}

/// The focused result of `execute()`: text plus the render() counters.
#[derive(Debug, Clone)]
pub struct Focused {
    pub text: String,
    pub mode: Mode,
    pub omitted: usize,
    pub total: usize,
}

// ---------------------------------------------------------------------------
// JavaScript primitives the pipeline depends on (pure, verified on their own).
// ---------------------------------------------------------------------------

/// A JavaScript `\s` character: the Unicode space separator plus U+00A0 and U+FEFF,
/// which the regex crate's `\s` does not cover.
pub fn js_whitespace(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}'
        | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}'
        | '\u{3000}' | '\u{FEFF}')
}

/// The same set as a regex character class, for patterns that need `\s` with JavaScript's
/// meaning (the regex crate's `\s` misses U+00A0 and U+FEFF).
pub const JS_WS_CLASS: &str =
    "[\t\n\x0B\x0C\x0D\x20\u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]";

/// `String.prototype.trim()` with JavaScript's `\s`.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_whitespace)
}

/// Length of a string in UTF-16 code units (`String#length` in JavaScript).
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(|c| if (c as u32) > 0xFFFF { 2 } else { 1 }).sum()
}

/// `String#slice(start, end)` in UTF-16 code units, at char boundaries.
/// A boundary that falls inside a surrogate pair rounds down to the pair start
/// (JavaScript would keep a lone surrogate, which it cannot print either).
pub fn utf16_slice(s: &str, start_units: usize, end_units: usize) -> &str {
    let total = utf16_len(s);
    let start = start_units.min(total);
    let end = end_units.min(total);
    if start >= end {
        return "";
    }
    let mut unit = 0usize;
    let mut start_byte = None;
    let mut end_byte = s.len();
    for (i, c) in s.char_indices() {
        let n = if (c as u32) > 0xFFFF { 2 } else { 1 };
        if unit >= start && start_byte.is_none() {
            start_byte = Some(i);
        }
        if unit + n > end {
            end_byte = i;
            break;
        }
        unit += n;
    }
    let sb = start_byte.unwrap_or(s.len());
    &s[sb..end_byte.max(sb)]
}

// ---------------------------------------------------------------------------
// Oracle constants (verbatim from web-fetch-focus.mjs).
// ---------------------------------------------------------------------------

const DROP_TAGS: [&str; 20] = [
    "script", "style", "noscript", "nav", "header", "footer", "aside", "form", "iframe", "svg",
    "button", "figure", "template", "select", "textarea", "canvas", "video", "audio", "object",
    "embed",
];
const VOID_TAGS: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
const HEADINGS: [&str; 4] = ["h1", "h2", "h3", "h4"];
const BLOCKS: [&str; 22] = [
    "h1", "h2", "h3", "h4", "h5", "h6", "p", "li", "blockquote", "td", "th", "dd", "dt", "div",
    "section", "article", "main", "tr", "ul", "ol", "table", "pre",
];
const RAW_TEXT: [&str; 4] = ["script", "style", "textarea", "title"];
const STOPWORDS: [&str; 58] = [
    "a", "al", "de", "del", "el", "la", "las", "los", "lo", "un", "una", "unos", "unas", "y", "o",
    "u", "en", "con", "por", "para", "que", "se", "su", "sus", "es", "son", "fue", "ser", "como",
    "mas", "más", "ya", "le", "les", "the", "of", "and", "or", "in", "on", "at", "to", "for",
    "is", "are", "was", "were", "be", "by", "an", "a", "with", "from", "as", "this", "that",
    "it", "its",
];
const BM25_K1: f64 = 1.5;
const BM25_B: f64 = 0.75;
const LIST_MIN_SEPARATORS: usize = 4;
const LIST_MIN_COMMA_ITEMS: usize = 6;
const LIST_MAX_ITEM_WORDS: f64 = 3.0;
const LIST_MAX_SENTENCES: usize = 1;
const LIST_MIN_ITEMS: usize = 5;
const SKIM_SENTENCES: usize = 2;

/// `DROP_HINTS`, tested against `"${class} ${id} ${role}"` (the oracle's `/i` flag makes the
/// boundary classes exclude upper-case too: `sidebarSection` is not a `sidebar` hint).
static DROP_HINTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new( r"(?i)(^|[^a-z0-9])(menu|nav|navbar|footer|sidebar|breadcrumb|cookie|share|social|related|newsletter|advert|publicidad|comment|mw-panel|mw-head|navbox|catlinks|reflist|references)([^a-z0-9]|$)")
        .expect("DROP_HINTS regex")
});

/// `JUNK_HEADING` minus the `tags?\b` alternative: `\b` is ASCII-based in JavaScript but
/// Unicode-based in the regex crate, so `tags_at` checks that one by hand.
static JUNK_HEADING: LazyLock<Regex> = LazyLock::new(|| {
    let ws = JS_WS_CLASS;
    Regex::new(&format!(
        r"(?i)^{ws}*(m[aá]s sobre|siga leyendo|sigue leyendo|te puede interesar|tambi[eé]n te puede|relacionad|art[ií]culos relacionados|etiquetas|compartir|comparte|lea tambi[eé]n|lee tambi[eé]n|m[aá]s noticias|m[aá]s de m[uú]sica|webs de|related|read more|share)"
    ))
    .expect("JUNK_HEADING regex")
});

/// `ITEM_PARAGRAPH` (`\d` is `[0-9]` here: JavaScript's `\d` is ASCII-only).
static ITEM_PARAGRAPH: LazyLock<Regex> = LazyLock::new(|| {
    let ws = JS_WS_CLASS;
    Regex::new(&format!(
        r"^([0-9]{{1,2}}[.)]{ws}*\p{{Lu}}[^.!?]{{0,60}}|\p{{Lu}}[^.!?]{{0,60}}\([0-9]{{4}}\))$"
    ))
    .expect("ITEM_PARAGRAPH regex")
});

/// The entity scan of `decodeEntities` (`/gi` handled with explicit case classes).
static ENTITY_SCAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"&(#[xX][0-9a-fA-F]+|#[0-9]+|[a-zA-Z]+);").expect("entity scan regex")
});

/// `terms`: `[\p{L}\p{N}_]+` over the folded text.
static TERM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}_]+").expect("term regex"));

/// `fold` strips the combining marks after NFD.
static MN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Mn}").expect("Mn regex"));

/// The lookahead set of the sentence-split in `firstSentences`.
static SENTENCE_LOOKAHEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\A[\p{Lu}¿¡"“‘«(]\z"#).expect("sentence lookahead regex")
});

/// `attr(tagText, 'class')`: `\sclass\s*=\s*("..."|'...'|([^\s>]+))` with JavaScript's `\s`.
fn attr_regex(key: &str) -> Regex {
    let ws = JS_WS_CLASS;
    let neg = "[^\t\n\x0B\x0C\x0D\x20\u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}>]";
    Regex::new(&format!(
        r#"(?i){ws}{key}{ws}*={ws}*("([^"]*)"|'([^']*)'|({neg}+))"#,
    ))
    .expect("attr regex")
}
static ATTR_CLASS: LazyLock<Regex> = LazyLock::new(|| attr_regex("class"));
static ATTR_ID: LazyLock<Regex> = LazyLock::new(|| attr_regex("id"));
static ATTR_ROLE: LazyLock<Regex> = LazyLock::new(|| attr_regex("role"));

fn contains_ci(list: &[&str], name: &str) -> bool {
    list.iter().any(|t| t.eq_ignore_ascii_case(name))
}

/// `attr`: the first capture of the three alternatives, or `''` (JS `m[2] ?? m[3] ?? m[4] ?? ''`).
fn attr_of<'a>(tag: &'a str, re: &Regex) -> Cow<'a, str> {
    match re.captures(tag) {
        Some(caps) => {
            for g in [2, 3, 4] {
                if let Some(m) = caps.get(g) {
                    return Cow::Borrowed(m.as_str());
                }
            }
            Cow::Borrowed("")
        }
        None => Cow::Borrowed(""),
    }
}

// ---------------------------------------------------------------------------
// decodeEntities
// ---------------------------------------------------------------------------

/// `ENTITIES` (case-sensitive, 41 keys). `&nbsp;` maps to a regular space, as in the oracle.
fn entity_replacement(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "laquo" => "\u{AB}",
        "raquo" => "\u{BB}",
        "ndash" => "\u{2013}",
        "mdash" => "\u{2014}",
        "hellip" => "\u{2026}",
        "iexcl" => "\u{A1}",
        "iquest" => "\u{BF}",
        "aacute" => "\u{E1}",
        "eacute" => "\u{E9}",
        "iacute" => "\u{ED}",
        "oacute" => "\u{F3}",
        "uacute" => "\u{FA}",
        "Aacute" => "\u{C1}",
        "Eacute" => "\u{C9}",
        "Iacute" => "\u{CD}",
        "Oacute" => "\u{D3}",
        "Uacute" => "\u{DA}",
        "ntilde" => "\u{F1}",
        "Ntilde" => "\u{D1}",
        "uuml" => "\u{FC}",
        "Uuml" => "\u{DC}",
        "ouml" => "\u{F6}",
        "Ouml" => "\u{D6}",
        "ordm" => "\u{BA}",
        "ordf" => "\u{AA}",
        "deg" => "\u{B0}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "ldquo" => "\u{201C}",
        "rdquo" => "\u{201D}",
        "middot" => "\u{B7}",
        "bull" => "\u{2022}",
        "copy" => "\u{A9}",
        "reg" => "\u{AE}",
        "euro" => "\u{20AC}",
        _ => return None,
    })
}

/// One `&...;` reference at `text[i..]`: returns the end offset and the replacement.
/// Out-of-range or non-finite codes keep the reference as written (`Number.isFinite && > 0 &&
/// < 0x110000` in JavaScript); so do unknown names.
fn scan_entity(text: &str, i: usize) -> Option<(usize, String)> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut j = i + 1;
    if j < len && bytes[j] == b'#' {
        j += 1;
        let (code, _) = if j < len && (bytes[j] == b'x' || bytes[j] == b'X') {
            j += 1;
            let hs = j;
            while j < len && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            if j == hs {
                return None;
            }
            (u32::from_str_radix(&text[hs..j], 16).unwrap_or(u32::MAX) as u64, j)
        } else {
            let ds = j;
            while j < len && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j == ds {
                return None;
            }
            (text[ds..j].parse::<u64>().unwrap_or(u64::MAX), j)
        };
        if j >= len || bytes[j] != b';' {
            return None;
        }
        let repl = if code > 0 && code < 0x110000 {
            char::from_u32(code as u32).map(|c| c.to_string())
        } else {
            None
        };
        Some((j + 1, repl.unwrap_or_else(|| text[i..j + 1].to_string())))
    } else {
        let ns = j;
        while j < len && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        if j == ns || j >= len || bytes[j] != b';' {
            return None;
        }
        let repl = entity_replacement(&text[ns..j])
            .map(str::to_string)
            .unwrap_or_else(|| text[i..j + 1].to_string());
        Some((j + 1, repl))
    }
}

/// `decodeEntities`: hand-written scanner over `&(#x...|#\d+|[a-z]+);` (the regex crate's
/// `[a-z]+` is Unicode-based; JavaScript's is ASCII-only).
fn decode_entities(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut acc: Option<String> = None;
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            i += 1;
            continue;
        }
        let Some((end, repl)) = scan_entity(text, i) else {
            i += 1;
            continue;
        };
        let acc = acc.get_or_insert_with(|| String::with_capacity(text.len()));
        acc.push_str(&text[last..i]);
        acc.push_str(&repl);
        last = end;
        i = end;
    }
    match acc {
        Some(mut acc) => {
            acc.push_str(&text[last..]);
            Cow::Owned(acc)
        }
        None => Cow::Borrowed(text),
    }
}

// ---------------------------------------------------------------------------
// White-space collapsing (the flush of cleanBlocks and firstSentences)
// ---------------------------------------------------------------------------

/// `s.replace(/\s+/g, ' ').trim()` fused into one pass: white-space runs become a single
/// space, leading and trailing runs disappear (trim), interior runs are single spaces already.
fn collapse_and_trim(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if js_whitespace(c) {
            in_ws = true;
        } else {
            if in_ws && !out.is_empty() {
                out.push(' ');
            }
            in_ws = false;
            out.push(c);
        }
    }
    out
}

/// `s.replace(/\s+/g, ' ')` without the trim: every run, leading ones included, becomes one
/// space (`firstSentences` collapses but does not trim).
fn collapse_only(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if js_whitespace(c) {
            if in_ws {
                continue;
            }
            in_ws = true;
            out.push(' ');
        } else {
            in_ws = false;
            out.push(c);
        }
    }
    out
}

/// True when every interior white-space run of `s` is exactly one `U+0020` (leading and
/// trailing runs may be anything: `trim` removes them either way). When true, `collapse_and_trim`
/// is the identity on the trimmed slice, so the block text can borrow from the page.
fn ws_runs_are_single_spaces(s: &str) -> bool {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        let c = s[i..].chars().next().unwrap_or(' ');
        if !js_whitespace(c) {
            i += c.len_utf8();
            continue;
        }
        let start = i;
        let mut e = i;
        let mut last = ' ';
        while e < len {
            let c = s[e..].chars().next().unwrap_or(' ');
            if !js_whitespace(c) {
                break;
            }
            last = c;
            e += c.len_utf8();
        }
        let interior = start > 0 && e < len;
        if interior && !(e - start == 1 && last == ' ') {
            return false;
        }
        i = e;
    }
    true
}

// ---------------------------------------------------------------------------
// cleanBlocks
// ---------------------------------------------------------------------------

/// One open element of the tag stack (the oracle's `{tag, drop, container}`).
struct Frame<'a> {
    tag: &'a str,
    drop: bool,
    container: Option<u32>,
}

/// A block before dedupe and container filtering.
struct RawBlock<'a> {
    kind: BlockKind,
    level: u32,
    text: Cow<'a, str>,
    containers: Vec<u32>,
}

/// A piece of the pending block text between tags.
enum Seg {
    Slice(usize, usize),
    Newline,
}

/// One match of the oracle's `tagRe` at a `<`.
struct TagMatch<'a> {
    start: usize,
    end: usize,
    name: Option<&'a str>,
    closing: bool,
    self_closing: bool,
}

/// The oracle's `tagRe`:
/// `<!--...-->|<![CDATA[...]]>|<!...>|</?([a-zA-Z][\w-]*)((?:[^>"']|"[^"]*"|'[^']*')*)>`,
/// scanned by hand: the four alternatives and the quoted-attribute skip are simpler to express
/// directly. Returns the leftmost match that starts at a `<` at or after `i`.
fn scan_tag(html: &str, i: usize) -> Option<TagMatch<'_>> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    if i >= len || bytes[i] != b'<' {
        return None;
    }
    let rest = &html[i..];
    if let Some(after) = rest.strip_prefix("<!--")
        && let Some(k) = after.find("-->")
    {
        return Some(TagMatch {
            start: i,
            end: i + 4 + k + 3,
            name: None,
            closing: false,
            self_closing: false,
        });
    }
    if let Some(after) = rest.strip_prefix("<![CDATA[")
        && let Some(k) = after.find("]]>")
    {
        return Some(TagMatch {
            start: i,
            end: i + 9 + k + 3,
            name: None,
            closing: false,
            self_closing: false,
        });
    }
    if let Some(after) = rest.strip_prefix("<!") {
        // a declaration with no `>` also makes the tag alternative fail (`!` is not a letter)
        return after.find('>').map(|k| TagMatch {
            start: i,
            end: i + 2 + k + 1,
            name: None,
            closing: false,
            self_closing: false,
        });
    }
    let mut j = i + 1;
    let closing = j < len && bytes[j] == b'/';
    if closing {
        j += 1;
    }
    if j >= len || !bytes[j].is_ascii_alphabetic() {
        return None;
    }
    let name_start = j;
    while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
        j += 1;
    }
    let name = &html[name_start..j];
    loop {
        if j >= len {
            return None;
        }
        match bytes[j] {
            b'>' => {
                // `m[0].endsWith('/>')`: the character before `>` is the `/` of a self-closing tag
                let self_closing = bytes[j - 1] == b'/';
                return Some(TagMatch {
                    start: i,
                    end: j + 1,
                    name: Some(name),
                    closing,
                    self_closing,
                });
            }
            b'"' => match html[j + 1..].find('"') {
                Some(k) => j = j + 1 + k + 1,
                None => return None,
            },
            b'\'' => match html[j + 1..].find('\'') {
                Some(k) => j = j + 1 + k + 1,
                None => return None,
            },
            _ => j += 1,
        }
    }
}

/// First index at or after `pos` where the page starts with `needle`, comparing ASCII
/// case-insensitively. Tag names are ASCII, so byte positions in `html` stay valid.
fn find_ci(html: &str, pos: usize, needle: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || pos + n.len() > bytes.len() {
        return None;
    }
    let mut i = pos;
    while i + n.len() <= bytes.len() {
        if bytes[i..i + n.len()].eq_ignore_ascii_case(n) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The block text of the pending segments: borrow from the page when the slice is clean
/// (no entity, single-space runs), copy when the oracle's flush would have changed it.
fn try_borrow<'a>(html: &'a str, start: usize, end: usize) -> Cow<'a, str> {
    let slice = &html[start..end];
    if ENTITY_SCAN.is_match(slice) {
        return Cow::Owned(collapse_and_trim(&decode_entities(slice)));
    }
    if ws_runs_are_single_spaces(slice) {
        Cow::Borrowed(js_trim(slice))
    } else {
        Cow::Owned(collapse_and_trim(slice))
    }
}

fn flush<'a>(
    segs: &mut Vec<Seg>,
    html: &'a str,
    blocks: &mut Vec<RawBlock<'a>>,
    stack: &[Frame<'a>],
    kind: BlockKind,
    level: u32,
) {
    let text = if segs.len() == 1 {
        match segs[0] {
            Seg::Slice(a, b) => try_borrow(html, a, b),
            Seg::Newline => Cow::Borrowed(""),
        }
    } else {
        let mut joined = String::new();
        for seg in segs.iter() {
            match *seg {
                Seg::Slice(a, b) => joined.push_str(&html[a..b]),
                Seg::Newline => joined.push('\n'),
            }
        }
        Cow::Owned(collapse_and_trim(&decode_entities(&joined)))
    };
    segs.clear();
    if text.is_empty() {
        return;
    }
    let containers: Vec<u32> = stack.iter().filter_map(|f| f.container).collect();
    blocks.push(RawBlock {
        kind,
        level,
        text,
        containers,
    });
}

/// Text blocks of the page content in page order (oracle `cleanBlocks`). Drops scripts,
/// styles, menus, header, footer and sidebars; keeps the largest main/article when it holds
/// at least 30% of the page text.
pub fn clean_blocks(html: &str) -> Vec<Block<'_>> {
    let len = html.len();
    let bytes = html.as_bytes();
    let mut stack: Vec<Frame> = vec![];
    let mut blocks: Vec<RawBlock> = vec![];
    let mut segs: Vec<Seg> = vec![];
    let mut container_seq: u32 = 0;
    let mut pos = 0usize;
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let Some(m) = scan_tag(html, i) else {
            i += 1;
            continue;
        };
        let dropping = stack.iter().any(|f| f.drop);
        if !dropping && m.start > pos {
            segs.push(Seg::Slice(pos, m.start));
        }
        pos = m.end;
        i = m.end;
        let Some(name) = m.name else {
            continue; // comment, doctype or CDATA
        };
        if !m.closing && contains_ci(&RAW_TEXT, name) {
            // The closing tag is searched in `html` with an ASCII-only case-insensitive
            // comparison: tag names are ASCII, so the search never changes byte length
            // and the positions stay valid even after letters such as U+0130 or U+212A.
            let lname = name.to_lowercase();
            let needle = format!("</{lname}");
            let end = find_ci(html, pos, &needle);
            pos = match end {
                None => len,
                Some(e) if e < len => match html[e..].find('>') {
                    Some(k) => e + k + 1,
                    None => len,
                },
                Some(_) => len,
            };
            i = pos;
            continue;
        }
        if m.closing {
            let Some(idx) = stack.iter().rposition(|f| f.tag.eq_ignore_ascii_case(name)) else {
                continue; // stray closing tag: the oracle skips it
            };
            if contains_ci(&BLOCKS, name) && !stack.iter().any(|f| f.drop) {
                if contains_ci(&HEADINGS, name) {
                    let level =
                        name.as_bytes().get(1).map_or(0, |b| b.wrapping_sub(b'0') as u32);
                    flush(&mut segs, html, &mut blocks, &stack, BlockKind::H, level);
                } else {
                    flush(&mut segs, html, &mut blocks, &stack, BlockKind::P, 0);
                }
            }
            stack.truncate(idx);
            continue;
        }
        if name.eq_ignore_ascii_case("br") && !stack.iter().any(|f| f.drop) {
            segs.push(Seg::Newline);
            continue;
        }
        if contains_ci(&VOID_TAGS, name) || m.self_closing {
            continue;
        }
        if contains_ci(&BLOCKS, name) && !stack.iter().any(|f| f.drop) {
            flush(&mut segs, html, &mut blocks, &stack, BlockKind::P, 0);
        }
        let tag_text = &html[m.start..m.end];
        let class = attr_of(tag_text, &ATTR_CLASS);
        let id = attr_of(tag_text, &ATTR_ID);
        let role = attr_of(tag_text, &ATTR_ROLE);
        let hint = format!("{class} {id} {role}");
        let exempt = ["html", "body", "main", "article"]
            .iter()
            .any(|t| t.eq_ignore_ascii_case(name));
        let drop =
            contains_ci(&DROP_TAGS, name) || (!exempt && DROP_HINTS.is_match(&hint));
        let container = if name.eq_ignore_ascii_case("main")
            || name.eq_ignore_ascii_case("article")
        {
            container_seq += 1;
            Some(container_seq)
        } else {
            None
        };
        stack.push(Frame {
            tag: name,
            drop,
            container,
        });
    }

    if !stack.iter().any(|f| f.drop) && pos < len {
        segs.push(Seg::Slice(pos, len));
    }
    flush(&mut segs, html, &mut blocks, &stack, BlockKind::P, 0);

    // drop exact repeats of paragraphs (headings are always kept)
    let mut seen: HashSet<&str> = HashSet::with_capacity(blocks.len());
    let mut unique: Vec<&RawBlock> = Vec::with_capacity(blocks.len());
    for b in &blocks {
        if b.kind == BlockKind::H {
            unique.push(b);
            continue;
        }
        if seen.insert(b.text.as_ref()) {
            unique.push(b);
        }
    }
    let total: usize = unique.iter().map(|b| utf16_len(&b.text)).sum();
    let mut per: Vec<(u32, usize)> = vec![];
    for b in &unique {
        let n = utf16_len(&b.text);
        for &c in &b.containers {
            match per.iter_mut().find(|(k, _)| *k == c) {
                Some((_, acc)) => *acc += n,
                None => per.push((c, n)),
            }
        }
    }
    let mut best: Option<(u32, usize)> = None;
    for &(c, n) in &per {
        if best.is_none_or(|(_, m)| n > m) {
            best = Some((c, n));
        }
    }
    let kept: Vec<&RawBlock> = match best {
        Some((c, n)) if (n as f64) >= 0.3 * (total as f64) => {
            unique.iter().copied().filter(|b| b.containers.contains(&c)).collect()
        }
        _ => unique,
    };
    kept.into_iter()
        .map(|b| Block {
            kind: b.kind,
            level: b.level,
            text: b.text.clone(),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// sectionsOf
// ---------------------------------------------------------------------------

/// Sections split at h1-h4; without headings, one section per block (oracle `sectionsOf`).
/// Five or more item paragraphs (`ITEM_PARAGRAPH`) are promoted to level-9 headings first.
pub fn sections_of(blocks: Vec<Block<'_>>) -> Vec<Section> {
    let items = blocks
        .iter()
        .filter(|b| b.kind == BlockKind::P && ITEM_PARAGRAPH.is_match(&b.text))
        .count();
    let marked: Vec<Block<'_>> = if items >= LIST_MIN_ITEMS {
        blocks
            .into_iter()
            .map(|mut b| {
                if b.kind == BlockKind::P && ITEM_PARAGRAPH.is_match(&b.text) {
                    b.kind = BlockKind::H;
                    b.level = 9;
                }
                b
            })
            .collect()
    } else {
        blocks
    };
    if !marked.iter().any(|b| b.kind == BlockKind::H) {
        return marked
            .into_iter()
            .map(|b| Section {
                heading: String::new(),
                level: 0,
                body: b.text.into_owned(),
            })
            .collect();
    }
    let mut sections: Vec<Section> = vec![];
    let mut heading = String::new();
    let mut level = 0u32;
    let mut body: Vec<String> = vec![];
    for b in &marked {
        if b.kind == BlockKind::H {
            if !heading.is_empty() || !body.is_empty() {
                sections.push(Section {
                    heading: std::mem::take(&mut heading),
                    level,
                    body: std::mem::take(&mut body).join("\n"),
                });
            }
            heading = b.text.to_string();
            level = b.level;
        } else {
            body.push(b.text.to_string());
        }
    }
    if !heading.is_empty() || !body.is_empty() {
        sections.push(Section {
            heading,
            level,
            body: body.join("\n"),
        });
    }
    sections
}

// ---------------------------------------------------------------------------
// isJunkSection
// ---------------------------------------------------------------------------

/// A word character for the ASCII `\b` (JavaScript's `\b` is ASCII-based).
fn is_ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The `tags?\b` alternative of `JUNK_HEADING`, by hand: greedy `tags` first, then `tag`,
/// each followed by an ASCII word boundary (or the end of the string).
fn tags_at(chars: &[char], k: usize) -> bool {
    for (word, len) in [("tags", 4usize), ("tag", 3)] {
        let mut i = k;
        let mut matched = true;
        for w in word.chars() {
            if i >= chars.len() || chars[i].to_ascii_lowercase() != w {
                matched = false;
                break;
            }
            i += 1;
        }
        if matched && (i == chars.len() || !is_ascii_word(chars[i])) {
            return true;
        }
        let _ = len;
    }
    false
}

fn junk_heading(heading: &str) -> bool {
    if JUNK_HEADING.is_match(heading) {
        return true;
    }
    // `^\s*(...tags?\b...)`: \s* backtracks over the leading white-space run, so the
    // alternative is tried at every position of that run (order does not matter for a boolean)
    let chars: Vec<char> = heading.chars().collect();
    let mut k = 0;
    loop {
        if tags_at(&chars, k) {
            return true;
        }
        if k < chars.len() && js_whitespace(chars[k]) {
            k += 1;
        } else {
            return false;
        }
    }
}

/// `t.split(/\s+/).length` for a trimmed non-empty `t` (JavaScript's `\s`).
fn count_words(t: &str) -> usize {
    let mut words = 0;
    let mut prev_ws = true;
    for c in t.chars() {
        if js_whitespace(c) {
            prev_ws = true;
        } else if prev_ws {
            words += 1;
            prev_ws = false;
        }
    }
    words
}

/// True when the section is boilerplate: a junk heading, a tag box (four separators), or a
/// name/link list (six comma items averaging at most three words), but never prose with more
/// than one sentence end (oracle `isJunkSection`).
pub fn is_junk_section(section: &Section) -> bool {
    if junk_heading(&section.heading) {
        return true;
    }
    let joined = format!("{} {}", section.heading, section.body);
    let text = js_trim(&joined);
    let chars: Vec<char> = text.chars().collect();
    // sentenceEnds = (text.match(/[.!?](\s|$)/g) ?? []).length
    let mut sentence_ends = 0;
    for (i, &c) in chars.iter().enumerate() {
        if matches!(c, '.' | '!' | '?') && (i + 1 == chars.len() || js_whitespace(chars[i + 1])) {
            sentence_ends += 1;
        }
    }
    if sentence_ends > LIST_MAX_SENTENCES {
        return false;
    }
    let separators = chars
        .iter()
        .filter(|c| matches!(c, '\u{2022}' | '|' | '\u{B7}'))
        .count();
    if separators >= LIST_MIN_SEPARATORS {
        return true;
    }
    let items: Vec<&str> = text.split(',').map(js_trim).filter(|t| !t.is_empty()).collect();
    if items.len() < LIST_MIN_COMMA_ITEMS {
        return false;
    }
    let total_words: usize = items.iter().map(|t| count_words(t)).sum();
    let avg = total_words as f64 / items.len() as f64;
    avg <= LIST_MAX_ITEM_WORDS
}

// ---------------------------------------------------------------------------
// listLevel
// ---------------------------------------------------------------------------

/// `LIST_CUE` by hand: `\b` and `\d` are ASCII-based in JavaScript. The six words are matched
/// case-insensitively with ASCII word boundaries; the digit alternative is `\b[0-9]{1,2}\s+\p{L}{3,}`.
fn list_cue(text: &str) -> bool {
    const WORDS: [&str; 6] = ["top", "lista", "listado", "ranking", "mejores", "esenciales"];
    let chars: Vec<char> = text.chars().collect();
    for k in 0..chars.len() {
        if k > 0 && is_ascii_word(chars[k - 1]) {
            continue; // no word boundary before k
        }
        for w in WORDS {
            let mut i = k;
            let mut matched = true;
            for wc in w.chars() {
                if i >= chars.len() || chars[i].to_ascii_lowercase() != wc {
                    matched = false;
                    break;
                }
                i += 1;
            }
            if matched && (i == chars.len() || !is_ascii_word(chars[i])) {
                return true;
            }
        }
        if digit_list_at(&chars, k) {
            return true;
        }
    }
    false
}

/// `\b[0-9]{1,2}\s+\p{L}{3,}` starting at `k` (the `\b` was checked by the caller).
fn digit_list_at(chars: &[char], k: usize) -> bool {
    let mut digits = 0;
    let mut j = k;
    while j < chars.len() && digits < 2 && chars[j].is_ascii_digit() {
        j += 1;
        digits += 1;
    }
    if digits == 0 {
        return false;
    }
    // \d{1,2} is greedy: try two digits first, then one. The \s+ run is maximal (backtracking
    // into it would leave a white-space, which is not \p{L}), so one pass per digit count.
    for d in [2, 1] {
        if d > digits {
            continue;
        }
        let mut e = k + d;
        while e < chars.len() && js_whitespace(chars[e]) {
            e += 1;
        }
        if e == k + d {
            continue; // \s+ needs at least one
        }
        let rest: String = chars[e..].iter().collect();
        if static_letters3().is_match(&rest) {
            return true;
        }
    }
    false
}

fn static_letters3() -> &'static Regex {
    static LETTERS3: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A\p{L}{3,}").expect("letters regex"));
    &LETTERS3
}

/// Heading level of the list items when the page is a list page (oracle `listLevel`): at least
/// `LIST_MIN_ITEMS` sibling sections at one heading level (junk sections excluded), plus a list
/// cue in the page title or in the query.
pub fn list_level(sections: &[Section], query: &str) -> Option<u32> {
    let refs: Vec<&Section> = sections.iter().collect();
    list_level_refs(&refs, query)
}

fn list_level_refs(sections: &[&Section], query: &str) -> Option<u32> {
    let mut counts: Vec<(u32, usize)> = vec![];
    for s in sections {
        if !s.heading.is_empty() && s.level != 0 && !is_junk_section(s) {
            match counts.iter_mut().find(|(l, _)| *l == s.level) {
                Some((_, n)) => *n += 1,
                None => counts.push((s.level, 1)),
            }
        }
    }
    let mut best: Option<u32> = None;
    for (lv, n) in &counts {
        if *n < LIST_MIN_ITEMS {
            continue;
        }
        let better = match best {
            None => true,
            Some(b) => *n > counts.iter().find(|(l, _)| *l == b).map_or(0, |(_, m)| *m),
        };
        if better {
            best = Some(*lv);
        }
    }
    let best = best?;
    let title = sections
        .iter()
        .find(|s| s.level == 1)
        .map_or("", |s| s.heading.as_str());
    if list_cue(title) || list_cue(query) {
        Some(best)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// terms / fold / bm25Scores
// ---------------------------------------------------------------------------

/// `fold`: toLowerCase, NFD, strip the combining marks.
fn fold(text: &str) -> String {
    let lower = text.to_lowercase();
    let decomposed: String = lower.nfd().collect();
    MN.replace_all(&decomposed, "").into_owned()
}

/// `terms`: folded text matched by `[\p{L}\p{N}_]+`, minus the stopwords.
fn terms(text: &str) -> Vec<String> {
    TERM
        .find_iter(&fold(text))
        .map(|m| m.as_str().to_string())
        .filter(|t| !STOPWORDS.iter().any(|w| w == t))
        .collect()
}

/// BM25 score of each section against the query (oracle `bm25Scores`).
pub fn bm25_scores(sections: &[Section], query: &str) -> Vec<f64> {
    let refs: Vec<&Section> = sections.iter().collect();
    bm25_scores_refs(&refs, query)
}

fn bm25_scores_refs(sections: &[&Section], query: &str) -> Vec<f64> {
    let docs: Vec<Vec<String>> = sections
        .iter()
        .map(|s| terms(&format!("{}\n{}", s.heading, s.body)))
        .collect();
    let n = docs.len();
    let avgdl = if n > 0 {
        docs.iter().map(|d| d.len()).sum::<usize>() as f64 / n as f64
    } else {
        0.0
    };
    let mut q: Vec<String> = vec![];
    for t in terms(query) {
        if !q.contains(&t) {
            q.push(t);
        }
    }
    let df: Vec<usize> = q
        .iter()
        .map(|t| docs.iter().filter(|d| d.iter().any(|x| x == t)).count())
        .collect();
    docs.iter()
        .map(|d| {
            let mut tf: Vec<(String, usize)> = vec![];
            for t in d {
                match tf.iter_mut().find(|(k, _)| k == t) {
                    Some((_, c)) => *c += 1,
                    None => tf.push((t.clone(), 1)),
                }
            }
            let mut score = 0.0f64;
            for (qi, t) in q.iter().enumerate() {
                let f = tf.iter().find(|(k, _)| k == t).map_or(0, |(_, c)| *c);
                let dfv = df[qi];
                if f == 0 || dfv == 0 {
                    continue;
                }
                let idf = (1.0 + (n as f64 - dfv as f64 + 0.5) / (dfv as f64 + 0.5)).ln();
                let denom = f as f64
                    + BM25_K1
                        * (1.0 - BM25_B + BM25_B * d.len() as f64 / if avgdl == 0.0 { 1.0 } else { avgdl });
                score += idf * f as f64 * (BM25_K1 + 1.0) / denom;
            }
            score
        })
        .collect()
}

// ---------------------------------------------------------------------------
// firstSentences
// ---------------------------------------------------------------------------

fn is_sentence_lookahead(c: char) -> bool {
    let mut buf = [0u8; 4];
    SENTENCE_LOOKAHEAD.is_match(c.encode_utf8(&mut buf))
}

/// The first `n` sentences of `body` (oracle `firstSentences`): the collapsed text split after
/// `[.!?…]` when a white-space run follows and a `\p{Lu}`-or-quote opening follows that. The
/// regex crate has no lookbehind, so the split is a hand-written scanner with the same rules.
fn first_sentences(body: &str, n: usize) -> String {
    let collapsed = collapse_only(body);
    let chars: Vec<char> = collapsed.chars().collect();
    let mut sentences: Vec<String> = vec![];
    let mut start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if matches!(chars[i], '.' | '!' | '?' | '\u{2026}') {
            let mut e = i + 1;
            while e < chars.len() && js_whitespace(chars[e]) {
                e += 1;
            }
            if e > i + 1 && e < chars.len() && is_sentence_lookahead(chars[e]) {
                sentences.push(chars[start..=i].iter().collect());
                start = e;
                i = e;
                continue;
            }
        }
        i += 1;
    }
    sentences.push(chars[start..].iter().collect());
    if sentences.len() > n {
        sentences.truncate(n);
    }
    sentences.join(" ")
}

// ---------------------------------------------------------------------------
// focusText / skimText
// ---------------------------------------------------------------------------

fn render_section(s: &Section) -> String {
    if s.heading.is_empty() {
        s.body.clone()
    } else {
        format!("## {}\n{}", s.heading, s.body)
    }
}

/// `Math.ceil(s.length / charsPerToken)`: the token estimate of the oracle.
fn token_estimate(len_utf16: usize, chars_per_token: f64) -> usize {
    (len_utf16 as f64 / chars_per_token).ceil() as usize
}

/// Focused text for one page (oracle `focusText`): junk sections out, list pages skimmed,
/// everything else BM25-ranked within the budget, in page order with gap markers.
pub fn focus_text(all_sections: &[Section], query: &str, options: &Options) -> Focused {
    // The junk filter never empties the page: when every section looks like boilerplate, keep
    // them all so scoring and selection still return text.
    let kept: Vec<&Section> = all_sections
        .iter()
        .filter(|s| !is_junk_section(s))
        .collect();
    let sections: Vec<&Section> =
        if kept.is_empty() { all_sections.iter().collect() } else { kept };
    let junk = all_sections.len() - sections.len();
    if !query.is_empty()
        && !sections.is_empty()
        && let Some(level) = list_level_refs(&sections, query)
    {
        return skim_text(&sections, query, level, junk, options);
    }
    let scores: Vec<f64> =
        if query.is_empty() { vec![] } else { bm25_scores_refs(&sections, query) };
    // `!query || scores.length === 0 || Math.max(...scores) === 0`: scores are never negative
    // (idf > 0 for every used term), so "max === 0" is "no score above zero".
    if query.is_empty() || scores.is_empty() || !scores.iter().any(|s| *s > 0.0) {
        let full: String = sections
            .iter()
            .map(|s| render_section(s))
            .collect::<Vec<_>>()
            .join("\n\n");
        let limit = ((options.fallback_tokens as f64) * options.chars_per_token).floor() as usize;
        let text = if utf16_len(&full) > limit {
            format!(
                "{}\n[... texto cortado en {} tokens]",
                utf16_slice(&full, 0, limit),
                options.fallback_tokens
            )
        } else {
            full
        };
        return Focused {
            text,
            mode: Mode::Fallback,
            omitted: junk,
            total: all_sections.len(),
        };
    }
    // stable descending sort by score (JavaScript's Array#sort is stable)
    let mut order: Vec<usize> = (0..scores.len()).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
    let mut chosen: HashSet<usize> = HashSet::new();
    let mut used = 0usize;
    for &i in &order {
        if scores[i] <= 0.0 {
            break;
        }
        let cost = token_estimate(utf16_len(&render_section(sections[i])), options.chars_per_token);
        if used + cost > options.budget_tokens {
            if chosen.is_empty() {
                chosen.insert(i);
                used += cost;
            }
            continue;
        }
        chosen.insert(i);
        used += cost;
    }
    let mut out: Vec<String> = vec![];
    let mut skipped = 0usize;
    for (i, s) in sections.iter().enumerate() {
        if chosen.contains(&i) {
            if skipped > 0 {
                out.push(format!("[... {} secciones omitidas]", skipped));
                skipped = 0;
            }
            out.push(render_section(s));
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        out.push(format!("[... {} secciones omitidas]", skipped));
    }
    let mut text = out.join("\n\n");
    let limit = ((options.budget_tokens as f64) * options.chars_per_token).floor() as usize;
    if utf16_len(&text) > limit {
        text = format!(
            "{}\n[... sección cortada por presupuesto]",
            utf16_slice(&text, 0, limit)
        );
    }
    Focused {
        text,
        mode: Mode::Focus,
        omitted: all_sections.len() - chosen.len(),
        total: all_sections.len(),
    }
}

/// List pages (oracle `skimText`): heading plus the first two sentences of every list item,
/// in order, within the skim budget; BM25-best sections fill what is left.
fn skim_text(
    sections: &[&Section],
    query: &str,
    level: u32,
    junk: usize,
    options: &Options,
) -> Focused {
    let tok = |s: &str| token_estimate(utf16_len(s), options.chars_per_token);
    let view: Vec<Option<String>> = sections
        .iter()
        .map(|s| {
            if s.level == level {
                let v = format!("## {}\n{}", s.heading, first_sentences(&s.body, SKIM_SENTENCES));
                Some(js_trim(&v).to_string())
            } else {
                None
            }
        })
        .collect();
    let mut shown: Vec<Option<String>> = vec![None; sections.len()];
    let mut used = 0usize;
    for (i, v) in view.iter().enumerate() {
        let Some(v) = v else { continue };
        let cost = tok(v);
        if used + cost > options.skim_budget_tokens {
            continue;
        }
        shown[i] = Some(v.clone());
        used += cost;
    }
    let scores = bm25_scores_refs(sections, query);
    let mut order: Vec<usize> = (0..scores.len()).filter(|&i| scores[i] > 0.0).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
    for &i in &order {
        let full = render_section(sections[i]);
        let base = shown[i].as_ref().map_or(0, |v| tok(v));
        let extra = tok(&full).saturating_sub(base);
        if extra == 0 || used + extra > options.skim_budget_tokens {
            continue;
        }
        shown[i] = Some(full);
        used += extra;
    }
    let mut out: Vec<String> = vec![];
    let mut skipped = 0usize;
    for v in shown.iter() {
        if let Some(v) = v {
            if skipped > 0 {
                out.push(format!("[... {} secciones omitidas]", skipped));
                skipped = 0;
            }
            out.push(v.clone());
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        out.push(format!("[... {} secciones omitidas]", skipped));
    }
    let mut text = out.join("\n\n");
    let limit =
        ((options.skim_budget_tokens as f64) * options.chars_per_token).floor() as usize;
    if utf16_len(&text) > limit {
        text = format!(
            "{}\n[... cortado por presupuesto]",
            utf16_slice(&text, 0, limit)
        );
    }
    let shown_count = shown.iter().filter(|v| v.is_some()).count();
    Focused {
        text,
        mode: Mode::Skim,
        omitted: sections.len() - shown_count + junk,
        total: sections.len() + junk,
    }
}

// ---------------------------------------------------------------------------
// sectionsOfBody / isJsonBody / process_body
// ---------------------------------------------------------------------------

/// `content.split(/\n\s*\n/)`: at each `\n`, the JavaScript regex needs a `\s*` run followed by
/// another `\n`; with backtracking that is the largest `\n` before the end of the maximal
/// white-space run that starts after the first `\n`. Hand-written scanner (no lookarounds needed,
/// but the greedy-then-backtrack order is easier to see directly).
fn split_blank_lines(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut parts: Vec<&str> = vec![];
    let mut start = 0usize;
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'\n' {
            // end of the maximal JavaScript-white-space run from i+1
            let mut e = i + 1;
            while e < len {
                let c = s[e..].chars().next().unwrap_or('\n');
                if !js_whitespace(c) {
                    break;
                }
                e += c.len_utf8();
            }
            // the largest m in [i+1, e) with s[m] == '\n' ('\n' is ASCII: a byte scan is safe)
            let mut m = None;
            let mut j = e;
            while j > i + 1 {
                j -= 1;
                if bytes[j] == b'\n' {
                    m = Some(j);
                    break;
                }
            }
            if let Some(m) = m {
                parts.push(&s[start..i]);
                start = m + 1;
                i = m + 1;
                continue;
            }
        }
        i += 1;
    }
    parts.push(&s[start..]);
    parts
}

/// Sections of a fetched body: HTML is cleaned; plain text is split into paragraphs
/// (oracle `sectionsOfBody`).
pub fn sections_of_body(kind: &str, content: &str) -> Vec<Section> {
    if kind == "html" {
        return sections_of(clean_blocks(content));
    }
    split_blank_lines(content)
        .into_iter()
        .map(js_trim)
        .filter(|p| !p.is_empty())
        .map(|p| Section {
            heading: String::new(),
            level: 0,
            body: p.to_string(),
        })
        .collect()
}

/// True when the body text is JSON (oracle `isJsonBody`): trimmed, starts with `{` or `[`,
/// and parses. `serde_json` stands in for `JSON.parse` (see the deviations in the module docs).
pub fn is_json_body(content: &str) -> bool {
    let trimmed = js_trim(content);
    match trimmed.chars().next() {
        Some('{') | Some('[') => serde_json::from_str::<serde_json::Value>(trimmed).is_ok(),
        _ => false,
    }
}

/// The exact pipeline of the plugin's `execute()` minus HTTP: JSON goes out raw, everything
/// else goes through `focus_text(sections_of_body(...), query.trim())`.
pub fn process_body(kind: &str, content: &str, query: Option<&str>) -> Focused {
    let options = Options::default();
    let q = query.map(js_trim).unwrap_or("");
    if is_json_body(content) {
        return Focused {
            text: utf16_slice(content, 0, options.max_source_chars).to_string(),
            mode: Mode::Raw,
            omitted: 0,
            total: 1,
        };
    }
    let content = utf16_slice(content, 0, options.max_source_chars);
    let sections = sections_of_body(kind, content);
    focus_text(&sections, q, &options)
}
