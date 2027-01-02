//! The slow-search notice: when a `bash` call ran nothing but a recursive
//! search (`grep -r`, `rg`, `find`) and that search took 10 s or more, one
//! last line of the result tells the model the search was expensive, so it
//! names the folder it needs next time or reaches for the `grep` tool, which
//! skips ignored folders (the agent never learns a search was expensive on
//! its own).
//!
//! The command text is read with the notebook's command reader
//! ([`crate::notebook::split_command`]), the same reader the simple-bash-read
//! notice uses — no second parser. Anything the reader cannot split, a
//! pipeline (its later parts stay invisible to the reader), or any segment
//! that is not a search (or a plain `cd`) suppresses the line: when in doubt,
//! no line.

use std::time::Duration;

use crate::notebook::{Segment, split_command};

/// The floor a recursive search must reach before the notice rides the
/// result: 10 s.
const SLOW_SEARCH: Duration = Duration::from_secs(10);

/// The notice's text for one search that took `took`.
fn notice_line(took: Duration) -> String {
    format!(
        "[This search took {} s. Name the folder you need, or use the grep tool, which skips ignored folders.]",
        took.as_secs()
    )
}

/// The slow-search line for one command that ran `took`, `None` when the
/// line does not apply: a search faster than [`SLOW_SEARCH`], a command the
/// reader cannot split, a pipeline, or any segment that is not a recursive
/// search (`grep -r`, `rg`, `find`) or a plain `cd`.
pub fn slow_search_notice(command: &str, took: Duration) -> Option<String> {
    if took < SLOW_SEARCH {
        return None;
    }
    // A pipeline hides its later parts from the reader, so a slow command
    // could ride after the pipe unseen: no line.
    if command.contains('|') {
        return None;
    }
    let segments = split_command(command)?;
    if segments.iter().all(is_search_segment) {
        Some(notice_line(took))
    } else {
        None
    }
}

/// One segment that is only a recursive search, or a plain `cd` (which is
/// never slow).
fn is_search_segment(segment: &Segment) -> bool {
    match segment.words.first().map(String::as_str) {
        // `rg` is recursive by default; `find` always walks.
        Some("rg") | Some("find") => true,
        Some("grep") => segment.words[1..].iter().any(|arg| recursive_flag(arg)),
        Some("cd") => true,
        _ => false,
    }
}

/// Whether one grep argument is a recursive flag: `--recursive` or a short
/// cluster carrying `r` or `R` (`-r`, `-R`, `-rn`, ...).
fn recursive_flag(arg: &str) -> bool {
    if arg == "--recursive" {
        return true;
    }
    arg.strip_prefix('-')
        .filter(|flags| !flags.is_empty() && !flags.starts_with('-'))
        .is_some_and(|flags| flags.contains('r') || flags.contains('R'))
}

/// Appends the notice as the last line of a rendered result: the rendered
/// text, the exit code and the output cap stay as they are; the line rides
/// after them, and the cap never cuts it.
pub fn append_notice(text: &mut String, line: &str) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(line);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up duration: the tests never wait.
    fn slow() -> Duration {
        Duration::from_secs(12)
    }

    #[test]
    fn a_slow_recursive_search_gets_the_line() {
        let line = slow_search_notice("rg -n todo crates/", slow()).unwrap();
        assert_eq!(
            line,
            "[This search took 12 s. Name the folder you need, or use the grep tool, which skips ignored folders.]"
        );
        // The floor itself counts, for every search form.
        assert!(slow_search_notice("grep -rn pattern .", Duration::from_secs(10)).is_some());
        assert!(slow_search_notice("grep --recursive pattern .", slow()).is_some());
        assert!(slow_search_notice("find . -name '*.rs'", slow()).is_some());
        // A `cd` before the search does not suppress it.
        assert!(slow_search_notice("cd crates/ && rg todo", slow()).is_some());
    }

    #[test]
    fn a_fast_search_gets_no_line() {
        assert!(slow_search_notice("rg -n todo crates/", Duration::from_secs(9)).is_none());
        assert!(slow_search_notice("find . -name '*.rs'", Duration::ZERO).is_none());
    }

    #[test]
    fn a_slow_command_that_is_not_a_search_gets_no_line() {
        assert!(slow_search_notice("cargo build", slow()).is_none());
        assert!(slow_search_notice("sleep 30", slow()).is_none());
        assert!(slow_search_notice("./run.sh", slow()).is_none());
        // A grep without a recursive flag is not a recursive search.
        assert!(slow_search_notice("grep -n todo file.txt", slow()).is_none());
        // Anything else in the command suppresses the line.
        assert!(slow_search_notice("rg todo && cargo test", slow()).is_none());
        assert!(slow_search_notice("rg todo | wc -l", slow()).is_none());
        // The reader cannot split these, so no line.
        assert!(slow_search_notice("find . $(ls)", slow()).is_none());
        assert!(slow_search_notice("find . &", slow()).is_none());
    }

    #[test]
    fn the_line_rides_after_the_rendered_result() {
        let mut text = String::from("[exit code: 0]");
        append_notice(&mut text, "line");
        assert_eq!(text, "[exit code: 0]\nline");
        let mut text = String::new();
        append_notice(&mut text, "line");
        assert_eq!(text, "line");
    }
}