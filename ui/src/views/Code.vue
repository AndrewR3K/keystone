<script setup lang="ts">
// Code: the project's files on the left, tabbed Monaco editors on the right.
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import type * as M from 'monaco-editor'
import { api, qs } from '../api'
import { state, project, selectProject, reveal } from '../store'
import { act, addCodeContext, confirm, confirmState, copyText, isDarkTheme, kbd, menu, onAct, openMenu, openProjectPicker, openRightTab, overlays, panels, setCodeChat, toast, toggleCodeChat, toggleCodeSide, type MenuItem } from '../ui'
import { ed, tabsOf, activeTab, modelFor, viewStates, loadMonaco, openFile, closeTab, closeMany, save, reload, syncWithDisk, restoreTabs, retarget, forget, moveTab, type Tab } from '../editor'
import { breakpointsFor, dbg, debugAction, loadDebugConfigs, startDebug, stopDebug, toggleBreakpoint } from '../debug'
import { extState, pluginEnabled, refreshExtensions } from '../extensions'
import Icon from '../components/Icon.vue'
import FileIcon from '../components/FileIcon.vue'
import FileTree from '../components/FileTree.vue'
import QuickOpen from '../components/QuickOpen.vue'
import MediaViewer from '../components/MediaViewer.vue'
import NotionMarkdownEditor from '../components/NotionMarkdownEditor.vue'

const tabs = computed(() => (project.value ? tabsOf(project.value.id) : []))
const tab = computed(() => (project.value ? activeTab(project.value.id) : null))
const visible = computed(() => state.view === 'code')

const tree = ref<InstanceType<typeof FileTree> | null>(null)
const host = ref<HTMLElement | null>(null)
const diffHost = ref<HTMLElement | null>(null)
const stageEl = ref<HTMLElement | null>(null)
const strip = ref<HTMLElement | null>(null)
const quick = ref(false)
const ready = ref(false)
const loadError = ref('')
const liveCode = ref('')
function rawUrl(t: Tab) {
  return `/api/fs/raw?project=${encodeURIComponent(t.projectId)}&path=${encodeURIComponent(t.path)}&v=${t.mtime}`
}
function isRichMedia(t: Tab | null): t is Tab & { kind: 'image' | 'video' | 'audio' | 'pdf' } {
  return !!t && (t.kind === 'image' || t.kind === 'video' || t.kind === 'audio' || t.kind === 'pdf')
}
function syncLiveCode() {
  const t = tab.value
  if (!t || !t.previewable) {
    liveCode.value = ''
    return
  }
  liveCode.value = modelFor(t)?.getValue() || ''
}

// ---- layout ---------------------------------------------------------------------------------
const sideW = ref(Math.min(520, Math.max(180, Number(localStorage.getItem('ks.code.w')) || 264)))
const sideOpen = computed(() => panels.codeSide)
const dragging = ref(false)
const toggleSide = toggleCodeSide
function resizeKey(e: KeyboardEvent) {
  if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return
  e.preventDefault()
  sideW.value = Math.round(Math.min(520, Math.max(180, sideW.value + (e.key === 'ArrowRight' ? 24 : -24))))
  localStorage.setItem('ks.code.w', String(sideW.value))
}
function resetSideWidth() {
  sideW.value = 264
  localStorage.setItem('ks.code.w', '264')
}
function startResize(e: PointerEvent) {
  const x0 = e.clientX
  const w0 = sideW.value
  dragging.value = true
  const move = (ev: PointerEvent) => (sideW.value = Math.round(Math.min(520, Math.max(180, w0 + ev.clientX - x0))))
  const up = () => {
    dragging.value = false
    localStorage.setItem('ks.code.w', String(sideW.value))
    window.removeEventListener('pointermove', move)
    window.removeEventListener('pointerup', up)
  }
  window.addEventListener('pointermove', move)
  window.addEventListener('pointerup', up)
}

// ---- Monaco ---------------------------------------------------------------------------------
let monaco: typeof M | null = null
let editor: M.editor.IStandaloneCodeEditor | null = null
let differ: M.editor.IStandaloneDiffEditor | null = null
let headModel: M.editor.ITextModel | null = null
let shownKey = ''
let applyTheme: ((dark: boolean) => void) | null = null
let booting = false

const status = reactive({ line: 1, col: 1, sel: 0, lang: '', eol: 'LF', indent: '' })
const selBar = reactive({ open: false, startLine: 0, endLine: 0, text: '', x: 0, y: 0 })
const selRangeLabel = computed(() =>
  selBar.startLine > 0 ? (selBar.endLine > selBar.startLine ? `L${selBar.startLine}–${selBar.endLine}` : `L${selBar.startLine}`) : '',
)
function clearSelBar() {
  selBar.open = false
  selBar.startLine = 0
  selBar.endLine = 0
  selBar.text = ''
}
function updateSelBar(e?: M.editor.IStandaloneCodeEditor | null) {
  const edInst = e || (tab.value?.compare ? differ?.getModifiedEditor() : editor)
  const model = edInst?.getModel()
  if (!edInst || !model || !tab.value || inNotionMode.value) {
    clearSelBar()
    return
  }
  const sel = edInst.getSelection()
  if (!sel || sel.isEmpty()) {
    clearSelBar()
    return
  }
  const startLine = sel.startLineNumber
  let endLine = sel.endLineNumber
  if (endLine > startLine && sel.endColumn === 1) endLine -= 1
  const fullRange = {
    startLineNumber: startLine,
    startColumn: 1,
    endLineNumber: endLine,
    endColumn: model.getLineMaxColumn(endLine),
  }
  let selectedText = model.getValueInRange(fullRange)
  if (selectedText.length > 20000) {
    selectedText = selectedText.slice(0, 20000) + '\n… (truncated; inspect file for remaining lines)'
  }
  const pos = edInst.getScrolledVisiblePosition({ lineNumber: startLine, column: sel.startColumn })
  const stageW = stageEl.value?.clientWidth || 640
  const stageH = stageEl.value?.clientHeight || 400
  if (!pos || pos.top < -24 || pos.top > stageH + 10) {
    clearSelBar()
    return
  }
  const edRect = edInst.getDomNode()?.getBoundingClientRect()
  const stRect = stageEl.value?.getBoundingClientRect()
  const offX = edRect && stRect ? edRect.left - stRect.left : 0
  const offY = edRect && stRect ? edRect.top - stRect.top : 0
  const rawX = offX + pos.left + 8
  const rawY = offY + pos.top
  const pillW = 276
  selBar.startLine = startLine
  selBar.endLine = endLine
  selBar.text = selectedText
  selBar.x = Math.round(Math.max(10, Math.min(Math.max(10, stageW - pillW - 12), rawX)))
  selBar.y = Math.round(rawY > 44 ? rawY - 38 : rawY + (pos.height || 20) + 6)
  selBar.open = true
}
function sendSelectionToChat(opts?: { linesOnly?: boolean; prompt?: string; wholeFileFallback?: boolean; editorInst?: M.editor.IStandaloneCodeEditor | null }) {
  const t = tab.value
  const p = project.value
  if (!t || !p) {
    if (!panels.codeChat) setCodeChat(true)
    nextTick(() => act('composer:focus'))
    return
  }
  // Rich Markdown mode: grab DOM text selection if any
  if (inNotionMode.value) {
    const domSel = window.getSelection()?.toString().trim() || ''
    if (domSel) {
      addCodeContext(
        {
          projectId: p.id,
          path: t.path,
          startLine: 0,
          endLine: 0,
          code: opts?.linesOnly ? undefined : domSel.slice(0, 12000),
          lang: 'markdown',
          linesOnly: !!opts?.linesOnly,
        },
        { prompt: opts?.prompt },
      )
      return
    }
    if (opts?.wholeFileFallback) {
      addCodeContext({ projectId: p.id, path: t.path, startLine: 0, endLine: 0, linesOnly: true }, { prompt: opts?.prompt })
      return
    }
    setCodeChat(true)
    nextTick(() => act('composer:focus'))
    return
  }
  const edInst = opts?.editorInst || (t.compare ? differ?.getModifiedEditor() : editor)
  const model = edInst?.getModel()
  const sel = edInst?.getSelection()
  if (edInst && model && sel && !sel.isEmpty()) {
    const startLine = sel.startLineNumber
    let endLine = sel.endLineNumber
    if (endLine > startLine && sel.endColumn === 1) endLine -= 1
    let code: string | undefined
    if (!opts?.linesOnly) {
      code = model.getValueInRange({
        startLineNumber: startLine,
        startColumn: 1,
        endLineNumber: endLine,
        endColumn: model.getLineMaxColumn(endLine),
      })
      if (code.length > 20000) code = code.slice(0, 20000) + '\n… (truncated; inspect file for remaining lines)'
    }
    addCodeContext(
      {
        projectId: p.id,
        path: t.path,
        startLine,
        endLine,
        code,
        lang: model.getLanguageId(),
        linesOnly: !!opts?.linesOnly,
      },
      { prompt: opts?.prompt },
    )
    return
  }
  if (opts?.wholeFileFallback) {
    addCodeContext(
      {
        projectId: p.id,
        path: t.path,
        startLine: 0,
        endLine: 0,
        linesOnly: true,
      },
      { prompt: opts?.prompt },
    )
    return
  }
  // Ctrl+L with no selection: open docked chat and focus composer (or toggle closed if composer is already focused)
  const activeInChat = !!(document.activeElement && document.activeElement.closest('.code-chat-pane'))
  if (panels.codeChat && activeInChat) {
    setCodeChat(false)
    nextTick(() => edInst?.focus())
  } else {
    setCodeChat(true)
    nextTick(() => act('composer:focus'))
  }
}
const dark = ref(isDarkTheme.value)
function readDark() {
  dark.value = isDarkTheme.value
  applyTheme?.(dark.value)
}
watch(isDarkTheme, readDark)

const EDITOR_OPTIONS: M.editor.IStandaloneEditorConstructionOptions = {
  automaticLayout: true,
  glyphMargin: true,
  fontFamily: "'JetBrains Mono Variable', ui-monospace, 'Cascadia Code', Consolas, monospace",
  fontSize: 13,
  lineHeight: 20,
  fontLigatures: false,
  minimap: { enabled: true, renderCharacters: false, maxColumn: 90 },
  smoothScrolling: true,
  cursorBlinking: 'smooth',
  cursorSmoothCaretAnimation: 'on',
  renderWhitespace: 'selection',
  renderLineHighlight: 'all',
  bracketPairColorization: { enabled: true },
  guides: { bracketPairs: true, indentation: true },
  stickyScroll: { enabled: true },
  scrollBeyondLastLine: false,
  padding: { top: 8, bottom: 8 },
  fixedOverflowWidgets: true,
  scrollbar: { verticalScrollbarSize: 11, horizontalScrollbarSize: 11 },
  tabSize: 2,
  wordWrap: (localStorage.getItem('ks.code.wrap') as 'on' | 'off') || 'off',
}
const wrap = ref(EDITOR_OPTIONS.wordWrap === 'on')
function toggleWrap() {
  wrap.value = !wrap.value
  localStorage.setItem('ks.code.wrap', wrap.value ? 'on' : 'off')
  editor?.updateOptions({ wordWrap: wrap.value ? 'on' : 'off' })
  differ?.updateOptions({ wordWrap: wrap.value ? 'on' : 'off' })
}

function readStatus() {
  const e = tab.value?.compare ? differ?.getModifiedEditor() : editor
  const model = e?.getModel()
  if (!e || !model || !monaco) return
  const s = e.getSelection()
  status.line = s?.positionLineNumber ?? 1
  status.col = s?.positionColumn ?? 1
  status.sel = s && !s.isEmpty() ? model.getValueLengthInRange(s) : 0
  const id = model.getLanguageId()
  status.lang = monaco.languages.getLanguages().find((l) => l.id === id)?.aliases?.[0] || id
  status.eol = model.getEOL() === '\r\n' ? 'CRLF' : 'LF'
  const o = model.getOptions()
  status.indent = o.insertSpaces ? `Spaces: ${o.indentSize}` : `Tab size: ${o.tabSize}`
}

// ---- Notion-level inline Markdown mode (same tab, zero extra tabs!) ------------------------
const showEditor = computed(() => !!tab.value && tab.value.kind === 'text' && !tab.value.error && !tab.value.loading)
const mdModePref = ref<'rich' | 'source'>((localStorage.getItem('ks.md.mode') as 'rich' | 'source') || 'rich')
const mdText = ref('')
const isMarkdownTab = computed(() => {
  const n = tab.value?.name.toLowerCase() || ''
  return tab.value?.kind === 'text' && (n.endsWith('.md') || n.endsWith('.mdx') || n.endsWith('.markdown'))
})
const inNotionMode = computed(() => showEditor.value && isMarkdownTab.value && !tab.value?.compare && mdModePref.value === 'rich')
function setMdMode(m: 'rich' | 'source') {
  mdModePref.value = m
  localStorage.setItem('ks.md.mode', m)
  if (m === 'rich' && tab.value) {
    mdText.value = modelFor(tab.value)?.getValue() || ''
  } else {
    nextTick(() => editor?.layout())
  }
}
function onNotionUpdate(val: string) {
  mdText.value = val
  const model = tab.value && modelFor(tab.value)
  if (model && model.getValue() !== val) {
    model.setValue(val)
  }
}

// ---- Breakpoints, execution line & Better Comments decorations -----------------------------
let bpDecos: M.editor.IEditorDecorationsCollection | null = null
let commentDecos: M.editor.IEditorDecorationsCollection | null = null
let lspProvidersWired = false
let lspSyncTimer = 0
const isDebugActive = computed(() => dbg.status === 'launching' || dbg.status === 'running' || dbg.status === 'paused')
const isDebuggableFile = computed(() => /\.(mjs|cjs|js|ts|mts|cts|py)$/i.test(tab.value?.name || ''))

function updateDebugDecorations() {
  if (!editor || !monaco || !tab.value) return
  if (!bpDecos) bpDecos = editor.createDecorationsCollection([])
  const decos: M.editor.IModelDeltaDecoration[] = []
  const bps = breakpointsFor(tab.value.path)
  for (const bp of bps) {
    decos.push({
      range: new monaco.Range(bp.line, 1, bp.line, 1),
      options: {
        isWholeLine: false,
        glyphMarginClassName: !bp.enabled ? 'ks-bp-glyph disabled' : bp.condition ? 'ks-bp-glyph cond' : 'ks-bp-glyph',
        glyphMarginHoverMessage: {
          value: bp.condition ? `Conditional breakpoint: \`${bp.condition}\` (Click to remove, Shift+click to edit)` : 'Breakpoint (Click to remove, Shift+click to add condition)',
        },
      },
    })
  }
  if (dbg.status === 'paused' && dbg.frames.length) {
    const f = dbg.frames[dbg.activeFrame] || dbg.frames[0]
    if (f && f.path === tab.value.path) {
      decos.push({
        range: new monaco.Range(f.line, 1, f.line, 1),
        options: {
          isWholeLine: true,
          className: 'ks-dbg-line',
          glyphMarginClassName: 'ks-dbg-arrow',
          glyphMarginHoverMessage: { value: `Paused at ${f.name} (line ${f.line})` },
        },
      })
    }
  }
  bpDecos.set(decos)
}

function updateBetterComments() {
  if (!editor || !monaco) return
  if (!commentDecos) commentDecos = editor.createDecorationsCollection([])
  const model = editor.getModel()
  if (!model || !pluginEnabled('aaron-bond.better-comments')) {
    commentDecos.set([])
    return
  }
  const decos: M.editor.IModelDeltaDecoration[] = []
  const lineCount = Math.min(model.getLineCount(), 4000)
  for (let ln = 1; ln <= lineCount; ln++) {
    const txt = model.getLineContent(ln)
    const m = txt.match(/(?:\/\/|#)\s*(!|\?|TODO:?|FIXME:?|\*|\/\/)(.*)$/i)
    if (!m) continue
    const startCol = (m.index ?? 0) + 1
    const tag = m[1].toUpperCase()
    const cls =
      tag === '!'
        ? 'ks-bc-alert'
        : tag === '?'
          ? 'ks-bc-query'
          : tag.startsWith('TODO') || tag.startsWith('FIXME')
            ? 'ks-bc-todo'
            : tag === '*'
              ? 'ks-bc-star'
              : 'ks-bc-strike'
    decos.push({
      range: new monaco.Range(ln, startCol, ln, txt.length + 1),
      options: { inlineClassName: cls },
    })
  }
  commentDecos.set(decos)
}

const LSP_LANGS = ['vue', 'rust', 'python', 'css', 'scss', 'html']
const NUXT_AUTO_IMPORTS = [
  ['useFetch', 'Nuxt data fetching composable (SSR-safe)'],
  ['useAsyncData', 'Nuxt async data composable'],
  ['useRoute', 'Access current Nuxt / Vue Router route'],
  ['useRouter', 'Access Nuxt / Vue Router instance'],
  ['useState', 'SSR-friendly shared reactive state'],
  ['useRuntimeConfig', 'Access Nuxt public & private runtime config'],
  ['useHead', 'Manage document head tags & meta'],
  ['useSeoMeta', 'Type-safe SEO meta tags composable'],
  ['definePageMeta', 'Define Nuxt page layout, middleware & metadata'],
  ['navigateTo', 'Programmatic Nuxt route navigation'],
  ['defineEventHandler', 'Define Nitro server API route handler'],
  ['ref', 'Vue reactive reference'],
  ['computed', 'Vue computed reactive getter'],
  ['reactive', 'Vue reactive object proxy'],
  ['watch', 'Vue reactive watcher'],
  ['onMounted', 'Vue component mounted lifecycle hook'],
] as const

function wireLspProviders(MNS: typeof M) {
  if (lspProvidersWired) return
  lspProvidersWired = true

  for (const lang of LSP_LANGS) {
    MNS.languages.registerHoverProvider(lang, {
      async provideHover(model, pos) {
        const p = project.value
        const t = tab.value
        if (!p || !t || modelFor(t) !== model) return null
        try {
          const r = await api.post('lsp/hover', {
            project_id: p.id,
            path: t.path,
            language: lang,
            line: pos.lineNumber - 1,
            character: pos.column - 1,
          })
          const c = r?.contents
          if (!c) return null
          const val = typeof c === 'string' ? c : typeof c.value === 'string' ? c.value : Array.isArray(c) ? c.map((x: any) => (typeof x === 'string' ? x : x.value || '')).join('\n\n') : ''
          if (!val) return null
          return { contents: [{ value: val }] }
        } catch {
          return null
        }
      },
    })

    MNS.languages.registerCompletionItemProvider(lang, {
      triggerCharacters: ['.', ':', '/', '"', "'", '<', '@', ' '],
      async provideCompletionItems(model, pos) {
        const word = model.getWordUntilPosition(pos)
        const range = new MNS.Range(pos.lineNumber, word.startColumn, pos.lineNumber, word.endColumn)
        const suggestions: M.languages.CompletionItem[] = []

        // Nuxt + Vue auto-imports when Nuxt Official plugin is enabled
        if (lang === 'vue' && pluginEnabled('nuxt.official')) {
          for (const [label, detail] of NUXT_AUTO_IMPORTS) {
            suggestions.push({
              label,
              kind: MNS.languages.CompletionItemKind.Function,
              insertText: label,
              detail: 'Nuxt / Vue auto-import',
              documentation: detail,
              range,
            })
          }
        }

        const p = project.value
        const t = tab.value
        if (p && t && modelFor(t) === model) {
          try {
            const r = await api.post('lsp/complete', {
              project_id: p.id,
              path: t.path,
              language: lang,
              line: pos.lineNumber - 1,
              character: pos.column - 1,
            })
            const rawItems = Array.isArray(r) ? r : Array.isArray(r?.items) ? r.items : []
            for (const it of rawItems.slice(0, 60)) {
              if (!it?.label) continue
              suggestions.push({
                label: String(it.label),
                kind: MNS.languages.CompletionItemKind.Property,
                insertText: String(it.insertText || it.label),
                detail: it.detail ? String(it.detail) : `${lang} LSP`,
                documentation: typeof it.documentation === 'string' ? it.documentation : it.documentation?.value || undefined,
                range,
              })
            }
          } catch {
            /* keep local suggestions */
          }
        }
        return { suggestions }
      },
    })
  }
}

function scheduleLspSync() {
  window.clearTimeout(lspSyncTimer)
  const p = project.value
  const t = tab.value
  const MNS = monaco
  if (!p || !t || !MNS || t.kind !== 'text') return
  const model = modelFor(t)
  if (!model) return
  const lang = model.getLanguageId()
  if (!LSP_LANGS.includes(lang)) return
  lspSyncTimer = window.setTimeout(async () => {
    try {
      const r = await api.post('lsp/sync', {
        project_id: p.id,
        path: t.path,
        language: lang,
        text: model.getValue(),
      })
      if (r?.active && Array.isArray(r.diagnostics)) {
        const markers: M.editor.IMarkerData[] = r.diagnostics.map((d: any) => ({
          severity: d.severity === 1 ? MNS.MarkerSeverity.Error : d.severity === 2 ? MNS.MarkerSeverity.Warning : MNS.MarkerSeverity.Info,
          message: String(d.message || ''),
          startLineNumber: (d.range?.start?.line ?? 0) + 1,
          startColumn: (d.range?.start?.character ?? 0) + 1,
          endLineNumber: (d.range?.end?.line ?? 0) + 1,
          endColumn: (d.range?.end?.character ?? 0) + 2,
          source: d.source || `${lang}-lsp`,
        }))
        MNS.editor.setModelMarkers(model, 'keystone-lsp', markers)
      }
    } catch {
      /* LSP optional */
    }
  }, 420)
}

function wire(e: M.editor.IStandaloneCodeEditor) {
  if (!monaco) return
  wireLspProviders(monaco)
  e.onDidChangeCursorSelection(() => {
    readStatus()
    updateSelBar(e)
  })
  e.onDidScrollChange(() => {
    if (selBar.open) updateSelBar(e)
  })
  e.onDidChangeModel(() => {
    clearSelBar()
    readStatus()
    updateDebugDecorations()
    updateBetterComments()
    scheduleLspSync()
  })
  e.onDidChangeModelOptions(readStatus)
  e.onDidChangeModelLanguage(readStatus)
  e.onDidChangeModelContent(() => {
    if (tab.value?.livePreview) syncLiveCode()
    if (isMarkdownTab.value && tab.value) {
      mdText.value = modelFor(tab.value)?.getValue() || ''
    }
    updateBetterComments()
    scheduleLspSync()
  })
  // Click Monaco left glyph margin to toggle breakpoints (Shift+click for conditional breakpoint)
  e.onMouseDown((ev) => {
    if (!monaco || !tab.value) return
    if (ev.target.type === monaco.editor.MouseTargetType.GUTTER_GLYPH_MARGIN && ev.target.position) {
      const line = ev.target.position.lineNumber
      if (ev.event.shiftKey) {
        const existing = breakpointsFor(tab.value.path).find((b) => b.line === line)
        const cond = window.prompt(`Breakpoint condition for ${tab.value.name}:${line} (leave blank to clear condition):`, existing?.condition || '')
        if (cond !== null) toggleBreakpoint(tab.value.path, line, cond.trim())
      } else {
        toggleBreakpoint(tab.value.path, line)
      }
      updateDebugDecorations()
    }
  })
  e.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => tab.value && save(tab.value))
  e.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyL, () => sendSelectionToChat({ linesOnly: false, editorInst: e }))
  e.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyMod.Shift | monaco.KeyCode.KeyL, () => sendSelectionToChat({ linesOnly: true, editorInst: e }))
  e.addCommand(monaco.KeyCode.F9, () => {
    const pos = e.getPosition()
    if (tab.value && pos) {
      toggleBreakpoint(tab.value.path, pos.lineNumber)
      updateDebugDecorations()
    }
  })
  e.addAction({
    id: 'keystone.add-to-chat',
    label: 'Add selection to Agent Chat',
    contextMenuGroupId: 'navigation',
    contextMenuOrder: 1,
    run: (x) => sendSelectionToChat({ linesOnly: false, wholeFileFallback: true, editorInst: x as M.editor.IStandaloneCodeEditor }),
  })
  e.addAction({
    id: 'keystone.add-lines-to-chat',
    label: 'Add line numbers to Agent Chat',
    contextMenuGroupId: 'navigation',
    contextMenuOrder: 2,
    run: (x) => {
      const t = tab.value
      const p = project.value
      const s = x.getSelection()
      if (!t || !p) return
      if (s && !s.isEmpty()) {
        sendSelectionToChat({ linesOnly: true, editorInst: x as M.editor.IStandaloneCodeEditor })
      } else {
        const line = s?.startLineNumber || 0
        addCodeContext({ projectId: p.id, path: t.path, startLine: line, endLine: line, linesOnly: true })
      }
    },
  })
  e.addAction({
    id: 'keystone.explain-selection',
    label: 'Explain selection with Agent',
    contextMenuGroupId: 'navigation',
    contextMenuOrder: 3,
    run: (x) => sendSelectionToChat({ linesOnly: false, wholeFileFallback: true, prompt: 'Explain what this code does:', editorInst: x as M.editor.IStandaloneCodeEditor }),
  })
}

async function boot() {
  if (booting || editor) return
  booting = true
  try {
    if (!monaco) {
      const m = await loadMonaco()
      monaco = m.monaco
      applyTheme = m.applyEditorTheme
      readDark()
      // The editor measures characters once; measure again when the web font has arrived.
      document.fonts?.ready.then(() => monaco?.editor.remeasureFonts())
    }
    await nextTick()
    if (!host.value || editor) return
    editor = monaco.editor.create(host.value, { ...EDITOR_OPTIONS, model: null })
    wire(editor)
    ready.value = true
    if (project.value) await restoreTabs(project.value.id)
    attach()
  } catch (e: any) {
    loadError.value = e?.message || String(e)
  } finally {
    booting = false
  }
}

async function attach() {
  clearSelBar()
  if (!monaco || !editor) return
  const t = tab.value
  if (shownKey && shownKey !== t?.key && editor.getModel()) viewStates.set(shownKey, editor.saveViewState())
  const model = t && t.kind === 'text' && !t.error && !t.loading ? modelFor(t) : null
  if (!t || !model) {
    editor.setModel(null)
    differ?.setModel(null)
    shownKey = ''
    return
  }
  if (t.compare) {
    if (!differ && diffHost.value) {
      differ = monaco.editor.createDiffEditor(diffHost.value, { ...EDITOR_OPTIONS, renderSideBySide: true, originalEditable: false, readOnly: t.readonly })
      wire(differ.getModifiedEditor())
    }
    try {
      const r = await api.get('fs/head' + qs({ project: t.projectId, path: t.path }))
      if (tab.value?.key !== t.key || !t.compare) return
      headModel?.dispose()
      headModel = monaco.editor.createModel(r.text, model.getLanguageId())
      differ?.setModel({ original: headModel, modified: model })
      if (!r.exists) toast(`${t.name} isn't in the last commit yet, so everything shows as new`, 'info')
    } catch (e: any) {
      t.compare = false
      toast(e.message, 'error')
    }
  } else {
    differ?.setModel(null)
    if (editor.getModel() !== model) {
      editor.setModel(model)
      const vs = viewStates.get(t.key)
      if (vs) editor.restoreViewState(vs)
    }
    editor.updateOptions({ readOnly: t.readonly })
  }
  shownKey = t.key
  readStatus()
  if (isMarkdownTab.value) mdText.value = model.getValue()
  updateDebugDecorations()
  updateBetterComments()
  scheduleLspSync()
  if (t.livePreview) syncLiveCode()
  if (visible.value && !quick.value && !menu.open && !inNotionMode.value) (t.compare ? differ?.getModifiedEditor() : editor)?.focus()
}
watch(() => [tab.value?.key, tab.value?.compare, tab.value?.loading, tab.value?.kind, tab.value?.error], attach, { flush: 'post' })
watch(() => [dbg.status, dbg.activeFrame, dbg.frames, dbg.breakpoints], updateDebugDecorations, { deep: true })
watch(() => extState.plugins, updateBetterComments, { deep: true })
watch(
  () => project.value?.id,
  (id) => {
    if (id) void loadDebugConfigs(id)
    void refreshExtensions()
  },
  { immediate: true },
)
watch(
  () => tab.value?.path,
  () => nextTick(() => strip.value?.querySelector('.tab.on')?.scrollIntoView({ block: 'nearest', inline: 'nearest' })),
)
watch(
  host,
  (el) => {
    if (el) {
      if (!editor) void boot()
    } else if (editor || differ) {
      headModel?.dispose()
      headModel = null
      differ?.dispose()
      differ = null
      editor?.dispose()
      editor = null
      shownKey = ''
      ready.value = false
    }
  },
  { flush: 'post' },
)
watch(
  () => project.value?.id,
  (id) => id && ready.value && restoreTabs(id),
)

// ---- open, close, save ----------------------------------------------------------------------
function open(path: string, preview = false) {
  if (project.value) return openFile(project.value.id, path, { preview })
}
function activate(t: Tab) {
  ed.active[t.projectId] = t.path
}
function step(by: number) {
  const list = tabs.value
  const i = list.findIndex((t) => t.path === tab.value?.path)
  if (list.length > 1 && i >= 0) activate(list[(i + by + list.length) % list.length])
}
async function loadDisk(t: Tab) {
  const ok = await confirm({ title: `Load ${t.name} from disk?`, body: 'Your unsaved edits in this tab will be replaced by the version on disk.', confirmLabel: 'Load from disk', danger: true })
  if (ok) await reload(t)
}
function tabMenu(e: MouseEvent, t: Tab) {
  const list = tabs.value
  const i = list.indexOf(t)
  const items: (MenuItem | null)[] = [
    { label: 'Close', icon: 'x', kbd: kbd('alt+w'), run: () => closeTab(t) },
    { label: 'Close the others', disabled: list.length < 2, run: () => closeMany(list.filter((x) => x !== t)) },
    { label: 'Close tabs to the right', disabled: i === list.length - 1, run: () => closeMany(list.slice(i + 1)) },
    { label: 'Close saved tabs', disabled: !list.some((x) => !x.dirty), run: () => closeMany(list.filter((x) => !x.dirty)) },
    { sep: true },
    t.preview ? { label: 'Keep open', icon: 'pin', run: () => (t.preview = false) } : null,
    { label: 'Save', icon: 'disk', kbd: kbd('mod+s'), disabled: !t.dirty, run: () => save(t) },
    { label: t.compare ? 'Back to the editor' : 'Compare with the last commit', icon: 'compare', disabled: t.kind !== 'text', run: () => ((t.compare = !t.compare), activate(t)) },
    { sep: true },
    { label: 'Show in the file list', icon: 'folder', run: () => (sideOpen.value || toggleSide(), tree.value?.showPath(t.path)) },
    { label: 'Copy path inside the project', icon: 'copy', run: () => copyText(t.path, 'Path copied') },
    { label: 'Add file to Agent Chat', icon: 'sparkles', run: () => addCodeContext({ projectId: t.projectId, path: t.path, startLine: 0, endLine: 0, linesOnly: true }) },
    { label: 'Show in file explorer', icon: 'reveal', disabled: t.gone, run: () => reveal(t.projectId, t.path) },
  ]
  openMenu(e, items)
}
function projectMenu(e: MouseEvent) {
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Projects' },
    ...state.projects.map((p): MenuItem => ({ label: p.name, hint: p.path.length > 38 ? '…' + p.path.slice(-36) : p.path, checked: p.id === state.projectId, run: () => selectProject(p.id) })),
    { sep: true },
    { label: 'New project', icon: 'plus', run: () => openProjectPicker('create') },
    { label: 'Add existing folder', icon: 'folder-plus', run: () => openProjectPicker('open') },
  ])
}

// ---- tab drag ------------------------------------------------------------------------------
const dragPath = ref('')
const overPath = ref('')
function drop(before: string | null) {
  if (project.value && dragPath.value) moveTab(project.value.id, dragPath.value, before)
  dragPath.value = ''
  overPath.value = ''
}
function stripWheel(e: WheelEvent) {
  if (strip.value && Math.abs(e.deltaY) > Math.abs(e.deltaX)) strip.value.scrollLeft += e.deltaY
}

// ---- status bar menus ----------------------------------------------------------------------
function eolMenu(e: MouseEvent) {
  const model = tab.value && modelFor(tab.value)
  if (!model || !monaco) return
  const M = monaco
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Line endings' },
    { label: 'LF (Unix, macOS)', checked: status.eol === 'LF', run: () => (model.pushEOL(M.editor.EndOfLineSequence.LF), readStatus()) },
    { label: 'CRLF (Windows)', checked: status.eol === 'CRLF', run: () => (model.pushEOL(M.editor.EndOfLineSequence.CRLF), readStatus()) },
  ])
}
function indentMenu(e: MouseEvent) {
  const model = tab.value && modelFor(tab.value)
  if (!model) return
  const o = model.getOptions()
  const spaces = (n: number): MenuItem => ({ label: `${n} spaces`, checked: o.insertSpaces && o.indentSize === n, run: () => (model.updateOptions({ insertSpaces: true, tabSize: n, indentSize: n }), readStatus()) })
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Indent with' },
    spaces(2),
    spaces(4),
    spaces(8),
    { label: 'Tabs', checked: !o.insertSpaces, run: () => (model.updateOptions({ insertSpaces: false }), readStatus()) },
    { sep: true },
    { label: 'Wrap long lines', checked: wrap.value, run: toggleWrap },
  ])
}
function gotoLine() {
  const e = tab.value?.compare ? differ?.getModifiedEditor() : editor
  e?.focus()
  e?.trigger('keystone', 'editor.action.gotoLine', null)
}

// ---- keys, events, disk watch --------------------------------------------------------------
function onKey(e: KeyboardEvent) {
  if (!visible.value || overlays.palette || overlays.shortcuts || overlays.picker || confirmState.open) return
  const mod = e.ctrlKey || e.metaKey
  const k = e.key.toLowerCase()
  if (quick.value || menu.open) return
  let hit = true
  if (mod && !e.shiftKey && !e.altKey && k === 'p') quick.value = !!project.value
  else if (mod && !e.shiftKey && !e.altKey && k === 's') tab.value && save(tab.value)
  else if (e.key === 'F5' && !e.shiftKey) isDebugActive.value ? (dbg.status === 'paused' && void debugAction('continue')) : void startDebug()
  else if (e.key === 'F5' && e.shiftKey && isDebugActive.value) void stopDebug()
  else if (e.key === 'F10' && dbg.status === 'paused') void debugAction('step_over')
  else if (e.key === 'F11' && !e.shiftKey && dbg.status === 'paused') void debugAction('step_into')
  else if (e.key === 'F11' && e.shiftKey && dbg.status === 'paused') void debugAction('step_out')
  else if (((e.altKey && !mod) || (mod && !e.altKey)) && !e.shiftKey && e.code === 'KeyW') tab.value && closeTab(tab.value)
  else if (mod && !e.shiftKey && !e.altKey && k === 'b') toggleSide()
  else if (mod && e.shiftKey && e.code === 'KeyE') (sideOpen.value || toggleSide(), nextTick(() => tree.value?.focus()))
  else if (mod && e.key === 'PageDown') step(1)
  else if (mod && e.key === 'PageUp') step(-1)
  else hit = false
  if (hit) {
    e.preventDefault()
    e.stopPropagation()
  }
}

let timer = 0
const offs: (() => void)[] = []
const sync = () => visible.value && !document.hidden && project.value && syncWithDisk(project.value.id)
onMounted(() => {
  boot()
  window.addEventListener('keydown', onKey, true)
  window.addEventListener('focus', sync)
  timer = window.setInterval(sync, 2500)
  offs.push(
    onAct('code:open', (path: string) => open(path)),
    onAct('code:quick-open', () => (quick.value = !!project.value)),
    onAct('code:send-selection-to-chat', (d?: { linesOnly?: boolean }) => sendSelectionToChat({ linesOnly: !!d?.linesOnly })),
    onAct('debug:jump', async (loc: { path: string; line: number; endLine?: number }) => {
      if (!loc?.path || !project.value) return
      await open(loc.path, false)
      await nextTick()
      if (isMarkdownTab.value) setMdMode('source')
      if (editor && loc.line > 0) {
        editor.revealLineInCenter(loc.line)
        const model = editor.getModel()
        if (loc.endLine && loc.endLine >= loc.line && model) {
          editor.setSelection({
            startLineNumber: loc.line,
            startColumn: 1,
            endLineNumber: Math.min(loc.endLine, model.getLineCount()),
            endColumn: model.getLineMaxColumn(Math.min(loc.endLine, model.getLineCount())),
          })
        } else {
          editor.setPosition({ lineNumber: loc.line, column: 1 })
        }
        updateDebugDecorations()
      }
    }),
  )
})
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKey, true)
  window.removeEventListener('focus', sync)
  window.clearInterval(timer)
  offs.forEach((f) => f())
  headModel?.dispose()
  differ?.dispose()
  editor?.dispose()
})
watch(visible, (v) => {
  if (!v) {
    clearSelBar()
    return
  }
  sync()
  nextTick(() => editor?.layout())
})
watch(() => [panels.codeChat, panels.codeChatWidth], () => {
  if (visible.value) nextTick(() => {
    editor?.layout()
    differ?.layout()
  })
})
watch(inNotionMode, (v) => {
  if (v) clearSelBar()
})

const crumbs = computed(() => (tab.value ? tab.value.path.split('/') : []))
const sizeText = (n: number) => (n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(1) + ' KB' : (n / 1048576).toFixed(1) + ' MB')
</script>

<template>
  <div class="code" :class="{ dragging, 'side-closed': !sideOpen }" :style="{ '--code-side-w': sideW + 'px' }">
    <!-- no project yet -->
    <div v-if="!project" class="blank view-in">
      <Icon name="code" :size="30" />
      <h2>Open a project to see its files</h2>
      <p class="muted">The editor works on the same project folders as your threads.</p>
      <div class="blank-acts">
        <button class="btn primary" @click="openProjectPicker('create')"><Icon name="plus" /> New project</button>
        <button class="btn" @click="openProjectPicker('open')"><Icon name="folder-plus" /> Add existing folder</button>
      </div>
    </div>

    <template v-else>
      <aside
        class="side"
        :inert="!sideOpen"
        @transitionend="($event.propertyName === 'width') && editor?.layout()"
      >
        <div class="side-inner">
          <button class="proj" aria-haspopup="menu" v-tip.bottom="project.path" @click="projectMenu">
            <Icon name="folder" :size="15" />
            <span class="truncate">{{ project.name }}</span>
            <Icon name="down" :size="13" />
          </button>
          <FileTree
            ref="tree"
            :project="project"
            :current="tab?.path || ''"
            :visible="visible && sideOpen"
            @open="open"
            @renamed="(from, to) => retarget(project!.id, from, to)"
            @removed="(path) => forget(project!.id, path)"
            @restored="sync"
          />
        </div>
      </aside>
      <div
        v-if="sideOpen"
        class="grip"
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize the file list"
        tabindex="0"
        @pointerdown.prevent="startResize"
        @keydown="resizeKey"
        @dblclick="resetSideWidth"
      ></div>

      <section class="main">
        <div class="tabbar">
          <div ref="strip" class="strip" role="tablist" aria-label="Open files" @wheel.passive="stripWheel" @dragover.prevent @drop="drop(null)">
            <div
              v-for="t in tabs"
              :key="t.key"
              class="tab"
              :class="{ on: t.path === tab?.path, preview: t.preview, dirty: t.dirty, gone: t.gone, over: overPath === t.path && dragPath !== t.path }"
              role="tab"
              :aria-selected="t.path === tab?.path"
              :tabindex="t.path === tab?.path ? 0 : -1"
              draggable="true"
              v-tip.bottom="t.path"
              @click="activate(t)"
              @dblclick="t.preview = false"
              @auxclick.middle.prevent="closeTab(t)"
              @contextmenu="tabMenu($event, t)"
              @keydown.enter="activate(t)"
              @dragstart="dragPath = t.path"
              @dragover.prevent.stop="overPath = t.path"
              @dragleave="overPath === t.path && (overPath = '')"
              @drop.stop="drop(t.path)"
              @dragend="((dragPath = ''), (overPath = ''))"
            >
              <FileIcon :name="t.name" :size="15" />
              <span class="tab-name truncate">{{ t.name }}</span>
              <span v-if="t.saving" class="spin sm"></span>
              <button class="tab-x" :aria-label="(t.dirty ? 'Unsaved. ' : '') + 'Close ' + t.name" @click.stop="closeTab(t)">
                <span class="dot-dirty"></span><Icon name="x" :size="13" />
              </button>
            </div>
          </div>
          <button v-tip.bottom="'Go to file  ' + kbd('mod+p')" class="icon-btn" aria-label="Go to file" @click="quick = true"><Icon name="search" :size="15" /></button>
          <button
            type="button"
            class="chat-toggle"
            :class="{ on: panels.codeChat }"
            :aria-pressed="panels.codeChat"
            v-tip.bottom="(panels.codeChat ? 'Hide' : 'Show') + ' Agent Chat beside code  ' + kbd('mod+l')"
            @click="toggleCodeChat"
          >
            <Icon name="chat" :size="14" />
            <span>Chat</span>
          </button>
        </div>

        <div v-if="tab" class="crumbs">
          <span class="crumb-path truncate">
            <template v-for="(c, i) in crumbs" :key="i">
              <span v-if="i" class="crumb-sep">/</span>
              <button v-if="i < crumbs.length - 1" class="crumb" @click="(sideOpen || toggleSide(), tree?.showPath(crumbs.slice(0, i + 1).join('/')))">{{ c }}</button>
              <span v-else class="crumb last">{{ c }}</span>
            </template>
          </span>
          <span class="grow"></span>
          <template v-if="tab.kind === 'text' && !tab.error">
            <button
              type="button"
              class="btn sm quiet ctx-btn"
              :class="{ lit: selBar.open }"
              v-tip.bottom="selBar.open ? 'Attach highlighted lines to Agent Chat  ' + kbd('mod+l') : 'Attach this file as context in Agent Chat'"
              @click="sendSelectionToChat({ wholeFileFallback: true })"
            >
              <Icon name="sparkles" :size="13" />
              <span>{{ selBar.open ? 'Add ' + selRangeLabel + ' to Chat' : 'Add to Chat' }}</span>
            </button>
            <!-- Inline Notion Rich / Source mode toggle inside the same .md tab (no extra tabs!) -->
            <div v-if="isMarkdownTab && !tab.compare" class="md-mode-seg" role="group" aria-label="Markdown mode">
              <button type="button" class="md-seg-btn" :class="{ on: mdModePref === 'rich' }" @click="setMdMode('rich')">Rich</button>
              <button type="button" class="md-seg-btn" :class="{ on: mdModePref === 'source' }" @click="setMdMode('source')">Source</button>
            </div>
            <button
              v-if="isDebuggableFile"
              type="button"
              v-tip.bottom="'Debug this file (F5)'"
              class="btn sm quiet"
              @click="startDebug({ id: 'file', name: tab.name, source: 'file', runtime: tab.name.endsWith('.py') ? 'python' : 'node', program: tab.path })"
            >
              <Icon name="bug" :size="13" /> Debug
            </button>
            <button
              type="button"
              v-tip.bottom="'VS Code extensions & LSP plugins'"
              class="icon-btn"
              aria-label="Extensions"
              @click="openRightTab('extensions')"
            >
              <Icon name="blocks" :size="14" />
            </button>
            <button
              v-if="tab.previewable"
              class="btn sm quiet"
              :class="{ on: tab.livePreview }"
              :aria-pressed="!!tab.livePreview"
              @click="((tab.livePreview = !tab.livePreview), tab.livePreview && syncLiveCode())"
            >
              <Icon name="show" :size="14" /> {{ tab.livePreview ? 'Hide preview' : 'Live preview' }}
            </button>
            <button class="btn sm quiet" :class="{ on: tab.compare }" :aria-pressed="tab.compare" @click="tab.compare = !tab.compare"><Icon name="compare" :size="14" /> {{ tab.compare ? 'Back to the editor' : 'Compare with last commit' }}</button>
            <button class="btn sm" :class="{ primary: tab.dirty, busy: tab.saving }" :disabled="!tab.dirty || tab.saving || tab.readonly" @click="save(tab)"><Icon name="disk" :size="14" /> {{ tab.dirty ? 'Save' : 'Saved' }}</button>
          </template>
        </div>

        <div v-if="tab?.stale" class="bar warn" role="alert">
          <Icon name="warn" :size="15" />
          <span class="grow">{{ tab.name }} changed on disk while you were editing it. An agent or another program saved a different version.</span>
          <button class="btn sm" @click="loadDisk(tab)">Load the disk version</button>
          <button class="btn sm" @click="save(tab, true)">Save mine over it</button>
        </div>
        <div v-else-if="tab?.gone" class="bar warn" role="alert">
          <Icon name="warn" :size="15" />
          <span class="grow">{{ tab.name }} is no longer on disk. It was deleted, moved or renamed outside the editor.</span>
          <button class="btn sm" @click="save(tab, true)">Save to bring it back</button>
          <button class="btn sm" @click="closeTab(tab)">Close the tab</button>
        </div>
        <div v-else-if="tab?.readonly && showEditor" class="bar" role="status">
          <Icon name="info" :size="15" />
          <span class="grow">This file isn't UTF-8 text, so it is open read-only. Saving it from here would damage it.</span>
        </div>

        <div ref="stageEl" class="stage" :class="{ split: showEditor && tab?.livePreview && !inNotionMode }">
          <!-- Floating selection pill: send highlighted lines or line references straight to the docked Agent Chat -->
          <div
            v-if="selBar.open && showEditor && !inNotionMode"
            class="sel-pill"
            role="toolbar"
            aria-label="Send highlighted lines to Agent Chat"
            :style="{ left: selBar.x + 'px', top: selBar.y + 'px' }"
            @mousedown.prevent
          >
            <button
              type="button"
              class="sel-act primary"
              v-tip.bottom="'Attach code & line numbers to Agent Chat  ' + kbd('mod+l')"
              @click="sendSelectionToChat({ linesOnly: false })"
            >
              <Icon name="sparkles" :size="12" />
              <span>Add to Chat</span>
              <span class="sel-range num">{{ selRangeLabel }}</span>
            </button>
            <span class="sel-div"></span>
            <button
              type="button"
              class="sel-act"
              v-tip.bottom="'Attach line numbers only (no code block)  ' + kbd('mod+shift+l')"
              @click="sendSelectionToChat({ linesOnly: true })"
            >
              <span>Lines only</span>
            </button>
          </div>

          <!-- Floating VS Code-style Debug toolbar when a debug session is active -->
          <div v-if="isDebugActive" class="dbg-float" role="toolbar" aria-label="Active debugger controls">
            <span class="dot live"></span>
            <span class="small dbg-fl-lbl truncate">{{ dbg.label }}</span>
            <button v-if="dbg.status === 'paused'" type="button" class="btn sm primary" v-tip.bottom="'Continue (F5)'" @click="debugAction('continue')"><Icon name="play" :size="11" /></button>
            <button v-else type="button" class="btn sm" v-tip.bottom="'Pause'" @click="debugAction('pause')">Pause</button>
            <button type="button" class="btn sm quiet" :disabled="dbg.status !== 'paused'" v-tip.bottom="'Step Over (F10)'" @click="debugAction('step_over')">Over</button>
            <button type="button" class="btn sm quiet" :disabled="dbg.status !== 'paused'" v-tip.bottom="'Step Into (F11)'" @click="debugAction('step_into')">Into</button>
            <button type="button" class="btn sm quiet" :disabled="dbg.status !== 'paused'" v-tip.bottom="'Step Out (Shift+F11)'" @click="debugAction('step_out')">Out</button>
            <button type="button" class="btn sm dbg-fl-stop" v-tip.bottom="'Stop (Shift+F5)'" @click="stopDebug"><Icon name="stop" :size="11" /></button>
          </div>

          <NotionMarkdownEditor
            v-if="inNotionMode && tab"
            :key="tab.key"
            :model-value="mdText"
            :project-id="tab.projectId"
            :file-path="tab.path"
            :readonly="tab.readonly"
            class="notion-fill"
            @update:model-value="onNotionUpdate"
            @save="save(tab)"
          />
          <div v-show="showEditor && !tab?.compare && !inNotionMode" ref="host" class="ed"></div>
          <div v-show="showEditor && tab?.compare" ref="diffHost" class="ed"></div>
          <div v-if="showEditor && tab?.livePreview && !inNotionMode" class="live-pane">
            <MediaViewer :kind="tab.mediaKind === 'svg' ? 'svg' : 'html'" :code="liveCode" :name="tab.name" />
          </div>

          <div v-if="loadError" class="blank">
            <Icon name="warn" :size="26" />
            <h2>The editor couldn't load</h2>
            <p class="muted">{{ loadError }}</p>
            <button class="btn" @click="((loadError = ''), boot())"><Icon name="refresh" /> Try again</button>
          </div>
          <div v-else-if="!ready || tab?.loading" class="ed-skel" aria-label="Loading" role="status">
            <span v-for="n in 14" :key="n" class="sk" :style="{ width: 18 + ((n * 53) % 58) + '%', marginLeft: ((n * 7) % 4) * 18 + 'px' }"></span>
          </div>
          <div v-else-if="!tab" class="blank quiet">
            <Icon name="code" :size="30" />
            <h2>No file open</h2>
            <p class="muted">Pick a file on the left. One click previews it, two keep it open.</p>
            <dl class="keys">
              <dt><kbd v-for="k in kbd('mod+p').split(' ')" :key="k">{{ k }}</kbd></dt>
              <dd>Go to file</dd>
              <dt><kbd v-for="k in kbd('mod+s').split(' ')" :key="k">{{ k }}</kbd></dt>
              <dd>Save</dd>
              <dt><kbd>F1</kbd></dt>
              <dd>Every editor command</dd>
            </dl>
          </div>
          <div v-else-if="tab.error" class="blank">
            <Icon name="warn" :size="26" />
            <h2>{{ tab.name }} couldn't be opened</h2>
            <p class="muted">{{ tab.error }}</p>
            <div class="row-btns">
              <button class="btn" @click="reload(tab)"><Icon name="refresh" /> Try again</button>
              <button class="btn quiet" @click="closeTab(tab)">Close the tab</button>
            </div>
          </div>
          <MediaViewer
            v-else-if="isRichMedia(tab)"
            :kind="tab.kind"
            :src="rawUrl(tab)"
            :name="tab.name"
            :size="tab.size"
            class="media-fill"
          />
          <div v-else-if="tab.kind !== 'text'" class="blank">
            <Icon :name="tab.kind === 'binary' ? 'image' : 'file'" :size="26" />
            <h2>{{ tab.kind === 'binary' ? 'This is not a text file' : 'This file is too large for the editor' }}</h2>
            <p class="muted">{{ tab.name }}, {{ sizeText(tab.size) }}. {{ tab.kind === 'binary' ? 'Keystone\'s editor opens text files.' : 'The editor opens files up to 3 MB.' }}</p>
            <button class="btn" @click="reveal(tab.projectId, tab.path)"><Icon name="reveal" /> Show in file explorer</button>
          </div>
        </div>

        <footer class="statusbar small">
          <span v-if="tree?.branch" v-tip="'Current git branch'" class="st"><Icon name="branch" :size="13" /> {{ tree.branch }}</span>
          <span class="grow"></span>
          <template v-if="showEditor && tab">
            <span v-if="tab.readonly" class="st">Read-only</span>
            <button v-tip="'Go to line'" class="st btnish num" @click="gotoLine">Ln {{ status.line }}, Col {{ status.col }}<template v-if="status.sel"> ({{ status.sel }} selected)</template></button>
            <button v-tip="'Indentation and wrapping'" class="st btnish st-opt" aria-haspopup="menu" @click="indentMenu">{{ status.indent }}</button>
            <span v-tip="'Text encoding'" class="st st-opt">UTF-8{{ tab.bom ? ' with BOM' : '' }}</span>
            <button v-tip="'Line endings'" class="st btnish st-opt" aria-haspopup="menu" @click="eolMenu">{{ status.eol }}</button>
            <span class="st">{{ status.lang }}</span>
          </template>
        </footer>
      </section>
    </template>

    <QuickOpen v-if="quick && project" :project-id="project.id" :recent="tabs.map((t) => t.path)" @close="quick = false" @pick="(p) => ((quick = false), open(p))" />
  </div>
</template>

<style scoped>
.code {
  container: code / inline-size;
  display: flex;
  height: 100%;
  min-width: 0;
  overflow: hidden;
  background: var(--page);
}
.code.dragging {
  cursor: col-resize;
  user-select: none;
}
.grow {
  flex: 1;
}
.blank-acts {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  justify-content: center;
}
.side {
  flex: none;
  width: min(var(--code-side-w, 264px), 38cqi);
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  background: var(--page);
  border-right: 1px solid var(--line);
  transition:
    width var(--panel-dur) var(--panel-ease),
    border-right-color var(--panel-dur) var(--panel-ease);
}
.side-closed .side {
  width: 0;
  border-right-color: transparent;
}
.dragging .side {
  transition: none;
}
.side-inner {
  display: flex;
  flex-direction: column;
  width: min(var(--code-side-w, 264px), 38cqi);
  max-width: 100%;
  height: 100%;
  min-width: 0;
  min-height: 0;
  opacity: 1;
  transform: translateX(0);
  transition:
    opacity var(--panel-dur) var(--panel-ease),
    transform var(--panel-dur) var(--panel-ease);
}
.side-closed .side-inner {
  opacity: 0;
  transform: translateX(-10px);
}
.dragging .side-inner {
  transition: none;
}
.proj {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 40px;
  margin: 6px 8px 2px;
  padding: 0 9px;
  border: 0;
  border-radius: var(--r-md);
  background: transparent;
  color: var(--ink);
  font-weight: 650;
  font-size: 14px;
  cursor: pointer;
  text-align: left;
}
.proj .truncate {
  flex: 1;
}
.proj:hover {
  background: var(--hover);
}
.grip {
  flex: none;
  width: 7px;
  margin: 0 -4px 0 -3px;
  cursor: col-resize;
  position: relative;
  z-index: 25;
}
.grip::after {
  content: '';
  position: absolute;
  inset: 0 3px;
  background: var(--line);
  transition: background var(--t-fast);
}
.grip:hover,
.grip:focus-visible,
.dragging .grip {
  background: color-mix(in srgb, var(--accent) 45%, transparent);
  outline: 0;
}
.grip:hover::after,
.grip:focus-visible::after,
.dragging .grip::after {
  background: transparent;
}
.main {
  container: code-main / inline-size;
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  background: var(--surface);
}
.stage.split {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
}
@container code-main (inline-size < 640px) {
  .stage.split {
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr) minmax(0, 1fr);
  }
  .live-pane {
    border-left: 0;
    border-top: 1px solid var(--line);
  }
}
.stage.split .ed {
  position: relative;
  inset: auto;
  min-width: 0;
  min-height: 0;
}
.live-pane {
  border-left: 1px solid var(--line);
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
}
.media-fill,
.notion-fill {
  position: absolute;
  inset: 0;
}
.md-mode-seg {
  display: inline-flex;
  align-items: center;
  padding: 2px;
  border-radius: 6px;
  border: 1px solid var(--line);
  background: var(--page);
  gap: 2px;
}
.md-seg-btn {
  height: 20px;
  padding: 0 8px;
  border: 0;
  border-radius: 4px;
  background: transparent;
  color: var(--ink-2);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
}
.md-seg-btn.on {
  background: var(--accent-wash);
  color: var(--accent-strong);
}
.dbg-float {
  position: absolute;
  top: 8px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 20;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 8px;
  border-radius: 8px;
  border: 1px solid var(--line-strong);
  background: var(--raised);
  box-shadow: var(--shadow);
}
.dbg-fl-lbl {
  max-width: 140px;
  font-weight: 600;
}
.dbg-fl-stop {
  background: var(--danger);
  border-color: var(--danger);
  color: #fff;
}
:deep(.ks-bp-glyph) {
  position: relative;
}
:deep(.ks-bp-glyph::before) {
  content: '';
  position: absolute;
  top: 5px;
  left: 5px;
  width: 10px;
  height: 10px;
  border-radius: 50%;
  background: #e53935;
  box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.35);
}
:deep(.ks-bp-glyph.disabled::before) {
  background: #7e8489;
  opacity: 0.65;
}
:deep(.ks-bp-glyph.cond::before) {
  background: #ff671f;
  box-shadow: 0 0 0 2px rgba(255, 103, 31, 0.35);
}
:deep(.ks-dbg-line) {
  background: rgba(242, 166, 0, 0.22) !important;
  box-shadow: inset 0 1px 0 rgba(242, 166, 0, 0.45), inset 0 -1px 0 rgba(242, 166, 0, 0.45);
}
:deep(.ks-dbg-arrow::before) {
  content: '▶';
  position: absolute;
  top: 1px;
  left: 4px;
  font-size: 11px;
  color: var(--dbg-arrow);
}
/* Better Comments decoration styles (WCAG AA tuned per theme) */
:deep(.ks-bc-alert) {
  color: var(--bc-alert) !important;
  font-weight: 600;
}
:deep(.ks-bc-query) {
  color: var(--bc-query) !important;
}
:deep(.ks-bc-todo) {
  color: var(--bc-todo) !important;
  font-weight: 600;
}
:deep(.ks-bc-star) {
  color: var(--bc-star) !important;
}
:deep(.ks-bc-strike) {
  color: var(--bc-strike) !important;
  text-decoration: line-through;
}
.tabbar {
  flex: none;
  display: flex;
  align-items: center;
  gap: 4px;
  height: 38px;
  padding: 0 8px 0 6px;
  background: var(--page);
  border-bottom: 1px solid var(--line);
}
.chat-toggle {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 9px;
  border-radius: var(--r-sm);
  border: 1px solid var(--line);
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  transition: background var(--t-fast), color var(--t-fast), border-color var(--t-fast);
}
.chat-toggle:hover {
  background: var(--hover);
  color: var(--ink);
}
.chat-toggle.on {
  background: var(--accent-wash);
  border-color: color-mix(in srgb, var(--accent) 42%, var(--line));
  color: var(--accent-strong);
}
.ctx-btn.lit {
  background: var(--accent-wash);
  border-color: color-mix(in srgb, var(--accent) 45%, var(--line));
  color: var(--accent-strong);
}
.sel-pill {
  position: absolute;
  z-index: 24;
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 3px;
  border-radius: 9px;
  border: 1px solid var(--line-strong);
  background: var(--raised);
  box-shadow: var(--shadow);
  animation: sel-pop 120ms cubic-bezier(0.2, 0.9, 0.3, 1);
}
@keyframes sel-pop {
  from {
    opacity: 0;
    transform: translateY(4px) scale(0.97);
  }
  to {
    opacity: 1;
    transform: translateY(0) scale(1);
  }
}
.sel-act {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 9px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  font-weight: 600;
  white-space: nowrap;
  cursor: pointer;
  transition: background var(--t-fast), color var(--t-fast);
}
.sel-act:hover {
  background: var(--hover);
  color: var(--ink);
}
.sel-act.primary {
  background: var(--accent);
  color: var(--on-accent);
}
.sel-act.primary:hover {
  filter: brightness(1.06);
}
.sel-range {
  font-family: var(--mono);
  font-size: 11px;
  opacity: 0.92;
  padding: 1px 5px;
  border-radius: 4px;
  background: color-mix(in srgb, var(--on-accent) 12%, transparent);
}
.sel-div {
  width: 1px;
  height: 16px;
  background: var(--line);
  margin: 0 2px;
}
.strip {
  flex: 1;
  min-width: 0;
  display: flex;
  align-self: stretch;
  overflow-x: auto;
  scrollbar-width: none;
}
.strip::-webkit-scrollbar {
  display: none;
}
.tab {
  position: relative;
  flex: none;
  display: flex;
  align-items: center;
  gap: 6px;
  max-width: 220px;
  padding: 0 6px 0 12px;
  border-right: 1px solid var(--line);
  color: var(--ink-2);
  font-size: 13px;
  cursor: pointer;
  user-select: none;
  outline-offset: -2px;
}
.tab:first-child {
  border-left: 1px solid var(--line);
}
.tab:hover {
  background: var(--hover);
}
.tab.on {
  background: var(--surface);
  color: var(--ink);
  /* the orange wedge marks the file in front and joins the tab to the editor below */
  box-shadow: inset 0 2px 0 var(--accent), 0 1px 0 var(--surface);
}
.tab.preview .tab-name {
  font-style: italic;
}
.tab.gone .tab-name {
  text-decoration: line-through;
  color: var(--bad);
}
.tab.over {
  box-shadow: inset 2px 0 0 var(--accent);
}
.tab-x {
  flex: none;
  width: 20px;
  height: 20px;
  display: grid;
  place-items: center;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink-3);
  cursor: pointer;
}
.tab-x:hover {
  background: var(--selected);
  color: var(--ink);
}
.tab-x .dot-dirty {
  display: none;
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--accent);
}
.tab-x .icon {
  opacity: 0;
}
.tab:hover .tab-x .icon,
.tab.on .tab-x .icon,
.tab-x:focus-visible .icon {
  opacity: 1;
}
/* unsaved: a dot where the close button is, until the pointer reaches the tab */
.tab.dirty .tab-x .dot-dirty {
  display: block;
}
.tab.dirty .tab-x .icon {
  display: none;
}
.tab.dirty:hover .tab-x .dot-dirty {
  display: none;
}
.tab.dirty:hover .tab-x .icon {
  display: block;
  opacity: 1;
}
.spin.sm {
  width: 11px;
  height: 11px;
}
.crumbs {
  flex: none;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px 6px;
  min-height: 34px;
  padding: 4px 8px 4px 12px;
  border-bottom: 1px solid var(--line);
  font-size: 12.5px;
  min-width: 0;
}
.crumb-path {
  flex: 1 1 120px;
  min-width: 0;
  color: var(--ink-3);
}
.crumb {
  border: 0;
  background: transparent;
  padding: 2px 3px;
  border-radius: 4px;
  color: var(--ink-3);
  font: inherit;
  cursor: pointer;
}
.crumb:hover {
  background: var(--hover);
  color: var(--ink);
}
.crumb.last {
  color: var(--ink);
  font-weight: 600;
  cursor: default;
}
.crumb.last:hover {
  background: transparent;
}
.crumb-sep {
  margin: 0 1px;
  opacity: 0.6;
}
.btn.quiet.on {
  background: var(--selected);
}
.bar {
  flex: none;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  padding: 7px 10px 7px 14px;
  border-bottom: 1px solid var(--line);
  background: var(--sunken);
  font-size: 13px;
}
.bar.warn {
  background: var(--warn-wash);
  color: var(--ink);
}
.bar.warn > .icon {
  color: var(--warn);
}
.stage {
  position: relative;
  flex: 1;
  min-height: 0;
}
.ed {
  position: absolute;
  inset: 0;
}
.ed-skel {
  position: absolute;
  inset: 0;
  display: grid;
  align-content: start;
  gap: 12px;
  padding: 18px 22px 18px 64px;
  background: var(--surface);
}
.ed-skel .sk {
  height: 9px;
  border-radius: 5px;
  background: linear-gradient(90deg, var(--sk-a), var(--sk-b), var(--sk-a));
  background-size: 200% 100%;
  animation: ed-sk 1.2s linear infinite;
}
@keyframes ed-sk {
  to {
    background-position: -200% 0;
  }
}
.blank {
  position: absolute;
  inset: 0;
  display: grid;
  place-content: center;
  justify-items: center;
  gap: 8px;
  padding: 24px;
  text-align: center;
  background: var(--surface);
}
.code > .blank {
  position: static;
  flex: 1;
  background: var(--page);
}
.blank > .icon {
  color: var(--ink-3);
  margin-bottom: 4px;
}
.blank h2 {
  font-size: 17px;
}
.blank p {
  max-width: 46ch;
}
.blank .btn {
  margin-top: 8px;
}
.row-btns {
  display: flex;
  gap: 8px;
}
.keys {
  display: grid;
  grid-template-columns: auto auto;
  gap: 7px 12px;
  margin: 12px 0 0;
  text-align: left;
  font-size: 13px;
  color: var(--ink-2);
}
.keys dt {
  display: flex;
  gap: 3px;
  justify-content: flex-end;
}
.keys dd {
  margin: 0;
}
.statusbar {
  flex: none;
  display: flex;
  align-items: center;
  gap: 2px;
  height: 26px;
  padding: 0 8px;
  border-top: 1px solid var(--line);
  background: var(--page);
  color: var(--ink-2);
  font-size: 12px;
  overflow: hidden;
  min-width: 0;
}
@container code (inline-size < 460px) {
  .side {
    width: min(var(--code-side-w, 264px), 156px);
  }
  .side-closed .side {
    width: 0;
  }
  .side-inner {
    width: min(var(--code-side-w, 264px), 156px);
  }
}
@container code-main (inline-size < 480px) {
  .st-opt {
    display: none;
  }
  .chat-toggle span {
    display: none;
  }
  .chat-toggle {
    padding: 0 7px;
  }
}
.st {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 20px;
  padding: 0 7px;
  border-radius: 4px;
  white-space: nowrap;
}
.st.btnish {
  border: 0;
  background: transparent;
  color: inherit;
  font: inherit;
  cursor: pointer;
}
.st.btnish:hover {
  background: var(--hover);
  color: var(--ink);
}
@media (prefers-reduced-motion: reduce) {
  .ed-skel .sk {
    animation: none;
  }
}
</style>
