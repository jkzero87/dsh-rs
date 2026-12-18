//! Text formatting of the `bash` tool result (piece 8 step 5a).
//!
//! `render_bash` turns one captured result into the single text the model
//! sees. The sandbox-denied marker and the 64000 output cap are not here:
//! the cap belongs to output capture, not to formatting.

use std::fmt::Write;

/// One captured output stream: its text plus how it was cut off.
#[derive(Debug)]
pub struct Stream<'a> {
    pub text: &'a str,
    pub truncated: bool,
    pub spill_path: Option<&'a str>,
}

/// How the command ended.
#[derive(Debug)]
pub enum Exit<'a> {
    Code(i32),
    Signal(&'a str),
}

/// One finished `bash` run, as captured by the executor.
#[derive(Debug)]
pub struct BashResult<'a> {
    pub stdout: Stream<'a>,
    pub stderr: Stream<'a>,
    pub exit: Exit<'a>,
    pub timed_out_ms: Option<u64>,
    pub stopped: Option<&'a str>,
}

/// Pushes one stream's text into `out`, followed by the truncation note
/// when the stream was truncated.
fn push_stream(out: &mut String, stream: &Stream) {
    out.push_str(stream.text);
    if !stream.truncated {
        return;
    }
    // The note goes on a line of its own, but only when text precedes it.
    if !stream.text.is_empty() {
        out.push('\n');
    }
    out.push_str("[output truncated; full output: ");
    match stream.spill_path {
        Some(path) => out.push_str(path),
        None => out.push_str("(unavailable)"),
    }
    out.push(']');
}

/// Renders a `bash` result as the tool-output text. ONE output String,
/// built with `push_str` and `write!` only: no intermediate Strings, no
/// `format!` for pieces.
///
/// Layout (piece 8 step 5a design, verified against dsh's recording in
/// tests/fixtures/minimal-005-request.json, messages[7], [9], [11]):
/// stdout text, then `[stderr]` + newline + stderr text when stderr is
/// not empty, `(no output)` when nothing was written, then the markers
/// `[timed out after {ms}ms]`, `[stopped: {reason}]`,
/// `[killed by signal: {s}]`, `[exit code: {n}]` (n != 0 only), in that
/// order, separated by newlines.
pub fn render_bash(r: &BashResult) -> String {
    let mut out = String::with_capacity(r.stdout.text.len() + r.stderr.text.len() + 256);

    // a/b. stdout text first; stderr only behind its marker when not empty.
    push_stream(&mut out, &r.stdout);
    if !r.stderr.text.is_empty() || r.stderr.truncated {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("[stderr]");
        out.push('\n');
        push_stream(&mut out, &r.stderr);
    }

    // c. Nothing at all was written.
    if out.is_empty() {
        out.push_str("(no output)");
    }

    // d/e. Markers in dsh's order. A marker is preceded by "\n" when the
    // output does not end with one: that starts the marker block, and,
    // since every marker ends with "]", it also separates markers from
    // each other. None follows the last.
    macro_rules! marker {
        ($($t:tt)*) => {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            write!(out, $($t)*).expect("writing to a String is infallible");
        };
    }
    if let Some(ms) = r.timed_out_ms {
        marker!("[timed out after {ms}ms]");
    }
    if let Some(reason) = r.stopped {
        marker!("[stopped: {reason}]");
    }
    match r.exit {
        Exit::Signal(name) => {
            marker!("[killed by signal: {name}]");
        }
        Exit::Code(code) if code != 0 => {
            marker!("[exit code: {code}]");
        }
        Exit::Code(_) => {}
    }
    out
}
