//! The turn-grant replay: the real approval asks of the session root
//! (`~/.local/share/dsh-rs/sessions`, read only) through the judge and the
//! STEP 2 rule (`dsh_agent::approval::turn_grant_block`).
//!
//! Every `approval/asked` with tool `bash` whose `approval/decided` carries
//! `decidedBy: "user"` is one ask the user answered. The replay rebuilds the
//! judge `Request` from the log — the `tool/call` arguments behind the call
//! id, the escalation mode parsed from the audit reason, the session cwd from
//! the header, $HOME from the environment — and asks the judge, then the
//! rule, whether a turn grant could have covered it.
//!
//! The test prints the counts; it does not assert them (the root is the
//! machine's history, not a fixture). Run with:
//! `cargo test --release -p dsh-agent --test grant_replay -- --ignored --nocapture`

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use dsh_agent::approval::turn_grant_block;
use dsh_agent::session_log::FILE_NAME;
use dsh_agent::session_store::read_header;
use dsh_protocol::{parse_line, EventData, Record};
use serde_json::Value;

/// Every `session.v4.jsonl` under `root`, in the store's order.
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

/// One user-decided bash ask, rebuilt from the log.
struct ReplayAsk {
    /// The approval id.
    id: String,
    /// The judge rule the ask ended with, when the judge deferred.
    rule: String,
    /// The escalation mode parsed from the audit reason.
    mode: String,
    /// The raw command text of the ask.
    command: String,
    /// Why the turn grant does not cover it, or `None` when it does.
    blocked: Option<String>,
    /// Notes for asks that never reached the rule (no arguments, no mode,
    /// or the judge now allows them).
    note: Option<String>,
}

/// One session's replay of its user-decided bash asks.
struct SessionReplay {
    /// The session directory, as printed in the report.
    name: String,
    /// The asks, in log order.
    asks: Vec<ReplayAsk>,
}

fn replay_session(path: &Path, name: &str, home: &str) -> SessionReplay {
    let Some((_id, _created, cwd)) = read_header(path) else {
        return SessionReplay {
            name: name.to_string(),
            asks: Vec::new(),
        };
    };
    let Ok(file) = std::fs::File::open(path) else {
        return SessionReplay {
            name: name.to_string(),
            asks: Vec::new(),
        };
    };
    // The bash tool/call arguments behind every call id, and the decided map.
    let mut calls: HashMap<String, Value> = HashMap::new();
    let mut asked: Vec<(String, Option<String>, Option<String>)> = Vec::new(); // (id, callId, reason)
    let mut decided: HashMap<String, String> = HashMap::new(); // id -> decidedBy
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        let Ok(Record::Event(event)) = parse_line(&line) else {
            continue;
        };
        match &event.data {
            EventData::ToolCall(data) if data.name == "bash" => {
                let args = serde_json::from_str::<Value>(&data.arguments).unwrap_or(Value::Null);
                calls.insert(data.call_id.clone(), args);
            }
            EventData::ApprovalAsked(data) if data.tool_name == "bash" => {
                asked.push((
                    data.id.clone(),
                    data.call_id.clone(),
                    data.reason.clone(),
                ));
            }
            EventData::ApprovalDecided(data) => {
                if let Some(by) = data.extra.get("decidedBy").and_then(Value::as_str) {
                    decided.insert(data.id.clone(), by.to_string());
                }
            }
            _ => {}
        }
    }

    let mut asks = Vec::new();
    for (id, call_id, reason) in asked {
        if decided.get(&id).map(String::as_str) != Some("user") {
            continue;
        }
        let Some(call_id) = call_id else {
            asks.push(ReplayAsk {
                id,
                rule: String::new(),
                mode: String::new(),
                command: String::new(),
                blocked: Some("no callId on the ask".into()),
                note: None,
            });
            continue;
        };
        let Some(args) = calls.get(&call_id) else {
            asks.push(ReplayAsk {
                id,
                rule: String::new(),
                mode: String::new(),
                command: String::new(),
                blocked: Some(format!("no tool/call event for {call_id}")),
                note: None,
            });
            continue;
        };
        let mode = match dsh_guard::escalation_mode(reason.as_deref()) {
            Some(mode) => mode,
            None => {
                asks.push(ReplayAsk {
                    id,
                    rule: String::new(),
                    mode: String::new(),
                    command: String::new(),
                    blocked: Some("the reason carries no escalation mode".into()),
                    note: None,
                });
                continue;
            }
        };
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let request = dsh_guard::Request {
            tool_name: "bash".into(),
            arguments: args.clone(),
            escalation: Some(mode.clone()),
            session_cwd: if cwd.is_empty() { None } else { Some(cwd.clone()) },
            home_dir: home.to_string(),
        };
        match dsh_guard::judge(&request) {
            dsh_guard::Verdict::Allow { rule } => {
                asks.push(ReplayAsk {
                    id,
                    rule: rule.clone(),
                    mode,
                    command,
                    blocked: None,
                    note: Some(format!(
                        "the judge allows it on replay ({rule}); the ask was user-decided at the time"
                    )),
                });
            }
            dsh_guard::Verdict::Defer { rule } => {
                let blocked = turn_grant_block("bash", &mode, &rule, &command, home);
                asks.push(ReplayAsk {
                    id,
                    rule,
                    mode,
                    command,
                    blocked,
                    note: None,
                });
            }
        }
    }
    SessionReplay {
        name: name.to_string(),
        asks,
    }
}

#[test]
#[ignore = "replays the real session root; run with --ignored"]
fn replay_turn_grant_on_real_asks() {
    let home = std::env::var_os("HOME").expect("HOME is set");
    let home = home.to_string_lossy().into_owned();
    let root = Path::new(&home).join(".local/share/dsh-rs/sessions");
    assert!(
        root.is_dir(),
        "the real session root is missing: {}",
        root.display()
    );
    let mut logs = Vec::new();
    collect_logs(&root, &mut logs);
    logs.sort();

    let mut total = 0usize;
    let mut covered = 0usize;
    let mut sessions_with_asks = 0usize;
    println!("turn-grant replay of the real asks (bash, decidedBy \"user\")");
    for path in &logs {
        // The session directory: the parent of the log file, relative to the
        // root, so the report names the session the way the store does.
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let replay = replay_session(path, &rel, &home);
        if replay.asks.is_empty() {
            continue;
        }
        sessions_with_asks += 1;
        let session_covered = replay
            .asks
            .iter()
            .filter(|ask| ask.blocked.is_none() && ask.note.is_none())
            .count();
        total += replay.asks.len();
        covered += session_covered;
        println!(
            "{}: {} asks, {} covered",
            replay.name,
            replay.asks.len(),
            session_covered
        );
        for ask in &replay.asks {
            if let Some(note) = &ask.note {
                println!("  - {}: NOTE {note}", ask.id);
            } else if let Some(blocked) = &ask.blocked {
                let command: String = ask
                    .command
                    .chars()
                    .take(90)
                    .collect();
                println!(
                    "  - {}: NOT COVERED ({blocked}) [rule {}, mode {}] {command:?}",
                    ask.id, ask.rule, ask.mode
                );
            }
        }
    }
    println!(
        "total: {total} asks over {sessions_with_asks} sessions; {covered} covered, {} not",
        total - covered
    );
}