<script setup lang="ts">
// A terminal inside the app, wired to one engine session. It shows what the program prints and
// sends back what is typed, so a CLI's own sign-in screens work here: menus, codes, prompts.
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { api } from '../api'
import { copyText, isDarkTheme } from '../ui'
import '@xterm/xterm/css/xterm.css'

const DARK_TERM_THEME = {
  background: '#17191a',
  foreground: '#e9e6dc',
  cursor: '#ff671f',
  cursorAccent: '#17191a',
  selectionBackground: 'rgba(255, 103, 31, 0.32)',
  black: '#1f2223',
  brightBlack: '#6b7175',
  red: '#ef6b62',
  brightRed: '#ff8a80',
  green: '#57c26d',
  brightGreen: '#7edb90',
  yellow: '#e0a93a',
  brightYellow: '#f3c665',
  blue: '#6aa7e8',
  brightBlue: '#8fc0f5',
  magenta: '#c58be0',
  brightMagenta: '#dba9f0',
  cyan: '#4fc1c4',
  brightCyan: '#7bdcdf',
  white: '#d6d3c8',
  brightWhite: '#f3f1ea',
}

const LIGHT_TERM_THEME = {
  background: '#f1eee6',
  foreground: '#1c1f21',
  cursor: '#d9480a',
  cursorAccent: '#f1eee6',
  selectionBackground: 'rgba(255, 103, 31, 0.24)',
  black: '#1c1f21',
  brightBlack: '#5f6468',
  red: '#b92b27',
  brightRed: '#d13a36',
  green: '#136c2f',
  brightGreen: '#1e8a3e',
  yellow: '#8a5800',
  brightYellow: '#a86c00',
  blue: '#1558a6',
  brightBlue: '#1d6cc7',
  magenta: '#7d2d94',
  brightMagenta: '#993ab5',
  cyan: '#0b6870',
  brightCyan: '#0e818a',
  white: '#d4cfc1',
  brightWhite: '#fcfbf8',
}

const props = defineProps<{ session: string }>()
const emit = defineEmits<{ exit: [code: number | null] }>()

const host = ref<HTMLElement | null>(null)
const loading = ref(true)
let term: import('@xterm/xterm').Terminal | null = null
let fit: import('@xterm/addon-fit').FitAddon | null = null
let observer: ResizeObserver | null = null
let alive = true
let reading: AbortController | null = null

// Keystrokes go out one request at a time, so they arrive in the order they were typed.
let queue: Promise<void> = Promise.resolve()
function send(data: string) {
  queue = queue.then(() =>
    api.post(`term/${props.session}/write`, { data }).then(
      () => {},
      () => {},
    ),
  )
}

function bytes(b64: string): Uint8Array {
  const bin = atob(b64)
  const out = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i)
  return out
}

async function pump() {
  let after = 0
  while (alive) {
    let r: { data: string; next: number; exited: boolean; code: number | null }
    try {
      reading = new AbortController()
      r = await api.get(`term/${props.session}/read?wait=1&after=${after}`, reading.signal)
    } catch (e: any) {
      if (!alive) return
      if (e?.status === 404) {
        emit('exit', null)
        return
      }
      await new Promise((done) => setTimeout(done, 800))
      continue
    }
    if (!alive) return
    if (r.data) term?.write(bytes(r.data))
    after = r.next
    if (r.exited) {
      emit('exit', r.code)
      return
    }
  }
}

function resize() {
  if (!term || !fit || !host.value?.offsetParent) return
  try {
    fit.fit()
  } catch {
    /* not laid out yet */
  }
}

onMounted(async () => {
  const [{ Terminal }, { FitAddon }, { WebLinksAddon }] = await Promise.all([import('@xterm/xterm'), import('@xterm/addon-fit'), import('@xterm/addon-web-links')])
  if (!alive || !host.value) return
  const mono = getComputedStyle(document.documentElement).getPropertyValue('--mono').trim() || 'monospace'
  term = new Terminal({
    fontFamily: mono,
    fontSize: 13,
    lineHeight: 1.25,
    cursorBlink: true,
    scrollback: 4000,
    allowProposedApi: false,
    theme: isDarkTheme.value ? DARK_TERM_THEME : LIGHT_TERM_THEME,
  })
  fit = new FitAddon()
  term.loadAddon(fit)
  // Sign-in links open in the system browser, where the user's accounts are.
  term.loadAddon(new WebLinksAddon((_e, url) => api.post('open', { url }).catch(() => {})))
  term.attachCustomKeyEventHandler((e) => {
    if (e.type !== 'keydown') return true
    const mod = e.ctrlKey || e.metaKey
    // Ctrl+C copies when text is selected; otherwise it interrupts the program as usual.
    if (mod && e.key.toLowerCase() === 'c' && term?.hasSelection()) {
      copyText(term.getSelection(), 'Copied')
      term.clearSelection()
      e.preventDefault()
      return false
    }
    // Leave Ctrl+V to the browser so its paste reaches the terminal as text.
    if (mod && e.key.toLowerCase() === 'v') return false
    return true
  })
  term.open(host.value)
  loading.value = false
  term.onData(send)
  term.onResize(({ cols, rows }) => api.post(`term/${props.session}/resize`, { cols, rows }).catch(() => {}))
  resize()
  observer = new ResizeObserver(resize)
  observer.observe(host.value)
  term.focus()
  pump()
})

watch(isDarkTheme, (dark) => {
  if (term) term.options.theme = dark ? DARK_TERM_THEME : LIGHT_TERM_THEME
})

onBeforeUnmount(() => {
  alive = false
  reading?.abort()
  observer?.disconnect()
  term?.dispose()
})

defineExpose({ focus: () => term?.focus() })
</script>

<template>
  <!-- Keys typed here belong to the program: Esc and Tab must not close or leave the dialog. -->
  <div class="term" @keydown.stop @contextmenu.stop>
    <div v-if="loading" class="term-wait small"><span class="spin"></span> Opening the terminal</div>
    <div ref="host" class="term-host"></div>
  </div>
</template>

<style>
.term {
  position: relative;
  min-height: 0;
  padding: 8px 4px 8px 10px;
  background: var(--term-bg);
}
.term-host {
  width: 100%;
  height: 100%;
}
.term-wait {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  color: var(--term-muted);
}
.term .xterm-viewport {
  scrollbar-width: thin;
  scrollbar-color: var(--term-scroll) transparent;
}
</style>
