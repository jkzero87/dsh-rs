//! The request text of one conversation, grown by appending.
//!
//! Why this shape: a client that rebuilds the whole request body at every
//! model step serializes every message again each time, so the total work
//! over a conversation of n messages grows with the square of n. Here the
//! head and the tail are written once and each message is serialized once,
//! when it is pushed: producing the request for step k costs only writing
//! the tail, so the total work grows linearly with the conversation.

use crate::{Message, RequestHead, json_string};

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
    /// Everything after the last message, from "]" to the final "}",
    /// built once in [`Conversation::new`].
    tail: String,
}

impl Conversation {
    /// Opens a conversation with `head`: writes the text from "{" up to and
    /// including the developer message, and builds the tail once.
    pub fn new(head: &RequestHead) -> Self {
        let developer = include_str!("assets/developer.txt");
        let tools = include_str!("assets/tools.json");

        let mut text = String::with_capacity(32_000);
        text.push('{');
        text.push_str("\"model\":");
        text.push_str(&json_string(&head.model));
        text.push_str(",\"messages\":[");
        text.push_str("{\"role\":\"developer\",\"content\":");
        text.push_str(&json_string(developer));
        text.push('}');
        let messages_end = text.len();

        let mut tail = String::new();
        tail.push(']');
        tail.push_str(",\"stream\":true");
        tail.push_str(",\"stream_options\":{\"include_usage\":true}");
        tail.push_str(",\"store\":false");
        tail.push_str(",\"max_completion_tokens\":");
        tail.push_str(&head.max_completion_tokens.to_string());
        tail.push_str(",\"tools\":");
        // Inserted as raw JSON; never re-serialized.
        tail.push_str(tools);
        tail.push_str(",\"reasoning_effort\":");
        tail.push_str(&json_string(&head.reasoning_effort));
        tail.push('}');

        Conversation {
            text,
            messages_end,
            tail,
        }
    }

    /// Appends one message after the last one: truncates the text back to
    /// the messages offset (dropping any tail a previous [`Conversation::request`]
    /// appended), writes "," and the message, and moves the offset. Earlier
    /// messages are never serialized again.
    pub fn push(&mut self, message: &Message) {
        self.text.truncate(self.messages_end);
        self.text.push(',');
        write_message(&mut self.text, message);
        self.messages_end = self.text.len();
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
            tail,
        } = self;
        text.truncate(messages_end);
        text.push_str(&tail);
        text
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