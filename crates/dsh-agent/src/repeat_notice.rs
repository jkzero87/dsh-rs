//! The repeat-run notice: when a `bash` call runs a `cargo test` that keeps
//! failing, one line at the end of the result tells the model the test has
//! failed N times in a row and to stop changing the test. The command text
//! is read with the notebook's command reader ([`crate::notebook::split_command`]),
//! the same reader the slow-search notice uses — no second parser. The key
//! names the package (`-p`), the test file (`--test`) and the name filter;
//! a command with no `cargo test` or no name filter has no key: a whole
//! suite is never counted. [`RepeatRuns`] counts the failed runs of one key
//! in a row; a passing run of the key puts it back to 0. The notice comes
//! at the 5th failed run in a row and again at every 5th after it. Pure: no
//! clock and no I/O.

use std::collections::HashMap;

use crate::notebook::{Segment, split_command};
use crate::{Message, local_tools};

/// The failed runs in a row that bring the notice: the 5th and every 5th.
const NOTICE_EVERY: usize = 5;

/// The notice's text for one key at `count` failed runs in a row.
fn notice_line(count: usize, key: &str) -> String {
    format!(
        "This test has now failed {} times in a row: {}. Another try of the same kind will probably fail too. Stop changing the test. Write down in two lines what you know for sure, read the code that it runs, and if the cause is not clear, report what you see instead of trying again.",
        count, key
    )
}

/// The key of the test one `bash` command runs: the package (`-p`), the test
/// file (`--test`) and the name filter, joined with `/`. `None` when the
/// command holds no `cargo test`, or no name filter: a whole suite is never
/// counted. Leading `cd <path>`, `timeout <N>` and `VAR=value` words are
/// skipped; flags such as `--offline`, `--release` or `--nocapture` do not
/// enter the key; everything after `--` and after a pipe is dropped.
pub fn test_key(command: &str) -> Option<String> {
    let segments = split_command(command)?;
    let (words, test_at) = find_cargo_test(&segments)?;
    let mut package: Option<String> = None;
    let mut test_file: Option<String> = None;
    let mut filter: Option<String> = None;
    let mut i = test_at + 1;
    while i < words.len() {
        let word = words[i].as_str();
        if word == "--" {
            // Everything after `--` is the test binary's own argument.
            break;
        }
        match word {
            "-p" | "--package" => {
                package = words.get(i + 1).cloned();
                i += 2;
            }
            "--test" => {
                test_file = words.get(i + 1).cloned();
                i += 2;
            }
            w if w.starts_with("--package=") => {
                package = Some(w.strip_prefix("--package=").unwrap_or_default().to_string());
                i += 1;
            }
            w if w.starts_with("--test=") => {
                test_file = Some(w.strip_prefix("--test=").unwrap_or_default().to_string());
                i += 1;
            }
            w if w.starts_with('-') => {
                // A flag: `--offline`, `--release`, ... never names a part.
                i += 1;
            }
            w => {
                // The first plain word is the name filter.
                if filter.is_none() {
                    filter = Some(w.to_string());
                }
                i += 1;
            }
        }
    }
    let filter = filter?;
    let mut parts: Vec<String> = Vec::new();
    parts.extend(package);
    parts.extend(test_file);
    parts.push(filter);
    Some(parts.join("/"))
}

/// The words of the first segment that holds `cargo test`, and the index of
/// its `test` word. Only segments that are not after a pipe: what a pipe
/// feeds is not the test.
fn find_cargo_test(segments: &[Segment]) -> Option<(&[String], usize)> {
    for segment in segments {
        if segment.piped {
            continue;
        }
        let mut i = after_prefix(&segment.words);
        while i + 1 < segment.words.len() {
            if segment.words[i] == "cargo" && segment.words[i + 1] == "test" {
                return Some((&segment.words, i + 1));
            }
            i += 1;
        }
    }
    None
}

/// The index the leading words leave: `cd <path>`, `timeout <N>` and
/// `VAR=value` are skipped, the first other word stops the skip.
fn after_prefix(words: &[String]) -> usize {
    let mut i = 0;
    while i < words.len() {
        let word = words[i].as_str();
        if matches!(word, "cd" | "timeout") && i + 1 < words.len() {
            i += 2;
        } else if is_env_assignment(word) {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Whether one word is a `VAR=value` assignment: a name of letters, digits
/// and `_`, starting with a letter or `_`, then `=`.
fn is_env_assignment(word: &str) -> bool {
    match word.find('=') {
        Some(pos) if pos > 0 => {
            let name = &word[..pos];
            name.starts_with(|c: char| c.is_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

/// Counts the failed runs of each key in a row. A passing run of a key puts
/// that key back to 0. `note` gives the notice at the [`NOTICE_EVERY`]-th
/// failed run in a row of a key and again at every [`NOTICE_EVERY`]-th after
/// it.
#[derive(Default)]
pub struct RepeatRuns {
    counts: HashMap<String, usize>,
}

impl RepeatRuns {
    /// One `bash` run of the test with key `key`: it failed or it passed.
    /// Returns the notice when the run is the [`NOTICE_EVERY`]-th failed run
    /// in a row (or a multiple of it), and `None` otherwise.
    pub fn note(&mut self, key: &str, failed: bool) -> Option<String> {
        let count = if failed {
            let entry = self.counts.entry(key.to_string()).or_default();
            *entry += 1;
            *entry
        } else {
            self.counts.insert(key.to_string(), 0);
            0
        };
        if failed && count >= NOTICE_EVERY && count % NOTICE_EVERY == 0 {
            Some(notice_line(count, key))
        } else {
            None
        }
    }
}

/// The exit code of a rendered bash result: the "[exit code: N]" marker
/// when the text carries one, 0 when not (the writer puts the marker on
/// non-zero exits only, [`crate::bash_output`]).
fn result_exit_code(text: &str) -> i32 {
    const MARKER: &str = "[exit code: ";
    if let Some(start) = text.find(MARKER) {
        let rest = &text[start + MARKER.len()..];
        let end = rest.find(']').unwrap_or(rest.len());
        if let Ok(code) = rest[..end].parse::<i32>() {
            return code;
        }
    }
    0
}

/// Seeds a resumed session's counter from its replayed log: walks the
/// messages in order, and for every `bash` tool call whose command holds a
/// test key, feeds [`RepeatRuns::note`] the outcome of the tool result with
/// the same call id, classified by [`crate::local_tools::run_outcome`] (the
/// exit code is the "[exit code: N]" marker when the rendered text carries
/// one, 0 when not). Nothing is appended; the counts continue, so a
/// compaction or a restart does not put the count back to 0.
pub fn seed(repeat: &mut RepeatRuns, messages: &[Message]) {
    // The results by call id: a result always follows its call.
    let mut results: HashMap<&str, &str> = HashMap::new();
    for message in messages {
        if let Message::ToolResult {
            content,
            tool_call_id,
        } = message
        {
            results.insert(tool_call_id.as_str(), content.as_str());
        }
    }
    for message in messages {
        let Message::Assistant { tool_calls, .. } = message else {
            continue;
        };
        for call in tool_calls {
            if call.name != "bash" {
                continue;
            }
            let command = serde_json::from_str::<serde_json::Value>(&call.arguments).ok().and_then(
                |args| {
                    args.get("command")
                        .and_then(serde_json::Value::as_str)
                        .map(String::from)
                },
            );
            let Some(key) = command.as_deref().and_then(test_key) else {
                continue;
            };
            if let Some(failed) = results
                .get(call.id.as_str())
                .and_then(|content| {
                    local_tools::run_outcome(content, Some(result_exit_code(content)))
                })
            {
                repeat.note(&key, failed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolCall;

    const CMD_A: &str = "cd /home/jkzero/dsh-pair-home/b && timeout 40 cargo test --offline -p dsh-pair --test pair two_early_writes_in_a_chain -- --nocapture 2>&1 | grep -E \"panicked\" | head -30";
    const CMD_B: &str = "cd /home/jkzero/dsh-pair-home/b && timeout 60 cargo test --offline -p dsh-pair --test pair two_early_writes_in_a_chain 2>&1 | tail -8";

    #[test]
    fn the_two_real_commands_give_the_same_key() {
        let a = test_key(CMD_A).expect("a key");
        let b = test_key(CMD_B).expect("a key");
        assert_eq!(a, b);
        assert!(a.contains("dsh-pair"), "{}", a);
        assert!(a.contains("pair"), "{}", a);
        assert!(a.contains("two_early_writes_in_a_chain"), "{}", a);
        assert!(!a.contains("offline"), "{}", a);
        assert!(!a.contains("nocapture"), "{}", a);
    }

    #[test]
    fn no_cargo_test_or_no_filter_gets_no_key() {
        assert!(test_key("echo hello").is_none());
        assert!(test_key("cargo build --offline").is_none());
        // A whole suite: no name filter.
        assert!(test_key("cd /x && cargo test").is_none());
        assert!(test_key("cargo test --offline -p dsh-pair --test pair").is_none());
        // The filter after `--` does not count.
        assert!(test_key("cargo test -p dsh-pair --test pair -- --nocapture").is_none());
    }

    #[test]
    fn the_line_comes_at_the_fifth_and_a_pass_starts_again() {
        let key = "dsh-pair/pair/two_early_writes_in_a_chain";
        let mut runs = RepeatRuns::default();
        for _ in 0..4 {
            assert!(runs.note(key, true).is_none());
        }
        assert_eq!(
            runs.note(key, true).as_deref(),
            Some(notice_line(5, key).as_str())
        );
        // A pass puts the key back to 0.
        assert!(runs.note(key, false).is_none());
        for _ in 0..4 {
            assert!(runs.note(key, true).is_none());
        }
        assert!(runs.note(key, true).is_some());
        // Every 5th after the 5th also gives the line.
        for _ in 0..4 {
            assert!(runs.note(key, true).is_none());
        }
        assert!(runs.note(key, true).is_some());
    }

    #[test]
    fn the_keys_do_not_mix() {
        let mut runs = RepeatRuns::default();
        for _ in 0..4 {
            assert!(runs.note("one", true).is_none());
            assert!(runs.note("two", true).is_none());
        }
        assert!(runs.note("one", true).is_some());
        // "two" is at 4: its own 5th failure gives the line, not "one"'s.
        assert!(runs.note("two", true).is_some());
    }

    /// One failed `bash` run of `CMD_A` in the log: the assistant call, then
    /// its result with the failure marker and an exit code.
    fn failed_run(id: &str) -> Vec<Message> {
        vec![
            Message::Assistant {
                content: None,
                reasoning_content: String::new(),
                tool_calls: vec![ToolCall {
                    id: id.to_string(),
                    name: "bash".to_string(),
                    arguments: serde_json::json!({"command": CMD_A}).to_string(),
                }],
            },
            Message::ToolResult {
                content: "test result: FAILED. 0 passed; 1 failed; 0 ignored\n[exit code: 101]"
                    .to_string(),
                tool_call_id: id.to_string(),
            },
        ]
    }

    #[test]
    fn a_resumed_log_counts_on() {
        let key = test_key(CMD_A).expect("a key");
        let mut messages = Vec::new();
        for i in 0..4 {
            messages.extend(failed_run(&format!("call-{i}")));
        }
        let mut runs = RepeatRuns::default();
        seed(&mut runs, &messages);
        // The log holds four failed runs of the key; the fifth gives the
        // notice — and only the fifth, so the seed counted exactly four.
        assert!(runs.note(&key, true).is_some());
    }
}