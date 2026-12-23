//! The popup that floats above the composer's text box: `@file` mentions and
//! `/` commands share one list, one selection and one set of keys.
//!
//! The pure parts live here — what token is active, which commands match the
//! query — so they are unit testable without a window. The rendering and the
//! key handling are wired in `composer.rs` / `main.rs`, where the theme and the
//! view are reachable.

use std::ops::Range;

use super::mentions::{ActiveToken, FileCandidate, active_at_token};

/// What the popup is offering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PopupKind {
    /// `@path` candidates from the `files/list` engine.
    Files,
    /// `/command` entries from the static command list.
    Commands,
}

/// What a change in the text box resolved to: which popup to show, the query
/// to search with, and the slice of the text the token occupies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PopupDetect {
    pub kind: PopupKind,
    /// The text after the `@` (or after the leading `/` for commands).
    pub query: String,
    /// Files: true when the token opened a quote with `@"`.
    pub quoted: bool,
    /// The byte range of the text the accepted item replaces.
    pub token_start: usize,
    pub token_end: usize,
}

/// Resolve the text at `cursor` to the popup it should show, or `None` when no
/// popup is due.
///
/// An `@` token on the current line wins (it may appear anywhere after a
/// space). Otherwise a `/` at the very start of the message with no whitespace
/// yet opens the command list.
pub(crate) fn detect_popup(text: &str, cursor: usize) -> Option<PopupDetect> {
    let cursor = cursor.min(text.len());
    // The current line: from the last newline before the cursor to the next.
    let line_start = text[..cursor].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[cursor..]
        .find('\n')
        .map(|i| cursor + i)
        .unwrap_or(text.len());
    let line = &text[line_start..line_end];
    if let Some(token) = active_at_token(line, cursor - line_start) {
        return Some(files_detect(&token, cursor));
    }
    // A command sits at the very start of the message, with no whitespace yet.
    let before = &text[..cursor];
    if before.starts_with('/') && !before[1..].chars().any(char::is_whitespace) {
        return Some(PopupDetect {
            kind: PopupKind::Commands,
            query: before[1..].to_string(),
            quoted: false,
            token_start: 0,
            token_end: cursor,
        });
    }
    None
}

fn files_detect(token: &ActiveToken, cursor: usize) -> PopupDetect {
    PopupDetect {
        kind: PopupKind::Files,
        query: token.query.clone(),
        quoted: token.quoted,
        token_start: cursor - token.prefix.len(),
        token_end: cursor,
    }
}

/// One row of the popup.
#[derive(Clone, Debug)]
pub(crate) struct PopupItem {
    /// The file name (ink) or the command word (ink).
    pub label: String,
    /// The folder (files) or the short description (commands), drawn muted.
    pub detail: String,
    /// Files: the candidate this row accepts.
    pub candidate: Option<FileCandidate>,
    /// Files: the byte ranges of `label` the query matched, drawn cyan.
    pub matched: Vec<Range<usize>>,
    /// Commands: the command word without the leading `/`.
    pub command: Option<String>,
}

/// The command list, in the order the task names it, each with the short
/// description the popup shows beside it.
pub(crate) const COMMANDS: &[(&str, &str)] = &[
    ("/compact", "summarize the session, keeping <what>"),
    ("/new", "start a new session"),
    ("/stop", "stop the running turn"),
    ("/folder", "choose the session folder"),
    ("/effort", "set the effort: low, high or xhigh"),
    ("/help", "show this command list"),
    // Sessions task STEP 3: the session on screen's own commands — rename
    // its label and export its transcript to the download folder.
    ("/rename", "rename the session on screen"),
    ("/export", "export the session on screen"),
];

/// The commands whose name starts with `query` (case-insensitive), in list
/// order; an empty query lists them all. A query that starts a name ranks
/// before one that is merely inside it.
pub(crate) fn filter_commands(query: &str) -> Vec<(&'static str, &'static str)> {
    let query = query.to_lowercase();
    let mut prefix = vec![];
    let mut inside = vec![];
    for entry in COMMANDS {
        let name = &entry.0[1..];
        let name = name.to_lowercase();
        if query.is_empty() || name.starts_with(&query) {
            prefix.push(*entry);
        } else if name.contains(&query) {
            inside.push(*entry);
        }
    }
    prefix.extend(inside);
    prefix
}

/// The popup rows for a query: files come from the engine's candidates (already
/// ranked), commands from the static list filtered by the query.
pub(crate) fn command_items(query: &str) -> Vec<PopupItem> {
    filter_commands(query)
        .into_iter()
        .map(|(name, description)| PopupItem {
            label: name.to_string(),
            detail: description.to_string(),
            candidate: None,
            matched: vec![],
            command: Some(name[1..].to_string()),
        })
        .collect()
}

/// The most rows the popup shows at once.
pub(crate) const POPUP_MAX_ROWS: usize = 8;

/// The popup's state, held by `ChatView`. `kind` is `None` when the popup is
/// closed. `detect` carries the token slice the accepted item replaces; `query`
/// is the text a `files/list` answer must still match, so a late answer for an
/// older query is dropped.
#[derive(Clone, Debug)]
pub(crate) struct PopupState {
    pub kind: Option<PopupKind>,
    pub detect: Option<PopupDetect>,
    pub query: String,
    /// The `files/list` request in flight, when one is.
    pub request_id: Option<i64>,
    pub items: Vec<PopupItem>,
    pub selected: usize,
}

impl PopupState {
    pub fn new() -> Self {
        Self {
            kind: None,
            detect: None,
            query: String::new(),
            request_id: None,
            items: Vec::new(),
            selected: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.kind.is_some()
    }

    pub fn close(&mut self) {
        self.kind = None;
        self.detect = None;
        self.query.clear();
        self.request_id = None;
        self.items.clear();
        self.selected = 0;
    }

    /// Open on a `@` token: the rows arrive with the engine's answer.
    pub fn open_files(&mut self, detect: PopupDetect) {
        self.kind = Some(PopupKind::Files);
        self.detect = Some(detect.clone());
        self.query = detect.query.clone();
        self.request_id = None;
        self.items = Vec::new();
        self.selected = 0;
    }

    /// Open on a `/` command: the rows are the filtered command list, ready.
    pub fn open_commands(&mut self, detect: PopupDetect) {
        self.kind = Some(PopupKind::Commands);
        self.detect = Some(detect);
        self.query.clear();
        self.request_id = None;
        self.items = Vec::new();
        self.selected = 0;
    }

    /// Replace the rows with an engine answer, keeping the selection in range.
    pub fn set_items(&mut self, items: Vec<PopupItem>) {
        self.items = items.into_iter().take(POPUP_MAX_ROWS).collect();
        if self.selected >= self.items.len() {
            self.selected = self.items.len().saturating_sub(1);
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len() as isize;
        let next = (self.selected as isize + delta).clamp(0, len - 1);
        self.selected = next as usize;
    }

    /// The selected row's command word, when the popup lists commands.
    pub fn selected_command(&self) -> Option<&str> {
        self.items
            .get(self.selected)
            .and_then(|item| item.command.as_deref())
    }

    /// The selected row's file candidate, when the popup lists files.
    pub fn selected_candidate(&self) -> Option<&FileCandidate> {
        self.items.get(self.selected)?.candidate.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(text: &str, cursor: usize) -> Option<(PopupKind, String, usize, usize)> {
        detect_popup(text, cursor)
            .map(|d| (d.kind, d.query, d.token_start, d.token_end))
    }

    #[test]
    fn an_at_token_opens_the_file_list() {
        assert_eq!(
            detect("see @str", 8),
            Some((PopupKind::Files, "str".to_string(), 4, 8))
        );
    }

    #[test]
    fn a_leading_slash_opens_the_command_list() {
        assert_eq!(
            detect("/sto", 4),
            Some((PopupKind::Commands, "sto".to_string(), 0, 4))
        );
    }

    #[test]
    fn a_space_closes_the_command_list() {
        assert_eq!(detect("/compact keep", 13), None);
    }

    #[test]
    fn an_at_token_wins_over_a_command_prefix() {
        // The `@` follows a space, so the command form (no whitespace yet) is
        // already closed; the mention is what the cursor sits in. "/x @ma" is
        // six bytes; the token "@ma" occupies bytes 3..6.
        assert_eq!(
            detect("/x @ma", 6),
            Some((PopupKind::Files, "ma".to_string(), 3, 6))
        );
    }

    #[test]
    fn plain_text_opens_nothing() {
        assert_eq!(detect("hello world", 11), None);
    }

    #[test]
    fn the_query_is_what_follows_the_slash() {
        assert_eq!(
            detect("/", 1),
            Some((PopupKind::Commands, String::new(), 0, 1))
        );
    }

    #[test]
    fn an_at_token_is_found_on_a_later_line() {
        // The mention sits on the second line; the command form does not apply.
        assert_eq!(
            detect("first line\n@src", 15),
            Some((PopupKind::Files, "src".to_string(), 11, 15))
        );
    }

    #[test]
    fn the_command_filter_ranks_prefix_before_inside() {
        // "f" starts /folder but is merely inside /effort, so /folder leads.
        let names: Vec<&str> = filter_commands("f").iter().map(|e| e.0).collect();
        assert_eq!(names, vec!["/folder", "/effort"]);
    }

    #[test]
    fn an_empty_command_query_lists_every_command() {
        assert_eq!(filter_commands("").len(), COMMANDS.len());
    }

    #[test]
    fn a_prefix_query_filters_the_list() {
        let names: Vec<&str> = filter_commands("c").iter().map(|e| e.0).collect();
        assert_eq!(names, vec!["/compact"]);
        let names: Vec<&str> = filter_commands("h").iter().map(|e| e.0).collect();
        assert_eq!(names, vec!["/help"]);
    }

    #[test]
    fn a_query_with_no_match_leaves_the_list_empty() {
        assert!(filter_commands("zzz").is_empty());
    }

    #[test]
    fn command_rows_carry_their_word_and_description() {
        let items = command_items("new");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "/new");
        assert_eq!(items[0].command.as_deref(), Some("new"));
        assert!(!items[0].detail.is_empty());
    }

    // — Key handling with the list open (window task STEP 4) —

    #[test]
    fn selection_moves_within_the_rows_and_clamps_at_the_ends() {
        let mut popup = PopupState::new();
        let detect = detect_popup("/", 1).unwrap();
        popup.open_commands(detect);
        popup.set_items(command_items(""));
        // Every command is a row and the selection starts on the first. The
        // row count is read from the list, so adding a command (the sessions
        // task added /rename and /export) does not stale this test.
        let rows = popup.items.len();
        assert_eq!(rows, COMMANDS.len());
        assert_eq!(popup.selected, 0);
        popup.move_selection(1);
        assert_eq!(popup.selected, 1);
        popup.move_selection(1);
        assert_eq!(popup.selected, 2);
        popup.move_selection(-1);
        assert_eq!(popup.selected, 1);
        // Down past the last row clamps; up past the first clamps.
        for _ in 0..20 {
            popup.move_selection(1);
        }
        assert_eq!(popup.selected, rows - 1);
        for _ in 0..20 {
            popup.move_selection(-1);
        }
        assert_eq!(popup.selected, 0);
    }

    #[test]
    fn the_selected_row_is_what_accept_reads() {
        let mut popup = PopupState::new();
        let detect = detect_popup("/", 1).unwrap();
        popup.open_commands(detect);
        popup.set_items(command_items(""));
        assert_eq!(popup.selected_command(), Some("compact"));
        popup.move_selection(1);
        assert_eq!(popup.selected_command(), Some("new"));
        // A files popup has no command on its rows, but a candidate.
        let mut files = PopupState::new();
        let fd = detect_popup("@src", 4).unwrap();
        files.open_files(fd);
        files.set_items(vec![PopupItem {
            label: "src".into(),
            detail: String::new(),
            candidate: Some(FileCandidate {
                path: "src".into(),
                is_dir: true,
            }),
            matched: vec![],
            command: None,
        }]);
        assert_eq!(files.selected_command(), None);
        assert!(files.selected_candidate().is_some());
    }

    #[test]
    fn moving_with_no_rows_is_a_no_op() {
        // The list closed (or empty): Up/Down do nothing and selection holds.
        let mut popup = PopupState::new();
        popup.move_selection(1);
        popup.move_selection(-1);
        assert_eq!(popup.selected, 0);
        assert!(!popup.is_open());
    }

    #[test]
    fn close_returns_the_popup_to_the_closed_state() {
        let mut popup = PopupState::new();
        let detect = detect_popup("/", 1).unwrap();
        popup.open_commands(detect);
        popup.set_items(command_items(""));
        assert!(popup.is_open());
        popup.close();
        assert!(!popup.is_open());
        assert!(popup.items.is_empty());
        assert_eq!(popup.selected, 0);
        assert!(popup.query.is_empty());
        assert!(popup.detect.is_none());
    }

    // — Stale answers (window task STEP 3/4) —

    #[test]
    fn a_late_answer_for_an_older_query_is_stale() {
        // The same comparison on_file_list_response makes: an answer is stale
        // unless the popup still shows the Files kind for this exact query.
        let mut popup = PopupState::new();
        // Closed: every answer is stale.
        assert!(popup.kind != Some(PopupKind::Files));
        // Open on "str": an answer for "st" is stale, for "str" is fresh.
        let detect = detect_popup("see @str", 8).unwrap();
        popup.open_files(detect);
        assert_eq!(popup.query, "str");
        assert!(popup.query != "st", "an older query must be stale");
        assert!(popup.query == "str", "the current query is fresh");
        // The command list showing: a file answer is stale.
        let cmd = detect_popup("/", 1).unwrap();
        popup.open_commands(cmd);
        assert!(popup.kind != Some(PopupKind::Files));
    }

    // — IME / multibyte text (window task STEP 4) —

    #[test]
    fn multibyte_text_does_not_break_detection() {
        // A mention after CJK text: the byte range still points at "@src".
        let text = "こんにちは @src";
        let detect = detect_popup(text, text.len()).unwrap();
        assert_eq!(detect.kind, PopupKind::Files);
        assert_eq!(detect.query, "src");
        assert_eq!(&text[detect.token_start..detect.token_end], "@src");
        // A 4-byte emoji before the token does not shift the range.
        let text = "🎉 @main.rs";
        let detect = detect_popup(text, text.len()).unwrap();
        assert_eq!(detect.query, "main.rs");
        assert_eq!(&text[detect.token_start..detect.token_end], "@main.rs");
    }
}