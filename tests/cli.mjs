// Production CLI. Only nested invocations launch child commands here.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import {
  existsSync, readFileSync, readlinkSync, renameSync, statSync, symlinkSync, unlinkSync, writeFileSync,
} from 'node:fs'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { devq, installed, start, until, writeJson } from './support.mjs'

function cli(t) {
  const fixture = installed(t)
  const legacy = join(fixture.home, 'dev-limit')
  symlinkSync(devq, legacy)
  return {
    ...fixture, legacy, legacyConfig: join(fixture.home, '.agents/config/local-workloads.json'),
    budget: () => JSON.parse(fixture.call(['--show-policy'])).adaptive.pool_cores,
  }
}

test('why --rules requires JSON and never consumes options past the separator', t => {
  const { call } = cli(t)
  call(['why', '--rules', '--', 'true'], { code: 64 })
  call(['why', '--rules', '--rules', '--json', '--', 'true'], { code: 64 })
  const direct = JSON.parse(call(['why', '--rules', '--json', '--', '/usr/bin/git', 'status']))
  assert.equal(direct.lane, 'direct')
  assert.deepEqual(direct.rule_trace, { version: 1, sources: [], resources: [], route: direct.reason })
  const args = ['--', 'pnpm', 'test:e2e', '--rules']
  const plain = JSON.parse(call(['why', '--json', ...args]))
  assert.equal(plain.rule_trace, undefined)
  assert.equal(plain.machine_lock_rule, 'shared-service')
  assert.equal(call(['--', '/usr/bin/printf', '%s', '--rules'], { env: { DEV_LIMIT_ACTIVE: '1' } }), '--rules')
})

test('clean install and legacy entry', t => {
  const { call, legacy, config, legacyConfig } = cli(t)
  const version = call(['--version'])
  assert.equal(call(['-V']), version)
  assert.match(version, /^devq \d+\.\d+\.\d+/)
  assert.match(call(['--help']), /devq/)
  assert.match(call([]), /pool/)
  assert.ok(JSON.parse(call(['status', '--json'])).pool)
  assert.ok(JSON.parse(call(['--status', '--json'], { program: legacy })).pool)
  call([], { program: legacy, code: 64 })
  for (const flags of [['--json', '--json'], ['--watch', '--watch'], ['--once', '--once'], ['--once', '--watch']]) {
    call(['status', ...flags], { code: 64 })
  }
  assert.ok(JSON.parse(call(['status', '--once', '--json'])).pool)
  assert.ok(!existsSync(config) && !existsSync(legacyConfig))
})

test('production ignores test overrides', t => {
  const { call, home, legacy } = cli(t)
  const trap = join(home, 'fake.lock')
  const policy = JSON.parse(call(['--show-policy'], {
    env: { DEVQ_FIXTURE_LOCK: trap, DEVQ_FIXTURE_HOST: join(home, 'missing.json') },
  }))
  assert.notEqual(policy.lock_file, trap)
  assert.ok(!existsSync(trap))
  assert.ok(policy.workers > 0)
  assert.equal(JSON.parse(call(['--show-policy'], { program: legacy })).lock_file, policy.lock_file)
})

test('configuration precedence and errors', t => {
  const { call, home, legacyConfig, config, budget } = cli(t)
  writeJson(legacyConfig, { workers: 1 })
  assert.equal(JSON.parse(call(['--show-policy'])).workers, 1)
  writeJson(config, { workers: 4 })
  const status = JSON.parse(call(['status', '--json']))
  const expected = Math.max(1, Math.floor(status.pool.cores * 85 / 100))
  assert.equal(budget(), expected)
  assert.equal(status.workers, Math.min(4, expected))
  assert.ok(!('light' in status) && !('heavy' in status))
  for (const bad of ['{', '{"workers":0}', '{"workers":false}']) {
    writeFileSync(config, bad)
    call(['--show-policy'], { code: 64 })
    call(['--', 'touch', 'should-not-run'], { code: 64, env: { DEV_LIMIT_ACTIVE: '1' } })
    assert.ok(!existsSync(join(home, 'should-not-run')))
  }
})

function clientHome(t) {
  const fixture = installed(t)
  fixture.env.PATH = dirname(devq) + ':/usr/bin:/bin'
  return fixture
}

test('agent output uses the JSON reports and preserves the hook protocol', t => {
  const { call } = clientHome(t)
  const env = { DEVQ_OUTPUT: 'agent' }
  const status = JSON.parse(call(['status', '--json']))
  for (const args of [[], ['status']]) {
    const report = JSON.parse(call(args, { env }))
    // Live pressure and pool occupancy can change between snapshots.
    assert.equal(report.pool.cores, status.pool.cores)
    assert.equal(report.workers, status.workers)
    assert.ok('waiting' in report && 'recent_hour' in report)
  }
  for (const args of [['plugins'], ['init', '--dry-run', '--codex'], ['doctor', '--codex']]) {
    const code = args[0] === 'doctor' ? 1 : 0
    assert.deepEqual(JSON.parse(call(args, { env, code })), JSON.parse(call([...args, '--json'], { code })))
  }
  const input = JSON.stringify({ tool_name: 'Bash', tool_input: { command: 'cargo test' } })
  assert.equal(call(['--hook'], { input, env }), call(['--hook'], { input }))
})

function checkRegistration(group, matcher) {
  assert.equal(group.matcher, matcher)
  assert.equal(group.hooks.length, 1)
  const [hook] = group.hooks
  assert.equal(hook.type, 'command')
  assert.equal(hook.timeout, 5)
  assert.match(hook.command, /^(?:devq|(['"]?)\/[^\r\n]+\/devq\1) --hook$/)
}

test('explicit init works in an empty home and preview and doctor never create files', t => {
  const { home, call } = clientHome(t)
  const codex = join(home, '.codex/hooks.json')
  call(['doctor', '--dry-run'], { code: 64 })
  JSON.parse(call(['doctor', '--codex', '--json'], { code: 1 }))
  JSON.parse(call(['init', '--codex', '--dry-run', '--json']))
  assert.ok(!existsSync(join(home, '.codex')))
  JSON.parse(call(['init', '--codex', '--json']))
  const groups = JSON.parse(readFileSync(codex, 'utf8')).hooks.PreToolUse
  assert.equal(groups.length, 1)
  checkRegistration(groups[0], '^Bash$')
  JSON.parse(call(['doctor', '--codex', '--json']))
  writeJson(join(home, '.config/devq/plugins.d/broken.json'), null)
  const broken = JSON.parse(call(['doctor', '--codex', '--json'], { code: 1 }))
  assert.equal(broken.clients[0].status, 'configured')
  assert.match(broken.errors.join(' '), /broken\.json/)
  unlinkSync(join(home, '.config/devq/plugins.d/broken.json'))
  call(['doctor', '--codex', '--claude'], { code: 1 })
  assert.ok(!existsSync(join(home, '.claude')))
})

test('quoted hook flags keep the original registration', t => {
  const { home, call } = clientHome(t)
  const path = join(home, '.codex/hooks.json')
  const hook = { type: 'command', command: 'devq --"hook"' }
  writeJson(path, { hooks: { PreToolUse: [{ matcher: '^Bash$', hooks: [hook] }] } })
  const before = readFileSync(path)
  call(['init'])
  assert.deepEqual(readFileSync(path), before)
  call(['doctor'])
})

test('client configuration must be a regular file, including symlink targets', t => {
  const { home, call } = clientHome(t)
  const env = { CODEX_HOME: home, CLAUDE_CONFIG_DIR: home }
  const pipe = join(home, 'pipe')
  execFileSync('mkfifo', [pipe])
  for (const file of ['config.toml', 'hooks.json', 'settings.json']) {
    const path = join(home, file)
    symlinkSync(pipe, path)
    for (const args of [['doctor'], ['init', '--dry-run'], ['init']]) {
      const report = JSON.parse(call([...args, '--json'], { env, code: 1 }))
      assert.ok(report.clients.some(client => client.error?.includes('regular file')))
      assert.equal(readlinkSync(path), pipe)
    }
    unlinkSync(path)
  }
})

test('automatic init preserves unrelated settings and leaves an installed hook untouched', t => {
  const { home, call } = clientHome(t)
  const settings = join(home, '.claude/settings.json')
  const other = { matcher: '^Read$', hooks: [{ type: 'command', command: 'echo read' }] }
  const original = { permissions: { deny: ['Read(.env)'] }, hooks: { PreToolUse: [other], PostToolUse: [other] } }
  writeJson(settings, original)
  call(['init', '--dry-run'])
  assert.equal(readFileSync(settings, 'utf8'), JSON.stringify(original))
  call(['init'])
  const content = readFileSync(settings, 'utf8')
  const updated = JSON.parse(content)
  checkRegistration(updated.hooks.PreToolUse.pop(), '^[Bb]ash$')
  assert.deepEqual(updated, original)
  const before = statSync(settings, { bigint: true })
  call(['init'])
  call(['doctor'])
  const after = statSync(settings, { bigint: true })
  assert.deepEqual([after.ino, after.mtimeNs], [before.ino, before.mtimeNs])
  assert.equal(readFileSync(settings, 'utf8'), content)
  assert.ok(!existsSync(join(home, '.codex')))
})

test('doctor follows linked hooks in custom client directories without replacing them', t => {
  const { home, call } = clientHome(t)
  const env = { CODEX_HOME: join(home, 'custom codex'), CLAUDE_CONFIG_DIR: join(home, 'custom claude') }
  call(['init', '--codex', '--claude'], { env })
  for (const file of [join(env.CODEX_HOME, 'hooks.json'), join(env.CLAUDE_CONFIG_DIR, 'settings.json')]) {
    const target = file + '.managed'
    const content = readFileSync(file)
    renameSync(file, target)
    symlinkSync(target, file)
    JSON.parse(call(['doctor', '--codex', '--claude', '--json'], { env }))
    assert.equal(readlinkSync(file), target)
    assert.deepEqual(readFileSync(target), content)
  }
  assert.ok(!existsSync(join(home, '.codex')) && !existsSync(join(home, '.claude')))
})

test('init refuses malformed settings without overwriting them', t => {
  const { home, call } = clientHome(t)
  const settings = join(home, '.claude/settings.json')
  writeJson(settings, {})
  writeFileSync(settings, '{"hooks":')
  call(['doctor', '--claude'], { code: 1 })
  call(['init', '--claude'], { code: 1 })
  assert.equal(readFileSync(settings, 'utf8'), '{"hooks":')
})

test('dev-limit cannot turn a child command into a configuration change', t => {
  const { home, call, legacy } = cli(t)
  const env = { DEV_LIMIT_ACTIVE: '1', PATH: home }
  for (const name of ['init', 'doctor', 'profile', 'plugins', 'status', 'why', 'help']) {
    writeFileSync(join(home, name), '#!/bin/sh\necho "$1"\nexit 37\n', { mode: 0o700 })
    assert.equal(call(['--', name, '--codex'], { env, code: 37 }), '--codex\n')
    const arg = name === 'profile' ? 'switch' : '--claude'
    assert.equal(call([name, arg], { env, program: legacy, code: 37 }), arg + '\n')
  }
})

test('literal scripts and background load detection', t => {
  const { home, call } = cli(t)
  function blocked(command) {
    const input = JSON.stringify({ tool_name: 'Bash', cwd: home, tool_input: { command } })
    return !!JSON.parse(call(['--hook'], { input })).hookSpecificOutput
  }
  const script = join(home, 'scenario.sh')
  writeFileSync(script, "echo harmless\n# jest\ncat <<'EOF'\njest foo\nEOF\n")
  assert.ok(!blocked('sh scenario.sh'))
  writeFileSync(script, 'TEST_LEDGER=off node_modules/.bin/jest tests/a\n')
  assert.ok(blocked('sh scenario.sh'))
  for (const cmd of ['devq -- sh scenario.sh', 'bash -n scenario.sh', 'cat scenario.sh', 'sh scenario.sh --help']) {
    assert.ok(!blocked(cmd), cmd)
  }
  writeFileSync(script, 'while [ $i -lt 36 ]; do yes > /dev/null & P=1; done\n')
  for (const cmd of ['sh scenario.sh 1 5', './scenario.sh 1 5', "bash -lc 'cd . && sh scenario.sh 1 5'", 'stress-ng --cpu 2 --timeout 10s']) {
    assert.ok(blocked(cmd), cmd)
  }
  for (const args of [['bash', '-lc', 'cd . && sh scenario.sh 1 5'], ['sh', 'scenario.sh']]) {
    assert.ok(JSON.parse(call(['--explain', '--', ...args])).pressure_test)
  }
  writeFileSync(script, 'jest foo\n' + ' '.repeat(32768))
  assert.ok(!blocked('sh scenario.sh'))
  unlinkSync(script)
  execFileSync('/usr/bin/mkfifo', [script])
  assert.ok(!blocked('sh scenario.sh'))
})

test('explanations never execute', t => {
  const { call, home, config, budget } = cli(t)
  writeJson(config, { workers: 2 })
  assert.match(call(['why', '--', 'touch', 'not-created']), /pool/)
  const report = JSON.parse(call(['--explain', '--', 'touch', 'not-created']))
  assert.deepEqual([report.lane, report.worker_ceiling], ['pool', Math.min(2, budget())])
  assert.ok(!existsSync(join(home, 'not-created')))
})

test('why selects the same JSON decision as --explain for pool and direct jobs', t => {
  const { call } = cli(t)
  const env = { DEVQ_OUTPUT: 'agent' }
  const decision = (args, options) => {
    // Ignore volatile sensor values, but compare all scheduling fields.
    const { available_mib, memory, ...info } = JSON.parse(call(args, options))
    return info
  }
  const cmd = ['--', 'cargo', 'test', '--json']
  const args = ['--single', '--max-wait', '2s', ...cmd]
  const pool = decision(['--explain', ...args])
  assert.deepEqual([pool.lane, pool.worker_ceiling, pool.max_wait_ms], ['pool', 1, 2000])
  assert.deepEqual(decision(['why', '--single', '--json', ...args.slice(1)]), pool)
  assert.deepEqual(decision(['why', ...args], { env }), pool)
  call(['why', '--json', '--json', ...cmd], { code: 64 })
  const stream = ['--', 'adb', 'logcat']
  const direct = decision(['--explain', ...stream])
  assert.equal(direct.lane, 'direct')
  assert.deepEqual(decision(['why', '--json', ...stream]), direct)
  assert.deepEqual(decision(['why', ...stream], { env }), direct)
})

test('max wait is optional and applies only to the queue', t => {
  const { call } = cli(t)
  const cmd = ['--', 'cargo', 'test']
  for (const [args, ms] of [
    [['--single', '--max-wait', '150ms'], 150], [['--max-wait=2s', '--single'], 2000],
    [['--max-wait', '1m'], 60000],
  ]) {
    const info = JSON.parse(call(['--explain', ...args, ...cmd]))
    assert.equal(info.max_wait_ms, ms)
    if (args.includes('--single')) assert.equal(info.worker_ceiling, 1)
    assert.ok(call(['why', ...args, ...cmd]).includes('max wait ' + ms + 'ms'))
  }
  assert.equal(JSON.parse(call(['--explain', ...cmd])).max_wait_ms, undefined)
  assert.equal(call(['--max-wait=5s', '--', '/bin/echo', '--max-wait', '2s']), '--max-wait 2s\n')
  for (const invalid of [[], ['0s'], ['10'], ['-1s'], ['1.5m'], ['+5ms'], ['2days'],
    ['18446744073709551615m'], ['1s', '--max-wait=2s']]) {
    call(['--explain', '--max-wait', ...invalid, ...cmd], { code: 64 })
  }
})

test('hooks only deny unwrapped finite jobs', t => {
  const { home, call } = cli(t)
  const commands = [
    ["pnpm verify", true],
    ["devq -- pnpm verify", false],
    ["dev-limit -- pnpm verify", false],
    ["devq -- pnpm test && cargo test", true],
    ["git status", false],
    ["cargo watch -x test", false],
    ["command -v pytest", false],
    ["command -V gradle", false],
    ["command -pv make", false],
    ["command -p -V -- ninja", false],
    ["env CI=1 bash -lc 'command -Vp pytest'", false],
    ["command -v pytest && pytest", true],
    ["command -V make || env CI=1 command -p make test", true],
    ["command -- pytest -v", true],
    ["env -v pytest", true],
    ["gradle --status", false],
    ["env -u CI ./gradlew --stop", false],
    ["./gradlew --status && ./gradlew :app:test", true],
    ["gradle build --status", true],
    ["./gradlew --stop :app:assembleDebug", true],
    ["xcodebuild -showBuildSettings", false],
    ["xcrun --sdk iphonesimulator xcodebuild -scheme App test -showBuildSettings", false],
    ["xcodebuild -scheme App -showdestinations", false],
    ["xcodebuild -scheme App -showTestPlans", false],
    ["xcodebuild -showBuildSettings && xcrun xcodebuild build", true],
    ["xcodebuild -scheme App -showBuildTimingSummary build", true],
    ["xcrun simctl install booted App.app", true],
    ["xcrun devicectl device process launch -d Example demo", true],
    ["xcrun devicectl device process launch --console -d Example demo", false],
    ["adb -s serial install -r app.apk", true],
    ["adb -s serial logcat", false],
  ]
  const hook = input => JSON.parse(call(['--hook'], { input }))
  for (const [name, field] of [['Bash', 'command'], ['bash', 'command'], ['exec_command', 'cmd']]) {
    for (const [command, deny] of commands) {
      const reply = hook(JSON.stringify({ tool_name: name, tool_input: { [field]: command } }))
      if (!deny) {
        assert.deepEqual(reply, {}, command)
        continue
      }
      const result = reply.hookSpecificOutput
      assert.equal(result?.hookEventName, 'PreToolUse', command)
      assert.equal(result.permissionDecision, 'deny')
      assert.match(result.permissionDecisionReason, /devq/)
      assert.ok(!('updatedInput' in result))
    }
  }
  for (const input of ['{', 'null', '{"tool_name":"Read","tool_input":{"command":"make"}}']) {
    assert.deepEqual(hook(input), {})
  }
  assert.ok(!existsSync(join(home, '.local/state')))
})

test('nested execution preserves raw streams, argv, status and worker budget', t => {
  const { call, home, config, budget } = cli(t)
  writeJson(config, { workers: 4 })
  const env = { DEV_LIMIT_ACTIVE: '1', DEV_LIMIT_WORKERS: '2', DEV_LIMIT_LANE: 'pool' }
  const script = 'printf "%s %s\\n" "$DEV_LIMIT_LANE" "$DEV_LIMIT_WORKERS"; /bin/cat; exit 37'
  const input = Buffer.from('line one\n\x00\xff\n', 'latin1')
  const output = call(['--', devq, '--', '/bin/sh', '-c', script], { input, code: 37, env, encoding: null })
  // A busy host can grant fewer workers than the static pool limit.
  const timings = join(home, '.local/state/dev-limit/timings.jsonl')
  const grant = JSON.parse(readFileSync(timings, 'utf8').trim()).workers
  assert.ok(Number.isInteger(grant) && grant >= 1 && grant <= Math.min(2, budget()))
  assert.deepEqual(output, Buffer.concat([Buffer.from('pool ' + grant + '\n'), input]))
  // Node string arguments are UTF-8. Construct a raw Unix argv in the shell.
  const raw = call(['-c', 'exec "$1" -- /usr/bin/printf "%s" "$(printf \'spaces \\377行\')"', 'sh', devq],
    { program: '/bin/sh', env, encoding: null })
  assert.deepEqual(raw, Buffer.concat([Buffer.from('spaces '), Buffer.of(255), Buffer.from('行')]))
  const logs = readFileSync(timings, 'utf8').trim().split('\n')
  assert.equal(logs.length,2,'one timing per parent')
})

test('status watch outputs JSON lines and handles SIGINT', async t => {
  const { home, env } = cli(t)
  const watch = start(t, ['status', '--json', '--watch'], { cwd: home, env })
  await until(() => watch.out.split('\n').length >= 3, 'two complete frames', 16000)
  const [first, second] = watch.out.trim().split('\n').map(line => JSON.parse(line))
  assert.equal(first.cpu_pct, null)
  assert.ok(first.timestamp < second.timestamp)
  watch.child.kill('SIGINT')
  await watch.finish(0, 5000)
})
