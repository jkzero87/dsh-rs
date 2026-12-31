//! The grouped agent-step runs: their counts, worked time and fold text.
use super::*;

/// Window dock task STEP 4: one closed run of agent steps — 3 or more
/// consecutive Reasoning and ToolCall rows that no breaker splits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRun {
    /// The index of the run's first item.
    pub start: usize,
    /// How many items the run holds.
    pub len: usize,
    /// `read` calls in the run.
    pub reads: usize,
    /// `grep`/`glob` calls in the run.
    pub searches: usize,
    /// `bash` calls in the run.
    pub commands: usize,
    /// The worked time — "4m 12s": from the first item's event time to the
    /// last result's. `None` under 5 seconds, or when no event time is
    /// known.
    pub worked: Option<String>,
    /// The fold line's text: "Worked 4m 12s · read 9 files, 6 searches,
    /// 5 commands", zero parts left out.
    pub text: String,
}

/// Window dock task STEP 4: the tools that change files — their calls
/// break a run and stay visible.
const EDIT_TOOLS: [&str; 3] = ["edit", "write", "apply_patch"];

/// Window dock task STEP 4: whether one item may sit inside a grouped run.
/// Reasoning always may; a ToolCall may unless it failed or changes files
/// (`edit`, `write`, `apply_patch`). Every other kind — user messages,
/// assistant text, notices, approvals, file-change cards — breaks the run
/// and stays visible.
fn run_member(item: &Item) -> bool {
    match item.kind {
        ItemKind::Reasoning => true,
        ItemKind::ToolCall => match &item.tool {
            None => true,
            Some(tool) => {
                tool.status != ToolStatus::Error && !EDIT_TOOLS.contains(&tool.name.as_str())
            }
        },
        _ => false,
    }
}

/// Window dock task STEP 4: the session's grouped agent steps — runs of 3
/// or more consecutive Reasoning and ToolCall items. A run at the end of a
/// turn that is still running is not grouped: it may still grow.
pub fn agent_step_runs(items: &[Item], turn_active: bool) -> Vec<StepRun> {
    let mut runs = Vec::new();
    let mut index = 0;
    while index < items.len() {
        if !run_member(&items[index]) {
            index += 1;
            continue;
        }
        let start = index;
        let mut end = index + 1;
        while end < items.len() && run_member(&items[end]) {
            end += 1;
        }
        let len = end - start;
        if len >= 3 && !(turn_active && end == items.len()) {
            runs.push(build_step_run(items, start, len));
        }
        index = end;
    }
    runs
}

/// Window dock task STEP 4: one run's counts, worked time and fold text,
/// from the items at `start..start + len`. The time runs from the first
/// item's event time to the last one's — for a run ending in a tool result
/// that is the last result — and is left out under 5 seconds.
fn build_step_run(items: &[Item], start: usize, len: usize) -> StepRun {
    let mut reads = 0;
    let mut searches = 0;
    let mut commands = 0;
    let mut first: Option<u64> = None;
    let mut last: Option<u64> = None;
    for item in &items[start..start + len] {
        if let Some(tool) = &item.tool {
            match tool.name.as_str() {
                "read" => reads += 1,
                "grep" | "glob" => searches += 1,
                "bash" => commands += 1,
                _ => {}
            }
        }
        if let Some(time) = item.time {
            if first.is_none() {
                first = Some(time);
            }
            last = Some(time);
        }
    }
    let worked = match (first, last) {
        (Some(first), Some(last)) if last >= first && last - first >= 5_000 => {
            Some(run_duration_label(last - first))
        }
        _ => None,
    };
    let text = step_run_text(len, worked.as_deref(), reads, searches, commands);
    StepRun {
        start,
        len,
        reads,
        searches,
        commands,
        worked,
        text,
    }
}

/// Window dock task STEP 4: a run's worked time — "4m 12s" below an hour
/// (the seconds go out at whole minutes), "1h 5m" above, "12s" under a
/// minute.
pub(crate) fn run_duration_label(ms: u64) -> String {
    let total_seconds = ms / 1_000;
    let hours = total_seconds / 3_600;
    let minutes = (total_seconds % 3_600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 && seconds == 0 {
        format!("{minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

/// Window dock task STEP 4: the fold line's text — "Worked 4m 12s · read 9
/// files, 6 searches, 5 commands". Zero parts go out; the "Worked" prefix
/// only carries a time; a run with neither says its length.
pub fn step_run_text(
    len: usize,
    worked: Option<&str>,
    reads: usize,
    searches: usize,
    commands: usize,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if reads > 0 {
        parts.push(format!(
            "read {reads} {}",
            if reads == 1 { "file" } else { "files" }
        ));
    }
    if searches > 0 {
        parts.push(format!(
            "{searches} {}",
            if searches == 1 { "search" } else { "searches" }
        ));
    }
    if commands > 0 {
        parts.push(format!(
            "{commands} {}",
            if commands == 1 { "command" } else { "commands" }
        ));
    }
    match (worked, parts.is_empty()) {
        (Some(worked), false) => format!("Worked {worked} · {}", parts.join(", ")),
        (Some(worked), true) => format!("Worked {worked}"),
        (None, false) => parts.join(", "),
        (None, true) => format!("{len} steps"),
    }
}
