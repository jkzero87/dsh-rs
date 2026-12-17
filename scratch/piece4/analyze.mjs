#!/usr/bin/env node
// piece 4 step B: tables for the final report.
// Percentile: nearest-rank, rank = ceil(p/100 * n), 1-based (same as step A, dsh-logs main.rs).
import { readFileSync, writeFileSync } from 'node:fs'

function csvRows(path) {
  const lines = readFileSync(path, 'utf8').split(/\r?\n/).filter(l => l.length > 0)
  const head = lines[0].split(',')
  return lines.slice(1).map(line => {
    // fields: plain or JSON-quoted (paths/patterns). Parse with a tiny state machine.
    const f = []
    let cur = ''
    let quoted = false
    for (let i = 0; i < line.length; i++) {
      const c = line[i]
      if (quoted) {
        if (c === '"') {
          if (line[i + 1] === '"') { cur += '"'; i++ } else quoted = false
        } else cur += c
      } else if (c === '"') quoted = true
      else if (c === ',') { f.push(cur); cur = '' }
      else cur += c
    }
    f.push(cur)
    return Object.fromEntries(head.map((h, i) => [h, f[i]]))
  })
}

function percentile(sorted, p) {
  if (sorted.length === 0) return null
  const rank = Math.ceil((p / 100) * sorted.length)
  return sorted[Math.max(0, rank - 1)]
}

function stats(xs) {
  const s = [...xs].sort((a, b) => a - b)
  return { n: s.length, p50: percentile(s, 50), p90: percentile(s, 90), p99: percentile(s, 99), max: s[s.length - 1] }
}

const lines = []
const say = (s = '') => { lines.push(s); console.log(s) }

// --- rg table ---
const rg = csvRows('scratch/piece4/rg_replay.csv')
  .map(r => ({ tool: r.tool, logged: Number(r.logged_ms), direct: Number(r.rg_direct_ms) }))
say('## grep/glob: logged vs direct rg replay (median per call, 3 runs)')
say('')
say('| tool | n | logged p50 | logged p90 | direct p50 | direct p90 | p50 overhead (logged-direct) |')
say('|------|---|-----------|-----------|-----------|-----------|------------------------------|')
for (const tool of ['grep', 'glob']) {
  const rows = rg.filter(r => r.tool === tool)
  const L = stats(rows.map(r => r.logged))
  const D = stats(rows.map(r => r.direct))
  say(`| ${tool} | ${L.n} | ${L.p50} | ${L.p90} | ${D.p50} | ${D.p90} | ${L.p50 - D.p50} |`)
}
say('')

// --- slowest globs ---
const top5 = JSON.parse(readFileSync('scratch/piece4/slowest_globs.json', 'utf8'))
say('## 5 slowest glob calls (by logged ms)')
say('')
say('| call_id | logged ms | direct ms | pattern | path | files found | node_modules walked | target walked |')
say('|---------|----------|----------|---------|------|------------|--------------------|---------------|')
for (const g of top5) {
  say(`| ${g.call_id} | ${g.logged_ms} | ${g.direct_ms} | \`${g.pattern}\` | ${g.path} | ${g.files_found} | ${g.walked_node_modules ? 'yes' : 'no'} | ${g.walked_target ? 'yes' : 'no'} |`)
}
say('')

// --- read table ---
const rr = csvRows('scratch/piece4/read_replay.csv')
  .map(r => ({ call_id: r.call_id, logged: Number(r.logged_ms), node: Number(r.node_core_ms), size: Number(r._size) }))
const floorPairs = readFileSync('scratch/piece4/read_floor.csv', 'utf8')
  .split('\n').filter(Boolean).map(l => l.split(','))
const floor = new Map(floorPairs.map(([id, ms]) => [id, Number(ms)]))
const merged = rr.filter(r => floor.has(r.call_id)).map(r => ({ ...r, rust: floor.get(r.call_id) }))
say('## read: logged vs node core vs rust floor (median per call, 3 runs)')
say('')
say(`| metric | n | logged p50 | logged p90 | node core p50 | node core p90 | rust floor p50 | rust floor p90 |`)
say(`|--------|---|-----------|-----------|--------------|--------------|---------------|---------------|`)
const L = stats(merged.map(r => r.logged))
const N = stats(merged.map(r => r.node))
const R = stats(merged.map(r => r.rust))
say(`| all read replays | ${L.n} | ${L.p50} | ${L.p90} | ${N.p50} | ${N.p90} | ${R.p50} | ${R.p90} |`)
// size bands
for (const [name, lo, hi] of [['< 100 KB', 0, 100_000], ['100 KB - 1 MB', 100_000, 1_000_000], ['1 - 50 MB', 1_000_000, 50_000_000]]) {
  const band = merged.filter(r => r.size >= lo && r.size < hi)
  if (band.length === 0) continue
  const bL = stats(band.map(r => r.logged)), bN = stats(band.map(r => r.node)), bR = stats(band.map(r => r.rust))
  say(`| ${name} | ${bL.n} | ${bL.p50} | ${bL.p90} | ${bN.p50} | ${bN.p90} | ${bR.p50} | ${bR.p90} |`)
}
say('')

// --- overhead summary ---
say('## p50 overhead = logged p50 - replay p50')
say('')
say('| tool | logged p50 | replay p50 | overhead |')
say('|------|-----------|-----------|----------|')
for (const tool of ['grep', 'glob']) {
  const rows = rg.filter(r => r.tool === tool)
  const Ls = stats(rows.map(r => r.logged))
  const Ds = stats(rows.map(r => r.direct))
  say(`| ${tool} | ${Ls.p50} | ${Ds.p50} | ${Ls.p50 - Ds.p50} |`)
}
{
  const Ls = stats(merged.map(r => r.logged))
  const Ns = stats(merged.map(r => r.node))
  const Rs = stats(merged.map(r => r.rust))
  say(`| read (node core) | ${Ls.p50} | ${Ns.p50} | ${Ls.p50 - Ns.p50} |`)
  say(`| read (rust floor) | ${Ls.p50} | ${Rs.p50} | ${Ls.p50 - Rs.p50} |`)
}

writeFileSync('scratch/piece4/tables.md', lines.join('\n') + '\n')