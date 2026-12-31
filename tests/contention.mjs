// Real competing processes, release notifications and interrupted waiters.
// A private fixture owns every command, lock, history row and sensor reading.
import assert from 'node:assert/strict'
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, symlinkSync, utimesSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'
import { setTimeout as sleep } from 'node:timers/promises'
import { devq, invoke, queue, touch, until, writeJson } from './support.mjs'

const node = process.execPath
const build = ['go', 'build']
const pytest = ['pytest', 'test_local.py']
const single = { mode: '--single' }
const exclusive = { mode: '--exclusive' }
const shared = 'dev-limit-shared.lock'
const gate = 'dev-limit-admission.lock'
const slot = 'dev-limit-pool-1.lock'
const held = tag => [node, 'hold.cjs', tag]
const pending = ['/usr/bin/touch', 'unexpected']
const holdScript = `
const fs = require('node:fs')
const tag = process.argv.at(-1)
fs.writeFileSync(tag, '')
const poll = setInterval(() => { if (fs.existsSync(tag + '.go')) clearInterval(poll) }, 5)
`

function fixture(t) {
  const q = queue(t, { config: {}, stubPath: true })
  const path = name => join(q.root, name)
  const sensor = (cpu, changes) => q.sensor(cpu, { available_mib: 30000, ...changes })
  sensor(2)
  for (const name of ['go', 'pytest']) {
    writeFileSync(path(name), '#!/bin/sh\necho "$DEV_LIMIT_LANE $DEV_LIMIT_WORKERS $*"\n', { mode: 0o700 })
  }
  touch(path('test_local.py'))
  writeFileSync(path('hold.cjs'), holdScript)
  const ready = tag => q.ready(path(tag))
  const last = () => q.records().at(-1)
  async function holder(tag) {
    const job = q.launch(held(tag))
    await ready(tag)
    return [job, tag]
  }
  async function release([job, tag]) {
    touch(path(tag + '.go'))
    await job.finish()
  }
  async function waiting() {
    // Status can miss a snapshot while the gate is busy. Never retry a real count.
    let snapshot
    await until(() => (snapshot = q.status().waiting) != null, 'waiting snapshot unavailable', 2000)
    return snapshot
  }
  async function cancel(job) {
    job.child.kill('SIGTERM')
    assert.equal(await job.finish(143, 1000), '')
    const row = last()
    assert.deepEqual([row.signal, row.slot, row.run_ms], [15, null, null])
  }
  async function finished(job, timeout = 1150) {
    // Leave room for scheduler jitter, but fail before the old 2s poll.
    const out = await job.finish(0, timeout)
    return [out.trim(), last()]
  }
  async function expired(job, limit = 250) {
    assert.equal(await job.finish(124, 2000), '')
    assert.match(job.err, /queue timeout/)
    assert.match(job.err, /not started/)
    assert.ok(!existsSync(path('unexpected')))
    const row = last()
    assert.deepEqual([row.queue_timeout, row.slot, row.run_ms], [true, null, null])
    assert.ok(row.queue_signal == null)
    assert.equal(row.max_wait_ms, limit)
    assert.ok(row.wait_ms >= limit)
    return row
  }
  return {
    ...q, sensor, path, ready, last, holder, release, waiting, cancel, finished, expired,
    review: () => q.inspect(['--queue-review']).last_24h,
  }
}

test('fixture proposals only appear in explicit previews and never replace locks', t => {
  const q = fixture(t)
  const cwd = q.worktree('repo')
  const policy = q.path('proposal.json')
  const program = q.path('devq')
  symlinkSync(devq, program)
  q.env.DEVQ_FIXTURE_POLICY = policy
  writeJson(policy, { version: 2, name: 'checks', rules: [{
    id: 'quota', match: { manager: 'pnpm', script: 'test:quota', marker: '.devq/isolated-ports' },
    require: 'shared-service',
  }] })
  const args = ['pnpm', 'run', 'test:quota']
  const preview = ['why', '--json', '--rules', '--', ...args]
  const { rule_trace, ...actual } = JSON.parse(invoke(preview, { program, cwd, env: q.env }))
  assert.deepEqual(actual, q.explain(args, { cwd }))
  assert.deepEqual(actual.locks, [])
  assert.deepEqual(rule_trace.shadow, {
    covered: true, reason: 'script', rule_ids: ['quota'],
    actual: [], candidate: ['worktree'], changed: true,
  })
  writeFileSync(policy, ' '.repeat(65537))
  invoke(preview, { program, cwd, env: q.env, code: 64 })
  assert.deepEqual(q.explain(args, { cwd }), actual)
  assert.equal(existsSync(q.log), false)
})

test('a timed-out request can be matched only after the holder reports', async t => {
  const q = fixture(t)
  const owner = q.launch(held('owner'), exclusive)
  await q.ready('owner')
  const waiter = q.launch(pending, { options: ['--exclusive', '--max-wait=250ms'] })
  await waiter.until('waiting for machine lock')
  const timedOut = await q.expired(waiter)
  const unknown = q.status().recent_hour.lock_contention
  assert.equal(unknown.unknown_spans, 1)
  assert.deepEqual(unknown.top, [])
  await q.release([owner, 'owner'])
  const heldTrace = q.last().lock_trace
  const conflicts = q.status().recent_hour.lock_contention
  assert.deepEqual(conflicts, q.review().lock_contention)
  assert.equal(conflicts.matched_spans, 1)
  assert.equal(conflicts.unknown_spans, 0)
  const [match] = conflicts.top
  assert.equal(match.holder_id, heldTrace.id)
  assert.equal(match.waiter_id, timedOut.lock_trace.id)
  assert.equal(match.scope, 'machine')
  assert.equal(match.holder_shared, false)
  assert.equal(match.holder_tool, 'node-script')
  assert.equal(match.holder_rule, 'explicit')
  assert.equal(match.waiter_rule, 'explicit')
  assert.equal(timedOut.machine_lock_rule, 'explicit')
  assert.ok(match.held_ms >= match.overlap_ms && match.overlap_ms > 0)
  assert.ok(!JSON.stringify(heldTrace).includes(q.root))
  assert.equal(q.status().pool.busy, 0)
})

test('max wait applies to each lock', async t => {
  const q = fixture(t)
  for (const [name, notice] of [
    [shared, 'waiting for machine lock'], ['dev-limit-memory.lock', 'waiting for memory lock'],
    [gate, 'waiting behind another admission'],
  ]) {
    const unlock = q.hold(name)
    const job = q.launch(pending, { options: ['--exclusive', '--max-wait', '250ms'] })
    await q.expired(job)
    assert.ok(job.err.includes(notice))
    assert.match(job.err, /waited=\d+ms/)
    unlock()
    await q.finished(q.launch(build, exclusive))
    assert.ok(!existsSync(q.path('unexpected')))
  }
})

test('max wait wakes busy waiters before the normal recheck', async t => {
  const q = fixture(t)
  q.sensor(95, { available_mib: null })
  const job = q.launch(pending, { options: ['--max-wait=250ms', '--single'] })
  const row = await q.expired(job)
  assert.ok(job.err.includes('waiting (busy)'))
  assert.match(job.err, /waited=\d+ms/)
  assert.ok(job.err.includes('need / room'))
  assert.match(job.err, /2048\s*\/\s*\?/)
  assert.ok(row.pressure_ms > 0 && row.wait_ms < 1500)
  assert.equal(row.blocked_ms.busy, row.pressure_ms)
  assert.equal(row.blocked_sample.busy.cpu_pct, 95)
  assert.equal(q.status().recent_hour.waits.unstarted.pressure_by_reason.busy, row.pressure_ms)
  assert.equal((await q.waiting()).count, 0)
  q.sensor(2)
  await q.finished(q.launch(build))
  assert.ok(!existsSync(q.path('unexpected')))
})

test('one deadline spans the machine lock and memory wait', async t => {
  const q = fixture(t)
  q.sensor(2, { available_mib: 4200 })
  const unlock = q.hold(shared)
  const job = q.launch(pending, { options: ['--exclusive', '--max-wait=800ms'] })
  await job.until('waiting for machine lock')
  await sleep(350)
  unlock()
  const row = await q.expired(job, 800)
  assert.ok(job.err.includes('waiting (memory-wait)'))
  assert.equal(row.lock_wait_ms.machine, row.exclusive_ms)
  assert.ok(row.memory_ms > 0)
  assert.equal(row.blocked_ms['memory-wait'], row.memory_ms)
  assert.equal(q.status().recent_hour.lock_contention.unknown_spans, 1)
  assert.ok(row.wait_ms - row.max_wait_ms < 0.75 * row.exclusive_ms)
  const recent = q.status().recent_hour
  assert.deepEqual(recent.waits, q.review().waits)
  assert.equal(recent.unstarted_reasons.timeout, 1)
  const parts = recent.waits.unstarted
  assert.equal(parts.lock_ms, row.exclusive_ms)
  assert.ok(parts.memory_ms > 0)
  const total = Object.entries(parts).filter(([k]) => k.endsWith('_ms') && k !== 'swap_ms')
    .reduce((sum, [, ms]) => sum + ms, 0)
  assert.equal(total, row.wait_ms)
})

test('signal before max wait is recorded as cancellation', async t => {
  const q = fixture(t)
  q.sensor(95)
  const job = q.launch(pending, { mode: '--max-wait=1s' })
  await job.until('waiting (busy)')
  await q.cancel(job)
  assert.equal(q.last().queue_signal, 15)
  assert.ok(!q.last().queue_timeout)
  assert.equal((await q.waiting()).count, 0)
  assert.ok(!existsSync(q.path('unexpected')))
})

test('expired waiter loses priority even if a busy gate prevents cleanup', async t => {
  const q = fixture(t)
  q.sensor(95)
  const job = q.launch(pending, { options: ['--max-wait=500ms', '--exclusive'] })
  await job.until('waiting (busy)')
  assert.equal((await q.waiting()).count, 1)
  // The next reader must discard the stale entry before the normal TTL.
  const unlock = q.hold(gate)
  await q.expired(job, 500)
  unlock()
  assert.equal((await q.waiting()).count, 0)
  q.sensor(2)
  await q.finished(q.launch(build, exclusive))
  assert.ok(!existsSync(q.path('unexpected')))
})

test('agent output keeps child streams and exit status, wait and timeout notices', async t => {
  const q = fixture(t)
  q.env.DEVQ_OUTPUT = 'agent'
  const job = q.launch(['/bin/sh', '-c', 'echo "$1"; echo warning >&2; exit 37', 'sh', '--json'])
  assert.equal(await job.finish(37), '--json\n')
  assert.equal(job.err, 'warning\n')
  assert.equal(q.last().exit_code, 37)

  q.hold(shared)
  const blocked = q.launch(pending, { options: ['--exclusive', '--max-wait=250ms'] })
  await q.expired(blocked)
  assert.match(blocked.err, /waiting for machine lock/)
  assert.match(blocked.err, /queue timeout, command not started/)
  assert.doesNotMatch(blocked.err, /\x1b|pool queue|pool slot/)
})

test('a running child can outlive max wait and itself exit with 124', async t => {
  const q = fixture(t)
  const job = q.launch(['/bin/sh', '-c', '/bin/sleep .4; echo "$DEV_LIMIT_WORKERS"; exit 124'],
    { options: ['--max-wait', '250ms', '--single'] })
  assert.equal(await job.finish(124), '1\n')
  assert.doesNotMatch(job.err, /queue timeout/)
  assert.ok(!q.last().queue_timeout && q.last().run_ms > 250)
})

test('cancelling a timed machine waiter leaves no slot or pending launch', async t => {
  const q = fixture(t)
  const unlock = q.hold(shared)
  const job = q.launch(pending, { options: ['--exclusive', '--max-wait=5s'] })
  await job.until('waiting for machine lock')
  assert.equal(q.status().pool.busy, 0)
  await q.cancel(job)
  assert.equal(q.last().queue_signal, 15)
  assert.ok(!q.last().queue_timeout)
  unlock()
  await q.finished(q.launch(build, exclusive))
  assert.ok(!existsSync(q.path('unexpected')))
})

test('late unlock cannot override an expired wait', async t => {
  const q = fixture(t)
  const unlock = q.hold(shared)
  const job = q.launch(pending, { options: ['--max-wait=250ms', '--exclusive'] })
  await job.until('waiting for machine lock')
  job.child.kill('SIGSTOP')
  try {
    await sleep(300)
    unlock()
  } finally {
    job.child.kill('SIGCONT')
  }
  await q.expired(job)
  await q.finished(q.launch(build, exclusive))
})

const services = ['xcrun', 'simctl', 'spawn', 'booted', 'launchctl', 'list']

test('simulator service listing only narrows the exact isolated invocation', t => {
  const q = fixture(t)
  const cwd = q.worktree('mobile')
  const scopes = ['worktree', 'ios-simulator']
  const id = 'ABCDEF01-2345-6789-abcd-0123456789ab'
  const named = ['/usr/bin/xcrun', 'simctl', 'spawn', id, 'launchctl', 'list']
  const program = q.path('devq')
  symlinkSync(devq, program)
  const plan = JSON.parse(invoke(['why', '--json', '--rules', '--', ...services], { program, cwd, env: q.env }))
  assert.deepEqual(plan.locks, scopes)
  assert.equal(plan.machine_lock_rule, undefined)
  assert.deepEqual(plan.rule_trace.resources, [{ rule: 'device', result: 'ios-simulator' }])
  assert.deepEqual(q.explain(named, { cwd }).locks, scopes)
  assert.deepEqual(q.explain(services).locks, ['machine'])
  const alone = ['worktree', 'machine']
  for (const mode of [exclusive, single]) assert.deepEqual(q.explain(services, { cwd, ...mode }).locks, alone)
  for (const key of ['DEVELOPER_DIR', 'TOOLCHAINS']) {
    q.env[key] = '/other'
    assert.deepEqual(q.explain(services, { cwd }).locks, alone)
    delete q.env[key]
  }
  for (const args of [
    [...services, 'label'], [...services, '--', 'ignored'], [...services.slice(0, -1), 'stop'],
    services.with(3, 'all'), services.with(3, id.replace('-', '0')), services.with(3, id.replace('A', 'Z')),
    services.with(4, 'other'), services.with(0, './xcrun'), ['pnpm', 'exec', ...services],
    ['bash', '-lc', services.join(' ')], ['bash', '-lc', services.join(' ') + ' | grep example'],
  ]) assert.deepEqual(q.explain(args, { cwd }).locks, alone, args.join(' '))
})

for (const browserFirst of [true, false]) {
  test(`simulator service listing can overlap an isolated browser, browser first: ${browserFirst}`, async t => {
    const q = fixture(t)
    const web = q.worktree('web'), mobile = q.worktree('mobile')
    touch(join(web, '.devq/isolated-browser'))
    for (const name of ['playwright', 'xcrun', 'simctl']) {
      const script = `#!${node}\nprocess.argv.push(${JSON.stringify(q.path(name + '.started'))})\n`
      writeFileSync(q.path(name), script + holdScript, { mode: 0o700 })
    }
    const browser = () => q.launch(['playwright', 'test'], { cwd: web })
    const probe = () => q.launch(services, { cwd: mobile })
    const first = browserFirst ? browser() : probe()
    const [a, b] = browserFirst ? ['playwright.started', 'xcrun.started'] : ['xcrun.started', 'playwright.started']
    await q.ready(a)
    const second = browserFirst ? probe() : browser()
    await q.ready(b)
    assert.equal(q.status().mobile_locks['ios-simulator'], true)
    const same = q.launch(services, { cwd: web })
    await same.until('waiting for worktree lock')
    await q.cancel(same)
    const competing = q.launch(['simctl', 'boot', 'other'])
    await competing.until('waiting for ios-simulator lock')
    await q.cancel(competing)
    await q.expired(q.launch(pending, { options: ['--max-wait=250ms', '--exclusive'] }))
    assert.equal(q.status().pool.busy, 2)
    await q.release([first, a])
    await q.release([second, b])
    assert.ok(!existsSync(q.path('simctl.started')))
  })
}

test('mobile groups share capacity but respect machine exclusion', async t => {
  const q = fixture(t)
  for (const name of ['simctl', 'devicectl', 'adb']) {
    writeFileSync(q.path(name), '#!' + node + '\n' + holdScript, { mode: 0o700 })
  }
  const sim = q.launch(['simctl', 'boot', 'first'])
  await q.ready('first')
  const second = q.launch(['simctl', 'boot', 'second'])
  await second.until('waiting for ios-simulator lock')
  const phone = q.launch(['devicectl', 'device', 'install', 'app', '-d', 'Example', 'phone'])
  await q.ready('phone')
  assert.deepEqual(q.status().mobile_locks, { 'ios-simulator': true, 'ios-device': true, 'android-device': false })
  await q.cancel(second)
  assert.ok(!existsSync(q.path('second')))
  await q.release([phone, 'phone'])
  const machine = q.launch(['adb', 'install', 'all'], exclusive)
  await machine.until('waiting for machine lock')
  assert.equal(q.status().pool.busy, 1)
  await q.release([sim, 'first'])
  await q.ready('all')
  const android = q.launch(['adb', '-s', 'serial', 'install', 'android'])
  await android.until('waiting for machine lock')
  await q.release([machine, 'all'])
  await q.ready('android')
  await q.release([android, 'android'])
  assert.ok(!Object.values(q.status().mobile_locks).some(Boolean))
})

test('debug stream skips slots and history while dump uses the pool', async t => {
  const q = fixture(t)
  writeFileSync(q.path('adb'), '#!/bin/sh\necho "${DEV_LIMIT_LANE:-direct} $*"\nexit 17\n', { mode: 0o700 })
  q.hold(shared)
  const args = ['adb', '-s', 'example-serial', 'logcat']
  assert.equal(q.explain(args).lane, 'direct')
  assert.deepEqual(q.explain(args, exclusive).locks, ['machine'])
  const stream = q.launch(args)
  assert.equal(await stream.finish(17, 2000), 'direct -s example-serial logcat\n')
  assert.equal(stream.err, '')
  assert.ok(!existsSync(q.log))
  const dump = q.launch([...args, '-d'])
  assert.equal(await dump.finish(17, 2000), 'pool -s example-serial logcat -d\n')
  assert.doesNotMatch(readFileSync(q.log, 'utf8'), /example-serial/)
})

test('cancellation behind gate releases waiter and exclusive lock', async t => {
  const q = fixture(t)
  const unlock = q.hold(gate)
  for (const opts of [{}, exclusive]) {
    const job = q.launch(held('never'), opts)
    await job.until('waiting behind')
    await q.cancel(job)
    assert.ok(!existsSync(q.path('never')))
  }
  const successor = q.launch([...build, './next'], exclusive)
  await successor.until('waiting behind')
  unlock()
  const [, row] = await q.finished(successor)
  assert.deepEqual([row.lane, row.slot], ['pool', 1])
  q.hold(gate)
  q.hold(shared)
})

test('same pool policy on different Macs', t => {
  const q = fixture(t)
  writeJson(q.host, { cpu_pct: 10 })
  assert.ok(q.inspect(['--show-policy']).adaptive.cores > 0)
  for (const [cores, ram_mib, workers, reserve, cold] of [
    [1, 4096, 1, 512, 512], [2, 8192, 1, 1024, 512], [3, 8192, 2, 1024, 512],
    [4, 8192, 3, 1024, 512], [12, 32768, 10, 4096, 2048], [18, 131072, 15, 8192, 4096],
  ]) {
    q.sensor(2, { cores, ram_mib })
    for (const args of [build, pytest, ['adb', 'devices']]) {
      const info = q.explain(args)
      assert.deepEqual([info.lane, info.worker_ceiling, info.reserve_mib, info.request_mib],
        ['pool', workers, reserve, cold])
      assert.deepEqual(info.locks, [])
      assert.ok(!('may_borrow' in info))
    }
  }
  assert.deepEqual(q.explain(['adb', 'devices'], exclusive).locks, ['machine'])
  assert.equal(q.explain(build, single).worker_ceiling, 1)
})

test('single job tracks live CPU, memory and recovery', async t => {
  const q = fixture(t)
  q.runs(build, { workers: 3, cpu_cores: 2.9 })
  for (const [cpu, available_mib, expected] of [
    [5, 120000, 12], [55, 120000, 5], [5, 45000, 4], [80, 120000, 1], [5, 120000, 12],
  ]) {
    q.sensor(cpu, { cores: 18, ram_mib: 131072, available_mib })
    const [out, row] = await q.finished(q.launch(build))
    assert.equal(out, 'pool ' + expected + ' build -p=' + expected)
    assert.equal(row.workers, expected)
  }
  writeJson(q.config, { workers: 2 })
  assert.equal((await q.finished(q.launch(build)))[0], 'pool 2 build -p=2')
})

test('all physical slots busy with fractional claims', async t => {
  const q = fixture(t)
  q.sensor(0, { cores: 4 })
  touch(q.path(gate))
  const slots = []
  for (let i = 1; i <= 4; i++) {
    const stamp = Number(process.hrtime.bigint()) / 1e9 - 10
    const header = JSON.stringify([1, 128, stamp]).padEnd(64)
    slots.push(q.hold('dev-limit-pool-' + i + '.lock', header + JSON.stringify([stamp, 1])))
  }
  assert.equal(q.status().pool.reserved_cores, 1)
  const first = q.launch(build)
  await first.until('waiting (slots)')
  await sleep(100)
  await q.cancel(first)
  assert.ok(q.last().blocked_ms.slots > 0)
  assert.equal(q.last().blocked_ms.slots, q.last().pressure_ms)
  assert.equal(q.last().blocked_ms['cpu-wait'], undefined)
  assert.equal(q.last().decision, 'cpu-wait')
  assert.ok(q.last().blocked.slots > 0)
  const job = q.launch(build)
  await job.until('waiting (slots)')
  slots[0]()
  utimesSync(q.path(slot), new Date(), new Date())
  const [, row] = await q.finished(job, 4000)
  assert.deepEqual([row.reserved_cores, row.workers], [0.75, 2])
})

test('status compares live host usage with reservations and identifies each job', async t => {
  const q = fixture(t)
  q.sensor(25, { available_mib: 24576 })
  const holder = await q.holder('private-tag')
  q.sensor(95, { available_mib: 8192 })
  const pending = q.launch([...build, '--token', 'private-token'])
  await pending.until('waiting (busy)')
  const wait = await q.waiting()
  assert.equal(wait.jobs[0].command, 'go build')
  const status = q.status()
  assert.deepEqual([status.cpu_pct, status.used_cores, status.used_mib, status.ram_pct],
    [95, 11.4, 24576, 75])
  assert.equal(status.pool.jobs.length, 1)
  const [job] = status.pool.jobs
  assert.equal(job.command, 'node hold.cjs')
  assert.equal(job.slot, 1)
  assert.ok(job.elapsed_ms >= 0 && job.workers > 0)
  assert.equal(job.reserved_cores, status.pool.reserved_cores)
  assert.equal(job.reserved_mib, status.reserved_mib)
  const once = invoke(['--status', '--once'], { cwd: q.root, env: q.env })
  for (const label of ['node hold.cjs', 'go build', 'Host busy', '95.0%', '75.0%']) {
    assert.ok(once.includes(label), once)
  }
  for (const data of [once, JSON.stringify(status), ...[gate, slot].map(name => readFileSync(q.path(name), 'utf8'))]) {
    assert.doesNotMatch(data, /private-tag|private-token|--token|\/hold\.cjs|\/node\b/)
  }
  await q.cancel(pending)
  await q.release(holder)
  assert.deepEqual(q.status().pool.jobs, [])
  assert.doesNotMatch(readFileSync(q.log, 'utf8'), /hold\.cjs|go build|private-tag|private-token/)
})

test('status shows the launched worker option and ignores unrelated operands', async t => {
  const q = fixture(t)
  writeFileSync(q.path('go'), '#!/bin/sh\necho "$@" > launched\nwhile [ ! -e done ]; do /bin/sleep 0.05; done\n')
  const child = q.launch(['go', 'test', '-p=99', './sensitive', '-args', '-p=42'], single)
  await q.ready('launched')
  const [job] = q.status().pool.jobs
  assert.equal(job.command, 'go test -p=1')
  assert.equal(job.workers, 1)
  assert.equal(readFileSync(q.path('launched'), 'utf8').trim(), 'test -p=1 ./sensitive -args -p=42')
  touch(q.path('done'))
  await child.finish()
})

test('CPU reservations and release', async t => {
  const q = fixture(t)
  q.sensor(0)
  const first = await q.holder('0')
  const second = await q.holder('1')
  const status = q.status()
  assert.deepEqual([status.pool.busy, status.pool.reserved_cores], [2, 10])
  assert.deepEqual([status.reserved_mib, status.room_mib], [4096, 21808])
  assert.ok(!('heavy' in status) && !('light' in status))
  const job = q.launch(pytest)
  await job.until('cpu-wait')
  await q.release(first)
  const [out, row] = await q.finished(job)
  assert.equal(out, 'pool 7 test_local.py')
  assert.equal(row.lane, 'pool')
  await q.release(second)
  assert.equal(q.status().pool.busy, 0)
  const report = q.inspect(['--queue-review'])
  assert.equal(report.last_24h.pool.count, 3)
  assert.ok(!('votes' in report))
})

test('unknown CPU room is not an idle host', async t => {
  const q = fixture(t)
  q.sensor(null, { available_mib: 4200 })
  const job = q.launch(build)
  await job.until('/ ? cores')
  assert.equal((await q.waiting()).jobs[0].room_cores, null)
  const status = invoke(['--status'], { cwd: q.root, env: q.env })
  assert.ok(status.includes('/ ? cores'))
  await q.cancel(job)
  assert.equal(q.last().room_cores, null)
})

test('memory waits allow fitting jobs and wake on release', async t => {
  const q = fixture(t)
  q.sensor(2, { available_mib: 7200 })
  const holder = await q.holder('busy')
  const wait = q.launch(build)
  await wait.until('memory-wait')
  q.runs(pytest, { workers: 3 })
  const [out, row] = await q.finished(q.launch(pytest))
  assert.deepEqual([out, row.request_mib], ['pool 1 test_local.py', 188])
  await q.release(holder)
  const [later, result] = await q.finished(wait)
  assert.deepEqual([later, result.decision], ['pool 1 build -p=1', 'memory-tight'])
})

test('missing executable skips contended locks and keeps its status', async t => {
  const q = fixture(t)
  q.hold(shared)
  q.sensor(98)
  assert.equal(await q.launch(['missing-executable'], exclusive).finish(127, 2000), '')
  const row = q.last()
  assert.deepEqual([row.slot, row.run_ms, row.preflight], [null, null, 127])
})

test('failed spawn and child exit 126 are distinct', async t => {
  const q = fixture(t)
  const path = q.path('not-executable')
  writeFileSync(path, '#!/bin/sh\nexit 0\n', { mode: 0o600 })
  for (const args of [[path], ['/bin/sh', '-c', 'exit 126']]) {
    assert.equal(await q.launch(args).finish(126), '')
  }
  const [failed, ran] = q.records()
  assert.equal(failed.run_ms, null)
  assert.notEqual(ran.run_ms, null)
  const recent = q.status().recent_hour
  assert.equal(recent.started.count, 1)
  assert.equal(recent.unstarted_reasons.other, 1)
})

test('pool wait releases worktree and retry rechecks the owner', async t => {
  const q = fixture(t)
  const cwd = q.worktree('repo')
  writeFileSync(join(cwd, 'push-gate.sh'), 'echo done\n')
  const args = ['/bin/bash', 'push-gate.sh']
  const names = q.explain(args, { cwd }).fixture_locks
  assert.equal(names.length, 1)
  assert.match(names[0], /worktree/)
  q.sensor(0, { available_mib: 4200 })
  const first = q.launch(args, { cwd })
  await first.until('memory-wait')
  // Allow the recheck after arming the release watcher to finish.
  await sleep(100)
  const unlock = q.hold(names[0])
  q.sensor(0)
  await first.until('waiting for worktree lock', 4000)
  assert.ok(first.running())
  assert.equal(q.status().pool.busy, 0)
  await sleep(80)
  unlock()
  const [out, row] = await q.finished(first)
  assert.equal(out, 'done')
  assert.deepEqual(row.lock_scopes, ['worktree'])
  assert.ok(row.lock_wait_ms.worktree >= 60)
  assert.ok(row.blocked['memory-wait'] >= 1)
  assert.ok(row.max_memory_gap_mib > 0)
  const report = q.review()
  assert.equal(report.started_lock_ms, row.exclusive_ms)
  assert.equal(report.started_after_locks.total_ms, row.wait_ms - row.exclusive_ms)
})

test('released machine prefers earlier runnable job on retry', async t => {
  const q = fixture(t)
  q.sensor(95)
  const head = q.launch(held('first'), exclusive)
  await head.until('busy')
  await sleep(120)
  // The younger job reaches the gate before the old timer fires.
  q.sensor(0)
  const tail = q.launch(held('second'), exclusive)
  await tail.until('fairness')
  await q.ready('first')
  assert.ok(!existsSync(q.path('second')))
  await q.release([head, 'first'])
  await q.ready('second')
  await q.release([tail, 'second'])
  assert.ok(q.last().fairness_ms > 0)
})

function workerHistory(q, counts) {
  for (const [offset, workers] of counts.entries()) {
    q.runs(build, { workers, cpu_cores: workers - 0.1, queued_at: Date.now() / 1000 - 100 + offset }, 1)
  }
}

test('short CPU trial waits for a real CPU deficit and retains the full claim', async t => {
  const q = fixture(t)
  const earlier = Date.now() / 1000 - 300
  q.runs(build, { workers: 6, cpu_cores: 6.64, sustained_cores: 6.7, run_ms: 5000, queued_at: earlier }, 1)
  q.runs(build, { workers: 6, cpu_cores: 5.2, sustained_cores: 5.6, run_ms: 4400 }, 5)
  q.hold(slot, '[2,1024,1]')
  q.sensor(30) // 6 live cores, 8 unreserved
  assert.equal(q.explain(build).short_cpu_trial, undefined)
  writeJson(q.config, { adaptive: { history: { short_cpu_trial: true } } })
  const info = q.explain(build)
  assert.deepEqual(info.short_cpu_trial, {
    original_cores: 7, required_cores: 6, after_cpu_wait_ms: 10000,
  })
  assert.equal(info.settled_cores, 7)
  assert.equal(q.explain(build, exclusive).short_cpu_trial, undefined)
  const cancelled = q.launch(build)
  await cancelled.until('cpu-wait')
  assert.equal((await q.waiting()).jobs[0].required_cores, 7)
  await q.cancel(cancelled)
  assert.notEqual(q.last().decision, 'short-cpu-trial')
  const job = q.launch(build, { options: ['--max-wait=25s'] })
  await job.until('cpu-wait')
  const [, row] = await q.finished(job, 28000)
  assert.equal(row.decision, 'short-cpu-trial')
  assert.deepEqual(row.short_cpu_trial, info.short_cpu_trial)
  assert.ok(row.blocked_ms['cpu-wait'] >= 10000)
  assert.equal(row.blocked_sample['cpu-wait'].required_cores, 7)
  assert.deepEqual([row.required_cores, row.request_cores, row.room_cores], [6, 7, 6])
  assert.ok(row.workers <= 6)
  assert.equal((await q.waiting()).count, 0)
})

test('short CPU trial requires live evidence and excludes failed or signalled children', t => {
  const q = fixture(t)
  writeJson(q.config, { adaptive: { history: { short_cpu_trial: true } } })
  q.runs(build, { workers: 6, cpu_cores: 6.5, sustained_cores: 6.5, queued_at: Date.now() / 1000 - 100 }, 1)
  q.runs(build, { workers: 6, cpu_cores: 5.2, sustained_cores: 5.6 }, 5)
  const log = readFileSync(q.log)
  q.review()
  assert.equal(q.explain(build).short_cpu_trial.required_cores, 6)
  writeFileSync(q.log, '')
  assert.equal(q.explain(build).prediction.samples, 6)
  assert.equal(q.explain(build).short_cpu_trial, undefined)
  for (const [exit_code, signal] of [[1, null], [143, 15]]) {
    writeFileSync(q.log, log)
    q.runs(build, { queued_at: Date.now() / 1000 - 3, wait_ms: 0, peak_mib: null, exit_code, signal }, 1)
    assert.equal(q.explain(build).short_cpu_trial, undefined)
  }
})

test('lower worker point can fit after waiting without weakening pressure', async t => {
  const q = fixture(t)
  workerHistory(q, [1, 5, 5])
  q.hold(slot, '[8,1024,1]')
  q.sensor(95)
  const job = q.launch(build)
  await job.until('busy')
  await sleep(2100)
  assert.ok(job.running())
  q.sensor(0)
  const [out, row] = await q.finished(job, 4000)
  assert.equal(out, 'pool 1 build -p=1')
  assert.deepEqual([row.request_cores, row.decision], [1, 'scaled-history'])
})

test('smaller pool bounds scaled claim from old history', async t => {
  const q = fixture(t)
  workerHistory(q, [5, 8, 8])
  q.sensor(95, { cores: 4 })
  assert.equal(q.explain(build).settled_cores, 5)
  const job = q.launch(build)
  await job.until('waiting (busy)')
  await sleep(2100)
  q.sensor(0, { cores: 4 })
  const [, row] = await q.finished(job, 4000)
  assert.deepEqual([row.workers, row.request_cores], [1, 3])
})

test('waiting on second lock does not pin the first', async t => {
  const q = fixture(t)
  const cwd = q.worktree('repo')
  const args = ['/bin/bash', '-c', 'echo ok']
  const names = q.explain(args, { cwd, ...exclusive }).fixture_locks
  assert.equal(names.length, 2)
  const releaseMachine = q.hold(names[1])
  const job = q.launch(args, { cwd, ...exclusive })
  await job.until('waiting for machine lock')
  const releaseTree = q.hold(names[0])
  releaseMachine()
  await job.until('waiting for worktree lock')
  // The machine lock can be acquired again while the worktree stays busy.
  q.hold(names[1])()
  releaseTree()
  assert.equal((await q.finished(job))[0], 'ok')
})

test('proven workers can exceed only the proportional memory share', async t => {
  const q = fixture(t)
  const args = [...build, './example']
  q.runs(args, { workers: 5, cpu_cores: 4.6, peak_mib: 500, run_ms: 2300 })
  q.sensor(2, { available_mib: 10000 })
  const [, row] = await q.finished(q.launch(args))
  assert.deepEqual([row.workers, row.decision], [5, 'measured-memory'])
  q.sensor(2, { available_mib: 5000, memory: 'warning' })
  const [, warning] = await q.finished(q.launch(args))
  assert.equal(warning.workers, 1)
})

test('pressure script drains the pool then retains its budget', async t => {
  const q = fixture(t)
  // The loop is unreachable. No real host pressure or production locks.
  const script = q.path('scenario.sh')
  writeFileSync(script, "if false; then\nwhile false; do yes > /dev/null & done\nfi\nexec '" +
    node + "' hold.cjs pressure\n")
  const args = ['/bin/sh', script]
  const info = q.explain(args)
  assert.equal(info.pressure_test, true)
  assert.deepEqual([info.required_cores, info.settled_cores], [10, 10])
  const first = await q.holder('first')
  const load = q.launch(args)
  await load.until('cpu-wait')
  assert.ok(!existsSync(q.path('pressure')))
  await q.release(first)
  await q.ready('pressure')
  const later = q.launch(build)
  await later.until('cpu-wait')
  await sleep(1350)
  assert.equal(q.status().pool.reserved_cores, 10)
  assert.ok(later.running())
  await q.release([load, 'pressure'])
  await q.finished(later, 3000)
  assert.equal(q.status().pool.busy, 0)
  assert.equal(q.records().filter(r => r.pressure_test).length, 1)
})

test('32 waiters complete once without starvation after host pressure clears', async t => {
  const q = fixture(t)
  // Exclusive creation makes a duplicate execution fail.
  writeFileSync(q.path('burst.cjs'), `
    require('node:fs').writeFileSync(process.argv[2], '', { flag: 'wx' })
    setTimeout(() => {}, 200)
  `)
  const capacity = { ram_mib: 65536, available_mib: 61500 }
  q.sensor(95, capacity)
  const jobs = Array.from({ length: 32 }, (_, i) => q.launch([node, 'burst.cjs', 'job-' + i]))
  await Promise.all(jobs.map(job => job.until('busy', 7000)))
  assert.equal((await q.waiting()).count, 32)
  q.sensor(0, capacity)
  await Promise.all(jobs.map(job => job.finish(0, 15000)))
  const rows = q.records()
  assert.equal(rows.length, 32)
  assert.equal(readdirSync(q.root).filter(name => name.startsWith('job-')).length, 32)
  assert.ok(Math.max(...rows.map(r => r.active)) >= 3)
  assert.ok(rows.every(r => r.busy_empty_checks >= 1))
  const state = q.status()
  assert.equal(state.waiting.count, 0)
  assert.equal(state.pool.reserved_cores, 0)
  assert.equal(state.recent_hour.busy_empty_jobs, 32)
})

test('concurrent jobs split open capacity without serializing', async t => {
  const q = fixture(t)
  q.sensor(96)
  const jobs = []
  for (let i = 0; i < 4; i++) {
    const tag = 'wave' + i
    const job = q.launch(held(tag))
    await job.until('busy')
    jobs.push([job, tag])
  }
  q.sensor(0)
  for (const [, tag] of jobs) await q.ready(tag)
  assert.equal(q.status().pool.busy, 4)
  for (const holder of jobs) await q.release(holder)
  // A quiet holder can return CPU before the last waiter starts. Its original
  // worker count stays fixed. Check the budget and fair share at each grant.
  const grants = q.records().sort((a, b) => a.active - b.active)
  assert.deepEqual(grants.map(row => row.active), [0, 1, 2, 3])
  for (const row of grants) {
    const room = 10 - Math.ceil(row.reserved_cores)
    assert.equal(row.room_cores, room)
    assert.equal(row.workers, Math.ceil(room / (jobs.length - row.active)))
    assert.equal(row.request_cores, row.workers)
    assert.ok(row.reserved_cores + row.request_cores <= 10)
  }
})

test('compound burst starts beside an existing claim', async t => {
  const q = fixture(t)
  q.sensor(37, { cores: 18, ram_mib: 131072, available_mib: 65000 })
  q.hold(slot, '[6,1024,1]')
  const args = ['/bin/sh', '-c', 'echo first && echo second']
  q.runs(args, { workers: 2, run_ms: 31646, cpu_cores: 4.313, peak_mib: 7803, sustained_cores: 13.9375 }, 1)
  const [out, row] = await q.finished(q.launch(args))
  assert.equal(out, 'first\nsecond')
  assert.deepEqual([row.required_cores, row.room_cores], [7, 8])
  assert.deepEqual([row.workers, row.decision], [2, 'burst-share'])
  assert.deepEqual([row.request_cores, row.request_mib], [8, 9754])
  assert.equal(row.active, 1)
})

test('aged waiter gets first turn and cancellation returns it', async t => {
  const q = fixture(t)
  q.sensor(0)
  q.hold(slot, '[9,1024,1]')
  q.runs(build, { workers: 4, cpu_cores: 3.5 }, 1)
  const head = q.launch(build)
  await head.until('cpu-wait')
  await sleep(2100)
  const tail = q.launch(pytest)
  await tail.until('fairness')
  const waiting = await q.waiting()
  assert.equal(waiting.count, 2)
  assert.ok(waiting.oldest_ms >= 2000)
  assert.deepEqual(waiting.jobs.map(j => j.reason), ['cpu-wait', 'fairness'])
  assert.equal(waiting.jobs[0].required_cores, 4)
  assert.ok(!('pid' in waiting.jobs[0]))
  await q.cancel(head)
  assert.equal((await q.finished(tail, 3000))[0], 'pool 1 test_local.py')
  assert.equal(q.status().waiting.count, 0)
  const report = q.review()
  assert.equal(report.unstarted.count, 1)
  assert.ok(report.unstarted.total_ms >= 2000)
  assert.equal(report.started.count, 2)
})

test('aged head starts first and leaves surplus for backfill', async t => {
  const q = fixture(t)
  q.sensor(91)
  const args = held('oldest')
  q.runs(args, { workers: 4, cpu_cores: 3.5 }, 1)
  const head = q.launch(args, single)
  await head.until('busy')
  await sleep(2100)
  // The younger job gets only the surplus, whichever job sees the change first.
  q.sensor(40)
  const tail = q.launch(held('backfill'))
  await q.ready('backfill')
  await q.ready('oldest')
  const { pool } = q.status()
  assert.deepEqual([pool.busy, pool.reserved_cores], [2, 5])
  await q.release([tail, 'backfill'])
  assert.equal(q.last().workers, 1)
  await q.release([head, 'oldest'])
})

test('retry reserves actual CPU without learning a worker cap', async t => {
  const q = fixture(t)
  q.runs(build, { exit_code: 1, workers: 2, cpu_cores: 3.95 }, 1)
  const [, row] = await q.finished(q.launch(build, single))
  assert.deepEqual([row.workers, row.request_cores, row.samples], [1, 4, 0])
  assert.equal(row.demand_cores, 3.95)
  assert.equal(row.request_mib, 2048)
  assert.equal(row.claim_stats.mean_cores, 4)
})

test('waiter uses returned capacity while owners keep running', async t => {
  const q = fixture(t)
  q.sensor(0)
  const holds = [await q.holder('0'), await q.holder('1')]
  q.sensor(0, { available_mib: 7500 })
  const initial = q.status()
  assert.equal(initial.pool.reserved_cores, 10)
  assert.equal(initial.room_mib, 0)
  const job = q.launch(build)
  await job.until('cpu-wait')
  const [out, row] = await q.finished(job, 13000)
  assert.ok(holds.every(([job]) => job.running()))
  assert.equal(row.active, 2)
  assert.deepEqual([out, row.decision], ['pool 1 build -p=1', 'memory-tight'])
  const state = q.status()
  assert.equal(state.pool.reserved_cores, 0.5)
  assert.equal(state.reserved_mib, 256)
  for (const holder of holds) await q.release(holder)
  for (const [i, record] of q.records().slice(1).entries()) {
    assert.equal(record.workers, [7, 3][i])
    assert.ok(record.tree_samples >= 4)
    assert.ok(record.claim_stats.releases >= 1)
    assert.ok(record.claim_stats.mean_mib < record.request_mib)
    assert.ok(record.scan_stats.max_processes >= 1)
    assert.ok(record.usage_trace.length <= 32)
    assert.equal(record.partial_tree, false)
  }
})

test('failed reservation update preserves child and exit status', async t => {
  const q = fixture(t)
  const child = q.launch(held('owner'))
  await q.ready('owner')
  // Simulate a failed gate open only inside this temporary fixture.
  renameSync(q.path(gate), q.path('saved-gate'))
  mkdirSync(q.path(gate))
  await child.until('cannot update reservation', 10000)
  assert.ok(child.running())
  await q.release([child, 'owner'])
  assert.equal(q.last().partial_tree, true)
})

test('disabled history still reclaims without recording usage', async t => {
  const q = fixture(t)
  writeJson(q.config, { adaptive: { history: { enabled: false } } })
  const holder = await q.holder('untracked')
  try {
    await until(() => q.status().reserved_mib === 128, 'running reservation did not shrink', 10000, 300)
  } finally {
    await q.release(holder)
  }
  const row = q.last()
  for (const name of ['profile', 'family', 'usage_trace', 'peak_mib']) assert.ok(!(name in row))
})

test('VM and swap guide admission without a pressure sensor', async t => {
  const q = fixture(t)
  q.sensor(5, { memory: null })
  const [out, row] = await q.finished(q.launch(build))
  assert.equal(out, 'pool 7 build -p=7')
  assert.equal(row.memory_source, 'vm-swap')
  assert.equal(row.memory, null)
  q.sensor(5, { memory: null, swapouts: 150 })
  const child = q.launch(build)
  await child.until('recent-swapout')
  await sleep(80)
  await q.cancel(child)
  const cancelled = q.last()
  assert.ok(cancelled.swap_ms > 0)
  assert.equal(cancelled.swap_ms, cancelled.memory_ms)
  for (const summary of [q.status().recent_hour, q.review()]) {
    assert.equal(summary.unstarted_reasons.interrupted, 1)
    const parts = summary.waits.unstarted
    assert.ok(parts.swap_ms > 0)
    assert.equal(parts.swap_ms, parts.memory_ms)
  }
})

test('recovered sensor replaces the previous memory source', async t => {
  const q = fixture(t)
  q.sensor(95, { memory: null })
  const job = q.launch(build)
  await job.until('waiting (busy)')
  q.sensor(5)
  const [, row] = await q.finished(job, 3000)
  assert.equal(row.memory, 'normal')
  assert.ok(!('memory_source' in row))
  assert.ok(row.blocked.busy >= 1)
})

test('related command without exact history', async t => {
  const q = fixture(t)
  for (const arg of ['a', 'b', 'c']) await q.finished(q.launch([...build, arg]))
  const info = q.explain([...build, 'd'])
  assert.equal(info.reason, 'family-history')
  assert.equal(info.prediction.samples, 3)
  assert.equal(q.explain(['go', 'test', 'a']).prediction.samples, 0)
})

test('unknown memory and recent swap', async t => {
  const q = fixture(t)
  q.sensor(4, { available_mib: null })
  const [, row] = await q.finished(q.launch(build))
  assert.deepEqual([row.workers, row.decision], [1, 'memory-unknown'])
  q.sensor(4)
  await q.finished(q.launch(build))
  q.sensor(4, { swapouts: 128 })
  const job = q.launch(build)
  await job.until('recent-swapout')
  await q.cancel(job)
})

test('pressure cancellation', async t => {
  const q = fixture(t)
  for (const [cpu, settings, reason] of [
    [91, {}, 'busy'], [2, { thermal: 'critical' }, 'busy'], [2, { memory: 'critical' }, 'memory-critical'],
  ]) {
    q.sensor(cpu, settings)
    const job = q.launch(build)
    await job.until('waiting (' + reason + ')')
    await q.cancel(job)
  }
})
