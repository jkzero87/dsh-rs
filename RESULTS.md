# Results
| Piece | Oracle | TypeScript/Python | Rust | Decision |
|---|---|---|---|---|
| 1 dsh-logs | 792/792 rows identical | 9.42 s, 66 MiB (token_stats.py) | 0.39 s, 48 MiB | Rust (24x faster) |
| 2a dsh-protocol lossless (round-trip) | 159438/159438 lines byte-identical | n/a (dsh has no lossless round-trip to compare) | 7.60 s, 22 MiB (1 thr); 1.41 s, 117 MiB (12 thr) | Rust (no equivalent in dsh to compare) |
| 2b dsh-protocol read path | fast-check vs lossless: 158571 compared, 0 mismatches | 2.78 s, 222 MiB (node parse-only, 1 thr) | 1.03 s, 4.5 MiB (fast, 1 thr); 0.17 s, 15 MiB (12 thr, note) | Rust (single-thread beat Node on time and RAM: 1.03 s vs 2.78 s, 4.5 vs 222 MiB) |
| 3a dsh-guard (judge) | 65493/65493 cases identical (45276 real + 20000 adversarial + 217 edge; oracle = the real decideRequest in node); 35 ported unit tests pass | 1.16 s min of 3 (25.6 us/decision; 21.0 us net of a 0.21 s IO-only noop), 95.2 MiB (node) | 6.86 s min of 3 for 452760 decisions (15.1 us/decision), 79.8 MiB with the 37 MiB corpus resident, 8.4 MiB on a small corpus | Rust (1.4x faster per decision net of node IO; 6.4x on simple commands; lower peak RSS) |
| 3b dsh-guard (WASM in the plugin) | 0 mismatches carried from 3a (69493 cases) | cold first verdict 3.12 ms median; 50.9 us/decision e2e on 200 real requests; 19.0 us/decision on the 45276-case corpus; 73.4 MiB after load | cold first verdict 25.8 ms median (compile 2.05 ms, instantiate 0.32 ms); 70.8 us/decision e2e; 37.3 us/decision corpus; 91.3 MiB after load | KEEP JS (WASM worse on every performance metric: +39% per decision, +22.7 ms cold, +18 MiB; wasm stays opt-in) |
| 4 tool core (measurement study, no port yet) | 810 real sessions (60 d) + replay of logged calls | logged p50: read 11 ms, edit 11 ms, grep 166 ms, glob 216 ms; replay floors: read 0.02-0.11 ms, grep 4.52 ms, glob 45 ms | n/a (port not started) | Measurement only: plumbing adds 10.89-10.98 ms per read/edit and 161.48 ms (grep) / 171 ms (glob) over the floors; linux-scope containment is only 5-10 ms median of that |
| 4b runner (dsh-runner) | 19/19 differential cases identical to the JS runner (diff.mjs; fd2 O_NONBLOCK cleared as a Node-runtime artefact) | JS runner: rg --version median 127.53 ms / p90 129.59 ms (30 runs), +126.10 ms over a direct rg launch | dsh-runner: rg --version median 2.10 ms / p90 2.34 ms, +0.67 ms over direct rg; 382,568 B glibc, 471,608 B musl static | Rust (60.7x faster median startup, 188x less added overhead; passes the oracle; wiring into dsh pending) |

Piece 2 measured 2026-12-17 on scratch/sessions-snapshot (864 files, 159438
lines), 3 runs each, /usr/bin/time -v; wall times are medians of 3 (min within
0.2 s), RSS is peak resident set. dsh opens sessions one at a time, so the
single-thread number is the one that matters: the previous piece-2 row compared
Node parse-only against Rust parse+serialize+compare and picked the 12-thread
Rust number, which was not like-for-like. The fast read path (fast::parse_fast)
borrows only the fields dsh needs (type, seq, time + per-type fields); the 3
lone-surrogate lines the lossless path keeps Raw are read by fast, because
serde_json does not validate strings it skips and Node's JSON.parse reads them
too. Full min/median table per config: scratch/timing2-summary.txt.

Piece 3a measured 2026-12-17. Correctness: the oracle is the real plugin judge
(~/local-llm-lab/plugins/dsh-auto-approve/lib/index.js decideRequest) run in
node v24.24.0 over three corpora — 45276 cases extracted from 25 real session
logs (22638 tool calls, each as plain reason and escalation reason), 20000
adversarial mutations of sampled bash commands, and 217 hand-built edge cases
(scratch/corpus*.jsonl). Both judges saw the same 65493 cases; verdict
(outcome + rule) matched on all of them, with 0 JS throws. The 33 JS unit
tests from test/auto-approve.test.js are ported to crates/dsh-guard/src/tests.rs
plus 2 path-helper tests; all pass, clippy clean. Known documented divergences:
Value::Null is treated as unresolvable arguments (JS `undefined`), so
arguments literally "null" gives defer.arguments-unresolvable in Rust where the
JS judge throws a TypeError the listener logs as error.internal — both are
no-decision, and no real tool call carries null arguments. JS quirks ported
faithfully rather than fixed: absolute paths are not normalized (so
/home/x/../../etc passes isInsideHome) [since fixed — see the follow-up note
below], `~` expands only at position 0, and the bash tokenizer rejects
backticks, $(), parentheses, heredocs and unbalanced quotes. Performance: 3
runs each side on corpus1_expanded (37 MiB, 45276 cases); JS wall
1.21/1.18/1.16 s, max RSS 95.2/95.6/97.2 MiB; a no-op node readline pass costs
0.21 s (68.2 MiB), so net judging is 21.0 us/decision. Rust judged 452760
decisions (10 iterations) in 7.04/6.91/6.86 s = 15.1 us/decision including
per-decision case JSON parsing; peak RSS 79.8 MiB, most of which is the
resident corpus (8.4 MiB VmHWM on a small corpus). Raw outputs:
scratch/bench_js_run*.txt, scratch/bench_rust_run*.txt,
scratch/bench_*_time*.txt. Piece 3b (WASM inside the plugin) is not started.

3a follow-up, same day: the port found a `..` escape in the JS judge —
absolute targets were compared as raw strings, so /home/jkzero/../../etc
read as inside $HOME and a danger-full-access escalation was allowed once
(the first quirk above, measured as faithful, is really a bug). Fixed in
both judges: resolve_path normalizes absolute targets (JS path.resolve;
Rust posix_path::resolve — `.`/`..` resolve, trailing slash dropped), and
is_sensitive_path runs the basename matchers over the raw and the
normalized path. Verification: the 4 repro cases (2 bash + 2 write escapes,
plus a control) flip to defer.escalation-outside-home on both sides; JS
suite 34/34, Rust suite 36/36 (1 new ported test); difftest 0 mismatches
over 69493 cases (45276 real + 24000 adversarial — the corpus grew by 4000
with two dotdot-escape mutations — + 217 edge); 0 of the 45276 real-corpus
verdicts changed against the run above. Commits: local-llm-lab 4beec40
(JS judge), this commit (Rust mirror). Symlink measurement over the allowed
real-corpus cases (measurement only, no behavior change): of 38398
path-like tokens existing on disk, 891 realpath outside $HOME and 0 are
symlink escapes (resolved inside $HOME, realpath outside) — all 891 were
already outside at resolution time (system paths, and relative `..` in
plain non-escalated commands).

Piece 3b measured 2026-12-17 (node v24.24.0, AMD Ryzen 5 5600G with Radeon
Graphics). Correctness was already settled by 3a: 0 mismatches over 69493
cases, so only performance decides. Method: scratch/bench_3b.mjs, one fresh
node process per run, 3 runs per metric, /usr/bin/time -v for wall time and
peak RSS (scratch/bench_3b_run.sh, summary scratch/bench3b_summary.txt).
Engine selected by DSH_AUTO_APPROVE_ENGINE (js default, wasm opt-in) through
the real decideRequest dispatcher. Real workload per PLAN.md: (c) end-to-end
plus (a) cold start once per app start — decisions happen a few hundred times
a day, not in bulk. Noise = within ±5% of the median; the observed run-to-run
spread was ≤3.1% on every metric, so anything outside ±5% is a real
difference.

(a) Cold start, process start to FIRST verdict (in-process timing; the
    external wall clock is 0.06 s js vs 0.09-0.10 s wasm, whole process
    included): JS 3.10/3.12 ms min/median (module import 1.85 ms + first
    verdict 1.26 ms). WASM 25.74/25.83 ms (import 1.85 ms + first verdict
    23.9-25.2 ms). WASM load breakdown, fresh process, 3 runs
    (scratch/wasmload_probe.txt): artifact read 1.0 ms, WebAssembly.Module
    compile 1.93/2.05 ms (min/median; 5.25 ms max of 3), Instance
    instantiate 0.30/0.32 ms. The ~22.7 ms first-verdict delta is larger
    than read+compile+instantiate (~3.4 ms): the rest is the one-time cost
    of the first wasm-judge call path. WASM is WORSE, by 8.3x.

(b) Judge-only throughput, all 45276 cases of corpus1_expanded.jsonl through
    the plugin judge (warm decisions; the first, which carries the one-time
    wasm load, is excluded; per-case stub session like scratch/js_judge.mjs):
    JS 18.75/19.04 us/decision min/median (848.9-867.1 ms total), WASM
    37.32/37.34 us/decision (1689.7-1707.5 ms total), WASM call including
    JSON encode/decode and alloc/dealloc. WASM is WORSE, 1.96x. The native
    Rust speed of 3a (15.1 vs 21.0 us) does not survive the JS-to-WASM
    boundary: the glue costs more than the judge saves.

(c) End-to-end through decideRequest() on 200 real approval requests from a
    real session log: --home-jkzero-rust-lab--/session-19979264-
    71f6-4682-9c13-6b1e285b50e9 (last write 2026-12-14, 221 tool calls:
    1 write, 84 edit, 114 bash; 1197 events; cwd /home/jkzero/rust-lab).
    The log was read, never modified; scratch/extract_session_3b.mjs froze
    it into scratch/session_3b_fixture.json so each request's
    agent.session.readEvents() returns the full event list and header.cwd is
    set, like the in-memory Session of production. Warm decisions: JS
    50.78/50.93 us/decision, WASM 69.74/70.82 us/decision. WASM is WORSE,
    1.39x — this is the metric that matters for the real workload.

(d) RSS of the node process (MiB, min/median of 3; in-process rss and
    VmHWM, plus peak from /usr/bin/time -v): after loading the engine and
    one verdict, JS 73.4/73.4 vs WASM 90.8/91.3; after the full (b) corpus,
    JS 196.5/197.7 vs WASM 205.6/207.1. Peak RSS from time -v: cold JS
    73.9-74.1 vs WASM 93.7-94.3; (b) JS 197.3-197.9 vs WASM 207.2-207.6;
    (c) JS 92.3-92.6 vs WASM 107.3-107.7. WASM is WORSE on RAM everywhere
    (+17.5 MiB just to load the engine).

Verdict: KEEP JS. Correctness is a tie (0 mismatches, 3a), but on the real
workload WASM is worse on every performance metric: +39% wall time per
decision end-to-end (70.8 vs 50.9 us), +22.7 ms once per app start, and
+17.5 MiB resident from load alone — all far outside the ±5% noise band, so
none of them can be called equal. The rule in PLAN.md says the TypeScript
piece stays when the Rust one is measurably worse, and it is. The wasm
artifact and the DSH_AUTO_APPROVE_ENGINE=wasm opt-in stay as they are; the
default engine remains js. CPU was not measured separately: every run is
single-threaded, so wall time is the CPU-time proxy.

Test hygiene fixed for this piece: the fallback tests moved the shared
wasm/dsh_guard.wasm, which forced --test-concurrency=1 and could briefly
remove the live artifact. lib/wasm-judge.js now honours an optional
DSH_AUTO_APPROVE_WASM_PATH override (test-only) and the fallback scenarios
point it at a missing path and a corrupt copy in a temp dir
(local-llm-lab 1409bd2). Full suite, plain parallel node --test: 56/56 pass
with the default js engine and with DSH_AUTO_APPROVE_ENGINE=wasm.

Piece 4 (measurement study, 2026-12-17): before porting the tool core,
measure where tool time actually goes. Five steps; every number comes from
the scripts and data files under scratch/piece4/ named in each step.

Step A — real durations from session logs. New `dsh-logs tool-times` binary
(crates/dsh-logs/src/main.rs): reads session.v4.jsonl.zstd logs and writes
per-call ms plus approval wait (scratch/tool_times.csv, 19511 calls: bash
14809, read 2199, edit 1681, write 472, grep 242, apply_patch 77, glob 31).

Step B — replay: how much of the logged time is the tool's own work. The
logged grep/glob/read calls were re-run directly against the same fixtures
(scratch/piece4/tables.md, built from rg_replay.csv, read_replay.csv,
read_floor.csv; medians of 3 runs):

| tool | n | logged p50 | replay p50 | overhead p50 |
|------|---|-----------|-----------|--------------|
| grep | 232 | 166 ms | 4.52 ms | 161.48 ms |
| glob | 30 | 216 ms | 45 ms | 171 ms |
| read (node core) | 2109 | 11 ms | 0.11 ms | 10.89 ms |
| read (rust floor) | 2109 | 11 ms | 0.02 ms | 10.98 ms |

The 5 slowest glob calls (770-2590 ms logged) replay directly in 7-706 ms
(tables.md, second table): for `**` patterns that walk big trees the walk is
the cost (~700 ms direct, one of them walks node_modules), while a simple
pattern like `scratch/*` costs 7 ms direct but 2590 ms logged — there the
whole gap is plumbing.

Step C — which containment mode the app uses, and what it costs. Juan's app
spawns subprocesses in `linux-scope` mode: selectContainmentMode('ordinary')
(packages/subprocess/subprocess-local/src/index.ts:213) returns linux-scope
when the user-manager probe passes (probe = `systemd-run --user --scope ...
systemctl --user show ... ActiveState`, linux-scope.ts:126-155; selection in
linux-scope-selector.ts). The journal showed 2942 `dsh-subprocess-*.scope`
units started in the previous day and no weaker-containment warnings
(systemd 259.9). The exact launch path was benchmarked — same systemd-run
flags as dsh (linux-scope.ts:546-564), detached, samples validated
(scratch/piece4/scope_bench.csv, 30 interleaved rounds per cell, 0 retries):

| payload | variant | median | p90 |
|---------|---------|--------|-----|
| rg --version | direct node spawn | 1.59 ms | 1.69 ms |
| rg --version | via systemd-run scope | 6.60 ms | 6.82 ms |
| real grep (11 matches) | direct node spawn | 9.28 ms | 9.65 ms |
| real grep | via systemd-run scope | 19.55 ms | 27.24 ms |

Containment adds 5.0 ms median for a trivial payload (1.59 -> 6.60 ms); for a
real grep it adds 10.3 ms median in a bimodal distribution (min 9.13 ms,
max 28.71 ms). Isolated warm scope runs measured 8.77 ms median, the same
band as direct runs (9.28 ms), and the first launch after idle pays 15-20 ms
(scratch/piece4/scope_bench_notes.md). So containment is real but small:
single-digit-to-teens ms of the 166 ms grep tool time.

Step D — call-to-result gaps over 60 days of logs. 810 sessions (file mtime
>= 2026-10-18) scanned; tool/call matched to the first tool/result by
callId (toolCallId lives at data.message.toolCallId); approval waits
separated with approval/asked + approval/decided (scratch/piece4/tool_gaps.mjs
-> tool_gaps.csv):

| tool | n | p50 | p90 | notes |
|------|---|-----|-----|-------|
| read | 2210 | 11 ms | 24 ms | no approvals; 3 outliers >1 s (system load, small files) |
| edit, no approval | 1594 | 11 ms | 20 ms | max 109 ms |
| edit, approval wait | 101 | 3424 ms | 54852 ms | max 515887 ms: human decision time, not tool time |
| grep | 242 | 167 ms | 216 ms | matches step B's logged 166 ms |

Cross-check: the step A Rust binary (earlier snapshot of the same logs) gives
read 11/24, edit 11/34 overall (11/20 without approvals), grep 166/216 — the
two independent implementations agree within 1 ms.

Step E — spawn-chain breakdown: where the per-spawn time goes. Every
subprocess in linux-scope mode — grep, glob and bash alike (the bash tool
spawns through the same subprocess service, bash-local/src/index.ts:264) —
goes through the same chain: systemd-run scope → runner.js on
Electron-as-Node → execve of the target (linux-scope.ts:546-565,693-701;
runner-launch.ts:29-41). The runner does not stay alive as the target's
parent: it execve's the target (spawn-runner.ts:133-144; probe: spawned pid
94785, target printed `target-pid=94785`, scratch/piece4/exec_probe.mjs),
and systemd-run --scope exec's its invocation the same way (child pid 94827
= target pid 94827, chain_probe.mjs), so the host's direct child is the
target itself. The 50 ms systemctl poll loop (waitForExit,
linux-scope.ts:56,519-537: first check immediate, 50 ms between checks,
interval doubling once established) is not on any tool-result path: the grep
tool awaits only `handle.done` (tool-fs-search/src/search-core.ts:327), and
`done` resolves from the direct child's exit plus pipe drain
(subprocess-local/src/spawn.ts:397-424); scope polling only releases the
live-set entry in the background (index.ts:236-238) and is awaited at dispose
(index.ts:135-149) or by the workspace-files API
(packages/api/workspace-files/src/search.ts:96 via readRipgrepLines).

The chain was benchmarked cell by cell — 9 cells, 3 warmup + 30 measured
rounds, cell order rotated each round, every sample validated (exit 0 +
stdout marker), 0 retries (scratch/piece4/step_d_bench.mjs →
step_d_spawn.csv; payload = the app's rg `--version`, from
resources/app.asar.unpacked/):

| cell | median | p90 |
|------|--------|-----|
| rg --version, direct spawn | 1.77 ms | 1.98 ms |
| electron floor: app execPath `-e 0` (ELECTRON_RUN_AS_NODE=1) | 38.19 ms | 38.62 ms |
| node floor: system node v24.24.0 `-e 0` | 20.66 ms | 22.15 ms |
| systemctl --user show, one property | 7.75 ms | 7.94 ms |
| systemctl --user show, dsh's three rangeActive properties | 7.32 ms | 7.62 ms |
| runner + /bin/true (no systemd) | 109.78 ms | 111.00 ms |
| runner + rg --version (no systemd) | 109.70 ms | 111.27 ms |
| systemd-run scope + rg --version (no runner) | 18.08 ms | 23.90 ms |
| full chain: systemd-run + runner + rg --version | 115.78 ms | 117.44 ms |

Decomposition of the 115.78 ms full chain:

| component | ms | how measured |
|-----------|----|--------------|
| Electron-as-Node runtime startup | 38.19 | floor cell |
| runner module-graph load + launch-request + execve | 71.59 | runner-true − floor (109.78 − 38.19) |
| systemd-run scope launch | 6.08 | full-chain − runner-rg (115.78 − 109.70) |
| rg --version itself | 1.77 | direct cell |
| sum | 117.63 | vs 115.78 measured, within noise |

The target payload barely matters (runner-rg 109.70 ≈ runner-true 109.78):
the cost is the runner process, not what it execs. The scope-rg cell (18.08
ms) reads higher than step C's isolated 6.60 ms because the rotated order
launches scopes right after heavy cells (step C's notes recorded this state
dependence); the in-chain delta, 6.08 ms, is the consistent containment
figure and matches step C's 5.0 ms.

Arithmetic against the logged overheads: spawn overhead = full-chain −
rg-direct = 115.78 − 1.77 = 114.01 ms, so of step B's 161.48 ms grep
overhead, ~114 ms is the launch chain and ~47 ms (161.48 − 114.01) is
host-side per-call work outside the spawn (tool dispatch, result collection,
logging — not measured here). Of the 114 ms, ~110 ms is the Electron runner
process (38 ms runtime floor + ~72 ms module load); containment is ~6 ms;
one systemctl show is 7.3-7.8 ms and polling is off the result path, so it
adds 0 ms to tool latency. bash (logged p50 198 ms, n=14372 without
approvals, scratch/tool_times.csv) spawns through the same chain, so ~114 ms
of its median is the same spawn overhead; the rest is command execution plus
host-side work.

Verdict on the hypothesis: the per-spawn Node/Electron runner process is
confirmed as the dominant cost (~110 of ~114 ms). Candidate piece 4b:
replace the JS runner with a native launcher — the rg-direct cell shows a
static binary starts in ~1.8 ms, so a native launcher would be an estimated
~2 ms on top of the ~6 ms scope, cutting the per-spawn chain from ~116 ms to
~10 ms before heavy payloads (estimate from the cells above, not a
measurement). The launcher would still need the launch-request protocol
(runner-protocol.ts:105-150: cwd/env JSON consumed once, 0600, unlink).

Conclusion. The tool algorithms are not the bottleneck: floors are 0.02 ms
(read), 4.52 ms (grep), 45 ms (glob). dsh plumbing adds 161.48 ms per grep
call and 171 ms per glob call over the replay floors, and 10.89-10.98 ms per
read; of the grep overhead, step C measured containment (linux-scope) at
5-10 ms median and step E attributed ~114 ms to the per-spawn launch chain
(~110 ms of it the Electron runner process itself), leaving ~47 ms to
host-side plumbing (result handling, logging). Approval waits on
escalated edits (median 3424 ms) dominate wall time when they fire, but that
is human time. A Rust tool core has the step-B logged-minus-floor gaps as
headroom to win.

Piece 4b (Rust runner, measured 2026-12-17, node v24.24.0): step E put ~110 ms
of the ~114 ms per-spawn chain in the JS runner process itself. Piece 4b
replaces that process with a native launcher. crates/dsh-runner implements the
launch-request contract (docs/runner-contract.md, mirroring runner-protocol.ts:
read the cwd/env JSON once from the DSH_SUBPROCESS_RUNNER path, 0600, unlink;
exec the target after `--`; clear O_NONBLOCK only on the pipeFds; the same
startup-error codes and exit conventions as the JS runner).

Correctness — differential matrix vs the JS oracle. scratch/runner4b/diff.mjs
runs 19 cases through both runners — absolute, relative and bare-name exec;
EACCES dir then good; EACCES only; missing program; program is a directory;
no-shebang ENOEXEC fallback; missing cwd; missing request; extra key; bad JSON;
missing delimiter; pipeFds nonblock cleared and kept; control fd7; env
replacement; default PATH with no PATH env; bad locator — and compares exit
code, signal, requestConsumed, stdout, stderr and the raw startup error.
compare.mjs normalises volatile tokens (socket inode, /proc PID, `ls -l`
timestamp, mkdtemp suffix) plus one runtime artefact: libuv sets O_NONBLOCK on
the Node runner's stderr, so the probe shows flags 04002 on fd2 for the JS
oracle and 02 for the Rust binary. That bit belongs to the Node runtime, not to
runner behaviour, so it is cleared on fd2 in both outputs; fd1 is never
normalised, so the clear-only-on-pipeFds rule is verified bit-for-bit. Result:
19/19 cases match (scratch/runner4b/comparison.md, oracle.json vs rust.json).

Performance — runner startup on the app's ripgrep. timing.mjs execs rg
--version (ripgrep 15.0.0) through each runner, 30 runs, wall-clock from spawn
to close (timing-results.json):

| cell | median | p90 |
|------|--------|-----|
| JS runner + rg --version | 127.53 ms | 129.59 ms |
| Rust runner + rg --version | 2.10 ms | 2.34 ms |
| rg --version direct (baseline, no runner) | 1.43 ms | 1.53 ms |

Over a direct rg launch the Rust runner adds 0.67 ms and the JS runner adds
126.10 ms: a 60.7x median gap, 188x on added overhead. That is the ~110 ms
step E attributed to the runner process, now measured away — the per-spawn
launch chain drops from ~116 ms to ~2 ms before heavy payloads, matching step
E's estimate. diff.mjs's per-case medians (10 runs) put the JS runner at
40.6-54.5 ms and the Rust runner at 1.4-2.1 ms on the 11 cases that end before
exec and 9.0-9.5 ms on the 8 cases whose target is the shell probe; per-case
speedups are 23-31x and 5.5-6.0x respectively (comparison.md). diff.mjs reads
the JS startup lower than the standalone loop and step E; the cause of the gap
was not pinned down, but the Rust runner is ~2 ms under every measurement, so
the verdict does not depend on which JS figure applies.

Binary size (release: LTO fat, codegen-units 1, stripped): glibc
(x86_64-unknown-linux-gnu) 382,568 bytes, dynamically linked; musl
(x86_64-unknown-linux-musl) 471,608 bytes, statically linked. Both exec targets
correctly (spot check: /bin/true exits 0, a missing program exits 127, matching
the oracle's missing-program case).

Verdict: the Rust runner replaces the JS runner. It matches the oracle on all
19 differential cases and starts ~60x faster (2.10 ms vs 127.53 ms; 0.67 ms vs
126.10 ms of added overhead over rg). Remaining work is integration: point
dsh's subprocess service at dsh-runner instead of runner.js behind the same
interface, with the JS runner as fallback.
