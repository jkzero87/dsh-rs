# Chapter 11 — Two agents: the board

Sources read for this chapter: `crates/dsh-pair/src/lib.rs` (765 lines),
`crates/dsh-pair/src/plan.rs` (491 lines) and `crates/dsh-pair/src/direct.rs`
(842 lines), read on 2026-12-31.

## What this part is for

- A goal becomes tasks; tasks become a `Board`, and the board gives each of the two agents one order at a time: Fix, Review, Write, or Wait.
- The board only decides. No git, no model, no files, no threads, no clock (lib.rs doc).
- A task carries an id (its place in the queue, from 0), a title, files, lower ids it needs, and whether it is reviewed.
- The states of a task run Ready, Writing, ToReview, Reviewing, ToFix, Fixing, ToJoin, Joined, Stuck; the hands (piece 12b) do the work the board orders.
- This chapter follows one request from text to tasks to a finished join.

## The big picture

A **piece** is one task of the plan: one agent, one writing step, one commit
line entry. A **module** is what pieces share: tasks that share a declared
file, directly or through other tasks, are one module. A **line** is one
agent's list of ids it finished writing, in order; a **join** takes the first
`count` entries of one line off it and marks them Joined.

```
 request text
     |
     +-- direct::plan: already divided into TASK blocks? --> Plan
     |       Ok(None): the planner plans it (Plan::parse, faults back)
     |       direct::cut: a planner's answer in the divided form --> Plan
     |
   Plan (plan.rs): checked tasks, brief(id) per task
     |
   Plan::board(): one Board::add per task, set_proves after
     |
   Board (lib.rs): next(agent) -> Order per agent
     |
   Order::Write / Review / Fix / Wait, start(), then
   written / reviewed / fixed move the task along the line
     |
   next_joins() -> Join parts -> joined() or join_failed()
```

## How it works step by step

### 1. The request becomes a Plan, two ways

`go` first tries `direct::plan(request, repo)` (direct.rs:38). If the request
is the **divided form** — TASK lines with numbers 1, 2, 3..., each followed
by a `FILES:` line, an optional CONTRACT block before TASK 1, an optional
RULES after — `build` (direct.rs:327) makes the `Plan` itself: no planner
call, no coverage check. No TASK line at all, or a single TASK line whose
FILES line does not follow, is not the divided form: `Ok(None)`, and the
planner plans it. A broken line is an `Err` naming the reason.

The planner way is the JSON loop of `plancmd.rs`: the agent answers with
plan JSON, `Plan::parse` (plan.rs:72) checks it and sends every fault back,
at most 3 times. A planner answer written in the divided form goes through
`direct::cut` (direct.rs:51) instead: it drops the lines that start with
three backticks first, then merges the test pieces and calls the same
`build`.

### 2. What build does, in order

`build` (direct.rs:327) walks the lines once:

1. Finds the TASK lines (`task_of`, direct.rs:572): a line counts only at
   the start of the line, never indented. Checks the numbers go 1, 2, 3...
   in order.
2. Reads the CONTRACT text (the word alone on its own line before the first
   TASK) and the RULES text (the word alone on its own line). Both go to
   every task.
3. Per TASK: reads the FILES line (split on commas, trimmed), then the three
   optional lines in any order — `NEEDS: 1, 2` (numbers count from the
   form's 1, the plan counts from 0, so a need is one less), `REVIEW: yes`,
   and `READ: path#name` specs whose code `crate::kit::item` finds in the
   repo, under "CODE YOU NEED" (a spec that cannot be read is an Err, so a
   task with missing code never starts).
4. Joins the request of each task: CONTRACT text, task text, code block,
   RULES text.
5. A task another task needs gets a `gives`: the CONTRACT text, or its title
   when there is no contract.
6. The goal is the introduction, or the titles joined with "; " when there
   is none.
7. Serializes the plan and runs `Plan::parse` on it, keeping its faults as
   the Err reason — the built plan goes through the same checks as any
   plan.

`cut` adds one step before `build`: `merge_test_pieces` (direct.rs:192)
moves every piece whose files are all test files inside the code piece of
its place (the closest earlier one, else the first later one), because a
change and its tests are one piece and each is red without the other. The
merge does not happen when there is no code piece in its place, or when the
merged piece would need itself or a later one. The remaining pieces are
renumbered 1, 2, 3... and every NEEDS number is corrected to the piece that
remains.

### 3. Plan::parse checks the plan

`Plan::parse` (plan.rs:72) reads the JSON, then normalizes ids: a plan whose
ids are 0, 1, 2... in list order is kept; a plan numbered from 1 has 1
dropped from every need and prove. Then it collects **every** fault (empty
title or request, no files, bad file paths, duplicate files, needs not lower
ids, bad minutes, a needed task that does not say what it gives, proves
faults: not a lower id, also in needs, the proved task proves another, a
shared file, missing needs of the proved task, more than one prover). One
fault is one short sentence naming the task id, so the model can read them
and correct its own plan.

### 4. Plan::board() fills the Board

`Plan::board` (plan.rs:223) is one `Board::add` per task in order — `add`
(lib.rs:205) gives the next id, pushes State::Ready, no writer, and
recomputes the modules — then `Board::set_proves` for every task that
proves one.

A **module** (lib.rs:236, `recompute_modules` at lib.rs:244) is a connected
group of tasks sharing a declared file, counted from 0 in the order of
their first task. Files `written` adds later never change a module.

### 5. Board::next: who takes each piece

`next(agent)` (lib.rs:313) gives one order per agent, the first rule that
applies:

1. **Fix(id)**: a task this agent wrote is ToFix.
2. **Review(id)**: a task the other agent wrote is ToReview.
3. **Write(id)**: among the Ready tasks the agent may write.
4. **Wait**.

Before the rules: an agent that is writing, reviewing or fixing (`busy`)
gets Wait; the writer of a Stuck task gets only Review or Wait.

Rule 3, how it picks: a Ready task is **blocked** (`blocked`, lib.rs:698)
when something it needs or proves is Ready or Stuck, or when an older
Ready/Stuck task shares a file with it — tasks on the same file keep their
order. Then the task is **tied** (`tied`, lib.rs:718) to tasks that share a
file or one needs the other; it may be written when its open ties are all
by this agent, or it has no open tie at all. A proves partner never ties a
task. The tasks go into three groups by module — first the module where
this agent wrote its last piece, then a module nobody has started, then any
other — and within each the lowest id. The tasks the agent wrote the proves
partner of fall to the end (a separate set of groups scanned last): they are
taken only when nothing else is.

`start(agent, order)` (lib.rs:397) checks `next` gives that same order now,
then moves the state: Write makes this agent the writer and the task
Writing; Review makes it Reviewing; Fix makes it Fixing. The brief the agent
works from is `Plan::brief` (plan.rs:250): labelled parts — the goal, the
task, YOUR FILES, what other tasks leave, what this task must leave — one
empty line between parts.

### 6. The task moves along the line

- `written(id, touched)` (lib.rs:423): from Writing only. Adds the touched
  files to the task, pushes the id to the end of its writer's line, state
  ToReview — or ToJoin when review is false.
- `reviewed(id, faults)` (lib.rs:445): from Reviewing only. ToFix when it
  found faults, else ToJoin.
- `fixed(id)` (lib.rs:459): from Fixing only. The id goes again to the end
  of its writer's line (a fix adds the id again), state ToJoin. There is no
  second review.

### 7. Joins

`next_joins()` (lib.rs:475) computes the longest start of each line —
`longest_start` (lib.rs:751): every task ToJoin, no id repeated after the
start in its line, and a proving task has what it proves Joined or anywhere
in the start. When one line has a start, that one part joins. Only when no
line has a start are two parts looked for, one per line, that prove each
other (`two_parts`, lib.rs:518: the pair with the fewest entries in total,
the part whose first id is lower put first).

`joined(join)` / `joined_parts(parts)` (lib.rs:573, 580) take the entries
off the lines — which may have grown since — and mark the tasks Joined; the
checks run once at the end of the join.

A failed join (`join_failed_parts`, lib.rs:614) puts one task back: the last
task of the start (for one part) or the last proving task (for two parts).
First failure: ToFix. Second: Stuck. `resolved(id)` (lib.rs:647) is what a
person fixing a Stuck task in its writer's copy does: the same as `fixed`.

`dropped(agent)` (lib.rs:661) is what happens when a session dies: its
Writing goes back to Ready without writer, its Reviewing to ToReview, its
Fixing to ToFix.

## The important types and functions

lib.rs:

- `Agent` (lib.rs:74): one of the two agents; `other()` gives the other one.
- `State` (lib.rs:99): the state of a task; `is_open()` is true from Writing
  to ToJoin. From Writing on the task has a writer that does not change.
- `Order` (lib.rs:128): `Fix(id)`, `Review(id)`, `Write(id)`, `Wait`;
  `task()` gives the id when there is one.
- `Task` (lib.rs:147): id, title, files, needs, review, proves. `files`
  grows with what `written` really touched.
- `Join` (lib.rs:164): one agent and a count — the first `count` entries of
  its line.
- `BoardError` (lib.rs:171): `Need(id)`, `Prove(id)`, `State { id, state }`,
  `Wait`. Every method that does not fit the state returns it.
- `Board` (lib.rs:184): every task with its state and writer, one line per
  agent, the join-fail count, the declared files and the modules.
- `Board::add` (lib.rs:205), `module` (lib.rs:236), `set_proves`
  (lib.rs:276), `line` (lib.rs:305): the shape of the board.
- `Board::next` (lib.rs:313) and `Board::start` (lib.rs:397): the order and
  the taking of it.
- `Board::written` / `reviewed` / `fixed` (lib.rs:423, 445, 459): the
  closing of each step.
- `Board::next_joins` / `next_join` (lib.rs:475, 506), `joined` /
  `joined_parts` (lib.rs:573, 580), `join_failed` / `join_failed_parts`
  (lib.rs:606, 614), `resolved` (lib.rs:647), `dropped` (lib.rs:661): the
  joins and the failures.
- `blocked`, `tied`, `proves_partner`, `busy`, `lowest`, `push_to_line`
  (lib.rs:698–744): private helpers of `next` and the line.
- `longest_start` (lib.rs:751): the start of one line that can join.

plan.rs:

- `PlanTask` (plan.rs:31): one task of a plan, from JSON; `id` is checked
  and set to None after, `needs`, `review`, `gives`, `proves` may be
  missing.
- `Plan` (plan.rs:62): the goal and the tasks.
- `Plan::parse` (plan.rs:72): reads the JSON, normalizes ids, returns every
  fault.
- `Plan::board` (plan.rs:223): one `add` per task, then `set_proves`.
- `Plan::brief` (plan.rs:250): the text an agent gets for task id.
- `Plan::measure` (plan.rs:312) and `Measure` (plan.rs:382): total minutes,
  the longest chain of waiting tasks, the best gain of two agents, and the
  files 3 or more tasks touch.
- `append_fault` (plan.rs:371): the prompt with the answer and the faults
  sent back; the one append `plancmd` and `gocmd` use.
- `check_task` (plan.rs:414), `plain_form` (plan.rs:479), `waits`, `better`
  (plan.rs:399, 409): the checks and the measure helpers.

direct.rs:

- `plan` (direct.rs:38): the plan of a request already divided, or None.
- `cut` (direct.rs:51): the same form read from a planner's answer.
- `build` (direct.rs:327): the body the two share.
- `parse_pieces` (direct.rs:113) and `CutPiece` (direct.rs:93): the pieces
  of the divided form, enough for the merge.
- `merge_test_pieces` (direct.rs:192): tests-only pieces go inside the code
  piece of their place.
- `is_test_file`, `place_of` (direct.rs:65, 78): a test file is a `tests`
  folder or `_test.rs` / `_tests.rs`; the place is the first folder, or the
  first two under `crates/`.
- `task_of`, `is_marker` (direct.rs:572, 581): the line recognizers.

## One real example, start to end

The request of the test `the_form_with_an_introduction_and_rules`
(direct.rs:631), with REVIEW added to task 1:

```
Ship the lamp.

TASK 1: write a
FILES: a.txt
REVIEW: yes
Write a.txt with the word a.

TASK 2: write b
FILES: b.txt
Write b.txt with the word b.

RULES
Run the tests you touch.
```

1. `direct::plan` sees two TASK lines with FILES after each: the divided
   form. `build` finds the RULES text, reads both tasks, sets review true on
   task 1 only, joins each request with the RULES text, and makes the goal
   "Ship the lamp.". No needs, so no `gives`. `minutes` is 10.0 for both.
   `Plan::parse` passes.
2. `Plan::board()`: `add` gives id 0 (files a.txt) and id 1 (files b.txt).
   No shared file, so two modules: 0 and 1.
3. `next(A)`: not busy, no Stuck. No ToFix, no ToReview. Rule 3: task 0 is
   Ready, not blocked, tied to no open task; its module (0) is not started,
   so group 1; task 1 likewise. The first is the lowest id: `Write(0)`.
4. `start(A, Write(0))`: state Writing, writer A. The agent works from
   `brief(0)`: goal, "YOUR TASK: write a", YOUR FILES (a.txt), and the
   RULES line inside the request.
5. `written(0, ["a.txt"])`: id 0 goes to line A = [0]; review is true, so
   ToReview.
6. `next(B)`: rule 2 — task 0 is ToReview and A wrote it: `Review(0)`.
   `start(B, Review(0))`: Reviewing. B reads the commits after task 0's
   entry and finds no faults: `reviewed(0, false)` → ToJoin.
7. `next(A)`: rule 1 none, rule 2 none, rule 3: task 1 is Ready, not
   blocked, tied to no open task (a.txt and b.txt share nothing), so
   `Write(1)`; `start` makes it Writing with writer A. A writes and calls
   `written(1, ["b.txt"])`: review is false, so straight to ToJoin, and id
   1 goes to A's line — line A = [0, 1]. `next(B)` now: no Fix, no Review,
   and task 1 is not Ready: Wait.
8. `next_joins()`: line A = [0, 1], both ToJoin, no id repeated, no proves:
   the longest start is 2; line B is empty. One part: `Join { agent: A,
   count: 2 }`. `joined` takes both ids off line A and marks them Joined.
   The run can end: every task Joined.

## The decisions behind it

Only those the comments of the code explain:

- **The board only decides.** No git, no model, no files, no threads, no
  clock; the hands obey it (lib.rs doc, lines 1–4).
- **A proves partner never ties a task, and the agent that wrote one side
  of the proves relation gets the other side only when it has nothing else
  to write** — "so nobody is ever blocked by this rule" (lib.rs doc, lines
  40–43).
- **A proving task waits while what it proves is Ready or Stuck, then is
  written and reviewed while what it proves is still open** — a proving
  task never waits for a proved task to finish, only to start (lib.rs doc,
  lines 44–46).
- **The order inside one join does not matter, because the checks run once
  at the end** (lib.rs doc, lines 47–49; `longest_start` doc).
- **Nobody waits because of the module order**: an agent with nothing
  better takes a piece of the other's module (lib.rs doc, lines 31–32).
- **There is no second review after a fix: the join runs every test**
  (`fixed` doc, lib.rs:456–458).
- **`Plan::parse` returns every fault it finds**, "so the model can read
  them and correct its own plan" (plan.rs doc, lines 3–4).
- **A task another task needs must say what it gives**, one fault on the
  needed task naming the tasks that need it (plan.rs, lines 114–116); the
  same for a task another task proves (plan.rs, lines 181–183).
- **The proving task needs every task the proved task needs that shares a
  file with it**, "or the tests start without the file and do not compile"
  (plan.rs, lines 160–165).
- **A change and its tests are one piece, each red without the other** —
  that is why `cut` merges tests-only pieces into the code piece of their
  place (direct.rs doc, lines 46–50).
- **The merge does not happen when it would make a piece need itself or a
  later one** (direct.rs, lines 227–229).
- **NEEDS numbers count from the form's 1 and the plan from 0**, so a need
  is one less (direct.rs, lines 409–411).
- **The built plan goes through `Plan::parse`**, keeping its faults as the
  Err reason — the same checks as a planned plan (direct.rs doc, lines
  22–24).
- **A spec that cannot be read is an Err**, "so a task with missing code
  never starts" (direct.rs doc, lines 18–20).
- **The goal is the introduction, or the titles joined, so no agent gets
  the text of the other task** (direct.rs, lines 541–543).
- **The line mirrors that agent's commits that are not joined yet** (lib.rs
  doc, lines 13–14).

## What can go wrong and what the code does then

- **The request carries TASK lines with a broken form**: `direct::plan` /
  `cut` return an Err with one sentence naming the reason (numbers not 1,
  2, 3..., TASK without FILES, empty title, empty files list, CONTRACT after
  the first TASK, a NEEDS that is not an earlier task, a READ that cannot be
  read). `go` ends with the fault and starts nothing (gocmd.rs:236–242).
- **No TASK line, or a bare one**: `Ok(None)`, the planner plans it.
- **The plan JSON is broken**: `Plan::parse` returns the parser's own
  message as one fault; the faults go back to the planner, at most 3 times.
- **A task does not fit its state**: every board method returns
  `BoardError::State { id, state }`; `start` given Wait returns
  `BoardError::Wait`; a need or prove that is not a lower id returns
  `Need(id)` / `Prove(id)`.
- **A join fails**: `join_failed` puts one task back — ToFix on the first
  failure, Stuck on the second. The other tasks of the start stay ToJoin.
  The writer of a Stuck task gets only Review or Wait until a person fixes
  it and calls `resolved`.
- **A session dies**: `dropped(agent)` puts its Writing back to Ready
  without writer, its Reviewing to ToReview, its Fixing to ToFix.
- **A task tied to open tasks of both agents**: nobody may write it until
  one side joins (tests/boards.rs:35). Not clear in the code why two
  proving parts that prove each other join together when no single line has
  a start, beyond the doc at lib.rs:49–50.