# Chapter 3 — The session store

Source: `crates/dsh-agent/src/session_log.rs` (1359 lines) and
`crates/dsh-agent/src/session_store.rs` (2375 lines), read on 2026-12-31.

## What this part is for

Every run writes its events to one log file, one JSON line per event, in
dsh's `session.v4.jsonl` format. The store is the reading half: it lists all
logs, serves their events, and rebuilds a killed session's conversation so a
new run can continue it. The writer never fails the task over the log; the
reader never fails over a broken log tail. Two files, one root, one format:
the writer defines it, the store reads it back.

## The big picture

```
run starts
    |
    v
SessionWriter::open (session_log.rs)
    root = resolve_root(--sessions-dir or ~/.local/share/dsh-rs/sessions)
    dir  = root / projectKey(cwd) / session-<uuid v4>
    file = dir / session.v4.jsonl   (append, 0600, file lock)
    line 1: session header
    |
    v
run_logged calls the SessionLog methods, one line per event
    turn/start, user/message, request/header, step/*,
    assistant/message, tool/call, tool/result, compaction/*, turn/end
    |
    `-- each line also goes to the listener (serve streams it to the client)

later, the app asks the store (session_store.rs)
    |
    |-- session/list    list_sessions  -> entries + taskMinutes (cached)
    |-- session/events  read_events    -> parsed JSON lines, header excluded
    |-- session/resume  find_session_log -> replay_log -> SessionWriter::attach
    |                   replayed messages + closers, seq continues, no 2nd header
```

The loop (chapter 1) calls the writer through the `SessionLog` trait
(`agent_loop.rs:267`), the hook `run_logged` uses at the points dsh records
its events. The store is called by `serve` (the server) for the list, events,
resume, fork, search and export endpoints.

## How it works, step by step

### 1. Where the log goes (`session_log.rs`)

`resolve_root` (`session_log.rs:1256`) picks the root: `--sessions-dir DIR`
when given, else `$HOME/.local/share/dsh-rs/sessions`. It then calls
`guard_not_dsh_tree` (`:1234`), which refuses any root at or inside
`~/.local/share/deepseek-harness`: dsh-rs never writes into the dsh tree.
The writer and the store both go through this one function, so the guard and
the default apply to both exactly.

Inside the root, the layout is
`<root>/<projectKey(cwd)>/session-<uuid>/session.v4.jsonl`.
`project_key` (`:1325`) is a port of dsh's `format.ts`: separators (`/`,
`\`, `:`) become one `-` per run, safe characters (`A-Za-z0-9._-`) stay
literal, anything else becomes `~XXXX` with the upper-case hex code unit,
leading dashes are stripped, the slug is capped at 251 code units, and the
result is wrapped in `--`. So a run in `/home/jkzero/dsh-pair-home/a` lands
in `--home-jkzero-dsh-pair-home-a--`, like dsh's own. The session
directory name is the session id run through `encode_segment` (`:1303`),
the same escaping without the wrapping.

The session id: when the client sent one with the prompt and it matches
`session-<uuid v4>` (`is_session_v4_id`, `:107` — 8-4-4-4-12 hex digits,
version nibble `4`, variant nibble `8`/`9`/`a`/`b`), the log takes it as its
id, so the client's id and the listing agree. Any other value (or none) gets
a fresh v4 uuid from `/dev/urandom` (`uuid_v4`, `:1203`).

`ensure_dir_0700` (`:1270`) creates the directory levels missing with mode
0700; `create_dir_all` would leave the mode to the umask, so each level is
created here. An existing level is left as it is.

### 2. Opening the file (`SessionWriter::open` -> `build`, `session_log.rs:187`)

`open` calls `build` (`:201`). On any error it prints one warning to stderr
and returns a silent writer: every method is a no-op and `path` is `None`.
The task continues without a log — the loop never fails because of the log.

`build` opens the file with append + create, mode 0600, then takes
`file.try_lock()` (`:234`), an exclusive non-blocking flock. The lock is
held for as long as the writer lives, so no second process can resume (or
open) the same session while this one runs; a second server that tries gets
a clear error instead of two writers interleaving lines. The create mode is
masked by umask, so 0600 is re-pinned with `set_permissions` (`:241`).

Then it writes the header: one `Record::Header` (a `SessionHeader` from
`dsh_protocol`) as one line — `type`, `version` 4, `id`, `createdAt`, `cwd`,
`isSeeded`, `delegationDepth`. Fields dsh records that dsh-rs has no source
for are omitted, never invented: `parentSession`, `origin`, `agentPreset`.

### 3. Writing events (`SessionLog` impl, `session_log.rs:470`)

Every event goes through `event()` (`:389`): it builds a `Record::Event`
with the envelope keys in dsh's order (`type`, `seq`, `time`, `data`), takes
the seq from the writer's counter (events start at 0; the header carries no
seq), stamps `time` with `now_ms()`, and emits. `emit` (`:370`) does one
`write_all` per line — so a killed run leaves a log whose last line is
complete — and then calls the listener, if one is set. The listener is how
`serve` streams every line to the client as a `session.event` notification;
the header line never reaches it. The listener fires even with no log file.
A write failure warns once on stderr and sets `file = None`: logging stops,
the task goes on.

The per-turn order, as `turn_start` documents (`:471`): `turn/start`, the
inbox user messages, `request/header`, then the steps. `turn_start` resets
the once-per-turn `header_logged` flag, so a continuing session (serve) logs
the header again on its next turn. `request_header` (`:511`) writes the
model, reasoning effort and `maxTokens` of the run plus the tool list from
`assets/tools.json`, with reason `initial`.

What each method records:

- `user_message` (`:486`): a `user/message` event, one text block, and
  `source.kind` — `"user"` for what the user typed, producer kinds
  (`agent-instructions`, `runtime-context`, `time-context`) for injected
  context. Consumers hide by it.
- `assistant_message` (`:571`): the reply's content blocks in stream order —
  reasoning, text, tool-call — as a `assistant/message` event, with usage
  when the reply carries it and `stream` always an empty array (dsh-rs does
  not record stream chunks).
- `assistant_interrupted` (`:701`): the partial blocks accumulated so far,
  `interrupted: true`, no usage.
- `tool_call` / `tool_result` (`:740`, `:769`): the call with its id, name
  and arguments; the result as a `role: "tool"` message carrying `toolCallId`
  and `isError` always.
- `turn_end` (`:1142`): the reason kind — `completed`, `max-tokens`,
  `step-limit` (dsh-rs's own kind, dsh has no step limit), `error` (message
  with code `UNKNOWN`), or `aborted` with dsh's user-cancel reason.
- Compaction events (`:856` onward): `compaction/start`, `compaction/summary`
  (the summary text, the `shadowedRange` of dsh-rs message indices, and the
  verbatim `userMessagesBlock` so a resume rebuilds the checkpoint
  byte-identically), `compaction/prune` (one rewritten message, with the
  mode and the cut budgets), `compaction/end`.

Two dsh-rs-only additions: `pair_event` (`:417`) writes a `pair/*` type for
the two-agent turn, and `pair_assistant_message` (`:439`) writes the pair's
final text as one assistant message at step 0, so a resumed session keeps
what the pair did.

### 4. Finding logs (`session_store.rs`)

`collect_logs` (`session_store.rs:1734`) walks the root recursively,
sorting directory entries by name at every level, and collects every file
named `session.v4.jsonl` (`FILE_NAME`, the one definition the writer and
the store share). `find_session_log` (`:786`) collects, sorts, and reads
each log's header until the id matches. The project-key directory layer is
not known ahead of time, so the walk is always the same recursive one.

### 5. Listing (`list_sessions`, `session_store.rs:212`)

One pass over each log collects everything the entry needs. The list is
requested at every turn end and the logs add up to tens of megabytes, so two
speed rules apply. First, `scan_log` (`:342`) gates on the raw line: a line
is parsed only when it carries the compact `"type":"user/message"`,
`"type":"turn/start"` or `"type":"turn/end"`; a false positive costs one
parse, the parsed type decides. Second, `SUMMARY_CACHE` (`:188`) keeps each
log's summary keyed by path, validated by mtime and size: an unchanged log
is not read again. A poisoned lock is taken as it is — the cache is a speed
aid.

The scan collects the title-eligible prompts (the `source.kind` rule:
`user` or missing counts, producer kinds never title a session), the turn
count, `workedMs` (the sum of `turn/end` time minus `turn/start` time), the
last end's kind (`"open"` when the log's last turn never closed), and the
time-estimate sample: every completed turn of 1 minute or more, keyed by its
end time. `build_summary` (`:296`) adds the header (id, `createdAt`, `cwd`),
the title (the first line of the first eligible prompt with the attachment
markers out, cut at 80 characters; a prompt of only markers titles "Image"
or the file's own name) and the label (`session_label`, `:507`: the last
quoted name after "commit", else the "GOAL:" line, else the first useful
sentence, else the title). `change_stats` (`:421`) adds the files-changed /
added / removed figures from the `changes/turn-N.json` reports when the
session directory carries them.

Entries sort by `updatedAt` (the log file's mtime) descending, ties by
session id ascending. The `meta.json` beside each log (custom title, archive
flag) is read beside the cache, never from it: renaming writes meta.json
without touching the log, so the log's mtime and size do not change.

### 6. Reading events (`read_events`, `session_store.rs:953`)

The first non-blank line is the header and is skipped; every other line is
parsed as JSON and pushed. A line that does not parse is skipped: a killed
writer can leave the last line half-written, and this endpoint is
informational and never fails on it. `read_turn_changes` (`:981`) does the
same for the `changes/turn-N.json` reports, in turn order, and never fails
on a session with none.

### 7. Replaying (`replay_log`, `session_store.rs:1062`)

The resume rebuilds the conversation of a killed session, as dsh's
`openTurnClosers` does. It reads all lines, parses each with
`parse_line` (dsh_protocol), and folds the events:

- A second session header is an error. A line that does not parse is an
  error — except the last one: a killed writer can leave it half-written,
  and it is ignored, as dsh's loader ignores a crash tail.
- `pair/*` events replay as nothing.
- Every event folds into the notebook, the session's fold of the logged
  events.
- `turn/start` opens a turn and clears pending calls; `turn/end` closes
  them. `step/end` clears the step's pending calls.
- `user/message` becomes `Message::User`, its kind rides parallel, and the
  user ledger (the verbatim user-typed messages, piece 9b) takes what the
  user typed under the same `source.kind` rule.
- `assistant/message` becomes `Message::Assistant` via `assistant_parts`
  (`:1525`): reasoning and text (last block wins), tool-call blocks in
  order. Every tool-call block registers a pending call. A message with
  neither content nor calls is skipped — except interrupted ones, which
  always enter, or a resumed session would lose the message and shift every
  later index.
- `tool/call` marks its pending call started. `tool/result` closes the call
  only on a result of the same turn and step; a mismatched result leaves it
  open, as dsh's observe() does.
- `compaction/summary` calls `apply_checkpoint` (`:1317`): the
  `shadowedRange` (dsh-rs message indices) is replaced in place by one
  checkpoint user message — the preamble, the summary between the tags, and
  the verbatim `userMessagesBlock` from the event, so the rebuilt checkpoint
  is byte-for-byte what the live compactor built.
- `compaction/prune` calls `apply_prune` (`:1391`): one message rewritten in
  place — trim or mask at the event's budgets, or the card / thinking /
  notes / applied-edits modes whose events carry the text itself.

When the log ends inside a turn, every call still pending becomes a
`CallCloser`: the text is dsh's `INTERRUPTED_STARTED` when a `tool/call`
recorded it started, `INTERRUPTED_NOT_STARTED` when only the assistant
block registered it (`closer_text`, `:1755`). The result, a `Replay`
(`:1026`), carries the messages, the kinds, the closers, the open turn and
step, `last_seq` (the highest event seq), `last_turn`, the user ledger and
the notebook.

### 8. Resuming (`resume_session` in `serve.rs:4238`)

The worker half of `session/resume` puts the two files together:

1. `resolve_root` and `find_session_log` find the log by its header id; a
   session already open is refused.
2. `read_header` gives the session's `cwd`; the tools run where the session
   ran them, and a folder that no longer exists is an error.
3. `last_logged_effort` (`serve.rs:4519`) takes the effort the log last
   recorded: a resumed session continues with it, not with the route's
   current default.
4. `replay_log` rebuilds the conversation, the closers, the seq and the
   turn.
5. `SessionWriter::attach` (`session_log.rs:298`) opens the log for append,
   takes the file lock, continues the seq after `last_seq` (`seq =
   last_seq + 1`) and writes no second header: the header the killed writer
   left is the session's one and only header. A log another process holds
   open is an error, not a second writer.
6. The replayed messages are pushed onto a fresh `Conversation`, the
   closers are written as interrupted tool results, and the run continues.

Every failure path creates nothing and answers an error frame.

## The important types and functions

| What | File | Job |
|---|---|---|
| `SessionWriter` | session_log.rs:161 | owns the log file, appends one line per event, silent when the log failed |
| `SessionWriter::open` / `build` | session_log.rs:187 / :201 | opens the log for a new run, writes the header; failure gives a silent writer |
| `SessionWriter::attach` | session_log.rs:298 | resumes an existing log: append, lock, seq continues, no second header |
| `WriterOptions` / `AttachOptions` | session_log.rs:84 / :138 | what a run tells the writer: new-run facts, or resume facts (path, last seq, head) |
| `SessionLog` trait | agent_loop.rs:267 | the hook `run_logged` calls at the points dsh records events |
| `resolve_root` / `guard_not_dsh_tree` | session_log.rs:1256 / :1234 | the root both files use; refuses the dsh tree |
| `project_key` / `encode_segment` | session_log.rs:1325 / :1303 | ports of dsh's format.ts: cwd -> directory key, id -> directory name |
| `ensure_dir_0700` | session_log.rs:1270 | creates the missing directory levels with mode 0700 |
| `list_sessions` / `SessionEntry` / `SessionList` | session_store.rs:212 / :109 / :192 | the list: one entry per readable log, plus the `taskMinutes` sample |
| `build_summary` / `scan_log` / `LogScan` | session_store.rs:296 / :342 / :317 | one pass over one log for the list; the raw-line gate; what it collects |
| `SUMMARY_CACHE` / `CachedSummary` | session_store.rs:188 / :176 | the in-memory cache keyed by path, validated by mtime and size |
| `session_label` | session_store.rs:507 | the one-line label: commit name, GOAL line, first sentence, title |
| `find_session_log` / `collect_logs` / `read_header` | session_store.rs:786 / :1734 / :1705 | finds one session's log by id; the recursive walk; the header read |
| `read_events` / `read_turn_changes` | session_store.rs:953 / :981 | the events endpoint; the saved change reports |
| `Replay` / `CallCloser` / `replay_log` | session_store.rs:1026 / :1018 / :1062 | what a resume rebuilds; one dangling call; the rebuild |
| `apply_checkpoint` / `apply_prune` | session_store.rs:1317 / :1391 | the compaction events replayed into the conversation |
| `fork_session` | session_store.rs:808 | a new session with everything before one turn, copied byte for byte |
| `SessionMeta` / `read_meta` / `write_meta` | session_store.rs:1775 / :1786 / :1821 | the `meta.json` beside each log: custom title, archive flag; temp + rename |
| `search_sessions` / `export_markdown` / `export_session` | session_store.rs:1901 / :2200 / :2284 | the search and the Markdown export (the sessions task) |

## One real example, from start to end

The log `~/.local/share/dsh-rs/sessions/--home-jkzero-dsh-pair-home-a--/session-2ae0b2aa-7102-4ea5-82aa-aa2333c817d4/session.v4.jsonl`
(20 lines, one completed turn, read on 2026-12-31).

**Writing.** The run started in `/home/jkzero/dsh-pair-home/a`, so
`project_key` gave `--home-jkzero-dsh-pair-home-a--` and the directory
above. Line 1 is the header: `{"type":"session","version":4,
"id":"session-2ae0b2aa-...","createdAt":1798576246730,
"cwd":"/home/jkzero/dsh-pair-home/a",...}`. Then `turn/start` at seq 0, the
user's prompt at seq 2, three injected-context messages at seq 3-5 (their
`source.kind` is a producer kind), `request/header` at seq 6 (model
`qwen4-35b-a3b-nvfp4`, effort `high`, `maxTokens` 32768), the model reply
with a `bash` tool call at seq 7-9, the job registration at seq 10-11, the
tool result `/home/jkzero/dsh-pair-home/a` at seq 12, the second reply at
seq 15, and `turn/end` at seq 18 with reason `completed`.

**Listing.** `list_sessions` walks the root, reads the header for the id
and `cwd`, and `scan_log` skips every line that does not carry one of the
three compact type strings. The title comes from seq 2 — the first eligible
prompt, `source.kind` `user` — cut at 80 characters: "If the current folder
is not /home/jkzero/dsh-rs, answer only WRONG FOLDER and s". Seq 3-5 never
title anything. `workedMs` is the `turn/end` time minus the `turn/start`
time, 3323 ms; `turns` is 1; `lastEnd` is `completed`.

**Resuming.** If the process had been killed after seq 12, before
`turn/end`, a resume would find this log by id, replay it: messages = the
user prompt plus the three injected ones plus the step-1 assistant message;
the `bash` call at seq 9 pending, marked started by `tool/call` at seq 9
and closed by `tool/result` at seq 12 — same turn, same step, so it closes.
In this log the turn did close, so the replay ends with no closers,
`last_seq` 18, `last_turn` 1. Had the kill come before `turn/end`, the turn
would stay open, the pending call would become a closer, and `attach` would
continue the writer at seq 19.

## The decisions behind it

These are the ones the code comments state:

- One `write_all` per line, in append mode, "so a killed run leaves a log
  whose last line is complete" (session_log.rs:7).
- The failure policy: "if the log cannot be opened or a write fails, one
  warning goes to stderr and the writer goes silent; the task continues.
  The loop never fails because of the log." (session_log.rs:20).
- Fields dsh records that dsh-rs has no source for "are omitted, never
  invented" (session_log.rs:24). The one kind dsh-rs adds is `step-limit`.
- The root is refused inside the dsh tree: "dsh-rs never writes into the dsh
  tree" (session_log.rs:15).
- The file lock: a new writer holds the log for as long as it lives, "so no
  second process can resume (or open) the same session while this one runs"
  (session_log.rs:229); attach says the same for a second server: a clear
  error "instead of two writers interleaving lines" (session_log.rs:295).
- The umask masks the create mode, so 0600 is re-pinned with
  `set_permissions` (session_log.rs:17, :240).
- Resume writes no second header: "the header the killed writer left is the
  session's one and only header" (session_log.rs:289).
- The list's raw-line gate: logs are tens of megabytes and the list is
  requested at every turn end, so a line is parsed only when it carries one
  of the three type strings; "a false positive only costs one parse"
  (session_store.rs:337).
- The cache is keyed by mtime and size; the meta is read beside it because
  "renaming writes meta.json without touching the log" (session_store.rs:256).
- An interrupted assistant message always replays, "or a resumed session of
  an interrupted turn would lose the message and shift every later index"
  (session_store.rs:1196).
- A tool result closes a call "only on a result of the same turn and step;
  a mismatched result leaves it open, exactly as dsh's observe() does"
  (session_store.rs:1237, :1077).
- The half-written last line is ignored "as dsh's loader ignores a crash
  tail" (session_store.rs:1113).
- `meta.json` goes to a temporary file and is renamed, "so a reader never
  sees half of one" (session_store.rs:1768).
- The fork cuts "just before a `turn/start` line, so the copy has no open
  calls to close and needs no new replay code" (session_store.rs:802).

## What can go wrong, and what the code does then

- **The log cannot be opened** (root inside the dsh tree, no home, no
  `/dev/urandom`, directory or file errors, the lock held by another
  process): `open` prints one warning and returns a silent writer; the task
  continues, and the listener still streams events to the client.
- **A write fails mid-run**: one warning, `file = None`, logging stops, the
  task goes on.
- **The last line is half-written** (killed writer): `read_events` skips
  unparseable lines; `replay_log` ignores an unparseable line only when it
  is the last one, and errors otherwise.
- **A corrupt middle line, a missing header, a second header, a
  `shadowedRange` past the log's messages or malformed, a prune event that
  rewrites the wrong kind of message**: `replay_log` returns an error naming
  what is missing; `resume_session` answers the error frame and creates
  nothing.
- **The session folder no longer exists**: resume fails with the folder's
  path. **The log is held open by another process**: attach fails with the
  lock error.
- **A log that does not list** (no header, no eligible prompt): skipped in
  `list_sessions`, never fatal. A broken `meta.json`: the default — no
  custom title, not archived; a field of the wrong type is that field's
  default on its own.
- **A poisoned cache lock**: taken as it is; the stale entries are used,
  since the cache is only a speed aid.
- **A fork that fails after its folder was created**: only that new folder
  is removed; the original is only read.
- **An export to a name that is taken**: `-2`, `-3`, ... before the
  extension; the final path comes back.