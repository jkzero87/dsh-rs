//! kit: find one item of a Rust file, with the doc comments and attributes
//! just above it.

use std::path::Path;

/// The definition keywords an item may start with.
const KEYWORDS: [&str; 7] = ["fn", "struct", "enum", "trait", "const", "static", "type"];

/// The words that may stand before the keyword. A `pub(...)` — `pub(crate)`,
/// `pub(super)`, `pub(in some::path)` — is taken as one word before the bare
/// `pub`, by `skip_modifiers`.
const MODIFIERS: [&str; 3] = ["pub", "async", "unsafe"];

/// Finds one item of a Rust file. The spec is "path#name", the path relative
/// to `repo`: it finds the line that defines `name` as fn, struct, enum,
/// trait, const, static or type, with any of pub, pub(crate), pub(super),
/// pub(in path), async or unsafe before it, the whole name. The item starts
/// at the doc comments and attributes just above that line and ends on the
/// definition line when that line ends with ";" or closes its own braces;
/// otherwise at the first later line that is the same indentation plus "}" or
/// "};". The result is a first line "path lines a-b", then the lines, each as
/// "a: text".
pub fn item(repo: &Path, spec: &str) -> Result<String, String> {
    let (path, name) = spec
        .rsplit_once('#')
        .ok_or_else(|| format!("spec '{spec}' has no '#', it must be path#name"))?;
    let full = repo.join(path);
    let text = std::fs::read_to_string(&full)
        .map_err(|_| format!("spec '{spec}' cannot be read: {}", full.display()))?;
    let lines: Vec<&str> = text.lines().collect();
    let hits: Vec<usize> = (0..lines.len()).filter(|&i| defines(lines[i], name)).collect();
    match hits.as_slice() {
        [] => Err(format!(
            "spec '{spec}': name '{name}' is not defined in {path}"
        )),
        [i] => {
            let start = start_line(&lines, *i);
            let end = end_line(&lines, *i);
            let mut out = format!("{path} lines {}-{}", start + 1, end + 1);
            for n in start..=end {
                out.push('\n');
                out.push_str(&format!("{}: {}", n + 1, lines[n]));
            }
            Ok(out)
        }
        many => {
            let nums: Vec<String> = many.iter().map(|i| (i + 1).to_string()).collect();
            Err(format!(
                "spec '{spec}': name '{name}' is defined more than once, at lines {}",
                nums.join(", ")
            ))
        }
    }
}

/// True when the line defines `name` as a keyword item, with any of the
/// modifiers before it and the whole name after the keyword.
fn defines(line: &str, name: &str) -> bool {
    let t = line.trim_start();
    if t.starts_with("//") {
        return false;
    }
    let rest = skip_modifiers(t);
    for kw in KEYWORDS {
        if let Some(r) = strip_word(rest, kw) {
            let ident: String = r
                .trim_start()
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            return ident == name;
        }
    }
    false
}

/// Removes the word `w` from the start of `s` when it is a whole word, and
/// returns the rest.
fn strip_word<'a>(s: &'a str, w: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(w)?;
    let whole = match rest.chars().next() {
        None => true,
        Some(c) => !(c.is_alphanumeric() || c == '_'),
    };
    whole.then_some(rest)
}

/// Removes the modifiers from the start of `s` and returns the rest. A
/// `pub(...)` — `pub(crate)`, `pub(super)`, `pub(in path)` — is taken as one
/// word; then the whole words of MODIFIERS, in their order.
fn skip_modifiers(s: &str) -> &str {
    let mut rest = s;
    loop {
        let mut stripped = false;
        if let Some(r) = rest.strip_prefix("pub(") {
            if let Some(close) = r.find(')') {
                rest = r[close + 1..].trim_start();
                stripped = true;
            }
        }
        if !stripped {
            for m in MODIFIERS {
                if let Some(r) = strip_word(rest, m) {
                    rest = r.trim_start();
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped {
            return rest;
        }
    }
}

/// The first line of the item: the definition line, or the doc comment and
/// attribute lines just above it.
fn start_line(lines: &[&str], i: usize) -> usize {
    let mut s = i;
    while s > 0 {
        let prev = lines[s - 1].trim_start();
        if prev.starts_with("///") || prev.starts_with("#[") || prev.starts_with("#!") {
            s -= 1;
        } else {
            break;
        }
    }
    s
}

/// True when the line defines a const, static or type: an item without
/// braces to close, whose end is a ";" and not "}".
fn is_value_item(line: &str) -> bool {
    let rest = skip_modifiers(line.trim_start());
    ["const", "static", "type"]
        .iter()
        .any(|kw| strip_word(rest, kw).is_some())
}

/// The line that ends a const, static or type: the first line, from the
/// definition line on, that ends with ";" outside a string; the line that
/// closes a multi-line string is that line. When none is found, the last
/// line.
fn value_end(lines: &[&str], i: usize) -> usize {
    let mut plain = false;
    let mut raw: Option<usize> = None;
    for j in i..lines.len() {
        let l: Vec<char> = lines[j].chars().collect();
        let mut k = 0;
        while k < l.len() {
            if let Some(n) = raw {
                if l[k] == '"' {
                    let mut h = 0;
                    while k + 1 + h < l.len() && l[k + 1 + h] == '#' {
                        h += 1;
                    }
                    if h == n {
                        raw = None;
                        k += 1 + h;
                        continue;
                    }
                }
                k += 1;
            } else if plain {
                if l[k] == '\\' {
                    k += 2;
                } else if l[k] == '"' {
                    plain = false;
                }
                k += 1;
            } else if l[k] == '"' {
                plain = true;
                k += 1;
            } else if l[k] == 'r' {
                let mut h = 0;
                while k + 1 + h < l.len() && l[k + 1 + h] == '#' {
                    h += 1;
                }
                if k + 1 + h < l.len() && l[k + 1 + h] == '"' {
                    raw = Some(h);
                    k += 2 + h;
                } else {
                    k += 1;
                }
            } else {
                k += 1;
            }
        }
        if !plain && raw.is_none() && lines[j].trim_end().ends_with(';') {
            return j;
        }
    }
    lines.len() - 1
}

/// The last line of the item: the definition line when it ends with ";" or
/// closes its own braces; for a const, static or type that does not end on
/// its definition line, the first line that ends with ";" outside a string;
/// otherwise the first later line that is the same indentation plus "}" or
/// "};", or the last line when none is found.
fn end_line(lines: &[&str], i: usize) -> usize {
    let def = lines[i].trim_end();
    if def.ends_with(';') || def.ends_with('}') {
        return i;
    }
    if is_value_item(lines[i]) {
        return value_end(lines, i);
    }
    let indent = lines[i].len() - lines[i].trim_start().len();
    for j in i + 1..lines.len() {
        let l = lines[j];
        if l.len() - l.trim_start().len() == indent && (l.trim() == "}" || l.trim() == "};") {
            return j;
        }
    }
    lines.len() - 1
}

/// One thing that changed between two texts: the name of the item and its
/// shape, the signature of a fn or the whole item of a struct, enum, trait,
/// const, static or type, or "removed" when the item is gone.
#[derive(Debug)]
pub struct Change {
    pub name: String,
    pub shape: String,
}

/// The items one text defines, in the order of their definition lines: the
/// name and the line of the definition. Items inside a `mod tests` block and
/// fns with a `#[test]` or `#[...::test]` attribute above them are left out.
fn items(lines: &[&str]) -> Vec<(String, usize)> {
    let ranges = test_ranges(lines);
    let mut out = Vec::new();
    for (i, &l) in lines.iter().enumerate() {
        if ranges.iter().any(|&(s, e)| s < i && i < e) {
            continue;
        }
        if let Some(name) = defined_name(l) {
            if is_test_fn(lines, i) {
                continue;
            }
            out.push((name, i));
        }
    }
    out
}

/// True when the line at `i` defines a fn with a `#[test]` or
/// `#[...::test]` attribute among the lines just above it.
fn is_test_fn(lines: &[&str], i: usize) -> bool {
    let rest = skip_modifiers(lines[i].trim_start());
    if strip_word(rest, "fn").is_none() {
        return false;
    }
    let s = start_line(lines, i);
    (s..i).any(|j| {
        let Some(inner) = lines[j].trim_start().strip_prefix("#[") else {
            return false;
        };
        let inner = inner.trim_end().trim_end_matches(']');
        inner == "test" || inner.ends_with("::test")
    })
}

/// The line ranges of the `mod tests` blocks, first and last line of each,
/// so the items inside them can be left out.
fn test_ranges(lines: &[&str]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (i, &l) in lines.iter().enumerate() {
        let t = l.trim_start();
        if t.starts_with("mod tests") && t.trim_end().ends_with('{') {
            let indent = l.len() - t.len();
            let mut e = lines.len() - 1;
            for j in i + 1..lines.len() {
                let lj = lines[j];
                let li = lj.len() - lj.trim_start().len();
                if li == indent && (lj.trim() == "}" || lj.trim() == "};") {
                    e = j;
                    break;
                }
            }
            out.push((i, e));
        }
    }
    out
}

/// The name the line defines, with the same keywords and modifiers as
/// `defines`, or None when it defines none.
fn defined_name(line: &str) -> Option<String> {
    let t = line.trim_start();
    if t.starts_with("//") {
        return None;
    }
    let rest = skip_modifiers(t);
    for kw in KEYWORDS {
        if let Some(r) = strip_word(rest, kw) {
            let ident: String = r
                .trim_start()
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !ident.is_empty() {
                return Some(ident);
            }
        }
    }
    None
}

/// The shape of the item defined at line `i`: for a fn, its signature, from
/// the definition line up to its "{" or ";", without them, joined with one
/// space; for any other item, its lines without comments and attributes,
/// joined with newlines.
fn shape(lines: &[&str], i: usize) -> String {
    let rest = skip_modifiers(lines[i].trim_start());
    if strip_word(rest, "fn").is_some() {
        let mut parts: Vec<&str> = Vec::new();
        for j in i..lines.len() {
            let l = lines[j];
            let cut = match (l.find('{'), l.find(';')) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            match cut {
                Some(p) => {
                    parts.push(l[..p].trim_end());
                    break;
                }
                None => parts.push(l.trim_end()),
            }
        }
        let sig: Vec<&str> = parts
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        return sig.join(" ");
    }
    let s = start_line(lines, i);
    let e = end_line(lines, i);
    let mut out: Vec<&str> = Vec::new();
    for j in s..=e {
        let t = lines[j].trim_start();
        if t.starts_with("//") || t.starts_with("#[") || t.starts_with("#!") {
            continue;
        }
        out.push(lines[j].trim_end());
    }
    out.join("\n")
}

/// The items that differ between two texts: the names that are new, that
/// have another shape or that are gone, in the order of `after`, the gone
/// ones last. A fn where only the body changed is not in it, and neither is
/// a fn with a `#[test]` attribute above it. A name defined more than once
/// in one of the two texts is left out.
pub fn changes(before: &str, after: &str) -> Vec<Change> {
    let bl: Vec<&str> = before.lines().collect();
    let al: Vec<&str> = after.lines().collect();
    let bi = items(&bl);
    let ai = items(&al);
    let bn: Vec<&str> = bi.iter().map(|(n, _)| n.as_str()).collect();
    let an: Vec<&str> = ai.iter().map(|(n, _)| n.as_str()).collect();
    let dup = |names: &[&str], n: &str| names.iter().filter(|x| **x == n).count() > 1;
    let mut out: Vec<Change> = Vec::new();
    for (name, i) in ai.iter() {
        if dup(&bn, name) || dup(&an, name) {
            continue;
        }
        let ashape = shape(&al, *i);
        match bn.iter().position(|x| *x == name.as_str()) {
            Some(j) => {
                if shape(&bl, bi[j].1) != ashape {
                    out.push(Change {
                        name: name.clone(),
                        shape: ashape,
                    });
                }
            }
            None => out.push(Change {
                name: name.clone(),
                shape: ashape,
            }),
        }
    }
    for (name, _) in bi.iter() {
        if dup(&bn, name) || dup(&an, name) {
            continue;
        }
        if !an.iter().any(|x| *x == name.as_str()) {
            out.push(Change {
                name: name.clone(),
                shape: "removed".to_string(),
            });
        }
    }
    out
}

/// Runs git in `repo` and returns its stdout when it succeeds, or None when
/// git fails or its output is not UTF-8.
fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// The items that differ between `commit` and HEAD: for each .rs file the
/// diff names, none of them under a `tests/` folder, `changes` of `git show
/// <commit>:<file>` and `git show HEAD:<file>`. A file missing on one side
/// is an empty text. A git error gives an empty list.
pub fn changes_since(copy: &Path, commit: &str) -> Vec<Change> {
    let listed = match git(copy, &["diff", "--name-only", commit, "HEAD"]) {
        Some(s) => s,
        None => return Vec::new(),
    };
    let mut out = Vec::new();
    for file in listed
        .lines()
        .filter(|f| f.ends_with(".rs"))
        .filter(|f| !f.split('/').any(|part| part == "tests"))
    {
        let before_spec = format!("{commit}:{file}");
        let after_spec = format!("HEAD:{file}");
        let before = git(copy, &["show", before_spec.as_str()]).unwrap_or_default();
        let after = git(copy, &["show", after_spec.as_str()]).unwrap_or_default();
        out.extend(changes(&before, &after));
    }
    out
}

/// The .rs files where the whole word `name` appears, from `git grep -lw -F
/// -e <name> -- "*.rs"`, without the file that defines it, at most 8.
pub fn used_in(copy: &Path, name: &str) -> Vec<String> {
    let listed = match git(copy, &["grep", "-lw", "-F", "-e", name, "--", "*.rs"]) {
        Some(s) => s,
        None => return Vec::new(),
    };
    let mut out = Vec::new();
    for file in listed.lines() {
        if out.len() == 8 {
            break;
        }
        if file_defines(copy, file, name) {
            continue;
        }
        out.push(file.to_string());
    }
    out
}

/// True when the file `rel` of `repo` defines `name` as an item.
fn file_defines(repo: &Path, rel: &str, name: &str) -> bool {
    match std::fs::read_to_string(repo.join(rel)) {
        Ok(text) => text.lines().any(|l| defines(l, name)),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_items() {
        let dir = std::env::temp_dir().join("dsh_pair_kit_test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("widget.rs"),
            "impl Widget {\n    /// The time since the join.\n    pub fn join_elapsed(&self) -> u64 {\n        self.seen\n    }\n}\n\npub const MAX: u32 = 3;\n",
        )
        .unwrap();
        let got = item(&dir, "widget.rs#join_elapsed").unwrap();
        assert_eq!(
            got,
            "widget.rs lines 2-5\n2:     /// The time since the join.\n3:     pub fn join_elapsed(&self) -> u64 {\n4:         self.seen\n5:     }"
        );
        let got = item(&dir, "widget.rs#MAX").unwrap();
        assert_eq!(got, "widget.rs lines 8-8\n8: pub const MAX: u32 = 3;");
        let err = item(&dir, "widget.rs#nope").unwrap_err();
        assert!(err.contains("nope"), "got: {err}");
        // The whole name: "join" is not "join_elapsed".
        let err = item(&dir, "widget.rs#join").unwrap_err();
        assert!(err.contains("join"), "got: {err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn finds_items_with_pub_paths() {
        // `pub(super)` and `pub(in path)` are modifiers like `pub(crate)`:
        // the name after the keyword is found whichever of them stands there.
        let dir = std::env::temp_dir().join("dsh_pair_kit_pubpath_test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("layout.rs"),
            "pub(super) fn start_rust_layout() {}\n\npub(in crate::a) struct Panel {}\n\npub(super) async fn run_loop() {}\n",
        )
        .unwrap();
        assert_eq!(
            item(&dir, "layout.rs#start_rust_layout").unwrap(),
            "layout.rs lines 1-1\n1: pub(super) fn start_rust_layout() {}"
        );
        assert_eq!(
            item(&dir, "layout.rs#Panel").unwrap(),
            "layout.rs lines 3-3\n3: pub(in crate::a) struct Panel {}"
        );
        assert_eq!(
            item(&dir, "layout.rs#run_loop").unwrap(),
            "layout.rs lines 5-5\n5: pub(super) async fn run_loop() {}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn changes_between_two_texts() {
        let before = "pub struct Point {\n    pub x: u32,\n    pub y: u32,\n}\n\npub const LIMIT: u32 = 3;\n\npub fn area(p: &Point) -> u32 {\n    p.x * p.y\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn area_works() {\n        assert_eq!(area(&Point { x: 1, y: 2 }), 2);\n    }\n}\n";
        let after = "pub struct Point {\n    pub x: u32,\n    pub y: u32,\n    pub z: u32,\n}\n\npub fn area(p: &Point) -> u32 {\n    p.x + p.y + p.z\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn area_works() {\n        assert_eq!(area(&Point { x: 1, y: 2, z: 3 }), 6);\n    }\n}\n";
        let got = changes(before, after);
        // The struct has a new field and the const is gone; area has only a
        // new body, so it is not in the result; the fn of `mod tests` is
        // left out too.
        assert_eq!(got.len(), 2, "expected the struct and the const only");
        assert_eq!(got[0].name, "Point");
        assert_eq!(
            got[0].shape,
            "pub struct Point {\n    pub x: u32,\n    pub y: u32,\n    pub z: u32,\n}"
        );
        assert_eq!(got[1].name, "LIMIT");
        assert_eq!(got[1].shape, "removed");
    }

    #[test]
    fn a_multi_line_const_and_a_test_fn_carry_no_noise() {
        // Two constants in a row, the first over several lines, and one
        // test function: USAGE keeps its own shape and does not take the
        // next item, LIMIT changes only in its value, and the fn with the
        // #[test] attribute is left out on both sides.
        let before = "pub const USAGE: &str = \"first\nsecond\";\npub const LIMIT: u32 = 3;\n\n#[test]\nfn limit_works() {\n    assert_eq!(LIMIT, 3);\n}\n";
        let after = "pub const USAGE: &str = \"first\nsecond\";\npub const LIMIT: u32 = 4;\n";
        let got = changes(before, after);
        assert_eq!(got.len(), 1, "expected LIMIT only, got: {got:?}");
        assert_eq!(got[0].name, "LIMIT");
        assert_eq!(got[0].shape, "pub const LIMIT: u32 = 4;");
    }

    #[test]
    fn changes_since_and_used_in() {
        let dir = std::env::temp_dir().join("dsh_pair_kit_since_test");
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let g = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        g(&["init"]);
        g(&["config", "user.name", "t"]);
        g(&["config", "user.email", "t@t"]);
        std::fs::write(
            dir.join("a.rs"),
            "pub const MAX: u32 = 1;\n\npub fn half(x: u32) -> u32 {\n    x / 2\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("b.rs"),
            "pub fn use_max() -> u32 {\n    MAX\n}\n\npub const MAXIMUM: u32 = 9;\n",
        )
        .unwrap();
        g(&["add", "a.rs", "b.rs"]);
        g(&["commit", "-m", "one"]);
        let first = g(&["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(dir.join("a.rs"), "pub const MAX: u32 = 2;\n").unwrap();
        g(&["add", "a.rs"]);
        g(&["commit", "-m", "two"]);
        // MAX has another shape and half is gone; b.rs did not change, so
        // use_max is not compared.
        let got = changes_since(&dir, &first);
        assert_eq!(got.len(), 2, "expected MAX and half only");
        assert_eq!(got[0].name, "MAX");
        assert_eq!(got[0].shape, "pub const MAX: u32 = 2;");
        assert_eq!(got[1].name, "half");
        assert_eq!(got[1].shape, "removed");
        // MAXIMUM is not a whole-word match, and a.rs defines MAX.
        assert_eq!(used_in(&dir, "MAX"), vec!["b.rs".to_string()]);
        assert!(changes_since(&dir, "nosuchcommit1234567890").is_empty());
        assert!(used_in(&dir, "nothere").is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }
}