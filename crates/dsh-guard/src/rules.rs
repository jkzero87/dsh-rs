//! Rule tables and pure helpers — the Rust port of
//! `local-llm-lab/plugins/dsh-auto-approve/lib/rules.js`.
//!
//! Every list is a plain const at the top of this file: change the policy by
//! editing these, nothing else. Functions are pure ports of the JS helpers;
//! line references point at rules.js in the JS plugin (read-only source of
//! truth).
//!
//! Decision order (see [`crate::judge`], the port of decideRequest in
//! lib/index.js):
//!   1. ALWAYS_USER_TOOLS, dangerous bash commands, sensitive paths, and
//!      danger-full-access escalations outside $HOME stay with the user
//!      (Defer).
//!   2. A danger-full-access bash escalation is allowed once when the command
//!      parses (shell-quote aware) and every path-like token stays inside
//!      $HOME (see [`judge_bash_escalation`]).
//!   3. ALLOW_ONCE_TOOLS with no rule above matching are allowed once (Allow).
//!   4. Everything else stays with the user (Defer).

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::posix_path::{basename, join, resolve};

// ---------------------------------------------------------------------------
// JS-compatible character classes.
//
// The `regex` crate's \s \w \d are Unicode-based and differ from JavaScript's
// (JS \w is ASCII-only, \s includes U+FEFF, \d is ASCII-only). The patterns
// below use explicit classes so every match is byte-identical to the JS ones.
// ---------------------------------------------------------------------------

/// JavaScript's `\s`: WhiteSpace + LineTerminator (ES spec).
const JS_WS: &str =
    r"[\t\n\v\f\r \u{A0}\u{FEFF}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}]";
/// JavaScript's `\S`.
const JS_NWS: &str =
    r"[^\t\n\v\f\r\u{A0}\u{FEFF}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}]";
/// JavaScript's `\w` (ASCII-only).
const JS_WORD: &str = r"[A-Za-z0-9_]";

// ---------------------------------------------------------------------------
// RULE LISTS — edit these. (rules.js:30-132)
// ---------------------------------------------------------------------------

/// Tools that are never auto-answered; their requests always go to the user.
/// (rules.js:30)
pub const ALWAYS_USER_TOOLS: &[&str] = &["run_as_root"];

/// Tools allowed once when no dangerous rule matched. (rules.js:35)
pub const ALLOW_ONCE_TOOLS: &[&str] = &[
    "write",
    "edit",
    "apply_patch",
    "read",
    "grep",
    "glob",
    "web_fetch",
    "web_search",
    "bash",
];

/// The escalation mode whose requests stay with the user unless the target is
/// provably inside $HOME. (rules.js:53)
pub const USER_ESCALATION_MODE: &str = "danger-full-access";

/// $HOME subdirectories where every target stays with the user, whatever the
/// tool. Compared as directory prefixes of the resolved absolute path.
/// (rules.js:59)
pub const SENSITIVE_HOME_DIRS: &[&str] = &[".ssh", ".gnupg", ".config/gh", ".local/share/keyrings"];

/// File tools whose decision depends on a target path. (index.js:48)
pub const PATH_TOOLS: &[&str] = &["write", "edit", "read", "apply_patch"];

/// Basename matchers for files that stay with the user whatever the tool:
/// `.env*`, `*.pem`, `*key*`, `*credential*`, on the lowercased basename.
/// (rules.js:71-76)
fn sensitive_basename(base: &str) -> bool {
    base.starts_with(".env") || base.ends_with(".pem") || base.contains("key") || base.contains("credential")
}

/// Bash command rules that stay with the user whatever else is true, in
/// match order (first match wins — rules.js:83-132). Each entry: rule id and
/// the test, ported 1:1.
pub fn dangerous_bash_rule(command: &str, home: &str) -> Option<&'static str> {
    // rules.js:85 — defer.bash.rm-recursive-force
    if match_rm_recursive_force(command) {
        return Some("defer.bash.rm-recursive-force");
    }
    // rules.js:90 — defer.bash.git-push-force
    if segments(command).iter().any(|segment| {
        RE_GIT_PUSH_CMD.is_match(segment) && RE_GIT_PUSH_FLAG.is_match(segment)
    }) {
        return Some("defer.bash.git-push-force");
    }
    // rules.js:97 — defer.bash.git-reset-hard
    if segments(command).iter().any(|segment| {
        RE_GIT_RESET.is_match(segment) && RE_GIT_RESET_HARD.is_match(segment)
    }) {
        return Some("defer.bash.git-reset-hard");
    }
    // rules.js:103 — defer.bash.dd
    if RE_DD.is_match(command) {
        return Some("defer.bash.dd");
    }
    // rules.js:108 — defer.bash.mkfs
    if RE_MKFS.is_match(command) {
        return Some("defer.bash.mkfs");
    }
    // rules.js:113 — defer.bash.chmod-chown-R-outside-home
    if match_recursive_chmod_chown_outside_home(command, home) {
        return Some("defer.bash.chmod-chown-R-outside-home");
    }
    // rules.js:118 — defer.bash.pipe-to-shell
    if RE_PIPE_TO_SHELL.is_match(command) {
        return Some("defer.bash.pipe-to-shell");
    }
    // rules.js:123 — defer.bash.sudo
    if RE_SUDO.is_match(command) {
        return Some("defer.bash.sudo");
    }
    // rules.js:128 — defer.bash.sensitive-path
    if command_touches_sensitive_path(command, home) {
        return Some("defer.bash.sensitive-path");
    }
    None
}

// ---------------------------------------------------------------------------
// COMPILED PATTERNS.
// ---------------------------------------------------------------------------

/// The reason prefix an escalation ask carries (rules.js:139). Uses plain
/// capture + manual lookahead check (the `regex` crate cannot express the
/// lookahead `(?=[\s:]|$)`, but the capture class `[a-z\-]` is disjoint from
/// the lookahead class `[\s:]`, so greedy capture + manual check is exact).
static RE_ESCALATION_REASON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^escalate sandbox to ([a-z\-]+)").expect("ESCALATION_REASON pattern compiles")
});

/// Split a command into pipeline/chain segments (rules.js:151).
static RE_SEGMENTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[|;&\n]+").unwrap());

/// rules.js:93 — git push, command part.
static RE_GIT_PUSH_CMD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(^|{ws})git{ws}+push({ws}|$)", ws = JS_WS)).unwrap()
});
/// rules.js:94 — git push, force-flag part.
static RE_GIT_PUSH_FLAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(^|{ws})(--force(-with-lease)?|-f)({ws}|$)", ws = JS_WS)).unwrap()
});
/// rules.js:100 — git reset.
static RE_GIT_RESET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(^|{ws})git{ws}+reset\b", ws = JS_WS)).unwrap()
});
/// rules.js:100 — --hard.
static RE_GIT_RESET_HARD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(^|{ws})--hard({ws}|$)", ws = JS_WS)).unwrap()
});
/// rules.js:105 — dd.
static RE_DD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(^|{ws})dd({ws}|$)", ws = JS_WS)).unwrap()
});
/// rules.js:110 — mkfs (JS \w+ is ASCII-only).
static RE_MKFS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(^|{ws})mkfs(\.[{word}]+)?({ws}|$)", ws = JS_WS, word = JS_WORD)).unwrap()
});
/// rules.js:120 — curl/wget piped into sh/bash.
static RE_PIPE_TO_SHELL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(^|{ws})(curl|wget)\b[\s\S]*\|{ws}*(sudo{ws}+)?({nws}*/)?(ba)?sh({ws}|$)",
        ws = JS_WS,
        nws = JS_NWS
    ))
    .unwrap()
});
/// rules.js:125 — sudo.
static RE_SUDO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(^|{ws})sudo({ws}|$)", ws = JS_WS)).unwrap()
});
/// rules.js:237 — token split for the command sensitive-path rule.
/// The JS class is /[\s;|&()'"`<>]+/ — quote included.
static RE_SENSITIVE_SPLIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r#"[{ws};|&()'"`<>]+"#, ws = JS_WS)).unwrap()
});
/// rules.js:304 — same-command variable assignment.
static RE_ASSIGNMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z_][A-Za-z0-9_]*)=([\s\S]*)$").unwrap());
/// rules.js:398 — /dev pseudo-paths.
static RE_DEV_PSEUDO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/dev/(null|stdout|stderr)$").unwrap());
/// rules.js:398 — /dev/fd/N (JS \d is ASCII-only).
static RE_DEV_FD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/dev/fd/[0-9]+$").unwrap());
/// rules.js:408 — scheme:// URLs are not filesystem paths.
static RE_SCHEME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9+.\-]*://").unwrap());
/// rules.js:412 — a basename with an extension.
static RE_EXTENSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.[A-Za-z0-9]+$").unwrap());
/// rules.js:445 — shell variable name.
static RE_VARNAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
/// rules.js:600/631 — token split on whitespace (JS \s+).
static RE_WS_SPLIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"{JS_WS}+")).unwrap()
});
/// rules.js:637 — a chmod/chown short flag containing R.
static RE_CHMOD_R: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"^-{word}*R{word}*$", word = JS_WORD)).unwrap()
});

/// File headers of the apply_patch patch format (rules.js:142-147).
pub const PATCH_FILE_HEADERS: &[&str] = &[
    "*** Add File: ",
    "*** Update File: ",
    "*** Delete File: ",
    "*** Move to: ",
];

/// Marks a character the tokenizer escaped, so expansion keeps it literal
/// (rules.js:258, SHELL_ESCAPE = "\u0000").
pub const SHELL_ESCAPE: char = '\u{0}';

// ---------------------------------------------------------------------------
// PURE HELPERS. (rules.js:150-245)
// ---------------------------------------------------------------------------

/// The reason prefix an escalation ask carries (rules.js:160). `None` input
/// (JS: a non-string reason) is not an escalation ask.
pub fn escalation_mode(reason: Option<&str>) -> Option<String> {
    let reason = reason?;
    let caps = RE_ESCALATION_REASON.captures(reason)?;
    let mode = caps.get(1)?;
    let after = &reason[mode.end()..];
    // Manual lookahead: next char must be JS_WS, ':', or end.
    match after.chars().next() {
        None => Some(mode.as_str().to_string()),
        Some(':') => Some(mode.as_str().to_string()),
        Some(c) if is_js_whitespace(c) => Some(mode.as_str().to_string()),
        Some(_) => None,
    }
}

/// Check if a char is JS whitespace (rules.js:136 `JS_WS`).
fn is_js_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{a0}' | '\u{feff}')
        || matches!(c as u32, 0x1680 | 0x2000 | 0x2001 | 0x2002 | 0x2003 | 0x2004 | 0x2005 | 0x2006 | 0x2007 | 0x2008 | 0x2009 | 0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000)
}

/// Expand a leading `~` to $HOME. Absolute paths are normalized (`.` and `..`
/// resolve, like Node's `path.resolve`: `/home/x/./../y/../../etc/z` reads as
/// `/etc/z`), so a `..` segment cannot smuggle a target outside $HOME past
/// the containment checks; relative paths resolve to None (unresolvable
/// without a cwd). (rules.js:170)
pub fn resolve_path(target: &str, home: &str) -> Option<String> {
    if target.is_empty() {
        return None;
    }
    if target == "~" {
        return Some(home.to_string());
    }
    if let Some(rest) = target.strip_prefix("~/") {
        return Some(join(&[home, rest]));
    }
    if target.starts_with('/') {
        // An absolute target replaces the base entirely; `resolve` rebuilds
        // it segment by segment, normalizing `.` and `..` and dropping a
        // trailing slash — the same as Node's `path.resolve(target)`.
        return Some(resolve(home, target));
    }
    None
}

/// True when the target resolves to $HOME itself or a path below it.
/// (rules.js:179)
pub fn is_inside_home(target: &str, home: &str) -> bool {
    let Some(resolved) = resolve_path(target, home) else {
        return false;
    };
    resolved == home || resolved.starts_with(&format!("{home}/"))
}

/// True when the target resolves to an absolute path that is not inside $HOME.
/// (rules.js:187)
pub fn is_outside_home(target: &str, home: &str) -> bool {
    match resolve_path(target, home) {
        Some(resolved) => !is_inside_home(&resolved, home),
        None => false,
    }
}

/// True for paths under a sensitive $HOME directory (SENSITIVE_HOME_DIRS) or
/// with a sensitive basename. Relative paths are checked by basename only.
/// (rules.js:197)
pub fn is_sensitive_path(target: &str, home: &str) -> bool {
    if target.trim().is_empty() {
        return false;
    }
    let resolved = resolve_path(target, home);
    if let Some(resolved) = &resolved {
        for dir in SENSITIVE_HOME_DIRS {
            let prefix = join(&[home, dir]);
            if resolved == &prefix || resolved.starts_with(&format!("{prefix}/")) {
                return true;
            }
        }
    }
    // The basename matchers run over the raw target and the normalized path:
    // `.` and `..` segments can hide a sensitive basename from a raw-only
    // check, and normalization can reveal one.
    let mut candidates = vec![target.to_string()];
    if let Some(resolved) = &resolved {
        if resolved != target {
            candidates.push(resolved.clone());
        }
    }
    candidates
        .iter()
        .any(|candidate| sensitive_basename(&basename(candidate).to_lowercase()))
}

/// The file paths an apply_patch `input` touches (Add/Update/Delete/Move
/// headers), or None when the text carries no file header. (rules.js:214)
pub fn patch_file_paths(input: &str) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    for line in input.split('\n') {
        for header in PATCH_FILE_HEADERS {
            if let Some(target) = line.strip_prefix(header) {
                let target = target.trim();
                if !target.is_empty() {
                    paths.push(target.to_string());
                }
                break;
            }
        }
    }
    if paths.is_empty() {
        None
    } else {
        Some(paths)
    }
}

/// True when a bash command references a sensitive path. The path rule is
/// read over commands: every path-like token (absolute, ~-rooted, relative
/// with a slash, or a bare `.env*`) is checked with [`is_sensitive_path`].
/// Plain words ("key", "monkey") are not paths and never match. (rules.js:235)
pub fn command_touches_sensitive_path(command: &str, home: &str) -> bool {
    RE_SENSITIVE_SPLIT
        .split(command)
        .any(|token| {
            if token.is_empty() {
                return false;
            }
            let path_like = token.starts_with('/')
                || token.starts_with('~')
                || token.starts_with("./")
                || token.starts_with("../")
                || token.contains('/');
            if !path_like && !token.starts_with(".env") {
                return false;
            }
            is_sensitive_path(token, home)
        })
}

/// Split a command into pipeline/chain segments (`|`, `;`, `&`, newline),
/// exactly like JS `String.split(/[|;&\n]+/)` (keeps leading/trailing empty
/// strings, collapses runs). (rules.js:150)
pub fn segments(command: &str) -> Vec<&str> {
    RE_SEGMENTS.split(command).collect()
}

// ---------------------------------------------------------------------------
// BASH ESCALATION SAFETY. (rules.js:247-592)
//
// A danger-full-access bash escalation carries no target path, so the command
// itself is the target. `judge_bash_escalation` parses it (shell-quote aware,
// conservative) and decides whether every path-like token stays inside $HOME.
// Dangerous commands never reach it: DANGEROUS_BASH_RULES runs first in
// judge (step 1b of decideRequest).
// ---------------------------------------------------------------------------

/// One token of a parsed segment. `raw` keeps the SHELL_ESCAPE sentinel
/// convention of the JS tokenizer: an escaped character is stored as
/// `\u{0}` followed by the character.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    Word(String),
    Redirect(String),
}

/// Judge a danger-full-access bash escalation. Ok(()) means safe to allow
/// once; Err(rule) is the defer rule. (rules.js:289)
pub fn judge_bash_escalation(
    command: &str,
    session_cwd: Option<&str>,
    home: &str,
) -> Result<(), &'static str> {
    let Some(parsed) = tokenize_shell_command(command) else {
        return Err("defer.bash-unparseable");
    };
    let mut vars: HashMap<String, String> = HashMap::new();
    // Base directory for relative tokens: the session cwd, moved by every
    // `cd <path>` segment that resolves inside $HOME. None = unknown.
    let mut base_dir: Option<String> = match session_cwd {
        Some(cwd) if cwd.starts_with('/') => Some(cwd.to_string()),
        _ => None,
    };
    for segment in &parsed {
        if segment.is_empty() {
            continue;
        }
        // Assignment prefixes at the head of a segment: `F=x cmd args`.
        let mut at = 0;
        while at < segment.len() {
            let Token::Word(raw) = &segment[at] else { break };
            let Some(caps) = RE_ASSIGNMENT.captures(raw) else { break };
            let (Some(name), Some(value)) = (caps.get(1), caps.get(2)) else {
                break; // unreachable: the pattern always captures both groups.
            };
            let name = name.as_str().to_string();
            let Some(expanded) = expand_shell_word(value.as_str(), &vars, home) else {
                return Err("defer.escalation-target-unknown");
            };
            judge_path_value(&expanded, base_dir.as_deref(), home)?;
            vars.insert(name, expanded);
            at += 1;
        }
        // A `cd <path>` segment moves the base directory for later segments.
        let is_cd = at == 0
            && matches!(segment.first(), Some(Token::Word(w)) if w == "cd");
        if is_cd && segment.len() >= 2 && matches!(segment.get(1), Some(Token::Word(_))) {
            let Token::Word(target_raw) = &segment[1] else {
                unreachable!("checked above");
            };
            let Some(expanded) = expand_shell_word(target_raw, &vars, home) else {
                return Err("defer.escalation-target-unknown");
            };
            let verdict = judge_cwd_target(&expanded, base_dir.as_deref(), home)?;
            base_dir = Some(verdict);
            at = 2; // the target is consumed; further words are checked normally.
        } else if is_cd && segment.len() == 1 {
            // A bare `cd` goes to $HOME, which is inside $HOME by definition.
            base_dir = Some(home.to_string());
            continue;
        }
        // Every remaining word, and every redirection target, is path-checked.
        for token in segment.iter().skip(at) {
            let raw = match token {
                Token::Word(r) | Token::Redirect(r) => r,
            };
            let Some(expanded) = expand_shell_word(raw, &vars, home) else {
                return Err("defer.escalation-target-unknown");
            };
            judge_path_value(&expanded, base_dir.as_deref(), home)?;
        }
    }
    Ok(())
}

/// Resolve a `cd` target: it must be inside $HOME and not a sensitive path.
/// Flags (`cd -`) cannot be resolved and defer. (rules.js:355)
fn judge_cwd_target(value: &str, base_dir: Option<&str>, home: &str) -> Result<String, &'static str> {
    if value.is_empty() || value.starts_with('-') {
        return Err("defer.escalation-target-unknown");
    }
    let target = if !value.starts_with('/') {
        let Some(base) = base_dir else {
            return Err("defer.escalation-target-unknown");
        };
        resolve(base, value)
    } else {
        value.to_string()
    };
    if is_sensitive_path(&target, home) {
        return Err("defer.bash.sensitive-path");
    }
    if !is_inside_home(&target, home) {
        return Err("defer.escalation-outside-home");
    }
    Ok(target)
}

/// Check one expanded word: sensitive path → defer; a /dev pseudo-path →
/// harmless; absolute path outside $HOME → defer; a relative path resolves
/// against `base_dir` when one is known, and the resolved path must still
/// pass the sensitive check and stay inside $HOME. Without a base directory a
/// relative path defers (conservative). Non-path-like words pass. (rules.js:376)
fn judge_path_value(value: &str, base_dir: Option<&str>, home: &str) -> Result<(), &'static str> {
    if !is_path_like_token(value) {
        return Ok(());
    }
    if is_sensitive_path(value, home) {
        return Err("defer.bash.sensitive-path");
    }
    if is_harmless_dev_path(value) {
        return Ok(());
    }
    if value.starts_with('/') {
        return if is_inside_home(value, home) {
            Ok(())
        } else {
            Err("defer.escalation-outside-home")
        };
    }
    let Some(base) = base_dir else {
        return Err("defer.escalation-target-unknown");
    };
    let resolved = resolve(base, value);
    if is_sensitive_path(&resolved, home) {
        return Err("defer.bash.sensitive-path");
    }
    if is_inside_home(&resolved, home) {
        Ok(())
    } else {
        Err("defer.escalation-outside-home")
    }
}

/// True for the /dev pseudo-paths that are never "outside $HOME": /dev/null,
/// /dev/stdout, /dev/stderr and /dev/fd/N. (rules.js:397)
fn is_harmless_dev_path(value: &str) -> bool {
    RE_DEV_PSEUDO.is_match(value) || RE_DEV_FD.is_match(value)
}

/// True for tokens that name a filesystem path: they start with /, ~, ./ or
/// ../, or contain a / and an extension. `scheme://` URLs are not filesystem
/// paths and never match. (rules.js:406)
fn is_path_like_token(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if RE_SCHEME.is_match(value) {
        return false;
    }
    if value.starts_with('/')
        || value.starts_with('~')
        || value.starts_with("./")
        || value.starts_with("../")
    {
        return true;
    }
    let base = value.rsplit_once('/').map_or(value, |(_, b)| b);
    value.contains('/') && RE_EXTENSION.is_match(base)
}

/// Expand one token's shell syntax against the same-command assignments:
/// a leading `~`, `$HOME`, `$VAR` and `${VAR}` resolve; an escaped character
/// (SHELL_ESCAPE sentinel from the tokenizer) stays literal. `$1`, bare `$`
/// and unknown variables are unresolvable → None. (rules.js:421)
fn expand_shell_word(raw: &str, vars: &HashMap<String, String>, home: &str) -> Option<String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == SHELL_ESCAPE {
            if i + 1 >= chars.len() {
                return None;
            }
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '~' && i == 0 {
            if chars.len() == 1 || chars[1] == '/' {
                out.push_str(home);
                i += 1;
                continue;
            }
            return None; // `~user` forms: not ours to resolve.
        }
        if c == '$' {
            if i + 1 < chars.len() && chars[i + 1] == '{' {
                let rel = chars[i + 2..].iter().position(|&x| x == '}')?;
                let end = i + 2 + rel;
                let name: String = chars[i + 2..end].iter().collect();
                if !RE_VARNAME.is_match(&name) {
                    return None;
                }
                let value = lookup_shell_var(&name, vars, home)?;
                out.push_str(&value);
                i = end + 1;
                continue;
            }
            // `$VAR`: bare `$` or a name that does not start with a letter/
            // underscore is unresolvable (rules.js:452-453).
            let mut j = i + 1;
            if j >= chars.len() || !(chars[j].is_ascii_alphabetic() || chars[j] == '_') {
                return None;
            }
            let name_start = j;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let name: String = chars[name_start..j].iter().collect();
            let value = lookup_shell_var(&name, vars, home)?;
            out.push_str(&value);
            i = j;
            continue;
        }
        out.push(c);
        i += 1;
    }
    Some(out)
}

/// $HOME comes from the caller; other names from the command's assignments.
/// (rules.js:467)
fn lookup_shell_var(name: &str, vars: &HashMap<String, String>, home: &str) -> Option<String> {
    if name == "HOME" {
        return Some(home.to_string());
    }
    vars.get(name).cloned()
}

/// Split a command into unquoted segments (`|`, `;`, `&`, newline) and tokens,
/// honouring single quotes, double quotes and backslash escapes. Returns the
/// segments, or None when the command does not parse: unbalanced quotes,
/// command substitution `$(`, subshell parentheses, backticks, comments or
/// heredocs. (rules.js:479)
fn tokenize_shell_command(command: &str) -> Option<Vec<Vec<Token>>> {
    if command.is_empty() {
        return None;
    }
    if command.contains('`') || command.contains("$(") {
        return None;
    }
    let chars: Vec<char> = command.chars().collect();
    let mut segments: Vec<Vec<Token>> = vec![Vec::new()];
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' || c == '\r' {
            i += 1;
            continue;
        }
        if c == '|' || c == ';' || c == '&' || c == '\n' {
            // `&&`, `||`, `;;` collapse into the empty segment, dropped later.
            segments.push(Vec::new());
            i += 1;
            continue;
        }
        if c == '(' || c == ')' || c == '#' {
            return None;
        }
        if c == '>' || c == '<' {
            let mut op = String::new();
            op.push(c);
            i += 1;
            while i < chars.len() && chars[i] == c && op.chars().count() < 3 {
                op.push(c);
                i += 1;
            }
            if op.starts_with("<<") {
                return None; // heredoc: body not parsed.
            }
            if i < chars.len() && chars[i] == '&' {
                op.push('&'); // `>&2` fd duplication.
                i += 1;
            }
            while i < chars.len() && is_shell_whitespace(chars[i]) {
                i += 1; // `> file` and `>file`.
            }
            let (target, end) = read_shell_word(&chars, i)?;
            segments.last_mut()?.push(Token::Redirect(target));
            i = end;
            continue;
        }
        let (raw, end) = read_shell_word(&chars, i)?;
        segments.last_mut()?.push(Token::Word(raw));
        i = end;
    }
    Some(segments)
}

/// Read one word starting at `start` (quote-aware), returning `(raw, end)` or
/// None when it cannot be read (unbalanced quote, `$(`, subshell). Escaped
/// characters are stored as SHELL_ESCAPE + the escaped character. (rules.js:520)
fn read_shell_word(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut i = start;
    let mut raw = String::new();
    let mut started = false;
    while i < chars.len() {
        let c = chars[i];
        if is_shell_whitespace(c) {
            break;
        }
        if c == '\'' || c == '"' {
            let (text, end) = read_shell_quoted(chars, i)?;
            raw.push_str(&text);
            i = end;
            started = true;
            continue;
        }
        if c == '\\' {
            if i + 1 >= chars.len() {
                return None;
            }
            raw.push(SHELL_ESCAPE);
            raw.push(chars[i + 1]);
            i += 2;
            started = true;
            continue;
        }
        if c == '|' || c == ';' || c == '&' || c == '\n' || c == '<' || c == '>' {
            break;
        }
        if c == '(' || c == ')' {
            return None; // subshell: not parsed.
        }
        if c == '$' && i + 1 < chars.len() && chars[i + 1] == '(' {
            return None; // command substitution.
        }
        raw.push(c);
        i += 1;
        started = true;
    }
    if !started {
        return None;
    }
    Some((raw, i))
}

/// Read a quoted section starting at `start`. Single quotes are literal — but
/// `$` and a leading `~` are escaped so expansion keeps them literal. Inside
/// double quotes, backslash escapes `$ " \`` and the expansion of `$VAR` is
/// left to expand_shell_word. Returns `(text, end)` or None when the quote is
/// unbalanced. (rules.js:560)
fn read_shell_quoted(chars: &[char], start: usize) -> Option<(String, usize)> {
    let quote = chars[start];
    if quote == '\'' {
        let mut i = start + 1;
        let mut text = String::new();
        while i < chars.len() && chars[i] != '\'' {
            if chars[i] == '$' {
                text.push(SHELL_ESCAPE);
                text.push('$');
            } else {
                text.push(chars[i]);
            }
            i += 1;
        }
        if i >= chars.len() {
            return None; // unbalanced.
        }
        if text.starts_with('~') {
            text.insert(0, SHELL_ESCAPE); // literal `~'…'`.
        }
        return Some((text, i + 1));
    }
    // Double quotes.
    let mut i = start + 1;
    let mut text = String::new();
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            return Some((text, i + 1));
        }
        if c == '\\' && i + 1 < chars.len() && "$\\\"`".contains(chars[i + 1]) {
            text.push(SHELL_ESCAPE);
            text.push(chars[i + 1]);
            i += 2;
            continue;
        }
        text.push(c);
        i += 1;
    }
    None // unbalanced.
}

fn is_shell_whitespace(c: char) -> bool {
    c == ' ' || c == '\t' || c == '\r'
}

// ---------------------------------------------------------------------------
// DANGEROUS-COMMAND MATCHERS. (rules.js:594-648)
// ---------------------------------------------------------------------------

/// True when any segment runs `rm` with both recursive and force flags
/// (`-rf`, `-fr`, `-r -f`, combined short flags, `--recursive --force`).
/// (rules.js:598)
pub fn match_rm_recursive_force(command: &str) -> bool {
    for segment in segments(command) {
        let tokens: Vec<&str> = RE_WS_SPLIT.split(segment).collect();
        let Some(at) = tokens.iter().position(|t| *t == "rm") else {
            continue;
        };
        let mut recursive = false;
        let mut force = false;
        for token in tokens.iter().skip(at + 1) {
            if *token == "--" {
                break;
            }
            if let Some(long) = token.strip_prefix("--") {
                if long.starts_with("recursive") {
                    recursive = true;
                } else if long.starts_with("force") {
                    force = true;
                }
                continue;
            }
            if token.len() > 1 && token.starts_with('-') {
                if token.contains('r') {
                    recursive = true;
                }
                if token.contains('f') {
                    force = true;
                }
                continue;
            }
            break;
        }
        if recursive && force {
            return true;
        }
    }
    false
}

/// True when any segment runs `chmod -R` or `chown -R` with an absolute target
/// outside $HOME. Relative targets (a project directory) are assumed to stay
/// inside the workspace and do not match. (rules.js:629)
pub fn match_recursive_chmod_chown_outside_home(command: &str, home: &str) -> bool {
    for segment in segments(command) {
        let tokens: Vec<&str> = RE_WS_SPLIT.split(segment).collect();
        let Some(at) = tokens
            .iter()
            .position(|t| *t == "chmod" || *t == "chown")
        else {
            continue;
        };
        let mut recursive = false;
        let mut targets = Vec::new();
        for token in tokens.iter().skip(at + 1) {
            if *token == "-R" || *token == "--recursive" || RE_CHMOD_R.is_match(token) {
                recursive = true;
                continue;
            }
            if token.starts_with('-') {
                continue;
            }
            targets.push(*token);
        }
        if !recursive {
            continue;
        }
        if targets.iter().any(|target| is_outside_home(target, home)) {
            return true;
        }
    }
    false
}
