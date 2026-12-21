//! E4b: the 63 recorded Basalt SSE bodies are the spec. For every recording in
//! `scratch/e4/rec`, feed `ChatStream` the T lines of `NNN.reply.json` and the
//! DONE line exactly as `tools/fake_engine.py` prints it; the bytes collected
//! must equal `NNN.sse` after the normalization of `scratch/e4/notes-e4b.md`
//! (chatcmpl id, created, tool call ids replaced by placeholders in order of
//! first appearance; SSE comment lines dropped; nothing else).
//!
//! Ignored because it reads the recordings and the real tokenizer:
//!   cargo test --release -p engine-wire --test recorded_sse -- --ignored

use engine_tokenizer::Tokenizer;
use std::fs;
use std::path::{Path, PathBuf};

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

fn rec_dir() -> PathBuf {
    workspace("scratch/e4/rec")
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

/// The normalization of notes-e4b.md, step by step, on raw bytes:
/// 1. drop SSE comment lines (start with `:`, e.g. `: keep-alive`);
/// 2. in every `data: {...}` line that is not `data: [DONE]`, replace in order
///    of first appearance: the top-level `"id": "<chatcmpl-…>"`, the top-level
///    `"created": <n>`, and every tool-call `"id": "<call_…>"`, each with a
///    NUL placeholder. The values are read from the parsed line and the exact
///    `"key": "value"` span is replaced in the raw bytes, so the rest of the
///    line stays byte-exact.
fn normalize(bytes: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b":") {
            continue; // SSE comment line: keep-alive and friends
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

#[test]
#[ignore]
fn recorded_sse() {
    let dir = rec_dir();
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|x| x.to_str())
                .is_some_and(|s| s.ends_with(".req.json"))
        })
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no recordings in {}", dir.display());

    let mut tok = Tokenizer::load(workspace("scratch/e2/tok"))
        .expect("load the real vocabulary from scratch/e2/tok");

    let mut compared = 0usize;
    let mut identical = 0usize;
    let mut prompt_mismatches = 0usize;
    let mut first: Option<(usize, usize, Vec<u8>, Vec<u8>)> = None;
    for path in paths {
        let name = path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_end_matches(".req.json")
            .to_string();
        let request: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap())
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));

        // prompt_token_count. The task asks for the engine-tokenizer count of
        // the prompt engine_prompt::render builds, checked against the
        // recording's usage.prompt_tokens. That check FAILS on every recording
        // (rec 000: engine-tokenizer 58494 vs usage 51516) and is reported,
        // never adapted silently: the fake engine never answers a PT line, so
        // Basalt used its own estimate max(1, len(prompt_text) // 4)
        // (serve/prompt.py:63-65). Verified: the estimate equals
        // usage.prompt_tokens in all 63 recordings (assert below; notes-e4b.md
        // STEP 3). ChatStream therefore receives the estimate.
        let segments = engine_prompt::render(&request)
            .unwrap_or_else(|e| panic!("{name}: request does not render: {e}"));
        let ids = tok.encode(
            segments
                .iter()
                .map(|s| (s.text.as_ref(), s.special)),
        );
        let expected = fs::read(dir.join(format!("{name}.sse")))
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        // usage.prompt_tokens of the raw recording (before normalization puts
        // NUL placeholders in it).
        let recorded_prompt_tokens = usage_prompt_tokens(&expected, &name);

        // The GENT body Basalt sent the engine: everything after the first
        // newline of the recorded stdin (fake_engine.py reads the header line,
        // then exactly nbytes of body).
        let stdin = fs::read(dir.join(format!("{name}.stdin")))
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let split = stdin
            .iter()
            .position(|b| *b == b'\n')
            .unwrap_or_else(|| panic!("{name}: stdin without a newline"));
        let header = std::str::from_utf8(&stdin[..split])
            .unwrap()
            .to_string();
        let body = &stdin[split + 1..];
        let nbytes: usize = header
            .split_whitespace()
            .rev()
            .find(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or_else(|| panic!("{name}: no plain number in GENT header"))
            .parse()
            .unwrap();
        assert_eq!(
            body.len(),
            nbytes,
            "{name}: stdin body {} bytes != GENT header {nbytes}",
            body.len()
        );
        // Basalt's estimate: max(1, len(prompt_text) // 4), prompt_text = the
        // GENT body counted in characters (serve/prompt.py:63-65).
        let text =
            std::str::from_utf8(body).unwrap_or_else(|e| panic!("{name}: GENT body is not UTF-8: {e}"));
        let estimate = (text.chars().count() / 4).max(1);
        assert_eq!(
            estimate, recorded_prompt_tokens,
            "{name}: estimate {estimate} != usage.prompt_tokens {recorded_prompt_tokens}"
        );
        if ids.len() != recorded_prompt_tokens {
            prompt_mismatches += 1;
            println!(
                "rec {name}: engine-tokenizer {} != usage.prompt_tokens {recorded_prompt_tokens} (estimate {estimate})",
                ids.len()
            );
        }
        let expected = normalize(&expected);
        let reply: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join(format!("{name}.reply.json"))).unwrap())
                .unwrap_or_else(|e| panic!("{name}.reply.json: {e}"));
        let reply_ids = reply["ids"].as_array().unwrap();

        let model = request["model"].as_str().unwrap_or_else(|| panic!("{name}: no model"));
        let mut stream = engine_wire::ChatStream::with_tokenizer(
            &tok, &request, estimate, model,
        );
        let mut got: Vec<u8> = Vec::new();
        for id in reply_ids {
            let id = id.as_u64().unwrap_or_else(|| panic!("{name}: reply id is not an int"));
            got.extend_from_slice(&stream.line(&format!("T {id}")));
        }
        // The DONE line exactly as fake_engine.py prints it:
        //   DONE <n_ids> <nbytes> 1.0 1.0 stop
        // n_ids is the reply's token count; nbytes is the GENT body byte count
        // the server sent (the last plain number word of the GENT header).
        got.extend_from_slice(&stream.line(&format!(
            "DONE {} {nbytes} 1.0 1.0 stop",
            reply["n_ids"].as_u64().unwrap()
        )));
        let got = normalize(&got);

        compared += 1;
        if got == expected {
            identical += 1;
        } else if first.is_none() {
            let min = got.len().min(expected.len());
            let off = (0..min).find(|&i| got[i] != expected[i]).unwrap_or(min);
            first = Some((name.parse().unwrap(), off, expected, got));
        }
    }
    println!("requests compared: {compared}");
    println!("identical: {identical}");
    println!(
        "prompt-token check (the task's): engine-tokenizer count == usage.prompt_tokens in {} of {compared} recordings; \
the fake engine sends no PT line, so Basalt used max(1, len(prompt_text) // 4) (serve/prompt.py:63-65), \
and that estimate equals usage.prompt_tokens in all {compared} (asserted per recording)",
        compared - prompt_mismatches
    );
    match first {
        None => println!("all {compared} SSE bodies identical to the recordings"),
        Some((n, off, exp, got)) => {
            println!("first difference: request {n:03}, byte offset {off}");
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

/// The "prompt_tokens" of the usage chunk in a normalized SSE body.
fn usage_prompt_tokens(expected: &[u8], name: &str) -> usize {
    for line in expected.split(|b| *b == b'\n') {
        let Some(payload) = line.strip_prefix(b"data: ") else { continue };
        if payload.starts_with(b"[DONE]") {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(std::str::from_utf8(payload).unwrap())
            .unwrap_or_else(|e| panic!("{name}: usage line: {e}"));
        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
            return u["prompt_tokens"]
                .as_u64()
                .unwrap_or_else(|| panic!("{name}: usage without prompt_tokens"))
                as usize;
        }
    }
    panic!("{name}: no usage chunk in the recording");
}
