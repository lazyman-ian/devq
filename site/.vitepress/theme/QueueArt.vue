<script setup>
import { useData, withBase } from 'vitepress'

defineProps({ jobs: Array, cores: Array, slots: Array, playing: Boolean })
const { lang } = useData()
const wires = [
  'M188 91H232V97H238V103H244V154H250V160H256V166H300',
  'M188 91H300',
  'M188 91H232V85H238V79H244V28H250V22H256V16H300'
]
</script>

<template>
  <button class="illustration" :class="{ playing, full: slots.length === 8 }" aria-controls="demo">
    <svg viewBox="0 0 660 440" aria-hidden="true" xmlns="http://www.w3.org/2000/svg">
      <g v-for="(job, i) in jobs" :key="job" :data-job="i" :transform="'translate(0 ' + (i * 130) + ')'">
        <g fill="none">
          <path :d="wires[i]" stroke="#171629" stroke-width="14" />
          <path :d="wires[i]" stroke="#777488" stroke-width="6" />
          <path v-if="cores[i]" class="signal" :d="wires[i]" stroke="var(--job-color)" stroke-width="6" />
        </g>
        <path fill="#16152c" d="M12 42h174v5h5v5h5v78h-5v6h-5v5H12v-5H6v-6H1V52h5v-5h6Z"/>
        <path fill="var(--job-color)" d="M12 47h173v5h5v15H7V52h5Z"/>
        <path fill="#201c30" d="M15 54h6v6h-6zm12 0h6v6h-6zm12 0h6v6h-6zm121 0h18v6h-18z"/>
        <path fill="#2b2940" d="M7 72h183v57h-5v6H12v-6H7Z"/>
        <text x="19" y="97" font-size="20" fill="#fff"><tspan fill="var(--job-color)">&gt; </tspan>{{ job }}</text>
        <g v-if="cores[i]" fill="var(--job-color)">
          <rect v-for="n in cores[i]" :key="n" :x="20 + (n - 1) * 19" y="113" width="14" height="10" />
        </g>
        <text v-else-if="cores[i] === undefined" x="20" y="123" font-size="16" fill="#b8b8ca">
          {{ lang === 'zh-CN' ? '未提交' : 'Idle' }}
        </text>
        <text v-else x="20" y="123" font-size="16" :fill="cores[i] === null ? 'var(--job-color)' : '#83eba5'">
          {{ cores[i] === null ? (lang === 'zh-CN' ? '等待中…' : 'Waiting…') : (lang === 'zh-CN' ? '已完成' : 'Done') }}
        </text>
      </g>
      <image :href="withBase('/queue.webp')" x="230" width="440" height="440" />
      <path v-if="playing" class="beacon" fill="#ff9b24" d="M442 1h6v11h-6zM415 8h6v5h5v6h-6v-5h-5zM475 8h-6v5h-5v6h6v-5h5z"/>
      <g v-if="playing !== null">
        <g v-for="(_, i) in jobs" :key="i" :data-job="i" :transform="'translate(' + (428 + i * 22.5) + ' 365)'">
          <path class="led" :fill="!slots.length ? '#81f595' : cores[i] ? 'var(--job-color)' : '#454663'"
            stroke="#201c30" stroke-width="2" d="M-4-7h8v3h3v8h-3v3h-8v-3h-3v-8h3Z"/>
          <path v-if="cores[i] || !slots.length" fill="#fff" d="M-3-4h4v3h-4z"/>
        </g>
      </g>
      <path v-if="!slots.length" class="complete" fill="#81f595" d="M354 148h8v8h8v8h8v-8h8v-8h8v-8h8v-8h8v16h-8v8h-8v8h-8v8h-8v8h-8v-8h-8v-8h-8Z"/>
      <path v-else-if="playing === false" class="paused" fill="#ffcc62" d="M363 137h12v36h-12zm24 0h12v36h-12z"/>
      <g v-else fill="#81f595">
        <path d="M354 134h9v8h9v8h9v9h-9v8h-9v8h-9v-9h9v-8h8v-7h-8v-8h-9Z"/>
        <path class="cursor" d="M382 166h30v9h-30z"/>
      </g>
      <text x="549" y="171" text-anchor="end" font-size="24" fill="#e7e9fe">CPU {{ slots.length }}/8</text>
      <rect v-for="n in 8" :key="n" class="core" :data-job="slots[n - 1]" :x="354 + (n - 1) * 24.5" y="198" width="19" height="23" />
    </svg>
  </button>
</template>

<style scoped>
.illustration {
  position: relative;
  margin-left: 2%;
  isolation: isolate;
  cursor: pointer;
  font: 600 16px var(--vp-font-family-mono);
  text-align: left;
  border-radius: 12px;
}
.illustration::before {
  content: '';
  position: absolute;
  inset: -16% 0;
  z-index: -1;
  background: radial-gradient(var(--vp-c-text-2) 1px, transparent 1.2px) center / 20px 20px;
  mask-image: radial-gradient(ellipse, black 20%, transparent 72%);
  opacity: .23;
}
.illustration svg { width: 100% }
.core { fill: var(--job-color, #454663) }
.core, .led { transition: fill .25s }
.signal { stroke-dasharray: 16 24 }
@media (prefers-reduced-motion: no-preference) {
  .illustration:not(.playing) .cursor { animation: breathe 2.2s ease-in-out 2 }
  .beacon { animation: breathe 1.6s ease-in-out infinite }
  .complete { animation: confirm .36s steps(3) }
  .signal { animation: send .9s linear infinite paused }
  .full .signal { animation-duration: .6s }
  .playing .signal { animation-play-state: running }
  @keyframes breathe { 50% { opacity: .4 } }
  @keyframes confirm { from { transform: translateY(6px); opacity: .4 } }
  @keyframes send { to { stroke-dashoffset: -40 } }
}
@media (max-width: 59.99rem) {
  .illustration { margin: 0 auto; width: min(100%, 500px) }
}
</style>
