import assert from 'node:assert/strict'
import { mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { contention } from './contention.mjs'
import { order } from './sample.mjs'

test('each permutation keeps all programs and is reproducible from the seed', () => {
  const indices = order(10, 333)
  assert.deepEqual(indices.toSorted((a, b) => a - b), Array.from({ length: 10 }, (_, i) => i))
  assert.deepEqual(indices, order(10, 333))
  assert.notDeepEqual(indices, order(10, 334))
})

for (const [failure, expected] of [
  ['lock', /isolated fixture lock/],
  ['fallback', /isolated timing logs/],
  ['records', /expected four queue records/],
  ['exit', /Command failed/],
]) {
  test('reject an invalid pool sample and clean up after ' + failure + ' failure', async t => {
    const root = mkdtempSync(join(tmpdir(), 'devq-sample-test-'))
    t.after(() => rmSync(root, { recursive: true, force: true }))
    const fake = join(root, 'fake')
    writeFileSync(fake, `#!/bin/sh
if [ "$1" = --version ]; then echo "devq 2.6.1"; exit 0; fi
if [ "$1" != --show-policy ]; then
  touch ../started
  exit ${failure === 'exit' ? 7 : 0}
fi
cat <<JSON
{
  "lock_file": "${failure === 'lock' ? 'wrong.lock' : '$DEVQ_FIXTURE_LOCK'}",
  "timing_logs": ["$HOME/.local/state/dev-limit/timings.jsonl",
                  "$TMPDIR/${failure === 'fallback' ? '../wrong.jsonl' : 'dev-limit-timings.jsonl'}"],
  "sample": {"cpu_pct": 0}, "available_mib": 32000, "workers": 1,
  "adaptive": {"pool_cores": 2, "history": {"enabled": false}}
}
JSON
`, { mode: 0o700 })
    await assert.rejects(contention(fake, root, 1), expected)
    const shouldStart = failure === 'records' || failure === 'exit'
    assert.deepEqual(readdirSync(root).sort(), shouldStart ? ['fake', 'started'] : ['fake'])
  })
}

test('reject stock profiles before running any mutating probe', async t => {
  const root = mkdtempSync(join(tmpdir(), 'devq-stock-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const fake = join(root, 'stock')
  writeFileSync(fake, `#!/bin/sh
if [ "$1" = --version ]; then echo "devq 3.0.0"; exit 0; fi
touch ../called
exit 1
`, { mode: 0o700 })
  await assert.rejects(contention(fake, root, 1), /isolated fixture binary/)
  assert.deepEqual(readdirSync(root), ['stock'])
})
