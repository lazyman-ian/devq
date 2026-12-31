// The panel and its worker must use the same foreground profile.
import assert from 'node:assert/strict'
import { join } from 'node:path'
import test from 'node:test'
import { devq, queue, touch, until } from './support.mjs'

const node = process.execPath
const hold = [node, '-e', `
  const fs = require('node:fs')
  fs.writeFileSync(process.argv[1], process.env.DEV_LIMIT_WORKERS + process.env.VITEST_MAX_FORKS)
  const poll = setInterval(() => { if (fs.existsSync(process.argv[2])) clearInterval(poll) }, 10)
`]

test('foreground dashboard follows its own queue and restores the terminal', async t => {
  const q = queue(t, { foreground: true })
  const term = q.terminal(['/bin/sh', '-c', 'stty rows 24 cols 90; "$@" && stty -a', 'sh', devq],
    { NO_COLOR: '1', DEVQ_ASCII: '1' })
  const see = text => until(() => term.out.includes(text), 'missing ' + text, 6000)
  await see('q  Quit')
  await see('0 active')
  const release = join(q.root, 'release')
  const job = q.launch([...hold, join(q.root, 'started'), release])
  await see('1 active')
  await see('node -e')
  touch(release)
  await job.finish()
  term.send('q')
  const out = await term.finish()
  assert.match(out, /\* LIVE/)
  assert.match(out, /\x1b\[\?1049l/)
  assert.match(out, /\sicanon\s/)
})
