# dsh-guard results

## 3a — Literal judge port

Port of the dsh-auto-approve plugin's judge logic (index.js + rules.js) to Rust. All 34 JS tests ported to `crates/dsh-guard/src/tests.rs`. Difftest compares Rust vs JS oracle on four corpora (79,493 cases total), requires 0 mismatches on decision + rule.

**Corpora:**
- `corpus1_expanded.jsonl`: 45,276 cases (real session logs + synthetic)
- `corpus2_adversarial.jsonl`: 24,000 cases (adversarial paths, escalations)
- `corpus3_edge.jsonl`: 217 cases (edge cases: malformed JSON, lone surrogates, control chars)
- `corpus4_tiny.jsonl`: 10,000 cases (tiny random sample)

**Difftest results (all corpora):** 0 mismatches.

## 3b — Wasm C ABI

Exported `dsh_guard_judge` via wasm32-unknown-unknown target with raw C ABI (`src/wasm.rs`). JSON-in (toolName/arguments/reason/sessionCwd/homeDir), JSON-out (outcome/rule/target). Built with `--strip-all` rustflags.

**Wasm artifact:** 1,459,898 bytes (before 3c).

## 3c part 1 — Rust-shaped fast judge + benchmark

**Goal:** Build `judge_fast` — a Rust-shaped replacement for `crate::judge` that avoids `serde_json::Value` tree parsing and allocates minimally on the hot path. Same decisions as the literal judge, verified by difftest on all four corpora.

### Design

**Modules:**
- `fast/mod.rs`: `RuleId` enum (27 variants, `#[repr(u16)]`) with `as_str()` returning the exact JS rule strings; `FastVerdict` struct with `decision()` and `rule_str()`.
- `fast/args.rs`: Borrowed arguments scan. Parses raw JSON once, borrows the three string fields the judge reads (`command`, `file_path`, `input`). Mirrors `JSON.parse` semantics: malformed JSON or non-object top level → all fields `None` (same verdict as JS). String values unescaped only when they contain escapes; invalid escapes, lone surrogates, and raw control chars fail the whole parse.
- `fast/bash.rs`: Dangerous-bash rule engine. Uses one `RegexSet` of eight pure-regex patterns (git-push, git-reset, dd, mkfs, pipe-to-shell, sudo) plus substring pre-filters to skip the RegexSet when the command cannot match. Token-based rules (rm-recursive-force, chmod-chown-R-outside-home) gated with `contains()` checks. Preserves JS decision order (rules.js:85-128).
- `fast/paths.rs`: Cow-based path helpers. `normalize_cow` returns `Cow::Borrowed` when the path is already normal (no `.`/`..` segments, no trailing slash, no double slashes); otherwise allocates via `posix_path::normalize`. `resolve_path_cow`, `join_cow`, `is_inside_home`, `is_outside_home`, `basename_cow`.
- `fast/judge.rs`: `judge_fast` entry point. Mirrors `decideRequest` (index.js:70-125) exactly: (1) run_as_root → defer.always-user-tool; (2) bash: parse command, check dangerous rules; (3) escalation check (all tools): parse mode with plain-capture regex + manual lookahead; (4) path tools: check sensitive paths; (5) escalation-inside-home checks; (6) allowed-once tools: defer.arguments-unresolvable if paths unresolvable; (7) allow.{tool}; (8) defer.unknown-tool.

**Key optimizations:**
1. **Borrowed args scan:** Single pass over raw JSON bytes, no `serde_json::Value` tree. Fields borrowed when possible (no escapes), unescaped only when needed.
2. **RegexSet + pre-filters:** One `RegexSet` pass for eight patterns; substring pre-filters (`contains("git")`, `contains("rm")`, etc.) skip work when the command cannot match.
3. **Cow paths:** `normalize_cow` avoids allocation for already-normal paths (the common case).
4. **Manual escalation lookahead:** Plain-capture regex `^escalate sandbox to ([a-z\-]+)` + manual check that the next char is JS whitespace, `:`, or end-of-string. The capture class `[a-z\-]` is disjoint from the lookahead class `[\s:]`, so greedy capture + manual check is exact (no fancy-regex needed).
5. **RuleId discriminant:** `#[repr(u16)]` enum with `as_str()` returning static strings; no `String` allocation on the hot path.

**Fancy-regex removal:** The literal judge (`crate::rules`) previously used fancy-regex for `RE_ESCALATION_REASON` (the one pattern with a lookahead). Switched to plain-capture + manual lookahead (same approach as `fast/judge.rs`), removing the fancy-regex dependency entirely. All tests pass, difftest still 0 mismatches.

**Regex crate features:** `default-features = false, features = ["std", "perf", "unicode"]`. The `unicode` feature is required for `\u{...}` escapes in the JS_WS character class (rules.js:136).

### Difftest results

All four corpora: **0 mismatches** (decision + rule).

| Corpus          | Cases  | Mismatches |
|-----------------|--------|------------|
| corpus1_expanded| 45,276 | 0          |
| corpus2_adversarial | 24,000 | 0      |
| corpus3_edge    | 217    | 0          |
| corpus4_tiny    | 10,000 | 0          |

### Benchmark (corpus1_expanded, 45,276 cases, single thread, 3 runs)

| Judge          | Min (ns/dec) | Median (ns/dec) | Speedup vs literal |
|----------------|--------------|-----------------|-------------------|
| Literal (serde_json) | 13,299      | 13,318          | 1.00x             |
| Fast (borrowed)      | 7,064       | 7,114           | 1.88x (min), 1.87x (median) |

**Peak RSS (VmHWM):** Literal 81,732 kB, Fast 81,208 kB (524 kB smaller).

### Wasm artifact

**Before 3c:** 1,459,898 bytes (with fancy-regex).  
**After 3c:** 1,166,193 bytes (fancy-regex removed).  
**Reduction:** 293,705 bytes (20.1% smaller).

### JS behaviors that forced design choices

1. **JSON.parse semantics:** A malformed JSON string or non-object top level (e.g., `123`, `[1,2]`) yields `undefined` args in JS; the fast judge's borrowed scanner treats both as "all fields `None`" — the same verdict the JS judge reaches (`defer.arguments-unresolvable` for tools that read these fields).

2. **Duplicate keys:** `JSON.parse` keeps the last value for duplicate keys; the scanner does the same.

3. **Lone surrogates:** `JSON.parse('"\ud800"')` succeeds in JS (produces a lone surrogate), but `serde_json` rejects it. The fast judge's scanner rejects lone surrogates (matching `serde_json` — the literal judge's behavior, verified against the JS oracle by difftest).

4. **Escaped strings:** String values with escapes (`\"`, `\n`, `\uXXXX`) are unescaped into owned `String`s; plain values are borrowed. Invalid escapes fail the whole parse (matching `JSON.parse`).

5. **Git-push/git-reset per-segment pairing:** JS checks that both patterns (e.g., `git push` and `--force`) appear on the same segment (split by `|`, `;`, `&`, `\n`). The fast judge gates with `contains("git")` and only runs the segment loop when the whole-command RegexSet shows both patterns are present somewhere.

6. **Escalation lookahead:** The JS pattern `^escalate sandbox to ([a-z\-]+)(?=[\s:]|$)` uses a lookahead. The capture class `[a-z\-]` is disjoint from the lookahead class `[\s:]`, so greedy capture + manual check of the next char is exact (no fancy-regex needed).

### Commit

`dsh-guard 3c: Rust-shaped judge_fast core + 1v1 benchmark`

### Next steps

- Wire `judge_fast` into the plugin (replace `judge` calls with `judge_fast` where appropriate).
- Measure allocation counts per decision (currently only measuring time + peak RSS).
- Benchmark on other corpora (corpus2_adversarial, corpus4_tiny) to verify speedup consistency.

## 4b — Native runner: dsh-runner

### Real use A/B (installed app, 2026-12-17)

Measured in the installed desktop app via its .desktop entry, same session type, nearest-rank percentiles, approval_wait = 0. Sessions: session-e5f0665c (JS runner) and session-df5a8888 (native runner).

| Command | JS runner p50 | Native runner p50 |
|---|---|---|
| bash | 251 ms | 77 ms |
| grep | 243 ms | 52 ms |
