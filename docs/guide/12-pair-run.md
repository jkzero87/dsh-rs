# Chapter 12 — The run: two agents working at once

Sources read for this chapter, on 2026-12-31: `crates/dsh-pair/src/pair.rs`
(1193 lines), `crates/dsh-pair/src/hands.rs` (739) and
`crates/dsh-pair/src/gocmd.rs` (1757), with the board of chapter 11
(`crates/dsh-pair/src/lib.rs`) for the names the run uses.

## What this part is for

- `pair.rs` is the loop: three threads, one lock, one wake-up flag; it takes
  orders from the board, calls the model, and records what each agent did.
- `hands.rs` is the git: three clones of the repo, and the moves that put a
  line of commits on top of main and run the checks before it.
- `gocmd.rs` is the `go` command: it plans a goal, runs it without stopping,
  and speaks a wire of JSON lines on stdout so a chat can watch.
- The board decides what happens next (chapter 11); the hands move the work;
  `go` ties both together and writes the final report.
- One run, two agents, one main repo: nothing is pushed, and main changes
  only in the last step of a join.

## The big picture

```
 dsh-pair go "GOAL"                     stdout: one JSON line per event
   |                                    (the "wire": Plan, Step, Frame, Final)
   v
 gocmd::cmd
   |  engines answer?  repo clean?  one go at a time in the home?
   |  plan_phase: serve_step on --url-b  ->  Plan { tasks }
   v
 run_phase
   |  Hands::open: clones home/a, home/b, home/join
   |  board = plan.board();  ServeWorker = the model behind a step
   v
 pair::run  — one Mutex (shared state), one Condvar (wake-ups)
   |
   +-- agent_thread A --+   Board::next -> Write / Review / Fix / Wait
   +-- agent_thread B --+   hands.update, worker.write/review/fix, hands.work
   |
   +-- join_thread        Board::next_joins -> hands.join_parts
            cherry-pick in home/join, run checks, ff-only into main repo
   |
   v
 Summary -> build_final_text -> Final line
```

Terms used below, explained once:

- **thread**: a line of work inside one program; three run at the same time.
- **Mutex**: a lock. Only the thread holding it may touch the shared state;
  the others wait.
- **Condvar**: a wake-up flag paired with the lock. A thread waits on it
  until another thread says "something changed". No sleeping, no polling:
  every change wakes the others (`pair.rs` header).
- **clone**: a full copy of a git repo. A **worktree** is not used here: it
  would commit into the main repo's `.git`, outside the folder the sandbox
  lets a session write (`hands.rs` header).
- **tip**: the hash of the last commit of a line. A **line** is the commits
  of one agent that are not joined yet.
- **cherry-pick**: take one commit and apply it on top of another line.
- **fast-forward merge** (`merge --ff-only`): move main's pointer forward to
  a commit that already has main's history; no new commit is made.
- **wire**: the protocol of `go` — one JSON object per line on stdout;
  everything else goes to stderr.
- **serve child**: the engine process the worker starts for one step, talked
  to over HTTP.

## How it works, step by step

### 1. `go` starts, and spends nothing until the ground is right

`cmd` (`gocmd.rs`) parses the flags with `crate::args::parse`, makes the home
path with `go_home`, and installs the SIGTERM handler. Then it checks, in
this order, and stops with an early `Final` line on failure:

1. both engines answer: an `http://` URL gets a TCP connect, 2 seconds
   (`http_target`, `connect`);
2. the main repo is on branch main with no changes in tracked files;
3. only then the home folder is made and the lock taken (`Lock::take`):
   a second `go` in the same home refuses with an error and no wire.

A thread reads stdin (`stdin_reader`) and queues approval answers per agent
(`Approvals`); an ask with stdin ended fails closed as "rejected".

### 2. The plan

`plan_phase` sends the cut prompt (`cut_prompt.txt`, with `GO_EXTRA` for the
question case) through `serve_step` on agent B's URL. The guard: the repo's
`git status` must not change across the step. The answer goes first through
`crate::direct::cut` (the divided form, `TASK n:` lines), then through
`json_part` + `Plan::parse`. Rules of the loop:

- a plan of one task over two or more files is sent back once
  (`single_task_fault`);
- a plan that leaves one agent waiting (`measure.total / measure.longest <
  1.6`) is sent back (`waiting_fault`);
- a plan of two or more tasks gets the coverage check (`coverage_check`) on
  agent A's URL, at most twice: each missing part becomes one fault;
- at 3 sends, the best kept candidate (`best_kept`) is accepted;
- `{"answer": TEXT}` with no plan ends the run with TEXT, no run.

### 3. `run_phase` sets the stage

`Hands::open` clones the three copies if missing. Both agent copies are reset
to `origin/main` (`hands.reset`). Commit identity is set in the copies only
when `git config` gives nothing. Checks come from `.dsh-pair.json` through
`defaults::read_checks`, each wrapped in `sandbox_check` keeping its `paths`.
`board.module(i)` groups tasks that share files; `States` is the shared table
of what each agent took and changed. `ServeWorker` implements the `Worker`
trait of `pair.rs`: one serve child per step, prompts of `crate::worker`,
sessions under `<home>/sessions`, every frame on the wire, every ask from
the wire. The `on_event` callback turns each `Event` into a `Step` wire line
and marks joined tasks ready in `States`.

### 4. The agent thread: take an order, copy it, release the lock

`agent_thread` (`pair.rs`) loops under the lock. `Board::next(agent)` gives
one of four orders. Nothing that is slow — no git, no worker, no check — ever
runs under the lock; the thread copies what the step needs and releases it.

- `Order::Wait`: wait on the Condvar until the order changes.
- `Order::Write(id)`: if A and B are both free on B's first write, A yields
  (`yields_write`) and waits for B. Then `board.start` records the order,
  `running` counts up, `busy` and `writing` go true for this agent, and the
  step copies `{id, task}` out.
- `Order::Fix(id)`: like Write, with `busy` true; the step also copies the
  report a review or a join left (`st.reports[id]`).
- `Order::Review(id)`: the step copies the writer's tip, the `commits` the
  writer counted, `back` (commits after this task on the writer's line) and
  the reviewer's own tip. The review shows the writer's commits at that tip.

### 5. A write or a fix: `write_or_fix`

The thread first waits until no join of its line runs (`joins_running`), so
the update never replays a commit main already took, and reads `open` (how
many commits the line holds). Then, lock released:

1. `hands.update(agent, open)`: fetch `origin/main`, then
   `git rebase --onto origin/main HEAD~{open}`. The joined commits drop out,
   the open ones sit on top. A conflict aborts the rebase and returns
   `on_top: false`; the run stops — it needs a person.
2. The moment the line is on top, `busy` is lifted and the join thread
   wakes: a join may now run while the worker works. That is safe because
   the join works from the tip, count and open copied under the lock, not
   from the end of the branch (`write_or_fix` comment).
3. `worker.write` (or `worker.fix` with the report) calls the model in the
   copy. `Err` resets the copy to the start commit (`hands.reset`) and the
   step is `Outcome::Bad`.
4. `hands.work(agent, start_commit)` counts the commits since the start,
   lists the files they touched, and lists uncommitted files. No commit, or
   left files: reset, `Outcome::Bad`. The reason names the agent's answer
   when it has one: `answer_summary` keeps `ASK:`/`LEFT:` lines whole and
   cuts the rest to 300 characters.
5. `Outcome::Ok {commits, files, head}`.

Back under the lock: `Ok` pushes `(id, commits)` onto the agent's line, sets
the tip to `head`, and closes the task (`board.written` / `board.fixed`).
`Bad` calls `fail`: `board.dropped`, the task's fail count grows, and the
second failure on the same task stops the run. `Fatal` stops it at once.

### 6. A review: show, read, hide — always hide

`hands.show(reviewer, tip, back, commits)`: the reviewer's copy must be
clean; the tip is fetched from the other agent's copy (never from the end of
its branch, that agent may have committed since the count); the copy goes
detached to `tip~{back}`; the diff of `commits` commits ending there is
returned. `worker.review` reads it. Then `hands.hide` — forced checkout of
main and `git clean -fd` — runs whatever the verdict was. A failed review
resets the reviewer's copy to its own tip when it has one. The report of the
verdict is kept on the task for its fix.

### 7. The join thread

`join_thread` loops on `Board::next_joins()` under the lock. It waits while
any part's agent is `busy`, or while a single-part join's count is held
(`held_wait`: the agent is writing another piece, or its line grew past the
count, and this same count was not held before). When it takes a join, it
copies a `PartJob` per part — agent, count, the commits of those entries,
the open count, the tip, the first task — and releases the lock.

### 8. `hands.join_parts`: the git of the join

Five steps (`hands.rs` doc), in the join copy, on an attempt that may run
twice:

1. fetch `origin/main`, detach forced on it, `clean -fd`;
2. per part: fetch its tip from its agent's copy, take the first `commits`
   of the `open` commits ending there, oldest first (`rev-list --reverse`);
   one cherry-pick for all parts with `--allow-empty
   --keep-redundant-commits`, so a commit already in main does not stop the
   pick as empty. A conflict names the files, aborts, and returns
   `Joined::Conflict`;
3. the checks the change needs (`checks_to_run`), in order, output appended
   to `home/join.log`. The first that fails or passes its `limit` stops with
   `Joined::Red` and the last 4000 characters (`tail_of`). A check runs in
   its own process group, so the limit kills the whole group;
4. the main repo must be on main with no tracked changes, else
   `Joined::Blocked`. If main moved while the checks ran, start again from
   step 1 once; the second time, Blocked. Then fetch the joined commit from
   the join copy and `git merge --ff-only` — the only place main changes;
5. `Joined::Done`. Nothing is pushed.

Back in `join_thread`, `Done` reads the task ids before their entries leave
the line, `board.joined_parts`, drains the entries, counts the join.
`Conflict` or `Red` fail the join: the files or the tail become the report
of one target task (`board.join_failed_parts`), with `with_proves_note` when
that task proves another — the note lifts the two house rules for this fix
only. `Blocked` or `Err` stops the run.

### 9. The end

When `Shared::over()` is true — nothing runs, and every task is Joined, or
some Stuck, or no order is left — all three threads return. `pair::run`
reads the `Timer` (it recorded every event: span, work minutes per agent,
seconds per piece) and the counters, and returns a `Summary`. `go` checks
every task joined and nothing stopped, runs the "after" build commands if
the run is ok (`run_after_command`, output to `home/build.log`), writes the
final text with `build_final_text`, appends one line per LEFT kept, and
emits the `Final` wire line.

## The important types and functions

`pair.rs`:

- `Worker` (trait): what the model does — `write`, `review`, `fix`. The
  three calls block; the loop runs them with the lock released.
- `What`, `Event`, `Summary`, `CheckEnd`, `AgentTime`, `PieceTime`: the
  vocabulary of the run — one step line, the end report, check verdicts,
  work/wait minutes per agent, seconds per piece.
- `Shared`: all the state under one Mutex — board, tips, line entries,
  busy/writing/held per agent, fails and reports per task, counters.
- `Timer` / `PieceAcc`: reads work and piece times off the events; a join
  never counts in a piece.
- `run`: spawns the three threads in `thread::scope`, wraps `on_event` with
  the timer, builds the `Summary`.
- `agent_thread`: one agent's loop — order, copy, release, step, result.
- `write_or_fix`: update, worker, work; reset on any failure; `Outcome`.
- `answer_summary`: the one-line reason from an answer.
- `fail`: drop the task, count it, stop on the second failure.
- `join_thread`: the join loop; `PartJob` / `Job`: what a join copies under
  the lock; `proves_note` / `with_proves_note`: the report note for a
  proving task.
- `yields_write`, `held_wait`: the two wait rules of the threads.

`hands.rs`:

- `Hands`: the main repo and the home of the three clones.
- `open`: require branch main; clone `a`, `b`, `join` when missing.
- `update`, `work`: before and after a write or a fix — rebase the line on
  top of main, then count what it did.
- `show`, `hide`, `reset`: a review (detached read, then forced clean), and
  the reset of a failed step.
- `join_parts` (and the one-part `join`): the five steps above.
- `Check`, `Joined`, `Start`, `Work`, `Part`: the data of the join.
- `checks_to_run`, `path_covers`: which checks a change needs. A file in no
  check's paths runs every check, save a `.md` file: notes alone run no test.
- `run_check`, `run`, `git`, `tail_of`: the processes — git with separate
  arguments, hooks off (`core.hooksPath=/dev/null`), checks in a process
  group with a scrubbed environment (`dsh_exec::target_env`).
- `main_repo_blocked`, `rebase_in_progress`, `cherry_pick_in_progress`: the
  guards.

`gocmd.rs`:

- `cmd`: the subcommand — checks, lock, plan, run, build, final text.
- `plan_phase`, `coverage_check`, `json_part`, `parse_missing`: planning.
- `run_phase`: the stage setup and the call to `pair::run`.
- `ServeWorker` and its `Worker` impl: the model behind a step; `piece`
  keeps one session per (agent, module) and resumes it, falling back to a
  new session when the resume fails; `record_changes` feeds `States`.
- `build_final_text`, `left_undone`, `piece_time_text`, `run_after_command`:
  the end of the run.
- `Lock`, `Approvals`, `stdin_reader`, `new_session_id`: home lock, wire
  approvals, session ids.
- `install_term`, `on_term`, `kill_child_groups`, `STOPPED`: SIGTERM raises
  a flag; a monitor thread kills the children's process groups.

## One example, start to end

`dsh-pair go "Add --quiet to report"`, a plan of two tasks: task 0 adds the
flag in `reportcmd.rs` (agent A writes), task 1 updates the tests (agent B).

1. `cmd`: both engines answer, repo clean, lock taken. `plan_phase` gets the
   two-task plan from the serve child on `--url-b`; coverage check passes.
2. `run_phase` clones `home/a`, `home/b`, `home/join`, resets a and b to
   `origin/main`, builds the board, starts `pair::run`.
3. A's thread: `Board::next(A)` gives `Write(0)` (first in its module). It
   copies the task, sets busy, releases the lock. `update` rebases onto
   `origin/main` (nothing open yet), the ServeWorker sends `write_prompt` to
   the engine in `home/a`, the engine commits `reportcmd.rs`. `work` reports
   1 commit, files `[reportcmd.rs]`. Back under the lock: entry `(0, 1)`,
   tip set, task Written. Wire: `Step` lines around it.
4. B's thread writes task 1 in `home/b` the same way: entry `(1, 2)`.
5. A's thread now: task 0 is `ToReview` by B — `Review(0)`. `show` fetches
   B's tip from `home/b`, detaches, diffs the 2 commits; `worker.review`
   answers clean; `hide` returns the reviewer's own copy (A) to branch main,
   forced, cleaned. `board.reviewed(0, false)`.
6. When both tasks are written, `Board::next_joins()` gives a join of A's
   line and B's line. The join thread copies the `PartJob`s and waits while
   anyone is busy. `join_parts`: detach on `origin/main`, fetch both tips,
   cherry-pick task 0's commit then task 1's commits; the `.dsh-pair.json`
   check (paths `crates/`) runs, passes; main repo clean and unmoved;
   fetch the joined head, `merge --ff-only` — main now has both. `Done`.
7. A's line drains; the tasks are Joined. `over()` is true; the threads end.
   `Summary`: joins 1, board all Joined. `go` emits `Final {ok: true}` with
   the tasks-done, checks, minutes and per-piece lines.

## The decisions the comments explain

- Full clones, not worktrees: a worktree commits into the main repo's
  `.git`, outside the sandbox folder (`hands.rs` header).
- No git, worker or check under the lock (`pair.rs` header); every change
  wakes the others, no sleeping and no polling.
- `busy` lifts when the update puts the line on top, before the worker runs:
  a join works from the copied tip/count/open, so it is safe (`write_or_fix`).
- Always read the other copy's branch main, never its HEAD: that agent may
  be reviewing, detached on another commit (`hands.rs` header).
- Git never through a shell; hooks off — an agent can write there, and a
  hook would run outside its sandbox — and no fsmonitor daemon (`hands.rs`,
  `run`).
- Checks run with the scrubbed environment: inheriting the terminal would
  leak keys (`hands.rs`, `run_check`).
- `--allow-empty --keep-redundant-commits`: a commit already in main must
  not stop the pick as empty (`hands.rs`, `join_parts` doc).
- Hide runs whatever the review verdict was (`pair.rs`, Review step).
- The proves note lifts the two house rules for the fix only, and forbids
  weakening a test (`proves_note`).
- The SIGTERM handler does the one thing a handler may do: raise the flag;
  the monitor thread kills the children (`gocmd.rs`, `on_term`).
- A failed build changes nothing of the result: the work is already joined
  (`gocmd.rs`, build comment).
- Nothing of the run is spent until the repo is right; the lock is taken
  before planning, so a failed go leaves no home behind (`cmd` comment).
- Stop means: no new orders, let running work end, and return with the
  reason (`pair.rs` header).

## What can go wrong

- The worker fails, leaves no commit or leaves uncommitted files: the copy
  is reset to the commit the step started from, the task is dropped
  (`board.dropped`), and the second failure on the same task stops the run.
- `update` conflicts on the rebase: `on_top` false, `Outcome::Fatal` — the
  line needs a person, the run stops.
- A join conflicts: the files become the report of one task; a Fix order
  follows. A check fails or passes its limit: the last 4000 characters of
  `join.log` become the report the same way.
- A Red join of one part while the agent writes another piece, or its line
  already has more entries: the count is held, no fix runs now; the join
  thread waits for the line to grow or the writing to end, and the same
  join then runs once more.
- The main repo has tracked changes, or is off main: `Joined::Blocked`, the
  run stops. Main moved while the checks ran: one retry, then Blocked.
- A review fails, or its copy cannot be hidden: the reviewer's copy resets
  to its own tip, and the task is dropped through `fail`.
- A review answer is not a verdict: one rewrite session asks again; a
  second bad answer drops the task (`ServeWorker::review`).
- A session resume fails: the piece runs again in a new session, one line
  on stderr, the run goes on (`ServeWorker::piece`).
- SIGTERM: the flag raises, the monitor kills the children's process groups,
  the run ends with "stopped by SIGTERM" on the wire.
- A second `go` in the same home: refuses with an error, no wire
  (`Lock::take`).
- An engine that never answers: the early `Final` line names it before
  anything is spent.
- What is not clear in the code: the exact condition under which
  `Board::next_joins()` returns more than one part, and the meaning of the
  `held` count's "same count was not held before" edge, live in chapter 11's
  board code; the run only obeys what `next_joins` and `held_wait` give it.