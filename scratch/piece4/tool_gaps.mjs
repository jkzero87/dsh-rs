// piece4 step D: tool call->result gaps from session logs (read/edit/grep, last 60d)
// Sessions: ~/.local/share/deepseek-harness/sessions/<project>/session-<id>/session.v4.jsonl.zstd
// Prefilter: file mtime >= cutoff (event-time filter applied after decompress).
import { spawnSync } from 'node:child_process'
import { readdirSync, statSync, existsSync } from 'node:fs'
import { join } from 'node:path'
import { writeFileSync } from 'node:fs'

const ZSTD = '/home/jkzero/anaconda3/bin/zstd'
const ROOT = process.env.HOME + '/.local/share/deepseek-harness/sessions'
const CUTOFF = 1792299600000 // 2026-10-18T00:00 local
const TOOLS = new Set(['read', 'edit', 'grep'])

function walk(dir, out) {
  for (const e of readdirSync(dir)) {
    const p = join(dir, e)
    const st = statSync(p)
    if (st.isDirectory()) walk(p, out)
    else if (e === 'session.v4.jsonl.zstd' && st.mtimeMs >= CUTOFF) out.push(p)
  }
  return out
}

const files = walk(ROOT, [])
console.error(`files to scan: ${files.length}`)

const rows = [] // [tool, callId, callTime, resultTime, gapMs, approvalWaitMs, session]
const nameCount = new Map()
let callsSeen = 0, resultsSeen = 0, noResult = 0

for (const f of files) {
  const r = spawnSync(ZSTD, ['-dc', f], { encoding: 'utf8', maxBuffer: 512 * 1024 * 1024 })
  if (r.status !== 0) { console.error(`zstd failed ${f}: ${r.stderr?.slice(0, 200)}`); continue }
  const calls = new Map() // callId -> {name, time}
  const asked = new Map() // approval id -> {callId, time}
  const decided = new Map() // approval id -> time
  const resultTimes = new Map() // callId -> [times]
  for (const line of r.stdout.split('\n')) {
    if (!line) continue
    let ev
    try { ev = JSON.parse(line) } catch { continue }
    if (ev.type === 'tool-call' && ev.data?.name) nameCount.set(ev.data.name, (nameCount.get(ev.data.name) || 0) + 1)
    if (ev.type === 'approval/asked' && ev.data?.callId) asked.set(ev.data.id, { callId: ev.data.callId, time: ev.time })
    if (ev.type === 'approval/decided' && ev.data?.id) decided.set(ev.data.id, ev.time)
    if (ev.type !== 'tool/call' && ev.type !== 'tool/result') continue
    if (typeof ev.time !== 'number' || ev.time < CUTOFF) continue
    if (ev.type === 'tool/call') {
      callsSeen++
      const name = ev.data?.name
      if (!TOOLS.has(name)) continue
      calls.set(ev.data.callId, { name, time: ev.time })
    } else {
      resultsSeen++
      // toolCallId lives at data.message.toolCallId (fallback data.toolCallId)
      const id = ev.data?.message?.toolCallId ?? ev.data?.toolCallId
      if (!id) continue
      if (!resultTimes.has(id)) resultTimes.set(id, [])
      resultTimes.get(id).push(ev.time)
    }
  }
  for (const [id, { name, time }] of calls) {
    const times = (resultTimes.get(id) || []).filter(t => t >= time).sort((a, b) => a - b)
    if (times.length === 0) { noResult++; continue }
    const resultTime = times[0]
    // approval wait: an approval/asked for this callId between call and result
    let approvalWait = 0
    for (const [aid, a] of asked) {
      if (a.callId === id && a.time >= time && a.time <= resultTime) {
        const dec = decided.get(aid)
        approvalWait = (dec ?? resultTime) - a.time
        break
      }
    }
    rows.push([name, id, time, resultTime, resultTime - time, approvalWait, f.replace(ROOT + '/', '')])
  }
}

// summary per tool
function pct(sorted, p) { return sorted[Math.ceil(p * sorted.length) - 1] }
function statsLine(label, gaps) {
  if (!gaps.length) return `${label}: n=0`
  const mean = gaps.reduce((a, b) => a + b, 0) / gaps.length
  return `${label}: n=${gaps.length} p50=${pct(gaps, 0.5)} p90=${pct(gaps, 0.9)} p99=${pct(gaps, 0.99)} min=${gaps[0]} max=${gaps[gaps.length - 1]} mean=${mean.toFixed(1)}`
}
const summary = []
for (const tool of ['read', 'edit', 'grep']) {
  const all = rows.filter(r => r[0] === tool)
  const noAppr = all.filter(r => r[5] === 0).map(r => r[4]).sort((a, b) => a - b)
  const appr = all.filter(r => r[5] > 0)
  summary.push(statsLine(`${tool} ALL`, all.map(r => r[4]).sort((a, b) => a - b)))
  summary.push(statsLine(`${tool} no-approval`, noAppr))
  if (appr.length) {
    const waits = appr.map(r => r[5]).sort((a, b) => a - b)
    summary.push(statsLine(`${tool} approval-wait (${appr.length} calls)`, waits))
  }
}
console.error(summary.join('\n'))
console.error(`tool/call total=${callsSeen} tool/result total=${resultsSeen} target-calls-without-result=${noResult}`)
console.error('all tool names (tool-call events): ' + [...nameCount.entries()].sort((a, b) => b[1] - a[1]).map(([k, v]) => `${k}:${v}`).join(' '))

writeFileSync('scratch/piece4/tool_gaps.csv', 'tool,callId,callTime,resultTime,gapMs,approvalWaitMs,session\n' + rows.map(r => r.join(',')).join('\n') + '\n')
writeFileSync('scratch/piece4/tool_gaps_summary.txt', summary.join('\n') + '\n' + `callsSeen=${callsSeen} resultsSeen=${resultsSeen} noResult=${noResult} files=${files.length}\n`)