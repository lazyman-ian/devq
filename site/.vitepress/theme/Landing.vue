<script setup>
import { computed, ref } from 'vue'
import { useData, withBase } from 'vitepress'
import QueueDemo from './QueueDemo.vue'

const { lang } = useData()
const zh = computed(() => lang.value === 'zh-CN')
const url = page => withBase((zh.value ? '/zh/' : '/') + page + '.html')
const command = 'brew install lazyman-ian/goku/devq'
const copied = ref('')
async function copy() {
  try {
    await navigator.clipboard.writeText(command)
    copied.value = zh.value ? '已复制' : 'Copied'
  } catch {
    copied.value = zh.value ? '请手动复制' : 'Select and copy manually'
  }
  setTimeout(() => copied.value = '', 2400)
}
const links = [
  ['scheduling', 'devq why', 'Preview a job', '预览任务', 'Check worker limits and locks before a command starts.', '提前查看工作进程上限和互斥锁。'],
  ['agents', 'devq --hook', 'Connect an agent', '接入编程助手', 'Route builds from Claude Code or Codex through the same queue.', '让 Claude Code 和 Codex 的构建进入同一队列。'],
  ['plugins', 'devq plugins', 'Add a rule', '添加项目规则', 'Set worker limits for your own tools with a JSON file.', '用 JSON 为团队的命令设置并发上限。']
]
</script>

<template>
  <main class="landing">
    <section class="intro">
      <div class="lead">
        <div class="kicker"><i></i> macOS &nbsp;/&nbsp; Apple Silicon + Intel</div>
        <h1 v-if="zh">多个终端，<br><em>一个队列。</em></h1>
        <h1 v-else>Many terminals.<br><em>One queue.</em></h1>
        <p>{{ zh ? 'devq 在构建、测试和编程助手之间分配 Mac 的 CPU 与内存。启动任务时自动调整并发，无需常驻服务。' : 'devq shares your Mac’s CPU and memory across builds, tests and coding agents. Each job gets a worker limit at launch. No daemon required.' }}</p>
        <div class="install">
          <code><span aria-hidden="true">$ </span>{{ command }}</code>
          <button @click="copy" :aria-label="zh ? '复制安装命令' : 'Copy install command'">
            <svg viewBox="0 0 24 24" width="19" height="19" stroke="currentColor" stroke-width="1.7" fill="none">
              <path v-if="copied" d="M3 12l6 6L21 5"/>
              <g v-else><rect x="8" y="8" width="13" height="13" rx="2"/><path d="M5 16H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h11a1 1 0 0 1 1 1v1"/></g>
            </svg>
          </button>
          <small role="status">{{ copied }}</small>
        </div>
        <div class="start">
          <a :href="url('guide')">{{ zh ? '快速上手' : 'Get started' }} <span>→</span></a>
          <a :href="url('architecture')">{{ zh ? '了解调度原理' : 'How it works' }}</a>
        </div>
      </div>
      <QueueDemo />
    </section>
    <section class="jump">
      <a v-for="[page, cmd, title, cn, text, desc] in links" :key="page" :href="url(page)">
        <code>{{ cmd }}</code>
        <h2>{{ zh ? cn : title }} <span>↗</span></h2>
        <p>{{ zh ? desc : text }}</p>
      </a>
    </section>
  </main>
</template>
