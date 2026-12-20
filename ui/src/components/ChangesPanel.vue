<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { api, qs } from '../api'
import { go, project, reveal, state } from '../store'
import { act, confirm, copyText, onAct, openMenu, openProjectPicker, panels, toast } from '../ui'
import Icon from './Icon.vue'
import FileIcon from './FileIcon.vue'

const props = defineProps<{ active: boolean }>()

const gitInfo = ref<any>(null)
const gitLoading = ref(false)
const diffFile = ref('')
const diffText = ref('')
const diffLoading = ref(false)

async function loadGit() {
  if (!project.value) {
    gitInfo.value = null
    panels.changesCount = 0
    return
  }
  gitLoading.value = true
  try {
    gitInfo.value = await api.get('git/status' + qs({ project: project.value.id, thread: state.threadId || undefined }))
    panels.changesCount = gitInfo.value?.files?.length || 0
    if (diffFile.value && !gitInfo.value.files?.some((f: any) => f.path === diffFile.value)) {
      diffFile.value = ''
      diffText.value = ''
    } else if (diffFile.value) {
      void openDiff(diffFile.value, true)
    }
  } catch {
    gitInfo.value = null
    panels.changesCount = 0
  } finally {
    gitLoading.value = false
  }
}

async function openDiff(file: string, quiet = false) {
  if (!project.value) return
  if (!quiet && diffFile.value !== file) {
    diffText.value = ''
    diffLoading.value = true
  }
  diffFile.value = file
  commentLineKey.value = ''
  try {
    const r = await api.get('git/diff' + qs({ project: project.value.id, file, thread: state.threadId || undefined }))
    if (diffFile.value === file) diffText.value = r.diff
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    diffLoading.value = false
  }
}

watch(
  [() => props.active, () => state.projectId, () => state.threadId],
  ([active], prev) => {
    const changedCtx = !prev || prev[1] !== state.projectId || prev[2] !== state.threadId
    if (changedCtx) {
      diffFile.value = ''
      diffText.value = ''
      gitInfo.value = null
      commentLineKey.value = ''
    }
    if (active || changedCtx) void loadGit()
  },
  { immediate: true },
)

interface DiffLine {
  key: string
  text: string
  cls: string
  lineNo: number | null
  commentable: boolean
}
const diffLines = computed<DiffLine[]>(() => {
  let oldLn = 0
  let newLn = 0
  return diffText.value.split('\n').map((l, idx) => {
    const hunk = l.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/)
    if (hunk) {
      oldLn = Number(hunk[1])
      newLn = Number(hunk[2])
      return { key: `${diffFile.value}:${idx}`, text: l, cls: 'hunk', lineNo: null, commentable: false }
    }
    if (l.startsWith('diff ') || l.startsWith('index ') || l.startsWith('+++') || l.startsWith('---') || l.startsWith('new file:')) {
      return { key: `${diffFile.value}:${idx}`, text: l, cls: 'meta', lineNo: null, commentable: false }
    }
    if (l.startsWith('+')) {
      const n = newLn++
      return { key: `${diffFile.value}:+${n}:${idx}`, text: l, cls: 'add', lineNo: n || idx + 1, commentable: true }
    }
    if (l.startsWith('-')) {
      const n = oldLn++
      return { key: `${diffFile.value}:-${n}:${idx}`, text: l, cls: 'del', lineNo: n || idx + 1, commentable: true }
    }
    const n = newLn > 0 ? newLn++ : null
    if (oldLn > 0) oldLn++
    return { key: `${diffFile.value}:${idx}`, text: l, cls: '', lineNo: n, commentable: n !== null }
  })
})

interface DiffComment {
  id: string
  file: string
  line: number
  snippet: string
  body: string
}
const diffComments = ref<DiffComment[]>([])
const commentLineKey = ref('')
const commentDraft = ref('')

function startLineComment(l: DiffLine) {
  if (!l.commentable || !l.lineNo) return
  commentLineKey.value = commentLineKey.value === l.key ? '' : l.key
  commentDraft.value = ''
}
function saveLineComment(l: DiffLine) {
  const body = commentDraft.value.trim()
  if (!body || !l.lineNo || !diffFile.value) return
  diffComments.value.push({
    id: String(Date.now()) + Math.random(),
    file: diffFile.value,
    line: l.lineNo,
    snippet: l.text.slice(0, 120),
    body,
  })
  commentDraft.value = ''
  commentLineKey.value = ''
}
function sendDiffCommentsToAgent() {
  if (!diffComments.value.length) return
  const lines = ['Please address these inline diff review comments:', '']
  for (const c of diffComments.value) {
    lines.push(`- \`${c.file}:${c.line}\`: ${c.body}`)
    if (c.snippet.trim()) lines.push(`  > \`${c.snippet.trim()}\``)
  }
  diffComments.value = []
  if (state.view !== 'workspace') go('workspace')
  nextTick(() => act('composer:insert', lines.join('\n')))
  toast('Review comments inserted into the composer', 'success', { duration: 2200 })
}

async function toggleStageFile(f: any) {
  if (!project.value) return
  try {
    gitInfo.value = await api.post(f.staged ? 'git/unstage' : 'git/stage', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      files: [f.path],
    })
    panels.changesCount = gitInfo.value?.files?.length || 0
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function revertChangedFile(f: any) {
  if (!project.value) return
  const ok = await confirm({
    title: `Revert ${f.path}?`,
    body: f.state === 'untracked' ? 'This deletes the untracked file from disk.' : 'This discards uncommitted changes in this file back to HEAD.',
    confirmLabel: 'Revert file',
    danger: true,
  })
  if (!ok) return
  try {
    gitInfo.value = await api.post('git/revert', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      file: f.path,
    })
    panels.changesCount = gitInfo.value?.files?.length || 0
    if (diffFile.value === f.path) {
      diffFile.value = ''
      diffText.value = ''
    }
    toast(`Reverted ${f.path}`, 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

const commitMsg = ref('')
const commitStageAll = ref(true)
const committing = ref(false)
const showPrBox = ref(false)
const prTitle = ref('')
const prBody = ref('')
const prBase = ref('')
const prDraft = ref(false)
const creatingPr = ref(false)

async function runCommit() {
  if (!project.value || !commitMsg.value.trim() || committing.value) return
  committing.value = true
  try {
    const r = await api.post('git/commit', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      message: commitMsg.value.trim(),
      stage_all: commitStageAll.value,
    })
    commitMsg.value = ''
    gitInfo.value = r.status
    panels.changesCount = gitInfo.value?.files?.length || 0
    diffFile.value = ''
    diffText.value = ''
    toast(`Committed ${r.hash || ''}`, 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    committing.value = false
  }
}
async function runCreatePr() {
  if (!project.value || !prTitle.value.trim() || creatingPr.value) return
  creatingPr.value = true
  try {
    const r = await api.post('git/pr', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      title: prTitle.value.trim(),
      body: prBody.value,
      base: prBase.value.trim(),
      draft: prDraft.value,
    })
    prTitle.value = ''
    prBody.value = ''
    showPrBox.value = false
    toast('Pull request created', 'success', {
      duration: 8000,
      action: r.url ? { label: 'Open PR', run: () => api.post('open', { url: r.url }).catch(() => {}) } : undefined,
    })
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    creatingPr.value = false
  }
}

function fileMenu(e: MouseEvent, f: any) {
  const p = project.value
  if (!p) return
  openMenu(e, [
    { label: 'Show diff', icon: 'diff', run: () => openDiff(f.path) },
    { label: 'Open in the editor', icon: 'code', disabled: f.state === 'deleted', run: () => (go('code'), nextTick(() => act('code:open', f.path))) },
    { label: 'Show in file explorer', icon: 'reveal', disabled: f.state === 'deleted', run: () => reveal(p.id, f.path) },
    { sep: true },
    { label: 'Copy path', icon: 'copy', run: () => copyText(f.path, 'Path copied') },
    {
      label: 'Mention in message',
      icon: 'enter',
      run: () => {
        if (state.view !== 'workspace') go('workspace')
        nextTick(() => act('composer:mention', f.path))
      },
    },
  ])
}

let offRefresh: (() => void) | null = null
onMounted(() => {
  offRefresh = onAct('git:refresh', () => void loadGit())
})
onBeforeUnmount(() => offRefresh?.())
</script>

<template>
  <div class="chg-pane">
    <div v-if="!project" class="chg-empty">
      <Icon name="diff" :size="22" class="faint" />
      <strong>No project open</strong>
      <p class="small muted">Open or create a project folder to inspect working tree diffs, review lines, and commit.</p>
      <button type="button" class="btn sm primary" @click="openProjectPicker('open')"><Icon name="folder-plus" :size="13" /> Open project</button>
    </div>

    <template v-else>
      <header class="chg-head">
        <span v-if="gitInfo?.is_repo" class="chip"><Icon name="branch" :size="12" /> {{ gitInfo.branch }}</span>
        <span v-else class="small muted">{{ project.name }}</span>
        <span class="grow"></span>
        <button type="button" v-tip.bottom="'Refresh working tree'" class="icon-btn" aria-label="Refresh changes" @click="loadGit">
          <Icon name="refresh" :size="14" :class="{ turning: gitLoading }" />
        </button>
      </header>

      <div v-if="!gitInfo && gitLoading" class="sk-files" aria-hidden="true">
        <span v-for="i in 5" :key="i" class="sk" :style="{ width: 40 + ((i * 23) % 45) + '%' }"></span>
      </div>
      <p v-else-if="!gitInfo" class="muted small pad">Couldn't read the working tree.</p>
      <p v-else-if="!gitInfo.is_repo" class="muted small pad">{{ gitInfo.reason }}.</p>
      <template v-else>
        <div v-if="diffComments.length" class="cmt-bar small">
          <span class="grow"><strong>{{ diffComments.length }}</strong> review {{ diffComments.length === 1 ? 'comment' : 'comments' }} ready</span>
          <button type="button" class="btn sm primary" @click="sendDiffCommentsToAgent"><Icon name="send" :size="12" /> Send to agent</button>
          <button type="button" v-tip="'Clear comments'" class="icon-btn" aria-label="Clear comments" @click="diffComments = []"><Icon name="x" :size="13" /></button>
        </div>

        <div v-if="!gitInfo.files.length" class="clean">
          <Icon name="success" :size="20" />
          <strong>Working tree is clean</strong>
          <span class="muted small">Files the agent changes will show up here.</span>
        </div>
        <div v-else class="files">
          <div v-for="f in gitInfo.files" :key="f.path" class="file-row" :class="{ current: f.path === diffFile }">
            <button type="button" class="file" :class="{ current: f.path === diffFile }" @click="openDiff(f.path)" @contextmenu="fileMenu($event, f)">
              <span class="fstate" :class="f.state">{{ f.state[0].toUpperCase() }}</span>
              <FileIcon :name="f.path.split('/').pop() || f.path" :size="15" />
              <span class="truncate mono">{{ f.path }}</span>
              <span v-if="f.staged" class="chip good staged-tag">Staged</span>
              <span v-if="f.state === 'untracked'" class="small faint">new</span>
              <span v-else class="num small"><span class="plus">+{{ f.added }}</span> <span class="minus">−{{ f.deleted }}</span></span>
            </button>
            <div class="file-acts">
              <button type="button" v-tip="f.staged ? 'Unstage file' : 'Stage file'" class="icon-btn" :aria-label="f.staged ? 'Unstage' : 'Stage'" @click.stop="toggleStageFile(f)">
                <Icon :name="f.staged ? 'undo' : 'plus'" :size="13" />
              </button>
              <button type="button" v-tip="'Revert file'" class="icon-btn" aria-label="Revert file" @click.stop="revertChangedFile(f)">
                <Icon name="revert" :size="13" />
              </button>
            </div>
          </div>
        </div>

        <div
          v-if="diffFile"
          class="diff mono"
          @contextmenu="openMenu($event, [{ label: 'Copy diff', icon: 'copy', run: () => copyText(diffText, 'Diff copied') }, { label: 'Copy path', icon: 'copy', run: () => copyText(diffFile, 'Path copied') }])"
        >
          <div v-if="diffLoading" class="sk-files"><span v-for="i in 8" :key="i" class="sk" :style="{ width: 30 + ((i * 41) % 60) + '%' }"></span></div>
          <div v-else class="diff-inner">
            <template v-for="l in diffLines" :key="l.key">
              <div class="dl" :class="[l.cls, { commentable: l.commentable }]" @click="startLineComment(l)">
                <span class="dl-no">{{ l.lineNo ?? '' }}</span>
                <span class="dl-txt">{{ l.text || ' ' }}</span>
              </div>
              <div v-if="commentLineKey === l.key" class="dl-cmt">
                <input
                  v-model="commentDraft"
                  class="field grow"
                  :placeholder="`Comment on ${diffFile}:${l.lineNo}…`"
                  @keydown.enter="saveLineComment(l)"
                  @keydown.esc.stop="commentLineKey = ''"
                />
                <button type="button" class="btn sm primary" :disabled="!commentDraft.trim()" @click="saveLineComment(l)">Add</button>
                <button type="button" class="btn sm quiet" @click="commentLineKey = ''">Cancel</button>
              </div>
            </template>
          </div>
        </div>
        <p v-else-if="gitInfo.files.length" class="muted small pad">Pick a file to see its diff. Click any diff line to add a review comment.</p>

        <div class="git-foot">
          <div class="git-commit-row">
            <input v-model="commitMsg" class="field grow" placeholder="Commit message…" aria-label="Commit message" @keydown.enter="runCommit" />
            <button type="button" class="btn sm primary" :disabled="!commitMsg.trim() || committing" :class="{ busy: committing }" @click="runCommit">
              <Icon name="commit" :size="13" /> Commit
            </button>
          </div>
          <div class="git-meta-row small">
            <label class="check"><input v-model="commitStageAll" type="checkbox" /> <span>Stage all</span></label>
            <span class="grow"></span>
            <button type="button" class="btn sm quiet" @click="showPrBox = !showPrBox"><Icon name="pr" :size="13" /> {{ showPrBox ? 'Hide PR' : 'Create PR' }}</button>
          </div>
          <div v-if="showPrBox" class="pr-box">
            <input v-model="prTitle" class="field" placeholder="Pull request title" aria-label="Pull request title" />
            <textarea v-model="prBody" class="field" rows="3" placeholder="Summary / test plan (optional)" aria-label="Pull request body"></textarea>
            <div class="git-meta-row small">
              <input v-model="prBase" class="field" placeholder="Base branch (optional)" style="width: 150px" aria-label="Base branch" />
              <label class="check"><input v-model="prDraft" type="checkbox" /> <span>Draft</span></label>
              <span class="grow"></span>
              <button type="button" class="btn sm primary" :disabled="!prTitle.trim() || creatingPr" :class="{ busy: creatingPr }" @click="runCreatePr">Create PR</button>
            </div>
          </div>
        </div>
      </template>
    </template>
  </div>
</template>

<style scoped>
.chg-pane {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-width: 0;
  min-height: 0;
  background: var(--surface);
  overflow: hidden;
}
.chg-empty {
  display: grid;
  justify-items: center;
  align-content: center;
  gap: 8px;
  flex: 1;
  padding: 28px 24px;
  text-align: center;
}
.chg-head {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 36px;
  padding: 0 10px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
  flex: none;
}
.grow {
  flex: 1;
}
.turning {
  animation: spin 800ms linear infinite;
}
.pad {
  padding: 12px;
}
.sk-files {
  display: grid;
  gap: 12px;
  padding: 14px 12px;
}
.clean {
  display: grid;
  justify-items: center;
  align-content: center;
  flex: 1;
  gap: 5px;
  padding: 36px 20px;
  text-align: center;
  color: var(--good);
}
.clean strong {
  color: var(--ink);
}
.files {
  max-height: 36%;
  overflow-y: auto;
  padding: 4px;
  flex: none;
}
.file-row {
  display: flex;
  align-items: center;
  gap: 2px;
  border-radius: var(--r-sm);
}
.file-row:hover {
  background: var(--hover);
}
.file-row .file {
  flex: 1;
  min-width: 0;
}
.file {
  display: grid;
  grid-template-columns: 16px 16px minmax(0, 1fr) auto;
  gap: 6px;
  align-items: center;
  width: 100%;
  padding: 5px 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  text-align: left;
  cursor: pointer;
  font-size: 12px;
  transition: background-color var(--t-fast) ease;
}
.file:hover {
  background: var(--hover);
}
.file.current {
  background: var(--selected);
}
.file-acts {
  display: flex;
  gap: 1px;
  padding-right: 4px;
  opacity: 0.4;
}
.file-row:hover .file-acts {
  opacity: 1;
}
.staged-tag {
  font-size: 10.5px;
  padding: 0 5px;
}
.fstate {
  font-weight: 800;
  font-size: 11px;
  color: var(--warn);
}
.fstate.untracked,
.fstate.added {
  color: var(--good);
}
.fstate.deleted {
  color: var(--bad);
}
.plus {
  color: var(--good);
}
.minus {
  color: var(--bad);
}
.cmt-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 8px 10px;
  border-bottom: 1px solid var(--line);
  background: var(--accent-wash);
}
.diff {
  flex: 1;
  overflow: auto;
  border-top: 1px solid var(--line);
  padding: 6px 0;
  font-size: 12px;
  line-height: 1.5;
}
.diff-inner {
  display: grid;
  min-width: max-content;
}
.dl {
  display: flex;
  gap: 8px;
  padding: 0 12px;
  white-space: pre;
}
.dl.commentable {
  cursor: pointer;
}
.dl.commentable:hover {
  filter: brightness(1.08);
}
.dl.add {
  background: var(--good-wash);
}
.dl.del {
  background: var(--bad-wash);
}
.dl.hunk {
  color: var(--series-1);
}
.dl.meta {
  color: var(--ink-3);
}
.dl-no {
  flex: none;
  width: 34px;
  text-align: right;
  color: var(--ink-3);
  user-select: none;
}
.dl-txt {
  white-space: pre;
}
.dl-cmt {
  display: flex;
  gap: 6px;
  padding: 6px 8px;
  background: var(--surface);
  border-top: 1px solid var(--line);
  border-bottom: 1px solid var(--line);
  font-family: var(--font);
}
.git-foot {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px;
  border-top: 1px solid var(--line);
  background: var(--page);
}
.git-commit-row,
.git-meta-row {
  display: flex;
  align-items: center;
  gap: 6px;
}
.pr-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: 6px;
  border-top: 1px solid var(--line);
}
</style>
