# Results
| Piece | Oracle | TypeScript/Python | Rust | Decision |
|---|---|---|---|---|
| 1 dsh-logs | 792/792 rows identical | 9.42 s, 66 MiB (token_stats.py) | 0.39 s, 48 MiB | Rust (24x faster) |
| 2a dsh-protocol lossless (round-trip) | 159438/159438 lines byte-identical | n/a (dsh has no lossless round-trip to compare) | 7.60 s, 22 MiB (1 thr); 1.41 s, 117 MiB (12 thr) | Rust (no equivalent in dsh to compare) |
| 2b dsh-protocol read path | fast-check vs lossless: 158571 compared, 0 mismatches | 2.78 s, 222 MiB (node parse-only, 1 thr) | 1.03 s, 4.5 MiB (fast, 1 thr); 0.17 s, 15 MiB (12 thr, note) | Rust (single-thread beat Node on time and RAM: 1.03 s vs 2.78 s, 4.5 vs 222 MiB) |
| 3a dsh-guard (judge) | 65493/65493 cases identical (45276 real + 20000 adversarial + 217 edge; oracle = the real decideRequest in node); 35 ported unit tests pass | 1.16 s min of 3 (25.6 us/decision; 21.0 us net of a 0.21 s IO-only noop), 95.2 MiB (node) | 6.86 s min of 3 for 452760 decisions (15.1 us/decision), 79.8 MiB with the 37 MiB corpus resident, 8.4 MiB on a small corpus | Rust (1.4x faster per decision net of node IO; 6.4x on simple commands; lower peak RSS) |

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
