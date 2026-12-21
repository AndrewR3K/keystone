<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { api, qs } from '../api'
import { state, project, go, selectProject, selectThread, setting, settingBool, saveSettings } from '../store'
import { act, toast, undoable, confirm, openMenu, copyText, onAct, kbd } from '../ui'
import { tokens, ago } from '../format'
import Icon from '../components/Icon.vue'
import FileIcon from '../components/FileIcon.vue'
import Picker from '../components/Picker.vue'

interface Freshness {
  state: 'fresh' | 'aging' | 'stale' | 'missing_files' | 'expired' | 'archived'
  reason: string
  commits_behind: number
  missing_files: string[]
  modified_files: string[]
}

interface Note {
  id: number
  scope: string
  kind: string
  title: string
  body: string
  tags: string
  created_at: number
  updated_at: number
  uses: number
  tokens: number
  pinned: boolean
  files: string
  git_sha: string
  verified_at: number
  confidence: number
  expires_at: number
  status: 'active' | 'archived' | 'superseded'
  superseded_by: number
  source_thread: string
  last_used_at: number
  scope_label?: string
  freshness?: Freshness
}

interface DreamStatus {
  running: boolean
  scope: string
  trigger: string
  phase: string
  started_at: number
  last_run_id: number
  last_error: string
}

interface ReflectionRun {
  id: number
  scope: string
  trigger: string
  status: string
  seat: string
  model: string
  threads_scanned: number
  memories_scanned: number
  created_count: number
  updated_count: number
  merged_count: number
  archived_count: number
  verified_count: number
  summary: string
  details: { op: string; id?: number; keep_id?: number; title?: string; reason?: string }[]
  started_at: number
  finished_at: number
}

const KIND_META: Record<string, { label: string; hint: string }> = {
  invariant: { label: 'Invariant', hint: 'Always recalled on turn 0 (rules, stack, build)' },
  decision: { label: 'Decision', hint: 'Architectural choice and why' },
  gotcha: { label: 'Gotcha', hint: 'Non-obvious quirk, pitfall, or fix' },
  working: { label: 'Working', hint: 'Temporary task state (auto-expires after TTL)' },
  note: { label: 'Note', hint: 'General reusable fact' },
}

const kindOptions = [
  { value: 'invariant', label: 'Invariant (always-on)' },
  { value: 'decision', label: 'Decision' },
  { value: 'gotcha', label: 'Gotcha' },
  { value: 'working', label: 'Working (auto-expires)' },
  { value: 'note', label: 'Note' },
]

const notes = ref<Note[]>([])
const loaded = ref(false)
const q = ref('')
const scope = ref<'all' | 'global' | 'project' | 'threads'>('all')
const filterView = ref<'all' | 'invariant' | 'decision' | 'gotcha' | 'working' | 'stale' | 'archived'>('all')
const editing = ref<Note | null>(null)
const form = reactive({
  id: 0,
  title: '',
  body: '',
  kind: 'decision',
  tags: '',
  files: '',
  scope: 'global',
  pinned: false,
  ttl_days: 7,
})
const saving = ref(false)
const hidden = new Set<number>()
let pristine = ''

// Dream / Reflection state
const dream = ref<DreamStatus>({ running: false, scope: '', trigger: '', phase: '', started_at: 0, last_run_id: 0, last_error: '' })
const reflections = ref<ReflectionRun[]>([])
const hygieneBusy = ref(false)
let dreamPollTimer = 0

const activeScopeId = computed(() =>
  scope.value === 'project' ? project.value?.id : scope.value === 'global' || scope.value === 'threads' ? 'global' : project.value?.id || 'global',
)
const hasThreadNotes = computed(() => notes.value.some((n) => n.scope.startsWith('thread:')) || scope.value === 'threads')

async function load() {
  try {
    const scopeArg = scope.value === 'project' ? project.value?.id : undefined
    let list: Note[] = await api.get('memories' + qs({ q: q.value || undefined, scope: scopeArg, include_archived: '1' }))
    if (scope.value === 'global') list = list.filter((n) => n.scope === 'global')
    if (scope.value === 'project') list = list.filter((n) => n.scope === project.value?.id)
    if (scope.value === 'threads') list = list.filter((n) => n.scope.startsWith('thread:'))
    notes.value = list.filter((n) => !hidden.has(n.id))
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    loaded.value = true
  }
}

async function loadDream() {
  try {
    const sc = scope.value === 'project' ? project.value?.id : scope.value === 'global' ? 'global' : undefined
    const r = await api.get('memories/dream/status' + qs({ scope: sc }))
    const wasRunning = dream.value.running
    dream.value = r.status || dream.value
    reflections.value = r.reflections || []
    if (dream.value.running) {
      scheduleDreamPoll()
    } else if (wasRunning) {
      await load()
      const latest = reflections.value[0]
      if (latest?.status === 'error') toast(latest.summary || 'Reflection failed', 'error')
      else if (latest) toast(latest.summary || 'Memory reflection complete', 'success', { duration: 4200 })
    }
  } catch {
    /* ignore */
  }
}

function scheduleDreamPoll() {
  window.clearTimeout(dreamPollTimer)
  dreamPollTimer = window.setTimeout(loadDream, 1600)
}

async function runDreamNow() {
  if (dream.value.running) return
  try {
    const targetScope = activeScopeId.value || 'global'
    const r = await api.post('memories/dream/run', { scope: targetScope, hygiene_only: false })
    if (r.status) dream.value = r.status
    scheduleDreamPoll()
    toast('Memory reflection started…', 'info', { duration: 2200 })
  } catch (e: any) {
    toast(e?.message || 'Could not start reflection', 'error')
  }
}

async function runHygieneOnly() {
  if (hygieneBusy.value) return
  hygieneBusy.value = true
  try {
    const targetScope = activeScopeId.value || 'global'
    const r = await api.post('memories/dream/run', { scope: targetScope, hygiene_only: true })
    await Promise.all([load(), loadDream()])
    toast(r?.run?.summary || 'Hygiene pass complete', 'success', { duration: 3600 })
  } catch (e: any) {
    toast(e?.message || 'Hygiene pass failed', 'error')
  } finally {
    hygieneBusy.value = false
  }
}

let t = 0
watch([q, scope, () => state.projectId], () => {
  window.clearTimeout(t)
  t = window.setTimeout(() => {
    void load()
    void loadDream()
  }, 180)
})
onMounted(() => {
  void load()
  void loadDream()
})

const activeNotes = computed(() => notes.value.filter((n) => n.status === 'active'))
const archivedNotes = computed(() => notes.value.filter((n) => n.status !== 'active'))
const pinnedCount = computed(() => activeNotes.value.filter((n) => n.pinned).length)
const staleNotes = computed(() =>
  activeNotes.value.filter((n) => {
    const st = n.freshness?.state
    return st === 'stale' || st === 'missing_files' || st === 'expired' || st === 'aging'
  }),
)

const filteredNotes = computed(() => {
  if (filterView.value === 'archived') return archivedNotes.value
  if (filterView.value === 'stale') return staleNotes.value
  if (filterView.value === 'all') return activeNotes.value
  return activeNotes.value.filter((n) => n.kind === filterView.value)
})

function scopeName(n: Note) {
  if (n.scope === 'global') return 'Global'
  if (n.scope.startsWith('thread:')) {
    const tid = n.scope.slice(7)
    const label = n.scope_label || state.threads.find((t) => t.id === tid)?.title || tid
    return `Thread · ${label.length > 26 ? label.slice(0, 26) + '…' : label}`
  }
  return state.projects.find((p) => p.id === n.scope)?.name || 'Removed project'
}
function scopeTip(n: Note) {
  if (n.scope === 'global') return 'Global — recalled across every project (universal preferences & rules only)'
  if (n.scope.startsWith('thread:')) {
    const label = n.scope_label || n.scope.slice(7)
    return `Thread-only — recalled only in "${label}" (auto-moves to a project if you assign a workspace)`
  }
  return `Project — recalled only in ${scopeName(n)}`
}
const scopeOptions = computed(() => {
  const opts: { value: string; label: string; icon?: string }[] = [
    { value: 'global', label: 'Global (all projects)', icon: 'globe' },
    ...state.projects.map((p) => ({ value: p.id, label: p.name, icon: 'folder' })),
  ]
  if (form.scope.startsWith('thread:')) {
    const tid = form.scope.slice(7)
    const lbl = editing.value?.scope_label || state.threads.find((t) => t.id === tid)?.title || tid
    opts.push({ value: form.scope, label: `Thread: ${lbl.slice(0, 32)}`, icon: 'chat' })
  }
  return opts
})
const globalFilesWarn = computed(() => form.scope === 'global' && form.files.trim().length > 0)

function fileList(csv: string): string[] {
  return (csv || '')
    .split(',')
    .map((x) => x.trim())
    .filter(Boolean)
}
function fileBasename(p: string): string {
  const parts = p.replace(/\\/g, '/').split('/')
  return parts[parts.length - 1] || p
}
function freshnessLabel(n: Note): { text: string; cls: string; tip: string } | null {
  const f = n.freshness
  if (!f) return null
  if (n.status === 'superseded') return { text: n.superseded_by ? `Superseded by #${n.superseded_by}` : 'Superseded', cls: 'muted', tip: f.reason }
  if (n.status === 'archived') return { text: 'Archived', cls: 'muted', tip: f.reason }
  if (f.state === 'missing_files') return { text: 'Missing file', cls: 'bad', tip: f.reason }
  if (f.state === 'stale') return { text: f.commits_behind ? `Stale · ${f.commits_behind}c` : 'Stale', cls: 'warn', tip: f.reason }
  if (f.state === 'aging') return { text: 'Aging', cls: 'warn', tip: f.reason }
  if (f.state === 'expired') return { text: 'Expired', cls: 'warn', tip: f.reason }
  if (n.verified_at > 0 && n.git_sha) return { text: 'Verified', cls: 'good', tip: f.reason }
  return null
}

const dirty = computed(() => !!editing.value && JSON.stringify(form) !== pristine)
async function leaveOk(): Promise<boolean> {
  if (!dirty.value) return true
  return confirm({
    title: 'Discard your changes to this note?',
    body: 'What you typed has not been saved.',
    confirmLabel: 'Discard',
    cancelLabel: 'Keep editing',
    danger: true,
  })
}
function open(n: Note | null, values: typeof form) {
  editing.value = n || ({ id: 0 } as Note)
  Object.assign(form, values)
  pristine = JSON.stringify(form)
  nextTick(() => document.getElementById('m-title')?.focus())
}
async function startNew() {
  if (!(await leaveOk())) return
  const defScope = scope.value === 'project' ? project.value?.id : scope.value === 'global' ? 'global' : project.value?.id || 'global'
  open(null, { id: 0, title: '', body: '', kind: 'decision', tags: '', files: '', scope: defScope || 'global', pinned: false, ttl_days: 7 })
}
async function edit(n: Note) {
  if (editing.value?.id === n.id) return
  if (!(await leaveOk())) return
  const ttlDays = n.expires_at > Date.now() ? Math.max(1, Math.round((n.expires_at - Date.now()) / 86_400_000)) : 7
  open(n, {
    id: n.id,
    title: n.title,
    body: n.body,
    kind: n.kind || 'note',
    tags: n.tags || '',
    files: n.files || '',
    scope: n.scope,
    pinned: !!n.pinned,
    ttl_days: ttlDays,
  })
}
async function duplicate(n: Note) {
  if (!(await leaveOk())) return
  open(null, {
    id: 0,
    title: n.title + ' (copy)',
    body: n.body,
    kind: n.kind || 'note',
    tags: n.tags || '',
    files: n.files || '',
    scope: n.scope,
    pinned: false,
    ttl_days: 7,
  })
}
async function cancel() {
  if (await leaveOk()) editing.value = null
}
async function save() {
  if (saving.value) return
  saving.value = true
  try {
    const payload = {
      title: form.title,
      body: form.body,
      kind: form.kind,
      tags: form.tags,
      files: form.files,
      scope: form.scope,
      pinned: form.kind === 'invariant' ? true : form.pinned,
      ttl_days: form.kind === 'working' ? Math.max(1, Math.min(365, Number(form.ttl_days) || 7)) : 0,
    }
    if (form.id) await api.put(`memories/${form.id}`, payload)
    else await api.post('memories', payload)
    editing.value = null
    toast('Note saved', 'success')
    await load()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    saving.value = false
  }
}

async function togglePin(n: Note) {
  try {
    await api.post(`memories/${n.id}/pin`, { pinned: !n.pinned })
    toast(n.pinned ? 'Unpinned note' : 'Pinned as always-on invariant', 'success', { duration: 1800 })
    await load()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function verifyNote(n: Note) {
  try {
    await api.post(`memories/${n.id}/verify`, {})
    toast('Marked verified at current git HEAD', 'success', { duration: 2000 })
    await load()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function archiveNote(n: Note) {
  try {
    await api.post(`memories/${n.id}/archive`, { status: 'archived' })
    if (editing.value?.id === n.id) editing.value = null
    toast(`Archived "${n.title.slice(0, 42)}"`, 'info', {
      duration: 5000,
      action: { label: 'Restore', run: () => void restoreNote(n) },
    })
    await load()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function restoreNote(n: Note) {
  try {
    await api.post(`memories/${n.id}/restore`, {})
    toast('Note restored to active memory', 'success', { duration: 2000 })
    await load()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

function recheckWithAgent(n: Note) {
  if (n.scope.startsWith('thread:')) {
    selectThread(n.scope.slice(7))
  } else if (n.scope !== 'global' && n.scope !== state.projectId) {
    selectProject(n.scope)
  }
  const filesHint = n.files ? ` Anchored files: ${n.files}.` : ''
  const reason = n.freshness?.reason ? ` Staleness signal: ${n.freshness.reason}.` : ''
  const prompt = `Verify Keystone memory note #${n.id} ("${n.title}") against the current codebase.${filesHint}${reason}\n\nSaved note:\n${n.body}\n\nInspect the relevant files, then call memory_verify if still accurate, memory_update with corrected text if changed, or memory_delete if obsolete.`
  go('workspace')
  nextTick(() => act('composer:prefill', prompt))
}

function remove(n: Note) {
  hidden.add(n.id)
  notes.value = notes.value.filter((x) => x.id !== n.id)
  if (editing.value?.id === n.id) editing.value = null
  undoable(
    `Deleted "${n.title.slice(0, 48)}"`,
    async () => {
      await api.del(`memories/${n.id}`)
      hidden.delete(n.id)
    },
    () => {
      hidden.delete(n.id)
      load()
    },
  )
}

function noteMenu(e: MouseEvent | HTMLElement, n: Note) {
  const isArch = n.status !== 'active'
  openMenu(e, [
    { label: 'Edit', icon: 'edit', run: () => edit(n) },
    !isArch ? { label: n.pinned ? 'Unpin' : 'Pin (always recall)', icon: n.pinned ? 'unpin' : 'pin', run: () => void togglePin(n) } : null,
    !isArch ? { label: 'Mark verified at HEAD', icon: 'check', run: () => void verifyNote(n) } : null,
    !isArch ? { label: 'Re-check with Agent', icon: 'sparkles', run: () => recheckWithAgent(n) } : null,
    isArch ? { label: 'Restore to active', icon: 'undo', run: () => void restoreNote(n) } : { label: 'Archive note', icon: 'clock', run: () => void archiveNote(n) },
    { sep: true },
    { label: 'Duplicate', icon: 'copy', run: () => duplicate(n) },
    { label: 'Copy note text', icon: 'copy', run: () => copyText(n.body) },
    { sep: true },
    { label: 'Delete permanently', icon: 'trash', danger: true, run: () => remove(n) },
  ])
}

function editorKey(e: KeyboardEvent) {
  if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
    e.preventDefault()
    ;(e.currentTarget as HTMLFormElement).requestSubmit()
  } else if (e.key === 'Escape') {
    e.preventDefault()
    cancel()
  }
}

const inject = computed(() => settingBool('memory.inject', true))
const budget = ref(setting('memory.budget', '600'))
const dreamAuto = computed(() => settingBool('memory.dream_auto', true))
const dreamCooldown = ref(setting('memory.dream_cooldown_hours', '1'))

async function saveBudget() {
  const v = Math.min(4000, Math.max(100, Math.round(Number(budget.value) || 600)))
  budget.value = String(v)
  if (String(v) === setting('memory.budget', '600')) return
  await saveSettings({ 'memory.budget': v })
  toast('Recall budget saved', 'success', { duration: 1600 })
}
async function setInject(on: boolean) {
  await saveSettings({ 'memory.inject': on })
  toast(on ? 'Recall is on' : 'Recall is off', 'success', { duration: 1600 })
}
async function setDreamAuto(on: boolean) {
  await saveSettings({ 'memory.dream_auto': on })
  toast(on ? 'Auto-Dream on idle enabled' : 'Auto-Dream paused', 'success', { duration: 1600 })
}
async function saveDreamCooldown() {
  const v = Math.min(168, Math.max(1, Math.round(Number(dreamCooldown.value) || 1)))
  dreamCooldown.value = String(v)
  if (String(v) === setting('memory.dream_cooldown_hours', '1')) return
  await saveSettings({ 'memory.dream_cooldown_hours': v })
  toast('Auto-Dream cooldown saved', 'success', { duration: 1600 })
}

const formTokens = computed(() => Math.max(1, Math.round((form.title.length + form.body.length) / 4)))
const mcpCmd = 'claude mcp add keystone -- keystone mcp'
const mcpCodex = '[mcp_servers.keystone]\ncommand = "keystone"\nargs = ["mcp"]'

const offNew = onAct('memory:new', startNew)
const offDream = onAct('memory:dream', runDreamNow)
onBeforeUnmount(() => {
  offNew()
  offDream()
  window.clearTimeout(dreamPollTimer)
})
</script>

<template>
  <div class="page">
    <div class="page-inner view-in">
      <div class="page-head">
        <div>
          <h1>Memory</h1>
          <p>
            Git-anchored durable knowledge with 4-tier recall (pinned invariants, file-matched facts, ranked history) and background reflection to prevent stale contexts.
          </p>
        </div>
        <div class="head-acts">
          <button
            type="button"
            class="btn"
            :class="{ busy: dream.running }"
            :disabled="dream.running"
            v-tip.bottom="'Distill recent threads, merge duplicates, and audit stale notes with a light model'"
            @click="runDreamNow"
          >
            <span v-if="dream.running" class="spin sm"></span>
            <Icon v-else name="sparkles" :size="15" />
            <span>{{ dream.running ? 'Reflecting…' : 'Reflect / Dream' }}</span>
          </button>
          <button class="btn primary" @click="startNew"><Icon name="plus" /> New note</button>
        </div>
      </div>

      <!-- Compact health summary pills -->
      <div class="health-bar">
        <button type="button" class="h-pill" :class="{ on: filterView === 'all' }" @click="filterView = 'all'">
          <Icon name="memory" :size="13" />
          <span>Active</span>
          <strong class="num">{{ activeNotes.length }}</strong>
        </button>
        <button type="button" class="h-pill" :class="{ on: filterView === 'invariant' }" @click="filterView = 'invariant'">
          <Icon name="pin" :size="13" />
          <span>Pinned</span>
          <strong class="num">{{ pinnedCount }}</strong>
        </button>
        <button
          type="button"
          class="h-pill"
          :class="{ on: filterView === 'stale', warn: staleNotes.length > 0 }"
          @click="filterView = 'stale'"
        >
          <Icon name="warn" :size="13" />
          <span>Needs review</span>
          <strong class="num">{{ staleNotes.length }}</strong>
        </button>
        <button type="button" class="h-pill" :class="{ on: filterView === 'archived' }" @click="filterView = 'archived'">
          <Icon name="clock" :size="13" />
          <span>Archived</span>
          <strong class="num">{{ archivedNotes.length }}</strong>
        </button>
        <span class="grow"></span>
        <div class="kind-chips" role="group" aria-label="Filter by kind">
          <button type="button" class="k-chip" :class="{ on: filterView === 'decision' }" @click="filterView = filterView === 'decision' ? 'all' : 'decision'">Decisions</button>
          <button type="button" class="k-chip" :class="{ on: filterView === 'gotcha' }" @click="filterView = filterView === 'gotcha' ? 'all' : 'gotcha'">Gotchas</button>
          <button type="button" class="k-chip" :class="{ on: filterView === 'working' }" @click="filterView = filterView === 'working' ? 'all' : 'working'">Working</button>
        </div>
      </div>

      <div class="layout">
        <section class="list-col">
          <div class="toolbar">
            <label class="searchbox search">
              <Icon name="search" />
              <input v-model="q" type="text" placeholder="Search notes, files, tags" aria-label="Search notes" spellcheck="false" @keydown.esc="q = ''" />
              <button v-if="q" class="icon-btn" aria-label="Clear search" @click="q = ''"><Icon name="x" :size="14" /></button>
            </label>
            <div class="seg" role="group" aria-label="Scope">
              <button :aria-pressed="scope === 'all'" @click="scope = 'all'">All</button>
              <button :aria-pressed="scope === 'global'" v-tip="'Universal preferences & workflow rules shared across all projects'" @click="scope = 'global'">Global</button>
              <button :aria-pressed="scope === 'project'" :disabled="!project" @click="scope = 'project'">{{ project?.name || 'Project' }}</button>
              <button v-if="hasThreadNotes" :aria-pressed="scope === 'threads'" v-tip="'Notes isolated to standalone (No workspace) threads'" @click="scope = 'threads'">Threads</button>
            </div>
          </div>

          <template v-if="!loaded">
            <div v-for="i in 3" :key="i" class="note panel" aria-hidden="true">
              <span class="sk" :style="{ width: 30 + i * 12 + '%', height: '14px' }"></span><span class="sk" style="width: 92%"></span><span class="sk" style="width: 64%"></span>
            </div>
          </template>
          <div v-else-if="!filteredNotes.length" class="panel empty">
            <span class="icon-wrap"><Icon :name="q ? 'search' : filterView === 'stale' ? 'check' : 'memory'" :size="20" /></span>
            <h3>
              {{
                q
                  ? `No notes match "${q}"`
                  : filterView === 'stale'
                    ? 'No stale notes — memory is fresh'
                    : filterView === 'archived'
                      ? 'No archived or superseded notes'
                      : 'No notes in this view yet'
              }}
            </h3>
            <p v-if="!q && filterView !== 'stale' && filterView !== 'archived'">
              Write a note here, compact a long thread to auto-save durable decisions &amp; gotchas, or click <strong>Reflect / Dream</strong> to consolidate recent threads.
            </p>
            <div class="empty-act">
              <button v-if="q" class="btn" @click="q = ''">Clear search</button>
              <button v-else-if="filterView !== 'all'" class="btn" @click="filterView = 'all'">Show all active</button>
              <button v-else class="btn primary" @click="startNew"><Icon name="plus" /> Write the first note</button>
            </div>
          </div>
          <TransitionGroup v-else name="list" tag="div" class="notes">
            <article
              v-for="n in filteredNotes"
              :key="n.id"
              class="note panel"
              :class="{
                current: editing?.id === n.id,
                stale: n.freshness?.state === 'stale' || n.freshness?.state === 'missing_files',
                archived: n.status !== 'active',
              }"
              tabindex="0"
              @click="edit(n)"
              @keydown.enter.self="edit(n)"
              @contextmenu="noteMenu($event, n)"
            >
              <header>
                <span class="kind-badge" :class="n.kind">{{ KIND_META[n.kind]?.label || 'Note' }}</span>
                <h3 class="truncate">{{ n.title }}</h3>
                <span
                  class="chip"
                  :class="n.scope === 'global' ? 'global' : n.scope.startsWith('thread:') ? 'thread' : 'accent'"
                  v-tip="scopeTip(n)"
                >{{ scopeName(n) }}</span>
                <span
                  v-if="freshnessLabel(n)"
                  class="fresh-badge"
                  :class="freshnessLabel(n)!.cls"
                  v-tip="freshnessLabel(n)!.tip"
                >
                  {{ freshnessLabel(n)!.text }}
                </span>
                <span class="grow"></span>
                <div class="note-acts" @click.stop>
                  <button
                    v-if="n.status === 'active'"
                    type="button"
                    class="icon-btn"
                    :class="{ pinned: n.pinned }"
                    v-tip="n.pinned ? 'Unpin' : 'Pin (always recalled)'"
                    :aria-label="n.pinned ? 'Unpin' : 'Pin'"
                    @click="togglePin(n)"
                  >
                    <Icon :name="n.pinned ? 'unpin' : 'pin'" :size="13" />
                  </button>
                  <button
                    v-if="n.status === 'active' && (n.freshness?.state === 'stale' || n.freshness?.state === 'missing_files' || n.freshness?.state === 'aging')"
                    type="button"
                    class="btn sm quiet act-btn"
                    v-tip="'Stamp verified against current git HEAD'"
                    @click="verifyNote(n)"
                  >
                    <Icon name="check" :size="12" /> Verify
                  </button>
                  <button
                    v-if="n.status === 'active' && (n.freshness?.state === 'stale' || n.freshness?.state === 'missing_files')"
                    type="button"
                    class="btn sm quiet act-btn accent-txt"
                    v-tip="'Ask an agent to inspect anchored files and update or archive this note'"
                    @click="recheckWithAgent(n)"
                  >
                    <Icon name="sparkles" :size="12" /> Re-check
                  </button>
                  <button
                    v-if="n.status !== 'active'"
                    type="button"
                    class="btn sm quiet act-btn"
                    @click="restoreNote(n)"
                  >
                    <Icon name="undo" :size="12" /> Restore
                  </button>
                  <button class="icon-btn" aria-label="Note actions" aria-haspopup="menu" @click="noteMenu($event.currentTarget as HTMLElement, n)">
                    <Icon name="more" :size="15" />
                  </button>
                </div>
              </header>
              <p class="body">{{ n.body }}</p>
              <div v-if="fileList(n.files).length" class="file-chips">
                <span v-for="fp in fileList(n.files)" :key="fp" class="file-chip mono" v-tip="fp">
                  <FileIcon :name="fileBasename(fp)" :size="12" />
                  <span class="truncate">{{ fp }}</span>
                </span>
              </div>
              <footer class="small faint num">
                #{{ n.id }} · {{ tokens(n.tokens) }} tok · recalled {{ n.uses }}× · updated {{ ago(n.updated_at) }}
                <span v-if="n.git_sha"> · @{{ n.git_sha.slice(0, 7) }}</span>
                <span v-if="n.tags"> · {{ n.tags }}</span>
              </footer>
            </article>
          </TransitionGroup>
        </section>

        <aside class="side-col">
          <Transition name="rise">
            <form v-if="editing" :key="editing.id" class="panel editor" @submit.prevent="save" @keydown="editorKey">
              <h2>{{ form.id ? `Edit note #${form.id}` : 'New note' }}</h2>
              <div>
                <label class="lbl" for="m-title">Title</label>
                <input id="m-title" v-model="form.title" class="field wide" placeholder="Azure deploy needs NITRO_PRESET" required />
              </div>
              <div class="row2">
                <div>
                  <label class="lbl" for="m-kind">Kind</label>
                  <Picker id="m-kind" v-model="form.kind" class="wide" label="Kind" :options="kindOptions" />
                </div>
                <div>
                  <label class="lbl" for="m-scope">Applies to</label>
                  <Picker id="m-scope" v-model="form.scope" class="wide" label="Applies to" :options="scopeOptions" />
                </div>
              </div>
              <p v-if="globalFilesWarn" class="scope-warn small">
                <Icon name="warn" :size="13" /> Global notes apply to every project — consider moving file-anchored notes to a specific project or thread scope.
              </p>
              <p v-else-if="form.scope === 'global'" class="scope-hint small faint">
                Global notes are recalled across every project — reserve for universal developer preferences, machine quirks, and workflow standards.
              </p>
              <div>
                <label class="lbl" for="m-body">Note</label>
                <textarea id="m-body" v-model="form.body" class="field wide" rows="6" placeholder="One fact per note. Say what to do and why." required></textarea>
                <span class="small faint num">about {{ formTokens }} tokens when recalled</span>
              </div>
              <div>
                <label class="lbl" for="m-files">Anchored files <span class="faint">(auto-recalled &amp; git staleness checked)</span></label>
                <input id="m-files" v-model="form.files" class="field wide mono" placeholder="ui/src/views/Code.vue, crates/core/src/runner.rs" />
              </div>
              <div class="row2">
                <div>
                  <label class="lbl" for="m-tags">Tags</label>
                  <input id="m-tags" v-model="form.tags" class="field wide" placeholder="deploy azure" />
                </div>
                <div v-if="form.kind === 'working'">
                  <label class="lbl" for="m-ttl">Expires in (days)</label>
                  <input id="m-ttl" v-model.number="form.ttl_days" class="field wide num" type="number" min="1" max="365" />
                </div>
                <div v-else class="pin-cell">
                  <label class="check">
                    <input v-model="form.pinned" class="switch" type="checkbox" role="switch" :disabled="form.kind === 'invariant'" />
                    <span class="small">Pin always-on</span>
                  </label>
                </div>
              </div>
              <div class="actions">
                <span v-if="dirty" class="small faint unsaved">Unsaved changes</span>
                <button type="button" class="btn quiet" @click="cancel">Cancel</button>
                <button class="btn primary" :class="{ busy: saving }" type="submit" :disabled="saving" v-tip="kbd('mod+enter') + ' also saves'">
                  <span v-if="saving" class="spin"></span> Save note
                </button>
              </div>
            </form>
          </Transition>

          <!-- Reflection / Dreaming consolidation card -->
          <div class="panel settings dream-card">
            <div class="dream-head">
              <h2><Icon name="brain" :size="15" /> Reflection &amp; Dreaming</h2>
              <span class="dream-state small" :class="{ live: dream.running }">
                <span v-if="dream.running" class="spin sm"></span>
                {{ dream.running ? dream.phase || 'Reflecting…' : 'Ready' }}
              </span>
            </div>
            <p class="small muted">
              Consolidates recent threads into durable notes, merges overlapping duplicates (preserving history), and audits stale file-anchored notes against git.
            </p>
            <div class="dream-btns">
              <button type="button" class="btn sm primary" :disabled="dream.running" @click="runDreamNow">
                <Icon name="sparkles" :size="13" /> Reflect / Dream now
              </button>
              <button type="button" class="btn sm quiet" :disabled="hygieneBusy || dream.running" @click="runHygieneOnly">
                <Icon name="refresh" :size="13" /> Hygiene (0 tok)
              </button>
            </div>
            <label class="check">
              <input class="switch" type="checkbox" role="switch" :checked="dreamAuto" @change="setDreamAuto(($event.target as HTMLInputElement).checked)" />
              <span class="small">Auto-Dream when idle (≥3 new threads or ≥2 stale notes)</span>
            </label>
            <div class="inline">
              <label class="small muted" for="m-cd">Cooldown (hours)</label>
              <input id="m-cd" v-model="dreamCooldown" class="field num sm-in" type="number" min="1" max="168" @change="saveDreamCooldown" />
            </div>

            <div v-if="reflections.length" class="journal">
              <div class="small faint journal-lbl">Recent reflection journal</div>
              <details v-for="r in reflections.slice(0, 5)" :key="r.id" class="j-row">
                <summary>
                  <span class="j-dot" :class="r.status"></span>
                  <span class="j-sum-txt truncate">{{ r.summary || r.status }}</span>
                  <span class="j-age faint num">{{ ago(r.started_at) }}</span>
                </summary>
                <div class="j-body small">
                  <div class="j-meta faint num">
                    {{ r.trigger === 'auto_idle' ? 'Auto-Dream' : 'Manual' }} · {{ r.model || 'local' }} ·
                    +{{ r.created_count }} new, {{ r.updated_count }} upd, {{ r.merged_count }} merged, {{ r.verified_count }} verified, {{ r.archived_count }} archived
                  </div>
                  <ul v-if="r.details?.length" class="j-list">
                    <li v-for="(d, di) in r.details.slice(0, 10)" :key="di">
                      <span class="j-op">{{ d.op }}</span>
                      <span>{{ d.title || (d.id ? '#' + d.id : '') }}</span>
                      <span v-if="d.reason" class="faint"> — {{ d.reason }}</span>
                    </li>
                  </ul>
                </div>
              </details>
            </div>
          </div>

          <!-- Recall settings card -->
          <div class="panel settings">
            <h2>Recall</h2>
            <label class="check">
              <input class="switch" type="checkbox" role="switch" :checked="inject" @change="setInject(($event.target as HTMLInputElement).checked)" />
              <span class="small">Inject pinned, file-matched &amp; relevant notes on turn 0</span>
            </label>
            <div>
              <label class="lbl" for="m-budget">Token budget for recalled notes</label>
              <div class="inline">
                <input id="m-budget" v-model="budget" class="field num" type="number" min="100" max="4000" step="100" style="width: 100px" @change="saveBudget" @keydown.enter="($event.target as HTMLInputElement).blur()" />
                <span class="small faint">Stale notes are auto-flagged</span>
              </div>
            </div>
          </div>

          <details class="panel settings mcp-fold">
            <summary class="mcp-sum">
              <strong>MCP memory tools</strong>
              <span class="small faint">6 tools · external agents</span>
            </summary>
            <p class="small muted">
              <code>keystone mcp</code> exposes <code>memory_search</code>, <code>memory_list</code>, <code>memory_save</code>, <code>memory_update</code>, <code>memory_verify</code>, and <code>memory_delete</code>.
            </p>
            <div>
              <span class="lbl">Claude Code</span>
              <div class="codeblock mono"><span>{{ mcpCmd }}</span><button v-tip="'Copy'" class="icon-btn" aria-label="Copy command" @click="copyText(mcpCmd)"><Icon name="copy" :size="14" /></button></div>
            </div>
            <div>
              <span class="lbl">Codex (~/.codex/config.toml)</span>
              <div class="codeblock mono"><pre>{{ mcpCodex }}</pre><button v-tip="'Copy'" class="icon-btn" aria-label="Copy config" @click="copyText(mcpCodex)"><Icon name="copy" :size="14" /></button></div>
            </div>
          </details>
        </aside>
      </div>
    </div>
  </div>
</template>

<style scoped>
.scope-hint {
  margin: -4px 0 0;
  line-height: 1.4;
}
.scope-warn {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  margin: -2px 0 0;
  padding: 7px 9px;
  border-radius: var(--r-sm);
  border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
  background: var(--warn-wash);
  color: var(--warn);
  line-height: 1.4;
}
.chip.thread {
  border-color: color-mix(in srgb, var(--series-1) 42%, var(--line));
  background: color-mix(in srgb, var(--series-1) 10%, transparent);
  color: var(--ink-2);
  max-width: 230px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.head-acts {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.health-bar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 14px;
}
.h-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 10px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: var(--surface);
  color: var(--ink-2);
  font: inherit;
  font-size: 12.5px;
  cursor: pointer;
  transition: border-color var(--t-fast), background var(--t-fast), color var(--t-fast);
}
.h-pill:hover {
  border-color: var(--line-strong);
  color: var(--ink);
}
.h-pill.on {
  border-color: var(--accent);
  background: var(--accent-wash);
  color: var(--accent-strong);
}
.h-pill.warn {
  border-color: color-mix(in srgb, var(--warn) 55%, var(--line));
  color: var(--warn);
}
.h-pill.warn.on {
  background: var(--warn-wash);
  border-color: var(--warn);
}
.kind-chips {
  display: flex;
  gap: 4px;
}
.k-chip {
  height: 26px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid var(--line);
  background: transparent;
  color: var(--ink-3);
  font: inherit;
  font-size: 12px;
  cursor: pointer;
}
.k-chip:hover {
  color: var(--ink);
  background: var(--hover);
}
.k-chip.on {
  border-color: var(--accent);
  background: var(--accent-wash);
  color: var(--accent-strong);
}
.layout {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 356px);
  gap: 18px;
  align-items: start;
  min-width: 0;
}
.list-col {
  display: grid;
  gap: 10px;
  min-width: 0;
}
.toolbar {
  display: flex;
  gap: 10px;
  flex-wrap: wrap;
  min-width: 0;
}
.search {
  flex: 1 1 180px;
  min-width: 0;
}
.notes {
  position: relative;
  display: grid;
  gap: 10px;
  min-width: 0;
}
.empty-act {
  display: flex;
  justify-content: center;
  gap: 8px;
  margin-top: 14px;
}
.unsaved {
  margin-right: auto;
  align-self: center;
}
.note {
  padding: 12px 14px;
  display: grid;
  gap: 6px;
  min-width: 0;
  cursor: pointer;
  transition: border-color var(--t-fast) ease, box-shadow var(--t-fast) ease;
}
.note:hover {
  border-color: var(--line-strong);
}
.note.current {
  border-color: var(--accent);
  box-shadow: inset 3px 0 0 var(--accent);
}
.note.stale {
  border-color: color-mix(in srgb, var(--warn) 48%, var(--line));
}
.note.archived {
  opacity: 0.72;
}
.note header {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex-wrap: wrap;
}
.note-acts {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}
.note-acts .icon-btn.pinned {
  color: var(--accent-strong);
}
.act-btn {
  height: 22px;
  padding: 0 7px;
  font-size: 11.5px;
}
.accent-txt {
  color: var(--accent-strong);
}
.kind-badge {
  flex: none;
  padding: 1px 6px;
  border-radius: 5px;
  font-size: 10.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.03em;
  background: var(--sunken);
  color: var(--ink-2);
  border: 1px solid var(--line);
}
.kind-badge.invariant {
  background: var(--accent-wash);
  border-color: color-mix(in srgb, var(--accent) 40%, var(--line));
  color: var(--accent-strong);
}
.kind-badge.gotcha {
  background: var(--warn-wash);
  border-color: color-mix(in srgb, var(--warn) 40%, var(--line));
  color: var(--warn);
}
.kind-badge.decision {
  background: color-mix(in srgb, #38bdf8 14%, transparent);
  border-color: color-mix(in srgb, #38bdf8 35%, var(--line));
  color: #38bdf8;
}
.kind-badge.working {
  border-style: dashed;
}
.fresh-badge {
  flex: none;
  padding: 1px 6px;
  border-radius: 5px;
  font-size: 11px;
  font-weight: 600;
}
.fresh-badge.good {
  background: var(--good-wash);
  color: var(--good);
}
.fresh-badge.warn {
  background: var(--warn-wash);
  color: var(--warn);
}
.fresh-badge.bad {
  background: var(--bad-wash);
  color: var(--bad);
}
.fresh-badge.muted {
  background: var(--sunken);
  color: var(--ink-3);
}
.file-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.file-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 260px;
  height: 21px;
  padding: 0 7px;
  border-radius: 5px;
  border: 1px solid var(--line);
  background: var(--sunken);
  color: var(--ink-2);
  font-size: 11px;
}
.grow {
  flex: 1;
}
.body {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  color: var(--ink-2);
  display: -webkit-box;
  -webkit-line-clamp: 4;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.side-col {
  display: grid;
  gap: 12px;
  min-width: 0;
  position: sticky;
  top: 0;
}
.editor,
.settings {
  padding: 15px;
  display: grid;
  gap: 11px;
  min-width: 0;
  overflow-wrap: anywhere;
}
.editor > *,
.settings > * {
  min-width: 0;
}
.dream-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
  min-width: 0;
}
.dream-head h2 {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.dream-state {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  color: var(--ink-3);
  min-width: 0;
}
.dream-state.live {
  color: var(--accent-strong);
  font-weight: 600;
}
.dream-btns {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}
.sm-in {
  width: 70px;
  height: 28px;
}
.journal {
  display: grid;
  gap: 6px;
  min-width: 0;
  padding-top: 8px;
  border-top: 1px solid var(--line);
}
.journal-lbl {
  font-weight: 600;
}
.j-row {
  min-width: 0;
  max-width: 100%;
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  background: var(--sunken);
  padding: 6px 8px;
  overflow: hidden;
}
.j-row summary {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  font-size: 12px;
  cursor: pointer;
  list-style: none;
}
.j-row summary::-webkit-details-marker {
  display: none;
}
.j-sum-txt {
  flex: 1 1 0;
  min-width: 0;
}
.j-age {
  flex: none;
  white-space: nowrap;
  font-size: 11px;
}
.j-dot {
  flex: none;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--good);
}
.j-dot.error {
  background: var(--bad);
}
.j-dot.noop {
  background: var(--ink-3);
}
.j-dot.running {
  background: var(--accent);
}
.j-body {
  padding-top: 6px;
  display: grid;
  gap: 5px;
  min-width: 0;
  overflow-wrap: anywhere;
}
.j-list {
  margin: 0;
  padding-left: 14px;
  display: grid;
  gap: 3px;
}
.j-op {
  display: inline-block;
  margin-right: 5px;
  padding: 0 4px;
  border-radius: 4px;
  background: var(--hover);
  font-size: 10.5px;
  font-weight: 600;
  text-transform: uppercase;
}
.wide {
  width: 100%;
}
.row2 {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  gap: 10px;
}
.pin-cell {
  display: flex;
  align-items: flex-end;
  padding-bottom: 4px;
}
.actions {
  display: flex;
  justify-content: flex-end;
  flex-wrap: wrap;
  gap: 8px;
}
.check {
  display: flex;
  gap: 8px;
  align-items: center;
  min-width: 0;
  cursor: pointer;
}
.check > span {
  min-width: 0;
}
.inline {
  display: flex;
  gap: 8px;
  align-items: center;
  flex-wrap: wrap;
}
.mcp-fold {
  gap: 10px;
  min-width: 0;
}
.mcp-sum {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
  cursor: pointer;
  list-style: none;
  font-size: 13px;
}
.mcp-sum::-webkit-details-marker {
  display: none;
}
.codeblock {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
  max-width: 100%;
  padding: 8px 8px 8px 10px;
  border-radius: var(--r-md);
  background: var(--code-bg);
  border: 1px solid var(--line);
  overflow-x: auto;
}
.codeblock pre,
.codeblock span {
  margin: 0;
  min-width: 0;
  overflow-x: auto;
}
@container page (inline-size < 880px) {
  .layout {
    grid-template-columns: minmax(0, 1fr);
  }
  .side-col {
    position: static;
  }
}
@container page (inline-size < 520px) {
  .row2 {
    grid-template-columns: minmax(0, 1fr);
  }
}
@media (max-width: 980px) {
  .layout {
    grid-template-columns: minmax(0, 1fr);
  }
  .side-col {
    position: static;
  }
}
</style>
