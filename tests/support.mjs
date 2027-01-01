// Shared black-box harness. Only the fixture build may start top-level jobs.
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { once } from 'node:events'
import {
  appendFileSync, closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync,
  realpathSync, renameSync, rmSync, writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'

export const devq = resolve(process.argv[2])
export const touch = path => appendFileSync(path, '')

export function writeJson(path, value) {
  mkdirSync(dirname(path), { recursive: true })
  writeFileSync(path + '.tmp', JSON.stringify(value))
  renameSync(path + '.tmp', path)
}

function temporary(t, children = []) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), 'devq-')))
  t.after(async () => {
    // A child that starts just after a readiness timeout can still write
    // here. Close its process group and pipes before removing the directory.
    await Promise.all(children.map(stop => stop()))
    rmSync(root, { recursive: true, force: true })
  })
  return root
}

export function invoke(args, { cwd, env, input = '', code = 0, program = devq, encoding = 'utf8' }) {
  const result = spawnSync(program, args, { cwd, env, input, encoding, timeout: 10000 })
  if (result.error) throw result.error
  assert.equal(result.status, code, String(result.stderr))
  return result.stdout
}

// Static worker limits are ceilings. Host pressure can reduce the grant at runtime.
export function grantedWorkers(home, ceiling, index = 0) {
  const path = join(home, '.local/state/dev-limit/timings.jsonl')
  const rows = readFileSync(path, 'utf8').trim().split('\n')
  assert.equal(rows.length, index + 1, 'one timing per admitted parent')
  const grant = JSON.parse(rows[index]).workers
  assert.ok(Number.isInteger(grant) && grant >= 1 && grant <= ceiling)
  return grant
}

export function installed(t) {
  const home = temporary(t)
  const env = { HOME: home, PATH: process.env.PATH, TMPDIR: home }
  const call = (args, { env: extra, ...options } = {}) =>
    invoke(args, { cwd: home, env: { ...env, ...extra }, ...options })
  return { home, env, call, config: join(home, '.config/devq/config.json') }
}

export async function until(predicate, message, timeout = 3000, interval = 10) {
  const end = performance.now() + timeout
  while (!predicate()) {
    assert.ok(performance.now() < end, message)
    await sleep(interval)
  }
}

export function start(t, args, { program = devq, stdin = 'ignore', ...options }, children) {
  const child = spawn(program, args, { ...options, detached: true, stdio: [stdin, 'pipe', 'pipe'] })
  // A failed signal-forwarding test can leave a descendant holding the pipes
  // after the immediate child exits. Keep the group until both streams close.
  let running = true
  const closed = once(child, 'close').then(result => {
    running = false
    return result
  })
  const job = {
    child, out: '', err: '',
    running: () => running,
    async until(text, timeout) {
      await until(() => job.err.includes(text) || !job.running(), 'waiting for ' + text, timeout)
      assert.ok(job.err.includes(text), job.err)
    },
    async finish(code = 0, timeout = 3000) {
      let timer
      try {
        const expired = new Promise((_, reject) => {
          timer = setTimeout(() => reject(new Error('job timeout: ' + job.err)), timeout)
        })
        const [status, signal] = await Promise.race([closed, expired])
        assert.equal(status, code, signal || job.err)
        return job.out
      } finally {
        clearTimeout(timer)
      }
    },
  }
  child.stdout.setEncoding('utf8').on('data', data => { job.out += data })
  child.stderr.setEncoding('utf8').on('data', data => { job.err += data })
  const stop = async () => {
    if (job.running()) {
      try {
        process.kill(-child.pid, 'SIGKILL')
      } catch (error) {
        if (error.code !== 'ESRCH') throw error
      }
    }
    await closed
  }
  if (children) children.push(stop)
  else t.after(stop)
  return job
}

export function queue(t, { config = { workers: 3 }, stubPath = false, foreground = false } = {}) {
  const children = []
  const root = temporary(t, children)
  const home = join(root, 'home')
  const log = join(home, '.local/state/dev-limit/timings.jsonl')
  const policy = join(home, '.config/devq/config.json')
  const lock = join(root, 'queue.lock')
  const host = join(root, 'sensor.json')
  // Do not inherit an enclosing runner's worker budget, plugins or lane.
  const env = {
    HOME: home, PATH: stubPath ? root : process.env.PATH, TMPDIR: root,
    DEVQ_FIXTURE_LOCK: lock, DEVQ_FIXTURE_HOST: host, DEVQ_FIXTURE_LOCK_NAMES: '1',
  }
  function sensor(cpu, changes = {}) {
    writeJson(host, {
      cores: 12, ram_mib: 32768, available_mib: 32000, swapouts: 0,
      memory: 'normal', thermal: 'nominal', cpu_pct: cpu, ...changes,
    })
  }
  sensor(20)
  writeJson(policy, config)
  const inspect = (args, cwd = root) => JSON.parse(invoke(args, { cwd, env }))
  if (foreground) invoke(['profile', 'init'], { cwd: root, env })
  const info = inspect(['--show-policy'])
  assert.equal(info.lock_file, foreground ? join(root, 'devq-profile/gate') : lock, 'requires --features fixtures')
  assert.equal(info.timing_logs[0], log)

  function explain(args, { cwd = root, mode } = {}) {
    return inspect(['--explain', ...(mode ? [mode] : []), '--', ...args], cwd)
  }
  function launch(args, { cwd = root, mode, options = mode ? [mode] : [] } = {}) {
    return start(t, [...options, '--', ...args], { cwd, env }, children)
  }
  function terminal(args, extra = {}) {
    // BSD script needs an anonymous pipe, not Node's socket pair. Own the
    // relay separately so an early exit never waits for input from the test.
    const term = start(t, ['-c', `
      exec 3< <(exec cat)
      relay=$!
      /usr/bin/script -q /dev/null "$@" <&3
      result=$?
      kill "$relay" 2>/dev/null
      wait "$relay" 2>/dev/null
      exit "$result"
    `, 'bash', ...args], {
      program: '/bin/bash', stdin: 'pipe', cwd: root, env: { ...env, TERM: 'xterm-256color', ...extra },
    }, children)
    term.send = key => term.child.stdin.write(key)
    return term
  }
  function runs(args, changes, count = 3) {
    const { kind } = explain(args)
    const payload = JSON.stringify(['usage-v1', root, kind, args])
      .replace(/[\u007f-\uffff]/g, ch => '\\u' + ch.charCodeAt(0).toString(16).padStart(4, '0'))
    const profile = createHash('sha256').update(payload).digest('hex')
    mkdirSync(dirname(log), { mode: 0o700, recursive: true })
    for (let i = 0; i < count; i++) {
      const row = {
        queued_at: Date.now() / 1000 - 50 + i, profile, wait_ms: 20000, run_ms: 1000,
        cpu_cores: 0.5, peak_mib: 150, exit_code: 0, partial_tree: false, lane: 'pool', ...changes,
      }
      appendFileSync(log, JSON.stringify(row) + '\n')
    }
  }
  function worktree(name, ownPorts = true) {
    const dir = join(root, name)
    mkdirSync(join(dir, 'app'), { recursive: true })
    touch(join(dir, '.git'))
    if (ownPorts) {
      writeJson(join(dirname(policy), 'plugins.d/ports.json'), {
        version: 4, name: 'ports', rules: [{ when: {marker: '.devq/isolated-ports'}, require: {isolated_ports: true} }],
      })
      mkdirSync(join(dir, '.devq'))
      touch(join(dir, '.devq/isolated-ports'))
    }
    return dir
  }
  function hold(name, contents) {
    const path = join(root, name)
    if (contents !== undefined) writeFileSync(path, contents)
    const fd = openSync(path, 'a+', 0o600)
    let open = true
    function release() {
      if (open) closeSync(fd)
      open = false
    }
    t.after(release)
    // macOS lockf acquires a BSD lock on the shared open file description.
    // The parent retains it until release(), even after lockf has exited.
    const result = spawnSync('/usr/bin/lockf', ['-t', '0', '3'], {
      stdio: ['ignore', 'inherit', 'inherit', fd],
    })
    if (result.error) throw result.error
    assert.equal(result.status, 0, name)
    return release
  }
  return {
    root, home, env, log, host, config: policy, inspect, sensor, explain, launch, terminal, runs, worktree, hold,
    status: () => inspect(['--status', '--json']),
    records: () => readFileSync(log, 'utf8').trim().split('\n').map(line => JSON.parse(line)),
    ready: path => until(() => existsSync(path), 'fixture never started: ' + path, 7000),
  }
}
