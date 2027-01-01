# dsh-pair

Two agents, A and B, work one goal at the same time, each in its own clone
of the repo. `plan` splits the goal into tasks; `run` has the two agents
write their tasks in separate clones, review each other's work, fix what a
review faults, and join the work into the main repo — the checks run first,
in a third clone, and the main repo takes the work only when they pass;
`report` reads the minutes of a finished or running run.

The program has four subcommands:

```
usage: dsh-pair plan --repo DIR --agent-bin FILE --url URL --out FILE "GOAL"
       dsh-pair run --repo DIR --home DIR --agent-bin FILE --url-a URL --url-b URL [--check "COMMAND"]... [--limit-min N] PLAN
       dsh-pair go [--repo DIR] [--home DIR] [--agent-bin FILE] [--url-a URL] [--url-b URL] "GOAL"
       dsh-pair report --home DIR
```

`-h` or `--help` prints it. Ok exits 0; an Err prints `dsh-pair: <why>` on
stderr and exits 1. `--agent-bin FILE` is the agent program: every step runs
it as `FILE exec --cwd <dir> --effort high --base-url <url> --max-steps 1000
<task>`, under `setpriv --pdeathsig KILL`, so the agent dies with dsh-pair.

The prompt of a piece is the task's request plus RULES OF THE HOUSE, the
rules that bound every piece of work; `worker::write_prompt`
(crates/dsh-pair/src/worker.rs) builds it, and the fix prompt adds the
review report to it.

## plan

An agent reads the repo and answers with the plan in JSON; the program
checks it and sends the faults back to the agent, at most 3 times. The plan
that passes is written to `--out` and its measure prints: the total minutes,
the longest chain, the best speedup and the hub files. The agent works in
the real repo: `git status` is compared before and after every call, and a
change is an Err that names the files, never undone.

| Option | What it is |
| --- | --- |
| `--repo DIR` | the repo the agent reads |
| `--agent-bin FILE` | the agent program |
| `--url URL` | the model server URL |
| `--out FILE` | where the plan JSON is written |
| `GOAL` | the one positional: the goal, in words |

Example — a short form of the goal it was used with; it reads the real repo,
splits the goal into tasks and writes the plan JSON to `--out`:

```sh
cd ~/dsh-rs && target/release/dsh-pair plan \
  --repo ~/dsh-rs \
  --agent-bin ~/dsh-rs/target/release/dsh-rs \
  --url http://127.0.0.1:8094/v1 \
  --out scratch/pair/plan-report.json \
  'A new subcommand, dsh-pair report --home DIR, and a user guide in crates/dsh-pair/README.md'
```

## run

Before anything starts, the main repo is checked: on branch `main`, with no
changes in tracked files, naming them; then nothing has been spent. The plan
file is read and checked. The clones under `--home` are made when missing
and reused; `a` and `b` are brought back to `origin/main` before the pair
starts, so a home cut halfway starts clean. The commit identity is the
user's: `dsh-pair` is set in the copies only when git config gives nothing
there.

| Option | What it is |
| --- | --- |
| `--repo DIR` | the main repo, on branch `main` |
| `--home DIR` | the folder with the three copies and the events |
| `--agent-bin FILE` | the agent program |
| `--url-a URL` | the model server URL of A |
| `--url-b URL` | the model server URL of B |
| `--check "COMMAND"` | repeatable; a join check, run in order, each inside the sandbox |
| `--limit-min N` | minutes, default 60; bounds every agent step and every check |
| `PLAN` | the one positional: the plan JSON file from `plan` |

A check runs inside the dsh-exec sandbox: the join copy is the working
directory and the only writable root, with the scrubbed environment. When
the run ends, the minutes, the tasks joined, the joins, the reviews, the
fixes and the stopping reason print; the program exits 1 when the run
stopped or a task is not joined. The no-commit reason names the agent's
last answer on one line, cut at 300 characters.

Example — the run of the report example below; it has A and B write, review
and join the plan's tasks in their own clones, checking before each join:

```sh
cd ~/dsh-rs && target/release/dsh-pair run \
  --repo ~/dsh-rs \
  --home ~/dsh-pair-home \
  --agent-bin ~/dsh-rs/target/release/dsh-rs \
  --url-a http://127.0.0.1:8094/v1 \
  --url-b http://127.0.0.1:8094/v1 \
  --check "cargo test --offline -p dsh-pair" \
  --limit-min 30 \
  scratch/pair/plan-report.json
```

### How a review is judged

The reviewer reads the request and the diff of the task at
`home/review-N.diff`, and thinks of what a person or a caller does with
the change over time — above all doing it twice, failing and trying
again, stopping in the middle, starting with files left from before, and
two things at once. It picks the 3 sequences most likely to break it,
writes a short test for each one in its folder, with the real functions
of the change and temporary folders, and runs only those tests; the
files are thrown away after the review. A sequence that breaks is a
fault, and a thing the request asks for that is not in the change is a
fault too: the line then says MISSING, and MISSING stays a fault. Its
answer has a fixed form: a `TRIED:` list, one line per sequence,
`- <what is done> => <what happened>`, ending with one line:
`FAULTS: none`, or `FAULTS: <number>`.

The program judges the content, not the form. The verdict is the last
line that starts with `FAULTS:`, wherever it is; the lines after it are
part of the report. `FAULTS: <number>` of 1 or more is a review with
faults and needs no TRIED list: the whole answer is kept as the report
for the fix, and a fault is never thrown away for its form.
`FAULTS: none` stays strict: it needs a TRIED list with at least one
item — an item may use `=>`, `->`, an em dash or `: ` before what
happened — and any item ending in MISSING is a fault, so the review has
faults. No FAULTS line, a 0, or words after the number is not a verdict:
the answer is sent back to the reviewer once more — the review is not
started again: the answer and what is wrong with it go back, and the
agent is asked only to rewrite that answer in the right TRIED form,
without opening files or running commands; a second answer that is not a
verdict fails the review — the task is dropped and counted, and the
second failure of the same task stops the run.

## go

It plans and runs one goal without stopping, over the wire: stdout carries
only the wire, one compact JSON object per line — `plan`, `step`, `frame`
and `final` — and everything else goes to stderr.

```
usage: dsh-pair go [--repo DIR] [--home DIR] [--agent-bin FILE] [--url-a URL] [--url-b URL] "GOAL"
```

| Option | What it is |
| --- | --- |
| `--repo DIR` | the repo; the current folder when missing |
| `--home DIR` | the home; `$HOME/dsh-pair-home` when it holds a clone `a` whose git origin is this repo, else `$HOME/dsh-pair-homes/<repo-dir-name>-<16 hex of the FNV-1a 64 hash of the canonical repo path>` |
| `--agent-bin FILE` | the agent program; `dsh-rs` next to the running program when missing |
| `--url-a URL` | the model server URL of A, default http://127.0.0.1:8094/v1 |
| `--url-b URL` | the model server URL of B, default http://127.0.0.1:8095/v1 |
| `GOAL` | the one positional: the goal, in words; required |

There is no `--check` and no `--limit-min`: the checks and the limit come
from the repo's `.dsh-pair.json`, and the limit default is 60. Each check
of `.dsh-pair.json` is a string, `"COMMAND"`, which always runs, or an
object `{"run": "COMMAND", "paths": ["PATH", ...]}`: a join runs it only
when a file the join changes is that path itself or inside one —
`"app/"` matches `"app/src/main.rs"`, not `"apple.txt"`. An object with no
paths runs like a string: always. When a file the join changes is in the
paths of no check, every check runs, for safety — a `.md` file excepted, so
a change of notes alone runs no test. A check given with
`run --check` always runs, whatever the file says.

The same file carries an `after` list, read with the same code: the same two
forms, a string or `{"run": "COMMAND", "paths": ["PATH", ...]}` — the
commands that build the programs the run changed. When a `go` run joins
every task and nothing stopped it, go runs the `after` commands in the
original repo, in order, before the final line: the changed files are those
between main at the start of the run and main now, and the commands are
chosen with the same paths rule as the checks. A stopped run and an answer
without a plan run none. Each command runs with `sh -c`, in a process group
of its own so SIGTERM stops it as the other children, with the time limit of
the checks; its output goes to `home/build.log`, never to the wire. The
final text carries one line per command, after the `checks:` line:
`built: <command> (<seconds> s)`, or `build failed: <command>: <last line of
its output>`. A failed build does not change the result of the run — the
work is already joined — and the minutes include the build.

The pre-checks come first, and nothing is spent before them: both engines
must answer, and the main repo must be on branch `main` with no changes in
tracked files. Then the home lock, `go.lock`: a second go in the same home
refuses with an error and no wire. Then plan: the planner runs over the
serve client on agent B's URL, at most 3 faults are sent back, and the repo
is guarded. Then the run, exactly as `run` does it: write, review, fix —
only from a report — and join. When both agents are free, B takes a task
first.

An agent goes on in the session of its module: the first piece of a module
opens a new session and the next pieces and the fixes of that agent in that
module resume it, with a block before the prompt listing the files that
changed since its last piece, or "nothing changed"; a review always opens a
session of its own. When the resume fails, the piece runs again in a new
session with the normal prompt and one line on stderr says so, and the run
goes on.

A goal already divided plans itself — no planner call and no coverage
check: the form is an introduction, then an optional `CONTRACT` block —
the word `CONTRACT` alone at the start of a line, before `TASK 1`, with
what the modules share: names, signatures, data and an example; its text
goes before the text of every task — then two or more blocks, each a line
`TASK <n>: <title>`, the next line `FILES: <path>, <path>`, then two
optional lines in any order, `NEEDS: 1, 2`, the numbers of the earlier
tasks the task cannot start without, and `REVIEW: yes`, then the text of
the task, then an optional line `RULES` alone with the text for every
task; the numbers go 1, 2, 3 in order, and a TASK, FILES, RULES,
CONTRACT, NEEDS or REVIEW line counts only at the start of a line, never
indented. The NEEDS numbers count from the form's 1 and the plan counts
from 0; a number that is not an earlier task is a broken form. A task is
reviewed only when its block says `REVIEW: yes`, and without it the task
goes from its write to its join. Tasks may share files: they are pieces
of one module, and the board keeps them in order. The plan's goal is the
introduction, or the titles joined with "; " when there is none. No TASK
line at all, a single TASK block or a file whose folder does not exist in
the repo leave the goal to the planner; a broken form — numbers out of
order, a TASK line not followed by a FILES line, an empty title, an empty
files list or a NEEDS number that is not an earlier task — prints one
`dsh-pair: <why>` line on stderr and the planner plans it too.

```
Ship the lamp.

CONTRACT
pub fn parse(s: &str) -> Vec<Word>
pub struct Word { pub text: String, pub pos: usize }
pub fn report(ws: &[Word]) -> String

TASK 1: parse the words
FILES: src/parse.rs
Write parse per the contract.

TASK 2: parse the errors
FILES: src/parse.rs, src/errors.rs
NEEDS: 1

TASK 3: the report
FILES: src/report.rs
Write report per the contract.

TASK 4: join the two modules
FILES: src/main.rs
NEEDS: 2, 3
```

A plan of two or more tasks that passes all the present checks goes through
one coverage check before the run: on agent A's URL, the request is split
into its parts and every part must have a task whose request says to do it,
at most twice per run, a missing part going back to the planner as one fault
each. The check never stops the run: no answer, an error or the 3-minute
limit prints one warning on stderr and the plan goes on. When the second
coverage check still finds missing parts, the final text carries the line
`not covered by the plan: <part>; <part>` on a line of its own.

The final text also carries a `work:` line with each agent's working and
waiting minutes, measured from the first step's start to the last join's end.
After it, one line per piece, the longest first: `- 15m 27s A: <title>`, or
`- not started: <title>` for a task that never started.

The `checks:` line of the final text gives each check the state of its last
run in a join: `passed` or `failed`, and `not needed` for a check that
never ran — one whose paths no change needed. A check that passed at the
end after failing before says `passed (failed N times before)`, with its
count; the checks keep the order the run got them.

In a two-agent run the original repo is protected. Every prompt of a copy
step of go and run — write, review, fix and the review rewrite — goes
through `worker::prompt_in_copy` (crates/dsh-pair/src/worker.rs): the repo
path in its three forms — the absolute path, `~/...` and `$HOME/...` —
becomes the agent's copy path, whole path parts only, and one line names
the copy: "Your folder is <copy>. It is a full copy of the repo: read,
change and commit only there." The serve children of those steps carry
`dsh-rs serve --protect DIR` with DIR the original repo (gocmd.rs
ServeWorker sets `protected: Some(repo)`); in dsh-agent local_tools.rs an
escalated call that points into the folder — its file path or workdir
inside it, or its bash command naming it in any of the three forms — is
refused before dsh_guard::judge, with the answer "<DIR> is the original
repo and is protected. Work in your folder: <cwd>.", logged as an
ApprovalRecord with the rule `deny.protected-folder`. The write, review
and fix steps of both agents, and the review rewrite, carry it; the
planner does not: it works in the original repo, its prompt is unchanged,
`protected: None` (gocmd.rs plan_phase).

The planner prompt carries the question / no-work rule: when the request is
a question or needs no change in files, the planner answers
`{"answer": TEXT}` and go ends with that text as the final line, ok, exit
0, and no run. Two replies with no JSON in a row end the run the same way,
with the second reply's text.

SIGTERM raises the stop flag and the monitor kills the children's process
groups; the reason is `stopped by SIGTERM`. A step is refused at once while
stopped, the final line goes ok:false and the program exits 1. Every Err
prints `dsh-pair: <why>` on stderr and exits 1, and the final line carries
the reason too.

Task ids count from 0, a task's place in the list; a plan numbered from 1
is converted by dropping 1 from every need and prove.

## report

It reads `home/events.jsonl` of a finished or running run and prints where
the minutes went: one line per task id in ascending order — the title, the
agent of its write event or `-`, and the minutes of write, review, fix and
join, each with a `*` when the step is still running — then the working and
waiting minutes of A and of B, the total minutes, and the speed: the serial
minutes of one agent doing the same steps one after another, over the total.
The file may be read while the run writes it: the final line is skipped when
it cannot be parsed; a broken middle line is an Err naming the line number.

| Option | What it is |
| --- | --- |
| `--home DIR` | the folder that holds `events.jsonl`; the last `--home` wins |

A real run of the report, mid-run (the `*` marks the steps still running):

```sh
dsh-pair report --home /home/jkzero/dsh-pair-home
```

```
report subcommand A 3.7 0.0* 0.0 0.0
dsh-pair user guide A 0.0* 0.0 0.0 0.0
A working 3.7 waiting 0.0
B working 0.0 waiting 3.7
total 3.7
speed 1.00x
```

## What lives under home

- `home/a` and `home/b`: the two agent clones; each works in its own copy,
  so it can commit inside its sandbox.
- `home/join`: the third clone; it cherry-picks the work, runs every check
  there, and only then the main repo fast-forwards.
- `home/events.jsonl`: one JSON line per event of the run — the minute, the
  agent, the step, whether it starts or ends, the task id and title. It
  starts empty in each run.
- `home/review-N.diff`: the diff of task N, shown to the reviewing agent.
- `home/join.log`: the output of the join checks, appended.
- `home/build.log`: the output of the `after` commands of a finished `go`
  run, appended.

## When a run stops

Read the `dsh-pair` error: it goes to stderr with exit 1, and the terminal
line of every event is there too. Keep the main repo on branch `main` with
no changes in tracked files. Then rerun the same plan: the copies are reset
to `origin/main` and `events.jsonl` starts empty, so the second run gives
main only the work of the plan.

## Known limits

- Linux only: the agents run through `setpriv` (util-linux), and the checks
  run under dsh-exec, whose scope, `bwrap` and user manager are Linux
  facilities.
- Nothing is pushed: the main repo changes only in the last step of a join,
  by fast-forward, and the agents are told not to push.
- The checks run inside the join copy under dsh-exec, not in the main repo.
- Two agents only: A and B.
- It ran with a real model (2026-12-28, Swift-Qwen4-35B-A3B, one RTX 5060
  Ti, one engine shared by both agents): the plan took 1.4 minutes and
  needed no correction; the run wrote, reviewed and joined 2 tasks in about
  10.5 minutes, 2 joins, no fixes, nobody stepped in.
- Since 2026-12-28 the engine parks the other conversation in RAM. In the
  first real run both agents, working at once, read again 15,030 tokens a
  step on average (47 steps); in the second, 2,115 (126 steps). A step took
  about the same, 5 to 7 seconds, because the agents still take turns on
  one card. The second run: 2 tasks that share no file, both written at the
  same time, 16.1 minutes, 2 joins, no fixes.