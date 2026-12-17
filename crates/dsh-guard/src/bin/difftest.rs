//! difftest — differential test of the Rust judge against the JS judge.
//!
//! Feeds the same request cases to both judges and compares the outcome and
//! rule:
//!   - Rust side: [`dsh_guard::judge`] in this process.
//!   - JS side: the real `decideRequest` of the dsh-auto-approve plugin, via
//!     the `scratch/js_judge.mjs` oracle (a node child process reading JSONL
//!     on stdin and writing one JSONL answer per case on stdout).
//!
//! Both sides see the same $HOME (the oracle child runs with HOME set), the
//! same tool/arguments/cwd/reason. A mismatch prints the case and exits 1.
//!
//! Usage:
//!   difftest --corpus <cases.jsonl> [--oracle <js_judge.mjs>] [--home <dir>]
//!            [--report <n>]
//!
//! Each corpus line is one case:
//!   {"tool":...,"callId":...|null,"argsRaw":...|null,"cwd":...|null,
//!    "reason":...|null}
//! `callId`/`argsRaw` null model the JS listener's unresolvable arguments
//! (no callId, no matching tool/call event, or arguments that fail
//! JSON.parse — the oracle reproduces all three from the same two fields).

use std::io::{BufRead, BufReader, Write};
use std::time::Instant;
use std::process::{Command, Stdio};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;
use serde_json::Value;

use dsh_guard::{Request, Verdict, escalation_mode, judge};
use dsh_guard::fast::judge_fast;

/// Counting allocator: wraps the system allocator and counts allocations.
/// Only used in bench mode to measure allocations per decision.
struct CountingAlloc;

static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    tool: String,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    args_raw: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut corpus = None;
    let mut oracle = None;
    let mut home = String::from("/home/jkzero");
    let mut report = 20usize;
    let mut bench = false;
    let mut fast_only = false;
    let mut dump_verdicts = false;
    let mut iters = 10usize;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--corpus" => {
                corpus = args.get(i + 1).cloned();
                i += 2;
            }
            "--oracle" => {
                oracle = args.get(i + 1).cloned();
                i += 2;
            }
            "--home" => {
                home = args.get(i + 1).cloned().expect("--home needs a value");
                i += 2;
            }
            "--report" => {
                report = args
                    .get(i + 1)
                    .and_then(|v| v.parse().ok())
                    .expect("--report needs a number");
                i += 2;
            }
            "--bench" => {
                bench = true;
                i += 1;
            }
            "--fast-only" => {
                fast_only = true;
                i += 1;
            }
            "--dump-verdicts" => {
                dump_verdicts = true;
                i += 1;
            }
            "--iters" => {
                iters = args
                    .get(i + 1)
                    .and_then(|v| v.parse().ok())
                    .expect("--iters needs a number");
                i += 2;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }
    let corpus = corpus.expect("usage: difftest --corpus <cases.jsonl> [--oracle <path>] [--home <dir>] [--report <n>]");
    let oracle = oracle.unwrap_or_else(|| "scratch/js_judge.mjs".to_string());

    // Read the corpus, keeping the raw lines for the oracle.
    let text = std::fs::read_to_string(&corpus)
        .unwrap_or_else(|e| panic!("cannot read corpus {corpus}: {e}"));
    let raw_lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    eprintln!("corpus: {} cases from {corpus}", raw_lines.len());

    let mut cases: Vec<Case> = Vec::with_capacity(raw_lines.len());
    for (idx, raw) in raw_lines.iter().enumerate() {
        cases.push(
            serde_json::from_str(raw)
                .unwrap_or_else(|e| panic!("corpus line {idx} is not valid case JSON: {e}")),
        );
    }

    if bench {
        bench_loop(&cases, &home, iters, fast_only);
        return;
    }

    if dump_verdicts {
        // Dump judge_fast verdicts as JSONL (outcome + rule) for JS mismatch check.
        let mut out = String::new();
        for case in &cases {
            let v = judge_fast(
                &case.tool,
                case.args_raw.as_deref(),
                case.reason.as_deref(),
                case.cwd.as_deref(),
                &home,
            );
            let decision = v.decision();
            let rule = v.rule_str();
            out.push_str(&format!("{{\"outcome\":\"{}\",\"rule\":\"{}\"}}\n", decision, rule));
        }
        std::fs::write("scratch/bench3c/rust_fast_verdicts.jsonl", out)
            .expect("cannot write verdicts file");
        eprintln!("dumped {} verdicts to scratch/bench3c/rust_fast_verdicts.jsonl", cases.len());
        return;
    }

    // Rust side: judge every case.
    let mut rust_verdicts: Vec<(Verdict, Case)> = Vec::with_capacity(raw_lines.len());
    for case in &cases {
        let request = build_request(case, &home);
        rust_verdicts.push((judge(&request), case.clone()));
    }

    // JS side: run the oracle over the same lines.
    let answers = run_oracle(&oracle, &home, &raw_lines);
    if answers.len() != raw_lines.len() {
        eprintln!(
            "ORACLE COUNT MISMATCH: corpus {} cases, oracle answered {}",
            raw_lines.len(),
            answers.len()
        );
        std::process::exit(1);
    }

    // Compare.
    let mut mismatches = 0usize;
    let mut thrown = 0usize;
    let mut shown = 0usize;
    let mut rule_tally: std::collections::BTreeMap<String, usize> = Default::default();
    for (idx, ((rust_v, case), answer)) in rust_verdicts.iter().zip(answers.iter()).enumerate() {
        let rust_outcome = rust_v.decision();
        let rust_rule = rust_v.rule();
        *rule_tally.entry(rust_rule.to_string()).or_default() += 1;
        let js = match answer {
            Ok(js) => js,
            Err(e) => {
                eprintln!("case {idx}: oracle line invalid: {e}");
                mismatches += 1;
                continue;
            }
        };
        if let Some(msg) = js.get("threw").and_then(Value::as_str) {
            thrown += 1;
            if shown < report {
                shown += 1;
                println!(
                    "MISMATCH(case {idx}, kind {:?}) JS threw (listener would log error.internal): {msg}\n  case: {}\n  rust: {rust_outcome} {rust_rule}",
                    case.kind,
                    raw_lines[idx],
                );
            }
            mismatches += 1;
            continue;
        }
        let js_outcome = js.get("outcome").and_then(Value::as_str).unwrap_or("?");
        let js_rule = js.get("rule").and_then(Value::as_str).unwrap_or("?");
        if js_outcome != rust_outcome || js_rule != rust_rule {
            mismatches += 1;
            if shown < report {
                shown += 1;
                println!(
                    "MISMATCH(case {idx}, kind {:?})\n  case: {}\n  rust: {rust_outcome} {rust_rule}\n  js:   {js_outcome} {js_rule}",
                    case.kind,
                    raw_lines[idx],
                );
            }
        }
    }

    println!(
        "cases: {}, mismatches: {} (JS throws: {}), reported: {shown}",
        raw_lines.len(),
        mismatches,
        thrown
    );
    println!("rule distribution (rust side):");
    for (rule, count) in &rule_tally {
        println!("  {count:>7}  {rule}");
    }
    if mismatches > 0 {
        std::process::exit(1);
    }
}

/// Build the judge request the way the JS listener resolves it: no callId or
/// no matching event (argsRaw null) or arguments that fail JSON.parse (serde
/// Err) all leave the JS judge with `undefined` — here Value::Null.
fn build_request(case: &Case, home: &str) -> Request {
    let arguments = match (&case.call_id, &case.args_raw) {
        (Some(_), Some(raw)) => serde_json::from_str::<Value>(raw).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    Request {
        tool_name: case.tool.clone(),
        arguments,
        escalation: escalation_mode(case.reason.as_deref()),
        session_cwd: case.cwd.clone(),
        home_dir: home.to_string(),
    }
}

/// Benchmark mode: run the whole judge path (case → Request → judge) `iters`
/// times over the corpus and report wall time, per-case time and peak RSS
/// (VmHWM from /proc/self/status).
fn bench_loop(cases: &[Case], home: &str, iters: usize, fast_only: bool) {
    let mut sink = 0u64;
    // Reset allocation counter before the timed loop.
    ALLOC_COUNT.store(0, Ordering::Relaxed);
    let start = Instant::now();
    for _ in 0..iters {
        for case in cases {
            if fast_only {
                let verdict = judge_fast(
                    &case.tool,
                    case.args_raw.as_deref(),
                    case.reason.as_deref(),
                    case.cwd.as_deref(),
                    home,
                );
                sink = sink.wrapping_add(verdict.rule_str().len() as u64);
            } else {
                let request = build_request(case, home);
                let verdict = judge(&request);
                sink = sink.wrapping_add(verdict.rule().len() as u64);
            }
        }
    }
    let elapsed = start.elapsed();
    let total = cases.len() * iters;
    let allocs = ALLOC_COUNT.load(Ordering::Relaxed);
    let allocs_per_decision = allocs as f64 / total as f64;
    let mode = if fast_only { "fast" } else { "literal" };
    println!(
        "bench ({mode}): {} cases x {} iters = {} decisions in {:.3}s ({:.1} ns/decision), {} allocs/decision, sink {sink}",
        cases.len(),
        iters,
        total,
        elapsed.as_secs_f64(),
        elapsed.as_nanos() as f64 / total as f64,
        allocs_per_decision,
    );
    println!("VmHWM: {}", vm_hwm());
}

/// Peak resident set size (VmHWM) of this process, in kB.
fn vm_hwm() -> String {
    match std::fs::read_to_string("/proc/self/status") {
        Ok(status) => status
            .lines()
            .find(|l| l.starts_with("VmHWM:"))
            .unwrap_or("VmHWM: ?")
            .to_string(),
        Err(_) => "VmHWM: unavailable".to_string(),
    }
}

/// Run the oracle: write every corpus line to its stdin, read one answer per
/// line from stdout. The writer runs on its own thread so a large corpus
/// cannot deadlock on the pipe buffers.
fn run_oracle(oracle: &str, home: &str, lines: &[&str]) -> Vec<Result<Value, String>> {
    let mut child = Command::new("node")
        .arg(oracle)
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot spawn oracle `node {oracle}`: {e}"));

    let mut stdin = child.stdin.take().expect("stdin piped");
    // Own the lines so the writer thread is 'static.
    let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
    let writer = std::thread::spawn(move || {
        let mut input = String::new();
        for line in &owned {
            input.push_str(line);
            input.push('\n');
        }
        stdin.write_all(input.as_bytes())
    });

    let stdout = child.stdout.take().expect("stdout piped");
    let reader = BufReader::new(stdout);
    let mut answers = Vec::new();
    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                answers.push(Err(format!("oracle stdout read error: {e}")));
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        answers.push(serde_json::from_str(&line).map_err(|e| format!("oracle line invalid: {e}")));
    }

    if let Err(e) = writer.join() {
        panic!("oracle stdin writer failed: {e:?}");
    }
    let status = child.wait().expect("oracle exit");
    if !status.success() {
        eprintln!("oracle exited with {status}");
    }
    answers
}
