//! The advisory repeat-call guard (the 2026-12-23 task), ported from dsh's
//! `@deepseek-ai/dsh-repeat-tool-reminder`
//! (packages/guard/repeat-tool-reminder/src/index.ts). When the model makes
//! the exact same tool call several times in a row, the guard hands a short
//! message telling it to try something else; it never blocks a call.
//!
//! The chain key is the tool name plus the canonical arguments: the
//! arguments parsed as JSON with the keys of every object sorted
//! (serde_json keeps insertion order here), serialized again; a string that
//! does not parse stays the raw string. A successful `job_output` or
//! `job_list` empties the chain (dsh's `restartCountAfter`); a failed one
//! counts like any other call.
//!
//! [`FailureRepeater`] (the same task series) is the other guard of a turn:
//! it does not look at calls, it looks at failed bash RESULTS — the same
//! error line coming back under different commands — and notes it at count
//! 3 and 6. It never blocks a call, and a successful `dsh-web` search empties
//! its counts.

use std::collections::HashMap;

use serde_json::Value;

/// The gentle first-threshold reminder, copied word for word from dsh's
/// `GENTLE_REMINDER`.
const GENTLE_REMINDER: &str = "You are repeating the exact same tool call with identical arguments. Carefully analyze the previous result before calling again: if the task is not complete, try a different approach or different arguments instead of repeating the call.";

/// The arguments preview cap of dsh's `argumentsPreviewChars` default.
const ARGUMENTS_PREVIEW_CHARS: usize = 500;

/// The detailed later-threshold reminder, copied word for word from dsh's
/// `detailedReminder`.
fn detailed_reminder(tool_name: &str, count: u32, canonical_arguments: &str) -> String {
    format!(
        "Repeated tool call detected:\n- tool: {tool_name}\n- consecutive_calls: {count}\n- arguments: {canonical_arguments}\nThe repeated calls are not making progress. Do not call this tool with these exact arguments again. Inspect the latest result and choose a different action, different arguments, or finish the task if enough evidence has been gathered."
    )
}

/// Head-truncate the canonical arguments for quoting in the detailed
/// reminder, like dsh's `previewArguments`: cut at 500 characters, never
/// inside one, and mark how much was omitted.
fn preview_arguments(canonical: &str, cap: usize) -> String {
    let chars: Vec<char> = canonical.chars().collect();
    if chars.len() <= cap {
        canonical.to_string()
    } else {
        let head: String = chars[..cap].iter().collect();
        format!("{head}… (+{} more chars)", chars.len() - cap)
    }
}

/// Deep key-sort of a parsed-JSON value, like dsh's `sortJsonValue`: two
/// argument objects that differ only in property order canonicalize
/// identically.
fn sort_value(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(sort_value).collect()),
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().map(|(k, v)| (k, sort_value(v))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().collect())
        }
        other => other,
    }
}

/// Canonical string form of a call's arguments: parse as JSON and deep
/// key-sort, then serialize; a string that does not parse stays raw, like
/// dsh's raw-string fallback.
fn canonicalize(arguments: &str) -> String {
    match serde_json::from_str::<Value>(arguments) {
        Ok(value) => serde_json::to_string(&sort_value(value)).unwrap_or_else(|_| arguments.to_string()),
        Err(_) => arguments.to_string(),
    }
}

/// One agent's consecutive-repeat chain: the last tracked call's identity
/// key and its run length. Starts empty.
#[derive(Default)]
pub struct RepeatGuard {
    key: String,
    count: u32,
}

impl RepeatGuard {
    /// Advance the chain for one call and return the reminder at a
    /// threshold, or `None`. The same key as before counts up; another key
    /// restarts at 1. A successful `job_output` or `job_list` empties the
    /// chain. Count 3 answers the gentle reminder; counts 5 and 8 answer the
    /// detailed one with the arguments cut at 500 characters.
    pub fn observe(&mut self, name: &str, arguments: &str, is_error: bool) -> Option<String> {
        if !is_error && (name == "job_output" || name == "job_list") {
            self.key.clear();
            self.count = 0;
            return None;
        }
        let canonical = canonicalize(arguments);
        let key = format!("{name}\n{canonical}");
        if self.count > 0 && self.key == key {
            self.count += 1;
        } else {
            self.key = key;
            self.count = 1;
        }
        match self.count {
            3 => Some(GENTLE_REMINDER.to_string()),
            5 | 8 => Some(detailed_reminder(
                name,
                self.count,
                &preview_arguments(&canonical, ARGUMENTS_PREVIEW_CHARS),
            )),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// The failure repeater: the same error line coming back under different calls
// ---------------------------------------------------------------------------

/// The markers [`crate::notebook::bash_succeeded`] already reads as failed:
/// the last line of a failed bash result starts with one of them. Copied
/// here because notebook.rs stays untouched.
const FAILED_MARKERS: [&str; 4] =
    ["[exit code: ", "[killed by signal: ", "[timed out after ", "[stopped: "];

/// The words that name an error, in any case: the first line of a failed
/// result holding one of them is the line the repeater tracks.
const ERROR_WORDS: [&str; 7] =
    ["error", "failed", "exception", "panic", "fatal", "cannot", "not found"];

/// The marker a successful `dsh-web` search ends with: its last line starts
/// with it, and such a result empties the repeater's counts.
const WEB_SEARCH_MARKER: &str = "[web_search]";

/// The placeholder one normalized value becomes: numbers, hex addresses,
/// temp paths, times and ids all collapse to this one token, so lines that
/// differ only there count as the same failure.
const PLACEHOLDER: &str = "<X>";

/// The cap of the quoted line in the note, cut at a character boundary.
const QUOTED_LINE_MAX_CHARS: usize = 200;

/// The note at count 3 and 6: the fixed first sentence quotes the line, then
/// the guidance. [`FAILURE_NOTE_PREFIX`] is the fixed start the conversation
/// classifies as a rule.
const FAILURE_NOTE_PREFIX: &str = "The same failure came back";

fn failure_note(count: u32, line: &str) -> String {
    let quoted: String = line.chars().take(QUOTED_LINE_MAX_CHARS).collect();
    format!(
        "{FAILURE_NOTE_PREFIX} {count} times with different attempts: \"{quoted}\". Stop trying variants; write in one sentence what you do not know; if the cause is outside this repo, search that error with --zh, and if it is inside, read the code that produces it; then test one cause."
    )
}

/// Whether the last line of a bash result starts with one of the failed
/// markers, the test [`crate::notebook::bash_succeeded`] applies.
fn bash_failed(content: &str) -> bool {
    let last = content.lines().next_back().unwrap_or("");
    FAILED_MARKERS.iter().any(|marker| last.starts_with(marker))
}

/// The first line of the result that names an error (any case), or `None`
/// when no line does.
fn first_error_line(content: &str) -> Option<&str> {
    content.lines().find(|line| {
        let lower = line.to_lowercase();
        ERROR_WORDS.iter().any(|word| lower.contains(word))
    })
}

/// The UUID shape `8-4-4-4-12` hex at `chars[i..]`, its length or 0.
fn uuid_len(chars: &[char], i: usize) -> usize {
    const GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
    let mut pos = i;
    for (n, group) in GROUPS.iter().enumerate() {
        if n > 0 {
            if pos >= chars.len() || chars[pos] != '-' {
                return 0;
            }
            pos += 1;
        }
        if pos + group > chars.len() {
            return 0;
        }
        for &c in &chars[pos..pos + group] {
            if !c.is_ascii_hexdigit() {
                return 0;
            }
        }
        pos += group;
    }
    pos - i
}

/// One placeholder run at `chars[i..]`, its length or 0: a UUID, a `0x` hex
/// address, a `/tmp/` path, a `hh:mm:ss` time, or a run of digits. Tried in
/// this order so a UUID is never eaten by the digit rule.
fn placeholder_len(chars: &[char], i: usize) -> usize {
    let len = uuid_len(chars, i);
    if len > 0 {
        return len;
    }
    if i + 1 < chars.len()
        && chars[i] == '0'
        && chars[i + 1] == 'x'
        && i + 2 < chars.len()
        && chars[i + 2].is_ascii_hexdigit()
    {
        let mut pos = i + 2;
        while pos < chars.len() && chars[pos].is_ascii_hexdigit() {
            pos += 1;
        }
        return pos - i;
    }
    if chars[i..].starts_with(&['/', 't', 'm', 'p', '/']) {
        let mut pos = i + 5;
        while pos < chars.len() && !chars[pos].is_whitespace() {
            pos += 1;
        }
        return pos - i;
    }
    // hh:mm:ss: one or two digits, colon, two digits, colon, two digits.
    let digits = |from: usize, to: usize| (from..to).all(|j| chars.get(j).is_some_and(|c| c.is_ascii_digit()));
    if chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
        let start = if chars.get(i + 1).is_some_and(|c| c.is_ascii_digit()) { i + 2 } else { i + 1 };
        if chars.get(start) == Some(&':')
            && digits(start + 1, start + 3)
            && chars.get(start + 3) == Some(&':')
            && digits(start + 4, start + 6)
        {
            return start + 6 - i;
        }
    }
    if chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
        let mut pos = i;
        while pos < chars.len() && chars[pos].is_ascii_digit() {
            pos += 1;
        }
        return pos - i;
    }
    0
}

/// The normalized form of an error line: numbers, hex addresses, temp paths,
/// times and ids become one placeholder, so lines that differ only there are
/// one failure.
fn normalize(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        let len = placeholder_len(&chars, i);
        if len > 0 {
            out.push_str(PLACEHOLDER);
            i += len;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// One turn's failure repeater: the count of each normalized error line seen
/// in this turn's failed bash results, whatever the command was and whatever
/// ran between them. Starts empty.
#[derive(Default)]
pub struct FailureRepeater {
    counts: HashMap<String, u32>,
}

impl FailureRepeater {
    /// One bash result, as the loop has it: the tool name and the result
    /// text. A successful `dsh-web` search (its last line the
    /// `[web_search]` marker) empties every count. A failed result (the last
    /// line a failed marker) whose first error-naming line normalizes to a
    /// line already counted counts it up; the note answers at count 3 and
    /// again at 6. Nothing else ever answers, and a call is never blocked.
    pub fn observe(&mut self, name: &str, content: &str) -> Option<String> {
        if name != "bash" {
            return None;
        }
        let last = content.lines().next_back().unwrap_or("");
        if last.starts_with(WEB_SEARCH_MARKER) {
            self.counts.clear();
            return None;
        }
        if !bash_failed(content) {
            return None;
        }
        let line = first_error_line(content)?;
        let key = normalize(line);
        let count = self.counts.entry(key).or_insert(0);
        *count += 1;
        let count = *count;
        match count {
            3 | 6 => Some(failure_note(count, line)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FailureRepeater, RepeatGuard};

    /// A failed bash result: its text, then the exit marker as the last line.
    fn failed(text: &str, code: i32) -> String {
        format!("{text}\n[exit code: {code}]\n")
    }

    /// The result of a successful `dsh-web` search: its last line the marker.
    const SEARCH_OK: &str =
        "1. Page\n   https://example.com/a\n\n[web_search] engines used: keenable; engines failed: none; time: 1.00s\n";

    /// The same, with the English-only note line dsh-web prints just before the marker.
    const SEARCH_OK_WITH_NOTE: &str =
        "1. Page\n   https://example.com/a\n\nnote: only English was searched; before you say that something has no fix, search again with --zh\n[web_search] engines used: keenable; engines failed: none; time: 1.00s\n";

    #[test]
    fn same_call_eight_times_reminds_at_three_five_and_eight() {
        let mut guard = RepeatGuard::default();
        let mut answered: Vec<(u32, String)> = Vec::new();
        for i in 1..=8u32 {
            // The same call, alternating property order: the canonical
            // arguments must make one chain out of both.
            let arguments = if i % 2 == 0 {
                r#"{"b": 2, "a": 1}"#
            } else {
                r#"{"a": 1, "b": 2}"#
            };
            if let Some(text) = guard.observe("bash", arguments, false) {
                answered.push((i, text));
            }
        }
        let counts: Vec<u32> = answered.iter().map(|(i, _)| *i).collect();
        assert_eq!(counts, vec![3, 5, 8]);
        assert!(answered[0].1.starts_with("You are repeating the exact same tool call"));
        assert!(answered[1].1.contains("- consecutive_calls: 5\n"));
        assert!(answered[2].1.contains("- consecutive_calls: 8\n"));
    }

    #[test]
    fn different_call_in_between_restarts_the_count() {
        let mut guard = RepeatGuard::default();
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        // A different call: the chain restarts at 1.
        assert!(guard.observe("bash", r#"{"a": 2}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_some());
    }

    #[test]
    fn successful_job_output_empties_the_guard() {
        let mut guard = RepeatGuard::default();
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        // A successful job read ends the chain without counting.
        assert!(guard.observe("job_output", "{}", false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_some());
    }

    // The failure repeater: no model, pure text.

    #[test]
    fn three_commands_one_error_note_on_the_third() {
        let mut repeater = FailureRepeater::default();
        // Three different commands; the same error line under three different
        // hex addresses: one failure, the note on the third.
        let one = failed("[stderr]\ndriver failed to map BAR1 at 0x7f0000000000\n", 1);
        let two = failed("[stderr]\ndriver failed to map BAR1 at 0x7f12ab34cd00\n", 1);
        let three = failed("[stderr]\ndriver failed to map BAR1 at 0x7f9def012345\n", 1);
        assert!(repeater.observe("bash", &one).is_none());
        assert!(repeater.observe("bash", &two).is_none());
        let note = repeater.observe("bash", &three).expect("the note on the third");
        assert!(
            note.starts_with("The same failure came back 3 times with different attempts:"),
            "{note}"
        );
        // It quotes the line, and carries the guidance.
        assert!(note.contains("driver failed to map BAR1 at 0x7f9def012345"), "{note}");
        assert!(note.contains("Stop trying variants; write in one sentence what you do not know;"), "{note}");
        assert!(note.contains("if the cause is outside this repo, search that error with --zh, and if it is inside, read the code that produces it; then test one cause."), "{note}");
    }

    #[test]
    fn three_different_errors_no_note() {
        let mut repeater = FailureRepeater::default();
        assert!(repeater.observe("bash", &failed("[stderr]\npanic: bad state\n", 134)).is_none());
        assert!(repeater.observe("bash", &failed("[stderr]\nerror: expected semicolon\n", 101)).is_none());
        assert!(repeater.observe("bash", &failed("[stderr]\ncannot open display\n", 1)).is_none());
    }

    #[test]
    fn grep_exit_one_without_output_is_no_note() {
        let mut repeater = FailureRepeater::default();
        // grep with no match: exit 1, no output — no error line to track.
        for _ in 0..4 {
            assert!(repeater.observe("bash", "(no output)\n[exit code: 1]\n").is_none());
        }
    }

    #[test]
    fn successful_search_between_failures_empties_the_counts() {
        let mut repeater = FailureRepeater::default();
        let err = failed("[stderr]\nssh failed: connection refused\n", 255);
        assert!(repeater.observe("bash", &err).is_none());
        assert!(repeater.observe("bash", &err).is_none());
        // A successful dsh-web search sets all counts to 0.
        assert!(repeater.observe("bash", SEARCH_OK).is_none());
        assert!(repeater.observe("bash", &err).is_none());
        assert!(repeater.observe("bash", &err).is_none());
        assert!(repeater.observe("bash", &err).is_some());
    }

    #[test]
    fn search_with_the_english_note_line_still_empties_the_counts() {
        let mut repeater = FailureRepeater::default();
        let err = failed("[stderr]\nssh failed: connection refused\n", 255);
        assert!(repeater.observe("bash", &err).is_none());
        assert!(repeater.observe("bash", &err).is_none());
        // The note line sits between the results and the marker; the marker is still
        // the last line, so the search is recognized as successful.
        assert!(repeater.observe("bash", SEARCH_OK_WITH_NOTE).is_none());
        assert!(repeater.observe("bash", &err).is_none());
        assert!(repeater.observe("bash", &err).is_none());
        assert!(repeater.observe("bash", &err).is_some());
    }

    #[test]
    fn the_note_answers_again_at_six() {
        let mut repeater = FailureRepeater::default();
        let err = failed("[stderr]\ncargo failed: toolchain 1.85 not found\n", 101);
        let mut notes: Vec<u32> = Vec::new();
        for i in 1..=7 {
            if let Some(note) = repeater.observe("bash", &err) {
                assert!(note.starts_with(&format!("The same failure came back {i} times")), "{note}");
                notes.push(i);
            }
        }
        assert_eq!(notes, vec![3, 6]);
    }

    #[test]
    fn other_calls_between_failures_do_not_break_the_count() {
        let mut repeater = FailureRepeater::default();
        let err = failed("[stderr]\nssh failed: connection refused\n", 255);
        assert!(repeater.observe("bash", &err).is_none());
        // A successful plain bash and a non-bash tool come between: nothing changes.
        assert!(repeater.observe("bash", "ok\n").is_none());
        assert!(repeater.observe("read", "file text\n").is_none());
        assert!(repeater.observe("bash", &err).is_none());
        assert!(repeater.observe("bash", "ok\n").is_none());
        assert!(repeater.observe("bash", &err).is_some());
    }

    #[test]
    fn temp_paths_and_numbers_collapse_to_one_placeholder() {
        let mut repeater = FailureRepeater::default();
        let a = failed("[stderr]\ncannot bind socket /tmp/dsh-1001/agent.sock\n", 1);
        let b = failed("[stderr]\ncannot bind socket /tmp/dsh-2002/agent.sock\n", 1);
        let c = failed("[stderr]\ncannot bind socket /tmp/dsh-3003/agent.sock\n", 1);
        assert!(repeater.observe("bash", &a).is_none());
        assert!(repeater.observe("bash", &b).is_none());
        assert!(repeater.observe("bash", &c).is_some());
    }
}