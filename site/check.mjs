import { readFileSync, existsSync, globSync, statSync } from 'node:fs'
import assert from 'node:assert/strict'
import { homepage, pages } from './pages.mjs'

const root = '.vitepress/dist/'
const read = path => readFileSync(root + path, 'utf8')
const base = new URL(homepage)
const sitemap = read('sitemap.xml')
for (const asset of ['share.png', 'banner.png', 'banner.gif']) {
  const size = statSync(root + asset).size
  assert(size > 0 && size < 1_000_000, asset)
}
for (const lang of ['', 'zh/']) {
  assert(read(lang + 'index.html').includes('brew install lazyman-ian/goku/devq'))
  assert(read(lang + 'guide.html').includes('cargo test'))
  assert(read(lang + 'releasing.html').includes('SHA256SUMS'))
  for (const { slug } of pages) assert(existsSync(root + lang + slug + '.html'), slug)
}
let refs = 0
for (const path of globSync('**/*.html', { cwd: root })) {
  if (path === '404.html') continue
  const html = read(path)
  const route = path.replace(/(^|\/)index\.html$/, '$1')
  const canonical = homepage + route
  assert(sitemap.includes('<loc>' + canonical + '</loc>'), 'Missing sitemap entry for ' + path)
  assert(html.includes('rel="canonical" href="' + canonical + '"'), 'Wrong canonical for ' + path)
  assert(html.includes('property="og:image" content="' + homepage + 'share.png"'))
  for (const [lang, prefix] of [['en-US', ''], ['zh-CN', 'zh/']]) {
    const peer = homepage + prefix + route.replace(/^zh\//, '')
    assert(html.includes('hreflang="' + lang + '" href="' + peer + '"'), path + ' → ' + peer)
  }
  for (const [, href] of html.matchAll(/\s(?:href|src|poster)="([^"]+)"/g)) {
    const url = new URL(href, canonical)
    if (url.origin !== base.origin) continue
    assert(url.pathname.startsWith(base.pathname), 'Outside site base: ' + href)
    const file = decodeURIComponent(url.pathname.slice(base.pathname.length)).replace(/(^|\/)$/, '$1index.html')
    assert(existsSync(root + file) && statSync(root + file).isFile(), path + ' → ' + href)
    if (url.hash && file.endsWith('.html')) {
      assert(read(file).includes('id="' + decodeURIComponent(url.hash.slice(1)) + '"'), path + ' → ' + href)
    }
    refs++
  }
}
console.log('Verified sitemap, social cards, language pairs and', refs, 'local references.')
