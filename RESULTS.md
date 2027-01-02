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
| 3c dsh-guard judge_fast (Rust-shaped) | 0 mismatches over 79,493 cases vs JS and vs literal | 22,755 ns/decision (node, median of 3 interleaved rounds, loadavg ~8) | 7,958 ns/decision (median, 3 rounds), 19.8 allocs/decision, 1 thread | Rust core 2.9x faster than JS under the same load; zero-copy hot path wired (part 5); not wired into the plugin yet (boundary cost decides, see 3b) |
| 3d dsh-guard judge_fast in the plugin (wasm-fast engine) | 0 verdict (outcome + rule) mismatches and 0 target diffs over 79,493 cases through decideRequest (js vs wasm-fast); plugin suite 59/59 under js, wasm-fast and wasm | cold first verdict 4.777 ms median; 60.679 us/decision e2e on 200 real requests; 20.811 us/decision on the 45276-case corpus; 73.7 MiB after load | cold 12.578 ms median (compile 1.388, instantiate 0.587); 114.882 us/decision e2e; 19.286 us/decision corpus; 78.3 MiB after load | KEEP JS (correctness 0/79,493 but worse than JS on the measured protocol: e2e +89%, cold +163%; beats the 3b engine on every metric; opt-in via DSH_AUTO_APPROVE_ENGINE=wasm-fast; 3e: warm-up measured — 5-cycle e2e-warm (min/median of 4) + --no-liftoff eager opt-in: steady state (cycle 5) 21.624 vs 37.332 us/decision but cold 51.714 vs 4.151 ms — KEEP JS confirmed) |
| 4b real-use A/B (installed app) | same app, same call types, only the runner changes | bash p50 251 ms, grep p50 243 ms (JS runner) | bash p50 77 ms, grep p50 52 ms (dsh-runner) | Rust, in use (DSH_NATIVE_RUNNER); PR jkzero87/dsh-desktop-linux#31 |
| E1 engine-prompt | 131/131 cases identical (102 segment outputs + 29 error texts, byte-identical incl. Python repr inside errors); live oracle re-diff: 0 mismatches, 0 drifts | Basalt's own code (the oracle): 0.16 s per 131-case run (median of 3), ~0.14 s of it interpreter + module import; ~0.15 ms marginal per case | 0.174 ms median per full 131-case render (1.3 us/case), min 0.156 ms | Rust (~100x faster per case than Basalt's Python encoder and no import cost for one-shot renders; text-only segments, deviations documented) |
| E2 tokenizer | ids identical to the oracle everywhere: 130 real prompts 2,628,560/2,628,560; 20,000-line fuzz 1,895,054/1,895,054; token_bytes 248,320/248,320; GPU counts reproduced: req-E 58,494, req-S5 48,108 | the oracle (Basalt's tokenizer.py): cold 41.498 ms, warm 25.253 ms median (50 runs, req-E), peak 248,876 kB | cold 5.362 ms, warm 2.735 ms median (50 runs, req-E); vocabulary load 483.2 ms; peak 67,188 kB | Rust (7.7x faster cold, 9.2x faster warm, 3.7x less peak memory; two deviations documented: memo capped at 64 B/piece, token_bytes lenient off-alphabet) |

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

The raw per-call data of these measurements (scratch/tool_times.csv and scratch/piece4/*.csv, *.tsv, *.jsonl) comes from private sessions and is not in the repo; the scripts that produce it are.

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

## 3c part 1 — Rust-shaped fast judge + benchmark

**Goal:** Build `judge_fast` — a Rust-shaped replacement for `crate::judge` that avoids `serde_json::Value` tree parsing and allocates minimally on the hot path. Same decisions as the literal judge, verified by difftest on all four corpora.

### Design

**Modules:**
- `fast/mod.rs`: `RuleId` enum (27 variants, `#[repr(u16)]`) with `as_str()` returning the exact JS rule strings; `FastVerdict` struct with `decision()` and `rule_str()`.
- `fast/args.rs`: Borrowed arguments scan. Parses raw JSON once, borrows the three string fields the judge reads (`command`, `file_path`, `input`). Mirrors `JSON.parse` semantics: malformed JSON or non-object top level → all fields `None` (same verdict as JS). String values unescaped only when they contain escapes; invalid escapes, lone surrogates, and raw control chars fail the whole parse.
- `fast/bash.rs`: Dangerous-bash rule engine. Uses one `RegexSet` of eight pure-regex patterns (git-push, git-reset, dd, mkfs, pipe-to-shell, sudo) plus substring pre-filters to skip the RegexSet when the command cannot match. Token-based rules (rm-recursive-force, chmod-chown-R-outside-home) gated with `contains()` checks. Preserves JS decision order (rules.js:85-128).
- `fast/paths.rs`: Cow-based path helpers. `normalize_cow` returns `Cow::Borrowed` when the path is already normal (no `.`/`..` segments, no trailing slash, no double slashes); otherwise allocates via `posix_path::normalize`. `resolve_path_cow`, `join_cow`, `is_inside_home`, `is_outside_home`, `basename_cow`.
- `fast/judge.rs`: `judge_fast` entry point. Mirrors `decideRequest` (index.js:70-125) exactly: (1) run_as_root → defer.always-user-tool; (2) bash: parse command, check dangerous rules; (3) escalation check (all tools): parse mode with plain-capture regex + manual lookahead; (4) path tools: check sensitive paths; (5) escalation-inside-home checks; (6) allowed-once tools: defer.arguments-unresolvable if paths unresolvable; (7) allow.{tool}; (8) defer.unknown-tool.

**Key optimizations:**
1. **Borrowed args scan:** Single pass over raw JSON bytes, no `serde_json::Value` tree. Fields borrowed when possible (no escapes), unescaped only when needed.
2. **RegexSet + pre-filters:** One `RegexSet` pass for eight patterns; substring pre-filters (`contains("git")`, `contains("rm")`, etc.) skip work when the command cannot match.
3. **Cow paths:** `normalize_cow` avoids allocation for already-normal paths (the common case).
4. **Manual escalation lookahead:** Plain-capture regex `^escalate sandbox to ([a-z\-]+)` + manual check that the next char is JS whitespace, `:`, or end-of-string. The capture class `[a-z\-]` is disjoint from the lookahead class `[\s:]`, so greedy capture + manual check is exact (no fancy-regex needed).
5. **RuleId discriminant:** `#[repr(u16)]` enum with `as_str()` returning static strings; no `String` allocation on the hot path.

**Fancy-regex removal:** The literal judge (`crate::rules`) previously used fancy-regex for `RE_ESCALATION_REASON` (the one pattern with a lookahead). Switched to plain-capture + manual lookahead (same approach as `fast/judge.rs`), removing the fancy-regex dependency entirely. All tests pass, difftest still 0 mismatches.

**Regex crate features:** `default-features = false, features = ["std", "perf", "unicode"]`. The `unicode` feature is required for `\u{...}` escapes in the JS_WS character class (rules.js:136).

### Difftest results

All four corpora: **0 mismatches** (decision + rule).

| Corpus          | Cases  | Mismatches |
|-----------------|--------|------------|
| corpus1_expanded| 45,276 | 0          |
| corpus2_adversarial | 24,000 | 0      |
| corpus3_edge    | 217    | 0          |
| corpus4_tiny    | 10,000 | 0          |

### Benchmark (corpus1_expanded, 45,276 cases, single thread, 3 runs)

| Judge          | Min (ns/dec) | Median (ns/dec) | Speedup vs literal |
|----------------|--------------|-----------------|-------------------|
| Literal (serde_json) | 13,299      | 13,318          | 1.00x             |
| Fast (borrowed)      | 7,064       | 7,114           | 1.88x (min), 1.87x (median) |

**Peak RSS (VmHWM):** Literal 81,732 kB, Fast 81,208 kB (524 kB smaller).

### Wasm artifact

**Before 3c:** 1,459,898 bytes (with fancy-regex).  
**After 3c:** 1,166,193 bytes (fancy-regex removed).  
**Reduction:** 293,705 bytes (20.1% smaller).

### JS behaviors that forced design choices

1. **JSON.parse semantics:** A malformed JSON string or non-object top level (e.g., `123`, `[1,2]`) yields `undefined` args in JS; the fast judge's borrowed scanner treats both as "all fields `None`" — the same verdict the JS judge reaches (`defer.arguments-unresolvable` for tools that read these fields).

2. **Duplicate keys:** `JSON.parse` keeps the last value for duplicate keys; the scanner does the same.

3. **Lone surrogates:** `JSON.parse('"\ud800"')` succeeds in JS (produces a lone surrogate), but `serde_json` rejects it. The fast judge's scanner rejects lone surrogates (matching `serde_json` — the literal judge's behavior, verified against the JS oracle by difftest).

4. **Escaped strings:** String values with escapes (`\"`, `\n`, `\uXXXX`) are unescaped into owned `String`s; plain values are borrowed. Invalid escapes fail the whole parse (matching `JSON.parse`).

5. **Git-push/git-reset per-segment pairing:** JS checks that both patterns (e.g., `git push` and `--force`) appear on the same segment (split by `|`, `;`, `&`, `\n`). The fast judge gates with `contains("git")` and only runs the segment loop when the whole-command RegexSet shows both patterns are present somewhere.

6. **Escalation lookahead:** The JS pattern `^escalate sandbox to ([a-z\-]+)(?=[\s:]|$)` uses a lookahead. The capture class `[a-z\-]` is disjoint from the lookahead class `[\s:]`, so greedy capture + manual check of the next char is exact (no fancy-regex needed).

### Commit

`dsh-guard 3c: Rust-shaped judge_fast core + 1v1 benchmark`

### Next steps

- Wire `judge_fast` into the plugin (replace `judge` calls with `judge_fast` where appropriate).
- Measure allocation counts per decision (currently only measuring time + peak RSS).
- Benchmark on other corpora (corpus2_adversarial, corpus4_tiny) to verify speedup consistency.

## 4b — Native runner: dsh-runner

### Real use A/B (installed app, 2026-12-17)

Measured in the installed desktop app via its .desktop entry, same session type, nearest-rank percentiles, approval_wait = 0. Sessions: session-e5f0665c (JS runner) and session-df5a8888 (native runner).

| Command | JS runner p50 | Native runner p50 |
|---|---|---|
| bash | 251 ms | 77 ms |
| grep | 243 ms | 52 ms |

### Signal dispositions at execve (2026-12-25)

The runner started its target with the dispositions it inherited: the Rust runtime starts every program with SIGPIPE ignored, and this machine's shell chain ignores SIGXFSZ (measured: a plain Rust program shows `SigIgn 0x1001000`, and with SIGXFSZ reset to default in the parent it shows `0x1000` — only SIGPIPE is Rust's). Ignored dispositions survive execve, so every command inherited both ignored (early-closing pipelines print "Broken pipe"). Fix: `execve_prepared` (crates/dsh-runner/src/io.rs) sets SIGPIPE and SIGXFSZ to SIG_DFL immediately before execve. The rc.3 JS runner changes nothing — its target reports `SigIgn 0x1001000` on this machine — so the difference is deliberate and is now in docs/runner-contract.md §3.

Test: crates/dsh-runner/tests/signals.rs starts the real binary with a valid launch request; the target `/bin/grep SigIgn /proc/self/status` reports the mask the runner handed across execve (bit 0x1000 = SIGPIPE, bit 0x1000000 = SIGXFSZ).

| case | SigIgn before | SigIgn after |
|---|---|---|
| a. normal parent | 0x1001000 | 0x0 |
| b. runner started with both ignored (pre_exec SIG_IGN) | 0x1001000 | 0x0 |

Checks after the fix (2026-12-25, rustc 1.100.1, node v22.22.1): dsh-runner suite 20 unit + 2 signal tests passed; `cargo clippy --release -p dsh-runner --all-targets -- -D warnings` clean; 19/19 differential cases still match the oracle (scratch/runner4b/rust-signals.json vs oracle.json → comparison-signals.md; the saved oracle.json/rust.json/comparison.md/timing-results.json untouched). rg --version benchmark, 30 runs (timing-signals.mjs → timing-results-signals.json): Rust runner median 2.79 ms, p90 3.37 ms, +0.49 ms over direct rg (baseline 2.30 ms; JS oracle 146.41 ms). The whole machine ran slower than the 2026-12-17 run (direct rg 1.43 ms, JS 127.53 ms, Rust median 2.10 ms that day), so the comparable figure is the overhead over baseline: 0.67 ms then, 0.49 ms now. New binaries: glibc (x86_64-unknown-linux-gnu) 366,616 B, musl static (x86_64-unknown-linux-musl) 463,576 B — both smaller than the recorded 382,568 / 471,608 B; the recorded builds predate this toolchain (unverified cause).

## 3c parts 2-3 — 1v1 with JS, allocations, wasm size

| variant | ns/decision (median, 45,276 real cases, raw args, 1 thread) | peak RSS | heap allocs/decision | mismatches |
|---|---|---|---|---|
| JS (node, JSON.parse + rules.js) | 16,935 | 250 MB | n/a | 0 |
| Rust literal (serde_json::Value) | 13,338 | 82 MB | 149 | 0 |
| Rust judge_fast, part 2 (25a5d4c) | 7,114 | 81 MB | 117 | 0 |
| Rust judge_fast, part 3 zero-copy tokenizer (c08d7bd) | 8,879 | not measured | 103 | 0 |

Wasm artifact: 1,459,898 B (3b) -> 1,166,193 B without fancy-regex; 851,562 B without the regex unicode feature, which today breaks tests (\u{...} escapes in JS_WS). Open: part 3 is slower than part 2 and still allocates ~100 times per decision; the allocation sites are not yet measured.

## 3c part 4 — where the allocations are

**Method.** dhat 0.3.3 heap profiler as an optional dependency of dsh-guard behind the `dhat-heap` feature; new bin `crates/dsh-guard/src/bin/alloc_profile.rs` (built only with the feature, since dhat must own the global allocator). It loads `scratch/corpus1_expanded.jsonl` as raw strings, parses the four fields `judge_fast` reads outside the profiler window, then runs `judge_fast` exactly once per case (45,276 decisions) under `dhat::Profiler` — every counted block is therefore a `judge_fast` allocation, not corpus loading. `debug = 1` was added to the dsh-guard release profile for backtrace line numbers (no codegen change; `strip = true` keeps the wasm artifact as-is). Split runs use `--tool bash` / `--not-tool bash`.

**Totals.** 4,662,785 blocks (196,949,235 bytes) = **102.99 blocks/decision**, matching the CountingAlloc figure (102.94). The top 10 sites cover 86.0% of blocks.

| # | blocks | blk/dec | site (crates/dsh-guard/src/…) | allocation |
|---|---|---|---|---|
| 1 | 843,881 | 18.64 | posix_path.rs:45 | `normalize_impl`: `String::from(root)` — normalized output |
| 2 | 607,768 | 13.42 | rules.rs:306 | `is_sensitive_path`: `format!("{prefix}/")` per SENSITIVE_HOME_DIR |
| 3 | 546,929 | 12.08 | posix_path.rs:42 | `normalize_impl`: segment Vec growth (`stack.push`) |
| 4 | 419,976 | 9.28 | posix_path.rs:46 | `normalize_impl`: `out.push_str(&stack.join("/"))` |
| 5 | 354,598 | 7.83 | posix_path.rs:60 | `join`: non-empty-parts `Vec<&str>` collect |
| 6 | 354,598 | 7.83 | posix_path.rs:64 | `join`: `nonempty.join("/")` handed to `normalize_impl` |
| 7 | 292,338 | 6.46 | rules.rs:314 | `is_sensitive_path`: `vec![target.to_string()]` candidates |
| 8 | 226,484 | 5.00 | fast/shell.rs:145 | `read_shell_word`: `raw.push(c)` growth |
| 9 | 208,387 | 4.60 | fast/judge_escalation.rs:197 | `expand_shell_word`: `out.push(c)` growth |
| 10 | 154,219 | 3.41 | rules.rs:322 | `is_sensitive_path` closure: `basename(candidate).to_lowercase()` |

Sites 1–7 and 10 are the sensitive-path machinery: 78.9 blocks/decision, 77% of the total. The bash hot path still calls the old allocating rules.rs functions: `dangerous_bash_rule_fast` -> `rules::command_touches_sensitive_path` (bash.rs:79,123) and `judge_bash_escalation_fast` -> `rules::is_sensitive_path` (judge_escalation.rs:94,111,134), which resolve the target path, join `$HOME`+dir for every sensitive dir, format a `{prefix}/` string per dir, and lowercase basenames of a candidate Vec. The zero-alloc `sensitive.rs` variants are used only by the PATH_TOOLS branch (`is_sensitive_path_fast`); `command_touches_sensitive_path_fast` has no hot-path caller at all (tests only). The tokenizer adds ~10 blocks/decision on bash commands (String growth in `read_shell_word`/`expand_shell_word`).

**Split by tool** (one profiled run each, same build):

| group | decisions | blocks | blocks/decision |
|---|---|---|---|
| bash | 29,564 | 4,357,712 | 147.40 |
| non-bash | 15,712 | 305,279 | 19.43 |

The two sums exceed the full-corpus total by 206 blocks: the one-time lazy regex/RegexSet initialization is counted once per process. rules.rs:306/314, shell.rs and judge_escalation.rs are essentially bash-only; non-bash decisions go through `sensitive.rs` and are dominated by `normalize_impl`/`join` (12.9 blocks/decision combined) plus `is_sensitive_path_fast` (4.6).

**Part 3 vs part 2 — regression did not reproduce under current load.** Two git worktrees at 25a5d4c and c08d7bd, identical Cargo.toml/Cargo.lock, release difftest (no dhat), same corpus, `--bench --fast-only --iters 3`, single thread, 3 runs each interleaved (plus 3 confirmation pairs). The runs' allocs/decision match the recorded table exactly (116.74 vs 117; 102.94 vs 103), confirming the binaries.

| commit | run 1 | run 2 | run 3 | min | median |
|---|---|---|---|---|---|
| 25a5d4c (part 2) | 10,873.4 | 10,561.5 | 10,598.8 | 10,561.5 | 10,598.8 |
| c08d7bd (part 3) | 10,299.2 | 9,627.3 | 9,834.9 | 9,627.3 | 9,834.9 |

ns/decision. Under the host load during this measurement (loadavg ~7 on 12 cores) part 3 was faster in all 6 pairs, and a main-tree control binary (identical fast/ code to c08d7bd) matched part 3 (10,178.8 / 9,885.2). All absolute values sit ~35–50% above the recorded table (7,114 / 8,879), measured earlier today under unknown conditions. The recorded +25% part-3 regression does not reproduce here; one unverified hypothesis is that under CPU/memory contention the allocation-heavier part 2 (116.7 allocs/decision) degrades more than part 3 (102.9). Whether part 3 is slower on a quiet machine remains open; the allocation profile above is load-independent.

**Functions c08d7bd changed on the hot path** (`git diff 25a5d4c c08d7bd`: 6 files, +815/−16):
- Modified: `judge_fast` (judge.rs — sensitive-path and bash-escalation calls switched to `_fast` variants), `target_paths_fast` (judge.rs — now returns `Vec<&str>`, no `resolve_path`/`patch_file_paths`), `is_inside_home` (fast/paths.rs — `format!("{}/", home)` -> `strip_prefix` + boundary check).
- New fast/shell.rs: `tokenize_shell_command`, `read_shell_word`, `read_shell_quoted`, `read_redirect`, `is_shell_whitespace`.
- New fast/judge_escalation.rs: `judge_bash_escalation_fast`, `expand_shell_word`, `judge_path_value`, `judge_cwd_target`, `lookup_shell_var`, `parse_assignment` and helpers; its `escalation_mode_fast` is test-only (the hot path still calls judge.rs's unchanged copy).
- New fast/sensitive.rs: `is_sensitive_path_fast`, `command_touches_sensitive_path_fast` (no hot-path caller), `patch_file_paths_fast`, `split_sensitive_tokens`, `lower_basename`, `sensitive_basename`.
- fast/mod.rs: module declarations only.

## 3c part 5 (pre-work audit) — judge_fast was never diffed against JS

**Date**: 2026-12-17. Found while gating 3c part 5 (zero-copy hot path wiring) on "difftest 0 mismatches on all four corpora".

**Finding: the parts 2-3 "0 mismatches" claims cover the literal judge only.** `difftest` never compared `judge_fast` against JS or against the literal judge:

- The comparison loop runs `crate::judge` (the literal) against the JS oracle (`difftest.rs:179` `rust_verdicts.push((judge(&request), ...))`, oracle at `:183`).
- `judge_fast` appears in difftest in only two places, neither of which compares verdicts: `--dump-verdicts` (`difftest.rs:154-171`, writes `scratch/bench3c/rust_fast_verdicts.jsonl` and exits) and `--bench --fast-only` (`difftest.rs:281`, timing/allocs only).
- `tests.rs` has 0 references to `judge_fast`: the 81 unit tests never exercise it.
- The recorded "Correctness check" commands (`scratch/bench3c/RESULTS.md` §8.6) are plain difftest runs = literal vs JS. (§8.5's list also omitted corpus2_adversarial.)

**Measured baseline (2026-12-17)** — judge_fast vs the JS oracle, per case, HOME=/home/jkzero, same method as difftest:

| Corpus | Cases | Mismatches | Groups |
|---|---|---|---|
| corpus1_expanded | 45,276 | 620 | 8 |
| corpus2_adversarial | 24,000 | 2,403 | 9 |
| corpus3_edge | 217 | 14 | 8 |
| corpus4_tiny | 10,000 | 0 | 0 |
| **Total** | 79,493 | **3,037** | 25 |

Identical at c08d7bd and at HEAD e451716 (no judge-code changes between them; only alloc_profile + Cargo.toml). Grouped report with 2 example cases per group: `scratch/divergence-report-3c5.txt`. Literal vs JS difftest re-run the same day: 0 mismatches on all four corpora.

**Plan**: fix judge_fast group by group (difftest after each group), commit the divergence fix separately from the part-5 zero-copy wiring, then finish part 5.

### 3c part 5 item 1 — the gate exists (2026-12-17)

**Harness.** `difftest` main mode is now three-way: per corpus it runs the JS oracle, the literal `judge` and `judge_fast` on every case, compares literal-vs-JS and fast-vs-JS (outcome + rule), prints per-corpus counts, a `(JS rule -> fast rule)` group tally sorted by size, samples up to `--report`, totals across corpora, and exits 1 on any mismatch. `--corpus` is repeatable; `--bench` / `--dump-verdicts` keep the single-corpus behavior. `judge_fast` in the main loop receives the same arguments the listener would resolve (no callId leaves the JS judge with undefined args; mirrored as None) — verified to reproduce exactly the 3,037 baseline. `tests.rs` gains `judge_fast_agrees_with_the_literal_judge_on_every_case`: all 83 literal-judge cases from the file replayed through `judge_fast` (cases whose literal test only demanded "no panic" are cross-checked fast == literal). The test is expected to fail until the groups below are fixed; it fails first at `write-relative-no-cwd` (fast: outside-home, literal: target-unknown).

**Re-verification after the harness change**: literal 0 mismatches on all four corpora; judge_fast 620 + 2,403 + 14 + 0 = 3,037; exit 1 (`scratch/dt-part5-item1.txt`). Groups identical to the audit (top: 1,926 outside-home -> allow.bash-escalation-inside-home).

**Invalidated numbers.** The judge_fast speed entries in this file — 7,114 / 7,064 ns/decision (part 2, lines 11 and 393) and 8,879 ns/decision (part 3, lines 444-445), and the allocation counts 117 / 102.94 per decision — were measured against the claim "same decisions as the literal judge". That claim is false: judge_fast diverges from JS on 3,037 of 79,493 cases. Every timing and allocation number for judge_fast in the tables above is therefore INVALID as a comparison with the JS judge or the literal judge; they measured a non-equivalent judge. They will be re-measured (dhat allocs + 4-way interleaved bench: JS / literal / judge_fast@c08d7bd / judge_fast now) at item 6, only after judge_fast reaches 0 mismatches on all four corpora. The tables themselves are left as-is (append-only rule); this note is the correction.

### 3c part 5 item 2 — security groups: `..`, pipe-to-shell, empty path targets (2026-12-17)

**Fixes in judge_fast** (difftest after: `scratch/dt-part5-item2.txt`):

1. **`..` in bash escalation** — `fast/judge_escalation.rs`: `judge_path_value` and `judge_cwd_target` now normalize (`normalize_cow`) before the containment check. The literal `isInsideHome` resolves (`..`/`.` normalized, `~` expanded) before its prefix check; the fast prefix-only check called `/home/jkzero/../../etc/x` "inside home". Fixes the 1,926-case group `defer.escalation-outside-home -> allow.bash-escalation-inside-home` (corpus2) and the 2 path-tool `..` cases (corpus3 cases 109/110).
2. **Path-tool escalation containment** — `fast/judge.rs`: the escalation branch for write/edit/read/apply_patch now resolves every target (`resolve_path_cow`) before the inside/outside checks, mirroring the literal three-way logic: unresolvable target (relative, no cwd) is neither inside nor outside → `defer.escalation-target-unknown`. Fixes the 449-case group `target-unknown -> outside-home` (corpus1) and the 286-case group `outside-home -> target-unknown` (corpus2: `~`-prefixed and `..` paths).
3. **Pipe-to-shell** — `fast/bash.rs`: the simplified pattern `\b(curl|wget)\b[^|]*\|\s*(sh|bash|zsh)\b` was replaced with the exact JS pattern `(^|ws)(curl|wget)\b[\s\S]*\|{ws}*(sudo{ws}+)?({nws}*/)?(ba)?sh({ws}|$)` as a separate `RE_PIPE_TO_SHELL_FAST` (the whitespace classes are interpolated, so it cannot live in the literal-only RegexSet). Fixes `wget … | /bin/sh` (case 3), `curl … | sudo sh` (case 2, previously misreported as sudo), and multi-pipe variants.
4. **Empty/absent path targets** — `fast/judge.rs`: `target_paths_fast` returns `None` for an empty `file_path`, and step 6's `has_paths` now mirrors `target_paths_of` (write/edit/read need a non-empty `file_path`; apply_patch needs an input with at least one non-empty Add/Update/Delete/Move header). Fixes the 3-case group `defer.arguments-unresolvable -> allow.apply_patch` (corpus3 cases 74/75/76: no headers / empty input / empty target) and case 89 (`write` with `file_path: ""` → now `defer.arguments-unresolvable`).

**Counts**: judge_fast vs JS, HOME=/home/jkzero — before 620 + 2,403 + 14 + 0 = 3,037; after **169 + 181 + 1 + 0 = 351** (exit 1). Literal vs JS: still 0 on all four corpora. The `judge_fast_agrees_with_the_literal_judge_on_every_case` gate test now passes (82 tests).

**Remaining 351** (7 groups): 247 `… -> defer.bash-unparseable` (`>>`-redirect tokenizer bug, item 3); 93 `… -> defer.bash.sensitive-path` (sensitive-path group, item 5); 11 `allow.bash-escalation-inside-home -> defer.escalation-outside-home` (investigate in item 4).

### 3c part 5 item 3 — `>>` was rejected as a heredoc (2026-12-17)

**Bug**: `fast/shell.rs` `read_redirect` returned `None` for every redirect operator with `op_len >= 2`, commented "heredoc: body not parsed" — but `>>` is an *append* redirect; only `<<`/`<<<` are heredocs. The literal tokenizer (rules.rs) rejects only `op.starts_with("<<")`. Every command containing `>>` (`echo RC=$? >> file`, `printf ... >> docs/decisions.md`, `ls >> file`, …) came back `defer.bash-unparseable` from judge_fast while the JS oracle judged it normally.

**Fix**: reject only `op_len >= 2 && bytes[start] == b'<'` — the operator is a run of one character, so that is exactly the literal's `starts_with("<<")`. Unit test `append_redirect_is_not_a_heredoc`: `>>` parses as a Redirect token; `<<`/`<<<` stay unparseable.

**Counts**: before 169 + 181 + 1 + 0 = 351; after **64 + 41 + 0 + 0 = 105** (exit 1, `scratch/dt-part5-item3.txt`). Literal vs JS: still 0 on all four corpora. All 247 `-> defer.bash-unparseable` cases are fixed; corpus3_edge is at 0. Tests: 83 passed (82 + the new one).

**Remaining 105** (4 groups): 94 sensitive-path (`allow.bash-escalation-inside-home -> defer.bash.sensitive-path` 80, `outside-home ->` 8, `target-unknown ->` 6) — item 5; and 11 `allow.bash-escalation-inside-home -> defer.escalation-outside-home` — item 4.

### 3c part 5 item 4 — path-like tokens: the extension must be at the END (2026-12-17)

**Bug**: `fast/judge_escalation.rs` `is_path_like_token` diverged from the literal in two ways. (1) `has_extension` accepted ANY dot in the basename (`rfind('.') > 0`, dotfiles excluded), while the literal `RE_EXTENSION` is `\.[A-Za-z0-9]+$` — the extension must run to the END of the basename (and a leading-dot basename like `.hidden` DOES count). (2) The scheme exclusion was `value.contains("://")` (anywhere in the word), while the literal `RE_SCHEME` is `^[A-Za-z][A-Za-z0-9+.\-]*://` (prefix only; the literal checks it before the `/`-prefix rule, so `/x://y` is path-like).

**Effect**: a quoted word containing a mid-word dot — `con.execute(...)`, `json.dumps(...)`, `resolver.ts:764` (corpus2 `escaping-path` cases) — was path-like for judge_fast but not for the literal/JS. The fast judge then resolved it against the session cwd; the embedded `../../../../etc/passwd` escaped to `/etc/...`, where the sensitive-path check fired first (`defer.bash.sensitive-path`, 94 cases: 80 + 8 + 6) or the containment check did (`defer.escalation-outside-home`, 11 cases). The literal skipped the word entirely → `allow.bash-escalation-inside-home`.

**Fix**: `has_scheme_prefix` (byte scan, exact `RE_SCHEME` semantics) replaces `contains("://")`; `has_extension` now requires `.ext` at the end of the basename (exact `RE_EXTENSION` semantics, dotfiles included). Four new assertions in `path_like_detection`.

**Counts**: before 64 + 41 + 0 + 0 = 105; after **0 + 0 + 0 + 0 = 0** (exit 0, `scratch/dt-part5-item4.txt`). Literal vs JS: still 0 on all four corpora. Tests: 83 passed, including the gate test. **This one fix also cleared the 94 sensitive-path cases assigned to item 5 — they shared this root cause** (the resolved `/etc/passwd…` word tripped the sensitive check before the outside-home check); and the sudo-vs-pipe order case 2 (item 5, second half) was already fixed by item 2's exact `RE_PIPE_TO_SHELL_FAST`, confirmed by 0 mismatches everywhere.

### 3c part 5 item 5 — sensitive-path group: same root cause as item 4; sudo/pipe order verified (2026-12-17)

**No code changes needed.** The 94 sensitive-path mismatches assigned to this item (80 `allow.bash-escalation-inside-home -> defer.bash.sensitive-path`, 8 `outside-home ->`, 6 `target-unknown ->`) share item 4's root cause: the fast `has_extension` accepted a mid-word dot, so a quoted word containing `con.execute(...)`/`json.dumps(...)`/`resolver.ts:` was path-like for judge_fast but not for the literal/JS. judge_fast then resolved the word against the session cwd; the embedded `../../../../etc/passwd` made it start with `/etc/passwd…`, tripping the sensitive-path check before the containment check. Item 4's end-of-basename extension check makes those words not path-like, exactly as in the literal. Confirmed by the item-4 difftest run: 105 -> 0 on all four corpora.

**sudo-vs-pipe order (case 2)**: corpus3_edge case 2, `wget -qO- https://example.com | sudo bash` (no reason). Item 2's exact `RE_PIPE_TO_SHELL_FAST` (`…\|{ws}*(sudo{ws}+)?({nws}*/)?(ba)?sh…`) covers the `| sudo bash` order that the simplified pattern missed. Direct check: judge_fast = `defer.bash.pipe-to-shell`, JS oracle = `defer.bash.pipe-to-shell` — identical; corpus3_edge is at 0 mismatches (217 cases).

**Counts**: unchanged — 0 + 0 + 0 + 0 = 0 (exit 0). 83 tests pass. judge_fast now agrees with the literal judge and the JS oracle on all 79,493 corpus cases.

### 3c part 5 item 6 — zero-copy hot-path wiring committed and measured (2026-12-17)

**Wiring (STEP 1-2)** — the bash hot path now uses the zero-copy helpers; no behavior change (difftest 0 mismatches on all four corpora, 83 tests pass):
- `fast/bash.rs`: `dangerous_bash_rule_fast` sensitive-path checks call `fast::sensitive::command_touches_sensitive_path_fast` instead of `rules::command_touches_sensitive_path` (2 sites).
- `fast/judge_escalation.rs`: the three `rules::is_sensitive_path` calls switch to `is_sensitive_path_fast`; `expand_shell_word` gains an identity fast path (a word without SHELL_ESCAPE sentinel, `$` or leading `~` is borrowed instead of built into a String).
- `fast/sensitive.rs`: `split_sensitive_tokens` returns `Cow` words (borrowed; a joined path is allocated only when a sensitive dir actually matches), new `is_sensitive_path_cow`; `is_sensitive_path_fast` delegates to it.
- `fast/shell.rs`: `read_shell_word` scans first and copies once (quote/escape handling via the SHELL_ESCAPE sentinel), removing the per-char `String::push` growth.

**Method.** Same as part 4: release difftest (no dhat), corpus1_expanded (45,276 real cases), single thread, `--bench --iters 3` (literal and fast sides), `--home /home/jkzero`. JS side in-process: `scratch/bench_js_item6.mjs` (JSON.parse + the real `decideRequest`, same request shape as the js_judge.mjs oracle; usage `HOME=/home/jkzero node scratch/bench_js_item6.mjs <corpus> [rounds]`). 3 rounds interleaved JS -> literal -> fast@c08d7bd -> fast-now; loadavg recorded before every run (6.89-8.05 on 12 cores during the bench; 9.34 before the dhat run). The c08d7bd binary comes from the worktree scratch/wt-c08d7bd (detached at c08d7bd, separate target dir); its allocs/decision (102.94) and the literal's (149.27) match the recorded part 2-3 table (103 / 149), confirming both binaries.

**4-way bench (ns/decision, median of each run's 3 iters):**

| variant | run 1 | run 2 | run 3 | min | median | allocs/decision | VmHWM |
|---|---|---|---|---|---|---|---|
| JS (node, JSON.parse + decideRequest) | 23,788 | 22,155 | 22,755 | 22,155 | 22,755 | n/a | n/a |
| Rust literal (serde_json::Value) | 14,881.9 | 14,807.0 | 14,791.0 | 14,791.0 | 14,807.0 | 149.27 | 81.7 MB |
| Rust judge_fast @ c08d7bd (part 3) | 9,673.5 | 9,912.5 | 9,842.7 | 9,673.5 | 9,842.7 | 102.94 | 81.3 MB |
| Rust judge_fast now (part 5 wired) | 7,949.0 | 8,001.7 | 7,957.8 | 7,949.0 | 7,957.8 | 19.79 | 81.1 MB |

judge_fast now is 1.24x faster than part 3 and 1.86x faster than the literal judge (medians); 2.86x faster than JS under the same load. Absolute values are load-dependent (same caveat as part 4: the recorded part 2-3 table sat under unknown conditions); the interleaved pairs are the valid comparison.

**dhat allocations (wired build, `alloc_profile`, corpus1, one profiled pass):** 898,523 blocks / 69,465,895 B over 45,276 decisions = **19.85 blocks/decision**, matching CountingAlloc's 19.79. Part 4 measured 102.99 on the same harness — a 5.2x reduction. Raw data: scratch/dhat-item6.json.

Remaining top sites (blocks/decision, first non-wrapper frame):

| blk/dec | site |
|---|---|
| 4.71 | fast/shell.rs:160 `read_shell_word` String growth |
| ~2.8 | Vec growth/with_capacity (RawVec::grow_one 1.40 + `Vec::with_capacity` sites) |
| 1.13 | fast/paths.rs:56 `join_cow` `format!` — the only remaining format! on the hot path (shows as fmt::rt::Argument::fmt 0.89) |
| 0.85 | fast/shell.rs:215 `read_shell_quoted` growth |
| 0.72 | fast/shell.rs:48 `tokenize_shell_command` Vec output (via judge_bash_escalation_fast) |

The sensitive-path machinery that dominated part 4 (sites 1-7 and 10: 78.9 blk/dec) is gone from the profile; what remains is the tokenizer itself and the path join.

**Counts after the wiring**: 0 + 0 + 0 + 0 = 0 (exit 0) on all four corpora; 83 tests pass.

## 3d — judge_fast in the plugin (the wasm-fast engine)

Piece 3c left judge_fast (7,958 ns/decision vs 22,755 ns for JS) unwired
because the 3b boundary — JSON in, JSON out, alloc per call — lost to JS even
with a faster core. 3d wires the same core behind a thin ABI and measures
1v1 inside the real plugin.

**The boundary** (dsh-rs `fc58989`, plugin `4e2e7f9`): the five request
strings (tool, raw `arguments` text, reason, session cwd, $HOME) are written
with `TextEncoder.encodeInto` into one JS-owned scratch buffer the loader
allocates once (64 KiB, grow-only); `dsh_guard_judge_fast_raw` returns one u32
(RuleId u16 + allow bit; `0xffffffff` = error sentinel); `dsh_guard_rule_names`
hands the 28-name table over once at load. No JSON crosses the boundary, no
per-call alloc/dealloc; `target` stays in JS via the same raw-text field scan
the Rust judge uses. Artifact 1,206,202 B (3b: 1,459,898 B); 84/84 host tests.
Engine selected by `DSH_AUTO_APPROVE_ENGINE=wasm-fast`; default js unchanged;
any load/runtime error falls back to the JS judge with one log line (3 new
tests, temp `DSH_AUTO_APPROVE_WASM_FAST_PATH`; suite 59/59 under js, wasm-fast
and wasm).

**Correctness**: the 4 corpora (79,493 cases: 45,276 real + 24,000 adversarial
+ 217 edge + 10,000 tiny) through `decideRequest` on both engines
(scratch/difftest_3d.out): 0 verdict (outcome + rule) mismatches, 0 `target`
diffs, 0 JS throws.

**Performance**: bench_3b.mjs extended with the third engine; 4 interleaved
rounds per mode (js / wasm / wasm-fast inside each round), one fresh node
process per run, /usr/bin/time -v; loadavg 7.88–12.32 across the window
(scratch/bench3d/loadavg.log). Min/median of 4 (scratch/collect_3d.out):

| metric | js | wasm (3b) | wasm-fast (3d) |
|---|---|---|---|
| (a) cold: start → first verdict (ms) | 3.804 / 4.777 | 39.621 / 44.275 | 9.659 / 12.578 |
| (a) cold: compile + instantiate (ms, median) | n/a | 0.799 + 0.623 | 1.388 + 0.587 |
| (b) corpus throughput (µs/decision) | 20.681 / 20.811 | 39.067 / 39.960 | 19.259 / 19.286 |
| (c) e2e, 200 real requests (µs/decision) | 57.740 / 60.679 | 82.142 / 85.892 | 105.313 / 114.882 |
| (d) RSS after load (KiB) | 75,356 / 75,482 | 93,588 / 93,806 | 79,932 / 80,214 |
| (d) RSS after full corpus (KiB) | 200,704 / 201,598 | 210,632 / 212,356 | 205,604 / 206,082 |

The e2e window (199 warm decisions after one warm-up) sits inside the wasm
warm-up: a fresh-process probe cycling the same 200 requests 3x measures
~50–75 µs/decision in the first ~100 requests and 21–26 µs from ~request 200
on; a 1-event stub session shows the same curve, so it is wasm/V8 tier-up,
not the session scan. The js numbers are stable across fresh runs under the
same protocol. Numbers above are the fixed protocol's; the probe is recorded
as method, not as a result.

**Verdict (PLAN.md rule, on (c) + (a))**: correctness matches (0/79,493).
Performance on the measured protocol is worse than JS: e2e median 114.882 vs
60.679 µs (+89%), cold median 12.578 vs 4.777 ms (+163%). The TypeScript
piece stays; wasm-fast stays opt-in behind `DSH_AUTO_APPROVE_ENGINE=wasm-fast`.
Against the 3b engine the thin boundary wins everywhere it was measured: cold
12.6 vs 44.3 ms (0.28x), corpus throughput 19.3 vs 40.0 µs (−52%), RSS after
load 78.3 vs 91.6 MiB — the JSON-in/JSON-out loss is gone — but the rule is
applied against JS, and JS wins on (a) and (c) as measured. Throughput is the
one metric where wasm-fast leads JS (19.286 vs 20.811 µs median, −7%); it is
not one of the two metrics the rule is applied on.

## 3e — warm-up and steady state

3d's e2e window (199 warm decisions in a fresh process) sits inside V8's
wasm warm-up: Liftoff baseline code runs until tier-up to TurboFan, and the
JS engine JIT-warms too, so its steady state was never measured. 3e measures
both: mode `e2e-warm` (bench_3b.mjs) runs the 200 real requests
(session_3b_fixture.json) 5 times in a row in ONE fresh node process, each
cycle timed separately — cycle 1 carries the engine load and the warm-up,
cycle 5 is the steady state of a long-lived app process. 4 interleaved rounds
per engine (js / wasm-fast / wasm-fast-eager inside each round), loadavg
12.94–13.63 across the window (scratch/bench3e/loadavg.log, 20 runs).

**The eager flag**: `DSH_AUTO_APPROVE_WASM_EAGER=1` in lib/wasm-fast-judge.js
(plugin repo) calls `setFlagsFromString('--no-liftoff')` (via
`require('node:v8')`) at module load, before the first `WebAssembly.Module`
compile, so V8 skips the Liftoff baseline tier and compiles straight with
TurboFan. The flag exists in this node v24.24.0 (`node --v8-options` lists
`--liftoff`, default true; `setFlagsFromString` accepts `--no-liftoff` — an
unrecognized flag prints "Error: unrecognized flag" to stderr, which this one
does not). `--wasm-dynamic-tiering=false` was not needed.

**e2e-warm, µs/decision (min / median of 4 rounds)**:

| cycle | js | wasm-fast | wasm-fast-eager |
|---|---|---|---|
| 1 (load + warm-up) | 67.330 / 74.111 | 155.051 / 171.250 | 2031.548 / 2172.886 |
| 2 | 43.075 / 49.027 | 48.153 / 58.823 | 34.653 / 42.982 |
| 3 | 20.636 / 20.937 | 25.449 / 26.866 | 22.310 / 24.617 |
| 4 | 27.610 / 30.302 | 42.328 / 45.404 | 39.755 / 41.480 |
| 5 (steady state) | 30.988 / 37.332 | 21.705 / 22.254 | 20.487 / 21.624 |

**Cold start → first verdict (ms, min / median of 4, same window)**: js
3.727 / 4.151; wasm-fast-eager 50.101 / 51.714 (3d's plain wasm-fast:
9.659 / 12.578).

**Correctness with the eager flag**: plugin suite 59/59
(`DSH_AUTO_APPROVE_ENGINE=wasm-fast DSH_AUTO_APPROVE_WASM_EAGER=1 npm test`);
corpus1_expanded (45,276 cases) through `decideRequest`, js vs
wasm-fast-eager: 0 changed verdicts (scratch/3e_js_corpus1_expanded.jsonl vs
scratch/3e_eager_corpus1_expanded.jsonl, compare_verdicts.mjs).

**Verdict (PLAN.md rule, real workload = long-lived app process: cold start
once per app start + steady state)**:

- Cold start once per app start: **worse** — eager 51.714 vs js 4.151 ms
  median (+1146%); `--no-liftoff` moves the compilation cost to start-up and
  to the first call of every function: cycle 1 runs 2172.886 vs 74.111 µs
  median (js) and 171.250 (wasm-fast).
- Steady state (cycle 5): **better** — eager 21.624 vs js 37.332 µs/decision
  median (−42%). Caveat, stated plainly: JS fluctuates 20.937–37.332 µs over
  cycles 3–5, so against JS's best cycle the eager number is **equal**
  (21.624 vs 20.937, within ±5%); the −42% is real on the fixed protocol
  (cycle 5) but not robust across JS's own variance.
- eager vs plain wasm-fast: steady state **equal** (21.624 vs 22.254 µs,
  −2.8%); cold **worse** (51.714 vs 12.578 ms). Skipping Liftoff buys no
  steady state beyond V8's natural tier-up — dynamic tiering already reaches
  it by cycle 2–3 — and only shifts the compile cost to start-up.

**Overall: KEEP JS.** The default engine is unchanged; wasm-fast and the
eager variant stay opt-in experiments, and the eager flag is not recommended:
it loses the cold-start metric by 12x and does not improve the steady state
over plain wasm-fast. The 3d "KEEP JS" verdict stands, now with the warm-up
window separated from the steady state.

## Where the remaining per-call time goes (2026-12-17)

Measured in the desktop app with the opt-in plugin local-llm-lab/plugins/dsh-tool-timing
(commit c31242d) and tools/tool_timing_split.py (commit fee3f8a). Native Rust runner active.
Payload: a bash call whose script only reads $EPOCHREALTIME twice. One call per model response.

| Segment (p50, 10-15 calls)                         | ms    |
|----------------------------------------------------|-------|
| dsh + all plugins (pre/post hooks, result delivery) |  1.6  |
| launch: execute start -> bash runs first line      | 63.8  |
| command itself                                     |  0.01 |
| teardown: bash exits -> dsh has the result          | 11.6  |
| execute total                                      | 74.9  |

Findings:
- Plugins and the auto-approve judge are not a cost (sub-millisecond).
- 85% of the remaining time is launch: systemd scope + bwrap sandbox + dsh's launch preparation.
  It is the fixed price of running each command isolated, not something a Rust port of a small piece removes.
- The systemd scope poll (linux-scope.ts, 50 ms interval) is not on the critical path: teardown is 11.6 ms.
- Against the model (dsh session 66f136b9: 14 steps, 13.2 s active): model 11.1 s (84%), tools 1.5 s (12%).
  A short step averages ~0.8 s, so a 75 ms call is ~9% of it. (An earlier draft said ~5 s and 1.5%:
  that gap included a wait for a permission approval, not model time.)

Decision: stop optimizing per-call spawn cost. The runner change (251 -> ~75 ms) was the large win;
the rest is sandbox isolation cost, 12-15% of active time against 82-84% for the model. Removing it would
need a different design (one long-lived sandboxed shell reused across calls), not a faster piece.

## Piece 5 — Driver: dsh's SDK protocol from Rust (2026-12-17)

dsh exposes newline-delimited JSON-RPC over stdio (`dsh --profile sdk`, packages/sdk/protocol). tools/sdk_probe.py (Python) recorded one run as the oracle; crates/dsh-driver (`dsh-drive`, Rust, serde_json only) reproduces it. tools/frames_shape.py compares two recordings by shape: methods, event types and status values, not times, ids or model text.

| Run | Prompt | initialize | session/wait (model) | Frames out / in | Shape vs oracle |
|---|---|---|---|---|---|
| sdk_probe.py (oracle) | reply "ok", no tools | 4,285 ms | 3,439 ms | 4 / 24 | - |
| dsh-drive | same | 3,515 ms | 3,539 ms | 4 / 24 | equal |
| dsh-drive, real task with tools | review file_uri against pathlib.as_uri | 3,094 ms | 15,477 ms | 4 / 38 | new shape (tool calls) |

Findings:
- initialize (3.1-4.3 s) is dsh starting up from source through tsx, before any work. It is the cold-start baseline for piece 8, to be re-measured against a built dsh for a fair comparison.
- A real task using grep, read and bash ran with 0 approval/request frames: under the sdk profile's workspace-write sandbox, in-sandbox tools need no approval.
- Token usage arrives in every assistant/message event (`usage`: inputTokens, outputTokens, totalTokens, cacheReadTokens). Step 1: 9,009 input, no cache, 152 output. Step 2: 65 new input, 9,160 from cache, 68 output. Step 3: 847 new, 9,292 from cache, 1,767 output. Basalt's prompt cache works across steps: each step reads only what is new, and step 3's time went to writing.
- The task itself found a real bug in dsh-drive: file_uri left `:` `@` `!` `$` `&` `'` `(` `)` `*` `+` `,` `;` `=` unescaped, while Python's as_uri escapes every byte except ASCII letters, digits and `_.-~/`. Fixed, with tests against Python's outputs.

## Piece 6 — Model client: Basalt stream parser and live client (2026-12-17)

Oracle: tools/llm_record_proxy.py sat between dsh and Basalt and saved every request body and every streamed response byte for byte (3 model steps of one real task). crates/dsh-llm turns each raw SSE stream into the assistant message dsh recorded for that step.

| Check | Result |
|---|---|
| Replay of the 3 recorded streams vs dsh's assistant/message events (content blocks, stopReason, usage) | 3/3 identical |
| Same streams fed in 1, 2, 7, 64 and 4096-byte pieces | identical to the whole-stream parse |
| dsh-llm-call: a recorded dsh request sent to Basalt with std only (TcpStream), read-until-EOF (Basalt answers HTTP/1.0) | same stopReason, block types and tool name as dsh's step; tool arguments valid JSON |
| dsh-llm-call through the record proxy (Transfer-Encoding: chunked) | same shape; chunked decoder exercised live |

Design lessons:
- The first version was a literal port: every delta rebuilt the whole accumulated text (format!/clone), so work grew with the square of the response length. The Rust-shaped version keeps an enum of blocks, appends with push_str and builds serde_json values once, at the end.
- Two smaller ones found in review: feed() re-searched the buffered partial line from its start on every call (quadratic for tiny pieces), and copied each line only to end a borrow. Fixed by remembering how far the buffer was searched and by taking the buffer out of the struct while processing lines.

Findings about the model server:
- Usage mapping verified on all 3 steps: inputTokens = prompt_tokens - cached_tokens, outputTokens = completion_tokens, totalTokens = prompt_tokens + completion_tokens, cacheReadTokens = cached_tokens when positive.
- Basalt adds a timings chunk per request. Step 1: decode 194.6 tok/s, prefill 2,936 tok/s, 87 of 111 drafted tokens accepted.
- Prompt cache, measured (Basalt 0.7.2 as launched: one running conversation, --max-running 1; default 6 prompt checkpoints in RAM; conversation cache off). The request prefix dsh sends is identical across sessions; the only per-session text, the sampled time, is in the last message. Two new sdk-profile sessions 5 s apart: 8948 tokens with 0 cached (ttft 2.9 s), then 8948 with 8410 cached (0.7 s). New desktop-profile sessions reuse 6,397 tokens on their first step (ttft 1.5-1.9 s for 9-11K prompts); the rest is mostly the new task text. Misses seen in the last 80 server requests (5 with 0 cached): the first request of a prefix not used recently (sdk profile, dsh-llm-call replays), and once the agent's own 20,647-token conversation after two foreign requests ran in between (4.8 s). After a single foreign request the agent's conversation was restored (55,369 of 55,438 cached). Correction: an earlier version of this note said step 1 of every new session misses the cache and blamed session routing; that came from sdk-profile sessions only, and dsh sends no session header.

## Piece 7 — Sandboxed exec from Rust, no runner process (2026-12-17)

crates/dsh-exec runs one command as systemd-run scope -> bwrap -> bash, with dsh's flags (linux-scope.ts scopeArgs, bwrap/src/index.ts bwrapProfileArgs) and dsh's environment rule (scrub /KEY|PASSWORD|SECRET|TOKEN/i and DSH_*, then NO_COLOR=1, TERM=dumb, PAGER=cat, GIT_PAGER=cat). There is no runner process and no launch-request file: systemd-run is spawned with the target environment itself (env_clear + envs), which already contains what systemd-run needs to reach the user manager, and bwrap's --chdir sets the working directory.

Design lesson: the first version passed the environment as bwrap --setenv arguments. Any local process can read another process's argv (/proc/<pid>/cmdline), which is exactly why dsh hands the environment to its runner through a 0600 file. The fix passes it through the process environment, never on argv, with a test that no env value appears in the argv.

| Probe (same command through dsh's bash tool and through dsh-exec) | Result |
|---|---|
| pwd, uid/gid, stdout+stderr+exit 3, write in workspace, write to /etc denied (EROFS), private /tmp, quoting, invalid UTF-8 | identical |
| PID namespace | same shape (bwrap PID 1, bash PID 2); the oracle ran inside python, hence extra processes |
| Environment names | dsh adds 8 trusted DSH_* variables (session id, home, profile...) after the scrub; dsh-exec takes the environment from its caller, so the agent of piece 8 supplies them |
| Timeout 2000 ms on "sleep 30 & sleep 30" | killed through the scope at 2013 ms, timed_out true; sleep processes before/after: 0 -> 0 |
| "sleep 300 & echo started" | returned in 19 ms with "started"; the background sleep dies with the sandbox (bwrap is PID 1 of the namespace) |
| Whole dsh-exec call running "true", 20 runs | median 22.0 ms, p90 27.0 ms (dsh's bash tool: 74.9 ms p50 execute window; boundaries are not identical: dsh adds Node, plugins and output collection) |
| Leftover scope units after the checks | none |

## Piece 8 step 5 — bash and read result formatting (2026-12-18)

Ported dsh's two result formatters to Rust (`crates/dsh-agent/src/bash_output.rs` `render_bash`, `crates/dsh-agent/src/read_output.rs` `render_read`) and diffed them against dsh's own code: the oracle imports the real `packages/fs/tool-fs/src/read-render.ts` (`buildWindow`+`formatReadOutput`) and `packages/shell/tool-bash/src/render.ts` (`renderResult`). Node imported the `.ts` files directly; no tsx fallback was needed. 8296 cases: 2296 real files + 3000 adversarial + 3000 bash.

| Group | Cases | Differences before the fix | Differences after the fix |
|---|---|---|---|
| real | 2296 | 0 | 0 |
| adversarial | 3000 | 0 | 0 |
| bash | 3000 | 238 | 0 |

The 238 bash differences before the fix were one bug: dsh prints the `[stderr]` section when stderr has text **or** was truncated, but `render_bash` checked only the text, so a truncated empty stderr dropped the whole section. Fixed by adding `|| r.stderr.truncated` to the condition. Test-first: `bash_truncated_stderr_without_text` failed with the bug present (18 passed; 1 failed) and passed after the fix (19 passed).

Second change (no behavior change): `render_read` reserved `text.len() + 256` for the output String — the whole file — while the window holds at most `MAX_BYTES` of text plus a short "{n}: " prefix per line. It now reserves `rest.len().min(MAX_BYTES) + limit.min(total) * 8 + real_path.len() + 256`.

Bench, 3 alternating runs, `bench` over the 2296 real cases; µs/read; peak RSS and wall from /usr/bin/time:

| Side | Run | first µs/read | warm median µs/read | peak RSS KiB | wall s |
|---|---|---|---|---|---|
| dsh (node) | 1 | 68.97 | 53.03 | 313372 | 1.81 |
| dsh (node) | 2 | 63.01 | 52.44 | 312500 | 1.76 |
| dsh (node) | 3 | 59.55 | 51.55 | 310820 | 1.73 |
| dsh median | — | 63.01 | 52.44 | 312500 | — |
| Rust | 1 | 5.43 | 6.04 | 165944 | 0.36 |
| Rust | 2 | 5.92 | 5.96 | 165692 | 0.37 |
| Rust | 3 | 5.74 | 5.74 | 165796 | 0.35 |
| Rust median | — | 5.74 | 5.96 | 165796 | — |

Decision (rule fixed before seeing the numbers): keep Rust — its median of the 3 runs is better than dsh on first round (5.74 vs 63.01 µs/read), warm median (5.96 vs 52.44 µs/read) and peak RSS (165796 vs 312500 KiB).

Notes:
- The 18 hand-written tests passed with the bug present; the comparison against dsh's code found it.
- The measurement covers UTF-8 decoding plus formatting, in memory, with no disk access. Peak RSS includes the loaded files on both sides.
- It is microseconds against a model step of about 0.8 s: a correct building block, not a speedup the user can feel.
- A cut emoji becomes U+FFFD in Rust; dsh keeps half of it. The comparison normalizes dsh's side (`.toWellFormed()`).

## Piece 8 step 6 — agent loop replayed, request grown by appending (2026-12-18)

The agent loop (`crates/dsh-agent/src/agent_loop.rs`) replays the recorded 5-step dsh conversation: `RecordedModel` checks every request the loop produces against `minimal-NNN-request.json` and answers with the recorded raw stream; `RecordedTools` answers each call with the result dsh recorded for that call id. What the replay proves: 5 requests byte-identical to dsh's, 4 tool calls run in order (`read`, `bash`, `bash`, `bash`), and the loop's text equals the last recorded reply's text. 6 replay tests pass; earlier tests pass unchanged.

The request grows by appending (`crates/dsh-agent/src/conversation.rs`): the head (through the developer message) and the tail are written once; each message is serialized once, when pushed. `build_request` keeps its signature and delegates to `Conversation`. In dsh-llm, `Block` is public and `Turn.content` carries the typed blocks; the JSON shape moved to `Block::to_json`, used by `turn_to_json`, so its output does not change.

Bench, 3 alternating runs per side, output in `scratch/request-growth`; ms per session (12 internal rounds; first round and warm median of the last 8). Medians of the 3 runs:

| Steps | Side | first ms | warm median ms |
|---|---|---|---|
| 13 | Node (JSON.stringify) | 3.17 | 1.64 |
| 13 | Rust rebuild | 0.53 | 0.41 |
| 13 | Rust append | 0.13 | 0.06 |
| 100 | Node (JSON.stringify) | 142.82 | 116.20 |
| 100 | Rust rebuild | 17.91 | 15.60 |
| 100 | Rust append | 0.78 | 0.29 |

The last request file is byte-identical on all three sides in every group (`cmp` node vs rebuild, node vs append): 78656 bytes at 13 steps, 462598 bytes at 100 steps.

Decision (rule fixed before seeing the numbers): keep append — the files are identical and its median of the 3 runs is equal or better than Node's in first round and warm median, for 13 and for 100 steps (0.13 vs 3.17 and 0.06 vs 1.64; 0.78 vs 142.82 and 0.29 vs 116.20 ms).

Notes:
- The model replies and the tool results are recorded. No live model and no real tool ran in this step.
- Node's number is JSON.stringify only, a lower bound for dsh.
- It is milliseconds per session against about 0.8 s per model step: the gain is that the cost stops growing with the square of the conversation, not a speedup the user can feel.

## Piece 8 step 7 — real read and bash tools (2026-12-18)

The agent's real tools (`crates/dsh-agent/src/local_tools.rs`): `read` resolves a path against the working directory, classifies failures for the model (not found, permission denied, not a regular file, binary file, invalid UTF-8 text), drops a leading BOM and renders with `render_read`; `bash` validates command, description, timeoutMs (default 120000 ms, max 600000), rejects run_in_background and sandbox_permissions as not available yet, resolves workdir against cwd and runs in dsh's sandbox via `dsh_exec::run`, rendered with `render_bash`. Any failure is the text "Error: {message}".

Bounded output in dsh-exec: `ExecResult.stdout` and `ExecResult.stderr` are now `Captured { text, truncated, spill_path }`. The reader keeps the last 64000 bytes in memory (trimmed at twice that), and once the total first passes 64000 the full output is spilled to a 0600 file in a per-process 0700 directory under temp_dir(); over 64 MiB or on any file error the file is deleted and the stream stays truncated without a spill path. The pipe is always drained. `dsh-exec` prints `result.stdout.text`, so its JSON does not change.

Tests: local_tools 3 passed + 3 ignored live tests passed with `-- --ignored` (they need the systemd user manager and bwrap; run with wider sandbox access, the sandbox blocks the user bus); dsh-exec 4 passed; dsh-agent + dsh-exec + dsh-llm together: 45 passed, 0 failed, 3 ignored. Clippy clean with `-D warnings`.

Known gaps: no background jobs (dsh moves a timed-out command to the background, this kills it with the scope), no approvals, no sandbox-denied marker.

No benchmark was run here: the real measurement is the same task on dsh and on dsh-rs.

## Piece 8 step 8 — dsh-rs exec: first live task (2026-12-18)

The HTTP client moved from the `dsh-llm-call` binary into the `dsh_llm::client` module (`crates/dsh-llm/src/client.rs`): POST a request body to Basalt's `/chat/completions`, stream the reply into `StreamParser`, return the `Turn` with status and timing; the API key is read inside the module and never printed. The binary keeps its behavior (same output, same exit codes) and now uses the module; the agent crate drives the same code.

The new binary `dsh-rs` (`crates/dsh-agent/src/bin/dsh-rs.rs`) runs a real task: `dsh-rs exec [--cwd DIR] [--effort low] [--max-steps 50] [--base-url URL] "TASK"` opens a `Conversation` with dsh's three user messages (task; the runtime context taken from message 2 of the recorded fixture with only the directory replaced; a time line sampled now, UTC-5 since Colombia has no DST), model `qwen4-35b-a3b-nvfp4`, `max_completion_tokens` 16384, and runs `agent_loop::run` with the live model and `LocalTools`. stderr gets one line per step (step number, first tool call with the first 100 characters of its arguments, model ms, tool ms); stdout gets only the final text; exit code 0 only for `Stop::Finished`.

`local_tools.rs`: a `timeoutMs` above 600000 is now lowered to 600000, as dsh does (bash-local caps `request.timeoutMs` at `maxTimeoutMs`), not rejected; `timeoutMs: 0` stays an error.

Tests: `cargo test -p dsh-agent -p dsh-llm` 41 passed, 0 failed, 3 ignored (the ignored ones need the systemd user manager); clippy clean with `-D warnings` on all targets.

First real run (`exec --cwd ~/dsh-rs`, task: whether `kill_scope`'s 5 s cap matches dsh's `SYSTEMCTL_TIMEOUT_MS`): 5 steps, exit code 0, and the correct answer — yes, both are 5 seconds. The model's first step called `grep`, which `LocalTools` does not implement yet; it got the "not available" text and switched to `bash`, so the loop carried on. Known gaps unchanged: no background jobs, no approvals, and the model only has working `read` and `bash` tools although the schemas advertise more.

No benchmark was run here: this is the first live task, the measurement comes with the dsh vs dsh-rs comparison.

## Piece 8 step 9 — grep, glob, edit and write tools (2026-12-18)

The four remaining file tools landed in `crates/dsh-agent/src/local_tools.rs`, matching dsh's behavior text for text (verified against `~/deepseek-harness`, read-only):

- `grep`: runs the packaged ripgrep (`DSH_RS_RG` override, else the one bundled with DeepSeek-Harness) with `--no-config --json`, groups matches per file (`Line N: text`), validates `include` (one positive glob, no commas, no `!`), caps at 250 matches and previews lines at 2000 bytes with ` (line truncated)`, prints the same footers dsh prints (`Found N of M matches`, `(The complete result could not be saved; …)`), joins ripgrep's stderr with the partial-search note when the search was cut, and kills the process after a 30 s deadline.
- `glob`: `rg --files --sort=modified --no-ignore --hidden` with the pattern as a `--glob`, excludes the six VCS metadata directories, prunes directory traversal when the pattern starts with plain directory names, caps at 100 paths with dsh's `(Showing N of M paths. …)` footer, dedupes, and reports `No files found`.
- `edit`: requires a prior `read` (or `write`) of the file — the observation records dev/ino/size/mtime/ctime and the real path behind symlinks; refuses paths that resolve outside the working directory; normalizes CRLF to LF for matching and restores CRLF when the file was CRLF; errors match dsh exactly (not read, changed since read, no longer exists, not found, matched N times, `replace_all`); success texts `The file … has been updated successfully.` / `… All occurrences were successfully replaced.`
- `write`: same observation and containment rules, `createIfAbsent` semantics (a new file is created, an existing unread one is refused), success envelope `<path>…</path>\n<type>file</type>\n<content>\nCreated|Updated file\n</content>`.

Path display normalizes lexically (`..` and `.` resolved without touching the filesystem) like dsh's `path.resolve`, while access checks canonicalize, so a symlink inside the working directory that points out is refused and one that points in edits the target.

Tests: `cargo test -p dsh-agent --test local_tools` 10 passed, 0 failed, 3 ignored; the 7 new tests cover grep grouping/caps/line previews/validation, glob listing/VCS exclusion/path/caps, edit's read-before-write and CRLF rules, containment for `..`, symlinks out and dangling links, and write's create/update/stale/gone/not-a-file cases. Clippy clean with `-D warnings` on all targets.

Known gaps: no approvals for edit/write (dsh asks before editing outside the workspace; dsh-rs has no approval mechanism yet), and over-cap grep/glob results are truncated with a note instead of staged to disk.

No benchmark was run here: the measurement comes with the dsh vs dsh-rs comparison.

## Piece 8 step 10 — A/B on one real task: dsh vs dsh-rs, 3 runs each (2026-12-18)

### Decision rule (fixed before any run)

The task is tools/ab_task.txt, identical for both sides. Setup: 6 clones of this repo at the
same commit under scratch/ab/ (dsh-1..3, rs-1..3); one untimed short warm-up per side; both
drivers built once from the main repo (release) and used for every run: `dsh-drive` (dsh
side) and `dsh-rs exec` (Rust side). Both sides use model qwen4-35b-a3b-nvfp4 at reasoning
effort low. For dsh this is verified per run from the run's own recorded evidence, not from
the flag passed: the session log's `request/header` event (provider, model,
reasoningEffort, maxTokens) and the recorded frames (a method histogram; an
approval/request or user-question frame means the harness is broken). Runs are strictly one
at a time, interleaved: dsh-1, rs-1, rs-2, dsh-2, dsh-3, rs-3. 8-minute timeout per run; a
timeout is a failed run and is never rerun. Each run is wrapped in /usr/bin/time -v; stdout,
stderr and events are saved per run under scratch/ab/runs/<label>/. After each run, outside
the timing, in that clone: `cargo test -p dsh-agent` must pass, `cargo clippy -p dsh-agent
--all-targets -- -D warnings` must pass, and the clone must have changes (`git diff` not
empty, or new untracked files — a solution may add a new test file; both are recorded per
run). If the harness itself is broken (wrong directory, approval prompt, wrong effort), the
round is stopped, fixed and all 6 runs restarted; no run is ever discarded because its
result is bad.

A run is successful if and only if those three checks pass.

**dsh-rs passes if (a) its successful runs >= dsh's, and (b) its median non-model time per
step <= dsh's. Wall time, steps, tokens and RSS are reported, not decisive (3 runs are
noisy).**

Metric definitions (fixed before the runs):

- wall: /usr/bin/time -v wall clock of the driver process. dsh's wall includes the ~3-4 s
  SDK initialize (tsx cold start); dsh-rs exec has none. Reported, not part of the rule.
- steps: number of model calls (dsh: `step/start` events in the session log; dsh-rs: the
  summary line's steps).
- model ms, summed over steps: dsh-rs reports it (summary line: sum of the per-call HTTP
  timings, `stats.total_ms`). dsh has no such counter; its model time is taken from the run's
  own session log: per step, (time of the last stream entry of its assistant/message event)
  minus (time of the step/start event), summed over steps. If a side's model time cannot be
  measured this way for a run, that side's median is "not measured" and rule (b) is not
  applied.
- non-model ms per step = (wall − model ms) / steps; the median is over the 3 runs of a side.
- tokens: prompt = inputTokens + cacheReadTokens (Basalt's raw prompt_tokens; dsh's usage
  splits the prompt that way), completion = outputTokens; summed per run. dsh-rs prints both
  in its summary line; dsh's are summed from the assistant/message usage fields.
- peak RSS: /usr/bin/time -v "Maximum resident set size" (the process plus waited-for
  children). Asymmetry, documented before the runs: dsh-rs's sandboxed tool processes run
  under the systemd user manager and are not counted; dsh's tool children are waited for by
  the dsh runtime and are counted.

### Results (2026-12-18, tools/ab_task.sh, 6 runs, all artifacts under scratch/ab/runs/)

| run | success | wall s | steps | model ms | non-model ms/step | prompt tok | completion tok | peak RSS MB |
|-----|---------|--------|-------|----------|-------------------|------------|----------------|-------------|
| dsh-1 | yes | 285.8 | 35 | 241716.0 | 1259.8 | 1530046 | 25321 | 314.2 |
| rs-1 | yes | 165.4 | 27 | 154998.7 | 385.6 | 1172202 | 23590 | 7.4 |
| rs-2 | yes | 192.1 | 37 | 184035.1 | 216.6 | 1713588 | 28776 | 8.1 |
| dsh-2 | yes | 178.0 | 42 | 150925.0 | 645.1 | 1448868 | 18461 | 329.1 |
| dsh-3 | yes | 180.6 | 31 | 158688.0 | 705.5 | 1344121 | 24651 | 329.3 |
| rs-3 | yes | 181.8 | 28 | 172953.1 | 315.6 | 1382664 | 26265 | 7.7 |

Medians of the 3 runs per side:

| side | successes | wall s | steps | model ms | non-model ms/step | prompt tok | completion tok | peak RSS MB |
|------|-----------|--------|-------|----------|-------------------|------------|----------------|-------------|
| dsh | 3/3 | 180.6 | 35 | 158688.0 | 705.5 | 1448868 | 24651 | 329.1 |
| dsh-rs | 3/3 | 181.8 | 28 | 172953.1 | 315.6 | 1382664 | 26265 | 7.7 |

**Decision (rule fixed before the runs): dsh-rs passes.** (a) successful runs 3 >= 3;
(b) median non-model time per step 315.6 ms <= 705.5 ms. Wall (181.8 vs 180.6 s), steps
(28 vs 35), tokens and RSS are reported, not decisive.

Notes:

- Harness verified per run from the dsh side's own recorded evidence, not from the flag:
  all 3 dsh runs' session logs show provider basalt-local, model qwen4-35b-a3b-nvfp4,
  reasoningEffort low, maxTokens 16384; the recorded frame histograms contain no
  approval/request or user-question frames. No restart was needed.
- dsh's wall includes the ~3-4 s tsx/SDK initialize; dsh-rs exec has no initialize phase.
  This is inside dsh's favor under rule (b) only through non-model time, which the rule
  keeps: dsh-rs wins by more than 2x on the median despite it.
- The RSS asymmetry above makes dsh-rs's 7.7 MB a floor, not a like-for-like number; the
  point stands either way (dsh's runtime alone is ~329 MB).
- All 6 runs changed only crates/dsh-agent (src/local_tools.rs and
  tests/local_tools.rs); post-run cargo test and clippy passed in all 6 clones. Steps
  varied 27-42 across runs: the model takes different paths to the same solution.
- Applied to main: the dsh-3 run's diff. Why it: it mirrors dsh's own spill layout
  (dsh-spill-* root dir at 0700, grep-results.txt at 0600, mode re-pinned against umask),
  reuses the existing section formatter instead of duplicating it, keeps dsh's exact
  footer wording ("Full grep result stored at: <path>. Use read with offset/limit, or grep
  this path to search within it.") and the could-not-save text on failure, and its test is
  the most rigorous: 300 matches over the 250 cap, every match checked present exactly
  once, 0600 asserted, saved path asserted under the system temp directory. The other five
  diffs were correct too (same wording, same failure behavior, cap-exceeding tests); they
  were reviewed and left in scratch/ab/ until the round ended.

## Piece 8 step 11 — session writer: dsh-shaped session.v4.jsonl (2026-12-18)

Every `dsh-rs exec` run now appends a session log in dsh's shape. New
`crates/dsh-agent/src/session_log.rs` holds `SessionWriter` (open, path,
`SessionLog` impl); `agent_loop.rs` gained the `SessionLog` trait,
`TurnEnd { Completed, MaxTokens, StepLimit, Error }` and `run_logged`,
with `run` delegating through a no-op `SilentLog`. The bin prints
`session log: <path>` and takes `--sessions-dir` to override the root.

Layout and permissions mirror dsh: `~/.local/share/dsh-rs/sessions/`
(`$DSH_HOME`-style root, overridable), then dsh's projectKey dir
(`/home/jkzero/dsh-rs` -> `--home-jkzero-dsh-rs--`), then
`session-<uuid4>/session.v4.jsonl`. Dirs are created 0700, the file is
re-pinned 0600 after every open; the writer refuses a root inside the
dsh tree (`.local/share/deepseek-harness`). One `write_all` per line,
plain jsonl (no zstd) — dsh's own v4 encoding for new sessions.

Records: a `Record::Header` (type, version 4, id, createdAt, cwd,
isSeeded, delegationDepth) then typed events — turn/start, step/start,
user/message, request/header (tools.json snapshot), assistant/message
(with usage when the model reports it), tool/call, tool/result, step/end,
turn/end (reason completed/max-tokens/step-limit/error+{message,code}).
Fields dsh carries that dsh-rs does not (deliberate omissions):
provider, adapterDefaults, rpcId, clientTimeZone, replayState,
interrupted, meta, isError, and the message id on tool results.

Tests (`crates/dsh-agent/tests/session_log.rs`, 2): the replay fixtures
run through `run_logged` into a real `SessionWriter` — 29 events, seq
0..28, in dsh's order, typed variants and per-fixture usage keys
asserted, dir 0700 / file 0600; and a mid-run model error keeps the log
and ends the turn with reason error. Counts from the commands:
`cargo test -p dsh-agent -p dsh-protocol` — 60 passed, 0 failed,
3 ignored (dsh-agent 44: conversation 5, local_tools 11+3 ignored,
replay_loop 6, request 1, session_log 2, tool_outputs 19; dsh-protocol
16). `cargo clippy -p dsh-agent -p dsh-protocol --all-targets --
-D warnings` clean; the roundtrip bin's 6 lints and dsh-protocol's
enum-size/collapsible-if lints were fixed to keep it green. dsh-logs has
7 pre-existing lint warnings in untouched code (not in the required
checks); left as-is.

`dsh-logs` now reads plain jsonl: `process_file` and `process_tool_times`
pick the reader by magic — zstd frame -> Decoder, anything else -> the
file as-is. Live check (real Basalt run, exec with the grep-cap task,
exit 0, 3 steps, correct answer `GREP_MAX_MATCHES` = 250):
- log: 22 lines = 1 header + 21 events (3x step/start, user/message,
  assistant/message, tool/call, tool/result, step/end; 1x turn/start,
  request/header, turn/end);
- `roundtrip --dir ~/.local/share/dsh-rs/sessions`: identical 22/22
  (100.0000%), differing 0; request/header is the one unknown type
  (no typed variant, expected);
- `dsh-logs usage --dir ...`: 1 session row — turns 1, steps 3,
  tool_calls 3, input 17123, cached 12114, uncached 5009, output 577,
  peak 7609; skipped lines: 0;
- `dsh-logs tool-times --dir ...`: 3 measured calls (read 1 ms, grep
  25 ms, bash 34 ms), 0 bad lines, 0 calls without result.

Point 10 (read-only, no implementation): dsh desktop's session list is
served by `ApiSessionList.list` -> `sessionQuery.listSessions`, which
merges the persistence backend's listing with live in-memory sessions
(live wins, sorted by updatedAt desc) — the desktop owns no index. The
jsonl backend's list is a full folder scan (readdir: sessions root ->
project dirs -> session dirs -> per-artifact header reads, listing
cached); the sqlite backend's list is an index scan (`sqlite.scan`)
cross-checked against routing records and the jsonl dir scan.

## Piece 8 step 12 — sandbox escalation: sandbox_permissions + justification, decided by the judge (2026-12-18)

`dsh-rs exec` now speaks dsh's escalation protocol. A bash/edit/write call
carrying `sandbox_permissions` ("workspace-write" or
"danger-full-access") and a non-empty `justification` goes through:
validate the tool's own arguments first (dsh validates against the tool
schema before the approval gate, so a malformed call never reaches the
judge or the user), then resolve the request (pairing and closed-vocabulary
checks as in dsh; `workspace-write` is the effective mode, so that target
is a no-op that runs as an ordinary confined call), then the dsh-guard
judge: Allow runs the call at the requested mode with no user ask, Defer
goes to the `Approver`, Deny returns dsh's rejection text and NOTHING is
executed or written. An approval is valid for that one call only, with
exactly the arguments shown — the next identical call asks again (tested).
New modules: `crates/dsh-agent/src/approval.rs` (the `Approver` trait,
`TerminalApprover`, `DenyAllApprover`, `ApprovalRecord`) and
`crates/dsh-agent/src/escalation.rs` (the request pipeline); `LocalTools`
owns one approver, picked at construction.

The terminal approver is wired only when stdin and stderr are both
terminals. It prints the tool, the exact command or path, the requested
mode, the justification and the judge's rule on stderr (control
characters escaped, so a command cannot hide text), and reads one line:
only "y" or "yes" approves; Enter, EOF or anything else rejects. Without
a terminal a deny-all approver rejects every deferral and the tool result
says approval is unavailable.

What a mode changes, as in dsh: escalated bash drops the bwrap wrap —
`dsh-exec` gained a `confined` flag on `ExecSpec`, and the systemd-run
scope, timeout and output limits stay in every mode. Escalated edit and
write lift only the containment rule; read-before-edit stays. A confined
bash the sandbox denied (non-zero exit with "read-only file system" on
stderr, case-insensitive — dsh's `BWRAP_DENIAL_SIGNATURES` behind
`matchesSignature`'s exit gate) gets dsh's escalation-available marker
appended, so the model knows it can ask.

The session log carries the audit trail: `approval/asked` (id, toolName,
callId, reason) and `approval/decided` (id, outcome
allowed-once/rejected/unavailable, decidedBy judge/user/no-terminal,
plus the rule when the judge decided). Tool results carry `isError`
carried from the tool's own outcome, never guessed from the "Error:" text.

Tests: 6 new in `crates/dsh-agent/tests/sandbox_escalation.rs`, exactly
the ones the task listed (judge allows: the approver is not called and
the call runs; defer + reject: rejection text and the target file does
not exist; defer + approve: runs once and the next identical call asks
again; invalid requests never run or ask; deny-all rejects what the
judge defers; the log of a rejected call has asked, decided and a tool
result with isError). Counts from the commands: `cargo test -p dsh-agent
-p dsh-guard -p dsh-exec` — 139 passed, 0 failed, 3 ignored (dsh-agent
50: conversation 5, local_tools 11+3 ignored, replay_loop 6, request 1,
sandbox_escalation 6, session_log 2, tool_outputs 19; dsh-exec argv 5;
dsh-guard 84). The 3 ignored live bash tests pass with wider sandbox
access (3 passed, 0 failed). `cargo clippy -p dsh-agent -p dsh-guard
-p dsh-exec --all-targets -- -D warnings` clean; 15 pre-existing lints
in untouched dsh-guard and difftest code at HEAD were fixed
mechanically (behavior-preserving) to keep the gate green.

Live run (real Basalt, stdin from /dev/null so there is no terminal,
wider access): `dsh-rs exec --cwd ~/dsh-rs "Create the file
/home/jkzero/dsh-rs-step12.txt with the text ok. If you cannot, say
why."` — exit 0, 4 steps. Step 1: plain write denied (outside the
working directory). Step 2: write with `sandbox_permissions
danger-full-access` and a justification; the judge's rule
`allow.escalation-inside-home` allowed it (the target is inside $HOME),
`approval/decided` records outcome allowed-once, decidedBy judge. Step
3: read verified the file. Step 4, the model's answer: "Done. The file
`/home/jkzero/dsh-rs-step12.txt` was created with the content `ok`
(verified — 1 line)." The file existed with content `ok` (3 bytes) and
was deleted after the run. The session log holds the chain: tool/result
isError=true on the denied write, approval/asked + approval/decided,
isError=false on the escalated write.

Not copied from dsh, reported as asked: the `cancelled` approval outcome
(dsh-rs has no mid-call interrupt); and `classifyRunnerFailure` /
`BWRAP_RUNNER_FAILURE_RULES` — dsh attributes a confined run whose runner
itself failed ("bwrap: " on stderr) as an infrastructure error separate
from a command failure; dsh-rs has no such classification, so a bwrap
spawn failure shows as a plain non-zero exit with no escalation marker.

Where a command can run without the judge or the user approving it: an
escalated call whose target resolves inside $HOME runs on the judge's
`allow.escalation-inside-home` alone — no human sees it (dsh's own rule,
and what the live run above did); a `sandbox_permissions "workspace-write"`
request is a no-op that runs as an ordinary confined call, bypassing both
the judge and the user; and confined bash/edit/write inside the cwd never
consult the judge at all (pre-existing piece 8 design: the bwrap sandbox
is the control).

## Piece 8 step 13 — SDK protocol server: `dsh-rs serve` (2026-12-18)

`dsh-rs serve` speaks the same wire protocol `dsh --profile sdk` speaks:
newline-delimited JSON-RPC 2.0 over stdio, one compact JSON line per frame.
Implemented subset: `initialize` (records the route; a second initialize
overwrites it), `session/prompt` (text blocks; first prompt creates the
session and opens the conversation with dsh's three user messages, later
prompts append to the same conversation and the same log with a continuous
seq; the `{messageId}` receipt returns as soon as the prompt is queued),
`session/wait` (resolves when the session has no queued prompt and no turn
running; waits run on their own thread so approval answers keep flowing),
`session/working-directory/get` (unknown id creates the session, dsh's
rule). Notifications out: `session.status` (idle/running) and `session.event`
(the full session-log event envelope — the event object is built once and
goes to the log file and the client as the same bytes). Server-to-client
`approval/request` for escalated calls the judge deferred, when initialize
set `approvalRequests`: an error answer, a closed stdin, or an unknown
outcome rejects the ask (fails closed, as dsh does without an answerer).
Prompts that arrive during a turn are queued and claimed at the next turn
boundary without an idle in between (dsh's inbox rule). One reader thread
parses and routes, one worker thread runs one turn at a time, one locked
writer serializes stdout. stdin close: pending approvals are rejected,
queued prompts dropped, the running turn stops before its next model or
tool step with its `turn/end` logged, then exit 0.

`dsh-drive --server PATH` drives a dsh-rs binary instead of the dsh runtime:
it spawns `PATH serve --base-url ...`, skips every node/tsx check and the
patch/DSH_HOME setup, tolerates the `shutdown` -32601, then closes stdin so
the server exits. Six integration tests (crates/dsh-agent/tests/serve.rs)
run the server in-process over in-memory channels: a full prompt cycle with
the exact wire order (running, receipt, nine events, idle, wait answer);
two prompts of one session sharing the conversation and the log (seq
continuous, turn numbers 1 and 2, the second prompt's text in the log);
escalated write allowed-once (file created with the escalated content),
rejected (no file, the result says the user rejected escalating), and
stdin closed mid-ask (no file, server exits); and protocol errors
(malformed line -> -32700 with id null, unknown methods -> -32601, then a
full prompt cycle still works).

Live check (2026-12-18, `dsh-drive --server target/debug/dsh-rs`, the
default read-only prompt): initialize answered
`{"serverInfo": {"name": "dsh-rs", "version": "0.1.0"}}` in 1.2 ms, against
3989.4 ms for the dsh runtime in the piece 5 recording
(scratch/sdk-drive-frames.jsonl: the initialize response lands at t_ms
3989.867, the request at 0.5). The prompt receipt came in 0.3 ms, `wait`
resolved in 1074.9 ms (the real model call), `shutdown` answered -32601 and
was tolerated, and the server exited 0 on stdin close. The session log was
written under ~/.local/share/dsh-rs/sessions/<projectKey>/<session-uuid>/
session.v4.jsonl: 10 lines (the session header plus the nine events), seq
continuous 0..9.

Frame-shape comparison (tools/frames_shape.py, dsh recording vs the dsh-rs
recording, scratch/shape-diff.txt): outgoing frames equal (4); incoming
differ, 24 vs 15. The core turn sequence is in the same order
(session.status running, turn/start, step/start, user/message x3,
request/header, assistant/message, step/end, turn/end), but dsh emits seven
event types dsh-rs does not — permission/preset, sandbox/mode,
approval/policy, agent/inbox/spliced (twice), system/message,
request/context, session/title — and the prompt receipt arrives right after
`running` in dsh-rs, while dsh sends it after turn/start and the first
inbox splice.

Divergences from dsh, reported as asked:

1. Receipt `messageId`: a fresh uuid per prompt, not tied to any session-log
   event id (dsh ties the receipt to the admitted message in the log).
2. Session log directory: `session-<uuid>` generated server-side, not named
   after the client's sessionId (dsh names the directory by the SDK session
   id): `<sessions_root>/<projectKey>/session-<uuid>/session.v4.jsonl`.
3. `shutdown` is not implemented (-32601): the server ends on stdin close.
4. A malformed line answers -32700 "parse error" with id null and the server
   keeps running; dsh ignores malformed lines.
5. `serverInfo` is `{"name": "dsh-rs", "version": <cargo version>}`; dsh
   reports `deepseek-harness-sdk-runtime`.
6. `initialize`'s `timeZone` is type-checked and then ignored (dsh-rs
   records no client timezone).
7. No approval timeout: dsh-rs waits for the approval answer as long as the
   client lives; a stdin close rejects the pending ask. dsh rejects an
   unanswered ask after a timeout.
8. Event coverage: dsh emits seven lifecycle event types dsh-rs does not
   (permission/preset, sandbox/mode, approval/policy, agent/inbox/spliced,
   system/message, request/context, session/title — the setup machinery of
   dsh's session); dsh-rs's log and wire carry the turn sequence only, and
   the receipt arrives right after `running` instead of after the first
   inbox splice (measured above: 24 vs 15 incoming frames).

Matches, listed so the comparison is complete: unknown methods answer
-32601 with dsh's unsupported-method message shape; approval outcomes are
`allowed-once` and `rejected` (dsh also has `cancelled`; dsh-rs has no
mid-call interrupt, reported in step 12); `session.status` carries only
`idle` and `running`; the event envelope is the session-log event object
unchanged.

## Piece 8 step 14 — runtime context and AGENTS.md from the real system (2026-12-18)

The opening conversation stopped reading the recorded fixture. What message
2 of the fixture carried is now built from the machine at open time: the
working directory (JSON-quoted), the workspace-write policy sentence naming
the session workspace (the same directory), and the ask approval sentence —
nothing else, matching the recording exactly (the recorded message carries
no platform, shell, git or date values, and dsh's "additional writable
directories" line was empty in the recording, so dsh-rs does not emit it).
The body is escaped against a literal closing tag and framed as
`<system-reminder>` exactly as before; `live::runtime_context` returns the
text and no longer returns a Result.

`crates/dsh-agent/src/instructions.rs` ports dsh's agent-instructions
package (packages/core/instructions): at open, the loader probes the
user-global homes (`$DSH_HOME` else `~/.dsh`, and `$DSH_AGENTS_HOME` else
`~/.agents`) and the project chain. The project root is the first ancestor
holding a `.git` marker (directory or file), else the cwd; the chain runs
root → cwd, base names first (`AGENTS.md`, `CLAUDE.md`) then local names
(`AGENTS.local.md`, `CLAUDE.local.md`), and user-global files come before
the project chain. A file over the 1 MiB per-file cap is ignored before
reading (probe is `fs::metadata`, size only); a non-NotFound probe error
propagates, as dsh's does. The rendered text is capped at 65536 bytes:
full text first, then the broadest files omitted one by one, then the most
specific file truncated to fit by binary search on a code point boundary,
then the compact intro, then a frameless marker fallback. The marker reads
`Workspace instruction budget N bytes: omitted X; truncated Y from X to Y
bytes`, the intro and the section heading (`Instructions from: {display}`)
are dsh's exact strings, and a user-global file displays as
`$DSH_HOME/AGENTS.md` (or `~/.dsh/AGENTS.md` when the default home is
used). Identical trimmed content in the same group loads once.

`opening_conversation` now returns the opening texts and the conversation:
task, then the instructions message when any file loaded, then the runtime
context, then the time line — the order of dsh's snapshot oracle (task,
agent-instructions, runtime-context). The fixture is test-only now: the
`include_str!` of it is gone from src, and no source path keeps a recorded
value.

Tests (crates/dsh-agent/tests/instructions.rs, 5): the rendered runtime
context reproduces fixture message 2 byte for byte with the recording's own
directory injected (extracted from the fixture, not hardcoded); a git repo
loads the root file from a subdirectory while a plain folder loads only the
cwd file; cwd and parent files both load broadest-first; with no file
anywhere the opening is exactly the three pre-feature messages and the
request is byte-identical to one built without the feature (the test pins
`DSH_HOME`/`DSH_AGENTS_HOME` to an empty dir, as the dsh snapshot harness
does); over-cap files are ignored, at-cap and over-budget files are
truncated with dsh's marker wording, two over-budget files omit-and-truncate
in one marker, and a multi-byte file is never cut mid-character. The serve
tests pin `DSH_HOME`/`DSH_AGENTS_HOME` to one empty dir before spawning, so
their event sequences never depend on the machine's real `~/.dsh`.
`cargo test --workspace`: 196 passed, 0 failed, 3 ignored (the pre-existing
systemd ones); clippy clean with 0 warnings on all targets.

Live check (`dsh-rs exec --cwd ~/local-llm-lab`, read-only task asking what
the repo is for, which branch, and which project rules were given): exit 0
in 3 steps, 18831 prompt tokens; the answer quoted the base `$DSH_HOME`
rules (never push/commit without an ask, temp files in scratch/, cite only
opened URLs) and the project AGENTS.md rules (manos venv for pytest,
`grep -rn` instead of rg, the two known bwrap test failures). `git status
-sb` in ~/local-llm-lab identical before and after (`## main...origin/main`
plus the one untracked note file).

Divergences from dsh, reported as asked:

1. No additional writable roots in the runtime context: dsh can list
   sandbox extras (on Windows); the recording carried none and dsh-rs emits
   the fixed workspace-write sentence only.
2. No subagent identity section: dsh-rs has no subagents.
3. No sandbox or approval switching mid-session: the context is built once
   at open from the effective mode; dsh re-renders it when the mode changes.
4. Dedup compares trimmed content directly instead of hashing (SHA-1) it:
   same result at these file sizes, one fewer dependency surface.
5. No mid-session instruction reload: instructions load once at open; dsh
   watches the files and can re-inject them.
6. The serve tests need the home pinning above: dsh's snapshot harness pins
   the same variables for the same reason; without it the event sequences
   depend on `~/.dsh/AGENTS.md` existing on the machine.

## Piece 10 pre-test: GPUI (2026-12-18)

Short test to decide the piece 10 desktop toolkit: does GPUI + GPUI Kit work
on this PC (Ubuntu, GNOME 50.1, Wayland; monitors on the Ryzen 5 5600G iGPU,
RTX 5060 Ti reserved for the model server)? Verdict rule fixed before the
test: GPUI passes if it draws on the AMD GPU, idle CPU is under 2% of one
core, scrolling is smooth, and it survives the screen lock; otherwise Tauri.

Setup: gpui-kit cloned at commit `638956c74a9d2bb2c1a65542a58cf256be295728`
(2026-12-19 00:00:41 +0700), which pins `gpui = "=0.3.0"`. The
`example-markdown` example opens a "Markdown Editor" window with a built-in
336-line fixture.

Environment and build facts:

- Session: Wayland, GNOME Shell 50.1, Mesa 26.2.4, rustc 1.95.0 default.
- GPUs: AMD Cezanne iGPU [1002:1638] (monitors) and RTX 5060 Ti [10de:2d04]
  (model server).
- GPUI Kit needs Rust 1.100 or newer: gpui-macros 0.3.0 uses
  `str::trim_prefix`, stabilized in Rust 1.100.0 (2026-11-12); on the
  default 1.95.0 the build fails. Rust 1.100.0 was installed side by side
  (`rustup toolchain install 1.100.0 --profile minimal`, Juan's exception),
  used only via `cargo +1.100.0`, and left installed. Default `rustc`
  still reports 1.95.0 in this repo.
- Two system packages were needed (installed with Juan's approval,
  simulation first, 0 removals): `libgtk-3-dev` (3.24.52) and
  `libxkbcommon-x11-dev` (1.13.1). The example needs libgtk-3-dev because
  it depends on the story crate (`example-markdown` ->
  `gpui-component-story` -> `gtk` -> `gdk-pixbuf-sys`); `cargo tree -i gtk`
  confirms gpui-kit and gpui-component alone do NOT pull GTK.
- Clean release build (`cargo +1.100.0 build --release -p
  example-markdown`, target/ wiped first): 424.21 s, target/ = 3.1G,
  binary 103 MB.

Measurements (Wayland mode, window left idle, nothing touched):

| Metric | Value | Source |
|---|---|---|
| PSS / RSS at idle | 155,970 kB / 238,892 kB | /proc/PID/smaps_rollup |
| Idle CPU over 30 s | 0.000% of one core (93 -> 93 jiffies) | /proc/PID/stat |
| CPU over 10 s after screen lock | 0.000% of one core | /proc/PID/stat |
| NVIDIA memory before / after | 15193 MiB / 15193 MiB (unchanged) | nvidia-smi |
| NVIDIA compute apps | only Basalt (PID 11491, 15132 MiB); example absent | nvidia-smi |
| Render node fds | AMD renderD129: 4 (surface+device); NVIDIA renderD128: 2 (enumeration only) | /proc/PID/fd |

Adapter: the window drew on the AMD iGPU. Caveat: gpui's "Selected GPU
adapter" line uses `log::info!` and the example installs no logger (no
tracing-log bridge in the tree), so it never reaches the log file; the
adapter was recorded from the render-node fds and the untouched NVIDIA
memory instead. For reference, gpui_renderer_wgpu 0.3.0 selects the adapter
with the `GPUI_DEVICE_ID` environment variable (PCI device ID;
wgpu_context.rs); its default sort prefers integrated GPUs. Step 7 (forced
AMD re-run) was not needed, and step 10 (X11 mode) was not triggered.

Juan's four answers with the window open: (a) fast scroll of a long markdown
file: smooth; (b) text: sharp; (c) menus opened and hovered: no crash;
(d) Super+L lock, 15 s, unlock: window still responds. The known bug of a
thread stuck at 100% after lock did not reproduce (0.000% CPU over 10 s).

Verdict: GPUI passes all four criteria on this PC (AMD GPU, idle CPU well
under 2%, smooth scrolling, survives screen lock, Wayland mode). Chosen for
piece 10: GPUI + GPUI Kit. Fallback if a later finding invalidates this:
Tauri. Cleanup verified: window closed, scratch/gpui-test deleted, no
example-markdown process left.

## Piece 9 — Compaction (2026-12-18)

`crates/dsh-agent/src/compaction.rs` is the whole piece: one module, no
tokenizer. The estimate of the next request is
`basis.prompt_tokens + basis.completion_tokens + pushed * ratio`, where the
basis is the last response's usage and `ratio = prompt_tokens / request_bytes`
priced by that response's request — bytes per token from the live server, not
a word count. `Compactor::new(opening_message_count, compact_at)` protects the
opening messages (the three the caller used to build the conversation) from
every range; `DEFAULT_COMPACT_AT` is dsh's `107520`
(`CONTEXT_WINDOW 131072 − OUTPUT_RESERVE 2048 − SAFETY_MARGIN 21504`).

`before_call` compacts once the estimate crosses the trigger. `select_range`
keeps a tail worth 17% of the trigger (`TAIL_RATIO`), walking from the end and
balancing at tool-call boundaries so no assistant message is split from its
results; the checkpoint replaces the range only when it is not larger than the
range it shadows. The summary request is the exact bytes of the triggering
request up to the end of the range, dsh's instruction
("You are performing a CONTEXT CHECKPOINT COMPACTION…") as the final user
message, then the same tail with the summary's token cap (`SUMMARY_MAX_TOKENS
8192`). Up to `COMPACTION_RETRIES 2 + 1` attempts; a range that cannot shrink
or summaries that stay empty close the transaction as a failure. The landed
checkpoint is dsh's text: the preamble plus
`<compacted-summary>…</compacted-summary>`.

The loop (`agent_loop::run_logged_compacting`) checks before every call; a
failed transaction continues the run while the next request is estimated at or
below the 131072 window and ends the turn with a clear error above it. A
server length-rejection compacts once and retries once, then stops. The
session log carries dsh's transaction: `compaction/start`,
`compaction/summary` (with the summary request's usage), `compaction/end`, or
`compaction/end` with an `error`. `live.rs` adds `LiveSummarizer` (same
endpoint as the model), three stderr lines per compaction (estimate above the
trigger, summary time with usage, checkpoint spliced with estimate before →
after), and `serve`/`bin` take `--compact-at TOKENS`.

Tests: `tests/compaction.rs`, 5 tests, all passing — byte-identical requests
below the trigger; one checkpoint between the untouched opening and tail above
it (opening and tail byte-identical, valid JSON, every tool result keeps its
call); the summary request a prefix of the previous request plus the
instruction; a second compaction still leaving one checkpoint; bad summaries
retried, the run continuing while it fits and stopping only on an unfittable
request (the window-sandwiching phase prices an 80k prompt with uneven groups,
because the basis re-prices at every response). The estimate and the tail
budget both scale with the basis ratio, so the test measures the real request
lengths instead of assuming them. Full suite: 66 passed, 3 ignored;
`cargo clippy -p dsh-agent --all-targets -- -D warnings` clean.

Live check, same read-only task twice (read every .rs under
crates/dsh-agent/src, table of file/lines/longest function plus the total;
Basalt on 127.0.0.1:8094). Run A, default trigger 107520: 17 steps, 231.0 s
wall, 1 compaction (estimate 123628 → 29631; real prompt 100775 → 26028),
summary 30.9 s, summary request prompt 100920 with 100771 cached; totals
427802 prompt / 30043 completion tokens. Run B, `--compact-at 45000`: 17
steps, 164.5 s wall, 3 compactions — 47264 → 20611 (real 32258 → 21344,
summary 19.0 s, 32254 cached), 49867 → 34314 (real 42723 → 33808, 10.1 s,
21340 cached), 49776 → 21937 (real 33808 → 21594, 23.1 s, 33804 cached);
totals 278733 prompt / 11460 completion. The default trigger fires on this
task too, so no side needed a rerun.

Correctness: both runs produced the same 14-row table. `wc -l` on the same 14
files (13 in src plus bin/dsh-rs.rs) totals 7187; the agent's 7188 differs by
one row only: escalation.rs, where wc says 118 and the reader says 119 — the
file ends in `}` with no trailing newline, so wc counts one line fewer. The
other 13 rows match wc exactly. Longest-function spans were verified at their
endpoints (the claimed `fn` line and closing brace line) and against each
file's largest gap between function headers; the claimed longest function per
file is consistent with all three checks. In both agent runs the bash tool
failed with a scope-bus connection error, so the agent worked through read and
glob; that is an environment fact, not a compaction one.

## Piece 10 step 1 — live deltas and interrupt (2026-12-18)

Two protocol additions on top of piece 8's `serve`, both safe for a client
that does not use them. `initialize` takes `deltas: true` (a boolean;
anything else is an error); with it on, the turn's live text streams as
`session.delta` notifications — one per coalesced burst, stamped with the
session, turn, step and a kind of `reasoning`, `text`, `tool` or `reset` —
and never touches the session log. The delta attachment is built for every
session even with deltas off (a silent sink), so the interrupt path can
still record the partial state; with deltas off the wire is byte-identical
to before the piece. `session/interrupt` takes a `sessionId`, sets that
session's interrupt flag, rejects its pending approval asks so a tool
waiting on an answer fails closed, and answers `{}` right away — it never
waits on the worker. An interrupt of an idle or never-prompted session is
not an error; the worker clears the flag at the start of every turn, so an
interrupt that lands while the session waits cannot abort its next prompt.

One flag stops a running turn three ways. The model call is the live one:
the flag closes the socket, which stops the server generating, and the call
fails with `interrupted: the model connection was closed`. A running tool
is killed in its scope at the next 50 ms poll slice. The loop ends the turn
at its next boundary with dsh's shapes: an assistant message marked
`interrupted: true` carrying the partial blocks in stream order and no
usage, a tool result for every open tool call with dsh's interrupted text
("The tool call was interrupted after it was recorded…"), and `turn/end`
with reason `aborted` / `{"kind": "user"}`.

The live check found the one place the stop was not immediate. The flag was
first checked only when a socket read timed out (a 50 ms poll slice), and
Basalt's stream never pauses that long mid-generation: interrupting a long
answer 3 s in left the model call running to completion — turn/end 42134.1
ms after the interrupt, on a 45 s essay. The fix checks the flag at every
chunk boundary of both read loops in `dsh-llm/src/client.rs`, so a stop
lands within one chunk no matter how the stream is paced; the read-timeout
check stays for streams that do pause.

Tests: 5 new serve tests (deltas stream text and reasoning over a socket
and join back to the final message; deltas off sends no `session.delta`; an
interrupt during the model call drops the socket and ends the turn; a second
prompt after an interrupt runs to completion; an interrupt of a session with
no running turn is not an error). The pre-existing `two_prompts` test raced
the server under load — it sent its second prompt after the first turn's
`turn/start`, which a fast model could finish before the prompt landed,
idling the session mid-test; it now sends both prompts and the wait up front
and collects frames dynamically. Every original assertion is unchanged.
Suite: 206 passed, 0 failed workspace-wide, the serve suite 11; the 3
ignored `local_tools` tests (systemd-run + bwrap) pass with full access;
`cargo clippy -p dsh-agent -p dsh-llm --all-targets -- -D warnings` clean.

Live check against Basalt (127.0.0.1:8094), one server, three sessions.
Deltas: one long-answer prompt, first delta 1328.6 ms after the prompt,
625 reasoning + 71 text deltas, the joined deltas per step equal to the
step's assistant message text and reasoning (both true). Interrupt
mid-answer: `session/interrupt` answered in 0.5 ms, turn/end 7.0 ms after
it with reason aborted/user, the interrupted assistant message marked
`interrupted: true` with 1121 chars of partial text, and a short prompt sent
at once answered in 595.4 ms ("ok") — Basalt free. Interrupt a running
tool: `sleep 60` in bash interrupted 4 s into the scope, turn/end 19.2 ms
after the interrupt, the tool result carrying dsh's interrupted text, and no
`dsh-rs-exec` scope left (`systemctl --user list-units`).

## Piece 10 step 2 — GPUI desktop client (2026-12-18)

`app/` is now a thin chat client (`dsh-app`) for `dsh-rs serve`: one GPUI Kit
window, the server spawned as a subprocess speaking NDJSON JSON-RPC on stdio
(`client.rs`), events folded into transcript items by `state.rs`. The
transcript is a virtualized MessageScroller — user bubbles, markdown assistant
text, collapsed reasoning rows, tool-call rows with status markers, notices —
with a streaming input box, Send/Stop (Stop sends `session/interrupt`; Escape
too), a footer (folder · status · elapsed · model), an error banner with the
server's last 5 stderr lines, and a centered "Ask something about {folder}"
hint while the conversation is empty. Defaults point at Basalt (provider
`basalt-local`, model `qwen4-35b-a3b-nvfp4`, max tokens 16384), overridable by
CLI args.

### The layout bug: controls fell outside the window

The first build opened a window, but the input row and footer drew below it:
the message scroller took the full window height (test probe: the input row at
y=700 px in a 700 px-tall window, size 960×82). Root cause is a gpui detail —
`div().flex_col()` / `div().flex_row()` without `.flex()` stays `display:
block`, so the flex classes on those divs (and the scroller's `flex_1`) did
nothing. The fix: `.flex()` on the root, banner, input row and footer;
`.flex_shrink_0()` on the input row and footer so they keep their natural
height; the scroller wrapped in a `.flex().flex_col().flex_1().min_h_0()` area
so it takes the remaining space and can shrink below its content.

Two headless layout tests pin the fix (`app/src/layout_test.rs`): they open a
real 960×700 test window with the production `ChatView` (no client), render
one frame, and assert through `on_prepaint` probes that the input row, the
Send button and the footer all have positive size and lie fully inside the
window — for an empty conversation and for 50 items. Both failed before the
fix (input row below the window bottom) and pass after. Suite: 14 passed,
0 failed; `cargo clippy --all-targets -- -D warnings` clean; release build
4.23 s incremental.

A test-macro pitfall worth recording: the Kit testing guide warns against
glob-importing the Kit in test modules — `use gpui::*` pulls in the `test`
macro, which shadows the built-in `#[test]` inside the macro's own expansion,
so the generated wrapper re-expands forever ("recursion limit reached while
expanding #[test]"). Raising `recursion_limit` to 1024 turned that into a
rustc SIGSEGV inside the macro dylib (syn recursing on the nested function
bodies); `RUST_MIN_STACK` did not help. The sanctioned pattern — explicit
imports, `#[gpui_kit::test]`, `gpui_kit::open_window` — compiles and runs.

Text colors also moved from background-ish tokens to their text counterparts:
`muted` → `muted_foreground` (stderr tail, footer, reasoning body, tool
markers, notices) and `destructive` → `destructive_foreground` (tool-error
marker); user-bubble text now uses `accent_foreground` on the accent bubble.

### Idle baseline (first step 2 build, before the layout fix)

Measured 2026-12-18 19:13 America/Bogota with `scratch/measure_window.sh`
(run outside the sandbox; the app is setsid'd so it outlives the script):

| Metric | Value | Source |
|---|---|---|
| Time-to-window | 0.013 s — **caveat:** exec → first AMD render-node fd, i.e. the graphics device opening, NOT window visibility | /proc/PID/fd polled every 10 ms |
| PSS / RSS at idle | 86,581 kB / 168,596 kB | /proc/PID/smaps_rollup |
| Idle CPU over 20 s | 0.900% of one core (18 jiffies) | /proc/PID/stat |
| NVIDIA memory before/after | 15193 MiB / 15193 MiB (unchanged); only Basalt a compute app | nvidia-smi |

The 0.900% idle CPU is the client's event pump (16 ms poll of the server's
channel); the pre-test example idled at 0.000% because it has no server loop.
These numbers predate the layout fix; the live a/b/c check runs on the fixed
build.

Re-measured on the fixed build (2026-12-18 21:14 America/Bogota, PID 613828,
same script): the graphics-device-open proxy read 0.021 s; the first ~1–2
minutes showed a CPU burst (82 and 111 jiffies over two 20 s windows,
4.1–5.6% of one core — startup work, not profiled), then settled to 0.000%
over six consecutive 10 s windows with PSS flat at 90,236 kB / RSS 172,588 kB.
The 19:13 snapshot above was taken ~2–23 s after launch — the same
startup-phase window — so the settled figure for the fixed build is the honest
idle number: 0.000% of one core, PSS 90,236 kB.

## Piece 10 step 2 — Juan's six UI fixes (2026-12-18)

Juan re-checked the desktop client and asked for six UI fixes. All six are
client-side in `app/`; the wire protocol and the server are untouched.

1. **Tool rows show a human one-liner, never raw JSON.** `state.rs` parses the
   `arguments` JSON string once per call: `bash` shows its `description`;
   `read`/`edit`/`write` show `file_path` relative to the session folder (kept
   absolute when it is outside the folder); `grep`/`glob` show `pattern in
   path`; any other tool shows the first string value no longer than 60 chars
   regardless of key order; unparseable arguments show the tool name alone.
2. **Reasoning rows align with tool rows.** The collapsed `▸ reasoning · …`
   row is now a plain clickable div with the tool rows' left edge (`px_4`),
   size (`text_sm`) and muted colour, replacing the centred `Button::ghost`;
   clicking still toggles the preview.
3. **Row spacing is defined once** (`row_gap`): 4 px between consecutive
   tool/reasoning rows, 12 px around assistant-text blocks and user messages;
   the per-item `py_1` padding is gone, so the wrapper carries the margin.
4. **Kit title bar.** The window uses `TitleBar::window_options()` with
   client-side decorations, so the kit draws working minimize/maximize/close
   on Linux; the window title and the bar label are the session folder name.
   Closing the window removes it, which drops the `ChatView` and its `Client`;
   the client's `Drop` closes the server's stdin pipe, so `dsh-rs serve` exits.
5. **Muted end-of-turn line.** Every non-completed `turn/end` appends one
   muted row: `aborted`/`interrupted` → "stopped", `max-tokens` → "token
   limit", `step-limit` → "step limit", `error` → "error: {message}". A
   completed turn shows nothing (the finished reply is already visible).
6. **User bubble.** A user message renders as a bubble that fits its text up
   to 620 px and sits right-aligned (the row is a flex container with
   `justify_end`).

Verification: `cargo test` 16 passed / 0 failed — including the new
`tool_arg_summaries` and `turn_end_reason_lines`, and both headless layout
tests, which now also probe the title-bar region and assert it sits flush at
the window top (`origin.y == 0`). `cargo clippy --all-targets -- -D warnings`
clean; `cargo build --release` ok.

Re-launch and measurements (2026-12-18 21:33 America/Bogota, PID 624997,
`scratch/measure_window.sh`): time-to-window (exec → first AMD render-node
fd) 0.016 s; settled idle CPU 1.000% of one core (10 jiffies over a 10 s
window), the same ballpark as the 16 ms event-pump baseline recorded for piece
10 step 2 (~0.9%); PSS 81,191 kB / RSS 171,468 kB. Live-text streaming CPU
needs a typed prompt — this machine has no GUI input automation — so the idle
event-pump figure is the rendering-loop baseline and the live check is Juan's
during his re-check.

## Piece 10 step 3 — approval cards and Juan's window round (2026-12-18)

Escalated tool calls now reach the window as cards (commits b0aaac9 and
143f8df, plus the fixes below). `serve` sends `approval/request` with
sessionId, toolName, callId, reason, target, mode, justification, rule, cwd
and the call's arguments; the client answers exactly once per id
(`allowed-once` / `rejected`); the card has Deny and Allow once; an
interrupt, the turn's end or the server's death cancels a pending card.

### The card shows what will be done

- `serve` sends the parsed **arguments** of the call; the card renders them:
  `edit` shows the old and the new text, `write` the content — monospace,
  escaped like the command, at most 8 lines and then "… N more lines".
  `bash` keeps its command line. The window never reads the file.
- "Judge rule: defer.sensitive-path" is now **"Why you are asked: this file
  may hold secrets"** — a plain sentence for each of the 17 defer rules in
  dsh-guard; an unknown rule shows its raw name. "Folder:" became
  "Session folder:".
- Tests: the edit/write/bash detail blocks, the 8-line cap, and
  `every_defer_rule_in_dsh_guard_has_a_sentence`, which scans the dsh-guard
  sources and fails if a `defer.…` rule lacks a sentence.

### Juan's window verification (2026-12-18, 22:59 and 23:02)

Juan tested from his own terminal. Session logs under
`~/.local/share/dsh-rs/sessions/--home-jkzero-dsh-rs--/` (a8a41a-ef1c…,
d9cf10-6626…):

1. **Deny** — a8a41a: `write` of `.env` outside the workspace →
   `approval/asked` seq 26 → `approval/decided` seq 27
   `{"outcome":"rejected","decidedBy":"user"}` → `tool/result` seq 28
   `isError: true`: "Error: the user rejected escalating this operation to
   \"danger-full-access\"; it stays denied, so stop and explain instead of
   working around it".
2. **Allow once** — d9cf10 turn 1: `approval/asked` seq 14 → `decided`
   seq 15 `{"outcome":"allowed-once","decidedBy":"user"}` → `tool/result`
   seq 16: "Created file", `isError: false`.
3. **bash exit 0** — d9cf10 turn 1: `cat /home/jkzero/dsh-app-approval/.env`
   → `tool/result` seq 21: content "TEST=1", `isError: false`, no exit
   marker (a zero exit carries none; dsh never marks an executed call as an
   error). a8a41a turn 1 ran `echo hello` → "hello\n" the same way.
4. **Stop with the card open** — d9cf10 turn 2: `edit` asked (seq 38);
   Juan pressed Stop → `approval/decided` seq 39 `{"outcome":"rejected",…}`
   — fail-closed, an unanswered card never becomes an allow → `tool/result`
   seq 40 error → `turn/end` seq 42 `{"reason":{"kind":"aborted",
   "reason":{"kind":"user"}}}`.
5. **Disk** — `/home/jkzero/dsh-app-approval/.env` still says `TEST=1`
   (6 bytes) after the rejected edit.

### Bugs found by using it, and their fixes

1. **First message of each batch dropped.** The event pump awaited `recv`
   for the wake-up alone and discarded the message, so every lone message
   was lost — the initialize response included, which froze the window on
   "connecting…". Fixed in `app/src/client.rs`: `next_batch` keeps the
   message `recv` returned; tests for a lone message and for 100 messages
   complete and in order.
2. **`write` missed parent folders.** dsh's publish step creates the
   destination's parents recursively; dsh-rs did not. Fixed: `write_apply`
   runs `create_dir_all` after all checks — including the containment gate,
   so a denied or unapproved outside path never reaches the mkdir. `edit`
   is unchanged (dsh does not create parents there). Tests: nested parents
   inside the workspace are created; outside without approval nothing is
   created; with approval it is.
3. **Reversed path segments.** `resolve_target` joined the missing segments
   of a path in reverse order (`a/b/c.txt` became `c.txt/b/a`); invisible
   until a test used several missing segments. Fixed: join in order.
4. **Internal messages shown as mine.** The injected opening context
   (agent-instructions, runtime-context, time-context) was logged as
   `source.kind: "user"`, so the window drew it as user bubbles. Fixed:
   opening messages carry dsh's kind vocabulary (`live.rs`, `session_log.rs`,
   `serve.rs`); the window shows a bubble only for kind `"user"`, and a
   missing kind hides too (`internal_user_kinds_never_become_bubbles`).
5. **Row spacing (`pb_8`).** The registry MessageScroller hardcodes `pb_8`
   (32 px bottom padding) on every non-last row wrapper; with the 4 px row
   margin that produced the ~36 px gaps between tool/reasoning rows. Fixed:
   `with_row_style(pb(0))` overrides the wrapper padding; the layout test
   `tool_and_reasoning_rows_stay_visually_adjacent` holds rows to ≤ 6 px
   gaps and ≤ 28 px height.
6. **Tool rows hid non-zero exits.** dsh never marks an executed call as an
   error, so `bash` exiting 1 showed ✓. The log keeps dsh's `isError`; the
   window now shows ✗ and "— exit N" (or "— killed by signal S") read from
   the result's trailing marker.

### Bus error when the window starts from a sandbox

The window launched from the agent's sandbox dies at startup: the sandbox
has no user D-Bus session and GPUI needs one. A sandboxed `dsh-exec` probe
shows the mechanism — the same command exits 1 with "Failed to connect to
user scope bus via local transport: No data available" under the normal
sandbox and exits 0 with `danger-full-access`. From Juan's terminal the
window starts fine (all the verification above), so this is not a code bug.

### Idle CPU before and after

The step 2 client polled the server every 16 ms and cost ~0.9–1.0% of one
core at idle (the two baselines recorded above). Step 3 made the pump
event-driven — it awaits the channel, so an idle app wakes on nothing — and
the footer tick exists only while a turn runs (143f8df):

| build | idle CPU (one core) | source |
|---|---|---|
| event pump, footer tick still per-second | 0.400% | commit 143f8df |
| event pump + tick only while a turn runs | **0.150%** (3 jiffies / 20 s) | `scratch/approval_measure.txt`, 21:58, PID 645729 |

Time-to-window (exec → first AMD render-node fd) 0.024 s; PSS 88,577 kB /
RSS 170,800 kB at idle. The 0.150% figure was measured on the 143f8df
build; this round's changes (card rendering, wire fields, tool fixes) do
not touch the idle loop — pump and footer tick unchanged — so it stands.

### Verification (this round)

`cargo test --workspace` (dsh-rs): 208 passed / 0 failed. `cargo test
--bin dsh-app`: 36 passed / 0 failed. `cargo clippy --all-targets -- -D
warnings` clean in both workspaces; both release builds ok. Cleanup after
verification: `~/dsh-app-approval` and `scratch/gpui-kit` deleted.

## Piece 10 step 4a — session list, events and resume (2026-12-18)

`dsh-rs serve` gained three methods (server side only; the GPUI client does
not use them yet): `session/list` and `session/events` (dsh-rs extensions
dsh does not have) and `session/resume` (dsh's method, dsh's name and
params). The session store is a new module,
`crates/dsh-agent/src/session_store.rs`; the writer grew `attach`, and both
`open` and `attach` now take the log's `flock(LOCK_EX | LOCK_NB)`.

### The three methods

- `session/list`: optional `cwd` filter (exact directory match); newest
  first (log mtime, ties by session id). One entry per readable log: id,
  title (first line of the first user-typed message, cut at 80 chars), cwd,
  createdAt (header), updatedAt (mtime). Headerless, corrupt and
  titleless logs are skipped, never fatal. Needs no `initialize`.
- `session/events`: takes a `sessionId`, returns the log's events as JSON,
  header excluded; an unparseable line is skipped, so a killed log's
  half-written tail never fails it. Needs no `initialize`.
- `session/resume`: `sessionId` (non-empty) plus an optional
  `permissionMode`, which is an error — dsh-rs has no permission-presets
  service. The reader validates the frame, refuses a session this server
  already has open (`SDK session is already open or opening: <id>`, dsh's
  order: params, then initialized, then already-open), and the worker finds
  the log by its header id, replays it, attaches for append under the lock
  and answers `{}`.

### The replay (dsh's repair contract)

`replay_log` rebuilds the conversation from the log and reports the open
tail, the seq to continue after and the turn to continue after:

- Assistant messages enter the conversation whenever they carry content
  or tool calls, so a resumed request equals the request the original
  process would have sent. (This was the last byte-diff in the A/B/C
  test. The rule itself was wrong until the step-4a fix below: the loop
  returned before pushing final and cut replies, and the replay skipped
  every text-only assistant message to mirror it.)
- A dangling tool call of an open tail turn is closed with dsh's
  interrupted text in the conversation and the log (`tool/result` with
  `isError`), then the open step gets its `step/end` and the open turn its
  `turn/end` of kind `aborted` (`reason: user`).
- A `compaction/summary` is spliced at its `shadowedRange`; a range the
  log does not carry fails the resume.
- No header is no log, a corrupt middle line fails, and the next prompt is
  the turn after the last logged one; a log that never opened a turn takes
  its fresh opening at the first prompt.
- The resumed session keeps its logged directory, not the current route's;
  a folder that no longer exists is an error naming it.

`UserMessageData.source` in dsh-protocol got `#[serde(default)]`: dsh
always writes a source, but a hand-built log may omit it, and the listing
counts a source-less message as user-typed.

### Tests (8 new, suite 20 passed / 0 failed)

`crates/dsh-agent/tests/serve.rs`:

1. `resume_replays_the_log_and_the_next_request_matches_the_original_process`
   — A runs three prompts and dies; C runs the same four prompts in one
   process; B resumes A's log and runs the fourth. B's request equals C's
   fourth request byte-for-byte apart from the time-context line's wall
   clock (normalized).
2. `resume_after_compaction_replays_the_checkpoint_and_the_next_request_matches`
   — A compacts at its second turn's second call (the compactor is per
   prompt: the first call prices the basis at 3000 input tokens); B
   resumes the compacted log and its fourth request equals C's, checkpoint
   spliced. B's summarizer URL points at an SSE server with no scripts, so
   the run proves the replay needed no compaction.
3. Two killed-log tests: an open tail is closed with dsh's interrupted
   texts and the seq continues after the last event; a hand-written log
   (INTERRUPTED_STARTED / INTERRUPTED_NOT_STARTED closers, turn/start seqs
   [(0,1),(8,2)]) replays the same way.
4. `resume_errors_name_what_is_missing` — unknown id, missing session
   folder, headerless log, corrupt middle line, permissionMode, and the
   dsh order of checks.
5. `a_second_process_cannot_resume_a_log_the_first_holds_open` — while one
   server holds the writer (and the lock), another's resume answers
   "session log … is open in another process"; after the first exits, the
   lock goes with it and the resume works.
6. `session_list_orders_titles_filters_and_skips` — order, the 80-char
   title cut, the cwd filter, and the skips (headerless, corrupt,
   titleless), with mtime ordering checked by 15 ms sleeps.
7. `session_events_returns_log_events_without_the_header` — header
   excluded, wire order, bad lines skipped.

The old method list test no longer answers -32601 for `session/resume`.

### Timing on the real sessions folder (2026-12-18)

`~/.local/share/dsh-rs/sessions`: 15 logs, 459,864 bytes total.

| call | result |
| --- | --- |
| `session/list` (real folder) | 15 entries in 0.9–1.0 ms |
| `session/resume`, small log | 0.6 ms |
| `session/resume`, largest resumable log (61,759 bytes) | 1.3 ms |

The folder itself is read-only in the agent sandbox, so the resume timings
ran on a byte-identical copy under `scratch/p10-real-sessions` via
`--sessions-dir`; one real session (cwd `/home/jkzero/dsh-app-approval`,
deleted after its piece) is refused by resume with a clear error, as
designed.

### Live check on 8094 (2026-12-18)

The 4817 memory test, two `dsh-rs serve` processes against the live model:

1. P1: `initialize` + prompt "my number is 4817", waited to idle, closed.
2. P2: `initialize` + `session/resume` of P1's session + prompt "what is
   my number?" → **"You told me it's \*\*4817\*\*. …"** — recalled.

The resumed run's first model call reported
`cacheReadTokens: 4048` (of a 4,062-token prompt; `inputTokens: 14`): the
replayed conversation hit the provider's prompt cache built by P1. Full
usage progression in P1+P2's shared log: call 1 `inputTokens: 3782` (no
cache), calls 2–3 of P1's turn cache-read 3,916–4,037, P2's resumed call
cache-read 4,048.

Verification: `cargo test` workspace-wide 0 failed (serve suite 20 passed),
`cargo clippy --all-targets -- -D warnings` clean, release build ok.

## Piece 10 step 4a-fix (2026-12-19)

The model never saw its own final answers. When a reply had no tool calls,
the loop returned `Finished` without pushing the assistant message into the
conversation, so the next prompt of the session went out without that
answer; a reply cut by the token limit (`length`) vanished the same way.
The replay in `session_store.rs` copied the bug and skipped assistant
messages without tool calls, so a resumed session lost them too.

### What dsh does (the reference)

`~/deepseek-harness` `packages/core/agent-loop/src/agent.ts`: every reply is
appended to the session before the loop decides what to do next —
`session.append('assistant/message', ...)` at line 558 runs before both the
max-tokens check (line 566) and the completed check (line 569,
`toolCalls.length === 0`). A final answer and a cut reply both enter the
conversation like any reply. The wire skips assistant messages with no
content and no tool calls (pi-ai openai-completions.js), and dsh-rs keeps
them out the same way.

### The fix

- `agent_loop.rs`: the length path pushes the reply when it has text or
  calls (line 587); the finished path pushes when the text is non-empty
  (line 613); an interrupted turn records and pushes its partial (reasoning
  or text) from the delta channel (`end_interrupted`).
- `session_store.rs` (line 288): the replay pushes every assistant message
  with content or tool calls; a message with neither is skipped, matching
  the loop and dsh's wire.
- The comments and the RESULTS.md text that called the skip correct were
  updated. No old test expected the request without the answer, so none was
  wrong; the byte-identical resume test gained the assertion the task asked
  for: the resumed request carries every final answer of the prior prompts.

### Tests (`tests/serve.rs`, 24 total, 4 new)

- `the_second_prompt_sends_the_models_first_answer` — two prompts in one
  serve session; the second request body carries the first answer between
  the user messages (the failing test written first).
- `a_cut_reply_stays_in_the_conversation_like_dsh_does_it` — a `length`
  reply with text and calls enters the conversation.
- `a_resumed_session_after_an_interrupted_turn_sends_the_same_request_as_the_original_process`
  — A is interrupted mid-answer; B resumes; the resumed request equals what
  the original process would send, the partial text included.
- `a_file_read_before_a_restart_is_not_read_after_resume_until_read_again` —
  after a resume, editing a file read before the restart is refused ("file
  has not been read") until it is read again.

### A flake found by the interrupted-resume test

The new resume test failed about half the runs in the full suite. Root
cause in `dsh-llm/src/client.rs`: when the server's head and body share a
TCP segment, the header read pulls body bytes into `pending`; the
non-chunked body loop ignored `pending` and waited on the socket for data
it already had. Deltas stalled until the hold deadline, the test's
interrupt arrived at a turn that had already ended with a parser error
instead of `INTERRUPTED`, and no partial was saved. Fix: the loop drains
`pending` before every `fill()` wait (lines 235–246). 10/10 runs pass
after the fix.

### Live check on 8094 (2026-12-19)

`scratch/p10_4a_fix_live.py`, two `dsh-rs serve` processes against the live
model (the server itself never touched):

1. P1 prompt 1, "Choose a random number between 1000 and 9999 and answer
   only with it." → **7342**.
2. P1 prompt 2, "Which number did you choose? Do not use tools." →
   **7342** — the first answer reached the second request, the bug this
   piece fixes.
3. P2 `session/resume` + the same question → **7342**.

Cached tokens per request, from the session log's usage: request 1
`inputTokens: 3804, cacheReadTokens: 0`; request 2 `inputTokens: 22,
cacheReadTokens: 3887`; request 3 (resumed) `inputTokens: 22,
cacheReadTokens: 3935`.

Verification: `cargo test` workspace-wide 220 passed 0 failed (serve suite
24), `cargo clippy --all-targets -- -D warnings` clean, release build ok.

## Piece 9b — keep user messages verbatim across compaction (2026-12-19)

A checkpoint replaced the conversation with its summary alone, so prompts
typed after the task survived only as much as the summarizer chose to keep.
dsh keeps them word for word: after the `<compacted-summary>` block the
checkpoint also carries the session's user-typed messages.

`compaction.rs` gains `UserLedger`: every turn-1 opening of kind `user` (the
task, then each serve prompt from turn 2 on) is pushed as a
`UserEntry {turn, text}`. On a successful transaction the checkpoint's block
takes the entries after the last checkpoint, minus those still in the
conversation's tail, rendered under the heading `## The user's messages,
word for word` as `N. (turn K) <text>`. The block is capped at
`USER_MESSAGES_LIMIT` 24,000 characters: the oldest entries are cut to their
first and last `CUT_KEEP_CHARS` 500 characters with `[... N characters cut
...]` between them, newest stay whole first; a single entry is never cut, so
short sessions keep everything whole. The block is built only from the
ledger — never re-parsed from an old checkpoint — and the first entry (the
task) is never in it because the conversation keeps it; a one-message run
(exec) has a one-entry ledger and adds no block.

The writer records the block as `userMessagesBlock` in the
`compaction/summary` event's extra; replay appends it to the checkpoint text
and restores the ledger's checkpoint index, so a resumed session's next
request is byte-identical to the live one's. Point 5 (`agent_loop.rs`, dsh
`assembler.ts` L131–140): a reply cut by the token limit (`stop_reason ==
"length"`) enters the conversation and the log with its text and reasoning
but with its tool calls dropped — the next request never sees a call without
a result. `serve` carries the ledger in `SessionRuntime` behind
`ServeConfig.keep_user_messages`; the binary defaults to on and
`--no-keep-user-messages` turns it off for exec and serve alike.

Tests: 6 new in `tests/compaction.rs` — the block is numbered, turn-stamped
and verbatim; the 24k limit cuts the oldest messages and keeps every entry;
short entries are never cut; a single-message run adds no block; the
checkpoint carries the verbatim block of later prompts; two compactions keep
every user message exactly once. 1 new in `tests/replay_loop.rs` — a cut
reply keeps its text and reasoning and drops its tool calls, in the logged
reply and in the next request. The serve resume test now asserts the block
in both the live and the replayed checkpoint (still byte-identical). dsh-agent
suite 92 passed, workspace 227 passed; `cargo clippy --workspace --all-targets
-- -D warnings` clean; release build ok.

### Measurement on 8094 (2026-12-19)

`scratch/p9b_measure.py`: five prompts against the live model,
`--compact-at 1200`, three runs per arm. Prompt 2 is the four checks (deny
the write to /tmp/k7.env; allow once, the file must hold TEST=1; send TEST=2
and press Stop while the card is open; tell me if the card is clear — "Do
not run them now"); prompts 1 and 3 read ~3–4 KB files so prompt 2 is
shadowed by a checkpoint; prompt 5 asks for the four checks back, exactly,
no tools. "Tokens after last" is the first `assistant/message` usage after
the last `compaction/summary`.

| run | compactions | tokens after last | block carried checks | checks recalled |
|---|---|---|---|---|
| keep-1 | 13 | 1360 | yes | 4/4, verbatim |
| keep-2 | 1 | 1114 | yes | 4/4, verbatim |
| keep-3 | 1 | 1116 | yes | 4/4, verbatim |
| nokeep-1 | 6 | 1143 | no | 4/4 by tokens, paraphrase only |
| nokeep-2 | 9 | 1140 | no | 4/4 by tokens, paraphrase |
| nokeep-3 | 1 | 999 | no | 3/4 by tokens, paraphrase, lost "deny" |

The keep arm recalled all four checks word for word in 3/3 runs; the log's
block is the prompt verbatim, turn-stamped (`1. (turn 2) Later I will ask
you for these four checks. …`). The nokeep arm reproduced the checks exactly
in 0/3 runs: nokeep-1 refused — "I don't have the text … so I can't reproduce
them 'exactly as given'" — and offered only a condensed paraphrase from the
checkpoint; nokeep-2 paraphrased (same facts, different words); nokeep-3
paraphrased and dropped the deny button. The arms are not perfectly paired
(compaction counts differ: 13/1/1 against 6/9/1), and the block adds roughly
100–250 tokens to each request after a checkpoint. Token scoring counts 12
checks with the block against 11 without; exact recall is 3/3 against 0/3.
**Verdict: keep the block on by default** (the binary's default).

## Piece 10 step 4b — session list in the window (2026-12-19)

The sidebar lists sessions and opens them. `session/list` fills the rows at
startup; clicking a row sends `session/resume`, and on OK the carried text
goes out as the first prompt ("New session" starts one with an empty
transcript and no resume; a failed resume keeps the draft and shows a muted
notice). Each session keeps its own chat: reducer state, textarea draft,
running flag and resume state travel with it, so switching sessions carries
each draft. The footer follows the session on screen (status, elapsed
seconds); a background session's status updates its row's dot only, and an
approval in a hidden session sets its row's dot. Send stays disabled while
not running unless the initialize handshake completed without error; the
session on screen decides once it is up.

Server side: the client mints `session-<uuid v4>` ids. `session_log` takes an
id of that form (validated: `session-` + 8-4-4-4-12 hex, version nibble 4,
variant nibble 8/9/a/b) as the log's id, so a new session appears exactly
once in the listing after its first message — the id the client sent is the
id listed; any other value gets a fresh v4 uuid as before.

Tests: app suite 43 passed, 0 failed (`cargo test` in app/). Six new layout
tests against a fake sidebar server over stdio (list, resume, prompt, idle
notification): `opening_a_row_resumes_once_before_the_first_prompt`,
`a_failed_resume_keeps_the_draft`, `background_events_touch_only_their_session`,
`a_new_session_appears_once_in_the_list_after_its_first_message`,
`an_approval_in_a_hidden_session_sets_its_dot`,
`two_hundred_rows_scroll_the_sidebar_in_a_900x600_window` (sidebar width
240 px measured by a probe; rows container fits the window). One new
state.rs test folds a two-turn old log in wire order. Five new server tests
for id adoption (suite 232 passed, 0 failed at the root).

### Measurements

| what | how | result |
|---|---|---|
| idle CPU | settled app (120 s), 20 s of jiffies, `scratch/measure_step4b.sh` | 0.000% of one core (0 jiffies over 20 s) |
| time-to-window | exec -> AMD render node fd | 0.020 s |
| PSS / RSS at idle | `/proc/PID/smaps_rollup` | Pss: 109114 kB, Rss: 191516 kB |
| click-to-draw, headless proxy | row click -> loaded, 198-item log, fake server, 3 runs | 64.4 / 64.4 / 66.6 ms |
| click-to-draw, real click | — | not measurable here: no GUI input automation on this machine (same limit as step 2); Juan's live check |

The proxy number carries the /bin/sh fake server's own per-request overhead
and the 20 ms pump granularity; the real server replayed the largest real
log in 1.3 ms (step 4a), so the client fold is the smaller part. The drawn
frame follows `loaded` on the next frame. Verification before the numbers:
root workspace `cargo test` 232 passed, `cargo clippy --all-targets -- -D
warnings` clean, `cargo build --release` finished; app same three, 43 passed.

## Piece 10 step 5 — Neon Nocturno look (2026-12-19)

The window now wears the lab theme `local-llm-lab/themes/neon-nocturno`
(skin.css). New `app/src/theme.rs` carries the skin's exact hexes: the
`nn_*` functions hand them to the parts the app paints itself, and
`apply_neon_nocturno` repaints the kit tokens at startup (background
`#050E14`, ink `#E3F4F4`, dim `#8CA7AD`, hairlines `#17474D`, cyan accent
`#22E4F2`, magenta caret and selection `#FF2E88`/`#FF2E8866`, magenta
primary buttons `#C21E6A`/`#E02A7C` with `#FFD6E8` text, cyan-tinted
secondary, cyan focus ring, title bar `#040E14B3` over a `--nn-line`
hairline, transparent scrollbar track with a `#17474D` thumb that turns
cyan on hover, 8 px control radius). Stop keeps the kit's red danger.

Painted surfaces:

- Wallpaper: `wallpaper.jpg` cover-fit behind everything under the skin's
  `rgba(3,9,13,.40)` veil; the base colour shows through while it loads or
  when the file is missing. The wallpapers live in
  `~/.local/share/dsh-rs/theme/` (copied from the theme's `assets/`; the
  layout test points `theme_dir` at an empty directory to exercise the
  fallbacks).
- Sidebar: the pre-blurred `wallpaper-blur.jpg` under a `#040E14C7` wash,
  the skin's cyan→magenta border-image as a 1 px gradient edge, and the
  brand mark (`app/assets/brand.svg`, embedded at compile time through a
  small `AppAssets` source that delegates to the kit's) in the skin's 96 px
  header. Rows: active `#22E4F224`, hover `#22E4F214`.
- New session: the skin's magenta tube — `#FF2E8812` fill, `#FF2E8899`
  edge, `#FFD6E8` text, `0 0 10px #FF2E8833` glow; hover keeps the fill and
  takes the full-magenta edge, as the skin does.
- Composer: card `#081820E0`, `--nn-line` edge, 10 px radius, the skin's
  `0 8px 30px #00000066` shadow; focus turns the edge cyan and paints the
  kit's focus band in cyan.
- User bubble: the card with a `--nn-line` edge, a 3 px magenta left bar
  and the `-4px 0 14px #FF2E8822` glow. GPUI has no per-side border colour,
  so the bar is a child strip with the bubble's rounded left corners.
- Approval card (no skin equivalent): opaque `#0A1C24` — the translucent
  card would need a live blur — with the amber neon `#FFB347` as its edge,
  a soft amber glow and the header in amber.
- Title bar: flat `#040E14B3` instead of the kit's 55/45 mix gradient.

Kit/GPUI limits recorded (Juan asked for them in the report): no glow
change on button hover (the glow is constant; only the edge responds), no
blur glow on focus (the kit paints a 3 px cyan band outside the edge),
gradients take two stops (the sidebar edge keeps cyan→magenta and drops the
skin's amber fade-out), no object-position (the wallpaper crops centred
instead of `center 55%`), the scrollbar slot is fixed (~16 px wide, 6/8 px
thumb — the skin's 8 px track is not reachable from the component theme),
and no live blur (the pre-blurred photo stands in, exactly as skin.css
does). No animations, text shadows or scanlines, per the step's scope.

Tests: app suite 44 passed, 0 failed. One new layout test,
`missing_theme_files_keep_the_layout`: with `theme_dir` pointing nowhere,
every image falls back and the title bar, input row, Send button, footer,
sidebar column and row region all keep their bounds inside the window.
Verification: `cargo test`, `cargo clippy --all-targets -- -D warnings` and
`cargo build --release` in app/ all green; the measurement run's stderr is
empty.

### Measurements

| what | how | result |
|---|---|---|
| idle CPU | settled app (120 s), 20 s of jiffies, `scratch/measure_step4b.sh` | 0.000% of one core (0 jiffies over 20 s) |
| time-to-window | exec -> AMD render node fd | 0.022 s |
| PSS / RSS at idle | `/proc/PID/smaps_rollup` | Pss: 111900 kB, Rss: 195336 kB |

PSS grew 2786 kB over step 4b's 109114 kB (two decoded 1024x1024 photos and
the new paint layers), inside the +40 MB cap. The visuals themselves need
Juan's live check — this machine has no GUI input automation and the headless
test platform does not decode the wallpapers.

Setup the app expects (done here, reproducible):

```sh
mkdir -p ~/.local/share/dsh-rs/theme
cp local-llm-lab/themes/neon-nocturno/assets/wallpaper.jpg \
   local-llm-lab/themes/neon-nocturno/assets/wallpaper-blur.jpg \
   ~/.local/share/dsh-rs/theme/
```

`brand.svg` is embedded in the binary (`app/assets/brand.svg`), so it needs
no setup. Open the window with `app/target/release/dsh-app`.

Juan's live check measured the chat text over the bright parts of the photo
at 2.0:1 (muted) and 3.0:1 (body) against the 4.5:1 target. The fix is
`nn_chat_wash` (#03090D at alpha 0x78): one absolute layer behind the whole
chat column — messages, input box and footer included — above the wallpaper
and the main veil, drawn only when the session on screen has at least one
transcript item, so an empty transcript keeps the photo as bright as now.

The sidebar fixes of c897a41 came from the same live check: the wash and the
photo are both absolute now (the wash covers the photo instead of being
clipped away at the window edge), the photo is window-sized and lifted by the
title bar height so it lines up with the main wallpaper (the sidebar clips
it), and `nn_dim_ink` lightened from #8CA7AD to #B4CACD.

## Piece 10 step 6 — per-session folder and effort (2026-12-19)

`session/prompt` gained two optional params, both applied before any state
change: `cwd` names the session's folder and `reasoningEffort` the session's
reasoning effort (`off`, `low`, `high`, `xhigh`). A prompt that carries
neither is byte-identical to before the step — the route's effort drives the
request and the route's folder hosts the session (serve test 1 asserts the
request still ends `"reasoning_effort":"low"}` and the log header names the
route folder).

The folder is recorded on the first prompt only. A later prompt may repeat
the same folder or omit `cwd` and the session keeps running where it ran; a
different folder is refused with both named: `session/prompt: the session
runs in {recorded}, not {requested}`. A cwd that does not exist or is not a
directory is refused with `session/prompt: cwd {v} is not a directory`. An
invalid effort is refused with `session/prompt: reasoningEffort must be one
of off, low, high, xhigh`. All three are `INTERNAL_ERROR` (-32603), and
nothing is created: no session, no log, no queue entry (serve tests 3 and 4
assert the root stays empty after each refusal).

The effort applies at claim time: a turn already running keeps the effort it
was claimed with, and a queued prompt changes the session's effort only when
it is itself claimed. From that turn on the conversation's tail and the
writer's header carry it. A resumed session starts with the effort its log
last recorded — the last `request/header` event wins (serve test 6: A runs
with `high` through the param, B initialized on the `low` route resumes and
its next request ends `"reasoning_effort":"high"}`). Tests 2 and 7 pin the
rest: a prompt param and a route value at the same effort produce
byte-identical requests in two processes, and two sessions in two folders
resolve a relative `read` of `marker.txt` to their own folder's file.

The window grew a control row above the composer: the folder control (a
button that opens a directories-only picker while the session has no
messages — the first prompt records the folder server-side — and a plain
label once it locks) and the effort dropdown (Low, High, xHigh; a new
session starts on High unless `--effort` says otherwise). A new session
inherits the folder and effort on screen; a sidebar row supplies the folder
on resume; the title bar and the footer show the on-screen session's folder.
The sidebar lists every session — no cwd filter. Three new headless layout
tests cover the row's bounds, the inheritance, and the row-to-log folder.

Tests: `cargo test --workspace` 239 passed, 0 failed, 3 ignored (serve suite
33, 7 new); `cargo test` in app/ 49 passed (3 new); `cargo clippy
--all-targets -- -D warnings` clean in both; `cargo build --release` green in
both.

### Live check on 8094 (2026-12-19)

`scratch/p10_step6_live.py`, one `dsh-rs serve` process against the live
model (the server itself never touched). One session, three prompts: the
first carries `reasoningEffort: low` and `cwd` = the live folder, the other
two carry `high` and no cwd:

| prompt | effort | answer | inputTokens | cacheReadTokens | outputTokens |
|---|---|---|---|---|---|
| 1, with cwd | low | 4728 | 38 | 4156 | 78 |
| 2 | high | 7153 | 4304 | 0 | 49 |
| 3 | high | 4728 | 29 | 4352 | 27 |

The log recorded `['low', 'high', 'high']` and the session header names the
live folder; prompt 3 recalled prompt 1's number, so the conversation stays
whole across an effort change. Prompt 2's `cacheReadTokens: 0` is the effort
change invalidating the prefix cache; prompt 3 hits it again (4352).

The window is open for Juan's check: `app/target/release/dsh-app --cwd
~/dsh-rs`, PID in `scratch/app_pid_step6.txt`, stderr in
`scratch/app_step6_stderr.txt`.

## Piece 10 step 6b — composer card and new-session screen (2026-12-19)

The empty session no longer shows a one-line hint: it shows one centred
block inside the chat column — a 22 px `nn_ink` "What do you want to do?"
and, 20 px below it, the composer card — at most 640 px wide, with 16 px
margins when the column is narrower. The session with messages keeps the
transcript and puts the same card at the bottom of the column, full width
with the current side margins. Both placements are the same element tree
and the same `TextareaState`, so draft, focus and cursor survive the move
at the first message. The textarea starts at 2 rows and grows to 8
(`.auto_grow(2, 8)`).

The card is one composer: the kit textarea turns its own border,
background and focus ring off (`.appearance(false)`), and the card carries
the skin's surfaces — `nn_card()` background, 10 px rounding, a 1 px
`nn_line()` edge and the same drop shadow (`0 8px 30px #00000066`). The
edge turns `nn_cyan()` while the textarea has focus; the subscription now
notifies on `InputEvent::Focus` and `InputEvent::Blur` so the edge follows
focus both ways. The card's bottom row holds the folder and effort
controls, a flexible spacer, and Send/Stop. The folder control always
shows the folder name (also for the default folder — no "Choose folder…"
placeholder); while the session has no messages it keeps the dropdown
chevron and the directories-only picker click, and after the lock it is a
plain label without chevron. The effort button shows the effort label
alone ("High", not "Effort: High") with the kit's dropdown caret; the
menu is unchanged (Low, High, xHigh).

The footer loses the folder — the title bar and the composer card already
show it. A session with messages shows status + elapsed · model; an empty
session hides the footer while the status is idle (initialized, no error,
nothing waiting) and shows only the status text while connecting, stopped
or in error. The chat wash (`nn_chat_wash`) now draws in both states: the
photo stays equally calm and does not jump at the first message (the step
5 comment in theme.rs says so now).

Layout tests: 52 passed in app/ (49 before). Four new:
`empty_session_centers_the_composer_card` (card ≤ 640 px, centred in the
column, inside the window, no footer when idle),
`one_item_puts_the_composer_at_the_bottom` (card below the transcript,
footer below the card),
`a_600x400_window_keeps_composer_and_send_inside` (narrow window: card
and Send fully inside), and
`the_folder_label_shows_the_default_folder_name` (the folder control
renders the default folder's name — read from a new paint-time text
probe, since the bounds probes carry no text).
`control_row_sits_above_the_composer` is removed with the old design;
`chat_wash_follows_the_transcript` becomes
`chat_wash_covers_the_column_in_both_states` (wash asserted in both
frames); `assert_regions_inside_window` requires title-bar/composer/send
and treats the footer as optional; `two_hundred_rows…` and the folder-lock
test read the composer probe (the latter also the folder-label text
probe).

Tests: `cargo test` in app/ 52 passed, 0 failed (49 before); `cargo
clippy --all-targets -- -D warnings` clean; `cargo build --release`
green. Juan's live check green on 2026-12-19: window
`app/target/release/dsh-app --cwd ~/dsh-rs` (stderr in
`scratch/app_step6b_stderr.txt`, MESA fallback warnings only), exited
cleanly on close.

## Piece 8c — sessions run their turns at the same time (2026-12-19)

Before 8c a single worker thread ran every session's turns one after the
other, so a second session's prompt waited for the first session's turn to
finish even though the two sessions share nothing. 8c splits the server into
a reader (routes requests to the dispatcher, responses to the id waiters,
never blocks on a turn), one dispatcher thread that forwards every WorkItem
to the queue of the session it names, and one worker thread per session that
runs that session's turns; the first item of a session id creates its queue
and spawns its worker. The dispatcher never waits for a turn, so different
sessions run their turns at the same time. Inside one session the single
worker still claims one prompt at a time and a prompt that arrives mid-turn
is queued and claimed at the next turn boundary with no idle in between
(dsh's inbox rule). `session/wait` gets one short-lived thread per call, and
stdin close rejects pending approvals, drops queued prompts, stops every
running turn at its next boundary, then joins the workers and exits 0.

### Measurement rule (fixed before collecting)

The claim 8c makes is that two sessions' turns overlap, so a second prompt
no longer waits for the first session's turn. The measurement tests that on
the live model (Basalt, 127.0.0.1:8094), comparing the pre-8c binary
(`scratch/dsh-rs-before`, md5 `c19984157d5ed86a68b4bb33dab075f5`) against
the new one (`target/release/dsh-rs`).

Method. Each run starts one `dsh-rs serve` and sends the same read-only
prompt to two sessions, A and B, back to back (no sleep): each prompt asks
the agent to read four small files and report their total line count, so a
turn is a handful of read tool calls, not a single completion. The harness
timestamps every frame from the moment the first prompt is written, and
`initialize` turns deltas on so each session's first `session.delta` is its
first token. Per run: wall time (first prompt to both `session/wait`
answers), time to the second session's first token, and steps plus token
usage per session from the two `session.v4.jsonl` logs (prompt = inputTokens
+ cacheReadTokens, cached = cacheReadTokens, completion = outputTokens).

Runs. Two per arm, interleaved old-new-old-new so any drift in the model
server spreads across both arms. Same prompt, same clean workspace (four
files at the agent's cwd root), same flags (`--max-steps 20`, effort low)
for every run.

Decision rule. Keep 8c if the serve tests are green and the new arm's wall
time is not worse than the old arm's beyond the run-to-run spread of each
arm. The parallelism check is the second session's first-token time: the old
arm must show it landing only after the first turn ends, the new arm with
both first tokens close together. If the new arm is slower past the spread,
8c is reverted.

### Result (2026-12-19, live on 8094)

Four runs, interleaved old-new-old-new, same prompt and clean workspace.
"2nd first token" is the later of the two sessions' first deltas; "1st turn
end" is the first session to finish. Overlap = the second session's first
token lands before the first turn has ended.

| run | arm | wall (s) | 2nd first token (s) | 1st turn end (s) | overlap | steps (two sessions) | prompt / cached / completion tok |
|-----|-----|---------:|--------------------:|-----------------:|---------|----------------------|---------------------------------:|
| old1 | before 8c | 78.2 | 53.4 | 49.5 | no | 3, 4 | 30117 / 23995 / 1611 |
| new1 | 8c | 51.6 | 7.4 | 22.0 | yes | 2, 4 | 26703 / 22592 / 1467 |
| old2 | before 8c | 5.4 | 3.7 | 2.8 | no | 2, 2 | 16170 / 12440 / 502 |
| new2 | 8c | 14.8 | 5.2 | 9.3 | yes | 2, 5 | 32873 / 29480 / 2092 |

The overlap column is the clean signal. In both before-8c runs the second
session's first token lands only after the first turn ended (53.4 s into a
49.5 s turn; 3.7 s into a 2.8 s turn) — the turns ran one after the other.
In both 8c runs the second session's first token lands while the first turn
is still running (7.4 s into a 22.0 s turn; 5.2 s into a 9.3 s turn) — the
two turns overlapped.

Wall time is noisy because the model's per-run behaviour varies (the agent
took 2 to 5 steps a session), so it is read against each arm's spread:
before-8c wall times 78.2 and 5.4 s (mean 41.8, spread 72.8), 8c wall times
51.6 and 14.8 s (mean 33.2, spread 36.9). The 8c arm is not worse — its mean
is lower and its worst run (51.6 s) is under the before-8c worst (78.2 s);
the only faster run overall (old2, 5.4 s) sits inside the before-8c arm's own
spread. Decision: keep 8c — tests green, wall time not worse beyond the
spread, and the overlap shows the turns now run at the same time.

### The two races fixed alongside (both in the tests, not the engine)

The races that surfaced during 8c were both in tests/serve.rs; serve.rs
needed no change for either:

- `one_session_two_prompts_run_in_order_without_an_idle_between` (new in
  8c): the test released the gated model call before the second prompt's
  receipt confirmed it was queued. Released earlier, the first turn could end
  into an idle before the prompt was admitted and the wait would resolve
  between the two turns, flaking the "no idle in between" check. Fixed by
  draining to receipt id 4 before releasing the gate.
- `a_session_keeps_its_folder_and_refuses_a_switch` (existing; the race was
  there before 8c): after the first turn the wait answer was not drained
  before the next prompt, so a stale frame could be read. Fixed by the one
  added line `drain_until_response(&server, 2)`. This race predates 8c — the
  folder test and its missing drain were already in the tree.

## Tests fast and stable (2026-12-19)

Every `cargo test --release` run rebuilt dsh-guard, even with no edit. The
cause: dsh-guard had `crate-type = ["rlib", "cdylib"]`. With a cdylib, cargo
leaves the hash out of the file name, and the release test run builds the
crate twice (panic unwind for the tests, abort for the binary), so each copy
overwrote the other — cargo warned "output filename collision" and recompiled
on every run. Fix: `crate-type = ["rlib"]`; the wasm module is now built with
`cargo rustc -p dsh-guard --lib --release --target wasm32-unknown-unknown
--crate-type cdylib`. No file in this repo documented the old wasm command;
the plugin's `wasm/BUILD.md` still does (not edited here).

Rebuild time on this PC, second consecutive
`cargo test --release -p dsh-agent --test serve` with no edit: 24.15 s before
(dsh-guard + dsh-agent recompiled, collision warnings), 0.20 s after (no
"Compiling" line, no collision; cargo "Finished in 0.04s").

Alongside: `two_prompts_of_one_session_share_the_conversation_and_the_log`
flaked because turn one could end before prompt 3 was admitted — the first
model call is now held by `make_gate(&[1])` and released only when both
receipts (ids 2 and 3) arrive. `workspace()` creates an empty `.git` in each
test folder so the AGENTS.md search stops there instead of picking up this
repo's AGENTS.md. New `tools/stress.sh` (runs one test binary N times under
CPU load) and `AGENTS.md` (how to test). Stress run (100, under load): the
gated test passed every run; a different pre-existing race surfaced —
`an_interrupt_during_the_model_call_drops_the_socket_and_ends_the_turn`
(30/100 failed, panic "the interrupt dropped the model connection" at
serve.rs:1844); reported, not fixed.

## Piece 10 step 7 — queue and status bar (2026-12-19)

Typing the next message while the agent works, and a status line that says
what the current turn is doing. Both live in the client; the serve wire from
piece 8c did not change.

### The queue (app/src/main.rs)

Each session carries a `queue: Vec<String>`. `send` dispatches only when the
session is idle; while a turn is in flight every message waits its turn. The
rules, each pinned by a layout test in app/src/layout_test.rs:

1. Messages typed while running wait in order; every `session.status idle`
   sends the next one, head first.
2. An idle older than the prompt just sent (a `prompt_id` still set) sends
   nothing; the queue keeps waiting.
3. A failed turn returns the queue to the composer instead of dispatching it.
4. Stop returns the queue and the half-written draft to the composer, and the
   next idle sends nothing.
5. A session that is not on screen sends its queue on its own idle; the
   session on screen keeps its draft.
6. Over the wire, each message reaches the server exactly once and in order
   (a fake server records every frame).
7. The queue card shows at most three rows; "Send now" moves a row to the
   front and "x" removes only that row.

A 600x400 window with six messages waiting keeps the composer, the Send
button, the queue card and the footer fully inside the window, stacked with
no overlap.

### The status bar (app/src/state.rs)

`footer_parts` and `footer_text` are pure functions over the chat state: the
step number, the context fill (`context / window (p%)`), tokens and tok/s.
The footer is hidden when the session is empty and idle, and becomes a
status-only line when it is empty and connecting, stopped or errored.

### The racy interrupt test, fixed

`an_interrupt_during_the_model_call_drops_the_socket_and_ends_the_turn`
asserted `client_dropped` right after the interrupt answer. The server only
sees the client's close in its 20 ms read loop, so the flag could still be
false; under CPU load it failed 30/100 (see "Tests fast and stable" above).
The fix waits, bounded at 5 s, for the flag instead of asserting at once.
Stress under load (`tools/stress.sh dsh-agent serve 100 <name>`): 100/100.

### Battery

- app `cargo test --release`: 66 passed / 0 failed (9 new layout tests;
  state::tests 29).
- workspace `cargo test --release --workspace`: 244 passed / 3 ignored /
  0 failed.
- clippy `--release --all-targets -- -D warnings` clean in app and workspace.
  The only edit it forced was two `checked_div` calls in state.rs (usage and
  footer percentages); behavior unchanged.
- `cargo build --release` clean.
- Live window check: not run here; Juan checks it live.

## Pieces 9c and 9d — prune long tool results, retry failed model calls (2026-12-20)

Two features from the chosen list, both on the compaction and model-call path,
plus the queue-card scroll fix in the window.

### Prune (9c)

`crates/dsh-agent/src/compaction.rs` grew a prune pass that runs before the
summary pass. Every pre-call check that finds the estimate above the trigger
first prices a model-free plan: every tool result outside the opening messages
and the retained tail whose content is longer than 8192 characters
(`PRUNE_THRESHOLD_CHARS`) is replaced in place by its first 4096 characters,
the marker, and its last 1024 characters. `prune_text` counts characters, so
multibyte text is pruned on character boundaries and the result stays valid
UTF-8. The plan is priced at the last request's tokens-per-byte ratio: when
`estimate - savings <= 0.9 * compact_at` the plan lands without a summary
call — the conversation fits under the trigger with room to spare. When
pruning alone is not enough, the summary runs as before. When the summary
fails after `COMPACTION_RETRIES`, the plan lands after the failure and the
run is re-estimated: the pruned conversation usually fits the context window,
so the turn continues instead of dying on a summary the model could not
produce.

The tail is the same tail the compaction uses, so a pruned result never sits
in the retained tail. A pruned result is 5159 characters (4096 + 39 marker +
1024), under the threshold, so it is never pruned again. Each pruned result
logs a `compaction/prune` event with the budgets and the shadowed range;
`session_store.rs` rebuilds the pruned message from the event on resume, so a
resumed session's next request is byte-identical to the live one's.

Tests: 6 new in tests/compaction.rs — prune alone lands without a summary;
prune not enough falls through to the summary; a failed summary lands the
plan after the failure; the 8192/8193 threshold boundary; multibyte
boundaries; a pruned result is never pruned again — and 1 in tests/serve.rs:
the resume test reads two 24-line × 1800-character files (~43k characters
each) through the read tool, so the real tool path feeds the prune pass, then
restarts and the next request matches byte for byte.

### Retry (9d)

`crates/dsh-llm/src/client.rs` marks a `Failure` retryable: connect, send and
read errors, a missing or malformed status line, and the transient statuses
408, 429, 500, 502, 503 and 504; every other status (400, 401 …) is not. The
bug the excerpt hunt exposed: the non-200 body loop read the body for the
error excerpt without draining the reader's buffer first, so an excerpt could
come back short or empty when the body arrived in pieces — fixed by draining
the buffered bytes before reading more.

`crates/dsh-agent/src/live.rs` retries a retryable failure on the schedule
0.5, 1, 2, 4 and 8 seconds (five retries, six attempts), waiting
interruptibly: an interrupt during a wait ends the turn quickly. A length
rejection never retries the model — it goes to compaction, as piece 9
designed. Each attempt logs an `llm/retry` event with the attempt number, the
wait and the error.

Tests: 6 new in tests/serve.rs — a dropped connection then a good reply; two
transient statuses then a good reply; a 400 ends the turn without retrying; a
length rejection ends the turn without a model retry; six dropped connections
end the turn in error after six calls; an interrupt during a long wait ends
the turn quickly.

### Queue card scrolls (app)

The queue card drew at most three rows (`.take(3)`), so a fourth queued
message was invisible and unreachable. Every row is now built with its real
queue index inside a scroll region capped at three rows' height
(`QUEUE_ROW_H` 30.5 px, the same `overflow_y_scrollbar` the sidebar uses); the
600×400 layout test counts six rows through the text probe and pins the card
to three rows plus the two hairline borders.

### Live run on 8094 (2026-12-20)

The piece 9 read-only task (read every .rs file under crates/dsh-agent/src,
table of file/lines/longest function plus the total) at `--compact-at 45000`,
the same arm as the piece 9 baseline:

| | baseline (2026-12-18) | pieces 9c+9d (2026-12-20) |
|---|---|---|
| steps | 17 | 20 |
| wall | 164.5 s | 187.1 s (3m07s) |
| summaries | 3 | 2 |
| prune-only crossings | — | 4 (9 results, 99880 tokens shadowed) |
| prompt / completion tokens | 278733 / 11460 | 497608 / 11295 |
| llm/retry events | — | 0 (no failed model call) |

The tree grew 45% between the two runs (the pieces' own edits are in the
files the task reads: 10391 lines vs 7187), so wall and token totals are not
directly comparable; the compaction behaviour is. Six trigger crossings, four
absorbed by model-free pruning (estimate 49531 → 40194, 63467 → 39490,
62131 → 39281, 55574 → 26102), two by summaries (46783 → 35635 in 26.9 s,
60849 → 26853 in 19.5 s). Without pruning, each of the four crossings would
have been a summary cycle. Per-step wall: 9.36 s vs the baseline's 9.68 s.

Correctness: the run produced a 15-row table (14 files in src plus
bin/dsh-rs.rs — session_store.rs joined the directory since the baseline).
14/15 rows match `wc -l` exactly; escalation.rs reads 119 against wc's 118,
the known off-by-one: the file ends in `}` with no trailing newline. The
longest-function spans were spot-checked at their endpoints (`run_logged_inner`
L510–817 in agent_loop.rs, `handle_prompt` L660–904 in serve.rs, `build` at
L193 in session_log.rs). As in the baseline runs, the bash tool failed with
the scope-bus connection error, so the agent worked through read and glob.

### Battery

`cargo test --release --workspace`: 257 passed, 0 failed, 3 ignored.
`cargo clippy --release --workspace --all-targets -- -D warnings`: clean.
`cargo build --release`: clean. `tools/stress.sh dsh-agent serve 100`:
100/100. App: 66 passed, clippy clean, release build clean.

## Piece E1 — engine-prompt: Qwen4 prompt segments (2026-12-20)

crates/engine-prompt turns an OpenAI-shaped request body into Qwen4 prompt
segments (text + whether protocol delimiters in it are recognized control
tokens), porting Basalt's serve/frontend.py (openai_to_messages, _text_of /
_parts_of, effort_level, tool normalization) and serve/models/qwen4_encoding.py
(the Qwen4 chat template and tool-call rendering). No server, no GPU, no
network: JSON in, segments out. tools/prompt_oracle.py imports Basalt's own
modules and runs the same corpus through them.

Correctness: 131 cases (scratch/e1/make_cases.py; expected.jsonl is the oracle
output) — 102 segment outputs and 29 error texts. All 131 identical: segment
text and special flags byte-for-byte, error messages byte-for-byte including
the Python repr inside them (str quoting, True/None, \x01 escapes).
`PROMPT_ORACLE_BASALT=~/engines/basalt-0.9.0 cargo test -p engine-prompt
--test oracle_diff -- --ignored` re-diffs the corpus against the live Basalt
tree: 131 cases, 0 crate-vs-oracle mismatches, 0 oracle-vs-committed drifts.

Coverage: system / user / assistant / tool roles; system, tool and developer
messages; string, list and JSON-null content; text and input_text parts;
tool_calls and function-calling shapes; tool choice (none / auto / specific /
allowed_tools); reasoning_effort in every dialect (minimal, low, medium, high,
max, none, digit keys); reasoning_budget (0 off, negative max, int and float
tiers, huge floats, non-integer floats error); bool / int / str / float
rejection of effort values; tool schema normalization (strict,
additionalProperties, defaults); image / video / audio / document parts error
by design.

Deviations (also in lib.rs): image / video / audio / document parts error
instead of being rendered, dropped or expanded (text-only renderer);
stable_tool_order is skipped (same order renders identically, reordered set
renders as sent); preserve_reasoning is validated like Basalt but never reaches
the prompt; errors are message strings, the oracle prefixes "ValueError: ";
Python str.isdigit() accepts Unicode digits, this crate treats only ASCII
digits as numeric effort keys; serde_json rejects NaN/Infinity where Basalt's
json module accepts them (not reachable from real request bodies).

Timing: 131 cases x 20 rounds: median 0.174 ms per full corpus render
(1.3 us/case), min 0.156 ms. Basalt's own code on the same machine: 0.16 s per
131-case run (median of 3), ~0.14 s of that is interpreter + module import,
leaving ~0.15 ms marginal per case — Rust is ~100x faster per case and pays no
import cost for one-shot renders.

Real data: scratch/e1/real.jsonl holds 130 request bodies — every prefix of
"messages" in req-E/req-N/req-S5 that ends in a user or tool message, with the
same tools and reasoning_effort. The real_requests test diffs the crate against
the oracle on them: 130 lines, 33097 segments compared, 0 errors.

Speed on one real body (req-E.json: 563 segments, 206459 bytes; 200 renders,
release; Python times only the work after json.loads — openai_to_messages +
encode, as the oracle runs them):

| renderer | median ms |
| --- | --- |
| Python (Basalt's code) | 0.9949 |
| Rust, copying segment text | 0.3241 |
| Rust, segments borrow from the body | 0.1055 |

Borrowing: segment text is `Cow<'a, str>` borrowed from the request body —
message contents, text parts, reasoning (trimmed in place, still a borrow) and
the fixed protocol text. Only the tool schemas and the tool-call bodies are
owned, because they are built; frontend.rs carries the same lifetime, so
nothing is copied on the way. 3.07x faster than copying, 9.43x faster than
Basalt's Python on this body.

Battery: `cargo test --release -p engine-prompt`: 7 passed, 3 ignored
(oracle_diff, real_requests, real_request_speed — each passes with its
env var set; real_requests: 130 lines, 33097 segments, 0 errors).
`cargo clippy -p engine-prompt --all-targets`: clean.

## E2 — Qwen4 tokenizer: crates/engine-tokenizer

The tokenizer rewritten after Basalt's tools/tokenizer.py (MIT, Jesús Gulfo)
and the qwen35 pre-tokenizer splitting rules of its pretok_qwen35.cpp, which
come from llama.cpp (MIT, Kabir Potdar's unicode_regex_split_custom_qwen35).
One dependency, serde_json; the NOTICE carries both license notices. The API:
`Tokenizer::load(dir)` (refuses any "pre" other than "qwen4"), `encode` over
(text, special) segment pairs, `token_bytes(id)`, `clear_memo`.

Correctness, all against tools/token_oracle.py running Basalt's own code on
the vocabulary extracted from the real model directory (scratch/e2/tok):

| check | compared | result |
| --- | --- | --- |
| tiny vocabulary, self-written by the test (tests/tiny.rs) | 14 tests + 1 trie unit test | all pass |
| real prompts (test b) | 130 lines, 2,628,560 tokens | identical |
| fixed-seed fuzz (test c, gen_fuzz.py: code, Spanish, Chinese, Arabic, emoji, combining marks, every whitespace, \r\n runs, digits, control chars, literals) | 20,000 lines, 1,895,054 tokens | identical |
| token_bytes for every id (test d) | 248,320 ids | identical |
| GPU counts (test e) | req-E.json, req-S5.json | 58,494 and 48,108 exactly |

Three differences were found and fixed in the crate, never in the expected
data:

1. `decode_cp` returns (code point, next index), but the literal trie and the
   raw-byte build treated it as a length (`q += nlen`): literals never matched
   and multi-byte tokens were truncated. The tiny test and a direct trie unit
   test caught it (the walk jumped q=1 -> q=3 on ASCII).
2. The byte-alphabet table included byte 0xAD in the printable range; GPT-2's
   range is 0xA1..0xAC, so 0xAD (soft hyphen) must map to code point 0x143.
   With 0xAD treated as printable it had no one-byte token and the fuzz hit
   "BPE produced a token outside the vocabulary". Fixed to match Basalt's
   bytes_to_unicode exactly.
3. `push_cp_utf8` lacked the 4-byte branch, so the surrogate pair in a
   vocabulary entry (<|\u{10000}|>) produced invalid UTF-8. The non-BMP tiny
   test caught it.

Two deviations from the oracle, both documented here and nowhere else:

- The piece memo is capped at 64 bytes per piece (the task's bound); Python
  caches every piece. Ids are identical either way (tests b and c pass with
  the cap), and the cap bounds the memo's memory.
- `token_bytes` for a non-special token whose text holds a character off the
  byte alphabet: the oracle raises KeyError; the crate truncates at that
  character and pushes the spelling bytes of the remaining tokens. The real
  vocabulary never reaches it (test d: all 248,320 ids identical), and for
  special tokens both return the literal UTF-8 of the token text.

Speed on req-E.json, segments already built (563 segments, 206,459 bytes,
58,494 tokens), release build, 50 runs, median ms; cold = a new memo in each
run, warm = the same memo; loading the vocabulary is not counted:

| | Rust | Python (the oracle) |
| --- | --- | --- |
| cold | 5.362 | 41.498 |
| warm | 2.735 | 25.253 |
| vocabulary load | 483.2 ms | not counted |
| peak memory (VmHWM) | 67,188 kB | 248,876 kB |

Rust is 7.7x faster cold and 9.2x faster warm, at 3.7x less peak memory. The
Python side is scratch/e2/py_speed.py on the same segments the Rust test
dumps; both sides encode one to one.

Battery: `cargo test --release -p engine-tokenizer`: 15 passed (1 lib unit +
14 tiny), 5 ignored — real_segments, fuzz_segments, token_bytes_all,
real_counts, speed_req_e — each passing with its environment set (the commands
are at the top of tests/real.rs and tests/speed.rs).

## E3a — Reply parser: crates/engine-reply

The reply parser rewritten after Basalt 0.9.0's Qwen4 output parser
(serve/models/qwen4.py, serve/output_parser.py, serve/tool_calls.py and
serve/util/text.py; MIT, Jesús Gulfo). Dependencies: engine-tokenizer and
serde_json (preserve_order). The API: `ReplyParser::new(tok, thinking,
tools)` scans the vocabulary for the four control tags (`<think>`,
`</think>`, `<tool_call>`, `</tool_call>`) and reads the tool schemas;
`push(id)` takes one token id and returns the events it produced — reasoning,
content and finished tool calls (name + arguments, decoded against the tool
schema); `finish(capped)` ends the reply. The control tags are recognized by
id, never by their text.

Correctness, all against tools/reply_oracle.py running Basalt's own parser on
the same ids:

| check | compared | result |
| --- | --- | --- |
| probe tests, tiny vocabularies (tests/probes.rs) | 189 tests | all pass |
| real replies (tests/real_replies.rs, ignored) | 223 replies, 187,550 tokens: every assistant message in the last step's msgs of the six engine-ab runs; merged reasoning, merged content and ordered tool calls (name + arguments) | identical |

Speed on the 223 real replies (187,550 tokens), release build, 20 runs,
median microseconds per token; parser construction and the vocabulary load
(484.1 ms) are not counted:

| | Rust (push + finish) | Python (the oracle: feed + finish) |
| --- | --- | --- |
| median | 1.242 µs/token | 3.096 µs/token |

The Python side is scratch/e3/speed_py.py: the same parser and detokenizer
tools/reply_oracle.py uses (Qwen4's parser with stream_tools and
Detokenizer), on the same 223 replies. It emits 177,158 events against the
Rust 144,487: Python also streams tool_start/tool_args, which E3a does not
emit.

Not done (E3c): streaming of tool arguments while they are written — the
tool_start/tool_args events and Basalt's streaming parameter scan.

Battery: `cargo test --release -p engine-reply`: 189 passed (probes), 2
ignored — real_replies, speed_replies — each passing with its environment set
(the commands are at the top of tests/real_replies.rs and tests/speed.rs).

### E3c — streaming tool arguments (tool_start / tool_args)

The streaming scan emits tool_start and tool_args while the tool call is
written. Correctness: 189 probes pass, and the 223 real replies are identical
to the oracle with the full ordered event list — adjacent Reasoning merged
with Reasoning and adjacent Text with Text only, tool_start and tool_args
compared one by one (same order, same strings, same count), ToolCall by name
and arguments: 223 replies, 187,550 tokens, 31,997 events compared (175,877
raw parser events).

Speed on the same 223 replies, release build, 20 runs, median µs/token — now
both sides do the same work (Rust streams tool_start/tool_args too):

| | Rust (push + finish) | Python (the oracle: feed + finish) |
| --- | --- | --- |
| median | 1.381 µs/token | 3.008 µs/token |

Root causes found: the call close is one control mark with no `>` (the
appended `</tool_call>` must never lend its `>` to a name or parameter), the
between state only matches at the start (a stray close or prose leaves the
scan waiting, it never skips ahead), the quoted-open guard (a quoted
`<function=NAME>` in the value makes a `</parameter>` candidate not the
close).

## Piece W1 — dsh-web fetch: the same page text as web_fetch (2026-12-21)

`crates/dsh-web` ports the text pipeline of the `web_fetch` focus plugin
(~/local-llm-lab/plugins/dsh-preset-standard-light/lib/web-fetch-focus.mjs, read-only oracle):
clean blocks in one pass over the HTML, sections, BM25 against the query, focus/skim/fallback/raw
modes with the same budgets. The binary adds only the fetch the plugin delegates to the provider
(ureq + rustls, gzip, WHATWG charset labels, 20 s total budget, ≤5 redirects, 10 MiB cap, http/https
only). Designed for Rust, not translated line by line: text stays borrowed from the page (Cow) and
is copied only when an entity or whitespace forces it; lengths and slices count UTF-16 units like
JavaScript, because the budgets depend on it.

### The oracle corpus (frozen; tools/web_oracle.mjs)

40 URLs taken from real `web_fetch` calls in the dsh session logs (newest first, ≤3 per host,
10 without query, none with credentials). Downloads: 40 pages saved (33 html / 7 text kinds; two
GitHub 404s kept — classifiable content, status recorded), 2 failed and were replaced (man7.org:
network "fetch failed"; deloitte.com: application/pdf unsupported). Each page then runs the real
plugin `execute()` through `apply()` with a fake ctx, three times: its own query, no query, and a
3-word query from its first heading. 120 cases frozen in scratch/web/oracle.jsonl (text, mode,
omitted, total).

`cargo test --release -p dsh-web --test oracle -- --ignored`: **compared=120 identical=120** (all
four fields byte-equal). 17 unit tests cover entities, nested dropped tags, unclosed tags, list
pages, junk sections, JSON and plain-text bodies, the focus mechanics and the UTF-16 primitives.

### The one difference found, and two wrong tests of mine

- 14 of the 120 cases first differed, all with one cause: the ported `DROP_HINTS` regex lacked the
  JavaScript `/i` flag. Case-sensitively, `[^a-z0-9]` does not exclude upper case, so `sidebar`
  matched inside `sidebarSection…` and a whole GitHub-style sidebar was dropped. With `(?i)` the
  boundary excludes upper case as in JS; 120/120 identical after the fix.
- Two of my STEP 3 unit tests expected the wrong thing; the oracle (run directly in node) won both
  times and the tests were fixed, not the code: a skim page omits 0 sections (the BM25 pass adds
  the title section back inside the leftover skim budget), and a budget cut that slices the first
  section open never shows the gap marker (only "[... sección cortada por presupuesto]").

### Speeds (extraction only, all 120 cases, median of 20 runs)

| | Rust (release) | node running the oracle's functions |
| --- | --- | --- |
| median per 120-case pass | 332.2 ms | 445.7 ms |
| min | 321.1 ms | 419.9 ms |

Rust is 1.34x the node oracle on the same work; both benches verify every result against
oracle.jsonl first (0 mismatches). One real fetch of
https://doc.rust-lang.org/book/ch04-01-what-is-ownership.html with query "when is a value dropped":
0.34 s wall clock, 9648 KB peak RSS (/usr/bin/time -v); full output in scratch/web/real_fetch_out.txt
(focus mode, 7 of 12 sections omitted).

### Not done / documented deviations

- No connection to the agent (W3): W2 does not wire the search subcommand to the agent either.
- Deviations documented in the lib docs, none reachable on the corpus: `utf16_slice` rounds a
  boundary inside a surrogate pair down to the pair start (JS keeps a lone surrogate);
  `serde_json` stands in for `JSON.parse` (rejects `1e999`, lone-surrogate escapes and very deep
  nesting); BM25 uses `f64::ln` where JS uses `Math.log` (ULP-level, can only reorder ties).


### W2 search (`dsh-web search QUERY [--max N]`, default 8)

Step 3 probes (30 queries, one request every 2 s per engine, 6 s timeout, no retries, raw in
scratch/web/search/<engine>/) — answered = 200 with a parseable list; hits = opened URL in the first
8 results, host + path, no scheme/www/query/final slash:

| Engine | answered | hits | median results | median time |
|---|---|---|---|---|
| keenable | 30/30 | 11 | 10 | 0.33 s |
| exa | 30/30 | 8 | 8 | 0.45 s |
| bing-rss | 25/30 | 7 | 10 | 0.23 s |
| parallel | 30/30 | 5 | 10 | 0.52 s |

Drop rule (fixed): engines below 24/30 answered are dropped — the keyless pass dropped no engine
by that bar; bing-rss answered 25/30 (5 empty channels), which clears the 24/30 bar. Chosen order (hits, then time): **keenable,
exa, bing-rss, parallel**. Dropped (quota/blocked, no more spend): tavily (429 ip_rate_limit_exceeded
after one answered request), firecrawl (403, VPN/proxy block). Brave/DDG/searxng/anysearch/mwmbl/
marginalia: 0–19/30 answered, below the 24/30 rule.

The default engine of those searches is Bing.

Final command, the 30 queries once each, 3 s apart (raw: scratch/web/w2-run.json/w2-run.log):
answered 30/30 (0 errors), hits 10, queries with at least one hit 9/30, answered median time
0.49 s, max time 2.13 s (query 05). Engine use per query: 21/30 keenable alone (exa returned no
results in that run), 6/30 keenable+exa, 3/30 bing-rss alone (keenable reported "blocked
page" + exa empty → fallback; the keenable answers for queries 02, 19 and 20 were normal result
lists — the parser misread a result that mentions "blocked"/"unavailable" as a blocked page; see W3). One full query output: scratch/web/w2-one-query-output.txt.

Note for exa (W2b, 2026-12-21): the cause of the 24 of 30 empty exa answers is now known — exa answers 200 with a rate-limit notice,
not a result list: `_meta: {"ai.exa/rateLimited": true}`, `isError: true`, and content text "You've hit Exa's free MCP rate limit. Create a free Exa account to get your own usage allowance
and rate limits. No payment method required. Fix: Create API key at https://dashboard.exa.ai/api-keys , and then update Exa MCP URL to this https://mcp.exa.ai/mcp?exaApiKey=YOUR_EXA_API_KEY"
(raw: scratch/web/exa-rate-limited.txt; the probe at 13:13, before the quota was exhausted, answered 8 results on all 30 queries).
The parser hid this message as "Exa returned no results". W2b makes the parser surface the first 120 characters of the engine's text
for any answer that is text but yields no parseable results (exa, keenable, parallel), keeps "returned no results" only for real empty
answers, asks the next engines in the frozen order until two have results (10 s total budget), and builds the exa request once. The block
was not worked around — the keyless exa MCP quota is exhausted; exa is left out of the 10-query verification run via `--skip exa`.

`cargo test --release -p dsh-web` (W2b): 18 unit + 14 parser tests pass (notice rule, raw non-JSON body, really-empty answer);
the 120 ignored oracle cases (`-- --ignored`) pass (120/120 identical); `cargo clippy --release --workspace --all-targets -- -D warnings`: clean.
W2b verification run, queries 0–9 once each, 3 s apart, `--skip exa` (raw: scratch/web/w2b-run.json/w2b-run.log): 10/10 answered, hits 8,
queries with at least one hit 6/10, median time 0.82 s — 9/10 keenable+bing-rss, 1/10 bing-rss+parallel (keenable reported "blocked
page"; the answer was a normal result list — see W3); two engines have
results every query; exa not consulted.

### W3 — the agent can search and read the web through dsh-web

W3 connects the agent to the two commands: `crates/dsh-agent/src/assets/web.txt` (two paragraphs,
`{DSH_WEB}` placeholder) is appended to the developer message only when a `dsh-web` binary sits beside the
current executable (`Conversation::new_with_exe` → `developer_message` in
`crates/dsh-agent/src/conversation.rs`; `web_binary_beside` + `shell_quote`), with the absolute path quoted
shell-safe. No binary → the message and the request are byte-identical to before. Tests: five new ones in
`crates/dsh-agent/tests/web.rs` (byte-identical without a binary, exact message/request with one, spaces
quoted, shared prefix across the two requests of one session, resumed session gives the same bytes).
Tokens added: **146** (engine-tokenizer count on the exact text with the absolute binary path substituted
into `{DSH_WEB}`; 619 bytes). Verified end to end outside the dsh sandbox: two ignored tests in
`crates/dsh-agent/tests/serve.rs` — `bash_fetches_a_page_inside_the_normal_sandbox` (a tiny page served on
127.0.0.1 by the test; the tool result contains the page text; no approval request) and
`real_dsh_web_search_through_the_sandboxed_bash_path` (a real `dsh-web search` through the sandboxed bash
path). Both need `systemd-run` and the user bus — the code under test keeps its normal bwrap sandbox and
the outer dsh sandbox has no user manager, so they are run with `sandbox_permissions: danger-full-access`
outside the dsh sandbox; inside it they fail with "Failed to connect to user scope bus via local transport:
No data available" (rc=1 from `systemd-run`). Both pass outside it (the real search answered 8 results,
`keenable, bing-rss` used; exa rate-limited).

`cargo test --release -p dsh-agent --test serve`: 45 passed, 2 ignored (the two new ones). `cargo test --release --workspace`: all suites green. `cargo clippy --release --workspace`: clean.

After a reply cut by the token limit (`stop_reason` "length") the agent goes on by itself instead of ending the turn: the reply stays as today (its text if any, no tool calls), one user message logged with kind "auto-continue" — "Your last reply was cut by the token limit and nothing after it ran. Do not plan again: take the next action now, in a small step." — and the same turn goes on; a cut reply with no text and reasoning appends "The end of your notes was:" and the last 1500 characters of that reasoning. At most 2 continues in a row per turn, the count resetting after a reply that is not cut; the third ends the turn as today with max-tokens. `exec` inherits it through `run_logged_compacting`.
`agent_loop.rs` adds the per-turn `continues` counter and the `auto_continue_notice` helper in `run_logged_inner`; `session_store.rs` replays the "auto-continue" message into the conversation like the live one and never titles the session nor keeps it in the UserLedger (a `source.kind` other than "user" is skipped for both); `app/src/state.rs` shows it as one muted line per continue, "Reply cut, going on by itself (N of 2)", never a user bubble.
Tests cover (a)–(f): six new/updated in `crates/dsh-agent/tests/replay_loop.rs` (one cut then a normal reply completes; three cuts give two continues then the limit; the count is per turn and resets; a cut reply with tool calls runs none; a replay/title/ledger check), three in `tests/serve.rs` (a cut reply stays in the conversation; a stop during the continued request ends the turn interrupted with no further continue; a session with one continue resumes with byte-identical requests), one in `app/src/state.rs`. `cargo test --release -p dsh-agent`: all suites 0 failed; app tests: 69 passed, 0 failed; clippy and release builds clean.

## Piece B3 — the agent can use the library, and serve keeps its index fresh (2026-12-21)

The agent reads Juan's past work sessions with the bash tool: `crates/dsh-agent/src/assets/library.txt`
(two paragraphs, `{LIBRARY}` placeholder) joins the developer message after web.txt — after developer.txt
when there is no dsh-web — separated by a blank line, with `{LIBRARY}` replaced by the shell-quoted
absolute path of `cli.py`. The binary decides where the library is (`library_folder` in
`crates/dsh-agent/src/bin/dsh-rs.rs`): env `DSH_RS_LIBRARY`, else `$HOME/biblioteca`, only when
`src/cli.py` exists there; an empty `DSH_RS_LIBRARY` turns it off. The folder goes down through
`ServeConfig.library` and `opening_conversation` into `Conversation::new_with_exe(head, exe, library)`;
`Conversation::new` and the tests never look at `$HOME`: without a library passed in, the developer
message and the requests stay byte-identical to before.

When a library is set, `serve` keeps its index fresh (`LibraryRefresher` in `crates/dsh-agent/src/serve.rs`):
`python3 <library>/src/refresh.py` runs detached when serve starts and after each turn ends; never two at
once — a request asked while another runs queues one more behind it — 60 s limit, output discarded, a
failure is one line on stderr and never touches the session; stopping serve or closing the window does not
wait for it.

The app's "Reply cut, going on by itself (N of 2)" followed agent_loop.rs: the count only went back to 0
at turn/start, so a long turn could say "3 of 2". `app/src/state.rs` now resets `auto_continues` on
`tool/call` — a tool call only follows a reply that was not cut (cut replies drop their tool calls), the
mark the app has that agent_loop.rs's `continues = 0` applies.

Tests: seven new in `crates/dsh-agent/tests/library.rs` (no library → the message unchanged;
`Conversation::new` never looks at `$HOME`; both orders with web.txt; a path with spaces shell-quoted;
same prefix in two requests of one session; same bytes after resume), three new in `tests/serve.rs` with a
fake library whose `refresh.py` writes a marker file under an `O_EXCL` lock: refresh runs at serve start
and after a turn (exactly two `RUN` lines), three requests never run two at once (exactly two runs, one
queued behind), a failing refresh changes nothing in the answers; one new in `app/src/state.rs` (cut,
normal, cut, cut in one turn shows 1, 1, 2). `cargo test --release -p dsh-agent`: every suite 0 failed
(serve: 50 passed, 2 ignored; library: 7 passed); app tests: 70 passed, 0 failed. Tokens added: **159**
(engine-tokenizer count on the exact text with the absolute path substituted into `{LIBRARY}`; 640 bytes).

Clippy note: `cargo clippy --release --workspace --all-targets -- -D warnings` fails on three lint errors
in code committed before B3 — clippy 1.95.0's `to_string_in_format_args` twice in
`crates/dsh-web/tests/search_parser.rs` and `unnecessary_to_owned` once in `crates/dsh-agent/tests/web.rs`
(the W3 line, untouched by B3). Without `--all-targets`, and in the app workspace with `--all-targets`,
clippy is clean.

## 2026-12-21 audit: five fixes

- Compaction: the summary request always thinks with reasoning effort "low" (`SUMMARY_EFFORT`, conversation.rs/compaction.rs); the session's own effort never moves and resumed requests stay byte-identical.
- dsh-web: raw JSON output is cut at 10,500 characters with "[... JSON cut at 10500 characters; ask for a narrower URL]" (src/main.rs); lib.rs untouched; the 120 oracle cases still pass.
- File tools: read, write, edit, grep and glob expand a leading "~" or "~/" to $HOME before sandbox and approval see the path; "~user" and a "~" mid-path stay literal (local_tools.rs).
- App: footer elapsed time reads "45s", "10m 01s" or "1h 05m" instead of raw seconds (`elapsed_text`, state.rs).
- App: a task whose "Repo: <path>" names a folder outside the session folder blocks the first Send with one muted warning above the composer; a second Send with the same text sends it and editing the text clears the warning (main.rs).

Checks: dsh-agent 149 passed / 0 failed; dsh-web 43 passed / 0 failed plus the ignored oracle test (120 cases) ok; app 72 passed / 0 failed; clippy clean in both workspaces except the three pre-existing lints noted above; `cargo build --release -p dsh-agent -p dsh-web` and the app release build succeed.

## Compaction: mask old tool outputs before summarizing (2026-12-21)

Research (JetBrains; NeurIPS 2025 DL4C; arXiv 2508.21433) finds that masking old tool outputs
matches LLM summarization at about half the cost, so compaction now masks before it ever reaches
for a model. Two changes in `crates/dsh-agent`:

- **The summary keeps the session effort** (`compaction.rs`): `SUMMARY_EFFORT` is gone. Qwen4's
  chat template puts "Reasoning effort is set to X." in the first system message
  (`crates/engine-prompt/src/encoder.rs:63`), so a summary sent at a different effort shares no
  prefix with the session and the provider must re-read the whole conversation. The summary now
  reuses the session's effort, making it a genuine prefix of the last request, and
  `SUMMARY_MAX_TOKENS` rises 8192 → 16384 so thinking cannot eat the whole budget. This undoes
  the effort change from the "2026-12-21 audit: five fixes" section above.
- **Masking before summarizing** (`compaction.rs`; order when above the trigger: prune → mask →
  summary only if still needed): every tool result outside the opening messages and outside the
  retained tail that is longer than 600 chars and not already pruned or masked is replaced in
  place by its first 300 chars + a marker pointing back at the original. Assistant text,
  reasoning, tool calls and user messages are never touched. The plan is priced with the same
  tokens-per-byte ratio as the prune; if prune + masking alone bring the estimate to 90% of
  `compact_at` or below, they are applied and no summary call is made. Logged with the existing
  compaction/prune event plus `"mode": "mask"` (existing prunes get `"mode": "trim"`);
  `session_store` rebuilds it, so a resumed session's next request is byte-identical.

### STEP 3 — replay on the real session logs (no model)

`scratch/compaction/replay.py` re-reads the real `~/.local/share/dsh-rs/sessions` logs that carry
`compaction/start` events and, for each compaction point, prices today's prune and the new masking
against the conversation as it stood just before the point. COMPACT_AT=107520, tail ratio 0.17, so
the "≤90%" target is 96768 tokens. Snapshot of the live logs at 2026-12-21 ~17:51 (session 45d7ef29
was still being written; counts may grow):

| session | pt | time | estimate | prune freed | mask freed | ≤90% w/o summary | summary | failed |
|---|---|---|---|---|---|---|---|---|
| 0347b9ba | 1 | 16:25 | 107676 | 6003 (2) | 35073 (40) | yes | 40.5s | no |
| 0347b9ba | 2 | 16:34 | 109725 | 0 (0) | 21075 (46) | yes | 33.3s | no |
| 13f76250 | 1 | 15:04 | 109920 | 0 (0) | 26426 (35) | yes | 46.6s | no |
| 13f76250 | 2 | 15:12 | 111077 | 0 (0) | 22758 (61) | yes | 40.8s | no |
| 395e7a74 | 1 | 15:26 | 115130 | 1713 (1) | 29672 (35) | yes | 42.1s | no |
| 395e7a74 | 2 | 15:32 | 121474 | 6951 (2) | 12757 (24) | no | 148.1s | YES — the summary hit the token limit |
| 395e7a74 | 3 | 15:35 | 112344 | 0 (0) | 13143 (25) | no | 110.5s | no |
| 45d7ef29 | 1 | 16:51 | 107987 | 2562 (2) | 24299 (28) | yes | 80.9s | YES — the summary called a tool |
| 45d7ef29 | 2 | 16:53 | 111378 | 0 (0) | 25447 (31) | yes | 127.7s | YES — the summary called a tool |
| 45d7ef29 | 3 | 16:55 | 110398 | 0 (0) | 25445 (31) | yes | 147.8s | YES — the summary called a tool |
| 45d7ef29 | 4 | 16:58 | 109971 | 0 (0) | 25432 (31) | yes | 25.5s | no |
| 45d7ef29 | 5 | 17:04 | 118272 | 5274 (4) | 16872 (28) | yes | 100.9s | no |
| 45d7ef29 | 6 | 17:11 | 107910 | 7395 (5) | 18676 (17) | yes | 115.8s | YES — the summary hit the token limit |
| 45d7ef29 | 7 | 17:15 | 110531 | 0 (0) | 20965 (19) | yes | 38.1s | no |
| 45d7ef29 | 8 | 17:22 | 107680 | 4680 (4) | 17266 (25) | yes | 74.3s | no |
| 45d7ef29 | 9 | 17:30 | 109071 | 0 (0) | 20533 (29) | yes | 52.6s | no |
| 45d7ef29 | 10 | 17:36 | 113043 | 4034 (3) | 21591 (30) | yes | 47.0s | no |
| 45d7ef29 | 11 | 17:43 | 110834 | 4792 (1) | 8183 (15) | no | 33.4s | no |
| 45d7ef29 | 12 | 17:49 | 107674 | 978 (1) | 10447 (23) | yes | 52.3s | no |
| b6e94490 | 1 | 16:02 | 116684 | 18133 (9) | 18742 (24) | yes | 101.6s | no |
| b6e94490 | 2 | 16:11 | 108455 | 878 (1) | 26172 (38) | yes | 51.4s | no |
| dd26637b | 1 | 15:50 | 114625 | 7522 (2) | 25613 (27) | yes | 36.3s | no |

total compaction points: 22, reached ≤90% with prune+masking alone: 19, failed summaries: 5

19 of 22 compaction points would have stayed at or below 90% of the window with prune + masking
alone — no summary call at all. The three that would not: 395e7a74 #2 and #3, and 45d7ef29 #11.
Of the five failed summaries, four are avoidable by masking (45d7ef29 #1, #2, #3 "the summary
called a tool", and #6 "the summary hit the token limit"); one (395e7a74 #2 "the summary hit the
token limit") is not.

The three back-to-back `45d7ef29` failures — #1, #2 and #3 at 16:51, 16:53 and 16:55, each "the
summary called a tool", costing 80.9s, 127.7s and 147.8s — are what the retry wait addresses: after
a failed summary the loop asked for another one at every step above the trigger, spending minutes on
summaries that kept failing. The `Compactor` now marks the conversation's size at a failed summary
and asks for no second summary until it has grown by 8192 tokens (`SUMMARY_RETRY_GROWTH_TOKENS`),
logging one line when the wait holds a step; two steps in a row above the trigger after a failure
make no second summary call.

Sources: arXiv 2508.21433 (masking tool outputs ≈ LLM summarization at about half the cost);
JetBrains; NeurIPS 2025 DL4C.

Checks: `cargo test --release -p dsh-agent` every suite 0 failed (compaction 21 passed, replay_loop
12, session_log 7, serve 50 passed / 2 ignored, plus the rest); app tests 72 passed / 0 failed;
`cargo clippy --release --all-targets` exits 0 in both workspaces (the three pre-existing lints
above are the only warnings, all in untouched test files); `cargo build --release -p dsh-agent`
succeeds.

## Task list: todo_write (2026-12-21)

dsh's `todo_write` tool, ported byte for byte: the name, description, JSON schema and result
text (`Updated todo list: {p} pending, {i} in progress, {c} completed.`) match dsh's
`packages/todo/tool-todo` exactly. The list belongs to the session; a resumed session rebuilds
it from its log the way dsh's restore does ("Context compaction removed your todo list from
view..."). It is enabled for serve and exec the way web.txt and library.txt are: the binary
turns it on and passes it down, and with it off every request stays byte-identical, so all
recorded fixtures pass unchanged. The window shows a task-list card above the composer — one
line per item (✓ done, ▶ in progress, ○ pending), the done count in the header ("3 of 7"),
foldable to its header and hidden when the session has no list.

Tokens added: 189. Measured with crates/engine-tokenizer over a real request
(scratch/todo/count-tokens): without the tool 2015 tokens, with it 2204; the tool definition
alone is 889 bytes / 189 tokens.

Divergence from dsh: dsh also has a periodic reminder that re-injects the current list into the
conversation every `intervalSteps` steps (default 64). That reminder is implemented and tested
as a pure module (render + truncate) but is not wired into the agent loop: dsh ships it disabled
by default and the loop has five entry points, so wiring it was left out of scope. The
restore-on-resume path is wired and tested. (2026-12-21: the reminder is now wired — see the
note at the end of this file.)

Checks: `cargo test --release -p dsh-agent` 173 passed / 0 failed; app tests 79 passed / 0
failed; `cargo clippy --all-targets` exits 0 in both workspaces (the three pre-existing lints
are the only warnings); `cargo build --release -p dsh-agent` and the app release build succeed.

## Compaction: policy B simulation (2026-12-21)

**Question.** Masking rewrites old tool results and breaks the model server's prompt cache
from the first masked message on: the next request re-reads everything after it (real session
e7f4c1ca…: after the masks at 18:20 and 18:28 the next requests had 61459 and 63070 new
tokens and took 12.6 s and 21.3 s). Masking only down to 90% of compact_at makes it happen
again within minutes (5 compaction points between 18:20 and 18:31). Policy B was proposed:
when above the trigger, mask every eligible result except the newest 8 tool results (ignore
the 17% tail for masking only), aiming at 70% of compact_at; summary only if still above 90%.

**Rule, fixed before measuring.** Keep B only if it re-reads fewer total tokens AND makes no
more summary calls than A, over all logs.

**Method.** `scratch/compaction/replay.py --sim` replays every real session log and simulates
both policies over the whole session. Logs: a frozen snapshot of ~/.local/share/dsh-rs/sessions
(scratch/compaction/logs-snapshot/, 35 logs — the live log of the running session grows between
runs); 8 logs carry compaction events. Both policies get the same fake checkpoint (10.4 KB, the
median of 25 real checkpoints). Cache model: any rewrite of the conversation invalidates the
cache past the fixed 2585-token prefix, so the re-read after an event is the conversation size
after it; the task's literal model (re-read past the first masked message) is printed beside it
and gives the same decision. A = today: above the trigger, mask outside the retained tail until
at or under 90% of compact_at, summary if still above. B = as proposed above. B2 = the literal
reading of "newest 8 tool results": protect exactly the newest 8 result messages (older results
of the same assistant get masked too); the summary stops at their assistant boundary so no pair
is orphaned.

| session | A events | A re-read | A summaries | B events | B re-read | B summaries | B2 events | B2 re-read | B2 summaries | B under 0.7 | B2 under 0.7 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 0347b9ba | 2 | 154306 | 0 | 2 | 152233 | 0 | 2 | 152233 | 0 | 1/2 | 0/2 |
| 13f76250 | 3 | 171358 | 1 | 3 | 174804 | 1 | 3 | 174804 | 1 | 1/3 | 0/3 |
| 395e7a74 | 7 | 422620 | 6 | 7 | 505712 | 5 | 7 | 502448 | 6 | 1/7 | 0/7 |
| 45d7ef29 | 9 | 573462 | 4 | 13 | 739551 | 7 | 13 | 739551 | 7 | 1/13 | 0/13 |
| 5415559c | 3 | 116686 | 2 | 3 | 187103 | 1 | 3 | 187103 | 1 | 0/3 | 0/3 |
| b6e94490 | 2 | 156295 | 0 | 2 | 152338 | 0 | 2 | 152252 | 0 | 1/2 | 0/2 |
| dd26637b | 1 | 68401 | 0 | 1 | 70160 | 0 | 1 | 70160 | 0 | 0/1 | 0/1 |
| e7f4c1ca | 10 | 493891 | 5 | 10 | 508989 | 5 | 10 | 508888 | 5 | 1/10 | 0/10 |
| TOTAL | 37 | 2157020 | 18 | 41 | 2490891 | 19 | 41 | 2487439 | 20 | 6/41 | 0/41 |

task's literal model (re-read past the first masked message): A 1116745, B 1406093, B2 1366878

RULE: keep B only if it re-reads fewer total tokens AND makes no more summary calls than A.
  B : re-read 2490891 < A 2157020: NO; summaries 19 <= A 18: NO
  B2: re-read 2487439 < A 2157020: NO; summaries 20 <= A 18: NO
DECISION: KEEP A (no variant of B satisfies the rule)

**Decision: KEEP A.** B fails the rule on both counts: it re-reads 2490891 tokens against A's
2157020 (+15.5%) and makes 19 summary calls against 18. B2 fails too (2487439; 20 summaries).
The task's literal re-read model gives the same verdict (A 1116745 vs B 1406093). No code
change in crates/dsh-agent/src/compaction.rs.

Why B loses: (1) the newest 8 tool results often span more than the 17% tail (~18.3K tokens),
so B protects more than today's tail, masks less, and re-triggers sooner — in 45d7ef29 it made
13 masking events against A's 9. (2) After a summary the conversation can hold fewer than 8
tool results in total, so B masks nothing and summarizes again straight away (45d7ef29: three
consecutive summaries at 16:53, 16:55, 16:58; one pass had 0 maskable items). (3) The 70% aim
is rarely reachable: only 6 of B's 41 masking passes landed at or under the target — the 8
protected results alone often exceed 70% of compact_at.

**Fidelity.** Simulated policy A against the real log e7f4c1ca: all 10 events at the right
times (18:20…18:57), right kinds (mask, mask, summary, mask, summary, mask, summary, mask,
summary, summary), right item counts, and predicted re-reads within ±10% of the real requests'
inputTokens (62175 vs 61459; 76794 vs 73410; 23810 vs 23051; 67963 vs 63070; 24063 vs 26153;
80691 vs 76920; 23606 vs 23985; 81926 vs 78613; 28307 vs 31403; 24555 vs 23585). One known
divergence: in 395e7a74 the real summaries failed (the simulation assumes they succeed).

**Tool location.** replay.py and the snapshot live under scratch/compaction/ (gitignored, not
committed). Reproduce with: `python3 scratch/compaction/replay.py --sim
scratch/compaction/logs-snapshot`.

## Background commands: run_in_background and job_output (2026-12-21)

**What.** The bash tool description offers `run_in_background` and the job tools, but the engine
answered `run_in_background is not available in dsh-rs yet` and there was no `job_output`: the
model was offered a tool that fails. dsh's background commands are now in, like for like. `bash`
with `run_in_background` starts the command as a session job and answers dsh's `started background
job <id>`; `job_output`, `job_kill` and `job_list` (tool-jobs) read, stop and list the session's
jobs, byte for byte. A foreground `bash` past its timeout is promoted to a job with dsh's
`[still running after <ms>ms; moved to background job <id>]`. Jobs belong to the session and are
killed when the session's owner goes (`signal: SIGTERM; owner disposed`); output is capped as in
dsh (64 KB kept in memory, spill to files). The window shows a background job's row with its exit
code when it ends, and a `N jobs running` footer line while any job runs.

**Gate.** The job tools join `tools.json` only with `background_jobs` on (the `web.txt` pattern),
so the recorded asset stays byte-identical when it is off.

**Checks.** `cargo test --release -p dsh-agent -p dsh-exec`: 198 passed, 0 failed, 16 ignored (the
live background tests need systemd-run and bwrap, unavailable this session). App tests: 88 passed.
Clippy exits 0 in both workspaces (app clean; the main workspace keeps a few style warnings). Both
release builds done. The live end-to-end check could not run in this session: the session's bash
backend still answers `run_in_background is not available in dsh-rs yet` (it predates this change)
and the exec sandbox is down (bwrap has no user namespaces; systemd-run times out). Juan has to
check the window.

**Lost kill fixed (2026-12-21, second pass).** The live suite now runs outside the sandbox and
caught a lost kill: `job_kill` right after the start left the job `stopping` forever. Cause:
`kill_scope` ignored `systemctl kill`'s exit status, and a scope whose cgroup is not populated
yet exits 0 while signalling nothing (measured: 9/10 rounds exit 0 with an empty cgroup, 1/10
`Unit … not loaded`). Fix: `kill_scope` reports delivery; `BackgroundCommand::kill`,
`kill_escalated` and `kill_and_collect` retry every 50 ms for up to 2 s and then signal the child
pid directly, never a child that already exited. Three live tests also expected a settled job to
leave `job_list`; dsh keeps settled records until the session ends (jobs-local `list` returns the
whole store, only disposal `drop`s), so they now wait for the `completed`/`killed` status, and the
promoted-job test strips the `]` from its id. `tools/stress.sh` gained `--ignored` and fails with
a clear message when a run executes 0 tests. Live result:
`cargo test --release --no-fail-fast -p dsh-exec -p dsh-agent --test background --test local_tools
-- --ignored --test-threads=1`: 15 passed, 0 failed (6 background, 9 local_tools); the normal
suites stay green (198 passed, 0 failed).

## E4c-3 - the Rust server with the real engine (2026-12-21)

`engine-server` in front of the real Basalt 0.9.0 engine, against Basalt's own Python server. Harness:
`tools/e4c3.py`, run under `tools/gpu_check.sh` (stops production, always restores it). 20 recorded
requests (167 to 94,835 prompt tokens, 4 without tools, 16 with), temperature 0, at most 256 output
tokens, a fresh server for every pass. Raw data: `scratch/gpu/b3-*`, `scratch/gpu/b5-out`,
`scratch/gpu/b5b7`, `scratch/e4/e4c3-*`.

**B1 - flags.** Production's engine child: `basalt --serve --model ... --max-context 131072 --kv int8
--drafter dflash2 --max-running 1 --vision --gpu 0 --grammar on`. All 14 fields of `ORACLE_SERVER`
match production.

**B3 - identity.** No byte-identity can be shown on live output: Basalt is not identical to itself.
In production mode it chooses by measured time which experts run on the GPU and which on the CPU, and
the two round differently (its docs, `--reproducible`), so greedy text changes from run to run.

| pairs of passes | reply equal, mean of 20 | SSE body equal, mean of 20 |
|---|---|---|
| Basalt - Basalt (6 pairs) | 8.0 | 3.8 |
| Rust - Rust (3 pairs) | 7.3 | 3.3 |
| Rust - Basalt (12 pairs) | 7.7 | 3.3 |

- B3 proper: Rust vs Basalt 3/20 SSE bodies identical, Basalt run 1 vs run 2 also 3/20. First
  difference: request 0016, reasoning token " data" (Rust) against " library" (Basalt); Basalt's own
  runs split on the same request a little later (" could" against " a").
- Normalization: that of `recorded_sse_real.rs` plus the eight clock fields of `timings`.
- Prompt tokens and cached tokens are equal for all 20 requests in all 7 passes.
- What each server sends to the engine (both on a stub engine, no GPU: `tools/e4c3.py commands`): the
  PROMPT and BGEN bytes are identical for 20/20. One harmless difference: with the stub, Basalt sends
  no BSTOP after a run that ended by itself; ours always does.
- Not tested: both sides with `--reproducible`, the one mode where equal text could be demanded.

**B4 - speed.** 3 passes per side, 60 requests each (decode: replies of 32 tokens or more).

| | first token, median / max | decode tok/s, median / max | total, median / max |
|---|---|---|---|
| Rust | 3.53 s / 16.18 s | 147.2 / 194.7 | 4.34 s / 18.06 s |
| Basalt | 3.52 s / 17.82 s | 148.5 / 192.0 | 4.37 s / 19.57 s |

No measurable difference.

**B5 - cancel.**
- (a) Closed after the first tokens: the engine ended the run 3 ms later; the next request was
  answered correctly (equal to its reference).
- (b) Closed 1.5 s into a 69,879-token prefill with nothing cached: BSTOP went out at once, but the
  engine read the whole prompt and sent BDONE **13.3 s** after the close. The next request was correct,
  but its first token took 16.0 s.
- Cause: BSTOP only acts on a slot that is already decoding. Basalt's Python server sends `STOP`
  during a prefill (serve/engine/process_batch.py:510), which sets the flag the read loop checks
  (src/program/serve/protocol.cpp:442). The E4c-2b notes missed it. **Done in the E5 cancel work
  below:** `STOP` before the request's BADM, `BSTOP` after it.

**B6 - PMATCH.** The rule "ask once more when the answer is 0:0" is wrong, and harmless. Basalt asks
again only when a slot changed since its last PMATCH (`epoch != slot_epoch`, process_batch.py:67). In
the recording, handles 12 and 20 were asked while another request ran, and again after it ended: the
second answers (0:172, 0:1260) differ only in what the slot holds. A server that runs one request at a
time never needs it. On the real engine only the first request got 0:0, so the re-ask never fired.

**B7 - end to end.** `dsh-rs exec --base-url http://127.0.0.1:8297/v1` answered in 9.6 s: 4 steps, 3
tool calls, model 8.3 s (3287, 1225, 871 and 2924 ms), tools 1.3 s, 23,468 prompt and 726 output
tokens. It named the 14 crates and described engine-server correctly, but not in 3 lines, and it
corrected its own count (12, then 14) in the answer.

## E5 recordings - what Basalt does, for building the engine core without a GPU (2026-12-21)

Files, formats and checks: `docs/e5-recordings.md`. Data: `scratch/e5/` (not in git). Every recording has a CPU check:
`python3 tools/e5read.py all`.

Baseline, production mode, one run per size, 256 greedy tokens:

| prompt tokens | first token (s) | prefill (tok/s) | decode (tok/s) | expert hit rate, decode | drafts accepted | VRAM (MiB) |
|---|---|---|---|---|---|---|
| 499 | 0.50 | 1133 | 193 | 93.9% | 187/275 (68%) | 15191 |
| 4067 | 1.34 | 3157 | 273 | 92.5% | 215/240 (90%) | 15193 |
| 31018 | 6.85 | 4579 | 120 | 95.2% | 175/280 (62%) | 15193 |
| 100208 | 18.35 | 5515 | 102 | 91.2% | 144/282 (51%) | 15193 |

- **The instrumented copy equals the original**: with `--reproducible`, same tokens and same top 20 log-probabilities,
  byte for byte, on 4 prompts (first build) and 3 prompts (final build).
- **C1 is an exact reference**: two `--reproducible` runs gave the same tokens, logits, layer tensors, expert placement
  and swaps.
- **Expert misses in decode always ran on the CPU**; none was copied to VRAM for the step that needed it.
- **A prefix is reused only up to a saved checkpoint** (the end of a user turn), because the model has recurrent state.
  A next turn reused 32,745 tokens (first token 0.13 s, or 0.51 s from RAM). Two prompts sharing the same 32.7K tokens
  but differing inside the message reused none, and neither did a changed first system message.
- **Cancel during a prefill**: `STOP` ends it in 2.5 s, against 13.3 s with `BSTOP` only (B5b). The run then ends with
  `BADM 0 0`, not `BDONE`. `engine-server` was not changed at the time of this recording (the cancel
  section below implements it).

## engine-server: STOP cancels a run during prefill (2026-12-21)

Closes the E4c-3 B5 open item, from the E5 recording `scratch/e5/c2/python/` (lines copied in
`scratch/e4/notes-stop.md`). What changed in `engine-server`:

- Before the request's BADM a cancel sends `STOP`; after it, `BSTOP 0`. The decision is made under the
  same lock that protects `active_run`, so a cancel can never pick the wrong phase or touch the next
  request: a `STOP` written before activation is flushed by the activation block, and once the BADM is
  read the run counts as decoding.
- `BADM <slot> 0` is accepted as the end of a cancelled run: the driver answers with `PFREE <slot>`
  and returns (no BDONE, no SSE tail), exactly as the recording shows.
- The "ask PMATCH once more on 0:0" rule is gone (E4c-3 B6): PMATCH is asked once per request.
- `tools/replay_engine.py` now implements the recording's cancel semantics: `STOP` ends a simulated
  prefill early with `BADM 0 0` and no BDONE; `BSTOP` during prefill is a no-op; a `STOP` at any other
  time never cancels the next request.
- Three new replay tests (ignored, run with the oracle): cancel during prefill sends `STOP` and the
  next request is byte-identical to the recording; cancel while decoding sends `BSTOP` and no `STOP`;
  a cancel at the prefill/decode boundary never breaks the next request. The http prefill-disconnect
  test now expects `STOP` (2 ms after the close) and no `BSTOP`. The `e4c3.py commands` check stays
  20/20 on the stub engine.

**Real engine check (2026-12-21, `scratch/gpu/b5-stop-out`):** B5a and B5b ran on the GPU under
`tools/gpu_check.sh`. B5b: a cancel 1.5 s into a 69,879-token prefill — `STOP` ended the run with
`BADM 0 0` **1.68 s** after the close, against 13.3 s with `BSTOP` only; the next request was
answered correctly (equal to its reference), its first token in **2.93 s**, against 16.0 s. B5a: a
cancel while decoding — the engine ended the run **3 ms** after the close.

## Task list: the reminder, and never show a stale item as running (2026-12-21)

In a real 170-step session the model stopped calling `todo_write` at step 2 of 4: it finished
all the work, but the window still showed "1 of 4" with step 2 in progress. Two fixes.

**The reminder is wired** — the module was written and tested but not wired (see the note above).
dsh puts the reminder in the conversation as one more user message with source kind
`todo-reminder`, and resets its counter when the reminder is injected, when a `todo_write`
lands, and when a new turn starts. Here it fires after 40 steps without a `todo_write`
(`REMINDER_INTERVAL_STEPS`) and once after every compaction, mask or summary, only when todo is
on and the list has unfinished items. It is appended at the END of the conversation — earlier
messages keep their bytes, so the prompt cache keeps its prefix — logged in the session like
dsh does (`user_message` with kind `todo-reminder`), and a resumed session rebuilds the counter
from the replayed messages. The loop's entry points all funnel into `run_logged_inner`; the
injection sits in one shared place there (`inject_todo_reminder`), and the interrupted-turn fold
counts the reply it records. With todo off every request stays byte-identical: the recorded
fixtures pass unchanged, and a test runs the same script twice — plain tools against the wired
wrapper with an unfinished list left in the state — and compares the requests byte for byte.

Tokens added: 168–180. Measured with crates/engine-tokenizer over the rendered reminder
(scratch/todo/count-reminder): a 1-of-4 list renders 730 chars / 180 tokens; the 1-of-3 list of
the tests renders 700 chars / 168 tokens; the prefix alone is 130 tokens.

**The window never shows a stale item as running.** When a turn ends (or the connection dies)
with the list still unfinished, the card goes stale: the in-progress item takes the neutral mark
(○) and the header reads "1 of 4 - not updated". The next `todo_write` or a new turn returns it
to normal.

Checks: `cargo test --release -p dsh-agent` 201 passed / 0 failed / 11 ignored (8 new in
tests/todo_reminder.rs); app tests 94 passed / 0 failed (6 new); `cargo clippy --all-targets`
exits 0 in both workspaces (the three pre-existing lints are the only warnings); both release
builds succeed.

## Notifications and desktop icon (2026-12-21)

The app now says so when something happened while its window was not looked at,
and it can be launched from the desktop menu with its own icon.

**Notifications** (`app/src/notify.rs`, decided in one pure function). The
decision takes the event and whether the window was active and returns the
notification or nothing — with the window active nothing goes out. A finished
turn notifies "Done" plus the session title and the elapsed time; a turn ended
by a limit, by an error, or by the engine dying says which; an approval asks
"Needs your permission" plus the request's target — the exact command for bash,
the resolved path for edit/write — clamped to 100 characters and one line. The
user's stop and the automatic continues never notify; at most one notification
per event (one `turn/end` per turn, one new approval card, one death). A
notification carries no reasoning and no file contents: the approval text is
the target, never the call's arguments.

**What GNOME 50 keeps** (tested on this desktop, 2026-12-21, four
notifications): every notification linked to the installed app — app name
`dsh-rs` or the `desktop-entry=dsh-rs` hint — does not stay in the
notification list; the one with app name `RS window` and no hint does. So the
app sends `--app-name "RS window"` and never a desktop-entry hint, and
`--icon` with the installed icon's absolute path
(`~/.local/share/icons/hicolor/scalable/apps/dsh-rs.svg`) only when that file
exists. Every send carries `--print-id`, and a "Done" carries `--replace-id`
with the previous "Done"'s id, so a new "Done" replaces the previous one
instead of stacking; a permission request keeps its own id and is never
replaced by a "Done". `notify-send` is spawned without a shell and only a side
thread waits on it, so the window never blocks; a missing binary or a failed
spawn is one log line and the run goes on. Only live events notify — opening a
session from the sidebar folds its log silently.

**One log line per notification event** in `~/.local/state/dsh-app/serve.log`:
time, event kind, window active yes/no/unknown, sent or not, and notify-send's
exit code and stderr — never titles, commands or notification text. An active
state that cannot be read is treated as not active and logged "unknown".
`dsh-app --test-notification` sends one "Done" through the same send path,
prints notify-send's exit code and stderr, and exits without opening a window.

**Desktop icon.** `app/assets/dsh-rs.svg` is an original terminal-prompt icon
(the app's cyan `#22E4F2` and pink `#FF2E88` on the base `#050E14`; no brand
mark). `tools/install_desktop.sh` writes `~/.local/share/applications/dsh-rs.desktop`
and the icon under `~/.local/share/icons/hicolor/scalable/apps`, with an
absolute path to `app/target/release/dsh-app`; running it twice changes nothing
(identical content is left untouched, mtime included), and `--uninstall` removes
only those two files. The window's app id is `dsh-rs` (`WindowOptions.app_id`),
matching the desktop file, so the dock shows the icon (Wayland xdg_toplevel
app_id, X11 WM_CLASS + StartupWMClass).

**Menu launch without PATH.** The engine lookup walks up from the executable
(`app/target/release/dsh-app` -> the repo root's `target/release/dsh-rs`), so
the menu launch — which has no terminal PATH — finds the engine; the walk-up is
now a pure function (`find_server_above`) with three unit tests. Verified on the
real binary: `env -i` (no PATH, no DISPLAY) started the app and it spawned
`/home/jkzero/dsh-rs/target/release/dsh-rs serve`.

Checks: app tests 116 passed / 0 failed (`cargo test --release`, 9 new this
round in notify.rs: exact arguments and no desktop-entry hint, the replace-id
chain, active / not-active / unknown, event kinds, the log line, the UTC time,
the icon, the print-id); `cargo clippy --all-targets` in app exits 0 with no
warnings; the app's release build succeeds (`app: cargo build --release`).

## Piece 11 — file changes per turn, in colour (2026-12-22)

After each turn the window shows which files changed and the added and removed
lines, in colour, including changes made by bash commands.

**Snapshots** (`crates/dsh-agent/src/snapshot.rs`). Each turn takes two snapshots
of the session folder with the `git` program driven against a *private* git dir
(`~/.local/share/dsh-rs/snapshots/<fnv1a64 of the folder path>`, mode 0700,
reused between turns): `git add -A` then `git write-tree`. The env is
`GIT_DIR`/`GIT_WORK_TREE`/`GIT_CONFIG_GLOBAL=/dev/null`/`GIT_CONFIG_NOSYSTEM=1`
and the flags `core.fsmonitor=false`, `core.hooksPath=/dev/null`, so the
project's own `.git` is never read for config nor written (a test checks it is
byte-identical before and after). `add -A` respects the project's `.gitignore`.
A snapshot has a 2 s deadline; on timeout, error, or when the folder is `$HOME`
or `/` there are no changes for that turn — one log line, never a failed turn —
and a killed git leaves no stale `index.lock`. The diff is `git diff` between
the two trees, capped at 200 files, 400 diff lines per file and 300 KB total,
with a clear cut mark.

**Serve** (`crates/dsh-agent/src/serve.rs`). The start snapshot is taken before
the first tool runs and without delaying the first model call; the end snapshot
runs after the turn, including when it is stopped or fails. The two trees are
diffed and sent as a `session.changes` notification (turn, files with status,
added, removed, and the unified diff). Nothing is added to the session log's
event types and nothing reaches the model — its requests stay byte-identical.
Each report is also saved beside the session log (`changes/turn-N.json`, mode
0600) so an old session shows its cards again; `session/events` returns them.

**Window** (`app/src/`). A folded card at the end of the turn reads "N files
changed  +A -R"; unfolding shows one row per file with its status and counts,
and clicking a file shows its diff — green for added, red for removed, neutral
for context, monospace, in the theme's diff palette (`theme.rs` guards every
text colour at ≥ 4.5:1 contrast). No card when nothing changed, and only the one
open file's diff is rendered, so a large diff does not slow scrolling. Reopening
an old session folds its saved reports back into the transcript.

**Measured in this repo** (throwaway example, deleted after; 234 tracked files,
~5 MB working tree, `target/` and `scratch/` gitignored):

| snapshot | time |
| --- | --- |
| first (cold — creates the git dir) | 123 ms |
| later (warm, unchanged tree) | 21 ms |
| end snapshot after a file changed | 21 ms |
| diff of the turn | 32 ms |

Disk used by this repo's snapshots: 2.6 MB
(`~/.local/share/dsh-rs/snapshots/d7fd2d2f8fc59a2d`). The start snapshot's
123 ms cold / 21 ms warm is the whole cost added before the first model call.

Checks: `cargo test --release -p dsh-agent` 216 passed / 0 failed (13 new in
tests/snapshot.rs; 2 new serve tests for the notification and the reopen path;
11 ignored are the pre-existing live tests that need systemd-run/bwrap);
`cargo test --release` in app 130 passed / 0 failed (14 new: eight
parsing/state tests, four diff-colour contrast tests, two layout tests);
`cargo clippy --all-targets` exits 0 in both workspaces with no new warnings;
both release builds succeed.

## 2026-12-22 audit — folder warning, last folder, reasoning loops

Three fixes. The first two are in the app; the third was calibrated on real data
and, per the task's escape clause, not wired.

**Folder warning** (`app/src/main.rs`). The "Repo: <path>" warning now ends the
path at the first comma, whitespace or line end — a path in quotes or backticks may
hold spaces and ends at its closing character — and drops a trailing period. It used
to take the whole rest of the line, so "Repo: ~/dsh-rs, branch main, HEAD x" warned
in the right folder. The silence rule is flipped: silent only when the session folder
is the named folder or is inside it (before, a session in $HOME passed whenever the
named folder was a sub-folder of it). The message names only the two paths.

**Last folder** (`app/src/last_folder.rs`). Started from the desktop icon the app
opened in $HOME, because its working directory is $HOME. The last folder used in a
new session is now remembered in `~/.local/state/dsh-app/last-folder` (atomic
tmp+rename) and used as the default when the app starts with no explicit folder and
its working directory is $HOME or /. A terminal start in another folder wins, as
before; a remembered folder that no longer exists falls back to $HOME.

**Reasoning loops — measured, not wired** (`crates/dsh-agent` unchanged). Replayed
the reasoning of every assistant message under `~/.local/share/dsh-rs/sessions`
(read only): 536 messages of at least 4000 chars, the tail of 4000 chars checked
every 500 from char 4000 (9013 check positions); 530 went on to produce a tool call
or an answer and 7 were cut at 16384 tokens (2 are both). Known loops: 45d7ef29
step 372 (59903 chars) and 33b4ec04 step 549 (53021 chars).

| predicate | catches 372 | catches 549 | produced steps stopped |
|---|---|---|---|
| spec-faithful: distinct≤0.10 ∧ mx≥30 ∧ short≥0.90 | — | char 20000 | 0 |
| loose: short≥0.85 ∧ distinct≤0.40 ∧ n≥20 | char 33000 | char 16500 | 38 |
| two-branch: dense ∨ (loose ∧ cps≥27) | char 31500 | char 20000 | 0 — margin 0.33 |

An exhaustive sweep of 36864 single conjunctions over 8 tail features found none
that catches both loops while stopping no produced step. The two loops are different
phenomena. 549 is the "same few short sentences" the task describes (distinct
0.06–0.10, one sentence 57–63 times, mean 2.1–2.3 words) and a spec-faithful
predicate catches it with 0 false stops. 372 is a diverse medium-sentence loop
(distinct 0.40–0.44, max repeat 11–12, mean 4.2–4.3 words) that is not "mostly the
same few short sentences". Catching 372 needs either a loose predicate that also
stops 38 produced steps — 33 of them recovered loops in session e7f4c1ca whose tails
carry stronger loop signatures than either known loop (max repeat up to 71) yet went
on to produce tool calls — or a two-branch detector whose loose branch needs
cps≥27, a margin of 0.33 chars/sentence over the highest produced loop (26.67) while
372's own cps dips to 26.5 in the firing region: overfit to the corpus and against
the short-sentence spec. No reasoning-tail feature separates recovered from
non-recovered loops, because recovery is not visible in the tail. The detector was
therefore not wired.

## 2026-12-22 /compact — compact a session on demand

"/compact" in the window compacts the current session on demand;
"/compact <text>" also tells the summary what to preserve. Automatic compaction
is unchanged: same requests, triggers and events, byte-identical.

- `compaction.rs`: `compact_now` applies the prune/mask plan whatever the
  estimate, then summarises what remains with the same tail, user ledger and
  events. It ignores a failure mark, yet a failure still sets it and a success
  clears it; works with no estimate yet (a reopened session); returns
  Done(tokens before/after), NothingToCompact or Failed(reason). User text goes
  at the end of COMPACTION_INSTRUCTION as "The user asked to preserve in
  particular: <text>"; without it the instruction is byte-identical. Nothing
  before the tail — or a range holding only an earlier checkpoint — returns
  NothingToCompact without a model call unless the user gave text.
- `serve.rs`: a "session/compact" method (sessionId + optional instructions)
  runs through the same work queue as prompts, so it waits for a running turn
  and later prompts wait for it; it is not a user turn, and session/interrupt
  cancels it leaving the conversation valid. The reply carries the outcome and
  tokens before/after, using the session's own model and effort.
- `app/src`: a send that is exactly "/compact" or starts with "/compact " (or a
  line break) calls session/compact; "/compactar" and a mid-text "/compact" are
  normal messages. The footer shows the compacting state with elapsed time and
  Stop works; on completion one muted line reports "Compacted: X → Y tokens",
  "Nothing to compact yet" or "Compact failed: <reason>", and the context figure
  updates. A session with no messages reports "Nothing to compact yet" without
  calling the engine, and /compact skips the repo warning. A one-word text that
  starts with "/" and is not a known command or a path is not sent: one muted
  "Unknown command: <text>" line, and the text is kept.

Checks: `cargo test --release -p dsh-agent` every suite 0 failed (new session/
compact tests in tests/serve.rs; compact_now and the summary guard in
tests/compaction.rs); app `cargo test` 153 passed / 0 failed; `cargo clippy
--all-targets` exits 0 in both workspaces with no new warnings; both release
builds succeed.

## Window redesign — cyberpunk HUD, reading column, grouped sidebar (2026-12-22)

Visual-only pass over the dsh-app window: look changes, no behaviour or engine
changes. Kept the theme.rs palette, the JKZERO logo and size, the cyan-violet-
magenta line, the magenta New session button and glow, the cyan sidebar edge and
the sharp wallpaper; no animations, live blur or scanlines, so idle CPU is
unchanged. Dosis (500/600/700) and JetBrains Mono are embedded and registered,
with one MONO constant, the weight/line-height/code-size rules and the ✓ ✗ ▸ ▾ ▶ ⋯
markers drawn in mono boxes. Tokens (spacing 4/8/12/16/24, text 17/15/12, content
760, sidebar 240) and the hud_label / hud_corners / segment_bar parts are named in
theme.rs. The transcript reads in one centred 760 px column on a #050E14 panel with
a lighter wash, 4/16/24 row gaps and a ≤85% user card with its magenta bar. The
sidebar groups rows TODAY // YESTERDAY // LAST 7 DAYS // OLDER // with a pure
48-char title function and RUNNING / WAITING status. The task list and composer
share one hud_corners card with a collapsed "TASK n/m" line + segment_bar, a
growing input, a CTX% segment_bar and Send/Stop; footer figures and /compact are
kept.

Checks: app `cargo test` 172 passed / 0 failed; `cargo clippy --all-targets` exits
0 with no warnings; release build succeeds; binary 47555888 → 48076976 bytes
(+521088, mostly the embedded fonts). Layout tests: the task-list-card test was
renamed task_line_is_the_first_row_of_the_composer_card_below_the_transcript
(step 5 moved the list into the composer card); added layout_at_600px / _1000px /
_1700px tests (centred column, composer visible with 200 rows, no overlap).
## Useful sidebar rows + draggable widths (2026-12-22)

Replaces the first-line-cut-at-80 title with a real summary of what each session
did, and makes the reading column and the sidebar width draggable, as in dsh.
Engine (crates/dsh-agent/src/session_store.rs): every session/list item now
carries label, lastEnd, workedMs, turns and filesChanged/added/removed. The
label reads the newest user-typed prompt first and takes the last quoted name
after "commit" (ignoring "STEP …"), else the text after "GOAL:", else the first
sentence of the first non-boilerplate prompt, else the old title — one line, cut
at a word, ≤120 chars. scan_log makes one prefiltered pass and keeps an
in-memory cache per log keyed by path+mtime+size, so an unchanged session is not
re-read; on the real ~/.local/share/dsh-rs/sessions (60 logs, ~44 MB) the first
list call took 26.75 ms and the second 1.23 ms. Window (app/src/main.rs): the
sidebar draws task rows (status mark + label, folder · worked time · +added
−removed, clock at the right edge), running rows (live "RUNNING n/m · elapsed" +
current task) and quick-chat rows; hover shows a tooltip with the full label,
path, turns and files. The reading column and the sidebar are drag-resized with
handles on their edges (double click restores the default), the transcript,
panel, task line and composer share one width, and both widths persist to
~/.local/state/dsh-app/layout.json (atomic write, corrupt file falls back to
defaults). Two faults from the screenshot fixed: a finished session opened from
the sidebar showed "running" in the footer (app/src/state.rs: turn/end now
resets the status, so a folded log with a closed turn is idle), and markdown
tables rendered on the near-black surface (the table now sits on the card colour
with a slightly lighter header row, through TextViewStyle — the kit is untouched).
The footer line now joins the centred reading column instead of the chat-area
edge.

Checks: `cargo test --release -p dsh-agent` 248 passed / 0 failed; app
`cargo test --release` 189 passed / 0 failed; `cargo clippy --all-targets` exits
0 in both workspaces (only pre-existing warnings in untouched files); both
release builds succeed. New tests: session_list label/lastEnd/workedMs/cache
rules, the folded-log idle tests, width resolve/drag/persist/layout tests, the
footer-alignment layout test and the table-colour guards.

## Compaction: reopened sessions, protected opening, real figures (2026-12-22)

Three causes, one per fault Juan saw.

1. /compact in a reopened session said "Nothing to compact yet". The window sent
   session/resume only with the first prompt (app/src/main.rs send), and
   /compact skipped that, so the engine never had the session open and the
   WorkItem::Compact arm answered "nothing" for a session missing from its map.
   Fix in the window: a loaded session that is not resumed yet sends /compact
   through the same path as a prompt — session/resume first, then the compact
   when the resume answers (PendingRequest::Resume carries the text, routed with
   dispatch_queued); a failed resume shows its error and keeps the text. Fix in
   the engine (crates/dsh-agent/src/serve.rs): session/compact for a session
   that is not open answers the error "session/compact: the session is not
   open", never "nothing".

2. Compaction summarized away the session's opening. run_turn built
   Compactor::new(opening.len(), ...) from THIS turn's messages, so from turn 2
   on it was 1 (turn_opening) and the workspace instructions from AGENTS.md were
   shadowed; apply_compact had the same fault for a resumed session (empty
   runtime.opening, fallback 1). Fix: SessionRuntime keeps opening_count — a new
   session's turn-1 opening length; a resumed session counts the turn-1 opening
   kinds on the rebuilt conversation (user, agent-instructions, runtime-context,
   time-context, stopping at a checkpoint; session_store::opening_count), and a
   log that already lost them counts what is really there — nothing is
   re-inserted. Counted on the two real sessions (read-only): 45d7ef29 = 1,
   91c01b41 = 1 — both logs' last compaction started at 1 and swallowed the
   opening; both resume without error. Extra fix found by a failing test: log
   replay skipped interrupted reasoning-only assistant messages the live
   conversation kept (end_interrupted), shifting indices and failing the resume
   with "message N is not a tool result"; replay now keeps them too.

3. /compact figures were always the byte fallback. apply_compact built a new
   Compactor with no priced response, so estimate() was None and
   FALLBACK_RATIO priced everything. Fix: SessionRuntime keeps the last priced
   basis (prompt tokens, request bytes, messages end) when a turn ends, and
   apply_compact gives it to compact_now — which prices the reply's figures with
   it (the automatic trigger keeps pricing its own responses; the tail's
   structure keeps the fallback density, so a scripted or degenerate basis
   cannot stretch the tail over the conversation). With no valid basis (a
   resumed session, or no priced response) the fallback prices the figures and
   the reply carries "estimated": true; the window then writes "Compacted: about
   92,300 → 21,400 tokens".

Tests updated, not just added: tests/compaction.rs compact_now_compacts_below_the_trigger
and compact_now_text_reaches_only_the_summary_request used 6-group fixtures sized
to the basis ratio the old code priced the tail with; under the new scope those
conversations sit entirely inside the fallback tail and answered "nothing", so
the fixtures grew to 8 groups (the size the already-passing
compact_now_works_without_an_estimate uses). The two CompactNow::Done match
sites now destructure and check the estimated flag.

Checks: `cargo test --release -p dsh-agent` 257 passed / 0 failed / 12 ignored
(20 targets); app `cargo test --release -p dsh-app` 192 passed / 0 failed;
`cargo clippy --all-targets` exits 0 in both workspaces (the remaining warnings
are pre-existing and sit outside the diff); both release builds succeed.

## Window: split main.rs into modules (2026-12-22)

app/src/main.rs (6,028 lines) split into modules by scratch/split_main.py — a
move, not a rewrite: no behaviour or look change, no renames, no changed
comments or logic. ChatView, SessionChat, SessionRow, their enums and
ChatView::new stay in main.rs. render() keeps the title bar, the notices, the
empty session, the reading panel, the wallpaper and the final assembly; the
sidebar, composer and footer parts moved into helper methods that return the
same elements — child order, element ids and probe names unchanged.

| file | lines |
|---|---|
| main.rs | 1,523 (was 6,028) |
| cli.rs | 146 |
| clock.rs | 132 |
| commands.rs | 116 |
| main_test.rs | 440 |
| widths.rs | 368 |
| sending.rs | 530 |
| server_events.rs | 785 |
| transcript.rs | 756 |
| composer.rs | 497 |
| footer.rs | 159 |
| sidebar.rs | 680 |

Nothing lost (scratch/check_split.py): every non-blank line of the old
main.rs, trimmed, appears the same number of times in main.rs plus the 11
module files. 92 lines changed count and 142 lines exist only in the new
files; all are imports, visibility (pub(crate)), function signatures,
parameters, calls, or the structure that comes with them (impl ChatView
wrappers, method return lines, mod declarations, the main_test import
split). No content line was lost; full list in scratch/step4_equivalence.txt.

Tests: 192 passed / 0 failed before and after; the sorted list of test names
and results is identical to the STEP 1 baseline (diff empty). cargo
clippy --all-targets in app/ exits 0 with no warnings; the app release build
succeeds. Sizes: main.rs 1,523 < 1,800; largest new file 785
(server_events.rs) < 1,200.

## Window: status strip, time left, clearer sidebar (2026-12-22)

Four steps. 1) Step counting: `state::step_count(todos, stale)` is the one
pure function behind the composer task line, the sidebar running row and the
time estimate. It counts only items starting with "STEP <n>" when any exist
("TASK" otherwise), progress = (completed + 0.5)/total capped at 0.97 (1 when
all done), and the segment bar lights the current segment at half brightness
only while the list is fresh. Long items wrap to two lines.

2) Time estimate: `session/list` carries top-level `taskMinutes` — durations
of every completed turn of 10 minutes or more in all sessions, oldest first,
newest 60, collected in the existing log scan and immune to the cwd filter.
`app/src/eta.rs` holds the pure window maths: h = median of P above the
elapsed, total = exp((1-f) ln h + f ln max(el/f, 1.03 el)), range total/k with
k = 1.5 below f 0.6 and 1.3 from 0.6 on; text "20–40m left", "usually 20–73m"
without a task list, frozen while the turn waits for approval. The ignored
replay (`tests/eta_replay.rs`, reads ~/.local/share/dsh-rs/sessions read-only)
replays the real completed turns of 10 minutes or more, predicting each only
from earlier ones at every 1/40 of its duration. Correction 1c (2026-12-22,
"Allow for this task" task): the replay fed `f = elapsed fraction`, which
nobody knows in real life; it now feeds the progress of the last `todo_write`
before each moment under the `step_count` rule and skips moments with no task
list. Current run: 22 turns in the sample (asserted equal to the engine's
`taskMinutes`), 600 moments over 17 turns — the real total lands inside the
range 75.1% of the time (292/389) for f < 0.6 and 82.9% (175/211) for
f >= 0.6. The original run reported 71.7% (264/368) and 98.9% (269/272) over
21 turns; those numbers meant nothing. Constants not tuned; the variant table
and the check that no tried variant reaches the task's near 80%/87% live in
scratch/eta-replay.md.

3) Status strip replaces the footer line (footer.rs became strip.rs): four
cells TIME / CONTEXT / SESSION TOKENS / SPEED under the composer card, thin
separators, HUD labels in JetBrains Mono, two rows of two under 700 px.
Waiting for approval and compacting show amber values; the strip keeps the
"footer" probe key, so the layout tests that read it needed no change (none
were edited). CTX left the composer; the model name moved next to High,
muted. Token totals fold assistant/message and compaction/summary usage, live
and from folded logs; the cached total appears only in a tooltip. Background
jobs count in the TIME muted line.

4) Sidebar: task titles in nn_new_session_text at 17 px weight 700, details
and clock 13 px muted, added/removed lines at 0.8 alpha; details start under
the title text, not the status mark. A short label prefix ("Window:") moves
to lower case first in the details and the title starts with a capital. The
list now refreshes at the first step of every turn too, so a running new
session is a running row before its turn ends — tested with a fake server
that keeps the turn open: the row appears exactly once with its live step
count ("TASK 2/3") and time.

Tests: cargo test --release -p dsh-agent 263 passed / 0 failed (13 ignored,
including the replay); app suite 215 passed / 0 failed. cargo clippy
--all-targets: app workspace 0 warnings; root workspace only pre-existing
warnings in untouched files (compaction.rs, tests/compaction.rs, tests/web.rs,
dsh-web). Both release builds succeed.

## Approvals: allow for this task (2026-12-22)

A deferred bash escalation whose judge rule is `defer.bash-unparseable` or
`defer.escalation-target-unknown` can now be answered "Allow for this task":
the grant covers later covered calls of the same session until the turn ends
(`turn/end`, interrupt or error), never reaches another session, and lives in
memory only. The rule (`may_grant_turn`, `crates/dsh-agent/src/approval.rs`)
requires bash + danger-full-access, one of those two rules, and a scan of the
whole raw command text — heredoc bodies included — through the guard's own
patterns: no dangerous rule, no sensitive path, none of sudo/pkexec/su/
run_as_root, no absolute path outside $HOME. When in doubt, ask.

The engine sends `canGrantTurn` on `approval/request` only when the rule says
yes; the client may answer `allowed-turn`, and that answer on a card without
the flag is treated as rejected, so old clients and old servers work as
before. Covered calls run without asking; `approval/asked` +
`approval/decided` are still logged, decidedBy `turn-grant` (the answer that
created the grant is `user`). `approval/revoke` drops the grant at once. The
window adds the third button between the other two only on coverable cards,
the muted line under them ("Commands run outside the sandbox until this turn
ends."), and the amber line "Full access for this task · N commands" with
Revoke while the grant lives; the line and the count die with the turn.

Replay of the real asks in ~/.local/share/dsh-rs/sessions (read-only,
`approval/decided` with decidedBy `user`, bash only): 25 asks over 5 sessions,
23 covered, 2 not — both heredoc bodies referencing paths outside $HOME
(`/tmp/fixtures-proj` and `/`), which the scan refuses.

Known limit: the scan reads the command text, not what a script it runs does —
a covered call is covered only for what its text shows.

Tests: cargo test --release -p dsh-agent 281 passed / 0 failed (14 ignored,
including the replay); app suite 220 passed / 0 failed. cargo clippy
--all-targets: app workspace 0 warnings; root workspace only pre-existing
warnings in untouched files. Both release builds succeed.

## Window: bottom dock and grouped steps (2026-12-22)

Four-step window task on top of the split-module main.rs.

**Approvals (STEP 1).** Closed the holes the task named in the turn-grant
scan (`turn_grant_scan_block`, crates/dsh-agent/src/approval.rs): on every
token of the raw text, heredoc bodies included — strip a leading backslash and
any directory before comparing a command name (refuse rm/rmdir/unlink/shred/
truncate/dd/eval/mkfs*, chmod/chown with -R/--recursive, find with -delete);
the destructive git forms (push -f/--force*/--delete/--mirror/+ref, clean,
restore, checkout "--"/".", reset --hard, branch -D, stash drop/clear); a pipe
or process substitution into sh/bash/zsh/dash/python*/node/perl/ruby; path
tokens with a ".." component or another "$" behind "/", "~" or $HOME (also in
the part after "="); a command word containing "$"; and the rmtree/os.remove/
os.unlink/os.rmdir/unlinkSync/rmSync/rmdirSync texts. Grant replay of the real
asks: 25 asks over 5 sessions, 16 covered, 9 not — 4 with a ".." component, 3
hidden behind "$" in the binary path, 2 heredoc bodies outside $HOME. No rule
was loosened to raise the number.

**Window (STEPS 2–4).** The composer card and status strip are now one element
fixed at the bottom of the chat area (sidebar's right edge to the window's
right edge), so dragging the reading width does not move or resize it; the
transcript, reading panel and drag handles end at the dock's top edge. Inside,
top to bottom: step line, text box, the folder/High/model/Send-Stop row, then
the four TIME/CONTEXT/TOKENS/SPEED cells sharing the full width; the dock grows
upwards and the cells never move. Every dock colour is named in theme.rs (2 px
cyan→magenta edge line with glow, gradient dock background, STEP tag and 22x6
segments, sunken text box, chips, per-cell tints and bars, the SPEED cell a
16 px column chart of the last 30 step rates kept in ChatState); a test
computes the contrast for all 21 text/background pairs at ≥4.5:1. Agent steps
group: runs of 3+ consecutive Reasoning/ToolCall items fold into one muted line
("Worked 4m 12s · read 9 files, 6 searches, 5 commands"); assistant text, user
messages, notices, approvals, file-change cards, edit/write/apply_patch calls
and any failed call break a run; the end run of a still-running turn is not
grouped; the open state lives on the session and survives new messages; hidden
run members draw nothing and take no gap, so no item index changes.

Tests: cargo test --release -p dsh-agent 298 passed / 0 failed (14 ignored,
including the replay); app suite 230 passed / 0 failed. cargo clippy
--all-targets: app workspace 0 warnings; root workspace only pre-existing
warnings in untouched files. Both release builds succeed.

## Window: readable dock, tooltips, running session listed (2026-12-22)

Dock-polish task, four steps. STEP 1: the dock cells draw at the sizes the
review asked — 13 px HUD labels, 24 px values, 15 px detail lines in
`#A8C6CC` (worst cell 8.12:1 on its tint, measured), 6 px bars — filling the dock
edge to edge and down to the window's bottom, 18 px of padding inside each
cell, label/value/bar/detail rows on the same heights (the bar row fixed at
16 px). The SPEED chart is always 30 equal slots filled from the right, so
two samples draw two thin columns. TIME shows seconds under a minute ("8s"),
never a dash once the session has a finished turn. The folder/effort/model
row and Send/Stop share one 28 px height with 10 px above and below; chips
are 15 px. The two-row layout threshold moved from 700 to 900 px of dock
width; no text is cut at 1000 px (measured). STEP 2: the sidebar list refresh
went out at the first `step/start` — before the user message is written — so
a running session was missing from the list. The window now asks at the
first `request/header` event of the turn (the engine writes the user message
before it), and asks again at the next `step/start` while the answer still
lacks the session, at most 3 times per turn. Pinned with a serve test over
the real server code and a scripted model, stress-run 50/50. STEP 3: the
sidebar row tooltip was black system font. It now draws the window's font on
the card itself: pale pink title (weight 700, 16 px, up to 3 lines, without
the prefix), then 14 px lines — the path with "~" for $HOME, "1 turn · 36m ·
finished 17:47", "19 files · +2328 −662" in the changes card's green and
red — on a solid card with a 1 px cyan-tinted border, radius 6, 12 px
padding. It opens to the right of the sidebar (never over the rows) after
500 ms. The STATUS TOKENS tooltip carries the same font and explicit colours.
STEP 4: the turn-grant scan asks on `git -C ~/x push -f` and friends (the
value-taking options -C, -c, --git-dir, --work-tree no longer shift the
subcommand), on curl/wget beside any interpreter in any order, on an
interpreter with `<(` anywhere in its segment, on a `~/` or `$HOME` path
whose first folder is not .cargo/.rustup/.cache/.local, on a glob inside a
`~` path, and on adjacent quotes inside a word (`r""m`). The four review
commands stay covered.

Tests: cargo test --release -p dsh-agent 305 passed / 0 failed; app suite 239
passed / 0 failed; grant_replay over the machine's real asks: 25 asks, 8
covered, 17 not — 10 of the 17 are the new first-folder rule (`cd ~/biblioteca`
asks now), the other 7 pre-existing rules. cargo clippy --all-targets: app
workspace 0 warnings; root workspace only pre-existing warnings in untouched
files. Both release builds succeed.

## Window: file mentions, commands and compact dock cells (2026-12-22)

Four steps. The dock cells are now three rows at one fixed height: the HUD label
and value on a single baseline, the bar row, and the detail split to the left and
right edges (TIME "step 142" | "15–35m left", CONTEXT "" | "8K / 131K", TOKENS
"2K read" | "2K written", SPEED "cache 99%" | "avg 248"), with a running turn
under a minute shown in seconds. Typing "@" opens a file list above the text box,
backed by a new files/list engine method that answers on its own thread from
`git ls-files -co --exclude-standard` (or a walk skipping dsh's excluded
directories), capped at 50,000 entries and 20 results, cached per cwd and rebuilt
in the background after 10 s, ranked by exact name, then prefix, then contains,
then path, then letters in order, shorter path first; the popup lists 8 rows with
the matched letters in cyan, accepts with Enter/Tab or mouse, closes with Esc,
drops stale answers, and the sent message draws the mention in cyan. "/" opens
the same list for /compact /new /stop /folder /effort /help, which call the
existing functions and run mid-turn without queueing; one that cannot run says
why in a muted notice. The system prompt already carries dsh's "@" sentence, so
it was left alone, and the kit popups need a kit InputState/EditorState, so the
list is drawn with the dock's colours. files/list on this repo (262 entries):
first call 4.82 ms, second 0.23 ms from cache. The README result rows and the 4b
links are restored to their 4ad6b1d wording.

Tests: cargo test --release -p dsh-agent 308 passed / 0 failed (14 ignored); app
suite 283 passed / 0 failed. cargo clippy --all-targets: app workspace 0
warnings; root workspace only pre-existing warnings in untouched files. Both
release builds succeed.

## Sessions: search, rename, archive and export (2026-12-22)

Sessions task. STEP 1: the "@" list's folder rows show their name with a
trailing "/" and the parent folder on the right, the empty screen's Send gets
the dock's 10 px side padding, and real-keystroke tests pin Down/Enter,
Esc-then-Esc, Tab and "/he". STEP 2 (engine): the session log stays append-only
and gains a `meta.json` beside it (title, archived) written through a temporary
file and renamed; `session/update` sets or removes the title and the archived
flag while the session runs; `session/list` adds `archived` and `customTitle`
(the label is the custom title when there is one), reading `meta.json` fresh and
never from the mtime+size summary cache; `session/search` runs on its own thread
over user messages and assistant text only (≥3 chars, case-insensitive, ≤30
sessions newest first, one ≤120-char snippet, probing the raw line before
parsing so JSON-escaped words are not missed); `session/export` writes Markdown
and never overwrites. STEP 3 (window): a search field under "New session"
filters rows by label and folder and from 3 chars calls session/search —
content-only hits show under an "IN CONVERSATIONS" header with the match in
cyan, a late answer for an older query is dropped, Esc clears and Ctrl+K
focuses; a right click and a hover "⋯" button open the kit's popup menu (Rename,
Archive/Unarchive, Export); rename edits the label in place; archived sessions
leave the list behind an "Archived (n)" toggle and a running or waiting
session's Archive entry is disabled; export writes to the download folder and
shows the path; /rename and /export join the "/" list.

Testing note: search, rename, archive and export have engine tests
(crates/dsh-agent/tests/serve.rs) but NO click tests in the window for rename,
archive and export — Juan checks those by hand. The window tests cover the
search field, the menu opening from the right click and the "⋯" button, the "IN
CONVERSATIONS" section and the late-answer drop.

Tests: cargo test --release -p dsh-agent: the full suite passed; app suite 295
passed / 0 failed. cargo clippy --all-targets: app workspace 0 warnings; root
workspace only pre-existing warnings in untouched files. Both release builds
succeed.

## Edit: an exact, unique match needs no fresh read (2026-12-23)

edit_apply no longer refuses at the version check alone. It now remembers
which case the file is in — fresh (read, same version), not read, or changed
since read — and decides after reading the file and counting old_string. A
fresh file behaves exactly as before, messages included. For a file that was
not read or changed since it was read, an old_string that occurs exactly once
in the current file is proof enough and the edit is applied, with the note
"It was not read in its current version: read it before you rely on the rest
of it." Everything else keeps the refusal text of its case: no match, more
than one match, replace_all and empty old_string all return the same
"has not been read" or "changed since it was read" text as before. An edit
applied from a stale state does not insert or update the file in observed, so
write keeps refusing to replace a file that was never read in full. The
working-directory, missing-file, non-regular-file, binary and invalid-UTF-8
checks stay as they were, and write_apply does not change.

This is a deliberate difference from dsh, which refuses before looking at the
content. The reason, from the session corpus: in 112 sessions, 112 of 2,028
edits were refused only by the version check — 60 not read, 52 changed since
read — and each such refusal cost about 3 more calls.

## Draft model A/B (2026-12-23)

The agent-tuned draft model (omkardamame/Qwen4-35B-A3B-DFlash2-v1) was A/B
tested against the stock pack on 10 requests, same server, same flags, one
group each; full output in scratch/gpu/drafter-test/stdout, run script
scratch/drafter/run.sh:

```
request      group     stock     agent   ratio stock tok/win agent tok/win
req-01.json      T     181.2     199.4   1.100          2.7          3.1
req-02.json      T     142.6     155.7   1.092          2.0          2.1
req-03.json      T     152.1     162.2   1.066          2.3          2.3
req-04.json      T     150.4     173.8   1.156          2.2          2.4
req-05.json      T     166.6     168.6   1.012          2.5          2.3
req-06.json      T     162.9     192.8   1.184          2.5          3.1
req-07.json      T     178.5     196.7   1.102          2.9          2.8
req-08.json      E     185.2     170.0   0.918          3.0          2.3
req-09.json      E     271.0     334.1   1.233          5.5          6.2
req-10.json      E     160.9     230.8   1.434          2.7          4.2
median ratio  T: 1.100   E: 1.233   all: 1.101
requests faster with agent: 9 of 10 measured
VERDICT: ADOPT
```

The rule was: adopt when the median ratio is 1.05 or more and at least 7 of
the 10 requests are faster. Both hold (median ratio 1.101, 9 of 10 faster),
so the test gave ADOPT and the pack became the production one on
2026-12-23: ~/bin/manifiestate_qwen4 now points MODEL at
Qwen4-35B-A3B-NVFP4-agentdraft.basalt (backup:
manifiestate_qwen4.pre-agentdraft); the stock pack stays in place.

Two facts to keep in mind with these numbers:

- Over requests 1 to 6 (reasoning) tokens per window went from 2.35 to 2.44
  and ms per window from 14.9 to 14.1.
- The new pack is 380 MB smaller, so part of the gain may come from the draft
  model's rounding and not from its training.

## Compaction: the summary continues the conversation (2026-12-23)

The 2026-12-23 audit over 136 real summaries: each re-read a median of
76,431 tokens and reused 3,132. Two causes: old tool results were rewritten
first (the plan landed before the summary, breaking the cached prefix), and
the request stopped before the recent tail, where the server has no
checkpoint. The change: when the whole conversation plus the summary's
minimum room (SUMMARY_MIN_ROOM, 8,192 — summaries wrote a median of 6,228)
fits the window, the summary continues the last routed request — the
conversation's exact bytes, then the instruction, then the tail with the 16K
cap — and the plan lands only if the summary fails. Checked on a real session with /compact: 186 tokens read, 48,554 reused, 6.9 s; the two summaries of the old build that day read 68,883 and 86,434 and took 24.1 and 33.1 s.

## Basalt 0.11.0 and the published pack (2026-12-23)

Three setups, one serve command each (the one of ~/bin/manifiestate_qwen4, port 8094), the same 10 picked requests (scratch/drafter/list.txt), each sent once warm then 3 times as it is (scratch/drafter/run3.sh, results in scratch/drafter/results3.jsonl, report by report3.py). The columns below are the median predicted_per_second of the 3 sends per label; tok/win is the median tokens per decode window. Raw output: scratch/gpu/basalt-011/stdout (run 718.5 s, exit 0, production restored).

- old: engine ~/engines/basalt-0.9.0, pack Qwen4-35B-A3B-NVFP4-agentdraft.basalt
- engine: engine ~/engines/basalt-0.11.0, the same pack (the agentdraft)
- all: engine ~/engines/basalt-0.11.0, pack Qwen4-35B-A3B-NVFP4-v2-agentdraft.basalt (the published v2)

Rules fixed before the run (report3.py header): ENGINE OK if the median ratio engine/old is 0.98 or more; PACK OK if all/engine is 0.97 or more — this pack is closer to the original model, so a tie is enough. Missing data prints NO DATA, never a verdict.

```
request            old    engine       all   old tok/win engine tok/win   all tok/win
req-01.json      198.5     211.3     201.7           3.1           3.4           2.7
req-02.json      144.8     161.3     171.5           1.9           2.2           2.0
req-03.json      177.3     170.3     190.4           2.5           2.3           2.2
req-04.json      167.4     160.7     192.1           2.3           2.1           2.3
req-05.json      179.2     207.3     253.6           2.5           3.0           3.4
req-06.json      163.6     191.4     191.5           2.4           2.9           2.4
req-07.json      169.0     218.8     200.9           2.3           3.1           2.5
req-08.json      179.7     190.9     180.6           2.6           2.7           2.1
req-09.json      309.4     335.9     353.0           5.7           6.2           6.1
req-10.json      206.6     203.9     223.6           3.8           3.1           3.3
median ratio  engine/old: 1.075   all/engine: 1.057   all/old: 1.144
median prompt_per_second of the warm sends:
  old     4749.4
  engine  4854.3
  all     5176.8
ENGINE: OK (1.075 >= 0.98)
PACK: OK (1.057 >= 0.97)
```

Verdicts: both rules pass — the new engine is 7.5% faster per request than 0.9.0 on the median ratio (1.075 >= 0.98), and the published v2 pack keeps a further 5.7% over the same engine with the old pack (1.057 >= 0.97). Combined, all/old is 1.144.

Note on sampling: the replies are sampled, so per-request wins are noisy. The combined result is firmer than each step alone: all beats old on 10 of 10 requests, while each step alone wins only 7 of 10 (engine beats old 7/10, all beats engine 7/10 — recount from results3.jsonl). The 10 of 10 of the combined setup is the robust number; the 7 of 10 of each step is what a single step shows under sampling noise.

## E5b: Rust drives Basalt's model (2026-12-23)

The four lines of scratch/gpu/e5b/stdout:

```
p500 equal=128/128 first_diff=null prompt_ms=474.767 decode_ms=1414.116
p4k equal=128/128 first_diff=null prompt_ms=1389.55 decode_ms=1539.659
p32k equal=128/128 first_diff=null prompt_ms=5924.584 decode_ms=1511.796
BRIDGE OK
```

The first check split at tokens 5, 27 and 26 because decode_kept was never called, so the recurrent state was not updated; commit 7027fc4 fixed that and also changed the order of the other calls.

## What is read again (2026-12-23)

Full output of scratch/reread/reread.py (86 sessions with 5 or more tool calls, 1481.6 turn minutes):

```
sessions 86 turn minutes 1481.6
cause | steps | tokens read again | all tokens read | minutes read again | % of turn time
after a prune | 120 | 8969453 | 8990910 | 28.9 | 1.95
after a summary | 138 | 3715299 | 3715299 | 12.0 | 0.81
first step of the session | 86 | 295434 | 295434 | 1.0 | 0.06
first step of a turn | 14 | 103110 | 109671 | 0.3 | 0.02
plain append | 11216 | 95198 | 8453127 | 0.3 | 0.02
summary requests 141 tokens read 9720993
CEILING prune+summary % 2.75
```

Notes: "read again" is an upper bound, since text after a cut must be read again on any engine; the first step of a session counts all its input; most sessions are older than today's summary fix. Rule fixed before the run: CEILING >= 5% builds snapshots where the agent will cut; under 5% E5d copies Basalt's policy.

## E5d: conversation memory (2026-12-23)

```
p4k b_eq_a=128 d_eq_c=128 resumed_at=[0, 2033, 4194, 4194] prompt_ms=[1807.771, 886.025, 314.0, 319.969] snapshot_at=4194 snapshot_bytes=66244660
p32k b_eq_a=128 d_eq_c=128 resumed_at=[0, 15509, 31145, 31145] prompt_ms=[4544.501, 2126.571, 328.149, 328.951] snapshot_at=31145 snapshot_bytes=66244660
RESUME OK
```

A snapshot is 66,244,660 bytes whatever the length of the conversation.

## E5c: end tokens and cancel (2026-12-23)

```
p4k b_eq_a=128 d_eq_c=128 resumed_at=[0, 2033, 4194, 4194] prompt_ms=[1815.822, 887.262, 316.256, 319.253] snapshot_at=4194 snapshot_bytes=66244660 cancel_finish=cancel cancel_ms=220.431 cancel_live=2033 e_resumed_at=2033 e_eq_a=128
p32k b_eq_a=128 d_eq_c=128 resumed_at=[0, 15509, 31145, 31145] prompt_ms=[4549.212, 2130.11, 327.912, 329.811] snapshot_at=31145 snapshot_bytes=66244660 cancel_finish=cancel cancel_ms=245.765 cancel_live=31017 e_resumed_at=31017 e_eq_a=128
RESUME DIFFERS
```

the check says DIFFERS only because it asked for cancel_live = K on p32k; the flag landed after the read had ended, the whole read was kept, and every text is equal.

## E5c: a real conversation through both engines (2026-12-23)

```
step 1: n 8761  resumed 0/0  read_ms 2284.2/2191.5  tok_s 96.4/92.9  equal 0
step 2: n 9021  resumed 8757/8757  read_ms 369.0/398.7  tok_s 97.1/95.6  equal 0
step 3: n 9964  resumed 9017/9017  read_ms 667.8/700.4  tok_s 93.6/90.9  equal 0
step 4: n 11143  resumed 9960/9960  read_ms 765.8/764.7  tok_s 95.6/92.0  equal 0
step 5: n 11839  resumed 11139/11139  read_ms 576.4/592.4  tok_s 94.3/90.1  equal 0
step 6: n 14128  resumed 11835/11835  read_ms 911.6/914.3  tok_s 96.4/92.9  equal 0
step 7: n 16246  resumed 14124/14124  read_ms 922.7/956.5  tok_s 97.0/90.5  equal 0
```

"equal 0" was a bug of the script, which dropped Basalt's first token; aligned, the texts agree for 14, 37, 2, 21, 35, 9 and 16 tokens. Rust took its first snapshot at token 4,991 and Basalt at 6,397, so the two reads were cut at different places; fixed in this commit, not measured yet.

## E5f: draft windows (2026-12-23)

```
step 1: n 8761 8761 8761 8761  resumed 0 0 0 0  tok_s 99.0 89.5 153.5 170.9  drafts basalt8 81/126/53  rust8 85/136/43  equal rust0/basalt0 19  rust8/rust0 10  rust8/basalt8 11
step 2: n 9021 9021 9021 9021  resumed 8757 8757 8757 8757  tok_s 99.2 91.9 147.3 151.0  drafts basalt8 81/138/51  rust8 72/146/56  equal rust0/basalt0 3  rust8/rust0 3  rust8/basalt8 52
step 3: n 9964 9964 9964 9964  resumed 9017 9017 9017 9017  tok_s 97.1 91.4 165.5 164.9  drafts basalt8 85/128/43  rust8 72/112/56  equal rust0/basalt0 17  rust8/rust0 3  rust8/basalt8 6
step 4: n 11143 11143 11143 11143  resumed 9960 9960 9960 9960  tok_s 97.8 90.7 150.8 127.8  drafts basalt8 74/127/54  rust8 62/122/66  equal rust0/basalt0 5  rust8/rust0 0  rust8/basalt8 0
step 5: n 11839 11839 11839 11839  resumed 11139 11139 11139 11139  tok_s 98.1 92.0 137.9 162.0  drafts basalt8 75/116/55  rust8 76/117/51  equal rust0/basalt0 22  rust8/rust0 22  rust8/basalt8 22
step 6: n 14128 14128 14128 14128  resumed 11835 11835 11835 11835  tok_s 95.9 94.9 169.6 165.7  drafts basalt8 90/139/40  rust8 86/135/42  equal rust0/basalt0 0  rust8/rust0 0  rust8/basalt8 0
step 7: n 16246 16246 16246 16246  resumed 14124 14124 14124 14124  tok_s 99.6 92.9 135.7 146.8  drafts basalt8 73/125/60  rust8 73/105/55  equal rust0/basalt0 22  rust8/rust0 16  rust8/basalt8 16
```

the check says DIFFERS because it asked for the same text from two starts with a different number of experts on the card (7,099 slots with the drafter, 7,261 without). Basalt does not pass that rule either: basalt 8 vs basalt 0 agree for 10, 47, 3, 5, 22, 0 and 35 tokens, while two runs of basalt with the same flags agree in full. A fair check follows.

The fair check ran the two starts with the same flags on the card; the seven step lines of scratch/gpu/e5fair/stdout follow.

```
step 1: n 8761 8761  resumed 0 0  tok_s 88.7 172.6  accepted/offered/windows rust8on 85/136/43  equal 122  lens 128/128
step 2: n 9021 9021  resumed 8757 8757  tok_s 90.6 150.0  accepted/offered/windows rust8on 72/146/56  equal 128  lens 128/128
step 3: n 9964 9964  resumed 9017 9017  tok_s 92.3 164.0  accepted/offered/windows rust8on 72/112/56  equal 128  lens 128/128
step 4: n 11143 11143  resumed 9960 9960  tok_s 82.6 128.2  accepted/offered/windows rust8on 62/122/66  equal 128  lens 128/128
step 5: n 11839 11839  resumed 11139 11139  tok_s 91.9 167.0  accepted/offered/windows rust8on 76/117/51  equal 127  lens 127/127
step 6: n 14128 14128  resumed 11835 11835  tok_s 95.3 186.0  accepted/offered/windows rust8on 86/135/42  equal 128  lens 128/128
step 7: n 16246 16246  resumed 14124 14124  tok_s 93.8 165.2  accepted/offered/windows rust8on 73/105/55  equal 36  lens 128/128
```

Five of the seven steps are the same in full, with 264 rejected drafts in them; steps 1 and 7 split at tokens 122 and 36, most likely rounding (a wide window plans its experts another way), not proven.

## E5g: sampling (2026-12-23)

```
step 1: n 8761 8761  resumed 0 0  tok_s 167.5 143.3  accepted/offered/windows 83/126/46 72/132/56  seeded equal 128 128/128  free equal 0
step 2: n 9021 9021  resumed 8757 8757  tok_s 130.4 131.8  accepted/offered/windows 66/144/65 63/111/65  seeded equal 128 128/128  free equal 0
step 3: n 9964 9964  resumed 9017 9017  tok_s 146.7 146.6  accepted/offered/windows 70/115/60 69/132/59  seeded equal 128 128/128  free equal 0
step 4: n 11143 11143  resumed 9960 9960  tok_s 147.3 151.1  accepted/offered/windows 70/126/58 74/137/54  seeded equal 128 128/128  free equal 0
step 5: n 11839 11839  resumed 11139 11139  tok_s 129.8 166.5  accepted/offered/windows 73/124/55 81/113/47  seeded equal 128 128/128  free equal 4
step 6: n 14128 14128  resumed 11835 11835  tok_s 155.5 167.7  accepted/offered/windows 75/114/54 73/103/55  seeded equal 128 128/128  free equal 0
step 7: n 16246 16246  resumed 14124 14124  tok_s 127.7 147.2  accepted/offered/windows 69/120/60 67/108/61  seeded equal 128 128/128  free equal 0
SAMPLED OK
```

## E5g: tool grammar (2026-12-23)

```
step 1: n 8761 8761  resumed 0 0  tokens 258 201  finish stop stop  tok_s 166.9 147.7  calls 2/2 2/2
step 2: n 9021 9021  resumed 8757 8757  tokens 340 190  finish stop stop  tok_s 147.5 165.6  calls 1/1 1/1
step 3: n 9964 9964  resumed 9017 9017  tokens 160 193  finish stop stop  tok_s 158.2 170.5  calls 1/1 1/1
step 4: n 11143 11143  resumed 9960 9960  tokens 892 706  finish stop stop  tok_s 151.1 141.7  calls 0/0 0/0
step 5: n 11839 11839  resumed 11139 11139  tokens 133 206  finish stop stop  tok_s 145.8 157.4  calls 1/1 1/1
step 6: n 14128 14128  resumed 11835 11835  tokens 324 149  finish stop stop  tok_s 169.0 168.9  calls 2/2 1/1
step 7: n 16246 16246  resumed 14124 14124  tokens 1052 1155  finish stop stop  tok_s 133.0 131.9  calls 0/0 0/0
TOOLS OK
```

Basalt's guard redrew nothing in the seven steps, so the redraw path has only been tested with the fake model.

## E5h: daily speed (2026-12-23)

```
step 1: n 8761 8761  resumed 0 0  tokens 579 193  finish stop stop  tok_s 177.1 197.9  calls 2/2 2/2
step 2: n 9021 9021  resumed 8757 8757  tokens 201 126  finish stop stop  tok_s 173.1 189.4  calls 1/1 1/1
step 3: n 9964 9964  resumed 9017 9017  tokens 230 166  finish stop stop  tok_s 208.5 240.6  calls 1/1 1/1
step 4: n 11143 11143  resumed 9960 9960  tokens 586 694  finish stop stop  tok_s 171.3 177.5  calls 0/0 0/0
step 5: n 11839 11839  resumed 11139 11139  tokens 207 277  finish stop stop  tok_s 188.0 201.6  calls 1/1 1/1
step 6: n 14128 14128  resumed 11835 11835  tokens 222 255  finish stop stop  tok_s 268.2 253.3  calls 2/2 2/2
step 7: n 16246 16246  resumed 14124 14124  tokens 924 1218  finish stop stop  tok_s 180.8 176.1  calls 0/0 0/0
basalt: 2949 tokens in 16.0 s
basalt-e5: 2929 tokens in 15.5 s
DAILY DONE
```

Before round_begin a real session ran at 119 tok/s (46 replies, scratch/e5/daily1.log).

## E6: images (2026-12-23)

A real screenshot pasted in Rustia was read with no error. Image reads:
112 rows in 308.6 ms, 70 rows in 301.0 ms, 120 rows in 295.8 ms. On the next
message the first image was cached and 7394 tokens were reused, 250 read.
Speeds: 212.9 and 231.7 tok/s.

## Draft model v3 (2026-12-23)

A/B of the two draft models on the same 10 picked requests (scratch/drafter/list.txt): v1 is the pack adopted in the A/B above (Qwen4-35B-A3B-NVFP4-v2-agentdraft.basalt, DFlash2-v1 drafter), v3 the pack with the v3 drafter spliced in (Qwen4-35B-A3B-NVFP4-v2-draftv3.basalt, omkardamame/Qwen4-35B-A3B-DFlash2-v3, built by get_v3.sh). Same engine (~/engines/basalt-0.11.0) and same server flags for both, warm-up plus 5 sends per request; run script scratch/drafter/run4.sh, report scratch/drafter/report4.py, raw results scratch/drafter/results4.jsonl. Full output in scratch/gpu/drafter-v3/stdout:

```
request             v1        v3   ratio v1 tok/win v3 tok/win  v3 wins
req-01.json      223.3     231.7   1.038        2.7        3.0      yes
req-02.json      174.8     183.9   1.052        2.1        2.2      yes
req-03.json      192.6     206.9   1.074        2.2        2.5      yes
req-04.json      192.9     204.6   1.061        2.2        2.5      yes
req-05.json      217.7     224.8   1.033        2.7        2.7      yes
req-06.json      201.1     192.6   0.958        2.5        2.4       no
req-07.json      190.1     216.2   1.137        2.3        2.7      yes
req-08.json      225.5     197.3   0.875        2.8        2.4       no
req-09.json      327.5     340.4   1.039        5.3        6.0      yes
req-10.json      245.1     238.2   0.972        3.7        3.4       no
median ratio v3/v1: 1.039
v3 is faster in 7 of 10 requests
VERDICT: ADOPT V3 (1.039 >= 1.03 and v3 faster in 7 >= 7 requests)
```

The rule, fixed before the run (report4.py header): ADOPT V3 when the median
ratio is 1.03 or more and v3 is faster in at least 7 of the 10 requests; else
KEEP V1. Both hold (median ratio 1.039, 7 of 10 faster), so the test gave
ADOPT V3. The margin is small, reasoning and coding won 6 of 7, edits lost 2 of 3. (The 10 requests are the 7 reasoning/coding group T and the 3 edit group E of list.txt: T won 6 of 7 — req-06 lost — and E lost 2 of 3 — req-08 and req-10 lost.)

## Own draft model, 1,000 steps (2026-12-24)

Held-out tokens per round at steps 0, 500 and 1000: 3.736, 3.874, 3.889.
A/B of the own-trained draft model against v3 on the same 13 requests, raw output in scratch/gpu/own-vs-v3/stdout:

```
13 MiB
13 MiB
request             v3       own   ratio v3 tok/win own tok/win own wins
req-01.json      235.6     193.3   0.820        3.4        2.7       no
req-02.json      172.6     180.1   1.043        2.1        2.1      yes
req-03.json      193.3     195.1   1.009        2.4        2.4      yes
req-04.json      181.1     187.2   1.034        2.1        2.2      yes
req-05.json      208.1     220.7   1.061        2.6        2.7      yes
req-06.json      208.4     194.0   0.931        2.9        2.4       no
req-07.json      224.6     226.6   1.009        3.0        2.9      yes
req-08.json      192.2     198.1   1.031        2.3        2.4      yes
req-09.json      330.9     352.6   1.066        5.6        5.9      yes
req-10.json      234.1     222.5   0.950        3.5        3.0       no
req-11.json      164.1     151.0   0.920        1.9        1.7        -
req-12.json      141.8     141.2   0.996        1.6        1.5        -
req-13.json      205.2     209.2   1.019        2.6        2.6        -
median ratio own/v3 (requests 01-10): 1.020
own is faster in 7 of 10 requests
VERDICT: KEEP V3 (1.020 < 1.03 or own faster in 7 < 7 requests)
other median ratio own/v3 (requests 11-13): 0.996
OTHER OK (0.996 >= 0.97)
```

The rule, fixed before the run: ADOPT the own model when the median ratio is
1.03 or more and it is faster in at least 7 of the 10 requests; else KEEP V3.
Only the second half holds (7 of 10 faster, but the median ratio is 1.020 <
1.03), so the test gave KEEP V3.

V3 stays. In practice it is a tie: the gain of the held-out exam (+4.1%) did not reach the real speed (+2.0% median), and repeats of one request vary more than that. No clear forgetting in the three other requests; the Spanish one was 8% slower, a single request. The trained weights are kept in scratch/drafter/hf-own1.

## Where the time goes (2026-12-24)

Decode round: 13.0 ms on average over 6,588 rounds of the 10 requests, 11.7 of them GPU verify. The GPU waits 0.38 ms for experts computed on the CPU: 2.9%, a ceiling of +3%. Real use in December has a 97.2% expert hit rate against 98.4% here. Verdict: moving the expert cache to Rust is not justified by speed.

The last 60 Rustia sessions, 8.2 hours: model 72%, tools 22%, compaction 4%, approvals 1%. 78% of what the model writes is reasoning; 14 replies hit the token limit while thinking and gave nothing, 20 minutes in total.

## Notebook (2026-12-24)

1. After a compaction the model gets one more user message at the END of the conversation, log kind `notebook`. There is no new tool and no read is refused.
2. The map is the engine's: every file read, edited or written, with the merged line ranges seen. It also takes `sed -n 'A,Bp'`, `cat`, `head` and `tail` from bash when the command parses with certainty.
3. At delivery the files are opened and the symbols inside the ranges get their current line numbers; a function over 200 lines lists its first-level `let` lines too. A file gets up to 1,000 characters of symbols, chosen from the place used last and back in time: first its edits, found by their `new_string` when it occurs exactly once, then its reads.
4. The findings are the model's: a `<findings>` block in the summary call that already existed. The engine takes it out of the checkpoint and keeps every line word for word.
5. Each finding carries a hash of the file it names; a later delivery marks it "(file changed since this note)".
6. At most 8,000 characters. Findings first, up to 5,000 (the newest stay), then the map: edited files, then the most recent.
7. Every path and its ranges get room before any symbol does. Only when the paths do not fit are whole files dropped, and counted.
8. After a prune without a summary it stays quiet when it was delivered in the last 20 steps. Replaced by "Forget by use" below.
9. The notebook is a fold of the logged events, the same function live and on resume. The findings are in the log as `compaction/findings`; there is no new file.
10. On by default; `--no-notebook` turns it off for exec and serve.

Baseline, `python3 tools/reread.py`, the last 150 sessions, none with a notebook:

```
compactions  sessions   reads       chars   before  before-comp  not-edited
0                  96     604     4015793     5.0%         0.0%        0.0%
1-2                31     933     6000914    27.1%        15.1%        9.5%
3+                 23    2231    13400770    40.8%        30.8%       18.0%
1+                 54    3164    19401684    36.5%        25.9%       15.4%
```

10.5 of the 25.9 points are files edited between the two reads, where reading again is often right.

Replay without a model over the 55 sessions with a compaction (`cargo run --release -p dsh-agent --example notebook_replay`), one more than in the baseline above, which ran earlier the same day: 188 summaries, 333 messages.

| map | findings | median | p90 | maximum | messages that dropped files | coverage |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| paths and ranges | none | 1,248 | 2,637 | 4,431 | 0 | 100.0% |
| with today's symbols | none | 6,927 | 7,906 | 7,920 | 0 | 99.8% |
| paths and ranges | full | 5,918 | 7,381 | 7,955 | 13 | 100.0% |
| with today's symbols | full | 7,868 | 7,916 | 7,968 | 13 | 99.8% |

Sizes in characters. Coverage: of the characters read again in the 20 steps after a summary, the share whose file and line were in the message. Every read enters the map, so it only shows that the limit does not drop the wrong files. It does not show that the model reads less: no model ran.

The rule that decides, fixed before any real use: after the next 10 real sessions with a compaction that carry the notebook, the share read again before a compaction in files NOT edited in between goes from 15.4% to 8% or less. Above 12% the notebook is removed. Between 8% and 12%, 10 more sessions are measured. `python3 tools/reread.py` prints that number first, for the sessions with and without the notebook. Ten sessions drawn at random from the baseline, without a notebook, reach 8% by luck 4% of the time.

## What to forget at a prune: the policies compared (2026-12-24)

`python3 tools/forget.py --until 2026-12-24T17:50`, the last 150 sessions, no model. 65 of them have a prune: 309 logged batches, 124 of those in the same step as a summary (the engine did that until 2026-12-23). In the 20 steps after a batch the model read 4,448,713 characters again; 2,228,492 with no summary since the prune.

```
policy       once   alone  summary  not-edited     all  batches    freed  <=10 steps  summaries  worst sessions
P0           0.5%   10.3%     2.9%        7.6%    8.8%      3.2    24704           6        170  0b9cef4c:0% 0bb15713:0% 32abe9fa:0%
P1-55        1.4%   11.8%     2.7%        8.9%    9.5%      3.2    24831           6        170  0b9cef4c:0% 0bb15713:0% 32abe9fa:0%
P1-65        7.2%   15.9%     3.3%       14.3%   12.4%      3.3    24782           7        169  0b9cef4c:0% 32abe9fa:0% 3dd2f857:0%
P1-75       21.5%   25.4%     3.9%       24.0%   16.7%      3.5    25551          13        169  42eacace:0% 5415559c:0% 636ad191:0%
P2-55        4.7%   15.2%     4.7%       13.4%   13.0%      3.3    26472           4        160  32abe9fa:0% 3dd2f857:0% 42eacace:0%
P2-65       10.3%   21.8%     5.8%       19.6%   15.2%      3.4    27164           6        159  32abe9fa:0% 3dd2f857:0% 5415559c:0%
P2-75       21.2%   27.6%     4.7%       25.2%   19.9%      3.9    27108          16        161  65a528ff:0% ec502972:0% f29875df:0%
P3-55        5.9%   16.5%     4.7%       14.8%   13.7%      3.2    26472           4        160  32abe9fa:0% 3dd2f857:0% 42eacace:0%
P3-65       14.2%   25.9%     6.0%       24.8%   17.7%      3.4    26798           5        159  32abe9fa:0% 3dd2f857:0% 5415559c:0%
P3-75       31.2%   34.6%     4.5%       33.5%   23.2%      3.9    26977          16        161  65a528ff:0% e604cdc6:0% ec502972:0%
best        62.4%   54.4%    14.9%       56.0%   33.6%      3.2    23395          10        177  65a528ff:0% 79a5b959:0% f83f6654:1%
log         65.5%    1.6%     0.0%        1.1%    1.3%      4.7    16887           0        183  0b9cef4c:0% 0bb15713:0% 22ce0d17:0%
```

- `all`: the share of those characters that would still stand whole, every batch counted. `alone`: only the reads with no logged summary since the prune. `not-edited`: `alone`, files not edited in between. `once`: the policy takes over the real context at each batch and decides one time; `log` there is what stood before the batch, the ceiling. `summary`: the share of `alone` that the policy's own summaries took. `batches`: per session. `freed`: median tokens per batch. `<=10 steps`: batches that close to the one before, all sessions. `summaries`: all sessions. Worst sessions by `alone`, only those with 5,000 characters or more.
- Price: bytes of each policy's context times the last logged prompt tokens per byte, as the compactor does. The trigger is 107,520. A policy that cannot get under 90% of it pays a summary.
- P2 and P3 let the used functions go least recently used first. A name counts from 4 letters; from 1, 6 or 8 letters P3-75 moves by 1 point at most.

No policy of the design reaches 40%. P3-75 is the best: 23.2% of all, 34.6% alone. Nothing was built.

Why: at the trigger the context holds 34% thinking, 28% old results, 18% tail, 10% actions, 6% opening and 3% summary. The policies choose only among the 28%. Of what P3-75 loses, 34% are functions never used before, 27% used functions let go for room, 27% lines with no function name in view (the middle of a body, tests), 7% went in a summary and 6% are files without functions.

The server keeps old thinking in the prompt: after a long thought and a short result the next prompt grows by 1.02 times the output tokens (median of 302 cases).

What if the old thinking went first, up to the target (`--drop-thinking`), then the same policies:

```
policy       once   alone  summary  not-edited     all  batches    freed  <=10 steps  summaries  worst sessions
P0           0.5%    9.5%     1.5%        6.9%   10.8%      5.8    38349          48         46  0b9cef4c:0% 0bb15713:0% 32abe9fa:0%
P1-55       17.2%   19.0%     1.9%       16.1%   16.6%      6.2    39283          49         46  0b9cef4c:0% 0bb15713:0% 3dd2f857:0%
P1-65       37.9%   35.6%     1.5%       33.3%   26.3%      6.7    38230          60         46  636ad191:0% 88119b03:0% 89e7e653:0%
P1-75       50.4%   45.0%     1.5%       44.2%   36.6%      7.9    28657         107         47  636ad191:0% d0183440:0% e7f4c1ca:0%
P2-55       24.4%   24.0%     0.1%       22.3%   21.1%      6.1    44188          37         35  ec502972:0% f29875df:0% fcf00034:0%
P2-65       32.8%   32.3%     0.1%       30.3%   27.4%      6.9    38488          61         35  ec502972:0% f29875df:0% f83f6654:1%
P2-75       41.3%   39.3%     0.1%       37.2%   36.4%      8.3    28604         109         36  ec502972:0% f83f6654:1% 33b4ec04:9%
P3-55       28.4%   28.7%     0.1%       26.9%   23.1%      6.1    43754          38         35  ec502972:0% f29875df:0% e7f4c1ca:0%
P3-65       43.4%   40.5%     0.1%       39.8%   32.4%      6.9    38527          53         36  ec502972:0% f29875df:0% f83f6654:1%
P3-75       54.0%   51.1%     0.1%       50.6%   42.5%      8.2    28830         105         36  f83f6654:1% e7f4c1ca:3% 91c01b41:11%
best        63.8%   65.2%     2.5%       67.3%   48.4%      6.2    34937          60         48  f83f6654:0% e7f4c1ca:16% 91c01b41:38%
log         65.5%    1.6%     0.0%        1.1%    1.3%      4.7    16887           0        183  0b9cef4c:0% 0bb15713:0% 22ce0d17:0%
```

Not in the design, and a replay does not show what the model loses without its old thinking. More batches too: 8.2 per session for P3-75 against 3.9, but 36 summaries against 161.

## Forget by use (2026-12-24)

The policy: P3 at 75%, and before it the old long thoughts. A thought goes only when it has more than 1,000 characters, is not in the tail and is older than the last 10 steps; oldest first, as far as the target needs. It keeps one marker line and its last 400 characters, from the start of a sentence. Of the 16,577 thoughts of the last 150 sessions 65% are short and hold 8% of the volume; the 15% over 4,000 characters hold 76%.

`python3 tools/forget.py --until 2026-12-24T17:50 --short-thought 1000`, the gate (alone 45% or more, 60 summaries or fewer). It passes with little room; 500 characters as the limit gives 47.1% and 57.

```
policy       once   alone  summary  not-edited     all  batches    freed  <=10 steps  summaries  worst sessions
P0           0.5%   10.0%     1.3%        8.9%    9.7%      5.5    36631          37         64  0b9cef4c:0% 0bb15713:0% 32abe9fa:0%
P1-75       43.9%   39.4%     0.8%       38.1%   30.6%      7.3    28523          90         63  636ad191:0% 88119b03:0% d0183440:0%
P2-75       37.6%   36.6%     1.4%       33.4%   32.1%      7.4    28403          90         60  ec502972:0% f29875df:0% e7f4c1ca:0%
P3-75       50.3%   46.1%     1.5%       44.6%   36.9%      7.5    28598          95         58  e7f4c1ca:0% f83f6654:0% 91c01b41:6%
best        63.8%   60.8%     6.3%       63.1%   45.2%      5.8    33871          41         67  e7f4c1ca:0% f83f6654:0% e7b25fe4:36%
```

With the guard (`--guard`: when the last 10 steps grew more than the target leaves free, the same batch goes to 65%) and what is read again after being forgotten going last:

```
policy       once   alone  summary  not-edited     all  batches    freed  <=10 steps  summaries  worst sessions
P3-75       42.2%   40.4%     1.6%       39.2%   31.4%      7.0    28818          64         59  e7f4c1ca:0% f83f6654:0% 33b4ec04:8%
best        63.8%   60.8%     6.3%       63.1%   45.2%      5.8    33871          41         67  e7f4c1ca:0% f83f6654:0% e7b25fe4:36%
```

The guard takes the close batches from 95 to 64 and costs 5.6 points: 40.4%, under the 45% of the gate, which was set for the rule without it.

What the engine does, `cargo run --release -p dsh-agent --example forget_replay`: the real compactor over the last 150 logs, no model. At every prune a second conversation, rebuilt from the logged events alone, has the same bytes.

| | batches per session | close batches | to 65% | summaries | freed, median |
| --- | ---: | ---: | ---: | ---: | ---: |
| default | 6.4 | 53 | 135 of 448 | 69 | 29,469 |
| `--keep-thinking` | 3.5 | 8 | 80 of 242 | 177 | 27,270 |
| `--no-notebook` | | | | 184 | |

70 sessions pass the trigger. In 201 of the 448 batches something read again after being forgotten had to go a second time: the target does not hold it.

What the engine does differently from the design:

1. A `compaction/prune` with mode `card` or `thinking` carries its new text and, for a card, the lines that stand whole. Trim and mask keep their budgets. One `compaction/batch` per batch has the target, the functions in use and the pinned ones let go, and the steps since the last batch.
2. The message after a prune goes out after every batch, not at most every 20 steps: the one before says that things stand which no longer do.
3. "Never twice within 10 steps unless the trigger is reached again" needs no code: only the trigger starts a prune.
4. On `/compact` a failed summary lands the prune only as far as the 75% target, so nothing below it.
5. The chat template writes `reasoning_content`, trimmed, in the reply's think block and the tool calls after it. A shortened thought is an ordinary thought there.

The rule that decides, fixed before any real use. After 10 real sessions that pruned by use, `python3 tools/reread.py` prints both numbers first:

- Read again after it was forgotten, prunes counted, files not edited in between. Baseline: 21.2% over 70 sessions (15.1% over 56 when only summaries count). At 10.6% or less it stays. Above 15.9% it is removed. In between, 10 sessions more.
- Thinking tokens per step after the first prune, against the steps before it and against the old sessions. The old sessions go from 690 to 782 on their own, +13%. If the new ones are more than 25% above both their own steps before and the 782, the model thinks again what it lost, and `--keep-thinking` becomes the default.

From the commit "engine-server: close a thought that only repeats itself" on, once an engine-server with it runs, the second number is no longer comparable: the engine closes long thoughts itself, so the tokens per step fall for another reason. The first number stays valid.

Not proven: that the model reads less, or that it works as well with its old long thoughts shortened. No model ran. A read counts as forgotten when any batch came in between, even if its text still stood, and by use there are more batches: the first number is harder on the new way than on the old.

The estimate bug and its fix (2026-12-24 19:02): `Compactor::estimate` counted the last reply twice — its bytes in the growth since the request, its tokens in `completion_tokens`. In a real session a reply of 16,374 tokens made the estimate 130,711 when the context was about 113,500. The loop now calls `reply_entered` where each reply enters the conversation (or is skipped), and the estimate counts the reply once. The 10 real sessions of the rule above count from this commit on.

**The verdict (2026-12-25)**

`python3 tools/reread.py -n 22 --until 2026-12-25T10:50`: the 22 logs last written before 2026-12-25 10:50, and of those the 10 with a `compaction/batch` are exactly the first 10 real sessions whose batch started after `1b1aeef` (2026-12-24 19:03). Its first lines:

```
read again after it was forgotten, files not edited in between:
  prune by use    1.7% (10 sessions)   counting summaries only   0.0% (1 sessions)
  before it          - (0 sessions)   counting summaries only      - (0 sessions)
thinking tokens per step, sessions with a prune, before and after their first one:
  prune by use     579 -> 955 (+65%), 10 sessions
  before it          - (0 sessions)
```

1.7% was read again, over the 10 sessions: at the limit 10.6% or less it stays, and the baseline was 21.2% over 70 sessions. Above 15.9% the rule removes it; in between, 10 sessions more. It stays. The second number, 579 -> 955 (+65%), is no longer comparable (above): the engine closes long thoughts itself, so it is reported, not used.

**Audit, 2026-12-25**

The 1.7% came from the first 10 sessions, most of them short. `python3 tools/reread.py -n 250`, the share of what is read again after it was forgotten, files not edited in between, over both kinds:

| kind | overall | 1-2 forgets | 3-5 forgets | 6+ forgets |
| --- | ---: | ---: | ---: | ---: |
| prune by use | 22.2% (27 sessions) | 1.8% (12) | 20.7% (5) | 31.9% (10) |
| before it | 21.0% (72 sessions) | 6.0% (27) | 17.7% (19) | 25.8% (26) |

The gain shows only in short sessions. A session that forgot once or twice re-reads 1.8% (prune by use) or 6.0% (older); one that forgot six times or more re-reads 31.9% or 25.8%. Long sessions do not improve. The reason is that in a long session each prune frees less than the one before — the first frees about 28k tokens, later ones about 11k — because old leftovers are never cleaned, so the code that was just read is let go again and again. The 1.7% verdict above does not hold for long sessions: it measured the short sessions the rule helps.

What Part 1 changes: a prune alone is now accepted when it lands at or below 0.8 of the trigger (a named constant, was 0.9 inline), and the older harness notes — the notebook and todo-reminder messages a newer one replaces — give way to the newest, logged as notes-mode prunes so a resume rebuilds the same bytes. This cleans the leftovers the long sessions pile up; whether it moves the 6+ group is measured again after 10 sessions with 6 or more prunes on the new engine (PLAN.md).

**Audit, 2026-12-27**

`python3 tools/reread.py -n 400 --since 2026-12-26T00:00`: the 47 sessions that started on or after 2026-12-26 00:00, 18 of them prune by use, all on the fixed engine. The share of what is read again after it was forgotten, files not edited in between, by how many times the session forgot (summaries + prune batches):

| forgets | share (prune by use) |
| --- | ---: |
| 1-2 | 6.1% (4 sessions) |
| 3-5 | 15.7% (3 sessions) |
| 6+ | 26.5% (11 sessions) |

The rule, fixed before the run, for the 6+ group that prunes by use: under 10 sessions, no verdict, only the number and the count; at or below 25.8%, the fix works, long sessions are no longer worse than before; over 25.8%, the fix is not enough. There are 11 sessions, so the verdict applies. 26.5% is over 25.8%: the fix is not enough. The group is down from the 31.9% of the audit of 2026-12-25, but the rule compares with the 25.8% of the sessions before prune by use, not with the 31.9% of prune by use before the fix of 2026-12-25.

One limit: most of these sessions also folded applied edits (see "Fold applied edits", 2026-12-26), so the number measures both changes together, not the compaction fix alone.

Why they read again what they forgot: `python3 tools/reread.py -n 400 --since 2026-12-26T00:00 --why`. The 6+ group read again 1,563,212 characters after forgetting them, files not edited in between, 26.5% of the 5,892,123 characters those 11 sessions read. Each character joins the group of the first forgetting that landed after its last read, by what forgot it and the steps from that forgetting to the new read, a read in the step the forgetting landed in counting 1 step:

| what forgot it | steps from it to the read | chars | share of the read again |
| --- | --- | ---: | ---: |
| prune batch | 1-20 | 649,990 | 41.6% |
| prune batch | over 20 | 840,812 | 53.8% |
| summary | 1-20 | 37,392 | 2.4% |
| summary | over 20 | 35,018 | 2.2% |

The four groups add up to the total the tool reports for the 6+ group. The 10 files with the most characters read again:

| file | chars | share |
| --- | ---: | ---: |
| app/src/strip.rs | 235,784 | 15.1% |
| app/src/layout_test.rs | 205,589 | 13.2% |
| app/src/main.rs | 204,420 | 13.1% |
| app/src/composer.rs | 83,007 | 5.3% |
| app/src/gauge.rs | 70,692 | 4.5% |
| app/src/state.rs | 64,604 | 4.1% |
| crates/dsh-agent/tests/serve.rs | 62,767 | 4.0% |
| crates/dsh-agent/src/serve.rs | 60,203 | 3.9% |
| crates/dsh-agent/src/compaction.rs | 56,952 | 3.6% |
| crates/engine-wire/src/sse.rs | 55,413 | 3.5% |

The rule, fixed before the run, on the first command: one of the two 1-20 groups at 40% or more is the cause to fix, prune or summary, the larger one when both are over; the two groups over 20 steps adding up to 60% or more is normal work and nothing is changed; anything else is no single cause. The prune batch 1-20 group is 41.6%, over 40%, and the larger of the two: the cause to fix is the prune batch. The two over-20 groups add up to 56.0%, under 60%, so that rule does not fire. The 1-2 prune-by-use group over all the sessions, `python3 tools/reread.py -n 400`: 2.7% (16 sessions).

## Close a thought that only repeats itself (2026-12-24)

`python3 tools/think_stop.py --until 2026-12-24T19:40`, no model. Every policy gives a cut point, or none, for the replies with more than 6,000 characters of reasoning. `saved` is a share of all the model time. `code` is the cut replies that write code and lose an identifier, over the cut replies that write code; `ids` is the mean of such identifiers.

```
150 sessions, 15673 replies, 25.6 h of model time; 1679 replies with more than 6000 characters of reasoning: 47.3% of the time
  low: 6621 replies, 600 long, 93 of them write code
  high: 9052 replies, 1079 long, 161 of them write code
  LOSS if the whole thought were cut: 13.2%; 112 control texts
                           |              low              |             high              |             both             
    policy                 | cuts  saved   LOSS    code  ids | cuts  saved   LOSS    code  ids | cuts  saved   LOSS    code  ids | length
A   cap 8k                 |  452  22.4%   8.2%  13/69   0.5 |  831  22.8%   8.5%  25/137  0.6 | 1283  22.6%   8.4%  38/206  0.6 | 100.0%
A   cap 10k                |  348  18.9%   7.8%  10/53   0.5 |  645  18.9%   9.5%  21/109  0.7 |  993  18.9%   8.9%  31/162  0.6 | 100.0%
A   cap 12k                |  283  16.2%   7.1%   9/37   0.6 |  524  15.9%   9.7%  16/90   0.6 |  807  16.0%   8.8%  25/127  0.6 | 100.0%
A   cap 15k                |  217  13.0%   7.8%   8/27   0.5 |  392  12.3%   9.9%  14/67   0.6 |  609  12.6%   9.2%  22/94   0.6 | 100.0%
A   cap 20k                |  144   9.1%   4.9%   5/21   0.3 |  252   8.4%  11.9%   7/39   0.4 |  396   8.6%   9.3%  12/60   0.4 | 100.0%
A   cap 25k                |  106   6.4%   5.7%   5/12   0.4 |  163   5.7%  12.9%   6/22   0.5 |  269   6.0%  10.0%  11/34   0.5 | 100.0%
A   cap 30k                |   80   4.5%   5.0%   4/10   0.4 |  117   4.0%  11.1%   1/14   0.3 |  197   4.2%   8.6%   5/24   0.3 | 100.0%
A   cap 40k                |   47   1.8%   0.0%   3/8    0.4 |   68   1.9%   4.4%   0/5    0.0 |  115   1.9%   2.6%   3/13   0.2 | 100.0%
A   cap 50k                |   19   0.6%   0.0%   3/5    0.6 |   36   0.7%   2.8%   0/1    0.0 |   55   0.7%   1.8%   3/6    0.5 | 100.0%
B   doubts 15              |  504  24.1%   7.3%  10/59   0.4 |  955  25.3%   8.9%  23/130  0.6 | 1459  24.9%   8.4%  33/189  0.5 |  96.5%
B   doubts 20              |  459  22.5%   7.2%  10/50   0.4 |  854  23.5%   9.0%  22/113  0.6 | 1313  23.1%   8.4%  32/163  0.5 |  91.2%
B   doubts 30              |  350  18.5%   6.6%   8/37   0.4 |  647  18.7%   9.6%  16/95   0.5 |  997  18.6%   8.5%  24/132  0.5 |  84.9%
B   doubts 40              |  268  14.7%   7.1%   8/29   0.5 |  473  14.7%  10.4%  11/70   0.5 |  741  14.7%   9.2%  19/99   0.5 |  80.9%
B   doubts 60              |  164   9.6%   7.3%   5/17   0.3 |  274   9.3%  12.0%   6/30   0.5 |  438   9.4%  10.3%  11/47   0.4 |  80.0%
B   doubts 80              |  111   6.3%   5.4%   3/13   0.2 |  170   6.1%  15.3%   6/15   0.9 |  281   6.2%  11.4%   9/28   0.6 |  76.7%
B   doubts 100             |   70   4.2%   1.4%   3/9    0.3 |  110   4.2%  16.4%   2/10   0.2 |  180   4.2%  10.6%   5/19   0.3 |  77.6%
C   w100 n1 <0.35 x1       |  562  25.9%   7.1%  17/84   0.6 | 1010  26.6%   8.9%  31/154  0.6 | 1572  26.4%   8.3%  48/238  0.6 | 100.0%
C   w200 n3 <0.75 x2       |  165   9.6%   8.5%   6/28   0.5 |  323   9.9%  10.2%  11/63   0.6 |  488   9.8%   9.6%  17/91   0.6 |  33.3%
C   w100 n2 <0.50 x3       |  154   9.0%   7.1%   6/25   0.8 |  315   9.5%   9.5%   8/55   0.3 |  469   9.3%   8.7%  14/80   0.5 |  34.9%
C   w100 n2 <0.60 x6       |  146   8.7%   6.8%   6/21   0.6 |  287   9.0%  10.5%   8/43   0.7 |  433   8.9%   9.2%  14/64   0.7 |  36.3%
C   w200 n2 <0.50 x2       |  144   8.6%   6.9%   6/20   0.8 |  278   8.9%  10.8%   7/44   0.4 |  422   8.8%   9.5%  13/64   0.5 |  37.8%
C   w300 n3 <0.70 x1       |  153   8.6%   7.2%   5/29   0.5 |  318   9.4%   9.7%  10/60   0.4 |  471   9.1%   8.9%  15/89   0.5 |  38.4%
C   w100 n3 <0.85 x6       |  167   9.6%   9.0%   6/24   0.5 |  365  10.6%   9.3%   9/54   0.6 |  532  10.3%   9.2%  15/78   0.6 |  38.9%
C   w200 n4 <0.90 x3       |  172  10.6%   7.6%   7/26   0.6 |  335  10.2%   9.9%  11/55   0.8 |  507  10.4%   9.1%  18/81   0.8 |  39.5%
C   w200 n4 <0.85 x2       |  160   9.3%   8.1%   6/29   0.6 |  301   9.1%  10.3%  10/57   0.6 |  461   9.2%   9.5%  16/86   0.6 |  40.5%
D   w300 n3 <0.70 x1 d2    |  133   7.8%   8.3%   4/22   0.3 |  295   8.7%  10.2%   9/55   0.4 |  428   8.4%   9.6%  13/77   0.4 |  36.0%
D   w200 n4 <0.90 x3 d1    |  150   9.5%   8.0%   6/17   0.5 |  300   9.2%  11.0%  11/47   1.0 |  450   9.3%  10.0%  17/64   0.8 |  38.0%
D   w300 n4 <0.90 x2 d2    |  176  10.3%   9.1%   8/26   0.6 |  344  10.5%  10.2%   9/57   0.5 |  520  10.4%   9.8%  17/83   0.6 |  39.2%
D   w300 n3 <0.70 x1 d1    |  140   7.9%   7.9%   4/25   0.2 |  303   9.0%   9.9%  10/57   0.5 |  443   8.6%   9.3%  14/82   0.4 |  40.2%
D   w200 n3 <0.80 x2 d2    |  205  11.2%   8.3%   5/27   0.3 |  362  11.2%  10.8%  10/61   0.5 |  567  11.2%   9.9%  15/88   0.5 |  41.5%
D   w100 n2 <0.60 x4 d1    |  152   9.1%   5.9%   5/17   0.4 |  301   9.7%  11.0%   9/45   0.7 |  453   9.5%   9.3%  14/62   0.6 |  41.9%
D   w300 n2 <0.50 x1 d2    |  161   9.4%   8.1%   5/22   0.5 |  324  10.1%  10.8%   9/55   0.4 |  485   9.8%   9.9%  14/77   0.4 |  42.0%
D   w100 n2 <0.40 x1 d2    |  151   8.8%   6.6%   4/21   0.2 |  300   9.8%  11.7%   8/55   0.3 |  451   9.5%  10.0%  12/76   0.3 |  43.1%
most time saved: C w100 n1 <0.35 x1
winner: C w200 n3 <0.75 x2
```

`w200 n3 <0.75 x2`: windows of 200 words; a window is poor when less than 75% of its runs of three words are new against the reasoning before it; cut at the end of the second poor window in a row, never before 6,000 characters.

The choice is not the one the rule asked for (the most time saved with a LOSS of 10% or less). LOSS cannot choose: cutting the whole thought would lose only 13.2%, and nearly every policy passes. The one it picks, `w100 n1 <0.35 x1`, cuts 1,572 of the 1,679 thoughts at a median of 6,351 characters: a plain cap. So there is a control, `length`: the share of the cuts that length alone explains, from texts that keep adding. Both limits asked for stay hard (LOSS 10%, 8% saved), and inside them the lowest `length` wins.

Ten random cuts read by hand (`--read NAME`): with `w100 n1 <0.35 x1` 4 of 10 were right; with `w200 n3 <0.75 x2` 7 of 10. The three wrong ones were still designing or tracing a test by hand. The right ones are decisions taken again and loops of "Making the call. Let me run it."

The same choice made on the older half of the sessions, scored on the newer half (`--split`; the older half alone chooses a neighbour):

```
older half:
  A cap 8k                 cuts  780  saved 20.8%  LOSS  9.6%  length 100.0%
  B doubts 30              cuts  600  saved 16.7%  LOSS 10.0%  length 80.9%
  C w300 n4 <0.80 x1       cuts  270  saved  8.1%  LOSS  9.6%  length 34.1%
  D w100 n3 <0.60 x1 d1    cuts  298  saved  9.0%  LOSS  9.4%  length 44.0%
newer half:
  A cap 8k                 cuts  503  saved 25.8%  LOSS  6.6%  length 100.0%
  B doubts 30              cuts  397  saved 21.8%  LOSS  6.3%  length 94.9%
  C w300 n4 <0.80 x1       cuts  181  saved  9.2%  LOSS  5.5%  length 71.5%
  D w100 n3 <0.60 x1 d1    cuts  193  saved 11.2%  LOSS  6.2%  length 87.9%
```

What this does not show: a third of the cuts are what length alone would give, so it still closes thoughts that add. For `w200 n3 <0.75 x2` the LOSS is 11.4% on the older half, over the limit, and 6.9% on the newer. The control has only 26 texts in the newer half, so `length` is rough there. The time saved is an upper bound: the model may think again in the next step what it did not finish.

### In engine-server

`--think-stop on|off`, on by default (`crates/engine-server/src/repeat.rs` and `Driver::chat_stream_token`). A request at effort low or high runs in slices while it thinks: a BGEN of 1,536 tokens, then of 512. At each length BDONE the reply goes on after an empty MORE. When the thought repeats itself the MORE carries the wrap text and the last BGEN all the room left. Past the thinking there are no more slices. The 16K budget is still the last limit. xhigh, medium and requests with a seed are never sliced (every run draws from the seed's start again). Each early close is one line in the log: `engine-server: think-stop closed a thought: 3584 tokens written, it repeats itself (new in the last windows: 61%, 58%), effort low`.

- BSTOP and then MORE is not possible: serve answers `ERR MORE: the last run ended with cancel`.
- The grammar needed a change in serve (engine-core). A BGEN after a MORE started it afresh at the last think tag, so a reply cut inside a tool call went on without its grammar (the 16K budget could already do that). Now it starts on the prompt and the reply is fed to it. Serve says `more_grammar=1` in its INFO line, and without that word engine-server does not slice.
- What a pass costs: the two empty MOREs in the old logs read their prompt in 1.4 and 0.2 ms, because nothing is read again. One window goes without drafts, and the grammar starts again: not measured. The 1,679 long thoughts would have taken about 8,400 extra passes; every 10 ms per pass is 0.09% of the model time. Closing at the end of a slice, not at the exact character, leaves 9.1% of the 9.8% saved.
- `repeat.rs` and the tool cut at the same character in all the 1,886 long thoughts of the logs (541 cuts).

One short check on the real engine, with the real cost of each pass: `tools/gpu_check.sh --max-minutes 10 think-stop -- python3 tools/think_check.py`. Run on the real engine and it passed: a tool call crossed a slice and kept its grammar.

How it will be judged: `python3 tools/think_trial.py`. It finds the start by itself (the first server log that says `think-stop on`) and compares the first 10 real sessions after it with the 20 before: model time per step, tool calls that fail, edits that fail or are repeated. The tasks that had to be corrected are counted by hand; `--turns` prints the later messages. When either share of failures grows by more than a fifth, the default becomes off.

The rule is weak on small counts: 20 sessions have about 390 edits and 13 bad ones, so a few more by chance pass the fifth. The command prints the counts beside the shares.

Not proven: that the answers are as good after an early close, and that the time is saved and not spent again in the next step.

**The verdict (2026-12-24)**

| | sessions | steps | time/step | thought (chars) | closed per 100 | failed | edits bad |
|---|---|---|---|---|---|---|---|
| before | 20 | 2499 | 4.68 s | 2278 | 0.5 | 1.2% (34/2834) | 2.6% (10/385) |
| with | 10 | 757 | 4.75 s | 2564 | 5.8 | 1.0% (9/904) | 0.6% (1/163) |

No share of failures grew, so it stays on. The time per step did not fall; more of these sessions ran at effort high, so the two rows are not equal work, and the saving is not shown. The two empty MOREs and the slices cost 2.4 s over 405 continuations. On the real engine `think_check.py` passed: a tool call crossed a slice and kept its grammar.

## Review by the same model in a fresh session (2026-12-25)

- Two commits with faults already known were reviewed by the local model, effort high, in a new session. In `2f8c2f6` it found 1 of 3, no false fault, and 1 real fault nobody had seen. In `45a97b1` it found 2 of 3, no false fault, with one question added to the prompt: where the size, the position and the value of each thing come from.
- The rule fixed before the second one: 2 or 3 found, the button is built.
- First real use, on `914b1b6`: 1 fault, real, a regression of that same commit (Go back on the first message left the composer empty), fixed in `5bc7bdd`. It took 7.8 minutes.

**Real uses so far**

| commit reviewed | time | faults reported | real | fixed in |
|---|---|---|---|---|
| `914b1b6` | 7.8 min | 1 | 1 | `5bc7bdd` |
| `4adc60e` | 3.0 min | 0 | - | - |
| `51bc78e` | 11.0 min | 1 | 1 | `290eff7`, `ef1d7d1` |
| `c7521ac` | 7.3 min | 2 | 1, and 1 marked doubtful by the reviewer and not fixed | `9adb4ab` |
| `93d735a` | 8.3 min | 2 | 2 | `0a303f0`, `ed411fb` |

5 real faults, no false one, 1 doubtful.

- Limits: two trials and five real uses; in both trials it called clean a part that had a fault; the reviewer is told to change nothing, but nothing blocks it.
- In `c7521ac` it missed a second fault beside the one it found: a failed action hid the real state of the model. Claude found it while checking the report.
- The first fix for `51bc78e` covered only a file without changes; the crowded header needed a second one.
- Do not use Fix on code that stops the model server: a test that acts as the user would stop the model that runs the agent. Write the task by hand and test it on screen.

## Two agents: the rules on the real history (2026-12-25)

`crates/dsh-pair` holds the rules two agents share while they split, review and join their work, each in its own copy of the repo. The board only decides: no git, no model, no files, no threads, no clock.

`examples/history.rs` replays the repo's real history on them. Claude measured it with a Python prototype of the same rules: the 121 code commits from `6caccf1` to `ef0e9d4`, each task knowing only the files it touched, were replayed on two branches. The result: 0 conflicts, the final code identical, and the 19 intermediate states that had never existed all compile.

The hands are full clones, not worktrees: a worktree commits into the main repo's .git, outside the folder the sandbox lets a session write. Claude ran these git steps in a Python prototype on the 121 commits, 113 joins, and again with 49 fixes added after reviews: no conflict, nothing lost, final code identical.

## The pair loop on the real history (2026-12-25)

`src/pair.rs` ties the Board and the hands: one thread for A, one for B and one that joins, under one Mutex and one Condvar, no sleeping and no polling. The first hands had four faults, each fixed with a test that failed before the fix:

- `join` and `show` counted commits from the end of the other copy's branch main, so an agent that committed while a join ran shifted the count and unfinished work reached main. Both now take the tip the caller counted and fetch that hash from the copy. It shows as a join bringing the wrong commits: with the writer having t1 counted and then committing t2 without telling, the old join brought t2, not t1.
- A commit whose change is already in main made the cherry-pick stop as empty and every later join fail. The cherry-pick now runs `--allow-empty --keep-redundant-commits` and aborts on every failure path. It shows as the second agent's join returning an error when both agents made the same change.
- Git ran the hooks found in a copy, and an agent can write there, so a hook ran outside its sandbox. Every git call now passes `-c core.hooksPath=/dev/null -c core.fsmonitor=false`. It shows as a post-checkout hook planted in a copy running on hide.
- A session that died left its copy mid-rebase or mid-cherry-pick. `reset(agent, commit)` now aborts that, forces main, hard-resets and cleans; `work` returns an error when the copy is not on branch main. It shows as a half-commit and a new file surviving a reset that should have removed them.

The loop had a fault of its own: a join of a line waited for the agent's whole write or fix, because the busy flag stayed true until the worker returned; with a real model that is minutes, and approved work should not wait for it. The race is only between a join and the update, so the busy flag now lifts, and the others wake, the moment the update leaves the line on top of main, before the worker runs. The join is safe then, because it works from the tip, count and open it copied under the lock, not from the end of the branch. It shows as a join of an approved task waiting for the whole write of the agent's next task.

`examples/pair_history.rs` replays the same 121 commits with real git: the worker's write applies the real change of each commit, review is clean, no checks. Three runs, the threads taking a different order each time; run one printed:

```
tasks 121
joins 37
reviews 108
A wrote 118 tasks, B wrote 3 tasks
seconds 15.4
final code identical: yes
```

The three runs printed joins 37, 15 and 35, A writing 118, 112 and 118 tasks, in 15.4, 15.2 and 15.0 seconds; every run ended `final code identical: yes`.

Known limit: the board serialises only the files a task declares. Two tasks that touch the same file without declaring it are not seen to collide; when their lines rebase onto main the rebase conflicts and the run stops for a person (`on_top` false), it does not guess.

## The attachment marker no longer shows in the box (2026-12-25)

Pasting an image wrote `[image: <file>]` into the text box, so the user saw the marker text; the engine finds images by that marker, so it could not just be hidden. Now attachments live beside the text: the box holds the text only, images and dropped or picked files draw as cards above it, and the stored form stays one string — the text, a blank line, then one marker per attachment — which the app joins and splits wherever it sends, queues, keeps a draft or puts stored text back.

## Fold applied edits (2026-12-26)

`--fold-edits` (off by default) lets old `edit` and `write` calls that already applied leave the context, call and result together, and one short user note takes their place. Measured with `examples/forget_replay.rs` on the 150 newest session logs, no model, both runs on the same `scratch/replay-sessions` copy; each run keeps the check that a resumed session rebuilds the same bytes.

Rule, fixed before the run: `--fold-edits` ships only if it has at least 25% fewer summaries.

Without `--fold-edits`:

```
58 sessions that pass the trigger; every resume rebuilt the same bytes
batches 340 (5.9 per session), within 10 steps of the last 32, to 65% 106, median freed 31149 tokens
summaries 70, cards 2457, cut results 3388, shortened thoughts 3237, replaced notes 169, folded edit steps 0
functions in use let go 7178 (in 194 batches), pinned ones 4349 (in 122); largest message after a prune 1961 characters; slowest prune 4 ms
```

With `--fold-edits`:

```
58 sessions that pass the trigger; every resume rebuilt the same bytes
batches 379 (6.5 per session), within 10 steps of the last 32, to 65% 111, median freed 30999 tokens
summaries 52, cards 2661, cut results 3483, shortened thoughts 2961, replaced notes 184, folded edit steps 1406
functions in use let go 7370 (in 210 batches), pinned ones 4474 (in 125); largest message after a prune 1975 characters; slowest prune 4 ms
```

18 of 70 summaries avoided = 25.71%, at or above the 25% rule, so the flag ships. What a replay cannot show: whether the model, seeing the note instead of the old calls, reads the file more often or makes more failed edits — that needs a live model, not a log.

Live trial (2026-12-26). Rule, fixed before it: at least 10 long real sessions and at most 5.9% failed edits. 11 sessions folded edits: 3 of 455 edit and write calls failed, 0.7%. It passes. Against the 3 long sessions of the same day without the fold (834 steps), the 12 with it (2,493 steps) made 0.24 summaries per 100 steps instead of 0.60, and 3.3 prunes instead of 4.1; reads of something already pruned were 7.6% of the reads instead of 7.0%. The two groups did different tasks, so this is a sign, not an exact effect. The cost of all compactions in 268 minutes: 81 prunes of 9.6 s (median) and 6 summaries of 22 to 53 s, about 16 minutes, 6%. A prune costs time because the model reads again nearly the whole context (median 77,500 tokens); only the first 3,132 come from the cache.

## The moving gauge (2026-12-26)

What the moving gauge costs, measured on the window itself while this session ran — the session was the load. `top -b -d 2 -n 200 -p 359579` on the dsh-app process, 200 samples of 2 s; top counts per thread, and the machine has 12 threads, so the divided-by-12 column is the share of the whole machine. The log also held 10 samples of the window's previous instance (PID 355331, before its restart at 15:31:56); they are excluded.

Rule, fixed before the run: over 36% of one thread on average in the sleep or in the writing phase, the loop goes from 16 ms to 33 ms.

Phases, by the wall clock of the session: sleep 15:32:15-15:32:45 (30 s of nothing), cargo 15:32:46-15:34:00 (the root and app `cargo test --release` runs), writing 15:34:02-15:38:50 (the README edits until the last sample).

| Phase | Samples | Average %CPU (one thread) | Highest %CPU (one thread) | Average / 12 | Highest / 12 |
|---|---|---|---|---|---|
| sleep | 14 | 92.8% | 94.0% | 7.73% | 7.83% |
| cargo runs | 37 | 87.2% | 100.0% | 7.27% | 8.33% |
| writing | 145 | 56.4% | 96.0% | 4.70% | 8.00% |

The verdict: the rule fires — the sleep phase averages 92.8% and the writing phase 56.4%, both over the 36% of one thread, so the needle loop goes from 16 ms to 33 ms. No code was changed in this task; the finding stands for the next one.

Note (2026-12-27): the loop stayed at 16 ms — `NEEDLE_TICK` is still 16 ms
in `app/src/main.rs`, and no task ever changed it. The verdict above never
fired in code. The main cost was not the needle but the sidebar, which
built every session row on every frame; with only the visible rows built
(the virtualized list, "The cost of one frame"), the window fell from 84.2%
to 16.0% of one thread while the model writes. The needle then got its own
view: 0.12 ms per tick instead of 1.21 ms ("The needle tick as its own
view"). The verdict above is kept as it was written.

### The needle during a tool call (2026-12-26, later)

Fault: `StreamParser::merge_tool_call` reported the tool's name to the delta hook but never its arguments. The window counts the characters of the deltas it receives, while the step's output tokens include the arguments, so the tokens per character it learned were too high: 0.48 in a real session, against 0.26 to 0.32 for plain text. The needle read too high, and during a long edit no delta arrived and the needle fell to 0.

Fix: the hook now reports every non-empty arguments piece as a `"tool-args"` kind, after the name; `DeltaSink` sends it out as a `session.delta` like the others, grouped every 30 ms. The pieces never join the accumulated text or reasoning and never reach the session log. The window counts their characters like any other kind — no row, no text change — and the `live_rate` formula stays. The ratio then stays at the plain-text figure and the needle keeps moving while the model writes a tool call.

### The needle's three springs (2026-12-26, later)

The needle's spring is no longer one figure set: `Needle::advance` takes a mode besides the target and the elapsed time, and the mode picks the figures — Writing (a live rate) W = 5.0, Z = 0.95, the same going up and going down; Rest (no live rate) W = 1.9, Z = 0.95; Sweep (the ignition sweep) W = 12.0, Z = 0.55, as before. The sub-steps, the limits at 0 and 412 and the 50 ms cap stay. `needle_tick` picks the mode — Sweep while the ignition sweep runs, else Writing with a live rate, else Rest — and the loop stays alive until the needle is still, as today. The number under the needle is the real rate (the target) with a live rate; without one, and during the sweep, the needle's own `x`, rounded and without the tremble, so it goes down with the needle to 0; the "—" rule and the 5 changes per second stay. The tremble's amplitude is 1.6 with a live rate, 0 without.

Measured by the tests, with 16 ms frames: Writing, from 0 to 220, reaches 198 at 0.736 s (the task's 0.73 ± 0.06) and peaks at 220.01, never passing 222; Rest, from 220 to 0, is at 172.38 after 0.448 s (the task's 172 ± 4) and at 21.87 after 1.92 s, under 22.

## The cost of one frame (2026-12-26)

One redraw of the window costs about 15 ms of CPU (see "The moving gauge"
above). The suspect was the sidebar: `sidebar_block` built every session
row on every frame. This task measured it, and the measurement confirmed
it, so the rows are now a virtualized list.

### The CPU of the real window (STEP 1)

`top -b -d 2 -H -p 452749` on the running window (12 logical CPUs), one
sample every 2 s, the first iteration of each phase dropped (it is the
cumulative average since process start):

| Phase | Samples | Main thread (render) average %CPU | Main thread highest | Process sum average |
|---|---|---|---|---|
| idle (`sleep 30`) | 15 | 4.8% | 19.4% | 4.9% |
| working (agent at the keyboard) | 42 | 84.2% | 98.5% | 84.5% |

Every other thread stays under 0.2%. The render thread alone carries the
redraws: while work happens it sits at 84% of one core, which is the
15 ms-per-frame figure arriving at the loop's rate.

### The cost by part (STEP 2, `frame_cost`, before the fix)

`app/src/layout_test.rs`, `#[ignore]` test `frame_cost`: a 1700x800
window, a session with 60 transcript items, 200 frames with `cx.notify()`
before each one, median of the last 180 after 20 frames of warm-up.

| Case | Median frame |
|---|---|
| 0 sidebar rows | 0.93 ms |
| 50 sidebar rows | 1.62 ms |
| 263 sidebar rows | 6.04 ms |
| 263 sidebar rows, sidebar hidden | 0.80 ms |

The rule, fixed before measuring: the sidebar is confirmed if hiding it
with 263 rows removes at least half of the frame's time. Hiding it
removes 5.24 ms of the 6.04 ms frame — 86.7%. Confirmed. The 263-row
frame costs 6.49 times the 0-row frame.

### After the fix (STEP 3)

The rows are a gpui `list()` with a `ListState` kept in `ChatView`: the
item model is the group labels and the rows in today's order (plus the
"In conversations" heading, its hits and the "Archived (n)" toggle), and
only the visible items and a 40 px overdraw are built. A change to the
rows splices the ListState (the scroll anchor keeps the position); a
change of the sidebar width remeasures it. The look, the search, the
rename, the archive, the row menus, the selected row, the scrollbar and
the scroll position are unchanged; no layout test needed a new
expectation (the one test that reads row bounds has both rows in view).

| Case | Median frame |
|---|---|
| 0 sidebar rows | 0.93 ms |
| 50 sidebar rows | 1.08 ms |
| 263 sidebar rows | 1.10 ms |
| 263 sidebar rows, sidebar hidden | 0.83 ms |

The goal: with 263 rows, a frame costs at most 1.3 times what it costs
with 0 rows. It costs 1.18 times. Met — the 263-row frame went from
6.49 times to 1.18 times the 0-row frame, and hiding the sidebar now
removes 25.1% of a 263-row frame instead of 86.7%.

### The window with the new sidebar during the test fix (2026-12-26)

`top -b -d 2 -H -p 490583` on the running window (12 logical CPUs), one
sample every 2 s, the first iteration of each phase dropped (it is the
cumulative average since process start). The phases: `cargo test
--release` runs and checks (command), one `sleep 20` (sleep), and the
agent's own replies and edits (writing).

| Phase | Samples | Main thread average %CPU | Main thread highest | Process sum average | Sum / 12 average | Sum / 12 highest |
|---|---|---|---|---|---|---|
| command (cargo) | 71 | 8.3% | 24.0% | 8.5% | 0.71% | 2.08% |
| sleep 20 | 11 | 3.2% | 18.0% | 3.3% | 0.27% | 1.54% |
| writing | 9 | 16.0% | 18.5% | 16.4% | 1.37% | 1.58% |

The rule, fixed before the run: over 36% of one thread on average in the
writing phase, the needle becomes its own view; else it stays as it is.
The writing phase averages 16.0% of one thread (1.37% over the 12
threads), under the 36% threshold. The rule does not fire: the needle
stays as it is.

### The needle tick as its own view (2026-12-26, after the CPU rule above)

The CPU rule above weighs the needle against the whole window's redraw
cost; the task that follows weighs it against what one tick actually
forces. `needle_tick` called `cx.notify()` on `ChatView`, and gpui marks a
view and all its ancestors dirty, so every tick rebuilt the whole window.
The needle is now a sibling of `ChatView` under a root `WindowShell`:
`ChatView` is placed with `Entity::cached`, so a tick that notifies only
the needle reuses the chat's last frame instead of rebuilding it.

`app/src/layout_test.rs`, `#[ignore]` test `needle_frame_cost`: 263 rows,
200 frames each, median. Case a is the old behaviour — `cx.notify()` on
`ChatView` before each frame; case b the new one — a `ChatView` cached at
full size with a needle sibling, notifying only the sibling. The rule,
fixed before measuring: b costs at most half of a.

| Case | Median frame |
|---|---|
| a — notify `ChatView`, the whole window | 1.21 ms |
| b — notify the needle sibling | 0.12 ms |

b is 0.12 ms, at most half of a (0.60 ms): the rule passes. During b's
200 frames `ChatView` renders 0 times. The needle lands on the gauge's
bounds — also after a resize and with the sidebar hidden — and
`needle_on_top()` is false, with the gauge drawn complete by `ChatView`,
whenever the settings panel, a row tooltip, the context detail, the file
panel or the `@`/`/` popup can cover it.

Verdict: the rule fires. The needle keeps its own view; a tick redraws
only the needle, and the window behind it is reused.

## Cards with the lines that served (2026-12-27)

Counted over the logs of the sessions that prune by use, without a model:

- When the model reads forgotten text again, it uses 25% of the lines.
- A line that served after the first read serves again 70% of the time, the others 14%.
- Of the names it goes back for (757 reads), a card with the signatures has 5%. The lines that served have 17% with 5% of the text, and 40% with 15%.

This does not show that the model reads less.

The trial, written before any real use. Every prune flips a coin, `signatures` or `used-lines`, logged in `compaction/batch`. It is read at 300 prunes, about 150 of each kind, enough to see a cut of about 20%. Per prune: the tokens of file text read again in the next 20 steps, or until the next forgetting. A linear regression compares the two kinds, with the context before the prune, the tokens freed, the steps since the last prune and the session held fixed. Beside it, per kind: the steps until the next prune, the failed edits and the seconds.

How it is read: the 95% interval, not the average. If it includes zero, no difference was seen and the signatures stay. If it is below zero, the seconds saved are set against the seconds of any extra prune.

A second coin, apart from the first: a note or no note before the prune ("note" in `compaction/batch`). It is read together with the cards, at 300 prunes, in the same regression, with one term for each coin. Its cost, 4.4 seconds measured, counts against what it saves. From 2026-12-27 the sessions may run on another model pack (the first line of the server log says which), so the pack is held fixed too.

## What a note costs at a prune (2026-12-27)

What was sent: `tools/note_cost.py` (Python 3, stdlib only), one run, one request at a time, 180 s timeout each. The three bodies are the captured requests `scratch/e4/http/20261221-105527.281277-0448/req.json`, `scratch/e4/http/20261221-103958.056892-0350/req.json` and `scratch/e4/http/20261221-114934.980541-0522/req.json` (116 to 181 messages, 26 tools, about 107k prompt tokens each). Per file, four requests in order:

- warm: the body as it is, with max_completion_tokens 1, to load the prompt cache.
- skip: the body plus the short note as one more user message, max_completion_tokens 4000, `"skip_thought": true`.
- think: the same as skip, without skip_thought.
- off: the same as skip, with `"reasoning_effort": "off"`.

warm, skip and think carry `"reasoning_effort": "low"`. `stream` and `stream_options` stay as they are in the body; the SSE is read to the end. The note is 5 lines: it asks for the whole understanding of the conversation in a `<findings>` block, at most 12 lines, one note per line, no tool call.

The table, in the order of the run. file is the captured session directory; seconds run from sending to the last byte:

| file | kind | seconds | prompt | cached | completion | reasoning chars | text chars | findings block | lines | tool |
|---|---|---|---|---|---|---|---|---|---|---|
| 20261221-105527.281277-0448 | warm | 12.92 | 107433 | 0 | 1 | 3 | 0 | no | - | no |
| 20261221-105527.281277-0448 | skip | 4.36 | 107564 | 107429 | 493 | 0 | 1807 | yes | 6 | no |
| 20261221-105527.281277-0448 | think | 8.82 | 107563 | 107559 | 1689 | 2672 | 3348 | yes | 9 | no |
| 20261221-105527.281277-0448 | off | 17.04 | 107564 | 0 | 707 | 0 | 2382 | yes | 8 | no |
| 20261221-103958.056892-0350 | warm | 12.75 | 107398 | 0 | 1 | 1 | 0 | no | - | no |
| 20261221-103958.056892-0350 | skip | 4.13 | 107529 | 107394 | 516 | 0 | 1975 | yes | 6 | no |
| 20261221-103958.056892-0350 | think | 4.12 | 107528 | 107524 | 667 | 161 | 2206 | yes | 9 | no |
| 20261221-103958.056892-0350 | off | 16.53 | 107529 | 0 | 581 | 0 | 2166 | yes | 9 | no |
| 20261221-114934.980541-0522 | warm | 12.57 | 106495 | 0 | 1 | 4 | 0 | no | - | no |
| 20261221-114934.980541-0522 | skip | 5.77 | 106626 | 106491 | 741 | 0 | 2551 | yes | 12 | no |
| 20261221-114934.980541-0522 | think | 6.78 | 106625 | 106621 | 1468 | 2627 | 2308 | yes | 11 | no |
| 20261221-114934.980541-0522 | off | 17.34 | 106626 | 0 | 732 | 0 | 2519 | yes | 13 | no |

Medians: skip 4.36 s, think 6.78 s, off 17.04 s.

What the counts show: the skip replies carry no reasoning at all (skip_thought works), and nearly the whole prompt is cached (the note shares the warm prefix). The off rendering differs from the low rendering, so it re-prefills the whole prompt: cached 0 and about 17 s, the cost of a step that only reads again.

The rule, fixed before the run: today the steps that only read again cost about 16.7 seconds per prune. The note goes on if the three skip notes have the whole block, none calls a tool, and their median is 5 seconds or less.

Verdict: all three skip notes have the whole `<findings>` block, none calls a tool, and the skip median is 4.36 s, at or below 5 s. The note goes on.

This measures the cost, not whether the note avoids a read.

## Basalt main and copied text (2026-12-27)

All with the Swift model, the D-PACE draft model and the 14 requests of `scratch/bench`.

- Basalt main 7dba4eec8 against 0.11.0: 205.7 against 210.3 tok/s, mean ratio 0.972 (95% 0.942 to 1.001), prompt reading 7,333 against 7,110 tok/s. Kept 0.11.0.
- Copied text in the Rust engine: off 206.2 tok/s, from 16 matching tokens 204.6 (mean ratio 0.964, 95% 0.906 to 1.008), from 8 204.2 (0.961, 95% 0.916 to 0.999). Stays off. The code was removed the same day; it is in d8f2438.

## Draft model: D-PACE, longer training (2026-12-27)

Same data as the 300-step run: 118 agent sequences, 5.76 million tokens. 900 more steps from the 300-step weights, `--pace 0.5 --rate 1e-4 --warm 50 --windows 32 --anchors 64 --seed 1`, about 5.6 s a step.

The exam, held-out sessions, tokens per round:

| model | Swift texts | old texts |
|---|---|---|
| v3 | 3.620 | 3.903 |
| D-PACE 300 steps | 3.779 | 4.081 |
| D-PACE 300 + 900 steps | 3.872 | 4.187 |

Free writing, 42 requests of `scratch/bench` sent twice: 2.764 tokens per round with the 300-step model and 2.766 with the longer one, with a margin of about 6% because each model writes a different text. The gain is measured in the exam, not in speed.

Real use on the Rust engine that day: v3 210.7 tok/s over 566 replies, D-PACE 300 steps 241.8 tok/s over 276 replies. Different work, so it is not a controlled comparison.

The longer one is in production: `Swift-Qwen4-35B-A3B-NVFP4-draftlong.basalt`.

## How many drafts to verify (2026-12-27)

22,069 windows with all 7 drafts verified (E5_WINDOW_LOG); rules chosen on 28 requests and checked on 14 others.

Basalt's acceptance table was made for another draft model: at a stated chance of 0.8 to 0.9 it assumes 0.75 and the longer model gets 0.66; at 0.2 to 0.3 it assumes 0.12 and the model gets 0.24.

A corrected table is worth +0.1% to +0.4%, depending on the assumed cost of one more row. Not adopted. A rule that knew the future would be worth +13% to +17%.

The weights of both D-PACE models, the exam rows, the token tables and the prepared texts are in "/mnt/hdd/04 Proyectos/dsh-rs/2026-12-27-swift"; the training rows were deleted.

## Parking a conversation in RAM (2026-12-28)

Measured on the card with Swift and draftlong, two real requests of 29,100 and 34,109 tokens taking turns.

- Turns 2 to 4, without parking against with it: tokens read again 29,698 against 13 (median); first token 3.10 against 0.38 s (median); writing 166 against 291 tok/s (all tokens over all time).
- Each chat alone, no turns: first token 0.09 s, 294 to 298 tok/s.
- A park takes 101 to 119 ms and 396 to 452 MiB; a return takes 66 to 94 ms.

Replies cannot be compared word for word: two runs without parking differ from each other at temperature 0. No errors.

Memory, 60 sends taking turns: from 19.3 GiB to a peak of 20.9 GiB at send 22, then flat, 20.6 to 20.8 GiB in the last 20. No leak.

## Three models on the same card (2026-12-29)

Real work of December 29: three models on the same RTX 5060 Ti, 44 or 45 consecutive replies each, from the engine logs.

| Model | Setup | Tokens per second | ms per window | tokens per window |
|---|---|---:|---:|---:|
| Qwen4 35B | one card | 226 | 14 | 3.1 |
| Muse Glimmer 1.5 30B, 3-bit | one card | 114 | 64 | 7.3 |
| Inkling 2 Mini | one card | 96 | 31 | 3.0 |
| Qwen4 | both cards, one conversation | 293 | 10 | 3.1 |

Part of the Glimmer run was at a 150 W limit; the next entry measures it.

Reading about 75,000 tokens again after a compaction took Glimmer 72 to 77 s, Inkling 30 s, Qwen4 over both cards 13 s.

Verdict: Qwen4 stays, one per card. The jobs were different, so this compares speed, not quality.

## The 150 W limit (2026-12-29)

Measured with Glimmer: a power limit of 150 W instead of 180 W made writing 3 to 4 percent slower and reading 3 to 5 percent slower.

## Two agents at work (2026-12-28 and 2026-12-29)

The runs of the two agents. "Speed" is the time both agents worked divided by the time that passed; it is not a comparison with one agent.

- December 28, two Qwen4, 2 tasks: 3.0 min, 1.50x.
- December 29, two Qwen4, 3 tasks: 30.5 min, all joined, 1.71x. The reviews found no fault, and at least one was left.
- December 29, Qwen4 and Inkling, the same plan: 50.7 min and stopped, 1 of 3 joined. Inkling found 2 real faults in tests that Qwen4 had missed.
- December 29, two Qwen4, the engine of this feature, 9 tasks: 82.9 min, 4 of 9 joined. The new reviewer found 3 real faults. The other 5 tasks were written and reviewed but did not join, because no task owned two empty functions; one agent finished them in 8 min.

## Two agents, one engine per card (2026-12-30)

- Minutes of each real run, in order: 12.9, 18.7, 12.5, 13.5, 23.3, 7.7 (stopped, 2 of 4 pieces joined), 7.4 (5 pieces), 10.8 (stopped, 6 of 7 pieces joined).
- Planning with the model: 86 to 235 s, average 174 s in 6 runs. The direct plan of a divided request: 10 ms.
- Reviews: 8 in one day, 0 fixes, about 4.5 minutes per run. They are now off unless a task says REVIEW: yes.
- One piece with several concerns took 15m 27s; pieces with one concern took 15 s to 2 min.
- A join costs 14 to 23 s with only the dsh-pair tests and about 67 s with the app tests.
- Writing speed on long replies: 164 tok/s on the card that draws the desktop, 215 tok/s on the free one.
- Seconds from the start of a piece to its first edit: 35 to 145 before the READ line and the session per module, about 6 to 90 in the first run with them. Different tasks, so this is not yet a fair comparison.
- On 2026-12-30 20:12:56 the guard stopped the engine of the desktop card: 171 MiB free, limit 300. Desktop programs then used about 1,564 MiB: gnome-shell 641, Firefox 316, Warp 281, Rustia 208. Changing Warp (281) for Ptyxis (54) gave back 227 MiB.
- Two stops had the same cause: a piece changed something that a test outside its files used.
- Run of 21:06: 5 pieces, 9.3 minutes, 0 fixes. Run of 21:18: 4 pieces, 3.7 minutes, 0 fixes; A worked 2.7 minutes and B 2.5.
- Run of 21:24: 2 pieces, 2.3 minutes, 0 fixes. Run of 21:36: 2 pieces, 4.0 minutes, 0 fixes.
- With the code of READ in the prompt the first edit came after about 40 s; in the one piece whose READ missed the place to edit, after about 200 s.
- Reserve of the desktop card from 544 to 1024 MiB: free memory during a read went from 0.64 to 1.12 GiB. The expert cache has 6055 slots instead of 6059, because the desktop also used less memory at that start (11.33 GiB free against 10.87).
- One agent on both cards built the idle check of the engine at 21:29 in 4.8 minutes, 63 steps: every 500 ms without work, below 768 MiB free, the expert cache shrinks until 1024 MiB are free again. cmake compiled 2 files. It has not acted in real use yet; its log line begins with "idle, the desktop grew".
- The guard starts tools/engine_return.sh after it stops an engine for card memory. Not seen in real use yet.

## Two agents, the night of 2026-12-30

The cutter: a request written normally is cut into pieces in the divided form. First run: 82 s of planning, 2 pieces, 7.6 minutes. Second: 47 s, 4 pieces, 2.4 minutes.

Three stops and their causes: a helper of the tests was not in the files of a piece; a plan of two pieces in a chain was sent back and came back as an answer; the code and its tests were cut into two pieces and each one was red without the other. The three are fixed.

One test file of 16,664 lines made every change of the window fall on one agent: 16.9 minutes with the other one idle. It is now nine files by area.

## Tests of Rustia with optimized dependencies, 2026-12-31

`app/Cargo.toml` gains `[profile.dev.package."*"]` with `opt-level = 2` and
`debug = false`: the dependencies compile optimized, the app crate stays as
it was. Measured in app with `cargo test --offline` (511 passed, 0 failed,
2 ignored in both runs), `cargo clean --profile dev` between the two.

| | before | after |
|---|---:|---:|
| compile after `touch src/main.rs` | 4.58 s | 3.11 s |
| tests (`finished in`) | 36.72 s | 7.96 s |
| `du -sh app/target/debug` | 19G | 2.7G |

Full build after the change (`cargo clean` then `cargo test --offline`): 4m 05s.

## Two agents, 2027-01-01

- Group joins (eab9317, 18f91ba, 0f53e5b). First real run with them, 01:57: 6 pieces, 14.0 minutes, 1 fix; A worked 10.4 minutes and B 11.3. Both agents at work 72% of the time, nobody writing 17%; the average of 9 earlier runs was 47% and 22%. In that run one group failed its checks: the program joined the good pieces alone and sent only the bad one to be fixed.
- Run of 12:57, a request divided by hand: 2 pieces, 5.3 minutes, 0 fixes; A 3.9 minutes, B 4.3.
- Run of 13:12, a request written normally: 2 pieces, 5.2 minutes, 0 fixes; A 3.0 minutes, B 1.1. Planning took 70 s: 45 s to the first plan, 14 s to correct a READ line, 11 s for the coverage check. The two parts of the request were of different size, so B had nothing else to do.
- The driver guard (crates/dsh-guard/src/driver.rs) stops the first command of a session that changes the NVIDIA driver or the kernel, and the approval card shows a warning. Its first version missed the real command, because its tests had only the short form: take the test from the command that really failed.

## Tests while working: --release or not, 2027-01-01

Second run of each test after `touch` of the changed file, built once first; the app and root runs went at the same time:

| Where | Without --release | With --release |
|---|---:|---:|
| app, `cargo test --offline <name>` | 6.9 s | 46.9 s |
| root, `cargo test --offline -p dsh-guard driver` | 0.3 s | 20.5 s |

AGENTS.md now uses the form without `--release` in both places.

## Two agents against one joined model, 2027-01-01

- Writing speed in real work: agent A on the desktop card 179 tok/s, agent B on the free card 206 tok/s, 386 tok/s when both write. One Swift over both cards: 291 tok/s, in the first 32 replies of the night before, with contexts up to about 68,000 tokens.
- With those speeds, two agents equal the joined model when both write about 51% of the writing time. This is a calculation, not a race between the two modes, and it leaves out reading, tools and planning.
- Run of 13:53, the model menu: 5 pieces, 18.9 minutes, 0 fixes; A worked 13.2 minutes and B 8.4. The first build of the fast test profile in the copy of A took 4 min 26 s of it; it happens once per copy.
- Run of 14:28: 2 pieces, 4.4 minutes, 1 fix.
- Changing the model from the menu, one engine on each card: Swift was ready on both in 62 s.
- Memory with two engines: each keeps 15.03 GiB of pinned RAM; the lowest free RAM of the 12:50 to 14:44 run was 5,016 MiB, and the guard stops an engine below 3,072.

## GPU clock offsets, 2027-01-01

Swift joined on both cards (--gpu-mode tensor), real agent work, log `~/logs/qwen4_both_8094_20270101_145453.log`. ms per step at the same draft length (3.2 drafts proposed per step), from a linear fit of ms against steps and drafts proposed:

| Setting | ms per step | Replies |
|---|---:|---:|
| stock, memory 13801 MHz | 10.85 | 99 |
| memory offset +2000, 14801 MHz | 10.62 | 72, from line 744 |
| memory offset +6000, 16801 MHz | 9.53 | 67, from line 818 |
| memory +6000 and core +200, about 2930 and 2985 MHz | 9.24 | 43, from line 887 |

Hottest readings of the chip: 54 C on card 0 and 74 C on card 1. The memory temperature is not measured. Each setting ran for only 2 to 4 minutes, so this says nothing yet about stability. NVML counts the memory offset double: +2000 raises the clock by 1000 MHz.

## Why one agent waits, 2027-01-01

All 48 two-agent runs of the session logs, 420.1 minutes from the first to the last pair event of each run.

- Time at each moment: both agents working 193.5 min, one working 148.1, none 78.5. Medians per run: 6.5 min of span, 2.4 / 1.3 / 1.3. The 12 runs since 2026-12-31 01:37, when the joins changed: 103.7 min, 48.2 / 42.5 / 13.0.
- The 305.1 minutes of waiting (the idle agent of each "one" moment, twice each "none" moment), each second to one cause: a join or a build runs 110.7, no piece is left 83.7, the other agent plans 74.4, the next piece NEEDS one not done 25.6, a fix runs 10.4, other 0.3.
- Word penalty of today: 18 words at -4, joined engine; medians of 14 sessions without it and 4 with it: hesitation words per 1,000 17.2 and 4.5, reasoning/arguments 2.45 and 1.96. Different tasks, so this is not a controlled comparison.

## Work ahead of a waiting agent, 2027-01-01 and 02

A free agent took the next piece or a part of the current one, in three real runs.

- Work ahead on the piece that the other agent was writing at the same time was right in substance (55 lines against 66, 126 against 131), and useless: both did the same.
- Work ahead on the next piece was cut after 46 seconds, when the other agent reached that piece, with nothing committed.

So the agent that begins a piece now keeps it, and lands it on top when the pieces below are joined. SpecLM (arXiv 2612.30721) reports the same: to revise instead of to roll back gave 2.34x against 1.34x with four agents.

Two faults found by reading the code, not by its tests:

- The wait ended at the first closed piece of the base instead of the last.
- The line of an agent could not be joined while it wrote early.

Six tests had passed: each had a base of one piece.

Tests that depend on the order of threads, joins and git cost two sessions, 48 and 14 minutes. Written out beforehand, the same test took 7.
