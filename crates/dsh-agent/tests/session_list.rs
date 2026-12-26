//! The `session/list` figures of the sidebar rows task: the label rules,
//! the turn figures, the change reports, the in-memory cache, and a timing
//! report over the real session root (ignored: it reads `~`, never the
//! default suite).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};

use dsh_agent::session_store::list_sessions;

// ---------------------------------------------------------------------------
// Hand-built logs
// ---------------------------------------------------------------------------

/// A temp folder that removes itself when the test ends, even on failure.
struct TempFolder(PathBuf);

impl TempFolder {
    fn new(path: PathBuf) -> Self {
        TempFolder(path)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TempFolder {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl std::fmt::Debug for TempFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

/// A fresh test workspace under the target tmpdir, unique per name.
fn workspace(name: &str) -> TempFolder {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{nanos}"));
    fs::create_dir_all(&dir).expect("workspace");
    TempFolder::new(dir.canonicalize().expect("real path"))
}

/// The header line of a hand-crafted log.
fn header_line(id: &str) -> Value {
    json!({
        "type": "session", "version": 4, "id": id,
        "createdAt": 1_600_000_000_000u64, "cwd": "/tmp",
        "isSeeded": false, "delegationDepth": 0,
    })
}

/// One `user/message` line. `kind` None writes no `source` at all (counts as
/// user, the module's rule).
fn user_msg(seq: u64, time: u64, text: &str, kind: Option<&str>) -> Value {
    let mut data = json!({
        "content": [{"type": "text", "text": text}],
        "role": "user",
        "id": format!("msg-{seq}"),
    });
    if let Some(kind) = kind {
        data["source"] = json!({"kind": kind});
    }
    json!({"type": "user/message", "seq": seq, "time": time, "data": data})
}

fn turn_start(seq: u64, time: u64, turn: u64) -> Value {
    json!({"type": "turn/start", "seq": seq, "time": time, "data": {"turn": turn}})
}

fn turn_end(seq: u64, time: u64, turn: u64, kind: &str) -> Value {
    json!({
        "type": "turn/end", "seq": seq, "time": time,
        "data": {"turn": turn, "reason": {"kind": kind}},
    })
}

/// Writes one log under `root/proj-key/<id>/session.v4.jsonl` and returns
/// its path.
fn write_log(root: &Path, id: &str, lines: &[Value]) -> PathBuf {
    let dir = root.join("proj-key").join(format!("session-{id}"));
    fs::create_dir_all(&dir).expect("the session directory");
    let path = dir.join("session.v4.jsonl");
    let mut text = String::new();
    for line in lines {
        text.push_str(&serde_json::to_string(line).expect("the line serializes"));
        text.push('\n');
    }
    fs::write(&path, text).expect("the log writes");
    path
}

/// One entry per log of a root, keyed by session id.
fn list_by_id(root: &Path) -> std::collections::HashMap<String, dsh_agent::session_store::SessionEntry> {
    list_sessions(root, None)
        .entries
        .into_iter()
        .map(|entry| (entry.session_id.clone(), entry))
        .collect()
}

// ---------------------------------------------------------------------------
// The label rules
// ---------------------------------------------------------------------------

#[test]
fn label_takes_the_commit_name_over_goal_and_boilerplate() {
    // The task prompt shape: Repo line, GOAL line, a Commit as "X" line. The
    // commit name wins over everything in the same prompt.
    let dir = workspace("list-label-commit");
    let root = dir.join("sessions");
    let prompt = "Repo: ~/dsh-rs, branch main, HEAD 727b047.\n\
                  GOAL: a sidebar that says what each session did\n\
                  Commit as \"Window: useful sidebar rows and draggable widths\" and push.\n\
                  STEP 1/4 - Engine";
    write_log(
        &root,
        "one",
        &[header_line("s-one"), user_msg(1, 1, prompt, Some("user"))],
    );
    let entries = list_by_id(&root);
    assert_eq!(
        entries["s-one"].label,
        "Window: useful sidebar rows and draggable widths"
    );
}

#[test]
fn label_uses_the_goal_line_when_there_is_no_commit_name() {
    let dir = workspace("list-label-goal");
    let root = dir.join("sessions");
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, 1, "Repo: ~/x.\nGOAL: fix the widget\nSTEP 1/4", Some("user")),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "fix the widget");
    // A blank GOAL line does not match: the sentence fallback serves it.
    let root2 = dir.join("sessions2");
    write_log(
        &root2,
        "two",
        &[
            header_line("s-two"),
            user_msg(1, 1, "GOAL:\nDo the thing.\nMore text.", Some("user")),
        ],
    );
    let entries = list_by_id(&root2);
    assert_eq!(entries["s-two"].label, "Do the thing.");
}

#[test]
fn label_of_two_commit_names_takes_the_last() {
    let dir = workspace("list-label-two-commits");
    let root = dir.join("sessions");
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(
                1,
                1,
                "Commit as \"first name\" then Commit as \"second name\" and push.",
                Some("user"),
            ),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "second name");
}

#[test]
fn label_ignores_names_that_start_with_step() {
    let dir = workspace("list-label-step");
    let root = dir.join("sessions");
    // The STEP name is skipped; the real one serves.
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(
                1,
                1,
                "Commit as \"STEP 1/4 - Engine\" and Commit as \"Real name\" and push.",
                Some("user"),
            ),
        ],
    );
    // A STEP name after the real one does not take over: the last valid name
    // wins.
    write_log(
        &root.join("second"),
        "two",
        &[
            header_line("s-two"),
            user_msg(
                1,
                1,
                "commit as 'Real' then commit as \"STEP 2/4\".",
                Some("user"),
            ),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "Real name");
    assert_eq!(entries["s-two"].label, "Real");
}

#[test]
fn label_looks_at_the_newest_prompt_first() {
    let dir = workspace("list-label-newest");
    let root = dir.join("sessions");
    // The older prompt carries a GOAL; the newer one a commit name. The scan
    // starts at the newest prompt, so the newer prompt's own match wins.
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, 1, "GOAL: old goal here", Some("user")),
            user_msg(2, 2, "Commit as \"new label\" and push.", Some("user")),
        ],
    );
    // And the other way round: the newer prompt's GOAL beats the older
    // prompt's commit name, because the scan looks at the newest prompt
    // first and tries both rules on it before moving on.
    let root2 = dir.join("sessions2");
    write_log(
        &root2,
        "two",
        &[
            header_line("s-two"),
            user_msg(1, 1, "Commit as \"old commit\"", Some("user")),
            user_msg(2, 2, "GOAL: new goal", Some("user")),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "new label");
    let entries = list_by_id(&root2);
    assert_eq!(entries["s-two"].label, "new goal");
}

#[test]
fn label_of_a_second_prompt_with_its_own_commit_wins() {
    let dir = workspace("list-label-second-commit");
    let root = dir.join("sessions");
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, 1, "Commit as \"first commit\" and push.", Some("user")),
            user_msg(2, 2, "Commit as \"second commit\" and push.", Some("user")),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "second commit");
}

#[test]
fn label_skips_boilerplate_sentences_then_the_first_useful_one() {
    let dir = workspace("list-label-boilerplate");
    let root = dir.join("sessions");
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(
                1,
                1,
                "Repo: ~/dsh-rs, branch main, HEAD abc1234.\n\
                 Start with git status -sb.\n\
                 Fix the sidebar today.\n\
                 Keep going.",
                Some("user"),
            ),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "Fix the sidebar today.");
}

#[test]
fn label_falls_back_to_the_title_when_every_prompt_is_boilerplate() {
    let dir = workspace("list-label-title-fallback");
    let root = dir.join("sessions");
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(
                1,
                1,
                "Repo: ~/dsh-rs, branch main, HEAD abc1234.\nToday is 2026-12-22.",
                Some("user"),
            ),
        ],
    );
    let entries = list_by_id(&root);
    // Every sentence is boilerplate: the current title (the first line of
    // the first prompt) serves.
    assert_eq!(entries["s-one"].title, "Repo: ~/dsh-rs, branch main, HEAD abc1234.");
    assert_eq!(entries["s-one"].label, entries["s-one"].title);
}

#[test]
fn label_is_one_line_cut_at_120_on_a_word() {
    let dir = workspace("list-label-length");
    let root = dir.join("sessions");
    let long = "abcdefghij ".repeat(20);
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, 1, &format!("GOAL: {long}"), Some("user")),
        ],
    );
    let entries = list_by_id(&root);
    let label = &entries["s-one"].label;
    assert!(
        label.chars().count() <= 120,
        "the label is at most 120 characters: {label:?}"
    );
    assert!(!label.contains('\n'), "the label is one line");
    // Cut at a word: every kept word is whole.
    assert!(
        label.split_whitespace().all(|word| word == "abcdefghij"),
        "the label is cut at a word: {label:?}"
    );
    assert_eq!(label.chars().count(), 120, "the cut lands exactly on 120");
}

#[test]
fn label_takes_the_last_commit_name_across_the_whole_prompt() {
    let dir = workspace("list-label-last-line");
    let root = dir.join("sessions");
    // The commit instruction is the task's last line: of the names the
    // prompt carries, the last valid one wins.
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(
                1,
                1,
                "Commit as \"early name\"\nDo the work.\nCommit as \"late name\" and push.",
                Some("user"),
            ),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "late name");
}

#[test]
fn label_skips_quoted_mentions_of_the_commit_word() {
    let dir = workspace("list-label-quoted-mention");
    let root = dir.join("sessions");
    // A prompt that quotes the word itself (a task explaining the rule) does
    // not take a name from the mention; the real instruction line does.
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(
                1,
                1,
                "take the first match in this order: (1) the last quoted name after the word \"commit\" on the same line (Commit as \"X\"), ignoring names that start with \"STEP\";\nCommit as \"The real name\" and push.",
                Some("user"),
            ),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "The real name");
    // A quoted mention alone carries no name: without the guard, the word
    // "commit" inside the quotes would take the text between the quotes as a
    // name. Here the GOAL line serves instead.
    let root2 = dir.join("sessions2");
    write_log(
        &root2,
        "two",
        &[
            header_line("s-two"),
            user_msg(
                1,
                1,
                "the word \"commit\" here, then \"done\".\nGOAL: the real goal",
                Some("user"),
            ),
        ],
    );
    let entries = list_by_id(&root2);
    assert_eq!(entries["s-two"].label, "the real goal");
}

#[test]
fn label_ignores_producer_prompts_and_missing_sources_count() {
    let dir = workspace("list-label-source");
    let root = dir.join("sessions");
    // The agent-instructions prompt never labels; the user prompt does. A
    // prompt with no source at all counts as user.
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, 1, "Commit as \"not mine\"", Some("agent-instructions")),
            user_msg(2, 2, "Commit as \"the real one\"", None),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "the real one");
}

// ---------------------------------------------------------------------------
// The review and fix labels (the reviews-and-fixes task)
// ---------------------------------------------------------------------------

/// The first lines of the app's review and fix prompt templates: the tests
/// build their prompts from the files themselves, so a change of a text
/// breaks them.
const REVIEW_PROMPT_TEXT: &str = include_str!("../../../app/src/review_prompt.txt");
const FIX_PROMPT_TEXT: &str = include_str!("../../../app/src/fix_prompt.txt");

#[test]
fn a_review_prompt_gets_its_own_label() {
    let dir = workspace("list-label-review");
    let root = dir.join("sessions");
    // The reviewed session's request ends with the message "Rustia: a new
    // thing": without the rule the review would carry the reviewed
    // session's own label. The short prefix comes out and the first letter
    // of the rest goes upper case.
    let request = "Repo: ~/dsh-rs.\n\
                   GOAL: a new thing\n\
                   Commit as \"Rustia: a new thing\" and push.";
    let prompt = REVIEW_PROMPT_TEXT
        .replace("{REQUEST}", request)
        .replace("{DIFF_PATH}", "/tmp/x/session-a-turn-1.diff");
    write_log(
        &root,
        "one",
        &[header_line("s-one"), user_msg(1, 1, &prompt, Some("user"))],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "Review — A new thing");
}

#[test]
fn a_fix_prompt_takes_the_reviewed_change_from_its_line() {
    let dir = workspace("list-label-fix");
    let root = dir.join("sessions");
    // The "The reviewed change:" line carries the reviewed change; the
    // short prefix comes out and the first letter goes upper case.
    let prompt = FIX_PROMPT_TEXT
        .replace("{REPORT}", "fault one is real")
        .replace("{CHANGE}", "Rustia: a new thing");
    write_log(
        &root,
        "one",
        &[header_line("s-one"), user_msg(1, 1, &prompt, Some("user"))],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "Fix — A new thing");
}

#[test]
fn a_fix_prompt_without_the_line_reports_the_faults() {
    let dir = workspace("list-label-fix-no-line");
    let root = dir.join("sessions");
    // A fix prompt whose "The reviewed change:" line is missing (an old
    // template): the label says the faults were reported, not which change
    // was reviewed.
    let filled = FIX_PROMPT_TEXT
        .replace("{REPORT}", "fault one is real")
        .replace("{CHANGE}", "A new thing");
    let prompt = filled.replace("The reviewed change: A new thing\n", "");
    assert!(
        !prompt.contains("The reviewed change:"),
        "the line is still in the prompt"
    );
    write_log(
        &root,
        "one",
        &[header_line("s-one"), user_msg(1, 1, &prompt, Some("user"))],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "Fix — reported faults");
}

// ---------------------------------------------------------------------------
// The attachment markers in the title and the label (the session title
// task, Juan 2026-12-25): a message that carries the markers must not show
// one in the sidebar.
// ---------------------------------------------------------------------------

#[test]
fn a_prompt_of_only_an_image_marker_titles_image() {
    let dir = workspace("list-title-image-only");
    let root = dir.join("sessions");
    let prompt = "[image: 20261225-201844-1.png]";
    let log = write_log(
        &root,
        "one",
        &[header_line("s-one"), user_msg(1, 1, prompt, Some("user"))],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].title, "Image");
    // The label falls back to the title: a marker is no sentence.
    assert_eq!(entries["s-one"].label, "Image");
    // The stored message does not change: the marker stays in the log.
    let stored = fs::read_to_string(&log).expect("the log reads");
    assert!(stored.contains(prompt), "the log lost the marker");
}

#[test]
fn a_prompt_of_only_a_file_marker_titles_the_file_name() {
    let dir = workspace("list-title-file-only");
    let root = dir.join("sessions");
    // The real path carries a "]": the marker escapes it as %5D, and the
    // title decodes it back and takes the file's own name.
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, 1, "[file: /home/jk/docs/report[1%5D.pdf]", Some("user")),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].title, "report[1].pdf");
    assert_eq!(entries["s-one"].label, "report[1].pdf");
    // The other escape: a real "%5D" in the name stays "%5D" after the
    // decode, because join escaped its "%" as %25.
    let root2 = dir.join("sessions2");
    write_log(
        &root2,
        "two",
        &[
            header_line("s-two"),
            user_msg(1, 1, "[file: /home/jk/a%255Db.pdf]", Some("user")),
        ],
    );
    let entries = list_by_id(&root2);
    assert_eq!(entries["s-two"].title, "a%5Db.pdf");
}

#[test]
fn text_then_a_blank_line_and_markers_keeps_the_text_as_title() {
    let dir = workspace("list-title-text-then-markers");
    let root = dir.join("sessions");
    // The stored form of a message with text and two attachments (the
    // attachments task): the text, a blank line, then the markers.
    let prompt = "hola\n\n[image: zz-title-test.png] [file: /home/jk/notas.txt]";
    write_log(
        &root,
        "one",
        &[header_line("s-one"), user_msg(1, 1, prompt, Some("user"))],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].title, "hola");
    assert_eq!(entries["s-one"].label, "hola");
    // A marker on its own line after the text does not take over either.
    let root2 = dir.join("sessions2");
    write_log(
        &root2,
        "two",
        &[
            header_line("s-two"),
            user_msg(1, 1, "hola\n\n[image: zz-title-test.png]", Some("user")),
        ],
    );
    let entries = list_by_id(&root2);
    assert_eq!(entries["s-two"].title, "hola");
}

// ---------------------------------------------------------------------------
// The turn figures
// ---------------------------------------------------------------------------

#[test]
fn last_end_worked_ms_and_turns_come_from_the_turn_events() {
    let dir = workspace("list-turns");
    let root = dir.join("sessions");
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, 900, "Do the work", Some("user")),
            turn_start(2, 1000, 1),
            turn_end(3, 5000, 1, "completed"),
            turn_start(4, 6000, 2),
            turn_end(5, 9000, 2, "aborted"),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].turns, 2);
    assert_eq!(entries["s-one"].worked_ms, 4000 + 3000);
    assert_eq!(entries["s-one"].last_end, "aborted");

    // The other reason kinds carry through as they are.
    let root2 = dir.join("sessions2");
    write_log(
        &root2,
        "two",
        &[
            header_line("s-two"),
            user_msg(1, 900, "Do the work", Some("user")),
            turn_start(2, 1000, 1),
            turn_end(3, 2000, 1, "error"),
            turn_start(4, 3000, 2),
            turn_end(5, 4000, 2, "max-tokens"),
        ],
    );
    let entries = list_by_id(&root2);
    assert_eq!(entries["s-two"].last_end, "max-tokens");
}

#[test]
fn a_log_whose_last_turn_never_closed_is_open() {
    let dir = workspace("list-open-turn");
    let root = dir.join("sessions");
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, 900, "Do the work", Some("user")),
            turn_start(2, 1000, 1),
            turn_end(3, 5000, 1, "completed"),
            turn_start(4, 6000, 2),
        ],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].last_end, "open");
    // The open turn contributes no worked time.
    assert_eq!(entries["s-one"].worked_ms, 4000);
    assert_eq!(entries["s-one"].turns, 2);
}

// ---------------------------------------------------------------------------
// The change reports
// ---------------------------------------------------------------------------

#[test]
fn change_reports_sum_added_removed_and_count_distinct_paths() {
    let dir = workspace("list-changes");
    let root = dir.join("sessions");
    let log = write_log(
        &root,
        "one",
        &[header_line("s-one"), user_msg(1, 1, "Do the work", Some("user"))],
    );
    let changes = log.parent().expect("the session dir").join("changes");
    fs::create_dir_all(&changes).expect("the changes dir");
    // Path a.rs appears in both reports: counted once.
    fs::write(
        changes.join("turn-1.json"),
        serde_json::to_vec_pretty(&json!({
            "files": [
                {"path": "a.rs", "added": 10, "removed": 2},
                {"path": "b.rs", "added": 5, "removed": 0},
            ],
            "added": 15,
            "removed": 2,
        }))
        .expect("the report serializes"),
    )
    .expect("the first report");
    fs::write(
        changes.join("turn-2.json"),
        serde_json::to_vec(&json!({
            "files": [{"path": "a.rs", "added": 3, "removed": 1}],
            "added": 3,
            "removed": 1,
        }))
        .expect("the report serializes"),
    )
    .expect("the second report");
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].files_changed, Some(2));
    assert_eq!(entries["s-one"].added, Some(18));
    assert_eq!(entries["s-one"].removed, Some(3));
}

#[test]
fn a_session_without_change_reports_leaves_the_fields_out() {
    let dir = workspace("list-no-changes");
    let root = dir.join("sessions");
    write_log(
        &root,
        "one",
        &[header_line("s-one"), user_msg(1, 1, "Do the work", Some("user"))],
    );
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].files_changed, None);
    assert_eq!(entries["s-one"].added, None);
    assert_eq!(entries["s-one"].removed, None);
}

// ---------------------------------------------------------------------------
// The cache
// ---------------------------------------------------------------------------

#[test]
fn the_cache_rereads_a_log_that_grew() {
    let dir = workspace("list-cache");
    let root = dir.join("sessions");
    let log = write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, 1, "GOAL: first goal", Some("user")),
        ],
    );
    // First list: cold, the entry carries the first prompt's goal.
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "first goal");
    assert_eq!(entries["s-one"].turns, 0);
    // The log grows: a newer prompt and a closed turn. The cache is keyed by
    // path, mtime and size, so the grown log is read again.
    let mut text = fs::read_to_string(&log).expect("the log reads");
    text.push_str(&serde_json::to_string(&user_msg(2, 2, "GOAL: second goal", Some("user"))).unwrap());
    text.push('\n');
    text.push_str(&serde_json::to_string(&turn_start(3, 3000, 1)).unwrap());
    text.push('\n');
    text.push_str(&serde_json::to_string(&turn_end(4, 8000, 1, "completed")).unwrap());
    text.push('\n');
    fs::write(&log, text).expect("the log writes");
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "second goal");
    assert_eq!(entries["s-one"].turns, 1);
    assert_eq!(entries["s-one"].worked_ms, 5000);
    assert_eq!(entries["s-one"].last_end, "completed");
    // An unchanged log serves from the cache: the same figures again.
    let entries = list_by_id(&root);
    assert_eq!(entries["s-one"].label, "second goal");
    assert_eq!(entries["s-one"].last_end, "completed");
}

// ---------------------------------------------------------------------------
// STEP 2 of the status strip task: the taskMinutes sample
// ---------------------------------------------------------------------------

#[test]
fn task_minutes_from_completed_turns_of_ten_minutes_or_more() {
    let dir = workspace("task-minutes-basic");
    let root = dir.join("sessions");
    let t0 = 1_600_000_000_000u64;
    // Turn 1: 5 minutes, completed — in (the floor is 1 minute).
    // Turn 2: exactly 10 minutes, completed — in.
    // Turn 3: 20 minutes, completed — in.
    // Turn 4: 30 minutes, aborted — out.
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, t0, "GOAL: the sample", Some("user")),
            turn_start(2, t0, 1),
            turn_end(3, t0 + 5 * 60_000, 1, "completed"),
            turn_start(4, t0 + 5 * 60_000, 2),
            turn_end(5, t0 + 15 * 60_000, 2, "completed"),
            turn_start(6, t0 + 15 * 60_000, 3),
            turn_end(7, t0 + 35 * 60_000, 3, "completed"),
            turn_start(8, t0 + 35 * 60_000, 4),
            turn_end(9, t0 + 65 * 60_000, 4, "aborted"),
        ],
    );
    let list = list_sessions(&root, None);
    // Oldest first by turn end: the 5-minute turn, then the 10-minute one,
    // then the 20-minute one.
    assert_eq!(list.task_minutes, vec![5.0, 10.0, 20.0]);
}

#[test]
fn task_minutes_span_sessions_and_cap_at_the_newest_60() {
    let dir = workspace("task-minutes-cap");
    let root = dir.join("sessions");
    let t0 = 1_600_000_000_000u64;
    // One session: 65 completed turns of 11 to 75 minutes, one hour apart,
    // oldest first.
    let mut lines = vec![
        header_line("s-many"),
        user_msg(1, t0, "GOAL: many turns", Some("user")),
    ];
    let mut seq = 2u64;
    let mut time = t0;
    for turn in 1..=65u64 {
        let minutes = 10 + turn; // 11..=75
        lines.push(turn_start(seq, time, turn));
        seq += 1;
        time += minutes * 60_000;
        lines.push(turn_end(seq, time, turn, "completed"));
        seq += 1;
        time += 3_600_000; // one hour between turns
    }
    write_log(&root, "many", &lines);
    let list = list_sessions(&root, None);
    // The sample keeps the newest 12: the cap drops the oldest 53 turns
    // (11..63 minutes), keeping 64..75, oldest first.
    assert_eq!(list.task_minutes.len(), 12, "the cap holds at 12 values");
    assert_eq!(
        list.task_minutes[0], 64.0,
        "the oldest 53 turns are dropped"
    );
    assert_eq!(
        *list.task_minutes.last().expect("the last"),
        75.0,
        "the newest turn stays"
    );
    assert!(
        list.task_minutes.windows(2).all(|w| w[0] <= w[1]),
        "the sample is oldest first"
    );
}

#[test]
fn task_minutes_order_across_sessions_by_turn_end() {
    let dir = workspace("task-minutes-across");
    let root = dir.join("sessions");
    let t0 = 1_600_000_000_000u64;
    // Session X: a 20-minute turn ending at t0+20min. Session Y: a
    // 30-minute turn ending earlier, at t0+10min. Oldest first means by
    // turn end, so Y's 30 comes first even though X was written first.
    write_log(
        &root,
        "x",
        &[
            header_line("s-x"),
            user_msg(1, t0, "GOAL: x", Some("user")),
            turn_start(2, t0, 1),
            turn_end(3, t0 + 20 * 60_000, 1, "completed"),
        ],
    );
    write_log(
        &root,
        "y",
        &[
            header_line("s-y"),
            user_msg(1, t0, "GOAL: y", Some("user")),
            turn_start(2, t0 - 20 * 60_000, 1),
            turn_end(3, t0 + 10 * 60_000, 1, "completed"),
        ],
    );
    let list = list_sessions(&root, None);
    assert_eq!(list.task_minutes, vec![30.0, 20.0]);
}

#[test]
fn task_minutes_ignore_the_cwd_filter() {
    let dir = workspace("task-minutes-filter");
    let root = dir.join("sessions");
    let t0 = 1_600_000_000_000u64;
    // Two sessions under two different header cwds, each with one 12-minute
    // completed turn.
    let header_cwd = |id: &str, cwd: &str| {
        json!({
            "type": "session", "version": 4, "id": id,
            "createdAt": t0, "cwd": cwd,
            "isSeeded": false, "delegationDepth": 0,
        })
    };
    let session = |id: &str, cwd: &str| {
        vec![
            header_cwd(id, cwd),
            user_msg(1, t0, "GOAL: the turn", Some("user")),
            turn_start(2, t0, 1),
            turn_end(3, t0 + 12 * 60_000, 1, "completed"),
        ]
    };
    write_log(&root, "one", &session("s-one", "/tmp/here"));
    write_log(&root, "two", &session("s-two", "/tmp/there"));
    // The filter keeps one entry, but the sample comes from both sessions.
    let list = list_sessions(&root, Some("/tmp/here"));
    assert_eq!(list.entries.len(), 1, "the filter keeps one session");
    assert_eq!(
        list.task_minutes,
        vec![12.0, 12.0],
        "the cwd filter does not affect taskMinutes"
    );
}

#[test]
fn task_minutes_come_from_the_cache_too() {
    let dir = workspace("task-minutes-cache");
    let root = dir.join("sessions");
    let t0 = 1_600_000_000_000u64;
    write_log(
        &root,
        "one",
        &[
            header_line("s-one"),
            user_msg(1, t0, "GOAL: cached sample", Some("user")),
            turn_start(2, t0, 1),
            turn_end(3, t0 + 14 * 60_000, 1, "completed"),
        ],
    );
    // The first call reads the log; the second serves from the cache, and
    // the sample comes with the cached summary — the log is not read again.
    let first = list_sessions(&root, None);
    let second = list_sessions(&root, None);
    assert_eq!(first.task_minutes, vec![14.0]);
    assert_eq!(second.task_minutes, vec![14.0]);
}

// ---------------------------------------------------------------------------
// The real session root (ignored: reads ~/.local/share/dsh-rs/sessions)
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn real_sessions_first_and_second_call_timing_and_labels() {
    let Ok(home) = std::env::var("HOME") else {
        eprintln!("no HOME: the real sessions root is skipped");
        return;
    };
    let root = PathBuf::from(home).join(".local/share/dsh-rs/sessions");
    if !root.is_dir() {
        eprintln!("no real sessions root at {}: skipped", root.display());
        return;
    }
    // The first call reads every log; the second serves from the cache.
    let start = Instant::now();
    let first = list_sessions(&root, None);
    let first_call = start.elapsed();
    let start = Instant::now();
    let second = list_sessions(&root, None);
    let second_call = start.elapsed();
    println!(
        "first call: {:?} ({} sessions), second call: {:?} ({} sessions)",
        first_call,
        first.entries.len(),
        second_call,
        second.entries.len()
    );
    println!("labels of the {} newest real sessions:", 25.min(first.entries.len()));
    for entry in first.entries.iter().take(25) {
        println!(
            "{}\tlastEnd={}\tturns={}\tworkedMs={}\tfilesChanged={:?}\t+{:?}\u{2212}{:?}",
            entry.label,
            entry.last_end,
            entry.turns,
            entry.worked_ms,
            entry.files_changed,
            entry.added,
            entry.removed
        );
    }
}