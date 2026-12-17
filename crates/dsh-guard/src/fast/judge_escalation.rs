//! Zero-copy bash escalation judge for the fast judge (piece 3c).
//!
//! `judge_bash_escalation_fast` mirrors `crate::rules::judge_bash_escalation`
//! but uses [`crate::fast::shell::tokenize_shell_command`] (borrowed tokens)
//! and a small fixed-capacity array for same-command variable assignments
//! instead of a `HashMap<String, String>`.

use std::borrow::Cow;

use crate::fast::paths::{is_inside_home, normalize_cow};
use crate::fast::sensitive::is_sensitive_path_fast;
use crate::fast::shell::{tokenize_shell_command, ShellToken, SHELL_ESCAPE};


/// One shell variable assignment: name and expanded value. Names are borrowed
/// from the command (they live as long as the command string).
#[derive(Clone)]
struct Var<'a> {
    name: &'a str,
    value: String,
}

/// True when `c` is JS whitespace (rules.js:248-251).
fn is_js_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{a0}' | '\u{feff}')
        || matches!(c as u32, 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000)
}

/// Parse an escalation mode from the reason string. Returns `None` when the
/// reason is not a sandbox escalation ask. (rules.js:160-163)
pub fn escalation_mode_fast(reason: Option<&str>) -> Option<&str> {
    let reason = reason?;
    let rest = reason.strip_prefix("escalate sandbox to ")?;
    let mut end = 0;
    let bytes = rest.as_bytes();
    while end < bytes.len() && (bytes[end].is_ascii_lowercase() || bytes[end] == b'-') {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    let mode = &rest[..end];
    let after = &rest[end..];
    match after.chars().next() {
        None => Some(mode),
        Some(':') => Some(mode),
        Some(c) if is_js_whitespace(c) => Some(mode),
        Some(_) => None,
    }
}

/// True for the /dev pseudo-paths that are never "outside $HOME".
/// (rules.js:406-408)
fn is_harmless_dev_path(value: &str) -> bool {
    let rest = match value.strip_prefix("/dev/") {
        Some(r) => r,
        None => return false,
    };
    matches!(rest, "null" | "stdout" | "stderr")
        || (rest.starts_with("fd/") && rest[3..].bytes().all(|b| b.is_ascii_digit()) && !rest[3..].is_empty())
}

/// True for tokens that name a filesystem path. (rules.js:415-425)
fn is_path_like_token(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if has_scheme_prefix(value) {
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
    value.contains('/') && has_extension(base)
}

/// True when `value` starts with `scheme://` (rules.rs RE_SCHEME:
/// `^[A-Za-z][A-Za-z0-9+.\-]*://`). The literal rejects scheme URLs before
/// the prefix checks, so `/x://y` IS path-like (starts with `/`) while
/// `x://y` is not.
fn has_scheme_prefix(value: &str) -> bool {
    let b = value.as_bytes();
    if b.is_empty() || !b[0].is_ascii_alphabetic() {
        return false;
    }
    let mut i = 1;
    while i < b.len()
        && (b[i].is_ascii_alphanumeric() || b[i] == b'+' || b[i] == b'.' || b[i] == b'-')
    {
        i += 1;
    }
    value[i..].starts_with("://")
}

/// True when `base` has a file extension: `.ext` at the END of the basename
/// (rules.rs RE_EXTENSION: `\.[A-Za-z0-9]+$`). A dot anywhere else — like the
/// `.` in `con.execute(...)` inside a quoted word — does NOT make a token
/// path-like; judging one resolves its embedded `..` segments and can escape
/// $HOME (differential corpus 2, escaping-path cases).
fn has_extension(base: &str) -> bool {
    match base.rfind('.') {
        Some(i) => {
            let rest = &base[i + 1..];
            !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        None => false,
    }
}

/// Check one expanded word. (rules.js:385-400)
fn judge_path_value(value: &str, base_dir: Option<&str>, home: &str) -> Result<(), &'static str> {
    if !is_path_like_token(value) {
        return Ok(());
    }
    if is_sensitive_path_fast(value, home) {
        return Err("defer.bash.sensitive-path");
    }
    if is_harmless_dev_path(value) {
        return Ok(());
    }
    if value.starts_with('/') {
        // Normalize before the containment check: the literal isInsideHome
        // resolves (normalizes `.`/`..`) first, so `/home/x/../../etc/y` is
        // outside $HOME even though it prefix-matches the raw home string.
        let normalized = normalize_cow(value);
        return if is_inside_home(&normalized, home) {
            Ok(())
        } else {
            Err("defer.escalation-outside-home")
        };
    }
    let Some(base) = base_dir else {
        return Err("defer.escalation-target-unknown");
    };
    let resolved = crate::posix_path::resolve(base, value);
    if is_sensitive_path_fast(&resolved, home) {
        return Err("defer.bash.sensitive-path");
    }
    if is_inside_home(&resolved, home) {
        Ok(())
    } else {
        Err("defer.escalation-outside-home")
    }
}

/// Resolve a `cd` target. (rules.js:364-376)
fn judge_cwd_target(value: &str, base_dir: Option<&str>, home: &str) -> Result<String, &'static str> {
    if value.is_empty() || value.starts_with('-') {
        return Err("defer.escalation-target-unknown");
    }
    let target = if !value.starts_with('/') {
        let Some(base) = base_dir else {
            return Err("defer.escalation-target-unknown");
        };
        crate::posix_path::resolve(base, value)
    } else {
        // Normalize: `cd /home/x/../../etc` must be judged as /etc, the same
        // way the literal isInsideHome resolves before its prefix check.
        normalize_cow(value).into_owned()
    };
    if is_sensitive_path_fast(&target, home) {
        return Err("defer.bash.sensitive-path");
    }
    if !is_inside_home(&target, home) {
        return Err("defer.escalation-outside-home");
    }
    Ok(target)
}

/// Expand one token against the same-command assignments. (rules.js:428-473)
fn expand_shell_word<'a>(
    raw: &'a str,
    vars: &[Var<'a>],
    home: &'a str,
) -> Option<Cow<'a, str>> {
    // Identity fast path: no SHELL_ESCAPE sentinel, no `$` expansion and no
    // leading `~` (which substitutes home) — the word expands to itself, so
    // borrow the input instead of building a String.
    if !raw.contains(SHELL_ESCAPE) && !raw.contains('$') && !raw.starts_with('~') {
        return Some(Cow::Borrowed(raw));
    }
    let mut out = String::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == SHELL_ESCAPE {
            if i + 1 >= bytes.len() {
                return None;
            }
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if c == '~' && i == 0 {
            if bytes.len() == 1 || bytes[1] == b'/' {
                out.push_str(home);
                i += 1;
                continue;
            }
            return None;
        }
        if c == '$' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                let rel = raw[i + 2..].find('}')?;
                let end = i + 2 + rel;
                let name = &raw[i + 2..end];
                if !is_var_name(name) {
                    return None;
                }
                let value = lookup_shell_var(name, vars, home)?;
                out.push_str(&value);
                i = end + 1;
                continue;
            }
            let mut j = i + 1;
            if j >= bytes.len() || !(bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
                return None;
            }
            let name_start = j;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let name = &raw[name_start..j];
            let value = lookup_shell_var(name, vars, home)?;
            out.push_str(&value);
            i = j;
            continue;
        }
        out.push(c);
        i += c.len_utf8();
    }
    Some(Cow::Owned(out))
}

fn is_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn lookup_shell_var<'a>(name: &str, vars: &'a [Var<'a>], home: &'a str) -> Option<Cow<'a, str>> {
    if name == "HOME" {
        return Some(Cow::Borrowed(home));
    }
    vars.iter().find(|v| v.name == name).map(|v| Cow::Borrowed(v.value.as_str()))
}

/// Judge a danger-full-access bash escalation with zero-copy tokens.
pub fn judge_bash_escalation_fast(
    command: &str,
    session_cwd: Option<&str>,
    home: &str,
) -> Result<(), &'static str> {
    let Some(parsed) = tokenize_shell_command(command) else {
        return Err("defer.bash-unparseable");
    };
    let mut vars: Vec<Var> = Vec::new();
    let mut base_dir: Option<String> = match session_cwd {
        Some(cwd) if cwd.starts_with('/') => Some(cwd.to_string()),
        _ => None,
    };
    for segment in &parsed {
        if segment.is_empty() {
            continue;
        }
        let mut at = 0;
        while at < segment.len() {
            let ShellToken::Word(raw) = &segment[at] else { break };
            let Some((name, value)) = parse_assignment(raw) else { break };
            let Some(expanded) = expand_shell_word(value, &vars, home) else {
                return Err("defer.escalation-target-unknown");
            };
            judge_path_value(&expanded, base_dir.as_deref(), home)?;
            vars.push(Var { name, value: expanded.into_owned() });
            at += 1;
        }
        let is_cd = at == 0
            && matches!(segment.first(), Some(ShellToken::Word(w)) if w.as_ref() == "cd");
        if is_cd && segment.len() >= 2 && matches!(segment.get(1), Some(ShellToken::Word(_))) {
            let ShellToken::Word(target_raw) = &segment[1] else { unreachable!() };
            let Some(expanded) = expand_shell_word(target_raw, &vars, home) else {
                return Err("defer.escalation-target-unknown");
            };
            let verdict = judge_cwd_target(&expanded, base_dir.as_deref(), home)?;
            base_dir = Some(verdict);
            at = 2;
        } else if is_cd && segment.len() == 1 {
            base_dir = Some(home.to_string());
            continue;
        }
        for token in segment.iter().skip(at) {
            let raw = match token {
                ShellToken::Word(r) | ShellToken::Redirect(r) => r,
            };
            let Some(expanded) = expand_shell_word(raw, &vars, home) else {
                return Err("defer.escalation-target-unknown");
            };
            judge_path_value(&expanded, base_dir.as_deref(), home)?;
        }
    }
    Ok(())
}

fn parse_assignment(raw: &str) -> Option<(&str, &str)> {
    let mut chars = raw.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let mut name_end = 1;
    for (idx, c) in chars {
        if !(c.is_ascii_alphanumeric() || c == '_') {
            if c == '=' && idx == name_end {
                return Some((&raw[..name_end], &raw[name_end + 1..]));
            }
            return None;
        }
        name_end = idx + c.len_utf8();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escalation_mode_parses() {
        assert_eq!(escalation_mode_fast(Some("escalate sandbox to danger-full-access: reason")), Some("danger-full-access"));
        assert_eq!(escalation_mode_fast(Some("escalate sandbox to danger-full-access")), Some("danger-full-access"));
        assert_eq!(escalation_mode_fast(Some("not an ask")), None);
    }

    #[test]
    fn path_like_detection() {
        assert!(is_path_like_token("/abs/path"));
        assert!(is_path_like_token("~/home"));
        assert!(is_path_like_token("./rel"));
        assert!(is_path_like_token("dir/file.txt"));
        assert!(!is_path_like_token("scheme://host/path"));
        assert!(!is_path_like_token("plain"));
        // The extension must be at the END of the basename (RE_EXTENSION
        // `\.[A-Za-z0-9]+$`): a dot anywhere else does not make a token
        // path-like (corpus 2 escaping-path: `con.execute(...)` inside a
        // quoted word resolved its embedded `..` and escaped $HOME).
        assert!(!is_path_like_token("dir/con.execute(x) note"));
        assert!(is_path_like_token("dir/.hidden"));
        assert!(is_path_like_token("/x://y"));
        assert!(!is_path_like_token("x://y.txt"));
    }

    #[test]
    fn dev_paths_harmless() {
        assert!(is_harmless_dev_path("/dev/null"));
        assert!(is_harmless_dev_path("/dev/stdout"));
        assert!(is_harmless_dev_path("/dev/fd/3"));
        assert!(!is_harmless_dev_path("/dev/zero"));
    }

    #[test]
    fn var_name_validation() {
        assert!(is_var_name("FOO"));
        assert!(is_var_name("_bar"));
        assert!(!is_var_name("1FOO"));
        assert!(!is_var_name("foo-bar"));
    }

    #[test]
    fn assignment_parsing() {
        assert_eq!(parse_assignment("FOO=bar"), Some(("FOO", "bar")));
        assert_eq!(parse_assignment("_x=1"), Some(("_x", "1")));
        assert_eq!(parse_assignment("1FOO=bar"), None);
        assert_eq!(parse_assignment("FOO"), None);
    }

    #[test]
    fn safe_bash_escalation_ok() {
        let home = "/home/test";
        assert!(judge_bash_escalation_fast("ls -la", None, home).is_ok());
        assert!(judge_bash_escalation_fast("echo hi > /home/test/out.txt", None, home).is_ok());
    }

    #[test]
    fn outside_home_defers() {
        let home = "/home/test";
        assert_eq!(
            judge_bash_escalation_fast("cat /etc/passwd", None, home),
            Err("defer.escalation-outside-home")
        );
    }

    #[test]
    fn unparseable_defers() {
        let home = "/home/test";
        assert_eq!(
            judge_bash_escalation_fast("echo 'hello", None, home),
            Err("defer.bash-unparseable")
        );
    }
}
