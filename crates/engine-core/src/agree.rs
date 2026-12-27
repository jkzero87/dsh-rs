//! Agree mode (E5_MODE=agree): measures how often a model's own pick equals the next token of a text that is
//! already written. The sequences come from E5_REQUESTS, the jsonl capture.rs reads (session, kind, ids, spans).
//!
//! For each sequence the region is the last span with at least 600 tokens: its first 1,000 tokens, or all of it
//! if shorter; a sequence with no such span is skipped and counted. The tokens before the region are read with
//! prefill and the region then goes through decode windows that carry the TEXT's own tokens (never the model's
//! picks): greedy (no sampling), no drafts, no logits, window size min(8, max_window), every row of every window
//! kept. Row i of a window at pos predicts ids[pos + i + 1] and counts equal when the pick equals it; a
//! prediction past the end of the region never counts. One JSON line per sequence (session, start, total,
//! equal) to E5_OUT and one stderr line per sequence; the last stderr line is AGREE DONE with the sequences,
//! the skipped ones, total, equal and the percent. The release profile panics on abort, so nothing here unwraps
//! or indexes unchecked on data that comes from files: every step returns its error text and `e5_main` puts it
//! on stderr and returns 1.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use crate::api::Engine;
use crate::capture::{read_sequences, Sequence};

/// The region's least tokens, the region's most tokens and the decode window's most rows.
const MIN_SPAN: i64 = 600;
const REGION: usize = 1000;
const WINDOW: i32 = 8;

/// The C entry point of E5_MODE=agree: E5_REQUESTS (the jsonl) and E5_OUT (the file), then `run_with` over them.
pub fn run(engine: &Engine) -> Result<(), String> {
    let requests = env_agree("E5_REQUESTS")?;
    let out = env_agree("E5_OUT")?;
    run_with(engine, Path::new(&requests), Path::new(&out))
}

/// The agree run over `requests` into `out`: every sequence of the file in its order, one JSON line per
/// sequence that runs, one stderr line per sequence, and AGREE DONE last on stderr.
pub fn run_with(engine: &Engine, requests: &Path, out: &Path) -> Result<(), String> {
    let sequences = read_sequences(requests)?;
    if sequences.is_empty() {
        return Err(format!("agree: {} carries no sequence", requests.display()));
    }
    // Once before the first sequence, as the comparison and the capture run prepare once.
    engine.prepare(0)?;
    let max_window = engine.max_window(0)?;
    let win = WINDOW.min(max_window.max(1)) as usize;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(out)
        .map_err(|e| format!("agree: cannot open {}: {e}", out.display()))?;
    let mut ran = 0usize;
    let mut skipped = 0usize;
    let mut total = 0usize;
    let mut equal = 0usize;
    for (index, sequence) in sequences.iter().enumerate() {
        let done = index + 1;
        let session = &sequence.session;
        let Some((start, region_len)) = region_of(sequence) else {
            skipped += 1;
            eprintln!("agree: {done}/{} session={session} skipped", sequences.len());
            continue;
        };
        let (t, e) = agree_one(engine, &sequence.ids, start, region_len, win, max_window)?;
        total += t;
        equal += e;
        ran += 1;
        let line = format!(
            "{{\"session\": {}, \"start\": {start}, \"total\": {t}, \"equal\": {e}}}",
            json_string(&sequence.session)?
        );
        writeln!(file, "{line}").map_err(|e| format!("agree: cannot write {}: {e}", out.display()))?;
        eprintln!("agree: {done}/{} session={session} start={start} total={t} equal={e}", sequences.len());
    }
    file.flush().map_err(|e| format!("agree: cannot flush {}: {e}", out.display()))?;
    let percent = if total > 0 { equal as f64 * 100.0 / total as f64 } else { 0.0 };
    eprintln!("AGREE DONE sequences={ran} skipped={skipped} total={total} equal={equal} percent={percent:.2}");
    Ok(())
}

/// The region of a sequence: the last span with at least MIN_SPAN tokens (clamped to the ids), as a pair of the
/// region's first position and its length (at most REGION). None when no span qualifies.
fn region_of(sequence: &Sequence) -> Option<(usize, usize)> {
    let len = sequence.ids.len();
    let mut best = None;
    for (raw_start, raw_end) in &sequence.spans {
        let start = (*raw_start).clamp(0, len as i64) as usize;
        let end = (*raw_end).clamp(start as i64, len as i64) as usize;
        if end.saturating_sub(start) >= MIN_SPAN as usize {
            best = Some((start, end));
        }
    }
    let (start, end) = best?;
    Some((start, REGION.min(end - start)))
}

/// One sequence on the card: the prefix before the region through prefill, the region through decode windows
/// that carry the text's tokens, every row kept; the counts of the predictions that land inside the region.
/// `win` is the window's most rows and `max_window` the engine's answer, for the kv_back room.
fn agree_one(
    engine: &Engine,
    ids: &[i32],
    start: usize,
    region_len: usize,
    win: usize,
    max_window: i32,
) -> Result<(usize, usize), String> {
    let slot = 0;
    let region_end = start + region_len;
    // The memory as Conversation does it between sequences: the room for everything the run consumes plus the
    // window, then the slot cut to it, then the experts take the room the caches gave back.
    engine.kv_back(slot, region_end as i64 + max_window as i64)?;
    engine.kv_trim(slot, region_end as i64 + max_window as i64)?;
    engine.kv_room_take(slot)?;
    // The prefix, then the prompt ends: the region's windows follow.
    let prefix_total = i32::try_from(start).map_err(|_| "agree: the prefix is longer than i32::MAX".to_string())?;
    engine.prefill(slot, &ids[..start], 0, 0, prefix_total, false, None)?;
    engine.end_prompt(slot)?;
    let mut picks = vec![0i32; win];
    let mut total = 0usize;
    let mut equal = 0usize;
    let mut pos = start;
    let mut windows = 0usize;
    while pos < region_end {
        let t = win.min(region_end - pos);
        engine.kv_back(slot, pos as i64 + t as i64)?;
        // Basalt's TierStep runs the model's upkeep before every window but the first.
        if windows > 0 {
            engine.round_begin(slot, 1)?;
        }
        engine.decode(slot, &ids[pos..pos + t], pos as i64, &mut picks[..t], None, false, None)?;
        engine.decode_kept(slot, t as i32)?;
        // Row i of the window predicts ids[pos + i + 1]; a prediction past the region's end never counts.
        for (index, &pick) in picks[..t].iter().enumerate() {
            let predicted = pos + index + 1;
            if predicted < region_end {
                total += 1;
                if pick == ids[predicted] {
                    equal += 1;
                }
            }
        }
        windows += 1;
        pos += t;
    }
    // The slot leaves the card, as Conversation::close does.
    engine.kv_trim(slot, 0)?;
    Ok((total, equal))
}

fn env_agree(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("agree: {name} is not set"))
}

fn json_string(text: &str) -> Result<String, String> {
    serde_json::to_string(text).map_err(|e| format!("agree: cannot write a name as JSON: {e}"))
}