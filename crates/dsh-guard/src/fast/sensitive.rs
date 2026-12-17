//! Zero-copy sensitive-path helpers for the fast judge (piece 3c).
//!
//! The literal judge (`crate::rules`) allocates several `String`s per path it
//! checks: `join`, `basename`, `to_lowercase`, and the resolved-path clone.
//! These helpers keep the same decisions but borrow the input wherever the
//! operation does not change the bytes.
//!
//! The basename matchers are exact ports of rules.js:71-76 and
//! rules.js:199-217.

use std::borrow::Cow;

use crate::fast::paths::{basename_cow, normalize_cow, resolve_path_cow};
use crate::rules::SENSITIVE_HOME_DIRS;

/// True when the lowercased basename matches any sensitive matcher.
/// (rules.js:199-217)
fn sensitive_basename(base: &str) -> bool {
    base.starts_with(".env") || base.ends_with(".pem") || base.contains("key") || base.contains("credential")
}

/// The basename of a path, lowercased, without allocating when the basename is
/// already lowercase. (rules.js:213)
fn lower_basename(p: &str) -> Cow<'_, str> {
    let base = basename_cow(p);
    if base.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(base.to_lowercase())
    } else {
        base
    }
}

/// True when `resolved` is `join(home, dir)` or lives under it, comparing
/// slices instead of building the prefix string.
///
/// Equivalent to the literal check `resolved == prefix ||
/// resolved.starts_with(&format!("{prefix}/"))` with
/// `prefix = join(&[home, dir])`: when `home` is already normal,
/// `normalize_cow` borrows it and `join(home, dir)` is exactly
/// `home + "/" + dir`, so the slice compare below decides it with no
/// allocation. When home itself needs normalizing (rare), fall back to the
/// literal allocating comparison so the semantics stay identical.
fn under_sensitive_dir(resolved: &str, home: &str, dir: &str) -> bool {
    match normalize_cow(home) {
        Cow::Borrowed(_) => {
            let Some(rest) = resolved.strip_prefix(home) else {
                return false;
            };
            let Some(rest) = rest.strip_prefix('/') else {
                return false;
            };
            let Some(after) = rest.strip_prefix(dir) else {
                return false;
            };
            after.is_empty() || after.starts_with('/')
        }
        Cow::Owned(_) => {
            let prefix = crate::posix_path::join(&[home, dir]);
            resolved == prefix || resolved.starts_with(&format!("{prefix}/"))
        }
    }
}

/// True for paths under a sensitive $HOME directory or with a sensitive
/// basename. (rules.js:197-217)
pub fn is_sensitive_path_fast(target: &str, home: &str) -> bool {
    if target.trim().is_empty() {
        return false;
    }
    let resolved = resolve_path_cow(target, home);
    if let Some(resolved) = &resolved {
        for dir in SENSITIVE_HOME_DIRS {
            if under_sensitive_dir(resolved, home, dir) {
                return true;
            }
        }
    }
    // The basename matchers run over the raw target and the normalized path
    // (same order as the literal `candidates` vec, without building it).
    if sensitive_basename(&lower_basename(target)) {
        return true;
    }
    if let Some(resolved) = &resolved {
        if resolved != target && sensitive_basename(&lower_basename(resolved)) {
            return true;
        }
    }
    false
}

/// True when a bash command references a sensitive path. (rules.js:244-254)
///
/// Splits the command on the JS regex `[\s;|&()'"`<>]+` and checks each
/// path-like token with [`is_sensitive_path_fast`].
pub fn command_touches_sensitive_path_fast(command: &str, home: &str) -> bool {
    split_sensitive_tokens(command)
        .into_iter()
        .filter(|token| !token.is_empty())
        .any(|token| {
            let path_like = token.starts_with('/')
                || token.starts_with('~')
                || token.starts_with("./")
                || token.starts_with("../")
                || token.contains('/');
            if !path_like && !token.starts_with(".env") {
                return false;
            }
            is_sensitive_path_fast(token, home)
        })
}

/// True when `c` is one of JavaScript's `\s` code points (the exact class of
/// `RE_SENSITIVE_SPLIT` in rules.rs, which differs from Rust's
/// `char::is_whitespace`: JS splits on U+FEFF and not on U+0085).
fn is_js_split_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{FEFF}'
            | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}'
            | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// Split a command into tokens on `[\s;|&()'"`<>]+`, like the JS
/// `String.split` in rules.js:246. Returns an iterator of `&str` slices.
fn split_sensitive_tokens<'a>(command: &'a str) -> impl Iterator<Item = &'a str> {
    command
        .split(|c: char| {
            is_js_split_ws(c) || matches!(c, ';' | '|' | '&' | '(' | ')' | '\'' | '"' | '`' | '<' | '>')
        })
        .filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_basename_matches() {
        assert!(sensitive_basename(".env"));
        assert!(sensitive_basename("key.pem"));
        assert!(sensitive_basename("mykey.txt"));
        assert!(sensitive_basename("credential.json"));
        assert!(!sensitive_basename("readme.md"));
    }

    #[test]
    fn sensitive_path_detects_ssh() {
        let home = "/home/test";
        assert!(is_sensitive_path_fast("/home/test/.ssh/id_rsa", home));
        assert!(is_sensitive_path_fast("~/.ssh/config", home));
        assert!(!is_sensitive_path_fast("/home/test/notes.txt", home));
    }

    #[test]
    fn sensitive_path_relative_basename() {
        let home = "/home/test";
        assert!(is_sensitive_path_fast(".env", home));
        assert!(is_sensitive_path_fast("config/key.pem", home));
        assert!(!is_sensitive_path_fast("notes.txt", home));
    }

    #[test]
    fn command_sensitive_path() {
        let home = "/home/test";
        assert!(command_touches_sensitive_path_fast("cat /home/test/.ssh/id_rsa", home));
        assert!(command_touches_sensitive_path_fast("echo .env.local", home));
        assert!(!command_touches_sensitive_path_fast("ls -la", home));
    }

    #[test]
    fn split_tokens_matches_js_split() {
        let tokens: Vec<_> = split_sensitive_tokens("a;b|c'd'e\"f`g<h>i").collect();
        assert_eq!(tokens, vec!["a", "b", "c", "d", "e", "f", "g", "h", "i"]);
    }
}

/// Borrowed version of `crate::rules::patch_file_paths`: returns slices of the
/// input instead of owned `String`s. (rules.js:214)
pub fn patch_file_paths_fast<'a>(input: &'a str) -> Option<Vec<&'a str>> {
    let mut paths = Vec::new();
    let mut offset = 0;
    for line in input.split('\n') {
        for header in crate::rules::PATCH_FILE_HEADERS {
            if let Some(target) = line.strip_prefix(header) {
                let trimmed = target.trim();
                if !trimmed.is_empty() {
                    // Find where trimmed starts within target.
                    let leading_ws = target.len() - target.trim_start().len();
                    let start = offset + header.len() + leading_ws;
                    let end = start + trimmed.len();
                    paths.push(&input[start..end]);
                }
                break;
            }
        }
        offset += line.len() + 1; // +1 for the newline.
    }
    if paths.is_empty() {
        None
    } else {
        Some(paths)
    }
}

#[cfg(test)]
mod patch_tests {
    use super::*;

    #[test]
    fn patch_file_paths_borrowed() {
        let input = "*** Add File: src/main.rs\n*** Update File: src/lib.rs\n";
        let paths = patch_file_paths_fast(input).unwrap();
        assert_eq!(paths, vec!["src/main.rs", "src/lib.rs"]);
    }

    #[test]
    fn patch_file_paths_empty_returns_none() {
        assert!(patch_file_paths_fast("no headers here").is_none());
    }
}
