//! Zero-copy shell tokenizer for the fast judge (piece 3c).
//!
//! The literal judge (`crate::rules::tokenize_shell_command`) allocates a
//! `Vec<char>` for the command and a `String` per token. The fast judge needs
//! the same decisions with far fewer allocations:
//!
//!   - segments are scanned byte-by-byte and returned as slices of the input;
//!   - tokens borrow the input when they contain no quote/escape syntax, and
//!     only fall back to a small owned buffer when they do;
//!   - no `Vec<char>` and no `format!` are used on this path.
//!
//! The parse rules are 1:1 with `tokenizeShellCommand` / `readShellWord` /
//! `readShellQuoted` in rules.js:488-573, including the `SHELL_ESCAPE`
//! (`\u{0}`) sentinel for escaped characters.

use std::borrow::Cow;

/// Marks a character the tokenizer escaped, so expansion keeps it literal
/// (rules.js:267, SHELL_ESCAPE = "\u0000").
pub const SHELL_ESCAPE: char = '\u{0}';

/// One token of a parsed segment. `raw` keeps the SHELL_ESCAPE sentinel
/// convention of the JS tokenizer: an escaped character is stored as
/// `\u{0}` followed by the character.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellToken<'a> {
    Word(Cow<'a, str>),
    Redirect(Cow<'a, str>),
}

/// True when `c` is shell whitespace (rules.js:776-778).
fn is_shell_whitespace(c: char) -> bool {
    c == ' ' || c == '\t' || c == '\r'
}

/// Split a command into unquoted segments (`|`, `;`, `&`, newline) and tokens,
/// honouring single quotes, double quotes and backslash escapes. Returns the
/// segments, or None when the command does not parse: unbalanced quotes,
/// command substitution `$(`, subshell parentheses, backticks, comments or
/// heredocs. (rules.js:488)
pub fn tokenize_shell_command(command: &str) -> Option<Vec<Vec<ShellToken<'_>>>> {
    if command.is_empty() {
        return None;
    }
    if command.contains('`') || command.contains("$(") {
        return None;
    }
    let mut segments: Vec<Vec<ShellToken>> = vec![Vec::new()];
    let bytes = command.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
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
            i = read_redirect(command, i, &mut segments)?;
            continue;
        }
        let (raw, end) = read_shell_word(command, i)?;
        segments.last_mut()?.push(ShellToken::Word(raw));
        i = end;
    }
    Some(segments)
}

/// Read a redirection operator and its target at `start`, pushing a Redirect
/// token. Returns the index after the target. (rules.js:503-514)
fn read_redirect<'a>(
    s: &'a str,
    start: usize,
    segments: &mut Vec<Vec<ShellToken<'a>>>,
) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut op_len = 1;
    let mut i = start + 1;
    while i < bytes.len() && bytes[i] == bytes[start] && op_len < 3 {
        op_len += 1;
        i += 1;
    }
    // Only heredocs/herestrings (`<<`, `<<<`) are unparseable — the operator
    // is a run of one character, so `op_len >= 2` with a leading `<` is
    // exactly the literal's `op.starts_with("<<")` (rules.rs tokenizer).
    // `>>` (append) and `<<`-free `>` forms are ordinary redirects.
    if op_len >= 2 && bytes[start] == b'<' {
        return None; // heredoc: body not parsed.
    }
    if i < bytes.len() && bytes[i] == b'&' {
        i += 1; // `>&2` fd duplication.
    }
    while i < bytes.len() && is_shell_whitespace(bytes[i] as char) {
        i += 1; // `> file` and `>file`.
    }
    let (target, end) = read_shell_word(s, i)?;
    segments.last_mut()?.push(ShellToken::Redirect(target));
    Some(end)
}

/// Read one word starting at `start` (quote-aware), returning `(raw, end)` or
/// None when it cannot be read (unbalanced quote, `$(`, subshell). Escaped
/// characters are stored as SHELL_ESCAPE + the escaped character. (rules.js:529)
fn read_shell_word<'a>(
    s: &'a str,
    start: usize,
) -> Option<(Cow<'a, str>, usize)> {
    let bytes = s.as_bytes();
    let mut i = start;
    let mut raw = String::new();
    let mut started = false;
    // When the word carries no quote, escape or `$`, it is a plain slice of
    // the input: remember that and borrow instead of building a String. (The
    // loop only stops on ASCII bytes, so `start`/`i` are char boundaries.)
    let mut plain = true;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if is_shell_whitespace(c) {
            break;
        }
        if c == '\'' || c == '"' {
            plain = false;
            let (text, end) = read_shell_quoted(bytes, i)?;
            raw.push_str(&text);
            i = end;
            started = true;
            continue;
        }
        if c == '\\' {
            if i + 1 >= bytes.len() {
                return None;
            }
            plain = false;
            raw.push(SHELL_ESCAPE);
            raw.push(bytes[i + 1] as char);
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
        if c == '$' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            return None; // command substitution.
        }
        if c == '$' {
            plain = false;
        }
        raw.push(c);
        i += 1;
        started = true;
    }
    if !started {
        return None;
    }
    if plain {
        return Some((Cow::Borrowed(&s[start..i]), i));
    }
    Some((Cow::Owned(raw), i))
}

/// Read a quoted section starting at `start`. Single quotes are literal — but
/// `$` and a leading `~` are escaped so expansion keeps them literal. Inside
/// double quotes, backslash escapes `$ " \`` and the expansion of `$VAR` is
/// left to the judge. Returns `(text, end)` or None when the quote is
/// unbalanced. (rules.js:560)
fn read_shell_quoted(
    bytes: &[u8],
    start: usize,
) -> Option<(String, usize)> {
    let quote = bytes[start];
    if quote == b'\'' {
        let mut i = start + 1;
        let mut text = String::new();
        while i < bytes.len() && bytes[i] != b'\'' {
            if bytes[i] == b'$' {
                text.push(SHELL_ESCAPE);
            }
            text.push(bytes[i] as char);
            i += 1;
        }
        if i >= bytes.len() {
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
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '"' {
            return Some((text, i + 1));
        }
        if c == '\\' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'$' | b'\\' | b'"' | b'`') {
            text.push(SHELL_ESCAPE);
            text.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        text.push(c);
        i += 1;
    }
    None // unbalanced.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_command_is_unparseable() {
        assert!(tokenize_shell_command("").is_none());
    }

    #[test]
    fn simple_word() {
        let segs = tokenize_shell_command("ls -la").unwrap();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].len(), 2);
        assert_eq!(segs[0][0], ShellToken::Word("ls".into()));
        assert_eq!(segs[0][1], ShellToken::Word("-la".into()));
    }

    #[test]
    fn segments_split_on_delimiters() {
        let segs = tokenize_shell_command("a | b; c & d\ne").unwrap();
        assert_eq!(segs.len(), 5);
    }

    #[test]
    fn backtick_is_unparseable() {
        assert!(tokenize_shell_command("echo `date`").is_none());
    }

    #[test]
    fn command_substitution_is_unparseable() {
        assert!(tokenize_shell_command("echo $(date)").is_none());
    }

    #[test]
    fn unbalanced_quote_is_unparseable() {
        assert!(tokenize_shell_command("echo 'hello").is_none());
    }

    #[test]
    fn single_quote_escapes_dollar() {
        let segs = tokenize_shell_command("echo '$HOME'").unwrap();
        match &segs[0][1] {
            ShellToken::Word(w) => assert_eq!(w.as_ref(), "\u{0}$HOME"),
            _ => panic!("expected word"),
        }
    }

    #[test]
    fn redirect_token() {
        let segs = tokenize_shell_command("echo hi > out.txt").unwrap();
        assert!(matches!(&segs[0][2], ShellToken::Redirect(w) if w.as_ref() == "out.txt"));
    }

    #[test]
    fn append_redirect_is_not_a_heredoc() {
        // `>>` appends; only `<<`/`<<<` heredocs are unparseable.
        let segs = tokenize_shell_command("ls >> file").unwrap();
        assert!(matches!(&segs[0][1], ShellToken::Redirect(w) if w.as_ref() == "file"));
        assert!(tokenize_shell_command("cat << EOF").is_none());
        assert!(tokenize_shell_command("cat <<< x").is_none());
    }
}
