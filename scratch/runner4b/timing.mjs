#!/usr/bin/env node
/**
 * dsh-rs piece 4b task 2: runner startup benchmark.
 *
 * Runs `rg --version` as the exec target through each runner, --repeat times,
 * and reports median / p90 wall-clock per runner. This isolates runner startup
 * overhead from the diff.mjs functional matrix (which uses a tiny shell probe).
 *
 * A third "baseline" cell execs rg directly (no runner, no launch-request) so
 * the table can separate what rg itself costs from what each runner adds on top.
 *
 * Writes a Markdown report to stdout and persists timing-results.json next to
 * this script so compare.mjs can fold the numbers into comparison.md.
 *
 * Usage: node scratch/runner4b/timing.mjs [repeat]
 */
import { spawn } from 'node:child_process'
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))
const RG =
  '/usr/share/code/resources/app/node_modules.asar.unpacked/@vscode/ripgrep-universal/bin/linux-x64/rg'
const REPEAT = Number(process.argv[2] ?? 30)
const RUNNERS = [
  ['JS oracle', ['node', '/home/jkzero/deepseek-harness/packages/subprocess/subprocess-local/lib/runner.js']],
  ['Rust runner', [join(HERE, '..', '..', 'target', 'release', 'dsh-runner')]],
]

const baseEnv = {
  PATH: '/usr/bin:/bin',
  HOME: process.env.HOME ?? '/tmp',
  LANG: 'C',
  SYSTEMD_LOG_TARGET: 'null',
}

// Launch a runner with a fresh launch-request and `--` + target argv.
function runViaRunner(runnerCmd) {
  const directory = mkdtempSync(join(tmpdir(), 'dsh-runner4b-timing-'))
  chmodSync(directory, 0o700)
  const requestPath = join(directory, 'launch-request.json')
  writeFileSync(requestPath, JSON.stringify({ cwd: '/tmp', env: { PATH: '/usr/bin:/bin' } }), {
    flag: 'wx',
    mode: 0o600,
  })
  const env = { ...baseEnv, DSH_SUBPROCESS_RUNNER: requestPath }
  const started = performance.now()
  const child = spawn(runnerCmd[0], [...runnerCmd.slice(1), '--', RG, '--version'], {
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  return new Promise((resolve) => {
    let out = ''
    child.stdout.on('data', (d) => { out += d })
    child.on('close', (code) => {
      const elapsed = performance.now() - started
      rmSync(directory, { recursive: true, force: true })
      resolve({ elapsed, code, out })
    })
  })
}

// Baseline: exec rg directly. No runner, no launch-request.
function runDirect() {
  const started = performance.now()
  const child = spawn(RG, ['--version'], { env: baseEnv, stdio: ['ignore', 'pipe', 'pipe'] })
  return new Promise((resolve) => {
    let out = ''
    child.stdout.on('data', (d) => { out += d })
    child.on('close', (code) => {
      const elapsed = performance.now() - started
      resolve({ elapsed, code, out })
    })
  })
}

const median = (a) => { const s = [...a].sort((x, y) => x - y); const m = Math.floor(s.length / 2); return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2 }
const p90 = (a) => { const s = [...a].sort((x, y) => x - y); return s[Math.max(0, Math.ceil(0.9 * s.length) - 1)] }

async function bench(run, repeat) {
  const times = []
  let out = ''
  let code = null
  for (let i = 0; i < repeat; i += 1) {
    const r = await run()
    times.push(r.elapsed)
    out = r.out
    code = r.code
  }
  return { median: median(times), p90: p90(times), min: Math.min(...times), max: Math.max(...times), out, code }
}

const rows = []
for (const [name, cmd] of RUNNERS) {
  const b = await bench(() => runViaRunner(cmd), REPEAT)
  rows.push({ name, kind: 'runner', ...b })
}
const baseline = await bench(runDirect, REPEAT)
rows.push({ name: 'rg --version direct (baseline, no runner)', kind: 'baseline', ...baseline })

const results = { target: RG, repeat: REPEAT, nodeVersion: process.version, rows }
writeFileSync(join(HERE, 'timing-results.json'), JSON.stringify(results, null, 2) + '\n')

const lines = []
lines.push('# dsh-rs piece 4b — runner startup benchmark (`rg --version`)')
lines.push('')
lines.push(`Target: ${RG}`)
lines.push(`Runs per cell: ${REPEAT}. Wall-clock from spawn to process close, ms.`)
lines.push('')
lines.push('| cell | median | p90 | min | max | exit |')
lines.push('| --- | --- | --- | --- | --- | --- |')
for (const r of rows) {
  lines.push(`| ${r.name} | ${r.median.toFixed(2)} | ${r.p90.toFixed(2)} | ${r.min.toFixed(2)} | ${r.max.toFixed(2)} | ${r.code} |`)
}
lines.push('')
lines.push('Runner overhead = runner cell median − baseline median (rg\'s own cost):')
const base = baseline.median
for (const r of rows.filter((x) => x.kind === 'runner')) {
  lines.push(`- ${r.name}: ${(r.median - base).toFixed(2)} ms on top of rg`)
}
lines.push('')
lines.push('Sample target output (last run):')
lines.push('```')
lines.push(rows[rows.length - 1].out.trimEnd())
lines.push('```')

process.stdout.write(lines.join('\n') + '\n')