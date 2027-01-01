//! Context compaction (piece 9): when the next request is estimated to grow
//! past the preset's trigger, everything between the protected opening
//! messages and the recent tail is replaced by one checkpoint user message —
//! dsh's compaction, reduced to what Basalt needs.
//!
//! The size estimate has no tokenizer: the last response gives
//! `prompt_tokens` (`inputTokens` + `cacheReadTokens`) and
//! `completion_tokens` (`outputTokens`), and the next request is those two
//! plus the bytes pushed since, priced at the last request's tokens-per-byte
//! ratio. The trigger is `window - outputReserve - safetyMargin` (the
//! preset's threshold); the retained tail is 17% of the trigger, rounded so
//! an assistant message and all its tool results stay on the same side.
//!
//! The summarization request continues the last routed request, so the
//! provider's KV cache is reused (the 2026-12-23 audit: a summary that stops
//! at the end of the range re-reads the conversation it never continued).
//! When the whole conversation plus the summary's minimum room fits the window,
//! the request is the conversation's exact bytes up to its messages end, then
//! dsh's instruction as the final user message, then the same tail with the
//! summary's token cap — a genuine continuation of the last request. When it
//! does not fit, the request stops at the end of the range, as before. The
//! effort is the session's: Qwen4's chat template renders it into the first
//! system message, so a summary that thinks with a different effort shares no
//! prefix at all. The cap is 16K, so thinking cannot eat the whole budget.
//! A summary is rejected when it is empty, calls a tool, hits the token
//! limit, or is not smaller than the range it replaces; up to
//! `compactionRetries` further attempts follow. Two rejections end the
//! attempts at once: a summary cut by the token limit — asking again only
//! produces the same cut reply — and a summary a stop cut, which a retry
//! would only cut again. If all fail the run
//! continues without compacting, and stops with a clear error only when the
//! next request cannot fit the window. A server rejection for length
//! compacts once and retries once.
//!
//! The three session-log events (`compaction/start`, `compaction/summary`,
//! `compaction/end`) use the dsh-protocol types unchanged. Two divergences
//! from dsh, both documented: `shadowedRange`/`shadowedSeqs` carry the
//! conversation's message indices (dsh carries session seqs), and the summary
//! event omits `rawOutput`, `llmStreamCall`, `provider` and `diagnostics`
//! (dsh-rs has no source for them).
//!
//! Piece 9b — the user-messages block: the checkpoint carries dsh's summary
//! plus a block dsh-rs writes itself, the session's user-typed messages word
//! for word (the [`UserLedger`]), so later prompts of the session never lose
//! the user's exact instructions to a compaction. The block is a third
//! divergence, documented: the `compaction/summary` event carries it as a
//! `userMessagesBlock` field (absent when the block is empty) so a resumed
//! session rebuilds its checkpoints byte-identically.
//!
//! Piece 9c — deterministic tool-result rewriting: before a compaction is
//! paid for with a summary call, the old tool results between the opening
//! messages and the retained tail are rewritten in place, cheapest first —
//! every result over [`PRUNE_THRESHOLD_CHARS`] characters is pruned (the
//! first [`PRUNE_HEAD_CHARS`] characters and the last [`PRUNE_TAIL_CHARS`]
//! survive, with [`PRUNE_MARKER`] between; dsh's
//! `compaction-tool-result-pruner` defaults), and every result over
//! [`MASK_THRESHOLD_CHARS`] characters the prune leaves is masked (the first
//! [`MASK_HEAD_CHARS`] characters survive, with [`MASK_MARKER`] between;
//! observation masking, arXiv 2508.21433 — masking old tool outputs matches
//! LLM summarization at about half the cost). When the rewrite alone lands
//! the estimate at or below [`PRUNE_ALONE_SHARE`] of the trigger, no summary
//! is asked for.
//! Otherwise the 2026-12-23 audit decides: when the whole conversation plus
//! the summary's minimum room fits the window, the rewrite does NOT land
//! before the
//! summary (rewriting old results would break the cached prefix) — it lands
//! only if the summary fails; when it does not fit, the rewrite applies and
//! the summary runs on what remains, as before. Each rewritten message is
//! logged as one `compaction/prune` event
//! carrying its message index, the mode (`trim` or `mask`) and the character
//! budgets; the log keeps the full original tool/result (dsh replaces the
//! event, dsh-rs does not — a fourth divergence, documented), so a resumed
//! session rebuilds the rewritten message byte-identically.
//!
//! Forget by use (2026-12-24), with the notebook on; `--no-notebook` keeps all
//! of piece 9c as it was. The pass stops at [`TARGET_SHARE`] of the trigger
//! instead of cutting everything. First the engine messages a newer one
//! replaces (the 2026-12-25 audit: the old leftovers are never cleaned, so
//! the code just read is let go of again and again) — every notebook delivery
//! and task-list reminder between the opening and the tail but the newest of
//! its kind becomes one short line. Then the old long thoughts
//! ([`shorten_thought`]; `--keep-thinking` leaves them), oldest first, then the
//! tool results in the order of [`crate::forget`]. When the last
//! [`GUARD_STEPS`] steps grew more than the target leaves free, the same batch
//! goes down to [`DEEP_SHARE`]. These `compaction/prune` events carry the new
//! text (`mode` `card`, `thinking` or `notes`), and one `compaction/batch`
//! closes each batch. The [`PRUNE_ALONE_SHARE`] rule, the summary and the
//! failure path are the same.

use std::cell::RefCell;
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::rc::Rc;
use std::time::Instant;

use dsh_llm::{Block, Turn};
use serde_json::Value;

use crate::agent_loop::SessionLog;
use crate::conversation::{Conversation, MessageKind, MessageSpan};
use crate::forget::{
    APPLIED_MODE, CARD_MODE, Candidate, CardKind, FOLD_NOTE_START, HARNESS_NOTE_LINE, Ledger,
    Lines, NOTES_MODE, Rewrite, THINKING_MODE,
};
use crate::notebook::{
    FINDINGS_INSTRUCTION, NOTE_INSTRUCTION, NOTEBOOK_HEAD, Notebook, split_findings, split_note,
};
use crate::session_log::uuid_v4;
use crate::{Message, ToolCall, json_string};

/// The default context window, as the preset and Basalt configure it: the
/// window a run keeps when the engine's listing carries none (2026-12-29:
/// the real window is the one the engine reports at its start).
pub const CONTEXT_WINDOW: u64 = 131_072;
/// Tokens held back for the answer (the preset's `outputReserveTokens`).
pub const OUTPUT_RESERVE_TOKENS: u64 = 2_048;
/// The safety margin (the preset's `safetyMarginTokens`).
pub const SAFETY_MARGIN_TOKENS: u64 = 21_504;
/// The default trigger: `window - outputReserve - safetyMargin` — 107,520,
/// the preset's threshold for the standard-light row.
pub const DEFAULT_COMPACT_AT: u64 =
    CONTEXT_WINDOW - OUTPUT_RESERVE_TOKENS - SAFETY_MARGIN_TOKENS;

/// The compaction trigger (2026-12-29): `--compact-at` when given; else,
/// when the engine listed a context smaller than [`CONTEXT_WINDOW`], 82
/// percent of it; else the window less the reserve and the safety margin —
/// 107,520 for the default window, 238,592 for a 262,144 one.
pub fn effective_compact_at(value: u64, given: bool, context: Option<u64>) -> u64 {
    if given {
        return value;
    }
    match context {
        Some(ctx) if ctx < CONTEXT_WINDOW => ctx * 82 / 100,
        Some(ctx) => ctx - OUTPUT_RESERVE_TOKENS - SAFETY_MARGIN_TOKENS,
        None => DEFAULT_COMPACT_AT,
    }
}
/// The retained recent tail is this fraction of the trigger.
const TAIL_RATIO: f64 = 0.17;
/// The fallback tokens-per-byte ratio when no response has been priced yet
/// (a session just reopened, whose basis is empty): one token per four
/// bytes, the usual English estimate. [`Compactor::compact_now`] and the
/// first check of a call without a basis use it (2026-12-31: a reopened
/// session's first request went out uncompacted because the automatic path
/// priced nothing); once a response is priced, the automatic path prices
/// with the basis and never falls back.
const FALLBACK_RATIO: f64 = 0.25;
/// The share of the trigger a prune alone may land at: when the estimate
/// minus the rewrite plan's savings is at or below it, the plan lands and no
/// summary is asked for. The 2026-12-25 audit set it to 0.8 (it was 0.9): a
/// prune that lands too high leaves less to free to the next one, so each
/// prune frees less than the one before.
pub const PRUNE_ALONE_SHARE: f64 = 0.8;
/// The note before a prune (2026-12-27): its `max_completion_tokens`, small —
/// the note is a handful of lines, not a summary.
const NOTE_MAX_TOKENS: u32 = 1_500;
/// The summary request's `max_completion_tokens`: 16K, so the summary's
/// thinking cannot eat the whole budget (the 2026-12-21 audit: a summary
/// that ran 2.5 minutes spent the old 8K cap on reasoning).
pub const SUMMARY_MAX_TOKENS: u32 = 16_384;
/// The room a whole-conversation summary needs: summaries wrote a median of
/// 6,228 tokens over 136 real ones, and the server fits `max_completion_tokens`
/// to the room left.
pub const SUMMARY_MIN_ROOM: u64 = 8_192;
/// Summary attempts after the first (the preset's `compactionRetries`).
pub const COMPACTION_RETRIES: u32 = 2;
/// After a failed summary the loop does not ask for another right away: the
/// conversation must grow by this many estimated tokens since the failure
/// (the 2026-12-21 audit: three summaries in a row failed "the summary called
/// a tool" because every step above the trigger retried immediately, spending
/// 1.3–2.5 minutes each).
pub const SUMMARY_RETRY_GROWTH_TOKENS: f64 = 8_192.0;
/// Piece 9c — the character budgets of the deterministic tool-result prune
/// (dsh's `compaction-tool-result-pruner` defaults): a tool result over
/// [`PRUNE_THRESHOLD_CHARS`] characters loses its middle before a summary is
/// paid for — the first [`PRUNE_HEAD_CHARS`] characters and the last
/// [`PRUNE_TAIL_CHARS`] survive, with [`PRUNE_MARKER`] between them. The
/// pruned message stays under the threshold, so a pruned result is never
/// pruned twice.
pub const PRUNE_THRESHOLD_CHARS: usize = 8_192;
pub const PRUNE_HEAD_CHARS: usize = 4_096;
pub const PRUNE_TAIL_CHARS: usize = 1_024;
pub const PRUNE_MARKER: &str = "\n\n[... tool result middle pruned ...]\n\n";
/// Piece 9c — observation masking (arXiv 2508.21433: masking old tool
/// outputs matches LLM summarization at about half the cost): a tool result
/// over [`MASK_THRESHOLD_CHARS`] characters that the prune leaves under its
/// threshold is masked before a summary is paid for — its first
/// [`MASK_HEAD_CHARS`] characters survive, with [`MASK_MARKER`] between. The
/// masked message stays under the threshold, so a masked result is never
/// masked twice.
pub const MASK_THRESHOLD_CHARS: usize = 600;
pub const MASK_HEAD_CHARS: usize = 300;
pub const MASK_MARKER: &str =
    "\n[... output masked to save context; run the command again or read the file if you need it]";

/// Forget by use: a prune stops at this share of the trigger.
pub const TARGET_SHARE: f64 = 0.75;
/// The share it goes down to when [`TARGET_SHARE`] would not hold.
pub const DEEP_SHARE: f64 = 0.65;
/// The steps the target has to hold, judged by what the last ones added.
pub const GUARD_STEPS: usize = 10;
/// The thinking of the last steps is never touched, whatever its size.
pub const THINKING_STEPS: usize = 10;
/// A thought of this many characters or fewer is never touched.
pub const SHORT_THOUGHT_CHARS: usize = 1_000;
/// The characters at the end of a long thought that stay.
pub const THOUGHT_KEEP_CHARS: usize = 400;
/// The line that takes the place of the start of a shortened thought.
pub const THOUGHT_MARKER: &str = "[start of this earlier thought removed to save context]\n";

/// dsh's summarization directive, exactly as
/// packages/compaction/compaction-basic/src/summarizer.ts builds it: the
/// final user message of the summarization request, after the replayed
/// conversation prefix.
pub const COMPACTION_INSTRUCTION: &str = "You are performing a CONTEXT CHECKPOINT COMPACTION. Create a handoff summary for another LLM that will resume the task.\n\nInclude:\n- Current progress and key decisions made\n- Important context, constraints, or user preferences\n- What remains to be done (clear next steps)\n- Any critical data, examples, or references needed to continue\n\nBe concise, structured, and focused on helping the next LLM seamlessly continue the work.\n\n- Output only the checkpoint text: do not call any tool.\n- If the conversation contains an earlier <compacted-summary> block, preserve facts that are still true and merge newer information into this summary instead of copying it forward.\n";

/// dsh's checkpoint preamble, exactly as summarizer.ts frames it: the
/// replacement user message opens with it, then the open tag, the summary,
/// and the close tag.
pub const CHECKPOINT_PREAMBLE: &str = "This is an automatically generated checkpoint condensing an earlier span of the conversation to free up context. Treat the captured context as established background and build on it without restating it. Continue the task directly from the messages that follow, without acknowledging this checkpoint.";

/// The tags wrapping the structured summary inside the checkpoint (dsh's
/// `SUMMARY_OPEN_TAG`/`SUMMARY_CLOSE_TAG`).
pub const SUMMARY_OPEN_TAG: &str = "<compacted-summary>";
pub const SUMMARY_CLOSE_TAG: &str = "</compacted-summary>";

/// The heading of the user-messages block a checkpoint carries after the
/// summary (piece 9b).
pub const USER_MESSAGES_HEADING: &str = "## The user's messages, word for word";
/// The block's character limit: over it, the oldest messages are cut to
/// their first and last [`CUT_KEEP_CHARS`] characters with a cut mark
/// between them. The block is never shortened by dropping a message.
pub const USER_MESSAGES_LIMIT: usize = 24_000;
/// The characters kept at each end of a cut message.
const CUT_KEEP_CHARS: usize = 500;

/// One user-typed message of the session's ledger: the task of the first
/// prompt and every later prompt, in typing order. The injected openings
/// (agent instructions, runtime context, time line) are not the user's, so
/// they never enter the ledger.
#[derive(Debug, Clone)]
pub struct UserEntry {
    /// The turn the message opened.
    pub turn: u64,
    /// The message exactly as the user typed it.
    pub text: String,
}

/// The session's ledger of user-typed messages (piece 9b): every message
/// the user typed, in order, kept for the whole session and never pruned,
/// so entries shadowed by earlier compactions are still there. Compaction
/// reads it to write each checkpoint's verbatim block.
#[derive(Debug, Default)]
pub struct UserLedger {
    entries: Vec<UserEntry>,
}

impl UserLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one user-typed message.
    pub fn push(&mut self, turn: u64, text: &str) {
        self.entries.push(UserEntry {
            turn,
            text: text.to_string(),
        });
    }

    pub fn entries(&self) -> &[UserEntry] {
        &self.entries
    }

    /// How many of the newest entries sit in the retained tail, given the
    /// tail's user messages in order. Only a message with the entry's own
    /// text is that entry: the engine writes user messages too (a checkpoint,
    /// the task-list and repeat reminders, an automatic continue, the
    /// notebook), and counting one of those would lose a real message.
    fn entries_in_tail(&self, tail_user_messages: &[&str]) -> usize {
        let mut left = self.entries.iter().rev().peekable();
        for message in tail_user_messages.iter().rev() {
            left.next_if(|entry| user_message(&entry.text) == **message);
        }
        self.entries.len() - left.len()
    }
}

/// The block written into a checkpoint after the summary (piece 9b): every
/// entry, numbered and stamped with its turn, word for word. Over
/// [`USER_MESSAGES_LIMIT`] characters, the oldest entries are cut to their
/// first and last [`CUT_KEEP_CHARS`] characters with
/// `[... N characters cut ...]` between them — newest stay whole first,
/// and no entry is ever dropped. Entries shorter than the two kept parts
/// are never cut, so the limit may stand when only short entries remain;
/// the block is then returned as it is.
pub fn user_messages_block(entries: &[UserEntry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut cut = vec![false; entries.len()];
    let mut block = render_block(entries, &cut);
    if char_count(&block) <= USER_MESSAGES_LIMIT {
        return block;
    }
    for (index, entry) in entries.iter().enumerate() {
        if char_count(&block) <= USER_MESSAGES_LIMIT {
            break;
        }
        if char_count(&entry.text) > 2 * CUT_KEEP_CHARS {
            cut[index] = true;
            block = render_block(entries, &cut);
        }
    }
    block
}

/// The block with the given cut flags applied, in entry order.
fn render_block(entries: &[UserEntry], cut: &[bool]) -> String {
    let mut out = String::from(USER_MESSAGES_HEADING);
    for (index, (entry, was_cut)) in entries.iter().zip(cut).enumerate() {
        out.push_str("\n\n");
        out.push_str(&format!("{}. (turn {}) ", index + 1, entry.turn));
        if *was_cut {
            let chars: Vec<char> = entry.text.chars().collect();
            out.push_str(&chars[..CUT_KEEP_CHARS].iter().collect::<String>());
            out.push_str(&format!(
                "[... {} characters cut ...]",
                chars.len() - 2 * CUT_KEEP_CHARS
            ));
            out.push_str(&chars[chars.len() - CUT_KEEP_CHARS..].iter().collect::<String>());
        } else {
            out.push_str(&entry.text);
        }
    }
    out
}

/// The length of a message in characters, not bytes (the limits are
/// character limits, as the summary's own limits are).
fn char_count(text: &str) -> usize {
    text.chars().count()
}

/// Prunes one tool result's text (piece 9c): the first `head` characters,
/// [`PRUNE_MARKER`], the last `tail` characters. The cut lands on Unicode
/// character boundaries, never bytes, so multibyte text survives intact.
/// The live prune and the resume rebuild call this one function, so a
/// resumed session's request is byte-identical to the live one.
pub fn prune_text(text: &str, head: usize, tail: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let head_end = head.min(chars.len());
    // The tail never overlaps the head: when the budgets swallow the whole
    // text, the tail side is empty.
    let tail_start = chars.len().saturating_sub(tail).max(head_end);
    let mut out = String::with_capacity(head_end + PRUNE_MARKER.len() + chars.len() - tail_start);
    out.extend(chars[..head_end].iter());
    out.push_str(PRUNE_MARKER);
    out.extend(chars[tail_start..].iter());
    out
}

/// Masks one tool result's text (piece 9c, observation masking): the first
/// `head` characters, then [`MASK_MARKER`]. The cut lands on Unicode
/// character boundaries, never bytes, so multibyte text survives intact. The
/// live mask and the resume rebuild call this one function, so a resumed
/// session's request is byte-identical to the live one.
pub fn mask_text(text: &str, head: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let head_end = head.min(chars.len());
    let mut out = String::with_capacity(head_end + MASK_MARKER.len());
    out.extend(chars[..head_end].iter());
    out.push_str(MASK_MARKER);
    out
}

/// A long thought reduced to [`THOUGHT_MARKER`] and its last
/// [`THOUGHT_KEEP_CHARS`] characters, from the start of a sentence on, or of a
/// word when no sentence starts there.
pub fn shorten_thought(text: &str) -> String {
    let text = text.trim_end();
    let skip = char_count(text).saturating_sub(THOUGHT_KEEP_CHARS);
    let end = &text[text.char_indices().nth(skip).map_or(0, |(at, _)| at)..];
    let after = |mark: &str| end.find(mark).map(|at| at + mark.len());
    let sentence = [". ", "? ", "! ", "\n"].iter().filter_map(|mark| after(mark)).min();
    let start = sentence.filter(|at| !end[*at..].trim().is_empty()).or_else(|| after(" "));
    format!("{THOUGHT_MARKER}{}", end[start.unwrap_or(0)..].trim_start())
}

/// The summarization side of the loop: one checkpoint call per request,
/// through the same channel the main model calls use.
pub trait Summarizer {
    fn summarize(&mut self, request: &str) -> Result<Turn, String>;

    /// Whether the summarizer was stopped by an interrupt (the session's
    /// flag or the closing of stdin): a failed summary that was a stop ends
    /// the attempts at once — a retry would only be stopped again. The
    /// default is `false`: a fake summarizer is never interrupted.
    fn interrupted(&self) -> bool {
        false
    }
}

/// What one compaction attempt ended as.
enum CompactOutcome {
    /// The checkpoint landed and the conversation shrank.
    Done,
    /// Nothing between the opening messages and the tail: nothing to do.
    EmptyRange,
    /// Every summary attempt was rejected; the reason is the last one.
    Failed(String),
}

/// What [`Compactor::compact_now`] — the on-demand compaction the window's
/// `/compact` asks for — ended as.
#[derive(Debug)]
pub enum CompactNow {
    /// The checkpoint landed (or the plan alone rewrote the conversation and
    /// a summary spliced the checkpoint): the estimated tokens of the next
    /// request before and after, and whether no valid basis priced them (the
    /// byte fallback did — a resumed session, or a compaction after the last
    /// response): the window then renders the figures as "about X → Y".
    Done {
        before: f64,
        after: f64,
        estimated: bool,
    },
    /// Nothing sat before the tail to summarize: no model call was made.
    NothingToCompact,
    /// Every summary attempt was rejected; the reason is the last one.
    Failed(String),
}

/// The byte range of one compaction: whole messages `[first, last]`
/// (indices into the conversation's messages, after the developer one),
/// priced by the estimate.
struct Range {
    first: usize,
    last: usize,
    /// Offset of the first range message's first byte.
    start_offset: usize,
    /// Offset just past the last range message's last byte.
    end_offset: usize,
    bytes: usize,
    /// The range's estimated tokens, for the session log.
    tokens: u64,
}

/// How the rewrite plan rewrites one old message (piece 9c): the prune keeps
/// the head and tail over the prune threshold, the mask keeps the head alone
/// over the mask threshold. The mode rides the `compaction/prune` event so a
/// resumed session rebuilds the message with the same function.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PruneMode {
    Trim,
    Mask,
    /// Forget by use: a card, with the lines that stand whole on it.
    Card(Vec<Lines>),
    /// Forget by use: an old long thought.
    Thinking,
    /// Forget by use (the 2026-12-25 audit): an engine message a newer one
    /// replaces, kept as one short line.
    Notes,
    /// The fold of applied edits (2026-12-26): a whole range of old edit and
    /// write calls — their assistant messages and tool results — replaced by
    /// one short user note. The range is the item's `index..=end_index`.
    Applied,
}

impl PruneMode {
    /// The mode's name on the `compaction/prune` event.
    fn as_str(&self) -> &'static str {
        match self {
            PruneMode::Trim => "trim",
            PruneMode::Mask => "mask",
            PruneMode::Card(_) => CARD_MODE,
            PruneMode::Thinking => THINKING_MODE,
            PruneMode::Notes => NOTES_MODE,
            PruneMode::Applied => APPLIED_MODE,
        }
    }
}

/// One tool result the rewrite plan would rewrite (piece 9c): its message
/// index (after the developer one, as `compaction/summary`'s range carries),
/// its byte span in the conversation text, the mode that rewrites it, and
/// the replacement content with the call id it keeps.
struct PruneItem {
    index: usize,
    /// The last message index of the item: `index` for a single message, the
    /// range's last for the fold of applied edits (2026-12-26).
    end_index: usize,
    start: usize,
    end: usize,
    mode: PruneMode,
    /// The text that changes: a result's content or a message's thinking.
    new_content: String,
    /// The whole message with it.
    message: Message,
    /// The bytes of that message in the request.
    new_bytes: usize,
}

impl PruneItem {
    fn result(
        index: usize,
        span: &MessageSpan,
        mode: PruneMode,
        content: String,
        tool_call_id: String,
    ) -> Self {
        PruneItem {
            index,
            end_index: index,
            start: span.start,
            end: span.end,
            mode,
            new_bytes: tool_result_message_len(&content, &tool_call_id),
            new_content: content.clone(),
            message: Message::ToolResult { content, tool_call_id },
        }
    }

    /// One engine message a newer one replaces (the 2026-12-25 audit): the
    /// whole message becomes one short line, never a message the user typed.
    fn user(index: usize, span: &MessageSpan, line: String) -> Self {
        PruneItem {
            index,
            end_index: index,
            start: span.start,
            end: span.end,
            mode: PruneMode::Notes,
            new_bytes: user_message(&line).len(),
            new_content: line.clone(),
            message: Message::User(line),
        }
    }
}

/// A range of the fold of applied edits (2026-12-26): one or more neighbouring
/// steps whose edit and write calls all applied. `first` is the step's
/// assistant message, `last` its last tool result, `steps` how many steps the
/// range holds, and `files` one entry per call — the file it changed and the
/// tool's name.
struct FoldRange {
    first: usize,
    last: usize,
    steps: usize,
    files: Vec<(String, &'static str)>,
}

/// What one pass would rewrite, and what a `compaction/batch` says of it.
#[derive(Default)]
struct PrunePlan {
    items: Vec<PruneItem>,
    /// Forget by use only: the share of the trigger it aimed at, and the
    /// functions in use, pinned ones apart, it had to let go.
    batch: Option<Batch>,
}

/// One prune batch, for the log.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Batch {
    pub target_share: f64,
    pub thoughts: usize,
    pub results: usize,
    /// Engine messages a newer one replaced (the 2026-12-25 audit).
    pub notes: usize,
    /// Steps whose applied edit and write calls the fold took away
    /// (2026-12-26): the assistant messages behind the folded ranges.
    pub folded: usize,
    pub used_let_go: usize,
    pub pinned_let_go: usize,
    /// The kind of card the pruned results became (2026-12-27): the coin of
    /// the plan when the compactor leaves the kind open.
    pub cards: CardKind,
    /// The used lines and characters the cards showed beyond the signatures
    /// (2026-12-27): zero with [`CardKind::Signatures`].
    pub used_lines: usize,
    pub used_chars: usize,
    /// A note before the prune (2026-12-27): what the coin said, the lines
    /// the reply carried (0 on a failure) and the note's wall time in ms.
    pub note: bool,
    pub note_lines: usize,
    pub note_ms: u64,
    /// The steps since the batch before, when there was one.
    pub steps_since_last: Option<u64>,
    pub tokens_before: u64,
    pub tokens_after: u64,
}

/// The estimate basis: the last response's usage and the request it
/// answered. `None` until the first response. The estimate counts the
/// prompt, the reply's own tokens, and the bytes pushed after the reply
/// entered the conversation — [`Compactor::reply_entered`] is what keeps
/// the reply's bytes out of the growth once it is in.
#[derive(Clone, Copy)]
pub struct Basis {
    /// The full request's byte length, tail included.
    pub request_bytes: usize,
    /// Where the messages ended when that request went out — before the
    /// reply it asked for was pushed. [`Compactor::reply_entered`] moves
    /// it past the reply once the reply enters (or is skipped), so the
    /// reply's bytes leave the growth the estimate prices.
    pub messages_end: usize,
    /// `inputTokens` + `cacheReadTokens` of that response: the prompt,
    /// counted whole.
    pub prompt_tokens: i64,
    /// `outputTokens` of that response: the reply's own tokens, counted
    /// once here — its bytes are out of the growth by then.
    /// [`Compactor::reply_entered`] zeroes it when the reply was skipped
    /// (empty text) and never entered the conversation.
    pub completion_tokens: i64,
}

/// The compaction state of one loop: the trigger, the protected opening
/// messages, and the estimate basis. One per prompt (`serve`) or per run
/// (`exec`); `LocalTools`' read-before-edit state is untouched by
/// compaction, as dsh's is.
pub struct Compactor {
    /// The trigger: compact before a call whose next request is estimated
    /// above this many tokens.
    pub compact_at: u64,
    /// The real context window (2026-12-29): the one the engine reported,
    /// [`CONTEXT_WINDOW`] when it listed none. The window errors and the
    /// whole-conversation check measure against it; the `context/parts`
    /// event carries it.
    window: u64,
    /// The conversation's opening user messages (task, instructions when
    /// any, runtime context, time line): never compacted.
    opening_messages: usize,
    basis: Option<Basis>,
    /// The estimated tokens of the conversation when the last summary failed.
    /// A later call above the trigger asks for a summary again only once the
    /// conversation has grown by [`SUMMARY_RETRY_GROWTH_TOKENS`] since; until
    /// then it logs the wait and continues. `None` when no summary has failed
    /// (or the last one landed).
    failure_mark: Option<f64>,
    /// Whether the last [`Compactor::before_call`] or
    /// [`Compactor::compact_after_rejection`] rewrote the conversation — a
    /// prune plan (trim or mask) landed, or a summary spliced a checkpoint.
    /// The loop asks the task-list reminder to fire once after it: the list
    /// may have left the model's view (the 2026-12-21 task). Reset on every
    /// call of the two.
    changed: bool,
    /// The session notebook (2026-12-24), `None` with `--no-notebook`. It
    /// lives with the session; the loop delivers it after a compaction.
    notebook: Option<Rc<RefCell<Notebook>>>,
    /// `--keep-thinking`: no old thought is shortened.
    keep_thinking: bool,
    /// The fold of applied edits (2026-12-26): old edit and write calls
    /// that already applied leave the context, call and result together,
    /// and one short note takes their place. On by default — the live
    /// trial passed; `--no-fold-edits` turns it off.
    fold_edits: bool,
    /// The kind of card a prune writes (2026-12-27): `Some` fixes it, `None`
    /// is the coin — every plan draws one, so real work compares the two.
    cards: Option<CardKind>,
    /// A note before the prune (2026-12-27): `Some` fixes it, `None` is the
    /// coin — a separate call of its own, apart from the cards' coin. Off by
    /// default; the binary turns the coin on for real work.
    notes: Option<bool>,
}

impl Compactor {
    pub fn new(opening_messages: usize, compact_at: u64) -> Self {
        Compactor {
            compact_at,
            window: CONTEXT_WINDOW,
            opening_messages,
            basis: None,
            failure_mark: None,
            changed: false,
            notebook: None,
            keep_thinking: false,
            fold_edits: true,
            cards: Some(CardKind::Signatures),
            notes: Some(false),
        }
    }

    /// Sets the real context window for this compactor (2026-12-29): the
    /// one the engine reported at its start. The default is
    /// [`CONTEXT_WINDOW`], the window every run kept before the listing.
    pub fn with_window(mut self, window: u64) -> Self {
        self.window = window;
        self
    }

    /// The real context window (2026-12-29): what the `context/parts`
    /// event carries and the window errors measure against.
    pub fn window(&self) -> u64 {
        self.window
    }

    /// Turns the thinking rule of the prune off.
    pub fn with_keep_thinking(mut self, keep_thinking: bool) -> Self {
        self.keep_thinking = keep_thinking;
        self
    }

    /// Sets the kind of card for this compactor (2026-12-27). `None` is the
    /// coin: [`Compactor::plan_by_use`] draws one per plan.
    pub fn with_cards(mut self, cards: Option<CardKind>) -> Self {
        self.cards = cards;
        self
    }

    /// Sets the note before the prune for this compactor (2026-12-27). `None`
    /// is the coin: [`Compactor::note_before_prune`] draws one per prune, in a
    /// separate call of its own. Off by default.
    pub fn with_notes(mut self, notes: Option<bool>) -> Self {
        self.notes = notes;
        self
    }

    /// Sets the fold of applied edits for this compactor (`--fold-edits`
    /// on, `--no-fold-edits` off). It is on by default.
    pub fn with_fold_edits(mut self, fold_edits: bool) -> Self {
        self.fold_edits = fold_edits;
        self
    }

    /// Turns the session notebook on for this compactor. The session writer
    /// must carry the same one: its events are what the notebook folds.
    pub fn with_notebook(mut self, notebook: Option<Rc<RefCell<Notebook>>>) -> Self {
        self.notebook = notebook;
        self
    }

    /// The notebook message to deliver before the next model call, when a
    /// compaction made one due.
    pub fn notebook_delivery(&self) -> Option<String> {
        self.notebook.as_ref()?.borrow().delivery()
    }

    /// Whether the last `before_call` or `compact_after_rejection` rewrote
    /// the conversation (a prune plan landed, or a summary spliced a
    /// checkpoint). The loop folds it into the task-list reminder, which
    /// then fires once at the END of the conversation.
    pub fn conversation_changed(&self) -> bool {
        self.changed
    }

    /// Records the estimate basis after one model response (piece 9): the
    /// request's bytes, the messages offset it was built from — where the
    /// messages ended BEFORE the reply it asked for is pushed — and the
    /// response's usage: the prompt (`inputTokens` + `cacheReadTokens`) and
    /// the reply's own tokens (`outputTokens`). The loop must call
    /// [`Compactor::reply_entered`] once the reply enters the conversation
    /// (or is skipped), so the reply's bytes leave the growth and count
    /// once, as its tokens.
    pub fn on_response(&mut self, request_bytes: usize, messages_end: usize, usage: &Value) {
        self.basis = Some(Basis {
            request_bytes,
            messages_end,
            prompt_tokens: usage_field(usage, "inputTokens") + usage_field(usage, "cacheReadTokens"),
            completion_tokens: usage_field(usage, "outputTokens"),
        });
    }

    /// Records that the last priced reply entered the conversation (or was
    /// skipped): moves the basis offset to `messages_end` — the offset after
    /// the reply was pushed, or unchanged when it was skipped — so the
    /// reply's bytes leave the growth and count once, as `completion_tokens`.
    /// When `entered` is false the reply is not in the conversation, so its
    /// tokens leave the estimate too: the basis counts the prompt alone.
    /// Does nothing without a basis.
    pub fn reply_entered(&mut self, messages_end: usize, entered: bool) {
        if let Some(basis) = self.basis.as_mut() {
            basis.messages_end = messages_end;
            if !entered {
                basis.completion_tokens = 0;
            }
        }
    }

    /// The basis the last priced response left, or `None` when no response
    /// was priced: `serve` keeps it in the session when the turn ends, and
    /// gives it to a later on-demand compaction, so the reply's figures
    /// follow real responses instead of the byte fallback.
    pub fn last_basis(&self) -> Option<Basis> {
        self.basis
    }

    /// Prices this compactor with a basis the session kept from an earlier
    /// turn. `serve` gives the turn's compactor the session's last basis, so
    /// the turn's first call prices with it; `compact_now` prices the
    /// on-demand figures with it. Without one (a reopened session) the first
    /// check prices by the byte fallback ([`FALLBACK_RATIO`]).
    pub fn with_basis(mut self, basis: Basis) -> Self {
        self.basis = Some(basis);
        self
    }

    /// Prices the compactor with the refused request's real size (the
    /// 2026-12-31 incident): the byte fallback underpriced a dense tool
    /// result, the request went out, and the server refused it naming the
    /// prompt's tokens. From `prompt_tokens` — the count the refusal names,
    /// or the window when it names none — and the refused request's bytes,
    /// [`Compactor::estimate`] and [`Compactor::ratio`] price with the real
    /// ratio from then on, and the shortening after the rejection knows
    /// the size it must bring down. The refused request's reply never
    /// entered, so it counts no completion tokens; `messages_end` is where
    /// the messages ended when the request went out.
    pub fn set_rejection_basis(
        &mut self,
        prompt_tokens: i64,
        request_bytes: usize,
        messages_end: usize,
    ) {
        if request_bytes == 0 || prompt_tokens <= 0 {
            return;
        }
        self.basis = Some(Basis {
            request_bytes,
            messages_end,
            prompt_tokens,
            completion_tokens: 0,
        });
    }

    /// The estimated tokens of the next request, or `None` before the first
    /// response (and while the basis is degenerate). What counts: the prompt
    /// (`inputTokens` + `cacheReadTokens`), the last priced reply's own tokens
    /// (`outputTokens`) — its bytes are out of the growth below, because
    /// [`Compactor::reply_entered`] moved the offset past it — and the bytes
    /// pushed since that offset, at the basis request's tokens-per-byte ratio.
    /// A skipped reply (empty text, never pushed) leaves the prompt alone.
    pub fn estimate(&self, conversation: &Conversation) -> Option<f64> {
        let basis = self.basis.as_ref()?;
        if basis.request_bytes == 0 || basis.prompt_tokens <= 0 {
            return None;
        }
        let ratio = basis.prompt_tokens as f64 / basis.request_bytes as f64;
        let pushed = conversation.messages_end() as i64 - basis.messages_end as i64;
        Some(
            basis.prompt_tokens as f64
                + basis.completion_tokens as f64
                + pushed as f64 * ratio,
        )
    }

    /// The tokens-per-byte ratio to price by: the last request's own ratio
    /// when the basis is usable, [`FALLBACK_RATIO`] when no response has
    /// been priced yet. The automatic path only ever prices with a usable
    /// basis (its trigger waits for the first response), so this returns
    /// the same value it computed inline; only [`Compactor::compact_now`]
    /// sees the fallback, on a session whose basis is still empty.
    fn ratio(&self) -> f64 {
        match self.basis.as_ref() {
            Some(basis) if basis.request_bytes > 0 && basis.prompt_tokens > 0 => {
                basis.prompt_tokens as f64 / basis.request_bytes as f64
            }
            _ => FALLBACK_RATIO,
        }
    }

    /// The on-demand compaction (the window's `/compact`): the same
    /// whole-conversation choice as [`Compactor::before_call`], priced by
    /// this call's before figure — when the whole conversation plus the
    /// summary's minimum room fits the window the summary continues the last routed
    /// request and the rewrite plan does NOT land first (it lands only if the
    /// summary fails); when it does not fit, the plan lands first and the
    /// summary stops at the range end, as before. The tail, user ledger and
    /// events are the automatic path's. Differences from
    /// [`Compactor::before_call`]:
    ///
    /// - it ignores the failure mark — the user asked for it — but a failure
    ///   still sets it and a success clears it, so the automatic path's
    ///   growth wait sees the same marks;
    /// - it works when no estimate exists yet (a session just reopened,
    ///   whose basis is empty), pricing the conversation at
    ///   [`FALLBACK_RATIO`] tokens per byte;
    /// - `instructions` reaches the summary request alone: the text the
    ///   user asked to preserve in particular goes at the end of
    ///   [`COMPACTION_INSTRUCTION`]. Without text the instruction is
    ///   byte-identical to the automatic path's.
    ///
    /// When nothing sits before the tail to summarize, it returns
    /// [`CompactNow::NothingToCompact`] without calling the model. So does a
    /// range holding only an earlier checkpoint and no newer message: a second
    /// `/compact` right after the first would otherwise summarize the summary,
    /// unless the user gave text to preserve, which the model still folds in.
    pub fn compact_now(
        &mut self,
        conversation: &mut Conversation,
        summarizer: &mut dyn Summarizer,
        log: &mut impl SessionLog,
        turn: u64,
        user_ledger: Option<&mut UserLedger>,
        instructions: Option<&str>,
    ) -> CompactNow {
        // Per call: the flag reflects this call (the loop reads
        // [`Compactor::conversation_changed`] after it).
        self.changed = false;
        // The size before: the priced estimate once a response has been
        // priced, the byte fallback when none has (a reopened session). The
        // flag says which of the two priced the figures: only the fallback
        // leaves the reply marked "estimated".
        let (before, estimated) = match self.estimate(conversation) {
            Some(value) => (value, false),
            None => (conversation.messages_end() as f64 * FALLBACK_RATIO, true),
        };
        // The rewrite plan, priced by the same tail the automatic path uses.
        // The tail's structure keeps the fallback density: the tail decides
        // how much recent context stays out of the summary, and a scripted or
        // degenerate basis must not stretch the tail over the whole
        // conversation and turn every compact into "nothing". The figures —
        // the estimate above, the range's token counts below — price by the
        // basis's measured ratio when one exists.
        let tail_start = self.tail_start_at(conversation, FALLBACK_RATIO);
        let ratio = self.ratio();
        // The plan is priced on the unchanged conversation, then the
        // whole-conversation choice is made with this call's before figure
        // (the 2026-12-23 audit): when it fits, the plan does NOT land first
        // and the summary continues the last routed request; it lands only if
        // the summary fails. When it does not fit, the plan lands first and
        // the summary stops at the range end, as before.
        let plan = match tail_start {
            Some(tail_start) => self.rewrite_plan_at(conversation, tail_start, before),
            None => PrunePlan::default(),
        };
        let whole = fits_whole(before, self.window);
        if !whole && !plan.items.is_empty() {
            self.apply_prune_plan(conversation, log, &plan, before);
            self.changed = true;
        }
        // Nothing before the tail to summarize: no model call, no events.
        let Some(range) = tail_start.and_then(|tail_start| self.range_at(conversation, tail_start, ratio))
        else {
            return CompactNow::NothingToCompact;
        };
        // A second /compact right after the first finds only the previous
        // checkpoint before the tail: summarizing it would condense the
        // summary again and lose detail for nothing. When the range holds
        // only earlier checkpoint(s) and no newer message — and the user gave
        // no text to preserve — there is nothing new to condense, so stop
        // here without calling the model.
        let preserve = instructions.is_some_and(|text| !text.trim().is_empty());
        if !preserve && self.range_holds_only_checkpoints(conversation, &range) {
            return CompactNow::NothingToCompact;
        }
        match self.compact_range(
            conversation,
            summarizer,
            log,
            turn,
            user_ledger,
            &range,
            instructions,
            true,
            whole,
        ) {
            CompactOutcome::Done => {
                // A success clears the failure mark, as the automatic path's
                // does.
                self.failure_mark = None;
                let after = self
                    .estimate(conversation)
                    .unwrap_or_else(|| conversation.messages_end() as f64 * FALLBACK_RATIO);
                eprintln!(
                    "compaction (on demand): checkpoint spliced; estimate {:.0} -> {:.0} tokens",
                    before, after
                );
                CompactNow::Done {
                    before,
                    after,
                    estimated,
                }
            }
            CompactOutcome::EmptyRange => CompactNow::NothingToCompact,
            CompactOutcome::Failed(rejection) => {
                // A failure still sets the mark, as the automatic path's
                // does — the user asked for this one, not for a retry.
                self.failure_mark = Some(before);
                // When the summary ran on the whole conversation the plan did
                // not land first. The conversation has not changed, so the
                // plan's offsets are still valid: land it now.
                if whole && !plan.items.is_empty() {
                    self.apply_prune_plan(conversation, log, &plan, before);
                    self.changed = true;
                }
                CompactNow::Failed(rejection)
            }
        }
    }

    /// The note before a prune (2026-12-27): a short note of what the model
    /// understood, written while everything is still in view, delivered back
    /// to it after the prune. Only with the notebook on. Returns the batch's
    /// `(note, note_lines, note_ms)`: `note` is what the coin said,
    /// `note_lines` the lines the reply carried (0 on a failure), `note_ms`
    /// the note's wall time. A failed note never fails the turn: the prune
    /// goes on exactly as today.
    fn note_before_prune(
        &mut self,
        conversation: &Conversation,
        summarizer: &mut dyn Summarizer,
        log: &mut impl SessionLog,
    ) -> (bool, usize, u64) {
        // Only with the notebook on: without one there is nothing to deliver
        // the note back through.
        let Some(notebook) = self.notebook.clone() else {
            return (false, 0, 0);
        };
        // The coin: `None` draws one, in a separate call of its own, apart
        // from the cards' coin.
        let note = match self.notes {
            Some(note) => note,
            None => RandomState::new().build_hasher().finish() & 1 == 1,
        };
        if !note {
            return (false, 0, 0);
        }
        let start = Instant::now();
        let request = conversation.note_request(NOTE_MAX_TOKENS, NOTE_INSTRUCTION);
        let reply = summarizer.summarize(&request);
        let note_ms = start.elapsed().as_millis() as u64;
        // dsh's rejections, in dsh's order of importance: a cut reply, a tool
        // call, and no block. Each leaves the prune to go on as today.
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                eprintln!("compaction/note: the note call failed: {error}");
                return (true, 0, note_ms);
            }
        };
        if reply.stop_reason == "length" {
            eprintln!("compaction/note: the note hit the token limit");
            return (true, 0, note_ms);
        }
        if reply
            .content
            .iter()
            .any(|block| matches!(block, Block::ToolCall { .. }))
        {
            eprintln!("compaction/note: the note called a tool");
            return (true, 0, note_ms);
        }
        let mut text = String::new();
        for block in &reply.content {
            if let Block::Text(text_block) = block {
                text.push_str(text_block);
            }
        }
        let Some(lines) = split_note(&text) else {
            eprintln!("compaction/note: the reply carried no findings block");
            return (true, 0, note_ms);
        };
        let record = notebook.borrow().findings_record(&lines);
        let id = uuid_v4().unwrap_or_default();
        log.compaction_findings(&id, &record);
        (true, lines.len(), note_ms)
    }

    /// The pre-call check (requirement 5): compact when the estimate crosses
    /// the trigger. Piece 9c: the model-free rewrite pass (trim, then mask)
    /// prices out first — when it alone lands the estimate at or below
    /// [`PRUNE_ALONE_SHARE`] of the trigger, the plan applies and no summary
    /// is asked for. The
    /// 2026-12-23 audit decides the summary request's shape from the estimate
    /// ([`fits_whole`]): when the whole conversation plus the summary's
    /// minimum room fits the window, the plan does NOT land first and the summary
    /// continues the last routed request (the whole conversation, then the
    /// instruction), so the provider's KV cache is reused; the plan lands
    /// only if the summary fails. When it does not fit, the plan lands first
    /// and the summary stops at the range end, as before. Returns `Err` when
    /// the loop must stop — the next request cannot fit the window and
    /// nothing could shrink it.
    ///
    /// `user_ledger` is the session's ledger of user-typed messages
    /// (piece 9b): `Some` to write the checkpoint's verbatim block, `None`
    /// (`--no-keep-user-messages`) to leave the checkpoint as the summary
    /// alone.
    pub fn before_call(
        &mut self,
        conversation: &mut Conversation,
        summarizer: &mut dyn Summarizer,
        log: &mut impl SessionLog,
        turn: u64,
        user_ledger: Option<&mut UserLedger>,
    ) -> Result<(), String> {
        // Per call: the loop reads [`Compactor::conversation_changed`] right
        // after this returns.
        self.changed = false;
        // The first check (2026-12-31): a session without a priced basis —
        // a reopened one, or a turn whose compactor just took the session's
        // last basis — prices by the byte fallback; the automatic path used
        // to wait for the first response, and the first request of a turn
        // went out uncompacted. Once a response is priced, `estimate` takes
        // over and the fallback is out of the path.
        let estimate = match self.estimate(conversation) {
            Some(value) => value,
            None => conversation.messages_end() as f64 * FALLBACK_RATIO,
        };
        if estimate <= self.compact_at as f64 {
            return Ok(());
        }
        // Piece 9c: the model-free pass prices out — trim the results over
        // the prune threshold, mask the rest over the mask threshold. When
        // the rewrite alone lands the estimate at or below
        // [`PRUNE_ALONE_SHARE`] of the trigger, it applies and no summary
        // is asked for.
        let mut plan = self.rewrite_plan(conversation, estimate);
        let savings = self.prune_savings(&plan.items);
        if !plan.items.is_empty()
            && estimate - savings <= PRUNE_ALONE_SHARE * self.compact_at as f64
        {
            // The note before the prune (2026-12-27): the model writes what
            // it understood while everything is still in view. Only with the
            // notebook on, and before the plan lands — the plan was made on
            // the unchanged conversation, so its offsets stay valid.
            let (note, note_lines, note_ms) =
                self.note_before_prune(conversation, summarizer, log);
            if let Some(batch) = plan.batch.as_mut() {
                batch.note = note;
                batch.note_lines = note_lines;
                batch.note_ms = note_ms;
            }
            self.apply_prune_plan(conversation, log, &plan, estimate);
            self.changed = true;
            return Ok(());
        }
        // The 2026-12-21 audit: after a failed summary the loop retried at
        // every step above the trigger, spending minutes on summaries that
        // kept failing. Wait for the conversation to grow before asking for
        // another one, and say so when the wait holds a step. While it waits
        // no summary is asked for, so the cache prefix is not at stake and
        // the plan still lands.
        if let Some(mark) = self.failure_mark
            && estimate - mark < SUMMARY_RETRY_GROWTH_TOKENS
        {
            if !plan.items.is_empty() {
                self.apply_prune_plan(conversation, log, &plan, estimate);
                self.changed = true;
            }
            let grown = estimate - mark;
            eprintln!(
                "compaction: the last summary failed; not asking for another until the conversation grows by {:.0} more tokens (it grew {:.0} since the failure)",
                SUMMARY_RETRY_GROWTH_TOKENS - grown,
                grown
            );
            let after = self.estimate(conversation).unwrap_or(estimate);
            if after > self.window as f64 {
                let window = self.window;
                return Err(format!(
                    "the next request is estimated at {:.0} tokens, above the context window of {window}, and the summary is waiting for conversation growth",
                    after
                ));
            }
            // Requirement 6: continue without compacting; the next
            // request fits the window even if not the trigger.
            return Ok(());
        }
        // The 2026-12-23 audit: when the whole conversation plus the
        // summary's minimum room fits the window, the summary continues the last
        // routed request (the whole conversation, then the instruction), so
        // the provider's KV cache is reused. The plan does NOT land first —
        // rewriting old results would break the prefix; it lands only if the
        // summary fails, when the conversation's offsets are still valid.
        // When it does not fit, the plan lands first and the summary stops at
        // the range end, as before.
        let whole = fits_whole(estimate, self.window);
        if !whole && !plan.items.is_empty() {
            self.apply_prune_plan(conversation, log, &plan, estimate);
            self.changed = true;
        }
        match self.compact(conversation, summarizer, log, turn, user_ledger, whole) {
            CompactOutcome::Done => {
                self.failure_mark = None;
                let after = self.estimate(conversation).unwrap_or(estimate);
                // 2026-12-31: the checkpoint spliced but the estimate is
                // still over the trigger — the largest tool result is the
                // newest one, inside the tail: shorten it.
                let after = if after > self.compact_at as f64 {
                    self.shorten_to_trigger(conversation, log, after)
                } else {
                    after
                };
                eprintln!(
                    "compaction: checkpoint spliced; estimate {:.0} -> {:.0} tokens",
                    estimate, after
                );
                Ok(())
            }
            CompactOutcome::EmptyRange => {
                // 2026-12-31: the tail kept everything, so the summary had
                // no range and the estimate stands over the trigger: the
                // largest tool results — the newest included — shorten.
                let estimate = if estimate > self.compact_at as f64 {
                    self.shorten_to_trigger(conversation, log, estimate)
                } else {
                    estimate
                };
                if estimate > self.window as f64 {
                    let window = self.window;
                    Err(format!(
                        "the next request is estimated at {:.0} tokens, above the context window of {window}, and nothing could be compacted",
                        estimate
                    ))
                } else {
                    // Requirement 6: continue without compacting; the next
                    // request fits the window even if not the trigger.
                    Ok(())
                }
            }
            CompactOutcome::Failed(rejection) => {
                // The 2026-12-21 audit: mark the conversation's size at the
                // failure so the next call above the trigger waits for growth
                // before asking for another summary.
                self.failure_mark = Some(estimate);
                // When the summary ran on the whole conversation the plan did
                // not land first. The conversation has not changed, so the
                // plan's offsets are still valid: land it now, then price the
                // conversation as it stands and decide between continuing and
                // the window error. When the summary stopped at the range end
                // the plan already landed before the call.
                if whole && !plan.items.is_empty() {
                    self.apply_prune_plan(conversation, log, &plan, estimate);
                    self.changed = true;
                }
                let after = self.estimate(conversation).unwrap_or(estimate);
                // 2026-12-31: the summary failed and the estimate is still
                // over the trigger: the largest tool results — the newest
                // included — shorten before the window check.
                let after = if after > self.compact_at as f64 {
                    self.shorten_to_trigger(conversation, log, after)
                } else {
                    after
                };
                if after > self.window as f64 {
                    let window = self.window;
                    Err(format!(
                        "the next request is estimated at {:.0} tokens, above the context window of {window}, and compaction could not shrink it ({rejection})",
                        after
                    ))
                } else {
                    // Requirement 6: continue without compacting; the next
                    // request fits the window even if not the trigger.
                    Ok(())
                }
            }
        }
    }

    /// The server rejected a request for length (requirement 7): compact
    /// once, whatever the estimate. The summary splices a checkpoint — or
    /// the range was empty, or the summary failed — and the estimate still
    /// stands over the trigger: the largest tool results, the newest
    /// included (the 2026-12-31 incident: the result that overflowed sat in
    /// the retained tail the summary never reached), shorten with the
    /// plan's trim/mask, as [`Compactor::before_call`] does after its
    /// summary. Returns whether the conversation shrank by any of these
    /// ways, so the loop's one retry goes out; without a shrink the
    /// server's error ends the turn.
    pub fn compact_after_rejection(
        &mut self,
        conversation: &mut Conversation,
        summarizer: &mut dyn Summarizer,
        log: &mut impl SessionLog,
        turn: u64,
        user_ledger: Option<&mut UserLedger>,
    ) -> bool {
        // Per call: the flag reflects the last call of the two (the loop
        // also reads the returned bool, which is the same outcome). The
        // summary stops at the range end (whole = false): the server just
        // rejected a request for length, so the window is tight and the
        // prune plan lands first, as before.
        self.changed = false;
        let mut shrunk = matches!(
            self.compact(conversation, summarizer, log, turn, user_ledger, false),
            CompactOutcome::Done
        );
        // 2026-12-31: the estimate still stands over the trigger — the
        // largest tool result, the newest included, sits in the retained
        // tail: shorten it, or the one retry would carry the same request
        // the server just refused.
        let estimate = match self.estimate(conversation) {
            Some(value) => value,
            None => conversation.messages_end() as f64 * FALLBACK_RATIO,
        };
        if estimate > self.compact_at as f64 {
            let after = self.shorten_to_trigger(conversation, log, estimate);
            shrunk = shrunk || after < estimate;
        }
        shrunk
    }

    /// 2026-12-31: the estimate still over the trigger after a compaction —
    /// the biggest tool result is the newest one, inside the retained tail
    /// the summary and the rewrite plan never reach (one job output put
    /// about 107,000 tokens in the conversation and three summaries ran
    /// without making it smaller). Shorten the largest tool results — the
    /// newest included — with the plan's trim/mask, one at a time, until
    /// the estimate lands at or below the trigger or no result is left to
    /// shorten. The loop prices the savings the same way; `estimate` is
    /// returned as it stands after the last rewrite.
    fn shorten_to_trigger(
        &mut self,
        conversation: &mut Conversation,
        log: &mut impl SessionLog,
        mut estimate: f64,
    ) -> f64 {
        let ratio = self.ratio();
        while estimate > self.compact_at as f64 {
            let Some(item) = self.largest_result(conversation) else {
                break;
            };
            let old_bytes = item.end - item.start;
            let saved_bytes = old_bytes.saturating_sub(item.new_bytes);
            let index = item.index;
            let mode = item.mode.clone();
            conversation.splice(item.start, item.end, &item.message);
            let tokens = (old_bytes as f64 * ratio).round().max(0.0) as u64;
            let (head_chars, tail_chars) = match &mode {
                PruneMode::Trim => (PRUNE_HEAD_CHARS as u64, PRUNE_TAIL_CHARS as u64),
                _ => (MASK_HEAD_CHARS as u64, 0),
            };
            log.compaction_prune(
                index as u64,
                tokens,
                head_chars,
                tail_chars,
                mode.as_str(),
            );
            self.changed = true;
            estimate = match self.estimate(conversation) {
                Some(value) => value,
                None => estimate - saved_bytes as f64 * ratio,
            };
        }
        estimate
    }

    /// The largest tool result of the whole conversation — the retained
    /// tail included — that the trim/mask has not rewritten yet, as a plan
    /// item ready to splice: over [`MASK_THRESHOLD_CHARS`] characters, no
    /// prune or mask marker in it (a result already rewritten once is never
    /// rewritten again), the replacement [`cut_result`] builds for it.
    fn largest_result(&self, conversation: &mut Conversation) -> Option<PruneItem> {
        let spans = conversation.message_spans().to_vec();
        let opening = self.opening_messages.min(spans.len());
        // Copy the content first: `request` borrows the conversation mutably.
        let mut best: Option<(usize, usize, String, String)> = None;
        {
            let text = conversation.request();
            for (index, span) in spans.iter().enumerate().skip(opening) {
                if span.kind != MessageKind::ToolResult {
                    continue;
                }
                let Some((content, tool_call_id)) = result_parts(&text[span.start..span.end])
                else {
                    continue;
                };
                if content.contains(PRUNE_MARKER) || content.contains(MASK_MARKER) {
                    continue;
                }
                if char_count(&content) <= MASK_THRESHOLD_CHARS {
                    continue;
                }
                let larger = match &best {
                    Some((_, prev, _, _)) => span.end - span.start > *prev,
                    None => true,
                };
                if larger {
                    best = Some((index, span.end - span.start, content, tool_call_id));
                }
            }
        }
        let (index, _bytes, content, tool_call_id) = best?;
        let span = conversation
            .message_spans()
            .iter()
            .enumerate()
            .skip(opening)
            .find(|(i, _)| *i == index)
            .map(|(_, span)| *span)?;
        let (mode, new_content) = cut_result(&content);
        Some(PruneItem::result(index, &span, mode, new_content, tool_call_id))
    }

    /// The rewrite plan (piece 9c): the tool results after the opening
    /// messages and before the recent tail ([`Compactor::tail_start`] — the
    /// same 17% of the trigger, tool pairs kept together; the compaction
    /// range shares that function, so a rewritten result never sits in the
    /// retained tail) whose content is longer than [`MASK_THRESHOLD_CHARS`]
    /// characters, each with its replacement: over
    /// [`PRUNE_THRESHOLD_CHARS`] characters the result is trimmed
    /// ([`PruneMode::Trim`]), the rest is masked
    /// ([`PruneMode::Mask`], observation masking). A result that already
    /// carries a prune or mask marker is never rewritten again. Nothing lands
    /// here: the plan prices out before the caller decides between applying
    /// it alone and summarizing what remains.
    ///
    /// With the notebook on, [`Compactor::plan_by_use`] chooses instead.
    fn rewrite_plan(&self, conversation: &mut Conversation, estimate: f64) -> PrunePlan {
        let Some(tail_start) = self.tail_start(conversation) else {
            return PrunePlan::default();
        };
        self.rewrite_plan_at(conversation, tail_start, estimate)
    }

    /// Forget by use: only as far as the target needs, the old long thoughts
    /// first, then the results in the ledger's order.
    fn plan_by_use(
        &self,
        notebook: &Notebook,
        conversation: &mut Conversation,
        tail_start: usize,
        estimate: f64,
    ) -> PrunePlan {
        let spans = conversation.message_spans().to_vec();
        let opening = self.opening_messages.min(spans.len());
        if opening >= tail_start {
            return PrunePlan::default();
        }
        let ratio = self.ratio();
        let trigger = self.compact_at as f64;
        // The start of the last `steps` steps, a step being one reply.
        let last_steps = |steps: usize| {
            let replies = spans[opening..].iter().enumerate().rev();
            let mut replies = replies.filter(|(_, span)| matches!(span.kind, MessageKind::Assistant { .. }));
            replies.nth(steps - 1).map_or(opening, |(offset, _)| opening + offset)
        };
        // The guard: the next steps are expected to add what the last ones did.
        let grown = (conversation.messages_end() - spans[last_steps(GUARD_STEPS)].start) as f64;
        let holds = grown * ratio <= trigger * (1.0 - TARGET_SHARE);
        let share = if holds { TARGET_SHARE } else { DEEP_SHARE };
        let mut need = (estimate - share * trigger) / ratio;

        let text = conversation.request();
        let mut items = Vec::new();
        // First, the engine messages a newer one replaces (the 2026-12-25
        // audit): every notebook delivery and task-list reminder between the
        // opening and the tail but the newest of its kind in the whole
        // conversation becomes one short line, and what it frees counts toward
        // the need. The ledger knows the kind of each message from the logged
        // events, so a message the user typed is never among them, and one a
        // prune replaced is not rewritten twice. It happens only inside a
        // prune batch, never alone, so the prompt cache breaks no more often
        // than today.
        let mut notes = 0;
        for index in notebook.ledger().replaceable(opening, tail_start) {
            let span = &spans[index];
            let new_bytes = user_message(HARNESS_NOTE_LINE).len();
            need -= (span.end - span.start) as f64 - new_bytes as f64;
            items.push(PruneItem::user(index, span, HARNESS_NOTE_LINE.to_string()));
            notes += 1;
        }
        // The fold of applied edits (2026-12-26): old edit and write calls
        // that already applied leave the context, call and result together,
        // and one short note takes their place. On by default;
        // `--no-fold-edits` turns it off. A
        // step goes when it sits between the opening and the tail, is older
        // than the last [`THINKING_STEPS`] steps, all its calls are `edit` or
        // `write` that applied, and their results follow it at once.
        // Neighbouring steps that go become one range, and the whole range —
        // assistant messages and results — is replaced by one user note. A
        // failed edit is never touched. The ranges are identified first so
        // the thinking and tool-result rules never rewrite one of them.
        let mut fold_skip: HashSet<usize> = HashSet::new();
        let mut fold_ranges: Vec<FoldRange> = Vec::new();
        if self.fold_edits {
            let boundary = last_steps(THINKING_STEPS);
            let ledger = notebook.ledger();
            let mut index = opening;
            while index < tail_start {
                let calls = match spans[index].kind {
                    MessageKind::Assistant { tool_calls } => tool_calls,
                    _ => {
                        index += 1;
                        continue;
                    }
                };
                let files = if calls == 0 || index >= boundary || index + calls >= tail_start {
                    None
                } else {
                    foldable_step(ledger, index, calls)
                };
                match files {
                    Some(files) => {
                        let last = index + calls;
                        match fold_ranges.last_mut() {
                            Some(prev) if prev.last + 1 == index => {
                                prev.last = last;
                                prev.steps += 1;
                                prev.files.extend(files);
                            }
                            _ => {
                                fold_ranges.push(FoldRange { first: index, last, steps: 1, files })
                            }
                        }
                        index = last + 1;
                    }
                    None => index += 1,
                }
            }
            for range in &fold_ranges {
                fold_skip.extend(range.first..=range.last);
            }
        }
        let mut thoughts = 0;
        if !self.keep_thinking {
            let end = tail_start.min(last_steps(THINKING_STEPS));
            for (index, span) in spans.iter().enumerate().take(end).skip(opening) {
                if need <= 0.0 {
                    break;
                }
                if fold_skip.contains(&index) {
                    continue;
                }
                // Fewer bytes than the limit has characters: a short one.
                if span.thinking <= SHORT_THOUGHT_CHARS {
                    continue;
                }
                let Some(item) = shortened(index, span, &text[span.start..span.end]) else {
                    continue;
                };
                need -= (item.end - item.start) as f64 - item.new_bytes as f64;
                items.push(item);
                thoughts += 1;
            }
        }
        // After the old thoughts and before the tool results, oldest first,
        // only while the need stands: each range that can go becomes one
        // note, and the note must be smaller than what it replaces.
        let mut folded = 0;
        if self.fold_edits {
            for range in &fold_ranges {
                if need <= 0.0 {
                    break;
                }
                let note = fold_note(&range.files);
                let new_bytes = user_message(&note).len();
                let old_bytes = spans[range.last].end - spans[range.first].start;
                if new_bytes >= old_bytes {
                    continue;
                }
                need -= (old_bytes - new_bytes) as f64;
                items.push(PruneItem {
                    index: range.first,
                    end_index: range.last,
                    start: spans[range.first].start,
                    end: spans[range.last].end,
                    mode: PruneMode::Applied,
                    new_content: note.clone(),
                    message: Message::User(note),
                    new_bytes,
                });
                folded += range.steps;
            }
        }
        let mut old = Vec::new();
        if need > 0.0 {
            for (index, span) in spans.iter().enumerate().take(tail_start).skip(opening) {
                if fold_skip.contains(&index) {
                    continue;
                }
                if span.kind == MessageKind::ToolResult
                    && let Some((content, call_id)) = result_parts(&text[span.start..span.end])
                {
                    old.push(Candidate { index, call_id, content });
                }
            }
        }
        // The coin (2026-12-27): with the kind left open, every plan draws
        // one — std's random state, one bit — and the batch logs which it
        // was, so real work compares the two kinds.
        let cards = match self.cards {
            Some(cards) => cards,
            None => {
                if RandomState::new().build_hasher().finish() & 1 == 1 {
                    CardKind::UsedLines
                } else {
                    CardKind::Signatures
                }
            }
        };
        let choice = notebook.ledger().choose(old, need, cards);
        let mut results = 0;
        for (index, rewrite) in choice.rewrites {
            let span = &spans[index];
            let Some((content, call_id)) = result_parts(&text[span.start..span.end]) else {
                continue;
            };
            let (mode, content) = match rewrite {
                Rewrite::Cut => cut_result(&content),
                Rewrite::Card { content, kept } => (PruneMode::Card(kept), content),
            };
            items.push(PruneItem::result(index, span, mode, content, call_id));
            results += 1;
        }
        // Applied from the last message to the first.
        items.sort_by_key(|item| item.index);
        let batch = Batch {
            target_share: share,
            thoughts,
            results,
            notes,
            folded,
            used_let_go: choice.used_let_go,
            pinned_let_go: choice.pinned_let_go,
            cards,
            used_lines: choice.used_lines,
            used_chars: choice.used_chars,
            steps_since_last: notebook.steps_since_prune(),
            ..Batch::default()
        };
        PrunePlan { items, batch: Some(batch) }
    }

    /// The plan against a known tail: [`Compactor::rewrite_plan`] computes the
    /// tail with the basis's own ratio, [`Compactor::compact_now`] with the
    /// tail it already walked. The plan itself is the same function.
    fn rewrite_plan_at(
        &self,
        conversation: &mut Conversation,
        tail_start: usize,
        estimate: f64,
    ) -> PrunePlan {
        if let Some(notebook) = &self.notebook {
            return self.plan_by_use(&notebook.borrow(), conversation, tail_start, estimate);
        }
        let spans = conversation.message_spans().to_vec();
        let opening = self.opening_messages.min(spans.len());
        if opening >= tail_start {
            return PrunePlan::default();
        }
        // The content of a span comes from parsing its JSON slice of the
        // conversation text.
        let text = conversation.request();
        let mut plan = Vec::new();
        for (offset, span) in spans[opening..tail_start].iter().enumerate() {
            let index = opening + offset;
            if span.kind != MessageKind::ToolResult {
                continue;
            }
            let Some((content, tool_call_id)) = result_parts(&text[span.start..span.end]) else {
                continue;
            };
            // A result that already carries a prune or mask marker was
            // rewritten once; never rewrite it again.
            if content.contains(PRUNE_MARKER) || content.contains(MASK_MARKER) {
                continue;
            }
            if char_count(&content) <= MASK_THRESHOLD_CHARS {
                continue;
            }
            let (mode, new_content) = cut_result(&content);
            plan.push(PruneItem::result(index, span, mode, new_content, tool_call_id));
        }
        PrunePlan { items: plan, batch: None }
    }

    /// The tokens the plan would save (piece 9c), priced by the last
    /// request's tokens-per-byte ratio: (old bytes - new bytes) * ratio over
    /// the whole plan.
    fn prune_savings(&self, plan: &[PruneItem]) -> f64 {
        let Some(basis) = self.basis.as_ref() else {
            return 0.0;
        };
        if basis.request_bytes == 0 || basis.prompt_tokens <= 0 {
            return 0.0;
        }
        let ratio = basis.prompt_tokens as f64 / basis.request_bytes as f64;
        let old_bytes: usize = plan.iter().map(|item| item.end - item.start).sum();
        let new_bytes: usize = plan.iter().map(|item| item.new_bytes).sum();
        (old_bytes as f64 - new_bytes as f64) * ratio
    }

    /// Applies the plan (piece 9c): splices each rewritten tool result in
    /// place — from the last message to the first, so the earlier messages'
    /// offsets stay valid — and logs one `compaction/prune` event per message
    /// carrying the mode (`trim` or `mask`) and the character budgets. The
    /// log keeps the full original tool/result: dsh replaces the event,
    /// dsh-rs rewrites the message in place, and a resumed session rebuilds
    /// the rewritten content from the event's mode and budgets (a documented
    /// divergence).
    fn apply_prune_plan(
        &self,
        conversation: &mut Conversation,
        log: &mut impl SessionLog,
        plan: &PrunePlan,
        estimate_before: f64,
    ) {
        let ratio = self.ratio();
        for item in plan.items.iter().rev() {
            conversation.splice(item.start, item.end, &item.message);
            let tokens = ((item.end - item.start) as f64 * ratio).round().max(0.0) as u64;
            // The fold of applied edits (2026-12-26): the whole range leaves
            // and one user note takes its place. It is logged as a
            // `compaction/prune` with the real range and the note's text.
            if let PruneMode::Applied = item.mode {
                log.compaction_fold(
                    item.index as u64,
                    item.end_index as u64,
                    tokens,
                    &item.new_content,
                );
                continue;
            }
            let kept = match &item.mode {
                PruneMode::Card(kept) => Some(kept.as_slice()),
                PruneMode::Thinking | PruneMode::Notes => Some(&[][..]),
                PruneMode::Trim | PruneMode::Mask | PruneMode::Applied => None,
            };
            if let Some(kept) = kept {
                let mode = item.mode.as_str();
                log.compaction_rewrite(item.index as u64, tokens, mode, &item.new_content, kept);
                continue;
            }
            let (head_chars, tail_chars) = match item.mode {
                PruneMode::Trim => (PRUNE_HEAD_CHARS as u64, PRUNE_TAIL_CHARS as u64),
                _ => (MASK_HEAD_CHARS as u64, 0),
            };
            log.compaction_prune(
                item.index as u64,
                tokens,
                head_chars,
                tail_chars,
                item.mode.as_str(),
            );
        }
        let estimate_after = self.estimate(conversation).unwrap_or(estimate_before);
        let mut extras = String::new();
        if let Some(batch) = plan.batch {
            extras = format!(" and {} thought(s)", batch.thoughts);
            if batch.notes > 0 {
                extras.push_str(&format!(" and {} replaced note(s)", batch.notes));
            }
            log.compaction_batch(&Batch {
                tokens_before: estimate_before.round().max(0.0) as u64,
                tokens_after: estimate_after.round().max(0.0) as u64,
                ..batch
            });
        }
        eprintln!(
            "compaction/prune: rewrote {} tool result(s){extras}; estimate {:.0} -> {:.0} tokens",
            plan.batch.map_or(plan.items.len(), |batch| batch.results),
            estimate_before,
            estimate_after
        );
    }

    /// One compaction transaction: select the range, log
    /// `compaction/start`, ask for the summary (up to `1 + COMPACTION_RETRIES`
    /// attempts, each checked), splice the checkpoint in place, and log
    /// `compaction/summary` + `compaction/end` — or close with the failure.
    /// `whole` is the summary request's shape ([`Compactor::compact_range`]).
    fn compact(
        &mut self,
        conversation: &mut Conversation,
        summarizer: &mut dyn Summarizer,
        log: &mut impl SessionLog,
        turn: u64,
        user_ledger: Option<&mut UserLedger>,
        whole: bool,
    ) -> CompactOutcome {
        let Some(range) = self.select_range(conversation) else {
            return CompactOutcome::EmptyRange;
        };
        self.compact_range(
            conversation,
            summarizer,
            log,
            turn,
            user_ledger,
            &range,
            None,
            false,
            whole,
        )
    }

    /// One compaction transaction on a known range: log `compaction/start`,
    /// ask for the summary (up to `1 + COMPACTION_RETRIES` attempts, each
    /// checked), splice the checkpoint in place, and log `compaction/summary`
    /// and `compaction/end` — or close with the failure. The automatic path
    /// ([`Compactor::compact`]) reaches it with dsh's instruction alone;
    /// [`Compactor::compact_now`] reaches it with the text the user asked to
    /// preserve in particular appended to the instruction.
    ///
    /// `whole` decides the summary request's shape (the 2026-12-23 audit).
    /// When `false`, the request is the conversation's exact bytes up to the
    /// end of the range, then the instruction — a prefix of the last routed
    /// request up to the range end, as before. When `true`, the request is
    /// the whole conversation up to its messages end, then the instruction:
    /// the summary continues the last routed request, so the provider's KV
    /// cache is reused. The splice, the checks and the retries do not change.
    #[allow(clippy::too_many_arguments)]
    fn compact_range(
        &mut self,
        conversation: &mut Conversation,
        summarizer: &mut dyn Summarizer,
        log: &mut impl SessionLog,
        turn: u64,
        user_ledger: Option<&mut UserLedger>,
        range: &Range,
        instruction: Option<&str>,
        on_demand: bool,
        whole: bool,
    ) -> CompactOutcome {
        let Some(compaction_id) = uuid_v4() else {
            return CompactOutcome::Failed("no uuid for the compaction id".to_string());
        };
        log.compaction_start(turn, &compaction_id);
        if on_demand {
            eprintln!(
                "compaction (on demand): shadowing messages {first}..={last} ({tokens} est tokens)",
                first = range.first,
                last = range.last,
                tokens = range.tokens,
            );
        } else {
            eprintln!(
                "compaction: estimate above {trigger}, shadowing messages {first}..={last} ({tokens} est tokens)",
                trigger = self.compact_at,
                first = range.first,
                last = range.last,
                tokens = range.tokens,
            );
        }

        // The verbatim block (piece 9b): every ledger entry before the
        // replaced range's end except the first message — the protected
        // opening task, which the conversation keeps — and except the
        // entries sitting in the retained tail, which stay as they are.
        // Entries shadowed by earlier compactions are in the ledger too,
        // so they reappear here even though their messages are gone.
        let block = match user_ledger.as_deref() {
            Some(ledger) => {
                let spans = conversation.message_spans()[range.last + 1..].to_vec();
                let text = conversation.request();
                let tail_user_messages: Vec<&str> = spans
                    .iter()
                    .filter(|span| span.kind == MessageKind::User)
                    .map(|span| &text[span.start..span.end])
                    .collect();
                let in_tail = ledger.entries_in_tail(&tail_user_messages);
                let entries = ledger.entries();
                // The block holds every entry after the first (the task,
                // which the conversation keeps) up to the last entry that
                // is not in the retained tail: entries[1..len - in_tail].
                let keep = entries.len().saturating_sub(in_tail);
                if keep <= 1 {
                    String::new()
                } else {
                    user_messages_block(&entries[1..keep])
                }
            }
            None => String::new(),
        };

        // The summary request, in the shape `whole` picked (the 2026-12-23
        // audit). The instruction is dsh's, byte-identical when the user gave
        // no text; with text, the text the user asked to preserve in
        // particular goes at the end of it — the constant ends with a line
        // break, so the text starts on its own.
        //
        // - whole = false: the conversation's exact bytes up to the end of
        //   the range, then the instruction as the final user message, then
        //   the same tail with the summary's token cap.
        // - whole = true: the whole conversation up to its messages end, then
        //   the instruction — the summary continues the last routed request,
        //   so the provider's KV cache is reused instead of re-reading the
        //   conversation. The instruction carries the tail line
        //   ([`whole_tail_line`]) telling the model the last messages stay in
        //   the conversation, so it summarizes what comes before them.
        // With the notebook on, the findings section follows dsh's text in
        // both shapes; without it the instruction keeps its bytes.
        let findings_section = match self.notebook {
            Some(_) => FINDINGS_INSTRUCTION,
            None => "",
        };
        let preserve = match instruction.map(str::trim) {
            Some(text) if !text.is_empty() => {
                format!("The user asked to preserve in particular: {text}")
            }
            _ => String::new(),
        };
        let request = if whole {
            let n = conversation
                .message_spans()
                .len()
                .saturating_sub(range.last + 1);
            let owned_text = format!(
                "{COMPACTION_INSTRUCTION}{findings_section}{}{preserve}",
                whole_tail_line(n)
            );
            let messages_end = conversation.messages_end();
            conversation.summary_request(messages_end, SUMMARY_MAX_TOKENS, &owned_text)
        } else {
            let owned_text = format!("{COMPACTION_INSTRUCTION}{findings_section}{preserve}");
            conversation.summary_request(
                range.end_offset,
                SUMMARY_MAX_TOKENS,
                &owned_text,
            )
        };

        let mut rejection = String::new();
        // The attempts really made, for the failure line: a stop or a
        // token-limit cut ends the attempts before the last one.
        let mut attempts = 0u32;
        for _attempt in 0..=COMPACTION_RETRIES {
            attempts += 1;
            let reply = match summarizer.summarize(&request) {
                Ok(reply) => reply,
                Err(error) => {
                    rejection = format!("the summarization call failed: {error}");
                    // A stop cut the call: the retry would only be stopped
                    // again, so the attempts end here.
                    if summarizer.interrupted() {
                        break;
                    }
                    continue;
                }
            };
            // dsh's rejections, in dsh's order of importance: a reply cut by
            // the token limit is an incomplete checkpoint — asking again
            // only produces the same cut reply, so the attempts end here; a
            // tool call is not checkpoint text; the text must be there; and
            // the framed checkpoint must be smaller than what it replaces.
            if reply.stop_reason == "length" {
                rejection = "the summary hit the token limit".to_string();
                break;
            }
            if reply
                .content
                .iter()
                .any(|block| matches!(block, Block::ToolCall { .. }))
            {
                rejection = "the summary called a tool".to_string();
                continue;
            }
            let mut summary = String::new();
            for block in &reply.content {
                if let Block::Text(text) = block {
                    summary.push_str(text);
                }
            }
            if summary.trim().is_empty() {
                rejection = "summarization produced no text summary content".to_string();
                continue;
            }
            // The findings leave the summary: the notebook delivers them, and
            // no text goes to the model twice. A missing or broken block
            // leaves the summary as it came.
            let mut findings = Vec::new();
            if self.notebook.is_some()
                && let Some((rest, lines)) = split_findings(&summary)
            {
                summary = rest;
                findings = lines;
            }
            // dsh's framing: preamble, open tag, the summary, close tag —
            // one user message, spliced in place. Piece 9b: the verbatim
            // user-messages block follows the close tag, written by
            // dsh-rs, not the model.
            let mut checkpoint_text =
                format!("{CHECKPOINT_PREAMBLE}\n\n{SUMMARY_OPEN_TAG}{summary}{SUMMARY_CLOSE_TAG}");
            if !block.is_empty() {
                checkpoint_text.push_str("\n\n");
                checkpoint_text.push_str(&block);
            }
            let checkpoint_bytes = checkpoint_message_len(&checkpoint_text);
            if checkpoint_bytes >= range.bytes {
                rejection = format!(
                    "the summary was not smaller than the range it replaces ({checkpoint_bytes} >= {} bytes)",
                    range.bytes
                );
                continue;
            }
            conversation.splice(
                range.start_offset,
                range.end_offset,
                &Message::User(checkpoint_text),
            );
            if let Some(notebook) = &self.notebook
                && !findings.is_empty()
            {
                let record = notebook.borrow().findings_record(&findings);
                log.compaction_findings(&compaction_id, &record);
            }
            log.compaction_summary(
                &compaction_id,
                &summary,
                range.first as u64,
                range.last as u64,
                range.tokens,
                SUMMARY_MAX_TOKENS as u64,
                &reply.usage,
                &block,
            );
            log.compaction_end(turn, &compaction_id);
            self.changed = true;
            return CompactOutcome::Done;
        }
        log.compaction_end_error(turn, &compaction_id, &rejection);
        eprintln!("compaction: failed after {attempts} attempts: {rejection}");
        CompactOutcome::Failed(rejection)
    }

    /// The index where the retained tail starts (piece 9, design step 3):
    /// walk back from the last message until the accumulated estimate
    /// reaches the tail budget — 17% of the trigger — then move back over
    /// tool results so an assistant message and all its tool results stay on
    /// the same side. `None` when everything after the opening fits the tail,
    /// or when rounding lands on the opening. The compaction range and the
    /// piece 9c prune plan share it, so a pruned result never sits in the
    /// retained tail.
    fn tail_start(&self, conversation: &Conversation) -> Option<usize> {
        // The walk prices by the basis's own ratio; without a usable basis
        // (a reopened session's first check, 2026-12-31) the fallback ratio
        // prices it, the way [`Compactor::compact_now`] does.
        self.tail_start_at(conversation, self.ratio())
    }

    /// The tail walk, priced by any ratio: [`Compactor::tail_start`] calls it
    /// with the basis's own ratio (the automatic path),
    /// [`Compactor::compact_now`] with [`Compactor::ratio`] — possibly the
    /// fallback ratio of a session whose basis is still empty. The rest of
    /// the walk is the same function for both.
    fn tail_start_at(&self, conversation: &Conversation, ratio: f64) -> Option<usize> {
        let spans = conversation.message_spans();
        let opening = self.opening_messages.min(spans.len());
        // Walk back from the last message until the accumulated estimate
        // reaches the tail budget; that message anchors the tail.
        let tail_budget = (self.compact_at as f64 * TAIL_RATIO).ceil();
        let mut tail_start = spans.len();
        let mut accumulated = 0.0f64;
        while tail_start > opening {
            let span = spans[tail_start - 1];
            accumulated += (span.end - span.start) as f64 * ratio;
            tail_start -= 1;
            if accumulated >= tail_budget {
                break;
            }
        }
        if tail_start <= opening {
            // Everything after the opening fits the tail: nothing to compact.
            return None;
        }
        // Round to tool-pair boundaries: the tail never starts on a tool
        // result whose assistant message is on the other side.
        while tail_start > opening && spans[tail_start].kind == MessageKind::ToolResult {
            tail_start -= 1;
        }
        if tail_start <= opening {
            return None;
        }
        Some(tail_start)
    }

    /// The compacted range (piece 9, design step 3): everything between the
    /// opening messages and the recent tail ([`Compactor::tail_start`]),
    /// priced by the estimate. `None` when nothing can be compacted.
    fn select_range(&self, conversation: &Conversation) -> Option<Range> {
        let tail_start = self.tail_start(conversation)?;
        self.range_at(conversation, tail_start, self.ratio())
    }

    /// The range between the opening and `tail_start`, priced by any ratio:
    /// [`Compactor::select_range`] calls it with the basis's own ratio,
    /// [`Compactor::compact_now`] with [`Compactor::ratio`].
    fn range_at(&self, conversation: &Conversation, tail_start: usize, ratio: f64) -> Option<Range> {
        let spans = conversation.message_spans();
        let first = self.opening_messages.min(spans.len());
        let last = tail_start - 1;
        let start_offset = spans[first].start;
        let end_offset = spans[last].end;
        let bytes = end_offset - start_offset;
        let tokens = (bytes as f64 * ratio).round().max(0.0) as u64;
        Some(Range {
            first,
            last,
            start_offset,
            end_offset,
            bytes,
            tokens,
        })
    }

    /// Whether the range holds only earlier checkpoint message(s) — the
    /// summaries an earlier compaction already condensed — and no newer
    /// message. The notebook message a compaction left behind is not a newer
    /// one: the engine keeps its content and writes it again. A checkpoint is the user message an earlier compaction spliced
    /// in: its content opens with [`CHECKPOINT_PREAMBLE`]. The content of each
    /// span is read from its JSON slice of the request text, the same way the
    /// rewrite plan reads it; a span whose content cannot be read does not
    /// count as a checkpoint, so an unreadable range is never treated as "only
    /// a summary".
    fn range_holds_only_checkpoints(
        &self,
        conversation: &mut Conversation,
        range: &Range,
    ) -> bool {
        if range.first > range.last {
            return false;
        }
        // Copy the spans first: `request` borrows the conversation mutably.
        let spans = conversation.message_spans().to_vec();
        let text = conversation.request();
        spans[range.first..=range.last].iter().all(|span| {
            serde_json::from_str::<Value>(&text[span.start..span.end])
                .ok()
                .and_then(|value| {
                    value
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .is_some_and(|content| {
                    content.starts_with(CHECKPOINT_PREAMBLE) || content.starts_with(NOTEBOOK_HEAD)
                })
        })
    }
}

/// Whether an error names the context window as the reason a request was
/// rejected (requirement 7). dsh classifies provider wording in
/// packages/llm/llm/src/error.ts; this covers the same phrases in the forms
/// an OpenAI-compatible server uses — Basalt answers "request exceeds the
/// context window".
pub fn is_length_rejection(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    let names_context = lower.contains("context window")
        || lower.contains("context length")
        || lower.contains("context_window")
        || lower.contains("context-length")
        || lower.contains("contextlength");
    let exceeded = lower.contains("exceed")
        || lower.contains("overflow")
        || lower.contains("too large")
        || lower.contains("too long")
        || lower.contains("limit exceeded");
    (names_context && exceeded)
        || lower.contains("maximum context length")
        || lower.contains("max context length")
}

/// The prompt token count a length rejection names (the 2026-12-31
/// incident): the engine's refusal carries "prompt (N tokens)" — the real
/// size of the request the byte fallback underpriced. `None` when the text
/// carries no number, and the window stands in for the size.
pub fn rejection_prompt_tokens(error: &str) -> Option<i64> {
    let (_, rest) = error.split_once("prompt (")?;
    let end = rest.find(')')?;
    rest[..end].rsplit_once(' ')?.0.parse().ok()
}

/// One integer field of a usage object; missing or null counts as 0, as
/// [`crate::live::usage_field`] does for the totals.
fn usage_field(usage: &Value, key: &str) -> i64 {
    usage.get(key).and_then(|v| v.as_i64()).unwrap_or(0)
}

/// The exact byte length the checkpoint's user message adds to the request:
/// the same shape [`crate::conversation`] writes for a user message.
fn checkpoint_message_len(content: &str) -> usize {
    user_message(content).len()
}

/// The bytes [`crate::conversation`] writes for a user message.
fn user_message(content: &str) -> String {
    format!("{{\"role\":\"user\",\"content\":{}}}", json_string(content))
}

/// The content and the call id of one serialized tool result.
fn result_parts(message: &str) -> Option<(String, String)> {
    let value: Value = serde_json::from_str(message).ok()?;
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    Some((text("content")?, text("tool_call_id")?))
}

/// The file each call of the step at `index` changed, when every call is an
/// `edit` or `write` that applied (the fold of applied edits, 2026-12-26). The
/// step's `calls` results follow the assistant message at once, at `index + 1`
/// through `index + calls`; the ledger learned each applied call by its id.
/// `None` when any call is something else or did not apply.
fn foldable_step(ledger: &Ledger, index: usize, calls: usize) -> Option<Vec<(String, &'static str)>> {
    let mut files = Vec::with_capacity(calls);
    for offset in 1..=calls {
        let (path, tool) = ledger.applied(index + offset)?;
        let tool: &'static str = if tool == "write" { "write" } else { "edit" };
        files.push((path.to_string(), tool));
    }
    Some(files)
}

/// The one short note that takes the place of a folded range (2026-12-26):
/// one entry per file, in the order the calls first changed it, each counted
/// with the tool's name.
fn fold_note(files: &[(String, &'static str)]) -> String {
    // One entry per file, kept in the order the calls first changed it.
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, (usize, bool)> = HashMap::new();
    for (path, tool) in files {
        if !counts.contains_key(path) {
            order.push(path.clone());
            counts.insert(path.clone(), (0, true));
        }
        let entry = counts.get_mut(path).expect("the file was just counted");
        entry.0 += 1;
        if *tool != "write" {
            entry.1 = false;
        }
    }
    let parts = order
        .iter()
        .map(|path| {
            let (count, all_write) = counts.get(path).expect("the file was just counted");
            let name = match (*count, *all_write) {
                (1, true) => "write",
                (1, false) => "edit",
                (_, true) => "writes",
                (_, false) => "edits",
            };
            format!("{path} ({count} {name})")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{FOLD_NOTE_START} {parts}. The files on disk have these changes; read a file if you need its text.\n</system-reminder>"
    )
}

/// A result cut by its size: trimmed or masked.
fn cut_result(content: &str) -> (PruneMode, String) {
    let trim = char_count(content) > PRUNE_THRESHOLD_CHARS;
    (if trim { PruneMode::Trim } else { PruneMode::Mask }, crate::forget::cut_text(content))
}

/// One serialized reply with its long thought shortened; `None` when the
/// thought is short. The text and the tool calls keep their bytes: they are
/// read back and written by the same function.
fn shortened(index: usize, span: &MessageSpan, message: &str) -> Option<PruneItem> {
    let value: Value = serde_json::from_str(message).ok()?;
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    let thought = text(&value, "reasoning_content")?;
    if char_count(&thought) <= SHORT_THOUGHT_CHARS {
        return None;
    }
    let calls = value.get("tool_calls").and_then(Value::as_array).into_iter().flatten();
    let tool_calls = calls
        .map(|call| {
            let function = call.get("function")?;
            Some(ToolCall {
                id: text(call, "id")?,
                name: text(function, "name")?,
                arguments: text(function, "arguments")?,
            })
        })
        .collect::<Option<Vec<ToolCall>>>()?;
    let new_content = shorten_thought(&thought);
    let old_bytes = json_string(&thought).len();
    Some(PruneItem {
        index,
        end_index: index,
        start: span.start,
        end: span.end,
        mode: PruneMode::Thinking,
        new_bytes: span.end - span.start - old_bytes + json_string(&new_content).len(),
        message: Message::Assistant {
            content: text(&value, "content"),
            reasoning_content: new_content.clone(),
            tool_calls,
        },
        new_content,
    })
}

/// The exact byte length a pruned tool result's message adds to the request:
/// the same shape [`crate::conversation`] writes for a tool result (piece
/// 9c prices the plan's savings with it).
fn tool_result_message_len(content: &str, tool_call_id: &str) -> usize {
    let mut out = String::from("{\"role\":\"tool\",\"content\":");
    out.push_str(&json_string(content));
    out.push_str(",\"tool_call_id\":");
    out.push_str(&json_string(tool_call_id));
    out.push('}');
    out.len()
}

/// Whether a whole-conversation summary fits the window (the 2026-12-23
/// audit): the estimate plus the summary's minimum room ([`SUMMARY_MIN_ROOM`])
/// must stay inside the context window — the real one, the engine's (2026-12-29)
/// — so the summary request — the whole conversation, then the instruction,
/// then the tail with the cap — cannot overflow it. When it fits, the summary
/// continues the last routed request and the provider's KV cache is reused;
/// when it does not, the summary stops at the range end and the prune plan
/// lands first, as before.
fn fits_whole(estimate: f64, window: u64) -> bool {
    estimate + SUMMARY_MIN_ROOM as f64 <= window as f64
}

/// The tail line of the whole-conversation summary instruction: the last `n`
/// messages stay in the conversation word for word after the checkpoint, so
/// the model summarizes what comes before them and does not repeat them.
fn whole_tail_line(n: usize) -> String {
    format!(
        "- The last {n} messages before this one stay in the conversation word for word after your checkpoint. Summarize what comes before them and do not repeat them.\n"
    )
}
