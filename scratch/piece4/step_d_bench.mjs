#!/usr/bin/env node
// piece 4 step D: where the ~150 ms per spawn goes.
// Payload: the installed app's rg `--version`
// (app.asar.unpacked/dsh/node_modules/@vscode/ripgrep-linux-x64/bin/rg),
// same as step B/C. Read-only on user files: only spawns rg/systemctl/systemd-run.
//
// Cells (30 measured rounds, 3 warmup rounds, cell order ROTATED each round
// to cancel drift; step C showed order effects):
//   rg-direct       : spawn(RG, ['--version'])                      (step C baseline)
//   electron-floor  : ELECTRON_RUN_AS_NODE=1 <execPath> -e 0        (bare dsh execPath startup)
//   node-floor      : <node-current> -e 0                           (reference; app ships no
//                     separate node: runtime/bin/node is a wrapper that execs the
//                     Electron binary with ELECTRON_RUN_AS_NODE=1)
//   systemctl-simple: systemctl --user show xdg-desktop-portal.service -p ActiveState
//   systemctl-dsh   : same unit, dsh's exact rangeActive properties
//                     (--property=LoadState --property=ActiveState --property=TasksCurrent,
//                      linux-scope.ts:452-458); execFile like querySystemctl (linux-scope.ts:79-94)
//   runner-true     : <execPath> <runner.js> -- /bin/true, DSH_SUBPROCESS_RUNNER set to a
//                     fresh launch-request.json (runner driven standalone; no systemd)
//   runner-rg       : same, target = RG --version
//   scope-rg        : systemd-run dsh scopeArgs flags + RG directly (no runner)
//   full-chain      : systemd-run dsh scopeArgs flags + <execPath> <runner.js> -- RG --version
//                     (the exact dsh launch chain, linux-scope.ts:546-565,693-701)
//
// Runner protocol (faithful to dsh): launch-request dir via mkdtemp + JSON
// {cwd, env} 0600 (createLinuxLaunchFiles, runner-protocol.ts:105-119), consumed
// by the runner (consumeLinuxLaunchRequest, runner-protocol.ts:140-151); env has
// DSH_SUBPROCESS_RUNNER=<requestPath> (runner-launch.ts:68-86) and
// SYSTEMD_LOG_TARGET=null. Runner execve's the target (spawn-runner.ts:133-200),
// so it does not stay alive as parent.
//
// Wall ms = performance.now() at spawn -> child 'exit' (execFile callback for
// systemctl). Validation: exit 0 + stdout marker where applicable; retries up to
// 5 with fresh unit name (step C methodology).
// Output: scratch/piece4/step_d_spawn.csv
import { spawn, execFile } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { writeFileSync, mkdtempSync, rmSync } from 'node:fs'
import { join } from 'node:path'

const RG = '/home/jkzero/Applications/DeepSeek-Harness/resources/app.asar.unpacked/dsh/node_modules/@vscode/ripgrep-linux-x64/bin/rg'
const EXEC = '/home/jkzero/Applications/DeepSeek-Harness/deepseek-harness'
const RUNNER = '/home/jkzero/Applications/DeepSeek-Harness/resources/app.asar/dsh/node_modules/@deepseek-ai/dsh-subprocess-local/lib/runner.js'
const NODE_CURRENT = '/home/jkzero/.local/node-current/bin/node'
const UNIT = 'xdg-desktop-portal.service'
const RUNS = 30
const WARMUPS = 3
const MAX_ATTEMPTS = 5
const LAUNCH_TMP = '/home/jkzero/dsh-rs/scratch/piece4/launch-tmp'

// Same bus env as step C (this shell has neither variable set; AGENTS.md rule 7).
const BUS_ENV = {
  PATH: '/usr/bin:/bin', HOME: '/home/jkzero', LANG: 'C.UTF-8',
  XDG_RUNTIME_DIR: '/run/user/1000',
  DBUS_SESSION_BUS_ADDRESS: 'unix:path=/run/user/1000/bus',
  SYSTEMD_LOG_TARGET: 'null',
}

function makeScopeArgs(argv) {
  // scopeArgs() linux-scope.ts:546-565 with literalArgv ['--expand-environment=no']
  const unitBase = `dsh-stepd-${process.pid}-${randomBytes(6).toString('hex')}`
  return ['--user', '--scope', '--quiet', '--collect', '--expand-environment=no', `--unit=${unitBase}`, '--', ...argv]
}

function makeRunnerRequest() {
  const dir = mkdtempSync(join(LAUNCH_TMP, 'dsh-subprocess-launch-'))
  const req = join(dir, 'launch-request.json')
  writeFileSync(req, JSON.stringify({
    cwd: '/home/jkzero/dsh-rs',
    env: { PATH: '/usr/bin:/bin', HOME: '/home/jkzero', LANG: 'C.UTF-8' },
  }), { flag: 'wx', mode: 0o600 })
  return { dir, req }
}

// Each cell: { command, args(), env, marker (null = exit-code-only), detached }
function cellSpec(name) {
  switch (name) {
    case 'rg-direct':
      return { command: RG, args: () => [RG, '--version'], env: BUS_ENV, marker: 'ripgrep', detached: false }
    case 'electron-floor':
      return { command: EXEC, args: () => ['-e', '0'], env: { ...BUS_ENV, ELECTRON_RUN_AS_NODE: '1' }, marker: null, detached: false }
    case 'node-floor':
      return { command: NODE_CURRENT, args: () => ['-e', '0'], env: BUS_ENV, marker: null, detached: false }
    case 'systemctl-simple':
      return { command: 'systemctl', execFile: true, args: () => ['--user', 'show', UNIT, '-p', 'ActiveState'], env: BUS_ENV, marker: 'ActiveState=', detached: false }
    case 'systemctl-dsh':
      return { command: 'systemctl', execFile: true, args: () => ['--user', 'show', UNIT, '--property=LoadState', '--property=ActiveState', '--property=TasksCurrent'], env: BUS_ENV, marker: 'ActiveState=', detached: false }
    case 'runner-true': {
      const { dir, req } = makeRunnerRequest()
      return {
        command: EXEC, args: () => [RUNNER, '--', '/bin/true'],
        env: { ...BUS_ENV, ELECTRON_RUN_AS_NODE: '1', DSH_SUBPROCESS_RUNNER: req },
        marker: null, detached: false, cleanup: dir,
      }
    }
    case 'runner-rg': {
      const { dir, req } = makeRunnerRequest()
      return {
        command: EXEC, args: () => [RUNNER, '--', RG, '--version'],
        env: { ...BUS_ENV, ELECTRON_RUN_AS_NODE: '1', DSH_SUBPROCESS_RUNNER: req },
        marker: 'ripgrep', detached: false, cleanup: dir,
      }
    }
    case 'scope-rg':
      return { command: 'systemd-run', args: () => makeScopeArgs([RG, '--version']), env: BUS_ENV, marker: 'ripgrep', detached: true }
    case 'full-chain': {
      const { dir, req } = makeRunnerRequest()
      return {
        command: 'systemd-run', args: () => makeScopeArgs([EXEC, RUNNER, '--', RG, '--version']),
        env: { ...BUS_ENV, ELECTRON_RUN_AS_NODE: '1', DSH_SUBPROCESS_RUNNER: req },
        marker: 'ripgrep', detached: true, cleanup: dir,
      }
    }
    default: throw new Error(`unknown cell ${name}`)
  }
}

const CELLS = ['rg-direct', 'electron-floor', 'node-floor', 'systemctl-simple', 'systemctl-dsh',
  'runner-true', 'runner-rg', 'scope-rg', 'full-chain']

function runOnce(name) {
  return new Promise((resolveResult, rejectError) => {
    const spec = cellSpec(name)
    const started = performance.now()
    const finish = (error, ms, code, out, err) => {
      if (spec.cleanup) rmSync(spec.cleanup, { recursive: true, force: true })
      if (error) return rejectError(error)
      const ok = code === 0 && (spec.marker === null || out.includes(spec.marker))
      if (ok) return resolveResult({ ms, code, out })
      rejectError(new Error(`exit ${code}${err ? ` err=${JSON.stringify(err.slice(0, 120))}` : ''}${spec.marker && !out.includes(spec.marker) ? ' marker missing' : ''}`))
    }
    if (spec.execFile) {
      execFile(spec.command, spec.args(), { env: spec.env, timeout: 5000, encoding: 'utf8' },
        (error, stdout, stderr) => {
          const code = error === null ? 0 : (error.code ?? 1)
          finish(error !== null && error.code === undefined ? error : null,
            performance.now() - started, code, stdout ?? '', stderr ?? '')
        })
      return
    }
    const child = spawn(spec.command, spec.args(), { env: spec.env, stdio: ['ignore', 'pipe', 'pipe'], detached: spec.detached })
    let out = ''
    let err = ''
    child.stdout.on('data', d => { out += d })
    child.stderr.on('data', d => { err += d })
    child.once('error', e => finish(e, 0, -1, '', ''))
    child.once('exit', code => finish(null, performance.now() - started, code ?? -1, out, err))
  })
}

function stats(samples) {
  const sorted = [...samples].sort((a, b) => a - b)
  return {
    median: sorted[Math.floor(sorted.length / 2)],
    p90: sorted[Math.ceil(0.9 * sorted.length) - 1],
    min: sorted[0],
    max: sorted[sorted.length - 1],
  }
}

const samples = Object.fromEntries(CELLS.map(c => [c, []]))
const retries = Object.fromEntries(CELLS.map(c => [c, 0]))
const totalRounds = WARMUPS + RUNS
for (let round = 0; round < totalRounds; round++) {
  // rotate cell order each round
  const order = CELLS.map((_, i) => CELLS[(i + round) % CELLS.length])
  for (const name of order) {
    let r
    try {
      r = await runOnce(name)
    } catch (e) {
      // retry with fresh unit/launch dir, step C methodology
      let ok = false
      for (let attempt = 2; attempt <= MAX_ATTEMPTS; attempt++) {
        retries[name] += 1
        try { r = await runOnce(name); ok = true; break } catch { /* next attempt */ }
      }
      if (!ok) { console.error(`ROUND ${round} ${name}: FAILED after ${MAX_ATTEMPTS} attempts`); process.exit(1) }
      void ok
    }
    if (round >= WARMUPS) samples[name].push(r.ms)
  }
  if (round % 5 === 0) console.error(`round ${round}/${totalRounds} done`)
}

const rows = CELLS.map(name => {
  const s = stats(samples[name])
  return { cell: name, runs: RUNS, retries: retries[name], ...s, raw: samples[name].map(v => v.toFixed(2)).join(';') }
})
const head = 'cell,runs,retries,median_ms,p90_ms,min_ms,max_ms,raw_ms'
const body = rows.map(r => [r.cell, r.runs, r.retries, r.median.toFixed(2), r.p90.toFixed(2), r.min.toFixed(2), r.max.toFixed(2), `"${r.raw}"`].join(','))
writeFileSync('/home/jkzero/dsh-rs/scratch/piece4/step_d_spawn.csv', [head, ...body].join('\n') + '\n')
for (const r of rows) console.error(`${r.cell}: median ${r.median.toFixed(2)} p90 ${r.p90.toFixed(2)} min ${r.min.toFixed(2)} max ${r.max.toFixed(2)} retries ${r.retries}`)
console.log('wrote scratch/piece4/step_d_spawn.csv')
