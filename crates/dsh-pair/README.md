# dsh-pair

Two agents, A and B, work one goal at the same time, each in its own clone
of the repo. `plan` splits the goal into tasks; `run` has the two agents
write their tasks in separate clones, review each other's work, fix what a
review faults, and join the work into the main repo — the checks run first,
in a third clone, and the main repo takes the work only when they pass;
`report` reads the minutes of a finished or running run.

The program has three subcommands:

```
usage: dsh-pair plan --repo DIR --agent-bin FILE --url URL --out FILE "GOAL"
       dsh-pair run --repo DIR --home DIR --agent-bin FILE --url-a URL --url-b URL [--check "COMMAND"]... [--limit-min N] PLAN
       dsh-pair report --home DIR
```

`-h` or `--help` prints it. Ok exits 0; an Err prints `dsh-pair: <why>` on
stderr and exits 1. `--agent-bin FILE` is the agent program: every step runs
it as `FILE exec --cwd <dir> --effort high --base-url <url> --max-steps 1000
<task>`, under `setpriv --pdeathsig KILL`, so the agent dies with dsh-pair.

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

Example, the usage line of the code:

```sh
dsh-pair plan --repo DIR --agent-bin FILE --url URL --out FILE "GOAL"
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
stopped or a task is not joined.

Example, the usage line of the code:

```sh
dsh-pair run --repo DIR --home DIR --agent-bin FILE --url-a URL --url-b URL [--check "COMMAND"]... [--limit-min N] PLAN
```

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
- The loop has never run with a real model: it was tested on the repo's real
  history (three replay runs, the final code identical every time) and with
  a fake agent, and it is paused.