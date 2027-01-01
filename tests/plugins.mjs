// Plugin discovery, isolation and runtime effects with production devq.
import assert from 'node:assert/strict'
import { existsSync, mkdirSync, renameSync, symlinkSync, unlinkSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { grantedWorkers, installed, touch, writeJson } from './support.mjs'

function row({command, args_prefix, marker, arg_before_separator, ...require}) {
  return { when: {command, args_prefix, marker, arg_before_separator}, require }
}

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
    writeJson(path, { version: 4, name, ...settings, rules: (settings.rules ?? [rule]).map(row) })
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

test('plugins check reads only the candidate set, even if installed rules are broken', t => {
  const { plugins, app, home, install, run, listed } = project(t)
  const rule = { command: 'worker', marker: 'absent', max_workers: 2 }
  const draft = join(app, 'new rules')
  const args = ['plugins', 'check', 'new rules']
  const check = () => JSON.parse(run([...args, '--json']))
  writeJson(join(draft, '20-a.json'), { version: 4, name: 'a', rules: [row(rule)] })
  writeJson(join(draft, '10-z.json'), { version: 4, name: 'z', enabled: false, rules: [row(rule)] })
  writeFileSync(join(draft, 'ignored.json.bak'), '{')
  const expected = [
    { version: 4, name: 'z', enabled: false, rules: 1 },
    { version: 4, name: 'a', enabled: true, rules: 1 },
  ]
  assert.deepEqual(check(), expected)
  assert.equal(existsSync(plugins), false)
  install('a', { command: 'worker', max_workers: 1 })
  assert.deepEqual(check(), expected)
  assert.deepEqual(listed(), [['a', true]])
  writeFileSync(join(plugins, 'bad.json'), '{')
  writeFileSync(join(dirname(plugins), 'config.json'), '{')
  assert.match(run(args), /plugins check[\s\S]*new rules/)
  assert.deepEqual(JSON.parse(run(args, { env: { DEVQ_OUTPUT: 'agent' } })), expected)
  run(['plugins', '--json'], { code: 64 })
  assert.equal(existsSync(join(home, '.local/state')), false)
})

test('only v4 plugins can be checked, listed or used, even when disabled', t => {
  const { plugins, install, run } = project(t)
  const rule = { command: 'worker', hook: true }
  install('current', rule)
  assert.match(run(['plugins']), /current.*v4/)
  for (const version of [1, 2, 3, 5]) {
    install('other', rule, { version, enabled: false })
    for (const args of [['plugins', 'check', plugins, '--json'], ['plugins', '--json'],
      ['why', '--json', '--', 'worker'], ['--hook']]) {
      assert.equal(run(args, { code: 64, input: '{}' }), '')
    }
  }
})

test('plugins check rejects an invalid set without reporting partial success', t => {
  const { app, run, listed } = project(t)
  const dir = join(app, 'candidate')
  const reject = (...args) => assert.equal(run(['plugins', 'check', ...args], { code: 64 }), '')
  reject()
  reject('--json')
  reject(dir)
  mkdirSync(dir)
  assert.deepEqual(JSON.parse(run(['plugins', 'check', dir, '--json'])), [])
  reject(dir, '--json', '--json')
  reject(dir, '--', 'true')
  const link = join(app, 'link')
  symlinkSync(dir, link)
  reject(link + '/')
  const first = join(dir, 'a.json')
  const other = join(dir, 'b.json')
  const valid = { version: 4, name: 'demo', rules: [row({ command: 'worker', max_workers: 2 })] }
  writeJson(first, valid)
  reject(first)
  for (const invalid of [valid,
    { ...valid, name: 'other', rules: [row({ marker: '../foo', isolated_ports: true })] }]) {
    writeJson(other, invalid)
    reject(dir, '--json')
  }
  const json = JSON.stringify({ ...valid, name: 'other' })
  writeFileSync(other, json.padEnd(65536))
  assert.equal(JSON.parse(run(['plugins', 'check', dir, '--json'])).length, 2)
  writeFileSync(other, json.padEnd(65537))
  reject(dir)
  unlinkSync(other)
  const external = join(app, 'external.json')
  writeFileSync(external, json)
  symlinkSync(external, other)
  reject(dir)
  assert.deepEqual(listed(), [])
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
  const ceiling = budget(2)
  const first = run(['--', worker], { env })
  const grant = grantedWorkers(home, ceiling)
  assert.equal(first, [grant, grant].join(' '))
  env.TEST_WORKERS_OVERRIDE = '1'
  const capped = run(['--', worker], { env })
  assert.equal(capped, [grantedWorkers(home, ceiling, 1), 1].join(' '))
  env.DEV_LIMIT_WORKERS = '1'
  env.TEST_WORKERS_OVERRIDE = '8'
  assert.equal(run(['--', worker], { env }), '1 1')
  assert.equal(grantedWorkers(home, 1, 2), 1)
})

test('port isolation preserves Jest eligibility and the parent worker budget', t => {
  const { install, app, home, run, explain, budget } = project(t)
  install('ports', { marker: 'package.json', isolated_ports: true })
  install('pool', { command: 'pnpm', max_workers: 4, worker_env: ['APP_WORKERS'] })
  writeJson(join(app, 'package.json'), { scripts: { test: 'jest' } })
  const pnpm = join(app, 'pnpm')
  writeFileSync(pnpm, '#!/bin/sh\nprintf "%s\\n" "$DEV_LIMIT_WORKERS" "$APP_WORKERS" "$NODE_OPTIONS" "$@"\nexit 19\n', { mode: 0o700 })
  const env = { DEV_LIMIT_ACTIVE: '1', DEV_LIMIT_WORKERS: '2', APP_WORKERS: '1', NODE_OPTIONS: '--no-warnings' }
  const ceiling = budget(2)
  for (const [i, [pattern, shared]] of [['ordinary', false], ['test:e2e', true]].entries()) {
    const args = [pnpm, 'test', '-t', pattern]
    const plan = explain(...args)
    assert.equal(plan.history_runner, shared ? undefined : 'jest')
    assert.deepEqual(plan.locks, shared ? ['worktree'] : [])
    const [workers, appWorkers, options, ...argv] = run(['--', ...args], { env, code: 19 }).trimEnd().split('\n')
    assert.equal(Number(workers), grantedWorkers(home, ceiling, i))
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

test('registered capabilities validate drafts and add constraints to the same plan', t => {
  const { plugins, install, run } = project(t)
  const fields = JSON.parse(run(['plugins', 'capabilities', '--json']))
  for (const field of ['worker_env', 'max_workers', 'isolated_ports', 'hook', 'locks', 'quotas', 'budget']) {
    assert.ok(fields.some(c => c.field === field && c.provider === 'devq'), field)
  }
  const rule = { command: 'worker', locks: [{ key: 'tcp:080', access: 'exclusive' }],
    budget: { min: 1, max: 3, mib: 512 }, max_workers: 2 }
  const file = install('suite', rule)
  const preview = (...args) => JSON.parse(run(['why', '--json', '--rules', ...args, '--', 'worker']))
  const report = preview('--share', 'tcp:80')
  assert.equal(report.plan.locks['tcp:80'], 'exclusive')
  assert.deepEqual(report.plan.budget, { min: 1, max: 2, mib: 512 })
  assert.deepEqual(report.rule_trace.sources, [{ plugin: 'suite', rule: 1, effects: ['max_workers', 'locks', 'budget'] }])
  run(['why', '--budget', '3:4:256', '--', 'worker'], { code: 64 })
  install('suite', { command: 'worker', locks: rule.locks })
  assert.ok(preview().plan.budget, 'a plugin lock must retain automatic budgeting')
  for (const bad of [
    { locks: [{ key: 'udp:0', access: 'exclusive' }] },
    { locks: [{ key: 'a', access: 'read' }] },
    { quotas: [{ pool: 'a', purpose: 'build', count: 0 }] },
    { budget: { min: 2, max: 1, mib: 512 } },
    { budget: { min: 1, max: 1, mib: 0 } },
    { budget: { min: 1, max: 1, mib: 1, grant: true } },
    { budget: { min: 2, max: 3, mib: 128 }, max_workers: 1 },
    { locks: [] }, { quotas: [] }, { unregistered: true },
    { arg_before_separator: '--', hook: true }, { arg_before_separator: null, hook: true },
  ]) {
    install('suite', { command: 'worker', ...bad }, { enabled: false })
    run(['plugins', 'check', plugins], { code: 64 })
  }
  for (const fields of ['"when":{"command":"worker"},"require":{"hook":true,"hook":false}',
    '"when":{"command":"worker","command":"other"},"require":{"hook":true}',
    '"when":{"command":"worker"},"require":{"budget":{"min":1,"min":2,"max":3,"mib":256}}']) {
    writeFileSync(file, '{"version":4,"name":"suite","rules":[{' + fields + '}]}')
    run(['plugins', 'check', plugins], { code: 64 })
  }
  run(['plugins', 'capabilities', '--json'])
})

test('argument conditions respect the tool boundary in the hook and scheduler', t => {
  const { install, run } = project(t)
  install('compile', { command: 'build-tool', args_prefix: ['test'], arg_before_separator: '--no-run',
    hook: true, max_workers: 1 })
  for (const [tail, match] of [
    [['test', '--manifest-path', 'a', '--no-run'], true],
    [['test', '--manifest-path', 'other', '--no-run', '--', 'x'], true],
    [['test', '--manifest-path', 'a', '--', '--no-run'], false],
    [['test', '--no-run-more'], false],
    [['run', '--no-run'], false],
  ]) {
    const args = ['build-tool', ...tail]
    const view = JSON.parse(run(['why', '--json', '--rules', '--', ...args]))
    assert.deepEqual(view.plugins, match ? ['compile'] : [])
    const input = JSON.stringify({ tool_name: 'Bash', tool_input: { command: args.join(' ') } })
    const decision = JSON.parse(run(['--hook'], { input }))
    assert.equal(decision.hookSpecificOutput?.permissionDecision === 'deny', match)
  }
})

test('policy objects require named fields in both candidate and installed files', t => {
  const {plugins, run} = project(t)
  const when = {command:'build'}
  const rule = {when, require:{hook:true}}
  const table = row => ({version:4, name:'suite', rules:[row]})
  for (const invalid of [
    [4,'suite',true,{},[rule]],
    table([when, rule.require]),
    table({when, require:{locks:[['suite','exclusive']]}}),
    table({when, require:{quotas:[['browser','test',1]]}}),
    table({when, require:{budget:[1,2,128]}}),
  ]) {
    writeJson(join(plugins,'table.json'), invalid)
    run(['plugins','check',plugins,'--json'], {code:64})
    run(['plugins','--json'], {code:64})
  }
})

test('decision tables collect matching rows and validate every template before use', t => {
  const {plugins, run} = project(t)
  const file = join(plugins, 'table.json')
  const base = {version: 4, name: 'suite', templates: {small: {max_workers: 2, worker_env: ['SUITE_WORKERS']}},
    rules: [
      {when: {command: 'build'}, require: 'small'},
      {when: {command: 'check'}, require: 'small'},
      {when: {args_prefix: ['serial']}, require: {max_workers: 1}},
    ]}
  writeJson(file, base)
  run(['plugins', 'check', plugins])
  for (const [name, index] of [['build', 1], ['check', 2]]) {
    const report = JSON.parse(run(['why','--json','--rules','--',name,'serial']))
    assert.equal(report.plan.budget.max, 1)
    assert.deepEqual(report.plan.worker_env, ['SUITE_WORKERS'])
    assert.deepEqual(report.rule_trace.sources, [
      {plugin:'suite',rule:index,template:'small',effects:['max_workers','worker_env']},
      {plugin:'suite',rule:3,effects:['max_workers']},
    ])
  }
  for (const invalid of [
    {rules:[{command:'build',max_workers:1}]},
    {rules:[{when:{max_workers:1},require:'small'}]},
    {rules:[{when:{command:'build'},require:{command:'build'}}]},
    {rules:[{when:{command:'build'},require:'missing'}]},
    {templates:{small:{max_workers:1},unused:{budget:{min:2,max:1,mib:64}}}},
    {templates:{small:{isolated_ports:true}}},
    {templates:{small:'small'}},
  ]) {
    writeJson(file, {...base, enabled:false, ...invalid})
    run(['plugins','check',plugins], {code:64})
  }
  writeFileSync(file, JSON.stringify(base).replace('"small":', '"small":{"hook":true},"small":'))
  run(['plugins','check',plugins], {code:64})
})
