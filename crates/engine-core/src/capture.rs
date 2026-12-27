//! Capture mode (E5_MODE=capture): reads token sequences and saves, for every position, the row the draft model
//! reads — its projected and normed context, `width` floats (the model's n_embd, 2048 in the training model). The
//! drafter's rows hook (capture_on) appends the rows of every lane 1 commit; after each prefill piece capture_rows
//! copies them out and clears them.
//!
//! The sequences come from E5_REQUESTS (jsonl: session, kind, ids, spans), shortest first, each cut to
//! max_context - 2048 tokens and then down to a multiple of 2048 (skipped when nothing is left). Each becomes
//! E5_OUT/<session>.npy: uint8 float8_e4m3fn (round to nearest even, clamp to ±448), shape [tokens, width], C
//! order, written to a .tmp file piece by piece and renamed, plus one index.jsonl line with the ids and the spans
//! cut to the same length (empty spans dropped). Resumable: sessions already in the index are skipped and a
//! leftover .tmp is overwritten. One stderr line per sequence; the last line is CAPTURE DONE or CAPTURE STOPPED
//! AT LIMIT. The release profile panics on abort, so nothing here unwraps or indexes unchecked on data that
//! comes from files: every step returns its error text and `e5_main` puts it on stderr and returns 1.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use crate::api::Engine;

/// The piece size and the draft model's row width: the draft reads 2048 positions at a time (kTapRows) and the
/// training model's n_embd is 2048, so every prefill piece is exactly 2048 tokens and every .npy is
/// [tokens, 2048].
const PIECE: usize = 2048;

/// The C entry point of E5_MODE=capture: E5_REQUESTS (the jsonl), E5_OUT (the folder) and E5_LIMIT (optional: at
/// most this many sequences), then `run_with` over them.
pub fn run(engine: &Engine) -> Result<(), String> {
    let requests = env_capture("E5_REQUESTS")?;
    let out = env_capture("E5_OUT")?;
    let limit = match std::env::var("E5_LIMIT") {
        Ok(text) => {
            let text = text.trim();
            if text.is_empty() {
                None
            } else {
                Some(text
                    .parse::<usize>()
                    .map_err(|e| format!("capture: E5_LIMIT '{text}' is not a count: {e}"))?)
            }
        }
        Err(_) => None,
    };
    run_with(engine, Path::new(&requests), Path::new(&out), limit)
}

/// The capture over `requests` into `out`, at most `limit` sequences.
pub fn run_with(engine: &Engine, requests: &Path, out: &Path, limit: Option<usize>) -> Result<(), String> {
    let mut sequences = read_sequences(requests)?;
    if sequences.is_empty() {
        return Err(format!("capture: {} carries no sequence", requests.display()));
    }
    // Shortest first; ties keep the file's order.
    sequences.sort_by_key(|sequence| sequence.ids.len());
    // Resume: the sessions already in the index are done; the rest is this run's plan.
    let done_sessions = index_sessions(out)?;
    let total = sequences
        .iter()
        .filter(|sequence| !done_sessions.contains(&sequence.session))
        .count();
    if total == 0 {
        eprintln!("CAPTURE DONE");
        return Ok(());
    }
    std::fs::create_dir_all(out).map_err(|e| format!("capture: cannot create {}: {e}", out.display()))?;
    // Once before the first sequence, as the comparison runs prepare once; the hook stays on over the whole run.
    engine.prepare(0)?;
    engine.capture_on(true)?;
    let window = engine.max_window(0)?;
    let cap = engine.max_context() - PIECE as i64;
    let mut captured = 0usize;
    let mut bytes = 0u64;
    let mut stopped_at_limit = false;
    let mut result: Result<(), String> = Ok(());
    for sequence in &sequences {
        if done_sessions.contains(&sequence.session) {
            continue;
        }
        // The cut: max_context - 2048 tokens, then down to a multiple of 2048; nothing left, the sequence skips.
        let mut n = (sequence.ids.len() as i64).min(cap);
        n -= n % PIECE as i64;
        if n <= 0 {
            continue;
        }
        if let Some(limit) = limit {
            if captured >= limit {
                stopped_at_limit = true;
                break;
            }
        }
        result = capture_one(engine, out, sequence, n as usize, window, captured + 1, total, &mut bytes);
        if result.is_err() {
            break;
        }
        captured += 1;
    }
    engine.capture_on(false)?;
    result?;
    if stopped_at_limit {
        eprintln!("CAPTURE STOPPED AT LIMIT");
    } else {
        eprintln!("CAPTURE DONE");
    }
    Ok(())
}

/// One sequence of E5_REQUESTS: session, kind, ids and spans.
pub(crate) struct Sequence {
    pub(crate) session: String,
    pub(crate) kind: String,
    pub(crate) ids: Vec<i32>,
    pub(crate) spans: Vec<(i64, i64)>,
}

/// One sequence on the card and on disk: the memory as Conversation does it, the pieces of exactly PIECE tokens
/// through prefill with capture_rows after each, the end_prompt, the rename and the index line. `done` is this
/// sequence's place in the run (1-based), `total` the run's plan; `bytes` counts the .npy bytes written so far.
#[allow(clippy::too_many_arguments)]
fn capture_one(
    engine: &Engine,
    out: &Path,
    sequence: &Sequence,
    n: usize,
    window: i32,
    done: usize,
    total: usize,
    bytes: &mut u64,
) -> Result<(), String> {
    let start = Instant::now();
    // The memory as Conversation does it between sequences: the room first, then the slot cut to what this
    // sequence reads, then the experts take the room the caches gave back.
    engine.kv_back(0, n as i64 + window as i64)?;
    engine.kv_trim(0, n as i64 + window as i64)?;
    engine.kv_room_take(0)?;
    // The .npy to a .tmp file piece by piece, then the rename; a leftover .tmp is overwritten by the create.
    let tmp = out.join(format!("{}.npy.tmp", sequence.session));
    let mut file = File::create(&tmp).map_err(|e| format!("capture: cannot create {}: {e}", tmp.display()))?;
    let header = npy_header(n, PIECE);
    file.write_all(&header)
        .map_err(|e| format!("capture: cannot write the header of {}: {e}", tmp.display()))?;
    *bytes += header.len() as u64;
    // The rows of one piece: PIECE rows of PIECE floats, the biggest the hook can hand over.
    let mut rows = vec![0.0f32; PIECE * PIECE];
    let mut offset = 0usize;
    while offset < n {
        let take = PIECE.min(n - offset);
        let left = n - offset;
        let more = left > take;
        engine.prefill(
            0,
            &sequence.ids[offset..offset + take],
            offset as i64,
            (left - take) as i64,
            left as i32,
            more,
            None,
        )?;
        let got = engine.capture_rows(&mut rows)?;
        if got.pos != offset as i64 || got.n as usize != take || got.width as usize != PIECE {
            return Err(format!(
                "capture: session '{}' at position {}: the rows came at position {} with {} rows of width {}, \
                 expected {} rows of width {} at position {}",
                sequence.session, offset, got.pos, got.n, got.width, take, PIECE, offset
            ));
        }
        // The piece as float8_e4m3fn bytes, C order.
        let mut piece = vec![0u8; take * PIECE];
        for (index, row) in rows.iter().take(take * PIECE).enumerate() {
            piece[index] = fp8_e4m3(*row);
        }
        file.write_all(&piece)
            .map_err(|e| format!("capture: cannot write {}: {e}", tmp.display()))?;
        *bytes += piece.len() as u64;
        offset += take;
    }
    engine.end_prompt(0)?;
    file.flush()
        .map_err(|e| format!("capture: cannot flush {}: {e}", tmp.display()))?;
    drop(file);
    let final_path = out.join(format!("{}.npy", sequence.session));
    std::fs::rename(&tmp, &final_path)
        .map_err(|e| format!("capture: cannot rename {} to {}: {e}", tmp.display(), final_path.display()))?;
    append_index(out, sequence, n)?;
    let elapsed = start.elapsed().as_secs_f64();
    let tokens_per_second = if elapsed > 0.0 { n as f64 / elapsed } else { 0.0 };
    eprintln!(
        "capture: {done}/{total} session={} tokens={} tok/s={tokens_per_second:.1} bytes={}",
        sequence.session, n, *bytes
    );
    Ok(())
}

/// One float as float8_e4m3fn (OCP E4M3, the fn flavour: no infinities, NaN is 0x7f): round to nearest even on
/// the mantissa, clamp to ±448. NaN gives 0x7f; ±inf and anything past ±448 gives the sign with 0x7e (±448).
pub fn fp8_e4m3(x: f32) -> u8 {
    if x.is_nan() {
        return 0x7f;
    }
    let sign = if x.is_sign_negative() { 0x80u32 } else { 0x00u32 };
    let a = x.abs();
    if a >= 448.0 {
        return (sign | 0x7e) as u8;
    }
    let bits = a.to_bits();
    let e = ((bits >> 23) & 0xff) as i32 - 127; // the unbiased exponent
    let fm = bits & 0x7f_ffff; // the 23 mantissa bits
    if e < -6 {
        // Subnormal: m = round to nearest even of a * 2^9; m == 8 is the smallest normal, 0x08.
        let m = round_half_even_positive(a * 512.0);
        return ((if m == 8 { 0x08u32 } else { m }) | sign) as u8;
    }
    // Normal: keep the top 3 mantissa bits, round the rest to nearest even; a carry past m == 8 lifts the
    // exponent, and past 448 (e > 8) or past the fn range (e == 8, m > 6) clamps to 448.
    let keep = (fm >> 20) & 0x7;
    let rem = fm & 0x000f_ffff;
    let half: u32 = 1 << 19;
    // Nearest even: up when past the half, or at the half with an odd kept bit.
    let round_up = rem > half || (rem == half && !keep.is_multiple_of(2));
    let mut m = if round_up { keep + 1 } else { keep };
    let mut e = e;
    if m == 8 {
        m = 0;
        e += 1;
    }
    if e > 8 {
        return (sign | 0x7e) as u8;
    }
    if e == 8 && m > 6 {
        m = 6;
    }
    (sign | (((e as u32) + 7) << 3) | m) as u8
}

/// Round to nearest even of a non-negative f32 below 8 (exact here: a power-of-two scale keeps every value).
fn round_half_even_positive(x: f32) -> u32 {
    let f = x.floor();
    let diff = x - f;
    // Nearest even: up when past the half, or at the half with an odd floor.
    let round_up = diff > 0.5 || (diff == 0.5 && !(f as u32).is_multiple_of(2));
    if round_up {
        (f + 1.0) as u32
    } else {
        f as u32
    }
}

/// The .npy v1.0 header of a [tokens, width] C-order uint8 array, byte for byte what numpy writes: the magic,
/// version 1.0, the header length as u16 LE, the dict, the pad to a multiple of 64 and the newline.
fn npy_header(tokens: usize, width: usize) -> Vec<u8> {
    let dict = format!("{{'descr': '|u1', 'fortran_order': False, 'shape': ({tokens}, {width}), }}");
    let pad = (64 - ((10 + dict.len() + 1) % 64)) % 64;
    let hlen = dict.len() + 1 + pad;
    let mut header = Vec::with_capacity(10 + hlen);
    header.extend_from_slice(b"\x93NUMPY");
    header.push(1);
    header.push(0);
    header.extend_from_slice(&(hlen as u16).to_le_bytes());
    header.extend_from_slice(dict.as_bytes());
    header.extend(std::iter::repeat_n(b' ', pad));
    header.push(b'\n');
    header
}

/// One index.jsonl line: file, session, kind, the ids cut to n and the spans cut to it (empty ones dropped).
fn append_index(out: &Path, sequence: &Sequence, n: usize) -> Result<(), String> {
    let path = out.join("index.jsonl");
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .map_err(|e| format!("capture: cannot open {}: {e}", path.display()))?;
    let mut line = String::new();
    line.push_str("{\"file\": ");
    line.push_str(&json_string(&format!("{}.npy", sequence.session))?);
    line.push_str(", \"session\": ");
    line.push_str(&json_string(&sequence.session)?);
    line.push_str(", \"kind\": ");
    line.push_str(&json_string(&sequence.kind)?);
    line.push_str(", \"ids\": ");
    line.push_str(&json_array(&sequence.ids[..n]));
    line.push_str(", \"spans\": [");
    let cut: Vec<String> = sequence
        .spans
        .iter()
        .filter_map(|(start, end)| {
            let start = (*start).clamp(0, n as i64);
            let end = (*end).clamp(0, n as i64);
            (start < end).then(|| format!("[{start}, {end}]"))
        })
        .collect();
    line.push_str(&cut.join(", "));
    line.push_str("]}");
    writeln!(file, "{line}").map_err(|e| format!("capture: cannot write {}: {e}", path.display()))?;
    file.flush()
        .map_err(|e| format!("capture: cannot flush {}: {e}", path.display()))
}

/// The sessions the index already carries: resume skips them. A missing index is no session; a broken one is an
/// error naming its line.
fn index_sessions(out: &Path) -> Result<HashSet<String>, String> {
    let path = out.join("index.jsonl");
    let mut sessions = HashSet::new();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(sessions),
        Err(e) => return Err(format!("capture: cannot read {}: {e}", path.display())),
    };
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| format!("capture: {} line {}: {e}", path.display(), number + 1))?;
        let session = value
            .get("session")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("capture: {} line {}: no session", path.display(), number + 1))?;
        sessions.insert(session.to_string());
    }
    Ok(sessions)
}

/// The sequences of the jsonl file: one object per line with session, kind, ids (an array of token ids) and spans
/// (an array of [start, end] pairs; a missing spans carries none). A line that is not one is an error naming the
/// line. Shared with the agree mode, which reads the same shape.
pub(crate) fn read_sequences(path: &Path) -> Result<Vec<Sequence>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("capture: cannot read {}: {e}", path.display()))?;
    let mut sequences = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| format!("capture: {} line {}: {e}", path.display(), number + 1))?;
        let session = value
            .get("session")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("capture: {} line {}: no session", path.display(), number + 1))?
            .to_string();
        let kind = value
            .get("kind")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("capture: {} line {}: no kind", path.display(), number + 1))?
            .to_string();
        let ids = tokens_field(&value, "ids", path, number + 1)?;
        let spans = spans_field(&value, path, number + 1)?;
        sequences.push(Sequence { session, kind, ids, spans });
    }
    Ok(sequences)
}

/// One array of token ids of a sequence's line.
fn tokens_field(value: &serde_json::Value, key: &str, path: &Path, number: usize) -> Result<Vec<i32>, String> {
    let array = value
        .get(key)
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("capture: {} line {number}: no {key} array", path.display()))?;
    let mut tokens = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let id = item
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| {
                format!(
                    "capture: {} line {number}: {key}[{index}] is not a token id",
                    path.display()
                )
            })?;
        tokens.push(id);
    }
    Ok(tokens)
}

/// The spans of a sequence's line: [start, end] pairs of integers; a missing spans carries none.
fn spans_field(value: &serde_json::Value, path: &Path, number: usize) -> Result<Vec<(i64, i64)>, String> {
    let Some(array) = value.get("spans").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let mut spans = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let pair = item.as_array().ok_or_else(|| {
            format!(
                "capture: {} line {number}: spans[{index}] is not a pair",
                path.display()
            )
        })?;
        if pair.len() != 2 {
            return Err(format!(
                "capture: {} line {number}: spans[{index}] is not a pair",
                path.display()
            ));
        }
        let start = pair[0]
            .as_i64()
            .ok_or_else(|| format!("capture: {} line {number}: spans[{index}] start is not an integer", path.display()))?;
        let end = pair[1]
            .as_i64()
            .ok_or_else(|| format!("capture: {} line {number}: spans[{index}] end is not an integer", path.display()))?;
        spans.push((start, end));
    }
    Ok(spans)
}

fn env_capture(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("capture: {name} is not set"))
}

fn json_string(text: &str) -> Result<String, String> {
    serde_json::to_string(text).map_err(|e| format!("capture: cannot write a name as JSON: {e}"))
}

fn json_array(tokens: &[i32]) -> String {
    let parts: Vec<String> = tokens.iter().map(|token| token.to_string()).collect();
    format!("[{}]", parts.join(", "))
}