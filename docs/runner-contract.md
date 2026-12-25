# Linux subprocess runner contract (piece 4b)

Verified against the JS implementation at `/home/jkzero/deepseek-harness`,
package `packages/subprocess/subprocess-local` (all `src/*.ts` line numbers below;
built entry `lib/runner.js` bundles the same code). The Rust runner (dsh-rs piece
4b) must reproduce this contract byte-for-byte where marked "must match".

## 1. Invocation

Parent (`linux-scope.ts`) launches the runner inside a systemd user scope:

```
systemd-run --user --scope --quiet --collect [--expand-environment=no] \
  --unit=dsh-subprocess-<pid>-<rand> -- \
  <process.execPath> <runner entry> -- <target argv...>
```

- `scopeArgs`: `src/linux-scope.ts:546-564` (`--user --scope --quiet --collect`,
  literal-argv option, `--unit=`, first `--`, runner invocation, second `--`,
  target argv).
- Runner invocation in built form: `[process.execPath, <resolved>
  '@deepseek-ai/dsh-subprocess-local/runner']` = `lib/runner.js`
  (`src/runner-launch.ts:29-42`, `package.json` exports `./runner`).
- The runner env carries the locator, never in argv:
  `DSH_SUBPROCESS_RUNNER=<absolute path ending in launch-request.json>` plus
  `SYSTEMD_LOG_TARGET=null`; all `NODE_*`/`TSX_*` vars are stripped
  (`src/runner-launch.ts:23`, `:68-86`; const at `:14`).
- Standalone (harness) command, verified on this machine with node v24.24.0:

```
DSH_SUBPROCESS_RUNNER=<locator> node \
  /home/jkzero/deepseek-harness/packages/subprocess/subprocess-local/lib/runner.js \
  -- <target argv...>
```

### Runner entry and argv layout

- Entry (`lib/runner.js:430-434`, source `src/bin.ts:18-25`): if
  `import.meta.main`, read selector from env; **no selector → exit code 127,
  no output, no startup-error file** (`src/bin.ts:20-22`).
- `runSpawnRunner` (`src/spawn-runner.ts:463-476`):
  1. deletes `DSH_SUBPROCESS_RUNNER` from its own env (`:469`);
  2. parses target argv: **must be exactly `['--', ...target]`, `--` at
     argv[0] of the runner args, at least one target entry after it**
     (`parseRunnerTargetArgv`, `src/runner-launch.ts:104-109`); failure →
     startup-error `Error: subprocess runner requires target argv after a
     private -- delimiter`, exit 127.
  3. non-`'windows'` selector = Linux locator → `runLinux`.

### Locator validation

- `linuxLaunchFilesFromLocator` (`src/runner-protocol.ts:127-133`): locator must
  be **absolute** and `basename === 'launch-request.json'`; otherwise throws
  `Error: subprocess runner received an invalid Linux launch-request locator`.
- If locator is invalid, `reportSpawnRunnerFailure` tries to derive the error
  path from it again, throws inside the catch, swallows it, and exits **127
  with no startup-error.json and the request file untouched**
  (`src/spawn-runner.ts:499-507`).

## 2. Request file

Created by the parent with `createLinuxLaunchFiles` (`src/runner-protocol.ts:105-120`):
`mkdtempSync(<tmpdir>/dsh-subprocess-launch-)`, dir chmod `0700`, request
written `JSON.stringify(request)` with `flag:'wx'`, `mode 0600`
(`:113-114`). `startupErrorPath` = sibling `startup-error.json` (`:110`).

Schema (`LinuxLaunchRequest`, `src/runner-protocol.ts:17-23`), validated
strictly by `consumeLinuxLaunchRequest` (`:140-152`):

| field | type | rule |
|---|---|---|
| `cwd` | string | required, any string |
| `env` | Record<string,string> | required, every value a string (`:73-75`) |
| `pipeFds` | number[] | optional; every entry ∈ {0,1,2} (`:154-156`) |
| `control` | `'pipe'` | optional; only the literal string `'pipe'` |

Any other key present → invalid. **Exact key set** check: required ∪ optional
only (`hasExactKeys`, `:67-71`, applied at `:144`).

Consumption order (`:141-143`): **read → unlink → JSON.parse → validate**.
Consequences (must match):

- read failure (missing file): request NOT consumed; error serialized from the
  fs exception.
- malformed JSON or schema violation: request IS consumed (unlink precedes
  parse/validate); startup-error written.

Parent-side request content (`src/linux-scope.ts:684-688`): `cwd`, full
validated target env, `pipeFds` = the fds among 0,1,2 whose stdio is `'pipe'`,
`control` only when `spec.stdio.control` is set. `SUBPROCESS_CONTROL_FD = 7`
(`packages/subprocess/subprocess/src/control.ts:7`).

## 3. Runner side effects (Linux path, `runLinux`, `src/spawn-runner.ts:176-201`)

1. Consume request (§2). Failure → write startup-error (§4), exit 127 (`:184-190`).
2. `chdir(request.cwd)` (`:192`). Failure → startup-error via `asSpawnError`
   (see §4 note: chdir errors are reshaped into `spawn <program> <CODE>`),
   exit 127 (`:194-200`).
3. `execLinuxTarget({...request, cwd: process.cwd()}, targetArgv, ...)` (`:193`):
   - program = argv[0]. Contains `/` → direct `execLinuxFile(program, argv)`
     (`:152-153`).
   - else PATH search: `request.env.PATH ?? '/usr/bin:/bin'` split on `:`
     (`:154-156`); absolute entry used as-is, **relative entry joined to the
     (already chdir'd) cwd** with exactly one `/` inserted (`:157-159`);
     candidate = `root/program` with duplicate-slash guard (`:160`).
   - per candidate: `execLinuxFile`; on `EACCES` remember first failure and
     continue (`:165-168`); on `ENOENT`/`ENOTDIR` continue (`:169`); **any
     other error code stops the search immediately** (`:170`).
   - after all entries: throw remembered EACCES if any, else `linuxPathNotFoundError`
     (`:173`; constructor at `:123-131`: message `spawn <program> ENOENT`,
     code ENOENT, syscall `spawn <program>`, path program).
4. `execLinuxFile` (`:133-145`): `execve(file, argv, request.env, control, pipeFds)`;
   on `ENOEXEC` retry `/bin/sh` with argv `['/bin/sh', file, ...argv.slice(1)]`
   (`:142-143`). Any other error propagates.
5. `execve` wrapper (`src/linux-execve.ts:63-90`), via koffi libc bindings:
   - descriptors = [0,1,2] plus **fd 7** (`SUBPROCESS_CONTROL_FD`) when
     `control === 'pipe'` (`:64-66`, constant `src/spawn-runner.ts` import from
     `@deepseek-ai/dsh-subprocess/control`).
   - for each: `fcntl F_GETFD`; if `FD_CLOEXEC` set, clear it via `F_SETFD`
     (`:67-74`).
   - for each `pipeFds` entry only: `F_GETFL`; clear `O_NONBLOCK` (0x800) via
     `F_SETFL` if set (`:77-83`). Never touch fds outside pipeFds for file
     status flags (shared open file descriptions, comment `:75-76`).
   - `execve(file, [...argv, null], [...env entries as "K=V", null])` — the
     target environment is **exactly `request.env`**, nothing inherited
     (`:84-88`).
   - if execve returns, throw `systemError(errno, 'execve', file)` (`:89`).

### Error text from the execve wrapper (`src/linux-execve.ts:36-47`)

`systemError` builds `new Error("<CODE>: <libuv strerror>, <syscall> '<path>'")`
with `code`, `errno` (negative), `syscall`, optional `path`. Example:
`ENOENT: no such file or directory, execve '/nope'`.

### Signal dispositions at execve (Rust-only rule, deliberate difference)

The Rust runner sets SIGPIPE (13) and SIGXFSZ (25) to `SIG_DFL` immediately
before `execve` (`crates/dsh-runner/src/io.rs`, `execve_prepared`; test
`crates/dsh-runner/tests/signals.rs`). An ignored disposition survives
`execve`: the Rust runtime starts every program with SIGPIPE ignored, and
SIGXFSZ can arrive ignored from the runner's parent. Without the reset every
command the runner starts would inherit both ignored, and an early-closing
pipeline would print "Broken pipe" instead of seeing EPIPE.

This differs on purpose from the rc.3 JS runner (dsh-desktop-linux
v0.3.0-rc.3-linux-port.2), which changes nothing: measured 2026-12-25, the
JS runner's target reports `SigIgn 0x1001000` on this machine (Node ignores
SIGPIPE from startup; the shell chain ignores SIGXFSZ), while the Rust
runner's target reports `0x0` from both a normal and an ignored-signals
parent. The JS behaviour is a Node-runtime artefact, not part of the
contract; the Rust runner makes the target's disposition explicit.

## 4. Failure output: startup-error.json

Written by `writeLinuxStartupError` (`src/runner-protocol.ts:163-165`):
`flag:'wx'`, `mode 0600`, content `JSON.stringify({type:'error', error})`.
Parent reads it in `LinuxScopeStartup.resolveOutcome` (`src/linux-scope.ts:271-281`)
and rethrows the deserialized error; a still-present request with no error file
means "scope exited before bootstrap consumed the request"
(`LinuxScopeNotStartedError`, `:274-279`).

Error record shape (`SerializedRunnerError`, `src/runner-protocol.ts:26-32`;
built by `serializeRunnerError`, `:232-242`): keys in this insertion order —
`name`, `message`, then optional `code`, `syscall`, `path` (each included only
when the source error has a string value). `name` = `error.name`, `message` =
`error.message`.

`asSpawnError` (`src/spawn-runner.ts:95-110`) reshapes any coded error before
serialization (`nodeSpawnError`, `:80-93`): **`message` = `spawn <argv[0]>
<CODE>`, `syscall` = `spawn <argv[0]>`, `path` = argv[0]**; uncoded errors pass
through unchanged. This applies to chdir failures, PATH-search failures and
execve failures alike.

Exact expected records (all `{type:'error', error:{...}}`, exit code 127):

| situation | name | message | code | syscall | path | request consumed |
|---|---|---|---|---|---|---|
| invalid locator (not absolute / wrong basename) | — no file written at all; exit 127 (`spawn-runner.ts:499-507`) | | | | | no |
| request file missing | `Error` | `ENOENT: no such file or directory, open '<locator>'` | `ENOENT` | `open` | locator | no |
| malformed JSON | `SyntaxError` | Node's JSON.parse message (runtime-specific text) | — | — | — | yes |
| schema violation (extra/missing key, bad type, bad pipeFds, bad control) | `Error` | `subprocess runner received an invalid Linux launch request` | — | — | — | yes |
| bad argv delimiter (no leading `--`) | `Error` | `subprocess runner requires target argv after a private -- delimiter` | — | — | — | yes |
| chdir failure (e.g. cwd missing) | `Error` | `spawn <program> ENOENT` | `ENOENT` | `spawn <program>` | program | yes |
| bare name not found anywhere in PATH | `Error` | `spawn <program> ENOENT` | `ENOENT` | `spawn <program>` | program | yes |
| absolute path ENOENT | `Error` | `spawn <program> ENOENT` | `ENOENT` | `spawn <program>` | program | yes |
| EACCES (no exec bit; remembered from search, or direct) | `Error` | `spawn <program> EACCES` | `EACCES` | `spawn <program>` | program | yes |
| program is a directory | `Error` | `spawn <program> EACCES` (execve on a dir yields EACCES; as bare name it is remembered and the search continues, then rethrown) | `EACCES` | `spawn <program>` | program | yes |
| PATH entry is a non-directory | skipped: ENOTDIR → continue (`spawn-runner.ts:169`) | | | | | |

Notes:

- The `ENOENT` fs message text (`no such file or directory`) comes from
  Node/libuv `getSystemErrorMessage` (`linux-execve.ts:3,39`); glibc errno
  strings match, but the Rust runner should emit the same fixed strings rather
  than relying on locale.
- Exit code on every failure above: **127** (`spawn-runner.ts:188,199,506`;
  no-selector case `bin.ts:21`).
- Success: execve replaces the process image; exit code is the target's own;
  no startup-error.json; request already consumed.

## 5. Byte-identical vs. allowed differences (Rust vs Node)

Must be byte-identical:

- argv/locator/env input handling and the exact startup-error key order
  `name,message,code,syscall,path` (JSON.stringify preserves insertion order,
  `runner-protocol.ts:235-241`);
- all fixed message strings above (`spawn <program> <CODE>`, the two protocol
  messages, locator message);
- fd flag manipulation results (CLOEXEC cleared on 0,1,2[+7], O_NONBLOCK
  cleared only on pipeFds);
- target environment replacement (only request.env);
- PATH search order, relative-entry joining, error precedence, ENOEXEC→/bin/sh
  fallback;
- exit code 127 on every failure; request-file consumption semantics;
- startup-error.json mode 0600 / flag wx; request dir 0700.

May differ (Node-specific, not part of the contract):

- `SyntaxError` text from `JSON.parse` (V8 message, e.g. position details) —
  only the fact that a startup-error with `name:'SyntaxError'` appears matters;
- runner start-up latency (~110 ms Node/Electron bootstrapping; the Rust
  runner's reason to exist) and internal timing;
- `errno` numeric field is not serialized (`serializeRunnerError` keeps only
  name/message/code/syscall/path), so errno values may differ freely.