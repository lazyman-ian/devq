export const repo = 'https://github.com/lazyman-ian/devq'
export const sections = [
  ['guide', 'Getting started', '快速上手'],
  ['scheduling', 'Scheduling', '调度原理'],
  ['architecture', 'Architecture', '架构设计'],
  ['agents', 'Agent hooks', '编程助手'],
  ['plugins', 'Plugins', '插件开发'],
  ['upgrading', 'Upgrading', '升级指南'],
  ['releasing', 'Releases', '发布与验证'],
  ['changelog', 'Changelog', '更新日志']
]

export const homepage = 'https://lazyman-ian.github.io/devq/'
export const pages = sections.map(([slug, en, zh]) => ({
  slug, en, zh,
  source: slug === 'guide' ? 'README.md' : slug === 'changelog' ? 'CHANGELOG.md' : 'docs/' + slug + '.md',
  translation: slug === 'guide' ? 'docs/zh-CN.md' : 'site/zh/' + slug + '.md'
}))
