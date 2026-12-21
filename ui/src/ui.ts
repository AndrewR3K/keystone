// Shared interaction layer: toasts, menus (context and dropdown), confirm dialogs, tooltips,
// clipboard. Screens call these; the host components mounted in App.vue draw them.

import { reactive, type Directive } from 'vue'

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
})

export function openProjectPicker(mode: 'open' | 'create' = 'open') {
  overlays.pickerMode = mode
  overlays.picker = true
}

export type RightTabId = 'changes' | 'browser' | 'files' | 'debug' | 'extensions'
export const ALL_RIGHT_TABS: { id: RightTabId; label: string; icon: string; desc: string }[] = [
  { id: 'changes', label: 'Changes', icon: 'diff', desc: 'Git diff, inline review comments, commit & PR' },
  { id: 'browser', label: 'Browser', icon: 'globe', desc: 'Live in-app browser, Comment Mode & Lighthouse' },
  { id: 'debug', label: 'Debug', icon: 'bug', desc: 'Breakpoints, step-through, variables & call stack' },
  { id: 'extensions', label: 'Extensions', icon: 'blocks', desc: 'Vue Official, Nuxt, Azurite, Pyright & VS Code plugins' },
  { id: 'files', label: 'Files', icon: 'folder-tree', desc: 'Browse project files and mention paths in chat' },
]

function loadRightTabs(): RightTabId[] {
  try {
    const raw = JSON.parse(localStorage.getItem('ks.right.tabs') || 'null')
    if (Array.isArray(raw)) {
      const valid = raw.filter(
        (x): x is RightTabId => x === 'changes' || x === 'browser' || x === 'files' || x === 'debug' || x === 'extensions',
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
  rightWidth: Math.max(240, Number(localStorage.getItem('ks.right.w') || localStorage.getItem('ks.browser.w')) || 520),
  rightDragging: false,
  rightTransitioning: false,
  changesCount: 0,
  browserCommentCount: 0,
  // Kept in sync with rightOpen / rightActiveTab for backward compatibility across views & shortcuts.
  wsChanges: initialRightOpen && initialRightActive === 'changes',
  browser: initialRightOpen && initialRightActive === 'browser',
  browserWidth: Math.max(240, Number(localStorage.getItem('ks.right.w') || localStorage.getItem('ks.browser.w')) || 520),
  browserDragging: false,
  terminal: false,
  bottomHeight: Math.min(540, Math.max(160, Number(localStorage.getItem('ks.term.h')) || 250)),
  bottomDragging: false,
})

function syncRightAliases() {
  panels.wsChanges = panels.rightOpen && panels.rightActiveTab === 'changes' && panels.rightTabs.includes('changes')
  panels.browser = panels.rightOpen && panels.rightActiveTab === 'browser' && panels.rightTabs.includes('browser')
  panels.browserWidth = panels.rightWidth
  panels.browserDragging = panels.rightDragging
  localStorage.setItem('ks.right.open', panels.rightOpen ? '1' : '0')
  localStorage.setItem('ks.right.tabs', JSON.stringify(panels.rightTabs))
  localStorage.setItem('ks.right.tab', panels.rightActiveTab)
  localStorage.setItem('ks.browser.dock', panels.browser ? '1' : '0')
}

export function setTerminal(open: boolean) {
  panels.terminal = open
}
export function toggleTerminal() {
  panels.terminal = !panels.terminal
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
  const max = maxOverride ?? Math.max(480, Math.round(window.innerWidth - 260))
  const clamped = Math.round(Math.max(240, Math.min(max, w)))
  panels.rightWidth = clamped
  panels.browserWidth = clamped
  localStorage.setItem('ks.right.w', String(clamped))
  localStorage.setItem('ks.browser.w', String(clamped))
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
}
export function toggleWsSide() {
  setWsSide(!panels.wsSide)
}
export function setCodeSide(open: boolean) {
  panels.codeSide = open
  localStorage.setItem('ks.code.side', open ? '1' : '0')
}
export function toggleCodeSide() {
  setCodeSide(!panels.codeSide)
}
export function setCodeChat(open: boolean) {
  panels.codeChat = open
  localStorage.setItem('ks.code.chat', open ? '1' : '0')
}
export function toggleCodeChat() {
  setCodeChat(!panels.codeChat)
}
export function setCodeChatWidth(w: number) {
  const max = Math.max(420, Math.round(window.innerWidth - 280))
  const clamped = Math.round(Math.max(240, Math.min(max, w)))
  panels.codeChatWidth = clamped
  localStorage.setItem('ks.code.chat.w', String(clamped))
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
export function applyTheme() {
  if (theme.value === 'light' || theme.value === 'dark') document.documentElement.dataset.theme = theme.value
  else delete document.documentElement.dataset.theme
}
export function setTheme(t: Theme) {
  theme.value = t
  if (t === 'system') localStorage.removeItem('ks.theme')
  else localStorage.setItem('ks.theme', t)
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
