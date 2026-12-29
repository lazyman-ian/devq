// macOS release builds with --features fixtures. Never install these binaries.
import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { cpus, tmpdir, totalmem } from 'node:os'
import { dirname, join } from 'node:path'
import { contention, fixture } from './contention.mjs'

const sensor = {
  cores: 12, ram_mib: 32768, available_mib: 31000, cpu_pct: 15,
  swapouts: 0, thermal: 'nominal', memory: 'normal',
}
const preview = ['swift', 'test']
const cases = {
  version: ['--version'],
  hook: ['--hook'],
  why: ['--explain', '--', ...preview],
  history: ['--explain', '--', ...preview],
  status: ['--status', '--json'],
  launch: ['--', '/usr/bin/true'],
}
const logSize = 400
const input = JSON.stringify({ tool_name: 'Bash', tool_input: { command: 'cargo test' } })
const sha256 = data => createHash('sha256').update(data).digest('hex')
const digest = path => sha256(readFileSync(path))

function seedHistory(log, cwd) {
  // Match the ASCII escaping used by devq's usage-v1 profile keys.
  const key = JSON.stringify(['usage-v1', cwd, 'build', preview])
    .replace(/[\u007f-\uffff]/g, ch => '\\u' + ch.charCodeAt(0).toString(16).padStart(4, '0'))
  const profile = sha256(key)
  const t = Math.floor(Date.now() / 1000) - logSize - 10
  const lines = Array.from({ length: logSize }, (_, i) => JSON.stringify({
    queued_at: t + i, finished_at: t + i + 1, lane: 'pool', kind: 'build', tool: 'swift',
    profile: i % 32 === 0 ? profile : i.toString(16).padStart(64, '0'),
    wait_ms: i % 100, run_ms: 900, workers: 2, peak_mib: 300, cpu_cores: 1, partial_tree: false, exit_code: 0,
    wait_version: 1, exclusive_ms: 0, gate_ms: 0, sample_ms: i % 100, pressure_ms: 0,
    memory_ms: 0, swap_ms: 0, fairness_ms: 0,
  }))
  writeFileSync(log, lines.join('\n') + '\n', { mode: 0o600 })
}

function queue(root, binary, withLog = false) {
  const cwd = mkdtempSync(join(root, 'queue-'))
  const { options, logs: [log] } = fixture(binary, cwd, sensor)
  mkdirSync(dirname(log), { recursive: true, mode: 0o700 })
  if (withLog) seedHistory(log, cwd)
  return { options, log }
}

function validate(program, name, stdout, log) {
  const lane = program.legacy ? 'heavy' : 'pool'
  if (name === 'version') {
    assert.equal(stdout.trim(), 'devq ' + program.version)
  } else if (name === 'launch') {
    const row = JSON.parse(readFileSync(log, 'utf8'))
    assert.ok(Number.isFinite(row.run_ms) && row.run_ms >= 0 && row.slot > 0 && row.exit_code === 0,
      'missing completed child')
    assert.equal(row.lane, lane)
  } else {
    const output = JSON.parse(stdout)
    if (name === 'hook') assert.equal(output.hookSpecificOutput.permissionDecision, 'deny')
    if (name === 'why' || name === 'history') {
      assert.equal(output.kind, 'build')
      assert.equal(output.lane, lane)
      if (!program.legacy) assert.equal(output.prediction.samples, name === 'history' ? 12 : 0)
    }
    if (name === 'status') {
      assert.equal(output.available_mib, sensor.available_mib)
      assert.equal(output[lane].busy, 0)
      if (program.hour) assert.equal(output.recent_hour.started.count, logSize)
    }
  }
}

function measure(meter, entry, name) {
  const { program, clean, history, launch } = entry
  const { options, log } = name === 'launch' ? launch : ['history', 'status'].includes(name) ? history : clean
  if (name === 'launch') writeFileSync(log, '', { mode: 0o600 })
  const result = spawnSync(meter, [program.binary, ...cases[name]], {
    ...options, input: name === 'hook' ? input : '',
  })
  if (result.error) throw result.error
  assert.equal(result.status, 0, program.ref + ' ' + name + ' ' + result.stderr.slice(0, 200))
  const { userMs, sysMs, wallMs, rssBytes } = JSON.parse(result.stderr.trim().split('\n').at(-1))
  const cpuMs = Number((userMs + sysMs).toFixed(3))
  const rssMiB = rssBytes / 1048576
  assert.ok([wallMs, cpuMs, rssMiB].every(x => Number.isFinite(x) && x > 0))
  validate(program, name, result.stdout, log)
  return { wallMs, cpuMs, rssMiB }
}

// Reverse this permutation on the following round to balance execution order.
export function order(n, seed) {
  const indices = Array.from({ length: n }, (_, i) => i)
  let x = (seed + 1) >>> 0
  for (let i = n - 1; i > 0; i--) {
    x = (Math.imul(x, 1664525) + 1013904223) >>> 0
    const j = x % (i + 1)
    ;[indices[i], indices[j]] = [indices[j], indices[i]]
  }
  return indices
}

async function collect(entries, meta, root, meter) {
  const names = [...Object.keys(cases), 'pool']
  for (let pass = 0; pass < meta.repeats; pass++) {
    for (const entry of entries) entry.passes.push({})
    if (pass) names.reverse()
    for (const [index, name] of names.entries()) {
      console.error('Pass', pass + 1, name)
      const group = entries.filter(e => !(e.program.legacy && ['history', 'pool'].includes(name)))
      for (const entry of group) entry.passes[pass][name] = []
      const count = name === 'pool' ? meta.batches : meta.n
      const warm = name === 'pool' ? Math.min(1, meta.warm) : meta.warm
      for (let round = -warm; round < count; round++) {
        const indices = order(group.length, 100000 * pass + 1000 * index + Math.floor(round / 2) + 100)
        if (round % 2) indices.reverse()
        for (const i of indices) {
          const entry = group[i]
          const value = name === 'pool'
            ? (await contention(entry.program.binary, root, 1))[0]
            : measure(meter, entry, name)
          if (round >= 0) entry.passes[pass][name].push(value)
        }
      }
    }
  }
}

export async function samplePrograms(programs, smoke = false) {
  assert.equal(process.platform, 'darwin')
  assert.ok(programs.length, 'expected a candidate')
  assert.equal(new Set(programs.map(p => p.sha)).size, programs.length, 'duplicate commits')
  for (const program of programs) assert.equal(digest(program.binary), program.hash, 'binary hash mismatch')
  const root = realpathSync(mkdtempSync(join(tmpdir(), 'devq-perf-')))
  try {
    const meter = join(root, 'measure')
    const sources = ['sample.mjs', 'contention.mjs', 'measure.c']
    const sourceHashes = Object.fromEntries(sources.map(key => [key, digest(join(import.meta.dirname, key))]))
    execFileSync('/usr/bin/cc', ['-O2', '-Wall', '-Wextra', '-Werror', join(import.meta.dirname, 'measure.c'), '-o', meter])
    const meta = {
      schema: 1, start: new Date().toISOString(), platform: process.arch,
      macOS: execFileSync('/usr/bin/sw_vers', ['-productVersion'], { encoding: 'utf8' }).trim(),
      cores: cpus().length, ramGiB: totalmem() / 2 ** 30,
      rust: execFileSync('rustc', ['-Vv'], { encoding: 'utf8' }).trim(),
      node: process.version, profile: 'release + fixtures', sourceHashes, sensor, logSize,
      repeats: smoke ? 1 : 2, n: smoke ? 1 : 50, batches: smoke ? 1 : 12, warm: smoke ? 0 : 5,
    }
    // A second, independently initialized copy of the candidate measures noise.
    const control = { ...programs.at(-1), ref: 'A/A' }
    const entries = [...programs, control].map(info => {
      const { version, binary } = info
      const legacy = version.startsWith('1.')
      const program = { ...info, legacy, hour: !legacy && !version.startsWith('2.0.') }
      return {
        program, clean: queue(root, binary), history: queue(root, binary, true),
        launch: queue(root, binary), passes: [],
      }
    })
    await collect(entries, meta, root, meter)
    const results = entries.map(({ program: { binary, ...info }, passes }) => {
      assert.equal(digest(binary), info.hash, 'binary changed while sampling')
      return { ...info, passes }
    })
    return { meta: { ...meta, end: new Date().toISOString() }, control: results.pop(), results }
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
}
