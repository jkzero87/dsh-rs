//! Rebuilds dsh's model requests byte for byte, reproducing the bodies the
//! recording proxy captured (piece 8): the first request and every request of
//! a 5-step conversation (scratch/llm-rec-minimal/001..005-request.json).
//!
//! Body layout mirrors those fixtures: top-level keys in the order
//! model, messages, stream, stream_options, store, max_completion_tokens,
//! tools, reasoning_effort; compact JSON (no spaces after `,` or `:`);
//! strings as raw UTF-8 (no \uXXXX escaping). JSON is produced only here.

pub mod bash_output;
pub mod read_output;

/// The parts of a request head that stay fixed within a conversation.
pub struct RequestHead {
    pub model: String,
    pub max_completion_tokens: u32,
    pub reasoning_effort: String,
}

/// One tool call of an assistant message. On the wire:
/// `{"id":...,"type":"function","function":{"name":...,"arguments":...}}`
/// where `arguments` is a JSON string and `type` is always `"function"`.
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
fn json_string(s: &str) -> String {
    serde_json::to_string(s).expect("a &str is always JSON-encodable")
}

/// Builds a full request body: the developer message first, then the history
/// in order, with dsh's exact key order and empty-field rules, compact, in
/// one growing String.
pub fn build_request(history: &[Message], head: &RequestHead) -> String {
    let developer = include_str!("assets/developer.txt");
    let tools = include_str!("assets/tools.json");

    let mut s = String::with_capacity(32_000);
    s.push('{');
    s.push_str("\"model\":");
    s.push_str(&json_string(&head.model));
    s.push_str(",\"messages\":[");
    s.push_str("{\"role\":\"developer\",\"content\":");
    s.push_str(&json_string(developer));
    s.push('}');
    for message in history {
        match message {
            Message::User(content) => {
                s.push_str(",{\"role\":\"user\",\"content\":");
                s.push_str(&json_string(content));
                s.push('}');
            }
            Message::Assistant {
                content,
                reasoning_content,
                tool_calls,
            } => {
                s.push_str(",{\"role\":\"assistant\",\"content\":");
                match content {
                    Some(text) => s.push_str(&json_string(text)),
                    None => s.push_str("null"),
                }
                s.push_str(",\"reasoning_content\":");
                s.push_str(&json_string(reasoning_content));
                s.push_str(",\"tool_calls\":[");
                for (index, call) in tool_calls.iter().enumerate() {
                    if index > 0 {
                        s.push(',');
                    }
                    s.push_str("{\"id\":");
                    s.push_str(&json_string(&call.id));
                    s.push_str(",\"type\":\"function\",\"function\":{\"name\":");
                    s.push_str(&json_string(&call.name));
                    s.push_str(",\"arguments\":");
                    s.push_str(&json_string(&call.arguments));
                    s.push_str("}}");
                }
                s.push_str("]}");
            }
            Message::ToolResult {
                content,
                tool_call_id,
            } => {
                s.push_str(",{\"role\":\"tool\",\"content\":");
                s.push_str(&json_string(content));
                s.push_str(",\"tool_call_id\":");
                s.push_str(&json_string(tool_call_id));
                s.push('}');
            }
        }
    }
    s.push(']');
    s.push_str(",\"stream\":true");
    s.push_str(",\"stream_options\":{\"include_usage\":true}");
    s.push_str(",\"store\":false");
    s.push_str(",\"max_completion_tokens\":");
    s.push_str(&head.max_completion_tokens.to_string());
    s.push_str(",\"tools\":");
    // Inserted as raw JSON; never re-serialized.
    s.push_str(tools);
    s.push_str(",\"reasoning_effort\":");
    s.push_str(&json_string(&head.reasoning_effort));
    s.push('}');
    s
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