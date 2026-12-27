// Copy only public documentation. Source links stay on GitHub.
import { mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs'
import assert from 'node:assert/strict'
import { pages, repo } from './pages.mjs'

const source = file => readFileSync('../' + file, 'utf8')
const github = repo + '/blob/main/'
rmSync('content', { recursive: true, force: true })
mkdirSync('content/zh', { recursive: true })
function write(path, markdown) {
  writeFileSync('content/' + path + '.md', markdown
    .replaceAll('](../', '](' + github)
    .replace(/```mermaid[^]*?```/, '<QueueDemo />'))
}
for (const prefix of ['', 'zh/']) {
  write(prefix + 'index', '---\nlayout: page\nsidebar: false\ntitle: devq\n---\n\n<Landing />\n')
}

const versions = text => [...text.matchAll(/^## (\d+\.\d+\.\d+)\b/gm)].map(m => m[1])
for (const { slug, source: file, translation } of pages) {
  let en = source(file)
  let zh = source(translation)
  if (slug === 'guide') {
    const guide = en.match(/<!-- devq-guide:start -->([^]*?)<!-- devq-guide:end -->/)
    assert(guide, 'Restore the README guide markers')
    en = '# Getting started\n\n' + guide[1].trim()
      .replaceAll('](docs/zh-CN.md)', '](/zh/guide.md)')
      .replaceAll('](docs/', '](')
      .replaceAll('](examples/', '](' + github + 'examples/')
  }
  if (slug === 'changelog') {
    assert(versions(en).length, 'Missing version headings')
    assert.deepEqual(versions(zh), versions(en), 'Update the Chinese changelog for each release')
  }
  if (slug === 'releasing') {
    const command = en.match(/```sh\nfile=devq-[^]*?```/)
    assert(command && zh.includes('<!-- verify-download -->'), 'Missing shared download example')
    zh = zh.replace('<!-- verify-download -->', () => command[0])
  }
  write(slug, en)
  write('zh/' + slug, zh)
}
