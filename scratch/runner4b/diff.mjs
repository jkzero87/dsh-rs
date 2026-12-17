#!/usr/bin/env node
/**
 * dsh-rs piece 4b task 1: differential harness for the Linux subprocess runner.
 *
 * Runs each contract case against a runner command (the built JS runner by
 * default) and records: exit code, target stdout/stderr, startup-error.json
 * content (or absence), and whether the launch request was consumed. Times
 * every case (median of --repeat runs) as the baseline for the Rust runner.
 *
 * Usage:
 *   node scratch/runner4b/diff.mjs --runner "node <path>/lib/runner.js" \
 *     [--repeat 10] [--out scratch/runner4b/oracle.json]
 *
 * The JS runner output is the oracle: scratch/runner4b/oracle.json.
 */

import { spawn } from 'node:child_process'
import { execFileSync } from 'node:child_process'
import {
  chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync,
  rmSync, writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))
const FIXTURES = join(HERE, 'fixtures')
const PROBE_SRC = join(HERE, 'probe.sh')
const NONBLOCK_BIN = join(HERE, 'nonblock-exec')

function parseArgs(argv) {
  const opts = { runner: null, repeat: 10, out: join(HERE, 'oracle.json') }
  for (let i = 2; i < argv.length; i += 1) {
    if (argv[i] === '--runner') { opts.runner = argv[i + 1]; i += 1 }
    else if (argv[i] === '--repeat') { opts.repeat = Number(argv[i + 1]); i += 1 }
    else if (argv[i] === '--out') { opts.out = argv[i + 1]; i += 1 }
    else throw new Error(`unknown argument: ${argv[i]}`)
  }
  if (opts.runner === null) throw new Error('--runner "<cmd...>" is required')
  return opts
}

/** Create the fixture tree the cases reference (probe copies, dir traps, etc.). */
function setupFixtures() {
  rmSync(FIXTURES, { recursive: true, force: true })
  mkdirSync(FIXTURES, { recursive: true })
  // Compile the O_NONBLOCK helper used by the pipeFds cases.
  execFileSync('gcc', ['-O2', '-o', NONBLOCK_BIN, join(HERE, 'nonblock-exec.c')])
  // Executable probe in several locations/modes.
  mkdirSync(join(FIXTURES, 'bin'), { recursive: true })
  cpSync(PROBE_SRC, join(FIXTURES, 'bin', 'probe'))
  chmodSync(join(FIXTURES, 'bin', 'probe'), 0o755)
  // EACCES trap: present but not executable.
  mkdirSync(join(FIXTURES, 'eacdir'), { recursive: true })
  cpSync(PROBE_SRC, join(FIXTURES, 'eacdir', 'probe'))
  chmodSync(join(FIXTURES, 'eacdir', 'probe'), 0o644)
  // Good directory for the "EACCES before good" case.
  mkdirSync(join(FIXTURES, 'gooddir'), { recursive: true })
  cpSync(PROBE_SRC, join(FIXTURES, 'gooddir', 'probe'))
  chmodSync(join(FIXTURES, 'gooddir', 'probe'), 0o755)
  // Directory named "probe" (execve on a directory -> EACCES).
  mkdirSync(join(FIXTURES, 'dirdir', 'probe'), { recursive: true })
  // Script without shebang (ENOEXEC -> /bin/sh fallback).
  mkdirSync(join(FIXTURES, 'noshebang'), { recursive: true })
  writeFileSync(join(FIXTURES, 'noshebang', 'script.sh'),
    'echo NOEXEC_PROBE "$1" "$2"\n')
  chmodSync(join(FIXTURES, 'noshebang', 'script.sh'), 0o755)
  // cwd with a relative "bin" PATH entry holding the probe.
  mkdirSync(join(FIXTURES, 'relcwd', 'bin'), { recursive: true })
  cpSync(PROBE_SRC, join(FIXTURES, 'relcwd', 'bin', 'probe'))
  chmodSync(join(FIXTURES, 'relcwd', 'bin', 'probe'), 0o755)
}

/**
 * Run one case once against the runner command.
 * @returns record with exit/stdout/stderr/startupError/consumed/timing.
 */
async function runCaseOnce(spec, runnerCmd, parentEnv) {
  // Private 0700 dir + launch-request.json exactly like createLinuxLaunchFiles
  // (runner-protocol.ts:105-120): mkdtemp, chmod 0700, write wx mode 0600.
  const directory = mkdtempSync(join(tmpdir(), 'dsh-runner4b-'))
  chmodSync(directory, 0o700)
  const requestPath = join(directory, 'launch-request.json')
  const startupErrorPath = join(directory, 'startup-error.json')
  const locator = spec.badLocator ? join(directory, 'other.json') : requestPath
  if (spec.writeRequest !== false) {
    const content = spec.requestText !== undefined
      ? spec.requestText
      : JSON.stringify(spec.request)
    writeFileSync(requestPath, content, { flag: 'wx', mode: 0o600 })
  }
  // Runner env mirrors runnerEnvironment (runner-launch.ts:68-86): locator in
  // DSH_SUBPROCESS_RUNNER, SYSTEMD_LOG_TARGET=null, no NODE_/TSX_ vars, plus a
  // stray parent var to prove env replacement.
  const env = {
    PATH: parentEnv.PATH ?? '/usr/bin:/bin',
    HOME: parentEnv.HOME ?? '/root',
    LANG: 'C',
    SYSTEMD_LOG_TARGET: 'null',
    DSH_SUBPROCESS_RUNNER: locator,
    DSH_RUNNER4B_PARENT_STRAY: 'must-not-reach-target',
  }
  // stdio: target pipes on 0,1,2; control case adds a pipe at fd 7
  // (SUBPROCESS_CONTROL_FD, packages/subprocess/subprocess/src/control.ts:7).
  const stdio = ['pipe', 'pipe', 'pipe']
  if (spec.controlPipe) {
    stdio.push('ignore', 'ignore', 'ignore', 'ignore', 'pipe')
  }
  const runnerArgs = spec.runnerArgs ?? ['--', ...spec.targetArgv]
  // pipeFds cases: make fd 1 carry O_NONBLOCK before the runner starts so the
  // clear-only-on-pipeFds rule is observable (Node 24 stdio pipes are
  // socketpairs without O_NONBLOCK).
  const effectiveCmd = spec.nonblockStdout
    ? [NONBLOCK_BIN, '1', '--', ...runnerCmd]
    : runnerCmd
  const started = performance.now()
  const result = await spawnSyncRunner(effectiveCmd, runnerArgs, env, stdio)
  const elapsedMs = performance.now() - started
  const startupErrorRaw = existsSync(startupErrorPath)
    ? readFileSync(startupErrorPath, 'utf8')
    : null
  const consumed = !existsSync(requestPath)
  rmSync(directory, { recursive: true, force: true })
  return {
    exitCode: result.exitCode,
    signal: result.signal,
    stdout: result.stdout,
    stderr: result.stderr,
    startupErrorRaw,
    requestConsumed: consumed,
    elapsedMs,
  }
}

function spawnSyncRunner(runnerCmd, runnerArgs, env, stdio) {
  const child = spawn(runnerCmd[0], [...runnerCmd.slice(1), ...runnerArgs], {
    env, stdio, detached: false,
  })
  return new Promise((resolve) => {
    const out = []
    const err = []
    child.stdout.on('data', (chunk) => out.push(chunk))
    child.stderr.on('data', (chunk) => err.push(chunk))
    child.on('error', (error) => {
      resolve({ exitCode: null, signal: null, stdout: `SPAWN_ERROR ${error.message}`, stderr: '', error })
    })
    child.on('close', (exitCode, signal) => {
      resolve({
        exitCode, signal,
        stdout: Buffer.concat(out).toString('utf8'),
        stderr: Buffer.concat(err).toString('utf8'),
      })
    })
  })
}

function median(values) {
  const sorted = [...values].sort((a, b) => a - b)
  const mid = Math.floor(sorted.length / 2)
  return sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2
}

function buildCases() {
  const probe = join(FIXTURES, 'bin', 'probe')
  const baseEnv = { PATH: '/usr/bin:/bin' }
  const tmpCwd = '/tmp'
  return [
    {
      name: 'abs-exec-success',
      request: { cwd: tmpCwd, env: baseEnv },
      targetArgv: [probe, 'alpha', 'beta'],
    },
    {
      name: 'bare-name-via-path',
      request: { cwd: tmpCwd, env: { PATH: join(FIXTURES, 'bin') } },
      targetArgv: ['probe', 'bare'],
    },
    {
      name: 'relative-path-entry',
      request: { cwd: join(FIXTURES, 'relcwd'), env: { PATH: 'bin' } },
      targetArgv: ['probe', 'relative'],
    },
    {
      name: 'eacces-dir-then-good',
      request: {
        cwd: tmpCwd,
        env: { PATH: `${join(FIXTURES, 'eacdir')}:${join(FIXTURES, 'gooddir')}` },
      },
      targetArgv: ['probe', 'eac-then-good'],
    },
    {
      name: 'eacces-only',
      request: { cwd: tmpCwd, env: { PATH: join(FIXTURES, 'eacdir') } },
      targetArgv: ['probe', 'eac-only'],
    },
    {
      name: 'missing-program',
      request: { cwd: tmpCwd, env: baseEnv },
      targetArgv: ['dsh-runner4b-definitely-missing-xyz'],
    },
    {
      name: 'program-is-directory',
      request: { cwd: tmpCwd, env: { PATH: join(FIXTURES, 'dirdir') } },
      targetArgv: ['probe', 'dir-trap'],
    },
    {
      name: 'no-shebang-enoexec-fallback',
      request: { cwd: tmpCwd, env: baseEnv },
      targetArgv: [join(FIXTURES, 'noshebang', 'script.sh'), 'one', 'two'],
    },
    {
      name: 'cwd-missing',
      request: { cwd: join(tmpCwd, 'dsh-runner4b-no-such-cwd'), env: baseEnv },
      targetArgv: [probe, 'cwd-gone'],
    },
    {
      name: 'request-missing',
      writeRequest: false,
      targetArgv: [probe, 'no-request'],
    },
    {
      name: 'extra-key',
      request: { cwd: tmpCwd, env: baseEnv, extraKey: 'nope' },
      targetArgv: [probe, 'extra'],
    },
    {
      name: 'bad-json',
      requestText: '{"cwd": /tmp',
      targetArgv: [probe, 'bad-json'],
    },
    {
      name: 'missing-delimiter',
      request: { cwd: tmpCwd, env: baseEnv },
      runnerArgs: ['echo', 'no-dashes'],
    },
    {
      name: 'pipefds-1-nonblock-cleared',
      request: { cwd: tmpCwd, env: baseEnv, pipeFds: [1] },
      nonblockStdout: true,
      targetArgv: [probe, 'nonblock-cleared'],
    },
    {
      name: 'no-pipefds-nonblock-kept',
      request: { cwd: tmpCwd, env: baseEnv },
      nonblockStdout: true,
      targetArgv: [probe, 'nonblock-kept'],
    },
    {
      name: 'control-pipe-fd7',
      request: { cwd: tmpCwd, env: baseEnv, control: 'pipe' },
      controlPipe: true,
      targetArgv: [probe, 'control'],
    },
    {
      name: 'env-replacement',
      request: { cwd: tmpCwd, env: { PATH: '/usr/bin:/bin' } },
      targetArgv: [probe, 'env-check'],
    },
    {
      name: 'default-path-no-path-env',
      request: { cwd: tmpCwd, env: {} },
      targetArgv: ['sh', '-c', 'echo DEFAULT_PATH_OK'],
    },
    {
      name: 'bad-locator',
      request: { cwd: tmpCwd, env: baseEnv },
      badLocator: true,
      targetArgv: [probe, 'bad-locator'],
    },
  ]
}

async function main() {
  const opts = parseArgs(process.argv)
  const runnerCmd = opts.runner.split(/\s+/).filter((part) => part.length > 0)
  setupFixtures()
  const parentEnv = process.env
  const cases = buildCases()
  const results = []
  for (const spec of cases) {
    const runs = []
    let last = null
    for (let i = 0; i < opts.repeat; i += 1) {
      last = await runCaseOnce(spec, runnerCmd, parentEnv)
      runs.push(last.elapsedMs)
    }
    results.push({
      name: spec.name,
      exitCode: last.exitCode,
      signal: last.signal,
      stdout: last.stdout,
      stderr: last.stderr,
      startupErrorRaw: last.startupErrorRaw,
      requestConsumed: last.requestConsumed,
      timingMedianMs: Math.round(median(runs) * 100) / 100,
      timingRunsMs: runs.map((value) => Math.round(value * 100) / 100),
    })
    process.stderr.write(
      `case ${spec.name}: exit=${String(last.exitCode)} `
      + `startupError=${last.startupErrorRaw === null ? 'absent' : 'present'} `
      + `consumed=${String(last.requestConsumed)} median=${results.at(-1).timingMedianMs}ms\n`,
    )
  }
  const oracle = {
    generatedAt: new Date().toISOString(),
    nodeVersion: process.version,
    runnerCmd,
    repeat: opts.repeat,
    note: 'JS runner oracle for dsh-rs piece 4b task 1; see docs/runner-contract.md',
    cases: results,
  }
  writeFileSync(opts.out, `${JSON.stringify(oracle, null, 2)}\n`)
  process.stderr.write(`oracle written to ${opts.out}\n`)
}

await main()