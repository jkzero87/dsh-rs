//! ASK task (Juan 2026-12-23): a model that ends its reply with a question
//! and options writes
//!
//! ```text
//! ASK: <question>
//! - <option>
//! - <option>
//! ```
//!
//! as the last lines of its text. `split_ask` splits that block off the
//! text: the part before the block, the question and the options. The
//! transcript draws the question and answer buttons from it; the item text
//! itself never changes.

/// Splits the ASK block at the end of `text`. The block counts only when it
/// is at the end of the text: a line starting with "ASK: " and a non-empty
/// question, then only blank lines and 2 to 4 non-empty "- " option lines
/// to the end (blank lines between them are allowed). Anything else is
/// `None`. Returns the text before the block, the question and the options.
pub(crate) fn split_ask(text: &str) -> Option<(String, String, Vec<String>)> {
    let lines: Vec<&str> = text.lines().collect();
    // The block is the last one: find the last "ASK: " line.
    let ask_at = lines.iter().rposition(|line| {
        line.strip_prefix("ASK: ")
            .is_some_and(|rest| !rest.trim().is_empty())
    })?;
    let question = lines[ask_at]["ASK: ".len()..].trim().to_string();
    let mut options: Vec<String> = Vec::new();
    for line in &lines[ask_at + 1..] {
        if line.trim().is_empty() {
            // Blank lines between the question and the options are allowed.
            continue;
        }
        let Some(option) = line.strip_prefix("- ") else {
            // Only "- " lines may follow the block.
            return None;
        };
        if option.trim().is_empty() {
            return None;
        }
        options.push(option.to_string());
    }
    if !(2..=4).contains(&options.len()) {
        return None;
    }
    let before = lines[..ask_at].join("\n");
    Some((before, question, options))
}