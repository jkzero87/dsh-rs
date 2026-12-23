//! The advisory repeat-call guard (the 2026-12-23 task), ported from dsh's
//! `@deepseek-ai/dsh-repeat-tool-reminder`
//! (packages/guard/repeat-tool-reminder/src/index.ts). When the model makes
//! the exact same tool call several times in a row, the guard hands a short
//! message telling it to try something else; it never blocks a call.
//!
//! The chain key is the tool name plus the canonical arguments: the
//! arguments parsed as JSON with the keys of every object sorted
//! (serde_json keeps insertion order here), serialized again; a string that
//! does not parse stays the raw string. A successful `job_output` or
//! `job_list` empties the chain (dsh's `restartCountAfter`); a failed one
//! counts like any other call.

use serde_json::Value;

/// The gentle first-threshold reminder, copied word for word from dsh's
/// `GENTLE_REMINDER`.
const GENTLE_REMINDER: &str = "You are repeating the exact same tool call with identical arguments. Carefully analyze the previous result before calling again: if the task is not complete, try a different approach or different arguments instead of repeating the call.";

/// The arguments preview cap of dsh's `argumentsPreviewChars` default.
const ARGUMENTS_PREVIEW_CHARS: usize = 500;

/// The detailed later-threshold reminder, copied word for word from dsh's
/// `detailedReminder`.
fn detailed_reminder(tool_name: &str, count: u32, canonical_arguments: &str) -> String {
    format!(
        "Repeated tool call detected:\n- tool: {tool_name}\n- consecutive_calls: {count}\n- arguments: {canonical_arguments}\nThe repeated calls are not making progress. Do not call this tool with these exact arguments again. Inspect the latest result and choose a different action, different arguments, or finish the task if enough evidence has been gathered."
    )
}

/// Head-truncate the canonical arguments for quoting in the detailed
/// reminder, like dsh's `previewArguments`: cut at 500 characters, never
/// inside one, and mark how much was omitted.
fn preview_arguments(canonical: &str, cap: usize) -> String {
    let chars: Vec<char> = canonical.chars().collect();
    if chars.len() <= cap {
        canonical.to_string()
    } else {
        let head: String = chars[..cap].iter().collect();
        format!("{head}… (+{} more chars)", chars.len() - cap)
    }
}

/// Deep key-sort of a parsed-JSON value, like dsh's `sortJsonValue`: two
/// argument objects that differ only in property order canonicalize
/// identically.
fn sort_value(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(sort_value).collect()),
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().map(|(k, v)| (k, sort_value(v))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().collect())
        }
        other => other,
    }
}

/// Canonical string form of a call's arguments: parse as JSON and deep
/// key-sort, then serialize; a string that does not parse stays raw, like
/// dsh's raw-string fallback.
fn canonicalize(arguments: &str) -> String {
    match serde_json::from_str::<Value>(arguments) {
        Ok(value) => serde_json::to_string(&sort_value(value)).unwrap_or_else(|_| arguments.to_string()),
        Err(_) => arguments.to_string(),
    }
}

/// One agent's consecutive-repeat chain: the last tracked call's identity
/// key and its run length. Starts empty.
#[derive(Default)]
pub struct RepeatGuard {
    key: String,
    count: u32,
}

impl RepeatGuard {
    /// Advance the chain for one call and return the reminder at a
    /// threshold, or `None`. The same key as before counts up; another key
    /// restarts at 1. A successful `job_output` or `job_list` empties the
    /// chain. Count 3 answers the gentle reminder; counts 5 and 8 answer the
    /// detailed one with the arguments cut at 500 characters.
    pub fn observe(&mut self, name: &str, arguments: &str, is_error: bool) -> Option<String> {
        if !is_error && (name == "job_output" || name == "job_list") {
            self.key.clear();
            self.count = 0;
            return None;
        }
        let canonical = canonicalize(arguments);
        let key = format!("{name}\n{canonical}");
        if self.count > 0 && self.key == key {
            self.count += 1;
        } else {
            self.key = key;
            self.count = 1;
        }
        match self.count {
            3 => Some(GENTLE_REMINDER.to_string()),
            5 | 8 => Some(detailed_reminder(
                name,
                self.count,
                &preview_arguments(&canonical, ARGUMENTS_PREVIEW_CHARS),
            )),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RepeatGuard;

    #[test]
    fn same_call_eight_times_reminds_at_three_five_and_eight() {
        let mut guard = RepeatGuard::default();
        let mut answered: Vec<(u32, String)> = Vec::new();
        for i in 1..=8u32 {
            // The same call, alternating property order: the canonical
            // arguments must make one chain out of both.
            let arguments = if i % 2 == 0 {
                r#"{"b": 2, "a": 1}"#
            } else {
                r#"{"a": 1, "b": 2}"#
            };
            if let Some(text) = guard.observe("bash", arguments, false) {
                answered.push((i, text));
            }
        }
        let counts: Vec<u32> = answered.iter().map(|(i, _)| *i).collect();
        assert_eq!(counts, vec![3, 5, 8]);
        assert!(answered[0].1.starts_with("You are repeating the exact same tool call"));
        assert!(answered[1].1.contains("- consecutive_calls: 5\n"));
        assert!(answered[2].1.contains("- consecutive_calls: 8\n"));
    }

    #[test]
    fn different_call_in_between_restarts_the_count() {
        let mut guard = RepeatGuard::default();
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        // A different call: the chain restarts at 1.
        assert!(guard.observe("bash", r#"{"a": 2}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_some());
    }

    #[test]
    fn successful_job_output_empties_the_guard() {
        let mut guard = RepeatGuard::default();
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        // A successful job read ends the chain without counting.
        assert!(guard.observe("job_output", "{}", false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_none());
        assert!(guard.observe("bash", r#"{"a": 1}"#, false).is_some());
    }
}