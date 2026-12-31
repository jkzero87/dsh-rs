//! The session task list: `todo_write` entries, their parse, status and step count.
use super::*;

/// The three states a `todo_write` entry can be in (dsh's task list). The
/// marker is what the card draws in front of the entry's text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    /// The marker the task-list card shows: ✓ done, ▶ in progress, ○ pending.
    pub fn marker(self) -> &'static str {
        match self {
            TodoStatus::Completed => "✓",
            TodoStatus::InProgress => "▶",
            TodoStatus::Pending => "○",
        }
    }

    /// Parse a wire status string; unknown strings are not a status.
    pub fn parse(s: &str) -> Option<TodoStatus> {
        match s {
            "pending" => Some(TodoStatus::Pending),
            "in_progress" => Some(TodoStatus::InProgress),
            "completed" => Some(TodoStatus::Completed),
            _ => None,
        }
    }
}

/// One entry of a session's task list, as a `todo_write` call carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoEntry {
    pub content: String,
    pub status: TodoStatus,
}

/// Parse the `todos` array of a `todo_write` call's arguments (dsh's task
/// list). `None` when the arguments carry no `todos` array: not a list
/// update, so the caller leaves the list untouched. Each entry needs a
/// `content` string and a known `status`; an entry missing either is skipped,
/// so one malformed entry never breaks the card.
pub(crate) fn parse_todo_entries(args: &Value) -> Option<Vec<TodoEntry>> {
    let todos = args.get("todos")?.as_array()?;
    let mut entries = Vec::with_capacity(todos.len());
    for item in todos {
        let Some(content) = item.get("content").and_then(Value::as_str) else {
            continue;
        };
        let Some(status) = item
            .get("status")
            .and_then(Value::as_str)
            .and_then(TodoStatus::parse)
        else {
            continue;
        };
        entries.push(TodoEntry {
            content: content.to_string(),
            status,
        });
    }
    Some(entries)
}

/// The task-list card's header count: how many entries are done of how many
/// there are, "3 of 7" (Juan's task list). Pure so the card and its tests
/// read the same number. The composer's task line now reads "TASK n/m"
/// instead, so this is kept and unit-tested but no longer drawn.
#[allow(dead_code)]
pub fn todo_header(todos: &[TodoEntry]) -> String {
    let done = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    format!("{done} of {}", todos.len())
}

/// Whether the task list still has items that are not done (the 2026-12-21
/// task): `None` (no list yet) is not unfinished. A turn that ends with such
/// a list leaves the card stale — no item may look like it is running.
pub fn todos_unfinished(todos: &Option<Vec<TodoEntry>>) -> bool {
    todos
        .as_ref()
        .is_some_and(|list| list.iter().any(|t| t.status != TodoStatus::Completed))
}

/// The status the card shows for an entry (the 2026-12-21 task): while the
/// card is stale — a turn ended with the list unfinished — the in-progress
/// entry takes the pending mark, so no item looks like it is running. A
/// fresh card shows every entry as it is.
pub fn todo_shown_status(status: TodoStatus, stale: bool) -> TodoStatus {
    if stale && status == TodoStatus::InProgress {
        TodoStatus::Pending
    } else {
        status
    }
}

/// The task-list card's header when the turn ended with the list still
/// unfinished (the 2026-12-21 task): the count plus "not updated", e.g.
/// "1 of 4 - not updated". Pure so the card and its tests read the same
/// text. Superseded by the "TASK n/m" task line; kept and unit-tested.
#[allow(dead_code)]
pub fn todo_header_not_updated(todos: &[TodoEntry]) -> String {
    format!("{} - not updated", todo_header(todos))
}

/// STEP 1 of the status strip task: whether an item's text starts with
/// "STEP <number>" — the word `STEP`, whitespace, then a digit ("STEP 3/4").
/// Such items are the counted ones of a numbered list; anything else (a
/// lowercase "step", "STEP" without a number) does not count.
pub fn item_starts_with_step_number(content: &str) -> bool {
    let Some(rest) = content.strip_prefix("STEP") else {
        return false;
    };
    let mut chars = rest.chars();
    match chars.next() {
        Some(c) if c.is_whitespace() => {}
        _ => return false,
    }
    matches!(chars.next(), Some(c) if c.is_ascii_digit())
}

/// The display strip of a counted item's step prefix (window dock task
/// STEP 2): the counter beside the item already says "STEP 3/4", so the
/// item text repeating "STEP 3/4" is noise. When the text starts with the
/// counted "STEP <number>[/<number>]" token, the token comes back removed
/// together with the separator that follows it (whitespace, colon or a
/// dash); the rest stands as it is. Anything else — including text that is
/// not a counted item of a numbered list — comes back unchanged. Display
/// only: the stored item text keeps its prefix.
pub fn strip_step_prefix(content: &str) -> String {
    let Some(rest) = content.strip_prefix("STEP") else {
        return content.to_string();
    };
    // Whitespace, then the number.
    let after_space = rest.trim_start();
    if after_space.len() == rest.len() {
        return content.to_string();
    }
    let digits_end = after_space
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after_space.len());
    if digits_end == 0 {
        return content.to_string();
    }
    let mut after = &after_space[digits_end..];
    // The optional "/<number>".
    if let Some(rest) = after.strip_prefix('/') {
        let total_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if total_end == 0 {
            return content.to_string();
        }
        after = &rest[total_end..];
    }
    // The separator that follows — whitespace, colon or dash — then
    // whitespace; what is left is the item's text.
    after
        .trim_start_matches([' ', '\t', ':', '—', '-'])
        .trim_start()
        .to_string()
}

/// The task list's step count (STEP 1 of the status strip task), one pure
/// result the composer's task line, the sidebar's running row and the time
/// estimate read, so all three show the same numbers.
///
/// Counting: when one or more items start with "STEP <number>", only those
/// count — the other items stay in the list but are not counted; otherwise
/// every item counts. `current` is the 1-based position of the in-progress
/// counted item, or the first pending one when none is in progress (`total`
/// when all are done). `progress` is (completed + 0.5) / total, at most
/// 0.97, and 1 when all are done. `half` is the 0-based index of the
/// half-lit segment of the bar — the current item's — or `None` when the
/// list is stale (the turn ended) or all are done. `running` is the count
/// of the in-progress counted items, 0 when stale or all are done.
pub struct StepCount {
    /// The word the line leads with: "STEP" for a numbered list, "TASK"
    /// otherwise, "DONE" when every counted item is completed.
    pub word: &'static str,
    /// Counted items completed.
    pub completed: usize,
    /// Counted items in progress — one burning flame per item in the
    /// title bar; 0 when the list is stale or all are done.
    pub running: usize,
    /// Counted items: the "STEP <number>" ones when the list has any, else
    /// every item.
    pub total: usize,
    /// 1-based position of the current counted item (see [`StepCount`]).
    pub current: usize,
    /// The current item's text, for the lines that show it; `None` when all
    /// counted items are done.
    pub current_content: Option<String>,
    /// (completed + 0.5) / total, at most 0.97; 1 when all are done.
    pub progress: f64,
    /// 0-based index of the half-lit segment, or `None` when stale or done.
    pub half: Option<usize>,
}

/// The pure step count behind [`StepCount`]. `stale` is the list's staleness
/// (a turn ended with items unfinished): it only darkens the bar's half
/// segment. `None` when there is nothing to count.
pub fn step_count(todos: &[TodoEntry], stale: bool) -> Option<StepCount> {
    let numbered = todos
        .iter()
        .any(|t| item_starts_with_step_number(&t.content));
    let counted: Vec<&TodoEntry> = if numbered {
        todos
            .iter()
            .filter(|t| item_starts_with_step_number(&t.content))
            .collect()
    } else {
        todos.iter().collect()
    };
    let total = counted.len();
    if total == 0 {
        return None;
    }
    let completed = counted
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    let all_done = completed == total;
    let current = if all_done {
        total
    } else {
        // The in-progress counted item; the first pending one when no item
        // is in progress. With something unfinished there is always one.
        counted
            .iter()
            .position(|t| t.status == TodoStatus::InProgress)
            .or_else(|| counted.iter().position(|t| t.status == TodoStatus::Pending))
            .map(|position| position + 1)
            .unwrap_or(total)
    };
    let current_content = if all_done {
        None
    } else {
        counted
            .iter()
            .find(|t| t.status == TodoStatus::InProgress)
            .or_else(|| counted.iter().find(|t| t.status == TodoStatus::Pending))
            .map(|t| t.content.clone())
    };
    let progress = if all_done {
        1.0
    } else {
        (((completed as f64) + 0.5) / (total as f64)).min(0.97)
    };
    let half = if stale || all_done {
        None
    } else {
        Some(current - 1)
    };
    let running = if stale || all_done {
        0
    } else {
        counted
            .iter()
            .filter(|t| t.status == TodoStatus::InProgress)
            .count()
    };
    let word = if all_done {
        "DONE"
    } else if numbered {
        "STEP"
    } else {
        "TASK"
    };
    Some(StepCount {
        word,
        completed,
        running,
        total,
        current,
        current_content,
        progress,
        half,
    })
}
