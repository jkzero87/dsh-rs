#!/usr/bin/env node
// piece 4 step C, step 2: per-spawn cost of the linux-scope containment.
// Read-only on user files: spawns rg (--version) and one real grep from
// scratch/piece4/rg_replay.csv row 1; rg only reads.
// Variants (30 measured rounds each, after 3 warmup rounds; variants are
// INTERLEAVED per round — sequential per-cell blocks showed order effects:
// 30 back-to-back scope runs med ~10ms vs ~19ms when interleaved with direct):
//   direct    : node child_process.spawn(RG, argv)
//   scope     : node spawn('systemd-run', dsh scopeArgs flags exactly:
//               --user --scope --quiet --collect --expand-environment=no
//               --unit=dsh-bench-<pid>-<hex> -- RG argv)   [linux-scope.ts:546-564, 693]
//   scope-exec: same as scope but target behind `sh -c 'exec "$@"'` (reference
//               for the exec hop; dsh's real hop is the node runner.js)
// Wall ms = performance.now() at spawn call -> child 'exit' event.
// Validation: a sample counts only if exit==0 AND stdout contains the payload
// marker; otherwise the attempt is retried with a fresh unit name (up to 5
// attempts). Retries are reported per cell — the first scope launch after a
// burst of direct spawns intermittently exits 1 while the manager still starts
// the scope (journalctl --user shows "Started dsh-bench-*.scope"); retries
// keep the sample set clean without hiding the observation.
// Output: scratch/piece4/scope_bench.csv
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { writeFileSync } from 'node:fs'

const RG = '/home/jkzero/Applications/DeepSeek-Harness/resources/app.asar.unpacked/dsh/node_modules/@vscode/ripgrep-linux-x64/bin/rg'
const RUNS = 30
const WARMUPS = 3
const MAX_ATTEMPTS = 5

// The desktop session's user bus; this shell has neither variable set.
// SYSTEMD_LOG_TARGET=null mirrors quietSystemdEnvironment() (linux-scope.ts:75-77),
// which dsh also sets for its systemd-run children.
const BUS_ENV = {
  ...process.env,
  XDG_RUNTIME_DIR: '/run/user/1000',
  DBUS_SESSION_BUS_ADDRESS: 'unix:path=/run/user/1000/bus',
  SYSTEMD_LOG_TARGET: 'null',
}

const PAYLOADS = {
  version: {
    argv: ['--version'],
    cwd: '/home/jkzero/dsh-rs',
    marker: 'ripgrep',
  },
  // rg_replay.csv row 1 (call ZNU7FfwSzDzWlSyAR5kCH4ANaVXQqQ37):
  // --json --regexp=<pattern> -- <path>, no --glob (include empty)
  realgrep: {
    argv: [
      '--no-config', '--json',
      '--regexp=f9dd86c0|68a7|sha256|SHA-256|4800512|4,800,512|hash',
      '--', '/home/jkzero/dsh-scratch/nfsu2_docs',
    ],
    cwd: '/home/jkzero/dsh-scratch',
    marker: '"type"',
  },
}

function makeScopeArgs(argv) {
  // Faithful to scopeArgs() linux-scope.ts:546-564 with literalArgv
  // ['--expand-environment=no'] (accepted: systemd 259.9 >= 254).
  const unitBase = `dsh-bench-${process.pid}-${randomBytes(6).toString('hex')}`
  return ['--user', '--scope', '--quiet', '--collect', '--expand-environment=no', `--unit=${unitBase}`, '--', ...argv]
}

// Returns { ms, attempts } or throws after MAX_ATTEMPTS failed attempts.
function runValidated(command, makeArgs, cwd, marker) {
  return new Promise((resolveResult, rejectError) => {
    let attempt = 0
    const tryOnce = () => {
      attempt += 1
      const args = makeArgs()
      const started = performance.now()
      // detached:true matches dsh's systemd-run launch (linux-scope.ts:702)
      const child = spawn(command, args, { cwd, env: BUS_ENV, stdio: ['ignore', 'pipe', 'pipe'], detached: command === 'systemd-run' })
      let out = ''
      let err = ''
      child.stdout.on('data', (d) => { out += d })
      child.stderr.on('data', (d) => { err += d })
      child.once('error', (e) => {
        if (attempt < MAX_ATTEMPTS) return tryOnce()
        rejectError(new Error(`${command} spawn error after ${attempt} attempts: ${e.message}`))
      })
      child.once('exit', (code) => {
        const ms = performance.now() - started
        const ok = code === 0 && out.includes(marker)
        if (ok) return resolveResult({ ms, attempts: attempt })
        const why = code !== 0 ? `exit ${code}${err ? ` err=${JSON.stringify(err.slice(0, 120))}` : ''}` : 'payload marker missing'
        if (attempt < MAX_ATTEMPTS) return tryOnce()
        rejectError(new Error(`${command} failed after ${attempt} attempts: ${why}`))
      })
    }
    tryOnce()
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

const rows = []
for (const [payloadName, payload] of Object.entries(PAYLOADS)) {
  const variants = {
    direct: { command: RG, makeArgs: () => [RG, ...payload.argv] },
    scope: { command: 'systemd-run', makeArgs: () => makeScopeArgs([RG, ...payload.argv]) },
    'scope-exec': {
      command: 'systemd-run',
      makeArgs: () => makeScopeArgs(['/bin/sh', '-c', 'exec "$@"', 'sh', RG, ...payload.argv]),
    },
  }
  // Interleaved: each round runs every variant once, in a fixed order, so all
  // variants see the same system state (sequential blocks showed order effects).
  const samples = { direct: [], scope: [], 'scope-exec': [] }
  const retries = { direct: 0, scope: 0, 'scope-exec': 0 }
  const totalRounds = WARMUPS + RUNS
  for (let round = 0; round < totalRounds; round++) {
    for (const [variantName, { command, makeArgs }] of Object.entries(variants)) {
      const r = await runValidated(command, makeArgs, payload.cwd, payload.marker)
      retries[variantName] += r.attempts - 1
      if (round >= WARMUPS) samples[variantName].push(r.ms)
    }
  }
  for (const variantName of Object.keys(variants)) {
    const s = stats(samples[variantName])
    rows.push({ payload: payloadName, variant: variantName, runs: RUNS, retries: retries[variantName], ...s, raw: samples[variantName].map(v => v.toFixed(2)).join(';') })
    console.error(`${payloadName} ${variantName}: median ${s.median.toFixed(2)} p90 ${s.p90.toFixed(2)} min ${s.min.toFixed(2)} max ${s.max.toFixed(2)} retries ${retries[variantName]}`)
  }
}

const head = 'payload,variant,runs,retries,median_ms,p90_ms,min_ms,max_ms,raw_ms'
const body = rows.map(r => [r.payload, r.variant, r.runs, r.retries, r.median.toFixed(2), r.p90.toFixed(2), r.min.toFixed(2), r.max.toFixed(2), `"${r.raw}"`].join(','))
writeFileSync('scratch/piece4/scope_bench.csv', [head, ...body].join('\n') + '\n')
console.log('wrote scratch/piece4/scope_bench.csv')