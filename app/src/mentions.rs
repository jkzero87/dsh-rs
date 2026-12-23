//! The `@file` mention token grammar, a faithful port of dsh's
//! `packages/context/file-reference/src/grammar.ts`, plus the two helpers the
//! popup needs on top: which letters of a candidate matched the query, and the
//! workspace-relative folder shown beside the file name.
//!
//! These are pure functions (no gpui, no IO) so the grammar cases are unit
//! testable without a window.

use std::ops::Range;

/// An `@path` or `@"path with spaces` token that ends at the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveToken {
    /// The whole token as typed, `@` included, ending at the cursor. This is
    /// the slice to replace when a candidate is accepted.
    pub prefix: String,
    /// What follows the `@` (and the optional opening `"`): the search query.
    pub query: String,
    /// True when the token opened a quote with `@"`.
    pub quoted: bool,
}

/// A file or directory the `files/list` engine offered. Paths carry no
/// trailing slash; `is_dir` is the flag `format_file_mention` acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileCandidate {
    pub path: String,
    pub is_dir: bool,
}

/// The `@` must start the line or follow whitespace, so an `@` inside another
/// token (an email, a version tag) never opens a mention. Returns the last
/// such token when one ends exactly at `cursor`.
///
/// Port of `activeAtToken` (grammar.ts): the quoted form `@"...` is tried
/// first and wins when it matches; otherwise the plain `@...` form.
pub(crate) fn active_at_token(line: &str, cursor: usize) -> Option<ActiveToken> {
    let cursor = cursor.min(line.len());
    let before = &line[..cursor];
    if let Some(start) = quoted_token_start(before) {
        return Some(ActiveToken {
            prefix: before[start..].to_string(),
            query: before[start + 2..].to_string(),
            quoted: true,
        });
    }
    if let Some(start) = plain_token_start(before) {
        return Some(ActiveToken {
            prefix: before[start..].to_string(),
            query: before[start + 1..].to_string(),
            quoted: false,
        });
    }
    None
}

/// The quoted form `@"([^"]*)$`: an `@` at the start or after whitespace,
/// then `"`, then no `"` to the end of `before`. Returns the byte index of the
/// `@`, or `None`.
fn quoted_token_start(before: &str) -> Option<usize> {
    let mut found = None;
    for (i, ch) in before.char_indices() {
        if ch != '@' || !starts_token(before, i) {
            continue;
        }
        let rest = &before[i + 1..];
        if !rest.starts_with('"') || rest[1..].contains('"') {
            continue;
        }
        found = Some(i);
    }
    found
}

/// The plain form `@([^\s]*)$`: an `@` at the start or after whitespace, then
/// no whitespace to the end of `before`. Returns the byte index of the `@`.
fn plain_token_start(before: &str) -> Option<usize> {
    let mut found = None;
    for (i, ch) in before.char_indices() {
        if ch != '@' || !starts_token(before, i) {
            continue;
        }
        if before[i + 1..].chars().any(char::is_whitespace) {
            continue;
        }
        found = Some(i);
    }
    found
}

/// True when the `@` at byte index `i` may start a token: at the very start of
/// `before`, or directly after a whitespace character.
fn starts_token(before: &str, i: usize) -> bool {
    if i == 0 {
        return true;
    }
    before[..i]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_whitespace())
}

/// The byte ranges of every `@` mention token in a full message, in order and
/// never overlapping. The transcript paints these cyan in a sent message. The
/// grammar matches the composer: the `@` starts the text or follows whitespace,
/// then either a closed `@"..."` quote or a non-whitespace run. A lone `@`
/// (whitespace or the end right after it) and an unclosed `@"` are not mentions.
pub(crate) fn mention_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find('@') {
        let start = cursor + rel;
        if !starts_token(text, start) {
            cursor = start + 1;
            continue;
        }
        let after = &text[start + 1..];
        if let Some(rest) = after.strip_prefix('"') {
            // Closed quoted form `@"..."`: the token ends at the closing quote.
            if let Some(close) = rest.find('"') {
                let end = start + 2 + close + 1;
                ranges.push(start..end);
                cursor = end;
                continue;
            }
            // An unclosed `@"` is not a complete mention; move past the `@`.
            cursor = start + 1;
            continue;
        }
        // Plain form `@path`: the token is the non-whitespace run after `@`.
        let run = after.find(char::is_whitespace).unwrap_or(after.len());
        if run == 0 {
            // A lone `@` before whitespace (or the end) is not a mention.
            cursor = start + 1;
            continue;
        }
        let end = start + 1 + run;
        ranges.push(start..end);
        cursor = end;
    }
    ranges
}

/// Format a candidate as the text that replaces the token, port of
/// `formatFileMention` (grammar.ts). Directories gain a trailing `/` so the
/// list can stay open inside them. A path with a control character or a `"`
/// cannot be expressed and yields `None`. A quote is kept when the user opened
/// one (`preserve_quote`) or when the path holds whitespace.
pub(crate) fn format_file_mention(
    candidate: &FileCandidate,
    preserve_quote: bool,
) -> Option<String> {
    let path = if candidate.is_dir {
        format!("{}/", candidate.path)
    } else {
        candidate.path.clone()
    };
    if path.chars().any(|c| c.is_control() || c == '"') {
        return None;
    }
    let quoted = preserve_quote || path.chars().any(char::is_whitespace);
    if !quoted {
        return Some(format!("@{path}"));
    }
    if candidate.is_dir {
        // An opened quote stays open until the user closes it.
        Some(format!("@\"{path}"))
    } else {
        Some(format!("@\"{path}\""))
    }
}

/// The byte ranges of `name` that matched `query`, matched as a subsequence
/// (case-insensitive, greedy left to right). These are painted cyan in the
/// popup; an empty query highlights nothing.
pub(crate) fn matched_ranges(name: &str, query: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    if query.is_empty() || name.is_empty() {
        return ranges;
    }
    let needle: Vec<char> = query.chars().collect();
    let mut qi = 0;
    for (byte_idx, ch) in name.char_indices() {
        if qi >= needle.len() {
            break;
        }
        let mut lower = ch.to_lowercase();
        if lower.next() == Some(needle[qi]) {
            ranges.push(byte_idx..byte_idx + ch.len_utf8());
            qi += 1;
        }
    }
    ranges
}

/// The label and the right-hand detail of one `@` popup row (sessions task
/// STEP 1). A file row shows the file name with its folder; a folder row
/// shows its name with a trailing `/` and its *parent* folder, so no row
/// reads as a file with its own full path beside it. A top-level folder has
/// no parent: its detail stays empty.
pub(crate) fn row_label_and_detail(path: &str, is_dir: bool) -> (String, String) {
    // A trailing slash (a folder candidate typed inside itself) is not part
    // of the name; `folder_of` strips it too.
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    let name = file_name_of(trimmed);
    let detail = folder_of(path, false);
    if is_dir {
        (format!("{name}/"), detail)
    } else {
        (name, detail)
    }
}

/// The folder part of a workspace-relative path, shown muted beside the file
/// name. A top-level file has no folder (empty); a directory shows its own
/// path without the trailing slash.
pub(crate) fn folder_of(path: &str, is_dir: bool) -> String {
    let path = path.strip_suffix('/').unwrap_or(path);
    if is_dir {
        return path.to_string();
    }
    match path.rfind('/') {
        Some(idx) => path[..idx].to_string(),
        None => String::new(),
    }
}

/// The file name shown in ink: the last path segment, or the whole path for a
/// top-level entry.
pub(crate) fn file_name_of(path: &str) -> String {
    match path.rfind('/') {
        Some(idx) => &path[idx + 1..],
        None => path,
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(line: &str, cursor: usize) -> Option<(String, String, bool)> {
        active_at_token(line, cursor).map(|t| (t.prefix, t.query, t.quoted))
    }

    #[test]
    fn at_the_start_opens_a_plain_token() {
        assert_eq!(tok("@str", 4), Some(("@str".into(), "str".into(), false)));
    }

    #[test]
    fn at_after_a_space_opens_a_token() {
        assert_eq!(tok("see @src/la", 11), Some(("@src/la".into(), "src/la".into(), false)));
    }

    #[test]
    fn at_inside_a_token_does_not_open() {
        // The `@` of an email follows a letter, not whitespace.
        assert_eq!(tok("mail me@example", 15), None);
    }

    #[test]
    fn at_after_punctuation_does_not_open() {
        assert_eq!(tok("(@foo", 5), None);
    }

    #[test]
    fn a_space_closes_the_token() {
        assert_eq!(tok("@foo bar", 8), None);
    }

    #[test]
    fn the_cursor_decides_the_token() {
        // Only the text before the cursor counts.
        assert_eq!(tok("@foo bar", 4), Some(("@foo".into(), "foo".into(), false)));
    }

    #[test]
    fn the_quoted_form_wins() {
        assert_eq!(
            tok("open @\"my file.rs", 17),
            Some((("@\"my file.rs").to_string(), "my file.rs".to_string(), true))
        );
    }

    #[test]
    fn a_quote_inside_the_query_ends_it() {
        // `@"a` then a `"` breaks the quoted form; no plain form either (the
        // `@` is followed by `"` and a space before the cursor ends).
        assert_eq!(tok("@\"a\" b", 6), None);
    }

    #[test]
    fn the_last_token_at_the_cursor_wins() {
        assert_eq!(
            tok("see @foo @bar", 13),
            Some(("@bar".into(), "bar".into(), false))
        );
    }

    #[test]
    fn an_empty_query_is_a_valid_token() {
        assert_eq!(tok("@", 1), Some(("@".into(), String::new(), false)));
        assert_eq!(tok("@\"", 2), Some(("@\"".to_string(), String::new(), true)));
    }

    #[test]
    fn a_plain_file_formats_without_a_quote() {
        let c = FileCandidate { path: "src/main.rs".into(), is_dir: false };
        assert_eq!(format_file_mention(&c, false).as_deref(), Some("@src/main.rs"));
    }

    #[test]
    fn a_directory_gains_a_trailing_slash() {
        let c = FileCandidate { path: "src".into(), is_dir: true };
        assert_eq!(format_file_mention(&c, false).as_deref(), Some("@src/"));
    }

    #[test]
    fn whitespace_forces_a_closed_quote_for_files() {
        let c = FileCandidate { path: "my file.rs".into(), is_dir: false };
        assert_eq!(format_file_mention(&c, false).as_deref(), Some("@\"my file.rs\""));
    }

    #[test]
    fn a_preserved_quote_stays_open_for_directories() {
        let c = FileCandidate { path: "my dir".into(), is_dir: true };
        assert_eq!(format_file_mention(&c, true).as_deref(), Some("@\"my dir/"));
    }

    #[test]
    fn a_path_with_a_quote_is_rejected() {
        let c = FileCandidate { path: "bad\"name.rs".into(), is_dir: false };
        assert_eq!(format_file_mention(&c, false), None);
    }

    #[test]
    fn a_path_with_a_control_char_is_rejected() {
        let c = FileCandidate { path: "bad\u{1}name.rs".into(), is_dir: false };
        assert_eq!(format_file_mention(&c, false), None);
    }

    #[test]
    fn matched_letters_are_marked() {
        assert_eq!(matched_ranges("catalog.rs", "cat"), vec![0..1, 1..2, 2..3]);
        assert_eq!(matched_ranges("Catalog.rs", "cat"), vec![0..1, 1..2, 2..3]);
        // A subsequence: the letters need not be adjacent.
        assert_eq!(matched_ranges("src/lib.rs", "slr"), vec![0..1, 4..5, 8..9]);
        assert!(matched_ranges("anything", "").is_empty());
    }

    #[test]
    fn the_folder_is_the_path_except_the_last_segment() {
        assert_eq!(folder_of("src/main.rs", false), "src");
        assert_eq!(folder_of("main.rs", false), "");
        assert_eq!(folder_of("src/deep/", true), "src/deep");
    }

    #[test]
    fn folder_rows_show_name_with_slash_and_parent_folder() {
        // Sessions task STEP 1: a folder row shows its name with a trailing
        // "/" and, on the right, its parent folder — never its own path.
        let (label, detail) = row_label_and_detail("src/utils", true);
        assert_eq!(label, "utils/");
        assert_eq!(detail, "src");
        // A top-level folder has no parent: the detail stays empty.
        let (label, detail) = row_label_and_detail("docs", true);
        assert_eq!(label, "docs/");
        assert_eq!(detail, "");
        // A trailing slash on the candidate does not shift the parent.
        let (label, detail) = row_label_and_detail("src/deep/", true);
        assert_eq!(label, "deep/");
        assert_eq!(detail, "src");
        // File rows keep their name and their folder.
        let (label, detail) = row_label_and_detail("src/main.rs", false);
        assert_eq!(label, "main.rs");
        assert_eq!(detail, "src");
        let (label, detail) = row_label_and_detail("main.rs", false);
        assert_eq!(label, "main.rs");
        assert_eq!(detail, "");
    }

    #[test]
    fn the_file_name_is_the_last_segment() {
        assert_eq!(file_name_of("src/main.rs"), "main.rs");
        assert_eq!(file_name_of("main.rs"), "main.rs");
    }

    #[test]
    fn mention_ranges_find_plain_and_quoted_tokens() {
        let text = "please read @src/main.rs and summarize";
        let ranges = mention_ranges(text);
        assert_eq!(ranges.len(), 1);
        assert_eq!(&text[ranges[0].clone()], "@src/main.rs");

        let text = "@foo and @bar";
        let ranges = mention_ranges(text);
        assert_eq!(ranges.len(), 2);
        assert_eq!(&text[ranges[0].clone()], "@foo");
        assert_eq!(&text[ranges[1].clone()], "@bar");

        let text = "open @\"my file.rs\" now";
        let ranges = mention_ranges(text);
        assert_eq!(ranges.len(), 1);
        assert_eq!(&text[ranges[0].clone()], "@\"my file.rs\"");
    }

    #[test]
    fn mention_ranges_skip_non_mentions() {
        // An @ inside a token (an email) does not open a mention.
        assert!(mention_ranges("mail me@example").is_empty());
        // A lone @ before whitespace is not a mention.
        assert!(mention_ranges("a @ b").is_empty());
        // An unclosed @" is not a complete mention.
        assert!(mention_ranges("open @\"my file").is_empty());
        // A directory mention keeps its trailing slash.
        let text = "list @src/ please";
        let ranges = mention_ranges(text);
        assert_eq!(ranges.len(), 1);
        assert_eq!(&text[ranges[0].clone()], "@src/");
    }

    #[test]
    fn mention_ranges_segments_rebuild_the_text() {
        // Splitting by the ranges and rejoining reproduces the message exactly.
        let text = "read @src/main.rs then @\"my notes.md\" done";
        let ranges = mention_ranges(text);
        let mut rebuilt = String::new();
        let mut last = 0usize;
        for range in &ranges {
            rebuilt.push_str(&text[last..range.start]);
            rebuilt.push_str(&text[range.clone()]);
            last = range.end;
        }
        rebuilt.push_str(&text[last..]);
        assert_eq!(rebuilt, text);
        assert_eq!(ranges.len(), 2);
    }

    #[test]
    fn mention_ranges_on_multibyte_text() {
        // CJK and an emoji around the mentions: the byte ranges stay exact, so
        // IME-style text never shifts a mention off its characters.
        let text = "読んで @main.rs と 🎉 @lib.rs";
        let ranges = mention_ranges(text);
        assert_eq!(ranges.len(), 2);
        assert_eq!(&text[ranges[0].clone()], "@main.rs");
        assert_eq!(&text[ranges[1].clone()], "@lib.rs");
        // A mention glued to a multi-byte character with no space is not a token.
        let text = "漢字@main.rs";
        assert!(mention_ranges(text).is_empty());
    }
}