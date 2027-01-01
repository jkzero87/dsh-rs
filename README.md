# Rustia (dsh-rs)

[![tests](https://github.com/jkzero87/dsh-rs/actions/workflows/tests.yml/badge.svg)](https://github.com/jkzero87/dsh-rs/actions/workflows/tests.yml)

Rustia is a local coding agent written in Rust: its own desktop window, its own agent engine and its own model server, running a 35B model on two RTX 5060 Ti, one engine per card; a single agent needs only one card. It began as a rewrite of parts of [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness) (dsh), piece by piece, measured against the original.

![Rustia doing a real task in 21 seconds: it reads the files, edits one, commits and pushes, while the SPEED gauge follows the model](docs/img/rustia-working.webp)

*A real task at real speed: 21 seconds, on one RTX 5060 Ti.*

## In short

| What was measured | Before | Rustia |
|---|---|---|
| Time per step outside the model, same real task, 3 runs each side (median) | 705.5 ms | **315.6 ms** |
| A bash call in the desktop app, only the command runner changed (median) | 251 ms | **77 ms** |
| Tokenizer, cold start, identical ids on 2,628,560 real tokens | 41.5 ms | **5.4 ms** |

- **Used every day:** Rustia is the agent that writes most of its own code, on two RTX 5060 Ti, one engine per card.
- **Three models on one card:** the comparison of Qwen4, Muse Glimmer and Inkling on the same card is in [RESULTS.md](RESULTS.md).
- **Tested:** 1602 automated tests pass on this machine (root 1152 + window 450). The root tests also run on GitHub on every push.
- **Honest:** a Rust piece stays only if it gives the same results and is equal or better when measured. What lost is in the [full table](#results) too.

## What it does today

- Two agents: turn on the "2 agents" switch in the composer and two agents work the same goal at the same time, each in its own copy of the repo, planning, writing and reviewing; each agent step is one line in the chat. It is new and still being polished. The switch mounts the engines itself: "2 agents" starts one Qwen4 per card, "1 agent" one Qwen4 over both cards.
- Agent loop with `read`, `read_image`, `edit`, `write`, `grep`, `glob` and `bash` tools.
- Background commands: a bash call marked `run_in_background`, with `job_output`, `job_list` and `job_kill`.
- Web search and fetch: the `dsh-web` command; the agent uses it when the binary sits beside the engine.
- Task list: the model keeps a `todo_write` list; the window shows progress and steps.
- Approvals: a safety judge decides every escalation; a covered ask can be granted with "Allow for this task" for the rest of the turn.
- Permission per session: Ask or Auto.
- Files and images attached: Ctrl+V pastes an image; files drop on the chat area or come from an "Attach files" button; they draw as cards beside the text, and the model sees the images.
- File panel: a click on a file in the chat opens it, read only, at the right of the chat; it marks the changes and follows the file.

![Rustia file panel: a file open beside the chat](docs/img/rustia-files.png)

- Notebook: after a compaction the model gets a map of the files it has touched, with their line ranges, and its own findings kept word for word.
- Forget by use: a prune keeps what is in use and lets go of the old long thoughts first, oldest first.
- Review and Fix: the Review button on the file-changes card opens a new session with the diff ready to send; a Fix button under a review report opens a session with the faults ready. An optional setting (off by default) makes a session that ends a task well review its own code changes by itself.
- Go back: an earlier message forks a copy of the session that keeps the message's text, folder and effort.
- Settings: the new-session defaults, the agent and notification choices, the look and the storage, saved the moment a choice is clicked.
- Session search, rename, archive and export.
- Sandboxed commands: every bash call runs inside a systemd-run scope under bwrap.
- Compaction that keeps the user's messages word for word and the workspace rules (AGENTS.md) out of the summary range; `/compact` compacts a session on demand.
- Session resume: a killed session reopens from its log.
- The Rustia window: a GPUI window with parallel sessions, a message queue while a turn runs, file changes per turn in colour, desktop notifications, a time-left estimate, and a title bar with steps, time, git state and graphics card. It opens at the place, on the monitor and with the size it was left at, through X11 (XWayland); `RUSTIA_WAYLAND=1` keeps Wayland.
- Speed gauge: the wide dock draws an analog speed gauge — a spring needle follows the live rate, the tokens per second the stream produces now, estimated from the characters of the last second; the needle trembles only while the model writes and rests at 0 the rest of the time, with the rate number under the needle and a six-digit odometer of tokens written.
- Lamp in the SPEED cell: a small light that says whether the work is alive, driven by the engine's real `session/pulse` answers, never an animation — fuchsia when alive, amber while an approval waits, red with a "!" when dead, dark when idle.
- Send now: it stands beside Stop while a turn runs — it adds the typed text to the running task at its next step, without cutting it.
- Context bar: a CONTEXT bar shows what fills the context window, the engine's own count, with the amber mark where compaction would trigger; clicking it opens the detail of the six kinds of content.
- Cost of one frame (2026-12-26, [RESULTS.md](RESULTS.md)): with 263 sessions in the sidebar, one redraw went from 6.04 ms to 1.10 ms.

## How it fits together

```
window (app/) -> dsh-rs serve (JSON-RPC) -> model server -> engine
```

- window (app/): the GPUI desktop client; it spawns the engine and speaks JSON-RPC over stdio.
- dsh-rs serve: the agent engine: session loop, tools, approvals, compaction, notebook, forget by use and session logs.
- model server: this repo's own Rust server. `engine-server` serves the OpenAI-compatible endpoints (`/v1/chat/completions`, `/v1/models`) and drives the engine; `engine-core` and `native/e5` are the Rust side of the engine — [Basalt](https://github.com/jesdga95/basalt) loads the model and calls this Rust code (the E5 bridge). Credit where credit is due: the GPU work itself is Basalt's CUDA code, and this project stands on it; Basalt is the engine the Rust code drives.
- Any OpenAI-compatible endpoint still works: the agent takes one with `--base-url`.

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
| E5b | the bridge: Rust drives Basalt's loaded model (`engine-core`, `native/e5`) | 128/128 tokens equal, no first difference, at 500, 4k and 32k prompt tokens — one run per length, 3 runs | Basalt's own run | this Rust side | equal at all three lengths (BRIDGE OK) |
| E5h | daily speed: the window's daily workload on the Rust server | 7 steps, every step ends `stop`, every step's calls equal — one run each side | Basalt: 2949 tokens in 16.0 s | Rust server: 2929 tokens in 15.5 s | the Rust server is faster in this run (the token counts differ) |
| forget by use | the compaction keeps what is in use; the old long thoughts go first | replay over the last 150 session logs, no model; audit over 250 sessions: 22.2% read again after forgotten (prune by use, 27 sessions), 21.0% (older, 72); the gain is only in short sessions, 1.8% at 1-2 forgets vs 31.9% at 6+ | default compaction | forget by use | **being fixed** (the 1.7% was the short sessions; long ones do not improve) |
| review in a fresh session | the Review button: the same model reviews a commit in a new session | 2 trials with known faults: found 1 of 3 and 2 of 3, no false fault; 5 real uses: 5 real faults, no false one, 1 doubtful | - | - | the button is built (the rule, fixed before: 2 or 3 found) |
| draft model v3 | A/B of two draft packs on the same picked requests | median ratio v3/v1 1.039; v3 faster in 7 of 10 — 10 requests | v1 pack | v3 pack | **ADOPT V3** (the rule, fixed before: 1.03 or more and 7 of 10) |
| own draft model | the own-trained draft model against v3 | median ratio own/v3 1.020 and own faster in 7 of 10 on the first 10 requests; on 3 separate requests, kept apart to check for forgetting, median ratio 0.996 | v3 | own model | **KEEP V3**: a tie in practice; v3 stays |

4b in the installed desktop app, same session type, only the runner changed: **bash p50 251 -> 77 ms, grep p50 243 -> 52 ms.** It ships by default in the Linux port: [dsh-desktop-linux v0.3.0-rc.3-linux-port.3](https://github.com/jkzero87/dsh-desktop-linux/releases/tag/v0.3.0-rc.3-linux-port.3). Upstream report: [deepseek-harness discussion #15978](https://github.com/deepseek-ai/deepseek-harness/discussions/15978).

Full method, raw numbers and caveats: [RESULTS.md](RESULTS.md). Plan and piece status: [PLAN.md](PLAN.md).

## What the numbers taught

- **Design beats language.** Literal ports gained little or lost; redesigned ones won (pieces 2 and 3c). Others report the same: Bun's language-only rewrite gained about 2-5%, while the large gains of the GitHub Copilot runtime (about 18x in-process) and Prime Agent came with architecture changes.
- **Rust wins as its own process and loses behind a per-call boundary.** 4b won 60x per spawn; 3d lost to WASM compile and warm-up. Copilot's port also lists performance regressions at the Rust/TypeScript boundary.
- **Measure where the time goes before porting.** Piece 4 measured dsh's own tools: the work inside the handler is 0.1 ms of an 11 ms call. The remaining cost is plumbing, so a native handler would move the number little; the port went into the Rust engine instead, where there is no boundary.
- **Check that the oracle compares what you think.** Piece 3c's first diff test passed because `deepEqual` treats `undefined` properties as absent, so it could never see dropped targets; the literal port was silently lossy. The judge_fast speed entries it produced were withdrawn (RESULTS.md, "Invalidated numbers").

## The engine

The model server is this repo's Rust code on top of Basalt's CUDA code — the GPU work stays in Basalt, and credit goes to it; the Rust side grows around it:

- E1 done - `engine-prompt`: chat request to Qwen4 prompt segments; 131/131 oracle cases identical.
- E2 done - `engine-tokenizer`: the Qwen4 tokenizer; ids identical to Basalt's on 2,628,560 real-prompt tokens.
- E3 done - `engine-reply`: the reply parser with streaming tool arguments; 223 real replies identical.
- E4 done - `engine-server`: the OpenAI-compatible HTTP server (`/v1/chat/completions`, `/v1/models`) in front of Basalt's engine process, with cancel; think-stop closes a thought that only repeats itself, on by default.
- E5 done as far as it goes - `engine-core` + `native/e5`: the Rust side of the engine. Basalt loads the model and calls this Rust code (the bridge): 128/128 tokens equal at 500, 4k and 32k prompt tokens. In Rust: conversation memory (state snapshots), cancel, sampling, tool grammar, draft windows, images (E6) and the daily speed check (E5h). See [docs/e5-recordings.md](docs/e5-recordings.md).

## Crates

- [dsh-agent](crates/dsh-agent): the agent: loop, tools, approvals, compaction, notebook, forget by use, session logs, and the `dsh-rs exec` / `dsh-rs serve` binary.
- [dsh-driver](crates/dsh-driver): the A/B driver (`dsh-drive`): runs the same task through dsh's SDK protocol.
- [dsh-exec](crates/dsh-exec): sandboxed command execution: systemd-run scope + bwrap, no runner process.
- [dsh-guard](crates/dsh-guard): the auto-approve judge: literal port and `judge_fast`, diffed against the JS plugin.
- [dsh-llm](crates/dsh-llm): the model client: Basalt stream parser and live client, with retries.
- [dsh-logs](crates/dsh-logs): fast reader and token-usage reports over dsh session logs.
- [dsh-pair](crates/dsh-pair): two agents working at the same time, each in its own copy of the repo: the rules they share, the hands, and the loop.
- [dsh-pair user guide](crates/dsh-pair/README.md): `plan`, `run` and `report` — every option, what lives under home, what to do when a run stops, and the known limits.
- [dsh-protocol](crates/dsh-protocol): typed session events, lossless and borrowed fast paths.
- [dsh-runner](crates/dsh-runner): the Linux subprocess runner; contract in [docs/runner-contract.md](docs/runner-contract.md).
- [dsh-web](crates/dsh-web): `dsh-web fetch` and `dsh-web search`, the web commands the agent uses.
- [engine-core](crates/engine-core): E5, the Rust side of the engine: the bridge to Basalt's loaded model, conversation memory, sampling and the tool grammar.
- [engine-prompt](crates/engine-prompt): E1, chat request to Qwen4 prompt segments.
- [engine-tokenizer](crates/engine-tokenizer): E2, the Qwen4 tokenizer.
- [engine-reply](crates/engine-reply): E3, Qwen4 reply events: thinking, text and tool calls.
- [engine-wire](crates/engine-wire): E4a, the Basalt engine request bytes (GENT line + body).
- [engine-server](crates/engine-server): E4, the OpenAI-compatible HTTP server in front of the engine.
- [app](app): dsh-app, the GPUI desktop window; its own workspace, pins Rust 1.100.0.

## Build and run

It needs Linux (the sandbox uses systemd-run and bwrap) and a model server: this repo's `engine-server`, or any OpenAI-compatible endpoint.

The agent needs ripgrep (rg) and bubblewrap installed: `sudo apt-get install -y ripgrep bubblewrap`.

```sh
# Engines: one command starts them, one per card
tools/manifiestate_two                       # Qwen4 on GPU 0 :8094, GPU 1 :8095

# Agent: build, then run against the engine (its --base-url). Without --model the binary
# asks the engine for /v1/models once at the start and uses the name it lists.
cargo build --release                          # target/release/dsh-rs
target/release/dsh-rs exec --base-url http://127.0.0.1:8094/v1 "TASK"
target/release/dsh-rs serve --base-url http://127.0.0.1:8094/v1

# Model server: this repo's own (needs an engine command to drive)
cargo build --release -p engine-server         # target/release/engine-server
target/release/engine-server --listen HOST:PORT --api-key-file PATH --model-name NAME -- ENGINE_CMD [ARGS...]

# Window: its own workspace (pins Rust 1.100.0)
( cd app && cargo build --release )      # app/target/release/dsh-app
app/target/release/dsh-app                     # finds the engine walking up from the binary

# Models: the text box's model menu lists ~/.config/dsh-rs/models (one path per
# line; empty lines and #-comments skipped; a leading ~ is home) and starts the
# model the user picks, switching from one to another.

# Tests
cargo test                                     # root workspace
cd app && cargo test                           # window
```

To run the model on the Rust engine, follow [docs/build-engine.md](docs/build-engine.md).

Desktop icon: `tools/install_desktop.sh` installs the `dsh-rs` desktop entry and icon under `~/.local/share` (run it twice safely; `--uninstall` removes only those two files).

## Known limits

- The turn-grant scan reads the command text, not what a script it runs does: a covered call is covered only for what its text shows.
- One machine and one model tested: the A/B and the live runs above are this machine, model qwen4-35b-a3b-nvfp4.
- The GPU work is Basalt's CUDA code: `engine-core` drives the loaded model through the bridge, and `engine-server` can still drive Basalt's engine process.
- Two agents (`dsh-pair`): the rules, the hands and the loop are done; the real runs of 2026-12-28 and 2026-12-29, one engine per card, are in [RESULTS.md](RESULTS.md).

## How it is made

Juan sets the goals and tests the app daily; he accepts or rejects changes based on measurements — the tables above are that record. AI tools help with the design and write most of the code. Juan is learning Rust through it.

## License

MIT. DeepSeek Harness is MIT (Copyright 2026 DeepSeek); code rewritten after it keeps its notices. Parts of the engine are ports of Basalt's code (MIT, Copyright (c) 2026 Jesús Gulfo); see [NOTICE](NOTICE) for every notice this project carries. Independent project, not affiliated with DeepSeek.
