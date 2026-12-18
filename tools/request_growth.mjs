// Cost of JSON.stringify on the whole request at every step, as dsh's client
// does. A lower bound for dsh: converting session events to messages is not here.
// Usage: node tools/request_growth.mjs STEPS OUT
import fs from 'node:fs'

const steps = Number(process.argv[2])
const recording = fs.readFileSync(new URL('../crates/dsh-agent/tests/fixtures/minimal-005-request.json', import.meta.url), 'utf8')
const rounds = []
let last = ''
for (let round = 0; round < 12; round++) {
  const body = JSON.parse(recording)
  const recorded = body.messages
  const pairs = Array.from({ length: steps }, (_, step) => {
    const at = 4 + 2 * (step % 4)
    return structuredClone(recorded.slice(at, at + 2))
  })
  body.messages = recorded.slice(0, 4)
  const start = performance.now()
  for (const pair of pairs) {
    body.messages.push(...pair)
    last = JSON.stringify(body)
  }
  rounds.push(performance.now() - start)
}
fs.writeFileSync(process.argv[3], last)
const warm = rounds.slice(4).sort((a, b) => a - b)
console.log(`Node stringify ${steps} steps: first ${rounds[0].toFixed(2)} ms, warm median ${warm[4].toFixed(2)} ms, last request ${Buffer.byteLength(last)} bytes`)
