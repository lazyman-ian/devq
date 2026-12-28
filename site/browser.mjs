import assert from 'node:assert/strict'
import { chromium } from 'playwright'
import { serve } from 'vitepress'

const browser = await chromium.launch({ channel: process.env.CHROME_CHANNEL })
try {
  const { server } = await serve({ port: 0 })
  try {
    const base = 'http://127.0.0.1:' + server.address().port + '/devq/'
    const page = await browser.newPage({ viewport: { width: 1366, height: 850 } })
    page.setDefaultTimeout(10000)
    const errors = []
    page.on('pageerror', err => errors.push(err.message))
    page.on('response', r => {
      if (r.url().startsWith(base) && r.status() >= 400) errors.push(r.url())
    })
    const button = name => page.getByRole('button', { name, exact: true })
    async function checkCopy(name, success, denied) {
      await page.evaluate(() => {
        navigator.clipboard.writeText = async text => { window.copied = text }
      })
      const status = page.locator('.install').getByRole('status')
      await button(name).click()
      assert.equal(await page.evaluate(() => window.copied), 'brew install lazyman-ian/goku/devq')
      assert.equal(await status.innerText(), success)
      await page.evaluate(() => {
        navigator.clipboard.writeText = async () => { throw new DOMException('Denied', 'NotAllowedError') }
      })
      await button(name).click()
      assert.equal(await status.innerText(), denied)
      await page.clock.fastForward(3000)
      assert.equal(await status.innerText(), '')
    }
    async function checkCores(counts, unit = 'cores') {
      const demo = page.getByRole('figure')
      const total = counts.reduce((sum, n) => sum + n, 0)
      assert.equal(await demo.locator('.capacity span').innerText(), total + ' / 8 ' + unit)
      assert.deepEqual(await demo.locator('.job span:last-child').allInnerTexts(),
        counts.map(n => n ? n + ' ' + unit : '—'))
      const colors = nodes => nodes.map(node => getComputedStyle(node).backgroundColor)
      const labels = await demo.locator('.name i').evaluateAll(colors)
      const slots = await demo.locator('.meter i').evaluateAll(colors)
      assert.equal(slots.length, 8)
      if (await page.locator('.illustration').count()) {
        const cores = await page.locator('.illustration .core').evaluateAll(nodes => nodes.map(node => getComputedStyle(node).fill))
        assert.deepEqual(cores.slice(0, total), slots.slice(0, total))
        assert.equal(await page.locator('.signal').count(), counts.filter(Boolean).length)
        assert.equal(await page.locator('.illustration text').last().textContent(), 'CPU ' + total + '/8')
      }
      assert.deepEqual(labels.map(label => slots.filter(color => color === label).length), counts)
    }
    async function checkViews(zh) {
      const queue = button(zh ? '队列' : 'Queue')
      const terminal = button(zh ? '终端' : 'Terminal')
      const agent = button('Agent JSON')
      assert.equal(await queue.getAttribute('aria-pressed'), 'true')
      for (const [step, reserved, busy, room] of [[3, 8, 2, 0], [4, 6, 2, 2], [5, 8, 3, null]]) {
        const seek = button(zh ? `第 ${step} 步` : `Step ${step}`)
        await seek.click()
        const waiting = room === null ? 0 : 1
        // Keep the current view through each step change before switching.
        const views = step === 4 ? [agent, terminal] : [terminal, agent]
        for (const [i, view] of views.entries()) {
          if (step === 3 || i === 1) await view.click()
          assert.equal(await view.getAttribute('aria-pressed'), 'true')
          assert.equal(await seek.getAttribute('aria-pressed'), 'true')
          assert.equal(await page.locator('.demo .capacity span').innerText(), reserved + ' / 8 ' + (zh ? '核' : 'cores'))
          assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
          if (view === terminal) {
            const text = (await page.locator('.demo .terminal').textContent()).replace(/\s+/g, ' ')
            assert(text.includes(`${busy} active`) && text.includes(`${waiting} waiting`))
            assert.equal(text.includes('CPU budget'), !!waiting)
            if (waiting) assert(text.includes(`4 / ${room} cores`))
          } else {
            const data = JSON.parse(await page.locator('.demo .json').textContent())
            assert.deepEqual([data.pool.busy, data.pool.reserved_cores, data.waiting.count], [busy, reserved, waiting])
            assert.deepEqual(data.waiting.jobs.map(j => [j.reason, j.required_cores, j.room_cores]),
              waiting ? [['cpu-wait', 4, room]] : [])
          }
        }
      }
      await queue.click()
      await checkCores([2, 2, 4], zh ? '核' : 'cores')
    }

    await page.emulateMedia({ reducedMotion: 'reduce' })
    await page.clock.install()
    await page.goto(base)
    await page.clock.pauseAt(Date.now() + 60000)
    await checkCopy('Copy install command', 'Copied', 'Select and copy manually')
    assert.deepEqual(await page.locator('.demo .job .name').allInnerTexts(), ['cargo test', 'swift build', 'pnpm test'])
    const art = page.locator('.illustration')
    assert(await art.locator('.cursor').isVisible())
    assert.equal(await art.locator('.beacon, .led').count(), 0)
    await checkCores([5, 3, 0])
    assert.equal(await page.locator('.timeline [aria-pressed=true]').count(), 0)
    await button('Queue animation · Play demo').click()
    assert(await art.locator('.beacon').isVisible())
    assert.equal(await art.locator('.led').count(), 3)
    assert.equal(await art.evaluate(el => el.getAnimations({ subtree: true }).length), 0)
    await checkCores([5, 0, 0])
    assert.equal(await page.getByRole('figure').getByText('Idle').count(), 2)
    await page.clock.fastForward(3499)
    assert.equal(await button('Step 1').getAttribute('aria-pressed'), 'true')
    await page.clock.fastForward(1)
    await button('Pause').click()
    await page.clock.fastForward(4000)
    assert(await art.locator('.paused').isVisible())
    assert.equal(await art.locator('.beacon').count(), 0)
    assert.equal(await button('Step 2').getAttribute('aria-pressed'), 'true')
    await checkCores([5, 3, 0])
    assert.equal(await page.getByRole('figure').getByText('Idle').count(), 1)
    await button('Play demo').click()
    const remaining = [[5, 3, 0], [3, 3, 0], [2, 2, 4], [0, 2, 4], [0, 0, 4], [0, 0, 0]]
    for (const [i, counts] of remaining.entries()) {
      await page.clock.fastForward(3500)
      assert.equal(await button('Step ' + (i + 3)).getAttribute('aria-pressed'), 'true')
      assert.equal(await page.locator('.job .waiting').count(), i < 2 ? 1 : 0)
      await checkCores(counts)
    }
    assert(await art.locator('.complete').isVisible())
    assert.equal(await art.locator('.paused, .beacon').count(), 0)
    await button('Replay').click()
    assert.equal(await art.locator('.complete').count(), 0)
    await checkCores([5, 0, 0])
    await button('Step 5').click()
    await page.clock.fastForward(4000)
    assert.equal(await button('Step 5').getAttribute('aria-pressed'), 'true')
    await checkCores([2, 2, 4])
    await button('Step 1').click()
    await button('Play demo').click()
    await page.clock.runFor(24500)
    await button('Replay').waitFor()
    await checkCores([0, 0, 0])
    await page.clock.resume()
    await page.getByRole('button', { name: 'Change language' }).hover()
    await page.getByRole('link', { name: '简体中文' }).click()
    await page.waitForURL(base + 'zh/')
    await page.setViewportSize({ width: 375, height: 812 })
    await checkCopy('复制安装命令', '已复制', '请选中命令手动复制')
    await button('播放演示').click()
    assert.equal(await page.getByRole('figure').getByText('未提交').count(), 2)
    await page.clock.runFor(14000)
    await page.getByText(/三个任务同时运行/).waitFor()
    await button('调度动画 · 暂停').click()
    await checkCores([2, 2, 4], '核')
    await button('第 8 步').click()
    await button('重播').click()
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    await page.locator('.VPNavBarSearchButton').click()
    await page.locator('input[type="search"], .VPLocalSearchBox input').first().fill('调度')
    await page.locator('.VPLocalSearchBox a[href*="/zh/"]').first().click()
    await page.waitForURL(/\/devq\/zh\/.+\.html/)
    for (const prefix of ['', 'zh/']) {
      for (const route of ['', 'guide.html', 'architecture.html']) {
        await page.goto(base + prefix + route)
        await page.locator('h1').first().waitFor()
        if (!route) {
          const video = page.locator('#comparison video')
          assert.deepEqual(await page.locator('#comparison td').allTextContents(),
            ['5.51 GiB', '1.84 GiB', '6.14 s', '20.40 s'])
          const recording = base + (prefix ? 'builds-zh' : 'builds')
          assert.equal(await video.evaluate(v => v.src), recording + '.mp4')
          assert.equal(await video.evaluate(v => v.poster), recording + '.webp')
          assert(await video.evaluate(v => v.controls && v.paused && !v.autoplay))
          assert.deepEqual(await page.locator('#comparison a[download]').evaluateAll(links => links.map(a => a.href)),
            [recording + '.mp4', base + 'builds.json'])
        }
        if (route === 'guide.html') {
          await page.locator('details summary').click()
          await page.locator('details').getByText(/brew trust --formula/).first().waitFor()
        }
        if (route === 'architecture.html') {
          await button(prefix ? '播放演示' : 'Play demo').click()
          await page.clock.fastForward(3500)
          await checkCores([5, 3, 0], prefix ? '核' : 'cores')
        }
        for (const width of [375, 320]) {
          await page.setViewportSize({ width, height: 812 })
          if (!route) {
            if (width === 320) await checkViews(prefix === 'zh/')
            const command = page.locator('.install code')
            assert(await command.evaluate(el => el.offsetHeight <= parseFloat(getComputedStyle(el).lineHeight) + 1),
              'Install command wrapped at ' + width)
          }
          assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), page.url() + ' at ' + width)
        }
      }
    }
    assert.deepEqual(errors, [])
    console.log('Verified copy feedback, CPU allocations, terminal and JSON views, playback, languages, search and mobile layouts.')
  } finally {
    server.close()
  }
} finally {
  await browser.close()
}
