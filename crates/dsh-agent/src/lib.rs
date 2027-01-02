//! Rebuilds dsh's model requests byte for byte, reproducing the bodies the
//! recording proxy captured (piece 8): the first request and every request of
//! a 5-step conversation (scratch/llm-rec-minimal/001..005-request.json).
//!
//! Body layout mirrors those fixtures: top-level keys in the order
//! model, messages, stream, stream_options, store, max_completion_tokens,
//! tools, reasoning_effort; compact JSON (no spaces after `,` or `:`);
//! strings as raw UTF-8 (no \uXXXX escaping). JSON is produced only in this
//! crate: [`conversation`] writes it, appending message by message.

pub mod agent_loop;
pub mod approval;
pub mod bash_output;
pub mod compaction;
pub mod conversation;
pub mod escalation;
pub mod forget;
pub mod images;
pub mod instructions;
pub mod jobs;
pub mod live;
pub mod local_tools;
pub mod notebook;
pub mod pairturn;
pub mod read_output;
pub mod repeat;
pub mod repeat_notice;
pub mod search_notice;
pub mod serve;
pub mod session_log;
pub mod session_store;
pub mod snapshot;
pub mod todo;
pub mod todo_tools;

/// The parts of a request head that stay fixed within a conversation.
pub struct RequestHead {
    pub model: String,
    pub max_completion_tokens: u32,
    pub reasoning_effort: String,
}

/// One tool call of an assistant message. On the wire:
/// `{"id":...,"type":"function","function":{"name":...,"arguments":...}}`
/// where `arguments` is a JSON string and `type` is always `"function"`.
#[derive(Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// A conversation message after the developer one. The developer message is
/// the built-in asset, never part of the history.
///
/// Shapes come from scratch/llm-rec-minimal/002..005-request.json:
/// - user: `{"role":"user","content":<string>}`
/// - assistant: `{"role":"assistant","content":<string|null>,
///   "reasoning_content":<string>,"tool_calls":[...]}` —
///   `content` is null when the step had no text, the reasoning
///   text is sent back in `reasoning_content`.
/// - tool: `{"role":"tool","content":<string>,"tool_call_id":<string>}` —
///   `content` is the tool output as text; there is no `name` key.
pub enum Message {
    User(String),
    Assistant {
        content: Option<String>,
        reasoning_content: String,
        tool_calls: Vec<ToolCall>,
    },
    ToolResult {
        content: String,
        tool_call_id: String,
    },
}

/// The time-line user message.
///
/// Comparing the two recorded sessions (scratch/llm-rec-minimal and
/// scratch/llm-rec-cache): only the timestamp changed between sessions;
/// turn, step and zone were identical in both, and the other two lines are
/// fixed text. Within one conversation the line never changes: the five
/// recorded requests all carry the identical step-1 time line. Hence the
/// only varying fields are those below.
pub fn time_line(turn: u32, step: u32, timestamp: &str, zone: &str) -> String {
    format!(
        "Time sampled while preparing turn {turn}, step {step}: {timestamp}[{zone}]\nBrowser time zone for this request: unavailable. Ask the user to clarify otherwise-unqualified dates and times.\nElapsed since the preceding model-visible message: unavailable."
    )
}

/// JSON-encode a string the way dsh's body does: compact, standard escapes
/// for `"` `\` and control characters, non-ASCII left as raw UTF-8.
pub(crate) fn json_string(s: &str) -> String {
    serde_json::to_string(s).expect("a &str is always JSON-encodable")
}

/// Builds a full request body: the developer message first, then the history
/// in order, with dsh's exact key order and empty-field rules, compact.
///
/// The writing lives in [`Conversation`], which grows the text by appending;
/// this is the one-shot form: open, push each message, hand over the text.
pub fn build_request(history: &[Message], head: &RequestHead) -> String {
    let mut conversation = conversation::Conversation::new(head);
    for message in history {
        conversation.push(message);
    }
    conversation.into_request()
}

pub struct RequestInput {
    pub model: String,
    pub task: String,
    pub runtime_context: String,
    pub time_line: String,
    pub max_completion_tokens: u32,
    pub reasoning_effort: String,
}

/// Builds dsh's first request: three user messages (task, runtime context,
/// time line) after the developer one.
pub fn build_first_request(input: &RequestInput) -> String {
    let head = RequestHead {
        model: input.model.clone(),
        max_completion_tokens: input.max_completion_tokens,
        reasoning_effort: input.reasoning_effort.clone(),
    };
    let history = vec![
        Message::User(input.task.clone()),
        Message::User(input.runtime_context.clone()),
        Message::User(input.time_line.clone()),
    ];
    build_request(&history, &head)
}
