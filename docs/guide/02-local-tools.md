# Chapter 2 — The local tools

Source: `crates/dsh-agent/src/local_tools.rs` (2519 lines, read on 2026-12-31).

## What this part is for

This file implements the tools the model can call on the local machine:
`read`, `read_image`, `bash`, `grep`, `glob`, `edit`, `write`, and the three
job tools (`job_output`, `job_list`, `job_kill`). One rule governs them all:
the session's working directory is the only writable root. Every failure
comes back as text starting with `Error: ` and flagged as an error; a call
that ran is never an error, whatever it printed. `bash`, `edit` and `write`
can ask for a wider sandbox (escalation): a guard judge decides first, then
an approver may ask the user. Each tool has caps — timeouts, byte limits,
match limits — and over-cap results are cut or spilled to a file.

## The big picture

```
Model's tool call (ToolCall: id, name, arguments as a JSON string)
        |
        v
  Tools::call  ->  dispatch (match on call.name)
        |
        |-- read, read_image, grep, glob --> run directly, answer text
        |
        |-- bash, edit, write
        |     1. parse the arguments JSON
        |     2. validate -> BashPlan / EditPlan / WritePlan
        |     3. escalation::resolve: NoOp -> run confined
        |     4. points into the protected folder? -> refuse, no judge
        |     5. dsh_guard::judge: Allow -> run unconfined
        |                           Defer -> approver asks the user
        |     6. run_validated -> bash_apply / edit_apply / write_apply
        |
        `-- job_output, job_list, job_kill --> the session's JobRegistry
        |
        v
  ToolOutcome { content: String, is_error: bool, approvals: Vec }
```

The loop (chapter 1) owns one `LocalTools` and calls its `call` method once
per tool call. Everything below is what happens inside that one call.

## How it works, step by step

### 1. The call arrives

The loop hands over a `ToolCall` (defined in `crates/dsh-agent/src/lib.rs`):
an `id`, a `name`, and `arguments`, a JSON string. `Tools::call`
(`local_tools.rs:1551`) just forwards to `dispatch` (`:1585`) and wraps the
result in a `ToolOutcome`.

### 2. Dispatch splits the tools in three groups

`dispatch` matches on the name:

- `read`, `read_image`, `grep`, `glob` run their private method and answer.
  These four advertise no escalation: their schemas carry no
  `sandbox_permissions` field (module doc, lines 24-25).
- `bash`, `edit`, `write` parse the arguments with `parse_object`
  (`:2010`, fails with `invalid arguments: ...` text) and go to
  `escalated_tool` (`:1634`).
- `job_output`, `job_list`, `job_kill` need the session's job registry;
  without one the answer is `tool "..." is not available in dsh-rs yet`.
- Any other name gets the same not-available text.

### 3. The four direct tools

**`read`** (`:290`): check `file_path` is a non-empty string; expand a
leading `~` to the home folder (`expand_tilde`, `:280`); check `offset` and
`limit` are positive integers when given; join the working directory with
the path; read the bytes with `read_body` (`:2021`, which refuses anything
that is not a regular file); look for a NUL byte in the first 8192 bytes
(`NUL_CHECK_BYTES`) to refuse binary files; require valid UTF-8; strip a
leading UTF-8 byte-order mark; then record the file's version (see step 5)
and hand the text to `render_read` (`read_output.rs`), which picks the
offset/limit window. The renderer caps one read at 2000 lines, 2000 UTF-16
units per line, 51200 bytes of line content (`MAX_LINES`, `MAX_LINE_UNITS`,
`MAX_BYTES` in `read_output.rs`).

**`read_image`** (`:383`): the same path handling as `read`, then the file
must be at most 20 MB (`MAX_IMAGE_BYTES`), and its first bytes — never its
name — must say PNG, JPEG, WebP or GIF (`image_format`, `:2047`, checks the
magic bytes). The bytes are stored in the images folder under the content
hash's name (`crate::images::store_image`), so the same picture is stored
once. The answer is two lines that `crate::images::expand_images` turns into
an image part for the model.

**`grep`** (`:801`): one ripgrep content search. Validate `pattern`
(non-empty), `path` (optional, `~` expanded) and `include`
(`validate_include`, `:2294`: one positive glob, no `!` negation, no bare
comma list). Build `rg --json --regexp=<pattern> [--glob=<include>] [--
<path>]` and run it with `run_search` (`:1483`). Parse every output line
with `parse_grep_match` (`:2142`): keep only records whose `type` is
`match`; take path text, line number and line text (a non-UTF-8 line reads
as `(line is not valid UTF-8)`). Group matches per file in first-seen order
(`push_section_line`, `:2223`), cut each line preview at 2000 bytes on a
UTF-8 boundary (`preview_line`, `:2199`). Keep at most 250 matches inline
(`GREP_MAX_MATCHES`); the complete list backs the spill file.

**`glob`** (`:940`): one ripgrep file listing. `build_glob_command` (`:2324`)
builds the argv exactly as dsh does: `--files`, an optional directory prune
when the pattern starts with plain directory names, `--glob=<pattern>`,
`--sort=modified --no-ignore --hidden`, and exclusions for the six
version-control folders (`.git`, `.svn`, `.hg`, `.bzr`, `.jj`, `.sl`).
Results are made relative to the working directory, deduplicated, and at
most 100 are listed (`GLOB_MAX_RESULTS`).

Both searches run through `run_search`: the ripgrep binary is chosen by
`ripgrep_path` (`:2380`) — the `DSH_RS_RG` environment variable first, then
the packaged binary inside the dsh desktop app, then `rg` from PATH. The
command runs with `--no-config`, stdin null, stdout and stderr piped and
read by two threads, with a 30-second wall-clock budget polled every 20 ms
(`SEARCH_TIMEOUT_MS`, `SEARCH_POLL`); on timeout the child is killed and the
error text says the search was aborted. `classify_search` (`:2106`) reads
the end state: exit 0 or 1 is a complete result; a regex/glob parse error is
the model-facing failure; exit 2 with matches found is a partial result
(carries a note); anything else is a failure.

### 4. The `bash` path

**Validation** (`bash_validate`, `:439`): `command` and `description` must
be non-empty strings; `timeoutMs` defaults to 120000 ms
(`DEFAULT_TIMEOUT_MS`), 0 or a non-number is an error, a value above
600000 ms (`MAX_TIMEOUT_MS`) is lowered to the maximum, not refused (the
comment says dsh caps it the same way). `run_in_background` must be
literally `true`, and without a job registry it is refused. `workdir`, when
given, gets `~` expansion (the comment calls out the 2026-12-27 bug where
an unexpanded `~/dsh-rs` joined the session folder), joins the working
directory when relative, and must be a directory. The result is a
`BashPlan`: command, cwd, timeout, background flag.

**The run** (`bash_apply`, `:538`): with a job registry every call is a job
(dsh's `waitOnJob`). `bash_background` (`:644`) spawns the process without
waiting (`dsh_exec::spawn_background`), registers it in the registry and
answers `started background job <id>`; the registry cap refusal is the
error text. `bash_job_wait` (`:680`) registers the process and polls every
20 ms until the deadline: settled inside the timeout, the captured output
renders and the record leaves silently; the interrupt flag raised, the job
is killed and the answer is dsh's started-interrupted text; the deadline
passes, the job keeps running and the call answers the promoted text
(`crate::jobs::render_promoted`), seeded with the output so far so
`job_output` continues where it stops. Without a registry,
`bash_foreground` (`:569`) runs the command with `dsh_exec::run`, or
`run_interruptible` when the session's interrupt flag is present; a raised
flag kills the scope and the answer is the started-interrupted text.

All paths build the same `ExecSpec` (`exec_spec`, `:556`): the command, the
cwd, the working directory as the only writable root, the scrubbed
environment (`dsh_exec::target_env` drops names holding KEY, PASSWORD,
SECRET, TOKEN and every `DSH_*` name), the timeout, and `confined`. The
result renders with `render_bash` (`bash_output.rs:88`): stdout, then
`[stderr]` and stderr, then the markers — denial, timed out, stopped, killed
by signal, exit code.

### 5. The `edit`/`write` path and the read-before-write record

**Validation** (`edit_validate`, `:1020`; `write_validate`, `:1264`): the
file path, the strings, and the rules — `old_string` and `new_string` must
differ for `edit`; neither tool may carry a fold note back in (a guard
added 2026-12-26, `fold_note_guard_error`). The path becomes a `display`
path (`display_path`, `:1393`: join, normalize lexically) and a `real`
path (`resolve_target`, `:1420`: canonicalize; a dangling final symlink
resolves through its target; an absent file resolves its nearest existing
ancestor and joins the missing segments onto it). Containment is NOT part
of validation — the comment says a granted escalation runs outside the
working directory, so the check happens at apply time.

**The version record**: every successful `read` (and `edit`/`write`) stores
the file's version in the `observed` map, keyed by the real path. A version
is `version_of` (`:2403`): device, inode, size, mtime and ctime joined by
colons, so any change makes it differ.

**`edit_apply`** (`:1100`): first the containment check — not escalated and
the real path outside `cwd_real` is refused. Then the read case
(`ReadCase`, `:168`): `Fresh` (read in this session, version unchanged)
keeps every rule of dsh; `NotRead` and `Changed` only go through when
`old_string` occurs exactly once — the comment says an exact unique match is
proof enough — and the file is not added to `observed`, so `write` keeps
refusing it until a full read. Then: read the file, refuse binary and
invalid UTF-8, normalize CRLF to LF (remembering the file's own endings,
`crlf_of`), count occurrences of `old_string` (0 -> not found; more than 1
without `replace_all` -> the count error; `replace_all` only on a `Fresh`
file), replace, restore the endings, write, update `observed` when `Fresh`.

**`write_apply`** (`:1314`): same containment check; then the `observed`
record decides — an expected version with the file gone or changed is
refused, no record and an existing file is refused (`write` needs a full
read; the one exception is a file that does not exist yet, which is a
create). Then create the parent directories and write. The answer says
`Created file` or `Updated file` in dsh's XML-ish shape.

### 6. The escalation gate (`escalated_tool`, `:1634`)

Order, and the comment says why: validate the tool's own arguments first,
because dsh validates against the tool schema before the approval gate, so
a malformed call never reaches the judge or the user.

1. `escalation::resolve` (`escalation.rs:56`) pairs `sandbox_permissions`
   with `justification` (both or neither, non-empty sentence), checks the
   mode against the closed vocabulary (`workspace-write`,
   `danger-full-access`), and returns `NoOp` for the effective mode
   (`workspace-write` is dsh-rs's effective mode everywhere) or `Widen` for
   anything wider. No request, or `NoOp`: run normally, no ask, no events.
2. The protected folder (`--protect DIR`, the two-agent run): an escalated
   call that points into it is refused before the judge — not judged, not
   sent to the user, not run (`points_into_protected`, `:1855`, checks the
   file path, the bash workdir and the command text in `~`, `$HOME` and
   absolute forms).
3. `dsh_guard::judge` decides: `Allow` runs the call at the requested mode
   with no user ask; `Defer` puts the ask to the approver.
4. The approver answers (`approval.rs`): a terminal approver when stdin and
   stderr are both terminals, a deny-all approver otherwise. `Allowed` or
   `AllowedTurn` runs the call (decided by the user); `Covered` runs it
   under an existing turn grant; `Rejected` with a reachable user gives dsh's
   rejection text ("stop and explain instead of working around it");
   `Rejected` without one fails closed with the `unavailable` outcome.

Every ask produces an `ApprovalRecord` (`approval_record`, `:1973`) with a
v4 uuid id (`approval_id`, `:1994`, with a process-local counter fallback)
that the loop logs.

### 7. Running the validated call

`run_validated` (`:1808`) dispatches the plan: `bash` runs with
`confined = !escalated` — a granted escalation lifts the bwrap profile but
keeps the systemd scope, the timeout and the capture — and appends the root
terminal hint when sudo failed and `run_as_root` is installed
(`root_terminal_hint`, `:2455`). `edit`/`write` run with the escalated flag:
the containment check lifts, the read-before-edit requirement stays.

### 8. The answer

Every tool method returns `(content, is_error)`. `dispatch` adds the
approval records, and `Tools::call` wraps them into a `ToolOutcome`
(`agent_loop.rs:180`): the text the model sees, the error flag, and the
records. Failures are always `is_error: true` with `Error: ...` text; a ran
call is always `is_error: false`.

## Important types and functions

| Name | Where | Job |
|---|---|---|
| `LocalTools` | `local_tools.rs:100` | The tool set: cwd, scrubbed env, the `observed` version map, approver, interrupt flag, job registry, images folder, protected folder. |
| `BashPlan` / `EditPlan` / `WritePlan` | `:140` / `:153` / `:181` | A validated call: everything the run needs after validation, so an escalation ask never re-parses. |
| `ReadCase` | `:168` | `Fresh` / `NotRead` / `Changed`: how the target file stands against the read record when `edit` starts. |
| `ValidatedCall` | `:1574` | A validated bash/edit/write call, ready to run confined or escalated. |
| `dispatch` | `:1585` | Routes one call by name to the group above. |
| `escalated_tool` | `:1634` | Validate, resolve escalation, protected check, judge, approver, then run. |
| `run_validated` | `:1808` | Runs a `ValidatedCall` with or without the escalation lift. |
| `bash_validate` / `bash_apply` | `:439` / `:538` | Check the bash arguments; run the plan (job paths or foreground). |
| `exec_spec` | `:556` | The one `ExecSpec` shape shared by every bash path. |
| `edit_validate` / `edit_apply` | `:1020` / `:1100` | Check the edit arguments; the containment, read-case and replacement logic. |
| `write_validate` / `write_apply` | `:1264` / `:1314` | Check the write arguments; the record check, mkdir and write. |
| `display_path` / `resolve_target` | `:1393` / `:1420` | The shown path (lexical) and the real path (canonicalized, symlink and missing-segment handling). |
| `run_search` | `:1483` | One ripgrep run with the 30 s budget and piped streams. |
| `classify_search` | `:2106` | The end state of a ripgrep run: complete, partial, or the failure text. |
| `parse_grep_match` | `:2142` | One ripgrep `--json` record that is a match. |
| `save_complete_grep_result` | `:2249` | The spill file: a 0700 dir with an unpredictable name, one 0600 file inside. |
| `version_of` | `:2403` | The file version string the `observed` map stores. |
| `denial_detected` | `:2003` | Confined run, non-zero exit, read-only refusal on stderr. |
| `approval_record` / `approval_id` | `:1973` / `:1994` | The logged record of one ask; the uuid per ask. |
| `render_read` | `read_output.rs:105` | The `read` output text with its caps. |
| `render_bash` | `bash_output.rs:88` | The `bash` output text with the dsh markers. |
| `escalation::resolve` | `escalation.rs:56` | Pairing, vocabulary and no-op rules for an escalation request. |
| `dsh_guard::judge` | `crates/dsh-guard/src/lib.rs:121` | Allow (judge claims the ask) or Defer (the user is asked). |
| `Tools` / `ToolOutcome` / `ToolCall` | `agent_loop.rs:143` / `:180`; `lib.rs:45` | The interface the loop uses and the shapes it passes. |

## One real example, start to end

The model sends a `bash` call:

```json
{"id": "call_1", "name": "bash", "arguments": "{\"command\": \"ls\", \"description\": \"list the folder\"}"}
```

1. `Tools::call` -> `dispatch`: the name is `bash`, so `parse_object`
   parses the arguments string into a JSON object.
2. `escalated_tool` -> `bash_validate`: `command` and `description` are
   non-empty strings; `timeoutMs` absent, so 120000; `run_in_background`
   absent, so `false`; `workdir` absent, so the session cwd. A `BashPlan`
   holds all four.
3. `escalation::resolve`: neither `sandbox_permissions` nor `justification`
   is present, so `Ok(None)` — no ask, no events.
4. `run_validated(&plan, false, "call_1")` -> `bash_apply(plan, confined =
   true, "call_1")`.
5. No job registry in this composition: `bash_foreground` builds the
   `ExecSpec` (cwd and writable root = working directory, scrubbed env,
   120 s, confined) and calls `dsh_exec::run`. The command prints its
   output and exits 0.
6. `denial_detected` is false (exit 0). `render_bash` builds the text: the
   stdout, no `[stderr]`, no markers (exit 0 prints nothing).
7. `root_terminal_hint`: the command holds no whole word `sudo`, so `None`.
8. `dispatch` returns `(text, false, [])`; the loop puts that text into the
   tool result message for `call_1`. The call is not an error.

Had the command instead exited non-zero with `Read-only file system` on
stderr, step 6 would set `denied_mode` and `render_bash` would prepend
dsh's denial marker and the escalation hint — still not an error.

## Decisions the comments explain

- **A ran call is never an error** (`:635-636`): non-zero exits and sandbox
  denials are reported, not errored, as dsh does. Only a call that did not
  run sets `is_error`.
- **Validate before the approval gate** (`:1630-1633`): dsh validates the
  call against the tool schema before the approval gate, so a malformed
  call never reaches the judge or the user.
- **Containment at apply time, not validation** (`:149-152`, `:177-180`):
  a granted escalation runs outside the working directory, so the
  working-directory check must wait until after the ask.
- **The unique-match exception** (`:161-166`, dated 2026-12-23): for a file
  not read or changed since, an exact unique `old_string` is proof enough;
  such an edit does not create a read record, so `write` keeps refusing
  until a full read.
- **Timeout above the maximum is lowered, not refused** (`:468-471`): dsh
  caps `request.timeoutMs` at `maxTimeoutMs` (600000) the same way.
- **`~` expansion before anything else sees a path** (`:275-279`, dated
  2026-12-21 audit): a read of `~/biblioteca/...` used to look for
  `<cwd>/~/biblioteca/...`; the sandbox and approval rules must see the
  expanded path. The same audit fixed the bash `workdir` on 2026-12-27
  (`:491-494`).
- **The grep spill is private and its failure is not an error**
  (`:2243-2248`): a 0700 directory with an unpredictable name, one 0600
  file; a failed save keeps the inline result and the could-not-save note —
  a spill failure never turns a successful search into an error.
- **`replace_all` only on a fresh file** (`:1219-1221`): for a stale file,
  an exact unique match is the only edit that applies.
- **CRLF is restored** (`:1184-1185`): dsh edits LF-normalized text and
  puts the file's own line endings back afterwards.
- **Denial detection only for confined runs** (`:606-609`): an unconfined
  run is never denied — the sandbox has no facts about it — and a zero exit
  is never a denial.
- **The protected folder is refused before the judge** (`:1665-1668`):
  not judged, not sent to the user, not run.

One thing the comments do not settle: the module header (lines 20-33) lists
"no background jobs" as a known gap, while the `jobs` field (`:122-126`) and
the job-tool dispatch show a job registry exists in the compositions that
have one. The field comments are the more specific and later statement; the
header list looks stale for that item. Unclear: not resolved from the code.

## What can go wrong, and what the code does then

| Failure | What the model gets |
|---|---|
| Arguments are not a JSON object | `Error: invalid arguments: ...` (`parse_object`) |
| A required property missing or wrong type | `Error: invalid arguments: missing required property "..."` or the matching text (`missing_property`, `:2081`) |
| `read` on a binary file | `Error: cannot read "...": binary file` (NUL in the first 8192 bytes) |
| `read` on invalid UTF-8 | `...: invalid UTF-8 text` |
| `read` on a directory or missing file | `...: not a regular file` / `...: not found` / `...: permission denied` (`io_why`, `:2035`) |
| `read_image` over 20 MB or wrong format | `...: image larger than 20 MB` / `...: not a PNG, JPEG, WebP or GIF image` |
| `edit`/`write` outside the working directory | `Error: cannot edit "...": path is outside the working directory` (lifted only by a granted escalation) |
| File never read, or changed since the read | the not-read / changed refusal texts (`:1121`, `:1146`), unless `edit` finds a unique exact match |
| `old_string` not found, or matched several times | `... was not found in "..."` / `... matched N times ...; provide a more specific old_string or set replace_all to true` |
| Fold note carried back in | `Error: this text is a note from the harness, not file content. ...` |
| Bash sandbox denial (confined, non-zero, read-only stderr) | dsh's denial marker + escalation hint via `render_bash`; not an error |
| Bash timeout | `[timed out after ...ms]` marker; with a registry the job is promoted instead of killed |
| Interrupt flag raised mid-run | dsh's started-interrupted text (`INTERRUPTED_STARTED`), flagged as an error |
| ripgrep cannot start | `grep could not start its search command ... Install ripgrep (rg) or set DSH_RS_RG.` |
| Search over 30 s | `... was aborted before completion (tool timeout or caller cancellation)` |
| Bad regex or glob pattern | `... pattern rejected by ripgrep: ...` (`classify_search`) |
| Ripgrep emits malformed `--json` | `Error: grep received malformed ripgrep --json output (...)` |
| Grep over 250 matches | first 250 inline + spill file path, or the could-not-be-saved footer |
| Glob over 100 paths | first 100 + `The complete result could not be saved; narrow pattern or path to see more.` (no spill for glob) |
| Escalation arguments not paired | `Error: invalid escalation: sandbox_permissions requires a justification` (and the mirror text) |
| Escalation mode outside the vocabulary | `"sandbox_permissions" must be one of [...]` |
| Escalated call points into the protected folder | `<dir> is the original repo and is protected. Work in your folder: <cwd>.`, logged as a judge rejection |
| User rejects the ask (reachable) | `Error: the user rejected escalating this ...; it stays denied, so stop and explain instead of working around it` |
| No approver channel (deny-all) | `Error: sandbox escalation to "..." requires approval, but no approval channel is available` — fails closed |
| Sudo failed inside the sandbox and `run_as_root` exists | the result plus the root-terminal hint (`root_terminal_hint`) |
| Unknown tool name, or a job tool without a registry | `Error: tool "..." is not available in dsh-rs yet` |

What is not clear in the code is said above: the header's "no background
jobs" gap versus the working job registry, and the exact rule set of
`dsh_guard::judge` (chapter 3 territory — here only its two verdicts matter).