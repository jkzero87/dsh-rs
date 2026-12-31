# Chapter 9 — The engine's HTTP side

Sources read for this chapter: `crates/engine-server/src/bin/engine-server.rs`
(671 lines), `crates/engine-server/src/lib.rs` (1047 lines),
`crates/engine-server/src/repeat.rs` (115 lines),
`crates/engine-wire/src/lib.rs` (1487 lines) and
`crates/engine-wire/src/sse.rs` (1113 lines), read on 2026-12-31.

## What this part is for

- `engine-server` is the small HTTP server that speaks OpenAI-style chat
  completions to the outside world, and speaks the engine's own line protocol
  (PROMPT, BGEN, BT, BDONE...) to the model process on the inside.
- `engine-wire` is the wire layer: it builds the PROMPT and BGEN commands from
  a chat request (`prompt_cmd`, `bgen_cmd`), checks the request before it is
  queued (`validate`), and turns every engine stdout line into the SSE bytes
  the client sees (`ChatStream` in `sse.rs`).
- A request comes in over HTTP, is queued, and is served one at a time by a
  single driver thread; the reply streams back as SSE pieces the moment they
  land, with no buffering.
- Cancellation has no watchdog: the response body carries a `CancelToken`, and
  when the body drops (the client left) the token cancels its own run at once.
- Together they answer one question: how does a chat request travel from a TCP
  socket to the engine process, and how does the streaming reply travel back.

## The big picture

Two pieces, one thread pair. The HTTP server (bin `engine-server.rs`) owns the
socket side; the `Driver` (lib.rs) owns the engine process side. They meet at
a queue of `Job`s.

```
 client (curl, agent, ...)
   |  HTTP: POST /v1/chat/completions  (stream=true, Bearer key)
   v
 hyper serve_connection  (one task per connection, keep_alive=false)
   |  handle(): route + key check, JSON check, stream flag,
   |  render + validate, 400 on any bad field
   v
 Job { request, pieces: mpsc::Sender, token: CancelToken }
   |  std mpsc queue (unbounded)
   v
 driver thread (one request at a time)
   |  Driver::chat_stream_token
   |    IMAGE lines (if images) -> PROMPT -> PMATCH -> BGEN
   |    read engine lines: BADM, BT, BDONE, ERR ...
   |    each line -> ChatStream.line() -> SSE bytes
   v
 pieces.blocking_send(piece)  (bounded channel, 64 slots)
   |
   v
 ChanBody (the hyper response body) polls the channel
   |  each frame written to the socket as it lands
   v
 client sees SSE chunks, then data: [DONE]
```

Terms used below, explained once:

- **SSE** (server-sent events): a plain-text HTTP response where the body is a
  sequence of `data: {json}\n\n` lines. The OpenAI streaming shape; the stream
  ends with `data: [DONE]`.
- **hyper**: the Rust HTTP library used here. A `Body` is a stream of frames
  the server pulls one by one and writes to the socket.
- **BGEN / PROMPT / BT / BDONE / BADM**: the engine's own line protocol on
  stdin/stdout. PROMPT sends the rendered prompt and gets a slot handle back;
  BGEN starts generation; BT lines carry reply tokens; BADM says the prompt
  read ended; BDONE closes the block with its figures.
- **slot / handle**: the engine holds the prompt in a "slot" under a number
  (the handle); later commands name that handle.
- **token / cancellation**: a `CancelToken` is one boolean per request. The
  driver thread checks it; the response body sets it when it drops.

## How it works, step by step

### 1. Startup

`main()` (bin/engine-server.rs:228) parses args with `parse_args`, reads the
API key file (exit 2 if missing or empty), then spawns the **driver thread**
before the listener goes up. `driver_loop` calls `Driver::spawn(&engine_cmd)`,
which starts the engine process, waits for its `READY` line, parses the
`context=` size from its `INFO` lines, and loads the tokenizer from
`DSH_TOKENIZER_DIR`. A failed engine start is a failed startup (exit 1), not a
500 on the first request: the main thread blocks on `ready_rx.recv()` until
the driver answers. Then `serve()` binds the TCP listener and starts accepting.

Two background threads come with `Driver::spawn` (lib.rs:229-261): a **reader
thread** that owns the engine's stdout and forwards whole lines into an mpsc
channel (so a slow consumer never blocks the engine), and a **stderr drain**
that prints every engine stderr line to the server's stderr as it arrives and
keeps the last 200 in memory (`STDERR_KEEP`).

### 2. A connection and its request

`serve()` accepts a TCP connection, sets `TCP_NODELAY`, enters the connection
counter (`Conns::enter`) and spawns one task per connection. hyper's http1
builder runs with `keep_alive(false)`: a connection serves exactly one request
then ends, so a client that keeps its socket open cannot hold the task after
its answer.

`handle()` (bin/engine-server.rs:448) does the checks in this order:

1. Route: `GET /v1/models` or `POST /v1/chat/completions`; anything else is
   404.
2. `Authorization: Bearer <key>` compared against the key file's content; a
   wrong or missing key answers 401. The key is never logged.
3. `/v1/models` answers the model list with `context_length` (the engine's
   reported context) and stops there.
4. The body is collected with `collect_body`, rejecting above `BODY_LIMIT`
   (64 MiB) with 413; broken JSON answers 400.
5. `stream` must be `true`; `false` or missing answers 400 ("this server
   answers stream=true requests only").
6. If the request names no `model`, the server's own name is filled in.
7. `engine_prompt::render(&value)` is run first (the prompt body must render);
   then `engine_wire::validate(&value, &engine_wire::ORACLE_SERVER)`. Both
   answer 400 with the check's own text. This happens **before** the job is
   queued, on purpose: the builders panic on a bad field and a panic in the
   release profile aborts the process, killing the server for every client
   (comment at bin/engine-server.rs:513-518).

### 3. Queuing the job

If the checks pass, `handle()` creates a bounded tokio channel
(`PIECE_QUEUE` = 64 slots) and a fresh `CancelToken`, sends a
`Job { request, pieces: tx, token }` into the queue, and returns a 200
response with the SSE headers (`content-type: text/event-stream`,
`cache-control: no-cache`, `x-accel-buffering: no`) and a `ChanBody` holding
the receiver, the token and a `Driver` clone. If the driver's receiver is
gone, it answers 500 "the engine driver is gone".

### 4. The driver serves one request at a time

`driver_loop` (bin/engine-server.rs:324) loops on `job_rx.recv()`. For each
job it calls `Driver::chat_stream_token(&request, token, &mut |piece| ...)`,
whose sink is `pieces.blocking_send(...)`. The driver thread blocks on that
send; the send fails when the client is gone, the sink returns false, and the
driver closes the run itself (step 6). `blocking_send` is used because the
driver is a plain thread with no async runtime.

Inside `chat_stream_token` (lib.rs:406), in order:

1. **Skip check**: a token already cancelled skips the job — nothing reaches
   the engine. A stop line before its BGEN would be ignored by the engine, so
   the job is skipped instead (comment, lib.rs:382-384).
2. **Images** (E6d): for each image, an `IMAGE <nbytes>` line with the bytes
   follows; the engine answers `IMAGE <key> <n_rows>`. An `IMAGE ERR` line
   ends the request with that text (nothing held yet, nothing to free).
3. **PROMPT**: `engine_wire::prompt_cmd` renders the request body and writes
   `PROMPT {len}{header_words}{images}\n{body}`; the reply `PROMPT <handle>
   <ntok>` names the slot and the prompt's token count.
4. **PMATCH** is asked once (`pmatch`), then **BGEN**: `bgen_cmd` builds
   `BGEN 0 {left}{keys} #{handle}` with the sampling keys, the grammar key
   and the max_new. The driver frames it with a trailing newline (the engine
   reads stdin line by line).
5. **Activation**: right after the BGEN is written, the run is set as the
   active one under the `active_run` lock, still "in prefill". A token
   cancelled before activation gets its STOP here.
6. **The line loop**: every non-diagnostic engine line (`read_protocol_line`,
   which skips INFO/CONV/TRACE-style lines via `is_diag`) is fed to
   `ChatStream::line()`. An `ERR` line ends the request: deactivate, PFREE,
   return the error. A `BADM 0` (the run was cancelled with STOP) closes it;
   a `BADM 1/2` admits the slot and flips the run to decoding, under the same
   lock that protects `active_run`. The events the stream produces are handed
   to the sink; a false sink means the client left (step 6 below).
7. **Close**: `BSTOP 0` then `PFREE {handle}`, exactly as the recording does;
   the engine answers neither.

`ChatStream` (engine-wire/src/sse.rs:226, `line()`) is the reply state
machine: `BT` lines carry token ids — each is pushed through the reply parser,
which emits Reasoning/Text/ToolStart/ToolArgs events; `BDONE` parses the block
figures, checks the token count against what was fed, and emits the finish
chunk (finish_reason, usage, timings) plus `data: [DONE]`. Stop ids end the
reply (counted, never fed). A `BP` line carries no token and yields nothing.

### 5. Streaming the pieces back

Every piece the sink accepts goes into the bounded channel; `ChanBody`
implements hyper's `Body` by polling the receiver
(`poll_frame` -> `poll_recv`) and returning each piece as one data frame. The
sink's `blocking_send` fails when the channel is closed or the receiver is
dropped; the body is dropped when hyper finishes the response or the
connection ends.

### 6. Cancellation, the no-watchdog way

The `ChanBody` holds the request's `Arc<CancelToken>` and a `Driver` clone.
When it drops — client gone, connection ended, or run finished — its `Drop`
calls `driver.cancel_run(&token)` (bin/engine-server.rs:149-153).
`cancel_run` (lib.rs:765) marks the token cancelled, then under the single
`active_run` lock checks whether this token's run is the driver's active one:
if yes and the run is in prefill it writes `STOP` (the engine ends the run
with `BADM 0 0` and no BDONE); if decoding it writes `BSTOP 0` (the engine
answers with a cancelled BDONE). The check is under the same lock that flips
the run to decoding on BADM, so a stop line can never land on another
request's run, and the shape can never disagree with the BADM handler.

The driver side of the same story: the sink in `driver_loop` returns false
when `pieces.blocking_send` fails; the driver then closes the run itself —
`BSTOP 0`, drain lines to the cancelled BDONE (or to an ERR line the engine
answers instead), `PFREE`, return (comment, lib.rs:700-706). There is no
watchdog thread anywhere in this path.

### 7. Engine death

When the engine closes its stdout (or a write to its stdin fails), the driver
sets `engine_gone`. `driver_loop` then sends `true` on the `dead` watch
channel, drops every queued job's sender (ending their bodies), and breaks.
`serve()` stops accepting on `dead.changed()`, waits for all connections in
flight (`Conns::wait_empty` — the notify is registered before the count is
read, so a leave between the two is never missed), and `main` exits 3. The
engine's stderr lines were forwarded as they arrived, so nothing is re-printed.

## Important types and functions

bin/engine-server.rs:

- `Config`, `parse_args` (618): command line — `--listen`, `--api-key-file`,
  `--model-name`, `--think-stop`, and the engine command after `--`.
- `State` (70): the key, model name, `max_context`, the job sender, a Driver
  clone and the connection counter, shared by every connection task.
- `Conns` (88): in-flight connection counter with a `Notify`; `wait_empty`
  blocks until zero.
- `Job` (128): one chat request: the JSON, the pieces sender, the token.
- `ChanBody` (138): the streaming response body — polls the channel, cancels
  its run on drop.
- `RespBody` (157): either a `Chan` or one fixed block (`Full`), so every
  branch of `handle` returns one response type.
- `handle` (448): routes, key, body checks, queue the job, build the SSE
  response.
- `collect_body` (560): reads the request body, rejects above 64 MiB.
- `error_response` / `json_response` / `error_chunk` (590/602/299): the JSON
  error bodies and the last-piece SSE error (IMAGE ERR becomes a 400-shaped
  message, anything else a 500).
- `driver_loop` (324): the driver thread; one request at a time, blocking.
- `serve` (395): bind, accept, spawn tasks, handle the death signal.
- `BODY_LIMIT` (58): 64 MiB. `PIECE_QUEUE` (60): 64.

lib.rs (engine-server):

- `Driver` / `Inner` (64/76): the handle and its shared state — stdin, the
  lines channel, tokenizer, config, the active run, `engine_gone`,
  `think_stop`, `slices`. Cloning shares the process; the last clone's drop
  sends `QUIT` and waits (`impl Drop for Inner`, 1032).
- `CancelToken` (119): one boolean per request.
- `ActiveRun` (106): the token plus the `decoding` flag, guarded by one lock.
- `FiresWaiters` / `DeactivateRun` (170/186): drop guards — fire first-BT
  waiters, clear the active run — on every path a chat ends.
- `Driver::spawn` (200): start the engine, wait READY, parse context, load
  the tokenizer, spawn the reader and stderr threads.
- `Driver::chat_stream_token` (406): the whole run, tied to a token.
- `Driver::chat_stream` / `chat` (370/350): the same run without a real
  token / collecting into one Vec.
- `Driver::cancel_run` (765), `cancel` (750), `engine_gone` (793),
  `engine_stderr_tail` (800), `on_first_bt` (814), `last_engine_line` (822),
  `engine_stderr` (829): cancel now / BSTOP directly / death flag / stderr
  tail / first-BT waiter / debug accessors.
- `set_think_stop` (340): the repeat-watching switch; returns whether the
  engine can do it (needs `more_grammar=1`).
- `read_protocol_line` (851), `read_prompt_reply` (872), `read_image_reply`
  (906), `pmatch`/`read_pmatch_reply` (935/942), `read_more_reply` (961):
  the protocol readers.
- `is_diag` (149): which stdout lines are diagnostics, skipped by the loop.
- `badm_code` (1004), `bgen_with_max` (1013): parse a BADM code / rebuild a
  BGEN line with another max.
- `repeat::Repeats` (repeat.rs:19): the repetition watch — windows of 200
  words, runs of 3, a window is poor under 0.75 new, two poor windows after
  6000 characters mean the thought repeats.

engine-wire/src/lib.rs:

- `WireConfig` (40) and the two constants `RECORDED_SERVER` (73),
  `ORACLE_SERVER` (97): the server flags; the driver uses ORACLE_SERVER with
  the context the engine reported.
- `prompt_cmd` (229), `bgen_cmd` (266), `gent` (123): the PROMPT/BGEN/GENT
  lines byte-identical to Basalt 0.9.0.
- `validate` (311): every builder-time panic as an `Err`, checked in bgen_cmd's
  order; the server calls it before queueing.
- `images` (361) + `image_bytes` (372) + `b64_decode` (387): image sources are
  data: URLs with base64; any other source is an error.
- `request_max_tokens` (299): the request's own max_new before the budget
  narrows it; the budget-wrap check counts against it.
- `thinking_on` (786), `early_close_effort` (760), `budget_of` (895),
  `grammar_key` (925), `sampling_keys` (627): the field readings bgen_cmd and
  the driver build on.

engine-wire/src/sse.rs:

- `ChatStream` (75): one per request; `line()` (226) is the entry point.
- `push_token` (477): count, stop-id scan, `</think>` boundary, parser feed.
- `push_events` (507): events to SSE chunks — the opening chunk, reasoning,
  text, tool calls.
- `push_bdone` (678): the finish chunk (usage, timings, finish_reason), the
  count check, `data: [DONE]`.
- `continue_after_thinking_end` (414): the figures when the reply continued
  after a closed thinking.
- `PromptInfo` (51), `with_prompt_info` (211): the prompt figures from the
  PROMPT reply and RESUME/REUSED lines.

## One real example, start to end

The flow below is the one the code runs; the numbers in it are illustrative,
the shapes are the real ones.

A client sends `POST /v1/chat/completions` with a Bearer key and
`{"stream": true, "messages": [...], "reasoning_effort": "medium"}`.

1. `handle` accepts the route and the key, parses the JSON, sees
   `stream=true`, fills no model (the client named none), runs `render` and
   `validate` — both pass — creates the channel and token, sends the Job, and
   returns 200 with `text/event-stream` and a `ChanBody`.
2. The driver thread takes the Job. `chat_stream_token` sees the token is not
   cancelled, finds no images, and writes the PROMPT line built by
   `prompt_cmd` — `PROMPT 1234 plain=0:1234\n<body>` — and reads back
   `PROMPT 0 1234`: slot 0, 1234 prompt tokens.
3. `pmatch(0)` asks once; then `bgen_cmd` builds
   `BGEN 0 4096 temperature=1 top_p=0.95 top_k=20 grammar=... #0` (the keys
   from the ORACLE_SERVER defaults; 4096 is min of the request's max_new and
   the context room) and the driver appends `\n` and writes it. The run is
   activated, decoding=false.
4. Lines arrive. `PMATCH 0 0:0` is skipped by the loop (diagnostic), then
   `RESUME 0 1234 ...` and `BADM 0 1`: the run flips to decoding under the
   lock. Then `BT 0 9521 7731 ...`: each id goes through `push_token`; the
   parser opens the thinking block, so events are Reasoning text;
   `push_events` sends the opening chunk and a
   `{"reasoning_content": "..."}` chunk per event.
5. The reply leaves the thinking and ends: `BDONE 0 512 stop 812.3 ...`. The
   stream is not inside the thinking, so no continuation opens;
   `push_bdone` emits the finish chunk (finish_reason "stop", usage, timings)
   and `data: [DONE]`. The run is deactivated; the driver writes `BSTOP 0`
   and `PFREE 0`.
6. Every piece went through the sink into the channel; `ChanBody` polled them
   out and hyper wrote each frame to the socket. The sender dropped when the
   driver loop finished, so the body ends cleanly. The client saw a normal
   OpenAI stream.

If the client had disconnected at step 4: `ChanBody` drops, `cancel_run`
writes `BSTOP 0` (decoding), the engine answers a cancelled BDONE, and the
driver's next sink call fails (or the drain path takes over); the run is
closed, the slot freed. Nothing hangs.

## Decisions the code explains

- **No buffering**: every piece is written as it lands; the driver thread
  blocks on `blocking_send` and a failed send is the cancel signal
  (bin/engine-server.rs:4-9). No watchdog thread exists.
- **One request at a time, one dedicated thread** (bin 1-3): the engine
  protocol is one run at a time; the queue keeps the HTTP side independent of
  it.
- **Render and validate before queueing** (bin 513-518): the builders panic on
  a bad field; a panic aborts the release process for every client, so the
  400s are made here instead.
- **A cancelled token skips the job** (lib 382-384, 412-415): a stop line
  before the run's BGEN would be ignored by the engine, so skipping is the
  only safe answer.
- **One lock decides cancel shape** (lib 754-770): STOP vs BSTOP is decided
  under the same lock that protects the active run and flips decoding on
  BADM, so the two can never disagree and a stop never lands on another run.
- **The drain ends on BDONE or ERR** (lib 709-713): waiting for a BDONE that
  never comes (the engine answering the BSTOP with an error) would block every
  later request.
- **The sender is dropped before the death drain** (bin 367-374): `pieces`
  would otherwise live past the blocking drain loop and the channel would
  never close, leaving the body hanging.
- **`keep_alive(false)`** (bin 421-424): a client keeping its socket open
  cannot hold the connection task — and the exit path waiting on it — after
  its answer.
- **Enter before spawn** (bin 409-413): the connection counts from the moment
  accept returns it, so `wait_empty` can never see an empty registry while a
  connection still exists.
- **think-stop watches only unseeded runs at effort low/high, on slices**
  (lib 478-482): a seed rules the watch out, every run draws from the seed's
  start again.

## What can go wrong, and what the code does

- **Wrong or missing key**: 401, the key is never logged.
- **Bad JSON / stream=false / no stream flag**: 400 with a JSON error body.
- **A field the builders would panic on**: caught by `validate` before queue,
  answered 400 with the same text the panic would carry.
- **Body above 64 MiB**: 413.
- **The engine fails a request and is still alive**: one last SSE piece
  carrying the error (no `[DONE]` follows), then the body ends; `IMAGE ERR`
  becomes a 400-shaped message, anything else a 500.
- **The client leaves**: the body drop cancels the run at once (STOP or BSTOP
  by the run's shape); a queued job whose token was already cancelled is
  skipped, nothing written to the engine.
- **The engine dies**: `engine_gone` is set (stdout closed or stdin write
  failed); the driver ends every queued body as it is met, signals death, the
  server stops accepting, waits for connections in flight, exits 3. The last
  stderr lines were already forwarded to the server's stderr.
- **An ERR line from the engine mid-run**: the run is deactivated, the slot
  freed (PFREE) where a slot exists, and the error returned — the driver loop
  then answers 400/500 as above.
- **The driver thread dies before becoming ready**: exit 1 with a message
  (bin 258-261).
- **The engine's INFO lines carry no context=**: spawn fails with an error
  (lib 290-292), the server never starts.

Not clear: what the engine answers to a `BSTOP` while its stdin write is
already broken (lib 774-778), and whether clients rely on the stderr order.