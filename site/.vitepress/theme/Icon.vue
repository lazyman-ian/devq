<script setup>
defineProps({ name: String })
const paths = {
  laptop: 'M4 17V6a1.5 1.5 0 0 1 1.5-1.5h13A1.5 1.5 0 0 1 20 6v11M2 17h20l-.8 1.6a1.6 1.6 0 0 1-1.4.9H4.2a1.6 1.6 0 0 1-1.4-.9Z',
  copy: 'M8 10a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-9a2 2 0 0 1-2-2ZM15.5 5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v8.5a2 2 0 0 0 2 2',
  check: 'm4 12 5 5L20 6',
  arrow: 'M4 12h16m-7-7 7 7-7 7',
  book: 'M12 6Q8 3 2.5 5v14q5.5-2 9.5 1 4-3 9.5-1V5Q16 3 12 6Zm0 0v14',
  replay: 'M4 4v6h6M4 10a8.3 8.3 0 1 1 .7 6',
  play: 'M7 4.5v15L20 12Z',
  pause: 'M6 5h3v14H6zm9 0h3v14h-3z',
  terminal: 'M3 6a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Zm4 3 3 3-3 3m6 0h4',
  layers: 'm12 3 10 5-10 5L2 8Zm-10 9 10 5 10-5M2 16l10 5 10-5',
  sliders: 'M3 7h8m6 0h4M3 17h4m6 0h8M17 7a3 3 0 1 1-6 0 3 3 0 1 1 6 0Zm-4 10a3 3 0 1 1-6 0 3 3 0 1 1 6 0Z',
  download: 'M12 3v12m-5-5 5 5 5-5M4 15v3a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-3',
  clock: 'M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0ZM12 7v5l3 2',
}
</script>

<template>
  <svg class="glyph" aria-hidden="true" viewBox="0 0 24 24" width="20" height="20"
    :fill="name === 'play' || name === 'pause' ? 'currentColor' : 'none'"
    stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
    <path :d="paths[name]" />
  </svg>
</template>
