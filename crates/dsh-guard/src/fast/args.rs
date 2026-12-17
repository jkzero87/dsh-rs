//! Borrowed arguments scan for the fast judge (piece 3c).
//!
//! The literal judge deserializes the raw arguments into a `serde_json::Value`
//! tree; the fast judge never builds a tree. This module scans the raw JSON
//! once and borrows the three string fields the judge reads:
//!
//!   - `command`   — `bash` (index.js:70)
//!   - `file_path` — `write` / `edit` / `read` (index.js:246-253)
//!   - `input`     — `apply_patch` (rules.js:222-236 `patchFilePaths`)
//!
//! Semantics mirror `JSON.parse` (index.js:253) exactly where it matters for
//! the decision:
//!   - A malformed JSON string, or a top level that is not an object, leaves
//!     every field `None` — the same verdict the JS judge reaches (an
//!     unparseable `args` is `undefined`, and a non-object yields no fields;
//!     both end in `defer.arguments-unresolvable` for the tools that read
//!     these fields).
//!   - A field whose value is not a string behaves as absent
//!     (`typeof args.command !== "string"`).
//!   - Duplicate keys keep the last value, like `JSON.parse`.
//!   - String values are unescaped only when they contain an escape; a plain
//!     value is borrowed from the input. Invalid escapes, lone surrogates and
//!     raw control characters fail the whole parse, matching `JSON.parse`
//!     (and, for lone surrogates, `serde_json` — the behavior the literal
//!     judge has, verified against the JS oracle by difftest).
//!
//! The scanner is a single pass over bytes; JSON whitespace is space, tab,
//! LF and CR only (no Unicode whitespace, like `JSON.parse`).

use std::borrow::Cow;

/// The three string fields the judge reads, borrowed from the raw arguments
/// when possible.
#[derive(Clone, Debug, Default)]
pub struct FastArgs<'a> {
    pub command: Option<Cow<'a, str>>,
    pub file_path: Option<Cow<'a, str>>,
    pub input: Option<Cow<'a, str>>,
}

/// Scan the raw arguments string (None when the request carried no arguments
/// at all) and extract the judge's fields. Any malformed input yields all
/// `None` fields.
pub fn parse_fast_args(raw: Option<&str>) -> FastArgs<'_> {
    let Some(raw) = raw else { return FastArgs::default() };
    let mut sc = Scanner { s: raw, b: raw.as_bytes(), i: 0, command: None, file_path: None, input: None };
    match sc.scan_object() {
        Ok(()) => FastArgs { command: sc.command, file_path: sc.file_path, input: sc.input },
        Err(()) => FastArgs::default(),
    }
}

struct Scanner<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    command: Option<Cow<'a, str>>,
    file_path: Option<Cow<'a, str>>,
    input: Option<Cow<'a, str>>,
}

impl<'a> Scanner<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    /// Scan a whole JSON object; error when the input is malformed or the top
    /// level is not an object.
    fn scan_object(&mut self) -> Result<(), ()> {
        self.skip_ws();
        if self.b.get(self.i) != Some(&b'{') {
            return Err(());
        }
        self.i += 1;
        self.skip_ws();
        if self.b.get(self.i) == Some(&b'}') {
            self.i += 1;
        } else {
            loop {
                self.skip_ws();
                if self.b.get(self.i) != Some(&b'"') {
                    return Err(());
                }
                let key = self.scan_string()?;
                self.skip_ws();
                if self.b.get(self.i) != Some(&b':') {
                    return Err(());
                }
                self.i += 1;
                self.skip_ws();
                match key.as_ref() {
                    "command" | "file_path" | "input" => {
                        if self.b.get(self.i) == Some(&b'"') {
                            let v = self.scan_string()?;
                            match key.as_ref() {
                                "command" => self.command = Some(v),
                                "file_path" => self.file_path = Some(v),
                                _ => self.input = Some(v),
                            }
                        } else {
                            self.skip_value()?;
                        }
                    }
                    _ => self.skip_value()?,
                }
                self.skip_ws();
                match self.b.get(self.i) {
                    Some(&b',') => self.i += 1,
                    Some(&b'}') => {
                        self.i += 1;
                        break;
                    }
                    _ => return Err(()),
                }
            }
        }
        self.skip_ws();
        if self.i != self.b.len() {
            return Err(());
        }
        Ok(())
    }

    /// Scan a JSON string at `self.i` (which points at the opening quote).
    /// Borrows when the string carries no escape; otherwise unescapes into an
    /// owned String. Errors on unterminated strings, invalid escapes, lone
    /// surrogates and raw control characters.
    fn scan_string(&mut self) -> Result<Cow<'a, str>, ()> {
        let start = self.i + 1;
        let mut j = start;
        while j < self.b.len() {
            let c = self.b[j];
            if c == b'"' {
                break;
            }
            if c == b'\\' {
                return self.scan_string_escaped(start);
            }
            if c < 0x20 {
                return Err(());
            }
            j += 1;
        }
        if j >= self.b.len() {
            return Err(());
        }
        self.i = j + 1;
        Ok(Cow::Borrowed(&self.s[start..j]))
    }

    /// String scan when the body contains a backslash: locate the closing
    /// quote (escape-aware), then unescape the body.
    fn scan_string_escaped(&mut self, body_start: usize) -> Result<Cow<'a, str>, ()> {
        let mut j = body_start;
        while j < self.b.len() {
            match self.b[j] {
                b'"' => break,
                b'\\' => j += 2,
                c if c < 0x20 => return Err(()),
                _ => j += 1,
            }
        }
        if j >= self.b.len() || self.b[j] != b'"' {
            return Err(());
        }
        let owned = unescape(&self.s[body_start..j])?;
        self.i = j + 1;
        Ok(Cow::Owned(owned))
    }

    /// Validate and skip one JSON value (any type).
    fn skip_value(&mut self) -> Result<(), ()> {
        self.skip_ws();
        match self.b.get(self.i) {
            Some(b'"') => {
                let _ = self.scan_string()?;
                Ok(())
            }
            Some(b'{') => self.skip_object(),
            Some(b'[') => self.skip_array(),
            Some(b't') => self.literal("true"),
            Some(b'f') => self.literal("false"),
            Some(b'n') => self.literal("null"),
            Some(b'-') | Some(b'0'..=b'9') => self.skip_number(),
            _ => Err(()),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), ()> {
        if self.s[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(())
        } else {
            Err(())
        }
    }

    fn skip_object(&mut self) -> Result<(), ()> {
        self.i += 1; // '{'
        self.skip_ws();
        if self.b.get(self.i) == Some(&b'}') {
            self.i += 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            if self.b.get(self.i) != Some(&b'"') {
                return Err(());
            }
            let _ = self.scan_string()?;
            self.skip_ws();
            if self.b.get(self.i) != Some(&b':') {
                return Err(());
            }
            self.i += 1;
            self.skip_value()?;
            self.skip_ws();
            match self.b.get(self.i) {
                Some(&b',') => self.i += 1,
                Some(&b'}') => {
                    self.i += 1;
                    return Ok(());
                }
                _ => return Err(()),
            }
        }
    }

    fn skip_array(&mut self) -> Result<(), ()> {
        self.i += 1; // '['
        self.skip_ws();
        if self.b.get(self.i) == Some(&b']') {
            self.i += 1;
            return Ok(());
        }
        loop {
            self.skip_value()?;
            self.skip_ws();
            match self.b.get(self.i) {
                Some(&b',') => self.i += 1,
                Some(&b']') => {
                    self.i += 1;
                    return Ok(());
                }
                _ => return Err(()),
            }
        }
    }

    fn skip_number(&mut self) -> Result<(), ()> {
        if self.b.get(self.i) == Some(&b'-') {
            self.i += 1;
        }
        match self.b.get(self.i) {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                self.i += 1;
                while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            _ => return Err(()),
        }
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            let mut n = 0;
            while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
                self.i += 1;
                n += 1;
            }
            if n == 0 {
                return Err(());
            }
        }
        if matches!(self.b.get(self.i), Some(b'e') | Some(b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+') | Some(b'-')) {
                self.i += 1;
            }
            let mut n = 0;
            while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
                self.i += 1;
                n += 1;
            }
            if n == 0 {
                return Err(());
            }
        }
        Ok(())
    }
}

/// Unescape a JSON string body (the slice between quotes, escapes intact).
/// Mirrors `JSON.parse`: valid escapes `\" \\ \/ \b \f \n \r \t`, `\uXXXX`
/// with surrogate pairs; anything else is an error (lone surrogates included,
/// matching serde_json — the literal judge's behavior).
fn unescape(body: &str) -> Result<String, ()> {
    let mut out = String::with_capacity(body.len());
    let mut it = body.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('/') => out.push('/'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => out.push(read_unicode_escape(&mut it)?),
            _ => return Err(()),
        }
    }
    Ok(out)
}

fn read_hex4(it: &mut std::iter::Peekable<std::str::Chars>) -> Result<u32, ()> {
    let mut v = 0u32;
    for _ in 0..4 {
        let c = it.next().ok_or(())?;
        let d = c.to_digit(16).ok_or(())?;
        v = v * 16 + d;
    }
    Ok(v)
}

fn read_unicode_escape(it: &mut std::iter::Peekable<std::str::Chars>) -> Result<char, ()> {
    let hi = read_hex4(it)?;
    if (0xD800..0xDC00).contains(&hi) {
        if it.next() != Some('\\') || it.next() != Some('u') {
            return Err(());
        }
        let lo = read_hex4(it)?;
        if !(0xDC00..0xE000).contains(&lo) {
            return Err(());
        }
        let c = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
        return char::from_u32(c).ok_or(());
    }
    if (0xDC00..0xE000).contains(&hi) {
        return Err(()); // lone trailing surrogate
    }
    char::from_u32(hi).ok_or(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrows_plain_fields() {
        let a = parse_fast_args(Some(r#"{"command":"ls -la","cwd":"/tmp"}"#));
        assert_eq!(a.command.as_deref(), Some("ls -la"));
        assert_eq!(a.file_path, None);
    }

    #[test]
    fn unescapes_escaped_strings() {
        let a = parse_fast_args(Some(r#"{"command":"echo \"hi\"\n" }"#));
        assert_eq!(a.command.as_deref(), Some("echo \"hi\"\n"));
        let b = parse_fast_args(Some(r#"{"file_path":"\u0061.txt"}"#));
        assert_eq!(b.file_path.as_deref(), Some("a.txt"));
    }

    #[test]
    fn surrogate_pair_escape() {
        let a = parse_fast_args(Some(r#"{"command":"\ud83d\ude00"}"#));
        assert_eq!(a.command.as_deref(), Some("\u{1F600}"));
    }

    #[test]
    fn malformed_yields_no_fields() {
        for raw in [
            None,
            Some("{not json"),
            Some("{\"file_path\": "),
            Some("null"),
            Some("123"),
            Some("[1,2]"),
            Some("\"str\""),
            Some(r#"{"command":"x" trailing"#),
            Some(r#"{"command":123}"#),
            Some(r#"{"file_path":"a\uZZZZb"}"#),   // invalid escape (ZZZZ not hex)
            Some(r#"{"file_path":"\ud800"}"#),      // lone surrogate
            Some("{\"file_path\":\"a\u{1}b\"}"),    // raw control char
        ] {
            let a = parse_fast_args(raw);
            assert!(a.command.is_none() && a.file_path.is_none() && a.input.is_none(), "{raw:?}");
        }
    }

    #[test]
    fn duplicate_keys_keep_last_and_escaped_keys_decode() {
        let a = parse_fast_args(Some(r#"{"command":"first","command":"second"}"#));
        assert_eq!(a.command.as_deref(), Some("second"));
        let b = parse_fast_args(Some(r#"{"comm\u0061nd":"x"}"#));
        assert_eq!(b.command.as_deref(), Some("x"));
    }

    #[test]
    fn nested_values_are_skipped_and_validated() {
        let a = parse_fast_args(Some(r#"{"nested":{"a":[1,2,{"b":"x"}]},"file_path":"/x"}"#));
        assert_eq!(a.file_path.as_deref(), Some("/x"));
        let b = parse_fast_args(Some(r#"{"nested":{"a":[1,2},"file_path":"/x"}"#));
        assert!(b.file_path.is_none());
    }

    #[test]
    fn trailing_whitespace_allowed() {
        let a = parse_fast_args(Some("{\n  \"command\": \"ls\"\n}\t"));
        assert_eq!(a.command.as_deref(), Some("ls"));
    }
}
