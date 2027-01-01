//! The request text of one conversation, grown by appending.
//!
//! Why this shape: a client that rebuilds the whole request body at every
//! model step serializes every message again each time, so the total work
//! over a conversation of n messages grows with the square of n. Here the
//! head and the tail are written once and each message is serialized once,
//! when it is pushed: producing the request for step k costs only writing
//! the tail, so the total work grows linearly with the conversation.

use crate::compaction::CHECKPOINT_PREAMBLE;
use crate::notebook::NOTEBOOK_HEAD;
use crate::{Message, RequestHead, json_string};
use std::path::{Path, PathBuf};

/// What one pushed message was, for the compaction range selection: the
/// tail of a compacted conversation never starts mid tool-call/result
/// group, so the kind tells the compactor which messages may anchor it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    User,
    Assistant {
        tool_calls: usize,
    },
    ToolResult,
}

/// The byte range and kind of one pushed message: `start` is the offset of
/// the message's first byte (the comma before it stays outside), `end` the
/// offset just past its last byte.
#[derive(Debug, Clone, Copy)]
pub struct MessageSpan {
    pub start: usize,
    pub end: usize,
    pub kind: MessageKind,
    /// The bytes of the message's serialized `reasoning_content` value —
    /// the quoted JSON string the request carries — for an assistant
    /// message, 0 for every other message: the `thinking` figure of
    /// [`Conversation::parts`].
    pub thinking: usize,
}

/// What fills the context, in bytes per category: the six figures of
/// [`Conversation::parts`], and they add up to the length of the whole
/// request (the head, every message with the comma before it, and the
/// tail):
///
/// - `rules`: the head (everything before the first message), the tail
///   with the tools, and the user messages the engine writes — the
///   content that starts with `<system-reminder>` or with `Time sampled
///   while preparing`, and the todo, repeat and auto-continue reminders;
/// - `yours`: the other user messages — what the user typed;
/// - `notes`: the user messages that start with
///   [`CHECKPOINT_PREAMBLE`](crate::compaction::CHECKPOINT_PREAMBLE) or
///   with [`NOTEBOOK_HEAD`](crate::notebook::NOTEBOOK_HEAD);
/// - `thinking`: the `thinking` bytes of the assistant messages;
/// - `actions`: the rest of the assistant messages — their text and tool
///   calls;
/// - `files`: the tool results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContextParts {
    pub rules: usize,
    pub yours: usize,
    pub notes: usize,
    pub thinking: usize,
    pub actions: usize,
    pub files: usize,
}

/// The whole tokens per category of one step, in proportion to the bytes
/// of [`ContextParts`]: [`split_tokens`] splits the step's real total over
/// the six, and they add up exactly to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContextTokens {
    pub rules: u64,
    pub yours: u64,
    pub notes: u64,
    pub thinking: u64,
    pub actions: u64,
    pub files: u64,
}

/// The request text of one conversation, grown by appending.
///
/// The text is the request itself: from "{" through the developer message,
/// then one message per [`Conversation::push`], then the fixed tail. The
/// messages offset marks where the messages end, so [`Conversation::request`]
/// can drop the tail it appended last time and append it again: calling it
/// twice gives the same bytes.
pub struct Conversation {
    /// The request text so far: from "{" through the last message pushed.
    text: String,
    /// The offset in `text` where the messages end: everything before is
    /// the head (through the developer message) plus every message pushed
    /// so far, and nothing else.
    messages_end: usize,
    /// One span per pushed message, in push order (piece 9): the compactor
    /// selects and splices whole messages by these offsets.
    spans: Vec<MessageSpan>,
    /// Everything after the last message, from "]" to the final "}",
    /// built once in [`Conversation::new`].
    tail: String,
    /// The tail's text up to and including `"max_completion_tokens":`, and
    /// the text from `,"tools":` to the final "}" (piece 9): the summarization
    /// request reuses the same tail with a different token cap.
    tail_prefix: String,
    tail_suffix: String,
    /// The tail's token cap, kept so [`Conversation::set_reasoning_effort`]
    /// (piece 10 step 6) can rebuild the tail without reparsing it.
    max_completion_tokens: u32,
    /// The tools array the request carries, built once in
    /// [`Conversation::new_with_exe`]: the `tools.json` asset, or with the
    /// `todo_write` tool inserted when the binary turned the task list on,
    /// and with the three job tools inserted when it turned background
    /// commands on. [`Conversation::set_reasoning_effort`] rebuilds the tail
    /// with this same string, so the tool list never changes mid-session.
    tools_json: String,
}

impl Conversation {
    /// Opens a conversation with `head`: writes the text from "{" up to and
    /// including the developer message, and builds the tail once.
    pub fn new(head: &RequestHead) -> Self {
        Self::new_with_exe(head, std::env::current_exe().ok().as_deref(), None, false, false)
    }

    /// Opens the conversation with `exe` as the running executable: when a
    /// `dsh-web` binary sits beside it, the web-access text is appended to
    /// the developer message (quoted with the absolute path of that binary),
    /// and when `library` names a library folder (piece B3), the library text
    /// follows (quoted with the absolute path of its `src/cli.py`). The text
    /// is fixed at creation time and stays the same for the whole session and
    /// after `session/resume`. The binary decides where the library is;
    /// `Conversation::new` and the tests never look at `$HOME` themselves, so
    /// without a library passed in the requests stay byte-identical.
    pub fn new_with_exe(
        head: &RequestHead,
        exe: Option<&Path>,
        library: Option<&Path>,
        todo: bool,
        background_jobs: bool,
    ) -> Self {
        let developer = developer_message(exe, library);
        // The tools array: the asset byte for byte, or with the `todo_write`
        // tool inserted when the binary turned the task list on, and with the
        // three job tools inserted when it turned background commands on.
        // Without the flags this is the exact string every request carried
        // before, so the recorded fixtures stay byte-identical.
        let tools = tools_json(todo, background_jobs);

        let mut text = String::with_capacity(32_000);
        text.push('{');
        text.push_str("\"model\":");
        text.push_str(&json_string(&head.model));
        text.push_str(",\"messages\":[");
        text.push_str("{\"role\":\"developer\",\"content\":");
        text.push_str(&json_string(&developer));
        text.push('}');
        let messages_end = text.len();

        let mut tail_prefix = String::new();
        tail_prefix.push(']');
        tail_prefix.push_str(",\"stream\":true");
        tail_prefix.push_str(",\"stream_options\":{\"include_usage\":true}");
        tail_prefix.push_str(",\"store\":false");
        tail_prefix.push_str(",\"max_completion_tokens\":");
        let mut tail_suffix = String::new();
        build_tail_suffix(&mut tail_suffix, &tools, &head.reasoning_effort);
        let tail = format!(
            "{tail_prefix}{}{tail_suffix}",
            head.max_completion_tokens
        );

        Conversation {
            text,
            messages_end,
            spans: Vec::new(),
            tail,
            tail_prefix,
            tail_suffix,
            max_completion_tokens: head.max_completion_tokens,
            tools_json: tools,
        }
    }

    /// Piece 10 step 6: changes the conversation's `reasoning_effort` for
    /// every request from now on. Only the tail is rebuilt — the messages
    /// keep their bytes, and the summarization tail follows the new effort
    /// too, because it reuses `tail_suffix`. A running turn is untouched:
    /// the caller applies this when the worker claims the next prompt.
    pub fn set_reasoning_effort(&mut self, effort: &str) {
        let mut tail_suffix = String::new();
        build_tail_suffix(&mut tail_suffix, &self.tools_json, effort);
        self.tail = format!(
            "{}{}{}",
            self.tail_prefix, self.max_completion_tokens, tail_suffix
        );
        self.tail_suffix = tail_suffix;
    }

    /// Appends one message after the last one: truncates the text back to
    /// the messages offset (dropping any tail a previous [`Conversation::request`]
    /// appended), writes "," and the message, and moves the offset. Earlier
    /// messages are never serialized again.
    pub fn push(&mut self, message: &Message) {
        self.text.truncate(self.messages_end);
        self.text.push(',');
        let start = self.text.len();
        write_message(&mut self.text, message);
        let end = self.text.len();
        self.messages_end = end;
        self.spans.push(MessageSpan {
            start,
            end,
            kind: kind_of(message),
            thinking: thinking_bytes(message),
        });
    }

    /// The full request text: truncates to the messages offset, appends the
    /// tail, and returns the text. Calling it twice gives the same bytes.
    pub fn request(&mut self) -> &str {
        self.text.truncate(self.messages_end);
        self.text.push_str(&self.tail);
        &self.text
    }

    /// The same text as [`Conversation::request`], owned.
    pub fn into_request(self) -> String {
        let Conversation {
            mut text,
            messages_end,
            spans: _,
            tail,
            tail_prefix: _,
            tail_suffix: _,
            max_completion_tokens: _,
            tools_json: _,
        } = self;
        text.truncate(messages_end);
        text.push_str(&tail);
        text
    }

    /// The offset where the messages end (piece 9): the compaction estimator
    /// prices what was pushed since the last request by this offset's growth.
    pub fn messages_end(&self) -> usize {
        self.messages_end
    }

    /// One span per pushed message, in push order (piece 9).
    pub fn message_spans(&self) -> &[MessageSpan] {
        &self.spans
    }

    /// What fills the context, in bytes per category: the six figures of
    /// [`ContextParts`], and they add up to the length of the whole request
    /// — the head, every message with the comma before it, and the tail.
    ///
    /// The categories:
    /// - `rules`: the head (everything before the first message), the tail
    ///   with the tools, and the user messages the engine writes — the
    ///   content that starts with `<system-reminder>` or with `Time sampled
    ///   while preparing`, and the todo, repeat and auto-continue reminders;
    /// - `yours`: the other user messages — what the user typed;
    /// - `notes`: the user messages that start with the checkpoint preamble
    ///   or with the notebook head;
    /// - `thinking`: the `thinking` bytes of the assistant messages;
    /// - `actions`: the rest of the assistant messages — their text and tool
    ///   calls;
    /// - `files`: the tool results.
    ///
    /// The start of a message content is JSON-escaped text: the category
    /// compares the content against the escaped prefix of each engine text
    /// and never parses the message.
    pub fn parts(&self) -> ContextParts {
        let mut parts = ContextParts::default();
        // The head: everything before the first message — the comma before
        // the first message belongs to the head — plus the tail with the
        // tools. Both are rules, whatever the messages carry.
        let head = self
            .spans
            .first()
            .map_or(self.messages_end, |span| span.start - 1);
        parts.rules += head + self.tail.len();
        for span in &self.spans {
            // The message and the comma that precedes it: every byte of the
            // request belongs to exactly one message's figure.
            let bytes = span.end - span.start + 1;
            match span.kind {
                MessageKind::ToolResult => parts.files += bytes,
                MessageKind::Assistant { .. } => {
                    parts.thinking += span.thinking;
                    parts.actions += bytes - span.thinking;
                }
                MessageKind::User => match classify_user(&self.text[span.start..span.end]) {
                    UserText::Rules => parts.rules += bytes,
                    UserText::Note => parts.notes += bytes,
                    UserText::Yours => parts.yours += bytes,
                },
            }
        }
        parts
    }

    /// The tool results of the conversation, in push order: each result's
    /// message index and its bytes with the comma before it, as
    /// [`Conversation::parts`] counts them. The context detail weighs what
    /// stands in the context now: a result a prune cut or turned into a card
    /// weighs what is left of it, because the rewrite replaced its bytes.
    pub fn result_sizes(&self) -> Vec<(usize, usize)> {
        self.spans
            .iter()
            .enumerate()
            .filter(|(_, span)| span.kind == MessageKind::ToolResult)
            .map(|(index, span)| (index, span.end - span.start + 1))
            .collect()
    }

    /// The summarization request of one compaction (piece 9): the exact
    /// bytes of the conversation up to the end of the compacted range
    /// (`end_offset`), then the instruction as the final user message, then
    /// the same tail with `max_completion_tokens` — the same tools and
    /// effort, so the call is a genuine prefix of the last routed request
    /// and the provider's KV cache is reused (dsh's summarizer.ts). The
    /// effort is the session's: Qwen4's chat template renders it into the
    /// first system message, so a different effort would share no prefix at
    /// all and the provider would re-read the whole conversation.
    pub fn summary_request(
        &self,
        end_offset: usize,
        max_completion_tokens: u32,
        instruction: &str,
    ) -> String {
        let mut out = String::with_capacity(end_offset + instruction.len() + 1_024);
        out.push_str(&self.text[..end_offset]);
        out.push(',');
        out.push_str("{\"role\":\"user\",\"content\":");
        out.push_str(&json_string(instruction));
        out.push('}');
        out.push_str(&self.tail_with(max_completion_tokens));
        out
    }

    /// The note request before a prune (2026-12-27): [`Conversation::
    /// summary_request`] up to the end of the messages, with the instruction
    /// as the final user message, and one more field — `"skip_thought":true`
    /// — as the last field of the body, so the reply carries no reasoning.
    /// Everything before the instruction keeps its bytes, so the prompt cache
    /// matches.
    pub fn note_request(&self, max_completion_tokens: u32, instruction: &str) -> String {
        let mut out = self.summary_request(self.messages_end, max_completion_tokens, instruction);
        // `skip_thought` rides after the last field, before the closing brace.
        let len = out.len();
        out.truncate(len - 1);
        out.push_str(",\"skip_thought\":true}");
        out
    }

    /// The tail with a different `max_completion_tokens` (piece 9).
    pub fn tail_with(&self, max_completion_tokens: u32) -> String {
        format!(
            "{tail_prefix}{max_completion_tokens}{tail_suffix}",
            tail_prefix = self.tail_prefix,
            tail_suffix = self.tail_suffix,
        )
    }

    /// Replaces the byte range `[start_offset, end_offset)` — whole messages,
    /// from the first byte of one to the last byte of another — with
    /// `message`, spliced in place (piece 9): the comma before the range
    /// stays, everything after the range keeps its bytes, and the kept
    /// messages are never re-serialized.
    pub fn splice(&mut self, start_offset: usize, end_offset: usize, message: &Message) {
        let mut checkpoint = String::new();
        write_message(&mut checkpoint, message);
        let old_end = self.messages_end;
        self.text.replace_range(start_offset..end_offset, &checkpoint);
        let delta = checkpoint.len() as isize - (end_offset - start_offset) as isize;
        self.messages_end = (old_end as isize + delta) as usize;
        // Fix the spans: the ones entirely before the range stay, the range
        // is replaced by the checkpoint, and the ones after it shift by the
        // size change. The range covers whole messages, so no span straddles
        // a boundary.
        let old_spans = std::mem::take(&mut self.spans);
        let mut spans = Vec::with_capacity(old_spans.len());
        let mut inserted = false;
        for span in old_spans {
            if span.end <= start_offset {
                spans.push(span);
            } else if span.start >= end_offset {
                if !inserted {
                    spans.push(MessageSpan {
                        start: start_offset,
                        end: start_offset + checkpoint.len(),
                        kind: kind_of(message),
                        thinking: thinking_bytes(message),
                    });
                    inserted = true;
                }
                spans.push(MessageSpan {
                    start: (span.start as isize + delta) as usize,
                    end: (span.end as isize + delta) as usize,
                    kind: span.kind,
                    thinking: span.thinking,
                });
            }
        }
        if !inserted {
            spans.push(MessageSpan {
                start: start_offset,
                end: start_offset + checkpoint.len(),
                kind: kind_of(message),
                thinking: thinking_bytes(message),
            });
        }
        self.spans = spans;
    }
}

/// What a message was, for the compaction range selection.
fn kind_of(message: &Message) -> MessageKind {
    match message {
        Message::User(_) => MessageKind::User,
        Message::Assistant { tool_calls, .. } => MessageKind::Assistant {
            tool_calls: tool_calls.len(),
        },
        Message::ToolResult { .. } => MessageKind::ToolResult,
    }
}

/// The bytes of the serialized `reasoning_content` value of one message —
/// the quoted JSON string the request carries, exactly what
/// [`Conversation::parts`] counts as thinking — and 0 for every message
/// that is not an assistant one.
fn thinking_bytes(message: &Message) -> usize {
    match message {
        Message::Assistant {
            reasoning_content, ..
        } => json_string(reasoning_content).len(),
        _ => 0,
    }
}

/// What one user message is, for [`Conversation::parts`]: the engine's
/// text, a note, or the user's.
enum UserText {
    Rules,
    Note,
    Yours,
}

/// The fixed bytes before a user message's content value: the serialized
/// message starts with exactly this, then the JSON-escaped content.
const USER_CONTENT_PREFIX: &str = "{\"role\":\"user\",\"content\":";

/// The prefixes of the user messages the engine writes: the content that
/// starts with one is a rule, not the user's. The todo reminder starts
/// with `<system-reminder>` like the runtime context and the agent
/// instructions do; the repeat reminder carries dsh's two texts; the
/// failure repeater's note carries its fixed first sentence; the
/// auto-continue notice carries its one text. The time line is the
/// `Time sampled while preparing` line.
const ENGINE_USER_PREFIXES: [&str; 6] = [
    "<system-reminder>",
    "Time sampled while preparing",
    "You are repeating the exact same tool call",
    "Repeated tool call detected:",
    "The same failure came back",
    "Your last reply was cut by the token limit",
];

/// What one user message is, by the start of its content. The text after
/// the fixed `{"role":"user","content":` prefix is the content value: the
/// opening quote, then the JSON-escaped content. Escaping is character by
/// character, so a content that starts with a prefix serializes to a value
/// that starts with the opening quote plus the escaped prefix — and the
/// category compares against that, never parsing the message.
fn classify_user(message: &str) -> UserText {
    let content = &message[USER_CONTENT_PREFIX.len()..];
    if ENGINE_USER_PREFIXES
        .iter()
        .any(|prefix| content.starts_with(&escaped_start(prefix)))
    {
        return UserText::Rules;
    }
    if content.starts_with(&escaped_start(CHECKPOINT_PREAMBLE))
        || content.starts_with(&escaped_start(NOTEBOOK_HEAD))
    {
        return UserText::Note;
    }
    UserText::Yours
}

/// The start of the serialized content value of a content that begins with
/// `prefix`: the opening quote plus the JSON-escaped prefix — the quoted
/// prefix without its closing quote, which a longer content does not carry
/// there.
fn escaped_start(prefix: &str) -> String {
    let quoted = json_string(prefix);
    quoted[..quoted.len() - 1].to_string()
}

/// The whole tokens per category, in proportion to the bytes: each
/// category gets the floor of its share of `total`, and the rounding rest
/// goes to the largest one — the category with the most bytes, ties to
/// the first in declaration order — so the six add up exactly to
/// `total`. A split of no bytes at all stays all zero; a real request
/// always carries the head and the tail, so that never happens.
pub fn split_tokens(parts: &ContextParts, total: u64) -> ContextTokens {
    let bytes = [
        parts.rules,
        parts.yours,
        parts.notes,
        parts.thinking,
        parts.actions,
        parts.files,
    ];
    let sum: usize = bytes.iter().sum();
    if sum == 0 || total == 0 {
        return ContextTokens::default();
    }
    let sum = sum as u64;
    let mut tokens = [0u64; 6];
    let mut floor = 0u64;
    for (index, byte) in bytes.iter().enumerate() {
        // u128 so a huge total never overflows the share.
        tokens[index] = (total as u128 * *byte as u128 / sum as u128) as u64;
        floor += tokens[index];
    }
    // The rounding rest goes to the largest one.
    let mut largest = 0;
    for index in 1..bytes.len() {
        if bytes[index] > bytes[largest] {
            largest = index;
        }
    }
    tokens[largest] += total - floor;
    ContextTokens {
        rules: tokens[0],
        yours: tokens[1],
        notes: tokens[2],
        thinking: tokens[3],
        actions: tokens[4],
        files: tokens[5],
    }
}

/// The tail from `,"tools":` to the final "}" (piece 9): the tools asset
/// and the reasoning effort, in dsh's key order. Shared by
/// [`Conversation::new`] and [`Conversation::set_reasoning_effort`] so a
/// rebuilt tail keeps the same bytes apart from the effort value.
fn build_tail_suffix(out: &mut String, tools: &str, effort: &str) {
    out.push_str(",\"tools\":");
    // Inserted as raw JSON; never re-serialized.
    out.push_str(tools);
    out.push_str(",\"reasoning_effort\":");
    out.push_str(&json_string(effort));
    out.push('}');
}

/// The tools array a request carries: the `tools.json` asset byte for byte
/// when the task list and background commands are off, or with the
/// `todo_write` tool inserted in its alphabetical slot (between `read_image`
/// and `write`) and the three job tools in theirs (between `grep` and
/// `read`) when the binary turned them on. The asset is a compact one-line
/// array; the insertions anchor on the following tool's start so the result
/// stays compact and in order.
fn tools_json(todo: bool, background_jobs: bool) -> String {
    let base = include_str!("assets/tools.json");
    let mut out = base.to_string();
    if background_jobs {
        // dsh's order: job_kill, job_list and job_output ride between
        // `grep` and `read`, compact, as one insertion.
        let anchor = ",{\"type\":\"function\",\"function\":{\"name\":\"read\"";
        let jobs = crate::jobs::JOB_TOOLS_JSON;
        match out.find(anchor) {
            Some(index) => {
                let mut inserted = String::with_capacity(out.len() + jobs.len() + 1);
                inserted.push_str(&out[..index]);
                inserted.push(',');
                inserted.push_str(jobs);
                inserted.push_str(&out[index..]);
                out = inserted;
            }
            // The anchor is a build-time invariant of the asset; if it ever
            // moves, append the tools before the closing bracket rather than
            // drop them.
            None => {
                let mut inserted = String::with_capacity(out.len() + jobs.len() + 2);
                inserted.push_str(&out[..out.len() - 1]);
                inserted.push(',');
                inserted.push_str(jobs);
                inserted.push(']');
                out = inserted;
            }
        }
    }
    if !todo {
        return out;
    }
    let anchor = ",{\"type\":\"function\",\"function\":{\"name\":\"write\"";
    let todo = crate::todo::TODO_TOOL_JSON;
    match out.find(anchor) {
        Some(index) => {
            let mut inserted = String::with_capacity(out.len() + todo.len() + 1);
            inserted.push_str(&out[..index]);
            inserted.push(',');
            inserted.push_str(todo);
            inserted.push_str(&out[index..]);
            inserted
        }
        // The anchor is a build-time invariant of the asset; if it ever moves,
        // append the tool before the closing bracket rather than drop it.
        None => {
            let mut inserted = String::with_capacity(out.len() + todo.len() + 2);
            inserted.push_str(&out[..out.len() - 1]);
            inserted.push(',');
            inserted.push_str(todo);
            inserted.push(']');
            inserted
        }
    }
}

/// Writes one message after the developer one, in dsh's exact key order and
/// empty-field rules: no leading comma here, the caller writes it.
fn write_message(out: &mut String, message: &Message) {
    match message {
        Message::User(content) => {
            out.push_str("{\"role\":\"user\",\"content\":");
            out.push_str(&json_string(content));
            out.push('}');
        }
        Message::Assistant {
            content,
            reasoning_content,
            tool_calls,
        } => {
            out.push_str("{\"role\":\"assistant\",\"content\":");
            match content {
                Some(text) => out.push_str(&json_string(text)),
                None => out.push_str("null"),
            }
            out.push_str(",\"reasoning_content\":");
            out.push_str(&json_string(reasoning_content));
            out.push_str(",\"tool_calls\":[");
            for (index, call) in tool_calls.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str("{\"id\":");
                out.push_str(&json_string(&call.id));
                out.push_str(",\"type\":\"function\",\"function\":{\"name\":");
                out.push_str(&json_string(&call.name));
                out.push_str(",\"arguments\":");
                out.push_str(&json_string(&call.arguments));
                out.push_str("}}");
            }
            out.push_str("]}");
        }
        Message::ToolResult {
            content,
            tool_call_id,
        } => {
            out.push_str("{\"role\":\"tool\",\"content\":");
            out.push_str(&json_string(content));
            out.push_str(",\"tool_call_id\":");
            out.push_str(&json_string(tool_call_id));
            out.push('}');
        }
    }
}

/// The absolute path of the `dsh-web` binary beside `exe`, when it is a
/// readable file: the web-access text points at it.
pub fn web_binary_beside(exe: &Path) -> Option<PathBuf> {
    let binary = exe.parent()?.join("dsh-web");
    binary.is_file().then_some(binary)
}

/// Quotes a path for the shell when it needs it: bare when every character
/// is safe in both position and quoting, single-quoted with escaping
/// otherwise.
fn shell_quote(path: &str) -> String {
    let safe = !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c));
    if safe {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

/// The developer message for one conversation: `developer.txt`, and when a
/// `dsh-web` binary sits beside `exe` (the running executable) the web-access
/// text after a blank line, with `{DSH_WEB}` replaced by the absolute path of
/// that binary. When `library` names a library folder (piece B3), the library
/// text follows the web text (or `developer.txt` when there is no binary),
/// after a blank line, with `{LIBRARY}` replaced by the shell-quoted absolute
/// path of the folder's `src/cli.py`. Without a binary and without a library,
/// the message is `developer.txt` exactly.
pub fn developer_message(exe: Option<&Path>, library: Option<&Path>) -> String {
    let mut message = include_str!("assets/developer.txt").to_string();
    if let Some(binary) = exe.and_then(web_binary_beside) {
        let path = binary.to_string_lossy().into_owned();
        let quoted = shell_quote(&path);
        let web = include_str!("assets/web.txt").replace("{DSH_WEB}", &quoted);
        message = format!("{message}\n\n{web}");
    }
    if let Some(folder) = library {
        let cli = folder.join("src").join("cli.py");
        let quoted = shell_quote(&cli.to_string_lossy());
        let library = include_str!("assets/library.txt").replace("{LIBRARY}", &quoted);
        message = format!("{message}\n\n{library}");
    }
    message
}
