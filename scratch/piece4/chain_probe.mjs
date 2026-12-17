// step D probe: in --scope mode, does systemd-run exec the payload (child.pid == target pid)?
import { spawn } from 'node:child_process'
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { randomBytes } from 'node:crypto'
const EXEC = '/home/jkzero/Applications/DeepSeek-Harness/deepseek-harness'
const RUNNER = '/home/jkzero/Applications/DeepSeek-Harness/resources/app.asar/dsh/node_modules/@deepseek-ai/dsh-subprocess-local/lib/runner.js'
const dir = mkdtempSync('/home/jkzero/dsh-rs/scratch/piece4/launch-tmp/probe-')
const req = join(dir, 'launch-request.json')
writeFileSync(req, JSON.stringify({ cwd: '/home/jkzero/dsh-rs', env: { PATH: '/usr/bin:/bin', HOME: '/home/jkzero' } }), { mode: 0o600 })
const unit = `dsh-stepd-probe-${process.pid}-${randomBytes(6).toString('hex')}`
const child = spawn('systemd-run', ['--user', '--scope', '--quiet', '--collect', '--expand-environment=no', `--unit=${unit}`, '--',
  EXEC, RUNNER, '--', '/bin/sh', '-c', 'echo target-pid=$$ ppid=$PPID'], {
  env: { PATH: '/usr/bin:/bin', HOME: '/home/jkzero', ELECTRON_RUN_AS_NODE: '1', DSH_SUBPROCESS_RUNNER: req, SYSTEMD_LOG_TARGET: 'null',
         XDG_RUNTIME_DIR: '/run/user/1000', DBUS_SESSION_BUS_ADDRESS: 'unix:path=/run/user/1000/bus' },
  stdio: ['ignore', 'pipe', 'pipe'], detached: true,
})
console.log('spawned systemd-run child.pid =', child.pid)
let out = ''
child.stdout.on('data', d => { out += d })
child.on('exit', code => {
  console.log('exit =', code)
  console.log(out.trim())
  rmSync(dir, { recursive: true, force: true })
})
