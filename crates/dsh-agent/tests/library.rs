//! The library text (piece B3 step 1): `src/assets/library.txt` appended
//! after `developer.txt` — after `web.txt` when a `dsh-web` binary sits
//! beside the running executable — with `{LIBRARY}` replaced by the
//! shell-quoted absolute path of the library's `src/cli.py`. The tests point
//! the text at library folders they control; `Conversation::new` and these
//! tests never look at `$HOME` themselves, so without a library passed in
//! the requests stay byte-identical to today's.

use dsh_agent::conversation::{Conversation, developer_message};
use dsh_agent::{Message, RequestHead, ToolCall};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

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

/// A fresh temp directory under the cargo target tmpdir, canonicalized.
fn temp_dir(name: &str) -> TempFolder {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    TempFolder::new(dir.canonicalize().expect("real path"))
}

fn head() -> RequestHead {
    RequestHead {
        model: "test-model".to_string(),
        max_completion_tokens: 100,
        reasoning_effort: "medium".to_string(),
    }
}

/// A fake running executable: a path that exists. The text is computed from
/// this path alone, never from the real executable.
fn fake_exe(dir: &Path) -> PathBuf {
    let exe = dir.join("dsh-rs");
    fs::write(&exe, "#!/bin/sh\n").expect("write exe stub");
    exe
}

fn write_binary(dir: &Path) -> PathBuf {
    let binary = dir.join("dsh-web");
    fs::write(&binary, "#!/bin/sh\n").expect("write dsh-web stub");
    binary
}

/// A fake library folder: `src/cli.py` inside — the file the binary's test
/// requires before it passes the folder down.
fn fake_library(name: &str) -> TempFolder {
    let dir = temp_dir(name);
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("src dir");
    fs::write(src.join("cli.py"), "# the library CLI\n").expect("write cli.py");
    dir
}

/// The library text the message must carry: the asset with `{LIBRARY}`
/// replaced by the folder's `src/cli.py` path, bare when the path is safe
/// in the shell and single-quoted otherwise (the test folders are).
fn library_text(library: &Path) -> String {
    let cli = library.join("src").join("cli.py");
    include_str!("../src/assets/library.txt")
        .replace("{LIBRARY}", &cli.to_string_lossy())
}

fn assistant(content: Option<&str>, tool_calls: Vec<ToolCall>) -> Message {
    Message::Assistant {
        content: content.map(str::to_string),
        reasoning_content: "reasoning".to_string(),
        tool_calls,
    }
}

#[test]
fn no_library_keeps_the_developer_message_unchanged() {
    // Without a library passed in, the developer message is developer.txt
    // exactly, with or without an exe and a web binary beside it.
    let dir = temp_dir("library-none");
    let exe = fake_exe(&dir);
    assert_eq!(
        developer_message(Some(&exe), None),
        include_str!("../src/assets/developer.txt"),
        "the developer message must stay developer.txt exactly"
    );
    assert_eq!(
        developer_message(None, None),
        include_str!("../src/assets/developer.txt")
    );

    // The request carries it: byte-identical to today's.
    let mut conversation = Conversation::new_with_exe(&head(), Some(&exe), None, false, false);
    conversation.push(&Message::User("hello".to_string()));
    let body: Value = serde_json::from_str(conversation.request()).expect("request JSON");
    assert_eq!(
        body["messages"][0]["content"].as_str().expect("developer content"),
        include_str!("../src/assets/developer.txt")
    );
}

#[test]
fn conversation_new_never_looks_at_home() {
    // Piece B3: the binary decides where the library is and passes it down;
    // `Conversation::new` itself never reads `$HOME`, so even with a real
    // `$HOME/biblioteca` on this machine the developer message stays
    // developer.txt (no `dsh-web` sits beside the test executable).
    let mut conversation = Conversation::new(&head());
    conversation.push(&Message::User("hello".to_string()));
    let body: Value = serde_json::from_str(conversation.request()).expect("request JSON");
    assert_eq!(
        body["messages"][0]["content"].as_str().expect("developer content"),
        include_str!("../src/assets/developer.txt"),
        "Conversation::new must not look at $HOME: the message stays developer.txt"
    );
}

#[test]
fn a_library_follows_developer_when_there_is_no_web_binary() {
    let dir = temp_dir("library-only");
    let exe = fake_exe(&dir);
    let library = fake_library("library-only-folder");

    let message = developer_message(Some(&exe), Some(&library));
    let expected = format!(
        "{}\n\n{}",
        include_str!("../src/assets/developer.txt"),
        library_text(&library)
    );
    assert_eq!(
        message, expected,
        "the developer message must be developer.txt, a blank line, the library text"
    );
    // The cli.py path is in the text, in the three commands.
    let cli = library.join("src").join("cli.py");
    assert!(
        message.contains(&format!("`python3 {} search \"WORDS\"`", cli.display())),
        "the search command must carry the cli.py path: {message}"
    );
    assert!(
        message.contains(&format!("`python3 {} search --path FOLDER`", cli.display())),
        "the folder listing must carry the cli.py path: {message}"
    );
    assert!(
        message.contains(&format!("`python3 {} open ID --query \"WORDS\"`", cli.display())),
        "the open command must carry the cli.py path: {message}"
    );

    // The request carries the same message.
    let mut conversation = Conversation::new_with_exe(&head(), Some(&exe), Some(&library), false, false);
    conversation.push(&Message::User("hello".to_string()));
    let body: Value = serde_json::from_str(conversation.request()).expect("request JSON");
    assert_eq!(
        body["messages"][0]["content"].as_str().expect("developer content"),
        message
    );
}

#[test]
fn a_library_follows_web_when_a_binary_sits_beside_the_exe() {
    let dir = temp_dir("library-with-web");
    let exe = fake_exe(&dir);
    let binary = write_binary(&dir);
    let library = fake_library("library-with-web-folder");

    let message = developer_message(Some(&exe), Some(&library));
    let expected_web = include_str!("../src/assets/web.txt")
        .replace("{DSH_WEB}", &binary.to_string_lossy());
    let expected = format!(
        "{}\n\n{}\n\n{}",
        include_str!("../src/assets/developer.txt"),
        expected_web,
        library_text(&library)
    );
    assert_eq!(
        message, expected,
        "the developer message must be developer.txt, a blank line, the web text, a blank line, the library text"
    );
}

#[test]
fn a_library_path_with_spaces_is_shell_quoted() {
    let base = temp_dir("library-spaced");
    let spaced = base.join("dir with spaces");
    fs::create_dir_all(&spaced).expect("spaced dir");
    let src = spaced.join("src");
    fs::create_dir_all(&src).expect("src dir");
    fs::write(src.join("cli.py"), "# the library CLI\n").expect("write cli.py");

    let message = developer_message(None, Some(&spaced));
    let quoted = format!("'{}'", spaced.join("src").join("cli.py").display());
    assert!(
        message.contains(&format!("`python3 {quoted} search \"WORDS\"`")),
        "the search command must carry the quoted path: {message}"
    );
    assert!(
        message.contains(&format!("`python3 {quoted} search --path FOLDER`")),
        "the folder listing must carry the quoted path: {message}"
    );
    assert!(
        message.contains(&format!("`python3 {quoted} open ID --query \"WORDS\"`")),
        "the open command must carry the quoted path: {message}"
    );
}

#[test]
fn two_requests_of_one_session_share_the_same_prefix() {
    let dir = temp_dir("library-prefix");
    let exe = fake_exe(&dir);
    let library = fake_library("library-prefix-folder");

    let mut conversation = Conversation::new_with_exe(&head(), Some(&exe), Some(&library), false, false);
    conversation.push(&Message::User("first".to_string()));
    let cut = conversation.messages_end();
    let r1 = conversation.request().to_string();
    let r1_again = conversation.request().to_string();
    assert_eq!(r1, r1_again, "two requests on the same state are identical");

    conversation.push(&assistant(Some("reply"), Vec::new()));
    conversation.push(&Message::ToolResult {
        content: "result".to_string(),
        tool_call_id: "call-1".to_string(),
    });
    let r2 = conversation.request().to_string();

    assert!(
        r2.starts_with(&r1[..cut]),
        "the head and the opening messages stay byte-identical between requests"
    );
}

#[test]
fn resumed_session_gives_the_same_bytes() {
    let dir = temp_dir("library-resume");
    let exe = fake_exe(&dir);
    let library = fake_library("library-resume-folder");

    let messages = vec![
        Message::User("first".to_string()),
        assistant(Some("reply"), vec![ToolCall {
            id: "call-1".to_string(),
            name: "bash".to_string(),
            arguments: "{}".to_string(),
        }]),
        Message::ToolResult {
            content: "result".to_string(),
            tool_call_id: "call-1".to_string(),
        },
    ];

    let mut original = Conversation::new_with_exe(&head(), Some(&exe), Some(&library), false, false);
    for message in &messages {
        original.push(message);
    }
    let r_original = original.request().to_string();

    // session/resume replays the logged messages into a fresh conversation.
    let mut resumed = Conversation::new_with_exe(&head(), Some(&exe), Some(&library), false, false);
    for message in &messages {
        resumed.push(message);
    }
    let r_resumed = resumed.request().to_string();

    assert_eq!(r_resumed, r_original, "a resumed session must give the same bytes");
}