# Chapter 13 — The state of the app: how agent events change what the app knows

Sources read for this chapter: `app/src/state.rs` (2,137 lines),
`app/src/state/numbers.rs`, `app/src/state/step_runs.rs`,
`app/src/state/todos.rs`, `app/src/state/tool_args.rs`,
`app/src/server_events.rs` (652 lines), `app/src/server_events/sync.rs`
(336 lines) and `app/src/server_events/responses.rs` (592 lines), read on
2026-12-31.

## What this part is for

- The engine talks in frames (single JSON lines); the app turns them into
  one picture: a list of conversation rows (`ChatState::items`) plus numbers.
- `state.rs` is the whole mapping and it is pure data: no UI, no I/O.
- `server_events.rs` is the entry door: it routes each frame from the
  engine into the state, then hands the result to `sync.rs` for the UI.
- The same rows come out whether text was streamed delta by delta or not;
  the module doc of `state.rs` (lines 7-10) promises both paths converge.

## The big picture

There are two layers. The lower layer is the pure state: `ChatState`
holds the item list and every number, and `apply`/`apply_delta` fold one
wire message into it, returning a small `Changes` record. The upper layer
is the pump: `on_server_msg` in `server_events.rs` receives the engine
message, calls the state, then `sync` tells the UI what moved.

```
 dsh-rs serve process (chapters 9 and 10)
     |  NDJSON frames over stdio
     v
 ChatView (the window)  -- server_events.rs: on_server_msg
     |
     +-- Response      -> on_* handlers in responses.rs
     |                     (prompt ack, events log folding, compact…)
     +-- Notification  -> "session.status"   -> state.apply(AppMsg::Status)
     |                    "session.event"    -> state.apply(AppMsg::Event)
     |                    "session.delta"    -> state.apply_delta
     |                    "session.changes"  -> state.apply(AppMsg::SessionChanges)
     +-- Request       -> "approval/request" -> state.apply(AppMsg::ApprovalRequest)
     +-- Died          -> state.apply(AppMsg::Died)
     |
     v
 ChatState (state.rs): items, status, todos, token totals, rates
     |  returns Changes / DeltaEffect
     v
 sync (server_events/sync.rs): markdown states, scroller, redraw
     |
     v
 the window
```

The rule of the house, in the doc of `state.rs` lines 3-5: the UI feeds
`AppMsg`s in, reads `ChatState::items` for rendering, and applies
`Changes`/`DeltaEffect` to sync its entities. The state never touches the
window; the window never mutates the state except through `apply`,
`apply_delta`, and the few user actions (`answer_approval`, toggles).

## How it works, step by step

### 1. A frame arrives

The engine's stdout is read elsewhere and handed to
`ChatView::on_server_msg` (`server_events.rs:11`). It matches on the frame
kind: `ServerMsg::Response` (an answer to a request the app sent),
`ServerMsg::Notification` (the engine speaks on its own),
`ServerMsg::Request` (the engine asks the app something — only
`approval/request`) and `ServerMsg::Died` (the engine process ended).

Every notification carries a `sessionId` (piece 10 step 4b, the comment at
`server_events.rs:126-128`). Without one there is nothing to route, and
the code returns `false` — no session is touched. `ensure_session(session_id)`
makes sure the session has a `ChatState` (a fresh one for a session seen
for the first time) before any folding.

### 2. The state folds one event

`ChatState::apply` (`state.rs:924`) takes one `AppMsg` and returns a
`Changes`. Deltas (streamed text) go through `apply_delta` instead, because
they need the extra `DeltaEffect` the renderer consumes. Inside
`apply`, `AppMsg::Event(env)` calls `apply_event` (`state.rs:1181`), the
big match over the event type. Before the match, two things happen for
every event: the type string is read (a missing type returns silently),
and the event time is remembered in `last_event_millis` — rows created by
a delta (which carries no time of its own) take that time, per the comment
at `state.rs:1185-1186`.

`apply_event` then matches the event `type`:

- `turn/start` — a turn begins: `turn_active` becomes true, `current_turn`
  takes the turn number from the data, step counter resets to 0, the
  failure flag and the auto-continue count go back to 0, the stale flag of
  the task list is cleared, and the two-agent context memory is emptied
  (`state.rs:1191-1210`).
- `user/message` — one user bubble. The event carries `source.kind`: only
  `"user"` (typed in the window) draws a bubble; producer kinds like
  `agent-instructions` or `runtime-context` are hidden on purpose (comment
  at `state.rs:1307-1314`: leaking an internal bubble is worse than hiding
  a user line). Two special kinds become muted notices instead:
  `auto-continue` (the agent went on by itself after a cut reply; a line
  "(N of 2)") and `repeat-tool-reminder`. Each user bubble also pushes the
  current turn number into `user_turns`, so `turn_of_item` can later say
  which turn a bubble belongs to.
- `step/start` — a new step inside the turn: the partial-row marks
  (`partial_step`, `partial_reasoning`, `partial_text`) reset so the step
  starts fresh rows, `step` follows, and the tok/s start mark clears.
- `assistant/message` — the step's final message: `record_usage` folds the
  usage numbers, `finalize_assistant` puts the final text in place (see
  below), and the live-rate window clears.
- `tool/call` — a tool row is appended with status Running; the call id
  goes into `tool_index` (callId -> item index) so the result can find the
  row. A `todo_write` call also replaces the whole task list here, as the
  call arrives (`state.rs:1461-1475`).
- `tool/result` — the row named by the call id flips to Ok or Error. A
  background-job row that has registered is owned by the job's lifecycle,
  so its result ("started background job …") never flips it
  (`state.rs:1524-1528`). A `bash` result's trailing markers (`[exit
  code: {n}]`) are read by `bash_result_note` into the row's note.
- `compaction/start`, `compaction/end` — the footer status becomes
  Compacting, then back to Running/Idle depending on `turn_active`; the
  context split (`context_parts`) is cleared because compaction rewrote
  the context (`state.rs:1574-1587`).
- `job/registered`, `job/settled` — the background-job count and the job's
  row (`JobState`) move together; `job_settled_ok` decides ✓ or ✗ from
  status and detail.
- `turn/end` — the turn is over: every open agent step closes, the status
  returns to Idle (the comment at `state.rs:1219-1225` explains why a
  folded log needs it), pending approvals are cancelled, the turn grant
  dies, `last_turn_failed` is set from the reason kind, and a muted notice
  line is pushed for the non-completed ends ("stopped", "max-tokens",
  "step-limit", "error: …").
- `context/parts` — the context split and the `largest` list are stored;
  the history keeps the last 120.
- Everything else (request headers, `step/end`, the other `approval/*`
  events) has no row here: the comment at `state.rs:1679-1683` says the
  approval card comes from the `approval/request` JSON-RPC request itself,
  not from an `approval/asked` event.

The two-agent events `pair/step`, `pair/event` and `pair/plan` are routed
to handlers in `pair_state.rs` (`apply_pair_step`, `apply_pair_event`,
`apply_pair_plan`) — chapter 12's piece; this chapter does not cover them.

### 3. Deltas: streamed text

`session.delta` frames bypass the event match and go to
`ChatState::apply_delta` (`state.rs:964`). The frame carries a step number,
a kind and a text fragment.

First the counters: any delta that is not a `reset` starts the step's
output mark (`delta_start`) and pushes (time, character count) into
`live_window` — a 1,000 ms window the live rate reads; `step_chars` counts
the step's characters for the tok-per-char estimate.

Then a step check: if the frame's step is not `partial_step`, the code
treats it as a new step boundary and clears the partial marks (a delta
from a step never seen, or a late frame after finalization,
`state.rs:994-1000`).

Then the kind match:

- `"text"` — append to the partial text row, creating it if it does not
  exist yet. The effect says `Text { index, text, created }`; the UI
  creates a markdown state on `created` and pushes the string after that.
- `"reasoning"` — same, into the reasoning row; reasoning renders as plain
  text, so no markdown state is needed.
- `"reset"` — the model restarted output for this step: the partial rows
  keep their indices (stable) but their text is emptied, the tok/s mark
  and the live window clear, and the effect is `Reset { indices }`. The
  comment (`state.rs:1002-1007`) explains the rows stay so the retried
  call's deltas refill the same rows instead of appending new ones.
- anything else (`"tool"`, `"tool-args"`) — `Ignored`: this UI draws tool
  rows from `tool/call`, so the delta text has nothing to draw; its
  characters still count for the rate (comment at `state.rs:1094-1097`).

### 4. Finalization: deltas and non-deltas converge

`finalize_assistant` (`state.rs:1858`) walks the final message's content
blocks. For each `reasoning` and `text` block: if a partial row exists
(the stream was on) the row's text is replaced with the final text in
place and the index goes into `Changes::finalized`; otherwise a fresh row
is appended. `tool-call` blocks are skipped — the `tool/call` event owns
the tool row, and rendering both would duplicate every call (comment at
`state.rs:1854-1857`). This is the module promise: streamed or not, the
same rows come out.

### 5. The pump answers the event

After `apply`, `on_server_msg` calls `sync` (`server_events/sync.rs:10`).
`Changes` tells it everything: how many rows were appended, which rows
were finalized, cleared, whose tool status changed, whether a new approval
card or file-changes card landed. The sync:

- creates markdown states for new assistant-text rows before the list
  renders them (an ASK block is split off for the markdown state only;
  `item.text` keeps everything);
- starts an approval card's click guard (`approval_shown_at`);
- extends the scroller for the active session only — a background session
  updates its own state, never the visible list (piece 10 step 4b);
- scrolls to end for a new approval card or changes card;
- refreshes the footer row and, when on screen, the needle, then `notify`.

`sync_delta` is the delta form: create the row state on `created`, push
the streamed string into the markdown state, re-measure the grown rows
(the GPUI list does not re-measure changed heights on its own, comment at
`server_events/sync.rs:112-114`), refresh the needle (the delta moves the
live rate, the needle's target) and notify.

A delta that carries an `agent` field (a two-agent turn) goes to
`apply_agent_delta` and `sync_agent_delta` instead: only that step's inner
text state and row are touched, never the full `sync` for each delta
(`server_events.rs:361-365`).

### 6. Responses: the answers the app asked for

`responses.rs` holds the handlers for the app's own requests. The one that
matters for the state is `on_events_response` (`responses.rs:302`): opening
a session from the sidebar asks for its log, and the answer folds the whole
log through `chat.state.apply(AppMsg::Event(env))` — the same `apply_event`
as live — so a reopened session shows the same rows, todos, token totals
and rates. The saved change reports are interleaved after the turn they
belong to, using the `turn/end` positions found while folding. The
markdown states of all folded rows are built afterwards. This is why
`state.rs` fills every number in `apply_event` and not in the pump
(comment at `state.rs:684-686`).

The other handlers (prompt ack, compact, resume, steer, fork, list, file
list) touch session fields and notice lines, not the item list itself.

### 7. The numbers around the items

The `state/` submodules keep the pure helpers:

- `todos.rs` — parses `todo_write` entries (`parse_todo_entries`), their
  status markers (`TodoStatus::marker`: ✓ ▶ ○), the stale rule: a turn
  that ends with an unfinished list shows the in-progress entry as pending
  (`todo_shown_status`).
- `tool_args.rs` — turns call arguments into what the row shows:
  `summarize_args` (one line per tool; the wire sends arguments as a JSON
  string, parsed once by `parse_args_object`), `tool_call_file` and
  `tool_call_edit` for the file panel, `bash_result_note` for the ✗ note,
  `approval_details` for the card's blocks (escaped, capped at 8 lines).
- `numbers.rs` — the status strip math: `tok_rate` (a rate needs 20
  tokens and 200 ms, or it is `None` — a short blip never gets in),
  `avg_rate`, `short_number` (12K, 2.5M), `context_percent` (amber from
  80 %), `context_use`, `tokens_tooltip`, and `event_time_millis` (a wire
  number or an RFC 3339 string to epoch milliseconds).
- `step_runs.rs` — groups 3 or more consecutive Reasoning and ToolCall
  rows into one foldable run (`agent_step_runs`); a run breaks on a failed
  call or a file-changing tool (`edit`, `write`, `apply_patch`), and a run
  at the end of a running turn is not grouped yet because it may grow.
  `build_step_run` counts reads, searches and commands and times the run
  from the first item's event time to the last.

## A real example, start to end

One turn: the user types "run the tests", the agent answers with reasoning,
calls `bash`, and the engine streams the reply. The frames arrive in the
order the session log keeps them.

1. `session.status` with `"running"`: the pump sets `chat.running`,
   starts the clock, applies `AppMsg::Status("running")` — the footer says
   running, `turn_active` becomes true.
2. `session.event` `turn/start`: `apply_event` sets `current_turn`,
   resets `step`, clears the failure flag.
3. `user/message` with `source.kind: "user"` and text "run the tests":
   `join_content` builds the text, a User item is pushed, `user_turns`
   records the current turn. The sidebar list refresh is armed (the
   `request/header` branch in the pump asks for it once per turn).
4. `step/start`: `partial_step` becomes the new step, partial marks clear,
   `step` follows.
5. `session.delta` frames with `kind: "text"`: the first one creates an
   AssistantText row (`created: true`, effect carries the text for the new
   markdown state), each later one pushes into the same row
   (`DeltaEffect::Text { index, text, created: false }`). `live_window`
   fills; `sync_delta` extends the scroller and pushes the text.
6. `assistant/message`: `record_usage` folds the usage (tokens read /
   written / cached, cache percent, tok/s from `delta_start`);
   `finalize_assistant` replaces the partial row's text with the final
   text (`Changes::finalized`), so the markdown state is set once to the
   same words the stream showed.
7. `tool/call` (`bash`, arguments as a JSON string): a ToolCall row is
   appended, Running; `summarize_args` shows the `description`; the call
   id goes into `tool_index`.
8. `tool/result` with the call id: the row flips to Ok (or Error), the
   event time lands on it; `bash_result_note` reads a trailing `[exit
   code: 2]` into `result_note`, and the row draws ✗ with "exit 2".
9. `turn/end` with reason `completed`: `turn_active` goes false, pending
   approvals cancel (none here), no notice line is pushed (completed needs
   none — the finished reply is visible), `last_turn_failed` stays false.
10. `session.status` `"idle"`: the footer stops the tick.

The same rows would come out without step 5's deltas: step 6's
`finalize_assistant` would append fresh rows instead of finalizing
partial ones. The tests in `app/src/state/tests.rs` check both paths.

## Decisions the comments explain

- **Pure data, no GPUI, no I/O** (`state.rs:1-5`): the state is a
  deterministic map from frames to rows; the tests fold fixtures without
  a window.
- **Both paths converge** (`state.rs:7-10`): the same final items whether
  deltas streamed or not — the module's whole contract.
- **Missing kind hides the bubble** (`state.rs:1307-1314`): an injected
  context message leaking as a user line is worse than hiding a real one,
  because the session writer always carries a kind.
- **`tool-call` blocks skipped at finalization** (`state.rs:1854-1857`):
  the `tool/call` event owns the row; both would draw every call twice.
- **Reset keeps the rows** (`state.rs:1002-1007`): indices stay stable so
  a retried call refills the same rows.
- **`turn/end` sets Idle in the state too** (`state.rs:1219-1225`): a
  folded log carries events only; without it a compaction inside the last
  turn would leave the footer "running" for a finished session.
- **Numbers filled in `apply_event`, not in the pump**
  (`state.rs:684-686`): a session folded from a saved log must show the
  same status bar.
- **Rate floor** (`numbers.rs:4-6`): under 20 tokens or 200 ms the rate is
  `None`, so a short blip never puts a noisy number in the footer.
- **Run grouping floor** (`step_runs.rs:49-51`): a run at the end of a
  running turn stays visible because it may still grow.
- **Escape on the way in** (`state.rs:215-217`): the approval target is
  escaped when it is stored, so the card can never hide or reorder text.

## What can go wrong, and what the code does

- **A frame without `sessionId`**: the branch returns `false`; nothing
  changes (`server_events.rs:129-131` and the same guard in every branch).
- **An event without `type`**: `apply_event` returns silently
  (`state.rs:1182-1184`).
- **A delta for a step never started, or after finalization**: treated as
  a new step boundary; partial marks reset, fresh rows appear
  (`state.rs:994-1000`).
- **Malformed `session.changes` params**: `parse_turn_changes` returns
  `None` and no card is shown (`state.rs:323-326`); an unknown file status
  becomes Modified, "the safe middle" (`state.rs:255-257`).
- **A repeated approval request id**: `apply_approval_request` ignores it —
  one card per request (`state.rs:1927-1931`).
- **A second click on an approval**: `answer_approval` returns false when
  the card is not Pending, so nothing changes (`state.rs:2010-2012`).
- **A turn ends with pending approvals**: they all become Cancelled — an
  interrupt, the end, or the server's death ends the wait
  (`cancel_pending_approvals`, `state.rs:2044-2048`).
- **The server dies** (`AppMsg::Died`): the error is set, status Idle,
  `turn_active` false, the task list goes stale if unfinished, pending
  cards cancel, open agent steps close (`state.rs:944-957`). The pump
  also stops the tick, marks every queue as returned, and notifies.
- **A rate sample too small**: `tok_rate` returns `None`; the old value
  stays (`numbers.rs:7-17`).
- **A message without usage** (a replayed log): context, cache and tok/s
  keep their old values (`state.rs:1701-1705`).
- **Unparseable tool arguments**: `parse_args_object` gives `None` and the
  row shows the tool name alone (`tool_args.rs:110-112`).
- **A malformed todo entry**: skipped, so one bad entry never breaks the
  card (`todos.rs:41-45`).