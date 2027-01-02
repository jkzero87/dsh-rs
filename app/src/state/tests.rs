//! Tests of the conversation state machine: NDJSON frames in, items out.
use super::*;
use serde_json::json;

fn env(ty: &str, data: Value) -> Value {
    json!({ "type": ty, "seq": 1, "time": "2026-12-18T00:00:00Z", "data": data })
}

/// One feed item. Deltas are not `AppMsg`s — production code calls
/// `apply_delta` directly; the test interleaves both kinds.
enum Feed {
    Msg(AppMsg),
    Delta(u64, String, String),
}

fn feed(state: &mut ChatState, msgs: Vec<Feed>) {
    for msg in msgs {
        match msg {
            Feed::Delta(step, kind, text) => {
                state.apply_delta(step, &kind, &text, Instant::now());
            }
            Feed::Msg(msg) => {
                state.apply(msg);
            }
        }
    }
}

fn summarize(items: &[Item]) -> Vec<(ItemKind, String)> {
    items
        .iter()
        .map(|i| (i.kind, i.text.clone()))
        .collect()
}

/// A session with no conversation has nothing to compact; a user
/// message, an assistant text, reasoning or a tool call makes it have
/// messages. A notice alone is not a conversation.
#[test]
fn has_messages_tracks_the_conversation() {
    let mut st = ChatState::new("");
    assert!(!st.has_messages(), "a fresh state has no messages");
    // A notice alone is not a conversation.
    st.push_notice("Nothing to compact yet".to_string());
    assert!(!st.has_messages(), "a notice is not a message");
    // A user message is.
    st.apply(AppMsg::Event(env(
        "user/message",
        json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
            { "type": "text", "text": "hi" }
        ] }),
    )));
    assert!(st.has_messages(), "a user message is a message");
}

/// "Go back" task: two turns folded from events, then an item inserted
/// between them (a file-changes card lands mid-list); `turn_of_item`
/// still answers 1 and 2.
#[test]
fn turn_of_item_survives_an_item_inserted_between_turns() {
    let mut st = ChatState::new("");
    feed(
        &mut st,
        vec![
            Feed::Msg(AppMsg::Event(env(
                "turn/start",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "user/message",
                json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                    { "type": "text", "text": "one" }
                ] }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "turn/start",
                json!({ "turn": 2 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "user/message",
                json!({ "turn": 2, "step": 1, "source": { "kind": "user" }, "content": [
                    { "type": "text", "text": "two" }
                ] }),
            ))),
        ],
    );
    let first = st
        .items
        .iter()
        .position(|i| i.kind == ItemKind::User)
        .unwrap();
    let second = st
        .items
        .iter()
        .rposition(|i| i.kind == ItemKind::User)
        .unwrap();
    // An item inserted between the two turns, like the file-changes
    // card piece 11 lands after its turn.
    st.items.insert(
        second,
        Item {
            kind: ItemKind::FileChanges,
            text: String::new(),
            tool: None,
            open: false,
            approval: None,
            changes: None,
            time: None,
        },
    );
    let second = st
        .items
        .iter()
        .rposition(|i| i.kind == ItemKind::User)
        .unwrap();
    assert_eq!(st.turn_of_item(first), Some(1));
    assert_eq!(st.turn_of_item(second), Some(2));
    // A row that is not a user bubble has no turn.
    assert_eq!(st.turn_of_item(first + 1), None);
}

/// push_notice appends one muted line and reports the appended change.
#[test]
fn push_notice_appends_one_muted_line() {
    let mut st = ChatState::new("");
    let ch = st.push_notice("Compacted: 92,300 → 21,400 tokens".to_string());
    assert_eq!(ch.appended, 1, "push_notice appends one item");
    assert_eq!(st.items.len(), 1);
    assert_eq!(st.items[0].kind, ItemKind::Notice);
    assert_eq!(st.items[0].text, "Compacted: 92,300 → 21,400 tokens");
}

/// The same turn as the wire would send it, with and without deltas.
fn turn_with_deltas() -> Vec<Feed> {
    vec![
        Feed::Msg(AppMsg::Status("running".into())),
        Feed::Msg(AppMsg::Event(env(
            "turn/start",
            json!({ "turn": 1 }),
        ))),
        Feed::Msg(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 1 }),
        ))),
        Feed::Msg(AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                { "type": "text", "text": "hi" }
            ] }),
        ))),
        Feed::Delta(1, "reasoning".into(), "Think".into()),
        Feed::Delta(1, "reasoning".into(), "ing...".into()),
        Feed::Delta(1, "text".into(), "Hello, ".into()),
        Feed::Delta(1, "text".into(), "world!".into()),
        Feed::Msg(AppMsg::Event(env(
            "assistant/message",
            json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                { "type": "reasoning", "text": "Thinking..." },
                { "type": "text", "text": "Hello, world!" }
            ] } }),
        ))),
        Feed::Msg(AppMsg::Event(env("step/end", json!({ "turn": 1, "step": 1 })))),
        Feed::Msg(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        ))),
        Feed::Msg(AppMsg::Status("idle".into())),
    ]
}

fn turn_without_deltas() -> Vec<Feed> {
    vec![
        Feed::Msg(AppMsg::Status("running".into())),
        Feed::Msg(AppMsg::Event(env(
            "turn/start",
            json!({ "turn": 1 }),
        ))),
        Feed::Msg(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 1 }),
        ))),
        Feed::Msg(AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                { "type": "text", "text": "hi" }
            ] }),
        ))),
        Feed::Msg(AppMsg::Event(env(
            "assistant/message",
            json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                { "type": "reasoning", "text": "Thinking..." },
                { "type": "text", "text": "Hello, world!" }
            ] } }),
        ))),
        Feed::Msg(AppMsg::Event(env("step/end", json!({ "turn": 1, "step": 1 })))),
        Feed::Msg(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        ))),
        Feed::Msg(AppMsg::Status("idle".into())),
    ]
}

#[test]
fn deltas_match_no_deltas() {
    let mut on = ChatState::new("");
    let mut off = ChatState::new("");
    feed(&mut on, turn_with_deltas());
    feed(&mut off, turn_without_deltas());
    assert_eq!(summarize(&on.items), summarize(&off.items));
    assert_eq!(on.items.len(), 3);
    assert_eq!(on.items[0].kind, ItemKind::User);
    assert_eq!(on.items[1].kind, ItemKind::Reasoning);
    assert_eq!(on.items[1].text, "Thinking...");
    assert_eq!(on.items[2].kind, ItemKind::AssistantText);
    assert_eq!(on.items[2].text, "Hello, world!");
    assert_eq!(on.status, Status::Idle);
}

/// Piece 10 step 4b: opening a sidebar row folds the stored log. The
/// log arrives as complete events — no deltas — across several turns,
/// tools included; the transcript must come out in wire order with each
/// turn's items in place.
#[test]
fn old_log_folds_in_wire_order() {
    let mut st = ChatState::new("");
    feed(
        &mut st,
        vec![
            // Turn 1: a plain exchange.
            Feed::Msg(AppMsg::Event(env(
                "turn/start",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "step/start",
                json!({ "turn": 1, "step": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "user/message",
                json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                    { "type": "text", "text": "hi" }
                ] }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "assistant/message",
                json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                    { "type": "text", "text": "Hello!" }
                ] } }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "step/end",
                json!({ "turn": 1, "step": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "turn/end",
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ))),
            // Turn 2: a tool turn.
            Feed::Msg(AppMsg::Event(env(
                "turn/start",
                json!({ "turn": 2 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "step/start",
                json!({ "turn": 2, "step": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "user/message",
                json!({ "turn": 2, "step": 1, "source": { "kind": "user" }, "content": [
                    { "type": "text", "text": "run ls" }
                ] }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "tool/call",
                json!({ "turn": 2, "step": 1, "callId": "c1", "name": "bash",
                        "arguments": { "command": "ls", "description": "list files" } }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "tool/result",
                json!({ "turn": 2, "step": 1, "message": {
                    "role": "tool", "toolCallId": "c1", "isError": false,
                    "content": [ { "type": "text", "text": "PLAN.md" } ]
                } }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "assistant/message",
                json!({ "turn": 2, "step": 1, "message": { "role": "assistant", "content": [
                    { "type": "text", "text": "Done." }
                ] } }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "step/end",
                json!({ "turn": 2, "step": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "turn/end",
                json!({ "turn": 2, "reason": { "kind": "completed" } }),
            ))),
        ],
    );
    let kinds: Vec<ItemKind> = st.items.iter().map(|i| i.kind).collect();
    assert_eq!(
        kinds,
        vec![
            ItemKind::User,          // hi
            ItemKind::AssistantText, // Hello!
            ItemKind::User,          // run ls
            ItemKind::ToolCall,      // bash ls
            ItemKind::AssistantText, // Done.
        ],
        "the log did not fold in wire order: {:?}",
        summarize(&st.items)
    );
    // The tool row carries the call and its result in one item.
    let tool = st.items[3].tool.as_ref().expect("the tool row");
    assert_eq!(tool.name, "bash");
    assert_eq!(tool.args, "list files");
    assert_eq!(tool.status, ToolStatus::Ok);
    // Text lands where the wire put it.
    assert_eq!(st.items[1].text, "Hello!");
    assert_eq!(st.items[4].text, "Done.");
}

/// File panel part 1: the row knows its file — a `read` call with a
/// relative path and offset 40 gives the full path (joined to the
/// session's folder) and 40; a `bash` call gives `None`.
#[test]
fn tool_call_file_joins_the_folder_and_keeps_the_offset() {
    let mut st = ChatState::new("/home/jk/work");
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "c1", "name": "read",
                "arguments": { "file_path": "src/main.rs", "offset": 40 } }),
    )));
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "c2", "name": "bash",
                "arguments": { "command": "ls" } }),
    )));
    let read = st.items[0].tool.as_ref().expect("the read row");
    assert_eq!(
        read.file,
        Some(("/home/jk/work/src/main.rs".to_string(), 40usize)),
        "a read with a relative path and offset gives the full path and 40"
    );
    let bash = st.items[1].tool.as_ref().expect("the bash row");
    assert_eq!(bash.file, None, "a bash call names no file");
}

#[test]
fn reset_clears_partial_text() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "step/start",
        json!({ "turn": 1, "step": 1 }),
    )));
    st.apply_delta(1, "text", "abc", Instant::now());
    let (ch, effect) = st.apply_delta(1, "reset", "", Instant::now());
    assert!(matches!(effect, DeltaEffect::Reset { .. }));
    assert_eq!(ch.cleared.len(), 1);
    assert_eq!(st.items[0].text, "");
    st.apply_delta(1, "text", "xyz", Instant::now());
    st.apply(AppMsg::Event(env(
        "assistant/message",
        json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
            { "type": "text", "text": "xyz" }
        ] } }),
    )));
    assert_eq!(st.items.len(), 1);
    assert_eq!(st.items[0].text, "xyz");
}

#[test]
fn interrupt_mid_text_keeps_partial() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "step/start",
        json!({ "turn": 1, "step": 1 }),
    )));
    st.apply_delta(1, "text", "part", Instant::now());
    // The server logs the interrupted reply with what was streamed.
    st.apply(AppMsg::Event(env(
        "assistant/message",
        json!({ "turn": 1, "step": 1, "interrupted": true, "message": {
            "role": "assistant",
            "content": [ { "type": "text", "text": "part" } ]
        } }),
    )));
    // The wire logs `session/interrupt` as an `aborted` turn/end
    // (session_log.rs `turn_end`), which now appends a muted "stopped"
    // row after the partial reply.
    st.apply(AppMsg::Event(env(
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "aborted" } }),
    )));
    st.apply(AppMsg::Status("idle".into()));
    assert_eq!(st.items.len(), 2);
    assert_eq!(st.items[0].kind, ItemKind::AssistantText);
    assert_eq!(st.items[0].text, "part");
    assert_eq!(st.items[1].kind, ItemKind::Notice);
    assert_eq!(st.items[1].text, "stopped");
    assert_eq!(st.status, Status::Idle);
}

#[test]
fn tool_result_status() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                "arguments": { "command": "ls" } }),
    )));
    assert_eq!(st.items.len(), 1);
    let tool = st.items[0].tool.as_ref().unwrap();
    assert_eq!(tool.name, "bash");
    // A bash call with no `description` shows the name alone; the raw
    // arguments JSON is never rendered (dedicated coverage below).
    assert_eq!(tool.args, "");
    assert_eq!(tool.status, ToolStatus::Running);
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 1, "message": {
            "role": "tool", "toolCallId": "c1", "isError": true,
            "content": [ { "type": "text", "text": "boom" } ]
        } }),
    )));
    assert_eq!(st.items[0].tool.as_ref().unwrap().status, ToolStatus::Error);

    // A successful call, matched by callId across steps.
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 2, "callId": "c2", "name": "read",
                "arguments": { "path": "PLAN.md" } }),
    )));
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 2, "message": {
            "role": "tool", "toolCallId": "c2", "isError": false, "content": []
        } }),
    )));
    assert_eq!(st.items[1].tool.as_ref().unwrap().status, ToolStatus::Ok);
}

#[test]
fn bash_result_notes_for_exit_codes_and_signals() {
    let mut st = ChatState::new("");

    // exit 0: dsh renders no marker, the row stays a plain ✓.
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "b0", "name": "bash",
                "arguments": { "command": "true" } }),
    )));
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 1, "message": {
            "role": "tool", "toolCallId": "b0", "isError": false,
            "content": [ { "type": "text", "text": "(no output)" } ]
        } }),
    )));
    assert_eq!(st.items[0].tool.as_ref().unwrap().status, ToolStatus::Ok);
    assert_eq!(st.items[0].tool.as_ref().unwrap().result_note, None);

    // exit 1: dsh keeps a ran call out of isError and ends the text
    // with `[exit code: 1]`; the row reads the note.
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "b1", "name": "bash",
                "arguments": { "command": "false" } }),
    )));
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 1, "message": {
            "role": "tool", "toolCallId": "b1", "isError": false,
            "content": [ { "type": "text", "text": "boom\n[exit code: 1]" } ]
        } }),
    )));
    assert_eq!(st.items[1].tool.as_ref().unwrap().status, ToolStatus::Ok);
    assert_eq!(
        st.items[1].tool.as_ref().unwrap().result_note.as_deref(),
        Some("exit 1")
    );

    // killed: the signal marker reads as its note.
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "b2", "name": "bash",
                "arguments": { "command": "sleep 30" } }),
    )));
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 1, "message": {
            "role": "tool", "toolCallId": "b2", "isError": false,
            "content": [ { "type": "text", "text": "out\n[killed by signal: KILL]" } ]
        } }),
    )));
    assert_eq!(st.items[2].tool.as_ref().unwrap().status, ToolStatus::Ok);
    assert_eq!(
        st.items[2].tool.as_ref().unwrap().result_note.as_deref(),
        Some("killed by signal KILL")
    );

    // A non-bash tool never gets a note, marker-like text or not.
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "r0", "name": "read",
                "arguments": { "path": "PLAN.md" } }),
    )));
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 1, "message": {
            "role": "tool", "toolCallId": "r0", "isError": false,
            "content": [ { "type": "text", "text": "[exit code: 1]" } ]
        } }),
    )));
    assert_eq!(st.items[3].tool.as_ref().unwrap().result_note, None);
}

#[test]
fn tool_call_blocks_do_not_duplicate_tool_rows() {
    // assistant/message carries the tool-call blocks; the tool/call
    // event owns the row. Only one row may exist per call.
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "assistant/message",
        json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
            { "type": "text", "text": "let me look" },
            { "type": "tool-call", "id": "c1", "name": "read", "arguments": {} }
        ] } }),
    )));
    assert_eq!(st.items.len(), 1);
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "c1", "name": "read", "arguments": {} }),
    )));
    assert_eq!(st.items.len(), 2);
    assert_eq!(st.items[1].kind, ItemKind::ToolCall);
}

#[test]
fn user_message_and_turn_error_notice() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "user/message",
        json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
            { "type": "text", "text": "Read PLAN.md" }
        ] }),
    )));
    assert_eq!(st.items[0].kind, ItemKind::User);
    assert_eq!(st.items[0].text, "Read PLAN.md");
    st.apply(AppMsg::Event(env(
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "error" } }),
    )));
    assert_eq!(st.items[1].kind, ItemKind::Notice);
    assert!(st.items[1].text.contains("error"));
}

#[test]
fn internal_user_kinds_never_become_bubbles() {
    // Fix 1 (Juan 2026-12-18): dsh marks injected context with
    // producer kinds on `source`; the window shows only kind "user".
    let mut st = ChatState::new("");
    for kind in [
        "agent-instructions",
        "runtime-context",
        "time-context",
        "user-approval",
    ] {
        st.apply(AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": kind }, "content": [
                { "type": "text", "text": format!("internal {kind}") }
            ] }),
        )));
    }
    // A user message without a source field hides too.
    st.apply(AppMsg::Event(env(
        "user/message",
        json!({ "turn": 1, "step": 1, "content": [
            { "type": "text", "text": "no source" }
        ] }),
    )));
    assert!(st.items.is_empty(), "internal kinds leaked into items");
    // What the window typed still shows.
    st.apply(AppMsg::Event(env(
        "user/message",
        json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
            { "type": "text", "text": "the real prompt" }
        ] }),
    )));
    assert_eq!(st.items.len(), 1);
    assert_eq!(st.items[0].kind, ItemKind::User);
    assert_eq!(st.items[0].text, "the real prompt");
}

#[test]
fn tool_arg_summaries() {
    // The wire sends `arguments` as a JSON *string*; each tool gets a
    // human one-liner, never raw JSON (Juan 2026-12-18).
    let cwd = "/home/jkzero/dsh-rs";
    let mut st = ChatState::new(cwd);
    let call = |id: &str, name: &str, arguments: &str| {
        AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": id, "name": name,
                    "arguments": arguments }),
        ))
    };
    // bash shows its description.
    st.apply(call("a", "bash", "{\"command\":\"ls\",\"description\":\"list files\"}"));
    assert_eq!(st.items[0].tool.as_ref().unwrap().args, "list files");
    // read/edit/write show file_path relative to the session folder.
    st.apply(call(
        "b",
        "read",
        "{\"file_path\":\"/home/jkzero/dsh-rs/app/src/main.rs\"}",
    ));
    assert_eq!(st.items[1].tool.as_ref().unwrap().args, "app/src/main.rs");
    // A path outside the folder stays as given.
    st.apply(call("c", "write", "{\"file_path\":\"/etc/hosts\"}"));
    assert_eq!(st.items[2].tool.as_ref().unwrap().args, "/etc/hosts");
    // grep/glob show the pattern and the path.
    st.apply(call(
        "d",
        "grep",
        "{\"pattern\":\"fn main\",\"path\":\"src\"}",
    ));
    assert_eq!(st.items[3].tool.as_ref().unwrap().args, "fn main in src");
    // An unknown tool shows the first short string value; a long value is
    // skipped regardless of key order.
    st.apply(call(
        "e",
        "frobnicate",
        "{\"zz\":\"a value far longer than the sixty character limit so it is skipped over\",\"ab\":\"target.rs\"}",
    ));
    assert_eq!(st.items[4].tool.as_ref().unwrap().args, "target.rs");
    // Unparseable arguments show the name alone.
    st.apply(call("f", "bash", "{not json"));
    assert_eq!(st.items[5].tool.as_ref().unwrap().args, "");
    assert_eq!(st.items[5].tool.as_ref().unwrap().name, "bash");
}

#[test]
fn turn_end_reason_lines() {
    // Each non-completed turn/end appends one muted row (Juan 2026-12-18).
    let mut st = ChatState::new("");
    let end = |kind: &str| {
        AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": kind } }),
        ))
    };
    // completed shows nothing: the finished reply is visible.
    st.apply(end("completed"));
    assert_eq!(st.items.len(), 0);
    st.apply(end("aborted"));
    assert_eq!(st.items[0].kind, ItemKind::Notice);
    assert_eq!(st.items[0].text, "stopped");
    st.apply(end("max-tokens"));
    assert_eq!(
        st.items[1].text,
        "The reply was cut at its token limit. Write \"continue\" to go on."
    );
    st.apply(end("step-limit"));
    assert_eq!(
        st.items[2].text,
        "Stopped at the step limit. Write \"continue\" to go on."
    );
    // error carries its message.
    st.apply(AppMsg::Event(env(
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "error",
            "error": { "message": "boom", "code": "UNKNOWN" } } }),
    )));
    assert_eq!(st.items[3].text, "error: boom");
}

#[test]
fn compaction_status_bracket() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Status("running".into()));
    st.apply(AppMsg::Event(env("compaction/start", json!({ "turn": 1 }))));
    assert_eq!(st.status, Status::Compacting);
    st.apply(AppMsg::Event(env("compaction/end", json!({ "turn": 1 }))));
    // The turn is still active: back to running, not idle.
    assert_eq!(st.status, Status::Running);
    st.apply(AppMsg::Status("idle".into()));
    assert_eq!(st.status, Status::Idle);
}

/// Sidebar task step 4 (Juan's screenshot): a session opened from the
/// sidebar folds its log — events only, no wire `status` messages — and
/// a finished session showed "running" in the footer. The cause: a
/// compaction inside the turn sets Running at `compaction/end` (the
/// turn is active), and `turn/end` closed the turn but never closed the
/// status. A log with a compaction and a completed turn must leave the
/// session idle.
#[test]
fn a_folded_log_with_compaction_and_a_closed_turn_is_idle() {
    let mut st = ChatState::new("");
    feed(
        &mut st,
        vec![
            Feed::Msg(AppMsg::Event(env(
                "turn/start",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "user/message",
                json!({ "turn": 1, "step": 1, "source": { "kind": "user" },
                    "content": [ { "type": "text", "text": "hi" } ] }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "compaction/start",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "compaction/end",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "turn/end",
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ))),
        ],
    );
    assert_eq!(
        st.status,
        Status::Idle,
        "a loaded session with a closed turn is idle, not running"
    );
    assert!(!st.turn_active);
}

/// The same log without the compaction: a completed turn was already
/// idle (nothing set Running), and stays idle — the fix changes no
/// other outcome.
#[test]
fn a_folded_completed_turn_without_compaction_is_idle() {
    let mut st = ChatState::new("");
    feed(
        &mut st,
        vec![
            Feed::Msg(AppMsg::Event(env(
                "turn/start",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "turn/end",
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ))),
        ],
    );
    assert_eq!(st.status, Status::Idle);
}

/// A turn left open in a folded log stays running: the session really
/// is mid-turn (the window was closed on it), so the footer says
/// "running" until a `turn/end` arrives.
#[test]
fn a_folded_log_with_an_open_turn_is_running() {
    let mut st = ChatState::new("");
    feed(
        &mut st,
        vec![
            Feed::Msg(AppMsg::Event(env(
                "turn/start",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "compaction/start",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "compaction/end",
                json!({ "turn": 1 }),
            ))),
        ],
    );
    assert_eq!(st.status, Status::Running);
    assert!(st.turn_active);
}

#[test]
fn died_sets_error_and_idle() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Status("running".into()));
    st.apply(AppMsg::Died {
        reason: "the server closed the connection".into(),
    });
    assert!(st.error.is_some());
    assert_eq!(st.status, Status::Idle);
}

#[test]
fn changes_track_appends_and_finalization() {
    let mut st = ChatState::new("");
    let (ch, effect) = st.apply_delta(1, "text", "a", Instant::now());
    assert_eq!(ch.appended, 1);
    assert!(matches!(effect, DeltaEffect::Text { created: true, .. }));
    let (ch, effect) = st.apply_delta(1, "text", "b", Instant::now());
    assert_eq!(ch.appended, 0);
    assert!(matches!(effect, DeltaEffect::Text { created: false, .. }));
    // Finalization replaces the partial in place: no new item.
    let ch2 = st.apply(AppMsg::Event(env(
        "assistant/message",
        json!({ "turn": 1, "step": 1, "message": { "role": "assistant",
            "content": [ { "type": "text", "text": "ab" } ] } }),
    )));
    assert_eq!(ch2.appended, 0);
    assert_eq!(ch2.finalized, vec![0]);
    assert_eq!(st.items[0].text, "ab");
}

// ------------------------------------------------------------------
// Approval cards (piece 10 step 3)
// ------------------------------------------------------------------

fn approval_request(id: i64) -> AppMsg {
    AppMsg::ApprovalRequest {
        id,
        params: json!({
            "sessionId": "s1",
            "toolName": "write",
            "callId": "call-write",
            "reason": "escalate sandbox to danger-full-access: the test needs a file",
            "target": "/tmp/outside.txt",
            "mode": "danger-full-access",
            "justification": "the test needs a file outside the workspace",
            "rule": "defer.escalation-outside-home",
            "cwd": "/home/jk/work",
        }),
    }
}

/// An `approval/request` for an arbitrary tool, carrying the call's
/// arguments the way the server sends them since piece 10 step 3.
fn approval_request_args(id: i64, tool: &str, arguments: Value) -> AppMsg {
    AppMsg::ApprovalRequest {
        id,
        params: json!({
            "sessionId": "s1",
            "toolName": tool,
            "callId": format!("call-{id}"),
            "reason": "escalate sandbox to danger-full-access: the test needs a file",
            "target": "/tmp/outside.txt",
            "mode": "danger-full-access",
            "justification": "the test needs a file outside the workspace",
            "rule": "defer.sensitive-path",
            "cwd": "/home/jk/work",
            "arguments": arguments,
        }),
    }
}

fn approval_of(st: &ChatState, idx: usize) -> &ApprovalInfo {
    st.items[idx]
        .approval
        .as_ref()
        .expect("approval card")
}

#[test]
fn approval_request_builds_a_pending_card_and_allow_answers_it() {
    let mut st = ChatState::new("/home/jk/work");
    let ch = st.apply(approval_request(7));
    assert_eq!(ch.appended, 1);
    assert!(ch.approval_shown);
    assert_eq!(st.items.len(), 1);
    assert_eq!(st.items[0].kind, ItemKind::Approval);
    let card = approval_of(&st, 0);
    assert_eq!(card.request_id, 7);
    assert_eq!(card.tool, "write");
    assert_eq!(card.target, "/tmp/outside.txt");
    assert_eq!(card.access, "outside the sandbox");
    assert_eq!(
        card.justification,
        "the test needs a file outside the workspace"
    );
    assert_eq!(card.rule, "defer.escalation-outside-home");
    assert_eq!(card.folder, "/home/jk/work");
    assert_eq!(card.status, ApprovalStatus::Pending);
    assert!(st.waiting_for_approval());

    // The answer moves the card out of Pending; a second answer does
    // nothing (the UI also guards, and the client guards on the wire).
    assert!(st.answer_approval(7, true));
    assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Allowed);
    assert!(!st.answer_approval(7, false));
    assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Allowed);
    assert!(!st.waiting_for_approval());
}

#[test]
fn deny_answers_the_card_as_denied() {
    let mut st = ChatState::new("");
    st.apply(approval_request(7));
    assert!(st.answer_approval(7, false));
    assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Denied);
    assert!(!st.waiting_for_approval());
}

/// The turn grant ("Allow for this task"): the card may offer the third
/// button only when the request carries `canGrantTurn: true`. An old
/// server sends no such field, and a card without it keeps two buttons.
#[test]
fn the_card_offers_the_turn_grant_only_when_the_request_says_so() {
    let mut st = ChatState::new("");
    st.apply(approval_request(7));
    assert!(
        !approval_of(&st, 0).can_grant_turn,
        "a request without the field gets no grant button"
    );
    let mut st = ChatState::new("");
    st.apply(AppMsg::ApprovalRequest {
        id: 7,
        params: json!({
            "sessionId": "s1",
            "toolName": "bash",
            "callId": "call-1",
            "reason": "escalate sandbox to danger-full-access: the target is an unresolved variable",
            "target": "ls $GRANT_VAR",
            "mode": "danger-full-access",
            "justification": "the test needs the listing",
            "rule": "defer.escalation-target-unknown",
            "cwd": "/home/jk/work",
            "canGrantTurn": true,
        }),
    });
    assert!(
        approval_of(&st, 0).can_grant_turn,
        "a request with canGrantTurn gets the grant button"
    );
}

/// An `approval/request` carrying a `warning` in params, the way the
/// server sends it when the command changes the driver or the kernel.
fn approval_request_warning(id: i64, warning: Value) -> AppMsg {
    AppMsg::ApprovalRequest {
        id,
        params: json!({
            "sessionId": "s1",
            "toolName": "bash",
            "callId": format!("call-{id}"),
            "reason": "the command changes the kernel or the driver",
            "target": "sudo make -C /lib/modules/build",
            "mode": "danger-full-access",
            "justification": "the install needs the new kernel",
            "rule": "defer.kernel-change",
            "cwd": "/home/jk/work",
            "warning": warning,
        }),
    }
}

/// The red warning on the card: the request's `warning` lands on it
/// escaped like the target; empty or absent reads None.
#[test]
fn the_card_warning_is_escaped_like_the_target_and_none_when_empty_or_absent() {
    // Present: the warning text, escaped like the target — a bidi
    // override shows up as \u{202e}, never as the mark itself.
    let mut st = ChatState::new("");
    st.apply(approval_request_warning(
        7,
        json!("This changes the kernel.\u{202e} The NVIDIA driver must be built again for it."),
    ));
    assert_eq!(
        approval_of(&st, 0).warning.as_deref(),
        Some("This changes the kernel.\\u{202e} The NVIDIA driver must be built again for it."),
        "the warning is escaped like the target"
    );

    // Empty: None, the way an empty agent is None.
    let mut st = ChatState::new("");
    st.apply(approval_request_warning(7, json!("")));
    assert_eq!(
        approval_of(&st, 0).warning,
        None,
        "an empty warning is None"
    );

    // Absent: None — an old server sends no such field.
    let mut st = ChatState::new("");
    st.apply(approval_request(7));
    assert_eq!(approval_of(&st, 0).warning, None, "an absent warning is None");
}

/// The turn grant's counter: one `approval/decided` with decidedBy
/// `turn-grant` per covered call; the user's own decisions — the answer
/// that created the grant, a rejection — do not count. `turn/end` drops
/// the grant and the count with it, the way the engine drops the grant.
#[test]
fn the_turn_grant_counter_follows_covered_calls_and_dies_with_the_turn() {
    let mut st = ChatState::new("");
    st.turn_grant_active = true;
    st.turn_grant_commands = 0;
    st.apply(AppMsg::Event(env(
        "approval/decided",
        json!({ "id": 1, "toolName": "bash", "callId": "call-1", "outcome": "allowed-once", "decidedBy": "turn-grant" }),
    )));
    st.apply(AppMsg::Event(env(
        "approval/decided",
        json!({ "id": 2, "toolName": "bash", "callId": "call-2", "outcome": "allowed-once", "decidedBy": "turn-grant" }),
    )));
    // The creating answer and any other decision are the user's: no count.
    st.apply(AppMsg::Event(env(
        "approval/decided",
        json!({ "id": 0, "toolName": "bash", "callId": "call-0", "outcome": "allowed-once", "decidedBy": "user" }),
    )));
    assert_eq!(st.turn_grant_commands, 2, "only covered calls count");
    // The turn ends: the engine drops the grant, and the line goes too.
    st.apply(AppMsg::Event(env(
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "completed" } }),
    )));
    assert!(!st.turn_grant_active, "turn/end drops the grant");
    assert_eq!(st.turn_grant_commands, 0, "turn/end drops the count");
}

#[test]
fn two_consecutive_requests_make_two_cards() {
    let mut st = ChatState::new("");
    let ch1 = st.apply(approval_request(7));
    let ch2 = st.apply(approval_request(8));
    assert_eq!(ch1.appended, 1);
    assert_eq!(ch2.appended, 1);
    assert_eq!(st.items.len(), 2);
    assert!(st.waiting_for_approval());
    // Answering the first leaves the second pending.
    assert!(st.answer_approval(7, true));
    assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Allowed);
    assert_eq!(approval_of(&st, 1).status, ApprovalStatus::Pending);
    assert!(st.waiting_for_approval());
    // A duplicated request frame for a known id changes nothing.
    let ch3 = st.apply(approval_request(7));
    assert_eq!(ch3.appended, 0);
    assert!(!ch3.approval_shown);
    assert_eq!(st.items.len(), 2);
}

#[test]
fn approval_card_details_come_from_the_arguments() {
    // edit: the old and the new text, in that order.
    let mut st = ChatState::new("");
    st.apply(approval_request_args(
        7,
        "edit",
        json!({
            "file_path": "/home/jk/work/notes.txt",
            "old_string": "first line\nsecond line",
            "new_string": "first line\nsecond line, changed",
        }),
    ));
    let card = approval_of(&st, 0);
    let labels: Vec<&str> = card.details.iter().map(|d| d.label.as_str()).collect();
    assert_eq!(labels, ["Old text", "New text"]);
    assert_eq!(card.details[0].text, "first line\nsecond line");
    assert_eq!(card.details[1].text, "first line\nsecond line, changed");

    // write: the content.
    let mut st = ChatState::new("");
    st.apply(approval_request_args(
        7,
        "write",
        json!({"file_path": "/tmp/outside.txt", "content": "TEST=1"}),
    ));
    let card = approval_of(&st, 0);
    assert_eq!(card.details.len(), 1);
    assert_eq!(card.details[0].label, "Content");
    assert_eq!(card.details[0].text, "TEST=1");

    // Control characters in the arguments are escaped like the target:
    // they can never move the cursor or hide text on the card.
    let mut st = ChatState::new("");
    st.apply(approval_request_args(
        7,
        "write",
        json!({"content": "secret\u{1b}[31m"}),
    ));
    assert_eq!(approval_of(&st, 0).details[0].text, "secret\\x1b[31m");

    // bash: no details — the command already rides the target.
    let mut st = ChatState::new("");
    st.apply(approval_request_args(
        7,
        "bash",
        json!({"command": "cat /tmp/outside.txt"}),
    ));
    assert!(approval_of(&st, 0).details.is_empty());

    // A request without arguments (a server from before this piece)
    // makes no details.
    let mut st = ChatState::new("");
    st.apply(approval_request(7));
    assert!(approval_of(&st, 0).details.is_empty());
}

#[test]
fn approval_card_details_cap_at_eight_lines() {
    // Twelve lines: the first eight, then the dropped-count tail.
    let content = (1..=12)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut st = ChatState::new("");
    st.apply(approval_request_args(7, "write", json!({"content": content})));
    let expected = (1..=8)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        approval_of(&st, 0).details[0].text,
        format!("{expected}\n… 4 more lines")
    );

    // Exactly eight lines: no tail.
    let content = (1..=8)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut st = ChatState::new("");
    st.apply(approval_request_args(8, "write", json!({"content": content})));
    assert_eq!(approval_of(&st, 0).details[0].text, content);
}

#[test]
fn every_defer_rule_in_dsh_guard_has_a_sentence() {
    // The rules the judge can return, straight from dsh-guard's source:
    // every "defer...." string literal in the crate. A rule added there
    // without a sentence here fails this test.
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/dsh-guard/src");
    fn collect(dir: &std::path::Path, rules: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, rules);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                // Pull out every "defer...." literal, in order.
                let mut rest = text.as_str();
                while let Some(start) = rest.find("\"defer.") {
                    rest = &rest[start + 1..];
                    let Some(end) = rest.find('"') else { break };
                    let rule = &rest[..end];
                    if !rules.iter().any(|r| r == rule) {
                        rules.push(rule.to_string());
                    }
                    rest = &rest[end..];
                }
            }
        }
    }
    let mut rules = Vec::new();
    collect(&src, &mut rules);
    assert!(
        !rules.is_empty(),
        "no defer rules found under {}",
        src.display()
    );
    for rule in &rules {
        assert!(
            defer_sentence(rule).is_some(),
            "dsh-guard rule {rule} has no sentence"
        );
    }
    // A rule this client does not know has no sentence: the card shows
    // its raw name instead.
    assert!(defer_sentence("defer.made-up").is_none());
}

#[test]
fn end_of_turn_cancels_a_pending_card() {
    let mut st = ChatState::new("");
    st.apply(approval_request(7));
    assert!(st.waiting_for_approval());
    // An interrupt ends the turn as `aborted` (session_log.rs).
    let ch = st.apply(AppMsg::Event(env(
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "aborted" } }),
    )));
    assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Cancelled);
    assert!(!st.waiting_for_approval());
    assert!(ch.approvals_changed.contains(&0));
    // A cancelled card can no longer be answered.
    assert!(!st.answer_approval(7, true));
    assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Cancelled);
}

#[test]
fn server_death_cancels_a_pending_card() {
    let mut st = ChatState::new("");
    st.apply(approval_request(7));
    let ch = st.apply(AppMsg::Died {
        reason: "the server closed the connection".into(),
    });
    assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Cancelled);
    assert!(!st.waiting_for_approval());
    assert!(ch.approvals_changed.contains(&0));
}

#[test]
fn the_card_target_is_escaped_on_the_way_in() {
    let mut st = ChatState::new("");
    // A target that tries to hide text: an escape sequence, a carriage
    // return, and a right-to-left override.
    let msg = AppMsg::ApprovalRequest {
        id: 7,
        params: json!({
            "toolName": "bash",
            "target": "echo hi\u{1b}[31m\rcat /etc/passwd\u{202e}evil",
            "mode": "danger-full-access",
        }),
    };
    st.apply(msg);
    let card = approval_of(&st, 0);
    assert_eq!(
        card.target,
        "echo hi\\x1b[31m\\x0dcat /etc/passwd\\u{202e}evil"
    );
}

#[test]
fn escape_display_keeps_newlines_and_escapes_everything_else() {
    assert_eq!(escape_display("a\nb"), "a\nb");
    assert_eq!(escape_display("\t"), "\\x09");
    assert_eq!(escape_display("\u{7f}"), "\\x7f");
    assert_eq!(escape_display("\u{200f}"), "\\u{200f}");
    assert_eq!(escape_display("\u{2066}x\u{2069}"), "\\u{2066}x\\u{2069}");
    assert_eq!(escape_display("plain text"), "plain text");
}

// ---- Piece 10 step 7: the status bar's state ----

fn assistant_message_with_usage(usage: Value) -> AppMsg {
    AppMsg::Event(env(
        "assistant/message",
        json!({
            "turn": 1,
            "step": 1,
            "message": { "role": "assistant", "content": [
                { "type": "text", "text": "hi" }
            ] },
            "usage": usage
        }),
    ))
}

#[test]
fn usage_fills_context_and_cache() {
    let mut st = ChatState::new("");
    st.apply(assistant_message_with_usage(json!({
        "inputTokens": 100,
        "cacheReadTokens": 300,
        "outputTokens": 50
    })));
    // context = input + cache-read + output = 100 + 300 + 50 = 450.
    assert_eq!(st.context_tokens, Some(450));
    // cache = cache-read / (input + cache-read) = 300 / 400 = 75 %.
    assert_eq!(st.cache_percent, Some(75));
}

#[test]
fn a_message_without_usage_keeps_them() {
    let mut st = ChatState::new("");
    st.context_tokens = Some(450);
    st.cache_percent = Some(75);
    st.tok_per_s = Some(180);
    // Same message with the `usage` object left out entirely.
    st.apply(AppMsg::Event(env(
        "assistant/message",
        json!({
            "turn": 1,
            "step": 1,
            "message": { "role": "assistant", "content": [
                { "type": "text", "text": "hi" }
            ] }
        }),
    )));
    assert_eq!(st.context_tokens, Some(450));
    assert_eq!(st.cache_percent, Some(75));
    assert_eq!(st.tok_per_s, Some(180));
}

#[test]
fn step_and_last_turn_failed_follow_the_events() {
    let mut st = ChatState::new("");
    // A fresh turn restarts the step counter and clears the failure flag.
    st.step = 9;
    st.last_turn_failed = true;
    st.apply(AppMsg::Event(env("turn/start", json!({ "turn": 2 }))));
    assert_eq!(st.step, 0);
    assert!(!st.last_turn_failed);
    // step/start moves the counter.
    st.apply(AppMsg::Event(env(
        "step/start",
        json!({ "turn": 2, "step": 3 }),
    )));
    assert_eq!(st.step, 3);
    // An `error` reason failed the turn.
    st.apply(AppMsg::Event(env(
        "turn/end",
        json!({ "turn": 2, "reason": { "kind": "error" } }),
    )));
    assert!(st.last_turn_failed);
    // A new turn clears the failure again.
    st.apply(AppMsg::Event(env("turn/start", json!({ "turn": 3 }))));
    assert!(!st.last_turn_failed);
    // A completed turn ends with no failure.
    st.apply(AppMsg::Event(env(
        "turn/end",
        json!({ "turn": 3, "reason": { "kind": "completed" } }),
    )));
    assert!(!st.last_turn_failed);
}

#[test]
fn tok_rate_limits() {
    use std::time::Duration;
    // Under 20 tokens: no rate, however long it ran.
    assert_eq!(tok_rate(19, Duration::from_secs(10)), None);
    // Under 200 ms: no rate, however many tokens.
    assert_eq!(tok_rate(500, Duration::from_millis(199)), None);
    // A real sample: 200 tokens in 1000 ms = 200 tok/s.
    assert_eq!(tok_rate(200, Duration::from_millis(1000)), Some(200));
    // Rounded to the nearest whole number: 100 tokens in 300 ms ≈ 333.
    assert_eq!(tok_rate(100, Duration::from_millis(300)), Some(333));
}

/// The session average over a known sequence of finished steps: total
/// output tokens over total time from first delta to step end.
#[test]
fn avg_rate_over_known_steps() {
    // One step: 226 tokens in 1000 ms = 226 tok/s, average included.
    assert_eq!(avg_rate(226, 1000), Some(226));
    // Three steps — (500 tok, 2000 ms), (300 tok, 1000 ms), (100 tok,
    // 500 ms): 900 tokens over 3500 ms ≈ 257 tok/s.
    assert_eq!(avg_rate(900, 3500), Some(257));
    // The sample floor holds for the totals too: no average before the
    // first real step.
    assert_eq!(avg_rate(0, 0), None);
    assert_eq!(avg_rate(19, 5000), None);
    assert_eq!(avg_rate(500, 199), None);
}

/// `note_rate` folds each finished step into the footer's rate and the
/// session average; a step under the sample floor joins neither.
#[test]
fn note_rate_folds_steps_into_the_average() {
    use std::time::Duration;
    let mut st = ChatState::new("");
    // Step 1: 500 tokens in 2000 ms = 250 tok/s; the average equals it
    // with a single step.
    st.note_rate(500, Duration::from_millis(2000));
    assert_eq!(st.tok_per_s, Some(250));
    assert_eq!(st.avg_tok_per_s(), Some(250));
    // Step 2: the footer's rate is the last step's; the average covers
    // both — 800 tokens over 3000 ms ≈ 267 tok/s.
    st.note_rate(300, Duration::from_millis(1000));
    assert_eq!(st.tok_per_s, Some(300));
    assert_eq!(st.avg_tok_per_s(), Some(267));
    // A blip under the floor joins neither total, and does not replace
    // the last step's rate.
    st.note_rate(10, Duration::from_millis(5000));
    assert_eq!(st.tok_per_s, Some(300));
    assert_eq!(st.rate_tokens, 800);
    assert_eq!(st.avg_tok_per_s(), Some(267));
}

/// The speed folds through the real event path: a step's first delta
/// marks the output start, its assistant/message folds the usage. The
/// average rebuilds from folded events, so a session opened from the
/// sidebar — whose log folds through the same events — gets it too.
#[test]
fn speed_folds_through_delta_and_message() {
    use std::time::Duration;
    let mut st = ChatState::new("");
    // A fast sample is under the 200 ms floor: no rate, nothing folded —
    // as in a replayed log, whose events carry no deltas.
    st.apply_delta(1, "text", "hello", Instant::now());
    st.apply(assistant_message_with_usage(json!({ "outputTokens": 100 })));
    assert_eq!(st.tok_per_s, None);
    assert_eq!(st.avg_tok_per_s(), None);
    assert_eq!(st.rate_tokens, 0);
    // Two finished steps with real elapsed time: each step/start clears
    // the mark, each delta sets it, each message folds the sample.
    for (step, tokens) in [(2u64, 100u64), (3, 400)] {
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": step }),
        )));
        st.apply_delta(step, "text", "x", Instant::now());
        std::thread::sleep(Duration::from_millis(220));
        st.apply(assistant_message_with_usage(json!({ "outputTokens": tokens })));
    }
    // Both steps folded their output into the totals; the strip's speed
    // cell shows the last step's rate with the average beside it. Loose
    // bounds keep the test off the scheduler's shoulder — the exact
    // values are the known-sequence tests' job.
    assert_eq!(st.rate_tokens, 500);
    let last = st.tok_per_s.expect("a rate after real samples");
    let avg = st.avg_tok_per_s().expect("an average after real samples");
    assert!((100..100_000).contains(&last), "last rate {last}");
    assert!((100..100_000).contains(&avg), "average {avg}");
    // The left detail part carries the average and the cache share, in
    // the strip's format; the right one the written tokens.
    let (left, right) = speed_detail(st.tok_per_s, st.cache_percent, st.tokens_written);
    assert!(left.contains("avg "), "detail left: {left}");
    assert!(right.contains("written"), "detail right: {right}");
}

/// The 2026-12-26 task: the live rate — invented deltas at invented
/// times, no sleeping. A finished step teaches the ratio (2000 output
/// tokens over 10000 characters: 0.2 per character); a steady stream
/// of 1000 characters a second then reads 200 tok/s over the window's
/// real length.
#[test]
fn live_rate_reads_a_steady_stream_at_the_learned_ratio() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut st = ChatState::new("");

    // The finished step: 10000 characters streamed, 2000 output tokens.
    st.apply_delta(1, "text", &"a".repeat(10_000), at(0));
    st.note_rate(2000, Duration::from_secs(4));
    assert_eq!(st.finished_chars, 10_000);
    assert!((st.tokens_per_char() - 0.2).abs() < 1e-6);
    // The step ends: its window leaves the live rate's window. (The
    // event's own sample is under tok_rate's floor — the ratio above
    // is the direct `note_rate`'s.)
    st.apply(assistant_message_with_usage(json!({ "outputTokens": 2000 })));

    // A steady stream: 100 characters every 100 ms — 1000 characters
    // a second. At the learned ratio the rate is 200 tok/s.
    for i in 0..10u64 {
        st.apply_delta(2, "text", &"b".repeat(100), at(i * 100));
    }
    let rate = st.live_rate(at(1000)).expect("a rate mid-stream");
    assert!((rate - 200.0).abs() < 0.5, "steady rate {rate}");
}

/// The 2026-12-26 task: the live rate's edges — no estimate before
/// 200 ms of deltas, none when the last delta is older than 600 ms,
/// and a reset, the step's end and the turn's end clear the window.
#[test]
fn live_rate_pauses_resets_and_ends_carry_none() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut st = ChatState::new("");

    // Two deltas 150 ms apart, read 190 ms after the first: the
    // window is 190 ms long — under the 200 ms floor, no estimate.
    st.apply_delta(1, "text", &"a".repeat(100), at(0));
    st.apply_delta(1, "text", &"a".repeat(100), at(150));
    assert_eq!(st.live_rate(at(190)), None);

    // A third delta pushes the window past the floor: a rate appears.
    st.apply_delta(1, "text", &"a".repeat(100), at(300));
    assert!(st.live_rate(at(350)).is_some());

    // The stream pauses: the last delta older than 600 ms — none.
    assert_eq!(st.live_rate(at(950)), None);

    // A reset clears the window: none until new deltas come.
    st.apply_delta(1, "reset", "", at(1000));
    assert_eq!(st.live_rate(at(1050)), None);

    // The step's end clears it too.
    st.apply_delta(1, "text", &"a".repeat(100), at(1100));
    st.apply_delta(1, "text", &"a".repeat(100), at(1250));
    st.apply_delta(1, "text", &"a".repeat(100), at(1400));
    assert!(st.live_rate(at(1450)).is_some());
    st.apply(assistant_message_with_usage(json!({ "outputTokens": 30 })));
    assert_eq!(st.live_rate(at(1500)), None);

    // And so does the turn's end.
    st.apply_delta(1, "text", &"a".repeat(100), at(1600));
    st.apply_delta(1, "text", &"a".repeat(100), at(1750));
    st.apply_delta(1, "text", &"a".repeat(100), at(1900));
    assert!(st.live_rate(at(1950)).is_some());
    st.apply(AppMsg::Event(env(
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "completed" } }),
    )));
    assert_eq!(st.live_rate(at(2000)), None);
}

/// The 2026-12-26 task: the ratio — 0.28 tokens per character until a
/// step has finished, the session's finished characters' real figure
/// after one.
#[test]
fn live_rate_ratio_learns_from_a_finished_step() {
    let t0 = Instant::now();
    let mut st = ChatState::new("");
    // No finished step yet: the rough figure.
    st.apply_delta(1, "text", &"a".repeat(500), t0);
    assert!((st.tokens_per_char() - 0.28).abs() < 1e-6);
    // The step finishes: 1000 output tokens over 500 characters — 2.0.
    st.note_rate(1000, Duration::from_secs(2));
    assert_eq!(st.finished_chars, 500);
    assert!((st.tokens_per_char() - 2.0).abs() < 1e-6);
}

/// The 2026-12-26 task: the gauge across a tool call. A session at a
/// steady 200 tok/s and 0.28 tokens per character — 65 characters every
/// 100 ms is 715 characters a second, which at 0.28 is 200.2 — runs one
/// text step, one step of mostly arguments, then another text step. The
/// arguments count like any other kind: mid-stream the live rate stays
/// within 10% of 200 in all three steps, and never goes None while the
/// arguments stream. The tool rows come from `tool/call` events, so the
/// arguments deltas add no row either. Steps 1 and 2 finish with their
/// real tokens through note_rate — over the floor — so the ratio is
/// learned and lands within 10% of 0.28.
#[test]
fn live_rate_holds_across_a_tool_call() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut st = ChatState::new("");
    // No step has finished with a rate yet: the rough figure, 0.28.
    assert!((st.tokens_per_char() - 0.28).abs() < 1e-6);

    let within_10_percent = |rate: f32| {
        assert!(
            (180.0..220.0).contains(&rate),
            "the live rate {rate} strays from 200 by more than 10%"
        );
    };

    // Step 1, text: 12 deltas of 65 characters, one every 100 ms. The
    // read at the last delta's time sees the 11 entries of the last
    // second — 715 characters over 1000 ms.
    for i in 0..12u64 {
        st.apply_delta(1, "text", &"a".repeat(65), at(i * 100));
    }
    within_10_percent(st.live_rate(at(1100)).expect("a rate mid-stream"));
    // The step ends with its real tokens through note_rate: 780
    // characters at the true 0.28 tokens per character are 218 tokens —
    // over the floor — so the session learns the ratio (218 / 780). The
    // elapsed is the step's own span, its first delta to its last.
    st.note_rate(218, Duration::from_millis(1100));

    // Step 2, mostly arguments: the tool name, then 13 pieces of 65
    // characters. The reads land mid-arguments: once the stream has 200
    // ms of history the rate holds and is never None.
    st.apply_delta(2, "tool", "read", at(1200));
    let rows_before = st.items.len();
    for i in 0..13u64 {
        st.apply_delta(2, "tool-args", &"j".repeat(65), at(1300 + i * 100));
        if i >= 1 {
            let rate = st
                .live_rate(at(1300 + i * 100))
                .expect("a rate while the arguments stream");
            within_10_percent(rate);
        }
    }
    // The arguments deltas changed no row and no text.
    assert_eq!(st.items.len(), rows_before, "the arguments deltas add no row");
    // The step ends with its real tokens: 849 characters — the tool
    // name plus the arguments — at 0.28 are 238 tokens, over the floor,
    // so the ratio keeps learning.
    st.note_rate(238, Duration::from_millis(1300));

    // Step 3, text again: 11 deltas, the read at the last delta's time
    // sees the same steady window as step 1's.
    for i in 0..11u64 {
        st.apply_delta(3, "text", &"a".repeat(65), at(2700 + i * 100));
    }
    within_10_percent(st.live_rate(at(3700)).expect("a rate mid-stream"));
    // The ratio steps 1 and 2 taught, now that their real tokens are
    // over the floor: within 10% of the rough 0.28.
    let ratio = st.tokens_per_char();
    assert!(
        (ratio - 0.28).abs() <= 0.028,
        "the learned ratio {ratio} strays from 0.28 by more than 10%"
    );
}

/// Status strip (STEP 3): the compact number format at every edge —
/// below 1000 the plain number, whole thousands below a million,
/// millions with one decimal and the ".0" stripped.
#[test]
fn short_number_formats_the_strip_numbers() {
    assert_eq!(short_number(999), "999");
    assert_eq!(short_number(1000), "1K");
    assert_eq!(short_number(12_000), "12K");
    assert_eq!(short_number(820_000), "820K");
    assert_eq!(short_number(999_999), "999K");
    assert_eq!(short_number(1_000_000), "1M");
    assert_eq!(short_number(1_500_000), "1.5M");
    assert_eq!(short_number(2_500_000), "2.5M");
    assert_eq!(short_number(38_500_000), "38.5M");
    // Rounded to one decimal, ".0" stripped.
    assert_eq!(short_number(1_049_999), "1M");
    assert_eq!(short_number(1_050_000), "1.1M");
}

/// Status strip (STEP 3): the context percent and its amber threshold —
/// 80 % up reads amber; no usage sample is `None`.
#[test]
fn context_percent_and_amber_threshold() {
    assert_eq!(context_percent(None, 131_072), None);
    assert_eq!(context_percent(Some(42_310), 131_072), Some((32, false)));
    assert_eq!(context_percent(Some(110_000), 131_072), Some((83, true)));
    assert_eq!(context_percent(Some(104_857), 131_072), Some((79, false)));
    assert_eq!(context_percent(Some(104_858), 131_072), Some((80, true)));
}

/// The 2026-12-24 task: the SPEED cell's third row — the average and
/// the cache share at the left, joined with " · " and carrying only the
/// parts that exist; the written tokens at the right.
#[test]
fn speed_detail_joins_average_and_cache_and_written() {
    assert_eq!(
        speed_detail(Some(180), Some(97), 1_100_000),
        ("avg 180 · cache 97%".to_string(), "1.1M written".to_string())
    );
    assert_eq!(
        speed_detail(Some(180), None, 1_100_000),
        ("avg 180".to_string(), "1.1M written".to_string())
    );
    assert_eq!(
        speed_detail(None, Some(97), 1_100_000),
        ("cache 97%".to_string(), "1.1M written".to_string())
    );
    assert_eq!(
        speed_detail(None, None, 0),
        (String::new(), "0 written".to_string())
    );
}

/// The 2026-12-24 task: the SPEED cell's tooltip — the read and the
/// cached total beside it.
#[test]
fn tokens_tooltip_joins_read_and_cache() {
    assert_eq!(
        tokens_tooltip(1_500_000, 38_500_000),
        "1.5M read · 38.5M more came from the cache"
    );
}

/// The 2026-12-24 task: the CONTEXT cell's muted line — the tokens over
/// the window and the tokens left until the engine compacts; "compacts
/// next" at or over the summarize point; the dash without a usage sample.
#[test]
fn context_use_reports_tokens_and_summarize_point() {
    assert_eq!(
        context_use(Some(46_000), 131_072, Some(107_520)),
        "46K of 131K · 61K until it compacts"
    );
    assert_eq!(
        context_use(Some(110_000), 131_072, Some(107_520)),
        "110K of 131K · compacts next"
    );
    assert_eq!(context_use(Some(46_000), 131_072, None), "46K of 131K");
    assert_eq!(context_use(None, 131_072, None), "— of 131K");
}

/// The 2026-12-24 task: the `context/parts` event fills the field; a
/// missing `parts` or a zero `window` leaves it as it is; `compaction/
/// end` clears it — the old split is no longer true.
#[test]
fn context_parts_event_fills_and_compaction_clears() {
    let mut st = ChatState::new("");
    assert_eq!(st.context_parts, None);
    st.apply(AppMsg::Event(env(
        "context/parts",
        json!({ "turn": 1, "step": 1, "total": 1250,
                "compactAt": 107_520, "window": 131_072,
                "parts": { "files": 0, "thinking": 0, "actions": 0,
                           "yours": 13, "notes": 0, "rules": 1237 } }),
    )));
    assert_eq!(
        st.context_parts,
        Some(ContextParts {
            files: 0,
            thinking: 0,
            actions: 0,
            yours: 13,
            notes: 0,
            rules: 1237,
            compact_at: 107_520,
            window: 131_072,
        })
    );
    // A missing `parts` leaves the field as it is.
    st.apply(AppMsg::Event(env(
        "context/parts",
        json!({ "turn": 1, "compactAt": 107_520, "window": 131_072 }),
    )));
    assert_eq!(st.context_parts.map(|p| p.rules), Some(1237));
    // A zero `window` leaves it as it is.
    st.apply(AppMsg::Event(env(
        "context/parts",
        json!({ "compactAt": 0, "window": 0, "parts": { "files": 1 } }),
    )));
    assert_eq!(st.context_parts.map(|p| p.rules), Some(1237));
    // The compaction ends: the split is stale and cleared.
    st.apply(AppMsg::Event(env("compaction/end", json!({ "turn": 1 }))));
    assert_eq!(st.context_parts, None);
}

/// The 2026-12-29 task: the CONTEXT cell's figures follow the window
/// the `context/parts` event carries — "158K of 262K" and 60% with a
/// window of 262,144 — and with the default window exactly today's
/// text.
#[test]
fn context_cell_follows_the_events_window() {
    let mut st = ChatState::new("");
    st.context_tokens = Some(158_000);
    // The engine's window of 262,144: the row reads "158K of 262K",
    // the percent 60, and the summarize point leaves 80K.
    st.apply(AppMsg::Event(env(
        "context/parts",
        json!({ "turn": 1, "step": 1, "total": 158_000,
                "compactAt": 238_592, "window": 262_144,
                "parts": { "files": 0, "thinking": 0, "actions": 0,
                           "yours": 0, "notes": 0, "rules": 158_000 } }),
    )));
    let parts = st.context_parts.expect("the event filled the parts");
    assert_eq!(
        context_percent(Some(158_000), parts.window),
        Some((60, false))
    );
    assert_eq!(
        context_use(Some(158_000), parts.window, Some(parts.compact_at)),
        "158K of 262K · 80K until it compacts"
    );
    // The default window (131,072), the constant the cell used before
    // the listing: exactly today's text.
    assert_eq!(
        context_percent(Some(158_000), crate::CONTEXT_WINDOW),
        Some((120, true))
    );
    assert_eq!(
        context_use(Some(158_000), crate::CONTEXT_WINDOW, Some(107_520)),
        "158K of 131K · compacts next"
    );
}

/// The context detail task: the event's `largest` list fills
/// `context_largest` — a path inside the session's folder shows
/// relative to it, like the tool rows; a string that is no path inside
/// the folder comes back as given; an older log without `largest`
/// leaves the list empty; `compaction/end` clears it with the split.
#[test]
fn context_largest_event_fills_and_relativizes() {
    let mut st = ChatState::new("/home/jkzero/dsh-rs");
    assert!(st.context_largest.is_empty());
    st.apply(AppMsg::Event(env(
        "context/parts",
        json!({ "turn": 1, "step": 1, "total": 1250,
                "compactAt": 107_520, "window": 131_072,
                "parts": { "files": 900, "thinking": 0, "actions": 0,
                           "yours": 13, "notes": 0, "rules": 337 },
                "largest": [
                    { "label": "/home/jkzero/dsh-rs/crates/dsh-agent/src/agent_loop.rs",
                      "tokens": 11 },
                    { "label": "cargo test --release -p dsh-agent", "tokens": 5 },
                ] }),
    )));
    assert_eq!(
        st.context_largest,
        vec![
            ("crates/dsh-agent/src/agent_loop.rs".to_string(), 11),
            ("cargo test --release -p dsh-agent".to_string(), 5),
        ],
        "the path shows relative to the folder, the command as given"
    );
    // An older log without `largest` leaves the list empty.
    st.apply(AppMsg::Event(env(
        "context/parts",
        json!({ "turn": 1, "compactAt": 107_520, "window": 131_072,
                "parts": { "files": 1 } }),
    )));
    assert!(st.context_largest.is_empty());
    // The compaction ends: the list is cleared with the split.
    st.apply(AppMsg::Event(env("compaction/end", json!({ "turn": 1 }))));
    assert!(st.context_largest.is_empty());
    assert_eq!(st.context_parts, None);
}

/// The context detail task, the 2026-12-24 chart task: the history
/// keeps the last 120 valid `context/parts` steps — their parts, not
/// their totals — newest last, and `compaction/end` does not clear it:
/// the drop after a compaction is what the detail chart shows.
#[test]
fn context_history_keeps_the_last_120_and_survives_compaction() {
    let mut st = ChatState::new("");
    assert!(st.context_history.is_empty());
    // 125 valid events: only the last 120 steps stay, newest last.
    for total in 1..=125 {
        st.apply(AppMsg::Event(env(
            "context/parts",
            json!({ "turn": 1, "total": total,
                    "compactAt": 107_520, "window": 131_072,
                    "parts": { "files": total, "thinking": 0, "actions": 0,
                               "yours": 0, "notes": 0, "rules": 0 } }),
        )));
    }
    assert_eq!(st.context_history.len(), 120);
    assert_eq!(st.context_history.first().map(|p| p.files), Some(6));
    assert_eq!(st.context_history.last().map(|p| p.files), Some(125));
    // An invalid event (a zero window) adds nothing.
    st.apply(AppMsg::Event(env(
        "context/parts",
        json!({ "total": 999, "compactAt": 0, "window": 0,
                "parts": { "files": 1 } }),
    )));
    assert_eq!(st.context_history.last().map(|p| p.files), Some(125));
    // The compaction ends: the split is cleared, the history stays.
    st.apply(AppMsg::Event(env("compaction/end", json!({ "turn": 1 }))));
    assert_eq!(st.context_parts, None);
    assert_eq!(st.context_history.len(), 120);
    assert_eq!(st.context_history.last().map(|p| p.files), Some(125));
}

/// Status strip (STEP 3): the token totals fold through the real event
/// path — every `assistant/message` usage and every `compaction/summary`
/// usage, read (new tokens only), written and cached — and a resumed
/// session rebuilds them from the same events, since its log folds
/// through `apply_event` too.
#[test]
fn token_totals_fold_messages_and_compactions() {
    let mut st = ChatState::new("");
    st.apply(assistant_message_with_usage(json!({
        "inputTokens": 1000, "cacheReadTokens": 4000, "outputTokens": 200
    })));
    assert_eq!(st.tokens_read, 1000);
    assert_eq!(st.tokens_written, 200);
    assert_eq!(st.tokens_cached, 4000);
    // A second message adds up; the context figure keeps following the
    // last usage only.
    st.apply(assistant_message_with_usage(json!({
        "inputTokens": 500, "cacheReadTokens": 100, "outputTokens": 900
    })));
    assert_eq!(st.tokens_read, 1500);
    assert_eq!(st.tokens_written, 1100);
    assert_eq!(st.tokens_cached, 4100);
    assert_eq!(st.context_tokens, Some(500 + 100 + 900));
    // A compaction's usage joins the totals and nothing else.
    st.apply(AppMsg::Event(env(
        "compaction/summary",
        json!({ "compactionId": "c1", "maxTokens": 1000,
                "usage": { "inputTokens": 90_000, "cacheReadTokens": 5_000,
                           "outputTokens": 300 } }),
    )));
    assert_eq!(st.tokens_read, 91_500);
    assert_eq!(st.tokens_written, 1400);
    assert_eq!(st.tokens_cached, 9100);
    assert_eq!(st.context_tokens, Some(500 + 100 + 900)); // untouched
    // A compaction without usage changes nothing.
    st.apply(AppMsg::Event(env(
        "compaction/summary",
        json!({ "compactionId": "c2", "maxTokens": 1000, "usage": null }),
    )));
    assert_eq!(st.tokens_read, 91_500);
}

/// Piece: background commands — a `bash` call asking for
/// `run_in_background` starts a detached job: the row shows "running"
/// while the job runs and its exit code when the job ends, and the call's
/// result ("started background job …") never flips it.
#[test]
fn background_job_row_shows_running_then_exit_code() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                "arguments": { "command": "sleep 20", "run_in_background": true } }),
    )));
    let tool = st.items[0].tool.as_ref().expect("the tool row");
    assert!(tool.background);
    assert_eq!(tool.job, None); // no job/registered yet
    // The job registers: the row tracks it, the count rises.
    st.apply(AppMsg::Event(env(
        "job/registered",
        json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                "label": "sleep 20", "startedAt": 1,
                "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
    )));
    assert_eq!(st.running_jobs, 1);
    let job = st.items[0].tool.as_ref().expect("the tool row").job.as_ref().expect("the job");
    assert_eq!(job.job_id, "bash-abc");
    assert!(job.running);
    assert_eq!(job.marker(), "⋯");
    assert_eq!(job.text(), "running");
    // The call's result ("started background job …") does not flip the row.
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 1, "message": {
            "role": "tool", "toolCallId": "c1", "isError": false,
            "content": [ { "type": "text", "text": "started background job bash-abc" } ]
        } }),
    )));
    let tool = st.items[0].tool.as_ref().expect("the tool row");
    assert_eq!(tool.status, ToolStatus::Running); // untouched
    assert!(tool.job.as_ref().expect("the job").running);
    // The job ends clean: the row shows the exit code, the count drops.
    st.apply(AppMsg::Event(env(
        "job/settled",
        json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                "label": "sleep 20", "startedAt": 1, "finishedAt": 2,
                "status": "completed", "cause": "producer", "producerReported": true,
                "detail": "exit code: 0",
                "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
    )));
    assert_eq!(st.running_jobs, 0);
    let tool = st.items[0].tool.as_ref().expect("the tool row");
    let job = tool.job.as_ref().expect("the job");
    assert!(!job.running);
    assert_eq!(job.marker(), "✓");
    assert_eq!(job.text(), "exit code: 0");
    assert!(job.ok);
    assert_eq!(tool.status, ToolStatus::Ok);
}

/// A background job that ends with a non-zero exit or a signal reads as a
/// failure: the row shows ✗ with the settlement's detail.
#[test]
fn background_job_row_failure_shows_the_detail() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                "arguments": { "command": "false", "run_in_background": true } }),
    )));
    st.apply(AppMsg::Event(env(
        "job/registered",
        json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                "label": "false", "startedAt": 1,
                "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
    )));
    st.apply(AppMsg::Event(env(
        "job/settled",
        json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                "label": "false", "startedAt": 1, "finishedAt": 2,
                "status": "completed", "cause": "producer", "producerReported": true,
                "detail": "exit code: 3",
                "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
    )));
    let tool = st.items[0].tool.as_ref().expect("the tool row");
    let job = tool.job.as_ref().expect("the job");
    assert_eq!(job.marker(), "✗");
    assert_eq!(job.text(), "exit code: 3");
    assert!(!job.ok);
    assert_eq!(tool.status, ToolStatus::Error);
    // A killed job: the signal detail, ✗.
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "c2", "name": "bash",
                "arguments": { "command": "sleep 30", "run_in_background": true } }),
    )));
    st.apply(AppMsg::Event(env(
        "job/registered",
        json!({ "jobId": "bash-def", "owner": "s", "kind": "bash",
                "label": "sleep 30", "startedAt": 1,
                "toolCall": { "callId": "c2", "rootCallId": "c2" } }),
    )));
    st.apply(AppMsg::Event(env(
        "job/settled",
        json!({ "jobId": "bash-def", "owner": "s", "kind": "bash",
                "label": "sleep 30", "startedAt": 1, "finishedAt": 2,
                "status": "killed", "cause": "kill", "producerReported": true,
                "detail": "signal: SIGTERM; reason: job_kill",
                "toolCall": { "callId": "c2", "rootCallId": "c2" } }),
    )));
    let tool = st.items[0].tool.as_ref().expect("the tool row");
    let job = tool.job.as_ref().expect("the job");
    assert_eq!(job.marker(), "✗");
    assert_eq!(job.text(), "signal: SIGTERM; reason: job_kill");
    assert!(!job.ok);
}

/// Piece: background commands — the session's running jobs count folds
/// through the same events, so a session opened from the sidebar shows
/// it: one job 1, several N, none 0.
#[test]
fn running_job_count_folds() {
    let mut st = ChatState::new("");
    // No jobs: none.
    assert_eq!(st.running_jobs, 0);
    // One job registered: 1.
    st.apply(AppMsg::Event(env(
        "job/registered",
        json!({ "jobId": "bash-a", "owner": "s", "kind": "bash",
                "label": "sleep 20", "startedAt": 1 }),
    )));
    assert_eq!(st.running_jobs, 1);
    // A second job: 2.
    st.apply(AppMsg::Event(env(
        "job/registered",
        json!({ "jobId": "bash-b", "owner": "s", "kind": "bash",
                "label": "sleep 5", "startedAt": 2 }),
    )));
    assert_eq!(st.running_jobs, 2);
    // Both settle: none again.
    for id in ["bash-a", "bash-b"] {
        st.apply(AppMsg::Event(env(
            "job/settled",
            json!({ "jobId": id, "owner": "s", "kind": "bash", "label": "x",
                    "startedAt": 1, "finishedAt": 2, "status": "completed",
                    "cause": "producer", "producerReported": true,
                    "detail": "exit code: 0" }),
        )));
    }
    assert_eq!(st.running_jobs, 0);
}

/// A foreground `bash` call — even one the engine registers as a job — is
/// driven by its result: `job/registered` / `job/settled` do not take the
/// row over, so the footer's transient count never changes its marker.
#[test]
fn foreground_rows_are_driven_by_their_result() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                "arguments": { "command": "false", "description": "fail" } }),
    )));
    assert!(!st.items[0].tool.as_ref().expect("the tool row").background);
    // The engine registers the call as a job and it settles (exit 1).
    st.apply(AppMsg::Event(env(
        "job/registered",
        json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                "label": "false", "startedAt": 1,
                "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
    )));
    st.apply(AppMsg::Event(env(
        "job/settled",
        json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                "label": "false", "startedAt": 1, "finishedAt": 2,
                "status": "completed", "cause": "producer", "producerReported": true,
                "detail": "exit code: 1",
                "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
    )));
    // The result drives the row: exit 1 reads as a failure with its note.
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 1, "message": {
            "role": "tool", "toolCallId": "c1", "isError": false,
            "content": [ { "type": "text", "text": "output\n[exit code: 1]" } ]
        } }),
    )));
    let tool = st.items[0].tool.as_ref().expect("the tool row");
    assert_eq!(tool.status, ToolStatus::Ok);
    assert_eq!(tool.result_note.as_deref(), Some("exit 1"));
    // The job tracked the row but did not set its status.
    assert!(!tool.job.as_ref().expect("the job").running);
}

/// A background call refused at the cap has no job: its result (the
/// error) drives the row, which never shows "running".
#[test]
fn background_row_without_a_job_shows_the_result() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                "arguments": { "command": "sleep 1", "run_in_background": true } }),
    )));
    // No job/registered (the cap refusal): the error result drives the row.
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 1, "message": {
            "role": "tool", "toolCallId": "c1", "isError": true,
            "content": [ { "type": "text", "text": "Error: at most 10 background jobs" } ]
        } }),
    )));
    let tool = st.items[0].tool.as_ref().expect("the tool row");
    assert!(tool.background);
    assert_eq!(tool.job, None);
    assert_eq!(tool.status, ToolStatus::Error);
}

/// A `user/message` of kind `auto-continue` — the agent going on by
/// itself after a reply cut by the token limit — shows as one muted
/// line per continue, numbered within the turn, never as a user bubble.
#[test]
fn an_auto_continue_shows_one_muted_line_per_cut() {
    let mut st = ChatState::new("");
    let cut_continue = |turn: u64| {
        AppMsg::Event(env(
            "user/message",
            json!({ "turn": turn, "step": 1, "source": { "kind": "auto-continue" },
                    "content": [ { "type": "text",
                        "text": "Your last reply was cut by the token limit" } ] }),
        ))
    };
    st.apply(AppMsg::Event(env(
        "turn/start",
        json!({ "turn": 1 }),
    )));
    st.apply(AppMsg::Event(env(
        "step/start",
        json!({ "turn": 1, "step": 1 }),
    )));
    st.apply(AppMsg::Event(env(
        "user/message",
        json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
            { "type": "text", "text": "hi" }
        ] }),
    )));
    st.apply(AppMsg::Event(env(
        "assistant/message",
        json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
            { "type": "text", "text": "half a thought" }
        ] } }),
    )));
    st.apply(cut_continue(1));
    st.apply(cut_continue(1));
    // The next turn starts a fresh count.
    st.apply(AppMsg::Event(env(
        "turn/start",
        json!({ "turn": 2 }),
    )));
    st.apply(cut_continue(2));

    let summary = summarize(&st.items);
    assert_eq!(
        summary,
        vec![
            (ItemKind::User, "hi".to_string()),
            (ItemKind::AssistantText, "half a thought".to_string()),
            (
                ItemKind::Notice,
                "Reply cut, going on by itself (1 of 2)".to_string()
            ),
            (
                ItemKind::Notice,
                "Reply cut, going on by itself (2 of 2)".to_string()
            ),
            (
                ItemKind::Notice,
                "Reply cut, going on by itself (1 of 2)".to_string()
            ),
        ],
        "the continues show as muted lines, never as user bubbles"
    );
}

/// A reply that was not cut ends the run of cut replies, in the middle
/// of a turn: the app follows agent_loop.rs, where `continues` goes
/// back to 0 after every reply that was not cut. The app learns of it
/// from the `tool/call` — a cut reply drops its tool calls, so a tool
/// call only ever follows a reply that was not cut. Cut, normal, cut,
/// cut in one turn shows 1 of 2, 1 of 2, 2 of 2 — never "3 of 2".
#[test]
fn a_reply_that_was_not_cut_resets_the_continue_count() {
    let mut st = ChatState::new("");
    let cut_continue = || {
        AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "auto-continue" },
                    "content": [ { "type": "text",
                        "text": "Your last reply was cut by the token limit" } ] }),
        ))
    };
    let assistant = |text: &str| {
        AppMsg::Event(env(
            "assistant/message",
            json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                { "type": "text", "text": text }
            ] } }),
        ))
    };
    st.apply(AppMsg::Event(env(
        "turn/start",
        json!({ "turn": 1 }),
    )));
    // Step 1: cut by the token limit, the agent goes on by itself.
    st.apply(AppMsg::Event(env(
        "step/start",
        json!({ "turn": 1, "step": 1 }),
    )));
    st.apply(AppMsg::Event(env(
        "user/message",
        json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
            { "type": "text", "text": "hi" }
        ] }),
    )));
    st.apply(assistant("half a thought"));
    st.apply(cut_continue());
    // Step 2: a reply that was not cut, with a tool call. The tool/call
    // is the mark the app has that the reply was not cut.
    st.apply(AppMsg::Event(env(
        "step/start",
        json!({ "turn": 1, "step": 2 }),
    )));
    st.apply(assistant("let me read"));
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 2, "callId": "call-1", "name": "read",
                "arguments": "{\"file_path\":\"seed.txt\"}" }),
    )));
    st.apply(AppMsg::Event(env(
        "tool/result",
        json!({ "turn": 1, "step": 2, "message": { "role": "tool",
                "toolCallId": "call-1",
                "content": [ { "type": "text", "text": "seed" } ] } }),
    )));
    st.apply(AppMsg::Event(env(
        "step/end",
        json!({ "turn": 1, "step": 2 }),
    )));
    // Step 3: cut again — the count starts over at 1, not 2.
    st.apply(AppMsg::Event(env(
        "step/start",
        json!({ "turn": 1, "step": 3 }),
    )));
    st.apply(assistant("half again"));
    st.apply(cut_continue());
    // Step 4: cut once more — the count reaches 2.
    st.apply(AppMsg::Event(env(
        "step/start",
        json!({ "turn": 1, "step": 4 }),
    )));
    st.apply(assistant("and again cut"));
    st.apply(cut_continue());

    let notices: Vec<String> = summarize(&st.items)
        .into_iter()
        .filter(|(kind, _)| *kind == ItemKind::Notice)
        .map(|(_, text)| text)
        .collect();
    assert_eq!(
        notices,
        vec![
            "Reply cut, going on by itself (1 of 2)".to_string(),
            "Reply cut, going on by itself (1 of 2)".to_string(),
            "Reply cut, going on by itself (2 of 2)".to_string(),
        ],
        "the normal reply ended the run: 1, 1, 2 — never 3 of 2"
    );
}

// --- dsh's todo_write: the session's task list ---

/// A `todo_write` tool/call event whose arguments carry `todos`.
fn todo_write_event(todos: Value) -> AppMsg {
    AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "tw", "name": "todo_write",
                "arguments": { "todos": todos } }),
    ))
}

#[test]
fn todo_write_replaces_the_list() {
    let mut st = ChatState::new("");
    assert!(st.todos.is_none(), "no list before the first todo_write");

    // First call: three entries, one of each status.
    st.apply(todo_write_event(json!([
        { "content": "read the repo", "status": "completed" },
        { "content": "write the tool", "status": "in_progress" },
        { "content": "ship it", "status": "pending" },
    ])));
    let list = st.todos.as_ref().expect("the list exists after a todo_write");
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].status, TodoStatus::Completed);
    assert_eq!(list[1].status, TodoStatus::InProgress);
    assert_eq!(list[2].status, TodoStatus::Pending);
    assert_eq!(todo_header(list), "1 of 3");

    // A second call replaces the whole list (dsh replaces, never merges).
    st.apply(todo_write_event(json!([
        { "content": "only one", "status": "pending" },
    ])));
    let list = st.todos.as_ref().expect("the list exists");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].content, "only one");
    assert_eq!(todo_header(list), "0 of 1");
}

#[test]
fn todo_write_arguments_as_a_string_are_parsed() {
    // The wire carries the arguments as a JSON string; the card reads them.
    let mut st = ChatState::new("");
    let args = json!({ "todos": [ { "content": "from a string", "status": "pending" } ] });
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "tw", "name": "todo_write",
                "arguments": args.to_string() }),
    )));
    let list = st.todos.as_ref().expect("the list exists");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].content, "from a string");
}

#[test]
fn todo_write_without_a_todos_array_leaves_the_list() {
    let mut st = ChatState::new("");
    st.apply(todo_write_event(json!([
        { "content": "keep me", "status": "pending" },
    ])));
    // A call with no `todos` array is not a list update: the list stays.
    st.apply(AppMsg::Event(env(
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "tw2", "name": "todo_write",
                "arguments": { "note": "no todos here" } }),
    )));
    let list = st.todos.as_ref().expect("the list still exists");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].content, "keep me");
}

#[test]
fn todo_entries_skip_malformed_items() {
    let mut st = ChatState::new("");
    st.apply(todo_write_event(json!([
        { "content": "good", "status": "pending" },
        { "status": "pending" },
        { "content": "bad status", "status": "sideways" },
    ])));
    let list = st.todos.as_ref().expect("the list exists");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].content, "good");
}

#[test]
fn resumed_session_rebuilds_the_list_from_its_events() {
    // A session opened from the sidebar folds its whole log through the
    // same events; the task list rebuilds from the todo_write calls in it.
    let mut st = ChatState::new("");
    let log = vec![
        env("tool/call", json!({ "turn": 1, "step": 1, "callId": "a", "name": "read",
                "arguments": { "path": "PLAN.md" } })),
        env("tool/call", json!({ "turn": 1, "step": 2, "callId": "b", "name": "todo_write",
                "arguments": { "todos": [
                    { "content": "first", "status": "completed" },
                    { "content": "second", "status": "pending" },
                ] } })),
        env("tool/call", json!({ "turn": 1, "step": 3, "callId": "c", "name": "todo_write",
                "arguments": { "todos": [
                    { "content": "rebuilt", "status": "in_progress" },
                ] } })),
    ];
    for event in log {
        st.apply(AppMsg::Event(event));
    }
    let list = st.todos.as_ref().expect("the list rebuilds on resume");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].content, "rebuilt");
    assert_eq!(list[0].status, TodoStatus::InProgress);
    assert_eq!(todo_header(list), "0 of 1");
}

#[test]
fn todo_status_markers_and_header() {
    assert_eq!(TodoStatus::Completed.marker(), "✓");
    assert_eq!(TodoStatus::InProgress.marker(), "▶");
    assert_eq!(TodoStatus::Pending.marker(), "○");
    assert_eq!(TodoStatus::parse("in_progress"), Some(TodoStatus::InProgress));
    assert_eq!(TodoStatus::parse("nope"), None);

    let todos = vec![
        TodoEntry { content: "a".into(), status: TodoStatus::Completed },
        TodoEntry { content: "b".into(), status: TodoStatus::Completed },
        TodoEntry { content: "c".into(), status: TodoStatus::Completed },
        TodoEntry { content: "d".into(), status: TodoStatus::InProgress },
        TodoEntry { content: "e".into(), status: TodoStatus::Pending },
        TodoEntry { content: "f".into(), status: TodoStatus::Pending },
        TodoEntry { content: "g".into(), status: TodoStatus::Pending },
    ];
    assert_eq!(todo_header(&todos), "3 of 7");
}

// The 2026-12-21 task: a turn that ends with the task list still
// unfinished must never show an item as running — the card goes stale
// ("not updated" in the header, the neutral mark on the in-progress
// item) until the next `todo_write` or a new turn.

fn turn_start_event() -> AppMsg {
    AppMsg::Event(env("turn/start", json!({ "turn": 1 })))
}

fn turn_end_event() -> AppMsg {
    AppMsg::Event(env("turn/end", json!({ "turn": 1, "reason": "completed" })))
}

#[test]
fn a_turn_ending_with_an_unfinished_list_leaves_the_card_stale() {
    let mut st = ChatState::new("");
    assert!(!st.todos_stale, "a fresh card is not stale");

    // The real 170-step session: one item of four done, step 2 marked
    // in progress, then the turn ends without another todo_write.
    st.apply(turn_start_event());
    st.apply(todo_write_event(json!([
        { "content": "read the sources", "status": "completed" },
        { "content": "wire the reminder", "status": "in_progress" },
        { "content": "fix the window", "status": "pending" },
        { "content": "run the suites", "status": "pending" },
    ])));
    assert!(!st.todos_stale, "the list arrived fresh");
    st.apply(turn_end_event());

    assert!(st.todos_stale, "the turn ended with items unfinished");
    let list = st.todos.as_ref().expect("the list stays");
    assert_eq!(todo_header(list), "1 of 4");
    assert_eq!(todo_header_not_updated(list), "1 of 4 - not updated");
    // The in-progress item takes the neutral mark while stale.
    assert_eq!(todo_shown_status(list[1].status, true), TodoStatus::Pending);
    assert_eq!(todo_shown_status(list[1].status, true).marker(), "○");
    // Completed and pending entries are untouched by staleness.
    assert_eq!(todo_shown_status(list[0].status, true), TodoStatus::Completed);
    assert_eq!(todo_shown_status(list[2].status, true), TodoStatus::Pending);
}

#[test]
fn the_next_todo_write_returns_the_card_to_normal() {
    let mut st = ChatState::new("");
    st.apply(turn_start_event());
    st.apply(todo_write_event(json!([
        { "content": "one", "status": "in_progress" },
        { "content": "two", "status": "pending" },
    ])));
    st.apply(turn_end_event());
    assert!(st.todos_stale);

    // The model writes again (still unfinished): the list is fresh, so
    // the card returns to normal whatever the list says.
    st.apply(todo_write_event(json!([
        { "content": "one", "status": "completed" },
        { "content": "two", "status": "in_progress" },
    ])));
    assert!(!st.todos_stale, "a todo_write returns the card to normal");
    let list = st.todos.as_ref().expect("the list updated");
    assert_eq!(todo_header(list), "1 of 2");
    // A fresh card shows the in-progress item as running again.
    assert_eq!(todo_shown_status(list[1].status, false), TodoStatus::InProgress);
    assert_eq!(todo_shown_status(list[1].status, false).marker(), "▶");
}

#[test]
fn a_new_turn_returns_the_card_to_normal() {
    let mut st = ChatState::new("");
    st.apply(turn_start_event());
    st.apply(todo_write_event(json!([
        { "content": "one", "status": "in_progress" },
    ])));
    st.apply(turn_end_event());
    assert!(st.todos_stale);

    // A new turn starts: the card returns to normal even without a new
    // todo_write.
    st.apply(turn_start_event());
    assert!(!st.todos_stale, "a new turn returns the card to normal");
    let list = st.todos.as_ref().expect("the list stays");
    assert_eq!(todo_shown_status(list[0].status, false), TodoStatus::InProgress);
}

#[test]
fn an_all_completed_list_never_goes_stale() {
    let mut st = ChatState::new("");
    st.apply(turn_start_event());
    st.apply(todo_write_event(json!([
        { "content": "done", "status": "completed" },
    ])));
    st.apply(turn_end_event());
    assert!(!st.todos_stale, "nothing is unfinished, nothing is stale");
    let list = st.todos.as_ref().expect("the list stays");
    assert_eq!(todo_header(list), "1 of 1");
    assert_eq!(todo_header_not_updated(list), "1 of 1 - not updated");
    // The header variant exists for the card; the card itself only uses
    // it while stale.
    assert_eq!(todo_shown_status(list[0].status, false), TodoStatus::Completed);
}

#[test]
fn a_session_without_a_list_never_goes_stale() {
    let mut st = ChatState::new("");
    st.apply(turn_start_event());
    st.apply(turn_end_event());
    assert!(!st.todos_stale, "no list, no staleness");
    assert!(!todos_unfinished(&st.todos));
    // A cleared list (todos: []) is a list with nothing unfinished.
    st.apply(todo_write_event(json!([])));
    st.apply(turn_end_event());
    assert!(!st.todos_stale, "an empty list is never unfinished");
}

// STEP 1 of the status strip task: the pure step count. Today the card
// and the running row show finished/total, so "3/5" appears while the
// fourth item is running; the count leads with the current position.

fn entry(content: &str, status: TodoStatus) -> TodoEntry {
    TodoEntry {
        content: content.into(),
        status,
    }
}

#[test]
fn step_detection_reads_the_step_prefix() {
    assert!(item_starts_with_step_number("STEP 1/4 — read the repo"));
    assert!(item_starts_with_step_number("STEP 12 done"));
    // The word, whitespace, then a digit — nothing else counts.
    assert!(!item_starts_with_step_number("step 1 lowercase"));
    assert!(!item_starts_with_step_number("STEP without a number"));
    assert!(!item_starts_with_step_number("STEP1 no space"));
    assert!(!item_starts_with_step_number("read the repo"));
}

#[test]
fn strip_step_prefix_removes_only_the_counted_prefix() {
    // The counted prefix and its separator go; the text stays.
    assert_eq!(strip_step_prefix("STEP 3/4 wire the reminder"), "wire the reminder");
    assert_eq!(strip_step_prefix("STEP 1/4: close the holes"), "close the holes");
    assert_eq!(strip_step_prefix("STEP 1/4 — read the repo"), "read the repo");
    assert_eq!(strip_step_prefix("STEP 12 done"), "done");
    assert_eq!(strip_step_prefix("STEP 3/4"), "");
    // Anything else comes back unchanged.
    assert_eq!(strip_step_prefix("read the repo"), "read the repo");
    assert_eq!(strip_step_prefix("STEP without a number"), "STEP without a number");
    assert_eq!(strip_step_prefix("step 1 lowercase"), "step 1 lowercase");
    assert_eq!(strip_step_prefix("STEP1 no space"), "STEP1 no space");
}

#[test]
fn a_list_without_step_prefix_counts_every_item_and_says_task() {
    let todos = vec![
        entry("read the sources", TodoStatus::Completed),
        entry("wire the reminder", TodoStatus::InProgress),
        entry("fix the window", TodoStatus::Pending),
        entry("run the suites", TodoStatus::Pending),
    ];
    let count = step_count(&todos, false).expect("a list counts");
    assert_eq!(count.word, "TASK");
    assert_eq!(count.total, 4);
    assert_eq!(count.completed, 1);
    // The current position: the in-progress item, not the finished count.
    assert_eq!(count.current, 2);
    assert_eq!(count.current_content.as_deref(), Some("wire the reminder"));
    // progress = (1 + 0.5) / 4.
    assert!((count.progress - 0.375).abs() < 1e-9);
    assert_eq!(count.half, Some(1));
}

#[test]
fn a_list_with_step_prefix_counts_only_the_numbered_items() {
    let todos = vec![
        entry("STEP 1/4 read", TodoStatus::Completed),
        entry("STEP 2/4 wire", TodoStatus::Completed),
        entry("STEP 3/4 test", TodoStatus::InProgress),
        entry("STEP 4/4 report", TodoStatus::Pending),
        // Not counted, but still in the list.
        entry("extra note", TodoStatus::Pending),
    ];
    let count = step_count(&todos, false).expect("a numbered list counts");
    assert_eq!(count.word, "STEP");
    assert_eq!(count.total, 4, "the unnumbered item does not count");
    assert_eq!(count.completed, 2);
    assert_eq!(count.current, 3);
    assert_eq!(count.current_content.as_deref(), Some("STEP 3/4 test"));
    assert!((count.progress - 0.625).abs() < 1e-9);
    assert_eq!(count.half, Some(2));
}

#[test]
fn current_falls_back_to_the_first_pending_item() {
    let todos = vec![
        entry("one", TodoStatus::Completed),
        entry("two", TodoStatus::Completed),
        entry("three", TodoStatus::Pending),
        entry("four", TodoStatus::Pending),
    ];
    let count = step_count(&todos, false).expect("a list counts");
    assert_eq!(count.current, 3, "no item runs, so the first pending one");
    assert_eq!(count.current_content.as_deref(), Some("three"));
    assert_eq!(count.half, Some(2));
}

#[test]
fn an_all_done_list_says_done_with_progress_one() {
    let todos = vec![
        entry("STEP 1/4", TodoStatus::Completed),
        entry("STEP 2/4", TodoStatus::Completed),
        entry("STEP 3/4", TodoStatus::Completed),
        entry("STEP 4/4", TodoStatus::Completed),
    ];
    let count = step_count(&todos, false).expect("a list counts");
    assert_eq!(count.word, "DONE");
    assert_eq!(count.current, 4);
    assert_eq!(count.total, 4);
    assert_eq!(count.progress, 1.0);
    assert_eq!(count.half, None, "nothing is half lit when all are done");
    assert_eq!(count.current_content, None);
}

#[test]
fn progress_caps_at_97_percent_until_all_are_done() {
    // 19 of 20 done: (19 + 0.5) / 20 = 0.975, over the cap.
    let mut todos: Vec<TodoEntry> = (0..19)
        .map(|i| entry(&format!("item {i}"), TodoStatus::Completed))
        .collect();
    todos.push(entry("item last", TodoStatus::InProgress));
    let count = step_count(&todos, false).expect("a list counts");
    assert!((count.progress - 0.97).abs() < 1e-9);
    // One item left, not done: the cap holds.
    todos[19].status = TodoStatus::Pending;
    let count = step_count(&todos, false).expect("a list counts");
    assert!((count.progress - 0.97).abs() < 1e-9);
}

#[test]
fn a_stale_list_darkens_the_half_segment_but_keeps_the_count() {
    let todos = vec![
        entry("STEP 1/3", TodoStatus::Completed),
        entry("STEP 2/3", TodoStatus::InProgress),
        entry("STEP 3/3", TodoStatus::Pending),
    ];
    let count = step_count(&todos, true).expect("a list counts");
    assert_eq!(count.current, 2);
    assert_eq!(count.half, None, "the turn ended: no half-lit segment");
    // A fresh list keeps the half-lit current segment.
    let fresh = step_count(&todos, false).expect("a list counts");
    assert_eq!(fresh.half, Some(1));
}

#[test]
fn running_counts_the_in_progress_items() {
    // 5 completed, 2 in progress, 1 pending: two flames burn.
    let mut todos: Vec<TodoEntry> = (0..5)
        .map(|i| entry(&format!("item {i}"), TodoStatus::Completed))
        .collect();
    todos.push(entry("item six", TodoStatus::InProgress));
    todos.push(entry("item seven", TodoStatus::InProgress));
    todos.push(entry("item eight", TodoStatus::Pending));
    let count = step_count(&todos, false).expect("a list counts");
    assert_eq!(count.running, 2);
    // Stale: the turn ended, nothing runs.
    let stale = step_count(&todos, true).expect("a list counts");
    assert_eq!(stale.running, 0, "a stale list has nothing running");
}

#[test]
fn an_empty_list_has_no_count() {
    assert!(step_count(&[], false).is_none());
}

#[test]
fn a_dead_server_with_an_unfinished_list_leaves_the_card_stale() {
    let mut st = ChatState::new("");
    st.apply(turn_start_event());
    st.apply(todo_write_event(json!([
        { "content": "one", "status": "in_progress" },
        { "content": "two", "status": "pending" },
    ])));
    // The connection dies mid-turn: the turn ended without a
    // todo_write, so the card must not claim anything is running.
    st.apply(AppMsg::Died { reason: "connection closed".into() });
    assert!(st.todos_stale, "a dead server ends the turn like turn/end");
    let list = st.todos.as_ref().expect("the list stays");
    assert_eq!(todo_shown_status(list[0].status, true), TodoStatus::Pending);
}

// -------------------------------------------------------------------------
// Piece 11: the file-changes card — parsing and state
// -------------------------------------------------------------------------

/// A `session.changes` payload in the exact shape serve.rs sends: a mix
/// of the four statuses, a rename with its old path, and the totals.
fn changes_payload() -> Value {
    json!({
        "sessionId": "session-12345678-1234-4123-8123-123456789abc",
        "turn": 3,
        "files": [
            { "path": "src/a.rs", "oldPath": null, "status": "modified",
              "added": 5, "removed": 2, "binary": false,
              "diff": "@@ -1 +1 @@\n-old\n+new\n ctx\n", "diffCut": false },
            { "path": "src/new.rs", "oldPath": null, "status": "added",
              "added": 10, "removed": 0, "binary": false,
              "diff": "@@ -0 +1 @@\n+brand\n", "diffCut": false },
            { "path": "src/gone.rs", "oldPath": null, "status": "deleted",
              "added": 0, "removed": 7, "binary": false,
              "diff": "@@ -1 +0 @@\n-gone\n", "diffCut": false },
            { "path": "src/b.rs", "oldPath": "src/old_b.rs", "status": "renamed",
              "added": 1, "removed": 1, "binary": false,
              "diff": "@@ -1 +1 @@\n-x\n+y\n", "diffCut": false },
        ],
        "added": 16,
        "removed": 10,
        "filesCut": false,
        "totalCut": false,
    })
}

#[test]
fn parse_reads_a_full_report() {
    let tc = parse_turn_changes(&changes_payload()).expect("a full report parses");
    assert_eq!(tc.turn, 3);
    assert_eq!(tc.added, 16);
    assert_eq!(tc.removed, 10);
    assert!(!tc.files_cut && !tc.total_cut);
    assert_eq!(tc.files.len(), 4);

    let a = &tc.files[0];
    assert_eq!(a.path, "src/a.rs");
    assert_eq!(a.status, FileChangeStatus::Modified);
    assert_eq!(a.added, 5);
    assert_eq!(a.removed, 2);
    assert!(!a.binary);
    assert_eq!(a.diff, "@@ -1 +1 @@\n-old\n+new\n ctx\n");
    assert!(!a.diff_cut);
    assert_eq!(a.old_path, None);

    assert_eq!(tc.files[1].status, FileChangeStatus::Added);
    assert_eq!(tc.files[2].status, FileChangeStatus::Deleted);

    let ren = &tc.files[3];
    assert_eq!(ren.status, FileChangeStatus::Renamed);
    assert_eq!(ren.old_path.as_deref(), Some("src/old_b.rs"));
}

#[test]
fn parse_rejects_reports_with_no_files() {
    // No `files` key at all.
    assert!(parse_turn_changes(&json!({ "turn": 1 })).is_none());
    // An empty list: a card with nothing in it is never shown.
    assert!(parse_turn_changes(&json!({ "turn": 1, "files": [] })).is_none());
    // A file with no path cannot be named: the whole report is malformed.
    assert!(
        parse_turn_changes(&json!({ "turn": 1, "files": [ { "status": "added" } ] }))
            .is_none()
    );
}

#[test]
fn parse_tolerates_missing_and_unknown_fields() {
    // A file with an unknown status reads as modified (the safe middle);
    // missing counts read as zero; a missing diff reads as empty.
    let params = json!({
        "turn": 1,
        "files": [ { "path": "x.rs", "status": "teleported" } ],
    });
    let tc = parse_turn_changes(&params).expect("a minimal file parses");
    assert_eq!(tc.files[0].status, FileChangeStatus::Modified);
    assert_eq!(tc.files[0].added, 0);
    assert_eq!(tc.files[0].removed, 0);
    assert_eq!(tc.files[0].diff, "");
    assert!(!tc.files[0].diff_cut);
    assert_eq!(tc.turn, 1);
    assert_eq!(tc.added, 0);
}

#[test]
fn status_marker_and_wire_string_round_trip() {
    for (status, wire, marker) in [
        (FileChangeStatus::Added, "added", "A"),
        (FileChangeStatus::Modified, "modified", "M"),
        (FileChangeStatus::Deleted, "deleted", "D"),
        (FileChangeStatus::Renamed, "renamed", "R"),
    ] {
        assert_eq!(status.marker(), marker);
        // The wire string the server sends parses back to the status.
        assert_eq!(FileChangeStatus::parse(wire), Some(status));
    }
    assert_eq!(FileChangeStatus::parse("teleported"), None);
}

#[test]
fn apply_appends_a_card_for_a_notification() {
    let mut st = ChatState::new("");
    let before = st.items.len();
    let ch = st.apply(AppMsg::SessionChanges(changes_payload()));
    assert_eq!(ch.appended, 1);
    assert_eq!(st.items.len(), before + 1);
    let item = st.items.last().expect("the card is appended");
    assert_eq!(item.kind, ItemKind::FileChanges);
    assert!(!item.open, "the card starts folded");
    let tc = item.changes.as_ref().expect("the card carries the changes");
    assert_eq!(tc.turn, 3);
    assert_eq!(tc.files.len(), 4);
}

#[test]
fn apply_shows_no_card_for_an_empty_notification() {
    let mut st = ChatState::new("");
    let before = st.items.len();
    let ch = st.apply(AppMsg::SessionChanges(json!({ "turn": 1, "files": [] })));
    assert_eq!(ch.appended, 0);
    assert_eq!(st.items.len(), before, "no card, no row");
}

#[test]
fn toggle_changes_card_folds_and_unfolds() {
    let mut st = ChatState::new("");
    st.apply(AppMsg::SessionChanges(changes_payload()));
    let idx = st.items.len() - 1;
    assert!(!st.items[idx].open);
    st.toggle_changes_card(idx);
    assert!(st.items[idx].open, "a click unfolds the card");
    st.toggle_changes_card(idx);
    assert!(!st.items[idx].open, "a second click folds it again");
    // The toggle only touches file-changes rows: a user-message row
    // (a different kind) ignores it.
    let before = st.items.len();
    st.apply(AppMsg::Event(env("user/message", json!({
        "turn": 1, "step": 1, "source": { "kind": "user" },
        "content": [ { "type": "text", "text": "hi" } ]
    }))));
    assert_eq!(st.items.len(), before + 1, "the event adds a row");
    let other = st.items.len() - 1;
    assert_eq!(st.items[other].kind, ItemKind::User);
    st.toggle_changes_card(other);
    assert!(!st.items[other].open, "a non-card row ignores the toggle");
}

#[test]
fn a_saved_report_parses_like_a_live_notification() {
    // The report saved beside the log is the same payload the server
    // sends; reopening a session parses it through the same function.
    let saved = changes_payload();
    let live = parse_turn_changes(&saved).expect("the saved report parses");
    let mut st = ChatState::new("");
    st.apply(AppMsg::SessionChanges(saved));
    assert_eq!(
        st.items.last().and_then(|i| i.changes.as_ref()),
        Some(&live)
    );
}

// ---- File panel task (Juan 2026-12-24): the diff as edits ---------

/// One hunk changes one line and, after two context lines, adds
/// another: two edits, each holding the context lines around its run.
/// A second hunk with only a removed line adds nothing.
#[test]
fn edits_from_diff_reads_each_run() {
    let diff = [
        "@@ -1,6 +1,7 @@",
        " ctx0",
        " ctx1",
        "-old line",
        "+new line",
        " ctx2",
        " ctx3",
        "+another line",
        " ctx4",
        "@@ -10,3 +10,2 @@",
        " keep",
        "-gone",
        " stay",
    ]
    .join("\n");
    let edits = edits_from_diff(&diff);
    assert_eq!(edits.len(), 2, "the second hunk adds nothing");
    assert_eq!(
        edits[0],
        FileEdit {
            old: "ctx0\nctx1\nold line\nctx2\nctx3".to_string(),
            new: "ctx0\nctx1\nnew line\nctx2\nctx3".to_string(),
            all: false,
        }
    );
    assert_eq!(
        edits[1],
        FileEdit {
            old: "ctx2\nctx3\nctx4".to_string(),
            new: "ctx2\nctx3\nanother line\nctx4".to_string(),
            all: false,
        }
    );
}

/// `edits_of` reads the FileChanges cards too: a modified file's
/// relative path, joined to the session folder, gives the edits of its
/// diff; an Added file contributes nothing.
#[test]
fn edits_of_reads_the_cards_files() {
    let mut st = ChatState::new("/home/jk/work");
    st.apply(AppMsg::SessionChanges(json!({
        "turn": 1,
        "files": [
            { "path": "src/a.rs", "oldPath": null, "status": "modified",
              "added": 1, "removed": 1, "binary": false,
              "diff": "@@ -1 +1 @@\n-old\n+new\n", "diffCut": false },
            { "path": "src/new.rs", "oldPath": null, "status": "added",
              "added": 2, "removed": 0, "binary": false,
              "diff": "@@ -0 +1,2 @@\n+one\n+two\n", "diffCut": false },
        ],
        "added": 3,
        "removed": 1,
        "filesCut": false,
        "totalCut": false,
    })));
    assert_eq!(
        st.edits_of("/home/jk/work/src/a.rs"),
        vec![FileEdit {
            old: "old".to_string(),
            new: "new".to_string(),
            all: false,
        }],
        "the card's diff gives its edit, the path joined to the folder"
    );
    assert!(
        st.edits_of("/home/jk/work/src/new.rs").is_empty(),
        "an Added file contributes nothing"
    );
}

// ---- Window dock task STEP 4: grouped agent steps ----------------

fn step_tool(name: &str, status: ToolStatus, time: Option<u64>) -> Item {
    Item {
        kind: ItemKind::ToolCall,
        text: String::new(),
        tool: Some(ToolInfo {
            name: name.to_string(),
            args: String::new(),
            status,
            result_note: None,
            background: false,
            job: None,
            file: None,
            edit: None,
            started_at: None,
            duration_ms: None,
        }),
        open: false,
        approval: None,
        changes: None,
        time,
    }
}

fn step_item(kind: ItemKind) -> Item {
    Item {
        kind,
        text: String::new(),
        tool: None,
        open: false,
        approval: None,
        changes: None,
        time: None,
    }
}

/// Window dock task STEP 4: an event's `time` — the wire's millisecond
/// number and the fixtures' RFC 3339 string — becomes epoch millis;
/// anything else is `None`.
#[test]
fn event_time_reads_millis_and_rfc3339() {
    assert_eq!(
        event_time_millis(&json!(1_704_067_200_123u64)),
        Some(1_704_067_200_123),
        "the wire's number passes through"
    );
    assert_eq!(
        event_time_millis(&json!("2024-01-01T00:00:00Z")),
        Some(1_704_067_200_000)
    );
    assert_eq!(
        event_time_millis(&json!("2026-12-18T00:00:00Z")),
        Some(1_797_552_000_000),
        "the fixtures' time string"
    );
    // A zone offset moves the instant, not the wall clock.
    assert_eq!(
        event_time_millis(&json!("2024-01-01T05:00:00+05:00")),
        Some(1_704_067_200_000)
    );
    // Fractions count toward the millisecond.
    assert_eq!(
        event_time_millis(&json!("2024-01-01T00:00:00.250Z")),
        Some(1_704_067_200_250)
    );
    assert_eq!(event_time_millis(&json!("not a time")), None);
    assert_eq!(event_time_millis(&Value::Null), None);
}

/// Window dock task STEP 4: three in a row group; every breaker —
/// assistant text, user, notice, approval, file changes, an edit /
/// write / apply_patch call and a failed call — splits the run and
/// stays visible.
#[test]
fn what_breaks_a_run() {
    let read = || step_tool("read", ToolStatus::Ok, None);
    let three = || vec![step_item(ItemKind::Reasoning), read(), read()];
    // Three in a row: one run.
    assert_eq!(agent_step_runs(&three(), false).len(), 1);
    // A run of two does not group.
    let two = vec![step_item(ItemKind::Reasoning), read()];
    assert!(agent_step_runs(&two, false).is_empty());
    // Every breaker splits the run: two members on each side stay under
    // three unless the breaker is ignored, which would make one run of
    // five.
    let pair = || vec![step_item(ItemKind::Reasoning), read()];
    for breaker in [
        step_item(ItemKind::AssistantText),
        step_item(ItemKind::User),
        step_item(ItemKind::Notice),
        step_item(ItemKind::Approval),
        step_item(ItemKind::FileChanges),
        step_tool("edit", ToolStatus::Ok, None),
        step_tool("write", ToolStatus::Ok, None),
        step_tool("apply_patch", ToolStatus::Ok, None),
        step_tool("bash", ToolStatus::Error, None),
    ] {
        let mut items = pair();
        items.push(breaker.clone());
        let mut after = pair();
        items.append(&mut after);
        assert!(
            agent_step_runs(&items, false).is_empty(),
            "{:?} did not break the run",
            breaker.kind
        );
    }
    // The breakers themselves stay visible: a notice in the middle of
    // six members leaves one run after it.
    let items = vec![
        read(),
        read(),
        step_item(ItemKind::Notice),
        read(),
        read(),
        read(),
    ];
    let runs = agent_step_runs(&items, false);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].start, 3, "the run starts after the notice");
    assert_eq!(runs[0].len, 3);
}

/// Window dock task STEP 4: the fold line's text — the task's example,
/// zero parts out, singulars, and the worked time left out under 5
/// seconds.
#[test]
fn the_fold_line_text() {
    assert_eq!(
        step_run_text(9, Some("4m 12s"), 9, 6, 5),
        "Worked 4m 12s · read 9 files, 6 searches, 5 commands"
    );
    // Zero parts go out.
    assert_eq!(
        step_run_text(1, Some("12s"), 1, 0, 0),
        "Worked 12s · read 1 file"
    );
    assert_eq!(step_run_text(2, None, 0, 2, 0), "2 searches");
    // No time and no counts: the length.
    assert_eq!(step_run_text(3, None, 0, 0, 0), "3 steps");
    // The duration label's shapes.
    assert_eq!(run_duration_label(4 * 60_000 + 12_000), "4m 12s");
    assert_eq!(run_duration_label(4 * 60_000), "4m");
    assert_eq!(run_duration_label(12_000), "12s");
    assert_eq!(run_duration_label(3_600_000 + 5 * 60_000), "1h 5m");
}

/// Window dock task STEP 4: a run counts its tools and times itself
/// from the first item to the last result; under 5 seconds the worked
/// time goes out.
#[test]
fn a_run_counts_its_tools_and_times_itself() {
    let items = vec![
        step_tool("read", ToolStatus::Ok, Some(100_000)),
        step_tool("grep", ToolStatus::Ok, Some(101_000)),
        step_tool("bash", ToolStatus::Ok, Some(102_000)),
        step_tool("glob", ToolStatus::Ok, Some(252_000)), // 152 s later
    ];
    let runs = agent_step_runs(&items, false);
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!((run.reads, run.searches, run.commands), (1, 2, 1));
    assert_eq!(run.worked.as_deref(), Some("2m 32s"));
    assert_eq!(
        run.text,
        "Worked 2m 32s · read 1 file, 2 searches, 1 command"
    );
    // Under 5 s: no worked time.
    let items = vec![
        step_tool("read", ToolStatus::Ok, Some(100_000)),
        step_tool("grep", ToolStatus::Ok, Some(101_000)),
        step_tool("bash", ToolStatus::Ok, Some(102_000)),
    ];
    let run = &agent_step_runs(&items, false)[0];
    assert_eq!(run.worked, None);
    assert_eq!(run.text, "read 1 file, 1 search, 1 command");
}

/// Window dock task STEP 4: a run at the end of a turn that is still
/// running is not grouped; the same run groups once the turn ends. A
/// run that ended earlier still groups while the turn runs.
#[test]
fn a_running_turn_does_not_group_its_end_run() {
    let items = vec![
        step_item(ItemKind::Reasoning),
        step_tool("read", ToolStatus::Ok, None),
        step_tool("read", ToolStatus::Ok, None),
    ];
    assert!(
        agent_step_runs(&items, true).is_empty(),
        "the running turn's end run is not grouped"
    );
    assert_eq!(agent_step_runs(&items, false).len(), 1);
    // A run that ended before the turn's end still groups while running.
    let mut items = items;
    items.push(step_item(ItemKind::AssistantText));
    assert_eq!(agent_step_runs(&items, true).len(), 1);
}

/// Window dock task STEP 4: a saved session folds — events carry their
/// times, the rows take them, and the run groups with its worked time
/// from the first item to the last result.
#[test]
fn a_saved_session_folds_grouped_steps() {
    let mut st = ChatState::new("");
    let event = |millis: u64, ty: &str, data: Value| {
        json!({ "type": ty, "seq": 1, "time": millis, "data": data })
    };
    st.apply(AppMsg::Event(event(
        0,
        "user/message",
        json!({ "turn": 1, "step": 1, "source": { "kind": "user" },
                "content": [ { "type": "text", "text": "work" } ] }),
    )));
    st.apply(AppMsg::Event(event(
        1_000,
        "assistant/message",
        json!({ "turn": 1, "step": 1, "message": { "role": "assistant",
                "content": [ { "type": "reasoning", "text": "Let me look." } ] } }),
    )));
    // Three calls, the last one's result 4m 12s after the first item.
    for (call_ms, result_ms, call_id, name) in [
        (2_000, 2_500, "c1", "read"),
        (100_000, 100_500, "c2", "grep"),
        (252_500, 253_000, "c3", "bash"),
    ] {
        st.apply(AppMsg::Event(event(
            call_ms,
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": call_id, "name": name,
                    "arguments": {} }),
        )));
        st.apply(AppMsg::Event(event(
            result_ms,
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": { "role": "tool",
                    "toolCallId": call_id, "isError": false,
                    "content": [ { "type": "text", "text": "ok" } ] } }),
        )));
    }
    // The rows took their event times; the tool rows the last result's.
    assert_eq!(st.items[1].time, Some(1_000), "the reasoning row");
    assert_eq!(st.items[2].time, Some(2_500), "the first result");
    assert_eq!(st.items[4].time, Some(253_000), "the last result");
    let runs = agent_step_runs(&st.items, st.turn_running());
    assert_eq!(runs.len(), 1, "the three calls group: {:?}", runs);
    let run = &runs[0];
    assert_eq!(run.start, 1, "the run starts at the reasoning row");
    assert_eq!(run.len, 4);
    assert_eq!(run.worked.as_deref(), Some("4m 12s"));
    assert_eq!(
        run.text,
        "Worked 4m 12s · read 1 file, 1 search, 1 command"
    );
}

/// Window dock task STEP 4: the open state lives on the session, keyed
/// by the run's start — a click opens, another closes, and new messages
/// leave the mark where it is.
#[test]
fn open_and_close_survive_new_messages() {
    let mut st = ChatState::new("");
    st.items.push(step_item(ItemKind::Reasoning));
    st.items.push(step_tool("read", ToolStatus::Ok, None));
    st.items.push(step_tool("read", ToolStatus::Ok, None));
    let runs = agent_step_runs(&st.items, false);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].start, 0);
    assert!(!st.step_run_open(0), "a run starts closed");
    assert!(st.toggle_step_run(0), "a click opens it");
    assert!(st.step_run_open(0));
    // New messages leave the mark where it is.
    st.items.push(step_item(ItemKind::AssistantText));
    st.items.push(step_tool("grep", ToolStatus::Ok, None));
    st.items.push(step_tool("grep", ToolStatus::Ok, None));
    st.items.push(step_tool("grep", ToolStatus::Ok, None));
    assert!(
        st.step_run_open(0),
        "the open run survived the new messages"
    );
    let runs = agent_step_runs(&st.items, false);
    assert_eq!(runs.len(), 2);
    assert!(!st.step_run_open(runs[1].start), "the new run starts closed");
    // A second click closes it.
    assert!(!st.toggle_step_run(0));
    assert!(!st.step_run_open(0));
}

// ---- Tool call time piece 1: the row's time text -------------------

/// Tool call time piece 1, fixed times only (no waiting): a `tool/call`
/// and its `tool/result` at known milliseconds; the text comes from
/// `tool_time_text` on the folded state.
#[test]
fn tool_time_text_shows_only_five_seconds_and_up() {
    let event = |millis: u64, ty: &str, data: Value| {
        json!({ "type": ty, "seq": 1, "time": millis, "data": data })
    };
    let call = |millis: u64, call_id: &str| {
        event(
            millis,
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": call_id, "name": "bash",
                    "arguments": {} }),
        )
    };
    let result = |millis: u64, call_id: &str| {
        event(
            millis,
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": { "role": "tool",
                    "toolCallId": call_id, "isError": false,
                    "content": [ { "type": "text", "text": "ok" } ] } }),
        )
    };
    let tool_of = |st: &ChatState| st.items[0].tool.clone().expect("the tool row");

    // 4 s running → nothing.
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(call(10_000, "c1")));
    let tool = tool_of(&st);
    assert_eq!(tool.started_at, Some(10_000), "the call keeps its event time");
    assert_eq!(tool.duration_ms, None, "a running call has no duration yet");
    assert_eq!(
        tool_time_text(&tool, Some(14_000)),
        None,
        "4 s running shows nothing"
    );

    // 12 s ended → "12 s".
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(call(10_000, "c1")));
    st.apply(AppMsg::Event(result(22_000, "c1")));
    let tool = tool_of(&st);
    assert_eq!(tool.duration_ms, Some(12_000), "result time minus call time");
    assert_eq!(
        tool_time_text(&tool, None),
        Some("12 s".to_string()),
        "12 s ended shows its seconds"
    );

    // 65 s ended → "1m 05s".
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(call(10_000, "c1")));
    st.apply(AppMsg::Event(result(75_000, "c1")));
    let tool = tool_of(&st);
    assert_eq!(
        tool_time_text(&tool, None),
        Some("1m 05s".to_string()),
        "from one minute, minutes with zero-padded seconds"
    );

    // 3 s ended → nothing.
    let mut st = ChatState::new("");
    st.apply(AppMsg::Event(call(10_000, "c1")));
    st.apply(AppMsg::Event(result(13_000, "c1")));
    let tool = tool_of(&st);
    assert_eq!(tool.duration_ms, Some(3_000));
    assert_eq!(
        tool_time_text(&tool, None),
        None,
        "an ended call under 5 s shows nothing"
    );
}

/// Tool call time piece 1: a session read again from disk replays the
/// same events through `apply_event`, so the final times match the live
/// ones — the row keeps its `time` and the call keeps both fields.
#[test]
fn tool_time_survives_a_reload_of_the_same_events() {
    let event = |millis: u64, ty: &str, data: Value| {
        json!({ "type": ty, "seq": 1, "time": millis, "data": data })
    };
    let events = vec![
        event(
            10_000,
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                    "arguments": {} }),
        ),
        event(
            75_000,
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": { "role": "tool",
                    "toolCallId": "c1", "isError": false,
                    "content": [ { "type": "text", "text": "ok" } ] } }),
        ),
    ];
    let fold = |events: Vec<Value>| {
        let mut st = ChatState::new("");
        for env in events {
            st.apply(AppMsg::Event(env));
        }
        st
    };
    let live = fold(events.clone());
    let replay = fold(events);
    assert_eq!(
        live.items[0].time,
        replay.items[0].time,
        "the row keeps the same event time on reload"
    );
    let live_tool = live.items[0].tool.as_ref().expect("the tool row");
    let replay_tool = replay.items[0].tool.as_ref().expect("the tool row");
    assert_eq!(live_tool.started_at, replay_tool.started_at);
    assert_eq!(live_tool.duration_ms, replay_tool.duration_ms);
    assert_eq!(live_tool.started_at, Some(10_000));
    assert_eq!(live_tool.duration_ms, Some(65_000));
    assert_eq!(live.items[0].time, Some(75_000));
}
