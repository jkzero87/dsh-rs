//! Cow-based path helpers for the fast judge (piece 3c).
//!
//! The literal judge (`crate::rules`) allocates a fresh `String` for every
//! path it checks (join, resolve, basename). The fast judge uses `Cow` and
//! avoids allocation when the path is already normal (no `.`/`..` segments,
//! no trailing slash, no double slashes).
//!
//! Semantics mirror Node's `path.posix` exactly (verified against node
//! v24.24.0 in `posix_path.rs`): `normalize`, `join`, `resolve`, `basename`.
//! The fast versions return `Cow<str>` so the hot path (already-normal paths)
//! never allocates.

use std::borrow::Cow;

/// Normalize a path like `path.posix.normalize`, returning `Cow::Borrowed`
/// when the input is already normal.
pub fn normalize_cow(p: &str) -> Cow<'_, str> {
    // Fast path: no `.` or `..` segments, no trailing slash, no double slashes.
    // Note: a path like `/a/b` has no `.`, but `/a/.b` does, so this check is
    // conservative (some normal paths with literal dots in filenames will still
    // allocate, which is correct).
    if !p.contains("..") && !p.contains("./") && !p.contains("/.") && !p.ends_with("/.") && !p.ends_with('/') && !p.contains("//") {
        return Cow::Borrowed(p);
    }
    Cow::Owned(normalize(p))
}

/// Resolve a target path against home (like `resolvePath` in rules.js:164-170).
/// Returns `None` for empty or relative paths (without cwd).
pub fn resolve_path_cow<'a>(target: &'a str, home: &'a str) -> Option<Cow<'a, str>> {
    if target.is_empty() {
        return None;
    }
    if target == "~" {
        return Some(Cow::Borrowed(home));
    }
    if let Some(rest) = target.strip_prefix("~/") {
        if rest.is_empty() {
            return Some(Cow::Borrowed(home));
        }
        return Some(join_cow(home, rest));
    }
    if target.starts_with('/') {
        return Some(normalize_cow(target));
    }
    None // relative without cwd
}

/// Join two path segments like `path.posix.join`, returning `Cow<str>`.
pub fn join_cow<'a>(base: &'a str, rest: &'a str) -> Cow<'a, str> {
    let joined: String = if base.is_empty() {
        rest.to_string()
    } else if rest.is_empty() {
        base.to_string()
    } else {
        format!("{}/{}", base.trim_end_matches('/'), rest.trim_start_matches('/'))
    };
    Cow::Owned(normalize(&joined))
}

/// Check if a resolved path is inside home (rules.js:173-177 `isInsideHome`).
///
/// Uses `strip_prefix` + a boundary check instead of `format!("{}/", home)` so
/// the hot path never allocates the home prefix string.
pub fn is_inside_home(resolved: &str, home: &str) -> bool {
    resolved == home || resolved.strip_prefix(home).map_or(false, |rest| rest.starts_with('/'))
}

/// Check if a resolved path is outside home (rules.js:180-183 `isOutsideHome`).
pub fn is_outside_home(resolved: &str, home: &str) -> bool {
    !is_inside_home(resolved, home)
}

/// Extract the basename from a path (like `path.posix.basename`).
/// Returns `Cow<str>` borrowing from the input when possible.
pub fn basename_cow(p: &str) -> Cow<'_, str> {
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return Cow::Borrowed("");
    }
    match trimmed.rfind('/') {
        Some(i) => Cow::Borrowed(&trimmed[i + 1..]),
        None => Cow::Borrowed(trimmed),
    }
}

// Reuse the literal implementation for the slow path (normalize with `..` etc).
use crate::posix_path::normalize;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_cow_borrows_normal_paths() {
        let p = "/home/user/file.txt";
        assert!(matches!(normalize_cow(p), Cow::Borrowed(_)));
        assert_eq!(normalize_cow(p), "/home/user/file.txt");
    }

    #[test]
    fn normalize_cow_allocates_when_needed() {
        let p = "/home/user/../user/file.txt";
        assert!(matches!(normalize_cow(p), Cow::Owned(_)));
        assert_eq!(normalize_cow(p), "/home/user/file.txt");
    }

    #[test]
    fn resolve_path_cow_matches_rules() {
        let home = "/home/test";
        assert_eq!(resolve_path_cow("", home), None);
        assert_eq!(resolve_path_cow("~", home), Some(Cow::Borrowed(home)));
        assert_eq!(resolve_path_cow("~/file", home), Some(Cow::Owned("/home/test/file".to_string())));
        assert_eq!(resolve_path_cow("/abs/path", home), Some(Cow::Borrowed("/abs/path")));
        assert_eq!(resolve_path_cow("relative", home), None);
    }

    #[test]
    fn is_inside_home_checks() {
        let home = "/home/test";
        assert!(is_inside_home("/home/test", home));
        assert!(is_inside_home("/home/test/file", home));
        assert!(!is_inside_home("/home/testevil", home));
        assert!(!is_inside_home("/etc/passwd", home));
    }

    #[test]
    fn basename_cow_extracts() {
        assert_eq!(basename_cow("/a/b/c.txt"), "c.txt");
        assert_eq!(basename_cow("/a/b/"), "b");
        assert_eq!(basename_cow("/"), "");
        assert_eq!(basename_cow("file"), "file");
    }
}
