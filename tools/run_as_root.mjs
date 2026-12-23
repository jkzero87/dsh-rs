// Run one command as root through the root-terminal window
// (~/local-llm-lab/plugins/dsh-root-terminal): a terminal opens, the user
// types the sudo password there, the password never reaches the agent.
// Usage: run_as_root "REASON" "COMMAND"
import { execFileSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

const USAGE = 'usage: run_as_root "REASON" "COMMAND"'

const args = process.argv.slice(2)
if (args.length !== 2 || !args[0] || !args[1]) {
  process.stderr.write(USAGE + '\n')
  process.exit(2)
}
const [reason, command] = args

// The window logic lives in local-llm-lab, read-only: import it, never copy it.
const toolPath = join(homedir(), 'local-llm-lab/plugins/dsh-root-terminal/lib/tool.js')
if (!existsSync(toolPath)) {
  process.stderr.write(`run_as_root: missing ${toolPath}\n`)
  process.exit(1)
}

// The engine runs commands with a reduced environment: fill a missing display
// variable from the user session's environment before spawning the window.
if (!process.env.DISPLAY || !process.env.WAYLAND_DISPLAY) {
  try {
    const out = execFileSync('systemctl', ['--user', 'show-environment'], { encoding: 'utf8' })
    for (const line of out.split('\n')) {
      const eq = line.indexOf('=')
      if (eq < 1) continue
      const key = line.slice(0, eq)
      if ((key === 'DISPLAY' || key === 'WAYLAND_DISPLAY') && !process.env[key]) {
        process.env[key] = line.slice(eq + 1)
      }
    }
  } catch {
    // No session environment to fill from; the engine reports if the
    // window cannot open.
  }
}

const { makeExecute, formatResult } = await import(pathToFileURL(toolPath).href)
const result = await makeExecute()({ command, reason }, {})
process.stdout.write(formatResult(result) + '\n')
if (result.status === 'done') {
  process.exit(result.exitCode)
}
process.exit(1)