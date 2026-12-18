//! Builds dsh's first model request byte for byte, reproducing the body the
//! recording proxy captured (piece 8 step 3, target: the 7-tool request in
//! scratch/llm-rec-minimal/001-request.json).
//!
//! Body layout mirrors that fixture: top-level keys in the order
//! model, messages, stream, stream_options, store, max_completion_tokens,
//! tools, reasoning_effort; compact JSON (no spaces after `,` or `:`);
//! strings as raw UTF-8 (no \uXXXX escaping).

pub struct RequestInput {
    pub model: String,
    pub task: String,
    pub runtime_context: String,
    pub time_line: String,
    pub max_completion_tokens: u32,
    pub reasoning_effort: String,
}

/// The time-line user message.
///
/// Comparing the two recorded sessions (scratch/llm-rec-minimal and
/// scratch/llm-rec-cache): only the timestamp changed between sessions;
/// turn, step and zone were identical in both, and the other two lines are
/// fixed text. Hence the only varying fields are those below.
pub fn time_line(turn: u32, step: u32, timestamp: &str, zone: &str) -> String {
    format!(
        "Time sampled while preparing turn {turn}, step {step}: {timestamp}[{zone}]\nBrowser time zone for this request: unavailable. Ask the user to clarify otherwise-unqualified dates and times.\nElapsed since the preceding model-visible message: unavailable."
    )
}

/// JSON-encode a string the way dsh's body does: compact, standard escapes
/// for `"` `\` and control characters, non-ASCII left as raw UTF-8.
fn json_string(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

pub fn build_first_request(input: &RequestInput) -> String {
    let developer = include_str!("assets/developer.txt");
    let tools = include_str!("assets/tools.json");

    let mut s = String::with_capacity(11_000);
    s.push('{');
    s.push_str("\"model\":");
    s.push_str(&json_string(&input.model));
    s.push_str(",\"messages\":[");
    s.push_str("{\"role\":\"developer\",\"content\":");
    s.push_str(&json_string(developer));
    s.push_str("},{\"role\":\"user\",\"content\":");
    s.push_str(&json_string(&input.task));
    s.push_str("},{\"role\":\"user\",\"content\":");
    s.push_str(&json_string(&input.runtime_context));
    s.push_str("},{\"role\":\"user\",\"content\":");
    s.push_str(&json_string(&input.time_line));
    s.push_str("}]");
    s.push_str(",\"stream\":true");
    s.push_str(",\"stream_options\":{\"include_usage\":true}");
    s.push_str(",\"store\":false");
    s.push_str(",\"max_completion_tokens\":");
    s.push_str(&input.max_completion_tokens.to_string());
    s.push_str(",\"tools\":");
    // Inserted as raw JSON; never re-serialized.
    s.push_str(tools);
    s.push_str(",\"reasoning_effort\":");
    s.push_str(&json_string(&input.reasoning_effort));
    s.push('}');
    s
}
