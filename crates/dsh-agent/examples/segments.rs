//! Training segments from whole session logs, for the draft model.
//!
//! Usage: cargo run --release -p dsh-agent --example segments -- \
//!     OUT.jsonl [--root DIR]
//!
//! One body per training segment of every session.v4.jsonl under the root.
//! make_bodies.py stops at the first compaction/* event and loses what
//! comes after; this walks the whole log instead:
//!
//! - A boundary is a compaction/* event with at least one assistant/message
//!   event since the previous boundary. The end of the log is the last
//!   boundary.
//! - For each boundary, the conversation is rebuilt as it stood just before
//!   that event: the log lines before it go to a temp file and
//!   [`session_store::replay_log`] reads it (no second replay). What comes
//!   after the last assistant message is dropped.
//! - "new" is how many assistant messages of that conversation were written
//!   since the previous boundary; they are always the last ones.
//! - A segment whose conversation holds an image is skipped and counted.
//!
//! Skipped sessions, like make_bodies.py: an assistant message from a model
//! other than qwen4-35b-a3b-nvfp4, and a fork that repeats its parent.
//!
//! Output line: {"session": "<id>#<segment>", "mtime", "segment", "new",
//! "last_prompt": null, "body"}, the body like make_bodies.py's (developer
//! message, tools, reasoning_content, tool_calls, the reasoning effort in
//! use at that point). At most [`THREADS`] threads.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use dsh_agent::session_log::{FILE_NAME, resolve_root};
use dsh_agent::session_store::replay_log;
use dsh_agent::Message;
use serde_json::{Value, json};

const MODEL: &str = "qwen4-35b-a3b-nvfp4";
const THREADS: usize = 2;
/// The raw opening of an image marker, as images.rs and app/attachments.rs.
const IMAGE_MARKER: &str = "[image: ";

/// What the walk skips, by reason; printed at the end.
#[derive(Default)]
struct Skips {
    model: usize,
    fork: usize,
    image: usize,
    no_assistant: usize,
    no_new: usize,
    replay_error: usize,
}

/// One segment of one session, as an output line.
struct Row {
    key: (i64, String),
    line: Value,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut root_arg: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                i += 1;
                match args.get(i) {
                    Some(p) => root_arg = Some(PathBuf::from(p)),
                    None => die("--root needs a DIR"),
                }
            }
            flag if flag.starts_with('-') => die(&format!("unknown flag {flag}")),
            _ => {
                if out.is_some() {
                    die("one output path");
                }
                out = Some(PathBuf::from(&args[i]));
            }
        }
        i += 1;
    }
    let out = match out {
        Some(p) => p,
        None => die("usage: segments OUT.jsonl [--root DIR]"),
    };
    let root = match resolve_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err(e) => die(&e),
    };

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/assets");
    let tools: Value = read_json(&assets.join("tools.json"));
    let developer = std::fs::read_to_string(assets.join("developer.txt"))
        .unwrap_or_else(|e| die(&format!("developer.txt: {e}")));
    let images = match std::env::var("HOME") {
        Ok(h) => PathBuf::from(h).join(".local/share/dsh-rs/images"),
        Err(_) => PathBuf::new(),
    };
    let tmp = PathBuf::from("scratch/drafter/tmp-segments");
    if let Err(e) = std::fs::create_dir_all(&tmp) {
        die(&format!("{}: {e}", tmp.display()));
    }

    // Every log under the root, sorted like make_bodies.py's walk.
    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();
    let n_sessions = files.len();

    // Session id -> log path, from the first session record of each log.
    let mut by_id: HashMap<String, PathBuf> = HashMap::new();
    for f in &files {
        if let Some((id, _)) = session_record(f) {
            by_id.insert(id, f.clone());
        }
    }

    let queue: Arc<Mutex<VecDeque<PathBuf>>> =
        Arc::new(Mutex::new(files.into_iter().collect()));
    let rows: Arc<Mutex<Vec<Row>>> = Arc::new(Mutex::new(Vec::new()));
    let skips: Arc<Mutex<Skips>> = Arc::new(Mutex::new(Skips::default()));
    // The parent's assistant message ids, read once per parent and cached.
    let parents: Arc<Mutex<HashMap<String, Option<Vec<String>>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let mut handles = Vec::new();
    for _ in 0..THREADS {
        let queue = Arc::clone(&queue);
        let rows = Arc::clone(&rows);
        let skips = Arc::clone(&skips);
        let parents = Arc::clone(&parents);
        let by_id = by_id.clone();
        let tools = tools.clone();
        let images = images.clone();
        let tmp = tmp.clone();
        let developer = developer.clone();
        handles.push(thread::spawn(move || {
            loop {
                let next = queue.lock().unwrap().pop_front();
                let Some(path) = next else { break };
                let (mut session_rows, session_skips) = process_session(
                    &path, &by_id, &parents, &tools, &developer, &images, &tmp,
                );
                rows.lock().unwrap().append(&mut session_rows);
                let mut s = skips.lock().unwrap();
                s.model += session_skips.model;
                s.fork += session_skips.fork;
                s.image += session_skips.image;
                s.no_assistant += session_skips.no_assistant;
                s.no_new += session_skips.no_new;
                s.replay_error += session_skips.replay_error;
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let mut all = rows.lock().unwrap();
    all.sort_by(|a, b| a.key.cmp(&b.key));
    let n_segments = all.len();
    let mut file = std::fs::File::create(&out)
        .unwrap_or_else(|e| die(&format!("{}: {e}", out.display())));
    use std::io::Write;
    for r in all.iter() {
        writeln!(file, "{}", r.line).unwrap_or_else(|e| die(&e.to_string()));
    }
    drop(all);
    let s = skips.lock().unwrap();
    println!("sessions: {n_sessions}, segments: {n_segments}");
    println!("skipped-model: {}", s.model);
    println!("skipped-fork: {}", s.fork);
    println!("skipped-image: {}", s.image);
    println!("skipped-no-assistant: {}", s.no_assistant);
    println!("skipped-no-new: {}", s.no_new);
    println!("skipped-replay-error: {}", s.replay_error);
}

/// One session log to its segment rows, and what it skipped.
fn process_session(
    path: &Path,
    by_id: &HashMap<String, PathBuf>,
    parents: &Mutex<HashMap<String, Option<Vec<String>>>>,
    tools: &Value,
    developer: &str,
    images: &Path,
    tmp: &Path,
) -> (Vec<Row>, Skips) {
    let mut skips = Skips::default();
    let mtime = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let Ok(content) = std::fs::read_to_string(path) else {
        return (Vec::new(), skips);
    };
    let lines: Vec<&str> = content.lines().collect();
    let recs: Vec<Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or(Value::Null))
        .collect();

    let leaf = path
        .parent()
        .and_then(Path::file_name)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("session"));
    let (sess_id, parent) = match session_of(&recs) {
        Some((id, parent)) => (
            if id.is_empty() {
                leaf.to_string_lossy().into_owned()
            } else {
                id
            },
            parent,
        ),
        None => (leaf.to_string_lossy().into_owned(), None),
    };
    let tmp_file = tmp.join(format!("{}.jsonl", leaf.to_string_lossy()));

    // Skip: an assistant message from a model other than MODEL.
    for r in &recs {
        if r.get("type").and_then(Value::as_str) != Some("assistant/message") {
            continue;
        }
        let m = r
            .pointer("/data/message/source/model")
            .and_then(Value::as_str);
        if let Some(m) = m && m != MODEL {
            skips.model += 1;
            return (Vec::new(), skips);
        }
    }

    // Skip: the fork that repeats its parent.
    if let Some(parent_id) = parent {
        let pid: Option<Vec<String>> = {
            let mut cache = parents.lock().unwrap();
            match cache.get(&parent_id) {
                Some(v) => v.clone(),
                None => {
                    let v = by_id
                        .get(&parent_id)
                        .and_then(|pf| parent_assistant_ids(pf));
                    cache.insert(parent_id.clone(), v.clone());
                    v
                }
            }
        };
        if let Some(pid) = pid {
            let cid: Vec<String> = recs
                .iter()
                .filter(|r| r.get("type").and_then(Value::as_str) == Some("assistant/message"))
                .filter_map(|r| r.pointer("/data/message/id").and_then(Value::as_str))
                .map(str::to_string)
                .collect();
            if !cid.is_empty() && cid == pid[..cid.len().min(pid.len())] {
                skips.fork += 1;
                return (Vec::new(), skips);
            }
        }
    }

    // Boundaries: every compaction/* event with at least one assistant
    // message since the previous boundary, then the end of the log.
    let mut bounds: Vec<usize> = Vec::new();
    let mut prev = 0usize;
    for (i, r) in recs.iter().enumerate() {
        let ty = r.get("type").and_then(Value::as_str).unwrap_or_default();
        if !ty.starts_with("compaction/") {
            continue;
        }
        if recs[prev..i].iter().any(is_assistant_kept) {
            bounds.push(i);
            prev = i;
        }
    }
    bounds.push(recs.len());

    let mut rows = Vec::new();
    let mut segment = 0usize;
    // The previous boundary of the segment being built, distinct from the
    // scan variable above.
    let mut seg_prev = 0usize;
    for cut in bounds {
        // The last assistant message replay keeps before the cut: what comes
        // after it leaves the conversation.
        let last_asst = recs[..cut].iter().rposition(is_assistant_kept);
        let Some(last_asst) = last_asst else {
            skips.no_assistant += 1;
            seg_prev = cut;
            continue;
        };
        // A segment whose conversation holds an image leaves.
        if recs[..=last_asst]
            .iter()
            .any(|r| has_image(r, images))
        {
            skips.image += 1;
            seg_prev = cut;
            continue;
        }
        // New: assistant messages of the conversation written since the
        // previous boundary.
        let new = recs[seg_prev..cut].iter().filter(|r| is_assistant_kept(r)).count();
        seg_prev = cut;
        if new == 0 {
            skips.no_new += 1;
            continue;
        }

        // The conversation just before the boundary: the lines before it,
        // through the one replay there is.
        let head = lines[..cut].join("\n") + "\n";
        if let Err(e) = std::fs::write(&tmp_file, head) {
            eprintln!("{}: temp file: {e}", path.display());
            skips.replay_error += 1;
            continue;
        }
        let replay = match replay_log(&tmp_file) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("{e}");
                skips.replay_error += 1;
                continue;
            }
        };
        let mut messages = replay.messages;
        if let Some(last) = messages.iter().rposition(|m| matches!(m, Message::Assistant { .. })) {
            messages.truncate(last + 1);
        } else {
            skips.no_assistant += 1;
            continue;
        }

        // The reasoning effort in use at that point: the last request header
        // before the cut, like make_bodies.py.
        let mut effort = None;
        for r in &recs[..cut] {
            if r.get("type").and_then(Value::as_str) != Some("request/header") {
                continue;
            }
            if let Some(e) = r
                .pointer("/data/header/config/reasoningEffort")
                .and_then(Value::as_str)
                && !e.is_empty()
            {
                effort = Some(e.to_string());
            }
        }

        let mut msgs = vec![json!({"role": "developer", "content": developer})];
        for m in &messages {
            msgs.push(match m {
                Message::User(text) => json!({"role": "user", "content": text}),
                Message::Assistant {
                    content,
                    reasoning_content,
                    tool_calls,
                } => {
                    let mut m = json!({
                        "role": "assistant",
                        "content": content,
                        "reasoning_content": reasoning_content,
                    });
                    if !tool_calls.is_empty() {
                        m["tool_calls"] = json!(tool_calls.iter().map(|c| json!({
                            "id": c.id,
                            "type": "function",
                            "function": {"name": c.name, "arguments": c.arguments},
                        })).collect::<Vec<_>>());
                    }
                    m
                }
                Message::ToolResult {
                    content,
                    tool_call_id,
                } => json!({
                    "role": "tool",
                    "content": content,
                    "tool_call_id": tool_call_id,
                }),
            });
        }
        let body = json!({
            "model": MODEL,
            "messages": msgs,
            "stream": true,
            "stream_options": {"include_usage": true},
            "store": false,
            "max_completion_tokens": 800,
            "tools": tools,
            "reasoning_effort": effort.as_deref().unwrap_or("high"),
        });
        let session = format!("{sess_id}#{segment}");
        rows.push(Row {
            key: (mtime, session.clone()),
            line: json!({
                "session": session,
                "mtime": mtime,
                "segment": segment,
                "new": new,
                "last_prompt": null,
                "body": body,
            }),
        });
        segment += 1;
    }
    let _ = std::fs::remove_file(&tmp_file);
    (rows, skips)
}

/// Whether an assistant/message record survives the replay: it carries
/// content or tool calls, or it was interrupted (session_store's rule).
fn is_assistant_kept(r: &Value) -> bool {
    if r.get("type").and_then(Value::as_str) != Some("assistant/message") {
        return false;
    }
    if r.pointer("/data/interrupted").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let blocks = match r.pointer("/data/message/content").and_then(Value::as_array) {
        Some(b) => b,
        None => return false,
    };
    let mut last_text: Option<String> = None;
    let mut calls = 0;
    for b in blocks {
        match b.get("type").and_then(Value::as_str) {
            // The last text block wins, as assistant_parts does; an empty
            // one leaves no text.
            Some("text") => {
                if let Some(t) = b.get("text") {
                    last_text = Some(t.as_str().unwrap_or_default().to_string());
                }
            }
            Some("tool-call") => calls += 1,
            _ => {}
        }
    }
    last_text.is_some_and(|t| !t.is_empty()) || calls > 0
}

/// True when this user message carries an image marker with a real file
/// behind it (the images.rs rule make_bodies.py follows).
fn has_image(rec: &Value, images: &Path) -> bool {
    if rec.get("type").and_then(Value::as_str) != Some("user/message") {
        return false;
    }
    let Some(blocks) = rec
        .pointer("/data/content")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let mut t = String::new();
    for b in blocks {
        if b.get("type").and_then(Value::as_str) == Some("text")
            && let Some(text) = b.get("text").and_then(Value::as_str)
        {
            t.push_str(text);
        }
    }
    let mut i = t.find(IMAGE_MARKER);
    while let Some(at) = i {
        let start = at + IMAGE_MARKER.len();
        let Some(close) = t[start..].find(']') else {
            break;
        };
        let close = start + close;
        let name = &t[start..close];
        if marker_mime(name).is_some() {
            let p = images.join(name);
            if p.is_file() && !p.is_symlink() {
                return true;
            }
        }
        i = t[close + 1..].find(IMAGE_MARKER).map(|k| close + 1 + k);
    }
    false
}

/// The mime of a marker name, None when it is not a valid marker (images.rs
/// marker_mime).
fn marker_mime(name: &str) -> Option<&'static str> {
    if name.is_empty() || name.contains('/') || name.contains("..") {
        return None;
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    {
        return None;
    }
    for (ext, mime) in [
        (".png", "image/png"),
        (".jpg", "image/jpeg"),
        (".jpeg", "image/jpeg"),
        (".webp", "image/webp"),
        (".gif", "image/gif"),
    ] {
        if name.ends_with(ext) {
            return Some(mime);
        }
    }
    None
}

/// The id and parentSession of the first session record of a log.
fn session_of(recs: &[Value]) -> Option<(String, Option<String>)> {
    for r in recs {
        if r.get("type").and_then(Value::as_str) == Some("session") {
            let id = r
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string);
            let parent = r
                .get("parentSession")
                .and_then(Value::as_str)
                .map(str::to_string);
            return Some((id.unwrap_or_default(), parent));
        }
    }
    None
}

/// Reads a log's first line for its session record, for the id map.
fn session_record(path: &Path) -> Option<(String, Option<String>)> {
    let file = std::fs::File::open(path).ok()?;
    use std::io::BufRead;
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { return None };
        let Ok(r) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if r.get("type").and_then(Value::as_str) == Some("session") {
            let id = r.get("id").and_then(Value::as_str)?.to_string();
            let parent = r
                .get("parentSession")
                .and_then(Value::as_str)
                .map(str::to_string);
            return Some((id, parent));
        }
    }
    None
}

/// The assistant message ids of a log, for the fork check.
fn parent_assistant_ids(path: &Path) -> Option<Vec<String>> {
    let content = std::fs::read_to_string(path).ok()?;
    let mut ids = Vec::new();
    for line in content.lines() {
        let Ok(r) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if r.get("type").and_then(Value::as_str) == Some("assistant/message")
            && let Some(id) = r.pointer("/data/message/id").and_then(Value::as_str)
        {
            ids.push(id.to_string());
        }
    }
    Some(ids)
}

/// Every session.v4.jsonl under `dir`, recursively.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.file_name().is_some_and(|n| n == FILE_NAME) {
            out.push(p);
        }
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path)
        .unwrap_or_else(|e| die(&format!("{}: {e}", path.display()))))
        .unwrap_or_else(|e| die(&format!("{}: {e}", path.display())))
}

fn die(msg: &str) -> ! {
    eprintln!("segments: {msg}");
    std::process::exit(1);
}