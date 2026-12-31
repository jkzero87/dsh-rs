# Chapter 1 — The agent loop

Sources read for this chapter: `crates/dsh-agent/src/agent_loop.rs` (1361 lines)
and `crates/dsh-agent/src/conversation.rs` (717 lines), read on 2026-12-31.

## What this part is for

- One turn is one user message answered to the end; this chapter follows that answer.
- The agent loop runs the turn: ask the model, read the reply, run the tool calls the reply asked for, push the results, ask again, until the model stops or a limit ends it.
- The conversation is the request text the loop grows: one message appended per event, each serialized once.
- A turn ends one of five ways: finished, cut by the token limit, step limit, error, or interrupt.
- Everything else in the crate feeds this loop: tools, the session log, compaction, stop state.

## The big picture

A **turn** is the whole answer to one user message. Inside the turn, each model
call is a **step**. A turn runs at most `max_steps` steps. Each step has one
model call; the loop may push more messages around it (steer texts, reminders)
but never changes an earlier one.

```
 user message (already in the conversation)
        |
        v
  Conversation --request text-->  Model
        ^                            |
        |                     reply (a Turn): text,
        |                     reasoning, tool calls
        |                            |
        +----- push assistant <-----+
        |
        +----- for each tool call, in order:
        |          run it, push one tool result
        |
        +----- ask the model again (next step)
        |
        ... until the reply carries no tool calls
        v
  last reply -> Outcome (how the turn ended + its text)
```

The loop lives in `run_logged_inner` (agent_loop.rs:741). The public entry
points (`run`, `run_logged`, `run_logged_from`, `run_logged_compacting`,
`run_logged_interruptible`) are layers that add a session log, a turn number,
compaction, or interrupt state on top of it. The conversation text lives in
`Conversation` (conversation.rs:89): one `String`, grown by appending messages,
never rebuilt from scratch. Two words used constantly below:

- **request**: the full text sent to the model — a JSON body built by the
  `Conversation`.
- **session log**: the file where every event of a turn is recorded
  (`turn/start`, `step/start`, `assistant/message`, `tool/call`, `tool/result`,
  `step/end`, `turn/end`, and more). The loop calls one `SessionLog` method per
  event, at the same points dsh records it.

## How it works step by step

The order below is the order of `run_logged_inner`. Compaction and interrupt
steps are marked; they are skipped when the entry point does not carry them.

1. **The turn opens.** `log.turn_start(turn)` fires. The turn number comes from
   the entry point: `run` and `run_logged` always use turn 1; `serve` passes a
   continuing number so a session's turns stay ordered.

2. **The step loop starts**: `for step in 1..=max_steps`. Each iteration is one
   step. `log.step_start(turn, step)` fires at its top.

3. **At step 1 only, the opening messages are logged.** dsh claims the inbox at
   the first step: each opening user message is logged with its kind, and the
   ones typed by the user (kind `"user"`) also enter the user ledger, the
   session's record of user-typed texts kept verbatim across compaction. The
   injected openings (agent instructions, runtime context, time line) never
   enter the ledger — they are not the user's. Then `log.request_header()`.

4. **Stop check before anything of the step.** With a stop state: the delta
   channel is stamped with the step (`set_step`), and the interrupt flag is
   read. If it is set, the turn ends as interrupted without a model call
   (`end_interrupted`). A stop that landed while the session waited (a rejected
   approval, a previous step's tool) ends the turn here.

5. **(Compaction) the pre-call check.** `compactor.before_call` estimates the
   next request and compacts when it is above the trigger. A failed
   transaction: if the interrupt flag is set, the turn ends as interrupted;
   otherwise `step_end`, `turn_end(Error)` and the error is returned. A second
   interrupt check follows `before_call`, because `before_call` can return Ok
   after a failed summary and the loop must not call the model on a stopped
   turn.

6. **(Compaction) notes after a rewrite.** If a compaction, mask or summary
   rewrote the conversation, `tools.todo_compacted()` fires once (the task-list
   reminder), and the session's notebook — its map and findings — is pushed as
   one user message at the end (`inject_notebook`, kind `notebook`).

7. **The steer inbox drains.** `session/steer` texts queued while the turn runs
   are taken in order (`drain_steering`) and each is pushed as a user message
   at the END of the conversation, logged with kind `"user"`, and joined to the
   user ledger. Nothing before them is rewritten, so the prompt cache — the
   model provider's reuse of an unchanged prefix — keeps its prefix.

8. **The task-list reminder.** `tools.todo_reminder()` may hand back text (todo
   on, a list unfinished, the interval reached, or a rewrite pending). If so it
   is pushed at the END and logged with kind `"todo-reminder"`. With todo off
   the tools hand no text and the request stays byte-identical.

9. **The request is built and the model is called.** `conversation.request()`
   returns the full text: head, every message, tail. `model.turn(request)`
   returns a `Turn` — the fully parsed reply: content blocks (text, reasoning,
   tool calls), a `stop_reason` (`"stop"`, `"toolUse"` or `"length"`) and the
   token usage. Streaming and parsing live in dsh-llm, another chapter; the
   loop only sees the finished turn.

10. **(Compaction) the server length-rejection path.** If the model errored and
    `compaction::is_length_rejection(error)` says the server rejected the
    request for length: the delta channel is reset (the window drops the failed
    attempt's partial text), `compactor.compact_after_rejection` compacts once,
    and if the conversation shrank, the notebook and reminder are injected
    again, the request is rebuilt and the model is called once more. Without a
    compactor, or when the conversation cannot shrink, the server's error ends
    the turn.

11. **Model retries are logged.** `model.take_retries()` hands the failed
    attempts of this step's call(s); one `llm/retry` event each, drained here
    so the events land before the assistant message and the step end.

12. **Stop check after the call.** If the flag is set: a stop during a failed
    call records the partial text and reasoning the stream produced; a stop as
    the call completes records the completed reply and closes its tool calls
    without running them (`end_interrupted`).

13. **A model error ends the turn.** `step_end`, `turn_end(Error)`, and the
    error is returned. The log never changes the outcome.

14. **The usage is priced and the deltas flushed.** `compactor.on_response`
    prices the bytes pushed since the request that asked it. Every piece of the
    reply reached the window (`deltas.flush()`) before the event that seals the
    step.

15. **A cut reply drops its tool calls.** When `stop_reason == "length"`, the
    reply's tool-call blocks are removed before the reply is logged or enters
    the conversation: their arguments may be cut mid-JSON. dsh's assembler
    drops them too.

16. **The reply is logged.** `log.assistant_message`, then one
    `context/parts` event (with a compactor and usable usage only): what the
    request was filled with, in bytes per category, and the reply's real
    tokens. Then `tools.todo_assistant_message()` folds the reply into the
    task-list reminder's counter.

17. **The reply is split** by moving the strings out of the blocks, without
    cloning: at most one text block, one reasoning block, and the tool calls.

18. **The cut-reply branch** (only when `stop_reason == "length"`):
    - while fewer than two cut replies happened in a row in this turn
      (`AUTO_CONTINUE_MAX = 2`): the cut reply enters (its text and reasoning,
      no tool calls), the step ends, one user message — logged with kind
      `"auto-continue"` — tells the model to take the next action now, and the
      turn goes on with the next step;
    - on the third cut reply in a row: the reply enters, the turn ends with
      `Stop::TokenLimit` and `TurnEnd::MaxTokens`.

19. **A reply without tool calls ends the turn.** The reply is pushed (empty
    text with no calls is not pushed — dsh's wire skips such messages), the
    step ends, and if the steer inbox is not empty (`steering_pending`) the
    turn goes on with its next step instead; otherwise
    `TurnEnd::Completed` and `Stop::Finished`.

20. **A reply with tool calls runs them.** The assistant message is pushed
    first. Then the calls run **one at a time, in order** (parallel reads are
    piece 8b, not yet done). Around each call:
    - stop check before: the call never runs; dsh's not-started interrupted
      text closes it and every call after it;
    - `log.tool_call`, then `tools.call(call)` — a tool failure is text for the
      model, not a loop error: `call` always returns the text to send back;
    - the escalation approval records are logged as an asked/decided pair
      between the call and its result;
    - background job events (`job/registered`, `job/settled`) drain here;
    - stop check after: the started call's outcome is kept, every remaining
      call is closed without running;
    - `log.tool_result` and one `Message::ToolResult` pushed per call;
    - the repeat-call guard observes the call; a reminder text waits for the
      point after ALL the step's tool results, never between them.

21. **The step ends.** The repeat reminder (if due) was pushed after every
    result, then `log.step_end`.

22. **After `max_steps` steps**: `TurnEnd::StepLimit` and `Stop::StepLimit`,
    carrying the text of the last reply that had tool calls.

## The important types and functions

All in `crates/dsh-agent/src/agent_loop.rs` unless noted.

Entry points and the loop:

- `run` (:465) — the loop with no session log (`SilentLog`, :1314).
- `run_logged` (:491) — the loop with a `SessionLog`; always turn 1; the tests
  use it.
- `run_logged_from` (:515) — like `run_logged` with a starting turn number;
  `serve` runs one turn per prompt of a session.
- `run_logged_compacting` (:553) — adds the `Compactor`, a `Summarizer` and the
  user ledger; used by `dsh-rs exec` (src/bin/dsh-rs.rs:429).
- `run_logged_interruptible` (:602) — adds the `StopState`; used by `serve`
  (src/serve.rs:4757).
- `run_logged_inner` (:741) — the loop itself; everything above delegates here.
- `end_interrupted` (:1221) — ends the turn as interrupted after the model call:
  records the partial state (or the completed reply), closes its calls.
- `close_interrupted_calls` (:1296) — closes calls that never ran with
  `INTERRUPTED_NOT_STARTED` results, so every tool call keeps a result.
- `auto_continue_notice` (:642) — the user message after a cut reply; when the
  cut reply had no text, its last 1500 reasoning characters follow.
- `inject_todo_reminder` (:673), `inject_notebook` (:690), `drain_steering`
  (:710), `steering_pending` (:736) — the injections at the END of the
  conversation, before every model call.
- `AUTO_CONTINUE_MAX` (:633) — the limit of automatic continues per turn: 2.
- `INTERRUPTED_STARTED` / `INTERRUPTED_NOT_STARTED` (:133-134) — dsh's fixed
  interrupted tool-result texts.

Traits and structs the loop runs on:

- `Model` (:32) — one call produces one turn from a request: `turn`,
  `attach_deltas` (the stop state), `take_retries` (the failed attempts).
- `Tools` (:143) — `call` always returns the text to send back, plus `is_error`
  and the approval records; also the todo folds and the reminder text.
- `ToolOutcome` (:180) — content, `is_error`, approvals. A non-zero exit is
  reported, not errored: its marker rides the content.
- `SessionLog` (:267) — one method per event dsh records, at the points dsh
  records it; the loop never fails on the log.
- `DeltaChannel` (:87) — the live-text channel of one turn: `piece`, `set_step`,
  `flush`, `reset`, `accumulated`. Kinds: `"reasoning"`, `"text"`, `"tool"`,
  `"tool-args"`.
- `StopState` (:114) — the interrupt flag, the delta channel, the steer inbox;
  `DeltaAttachment` (:55) and `RetryRecord` (:75) are what a model receives and
  reports back.
- `ApprovalRecord` (:243), `DecidedBy` (:195), `ApprovalOutcome` (:223) — the
  escalation audit pair.
- `TurnEnd` (:409) — Completed, MaxTokens, StepLimit, Error, Aborted; `Stop`
  (:421) — Finished, TokenLimit, StepLimit, Interrupted; `Outcome` (:435) —
  what the caller gets: how it ended, the step count, the last reply's text.

The conversation side, in `crates/dsh-agent/src/conversation.rs`:

- `Conversation` (:89) — the request text, grown by appending: head (from `{`
  through the developer message), one message per push, tail (`]`, streaming
  flags, token cap, tools, effort, `}`). `push` (:204) truncates any tail a
  previous `request` appended, writes `,` and the message, and records a span.
  `new` / `new_with_exe` (:122, :135) open it: the developer message and the
  tools array are built once here.
- `Conversation::request` (:221) — truncate to the messages offset, append the
  tail, return the text; calling it twice gives the same bytes.
- `Conversation::messages_end` (:246) — the offset the compaction estimator
  prices growth by.
- `Conversation::parts` (:275) — bytes per category (rules, yours, notes,
  thinking, actions, files); they add up to the whole request length.
- `Conversation::result_sizes` (:310) — each tool result's index and bytes.
- `Conversation::splice` (:373) — replace whole messages in place (compaction).
- `Conversation::summary_request` / `note_request` / `tail_with` (:328, :350,
  :360) — the compaction's own requests, reusing the tail so the provider's
  KV cache matches.
- `Conversation::set_reasoning_effort` (:190) — rebuild the tail only; the tool
  list never changes mid-session.
- `MessageKind` (:19), `MessageSpan` (:31), `ContextParts` (:60),
  `ContextTokens` (:73), `split_tokens` (:507) — the kind, the byte range, the
  six figures and their proportional token split.
- `write_message` (:625) — one message in dsh's exact key order: assistant
  content is `null` when empty, tool arguments stay a JSON string, a tool
  result carries no name key.
- `classify_user` (:476) with `ENGINE_USER_PREFIXES` (:462) — a user message is
  a rule, a note, or the user's, by the start of its content; never parsed.
- `tools_json` (:566) — the `tools.json` asset, with `todo_write` and the job
  tools inserted in their alphabetical slots when the binary turned them on.
- `developer_message` (:702) — `developer.txt`, plus the web text when a
  `dsh-web` binary sits beside the executable, plus the library text when one
  is passed.

Shapes the loop consumes, from other files: `Message`, `ToolCall`, `RequestHead`
(src/lib.rs:35-73); `Turn`, `Block` (crates/dsh-llm/src/lib.rs:32, :64);
`OpeningMessage` (src/live.rs:511); `Compactor`, `Summarizer`, `UserLedger`,
`is_length_rejection` (src/compaction.rs); `RepeatGuard` (src/repeat.rs:72);
`NOTEBOOK_KIND` (src/notebook.rs:37).

## One real example followed from start to end

A turn where the model reads a file and answers. The shapes below are the ones
the code defines: `Message` (lib.rs:62), `ToolCall` (lib.rs:45), `Turn` and
`Block` (dsh-llm/src/lib.rs).

1. The session opens a `Conversation::new` with a head (model name, token cap,
   effort) and pushes `Message::User("Read notes.md and tell me the first
   line.")`. The text now holds `{`, `"model":...`, the developer message and
   that user message; the tail is built once and not in `text` yet.

2. `run_logged` starts turn 1. `turn_start` fires. Step 1: `step_start`; the
   opening messages are logged; `request_header` fires.

3. No compactor, no stop state: the injections are skipped. `request()`
   appends the tail and returns the full request. The model answers:
   `stop_reason: "toolUse"`, one `Block::ToolCall { id: "call_1", name: "read",
   arguments: "{\"file\":\"notes.md\"}" }`.

4. Not a length reply. `assistant_message` is logged. The blocks split: no
   text, no reasoning, one call. The assistant message is pushed — its
   `tool_calls` array carries the call — so the next request sees it.

5. The tool loop runs `call_1`: `tool/call` logged, `tools.call` returns
   `ToolOutcome { content: "line one of the notes...", is_error: false,
   approvals: [] }`. No approvals, no job events. `tool/result` logged, and one
   `Message::ToolResult { content, tool_call_id: "call_1" }` pushed. The repeat
   guard observes; no reminder. `step_end` fires.

6. Step 2: `step_start`. `request()` now returns head + user + assistant + tool
   result + tail. The model answers: `stop_reason: "stop"`, one
   `Block::Text("The first line is ...")`, no tool calls.

7. `assistant_message` logged; the text is pushed (non-empty); `step_end`; the
   steer inbox is empty; `turn_end(Completed)`. The caller gets `Outcome
   { stop: Stop::Finished, steps: 2, text: "The first line is ..." }`.

Every message serialized exactly once when pushed; each request only re-appends
the tail. That is the whole design point of `Conversation`.

## The decisions behind it

Only the ones the code comments explain:

- **Tool calls run one at a time** because parallel reads are piece 8b, a
  separate piece; and one known gap, accepted: dsh re-serializes tool-call
  arguments before sending them back, this loop sends the model's text
  unchanged, both equal in this recording (module header, :10-13).
- **Every reply enters the conversation before the turn ends**, as dsh appends
  its assistant/message event before its max-tokens and completed checks
  (`run` doc, :447-449).
- **A cut reply's tool calls never run**: dsh's assembler drops them because
  their arguments may be cut mid-JSON (:926-933).
- **Two automatic continues in a row, then the token limit**: the cut reply may
  carry no text past its step, so a notice tells the model to act now
  (`AUTO_CONTINUE_MAX` doc, :629-633; `run` doc, :449-455).
- **The auto-continue notice carries the reasoning tail** (1500 characters)
  when the cut reply had no text, so the work up to the cut is not lost
  (`auto_continue_notice` doc, :635-641).
- **An empty reply is not pushed**: dsh's wire skips assistant messages with no
  content and no tool calls (:1043-1048).
- **Reminders and steer texts enter at the END, never rewriting earlier
  messages**, so the prompt cache keeps its prefix (:663-672, :702-707).
- **The steer inbox keeps a finishing turn going**: a reply without tool calls
  normally ends the turn, but a text that joined the running task keeps it
  going (:1063-1071, `steering_pending` doc).
- **The repeat reminder enters after ALL the step's tool results, never between
  them** (:760-763, :1191-1196).
- **A tool failure is text for the model, not a loop error**; non-zero exits are
  reported, not errored (`Tools` doc, :136-142; `ToolOutcome` doc, :182-187).
- **Interrupted calls are closed with fixed texts** so the conversation stays
  valid: every tool call keeps a result (:128-134).
- **The log never changes the outcome** (`run_logged` doc, :482-484).
- **The conversation text is grown by appending** because rebuilding the whole
  request each step is quadratic; here the total work is linear
  (conversation.rs module doc, :1-8).
- **The tools array is fixed at creation** and reused when the effort changes,
  so the tool list never changes mid-session (conversation.rs :110-116).
- **exec runs one turn per process; serve runs one turn per prompt**, with a
  continuing turn number (:499-500, :512-514).

## What can go wrong and what the code does then

- **The model errors** (after its retries): the step closes (`step_end`), the
  turn ends with `TurnEnd::Error`, and the error is returned. No reply enters
  the conversation.
- **The server rejects the request for length**: with a compactor, compact once
  and retry once; without one, or when the conversation cannot shrink, the
  error ends the turn with the message "the server rejected the request for
  length, and compaction could not shrink it".
- **Compaction fails before a call**: the turn ends with an error — unless the
  interrupt flag is set, then it ends as interrupted (:798-819).
- **An interrupt lands** at one of the checked boundaries: before the call (no
  call made), during a failed call (the partial text and reasoning from the
  delta channel are recorded as an interrupted assistant message when there are
  any), as the call completes (the reply is recorded, its calls closed with
  `INTERRUPTED_NOT_STARTED`), or inside the tool loop (the started call keeps
  its outcome, the rest are closed). The turn ends `Aborted` /
  `Stop::Interrupted` in every case.
- **A reply is cut by the token limit**: its tool calls are dropped; the turn
  goes on by itself twice with an auto-continue notice; the third cut reply in
  a row ends the turn with `Stop::TokenLimit`.
- **A reply is empty** (no text, no calls): it is not pushed; the turn still
  ends, with `Stop::Finished`. **The step limit is reached**: `Stop::StepLimit`,
  carrying the text of the last reply that had tool calls.
- **A tool fails**: the failure rides the result text with `is_error` set; the
  loop treats it as normal text and goes on.
- **The model repeats the same call**: the repeat guard's reminder enters after
  the step's tool results; it does not stop the loop.
- **A steer text arrives during a finishing reply**: the turn keeps going and
  the text enters at the next step's boundary.
- **The inbox lock is poisoned**: `unwrap_or_else(|p| p.into_inner())` takes
  the texts anyway (:721, :737). **A tools.json anchor moved**: the inserted
  tools are appended before the closing bracket rather than dropped
  (conversation.rs :583-585, :610-611).
- **The session log fails**: implementations swallow their own failures (the
  session writer warns once on stderr and goes silent); the loop never fails on
  the log (:265-266).

Not clear from these two files: what `serve` does with the `Outcome` after the
loop (src/serve.rs), and the live model's retry schedule (src/live.rs, crates/dsh-llm).