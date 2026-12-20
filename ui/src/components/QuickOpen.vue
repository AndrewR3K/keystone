<script setup lang="ts">
// Ctrl/Cmd+P: type part of a file name, press Enter. Files git ignores are left out.
import { nextTick, onMounted, ref, watch } from 'vue'
import { api, qs } from '../api'
import Modal from './Modal.vue'
import Icon from './Icon.vue'
import FileIcon from './FileIcon.vue'

const props = defineProps<{ projectId: string; recent: string[] }>()
const emit = defineEmits<{ close: []; pick: [path: string] }>()

const q = ref('')
const sel = ref(0)
const files = ref<string[]>([])
const total = ref(0)
const capped = ref(false)
const loading = ref(true)
const failed = ref('')
const list = ref<HTMLElement | null>(null)

let seq = 0
let timer = 0
async function search() {
  const mine = ++seq
  try {
    const r = await api.get('fs/search' + qs({ project: props.projectId, q: q.value.trim() }))
    if (mine !== seq) return
    // With nothing typed, the files already open come first.
    files.value = q.value.trim() ? r.files : [...props.recent, ...r.files.filter((f: string) => !props.recent.includes(f))].slice(0, 60)
    total.value = r.total
    capped.value = r.capped
    failed.value = ''
  } catch (e: any) {
    if (mine === seq) failed.value = e.message
  } finally {
    if (mine === seq) loading.value = false
  }
}
onMounted(search)
watch(q, () => {
  sel.value = 0
  window.clearTimeout(timer)
  timer = window.setTimeout(search, 70)
})
watch(sel, () => nextTick(() => list.value?.querySelector('.pal-row.sel')?.scrollIntoView({ block: 'nearest' })))

const nameOf = (p: string) => p.split('/').pop() || p
const dirOf = (p: string) => (p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '')

function onKey(e: KeyboardEvent) {
  const n = files.value.length
  if (e.key === 'ArrowDown') sel.value = n ? (sel.value + 1) % n : 0
  else if (e.key === 'ArrowUp') sel.value = n ? (sel.value - 1 + n) % n : 0
  else if (e.key === 'Enter') {
    if (files.value[sel.value]) emit('pick', files.value[sel.value])
  } else return
  e.preventDefault()
}
</script>

<template>
  <Modal bare top label="Go to file" :width="620" @close="emit('close')">
    <div class="pal-search">
      <Icon name="file" :size="17" />
      <input v-model="q" data-autofocus type="text" placeholder="Go to file: type part of its name or path" aria-label="Go to file" spellcheck="false" autocomplete="off" @keydown="onKey" />
      <kbd>Esc</kbd>
    </div>
    <div ref="list" class="pal-list" role="listbox">
      <button v-for="(f, i) in files" :key="f" class="pal-row qo-row" :class="{ sel: i === sel }" role="option" :aria-selected="i === sel" tabindex="-1" @mousemove="sel = i" @click="emit('pick', f)">
        <FileIcon :name="nameOf(f)" :size="16" />
        <span class="pal-label truncate">{{ nameOf(f) }}</span>
        <span class="pal-hint truncate">{{ dirOf(f) }}</span>
        <span v-if="!q.trim() && recent.includes(f)" class="pal-hint">open</span>
      </button>
      <p v-if="failed" class="pal-none muted">{{ failed }}</p>
      <p v-else-if="loading" class="pal-none muted"><span class="spin"></span> Reading the file list</p>
      <p v-else-if="!files.length" class="pal-none muted">{{ q.trim() ? `No file matches "${q}".` : 'This project has no files yet.' }}</p>
    </div>
    <footer class="pal-foot faint">
      <span><kbd>↑</kbd><kbd>↓</kbd> move</span>
      <span><kbd>Enter</kbd> open</span>
      <span class="qo-count">{{ capped ? 'First ' + total.toLocaleString() + ' files searched' : total.toLocaleString() + ' files' }}</span>
    </footer>
  </Modal>
</template>

<style>
.qo-row {
  grid-template-columns: 18px auto minmax(0, 1fr) auto;
}
.qo-count {
  margin-left: auto;
}
</style>
