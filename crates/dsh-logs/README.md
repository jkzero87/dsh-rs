# dsh-logs

`dsh-logs usage [--days N] [--dir PATH] [--out FILE]` reproduces the
per-session token-usage numbers of `~/local-llm-lab/tools/token_stats.py`
from DSH session logs (`~/.local/share/deepseek-harness/sessions/*/*/session*.jsonl*`),
but reads them ~24× faster.

It writes the same CSV (same columns, same order, same row order: sessions in
window sorted by total tokens desc, then unusable files with `skipped=1`),
decompresses each `*.jsonl.zstd` **in-process** with the `zstd` crate, and
processes files **in parallel** with rayon. Bad JSON lines are counted and
skipped (`skipped lines: N` on stderr), never fatal.

Correctness: compared row-by-row against `token_stats.py --days 60` —
792 rows each, 0 differences (2026-12-16).

## Timing (`--days 60`, 859 logs, 12 cores)

3 runs each, `/usr/bin/time -v`:

| run | dsh-logs (s) | token_stats.py (s) | dsh-logs RSS (MiB) | token_stats.py RSS (MiB) |
|-----|--------------|--------------------|--------------------|--------------------------|
| 1   | 0.40         | 9.46               | 48.5               | 65.7                     |
| 2   | 0.39         | 9.41               | 47.4               | 65.8                     |
| 3   | 0.38         | 9.42               | 48.8               | 68.2                     |
| min | **0.38**     | **9.41**           | 47.4               | 65.7                     |
| med | **0.39**     | **9.42**           | 48.5               | 65.8                     |

## Why it is faster

`token_stats.py` spawns one `timeout 10 zstd -dc` subprocess per log file
(859 here), so almost all of its ~9.4 s is process startup, pipe buffering
and Python↔subprocess handoff, done strictly one file at a time. `dsh-logs`
opens each `.jsonl.zstd` and decodes it in-process through the `zstd` crate
(no fork/exec per file), streams it line by line through a buffered reader
(low memory), and spreads the files across all cores with rayon. The result
is a ~24× speedup (0.39 s vs 9.42 s median) with byte-identical CSV output.