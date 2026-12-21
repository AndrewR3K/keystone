<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { api } from '../api'
import { currentThread, go, project, state } from '../store'
import { act, kbd, onAct, openMenu, openProjectPicker, openRightTab, panels, setBottomHeight, setTerminal, toast, type MenuItem } from '../ui'
import { activeBrowserTab, fetchBrowserConsole, fetchBrowserNetwork, hasNativeBrowser, syncNativeBrowser } from '../browserBridge'
import { dbg, evalDebug } from '../debug'
import Icon from './Icon.vue'
import Term from './Term.vue'

interface ShellTab {
  id: string
  projectId: string
  label: string
  cwd: string
  exited: boolean
  code: number | null
}

type BuiltinBottomTab = 'output' | 'console' | 'debug-console'
interface OutputEntry {
  id: number
  ts: number
  level: 'info' | 'ok' | 'warn' | 'error'
  source: string
  text: string
}

const shells = ref<ShellTab[]>([])
const extraTabs = ref<BuiltinBottomTab[]>(loadExtraTabs())
const activeKey = ref<string>(localStorage.getItem('ks.bottom.active') || '')
const height = ref(panels.bottomHeight)
watch(
  () => panels.bottomHeight,
  (h) => {
    if (!dragging.value && h !== height.value) height.value = h
  },
)
const dragging = ref(false)
const spawning = ref(false)

function loadExtraTabs(): BuiltinBottomTab[] {
  try {
    const raw = JSON.parse(localStorage.getItem('ks.bottom.extras') || 'null')
    if (Array.isArray(raw)) {
      return raw.filter((x): x is BuiltinBottomTab => x === 'output' || x === 'console' || x === 'debug-console')
    }
  } catch {
    /* ignore */
  }
  return ['output']
}

function saveExtras() {
  localStorage.setItem('ks.bottom.extras', JSON.stringify(extraTabs.value))
}

const projectShells = computed(() => (project.value ? shells.value.filter((t) => t.projectId === project.value!.id) : []))

interface VisibleTab {
  key: string
  kind: 'terminal' | BuiltinBottomTab
  label: string
  icon: string
  badge?: number
  shell?: ShellTab
}

// Output stream state
const outputLog = ref<OutputEntry[]>([])
let outSeq = 1
const outputErrors = computed(() => outputLog.value.filter((x) => x.level === 'error').length)

// Browser Console diagnostics state
const consoleLoading = ref(false)
const consoleEntries = ref<any[]>([])
const netEntries = ref<any[]>([])
const consoleErrCount = computed(() => (activeBrowserTab.value?.consoleErrors || 0) + (activeBrowserTab.value?.networkErrors || 0))

// Debug Console REPL state
const debugExpr = ref('')
const debugEvalBusy = ref(false)
async function submitDebugExpr() {
  const expr = debugExpr.value.trim()
  if (!expr || debugEvalBusy.value) return
  debugEvalBusy.value = true
  debugExpr.value = ''
  try {
    const r = await evalDebug(expr, false)
    if (r && !r.ok && dbg.status === 'idle') toast(r.value, 'error')
  } finally {
    debugEvalBusy.value = false
  }
}

const visibleTabs = computed<VisibleTab[]>(() => {
  const list: VisibleTab[] = []
  for (const s of projectShells.value) {
    list.push({
      key: `term:${s.id}`,
      kind: 'terminal',
      label: s.label + (s.exited ? ' (exited)' : ''),
      icon: 'terminal',
      shell: s,
    })
  }
  for (const kind of extraTabs.value) {
    if (kind === 'output') {
      list.push({ key: 'output', kind: 'output', label: 'Output', icon: 'scroll-text', badge: outputErrors.value || undefined })
    } else if (kind === 'console') {
      list.push({ key: 'console', kind: 'console', label: 'Console', icon: 'console', badge: consoleErrCount.value || undefined })
    } else if (kind === 'debug-console') {
      list.push({ key: 'debug-console', kind: 'debug-console', label: 'Debug Console', icon: 'bug' })
    }
  }
  return list
})

const currentTab = computed<VisibleTab | null>(() => {
  const list = visibleTabs.value
  if (!list.length) return null
  return list.find((t) => t.key === activeKey.value) || list[0]
})

function selectTab(key: string) {
  activeKey.value = key
  localStorage.setItem('ks.bottom.active', key)
  if (key === 'console') void refreshBrowserConsole()
}

async function spawnTab() {
  const p = project.value
  if (!p) {
    openProjectPicker('open')
    return
  }
  if (spawning.value) return
  spawning.value = true
  try {
    const wt = currentThread.value?.project_id === p.id ? currentThread.value.worktree_path : ''
    const r = await api.post(`projects/${p.id}/term`, { cwd: wt || p.path, cols: 110, rows: 16 })
    const s = r.session
    const n = projectShells.value.length + 1
    shells.value.push({
      id: s.id,
      projectId: p.id,
      label: `${s.command || 'shell'} ${n}`,
      cwd: r.cwd || p.path,
      exited: false,
      code: null,
    })
    selectTab(`term:${s.id}`)
  } catch (e: any) {
    toast(e.message || 'Could not open terminal', 'error')
  } finally {
    spawning.value = false
  }
}

function openExtraTab(kind: BuiltinBottomTab) {
  if (!extraTabs.value.includes(kind)) {
    extraTabs.value = [...extraTabs.value, kind]
    saveExtras()
  }
  panels.terminal = true
  selectTab(kind)
}

async function closeTab(t: VisibleTab) {
  const beforeIdx = visibleTabs.value.findIndex((x) => x.key === t.key)
  if (t.kind === 'terminal' && t.shell) {
    const sh = t.shell
    await api.post(`term/${sh.id}/close`).catch(() => {})
    const idx = shells.value.findIndex((x) => x.id === sh.id)
    if (idx >= 0) shells.value.splice(idx, 1)
  } else if (t.kind === 'output' || t.kind === 'console' || t.kind === 'debug-console') {
    extraTabs.value = extraTabs.value.filter((x) => x !== t.kind)
    saveExtras()
  }
  await nextTick()
  const rest = visibleTabs.value
  if (!rest.length) {
    setTerminal(false)
    activeKey.value = ''
  } else if (activeKey.value === t.key || !rest.some((x) => x.key === activeKey.value)) {
    selectTab(rest[Math.min(beforeIdx, rest.length - 1)].key)
  }
}

function addBottomTabMenu(e: MouseEvent) {
  const items: MenuItem[] = [
    { heading: 'Bottom panel tabs' },
    {
      label: 'New terminal',
      icon: 'terminal',
      hint: project.value ? project.value.name : 'Open project first',
      run: () => void spawnTab(),
    },
    { sep: true },
    {
      label: 'Output',
      icon: 'scroll-text',
      hint: extraTabs.value.includes('output') ? 'Open' : 'Live agent, tool & turn log',
      checked: extraTabs.value.includes('output') && currentTab.value?.key === 'output',
      run: () => openExtraTab('output'),
    },
    {
      label: 'Browser Console',
      icon: 'console',
      hint: extraTabs.value.includes('console') ? 'Open' : 'In-app browser console & network errors',
      checked: extraTabs.value.includes('console') && currentTab.value?.key === 'console',
      run: () => openExtraTab('console'),
    },
    {
      label: 'Debug Console',
      icon: 'bug',
      hint: extraTabs.value.includes('debug-console') ? 'Open' : 'Debugger output & live REPL evaluation',
      checked: extraTabs.value.includes('debug-console') && currentTab.value?.key === 'debug-console',
      run: () => openExtraTab('debug-console'),
    },
  ]
  openMenu(e.currentTarget as HTMLElement, items)
}

function onExit(t: ShellTab, code: number | null) {
  t.exited = true
  t.code = code
}

async function refreshBrowserConsole() {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url) {
    consoleEntries.value = []
    netEntries.value = []
    return
  }
  consoleLoading.value = true
  try {
    const [c, n] = await Promise.all([
      fetchBrowserConsole({ level: 'all', limit: 80 }).catch(() => null),
      fetchBrowserNetwork({ failedOnly: true, limit: 40 }).catch(() => null),
    ])
    consoleEntries.value = c?.entries || []
    netEntries.value = n?.entries || []
  } finally {
    consoleLoading.value = false
  }
}

async function clearBrowserConsole() {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url) return
  await Promise.all([
    fetchBrowserConsole({ clear: true, limit: 1 }).catch(() => null),
    fetchBrowserNetwork({ clear: true, limit: 1 }).catch(() => null),
  ])
  consoleEntries.value = []
  netEntries.value = []
}

function sendConsoleToChat() {
  const u = activeBrowserTab.value?.url || 'active page'
  const lines = [`Browser diagnostics for ${u}:`]
  const errs = consoleEntries.value.filter((x) => x.level === 'error' || x.level === 'warn')
  if (errs.length) {
    lines.push('', 'Console:')
    for (const e of errs.slice(-12)) lines.push(`- [${e.level}] ${e.text}${e.url ? ` (${e.url}:${e.line || 0})` : ''}`)
  }
  if (netEntries.value.length) {
    lines.push('', 'Failed requests:')
    for (const r of netEntries.value.slice(-10)) lines.push(`- ${r.method} ${r.url} -> ${r.status || r.error_text || 'failed'}`)
  }
  if (lines.length === 1) {
    toast('No console warnings or failed requests to send', 'info', { duration: 1800 })
    return
  }
  if (state.view !== 'workspace') go('workspace')
  nextTick(() => act('composer:insert', lines.join('\n')))
}

function fmtTime(ts: number) {
  const d = new Date(ts)
  return d.toTimeString().slice(0, 8)
}

function startResize(e: PointerEvent) {
  const y0 = e.clientY
  const h0 = height.value
  dragging.value = true
  panels.bottomDragging = true
  const move = (ev: PointerEvent) => {
    const maxH = Math.max(320, Math.round(window.innerHeight * 0.8))
    const next = Math.round(Math.min(maxH, Math.max(120, h0 - (ev.clientY - y0))))
    height.value = next
    panels.bottomHeight = next
  }
  const up = () => {
    dragging.value = false
    panels.bottomDragging = false
    setBottomHeight(height.value)
    window.removeEventListener('pointermove', move)
    window.removeEventListener('pointerup', up)
    void syncNativeBrowser()
  }
  window.addEventListener('pointermove', move)
  window.addEventListener('pointerup', up)
}

function onTransitionEnd(e: TransitionEvent) {
  if (e.propertyName === 'height') void syncNativeBrowser()
}

watch(
  () => [panels.terminal, project.value?.id] as const,
  ([open, pid]) => {
    if (!open) return
    if (pid && !projectShells.value.length && (!activeKey.value || activeKey.value.startsWith('term:') || !visibleTabs.value.length)) {
      void spawnTab()
    } else if (!visibleTabs.value.length) {
      extraTabs.value = ['output']
      saveExtras()
      selectTab('output')
    }
    if (currentTab.value?.key === 'console') void refreshBrowserConsole()
  },
  { immediate: true },
)

watch(
  () => [activeBrowserTab.value?.consoleErrors, activeBrowserTab.value?.networkErrors, activeBrowserTab.value?.url],
  () => {
    if (panels.terminal && currentTab.value?.key === 'console') void refreshBrowserConsole()
  },
)

let offLog: (() => void) | null = null
let offOpen: (() => void) | null = null
onMounted(() => {
  offLog = onAct('output:log', (entry: Partial<OutputEntry>) => {
    if (!entry?.text) return
    outputLog.value.push({
      id: outSeq++,
      ts: entry.ts || Date.now(),
      level: (entry.level as OutputEntry['level']) || 'info',
      source: entry.source || 'keystone',
      text: entry.text,
    })
    if (outputLog.value.length > 300) outputLog.value.splice(0, outputLog.value.length - 300)
  })
  offOpen = onAct('bottom:open', (kind: BuiltinBottomTab) => {
    if (kind === 'output' || kind === 'console' || kind === 'debug-console') openExtraTab(kind)
  })
})

onBeforeUnmount(() => {
  offLog?.()
  offOpen?.()
  for (const t of shells.value) api.post(`term/${t.id}/close`).catch(() => {})
})
</script>

<template>
  <section
    class="td"
    :class="{ open: panels.terminal, dragging }"
    :style="{ height: panels.terminal ? height + 'px' : '0px' }"
    :inert="!panels.terminal"
    aria-label="Bottom panel"
    @transitionend="onTransitionEnd"
  >
    <div
      v-if="panels.terminal"
      class="td-grip"
      role="separator"
      aria-orientation="horizontal"
      aria-label="Resize bottom panel"
      @pointerdown.prevent="startResize"
    ></div>

    <div class="td-inner" :style="{ height: height + 'px' }">
      <header class="td-bar small">
        <div class="td-tabs" role="tablist" aria-label="Bottom panel tabs">
          <button
            v-for="t in visibleTabs"
            :key="t.key"
            type="button"
            role="tab"
            class="td-tab"
            :class="{ on: currentTab?.key === t.key }"
            :aria-selected="currentTab?.key === t.key"
            @click="selectTab(t.key)"
            @auxclick.middle.prevent="closeTab(t)"
          >
            <Icon :name="t.icon" :size="13" />
            <span class="truncate">{{ t.label }}</span>
            <span v-if="t.badge" class="td-badge num">{{ t.badge }}</span>
            <span class="td-x" role="button" :aria-label="'Close ' + t.label" @click.stop="closeTab(t)"><Icon name="x" :size="11" /></span>
          </button>

          <button
            type="button"
            v-tip="'Add bottom tab (Terminal, Output, Console, Debug Console)'"
            class="icon-btn td-add"
            :disabled="spawning"
            aria-label="Add bottom tab"
            aria-haspopup="menu"
            @click="addBottomTabMenu"
          >
            <span v-if="spawning" class="spin sm"></span>
            <Icon v-else name="plus" :size="14" />
          </button>
        </div>

        <span v-if="currentTab?.shell" v-tip="currentTab.shell.cwd" class="faint mono truncate td-cwd">{{ currentTab.shell.cwd }}</span>
        <span v-else class="grow"></span>

        <div class="td-acts">
          <template v-if="currentTab?.kind === 'output'">
            <button type="button" v-tip="'Clear output log'" class="icon-btn" aria-label="Clear output" :disabled="!outputLog.length" @click="outputLog = []">
              <Icon name="trash" :size="13" />
            </button>
          </template>
          <template v-else-if="currentTab?.kind === 'console'">
            <button type="button" v-tip="'Refresh browser console'" class="icon-btn" aria-label="Refresh console" @click="refreshBrowserConsole">
              <Icon name="refresh" :size="13" :class="{ turning: consoleLoading }" />
            </button>
            <button type="button" v-tip="'Send errors to chat'" class="icon-btn" aria-label="Send console to chat" @click="sendConsoleToChat">
              <Icon name="send" :size="13" />
            </button>
            <button type="button" v-tip="'Clear browser console'" class="icon-btn" aria-label="Clear browser console" @click="clearBrowserConsole">
              <Icon name="trash" :size="13" />
            </button>
          </template>
          <button type="button" v-tip="'Hide bottom panel  ' + kbd('mod+`')" class="icon-btn" aria-label="Hide bottom panel" @click="setTerminal(false)">
            <Icon name="x" :size="14" />
          </button>
        </div>
      </header>

      <div class="td-body">
        <template v-for="t in shells" :key="t.id">
          <Term v-show="panels.terminal && currentTab?.key === `term:${t.id}`" :session="t.id" class="td-term" @exit="onExit(t, $event)" />
        </template>

        <div v-if="currentTab?.kind === 'output'" class="td-pane">
          <div v-if="!outputLog.length" class="td-empty small muted">
            <span>Agent tool calls, turn timings, and status events stream here while you work.</span>
            <button v-if="project" type="button" class="btn sm quiet" @click="spawnTab"><Icon name="terminal" :size="13" /> Open terminal</button>
          </div>
          <div v-else class="td-log mono">
            <div v-for="row in outputLog" :key="row.id" class="td-log-row" :class="row.level">
              <span class="td-ts">{{ fmtTime(row.ts) }}</span>
              <span class="td-src">[{{ row.source }}]</span>
              <span class="td-msg">{{ row.text }}</span>
            </div>
          </div>
        </div>

        <div v-else-if="currentTab?.kind === 'console'" class="td-pane">
          <div v-if="!hasNativeBrowser || !activeBrowserTab?.url" class="td-empty small muted">
            <span>Open a page in the in-app Browser to inspect live console messages and failed requests here.</span>
            <button type="button" class="btn sm" @click="openRightTab('browser')"><Icon name="globe" :size="13" /> Open Browser</button>
          </div>
          <div v-else-if="!consoleEntries.length && !netEntries.length" class="td-empty small muted">
            <span>No console logs or failed requests captured yet on <span class="mono">{{ activeBrowserTab.url }}</span>.</span>
          </div>
          <div v-else class="td-log mono">
            <div v-for="(c, i) in consoleEntries" :key="'c' + i" class="td-log-row" :class="c.level === 'error' ? 'error' : c.level === 'warn' ? 'warn' : 'info'">
              <span class="td-src">[{{ c.level }}]</span>
              <span class="td-msg">{{ c.text }}<template v-if="c.url"> ({{ c.url }}:{{ c.line || 0 }})</template></span>
            </div>
            <div v-for="(n, i) in netEntries" :key="'n' + i" class="td-log-row error">
              <span class="td-src">[net {{ n.status || 'ERR' }}]</span>
              <span class="td-msg">{{ n.method }} {{ n.url }} {{ n.error_text || '' }}</span>
            </div>
          </div>
        </div>

        <div v-else-if="currentTab?.kind === 'debug-console'" class="td-pane">
          <div class="td-log mono">
            <div v-if="!dbg.output.length" class="td-empty small muted">
              <span>Start a debug session (F5) to stream output and evaluate expressions in the paused stack frame.</span>
              <button type="button" class="btn sm" @click="openRightTab('debug')"><Icon name="bug" :size="13" /> Open Debug</button>
            </div>
            <div
              v-for="row in dbg.output"
              :key="row.seq"
              class="td-log-row"
              :class="row.stream === 'stderr' ? 'error' : row.stream === 'eval' ? 'ok' : row.stream === 'system' ? 'warn' : 'info'"
            >
              <span class="td-ts">{{ fmtTime(row.ts) }}</span>
              <span class="td-src">[{{ row.stream }}]</span>
              <span class="td-msg td-pre">{{ row.text }}</span>
            </div>
          </div>
          <div class="td-repl">
            <span class="mono td-repl-prompt">&gt;</span>
            <input
              v-model="debugExpr"
              class="td-repl-in mono"
              :placeholder="dbg.status === 'paused' ? 'Evaluate expression in paused frame…' : dbg.status === 'running' ? 'Evaluate in running runtime…' : 'Start debugging to evaluate expressions…'"
              :disabled="dbg.status === 'idle' || dbg.status === 'exited' || debugEvalBusy"
              @keydown.enter="submitDebugExpr"
            />
          </div>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
.td {
  flex: none;
  position: relative;
  height: 0px;
  border-top: 1px solid transparent;
  background: var(--surface);
  overflow: hidden;
  transition:
    height var(--panel-dur) var(--panel-ease),
    border-top-color var(--panel-dur) var(--panel-ease);
}
.td.open {
  border-top-color: var(--line-strong);
}
.td.dragging {
  transition: none;
  user-select: none;
}
.td-inner {
  display: flex;
  flex-direction: column;
  width: 100%;
  opacity: 0;
  transform: translateY(8px);
  transition:
    opacity var(--panel-dur) var(--panel-ease),
    transform var(--panel-dur) var(--panel-ease);
}
.td.open .td-inner {
  opacity: 1;
  transform: translateY(0);
}
.td.dragging .td-inner {
  transition: none;
}
.td-grip {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  height: 6px;
  cursor: row-resize;
  z-index: 8;
}
.td-grip:hover,
.td.dragging .td-grip {
  background: color-mix(in srgb, var(--accent) 55%, transparent);
}
.td-bar {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  height: 34px;
  padding: 0 8px;
  background: var(--page);
  border-bottom: 1px solid var(--line);
}
.td-tabs {
  display: flex;
  align-items: center;
  gap: 3px;
  min-width: 0;
  overflow-x: auto;
}
.td-tabs::-webkit-scrollbar {
  display: none;
}
.td-tab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 25px;
  padding: 0 5px 0 9px;
  border: 1px solid transparent;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  flex: none;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease,
    border-color var(--t-fast) ease;
}
.td-tab:hover {
  background: var(--hover);
  color: var(--ink);
}
.td-tab.on {
  background: var(--surface);
  border-color: var(--line);
  color: var(--ink);
  font-weight: 600;
}
.td-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 15px;
  height: 15px;
  padding: 0 4px;
  border-radius: 99px;
  background: var(--bad-wash);
  color: var(--bad);
  font-size: 10px;
  font-weight: 700;
}
.td-x {
  display: inline-grid;
  place-items: center;
  width: 17px;
  height: 17px;
  border-radius: 4px;
  opacity: 0.45;
}
.td-tab:hover .td-x,
.td-tab.on .td-x {
  opacity: 0.85;
}
.td-x:hover {
  opacity: 1 !important;
  background: var(--hover);
}
.td-add {
  width: 24px;
  height: 24px;
  flex: none;
}
.td-cwd {
  flex: 1;
  text-align: right;
  font-size: 11.5px;
}
.td-acts {
  display: flex;
  align-items: center;
  gap: 2px;
  flex: none;
}
.td-acts .icon-btn {
  width: 25px;
  height: 25px;
}
.grow {
  flex: 1;
}
.td-body {
  position: relative;
  flex: 1;
  min-height: 0;
  background: var(--term-bg);
}
.td-term {
  position: absolute;
  inset: 0;
}
.td-pane {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  background: var(--surface);
  overflow: hidden;
}
.td-empty {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 12px;
  flex: 1;
  padding: 18px;
  text-align: center;
}
.td-log {
  flex: 1;
  overflow: auto;
  padding: 8px 12px;
  font-size: 12px;
  line-height: 1.5;
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.td-log-row {
  display: flex;
  gap: 8px;
  align-items: baseline;
  color: var(--ink);
}
.td-log-row.error {
  color: var(--bad);
}
.td-log-row.warn {
  color: var(--warn);
}
.td-log-row.ok {
  color: var(--good);
}
.td-ts {
  color: var(--ink-3);
  flex: none;
}
.td-src {
  color: var(--ink-2);
  font-weight: 600;
  flex: none;
}
.td-msg {
  word-break: break-word;
}
.td-pre {
  white-space: pre-wrap;
}
.td-repl {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  height: 30px;
  padding: 0 12px;
  border-top: 1px solid var(--line);
  background: var(--page);
}
.td-repl-prompt {
  color: var(--accent);
  font-weight: 700;
  font-size: 12.5px;
}
.td-repl-in {
  flex: 1;
  min-width: 0;
  border: 0;
  outline: 0;
  background: transparent;
  color: var(--ink);
  font-size: 12px;
}
.turning {
  animation: spin 800ms linear infinite;
}
</style>
