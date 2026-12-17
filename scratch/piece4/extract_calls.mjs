#!/usr/bin/env node
// piece 4 step B, step 1 of replay: extract grep/glob/read call details from
// session logs for every row of scratch/tool_times.csv.
// Read-only: only reads session logs under ~/.local/share/deepseek-harness/sessions.
// Output: scratch/piece4/calls.jsonl
import { readFileSync, writeFileSync, readdirSync, mkdirSync, existsSync } from 'node:fs'
import { join } from 'node:path'
import { execFileSync } from 'node:child_process'

const TOOLS = new Set(['grep', 'glob', 'read'])
const SESSIONS_DIR = join(process.env.HOME, '.local/share/deepseek-harness/sessions')

function readCsv(path) {
  const lines = readFileSync(path, 'utf8').split(/\r?\n/)
  const head = lines[0].split(',')
  const idx = Object.fromEntries(head.map((h, i) => [h, i]))
  const rows = []
  for (const line of lines.slice(1)) {
    if (!line.trim()) continue
    // call_id and session contain no commas (verified: ids are base62-ish);
    // error/approval_wait/ms are numeric.
    const f = line.split(',')
    rows.push({
      session: f[idx.session],
      tool: f[idx.tool],
      call_id: f[idx.call_id],
      ms: Number(f[idx.ms]),
      approval_wait: Number(f[idx.approval_wait]),
      error: f[idx.error] === '1',
    })
  }
  return rows
}

// Map session id -> session log file. Session dirs are named <session-id>
// under sessions/<project-encoded>/.
function buildSessionIndex(needed) {
  const index = new Map()
  for (const project of readdirSync(SESSIONS_DIR)) {
    const pdir = join(SESSIONS_DIR, project)
    let entries
    try { entries = readdirSync(pdir, { withFileTypes: true }) } catch { continue }
    for (const e of entries) {
      if (!e.isDirectory() || !needed.has(e.name)) continue
      const sdir = join(pdir, e.name)
      let files
      try { files = readdirSync(sdir) } catch { continue }
      const log = files.find(f => f.startsWith('session') && f.includes('.jsonl'))
      if (log) index.set(e.name, join(sdir, log))
    }
  }
  return index
}

function decompress(path) {
  if (path.endsWith('.zstd') || path.endsWith('.zst')) {
    return execFileSync('zstd', ['-dc', path], { maxBuffer: 512 * 1024 * 1024 }).toString('utf8')
  }
  return readFileSync(path, 'utf8')
}

const rows = readCsv('scratch/tool_times.csv').filter(r => TOOLS.has(r.tool))
const needed = new Set(rows.map(r => r.session))
const index = buildSessionIndex(needed)

const missingSessions = new Set()
// group rows by session to scan each log once
const bySession = new Map()
for (const r of rows) {
  if (!bySession.has(r.session)) bySession.set(r.session, [])
  bySession.get(r.session).push(r)
}

const wanted = new Map() // session -> Map(call_id -> row)
for (const [s, list] of bySession) {
  wanted.set(s, new Map(list.map(r => [r.call_id, r])))
}

const out = []
let scanned = 0
for (const [session, list] of bySession) {
  const log = index.get(session)
  if (log === undefined) {
    for (const r of list) missingSessions.add(session)
    continue
  }
  scanned++
  const text = decompress(log)
  const want = wanted.get(session)
  // First pass: cwd from the session event; collect matching tool/call args.
  let cwd
  const calls = new Map() // call_id -> {args, time}
  const results = new Map() // call_id -> {time, isError}
  for (const line of text.split('\n')) {
    if (!line) continue
    let ev
    try { ev = JSON.parse(line) } catch { continue }
    const t = ev.type
    if (t === 'session') {
      if (cwd === undefined && typeof ev.cwd === 'string') cwd = ev.cwd
    } else if (t === 'tool/call') {
      const d = ev.data
      if (d && want.has(d.callId) && !calls.has(d.callId)) {
        calls.set(d.callId, { args: d.arguments, time: ev.time })
      }
    } else if (t === 'tool/result') {
      const d = ev.data
      const msg = d?.message
      const callId = msg?.toolCallId ?? msg?.source?.callId
      if (callId && want.has(callId) && !results.has(callId)) {
        results.set(callId, { time: ev.time, isError: msg?.isError === true || d?.error !== undefined })
      }
    }
  }
  for (const [callId, row] of want) {
    const call = calls.get(callId)
    const result = results.get(callId)
    if (call === undefined) continue // call not found in this log (rotated/pruned)
    let args = null
    try { args = JSON.parse(call.args) } catch { args = null }
    out.push({
      session, tool: row.tool, call_id: callId, logged_ms: row.ms,
      approval_wait: row.approval_wait, error: row.error,
      cwd: cwd ?? null, args,
      call_time: call.time, result_time: result?.time ?? null,
    })
  }
}

mkdirSync('scratch/piece4', { recursive: true })
writeFileSync('scratch/piece4/calls.jsonl', out.map(o => JSON.stringify(o)).join('\n') + '\n')
const counts = {}
for (const o of out) counts[o.tool] = (counts[o.tool] ?? 0) + 1
console.log(`rows in csv (grep/glob/read): ${rows.length}`)
console.log(`sessions logged: ${bySession.size}, session logs found: ${scanned}, missing sessions: ${missingSessions.size}`)
for (const s of missingSessions) console.log(`  missing session: ${s}`)
console.log(`extracted calls: ${out.length}`, counts)