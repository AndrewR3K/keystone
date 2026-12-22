// Open files for the Code section: tabs, their text buffers, saving, and noticing edits made on
// disk by an agent. Monaco objects live in plain Maps, never in Vue state, so Vue doesn't wrap them.
import { reactive } from 'vue'
import type * as M from 'monaco-editor'
import { api, qs, ApiError } from './api'
import { toast, choose } from './ui'

export interface Tab {
  /** projectId + ':' + path. */
  key: string
  projectId: string
  /** Path inside the project, forward slashes. */
  path: string
  name: string
  kind: 'text' | 'image' | 'video' | 'audio' | 'pdf' | 'binary' | 'large'
  loading: boolean
  error: string
  /** Modified time on disk when the buffer was last read or saved. */
  mtime: number
  size: number
  dirty: boolean
  bom: boolean
  readonly: boolean
  /** Opened by a single click: the next single click reuses this tab. */
  preview: boolean
  /** The file changed on disk while there are unsaved edits here. */
  stale: boolean
  /** The file is no longer on disk. */
  gone: boolean
  saving: boolean
  /** Showing the compare view against the last commit. */
  compare: boolean
  /** Text file can render a live sandboxed HTML/SVG preview alongside Monaco. */
  previewable?: boolean
  mediaKind?: string
  /** Currently showing the live HTML/SVG preview pane. */
  livePreview?: boolean
}

export const ed = reactive({
  tabs: [] as Tab[],
  /** projectId -> path of the tab in front. */
  active: {} as Record<string, string>,
})

type Monaco = typeof M
let monacoP: Promise<{ monaco: Monaco; languageFor: (p: string) => string | undefined; applyEditorTheme: (dark: boolean) => void }> | null = null
export function loadMonaco() {
  return (monacoP ??= import('./monaco'))
}

const models = new Map<string, M.editor.ITextModel>()
const savedVersion = new Map<string, number>()
export const viewStates = new Map<string, M.editor.ICodeEditorViewState | null>()

export const keyOf = (projectId: string, path: string) => projectId + ':' + path
export const modelFor = (tab: Tab) => models.get(tab.key)
export const tabsOf = (projectId: string) => ed.tabs.filter((t) => t.projectId === projectId)
export const activeTab = (projectId: string) => ed.tabs.find((t) => t.projectId === projectId && t.path === ed.active[projectId]) || null
export const anyDirty = () => ed.tabs.some((t) => t.dirty)

function persist(projectId: string) {
  const list = tabsOf(projectId)
    .filter((t) => !t.preview)
    .map((t) => t.path)
  localStorage.setItem('ks.code.tabs.' + projectId, JSON.stringify({ paths: list, active: ed.active[projectId] || '' }))
}

/** Reopen the tabs this project had last time. Files that no longer exist are dropped quietly. */
export async function restoreTabs(projectId: string) {
  if (tabsOf(projectId).length) return
  let saved: { paths?: string[]; active?: string } = {}
  try {
    saved = JSON.parse(localStorage.getItem('ks.code.tabs.' + projectId) || '{}')
  } catch {
    /* a damaged entry just means no tabs */
  }
  const paths = (saved.paths || []).slice(0, 20)
  for (const p of paths) await openFile(projectId, p, { preview: false, focus: false, quiet: true })
  if (saved.active && tabsOf(projectId).some((t) => t.path === saved.active)) ed.active[projectId] = saved.active
}

async function fill(tab: Tab) {
  const [{ monaco, languageFor }, r] = await Promise.all([
    loadMonaco(),
    api.get('fs/read' + qs({ project: tab.projectId, path: tab.path })),
  ])
  tab.kind = r.kind
  tab.mtime = r.mtime_ms
  tab.size = r.size
  tab.bom = !!r.bom
  tab.readonly = !!r.readonly
  tab.previewable = !!r.previewable
  tab.mediaKind = r.media_kind || ''
  tab.gone = false
  tab.stale = false
  if (r.kind !== 'text') return
  let model = models.get(tab.key)
  if (model) {
    // Reload: keep the same buffer so the editor, its scroll position and listeners stay attached.
    model.setValue(r.text)
  } else {
    const uri = monaco.Uri.from({ scheme: 'file', path: '/' + tab.projectId + '/' + tab.path })
    model = monaco.editor.getModel(uri) || monaco.editor.createModel(r.text, languageFor(tab.path), uri)
    models.set(tab.key, model)
    model.onDidChangeContent(() => {
      const t = ed.tabs.find((x) => x.key === tab.key)
      if (!t) return
      t.dirty = model!.getAlternativeVersionId() !== savedVersion.get(t.key)
      if (t.dirty && t.preview) {
        t.preview = false
        persist(t.projectId)
      }
    })
  }
  savedVersion.set(tab.key, model.getAlternativeVersionId())
  tab.dirty = false
}

export interface OpenOptions {
  preview?: boolean
  focus?: boolean
  /** Don't toast when the file can't be opened (used when restoring old tabs). */
  quiet?: boolean
  line?: number
}

export async function openFile(projectId: string, path: string, opts: OpenOptions = {}): Promise<Tab | null> {
  const key = keyOf(projectId, path)
  let tab = ed.tabs.find((t) => t.key === key)
  if (tab) {
    if (!opts.preview) tab.preview = false
    if (opts.focus !== false) ed.active[projectId] = path
    persist(projectId)
    return tab
  }
  // A single click reuses the previous single-click tab, as long as it has no edits.
  if (opts.preview) {
    const old = ed.tabs.find((t) => t.projectId === projectId && t.preview && !t.dirty)
    if (old) drop(old)
  }
  ed.tabs.push({
    key,
    projectId,
    path,
    name: path.split('/').pop() || path,
    kind: 'text',
    loading: true,
    error: '',
    mtime: 0,
    size: 0,
    dirty: false,
    bom: false,
    readonly: false,
    preview: !!opts.preview,
    stale: false,
    gone: false,
    saving: false,
    compare: false,
  })
  tab = ed.tabs[ed.tabs.length - 1]
  if (opts.focus !== false) ed.active[projectId] = path
  try {
    await fill(tab)
  } catch (e: any) {
    if (opts.quiet) {
      drop(tab)
      return null
    }
    tab.error = e?.message || String(e)
  } finally {
    tab.loading = false
  }
  persist(projectId)
  return tab
}

function drop(tab: Tab) {
  const i = ed.tabs.findIndex((t) => t.key === tab.key)
  if (i < 0) return
  ed.tabs.splice(i, 1)
  models.get(tab.key)?.dispose()
  models.delete(tab.key)
  savedVersion.delete(tab.key)
  viewStates.delete(tab.key)
  if (ed.active[tab.projectId] === tab.path) {
    const rest = tabsOf(tab.projectId)
    // The neighbour that slid into this position, like every tabbed editor.
    const next = rest[Math.min(i, rest.length - 1)] || rest[rest.length - 1]
    ed.active[tab.projectId] = next?.path || ''
  }
  persist(tab.projectId)
}

/** Close a tab, asking first when it has unsaved edits. Returns false if the user cancelled. */
export async function closeTab(tab: Tab): Promise<boolean> {
  if (tab.dirty) {
    ed.active[tab.projectId] = tab.path
    const pick = await choose({
      title: `Save changes to ${tab.name}?`,
      body: 'Your edits will be lost if you close it without saving.',
      confirmLabel: 'Save',
      altLabel: "Don't save",
    })
    if (pick === 'no') return false
    if (pick === 'yes' && !(await save(tab))) return false
  }
  drop(tab)
  return true
}
export async function closeMany(list: Tab[]) {
  for (const t of [...list]) if (!(await closeTab(t))) return
}

/** Save a tab. With `force`, overwrite even though the file changed on disk. */
export async function save(tab: Tab, force = false): Promise<boolean> {
  const model = models.get(tab.key)
  if (!model || tab.kind !== 'text' || tab.saving) return false
  if (tab.readonly) {
    toast(`${tab.name} is open read-only because it isn't UTF-8 text`, 'error')
    return false
  }
  tab.saving = true
  const version = model.getAlternativeVersionId()
  try {
    const r = await api.put('fs/write', {
      project_id: tab.projectId,
      path: tab.path,
      text: model.getValue(),
      bom: tab.bom,
      expect_mtime_ms: force || tab.gone ? null : tab.mtime,
    })
    tab.mtime = r.mtime_ms
    tab.size = r.size
    tab.stale = false
    tab.gone = false
    tab.preview = false
    savedVersion.set(tab.key, version)
    tab.dirty = model.getAlternativeVersionId() !== version
    return true
  } catch (e: any) {
    if (e instanceof ApiError && e.status === 409) {
      tab.stale = true
      toast(`${tab.name} changed on disk since you opened it. Choose what to keep in the bar above the editor.`, 'error')
    } else {
      toast(e?.message || String(e), 'error')
    }
    return false
  } finally {
    tab.saving = false
  }
}

/** Throw away the buffer and read the file again. */
export async function reload(tab: Tab) {
  tab.loading = !models.has(tab.key)
  tab.error = ''
  try {
    await fill(tab)
  } catch (e: any) {
    tab.error = e?.message || String(e)
  } finally {
    tab.loading = false
  }
}

/** Compare open tabs with the disk. Unedited tabs follow the disk; edited ones are flagged. */
export async function syncWithDisk(projectId: string) {
  const list = tabsOf(projectId).filter((t) => !t.loading && !t.error && !t.saving)
  if (!list.length) return
  let times: Record<string, number>
  try {
    times = await api.post('fs/stat', { project_id: projectId, paths: list.map((t) => t.path) })
  } catch {
    return
  }
  for (const t of list) {
    const now = times[t.path]
    if (now === undefined || t.saving) continue
    if (now === 0) {
      t.gone = true
    } else if (now !== t.mtime) {
      if (t.dirty) t.stale = true
      else await reload(t)
    } else if (t.gone) {
      t.gone = false
    }
  }
}

/** A file or folder was renamed: move its tabs (and their unsaved edits) to the new path. */
export async function retarget(projectId: string, from: string, to: string) {
  const { monaco, languageFor } = await loadMonaco()
  for (const t of tabsOf(projectId)) {
    if (t.path !== from && !t.path.startsWith(from + '/')) continue
    const path = to + t.path.slice(from.length)
    const old = models.get(t.key)
    const wasActive = ed.active[projectId] === t.path
    const key = keyOf(projectId, path)
    if (old) {
      const uri = monaco.Uri.from({ scheme: 'file', path: '/' + projectId + '/' + path })
      const model = monaco.editor.createModel(old.getValue(), languageFor(path), uri)
      const dirty = t.dirty
      old.dispose()
      models.delete(t.key)
      models.set(key, model)
      savedVersion.set(key, dirty ? -1 : model.getAlternativeVersionId())
      model.onDidChangeContent(() => {
        const cur = ed.tabs.find((x) => x.key === key)
        if (cur) cur.dirty = model.getAlternativeVersionId() !== savedVersion.get(key)
      })
    }
    savedVersion.delete(t.key)
    viewStates.delete(t.key)
    t.key = key
    t.path = path
    t.name = path.split('/').pop() || path
    if (wasActive) ed.active[projectId] = path
  }
  persist(projectId)
}

/** A file or folder was deleted: close its unedited tabs and flag the edited ones. */
export function forget(projectId: string, path: string) {
  for (const t of tabsOf(projectId)) {
    if (t.path !== path && !t.path.startsWith(path + '/')) continue
    if (t.dirty) t.gone = true
    else drop(t)
  }
}

export function moveTab(projectId: string, from: string, before: string | null) {
  const a = ed.tabs.findIndex((t) => t.projectId === projectId && t.path === from)
  if (a < 0 || from === before) return
  const [tab] = ed.tabs.splice(a, 1)
  const b = before ? ed.tabs.findIndex((t) => t.projectId === projectId && t.path === before) : -1
  if (b < 0) ed.tabs.push(tab)
  else ed.tabs.splice(b, 0, tab)
  persist(projectId)
}

window.addEventListener('beforeunload', (e) => {
  if (anyDirty()) {
    e.preventDefault()
    e.returnValue = ''
  }
})
