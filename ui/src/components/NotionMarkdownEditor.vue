<script setup lang="ts">
// Notion-level inline WYSIWYG Markdown editor right inside the same Code tab (no extra tabs!).
// Supports `/` slash commands, floating selection formatting bar, live checkboxes, editable tables,
// callouts, Mermaid inline previews, KaTeX math inline previews, and 100% lossless .md round-trip.
import { computed, onBeforeUnmount, onMounted, reactive, ref, shallowRef, watch } from 'vue'
import { Editor, EditorContent } from '@tiptap/vue-3'
import type { Editor as CoreEditor } from '@tiptap/core'
import StarterKit from '@tiptap/starter-kit'
import TaskList from '@tiptap/extension-task-list'
import TaskItem from '@tiptap/extension-task-item'
import { Table } from '@tiptap/extension-table'
import { TableRow } from '@tiptap/extension-table-row'
import { TableCell } from '@tiptap/extension-table-cell'
import { TableHeader } from '@tiptap/extension-table-header'
import Placeholder from '@tiptap/extension-placeholder'
import Link from '@tiptap/extension-link'
import Image from '@tiptap/extension-image'
import Highlight from '@tiptap/extension-highlight'
import Typography from '@tiptap/extension-typography'
import katex from 'katex'
import 'katex/dist/katex.min.css'
import DOMPurify from 'dompurify'
import { markdownToTiptapHtml, tiptapJsonToMarkdown } from '../markdownCodec'
import { addCodeContext, isDarkTheme, kbd } from '../ui'
import Icon from './Icon.vue'

const props = defineProps<{
  modelValue: string
  projectId?: string
  filePath?: string
  readonly?: boolean
}>()
const emit = defineEmits<{
  'update:modelValue': [value: string]
  save: []
}>()

const wrapEl = ref<HTMLElement | null>(null)
const editor = shallowRef<Editor | undefined>(undefined)
let lastEmitted = props.modelValue
let suppressEmit = false

// Floating selection toolbar state
const bubble = reactive({ open: false, x: 0, y: 0 })

// Slash command palette state
interface SlashItem {
  id: string
  label: string
  hint: string
  icon: string
  keywords: string
  run: (ed: CoreEditor) => void
}

const SLASH_ITEMS: SlashItem[] = [
  { id: 'h1', label: 'Heading 1', hint: 'Large section title', icon: 'h1', keywords: 'h1 title heading', run: (e) => e.chain().focus().setHeading({ level: 1 }).run() },
  { id: 'h2', label: 'Heading 2', hint: 'Medium section heading', icon: 'h2', keywords: 'h2 subtitle heading', run: (e) => e.chain().focus().setHeading({ level: 2 }).run() },
  { id: 'h3', label: 'Heading 3', hint: 'Small subsection heading', icon: 'h3', keywords: 'h3 heading', run: (e) => e.chain().focus().setHeading({ level: 3 }).run() },
  { id: 'todo', label: 'To-do list', hint: 'Track tasks with checkboxes', icon: 'todo', keywords: 'todo task checkbox list', run: (e) => e.chain().focus().toggleTaskList().run() },
  { id: 'ul', label: 'Bulleted list', hint: 'Simple bullet list', icon: 'list', keywords: 'bullet ul list', run: (e) => e.chain().focus().toggleBulletList().run() },
  { id: 'ol', label: 'Numbered list', hint: 'Ordered list', icon: 'list-ordered', keywords: 'number ol list', run: (e) => e.chain().focus().toggleOrderedList().run() },
  {
    id: 'table',
    label: 'Table',
    hint: 'Editable 3x3 markdown table',
    icon: 'table',
    keywords: 'table grid spreadsheet',
    run: (e) => e.chain().focus().insertTable({ rows: 3, cols: 3, withHeaderRow: true }).run(),
  },
  {
    id: 'callout',
    label: 'Callout',
    hint: 'Notion / GitHub note box',
    icon: 'info',
    keywords: 'callout note tip warning alert box',
    run: (e) => e.chain().focus().setBlockquote().insertContent('[!NOTE] ').run(),
  },
  {
    id: 'code',
    label: 'Code block',
    hint: 'Fenced syntax block',
    icon: 'code',
    keywords: 'code snippet fence',
    run: (e) => e.chain().focus().setCodeBlock({ language: 'ts' }).run(),
  },
  {
    id: 'mermaid',
    label: 'Mermaid diagram',
    hint: 'Flowchart / sequence diagram',
    icon: 'workflow',
    keywords: 'mermaid diagram chart flowchart',
    run: (e) => e.chain().focus().setCodeBlock({ language: 'mermaid' }).insertContent('flowchart LR\n  A[Start] --> B[Ship]').run(),
  },
  {
    id: 'math',
    label: 'Math equation',
    hint: 'KaTeX LaTeX formula block',
    icon: 'sigma',
    keywords: 'math latex katex equation formula',
    run: (e) => e.chain().focus().setCodeBlock({ language: 'math' }).insertContent('E = mc^2').run(),
  },
  { id: 'quote', label: 'Quote', hint: 'Capture a blockquote', icon: 'quote', keywords: 'quote blockquote', run: (e) => e.chain().focus().toggleBlockquote().run() },
  { id: 'hr', label: 'Divider', hint: 'Horizontal rule', icon: 'minus', keywords: 'divider hr line rule', run: (e) => e.chain().focus().setHorizontalRule().run() },
  {
    id: 'image',
    label: 'Image',
    hint: 'Embed URL or project image path',
    icon: 'image',
    keywords: 'image img picture photo',
    run: (e) => {
      const url = window.prompt('Image URL or relative project path (e.g. ./public/logo.png):')
      if (url?.trim()) e.chain().focus().setImage({ src: url.trim() }).run()
    },
  },
]

const slash = reactive({ open: false, q: '', sel: 0, x: 0, y: 0, from: 0, to: 0 })
const filteredSlash = computed(() => {
  const s = slash.q.trim().toLowerCase()
  if (!s) return SLASH_ITEMS
  return SLASH_ITEMS.filter((i) => (i.label + ' ' + i.hint + ' ' + i.keywords).toLowerCase().includes(s))
})

function askAiSelection() {
  const ed = editor.value
  if (!ed) return
  const { from, to, empty } = ed.state.selection
  if (empty) return
  const snippet = ed.state.doc.textBetween(from, to, '\n').trim()
  if (!snippet) return
  addCodeContext({
    projectId: props.projectId || '',
    path: props.filePath || 'document.md',
    startLine: 0,
    endLine: 0,
    code: snippet.slice(0, 12000),
    lang: 'markdown',
    linesOnly: false,
  })
  bubble.open = false
}

function updateFloatingUi(ed: CoreEditor) {
  const wrap = wrapEl.value
  if (!wrap) return
  const { from, to, empty } = ed.state.selection
  const rect = wrap.getBoundingClientRect()

  // 1) Slash command detection on empty selection (`/` at start of line or after whitespace)
  if (empty && !props.readonly) {
    const $from = ed.state.selection.$from
    const parentText = $from.parent.textBetween(0, $from.parentOffset, '\n', '\0')
    const m = parentText.match(/(?:^|\s)\/([a-z0-9-]*)$/i)
    if (m && $from.parent.type.name === 'paragraph') {
      const coords = ed.view.coordsAtPos(from)
      slash.open = true
      slash.q = m[1] || ''
      slash.sel = 0
      slash.from = from - m[1].length - 1
      slash.to = from
      slash.x = Math.max(12, Math.min(rect.width - 250, coords.left - rect.left))
      slash.y = coords.bottom - rect.top + wrap.scrollTop + 6
      bubble.open = false
      return
    }
  }
  slash.open = false

  // 2) Floating Notion formatting bubble on non-empty text selection
  if (!empty && !props.readonly && !ed.isActive('codeBlock')) {
    const start = ed.view.coordsAtPos(from)
    const end = ed.view.coordsAtPos(to)
    const midX = (start.left + end.right) / 2 - rect.left
    bubble.x = Math.max(130, Math.min(rect.width - 130, midX))
    bubble.y = Math.max(8, start.top - rect.top + wrap.scrollTop - 44)
    bubble.open = true
  } else {
    bubble.open = false
  }
}

function runSlash(item: SlashItem) {
  const ed = editor.value
  if (!ed) return
  ed.chain().focus().deleteRange({ from: slash.from, to: slash.to }).run()
  slash.open = false
  item.run(ed)
}

function onEditorKeyDown(e: KeyboardEvent) {
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
    e.preventDefault()
    emit('save')
    return
  }
  if (!slash.open) return
  const list = filteredSlash.value
  if (e.key === 'ArrowDown') {
    e.preventDefault()
    slash.sel = list.length ? (slash.sel + 1) % list.length : 0
  } else if (e.key === 'ArrowUp') {
    e.preventDefault()
    slash.sel = list.length ? (slash.sel - 1 + list.length) % list.length : 0
  } else if (e.key === 'Enter') {
    e.preventDefault()
    if (list[slash.sel]) runSlash(list[slash.sel])
  } else if (e.key === 'Escape') {
    e.preventDefault()
    slash.open = false
  }
}

function setLink() {
  const ed = editor.value
  if (!ed) return
  const prev = ed.getAttributes('link').href || ''
  const url = window.prompt('Link URL:', prev)
  if (url === null) return
  if (!url.trim()) ed.chain().focus().unsetLink().run()
  else ed.chain().focus().extendMarkRange('link').setLink({ href: url.trim() }).run()
}

// Inline live visuals for Mermaid & KaTeX math blocks present in the document (no separate preview tab!)
interface LiveVisual {
  key: string
  kind: 'mermaid' | 'math'
  source: string
  html: string
}
const visuals = ref<LiveVisual[]>([])
let mmdSeq = 0

async function refreshVisuals(md: string) {
  const items: LiveVisual[] = []
  const re = /```(mermaid|math)\s*\n([\s\S]*?)```|\$\$\n([\s\S]*?)\n\$\$/gi
  let m: RegExpExecArray | null
  let idx = 0
  while ((m = re.exec(md)) !== null) {
    if (m[1]?.toLowerCase() === 'mermaid') {
      items.push({ key: `v-${idx++}`, kind: 'mermaid', source: m[2].trim(), html: '' })
    } else {
      const expr = (m[2] ?? m[3] ?? '').trim()
      if (!expr) continue
      let rendered = ''
      try {
        rendered = katex.renderToString(expr, { displayMode: true, throwOnError: false })
      } catch {
        rendered = `<code>${expr}</code>`
      }
      items.push({ key: `v-${idx++}`, kind: 'math', source: expr, html: DOMPurify.sanitize(rendered) })
    }
  }
  visuals.value = items
  const mmds = items.filter((v) => v.kind === 'mermaid')
  if (mmds.length) {
    try {
      const mod = await import('mermaid')
      const mermaid = mod.default
      const dark = isDarkTheme.value
      mermaid.initialize({ startOnLoad: false, securityLevel: 'strict', theme: dark ? 'dark' : 'neutral' })
      for (const item of mmds) {
        try {
          const { svg } = await mermaid.render(`ks-nm-${++mmdSeq}`, item.source)
          item.html = DOMPurify.sanitize(svg, { USE_PROFILES: { svg: true, svgFilters: true } })
        } catch (e: any) {
          item.html = `<span class="small muted">${e?.message || 'Diagram syntax error'}</span>`
        }
      }
      visuals.value = [...items]
    } catch {
      /* ignore */
    }
  }
}

// Live document outline & stats
const headings = computed(() => {
  const out: { level: number; text: string }[] = []
  for (const line of (props.modelValue || '').split('\n')) {
    const m = line.match(/^(#{1,3})\s+(.+)$/)
    if (m) out.push({ level: m[1].length, text: m[2].replace(/[*_`~]/g, '').trim() })
  }
  return out
})
const wordCount = computed(() => {
  const words = (props.modelValue || '').trim().split(/\s+/).filter(Boolean)
  return words.length
})
const showOutline = ref(false)
const inTable = computed(() => !!editor.value?.isActive('table'))

function scrollToHeading(text: string) {
  const wrap = wrapEl.value
  if (!wrap) return
  const target = Array.from(wrap.querySelectorAll('h1, h2, h3')).find((el) => el.textContent?.trim() === text)
  target?.scrollIntoView({ behavior: 'smooth', block: 'start' })
}

let syncTimer = 0
onMounted(() => {
  const html = markdownToTiptapHtml(props.modelValue || '', props.projectId)
  const ed = new Editor({
    editable: !props.readonly,
    content: html,
    extensions: [
      StarterKit.configure({
        heading: { levels: [1, 2, 3, 4] },
      }),
      TaskList,
      TaskItem.configure({ nested: true }),
      Table.configure({ resizable: false }),
      TableRow,
      TableHeader,
      TableCell,
      Highlight,
      Typography,
      Link.configure({ openOnClick: false, autolink: true }),
      Image.configure({ inline: false }),
      Placeholder.configure({
        placeholder: ({ node }) => (node.type.name === 'heading' ? 'Heading' : "Type '/' for commands, or write Markdown…"),
      }),
    ],
    onUpdate: ({ editor: e }) => {
      if (suppressEmit) return
      window.clearTimeout(syncTimer)
      syncTimer = window.setTimeout(() => {
        const md = tiptapJsonToMarkdown(e.getJSON())
        lastEmitted = md
        emit('update:modelValue', md)
        void refreshVisuals(md)
      }, 140)
    },
    onSelectionUpdate: ({ editor: e }) => updateFloatingUi(e),
    onBlur: () => {
      window.setTimeout(() => {
        bubble.open = false
      }, 150)
    },
  })
  editor.value = ed
  void refreshVisuals(props.modelValue || '')
})

watch(
  () => props.modelValue,
  (val) => {
    if (!editor.value || val === lastEmitted) return
    lastEmitted = val
    suppressEmit = true
    editor.value.commands.setContent(markdownToTiptapHtml(val || '', props.projectId), { emitUpdate: false })
    suppressEmit = false
    void refreshVisuals(val || '')
  },
)

watch(
  () => props.readonly,
  (ro) => editor.value?.setEditable(!ro),
)

watch(isDarkTheme, () => {
  void refreshVisuals(props.modelValue || '')
})

onBeforeUnmount(() => {
  window.clearTimeout(syncTimer)
  editor.value?.destroy()
  editor.value = undefined
})
</script>

<template>
  <div class="nmd-shell" @keydown="onEditorKeyDown">
    <!-- Subtle inline Notion formatting & table strip -->
    <div v-if="editor && !readonly" class="nmd-toolbar small">
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('heading', { level: 1 }) }" v-tip="'Heading 1'" @click="editor.chain().focus().toggleHeading({ level: 1 }).run()">H1</button>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('heading', { level: 2 }) }" v-tip="'Heading 2'" @click="editor.chain().focus().toggleHeading({ level: 2 }).run()">H2</button>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('heading', { level: 3 }) }" v-tip="'Heading 3'" @click="editor.chain().focus().toggleHeading({ level: 3 }).run()">H3</button>
      <span class="nmd-sep"></span>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('bold') }" v-tip="'Bold (' + kbd('mod+b') + ')'" @click="editor.chain().focus().toggleBold().run()"><strong>B</strong></button>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('italic') }" v-tip="'Italic (' + kbd('mod+i') + ')'" @click="editor.chain().focus().toggleItalic().run()"><em>I</em></button>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('strike') }" v-tip="'Strikethrough'" @click="editor.chain().focus().toggleStrike().run()"><s>S</s></button>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('code') }" v-tip="'Inline code'" @click="editor.chain().focus().toggleCode().run()"><Icon name="code" :size="13" /></button>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('highlight') }" v-tip="'Highlight'" @click="editor.chain().focus().toggleHighlight().run()">Hi</button>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('link') }" v-tip="'Link'" @click="setLink"><Icon name="external" :size="12" /></button>
      <span class="nmd-sep"></span>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('taskList') }" v-tip="'To-do checklist'" @click="editor.chain().focus().toggleTaskList().run()"><Icon name="check" :size="13" /></button>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('bulletList') }" v-tip="'Bulleted list'" @click="editor.chain().focus().toggleBulletList().run()"><Icon name="list-plus" :size="13" /></button>
      <button type="button" class="nmd-tb" :class="{ on: editor.isActive('blockquote') }" v-tip="'Quote / Callout'" @click="editor.chain().focus().toggleBlockquote().run()"><Icon name="chat" :size="13" /></button>
      <button type="button" class="nmd-tb" v-tip="'Insert table'" @click="editor.chain().focus().insertTable({ rows: 3, cols: 3, withHeaderRow: true }).run()"><Icon name="columns" :size="13" /></button>

      <template v-if="inTable">
        <span class="nmd-sep"></span>
        <button type="button" class="nmd-tb" @click="editor.chain().focus().addRowAfter().run()">+Row</button>
        <button type="button" class="nmd-tb" @click="editor.chain().focus().addColumnAfter().run()">+Col</button>
        <button type="button" class="nmd-tb" @click="editor.chain().focus().deleteRow().run()">-Row</button>
        <button type="button" class="nmd-tb" @click="editor.chain().focus().deleteColumn().run()">-Col</button>
        <button type="button" class="nmd-tb danger" @click="editor.chain().focus().deleteTable().run()">Del table</button>
      </template>

      <span class="grow"></span>
      <span class="faint num">{{ wordCount }} words</span>
      <button
        v-if="headings.length"
        type="button"
        class="nmd-tb"
        :class="{ on: showOutline }"
        v-tip="'Toggle document outline'"
        @click="showOutline = !showOutline"
      >
        Outline ({{ headings.length }})
      </button>
    </div>

    <div class="nmd-body">
      <div ref="wrapEl" class="nmd-scroll">
        <div class="nmd-page">
          <EditorContent v-if="editor" :editor="editor" class="nmd-editor" />

          <!-- Inline rendered Mermaid diagrams & KaTeX math blocks right in the same document -->
          <div v-if="visuals.length" class="nmd-visuals">
            <div v-for="v in visuals" :key="v.key" class="nmd-vis panel">
              <div class="nmd-vis-head small faint">
                <Icon :name="v.kind === 'mermaid' ? 'sparkles' : 'bolt'" :size="12" />
                <span>{{ v.kind === 'mermaid' ? 'Rendered Mermaid diagram' : 'Rendered equation' }}</span>
              </div>
              <div class="nmd-vis-body" v-html="v.html"></div>
            </div>
          </div>
        </div>

        <!-- Floating Notion selection bubble toolbar -->
        <div
          v-if="bubble.open && editor"
          class="nmd-bubble"
          :style="{ left: bubble.x + 'px', top: bubble.y + 'px' }"
          @mousedown.prevent
        >
          <button type="button" :class="{ on: editor.isActive('bold') }" @click="editor.chain().focus().toggleBold().run()"><strong>B</strong></button>
          <button type="button" :class="{ on: editor.isActive('italic') }" @click="editor.chain().focus().toggleItalic().run()"><em>I</em></button>
          <button type="button" :class="{ on: editor.isActive('strike') }" @click="editor.chain().focus().toggleStrike().run()"><s>S</s></button>
          <button type="button" :class="{ on: editor.isActive('code') }" @click="editor.chain().focus().toggleCode().run()">&lt;/&gt;</button>
          <button type="button" :class="{ on: editor.isActive('highlight') }" @click="editor.chain().focus().toggleHighlight().run()">Hi</button>
          <button type="button" :class="{ on: editor.isActive('link') }" @click="setLink">Link</button>
          <button type="button" :class="{ on: editor.isActive('heading', { level: 2 }) }" @click="editor.chain().focus().toggleHeading({ level: 2 }).run()">H2</button>
          <span class="nmd-bsep"></span>
          <button type="button" class="nmd-ask-ai" v-tip.bottom="'Attach selection to Agent Chat'" @click="askAiSelection">
            <Icon name="sparkles" :size="12" />
            <span>Ask AI</span>
          </button>
        </div>

        <!-- Notion `/` slash command palette -->
        <div
          v-if="slash.open"
          class="nmd-slash panel"
          :style="{ left: slash.x + 'px', top: slash.y + 'px' }"
          role="listbox"
          @mousedown.prevent
        >
          <div class="nmd-slash-head small faint">Insert block</div>
          <button
            v-for="(item, idx) in filteredSlash"
            :key="item.id"
            type="button"
            class="nmd-slash-row"
            :class="{ sel: idx === slash.sel }"
            @mouseenter="slash.sel = idx"
            @click="runSlash(item)"
          >
            <Icon :name="item.icon" :size="14" />
            <span class="nmd-slash-txt">
              <strong>{{ item.label }}</strong>
              <span class="small faint">{{ item.hint }}</span>
            </span>
          </button>
          <p v-if="!filteredSlash.length" class="small faint nmd-slash-none">No matching block</p>
        </div>
      </div>

      <!-- Optional collapsible right-hand document outline inside the same tab -->
      <aside v-if="showOutline && headings.length" class="nmd-outline">
        <div class="small faint nmd-out-title">On this page</div>
        <button
          v-for="(h, i) in headings"
          :key="i"
          type="button"
          class="nmd-out-btn truncate"
          :style="{ paddingLeft: 8 + (h.level - 1) * 12 + 'px' }"
          @click="scrollToHeading(h.text)"
        >
          {{ h.text }}
        </button>
      </aside>
    </div>
  </div>
</template>

<style scoped>
.nmd-shell {
  position: relative;
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  background: var(--surface);
}
.nmd-toolbar {
  flex: none;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 3px;
  min-height: 34px;
  padding: 4px 12px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
}
.nmd-tb {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  height: 24px;
  min-width: 26px;
  padding: 0 7px;
  border: 1px solid transparent;
  border-radius: 5px;
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  cursor: pointer;
}
.nmd-tb:hover {
  background: var(--hover);
  color: var(--ink);
}
.nmd-tb.on {
  background: var(--accent-wash);
  border-color: color-mix(in srgb, var(--accent) 40%, var(--line));
  color: var(--accent-strong);
}
.nmd-tb.danger:hover {
  background: var(--bad-wash);
  color: var(--bad);
}
.nmd-sep {
  width: 1px;
  height: 15px;
  margin: 0 4px;
  background: var(--line);
}
.grow {
  flex: 1;
}
.nmd-body {
  flex: 1;
  min-height: 0;
  display: flex;
  overflow: hidden;
}
.nmd-scroll {
  position: relative;
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  padding: 32px 36px 80px;
}
.nmd-page {
  max-width: 780px;
  margin: 0 auto;
}
.nmd-editor :deep(.ProseMirror) {
  outline: 0;
  min-height: 420px;
  font-size: 15px;
  line-height: 1.72;
  color: var(--ink);
}
.nmd-editor :deep(.ProseMirror > * + *) {
  margin-top: 0.72em;
}
.nmd-editor :deep(h1) {
  font-size: 2em;
  font-weight: 800;
  letter-spacing: -0.025em;
  line-height: 1.2;
  margin-top: 1.2em;
  padding-bottom: 0.25em;
  border-bottom: 1px solid var(--line);
}
.nmd-editor :deep(h1:first-child) {
  margin-top: 0;
}
.nmd-editor :deep(h2) {
  font-size: 1.45em;
  font-weight: 750;
  letter-spacing: -0.02em;
  margin-top: 1.3em;
}
.nmd-editor :deep(h3) {
  font-size: 1.18em;
  font-weight: 700;
  margin-top: 1.1em;
}
.nmd-editor :deep(p.is-editor-empty:first-child::before),
.nmd-editor :deep(.is-empty::before) {
  content: attr(data-placeholder);
  float: left;
  color: var(--ink-3);
  pointer-events: none;
  height: 0;
}
.nmd-editor :deep(code) {
  font-family: var(--mono);
  font-size: 0.88em;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--code-bg);
  color: var(--accent-strong);
}
.nmd-editor :deep(pre) {
  padding: 14px 16px;
  border-radius: var(--r-md);
  background: var(--code-bg);
  border: 1px solid var(--line);
  overflow-x: auto;
}
.nmd-editor :deep(pre code) {
  padding: 0;
  background: transparent;
  color: var(--ink);
  font-size: 13px;
  line-height: 1.55;
}
.nmd-editor :deep(blockquote) {
  margin: 0.9em 0;
  padding: 10px 14px;
  border-left: 3px solid var(--accent);
  border-radius: 0 var(--r-md) var(--r-md) 0;
  background: color-mix(in srgb, var(--accent-wash) 26%, var(--page));
  color: var(--ink);
}
.nmd-editor :deep(mark) {
  background: color-mix(in srgb, #f5b700 35%, transparent);
  color: inherit;
  padding: 0 3px;
  border-radius: 3px;
}
.nmd-editor :deep(ul),
.nmd-editor :deep(ol) {
  padding-left: 1.5em;
}
.nmd-editor :deep(ul[data-type='taskList']) {
  list-style: none;
  padding-left: 0;
}
.nmd-editor :deep(ul[data-type='taskList'] li) {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  margin: 4px 0;
}
.nmd-editor :deep(ul[data-type='taskList'] li > label) {
  margin-top: 4px;
  flex: none;
}
.nmd-editor :deep(ul[data-type='taskList'] li[data-checked='true'] > div) {
  text-decoration: line-through;
  color: var(--ink-3);
}
.nmd-editor :deep(table) {
  width: 100%;
  border-collapse: collapse;
  margin: 1em 0;
  font-size: 13.5px;
}
.nmd-editor :deep(th),
.nmd-editor :deep(td) {
  border: 1px solid var(--line);
  padding: 7px 10px;
  text-align: left;
  vertical-align: top;
}
.nmd-editor :deep(th) {
  background: var(--page);
  font-weight: 700;
}
.nmd-editor :deep(hr) {
  border: 0;
  border-top: 1px solid var(--line);
  margin: 1.5em 0;
}
.nmd-editor :deep(img) {
  max-width: 100%;
  height: auto;
  border-radius: var(--r-md);
  border: 1px solid var(--line);
}
.nmd-editor :deep(a) {
  color: var(--accent-strong);
  text-decoration: underline;
  text-underline-offset: 2px;
}
.nmd-bubble {
  position: absolute;
  transform: translateX(-50%);
  z-index: 20;
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 4px;
  border-radius: 9px;
  background: var(--raised);
  border: 1px solid var(--line-strong);
  box-shadow: var(--shadow);
}
.nmd-bubble button {
  height: 26px;
  min-width: 26px;
  padding: 0 7px;
  border: 0;
  border-radius: 5px;
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  cursor: pointer;
}
.nmd-bubble button:hover {
  background: var(--hover);
  color: var(--ink);
}
.nmd-bubble button.on {
  background: var(--accent);
  color: var(--on-accent);
}
.nmd-bsep {
  width: 1px;
  height: 16px;
  background: var(--line);
  margin: 0 2px;
}
.nmd-bubble button.nmd-ask-ai {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 0 8px;
  background: var(--accent);
  color: var(--on-accent);
  font-weight: 600;
}
.nmd-bubble button.nmd-ask-ai:hover {
  filter: brightness(1.06);
  background: var(--accent);
  color: var(--on-accent);
}
.nmd-slash {
  position: absolute;
  z-index: 25;
  width: 248px;
  max-height: 310px;
  overflow-y: auto;
  padding: 6px;
  background: var(--raised);
  box-shadow: var(--shadow);
}
.nmd-slash-head {
  padding: 2px 8px 5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  font-size: 10.5px;
}
.nmd-slash-row {
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  padding: 6px 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink);
  text-align: left;
  cursor: pointer;
}
.nmd-slash-row.sel {
  background: var(--selected);
}
.nmd-slash-txt {
  display: flex;
  flex-direction: column;
  font-size: 12.5px;
  line-height: 1.25;
}
.nmd-slash-none {
  padding: 8px;
  margin: 0;
}
.nmd-visuals {
  display: flex;
  flex-direction: column;
  gap: 12px;
  margin-top: 24px;
}
.nmd-vis {
  overflow: hidden;
}
.nmd-vis-head {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 12px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
}
.nmd-vis-body {
  padding: 16px;
  overflow-x: auto;
  display: grid;
  place-items: center;
}
.nmd-outline {
  flex: none;
  width: 205px;
  border-left: 1px solid var(--line);
  background: var(--page);
  padding: 12px 8px;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.nmd-out-title {
  padding: 0 8px 6px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  font-size: 10.5px;
}
.nmd-out-btn {
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  text-align: left;
  padding: 4px 8px;
  cursor: pointer;
}
.nmd-out-btn:hover {
  background: var(--hover);
  color: var(--ink);
}
</style>
