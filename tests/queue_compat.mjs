// Lifecycle probes for the fixture binary with isolated locks, sensors and HOME.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, statSync, symlinkSync, unlinkSync, writeFileSync } from 'node:fs'
import { cpus } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { setTimeout as sleep } from 'node:timers/promises'
import { devq, invoke, queue, touch, until, writeJson } from './support.mjs'

const exclusive = { mode: '--exclusive' }
const machine = 'dev-limit-shared.lock'
const node = process.execPath
const read = path => readFileSync(path, 'utf8')
const hold = [node, '-e', `
  const fs = require('node:fs')
  fs.writeFileSync(process.argv[1], process.env.DEV_LIMIT_WORKERS + process.env.VITEST_MAX_FORKS)
  const poll = setInterval(() => { if (fs.existsSync(process.argv[2])) clearInterval(poll) }, 10)
`]

test('terminal colors use the ANSI palette and never decorate machine reports', t => {
  const q = queue(t)
  // Short subcommands depend on argv[0]. The fixture may have another name.
  const cli = join(q.root, 'devq')
  symlinkSync(devq, cli)
  q.sensor(95, { thermal: 'serious', memory: 'critical' })
  function terminal(args, extra = {}, cols = 90) {
    const env = { ...q.env, TERM: 'xterm-256color', ...extra }
    // BSD script can echo the input EOF as ^D followed by two backspaces.
    return execFileSync('/usr/bin/script', [
      '-q', '/dev/null', '/bin/sh', '-c', 'stty cols "$1"; shift; exec "$@"',
      'sh', String(cols), cli, ...args,
    ], { cwd: q.root, env, stdio: ['ignore', 'pipe', 'pipe'], encoding: 'utf8', timeout: 5000 })
      .replace(/^\^D\x08\x08/, '')
  }
  const status = terminal(['status', '--once'])
  assert.match(status, /\x1b\[1;36mdevq/)
  assert.match(status, /\x1b\[32m0 active/)
  assert.match(status, /\x1b\[33mserious/)
  assert.match(status, /\x1b\[31mcritical/)
  assert.match(status, /░{12}/)
  assert.doesNotMatch(terminal(['status', '--once'], {}, 48), /[█░]/)
  for (const extra of [{ NO_COLOR: '1' }, { CLICOLOR: '0' }]) {
    assert.doesNotMatch(terminal(['status', '--once'], extra), /\x1b/)
  }
  assert.doesNotMatch(terminal(['status'], { TERM: 'dumb' }), /\x1b/)
  assert.doesNotMatch(invoke(['status'], { program: cli, cwd: q.root, env: q.env }), /[\x1b█░]/)
  assert.equal(JSON.parse(terminal(['status', '--json'])).memory, 'critical')
  assert.equal(JSON.parse(terminal(['status'], { DEVQ_OUTPUT: 'agent' })).memory, 'critical')
  assert.equal(JSON.parse(terminal(['why', '--', 'cargo', 'test'], { DEVQ_OUTPUT: 'agent' })).lane, 'pool')
})

test('interactive status samples live pressure and restores the terminal on q and Ctrl-C', async t => {
  const q = queue(t)
  const cli = join(q.root, 'devq')
  symlinkSync(devq, cli)
  const now = Date.now() / 1000
  mkdirSync(join(q.home, '.local/state/dev-limit'), { recursive: true })
  writeFileSync(q.log, [[300, 150], [4000, 2300], [5000, null], [90000, 59000]].map(([age, wait]) =>
    JSON.stringify({ lane: 'pool', queued_at: now - age - 90, finished_at: now - age,
      wait_ms: wait ?? 5000, run_ms: wait === null ? null : 1000 })).join('\n') + '\n')
  const reportJson = q.status()
  assert.equal(reportJson.recent_hour.started.count, 1)
  assert.equal('recent_day' in reportJson, false)
  const redirected = q.terminal(['/bin/sh', '-c', 'exec "$@" </dev/null', 'sh', cli, 'status'])
  const report = await redirected.finish(0, 5000)
  assert.match(report, /active/)
  assert.doesNotMatch(report, /\x1b\[\?1049h/)
  for (const args of [['status'], []]) {
    q.sensor(20)
    const term = q.terminal([
      '/bin/sh', '-c', 'stty rows 24 cols 80; "$@" && stty -a', 'sh', cli, ...args,
    ], { NO_COLOR: '1', DEVQ_ASCII: args.length ? '0' : '1' })
    const see = async text => {
      await until(() => term.out.includes(text) || !term.running(), 'missing ' + text, 8000)
      assert.ok(term.out.includes(text), term.err || term.out)
    }
    await see('normal')
    await see('q  Quit')
    assert.match(term.out, /Last hour\s+1\s+150ms\s+150ms\s+0/)
    assert.match(term.out, /Last 24h\s+2\s+2\.3s\s+2\.3s\s+1/)
    assert.match(term.out, /\x1b\[\?1049h/)
    if (args.length) {
      q.sensor(95, { memory: 'critical' })
      await see('critical')
      assert.equal(term.out.split('q  Quit').length, 2, 'unchanged footer redrawn')
      term.send('\x0c')
      await until(() => term.out.split('q  Quit').length >= 3, 'Ctrl-L did not repaint', 8000)
    }
    term.send(args.length ? 'q' : '\x03')
    await see('\x1b[?1049l')
    const out = await term.finish(0, 5000)
    assert.match(out, /devq/)
    assert.match(out, /active/)
    assert.match(out, /waiting/)
    if (!args.length) assert.match(out, /\* LIVE/)
    assert.doesNotMatch(out, /\x1b\[[0-9;]*[1-9][0-9;]*m/)
    assert.match(out, /\x1b\[\?25l[\s\S]*\x1b\[\?25h/)
    assert.match(out, /\sicanon\s/)
    assert.match(out, /\secho\s/)
  }
})

test('detached status cannot take over an inherited terminal', async t => {
  const q = queue(t)
  const cli = join(q.root, 'devq')
  symlinkSync(devq, cli)
  // Retain the TTY descriptors but run devq in a different session.
  const term = q.terminal([node, '-e', `
    const { spawnSync } = require('node:child_process')
    for (const flags of [[], ['--watch']]) {
      const result = spawnSync(process.argv[1], ['status', ...flags], {
        detached: true, stdio: 'inherit', killSignal: 'SIGINT', timeout: 3000,
      })
      console.log(flags.length ? 'stream' : 'snapshot', result.error?.code ?? result.status)
    }
  `, cli], { NO_COLOR: '1' })
  const out = await term.finish(0, 10000)
  assert.match(out, /snapshot 0/)
  assert.match(out, /stream ETIMEDOUT/)
  assert.ok(out.match(/active/g)?.length >= 3)
  assert.doesNotMatch(out, /\x1b\[\?1049h|\x1b\[\?25l/)
})

test('exclusive honors CPU history for the same command', async t => {
  const q = queue(t)
  const helper = join(q.root, 'budget.cjs')
  writeFileSync(helper, 'console.log(process.env.DEV_LIMIT_LANE, process.env.DEV_LIMIT_WORKERS)')
  const args = [node, helper]
  q.sensor(80)
  assert.equal(q.explain(args).kind, 'other')
  q.runs(args, { cpu_cores: 2.1 }, 1)
  const child = q.launch(args, exclusive)
  assert.equal((await child.finish()).trim(), 'pool 1')
  assert.match(child.err, /decision=predicted-cpu/)
})

test('live admission counts holes and inherits worker limits', async t => {
  const q = queue(t)
  q.sensor(15)
  const path = key => join(q.root, key)
  const launch = key => q.launch([devq, '--', ...hold, key, 'go' + key])
  async function release(key, child) {
    touch(path('go' + key))
    await child.finish()
  }
  const a = launch('a')
  await q.ready(path('a'))
  const b = launch('b')
  await q.ready(path('b'))
  assert.equal(read(path('a')), '33')
  const c = launch('c')
  await q.ready(path('c'))
  assert.equal(read(path('c')), '22')
  q.sensor(95)
  await release('a', a)
  const d = launch('d')
  await sleep(450)
  assert.ok(!existsSync(path('d')))
  await release('b', b)
  await sleep(250)
  assert.ok(!existsSync(path('d')))
  q.sensor(75)
  await release('c', c)
  await q.ready(path('d'))
  assert.equal(read(path('d')), '11')
  await release('d', d)
  assert.deepEqual(q.records().map(r => r.workers), [3, 3, 2, 1])
  assert.deepEqual(q.records().map(r => r.decision), ['balanced', 'balanced', 'balanced', 'warm'])
})

test('different repositories share one queue', async t => {
  const q = queue(t)
  q.sensor(0, { available_mib: 6144 })
  const [a, b, ready, release, second] = ['repo-a', 'repo-b', 'ready', 'release', 'second'].map(n => join(q.root, n))
  mkdirSync(a)
  mkdirSync(b)
  const first = q.launch([...hold, ready, release], { cwd: a })
  await q.ready(ready)
  const other = q.launch(['/usr/bin/touch', second], { cwd: b })
  await sleep(250)
  assert.ok(other.running() && !existsSync(second))
  touch(release)
  await first.finish()
  await other.finish()
  assert.ok(existsSync(second))
})

test('exit status and worker environment', async t => {
  const q = queue(t)
  const job = q.launch([node, '-e', `
    const keys = ['TURBO_CONCURRENCY','VITEST_MAX_FORKS','VITEST_MAX_THREADS','JEST_MAX_WORKERS']
    console.log(JSON.stringify(keys.map(k => process.env[k])))
    process.exitCode = 23
  `])
  assert.deepEqual(JSON.parse(await job.finish(23)), ['3', '3', '3', '3'])
})

test('Git hook preserves stdin, argv and exit code', t => {
  const q = queue(t)
  const script = join(q.root, 'pre-push')
  writeFileSync(script, '#!/bin/sh\nprintf "%s\\n" "$@"\n/bin/cat\nexit 39\n', { mode: 0o700 })
  const refs = 'refs/heads/main ' + 'a'.repeat(40) + ' refs/heads/main ' + 'b'.repeat(40) + '\n'
  const out = invoke(['--git-hook', '--', script, 'origin', 'path with spaces'],
    { cwd: q.root, env: q.env, input: refs, code: 39 })
  assert.equal(out, 'origin\npath with spaces\n' + refs)
  assert.deepEqual(q.records().map(r => [r.lane, r.exit_code]), [['pool', 39]])
})

test('resource waiters do not claim memory', async t => {
  const q = queue(t)
  q.sensor(0, { available_mib: 8192 })
  const launch = (key, args = [], options) => q.launch([...hold, 'ready' + key, 'go' + key, ...args], options)
  const ready = key => join(q.root, 'ready' + key)
  const jobs = [launch('a', ['scripts/e2e-local.sh'])]
  await q.ready(ready('a'))
  jobs.push(launch('b', ['pnpm test:e2e']), launch('c', [], exclusive))
  await sleep(600)
  assert.ok(!existsSync(ready('b')) && !existsSync(ready('c')))
  // Jobs waiting on the shared lock leave room for one more ordinary job.
  jobs.push(launch('d'))
  await q.ready(ready('d'))
  jobs.push(launch('e'))
  await sleep(600)
  assert.ok(!existsSync(ready('e')))
  for (const key of 'abcde') touch(join(q.root, 'go' + key))
  for (const job of jobs) await job.finish(0, 5000)
  assert.deepEqual(new Set(q.records().map(r => r.slot)), new Set([1, 2]))
})

function locks(q, args, cwd, mode) {
  return q.explain(args, { cwd, mode }).fixture_locks
}

test('only jobs sharing ports or a device take a lock', t => {
  const q = queue(t)
  for (const [args, mode] of [
    [['bash', 'scripts/e2e/run.sh']], [['git', 'push']], [['pre-push'], '--exclusive'],
    [['pytest', 'tests/test_db.py'], '--exclusive'], [['bash', '-lc', 'pnpm drive:web']],
  ]) assert.deepEqual(locks(q, args, q.root, mode), [machine])
  for (const [args, mode] of [
    [['pnpm', 'verify']], [['/x/source/pre-commit'], '--exclusive'], [['vitest', 'run']],
  ]) assert.deepEqual(locks(q, args, q.worktree('w' + args[0].replaceAll('/', '')), mode), [])
})

test('a worktree with its own ports shares them with no other', t => {
  const q = queue(t)
  const a = q.worktree('a'), b = q.worktree('b'), old = q.worktree('old', false)
  for (const [args, mode] of [
    [['bash', 'scripts/push-gate.sh']], [['git', 'push', '-u', 'origin', 'x']],
    [['/x/source/pre-push'], '--exclusive'], [['pnpm', 'test:e2e', 'account.spec.ts']],
    [['bash', '-lc', 'cd app && pnpm test:accept']], [['bash', 'scripts/prepush.sh']],
  ]) {
    const own = locks(q, args, a, mode)
    assert.equal(own.length, 1)
    assert.notDeepEqual(own, [machine])
    assert.deepEqual(own, locks(q, args, join(a, 'app'), mode))
    assert.notDeepEqual(own, locks(q, args, b, mode))
    assert.deepEqual(locks(q, args, old, mode), [machine])
  }
})

test('devices, direct Playwright and exclusive jobs stay alone on the machine', t => {
  const q = queue(t)
  const a = q.worktree('a')
  const gate = locks(q, ['bash', 'scripts/push-gate.sh'], a)
  for (const [args, mode] of [
    [['bash', 'scripts/e2e/run.sh']], [['pnpm', 'e2e:local', 'web']],
    [['pnpm', 'exec', 'playwright', 'test']], [['agent-device', 'open']],
    [['bash', '-lc', 'pnpm test:e2e && xcrun simctl list']], [['pytest', 'tests/test_db.py'], '--exclusive'],
  ]) assert.deepEqual(locks(q, args, a, mode), [...gate, machine])
})

test('Playwright never raises project concurrency or loads configuration itself', async t => {
  const q = queue(t, { config: { workers: 3, adaptive: { history: { enabled: false } } } })
  const tool = join(q.root, 'playwright')
  writeFileSync(tool, '#!' + node + '\nconsole.log(JSON.stringify(process.argv.slice(2)))\n', { mode: 0o700 })
  const delivered = async (...args) => JSON.parse(await q.launch([tool, 'test', ...args]).finish())
  const max = Math.min(3, Math.max(1, Math.floor(cpus().length / 2)))
  assert.ok((await delivered()).includes('--workers=' + max))
  for (const ext of ['ts', 'cjs', 'mjs', 'js', 'cts', 'mts']) {
    const config = join(q.root, 'playwright.config.' + ext)
    writeFileSync(config, "require('fs').writeFileSync('loaded','yes')\nmodule.exports={workers:1}\n")
    assert.deepEqual(await delivered('foo', '--', 'bar'), ['test', 'foo', '--workers=1', '--', 'bar'])
    assert.ok(!existsSync(join(q.root, 'loaded')))
    unlinkSync(config)
  }
})

test('browser sharing requires isolation and preserves machine exclusion', async t => {
  const q = queue(t)
  const a = q.worktree('browser-a'), b = q.worktree('browser-b')
  const tool = join(q.root, 'playwright')
  writeFileSync(tool, '#!' + node + '\n' + `
    const fs = require('node:fs')
    const file = process.argv[3]
    fs.writeFileSync(file, '')
    const poll = setInterval(() => { if (fs.existsSync(file + '.go')) clearInterval(poll) }, 20)
  `, { mode: 0o700 })
  for (const cwd of [a, b]) touch(join(cwd, '.devq/isolated-browser'))
  const args = [tool, 'test']
  const shared = ['worktree', 'browser-shared'], alone = ['worktree', 'machine']
  assert.deepEqual(q.explain(args, { cwd: a }).locks, shared)
  for (const extra of ['--ui', '--debug', '--config=elsewhere', '--output=/tmp/test']) {
    assert.deepEqual(q.explain([...args, extra], { cwd: a }).locks, alone)
  }
  const x = q.launch([...args, 'first'], { cwd: a })
  const y = q.launch([...args, 'other'], { cwd: b })
  await q.ready(join(a, 'first'))
  await q.ready(join(b, 'other'))
  assert.equal(q.status().machine_shared, true)
  const z = q.launch([...args, 'same'], { cwd: a })
  const solo = q.launch([...args, 'exclusive'], exclusive)
  await sleep(180)
  assert.ok(!existsSync(join(a, 'same')) && !existsSync(join(q.root, 'exclusive')))
  for (const [cwd, name] of [[a, 'first'], [b, 'other'], [a, 'same'], [q.root, 'exclusive']]) {
    touch(join(cwd, name + '.go'))
  }
  for (const child of [x, y, z, solo]) await child.finish(0, 6000)
  writeJson(join(q.home, '.config/devq/plugins.d/ports.json'), {
    version: 4, name: 'ports', rules: [{ when: {marker: 'ports.mjs'}, require: {isolated_ports: true} }],
  })
  touch(join(a, 'ports.mjs'))
  unlinkSync(join(a, '.devq/isolated-browser'))
  const wrapped = ['node', '../ports.mjs', '--', 'playwright', 'test']
  const cwd = join(a, 'app')
  assert.deepEqual(q.explain(wrapped, { cwd }).locks, shared)
  assert.deepEqual(q.explain(wrapped, { cwd, ...exclusive }).locks, alone)
  assert.deepEqual(q.explain(['node', 'other.mjs', ...wrapped.slice(2)], { cwd: a }).locks, alone)
  q.env.E2E_WEB_PORT = '3100'
  assert.deepEqual(q.explain(wrapped, { cwd }).locks, alone)
})

test('worktree scope follows the command destination', t => {
  const q = queue(t)
  const a = q.worktree('a'), b = q.worktree('b')
  const there = locks(q, ['pnpm', 'test:e2e'], b)
  for (const cmd of ['cd ' + b + '/app && pnpm test:e2e', 'pnpm -C ' + b + '/app test:e2e', 'cd ../b && pnpm test:e2e']) {
    assert.deepEqual(locks(q, ['bash', '-lc', cmd], a), there)
  }
  for (const cmd of ['cd $W && pnpm test:e2e', 'cd ' + b + ' && pnpm test:e2e; cd ' + a + ' && pnpm test:e2e']) {
    assert.ok(locks(q, ['bash', '-lc', cmd], a).includes(machine))
  }
})

test('gates overlap across worktrees but serialize within one', async t => {
  const q = queue(t)
  const a = q.worktree('a'), b = q.worktree('b')
  const path = key => join(q.root, key)
  const gate = (key, cwd) => q.launch([...hold, path('ready' + key), path('go' + key), 'push-gate'], { cwd })
  const jobs = [gate('x', a), gate('y', b)]
  await q.ready(path('readyx'))
  await q.ready(path('readyy'))
  jobs.push(gate('z', join(a, 'app')))
  await sleep(600)
  assert.ok(!existsSync(path('readyz')))
  for (const key of 'xyz') touch(path('go' + key))
  for (const job of jobs) await job.finish(0, 5000)
})

test('nested job inherits the budget and only the outer job is timed', async t => {
  const q = queue(t)
  const child = q.launch([devq, '--exclusive', '--', node, '-e', 'console.log(process.env.DEV_LIMIT_LANE)'],
    { mode: '--single' })
  assert.equal((await child.finish()).trim(), 'pool')
  assert.equal(q.records().length, 1)
})

test('queue teardown closes live children before removing their working directory', async () => {
  const cleanup = []
  const q = queue({ after: fn => cleanup.push(fn) })
  const child = q.launch([...hold, 'start', 'go'], { mode: '--single' })
  try {
    await q.ready(join(q.root, 'start'))
    await cleanup.shift()()
    assert.equal(child.running(), false)
    assert.ok(!existsSync(q.root))
  } finally {
    for (const stop of cleanup) await stop()
  }
})

test('direct termination forwards and records the signal', async t => {
  const q = queue(t)
  const child = q.launch([...hold, 'start', 'go'], { mode: '--single' })
  await q.ready(join(q.root, 'start'))
  child.child.kill('SIGTERM')
  await child.finish(143)
  assert.equal(q.records().length, 1)
  const [row] = q.records()
  assert.equal(row.signal, 15)
  assert.notEqual(row.run_ms, null)
})

test('log falls back to a private file', async t => {
  const q = queue(t)
  touch(join(q.home, '.local'))
  const log = join(q.root, 'dev-limit-timings.jsonl')
  await q.launch(['/usr/bin/true']).finish()
  const row = JSON.parse(read(log))
  assert.deepEqual([row.lane, row.exit_code], ['pool', 0])
  assert.ok(!existsSync(q.log))
  assert.equal(statSync(log).mode & 0o777, 0o600)
})

test('empty legacy command fails without running anything', t => {
  const q = queue(t)
  const legacy = join(q.root, 'dev-limit')
  symlinkSync(devq, legacy)
  invoke([], { cwd: q.root, env: q.env, program: legacy, code: 64 })
  assert.ok(!existsSync(q.log))
})

test('interruption releases the queue', async t => {
  const q = queue(t)
  const first = q.launch([...hold, 'ready', 'go'])
  await q.ready(join(q.root, 'ready'))
  process.kill(-first.child.pid, 'SIGTERM')
  await first.finish(143)
  await q.launch(['/usr/bin/true']).finish()
})
