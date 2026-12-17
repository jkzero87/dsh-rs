# Results
| Piece | Oracle | TypeScript/Python | Rust | Decision |
|---|---|---|---|---|
| 1 dsh-logs | 792/792 rows identical | 9.42 s, 66 MiB (token_stats.py) | 0.39 s, 48 MiB | Rust (24x faster) |
| 2 dsh-protocol | 159438/159438 lines byte-identical | 2.81 s, 210 MiB (node, parse-only) | 1.25 s, 118 MiB (12 thr); 7.45 s, 22 MiB (1 thr) | Rust (byte-identical round-trip; 2.2x faster, ~half RAM on 12 thr) |
