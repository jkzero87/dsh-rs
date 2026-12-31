# Chapter 6 — Approvals and the guard

Sources read for this chapter: `crates/dsh-agent/src/approval.rs` (1057 lines),
`crates/dsh-guard/src/lib.rs` (199), `crates/dsh-guard/src/rules.rs` (857),
`crates/dsh-guard/src/posix_path.rs` (149), `crates/dsh-guard/src/fast/` and
`crates/dsh-guard/src/wasm.rs` (293), read on 2026-12-31. Context lines come
from `local_tools.rs`, `escalation.rs`, `agent_loop.rs` and `serve.rs` in
`crates/dsh-agent/src`.

## What this part is for

- A tool call can ask to run wider than the sandbox; this chapter follows that ask.
- The guard (`dsh-guard`) is a pure judge: it allows the ask, or defers it to the user.
- The answer chain (`approval.rs`) asks the user: a terminal, a wire client, or no one.
- A turn grant can cover later asks of the same turn, but only after a safety scan.
- Every ask ends in one logged record: who decided, and how it ended.

## The big picture

Every call runs confined: `bash` in a sandbox profile, `edit`/`write` inside the
working directory. The mode word for that confinement is `workspace-write`
(`EFFECTIVE_MODE`, escalation.rs:16). A call can ask for a wider mode with two
arguments: `sandbox_permissions` (the mode it wants) and `justification` (one
sentence). The only wider mode that exists is `danger-full-access`
(`ESCALATION_TARGETS`, escalation.rs:21 — a closed list of two).

Words used below:

- **escalation**: one call's request to run at a wider mode, with its justification.
- **the judge**: `dsh_guard::judge`, a pure function over one request. It answers
  `Allow` (run without asking) or `Defer` (ask the user). Each answer carries a
  **rule**: a short string like `allow.escalation-inside-home` or
  `defer.bash.sensitive-path`, logged verbatim.
- **answerer** (the code says `Approver`): whatever channel answers a deferred
  ask — the terminal, the wire client, or a deny-all stand-in.
- **fail closed**: when no answerer can ask, the ask is refused. A missing
  channel is never a grant.
- **turn grant**: an "allow for this task" answer from the user. It covers later
  asks of the same turn without asking again — only when `may_grant_turn` says
  the command is clean.
- **record**: `ApprovalRecord` (agent_loop.rs:243), the audit pair the loop logs
  as `approval/asked` then `approval/decided` (session_log.rs:817, :841).

```
 model tool call (bash/edit/write + sandbox_permissions)
        |
        v
  escalation::resolve --NoOp--> runs normally, nothing asked
        | Widen                (invalid request -> error, nothing runs)
        v
  protected folder? --yes--> refused before the judge
        | no
        v
  dsh_guard::judge(Request)
        |
        +-- Allow{rule} --> call runs escalated; record: judge decided
        |
        +-- Defer{rule}
                |
                v
          answerer.ask(EscalationAsk)
            /        |         \
      Terminal    Wire (serve)  DenyAll
       y/yes      allowed-*     always refuses
            \        |         /
             AskOutcome
      Allowed / AllowedTurn / Covered / Rejected
                |
                v
     ApprovalRecord -> session log (asked + decided)
```

## How it works step by step

### 1. The call arrives with an escalation request

`local_tools.rs` dispatches `bash`, `edit` and `write` (chapter 2). When the
arguments carry `sandbox_permissions`, `escalation::resolve` (escalation.rs:56)
validates the pair — mode from the closed vocabulary, justification non-empty —
and returns one of three things:

- `NoOp`: the target is the effective mode or weaker. The call runs normally;
  no judge ask, no approval events.
- `Widen { mode, justification }`: strictly wider. The guard decides next.
- `Err(text)`: an invalid request. The exact text goes to the model; nothing
  was asked, nothing ran.

### 2. The protected folder is checked first

In the two-agent run, `--protect DIR` marks the original repo. An escalated
call that points into it is refused **before the judge** (local_tools.rs, the
`deny.protected-folder` branch): not judged, not asked, not run. The record
still says the rule, as every refusal does.

### 3. The judge decides

The tool builds a `dsh_guard::Request` (lib.rs:42): tool name, parsed
arguments (`Value::Null` means unresolvable), the escalation mode parsed back
out of the audit reason by `escalation_mode` (rules.rs:233), the session cwd,
and $HOME. Then `judge` (lib.rs:121) runs its order, the same order and the
same rule strings as the JS judge it was ported from:

1. `ALWAYS_USER_TOOLS` (`run_as_root`) → `defer.always-user-tool`.
2. For `bash`: no command → `defer.arguments-unresolvable`; otherwise
   `dangerous_bash_rule` (rules.rs:87) scans the raw text — `rm -rf`,
   `git push` with force flags, `git reset --hard`, `dd`, `mkfs`, recursive
   `chmod`/`chown` outside $HOME, `curl|wget` piped into a shell, `sudo`,
   sensitive paths. First match wins.
3. Any target path under a sensitive $HOME directory or with a sensitive
   basename → `defer.sensitive-path`.
4. Escalation asks: a mode other than `danger-full-access` →
   `defer.escalation-mode`. For `bash`, `judge_bash_escalation` (rules.rs:398)
   tokenizes the command (shell-quote aware; `$(`, backticks, parentheses,
   comments, heredocs, unbalanced quotes fail → `defer.bash-unparseable`),
   expands `$HOME`/`$VAR` from same-command assignments, and path-checks every
   word: sensitive → defer; `/dev/null`-style pseudo-paths pass; absolute path
   outside $HOME → `defer.escalation-outside-home`; relative paths need a base
   directory (session cwd, moved by `cd` segments), else
   `defer.escalation-target-unknown`. All inside $HOME →
   `allow.bash-escalation-inside-home`. File tools follow their `file_path`
   the same way; `apply_patch` reads its paths from the patch headers.
5. Tools in `ALLOW_ONCE_TOOLS` with no rule matched → `allow.{tool}` — but a
   path tool whose arguments could not be resolved defers instead of guessing.
6. Everything else → `defer.unknown-tool`.

`Verdict::decision` (lib.rs:69) maps the verdict to the JS outcome words:
`Allow` → `allowed-once`, `Defer` → `no-decision`.

### 4. Allow: the call runs

`local_tools.rs` runs the validated call with `escalated = true` and logs the
record: outcome `allowed-once`, `DecidedBy::Judge(rule)` with the exact rule
string. No user was asked.

### 5. Defer: an answerer is asked

The tool builds an `EscalationAsk` (approval.rs:32): tool name, target (the
command text for `bash`, the display path otherwise — `escalation_target`,
local_tools.rs:1833), mode, justification, the judge rule, the call id, and
the parsed arguments. Then `answerer.ask(&ask)` returns one `AskOutcome`
(approval.rs:56): `Allowed`, `AllowedTurn`, `Covered` or `Rejected`.

Which answerer runs is picked by the host:

- A live run (`LocalTools::new`, local_tools.rs:191) uses `terminal_available`
  (approval.rs:139): both stdin and stderr must be terminals. Yes →
  `TerminalApprover`; no → `DenyAllApprover`.
- `serve` uses `JsonRpcApprover` (serve.rs:5141) when the client enabled
  approval requests: it sends an `approval/request` frame with the exact
  target, mode, justification, rule, cwd, arguments and `canGrantTurn`, and
  waits for the answer. Otherwise `DenyAllApprover`.

`TerminalApprover` (approval.rs:95) prints the ask on stderr — tool, the exact
command or path, mode, justification, judge rule, then `approve? [y/N]` — and
reads one line from stdin. Only `y` or `yes` (trimmed) approves. Control
characters in the command or justification are escaped by `escape_control`
(approval.rs:146) as `\xNN`, so a model-written string cannot drive the
terminal.

### 6. The outcome becomes a record

`local_tools.rs` maps the outcome:

- `Allowed` / `AllowedTurn` → call runs; record `allowed-once`,
  `DecidedBy::User`.
- `Covered` (an active turn grant answered it, no wire request went out) →
  call runs; record `allowed-once`, `DecidedBy::TurnGrant`.
- `Rejected` with an answerer that reaches the user → the model gets dsh's
  rejection text ("the user rejected escalating ... stop and explain instead
  of working around it"); record `rejected`, `DecidedBy::User`.
- `Rejected` without one → "requires approval, but no approval channel is
  available"; record `unavailable`, `DecidedBy::NoTerminal`.

The pair `approval/asked` + `approval/decided` rides the session log around
the call, linked by one id (`approval_id`, local_tools.rs:1994).

### 7. The turn grant ("allow for this task")

`JsonRpcApprover` asks `may_grant_turn` (approval.rs:189) before sending a
request. The grant may cover an ask only when all holds:

- the tool is `bash`, the mode is `danger-full-access`, and the judge rule is
  exactly `defer.bash-unparseable` or `defer.escalation-target-unknown`
  (the two constants at approval.rs:180-181) — the cases where the judge
  could not resolve the target;
- `turn_grant_scan_block` (approval.rs:230) finds nothing dangerous in the
  WHOLE raw text: the guard's rules on the raw text and on a flattened copy
  (metacharacters replaced by spaces), adjacent quotes inside a word (`r""m`
  spells `rm`), root-escalation tokens (`sudo`, `pkexec`, `su`,
  `run_as_root`), destructive command names (`rm`, `rmdir`, `unlink`, `shred`,
  `truncate`, `dd`, `eval`, `mkfs*`), in-process deletion texts (`rmtree`,
  `os.remove`, ...), path tokens (`..` components, globs in a `~`/`$HOME`
  path, `$` hiding the middle, sensitive or outside-$HOME targets, hidden
  folders of $HOME except `.cargo`/`.rustup`/`.cache`/`.local`), `curl`/`wget`
  beside an interpreter, `$`-hidden command words, pipes feeding an
  interpreter, `find -delete`, recursive `chmod`/`chown`, and the git rules.

When the card says `canGrantTurn: true`, the client may answer
`allowed-turn`: the wire approver sets the session's grant flag and returns
`AllowedTurn` for this call. While the flag is active, a covered ask ends in
`Covered` without a wire request. The flag is per session, per turn: cleared
at the start of every turn (serve.rs:4624) and on `approval/revoke`
(serve.rs:1735). An `allowed-turn` answer to a `false` card is rejected.

## Important types and functions

`crates/dsh-agent/src/approval.rs`:

- `EscalationAsk` (:32) — one ask, shaped as the user should see it.
- `AskOutcome` (:56) — how the ask ended: Allowed, AllowedTurn, Covered, Rejected.
- `Approver` (:77) — the one-method answerer trait (`ask` -> AskOutcome).
- `DenyAllApprover` (:84) — refuses everything; stands in for no terminal.
- `TerminalApprover` (:95) — asks on stderr, reads one stdin line.
- `terminal_available` (:139) — true when stdin and stderr are both terminals.
- `escape_control` (:146) — `\xNN`-escapes C0 controls and DEL.
- `may_grant_turn` / `turn_grant_block` (:189, :202) — the grant rule, with and without reason.
- `turn_grant_scan_block` (:230) — the scan; helpers: `is_destructive_command_name` (:382),
  `command_name_of` (:391), `FORBIDDEN_TEXTS` (:401), `is_interpreter` (:413),
  `is_assignment_word` (:420), `is_recursive_flag` (:433), `split_pipe_segments` (:448),
  `git_segment_block` (:485), `scan_path_token` (:571), `flatten_shell_metachars` (:635),
  `adjacent_quotes_block` (:652), `bare_interpreter_token` (:683),
  `split_shell_tokens` (:692), `expand_home_in_token` (:718), `is_harmless_dev_path` (:729).

`crates/dsh-guard/src/lib.rs`:

- `Request` (:42) — one approval request, resolved by the caller.
- `Verdict` (:62) — `Allow { rule }` / `Defer { rule }`, plus `decision` (:69)
  mapping to `allowed-once` / `no-decision`.
- `DEFER_NO_ARGUMENTS` (:38) — the rule id for missing/unparseable arguments.
- `target_paths_of` (:98) — the paths a file tool's arguments name.
- `judge` (:121) — the decision function; `escalation_mode` re-exported (:200).

`crates/dsh-guard/src/rules.rs` (the rule tables and helpers):

- Lists (:50-75): `ALWAYS_USER_TOOLS`, `ALLOW_ONCE_TOOLS`,
  `USER_ESCALATION_MODE`, `SENSITIVE_HOME_DIRS` (`.ssh`, `.gnupg`,
  `.config/gh`, `.local/share/keyrings`), `PATH_TOOLS`.
- `dangerous_bash_rule` (:87) — the bash rules, in match order.
- `resolve_path` (:258), `is_inside_home` (:279), `is_outside_home` (:288) —
  path containment against $HOME; `..` cannot smuggle a target past them.
- `is_sensitive_path` (:298) / `sensitive_basename` (:80) — sensitive $HOME
  directories and basenames (`.env*`, `*.pem`, `*key*`, `*credential*`).
- `command_touches_sensitive_path` (:351), `segments` (:373),
  `patch_file_paths` (:327).
- `judge_bash_escalation` (:398) with `judge_cwd_target` (:467),
  `judge_path_value` (:493), `is_path_like_token` (:533).
- The tokenizer: `tokenize_shell_command` (:626), `read_shell_word` (:684),
  `read_shell_quoted` (:734), `expand_shell_word` (:555), `Token` (:391).
- `match_rm_recursive_force` (:787), `match_recursive_chmod_chown_outside_home` (:828).

`crates/dsh-guard/src/posix_path.rs` — `normalize`, `join`, `resolve`,
`basename`: POSIX path math matching Node's `path.posix`, verified against
node v24.24.0. `fast/` — `judge_fast` (fast/judge.rs:85): the same decisions
built for the hot path, gated by a zero-mismatch difftest against the literal
judge and the JS oracle (bin/difftest.rs). `wasm.rs` — the C ABI, compiled
only for the wasm32 target, so the host build stays pure Rust.

## One real example, start to end

The model calls `bash` with `sandbox_permissions: "danger-full-access"` and
`justification: "need to remove the build directory"`, command
`rm -rf /tmp/build`.

1. `escalation::resolve`: `danger-full-access` is wider than `workspace-write`
   → `Widen`. The reason string is built: `escalate sandbox to
   danger-full-access: need to remove the build directory`.
2. The `Request` is built; the judge parses the mode back out of the reason.
3. `judge` step 1b: `dangerous_bash_rule` runs first. `match_rm_recursive_force`
   finds the `rm` token with both `-r` and `-f` → `Defer { rule:
   "defer.bash.rm-recursive-force" }`. The command never reaches the escalation
   branch: dangerous commands are caught before it.
4. `local_tools.rs` builds the `EscalationAsk` with target = the command text
   and rule = `defer.bash.rm-recursive-force`.
5. A live run with a terminal picks `TerminalApprover`. stderr gets:

   ```
   [sandbox] bash escalation request
   tool: bash
   command: rm -rf /tmp/build
   mode: danger-full-access
   justification: need to remove the build directory
   judge rule: defer.bash.rm-recursive-force
   approve? [y/N]
   ```

6. The user types `yes` → `AskOutcome::Allowed`. The call runs with
   `escalated = true` (bash drops the sandbox profile for it).
7. The session log gets `approval/asked` then `approval/decided`: outcome
   `allowed-once`, decidedBy `user`, the same id.

Now the same call with no terminal (stdin is not a tty): `LocalTools::new`
picks `DenyAllApprover` with `reaches_user = false`. `ask` returns `Rejected`
without printing anything. The model gets the unavailable text, and the record
says `unavailable` / `no-terminal`. The ask failed closed.

## Decisions the comments explain

- **Fail closed everywhere.** The module doc and `DenyAllApprover`: "a missing
  or unanswerable channel is never a grant". EOF, a read error, an unknown
  wire outcome — all deny.
- **Escape what the model writes.** approval.rs:105: a model-written string
  must not be able to drive the terminal, so control characters become `\xNN`.
- **One-method trait on purpose.** approval.rs:21: so the tests can script
  answers; who decided rides the `ApprovalRecord`, not the trait.
- **The grant scan reuses the guard's API.** approval.rs:166: the lists live
  in one place and the guard's verdicts stay untouched; what the guard does
  not carry is mirrored here. "When anything is in doubt the ask goes to the
  user, as today."
- **Recursive `chmod`/`chown` is refused whatever the target** in the grant
  scan (approval.rs:363), because the guard only refuses the ones outside
  $HOME.
- **A port stays a port.** lib.rs:1: same order, same rule strings as the JS
  judge; one documented divergence — literal `null` arguments defer here
  instead of throwing in JS.
- **Path normalization is load-bearing.** rules.rs:253: `.` and `..` resolve
  like Node's `path.resolve`, so a `..` segment cannot smuggle a target
  outside $HOME; relative paths resolve to None (unresolvable without a cwd).
- **Explicit JS character classes.** rules.rs:27: Rust's `\s`/`\w`/`\d` differ
  from JavaScript's, so every pattern uses byte-identical classes.
- **The fast judge must not drift.** fast/mod.rs: the literal judge stays the
  reference; difftest requires zero mismatches over the corpora before it ships.
- **The grant is per session, per turn.** serve.rs:5132: cleared at the start
  of every turn, dropped on `approval/revoke`, never reaching another session
  or turn.
- **The git rules read subcommands in context.** approval.rs:491: flags that
  carry their own value (`-C`, `-c`, `--git-dir`, `--work-tree`) swallow the
  token behind them, so `git -C ~/x push -f` still reads `push`.

## What can go wrong, and what the code does then

- **The command does not parse** (`$(`, backticks, parentheses, comments,
  heredocs, unbalanced quotes): `defer.bash-unparseable`. The ask goes to the
  user; the turn grant may cover it if the scan is clean.
- **A variable cannot be resolved** (`$MISSING_DIR`, `~user`, bare `$`, or a
  relative path with no base directory): `defer.escalation-target-unknown`.
  Same path: asked, grantable if the scan is clean.
- **No answerer exists**: `DenyAllApprover` refuses; the record says
  `unavailable` / `no-terminal`. Never a grant.
- **stdin closes or fails to read** (EOF, error): `TerminalApprover` denies.
- **The wire answer is an error frame, stdin closed, or an unknown outcome**:
  `JsonRpcApprover` rejects. An `allowed-turn` to a card whose
  `canGrantTurn` is false is also rejected.
- **A dangerous command hides behind an "unparseable" defer**: the grant scan
  runs the guard's rules over the raw text, a flattened copy and the tokens —
  `r""m`, `(`rm -rf /`)`, `curl u > a.sh; sh a.sh` and the rest are refused as
  not coverable, and the ask stays with the user.
- **Arguments are literally `null`**: `defer.arguments-unresolvable` (the
  documented divergence from the JS judge, which throws).
- **The grant outlives its turn**: it cannot — the flag is cleared at every
  turn start and by `approval/revoke`.
- **The fast judge disagrees with the literal one**: difftest (bin/difftest.rs)
  runs both plus the JS oracle and exits 1 on any mismatch; that gate is what
  keeps the two in line.
