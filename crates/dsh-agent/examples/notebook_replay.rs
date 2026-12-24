//! Replays the notebook over real session logs, without a model: how large
//! the delivered message would be, and how much of what the session read again
//! after a compaction it would have named. The logs are only read.
//!
//! Usage: cargo run --release -p dsh-agent --example notebook_replay -- \
//!     [--root DIR] [-n 150] [--symbols] [--full-findings]
//!
//! The files on disk have changed since the sessions ran, so by default the
//! map carries paths and ranges only. `--symbols` opens today's files: the
//! sizes are then closer to the live ones, and files that are gone drop out.
//!
//! The old logs have no findings. `--full-findings` fills that part to its
//! limit, the least room the map can get.
//!
//! Coverage: of the characters `read` returned in the 20 steps after a
//! compaction on lines last read before it, the share whose file and line were
//! in the message.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use dsh_agent::notebook::{FINDINGS_EVENT, Notebook, Rendered};
use dsh_agent::session_log::{FILE_NAME, resolve_root};
use dsh_protocol::{EventData, Record, parse_line};
use serde_json::{Value, json};

const WINDOW_STEPS: u64 = 20;
const THREADS: usize = 4;

#[derive(Default)]
struct Totals {
    sessions: usize,
    summaries: usize,
    /// Characters and files of every delivered message.
    sizes: Vec<usize>,
    files: Vec<usize>,
    left_out: usize,
    again: usize,
    covered: usize,
    file_missing: usize,
}

/// The message in front of the model, and the step it came at.
struct Delivered {
    message: Rendered,
    notebook: Notebook,
}

fn main() {
    let mut root = None;
    let mut count = 150;
    let (mut symbols, mut full_findings) = (false, false);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = args.next().map(PathBuf::from),
            "-n" => count = args.next().and_then(|n| n.parse().ok()).expect("-n takes a number"),
            "--symbols" => symbols = true,
            "--full-findings" => full_findings = true,
            other => panic!("unknown argument: {other}"),
        }
    }
    let root = resolve_root(root.as_deref()).expect("the session root resolves");
    let mut logs: Vec<(SystemTime, PathBuf)> = Vec::new();
    for project in entries(&root) {
        for session in entries(&project) {
            let log = session.join(FILE_NAME);
            if let Ok(modified) = std::fs::metadata(&log).and_then(|m| m.modified()) {
                logs.push((modified, log));
            }
        }
    }
    logs.sort();
    logs.reverse();
    logs.truncate(count);

    let mut all = Totals::default();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..THREADS)
            .map(|index| {
                let logs = &logs;
                scope.spawn(move || {
                    let mut totals = Totals::default();
                    for (_, log) in logs.iter().skip(index).step_by(THREADS) {
                        replay(log, symbols, full_findings, &mut totals);
                    }
                    totals
                })
            })
            .collect();
        for worker in workers {
            let part = worker.join().expect("a replay thread ends");
            all.sessions += part.sessions;
            all.summaries += part.summaries;
            all.sizes.extend(part.sizes);
            all.files.extend(part.files);
            all.left_out += part.left_out;
            all.again += part.again;
            all.covered += part.covered;
            all.file_missing += part.file_missing;
        }
    });

    println!(
        "{} sessions with a compaction, {} summaries, {} messages delivered",
        all.sessions,
        all.summaries,
        all.sizes.len()
    );
    print_spread("characters per message", &mut all.sizes);
    print_spread("files per message", &mut all.files);
    println!("messages that left files out: {}", all.left_out);
    println!(
        "read again in the {WINDOW_STEPS} steps after a summary: {} chars, in the map {} ({:.1}%), file not in the map {}",
        all.again,
        all.covered,
        100.0 * all.covered as f64 / all.again.max(1) as f64,
        all.file_missing
    );
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let read = std::fs::read_dir(dir).into_iter().flatten().flatten();
    read.map(|entry| entry.path()).collect()
}

fn print_spread(name: &str, values: &mut [usize]) {
    values.sort_unstable();
    let Some(last) = values.len().checked_sub(1) else {
        return;
    };
    let at = |share: f64| values[((values.len() as f64 * share) as usize).min(last)];
    println!("{name}: median {}, p90 {}, maximum {}", at(0.5), at(0.9), values[last]);
}

fn replay(log: &Path, symbols: bool, full_findings: bool, totals: &mut Totals) {
    let content = std::fs::read_to_string(log).expect("the log is readable text");
    if !content.contains("\"type\":\"compaction/summary\"") {
        return;
    }
    totals.sessions += 1;
    let mut notebook = Notebook::new(Path::new("/"));
    let mut step = 0u64;
    let mut last_summary = 0u64;
    let mut compactions = 0usize;
    let mut delivered: Option<Delivered> = None;
    // The compaction count at the last read of every line.
    let mut seen: HashMap<(PathBuf, usize), usize> = HashMap::new();
    for line in content.lines() {
        let Ok(record) = parse_line(line) else { continue };
        let event = match record {
            Record::Header(header) => {
                notebook = Notebook::new(Path::new(header.cwd.as_deref().unwrap_or("/")));
                continue;
            }
            Record::Event(event) => event,
            Record::Raw(_) => continue,
        };
        match &event.data {
            EventData::StepStart(_) => step += 1,
            EventData::CompactionSummary(_) => {
                compactions += 1;
                last_summary = step;
                if full_findings {
                    let lines: Vec<Value> = (0..20)
                        .map(|n| json!({"line": format!("{compactions}-{n} {}", "x".repeat(240))}))
                        .collect();
                    let findings = EventData::Unknown(json!({"findings": lines}));
                    notebook.fold(FINDINGS_EVENT, &findings);
                }
                totals.summaries += 1;
            }
            // The live loop delivers right before the model call this answers.
            EventData::AssistantMessage(_) if notebook.summary_due() => {
                if let Some(message) = notebook.render(symbols) {
                    totals.sizes.push(message.text.chars().count());
                    totals.files.push(message.files.len());
                    totals.left_out += usize::from(message.text.contains(" more files left out"));
                    delivered = Some(Delivered {
                        message,
                        notebook: notebook.clone(),
                    });
                    notebook.delivered();
                }
            }
            EventData::ToolResult(result) => {
                let Some(text) = result.message["content"][0]["text"].as_str() else {
                    notebook.fold(&event.ty, &event.data);
                    continue;
                };
                let error = result.message.get("isError").and_then(Value::as_bool) == Some(true);
                if !error && let Some((path, lines)) = read_lines(text) {
                    for (number, size) in lines {
                        let before = seen.insert((path.clone(), number), compactions);
                        let Some(now) = &delivered else { continue };
                        if before.is_none_or(|before| before == compactions)
                            || step - last_summary > WINDOW_STEPS
                        {
                            continue;
                        }
                        totals.again += size;
                        if !now.message.files.contains(&path) {
                            totals.file_missing += size;
                        } else if now.notebook.covers(&path, number) {
                            totals.covered += size;
                        }
                    }
                }
            }
            _ => {}
        }
        notebook.fold(&event.ty, &event.data);
    }
}

/// The file and the numbered lines of one `read` result, with their sizes.
fn read_lines(text: &str) -> Option<(PathBuf, Vec<(usize, usize)>)> {
    let (path, rest) = text.strip_prefix("<path>")?.split_once("</path>")?;
    let (_, body) = rest.split_once("<content>\n")?;
    let mut lines: Vec<(usize, usize)> = Vec::new();
    for line in body.split('\n') {
        let number = line.split_once(": ").and_then(|(number, _)| number.parse().ok());
        match number {
            Some(number) if lines.last().is_none_or(|(last, _)| number == last + 1) => {
                lines.push((number, line.chars().count() + 1));
            }
            _ => break,
        }
    }
    Some((PathBuf::from(path), lines))
}
