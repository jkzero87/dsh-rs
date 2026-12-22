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

/// A fresh test workspace under the target tmpdir, unique per name.
fn workspace(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("workspace");
    dir.canonicalize().expect("real path")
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
        first.len(),
        second_call,
        second.len()
    );
    println!("labels of the {} newest real sessions:", 25.min(first.len()));
    for entry in first.iter().take(25) {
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