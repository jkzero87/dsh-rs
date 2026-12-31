//! kit: find one item of a Rust file, with the doc comments and attributes
//! just above it.

use std::path::Path;

/// The definition keywords an item may start with.
const KEYWORDS: [&str; 7] = ["fn", "struct", "enum", "trait", "const", "static", "type"];

/// The words that may stand before the keyword. Checked in this order, so
/// `pub(crate)` is taken as one word before `pub`.
const MODIFIERS: [&str; 4] = ["pub(crate)", "pub", "async", "unsafe"];

/// Finds one item of a Rust file. The spec is "path#name", the path relative
/// to `repo`: it finds the line that defines `name` as fn, struct, enum,
/// trait, const, static or type, with any of pub, pub(crate), async, unsafe
/// before it, the whole name. The item starts at the doc comments and
/// attributes just above that line and ends on the definition line when that
/// line ends with ";" or closes its own braces; otherwise at the first later
/// line that is the same indentation plus "}" or "};". The result is a first
/// line "path lines a-b", then the lines, each as "a: text".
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
    let mut rest = t;
    loop {
        let mut stripped = false;
        for m in MODIFIERS {
            if let Some(r) = strip_word(rest, m) {
                rest = r.trim_start();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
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

/// The last line of the item: the definition line when it ends with ";" or
/// closes its own braces, otherwise the first later line that is the same
/// indentation plus "}" or "};", or the last line when none is found.
fn end_line(lines: &[&str], i: usize) -> usize {
    let def = lines[i].trim_end();
    if def.ends_with(';') || def.ends_with('}') {
        return i;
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
}