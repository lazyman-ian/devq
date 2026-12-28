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
  assert.equal(explain('xcrun', 'simctl', 'list').lane, 'pool')
  assert.deepEqual(explain('xcrun', 'simctl', 'boot', 'Example').locks, ['worktree', 'ios-simulator'])
  assert.ok(explain('xcrun', 'simctl', 'spawn', 'booted', 'tool').locks.includes('machine'))
  unlinkSync(marker)
  assert.deepEqual(explain('pnpm', 'test:e2e').locks, ['machine'])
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
