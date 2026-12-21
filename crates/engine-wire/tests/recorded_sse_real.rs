//! E4b2: the 129 complete stream=true pairs of `scratch/e4/oracle-2` are the
//! spec for the real slot protocol. `tools/pair_recordings.py` paired every
//! recorded chat request with the engine PROMPT/BGEN it caused and recorded,
//! per pair: the PROMPT reply ("PROMPT <handle> <ntok>"), the reused count of
//! its REUSED line, the run lines around the block (PMATCH/RESUME/REUSED),
//! and every engine line from its BGEN to its BDONE (the DONE line, the
//! BT/BP lines of the block plus the BDONE line). For every complete pair:
//! feed `ChatStream::with_prompt_info` the PROMPT reply, the run lines and
//! the block's engine lines in order; the bytes
//! collected must equal `resp.raw` after the normalization of
//! scratch/e4/notes-e4b.md STEP 3 (chatcmpl id, created, tool call ids
//! replaced by placeholders in order of first appearance; SSE comment lines
//! — the `: keep-alive` lines resp.raw carries — dropped; nothing else),
//! extended for the real bodies: a keep-alive comment EVENT (the comment line
//! plus the blank line that closes it) goes entirely, since Basalt's heartbeat
//! sits between data events and ChatStream produces none.
//!
//! Ignored because it reads the recordings and the real tokenizer:
//!   cargo test --release -p engine-wire --test recorded_sse_real -- --ignored

use engine_tokenizer::Tokenizer;
use std::fs;
use std::path::{Path, PathBuf};

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

fn oracle_dir() -> PathBuf {
    workspace("scratch/e4/oracle-2")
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

/// Up to 120 bytes centred on `off` (60 before, 60 after), clamped.
fn window(bytes: &[u8], off: usize) -> &[u8] {
    let start = off.saturating_sub(60);
    let end = (start + 120).min(bytes.len());
    &bytes[start..end]
}

/// The normalization of notes-e4b.md STEP 3, step by step, on raw bytes:
/// 1. drop SSE comment events (start with `:`, e.g. `: keep-alive`, plus the
///    blank line that closes the event);
/// 2. in every `data: {...}` line that is not `data: [DONE]`, replace in order
///    of first appearance: the top-level `"id": "<chatcmpl-…>"`, the top-level
///    `"created": <n>`, and every tool-call `"id": "<call_…>"`, each with a
///    NUL placeholder. The values are read from the parsed line and the exact
///    `"key": "value"` span is replaced in the raw bytes, so the rest of the
///    line stays byte-exact.
fn normalize(bytes: &[u8]) -> Vec<u8> {
    let lines: Vec<&[u8]> = bytes.split_inclusive(|b| *b == b'\n').collect();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.starts_with(b":") {
            // SSE comment event: the comment line and the blank line that
            // closes it (when present) — Basalt's keep-alive between data
            // events; ChatStream emits none.
            if i < lines.len() && lines[i] == b"\n" {
                i += 1;
            }
            continue;
        }
        let Some(payload) = line.strip_prefix(b"data: ") else {
            out.extend_from_slice(line);
            continue;
        };
        if payload.starts_with(b"[DONE]") {
            out.extend_from_slice(line);
            continue;
        }
        let text = std::str::from_utf8(payload)
            .unwrap_or_else(|e| panic!("recorded SSE line is not UTF-8: {e}"));
        let v: serde_json::Value = serde_json::from_str(text.trim_end_matches('\n'))
            .unwrap_or_else(|e| panic!("recorded SSE line is not JSON: {e}"));
        let mut raw = payload.to_vec();
        // 1. top-level id (chatcmpl …)
        if let Some(id) = v.get("id").and_then(|v| v.as_str()) {
            if id.starts_with("chatcmpl-") {
                replace_span(&mut raw, id, b"\x00CID\x00");
            }
        }
        // 2. top-level created
        if let Some(created) = v.get("created") {
            replace_created(&mut raw, created);
        }
        // 3. tool call ids
        if let Some(calls) = v
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|ch| ch.get("delta"))
            .and_then(|d| d.get("tool_calls"))
            .and_then(|v| v.as_array())
        {
            for tc in calls {
                if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                    if id.starts_with("call_") {
                        replace_span(&mut raw, id, b"\x00TCID\x00");
                    }
                }
            }
        }
        out.extend_from_slice(b"data: ");
        out.extend_from_slice(&raw);
    }
    out
}

/// Replace every occurrence of `needle` with `replacement`; panic when the
/// needle is absent (normalization must never pass a line through silently).
fn replace_all(raw: &mut Vec<u8>, needle: &[u8], replacement: &[u8]) {
    let mut found = false;
    let mut i = 0usize;
    let mut kept: Vec<u8> = Vec::with_capacity(raw.len());
    while i < raw.len() {
        if !needle.is_empty() && raw[i..].starts_with(needle) {
            kept.extend_from_slice(replacement);
            i += needle.len();
            found = true;
        } else {
            kept.push(raw[i]);
            i += 1;
        }
    }
    assert!(found, "normalization: needle not found: {}", escape(needle));
    *raw = kept;
}

/// Replace every `"id": "<value>"` span with `"id": "<placeholder>"`.
fn replace_span(raw: &mut Vec<u8>, value: &str, placeholder: &[u8]) {
    let needle = format!("\"id\": \"{value}\"").into_bytes();
    let mut replacement = b"\"id\": \"".to_vec();
    replacement.extend_from_slice(placeholder);
    replacement.push(b'"');
    replace_all(raw, &needle, &replacement);
}

/// Replace `"created": <n>` with `"created": \x00CREATED\x00`.
fn replace_created(raw: &mut Vec<u8>, created: &serde_json::Value) {
    let needle = format!("\"created\": {created}").into_bytes();
    let replacement = b"\"created\": \x00CREATED\x00".to_vec();
    replace_all(raw, &needle, &replacement);
}

/// One paired recording from pairs.jsonl, as far as this test needs it.
struct Pair {
    request_dir: String,
    handle: u64,
    prompt_ntok: usize,
    reused: usize,
    prompt_reply: String,
    run_lines: Vec<String>,
    engine_lines: Vec<String>,
}

#[test]
#[ignore]
fn recorded_sse_real() {
    let dir = oracle_dir();
    let pairs_path = dir.join("pairs.jsonl");
    let text = fs::read_to_string(&pairs_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", pairs_path.display()));
    let mut pairs: Vec<Pair> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("{} line {}: {e}", pairs_path.display(), i + 1));
        // The test compares the complete stream=true pairs: the engine sent
        // every BT id and a BDONE, and the body is a full SSE stream ending in
        // "data: [DONE]". The stream=false pairs carry a JSON body, not SSE.
        if v["status"] != "ok" || v["complete"] != true || v["stream"] != true {
            continue;
        }
        pairs.push(Pair {
            request_dir: v["request_dir"]
                .as_str()
                .unwrap_or_else(|| panic!("pairs.jsonl line {}: no request_dir", i + 1))
                .to_string(),
            handle: v["handle"].as_u64().expect("handle"),
            prompt_ntok: v["prompt_ntok"].as_u64().expect("prompt_ntok") as usize,
            reused: v["reused"].as_u64().expect("reused") as usize,
            prompt_reply: v["prompt_reply"]
                .as_str()
                .unwrap_or_else(|| panic!("pairs.jsonl line {}: no prompt_reply", i + 1))
                .to_string(),
            run_lines: serde_json::from_value(v["run_lines"].clone())
                .unwrap_or_else(|e| panic!("pairs.jsonl line {}: run_lines: {e}", i + 1)),
            engine_lines: serde_json::from_value(v["engine_lines"].clone())
                .unwrap_or_else(|e| panic!("pairs.jsonl line {}: engine_lines: {e}", i + 1)),
        });
    }
    assert!(!pairs.is_empty(), "no complete stream=true pairs in {}", pairs_path.display());
    pairs.sort_by_key(|p| p.handle);

    let tok = Tokenizer::load(workspace("scratch/e2/tok"))
        .expect("load the real vocabulary from scratch/e2/tok");

    let mut compared = 0usize;
    let mut identical = 0usize;
    let mut first: Option<(String, usize, Vec<u8>, Vec<u8>)> = None;
    for p in &pairs {
        let http_dir = dir.join("http").join(&p.request_dir);
        let request: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(http_dir.join("req.json"))
                .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display())),
        )
        .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
        let resp_raw = fs::read(http_dir.join("resp.raw"))
            .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));

        let model = request["model"]
            .as_str()
            .unwrap_or_else(|| panic!("{}: no model", p.request_dir));
        let mut stream = engine_wire::ChatStream::with_prompt_info(
            &tok,
            &request,
            engine_wire::PromptInfo { ntok: p.prompt_ntok, reused: p.reused },
            model,
        );
        let mut got: Vec<u8> = Vec::new();
        // The engine's words for this request in log order: the PROMPT reply,
        // the run lines (PMATCH/RESUME/REUSED), then the block (DONE, BT/BP,
        // BDONE). ChatStream takes the prompt figures from the PROMPT/REUSED
        // lines; with_prompt_info carries the same figures up front.
        let fed = std::iter::once(&p.prompt_reply)
            .chain(p.run_lines.iter())
            .chain(p.engine_lines.iter());
        for engine_line in fed {
            got.extend_from_slice(&stream.line(engine_line));
        }

        let expected = normalize(&resp_raw);
        let got = normalize(&got);
        compared += 1;
        if got == expected {
            identical += 1;
        } else if first.is_none() {
            let min = got.len().min(expected.len());
            let off = (0..min).find(|&i| got[i] != expected[i]).unwrap_or(min);
            first = Some((p.request_dir.clone(), off, expected, got));
        }
    }
    println!("pairs compared: {compared}");
    println!("identical: {identical}");
    match first {
        None => println!("all {compared} SSE bodies identical to the recordings"),
        Some((d, off, exp, got)) => {
            println!("first difference: {d}, byte offset {off}");
            println!("  expected ({} bytes): {}", exp.len(), escape(window(&exp, off)));
            println!("  got      ({} bytes): {}", got.len(), escape(window(&got, off)));
        }
    }
    assert_eq!(
        identical, compared,
        "{} of {compared} SSE bodies differ; see the first difference above",
        compared - identical
    );
}
