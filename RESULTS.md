# Results
| Piece | Oracle | TypeScript/Python | Rust | Decision |
|---|---|---|---|---|
| 1 dsh-logs | 792/792 rows identical | 9.42 s, 66 MiB (token_stats.py) | 0.39 s, 48 MiB | Rust (24x faster) |
| 2a dsh-protocol lossless (round-trip) | 159438/159438 lines byte-identical | n/a (dsh has no lossless round-trip to compare) | 7.60 s, 22 MiB (1 thr); 1.41 s, 117 MiB (12 thr) | Rust (no equivalent in dsh to compare) |
| 2b dsh-protocol read path | fast-check vs lossless: 158571 compared, 0 mismatches | 2.78 s, 222 MiB (node parse-only, 1 thr) | 1.03 s, 4.5 MiB (fast, 1 thr); 0.17 s, 15 MiB (12 thr, note) | Rust (single-thread beat Node on time and RAM: 1.03 s vs 2.78 s, 4.5 vs 222 MiB) |
| 3a dsh-guard (judge) | 65493/65493 cases identical (45276 real + 20000 adversarial + 217 edge; oracle = the real decideRequest in node); 35 ported unit tests pass | 1.16 s min of 3 (25.6 us/decision; 21.0 us net of a 0.21 s IO-only noop), 95.2 MiB (node) | 6.86 s min of 3 for 452760 decisions (15.1 us/decision), 79.8 MiB with the 37 MiB corpus resident, 8.4 MiB on a small corpus | Rust (1.4x faster per decision net of node IO; 6.4x on simple commands; lower peak RSS) |
| 3b dsh-guard (WASM in the plugin) | 0 mismatches carried from 3a (69493 cases) | cold first verdict 3.12 ms median; 50.9 us/decision e2e on 200 real requests; 19.0 us/decision on the 45276-case corpus; 73.4 MiB after load | cold first verdict 25.8 ms median (compile 2.05 ms, instantiate 0.32 ms); 70.8 us/decision e2e; 37.3 us/decision corpus; 91.3 MiB after load | KEEP JS (WASM worse on every performance metric: +39% per decision, +22.7 ms cold, +18 MiB; wasm stays opt-in) |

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
