//! alloc_profile — heap-allocation profile of `judge_fast` (piece 3c part 4).
//!
//! Loads a corpus JSONL (default: scratch/corpus1_expanded.jsonl, the 45,276
//! real cases) as raw strings, parses each case's fields outside the profile
//! window, then runs `judge_fast` over every case exactly once under
//! `dhat::Profiler`. Every block dhat counts is therefore an allocation made
//! by `judge_fast` (or its callees) — not by corpus loading or parsing.
//!
//! Build and run (dhat must own the global allocator, so the feature is
//! required; the bin is gated on it in Cargo.toml):
//!   cargo build --release --features dhat-heap --bin alloc_profile
//!   ./target/release/alloc_profile --corpus scratch/corpus1_expanded.jsonl
//!
//! dhat writes `dhat-heap.json` in the current directory when the profiler is
//! dropped, and prints the totals to stderr. Options:
//!   --corpus <path>   corpus JSONL (default scratch/corpus1_expanded.jsonl)
//!   --home <dir>      $HOME passed to judge_fast (default /home/jkzero)
//!   --tool <t>        profile only cases whose tool == t (e.g. bash)
//!   --not-tool <t>    profile only cases whose tool != t (the non-bash half)

use serde::Deserialize;

use dsh_guard::fast::judge_fast;

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    tool: String,
    #[serde(default)]
    args_raw: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut corpus = String::from("scratch/corpus1_expanded.jsonl");
    let mut home = String::from("/home/jkzero");
    let mut only_tool: Option<String> = None;
    let mut not_tool: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--corpus" => {
                corpus = args
                    .get(i + 1)
                    .cloned()
                    .expect("--corpus needs a value");
                i += 2;
            }
            "--home" => {
                home = args
                    .get(i + 1)
                    .cloned()
                    .expect("--home needs a value");
                i += 2;
            }
            "--tool" => {
                only_tool = Some(
                    args.get(i + 1)
                        .cloned()
                        .expect("--tool needs a value"),
                );
                i += 2;
            }
            "--not-tool" => {
                not_tool = Some(
                    args.get(i + 1)
                        .cloned()
                        .expect("--not-tool needs a value"),
                );
                i += 2;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    // Load the corpus as raw strings and parse the fields judge_fast reads.
    // This happens BEFORE the profiler starts, so none of these allocations
    // are counted (dhat only tracks while a Profiler is alive).
    let text = std::fs::read_to_string(&corpus)
        .unwrap_or_else(|e| panic!("cannot read corpus {corpus}: {e}"));
    let mut cases: Vec<Case> = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let case: Case = serde_json::from_str(raw)
            .unwrap_or_else(|e| panic!("corpus line {idx} is not valid case JSON: {e}"));
        if let Some(t) = &only_tool {
            if &case.tool != t {
                continue;
            }
        }
        if let Some(t) = &not_tool {
            if &case.tool == t {
                continue;
            }
        }
        cases.push(case);
    }
    eprintln!("corpus: {} cases from {corpus}", cases.len());
    if cases.is_empty() {
        eprintln!("no cases match the tool filter");
        return;
    }

    // Profiled window: exactly one judge_fast decision per case.
    let profiler = dhat::Profiler::new_heap();
    let mut sink = 0u64;
    for case in &cases {
        let verdict = judge_fast(
            &case.tool,
            case.args_raw.as_deref(),
            case.reason.as_deref(),
            case.cwd.as_deref(),
            &home,
        );
        sink = sink.wrapping_add(verdict.rule_str().len() as u64);
    }
    println!(
        "alloc_profile: {} decisions (1 iter), sink {sink}",
        cases.len()
    );
    drop(profiler); // writes dhat-heap.json and prints the totals to stderr
}
