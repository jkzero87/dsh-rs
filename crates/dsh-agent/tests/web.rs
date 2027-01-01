//! The web-access text (piece W3 step 2): `src/assets/web.txt` appended
//! after `developer.txt` when a `dsh-web` binary sits beside the running
//! executable. The tests point the text at a directory they control, so
//! the running test executable is never touched.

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

fn assistant(content: Option<&str>, tool_calls: Vec<ToolCall>) -> Message {
    Message::Assistant {
        content: content.map(str::to_string),
        reasoning_content: "reasoning".to_string(),
        tool_calls,
    }
}

#[test]
fn no_binary_keeps_the_request_byte_identical_to_today() {
    let dir = temp_dir("web-no-binary");
    let exe = fake_exe(&dir);
    let message = developer_message(Some(&exe), None);
    assert_eq!(
        message,
        include_str!("../src/assets/developer.txt"),
        "the developer message must stay developer.txt exactly"
    );

    let mut conversation = Conversation::new_with_exe(&head(), Some(&exe), None, false, false);
    conversation.push(&Message::User("hello".to_string()));
    let request = conversation.into_request();
    let body: Value = serde_json::from_str(&request).expect("request JSON");
    assert_eq!(
        body["messages"][0]["content"].as_str().expect("developer content"),
        include_str!("../src/assets/developer.txt")
    );
}

#[test]
fn binary_beside_the_exe_adds_the_web_text() {
    let dir = temp_dir("web-with-binary");
    let exe = fake_exe(&dir);
    let binary = write_binary(&dir);

    let message = developer_message(Some(&exe), None);
    let expected_web = include_str!("../src/assets/web.txt")
        .replace("{DSH_WEB}", &binary.to_string_lossy());
    let expected = format!("{}\n\n{expected_web}", include_str!("../src/assets/developer.txt"));
    assert_eq!(
        message, expected,
        "the developer message must be developer.txt, a blank line, the web text"
    );
    // The absolute path of the binary is in the text.
    assert!(
        message.contains(&binary.to_string_lossy().into_owned()),
        "the absolute path must appear: {message}"
    );

    // The request carries the same message.
    let mut conversation = Conversation::new_with_exe(&head(), Some(&exe), None, false, false);
    conversation.push(&Message::User("hello".to_string()));
    let body: Value = serde_json::from_str(conversation.request()).expect("request JSON");
    assert_eq!(
        body["messages"][0]["content"].as_str().expect("developer content"),
        message
    );
}

#[test]
fn binary_with_spaces_is_shell_quoted() {
    let base = temp_dir("web-spaced");
    let spaced = base.join("dir with spaces");
    fs::create_dir_all(&spaced).expect("spaced dir");
    let exe = spaced.join("dsh-rs");
    fs::write(&exe, "#!/bin/sh\n").expect("write exe stub");
    let binary = spaced.join("dsh-web");
    fs::write(&binary, "#!/bin/sh\n").expect("write dsh-web stub");

    let message = developer_message(Some(&exe), None);
    let quoted = format!("'{}'", binary.display());
    assert!(
        message.contains(&format!("`{quoted} search \"QUERY\" --zh \"中文查询\"`")),
        "the path must be shell-quoted: {message}"
    );
    assert!(
        message.contains(&format!("`{quoted} fetch URL --query \"WHAT YOU NEED\"`")),
        "both commands must carry the quoted path: {message}"
    );
}

#[test]
fn two_requests_of_one_session_share_the_same_prefix() {
    let dir = temp_dir("web-prefix");
    let exe = fake_exe(&dir);
    write_binary(&dir);

    let mut conversation = Conversation::new_with_exe(&head(), Some(&exe), None, false, false);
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
    let dir = temp_dir("web-resume");
    let exe = fake_exe(&dir);
    write_binary(&dir);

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

    let mut original = Conversation::new_with_exe(&head(), Some(&exe), None, false, false);
    for message in &messages {
        original.push(message);
    }
    let r_original = original.request().to_string();

    // session/resume replays the logged messages into a fresh conversation.
    let mut resumed = Conversation::new_with_exe(&head(), Some(&exe), None, false, false);
    for message in &messages {
        resumed.push(message);
    }
    let r_resumed = resumed.request().to_string();

    assert_eq!(r_resumed, r_original, "a resumed session must give the same bytes");
}
