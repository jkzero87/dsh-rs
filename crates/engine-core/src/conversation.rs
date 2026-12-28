//! Piece E5d: one conversation kept on one slot across runs. The positional KV below a position stays valid, so a
//! run whose input continues the conversation reads only what it must; the recurrent state cannot be rewound, so
//! the run takes snapshots of it (`state_save`) at the stops it names and restores one (`state_restore`) when it
//! resumes. `live` is exactly the tokens the engine has consumed and every snapshot sits at a position at or
//! below `live.len()`; when any engine call fails, both empty out: a half-read conversation is never reused.

use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Instant;

use crate::api::{top_k, Engine, ImageRows};
use crate::lookup::Lookup;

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

/// Why a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// A generated token was in `eos`.
    Stop,
    /// The run reached `max_new`.
    Length,
    /// The cancel flag was set while the run read or wrote.
    Cancel,
    /// The grammar met a dead end: the picks before the dead row were sent and the conversation was emptied,
    /// because its state no longer matches live.
    Error,
}

/// What one run tells its caller along the way: where the read resumed, when the read is over, and every window
/// the decode made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The position the run resumes at, before the read starts.
    Resumed(usize),
    /// The prompt is read: after `end_prompt` and before the first decode. A read that was cancelled sends no
    /// `ReadDone`.
    ReadDone,
    /// One window's sent tokens in order, after its `decode_kept`.
    Tokens(Vec<i32>),
}

/// How a run samples: the sampler's shape and the seed it draws with. `None` on `RunOptions::sampling`, or a
/// temperature of 0 or less, leaves the calls the greedy ones they always were.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampling {
    /// <= 0 means greedy (the run then makes the greedy calls whatever the other fields say).
    pub temperature: f32,
    /// 1.0 disables the filter.
    pub top_p: f32,
    /// 0 disables; keeps tokens with p >= min_p * p_max.
    pub min_p: f32,
    /// The sampled list's length; 0 (off) keeps every token.
    pub top_k: i32,
    /// The seed the run draws with; `None` takes one from the clock in nanoseconds once per run, and the drafts
    /// are then drawn with rejection sampling (a given seed fixes the reply at any window, so its drafts are not).
    pub seed: Option<u64>,
}

/// What one run does over its input: where the read stops, how many tokens it makes, which generated tokens end
/// it, the cancel flag another thread may set, and whether the first pick asks for its logits.
pub struct RunOptions<'a> {
    /// Positions the read ends a part at (a snapshot goes there); sorted and deduped inside.
    pub stops: &'a [i64],
    /// The images the run feeds, sorted by `at`: the `n_rows` positions from each `at` hold the image's mark.
    pub images: &'a [ImageBlock<'a>],
    /// The most tokens the run makes.
    pub max_new: usize,
    /// A generated token in this list ends the run with `Finish::Stop`.
    pub eos: &'a [i32],
    /// The flag the run checks while it reads and writes; `None` never cancels.
    pub cancel: Option<&'a AtomicI32>,
    /// Whether the first window asks for the logits and the run sorts them into `Run::top20`. When false, no
    /// logits buffer is allocated and `top20` stays empty.
    pub top20: bool,
    /// Whether the decode loop drafts. When false the loop makes no draft and no own_window call, whatever
    /// `max_window` is; everything else, kv_back sizes included, stays the same.
    pub drafts: bool,
    /// The caller has a guard on: the grammar prunes the drafts before the window is built, scans the picks the
    /// window would send and redraws a miss under the grammar's mask. When false the loop makes no grammar call.
    pub grammar: bool,
    /// How the run samples. `None`, or a temperature of 0 or less, makes every window the greedy call it
    /// always was; otherwise every window carries the run's seed and a counter over the tokens made before it.
    pub sampling: Option<Sampling>,
    /// The shortest match the text-copy drafter may copy: a window verifies the copied tokens instead of the
    /// drafter's when the match is at least this long. 0 means off.
    pub copy_min: usize,
    /// Whether every decode window is noted in `Run::window_log`: the chances of the drafts it offered, what
    /// `own_window` answered, what it offered and accepted, and its milliseconds. Off by default, and then the
    /// calls and their order are exactly the ones the loop always made. On, a window with drafts still calls
    /// `own_window` and keeps its answer, but verifies all the drafts that fit in room.
    pub log_windows: bool,
}

/// What one decode window was worth, for the window rule study: the chances of the drafts it offered, what
/// `own_window` answered (after the clamp to room, 0 when the window made no such call), the rows it offered
/// and the ones it accepted, whether the grammar pruned or redrew it, whether it ended at an end token or at
/// max_new, and its milliseconds from just before `kv_back` to just after `decode_kept`.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowNote {
    /// The chances of the drafts the window offered, in the order it offered them.
    pub chances: Vec<f32>,
    /// What `own_window` answered, after the clamp to room; 0 when the window made no own_window call.
    pub own: usize,
    /// The rows the window offered past the carried token.
    pub offered: usize,
    /// The drafts the window accepted, at most the ones it offered.
    pub accepted: usize,
    /// True when grammar_refine removed any draft or the grammar redrew a pick in this window.
    pub pruned: bool,
    /// True when the window stopped at an end token or at max_new.
    pub ended: bool,
    /// The milliseconds from just before the window's `kv_back` to just after its `decode_kept`.
    pub ms: f64,
}

/// Whether the cancel flag is set (`None` never cancels).
fn cancelled(cancel: Option<&AtomicI32>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Acquire) != 0)
}

/// The clock in nanoseconds: the seed a run takes when its request gives none.
fn now_nanos() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// What one run produced: the fields of `Generated` plus the position the run resumed at and why it ended.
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
    /// Why the run ended.
    pub finish: Finish,
    /// The drafts the windows offered (the rows after the first, across the windows).
    pub drafts_offered: usize,
    /// The drafts the windows accepted, at most the ones each window sent.
    pub drafts_accepted: usize,
    /// The decode windows the run made.
    pub windows: usize,
    /// The picks the grammar redrawn (drawn or fallback) replaced, across the windows.
    pub grammar_redraws: usize,
    /// The windows that verified copied tokens instead of the drafter's.
    pub copy_windows: usize,
    /// The rows those copied windows offered.
    pub copy_offered: usize,
    /// The rows those copied windows accepted.
    pub copy_accepted: usize,
    /// One note per decode window when `RunOptions::log_windows` is on, empty when it is off.
    pub window_log: Vec<WindowNote>,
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

/// The mark of one image: the FNV-1a 64 hash of the image file's bytes folded to a negative i32. The same bytes
/// give the same mark, and the mark is never 0 or positive, so it never passes for a token id.
pub fn image_mark(bytes: &[u8]) -> i32 {
    let mut hash: u64 = 0xcbf29ce484222325; // the FNV-1a 64 offset basis
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3); // the FNV-1a 64 prime
    }
    let folded = (hash ^ (hash >> 32)) as i32;
    if folded < 0 {
        folded
    } else if folded > 0 {
        -folded
    } else {
        i32::MIN
    }
}

/// One image a run feeds: where it starts in the input and the rows its encoding produced.
#[derive(Debug, Clone)]
pub struct ImageBlock<'a> {
    /// The position the image starts at: the `n_rows` positions from here hold the image's mark.
    pub at: usize,
    /// The rows the image's encoding produced.
    pub rows: &'a ImageRows,
}

/// The checks over the images of one run, before any engine call: every image has rows and sits inside the input
/// with the last input token left as text; the images do not overlap and are sorted by `at`; every position an
/// image holds is negative (its mark), and no negative id sits outside every image; and no stop falls strictly
/// inside an image.
pub fn check_images(input: &[i32], images: &[ImageBlock<'_>], stops: &[i64]) -> Result<(), String> {
    let last = input.len().saturating_sub(1);
    let mut previous_end = 0usize;
    for (index, block) in images.iter().enumerate() {
        let rows = block.rows.n_rows;
        if rows <= 0 {
            return Err(format!("check_images: image {index} has no rows"));
        }
        let end = block.at + rows as usize;
        if end > last {
            return Err(format!(
                "check_images: image {index} ends at {end}, past the last input token at {last}"
            ));
        }
        if block.at < previous_end {
            return Err(format!(
                "check_images: image {index} starts at {}, before the previous image ends at {previous_end}",
                block.at
            ));
        }
        for (offset, &id) in input[block.at..end].iter().enumerate() {
            if id >= 0 {
                return Err(format!(
                    "check_images: image {index} holds the id {id} at position {}",
                    block.at + offset
                ));
            }
        }
        previous_end = end;
    }
    for (position, &id) in input.iter().enumerate() {
        if id < 0
            && !images
                .iter()
                .any(|block| block.at <= position && position < block.at + block.rows.n_rows as usize)
        {
            return Err(format!(
                "check_images: the negative id {id} at position {position} is outside every image"
            ));
        }
    }
    for &stop in stops {
        if let Ok(position) = usize::try_from(stop) {
            for block in images {
                let end = block.at + block.rows.n_rows as usize;
                if block.at < position && position < end {
                    return Err(format!(
                        "check_images: the stop {stop} falls strictly inside the image at {}",
                        block.at
                    ));
                }
            }
        }
    }
    Ok(())
}

/// One conversation on one slot: the tokens the engine has consumed (`live`), the snapshots of the recurrent
/// state taken along the way, and the text-copy drafter (`lookup`) that lives across the runs.
#[derive(Debug)]
pub struct Conversation {
    slot: i32,
    live: Vec<i32>,
    snapshots: Vec<Snapshot>,
    lookup: Lookup,
}

impl Conversation {
    /// A new conversation on `slot`: nothing consumed, no snapshot, an empty copy index.
    pub fn new(slot: i32) -> Self {
        Self {
            slot,
            live: Vec::new(),
            snapshots: Vec::new(),
            lookup: Lookup::new(),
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
    /// conversation at the tokens the engine consumed. `on_event` sees the resume point before the read,
    /// `Event::ReadDone` after `end_prompt` and before the first decode, and one `Event::Tokens` per window
    /// after its `decode_kept`; a read that was cancelled sends no `ReadDone`. A generated token in `eos` ends the run with
    /// `Finish::Stop`; the cancel flag ending the run early gives `Finish::Cancel` (a read cancel restores the
    /// newest kept snapshot, a write cancel keeps the tokens so far). On any engine error the conversation
    /// empties out (live and snapshots) before the error comes back: a half-read conversation is never reused.
    pub fn run(
        &mut self,
        engine: &Engine,
        input: &[i32],
        options: RunOptions<'_>,
        on_event: &mut dyn FnMut(Event),
    ) -> Result<Run, String> {
        match self.run_inner(engine, input, options, on_event) {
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
        options: RunOptions<'_>,
        on_event: &mut dyn FnMut(Event),
    ) -> Result<Run, String> {
        let RunOptions {
            stops,
            images,
            max_new,
            eos,
            cancel,
            top20: want_top20,
            drafts: want_drafts,
            grammar,
            sampling,
            copy_min,
            log_windows,
        } = options;
        check_images(input, images, stops)?;
        if input.is_empty() {
            return Err("conversation: empty input".to_string());
        }
        if input.len() > i32::MAX as usize {
            return Err("conversation: more tokens than i32::MAX".to_string());
        }
        if max_new > i32::MAX as usize {
            return Err("conversation: more new tokens than i32::MAX".to_string());
        }

        // Cancel already set: return Cancel at once, with no engine call and nothing changed.
        if cancelled(cancel) {
            return Ok(Run {
                tokens: Vec::new(),
                top20: Vec::new(),
                prompt_ms: 0.0,
                decode_ms: 0.0,
                resumed_at: 0,
                finish: Finish::Cancel,
                drafts_offered: 0,
                drafts_accepted: 0,
                windows: 0,
                grammar_redraws: 0,
                copy_windows: 0,
                copy_offered: 0,
                copy_accepted: 0,
                window_log: Vec::new(),
            });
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
        // repeats) and at n - 1. Every part goes through read_parts, which reads [from, to) as a sequence: text
        // up to the next image goes to prefill, the image goes to prefill_image whole, then text again. For text
        // parts total is what the whole prompt still has to read this part included (n - 1 - at), rows_after 0,
        // and more when the part ends before n - 1. After a part that ends at a stop, the snapshot goes there.
        // The cancel flag goes to every prefill and is checked after every part and before every snapshot: when
        // it is set the read is unknown, so the run restores the newest kept snapshot instead.
        on_event(Event::Resumed(resume));
        let end_all = n - 1;
        let mut stops_ordered: Vec<usize> = Vec::new();
        {
            let mut sorted: Vec<i64> = stops.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            for stop_pos in sorted {
                if let Ok(pos) = usize::try_from(stop_pos) {
                    if pos > resume && pos <= end_all && !stops_ordered.contains(&pos) {
                        stops_ordered.push(pos);
                    }
                }
            }
        }
        let mut at = resume;
        for &end in &stops_ordered {
            if !self.read_parts(engine, input, images, end_all, at, end, cancel)? {
                return self.cancelled_read(engine, input, resume, start);
            }
            at = end;
            if cancelled(cancel) {
                return self.cancelled_read(engine, input, resume, start);
            }
            self.take_snapshot(engine, end as i64)?;
        }
        if at < end_all {
            if !self.read_parts(engine, input, images, end_all, at, end_all, cancel)? {
                return self.cancelled_read(engine, input, resume, start);
            }
            if cancelled(cancel) {
                return self.cancelled_read(engine, input, resume, start);
            }
        }

        // 4. end_prompt, then the decode loop: the cancel flag is checked before every window, a generated token
        // in eos ends the run with Stop, and on_event sees one Event::Tokens per window after its decode_kept.
        // ReadDone comes after end_prompt and before the first window; the cancelled read above never comes here.
        // Every window sits behind kv_back of pos + T, and every window but the run's first also behind
        // round_begin(1), the model's upkeep Basalt's TierStep runs before its windows.
        // With drafts the window holds the carried token plus the drafter's proposals, one window verifies them
        // and keeps the accepted prefix; with w = 1 or drafts false no draft or own_window call is made at all.
        engine.end_prompt(slot)?;
        on_event(Event::ReadDone);
        let prompt_ms = start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        // The text-copy drafter: when it is on, the index aligns with the input now - inside the decode time, so
        // its cost counts - and every window appends the tokens it sends.
        let copy = copy_min > 0 && want_drafts && w > 1;
        if copy {
            self.lookup.sync(input);
        }
        // Sampling: with None or a temperature of 0 or less every window is the greedy call it always was.
        // Otherwise every window carries the run's seed - the given one, or one taken from the clock in
        // nanoseconds once per run - and a counter over the tokens made before it (row i of a window draws
        // number counter + i); the drafts are drawn with rejection sampling only when no seed was given, so a
        // given seed fixes the reply at any window.
        let sampled = sampling.filter(|s| s.temperature > 0.0);
        let (run_seed, draw_drafts) = match sampling {
            Some(s) if s.temperature > 0.0 => (s.seed.unwrap_or_else(now_nanos), i32::from(s.seed.is_none())),
            _ => (0, 0),
        };
        let want_logits = want_top20 && max_new > 0 && engine.n_vocab() > 0;
        // No logits buffer is allocated when the run does not ask for the top 20.
        let mut logits: Vec<f32> = if want_logits {
            vec![0f32; engine.n_vocab() as usize]
        } else {
            Vec::new()
        };
        let win = w.max(1) as usize;
        let mut window: Vec<i32> = vec![0; win];
        let mut picks: Vec<i32> = vec![0; win];
        let mut draft_ids: Vec<i32> = vec![0; win];
        let mut draft_chance: Vec<f32> = vec![0.0; win];
        let mut drafts: Vec<i32> = Vec::new();
        let mut chances: Vec<f32> = Vec::new();
        let mut tokens: Vec<i32> = Vec::with_capacity(max_new);
        let mut top20: Vec<i32> = Vec::new();
        let mut last = input[n - 1]; // the first window decodes the last input token
        let mut pos = n as i64 - 1;
        let mut made = 0usize;
        let mut windows = 0usize;
        let mut drafts_offered = 0usize;
        let mut drafts_accepted = 0usize;
        let mut grammar_redraws = 0usize;
        let mut copy_windows = 0usize;
        let mut copy_offered = 0usize;
        let mut copy_accepted = 0usize;
        let mut copy_proposal: Vec<i32> = Vec::new();
        let mut finish = Finish::Length;
        // The window notes, one per decode window, only when the run logs windows.
        let mut window_log: Vec<WindowNote> = Vec::new();
        while made < max_new {
            if cancelled(cancel) {
                finish = Finish::Cancel;
                break;
            }
            // The copy window: when the index quotes the history at least copy_min deep, this window verifies
            // the copied tokens instead of the drafter's. The decision is the match length alone - never the
            // drafter's tokens or chances, so sampling is not biased - and the proposal is cut at the first
            // image mark, which no window can verify.
            let mut copied = false;
            if copy {
                let room = (w as usize)
                    .min(max_new - made)
                    .min((engine.max_context() - pos).max(0) as usize);
                copy_proposal.clear();
                let m = self.lookup.propose(room.saturating_sub(1), &mut copy_proposal);
                let n_vocab = engine.n_vocab();
                let mut cut = copy_proposal.len();
                for (i, &id) in copy_proposal.iter().enumerate() {
                    if id < 0 || id >= n_vocab {
                        cut = i;
                        break;
                    }
                }
                copy_proposal.truncate(cut);
                if m >= copy_min && !copy_proposal.is_empty() {
                    copied = true;
                }
            }
            // The window's rows: the carried token alone, or it plus the proposals - the copied tokens when
            // this window is a copy window, the drafter's own when it sets the length over them.
            let mut t = 1usize;
            let mut note_own = 0usize;
            let mut note_pruned = false;
            if copied {
                // No own_window call: the copied tokens are not the drafter's own proposal.
                t = copy_proposal.len() + 1;
                // The grammar prunes the copied proposal the same way it prunes the drafter's.
                if grammar && t > 1 {
                    let before = t - 1;
                    let kept = engine.grammar_refine(&mut copy_proposal[..t - 1])?;
                    t = kept as usize + 1;
                    note_pruned |= (kept as usize) < before;
                }
                window[0] = last;
                window[1..t].copy_from_slice(&copy_proposal[..t - 1]);
            } else {
                if !drafts.is_empty() {
                    let room = (drafts.len() + 1)
                        .min(w as usize)
                        .min(max_new - made)
                        .min((engine.max_context() - pos).max(0) as usize)
                        .max(1);
                    let own = engine.own_window(slot, &chances, drafts.len() as i32)? as usize;
                    let own = own.clamp(1, room);
                    note_own = own;
                    // The log keeps the answer but verifies all the drafts that fit in room; the rule keeps
                    // the answer's clamp.
                    t = if log_windows { room } else { own };
                }
                // The grammar prunes the drafter's proposals before the window is built: T shortens to the
                // kept drafts plus the carried token; the drafts stay the drafter's own.
                if grammar && t > 1 {
                    let before = t - 1;
                    let kept = engine.grammar_refine(&mut drafts[..t - 1])?;
                    t = kept as usize + 1;
                    note_pruned |= (kept as usize) < before;
                }
                // The window: the carried token plus the first T - 1 drafts, verified in one window.
                window[0] = last;
                window[1..t].copy_from_slice(&drafts[..t - 1]);
            }
            // The window's time runs from just before its kv_back to just after its decode_kept, and only
            // when the run logs windows.
            let note_at = log_windows.then(Instant::now);
            engine.kv_back(slot, pos + t as i64)?;
            // Basalt's TierStep runs the model's upkeep before every window but the request's first: the experts
            // take the VRAM and the expert cache its room back, with one slot running.
            if windows > 0 {
                engine.round_begin(slot, 1)?;
            }
            let window_sampling = sampled.map(|s| crate::api::E5Sampling {
                seed: run_seed,
                counter: tokens.len() as u64,
                temperature: s.temperature,
                top_p: s.top_p,
                min_p: s.min_p,
                top_k: s.top_k,
                draw_drafts,
                reserved: 0,
            });
            engine.decode(
                slot,
                &window[..t],
                pos,
                &mut picks[..t],
                if tokens.is_empty() && want_logits {
                    Some(&mut logits[..])
                } else {
                    None
                },
                // own_drafts tells the engine those rows are the drafter's own proposal; a copied window's
                // rows are the text's, so they go as false.
                !copied && t > 1,
                window_sampling.as_ref(),
            )?;
            // The accepted prefix: while the next draft equals the pick before it, it is accepted.
            let mut a = 0usize;
            while a + 1 < t && window[a + 1] == picks[a] {
                a += 1;
            }
            // The grammar scan over the rows the window would send, cut after an end token or at max_new: a miss
            // is redrawn under the grammar's mask with an empty bias. Drawn or fallback, the new token replaces
            // the pick and the window ends there; a dead end sends the picks before the miss, ends the run with
            // Error and empties the conversation below.
            if grammar {
                let mut rows = 0usize;
                while rows <= a && made + rows < max_new {
                    rows += 1;
                    if eos.contains(&picks[rows - 1]) {
                        break;
                    }
                }
                let miss = engine.grammar_scan(&picks[..rows], rows as i32, 0, true)?;
                if miss >= 0 {
                    let miss = miss as usize;
                    let (token, verdict) = engine.grammar_redraw(slot, miss as i32)?;
                    grammar_redraws += 1;
                    note_pruned = true;
                    match verdict {
                        0 | 1 => {
                            picks[miss] = token;
                            a = miss;
                        }
                        _ => {
                            let sent = picks[..miss].to_vec();
                            engine.decode_kept(slot, miss.max(1) as i32)?;
                            if let Some(at) = note_at {
                                window_log.push(WindowNote {
                                    chances: if copied {
                                        Vec::new()
                                    } else {
                                        chances.iter().take(t - 1).copied().collect()
                                    },
                                    own: note_own,
                                    offered: t - 1,
                                    accepted: miss.saturating_sub(1).min(t - 1),
                                    pruned: note_pruned,
                                    ended: false,
                                    ms: at.elapsed().as_secs_f64() * 1000.0,
                                });
                            }
                            tokens.extend_from_slice(&sent);
                            if copy {
                                self.lookup.append(&sent);
                            }
                            on_event(Event::Tokens(sent));
                            drafts_offered += t - 1;
                            drafts_accepted += miss.saturating_sub(1).min(t - 1);
                            if copied {
                                copy_windows += 1;
                                copy_offered += t - 1;
                                copy_accepted += miss.saturating_sub(1).min(t - 1);
                            }
                            windows += 1;
                            finish = Finish::Error;
                            break;
                        }
                    }
                }
            }
            // How many the window sends: picks[0..=a] in order, stopping after an end token or at max_new.
            let mut keep = 0usize;
            let mut ends = false;
            while keep <= a && made + keep < max_new {
                keep += 1;
                if eos.contains(&picks[keep - 1]) {
                    ends = true;
                    break;
                }
            }
            engine.decode_kept(slot, keep as i32)?;
            if let Some(at) = note_at {
                window_log.push(WindowNote {
                    chances: if copied {
                        Vec::new()
                    } else {
                        chances.iter().take(t - 1).copied().collect()
                    },
                    own: note_own,
                    offered: t - 1,
                    accepted: a.min(keep - 1),
                    pruned: note_pruned,
                    ended: ends || made + keep >= max_new,
                    ms: at.elapsed().as_secs_f64() * 1000.0,
                });
            }
            if tokens.is_empty() && want_logits {
                top20 = top_k(&logits, 20);
            }
            let sent = picks[..keep].to_vec();
            tokens.extend_from_slice(&sent);
            if copy {
                self.lookup.append(&sent);
            }
            on_event(Event::Tokens(sent));
            drafts_offered += t - 1;
            drafts_accepted += a.min(keep - 1);
            if copied {
                copy_windows += 1;
                copy_offered += t - 1;
                copy_accepted += a.min(keep - 1);
            }
            windows += 1;
            made += keep;
            last = picks[keep - 1];
            pos += keep as i64;
            if ends {
                finish = Finish::Stop;
                break;
            }
            // The next window's drafts, for the models that have a drafter, the room for one and the run's word.
            if want_drafts && made < max_new && w > 1 {
                let want = (w - 1) as usize;
                let n_drafts = engine.draft(
                    slot,
                    last,
                    pos,
                    want as i32,
                    &mut draft_ids[..want],
                    &mut draft_chance[..want],
                )?;
                drafts.clear();
                chances.clear();
                drafts.extend_from_slice(&draft_ids[..n_drafts as usize]);
                chances.extend_from_slice(&draft_chance[..n_drafts as usize]);
            }
        }

        // 5. live is what the engine consumed: every input token but the prefill's stop, plus every generated
        // token but the last one, which was never fed; with nothing generated, the last input token never went
        // through a window either. A dead end leaves the conversation empty instead: its state no longer
        // matches live.
        if finish == Finish::Error {
            self.live.clear();
            self.snapshots.clear();
        } else {
            let mut live = input.to_vec();
            live.extend_from_slice(&tokens[..tokens.len().saturating_sub(1)]);
            if tokens.is_empty() {
                live.pop();
            }
            self.live = live;
        }
        let decode_ms = start.elapsed().as_secs_f64() * 1000.0;
        Ok(Run {
            tokens,
            top20,
            prompt_ms,
            decode_ms,
            resumed_at: resume,
            finish,
            drafts_offered,
            drafts_accepted,
            windows,
            grammar_redraws,
            copy_windows,
            copy_offered,
            copy_accepted,
            window_log,
        })
    }

    /// Reads `[from, to)` as a sequence of parts: text up to the next image goes to prefill, the image goes to
    /// prefill_image whole, then text again. For a text part total is what the whole prompt still has to read
    /// this part included (`end_all - at`) and more is true when the part ends before `end_all`; rows_after is 0.
    /// An image that ends at or before `from` is already read and leaves; a resume point strictly inside an
    /// image cannot happen and is an error when it does. The cancel flag goes to every prefill and is checked
    /// after every part: `Ok(false)` comes back when it is set, and the parts before it already went.
    #[allow(clippy::too_many_arguments)]
    fn read_parts(
        &self,
        engine: &Engine,
        input: &[i32],
        images: &[ImageBlock<'_>],
        end_all: usize,
        from: usize,
        to: usize,
        cancel: Option<&AtomicI32>,
    ) -> Result<bool, String> {
        let slot = self.slot;
        let mut at = from;
        for block in images {
            let start = block.at;
            let end = start + block.rows.n_rows as usize;
            if end <= from {
                // The image ends at or before the part's start: already read, it leaves.
                continue;
            }
            if start < from {
                return Err(format!(
                    "conversation: position {from} falls inside the image at {start}"
                ));
            }
            if start >= to {
                // The image sits past this part: the text up to `to` ends it.
                break;
            }
            if start > at {
                engine.prefill(
                    slot,
                    &input[at..start],
                    at as i64,
                    0,
                    (end_all - at) as i32,
                    start < end_all,
                    cancel,
                )?;
                if cancelled(cancel) {
                    return Ok(false);
                }
            }
            engine.prefill_image(slot, block.rows, start as i64)?;
            if cancelled(cancel) {
                return Ok(false);
            }
            at = end;
        }
        if at < to {
            engine.prefill(
                slot,
                &input[at..to],
                at as i64,
                0,
                (end_all - at) as i32,
                to < end_all,
                cancel,
            )?;
            if cancelled(cancel) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The cancel fired during the read: whatever the read did is unknown. End the prompt, take no snapshot, go
    /// back to the newest snapshot still kept (restoring it and setting live to the input up to its position, or
    /// empty with none) and return Cancel with no tokens.
    fn cancelled_read(
        &mut self,
        engine: &Engine,
        input: &[i32],
        resume: usize,
        start: Instant,
    ) -> Result<Run, String> {
        let slot = self.slot;
        engine.end_prompt(slot)?;
        let newest = self
            .snapshots
            .iter()
            .max_by_key(|snapshot| snapshot.pos)
            .cloned();
        match newest {
            Some(snapshot) => {
                engine.state_restore(slot, snapshot.pos, &snapshot.bytes)?;
                self.live = input[..snapshot.pos.max(0) as usize].to_vec();
            }
            None => self.live.clear(),
        }
        Ok(Run {
            tokens: Vec::new(),
            top20: Vec::new(),
            prompt_ms: start.elapsed().as_secs_f64() * 1000.0,
            decode_ms: 0.0,
            resumed_at: resume,
            finish: Finish::Cancel,
            drafts_offered: 0,
            drafts_accepted: 0,
            windows: 0,
            grammar_redraws: 0,
            copy_windows: 0,
            copy_offered: 0,
            copy_accepted: 0,
            window_log: Vec::new(),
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