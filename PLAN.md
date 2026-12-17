# dsh-rs — rewriting the DeepSeek Harness core in Rust, piece by piece
Goal: learn Rust by rewriting the core of DeepSeek Harness (dsh, MIT), the agent I use every day, one piece at a time while dsh keeps working.
## The rule
A Rust piece replaces the TypeScript one only if, on real tests:
1. Correctness: it matches dsh's behavior on the oracle (100%, or every difference is documented as a bug in the original).
2. Performance: wall time, peak RAM and CPU, measured on real workloads, are equal or better.
If it is really worse (measured, not estimated), the TypeScript piece stays and the result is recorded in RESULTS.md.
## How (strangler pattern)
- dsh is never switched off. Each piece enters behind the same interface, with automatic fallback to the TypeScript implementation.
- Integration is chosen per piece: standalone binary, napi-rs addon inside dsh's Node, or WASM inside a plugin. In-process vs cross-process is measured, because that is often where the real gain is.
- The oracle is the current dsh: real session logs, its test suites, its written contracts.
## Pieces
| # | Piece | dsh source | Integration | Oracle | Status |
|---|---|---|---|---|---|
| 0 | Repo + plan | - | - | - | done |
| 1 | dsh-logs: session log reader | local-llm-lab tools/token_stats.py | CLI | byte-identical CSV | done |
| 2 | dsh-protocol: typed session events | packages/session | crate | parse + re-serialize every real log with no change | done |
| 3 | dsh-guard: auto-approve judge | local-llm-lab plugins/dsh-auto-approve | WASM in the plugin | 33 JS tests + log replay + differential fuzzing vs JS | 3a done (Rust judge crate, 33 tests ported, 65493 differential cases 0 mismatches, measured faster); 3b done (WASM in the plugin, benchmarked: slower per decision, colder start, more RAM — KEEP JS as default, wasm stays opt-in) |
| 4 | Tool core: edit, read, apply_patch, grep, glob | packages/fs, packages/util/file-operations | napi-rs addon | replay of every real tool call from session logs on fixtures | measurement done (A: dsh-logs tool-times; B: replay floors vs logged; C: linux-scope overhead; D: 60d call/result gaps; E: spawn-chain breakdown — see RESULTS.md). fs core: KEEP JS (read: 0.11 ms replay of 11 ms logged; algorithms are not the bottleneck). Spawn overhead ~114 ms/subprocess = Electron runner process (38 ms startup + ~72 ms module load) + ~6 ms scope; systemctl polling is off the result path → piece 4b: runner in Rust (row below); tool-core port pending |
| 4b | runner: dsh-runner native launcher | packages/subprocess/subprocess-local (runner.js) | standalone binary, replaces the JS runner process | 19-case differential matrix vs the JS runner (diff.mjs) | done: native runner in use (DSH_NATIVE_RUNNER), A/B bash p50 251→77 ms, grep 243→52 ms; PR https://github.com/jkzero87/dsh-desktop-linux/pull/31 |
| 5 | landlock-run (C to Rust) | native/system/packages/entry/src/main.c | static binary | launcher.test.js + docs/cli-contract.md | todo |
| 6 | LLM client: streaming parser | packages/llm | crate | recorded Basalt streams produce the same events | todo |
| 7 | Agent loop + compaction + session writer: headless dsh-rs exec | packages/core, packages/session, packages/compaction | CLI | the same real tasks run on both: outcome, time, tokens | todo |
| 8 | Desktop shell: Tauri over the protocol | apps/desktop | app | measured Electron baseline (RAM, CPU) | todo |
## Measurement protocol
Same input snapshot for both sides; 3 runs; report min and median; /usr/bin/time -v for wall time and peak RSS. One row per piece in RESULTS.md.
## Licenses
dsh is MIT (Copyright 2026 DeepSeek). packages/fs/fs-patch contains Apache-2.0 code from OpenAI codex-rs. landlock-run is BSD-3-Clause. Their notices are kept in NOTICE. Independent project, not affiliated with DeepSeek.
## References
OpenAI codex-rs (Codex CLI rewritten from TypeScript to Rust), goose (Rust agent moving its desktop app from Electron to Tauri).
