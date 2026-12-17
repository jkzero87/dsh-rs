//! Byte-identity oracle for dsh-protocol.
//!
//! Reads every session log under --dir (default: the live dsh sessions dir),
//! decompresses each zstd file in-process, and checks that every line
//! survives parse_line -> to_line byte-for-byte. Prints per-event-type typed
//! coverage, the first differences and the first raw-passthrough lines.
//! Exits 1 on any difference.
//!
//! Usage: roundtrip [--dir PATH] [--threads N]

use dsh_protocol::{EventData, Record, parse_line, to_line};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut dir: Option<PathBuf> = None;
    let mut threads: Option<usize> = None;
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
            other => die(&format!("unknown argument: {other}")),
        }
    }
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
        pool.install(|| files.par_iter().map(|p| process_file(p)).collect());

    report(&dir, threads, &outcomes);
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
}

fn process_file(path: &Path) -> FileOutcome {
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

        let rec = match parse_line(&line) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("parse_line error {}:{line_no}: {e}", out.path);
                out.diffs_total += 1;
                continue;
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
    out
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

fn report(dir: &Path, threads: usize, outcomes: &[FileOutcome]) {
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