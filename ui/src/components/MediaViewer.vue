<script setup lang="ts">
import { computed, ref } from 'vue'
import { isDarkTheme } from '../ui'
import Icon from './Icon.vue'

const props = defineProps<{
  kind: 'image' | 'video' | 'audio' | 'pdf' | 'html' | 'svg'
  src?: string
  code?: string
  name?: string
  size?: number
}>()

const zoom = ref(1)
const natural = ref('')
const zoomPct = computed(() => Math.round(zoom.value * 100) + '%')
function stepZoom(delta: number) {
  zoom.value = Math.min(4, Math.max(0.25, Math.round((zoom.value + delta) * 4) / 4))
}
function onImgLoad(e: Event) {
  const img = e.target as HTMLImageElement
  if (img.naturalWidth && img.naturalHeight) natural.value = `${img.naturalWidth} × ${img.naturalHeight}`
}
const htmlDoc = computed(() => {
  if (props.kind === 'svg' && props.code) {
    const bg = isDarkTheme.value ? '#111316' : '#fcfbf8'
    const fg = isDarkTheme.value ? '#e8eaed' : '#1c1f21'
    return `<!doctype html><html><head><meta charset="utf-8"><style>html,body{margin:0;min-height:100vh;display:grid;place-items:center;background:${bg};color:${fg}}svg{max-width:100%;max-height:100vh;height:auto}</style></head><body>${props.code}</body></html>`
  }
  return props.code || ''
})
</script>

<template>
  <div class="mv">
    <div v-if="kind === 'image'" class="mv-bar small">
      <span class="mono truncate">{{ name }}</span>
      <span v-if="natural" class="muted num">{{ natural }}</span>
      <span class="grow"></span>
      <button v-tip="'Zoom out'" class="icon-btn" aria-label="Zoom out" @click="stepZoom(-0.25)"><Icon name="zoom-out" :size="14" /></button>
      <button v-tip="'Reset zoom'" class="btn sm quiet num" @click="zoom = 1">{{ zoomPct }}</button>
      <button v-tip="'Zoom in'" class="icon-btn" aria-label="Zoom in" @click="stepZoom(0.25)"><Icon name="zoom-in" :size="14" /></button>
    </div>

    <div v-if="kind === 'image'" class="mv-stage checker">
      <img :src="src" :alt="name || 'Image preview'" class="mv-img" :style="{ transform: `scale(${zoom})` }" @load="onImgLoad" />
    </div>

    <div v-else-if="kind === 'video'" class="mv-stage dark">
      <video controls preload="metadata" width="960" height="540" :src="src" class="mv-video"></video>
    </div>

    <div v-else-if="kind === 'audio'" class="mv-stage">
      <div class="mv-audio-card panel">
        <Icon name="audio" :size="26" />
        <strong class="mono truncate">{{ name }}</strong>
        <audio controls preload="metadata" :src="src"></audio>
      </div>
    </div>

    <div v-else-if="kind === 'pdf'" class="mv-frame-wrap">
      <iframe :src="src" :title="name || 'PDF preview'" class="mv-frame"></iframe>
    </div>

    <div v-else-if="kind === 'html' || kind === 'svg'" class="mv-frame-wrap">
      <iframe
        v-if="code !== undefined"
        sandbox="allow-scripts"
        referrerpolicy="no-referrer"
        :srcdoc="htmlDoc"
        :title="name || 'Live preview'"
        class="mv-frame white"
      ></iframe>
      <iframe
        v-else
        sandbox="allow-scripts"
        referrerpolicy="no-referrer"
        :src="src"
        :title="name || 'Live preview'"
        class="mv-frame white"
      ></iframe>
    </div>
  </div>
</template>

<style scoped>
.mv {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  min-width: 0;
}
.mv-bar {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  height: 36px;
  padding: 0 12px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
}
.grow {
  flex: 1;
}
.mv-stage {
  flex: 1;
  min-height: 0;
  overflow: auto;
  display: grid;
  place-items: center;
  padding: 20px;
}
.mv-stage.checker {
  background-color: var(--sunken);
  background-image:
    linear-gradient(45deg, color-mix(in srgb, var(--ink) 6%, transparent) 25%, transparent 25%),
    linear-gradient(-45deg, color-mix(in srgb, var(--ink) 6%, transparent) 25%, transparent 25%),
    linear-gradient(45deg, transparent 75%, color-mix(in srgb, var(--ink) 6%, transparent) 75%),
    linear-gradient(-45deg, transparent 75%, color-mix(in srgb, var(--ink) 6%, transparent) 75%);
  background-size: 20px 20px;
  background-position: 0 0, 0 10px, 10px -10px, -10px 0;
}
.mv-stage.dark {
  background: #0b0d10;
}
.mv-img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  transform-origin: center center;
  transition: transform var(--t-fast) ease;
  border-radius: 4px;
}
.mv-video {
  max-width: 100%;
  max-height: 100%;
  width: auto;
  height: auto;
  border-radius: var(--r-md);
  background: #000;
}
.mv-audio-card {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
  padding: 24px 28px;
  max-width: 480px;
  width: 100%;
}
.mv-audio-card audio {
  width: 100%;
}
.mv-frame-wrap {
  flex: 1;
  min-height: 0;
  display: flex;
}
.mv-frame {
  width: 100%;
  height: 100%;
  border: 0;
  background: var(--surface);
}
.mv-frame.white {
  background: var(--raised);
}
</style>
