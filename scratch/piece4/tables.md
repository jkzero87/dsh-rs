## grep/glob: logged vs direct rg replay (median per call, 3 runs)

| tool | n | logged p50 | logged p90 | direct p50 | direct p90 | p50 overhead (logged-direct) |
|------|---|-----------|-----------|-----------|-----------|------------------------------|
| grep | 232 | 166 | 215 | 4.52 | 10.04 | 161.48 |
| glob | 30 | 216 | 823 | 45 | 676.18 | 171 |

## 5 slowest glob calls (by logged ms)

| call_id | logged ms | direct ms | pattern | path | files found | node_modules walked | target walked |
|---------|----------|----------|---------|------|------------|--------------------|---------------|
| call_81d39d4fbd714a2997b2faca | 2590 | 679 | `**/linux-profile-smoke.mjs` | (session cwd) | 1 | no | no |
| call_7b93ed4a29d64074b446458c | 2590 | 7 | `scratch/*` | (session cwd) | 159 | no | no |
| call_f802a1cc6aee4df9b0f56669 | 887 | 706 | `apps/desktop/**/cordis*.yml` | /home/jkzero/deepseek-harness | 44 | yes | no |
| call_10c845f1f473495bb8603ba8 | 823 | 676 | `**/*.AppImage` | (session cwd) | 5 | no | no |
| call_daaf39fca12c477f8d833e9f | 770 | 681 | `linux-port/**/*smoke*` | (session cwd) | 0 | no | no |

## read: logged vs node core vs rust floor (median per call, 3 runs)

| metric | n | logged p50 | logged p90 | node core p50 | node core p90 | rust floor p50 | rust floor p90 |
|--------|---|-----------|-----------|--------------|--------------|---------------|---------------|
| all read replays | 2109 | 11 | 24 | 0.11 | 0.26 | 0.02 | 0.03 |
| < 100 KB | 2021 | 11 | 24 | 0.11 | 0.25 | 0.02 | 0.03 |
| 100 KB - 1 MB | 88 | 9 | 16 | 0.47 | 0.53 | 0.06 | 0.08 |

## p50 overhead = logged p50 - replay p50

| tool | logged p50 | replay p50 | overhead |
|------|-----------|-----------|----------|
| grep | 166 | 4.52 | 161.48 |
| glob | 216 | 45 | 171 |
| read (node core) | 11 | 0.11 | 10.89 |
| read (rust floor) | 11 | 0.02 | 10.98 |
