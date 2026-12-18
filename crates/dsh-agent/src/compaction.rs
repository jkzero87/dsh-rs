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
//! The summarization request is a genuine prefix of the last routed request
//! — the conversation's exact bytes up to the end of the range, then dsh's
//! instruction as the final user message, then the same tail with the
//! summary's token cap — so the provider's KV cache is reused. A summary is
//! rejected when it is empty, calls a tool, hits the token limit, or is not
//! smaller than the range it replaces; up to `compactionRetries` further
//! attempts follow. If all fail the run continues without compacting, and
//! stops with a clear error only when the next request cannot fit the
//! window. A server rejection for length compacts once and retries once.
//!
//! The three session-log events (`compaction/start`, `compaction/summary`,
//! `compaction/end`) use the dsh-protocol types unchanged. Two divergences
//! from dsh, both documented: `shadowedRange`/`shadowedSeqs` carry the
//! conversation's message indices (dsh carries session seqs), and the summary
//! event omits `rawOutput`, `llmStreamCall`, `provider` and `diagnostics`
//! (dsh-rs has no source for them).

use dsh_llm::{Block, Turn};
use serde_json::Value;

use crate::agent_loop::SessionLog;
use crate::conversation::{Conversation, MessageKind};
use crate::session_log::uuid_v4;
use crate::{Message, json_string};

/// The model's context window, as the preset and Basalt configure it.
pub const CONTEXT_WINDOW: u64 = 131_072;
/// Tokens held back for the answer (the preset's `outputReserveTokens`).
pub const OUTPUT_RESERVE_TOKENS: u64 = 2_048;
/// The safety margin (the preset's `safetyMarginTokens`).
pub const SAFETY_MARGIN_TOKENS: u64 = 21_504;
/// The default trigger: `window - outputReserve - safetyMargin` — 107,520,
/// the preset's threshold for the standard-light row.
pub const DEFAULT_COMPACT_AT: u64 =
    CONTEXT_WINDOW - OUTPUT_RESERVE_TOKENS - SAFETY_MARGIN_TOKENS;
/// The retained recent tail is this fraction of the trigger.
const TAIL_RATIO: f64 = 0.17;
/// The summary request's `max_completion_tokens` (the preset's `maxTokens`).
pub const SUMMARY_MAX_TOKENS: u32 = 8_192;
/// Summary attempts after the first (the preset's `compactionRetries`).
pub const COMPACTION_RETRIES: u32 = 2;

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

/// The summarization side of the loop: one checkpoint call per request,
/// through the same channel the main model calls use.
pub trait Summarizer {
    fn summarize(&mut self, request: &str) -> Result<Turn, String>;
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

/// The estimate basis: the last response's usage and the request it
/// answered. `None` until the first response.
struct Basis {
    /// The full request's byte length, tail included.
    request_bytes: usize,
    /// Where the messages ended when that request went out.
    messages_end: usize,
    /// `inputTokens` + `cacheReadTokens` of that response.
    prompt_tokens: i64,
    /// `outputTokens` of that response.
    completion_tokens: i64,
}

/// The compaction state of one loop: the trigger, the protected opening
/// messages, and the estimate basis. One per prompt (`serve`) or per run
/// (`exec`); `LocalTools`' read-before-edit state is untouched by
/// compaction, as dsh's is.
pub struct Compactor {
    /// The trigger: compact before a call whose next request is estimated
    /// above this many tokens.
    pub compact_at: u64,
    /// The conversation's opening user messages (task, instructions when
    /// any, runtime context, time line): never compacted.
    opening_messages: usize,
    basis: Option<Basis>,
}

impl Compactor {
    pub fn new(opening_messages: usize, compact_at: u64) -> Self {
        Compactor {
            compact_at,
            opening_messages,
            basis: None,
        }
    }

    /// Records the estimate basis after one model response (piece 9): the
    /// request's bytes and the messages offset it was built from, priced by
    /// the response's usage.
    pub fn on_response(&mut self, request_bytes: usize, messages_end: usize, usage: &Value) {
        self.basis = Some(Basis {
            request_bytes,
            messages_end,
            prompt_tokens: usage_field(usage, "inputTokens") + usage_field(usage, "cacheReadTokens"),
            completion_tokens: usage_field(usage, "outputTokens"),
        });
    }

    /// The estimated tokens of the next request, or `None` before the first
    /// response (and while the basis is degenerate).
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

    /// The pre-call check (requirement 5): compact when the estimate crosses
    /// the trigger. Returns `Err` when the loop must stop — the next request
    /// cannot fit the window and nothing could be compacted.
    pub fn before_call(
        &mut self,
        conversation: &mut Conversation,
        summarizer: &mut dyn Summarizer,
        log: &mut impl SessionLog,
        turn: u64,
    ) -> Result<(), String> {
        let Some(estimate) = self.estimate(conversation) else {
            return Ok(());
        };
        if estimate <= self.compact_at as f64 {
            return Ok(());
        }
        match self.compact(conversation, summarizer, log, turn) {
            CompactOutcome::Done => {
                let after = self.estimate(conversation).unwrap_or(estimate);
                eprintln!(
                    "compaction: checkpoint spliced; estimate {:.0} -> {:.0} tokens",
                    estimate, after
                );
                Ok(())
            }
            CompactOutcome::EmptyRange => {
                if estimate > CONTEXT_WINDOW as f64 {
                    Err(format!(
                        "the next request is estimated at {:.0} tokens, above the context window of {CONTEXT_WINDOW}, and nothing could be compacted",
                        estimate
                    ))
                } else {
                    // Requirement 6: continue without compacting; the next
                    // request fits the window even if not the trigger.
                    Ok(())
                }
            }
            CompactOutcome::Failed(rejection) => {
                if estimate > CONTEXT_WINDOW as f64 {
                    Err(format!(
                        "the next request is estimated at {:.0} tokens, above the context window of {CONTEXT_WINDOW}, and compaction could not shrink it ({rejection})",
                        estimate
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
    /// once, whatever the estimate. Returns whether the conversation shrank.
    pub fn compact_after_rejection(
        &mut self,
        conversation: &mut Conversation,
        summarizer: &mut dyn Summarizer,
        log: &mut impl SessionLog,
        turn: u64,
    ) -> bool {
        matches!(
            self.compact(conversation, summarizer, log, turn),
            CompactOutcome::Done
        )
    }

    /// One compaction transaction: select the range, log
    /// `compaction/start`, ask for the summary (up to `1 + COMPACTION_RETRIES`
    /// attempts, each checked), splice the checkpoint in place, and log
    /// `compaction/summary` + `compaction/end` — or close with the failure.
    fn compact(
        &mut self,
        conversation: &mut Conversation,
        summarizer: &mut dyn Summarizer,
        log: &mut impl SessionLog,
        turn: u64,
    ) -> CompactOutcome {
        let Some(range) = self.select_range(conversation) else {
            return CompactOutcome::EmptyRange;
        };
        let Some(compaction_id) = uuid_v4() else {
            return CompactOutcome::Failed("no uuid for the compaction id".to_string());
        };
        log.compaction_start(turn, &compaction_id);
        eprintln!(
            "compaction: estimate above {trigger}, shadowing messages {first}..={last} ({tokens} est tokens)",
            trigger = self.compact_at,
            first = range.first,
            last = range.last,
            tokens = range.tokens,
        );

        // The summary request: the conversation's exact bytes up to the end
        // of the range, dsh's instruction as the final user message, and the
        // same tail with the summary's token cap.
        let request = conversation.summary_request(
            range.end_offset,
            SUMMARY_MAX_TOKENS,
            COMPACTION_INSTRUCTION,
        );

        let mut rejection = String::new();
        for _attempt in 0..=COMPACTION_RETRIES {
            let reply = match summarizer.summarize(&request) {
                Ok(reply) => reply,
                Err(error) => {
                    rejection = format!("the summarization call failed: {error}");
                    continue;
                }
            };
            // dsh's rejections, in dsh's order of importance: a reply cut by
            // the token limit is an incomplete checkpoint; a tool call is not
            // checkpoint text; the text must be there; and the framed
            // checkpoint must be smaller than what it replaces.
            if reply.stop_reason == "length" {
                rejection = "the summary hit the token limit".to_string();
                continue;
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
            // dsh's framing: preamble, open tag, the summary, close tag —
            // one user message, spliced in place.
            let checkpoint_text =
                format!("{CHECKPOINT_PREAMBLE}\n\n{SUMMARY_OPEN_TAG}{summary}{SUMMARY_CLOSE_TAG}");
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
            log.compaction_summary(
                &compaction_id,
                &summary,
                range.first as u64,
                range.last as u64,
                range.tokens,
                SUMMARY_MAX_TOKENS as u64,
                &reply.usage,
            );
            log.compaction_end(turn, &compaction_id);
            return CompactOutcome::Done;
        }
        log.compaction_end_error(turn, &compaction_id, &rejection);
        eprintln!("compaction: failed after {} attempts: {rejection}", COMPACTION_RETRIES + 1);
        CompactOutcome::Failed(rejection)
    }

    /// The compacted range (piece 9, design step 3): everything between the
    /// opening messages and the recent tail. The tail budget is 17% of the
    /// trigger, priced by the estimate; the tail then moves back while it
    /// would start on a tool result, so an assistant message and all its
    /// tool results stay on the same side. `None` when nothing can be
    /// compacted.
    fn select_range(&self, conversation: &Conversation) -> Option<Range> {
        let basis = self.basis.as_ref()?;
        if basis.request_bytes == 0 || basis.prompt_tokens <= 0 {
            return None;
        }
        let ratio = basis.prompt_tokens as f64 / basis.request_bytes as f64;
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
        let first = opening;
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

/// One integer field of a usage object; missing or null counts as 0, as
/// [`crate::live::usage_field`] does for the totals.
fn usage_field(usage: &Value, key: &str) -> i64 {
    usage.get(key).and_then(|v| v.as_i64()).unwrap_or(0)
}

/// The exact byte length the checkpoint's user message adds to the request:
/// the same shape [`crate::conversation`] writes for a user message.
fn checkpoint_message_len(content: &str) -> usize {
    let mut out = String::from("{\"role\":\"user\",\"content\":");
    out.push_str(&json_string(content));
    out.push('}');
    out.len()
}
