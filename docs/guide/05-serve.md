# Chapter 5 — The serve process

Sources read for this chapter: `crates/dsh-agent/src/serve.rs` (5339 lines)
and `crates/dsh-agent/src/live.rs` (676 lines), read on 2026-12-31.

## What this part is for

- `serve` is the server mode of the binary: an app talks to it over stdin and stdout, one JSON line per message.
- It speaks NDJSON JSON-RPC 2.0 — the same wire protocol `dsh --profile sdk` speaks — and implements only the subset the module header lists.
- The app sends requests (`session/prompt`, `session/wait`, `session/interrupt`, ...) and gets notifications back: status changes, session events, live text deltas.
- Each session gets its own worker thread; different sessions run their turns at the same time; one session runs one turn at a time.
- `live.rs` is the shared live-run kit the server (and `exec`) builds per prompt: the opening messages, the model, the tools, and the Bogotá clock.

## The big picture

A **frame** is one JSON object on one line. The client (an app) sends request frames on stdin; the server answers on stdout with response frames, and pushes **notifications** — frames without an id — when something happens. **NDJSON** means "newline-delimited JSON": every message is one compact JSON line, and nothing else is ever written to stdout.

```
 client app
   |  stdin: one frame per line
   v
 reader_loop  (reader thread: parse, route, never block on a turn)
   |   fast answers straight back: wait, pulse, steer,
   |   interrupt, revoke, list, events, export, files/list ...
   |
   +--- WorkItem (prompt / resume / compact) ----> dispatcher_loop
                                                      (one queue per session,
                                                       spawns one worker each)
                                                        |
                                                        v
                                                   worker_loop (one session)
                                                        |
                                        ensure_runtime: conversation +
                                        session log (session_log.rs) +
                                        listener that streams events out
                                                        |
                                                        v
                                                   run_turn
                                        the agent loop of chapter 1,
                                        wrapped by the live.rs kit
                                                        |
   client <---- OutWriter (one locked writer,          |
                one line per message, flushed) <-------+
```

Three threads do the routing, and one worker thread per session does the work:

- The **reader** parses each line and routes it. It answers some requests itself and never waits for a turn, so approval answers keep arriving while a turn runs.
- The **dispatcher** forwards every admitted `WorkItem` to the queue of the session it names. The first item of a session creates its queue and spawns its worker.
- A **worker** owns one session: it claims items in arrival order, opens the session on its first prompt, and runs one turn at a time.

The wire subset (from the module header, serve.rs:1-145): `initialize`,
`session/prompt`, `session/wait`, `session/pulse`, `session/interrupt`,
`session/steer`, `approval/revoke`, `session/resume`, `session/compact`,
`session/working-directory/get`, plus the dsh-rs extensions `session/list`,
`session/events`, `session/update`, `session/search`, `session/export`,
`session/fork` and `files/list`. Everything else — `session/query`,
`shutdown`, image blocks — answers the unsupported-method code -32601, never
a silent success. A malformed line answers -32700 and the server keeps
running.

## How it works step by step

The order below is the order things happen for one prompt, after
`initialize` recorded the route (cwd, model, effort, token cap, whether
approval requests go to the client).

1. **The prompt arrives.** `handle_prompt` (serve.rs:1182) checks under the
   state lock: the server is initialized, `sessionId` is a non-empty string,
   `contentBlocks` holds text blocks only (any other block type answers
   -32601), and the optional `cwd`, `reasoningEffort` and `agents` validate.
   All of this runs before anything is created or queued, so a bad value
   leaves the session map, the queue and the notifications untouched.

2. **The session is recorded.** The first prompt of a session id creates it:
   `state.sessions` maps the id to a folder — the prompt's `cwd` when it
   carries one, else the route's. A later prompt may repeat the same folder;
   a different one is refused: "a session runs where it ran".

3. **The session is marked running.** `pending` (the count of admitted,
   unclaimed items) grows by one. When the session was idle it joins the
   `running` set and a `session.status` notification (`"running"`) goes out —
   under the lock, so the wire order matches the state order.

4. **The receipt goes out before the worker is woken.** The response carries
   `{messageId}` — a fresh uuid. The comment (serve.rs:1430-1433) explains
   the order: waking the worker first lets a fast turn race ahead and put its
   first event in front of the receipt; dsh's order is status, receipt, then
   events. Only after the receipt is on the wire is the `WorkItem::Prompt`
   sent on the channel.

5. **The dispatcher routes it.** `dispatcher_loop` (serve.rs:3152) holds one
   mpsc channel per session. The first item of a session creates the channel,
   sets the session's worker-alive flag, and spawns the worker thread; every
   later item forwards to the same queue. The dispatcher never runs a turn
   and never waits for one.

6. **The worker claims the prompt.** `worker_loop` (serve.rs:3573) blocks on
   the queue's first item, then claims items one at a time. At claim time it
   decrements `pending`, applies a prompt-carried effort to the session, and
   notifies the condition variable so `session/wait` waiters re-check.

7. **The session is opened once.** `ensure_runtime` (serve.rs:4061) builds
   the `SessionRuntime`: the conversation from `live::opening_conversation`
   (the task, the instructions baseline, the runtime context, the time line),
   and a `SessionWriter` over the session log under the session root. The
   writer's **listener** parses each log line back and sends it as a
   `session.event` notification — the log file and the client get the same
   bytes, built once.

8. **The turn is prepared.** `run_turn` (serve.rs:4575) clears the session's
   interrupt flag and turn grant (so a stale stop cannot abort the new turn),
   empties the steer inbox, and puts the pulse in the model phase. It builds
   the turn's kit: the model from `ServeConfig::model_factory` (the live
   binary closes over the base URL and builds a `LiveModel` per prompt), the
   tools (`LocalTools` wrapped by `TimedTools`, `TodoTools` and `PulseTools`),
   the approver, the `DeltaSink` channel, one compactor, and a
   `StopState` that carries the interrupt flag, the delta channel and the
   steer inbox. Then it calls `run_logged_interruptible` — the loop of
   chapter 1.

9. **Events flow out while the turn runs.** Every event the loop logs goes
   through the writer: the log file and the listener's notification. If
   `initialize` set `deltas`, the model's stream pieces feed the `DeltaSink`,
   which coalesces them (one notification per kind per 30 ms window) into
   `session.delta` notifications stamped with the step. The pulse struct is
   updated around every phase, so `session/pulse` answers at once from a
   snapshot — the reader never touches the worker.

10. **The turn ends and the session idles.** The pulse goes idle, leftover
    job events drain, and `follow_up` (serve.rs:4013) checks the queue: an
    item means the next turn starts with no idle in between (dsh's inbox
    rule); an empty queue means `mark_idle` — the session leaves `running`
    and a `session.status` `"idle"` notification goes out — then the worker
    parks on the next prompt. A waiting `session/wait` wakes on the
    condition variable and answers `{}`.

11. **stdin close ends everything.** The reader sets the global stop flag,
    rejects every pending approval ask, marks `stdin_closed`, notifies, and
    drops the channel end. The dispatcher sees the closed channel, drops the
    queues (queued prompts drop with them), joins every worker, and shuts
    the state down once. The process exits 0.

## The important types and functions

All in `crates/dsh-agent/src/serve.rs` unless the line says `live.rs`.

- `OutWriter` (:199): the one locked writer for every stdout message — one
  compact JSON line per frame, flushed. A failed write is ignored: the client
  is gone, and the process exits on stdin close anyway.
- `Route` (:226): what `initialize` recorded — cwd, provider, model, effort,
  token cap, approval-requests flag. A second `initialize` overwrites it.
- `State` (:238): the state every thread shares — the session map, pending
  counts, the running set, per-session interrupt flags, steer inboxes, turn
  grants, pulses, worker-alive flags, pair controls, the deltas flag.
  Mutations happen under its lock; anything that can unblock a waiter is
  followed by a `cv` notification.
- `Shared` (:300): the `State` plus the condition variable, the engine's
  listed model and context window, and the file-index cache.
- `WorkItem` (:365): what the reader admits for the worker — a `Prompt`
  (text, optional effort, 1 or 2 agents), a `Resume`, or a `Compact`. All
  name a session; the worker claims them in arrival order.
- `Pulse` / `PulsePhase` (:395-461): the live phase of one session's turn —
  `model`, `tool`, `approval`, `compacting` or `idle` — with `phaseMs`, the
  tool detail (cut to 80 characters) and `quietMs`. The reader answers
  `session/pulse` from a snapshot of it.
- `WorkerAliveGuard` (:485): clears the session's worker-alive flag in its
  `Drop`, so a panic that unwinds the thread still leaves the flag false.
- `ServeConfig` (:552): everything `serve` needs beyond the wire — the base
  URL, the step cap, the session root, the model factory, the retry
  schedule, the library, the flags (todo, background jobs, notebook,
  snapshots, protected folder) and the stdin-stop flag.
- `serve` (:650): the entry point. Builds the shared state, the pending-call
  table, the library refresher and the snapshotter, spawns the reader and
  the dispatcher, and joins them (the dispatcher first — it joins the
  workers).
- `reader_loop` (:868): the read-parse-route loop over `LineBuffer` (:5266,
  one line at a time from a `dyn Read`). EOF runs the shutdown sequence.
- `handle_request` (:976): the method dispatch table. Unknown methods answer
  -32601.
- `handle_initialize` (:1036): validates the params, requires the cwd to
  exist (it is canonicalized), lets the engine's listed model name win over
  the app's, records the route, answers `serverInfo`.
- `handle_prompt` (:1182): the admission described above — validate, record,
  mark running, receipt, enqueue.
- `handle_wait` (:1448) and `wait_target` (:3088): the wait runs on its own
  thread on the condition variable; wait never creates a session.
- `handle_interrupt` (:1553): sets the session's flag, stops the pair group
  when one runs, rejects that session's pending approval asks, answers `{}`
  at once. It never waits on the worker.
- `handle_steer` (:1632): texts join a running session's inbox
  (`{"accepted": true}`); an idle session keeps nothing
  (`{"accepted": false}`).
- `handle_resume` (:1779): the reader half — validates, refuses an open
  session, enqueues; the worker half is `resume_session` (:4238), which
  replays the log, closes an open tail with the repair contract, attaches
  under the log's file lock, and answers.
- `handle_compact` (:1876) and `apply_compact` (:4438): the on-demand
  `/compact`. The reader marks the session busy like a prompt's; the worker
  applies `Compactor::compact_now` and answers once.
- `dispatcher_loop` (:3152): one queue per session, one worker each; on
  stdin close it drops the queues, joins the workers, and shuts the state
  down once.
- `worker_loop` (:3573): the session's turn machine — claim, open, run,
  snapshot, report, follow up; at the end it tears down the session's jobs
  and logs their settlements.
- `SessionRuntime` (:3231): one session's live state — conversation, writer,
  turn number, openings, user ledger, notebook, todo list, job registry,
  last priced basis.
- `ensure_runtime` (:4061) and `turn_opening` (:4174): open the session
  once; pick the step-1 opening messages (a later prompt adds one user
  message; a resumed log that never opened a turn takes a fresh opening).
- `run_turn` (:4575): builds the turn's wrappers and stop state and runs the
  loop; `run_pair_turn_for_session` (:4809) is the `agents: 2` path — the
  `dsh-pair` binary does the work, no model call.
- `DeltaSink` (:3437): the live-text channel of one turn — coalescing
  `session.delta` notifications, plus the accumulated reasoning and text the
  interrupt path uses. Attached even with deltas off, so the interrupt path
  still records the partial state.
- `JsonRpcApprover` (:5141): sends `approval/request` to the client and
  waits; an error answer, a closed stdin or an unknown outcome rejects — the
  ask fails closed. `allowed-turn` sets the session's grant flag when the
  rule says the ask may be covered.
- `mark_idle` (:5093) and `shutdown_state` (:5110): the end-of-turn and
  end-of-server state changes, both notifying the condition variable.
- `response_frame` / `error_frame` / `notification` (:5246-5256): the three
  frame builders.
- In `live.rs`: `LiveModel` (:85, one Basalt call per step with the retry
  schedule), `LiveSummarizer` (:308, the compaction call — `on_demand` and
  `automatic` carry the session's interrupt flag so an interrupt cuts a
  summary mid-flight), `TimedTools` (:425, the tools timed, stopping on the
  stdin flag), `opening_conversation` (:529, the opening messages and their
  dsh `source.kind` vocabulary), `runtime_context` (:583), `bogota_now_civil`
  (:645, UTC-5 all year) and the constants `SERVE_DEFAULT_MAX_STEPS` (1000)
  and `DEFAULT_EFFORT` ("low").

## One real example, start to end

The client wants a turn in session `s1`. It sends, one line each:

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"cwd":"/home/jk/work","provider":"basalt","model":"qwen4-35b-a3b-nvfp4"}}
{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"s1","contentBlocks":[{"type":"text","text":"list the files"}]}}
```

1. `handle_initialize` checks the fields, canonicalizes `/home/jk/work`,
   records the route, and answers `{"serverInfo":{"name":"dsh-rs",...}}`.
2. `handle_prompt` validates, sees `s1` is new, records
   `s1 -> /home/jk/work`, `pending[s1] = 1`, adds `s1` to `running`, and
   sends on the wire, in this order: the `session.status` `"running"`
   notification, the receipt `{"messageId":"<uuid>"}`, then the
   `WorkItem::Prompt` on the channel.
3. The dispatcher sees `s1` for the first time: it creates the queue, sets
   the worker-alive flag, and spawns the worker. The item arrives; the worker
   claims it (`pending[s1] = 0`, condition variable notified — a waiting
   `session/wait` would re-check here and stay asleep, the turn is running).
4. `ensure_runtime` builds the conversation — the task plus the three dsh
   openings — and the `SessionWriter`, which creates the session log under
   the session root and attaches the listener. `turn_opening` returns the
   openings; `run_turn` clears the flags, sets the pulse to `model`, and the
   loop of chapter 1 starts.
5. During the turn every logged event becomes a `session.event`
   notification; if deltas are on, stream pieces become `session.delta`
   notifications; a tool call enters the tool phase of the pulse with its
   name as detail.
6. The turn ends; the pulse goes idle; the queue is empty, so `mark_idle`
   removes `s1` from `running` and sends the `session.status` `"idle"`
   notification. The worker parks on the queue.
7. A client `session/wait` for `s1` — parked on the condition variable since
   before — wakes on that notification, sees `pending = 0` and not running,
   and answers `{}`.

## The decisions behind it

Only the ones the code comments explain:

- **Receipt before wake** (serve.rs:1430-1433): waking the worker first lets
  a fast turn put its first event in front of the receipt; dsh's order is
  status, receipt, then events.
- **The reader never blocks on a turn** (:28-29, :1458-1459): waits run on
  their own thread so approval answers keep arriving mid-turn.
- **Interrupt answers at once** (:39-47): it never waits on the worker; the
  worker notices the flag at the next boundary. An interrupt of an idle
  session is not an error.
- **Approvals fail closed** (:57-60): an error answer, a closed stdin or an
  unknown outcome rejects the ask, as dsh does without an answerer.
- **The worker-alive clear lives in `Drop`** (:480-484): a panic unwinds the
  thread, so the clear after `worker_loop` never ran; the guard runs on both
  paths.
- **`meta.json`, never the log** (:105-111): the sessions task writes a
  small file beside the log, written to a temporary file and renamed, so the
  log stays append-only and a resume is byte-identical.
- **One writer per log** (:4314-4316): the resume attaches under the log's
  file lock; a log another process holds open is an error, not a second
  writer.
- **The dispatcher shuts the state down once** (:3146-3151): a worker must
  not do it itself, because one worker ending would silence the others.
- **The delta channel is attached even with deltas off** (:4667-4670): the
  interrupt path still needs the accumulated partial state; the wire stays
  byte-identical.
- **A length rejection is not retried in the model** (live.rs:225-227): the
  loop handles that one — compaction, then one retry.
- **The steered inbox empties at the turn's start and end** (:4625-4627,
  :4797-4799): a text that queued for a turn that never ran or is already
  over is never joined.

## What can go wrong, and what the code does then

- **A malformed line**: a -32700 parse error frame; the server keeps running
  (dsh ignores such lines; dsh-rs answers them, as the task requires).
- **An unknown method**: -32601, never a silent success.
- **A prompt before `initialize`**: the error "SDK server is not
  initialized". A prompt whose `cwd` differs from the session's recorded one
  is refused by name.
- **A resume that cannot be rebuilt** — no header, a corrupt middle line, a
  compaction range the log does not carry, an unknown id, a folder that no
  longer exists, a log another process holds: an error frame naming what is
  missing, and nothing is created on any of those paths.
- **A compact of a session the server does not have open**: an error, never
  a "nothing" — the comment (:3655-3660) says a "nothing" reply would read
  as success and hide that the session was never opened.
- **A failed model call**: the retry schedule waits 0.5, 1, 2, 4 and 8
  seconds (live.rs:46-54); the last failed attempt ends the step with the
  error. Both stop flags end a retry wait at once.
- **stdin closed**: pending approvals are rejected, queued prompts drop,
  every running turn stops before its next model or tool step with its
  `turn/end` logged, jobs are torn down with `owner disposed` settlements
  logged, and the process exits 0.
- **A snapshot, a diff, or a library refresh failure**: one line on stderr;
  the turn carries no report and never fails for it.
- **A panic in the reader or the dispatcher**: a bug — the process dies with
  the panic (:716-718). A panicked worker leaves its alive flag false via
  the guard.
- **`ensure_runtime` or `turn_opening` fails** (a broken fixture or clock):
  one stderr line, the turn is skipped, and the session goes idle again.
- **A failed stdout write**: ignored — the client is gone, and the process
  exits on stdin close anyway.