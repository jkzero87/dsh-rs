//! Review task (Juan 2026-12-25): the "Review" button on the file-changes
//! card. It opens a new session with a review request ready in the
//! composer — it does not send it. The card's diff goes to a file under
//! `~/.local/share/dsh-rs/reviews` and the request points the new session
//! at that file.

use std::path::Path;

use super::state::{FileChangeStatus, TurnChanges};
use super::*;

/// The review request's template. `{REQUEST}` is the reviewed session's
/// nearest user message; `{DIFF_PATH}` is where the turn's diff was saved.
const PROMPT_TEMPLATE: &str = include_str!("review_prompt.txt");

/// The review prompt for `request` with the diff at `diff_path`: the
/// template above with the two placeholders replaced, nothing else.
pub(crate) fn review_prompt(request: &str, diff_path: &str) -> String {
    PROMPT_TEMPLATE
        .replace("{DIFF_PATH}", diff_path)
        .replace("{REQUEST}", request)
}

/// The review template's first line — what a review request starts with.
/// The automatic review reads it to tell its own request from a user's.
pub(crate) fn review_request_prefix() -> &'static str {
    PROMPT_TEMPLATE.lines().next().unwrap_or_default()
}

/// The fix request's template: the reviewer's report goes into
/// `{REPORT}`, and the reviewed change's label into `{CHANGE}`.
const FIX_PROMPT_TEMPLATE: &str = include_str!("fix_prompt.txt");

/// The fix prompt for `report` with the reviewed change in `change`: the
/// template above with `{CHANGE}` replaced before `{REPORT}`, so a report
/// that carries the text `{CHANGE}` is not touched, nothing else.
pub(crate) fn fix_prompt(report: &str, change: &str) -> String {
    FIX_PROMPT_TEMPLATE
        .replace("{CHANGE}", change)
        .replace("{REPORT}", report)
}

/// Whether the item at `index` is a review report: the assistant text
/// that ends a turn answering a review request. True when the item is an
/// AssistantText with text, no AssistantText or ToolCall follows it
/// before the next User item or the end, and the nearest User item before
/// it starts with the first line of the review template. The line comes
/// from the template itself, never written a second time. Pure: it runs
/// each time the row is drawn, with no copies of texts and no file read.
pub(crate) fn is_review_report(items: &[Item], index: usize) -> bool {
    let Some(item) = items.get(index) else {
        return false;
    };
    if item.kind != ItemKind::AssistantText || item.text.is_empty() {
        return false;
    }
    // The nearest user item before it must start with the review
    // template's first line.
    let Some(request) = items[..index]
        .iter()
        .rev()
        .find(|item| item.kind == ItemKind::User)
        .map(|item| item.text.as_str())
    else {
        return false;
    };
    if !request.starts_with(PROMPT_TEMPLATE.lines().next().unwrap_or_default()) {
        return false;
    }
    // Nothing after the text may be another assistant text or a tool call
    // before the next user item or the end of the list.
    let after = &items[index + 1..];
    let window: &[Item] = match after.iter().position(|item| item.kind == ItemKind::User) {
        Some(end) => &after[..end],
        None => after,
    };
    !window
        .iter()
        .any(|item| matches!(item.kind, ItemKind::AssistantText | ItemKind::ToolCall))
}

/// One file's status in words — the wire strings the card parses with.
fn status_word(status: FileChangeStatus) -> &'static str {
    match status {
        FileChangeStatus::Added => "added",
        FileChangeStatus::Modified => "modified",
        FileChangeStatus::Deleted => "deleted",
        FileChangeStatus::Renamed => "renamed",
    }
}

/// The turn's changes as review text: for each file one header line with
/// its status, its path (`old -> new` for a rename) and `+added -removed`,
/// then its diff. A cut diff adds the cut line; a binary file says so
/// instead of a diff. When the server cut the file list or the diffs, the
/// first line says so.
pub(crate) fn review_diff(changes: &TurnChanges) -> String {
    let mut out = String::new();
    if changes.files_cut || changes.total_cut {
        let mut notes = Vec::new();
        if changes.files_cut {
            notes.push("the file list was cut");
        }
        if changes.total_cut {
            notes.push("the diffs were cut for size");
        }
        out.push_str(&format!("Note: {}.\n", notes.join(", ")));
    }
    for file in &changes.files {
        let path = match &file.old_path {
            Some(old) if old != &file.path => format!("{old} -> {}", file.path),
            _ => file.path.clone(),
        };
        out.push_str(&format!(
            "{} {} +{} -{}\n",
            status_word(file.status),
            path,
            file.added,
            file.removed
        ));
        if file.binary {
            out.push_str("[binary file]\n");
            continue;
        }
        out.push_str(&file.diff);
        if !file.diff.is_empty() && !file.diff.ends_with('\n') {
            out.push('\n');
        }
        if file.diff_cut {
            out.push_str("[diff cut: read the file itself]\n");
        }
    }
    out
}

/// Delete the folder's `.diff` files older than 7 days. A read or remove
/// that fails leaves the file; the cleanup never stops a write.
fn clean_old_diffs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff = SystemTime::now() - Duration::from_secs(7 * 24 * 60 * 60);
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("diff") {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .map(|modified| modified < cutoff)
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Save the review diff as `dir/name` (the folder 0700, the file 0600, the
/// way `save_pasted_image` does for images). Before writing, the folder's
/// `.diff` files older than 7 days go.
pub(crate) fn write_review_diff(dir: &Path, name: &str, content: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    clean_old_diffs(dir);
    let path = dir.join(name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| e.to_string())?;
    file.write_all(content.as_bytes())
        .map_err(|e| e.to_string())?;
    // The open mode above is masked by umask; set 0600 for sure.
    let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    Ok(())
}

/// What one review preparation produces: the new session's id, the folder
/// it takes from the reviewed session, and the review prompt.
struct PreparedReview {
    id: String,
    folder: Option<String>,
    prompt: String,
}

impl ChatView {
    /// The part of `start_review` that finds the changes and the request,
    /// writes the diff and builds the prompt, as a function of the reviewed
    /// session `session_id` and the card's item index `index`. The new
    /// session's id names the diff file before the session exists; the file
    /// rides the new session. A diff that would not write sets the reviewed
    /// session's notice and returns `None`, as `start_review` does today;
    /// with no changes or no user message before the card it returns `None`
    /// without saying anything.
    fn prepare_review(
        &mut self,
        session_id: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<PreparedReview> {
        // The card's changes and the nearest user item before the card.
        let (changes, request) = {
            let chat = self.sessions.get(session_id)?;
            let item = chat.state.items.get(index)?;
            let changes = item.changes.clone()?;
            let request = chat.state.items[..index]
                .iter()
                .rev()
                .find(|item| item.kind == ItemKind::User)
                .map(|item| item.text.clone())?;
            (changes, request)
        };
        // The new session's id names the diff file before the session
        // exists; the file rides the new session.
        let id = new_session_id();
        let file_name = format!("{id}-turn-{}.diff", changes.turn);
        let diff_path = self.reviews_dir.join(&file_name);
        if let Err(error) =
            write_review_diff(&self.reviews_dir, &file_name, &review_diff(&changes))
        {
            // The error shows the way the app already shows a notice in the
            // chat — the image save's twin (composer.rs).
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.notice = Some(format!("Could not save the review diff: {error}"));
            }
            cx.notify();
            return None;
        }
        let prompt = review_prompt(&request, &diff_path.to_string_lossy());
        let folder = self
            .sessions
            .get(session_id)
            .and_then(|chat| chat.folder.clone());
        Some(PreparedReview {
            id,
            folder,
            prompt,
        })
    }

    /// The changes card's "Review" button. `index` is the card's item in
    /// the session on screen: the new session takes the reviewed session's
    /// folder, the effort "high", and the review prompt as its draft —
    /// ready in the composer, never sent. Without the card's changes or a
    /// user message before the card, nothing happens.
    pub(crate) fn start_review(&mut self, index: usize, cx: &mut Context<Self>) {
        // As `new_session`: a new session closes the settings panel.
        self.settings_open = false;
        let Some(session_id) = self.active.clone() else {
            return;
        };
        // The three differences from `new_session`: the folder is the
        // reviewed session's, the effort is "high", and the draft is the
        // review prompt — set before `activate`, which puts it in the
        // composer. The default effort and the last folder stay as they
        // were.
        let Some(prepared) = self.prepare_review(&session_id, index, cx) else {
            return;
        };
        self.create_session(
            prepared.id,
            prepared.folder,
            "high".to_string(),
            prepared.prompt,
            cx,
        );
    }

    /// The optional automatic review (2026-12-27): a task that changed code
    /// ended well, so the review the "Review" button opens starts by itself,
    /// in the background. `session_id` is the reviewed session and `index`
    /// the card's item in it. The new session takes the reviewed session's
    /// folder and the effort "high", and the prompt goes out by itself —
    /// it is NOT activated, does not close the settings nor touch the
    /// composer, and its draft stays empty.
    pub(crate) fn start_auto_review(
        &mut self,
        session_id: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(prepared) = self.prepare_review(session_id, index, cx) else {
            return;
        };
        // The new session, inserted the way `create_session` does — effort
        // "high" and the saved permission — but not activated and with an
        // empty draft.
        let mut chat = SessionChat::new(
            ChatState::new(self.cwd.clone()),
            SessionKind::Created,
            prepared.folder,
            "high".to_string(),
        );
        chat.auto_approve = self.settings.auto_approve;
        let id = prepared.id;
        self.sessions.insert(id.clone(), chat);
        // The prompt goes out by itself; a new session refreshes the list,
        // as `create_session` does.
        self.dispatch_prompt(&id, &prepared.prompt, cx);
        self.request_list(None);
        cx.notify();
    }

    /// Fix task (Juan 2026-12-25): the "Fix" button under a review report.
    /// `index` is the report's item in the session on screen: the new
    /// session takes the reviewed session's folder, the default effort, and
    /// the fix prompt of the report's text as its draft — ready in the
    /// composer, never sent. When the item is not a review report or a turn
    /// is still running, nothing happens.
    pub(crate) fn start_fix(&mut self, index: usize, cx: &mut Context<Self>) {
        // As `new_session`: a new session closes the settings panel.
        self.settings_open = false;
        let Some(session_id) = self.active.clone() else {
            return;
        };
        // The report's text and the session's folder; a turn still running
        // leaves the fix for later.
        let (report, folder) = {
            let Some(chat) = self.sessions.get(&session_id) else {
                return;
            };
            if chat.state.turn_running() || !is_review_report(&chat.state.items, index) {
                return;
            }
            let report = chat.state.items[index].text.clone();
            (report, chat.folder.clone())
        };
        // The reviewed change's label: the review session's own row in the
        // sidebar, without its leading "Review — ". Without the row or its
        // label, the fix prompt says "not known".
        let change = self
            .rows
            .iter()
            .find(|row| row.id == session_id)
            .and_then(|row| {
                let label = row.label.strip_prefix("Review — ").unwrap_or(&row.label);
                (!label.is_empty()).then(|| label.to_string())
            })
            .unwrap_or_else(|| "not known".to_string());
        let prompt = fix_prompt(&report, &change);
        // The differences from `new_session`: the folder is the reviewed
        // session's, the effort is the default one, and the draft is the
        // fix prompt — set before `activate`, which puts it in the
        // composer. The last folder stays as it was.
        let id = new_session_id();
        self.create_session(id, folder, self.default_effort.clone(), prompt, cx);
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports, not `use super::*`: the glob would import gpui's
    // `test` macro (layout_test.rs's header warns about it), which shadows
    // the built-in `#[test]` and re-expands without end.
    use super::super::state::{FileChange, FileChangeStatus, Item, ItemKind, TurnChanges};
    use super::{is_review_report, review_diff, review_prompt, PROMPT_TEMPLATE};

    /// One modified file with its diff cut and one binary file: the cut
    /// line follows the diff, the binary file says so instead.
    #[test]
    fn review_diff_marks_a_cut_diff_and_a_binary_file() {
        let changes = TurnChanges {
            turn: 3,
            files: vec![
                FileChange {
                    path: "src/lib.rs".into(),
                    old_path: None,
                    status: FileChangeStatus::Modified,
                    added: 2,
                    removed: 1,
                    binary: false,
                    diff: "@@ -1 +1 @@\n-old\n+new\n".into(),
                    diff_cut: true,
                },
                FileChange {
                    path: "assets/logo.png".into(),
                    old_path: None,
                    status: FileChangeStatus::Added,
                    added: 0,
                    removed: 0,
                    binary: true,
                    diff: String::new(),
                    diff_cut: false,
                },
            ],
            added: 2,
            removed: 1,
            files_cut: false,
            total_cut: false,
        };
        let text = review_diff(&changes);
        assert!(
            text.contains("modified src/lib.rs +2 -1\n"),
            "the modified file's header line is missing: {text}"
        );
        assert!(
            text.contains("@@ -1 +1 @@\n-old\n+new\n"),
            "the modified file's diff is missing: {text}"
        );
        assert!(
            text.contains("[diff cut: read the file itself]"),
            "the cut line is missing: {text}"
        );
        assert!(
            text.contains("added assets/logo.png +0 -0\n"),
            "the binary file's header line is missing: {text}"
        );
        assert!(
            text.contains("[binary file]"),
            "the binary file's mark is missing: {text}"
        );
    }

    /// Both values are in the text, no `{` placeholder is left, and the
    /// answer is told to begin with the REQUESTED: list.
    #[test]
    fn review_prompt_carries_both_values_and_no_placeholder() {
        let text = review_prompt("fix the bug", "/tmp/x/session-a-turn-1.diff");
        assert!(text.contains("fix the bug"), "the request is missing");
        assert!(
            text.contains("/tmp/x/session-a-turn-1.diff"),
            "the diff path is missing"
        );
        assert!(!text.contains('{'), "a placeholder is left: {text}");
        assert!(
            text.contains("How to review:"),
            "the review guidance is missing"
        );
        assert!(
            text.contains("Begin the answer with a list under the line REQUESTED:"),
            "the REQUESTED list rule is missing"
        );
        assert!(
            text.contains("- <the thing> => <file>:<line>")
                && text.contains("- <the thing> => MISSING"),
            "the two REQUESTED line forms are missing"
        );
        assert!(
            text.contains("An example written in the request is a thing requested too"),
            "the examples rule is missing"
        );
        assert!(
            text.trim().ends_with("an empty list is a good answer."),
            "the text does not end well: {text}"
        );
    }

    /// Fix task (Juan 2026-12-25): the report predicate. True for the last
    /// assistant text of a turn answering a review request; false for an
    /// earlier text of the same turn, and for the last text of a normal
    /// session.
    #[test]
    fn is_review_report_finds_only_the_last_text_of_a_review() {
        let item = |kind: ItemKind, text: &str| Item {
            kind,
            text: text.into(),
            tool: None,
            open: false,
            approval: None,
            changes: None,
            time: None,
        };
        let review = vec![
            item(ItemKind::User, PROMPT_TEMPLATE),
            item(ItemKind::Reasoning, "reading the code"),
            item(ItemKind::ToolCall, ""),
            item(ItemKind::AssistantText, "fault one is real"),
            item(ItemKind::AssistantText, "the report ends here"),
        ];
        assert!(
            is_review_report(&review, 4),
            "the last text of a review is the report"
        );
        assert!(
            !is_review_report(&review, 3),
            "an earlier text of the same turn is not the report"
        );
        let normal = vec![
            item(ItemKind::User, "fix the bug"),
            item(ItemKind::AssistantText, "done, the bug is fixed"),
        ];
        assert!(
            !is_review_report(&normal, 1),
            "the last text of a normal session is not a report"
        );
    }
}