//! E4c-1: end to end through the replay engine.
//!
//! Spawns one `tools/replay_engine.py` process (it replays the oracle-2
//! recording: the startup lines up to READY, then the PROMPT replies, PMATCH
//! replies and BT/BP/BDONE lines of the 129 complete stream=true pairs) and
//! one `engine_server::Driver`. For every pair, in handle order, the Driver
//! chats the recorded `req.json`; the SSE body it returns must equal
//! `resp.raw` after the normalization of notes-e4b.md STEP 3 (the same
//! `normalize` as engine-wire's `recorded_sse_real` test, copied below).
//!
//! Two checks ride along:
//!
//! - stdin: the commands the engine received (`--stdin-log`) must equal,
//!   command for command, the recorded `stdin.log` commands of each request —
//!   PROMPT with its body, the PMATCH replies, BGEN, BSTOP, PFREE. This is
//!   what verifies engine-wire's `prompt_cmd`/`bgen_cmd` against the real
//!   recording;
//! - cancel: with a dripped engine, cancelling after the first BT must end
//!   the run with a cancelled BDONE (the last engine line) and a valid,
//!   truncated SSE.
//!
//! Ignored because it reads the recordings and the real tokenizer:
//!   cargo test --release -p engine-server --test replay -- --ignored

use engine_server::Driver;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

fn oracle_dir() -> PathBuf {
    workspace("scratch/e4/oracle-2")
}

/// The single `live/<run>` directory of the oracle: the stdout.log the replay
/// engine prints and the stdin.log the stdin check compares against.
fn live_run(oracle: &Path) -> PathBuf {
    let live = oracle.join("live");
    let mut runs: Vec<PathBuf> = fs::read_dir(&live)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", live.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(runs.len(), 1, "expected one live run under {}", live.display());
    runs.pop().unwrap()
}

/// DSH_TOKENIZER_DIR for the whole test binary, set once (the Driver loads the
/// tokenizer from it at spawn).
fn set_tokenizer_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        std::env::set_var("DSH_TOKENIZER_DIR", workspace("scratch/e2/tok"));
    });
}

/// Print bytes with escapes: printable ASCII as-is, \n \r \t named, the rest
/// as \xNN. (From engine-wire/tests/recorded_sse_real.rs.)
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
/// (From engine-wire/tests/recorded_sse_real.rs.)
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
///    NUL placeholder. (From engine-wire/tests/recorded_sse_real.rs; the
///    driver's SSE must match resp.raw under exactly this normalization.)
fn normalize(bytes: &[u8]) -> Vec<u8> {
    let lines: Vec<&[u8]> = bytes.split_inclusive(|b| *b == b'\n').collect();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.starts_with(b":") {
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
        if let Some(id) = v.get("id").and_then(|v| v.as_str()) {
            if id.starts_with("chatcmpl-") {
                replace_span(&mut raw, id, b"\x00CID\x00");
            }
        }
        if let Some(created) = v.get("created") {
            replace_created(&mut raw, created);
        }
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
/// needle is absent. (From engine-wire/tests/recorded_sse_real.rs.)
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
/// (From engine-wire/tests/recorded_sse_real.rs.)
fn replace_span(raw: &mut Vec<u8>, value: &str, placeholder: &[u8]) {
    let needle = format!("\"id\": \"{value}\"").into_bytes();
    let mut replacement = b"\"id\": \"".to_vec();
    replacement.extend_from_slice(placeholder);
    replacement.push(b'"');
    replace_all(raw, &needle, &replacement);
}

/// Replace `"created": <n>` with `"created": \x00CREATED\x00`.
/// (From engine-wire/tests/recorded_sse_real.rs.)
fn replace_created(raw: &mut Vec<u8>, created: &serde_json::Value) {
    let needle = format!("\"created\": {created}").into_bytes();
    let replacement = b"\"created\": \x00CREATED\x00".to_vec();
    replace_all(raw, &needle, &replacement);
}

/// One stdin command from a stdin.log-format byte stream. Rust port of
/// `parse_stdin` in tools/pair_recordings.py: a PROMPT line announces its
/// body size; read exactly that many bytes after the line.
#[derive(Clone, PartialEq, Eq)]
struct Cmd {
    kind: String,
    line: Vec<u8>,
    body: Option<Vec<u8>>,
}

fn parse_stdin_commands(data: &[u8]) -> Vec<Cmd> {
    let mut cmds: Vec<Cmd> = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let (line, after) = match data[pos..].iter().position(|b| *b == b'\n') {
            Some(off) => (&data[pos..pos + off][..], pos + off + 1),
            None => (&data[pos..][..], data.len()),
        };
        if line.is_empty() {
            pos = after;
            continue;
        }
        if line.starts_with(b"PROMPT ") {
            let parts: Vec<&[u8]> = line.splitn(3, |b| *b == b' ').collect();
            assert_eq!(parts.len(), 3, "PROMPT line without body size: {}", escape(line));
            let nbytes: usize = std::str::from_utf8(parts[1])
                .unwrap()
                .parse()
                .unwrap_or_else(|e| panic!("PROMPT body size: {e}"));
            let body = data
                .get(after..after + nbytes)
                .unwrap_or_else(|| {
                    panic!("PROMPT at offset {pos} announced {nbytes} bytes, stream has fewer")
                });
            assert_eq!(body.len(), nbytes, "PROMPT body truncated");
            cmds.push(Cmd {
                kind: "PROMPT".to_string(),
                line: line.to_vec(),
                body: Some(body.to_vec()),
            });
            pos = after + nbytes;
        } else {
            let kind = line
                .split(|b| *b == b' ')
                .next()
                .unwrap()
                .to_vec();
            cmds.push(Cmd {
                kind: String::from_utf8_lossy(&kind).to_string(),
                line: line.to_vec(),
                body: None,
            });
            pos = after;
        }
    }
    cmds
}

/// One paired recording from pairs.jsonl, as far as this test needs it.
struct Pair {
    request_dir: String,
    handle: u64,
    /// The token count of the recorded BDONE line (`BDONE 0 <n> …`).
    bdone_n: usize,
}

fn load_pairs(oracle: &Path) -> Vec<Pair> {
    let pairs_path = oracle.join("pairs.jsonl");
    let text = fs::read_to_string(&pairs_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", pairs_path.display()));
    let mut pairs: Vec<Pair> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("{} line {}: {e}", pairs_path.display(), i + 1));
        // The complete stream=true pairs: the engine sent every BT id and a
        // BDONE, and the body is a full SSE stream ending in "data: [DONE]".
        if v["status"] != "ok" || v["complete"] != true || v["stream"] != true {
            continue;
        }
        let engine_lines: Vec<String> = serde_json::from_value(v["engine_lines"].clone())
            .unwrap_or_else(|e| panic!("pairs.jsonl line {}: engine_lines: {e}", i + 1));
        let bdone = engine_lines
            .iter()
            .find(|l| l.starts_with("BDONE "))
            .unwrap_or_else(|| panic!("pairs.jsonl line {}: no BDONE", i + 1));
        let bdone_n: usize = bdone
            .split_whitespace()
            .nth(2)
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("BDONE line without a token count: {bdone}"));
        pairs.push(Pair {
            request_dir: v["request_dir"]
                .as_str()
                .unwrap_or_else(|| panic!("pairs.jsonl line {}: no request_dir", i + 1))
                .to_string(),
            handle: v["handle"].as_u64().expect("handle"),
            bdone_n,
        });
    }
    assert!(!pairs.is_empty(), "no complete stream=true pairs in {}", pairs_path.display());
    pairs.sort_by_key(|p| p.handle);
    pairs
}

/// The recorded stdin commands for one request handle, in canonical order:
/// PROMPT (with its body), its PMATCH replies, BGEN, the one BSTOP inside the
/// BGEN..PFREE window, PFREE. (STEP 1 verified this shape on all 139 recorded
/// requests: every window holds exactly one BSTOP.)
fn recorded_request_commands(recorded: &[Cmd], bodies: &Path, handle: u64) -> Vec<Cmd> {
    let body = fs::read(bodies.join(format!("prompt-{handle}.body")))
        .unwrap_or_else(|e| panic!("handle {handle}: no body file: {e}"));
    let prom = recorded
        .iter()
        .find(|c| c.kind == "PROMPT" && c.body.as_deref() == Some(body.as_slice()))
        .unwrap_or_else(|| {
            panic!("handle {handle}: no PROMPT with that body in the recorded stdin.log")
        })
        .clone();
    let pmatch_line = format!("PMATCH {handle}");
    let pms: Vec<Cmd> = recorded
        .iter()
        .filter(|c| c.kind == "PMATCH" && c.line.as_slice() == pmatch_line.as_bytes())
        .cloned()
        .collect();
    assert!(
        (1..=2).contains(&pms.len()),
        "handle {handle}: {} PMATCH commands",
        pms.len()
    );
    let bgen_suffix = format!("#{handle}");
    let bgen_idx = recorded
        .iter()
        .position(|c| c.kind == "BGEN" && c.line.ends_with(bgen_suffix.as_bytes()))
        .unwrap_or_else(|| panic!("handle {handle}: no BGEN ending {bgen_suffix}"));
    let pf_idx = recorded
        .iter()
        .position(|c| c.kind == "PFREE" && c.line == format!("PFREE {handle}").as_bytes())
        .unwrap_or_else(|| panic!("handle {handle}: no PFREE {handle}"));
    assert!(bgen_idx < pf_idx, "handle {handle}: BGEN after PFREE");
    let bstops: Vec<Cmd> = recorded[(bgen_idx + 1)..pf_idx]
        .iter()
        .filter(|c| c.kind == "BSTOP")
        .cloned()
        .collect();
    assert_eq!(
        bstops.len(),
        1,
        "handle {handle}: {} BSTOP commands in the BGEN..PFREE window",
        bstops.len()
    );
    let mut out = vec![prom];
    out.extend(pms);
    out.push(recorded[bgen_idx].clone());
    out.push(bstops[0].clone());
    out.push(recorded[pf_idx].clone());
    out
}

/// Rewrite the replay engine's handle to the recorded one, in the commands
/// that carry it: PMATCH/PFREE field 1 and the BGEN `#<h>` suffix. PROMPT and
/// BSTOP carry no handle and pass through.
fn map_handle(c: &Cmd, from: i64, to: i64) -> Cmd {
    match c.kind.as_str() {
        "PMATCH" | "PFREE" => {
            let line = String::from_utf8_lossy(&c.line).to_string();
            let mut words = line.split_whitespace();
            let kind = words.next().unwrap();
            let h: i64 = words
                .next()
                .unwrap_or_else(|| panic!("{} line without a handle: {line}", c.kind))
                .parse()
                .unwrap_or_else(|e| panic!("{} handle: {e}", c.kind));
            assert_eq!(h, from, "{} carries handle {h}, expected {from}", c.kind);
            Cmd {
                kind: c.kind.clone(),
                line: format!("{kind} {to}").into_bytes(),
                body: None,
            }
        }
        "BGEN" => {
            let line = String::from_utf8_lossy(&c.line).to_string();
            let suffix = format!("#{from}");
            assert!(
                line.ends_with(&suffix),
                "BGEN does not end with {suffix}: {}",
                escape(&c.line)
            );
            let mapped = format!("{}#{to}", &line[..line.len() - suffix.len()]);
            Cmd {
                kind: c.kind.clone(),
                line: mapped.into_bytes(),
                body: None,
            }
        }
        _ => c.clone(),
    }
}

/// The engine's stdin log of the 129-pair test must equal the recorded stdin
/// log, request by request: this is what verifies engine-wire's prompt_cmd
/// and bgen_cmd against the real recording. The replay engine assigns a new
/// handle per request (task STEP 2), so each driver command that carries a
/// handle is mapped to the recorded handle of its request before the
/// comparison; everything else must be byte-identical.
#[test]
#[ignore]
fn replay_engine_sse() {
    set_tokenizer_env();
    let oracle = oracle_dir();
    let stdin_log = workspace("scratch/e4/replay-stdin-129.log");
    let cmd: Vec<String> = vec![
        "python3".to_string(),
        workspace("tools/replay_engine.py").display().to_string(),
        "--oracle".to_string(),
        oracle.display().to_string(),
        "--stdin-log".to_string(),
        stdin_log.display().to_string(),
    ];
    let mut driver =
        Driver::spawn(&cmd).unwrap_or_else(|e| panic!("cannot spawn the replay engine: {e}"));
    let pairs = load_pairs(&oracle);
    assert_eq!(pairs.len(), 129, "expected 129 complete stream=true pairs");

    // --- SSE: one chat per pair, in handle order, on this one driver -------
    let mut compared = 0usize;
    let mut identical = 0usize;
    let mut first: Option<(String, usize, Vec<u8>, Vec<u8>)> = None;
    for p in &pairs {
        let http_dir = oracle.join("http").join(&p.request_dir);
        let request: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(http_dir.join("req.json"))
                .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display())),
        )
        .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
        let sse = driver
            .chat(&request)
            .unwrap_or_else(|e| panic!("handle {}: chat failed: {e}", p.handle));
        let resp_raw = fs::read(http_dir.join("resp.raw"))
            .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));
        let expected = normalize(&resp_raw);
        let got = normalize(&sse);
        compared += 1;
        if got == expected {
            identical += 1;
        } else if first.is_none() {
            let min = got.len().min(expected.len());
            let off = (0..min).find(|&i| got[i] != expected[i]).unwrap_or(min);
            first = Some((p.request_dir.clone(), off, expected, got));
        }
    }
    println!("requests compared: {compared}");
    println!("identical: {identical}");
    match first {
        None => println!("all {compared} SSE bodies identical end to end through the replay engine"),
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

    // --- stdin: the engine saw exactly the recorded commands ---------------
    let engine_cmds =
        parse_stdin_commands(&fs::read(&stdin_log).unwrap_or_else(|e| panic!("{}: {e}", stdin_log.display())));
    // The Driver chats one request at a time, so its commands form sequential
    // blocks PROMPT .. PFREE, one per request, in chat order.
    let mut blocks: Vec<Vec<Cmd>> = Vec::new();
    let mut cur: Vec<Cmd> = Vec::new();
    for c in engine_cmds {
        let starts_request = c.kind == "PROMPT";
        let ends_request = c.kind == "PFREE";
        if starts_request && !cur.is_empty() {
            blocks.push(std::mem::take(&mut cur));
        }
        cur.push(c);
        if ends_request {
            blocks.push(std::mem::take(&mut cur));
        }
    }
    assert!(cur.is_empty(), "the engine stdin log ends mid-request");
    assert_eq!(blocks.len(), compared, "one stdin block per request");

    let recorded_path = live_run(&oracle).join("stdin.log");
    let recorded = parse_stdin_commands(
        &fs::read(&recorded_path)
            .unwrap_or_else(|e| panic!("{}: {e}", recorded_path.display())),
    );
    let bodies = oracle.join("bodies");
    let mut stdin_identical = 0usize;
    let mut first_cmd: Option<(u64, String)> = None;
    for (i, p) in pairs.iter().enumerate() {
        let drv = &blocks[i];
        // The handle the engine assigned to this request: the PMATCH and PFREE
        // lines carry it, and so does the BGEN #suffix.
        let drv_handle = drv
            .iter()
            .find_map(|c| {
                if c.kind == "PMATCH" || c.kind == "PFREE" {
                    std::str::from_utf8(&c.line)
                        .ok()
                        .and_then(|l| l.split_whitespace().nth(1).and_then(|h| h.parse().ok()))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| panic!("request {}: no handle in its commands", p.handle));
        let rec = recorded_request_commands(&recorded, &bodies, p.handle);
        let mapped: Vec<Cmd> = drv
            .iter()
            .map(|c| map_handle(c, drv_handle, p.handle as i64))
            .collect();
        if mapped == rec {
            stdin_identical += 1;
        } else if first_cmd.is_none() {
            let diff = (0..mapped.len().max(rec.len())).find_map(|j| {
                let a = rec.get(j).map(|c| String::from_utf8_lossy(&c.line).to_string());
                let b = mapped.get(j).map(|c| String::from_utf8_lossy(&c.line).to_string());
                (a != b).then_some((j, a.unwrap_or_default(), b.unwrap_or_default()))
            });
            first_cmd = Some(match diff {
                Some((j, a, b)) => (
                    p.handle,
                    format!("command {j}: recorded {a:?} | driver {b:?}"),
                ),
                None => (
                    p.handle,
                    format!(
                        "command counts differ: recorded {} vs driver {}",
                        rec.len(),
                        mapped.len()
                    ),
                ),
            });
        }
    }
    println!("stdin commands identical: {stdin_identical} of {compared}");
    match first_cmd {
        None => println!(
            "every request sent exactly the recorded PROMPT/PMATCH/BGEN/BSTOP/PFREE commands \
             (handles mapped: the replay engine assigns new ones)"
        ),
        Some((h, detail)) => println!("first stdin difference: handle {h}: {detail}"),
    }
    assert_eq!(
        stdin_identical, compared,
        "{}/{} requests sent different stdin commands; see the first difference above",
        compared - stdin_identical,
        compared
    );
}

/// Cancel after the first BT: with the engine dripping its lines, a thread
/// that wakes on the first-BT event cancels there; chat() must return the cut
/// SSE, whose last engine line is the cancelled BDONE.
#[test]
#[ignore]
fn cancel_after_first_bt() {
    set_tokenizer_env();
    let oracle = oracle_dir();
    let stdin_log = workspace("scratch/e4/replay-stdin-cancel.log");
    let cmd: Vec<String> = vec![
        "python3".to_string(),
        workspace("tools/replay_engine.py").display().to_string(),
        "--oracle".to_string(),
        oracle.display().to_string(),
        "--drip-ms".to_string(),
        "20".to_string(),
        "--stdin-log".to_string(),
        stdin_log.display().to_string(),
    ];
    let mut driver =
        Driver::spawn(&cmd).unwrap_or_else(|e| panic!("cannot spawn the replay engine: {e}"));
    let pairs = load_pairs(&oracle);
    // Handle 12: complete stream pair, 214 recorded tokens, two PMATCH replies.
    let p = pairs
        .iter()
        .find(|p| p.handle == 12)
        .expect("handle 12 is a complete stream pair");
    let http_dir = oracle.join("http").join(&p.request_dir);
    let request: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(http_dir.join("req.json"))
            .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display())),
    )
    .unwrap_or_else(|e| panic!("{}: {e}", http_dir.display()));

    // Cancel on the event, never on a wait: a thread that wakes when chat()
    // feeds the first BT of this request and cancels right there.
    let rx = driver.on_first_bt();
    let d2 = driver.clone();
    let canceler = std::thread::spawn(move || {
        rx.recv().expect("the first BT of handle 12");
        d2.cancel().expect("BSTOP while the run is dripped");
    });

    let sse = driver
        .chat(&request)
        .expect("chat returns when the cancelled BDONE arrives");
    canceler.join().expect("cancel thread");

    // The cancelled BDONE itself: the last engine line fed to ChatStream.
    let last = driver
        .last_engine_line()
        .unwrap_or_else(|| panic!("no engine line was fed"));
    assert!(
        last.starts_with("BDONE ") && last.contains("cancelled"),
        "the last engine line is not a cancelled BDONE: {last}"
    );

    // A valid, truncated SSE.
    assert!(
        sse.ends_with(b"data: [DONE]\n\n"),
        "the cut SSE must end with data: [DONE]"
    );
    let mut completion_tokens: Option<u64> = None;
    let mut last_finish: Option<String> = None;
    for line in sse.split(|b| *b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let payload = line
            .strip_prefix(b"data: ")
            .unwrap_or_else(|| panic!("SSE line is not a data line: {}", escape(line)));
        if payload.starts_with(b"[DONE]") {
            continue;
        }
        let text = std::str::from_utf8(payload)
            .unwrap_or_else(|e| panic!("data payload is not UTF-8: {e}"));
        let v: serde_json::Value = serde_json::from_str(text)
            .unwrap_or_else(|e| panic!("data payload is not JSON: {e}"));
        if let Some(usage) = v.get("usage") {
            completion_tokens = usage.get("completion_tokens").and_then(|v| v.as_u64());
        }
        if let Some(fr) = v
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|ch| ch.get("finish_reason"))
            .and_then(|v| v.as_str())
        {
            last_finish = Some(fr.to_string());
        }
    }
    let n = completion_tokens.unwrap_or_else(|| panic!("the cut SSE carries no usage chunk"));
    assert!(n > 0, "the cancel arrived before any token was fed");
    assert!(
        n < p.bdone_n as u64,
        "completion_tokens {n} is not truncated below the recorded {}",
        p.bdone_n
    );
    // A cancelled BDONE is never "length" (not capped) and never "tool_calls"
    // (that needs finish_word == "stop"); the full run of handle 12 finished
    // with "tool_calls", so "stop" also proves this was not the full run.
    assert_eq!(
        last_finish.as_deref(),
        Some("stop"),
        "a cancelled BDONE finishes with stop"
    );

    // The engine saw the BSTOP.
    let engine_cmds = parse_stdin_commands(
        &fs::read(&stdin_log).unwrap_or_else(|e| panic!("{}: {e}", stdin_log.display())),
    );
    assert!(
        engine_cmds.iter().any(|c| c.kind == "BSTOP"),
        "no BSTOP reached the engine"
    );
    println!("cancel: {n} of {} tokens fed, cancelled BDONE, valid cut SSE", p.bdone_n);
}
