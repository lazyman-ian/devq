import { readFileSync, existsSync } from 'node:fs'
import assert from 'node:assert/strict'
import { globSync } from 'node:fs'

const root = '.vitepress/dist'
const read = path => readFileSync(root + '/' + path, 'utf8')
assert(existsSync(root + '/mark.svg'))
for (const lang of ['', 'zh/']) {
  assert(read(lang + 'index.html').includes('brew install lazyman-ian/goku/devq'))
  assert(read(lang + 'guide.html').includes('cargo test'))
}
for (const path of globSync('**/*.html', { cwd: root })) {
  if (path === '404.html') continue
  const html = read(path)
  const peer = path.startsWith('zh/') ? path.slice(3) : 'zh/' + path
  assert(existsSync(root + '/' + peer), 'Missing translation for ' + path)
  for (const [, href] of html.matchAll(/href="(\/devq\/[^"]*)"/g)) {
    const url = new URL(href, 'https://example.org')
    const file = url.pathname.slice(6).replace(/(^|\/)$/, '$1index.html')
    assert(existsSync(root + '/' + file), path + ' → ' + href)
    if (url.hash && file.endsWith('.html')) {
      assert(read(file).includes('id="' + decodeURIComponent(url.hash.slice(1)) + '"'), path + ' → ' + href)
    }
  }
}
console.log('Verified static pages, language pairs and internal links.')
