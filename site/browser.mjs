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
    await page.goto(base)
    await page.getByRole('button', { name: /Play/ }).click()
    await page.getByText('Cargo finishes.', { exact: false }).waitFor()
    await page.getByRole('button', { name: 'Change language' }).hover()
    await page.getByRole('link', { name: '简体中文' }).click()
    await page.waitForURL(base + 'zh/')
    await page.setViewportSize({ width: 375, height: 812 })
    await page.getByRole('button', { name: /播放/ }).click()
    await page.getByText(/Cargo 完成/).waitFor()
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    await page.locator('.VPNavBarSearchButton').click()
    await page.locator('input[type="search"], .VPLocalSearchBox input').first().fill('调度')
    await page.locator('.VPLocalSearchBox a[href*="/zh/"]').first().click()
    await page.waitForURL(/\/devq\/zh\/.+\.html/)
    for (const prefix of ['', 'zh/']) {
      for (const route of ['', 'guide.html']) {
        await page.goto(base + prefix + route)
        await page.locator('h1').first().waitFor()
        assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), page.url())
      }
    }
    assert.deepEqual(errors, [])
    console.log('Verified language switching, demos, Chinese search and mobile layouts.')
  } finally {
    server.close()
  }
} finally {
  await browser.close()
}
