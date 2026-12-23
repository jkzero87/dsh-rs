# dsh-rs

A coding agent for local models, written in Rust: an agent engine, a desktop window called Rustia, and an inference server in progress. It started as a rewrite of [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness) (dsh), piece by piece, measured against the original.

## What it does today

- Agent loop with `read`, `edit`, `write`, `grep`, `glob` and `bash` tools.
- Background commands: a bash call marked `run_in_background`, with `job_output`, `job_list` and `job_kill`.
- Web search and fetch: the `dsh-web` command; the agent uses it when the binary sits beside the engine.
- Task list: the model keeps a `todo_write` list; the window shows progress and steps.
- Approvals: a safety judge decides every escalation; a covered ask can be granted with "Allow for this task" for the rest of the turn.
- Permission per session: Ask or Auto.
- Pasted images the model can see: Ctrl+V a screenshot into the message.
- Session search, rename, archive and export.
- Sandboxed commands: every bash call runs inside a systemd-run scope under bwrap.
- Compaction that keeps the user's messages word for word and the workspace rules (AGENTS.md) out of the summary range.
- Session resume: a killed session reopens from its log.
- The Rustia window: a GPUI window with parallel sessions, a message queue while a turn runs, file changes per turn in colour, desktop notifications, a time-left estimate, and a title bar with steps, time, git state and graphics card.

## How it fits together

```
window (app/) -> dsh-rs serve (JSON-RPC) -> model server -> engine
```

- window (app/): the GPUI desktop client; it spawns the engine and speaks JSON-RPC over stdio.
- dsh-rs serve: the agent engine: session loop, tools, approvals, compaction and session logs.
- model server: any OpenAI-compatible endpoint, given with `--base-url`; on this machine it is Basalt's server.
- engine: the inference itself: today Basalt's engine process; `engine-server` (E4) is the Rust server in front of it, and E5 will replace it.

## Results

The rule: a Rust piece replaces the TypeScript one only if it makes the same decisions on real tests and is equal or better in wall time, peak memory or CPU. If it is really worse, the original stays and the result is recorded here. Losses are in the table on purpose.

| Piece | What | Correctness | Original | Rust | Verdict |
|---|---|---|---|---|---|
| 1 | `dsh-logs`: session log reader | CSV identical, 792/792 rows | 9.42 s (Python) | 0.39 s | **Rust**, 24x |
| 2 | `dsh-protocol`: typed session events | 159,438/159,438 lines round-trip byte-identical | 2.78 s, 222 MiB (Node parse) | 1.03 s, 4.5 MiB (borrowed fast path, 1 thread) | **Rust** |
| 3 | `dsh-guard`: auto-approve judge, literal port behind a JSON WASM call | 0 mismatches | 50.9 us/decision e2e | 70.8 us | **Keep JS** |
| 3c | `dsh-guard`: same judge redesigned for Rust (`judge_fast`) | 0 mismatches over 79,493 cases | 22,755 ns/decision | 7,958 ns, 19.8 allocs (literal port: 149) | 2.9x in-process |
| 3d/3e | `judge_fast` inside the Node plugin (thin raw-string ABI) | 0 mismatches | cold 4.2 ms, steady 21-37 us | cold 12.6 ms, steady 22 us | **Keep JS** (cold start worse) |
| 4 | tool core (read/edit/grep): measured before porting | - | read 11 ms logged | the work itself is 0.1 ms | **Keep JS**: nothing to win |
| 4b | `dsh-runner`: the Linux subprocess runner | 19/19 differential cases vs the JS runner | 127.5 ms per spawn | 2.1 ms per spawn | **Rust**, shipped |
| 8.10 | the agent loop, end to end on one real task (3 runs each side) | 3/3 successful runs each side | 705.5 ms non-model per step (median) | 315.6 ms per step (median) | **Rust**, passes the rule |
| 9 | compaction on a long real task, same task twice | same 14-row table in both runs; 13/14 rows exactly `wc -l` | - | 231.0 s wall, 1 summary (est. 123628 -> 29631 tokens) | shipped, on by default |
| W1 | web fetch (page text) | 120/120 oracle cases byte-identical | 445.7 ms median per 120-case pass (node) | 332.2 ms median (1.34x) | **Rust** |
| E1 | prompt segments | 131/131 cases identical | 0.9949 ms per real request body (Python) | 0.1055 ms borrowed (9.43x) | **Rust** |
| E2 | tokenizer | 2,628,560 real-prompt tokens and 1,895,054 fuzz tokens identical | 41.5 ms cold, 25.3 ms warm, 248,876 kB peak | 5.4 ms cold, 2.7 ms warm, 67,188 kB (7.7x / 9.2x) | **Rust** |
| E3 | reply parser | 223 real replies, 187,550 tokens identical | 3.008 us/token (Python) | 1.381 us/token | **Rust** |
| E4 | HTTP server over the real engine | prompt and cached tokens equal for all 20 requests, all 7 passes; PROMPT/BGEN bytes identical 20/20 | first token 3.52 s, decode 148.5 tok/s (median) | 3.53 s, 147.2 tok/s | tie: no measurable difference (Basalt is not identical to itself) |

4b in the installed desktop app, same session type, only the runner changed: **bash p50 251 -> 77 ms, grep p50 243 -> 52 ms.** It ships by default in the Linux port: [dsh-desktop-linux v0.3.0-rc.3-linux-port.2](https://github.com/jkzero87/dsh-desktop-linux/releases/tag/v0.3.0-rc.3-linux-port.2). Upstream report: [deepseek-harness discussion #15978](https://github.com/deepseek-ai/deepseek-harness/discussions/15978).

Full method, raw numbers and caveats: [RESULTS.md](RESULTS.md). Plan and piece status: [PLAN.md](PLAN.md).

## What the numbers taught

- **Design beats language.** Literal ports gained little or lost; redesigned ones won (pieces 2 and 3c). Others report the same: Bun's language-only rewrite gained about 2-5%, while the large gains of the GitHub Copilot runtime (about 18x in-process) and Prime Agent came with architecture changes.
- **Rust wins as its own process and loses behind a per-call boundary.** 4b won 60x per spawn; 3d lost to WASM compile and warm-up. Copilot's port also lists performance regressions at the Rust/TypeScript boundary.
- **Measure where the time goes before porting.** Piece 4 measured dsh's own tools: the work inside the handler is 0.1 ms of an 11 ms call. The remaining cost is plumbing, so a native handler would move the number little; the port went into the Rust engine instead, where there is no boundary.
- **Check that the oracle compares what you think.** Piece 3c's first diff test passed because `deepEqual` treats `undefined` properties as absent, so it could never see dropped targets; the literal port was silently lossy. The judge_fast speed entries it produced were withdrawn (RESULTS.md, "Invalidated numbers").

## The engine

Done E1 to E4, next E5:

- E1 done - `engine-prompt`: chat request to Qwen4 prompt segments; 131/131 oracle cases identical.
- E2 done - `engine-tokenizer`: the Qwen4 tokenizer; ids identical to Basalt's on 2,628,560 real-prompt tokens.
- E3 done - `engine-reply`: the reply parser with streaming tool arguments; 223 real replies identical.
- E4 done - `engine-server`: an OpenAI-compatible HTTP server in front of Basalt's engine process, with cancel; as fast as Basalt's own server.
- E5 next - the engine core: GPU recordings and CPU checks ready, see [docs/e5-recordings.md](docs/e5-recordings.md).

## Crates

- [dsh-agent](crates/dsh-agent): the agent: loop, tools, approvals, compaction, session logs, and the `dsh-rs exec` / `dsh-rs serve` binary.
- [dsh-driver](crates/dsh-driver): the A/B driver (`dsh-drive`): runs the same task through dsh's SDK protocol.
- [dsh-exec](crates/dsh-exec): sandboxed command execution: systemd-run scope + bwrap, no runner process.
- [dsh-guard](crates/dsh-guard): the auto-approve judge: literal port and `judge_fast`, diffed against the JS plugin.
- [dsh-llm](crates/dsh-llm): the model client: Basalt stream parser and live client, with retries.
- [dsh-logs](crates/dsh-logs): fast reader and token-usage reports over dsh session logs.
- [dsh-protocol](crates/dsh-protocol): typed session events, lossless and borrowed fast paths.
- [dsh-runner](crates/dsh-runner): the Linux subprocess runner; contract in [docs/runner-contract.md](docs/runner-contract.md).
- [dsh-web](crates/dsh-web): `dsh-web fetch` and `dsh-web search`, the web commands the agent uses.
- [engine-prompt](crates/engine-prompt): E1, chat request to Qwen4 prompt segments.
- [engine-tokenizer](crates/engine-tokenizer): E2, the Qwen4 tokenizer.
- [engine-reply](crates/engine-reply): E3, Qwen4 reply events: thinking, text and tool calls.
- [engine-wire](crates/engine-wire): E4a, the Basalt engine request bytes (GENT line + body).
- [engine-server](crates/engine-server): E4, the HTTP server in front of Basalt's engine process.
- [app](app): dsh-app, the GPUI desktop window; its own workspace, pins Rust 1.100.0.

## Build and run

It needs Linux (the sandbox uses systemd-run and bwrap) and an OpenAI-compatible server for the model.

```sh
# Engine: build, then run against your server
cargo build --release                          # target/release/dsh-rs
target/release/dsh-rs exec --base-url http://127.0.0.1:8094/v1 "TASK"
target/release/dsh-rs serve --base-url http://127.0.0.1:8094/v1

# Window: its own workspace (pins Rust 1.100.0)
( cd app && cargo build --release )      # app/target/release/dsh-app
app/target/release/dsh-app                     # finds the engine walking up from the binary

# Tests
cargo test --release                           # root workspace
cd app && cargo test --release                 # window
```

Desktop icon: `tools/install_desktop.sh` installs the `dsh-rs` desktop entry and icon under `~/.local/share` (run it twice safely; `--uninstall` removes only those two files).

## Known limits

- The turn-grant scan reads the command text, not what a script it runs does: a covered call is covered only for what its text shows.
- One machine and one model tested: the A/B and the live runs above are this machine, model qwen4-35b-a3b-nvfp4.
- The engine still uses Basalt's CUDA process: `engine-server` drives it today; E5 will replace it.

## License

MIT. DeepSeek Harness is MIT (Copyright 2026 DeepSeek); code rewritten after it keeps its notices — see [NOTICE](NOTICE). Independent project, not affiliated with DeepSeek.
