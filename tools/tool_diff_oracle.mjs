// dsh's own bash/read formatters over the shared cases. Oracle for examples/tool_diff.rs.
// Usage: node tools/tool_diff_oracle.mjs diff|bench CASES [OUT]
import fs from 'node:fs'
import os from 'node:os'

const packages = process.env.DSH_PACKAGES ?? `${os.homedir()}/deepseek-harness/packages`
const { buildWindow, formatReadOutput } = await import(`${packages}/fs/tool-fs/src/read-render.ts`)
const { renderResult } = await import(`${packages}/shell/tool-bash/src/render.ts`)

const [mode, casesPath, outPath] = process.argv.slice(2)
const cases = fs.readFileSync(casesPath, 'utf8').trimEnd().split('\n').map(line => JSON.parse(line))
const files = new Map()
for (const c of cases) if (c.path && !files.has(c.path)) files.set(c.path, fs.readFileSync(c.path))

async function render(c) {
  if (c.kind === 'bash') {
    return renderResult({
      stdout: c.stdout, stderr: c.stderr, exitCode: c.exitCode, signal: c.signal,
      timedOut: c.timeoutMs !== null, timeoutMs: c.timeoutMs, stopped: c.stopped ?? undefined,
    })
  }
  const text = new TextDecoder('utf-8', { fatal: true }).decode(files.get(c.path))
  const offset = c.offset ?? 1
  const limit = c.limit ?? 2000
  try {
    const window = await buildWindow([text], { offset, limit, maxLineLength: 2000, maxBytes: 51200 }, c.path)
    return formatReadOutput(c.path, { offset, ...window })
  } catch (error) {
    if (error.code !== 'FS_NOT_FOUND') throw error
    return `ERR ${error.message}`
  }
}

if (mode === 'diff') {
  const lines = []
  // toWellFormed: half of a cut emoji becomes U+FFFD, the only form Rust can hold.
  for (const c of cases) lines.push(JSON.stringify((await render(c)).toWellFormed()) + '\n')
  fs.writeFileSync(outPath, lines.join(''))
} else {
  const real = cases.filter(c => c.kind === 'real')
  const rounds = []
  let units = 0
  for (let i = 0; i < 12; i++) {
    const start = process.hrtime.bigint()
    for (const c of real) units += (await render(c)).length
    rounds.push(Number(process.hrtime.bigint() - start) / real.length / 1000)
  }
  const warm = rounds.slice(4).sort((a, b) => a - b)
  console.log(`dsh  first ${rounds[0].toFixed(2)} us/read, warm median ${warm[4].toFixed(2)} us/read (${real.length} reads, ${units} units)`)
}
