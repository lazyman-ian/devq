<script setup>
import { computed, ref, onUnmounted } from 'vue'
import { useData } from 'vitepress'

const { lang } = useData()
const zh = computed(() => lang.value === 'zh-CN')
const jobs = ['cargo test', 'swift build', 'pnpm test']
// Illustrative reservations on an eight-core budget, sampled at three instants.
const frames = [
  {cores: [5, 3, 0], text: 'The third job waits for capacity.', cn: '前两个任务占满预算，第三个等待。'},
  {cores: [0, 3, 4], text: 'Cargo finishes. The waiting job starts.', cn: 'Cargo 完成，等待中的测试开始。'},
  {cores: [0, 0, 0], text: 'All jobs finished. The pool is free.', cn: '所有任务完成，资源已释放。'}
]
const index = ref(0)
const frame = computed(() => frames[index.value])
const used = computed(() => frame.value.cores.reduce((a, b) => a + b, 0))
const timer = ref(null)
function pause() {
  clearInterval(timer.value)
  timer.value = null
}
function next() {
  index.value = (index.value + 1) % frames.length
  if (index.value === frames.length - 1) pause()
}
function toggle() {
  if (timer.value) return pause()
  next()
  if (index.value !== frames.length - 1) timer.value = setInterval(next, 2800)
}
onUnmounted(pause)
</script>

<template>
  <figure class="demo">
    <div class="bar"><span aria-hidden="true">● ● ●</span> {{ zh ? '调度演示' : 'Queue demo' }} <b>0{{ index + 1 }} / 03</b></div>
    <div class="screen">
      <div class="command"><strong>❯</strong> devq status --watch</div>
      <div class="meter">
        <i v-for="n in 8" :key="n" :class="{lit:n <= used}" />
      </div>
      <div class="capacity">{{ zh ? '预留 CPU' : 'CPU reserved' }} <span>{{ used }} / 8 {{ zh ? '核' : 'cores' }}</span></div>
      <div v-for="(job,i) in jobs" :key="job" class="row">
        <span class="job">{{ job }}</span>
        <span v-if="frame.cores[i]" class="running">● {{ zh ? '运行' : 'running' }}</span>
        <span v-else-if="!index" class="waiting">◌ {{ zh ? '等待' : 'waiting' }}</span>
        <span v-else>✓ {{ zh ? '完成' : 'done' }}</span>
        <span>{{ frame.cores[i] || '—' }}</span>
      </div>
    </div>
    <figcaption>
      <button @click="toggle">{{ timer ? (zh ? '暂停' : 'Pause') : index === 2 ? (zh ? '↻ 重播' : '↻ Replay') : (zh ? '▶ 播放' : '▶ Play') }}</button>
      <span aria-live="polite">{{ zh ? frame.cn : frame.text }}</span>
    </figcaption>
  </figure>
</template>
