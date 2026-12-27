// Produce a local, self-contained review sheet alongside the PR preview.
// Never interpolate Markdown or diff contents into executable HTML.
import { execFileSync } from 'node:child_process'
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs'
import { pages, repo } from './pages.mjs'

const base = process.argv[2]
if (!/^[a-f0-9]{40,64}$/.test(base)) throw new Error('Pass the base commit SHA')
const diff = file => execFileSync('git', ['diff', '--no-ext-diff', base, 'HEAD', '--', file],
  { cwd: '..', encoding: 'utf8' })
const html = s => s.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;')
const summary = ['### Chinese translation review', '', 'Source | Translation | Status', '---|---|---']
const cards = []
for (const { source, translation, en, zh } of pages) {
  const changes = diff(source)
  const localized = diff(translation)
  if (!changes && !localized) continue
  const status = !changes ? 'Chinese only' : localized ? 'Both edited' : 'Review Chinese'
  summary.push('[' + en + '](' + repo + '/blob/main/' + source + ') | [' + zh + '](' +
    repo + '/blob/main/' + translation + ') | ' + status)
  if (changes && !localized) console.log('::warning file=' + translation + '::Check changes in ' + source)
  cards.push('<section><h2>' + html(zh) + ' · ' + status + '</h2><div><pre>' +
    html(changes || 'English unchanged') + '</pre><textarea aria-label="' + translation +
    '">' + html(readFileSync('../' + translation, 'utf8')) + '</textarea></div>' +
    '<button data-file="' + translation + '">保存 ' + translation + '</button> ' +
    (changes ? '<button class="translate" disabled>检查本机翻译支持</button><pre hidden aria-live="polite"></pre>' : '') +
    '</section>')
}
if (!cards.length) summary.splice(2, 2, 'No paired sources changed.')
const report = summary.join('\n') + '\n'
if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, report)
else console.log(report)
writeFileSync('preview/review.html', `<!doctype html><html lang="zh-CN"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1"><title>devq · 双语校对</title>
<style>
body{margin:auto;padding:2rem;max-width:1400px;background:#faf9f5;color:#20221e;font:16px system-ui}
div{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,420px),1fr));gap:1rem}
pre,textarea{margin:0;box-sizing:border-box;border:1px solid #ddd;padding:1rem;overflow:auto;
height:60vh;white-space:pre-wrap;overflow-wrap:anywhere;background:white;font:14px/1.6 monospace}
button{padding:.7rem 1rem;margin:1rem 0;border:none;color:white;background:#b83719;border-radius:6px}
button:disabled{background:#676760}section>pre{height:auto}
</style><h1>devq · 双语校对</h1>
<p>对照英文变更修改中文原文。保存后将下载的文件放回按钮标注的路径，通过 PR 提交。刷新前请保存修改。</p>
<p>支持本机翻译的浏览器可试译新增英文行。译文仅供参考，请保留命令、链接和 Markdown 格式。</p>
${cards.join('') || '<p>本次没有文档内容变更。</p>'}
<script>
for (const button of document.querySelectorAll('[data-file]')) {
  button.onclick = () => {
    const a = document.createElement('a')
    a.download = button.dataset.file.split('/').pop()
    a.href = URL.createObjectURL(new Blob([button.parentNode.querySelector('textarea').value], {type:'text/plain'}))
    a.click()
    setTimeout(() => URL.revokeObjectURL(a.href), 5000)
  }
}
async function offerTranslation(button) {
  const options = {sourceLanguage:'en', targetLanguage:'zh'}
  const lines = button.parentNode.querySelector('pre').textContent.split('\\n')
    .filter(line => line.startsWith('+') && !line.startsWith('+++') && /[a-z]/i.test(line))
    .map(line => line.slice(1))
  if (!lines.length) return button.remove()
  button.textContent = '本机翻译不可用'
  if (!('Translator' in self)) return
  const state = await Translator.availability(options)
  if (state === 'unavailable') return
  button.textContent = state === 'available' ? '试译新增英文行' : '下载浏览器语言包并试译'
  button.disabled = false
  let active
  button.onclick = async () => {
    const output = button.nextElementSibling
    if (active) {
      active.abort()
      return
    }
    active = new AbortController()
    const { signal } = active
    const timeout = setTimeout(() => active.abort(), 120000)
    output.hidden = false
    output.textContent = '正在准备本机翻译…'
    button.textContent = '取消试译'
    let translator
    try {
      translator = await Translator.create({...options, signal, monitor(m) {
        m.addEventListener('downloadprogress', e => {
          output.textContent = '正在下载语言包 ' + Math.round(e.loaded * 100) + '%'
        })
      }})
      output.textContent = ''
      for (const line of lines) output.textContent += await translator.translate(line, { signal }) + '\\n'
    } catch {
      output.textContent = '本机翻译未完成，请重试或对照原文校对。'
    } finally {
      clearTimeout(timeout)
      active = null
      button.textContent = '重新试译'
      translator?.destroy()
    }
  }
}
for (const button of document.querySelectorAll('.translate')) offerTranslation(button).catch(() => {})
</script></html>`)
