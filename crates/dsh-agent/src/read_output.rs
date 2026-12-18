//! Text formatting of the `read` tool result (piece 8 step 5a).
//!
//! `render_read` borrows the file `text`: lines stay slices of it and the
//! selected lines are written straight into ONE output String. No Vec of
//! lines, no String per line.

use std::fmt;
use std::fmt::Write;

use memchr::{memchr, memchr_iter};

/// Maximum number of lines selected per read (the default `limit`).
pub const MAX_LINES: usize = 2000;
/// Maximum UTF-16 code units kept per line; longer lines are cut.
pub const MAX_LINE_UNITS: usize = 2000;
/// Maximum bytes of line content (suffixes included, the "{n}: " prefix
/// not included) in one read output.
pub const MAX_BYTES: usize = 51200;

/// Suffix appended to a line cut to `MAX_LINE_UNITS` units.
const TRUNCATED_SUFFIX: &str = "... (line truncated to 2000 chars)";

/// Why a `read` request was rejected. The Display messages are exact; the
/// tool layer adds any "Error: " prefix later.
#[derive(Debug)]
pub enum ReadError {
    /// `offset` was given but is not a positive integer.
    OffsetNotPositive,
    /// `limit` was given but is not a positive integer.
    LimitNotPositive,
    /// `limit` was given above `MAX_LINES`.
    LimitTooLarge,
    /// `offset` is past the last line of the file.
    OffsetOutOfRange {
        offset: usize,
        display_path: String,
        total: usize,
    },
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::OffsetNotPositive => {
                f.write_str("invalid arguments: offset must be a positive integer")
            }
            ReadError::LimitNotPositive => {
                f.write_str("invalid arguments: limit must be a positive integer")
            }
            ReadError::LimitTooLarge => f.write_str(
                "invalid arguments: limit must be less than or equal to 2000",
            ),
            ReadError::OffsetOutOfRange {
                offset,
                display_path,
                total,
            } => write!(
                f,
                "offset {offset} is out of range for \"{display_path}\" ({total} lines)"
            ),
        }
    }
}

impl std::error::Error for ReadError {}

/// The part of `line` that fits the UTF-16 unit budget, plus whether a
/// replacement char stands in for one that straddled the budget.
///
/// Returns `(kept, replaced)`; `kept` is a slice of `line`. When
/// `replaced` is true, the caller writes U+FFFD after `kept`: a 2-unit
/// char that straddles the budget cannot be kept whole — JavaScript keeps
/// half of such a char there, which a Rust `str` cannot hold, so it is
/// replaced instead.
fn line_prefix(line: &str) -> (&str, bool) {
    // Fast path: UTF-16 units never exceed UTF-8 bytes, so a line of at
    // most MAX_LINE_UNITS bytes cannot be over the unit budget.
    if line.len() <= MAX_LINE_UNITS {
        return (line, false);
    }
    let mut units = 0usize;
    for (index, ch) in line.char_indices() {
        let width = ch.len_utf16();
        if units + width > MAX_LINE_UNITS {
            // The char at `index` straddles the budget.
            return (&line[..index], width == 2);
        }
        units += width;
        if units == MAX_LINE_UNITS {
            return (&line[..index + ch.len_utf8()], false);
        }
    }
    (line, false)
}

/// Formats a `read` result as the tool-output text.
///
/// `real_path` goes into the `<path>` tag; `display_path` only appears in
/// error messages. Defaults: offset 1, limit [`MAX_LINES`]. Checks offset
/// first, then limit 0, then limit over [`MAX_LINES`].
///
/// ONE output String: selected lines are slices of `text` written straight
/// into it. Selection stops early when the next line would push the
/// written content over [`MAX_BYTES`]; the output is then "capped".
pub fn render_read(
    real_path: &str,
    display_path: &str,
    text: &str,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<String, ReadError> {
    let offset = offset.unwrap_or(1);
    let limit = limit.unwrap_or(MAX_LINES);
    if offset == 0 {
        return Err(ReadError::OffsetNotPositive);
    }
    if limit == 0 {
        return Err(ReadError::LimitNotPositive);
    }
    if limit > MAX_LINES {
        return Err(ReadError::LimitTooLarge);
    }

    // a. Skip the first offset-1 lines with memchr; `rest` starts at the
    // first wanted line (empty when the file has fewer lines).
    let mut rest = text;
    let mut skipped = 0usize;
    for _ in 1..offset {
        match memchr(b'\n', rest.as_bytes()) {
            Some(newline) => {
                skipped += 1;
                rest = &rest[newline + 1..];
            }
            None => break,
        }
    }

    // d. total: newlines in the whole text, plus 1 when the text is not
    // empty and does not end with "\n". The skipped part contributes its
    // newlines; the unselected rest is counted with memchr_iter.
    let total = skipped
        + memchr_iter(b'\n', rest.as_bytes()).count()
        + usize::from(!rest.is_empty() && !rest.ends_with('\n'));

    // Reserve for the output, not for the file: the window holds at most
    // MAX_BYTES of text plus a short "{n}: " prefix per line.
    let window = rest.len().min(MAX_BYTES) + limit.min(total) * 8;
    let mut out = String::with_capacity(window + real_path.len() + 256);
    out.push_str("<path>");
    out.push_str(real_path);
    out.push_str("</path>\n<type>file</type>\n<content>\n");

    // b/c. Select lines and write them straight into `out`. A line whose
    // size would push the written content over MAX_BYTES is not written:
    // the output is capped and selection stops.
    let mut lines_written = 0usize;
    let mut written = 0usize;
    let mut capped = false;
    let mut end = offset - 1;
    let mut remaining = rest;
    while lines_written < limit && !remaining.is_empty() {
        let line_end = memchr(b'\n', remaining.as_bytes()).unwrap_or(remaining.len());
        let raw = &remaining[..line_end];
        // One trailing "\r" is removed (CRLF files).
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        // b. Keep at most MAX_LINE_UNITS UTF-16 units.
        let (kept, replaced) = line_prefix(line);
        let truncated = kept.len() != line.len();
        // c. Size of the line: bytes of its text (suffix included, the
        // "{n}: " prefix not included) + 1 when a line was already
        // written (the joining "\n").
        let mut size = kept.len();
        if replaced {
            size += '\u{FFFD}'.len_utf8();
        }
        if truncated {
            size += TRUNCATED_SUFFIX.len();
        }
        if lines_written > 0 {
            size += 1;
        }
        if written + size > MAX_BYTES {
            capped = true;
            break;
        }
        written += size;
        let number = offset + lines_written;
        if lines_written > 0 {
            out.push('\n');
        }
        write!(out, "{number}: ")
            .expect("writing to a String is infallible");
        out.push_str(kept);
        if replaced {
            // JS keeps half of the straddling char; a Rust str cannot.
            out.push('\u{FFFD}');
        }
        if truncated {
            out.push_str(TRUNCATED_SUFFIX);
        }
        end = number;
        lines_written += 1;
        if line_end == remaining.len() {
            break; // last line had no trailing "\n"
        }
        remaining = &remaining[line_end + 1..];
    }

    // e. Out-of-range offset, except an empty file read from line 1.
    if !capped && offset > total && !(total == 0 && offset == 1) {
        return Err(ReadError::OffsetOutOfRange {
            offset,
            display_path: display_path.to_string(),
            total,
        });
    }

    // f/g. Footer, then the closing tag. With lines written, a blank line
    // separates them from the footer; with none, the footer stands alone
    // right after the "<content>" line.
    if lines_written > 0 {
        out.push_str("\n\n");
    }
    if capped {
        write!(
            out,
            "(Output capped. Showing lines {offset}-{end}. Use offset={continue_at} to continue.)",
            continue_at = end + 1
        )
        .expect("writing to a String is infallible");
    } else if end < total {
        write!(
            out,
            "(Showing lines {offset}-{end} of {total}. Use offset={continue_at} to continue.)",
            continue_at = end + 1
        )
        .expect("writing to a String is infallible");
    } else {
        write!(out, "(End of file - total {total} lines)")
            .expect("writing to a String is infallible");
    }
    out.push_str("\n</content>");
    Ok(out)
}
