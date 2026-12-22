<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { api } from '../api'
import { go, state } from '../store'
import { act, copyText, kbd, openMenu, panels, setBrowserDock, toast } from '../ui'
import {
  activeBrowserTab,
  addBrowserTab,
  browserOccluded,
  browserState,
  browserVisible,
  captureBrowserScreenshot,
  closeBrowserTab,
  emulateBrowser,
  evalBrowser,
  fetchBrowserConsole,
  fetchBrowserNetwork,
  hasNativeBrowser,
  hostTitle,
  invokeBrowser,
  navigateBrowser,
  publishBrowserState,
  registerBrowserHost,
  runBrowserNavAction,
  selectBrowserTab,
  syncNativeBrowser,
  toggleBrowserTabMute,
} from '../browserBridge'
import Icon from '../components/Icon.vue'
import {
  clearSelectionScript,
  disableCommentModeScript,
  enableCommentModeScript,
  flashSelectorScript,
  formatCommentsForAgent,
  pollPickedCommentScript,
  syncPinsScript,
  type BrowserCommentItem,
  type PickedElement,
} from '../browserComments'

const props = defineProps<{ docked?: boolean }>()

interface Bookmark {
  id: number
  folder: string
  title: string
  url: string
  source: string
}
interface HistoryEntry {
  url: string
  title: string
  visits: number
  visited_at: number
}
interface ChromeProfile {
  dir: string
  name: string
  has_bookmarks: boolean
  has_history: boolean
  bookmark_count: number
}

const hostEl = ref<HTMLElement | null>(null)
const bookmarks = ref<Bookmark[]>([])
const history = ref<HistoryEntry[]>([])
const chromeFound = ref(false)
const chromeProfiles = ref<ChromeProfile[]>([])
const selectedFolder = ref('')

// In-pane Console, Network, Lighthouse & UI Comments drawer
const inspectorOpen = ref(false)
const inspectorTab = ref<'console' | 'network' | 'lighthouse' | 'comments'>('console')
const consoleFilter = ref<'all' | 'error'>('all')
const networkFailedOnly = ref(false)
const consoleEntries = ref<any[]>([])
const networkEntries = ref<any[]>([])
const snapping = ref(false)

// Interactive Element Comment Mode
const commentMode = ref(false)
const pickedEl = ref<PickedElement | null>(null)
const commentDraft = ref('')
const commentAttachShot = ref(true)
const commentInputEl = ref<HTMLTextAreaElement | null>(null)
const comments = ref<BrowserCommentItem[]>([])
const sendingComments = ref(false)
let commentPoll = 0
let commentPollBusy = false

const activeTabComments = computed(() => {
  const url = activeBrowserTab.value?.url || ''
  if (!url) return comments.value
  return comments.value.filter((c) => !c.url || c.url === url)
})

function syncCommentsToEngine() {
  panels.browserCommentCount = comments.value.length
  api.put('browser/comments', { comments: comments.value }).catch(() => {})
}

async function syncPinsToPage() {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url || !commentMode.value) return
  const pins = activeTabComments.value.map((c) => ({ index: c.index, selector: c.selector }))
  await evalBrowser(syncPinsScript(pins)).catch(() => {})
}

async function ensureCommentOverlay() {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url || !commentMode.value || browserOccluded.value) return
  await evalBrowser(enableCommentModeScript()).catch(() => {})
  await syncPinsToPage()
}

function stopCommentPolling() {
  if (commentPoll) {
    window.clearInterval(commentPoll)
    commentPoll = 0
  }
}

function startCommentPolling() {
  stopCommentPolling()
  commentPoll = window.setInterval(async () => {
    if (!commentMode.value || !hasNativeBrowser.value || !activeBrowserTab.value?.url || browserOccluded.value || commentPollBusy) return
    commentPollBusy = true
    try {
      const r: any = await evalBrowser(pollPickedCommentScript()).catch(() => null)
      if (r && r.alive === false) {
        await ensureCommentOverlay()
      } else if (r && r.picked) {
        pickedEl.value = r.picked as PickedElement
        commentDraft.value = ''
        scheduleSync()
        nextTick(() => commentInputEl.value?.focus())
      }
    } finally {
      commentPollBusy = false
    }
  }, 240)
}

async function setCommentMode(on: boolean) {
  if (on && !activeBrowserTab.value?.url) {
    toast('Open a page first to annotate UI elements', 'info', { duration: 2000 })
    return
  }
  if (on && !hasNativeBrowser.value) {
    toast('Interactive element comment mode requires the Keystone desktop app', 'info', { duration: 2600 })
    return
  }
  commentMode.value = on
  if (on) {
    await ensureCommentOverlay()
    startCommentPolling()
    toast('Comment mode ON — click any element on the page to annotate it', 'info', { duration: 2400 })
  } else {
    stopCommentPolling()
    pickedEl.value = null
    commentDraft.value = ''
    if (activeBrowserTab.value?.url) {
      await evalBrowser(disableCommentModeScript()).catch(() => {})
    }
  }
  scheduleSync()
}

function toggleCommentMode() {
  void setCommentMode(!commentMode.value)
}

function cancelPickedElement() {
  pickedEl.value = null
  commentDraft.value = ''
  if (hasNativeBrowser.value && activeBrowserTab.value?.url) {
    void evalBrowser(clearSelectionScript()).catch(() => {})
  }
  scheduleSync()
}

function renumberComments() {
  comments.value.forEach((c, i) => {
    c.index = i + 1
  })
}

async function captureAndAttachShot(): Promise<{ path: string; att: any | null }> {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url) return { path: '', att: null }
  const r = await captureBrowserScreenshot({ fullPage: false }).catch(() => null)
  if (!r?.path) return { path: '', att: null }
  let att: any = null
  if (r.base64) {
    try {
      att = await api.post('uploads', {
        name: `browser-ui-${Date.now()}.png`,
        mime: 'image/png',
        data_base64: r.base64,
      })
    } catch {
      att = null
    }
  }
  return { path: r.path, att }
}

async function pinPickedComment(andSend = false) {
  const el = pickedEl.value
  const note = commentDraft.value.trim()
  if (!el || !note) {
    commentInputEl.value?.focus()
    return
  }
  const tab = activeBrowserTab.value
  const item: BrowserCommentItem = {
    id: 'c_' + Date.now() + '_' + Math.random().toString(36).slice(2, 6),
    index: comments.value.length + 1,
    tab_id: tab?.id || '',
    url: el.url || tab?.url || '',
    title: el.title || tab?.title || '',
    selector: el.selector,
    tag: el.tag,
    label: el.label,
    text: el.text,
    rect: el.rect,
    styles: el.styles || {},
    html: el.html,
    comment: note,
    screenshot_path: '',
    created_at: Date.now(),
  }
  comments.value.push(item)
  renumberComments()
  pickedEl.value = null
  commentDraft.value = ''
  if (hasNativeBrowser.value && tab?.url) {
    await evalBrowser(clearSelectionScript()).catch(() => {})
    await syncPinsToPage()
  }
  syncCommentsToEngine()
  scheduleSync()

  if (andSend) {
    await sendCommentsToChat(comments.value)
  } else {
    inspectorOpen.value = true
    inspectorTab.value = 'comments'
    scheduleSync()
    toast(`Pinned comment #${item.index} on ${item.label}`, 'success', { duration: 1800 })
  }
}

async function removeComment(id: string) {
  comments.value = comments.value.filter((c) => c.id !== id)
  renumberComments()
  syncCommentsToEngine()
  await syncPinsToPage()
}

async function clearComments() {
  comments.value = []
  syncCommentsToEngine()
  await syncPinsToPage()
}

async function locateComment(c: BrowserCommentItem) {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url) return
  if (!commentMode.value) await setCommentMode(true)
  await evalBrowser(flashSelectorScript(c.selector)).catch(() => {})
}

async function sendCommentsToChat(items: BrowserCommentItem[] = comments.value) {
  if (!items.length || sendingComments.value) return
  sendingComments.value = true
  try {
    let shotAtt: any = null
    if (commentAttachShot.value && hasNativeBrowser.value && activeBrowserTab.value?.url) {
      await syncPinsToPage()
      await new Promise((r) => setTimeout(r, 80))
      const shot = await captureAndAttachShot()
      shotAtt = shot.att
      if (shot.path) {
        items[items.length - 1].screenshot_path = shot.path
        syncCommentsToEngine()
      }
    }
    const md = formatCommentsForAgent(items, activeBrowserTab.value?.url)
    if (state.view !== 'workspace') {
      setBrowserDock(true)
      go('workspace')
    }
    await nextTick()
    if (shotAtt) act('composer:attach', shotAtt)
    act('composer:insert', md)
    toast(
      `Sent ${items.length} UI ${items.length === 1 ? 'comment' : 'comments'}${shotAtt ? ' + annotated screenshot' : ''} to chat`,
      'success',
      { duration: 2600 },
    )
  } finally {
    sendingComments.value = false
  }
}

function onCommentDraftKey(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    e.stopPropagation()
    cancelPickedElement()
  } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
    e.preventDefault()
    void pinPickedComment(true)
  } else if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault()
    void pinPickedComment(false)
  }
}

// Lighthouse state
const lhPreset = ref<'mobile' | 'desktop'>('mobile')
const lhRunning = ref(false)
const lhResult = ref<any>(null)
const lhError = ref('')

function lhScoreClass(score: number | undefined): string {
  if (typeof score !== 'number') return ''
  if (score >= 90) return 'good'
  if (score >= 50) return 'warn'
  return 'bad'
}

async function runLighthouse() {
  const url = activeBrowserTab.value?.url
  if (!url || lhRunning.value) return
  inspectorOpen.value = true
  inspectorTab.value = 'lighthouse'
  lhRunning.value = true
  lhError.value = ''
  scheduleSync()
  try {
    lhResult.value = await api.post('lighthouse/run', { url, preset: lhPreset.value })
    toast('Lighthouse audit finished', 'success', { duration: 2200 })
  } catch (e: any) {
    lhError.value = e?.message || 'Lighthouse audit failed'
    toast(lhError.value, 'error')
  } finally {
    lhRunning.value = false
  }
}

function openLighthousePanel() {
  if (inspectorOpen.value && inspectorTab.value === 'lighthouse') {
    inspectorOpen.value = false
  } else {
    inspectorOpen.value = true
    inspectorTab.value = 'lighthouse'
  }
  scheduleSync()
}

function openFullLighthouseReport() {
  const u = lhResult.value?.report_url
  if (u) addBrowserTab(u)
}

function sendLighthouseToAgent() {
  const r = lhResult.value
  if (!r) return
  const s = r.scores || {}
  const m = r.metrics || {}
  const lines: string[] = [
    `Lighthouse (${r.preset}) audit for ${r.url}:`,
    `- Scores: Performance ${s.performance ?? '—'}, Accessibility ${s.accessibility ?? '—'}, Best Practices ${s['best-practices'] ?? '—'}, SEO ${s.seo ?? '—'}`,
  ]
  const cwv = ['lcp', 'cls', 'tbt', 'fcp', 'si'].filter((k) => m[k]?.display).map((k) => `${k.toUpperCase()} ${m[k].display}`)
  if (cwv.length) lines.push(`- Core Web Vitals: ${cwv.join(' · ')}`)
  if (Array.isArray(r.issues) && r.issues.length) {
    lines.push('', 'Top failing audits & opportunities:')
    for (const it of r.issues.slice(0, 10)) {
      const extra = [it.display, it.targets?.length ? `(${it.targets.slice(0, 2).join(', ')})` : ''].filter(Boolean).join(' ')
      lines.push(`- [${it.category}] ${it.title} (score ${it.score})${extra ? ' — ' + extra : ''}`)
    }
  }
  if (state.view !== 'workspace') {
    setBrowserDock(true)
    go('workspace')
  }
  nextTick(() => act('composer:insert', lines.join('\n')))
}

// Chrome import native <dialog>
const importDlg = ref<HTMLDialogElement | null>(null)
const importBookmarks = ref(true)
const importHistory = ref(true)
const importingProfile = ref('')

const LOCAL_PRESETS = [
  { label: 'localhost:3000', url: 'http://localhost:3000' },
  { label: 'localhost:5173', url: 'http://localhost:5173' },
  { label: 'localhost:4317', url: 'http://localhost:4317' },
  { label: 'localhost:8000', url: 'http://localhost:8000' },
  { label: 'localhost:8080', url: 'http://localhost:8080' },
]

const folders = computed(() => {
  const set = new Set<string>()
  for (const b of bookmarks.value) if (b.folder) set.add(b.folder)
  return Array.from(set)
})

const visibleBookmarks = computed(() => {
  const list = selectedFolder.value ? bookmarks.value.filter((b) => b.folder === selectedFolder.value) : bookmarks.value
  return list.slice(0, 60)
})

const isBookmarked = computed(() => {
  const u = activeBrowserTab.value?.url
  return !!u && bookmarks.value.some((b) => b.url === u)
})

const totalErrors = computed(() => (activeBrowserTab.value?.consoleErrors || 0) + (activeBrowserTab.value?.networkErrors || 0))

const emulationLabel = computed(() => {
  const em = activeBrowserTab.value?.emulation
  if (!em) return ''
  const parts: string[] = []
  if (em.width && em.height) parts.push(`${em.width}×${em.height}`)
  if (em.color_scheme && em.color_scheme !== 'reset') parts.push(String(em.color_scheme))
  return parts.join(' · ')
})

const suggestions = computed(() => {
  const q = browserState.address.trim().toLowerCase()
  if (!q) return history.value.slice(0, 8).map((h) => ({ title: h.title || h.url, url: h.url, kind: 'history' }))
  const out: { title: string; url: string; kind: string }[] = []
  const seen = new Set<string>()
  for (const b of bookmarks.value) {
    if (b.title.toLowerCase().includes(q) || b.url.toLowerCase().includes(q)) {
      if (seen.add(b.url)) out.push({ title: b.title, url: b.url, kind: 'bookmark' })
    }
    if (out.length >= 10) return out
  }
  for (const h of history.value) {
    if (h.title.toLowerCase().includes(q) || h.url.toLowerCase().includes(q)) {
      if (seen.add(h.url)) out.push({ title: h.title || h.url, url: h.url, kind: 'history' })
    }
    if (out.length >= 10) return out
  }
  return out
})

function onAddressBlur() {
  window.setTimeout(() => {
    browserState.showSuggestions = false
  }, 150)
}

function hostRect() {
  const el = hostEl.value
  if (!el) return { x: 0, y: 0, width: 0, height: 0 }
  const r = el.getBoundingClientRect()
  return { x: Math.round(r.left), y: Math.round(r.top), width: Math.round(r.width), height: Math.round(r.height) }
}

function scheduleSync() {
  nextTick(() => void syncNativeBrowser())
  window.setTimeout(() => void syncNativeBrowser(), 220)
}

async function navigate(raw: string) {
  await navigateBrowser(raw, { dock: props.docked })
  if (inspectorOpen.value) void refreshInspector()
}

async function refreshInspector() {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url) return
  try {
    const [c, n] = await Promise.all([
      fetchBrowserConsole({ level: consoleFilter.value, limit: 120 }),
      fetchBrowserNetwork({ failedOnly: networkFailedOnly.value, limit: 120 }),
    ])
    consoleEntries.value = c?.entries || []
    networkEntries.value = n?.entries || []
  } catch {
    /* ignore */
  }
}

async function clearInspector() {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url) return
  try {
    if (inspectorTab.value === 'console') {
      await fetchBrowserConsole({ clear: true })
      consoleEntries.value = []
      if (activeBrowserTab.value) activeBrowserTab.value.consoleErrors = 0
    } else {
      await fetchBrowserNetwork({ clear: true })
      networkEntries.value = []
      if (activeBrowserTab.value) activeBrowserTab.value.networkErrors = 0
    }
  } catch {
    /* ignore */
  }
}

function toggleInspector() {
  inspectorOpen.value = !inspectorOpen.value
  if (inspectorOpen.value) void refreshInspector()
  scheduleSync()
}

async function sendErrorsToAgent() {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url) return
  try {
    const [c, n] = await Promise.all([
      fetchBrowserConsole({ level: 'error', limit: 20 }),
      fetchBrowserNetwork({ failedOnly: true, limit: 20 }),
    ])
    const lines: string[] = [`Browser diagnostics for ${activeBrowserTab.value.url}:`]
    if (c?.entries?.length) {
      lines.push('', 'Console errors:')
      for (const e of c.entries.slice(-10)) {
        lines.push(`- [${e.level}] ${e.text}${e.url ? ` (${e.url}:${e.line || 0})` : ''}`)
      }
    }
    if (n?.entries?.length) {
      lines.push('', 'Failed network requests:')
      for (const req of n.entries.slice(-10)) {
        lines.push(`- ${req.method} ${req.url} -> ${req.status || req.error_text || 'failed'}`)
      }
    }
    if (lines.length === 1) {
      toast('No console or network errors to send', 'info', { duration: 1800 })
      return
    }
    if (state.view !== 'workspace') {
      setBrowserDock(true)
      go('workspace')
    }
    nextTick(() => act('composer:insert', lines.join('\n')))
  } catch (e: any) {
    toast(e?.message || 'Could not read browser diagnostics', 'error')
  }
}

async function snapToAgent() {
  if (!hasNativeBrowser.value || !activeBrowserTab.value?.url || snapping.value) return
  snapping.value = true
  try {
    const r = await captureBrowserScreenshot({ fullPage: false })
    if (r?.path) {
      let att: any = null
      if (r.base64) {
        try {
          att = await api.post('uploads', {
            name: `browser-shot-${Date.now()}.png`,
            mime: 'image/png',
            data_base64: r.base64,
          })
        } catch {
          att = null
        }
      }
      if (state.view !== 'workspace') {
        setBrowserDock(true)
        go('workspace')
      }
      nextTick(() => {
        if (att) act('composer:attach', att)
        else act('composer:mention', r.path)
      })
      toast(`Screenshot (${r.width}×${r.height}) attached to chat`, 'success', { duration: 2400 })
    }
  } catch (e: any) {
    toast(e?.message || 'Could not capture screenshot', 'error')
  } finally {
    snapping.value = false
  }
}

async function resetEmulation() {
  try {
    await emulateBrowser({ reset: true })
    toast('Viewport emulation reset', 'success', { duration: 1500 })
  } catch (e: any) {
    toast(e?.message || 'Could not reset emulation', 'error')
  }
}

async function toggleBookmark() {
  const tab = activeBrowserTab.value
  if (!tab?.url) return
  const existing = bookmarks.value.find((b) => b.url === tab.url)
  try {
    if (existing) {
      await api.del(`browser/bookmarks/${existing.id}`)
      bookmarks.value = bookmarks.value.filter((b) => b.id !== existing.id)
      toast('Removed bookmark', 'success', { duration: 1500 })
    } else {
      const bm: Bookmark = await api.post('browser/bookmarks', {
        folder: selectedFolder.value || 'Bookmarks bar',
        title: tab.title || hostTitle(tab.url),
        url: tab.url,
      })
      bookmarks.value.unshift(bm)
      toast('Bookmarked', 'success', { duration: 1500 })
    }
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

function sendUrlToAgent() {
  const u = activeBrowserTab.value?.url
  if (!u) return
  if (state.view !== 'workspace') {
    setBrowserDock(true)
    go('workspace')
  }
  nextTick(() => act('composer:mention', u))
}

function openExternal() {
  const u = activeBrowserTab.value?.url
  if (u) api.post('open', { url: u }).catch(() => {})
}

function dockBesideChat() {
  setBrowserDock(true)
  go('workspace')
  scheduleSync()
}

function expandFullWidth() {
  go('browser')
  scheduleSync()
}

function closeDockedPane() {
  setBrowserDock(false)
  publishBrowserState()
}

function tabMenu(e: MouseEvent, t: { id: string; url: string; muted?: boolean }) {
  const others = browserState.tabs.filter((x) => x.id !== t.id)
  openMenu(e, [
    {
      label: t.muted ? 'Unmute tab' : 'Mute tab',
      icon: t.muted ? 'volume' : 'volume-x',
      run: () => void toggleBrowserTabMute(t.id),
    },
    t.url ? { label: 'Duplicate tab', icon: 'copy', run: () => addBrowserTab(t.url) } : null,
    { sep: true },
    { label: 'Close tab', icon: 'x', run: () => closeBrowserTab(t.id) },
    others.length
      ? { label: 'Close other tabs', icon: 'x', run: () => others.forEach((x) => closeBrowserTab(x.id)) }
      : null,
  ])
}

function bookmarkMenu(e: MouseEvent, b: Bookmark) {
  openMenu(e, [
    { label: 'Open in new tab', icon: 'plus', run: () => addBrowserTab(b.url) },
    { label: 'Copy URL', icon: 'copy', run: () => copyText(b.url, 'URL copied') },
    { sep: true },
    {
      label: 'Remove bookmark',
      icon: 'trash',
      danger: true,
      run: async () => {
        await api.del(`browser/bookmarks/${b.id}`).catch(() => {})
        bookmarks.value = bookmarks.value.filter((x) => x.id !== b.id)
      },
    },
  ])
}

async function loadBrowserData() {
  try {
    const r = await api.get('browser/data')
    bookmarks.value = r.bookmarks || []
    history.value = r.history || []
    chromeFound.value = !!r.chrome?.found
    chromeProfiles.value = r.chrome?.profiles || []
  } catch {
    /* ignore */
  }
}

async function openImportDialog() {
  browserState.importOpen = true
  await loadBrowserData()
  await nextTick()
  if (importDlg.value && !importDlg.value.open) importDlg.value.showModal()
}
function closeImportDialog() {
  if (importDlg.value?.open) importDlg.value.close()
  browserState.importOpen = false
}

async function runChromeImport(profile: ChromeProfile) {
  importingProfile.value = profile.dir
  try {
    const r = await api.post('browser/import-chrome', {
      profile: profile.dir,
      bookmarks: importBookmarks.value,
      history: importHistory.value,
    })
    bookmarks.value = r.bookmarks || []
    history.value = r.history || []
    const st = r.stats || {}
    toast(`Imported ${st.bookmarks_imported || 0} bookmarks and ${st.history_imported || 0} history items from Chrome (${profile.name})`, 'success', { duration: 4000 })
    closeImportDialog()
  } catch (e: any) {
    toast(e.message || 'Chrome import failed', 'error')
  } finally {
    importingProfile.value = ''
  }
}

let ro: ResizeObserver | null = null

watch(browserOccluded, () => {
  nextTick(() => void syncNativeBrowser())
})

watch([consoleFilter, networkFailedOnly, inspectorTab, () => browserState.activeId], () => {
  if (inspectorOpen.value) void refreshInspector()
})

watch(
  () => [activeBrowserTab.value?.consoleErrors, activeBrowserTab.value?.networkErrors],
  () => {
    if (inspectorOpen.value) void refreshInspector()
  },
)

watch(
  [
    () => state.view,
    () => panels.rightOpen,
    () => panels.rightActiveTab,
    () => panels.rightWidth,
    () => panels.terminal,
    () => panels.bottomHeight,
    () => panels.wsSide,
    () => panels.codeSide,
    inspectorOpen,
    commentMode,
    pickedEl,
  ],
  () => {
    publishBrowserState()
    scheduleSync()
  },
)

watch([() => browserState.activeId, () => activeBrowserTab.value?.url], () => {
  if (commentMode.value) {
    pickedEl.value = null
    window.setTimeout(() => void ensureCommentOverlay(), 320)
  }
})

onMounted(async () => {
  registerBrowserHost(hostRect)
  await loadBrowserData()
  if (hostEl.value) {
    ro = new ResizeObserver(() => void syncNativeBrowser())
    ro.observe(hostEl.value)
  }
  window.addEventListener('resize', syncNativeBrowser)
  publishBrowserState()
  if (activeBrowserTab.value?.url && browserVisible.value) {
    scheduleSync()
  }
})

onBeforeUnmount(() => {
  stopCommentPolling()
  ro?.disconnect()
  window.removeEventListener('resize', syncNativeBrowser)
  registerBrowserHost(null)
  void invokeBrowser('browser_hide_all').catch(() => {})
})
</script>

<template>
  <div class="br" :class="{ docked }">
    <!-- Tab bar -->
    <div class="br-tabs">
      <div class="br-strip">
        <div
          v-for="t in browserState.tabs"
          :key="t.id"
          class="br-tab"
          :class="{ on: t.id === browserState.activeId, muted: !!t.muted }"
          @click="selectBrowserTab(t.id)"
          @contextmenu.prevent="tabMenu($event, t)"
        >
          <Icon name="globe" :size="13" />
          <span class="truncate">{{ t.title || 'New tab' }}</span>
          <span v-if="(t.consoleErrors || 0) + (t.networkErrors || 0) > 0" class="tab-err-dot" :title="(t.consoleErrors || 0) + ' console, ' + (t.networkErrors || 0) + ' network errors'"></span>
          <button
            type="button"
            class="icon-btn br-mute"
            :class="{ on: !!t.muted }"
            :aria-label="t.muted ? 'Unmute tab' : 'Mute tab'"
            :aria-pressed="!!t.muted"
            v-tip.bottom="t.muted ? 'Unmute tab' : 'Mute tab'"
            @click.stop="toggleBrowserTabMute(t.id)"
          >
            <Icon :name="t.muted ? 'volume-x' : 'volume'" :size="12" />
          </button>
          <button class="icon-btn br-x" aria-label="Close tab" @click.stop="closeBrowserTab(t.id)"><Icon name="x" :size="12" /></button>
        </div>
        <button v-tip="'New tab'" class="icon-btn" aria-label="New tab" @click="addBrowserTab('')"><Icon name="plus" :size="15" /></button>
      </div>

      <div class="br-tab-acts">
        <button v-if="emulationLabel" v-tip="'Active viewport emulation — click to reset'" class="chip accent em-chip" @click="resetEmulation">
          {{ emulationLabel }} <Icon name="x" :size="11" />
        </button>
        <button v-tip="'Import bookmarks & history from Chrome'" class="btn sm quiet" aria-label="Import from Chrome" @click="openImportDialog">
          <Icon name="download" :size="13" /><span class="br-lbl">Import Chrome</span>
        </button>
        <button
          v-if="!docked"
          v-tip="'Dock browser inside the right panel  ' + kbd('alt+b')"
          class="btn sm"
          aria-label="Dock in right panel"
          @click="dockBesideChat"
        >
          <Icon name="columns" :size="13" /><span class="br-lbl">Dock beside chat</span>
        </button>
      </div>
    </div>

    <!-- Address bar -->
    <div class="br-nav">
      <button v-tip="'Back'" class="icon-btn" :disabled="!activeBrowserTab?.url" aria-label="Back" @click="runBrowserNavAction('back')"><Icon name="arrow-left" :size="15" /></button>
      <button v-tip="'Forward'" class="icon-btn" :disabled="!activeBrowserTab?.url" aria-label="Forward" @click="runBrowserNavAction('forward')"><Icon name="arrow" :size="15" /></button>
      <button v-tip="'Reload (Shift+Click to bypass cache)'" class="icon-btn" :disabled="!activeBrowserTab?.url" aria-label="Reload" @click="runBrowserNavAction($event.shiftKey ? 'hard_reload' : 'reload')"><Icon name="refresh" :size="14" /></button>

      <div class="omnibox-wrap">
        <form class="omnibox" @submit.prevent="navigate(browserState.address)">
          <Icon name="globe" :size="14" class="faint" />
          <input
            v-model="browserState.address"
            type="text"
            placeholder="Enter a URL (localhost:3000, github.com) or search…"
            aria-label="Address bar"
            spellcheck="false"
            @focus="browserState.showSuggestions = true"
            @blur="onAddressBlur"
            @keydown.esc.stop="browserState.showSuggestions = false"
          />
        </form>
        <div v-if="browserState.showSuggestions && suggestions.length" class="sugg panel">
          <button v-for="s in suggestions" :key="s.url" type="button" class="sugg-row" @mousedown.prevent="navigate(s.url)">
            <Icon :name="s.kind === 'bookmark' ? 'bookmark' : 'history'" :size="13" />
            <span class="truncate">{{ s.title }}</span>
            <span class="faint small truncate mono">{{ s.url }}</span>
          </button>
        </div>
      </div>

      <button v-tip="isBookmarked ? 'Remove bookmark' : 'Bookmark this page'" class="icon-btn" :class="{ star: isBookmarked }" :disabled="!activeBrowserTab?.url" aria-label="Bookmark" @click="toggleBookmark">
        <Icon name="bookmark" :size="15" />
      </button>
      <button
        v-if="hasNativeBrowser"
        v-tip="commentMode ? 'Exit UI comment mode' : 'Comment mode — click any UI element to annotate for AI'"
        class="btn sm quiet comment-toggle"
        :class="{ active: commentMode }"
        :disabled="!activeBrowserTab?.url"
        :aria-pressed="commentMode"
        aria-label="Element comment mode"
        @click="toggleCommentMode"
      >
        <Icon name="new-thread" :size="13" />
        <span class="br-lbl">Comment</span>
        <span v-if="comments.length" class="cmt-badge num">{{ comments.length }}</span>
      </button>
      <button
        v-if="hasNativeBrowser"
        v-tip="'Capture screenshot and attach to chat'"
        class="icon-btn"
        :disabled="!activeBrowserTab?.url || snapping"
        aria-label="Capture screenshot"
        @click="snapToAgent"
      >
        <span v-if="snapping" class="spin sm"></span><Icon v-else name="camera" :size="15" />
      </button>
      <button
        v-if="hasNativeBrowser"
        v-tip="'Console & Network inspector'"
        class="btn sm quiet insp-toggle"
        :class="{ 'has-err': totalErrors > 0, active: inspectorOpen }"
        :disabled="!activeBrowserTab?.url"
        aria-label="Console and Network inspector"
        @click="toggleInspector"
      >
        <Icon name="bug" :size="13" />
        <span v-if="totalErrors > 0" class="num">{{ totalErrors }}</span>
      </button>
      <button
        v-tip="'Lighthouse audit (Performance, Accessibility, Best Practices, SEO)'"
        class="icon-btn"
        :class="{ active: inspectorOpen && inspectorTab === 'lighthouse' }"
        :disabled="!activeBrowserTab?.url"
        aria-label="Lighthouse audit"
        @click="openLighthousePanel"
      >
        <span v-if="lhRunning" class="spin sm"></span><Icon v-else name="gauge" :size="15" />
      </button>
      <button v-if="hasNativeBrowser" v-tip="'Toggle browser DevTools'" class="icon-btn" :disabled="!activeBrowserTab?.url" aria-label="DevTools" @click="runBrowserNavAction('devtools')">
        <Icon name="code" :size="15" />
      </button>
      <button v-tip="'Reference this URL in the chat composer'" class="btn sm quiet" :disabled="!activeBrowserTab?.url" aria-label="Ask agent" @click="sendUrlToAgent">
        <Icon name="send" :size="13" /><span class="br-lbl">Ask agent</span>
      </button>
      <button v-tip="'Open in default system browser'" class="icon-btn" :disabled="!activeBrowserTab?.url" aria-label="Open externally" @click="openExternal">
        <Icon name="external" :size="14" />
      </button>
    </div>

    <!-- Active Comment Mode banner -->
    <div v-if="commentMode && activeBrowserTab?.url" class="br-cmt-bar small" role="status">
      <span class="dot live"></span>
      <span class="truncate grow">
        <strong>Comment mode</strong> · Click any element on the page to annotate it for AI
      </span>
      <button v-if="comments.length" type="button" class="btn sm primary" :disabled="sendingComments" @click="sendCommentsToChat(comments)">
        <Icon name="send" :size="12" /> Send {{ comments.length }} to chat
      </button>
      <button v-if="comments.length" type="button" class="btn sm quiet" @click="clearComments">Clear</button>
      <button type="button" class="btn sm quiet" @click="setCommentMode(false)">Done</button>
    </div>

    <!-- Navigation error banner -->
    <div v-if="activeBrowserTab?.webError" class="br-err-bar small" role="alert">
      <Icon name="warn" :size="13" />
      <span class="truncate grow">{{ activeBrowserTab.webError }}</span>
      <button class="btn sm quiet" @click="runBrowserNavAction('reload')">Retry</button>
    </div>

    <!-- Bookmarks bar -->
    <div v-if="bookmarks.length" class="bm-bar small">
      <button class="bm-chip" :class="{ on: !selectedFolder }" @click="selectedFolder = ''">All ({{ bookmarks.length }})</button>
      <button v-for="f in folders.slice(0, 6)" :key="f" class="bm-chip" :class="{ on: selectedFolder === f }" @click="selectedFolder = f">{{ f }}</button>
      <span class="bm-sep"></span>
      <button
        v-for="b in visibleBookmarks"
        :key="b.id"
        v-tip="b.url"
        class="bm-item"
        @click="navigate(b.url)"
        @contextmenu.prevent="bookmarkMenu($event, b)"
      >
        <Icon name="bookmark" :size="11" />
        <span class="truncate">{{ b.title }}</span>
      </button>
    </div>

    <!-- Browser viewport host -->
    <div ref="hostEl" class="br-stage">
      <div v-if="!activeBrowserTab?.url" class="br-home">
        <div class="br-home-inner">
          <Icon name="globe" :size="28" />
          <h2>Keystone Browser</h2>
          <p class="muted">
            {{ hasNativeBrowser ? 'Native WebView2 browser docked right beside your chat — with live screenshots, DevTools console/network capture, and trusted input for agents.' : 'Preview localhost apps or external URLs side-by-side next to your chat.' }}
          </p>

          <div class="br-section">
            <span class="small faint">Local dev servers</span>
            <div class="br-chips">
              <button v-for="p in LOCAL_PRESETS" :key="p.url" class="btn sm" @click="navigate(p.url)">{{ p.label }}</button>
            </div>
          </div>

          <div v-if="history.length" class="br-section">
            <span class="small faint">Recent sites</span>
            <div class="br-recent">
              <button v-for="h in history.slice(0, 8)" :key="h.url" class="panel br-card" @click="navigate(h.url)">
                <strong class="truncate">{{ h.title || hostTitle(h.url) }}</strong>
                <span class="small muted mono truncate">{{ h.url }}</span>
              </button>
            </div>
          </div>

          <div class="br-cta">
            <button class="btn primary" @click="openImportDialog"><Icon name="download" :size="14" /> Import bookmarks &amp; history from Chrome</button>
          </div>
        </div>
      </div>

      <iframe
        v-else-if="!hasNativeBrowser"
        :key="activeBrowserTab.id + ':' + browserState.frameKey"
        :src="activeBrowserTab.url"
        class="br-iframe"
        title="In-app browser"
      ></iframe>

      <div v-else class="br-native-placeholder small faint">
        {{ panels.browserDragging ? `Resizing browser (${panels.browserWidth} px)…` : browserOccluded ? 'Browser paused while menu or dialog is open…' : 'Loading ' + activeBrowserTab.url + '…' }}
      </div>
    </div>

    <!-- Selected element comment composer (sits cleanly below hostEl so WebView2 resizes above it) -->
    <section v-if="pickedEl" class="br-cmt-composer" aria-label="Annotate selected element">
      <div class="cmt-el-head small">
        <span class="chip accent mono">&lt;{{ pickedEl.label }}&gt;</span>
        <span class="faint num">{{ pickedEl.rect.width }}×{{ pickedEl.rect.height }}</span>
        <span v-if="pickedEl.text" class="muted truncate grow">"{{ pickedEl.text }}"</span>
        <span v-else class="faint mono truncate grow">{{ pickedEl.selector }}</span>
        <button type="button" class="icon-btn" aria-label="Cancel selection" @click="cancelPickedElement"><Icon name="x" :size="14" /></button>
      </div>
      <div class="cmt-sel-line mono faint truncate" :title="pickedEl.selector">{{ pickedEl.selector }}</div>
      <textarea
        ref="commentInputEl"
        v-model="commentDraft"
        class="field cmt-ta"
        rows="2"
        :placeholder="'Describe what to change, fix, or inspect on this element… (Enter to pin, ' + kbd('mod+enter') + ' to send to chat)'"
        @keydown="onCommentDraftKey"
      ></textarea>
      <div class="cmt-foot small">
        <label class="check">
          <input v-model="commentAttachShot" type="checkbox" />
          <span>Attach annotated screenshot</span>
        </label>
        <span class="grow"></span>
        <button type="button" class="btn sm quiet" @click="cancelPickedElement">Cancel</button>
        <button type="button" class="btn sm" :disabled="!commentDraft.trim()" @click="pinPickedComment(false)">
          <Icon name="pin" :size="12" /> Pin #{{ comments.length + 1 }}
        </button>
        <button type="button" class="btn sm primary" :disabled="!commentDraft.trim() || sendingComments" @click="pinPickedComment(true)">
          <Icon name="send" :size="12" /> Send to chat
        </button>
      </div>
    </section>

    <!-- In-pane Console, Network, Lighthouse & Comments drawer (sits below hostEl so WebView2 resizes cleanly above it) -->
    <section v-if="inspectorOpen && activeBrowserTab?.url" class="br-insp">
      <header class="br-insp-head small">
        <button v-if="hasNativeBrowser" class="insp-tab" :class="{ on: inspectorTab === 'console' }" @click="inspectorTab = 'console'">
          Console <span v-if="activeBrowserTab.consoleErrors" class="insp-badge err">{{ activeBrowserTab.consoleErrors }}</span>
        </button>
        <button v-if="hasNativeBrowser" class="insp-tab" :class="{ on: inspectorTab === 'network' }" @click="inspectorTab = 'network'">
          Network <span v-if="activeBrowserTab.networkErrors" class="insp-badge warn">{{ activeBrowserTab.networkErrors }}</span>
        </button>
        <button class="insp-tab" :class="{ on: inspectorTab === 'lighthouse' }" @click="inspectorTab = 'lighthouse'">
          Lighthouse <span v-if="lhResult?.scores?.performance !== undefined" class="insp-badge" :class="lhScoreClass(lhResult.scores.performance)">{{ lhResult.scores.performance }}</span>
        </button>
        <button v-if="hasNativeBrowser" class="insp-tab" :class="{ on: inspectorTab === 'comments' }" @click="inspectorTab = 'comments'">
          Comments <span v-if="comments.length" class="insp-badge accent-b">{{ comments.length }}</span>
        </button>
        <span class="grow"></span>
        <template v-if="inspectorTab === 'comments'">
          <button type="button" class="btn sm" :class="{ primary: commentMode }" @click="toggleCommentMode">
            <Icon name="new-thread" :size="12" /> {{ commentMode ? 'Picking…' : 'Pick element' }}
          </button>
          <button v-if="comments.length" type="button" class="btn sm primary" :disabled="sendingComments" @click="sendCommentsToChat(comments)">
            <Icon name="send" :size="12" /> Send all ({{ comments.length }})
          </button>
          <button v-if="comments.length" v-tip="'Clear comments'" type="button" class="icon-btn" aria-label="Clear comments" @click="clearComments"><Icon name="trash" :size="13" /></button>
        </template>
        <template v-else-if="inspectorTab === 'lighthouse'">
          <button class="btn sm quiet" :class="{ active: lhPreset === 'mobile' }" :disabled="lhRunning" @click="lhPreset = 'mobile'">Mobile</button>
          <button class="btn sm quiet" :class="{ active: lhPreset === 'desktop' }" :disabled="lhRunning" @click="lhPreset = 'desktop'">Desktop</button>
          <button class="btn sm primary" :disabled="lhRunning" :class="{ busy: lhRunning }" @click="runLighthouse">
            <span v-if="lhRunning" class="spin sm"></span><Icon v-else name="gauge" :size="12" /> {{ lhRunning ? 'Auditing…' : 'Run audit' }}
          </button>
          <button v-if="lhResult?.report_url" v-tip="'Open official Lighthouse HTML report in a new tab'" class="btn sm quiet" @click="openFullLighthouseReport">Full report</button>
          <button v-if="lhResult" v-tip="'Send Lighthouse findings to agent composer'" class="btn sm quiet" @click="sendLighthouseToAgent"><Icon name="send" :size="12" /> Send</button>
        </template>
        <template v-else>
          <label v-if="inspectorTab === 'console'" class="check small">
            <input :checked="consoleFilter === 'error'" type="checkbox" @change="consoleFilter = ($event.target as HTMLInputElement).checked ? 'error' : 'all'" />
            <span>Errors only</span>
          </label>
          <label v-else class="check small">
            <input v-model="networkFailedOnly" type="checkbox" />
            <span>Failed only</span>
          </label>
          <button v-tip="'Send errors to agent composer'" class="btn sm quiet" @click="sendErrorsToAgent"><Icon name="send" :size="12" /> Send errors</button>
          <button v-tip="'Refresh'" class="icon-btn" aria-label="Refresh logs" @click="refreshInspector"><Icon name="refresh" :size="13" /></button>
          <button v-tip="'Clear'" class="icon-btn" aria-label="Clear logs" @click="clearInspector"><Icon name="trash" :size="13" /></button>
        </template>
        <button v-tip="'Close inspector'" class="icon-btn" aria-label="Close inspector" @click="toggleInspector"><Icon name="x" :size="14" /></button>
      </header>
      <div class="br-insp-body small" :class="{ mono: inspectorTab === 'console' || inspectorTab === 'network' }">
        <template v-if="inspectorTab === 'comments'">
          <p v-if="!comments.length" class="faint pad-sm">
            No UI comments pinned yet. Click <strong>Comment</strong> in the toolbar and click any element on the page to annotate it for AI.
          </p>
          <div v-for="c in comments" :key="c.id" class="cmt-item">
            <span class="cmt-pin num">{{ c.index }}</span>
            <div class="cmt-item-body grow">
              <div class="cmt-item-top">
                <strong class="mono">&lt;{{ c.label }}&gt;</strong>
                <span class="faint num">{{ c.rect.width }}×{{ c.rect.height }}</span>
                <span class="faint mono truncate">{{ c.selector }}</span>
              </div>
              <p class="cmt-note">{{ c.comment }}</p>
            </div>
            <div class="cmt-item-acts">
              <button type="button" v-tip="'Highlight element on page'" class="btn sm quiet" @click="locateComment(c)">Locate</button>
              <button type="button" v-tip="'Send this comment to chat'" class="icon-btn" aria-label="Send comment" @click="sendCommentsToChat([c])"><Icon name="send" :size="13" /></button>
              <button type="button" v-tip="'Remove comment'" class="icon-btn" aria-label="Remove comment" @click="removeComment(c.id)"><Icon name="trash" :size="13" /></button>
            </div>
          </div>
        </template>
        <template v-else-if="inspectorTab === 'console'">
          <p v-if="!consoleEntries.length" class="faint pad-sm">No console entries captured for this tab yet.</p>
          <div v-for="(c, idx) in consoleEntries" :key="idx" class="insp-row" :class="c.level">
            <span class="insp-lvl">{{ c.level }}</span>
            <span class="insp-msg">{{ c.text }}<span v-if="c.stack" class="insp-stack">{{ '\n' + c.stack }}</span></span>
          </div>
        </template>
        <template v-else-if="inspectorTab === 'network'">
          <p v-if="!networkEntries.length" class="faint pad-sm">No network requests captured for this tab yet.</p>
          <div v-for="n in networkEntries" :key="n.id + '-' + n.ts" class="insp-row" :class="{ error: n.failed || n.status >= 400 }">
            <span class="insp-st num">{{ n.status || (n.failed ? 'ERR' : '…') }}</span>
            <span class="insp-meth">{{ n.method }}</span>
            <span class="truncate grow">{{ n.url }}</span>
            <span class="faint num">{{ n.error_text || (n.duration_ms + 'ms') }}</span>
          </div>
        </template>
        <div v-else class="lh-body">
          <p v-if="lhError" class="lh-err">{{ lhError }}</p>
          <p v-else-if="lhRunning && !lhResult" class="faint pad-sm">Running headless Lighthouse ({{ lhPreset }}) on {{ activeBrowserTab.url }}…</p>
          <p v-else-if="!lhResult" class="faint pad-sm">Click <strong>Run audit</strong> to measure Performance, Core Web Vitals, Accessibility, Best Practices, and SEO for the current page.</p>
          <template v-else>
            <div class="lh-scores">
              <div v-for="[k, lbl] in [['performance', 'Performance'], ['accessibility', 'Accessibility'], ['best-practices', 'Best Practices'], ['seo', 'SEO']]" :key="k" class="lh-card" :class="lhScoreClass(lhResult.scores?.[k])">
                <span class="lh-num num">{{ lhResult.scores?.[k] ?? '—' }}</span>
                <span class="lh-lbl">{{ lbl }}</span>
              </div>
              <div class="lh-cwv">
                <span v-for="[k, lbl] in [['lcp', 'LCP'], ['cls', 'CLS'], ['tbt', 'TBT'], ['fcp', 'FCP'], ['si', 'SI']]" :key="k" v-show="lhResult.metrics?.[k]?.display" class="chip num">
                  <strong>{{ lbl }}</strong> {{ lhResult.metrics?.[k]?.display }}
                </span>
              </div>
            </div>
            <div v-if="lhResult.issues?.length" class="lh-issues">
              <div v-for="it in lhResult.issues" :key="it.category + ':' + it.id" class="lh-issue">
                <span class="insp-badge" :class="lhScoreClass(it.score)">{{ it.score }}</span>
                <span class="lh-cat">{{ it.category }}</span>
                <span class="lh-title">{{ it.title }}</span>
                <span v-if="it.display" class="faint num">{{ it.display }}</span>
              </div>
            </div>
            <p v-else class="faint pad-sm">No failing audits detected in this run.</p>
          </template>
        </div>
      </div>
    </section>

    <!-- Chrome Import native <dialog> -->
    <dialog ref="importDlg" class="imp-dlg" closedby="any" aria-labelledby="imp-title" @close="browserState.importOpen = false">
      <div class="imp-head">
        <h1 id="imp-title">Import from Google Chrome</h1>
        <button type="button" class="icon-btn" aria-label="Close" @click="closeImportDialog"><Icon name="x" :size="16" /></button>
      </div>
      <div class="imp-body">
        <p class="small muted">
          Imports your Chrome bookmarks and recent visited URLs into Keystone's browser bar and address autocomplete. Chrome's encrypted cookies and passwords are never touched; sign-ins inside Keystone's browser persist in its own WebView2 profile.
        </p>

        <div class="imp-checks">
          <label class="check"><input v-model="importBookmarks" type="checkbox" /> <span>Bookmarks</span></label>
          <label class="check"><input v-model="importHistory" type="checkbox" /> <span>Recent history (last 250 URLs)</span></label>
        </div>

        <div v-if="!chromeFound || !chromeProfiles.length" class="panel empty-imp small muted">
          No local Chrome profiles were found on this machine.
        </div>
        <div v-else class="imp-profiles">
          <div v-for="p in chromeProfiles" :key="p.dir" class="panel imp-prof">
            <div class="grow">
              <strong>{{ p.name }}</strong>
              <span class="small muted block-text mono">{{ p.dir }} · {{ p.bookmark_count }} bookmarks{{ p.has_history ? ' · history available' : '' }}</span>
            </div>
            <button
              class="btn sm primary"
              :disabled="(!importBookmarks && !importHistory) || !!importingProfile"
              :class="{ busy: importingProfile === p.dir }"
              @click="runChromeImport(p)"
            >
              <span v-if="importingProfile === p.dir" class="spin"></span>Import
            </button>
          </div>
        </div>
      </div>
    </dialog>
  </div>
</template>

<style scoped>
.br {
  container-type: inline-size;
  container-name: br;
  display: flex;
  flex-direction: column;
  height: 100%;
  min-width: 0;
  min-height: 0;
  background: var(--page);
}
.grow {
  flex: 1;
  min-width: 0;
}
.br-tabs {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 38px;
  padding: 0 8px 0 6px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
}
.br-strip {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 3px;
  overflow-x: auto;
  scrollbar-width: none;
}
.br-tab-acts {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
}
.em-chip {
  cursor: pointer;
  border: 0;
}
.br-tab {
  display: flex;
  align-items: center;
  gap: 6px;
  max-width: 190px;
  height: 30px;
  padding: 0 4px 0 10px;
  border-radius: var(--r-sm);
  border: 1px solid transparent;
  color: var(--ink-2);
  font-size: 12.5px;
  cursor: pointer;
}
.br-tab:hover {
  background: var(--hover);
}
.br-tab.on {
  background: var(--surface);
  border-color: var(--line);
  color: var(--ink);
}
.tab-err-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--bad, #e5534b);
  flex: none;
}
.br-x {
  width: 20px;
  height: 20px;
}
.br-mute {
  width: 20px;
  height: 20px;
  flex: none;
  opacity: 0;
  transition: opacity var(--t-fast) ease;
}
.br-tab:hover .br-mute,
.br-tab.on .br-mute,
.br-mute:focus-visible,
.br-mute.on {
  opacity: 1;
}
.br-mute.on {
  color: var(--warn);
}
.br-nav {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 6px 8px;
  border-bottom: 1px solid var(--line);
  background: var(--surface);
}
.omnibox-wrap {
  position: relative;
  flex: 1;
  min-width: 0;
}
.omnibox {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 32px;
  padding: 0 9px;
  border-radius: var(--r-md);
  border: 1px solid var(--line);
  background: var(--sunken);
}
.omnibox:focus-within {
  border-color: var(--accent);
}
.omnibox input {
  flex: 1;
  min-width: 0;
  border: 0;
  outline: 0;
  background: transparent;
  color: var(--ink);
  font-size: 13px;
}
.sugg {
  position: absolute;
  top: calc(100% + 4px);
  left: 0;
  right: 0;
  z-index: 40;
  max-height: 280px;
  overflow-y: auto;
  padding: 4px;
  display: flex;
  flex-direction: column;
  gap: 2px;
  box-shadow: var(--shadow-lg);
}
.sugg-row {
  display: grid;
  grid-template-columns: 16px minmax(0, 1fr) minmax(0, 1fr);
  gap: 8px;
  align-items: center;
  padding: 6px 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink);
  text-align: left;
  cursor: pointer;
}
.sugg-row:hover {
  background: var(--hover);
}
.icon-btn.star {
  color: var(--accent-strong);
}
.insp-toggle.has-err {
  color: var(--bad, #e5534b);
}
.insp-toggle.active {
  background: var(--selected);
}
.comment-toggle.active {
  background: var(--accent-wash);
  color: var(--accent-strong);
  border-color: color-mix(in srgb, var(--accent) 45%, transparent);
}
.cmt-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 16px;
  height: 16px;
  padding: 0 4px;
  border-radius: 99px;
  background: var(--accent);
  color: var(--on-accent);
  font-size: 10.5px;
  font-weight: 700;
}
.br-cmt-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 5px 10px;
  background: color-mix(in srgb, var(--accent-wash) 70%, var(--surface));
  border-bottom: 1px solid color-mix(in srgb, var(--accent) 30%, var(--line));
}
.br-cmt-composer {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 10px 12px;
  border-top: 1px solid color-mix(in srgb, var(--accent) 45%, var(--line));
  background: var(--surface);
}
.cmt-el-head {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.cmt-sel-line {
  font-size: 11.5px;
}
.cmt-ta {
  width: 100%;
  resize: none;
  font-size: 13px;
}
.cmt-foot {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.cmt-item {
  display: flex;
  align-items: flex-start;
  gap: 9px;
  padding: 8px 10px;
  border-bottom: 1px solid var(--line);
}
.cmt-pin {
  flex: none;
  width: 20px;
  height: 20px;
  border-radius: 99px;
  background: var(--accent);
  color: var(--on-accent);
  font-size: 11px;
  font-weight: 800;
  display: inline-grid;
  place-items: center;
  margin-top: 1px;
}
.cmt-item-body {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.cmt-item-top {
  display: flex;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
}
.cmt-note {
  margin: 0;
  color: var(--ink);
  line-height: 1.4;
}
.cmt-item-acts {
  display: flex;
  align-items: center;
  gap: 2px;
  flex: none;
}
.insp-badge.accent-b {
  background: var(--accent-wash);
  color: var(--accent-strong);
}
.br-err-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 5px 10px;
  background: color-mix(in srgb, var(--bad, #e5534b) 14%, var(--surface));
  color: var(--bad, #e5534b);
  border-bottom: 1px solid var(--line);
}
.bm-bar {
  display: flex;
  align-items: center;
  gap: 4px;
  height: 32px;
  padding: 0 8px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
  overflow-x: auto;
  scrollbar-width: none;
}
.bm-chip,
.bm-item {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 160px;
  height: 24px;
  padding: 0 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  cursor: pointer;
}
.bm-chip:hover,
.bm-item:hover {
  background: var(--hover);
  color: var(--ink);
}
.bm-chip.on {
  background: var(--selected);
  color: var(--ink);
  font-weight: 600;
}
.bm-sep {
  width: 1px;
  height: 16px;
  background: var(--line);
  margin: 0 4px;
  flex: none;
}
.br-stage {
  position: relative;
  flex: 1;
  min-height: 0;
  background: var(--surface);
}
.br-iframe {
  width: 100%;
  height: 100%;
  border: 0;
  background: #fff;
}
.br-native-placeholder {
  display: grid;
  place-items: center;
  height: 100%;
  padding: 16px;
  text-align: center;
}
.br-insp {
  flex: none;
  height: 210px;
  display: flex;
  flex-direction: column;
  border-top: 1px solid var(--line);
  background: var(--page);
}
.br-insp-head {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 34px;
  padding: 0 8px;
  border-bottom: 1px solid var(--line);
  background: var(--surface);
}
.insp-tab {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}
.insp-tab.on {
  background: var(--selected);
  color: var(--ink);
}
.insp-badge {
  padding: 0 5px;
  border-radius: 10px;
  font-size: 10.5px;
  line-height: 16px;
}
.insp-badge.err,
.insp-badge.bad {
  background: color-mix(in srgb, var(--bad, #e5534b) 20%, transparent);
  color: var(--bad, #e5534b);
}
.insp-badge.good {
  background: color-mix(in srgb, var(--good, #3fb950) 20%, transparent);
  color: var(--good, #3fb950);
}
.insp-badge.warn {
  background: var(--warn-wash);
  color: var(--warn);
}
.lh-body {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 8px 10px;
}
.lh-err {
  color: var(--bad, #e5534b);
  margin: 0;
}
.lh-scores {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}
.lh-card {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 9px;
  border-radius: var(--r-md);
  border: 1px solid var(--line);
  background: var(--surface);
}
.lh-card.good {
  border-color: color-mix(in srgb, var(--good, #3fb950) 45%, var(--line));
}
.lh-card.warn {
  border-color: color-mix(in srgb, var(--warn) 45%, var(--line));
}
.lh-card.bad {
  border-color: color-mix(in srgb, var(--bad, #e5534b) 45%, var(--line));
}
.lh-num {
  font-weight: 700;
  font-size: 14px;
}
.lh-card.good .lh-num {
  color: var(--good, #3fb950);
}
.lh-card.warn .lh-num {
  color: var(--warn);
}
.lh-card.bad .lh-num {
  color: var(--bad, #e5534b);
}
.lh-lbl {
  font-size: 11.5px;
  color: var(--ink-2);
}
.lh-cwv {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.lh-issues {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.lh-issue {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 3px 0;
  border-bottom: 1px solid color-mix(in srgb, var(--line) 45%, transparent);
}
.lh-cat {
  font-size: 10.5px;
  text-transform: uppercase;
  color: var(--ink-3);
  width: 82px;
  flex: none;
}
.lh-title {
  flex: 1;
  min-width: 0;
}
.br-insp-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 4px 0;
}
.pad-sm {
  padding: 10px 12px;
  margin: 0;
}
.insp-row {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 4px 10px;
  border-bottom: 1px solid color-mix(in srgb, var(--line) 50%, transparent);
  line-height: 1.4;
}
.insp-row.error,
.insp-row.exception {
  background: color-mix(in srgb, var(--bad, #e5534b) 8%, transparent);
  color: var(--bad, #e5534b);
}
.insp-row.warn {
  background: color-mix(in srgb, var(--warn) 8%, transparent);
  color: var(--warn);
}
.insp-lvl,
.insp-st,
.insp-meth {
  flex: none;
  font-size: 11px;
  text-transform: uppercase;
  opacity: 0.8;
}
.insp-lvl {
  width: 58px;
}
.insp-st {
  width: 34px;
}
.insp-meth {
  width: 44px;
}
.insp-msg {
  flex: 1;
  min-width: 0;
  white-space: pre-wrap;
  word-break: break-word;
}
.insp-stack {
  opacity: 0.72;
  font-size: 11px;
}
.br-home {
  height: 100%;
  overflow-y: auto;
  display: grid;
  place-items: center;
  padding: 24px 20px;
}
.br-home-inner {
  max-width: 640px;
  width: 100%;
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.br-section {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.br-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.br-recent {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
  gap: 8px;
}
.br-card {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 9px 11px;
  text-align: left;
  cursor: pointer;
  border: 1px solid var(--line);
}
.br-card:hover {
  border-color: var(--line-strong);
  background: var(--hover);
}
.br-cta {
  margin-top: 4px;
}
.imp-dlg {
  padding: 0;
  border: 1px solid var(--line-strong);
  border-radius: var(--r-lg);
  background: var(--surface);
  color: var(--ink);
  width: min(520px, 92vw);
  box-shadow: var(--shadow-lg);
}
.imp-dlg:modal {
  overscroll-behavior: contain;
}
.imp-dlg::backdrop {
  background: var(--scrim);
  overflow: hidden;
  overscroll-behavior: contain;
}
.imp-dlg[open] {
  display: flex;
  flex-direction: column;
}
.imp-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 14px 14px 12px 18px;
  border-bottom: 1px solid var(--line);
}
.imp-head h1 {
  font-size: 16px;
  margin: 0;
}
.imp-body {
  padding: 16px 18px 18px;
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.imp-checks {
  display: flex;
  gap: 16px;
}
.check {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-size: 13px;
  cursor: pointer;
}
.imp-profiles {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.imp-prof {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px 12px;
}
.block-text {
  display: block;
}
.empty-imp {
  padding: 16px;
  text-align: center;
}

/* Container-aware toolbar: collapse text labels when docked narrow beside chat */
@container br (max-width: 680px) {
  .br-lbl {
    display: none;
  }
  .br-tab {
    max-width: 140px;
  }
}
</style>
