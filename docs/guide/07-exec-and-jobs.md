# Chapter 7 — Running commands

Sources read for this chapter: `crates/dsh-exec/src/lib.rs` (898 lines),
`crates/dsh-runner/src` (main.rs, protocol.rs, exec.rs, io.rs, error.rs),
`crates/dsh-agent/src/jobs.rs` (1406 lines), and the call sites in
`crates/dsh-agent/src/local_tools.rs`, read on 2026-12-31.

## What this part is for

- When the model calls `bash`, a command has to run somewhere: this chapter covers the code that spawns it, confines it, captures its output, and enforces its deadline.
- `dsh-exec` is the sandboxed executor: one command runs inside a temporary systemd user scope with a bubblewrap (`bwrap`) file profile. No runner process is involved.
- `dsh-runner` is a separate small binary that reproduces the dsh subprocess-runner contract (`docs/runner-contract.md`): a parent spawns it, it reads one launch request and `execve`s the target.
- `jobs.rs` is the session's background job registry: every `bash` call registers its process, and the tools `job_output`, `job_list` and `job_kill` follow it from the model side.
- Together they answer one question: how does a command run, how is it followed after it starts, and what happens when it is killed.

## The big picture

The **executor** (`dsh-exec`) and the **registry** (`jobs.rs`) are two layers.
The executor owns processes; the registry owns records. The `bash` tool of
chapter 2 sits on top and connects them.

```
 model calls bash / run_in_background
   |
   v
 local_tools.rs  (builds ExecSpec: command, cwd, env, timeout, confined)
   |
   +-- run / run_interruptible ------------> dsh-exec::run_inner
   |     spawn systemd-run scope            (foreground, waits)
   |       bwrap --ro-bind / / ...
   |         bash -c <command>
   |     reader threads capture stdout/stderr
   |
   +-- spawn_background -------------------> dsh-exec::spawn_background
         same scope, returned at once          (stream files on disk)
   |
   v
 JobRegistry (one per session, jobs.rs)
   start() registers the process as job "bash-xxxx"
   sweep()  checks exits at every tool call
   read()   gives the model the output delta
   kill()   asks the scope to stop the job
   |
   v
 job_output / job_list / job_kill  (the three model-facing tools)
```

`dsh-runner` is a parallel, lower piece: the dsh harness (the TypeScript
reference implementation) spawns it inside a systemd scope with a launch
request file; it reads that request and replaces itself with the target
program via `execve`. The dsh-rs agent does not call it from `jobs.rs`; it
exists so the runner contract of `docs/runner-contract.md` is met by a real
binary.

Terms used below, explained once:

- **systemd scope**: a systemd unit of type `scope` that groups processes in one
  control group (cgroup). Signalling the scope signals everything inside it.
- **bwrap** (`bubblewrap`): a tool that runs a command with a filtered view of
  the filesystem. `--ro-bind / /` makes the whole filesystem read-only for the
  command; `--bind R R` re-binds one directory read-write.
- **execve**: the Linux call that replaces the running program with a new one.
  When it succeeds it never returns.
- **cgroup / pid**: process grouping by the kernel; each process has an id.

## How it works, step by step

### The sandboxed run (`dsh-exec`)

1. **Build the spec.** The caller fills an `ExecSpec`: the command string, the
   working directory, the directories that may be written, the environment,
   the wall-clock timeout, and whether the command is confined. The `bash`
   tool builds it in `exec_spec` of `local_tools.rs`.

2. **Scrub and sort the environment.** `target_env` drops any variable whose
   name contains `KEY`, `PASSWORD`, `SECRET` or `TOKEN` (case-insensitive) and
   every `DSH_*` variable, then forces four terminal-friendly values
   (`NO_COLOR=1`, `TERM=dumb`, `PAGER=cat`, `GIT_PAGER=cat`) and sorts by name.
   This mirrors dsh's credential scrub.

3. **Name a unit.** `unit_name` makes a unique scope name,
   `dsh-rs-exec-<pid>-<epoch nanoseconds>`, so concurrent runs never collide.

4. **Build the argv.** `build_argv` produces, in order: the `systemd-run`
   scope flags (`--user --scope --quiet --collect --expand-environment=no
   --unit=<unit>`), then `bwrap` with the read-only profile (`--ro-bind / /`,
   `--dev /dev`, `--unshare-pid`, `--proc /proc`, `--die-with-parent`,
   `--tmpfs /tmp`), one `--bind R R` per writable root, `--chdir <cwd>`, then
   `-- bash -c <command>`. When `confined` is false (dsh's
   `danger-full-access`), the scope stays and `bwrap` is dropped entirely.

5. **Spawn with a cleared environment.** `run_inner` spawns `systemd-run`
   with `.env_clear()` plus exactly `spec.env`, stdin null, stdout and stderr
   piped. The environment travels through the spawn environment, never on
   argv, because other processes can read `/proc/<pid>/cmdline`.

6. **Drain the pipes.** Two reader threads (`spawn_reader`) take the pipes.
   Each keeps the last 64,000 bytes (`KEEP`) in memory. When a stream passes
   `KEEP` in total, the reader opens a spill file and writes everything read
   so far into it; past `SPILL_MAX` (64 MiB) the file is deleted and the
   stream stays truncated. A file error ends the spill but never stops the
   drain.

7. **Wait in slices.** A waiter thread owns the child, calls `child.wait()`
   and sends the status over a channel. The main loop waits on that channel
   in 50 ms slices (`POLL_SLICE`), checking each slice against the timeout
   and (when given) an interrupt flag. Whichever comes first wins; a status
   that already arrived is always preferred, so a command that finishes as
   the flag is raised completes normally.

8. **Kill on timeout or interrupt.** `kill_and_collect` sends SIGTERM to the
   whole scope (retried, see below), waits up to 3 s, then SIGKILL, waits up
   to 5 s, then SIGKILLs the `systemd-run` process directly and blocks for
   the status. The result carries `timed_out` or `interrupted`.

### Killing without losing the signal

Right after a spawn the scope may not be loaded yet, or may be loaded with an
empty cgroup (the payload has not entered it), so a scope kill can reach
nobody. The code handles this in three functions of `lib.rs`:

- `kill_scope` runs `systemctl --user kill --kill-who=all --signal=<sig>
  <unit>.scope`, capped at 5 s, and reports whether the signal was delivered.
- `kill_scope_retried` retries it every 50 ms while the child is alive, up to
  2 s.
- `signal_job` retries the scope kill the same way, then also signals the
  child's pid directly with `kill -TERM <pid>`, so a kill right after the
  spawn is never lost. It never signals a child that already exited: its pid
  may belong to another process by now.

The direct kill at the end of `kill_and_collect` follows the same rule: it
only fires while the waiter flag says the child is still alive.

### Background commands (`dsh-exec::spawn_background`)

`spawn_background` builds the same argv and environment, spawns, and returns
a `BackgroundCommand` without waiting. `spec.timeout` is ignored: the caller
owns the deadline. Instead of in-memory capture, each pipe is drained into a
file on disk (`spawn_stream_reader`): the file is created lazily on the first
byte (mode 0600), every byte is written while the total stays within
`SPILL_MAX`, and past the cap the bytes are dropped while the stream keeps
draining. `StreamLog` carries the path plus atomic counters: `written` (bytes
that reached the file) and `done` (the reader reached the end of the pipe).
The caller reads deltas with `read_stream(stderr, from, to)` and can get the
foreground-shaped view with `captured()` (last `KEEP` bytes plus the spill
path). `poll`, `wait_timeout` and `finish` observe the child; `kill` does the
never-lost SIGTERM; `kill_escalated` is SIGTERM, 3 s, SIGKILL, 5 s — the same
escalation as a foreground timeout.

### The runner binary (`dsh-runner`)

The runner is spawned by a parent inside a systemd scope (the contract of
`docs/runner-contract.md`):

```
systemd-run --user --scope --quiet --collect --unit=dsh-subprocess-... -- \
  <runner> -- <target argv...>
```

with the environment carrying `DSH_SUBPROCESS_RUNNER=<absolute path ending
in launch-request.json>`, never the locator in argv.

1. `main.rs` reads and removes `DSH_SUBPROCESS_RUNNER` from the environment.
   No selector means exit 127, no output, no file — mirroring the JS
   standalone path.
2. `parse_runner_target_argv` requires the first argument to be `--` and at
   least one target entry after it; otherwise a startup error is reported and
   the process exits 127.
3. `linux_launch_files_from_locator` validates the locator: absolute path and
   basename exactly `launch-request.json`. The startup-error file is a sibling
   derived with `posix_dirname`.
4. The request is consumed one-shot: read, **unlink before parsing** (so a
   second consumer cannot race), parse as JSON, validate. Validation rules:
   `cwd` string, `env` object of strings, optional `pipeFds` list of 0, 1 or
   2, optional `control: "pipe"`. Any failure publishes a startup error and
   exits 127.
5. `chdir_and_exec` changes to the request's cwd, takes the post-chdir cwd
   for PATH joining, and searches: a program containing `/` is tried directly;
   a bare name is joined with each `PATH` entry (missing `PATH` falls back to
   `/usr/bin:/bin`). Failures classify as: ENOENT/ENOTDIR keep searching,
   EACCES is remembered (first one wins) and searching continues, anything
   else stops the search. At the end the remembered permission error is
   thrown, or ENOENT if nothing better.
6. `execve_prepared` prepares descriptors and replaces the process image:
   clear `FD_CLOEXEC` on 0, 1, 2 (plus fd 7 when `control == "pipe"`); clear
   `O_NONBLOCK` only on the listed pipe fds; reset SIGPIPE and SIGXFSZ to the
   default disposition (an ignored disposition would survive execve and make
   pipelines print "Broken pipe"); `execve` with exactly the request env, in
   V8's key order (`envp_order`: canonical uint32 array-index keys first,
   ascending, then the rest in document order), nothing inherited. `ENOEXEC`
   retries once with `/bin/sh <file>`.
7. On success the image is replaced and nothing returns. On failure the error
   is reshaped into a `StartupError` and written to `startup-error.json`
   (open with O_CREAT|O_EXCL, mode 0600), then exit 127.

`error.rs` holds the bounded error shapes: `StartupError` serializes to
`{"type":"error","error":{...}}` with JSON.stringify-compatible escaping, and
the errno tables use Node's own message strings, not glibc's.

### The job registry (`jobs.rs`)

1. **Start.** Every `bash` call registers its process as a job, foreground
   included. `JobRegistry::start` checks the cap (`MAX_ACTIVE_JOBS` = 10
   running + stopping jobs per owner), refuses with `JOB_LIMIT_REACHED` at the
   cap, mints the id `bash-` plus the first 16 hex digits of a v4 uuid
   (retried on collision), and queues a `job/registered` session event.
2. **Follow.** `sweep` asks every non-terminal job's process `try_exit()` and
   settles the ones that died. dsh-rs sweeps at every tool call, at every turn
   end, and while the session is idle (dsh's pump does this on a timer).
3. **Settle.** `settle` records the first terminal outcome, first-wins: a
   terminating signal is `killed` with `signal: <name>`; an exit code is
   `completed` with `exit code: N` — a nonzero exit is still `completed`,
   never `failed`. A confined job whose kept stderr tail contains "read-only
   file system" gets the sandbox denial marker and the escalation hint
   appended. A kill reason rides a killed settlement last. The
   `job/settled` event carries dsh's key order and fields.
4. **Read.** `read` gives the model the output since the previous read: the
   per-stream cursors (`out_cursor`, `err_cursor`) advance to the current
   totals, and a stream is lossy only when it outgrew `SPILL_MAX` (then the
   notice names the spill file).
5. **Kill.** `kill` sweeps first; a finished job answers `AlreadyFinished`
   with its status; a live job gets `process.kill()`, status `stopping`, and
   the settlement cause recorded as `kill`. Cancel first, then state changes:
   a throw leaves the lifecycle unchanged.
6. **Teardown.** When the session ends, `teardown` cancels every live job with
   reason `owner disposed`, escalates the kill, settles each with cause
   `teardown`, and clears the registry (dsh's `disposeOwned`).

The model-facing side is `job_tool`, which dispatches the three tools:

- `job_output` validates arguments (dsh's exact schema messages), waits when
  asked (`min(timeout_ms ?? 30_000, 600_000)`; a timed-out wait is not an
  error), then reads and renders: the delta, stderr under a `[stderr]` marker,
  the dropped-output notice when a stream outgrew memory, or
  `(no new output)`, then the status line `[status: ...]`.
- `job_list` lists every job in registration order, or `(no background jobs)`.
- `job_kill` requests cancellation, or reports the finished job with its
  status line.

### How `bash` ties the two layers (`local_tools.rs`)

- `bash_foreground` (no registry): `dsh_exec::run` or `run_interruptible`,
  then render. A ran call is never an error, whatever it printed.
- `bash_background` (`run_in_background: true`): `spawn_background`, then
  `jobs.start`; answers `started background job <id>`; the cap refusal is the
  call's error text.
- `bash_job_wait` (foreground with a registry, dsh's `waitOnJob`): spawn,
  register, then loop sweeping and peeking the exit. Settled inside the
  timeout: the record leaves silently (the model never saw the id) and the
  result renders from the kept tails. Interrupted: kill with reason `tool call
  aborted`, wait up to 8 s for the settlement, remove, answer the
  started-interrupted text. Deadline passed: the job keeps running and one
  consuming read seeds the answer with the output so far, followed by
  `[still running after <ms>ms; moved to background job <id>]`, so a later
  `job_output` continues exactly where this answer stops. If `start` refused
  at the cap, the call falls back to `bash_foreground` (the deadline kill
  applies instead).

## Important types and functions

| Where | Name | Job |
|---|---|---|
| `dsh-exec/src/lib.rs` | `ExecSpec` | Everything needed to run one command: command, cwd, writable roots, env, timeout, confined flag. |
| `dsh-exec/src/lib.rs` | `target_env` | Scrub credential-shaped names, force terminal overrides, sort. |
| `dsh-exec/src/lib.rs` | `build_argv` | The systemd-run + bwrap + `bash -c` argv, in dsh's order; drops bwrap when unconfined. |
| `dsh-exec/src/lib.rs` | `unit_name` | Unique scope stem `dsh-rs-exec-<pid>-<nanos>`. |
| `dsh-exec/src/lib.rs` | `run`, `run_interruptible`, `run_inner` | Run and collect: spawn, drain, wait in slices, kill on timeout/interrupt. |
| `dsh-exec/src/lib.rs` | `Captured`, `KEEP`, `SPILL_MAX` | One output stream: last 64,000 bytes kept, spill file up to 64 MiB. |
| `dsh-exec/src/lib.rs` | `spawn_reader` | Drain one pipe into memory + spill file; file errors never stop the drain. |
| `dsh-exec/src/lib.rs` | `kill_scope`, `kill_scope_retried`, `signal_job` | The never-lost scope kill, then the direct pid kill. |
| `dsh-exec/src/lib.rs` | `kill_and_collect` | SIGTERM 3 s, SIGKILL 5 s, direct kill, collect the status. |
| `dsh-exec/src/lib.rs` | `spawn_background`, `BackgroundCommand` | Start without waiting; stream files, deltas, poll/wait/kill/kill_escalated. |
| `dsh-exec/src/lib.rs` | `exit_pair` | `(code, signal)` of a settled process, as the registry records it. |
| `dsh-runner/src/main.rs` | `run`, `run_linux`, `consume_request` | The runner flow: selector, target argv, one-shot request consume, exec, publish failures. |
| `dsh-runner/src/protocol.rs` | `parse_runner_target_argv`, `validate_request`, `linux_launch_files_from_locator` | The wire rules: `--` delimiter, request validation, locator check. |
| `dsh-runner/src/protocol.rs` | `syntax_error_message` | V8-style JSON syntax error text for the consume phase. |
| `dsh-runner/src/exec.rs` | `exec_linux_target`, `path_candidates` | The bare-name search: PATH joining, failure classification. |
| `dsh-runner/src/exec.rs` | `envp_order` | V8 key order for the envp. |
| `dsh-runner/src/io.rs` | `chdir_and_exec`, `execve_prepared` | Descriptor preparation and the execve with exactly the request env. |
| `dsh-runner/src/io.rs` | `write_startup_error` | O_EXCL 0600 startup-error write. |
| `dsh-runner/src/error.rs` | `StartupError`, `errno_code` | The bounded error shapes and Node's errno tables. |
| `dsh-agent/src/jobs.rs` | `JobRegistry`, `JobRecord` | One registry per session: jobs, cursors, queued events. |
| `dsh-agent/src/jobs.rs` | `JobProcess` | The process side as a trait; production is `BackgroundCommand`, tests inject a fake. |
| `dsh-agent/src/jobs.rs` | `JobStatus`, `SettleCause` | Wire vocabulary: running/stopping/completed/killed/failed; producer/kill/teardown. |
| `dsh-agent/src/jobs.rs` | `start`, `sweep`, `settle` | Register, observe exits, record the first terminal outcome. |
| `dsh-agent/src/jobs.rs` | `read`, `wait`, `kill`, `teardown` | The consuming read, the block-until-settled wait, the cancellation request, the session end. |
| `dsh-agent/src/jobs.rs` | `job_tool`, `render_job_output`, `render_promoted` | The three tools and their dsh-exact texts. |

## One real example, start to end

The model calls `bash` with `run_in_background: true` and a long
`find . -name '*.rs'` that will outlive the call.

1. `local_tools.rs` parses `run_in_background`, builds the `ExecSpec`
   (`exec_spec`: command, workspace cwd, writable roots, `target_env`, the
   call's timeout, confined true).
2. `bash_background` checks the interrupt flag, then calls
   `dsh_exec::spawn_background`. `build_argv` makes the scope argv;
   `systemd-run` spawns, bwrap binds the workspace read-write and the rest
   read-only, `bash -c find ...` starts. Two reader threads drain the pipes
   into lazily created spill files.
3. Back in `bash_background`: `jobs.sweep()`, then `jobs.start(...)`. The cap
   is free; the id becomes `bash-3f9a...` (16 hex of a v4 uuid); a
   `job/registered` event is queued with jobId, owner, kind `bash`, label
   (the command), startedAt and the tool call. The tool answers
   `started background job bash-3f9a...`, not an error.
4. Later the model calls `job_output` with that id. `job_output` validates,
   does not wait, calls `jobs.read`: `sweep` finds the job still running; the
   delta between the cursor and the current totals is rendered, stderr under
   `[stderr]` if any, then `[status: running]`.
5. The job passes 64 MiB of output: the stream files hit `SPILL_MAX` and the
   bytes are dropped. A later read has `lossy: true`; the answer appends
   `[some output was dropped from memory; full output: <spill path>]`.
6. The model calls `job_kill` with a reason. `kill` sweeps, the job is live:
   `process.kill()` runs `signal_job` (retried scope kill, then `kill -TERM`
   on the pid), status becomes `stopping`, settle cause recorded as `kill`.
   The tool answers `requested cancellation of job bash-3f9a...`.
7. The next `sweep` sees the process dead on a signal: `settle` records
   `killed`, detail `signal: <name>`, the kill reason appended last, and
   queues the `job/settled` event with finishedAt, status, cause `kill`,
   producerReported and detail. `job_list` now shows the job as `killed`; the
   record stays until the session ends.
8. If the session ends first, `teardown` would have killed and settled it
   with cause `teardown` and reason `owner disposed`.

## Decisions behind it

Only the ones the code comments explain:

- **The environment never rides on argv.** `run_inner`'s comment: other
  processes can read argv via `/proc/<pid>/cmdline`, so the env goes through
  the spawn environment with `.env_clear()` plus exactly `spec.env`.
- **Unconfined keeps the scope.** `build_argv`: when `confined` is false,
  "the scope and the timeout stay, the bwrap profile is what the escalation
  lifted".
- **The kill is retried because early kills are lost.** `signal_job`: right
  after the spawn systemctl can accept a kill into an empty scope; the child
  itself gets the signal so the kill is never lost, and an already-exited
  child is never signalled because its pid may belong to another process.
- **The spill holds the full output.** `spawn_reader`: before the spill
  opens, everything read is kept so the file can hold the full output from the
  start; a file error ends the spill but never stops the drain.
- **A request is consumed one-shot.** `main.rs`: unlink before parsing, so a
  replay cannot read the same request twice.
- **SIGPIPE and SIGXFSZ are reset before execve.** `io.rs`: ignored
  dispositions survive execve, and without the reset every command would
  inherit them ignored (early-closing pipelines print "Broken pipe").
- **A nonzero exit is `completed`, never `failed`.** `settle`: dsh's
  `processOutcome` maps an exit code to `completed` with the code as detail.
- **Cancel before state change.** `kill`: a throw leaves the lifecycle state
  unchanged; last writer wins on the reason.
- **A timed-out wait is not an error.** `job_output`: the job keeps running
  and the read renders its live status.
- **The promoted read seeds the continuation.** `render_promoted`: one
  consuming read taken at the wait's expiry, so `job_output` continues
  exactly after it.

## What can go wrong, and what the code does

- **`systemd-run` cannot spawn** (missing binary, no user bus): `run` and
  `spawn_background` return `Err("spawn systemd-run: ...")`; the tool answers
  it as an error text.
- **The scope kill cannot be delivered** (scope not loaded yet): retried every
  50 ms up to 2 s while the child is alive; then the direct pid kill. If even
  that path fails, the escalation ends with `kill_and_collect` blocking on
  the status channel.
- **A stream outgrows 64 MiB**: the spill file is deleted (foreground) or the
  bytes are dropped (background) and the stream stays truncated; the model
  gets the dropped-output notice naming the spill file when one exists.
- **The interrupt flag fires during a foreground run**: the scope is killed
  like a timeout and the result carries `interrupted: true`; the tool answers
  the started-interrupted text and marks it an error.
- **The registry is at the cap**: `start` refuses with `JOB_LIMIT_REACHED`; a
  background call errors, a foreground call falls back to the deadline kill
  (`bash_foreground`).
- **The job id is unknown to the tools**: every tool answers
  `Error: unknown job <id>` and flags the call as an error.
- **The runner's locator is invalid** (not absolute, wrong basename): exit
  127; the startup error is published only through a valid locator, and a bad
  locator means no file at all.
- **The runner's exec fails**: ENOENT/ENOTDIR keep the search going, EACCES
  is remembered and the search continues, anything else stops; the final
  error is written to `startup-error.json` (O_EXCL 0600) and the process
  exits 127. If the write itself fails, the failure is retried once through
  the locator and swallowed (as the JS does).
- **A confined job hits the read-only filesystem**: the settlement detail
  carries the sandbox denial marker and the escalation hint, so the model
  knows to escalate rather than retry.
- **What is not clear in the code**: how `dsh-runner` is spawned by the dsh
  harness in production is only described by `docs/runner-contract.md`; no
  dsh-rs code in this chapter's sources spawns it (only its own tests). The
  exact dsh TypeScript line numbers quoted in the comments were not re-checked
  against the dsh sources while writing this chapter.