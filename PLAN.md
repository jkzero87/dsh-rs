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
| 8b | Parallel read-only tool calls | - | in 8 | same real tasks: wall time | dropped 2027-01-01: 282 sessions, 30.5 h of turns, 18.9 s saved (0.017%), most of it web calls |
| 8c | Parallel sessions in serve: one worker thread per session behind a dispatcher, so different sessions run their turns at the same time | - | in 8 | two sessions prompted back to back on 8094, before-8c vs 8c binary interleaved 2+2: the second session's first token must land while the first turn still runs; wall time not worse beyond the spread | done: reader + dispatcher + per-session workers; serve suite 38/38 (the two races fixed were in the tests; the folder-test race predated 8c); live old-vs-new: before 8c the 2nd session's first token waited for the 1st turn end (53.4 s vs 49.5 s; 3.7 s vs 2.8 s), 8c overlaps it in both runs (7.4 s vs 22.0 s; 5.2 s vs 9.3 s); wall mean 33.2 vs 41.8 s, not worse beyond spread — kept |
| 9 | Compaction | packages/compaction | in 8 | same history in -> same compacted context for the deterministic parts; a long real task completes | done: crates/dsh-agent/src/compaction.rs, one module, no tokenizer (estimate = prompt + completion + pushed × prompt/request-bytes ratio; tail of 17% balanced at tool-call boundaries; opening protected; dsh's exact texts, 107520 default trigger); loop checks before every call, server length-rejection compacts once and retries once; compaction/start, /summary with usage and /end (or /end with error) in the session log; serve + bin --compact-at; 5 tests in tests/compaction.rs, suite 66 passed / 3 ignored, clippy -D warnings clean; live same read-only task twice: default trigger compacted once (est 123628 → 29631, summary 30.9 s, 231.0 s wall), --compact-at 45000 compacted three times (164.5 s wall, 278733 vs 427802 prompt tokens), both runs the same 14-row table, 13/14 rows exactly wc -l (escalation.rs off by one: file ends without a newline) |
| 9b | Keep user messages verbatim across compaction | packages/compaction | in 9 | after a checkpoint the session's user-typed messages are back word for word, turn-stamped; a resumed session's next request is byte-identical to the live one's; a token-limit-cut reply never carries tool calls; live 3+3 runs at --compact-at 1200: block on recalls the four checks verbatim 3/3, off 0/3 (one run refused: "I can't reproduce them exactly as given") — on by default | done: compaction.rs UserLedger + block (24k char limit, 500-char cut ends, never drops an entry, task and tail excluded, built only from the ledger); compaction/summary extra userMessagesBlock; replay restores it and the ledger index; agent_loop point 5 drops tool calls of length-cut replies (dsh assembler.ts); serve SessionRuntime ledger + --no-keep-user-messages; 7 new tests + resume-test block assertions, dsh-agent 92 / workspace 227 passed, clippy -D warnings clean; measurement in RESULTS.md "Piece 9b" |
| 9c | Prune long tool results before compaction | packages/compaction | in 9 | a tool result over 8192 characters outside the opening and the retained tail is replaced in place by head 4096 + marker + tail 1024 when the pruned conversation alone lands at or below 90% of the trigger — no summary call; when pruning alone is not enough the summary runs; when the summary fails the plan lands after the failure; a pruned result is never pruned again; a resumed session's next request is byte-identical to the live one's | done: compaction.rs prune pass (plan priced before the summary at the last request's tokens-per-byte ratio; tail shared with compaction so a pruned result never sits in the retained tail; compaction/prune event with budgets and shadowed range; session_store rebuilds from the event); 6 compaction tests + 1 serve resume test, workspace 257 passed, clippy + release clean, stress 100/100; live run at --compact-at 45000: 6 trigger crossings, 4 absorbed by pruning alone (9 results, 99880 tokens shadowed), 2 summaries — measurement in RESULTS.md "Pieces 9c and 9d" |
| 9d | Retry a failed model call | packages/llm | in 8 | a dropped connection, a send/read error or 408/429/500/502/503/504 retries on the schedule (0.5, 1, 2, 4, 8 s — five retries, six attempts); other statuses (400, 401 …) end the turn at once; a length rejection never retries the model — it goes to compaction; an interrupt during a retry wait ends the turn quickly; llm/retry events in the session log | done: client.rs Failure.retryable + the non-200 body drain fix (the error excerpt loop now drains the buffered body before reading more); live.rs schedule + interruptible wait; agent_loop logs llm/retry per attempt; 6 serve tests, dsh-agent serve suite 45, workspace 257 passed, clippy + release clean, stress 100/100; no retry fired in the live run (no failed model call) |
| 10 | Desktop: thin client over the protocol (Tauri) | apps/desktop | app | Electron baseline: RAM, CPU, startup | chosen: GPUI + GPUI Kit (pre-test passed 2026-12-18: drew on the AMD iGPU, idle CPU 0.000% of one core, smooth scrolling, survived screen lock on Wayland; needs Rust >= 1.100 and libgtk-3-dev, see RESULTS.md); step 2: built `app/` = dsh-app, a thin GPUI chat client for `dsh-rs serve` (live deltas, stop/interrupt, 14 tests green incl. 2 headless layout tests; idle baseline in RESULTS.md); Juan's re-check round (2026-12-18): six UI fixes — human one-liner tool-arg summaries parsed once in state.rs, reasoning rows left-aligned like tool rows, 4/12 px row spacing via row_gap, kit TitleBar (folder title, Linux min/max/close, close stops the server), muted turn-end lines, right-aligned user bubble; 16 tests green incl. title-bar layout probe, clippy -D warnings clean); step 3 done (2026-12-18): approval cards — serve sends target/mode/justification/rule/cwd/arguments, card shows edit old+new and write content (8-line cap), plain sentence per defer rule, Deny/Allow once, cancel on interrupt; event-driven pump + footer tick only while a turn runs → idle CPU 0.400% → 0.150%; Juan's window verification green (deny, allow once, stop with the card open); bugs fixed: dropped first message, write missing parents, reversed segments, internal context as bubbles, pb_8 row gaps; 208+36 tests, clippy clean); step 4a done (2026-12-18): `dsh-rs serve` gained `session/list` and `session/events` (dsh-rs extensions: newest-first listing with title/cwd/createdAt/updatedAt, optional exact cwd filter, headerless/corrupt/titleless logs skipped; full log events as JSON, header excluded, bad lines skipped) and `session/resume` (dsh's method: find the log by header id, replay it into a conversation — dangling tail closed with dsh's interrupted texts, compaction checkpoints spliced, seq and turn continue — attach under the log's flock, `{}` answer; a log another process holds is refused); 8 new tests (A/B/C byte-identical requests, plain and after compaction), suite 20; list 15 entries in ~1 ms and resume 1.3 ms on the largest real log; live 4817 memory test passed with cacheReadTokens 4048 on the resumed call; step 4b client side done: sidebar lists sessions, row click resumes once and carries the draft as the first prompt, a new session appears exactly once after its first message (client-minted session-<uuid v4> ids adopted by the log), per-session chat keeps draft/running/resume, footer follows the session on screen, background approvals set row dots; 6 new layout tests + 1 fold test + 5 server id-adoption tests (suites 43 and 232, clippy clean); idle CPU 0.000% settled (0 jiffies/20 s), click-to-draw headless proxy 64.4-66.6 ms for a 198-item log (real click needs Juan — no GUI input automation here); step 5 done: the window wears the lab theme neon-nocturno (wallpaper + veil, frosted sidebar with brand mark and neon edge, magenta new-session tube, card composer, magenta-edged user bubbles, amber approval card, skin hexes over the kit tokens; limits: no hover-glow change, focus band not blur, 2-stop gradients, centred crop, fixed scrollbar slot), wallpapers in ~/.local/share/dsh-rs/theme, brand.svg embedded; 1 new layout test (suite 44), clippy + release clean, idle CPU 0.000%, PSS 111900 kB (+2786 kB vs 4b, cap +40 MB); step 6 done (2026-12-19): `session/prompt` gains optional `cwd` and `reasoningEffort` (off/low/high/xhigh), both validated before any mutation — invalid effort or a cwd that is not a directory answers -32603 and creates nothing; the folder is recorded on the first prompt, a switch is refused naming both folders, and the effort applies at claim time; a resumed session starts with the effort its log last recorded; wire byte-identical without the params; window control row above the composer — folder button while the session has no messages (directories-only picker), plain label after, and a Low/High/xHigh dropdown (new sessions start on High), new sessions inherit the on-screen folder and effort, sidebar rows supply the folder on resume, title bar and footer show the on-screen folder, no cwd filter; 7 new serve tests (suite 33) + 3 layout tests (app 49), workspace 239 passed 0 failed, clippy + release clean; live 8094: three prompts low/high/high, log recorded ['low','high','high'], header cwd = live folder, token table in RESULTS.md; window open for Juan's check; step 6b done (2026-12-19): empty session shows one centred block — 22 px "What do you want to do?" and the composer card 20 px below, ≤640 px, 16 px margins; the session with messages puts the same card at the bottom, full width — one TextareaState, draft/focus/cursor survive the move; card = nn_card + 10 px rounding + nn_line edge, cyan while the textarea has focus (Focus/Blur now notify), kit appearance off, textarea 2→8 rows; bottom row: folder (always the folder name, chevron + directories-only picker until the lock, plain label after) + effort (label alone, kit caret) + spacer + Send/Stop; footer loses the folder, hidden when empty-idle, status-only when empty and connecting/stopped/errored; chat wash drawn in both states (no jump at the first message); 4 new layout tests + 3 updated (control-row test removed with the old design), app 52 passed 0 failed, clippy + release clean, Juan's live check green; step 7 done (2026-12-19): write-while-running queue — each session queues the messages typed mid-turn, every idle sends the next head-first, a stale idle / failed turn / Stop return the queue to the composer, Send-now and x reorder and drop rows, hidden sessions drain on their own idle — plus a status-bar footer (step, context fill, tokens, tok/s; pure fns in state.rs; hidden empty-idle, status-only empty connecting/stopped/errored); 9 new layout tests + 29 state tests, app 66 passed 0 failed, workspace 244 passed 3 ignored, clippy + release clean; the racy interrupt test (serve.rs) now waits bounded for client_dropped, stress 100/100; live window check pending Juan; fallback: Tauri |
| 12 | Two agents, one line of work each | - | crates/dsh-pair | the rules replayed on the repo's real history: 121 tasks | rules, hands and loop done; ran with a real model 2026-12-28 (Swift-Qwen4-35B-A3B, one RTX 5060 Ti, one engine shared: plan 1.4 min, no correction; run wrote, reviewed and joined 2 tasks in ~10.5 min, 2 joins, no fixes, nobody stepped in; since 2026-12-28 the engine parks the other conversation in RAM — second run: 2 tasks that share no file, both written at the same time, 16.1 minutes, 2 joins, no fixes, 2,115 tokens re-read a step on average (126 steps), a step 5 to 7 seconds, the agents taking turns on one card); step left: measure one engine per card against both cards summed |
| - | landlock-run: C to Rust | native/system/packages/entry/src/main.c | static binary | launcher.test.js + docs/cli-contract.md | optional, for learning only: on this machine bwrap is the active sandbox, so it changes nothing |
| E1 | engine-prompt: Qwen4 prompt segments (Basalt's frontend + chat template) | ~/engines/basalt-0.9.0 serve/frontend.py, serve/models/qwen4_encoding.py (MIT) | crates/engine-prompt | tools/prompt_oracle.py: 131-case diff, identical segments and error texts | done: 131/131 identical (102 outputs + 29 errors), live oracle re-diff 0 mismatches; text-only segments, image/video/audio/document parts error by design, deviations in RESULTS.md |

## Features to bring from dsh (chosen from 776 real sessions, 60 days)
Needed, in this order:
- [x] write while the agent works (queue)
- [x] status bar: context, cache, tok/s
- [x] prune long tool results before compaction
- [x] retry a failed model call
- [x] web search and fetch, as commands
  - [x] W1 fetch
  - [x] W2 search
  - [x] W3 connect to the agent
- [x] biblioteca, as a command
- [x] task list
- [x] background commands
- [x] file changes per turn, in colour (piece 11: a private git snapshot per turn, a `session.changes` report, and a folded card in the window with the per-file diffs in green/red)
- [x] notifications and desktop icon (notify-send when the window is away; `tools/install_desktop.sh` writes the desktop entry and icon)

Useful, after those: questions with options; root terminal; images and attachments; progress and time left; repeated-call reminder; @ files and / commands; search, rename, archive and export sessions; model and permission choice; verified sources; go back to an earlier message.
Later: skills; plan mode; files and terminal beside the chat; scheduled tasks; time per step panel.
Not copied: subagents and teams (0 uses), DeepSeek account and telemetry, chat connectors, Windows and Mac, remote hosts, plugin market, MCP client (for now).

## What this week closed (2026-12-22)

All done, each with its commit:

- Progress and time left — `c922fda` (status strip, time-left estimate, clearer sidebar).
- Draggable widths and useful sidebar — `ac83b11`.
- /compact and its fixes — `fa3569d`, `1554f77`, `efce9e2`.
- Protected opening messages — `6da1f2c` (reopened sessions, protected opening, real figures).
- main.rs split — `b9f31da` (into modules).
- Allow for this task — `57d7ee0` (the turn grant).
- Grouped steps — `e703a07`.
- Bottom dock — `e703a07`, `4ad6b1d` (readable dock, tooltips, running session listed).

## What 2026-12-23 closed

All done, each with its commit:

- Permission selector, Ask or Auto — `63fbc37`.
- Pasted images — `bb65fec` (Ctrl+V of a clipboard image); thumbnails in the message and the text box — `e12e9bc`.
- Title bar: session name, waiting badges, git state, graphics card, time and steps — `76dc258`, `8bdce8b`, `7d6add0`, `adcc3ea`, `b8e35e1`, `215b15c`, `4c756b5`, `97db44e`.
- Small visual fixes: export and rename results shown, full-width chat, one card for the text box, controls in both cards, cursors, burning seals for the steps — `791c031`, `31f4a01`, `c6e290d`, `b0495c4`, `2f04dc7`, `e639a41`.

## What 2026-12-24 closed

Done today, each with its commit:

**The look of Rustia**
- One title bar with the brand, the project and the task, now in its own file — `2796e82`, `76ae6df`.
- The logo above New session, a card per chat, a bigger New session button and Ctrl+N — `bfce7ac`, `a9f4942`.
- Neon over darkness, the glass sign, big centred flames and a centred end sign — `4bd2430`, `1c8feba`.
- A wide start box, one colour per effort, the new name and a menu button of its own — `ea993af`, `c9a2877`.
- Opaque settings, a custom reading width and a quieter tooltip — `d708bb6`.
- The wallpaper centred on the chat — `dfa2ff3`.
- A green folder, the model's name in purple with a lit LED, and low by default for new sessions — `02a7cfb`, `08ff369`, `60e8918`, `d1f5fd0`.

**Settings (three parts)**
- Part 1, settings for new sessions and look — `f08835f`.
- Part 2, agent and notifications — `182fbc9`.
- Part 3, storage and engine — `99345df`.

**The context panel**
- The engine counts what fills the context — `0f9fcc5`.
- What fills the context in the bottom strip; the context detail with its history and Summarize now — `98204c0`, `93d735a`.
- What weighs the most; the chart by kind, a real button and an uncut legend — `603ee04`, `022629d`.

**The working memory of the agent (the notebook and forget by use)**
- Notebook: a map of the files, delivered after each compaction and rebuilt on resume; the model's findings kept word for word outside the summary; symbols from the places last used and the rule on unedited files — `7b757bb`, `334be0e`, `8cd487d`.
- Notebook: measure how much a session reads again — `ba55b1b`.
- Forget by use: compare what to forget at a prune over the logs; a prune stops at its target and keeps what is in use — `8dd391f`, `bd911b9`.

**Engine fixes**
- A failed request tells the client why — `33f0876`.
- The context estimate counted the last reply twice; it now counts it once — `1b1aeef`.
- Own draft model: a capture mode for the training rows and the DFlash2 trainer with resume and weights by written tokens; trained and A/B tested against v3, a tie, so v3 stays — `39919bc`, `f865906`, `ba96334`, `52eb578`.
- Where the time goes, a profile over the engine and the last sessions — `0042128`.
- Close a thought that only repeats itself — `899baf8`, merged in `debf1ca`.

**The model from the text box**
- Which model and engine are up — `a2a1959`.
- Start and stop them from the text box — `c7521ac`.

**The file panel**
- Open a file beside the chat — `2f8c2f6`, `9222619`.
- Marks on the changes, and it follows the file — `45a97b1`, `3f3e0a0`.
- The changed files of a turn open in it — `5f6e21b`.
- Drag its width and ask about its lines — `51bc78e`.

**Tools**
- gpu_check brings back the engine that was running — `d09bf57`.

**2026-12-25**
- Closing the file panel gives the focus back to the composer — `5ca7b2a`.
- A Review button on the changes card: a new session with the request and the diff ready to send — `f9ee654`, `81162a7`.
- A session opened by a click shows its own draft — `914b1b6`.
- Go back on the first message keeps its text, folder and effort — `5bc7bdd`.
- The graphics card's figures stay current while a turn runs — `838fa2e`.
- A Fix button under a review report: a new session with the faults ready to send — `20fd417`.
- Reviews and fixes have their own label in the list — `4adc60e`.
- The file panel keeps its close button inside the window when its header is crowded — `290eff7`, `ef1d7d1`.
- The model control recovers after a failed start or stop, and its menu follows the real state — `9adb4ab`.
- The native runner starts its target with SIGPIPE and SIGXFSZ at their default action — `046db79`. Shipped in the Linux port as v0.3.0-rc.3-linux-port.3.
- Forget by use: 1.7% read again over the 10 sessions after `1b1aeef`, under the limit 10.6%, so it stays (RESULTS.md).

**2026-12-27**
- An optional automatic review (off by default): when a task ends well and changed code, the session opens the same review the Review button opens, in the background, and sends it by itself.

**Still open**
- The own draft model waits for more data; v3 stays in use.
- think-stop stays on; that it saves time is not shown yet.
- Forget by use: measure again after 10 sessions with 6 or more prunes on the new engine.

## Order of work

1. [x] Files with @ and commands with /
2. [x] Search, rename, archive and export sessions
3. [x] Permission choice (Ask or Auto)
4. [x] Model choice
5. [x] Images and files done (pasted images Ctrl+V; dropped and picked files)
6. [x] Questions with options
7. [x] Go back to an earlier message
8. [x] repeated-call reminder, [x] root terminal, [ ] verified sources (on hold: 39 of 41 cited links had been seen, 2026-12-23)
9. E5 engine core

Second GPU (when it is mounted): measure one card against two, then choose the mode.

## Two agents: order of work (2026-12-30)

Done: direct plan of a divided request; the free card starts; no reviews by default; modules; joins that run only the needed checks, builds at the end; one session per module; a red join waits for the piece being written; time of each piece; READ (the code a piece needs, pasted in its prompt); the table of states (TAKEN, CHANGED, READY); the alarm of a piece; the larger reserve of the desktop card; the states without noise; the cutter (a request written normally in Rustia is divided into small cards by the program); finished pieces join in a group with one run of the checks; a piece with nothing to change, or stuck, no longer stops the run; the final text gives each check the result of its last run.

Next, in this order:
1. Measure on a real run whether states, session per module and READ help: seconds to the first edit and tokens carried. Keep the session per module only if it helps.
2. NEEDS as a state: an agent asks the other for something while both work, with rules so that they never wait for each other. It waits until a run shows it is needed.
3. The engine gives memory back while it is idle: Basalt shrinks its expert cache only when a request needs room (graph_room and kv_back in kv.cpp), so an idle engine never looks; a new call from the Rust loop must do it. Built: E5_IDLE_VRAM_MIB is the low mark, checked between commands through the new vram_keep call; built and waits for its first real use.

How to cut a request: one concern per piece, 1 to 2 minutes; two modules of the same size; the exact code and shapes in the card; FILES also names the tests that use what changes. When everything waits for one first piece, use one agent or make that piece very small.

Ideas behind it: kits as in factories, release work only when it is ready as in construction, coordination through the shared work as in ants, one owner per block as in railway signals, a minimum grain size as in work stealing.

Open in Rustia: look at the dock while A and B both work.

## Own engine
Base: Basalt at 4 bits with an agent-tuned draft model (RESULTS.md, 2026-12-23). Wide copy windows dropped: edits are 4% of the time and Basalt 0.11.0 has them. Order: fix the summary re-read in dsh-rs, own draft model, bridge (E5b) and conversation memory (E5d) on Basalt 0.11.0. Engine A/B: local-llm-lab notes/2026-12-20-engine-ab.md.
- [x] E1 prompt segments
- [x] E2 tokenizer
- [x] E3a reply parser (thinking, text, tool calls)
- [x] E3c: stream tool arguments while they are written (tool_start / tool_args), identical to Basalt
- [x] E4 HTTP server in front of Basalt's engine process (STOP/BSTOP cancel per the E5 recording; B5 checked on the GPU 2026-12-21, scratch/gpu/b5-stop-out; see RESULTS.md)
- [ ] E5 engine core (GPU recordings and CPU checks ready: docs/e5-recordings.md)
  - [x] E5a map of the scheduler/model seam: docs/e5a-map.md
  - [x] E5b bridge: Rust drives Basalt's loaded model (native/e5, crates/engine-core); both sides written and linked; GPU check 2026-12-23: 128/128 tokens equal on p500, p4k and p32k
  - [x] E5c scheduler: one simple queue
  - [x] E5d conversation memory in Rust: state snapshots
  - [x] E5f draft windows; the own lookup drafts are dropped, because Basalt had them on in the daily speed check (2026-12-23) and the speed was the same
  - [x] E5g sampling, then the tool grammar
  - [x] E5h daily use: Rustia on engine-server + basalt-e5 (tools/manifiestate_rust); no images yet
- [x] E6 images
  - [x] E6a the image calls of the bridge
  - [x] E6b a conversation reads images
  - [x] E6c the serve loop receives images
  - [x] E6d Rustia's images reach the engine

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
