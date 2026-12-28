<script setup>
import { computed, ref, onUnmounted } from 'vue'
import { useData } from 'vitepress'
import Icon from './Icon.vue'
import QueueArt from './QueueArt.vue'

const { lang } = useData()
const zh = computed(() => lang.value === 'zh-CN')
const jobs = ['cargo test', 'swift build', 'pnpm test']
// Illustrative reservations on an eight-core budget. A null entry is waiting.
const frames = [
  { cores: [5, 3, null], text: 'All eight cores are reserved. pnpm waits.', cn: '8 核已全部预留，pnpm 正在等待。' },
  { cores: [0, 3, 4], text: 'Cargo finishes. The waiting job starts.', cn: 'Cargo 完成，等待中的测试开始。' },
  { cores: [0, 0, 0], text: 'All jobs finished. The pool is free.', cn: '所有任务完成，资源已释放。' }
]
const index = ref(0)
const frame = computed(() => frames[index.value])
const slots = computed(() => frame.value.cores.flatMap((n, i) => Array(n ?? 0).fill(i)))
const finished = computed(() => index.value === frames.length - 1)
const timer = ref(null)
const action = computed(() => {
  if (timer.value) return zh.value ? '暂停' : 'Pause'
  if (finished.value) return zh.value ? '重播' : 'Replay'
  return zh.value ? '播放演示' : 'Play demo'
})

function pause() {
  clearInterval(timer.value)
  timer.value = null
}
function seek(i) {
  pause()
  index.value = i
}
function toggle() {
  if (timer.value) return pause()
  if (finished.value) index.value = 0
  timer.value = setInterval(() => {
    index.value++
    if (finished.value) pause()
  }, 3000)
}
onUnmounted(pause)
</script>

<template>
  <section v-if="$slots.default" class="intro">
    <slot />
    <QueueArt :jobs="jobs" :cores="frame.cores" :slots="slots" :playing="!!timer" @click="toggle"
      :title="action" :aria-label="(zh ? '调度动画 · ' : 'Queue animation · ') + action" />
  </section>
  <figure id="demo" class="demo" :aria-label="zh ? '调度演示' : 'Queue demo'">
    <div class="bar">
      <div class="lights" aria-hidden="true"><i></i><i></i><i></i></div>
      <span>devq status --watch</span>
      <button class="play" @click="toggle">
        <Icon :name="timer ? 'pause' : finished ? 'replay' : 'play'" />
        {{ action }}
      </button>
    </div>
    <div class="screen">
      <div class="jobs">
        <div v-for="(job, i) in jobs" :key="job" class="job" :data-job="i">
          <span class="name"><i></i>{{ job }}</span>
          <span v-if="frame.cores[i] === null" class="waiting"><Icon name="clock" />{{ zh ? '等待' : 'Waiting' }}</span>
          <span v-else-if="frame.cores[i] === 0"><Icon name="check" />{{ zh ? '完成' : 'Done' }}</span>
          <span v-else class="running"><i></i>{{ zh ? '运行中' : 'Running' }}</span>
          <span>{{ frame.cores[i] ? frame.cores[i] + (zh ? ' 核' : ' cores') : '—' }}</span>
        </div>
      </div>
      <div class="budget">
        <div class="capacity">{{ zh ? 'CPU 预留' : 'CPU reserved' }} <span>{{ slots.length }} / 8 {{ zh ? '核' : 'cores' }}</span></div>
        <div class="meter" aria-hidden="true"><i v-for="n in 8" :key="n" :data-job="slots[n - 1]" :style="{ '--slot': n - 1 }" /></div>
        <div class="timeline">
          <div role="group" :aria-label="zh ? '选择演示步骤' : 'Select demo step'">
            <button v-for="(_, i) in frames" :key="i" @click="seek(i)"
              :aria-label="zh ? '第 ' + (i + 1) + ' 步' : 'Step ' + (i + 1)" :aria-pressed="index === i" />
          </div>
          <span aria-live="polite">{{ zh ? frame.cn : frame.text }}</span>
        </div>
      </div>
    </div>
  </figure>
</template>

<style scoped>
.demo {
  --rule: #ffffff1c;
  overflow: hidden;
  border-radius: 20px;
  color: #f7f7fa;
  background: #1b1c24;
  font: 15px/1.5 var(--vp-font-family-mono);
  box-shadow: 0 16px 36px -18px #16172550, 0 2px 5px #1617251a;
  container-type: inline-size;
}
:global(.vp-doc .demo) { margin: 32px 0 }
.demo .bar, .demo .play, .demo .lights, .demo .job span,
.demo .capacity, .demo .timeline, .demo .timeline div { display: flex; align-items: center }
.demo .bar {
  background: #25262f;
  border-bottom: 1px solid var(--rule);
  padding: 12px 24px;
  gap: 22px;
  font-size: 14px;
  color: #e2e2e9;
}
.lights { gap: 7px }
.lights i { width: 12px; height: 12px; border-radius: 50%; background: #ff635b }
.lights i:nth-child(2) { background: #ffbd44 }
.lights i:last-child { background: #32c758 }
.demo button { cursor: pointer; color: white }
.demo .play {
  margin-left: auto;
  background: #ffffff14;
  border: 1px solid #ffffff1a;
  border-radius: 20px;
  padding: 8px 15px;
  gap: 7px;
  font: 580 13px/18px var(--vp-font-family-base);
  transition: background .18s;
}
.demo .play:hover { background: #ffffff26 }
.demo .glyph { width: 15px; height: 15px; stroke-width: 2 }
.demo .play .glyph { width: 13px }
.demo .screen { display: grid; grid-template-columns: 1fr 1fr; padding: 26px 0; align-items: center }
.demo .jobs, .demo .budget { padding: 0 4cqi }
.demo .jobs { border-right: 1px solid var(--rule) }
.demo .job {
  display: grid;
  grid-template-columns: 1.5fr 1fr auto;
  color: #bec0cd;
  height: 44px;
  font-size: 14px;
}
.demo .job span { gap: 7px }
.demo .job .name { color: white; font-size: 16px; gap: 12px }
.demo .job .name i { width: 10px; height: 10px; background: var(--job-color); border-radius: 3px }
.demo .job span:last-child { justify-content: end; width: 7ch }
.demo .running { color: #75e6af }
.demo .waiting { color: #ffcf76 }
.demo .running i { width: 7px; height: 7px; margin: 0 4px; background: currentColor; border-radius: 50% }
.demo .capacity { justify-content: space-between; font-size: 14px; color: #c5c6d1 }
.demo .capacity span { color: white }
.demo .meter { display: flex; gap: 7px; margin: 14px 0 }
.demo .meter i {
  flex: 1;
  height: 32px;
  border-radius: 5px;
  background: var(--job-color, #383943);
  transition: background .3s;
  transition-delay: calc(var(--slot) * 28ms);
}
.demo .timeline { gap: 15px; color: #c5c6d1; font: 14px/1.5 var(--vp-font-family-base); min-height: 42px }
.demo .timeline button { width: 30px; height: 42px }
.demo .timeline button::after {
  content: '';
  display: block;
  margin: auto;
  background: #868792;
  height: 7px;
  width: 7px;
  border-radius: 5px;
  transition: width .25s, background .25s;
}
.demo .timeline button:hover::after { background: #adaeb5 }
.demo .timeline button[aria-pressed="true"]::after { background: white; width: 20px }
@container (max-width: 850px) {
  .demo .screen { grid-template-columns: 1fr; padding: 0 6cqi }
  .demo .jobs, .demo .budget { padding: 20px 0; border: 0 }
  .demo .jobs { border-bottom: 1px solid var(--rule) }
  .demo .job span:last-child { width: auto }
  .demo .job { grid-template-columns: 1.45fr 1fr .8fr }
}
@container (max-width: 475px) {
  .demo .lights { display: none }
  .demo .bar { padding: 10px 5cqi; gap: 4px; font-size: 12px }
  .demo .play { padding: 7px 10px; font-size: 12px }
  .demo .job { height: 36px; font-size: 12px }
  .demo .job .name { font-size: 13px; gap: 7px }
  .demo .job span { gap: 3px }
  .demo .job .name i { width: 7px; height: 7px; border-radius: 2px }
  .demo .capacity, .demo .timeline { font-size: 13px }
  .demo .timeline { gap: 8px }
  .demo .meter { gap: 4px; margin: 10px 0 }
  .demo .meter i { height: 24px; border-radius: 4px }
}
</style>
