//! POSIX path helpers matching Node's `path.posix` (what `path` resolves to on
//! Linux) for the functions the judge uses: `join`, `resolve`, `basename`,
//! `normalize`. Only the behaviors rules.js exercises are ported. All
//! expectations below were verified against node v24.24.0.
//!
//! Node's trailing-slash behavior differs per function and is reproduced
//! here: `normalize` and `join` keep one trailing slash (`/a/b/` stays
//! `/a/b/`), while `resolve` strips it (`resolve("/home", "b/")` →
//! `/home/b`) because resolve rebuilds the path segment by segment.

/// Normalize like `path.posix.normalize`: resolves `.` and `..`, collapses
/// repeated slashes (Node collapses every run of leading slashes to `/`),
/// keeps one trailing slash.
pub fn normalize(p: &str) -> String {
    normalize_impl(p, true)
}

/// Normalize with optional trailing-slash preservation. `resolve` uses
/// `keep_trailing = false` (Node's resolve rebuilds segment by segment and
/// drops the trailing slash); `normalize`/`join` use `true`.
fn normalize_impl(p: &str, keep_trailing: bool) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let is_absolute = p.starts_with('/');
    // POSIX leaves leading `//` implementation-defined; Node uses `/`.
    let root = if is_absolute { "/" } else { "" };
    let mut stack: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => match stack.last() {
                // Only relative paths keep leading `..` segments; an absolute
                // path cannot rise above the root.
                Some(&"..") if !is_absolute => stack.push(".."),
                Some(_) => {
                    stack.pop();
                }
                None if !is_absolute => stack.push(".."),
                None => {}
            },
            other => stack.push(other),
        }
    }
    let mut out = String::from(root);
    out.push_str(&stack.join("/"));
    if out.is_empty() {
        out.push('.');
    }
    if keep_trailing && p.ends_with('/') && out != "/" {
        out.push('/');
    }
    out
}

/// `path.posix.join`: skip empty parts, concatenate the rest with `/`, then
/// normalize (trailing slash preserved, like Node). No non-empty part yields
/// `.`.
pub fn join(parts: &[&str]) -> String {
    let nonempty: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    if nonempty.is_empty() {
        return ".".to_string();
    }
    normalize_impl(&nonempty.join("/"), true)
}

/// `path.posix.resolve(base, target)` for an absolute `base`: an absolute
/// `target` replaces the base entirely, otherwise the target is appended and
/// the result normalized without the trailing slash (like Node).
pub fn resolve(base: &str, target: &str) -> String {
    if target.starts_with('/') {
        normalize_impl(target, false)
    } else {
        let mut joined = String::from(base);
        joined.push('/');
        joined.push_str(target);
        normalize_impl(&joined, false)
    }
}

/// `path.posix.basename`: strip trailing slashes, then take the last segment.
/// Empty (or all-slash) input yields the empty string.
pub fn basename(p: &str) -> String {
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    match trimmed.rfind('/') {
        Some(i) => trimmed[i + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_matches_node_posix() {
        // Every expectation verified with `node -e 'path.posix.normalize(x)'`.
        assert_eq!(normalize(""), ".");
        assert_eq!(normalize("/"), "/");
        assert_eq!(normalize("//"), "/");
        assert_eq!(normalize("///"), "/");
        assert_eq!(normalize("//foo"), "/foo");
        assert_eq!(normalize("/a/b/../c"), "/a/c");
        assert_eq!(normalize("/a/.."), "/");
        assert_eq!(normalize("/../.."), "/");
        assert_eq!(normalize("../a"), "../a");
        assert_eq!(normalize("../../.."), "../../..");
        assert_eq!(normalize("/a/b/"), "/a/b/");
        assert_eq!(normalize("/a/b//"), "/a/b/");
        assert_eq!(normalize("/a/b/."), "/a/b");
        assert_eq!(normalize("/a/b/./"), "/a/b/");
        assert_eq!(normalize("./"), "./");
        assert_eq!(normalize("../"), "../");
        assert_eq!(normalize("/."), "/");
        assert_eq!(normalize("/a/../"), "/");
        assert_eq!(normalize("./x"), "x");
        assert_eq!(normalize("."), ".");
        assert_eq!(normalize("/home/jkzero/../etc/passwd"), "/home/etc/passwd");
        assert_eq!(normalize("/home/jkzero/../../etc/passwd"), "/etc/passwd");
        assert_eq!(normalize("/home//jkzero/./x"), "/home/jkzero/x");
    }

    #[test]
    fn join_resolve_basename_match_node() {
        // Verified with `node -e 'path.posix.<fn>(...)'`.
        assert_eq!(join(&["/home/jkzero", ".ssh"]), "/home/jkzero/.ssh");
        assert_eq!(join(&["/home/jkzero", "/"]), "/home/jkzero/");
        assert_eq!(join(&["", ""]), ".");
        assert_eq!(join(&["/home/jkzero", ""]), "/home/jkzero");
        assert_eq!(join(&[".", "."]), ".");
        assert_eq!(resolve("/home/jkzero", "rust-lab"), "/home/jkzero/rust-lab");
        assert_eq!(resolve("/home/jkzero", "../../etc/x"), "/etc/x");
        assert_eq!(resolve("/home/jkzero", "/etc/x"), "/etc/x");
        assert_eq!(resolve("/home/jkzero", "b/"), "/home/jkzero/b");
        assert_eq!(resolve("/home/jkzero", ""), "/home/jkzero");
        assert_eq!(resolve("/home/jkzero", "."), "/home/jkzero");
        assert_eq!(resolve("/home/jkzero", "./"), "/home/jkzero");
        assert_eq!(resolve("/home/jkzero", "//foo"), "/foo");
        assert_eq!(resolve("/home/jkzero", "/"), "/");
        assert_eq!(resolve("/a/b/c", "x/y/.."), "/a/b/c/x");
        assert_eq!(basename("/a/b/c.txt"), "c.txt");
        assert_eq!(basename("/a/b/"), "b");
        assert_eq!(basename("/"), "");
        assert_eq!(basename(""), "");
        assert_eq!(basename("/a/b/.."), "..");
    }
}