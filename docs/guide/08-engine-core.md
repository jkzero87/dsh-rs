# Chapter 8 — The engine's serve loop

Sources read for this chapter: `crates/engine-core/src/serve.rs` (1415 lines),
`crates/engine-core/src/api.rs` (1002 lines) and `crates/engine-core/src/conversation.rs`
(887 lines), read on 2026-12-31. `crates/engine-core/src/park.rs` is read where the
serve code calls into it.

This chapter is about the model engine's own side of the wire. Chapter 5 covered the
agent's server (the app protocol); this one covers how the engine process answers a
driver, one request at a time, and how it remembers a conversation between requests.

## What this part is for

- `engine-core` is the Rust side of the model engine (the code calls it "E5"): a safe
  wrapper over the C++ engine's function-pointer table.
- `serve.rs` speaks Basalt's line protocol: one command per line on stdin, one reply
  per line on stdout, one request served at a time.
- `api.rs` is the safe side: the C struct as `repr(C)`, an `Engine` wrapper whose
  methods return `Result<_, String>`, and `generate`, a one-shot greedy driver.
- `conversation.rs` keeps one conversation on one slot across runs, so a run whose
  input continues the last one reads only what it must.
- Together they answer two questions: how a request becomes tokens, and how the
  memory of a conversation is reused.

## The big picture

A **token** is one piece of the model's vocabulary; every token has an **id** (a
number). A **slot** is one conversation the engine holds memory for; the serve loop
uses slot 0 only. **KV** is the key-value cache: per position, what the engine has
already read, so it does not recompute it. The **recurrent state** is the model's
internal running state; it cannot be rewound, only saved and restored.

```
 caller (the driver: engine-server's chat_stream_token, parsed by engine-wire's sse.rs)
   |  stdin: one command per line
   v
 listener thread "e5-listener"  (serve.rs: listen)
   |  reads lines, parses commands, reads bodies with read_exact
   |  STOP / BSTOP: set the current cancel flag at once, never queued
   |  QUIT / end of input: set the flag, drop the sender -> channel closes
   |
   +--- mpsc channel, arrival order --->  worker (the thread serve() was called on)
                                            the only thread that touches the engine
                                            |
                                            v
                                          Conversation (conversation.rs), slot 0
                                            |  resume point, prefill, decode windows
                                            v
                                          Engine (api.rs) --> the C api (native/e5)
                                            |
   caller <------ stdout: one reply line per answer <----- worker
```

Two threads, one rule. The listener owns the reader and never touches the engine. The
worker owns the engine, the conversation and the writer. The module header states the
rule: "The calling thread is the worker and the only one that touches the engine".

The commands on the wire (from the module header): `PROMPT <len>` plus exactly `<len>`
bytes of body, `IMAGE <len>` plus `<len>` bytes, `PMATCH`, `PFREE`, `MORE <handle>
<len>` plus `<len>` bytes, `BGEN 0 <max> <keys> #<handle>`, `STOP`/`BSTOP`, `QUIT`. A
**handle** is a number the caller picks for its prompt; the engine holds the prompt
under it until `PFREE`. A bad command or an engine error answers `ERR <text>` on one
line and the loop goes on.

## How it works step by step

### 1. Startup (`serve`)

`serve(engine, tokenizer, reader, writer, context, eos, drafts)` does these in order:

1. `engine.prepare(0)` — take the memory the session will hold.
2. Write `INFO context=<n> batch_slots=1 engine=dsh-e5 more_grammar=1`, then
   `READY <context> stop`. The `more_grammar=1` word is there because a run after a
   `MORE` carries the grammar on from where the reply was, so a caller may cut a reply
   anywhere and go on.
3. Read the environment once: `E5_WINDOW_LOG` (a path; every ended run appends one
   JSON line to it), `E5_IDLE_VRAM_MIB` (an idle engine gives VRAM back), and the park
   budget via `park::park_budget_mib()` (`E5_PARK_MIB`, missing means 4096, 0 turns
   parking off).
4. Look up the stop ids and the `<|image_pad|>` id once, not per request.
   `StopIds::lookup` asks the tokenizer for `<|im_start|>` as a special segment and
   "system" and "assistant" as plain ones, each exactly one token. A token that is not
   one token gives `None`, and that part of the stop rule is off.

Then the worker loop: `rx.recv()` for the next command, or `rx.recv_timeout(500ms)`
when idle VRAM is on — on timeout the worker calls `engine.vram_keep(0, mib)` between
commands. The header says the check never runs during a run.

### 2. The listener (`listen`)

The listener reads one line at a time and decides what it is:

- Empty lines are skipped. `QUIT` ends the loop.
- `STOP` and `BSTOP` call `set_current`: the current cancel flag is set at once. They
  are never queued, because a cancel must reach the running read while it runs. The
  engine's `prefill` call takes the flag as a raw pointer and checks it atomically at
  a chunk's end.
- `PROMPT <header>`: `parse_prompt_header` reads `<len> [plain=a:b,...] [cut=c,...]
  [images=k,k]`. The length is the first word that parses whole and carries no `=`.
  The listener then reads exactly `len` bytes of body with `read_exact` and sends the
  whole thing to the worker. A header that does not parse becomes `PromptFail`, and
  the worker answers `PROMPT ERR <text>` — not a plain `ERR`, because the driver reads
  a `PROMPT` reply or a `PROMPT ERR`; a plain `ERR` here would hang it.
- `IMAGE <len>`: if `len` is over 64 MiB the listener reads the bytes and drops them,
  then sends `ImageFail`. Otherwise it sends the body.
- `PMATCH <handle>` / `PFREE <handle>` / `MORE <handle> <len>` + body / `BGEN ...`:
  parsed and sent. Each `BGEN` gets its own fresh cancel flag (`Arc<AtomicI32>`), and
  the listener makes it the current one before sending.
- Anything else becomes `Command::Unknown`; the worker answers `ERR unknown command`.

When the loop ends (`QUIT`, end of input, read error, or a send that fails) the
listener sets the current flag one last time and the sender drops, which closes the
channel; the worker's `recv` then fails and the loop ends.

### 3. The worker: `PROMPT` becomes ids

`encode_prompt` turns the body bytes into token ids. The body is cut into segments at
0, the `cut=` offsets and the length. A segment is **plain** when its exact range is
in the `plain=` list, **special** otherwise. Special segments let token type 3/4
literals through — things like `<|im_start|>` — the way the tokenizer's `encode` doc
says. Each segment is pre-tokenized on its own. An empty prompt is an error.

Then `with_images`: for each `images=` key it looks the image up in the `ImageCache`
(a map of key to encoded rows, in order of last use, capped at 512 MiB total; the
oldest leave first, never the newest). Each key's mark replaces one `<|image_pad|>` id
in order, repeated `n_rows` times; the blocks come out sorted by position. The result
is a `HeldPrompt { ids, reply_from, images }`, stored in the `held` map under a fresh
handle. The reply is `PROMPT <handle> <n>`.

The `IMAGE` command is the cache's fill side: the worker hashes the bytes (FNV-1a 64,
as 16 hex digits), answers from the cache on a hit, or calls `engine.encode_image(0,
bytes)` on a miss and inserts the rows.

### 4. The worker: `BGEN` becomes tokens

`BGEN 0 <max> <keys> #<handle>` is the request that runs. The worker does:

1. `sampling_of(keys)`: reads `temperature`, `top_p`, `top_k`, `min_p`, `seed`.
   Temperature 0 or less (the default) gives `None`: every window is the greedy call
   it always was. A bad value is an `ERR BGEN` line. Unknown keys that would change
   the text get one notice on stderr per key per process.
2. The held prompt is looked up by handle. The grammar key, if any, goes to
   `grammar_start` before the run: `grammar_begin` sees the prompt alone, and the
   reply part is fed to the guard token by token, so the run goes on in the state the
   reply had. A refusal answers `ERR grammar` and no run happens.
3. `cap` = `max` clipped to the room left (`context - n`). `im_start_stops` finds the
   stops: it scans `<|im_start|>` positions from index 1, skips one whose next token
   is `system` (a run of system turns is one prompt), and takes the first other one at
   or past 2048 tokens (`FIRST_STOP_MIN`) when it does not open the reply
   (`assistant`). The last stop is the last `<|im_start|>` above 0.
4. `park_flow`: if the input does not continue the live conversation, the current one
   may park in the drawer (RAM) and a parked one may come back. When the input
   continues it, no new engine call happens at all.
5. `conversation.run(...)` with a `RunOptions` and a callback. The callback writes the
   wire lines: `RESUME <pos> <n> <cap>` when the run resumes, `BADM 0 2` after the
   `DONE` line when the read is over, and `BT 0 <ids>` per decode window.

When the run ends the worker writes `BDONE 0 <tokens> <word> <decode_ms> ...` (word:
`stop`, `length` or `error`), or a `DONE` line with `cancel` plus `BADM 0 0` when the
read was cancelled. It then writes one summary line on stderr (`run_line`), appends
the window log if on, and stores `LastRun { handle, tokens, finish, more_done }` so a
later `MORE` can extend the handle. A parked one that is a prefix of the new live is
dropped. `grammar_end` goes after every run, also after an error or a cancel.

### 5. Inside `Conversation::run`: how memory is reused

The module header states the idea: "The positional KV below a position stays valid,
so a run whose input continues the conversation reads only what it must; the
recurrent state cannot be rewound, so the run takes snapshots of it at the stops it
names and restores one when it resumes."

`run_inner` does, in order:

1. Checks: images sane (`check_images`), input not empty, sizes fit `i32`. If the
   cancel flag is already set, the run returns `Cancel` at once with no engine call.
2. The resume point: `resume_at(live, snapshots, input)`. If the input starts with
   all of `live` (and `live` is not longer than the whole input), the resume point is
   `live.len()`. Otherwise it is the largest snapshot position inside the common
   prefix of `live` and `input`, else 0.
3. Room and state: `max_window`, `kv_back(n + w)`, and when the point is below
   `live.len()` a `state_restore` of the snapshot at that point. Then `trim_kv`,
   `kv_trim`, `kv_room_take`.
4. Snapshots past the resume point leave; `live` truncates to it.
5. The read: from the resume point to `n - 1`, in parts that end at each stop between
   them. Each part goes through `read_parts`: text up to the next image goes to
   `prefill`, the image to `prefill_image` whole, then text again. After a part that
   ends at a stop, a snapshot goes there (`take_snapshot`). The cancel flag goes to
   every `prefill`; when it is set the read is unknown, so the run restores the
   newest kept snapshot instead (`cancelled_read`).
6. `end_prompt`, then the decode loop. Each window is the carried token plus the
   drafter's proposals (`draft`), verified in one `decode` call; the accepted prefix
   is kept; `decode_kept` commits the rows the window keeps. A generated token in
   `eos` ends the run with `Stop`. The first window decodes the last input token: it
   was never prefilled.
7. `live` is what the engine consumed: every input token but the prefill's stop, plus
   every generated token but the last one, "which was never fed". With nothing
   generated, the last input token never went through a window either.

The snapshots rule: at most 3 (`MAX_SNAPSHOTS`). A save at the same position replaces
in place; a new position at the limit removes the oldest of the others, and "the
first one always stays".

### 6. `PMATCH`, `PFREE` and `MORE`

`PMATCH <handle>` answers how much a run would reuse: `resume_at` over the held ids,
raised by the best parked point under the same `brings_back` rule the run follows.
The reply is `PMATCH <handle> 0:<tokens>`. `PFREE` forgets the handle, no reply.

`MORE <handle> <len>` extends a handle's held prompt with the last run's tokens and
the added text. It is valid only when the last run was for that handle, ended with
`stop` or `length`, and has not been extended yet. After `stop` the run's tokens lose
their end token; after `length` every token is kept. The text encodes as a special
segment, and a later `BGEN` on the handle resumes at the end of live, which holds the
whole conversation.

## Important types and functions

`serve.rs`:

- `serve` — the entry point: startup, the worker loop, the command branches.
- `listen` — the listener thread: parse, read bodies, cancel flags, channel.
- `Command` — one command from the listener to the worker, in arrival order.
- `encode_prompt` — body bytes to ids, segment by segment (plain vs special).
- `parse_prompt_header`, `parse_image_len`, `parse_handle`, `parse_bgen` — the four
  header parsers of the wire.
- `ImageCache`, `image_key`, `with_images` — the image cache (512 MiB, last use) and
  the pad replacement of one prompt.
- `HeldPrompt` — one prompt held under a handle: ids, where the reply starts, images.
- `LastRun` — the last ended run, for `MORE`.
- `StopIds`, `im_start_stops` — the stop rule over `<|im_start|>` positions.
- `sampling_of`, `grammar_of`, `grammar_start` — the BGEN keys and the guard.
- `park_flow`, `park_current` — park the live conversation, bring a parked one back.
- `done_line`, `run_line`, `window_log_line`, `append_window_log` — the reply and log
  lines.
- `reply`, `send`, `oneline`, `set_current` — writing one line, the write-failure
  flag, one-line error text, the cancel flag.

`api.rs`:

- `E5Api` — the C api as `repr(C)`; the function pointers are nullable so the wrapper
  can refuse a half-filled api.
- `Engine` — the wrapper; every method checks the pointer, calls, and turns a nonzero
  answer into `Err(self.error_text())`, the text `last_error` left.
- `prefill` — read n tokens at pos; `total` is what the whole prompt still has to
  read, `more` says another part follows, `stop` is the cancel flag.
- `decode` — one window: picks after each row, optional logits, `own_drafts` and the
  sampling struct (`None` the greedy path).
- `decode_kept` — commit the window's kept rows; Qwen4-style models settle their
  recurrent state only here.
- `draft`, `own_window` — the drafter's proposals and the rows its own window may
  hold. A model with no drafter offers 0, which is not an error.
- `state_bytes`, `state_save`, `state_restore`, `cells_*`, `set_history` — the park
  side: save and restore the running state and the KV cells.
- `grammar_begin`, `grammar_end`, `grammar_scan`, `grammar_redraw`, `grammar_refine`
  — the guard.
- `encode_image`, `prefill_image` — images.
- `generate` — one-shot greedy generation: a new conversation, `run`, `close`.
- `top_k` — the highest logits, for `Run::top20`.

`conversation.rs`:

- `Conversation` — slot, `live` (tokens the engine consumed), `snapshots`.
- `run` / `run_inner` — one run; `run` empties both on any error: "a half-read
  conversation is never reused".
- `RunOptions` — what one run does: stops, images, `max_new`, `eos`, cancel, top20,
  drafts, grammar, sampling, window log.
- `Run`, `Finish`, `Event`, `WindowNote` — what a run produced, why it ended, what it
  told its caller along the way, and one note per window when logging is on.
- `Snapshot` — one checkpoint of the recurrent state: position and bytes.
- `resume_at` — where a run over `input` resumes (the rule above).
- `read_parts`, `cancelled_read`, `take_snapshot`, `snapshot_here`, `close` — the read
  mechanics.
- `check_images`, `image_mark`, `ImageBlock` — the image checks; the mark is the FNV
  hash folded to a negative `i32`, so it never passes for a token id.
- `Sampling` — the sampler's shape and seed; `None` or temperature 0 or less is the
  greedy path.

## One real example, start to end

A two-turn chat. Token counts are illustrative — the real ones depend on the
tokenizer — but every line and every call is the code's.

Turn 1. The driver sends:

```
PROMPT 19 plain=0:7
Hello, who are you?
```

The listener parses the header (`plain=[(0,7)]`, length 19), reads 19 bytes, sends
`Command::Prompt`. The worker encodes: segment `[0,7)` ("Hello, ") is plain, `[7,19)`
("who are you?") is special. Say that gives 8 ids. No images, so the ids stand.
`HeldPrompt { ids: 8 ids, reply_from: 8 }` goes under handle 1. The reply:

```
PROMPT 1 8
```

The driver sends `BGEN 0 256 #1`. The listener makes a fresh cancel flag, current. The
worker: `sampling_of` gives `None` (greedy); no grammar key; `cap` = 256 clipped to
room; `im_start_stops` finds no stop (no `<|im_start|>` past 2048); `park_flow` does
nothing (the live conversation is empty, the input trivially continues it). Then
`conversation.run`:

- `resume_at([], [], input)` = 0. `kv_back(8 + w)`, no state restore, trims.
- Read: no stops, so `read_parts` prefills `input[0..7]` at pos 0 (the last input
  token is left for the first window). The callback wrote `RESUME 0 8 <cap>` before
  the read.
- `end_prompt`, then the `DONE` line and `BADM 0 2` (`ReadDone`).
- Windows: each `decode` verifies the carried token plus drafts. Say the model
  generates 40 tokens and the 40th is an end token (`eos`). The worker wrote
  `BT 0 <ids>` per window.
- `BDONE 0 40 stop <decode_ms> ...` on stdout; one `e5: stop prompt 8 = 0 reused + 8
  read ...` line on stderr; `last_run = LastRun { handle: 1, tokens: 40, finish:
  Stop }`.
- `live` is now the 8 input tokens plus the first 39 generated ones: 47 tokens.

Turn 2. The driver sends the whole transcript again — first prompt, the assistant's
reply, and a new question. Say it encodes to 60 ids whose first 47 equal `live`.
Before the run the driver can ask `PMATCH 2`: `resume_at` sees the input starts with
all of `live` (47 <= 59), so the reply is `PMATCH 2 0:47` — the run would reuse 47
tokens. Then `BGEN 0 256 #2`: `park_flow` again does nothing (the input continues).
Inside `run`, `resume` = 47, and the read is only `input[47..59]` — 13 tokens prefilled
instead of 59. That is the reuse: the KV below position 47 was never recomputed.

## Decisions behind it

Only the ones the code's comments explain:

- Two threads, one engine. The header: the worker "is the only one that touches the
  engine"; the listener owns the reader and parses. A cancel must reach a running
  read, so `STOP`/`BSTOP` set the flag at once and are "never queued".
- `PROMPT ERR` and not `ERR`: "The driver reads a PROMPT reply or a PROMPT ERR; a
  plain ERR here would hang it."
- The park order mirrors the C++ side: `park_current` saves cells then state, "the
  order of session_swap.cpp swap_out"; the bring back restores cells, then state,
  then `set_history` over the last two tokens of live, "the order of session_swap.cpp
  swap_in".
- A park is a copy: "the card keeps the conversation as it is", so a run that does
  not continue it "still resumes at the shared beginning or at a snapshot, exactly as
  today".
- Why snapshots exist at all: the module header of `conversation.rs` — positional KV
  stays valid below a position, but "the recurrent state cannot be rewound".
- Why a failed run empties the conversation: "a half-read conversation is never
  reused". A grammar dead end also empties it, "because its state no longer matches
  live".
- Why a cancelled read restores a snapshot: "the read is unknown, so the run restores
  the newest kept snapshot instead".
- Why `live` drops the last generated token: it "was never fed" through a window.
- `FIRST_STOP_MIN` (2048): "the end of the system prompt counts only at or past it",
  so a long system prompt is not cut as a turn boundary.
- `brings_back` (park.rs): "a point at the beginning alone must never bring a long
  chat back and lose its body", because every chat starts with the same instructions.
- The grammar after a `MORE`: `grammar_start` gives `grammar_begin` the prompt alone
  and feeds the reply token by token, "so the run goes on in the state the reply had,
  inside a tool call too"; a whole-input begin "would only find the last think tag".
- The seed: a given seed "fixes the reply at any window", so with none given the
  drafts are drawn with rejection sampling instead.
- The idle VRAM check runs "only while it has not failed: one line on stderr ends it
  for this process", and "never runs during a run".

## What can go wrong and what the code does then

- stdout is gone: `send` records it in `write_ok`; the worker stops after the current
  command; `serve` returns an error and does not join the listener ("stdout is gone:
  the listener stays blocked on its read until the process ends").
- The listener panics: `serve` returns "the listener thread panicked".
- A bad command: one `ERR <text>` line, the loop goes on.
- A bad `PROMPT` header, a non-UTF-8 body, a cut that splits a character, an empty
  prompt, an unknown image key, a pad count that differs from the key count, a
  tokenizer without `<|image_pad|>`: `PROMPT ERR <text>`, no handle made.
- An `IMAGE` over 64 MiB: the listener reads and drops the bytes, `IMAGE ERR <text>`.
- `encode_image` failing: `IMAGE ERR <text>`, nothing enters the cache.
- `PMATCH`/`PFREE`/`MORE`/`BGEN` on an unknown handle: an `ERR` line naming it.
- `MORE` when the last run was for another handle, already extended, ended with
  cancel or error, or the body is not UTF-8: an `ERR MORE` line with the reason.
- A bad sampling key: `ERR BGEN <handle>: <key>: <why>`. An unknown key is not an
  error: one notice on stderr per key, the run goes on.
- A grammar refusal at `grammar_begin`: `ERR grammar`, no run, "the conversation is
  not touched".
- An engine error during a run: `ERR <text>` on stdout, one line on stderr,
  `last_run` cleared, and the conversation emptied inside `run` before the error
  comes back.
- A park that fails (size, `cells_save`, `state_save`): one line on stderr, the run
  goes on without parking. A bring back that fails: one line on stderr, the entry
  leaves, the conversation empties, and the whole input is read.
- The cancel flag during the read: `cancelled_read` — `end_prompt`, restore the
  newest kept snapshot, `live` back to that position, `Finish::Cancel`, no tokens.
  During the write: the tokens so far are kept. Before the run: `Cancel` at once, no
  engine call.
- A grammar dead end: the picks before the miss are sent, the run ends with
  `Finish::Error`, and the conversation is emptied.
- A window-log write error: one line on stderr, "never stops the server".
- The idle `vram_keep` failing: one line on stderr, the check ends for the process.

Not clear from the code read: what `BADM` stands for (the wire parser treats it as
carrying nothing the body needs), and the meaning of the eighteen words of the `DONE`
line beyond the finish word and the two read-time slots that `done_line`'s comment
names.