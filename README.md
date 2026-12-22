# dsh-rs

Rewriting the core of [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness) (dsh), the coding agent I use every day, in Rust — one piece at a time, each one measured against the original on real data.

**The rule:** a Rust piece replaces the TypeScript one only if, on real tests, (1) it makes the same decisions as the original (differential oracle, 0 mismatches) and (2) it is equal or better in wall time, peak memory or CPU. If it is really worse, the original stays and the result is still recorded. Losses are in the table on purpose.

## Results

| Piece | What | Correctness | Original | Rust | Verdict |
|---|---|---|---|---|---|
| 1 | `dsh-logs`: session log reader | CSV identical, 792/792 rows | 9.42 s (Python) | 0.39 s | **Rust**, 24x |
| 2 | `dsh-protocol`: typed session events | 159,438/159,438 lines round-trip byte-identical | 2.78 s, 222 MiB (Node parse) | 1.03 s, 4.5 MiB (borrowed fast path, 1 thread) | **Rust** |
| 3 | `dsh-guard`: auto-approve judge, literal port behind a JSON WASM call | 0 mismatches | 50.9 us/decision e2e | 70.8 us | **Keep JS** |
| 3c | `dsh-guard`: same judge redesigned for Rust (`judge_fast`) | 0 mismatches over 79,493 cases | 22,755 ns/decision | 7,958 ns, 19.8 allocs (literal port: 149) | 2.9x in-process |
| 3d/3e | `judge_fast` inside the Node plugin (thin raw-string ABI) | 0 mismatches | cold 4.2 ms, steady 21-37 us | cold 12.6 ms, steady 22 us | **Keep JS** (cold start worse) |
| 4 | tool core (read/edit/grep): measured before porting | - | read 11 ms logged | the work itself is 0.1 ms | **Keep JS**: nothing to win |
| 4b | `dsh-runner`: the Linux subprocess runner | 19/19 differential cases vs the JS runner | 127.5 ms per spawn | 2.1 ms per spawn | **Rust**, shipped |

4b in the installed desktop app, same session type, only the runner changed: **bash p50 251 -> 77 ms, grep p50 243 -> 52 ms.** It ships by default in the Linux port: [dsh-desktop-linux v0.3.0-rc.3-linux-port.2](https://github.com/jkzero87/dsh-desktop-linux/releases/tag/v0.3.0-rc.3-linux-port.2). Upstream report: [deepseek-harness discussion #15978](https://github.com/deepseek-ai/deepseek-harness/discussions/15978).

Full method, raw numbers and caveats (machine load, interleaved runs, what each oracle covers): [RESULTS.md](RESULTS.md). Plan and piece status: [PLAN.md](PLAN.md).

## What the numbers taught

1. **Design beats language.** The same Rust was 2.5x slower than Node with a literal, keep-everything parser and 2.7x faster with a borrowed, read-only one. The literal judge port gained 1.5x; the redesigned one 2.9x.
2. **Rust wins big when it runs on its own.** Replacing a whole process (the runner: Electron + module load just to call `execve`) gave 60x per spawn. Calling a small Rust function from JavaScript lost to the boundary: encoding, WASM compile and warm-up ate a 2.9x faster core.
3. **Measure where the time goes before porting.** The tool core looked like the target; the replay showed the work was 0.1 ms of an 11 ms call. The real cost was the spawn chain.
4. **Check that the oracle compares what you think.** For a while the differential test only gated the literal judge, so the redesigned one shipped "0 mismatches" that were not real (3,037 divergences, some permissive). The gate now runs all judges on every case. Porting also found a real bug in the original: `/home/x/../../etc` passed an inside-home check (fixed in both).

## Crates

- [crates/dsh-logs](crates/dsh-logs): fast reader and tool-timing reports over dsh session logs.
- [crates/dsh-protocol](crates/dsh-protocol): typed session events, lossless and borrowed fast paths.
- [crates/dsh-guard](crates/dsh-guard): the auto-approve judge (literal port + `judge_fast`), differential test against the JS plugin.
- [crates/dsh-runner](crates/dsh-runner): the Linux subprocess runner, contract in [docs/runner-contract.md](docs/runner-contract.md).

## Build and test

```sh
cargo build --release
cargo test
# static runner binary
cargo build --release --target x86_64-unknown-linux-musl -p dsh-runner
```

The differential tests need the original dsh and plugin sources plus real session logs; see RESULTS.md for each piece's exact commands.

Desktop icon: `tools/install_desktop.sh` installs the `dsh-rs` desktop entry and icon under `~/.local/share` (run it twice safely; `--uninstall` removes only those two files).

## License

MIT. DeepSeek Harness is MIT (Copyright 2026 DeepSeek); code rewritten after it keeps its notices — see [NOTICE](NOTICE). Independent project, not affiliated with DeepSeek.
