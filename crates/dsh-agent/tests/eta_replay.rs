//! Correction 1c: an ignored replay over the real session root
//! (`~/.local/share/dsh-rs/sessions`, read only). It takes the engine's
//! `taskMinutes` sample — every completed turn of 10 minutes or more, oldest
//! first, newest 60 — and, for each turn, samples 40 moments across the
//! turn's duration and asks: had the estimate run at this moment, would the
//! range it printed have contained the turn's actual total?
//!
//! The original version used `f = elapsed fraction`, which nobody knows in
//! real life, so its numbers meant nothing. Here `f` is the progress of the
//! last `todo_write` before that moment, with the same counting rule as the
//! window's `step_count` (app/src/state.rs): counted items are the ones
//! starting with "STEP <number>" when the list has any, else every item;
//! progress is 1 when all counted items are done, else
//! `min((completed + 0.5) / total, 0.97)`. Moments with no task list — no
//! `todo_write` yet, or an empty list — are skipped.
//!
//! For each turn `i`, the prediction uses only `earlier = sample[..i]` — the
//! turns that ended before this one — and needs at least 5 earlier minutes;
//! turns below that are skipped, as before. The hit rule is the window's:
//! range `k = 1.5` while `f < 0.6` and `1.3` from `0.6` on; a moment counts
//! as a hit when the actual total minutes fall within `[total/k, total*k]`.
//!
//! Run: `cargo test --release -p dsh-agent --test eta_replay -- --ignored --nocapture`

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use dsh_agent::session_log::FILE_NAME;
use dsh_agent::session_store::read_header;
use dsh_protocol::{parse_line, EventData, Record};
use serde_json::Value;

/// The sample floor: only completed turns of this duration or more join it
/// (the session store's `TASK_MIN_TURN_MS`).
const TASK_MIN_TURN_MS: u64 = 10 * 60 * 1000;
/// The sample cap: the newest this many minutes of completed turns (the
/// session store's `TASK_MINUTES_MAX`).
const TASK_MINUTES_MAX: usize = 60;
/// The moments sampled across each turn's duration.
const MOMENTS: u64 = 40;

fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    Some(if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    })
}

/// `h`: the median of the sample values greater than `elapsed`, or
/// `elapsed * 1.3` when the sample holds none (the window's `eta::horizon`).
fn horizon(sample: &[f64], elapsed: f64) -> f64 {
    let ahead: Vec<f64> = sample.iter().copied().filter(|m| *m > elapsed).collect();
    median(&ahead).unwrap_or(elapsed * 1.3)
}

/// The predicted total minutes (the window's `eta::predicted_total`): a
/// geometric blend of the horizon and `el / f`, never under `el * 1.03`.
fn predicted_total(sample: &[f64], elapsed: f64, progress: f64) -> f64 {
    let h = horizon(sample, elapsed);
    if progress <= 0.0 {
        return h;
    }
    let implied = (elapsed / progress).max(elapsed * 1.03);
    ((1.0 - progress) * h.ln() + progress * implied.ln()).exp()
}

/// Whether an item's text starts with "STEP <number>" — the window's
/// `item_starts_with_step_number`.
fn item_starts_with_step_number(content: &str) -> bool {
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

/// The task list's progress under the window's `step_count` rule: 1 when all
/// counted items are done, else `min((completed + 0.5) / total, 0.97)`.
/// Counted items are the "STEP <number>" ones when the list has any, else
/// every item. `None` when there is nothing to count — the moment is skipped.
/// Entries: `(content, status)` with the wire status strings ("pending",
/// "in_progress", "completed"); invalid entries are dropped as the window's
/// parser drops them.
fn todo_progress(entries: &[(String, String)]) -> Option<f64> {
    let numbered = entries
        .iter()
        .any(|(content, _)| item_starts_with_step_number(content));
    let counted: Vec<&(String, String)> = if numbered {
        entries
            .iter()
            .filter(|(content, _)| item_starts_with_step_number(content))
            .collect()
    } else {
        entries.iter().collect()
    };
    let total = counted.len();
    if total == 0 {
        return None;
    }
    let completed = counted
        .iter()
        .filter(|(_, status)| *status == "completed")
        .count();
    if completed == total {
        return Some(1.0);
    }
    Some((((completed as f64) + 0.5) / (total as f64)).min(0.97))
}

/// The text of a content value (the session store's `block_text`).
fn block_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let mut text = String::new();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(block_text) = block.get("text").and_then(Value::as_str)
                {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(block_text);
                }
            }
            text
        }
        _ => String::new(),
    }
}

/// One replay turn: the log figures of a completed turn of 10 minutes or
/// more, plus the session's `todo_write` list.
struct ReplayTurn {
    /// The turn's end time, ms since the epoch.
    end_ms: u64,
    /// The turn's start time, ms since the epoch.
    start_ms: u64,
    /// The turn's duration, minutes.
    duration_min: f64,
    /// The session's `todo_write` calls in log order: `(time, entries)`
    /// with the wire status strings.
    todo_writes: Vec<(u64, Vec<(String, String)>)>,
}

/// The progress of the last `todo_write` at or before `moment_ms`, or `None`
/// when there is none or its list counts nothing (the moment is skipped).
/// The list persists across turns, as in the window: any earlier
/// `todo_write` counts.
fn last_todo_progress(todo_writes: &[(u64, Vec<(String, String)>)], moment_ms: u64) -> Option<f64> {
    let last = todo_writes
        .iter()
        .rev()
        .find(|(time, _)| *time <= moment_ms)?;
    todo_progress(&last.1)
}

/// Every `session.v4.jsonl` under `root`, in the store's order: directories
/// sorted by name at every level, then the paths sorted.
fn collect_logs(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut children: Vec<std::fs::DirEntry> = entries.flatten().collect();
    children.sort_by_key(|entry| entry.file_name());
    for entry in children {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            collect_logs(&path, out);
        } else if file_type.is_file() && path.file_name() == Some(OsStr::new(FILE_NAME)) {
            out.push(path);
        }
    }
}

/// One log's replay turns, mirroring the store's eligibility: the header
/// must parse, the log needs at least one title-eligible user message (a
/// source-less message counts as user, producer kinds do not), and only
/// completed turns of `TASK_MIN_TURN_MS` or more join. Every turn carries
/// the session's whole `todo_write` list: the window's task list persists
/// across turns — only a `todo_write` replaces it — so the last write before
/// a moment may belong to an earlier turn.
fn log_replay_turns(path: &Path) -> Vec<ReplayTurn> {
    if read_header(path).is_none() {
        return Vec::new();
    }
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut has_title_prompt = false;
    let mut starts: HashMap<u64, u64> = HashMap::new();
    // The session's `todo_write` calls in log order.
    let mut writes_all: Vec<(u64, Vec<(String, String)>)> = Vec::new();
    // The qualifying turns found so far: `(end, start, duration)`.
    let mut qualified: Vec<(u64, u64)> = Vec::new();
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        let Ok(Record::Event(event)) = parse_line(&line) else {
            continue;
        };
        match &event.data {
            EventData::UserMessage(data) => {
                match data.source.get("kind").and_then(Value::as_str) {
                    Some("user") | None => {}
                    Some(_) => continue,
                }
                if !block_text(&data.content).trim().is_empty() {
                    has_title_prompt = true;
                }
            }
            EventData::TurnStart(data) => {
                starts.insert(data.turn, event.time);
            }
            EventData::TurnEnd(data) => {
                let Some(start) = starts.get(&data.turn) else {
                    continue;
                };
                let duration = event.time.saturating_sub(*start);
                if data.reason.kind == "completed" && duration >= TASK_MIN_TURN_MS {
                    qualified.push((event.time, *start));
                }
            }
            EventData::ToolCall(data) => {
                if data.name != "todo_write" {
                    continue;
                }
                let Ok(args) = serde_json::from_str::<Value>(&data.arguments) else {
                    continue;
                };
                let Some(items) = args.get("todos").and_then(Value::as_array) else {
                    continue;
                };
                // The window's parser: an entry without content or with an
                // unknown status is dropped.
                let entries: Vec<(String, String)> = items
                    .iter()
                    .filter_map(|item| {
                        let content = item.get("content")?.as_str()?.to_string();
                        let status = item.get("status")?.as_str()?;
                        match status {
                            "pending" | "in_progress" | "completed" => {}
                            _ => return None,
                        }
                        Some((content, status.to_string()))
                    })
                    .collect();
                writes_all.push((event.time, entries));
            }
            _ => {}
        }
    }
    if !has_title_prompt {
        return Vec::new();
    }
    qualified
        .into_iter()
        .map(|(end_ms, start_ms)| ReplayTurn {
            end_ms,
            start_ms,
            duration_min: (end_ms.saturating_sub(start_ms)) as f64 / 60_000.0,
            todo_writes: writes_all.clone(),
        })
        .collect()
}

#[test]
#[ignore = "replays the real session root; run with --ignored"]
fn replay_eta_hits_on_real_turns() {
    let home = std::env::var_os("HOME").expect("HOME is set");
    let root = Path::new(&home).join(".local/share/dsh-rs/sessions");
    assert!(root.is_dir(), "the real session root is missing: {}", root.display());
    let mut logs = Vec::new();
    collect_logs(&root, &mut logs);
    logs.sort();
    let mut all: Vec<ReplayTurn> = Vec::new();
    for path in &logs {
        all.extend(log_replay_turns(path));
    }
    // Oldest first, newest 60 — the store's ordering of `taskMinutes`.
    all.sort_by_key(|turn| turn.end_ms);
    let from = all.len().saturating_sub(TASK_MINUTES_MAX);
    let sample = &all[from..];
    // The replay's sample must be the engine's sample: the same turns, in
    // the same order, with the same durations. This replay stands in for
    // the window, which reads `taskMinutes` from the store.
    let engine_minutes = dsh_agent::session_store::list_sessions(&root, None).task_minutes;
    let replay_minutes: Vec<f64> = sample.iter().map(|turn| turn.duration_min).collect();
    assert_eq!(
        replay_minutes, engine_minutes,
        "the replay's sample differs from the engine's taskMinutes"
    );

    let mut predicted = 0u64;
    let mut skipped_turns = 0u64;
    let mut hits_low = 0u64;
    let mut predicted_low = 0u64;
    let mut hits_high = 0u64;
    let mut predicted_high = 0u64;
    let mut no_list = 0u64;
    for (i, turn) in sample.iter().enumerate() {
        let earlier: Vec<f64> = sample[..i].iter().map(|turn| turn.duration_min).collect();
        if earlier.len() < 5 {
            skipped_turns += 1;
            continue;
        }
        let duration_ms = turn.end_ms.saturating_sub(turn.start_ms);
        for k in 1..=MOMENTS {
            let el = turn.duration_min * (k as f64 / MOMENTS as f64);
            let moment_ms = turn.start_ms + duration_ms * k / MOMENTS;
            let Some(progress) = last_todo_progress(&turn.todo_writes, moment_ms) else {
                no_list += 1;
                continue;
            };
            let total = predicted_total(&earlier, el, progress);
            let range_k = if progress < 0.6 { 1.5 } else { 1.3 };
            let inside =
                total / range_k <= turn.duration_min && turn.duration_min <= total * range_k;
            if progress < 0.6 {
                predicted_low += 1;
                hits_low += u64::from(inside);
            } else {
                predicted_high += 1;
                hits_high += u64::from(inside);
            }
            predicted += 1;
        }
    }
    let total_moments = predicted_low + predicted_high;
    println!(
        "sample: {} turns; predicted: {} moments over {} turns ({} skipped: fewer than 5 earlier minutes; {} moments skipped: no task list)",
        sample.len(),
        total_moments,
        sample.len() - skipped_turns as usize,
        skipped_turns,
        no_list
    );
    println!(
        "f < 0.6:  {}/{} = {:.1}% hit",
        hits_low,
        predicted_low,
        if predicted_low == 0 {
            0.0
        } else {
            hits_low as f64 * 100.0 / predicted_low as f64
        }
    );
    println!(
        "f >= 0.6: {}/{} = {:.1}% hit",
        hits_high,
        predicted_high,
        if predicted_high == 0 {
            0.0
        } else {
            hits_high as f64 * 100.0 / predicted_high as f64
        }
    );
    assert!(predicted > 0, "no moment was predicted");
}