# Chapter 4 — Compaction

Sources read for this chapter: `crates/dsh-agent/src/compaction.rs` (2124 lines)
and `crates/dsh-agent/src/forget.rs` (1224 lines), read on 2026-12-31.

## What this part is for

- A conversation grows message by message; a model has a context window, a maximum size of request it can take.
- Compaction frees context before the window is full: it replaces old messages with one checkpoint, a short user message that says what happened.
- Before paying for a summary call, a cheaper pass rewrites old tool results in place: trims, masks, shortens thoughts, folds applied edits.
- What must never be lost: the opening messages (task, instructions), the recent tail, and every message the user typed — kept word for word in a ledger.
- Two files: `compaction.rs` holds the whole mechanism; `forget.rs` holds the ledger that decides which old results may go and what replaces them.

## The big picture

Words used below, each explained here once:

- **token**: the unit a model counts text in; roughly three quarters of an English word.
- **trigger**: the estimated-token size of the next request at which compaction starts.
- **opening messages**: the first user messages (task, agent instructions, runtime context, time line). Never compacted.
- **tail**: the most recent messages kept as they are; everything else is a candidate to shrink.
- **checkpoint**: the one user message that replaces the compacted range.
- **prune**: rewriting an old message in place without asking the model (trim, mask, card, shorten, fold).

```
  conversation:  [ opening ] [ old middle ............ ] [ recent tail ]
                              ^                        ^
                              range to shrink          tail_start (17%
                                                       of the trigger)

  step 1  estimate the next request's tokens from the last response
  step 2  above the trigger?  no -> do nothing
  step 3  rewrite plan: prune old tool results / thoughts / notes (no model)
          plan alone lands at or below 0.8 x trigger?  yes -> done, no summary
  step 4  summary request (model): conversation bytes + the instruction
  step 5  checks on the reply; splice the checkpoint in place
  step 6  log the events; the loop continues

  failure of the summary -> mark the size, wait for growth, continue
                            if the next request still fits the window
```

The compactor never touches the conversation by itself: the agent loop asks
it before every model call (`before_call`, agent_loop.rs:800), after a
length rejection (`compact_after_rejection`, agent_loop.rs:864), and once
after each response (`on_response`, agent_loop.rs:919).

## How it works step by step

The automatic path is `Compactor::before_call` (compaction.rs:1046). It runs
before every model call. The steps below are in call order.

1. **Estimate the next request.** `Compactor::estimate` (compaction.rs:800)
   has no tokenizer. It prices from the **basis**: the last model response's
   usage — `prompt_tokens` (`inputTokens` + `cacheReadTokens`) and
   `completion_tokens` (`outputTokens`) — plus the bytes pushed into the
   conversation since that response, at the last request's tokens-per-byte
   ratio. Before the first response there is no basis, so `before_call`
   returns and does nothing: the trigger waits for the first response.

2. **Compare with the trigger.** If the estimate is at or below
   `compact_at`, nothing happens. The trigger itself is
   `effective_compact_at` (compaction.rs:129): `--compact-at` when given;
   else 82 percent of the window when the engine listed a window smaller
   than 131,072; else window minus the output reserve (2,048) and the safety
   margin (21,504) — 107,520 by default.

3. **Price out a rewrite plan, no model.** `rewrite_plan`
   (compaction.rs:1222) builds a plan of messages to shrink between the
   opening and the tail. Without the notebook it is simple: every tool
   result over 600 characters is cut — over 8,192 characters **trimmed**
   (first 4,096 and last 1,024 characters kept, a marker between), the rest
   **masked** (first 300 characters kept, a marker that says the output was
   masked and the command can be run again). Results that already carry a
   marker are never rewritten twice. With the notebook on,
   `plan_by_use` (compaction.rs:1231) chooses instead — see the next section.

4. **The plan may land alone.** `prune_savings` (compaction.rs:1484) prices
   the plan in tokens. If estimate minus savings is at or below
   `PRUNE_ALONE_SHARE` (0.8) of the trigger, the plan applies, no summary is
   asked for, and the call is done. The 2026-12-25 audit set 0.8 (was 0.9):
   a prune that lands too high leaves less to free to the next one.

5. **The failure mark.** If the last summary failed, `before_call` does not
   ask for another right away (2026-12-21 audit: three summaries in a row
   failed, each spending 1.3–2.5 minutes). The conversation must first grow
   by `SUMMARY_RETRY_GROWTH_TOKENS` (8,192) estimated tokens since the
   failure. While the wait holds, any plan still lands, and the loop
   continues without compacting — unless the estimate is above the whole
   window, which is a hard error.

6. **Decide the summary's shape.** `fits_whole` (compaction.rs:2113): when
   the estimate plus the summary's minimum room (`SUMMARY_MIN_ROOM`, 8,192)
   fits the window, the summary **continues the last routed request** — the
   whole conversation, then the instruction — so the provider's KV cache
   (the model server's memory of the request already sent) is reused. In
   that case the plan does NOT land first; it lands only if the summary
   fails. When it does not fit, the plan lands first and the summary stops
   at the range end.

7. **Select the range.** `select_range` (compaction.rs:1886) with
   `tail_start` (compaction.rs:1838): walk back from the last message until
   the accumulated estimate reaches 17 percent of the trigger
   (`TAIL_RATIO`), then move back over tool results so an assistant message
   and all its tool results stay on the same side. The range is everything
   between the opening and that tail. Nothing between them: nothing to do.

8. **Ask for the summary, up to three attempts.** `compact_range`
   (compaction.rs:1617) logs `compaction/start`, then calls the
   `Summarizer` (compaction.rs:391) — the same channel the main model calls
   use — with the conversation bytes, `COMPACTION_INSTRUCTION` (dsh's exact
   text), the notebook's findings section when there is one, and the tail
   line telling the model the last messages stay. `SUMMARY_MAX_TOKENS`
   (16,384) caps the reply so thinking cannot eat the budget.

9. **Check each reply, in dsh's order of importance.** A reply cut by the
   token limit ends the attempts at once — asking again produces the same
   cut reply. A reply that calls a tool, has no text, or frames a
   checkpoint not smaller than the range it replaces is rejected and the
   loop retries (up to `COMPACTION_RETRIES`, 2, further attempts). An
   interrupt also ends the attempts at once.

10. **Splice the checkpoint.** The accepted checkpoint is one user message:
    the preamble, `<compacted-summary>`, the summary, the close tag, and
    the verbatim user-messages block (step 11). `Conversation::splice`
    (conversation.rs:373) replaces the range's bytes with it in place. The
    events `compaction/summary` and `compaction/end` are logged; the
    compactor's `changed` flag is set so the loop fires the task-list
    reminder once after a compaction.

11. **The verbatim block.** The checkpoint also carries every user-typed
    message of the session, word for word, from the `UserLedger`
    (compaction.rs:253) — entries after the first, except those sitting in
    the tail. Over 24,000 characters the oldest are cut to their first and
    last 500 characters; no entry is ever dropped. Injected openings never
    enter the ledger, so engine notes are never mistaken for user text.

The other entry points:

- **`compact_after_rejection`** (compaction.rs:1188): the server rejected a
  request for length (`is_length_rejection`, compaction.rs:1955, matches
  phrases like "request exceeds the context window"). Compact once, whatever
  the estimate, summary stopping at the range end.
- **`compact_now`** (compaction.rs:855): the window's `/compact`. Same
  machinery, three differences: it ignores the failure mark (the user
  asked), it works with no basis at all (pricing at `FALLBACK_RATIO`, 0.25
  tokens per byte), and the user's text to preserve is appended to the
  instruction. A second `/compact` right after the first finds only the
  previous checkpoint before the tail: it returns `NothingToCompact` rather
  than summarizing the summary.

## The forget-by-use plan (with the notebook)

`plan_by_use` (compaction.rs:1231) is what runs with the notebook on;
`--no-notebook` keeps the plain trim/mask plan. It stops at
`TARGET_SHARE` (0.75) of the trigger instead of cutting everything. A guard
checks whether the last `GUARD_STEPS` (10) steps grew more than the target
leaves free; if so the batch goes down to `DEEP_SHARE` (0.65). The need in
bytes is computed first, then four passes run oldest first, each one only
while the need stands:

1. **Engine messages a newer one replaces** (2026-12-25 audit): every
   notebook delivery and task-list reminder between opening and tail, except
   the newest of its kind, becomes one short line (`HARNESS_NOTE_LINE`). The
   ledger knows each message's kind from the logged events, so a message the
   user typed is never among them, and one already replaced is never redone.
2. **Old long thoughts**: thoughts over 1,000 characters, outside the last
   `THINKING_STEPS` (10) steps, keep only their last 400 characters from a
   sentence start (`shorten_thought`, compaction.rs:379).
3. **The fold of applied edits** (2026-12-26): old steps whose every call is
   an `edit` or `write` that applied leave call and result together; one
   short user note (`fold_note`, compaction.rs:2014) lists the files. Failed
   edits are never touched.
4. **Tool results**, in the order `forget::Ledger::choose` gives: what the
   target needs and no more. Each result becomes a **card** (the
   signatures of its functions, or signatures plus the lines the model used)
   or is trimmed/masked. A card is never larger than what it replaces.

The `Ledger` (forget.rs:109) is a fold of the session's events that mirrors
the conversation message by message, so a `compaction/prune` event can name
its message by index alone and a resumed session holds the same ledger.
`choose` (forget.rs:468) lets go in this order: older copies first (the same
lines are there again below); then other files before the working files
(edited, or named by the user); inside each group what was never used,
oldest first, then what was used, least recently used first, pinned last.
`Ledger::message` (forget.rs:704) writes the short message that tells the
model what still stands whole after a prune without a summary.

## Important types and functions

`compaction.rs`:

- `Compactor` (compaction.rs:619): the state of one loop — trigger, window,
  opening count, basis, failure mark, notebook, flags. One per prompt or run.
- `Compactor::estimate` (:800) / `on_response` (:752) / `reply_entered` (:768):
  price the next request; record the basis; move the offset past the reply
  so its bytes count once, as its tokens.
- `Compactor::before_call` (:1046): the automatic check before every call.
- `Compactor::compact_now` (:855): on-demand `/compact`.
- `Compactor::tail_start_at` (:1852) / `range_at` (:1896): the tail walk and
  the range between opening and tail.
- `Compactor::compact_range` (:1617): one compaction transaction — events,
  summary attempts, checks, splice.
- `Compactor::apply_prune_plan` (:1505): splices a plan in place, last
  message first so earlier offsets stay valid, logging one event per message.
- `prune_text` (:349) / `mask_text` (:367) / `shorten_thought` (:379): the
  single functions that cut text on character boundaries; the live prune and
  the resume rebuild call them, so a resumed request is byte-identical.
- `user_messages_block` (:296) with `UserLedger` (:253): the verbatim block.
- `fits_whole` (:2113) / `whole_tail_line` (:2120): the shape decision.
- `is_length_rejection` (:1955): recognises a server length rejection.
- `Summarizer` (:391): the trait the summarization call goes through.

`forget.rs`:

- `Ledger` (:109): folds the session events; mirrors the conversation.
- `Ledger::choose` (:468): what to rewrite among the candidates, oldest
  first, until the need is freed.
- `Work` (:811) / `UnitWork` (:800): one candidate result and one of its
  units (a function, or the lines between two), with what its card frees.
- `split` (:1090) with `rust_units` (:1108), `python_units` (:1156),
  `markdown_units` (:1210): a read of `.rs`, `.py` or `.md` is split into
  its definitions, each with its signature lines.
- `cut_text` (:934): trim when over 8,192 characters, mask otherwise.
- `card_head` (:913) / `finish` (:897): what a card's first line says, and
  the rule that a card is never larger than what it replaces.

## One real example, start to end

A hypothetical trace with the real constants. Window 131,072, so the
trigger is 107,520. The last response priced the request: `prompt_tokens`
90,000 over `request_bytes` 360,000, ratio 0.25. Since then the loop pushed
40,000 bytes (a tool result of 12,000 characters and replies). Estimate:
90,000 + completion + 40,000 × 0.25 ≈ above 100,000. The next push takes it
over 107,520, and `before_call` wakes.

1. The plan walks the messages between opening and tail. The big tool
   result (12,000 characters, between the markers of nothing) is over
   8,192: trimmed to 4,096 + marker + 1,024 ≈ 5,162 characters. A 900-byte
   result is masked to 300 characters + marker. Savings ≈ (12,000 − 5,162)
   × 0.25 ≈ 1,700 tokens plus the small one. Estimate − savings is still
   above 0.8 × 107,520 = 86,016, so the plan does not land alone.
2. No failure mark, so no wait. `fits_whole`: estimate ≈ 108,000 + 8,192 =
   116,192 ≤ 131,072, so `whole` is true: the plan does NOT land first; the
   summary will continue the last routed request.
3. The tail walk: budget = ceil(0.17 × 107,520) = 18,279 tokens ≈ 73,116
   bytes walked back from the last message, rounded back over tool results.
   Range = opening..tail start.
4. The ledger block: the user typed three messages; the first is the
   protected task; the third sits in the tail; the second (a mid-session
   instruction) enters the block, numbered and stamped with its turn.
5. Attempt 1: the summary replies, it calls a tool → rejected, retry.
   Attempt 2: the reply is 3,000 tokens of text → checkpoint ≈ 13,000 bytes,
   smaller than the range's bytes → spliced. Events `compaction/summary`,
   `compaction/end`. Estimate drops to about 30,000. The loop continues; the
   next request reuses the provider's cache prefix.

## Decisions the code comments explain

- **No tokenizer** (module header): pricing from the last response's usage
  is what the repo chose; the fallback ratio (0.25 tokens per byte) is the
  usual English estimate, used only by `/compact`.
- **Summary continues the last request** (2026-12-23 audit): a summary that
  stops at the range end re-reads the conversation it never continued;
  continuing reuses the KV cache.
- **16K summary cap** (2026-12-21 audit): a summary that ran 2.5 minutes
  spent the old 8K cap on reasoning.
- **Masking old tool outputs** (arXiv 2508.21433, cited at compaction.rs:183):
  masking matches LLM summarization at about half the cost.
- **Failure growth wait** (2026-12-21 audit): retries above the trigger
  burned minutes on summaries that kept failing.
- **0.8 alone-share** (2026-12-25 audit, compaction.rs:147): a prune that
  lands too high leaves less to free to the next one.
- **Replaceable engine notes** (2026-12-25 audit): old leftovers are never
  cleaned, so the code just read is let go of again and again.

## What can go wrong, and what the code does

- **No basis yet**: `estimate` returns `None`; the automatic path does
  nothing. `/compact` prices by the fallback ratio instead.
- **Degenerate basis** (zero request bytes or non-positive prompt tokens):
  same — `None`, nothing happens.
- **Summary rejected — token limit**: the attempts end at once; a retry
  would produce the same cut reply.
- **Summary rejected — tool call, empty text, or not smaller than the
  range**: retried, up to 2 further attempts. All fail: the failure mark is
  set; if the conversation still fits the window the loop continues without
  compacting, otherwise `before_call` returns a clear error naming the
  estimate and the window.
- **Interrupt during a summary**: the attempts end at once — a retry would
  only be stopped again.
- **Empty range with the estimate above the window**: nothing could be
  compacted, so `before_call` returns the error.
- **A pruned result rewritten twice**: impossible by design — results that
  carry a prune or mask marker are skipped, and the plan is priced on the
  unchanged conversation, applied only before anything else changes it.
- **A resumed session drifting from the live one**: the log keeps the full
  original tool result and each prune event's mode and budgets; the rebuild
  calls the same `prune_text`/`mask_text`/`shorten_thought` functions, so
  the bytes match. The `userMessagesBlock` field on `compaction/summary`
  rebuilds the checkpoint byte-identically.
- **A second `/compact` right after the first**: returns
  `NothingToCompact` instead of summarizing the summary, unless the user
  gave text to preserve.
- **A failed note before a prune** (2026-12-27): never fails the turn —
  the prune goes on exactly as without it.