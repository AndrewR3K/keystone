<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { api, qs } from '../api'
import { go, project, reveal, state } from '../store'
import { act, confirm, copyText, onAct, openMenu, openProjectPicker, panels, toast } from '../ui'
import DiffViewer from './DiffViewer.vue'
import FileIcon from './FileIcon.vue'
import Icon from './Icon.vue'

const props = defineProps<{ active: boolean }>()

type SubTab = 'changes' | 'history' | 'branches' | 'stashes'
const subTab = ref<SubTab>('changes')

// ---- Core git status & sync ----
const gitInfo = ref<any>(null)
const gitLoading = ref(false)
const syncBusy = ref(false)
const checkpointBusy = ref(false)

// ---- Changes view & Diff state ----
const fileFilter = ref('')
const treeMode = ref(false)
const showConflictsSec = ref(true)
const showStagedSec = ref(true)
const showUnstagedSec = ref(true)

const diffFile = ref('')
const diffScope = ref<'staged' | 'unstaged' | 'all' | 'conflict'>('unstaged')
const diffText = ref('')
const diffLoading = ref(false)

const showBlame = ref(false)
const blameLoading = ref(false)
const blameLines = ref<any[]>([])

interface DiffComment {
  id: string
  file: string
  line: number
  snippet: string
  body: string
}
const diffComments = ref<DiffComment[]>([])

// ---- Commit & PR state ----
const commitMsg = ref('')
const amendMode = ref(false)
const committing = ref(false)
const aiCommitBusy = ref(false)

const showPrBox = ref(false)
const prTitle = ref('')
const prBody = ref('')
const prBase = ref('')
const prDraft = ref(false)
const creatingPr = ref(false)
const aiPrBusy = ref(false)

// ---- AI VCS Review & Smart Split state ----
const aiReviewBusy = ref(false)
const aiReview = ref<any>(null)
const aiSplitBusy = ref(false)
const aiSplit = ref<any>(null)
const committingGroupIdx = ref<number | null>(null)

// ---- History / Commit Graph state ----
const logCommits = ref<any[]>([])
const logLoading = ref(false)
const logAllBranches = ref(false)
const logSearch = ref('')
const logFileFilter = ref('')
const selectedCommitSha = ref('')
const commitDetail = ref<any>(null)
const commitDetailLoading = ref(false)
const commitDiffFile = ref('')
const commitDiffText = ref('')
const commitDiffLoading = ref(false)

// ---- Branches & Worktrees state ----
const branchesData = ref<{ current: string; local: any[]; remote: any[] }>({ current: '', local: [], remote: [] })
const branchesLoading = ref(false)
const newBranchName = ref('')
const newBranchBase = ref('')
const branchBusy = ref(false)
const showRemoteBranches = ref(false)

const worktrees = ref<any[]>([])
const newWtBranch = ref('')
const wtBusy = ref(false)

// ---- Stashes & AI Checkpoints state ----
const stashes = ref<any[]>([])
const stashesLoading = ref(false)
const stashMsg = ref('')
const stashBusy = ref(false)
const selectedStashRef = ref('')
const stashDiffText = ref('')
const stashDiffLoading = ref(false)

// ---- Computed helpers ----
const conflicts = computed<any[]>(() => gitInfo.value?.conflicts || [])
const stagedFiles = computed<any[]>(() => gitInfo.value?.staged_files || [])
const unstagedFiles = computed<any[]>(() => gitInfo.value?.unstaged_files || [])
const totalChangedCount = computed(() => gitInfo.value?.files?.length || 0)

function matchesFilter(path: string): boolean {
  const q = fileFilter.value.trim().toLowerCase()
  return !q || path.toLowerCase().includes(q)
}
const filteredConflicts = computed(() => conflicts.value.filter((f) => matchesFilter(f.path)))
const filteredStaged = computed(() => stagedFiles.value.filter((f) => matchesFilter(f.path)))
const filteredUnstaged = computed(() => unstagedFiles.value.filter((f) => matchesFilter(f.path)))

interface TreeGroup {
  dir: string
  files: any[]
}
function groupByDir(list: any[]): TreeGroup[] {
  const map = new Map<string, any[]>()
  for (const f of list) {
    const idx = f.path.lastIndexOf('/')
    const dir = idx > 0 ? f.path.slice(0, idx) : '.'
    const arr = map.get(dir) || []
    arr.push(f)
    map.set(dir, arr)
  }
  return Array.from(map.entries())
    .sort((a, b) => a[0].localeCompare(b[0]))
    .map(([dir, files]) => ({ dir, files }))
}
const stagedGroups = computed(() => groupByDir(filteredStaged.value))
const unstagedGroups = computed(() => groupByDir(filteredUnstaged.value))

const commitButtonLabel = computed(() => {
  if (amendMode.value) return 'Amend commit'
  if (stagedFiles.value.length > 0) return `Commit (${stagedFiles.value.length})`
  if (totalChangedCount.value > 0) return `Commit All (${totalChangedCount.value})`
  return 'Commit'
})

const hasActiveOperation = computed(
  () =>
    !!gitInfo.value?.in_merge ||
    !!gitInfo.value?.in_rebase ||
    !!gitInfo.value?.in_cherry_pick ||
    conflicts.value.length > 0,
)
const activeOpLabel = computed(() => {
  if (gitInfo.value?.in_rebase) return 'Rebase in progress'
  if (gitInfo.value?.in_cherry_pick) return 'Cherry-pick in progress'
  if (gitInfo.value?.in_merge) return 'Merge in progress'
  return 'Merge conflicts'
})

const LANE_COLORS = ['#ea580c', '#3b82f6', '#10b981', '#a855f7', '#eab308', '#ec4899', '#14b8a6', '#f97316']
function laneColor(lane: number) {
  return LANE_COLORS[lane % LANE_COLORS.length]
}

function sendToChat(prompt: string, msg = 'Inserted into chat composer') {
  if (state.view !== 'workspace') go('workspace')
  nextTick(() => act('composer:insert', prompt))
  toast(msg, 'success', { duration: 2400 })
}

// ---- API loaders ----
function applyStatus(st: any) {
  gitInfo.value = st
  panels.changesCount = st?.files?.length || 0
}

async function loadGit() {
  if (!project.value) {
    gitInfo.value = null
    panels.changesCount = 0
    return
  }
  gitLoading.value = true
  try {
    const st = await api.get('git/status' + qs({ project: project.value.id, thread: state.threadId || undefined }))
    applyStatus(st)
    if (diffFile.value) {
      const stillPresent =
        (diffScope.value === 'staged' && stagedFiles.value.some((f) => f.path === diffFile.value)) ||
        (diffScope.value === 'unstaged' && unstagedFiles.value.some((f) => f.path === diffFile.value)) ||
        (diffScope.value === 'conflict' && conflicts.value.some((f) => f.path === diffFile.value)) ||
        st?.files?.some((f: any) => f.path === diffFile.value)
      if (!stillPresent) {
        diffFile.value = ''
        diffText.value = ''
        showBlame.value = false
      } else {
        void openDiff(diffFile.value, diffScope.value, true)
      }
    }
  } catch {
    gitInfo.value = null
    panels.changesCount = 0
  } finally {
    gitLoading.value = false
  }
}

async function openDiff(file: string, scope: 'staged' | 'unstaged' | 'all' | 'conflict' = 'unstaged', quiet = false) {
  if (!project.value) return
  if (!quiet && (diffFile.value !== file || diffScope.value !== scope)) {
    diffText.value = ''
    diffLoading.value = true
    showBlame.value = false
    blameLines.value = []
  }
  diffFile.value = file
  diffScope.value = scope
  try {
    const r = await api.get(
      'git/diff' + qs({ project: project.value.id, file, scope, thread: state.threadId || undefined }),
    )
    if (diffFile.value === file && diffScope.value === scope) {
      diffText.value = r.diff || ''
    }
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    diffLoading.value = false
  }
}

async function toggleBlame() {
  if (!project.value || !diffFile.value) return
  showBlame.value = !showBlame.value
  if (!showBlame.value) return
  blameLoading.value = true
  try {
    const r = await api.get(
      'git/blame' + qs({ project: project.value.id, file: diffFile.value, thread: state.threadId || undefined }),
    )
    blameLines.value = r.lines || []
  } catch (e: any) {
    toast(e.message, 'error')
    showBlame.value = false
  } finally {
    blameLoading.value = false
  }
}

async function loadLog() {
  if (!project.value || !gitInfo.value?.is_repo) return
  logLoading.value = true
  try {
    const r = await api.get(
      'git/log' +
        qs({
          project: project.value.id,
          thread: state.threadId || undefined,
          limit: 80,
          all: logAllBranches.value ? '1' : undefined,
          file: logFileFilter.value || undefined,
          search: logSearch.value.trim() || undefined,
        }),
    )
    logCommits.value = r.commits || []
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    logLoading.value = false
  }
}

async function inspectCommit(sha: string) {
  if (!project.value || !sha) return
  if (subTab.value !== 'history') {
    subTab.value = 'history'
    if (!logCommits.value.length) void loadLog()
  }
  selectedCommitSha.value = sha
  commitDetailLoading.value = true
  commitDiffFile.value = ''
  commitDiffText.value = ''
  try {
    commitDetail.value = await api.get(
      'git/commit-detail' + qs({ project: project.value.id, sha, thread: state.threadId || undefined }),
    )
    const firstFile = commitDetail.value?.files?.[0]?.path
    if (firstFile) void openCommitFileDiff(sha, firstFile)
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    commitDetailLoading.value = false
  }
}

async function openCommitFileDiff(sha: string, file: string) {
  if (!project.value) return
  commitDiffFile.value = file
  commitDiffLoading.value = true
  try {
    const r = await api.get(
      'git/diff' + qs({ project: project.value.id, commit: sha, file, thread: state.threadId || undefined }),
    )
    if (commitDiffFile.value === file) commitDiffText.value = r.diff || ''
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    commitDiffLoading.value = false
  }
}

async function loadBranches() {
  if (!project.value || !gitInfo.value?.is_repo) return
  branchesLoading.value = true
  try {
    const [br, wt] = await Promise.all([
      api.get('git/branches' + qs({ project: project.value.id, thread: state.threadId || undefined })),
      api.get('git/worktrees' + qs({ project: project.value.id })).catch(() => ({ worktrees: [] })),
    ])
    branchesData.value = { current: br.current || '', local: br.local || [], remote: br.remote || [] }
    worktrees.value = wt.worktrees || []
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    branchesLoading.value = false
  }
}

async function loadStashes() {
  if (!project.value || !gitInfo.value?.is_repo) return
  stashesLoading.value = true
  try {
    const r = await api.get('git/stashes' + qs({ project: project.value.id, thread: state.threadId || undefined }))
    stashes.value = r.stashes || []
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    stashesLoading.value = false
  }
}

async function previewStash(refId: string) {
  if (!project.value) return
  selectedStashRef.value = refId
  stashDiffLoading.value = true
  try {
    const r = await api.get(
      'git/stashes/show' + qs({ project: project.value.id, ref: refId, thread: state.threadId || undefined }),
    )
    if (selectedStashRef.value === refId) stashDiffText.value = r.diff || ''
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    stashDiffLoading.value = false
  }
}

// ---- Stage / Unstage / Hunk / Discard ----
async function stageFiles(files: string[]) {
  if (!project.value) return
  try {
    applyStatus(
      await api.post('git/stage', {
        project_id: project.value.id,
        thread_id: state.threadId || '',
        files,
      }),
    )
    if (diffFile.value && (!files.length || files.includes(diffFile.value))) {
      void openDiff(diffFile.value, 'staged', true)
    }
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function unstageFiles(files: string[]) {
  if (!project.value) return
  try {
    applyStatus(
      await api.post('git/unstage', {
        project_id: project.value.id,
        thread_id: state.threadId || '',
        files,
      }),
    )
    if (diffFile.value && (!files.length || files.includes(diffFile.value))) {
      void openDiff(diffFile.value, 'unstaged', true)
    }
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function handleHunkAction(patch: string, mode: 'stage' | 'unstage' | 'discard') {
  if (!project.value) return
  if (mode === 'discard') {
    const ok = await confirm({
      title: 'Discard this hunk?',
      body: 'This reverts just this hunk in the working tree. Staged changes are untouched.',
      confirmLabel: 'Discard hunk',
      danger: true,
    })
    if (!ok) return
  }
  try {
    const st = await api.post('git/hunk', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      patch,
      mode,
    })
    applyStatus(st)
    if (diffFile.value) void openDiff(diffFile.value, diffScope.value, true)
    toast(mode === 'stage' ? 'Hunk staged' : mode === 'unstage' ? 'Hunk unstaged' : 'Hunk discarded', 'success', {
      duration: 1800,
    })
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function discardFile(f: any, scope: 'unstaged' | 'all' = 'unstaged') {
  if (!project.value) return
  const ok = await confirm({
    title: `Discard changes in ${f.path}?`,
    body:
      f.state === 'untracked'
        ? 'This deletes the untracked file from disk.'
        : scope === 'unstaged'
          ? 'This discards unstaged working-tree edits (staged hunks remain intact).'
          : 'This discards all uncommitted changes in this file back to HEAD.',
    confirmLabel: 'Discard',
    danger: true,
  })
  if (!ok) return
  try {
    applyStatus(
      await api.post('git/revert', {
        project_id: project.value.id,
        thread_id: state.threadId || '',
        file: f.path,
        scope,
      }),
    )
    if (diffFile.value === f.path) {
      diffFile.value = ''
      diffText.value = ''
    }
    toast(`Discarded ${f.path}`, 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function discardAllUnstaged() {
  if (!project.value) return
  const ok = await confirm({
    title: 'Discard all tracked unstaged changes?',
    body: 'All unstaged modifications to tracked files will be reset. Untracked files and staged changes will be kept.',
    confirmLabel: 'Discard tracked changes',
    danger: true,
  })
  if (!ok) return
  try {
    applyStatus(
      await api.post('git/discard-all', {
        project_id: project.value.id,
        thread_id: state.threadId || '',
        include_untracked: false,
      }),
    )
    diffFile.value = ''
    diffText.value = ''
    toast('Discarded unstaged changes', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

// ---- Commit, Amend, Undo, PR ----
async function runCommit() {
  if (!project.value || !commitMsg.value.trim() || committing.value) return
  committing.value = true
  try {
    const stageAll = !amendMode.value && stagedFiles.value.length === 0
    const r = await api.post('git/commit', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      message: commitMsg.value.trim(),
      stage_all: stageAll,
      amend: amendMode.value,
    })
    commitMsg.value = ''
    amendMode.value = false
    aiReview.value = null
    aiSplit.value = null
    applyStatus(r.status)
    diffFile.value = ''
    diffText.value = ''
    toast(`Committed ${r.hash || ''}`, 'success')
    if (subTab.value === 'history') void loadLog()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    committing.value = false
  }
}

async function undoLastCommit() {
  if (!project.value) return
  const ok = await confirm({
    title: 'Undo last commit?',
    body: `Soft-resets HEAD~1 (${gitInfo.value?.head_sha || 'HEAD'}). All changes stay staged and the commit message returns to the input box.`,
    confirmLabel: 'Undo commit',
  })
  if (!ok) return
  try {
    const r = await api.post('git/undo-commit', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
    })
    applyStatus(r.status)
    if (r.message && !commitMsg.value.trim()) commitMsg.value = r.message
    toast(`Undid commit ${r.undone_sha || ''}`, 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

function toggleAmendMode() {
  amendMode.value = !amendMode.value
  if (amendMode.value && !commitMsg.value.trim() && gitInfo.value?.last_commit_subject) {
    commitMsg.value = gitInfo.value.last_commit_subject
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
    void loadGit()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    creatingPr.value = false
  }
}

// ---- Sync / Fetch / Pull / Push ----
async function runFetch() {
  if (!project.value || syncBusy.value) return
  syncBusy.value = true
  try {
    const r = await api.post('git/fetch', { project_id: project.value.id, thread_id: state.threadId || '', prune: true })
    applyStatus(r.status)
    toast('Fetched remote updates', 'success', { duration: 2000 })
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    syncBusy.value = false
  }
}

async function runPull(rebase = false) {
  if (!project.value || syncBusy.value) return
  syncBusy.value = true
  try {
    const r = await api.post('git/pull', { project_id: project.value.id, thread_id: state.threadId || '', rebase })
    applyStatus(r.status)
    if (r.conflicted) {
      toast('Pull hit merge conflicts — resolve them below or click Ask AI.', 'error')
    } else {
      toast(rebase ? 'Pulled (rebase) successfully' : 'Pulled latest changes', 'success')
    }
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    syncBusy.value = false
  }
}

async function runPush(setUpstream = false) {
  if (!project.value || syncBusy.value) return
  syncBusy.value = true
  try {
    const r = await api.post('git/push', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      set_upstream: setUpstream,
    })
    applyStatus(r.status)
    toast('Pushed to remote', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    syncBusy.value = false
  }
}

async function runSync() {
  if (!project.value || syncBusy.value) return
  syncBusy.value = true
  try {
    const f = await api.post('git/fetch', { project_id: project.value.id, thread_id: state.threadId || '', prune: true })
    applyStatus(f.status)
    if ((f.status?.behind || 0) > 0) {
      const p = await api.post('git/pull', { project_id: project.value.id, thread_id: state.threadId || '', rebase: false })
      applyStatus(p.status)
      if (p.conflicted) {
        toast('Sync paused: merge conflicts need resolution.', 'error')
        return
      }
    }
    if ((gitInfo.value?.ahead || 0) > 0 || !gitInfo.value?.upstream) {
      const pu = await api.post('git/push', {
        project_id: project.value.id,
        thread_id: state.threadId || '',
        set_upstream: !gitInfo.value?.upstream,
      })
      applyStatus(pu.status)
    }
    toast('Branch synced with remote', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    syncBusy.value = false
  }
}

// ---- AI Checkpoints & Stashes ----
async function quickCheckpoint() {
  if (!project.value || checkpointBusy.value) return
  checkpointBusy.value = true
  try {
    const now = new Date()
    const stamp = now.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
    const r = await api.post('git/stashes', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      message: `Checkpoint ${stamp}`,
      include_untracked: true,
      snapshot_only: true,
    })
    applyStatus(r.status)
    stashes.value = r.stashes || []
    toast('AI Checkpoint saved (working tree kept intact)', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    checkpointBusy.value = false
  }
}

async function saveStash(snapshotOnly: boolean) {
  if (!project.value || stashBusy.value) return
  stashBusy.value = true
  try {
    const r = await api.post('git/stashes', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      message: stashMsg.value.trim(),
      include_untracked: true,
      snapshot_only: snapshotOnly,
    })
    stashMsg.value = ''
    applyStatus(r.status)
    stashes.value = r.stashes || []
    toast(snapshotOnly ? 'Checkpoint saved' : 'Changes stashed', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    stashBusy.value = false
  }
}

async function applyOrPopStash(refId: string, pop: boolean) {
  if (!project.value) return
  try {
    const r = await api.post('git/stashes/apply', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      ref: refId,
      pop,
    })
    applyStatus(r.status)
    stashes.value = r.stashes || []
    if (pop && selectedStashRef.value === refId) {
      selectedStashRef.value = ''
      stashDiffText.value = ''
    }
    toast(r.conflicted ? 'Applied with merge conflicts — check Changes tab.' : pop ? 'Stash popped' : 'Snapshot applied', r.conflicted ? 'error' : 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function dropStash(refId: string) {
  if (!project.value) return
  const ok = await confirm({
    title: `Drop ${refId}?`,
    body: 'This permanently removes the saved stash/checkpoint.',
    confirmLabel: 'Drop',
    danger: true,
  })
  if (!ok) return
  try {
    const r = await api.post('git/stashes/drop', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      ref: refId,
    })
    applyStatus(r.status)
    stashes.value = r.stashes || []
    if (selectedStashRef.value === refId) {
      selectedStashRef.value = ''
      stashDiffText.value = ''
    }
    toast('Dropped stash', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

// ---- Branches, Merge, Conflicts, Worktrees ----
async function checkoutBranch(name: string) {
  if (!project.value || branchBusy.value) return
  branchBusy.value = true
  try {
    const r = await api.post('git/branches/checkout', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      name,
    })
    applyStatus(r.status)
    toast(`Switched to ${name}`, 'success')
    void loadBranches()
    if (subTab.value === 'history') void loadLog()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    branchBusy.value = false
  }
}

async function createBranch() {
  if (!project.value || !newBranchName.value.trim() || branchBusy.value) return
  branchBusy.value = true
  try {
    const r = await api.post('git/branches/create', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      name: newBranchName.value.trim(),
      base: newBranchBase.value.trim(),
      checkout: true,
    })
    newBranchName.value = ''
    newBranchBase.value = ''
    applyStatus(r.status)
    toast(`Created & switched to ${r.branch}`, 'success')
    void loadBranches()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    branchBusy.value = false
  }
}

async function deleteBranch(name: string, force = false) {
  if (!project.value) return
  const ok = await confirm({
    title: `Delete branch ${name}?`,
    body: force ? 'Force-deletes the branch even if it has unmerged commits.' : 'Deletes the local branch (fails safely if unmerged).',
    confirmLabel: force ? 'Force delete' : 'Delete branch',
    danger: true,
  })
  if (!ok) return
  try {
    const r = await api.post('git/branches/delete', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      name,
      force,
    })
    if (r.branches) branchesData.value = r.branches
    toast(`Deleted ${name}`, 'success')
  } catch (e: any) {
    if (!force && String(e.message || '').toLowerCase().includes('not fully merged')) {
      toast(e.message, 'error', {
        duration: 8000,
        action: { label: 'Force delete', run: () => void deleteBranch(name, true) },
      })
    } else {
      toast(e.message, 'error')
    }
  }
}

async function mergeBranchIntoCurrent(source: string) {
  if (!project.value) return
  const ok = await confirm({
    title: `Merge ${source} into ${gitInfo.value?.branch || 'current branch'}?`,
    body: 'Runs git merge --no-edit. If conflicts occur, you can resolve them inline or ask AI to resolve them.',
    confirmLabel: 'Merge',
  })
  if (!ok) return
  try {
    const r = await api.post('git/merge', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      source,
    })
    applyStatus(r.status)
    if (r.conflicted) {
      subTab.value = 'changes'
      toast(`Merge conflicts from ${source} — resolve below or ask AI.`, 'error')
    } else {
      toast(`Merged ${source}`, 'success')
    }
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function abortActiveOp() {
  if (!project.value) return
  const ok = await confirm({
    title: `Abort ${activeOpLabel.value.toLowerCase()}?`,
    body: 'Restores the branch to its state before the operation started.',
    confirmLabel: 'Abort',
    danger: true,
  })
  if (!ok) return
  try {
    const r = await api.post('git/abort', { project_id: project.value.id, thread_id: state.threadId || '' })
    applyStatus(r.status)
    toast(`Aborted ${r.aborted}`, 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function resolveConflict(file: string, strategy: 'ours' | 'theirs' | 'mark_resolved') {
  if (!project.value) return
  try {
    applyStatus(
      await api.post('git/conflicts/resolve', {
        project_id: project.value.id,
        thread_id: state.threadId || '',
        file,
        strategy,
      }),
    )
    toast(`Resolved ${file} (${strategy})`, 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function askAiResolveConflict(file: string) {
  if (!project.value) return
  try {
    const ctx = await api.get(
      'git/conflicts/context' + qs({ project: project.value.id, file, thread: state.threadId || undefined }),
    )
    const lines = [
      `Please resolve the Git merge conflicts in \`${file}\` (branch \`${ctx.branch || gitInfo.value?.branch || ''}\`).`,
      'Preserve the intended behavior from both sides where possible, remove all conflict markers (`<<<<<<<`, `=======`, `>>>>>>>`), verify the file compiles/passes checks, and leave the file ready to stage.',
      '',
    ]
    for (const [idx, b] of (ctx.blocks || []).entries()) {
      lines.push(`### Conflict #${idx + 1} (lines ${b.start_line}-${b.end_line})`)
      lines.push(`**Ours (${b.ours_label || 'HEAD'}):**\n\`\`\`\n${b.ours}\n\`\`\``)
      lines.push(`**Theirs (${b.theirs_label || 'incoming'}):**\n\`\`\`\n${b.theirs}\n\`\`\`\n`)
    }
    sendToChat(lines.join('\n'), `Conflict context for ${file} sent to composer`)
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function createWorktree() {
  if (!project.value || !newWtBranch.value.trim() || wtBusy.value) return
  wtBusy.value = true
  try {
    await api.post('git/worktrees', {
      project_id: project.value.id,
      branch: newWtBranch.value.trim(),
      base: '',
    })
    newWtBranch.value = ''
    toast('Worktree created', 'success')
    void loadBranches()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    wtBusy.value = false
  }
}

async function removeWorktree(wtPath: string) {
  if (!project.value) return
  const ok = await confirm({
    title: 'Remove worktree?',
    body: `Removes git worktree at ${wtPath}.`,
    confirmLabel: 'Remove',
    danger: true,
  })
  if (!ok) return
  try {
    const r = await api.post('git/worktrees/remove', {
      project_id: project.value.id,
      path: wtPath,
      force: false,
    })
    worktrees.value = r.worktrees || []
    toast('Worktree removed', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

// ---- History actions ----
async function runCherryPick(sha: string) {
  if (!project.value) return
  try {
    const r = await api.post('git/cherry-pick', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      sha,
    })
    applyStatus(r.status)
    if (r.conflicted) {
      subTab.value = 'changes'
      toast('Cherry-pick hit conflicts — resolve them in Changes.', 'error')
    } else {
      toast(`Cherry-picked ${sha.slice(0, 7)}`, 'success')
      void loadLog()
    }
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function runRevertCommit(sha: string) {
  if (!project.value) return
  const ok = await confirm({
    title: `Revert commit ${sha.slice(0, 7)}?`,
    body: 'Creates a new revert commit undoing the changes introduced by this commit.',
    confirmLabel: 'Revert commit',
  })
  if (!ok) return
  try {
    const r = await api.post('git/revert-commit', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      sha,
    })
    applyStatus(r.status)
    if (r.conflicted) {
      subTab.value = 'changes'
      toast('Revert hit conflicts — resolve them in Changes.', 'error')
    } else {
      toast(`Reverted ${sha.slice(0, 7)}`, 'success')
      void loadLog()
    }
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

function explainCommitWithAi(c: any) {
  const files = (commitDetail.value?.files || []).map((f: any) => `- \`${f.path}\` (+${f.added} −${f.deleted})`).join('\n')
  sendToChat(
    `Explain commit \`${c.short_hash}\` ("${c.subject}") in plain terms: what changed, why it matters, and any subtle risks.\n\nChanged files:\n${files}`,
    'Commit explanation prompt sent to composer',
  )
}

// ---- AI-Native VCS Superpowers ----
async function generateAiCommitMsg() {
  if (!project.value || aiCommitBusy.value) return
  aiCommitBusy.value = true
  try {
    const r = await api.post('git/ai/commit-message', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      scope: stagedFiles.value.length > 0 ? 'staged' : 'auto',
    })
    commitMsg.value = r.message || ''
    toast(`Drafted via ${r.model || r.seat}`, 'success', { duration: 2200 })
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    aiCommitBusy.value = false
  }
}

async function generateAiPrDraft() {
  if (!project.value || aiPrBusy.value) return
  aiPrBusy.value = true
  try {
    const r = await api.post('git/ai/pr-draft', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      base: prBase.value.trim(),
    })
    prTitle.value = r.title || ''
    prBody.value = r.body || ''
    if (!prBase.value.trim() && r.base) prBase.value = r.base
    toast(`PR drafted via ${r.model || r.seat}`, 'success', { duration: 2200 })
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    aiPrBusy.value = false
  }
}

async function runAiReview() {
  if (!project.value || aiReviewBusy.value) return
  aiReviewBusy.value = true
  aiSplit.value = null
  try {
    aiReview.value = await api.post('git/ai/review', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      scope: stagedFiles.value.length > 0 ? 'staged' : 'auto',
    })
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    aiReviewBusy.value = false
  }
}

async function runAiSplitPlan() {
  if (!project.value || aiSplitBusy.value) return
  aiSplitBusy.value = true
  aiReview.value = null
  try {
    aiSplit.value = await api.post('git/ai/split-plan', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
    })
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    aiSplitBusy.value = false
  }
}

async function commitSplitGroup(group: any, idx: number) {
  if (!project.value || committingGroupIdx.value !== null) return
  committingGroupIdx.value = idx
  try {
    // Unstage everything first so ONLY this group's files enter the atomic commit
    if (stagedFiles.value.length > 0) {
      await api.post('git/unstage', { project_id: project.value.id, thread_id: state.threadId || '', files: [] })
    }
    await api.post('git/stage', { project_id: project.value.id, thread_id: state.threadId || '', files: group.files })
    const r = await api.post('git/commit', {
      project_id: project.value.id,
      thread_id: state.threadId || '',
      message: group.message,
      stage_all: false,
      amend: false,
    })
    applyStatus(r.status)
    if (aiSplit.value?.groups) {
      aiSplit.value.groups.splice(idx, 1)
      if (!aiSplit.value.groups.length) aiSplit.value = null
    }
    toast(`Committed group ${r.hash || ''}: ${group.title}`, 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    committingGroupIdx.value = null
  }
}

function fixIssueWithAi(issue: any) {
  const loc = issue.file ? `\`${issue.file}${issue.line ? ':' + issue.line : ''}\`` : 'the current diff'
  sendToChat(
    `Please fix this pre-commit review issue in ${loc}:\n- **${issue.title}** (${issue.severity}): ${issue.detail}${issue.suggestion ? `\n- Suggested fix: ${issue.suggestion}` : ''}`,
    'Review issue sent to composer',
  )
}

function runDeslopDiff() {
  sendToChat('/deslop', 'Deslop command inserted — press Enter to run')
}

// ---- DiffViewer callbacks ----
function onAddDiffComment(c: { file: string; line: number; snippet: string; body: string }) {
  diffComments.value.push({ id: String(Date.now()) + Math.random(), ...c })
}

function sendDiffCommentsToAgent() {
  if (!diffComments.value.length) return
  const lines = ['Please address these inline diff review comments:', '']
  for (const c of diffComments.value) {
    lines.push(`- \`${c.file}:${c.line}\`: ${c.body}`)
    if (c.snippet.trim()) lines.push(`  > \`${c.snippet.trim()}\``)
  }
  diffComments.value = []
  sendToChat(lines.join('\n'), 'Review comments inserted into composer')
}

function onAskHunk(file: string, header: string, body: string) {
  sendToChat(
    `Review and explain this hunk in \`${file}\` (${header}):\n\`\`\`diff\n${body.slice(0, 2400)}\n\`\`\``,
    'Hunk sent to composer',
  )
}

function onExplainDiff(file: string, text: string) {
  sendToChat(
    `Summarize the changes in \`${file}\` and flag any edge cases or bugs:\n\`\`\`diff\n${text.slice(0, 4500)}\n\`\`\``,
    'File diff sent to composer',
  )
}

function openFileInEditor(file: string) {
  go('code')
  nextTick(() => act('code:open', file))
}

// ---- Menus ----
async function openBranchQuickMenu(e: MouseEvent) {
  if (!project.value) return
  if (!branchesData.value.local.length) await loadBranches()
  const items: any[] = [
    { heading: 'Switch branch' },
    ...branchesData.value.local.slice(0, 12).map((b: any) => ({
      label: b.name,
      icon: 'branch',
      checked: b.current,
      hint: b.ahead || b.behind ? `${b.behind ? '↓' + b.behind : ''} ${b.ahead ? '↑' + b.ahead : ''}`.trim() : b.sha,
      run: () => {
        if (!b.current) void checkoutBranch(b.name)
      },
    })),
    { sep: true },
    {
      label: 'Create branch / manage worktrees…',
      icon: 'plus',
      run: () => {
        subTab.value = 'branches'
        void loadBranches()
      },
    },
  ]
  openMenu(e.currentTarget as HTMLElement, items)
}

function openSyncMenu(e: MouseEvent) {
  openMenu(e.currentTarget as HTMLElement, [
    { label: 'Sync (Pull & Push)', icon: 'sync', run: () => void runSync() },
    { sep: true },
    { label: 'Fetch all (prune)', icon: 'refresh', run: () => void runFetch() },
    { label: 'Pull', icon: 'arrow-down', run: () => void runPull(false) },
    { label: 'Pull (rebase)', icon: 'arrow-down', run: () => void runPull(true) },
    { label: 'Push', icon: 'arrow-up', run: () => void runPush(false) },
    { label: 'Publish / Set upstream', icon: 'branch', run: () => void runPush(true) },
  ])
}

function openCommitMenu(e: MouseEvent) {
  openMenu(e.currentTarget as HTMLElement, [
    {
      label: amendMode.value ? 'Normal commit mode' : 'Amend last commit',
      icon: 'edit',
      checked: amendMode.value,
      disabled: !!gitInfo.value?.unborn,
      run: () => toggleAmendMode(),
    },
    {
      label: 'Undo last commit (keep changes)',
      icon: 'undo',
      disabled: !gitInfo.value?.can_undo_commit,
      run: () => void undoLastCommit(),
    },
    { sep: true },
    {
      label: showPrBox.value ? 'Hide PR composer' : 'Create Pull Request…',
      icon: 'pr',
      run: () => {
        showPrBox.value = !showPrBox.value
      },
    },
    {
      label: 'Save AI Checkpoint (non-destructive)',
      icon: 'camera',
      disabled: totalChangedCount.value === 0,
      run: () => void quickCheckpoint(),
    },
  ])
}

function fileMenu(e: MouseEvent, f: any, scope: 'staged' | 'unstaged' | 'conflict') {
  const p = project.value
  if (!p) return
  openMenu(e, [
    { label: 'Show diff', icon: 'diff', run: () => openDiff(f.path, scope) },
    scope === 'unstaged' ? { label: 'Stage file', icon: 'plus', run: () => stageFiles([f.path]) } : false,
    scope === 'staged' ? { label: 'Unstage file', icon: 'undo', run: () => unstageFiles([f.path]) } : false,
    scope === 'unstaged' ? { label: 'Discard unstaged changes', icon: 'revert', danger: true, run: () => discardFile(f, 'unstaged') } : false,
    { sep: true },
    {
      label: 'File history',
      icon: 'history',
      run: () => {
        logFileFilter.value = f.path
        subTab.value = 'history'
        void loadLog()
      },
    },
    { label: 'Open in editor', icon: 'code', disabled: f.state === 'deleted', run: () => openFileInEditor(f.path) },
    { label: 'Show in file explorer', icon: 'reveal', disabled: f.state === 'deleted', run: () => reveal(p.id, f.path) },
    { sep: true },
    { label: 'Copy path', icon: 'copy', run: () => copyText(f.path, 'Path copied') },
    {
      label: 'Mention in chat',
      icon: 'enter',
      run: () => {
        if (state.view !== 'workspace') go('workspace')
        nextTick(() => act('composer:mention', f.path))
      },
    },
  ])
}

// ---- Lifecycle & watchers ----
watch(
  [() => props.active, () => state.projectId, () => state.threadId],
  ([active], prev) => {
    const changedCtx = !prev || prev[1] !== state.projectId || prev[2] !== state.threadId
    if (changedCtx) {
      diffFile.value = ''
      diffText.value = ''
      gitInfo.value = null
      aiReview.value = null
      aiSplit.value = null
      logCommits.value = []
      selectedCommitSha.value = ''
      commitDetail.value = null
      branchesData.value = { current: '', local: [], remote: [] }
      stashes.value = []
      selectedStashRef.value = ''
      stashDiffText.value = ''
      logFileFilter.value = ''
      showBlame.value = false
    }
    if (active || changedCtx) {
      void loadGit().then(() => {
        if (subTab.value === 'history') void loadLog()
        if (subTab.value === 'branches') void loadBranches()
        if (subTab.value === 'stashes') void loadStashes()
      })
    }
  },
  { immediate: true },
)

watch(subTab, (tab) => {
  if (!gitInfo.value?.is_repo) return
  if (tab === 'history') void loadLog()
  if (tab === 'branches') void loadBranches()
  if (tab === 'stashes') void loadStashes()
})

watch(logAllBranches, () => {
  if (subTab.value === 'history') void loadLog()
})

let offRefresh: (() => void) | null = null
onMounted(() => {
  offRefresh = onAct('git:refresh', () => {
    void loadGit()
    if (subTab.value === 'history') void loadLog()
    if (subTab.value === 'branches') void loadBranches()
    if (subTab.value === 'stashes') void loadStashes()
  })
})
onBeforeUnmount(() => offRefresh?.())

const SUB_TABS: SubTab[] = ['changes', 'history', 'branches', 'stashes']
function onSubTabKey(e: KeyboardEvent) {
  const i = SUB_TABS.indexOf(subTab.value)
  if (e.key === 'ArrowRight') {
    e.preventDefault()
    subTab.value = SUB_TABS[(i + 1) % SUB_TABS.length]
  } else if (e.key === 'ArrowLeft') {
    e.preventDefault()
    subTab.value = SUB_TABS[(i - 1 + SUB_TABS.length) % SUB_TABS.length]
  } else if (e.key === 'Home') {
    e.preventDefault()
    subTab.value = SUB_TABS[0]
  } else if (e.key === 'End') {
    e.preventDefault()
    subTab.value = SUB_TABS[SUB_TABS.length - 1]
  }
}

async function initGitRepo() {
  if (!project.value) return
  try {
    const st = await api.post('git/init', { project_id: project.value.id, thread_id: state.threadId || '' })
    applyStatus(st)
    toast('Initialized Git repository', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

function fileName(p: string) {
  const i = p.lastIndexOf('/')
  return i >= 0 ? p.slice(i + 1) : p
}
function fileDir(p: string) {
  const i = p.lastIndexOf('/')
  return i > 0 ? p.slice(0, i) : ''
}
</script>

<template>
  <div class="vcs-pane">
    <div v-if="!project" class="vcs-empty">
      <Icon name="branch" :size="22" class="faint" />
      <strong>No project open</strong>
      <p class="small muted">Open or create a project folder for full Git source control, hunk staging, branch management, and AI reviews.</p>
      <button type="button" class="btn sm primary" @click="openProjectPicker('open')"><Icon name="folder-plus" :size="13" /> Open project</button>
    </div>

    <template v-else>
      <!-- Top VCS Header & Sync Toolbar -->
      <header class="vcs-head" role="toolbar" aria-label="Source control toolbar">
        <button
          v-if="gitInfo?.is_repo"
          type="button"
          class="branch-pill"
          v-tip.bottom="'Switch or manage branches'"
          aria-haspopup="menu"
          @click="openBranchQuickMenu"
        >
          <Icon name="branch" :size="12" />
          <span class="truncate">{{ gitInfo.branch || 'HEAD' }}</span>
          <span v-if="gitInfo.detached" class="chip warn tiny-chip">detached</span>
          <Icon name="down" :size="11" class="faint" />
        </button>
        <span v-else class="small muted truncate">{{ project.name }}</span>

        <span class="grow"></span>

        <div v-if="gitInfo?.is_repo" class="sync-group">
          <button
            type="button"
            class="sync-btn"
            :disabled="syncBusy"
            v-tip.bottom="gitInfo.upstream ? 'Sync branch (fetch, pull, push)' : 'Publish branch to origin'"
            @click="runSync"
          >
            <Icon name="sync" :size="12" :class="{ turning: syncBusy }" />
            <span v-if="gitInfo.behind || gitInfo.ahead" class="num">
              <span v-if="gitInfo.behind">↓{{ gitInfo.behind }}</span>
              <span v-if="gitInfo.ahead">↑{{ gitInfo.ahead }}</span>
            </span>
            <span v-else>{{ gitInfo.upstream ? 'Sync' : 'Publish' }}</span>
          </button>
          <button
            type="button"
            class="sync-drop"
            :disabled="syncBusy"
            aria-label="Remote sync options"
            aria-haspopup="menu"
            @click="openSyncMenu"
          >
            <Icon name="down" :size="11" />
          </button>
        </div>

        <button
          v-if="gitInfo?.is_repo"
          type="button"
          class="icon-btn"
          :disabled="checkpointBusy || totalChangedCount === 0"
          v-tip.bottom="'Save AI Checkpoint (snapshot without wiping working tree)'"
          aria-label="Save AI Checkpoint"
          @click="quickCheckpoint"
        >
          <Icon name="camera" :size="13" />
        </button>

        <button type="button" v-tip.bottom="'Refresh Git status'" class="icon-btn" aria-label="Refresh Git" @click="loadGit">
          <Icon name="refresh" :size="13" :class="{ turning: gitLoading }" />
        </button>
      </header>

      <!-- Sub-tab strip -->
      <nav v-if="gitInfo?.is_repo" class="vcs-tabs" role="tablist" aria-label="Source control views" @keydown="onSubTabKey">
        <button type="button" role="tab" class="vtab" :class="{ on: subTab === 'changes' }" :aria-selected="subTab === 'changes'" :tabindex="subTab === 'changes' ? 0 : -1" @click="subTab = 'changes'">
          <span>Changes</span>
          <span v-if="totalChangedCount" class="vbadge num">{{ totalChangedCount }}</span>
        </button>
        <button type="button" role="tab" class="vtab" :class="{ on: subTab === 'history' }" :aria-selected="subTab === 'history'" :tabindex="subTab === 'history' ? 0 : -1" @click="subTab = 'history'">
          <span>History</span>
        </button>
        <button type="button" role="tab" class="vtab" :class="{ on: subTab === 'branches' }" :aria-selected="subTab === 'branches'" :tabindex="subTab === 'branches' ? 0 : -1" @click="subTab = 'branches'">
          <span>Branches</span>
        </button>
        <button type="button" role="tab" class="vtab" :class="{ on: subTab === 'stashes' }" :aria-selected="subTab === 'stashes'" :tabindex="subTab === 'stashes' ? 0 : -1" @click="subTab = 'stashes'">
          <span>Stashes</span>
          <span v-if="gitInfo.stash_count" class="vbadge num">{{ gitInfo.stash_count }}</span>
        </button>
      </nav>

      <!-- Loading / non-repo states -->
      <div v-if="!gitInfo && gitLoading" class="sk-files" aria-hidden="true">
        <span v-for="i in 5" :key="i" class="sk" :style="{ width: 40 + ((i * 23) % 45) + '%' }"></span>
      </div>
      <p v-else-if="!gitInfo" class="muted small pad">Couldn't read the Git repository.</p>
      <div v-else-if="!gitInfo.is_repo" class="vcs-empty">
        <Icon name="branch" :size="20" class="faint" />
        <strong>Not a Git repository</strong>
        <p class="small muted">{{ gitInfo.reason }}.</p>
        <button type="button" class="btn sm primary" @click="initGitRepo"><Icon name="plus" :size="13" /> Initialize Repository</button>
      </div>

      <!-- ==================== TAB 1: CHANGES ==================== -->
      <div v-else-if="subTab === 'changes'" class="vcs-body">
        <!-- Merge / Rebase / Cherry-Pick Conflict Banner -->
        <div v-if="hasActiveOperation" class="op-banner">
          <div class="op-row">
            <Icon name="warn" :size="14" />
            <strong class="small grow">{{ activeOpLabel }}</strong>
            <button type="button" class="btn sm danger-ghost" @click="abortActiveOp">Abort</button>
          </div>
          <p v-if="conflicts.length" class="small muted">Resolve conflicts below — or let your AI agent resolve them cleanly.</p>
        </div>

        <!-- VS Code-style Commit & AI Box -->
        <div class="commit-box">
          <div class="commit-input-wrap">
            <textarea
              v-model="commitMsg"
              class="field commit-ta"
              rows="2"
              :placeholder="amendMode ? 'Amended commit message…' : 'Commit message (Ctrl+Enter to commit)…'"
              aria-label="Commit message"
              @keydown.ctrl.enter.prevent="runCommit"
              @keydown.meta.enter.prevent="runCommit"
            ></textarea>
            <button
              type="button"
              class="ai-write-btn"
              :disabled="aiCommitBusy || (totalChangedCount === 0 && !amendMode)"
              v-tip.bottom="'Generate commit message with AI (matches repo style, zero AI trailers)'"
              @click="generateAiCommitMsg"
            >
              <Icon name="sparkles" :size="12" :class="{ turning: aiCommitBusy }" />
              <span>{{ aiCommitBusy ? 'Writing…' : 'AI Write' }}</span>
            </button>
          </div>

          <div class="commit-actions">
            <div class="commit-split grow">
              <button
                type="button"
                class="btn sm primary grow"
                :disabled="!commitMsg.trim() || committing || (totalChangedCount === 0 && !amendMode)"
                :class="{ busy: committing }"
                @click="runCommit"
              >
                <Icon name="commit" :size="13" /> {{ commitButtonLabel }}
              </button>
              <button type="button" class="btn sm primary split-caret" aria-label="More commit options" aria-haspopup="menu" @click="openCommitMenu">
                <Icon name="down" :size="12" />
              </button>
            </div>
            <button type="button" class="btn sm quiet" :class="{ on: showPrBox }" v-tip.bottom="'Create Pull Request'" @click="showPrBox = !showPrBox">
              <Icon name="pr" :size="13" /> PR
            </button>
          </div>

          <!-- AI-Native VCS Superpowers Strip -->
          <div class="ai-strip">
            <button type="button" class="ai-pill" :disabled="aiReviewBusy || totalChangedCount === 0" @click="runAiReview">
              <Icon name="shield" :size="12" :class="{ turning: aiReviewBusy }" />
              <span>{{ aiReviewBusy ? 'Reviewing…' : 'AI Review' }}</span>
            </button>
            <button type="button" class="ai-pill" :disabled="aiSplitBusy || totalChangedCount < 2" @click="runAiSplitPlan">
              <Icon name="split" :size="12" :class="{ turning: aiSplitBusy }" />
              <span>{{ aiSplitBusy ? 'Planning…' : 'Smart Split' }}</span>
            </button>
            <button type="button" class="ai-pill" :disabled="totalChangedCount === 0" @click="runDeslopDiff">
              <Icon name="diet" :size="12" />
              <span>Deslop</span>
            </button>
            <span v-if="amendMode" class="chip warn tiny-chip">Amending</span>
          </div>

          <!-- Collapsible PR Composer -->
          <div v-if="showPrBox" class="pr-box">
            <div class="pr-head small">
              <strong>Pull Request</strong>
              <span class="grow"></span>
              <button type="button" class="ai-pill" :disabled="aiPrBusy" @click="generateAiPrDraft">
                <Icon name="sparkles" :size="11" :class="{ turning: aiPrBusy }" />
                <span>{{ aiPrBusy ? 'Drafting…' : 'AI Draft PR' }}</span>
              </button>
            </div>
            <input v-model="prTitle" class="field" placeholder="Pull request title" aria-label="Pull request title" />
            <textarea v-model="prBody" class="field" rows="3" placeholder="Summary / test plan" aria-label="Pull request body"></textarea>
            <div class="pr-row small">
              <input v-model="prBase" class="field" placeholder="Base (e.g. main)" style="width: 120px" aria-label="Base branch" />
              <label class="check"><input v-model="prDraft" type="checkbox" /> <span>Draft</span></label>
              <span class="grow"></span>
              <button type="button" class="btn sm primary" :disabled="!prTitle.trim() || creatingPr" :class="{ busy: creatingPr }" @click="runCreatePr">Create PR</button>
            </div>
          </div>
        </div>

        <!-- AI Pre-Commit Review Results Card -->
        <div v-if="aiReview" class="ai-card" :class="aiReview.verdict">
          <div class="ai-card-head">
            <span class="chip" :class="{ good: aiReview.verdict === 'ready', warn: aiReview.verdict === 'caution', bad: aiReview.verdict === 'block' }">
              {{ aiReview.verdict === 'ready' ? 'Ready to commit' : aiReview.verdict === 'block' ? 'Blocked' : 'Caution' }}
            </span>
            <span class="faint tiny">{{ aiReview.model }}</span>
            <span class="grow"></span>
            <button type="button" class="icon-btn" aria-label="Dismiss review" @click="aiReview = null"><Icon name="x" :size="12" /></button>
          </div>
          <p class="small">{{ aiReview.summary }}</p>

          <div v-if="aiReview.secret_hits?.length" class="secret-alerts">
            <div v-for="(s, idx) in aiReview.secret_hits" :key="idx" class="secret-hit small">
              <Icon name="shield-alert" :size="13" />
              <span><strong>{{ s.label }}</strong> in <code class="mono">{{ s.file }}:{{ s.line }}</code> ({{ s.snippet }})</span>
            </div>
          </div>

          <div v-if="aiReview.issues?.length" class="issue-list">
            <div v-for="(iss, idx) in aiReview.issues" :key="idx" class="issue-item">
              <div class="issue-top">
                <span class="sev" :class="iss.severity">{{ iss.severity }}</span>
                <strong class="small grow">{{ iss.title }}</strong>
                <button type="button" class="hbtn accent" @click="fixIssueWithAi(iss)">
                  <Icon name="sparkles" :size="10" /> Fix with AI
                </button>
              </div>
              <div v-if="iss.file" class="tiny mono muted">{{ iss.file }}<span v-if="iss.line">:{{ iss.line }}</span></div>
              <p class="tiny muted">{{ iss.detail }}</p>
            </div>
          </div>
        </div>

        <!-- AI Smart Split Plan Card -->
        <div v-if="aiSplit?.groups?.length" class="ai-card">
          <div class="ai-card-head">
            <Icon name="split" :size="13" />
            <strong class="small">Smart Commit Split ({{ aiSplit.groups.length }} groups)</strong>
            <span class="grow"></span>
            <button type="button" class="icon-btn" aria-label="Dismiss split plan" @click="aiSplit = null"><Icon name="x" :size="12" /></button>
          </div>
          <div class="split-list">
            <div v-for="(g, idx) in aiSplit.groups" :key="idx" class="split-group">
              <div class="split-top">
                <strong class="small truncate grow">{{ g.title }}</strong>
                <button
                  type="button"
                  class="btn sm primary"
                  :disabled="committingGroupIdx !== null"
                  @click="commitSplitGroup(g, idx)"
                >
                  {{ committingGroupIdx === idx ? 'Committing…' : 'Stage & Commit' }}
                </button>
              </div>
              <div class="mono tiny split-msg">{{ g.message }}</div>
              <div class="split-files">
                <span v-for="fp in g.files" :key="fp" class="chip mono tiny-chip">{{ fp }}</span>
              </div>
            </div>
          </div>
        </div>

        <!-- Pending inline review comments banner -->
        <div v-if="diffComments.length" class="cmt-bar small">
          <span class="grow"><strong>{{ diffComments.length }}</strong> review {{ diffComments.length === 1 ? 'comment' : 'comments' }} ready</span>
          <button type="button" class="btn sm primary" @click="sendDiffCommentsToAgent"><Icon name="send" :size="12" /> Send to AI</button>
          <button type="button" v-tip="'Clear comments'" class="icon-btn" aria-label="Clear comments" @click="diffComments = []"><Icon name="x" :size="13" /></button>
        </div>

        <!-- Clean state -->
        <div v-if="!totalChangedCount && !conflicts.length" class="clean">
          <Icon name="success" :size="20" />
          <strong>Working tree is clean</strong>
          <span class="muted small">Agent edits and local changes show up here.</span>
        </div>

        <!-- File filter + list/tree toggle + collapsible VS Code sections -->
        <template v-else>
          <div class="list-toolbar">
            <div class="filter-box grow">
              <Icon name="search" :size="12" class="faint" />
              <input v-model="fileFilter" class="filter-in" placeholder="Filter changed files…" aria-label="Filter changed files" />
              <button v-if="fileFilter" type="button" class="icon-btn xs" aria-label="Clear filter" @click="fileFilter = ''"><Icon name="x" :size="11" /></button>
            </div>
            <button
              type="button"
              class="icon-btn"
              :class="{ on: treeMode }"
              v-tip.bottom="treeMode ? 'Switch to flat list' : 'Group by folder'"
              aria-label="Toggle folder tree view"
              @click="treeMode = !treeMode"
            >
              <Icon :name="treeMode ? 'folder-tree' : 'list'" :size="13" />
            </button>
          </div>

          <div class="files-scroll" :class="{ compact: !!diffFile }">
            <!-- Merge Conflicts Section -->
            <section v-if="filteredConflicts.length" class="fsec">
              <div class="fsec-head bad-head" @click="showConflictsSec = !showConflictsSec">
                <Icon :name="showConflictsSec ? 'down' : 'chevron'" :size="12" />
                <span class="fsec-title">Merge Conflicts</span>
                <span class="vbadge bad num">{{ filteredConflicts.length }}</span>
                <span class="grow"></span>
              </div>
              <div v-if="showConflictsSec" class="fsec-list">
                <div
                  v-for="f in filteredConflicts"
                  :key="'c:' + f.path"
                  class="conflict-row"
                  :class="{ current: diffFile === f.path && diffScope === 'conflict' }"
                >
                  <button type="button" class="file" @click="openDiff(f.path, 'conflict')" @contextmenu="fileMenu($event, f, 'conflict')">
                    <span class="fstate conflicted">!</span>
                    <FileIcon :name="fileName(f.path)" :size="14" />
                    <span class="truncate mono">{{ f.path }}</span>
                    <span class="chip bad tiny-chip">{{ f.code || 'UU' }}</span>
                  </button>
                  <div class="conflict-acts">
                    <button type="button" class="hbtn" @click="resolveConflict(f.path, 'ours')">Ours</button>
                    <button type="button" class="hbtn" @click="resolveConflict(f.path, 'theirs')">Theirs</button>
                    <button type="button" class="hbtn good" @click="resolveConflict(f.path, 'mark_resolved')">Resolved</button>
                    <button type="button" class="hbtn accent" @click="askAiResolveConflict(f.path)">
                      <Icon name="sparkles" :size="10" /> Ask AI
                    </button>
                  </div>
                </div>
              </div>
            </section>

            <!-- Staged Changes Section -->
            <section v-if="filteredStaged.length" class="fsec">
              <div class="fsec-head" @click="showStagedSec = !showStagedSec">
                <Icon :name="showStagedSec ? 'down' : 'chevron'" :size="12" />
                <span class="fsec-title">Staged Changes</span>
                <span class="vbadge good num">{{ filteredStaged.length }}</span>
                <span class="grow"></span>
                <button type="button" v-tip.bottom="'Unstage all'" class="icon-btn xs" aria-label="Unstage all" @click.stop="unstageFiles([])">
                  <Icon name="minus" :size="12" />
                </button>
              </div>
              <div v-if="showStagedSec" class="fsec-list">
                <template v-if="treeMode">
                  <div v-for="g in stagedGroups" :key="'sg:' + g.dir" class="dir-grp">
                    <div class="dir-hdr tiny muted mono"><Icon name="folder" :size="11" /> {{ g.dir }}</div>
                    <div
                      v-for="f in g.files"
                      :key="'s:' + f.path"
                      class="file-row"
                      :class="{ current: diffFile === f.path && diffScope === 'staged' }"
                    >
                      <button type="button" class="file indent" @click="openDiff(f.path, 'staged')" @contextmenu="fileMenu($event, f, 'staged')">
                        <span class="fstate" :class="f.state">{{ (f.code || f.state[0]).toUpperCase() }}</span>
                        <FileIcon :name="fileName(f.path)" :size="14" />
                        <span class="truncate mono">{{ fileName(f.path) }}</span>
                        <span class="num tiny"><span class="plus">+{{ f.added }}</span> <span class="minus">−{{ f.deleted }}</span></span>
                      </button>
                      <div class="file-acts">
                        <button type="button" v-tip="'Unstage file'" class="icon-btn xs" aria-label="Unstage file" @click.stop="unstageFiles([f.path])">
                          <Icon name="minus" :size="12" />
                        </button>
                      </div>
                    </div>
                  </div>
                </template>
                <template v-else>
                  <div
                    v-for="f in filteredStaged"
                    :key="'s:' + f.path"
                    class="file-row"
                    :class="{ current: diffFile === f.path && diffScope === 'staged' }"
                  >
                    <button type="button" class="file" @click="openDiff(f.path, 'staged')" @contextmenu="fileMenu($event, f, 'staged')">
                      <span class="fstate" :class="f.state">{{ (f.code || f.state[0]).toUpperCase() }}</span>
                      <FileIcon :name="fileName(f.path)" :size="14" />
                      <span class="fpath truncate mono">
                        <span>{{ fileName(f.path) }}</span>
                        <span v-if="fileDir(f.path)" class="faint"> {{ fileDir(f.path) }}</span>
                      </span>
                      <span class="num tiny"><span class="plus">+{{ f.added }}</span> <span class="minus">−{{ f.deleted }}</span></span>
                    </button>
                    <div class="file-acts">
                      <button type="button" v-tip="'Unstage file'" class="icon-btn xs" aria-label="Unstage file" @click.stop="unstageFiles([f.path])">
                        <Icon name="minus" :size="12" />
                      </button>
                    </div>
                  </div>
                </template>
              </div>
            </section>

            <!-- Unstaged Changes Section -->
            <section v-if="filteredUnstaged.length" class="fsec">
              <div class="fsec-head" @click="showUnstagedSec = !showUnstagedSec">
                <Icon :name="showUnstagedSec ? 'down' : 'chevron'" :size="12" />
                <span class="fsec-title">Changes</span>
                <span class="vbadge num">{{ filteredUnstaged.length }}</span>
                <span class="grow"></span>
                <button type="button" v-tip.bottom="'Discard tracked unstaged changes'" class="icon-btn xs" aria-label="Discard all" @click.stop="discardAllUnstaged">
                  <Icon name="revert" :size="12" />
                </button>
                <button type="button" v-tip.bottom="'Stage all'" class="icon-btn xs" aria-label="Stage all" @click.stop="stageFiles([])">
                  <Icon name="plus" :size="12" />
                </button>
              </div>
              <div v-if="showUnstagedSec" class="fsec-list">
                <template v-if="treeMode">
                  <div v-for="g in unstagedGroups" :key="'ug:' + g.dir" class="dir-grp">
                    <div class="dir-hdr tiny muted mono"><Icon name="folder" :size="11" /> {{ g.dir }}</div>
                    <div
                      v-for="f in g.files"
                      :key="'u:' + f.path"
                      class="file-row"
                      :class="{ current: diffFile === f.path && diffScope === 'unstaged' }"
                    >
                      <button type="button" class="file indent" @click="openDiff(f.path, 'unstaged')" @contextmenu="fileMenu($event, f, 'unstaged')">
                        <span class="fstate" :class="f.state">{{ f.state === 'untracked' ? 'U' : (f.code || f.state[0]).toUpperCase() }}</span>
                        <FileIcon :name="fileName(f.path)" :size="14" />
                        <span class="truncate mono">{{ fileName(f.path) }}</span>
                        <span v-if="f.state === 'untracked'" class="tiny faint">new</span>
                        <span v-else class="num tiny"><span class="plus">+{{ f.added }}</span> <span class="minus">−{{ f.deleted }}</span></span>
                      </button>
                      <div class="file-acts">
                        <button type="button" v-tip="'Stage file'" class="icon-btn xs" aria-label="Stage file" @click.stop="stageFiles([f.path])">
                          <Icon name="plus" :size="12" />
                        </button>
                        <button type="button" v-tip="'Discard unstaged changes'" class="icon-btn xs" aria-label="Discard file" @click.stop="discardFile(f, 'unstaged')">
                          <Icon name="revert" :size="12" />
                        </button>
                      </div>
                    </div>
                  </div>
                </template>
                <template v-else>
                  <div
                    v-for="f in filteredUnstaged"
                    :key="'u:' + f.path"
                    class="file-row"
                    :class="{ current: diffFile === f.path && diffScope === 'unstaged' }"
                  >
                    <button type="button" class="file" @click="openDiff(f.path, 'unstaged')" @contextmenu="fileMenu($event, f, 'unstaged')">
                      <span class="fstate" :class="f.state">{{ f.state === 'untracked' ? 'U' : (f.code || f.state[0]).toUpperCase() }}</span>
                      <FileIcon :name="fileName(f.path)" :size="14" />
                      <span class="fpath truncate mono">
                        <span>{{ fileName(f.path) }}</span>
                        <span v-if="fileDir(f.path)" class="faint"> {{ fileDir(f.path) }}</span>
                      </span>
                      <span v-if="f.state === 'untracked'" class="tiny faint">new</span>
                      <span v-else class="num tiny"><span class="plus">+{{ f.added }}</span> <span class="minus">−{{ f.deleted }}</span></span>
                    </button>
                    <div class="file-acts">
                      <button type="button" v-tip="'Stage file'" class="icon-btn xs" aria-label="Stage file" @click.stop="stageFiles([f.path])">
                        <Icon name="plus" :size="12" />
                      </button>
                      <button type="button" v-tip="'Discard unstaged changes'" class="icon-btn xs" aria-label="Discard file" @click.stop="discardFile(f, 'unstaged')">
                        <Icon name="revert" :size="12" />
                      </button>
                    </div>
                  </div>
                </template>
              </div>
            </section>
          </div>

          <!-- Interactive Diff Viewer (hunks, split diff, inline comments, blame) -->
          <DiffViewer
            v-if="diffFile"
            :file="diffFile"
            :diff-text="diffText"
            :loading="diffLoading"
            :scope="diffScope"
            :allow-hunk-actions="diffScope === 'staged' || diffScope === 'unstaged'"
            :allow-comments="true"
            :can-blame="diffScope !== 'conflict'"
            :show-blame="showBlame"
            :blame-loading="blameLoading"
            :blame-lines="blameLines"
            @hunk-action="handleHunkAction"
            @ask-hunk="onAskHunk"
            @add-comment="onAddDiffComment"
            @toggle-blame="toggleBlame"
            @explain-file="onExplainDiff(diffFile, diffText)"
            @open-editor="openFileInEditor(diffFile)"
            @inspect-commit="inspectCommit"
          />
          <p v-else class="muted small pad">Pick a file to inspect hunks, stage/discard per hunk, toggle split diff, or click any line to leave an AI review comment.</p>
        </template>
      </div>

      <!-- ==================== TAB 2: HISTORY / GRAPH ==================== -->
      <div v-else-if="subTab === 'history'" class="vcs-body">
        <div class="list-toolbar">
          <div class="filter-box grow">
            <Icon name="search" :size="12" class="faint" />
            <input
              v-model="logSearch"
              class="filter-in"
              placeholder="Search commits…"
              aria-label="Search commit messages"
              @keydown.enter="loadLog"
            />
          </div>
          <label class="check tiny"><input v-model="logAllBranches" type="checkbox" /> <span>All</span></label>
          <button type="button" class="icon-btn" v-tip.bottom="'Search / refresh history'" @click="loadLog">
            <Icon name="refresh" :size="12" :class="{ turning: logLoading }" />
          </button>
        </div>

        <div v-if="logFileFilter" class="filter-chip-bar small">
          <span class="mono truncate">File: {{ logFileFilter }}</span>
          <button type="button" class="icon-btn xs" aria-label="Clear file filter" @click="(logFileFilter = ''), loadLog()"><Icon name="x" :size="11" /></button>
        </div>

        <div class="history-list" :class="{ compact: !!selectedCommitSha }">
          <div v-if="logLoading && !logCommits.length" class="sk-files">
            <span v-for="i in 6" :key="i" class="sk" :style="{ width: 45 + ((i * 19) % 45) + '%' }"></span>
          </div>
          <p v-else-if="!logCommits.length" class="muted small pad">No commits match this view yet.</p>
          <button
            v-for="c in logCommits"
            :key="c.hash"
            type="button"
            class="commit-row"
            :class="{ current: selectedCommitSha === c.hash }"
            @click="inspectCommit(c.hash)"
          >
            <!-- SVG branch rail & node -->
            <svg class="graph-svg" :width="Math.max(18, c.lane_count * 12 + 6)" height="32" aria-hidden="true">
              <line
                v-for="l in c.lane_count"
                :key="l"
                :x1="(l - 1) * 12 + 8"
                y1="0"
                :x2="(l - 1) * 12 + 8"
                y2="32"
                :stroke="laneColor(l - 1)"
                stroke-width="1.5"
                stroke-opacity="0.35"
              />
              <circle
                :cx="c.lane * 12 + 8"
                cy="16"
                :r="c.is_merge ? 4.5 : 3.5"
                :fill="c.is_merge ? 'var(--surface)' : laneColor(c.lane)"
                :stroke="laneColor(c.lane)"
                stroke-width="2"
              />
            </svg>
            <div class="commit-meta">
              <div class="commit-top">
                <span class="commit-subj truncate">{{ c.subject }}</span>
                <span v-for="rf in (c.refs || []).slice(0, 2)" :key="rf.name" class="ref-chip" :class="rf.kind">{{ rf.name }}</span>
              </div>
              <div class="commit-sub tiny muted">
                <span class="mono">{{ c.short_hash }}</span>
                <span>·</span>
                <span class="truncate">{{ c.author }}</span>
                <span>·</span>
                <span>{{ c.rel_date }}</span>
              </div>
            </div>
          </button>
        </div>

        <!-- Commit Inspector -->
        <div v-if="selectedCommitSha && commitDetail" class="commit-inspector">
          <div class="ci-head">
            <div class="ci-title-row">
              <strong class="small truncate grow">{{ commitDetail.subject }}</strong>
              <button type="button" class="icon-btn xs" aria-label="Close commit inspector" @click="(selectedCommitSha = ''), (commitDetail = null)">
                <Icon name="x" :size="12" />
              </button>
            </div>
            <div class="tiny muted">
              <span class="mono">{{ commitDetail.short_hash }}</span> · {{ commitDetail.author }} · {{ commitDetail.rel_date }}
            </div>
            <p v-if="commitDetail.body" class="tiny muted ci-body">{{ commitDetail.body }}</p>
            <div class="ci-acts">
              <button type="button" class="hbtn accent" @click="explainCommitWithAi(commitDetail)"><Icon name="sparkles" :size="11" /> Explain</button>
              <button type="button" class="hbtn" @click="runCherryPick(commitDetail.hash)"><Icon name="commit" :size="11" /> Cherry-pick</button>
              <button type="button" class="hbtn" @click="runRevertCommit(commitDetail.hash)"><Icon name="revert" :size="11" /> Revert</button>
              <button type="button" class="hbtn" @click="copyText(commitDetail.hash, 'Commit SHA copied')"><Icon name="copy" :size="11" /> SHA</button>
            </div>
            <div class="ci-files">
              <button
                v-for="cf in commitDetail.files"
                :key="cf.path"
                type="button"
                class="ci-file"
                :class="{ current: commitDiffFile === cf.path }"
                @click="openCommitFileDiff(commitDetail.hash, cf.path)"
              >
                <span class="fstate" :class="cf.state">{{ cf.state[0].toUpperCase() }}</span>
                <span class="mono truncate grow">{{ cf.path }}</span>
                <span class="num tiny"><span class="plus">+{{ cf.added }}</span> <span class="minus">−{{ cf.deleted }}</span></span>
              </button>
            </div>
          </div>
          <DiffViewer
            v-if="commitDiffFile"
            :file="commitDiffFile"
            :diff-text="commitDiffText"
            :loading="commitDiffLoading"
            scope="commit"
            :allow-hunk-actions="false"
            :allow-comments="false"
            :can-blame="false"
            @explain-file="onExplainDiff(commitDiffFile, commitDiffText)"
            @open-editor="openFileInEditor(commitDiffFile)"
          />
        </div>
      </div>

      <!-- ==================== TAB 3: BRANCHES & WORKTREES ==================== -->
      <div v-else-if="subTab === 'branches'" class="vcs-body scroll-pane">
        <div class="form-card">
          <div class="tiny muted">Create branch (respects Keystone branch guardrails)</div>
          <div class="inline-form">
            <input v-model="newBranchName" class="field grow" placeholder="feature/my-change" aria-label="New branch name" @keydown.enter="createBranch" />
            <button type="button" class="btn sm primary" :disabled="!newBranchName.trim() || branchBusy" @click="createBranch">
              <Icon name="plus" :size="12" /> Create
            </button>
          </div>
        </div>

        <section class="fsec">
          <div class="fsec-head">
            <Icon name="branch" :size="12" />
            <span class="fsec-title">Local Branches</span>
            <span class="vbadge num">{{ branchesData.local.length }}</span>
          </div>
          <div class="fsec-list">
            <div v-for="b in branchesData.local" :key="b.name" class="br-row" :class="{ current: b.current }">
              <div class="br-main" @click="!b.current && checkoutBranch(b.name)">
                <div class="br-top">
                  <strong class="mono small truncate">{{ b.name }}</strong>
                  <span v-if="b.current" class="chip good tiny-chip">Current</span>
                  <span v-if="b.behind || b.ahead" class="tiny num muted">
                    <span v-if="b.behind">↓{{ b.behind }}</span>
                    <span v-if="b.ahead">↑{{ b.ahead }}</span>
                  </span>
                </div>
                <div class="tiny muted truncate">{{ b.sha }} · {{ b.rel_date }} · {{ b.subject }}</div>
              </div>
              <div v-if="!b.current" class="br-acts">
                <button type="button" class="hbtn" v-tip="'Switch to branch'" @click="checkoutBranch(b.name)">Switch</button>
                <button type="button" class="hbtn" v-tip="'Merge into current branch'" @click="mergeBranchIntoCurrent(b.name)">
                  <Icon name="merge" :size="11" />
                </button>
                <button type="button" class="hbtn bad" v-tip="'Delete branch'" @click="deleteBranch(b.name)">
                  <Icon name="trash" :size="11" />
                </button>
              </div>
            </div>
          </div>
        </section>

        <section v-if="branchesData.remote.length" class="fsec">
          <div class="fsec-head" @click="showRemoteBranches = !showRemoteBranches">
            <Icon :name="showRemoteBranches ? 'down' : 'chevron'" :size="12" />
            <span class="fsec-title">Remote Branches</span>
            <span class="vbadge num">{{ branchesData.remote.length }}</span>
          </div>
          <div v-if="showRemoteBranches" class="fsec-list">
            <div v-for="b in branchesData.remote" :key="b.name" class="br-row">
              <div class="br-main" @click="checkoutBranch(b.name)">
                <strong class="mono small truncate">{{ b.name }}</strong>
                <div class="tiny muted truncate">{{ b.sha }} · {{ b.rel_date }} · {{ b.subject }}</div>
              </div>
              <div class="br-acts">
                <button type="button" class="hbtn" @click="checkoutBranch(b.name)">Track</button>
                <button type="button" class="hbtn" v-tip="'Merge into current branch'" @click="mergeBranchIntoCurrent(b.name)">
                  <Icon name="merge" :size="11" />
                </button>
              </div>
            </div>
          </div>
        </section>

        <!-- Worktrees (Parallel Agent Isolation) -->
        <section class="fsec">
          <div class="fsec-head">
            <Icon name="fork" :size="12" />
            <span class="fsec-title">Parallel Worktrees</span>
            <span class="vbadge num">{{ worktrees.length }}</span>
          </div>
          <div class="form-card flat">
            <div class="inline-form">
              <input v-model="newWtBranch" class="field grow" placeholder="New isolated worktree branch…" aria-label="New worktree branch" @keydown.enter="createWorktree" />
              <button type="button" class="btn sm quiet" :disabled="!newWtBranch.trim() || wtBusy" @click="createWorktree">
                <Icon name="plus" :size="12" /> Add
              </button>
            </div>
          </div>
          <div class="fsec-list">
            <div v-for="w in worktrees" :key="w.path" class="br-row" :class="{ current: w.is_main }">
              <div class="br-main">
                <div class="br-top">
                  <strong class="mono small truncate">{{ w.branch || '(detached)' }}</strong>
                  <span v-if="w.is_main" class="chip tiny-chip">Main</span>
                  <span class="tiny mono muted">{{ w.head }}</span>
                </div>
                <div class="tiny muted mono truncate" :title="w.path">{{ w.path }}</div>
              </div>
              <div v-if="!w.is_main" class="br-acts">
                <button type="button" class="hbtn bad" v-tip="'Remove worktree'" @click="removeWorktree(w.path)">
                  <Icon name="trash" :size="11" />
                </button>
              </div>
            </div>
          </div>
        </section>
      </div>

      <!-- ==================== TAB 4: STASHES & AI CHECKPOINTS ==================== -->
      <div v-else-if="subTab === 'stashes'" class="vcs-body">
        <div class="form-card">
          <input v-model="stashMsg" class="field" placeholder="Checkpoint or stash label (optional)…" aria-label="Stash label" />
          <div class="stash-btns">
            <button type="button" class="btn sm primary grow" :disabled="stashBusy || totalChangedCount === 0" @click="saveStash(true)">
              <Icon name="camera" :size="12" /> Save AI Checkpoint
            </button>
            <button type="button" class="btn sm quiet grow" :disabled="stashBusy || totalChangedCount === 0" @click="saveStash(false)">
              <Icon name="stash" :size="12" /> Stash & Clean
            </button>
          </div>
          <p class="tiny muted">Checkpoints snapshot your changes (including untracked files) without clearing your working tree.</p>
        </div>

        <div class="stash-list" :class="{ compact: !!selectedStashRef }">
          <p v-if="!stashes.length && !stashesLoading" class="muted small pad">No stashes or AI checkpoints saved yet.</p>
          <div
            v-for="s in stashes"
            :key="s.ref"
            class="br-row"
            :class="{ current: selectedStashRef === s.ref }"
          >
            <div class="br-main" @click="previewStash(s.ref)">
              <div class="br-top">
                <span v-if="s.is_checkpoint" class="chip accent tiny-chip"><Icon name="sparkles" :size="10" /> Checkpoint</span>
                <span v-else class="chip tiny-chip mono">{{ s.ref }}</span>
                <strong class="small truncate">{{ s.label }}</strong>
              </div>
              <div class="tiny muted">{{ s.ref }} · {{ s.sha }} · {{ s.rel_date }}</div>
            </div>
            <div class="br-acts">
              <button type="button" class="hbtn" v-tip="'Apply (keep in list)'" @click="applyOrPopStash(s.ref, false)">Apply</button>
              <button type="button" class="hbtn" v-tip="'Pop (apply & remove)'" @click="applyOrPopStash(s.ref, true)">Pop</button>
              <button type="button" class="hbtn bad" v-tip="'Drop'" @click="dropStash(s.ref)"><Icon name="trash" :size="11" /></button>
            </div>
          </div>
        </div>

        <DiffViewer
          v-if="selectedStashRef"
          :file="selectedStashRef"
          :diff-text="stashDiffText"
          :loading="stashDiffLoading"
          scope="stash"
          :allow-hunk-actions="false"
          :allow-comments="false"
          :can-blame="false"
          :can-open-editor="false"
          @explain-file="onExplainDiff(selectedStashRef, stashDiffText)"
        />
      </div>
    </template>
  </div>
</template>

<style scoped>
.vcs-pane {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-width: 0;
  min-height: 0;
  background: var(--surface);
  overflow: hidden;
}
.vcs-empty {
  display: grid;
  justify-items: center;
  align-content: center;
  gap: 8px;
  flex: 1;
  padding: 28px 24px;
  text-align: center;
}
.vcs-head {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 36px;
  padding: 0 8px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
  flex: none;
}
.branch-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 190px;
  height: 24px;
  padding: 0 7px;
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  background: var(--surface);
  color: var(--ink);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
}
.branch-pill:hover {
  background: var(--hover);
}
.sync-group {
  display: inline-flex;
  align-items: center;
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  overflow: hidden;
  background: var(--surface);
}
.sync-btn,
.sync-drop {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 24px;
  border: 0;
  background: transparent;
  color: var(--ink-2);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}
.sync-btn {
  padding: 0 7px;
}
.sync-drop {
  padding: 0 4px;
  border-left: 1px solid var(--line);
}
.sync-btn:hover,
.sync-drop:hover {
  background: var(--hover);
  color: var(--ink);
}
.vcs-tabs {
  display: flex;
  align-items: center;
  gap: 2px;
  padding: 4px 8px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
  flex: none;
}
.vtab {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 24px;
  padding: 0 8px;
  border: 1px solid transparent;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink-2);
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
}
.vtab:hover {
  background: var(--hover);
  color: var(--ink);
}
.vtab.on {
  background: var(--surface);
  border-color: var(--line);
  color: var(--ink);
  font-weight: 600;
}
.vbadge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 16px;
  height: 15px;
  padding: 0 4px;
  border-radius: 99px;
  background: var(--accent-wash);
  color: var(--accent-strong);
  font-size: 10px;
  font-weight: 700;
}
.vbadge.good {
  background: var(--good-wash);
  color: var(--good);
}
.vbadge.bad {
  background: var(--bad-wash);
  color: var(--bad);
}
.vcs-body {
  display: flex;
  flex-direction: column;
  flex: 1;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
}
.scroll-pane {
  overflow-y: auto;
}
.grow {
  flex: 1;
}
.tiny {
  font-size: 11px;
}
.tiny-chip {
  font-size: 10px;
  padding: 0 5px;
  line-height: 1.5;
}
.turning {
  animation: spin 800ms linear infinite;
}
.pad {
  padding: 12px;
}
.sk-files {
  display: grid;
  gap: 10px;
  padding: 12px;
}
.op-banner {
  padding: 8px 10px;
  border-bottom: 1px solid var(--line);
  background: color-mix(in srgb, var(--warn) 14%, var(--page));
  color: var(--warn);
  display: flex;
  flex-direction: column;
  gap: 3px;
  flex: none;
}
.op-row {
  display: flex;
  align-items: center;
  gap: 6px;
}
.danger-ghost {
  color: var(--bad);
  border-color: color-mix(in srgb, var(--bad) 40%, transparent);
}
.commit-box {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
}
.commit-input-wrap {
  position: relative;
}
.commit-ta {
  width: 100%;
  min-height: 52px;
  max-height: 120px;
  resize: vertical;
  padding-right: 78px;
  font-size: 12px;
  line-height: 1.4;
}
.ai-write-btn {
  position: absolute;
  top: 5px;
  right: 5px;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 22px;
  padding: 0 7px;
  border: 1px solid color-mix(in srgb, var(--accent) 45%, var(--line));
  border-radius: 5px;
  background: var(--accent-wash);
  color: var(--accent-strong);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}
.ai-write-btn:hover:not(:disabled) {
  filter: brightness(1.08);
}
.ai-write-btn:disabled {
  opacity: 0.45;
  cursor: default;
}
.commit-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.commit-split {
  display: flex;
  min-width: 0;
}
.commit-split > :first-child {
  border-top-right-radius: 0;
  border-bottom-right-radius: 0;
}
.split-caret {
  flex: none;
  padding: 0 7px;
  border-top-left-radius: 0;
  border-bottom-left-radius: 0;
  border-left: 1px solid color-mix(in srgb, #000 22%, transparent);
}
.ai-strip {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
}
.ai-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 22px;
  padding: 0 7px;
  border: 1px solid var(--line);
  border-radius: 99px;
  background: var(--surface);
  color: var(--ink-2);
  font-size: 11px;
  font-weight: 500;
  cursor: pointer;
}
.ai-pill:hover:not(:disabled) {
  border-color: var(--accent);
  color: var(--accent-strong);
  background: var(--accent-wash);
}
.ai-pill:disabled {
  opacity: 0.45;
  cursor: default;
}
.pr-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: 6px;
  border-top: 1px solid var(--line);
}
.pr-head,
.pr-row {
  display: flex;
  align-items: center;
  gap: 6px;
}
.ai-card {
  flex: none;
  max-height: 220px;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  border-bottom: 1px solid var(--line);
  background: color-mix(in srgb, var(--accent-wash) 45%, var(--page));
}
.ai-card.block {
  background: color-mix(in srgb, var(--bad-wash) 70%, var(--page));
}
.ai-card-head {
  display: flex;
  align-items: center;
  gap: 6px;
}
.secret-alerts {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.secret-hit {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 7px;
  border-radius: var(--r-sm);
  background: var(--bad-wash);
  color: var(--bad);
}
.issue-list,
.split-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.issue-item,
.split-group {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 6px 8px;
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  background: var(--surface);
}
.issue-top,
.split-top {
  display: flex;
  align-items: center;
  gap: 6px;
}
.sev {
  font-size: 10px;
  font-weight: 700;
  text-transform: uppercase;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--hover);
}
.sev.high {
  background: var(--bad-wash);
  color: var(--bad);
}
.sev.medium {
  background: color-mix(in srgb, var(--warn) 20%, transparent);
  color: var(--warn);
}
.split-msg {
  color: var(--ink-2);
}
.split-files {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
.cmt-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--line);
  background: var(--accent-wash);
  flex: none;
}
.clean {
  display: grid;
  justify-items: center;
  align-content: center;
  flex: 1;
  gap: 5px;
  padding: 32px 20px;
  text-align: center;
  color: var(--good);
}
.clean strong {
  color: var(--ink);
}
.list-toolbar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 8px;
  border-bottom: 1px solid var(--line);
  background: var(--surface);
  flex: none;
}
.filter-box {
  display: flex;
  align-items: center;
  gap: 5px;
  height: 25px;
  padding: 0 7px;
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  background: var(--page);
  min-width: 0;
}
.filter-in {
  flex: 1;
  min-width: 0;
  border: 0;
  background: transparent;
  color: var(--ink);
  font-size: 11.5px;
  outline: 0;
}
.filter-chip-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 4px 10px;
  background: var(--accent-wash);
  border-bottom: 1px solid var(--line);
  flex: none;
}
.files-scroll {
  flex: 1;
  min-height: 80px;
  overflow-y: auto;
  padding: 2px 0;
}
.files-scroll.compact {
  flex: none;
  max-height: 36%;
}
.fsec {
  display: flex;
  flex-direction: column;
}
.fsec-head {
  display: flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 8px;
  font-size: 11px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.03em;
  color: var(--ink-2);
  background: color-mix(in srgb, var(--page) 65%, transparent);
  cursor: pointer;
  user-select: none;
}
.fsec-head.bad-head {
  color: var(--bad);
}
.fsec-list {
  display: flex;
  flex-direction: column;
  padding: 2px 4px;
}
.dir-hdr {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 3px 8px 1px;
}
.file-row {
  display: flex;
  align-items: center;
  gap: 2px;
  border-radius: var(--r-sm);
}
.file-row:hover,
.file-row.current {
  background: var(--hover);
}
.file-row.current {
  background: var(--selected);
}
.file {
  display: grid;
  grid-template-columns: 14px 15px minmax(0, 1fr) auto;
  gap: 6px;
  align-items: center;
  flex: 1;
  min-width: 0;
  padding: 4px 6px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  text-align: left;
  cursor: pointer;
  font-size: 11.5px;
}
.file.indent {
  padding-left: 16px;
}
.fpath {
  min-width: 0;
}
.file-acts {
  display: flex;
  gap: 1px;
  padding-right: 4px;
  opacity: 0.35;
}
.file-row:hover .file-acts,
.file-row.current .file-acts {
  opacity: 1;
}
.conflict-row {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 4px;
  border-radius: var(--r-sm);
  border: 1px solid color-mix(in srgb, var(--bad) 28%, transparent);
  margin-bottom: 4px;
}
.conflict-row.current {
  background: var(--selected);
}
.conflict-acts {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
  padding: 0 4px 2px;
}
.fstate {
  font-weight: 800;
  font-size: 10.5px;
  text-align: center;
  color: var(--warn);
}
.fstate.untracked,
.fstate.added {
  color: var(--good);
}
.fstate.deleted,
.fstate.conflicted {
  color: var(--bad);
}
.plus {
  color: var(--good);
}
.minus {
  color: var(--bad);
}
.icon-btn.xs {
  width: 20px;
  height: 20px;
}
.icon-btn.on {
  background: var(--accent-wash);
  color: var(--accent-strong);
}
.hbtn {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  height: 21px;
  padding: 0 6px;
  border: 1px solid var(--line);
  border-radius: 4px;
  background: var(--surface);
  color: var(--ink-2);
  font-size: 10.5px;
  font-weight: 500;
  cursor: pointer;
}
.hbtn:hover {
  background: var(--hover);
  color: var(--ink);
}
.hbtn.good:hover {
  border-color: var(--good);
  color: var(--good);
}
.hbtn.bad:hover {
  border-color: var(--bad);
  color: var(--bad);
}
.hbtn.accent {
  border-color: color-mix(in srgb, var(--accent) 40%, var(--line));
  background: var(--accent-wash);
  color: var(--accent-strong);
}

/* History / Commit Graph */
.history-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}
.history-list.compact {
  flex: none;
  max-height: 40%;
  border-bottom: 1px solid var(--line);
}
.commit-row {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  padding: 2px 10px 2px 6px;
  border: 0;
  border-bottom: 1px solid color-mix(in srgb, var(--line) 45%, transparent);
  background: transparent;
  text-align: left;
  cursor: pointer;
}
.commit-row:hover {
  background: var(--hover);
}
.commit-row.current {
  background: var(--selected);
}
.graph-svg {
  flex: none;
  display: block;
}
.commit-meta {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}
.commit-top {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}
.commit-subj {
  font-size: 12px;
  font-weight: 500;
  color: var(--ink);
  min-width: 0;
}
.commit-sub {
  display: flex;
  align-items: center;
  gap: 4px;
}
.ref-chip {
  flex: none;
  font-size: 10px;
  font-weight: 600;
  padding: 0 5px;
  border-radius: 4px;
  background: var(--hover);
  color: var(--ink-2);
}
.ref-chip.head {
  background: var(--accent-wash);
  color: var(--accent-strong);
}
.ref-chip.tag {
  background: var(--good-wash);
  color: var(--good);
}
.commit-inspector {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}
.ci-head {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding: 8px 10px;
  background: var(--page);
  max-height: 46%;
  overflow-y: auto;
}
.ci-title-row,
.ci-acts {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
}
.ci-body {
  white-space: pre-wrap;
  margin: 0;
}
.ci-files {
  display: flex;
  flex-direction: column;
  gap: 1px;
  margin-top: 2px;
}
.ci-file {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 3px 6px;
  border: 0;
  border-radius: 4px;
  background: transparent;
  text-align: left;
  font-size: 11.5px;
  cursor: pointer;
}
.ci-file:hover {
  background: var(--hover);
}
.ci-file.current {
  background: var(--selected);
}

/* Branches, Worktrees, Stashes */
.form-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
  flex: none;
}
.form-card.flat {
  background: transparent;
  padding: 6px 8px;
}
.inline-form,
.stash-btns {
  display: flex;
  align-items: center;
  gap: 6px;
}
.br-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  border-radius: var(--r-sm);
}
.br-row:hover {
  background: var(--hover);
}
.br-row.current {
  background: var(--selected);
}
.br-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
  cursor: pointer;
}
.br-top {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}
.br-acts {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
}
.stash-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 4px;
}
.stash-list.compact {
  flex: none;
  max-height: 40%;
}
.chip.accent {
  background: var(--accent-wash);
  color: var(--accent-strong);
}
</style>
