//! E4a2: the recorded real traffic is the spec. Every ok pair in
//! `scratch/e4/oracle-1/pairs.jsonl` (written by tools/pair_recordings.py)
//! must produce exactly the recorded bytes:
//!
//!   engine_wire::prompt_cmd(&req, &cfg)  ==  PROMPT line + b"\n" + PROMPT body
//!   engine_wire::bgen_cmd(&req, &cfg, handle)  ==  BGEN line
//!
//! Ignored because it reads the recordings:
//!   cargo test --release -p engine-wire --test recorded_slots -- --ignored

use std::fs;
use std::path::{Path, PathBuf};

fn oracle_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scratch/e4/oracle-1")
}

/// Print bytes with escapes: printable ASCII as-is, \n \r \t named, the rest
/// as \xNN.
fn escape(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in bytes {
        match b {
            b'\n' => s.push_str("\\n"),
            b'\r' => s.push_str("\\r"),
            b'\t' => s.push_str("\\t"),
            0x20..=0x7e => s.push(b as char),
            _ => s.push_str(&format!("\\x{b:02x}")),
        }
    }
    s
}

/// 120 bytes centred on `off` (60 before, 60 after), clamped.
fn window(bytes: &[u8], off: usize) -> &[u8] {
    let start = off.saturating_sub(60);
    let end = (start + 120).min(bytes.len());
    &bytes[start..end]
}

struct Pair {
    request_dir: String,
    prompt_line: String,
    prompt_body_file: String,
    bgen_line: String,
    handle: i64,
}

fn read_pairs(dir: &Path) -> Vec<Pair> {
    let text = fs::read_to_string(dir.join("pairs.jsonl"))
        .unwrap_or_else(|e| panic!("cannot read pairs.jsonl: {e}"));
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let v: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("pairs.jsonl line {}: {e}", i + 1));
        if v["status"].as_str() != Some("ok") {
            continue;
        }
        out.push(Pair {
            request_dir: v["request_dir"].as_str().unwrap().to_string(),
            prompt_line: v["prompt_line"].as_str().unwrap().to_string(),
            prompt_body_file: v["prompt_body_file"].as_str().unwrap().to_string(),
            bgen_line: v["bgen_line"].as_str().unwrap().to_string(),
            handle: v["handle"].as_i64().unwrap(),
        });
    }
    out
}

#[test]
#[ignore]
fn recorded_slots() {
    let dir = oracle_dir();
    let pairs = read_pairs(&dir);
    assert!(!pairs.is_empty(), "no ok pairs in {}", dir.display());

    let cfg = engine_wire::ORACLE_SERVER;
    let mut compared = 0usize;
    let mut identical = 0usize;
    // (pair label, which command, expected bytes, got bytes)
    let mut first: Option<(String, &'static str, Vec<u8>, Vec<u8>)> = None;

    for pair in &pairs {
        let req_path = dir.join(&pair.request_dir).join("req.json");
        let request: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(&req_path)
                .unwrap_or_else(|e| panic!("{}: {e}", req_path.display())),
        )
        .unwrap_or_else(|e| panic!("{}: {e}", req_path.display()));
        let body = fs::read(dir.join(&pair.prompt_body_file))
            .unwrap_or_else(|e| panic!("{}: {e}", pair.prompt_body_file));

        // PROMPT command = PROMPT line + newline + body bytes.
        let mut expected_prompt = pair.prompt_line.as_bytes().to_vec();
        expected_prompt.push(b'\n');
        expected_prompt.extend_from_slice(&body);
        let got_prompt = engine_wire::prompt_cmd(&request, &cfg, &[]);

        // BGEN command = the BGEN line.
        let expected_bgen = pair.bgen_line.as_bytes().to_vec();
        let got_bgen = engine_wire::bgen_cmd(&request, &cfg, pair.handle);

        compared += 1;
        let prompt_ok = got_prompt == expected_prompt;
        let bgen_ok = got_bgen == expected_bgen;
        if prompt_ok && bgen_ok {
            identical += 1;
            continue;
        }
        if first.is_none() {
            let (which, exp, got) = if !prompt_ok {
                ("PROMPT", expected_prompt, got_prompt)
            } else {
                ("BGEN", expected_bgen, got_bgen)
            };
            first = Some((
                format!("{} (handle {})", pair.request_dir, pair.handle),
                which,
                exp,
                got,
            ));
        }
    }

    println!("pairs compared: {compared}");
    println!("pairs identical: {identical}");
    match first {
        None => println!("all {compared} pairs identical to the recordings"),
        Some((label, which, exp, got)) => {
            let min = exp.len().min(got.len());
            let off = (0..min)
                .find(|&i| exp[i] != got[i])
                .unwrap_or(min);
            println!("first difference: {label}, {which} command, byte offset {off}");
            println!("  expected ({} bytes): {}", exp.len(), escape(window(&exp, off)));
            println!("  got      ({} bytes): {}", got.len(), escape(window(&got, off)));
        }
    }
    assert_eq!(
        identical, compared,
        "{} of {compared} pairs differ; see the first difference above",
        compared - identical
    );
}