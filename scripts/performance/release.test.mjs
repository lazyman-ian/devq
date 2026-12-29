import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { anchor } from './compare.mjs'
import { benchmark, evaluate, plan, writeReport } from './release.mjs'
import { samples, setWall } from './test-data.mjs'

const pinned = 'a'.repeat(64)
const fixed = {ref: anchor, sha: pinned}
const head = 'c'.repeat(64)

test('only published stable ancestors in version order can become baselines', () => {
  const tags = ['v2.10.0', 'v2.11.0-rc1', 'v2.8.0', 'v2.9.0', 'v2.13.0', 'v2.11.0']
  const ancestors = [fixed, ...tags.map((ref, i) => ({ref, sha: String(i).repeat(64)}))]
  const published = [anchor, ...tags.filter(t => t !== 'v2.11.0'), 'v2.10.1']
  const result = plan(published, ancestors, head, pinned, 'v2.12.0')
  assert.deepEqual(result.revisions.map(r => r.ref), [anchor, 'v2.8.0', 'v2.9.0', 'v2.10.0', 'v2.12.0'])
  assert.deepEqual(result.targets, [3, 0])
  assert.deepEqual(plan([anchor], [fixed], head, pinned), {revisions: [fixed, {ref: 'candidate', sha: head}], targets: [0]})
  assert.throws(() => plan([], [fixed], head, pinned), /anchor/)
  assert.throws(() => plan([anchor], [{ref: anchor, sha: 'different'}], head, pinned), /anchor/)
  assert.throws(() => plan([anchor], [fixed], head, pinned, 'v2.7.0-rc1'), /invalid release/)
})

test('publish a summary and both files before returning the release status', t => {
  const dir = mkdtempSync(join(tmpdir(), 'devq-report-'))
  t.after(() => rmSync(dir, {recursive: true, force: true}))
  const warning = t.mock.method(console, 'warn', () => {})
  const error = t.mock.method(console, 'error', () => {})
  for (const [ms, control, decision, exitCode] of [
    [7, 7, 'pass', 0], [9, 9, 'warn', 0], [10, 12, 'warn', 0], [10, 10, 'block', 2],
  ]) {
    const raw = samples()
    raw.results.at(-1).ref = 'v2.8.0'
    setWall(raw.results.at(-1), ms)
    setWall(raw.control, control)
    const evaluation = evaluate(raw, [1, 0])
    const summary = join(dir, 'summary-' + ms + '-' + control)
    assert.equal(writeReport(dir, evaluation, summary), exitCode)
    const md = readFileSync(join(dir, 'performance-arm64.md'), 'utf8')
    const result = JSON.parse(readFileSync(join(dir, 'performance-arm64.json')))
    assert.equal(result.decision, decision)
    assert.equal(result.sha, head)
    assert.deepEqual(result.samples, raw)
    assert.ok(md.includes('v2.8.0 · ' + decision.toUpperCase()))
    assert.equal(readFileSync(summary, 'utf8'), md + '\n')
  }
  assert.equal(warning.mock.callCount(), 2)
  assert.equal(error.mock.callCount(), 1)
})

test('a historical build can be omitted without dropping either baseline or a severe finding', async t => {
  t.mock.method(console, 'error', () => {})
  const revisions = [{ref: 'v1.0.0'}, fixed, {ref: 'previous'}, {ref: 'candidate'}]
  const input = {revisions, targets: [2, 1]}
  const compile = (_, revision) => {
    if (revision === revisions[0]) throw Error('obsolete build')
    return revision
  }
  for (const ms of [8, 10]) {
    const run = async list => {
      assert.deepEqual(list, revisions.slice(1))
      const raw = samples()
      setWall(raw.results.at(-1), ms)
      setWall(raw.control, ms)
      return raw
    }
    const output = await benchmark(input, compile, run)
    assert.deepEqual(output.result.targets, [1, 0])
    assert.equal(output.result.decision, ms === 8 ? 'warn' : 'block')
    assert.match(output.markdown, /Omitted v1.0.0/)
  }
})

test('required builds and sampling errors fail immediately even with optional history', async () => {
  const revisions = [{ref: 'v1.0.0'}, fixed, {ref: 'previous'}, {ref: 'candidate'}]
  const input = {revisions, targets: [2, 1]}
  for (const failed of revisions.slice(1)) {
    let attempts = 0
    const compile = (_, revision) => {
      if (revision === failed && !attempts++) throw Error('failed build')
      return revision
    }
    await assert.rejects(benchmark(input, compile, samples), /failed build/)
    assert.equal(attempts, 1)
  }
  let measurements = 0
  await assert.rejects(benchmark(input, (_, revision) => revision, async () => {
    measurements++
    throw Error('control failure')
  }), /control failure/)
  assert.equal(measurements, 1)
})
