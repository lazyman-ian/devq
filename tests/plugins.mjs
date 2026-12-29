// Plugin discovery, isolation and runtime effects with production devq.
import assert from 'node:assert/strict'
import { existsSync, mkdirSync, renameSync, unlinkSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { installed, touch, writeJson } from './support.mjs'

function project(t) {
  const { home, config, call } = installed(t)
  writeJson(config, { workers: 4 })
  const plugins = join(dirname(config), 'plugins.d')
  const repo = join(home, 'repo')
  const app = join(repo, 'app')
  mkdirSync(app, { recursive: true })
  mkdirSync(join(repo, '.git'))
  const marker = join(repo, 'package.json')
  writeJson(marker, {})
  function install(name, rule, { filename = name + '.json', ...settings } = {}) {
    const path = join(plugins, filename)
    writeJson(path, { version: 1, name, rules: [rule], ...settings })
    return path
  }
  const run = (args, opts) => call(args, { cwd: app, ...opts })
  return {
    plugins, repo, app, home, marker, install, run,
    explain: (...args) => JSON.parse(run(['--explain', '--', ...args])),
    budget: (limit = 4) => Math.min(limit, JSON.parse(run(['--show-policy'])).adaptive.pool_cores),
    listed: () => JSON.parse(run(['plugins', '--json'])).map(p => [p.name, p.enabled]),
  }
}

test('discovery order and isolation', t => {
  const { plugins, repo, listed, install, explain } = project(t)
  for (const dir of [dirname(plugins), join(repo, '.config/devq/plugins.d')]) {
    mkdirSync(dir, { recursive: true })
    writeFileSync(join(dir, 'other.json'), '{')
  }
  assert.deepEqual(listed(), [])
  const rule = { command: 'worker', max_workers: 2 }
  install('alpha', rule, { filename: '20-alpha.json' })
  install('zulu', rule, { filename: '10-zulu.json', enabled: false })
  writeFileSync(join(plugins, 'draft.json.bak'), '{')
  assert.deepEqual(listed(), [['zulu', false], ['alpha', true]])
  assert.deepEqual(explain('worker').plugins, ['alpha'])
})

test('matching requires all specified fields', t => {
  const { install, budget, explain, marker, app } = project(t)
  install('demo', { command: 'worker', args_prefix: ['test', 'unit'], marker: 'package.json', max_workers: 1 })
  const ceiling = budget()
  const report = explain('/tools/worker', 'test', 'unit', '--verbose')
  assert.deepEqual(report.plugins, ['demo'])
  assert.equal(report.worker_ceiling, 1)
  function unmatched(...args) {
    const other = explain(...args)
    assert.deepEqual([other.plugins, other.worker_ceiling], [[], ceiling], args.join(' '))
  }
  unmatched('worker2', 'test', 'unit')
  unmatched('worker', 'test')
  unmatched('worker', 'test', 'units')
  unmatched('worker', 'run', 'test', 'unit')
  unlinkSync(marker)
  touch(join(app, 'package.json'))
  unmatched('worker', 'test', 'unit')
})

test('conflicting limits and reload', t => {
  const { install, home, explain, budget } = project(t)
  const strict = { command: 'worker', max_workers: 1 }
  install('strict', strict)
  const path = install('loose', { args_prefix: ['test'], max_workers: 3 })
  function check(names, workers) {
    const report = explain('worker', 'test')
    assert.deepEqual(report.plugins.sort(), names)
    assert.equal(report.worker_ceiling, workers)
  }
  check(['loose', 'strict'], 1)
  install('strict', strict, { enabled: false })
  check(['loose'], budget(3))
  renameSync(path, join(home, 'loose.json'))
  check([], budget())
})

test('nested worker environment respects parent and smaller user limit', t => {
  const { install, app, home, run, budget } = project(t)
  const worker = join(app, 'worker')
  writeFileSync(worker, '#!/bin/sh\nprintf "%s %s" "$DEV_LIMIT_WORKERS" "$TEST_WORKERS_OVERRIDE"\n', { mode: 0o700 })
  install('demo', { command: 'worker', max_workers: 2, worker_env: ['TEST_WORKERS_OVERRIDE'] })
  const env = { DEV_LIMIT_ACTIVE: '1', DEV_LIMIT_LANE: 'pool', DEV_LIMIT_WORKERS: '4' }
  const limit = budget(2)
  assert.equal(run(['--', worker], { env }), [limit, limit].join(' '))
  env.TEST_WORKERS_OVERRIDE = '1'
  assert.equal(run(['--', worker], { env }).split(' ').at(-1), '1')
  env.DEV_LIMIT_WORKERS = '1'
  env.TEST_WORKERS_OVERRIDE = '8'
  assert.equal(run(['--', worker], { env }), '1 1')
  assert.ok(!existsSync(join(home, '.local/state')))
})

test('port isolation preserves Jest eligibility and the parent worker budget', t => {
  const { install, app, run, explain, budget } = project(t)
  install('ports', { marker: 'package.json', isolated_ports: true })
  install('pool', { command: 'pnpm', max_workers: 4, worker_env: ['APP_WORKERS'] })
  writeJson(join(app, 'package.json'), { scripts: { test: 'jest' } })
  const pnpm = join(app, 'pnpm')
  writeFileSync(pnpm, '#!/bin/sh\nprintf "%s\\n" "$DEV_LIMIT_WORKERS" "$APP_WORKERS" "$NODE_OPTIONS" "$@"\nexit 19\n', { mode: 0o700 })
  const env = { DEV_LIMIT_ACTIVE: '1', DEV_LIMIT_WORKERS: '2', APP_WORKERS: '1', NODE_OPTIONS: '--no-warnings' }
  for (const [pattern, shared] of [['ordinary', false], ['test:e2e', true]]) {
    const args = [pnpm, 'test', '-t', pattern]
    const plan = explain(...args)
    assert.equal(plan.history_runner, shared ? undefined : 'jest')
    assert.deepEqual(plan.locks, shared ? ['worktree'] : [])
    const [workers, appWorkers, options, ...argv] = run(['--', ...args], { env, code: 19 }).trimEnd().split('\n')
    assert.equal(Number(workers), budget(2))
    assert.equal(appWorkers, '1')
    assert.ok(options.startsWith('--no-warnings'))
    assert.equal(options.split('dev_limit_jest.cjs').length - 1, shared ? 0 : 1)
    assert.deepEqual(argv, args.slice(1))
  }
})

test('hook uses the payload cwd and skips wrapped calls', t => {
  const { install, app, home, run } = project(t)
  install('demo', { command: 'worker', args_prefix: ['test'], marker: 'package.json', hook: true })
  function hook(command, cwd) {
    const input = JSON.stringify({ tool_name: 'bash', tool_input: { command }, cwd })
    return JSON.parse(run(['--hook'], { cwd: home, input }))
  }
  assert.equal(hook('worker test', app).hookSpecificOutput.permissionDecision, 'deny')
  assert.deepEqual(hook('worker test', home), {})
  for (const cmd of ['worker info', 'devq -- worker test', 'dev-limit -- worker test']) {
    assert.deepEqual(hook(cmd, app), {})
  }
})

test('marker scopes port locks without removing device locks', t => {
  const { install, explain, marker } = project(t)
  install('ports', { marker: 'package.json', isolated_ports: true })
  assert.deepEqual(explain('pnpm', 'test:e2e').locks, ['worktree'])
  assert.equal(explain('pnpm', 'test:e2e').machine_lock_rule, undefined)
  assert.equal(explain('xcrun', 'simctl', 'list').lane, 'pool')
  assert.deepEqual(explain('xcrun', 'simctl', 'boot', 'Example').locks, ['worktree', 'ios-simulator'])
  assert.equal(explain('xcrun', 'simctl', 'boot', 'Example').machine_lock_rule, undefined)
  assert.ok(explain('xcrun', 'simctl', 'spawn', 'booted', 'tool').locks.includes('machine'))
  assert.equal(explain('xcrun', 'simctl', 'spawn', 'booted', 'tool').machine_lock_rule, 'device')
  assert.equal(explain('playwright', 'test').machine_lock_rule, 'browser')
  unlinkSync(marker)
  assert.deepEqual(explain('pnpm', 'test:e2e').locks, ['machine'])
  assert.equal(explain('pnpm', 'test:e2e').machine_lock_rule, 'shared-service')
})

test('rule trace is opt-in and keeps each matching source and residual lock', t => {
  const { install, run, app, home } = project(t)
  install('caps', { command: 'pnpm', max_workers: 4 }, { rules: [
    { command: 'missing', max_workers: 1 },
    { command: 'pnpm', max_workers: 3, hook: true },
    { command: 'pnpm', max_workers: 1, worker_env: ['APP_WORKERS'] },
  ] })
  install('ports', { marker: 'package.json', isolated_ports: true })
  const why = args => JSON.parse(run(['why', '--json', '--rules', '--', ...args]))
  const args = ['pnpm', 'test:e2e']
  const plain = JSON.parse(run(['why', '--json', '--', ...args]))
  const traced = why(args)
  assert.equal(plain.rule_trace, undefined)
  assert.equal(traced.worker_ceiling, 1)
  assert.deepEqual(traced.rule_trace, {
    version: 1,
    sources: [
      { plugin: 'caps', rule: 2, effects: ['max_workers', 'hook'] },
      { plugin: 'caps', rule: 3, effects: ['max_workers', 'worker_env'] },
      { plugin: 'ports', rule: 1, effects: ['isolated_ports'] },
    ],
    resources: [{ rule: 'shared-service', result: 'worktree' }],
  })
  for (const key of ['lane', 'kind', 'tool', 'locks', 'plugins', 'reason', 'worker_ceiling', 'worker_env',
    'machine_lock_rule', 'history_runner', 'required_cores', 'settled_cores']) assert.deepEqual(traced[key], plain[key], key)
  const mixed = why(['bash', '-lc', 'pnpm test:e2e && playwright test --ui'])
  assert.deepEqual(mixed.locks, ['worktree', 'machine'])
  assert.deepEqual(mixed.rule_trace.resources, [
    { rule: 'shared-service', result: 'worktree' }, { rule: 'browser', result: 'machine' },
  ])
  assert.ok(!JSON.stringify(mixed.rule_trace).includes(home))
  assert.ok(!JSON.stringify(mixed.rule_trace).includes('package.json'))
  const sentinel = join(app, 'started')
  const stub = join(app, 'example')
  writeFileSync(stub, '#!/bin/sh\ntouch started\n', { mode: 0o700 })
  for (const target of [stub, 'missing']) {
    assert.deepEqual(why([target]).rule_trace.resources, [])
    assert.ok(!existsSync(sentinel))
  }
})

test('reject invalid configuration', t => {
  const { plugins, install, run } = project(t)
  mkdirSync(plugins)
  const bad = join(plugins, 'broken.json')
  writeFileSync(bad, '{')
  run(['plugins', '--json'], { code: 64 })
  unlinkSync(bad)
  for (const rule of [{ max_workers: 1 }, { marker: 'package.json', hook: true }]) {
    install('bad', rule)
    run(['plugins', '--json'], { code: 64 })
  }
})

test('reject duplicate names', t => {
  const { install, run } = project(t)
  const rule = { command: 'worker', max_workers: 2 }
  install('demo', rule)
  install('demo', rule, { filename: 'copy.json' })
  run(['plugins', '--json'], { code: 64 })
  run(['--explain', '--', 'worker'], { code: 64 })
})
