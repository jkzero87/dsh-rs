# scope_bench notes (piece 4 step C, step 3)

Canonical data: scratch/piece4/scope_bench.csv (interleaved rounds, validated
samples, 0 retries). Supplementary probes below.

## Interleaved benchmark (30 rounds; each round: direct, scope, scope-exec)

| payload  | variant    | median | p90    | min  | max  |
|----------|------------|--------|--------|------|------|
| version  | direct     | 1.59   | 1.69   | 1.33 | 1.85 |
| version  | scope      | 6.60   | 6.82   | 6.02 | 7.22 |
| version  | scope-exec | 7.02   | 7.52   | 6.61 | 7.65 |
| realgrep | direct     | 9.28   | 9.65   | 8.56 | 10.83|
| realgrep | scope      | 19.55  | 27.24  | 9.13 | 28.71|
| realgrep | scope-exec | 10.81  | 12.20  | 9.76 | 22.14|

version: containment adds +5.0 ms median (p90 +5.1), tight distribution.
realgrep: +10.3 ms median, bimodal — ~9 samples at 9-10.5 ms, ~21 at 14-29 ms.

## Order/state effects (why interleaving matters)

- Sequential per-cell blocks (first benchmark version): realgrep scope median
  10.20 (p90 16.51, max 29.42) — 30 back-to-back scope runs after 30 direct
  runs. Interleaving raises the median to ~19 ms: back-to-back scope launches
  are fast; a scope launch right after non-scope activity is slower.
- Isolation probe (20 pure scope runs, no direct in between, warm system):
  scope median 8.77 (hist 8:16 10:1 14:2 20:1), scope-exec median 9.42
  (hist 8:19 10:1) — same band as the benchmark's direct median (9.28 ms),
  i.e. overhead ~0 when the manager is warm; the overhead is state-dependent.
- First scope launch after idle pays extra (diag4: 15-20 ms first, then
  5-7 ms steady); same pattern seen in the journal-verified benchmark runs.

## Fixed-cost probes (node, 20 runs median, stdio drained)

| payload    | direct | scope  | delta |
|------------|--------|--------|-------|
| /bin/true  | 0.39   | 5.68   | +5.3  |
| rg --version | 0.64 | 5.81   | +5.2  |

Shell-level (EPOCHREALTIME, alternating, 12 pairs, realgrep payload):
direct median 3.93 ms, scope median 19.01 ms (10-30 ms range).
/usr/bin/time cross-check: direct <10 ms, scope ~20 ms (5/5 pairs).

## Intermittent failure observed (kept in benchmark as retry logic)

`systemd-run --user --scope` inside the benchmark script intermittently exits 1
with empty stderr (SYSTEMD_LOG_TARGET=null suppresses the message) while
journalctl --user shows the scope DID start ("Started dsh-bench-*.scope").
Repro: 2 consecutive benchmark runs, both at scope warmup 1 after 33 direct
spawns; manual retry of the same unit name seconds later exits 0. Standalone
bursts of 40 back-to-back scope spawns never reproduced it. Not investigated
further: dsh's own code path is immune because it does not wait on systemd-run
exiting — it polls scope ActiveState (watchLinuxScopeStart, 50 ms interval).

## Methodology notes

- Measurement: performance.now() at spawn -> child 'exit' event; stdio pipes
  drained; samples validated (exit 0 + stdout marker: 'ripgrep' / '"type"').
- direct rg here (median 9.28 ms) is higher than step B's spawnSync replay
  (5.24 ms for the same call): async pipe drain + exit-event latency vs
  synchronous capture. Overhead comparisons within this benchmark are
  methodology-consistent; absolute direct values come from step B.
- systemd-run --scope waits for the payload (verified: sleep 0.5 payload ->
  0.516 s wall), so wall = launch + payload + teardown-notify.
- `systemd-run` flags mirror dsh exactly: --user --scope --quiet --collect
  --expand-environment=no --unit=dsh-bench-<pid>-<hex> (linux-scope.ts:546-564),
  detached:true (linux-scope.ts:702), SYSTEMD_LOG_TARGET=null
  (quietSystemdEnvironment, linux-scope.ts:75-77).