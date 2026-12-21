// Shared interaction layer: toasts, menus (context and dropdown), confirm dialogs, tooltips,
// clipboard. Screens call these; the host components mounted in App.vue draw them.

import { computed, reactive, ref, type Directive } from 'vue'
import { authHeaders } from './api'

// ------------------------------------------------------------------------------------ toasts

export interface ToastAction {
  label: string
  run: () => void
}
type CloseReason = 'timeout' | 'dismiss' | 'action'
export interface Toast {
  id: number
  text: string
  kind: 'info' | 'success' | 'error'
  action?: ToastAction
  duration: number
  paused: boolean
}
interface ToastOptions {
  action?: ToastAction
  duration?: number
  onClose?: (reason: CloseReason) => void
}
export const toasts = reactive<Toast[]>([])
let nextToast = 1
const live = new Map<number, { timer: number; left: number; since: number; onClose?: (r: CloseReason) => void }>()

export function toast(text: string, kind: Toast['kind'] = 'info', opts: ToastOptions = {}): number {
  const id = nextToast++
  const duration = opts.duration ?? (kind === 'error' ? 7000 : opts.action ? 6000 : 3200)
  toasts.push({ id, text, kind, action: opts.action, duration, paused: false })
  live.set(id, { timer: window.setTimeout(() => closeToast(id, 'timeout'), duration), left: duration, since: Date.now(), onClose: opts.onClose })
  while (toasts.length > 4) closeToast(toasts[0].id, 'timeout')
  return id
}
function closeToast(id: number, reason: CloseReason) {
  const l = live.get(id)
  if (!l) return
  window.clearTimeout(l.timer)
  live.delete(id)
  const i = toasts.findIndex((t) => t.id === id)
  if (i >= 0) toasts.splice(i, 1)
  l.onClose?.(reason)
}
export function dismissToast(id: number) {
  closeToast(id, 'dismiss')
}
export function runToastAction(id: number) {
  const t = toasts.find((x) => x.id === id)
  closeToast(id, 'action')
  t?.action?.run()
}
/** Pointer over a toast holds it open; leaving resumes the countdown. */
export function holdToast(id: number, hold: boolean) {
  const l = live.get(id)
  const t = toasts.find((x) => x.id === id)
  if (!l || !t || t.paused === hold) return
  t.paused = hold
  if (hold) {
    window.clearTimeout(l.timer)
    l.left = Math.max(800, l.left - (Date.now() - l.since))
  } else {
    l.since = Date.now()
    l.timer = window.setTimeout(() => closeToast(id, 'timeout'), l.left)
  }
}

// Delete-with-undo: the item disappears at once; the real delete runs when the toast goes away
// for any reason other than Undo.
const pending = new Set<() => void>()
export function undoable(text: string, commit: () => void | Promise<void>, restore: () => void) {
  let settled = false
  const finish = () => {
    if (settled) return
    settled = true
    pending.delete(finish)
    Promise.resolve()
      .then(commit)
      .catch((e) => {
        restore()
        toast(e?.message || 'That could not be deleted.', 'error')
      })
  }
  pending.add(finish)
  toast(text, 'info', {
    duration: 8000,
    action: {
      label: 'Undo',
      run: () => {
        if (settled) return
        settled = true
        pending.delete(finish)
        restore()
      },
    },
    onClose: (reason) => reason !== 'action' && finish(),
  })
}
// Closing the window should not resurrect something the user deleted.
window.addEventListener('pagehide', () => pending.forEach((run) => run()))

// ------------------------------------------------------------------------------------ menus

export type MenuItem =
  | { label: string; icon?: string; kbd?: string; hint?: string; danger?: boolean; disabled?: boolean; checked?: boolean; run?: () => void }
  | { sep: true }
  | { heading: string }

export const menu = reactive({
  open: false,
  x: 0,
  y: 0,
  minWidth: 0,
  anchored: false,
  /** Top edge of the anchor, so a dropdown with no room below opens above it. */
  anchorTop: 0,
  items: [] as MenuItem[],
})
let menuReturnFocus: HTMLElement | null = null

/** Open a menu at the pointer (right-click) or under an element (dropdown). */
export function openMenu(at: MouseEvent | HTMLElement, items: (MenuItem | false | null | undefined)[]) {
  const list = items.filter(Boolean) as MenuItem[]
  if (!list.length) return
  menuReturnFocus = document.activeElement as HTMLElement | null
  if (at instanceof HTMLElement) {
    const r = at.getBoundingClientRect()
    Object.assign(menu, { x: r.left, y: r.bottom + 4, minWidth: r.width, anchored: true, anchorTop: r.top })
  } else {
    at.preventDefault()
    at.stopPropagation()
    let { clientX: x, clientY: y } = at
    // The keyboard's menu key reports no pointer position: fall back to the element itself.
    if (!x && !y && at.target instanceof HTMLElement) {
      const r = at.target.getBoundingClientRect()
      x = r.left + 12
      y = r.top + r.height / 2
    }
    Object.assign(menu, { x, y, minWidth: 0, anchored: false })
  }
  menu.items = list
  menu.open = true
}
export function closeMenu(restoreFocus = true) {
  if (!menu.open) return
  menu.open = false
  if (restoreFocus) menuReturnFocus?.focus?.()
  menuReturnFocus = null
}

// ------------------------------------------------------------------------------------ confirm

export interface ConfirmOptions {
  title: string
  body?: string
  /** A command shown verbatim under the body, so the user sees exactly what will run. */
  code?: string
  confirmLabel?: string
  cancelLabel?: string
  /** A third choice between confirm and cancel, such as "Don't save". */
  altLabel?: string
  danger?: boolean
}
export const confirmState = reactive({ open: false, opts: { title: '' } as ConfirmOptions })
let confirmResolve: ((ok: boolean) => void) | null = null
export function confirm(opts: ConfirmOptions): Promise<boolean> {
  confirmResolve?.(false)
  confirmState.opts = opts
  confirmState.open = true
  return new Promise((res) => (confirmResolve = res))
}
export function answerConfirm(ok: boolean) {
  confirmState.open = false
  confirmResolve?.(ok)
  confirmResolve = null
  altPicked = false
}
let altPicked = false
export function answerAlt() {
  altPicked = true
  confirmState.open = false
  confirmResolve?.(false)
  confirmResolve = null
}
/** A confirm with a third button. Resolves 'yes', 'alt' or 'no' (cancel, Esc, click outside). */
export async function choose(opts: ConfirmOptions): Promise<'yes' | 'alt' | 'no'> {
  altPicked = false
  const ok = await confirm(opts)
  const picked = altPicked
  altPicked = false
  return ok ? 'yes' : picked ? 'alt' : 'no'
}

// ------------------------------------------------------------------------------------ clipboard

export async function copyText(text: string, done = 'Copied') {
  try {
    await navigator.clipboard.writeText(text)
  } catch {
    // Clipboard API can be refused (unfocused window): fall back to a hidden field.
    const ta = document.createElement('textarea')
    ta.value = text
    ta.style.cssText = 'position:fixed;opacity:0;pointer-events:none'
    document.body.appendChild(ta)
    ta.select()
    try {
      document.execCommand('copy')
    } finally {
      ta.remove()
    }
  }
  if (done) toast(done, 'success', { duration: 1600 })
}

// ------------------------------------------------------------------------------------ tooltips
// v-tip="'Text'"            above the element
// v-tip.right / .bottom     other sides
// Shown after a short delay on hover or keyboard focus; instantly when moving between tips.

let tipEl: HTMLDivElement | null = null
let tipTimer = 0
let tipLastHide = 0
let tipOwner: HTMLElement | null = null

function ensureTip() {
  if (!tipEl) {
    tipEl = document.createElement('div')
    tipEl.className = 'ks-tip'
    tipEl.setAttribute('role', 'tooltip')
    document.body.appendChild(tipEl)
  }
  return tipEl
}
function showTip(el: HTMLElement) {
  const text = (el as any).__tip as string
  if (!text) return
  const side = ((el as any).__tipSide as string) || 'top'
  const t = ensureTip()
  t.textContent = text
  t.dataset.show = '0'
  t.style.left = '0px'
  t.style.top = '0px'
  const r = el.getBoundingClientRect()
  const b = t.getBoundingClientRect()
  const gap = 7
  let x = r.left + r.width / 2 - b.width / 2
  let y = r.top - b.height - gap
  if (side === 'right') {
    x = r.right + gap
    y = r.top + r.height / 2 - b.height / 2
  } else if (side === 'bottom' || y < 4) {
    y = r.bottom + gap
  }
  x = Math.max(6, Math.min(x, window.innerWidth - b.width - 6))
  y = Math.max(6, Math.min(y, window.innerHeight - b.height - 6))
  t.style.left = Math.round(x) + 'px'
  t.style.top = Math.round(y) + 'px'
  t.dataset.show = '1'
  tipOwner = el
}
function hideTip() {
  window.clearTimeout(tipTimer)
  if (tipEl && tipEl.dataset.show === '1') {
    tipEl.dataset.show = '0'
    tipLastHide = Date.now()
  }
  tipOwner = null
}
function queueTip(el: HTMLElement) {
  window.clearTimeout(tipTimer)
  const warm = Date.now() - tipLastHide < 350
  tipTimer = window.setTimeout(() => showTip(el), warm ? 0 : 450)
}

export const tip: Directive<HTMLElement, string | undefined> = {
  mounted(el, binding) {
    ;(el as any).__tip = binding.value || ''
    ;(el as any).__tipSide = binding.modifiers.right ? 'right' : binding.modifiers.bottom ? 'bottom' : 'top'
    const enter = () => queueTip(el)
    const focus = () => el.matches(':focus-visible') && queueTip(el)
    ;(el as any).__tipOff = () => {
      el.removeEventListener('mouseenter', enter)
      el.removeEventListener('mouseleave', hideTip)
      el.removeEventListener('focus', focus)
      el.removeEventListener('blur', hideTip)
      el.removeEventListener('pointerdown', hideTip)
    }
    el.addEventListener('mouseenter', enter)
    el.addEventListener('mouseleave', hideTip)
    el.addEventListener('focus', focus)
    el.addEventListener('blur', hideTip)
    el.addEventListener('pointerdown', hideTip)
  },
  updated(el, binding) {
    ;(el as any).__tip = binding.value || ''
    if (tipOwner === el && tipEl) tipEl.textContent = binding.value || ''
  },
  beforeUnmount(el) {
    if (tipOwner === el) hideTip()
    ;(el as any).__tipOff?.()
  },
}
window.addEventListener('scroll', hideTip, true)
window.addEventListener('keydown', (e) => e.key === 'Escape' && hideTip())

// ------------------------------------------------------------------------------------ shortcuts

export const isMac = /Mac|iPhone|iPad/.test(navigator.platform)
export const MOD = isMac ? '⌘' : 'Ctrl'
/** "mod+k" → "Ctrl K" or "⌘ K", for display next to menu items. */
export function kbd(combo: string): string {
  return combo
    .split('+')
    .map((p) => (p === 'mod' ? MOD : p === 'shift' ? (isMac ? '⇧' : 'Shift') : p === 'alt' ? (isMac ? '⌥' : 'Alt') : p.length === 1 ? p.toUpperCase() : p))
    .join(' ')
}

// ------------------------------------------------------------------------------------ app actions
// A tiny bus so the command palette and global shortcuts can reach whichever screen owns an action.

const bus = new EventTarget()
export function act(name: string, detail?: unknown) {
  bus.dispatchEvent(new CustomEvent(name, { detail }))
}
export function onAct(name: string, fn: (detail: any) => void): () => void {
  const h = (e: Event) => fn((e as CustomEvent).detail)
  bus.addEventListener(name, h)
  return () => bus.removeEventListener(name, h)
}

export const overlays = reactive({
  palette: false,
  shortcuts: false,
  picker: false,
  pickerMode: 'open' as 'open' | 'create',
  imageStudio: false,
  activeModals: 0,
  activePopovers: 0,
})

export function openProjectPicker(mode: 'open' | 'create' = 'open') {
  overlays.pickerMode = mode
  overlays.picker = true
}

export type RightTabId = 'changes' | 'browser' | 'files' | 'design' | 'debug' | 'extensions'
export const ALL_RIGHT_TABS: { id: RightTabId; label: string; icon: string; desc: string }[] = [
  { id: 'changes', label: 'Source Control', icon: 'branch', desc: 'Git diff, hunk staging, branches, graph, stashes & AI VCS' },
  { id: 'browser', label: 'Browser', icon: 'globe', desc: 'Live in-app browser, Comment Mode & Lighthouse' },
  { id: 'files', label: 'Files', icon: 'folder-tree', desc: 'Browse project files and mention paths in chat' },
  { id: 'design', label: 'Style System', icon: 'palette', desc: 'Project DESIGN.md tokens, colors, fonts & craft rules' },
  { id: 'debug', label: 'Debug', icon: 'bug', desc: 'Breakpoints, step-through, variables & call stack' },
  { id: 'extensions', label: 'Extensions', icon: 'blocks', desc: 'Vue Official, Nuxt, Azurite, Pyright & VS Code plugins' },
]

function loadRightTabs(): RightTabId[] {
  try {
    const raw = JSON.parse(localStorage.getItem('ks.right.tabs') || 'null')
    if (Array.isArray(raw)) {
      const valid = raw.filter(
        (x): x is RightTabId =>
          x === 'changes' || x === 'browser' || x === 'files' || x === 'design' || x === 'debug' || x === 'extensions',
      )
      if (valid.length) return valid
    }
  } catch {
    /* ignore */
  }
  return ['changes', 'browser']
}

const initialRightTabs = loadRightTabs()
const initialLegacyBrowser = localStorage.getItem('ks.browser.dock') === '1'
const initialRightOpen =
  localStorage.getItem('ks.right.open') !== null ? localStorage.getItem('ks.right.open') === '1' : initialLegacyBrowser
const savedRightTab = localStorage.getItem('ks.right.tab') as RightTabId | null
const initialRightActive: RightTabId =
  savedRightTab && initialRightTabs.includes(savedRightTab)
    ? savedRightTab
    : initialLegacyBrowser && initialRightTabs.includes('browser')
      ? 'browser'
      : initialRightTabs[0] || 'changes'

// Shared layout toggles so the top bar, left sidebar, unified right panel, and bottom panel stay in sync.
export interface CodeContextClip {
  id: string
  projectId: string
  path: string
  startLine: number
  endLine: number
  code?: string
  lang?: string
  linesOnly?: boolean
}

export function formatCodeRef(c: Pick<CodeContextClip, 'path' | 'startLine' | 'endLine'>): string {
  if (!c.startLine) return c.path
  return c.endLine && c.endLine !== c.startLine ? `${c.path}:${c.startLine}-${c.endLine}` : `${c.path}:${c.startLine}`
}

export function addCodeContext(
  clip: Omit<CodeContextClip, 'id'>,
  opts: { focus?: boolean; prompt?: string; openChat?: boolean } = {},
) {
  if (opts.openChat !== false) setCodeChat(true)
  const full: CodeContextClip = {
    ...clip,
    id: `${clip.path}:${clip.startLine}-${clip.endLine}:${clip.linesOnly ? 'ref' : 'code'}:${Date.now()}`,
  }
  act('composer:add-code-context', {
    clip: full,
    focus: opts.focus !== false,
    prompt: opts.prompt || '',
  })
}

export const panels = reactive({
  wsSide: localStorage.getItem('ks.side') !== '0',
  codeSide: localStorage.getItem('ks.code.side') !== '0',
  codeChat: localStorage.getItem('ks.code.chat') !== '0',
  codeChatWidth: Math.min(680, Math.max(320, Number(localStorage.getItem('ks.code.chat.w')) || 430)),
  codeChatDragging: false,
  rightOpen: initialRightOpen,
  rightTabs: initialRightTabs as RightTabId[],
  rightActiveTab: initialRightActive as RightTabId,
  rightWidth: Math.max(280, Number(localStorage.getItem('ks.right.w') || localStorage.getItem('ks.browser.w')) || 480),
  rightDragging: false,
  rightTransitioning: false,
  changesCount: 0,
  browserCommentCount: 0,
  // Kept in sync with rightOpen / rightActiveTab for backward compatibility across views & shortcuts.
  wsChanges: initialRightOpen && initialRightActive === 'changes',
  browser: initialRightOpen && initialRightActive === 'browser',
  browserWidth: Math.max(280, Number(localStorage.getItem('ks.right.w') || localStorage.getItem('ks.browser.w')) || 480),
  browserDragging: false,
  terminal: localStorage.getItem('ks.term.open') === '1',
  bottomHeight: Math.min(540, Math.max(160, Number(localStorage.getItem('ks.term.h')) || 250)),
  bottomDragging: false,
})

// Durable cross-restart UI layout & workspace preferences (backed by SQLite `settings["ui.layout"]`
// so saved layout survives desktop restarts, fallback ports, and switching between desktop & browser).
export interface PersistedLayoutPrefs {
  lastView?: string
  lastProjectId?: string
  lastThreadId?: string
  activityView?: 'compact' | 'expanded' | 'clean'
  liveThoughts?: boolean
  defaultSeat?: string
  defaultModel?: string
  defaultEffort?: string
  defaultMode?: string
}

export const layoutPrefs = reactive<PersistedLayoutPrefs>({
  lastView: '',
  lastProjectId: localStorage.getItem('ks.project') || '',
  lastThreadId: localStorage.getItem('ks.lastThread') || '',
  activityView: (localStorage.getItem('ks.activity_view') as PersistedLayoutPrefs['activityView']) || 'compact',
  liveThoughts: localStorage.getItem('ks.live_thoughts') !== '0',
  defaultSeat: localStorage.getItem('ks.seat') || '',
  defaultModel: localStorage.getItem('ks.model') || 'auto',
  defaultEffort: localStorage.getItem('ks.effort') || '',
  defaultMode: localStorage.getItem('ks.mode') || '',
})

let layoutHydrated = false
let layoutSaveTimer = 0
let layoutDirty = false

function buildLayoutSnapshot(): string {
  return JSON.stringify({
    v: 1,
    wsSide: panels.wsSide,
    codeSide: panels.codeSide,
    codeChat: panels.codeChat,
    codeChatWidth: panels.codeChatWidth,
    rightOpen: panels.rightOpen,
    rightTabs: panels.rightTabs,
    rightActiveTab: panels.rightActiveTab,
    rightWidth: panels.rightWidth,
    terminal: panels.terminal,
    bottomHeight: panels.bottomHeight,
    theme: theme.value,
    lastView: layoutPrefs.lastView || '',
    lastProjectId: layoutPrefs.lastProjectId || '',
    lastThreadId: layoutPrefs.lastThreadId || '',
    activityView: layoutPrefs.activityView || 'compact',
    liveThoughts: layoutPrefs.liveThoughts !== false,
    defaultSeat: layoutPrefs.defaultSeat || '',
    defaultModel: layoutPrefs.defaultModel || 'auto',
    defaultEffort: layoutPrefs.defaultEffort || '',
    defaultMode: layoutPrefs.defaultMode || '',
  })
}

export function flushLayoutPersist(keepalive = false) {
  if (!layoutHydrated || !layoutDirty) return
  window.clearTimeout(layoutSaveTimer)
  layoutSaveTimer = 0
  layoutDirty = false
  const body = JSON.stringify({ 'ui.layout': buildLayoutSnapshot() })
  try {
    void fetch('/api/settings', {
      method: 'PUT',
      headers: authHeaders({ 'content-type': 'application/json' }),
      body,
      keepalive,
    }).catch(() => {})
  } catch {
    /* ignore */
  }
}

export function schedulePersistLayout() {
  if (!layoutHydrated) return
  layoutDirty = true
  window.clearTimeout(layoutSaveTimer)
  layoutSaveTimer = window.setTimeout(() => flushLayoutPersist(false), 280)
}

export function updateLayoutPrefs(patch: Partial<PersistedLayoutPrefs>) {
  Object.assign(layoutPrefs, patch)
  schedulePersistLayout()
}

export function hydrateLayoutFromSettings(raw?: string): PersistedLayoutPrefs | null {
  layoutHydrated = true
  if (!raw || !raw.trim()) {
    // First run on SQLite layout persistence: save clean initial defaults immediately so future restarts match.
    schedulePersistLayout()
    return null
  }
  try {
    const d = JSON.parse(raw)
    if (!d || typeof d !== 'object') return null
    if (typeof d.wsSide === 'boolean') {
      panels.wsSide = d.wsSide
      localStorage.setItem('ks.side', d.wsSide ? '1' : '0')
    }
    if (typeof d.codeSide === 'boolean') {
      panels.codeSide = d.codeSide
      localStorage.setItem('ks.code.side', d.codeSide ? '1' : '0')
    }
    if (typeof d.codeChat === 'boolean') {
      panels.codeChat = d.codeChat
      localStorage.setItem('ks.code.chat', d.codeChat ? '1' : '0')
    }
    if (typeof d.codeChatWidth === 'number' && Number.isFinite(d.codeChatWidth)) {
      panels.codeChatWidth = Math.round(Math.min(720, Math.max(260, d.codeChatWidth)))
      localStorage.setItem('ks.code.chat.w', String(panels.codeChatWidth))
    }
    if (Array.isArray(d.rightTabs)) {
      const valid = d.rightTabs.filter(
        (x: unknown): x is RightTabId =>
          x === 'changes' || x === 'browser' || x === 'files' || x === 'design' || x === 'debug' || x === 'extensions',
      )
      if (valid.length) panels.rightTabs = valid
    }
    if (typeof d.rightActiveTab === 'string' && panels.rightTabs.includes(d.rightActiveTab as RightTabId)) {
      panels.rightActiveTab = d.rightActiveTab as RightTabId
    }
    if (typeof d.rightOpen === 'boolean') {
      panels.rightOpen = d.rightOpen
    }
    if (typeof d.rightWidth === 'number' && Number.isFinite(d.rightWidth)) {
      const w = Math.round(Math.max(280, Math.min(1800, d.rightWidth)))
      panels.rightWidth = w
      panels.browserWidth = w
      localStorage.setItem('ks.right.w', String(w))
      localStorage.setItem('ks.browser.w', String(w))
    }
    if (typeof d.terminal === 'boolean') {
      panels.terminal = d.terminal
      localStorage.setItem('ks.term.open', d.terminal ? '1' : '0')
    }
    if (typeof d.bottomHeight === 'number' && Number.isFinite(d.bottomHeight)) {
      panels.bottomHeight = Math.round(Math.min(640, Math.max(140, d.bottomHeight)))
      localStorage.setItem('ks.term.h', String(panels.bottomHeight))
    }
    if (d.theme === 'system' || d.theme === 'light' || d.theme === 'dark') {
      theme.value = d.theme
      if (d.theme === 'system') localStorage.removeItem('ks.theme')
      else localStorage.setItem('ks.theme', d.theme)
      applyTheme()
    }
    syncRightAliases(false)

    if (typeof d.lastView === 'string') layoutPrefs.lastView = d.lastView
    if (typeof d.lastProjectId === 'string') {
      layoutPrefs.lastProjectId = d.lastProjectId
      localStorage.setItem('ks.project', d.lastProjectId)
    }
    if (typeof d.lastThreadId === 'string') {
      layoutPrefs.lastThreadId = d.lastThreadId
      if (d.lastThreadId) localStorage.setItem('ks.lastThread', d.lastThreadId)
      else localStorage.removeItem('ks.lastThread')
    }
    if (d.activityView === 'compact' || d.activityView === 'expanded' || d.activityView === 'clean') {
      layoutPrefs.activityView = d.activityView
      localStorage.setItem('ks.activity_view', d.activityView)
    }
    if (typeof d.liveThoughts === 'boolean') {
      layoutPrefs.liveThoughts = d.liveThoughts
      localStorage.setItem('ks.live_thoughts', d.liveThoughts ? '1' : '0')
    }
    if (typeof d.defaultSeat === 'string' && d.defaultSeat) {
      layoutPrefs.defaultSeat = d.defaultSeat
      localStorage.setItem('ks.seat', d.defaultSeat)
    }
    if (typeof d.defaultModel === 'string' && d.defaultModel) {
      layoutPrefs.defaultModel = d.defaultModel
      localStorage.setItem('ks.model', d.defaultModel)
    }
    if (typeof d.defaultEffort === 'string') {
      layoutPrefs.defaultEffort = d.defaultEffort
      localStorage.setItem('ks.effort', d.defaultEffort)
    }
    if (typeof d.defaultMode === 'string' && d.defaultMode) {
      layoutPrefs.defaultMode = d.defaultMode
      localStorage.setItem('ks.mode', d.defaultMode)
    }
    return { ...layoutPrefs }
  } catch {
    return null
  }
}

window.addEventListener('pagehide', () => flushLayoutPersist(true))
window.addEventListener('beforeunload', () => flushLayoutPersist(true))

function syncRightAliases(persist = true) {
  panels.wsChanges = panels.rightOpen && panels.rightActiveTab === 'changes' && panels.rightTabs.includes('changes')
  panels.browser = panels.rightOpen && panels.rightActiveTab === 'browser' && panels.rightTabs.includes('browser')
  panels.browserWidth = panels.rightWidth
  panels.browserDragging = panels.rightDragging
  localStorage.setItem('ks.right.open', panels.rightOpen ? '1' : '0')
  localStorage.setItem('ks.right.tabs', JSON.stringify(panels.rightTabs))
  localStorage.setItem('ks.right.tab', panels.rightActiveTab)
  localStorage.setItem('ks.browser.dock', panels.browser ? '1' : '0')
  if (persist) schedulePersistLayout()
}

export function setTerminal(open: boolean) {
  panels.terminal = open
  localStorage.setItem('ks.term.open', open ? '1' : '0')
  schedulePersistLayout()
}
export function toggleTerminal() {
  setTerminal(!panels.terminal)
}
export function setBottomHeight(h: number) {
  const clamped = Math.round(Math.min(640, Math.max(120, h)))
  panels.bottomHeight = clamped
  localStorage.setItem('ks.term.h', String(clamped))
  schedulePersistLayout()
}
export function setRightOpen(open: boolean) {
  if (open && !panels.rightTabs.length) {
    panels.rightTabs = ['changes', 'browser']
    panels.rightActiveTab = 'changes'
  }
  panels.rightOpen = open
  syncRightAliases()
}
export function toggleRightPanel() {
  setRightOpen(!panels.rightOpen)
}
export function openRightTab(tab: RightTabId) {
  if (!panels.rightTabs.includes(tab)) panels.rightTabs = [...panels.rightTabs, tab]
  panels.rightActiveTab = tab
  panels.rightOpen = true
  syncRightAliases()
}
export function closeRightTab(tab: RightTabId) {
  const idx = panels.rightTabs.indexOf(tab)
  if (idx < 0) return
  const next = panels.rightTabs.filter((x) => x !== tab)
  panels.rightTabs = next
  if (!next.length) {
    panels.rightOpen = false
  } else if (panels.rightActiveTab === tab) {
    panels.rightActiveTab = next[Math.min(idx, next.length - 1)]
  }
  syncRightAliases()
}
export function toggleRightTab(tab: RightTabId) {
  if (panels.rightOpen && panels.rightActiveTab === tab && panels.rightTabs.includes(tab)) {
    setRightOpen(false)
  } else {
    openRightTab(tab)
  }
}
export function setRightWidth(w: number, maxOverride?: number) {
  const max = maxOverride ?? Math.max(480, Math.round(window.innerWidth - 360))
  const clamped = Math.round(Math.max(280, Math.min(max, w)))
  panels.rightWidth = clamped
  panels.browserWidth = clamped
  localStorage.setItem('ks.right.w', String(clamped))
  localStorage.setItem('ks.browser.w', String(clamped))
  schedulePersistLayout()
}
export function setBrowserDock(open: boolean) {
  if (open) {
    openRightTab('browser')
  } else if (panels.rightActiveTab === 'browser') {
    setRightOpen(false)
  } else {
    syncRightAliases()
  }
}
export function toggleBrowserDock() {
  toggleRightTab('browser')
}
export function setBrowserWidth(w: number) {
  setRightWidth(w)
}
export function setWsSide(open: boolean) {
  panels.wsSide = open
  localStorage.setItem('ks.side', open ? '1' : '0')
  schedulePersistLayout()
}
export function toggleWsSide() {
  setWsSide(!panels.wsSide)
}
export function setCodeSide(open: boolean) {
  panels.codeSide = open
  localStorage.setItem('ks.code.side', open ? '1' : '0')
  schedulePersistLayout()
}
export function toggleCodeSide() {
  setCodeSide(!panels.codeSide)
}
export function setCodeChat(open: boolean) {
  panels.codeChat = open
  localStorage.setItem('ks.code.chat', open ? '1' : '0')
  schedulePersistLayout()
}
export function toggleCodeChat() {
  setCodeChat(!panels.codeChat)
}
export function setCodeChatWidth(w: number) {
  const max = Math.max(420, Math.round(window.innerWidth - 280))
  const clamped = Math.round(Math.max(240, Math.min(max, w)))
  panels.codeChatWidth = clamped
  localStorage.setItem('ks.code.chat.w', String(clamped))
  schedulePersistLayout()
}
export function setWsChanges(open: boolean) {
  if (open) openRightTab('changes')
  else if (panels.rightActiveTab === 'changes') setRightOpen(false)
}
export function toggleWsChanges() {
  toggleRightTab('changes')
}

// ------------------------------------------------------------------------------------ theme

export type Theme = 'system' | 'light' | 'dark'
export const theme = reactive({ value: (localStorage.getItem('ks.theme') as Theme) || 'system' })
const themeMql = typeof window !== 'undefined' && window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null
export const systemDark = ref(!!themeMql?.matches)
/** Live resolved theme flag; reacts to both explicit theme choice and OS appearance changes. */
export const isDarkTheme = computed(() => theme.value === 'dark' || (theme.value === 'system' && systemDark.value))

function syncFavicon() {
  if (typeof document === 'undefined') return
  const link = document.querySelector<HTMLLinkElement>('link[rel="icon"]')
  if (!link) return
  link.href = systemDark.value ? '/keystone-mark-dark.svg' : '/keystone-mark-light.svg'
}

if (themeMql) {
  const onMql = (e: MediaQueryListEvent) => {
    systemDark.value = e.matches
    syncFavicon()
  }
  themeMql.addEventListener?.('change', onMql)
}
syncFavicon()

export function applyTheme() {
  if (theme.value === 'light' || theme.value === 'dark') document.documentElement.dataset.theme = theme.value
  else delete document.documentElement.dataset.theme
  syncFavicon()
}
export function setTheme(t: Theme) {
  theme.value = t
  if (t === 'system') localStorage.removeItem('ks.theme')
  else localStorage.setItem('ks.theme', t)
  schedulePersistLayout()
  // Colours cross-fade once instead of snapping.
  const root = document.documentElement
  root.classList.add('theme-shift')
  applyTheme()
  window.setTimeout(() => root.classList.remove('theme-shift'), 260)
}

/** True when the event target is somewhere the user is typing. */
export function isTyping(e: Event): boolean {
  const el = e.target as HTMLElement | null
  return !!el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || el.isContentEditable)
}
