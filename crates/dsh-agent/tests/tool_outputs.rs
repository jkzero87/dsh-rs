//! Byte-level tests for the `bash` and `read` result formatting
//! (piece 8 step 5a).
//!
//! The recorded cases compare against dsh's own output, captured in
//! tests/fixtures/minimal-005-request.json (messages is 0-based):
//! - messages[5]: render_read of tests/fixtures/dsh-exec-lib.rs.txt with
//!   default offset and limit.
//! - messages[7] and messages[11]: stdout is the whole recorded content,
//!   exit code 0.
//! - messages[9]: stdout empty, stderr "bash: line 1: rg: command not
//!   found\n", exit code 127.
//!
//! The cases without a recording expect the exact text the design rules
//! produce. Every comparison prints the first differing byte offset and
//! 60 bytes around it when it fails.

use dsh_agent::bash_output::{render_bash, BashResult, Exit, Stream};
use dsh_agent::read_output::{render_read, MAX_LINES};
use std::fs;

/// Compare two outputs byte for byte. On mismatch, panic with the first
/// differing byte offset and 60 bytes around it.
fn assert_same(expected: &str, actual: &str, what: &str) {
    if expected == actual {
        return;
    }
    let (e, a) = (expected.as_bytes(), actual.as_bytes());
    let common = e.len().min(a.len());
    let first = (0..common).position(|i| e[i] != a[i]).unwrap_or(common);
    let lo = first.saturating_sub(30);
    panic!(
        "{what}: mismatch at byte {first} (expected len {}, actual len {})\n\
         expected around: {:?}\n\
         actual around:   {:?}",
        e.len(),
        a.len(),
        &e[lo..(first + 60).min(e.len())],
        &a[lo..(first + 60).min(a.len())]
    );
}

/// The content of a tool message of the recording, 0-based index.
fn tool_message(index: usize) -> String {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/minimal-005-request.json"
    );
    let body: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(path).expect("recording fixture reads"))
            .expect("recording fixture parses");
    body["messages"][index]["content"]
        .as_str()
        .unwrap_or_else(|| panic!("messages[{index}] has string content"))
        .to_string()
}

fn empty_stream() -> Stream<'static> {
    Stream {
        text: "",
        truncated: false,
        spill_path: None,
    }
}

#[test]
fn read_matches_the_recording() {
    let text = include_str!("fixtures/dsh-exec-lib.rs.txt");
    let path = "/home/jkzero/dsh-rs/crates/dsh-exec/src/lib.rs";
    let rendered =
        render_read(path, path, text, None, None).expect("default offset and limit are valid");
    assert_same(&tool_message(5), &rendered, "messages[5] read output");
}

#[test]
fn bash_stdout_matches_the_recording() {
    // messages[7]: a plain `rg` listing, exit code 0, no stderr. The
    // rendered output must be the recorded content itself.
    let recorded = tool_message(7);
    let result = BashResult {
        stdout: Stream {
            text: &recorded,
            truncated: false,
            spill_path: None,
        },
        stderr: empty_stream(),
        exit: Exit::Code(0),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    assert_same(&recorded, &render_bash(&result), "messages[7] bash output");

    // messages[11]: `rg -n` with line numbers, exit code 0.
    let recorded = tool_message(11);
    let result = BashResult {
        stdout: Stream {
            text: &recorded,
            truncated: false,
            spill_path: None,
        },
        stderr: empty_stream(),
        exit: Exit::Code(0),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    assert_same(&recorded, &render_bash(&result), "messages[11] bash output");
}

#[test]
fn bash_stderr_matches_the_recording() {
    // messages[9]: `rg` missing, exit code 127.
    let result = BashResult {
        stdout: empty_stream(),
        stderr: Stream {
            text: "bash: line 1: rg: command not found\n",
            truncated: false,
            spill_path: None,
        },
        exit: Exit::Code(127),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    let rendered = render_bash(&result);
    assert_same(&tool_message(9), &rendered, "messages[9] bash output");
    assert_same(
        "[stderr]\nbash: line 1: rg: command not found\n[exit code: 127]",
        &rendered,
        "messages[9] expected text",
    );
}

#[test]
fn bash_no_output() {
    let result = BashResult {
        stdout: empty_stream(),
        stderr: empty_stream(),
        exit: Exit::Code(0),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    assert_same("(no output)", &render_bash(&result), "no output");
}

#[test]
fn bash_stdout_without_final_newline_then_stderr() {
    let result = BashResult {
        stdout: Stream {
            text: "abc",
            truncated: false,
            spill_path: None,
        },
        stderr: Stream {
            text: "err\n",
            truncated: false,
            spill_path: None,
        },
        exit: Exit::Code(0),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    assert_same(
        "abc\n[stderr]\nerr\n",
        &render_bash(&result),
        "stdout without final newline + stderr",
    );
}

#[test]
fn bash_timed_out_with_exit_code() {
    let result = BashResult {
        stdout: Stream {
            text: "work",
            truncated: false,
            spill_path: None,
        },
        stderr: empty_stream(),
        exit: Exit::Code(143),
        timed_out_ms: Some(5000),
        stopped: None,
        denied_mode: None,
    };
    assert_same(
        "work\n[timed out after 5000ms]\n[exit code: 143]",
        &render_bash(&result),
        "timed out + exit 143",
    );
}

#[test]
fn bash_killed_by_signal() {
    let result = BashResult {
        stdout: Stream {
            text: "work",
            truncated: false,
            spill_path: None,
        },
        stderr: empty_stream(),
        exit: Exit::Signal("SIGKILL"),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    assert_same(
        "work\n[killed by signal: SIGKILL]",
        &render_bash(&result),
        "SIGKILL",
    );
}

#[test]
fn bash_truncated_stdout() {
    // With a spill path.
    let result = BashResult {
        stdout: Stream {
            text: "partial",
            truncated: true,
            spill_path: Some("/tmp/spill.txt"),
        },
        stderr: empty_stream(),
        exit: Exit::Code(0),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    assert_same(
        "partial\n[output truncated; full output: /tmp/spill.txt]",
        &render_bash(&result),
        "truncated with spill path",
    );
    // Without a spill path.
    let result = BashResult {
        stdout: Stream {
            text: "partial",
            truncated: true,
            spill_path: None,
        },
        stderr: empty_stream(),
        exit: Exit::Code(0),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    assert_same(
        "partial\n[output truncated; full output: (unavailable)]",
        &render_bash(&result),
        "truncated without spill path",
    );
    // Truncation with no text: the note stands alone, no "\n" before it.
    let result = BashResult {
        stdout: Stream {
            text: "",
            truncated: true,
            spill_path: None,
        },
        stderr: empty_stream(),
        exit: Exit::Code(0),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    assert_same(
        "[output truncated; full output: (unavailable)]",
        &render_bash(&result),
        "truncated empty text",
    );
}

#[test]
fn bash_truncated_stderr_without_text() {
    // dsh prints the stderr section when stderr has text OR was truncated.
    // Here stderr is empty but truncated, so the marker and the truncation
    // note must still appear.
    let result = BashResult {
        stdout: empty_stream(),
        stderr: Stream {
            text: "",
            truncated: true,
            spill_path: Some("/tmp/spill.txt"),
        },
        exit: Exit::Code(1),
        timed_out_ms: None,
        stopped: None,
        denied_mode: None,
    };
    assert_same(
        "[stderr]\n[output truncated; full output: /tmp/spill.txt]\n[exit code: 1]",
        &render_bash(&result),
        "truncated stderr without text",
    );
}

#[test]
fn read_empty_file() {
    let rendered = render_read("/p", "/p", "", None, None).expect("empty file reads");
    assert_same(
        "<path>/p</path>\n<type>file</type>\n<content>\n(End of file - total 0 lines)\n</content>",
        &rendered,
        "empty file",
    );
}

#[test]
fn read_file_without_final_newline() {
    let rendered = render_read("/p", "/p", "a\nb", None, None).expect("reads");
    assert_same(
        "<path>/p</path>\n<type>file</type>\n<content>\n1: a\n2: b\n\n(End of file - total 2 lines)\n</content>",
        &rendered,
        "no final newline",
    );
}

#[test]
fn read_crlf_lines() {
    let rendered = render_read("/p", "/p", "a\r\nb\r\n", None, None).expect("reads");
    assert_same(
        "<path>/p</path>\n<type>file</type>\n<content>\n1: a\n2: b\n\n(End of file - total 2 lines)\n</content>",
        &rendered,
        "CRLF lines",
    );
}

#[test]
fn read_line_unit_truncation() {
    // A line of exactly 2000 units stays whole; a line of 2001 units is
    // cut to 2000 units and gets the suffix.
    let exact = "x".repeat(2000);
    let over = "y".repeat(2001);
    let text = format!("{exact}\n{over}\n");
    let rendered = render_read("/p", "/p", &text, None, None).expect("reads");
    let expected = format!(
        "<path>/p</path>\n<type>file</type>\n<content>\n1: {exact}\n2: {}... (line truncated to 2000 chars)\n\n(End of file - total 2 lines)\n</content>",
        &over[..2000]
    );
    assert_same(&expected, &rendered, "unit truncation");
}

#[test]
fn read_emoji_line_truncation() {
    // 1001 emoji = 2002 units: keep 1000 emoji (2000 units) + suffix.
    let text = format!("{}\n", "😀".repeat(1001));
    let rendered = render_read("/p", "/p", &text, None, None).expect("reads");
    let expected = format!(
        "<path>/p</path>\n<type>file</type>\n<content>\n1: {}... (line truncated to 2000 chars)\n\n(End of file - total 1 lines)\n</content>",
        "😀".repeat(1000)
    );
    assert_same(&expected, &rendered, "emoji line truncation");
}

#[test]
fn read_straddling_char_replaced() {
    // 1999 "a" then one emoji: the emoji straddles the 2000-unit budget
    // (1999 + 2 > 2000), so U+FFFD takes its place.
    let text = format!("{}😀\n", "a".repeat(1999));
    let rendered = render_read("/p", "/p", &text, None, None).expect("reads");
    let expected = format!(
        "<path>/p</path>\n<type>file</type>\n<content>\n1: {}\u{FFFD}... (line truncated to 2000 chars)\n\n(End of file - total 1 lines)\n</content>",
        "a".repeat(1999)
    );
    assert_same(&expected, &rendered, "straddling char");
}

#[test]
fn read_offset_and_limit_in_the_middle() {
    let text = "l1\nl2\nl3\nl4\nl5\n";
    let rendered = render_read("/p", "/p", text, Some(2), Some(2)).expect("reads");
    assert_same(
        "<path>/p</path>\n<type>file</type>\n<content>\n2: l2\n3: l3\n\n(Showing lines 2-3 of 5. Use offset=4 to continue.)\n</content>",
        &rendered,
        "offset 2 limit 2",
    );
}

#[test]
fn read_byte_cap_reached() {
    // Lines of 100 bytes: line 1 costs 100, each later line 101 (the
    // joining "\n"). 506 lines fit in MAX_BYTES (100 + 505*101 = 51105);
    // line 507 would reach 51206, so the output is capped after 506.
    let line = "a".repeat(100);
    let text = (line.clone() + "\n").repeat(600);
    let rendered = render_read("/p", "/p", &text, None, None).expect("reads");
    let lines = (0..506)
        .map(|i| format!("{}: {}", i + 1, line))
        .collect::<Vec<String>>()
        .join("\n");
    let expected = format!(
        "<path>/p</path>\n<type>file</type>\n<content>\n{lines}\n\n(Output capped. Showing lines 1-506. Use offset=507 to continue.)\n</content>"
    );
    assert_same(&expected, &rendered, "byte cap");
}

#[test]
fn read_offset_past_the_end() {
    let err = render_read("/p", "/p", "a\nb\n", Some(4), None).unwrap_err();
    assert_same(
        "offset 4 is out of range for \"/p\" (2 lines)",
        &err.to_string(),
        "offset past end",
    );
    // An empty file has 0 lines; only offset 1 is excepted.
    let err = render_read("/p", "/p", "", Some(2), None).unwrap_err();
    assert_same(
        "offset 2 is out of range for \"/p\" (0 lines)",
        &err.to_string(),
        "empty file past end",
    );
}

#[test]
fn read_invalid_arguments() {
    // Offset is checked first, even when the limit is also invalid.
    let err = render_read("/p", "/p", "", Some(0), Some(0)).unwrap_err();
    assert_same(
        "invalid arguments: offset must be a positive integer",
        &err.to_string(),
        "offset 0 wins",
    );
    let err = render_read("/p", "/p", "", None, Some(0)).unwrap_err();
    assert_same(
        "invalid arguments: limit must be a positive integer",
        &err.to_string(),
        "limit 0",
    );
    let err = render_read("/p", "/p", "", None, Some(MAX_LINES + 1)).unwrap_err();
    assert_same(
        "invalid arguments: limit must be less than or equal to 2000",
        &err.to_string(),
        "limit over 2000",
    );
}
