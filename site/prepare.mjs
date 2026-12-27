// Copy only public documentation. Source links stay on GitHub.
import { mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs'

const source = file => readFileSync('../' + file, 'utf8')
const github = 'https://github.com/lazyman-ian/devq/blob/main/'
const pages = ['agents', 'architecture', 'plugins', 'releasing', 'scheduling', 'upgrading']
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
const guide = source('README.md').match(/\*\*One build[^]*?(?=\n## Project\n)/)
if (!guide) throw new Error('Check the README sections used by the getting started guide')
write('guide', '# Getting started\n\n' + guide[0]
  .replaceAll('](docs/zh-CN.md)', '](/zh/guide.md)')
  .replaceAll('](docs/', '](')
  .replaceAll('](examples/', '](' + github + 'examples/'))
write('zh/guide', source('docs/zh-CN.md'))
for (const page of pages) {
  write(page, source('docs/' + page + '.md'))
  write('zh/' + page, source('site/zh/' + page + '.md'))
}
write('changelog', source('CHANGELOG.md'))
write('zh/changelog', source('site/zh/changelog.md'))
