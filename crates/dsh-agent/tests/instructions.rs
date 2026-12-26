//! Workspace instructions (piece 8 step 14): the AGENTS.md baseline that
//! dsh's agent-instructions package loads, checked against the behaviors the
//! task names, in temp directories only. The recorded fixture is read-only
//! here: it supplies the recording's own values for the runtime-context test
//! and nothing else.

use dsh_agent::conversation::Conversation;
use dsh_agent::instructions;
use dsh_agent::live;
use dsh_agent::{Message, RequestHead};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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

/// The nanoseconds of the clock: they keep the folder name unique across
/// runs, so an old leftover never collides with a fresh test.
fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos()
}

/// A fresh temp directory under the cargo target tmpdir, canonicalized.
fn temp_dir(name: &str) -> TempFolder {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", nanos()));
    fs::create_dir_all(&dir).expect("temp dir");
    TempFolder::new(dir.canonicalize().expect("real path"))
}

/// A fresh temp directory outside the repository, so the project-root walk
/// never meets a `.git` marker above it: /tmp holds none.
fn outside_repo_dir(name: &str) -> TempFolder {
    let dir = std::env::temp_dir().join(format!(
        "dsh-rs-instructions-{name}-{}-{}",
        std::process::id(),
        nanos()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    TempFolder::new(dir.canonicalize().expect("real path"))
}

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent dir");
    }
    fs::write(path, content).expect("write");
}

fn head() -> RequestHead {
    RequestHead {
        model: live::MODEL.to_string(),
        max_completion_tokens: live::MAX_COMPLETION_TOKENS,
        reasoning_effort: live::DEFAULT_EFFORT.to_string(),
    }
}

// ---------------------------------------------------------------------------
// 1. The runtime context reproduces the recording byte for byte
// ---------------------------------------------------------------------------

#[test]
fn runtime_context_reproduces_the_recorded_message_byte_for_byte() {
    // The recording is the oracle: message 2 of the fixture request is the
    // runtime context built from the recording's own values — its working
    // directory, the workspace-write policy with that same directory as the
    // session workspace, and the ask approval sentence. The renderer gets
    // those same values injected and must match the recorded text byte for
    // byte, with nothing kept from the fixture at runtime.
    let fixture: Value = serde_json::from_str(include_str!(
        "fixtures/minimal-001-request.json"
    ))
    .expect("fixture parses");
    let expected = fixture["messages"][2]["content"]
        .as_str()
        .expect("message 2 is text");
    // The recorded working directory, taken from the recording itself.
    let label = "Current working directory: ";
    let start = expected.find(label).expect("the directory label") + label.len();
    let rest = &expected[start..];
    assert!(rest.starts_with('"'), "the directory is a JSON string");
    let end = 1 + rest[1..].find('"').expect("the closing quote");
    let directory = &rest[1..end];
    assert_eq!(
        live::runtime_context(Path::new(directory)),
        expected,
        "the rendered context differs from the recording"
    );
}

// ---------------------------------------------------------------------------
// 2. A git repo and a plain folder load the right text
// ---------------------------------------------------------------------------

#[test]
fn git_repo_and_plain_folder_load_the_right_text() {
    let max = instructions::MAX_BYTES;
    let source = instructions::MAX_SOURCE_BYTES;
    let empty = temp_dir("instructions-empty-homes");

    // A git repo: the project root is the first ancestor holding `.git`, so
    // the root file loads even when the cwd is a subdirectory of it, and its
    // heading is the root-relative path.
    let repo = temp_dir("instructions-repo");
    fs::create_dir_all(repo.join(".git")).expect("root marker");
    write(&repo.join("AGENTS.md"), "root rule");
    let sub = repo.join("sub");
    fs::create_dir_all(&sub).expect("sub dir");
    let text = instructions::load_baseline_with(&sub, &empty, &empty, max, source)
        .expect("marker probe")
        .expect("the root file loads");
    assert!(
        text.contains("Instructions from: AGENTS.md\n\nroot rule"),
        "git repo: {text}"
    );

    // A plain folder: no marker anywhere above, so the root is the cwd
    // itself — the file in it loads, and the file one level up does not.
    let base = outside_repo_dir("plain");
    let plain = base.join("plain");
    fs::create_dir_all(&plain).expect("plain dir");
    write(&base.join("AGENTS.md"), "parent rule");
    write(&plain.join("AGENTS.md"), "plain rule");
    let text = instructions::load_baseline_with(&plain, &empty, &empty, max, source)
        .expect("marker probe")
        .expect("the cwd file loads");
    assert!(
        text.contains("Instructions from: AGENTS.md\n\nplain rule"),
        "plain folder: {text}"
    );
    assert!(
        !text.contains("parent rule"),
        "the parent of a plain folder is not in the chain: {text}"
    );
}

// ---------------------------------------------------------------------------
// 3. cwd and parent files load in dsh's order; none leaves the request whole
// ---------------------------------------------------------------------------

#[test]
fn cwd_and_parent_instructions_load_in_dsh_order() {
    let max = instructions::MAX_BYTES;
    let source = instructions::MAX_SOURCE_BYTES;
    let empty = temp_dir("instructions-order-empty");
    let repo = temp_dir("instructions-order");
    fs::create_dir_all(repo.join(".git")).expect("root marker");
    write(&repo.join("AGENTS.md"), "broad rule");
    let sub = repo.join("sub");
    fs::create_dir_all(&sub).expect("sub dir");
    write(&sub.join("AGENTS.md"), "specific rule");

    let text = instructions::load_baseline_with(&sub, &empty, &empty, max, source)
        .expect("marker probe")
        .expect("both files load");
    let broad = text.find("broad rule").expect("the parent file");
    let specific = text.find("specific rule").expect("the cwd file");
    assert!(
        broad < specific,
        "the broadest file loads first (dsh order): {text}"
    );
    assert!(
        text.contains("Instructions from: AGENTS.md\n\nbroad rule"),
        "the root file shows its root-relative path: {text}"
    );
    assert!(
        text.contains("Instructions from: sub/AGENTS.md\n\nspecific rule"),
        "the subdirectory file shows its project-relative path: {text}"
    );
}

#[test]
fn no_instructions_file_leaves_the_request_as_without_the_feature() {
    // opening_conversation resolves the user-global homes from the
    // environment, like dsh; pin both to an empty directory so the test
    // controls the machine state. Edition 2024 makes this unsafe; the mutex
    // serializes it against the other env-reading test in this binary (there
    // is none today) and every read sees the pinned value.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let base = outside_repo_dir("none");
    let empty = base.join("empty");
    fs::create_dir_all(&empty).expect("empty home");
    let cwd = base.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    unsafe {
        std::env::set_var("DSH_HOME", &empty);
        std::env::set_var("DSH_AGENTS_HOME", &empty);
    }

    let head = head();
    let (mut conversation, opening) =
        live::opening_conversation(&head, &cwd, "the task", None, false, false).expect("opening");
    // Without any instructions file, dsh-rs opens with exactly the three
    // user messages it opened with before the feature: task, runtime
    // context, time line.
    assert_eq!(opening.len(), 3, "no instructions message: {opening:?}");
    assert_eq!(opening[0].text, "the task");
    assert_eq!(opening[0].kind, "user");
    assert_eq!(opening[1].text, live::runtime_context(&cwd));
    assert_eq!(opening[1].kind, "runtime-context");
    assert_eq!(opening[2].kind, "time-context");
    // The request is the same bytes one built without the feature produces.
    let mut without = Conversation::new(&head);
    without.push(&Message::User("the task".to_string()));
    without.push(&Message::User(live::runtime_context(&cwd)));
    without.push(&Message::User(opening[2].text.clone()));
    assert_eq!(
        conversation.request(),
        without.request(),
        "the request differs from the pre-feature form"
    );
}

// ---------------------------------------------------------------------------
// 4. Oversized instruction files behave as dsh
// ---------------------------------------------------------------------------

#[test]
fn oversized_instruction_files_behave_as_dsh() {
    let empty = temp_dir("instructions-size-empty");
    let max = instructions::MAX_BYTES;
    let source = instructions::MAX_SOURCE_BYTES;

    // The per-file source cap (dsh default 1 MiB): a file over the cap is
    // ignored before reading; a file at the cap loads, and the rendering
    // budget then truncates it.
    let over = outside_repo_dir("over-cap");
    write(&over.join("AGENTS.md"), &"x".repeat(source + 1));
    assert_eq!(
        instructions::load_baseline_with(&over, &empty, &empty, max, source)
            .expect("marker probe"),
        None,
        "a file over the source cap is ignored"
    );
    let at_cap = outside_repo_dir("at-cap");
    write(&at_cap.join("AGENTS.md"), &"x".repeat(source));
    let text = instructions::load_baseline_with(&at_cap, &empty, &empty, max, source)
        .expect("marker probe")
        .expect("a file at the cap loads");
    assert!(
        text.contains(&format!(
            "truncated AGENTS.md from {source} to "
        )),
        "the budget truncates the at-cap file: {text}"
    );
    assert!(text.len() <= max, "the truncated text fits the budget");

    // The rendering budget: one file over the budget is truncated to fit,
    // with dsh's marker wording.
    let budget = outside_repo_dir("budget");
    write(&budget.join("AGENTS.md"), &"y".repeat(5000));
    let text = instructions::load_baseline_with(&budget, &empty, &empty, 2048, source)
        .expect("marker probe")
        .expect("the file loads");
    assert!(
        text.contains("Workspace instruction budget 2048 bytes: truncated AGENTS.md from 5000 to "),
        "dsh's truncation marker: {text}"
    );
    assert!(text.len() <= 2048, "the text fits the budget: {}", text.len());
    assert!(
        text.starts_with("<system-reminder>\n") && text.ends_with("\n</system-reminder>"),
        "the text keeps dsh's frame: {text}"
    );

    // Two files over the budget: the broadest is omitted, the most specific
    // is truncated, and both records appear in one marker.
    let omit = outside_repo_dir("omit");
    fs::create_dir_all(omit.join(".git")).expect("root marker");
    write(&omit.join("AGENTS.md"), &"a".repeat(40_000));
    let sub = omit.join("sub");
    fs::create_dir_all(&sub).expect("sub dir");
    write(&sub.join("AGENTS.md"), &"b".repeat(40_000));
    let text = instructions::load_baseline_with(&sub, &empty, &empty, 2048, source)
        .expect("marker probe")
        .expect("both files load");
    assert!(
        text.contains("omitted AGENTS.md; truncated sub/AGENTS.md from 40000 to "),
        "dsh's omission and truncation marker: {text}"
    );
    assert!(text.len() <= 2048, "the text fits the budget: {}", text.len());

    // The truncation lands on a code point boundary: a multi-byte file cut
    // by the budget never splits a character.
    let multibyte = outside_repo_dir("multibyte");
    write(&multibyte.join("AGENTS.md"), &"€".repeat(1000));
    let text = instructions::load_baseline_with(&multibyte, &empty, &empty, 500, source)
        .expect("marker probe")
        .expect("the file loads");
    let heading = "Instructions from: AGENTS.md\n\n";
    let start = text.rfind(heading).expect("the section heading") + heading.len();
    let body = &text[start..text.rfind("\n</system-reminder>").expect("the frame end")];
    assert!(body.len() <= 500, "the cut content fits: {}", body.len());
    assert!(
        body.len().is_multiple_of(3) && body == "€".repeat(body.len() / 3),
        "the cut stops on a code point boundary: {body:?}"
    );
}
