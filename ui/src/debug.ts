// Shared reactive debugger controller bridging Monaco breakpoint gutters, the Debug right-panel
// tab, the Bottom Debug Console REPL, and Keystone's native Node/TS V8 & Python debuggers.
import { reactive } from 'vue'
import { api, qs } from './api'
import { go, project } from './store'
import { activeTab } from './editor'
import { act, openRightTab, panels, toast } from './ui'

export interface Breakpoint {
  id: string
  path: string
  line: number
  condition: string
  enabled: boolean
  verified?: boolean
}

export interface StackFrame {
  id: string
  name: string
  path: string
  line: number
  column: number
  url?: string
}

export interface Variable {
  name: string
  value: string
  kind: string
}

export interface Scope {
  name: string
  variables: Variable[]
}

export interface DebugOutput {
  seq: number
  ts: number
  stream: string
  text: string
}

export interface DebugConfig {
  id: string
  name: string
  source: string
  runtime: string
  program?: string
  args?: string[]
  port?: number
  npm_script?: string
}

export interface WatchItem {
  id: string
  expr: string
  value: string
  kind: string
  ok: boolean
}

function bpStorageKey(pid: string) {
  return 'ks.dbg.bps.' + pid
}

export const dbg = reactive({
  status: 'idle' as 'idle' | 'launching' | 'running' | 'paused' | 'exited',
  runtime: '',
  label: '',
  project_id: '',
  pid: null as number | null,
  frames: [] as StackFrame[],
  activeFrame: 0,
  scopes: [] as Scope[],
  breakpoints: [] as Breakpoint[],
  output: [] as DebugOutput[],
  error: '',
  configs: [] as DebugConfig[],
  hasLaunchJson: false,
  selectedConfigId: 'preset:current-node',
  stopOnEntry: false,
  watches: [] as WatchItem[],
  busy: false,
})

let pollTimer = 0
let lastPausedKey = ''

export function loadProjectBreakpoints(projectId: string) {
  if (!projectId) {
    dbg.breakpoints = []
    return
  }
  try {
    const raw = JSON.parse(localStorage.getItem(bpStorageKey(projectId)) || '[]')
    if (Array.isArray(raw)) {
      dbg.breakpoints = raw
      return
    }
  } catch {
    /* ignore */
  }
  dbg.breakpoints = []
}

function saveBreakpoints() {
  const pid = project.value?.id
  if (!pid) return
  localStorage.setItem(bpStorageKey(pid), JSON.stringify(dbg.breakpoints))
  api.put('debug/breakpoints', { breakpoints: dbg.breakpoints }).then((snap) => {
    if (snap && Array.isArray(snap.breakpoints)) {
      dbg.breakpoints = snap.breakpoints
    }
  }).catch(() => {})
}

export function breakpointsFor(path: string): Breakpoint[] {
  const norm = path.replace(/\\/g, '/').replace(/^\.\//, '')
  return dbg.breakpoints.filter((b) => b.path === norm)
}

export function toggleBreakpoint(path: string, line: number, condition?: string) {
  const norm = path.replace(/\\/g, '/').replace(/^\.\//, '')
  const idx = dbg.breakpoints.findIndex((b) => b.path === norm && b.line === line)
  if (idx >= 0) {
    if (condition !== undefined) {
      dbg.breakpoints[idx].condition = condition
    } else {
      dbg.breakpoints.splice(idx, 1)
    }
  } else {
    dbg.breakpoints.push({
      id: 'bp_' + Date.now() + '_' + Math.random().toString(36).slice(2, 6),
      path: norm,
      line,
      condition: condition || '',
      enabled: true,
      verified: false,
    })
  }
  dbg.breakpoints.sort((a, b) => a.path.localeCompare(b.path) || a.line - b.line)
  saveBreakpoints()
}

export function setBreakpointEnabled(id: string, enabled: boolean) {
  const b = dbg.breakpoints.find((x) => x.id === id)
  if (!b) return
  b.enabled = enabled
  saveBreakpoints()
}

export function setBreakpointCondition(id: string, condition: string) {
  const b = dbg.breakpoints.find((x) => x.id === id)
  if (!b) return
  b.condition = condition
  saveBreakpoints()
}

export function removeBreakpoint(id: string) {
  dbg.breakpoints = dbg.breakpoints.filter((x) => x.id !== id)
  saveBreakpoints()
}

export function clearBreakpoints() {
  dbg.breakpoints = []
  saveBreakpoints()
}

export async function loadDebugConfigs(projectId: string) {
  if (!projectId) {
    dbg.configs = []
    dbg.hasLaunchJson = false
    return
  }
  loadProjectBreakpoints(projectId)
  try {
    const r = await api.get('debug/configs' + qs({ project: projectId }))
    dbg.hasLaunchJson = !!r.has_launch_json
    dbg.configs = r.configs || []
    if (!dbg.configs.some((c) => c.id === dbg.selectedConfigId) && dbg.configs.length) {
      dbg.selectedConfigId = dbg.configs[0].id
    }
  } catch {
    dbg.configs = []
  }
}

function applySnapshot(snap: any) {
  if (!snap) return
  const prevStatus = dbg.status
  dbg.status = snap.status || 'idle'
  dbg.runtime = snap.runtime || ''
  dbg.label = snap.label || ''
  dbg.project_id = snap.project_id || ''
  dbg.pid = snap.pid ?? null
  dbg.frames = snap.frames || []
  dbg.activeFrame = snap.active_frame || 0
  dbg.scopes = snap.scopes || []
  dbg.output = snap.output || []
  dbg.error = snap.error || ''
  if (Array.isArray(snap.breakpoints) && snap.breakpoints.length && dbg.status !== 'idle') {
    dbg.breakpoints = snap.breakpoints
  }

  if (dbg.status === 'paused' && dbg.frames.length) {
    const f = dbg.frames[dbg.activeFrame] || dbg.frames[0]
    const key = `${f.path}:${f.line}:${dbg.activeFrame}:${dbg.frames.length}`
    if (key !== lastPausedKey) {
      lastPausedKey = key
      if (f.path && !f.path.startsWith('node:')) {
        go('code')
        act('debug:jump', { path: f.path, line: f.line })
      }
      void refreshWatches()
    }
  } else if (prevStatus === 'paused' && dbg.status !== 'paused') {
    lastPausedKey = ''
  }

  if (dbg.status === 'idle' || dbg.status === 'exited') {
    stopPolling()
  }
}

function startPolling() {
  if (pollTimer) return
  pollTimer = window.setInterval(async () => {
    try {
      const snap = await api.get('debug/state')
      applySnapshot(snap)
    } catch {
      /* ignore transient poll hiccup */
    }
  }, 260)
}

function stopPolling() {
  if (!pollTimer) return
  window.clearInterval(pollTimer)
  pollTimer = 0
}

export async function refreshDebugState() {
  try {
    const snap = await api.get('debug/state')
    applySnapshot(snap)
    if (snap?.status === 'running' || snap?.status === 'paused' || snap?.status === 'launching') {
      startPolling()
    }
  } catch {
    /* ignore */
  }
}

export async function startDebug(custom?: Partial<DebugConfig> & { stop_on_entry?: boolean }) {
  const p = project.value
  if (!p) {
    toast('Open a project folder first to debug.', 'info')
    return
  }
  const cfg = custom || dbg.configs.find((c) => c.id === dbg.selectedConfigId) || dbg.configs[0]
  const curTab = activeTab(p.id)
  let program = cfg?.program || ''
  if (program === '${file}') {
    program = curTab?.path || ''
    if (!program) {
      toast('Open a .js, .ts, or .py file in Code first (or pick a launch config).', 'info')
      return
    }
  }
  let runtime = cfg?.runtime || ''
  if (!runtime || (cfg?.id === 'preset:current-node' && program.endsWith('.py'))) {
    runtime = program.endsWith('.py') ? 'python' : 'node'
  }
  dbg.busy = true
  lastPausedKey = ''
  try {
    openRightTab('debug')
    panels.terminal = true
    act('bottom:open', 'debug-console')
    const snap = await api.post('debug/start', {
      project_id: p.id,
      runtime,
      program,
      args: cfg?.args || [],
      port: cfg?.port,
      npm_script: cfg?.npm_script || '',
      label: cfg?.name || program || runtime,
      stop_on_entry: custom?.stop_on_entry ?? dbg.stopOnEntry,
      breakpoints: dbg.breakpoints,
    })
    applySnapshot(snap)
    startPolling()
  } catch (e: any) {
    toast(e?.message || 'Could not start debugger', 'error')
  } finally {
    dbg.busy = false
  }
}

export async function stopDebug() {
  stopPolling()
  lastPausedKey = ''
  try {
    const snap = await api.post('debug/stop')
    applySnapshot(snap)
  } catch (e: any) {
    toast(e?.message || 'Could not stop debugger', 'error')
  }
}

export async function debugAction(action: 'continue' | 'pause' | 'step_over' | 'step_into' | 'step_out') {
  try {
    const snap = await api.post('debug/action', { action })
    applySnapshot(snap)
    startPolling()
  } catch (e: any) {
    toast(e?.message || `Debug ${action} failed`, 'error')
  }
}

export async function selectDebugFrame(index: number) {
  try {
    const snap = await api.post('debug/frame', { index })
    applySnapshot(snap)
    const f = dbg.frames[index]
    if (f?.path && !f.path.startsWith('node:')) {
      go('code')
      act('debug:jump', { path: f.path, line: f.line })
    }
    void refreshWatches()
  } catch {
    /* ignore */
  }
}

export async function evalDebug(expression: string, silent = false): Promise<{ ok: boolean; value: string; kind: string } | null> {
  const expr = expression.trim()
  if (!expr) return null
  try {
    const res = await api.post('debug/eval', { expression: expr, frame: dbg.activeFrame, silent })
    if (!silent) void refreshDebugState()
    return res
  } catch (e: any) {
    return { ok: false, value: e?.message || 'Evaluation failed', kind: 'error' }
  }
}

export function addWatch(expr: string) {
  const clean = expr.trim()
  if (!clean) return
  dbg.watches.push({ id: 'w_' + Date.now() + Math.random(), expr: clean, value: '—', kind: '', ok: true })
  if (dbg.status === 'paused') void refreshWatches()
}

export function removeWatch(id: string) {
  dbg.watches = dbg.watches.filter((w) => w.id !== id)
}

export async function refreshWatches() {
  if (dbg.status !== 'paused' || !dbg.watches.length) return
  for (const w of dbg.watches) {
    const r = await evalDebug(w.expr, true)
    if (r) {
      w.value = r.value
      w.kind = r.kind
      w.ok = r.ok
    }
  }
}
