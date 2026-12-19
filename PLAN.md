# dsh-rs — rewriting the DeepSeek Harness core in Rust, piece by piece

Goal: learn Rust by rewriting the core of DeepSeek Harness (dsh, MIT), the agent I use every day, while dsh keeps working.

## The rule

A Rust piece replaces the TypeScript one only if, on real tests:
1. Correctness: it matches dsh's behavior on the oracle (100%, or every difference is documented as a bug in the original).
2. Performance: wall time, peak RAM and CPU, measured on real workloads, are equal or better.
3. Tests are never edited to make a port pass. A needed test change is reviewed as a possible porting bug.

If it is really worse (measured, not estimated), the TypeScript piece stays and the result is recorded in RESULTS.md.

## What pieces 1-4b taught, and what others found

- Design beats language. Literal ports gained little or lost; redesigned ones won (pieces 2 and 3c). Others report the same: Bun's language-only rewrite gained about 2-5%, while the large gains of the GitHub Copilot runtime (about 18x in-process) and Prime Agent came with architecture changes.
- Rust wins as its own process and loses behind a per-call boundary (4b won 60x per spawn; 3d lost to WASM compile and warm-up). Copilot's port also lists performance regressions at the Rust/TypeScript boundary.
- Measure where the time goes before porting (piece 4: the work was 0.1 ms of an 11 ms call).
- Check that the oracle compares what you think (3c: the redesigned judge was never diffed at first).
- Compiling is not correctness: Rust does not prevent deadlocks, leaks or logic races; review stays necessary.
- The model is 82-84% of an agent's active time (RESULTS.md, 2026-12-17). End-to-end wins must be measured on real tasks, not only micro-benchmarks.

## Strategy: a Rust agent beside dsh, not small pieces inside it

Small Rust functions called from dsh's JavaScript lose to the boundary. Inside a Rust process there is no boundary: the judge_fast core (2.9x) and the tool core run natively. So the remaining work builds `dsh-rs exec`, a headless agent that runs beside dsh and is compared with it end to end. Order follows the Copilot port: leaves first (done), then model client and tools, the session loop last.

The front door is dsh's own SDK protocol (packages/sdk/protocol: newline-delimited JSON-RPC over stdio, spoken by packages/sdk/client and packages/sdk/server; dsh also ships an automation ACP server in packages/acp/acp). One driver runs the same real task on dsh and on dsh-rs and records outcome, wall time, tokens and steps.

dsh is never switched off. The desktop app keeps using dsh until dsh-rs wins on real tasks.

## Pieces

| # | Piece | dsh source | Integration | Oracle | Status |
|---|---|---|---|---|---|
| 0 | Repo + plan | - | - | - | done |
| 1 | dsh-logs: session log reader | local-llm-lab tools/token_stats.py | CLI | byte-identical CSV | done: Rust, 24x |
| 2 | dsh-protocol: typed session events | packages/session | crate | parse + re-serialize every real log with no change | done: Rust (2.7x, 4.5 MiB vs 222 MiB) |
| 3 | dsh-guard: auto-approve judge | local-llm-lab plugins/dsh-auto-approve | WASM in the plugin | 33 JS tests + log replay + differential vs JS | done: judge_fast 2.9x in-process, 0 mismatches over 79,493 cases; inside the Node plugin KEEP JS (3b, 3d, 3e: cold start worse). Reused natively in piece 8 |
| 4 | Tool core: edit, read, apply_patch, grep, glob | packages/fs, packages/util/file-operations | napi-rs addon | replay of real tool calls | done: KEEP JS inside dsh (work is 0.1 ms of 11 ms). Ported natively in piece 8, where there is no boundary |
| 4b | dsh-runner: native subprocess runner | packages/subprocess/subprocess-local (runner.js) | standalone binary | 19-case differential vs the JS runner | done: Rust, shipped (bash p50 251 -> 77 ms) |
| 5 | Driver: run a real task through dsh's SDK protocol and record it | packages/sdk/protocol, packages/sdk/client | Rust CLI (client side) | the TypeScript SDK client on the same task: same event sequence | done: dsh-drive reproduces the Python oracle (shape equal, 4/24 frames); real tool task ran with 0 approvals; per-step token usage read from assistant/message events |
| 6 | Model client: request + streaming parser for the Basalt provider | packages/llm | crate | recorded raw streams from real sessions replay to the same events dsh produces; request bodies byte-compared | done: crates/dsh-llm parser 3/3 identical to dsh on recorded streams, chunk-safe; dsh-llm-call live client (std only). Building request bodies moves to piece 8, where the session history lives |
| 7 | Sandboxed exec from Rust, no runner process | packages/util/bwrap, packages/subprocess/subprocess-local, packages/shell/tool-bash | crate | replay of real bash calls: same stdout, stderr, exit code, timeout behavior, environment and spawn flags; launch time vs dsh's 63.8 ms p50 | done: crates/dsh-exec, 8/10 probes identical, 2 explained (PID view of the oracle, DSH_* vars supplied by the caller); scope timeout and background cleanup verified; whole call 22 ms median |
| 7b | Persistent sandboxed shell per session (idea from Codex unified_exec) | - | crate | as 7, plus documented state rules (cwd, env); kept only if it wins on real tasks with the same isolation | todo |
| 8 | Headless agent `dsh-rs exec`: loop + tools (read, edit, grep, glob, bash) + judge_fast + session writer, speaking the SDK protocol | packages/core, packages/fs, packages/session | CLI | the piece 5 driver runs the same real tasks on both: success, wall time, tokens, steps; system prompt and tool schemas byte-identical to dsh; session logs readable by dsh (dsh-protocol round trip) | done: steps 1-14 done. Step 10's A/B task (grep spill) ran 3x per side: dsh-rs 3/3 successes, median non-model 315.6 vs dsh's 705.5 ms/step, median wall 181.8 vs 180.6 s, median peak RSS 7.7 vs 329.1 MB (asymmetric, see RESULTS.md). Step 11: every exec run appends a dsh-shaped session.v4.jsonl (header + typed events, plain jsonl, 0700 dirs / 0600 files) under ~/.local/share/dsh-rs/sessions/<projectKey>/<session-uuid>/; roundtrip reads it back 22/22 identical, dsh-logs reads it plain (1 session, 0 skipped lines). Step 12: sandbox escalation — sandbox_permissions + justification validated as dsh does, then the judge decides (allow runs without asking, defer asks a terminal approver when stdin and stderr are terminals and a deny-all approver otherwise, deny returns dsh's rejection text with nothing executed or written); confined bash the sandbox denied gets the escalation marker; approval/asked + approval/decided and isError in the session log; live run: the judge allowed an escalation inside $HOME (allow.escalation-inside-home), the file was created, then deleted. Step 13: `dsh-rs serve` — the SDK wire protocol over stdio (initialize, session/prompt, session/wait, working-directory/get, session.status + session.event notifications, approval/request; piece 10 step 1 adds two: the `deltas` initialize parameter with its `session.delta` notification, and the `session/interrupt` request; -32601 for unknown methods, -32700 for malformed lines, exit on stdin close); `dsh-drive --server` drives it; 6 in-process tests; divergences from dsh listed in RESULTS.md. Step 14: runtime context built from the real system at open (working directory, workspace-write policy, ask approval — fixture values no longer kept in src) plus AGENTS.md instructions: user-global homes ($DSH_HOME/~/.dsh, $DSH_AGENTS_HOME/~/.agents) then the project chain root→cwd found by .git walk-up, base then local names, 1 MiB per-file cap, 65536-byte render budget with dsh's omit/truncate marker wording and intro, opening order task → instructions → runtime context → time line; 5 tests plus home pinning in the serve tests; live exec in ~/local-llm-lab quoted both rule sets, exit 0 in 3 steps |
| 8b | Parallel read-only tool calls | - | in 8 | same real tasks: wall time | todo |
| 9 | Compaction | packages/compaction | in 8 | same history in -> same compacted context for the deterministic parts; a long real task completes | done: crates/dsh-agent/src/compaction.rs, one module, no tokenizer (estimate = prompt + completion + pushed × prompt/request-bytes ratio; tail of 17% balanced at tool-call boundaries; opening protected; dsh's exact texts, 107520 default trigger); loop checks before every call, server length-rejection compacts once and retries once; compaction/start, /summary with usage and /end (or /end with error) in the session log; serve + bin --compact-at; 5 tests in tests/compaction.rs, suite 66 passed / 3 ignored, clippy -D warnings clean; live same read-only task twice: default trigger compacted once (est 123628 → 29631, summary 30.9 s, 231.0 s wall), --compact-at 45000 compacted three times (164.5 s wall, 278733 vs 427802 prompt tokens), both runs the same 14-row table, 13/14 rows exactly wc -l (escalation.rs off by one: file ends without a newline) |
| 9b | Keep user messages verbatim across compaction | packages/compaction | in 9 | after a checkpoint the session's user-typed messages are back word for word, turn-stamped; a resumed session's next request is byte-identical to the live one's; a token-limit-cut reply never carries tool calls; live 3+3 runs at --compact-at 1200: block on recalls the four checks verbatim 3/3, off 0/3 (one run refused: "I can't reproduce them exactly as given") — on by default | done: compaction.rs UserLedger + block (24k char limit, 500-char cut ends, never drops an entry, task and tail excluded, built only from the ledger); compaction/summary extra userMessagesBlock; replay restores it and the ledger index; agent_loop point 5 drops tool calls of length-cut replies (dsh assembler.ts); serve SessionRuntime ledger + --no-keep-user-messages; 7 new tests + resume-test block assertions, dsh-agent 92 / workspace 227 passed, clippy -D warnings clean; measurement in RESULTS.md "Piece 9b" |
| 10 | Desktop: thin client over the protocol (Tauri) | apps/desktop | app | Electron baseline: RAM, CPU, startup | chosen: GPUI + GPUI Kit (pre-test passed 2026-12-18: drew on the AMD iGPU, idle CPU 0.000% of one core, smooth scrolling, survived screen lock on Wayland; needs Rust >= 1.100 and libgtk-3-dev, see RESULTS.md); step 2: built `app/` = dsh-app, a thin GPUI chat client for `dsh-rs serve` (live deltas, stop/interrupt, 14 tests green incl. 2 headless layout tests; idle baseline in RESULTS.md); Juan's re-check round (2026-12-18): six UI fixes — human one-liner tool-arg summaries parsed once in state.rs, reasoning rows left-aligned like tool rows, 4/12 px row spacing via row_gap, kit TitleBar (folder title, Linux min/max/close, close stops the server), muted turn-end lines, right-aligned user bubble; 16 tests green incl. title-bar layout probe, clippy -D warnings clean); step 3 done (2026-12-18): approval cards — serve sends target/mode/justification/rule/cwd/arguments, card shows edit old+new and write content (8-line cap), plain sentence per defer rule, Deny/Allow once, cancel on interrupt; event-driven pump + footer tick only while a turn runs → idle CPU 0.400% → 0.150%; Juan's window verification green (deny, allow once, stop with the card open); bugs fixed: dropped first message, write missing parents, reversed segments, internal context as bubbles, pb_8 row gaps; 208+36 tests, clippy clean); step 4a done (2026-12-18): `dsh-rs serve` gained `session/list` and `session/events` (dsh-rs extensions: newest-first listing with title/cwd/createdAt/updatedAt, optional exact cwd filter, headerless/corrupt/titleless logs skipped; full log events as JSON, header excluded, bad lines skipped) and `session/resume` (dsh's method: find the log by header id, replay it into a conversation — dangling tail closed with dsh's interrupted texts, compaction checkpoints spliced, seq and turn continue — attach under the log's flock, `{}` answer; a log another process holds is refused); 8 new tests (A/B/C byte-identical requests, plain and after compaction), suite 20; list 15 entries in ~1 ms and resume 1.3 ms on the largest real log; live 4817 memory test passed with cacheReadTokens 4048 on the resumed call; next: step 4 client side (session list in the window), then the theme; fallback: Tauri |
| - | landlock-run: C to Rust | native/system/packages/entry/src/main.c | static binary | launcher.test.js + docs/cli-contract.md | optional, for learning only: on this machine bwrap is the active sandbox, so it changes nothing |

## Risks to watch

- Tauri: OpenCode moved its desktop app back from Tauri to Electron; Tauri is only fast when the app's logic is in Rust. That is why piece 10 comes after piece 8.
- The hard regressions in Copilot's port were lifecycle and disposal, ambient behavior (environment, time zones, spawn flags) and paired operations ported only half-way. Piece 7 records dsh's spawn environment and flags as part of the oracle.
- Copilot judged side-by-side shadowing of tightly coupled session code too risky. Here the comparison is end to end, between two separate processes driven by the same client, which avoids that coupling.

## Measurement protocol

Same input snapshot for both sides; 3 runs; report min and median; /usr/bin/time -v for wall time and peak RSS. Real tasks (pieces 5 and 8): same model, same reasoning level, same prompt, runs interleaved between dsh and dsh-rs, one row per task in RESULTS.md.

## Licenses

dsh is MIT (Copyright 2026 DeepSeek). packages/fs/fs-patch contains Apache-2.0 code from OpenAI codex-rs. landlock-run is BSD-3-Clause. Their notices are kept in NOTICE. Independent project, not affiliated with DeepSeek.

## References

- OpenAI codex-rs: Codex CLI rewritten from TypeScript to Rust; unified_exec persistent exec sessions.
- goose: Rust agent; desktop moving from Electron to Tauri over ACP.
- GitHub, "Migrating the GitHub Copilot runtime to Rust, using Copilot" (2026): order of the port, verification rules, boundary costs.
- yage.ai, "AI 开始写 agent 的执行层：Rust 的胜出理由，和它的三个漏洞" (2026-10-14): architecture vs language gains.
- Agent Client Protocol Rust SDK: crate agent-client-protocol.
