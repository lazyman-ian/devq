import { defineConfig } from 'vitepress'

const repo = 'https://github.com/lazyman-ian/devq'
const sections = [
  ['guide', 'Getting started', '快速上手'],
  ['scheduling', 'Scheduling', '调度原理'],
  ['architecture', 'Architecture', '架构设计'],
  ['agents', 'Agent hooks', '编程助手'],
  ['plugins', 'Plugins', '插件开发'],
  ['upgrading', 'Upgrading', '升级指南'],
  ['releasing', 'Releases', '发布与验证'],
  ['changelog', 'Changelog', '更新日志']
]
function locale(zh) {
  const prefix = zh ? '/zh/' : '/'
  const items = sections.map(([path, en, cn]) => ({ text: zh ? cn : en, link: prefix + path }))
  return {
    label: zh ? '简体中文' : 'English',
    lang: zh ? 'zh-CN' : 'en-US',
    description: zh ? '在 Mac 的终端和编程助手之间共享构建和测试队列。' : 'One local build and test queue for terminals and coding agents on macOS.',
    themeConfig: {
      nav: [
        { text: zh ? '文档' : 'Docs', link: prefix + 'guide' },
        items[3], items[7],
        { text: zh ? '讨论区' : 'Discussions', link: repo + '/discussions' }
      ],
      sidebar: [{text: zh ? '使用指南' : 'Guide', items}],
      outline: { label: zh ? '本页目录' : 'On this page' },
      docFooter: zh ? {prev: '上一页', next: '下一页'} : {},
      footer: {message: 'devq · MIT', copyright: '© devq contributors'}
    }
  }
}
export default defineConfig({
  title: 'devq',
  base: '/devq/',
  srcDir: 'content',
  head: [['link', {rel: 'icon', href: '/devq/mark.svg'}]],
  locales: {root: locale(false), zh: locale(true)},
  themeConfig: {
    logo: '/mark.svg',
    socialLinks: [{icon: 'github', link: repo}],
    search: {provider: 'local', options: {
      locales: {zh: {translations: {
        button: {buttonText: '搜索文档', buttonAriaLabel: '搜索文档'},
        modal: {
          noResultsText: '没有匹配的结果', resetButtonTitle: '清除搜索', displayDetails: '显示详情',
          footer: {navigateText: '选择结果', selectText: '打开', closeText: '关闭'}
        }
      }}}
    }}
  },
  vite: {publicDir: '../public'}
})
