<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { api, qs } from '../api'
import { state, addProject, createProject, project, selectProject, toast } from '../store'
import { copyText, kbd, openMenu, overlays } from '../ui'
import Icon from './Icon.vue'
import Modal from './Modal.vue'

const emit = defineEmits<{ close: [] }>()

interface BrowseDir {
  name: string
  path: string
  is_repo?: boolean
  modified_ms?: number
}
interface QuickPlace {
  label: string
  path: string
  kind: 'dev' | 'home' | 'desktop' | 'documents' | 'downloads'
}
interface BrowseListing {
  path: string
  parent?: string | null
  dirs: BrowseDir[]
  roots: string[]
  places?: QuickPlace[]
  home: string
  is_repo: boolean
}
interface KnownProject {
  path: string
  name: string
  sessions: number
  last: string
  is_repo?: boolean
  is_scratch?: boolean
}
interface SearchHit {
  name: string
  path: string
  is_repo: boolean
  sessions?: number
  last?: string
  addedId?: string
  source: 'added' | 'recent' | 'disk' | 'path'
}

const isWin = /win/i.test(navigator.platform || navigator.userAgent)
const mode = ref<'open' | 'create'>(overlays.pickerMode || 'open')
const activeView = ref<'recent' | 'browse'>('recent')

const listing = ref<BrowseListing | null>(null)
const known = ref<KnownProject[] | null>(null)
const loading = ref(false)
const busy = ref('')
const nativeBusy = ref(false)

// Search
const query = ref('')
const diskHits = ref<{ name: string; path: string; is_repo?: boolean }[]>([])
const searchingDisk = ref(false)
const searchInput = ref<HTMLInputElement | null>(null)
let searchTimer = 0
let searchSeq = 0

// Recent filters
const recentSort = ref<'recent' | 'sessions'>('recent')
const showScratch = ref(false)

// Browser controls
const editingPath = ref(false)
const pathInput = ref('')
const pathError = ref('')
const pathInputEl = ref<HTMLInputElement | null>(null)
const navHistory = ref<string[]>([])
const gitOnly = ref(false)
const showCreateBrowser = ref(false)

// Keyboard selection
const selIndex = ref(0)
const listEl = ref<HTMLElement | null>(null)

// New project form
const nameInput = ref<HTMLInputElement | null>(null)
const draft = reactive({
  name: '',
  gitInit: true,
  readme: true,
  gitignore: true,
})

// ---- path helpers -------------------------------------------------------------------------

function normPath(p: string): string {
  return p.replace(/[\\/]+$/, '').replace(/\\/g, '/').toLowerCase()
}

function parentOf(p: string): string {
  const trimmed = p.replace(/[\\/]+$/, '')
  const idx = Math.max(trimmed.lastIndexOf('\\'), trimmed.lastIndexOf('/'))
  if (idx <= 0) return ''
  const up = trimmed.slice(0, idx)
  return /^[A-Za-z]:$/.test(up) ? up + '\\' : up
}

function baseName(p: string): string {
  const trimmed = p.replace(/[\\/]+$/, '')
  const idx = Math.max(trimmed.lastIndexOf('\\'), trimmed.lastIndexOf('/'))
  return idx >= 0 ? trimmed.slice(idx + 1) || trimmed : trimmed
}

function joinPath(dir: string, child: string): string {
  if (!dir) return child
  const sep = dir.includes('\\') ? '\\' : '/'
  const cleanDir = dir.endsWith('\\') || dir.endsWith('/') ? dir : dir + sep
  return cleanDir + child
}

function prettyPath(p: string): string {
  const home = listing.value?.home || ''
  if (home && p.toLowerCase().startsWith(home.toLowerCase())) {
    const rest = p.slice(home.length)
    if (!rest || rest.startsWith('\\') || rest.startsWith('/')) {
      return '~' + rest.replace(/\\/g, '/')
    }
  }
  return p.replace(/\\/g, '/')
}

function shortDate(iso: string): string {
  if (!iso || iso.length < 10) return ''
  const dt = new Date(iso.slice(0, 10) + 'T12:00:00')
  if (Number.isNaN(dt.getTime())) return iso
  const now = new Date()
  const diffDays = Math.round((now.getTime() - dt.getTime()) / 86_400_000)
  if (diffDays <= 0) return 'Today'
  if (diffDays === 1) return 'Yesterday'
  if (diffDays < 7) return `${diffDays}d ago`
  return dt.toLocaleDateString(undefined, { month: 'short', day: 'numeric' })
}

function highlightParts(text: string, q: string): { text: string; hit: boolean }[] {
  const needle = q.trim()
  if (!needle) return [{ text, hit: false }]
  const idx = text.toLowerCase().indexOf(needle.toLowerCase())
  if (idx < 0) return [{ text, hit: false }]
  return [
    ...(idx > 0 ? [{ text: text.slice(0, idx), hit: false }] : []),
    { text: text.slice(idx, idx + needle.length), hit: true },
    ...(idx + needle.length < text.length ? [{ text: text.slice(idx + needle.length), hit: false }] : []),
  ]
}

function placeIcon(kind: QuickPlace['kind']): string {
  switch (kind) {
    case 'dev':
      return 'code'
    case 'desktop':
      return 'monitor'
    case 'documents':
      return 'file-text'
    case 'downloads':
      return 'download'
    default:
      return 'folder'
  }
}

const addedByPath = computed(() => {
  const m = new Map<string, string>()
  for (const p of state.projects) m.set(normPath(p.path), p.id)
  return m
})

const breadcrumbs = computed<{ label: string; path: string }[]>(() => {
  const raw = listing.value?.path || ''
  if (!raw) return []
  const winDrive = raw.match(/^([A-Za-z]:)[\\/]?/)
  if (winDrive) {
    const drive = winDrive[1]
    const rest = raw.slice(winDrive[0].length).split(/[\\/]+/).filter(Boolean)
    const out: { label: string; path: string }[] = [{ label: drive, path: drive + '\\' }]
    let acc = drive + '\\'
    for (const seg of rest) {
      acc = joinPath(acc, seg)
      out.push({ label: seg, path: acc })
    }
    return out
  }
  const parts = raw.split('/').filter(Boolean)
  const out: { label: string; path: string }[] = [{ label: '/', path: '/' }]
  let acc = ''
  for (const seg of parts) {
    acc += '/' + seg
    out.push({ label: seg, path: acc })
  }
  return out
})

const quickPlaces = computed<QuickPlace[]>(() => {
  if (listing.value?.places?.length) return listing.value.places
  if (listing.value?.home) return [{ label: 'Home', path: listing.value.home, kind: 'home' }]
  return []
})

// ---- Recent & Browse computed lists -------------------------------------------------------

const scratchCount = computed(() => (known.value || []).filter((k) => k.is_scratch).length)
const cleanKnownCount = computed(() => (known.value || []).filter((k) => !k.is_scratch).length)

const visibleRecent = computed<KnownProject[]>(() => {
  const all = known.value || []
  const filtered = showScratch.value ? all : all.filter((k) => !k.is_scratch)
  const copy = [...filtered]
  if (recentSort.value === 'sessions') {
    copy.sort((a, b) => b.sessions - a.sessions || (b.last || '').localeCompare(a.last || ''))
  } else {
    copy.sort((a, b) => (b.last || '').localeCompare(a.last || '') || b.sessions - a.sessions)
  }
  return copy
})

const dirHasRepos = computed(() => (listing.value?.dirs || []).some((d) => d.is_repo))
const visibleDirs = computed<BrowseDir[]>(() => {
  const dirs = listing.value?.dirs || []
  return gitOnly.value && dirHasRepos.value ? dirs.filter((d) => d.is_repo) : dirs
})

const looksLikePath = computed(() => {
  const t = query.value.trim()
  return t.length >= 2 && (/^[A-Za-z]:[\\/]/.test(t) || t.startsWith('~/') || t.startsWith('~\\') || t.startsWith('/'))
})

const searchResults = computed<SearchHit[]>(() => {
  const q = query.value.trim().toLowerCase()
  if (!q) return []
  const seen = new Set<string>()
  const scored: { score: number; item: SearchHit }[] = []

  const scoreStr = (name: string, path: string, isRepo: boolean, boost: number) => {
    const nl = name.toLowerCase()
    const pl = path.toLowerCase()
    let s = 0
    if (nl === q) s = 140
    else if (nl.startsWith(q)) s = 110
    else if (nl.includes(q)) s = 80
    else if (pl.includes(q)) s = 35
    if (!s) return 0
    return s + boost + (isRepo ? 16 : 0)
  }

  for (const p of state.projects) {
    const k = normPath(p.path)
    const sc = scoreStr(p.name, p.path, true, 12)
    if (sc && !seen.has(k)) {
      seen.add(k)
      scored.push({ score: sc, item: { name: p.name, path: p.path, is_repo: true, addedId: p.id, source: 'added' } })
    }
  }
  for (const r of known.value || []) {
    const k = normPath(r.path)
    const sc = scoreStr(r.name, r.path, !!r.is_repo, r.is_scratch ? -25 : 10)
    if (sc > 0 && !seen.has(k)) {
      seen.add(k)
      scored.push({
        score: sc,
        item: {
          name: r.name,
          path: r.path,
          is_repo: !!r.is_repo,
          sessions: r.sessions,
          last: r.last,
          addedId: addedByPath.value.get(k),
          source: 'recent',
        },
      })
    }
  }
  for (const d of listing.value?.dirs || []) {
    const k = normPath(d.path)
    const sc = scoreStr(d.name, d.path, !!d.is_repo, 6)
    if (sc && !seen.has(k)) {
      seen.add(k)
      scored.push({
        score: sc,
        item: { name: d.name, path: d.path, is_repo: !!d.is_repo, addedId: addedByPath.value.get(k), source: 'disk' },
      })
    }
  }
  for (const d of diskHits.value) {
    const k = normPath(d.path)
    const sc = scoreStr(d.name, d.path, !!d.is_repo, 0)
    if (sc && !seen.has(k)) {
      seen.add(k)
      scored.push({
        score: sc,
        item: { name: d.name, path: d.path, is_repo: !!d.is_repo, addedId: addedByPath.value.get(k), source: 'disk' },
      })
    }
  }

  scored.sort((a, b) => b.score - a.score || a.item.name.localeCompare(b.item.name))
  const out = scored.slice(0, 32).map((x) => x.item)
  if (looksLikePath.value) {
    const raw = query.value.trim()
    out.unshift({ name: baseName(raw) || raw, path: raw, is_repo: false, source: 'path' })
  }
  return out
})

const activeRowCount = computed(() => {
  if (mode.value !== 'open') return 0
  if (query.value.trim()) return searchResults.value.length
  if (activeView.value === 'recent') return visibleRecent.value.length
  return visibleDirs.value.length
})

const currentFolderAddedId = computed(() => (listing.value?.path ? addedByPath.value.get(normPath(listing.value.path)) || '' : ''))
const currentFolderName = computed(() => (listing.value?.path ? baseName(listing.value.path) : ''))

// ---- Create project validation ------------------------------------------------------------

const cleanName = computed(() => draft.name.trim())

const nameError = computed(() => {
  const n = cleanName.value
  if (!n) return ''
  if (n === '.' || n === '..' || /[\\/\0]/.test(n)) return 'Use a single folder name without slashes.'
  if (n.endsWith('.') || /[<>:"|?*]/.test(n)) return 'Contains characters not allowed in folder names.'
  const existing = (listing.value?.dirs || []).some((d) => d.name.toLowerCase() === n.toLowerCase())
  if (existing) return `A folder named "${n}" already exists in this location.`
  return ''
})

const previewPath = computed(() => {
  const base = listing.value?.path || pathInput.value.trim()
  if (!base) return ''
  return cleanName.value ? joinPath(base, cleanName.value) : base
})

const canCreate = computed(() => !!cleanName.value && !nameError.value && !!listing.value?.path && !busy.value)

// ---- Actions ------------------------------------------------------------------------------

async function openDir(path?: string, pushHistory = true) {
  loading.value = true
  pathError.value = ''
  const prev = listing.value?.path
  try {
    const nextListing: BrowseListing = await api.get('browse' + qs({ path }))
    if (pushHistory && prev && normPath(prev) !== normPath(nextListing.path)) {
      navHistory.value.push(prev)
      if (navHistory.value.length > 30) navHistory.value.shift()
    }
    listing.value = nextListing
    pathInput.value = nextListing.path
    editingPath.value = false
    gitOnly.value = false
    selIndex.value = 0
  } catch (e: any) {
    const msg = e?.message || 'Could not open folder'
    if (editingPath.value) pathError.value = msg
    else toast(msg, 'error')
  } finally {
    loading.value = false
  }
}

function goBackDir() {
  const prev = navHistory.value.pop()
  if (prev) void openDir(prev, false)
}

function selectSidebarPlace(path: string) {
  query.value = ''
  activeView.value = 'browse'
  void openDir(path)
}

function selectSidebarRecent() {
  query.value = ''
  activeView.value = 'recent'
  selIndex.value = 0
}

function isSidebarActive(path: string): boolean {
  if (query.value.trim() || activeView.value !== 'browse' || !listing.value?.path) return false
  return normPath(listing.value.path) === normPath(path)
}

function startPathEdit() {
  if (!listing.value?.path) return
  pathInput.value = listing.value.path
  pathError.value = ''
  editingPath.value = true
  nextTick(() => {
    pathInputEl.value?.focus()
    pathInputEl.value?.select()
  })
}

async function choose(path: string) {
  if (busy.value) return
  const existing = addedByPath.value.get(normPath(path))
  if (existing) {
    await selectProject(existing)
    emit('close')
    return
  }
  busy.value = path
  try {
    const p = await addProject(path)
    toast(`Added ${p.name}`, 'success')
    emit('close')
  } catch (e: any) {
    toast(e?.message || 'Could not add folder', 'error')
  } finally {
    busy.value = ''
  }
}

async function pickNative() {
  if (nativeBusy.value || busy.value) return
  nativeBusy.value = true
  try {
    const r = await api.post('browse/native', { initial: listing.value?.path || '' })
    if (r?.path) {
      if (mode.value === 'create') {
        await openDir(r.path)
        showCreateBrowser.value = false
        nextTick(() => nameInput.value?.focus())
      } else {
        await choose(r.path)
      }
    }
  } catch (e: any) {
    toast(e?.message || 'Could not open system folder picker', 'error')
  } finally {
    nativeBusy.value = false
  }
}

async function submitCreate() {
  if (!canCreate.value || !listing.value?.path) return
  busy.value = 'create'
  try {
    const p = await createProject({
      parent: listing.value.path,
      name: cleanName.value,
      git_init: draft.gitInit,
      readme: draft.readme,
      gitignore: draft.gitignore,
    })
    toast(`Created ${p.name}`, 'success')
    emit('close')
  } catch (e: any) {
    toast(e?.message || 'Could not create project', 'error')
  } finally {
    busy.value = ''
  }
}

function switchMode(next: 'open' | 'create') {
  mode.value = next
  overlays.pickerMode = next
  if (next === 'create') {
    showCreateBrowser.value = false
    if (activeView.value === 'recent') {
      const firstDev = listing.value?.places?.find((p) => p.kind === 'dev')
      if (firstDev) void openDir(firstDev.path, false)
    }
    nextTick(() => nameInput.value?.focus())
  } else {
    nextTick(() => searchInput.value?.focus())
  }
}

function browseInto(path: string) {
  query.value = ''
  activeView.value = 'browse'
  void openDir(path)
}

function rowMenu(e: MouseEvent, path: string, canBrowse: boolean) {
  const existing = addedByPath.value.get(normPath(path))
  openMenu(e, [
    mode.value === 'open'
      ? { label: existing ? 'Switch to project' : 'Add to Keystone', icon: 'check', run: () => choose(path) }
      : { label: 'Use as parent folder', icon: 'folder-plus', run: () => openDir(path) },
    canBrowse && { label: 'Browse contents', icon: 'folder', run: () => browseInto(path) },
    { sep: true },
    { label: 'Copy path', icon: 'copy', run: () => copyText(path, 'Path copied') },
  ])
}

// ---- Debounced disk folder search ---------------------------------------------------------

watch(query, (val) => {
  selIndex.value = 0
  window.clearTimeout(searchTimer)
  const q = val.trim()
  if (q.length < 2) {
    diskHits.value = []
    searchingDisk.value = false
    return
  }
  const seq = ++searchSeq
  searchingDisk.value = true
  searchTimer = window.setTimeout(async () => {
    try {
      const r = await api.get('browse/search' + qs({ q, base: listing.value?.path || '' }))
      if (seq === searchSeq) diskHits.value = Array.isArray(r?.items) ? r.items : []
    } catch {
      if (seq === searchSeq) diskHits.value = []
    } finally {
      if (seq === searchSeq) searchingDisk.value = false
    }
  }, 130)
})

// ---- Keyboard navigation inside modal -----------------------------------------------------

function scrollSelIntoView() {
  nextTick(() => {
    const el = listEl.value?.querySelector<HTMLElement>('[data-sel="true"]')
    el?.scrollIntoView({ block: 'nearest' })
  })
}

function onSheetKey(e: KeyboardEvent) {
  if (mode.value !== 'open') return

  const mod = e.ctrlKey || e.metaKey
  if (mod && e.key.toLowerCase() === 'l') {
    e.preventDefault()
    if (activeView.value !== 'browse') activeView.value = 'browse'
    startPathEdit()
    return
  }
  if (mod && e.key.toLowerCase() === 'f') {
    e.preventDefault()
    searchInput.value?.focus()
    searchInput.value?.select()
    return
  }

  // Let Escape clear search or cancel path edit before Modal closes the dialog.
  if (e.key === 'Escape') {
    if (editingPath.value) {
      e.preventDefault()
      e.stopPropagation()
      editingPath.value = false
      pathError.value = ''
      searchInput.value?.focus()
      return
    }
    if (query.value) {
      e.preventDefault()
      e.stopPropagation()
      query.value = ''
      searchInput.value?.focus()
      return
    }
    return
  }

  if (editingPath.value) return

  const count = activeRowCount.value
  if (e.key === 'ArrowDown' && count > 0) {
    e.preventDefault()
    selIndex.value = (selIndex.value + 1) % count
    scrollSelIntoView()
    return
  }
  if (e.key === 'ArrowUp' && count > 0) {
    e.preventDefault()
    selIndex.value = (selIndex.value - 1 + count) % count
    scrollSelIntoView()
    return
  }
  if (e.key === 'Enter' && count > 0) {
    const target = e.target as HTMLElement | null
    if (target?.tagName === 'BUTTON' && target !== searchInput.value) return
    e.preventDefault()
    if (query.value.trim()) {
      const hit = searchResults.value[selIndex.value]
      if (!hit) return
      if (hit.source === 'path') {
        void openDir(hit.path).then(() => {
          if (!pathError.value) {
            query.value = ''
            activeView.value = 'browse'
          }
        })
      } else {
        void choose(hit.path)
      }
      return
    }
    if (activeView.value === 'recent') {
      const item = visibleRecent.value[selIndex.value]
      if (item) void choose(item.path)
      return
    }
    const dir = visibleDirs.value[selIndex.value]
    if (dir) {
      if (e.shiftKey) void choose(dir.path)
      else void openDir(dir.path)
    }
    return
  }

  const typingInSearch = document.activeElement === searchInput.value && query.value.length > 0
  if (!typingInSearch && activeView.value === 'browse' && !query.value.trim()) {
    if (e.key === 'ArrowRight' && count > 0) {
      const dir = visibleDirs.value[selIndex.value]
      if (dir) {
        e.preventDefault()
        void openDir(dir.path)
      }
    } else if ((e.key === 'ArrowLeft' || (e.key === 'Backspace' && document.activeElement !== searchInput.value)) && listing.value?.parent) {
      e.preventDefault()
      void openDir(listing.value.parent)
    }
  }
}

watch(
  () => overlays.pickerMode,
  (m) => {
    mode.value = m
  },
)

onMounted(async () => {
  const initialDir = mode.value === 'create' && project.value?.path ? parentOf(project.value.path) : undefined
  const [_, knownRes] = await Promise.all([
    openDir(initialDir || undefined, false),
    api.get('projects/known').catch(() => []),
  ])
  known.value = Array.isArray(knownRes) ? knownRes : []

  // Start in Recent projects if clean projects exist; otherwise open the best dev place directly.
  if (mode.value === 'open') {
    const hasCleanRecent = known.value.some((k) => !k.is_scratch)
    if (hasCleanRecent) {
      activeView.value = 'recent'
    } else {
      activeView.value = 'browse'
      const firstDev = listing.value?.places?.find((p) => p.kind === 'dev')
      if (firstDev) void openDir(firstDev.path, false)
    }
    nextTick(() => searchInput.value?.focus())
  } else {
    // In Create mode, default to the user's dev folder if no current project parent was set.
    if (!initialDir) {
      const firstDev = listing.value?.places?.find((p) => p.kind === 'dev')
      if (firstDev) void openDir(firstDev.path, false)
    }
    nextTick(() => nameInput.value?.focus())
  }
})

onBeforeUnmount(() => {
  window.clearTimeout(searchTimer)
})
</script>

<template>
  <Modal bare :width="840" :label="mode === 'create' ? 'New project' : 'Add a project'" @close="emit('close')">
    <div class="fp" @keydown="onSheetKey">
      <!-- Top sheet bar -->
      <header class="fp-head">
        <div class="seg" role="tablist" aria-label="Project action">
          <button type="button" role="tab" :aria-selected="mode === 'open'" :aria-pressed="mode === 'open'" @click="switchMode('open')">
            Open folder
          </button>
          <button type="button" role="tab" :aria-selected="mode === 'create'" :aria-pressed="mode === 'create'" @click="switchMode('create')">
            New project
          </button>
        </div>

        <span class="grow"></span>

        <button
          type="button"
          class="btn sm quiet"
          :disabled="nativeBusy || !!busy"
          v-tip="'Choose a folder with your OS file picker'"
          @click="pickNative"
        >
          <span v-if="nativeBusy" class="spin sm"></span>
          <Icon v-else name="reveal" :size="14" />
          {{ isWin ? 'Explorer…' : 'System picker…' }}
        </button>

        <button type="button" class="icon-btn" aria-label="Close" @click="emit('close')">
          <Icon name="x" :size="16" />
        </button>
      </header>

      <!-- ================================================================ OPEN MODE -->
      <template v-if="mode === 'open'">
        <!-- Spotlight search well -->
        <div class="fp-search-bar">
          <Icon name="search" :size="16" class="fp-search-ic" />
          <input
            ref="searchInput"
            v-model="query"
            data-autofocus
            type="text"
            class="fp-search-in"
            placeholder="Search projects, git repos, or folders…"
            aria-label="Search projects and folders"
            spellcheck="false"
            autocomplete="off"
          />
          <span v-if="searchingDisk" class="spin sm"></span>
          <button v-else-if="query" type="button" class="icon-btn" aria-label="Clear search" @click="query = ''; searchInput?.focus()">
            <Icon name="x" :size="14" />
          </button>
          <span v-else class="fp-kbd-hints small faint">
            <kbd>↑</kbd><kbd>↓</kbd> navigate <kbd>↵</kbd> open
          </span>
        </div>

        <!-- Finder two-zone body -->
        <div class="fp-body">
          <!-- Left Places sidebar -->
          <aside class="fp-side" aria-label="Locations">
            <div class="fp-side-grp">
              <div class="fp-side-lbl">Discover</div>
              <button
                type="button"
                class="fp-side-row"
                :class="{ active: !query.trim() && activeView === 'recent' }"
                @click="selectSidebarRecent"
              >
                <Icon name="clock" :size="15" />
                <span class="truncate grow">Recent</span>
                <span v-if="cleanKnownCount" class="fp-cnt num">{{ cleanKnownCount }}</span>
              </button>
            </div>

            <div v-if="quickPlaces.length" class="fp-side-grp">
              <div class="fp-side-lbl">Places</div>
              <button
                v-for="pl in quickPlaces"
                :key="pl.path"
                type="button"
                class="fp-side-row"
                :class="{ active: isSidebarActive(pl.path) }"
                :title="pl.path"
                @click="selectSidebarPlace(pl.path)"
              >
                <Icon :name="placeIcon(pl.kind)" :size="15" />
                <span class="truncate">{{ pl.label }}</span>
              </button>
            </div>

            <div v-if="listing?.roots?.length" class="fp-side-grp">
              <div class="fp-side-lbl">{{ isWin ? 'Drives' : 'Root' }}</div>
              <button
                v-for="r in listing.roots"
                :key="r"
                type="button"
                class="fp-side-row"
                :class="{ active: isSidebarActive(r) }"
                @click="selectSidebarPlace(r)"
              >
                <Icon name="stack" :size="15" />
                <span class="truncate mono">{{ r }}</span>
              </button>
            </div>
          </aside>

          <!-- Main pane -->
          <section class="fp-main">
            <!-- A. Unified Search Results -->
            <template v-if="query.trim()">
              <div class="fp-subbar">
                <span class="small muted">
                  {{ searchResults.length }} {{ searchResults.length === 1 ? 'match' : 'matches' }}
                  <template v-if="searchingDisk"> · scanning folders…</template>
                </span>
              </div>

              <div ref="listEl" class="fp-list">
                <template v-if="searchResults.length">
                  <div
                    v-for="(hit, idx) in searchResults"
                    :key="hit.source + ':' + hit.path"
                    :data-sel="idx === selIndex"
                    class="fp-card-row"
                    :class="{ sel: idx === selIndex }"
                    role="button"
                    tabindex="-1"
                    @mouseenter="selIndex = idx"
                    @click="hit.source === 'path' ? browseInto(hit.path) : choose(hit.path)"
                    @contextmenu="rowMenu($event, hit.path, true)"
                  >
                    <span class="fp-tile" :class="{ repo: hit.is_repo }">
                      <Icon :name="hit.source === 'path' ? 'arrow' : hit.is_repo ? 'branch' : 'folder'" :size="15" />
                    </span>
                    <div class="fp-row-copy">
                      <div class="fp-row-top">
                        <span class="fp-row-name truncate">
                          <template v-if="hit.source === 'path'">Open folder </template>
                          <template v-for="(seg, si) in highlightParts(hit.name, query)" :key="si">
                            <mark v-if="seg.hit" class="hl">{{ seg.text }}</mark>
                            <template v-else>{{ seg.text }}</template>
                          </template>
                        </span>
                        <span v-if="hit.addedId" class="fp-tag good">Added</span>
                        <span v-else-if="hit.is_repo" class="fp-tag">Git</span>
                      </div>
                      <span class="fp-row-path mono truncate">{{ prettyPath(hit.path) }}</span>
                    </div>
                    <div class="fp-row-end">
                      <span v-if="busy === hit.path" class="spin sm"></span>
                      <template v-else>
                        <span v-if="hit.sessions" class="fp-meta faint small num">{{ hit.sessions }} {{ hit.sessions === 1 ? 'session' : 'sessions' }}</span>
                        <button
                          v-if="hit.source !== 'path'"
                          type="button"
                          class="icon-btn fp-hover-act"
                          v-tip="'Browse subfolders'"
                          aria-label="Browse subfolders"
                          @click.stop="browseInto(hit.path)"
                        >
                          <Icon name="chevron" :size="14" />
                        </button>
                        <span class="fp-cta-pill">
                          {{ hit.source === 'path' ? 'Browse' : hit.addedId ? 'Open' : 'Add' }}
                        </span>
                      </template>
                    </div>
                  </div>
                </template>
                <div v-else-if="!searchingDisk" class="fp-empty">
                  <Icon name="search" :size="22" />
                  <strong>No matching folders</strong>
                  <p class="small muted">Try another keyword, paste a full path, or choose a folder in {{ isWin ? 'Explorer' : 'Finder' }}.</p>
                  <button type="button" class="btn sm" @click="pickNative">
                    <Icon name="reveal" :size="13" /> Choose in {{ isWin ? 'Explorer' : 'Finder' }}…
                  </button>
                </div>
              </div>
            </template>

            <!-- B. Recent Projects -->
            <template v-else-if="activeView === 'recent'">
              <div class="fp-subbar">
                <div class="fp-pills" role="group" aria-label="Sort recent projects">
                  <button type="button" class="fp-mini-tab" :class="{ on: recentSort === 'recent' }" @click="recentSort = 'recent'">Recent</button>
                  <button type="button" class="fp-mini-tab" :class="{ on: recentSort === 'sessions' }" @click="recentSort = 'sessions'">Most used</button>
                </div>
                <span class="grow"></span>
                <button
                  v-if="scratchCount > 0"
                  type="button"
                  class="fp-mini-tab"
                  :class="{ on: showScratch }"
                  v-tip="'Toggle temporary scratch and worktree folders'"
                  @click="showScratch = !showScratch"
                >
                  {{ showScratch ? 'Hide' : 'Show' }} scratch ({{ scratchCount }})
                </button>
              </div>

              <div ref="listEl" class="fp-list">
                <template v-if="known === null">
                  <div class="fp-sk-list" aria-hidden="true">
                    <div v-for="i in 6" :key="i" class="fp-sk-row">
                      <span class="sk fp-sk-ic"></span>
                      <div class="fp-sk-lines">
                        <span class="sk" :style="{ width: 28 + ((i * 19) % 30) + '%' }"></span>
                        <span class="sk thin" :style="{ width: 52 + ((i * 17) % 32) + '%' }"></span>
                      </div>
                    </div>
                  </div>
                </template>

                <template v-else-if="visibleRecent.length">
                  <div
                    v-for="(k, idx) in visibleRecent"
                    :key="k.path"
                    :data-sel="idx === selIndex"
                    class="fp-card-row"
                    :class="{ sel: idx === selIndex, scratch: k.is_scratch }"
                    role="button"
                    tabindex="-1"
                    @mouseenter="selIndex = idx"
                    @click="choose(k.path)"
                    @contextmenu="rowMenu($event, k.path, true)"
                  >
                    <span class="fp-tile" :class="{ repo: k.is_repo }">
                      <Icon :name="k.is_repo ? 'branch' : 'folder'" :size="15" />
                    </span>
                    <div class="fp-row-copy">
                      <div class="fp-row-top">
                        <span class="fp-row-name truncate">{{ k.name }}</span>
                        <span v-if="addedByPath.has(normPath(k.path))" class="fp-tag good">Added</span>
                        <span v-else-if="k.is_repo" class="fp-tag">Git</span>
                        <span v-if="k.is_scratch" class="fp-tag dim">Scratch</span>
                      </div>
                      <span class="fp-row-path mono truncate" :title="k.path">{{ prettyPath(k.path) }}</span>
                    </div>
                    <div class="fp-row-end">
                      <span v-if="busy === k.path" class="spin sm"></span>
                      <template v-else>
                        <span class="fp-meta faint small num">
                          {{ k.sessions }} {{ k.sessions === 1 ? 'session' : 'sessions' }}<template v-if="shortDate(k.last)"> · {{ shortDate(k.last) }}</template>
                        </span>
                        <button
                          type="button"
                          class="icon-btn fp-hover-act"
                          v-tip="'Browse folder'"
                          aria-label="Browse folder"
                          @click.stop="browseInto(k.path)"
                        >
                          <Icon name="chevron" :size="14" />
                        </button>
                        <span class="fp-cta-pill">
                          {{ addedByPath.has(normPath(k.path)) ? 'Open' : 'Add' }}
                        </span>
                      </template>
                    </div>
                  </div>
                </template>

                <div v-else class="fp-empty">
                  <Icon name="folder" :size="22" />
                  <strong>No recent projects yet</strong>
                  <p class="small muted">Pick a place on the left, search by name above, or choose a folder directly.</p>
                  <div class="fp-empty-acts">
                    <button v-if="quickPlaces[0]" type="button" class="btn sm" @click="selectSidebarPlace(quickPlaces[0].path)">
                      Browse {{ quickPlaces[0].label }}
                    </button>
                    <button type="button" class="btn sm primary" @click="pickNative">
                      <Icon name="reveal" :size="13" /> Choose in {{ isWin ? 'Explorer' : 'Finder' }}…
                    </button>
                  </div>
                </div>
              </div>
            </template>

            <!-- C. Folder Browser -->
            <template v-else>
              <div class="fp-pathbar">
                <button
                  type="button"
                  class="icon-btn"
                  :disabled="!navHistory.length"
                  v-tip="'Back'"
                  aria-label="Back"
                  @click="goBackDir"
                >
                  <Icon name="arrow-left" :size="14" />
                </button>
                <button
                  type="button"
                  class="icon-btn"
                  :disabled="!listing?.parent"
                  v-tip="'Up one level  Backspace'"
                  aria-label="Up one level"
                  @click="listing?.parent && openDir(listing.parent)"
                >
                  <Icon name="undo" :size="14" />
                </button>

                <form v-if="editingPath" class="fp-path-form grow" @submit.prevent="openDir(pathInput)">
                  <input
                    ref="pathInputEl"
                    v-model="pathInput"
                    class="fp-path-in mono"
                    spellcheck="false"
                    aria-label="Folder path"
                    @blur="!pathError && (editingPath = false)"
                  />
                  <button type="submit" class="btn sm primary">Go</button>
                </form>
                <div v-else class="fp-crumbs grow" @dblclick="startPathEdit">
                  <template v-for="(c, ci) in breadcrumbs" :key="c.path">
                    <span v-if="ci > 0" class="fp-csep" aria-hidden="true">/</span>
                    <button
                      type="button"
                      class="fp-crumb"
                      :class="{ cur: ci === breadcrumbs.length - 1 }"
                      @click="ci < breadcrumbs.length - 1 ? openDir(c.path) : startPathEdit()"
                    >
                      {{ c.label }}
                    </button>
                  </template>
                </div>

                <button
                  v-if="dirHasRepos"
                  type="button"
                  class="fp-mini-tab"
                  :class="{ on: gitOnly }"
                  v-tip="'Show only Git repositories in this folder'"
                  @click="gitOnly = !gitOnly"
                >
                  <Icon name="branch" :size="12" /> Git
                </button>
                <button
                  v-if="!editingPath"
                  type="button"
                  class="icon-btn"
                  v-tip="'Edit path  ' + kbd('mod+l')"
                  aria-label="Edit path"
                  @click="startPathEdit"
                >
                  <Icon name="edit" :size="13" />
                </button>
              </div>
              <p v-if="pathError" class="fp-path-err small">{{ pathError }}</p>

              <div ref="listEl" class="fp-list" :class="{ dim: loading && listing }">
                <template v-if="listing">
                  <div
                    v-for="(d, idx) in visibleDirs"
                    :key="d.path"
                    :data-sel="idx === selIndex"
                    class="fp-dir-row"
                    :class="{ sel: idx === selIndex }"
                    role="button"
                    tabindex="-1"
                    @mouseenter="selIndex = idx"
                    @click="openDir(d.path)"
                    @contextmenu="rowMenu($event, d.path, true)"
                  >
                    <Icon :name="d.is_repo ? 'branch' : 'folder'" :size="15" class="fp-dir-ic" :class="{ repo: d.is_repo }" />
                    <span class="truncate grow">{{ d.name }}</span>
                    <span v-if="addedByPath.has(normPath(d.path))" class="fp-tag good">Added</span>
                    <span v-else-if="d.is_repo" class="fp-tag">Git</span>
                    <button
                      type="button"
                      class="fp-quick-add"
                      :disabled="!!busy"
                      @click.stop="choose(d.path)"
                    >
                      <span v-if="busy === d.path" class="spin sm"></span>
                      <template v-else>{{ addedByPath.has(normPath(d.path)) ? 'Open' : 'Add' }}</template>
                    </button>
                    <Icon name="chevron" :size="14" class="fp-dir-chev" />
                  </div>

                  <div v-if="!visibleDirs.length" class="fp-empty compact">
                    <Icon :name="listing.is_repo ? 'branch' : 'folder'" :size="20" />
                    <strong>{{ gitOnly ? 'No Git repositories here' : 'No subfolders here' }}</strong>
                    <p class="small muted">
                      {{ listing.is_repo ? 'This folder is already a Git repository ready to open.' : 'You can still add this folder or create a new project inside it.' }}
                    </p>
                  </div>
                </template>
                <div v-else class="fp-sk-list" aria-hidden="true">
                  <div v-for="i in 8" :key="i" class="fp-sk-row dense">
                    <span class="sk" :style="{ width: 32 + ((i * 23) % 42) + '%' }"></span>
                  </div>
                </div>
              </div>

              <!-- Browser footer -->
              <footer class="fp-foot">
                <div class="fp-foot-status truncate">
                  <Icon :name="listing?.is_repo ? 'branch' : 'folder'" :size="14" :class="{ repo: listing?.is_repo }" />
                  <span class="small" :class="listing?.is_repo ? 'good-txt' : 'muted'">
                    {{ !listing ? '' : listing.is_repo ? 'Git repository' : 'Folder' }}
                  </span>
                </div>
                <div class="fp-foot-acts">
                  <button type="button" class="btn sm quiet" :disabled="!listing" @click="switchMode('create')">
                    <Icon name="folder-plus" :size="13" /> New project here
                  </button>
                  <button
                    type="button"
                    class="btn sm primary"
                    :class="{ busy: busy === listing?.path }"
                    :disabled="!!busy || !listing"
                    @click="listing && choose(listing.path)"
                  >
                    <span v-if="busy === listing?.path" class="spin sm"></span>
                    {{ currentFolderAddedId ? 'Open' : 'Add' }} "{{ currentFolderName || 'folder' }}"
                  </button>
                </div>
              </footer>
            </template>
          </section>
        </div>
      </template>

      <!-- ================================================================ CREATE MODE -->
      <form v-else class="fp-create" @submit.prevent="submitCreate">
        <div class="fp-create-inner">
          <div class="fp-field-blk">
            <label class="lbl" for="new-proj-name">Project name</label>
            <input
              id="new-proj-name"
              ref="nameInput"
              v-model="draft.name"
              data-autofocus
              class="field fp-name-in mono"
              placeholder="my-app"
              autocomplete="off"
              spellcheck="false"
            />
            <p v-if="nameError" class="small err-text">{{ nameError }}</p>
            <p v-else-if="previewPath" class="small faint mono truncate fp-preview" :title="previewPath">
              Creates {{ prettyPath(previewPath) }}
            </p>
          </div>

          <div class="fp-field-blk">
            <div class="fp-loc-head">
              <label class="lbl" style="margin: 0">Location</label>
              <span class="grow"></span>
              <button type="button" class="fp-mini-tab" :class="{ on: showCreateBrowser }" @click="showCreateBrowser = !showCreateBrowser">
                <Icon name="folder" :size="12" /> {{ showCreateBrowser ? 'Hide folders' : 'Browse folders' }}
              </button>
              <button type="button" class="fp-mini-tab" :disabled="nativeBusy" @click="pickNative">
                <Icon name="reveal" :size="12" /> {{ isWin ? 'Explorer…' : 'Choose…' }}
              </button>
            </div>

            <div class="fp-loc-box mono truncate" :title="listing?.path || ''">
              {{ listing?.path ? prettyPath(listing.path) : 'Loading…' }}
            </div>

            <div v-if="quickPlaces.length" class="fp-place-chips">
              <button
                v-for="pl in quickPlaces"
                :key="pl.path"
                type="button"
                class="fp-chip"
                :class="{ on: listing?.path && normPath(listing.path) === normPath(pl.path) }"
                @click="openDir(pl.path)"
              >
                <Icon :name="placeIcon(pl.kind)" :size="12" /> {{ pl.label }}
              </button>
            </div>

            <!-- Collapsible inline folder browser for Create mode -->
            <div v-if="showCreateBrowser && listing" class="fp-inline-browser">
              <div class="fp-ib-bar">
                <button type="button" class="icon-btn" :disabled="!listing.parent" aria-label="Up" @click="listing.parent && openDir(listing.parent)">
                  <Icon name="undo" :size="13" />
                </button>
                <span class="small mono truncate muted grow">{{ prettyPath(listing.path) }}</span>
              </div>
              <div class="fp-ib-list">
                <button v-for="d in listing.dirs" :key="d.path" type="button" class="fp-ib-row" @click="openDir(d.path)">
                  <Icon :name="d.is_repo ? 'branch' : 'folder'" :size="14" />
                  <span class="truncate">{{ d.name }}</span>
                </button>
                <p v-if="!listing.dirs.length" class="faint small fp-ib-empty">No subfolders here.</p>
              </div>
            </div>
          </div>

          <div class="opts-card">
            <label class="opt-row">
              <div class="opt-info">
                <strong>Initialize Git repository</strong>
                <span class="small muted">Runs <span class="mono">git init -b main</span> for diffs, commits, and worktrees.</span>
              </div>
              <input v-model="draft.gitInit" class="switch" type="checkbox" role="switch" />
            </label>
            <label class="opt-row">
              <div class="opt-info">
                <strong>Create README.md</strong>
                <span class="small muted">Adds a starter heading file at the root.</span>
              </div>
              <input v-model="draft.readme" class="switch" type="checkbox" role="switch" />
            </label>
            <label class="opt-row">
              <div class="opt-info">
                <strong>Add .gitignore</strong>
                <span class="small muted">Ignores <span class="mono">.env</span> files, dependencies, and build output.</span>
              </div>
              <input v-model="draft.gitignore" class="switch" type="checkbox" role="switch" />
            </label>
          </div>
        </div>

        <footer class="fp-foot fp-create-foot">
          <button type="button" class="btn quiet" @click="emit('close')">Cancel</button>
          <button type="submit" class="btn primary" :class="{ busy: busy === 'create' }" :disabled="!canCreate">
            <span v-if="busy === 'create'" class="spin sm"></span>
            <Icon v-else name="folder-plus" :size="14" /> Create project
          </button>
        </footer>
      </form>
    </div>
  </Modal>
</template>

<style scoped>
.fp {
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
  border-radius: var(--r-lg);
}
.grow {
  flex: 1;
}

/* ---- Top bar ---- */
.fp-head {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 12px 14px 12px 16px;
  border-bottom: 1px solid var(--line);
  background: var(--surface);
}

/* ---- Spotlight search bar ---- */
.fp-search-bar {
  display: flex;
  align-items: center;
  gap: 10px;
  height: 46px;
  padding: 0 14px 0 16px;
  border-bottom: 1px solid var(--line);
  background: var(--raised);
}
.fp-search-ic {
  color: var(--ink-3);
  flex: none;
}
.fp-search-in {
  flex: 1;
  min-width: 0;
  height: 100%;
  border: 0;
  background: transparent;
  color: var(--ink);
  font: inherit;
  font-size: 14px;
  outline: none;
}
.fp-search-in::placeholder {
  color: var(--ink-3);
}
.fp-kbd-hints {
  display: flex;
  align-items: center;
  gap: 5px;
  flex: none;
  user-select: none;
}

/* ---- Two-zone Finder body ---- */
.fp-body {
  display: grid;
  grid-template-columns: 196px minmax(0, 1fr);
  height: min(60vh, 470px);
  min-height: 320px;
}

/* Left Places sidebar */
.fp-side {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 12px 8px;
  background: var(--sunken);
  border-right: 1px solid var(--line);
  overflow-y: auto;
}
.fp-side-grp {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.fp-side-lbl {
  padding: 0 10px 4px;
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--ink-3);
}
.fp-side-row {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  height: 30px;
  padding: 0 10px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: var(--ink-2);
  font: inherit;
  font-size: 13px;
  font-weight: 500;
  text-align: left;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.fp-side-row:hover {
  background: var(--hover);
  color: var(--ink);
}
.fp-side-row.active {
  background: var(--selected);
  color: var(--ink);
  font-weight: 600;
}
.fp-cnt {
  font-size: 11.5px;
  color: var(--ink-3);
}

/* Main content pane */
.fp-main {
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  background: var(--surface);
}
.fp-subbar,
.fp-pathbar {
  display: flex;
  align-items: center;
  gap: 6px;
  min-height: 40px;
  padding: 0 12px;
  border-bottom: 1px solid var(--line);
  flex: none;
}
.fp-pills {
  display: inline-flex;
  gap: 4px;
}
.fp-mini-tab {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 9px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  color: var(--ink-2);
  font: inherit;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease,
    border-color var(--t-fast) ease;
}
.fp-mini-tab:hover {
  background: var(--hover);
  color: var(--ink);
}
.fp-mini-tab.on {
  background: var(--raised);
  color: var(--ink);
  border-color: var(--line);
  font-weight: 600;
}

/* Breadcrumb bar */
.fp-crumbs {
  display: flex;
  align-items: center;
  gap: 1px;
  min-width: 0;
  overflow-x: auto;
  scrollbar-width: none;
  padding: 2px 0;
}
.fp-crumbs::-webkit-scrollbar {
  display: none;
}
.fp-csep {
  color: var(--ink-3);
  font-size: 12px;
  padding: 0 2px;
  user-select: none;
}
.fp-crumb {
  flex: none;
  height: 24px;
  padding: 0 6px;
  border: 0;
  border-radius: 5px;
  background: transparent;
  color: var(--ink-2);
  font: inherit;
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.fp-crumb:hover {
  background: var(--hover);
  color: var(--ink);
}
.fp-crumb.cur {
  color: var(--ink);
  font-weight: 600;
}
.fp-path-form {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.fp-path-in {
  flex: 1;
  min-width: 0;
  height: 28px;
  padding: 0 8px;
  border: 1px solid var(--accent);
  border-radius: 6px;
  background: var(--raised);
  color: var(--ink);
  outline: none;
}
.fp-path-err {
  padding: 6px 14px;
  color: var(--bad);
  background: var(--bad-wash);
  border-bottom: 1px solid var(--line);
}

/* Main scroll list */
.fp-list {
  flex: 1;
  overflow-y: auto;
  padding: 6px;
  display: flex;
  flex-direction: column;
  gap: 2px;
  transition: opacity var(--t-fast) ease;
}
.fp-list.dim {
  opacity: 0.55;
}

/* Project / Search rows */
.fp-card-row {
  display: flex;
  align-items: center;
  gap: 11px;
  padding: 8px 10px;
  border-radius: var(--r-md);
  cursor: pointer;
  transition: background-color var(--t-fast) ease;
}
.fp-card-row:hover,
.fp-card-row.sel {
  background: var(--hover);
}
.fp-card-row.scratch {
  opacity: 0.78;
}
.fp-tile {
  display: grid;
  place-items: center;
  width: 32px;
  height: 32px;
  border-radius: 8px;
  background: var(--raised);
  border: 1px solid var(--line);
  color: var(--ink-2);
  flex: none;
}
.fp-tile.repo {
  color: var(--good);
  background: color-mix(in srgb, var(--good-wash) 75%, var(--raised));
  border-color: color-mix(in srgb, var(--good) 28%, var(--line));
}
.fp-row-copy {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
  flex: 1;
}
.fp-row-top {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.fp-row-name {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ink);
}
.fp-row-path {
  font-size: 11.5px;
  color: var(--ink-3);
}
.fp-row-end {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}
.fp-hover-act,
.fp-cta-pill {
  opacity: 0;
  transition: opacity var(--t-fast) ease;
}
.fp-card-row:hover .fp-hover-act,
.fp-card-row.sel .fp-hover-act,
.fp-card-row:hover .fp-cta-pill,
.fp-card-row.sel .fp-cta-pill {
  opacity: 1;
}
.fp-card-row:hover .fp-meta,
.fp-card-row.sel .fp-meta {
  display: none;
}
.fp-cta-pill {
  display: inline-flex;
  align-items: center;
  height: 24px;
  padding: 0 9px;
  border-radius: 6px;
  background: var(--raised);
  border: 1px solid var(--line-strong);
  font-size: 12px;
  font-weight: 600;
  color: var(--ink);
}

/* Folder browser rows */
.fp-dir-row {
  display: flex;
  align-items: center;
  gap: 9px;
  height: 36px;
  padding: 0 8px 0 10px;
  border-radius: 7px;
  font-size: 13.5px;
  color: var(--ink);
  cursor: pointer;
  transition: background-color var(--t-fast) ease;
}
.fp-dir-row:hover,
.fp-dir-row.sel {
  background: var(--hover);
}
.fp-dir-ic {
  color: var(--ink-3);
  flex: none;
}
.fp-dir-ic.repo {
  color: var(--good);
}
.fp-dir-chev {
  color: var(--ink-3);
  opacity: 0.45;
  flex: none;
}
.fp-dir-row:hover .fp-dir-chev,
.fp-dir-row.sel .fp-dir-chev {
  opacity: 1;
}
.fp-quick-add {
  opacity: 0;
  height: 24px;
  padding: 0 9px;
  border: 1px solid var(--line-strong);
  border-radius: 6px;
  background: var(--raised);
  color: var(--ink);
  font: inherit;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  flex: none;
  transition:
    opacity var(--t-fast) ease,
    background-color var(--t-fast) ease,
    border-color var(--t-fast) ease;
}
.fp-dir-row:hover .fp-quick-add,
.fp-dir-row.sel .fp-quick-add {
  opacity: 1;
}
.fp-quick-add:hover {
  border-color: var(--accent);
  color: var(--accent-strong);
}

/* Subtle inline tags */
.fp-tag {
  display: inline-flex;
  align-items: center;
  height: 18px;
  padding: 0 6px;
  border-radius: 4px;
  background: var(--sunken);
  color: var(--ink-2);
  font-size: 11px;
  font-weight: 600;
  flex: none;
}
.fp-tag.good {
  background: var(--good-wash);
  color: var(--good);
}
.fp-tag.dim {
  color: var(--ink-3);
}
.hl {
  background: color-mix(in srgb, var(--accent) 24%, transparent);
  color: inherit;
  border-radius: 2px;
  padding: 0 1px;
}

/* Footer */
.fp-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 14px;
  border-top: 1px solid var(--line);
  background: var(--page);
  flex: none;
}
.fp-foot-status {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.fp-foot-status svg.repo,
.good-txt {
  color: var(--good);
}
.fp-foot-acts {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}

/* Empty & skeleton states */
.fp-empty {
  margin: auto;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  padding: 40px 24px;
  text-align: center;
  max-width: 340px;
  color: var(--ink-2);
}
.fp-empty.compact {
  padding: 28px 20px;
}
.fp-empty > svg {
  color: var(--ink-3);
}
.fp-empty-acts {
  display: flex;
  gap: 8px;
  margin-top: 4px;
}
.fp-sk-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px;
}
.fp-sk-row {
  display: flex;
  align-items: center;
  gap: 10px;
}
.fp-sk-row.dense {
  height: 28px;
}
.fp-sk-ic {
  width: 32px;
  height: 32px;
  border-radius: 8px;
  flex: none;
}
.fp-sk-lines {
  display: flex;
  flex-direction: column;
  gap: 6px;
  flex: 1;
}

/* ---- Create mode ---- */
.fp-create {
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.fp-create-inner {
  width: 100%;
  max-width: 560px;
  margin: 0 auto;
  padding: 20px 24px 22px;
  display: flex;
  flex-direction: column;
  gap: 18px;
  overflow-y: auto;
  max-height: min(64vh, 520px);
}
.fp-field-blk {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.fp-name-in {
  width: 100%;
  height: 38px;
  font-size: 14px;
}
.fp-preview {
  margin-top: 1px;
}
.err-text {
  color: var(--bad);
}
.fp-loc-head {
  display: flex;
  align-items: center;
  gap: 4px;
}
.fp-loc-box {
  padding: 8px 11px;
  border-radius: var(--r-md);
  background: var(--sunken);
  border: 1px solid var(--line);
  color: var(--ink-2);
}
.fp-place-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 2px;
}
.fp-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 9px;
  border: 1px solid var(--line);
  border-radius: 999px;
  background: var(--raised);
  color: var(--ink-2);
  font: inherit;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition:
    border-color var(--t-fast) ease,
    color var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.fp-chip:hover {
  border-color: var(--line-strong);
  color: var(--ink);
}
.fp-chip.on {
  border-color: color-mix(in srgb, var(--accent) 55%, var(--line));
  background: var(--accent-wash);
  color: var(--accent-strong);
  font-weight: 600;
}
.fp-inline-browser {
  margin-top: 4px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--raised);
  overflow: hidden;
}
.fp-ib-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 8px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
}
.fp-ib-list {
  max-height: 150px;
  overflow-y: auto;
  padding: 4px;
}
.fp-ib-row {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  height: 30px;
  padding: 0 8px;
  border: 0;
  border-radius: 5px;
  background: transparent;
  color: var(--ink);
  font: inherit;
  font-size: 13px;
  text-align: left;
  cursor: pointer;
}
.fp-ib-row:hover {
  background: var(--hover);
}
.fp-ib-empty {
  padding: 10px 8px;
}
.opts-card {
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--raised);
  overflow: hidden;
}
.opt-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 11px 13px;
  border-top: 1px solid var(--line);
  cursor: pointer;
}
.opt-row:first-child {
  border-top: 0;
}
.opt-row:hover {
  background: color-mix(in srgb, var(--hover) 50%, transparent);
}
.opt-info {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.opt-info strong {
  font-size: 13px;
}
.fp-create-foot {
  justify-content: flex-end;
}

@media (max-width: 680px) {
  .fp-body {
    grid-template-columns: 1fr;
    height: min(68vh, 520px);
  }
  .fp-side {
    flex-direction: row;
    overflow-x: auto;
    border-right: 0;
    border-bottom: 1px solid var(--line);
    padding: 8px;
    gap: 8px;
  }
  .fp-side-grp {
    flex-direction: row;
    align-items: center;
  }
  .fp-side-lbl,
  .fp-kbd-hints {
    display: none;
  }
  .fp-side-row {
    width: auto;
    white-space: nowrap;
  }
}
</style>
