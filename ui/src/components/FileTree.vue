<script setup lang="ts">
// The project's files as a tree. Folders load when opened; the open ones are re-read every few
// seconds so files an agent creates show up on their own.
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { api, qs } from '../api'
import { state, reveal, go, type Project } from '../store'
import { addCodeContext, confirm, copyText, kbd, openMenu, toast, type MenuItem } from '../ui'
import Icon from './Icon.vue'
import FileIcon from './FileIcon.vue'

interface Entry {
  name: string
  path: string
  dir: boolean
  size: number
  ignored: boolean
}
interface Row {
  kind: 'entry' | 'edit' | 'loading' | 'empty'
  key: string
  depth: number
  e?: Entry
}

const props = defineProps<{ project: Project; current: string; visible: boolean }>()
const emit = defineEmits<{
  open: [path: string, preview: boolean]
  renamed: [from: string, to: string]
  removed: [path: string]
  restored: []
}>()

const dirs = reactive<Record<string, Entry[]>>({})
const expanded = reactive(new Set<string>())
const loading = reactive(new Set<string>())
const failed = ref('')
const selected = ref('')
const tree = ref<HTMLElement | null>(null)
const firstLoad = ref(true)

/** path -> git state, plus every folder that contains a change. */
const git = reactive<Record<string, string>>({})
const gitDirs = reactive(new Set<string>())
const branch = ref('')

const openKey = computed(() => 'ks.code.open.' + props.project.id)

async function load(dir: string) {
  loading.add(dir)
  try {
    const r = await api.get('fs/list' + qs({ project: props.project.id, dir }))
    dirs[dir] = r.entries
    if (dir === '') failed.value = ''
  } catch (e: any) {
    if (dir === '') failed.value = e.message
    else {
      // The folder is gone (renamed or deleted elsewhere).
      expanded.delete(dir)
      delete dirs[dir]
    }
  } finally {
    loading.delete(dir)
  }
}
async function loadGit() {
  try {
    const r = await api.get('git/status' + qs({ project: props.project.id }))
    for (const k of Object.keys(git)) delete git[k]
    gitDirs.clear()
    branch.value = r.is_repo ? r.branch : ''
    for (const f of r.files || []) {
      git[f.path] = f.state
      const parts = f.path.split('/')
      for (let i = 1; i < parts.length; i++) gitDirs.add(parts.slice(0, i).join('/'))
    }
  } catch {
    /* the tree works without git marks */
  }
}
async function refresh() {
  await Promise.all(['', ...expanded].map(load).concat(loadGit()))
  firstLoad.value = false
}
function saveOpen() {
  localStorage.setItem(openKey.value, JSON.stringify([...expanded].slice(0, 200)))
}

async function start() {
  for (const k of Object.keys(dirs)) delete dirs[k]
  expanded.clear()
  firstLoad.value = true
  selected.value = ''
  edit.value = null
  try {
    for (const d of JSON.parse(localStorage.getItem(openKey.value) || '[]')) expanded.add(d)
  } catch {
    /* start collapsed */
  }
  await refresh()
}
watch(() => props.project.id, start)

let timer = 0
onMounted(() => {
  start()
  timer = window.setInterval(() => {
    if (props.visible && !document.hidden && !edit.value) refresh()
  }, 4000)
})
onBeforeUnmount(() => window.clearInterval(timer))
watch(
  () => props.visible,
  (v) => v && refresh(),
)

// ---- rows -----------------------------------------------------------------------------------
interface Edit {
  mode: 'file' | 'dir' | 'rename'
  /** Folder the new item goes into, or the path being renamed. */
  at: string
  value: string
  busy: boolean
}
const edit = ref<Edit | null>(null)
const editInput = ref<HTMLInputElement[] | HTMLInputElement | null>(null)

const rows = computed<Row[]>(() => {
  const out: Row[] = []
  const walk = (dir: string, depth: number) => {
    const ed = edit.value
    if (ed && ed.mode !== 'rename' && ed.at === dir) out.push({ kind: 'edit', key: 'edit', depth })
    const list = dirs[dir]
    if (!list) {
      out.push({ kind: 'loading', key: 'load:' + dir, depth })
      return
    }
    if (!list.length && dir !== '' && !(ed && ed.mode !== 'rename' && ed.at === dir)) out.push({ kind: 'empty', key: 'empty:' + dir, depth })
    for (const e of list) {
      if (ed && ed.mode === 'rename' && ed.at === e.path) out.push({ kind: 'edit', key: 'edit', depth, e })
      else out.push({ kind: 'entry', key: e.path, depth, e })
      if (e.dir && expanded.has(e.path)) walk(e.path, depth + 1)
    }
  }
  walk('', 0)
  return out
})
const entries = computed(() => rows.value.filter((r) => r.kind === 'entry').map((r) => r.e!))

function iconFor(e: Entry) {
  if (e.dir) return expanded.has(e.path) ? 'reveal' : 'folder'
  const ext = e.name.includes('.') ? e.name.split('.').pop()!.toLowerCase() : ''
  if (['json', 'jsonc', 'lock', 'toml', 'yaml', 'yml'].includes(ext)) return 'file-json'
  if (['md', 'mdx', 'txt', 'rst', 'log'].includes(ext) || /^(readme|license|changelog)/i.test(e.name)) return 'file-text'
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'ico', 'bmp', 'avif'].includes(ext)) return 'image'
  if (['rs', 'ts', 'tsx', 'js', 'jsx', 'mjs', 'cjs', 'vue', 'svelte', 'py', 'go', 'java', 'kt', 'c', 'h', 'cpp', 'cs', 'rb', 'php', 'swift', 'html', 'css', 'scss', 'sh', 'ps1', 'sql', 'svg', 'xml'].includes(ext)) return 'file-code'
  return 'file'
}
const GIT_MARK: Record<string, [string, string]> = {
  modified: ['M', 'Modified'],
  added: ['A', 'Added'],
  untracked: ['U', 'New, not yet tracked by git'],
  deleted: ['D', 'Deleted'],
  renamed: ['R', 'Renamed'],
}

// ---- open, expand ---------------------------------------------------------------------------
async function toggle(e: Entry, open?: boolean) {
  const want = open ?? !expanded.has(e.path)
  if (want) {
    expanded.add(e.path)
    if (!dirs[e.path]) await load(e.path)
  } else {
    expanded.delete(e.path)
  }
  saveOpen()
}
function click(e: Entry) {
  selected.value = e.path
  if (e.dir) toggle(e)
  else emit('open', e.path, true)
}
function dblclick(e: Entry) {
  if (!e.dir) emit('open', e.path, false)
}
function collapseAll() {
  expanded.clear()
  saveOpen()
}
/** Open every folder on the way to `path` and select it. */
async function showPath(path: string) {
  const parts = path.split('/')
  for (let i = 1; i < parts.length; i++) {
    const d = parts.slice(0, i).join('/')
    expanded.add(d)
    if (!dirs[d]) await load(d)
  }
  saveOpen()
  selected.value = path
  await nextTick()
  tree.value?.querySelector('.row.sel')?.scrollIntoView({ block: 'nearest' })
}
defineExpose({ showPath, refresh, focus: () => tree.value?.focus(), newFile: () => beginNew('file'), branch })

// ---- create, rename, delete -----------------------------------------------------------------
const parentOf = (p: string) => (p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '')
function targetDir(): string {
  const e = entries.value.find((x) => x.path === selected.value)
  if (!e) return ''
  return e.dir ? e.path : parentOf(e.path)
}
async function beginNew(mode: 'file' | 'dir', dir = targetDir()) {
  if (dir) {
    expanded.add(dir)
    if (!dirs[dir]) await load(dir)
  }
  edit.value = { mode, at: dir, value: '', busy: false }
  focusEdit()
}
function beginRename(e: Entry) {
  edit.value = { mode: 'rename', at: e.path, value: e.name, busy: false }
  focusEdit(e.dir ? e.name.length : e.name.lastIndexOf('.') > 0 ? e.name.lastIndexOf('.') : e.name.length)
}
function focusEdit(selectTo?: number) {
  nextTick(() => {
    const el = Array.isArray(editInput.value) ? editInput.value[0] : editInput.value
    el?.focus()
    if (selectTo !== undefined) el?.setSelectionRange(0, selectTo)
  })
}
const editError = computed(() => {
  const ed = edit.value
  if (!ed) return ''
  const v = ed.value.trim()
  if (!v) return ''
  if (/[<>:"|?*\\]/.test(v) || v.split('/').some((p) => p === '..' || p === '.' || p === '')) return 'That name has a character or part a file name can\'t have.'
  const dir = ed.mode === 'rename' ? parentOf(ed.at) : ed.at
  const first = v.split('/')[0].toLowerCase()
  const clash = (dirs[dir] || []).find((x) => x.name.toLowerCase() === first)
  if (clash && !(ed.mode === 'rename' && clash.path === ed.at) && !(v.includes('/') && clash.dir)) return `${clash.name} is already here.`
  return ''
})
async function commitEdit() {
  const ed = edit.value
  if (!ed || ed.busy) return
  const name = ed.value.trim()
  if (!name || editError.value) {
    if (!name) edit.value = null
    return
  }
  ed.busy = true
  try {
    if (ed.mode === 'rename') {
      const to = (parentOf(ed.at) ? parentOf(ed.at) + '/' : '') + name
      if (to !== ed.at) {
        await api.post('fs/rename', { project_id: props.project.id, from: ed.at, to })
        if (expanded.has(ed.at)) {
          for (const d of [...expanded]) {
            if (d === ed.at || d.startsWith(ed.at + '/')) {
              expanded.delete(d)
              expanded.add(to + d.slice(ed.at.length))
            }
          }
          saveOpen()
        }
        emit('renamed', ed.at, to)
        selected.value = to
      }
    } else {
      const path = (ed.at ? ed.at + '/' : '') + name
      await api.post('fs/create', { project_id: props.project.id, path, dir: ed.mode === 'dir' })
      // "a/b/c.ts" makes the folders on the way; open them so the new file is in view.
      const parts = path.split('/')
      for (let i = 1; i < parts.length; i++) expanded.add(parts.slice(0, i).join('/'))
      if (ed.mode === 'dir') expanded.add(path)
      saveOpen()
      selected.value = path
      if (ed.mode === 'file') emit('open', path, false)
    }
    edit.value = null
    await refresh()
  } catch (e: any) {
    ed.busy = false
    toast(e.message, 'error')
    focusEdit()
  }
}
function cancelEdit() {
  edit.value = null
  tree.value?.focus()
}

async function remove(e: Entry) {
  if (e.dir) {
    const ok = await confirm({
      title: `Delete the folder ${e.name}?`,
      body: 'Everything inside it goes too. Keystone keeps deleted items for 7 days, and Undo puts the folder back.',
      confirmLabel: 'Delete folder',
      danger: true,
    })
    if (!ok) return
  }
  try {
    const r = await api.post('fs/trash', { project_id: props.project.id, path: e.path })
    emit('removed', e.path)
    if (selected.value === e.path || selected.value.startsWith(e.path + '/')) selected.value = ''
    await refresh()
    toast(`Deleted ${e.name}`, 'success', {
      duration: 8000,
      action: {
        label: 'Undo',
        run: async () => {
          try {
            await api.post('fs/restore', { token: r.token })
            await refresh()
            emit('restored')
          } catch (err: any) {
            toast(err.message, 'error')
          }
        },
      },
    })
  } catch (err: any) {
    toast(err.message, 'error')
  }
}

// ---- menus ----------------------------------------------------------------------------------
const sep = navigator.platform.toLowerCase().includes('win') ? '\\' : '/'
const fullPath = (rel: string) => props.project.path.replace(/[\\/]+$/, '') + (rel ? sep + rel.split('/').join(sep) : '')
function addToChat(path: string) {
  if (state.view !== 'code' && state.view !== 'workspace') go('workspace')
  nextTick(() => addCodeContext({ projectId: props.project.id, path, startLine: 0, endLine: 0, linesOnly: true }))
}
function rowMenu(ev: MouseEvent, e: Entry) {
  selected.value = e.path
  const dir = e.dir ? e.path : parentOf(e.path)
  const items: (MenuItem | null)[] = [
    e.dir ? { label: expanded.has(e.path) ? 'Collapse' : 'Expand', icon: 'chevron', run: () => toggle(e) } : { label: 'Open', icon: 'file', kbd: 'Enter', run: () => emit('open', e.path, false) },
    { sep: true },
    { label: 'New file', icon: 'file-plus', run: () => beginNew('file', dir) },
    { label: 'New folder', icon: 'folder-plus', run: () => beginNew('dir', dir) },
    { sep: true },
    { label: 'Rename', icon: 'edit', kbd: 'F2', run: () => beginRename(e) },
    { label: 'Delete', icon: 'trash', kbd: 'Del', danger: true, run: () => remove(e) },
    { sep: true },
    { label: 'Copy path', icon: 'copy', run: () => copyText(fullPath(e.path), 'Path copied') },
    { label: 'Copy path inside the project', icon: 'copy', run: () => copyText(e.path, 'Path copied') },
    { label: 'Add to Agent Chat', icon: 'sparkles', run: () => addToChat(e.path) },
    { label: 'Show in file explorer', icon: 'reveal', run: () => reveal(props.project.id, e.path) },
  ]
  openMenu(ev, items)
}
function blankMenu(ev: MouseEvent) {
  openMenu(ev, [
    { label: 'New file', icon: 'file-plus', run: () => beginNew('file', '') },
    { label: 'New folder', icon: 'folder-plus', run: () => beginNew('dir', '') },
    { sep: true },
    { label: 'Refresh', icon: 'refresh', run: refresh },
    { label: 'Collapse all folders', icon: 'collapse', disabled: !expanded.size, run: collapseAll },
    { label: 'Show the project folder', icon: 'reveal', run: () => reveal(props.project.id) },
  ])
}

// ---- keyboard -------------------------------------------------------------------------------
function onKey(ev: KeyboardEvent) {
  if (edit.value) return
  const list = entries.value
  const i = list.findIndex((e) => e.path === selected.value)
  const cur = list[i]
  const pick = (n: number) => {
    const e = list[Math.max(0, Math.min(list.length - 1, n))]
    if (!e) return
    selected.value = e.path
    nextTick(() => tree.value?.querySelector('.row.sel')?.scrollIntoView({ block: 'nearest' }))
  }
  if (ev.key === 'ArrowDown') pick(i + 1)
  else if (ev.key === 'ArrowUp') pick(i < 0 ? 0 : i - 1)
  else if (ev.key === 'Home') pick(0)
  else if (ev.key === 'End') pick(list.length - 1)
  else if (ev.key === 'ArrowRight' && cur?.dir) expanded.has(cur.path) ? pick(i + 1) : toggle(cur, true)
  else if (ev.key === 'ArrowLeft' && cur) {
    if (cur.dir && expanded.has(cur.path)) toggle(cur, false)
    else if (parentOf(cur.path)) selected.value = parentOf(cur.path)
  } else if (ev.key === 'Enter' && cur) cur.dir ? toggle(cur) : emit('open', cur.path, false)
  else if (ev.key === ' ' && cur) cur.dir ? toggle(cur) : emit('open', cur.path, true)
  else if (ev.key === 'F2' && cur) beginRename(cur)
  else if (ev.key === 'Delete' && cur) remove(cur)
  else return
  ev.preventDefault()
  ev.stopPropagation()
}

// The file in front in the editor is marked here too.
watch(
  () => props.current,
  (p) => p && showPath(p),
)
</script>

<template>
  <div class="ft">
    <div class="ft-head">
      <span class="ft-title truncate">Files</span>
      <button v-tip.bottom="'New file'" class="icon-btn" aria-label="New file" @click="beginNew('file')"><Icon name="file-plus" :size="15" /></button>
      <button v-tip.bottom="'New folder'" class="icon-btn" aria-label="New folder" @click="beginNew('dir')"><Icon name="folder-plus" :size="15" /></button>
      <button v-tip.bottom="'Refresh'" class="icon-btn" aria-label="Refresh" @click="refresh"><Icon name="refresh" :size="14" /></button>
      <button v-tip.bottom="'Collapse all folders'" class="icon-btn" aria-label="Collapse all folders" :disabled="!expanded.size" @click="collapseAll"><Icon name="collapse" :size="15" /></button>
    </div>

    <div v-if="failed" class="ft-fail small">
      <Icon name="warn" :size="14" /> <span>{{ failed }}</span>
      <button class="btn sm" @click="refresh">Try again</button>
    </div>
    <div v-else-if="firstLoad && !dirs['']" class="ft-skel" aria-hidden="true">
      <span v-for="n in 9" :key="n" class="sk" :style="{ width: 38 + ((n * 37) % 46) + '%', marginLeft: (n % 3) * 14 + 'px' }"></span>
    </div>
    <div v-else ref="tree" class="ft-tree" role="tree" tabindex="0" :aria-label="'Files in ' + project.name" @keydown="onKey" @contextmenu="blankMenu">
      <template v-for="r in rows" :key="r.key">
        <div
          v-if="r.kind === 'entry'"
          class="row"
          :class="{ sel: r.e!.path === selected, cur: r.e!.path === current, dim: r.e!.ignored, ['g-' + (git[r.e!.path] || '')]: !!git[r.e!.path], changed: r.e!.dir && gitDirs.has(r.e!.path) }"
          role="treeitem"
          :aria-expanded="r.e!.dir ? expanded.has(r.e!.path) : undefined"
          :aria-selected="r.e!.path === selected"
          :style="{ paddingLeft: 8 + r.depth * 14 + 'px' }"
          @click="click(r.e!)"
          @dblclick="dblclick(r.e!)"
          @contextmenu.stop="rowMenu($event, r.e!)"
        >
          <span
            v-for="g in r.depth"
            :key="g"
            class="indent-guide"
            :style="{ left: 14 + (g - 1) * 14 + 'px' }"
            aria-hidden="true"
          ></span>
          <span class="tw" :class="{ open: r.e!.dir && expanded.has(r.e!.path) }"><Icon v-if="r.e!.dir" name="chevron" :size="13" /></span>
          <FileIcon v-if="!r.e!.dir" :name="r.e!.name" :size="16" />
          <span class="nm truncate">{{ r.e!.name }}</span>
          <span v-if="git[r.e!.path]" v-tip="GIT_MARK[git[r.e!.path]]?.[1]" class="gm">{{ GIT_MARK[git[r.e!.path]]?.[0] }}</span>
          <span v-else-if="r.e!.dir && gitDirs.has(r.e!.path)" v-tip="'Contains changes'" class="gd"></span>
        </div>

        <div v-else-if="r.kind === 'edit' && edit" class="row editing" :style="{ paddingLeft: 8 + r.depth * 14 + 'px' }">
          <span class="tw"></span>
          <Icon v-if="edit.mode === 'dir' || r.e?.dir" name="folder" :size="15" />
          <FileIcon v-else :name="edit.value || 'file.txt'" :size="16" />
          <div class="edit-wrap">
            <input
              ref="editInput"
              v-model="edit.value"
              class="edit-in"
              :class="{ bad: editError }"
              :aria-label="edit.mode === 'rename' ? 'New name' : edit.mode === 'dir' ? 'Folder name' : 'File name'"
              :placeholder="edit.mode === 'dir' ? 'Folder name' : 'File name'"
              spellcheck="false"
              autocomplete="off"
              @keydown.enter.prevent.stop="commitEdit"
              @keydown.esc.prevent.stop="cancelEdit"
              @keydown.stop
              @blur="commitEdit"
              @click.stop
            />
            <p v-if="editError" class="edit-err small">{{ editError }}</p>
          </div>
        </div>

        <div v-else-if="r.kind === 'loading'" class="row ghost" :style="{ paddingLeft: 30 + r.depth * 14 + 'px' }"><span class="spin"></span> <span class="faint small">Loading</span></div>
        <div v-else class="row ghost faint small" :style="{ paddingLeft: 30 + r.depth * 14 + 'px' }">Empty folder</div>
      </template>
      <p v-if="dirs[''] && !dirs[''].length && !edit" class="ft-none small muted">
        This folder is empty.
        <button class="btn sm" @click="beginNew('file', '')"><Icon name="file-plus" :size="14" /> New file</button>
      </p>
    </div>
    <p class="ft-foot faint">
      <kbd>{{ kbd('mod+p') }}</kbd> go to file
    </p>
  </div>
</template>

<style scoped>
.ft {
  display: flex;
  flex-direction: column;
  min-height: 0;
  flex: 1;
}
.ft-head {
  display: flex;
  align-items: center;
  gap: 2px;
  height: 34px;
  padding: 0 6px 0 12px;
  flex: none;
}
.ft-title {
  flex: 1;
  font-size: 12px;
  font-weight: 650;
  color: var(--ink-2);
}
.ft-tree {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 2px 0 12px;
  outline: 0;
}
.row {
  position: relative;
  display: flex;
  align-items: center;
  gap: 5px;
  height: 24px;
  padding-right: 10px;
  cursor: pointer;
  white-space: nowrap;
  color: var(--ink);
  font-size: 13px;
  user-select: none;
}
.indent-guide {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 1px;
  background: color-mix(in srgb, var(--line) 75%, transparent);
  pointer-events: none;
}
.row > .icon {
  flex: none;
  color: var(--ink-3);
}
.row:hover {
  background: var(--hover);
}
.row.cur {
  background: var(--selected);
}
.row.sel {
  background: var(--selected);
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--line-strong) 85%, transparent);
}
.ft-tree:focus-visible .row.sel {
  box-shadow: inset 0 0 0 1px var(--accent);
}
.row.dim .nm,
.row.dim > .icon,
.row.dim :deep(.ficon) {
  opacity: 0.48;
}
.tw {
  flex: none;
  width: 13px;
  height: 13px;
  display: grid;
  place-items: center;
  color: var(--ink-3);
  transition: transform var(--t-fast) var(--ease-out);
}
.tw.open {
  transform: rotate(90deg);
}
.nm {
  flex: 1;
  min-width: 0;
}
.gm {
  flex: none;
  width: 14px;
  text-align: center;
  font-family: var(--mono);
  font-size: 11px;
  font-weight: 700;
}
.gd {
  flex: none;
  width: 6px;
  height: 6px;
  margin-right: 4px;
  border-radius: 50%;
  background: var(--warn);
  opacity: 0.8;
}
.row.g-modified .nm,
.row.g-modified .gm,
.row.g-renamed .nm,
.row.g-renamed .gm {
  color: var(--warn);
}
.row.g-added .nm,
.row.g-added .gm,
.row.g-untracked .nm,
.row.g-untracked .gm {
  color: var(--good);
}
.row.ghost {
  cursor: default;
  gap: 8px;
}
.row.ghost:hover {
  background: transparent;
}
.row.editing {
  height: auto;
  min-height: 28px;
  align-items: flex-start;
  padding-top: 2px;
  padding-bottom: 2px;
  cursor: default;
  background: transparent;
}
.row.editing > .icon,
.row.editing > .tw {
  margin-top: 5px;
}
.edit-wrap {
  flex: 1;
  min-width: 0;
}
.edit-in {
  width: 100%;
  height: 24px;
  padding: 0 6px;
  border: 1px solid var(--accent);
  border-radius: var(--r-sm);
  background: var(--raised);
  color: var(--ink);
  font: inherit;
  font-size: 13px;
  outline: 0;
}
.edit-in.bad {
  border-color: var(--bad);
}
.edit-err {
  margin: 3px 0 2px;
  color: var(--bad);
  white-space: normal;
  line-height: 1.35;
}
.ft-skel {
  display: grid;
  gap: 11px;
  padding: 10px 14px;
}
.ft-skel .sk {
  height: 10px;
  border-radius: 5px;
  background: linear-gradient(90deg, var(--sk-a), var(--sk-b), var(--sk-a));
  background-size: 200% 100%;
  animation: ft-sk 1.2s linear infinite;
}
@keyframes ft-sk {
  to {
    background-position: -200% 0;
  }
}
@media (prefers-reduced-motion: reduce) {
  .ft-skel .sk {
    animation: none;
  }
  .tw {
    transition: none;
  }
}
.ft-fail {
  display: grid;
  gap: 8px;
  padding: 12px 14px;
  color: var(--bad);
}
.ft-none {
  display: grid;
  gap: 8px;
  justify-items: start;
  padding: 10px 14px;
}
.ft-foot {
  flex: none;
  padding: 7px 12px;
  border-top: 1px solid var(--line);
  font-size: 11.5px;
}
</style>
