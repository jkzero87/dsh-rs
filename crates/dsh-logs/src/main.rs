//! dsh-logs usage — reproduces the per-session numbers of
//! ~/local-llm-lab/tools/token_stats.py, but decompresses session logs
//! in-process (zstd crate) and in parallel (rayon) instead of spawning one
//! `zstd` subprocess per file.
//!
//! Command: dsh-logs usage [--days N] [--dir PATH] [--out FILE]
//!  - default dir: ~/.local/share/deepseek-harness/sessions
//!  - default --days: 60
//!  - default out: stdout
//!
//! CSV columns, order and row order match token_stats.py exactly:
//! sessions in window sorted by total tokens (input+output) descending,
//! ties broken by sorted file path (Python's stable sort over the sorted
//! glob result); then unusable files as extra rows with skipped=1.

use rayon::prelude::*;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

struct Stats {
    path: String, // kept for tie-breaking sort (matches Python's sorted glob)
    id: String,
    cwd: Option<String>,
    created: Option<f64>, // epoch seconds, UTC
    turns: u64,
    steps: u64,
    tool_calls: u64,
    input: u64,
    cached: u64,
    uncached: u64,
    output: u64,
    peak_input: u64,
    compactions: u64,
}

impl Stats {
    fn total(&self) -> u64 {
        self.input + self.output
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("usage") => usage_main(&args),
        Some("tool-times") => tool_times_main(&args),
        _ => die("usage: dsh-logs usage [--days N] [--dir PATH] [--out FILE]\n   or: dsh-logs tool-times [--days N] [--dir PATH] [--out FILE]"),
    }
}

fn usage_main(args: &[String]) {
    let mut days: i64 = 60;
    let mut dir: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;

    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let (key, inline): (String, Option<String>) = match a.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (a.clone(), None),
        };
        let value = match inline {
            Some(v) => v,
            None => match it.next() {
                Some(v) => v.clone(),
                None => die(&format!("{key} needs a value")),
            },
        };
        match key.as_str() {
            "--days" => days = value.parse().unwrap_or_else(|_| die(&format!("invalid --days: {value}"))),
            "--dir" => dir = Some(PathBuf::from(value)),
            "--out" => out = Some(PathBuf::from(value)),
            _ => die(&format!("unknown argument: {a}")),
        }
    }

    run(days, dir, out);
}

fn die(msg: &str) -> ! {
    eprintln!("dsh-logs: {msg}");
    std::process::exit(2);
}

fn run(days: i64, dir: Option<PathBuf>, out: Option<PathBuf>) {
    let dir = dir.unwrap_or_else(|| {
        let home = std::env::var_os("HOME").expect("HOME not set");
        Path::new(&home).join(".local/share/deepseek-harness/sessions")
    });
    if !dir.is_dir() {
        die(&format!("not a directory: {}", dir.display()));
    }

    let files = find_files(&dir);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs_f64();
    let cutoff = now - days as f64 * 86400.0;

    let bad_lines = AtomicU64::new(0);
    let results: Vec<Option<Stats>> = files
        .par_iter()
        .map(|p| process_file(p, &bad_lines))
        .collect();

    let mut sessions: Vec<Stats> = Vec::new();
    let mut skipped: Vec<PathBuf> = Vec::new();
    for (p, r) in files.into_iter().zip(results) {
        match r {
            Some(st) => {
                if st.created.is_some_and(|c| c >= cutoff) {
                    sessions.push(st);
                }
            }
            None => skipped.push(p),
        }
    }

    // Python: sorted(sessions, key=-total) over a list built in sorted-path
    // order; stable sort => ties keep path order.
    sessions.sort_by(|a, b| b.total().cmp(&a.total()).then_with(|| a.path.cmp(&b.path)));

    let mut csv = String::new();
    csv.push_str("session_id,project,created,turns,steps,tool_calls,input_tokens,cached_input_tokens,uncached_input_tokens,output_tokens,peak_input_tokens,compactions,skipped\r\n");
    for s in &sessions {
        push_row(
            &mut csv,
            &[
                s.id.clone(),
                s.cwd.clone().unwrap_or_default(),
                s.created.map(date_str).unwrap_or_default(),
                s.turns.to_string(),
                s.steps.to_string(),
                s.tool_calls.to_string(),
                s.input.to_string(),
                s.cached.to_string(),
                s.uncached.to_string(),
                s.output.to_string(),
                s.peak_input.to_string(),
                s.compactions.to_string(),
                String::new(),
            ],
        );
    }
    for p in &skipped {
        let name = p
            .parent()
            .and_then(|d| d.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut row = vec![name];
        row.extend(std::iter::repeat_n(String::new(), 11));
        row.push("1".to_string());
        push_row(&mut csv, &row);
    }

    match out {
        Some(path) => {
            fs::write(&path, csv.as_bytes())
                .unwrap_or_else(|e| die(&format!("write {}: {e}", path.display())));
        }
        None => {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            lock.write_all(csv.as_bytes()).expect("write stdout");
        }
    }

    eprintln!("skipped lines: {}", bad_lines.load(Ordering::Relaxed));
}

/// Glob equivalent of sessions/*/*/session*.jsonl* (Python glob: `*` does not
/// cross `/`; dot-files are not matched by default).
fn find_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let top = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return out,
    };
    for sub in top.flatten() {
        let is_dir = sub.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        // glob level 2: sessions/*/*/
        let subs = match fs::read_dir(sub.path()) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for sess in subs.flatten() {
            let is_dir = sess.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if !is_dir {
                continue;
            }
            let files = match fs::read_dir(sess.path()) {
                Ok(r) => r,
                Err(_) => continue,
            };
            for f in files.flatten() {
                let name = f.file_name();
                let name = name.to_string_lossy();
                if name.starts_with('.') {
                    continue;
                }
                if name.starts_with("session") && name.contains(".jsonl") {
                    out.push(f.path());
                }
            }
        }
    }
    // Python sorts the globbed path strings; mirror that exactly.
    out.sort_by_key(|p| p.to_string_lossy().into_owned());
    out
}

/// Read one session file and accumulate per-session stats. zstd frames are
/// decompressed in-process; dsh-rs writes plain jsonl (piece 8 step 11),
/// so a file without the zstd magic is read as-is. Returns None when the
/// file is unusable (decompression error) — the Python script's equivalent
/// is a nonzero `zstd -dc` exit.
fn process_file(path: &Path, bad_lines: &AtomicU64) -> Option<Stats> {
    let mut file = fs::File::open(path).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    file.rewind().ok()?;

    let mut reader: Box<dyn BufRead> = if magic == ZSTD_MAGIC {
        Box::new(BufReader::new(zstd::stream::read::Decoder::new(file).ok()?))
    } else {
        Box::new(BufReader::new(file))
    };

    let mut st = Stats {
        path: path.to_string_lossy().into_owned(),
        id: path
            .parent()
            .and_then(|d| d.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        cwd: None,
        created: None,
        turns: 0,
        steps: 0,
        tool_calls: 0,
        input: 0,
        cached: 0,
        uncached: 0,
        output: 0,
        peak_input: 0,
        compactions: 0,
    };

    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => return None, // decompression failed mid-stream
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let ev: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                bad_lines.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        // Python would crash on a valid-JSON non-object line; count it instead.
        let Some(obj) = ev.as_object() else {
            bad_lines.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let t = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match t {
            "session" => {
                if let Some(cwd) = obj.get("cwd").and_then(|v| v.as_str()) {
                    st.cwd = Some(cwd.to_string());
                }
                if let Some(id) = obj.get("id").and_then(|v| v.as_str()) {
                    if !id.is_empty() {
                        st.id = id.to_string();
                    }
                }
                st.created = parse_created(obj.get("createdAt"));
            }
            "turn/start" => st.turns += 1,
            "step/start" => st.steps += 1,
            "tool/call" => st.tool_calls += 1,
            "compaction/summary" => st.compactions += 1,
            "assistant/message" => {
                if let Some(u) = obj.get("data").and_then(|d| d.get("usage")) {
                    if let Some(u) = u.as_object() {
                        let unc = tok_num(u.get("inputTokens"));
                        let ct = tok_num(u.get("cacheReadTokens"));
                        let ot = tok_num(u.get("outputTokens"));
                        st.cached += ct;
                        st.uncached += unc;
                        st.input += unc + ct;
                        st.output += ot;
                        if unc + ct > st.peak_input {
                            st.peak_input = unc + ct;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if st.created.is_none() {
        // fallback: file mtime (token_stats.py lines 87-89)
        if let Ok(md) = fs::metadata(path) {
            if let Ok(m) = md.modified() {
                st.created = Some(
                    m.duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0),
                );
            }
        }
    }
    Some(st)
}

/// `u.get(field) or 0` for token counts: missing/null/non-number -> 0.
fn tok_num(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i.max(0) as u64
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f >= 0.0 {
                    f as u64
                } else {
                    0
                }
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// createdAt handling mirrors token_stats.py lines 55-64:
/// number -> epoch seconds or millis (>1e11 => millis);
/// string -> ISO 8601 parse; anything else / parse failure -> None
/// (caller falls back to file mtime).
fn parse_created(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => {
            let f = n.as_f64()?;
            Some(if f > 1e11 { f / 1000.0 } else { f })
        }
        Value::String(s) => parse_iso_epoch(s),
        _ => None,
    }
}

/// Minimal RFC 3339-ish parser: YYYY-MM-DD[T| ]HH:MM:SS[.frac](Z|z|±HH[:]MM).
/// Returns epoch seconds, or None on any format/range problem (Python then
/// falls back to mtime, same here).
fn parse_iso_epoch(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    fn two(a: u8, b: u8) -> Option<u32> {
        if a.is_ascii_digit() && b.is_ascii_digit() {
            Some(((a - b'0') as u32) * 10 + (b - b'0') as u32)
        } else {
            None
        }
    }
    fn four(a: &[u8]) -> Option<u32> {
        if a.iter().all(|c| c.is_ascii_digit()) {
            Some(
                ((a[0] - b'0') as u32) * 1000
                    + ((a[1] - b'0') as u32) * 100
                    + ((a[2] - b'0') as u32) * 10
                    + ((a[3] - b'0') as u32),
            )
        } else {
            None
        }
    }
    if b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b't' || b[10] == b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year = four(&b[0..4])? as i64;
    let month = two(b[5], b[6])?;
    let day = two(b[8], b[9])?;
    let hour = two(b[11], b[12])?;
    let min = two(b[14], b[15])?;
    let sec = two(b[17], b[18])?;
    if month == 0
        || month > 12
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || min > 59
        || sec > 59
    {
        return None;
    }
    let mut i = 19usize;
    let mut frac: f64 = 0.0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let mut scale = 10f64;
        let mut acc = 0f64;
        for &c in &b[start..i] {
            acc += (c - b'0') as f64;
            acc /= scale;
            scale *= 10.0;
        }
        frac = acc;
    }
    let mut offset_secs: i64 = 0;
    if i < b.len() {
        match b[i] {
            b'Z' | b'z' => {
                i += 1;
                if i != b.len() {
                    return None;
                }
            }
            b'+' | b'-' => {
                let sign = if b[i] == b'-' { -1i64 } else { 1i64 };
                i += 1;
                if i + 2 > b.len() {
                    return None;
                }
                let oh = two(b[i], b[i + 1])?;
                i += 2;
                let mut om = 0u32;
                if i < b.len() {
                    if b[i] == b':' {
                        i += 1;
                    }
                    if i + 2 > b.len() {
                        return None;
                    }
                    om = two(b[i], b[i + 1])?;
                    i += 2;
                }
                if oh > 23 || om > 59 {
                    return None;
                }
                offset_secs = sign * (oh as i64 * 3600 + om as i64 * 60);
                if i != b.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    let days = days_from_civil(year, month, day);
    Some(
        days as f64 * 86400.0
            + hour as f64 * 3600.0
            + min as f64 * 60.0
            + sec as f64
            + frac
            - offset_secs as f64,
    )
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64; // [0, 399]
    let mp = u64::from(if m > 2 { m - 3 } else { m + 9 }); // [0, 11]
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe as i64 - 719468
}

/// Inverse of days_from_civil: (y, m, d) for a day count since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (y + i64::from(m <= 2), m as u32, d as u32)
}

/// Python's `created.date()` -> "YYYY-MM-DD" in UTC.
fn date_str(epoch: f64) -> String {
    let days = (epoch / 86400.0).floor() as i64;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// csv.writer QUOTE_MINIMAL semantics; CRLF line endings (csv default).
fn push_row(out: &mut String, fields: &[String]) {
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if f.contains([',', '"', '\n', '\r']) {
            out.push('"');
            for c in f.chars() {
                if c == '"' {
                    out.push('"');
                }
                out.push(c);
            }
            out.push('"');
        } else {
            out.push_str(f);
        }
    }
    out.push_str("\r\n");
}

// ---------------------------------------------------------------------------
// tool-times (piece 4 step A): per-tool call durations from session logs.
//
// Event kinds (typed equivalents in dsh-protocol/src/lib.rs):
//  - "tool/call":       {"type":"tool/call","seq":N,"time":<epoch ms>,
//                        "data":{"turn":..,"step":..,"callId":"..","name":"..",...}}
//  - "tool/result":     {"type":"tool/result","seq":M,"time":<epoch ms>,
//                        "data":{"message":{"toolCallId":"..","isError":bool,...},...}}
//  - "approval/asked":  {"type":"approval/asked","time":<epoch ms>,
//                        "data":{"id":"..","toolName":"..","callId":"..",...}}
//  - "approval/decided":{"type":"approval/decided","time":<epoch ms>,
//                        "data":{"id":"..","outcome":".."}}
//
// duration = tool/result.time - tool/call.time, matched by callId.
// A call is EXCLUDED when an approval/asked with the same callId falls
// between the call and its result; its wait = approval/decided.time -
// approval/asked.time (or result.time - asked.time when undecided).
// ---------------------------------------------------------------------------

const TOOL_TIMES_TOOLS: [&str; 7] = ["read", "edit", "write", "apply_patch", "grep", "glob", "bash"];

fn tool_times_main(args: &[String]) {
    let mut days: i64 = 60;
    let mut dir: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = Some(PathBuf::from("scratch/tool_times.csv"));

    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let (key, inline): (String, Option<String>) = match a.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (a.clone(), None),
        };
        let value = match inline {
            Some(v) => v,
            None => match it.next() {
                Some(v) => v.clone(),
                None => die(&format!("{key} needs a value")),
            },
        };
        match key.as_str() {
            "--days" => days = value.parse().unwrap_or_else(|_| die(&format!("invalid --days: {value}"))),
            "--dir" => dir = Some(PathBuf::from(value)),
            "--out" => out = Some(PathBuf::from(value)),
            _ => die(&format!("unknown argument: {a}")),
        }
    }

    let dir = dir.unwrap_or_else(|| {
        let home = std::env::var_os("HOME").expect("HOME not set");
        Path::new(&home).join(".local/share/deepseek-harness/sessions")
    });
    if !dir.is_dir() {
        die(&format!("not a directory: {}", dir.display()));
    }
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    let cutoff_ms = now_ms - days as i64 * 86_400_000;

    let files = find_files(&dir);
    let bad_lines = AtomicU64::new(0);
    let dup_results = AtomicU64::new(0);
    let per_file: Vec<(String, Vec<ToolRow>, u64, Vec<String>)> = files
        .par_iter()
        .map(|p| process_tool_times(p, cutoff_ms, &bad_lines, &dup_results))
        .collect();

    let mut rows: Vec<ToolRow> = Vec::new();
    let mut no_result = 0u64;
    let mut no_result_ids: Vec<String> = Vec::new();
    for (_session, mut fr, nr, ids) in per_file {
        rows.append(&mut fr);
        no_result += nr;
        no_result_ids.extend(ids);
    }
    rows.sort_by(|a, b| a.ms_key.cmp(&b.ms_key).then(a.session.cmp(&b.session)));

    // CSV: session, tool, call_id, ms, approval_wait, error
    let mut csv = String::new();
    csv.push_str("session,tool,call_id,ms,approval_wait,error\r\n");
    for r in &rows {
        push_row(
            &mut csv,
            &[
                r.session.clone(),
                r.tool.clone(),
                r.call_id.clone(),
                r.ms.to_string(),
                r.approval_wait.to_string(),
                if r.error { "1" } else { "0" }.to_string(),
            ],
        );
    }
    match &out {
        Some(path) => {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = fs::create_dir_all(parent);
                }
            }
            fs::write(path, csv.as_bytes())
                .unwrap_or_else(|e| die(&format!("write {}: {e}", path.display())));
            eprintln!("wrote {} ({} rows)", path.display(), rows.len());
        }
        None => {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            lock.write_all(csv.as_bytes()).expect("write stdout");
        }
    }

    eprintln!(
        "scanned {} files under {} (events with time >= {cutoff_ms}); bad lines: {}; calls without result: {}; duplicate result events: {}",
        files.len(),
        dir.display(),
        bad_lines.load(Ordering::Relaxed),
        no_result,
        dup_results.load(Ordering::Relaxed)
    );
    for id in &no_result_ids {
        eprintln!("no result: {id}");
    }

    // Per-tool table over included rows (approval_wait == 0).
    println!(
        "{:<12} {:>6} {:>16} {:>8} {:>8} {:>8} {:>9} {:>7}",
        "tool", "count", "excl_approval", "p50", "p90", "p99", "max", "errors"
    );
    for tool in TOOL_TIMES_TOOLS {
        let mut durs: Vec<i64> = rows
            .iter()
            .filter(|r| r.tool == tool && r.approval_wait == 0)
            .map(|r| r.ms)
            .collect();
        durs.sort_unstable();
        let excluded = rows.iter().filter(|r| r.tool == tool && r.approval_wait > 0).count();
        let errors = rows
            .iter()
            .filter(|r| r.tool == tool && r.approval_wait == 0 && r.error)
            .count();
        if durs.is_empty() {
            println!(
                "{tool:<12} {:>6} {:>16} {:>8} {:>8} {:>8} {:>9} {:>7}",
                0, excluded, "-", "-", "-", "-", "-"
            );
            continue;
        }
        println!(
            "{tool:<12} {:>6} {:>16} {:>8} {:>8} {:>8} {:>9} {:>7}",
            durs.len(),
            excluded,
            percentile(&durs, 50.0),
            percentile(&durs, 90.0),
            percentile(&durs, 99.0),
            durs[durs.len() - 1],
            errors
        );
    }
    let excl_total = rows.iter().filter(|r| r.approval_wait > 0).count();
    println!(
        "totals: {} measured calls ({} excluded for approval wait), {} calls without result",
        rows.len(),
        excl_total,
        no_result
    );
}

struct ToolRow {
    session: String,
    tool: String,
    call_id: String,
    /// result.time - call.time, ms.
    ms: i64,
    /// ms the call waited on an approval (0 = none in between). Rows with
    /// approval_wait > 0 are excluded from the statistics table.
    approval_wait: i64,
    error: bool,
    /// sort key = call time, so rows come out in chronological order
    ms_key: i64,
}

/// Nearest-rank percentile: rank = ceil(p/100 * n), 1-based.
fn percentile(sorted: &[i64], p: f64) -> i64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (p / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

/// One session log -> measured rows for tool calls inside the window.
/// Returns (session id, rows, calls-without-result count, no-result ids).
fn process_tool_times(
    path: &Path,
    cutoff_ms: i64,
    bad_lines: &AtomicU64,
    dup_results: &AtomicU64,
) -> (String, Vec<ToolRow>, u64, Vec<String>) {
    let fallback_session = path
        .parent()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return (fallback_session, Vec::new(), 0, Vec::new()),
    };
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return (fallback_session, Vec::new(), 0, Vec::new());
    }
    file.rewind().ok();
    // dsh-rs writes plain jsonl: a file without the zstd magic is read as-is.
    let mut reader: Box<dyn BufRead> = if magic == ZSTD_MAGIC {
        match zstd::stream::read::Decoder::new(file) {
            Ok(d) => Box::new(BufReader::new(d)),
            Err(_) => return (fallback_session, Vec::new(), 0, Vec::new()),
        }
    } else {
        Box::new(BufReader::new(file))
    };

    let mut session = fallback_session;
    // Measured calls in scan order: (callId, call time ms, tool name).
    let mut calls: Vec<(String, i64, String)> = Vec::new();
    // callId -> (result time ms, is error).
    let mut results: HashMap<String, (i64, bool)> = HashMap::new();
    // callId -> asked approvals: (approval id, asked time ms).
    let mut asked_by_call: HashMap<String, Vec<(String, i64)>> = HashMap::new();
    let mut decided: HashMap<String, i64> = HashMap::new();

    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break, // decompression failed mid-stream; keep what we have
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let ev: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                bad_lines.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        let Some(obj) = ev.as_object() else {
            bad_lines.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let t = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let time = obj.get("time").and_then(|v| v.as_i64()).unwrap_or(0);
        let data = obj.get("data");
        match t {
            "session" => {
                if let Some(id) = obj.get("id").and_then(|v| v.as_str()) {
                    if !id.is_empty() {
                        session = id.to_string();
                    }
                }
            }
            "tool/call" => {
                let Some(data) = data else { continue };
                let name = data.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if !TOOL_TIMES_TOOLS.contains(&name) || time < cutoff_ms {
                    continue;
                }
                let call_id = data.get("callId").and_then(|v| v.as_str()).unwrap_or("");
                if call_id.is_empty() {
                    continue;
                }
                calls.push((call_id.to_string(), time, name.to_string()));
            }
            "tool/result" => {
                let Some(data) = data else { continue };
                let msg = data.get("message");
                let call_id = msg
                    .and_then(|m| m.get("toolCallId"))
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        msg.and_then(|m| m.get("source"))
                            .and_then(|s| s.get("callId"))
                            .and_then(|v| v.as_str())
                    })
                    .unwrap_or("");
                if call_id.is_empty() {
                    continue;
                }
                let is_error = msg
                    .and_then(|m| m.get("isError"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    || data.get("error").is_some();
                // Keep the FIRST result per callId: compaction can re-emit a
                // shadowed tool/result later with a fresh timestamp (see
                // compaction/prune), and the original is the true completion.
                if let std::collections::hash_map::Entry::Vacant(e) = results.entry(call_id.to_string()) {
                    e.insert((time, is_error));
                } else {
                    dup_results.fetch_add(1, Ordering::Relaxed);
                }
            }
            "approval/asked" => {
                let Some(data) = data else { continue };
                let call_id = data.get("callId").and_then(|v| v.as_str()).unwrap_or("");
                if call_id.is_empty() {
                    continue;
                }
                let id = data.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                asked_by_call
                    .entry(call_id.to_string())
                    .or_default()
                    .push((id, time));
            }
            "approval/decided" => {
                let Some(data) = data else { continue };
                let id = data.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty() {
                    continue;
                }
                decided.entry(id.to_string()).or_insert(time);
            }
            _ => {}
        }
    }

    let mut rows: Vec<ToolRow> = Vec::with_capacity(calls.len());
    let mut no_result = 0u64;
    let mut no_result_ids: Vec<String> = Vec::new();
    for (call_id, call_time, name) in &calls {
        let Some(&(result_time, is_error)) = results.get(call_id) else {
            no_result += 1;
            no_result_ids.push(format!("{session} {name} {call_id} (call time {call_time})"));
            continue;
        };
        // Approval wait: an approval/asked for this callId between call and result.
        let mut approval_wait = 0i64;
        if let Some(items) = asked_by_call.get(call_id) {
            if let Some((aid, asked_time)) = items.iter().find(|(_, t)| *t >= *call_time && *t <= result_time) {
                approval_wait = decided
                    .get(aid)
                    .map(|d| d - asked_time)
                    .unwrap_or(result_time - asked_time);
            }
        }
        rows.push(ToolRow {
            session: session.clone(),
            tool: name.clone(),
            call_id: call_id.clone(),
            ms: result_time - *call_time,
            approval_wait,
            error: is_error,
            ms_key: *call_time,
        });
    }
    (session, rows, no_result, no_result_ids)
}
