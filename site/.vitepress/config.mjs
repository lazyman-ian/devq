import { defineConfig } from 'vitepress'

import { homepage, repo, sections } from '../pages.mjs'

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
        ...items.filter(item => ['agents', 'changelog'].includes(item.link.slice(prefix.length))),
        { text: zh ? '讨论区' : 'Discussions', link: repo + '/discussions' }
      ],
      sidebar: [{text: zh ? '使用指南' : 'Guide', items}],
      outline: { label: zh ? '本页目录' : 'On this page' },
      docFooter: zh ? {prev: '上一页', next: '下一页'} : {},
      footer: {
        message: (zh ? '文档跟随 main 分支' : 'Docs follow main') +
          ' · <a href="' + repo + '/releases/latest">' + (zh ? '最新稳定版' : 'Latest stable release') + '</a>',
        copyright: 'MIT · © devq contributors'
      }
    }
  }
}
export default defineConfig({
  title: 'devq',
  base: '/devq/',
  sitemap: { hostname: homepage },
  transformHead({ page, title, description }) {
    page = page.replace(/[.]md$/, '.html')
    if (page === '404.html') return [['meta', { name: 'robots', content: 'noindex' }]]
    const route = page.replace(/(^|\/)index\.html$/, '$1')
    const slug = route.replace(/^zh\//, '')
    const url = homepage + route
    return [
      ['meta', { name: 'devq-commit', content: process.env.GITHUB_SHA || 'local' }],
      ['link', { rel: 'canonical', href: url }],
      ['link', { rel: 'alternate', hreflang: 'en-US', href: homepage + slug }],
      ['link', { rel: 'alternate', hreflang: 'zh-CN', href: homepage + 'zh/' + slug }],
      ['meta', { property: 'og:type', content: 'website' }],
      ['meta', { property: 'og:title', content: title }],
      ['meta', { property: 'og:description', content: description }],
      ['meta', { property: 'og:url', content: url }],
      ['meta', { property: 'og:image', content: homepage + 'share.png' }],
      ['meta', { property: 'og:image:width', content: '1280' }],
      ['meta', { property: 'og:image:height', content: '640' }],
      ['meta', { property: 'og:image:alt', content: 'devq — Many terminals. One queue.' }],
      ['meta', { name: 'twitter:card', content: 'summary_large_image' }]
    ]
  },
  srcDir: 'content',
  head: [
    ['link', { rel: 'icon', href: '/devq/mark.svg' }],
    ['link', { rel: 'apple-touch-icon', sizes: '180x180', href: '/devq/apple-touch-icon.png' }]
  ],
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
