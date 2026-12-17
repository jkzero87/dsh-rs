# Results
| Piece | Oracle | TypeScript/Python | Rust | Decision |
|---|---|---|---|---|
| 1 dsh-logs | 792/792 rows identical | 9.42 s, 66 MiB (token_stats.py) | 0.39 s, 48 MiB | Rust (24x faster) |
| 2a dsh-protocol lossless (round-trip) | 159438/159438 lines byte-identical | n/a (dsh has no lossless round-trip to compare) | 7.60 s, 22 MiB (1 thr); 1.41 s, 117 MiB (12 thr) | Rust (no equivalent in dsh to compare) |
| 2b dsh-protocol read path | fast-check vs lossless: 158571 compared, 0 mismatches | 2.78 s, 222 MiB (node parse-only, 1 thr) | 1.03 s, 4.5 MiB (fast, 1 thr); 0.17 s, 15 MiB (12 thr, note) | Rust (single-thread beat Node on time and RAM: 1.03 s vs 2.78 s, 4.5 vs 222 MiB) |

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