import assert from 'node:assert/strict'
import { execFile, execFileSync, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { isAbsolute, join } from 'node:path'
import { promisify } from 'node:util'

const run = promisify(execFile)

// Never inherit an enclosing queue, user plugins or host policy. Check the
// executable honors both fixture paths before it can start any workload.
export function fixture(binary, cwd, sensor, config) {
  assert.ok(isAbsolute(binary) && isAbsolute(cwd))
  const host = join(cwd, 'sensor.json')
  const lock = join(cwd, 'queue.lock')
  const logs = [join(cwd, '.local/state/dev-limit/timings.jsonl'), join(cwd, 'dev-limit-timings.jsonl')]
  const env = { HOME: cwd, TMPDIR: cwd, PATH: '/usr/bin:/bin', DEVQ_FIXTURE_HOST: host, DEVQ_FIXTURE_LOCK: lock }
  const options = { cwd, env, encoding: 'utf8', timeout: 8000, killSignal: 'SIGKILL' }
  writeFileSync(host, JSON.stringify(sensor))
  if (config) {
    mkdirSync(join(cwd, '.config/devq'), { recursive: true })
    writeFileSync(join(cwd, '.config/devq/config.json'), JSON.stringify(config))
  }
  const foreground = /^devq (?:[3-9]|[1-9][0-9]+)\./.test(execFileSync(binary,['--version'],options))
  if (foreground) {
    // A stock invocation can auto-initialize its real profile. The fixture
    // refuses even --version without its explicit, absolute test path.
    const guard = spawnSync(binary, ['--version'], { ...options, env: { HOME: cwd } })
    assert.equal(guard.status, 64, 'requires an isolated fixture binary')
    assert.match(guard.stderr, /isolated/)
    execFileSync(binary, ['profile', 'init'], options)
  }
  const policy = JSON.parse(execFileSync(binary, ['--show-policy'], options))
  assert.equal(policy.lock_file, foreground ? join(cwd,'devq-profile','gate') : lock, 'requires an isolated fixture lock')
  assert.deepEqual(policy.timing_logs, logs, 'requires isolated timing logs')
  assert.equal(policy.sample.cpu_pct, sensor.cpu_pct)
  assert.equal(policy.available_mib, sensor.available_mib)
  return { options, policy, logs }
}

// Four concurrent submissions, one worker each, competing for a two-core pool.
async function batch(binary, cwd) {
  const { options, policy, logs } = fixture(binary, cwd, {
    cores: 3, cpu_pct: 0, ram_mib: 32768, available_mib: 32000,
    memory: 'normal', thermal: 'nominal', swapouts: 0,
  }, { workers: 1, adaptive: { busy_at: 85, history: { enabled: false } } })
  assert.equal(policy.adaptive.pool_cores, 2)
  assert.equal(policy.adaptive.history.enabled, false)
  assert.equal(policy.workers, 1)

  const start = performance.now()
  // Reap every sibling before removing its lock directory, even on command failure.
  const outcomes = await Promise.allSettled(Array.from({ length: 4 }, () =>
    run(binary, ['--', '/bin/sleep', '0.075'], options)))
  const batchMs = performance.now() - start
  for (const result of outcomes) if (result.status === 'rejected') throw result.reason
  const rows = logs.filter(path => existsSync(path)).flatMap(path =>
    readFileSync(path, 'utf8').trim().split('\n').map(line => JSON.parse(line)))
  assert.equal(rows.length, 4, 'expected four queue records')
  for (const row of rows) {
    assert.equal(row.lane, 'pool')
    assert.ok(Number.isInteger(row.slot) && row.slot > 0)
    assert.equal(row.exit_code, 0)
    assert.equal(row.workers, 1)
    assert.ok(Number.isInteger(row.active) && row.active >= 0)
    assert.ok(Number.isFinite(row.wait_ms) && row.wait_ms >= 0)
    assert.ok(Number.isFinite(row.run_ms) && row.run_ms > 0)
  }
  // "active" counts the slots in use immediately before this admission.
  const maxActive = Math.max(...rows.map(row => row.active + 1))
  assert.equal(maxActive, 2, 'expected two occupied slots')
  const waitMs = rows.map(row => row.wait_ms)
  assert.ok(waitMs.filter(ms => ms >= 30).length >= 2, 'missing second wave of waiters')
  return { batchMs, waitMs, runMs: rows.map(row => row.run_ms), maxActive }
}

export async function contention(binary, root, rounds) {
  assert.ok(Number.isSafeInteger(rounds) && rounds > 0)
  const results = []
  for (let i = 0; i < rounds; i++) {
    const cwd = mkdtempSync(join(realpathSync(root), 'batch-'))
    try {
      results.push(await batch(binary, cwd))
    } finally {
      rmSync(cwd, { recursive: true, force: true })
    }
  }
  return results
}
