#!/usr/bin/env node
// piece 4 step B, step 3: replay read calls with the core the read tool does:
// stat + readFile + split into lines + slice the offset/limit window
// (read.ts: parseReadArgs defaults offset=1, limit=READ_LIMIT=2000).
// Skip files that no longer exist or are >= 50 MB. 3 runs per call, median.
// Also emits read_calls.tsv for the Rust floor binary.
// Output: scratch/piece4/read_replay.csv, scratch/piece4/read_calls.tsv
import { readFile, stat } from 'node:fs/promises'
import { readFileSync, writeFileSync, statSync } from 'node:fs'
import { resolve } from 'node:path'

const READ_LIMIT = 2000 // tool-fs/src/read.ts:16
const MAX_BYTES = 50 * 1024 * 1024
const RUNS = 3

function median3(xs) {
  const s = [...xs].sort((a, b) => a - b)
  return s[Math.floor(s.length / 2)]
}

const rows = readFileSync('scratch/piece4/calls.jsonl', 'utf8')
  .split('\n').filter(Boolean).map(l => JSON.parse(l))
  .filter(r => r.tool === 'read')

const out = []
const tsv = []
let skippedMissing = 0
let skippedBig = 0
let skippedError = 0
for (const r of rows) {
  const args = r.args ?? {}
  const filePath = resolve(r.cwd, args.file_path)
  let st
  try { st = statSync(filePath) } catch { skippedMissing++; continue }
  if (!st.isFile()) { skippedMissing++; continue }
  if (st.size >= MAX_BYTES) { skippedBig++; continue }
  const offset = args.offset === undefined ? 1 : args.offset
  const limit = args.limit === undefined ? READ_LIMIT : args.limit

  const times = []
  let ok = true
  for (let i = 0; i < RUNS; i++) {
    const t0 = process.hrtime.bigint()
    try {
      const st2 = await stat(filePath)
      void st2
      const content = await readFile(filePath, 'utf8')
      const lines = content.split('\n')
      const window = lines.slice(offset - 1, offset - 1 + limit)
      void window
    } catch {
      ok = false
      break
    }
    times.push(Number(process.hrtime.bigint() - t0) / 1e6)
  }
  if (!ok) { skippedError++; continue }
  const medianMs = median3(times)
  out.push({
    call_id: r.call_id, logged_ms: r.logged_ms, node_core_ms: Math.round(medianMs * 100) / 100,
    _size: st.size, _offset: offset, _limit: limit, _path: filePath,
  })
  tsv.push([r.call_id, filePath, String(offset), String(limit)].join('\t'))
}

const header = 'call_id,logged_ms,node_core_ms,_size,_offset,_limit,_path'
const csv = [header, ...out.map(o => [o.call_id, o.logged_ms, o.node_core_ms, o._size, o._offset, o._limit, JSON.stringify(o._path)].join(','))].join('\n')
writeFileSync('scratch/piece4/read_replay.csv', csv + '\n')
writeFileSync('scratch/piece4/read_calls.tsv', tsv.join('\n') + '\n')
console.log(`read rows: ${rows.length}, replayed: ${out.length}, skipped missing/not-file: ${skippedMissing}, skipped >=50MB: ${skippedBig}, skipped io-error: ${skippedError}`)