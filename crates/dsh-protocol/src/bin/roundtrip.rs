//! Byte-identity oracle and read-path benchmarks for dsh-protocol.
//!
//! Reads every session log under --dir (default: the live dsh sessions dir),
//! decompresses each zstd file in-process. Three modes, one at a time:
//!
//! - default: checks that every line survives parse_line -> to_line
//!   byte-for-byte; prints per-event-type typed coverage, the first
//!   differences and the first raw-passthrough lines; exits 1 on any
//!   difference.
//! - --parse-only: parse_line every line into a Record and count; no
//!   serialize, no compare.
//! - --fast / --fast-check: use fast::parse_fast (the borrowing read path).
//!   --fast counts parsed/unreadable lines; --fast-check additionally runs
//!   the lossless parse on every line and compares the fields both paths
//!   return, reporting lines compared and mismatches (expects 0). The fast
//!   path is deliberately more lenient than the lossless one: serde_json
//!   does not validate strings it skips, so the three lone-surrogate
//!   tool/result lines the lossless path keeps Raw are read by fast (Node's
//!   JSON.parse reads them too); --fast-check counts them separately.
//!
//! Usage: roundtrip [--dir PATH] [--threads N] [--parse-only | --fast | --fast-check]

use dsh_protocol::fast::{self, FastEvent};
use dsh_protocol::{Event, EventData, Record, parse_line, to_line};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    RoundTrip,
    ParseOnly,
    Fast,
    FastCheck,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut dir: Option<PathBuf> = None;
    let mut threads: Option<usize> = None;
    let mut mode: Option<Mode> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dir" => match it.next() {
                Some(v) => dir = Some(PathBuf::from(v)),
                None => die("--dir needs a value"),
            },
            "--threads" => match it.next() {
                Some(v) => threads = Some(v.parse().unwrap_or_else(|_| die(&format!("invalid --threads: {v}")))),
                None => die("--threads needs a value"),
            },
            "--parse-only" => mode = Some(one_mode(mode, Mode::ParseOnly)),
            "--fast" => mode = Some(one_mode(mode, Mode::Fast)),
            "--fast-check" => mode = Some(one_mode(mode, Mode::FastCheck)),
            other => die(&format!("unknown argument: {other}")),
        }
    }
    let mode = mode.unwrap_or(Mode::RoundTrip);
    let dir = dir.unwrap_or_else(|| {
        PathBuf::from(std::env::var("HOME").expect("HOME is set"))
            .join(".local/share/deepseek-harness/sessions")
    });
    let files = find_files(&dir);
    if files.is_empty() {
        eprintln!("no session logs under {}", dir.display());
        std::process::exit(1);
    }

    let threads = threads.unwrap_or_else(rayon::current_num_threads);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .expect("rayon pool");

    let outcomes: Vec<FileOutcome> =
        pool.install(|| files.par_iter().map(|p| process_file(p, mode)).collect());

    report(&dir, threads, &outcomes, mode);
}

fn one_mode(cur: Option<Mode>, m: Mode) -> Mode {
    match cur {
        None => m,
        Some(prev) if prev == m => m,
        Some(_) => die("only one of --parse-only, --fast, --fast-check at a time"),
    }
}

fn die(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(2);
}

/// Glob equivalent of sessions/*/*/session*.jsonl* (Python glob: `*` does not
/// cross `/`; dot-files are not matched by default). Same as dsh-logs.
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
    out.sort_by_key(|p| p.to_string_lossy().into_owned());
    out
}

#[derive(Default)]
struct TypeCounts {
    total: u64,
    typed: u64,
    unknown: u64,
    raw: u64,
}

#[derive(Clone)]
struct Diff {
    path: String,
    line_no: u64,
    ty: String,
    at: usize,
    expected: String,
    got: String,
}

struct FileOutcome {
    path: String,
    lines: u64,
    headers: u64,
    events: u64,
    raws: u64,
    empty: u64,
    identical: u64,
    diffs_total: u64,
    diffs: Vec<Diff>,
    raw_examples: Vec<(u64, String)>,
    per_type: BTreeMap<String, TypeCounts>,
    // --parse-only
    parsed: u64,
    parse_errs: u64,
    // --fast / --fast-check
    fast_ok: u64,
    fast_err: u64,
    compared: u64,
    mismatches: u64,
    // fast-check: lines the fast path reads but the lossless path keeps Raw
    lenient: u64,
    mismatch_examples: Vec<String>,
}

fn process_file(path: &Path, mode: Mode) -> FileOutcome {
    let mut out = FileOutcome {
        path: path.display().to_string(),
        lines: 0,
        headers: 0,
        events: 0,
        raws: 0,
        empty: 0,
        identical: 0,
        diffs_total: 0,
        diffs: Vec::new(),
        raw_examples: Vec::new(),
        per_type: BTreeMap::new(),
        parsed: 0,
        parse_errs: 0,
        fast_ok: 0,
        fast_err: 0,
        compared: 0,
        mismatches: 0,
        lenient: 0,
        mismatch_examples: Vec::new(),
    };
    let reader = match open_log(path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("cannot read {}: {e}", out.path);
            return out;
        }
    };
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    let mut line_no = 0u64;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                eprintln!("read error {}:{}: {e}", out.path, line_no + 1);
                break;
            }
        }
        line_no += 1;
        out.lines += 1;
        if line.trim().is_empty() {
            out.empty += 1;
            continue;
        }

        match mode {
            Mode::ParseOnly => {
                match parse_line(&line) {
                    Ok(rec) => {
                        out.parsed += 1;
                        match &rec {
                            Record::Header(_) => out.headers += 1,
                            Record::Raw(_) => out.raws += 1,
                            Record::Event(_) => out.events += 1,
                        }
                    }
                    Err(e) => {
                        eprintln!("parse_line error {}:{line_no}: {e}", out.path);
                        out.parse_errs += 1;
                    }
                }
            }
            Mode::Fast => {
                if fast::parse_fast(&line).is_ok() {
                    out.fast_ok += 1;
                } else {
                    out.fast_err += 1;
                }
            }
            Mode::FastCheck => {
                let rec = match parse_line(&line) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("parse_line error {}:{line_no}: {e}", out.path);
                        out.parse_errs += 1;
                        continue;
                    }
                };
                let fast = fast::parse_fast(&line);
                match (&rec, fast) {
                    (Record::Event(e), Ok(ev)) => {
                        out.fast_ok += 1;
                        out.compared += 1;
                        if let Some(m) = check_event(e, &ev) {
                            out.mismatches += 1;
                            if out.mismatch_examples.len() < 5 {
                                out.mismatch_examples
                                    .push(format!("{}:{line_no} type={}: {m}", out.path, e.ty));
                            }
                        }
                    }
                    // Expected fast error: the session header has no
                    // seq/time to report.
                    (Record::Header(_), Err(_)) | (Record::Raw(_), Err(_)) => {
                        out.fast_err += 1;
                    }
                    (Record::Event(_), Err(e)) => {
                        out.fast_err += 1;
                        out.mismatches += 1;
                        if out.mismatch_examples.len() < 5 {
                            out.mismatch_examples.push(format!(
                                "{}:{line_no} type={}: fast could not read a line the \
                                 lossless path typed: {e}",
                                out.path,
                                match &rec {
                                    Record::Event(e) => e.ty.as_str(),
                                    _ => "?",
                                }
                            ));
                        }
                    }
                    // The lossless path keeps the line Raw (serde_json rejects
                    // e.g. a lone surrogate when it parses into a Value); the
                    // fast path skips the offending field and reads the rest.
                    // Counted separately: no field is returned by the lossless
                    // path to disagree with, and Node reads these lines too.
                    (Record::Raw(_), Ok(_)) => {
                        out.lenient += 1;
                    }
                    // A header parsed as an event would be a real divergence.
                    (Record::Header(_), Ok(_)) => {
                        out.mismatches += 1;
                        if out.mismatch_examples.len() < 5 {
                            out.mismatch_examples.push(format!(
                                "{}:{line_no}: fast read a session header as an event",
                                out.path
                            ));
                        }
                    }
                }
            }
            Mode::RoundTrip => roundtrip_line(&mut out, &line, line_no),
        }
    }
    out
}

/// The default mode: classify the record, then check to_line reproduces the
/// source line byte-for-byte.
fn roundtrip_line(out: &mut FileOutcome, line: &str, line_no: u64) {
    let rec = match parse_line(line) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("parse_line error {}:{line_no}: {e}", out.path);
            out.diffs_total += 1;
            return;
        }
    };

    // Classify and count typed coverage.
    let (ty_name, kind) = match &rec {
        Record::Header(_) => {
            out.headers += 1;
            ("<header>".to_string(), 't')
        }
        Record::Raw(s) => {
            out.raws += 1;
            if out.raw_examples.len() < 5 {
                let head: String = s.chars().take(100).collect();
                out.raw_examples.push((line_no, head));
            }
            (raw_type_prefix(s), 'r')
        }
        Record::Event(e) => {
            out.events += 1;
            let unknown = matches!(e.data, EventData::Unknown(_));
            (e.ty.clone(), if unknown { 'u' } else { 't' })
        }
    };
    let counts = out
        .per_type
        .entry(ty_name.clone())
        .or_insert_with(TypeCounts::default);
    counts.total += 1;
    match kind {
        't' => counts.typed += 1,
        'u' => counts.unknown += 1,
        'r' => counts.raw += 1,
        _ => {}
    }

    // Byte comparison: to_line has no trailing newline; the source line
    // keeps whatever terminator it had.
    let got = to_line(&rec);
    let same = match line.strip_suffix('\n') {
        Some(rest) => got == rest,
        None => got == line,
    };
    if same {
        out.identical += 1;
    } else {
        out.diffs_total += 1;
        if out.diffs.len() < 5 {
            out.diffs.push(make_diff(&out.path, line_no, &rec, &line, &got));
        }
    }
}

/// Compares the fields parse_fast returned against the same fields of the
/// lossless Record. Returns a description of the differences, if any.
fn check_event(e: &Event, ev: &FastEvent) -> Option<String> {
    let mut bad: Vec<String> = Vec::new();
    if e.ty != ev.ty.as_ref() {
        bad.push(format!("type: lossless {:?} != fast {:?}", e.ty, ev.ty));
    }
    if e.seq != ev.seq {
        bad.push(format!("seq: lossless {} != fast {}", e.seq, ev.seq));
    }
    if e.time != ev.time {
        bad.push(format!("time: lossless {} != fast {}", e.time, ev.time));
    }
    match (&e.data, ev.ty.as_ref()) {
        (EventData::ToolCall(d), "tool/call") => {
            if ev.call_id.as_deref() != Some(d.call_id.as_str()) {
                bad.push(format!(
                    "callId: lossless {:?} != fast {:?}",
                    d.call_id, ev.call_id
                ));
            }
            if ev.name.as_deref() != Some(d.name.as_str()) {
                bad.push(format!("name: lossless {:?} != fast {:?}", d.name, ev.name));
            }
        }
        (EventData::AssistantMessage(d), "assistant/message") => match &d.usage {
            None => {
                if ev.input_tokens.is_some()
                    || ev.cache_read_tokens.is_some()
                    || ev.output_tokens.is_some()
                {
                    bad.push(
                        "usage: lossless has none, fast returned fields".to_string(),
                    );
                }
            }
            Some(u) => {
                if ev.input_tokens != Some(u.input_tokens) {
                    bad.push(format!(
                        "usage.inputTokens: lossless {} != fast {:?}",
                        u.input_tokens, ev.input_tokens
                    ));
                }
                if ev.cache_read_tokens != u.cache_read_tokens {
                    bad.push(format!(
                        "usage.cacheReadTokens: lossless {:?} != fast {:?}",
                        u.cache_read_tokens, ev.cache_read_tokens
                    ));
                }
                if ev.output_tokens != Some(u.output_tokens) {
                    bad.push(format!(
                        "usage.outputTokens: lossless {} != fast {:?}",
                        u.output_tokens, ev.output_tokens
                    ));
                }
            }
        },
        (EventData::ApprovalAsked(d), "approval/asked") => {
            if ev.tool_name.as_deref() != Some(d.tool_name.as_str()) {
                bad.push(format!(
                    "toolName: lossless {:?} != fast {:?}",
                    d.tool_name, ev.tool_name
                ));
            }
        }
        (EventData::ApprovalDecided(d), "approval/decided") => {
            if ev.outcome.as_deref() != Some(d.outcome.as_str()) {
                bad.push(format!(
                    "outcome: lossless {:?} != fast {:?}",
                    d.outcome, ev.outcome
                ));
            }
        }
        (
            EventData::Unknown(_),
            "tool/call" | "assistant/message" | "approval/asked" | "approval/decided",
        ) => {
            bad.push("lossless could not type this event (Unknown)".to_string());
        }
        _ => {}
    }
    if bad.is_empty() {
        None
    } else {
        Some(bad.join("; "))
    }
}

fn open_log(path: &Path) -> std::io::Result<Box<dyn Read>> {
    let mut file = fs::File::open(path)?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    file.seek(SeekFrom::Start(0))?;
    if magic == ZSTD_MAGIC {
        Ok(Box::new(zstd::stream::read::Decoder::new(file)?))
    } else {
        Ok(Box::new(file))
    }
}

/// Best-effort event type of a raw line, from its `{"type":"..."}` prefix.
fn raw_type_prefix(s: &str) -> String {
    if let Some(rest) = s.strip_prefix("{\"type\":\"") {
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
    }
    "<unscanned>".to_string()
}

fn make_diff(path: &str, line_no: u64, rec: &Record, orig: &str, got: &str) -> Diff {
    let ty = match rec {
        Record::Header(_) => "<header>".to_string(),
        Record::Raw(_) => "<raw>".to_string(),
        Record::Event(e) => e.ty.clone(),
    };
    let o = orig.trim_end_matches(['\n', '\r']);
    let at = o
        .bytes()
        .zip(got.bytes())
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| o.len().min(got.len()));
    let head = |s: &str| -> String { s.chars().take(100).collect() };
    Diff {
        path: path.to_string(),
        line_no,
        ty,
        at,
        expected: head(o),
        got: head(got),
    }
}

fn report(dir: &Path, threads: usize, outcomes: &[FileOutcome], mode: Mode) {
    match mode {
        Mode::RoundTrip => report_roundtrip(dir, threads, outcomes),
        Mode::ParseOnly => report_parse_only(dir, threads, outcomes),
        Mode::Fast => report_fast(dir, threads, outcomes),
        Mode::FastCheck => report_fast_check(dir, threads, outcomes),
    }
}

fn report_parse_only(dir: &Path, threads: usize, outcomes: &[FileOutcome]) {
    let mut lines = 0u64;
    let mut empty = 0u64;
    let mut parsed = 0u64;
    let mut parse_errs = 0u64;
    let mut headers = 0u64;
    let mut events = 0u64;
    let mut raws = 0u64;
    for o in outcomes {
        lines += o.lines;
        empty += o.empty;
        parsed += o.parsed;
        parse_errs += o.parse_errs;
        headers += o.headers;
        events += o.events;
        raws += o.raws;
    }
    println!("dsh-protocol parse-only");
    println!("dir: {}", dir.display());
    println!("threads: {threads}");
    println!("files: {}", outcomes.len());
    println!("lines: {lines} (empty {empty})");
    println!("parsed: {parsed} (headers {headers}, events {events}, raw {raws})");
    println!("parse errors: {parse_errs}");
    if parse_errs > 0 {
        std::process::exit(1);
    }
}

fn report_fast(dir: &Path, threads: usize, outcomes: &[FileOutcome]) {
    let mut lines = 0u64;
    let mut empty = 0u64;
    let mut fast_ok = 0u64;
    let mut fast_err = 0u64;
    for o in outcomes {
        lines += o.lines;
        empty += o.empty;
        fast_ok += o.fast_ok;
        fast_err += o.fast_err;
    }
    println!("dsh-protocol fast read path");
    println!("dir: {}", dir.display());
    println!("threads: {threads}");
    println!("files: {}", outcomes.len());
    println!("lines: {lines} (empty {empty})");
    println!("parsed: {fast_ok}");
    println!("unreadable: {fast_err} (session headers: no seq/time to report)");
}

fn report_fast_check(dir: &Path, threads: usize, outcomes: &[FileOutcome]) {
    let mut lines = 0u64;
    let mut empty = 0u64;
    let mut fast_ok = 0u64;
    let mut fast_err = 0u64;
    let mut compared = 0u64;
    let mut mismatches = 0u64;
    let mut lenient = 0u64;
    let mut examples: Vec<String> = Vec::new();
    for o in outcomes {
        lines += o.lines;
        empty += o.empty;
        fast_ok += o.fast_ok;
        fast_err += o.fast_err;
        compared += o.compared;
        mismatches += o.mismatches;
        lenient += o.lenient;
        examples.extend(o.mismatch_examples.iter().cloned());
    }
    examples.truncate(5);
    println!("dsh-protocol fast vs lossless field check");
    println!("dir: {}", dir.display());
    println!("threads: {threads}");
    println!("files: {}", outcomes.len());
    println!("lines: {lines} (empty {empty})");
    println!("fast parsed: {fast_ok}");
    println!("fast unreadable: {fast_err} (expected: session headers)");
    println!("compared: {compared}");
    println!("mismatches: {mismatches}");
    println!(
        "lenient reads: {lenient} (fast reads lines the lossless path keeps Raw: \
         lone surrogates inside skipped fields; Node reads them too)"
    );
    if !examples.is_empty() {
        println!();
        println!("first mismatches:");
        for m in &examples {
            println!("  {m}");
        }
    }
    if mismatches > 0 {
        std::process::exit(1);
    }
}

fn report_roundtrip(dir: &Path, threads: usize, outcomes: &[FileOutcome]) {
    let mut lines = 0u64;
    let mut headers = 0u64;
    let mut events = 0u64;
    let mut raws = 0u64;
    let mut empty = 0u64;
    let mut identical = 0u64;
    let mut diffs_total = 0u64;
    let mut per_type: BTreeMap<String, TypeCounts> = BTreeMap::new();
    let mut diffs: Vec<Diff> = Vec::new();
    let mut raw_examples: Vec<(String, u64, String)> = Vec::new();
    for o in outcomes {
        lines += o.lines;
        headers += o.headers;
        events += o.events;
        raws += o.raws;
        empty += o.empty;
        identical += o.identical;
        diffs_total += o.diffs_total;
        for (ty, c) in &o.per_type {
            let e = per_type.entry(ty.clone()).or_insert_with(TypeCounts::default);
            e.total += c.total;
            e.typed += c.typed;
            e.unknown += c.unknown;
            e.raw += c.raw;
        }
        diffs.extend(o.diffs.iter().cloned());
        for (line_no, head) in &o.raw_examples {
            raw_examples.push((o.path.clone(), *line_no, head.clone()));
        }
    }
    diffs.truncate(5);
    raw_examples.truncate(5);

    println!("dsh-protocol round-trip oracle");
    println!("dir: {}", dir.display());
    println!("threads: {threads}");
    println!("files: {}", outcomes.len());
    println!(
        "lines: {lines} (headers {headers}, events {events}, raw {raws}, empty {empty})"
    );
    if lines > 0 {
        println!(
            "identical: {identical}/{lines} ({:.4}%)",
            100.0 * (identical as f64) / (lines as f64)
        );
    }
    println!("differing: {diffs_total}");

    if !diffs.is_empty() {
        println!();
        println!("first differences:");
        for d in &diffs {
            println!("  {}:{} type={} first-diff-at byte {}", d.path, d.line_no, d.ty, d.at);
            println!("    expected: {}", d.expected);
            println!("    got:      {}", d.got);
        }
    }
    if !raw_examples.is_empty() {
        println!();
        println!("first raw-passthrough lines (serde_json cannot parse these):");
        for (path, line_no, head) in &raw_examples {
            println!("  {path}:{line_no}");
            println!("    {head}");
        }
    }

    println!();
    println!("per-type coverage:");
    println!(
        "{:<28}{:>9}{:>9}{:>9}{:>7}",
        "type", "lines", "typed", "unknown", "raw"
    );
    let mut rows: Vec<(String, TypeCounts)> = per_type.into_iter().collect();
    rows.sort_by(|a, b| b.1.total.cmp(&a.1.total).then_with(|| a.0.cmp(&b.0)));
    for (ty, c) in rows {
        println!(
            "{ty:<28}{:>9}{:>9}{:>9}{:>7}",
            c.total, c.typed, c.unknown, c.raw
        );
    }

    if diffs_total > 0 {
        std::process::exit(1);
    }
}
