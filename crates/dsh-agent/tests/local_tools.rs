//! The real `read` and `bash` tools. The tests marked `ignore` need the
//! systemd user manager and bwrap: run them with `-- --ignored`.

use dsh_agent::agent_loop::{ApprovalOutcome, DecidedBy, Model, ToolOutcome, Tools, run_logged};
use dsh_agent::approval::{Approver, AskOutcome, EscalationAsk};
use dsh_agent::conversation::Conversation;
use dsh_agent::local_tools::LocalTools;
use dsh_agent::session_log::{SessionWriter, WriterOptions};
use dsh_agent::{Message, RequestHead, ToolCall};
use dsh_llm::{Block, Turn};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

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

/// A fresh directory under target/, unique per test.
fn workspace(name: &str) -> TempFolder {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{nanos}"));
    fs::create_dir_all(&dir).expect("workspace");
    TempFolder::new(dir.canonicalize().expect("real path"))
}

fn call(tools: &mut LocalTools, name: &str, arguments: Value) -> String {
    let outcome = tools.call(&ToolCall {
        id: "call".to_string(),
        name: name.to_string(),
        arguments: arguments.to_string(),
    });
    outcome.content
}

fn bash(tools: &mut LocalTools, command: &str) -> String {
    call(tools, "bash", json!({ "description": "test", "command": command }))
}

fn grep(tools: &mut LocalTools, arguments: Value) -> String {
    call(tools, "grep", arguments)
}

fn glob(tools: &mut LocalTools, arguments: Value) -> String {
    call(tools, "glob", arguments)
}

/// The saved complete-result path from a capped grep footer, and the cleanup
/// that removes the saved file and its private directory afterwards.
fn spilled_path(result: &str) -> PathBuf {
    let after = result
        .split_once("(Full grep result stored at: ")
        .unwrap_or_else(|| panic!("no spill footer: {result}"))
        .1;
    let path = after
        .split_once(". Use read with offset/limit")
        .expect("retrieval hint")
        .0;
    PathBuf::from(path)
}

fn remove_spill(saved: &Path) {
    fs::remove_file(saved).expect("remove the saved result");
    let _ = fs::remove_dir(saved.parent().expect("the spill directory"));
}

#[test]
fn read_resolves_paths_and_shows_the_real_one() {
    let dir = workspace("read-paths");
    fs::create_dir(dir.join("sub")).expect("sub");
    fs::write(dir.join("a.txt"), "one\ntwo\n").expect("write");
    std::os::unix::fs::symlink(dir.join("a.txt"), dir.join("link.txt")).expect("link");
    let expected = format!(
        "<path>{}/a.txt</path>\n<type>file</type>\n<content>\n1: one\n2: two\n\n(End of file - total 2 lines)\n</content>",
        dir.display()
    );
    let mut tools = LocalTools::new(dir.clone());
    for path in ["a.txt", "link.txt", "sub/../a.txt", &format!("{}/a.txt", dir.display())] {
        assert_eq!(call(&mut tools, "read", json!({ "file_path": path })), expected, "{path}");
    }
    let window = call(&mut tools, "read", json!({ "file_path": "a.txt", "offset": 2, "limit": 1 }));
    assert!(window.contains("\n2: two\n\n(End of file - total 2 lines)"), "{window}");
}

#[test]
fn read_failures_are_text_for_the_model() {
    let dir = workspace("read-failures");
    fs::write(dir.join("binary"), b"a\0b").expect("write");
    fs::write(dir.join("latin1"), b"caf\xe9").expect("write");
    fs::write(dir.join("late-nul"), [vec![b'a'; 8192], vec![0]].concat()).expect("write");
    fs::write(dir.join("bom"), "\u{feff}hi\n").expect("write");
    let at = |name: &str| format!("{}/{name}", dir.display());
    let mut tools = LocalTools::new(dir.clone());
    let mut read = |arguments: Value| call(&mut tools, "read", arguments);
    let failure = |name: &str, why: &str| format!("Error: cannot read \"{}\": {why}", at(name));

    assert_eq!(read(json!({ "file_path": "no" })), failure("no", "not found"));
    assert_eq!(read(json!({ "file_path": "bom/x" })), failure("bom/x", "not found"));
    assert_eq!(read(json!({ "file_path": dir.to_path_buf() })), format!("Error: cannot read \"{}\": not a regular file", dir.display()));
    assert_eq!(read(json!({ "file_path": "binary" })), failure("binary", "binary file"));
    assert_eq!(read(json!({ "file_path": "latin1" })), failure("latin1", "invalid UTF-8 text"));
    assert!(read(json!({ "file_path": "late-nul" })).contains("total 1 lines"), "only the first 8192 bytes are checked for NUL");
    assert!(read(json!({ "file_path": "bom" })).contains("\n1: hi\n"), "the byte order mark is dropped");
    assert_eq!(
        read(json!({ "file_path": "bom", "offset": 9 })),
        format!("Error: offset 9 is out of range for \"{}\" (1 lines)", at("bom"))
    );
    assert_eq!(read(json!({ "file_path": " " })), "Error: invalid arguments: file_path must be a non-empty string");
    assert_eq!(read(json!({})), "Error: invalid arguments: missing required property \"file_path\"");
    for bad in [json!(0), json!(-1), json!(1.5)] {
        assert_eq!(
            read(json!({ "file_path": "bom", "offset": bad })),
            "Error: invalid arguments: offset must be a positive integer"
        );
    }
}

#[test]
fn bad_calls_never_run_anything() {
    let dir = workspace("bad-calls");
    let mut tools = LocalTools::new(dir.to_path_buf());
    assert_eq!(
        call(&mut tools, "bash", json!({ "description": "x", "command": " " })),
        "Error: invalid arguments: invalid command: expected a non-empty string"
    );
    assert_eq!(
        call(&mut tools, "bash", json!({ "description": "", "command": "ls" })),
        "Error: invalid arguments: invalid description: expected a non-empty string"
    );
    assert_eq!(
        call(&mut tools, "bash", json!({ "description": "x", "command": "ls", "timeoutMs": 0 })),
        "Error: invalid arguments: invalid timeoutMs: expected a positive number, got 0"
    );
    // run_in_background stays unavailable in dsh-rs.
    assert_eq!(
        call(
            &mut tools,
            "bash",
            json!({ "description": "x", "command": "ls", "run_in_background": true })
        ),
        "Error: invalid arguments: run_in_background is not available in dsh-rs yet"
    );
    // sandbox_permissions now rides the escalation gate (piece 8 step 12):
    // without the paired justification the call is an error, nothing runs.
    assert_eq!(
        call(
            &mut tools,
            "bash",
            json!({ "description": "x", "command": "ls", "sandbox_permissions": "danger-full-access" })
        ),
        "Error: invalid escalation: sandbox_permissions requires a justification"
    );
    // read_image is a real tool now: a missing file is its own error, and
    // the error comes before the images folder is ever touched.
    assert_eq!(
        call(&mut tools, "read_image", json!({ "file_path": "x" })),
        format!("Error: cannot read \"{}\": not found", dir.join("x").display())
    );
    let broken = ToolCall { id: "c".to_string(), name: "bash".to_string(), arguments: "{\"command\":".to_string() };
    assert!(tools.call(&broken).content.starts_with("Error: invalid arguments: "));
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_bash_runs_in_the_workspace() {
    let dir = workspace("live-bash");
    fs::create_dir(dir.join("sub")).expect("sub");
    let mut tools = LocalTools::new(dir.clone());
    assert_eq!(bash(&mut tools, "pwd"), format!("{}\n", dir.display()));
    assert_eq!(bash(&mut tools, "echo out; echo err >&2; exit 3"), "out\n[stderr]\nerr\n[exit code: 3]");
    assert_eq!(bash(&mut tools, "true"), "(no output)");
    let inside = call(&mut tools, "bash", json!({ "description": "x", "command": "pwd", "workdir": "sub" }));
    assert_eq!(inside, format!("{}/sub\n", dir.display()));
    assert_eq!(bash(&mut tools, "echo hi > made.txt"), "(no output)");
    assert_eq!(fs::read_to_string(dir.join("made.txt")).expect("made"), "hi\n");
    let outside = bash(&mut tools, "echo x > /etc/dsh-rs-probe");
    assert!(outside.contains("Read-only file system") && outside.ends_with("[exit code: 1]"), "{outside}");
}

/// The 2026-12-27 bug: a workdir that starts with "~/" now runs in the
/// matching folder under home. The fake home sits inside the workspace, as
/// the tilde test does, so the HOME of the test process is never touched.
#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_bash_workdir_tilde_runs_under_home() {
    let dir = workspace("live-workdir-tilde");
    let home = dir.join("home");
    fs::create_dir_all(home.join("sub")).expect("home dirs");
    let home_str = home.to_string_lossy().into_owned();
    let mut tools = LocalTools::new(dir.to_path_buf()).with_home_dir(home_str.clone());
    let inside = call(
        &mut tools,
        "bash",
        json!({ "description": "x", "command": "pwd", "workdir": "~/sub" }),
    );
    assert_eq!(inside, format!("{}/sub\n", home_str));
}

/// The 2026-12-27 bug: a workdir that does not exist is named in the error
/// before anything is spawned, so the text never blames systemd-run.
#[test]
fn bash_missing_workdir_is_named_before_spawn() {
    let dir = workspace("missing-workdir");
    let mut tools = LocalTools::new(dir.to_path_buf());
    let result = call(
        &mut tools,
        "bash",
        json!({ "description": "x", "command": "pwd", "workdir": "no-such-folder" }),
    );
    assert_eq!(
        result,
        format!("Error: workdir is not a directory: {}/no-such-folder", dir.display())
    );
    assert!(!result.contains("systemd-run"), "the error must not blame systemd-run: {result}");
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_long_output_keeps_the_tail_and_saves_the_rest() {
    let mut tools = LocalTools::new(workspace("live-long").to_path_buf());
    let result = bash(&mut tools, "seq 1 30000");
    let (tail, note) = result.split_once("\n[output truncated; full output: ").expect("truncation note");
    // The tail keeps seq's last newline; the note starts on its own line.
    assert!(tail.len() >= 63_999 && tail.ends_with("29999\n30000\n"), "tail of {} bytes", tail.len());
    let saved = note.strip_suffix(']').expect("note end");
    let first = call(&mut tools, "read", json!({ "file_path": saved, "limit": 2 }));
    assert!(first.contains("\n1: 1\n2: 2\n"), "the model can read the saved start: {first}");
    assert_eq!(fs::read_to_string(saved).expect("saved").lines().count(), 30_000);
    fs::remove_file(saved).expect("clean up");
}

#[test]
fn grep_finds_and_groups_matches() {
    let dir = workspace("grep-basic");
    fs::write(dir.join("a.txt"), "alpha\nbeta gamma\n").expect("write");
    fs::write(dir.join("b.txt"), "beta\n").expect("write");
    fs::create_dir(dir.join("empty")).expect("empty");
    fs::write(dir.join("space.txt"), "has space\n").expect("write");
    let mut tools = LocalTools::new(dir.clone());

    let found = grep(&mut tools, json!({ "pattern": "beta" }));
    assert!(found.starts_with("Found 2 matches\n\n"), "{found}");
    assert!(found.contains("a.txt\nLine 2: beta gamma"), "{found}");
    assert!(found.contains("b.txt\nLine 1: beta"), "{found}");
    assert!(!found.contains("alpha"), "{found}");

    assert_eq!(
        grep(&mut tools, json!({ "pattern": "gamma" })),
        "Found 1 match\n\na.txt\nLine 2: beta gamma"
    );
    assert_eq!(
        grep(&mut tools, json!({ "pattern": "beta", "include": "b.txt" })),
        "Found 1 match\n\nb.txt\nLine 1: beta"
    );
    assert_eq!(
        grep(&mut tools, json!({ "pattern": "beta", "path": "empty" })),
        "No matches found"
    );
    assert_eq!(
        grep(&mut tools, json!({ "pattern": "nothing-here" })),
        "No matches found"
    );
    // A whitespace pattern is a valid pattern, and an empty include is none.
    assert_eq!(
        grep(&mut tools, json!({ "pattern": " ", "include": "space.txt" })),
        "Found 1 match\n\nspace.txt\nLine 1: has space"
    );
    assert_eq!(
        grep(&mut tools, json!({ "pattern": "gamma", "include": "" })),
        "Found 1 match\n\na.txt\nLine 2: beta gamma"
    );

    assert!(
        grep(&mut tools, json!({ "pattern": "[" }))
            .starts_with("Error: grep pattern rejected by ripgrep: rg: regex parse error"),
        "a bad regex is rejected by ripgrep"
    );
    assert_eq!(
        grep(&mut tools, json!({ "pattern": "" })),
        "Error: invalid arguments: pattern must be a non-empty string"
    );
    assert_eq!(
        grep(&mut tools, json!({})),
        "Error: invalid arguments: missing required property \"pattern\""
    );
    assert_eq!(
        grep(&mut tools, json!({ "pattern": "beta", "path": " " })),
        "Error: invalid arguments: path must be a non-empty string when given"
    );
    assert_eq!(
        grep(&mut tools, json!({ "pattern": "beta", "include": "a.txt,b.txt" })),
        "Error: invalid arguments: include must be one glob, not a comma-separated list (use {a,b} alternation instead)"
    );
    assert_eq!(
        grep(&mut tools, json!({ "pattern": "beta", "include": "!*.txt" })),
        "Error: invalid arguments: include must be a positive glob filter; negated patterns (\"!…\") are not supported"
    );
    assert_eq!(
        grep(&mut tools, json!({ "pattern": "beta", "include": "  " })),
        "Error: invalid arguments: include must be a non-empty glob when given"
    );
}

#[test]
fn grep_caps_matches_and_line_previews() {
    let dir = workspace("grep-caps");
    let lines: Vec<String> = (0..300).map(|n| format!("hit {n}")).collect();
    fs::write(dir.join("many.txt"), format!("{}\n", lines.join("\n"))).expect("write");
    fs::write(dir.join("long.txt"), format!("{}tail\n", "x".repeat(3000))).expect("write");
    let mut tools = LocalTools::new(dir.to_path_buf());

    let capped = grep(&mut tools, json!({ "pattern": "hit" }));
    assert!(
        capped.starts_with("Found 250 of 300 matches\n\nmany.txt\nLine 1: hit 0\n"),
        "{capped}"
    );
    // An over-cap result spills the complete matches and reports the path.
    assert!(
        capped.ends_with(". Use read with offset/limit, or grep this path to search within it.)"),
        "{capped}"
    );
    assert!(capped.contains("(Full grep result stored at: "), "{capped}");
    remove_spill(&spilled_path(&capped));

    let long = grep(&mut tools, json!({ "pattern": "tail" }));
    assert!(long.contains(" (line truncated)"), "long lines are previewed: {long}");
}

#[test]
fn grep_over_the_cap_saves_every_match_to_a_private_file() {
    let dir = workspace("grep-spill");
    let lines: Vec<String> = (0..300).map(|n| format!("hit {n}")).collect();
    fs::write(dir.join("many.txt"), format!("{}\n", lines.join("\n"))).expect("write");
    let mut tools = LocalTools::new(dir.to_path_buf());

    let result = grep(&mut tools, json!({ "pattern": "hit" }));
    assert!(
        result.starts_with("Found 250 of 300 matches\n"),
        "the inline result stays capped: {result}"
    );
    let saved = spilled_path(&result);

    // The saved file sits under the system temp directory and holds every
    // match, not just the inline cap's worth.
    assert!(saved.starts_with(std::env::temp_dir()), "{saved:?} is under the temp dir");
    let content = fs::read_to_string(&saved).expect("the saved file");
    assert!(
        content.starts_with("Found 300 matches\n\nmany.txt\nLine 1: hit 0\n"),
        "{content}"
    );
    // No trailing newline after the last entry, so the entries are checked
    // without one; the exact count below pins that nothing is dropped or
    // duplicated.
    for n in 0..300 {
        assert!(
            content.contains(&format!("Line {}: hit {n}", n + 1)),
            "match {n} is missing from the saved file"
        );
    }
    assert_eq!(
        content.matches("Line ").count(),
        300,
        "every match appears exactly once"
    );

    // The file is private: an exclusive owner-only (0600) write, as dsh's
    // spill store does.
    let mode = fs::metadata(&saved).expect("metadata").mode();
    assert_eq!(mode & 0o777, 0o600, "the saved file is 0600");

    remove_spill(&saved);
}

#[test]
fn glob_lists_files_and_skips_vcs() {
    let dir = workspace("glob-basic");
    fs::create_dir_all(dir.join("sub/deep")).expect("sub");
    fs::create_dir_all(dir.join(".git")).expect("git");
    fs::write(dir.join("top.txt"), "t\n").expect("write");
    fs::write(dir.join("sub/a.rs"), "a\n").expect("write");
    fs::write(dir.join("sub/deep/b.rs"), "b\n").expect("write");
    fs::write(dir.join(".git/config"), "g\n").expect("write");
    fs::write(dir.join("ignored.rs"), "i\n").expect("write");
    fs::write(dir.join(".hidden.rs"), "h\n").expect("write");
    let mut tools = LocalTools::new(dir.to_path_buf());

    let listed = glob(&mut tools, json!({ "pattern": "*.rs" }));
    assert!(listed.contains("sub/a.rs"), "{listed}");
    assert!(listed.contains("sub/deep/b.rs"), "{listed}");
    assert!(listed.contains(".hidden.rs"), "{listed}");
    assert!(listed.contains("ignored.rs"), "no-ignore is on: {listed}");
    assert!(!listed.contains(".git"), "version-control metadata is excluded: {listed}");
    assert!(!listed.contains("top.txt"), "{listed}");
    assert_eq!(listed.lines().count(), 4, "{listed}");

    let rooted = glob(&mut tools, json!({ "pattern": "*.rs", "path": "sub" }));
    assert!(rooted.contains("sub/a.rs") && rooted.contains("sub/deep/b.rs"), "{rooted}");
    assert_eq!(rooted.lines().count(), 2, "{rooted}");

    assert_eq!(glob(&mut tools, json!({ "pattern": "*.nomatch" })), "No files found");
    assert_eq!(
        glob(&mut tools, json!({ "pattern": " " })),
        "Error: invalid arguments: pattern must be a non-empty string"
    );
    assert_eq!(
        glob(&mut tools, json!({})),
        "Error: invalid arguments: missing required property \"pattern\""
    );
    assert_eq!(
        glob(&mut tools, json!({ "pattern": "*.rs", "path": " " })),
        "Error: invalid arguments: path must be a non-empty string when given"
    );
}

#[test]
fn glob_caps_listed_paths() {
    let dir = workspace("glob-cap");
    for n in 0..101 {
        fs::write(dir.join(format!("f{n}.txt")), "x\n").expect("write");
    }
    let mut tools = LocalTools::new(dir.to_path_buf());
    let listed = glob(&mut tools, json!({ "pattern": "*.txt" }));
    assert!(
        listed.contains("(Showing 100 of 101 paths. The complete result could not be saved; narrow pattern or path to see more.)"),
        "{listed}"
    );
    // 100 paths, one empty line, then the footer.
    assert_eq!(listed.lines().count(), 102, "{listed}");
}

#[test]
fn edit_requires_read_and_current_version() {
    let dir = workspace("edit-rules");
    fs::write(dir.join("f.txt"), "one\ntwo\nthree\n").expect("write");
    let at = dir.join("f.txt");
    let shown = at.to_string_lossy().into_owned();
    let mut tools = LocalTools::new(dir.clone());

    // An unread file with an exact, unique match is edited (2026-12-23);
    // the read record stays empty, so the fresh read below is what makes
    // the rest of the session's record current.
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "three", "new_string": "3" })),
        format!("The file {shown} has been updated successfully. It was not read in its current version: read it before you rely on the rest of it.")
    );
    assert_eq!(fs::read_to_string(&at).expect("read"), "one\ntwo\n3\n");

    call(&mut tools, "read", json!({ "file_path": "f.txt" }));
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "two", "new_string": "2" })),
        format!("The file {shown} has been updated successfully.")
    );
    assert_eq!(fs::read_to_string(&at).expect("read"), "one\n2\n3\n");

    // An external change invalidates the recorded version.
    fs::write(&at, "elsewhere\n").expect("rewrite");
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "2", "new_string": "3" })),
        format!("Error: cannot edit \"{shown}\": file changed since it was read — re-read the file, then retry")
    );
    call(&mut tools, "read", json!({ "file_path": "f.txt" }));
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "elsewhere", "new_string": "back" })),
        format!("The file {shown} has been updated successfully.")
    );

    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "nope", "new_string": "x" })),
        format!("Error: old_string was not found in \"{shown}\"")
    );
    fs::write(&at, "cat cat\n").expect("rewrite");
    call(&mut tools, "read", json!({ "file_path": "f.txt" }));
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "cat", "new_string": "dog" })),
        format!("Error: old_string matched 2 times in \"{shown}\"; provide a more specific old_string or set replace_all to true")
    );
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "cat", "new_string": "dog", "replace_all": true })),
        format!("The file {shown} has been updated. All occurrences were successfully replaced.")
    );
    assert_eq!(fs::read_to_string(&at).expect("read"), "dog dog\n");

    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "x", "new_string": "x" })),
        "Error: invalid arguments: old_string and new_string must differ"
    );
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "", "new_string": "x" })),
        "Error: invalid arguments: old_string must be a non-empty string"
    );
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "dog", "new_string": "x", "sandbox_permissions": "require" })),
        // The pairing rule fires before the mode vocabulary: the
        // justification is missing (piece 8 step 12).
        "Error: invalid escalation: sandbox_permissions requires a justification"
    );

    // A CRLF file keeps its line endings through an edit.
    let crlf_dir = workspace("edit-crlf");
    fs::write(crlf_dir.join("c.txt"), "a\r\nb\r\n").expect("write");
    let crlf_shown = crlf_dir.join("c.txt").to_string_lossy().into_owned();
    let mut crlf_tools = LocalTools::new(crlf_dir.clone());
    call(&mut crlf_tools, "read", json!({ "file_path": "c.txt" }));
    assert_eq!(
        call(&mut crlf_tools, "edit", json!({ "file_path": "c.txt", "old_string": "a", "new_string": "A" })),
        format!("The file {crlf_shown} has been updated successfully.")
    );
    assert_eq!(fs::read(crlf_dir.join("c.txt")).expect("read"), b"A\r\nb\r\n");

    // 2026-12-23: an exact, unique match needs no fresh read; every
    // other stale edit keeps the refusal text of its case.
    let stale_dir = workspace("edit-stale");
    let mut stale_tools = LocalTools::new(stale_dir.clone());

    // Not read with two matches: refused, and nothing applied.
    fs::write(stale_dir.join("s.txt"), "cat cat\n").expect("write");
    let s_at = stale_dir.join("s.txt");
    let s_shown = s_at.to_string_lossy().into_owned();
    assert_eq!(
        call(&mut stale_tools, "edit", json!({ "file_path": "s.txt", "old_string": "cat", "new_string": "dog" })),
        format!("Error: cannot modify \"{s_shown}\": file has not been read — read the file, then retry")
    );
    // Not read with replace_all: refused too.
    assert_eq!(
        call(&mut stale_tools, "edit", json!({ "file_path": "s.txt", "old_string": "cat", "new_string": "dog", "replace_all": true })),
        format!("Error: cannot modify \"{s_shown}\": file has not been read — read the file, then retry")
    );
    assert_eq!(fs::read_to_string(&s_at).expect("read"), "cat cat\n");

    // Changed since read with one exact match: applied.
    fs::write(stale_dir.join("c.txt"), "alpha\n").expect("write");
    let c_at = stale_dir.join("c.txt");
    let c_shown = c_at.to_string_lossy().into_owned();
    call(&mut stale_tools, "read", json!({ "file_path": "c.txt" }));
    fs::write(&c_at, "beta\n").expect("rewrite");
    assert_eq!(
        call(&mut stale_tools, "edit", json!({ "file_path": "c.txt", "old_string": "beta", "new_string": "B" })),
        format!("The file {c_shown} has been updated successfully. It was not read in its current version: read it before you rely on the rest of it.")
    );
    assert_eq!(fs::read_to_string(&c_at).expect("read"), "B\n");

    // The stale edit left no read record: write still refuses the file.
    fs::write(stale_dir.join("w.txt"), "keep\n").expect("write");
    let w_at = stale_dir.join("w.txt");
    let w_shown = w_at.to_string_lossy().into_owned();
    assert_eq!(
        call(&mut stale_tools, "edit", json!({ "file_path": "w.txt", "old_string": "keep", "new_string": "KEPT" })),
        format!("The file {w_shown} has been updated successfully. It was not read in its current version: read it before you rely on the rest of it.")
    );
    assert_eq!(
        call(&mut stale_tools, "write", json!({ "file_path": "w.txt", "content": "x\n" })),
        format!("Error: cannot modify \"{w_shown}\": file has not been read — read the file, then retry")
    );
    assert_eq!(fs::read_to_string(&w_at).expect("read"), "KEPT\n");
}

#[test]
fn edit_and_write_refuse_paths_outside_the_cwd() {
    let root = workspace("outside-root");
    let dir = root.join("ws");
    fs::create_dir(&dir).expect("ws");
    let dir = dir.canonicalize().expect("real ws");
    fs::write(root.join("sibling.txt"), "secret\n").expect("sibling");
    fs::write(dir.join("inside.txt"), "own\n").expect("inside");
    let shown_sibling = root.join("sibling.txt").to_string_lossy().into_owned();
    let shown_dangle = dir.join("dangle.txt").to_string_lossy().into_owned();
    let mut tools = LocalTools::new(dir.clone());

    // A `..` that leaves the working directory resolves outside it.
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "../sibling.txt", "old_string": "secret", "new_string": "x" })),
        format!("Error: cannot edit \"{shown_sibling}\": path is outside the working directory")
    );
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "../written.txt", "content": "x\n" })),
        format!("Error: cannot write \"{}/written.txt\": path is outside the working directory", root.display())
    );
    assert!(!root.join("written.txt").exists(), "the outside write did not happen");

    // A symlink into the working directory stays inside when it points in,
    // and resolves outside when it points out.
    std::os::unix::fs::symlink(root.join("sibling.txt"), dir.join("escape.txt")).expect("link");
    call(&mut tools, "read", json!({ "file_path": "escape.txt" }));
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "escape.txt", "old_string": "secret", "new_string": "x" })),
        format!("Error: cannot edit \"{}/escape.txt\": path is outside the working directory", dir.display())
    );
    std::os::unix::fs::symlink(dir.join("inside.txt"), dir.join("inside-link.txt")).expect("inner link");
    call(&mut tools, "read", json!({ "file_path": "inside-link.txt" }));
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "inside-link.txt", "old_string": "own", "new_string": "edited" })),
        format!("The file {}/inside-link.txt has been updated successfully.", dir.display())
    );
    assert_eq!(fs::read_to_string(dir.join("inside.txt")).expect("read"), "edited\n");

    // A dangling symlink resolves through its target, even when absent.
    std::os::unix::fs::symlink(root.join("dangling-target.txt"), dir.join("dangle.txt")).expect("dangle");
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "dangle.txt", "content": "x\n" })),
        format!("Error: cannot write \"{shown_dangle}\": path is outside the working directory")
    );
    assert!(!root.join("dangling-target.txt").exists(), "the dangling link was not written through");
}

#[test]
fn write_creates_and_updates_files() {
    let dir = workspace("write-rules");
    let mut tools = LocalTools::new(dir.clone());
    let envelope = |path: &str, verb: &str| {
        format!("<path>{path}</path>\n<type>file</type>\n<content>\n{verb} file\n</content>")
    };
    let new_at = dir.join("new.txt");
    let new_shown = new_at.to_string_lossy().into_owned();

    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "new.txt", "content": "hello\n" })),
        envelope(&new_shown, "Created")
    );
    assert_eq!(fs::read_to_string(&new_at).expect("read"), "hello\n");

    // The write itself recorded the version: writing again updates it.
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "new.txt", "content": "again\n" })),
        envelope(&new_shown, "Updated")
    );
    assert_eq!(fs::read_to_string(&new_at).expect("read"), "again\n");

    // An unread existing file is refused.
    fs::write(dir.join("other.txt"), "o\n").expect("write");
    let other_shown = dir.join("other.txt").to_string_lossy().into_owned();
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "other.txt", "content": "x\n" })),
        format!("Error: cannot modify \"{other_shown}\": file has not been read — read the file, then retry")
    );

    // An external change after a read invalidates the recorded version.
    call(&mut tools, "read", json!({ "file_path": "other.txt" }));
    fs::write(dir.join("other.txt"), "changed\n").expect("rewrite");
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "other.txt", "content": "x\n" })),
        format!("Error: cannot write \"{other_shown}\": file changed since it was read — re-read the file, then retry")
    );

    // A file that vanished after its read is reported as gone.
    call(&mut tools, "read", json!({ "file_path": "other.txt" }));
    fs::remove_file(dir.join("other.txt")).expect("remove");
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "other.txt", "content": "x\n" })),
        format!("Error: cannot write \"{other_shown}\": file no longer exists — re-read the file, then retry")
    );

    // Empty content is a valid write.
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "empty.txt", "content": "" })),
        envelope(&dir.join("empty.txt").to_string_lossy(), "Created")
    );
    assert_eq!(fs::read(dir.join("empty.txt")).expect("read"), b"");

    // A directory is not a regular file.
    fs::create_dir(dir.join("sub")).expect("sub");
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "sub", "content": "x" })),
        format!("Error: cannot write \"{}\": not a regular file", dir.join("sub").display())
    );

    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "new.txt" })),
        "Error: invalid arguments: missing required property \"content\""
    );
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": " ", "content": "x" })),
        "Error: invalid arguments: file_path must be a non-empty string"
    );
}

/// An approver that always grants, for the escalated-write tests.
struct AllowApprover;

impl Approver for AllowApprover {
    fn ask(&mut self, _ask: &EscalationAsk) -> AskOutcome {
        AskOutcome::Allowed
    }
}

#[test]
fn write_creates_missing_parent_directories() {
    let dir = workspace("write-parents");
    let mut tools = LocalTools::new(dir.clone());
    let created = |path: &str| {
        format!("<path>{path}</path>\n<type>file</type>\n<content>\nCreated file\n</content>")
    };

    // A missing nested parent inside the workspace is created.
    let nested = dir.join("a/b/c.txt");
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "a/b/c.txt", "content": "deep\n" })),
        created(&nested.to_string_lossy())
    );
    assert_eq!(fs::read_to_string(&nested).expect("read"), "deep\n");

    // An outside path without approval creates no directory: the
    // containment gate answers before the mkdir runs.
    let outside = workspace("write-parents-outside");
    let missing = outside.join("x/y/f.txt");
    let sibling = outside.file_name().expect("name").to_string_lossy().into_owned();
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": format!("../{sibling}/x/y/f.txt"), "content": "x\n" })),
        format!("Error: cannot write \"{}\": path is outside the working directory", missing.to_string_lossy())
    );
    assert!(!outside.join("x").exists(), "the denied write created no directory");

    // With a granted escalation the same kind of outside write creates the
    // directories and the file (the judge defers under /tmp; the approver
    // grants).
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("time").as_nanos();
    let root = std::env::temp_dir().join(format!(
        "dsh-rs-write-parents-{}-{nanos}",
        std::process::id()
    ));
    let target = root.join("deep/dir/f.txt");
    let mut escalated =
        LocalTools::with_scripted_approver(dir.clone(), Box::new(AllowApprover));
    let outcome = escalated.call(&ToolCall {
        id: "call".to_string(),
        name: "write".to_string(),
        arguments: json!({
            "file_path": target.to_string_lossy(),
            "content": "deep\n",
            "sandbox_permissions": "danger-full-access",
            "justification": "the test needs a file outside the workspace",
        })
        .to_string(),
    });
    assert!(!outcome.is_error, "the granted write ran: {}", outcome.content);
    assert_eq!(fs::read_to_string(&target).expect("read"), "deep\n");
    let _ = fs::remove_dir_all(&root);
}

/// The 2026-12-21 audit: the read tool got "~/biblioteca/src/library_server.py"
/// and looked for "<cwd>/~/biblioteca/...". A path that is exactly "~" or
/// starts with "~/" means the home folder: it expands to $HOME before
/// anything else, for read, write, edit, grep and glob, so the sandbox and
/// approval rules see the expanded path. "~user" and a "~" in the middle stay
/// as they are. The fake home sits inside the workspace, so the containment
/// rules still pass.
#[test]
fn tilde_paths_expand_to_home_for_every_file_tool() {
    let dir = workspace("tilde-home");
    let home = dir.join("home");
    fs::create_dir_all(home.join("sub")).expect("home dirs");
    fs::write(home.join("note.txt"), "home note\n").expect("note");
    fs::write(home.join("sub").join("data.txt"), "alpha beta\n").expect("data");
    let home_str = home.to_string_lossy().into_owned();
    let note = home.join("note.txt").to_string_lossy().into_owned();
    let mut tools = LocalTools::new(dir.clone()).with_home_dir(home_str.clone());

    // read: "~/note.txt" is $HOME/note.txt, not <cwd>/~/note.txt.
    let read = call(&mut tools, "read", json!({ "file_path": "~/note.txt" }));
    assert!(
        read.contains(&format!("<path>{note}</path>")),
        "the read shows the expanded path: {read}"
    );
    assert!(read.contains("home note"), "{read}");

    // The exact "~" expands too: reading it is a directory error that names $HOME.
    let home_read = call(&mut tools, "read", json!({ "file_path": "~" }));
    assert!(home_read.starts_with("Error: cannot read"), "{home_read}");
    assert!(home_read.contains(&home_str), "the exact ~ names the home folder: {home_read}");

    // read recorded the expanded real path: edit works on the same "~/..." path.
    let edit = call(&mut tools, "edit", json!({
        "file_path": "~/note.txt",
        "old_string": "home",
        "new_string": "House"
    }));
    assert_eq!(
        edit,
        format!("The file {note} has been updated successfully."),
        "{edit}"
    );
    assert_eq!(fs::read_to_string(home.join("note.txt")).expect("read"), "House note\n");

    // write: "~/written.txt" lands in $HOME.
    let written = home.join("written.txt").to_string_lossy().into_owned();
    let write = call(&mut tools, "write", json!({
        "file_path": "~/written.txt",
        "content": "made it\n"
    }));
    assert!(
        write.contains(&format!("<path>{written}</path>")),
        "the write shows the expanded path: {write}"
    );
    assert_eq!(fs::read_to_string(home.join("written.txt")).expect("read"), "made it\n");

    // grep: "~/sub" is searched under $HOME; the match shows workdir-relative.
    let g = grep(&mut tools, json!({ "pattern": "alpha", "path": "~/sub" }));
    assert!(g.contains("home/sub/data.txt"), "grep searched the home folder: {g}");

    // glob: the exact "~" lists $HOME itself.
    let gl = glob(&mut tools, json!({ "pattern": "*.txt", "path": "~" }));
    assert!(gl.contains("home/note.txt"), "glob listed the home folder: {gl}");

    // "~user" and a "~" in the middle stay as they are: the error shows the
    // literal path joined onto the working directory, never $HOME.
    let user = call(&mut tools, "read", json!({ "file_path": "~jkzero" }));
    assert!(user.starts_with("Error: cannot read"), "{user}");
    assert!(user.contains("~jkzero"), "{user}");
    assert!(!user.contains(&home_str), "~user must not expand: {user}");
    let middle = call(&mut tools, "read", json!({ "file_path": "a/~/b" }));
    assert!(middle.starts_with("Error: cannot read"), "{middle}");
    assert!(middle.contains("a/~/b"), "{middle}");
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_timeout_kills_the_command() {
    let mut tools = LocalTools::new(workspace("live-timeout").to_path_buf());
    let arguments = json!({ "description": "x", "command": "echo start; sleep 30", "timeoutMs": 500 });
    let start = std::time::Instant::now();
    let result = call(&mut tools, "bash", arguments);
    assert!(result.starts_with("start\n[timed out after 500ms]"), "{result}");
    assert!(start.elapsed().as_secs() < 10);
}

// ---------------------------------------------------------------------------
// Background commands (piece: background commands): with a job registry every
// `bash` call is a job (dsh's `waitOnJob`), the three job tools answer like
// dsh, and the session's end kills what is still running. These need the real
// executor: systemd user manager and bwrap.
// ---------------------------------------------------------------------------

fn job_tools(dir: PathBuf) -> (LocalTools, std::rc::Rc<std::cell::RefCell<dsh_agent::jobs::JobRegistry>>) {
    let registry = std::rc::Rc::new(std::cell::RefCell::new(
        dsh_agent::jobs::JobRegistry::new("test-session".to_string()),
    ));
    let tools = LocalTools::new(dir).with_jobs(std::rc::Rc::clone(&registry));
    (tools, registry)
}

fn job_call(tools: &mut LocalTools, name: &str, arguments: Value) -> String {
    call(tools, name, arguments)
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_background_job_starts_and_waits_for_its_output() {
    let dir = workspace("live-bg-start");
    let (mut tools, _registry) = job_tools(dir.clone());
    let started = call(
        &mut tools,
        "bash",
        json!({ "description": "x", "command": "echo hello; exit 0", "run_in_background": true }),
    );
    assert!(started.starts_with("started background job bash-"), "{started}");
    let id = started.trim_start_matches("started background job ");
    // The job is on the session's list.
    let list = job_call(&mut tools, "job_list", json!({}));
    assert!(list.contains(id), "the job is listed: {list}");
    // A wait read answers the output and the settlement.
    let read = job_call(
        &mut tools,
        "job_output",
        json!({ "job_id": id, "wait": true, "timeout_ms": 10_000 }),
    );
    assert_eq!(read, "hello\n[status: completed, exit code: 0]", "{read}");
    // The settled job stays on the session's list with its status: dsh's
    // jobs-local keeps settled records, and only the session's disposal drops
    // them (`disposeOwned` in packages/jobs/jobs-local).
    let list = job_call(&mut tools, "job_list", json!({}));
    assert!(
        list.contains(&format!("{id} [bash] completed —")),
        "the settled job stays listed as completed: {list}"
    );
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_background_job_reads_its_output_while_running() {
    let dir = workspace("live-bg-running");
    let (mut tools, registry) = job_tools(dir.clone());
    let started = call(
        &mut tools,
        "bash",
        json!({ "description": "x", "command": "echo part; sleep 30", "run_in_background": true }),
    );
    let id = started.trim_start_matches("started background job ");
    // The command prints before it sleeps: the read shows the delta and the
    // live status, then nothing new.
    let first = job_call(&mut tools, "job_output", json!({ "job_id": id }));
    assert!(first == "part\n[status: running]" || first == "(no new output)\n[status: running]", "{first}");
    let _ = job_call(&mut tools, "job_kill", json!({ "job_id": id }));
    // The kill settles the job `killed`, and the settled record stays on the
    // session's list until the session ends (dsh's jobs-local `drop`).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        {
            let mut registry = registry.borrow_mut();
            registry.sweep();
            let killed = registry
                .list()
                .iter()
                .any(|job| job.id == id && job.status == dsh_agent::jobs::JobStatus::Killed);
            if killed {
                break;
            }
        }
        if std::time::Instant::now() >= deadline {
            panic!("the killed job never settled");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_background_job_that_fails_reports_its_exit_code() {
    let dir = workspace("live-bg-fail");
    let (mut tools, _registry) = job_tools(dir.clone());
    let started = call(
        &mut tools,
        "bash",
        json!({ "description": "x", "command": "echo boom; exit 3", "run_in_background": true }),
    );
    let id = started.trim_start_matches("started background job ");
    let read = job_call(
        &mut tools,
        "job_output",
        json!({ "job_id": id, "wait": true, "timeout_ms": 10_000 }),
    );
    // dsh: a nonzero exit is `completed`, never `failed`.
    assert_eq!(read, "boom\n[status: completed, exit code: 3]", "{read}");
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_background_job_can_be_stopped() {
    let dir = workspace("live-bg-stop");
    let (mut tools, registry) = job_tools(dir.clone());
    let started = call(
        &mut tools,
        "bash",
        json!({ "description": "x", "command": "sleep 30", "run_in_background": true }),
    );
    let id = started.trim_start_matches("started background job ");
    let killed = job_call(
        &mut tools,
        "job_kill",
        json!({ "job_id": id, "reason": "test stop" }),
    );
    assert_eq!(killed, format!("requested cancellation of job {id}"), "{killed}");
    // The kill settles the job: the next read shows the killed status with
    // the reason dsh's settlement detail carries.
    let read = job_call(
        &mut tools,
        "job_output",
        json!({ "job_id": id, "wait": true, "timeout_ms": 10_000 }),
    );
    assert!(
        read.ends_with("[status: killed, signal: SIGTERM; test stop]"),
        "{read}"
    );
    // And a second kill answers dsh's already-finished text.
    let again = job_call(&mut tools, "job_kill", json!({ "job_id": id }));
    assert!(again.starts_with(&format!("job {id} had already finished ")), "{again}");
    let _ = registry;
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_session_end_kills_the_running_jobs() {
    let dir = workspace("live-bg-session-end");
    let (mut tools, registry) = job_tools(dir.clone());
    let started = call(
        &mut tools,
        "bash",
        json!({ "description": "x", "command": "sleep 300", "run_in_background": true }),
    );
    let id = started.trim_start_matches("started background job ");
    // The session ends: every job of the session is killed and settled.
    registry.borrow_mut().teardown();
    let read = job_call(&mut tools, "job_output", json!({ "job_id": id }));
    assert_eq!(read, format!("Error: unknown job {id}"), "{read}");
    let list = job_call(&mut tools, "job_list", json!({}));
    assert_eq!(list, "(no background jobs)", "{list}");
}

#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_timed_out_foreground_command_is_promoted_to_a_background_job() {
    let dir = workspace("live-bg-promote");
    let (mut tools, registry) = job_tools(dir.clone());
    let arguments = json!({ "description": "x", "command": "echo start; sleep 30", "timeoutMs": 500 });
    let result = call(&mut tools, "bash", arguments);
    // dsh's promoted text: the output so far, then the still-running marker.
    assert!(
        result.starts_with("start\n[still running after 500ms; moved to background job bash-"),
        "{result}"
    );
    let id = result
        .split_once("moved to background job ")
        .expect("promotion marker")
        .1
        // The promoted text ends with "]": the id is the part before it.
        .trim_end_matches(']');
    // The promoted job is readable like any other: its output continues
    // exactly where the promoted result stopped.
    let read = job_call(
        &mut tools,
        "job_output",
        json!({ "job_id": id, "timeout_ms": 1_000 }),
    );
    assert_eq!(read, "(no new output)\n[status: running]", "{read}");
    let _ = job_call(&mut tools, "job_kill", json!({ "job_id": id }));
    // The kill settles the job `killed`, and the settled record stays on the
    // session's list until the session ends (dsh's jobs-local `drop`).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        {
            let mut registry = registry.borrow_mut();
            registry.sweep();
            let killed = registry
                .list()
                .iter()
                .any(|job| job.id == id && job.status == dsh_agent::jobs::JobStatus::Killed);
            if killed {
                break;
            }
        }
        if std::time::Instant::now() >= deadline {
            panic!("the killed job never settled");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The fold of applied edits (2026-12-26): the note a fold leaves is not file
/// content. An edit or a write that carries it is refused and the file does
/// not change; the note's words on one line, or with `\n` written as two
/// characters (Rust source spelling the note), go through; a normal edit is
/// untouched by the guard.
#[test]
fn the_fold_note_guard_refuses_notes_and_lets_real_text_through() {
    use dsh_agent::forget::FOLD_NOTE_START;

    let dir = workspace("fold-note-guard");
    let mut tools = LocalTools::new(dir.clone());
    let at = dir.join("f.txt");
    fs::write(&at, "one\ntwo\nthree\n").expect("write");
    let guard = "Error: this text is a note from the harness, not file content. Read the file and send the real text.";

    // An edit whose new_string carries the note is refused, and the file does
    // not change.
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "three", "new_string": format!("{FOLD_NOTE_START} f.txt (1 edit). The files on disk have these changes.\n") })),
        guard
    );
    assert_eq!(fs::read_to_string(&at).expect("read"), "one\ntwo\nthree\n");

    // A write whose content carries the note is refused, and the file does
    // not change.
    fs::write(dir.join("w.txt"), "keep me\n").expect("write");
    call(&mut tools, "read", json!({ "file_path": "w.txt" }));
    assert_eq!(
        call(&mut tools, "write", json!({ "file_path": "w.txt", "content": format!("{FOLD_NOTE_START} w.txt (1 write).\n") })),
        guard
    );
    assert_eq!(fs::read_to_string(dir.join("w.txt")).expect("read"), "keep me\n");

    // The note's words on one line — no real newline after the opening tag —
    // go through.
    let one_line = "<system-reminder> Already applied, removed to save context: f.txt (1 edit).</system-reminder>";
    assert!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "three", "new_string": one_line })).starts_with("The file "),
        "the one-line note is editable"
    );
    // Restore for the next case.
    fs::write(&at, "one\ntwo\nthree\n").expect("rewrite");

    // The note spelled with `\n` as two characters — Rust source writing the
    // note in a string — goes through.
    let escaped = "<system-reminder>\\nAlready applied, removed to save context: f.txt (1 edit).\\n</system-reminder>";
    assert!(
        !escaped.contains(FOLD_NOTE_START),
        "the escaped text must not carry the real note"
    );
    assert!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "three", "new_string": escaped })).starts_with("The file "),
        "the escaped note is editable"
    );

    // A normal edit goes through as before.
    fs::write(&at, "one\ntwo\nthree\n").expect("rewrite");
    call(&mut tools, "read", json!({ "file_path": "f.txt" }));
    assert_eq!(
        call(&mut tools, "edit", json!({ "file_path": "f.txt", "old_string": "two", "new_string": "2" })),
        format!("The file {} has been updated successfully.", at.to_string_lossy())
    );
    assert_eq!(fs::read_to_string(&at).expect("read"), "one\n2\nthree\n");
}

/// A 1x1 PNG, 69 bytes: a real picture whose first bytes say PNG.
const TINY_PNG: [u8; 69] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
    0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
    0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
    0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0xc9, 0xfe, 0x92, 0xef, 0x00, 0x00, 0x00,
    0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// The two lines of one `read_image` result and the copy it stored: a
/// second read of the same picture adds no file, the hash naming says so.
#[test]
fn read_image_stores_a_small_png_once() {
    let dir = workspace("read-image-ok");
    let images = workspace("read-image-ok-images");
    fs::write(dir.join("pic.png"), TINY_PNG).expect("write");
    let mut tools = LocalTools::new(dir.to_path_buf()).with_images_dir(images.to_path_buf());
    let result = call(&mut tools, "read_image", json!({ "file_path": "pic.png" }));
    let size_kb = TINY_PNG.len().div_ceil(1024);
    let lines: Vec<&str> = result.split('\n').collect();
    assert_eq!(lines.len(), 2, "exactly two lines: {result}");
    assert_eq!(
        lines[0],
        format!("Image read: {} ({size_kb} KB)", dir.join("pic.png").display())
    );
    assert!(
        lines[1].starts_with("[image: read-") && lines[1].ends_with(".png]"),
        "the marker line: {result}"
    );
    let hex = &lines[1]["[image: read-".len()..lines[1].len() - ".png]".len()];
    assert_eq!(hex.len(), 16, "16 hex digits: {result}");
    assert!(hex.chars().all(|c| c.is_ascii_hexdigit()), "hex digits: {result}");
    // The copy landed in the images folder with the same bytes.
    let name = &lines[1]["[image: ".len()..lines[1].len() - 1];
    assert_eq!(fs::read(images.join(name)).expect("the copy"), TINY_PNG);
    // A second read stores the picture once: same result, one file.
    assert_eq!(
        call(&mut tools, "read_image", json!({ "file_path": "pic.png" })),
        result
    );
    assert_eq!(fs::read_dir(images.as_path()).expect("read_dir").count(), 1, "stored once");
}

/// A missing file, a folder and a text file named .png: clear errors, and
/// nothing reaches the images folder.
#[test]
fn read_image_errors_say_what_is_wrong() {
    let dir = workspace("read-image-bad");
    let images = workspace("read-image-bad-images");
    fs::create_dir(dir.join("folder.png")).expect("folder");
    fs::write(dir.join("fake.png"), "not an image\n").expect("fake");
    let mut tools = LocalTools::new(dir.to_path_buf()).with_images_dir(images.to_path_buf());
    assert_eq!(
        call(&mut tools, "read_image", json!({ "file_path": "nope.png" })),
        format!("Error: cannot read \"{}\": not found", dir.join("nope.png").display())
    );
    assert_eq!(
        call(&mut tools, "read_image", json!({ "file_path": "folder.png" })),
        format!("Error: cannot read \"{}\": not a regular file", dir.join("folder.png").display())
    );
    assert_eq!(
        call(&mut tools, "read_image", json!({ "file_path": "fake.png" })),
        format!(
            "Error: cannot read \"{}\": not a PNG, JPEG, WebP or GIF image",
            dir.join("fake.png").display()
        )
    );
    assert_eq!(fs::read_dir(images.as_path()).expect("read_dir").count(), 0, "nothing stored");
}

/// The request body: the tool message that is exactly the two lines of a
/// `read_image` result carries the image; a bash output holding the same
/// marker stays plain text.
#[test]
fn the_request_body_carries_the_tool_image_but_not_a_bash_marker() {
    let images = workspace("expand-tool-image");
    let name = dsh_agent::images::store_image(&images, &TINY_PNG, "png").expect("store");
    let marker = format!("[image: {name}]");
    let body = format!(
        "{{\"messages\":[\
         {{\"role\":\"tool\",\"content\":\"Image read: /tmp/pic.png (1 KB)\\n{marker}\",\"tool_call_id\":\"c1\"}},\
         {{\"role\":\"tool\",\"content\":\"pic.png\\n{marker}\\n[exit code: 0]\",\"tool_call_id\":\"c2\"}}\
         ]}}"
    );
    let expanded = dsh_agent::images::expand_images_in(&body, &images);
    let parsed: Value = serde_json::from_str(&expanded).expect("valid JSON");
    let messages = parsed["messages"].as_array().expect("messages");
    // The read_image result became a text part plus the image part.
    let parts = messages[0]["content"].as_array().expect("the image content is an array");
    assert_eq!(parts.len(), 2, "{expanded}");
    assert_eq!(parts[0]["type"], "text");
    assert_eq!(
        parts[0]["text"].as_str().expect("text"),
        format!("Image read: /tmp/pic.png (1 KB)\n{marker}")
    );
    assert_eq!(parts[1]["type"], "image_url");
    let url = parts[1]["image_url"]["url"].as_str().expect("url");
    assert!(url.starts_with("data:image/png;base64,"), "{url}");
    // The bash output keeps its marker as plain text.
    assert_eq!(
        messages[1]["content"].as_str().expect("plain text"),
        format!("pic.png\n{marker}\n[exit code: 0]")
    );
}

/// The session log keeps the marker the tool answered with, never the
/// base64 that only the request bytes carry.
#[test]
fn the_session_log_keeps_the_marker_never_the_base64() {
    let root = workspace("session-log-image-root");
    let dir = workspace("session-log-image");
    let images = workspace("session-log-image-images");
    fs::write(dir.join("pic.png"), TINY_PNG).expect("write");

    /// Step 1 asks for the picture, step 2 ends the turn.
    struct ImageModel {
        step: usize,
    }
    impl Model for ImageModel {
        fn turn(&mut self, _request: &str) -> Result<Turn, String> {
            self.step += 1;
            if self.step == 1 {
                return Ok(Turn {
                    content: vec![Block::ToolCall {
                        id: "img1".to_string(),
                        name: "read_image".to_string(),
                        arguments: json!({ "file_path": "pic.png" }).to_string(),
                    }],
                    stop_reason: "toolUse".to_string(),
                    usage: Value::Null,
                });
            }
            Ok(Turn {
                content: vec![Block::Text("done".to_string())],
                stop_reason: "stop".to_string(),
                usage: Value::Null,
            })
        }
    }

    let head = RequestHead {
        model: "qwen4-35b-a3b-nvfp4".to_string(),
        max_completion_tokens: 32768,
        reasoning_effort: "low".to_string(),
    };
    let mut conversation = Conversation::new(&head);
    conversation.push(&Message::User("look at pic.png".to_string()));
    let mut tools = LocalTools::new(dir.to_path_buf()).with_images_dir(images.to_path_buf());
    let mut writer = SessionWriter::open(WriterOptions {
        sessions_root: Some(root.as_path()),
        cwd: Path::new("/home/jkzero/dsh-rs"),
        model: "qwen4-35b-a3b-nvfp4",
        reasoning_effort: "low",
        max_completion_tokens: 32768,
        session_id: None,
    });
    let outcome = run_logged(
        &mut conversation,
        &mut ImageModel { step: 0 },
        &mut tools,
        10,
        &[],
        &mut writer,
    )
    .expect("the loop runs");
    assert_eq!(outcome.stop, dsh_agent::agent_loop::Stop::Finished);
    drop(writer);

    // The one log line set under the root, and what it holds.
    let project = fs::read_dir(root.as_path()).expect("the project directory").next().expect("one project").expect("entry").path();
    let session = fs::read_dir(&project).expect("the session directory").next().expect("one session").expect("entry").path();
    let log = fs::read_to_string(session.join("session.v4.jsonl")).expect("the log");
    assert!(log.contains("[image: read-"), "the log keeps the marker: {log}");
    assert!(!log.contains("base64"), "the log never carries the base64: {log}");
}

/// An approver that records every ask it receives and rejects it: the
/// escalated command never runs, so the first-try tests observe the gate
/// only — the apt/dkms words in the commands stay text.
struct RecordingApprover(Rc<RefCell<Vec<String>>>);

impl Approver for RecordingApprover {
    fn ask(&mut self, ask: &EscalationAsk) -> AskOutcome {
        self.0.borrow_mut().push(ask.target.to_string());
        AskOutcome::Rejected
    }
}

/// One widened bash call. The `sudo` prefix makes the guard judge defer
/// (defer.bash.sudo), so the command reaches the approver and never runs.
fn escalated_bash(tools: &mut LocalTools, command: &str) -> ToolOutcome {
    tools.call(&ToolCall {
        id: "call".to_string(),
        name: "bash".to_string(),
        arguments: json!({
            "description": "test",
            "command": command,
            "sandbox_permissions": "danger-full-access",
            "justification": "the test needs the command to run outside the sandbox",
        })
        .to_string(),
    })
}

const DRIVER_FIRST_TRY_TEXT: &str = "This changes the NVIDIA driver. A local patch of the driver would be lost. Not run. Before you ask again: check what is installed now, search the exact versions in English and in Chinese with --zh, and tell the user in your reply why this is needed and how to undo it. If the user already asked for exactly this, send the same command again.";

#[test]
fn the_first_driver_change_call_is_refused_with_the_search_instruction() {
    let dir = workspace("first-try-driver");
    let asks = Rc::new(RefCell::new(Vec::new()));
    let mut tools =
        LocalTools::with_scripted_approver(dir.to_path_buf(), Box::new(RecordingApprover(Rc::clone(&asks))));
    let outcome = escalated_bash(&mut tools, "sudo apt install -y nvidia-driver-620");
    assert!(outcome.is_error);
    assert_eq!(outcome.content, DRIVER_FIRST_TRY_TEXT);
    assert!(asks.borrow().is_empty(), "the user was not asked");
    assert_eq!(outcome.approvals.len(), 1);
    let record = &outcome.approvals[0];
    assert_eq!(record.tool_name, "bash");
    assert!(matches!(record.outcome, ApprovalOutcome::Rejected));
    assert!(matches!(
        &record.decided_by,
        DecidedBy::Judge(rule) if rule == "deny.system-change-first-try"
    ));
}

#[test]
fn the_second_driver_change_call_reaches_the_approver() {
    let dir = workspace("first-try-second");
    let asks = Rc::new(RefCell::new(Vec::new()));
    let mut tools =
        LocalTools::with_scripted_approver(dir.to_path_buf(), Box::new(RecordingApprover(Rc::clone(&asks))));
    let first = escalated_bash(&mut tools, "sudo apt install -y nvidia-driver-620");
    assert!(first.is_error);
    assert!(asks.borrow().is_empty(), "the first call never reached the approver");
    // The same kind later in the session goes on as today: the judge defers
    // (sudo) and the approver is asked; the rejecting approver keeps the
    // command from running.
    let second = escalated_bash(&mut tools, "sudo apt install -y nvidia-driver-620");
    assert_eq!(asks.borrow().len(), 1, "the second call reached the approver");
    assert!(second.is_error);
    assert_eq!(
        second.content,
        "Error: the user rejected escalating this command to \"danger-full-access\"; it stays denied, so stop and explain instead of working around it"
    );
}

#[test]
fn a_plain_escalated_command_is_not_touched_by_the_first_try() {
    let dir = workspace("first-try-plain");
    let asks = Rc::new(RefCell::new(Vec::new()));
    let mut tools =
        LocalTools::with_scripted_approver(dir.to_path_buf(), Box::new(RecordingApprover(Rc::clone(&asks))));
    let outcome = escalated_bash(&mut tools, "sudo echo hello");
    assert_eq!(asks.borrow().len(), 1, "the plain call reached the approver as today");
    assert!(outcome.is_error);
    assert_eq!(
        outcome.content,
        "Error: the user rejected escalating this command to \"danger-full-access\"; it stays denied, so stop and explain instead of working around it"
    );
}

/// The repeat notice at the two bash result sites: a fake `cargo` first in
/// PATH reports a failed run ("test result: FAILED", exit 1) or a passing
/// one ("test result: ok", exit 0). Five failed runs in a row of one test
/// command give the notice line once, at the fifth; a pass in between puts
/// the count back to 0. The env is captured at construction, so the fake
/// folder goes into PATH before `LocalTools::new`.
#[test]
#[ignore = "needs systemd-run and bwrap"]
fn live_bash_repeat_notice_at_the_fifth_failure() {
    let dir = workspace("repeat-notice");
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).expect("bin folder");
    let cargo = bin.join("cargo");
    fs::write(
        &cargo,
        "#!/bin/sh\nif [ -f \"$FAKE_CARGO_PASS\" ]; then\n  echo \"test result: ok. 1 passed\"\n  exit 0\nfi\necho \"test result: FAILED. 1 failed\"\nexit 1\n",
    )
    .expect("fake cargo script");
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).expect("fake cargo executable");
    let pass = dir.join("pass-marker");
    let old_path = std::env::var("PATH").expect("PATH is set");
    unsafe {
        std::env::set_var("FAKE_CARGO_PASS", &pass);
        std::env::set_var("PATH", format!("{}:{}", bin.display(), old_path));
    }
    let command = "cargo test --offline -p fake --test fake_test early_write";
    let mut tools = LocalTools::new(dir.to_path_buf());
    // Five failed runs in a row: the line comes once, at the fifth.
    for i in 1..=5 {
        let out = bash(&mut tools, command);
        if i < 5 {
            assert!(
                !out.contains("This test has now failed"),
                "run {i} carries no line: {out}"
            );
        } else {
            assert!(
                out.contains("This test has now failed 5 times in a row"),
                "the fifth run carries the line: {out}"
            );
            assert_eq!(
                out.matches("This test has now failed").count(),
                1,
                "the line comes once: {out}"
            );
        }
    }
    // A passing run in between puts the count back to 0.
    fs::write(&pass, "").expect("pass marker");
    let out = bash(&mut tools, command);
    assert!(out.contains("test result: ok"), "the passing run ran: {out}");
    assert!(!out.contains("This test has now failed"), "a pass carries no line: {out}");
    fs::remove_file(&pass).expect("remove pass marker");
    // Four failed runs after the pass carry no line; the fifth does.
    for i in 1..=5 {
        let out = bash(&mut tools, command);
        if i < 5 {
            assert!(
                !out.contains("This test has now failed"),
                "run {i} carries no line: {out}"
            );
        } else {
            assert!(
                out.contains("This test has now failed 5 times in a row"),
                "the fifth run carries the line again: {out}"
            );
        }
    }
    unsafe {
        std::env::set_var("PATH", old_path);
        std::env::remove_var("FAKE_CARGO_PASS");
    }
}
