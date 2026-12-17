#!/usr/bin/env node
// piece 4 step B, step 2: replay grep/glob calls with the installed app's rg.
// Rebuilds the exact argv buildGrepCommand (grep.ts:121) and buildGlobCommand
// (glob.ts:102) produce, plus the '--no-config' that spawnRipgrep prepends
// (packages/util/ripgrep/src/index.ts:38-41). Runs the installed app's rg
// binary directly (no sandbox: step 1 showed the search spawn is unconfined),
// 3 runs per call, keeps the median wall ms.
// Read-only on user files: only spawns rg, which reads.
// Output: scratch/piece4/rg_replay.csv
import { readFileSync, writeFileSync, statSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { spawnSync } from 'node:child_process'

const RG = '/home/jkzero/Applications/DeepSeek-Harness/resources/app.asar.unpacked/dsh/node_modules/@vscode/ripgrep-linux-x64/bin/rg'
const RUNS = 3
const RUN_TIMEOUT_MS = 120_000
const GLOB_VCS_EXCLUDES = ['.git', '.svn', '.hg', '.bzr', '.jj', '.sl']

// --- argv builders, faithful ports of the dsh source ---
function buildGrepCommand(input) {
  const parts = ['--json', `--regexp=${input.pattern}`]
  if (input.include !== undefined) parts.push(`--glob=${input.include}`)
  if (input.path !== undefined) parts.push('--', input.path)
  return parts
}

function buildGlobCommand(input) {
  const directories = input.pattern.split('/').slice(0, -1)
  const pruning = []
  if (input.path === undefined && directories.length > 0
    && directories.every(part => /^[\w .-]+$/.test(part) && part !== '.' && part !== '..' && !GLOB_VCS_EXCLUDES.includes(part))) {
    const directoryGlob = `--glob={${[...new Set(directories)].join(',')}}/`
    if (directoryGlob.length + '--glob=!**'.length + 2 <= 8 * 1024) {
      pruning.push('--glob=!**', directoryGlob)
    }
  }
  const parts = [
    '--files',
    ...pruning,
    `--glob=${input.pattern}`,
    '--sort=modified',
    '--no-ignore',
    '--hidden',
    ...GLOB_VCS_EXCLUDES.flatMap(name => [
      `--glob=!**/${name}`,
      `--glob=!**/${name}/**`,
    ]),
  ]
  if (input.path !== undefined) parts.push('--', input.path)
  return parts
}

function median3(xs) {
  const s = [...xs].sort((a, b) => a - b)
  return s[Math.floor(s.length / 2)]
}

const rows = readFileSync('scratch/piece4/calls.jsonl', 'utf8')
  .split('\n').filter(Boolean).map(l => JSON.parse(l))
  .filter(r => r.tool === 'grep' || r.tool === 'glob')

const out = []
const slowGlobs = []
let skippedMissing = 0
for (const r of rows) {
  const args = r.args ?? {}
  // search root: args.path when given (relative resolves against session cwd), else the cwd
  const searchPath = args.path !== undefined ? resolve(r.cwd, args.path) : r.cwd
  let exists = false
  try { statSync(searchPath); exists = true } catch { exists = false }
  if (!exists) { skippedMissing++; continue }

  const input = r.tool === 'grep'
    ? { pattern: args.pattern, ...(args.path !== undefined ? { path: args.path } : {}), ...(args.include !== undefined && args.include !== '' ? { include: args.include } : {}) }
    : { pattern: args.pattern, ...(args.path !== undefined ? { path: args.path } : {}) }
  const argv = r.tool === 'grep' ? buildGrepCommand(input) : buildGlobCommand(input)
  const full = [RG, '--no-config', ...argv]

  const times = []
  let stdoutBytes = 0
  let outLines = 0
  let timeout = false
  let lastStatus = null
  for (let i = 0; i < RUNS; i++) {
    const t0 = process.hrtime.bigint()
    const res = spawnSync(RG, ['--no-config', ...argv], {
      cwd: r.cwd, encoding: 'buffer', timeout: RUN_TIMEOUT_MS, maxBuffer: 512 * 1024 * 1024,
    })
    const dt = Number(process.hrtime.bigint() - t0) / 1e6
    times.push(dt)
    lastStatus = res.status
    if (res.error) { timeout = res.error.code === 'ETIMEDOUT'; }
    if (res.stdout) {
      stdoutBytes = res.stdout.length
      outLines = res.stdout.length === 0 ? 0 : res.stdout.toString('utf8').split('\n').filter(l => l.length > 0).length
    }
  }
  const directMs = median3(times)
  out.push({
    tool: r.tool, call_id: r.call_id, logged_ms: r.logged_ms,
    rg_direct_ms: Math.round(directMs * 100) / 100,
    rg_bwrap_ms: '', // step 1: the search spawn is unconfined (no bwrap), column empty
    files_or_lines: outLines,
    // extra diagnostics (not part of the required columns)
    _search_path: searchPath,
    _times: times.map(t => Math.round(t * 100) / 100),
    _status: lastStatus,
    _timeout: timeout,
    _pattern: args.pattern, _path: args.path ?? null, _include: args.include ?? null,
    _out_bytes: stdoutBytes,
  })
  if (r.tool === 'glob') {
    slowGlobs.push({
      call_id: r.call_id, logged_ms: r.logged_ms, direct_ms: Math.round(directMs),
      pattern: args.pattern, path: args.path ?? '(session cwd)', cwd: r.cwd,
      files_found: outLines,
      walked_node_modules: outLines > 0 && false, // filled below from last stdout? re-check cheaply
    })
  }
}

// For the 5 slowest globs, re-run once capturing stdout to check node_modules/target walking.
slowGlobs.sort((a, b) => b.logged_ms - a.logged_ms)
const top5 = slowGlobs.slice(0, 5)
for (const g of top5) {
  const row = out.find(o => o.call_id === g.call_id)
  const input = { pattern: row._pattern, ...(row._path !== null ? { path: row._path } : {}) }
  const argv = buildGlobCommand(input)
  const res = spawnSync(RG, ['--no-config', ...argv], { cwd: rows.find(r => r.call_id === g.call_id).cwd, encoding: 'buffer', maxBuffer: 512 * 1024 * 1024, timeout: RUN_TIMEOUT_MS })
  const text = res.stdout ? res.stdout.toString('utf8') : ''
  const lines = text.split('\n').filter(l => l.length > 0)
  g.files_found = lines.length
  g.walked_node_modules = lines.some(l => l.includes('node_modules'))
  g.walked_target = lines.some(l => /(^|\/)target\//.test(l))
  g.result_has_node_modules_or_target = g.walked_node_modules || g.walked_target
}

// CSV with the required columns first, diagnostics after
const header = 'tool,call_id,logged_ms,rg_direct_ms,rg_bwrap_ms,files_or_lines,_search_path,_pattern,_path,_include,_times,_status,_timeout'
const csv = [header, ...out.map(o => [
  o.tool, o.call_id, o.logged_ms, o.rg_direct_ms, o.rg_bwrap_ms, o.files_or_lines,
  JSON.stringify(o._search_path), JSON.stringify(o._pattern ?? ''), JSON.stringify(o._path ?? ''), JSON.stringify(o._include ?? ''),
  JSON.stringify(o._times), o._status, o._timeout ? 1 : 0,
].join(','))].join('\n')
writeFileSync('scratch/piece4/rg_replay.csv', csv + '\n')
writeFileSync('scratch/piece4/slowest_globs.json', JSON.stringify(top5, null, 2) + '\n')

console.log(`grep/glob rows: ${rows.length}, replayed: ${out.length}, skipped (search path missing): ${skippedMissing}`)
console.log(`timeouts: ${out.filter(o => o._timeout).length}, nonzero exit: ${out.filter(o => o._status !== 0).length}`)
for (const g of top5) {
  console.log(`slowest glob ${g.call_id}: logged ${g.logged_ms}ms direct ${g.direct_ms}ms pattern=${JSON.stringify(g.pattern)} path=${g.path} files_found=${g.files_found} node_modules=${g.walked_node_modules} target=${g.walked_target}`)
}