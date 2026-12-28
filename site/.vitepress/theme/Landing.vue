<script setup>
import { computed, ref, onUnmounted } from 'vue'
import { useData, withBase } from 'vitepress'
import QueueDemo from './QueueDemo.vue'
import Icon from './Icon.vue'

const { lang } = useData()
const zh = computed(() => lang.value === 'zh-CN')
const url = page => withBase((zh.value ? '/zh/' : '/') + page + '.html')
const recording = computed(() => withBase(zh.value ? '/builds-zh' : '/builds'))
const command = 'brew install lazyman-ian/goku/devq'
const copied = ref('')
let reset
async function copy() {
  clearTimeout(reset)
  try {
    await navigator.clipboard.writeText(command)
    copied.value = 'success'
  } catch {
    copied.value = 'manual'
  }
  reset = setTimeout(() => copied.value = '', 2400)
}
onUnmounted(() => clearTimeout(reset))

const links = [
  ['scheduling', 'terminal', 'devq why', 'Preview a job', '预览任务', 'Check worker limits and locks before you run a command.', '不启动命令，就能查看并发上限和互斥锁。'],
  ['agents', 'layers', 'devq init --dry-run', 'Connect an agent', '接入编程助手', 'Send builds from Claude Code and Codex to the same queue.', '让 Claude Code 和 Codex 的构建进入同一队列。'],
  ['plugins', 'sliders', 'devq plugins', 'Set your own limits', '自定义并发上限', 'Add a rule for your team’s tools with a single JSON file.', '用一个 JSON 文件，为团队的工具添加调度规则。']
]
</script>

<template>
  <main class="landing">
    <QueueDemo>
      <div class="lead">
        <div class="kicker"><Icon name="laptop" /> macOS <i></i> Apple Silicon + Intel</div>
        <h1 v-if="zh">多个终端，<br><em>一个队列。</em></h1>
        <h1 v-else>Many terminals.<br><em>One queue.</em></h1>
        <p>{{ zh ? 'devq 让不同项目的构建、测试和编程助手共享 Mac 的 CPU 和内存，无需常驻服务。' : 'devq gives builds, tests and coding agents a shared CPU and memory budget on your Mac. No daemon required.' }}</p>
        <div class="install">
          <span aria-hidden="true">$</span>
          <code>{{ command }}</code>
          <button @click="copy" :aria-label="zh ? '复制安装命令' : 'Copy install command'">
            <Icon :name="copied === 'success' ? 'check' : 'copy'" />
          </button>
          <small role="status">
            <template v-if="copied === 'success'">{{ zh ? '已复制' : 'Copied' }}</template>
            <template v-if="copied === 'manual'">{{ zh ? '请选中命令手动复制' : 'Select and copy manually' }}</template>
          </small>
        </div>
        <div class="start">
          <a class="primary" :href="url('guide')">{{ zh ? '快速上手' : 'Get started' }} <Icon name="arrow" /></a>
          <a :href="url('architecture')"><Icon name="book" /> {{ zh ? '了解调度原理' : 'How it works' }}</a>
        </div>
      </div>
    </QueueDemo>

    <section id="comparison" class="comparison" aria-labelledby="comparison-title">
      <div>
        <div class="kicker"><Icon name="clock" />{{ zh ? '实测回放' : 'Recorded run' }} <i></i> 0:26</div>
        <h2 id="comparison-title">{{ zh ? '一台 Mac，三个构建。' : 'Three builds on one Mac.' }}</h2>
        <p>
          {{ zh
            ? '同时构建三份相同的源码。两轮实测中，devq 都降低了内存峰值，整批构建也花了更长时间。'
            : 'We started three clean Cargo builds together. In both rounds, devq reduced peak RSS and the batch took longer.' }}
          <a :href="url('guide') + (zh ? '#同时启动三个-cargo-构建-用不用-devq-有什么区别' : '#three-simultaneous-cargo-builds-with-and-without-devq')">
            {{ zh ? '查看测试方法' : 'How we measured' }}
          </a>
        </p>
        <table>
          <thead>
            <tr>
              <th scope="col">{{ zh ? '第一轮' : 'Round one' }}</th>
              <th scope="col">{{ zh ? '直接运行' : 'Direct' }}</th>
              <th scope="col">{{ zh ? '使用 devq' : 'With devq' }}</th>
            </tr>
          </thead>
          <tbody>
            <tr><th scope="row">{{ zh ? 'RSS 峰值' : 'Peak RSS' }}</th><td>5.51 GiB</td><td>1.84 GiB</td></tr>
            <tr><th scope="row">{{ zh ? '整批用时' : 'Batch time' }}</th><td>6.14 s</td><td>20.40 s</td></tr>
          </tbody>
        </table>
        <div class="downloads">
          <a :href="recording + '.mp4'" download>{{ zh ? '下载视频' : 'Download video' }} <Icon name="download" /></a>
          <a :href="withBase('/builds.json')" download>{{ zh ? '两轮数据' : 'Both rounds' }} (JSON) <Icon name="download" /></a>
        </div>
      </div>
      <video controls playsinline preload="metadata" width="1440" height="900"
        :src="recording + '.mp4'" :poster="recording + '.webp'"
        :aria-label="zh ? '直接运行和使用 devq 的终端记录与内存曲线' : 'Terminal output and memory use with and without devq'" />
    </section>

    <section class="jump">
      <a v-for="[page, icon, cmd, title, cn, text, desc] in links" :key="page" :href="url(page)">
        <Icon :name="icon" />
        <h2>{{ zh ? cn : title }} <Icon name="arrow" /></h2>
        <p>{{ zh ? desc : text }}</p>
        <code>{{ cmd }}</code>
      </a>
    </section>
  </main>
</template>
