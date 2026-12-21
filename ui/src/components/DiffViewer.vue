<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { copyText, openMenu } from '../ui'
import FileIcon from './FileIcon.vue'
import Icon from './Icon.vue'

const props = withDefaults(
  defineProps<{
    file: string
    diffText: string
    loading?: boolean
    scope?: 'staged' | 'unstaged' | 'all' | 'conflict' | 'commit' | 'stash'
    allowHunkActions?: boolean
    allowComments?: boolean
    canBlame?: boolean
    showBlame?: boolean
    blameLoading?: boolean
    blameLines?: Array<{
      line: number
      hash: string
      short_hash: string
      author: string
      time: number
      summary: string
      text: string
    }>
    canOpenEditor?: boolean
  }>(),
  {
    loading: false,
    scope: 'all',
    allowHunkActions: false,
    allowComments: true,
    canBlame: false,
    showBlame: false,
    blameLoading: false,
    blameLines: () => [],
    canOpenEditor: true,
  },
)

const emit = defineEmits<{
  hunkAction: [patch: string, mode: 'stage' | 'unstage' | 'discard']
  askHunk: [file: string, header: string, body: string]
  addComment: [payload: { file: string; line: number; snippet: string; body: string }]
  toggleBlame: []
  explainFile: []
  openEditor: []
  inspectCommit: [sha: string]
}>()

const viewMode = ref<'unified' | 'split'>('unified')
const commentLineKey = ref('')
const commentDraft = ref('')

watch(
  () => [props.file, props.scope, props.diffText],
  () => {
    commentLineKey.value = ''
    commentDraft.value = ''
  },
)

interface ParsedLine {
  key: string
  kind: 'add' | 'del' | 'ctx' | 'meta'
  oldNo: number | null
  newNo: number | null
  text: string
  commentable: boolean
  commentLineNo: number | null
}

interface SplitRow {
  key: string
  left: ParsedLine | null
  right: ParsedLine | null
}

interface ParsedHunk {
  id: string
  header: string
  rawPatch: string
  bodyText: string
  lines: ParsedLine[]
  splitRows: SplitRow[]
  canPatch: boolean
}

const isNewFileDiff = computed(() => props.diffText.includes('\nnew file mode ') || props.diffText.startsWith('new file:'))

const parsed = computed(() => {
  const raw = props.diffText || ''
  if (!raw.trim()) {
    return { hunks: [] as ParsedHunk[], plainLines: [] as ParsedLine[] }
  }
  const allLines = raw.split('\n')
  const fileHeaders: string[] = []
  const hunks: ParsedHunk[] = []
  const plainLines: ParsedLine[] = []

  let curHunkHeader = ''
  let curRawBody: string[] = []
  let curLines: ParsedLine[] = []
  let oldLn = 0
  let newLn = 0
  let hunkIdx = 0

  const flushHunk = () => {
    if (!curHunkHeader) return
    const headerBlock = fileHeaders.filter((l) => l.startsWith('diff ') || l.startsWith('--- ') || l.startsWith('+++ '))
    // Ensure a valid minimal unified diff header for `git apply`
    let patchHeader = ''
    const hasFrom = headerBlock.some((l) => l.startsWith('--- '))
    const hasTo = headerBlock.some((l) => l.startsWith('+++ '))
    if (hasFrom && hasTo) {
      patchHeader = headerBlock.join('\n') + '\n'
    } else if (props.file) {
      patchHeader = `--- a/${props.file}\n+++ b/${props.file}\n`
    }
    const rawPatch = `${patchHeader}${curHunkHeader}\n${curRawBody.join('\n')}\n`

    // Build side-by-side split rows
    const splitRows: SplitRow[] = []
    let i = 0
    while (i < curLines.length) {
      const l = curLines[i]
      if (l.kind === 'del') {
        const dels: ParsedLine[] = []
        const adds: ParsedLine[] = []
        while (i < curLines.length && curLines[i].kind === 'del') dels.push(curLines[i++])
        while (i < curLines.length && curLines[i].kind === 'add') adds.push(curLines[i++])
        const n = Math.max(dels.length, adds.length)
        for (let k = 0; k < n; k++) {
          splitRows.push({
            key: `s:${hunkIdx}:${i}:${k}`,
            left: dels[k] || null,
            right: adds[k] || null,
          })
        }
      } else if (l.kind === 'add') {
        splitRows.push({ key: `s:${hunkIdx}:${i}`, left: null, right: l })
        i++
      } else {
        splitRows.push({ key: `s:${hunkIdx}:${i}`, left: l, right: l })
        i++
      }
    }

    hunks.push({
      id: `${props.file}:hunk:${hunkIdx}`,
      header: curHunkHeader,
      rawPatch,
      bodyText: curRawBody.join('\n'),
      lines: curLines,
      splitRows,
      canPatch: !isNewFileDiff.value && (props.scope === 'staged' || props.scope === 'unstaged'),
    })
    hunkIdx++
    curHunkHeader = ''
    curRawBody = []
    curLines = []
  }

  for (let idx = 0; idx < allLines.length; idx++) {
    const l = allLines[idx]
    const hm = l.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/)
    if (hm) {
      flushHunk()
      curHunkHeader = l
      oldLn = Number(hm[1])
      newLn = Number(hm[2])
      continue
    }
    if (!curHunkHeader) {
      if (
        l.startsWith('diff ') ||
        l.startsWith('index ') ||
        l.startsWith('--- ') ||
        l.startsWith('+++ ') ||
        l.startsWith('new file') ||
        l.startsWith('deleted file') ||
        l.startsWith('similarity ') ||
        l.startsWith('rename ')
      ) {
        fileHeaders.push(l)
      } else if (l.length > 0) {
        plainLines.push({
          key: `p:${idx}`,
          kind: l.startsWith('<<<<<<<') || l.startsWith('=======') || l.startsWith('>>>>>>>') ? 'meta' : 'ctx',
          oldNo: null,
          newNo: idx + 1,
          text: l,
          commentable: props.allowComments,
          commentLineNo: idx + 1,
        })
      }
      continue
    }

    // Stop if another file starts (multi-file commit/stash diff)
    if (l.startsWith('diff --git ')) {
      flushHunk()
      fileHeaders.length = 0
      fileHeaders.push(l)
      continue
    }
    if (l.startsWith('\\ No newline at end of file')) {
      curRawBody.push(l)
      curLines.push({
        key: `${props.file}:m:${idx}`,
        kind: 'meta',
        oldNo: null,
        newNo: null,
        text: l,
        commentable: false,
        commentLineNo: null,
      })
      continue
    }
    if (idx === allLines.length - 1 && l === '') continue

    curRawBody.push(l)
    if (l.startsWith('+')) {
      const n = newLn++
      curLines.push({
        key: `${props.file}:+${n}:${idx}`,
        kind: 'add',
        oldNo: null,
        newNo: n,
        text: l,
        commentable: props.allowComments,
        commentLineNo: n,
      })
    } else if (l.startsWith('-')) {
      const o = oldLn++
      curLines.push({
        key: `${props.file}:-${o}:${idx}`,
        kind: 'del',
        oldNo: o,
        newNo: null,
        text: l,
        commentable: props.allowComments,
        commentLineNo: o,
      })
    } else {
      const o = oldLn++
      const n = newLn++
      curLines.push({
        key: `${props.file}:c:${n}:${idx}`,
        kind: 'ctx',
        oldNo: o,
        newNo: n,
        text: l,
        commentable: props.allowComments,
        commentLineNo: n,
      })
    }
  }
  flushHunk()

  return { hunks, plainLines }
})

const scopeLabel = computed(() => {
  switch (props.scope) {
    case 'staged':
      return 'Staged'
    case 'unstaged':
      return 'Unstaged'
    case 'conflict':
      return 'Conflict'
    case 'commit':
      return 'Commit'
    case 'stash':
      return 'Stash'
    default:
      return ''
  }
})

function startLineComment(l: ParsedLine) {
  if (!l.commentable || !l.commentLineNo) return
  commentLineKey.value = commentLineKey.value === l.key ? '' : l.key
  commentDraft.value = ''
}

function submitLineComment(l: ParsedLine) {
  const body = commentDraft.value.trim()
  if (!body || !l.commentLineNo) return
  emit('addComment', {
    file: props.file,
    line: l.commentLineNo,
    snippet: l.text.slice(0, 140),
    body,
  })
  commentDraft.value = ''
  commentLineKey.value = ''
}

function formatBlameAge(unixSecs: number): string {
  if (!unixSecs) return ''
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSecs)
  if (diff < 3600) return `${Math.max(1, Math.floor(diff / 60))}m`
  if (diff < 86400) return `${Math.floor(diff / 3600)}h`
  if (diff < 86400 * 30) return `${Math.floor(diff / 86400)}d`
  if (diff < 86400 * 365) return `${Math.floor(diff / (86400 * 30))}mo`
  return `${Math.floor(diff / (86400 * 365))}y`
}

function diffContextMenu(e: MouseEvent) {
  openMenu(e, [
    { label: 'Copy diff', icon: 'copy', run: () => copyText(props.diffText, 'Diff copied') },
    props.file ? { label: 'Copy file path', icon: 'copy', run: () => copyText(props.file, 'Path copied') } : false,
    { label: 'Ask AI to explain diff', icon: 'sparkles', run: () => emit('explainFile') },
  ])
}
</script>

<template>
  <div class="dv-wrap" @contextmenu="diffContextMenu">
    <div class="dv-head" role="toolbar" aria-label="Diff toolbar">
      <FileIcon v-if="file" :name="file.split('/').pop() || file" :size="14" />
      <span class="dv-file truncate mono" :title="file">{{ file || 'Diff' }}</span>
      <span v-if="scopeLabel" class="chip dv-scope" :class="{ good: scope === 'staged', bad: scope === 'conflict' }">{{ scopeLabel }}</span>
      <span class="grow"></span>

      <button
        v-if="!showBlame"
        type="button"
        v-tip.bottom="viewMode === 'unified' ? 'Switch to side-by-side diff' : 'Switch to unified diff'"
        class="icon-btn"
        :class="{ on: viewMode === 'split' }"
        :aria-label="viewMode === 'unified' ? 'Side-by-side diff' : 'Unified diff'"
        @click="viewMode = viewMode === 'unified' ? 'split' : 'unified'"
      >
        <Icon :name="viewMode === 'unified' ? 'columns' : 'list'" :size="13" />
      </button>

      <button
        v-if="canBlame"
        type="button"
        v-tip.bottom="showBlame ? 'Back to diff' : 'Git blame (who changed each line)'"
        class="icon-btn"
        :class="{ on: showBlame }"
        aria-label="Toggle git blame"
        @click="emit('toggleBlame')"
      >
        <Icon name="users" :size="13" />
      </button>

      <button
        type="button"
        v-tip.bottom="'Ask AI to explain this diff'"
        class="icon-btn"
        aria-label="Explain diff with AI"
        @click="emit('explainFile')"
      >
        <Icon name="sparkles" :size="13" />
      </button>

      <button
        v-if="canOpenEditor && file"
        type="button"
        v-tip.bottom="'Open file in editor'"
        class="icon-btn"
        aria-label="Open in editor"
        @click="emit('openEditor')"
      >
        <Icon name="code" :size="13" />
      </button>
    </div>

    <!-- Blame view -->
    <div v-if="showBlame" class="dv-scroll mono">
      <div v-if="blameLoading" class="dv-sk">
        <span v-for="i in 8" :key="i" class="sk" :style="{ width: 35 + ((i * 31) % 55) + '%' }"></span>
      </div>
      <p v-else-if="!blameLines.length" class="muted small pad">No git blame history yet for this file.</p>
      <div v-else class="blame-grid">
        <div v-for="b in blameLines" :key="b.line" class="bl-row" :title="`${b.short_hash} · ${b.author}: ${b.summary}`">
          <button type="button" class="bl-sha" @click="emit('inspectCommit', b.hash)">{{ b.short_hash }}</button>
          <span class="bl-auth truncate">{{ b.author }}</span>
          <span class="bl-age">{{ formatBlameAge(b.time) }}</span>
          <span class="bl-ln">{{ b.line }}</span>
          <span class="bl-code">{{ b.text || ' ' }}</span>
        </div>
      </div>
    </div>

    <!-- Diff view -->
    <div v-else class="dv-scroll mono">
      <div v-if="loading" class="dv-sk">
        <span v-for="i in 8" :key="i" class="sk" :style="{ width: 30 + ((i * 41) % 60) + '%' }"></span>
      </div>
      <p v-else-if="!parsed.hunks.length && !parsed.plainLines.length" class="muted small pad">
        No textual diff (binary file or no changes in this view).
      </p>

      <!-- Conflict / plain text preview -->
      <div v-else-if="!parsed.hunks.length" class="dv-inner">
        <div
          v-for="l in parsed.plainLines"
          :key="l.key"
          class="dl"
          :class="[l.kind, { conflictMarker: l.text.startsWith('<<<<<<<') || l.text.startsWith('=======') || l.text.startsWith('>>>>>>>') }]"
        >
          <span class="dl-no">{{ l.newNo ?? '' }}</span>
          <span class="dl-txt">{{ l.text || ' ' }}</span>
        </div>
      </div>

      <!-- Structured Hunks -->
      <div v-else class="dv-hunks">
        <section v-for="h in parsed.hunks" :key="h.id" class="dv-hunk">
          <div class="hunk-bar">
            <span class="hunk-hdr truncate">{{ h.header }}</span>
            <div class="hunk-acts">
              <button
                v-if="allowHunkActions && h.canPatch && scope === 'unstaged'"
                type="button"
                class="hbtn good"
                @click="emit('hunkAction', h.rawPatch, 'stage')"
              >
                <Icon name="plus" :size="11" /> Stage hunk
              </button>
              <button
                v-if="allowHunkActions && h.canPatch && scope === 'unstaged'"
                type="button"
                class="hbtn bad"
                @click="emit('hunkAction', h.rawPatch, 'discard')"
              >
                <Icon name="revert" :size="11" /> Discard
              </button>
              <button
                v-if="allowHunkActions && h.canPatch && scope === 'staged'"
                type="button"
                class="hbtn"
                @click="emit('hunkAction', h.rawPatch, 'unstage')"
              >
                <Icon name="undo" :size="11" /> Unstage hunk
              </button>
              <button
                type="button"
                class="hbtn accent"
                @click="emit('askHunk', file, h.header, h.bodyText)"
              >
                <Icon name="sparkles" :size="11" /> Ask AI
              </button>
            </div>
          </div>

          <!-- Unified lines -->
          <div v-if="viewMode === 'unified'" class="dv-inner">
            <template v-for="l in h.lines" :key="l.key">
              <div
                class="dl"
                :class="[l.kind, { commentable: l.commentable }]"
                @click="startLineComment(l)"
              >
                <span class="dl-no">{{ l.oldNo ?? '' }}</span>
                <span class="dl-no">{{ l.newNo ?? '' }}</span>
                <span class="dl-txt">{{ l.text || ' ' }}</span>
              </div>
              <div v-if="commentLineKey === l.key" class="dl-cmt">
                <input
                  v-model="commentDraft"
                  class="field grow"
                  :placeholder="`Review comment on ${file}:${l.commentLineNo}…`"
                  @keydown.enter="submitLineComment(l)"
                  @keydown.esc.stop="commentLineKey = ''"
                />
                <button type="button" class="btn sm primary" :disabled="!commentDraft.trim()" @click="submitLineComment(l)">Add</button>
                <button type="button" class="btn sm quiet" @click="commentLineKey = ''">Cancel</button>
              </div>
            </template>
          </div>

          <!-- Side-by-Side Split lines -->
          <div v-else class="dv-split">
            <div v-for="r in h.splitRows" :key="r.key" class="sp-row">
              <div class="sp-cell" :class="r.left ? r.left.kind : 'empty'">
                <span class="dl-no">{{ r.left?.oldNo ?? '' }}</span>
                <span class="dl-txt">{{ r.left ? r.left.text : ' ' }}</span>
              </div>
              <div class="sp-cell sp-r" :class="r.right ? r.right.kind : 'empty'">
                <span class="dl-no">{{ r.right?.newNo ?? '' }}</span>
                <span class="dl-txt">{{ r.right ? r.right.text : ' ' }}</span>
              </div>
            </div>
          </div>
        </section>
      </div>
    </div>
  </div>
</template>

<style scoped>
.dv-wrap {
  display: flex;
  flex-direction: column;
  flex: 1;
  min-width: 0;
  min-height: 0;
  border-top: 1px solid var(--line);
  background: var(--surface);
}
.dv-head {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 32px;
  padding: 0 8px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
  flex: none;
}
.dv-file {
  font-size: 11.5px;
  font-weight: 600;
  min-width: 0;
}
.dv-scope {
  font-size: 10px;
  padding: 0 5px;
}
.dv-head .icon-btn {
  width: 24px;
  height: 24px;
}
.dv-head .icon-btn.on {
  background: var(--accent-wash);
  color: var(--accent-strong);
}
.grow {
  flex: 1;
}
.pad {
  padding: 12px;
}
.dv-sk {
  display: grid;
  gap: 10px;
  padding: 12px;
}
.dv-scroll {
  flex: 1;
  min-height: 0;
  overflow: auto;
  font-size: 11.5px;
  line-height: 1.5;
}
.dv-hunks {
  display: flex;
  flex-direction: column;
}
.dv-hunk {
  border-bottom: 1px solid var(--line);
}
.hunk-bar {
  position: sticky;
  top: 0;
  z-index: 2;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 4px 8px;
  background: color-mix(in srgb, var(--page) 92%, var(--series-1) 8%);
  border-bottom: 1px solid var(--line);
}
.hunk-hdr {
  color: var(--series-1);
  font-size: 11px;
  min-width: 0;
}
.hunk-acts {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
}
.hbtn {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  height: 20px;
  padding: 0 6px;
  border: 1px solid var(--line);
  border-radius: 4px;
  background: var(--surface);
  color: var(--ink-2);
  font-family: var(--font);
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
.hbtn.accent:hover {
  border-color: var(--accent);
  color: var(--accent-strong);
}
.dv-inner {
  display: grid;
  min-width: max-content;
  padding: 3px 0;
}
.dl {
  display: flex;
  gap: 6px;
  padding: 0 10px 0 6px;
  white-space: pre;
}
.dl.commentable {
  cursor: pointer;
}
.dl.commentable:hover {
  box-shadow: inset 0 0 0 999px var(--hover);
}
.dl.add,
.sp-cell.add {
  background: var(--good-wash);
}
.dl.del,
.sp-cell.del {
  background: var(--bad-wash);
}
.dl.meta {
  color: var(--ink-3);
}
.dl.conflictMarker {
  background: color-mix(in srgb, var(--warn) 18%, transparent);
  color: var(--warn);
  font-weight: 700;
}
.dl-no {
  flex: none;
  width: 30px;
  text-align: right;
  color: var(--ink-3);
  user-select: none;
  font-size: 10.5px;
}
.dl-txt {
  white-space: pre;
}
.dl-cmt {
  display: flex;
  gap: 6px;
  padding: 6px 8px;
  background: var(--page);
  border-top: 1px solid var(--line);
  border-bottom: 1px solid var(--line);
  font-family: var(--font);
}
.dv-split {
  display: grid;
  min-width: 620px;
}
.sp-row {
  display: grid;
  grid-template-columns: 1fr 1fr;
}
.sp-cell {
  display: flex;
  gap: 6px;
  padding: 0 8px 0 4px;
  min-width: 0;
  overflow: hidden;
}
.sp-r {
  border-left: 1px solid var(--line);
}
.sp-cell.empty {
  background: color-mix(in srgb, var(--page) 60%, transparent);
}
.blame-grid {
  display: grid;
  min-width: max-content;
  padding: 4px 0;
}
.bl-row {
  display: grid;
  grid-template-columns: 64px 92px 34px 36px 1fr;
  gap: 8px;
  align-items: baseline;
  padding: 0 10px;
}
.bl-row:hover {
  background: var(--hover);
}
.bl-sha {
  border: 0;
  background: transparent;
  padding: 0;
  text-align: left;
  color: var(--accent-strong);
  font: inherit;
  cursor: pointer;
}
.bl-sha:hover {
  text-decoration: underline;
}
.bl-auth {
  color: var(--ink-2);
  font-family: var(--font);
  font-size: 11px;
}
.bl-age,
.bl-ln {
  text-align: right;
  color: var(--ink-3);
  font-size: 10.5px;
}
.bl-code {
  white-space: pre;
}
</style>
