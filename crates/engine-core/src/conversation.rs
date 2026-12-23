//! Piece E5d: one conversation kept on one slot across runs. The positional KV below a position stays valid, so a
//! run whose input continues the conversation reads only what it must; the recurrent state cannot be rewound, so
//! the run takes snapshots of it (`state_save`) at the stops it names and restores one (`state_restore`) when it
//! resumes. `live` is exactly the tokens the engine has consumed and every snapshot sits at a position at or
//! below `live.len()`; when any engine call fails, both empty out: a half-read conversation is never reused.

use std::time::Instant;

use crate::api::{top_k, Engine};

/// One checkpoint of the recurrent state: the position it holds the state at and the bytes `state_save` gave for
/// it. `pos` is the number of tokens the engine had consumed when the save ran, so a restore puts the state back
/// ready to read position `pos` on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The position the state was saved at.
    pub pos: i64,
    /// The bytes the state holds.
    pub bytes: Vec<u8>,
}

/// What one run produced: the fields of `Generated` plus the position the run resumed at.
#[derive(Debug)]
pub struct Run {
    /// The tokens the run generated.
    pub tokens: Vec<i32>,
    /// The top 20 ids of the first pick.
    pub top20: Vec<i32>,
    /// The prompt phase's time in ms.
    pub prompt_ms: f64,
    /// The decode phase's time in ms.
    pub decode_ms: f64,
    /// Where the run resumed: the position it read from.
    pub resumed_at: usize,
}

/// The most snapshots one conversation keeps.
const MAX_SNAPSHOTS: usize = 3;

/// Where a run over `input` resumes on a conversation: `live.len()` when the input starts with all of `live` and
/// `live.len()` is at most `input.len() - 1`; else the largest snapshot position that is at or below the common
/// prefix of `live` and `input` and at or below `input.len() - 1`; else 0.
pub fn resume_at(live: &[i32], snapshots: &[Snapshot], input: &[i32]) -> usize {
    let n = input.len();
    if n == 0 {
        return 0;
    }
    let last = n - 1;
    if live.len() <= last && input.starts_with(live) {
        return live.len();
    }
    let common = live
        .iter()
        .zip(input.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let limit = common.min(last);
    let mut best = 0usize;
    for snapshot in snapshots {
        let pos = snapshot.pos;
        if pos >= 0 && (pos as usize) <= limit && (pos as usize) > best {
            best = pos as usize;
        }
    }
    best
}

/// One conversation on one slot: the tokens the engine has consumed (`live`) and the snapshots of the recurrent
/// state taken along the way.
#[derive(Debug)]
pub struct Conversation {
    slot: i32,
    live: Vec<i32>,
    snapshots: Vec<Snapshot>,
}

impl Conversation {
    /// A new conversation on `slot`: nothing consumed, no snapshot.
    pub fn new(slot: i32) -> Self {
        Self {
            slot,
            live: Vec::new(),
            snapshots: Vec::new(),
        }
    }

    /// The tokens the engine has consumed on this conversation.
    pub fn live(&self) -> &[i32] {
        &self.live
    }

    /// The snapshots the conversation keeps, oldest position first.
    pub fn snapshots(&self) -> &[Snapshot] {
        &self.snapshots
    }

    /// Runs `input` on the conversation, reading only what the resume point leaves, taking a snapshot at every
    /// stop between the resume point and the end of the read, generating `max_new` tokens and leaving the
    /// conversation at the tokens the engine consumed. On any engine error the conversation empties out (live and
    /// snapshots) before the error comes back: a half-read conversation is never reused.
    pub fn run(
        &mut self,
        engine: &Engine,
        input: &[i32],
        stops: &[i64],
        max_new: usize,
    ) -> Result<Run, String> {
        match self.run_inner(engine, input, stops, max_new) {
            Ok(run) => Ok(run),
            Err(text) => {
                self.live.clear();
                self.snapshots.clear();
                Err(text)
            }
        }
    }

    fn run_inner(
        &mut self,
        engine: &Engine,
        input: &[i32],
        stops: &[i64],
        max_new: usize,
    ) -> Result<Run, String> {
        if input.is_empty() {
            return Err("conversation: empty input".to_string());
        }
        if input.len() > i32::MAX as usize {
            return Err("conversation: more tokens than i32::MAX".to_string());
        }
        if max_new > i32::MAX as usize {
            return Err("conversation: more new tokens than i32::MAX".to_string());
        }

        let start = Instant::now();
        let n = input.len();
        let slot = self.slot;

        // 1. The resume point: the room first, then the recurrent state when the point is below live and a snapshot
        // holds it.
        let resume = resume_at(&self.live, &self.snapshots, input);
        let w = engine.max_window(slot)?;
        engine.kv_back(slot, n as i64 + w as i64)?;
        // At live.len() the engine already holds the state, so only a point below it restores (before the cut).
        if resume < self.live.len() {
            if let Some(snapshot) = self
                .snapshots
                .iter()
                .find(|s| s.pos >= 0 && s.pos as usize == resume)
            {
                engine.state_restore(slot, snapshot.pos, &snapshot.bytes)?;
            }
        }
        engine.trim_kv(slot, n as i64 + 4096)?;
        engine.kv_trim(slot, n as i64 + w as i64)?;
        engine.kv_room_take(slot)?;

        // 2. Snapshots past the resume point leave; live cuts to it.
        self.snapshots.retain(|s| s.pos >= 0 && (s.pos as usize) <= resume);
        self.live.truncate(resume);

        // 3. The read: from the resume point to n - 1, in parts that end at each stop between them (sorted, no
        // repeats) and at n - 1. Each part reads [at, end) at pos at: total is what the whole prompt still has
        // to read this part included (n - 1 - at), rows_after 0, and more when the part ends before n - 1. After
        // a part that ends at a stop, the snapshot goes there.
        let end_all = n - 1;
        let mut stops_ordered: Vec<usize> = Vec::new();
        {
            let mut sorted: Vec<i64> = stops.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            for stop in sorted {
                if let Ok(pos) = usize::try_from(stop) {
                    if pos > resume && pos <= end_all && !stops_ordered.contains(&pos) {
                        stops_ordered.push(pos);
                    }
                }
            }
        }
        let mut at = resume;
        for &end in &stops_ordered {
            engine.prefill(
                slot,
                &input[at..end],
                at as i64,
                0,
                (end_all - at) as i32,
                end < end_all,
            )?;
            at = end;
            self.take_snapshot(engine, end as i64)?;
        }
        if at < end_all {
            engine.prefill(slot, &input[at..end_all], at as i64, 0, (end_all - at) as i32, false)?;
        }

        // 4. end_prompt, then the decode loop as today.
        engine.end_prompt(slot)?;
        let prompt_ms = start.elapsed().as_secs_f64() * 1000.0;

        let start = Instant::now();
        let want_logits = max_new > 0 && engine.n_vocab() > 0;
        let mut row_tokens = [0i32; 1];
        let mut logits = vec![0f32; engine.n_vocab().max(0) as usize];
        let mut tokens: Vec<i32> = Vec::with_capacity(max_new);
        let mut top20: Vec<i32> = Vec::new();
        let mut last = input[n - 1]; // the first window decodes the last input token
        let mut pos = n as i64 - 1;
        while tokens.len() < max_new {
            engine.kv_back(slot, pos + 1)?;
            engine.decode(
                slot,
                &[last],
                pos,
                &mut row_tokens,
                if tokens.is_empty() && want_logits {
                    Some(&mut logits[..])
                } else {
                    None
                },
            )?;
            engine.decode_kept(slot, 1)?;
            last = row_tokens[0];
            pos += 1;
            if tokens.is_empty() && want_logits {
                top20 = top_k(&logits, 20);
            }
            tokens.push(last);
        }

        // 5. live is what the engine consumed: every input token but the prefill's stop, plus every generated
        // token but the last one, which was never fed; with nothing generated, the last input token never went
        // through a window either.
        let mut live = input.to_vec();
        live.extend_from_slice(&tokens[..tokens.len().saturating_sub(1)]);
        if tokens.is_empty() {
            live.pop();
        }
        self.live = live;
        let decode_ms = start.elapsed().as_secs_f64() * 1000.0;
        Ok(Run {
            tokens,
            top20,
            prompt_ms,
            decode_ms,
            resumed_at: resume,
        })
    }

    /// Takes a snapshot of the recurrent state at `live.len()` and returns the position it took.
    pub fn snapshot_here(&mut self, engine: &Engine) -> Result<i64, String> {
        let pos = self.live.len() as i64;
        match self.take_snapshot(engine, pos) {
            Ok(()) => Ok(pos),
            Err(text) => {
                self.live.clear();
                self.snapshots.clear();
                Err(text)
            }
        }
    }

    /// The conversation leaves the card: kv_trim(0), and live and snapshots empty.
    pub fn close(&mut self, engine: &Engine) -> Result<(), String> {
        let result = engine.kv_trim(self.slot, 0);
        self.live.clear();
        self.snapshots.clear();
        result
    }

    fn take_snapshot(&mut self, engine: &Engine, pos: i64) -> Result<(), String> {
        let bytes = engine.state_bytes(self.slot)?;
        if bytes < 0 {
            return Err("state_bytes: a negative size".to_string());
        }
        let mut buf = vec![0u8; bytes as usize];
        let written = engine.state_save(self.slot, pos, &mut buf)?;
        // The save writes only part of the buffer: cut it to what came back, when that is a sane size.
        if written < 0 || written as usize > buf.len() {
            return Err(format!(
                "state_save: wrote {} bytes into a buffer of {}",
                written,
                buf.len()
            ));
        }
        buf.truncate(written as usize);
        let snapshot = Snapshot { pos, bytes: buf };
        match self
            .snapshots
            .binary_search_by_key(&snapshot.pos, |s| s.pos)
        {
            // The same position again: replace it in place, nothing leaves.
            Ok(at) => self.snapshots[at] = snapshot,
            // A new position at the limit of 3: the oldest of the others leaves, the first one always stays.
            Err(at) => {
                let mut at = at;
                if self.snapshots.len() >= MAX_SNAPSHOTS {
                    self.snapshots.remove(1);
                    at = self
                        .snapshots
                        .binary_search_by_key(&snapshot.pos, |s| s.pos)
                        .unwrap_or_else(|at| at);
                }
                self.snapshots.insert(at, snapshot);
            }
        }
        Ok(())
    }
}