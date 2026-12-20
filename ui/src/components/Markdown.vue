<script setup lang="ts">
import { computed, nextTick, onMounted, reactive, ref, watch } from 'vue'
import { marked } from 'marked'
import DOMPurify from 'dompurify'
import katex from 'katex'
import 'katex/dist/katex.min.css'
import { api } from '../api'
import { inDesktopShell } from '../store'
import { copyText, theme } from '../ui'
import { navigateBrowser } from '../browserBridge'
import Icon from './Icon.vue'

const props = defineProps<{ text: string; projectId?: string }>()

marked.setOptions({ gfm: true, breaks: false })

const MEDIA_VIDEO_RE = /\.(mp4|webm|mov|m4v|ogv)(?:[?#].*)?$/i
const MEDIA_AUDIO_RE = /\.(mp3|wav|ogg|oga|flac|m4a|aac)(?:[?#].*)?$/i
const MEDIA_PDF_RE = /\.pdf(?:[?#].*)?$/i
const MEDIA_IMAGE_RE = /\.(png|jpe?g|gif|webp|avif|bmp|ico|svg)(?:[?#].*)?$/i

function resolveMediaUrl(raw: string, projectId?: string): string {
  const src = (raw || '').trim()
  if (!src) return ''
  if (/^(https?:\/\/|\/api\/|data:image\/)/i.test(src)) return src
  if (!projectId) return ''
  const clean = src.replace(/^\.?\//, '').replace(/\\/g, '/')
  if (clean.includes('..') || /^[a-z]:/i.test(clean)) return ''
  return `/api/fs/raw?project=${encodeURIComponent(projectId)}&path=${encodeURIComponent(clean)}`
}

interface Block {
  kind: 'md' | 'html' | 'svg' | 'mermaid'
  key: string
  content: string
}

// Split out fenced html/svg/mermaid blocks so they render as interactive preview cards
// while surrounding markdown keeps full GFM rendering + inline media.
const blocks = computed<Block[]>(() => {
  const src = props.text || ''
  const re = /```(html|svg|mermaid)\s*\r?\n([\s\S]*?)```/gi
  const out: Block[] = []
  let last = 0
  let idx = 0
  let m: RegExpExecArray | null
  while ((m = re.exec(src)) !== null) {
    if (m.index > last) {
      out.push({ kind: 'md', key: `md-${idx++}`, content: src.slice(last, m.index) })
    }
    const lang = m[1].toLowerCase() as 'html' | 'svg' | 'mermaid'
    out.push({ kind: lang, key: `${lang}-${idx++}`, content: m[2] })
    last = re.lastIndex
  }
  if (last < src.length || !out.length) {
    out.push({ kind: 'md', key: `md-${idx++}`, content: src.slice(last) })
  }
  return out
})

function renderMarkdown(rawMd: string): string {
  // Preserve KaTeX math blocks ($$...$$) and inline math ($...$) before marked runs.
  const mathSlots: string[] = []
  let preprocessed = rawMd.replace(/\$\$([\s\S]+?)\$\$/g, (_, expr) => {
    const idx = mathSlots.length
    try {
      mathSlots.push(`<div class="md-math-block">${katex.renderToString(expr.trim(), { displayMode: true, throwOnError: false })}</div>`)
    } catch {
      mathSlots.push(`<pre>${expr}</pre>`)
    }
    return `\n\n@@KSMATH${idx}@@\n\n`
  })
  preprocessed = preprocessed.replace(/(^|[^\w$\\])\$([^\s$][^$\n]*?[^\s$]|[^\s$])\$(?!\d)/g, (full, pre, expr) => {
    if (expr.includes('`')) return full
    const idx = mathSlots.length
    try {
      mathSlots.push(`<span class="md-math-inline">${katex.renderToString(expr.trim(), { displayMode: false, throwOnError: false })}</span>`)
    } catch {
      return full
    }
    return `${pre}@@KSMATH${idx}@@`
  })

  // Support ==highlight== syntax
  preprocessed = preprocessed.replace(/==([^=\n]+)==/g, '<mark>$1</mark>')

  // Rewrite ![alt](video.mp4) / ![alt](clip.mp3) / ![alt](doc.pdf) to safe media containers before parsing.
  preprocessed = preprocessed.replace(/!\[([^\]]*)\]\(([^)\s]+)\)/g, (full, alt, rawUrl) => {
    const url = resolveMediaUrl(rawUrl, props.projectId)
    if (!url) return full
    const safeAlt = String(alt || '').replace(/"/g, '&quot;')
    if (MEDIA_VIDEO_RE.test(rawUrl)) {
      return `\n<figure class="md-media"><video controls loading="lazy" preload="metadata" width="640" height="360" src="${url}"></video>${safeAlt ? `<figcaption>${safeAlt}</figcaption>` : ''}</figure>\n`
    }
    if (MEDIA_AUDIO_RE.test(rawUrl)) {
      return `\n<figure class="md-media"><audio controls loading="lazy" preload="metadata" src="${url}"></audio>${safeAlt ? `<figcaption>${safeAlt}</figcaption>` : ''}</figure>\n`
    }
    if (MEDIA_PDF_RE.test(rawUrl)) {
      return `\n<figure class="md-media"><a class="md-pdf-link" href="${url}" target="_blank" rel="noopener noreferrer">${safeAlt || rawUrl}</a></figure>\n`
    }
    if (MEDIA_IMAGE_RE.test(rawUrl) || /^(\/api\/|https?:\/\/|data:image\/)/i.test(url)) {
      return `\n<figure class="md-media"><img class="md-img" loading="lazy" src="${url}" alt="${safeAlt}" />${safeAlt ? `<figcaption>${safeAlt}</figcaption>` : ''}</figure>\n`
    }
    return full
  })

  const raw = marked.parse(preprocessed, { async: false }) as string
  const withMath = raw.replace(/@@KSMATH(\d+)@@/g, (_, n) => mathSlots[Number(n)] || '')
  const clean = DOMPurify.sanitize(withMath, {
    ADD_TAGS: ['video', 'audio', 'source', 'figure', 'figcaption', 'mark', 'details', 'summary', 'math', 'semantics', 'mrow', 'mi', 'mo', 'mn', 'msup', 'msub', 'mfrac', 'msqrt', 'annotation'],
    FORBID_TAGS: ['style', 'form', 'button', 'iframe', 'script', 'object', 'embed'],
    FORBID_ATTR: ['onerror', 'onclick', 'onload'],
    ADD_ATTR: ['target', 'controls', 'loading', 'preload', 'width', 'height', 'src', 'alt', 'class', 'open', 'aria-hidden', 'xmlns', 'encoding', 'type', 'checked', 'disabled'],
  })

  // Validate every link and media URL after sanitization so local paths resolve safely and
  // unsafe schemes (javascript:, file:) are stripped.
  const doc = new DOMParser().parseFromString(clean, 'text/html')

  // Style GitHub / Notion callout blockquotes (`> [!NOTE]`, `[!TIP]`, `[!IMPORTANT]`, `[!WARNING]`, `[!CAUTION]`)
  for (const bq of Array.from(doc.querySelectorAll('blockquote'))) {
    const firstP = bq.querySelector('p')
    const txt = firstP?.innerHTML || ''
    const cm = txt.match(/^\s*\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:<br\s*\/?>|\s+)/i)
    if (cm && firstP) {
      const kind = cm[1].toLowerCase()
      bq.classList.add('md-callout', `md-callout-${kind}`)
      firstP.innerHTML = `<strong class="md-callout-title">${cm[1].toUpperCase()}</strong>` + txt.slice(cm[0].length)
    }
  }
  for (const a of Array.from(doc.querySelectorAll('a'))) {
    const href = a.getAttribute('href') || ''
    if (/^(https?:\/\/|\/api\/)/i.test(href)) {
      a.setAttribute('target', '_blank')
      a.setAttribute('rel', 'noopener noreferrer')
    } else {
      a.removeAttribute('href')
    }
  }
  for (const media of Array.from(doc.querySelectorAll('img, video, audio, source'))) {
    const resolved = resolveMediaUrl(media.getAttribute('src') || '', props.projectId)
    if (resolved) {
      media.setAttribute('src', resolved)
      if (media.tagName === 'IMG') {
        media.classList.add('md-img')
        media.setAttribute('loading', 'lazy')
      }
    } else {
      media.remove()
    }
  }
  return doc.body.innerHTML.replace(/<pre>/g, '<pre><button type="button" class="code-copy">Copy</button>')
}

// Per-block view state (preview vs code) and expanded height toggle
const modes = reactive<Record<string, 'preview' | 'code'>>({})
const tall = reactive<Record<string, boolean>>({})
function modeOf(key: string) {
  return modes[key] || 'preview'
}
function svgToHtml(svg: string) {
  return `<!doctype html><html><head><meta charset="utf-8"><style>html,body{margin:0;min-height:100vh;display:grid;place-items:center;background:#111316;color:#e8eaed}svg{max-width:100%;height:auto}</style></head><body>${svg}</body></html>`
}

// Lazy Mermaid rendering (only downloads chunk when a mermaid block appears)
const mermaidSvg = reactive<Record<string, string>>({})
const mermaidErr = reactive<Record<string, string>>({})
let mermaidReady = false
let mermaidSeq = 0

async function renderMermaids() {
  const targets = blocks.value.filter((b) => b.kind === 'mermaid')
  if (!targets.length) return
  const dark = theme.value === 'dark' || (theme.value === 'system' && window.matchMedia('(prefers-color-scheme: dark)').matches)
  try {
    const mod = await import('mermaid')
    const mermaid = mod.default
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: 'strict',
      theme: dark ? 'dark' : 'default',
    })
    mermaidReady = true
    for (const b of targets) {
      try {
        const id = `ks-mmd-${++mermaidSeq}`
        const { svg } = await mermaid.render(id, b.content)
        mermaidSvg[b.key] = DOMPurify.sanitize(svg, { USE_PROFILES: { svg: true, svgFilters: true } })
        delete mermaidErr[b.key]
      } catch (e: any) {
        mermaidErr[b.key] = e?.message || 'Could not render diagram'
      }
    }
  } catch (e: any) {
    for (const b of targets) mermaidErr[b.key] = e?.message || 'Mermaid failed to load'
  }
}

watch(
  () => [props.text, theme.value],
  () => {
    if (blocks.value.some((b) => b.kind === 'mermaid')) nextTick(renderMermaids)
  },
  { immediate: true },
)
onMounted(() => {
  if (!mermaidReady && blocks.value.some((b) => b.kind === 'mermaid')) renderMermaids()
})

// Native <dialog> lightbox (showModal + closedby="any" per Modern Web Guidance)
const dlg = ref<HTMLDialogElement | null>(null)
const lightboxSrc = ref('')
const lightboxAlt = ref('')

function openLightbox(src: string, alt = '') {
  lightboxSrc.value = src
  lightboxAlt.value = alt
  nextTick(() => {
    if (dlg.value && !dlg.value.open) dlg.value.showModal()
  })
}
function closeLightbox() {
  if (dlg.value?.open) dlg.value.close()
}

function onClick(e: MouseEvent) {
  const copy = (e.target as HTMLElement).closest('.code-copy') as HTMLElement | null
  if (copy) {
    const code = copy.parentElement?.querySelector('code')?.textContent || ''
    copyText(code.replace(/\n$/, ''), '')
    copy.textContent = 'Copied'
    window.setTimeout(() => copy.isConnected && (copy.textContent = 'Copy'), 1400)
    return
  }
  const img = (e.target as HTMLElement).closest('img.md-img') as HTMLImageElement | null
  if (img && img.src) {
    openLightbox(img.src, img.alt || '')
    return
  }
  const a = (e.target as HTMLElement).closest('a[href]') as HTMLAnchorElement | null
  if (!a) return
  if (a.getAttribute('href')?.startsWith('/api/')) return
  if (!/^https?:\/\//i.test(a.href)) return
  e.preventDefault()
  // Shift/Ctrl/Meta+Click opens in the external system browser; normal click opens side-by-side in Keystone's in-app browser.
  if ((e.shiftKey || e.ctrlKey || e.metaKey) && inDesktopShell) {
    api.post('open', { url: a.href }).catch(() => {})
  } else {
    void navigateBrowser(a.href, { dock: true })
  }
}
</script>

<template>
  <div class="md-wrap" @click="onClick">
    <template v-for="b in blocks" :key="b.key">
      <div v-if="b.kind === 'md' && b.content.trim()" class="md" v-html="renderMarkdown(b.content)"></div>

      <div v-else-if="b.kind === 'html' || b.kind === 'svg'" class="art panel">
        <header class="art-bar small">
          <span class="chip accent">{{ b.kind.toUpperCase() }} preview</span>
          <span class="grow"></span>
          <button class="btn sm quiet" :class="{ on: modeOf(b.key) === 'preview' }" @click="modes[b.key] = 'preview'">Preview</button>
          <button class="btn sm quiet" :class="{ on: modeOf(b.key) === 'code' }" @click="modes[b.key] = 'code'">Code</button>
          <button v-if="modeOf(b.key) === 'preview'" v-tip="'Toggle tall preview'" class="icon-btn" aria-label="Toggle height" @click="tall[b.key] = !tall[b.key]">
            <Icon name="maximize" :size="13" />
          </button>
          <button v-tip="'Copy source'" class="icon-btn" aria-label="Copy source" @click="copyText(b.content, 'Source copied')">
            <Icon name="copy" :size="13" />
          </button>
        </header>
        <iframe
          v-if="modeOf(b.key) === 'preview'"
          sandbox="allow-scripts"
          referrerpolicy="no-referrer"
          :srcdoc="b.kind === 'svg' ? svgToHtml(b.content) : b.content"
          class="art-frame"
          :class="{ tall: tall[b.key] }"
          :title="b.kind + ' preview'"
        ></iframe>
        <pre v-else class="art-code mono"><code>{{ b.content }}</code></pre>
      </div>

      <div v-else-if="b.kind === 'mermaid'" class="art panel">
        <header class="art-bar small">
          <span class="chip">Mermaid diagram</span>
          <span class="grow"></span>
          <button class="btn sm quiet" :class="{ on: modeOf(b.key) === 'preview' }" @click="modes[b.key] = 'preview'">Diagram</button>
          <button class="btn sm quiet" :class="{ on: modeOf(b.key) === 'code' }" @click="modes[b.key] = 'code'">Source</button>
          <button v-tip="'Copy diagram source'" class="icon-btn" aria-label="Copy source" @click="copyText(b.content, 'Mermaid copied')">
            <Icon name="copy" :size="13" />
          </button>
        </header>
        <div v-if="modeOf(b.key) === 'preview'" class="art-mermaid">
          <div v-if="mermaidSvg[b.key]" class="mmd-svg" v-html="mermaidSvg[b.key]"></div>
          <p v-else-if="mermaidErr[b.key]" class="small muted">{{ mermaidErr[b.key] }}</p>
          <p v-else class="small faint">Rendering diagram…</p>
        </div>
        <pre v-else class="art-code mono"><code>{{ b.content }}</code></pre>
      </div>
    </template>

    <dialog ref="dlg" class="lightbox" closedby="any" :aria-label="lightboxAlt || 'Image preview'" @close="lightboxSrc = ''">
      <div class="lb-head small">
        <span class="truncate">{{ lightboxAlt || 'Image preview' }}</span>
        <button type="button" class="icon-btn" aria-label="Close preview" autofocus @click="closeLightbox"><Icon name="x" :size="16" /></button>
      </div>
      <div class="lb-body">
        <img v-if="lightboxSrc" :src="lightboxSrc" :alt="lightboxAlt" />
      </div>
    </dialog>
  </div>
</template>

<style scoped>
.md-wrap {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.grow {
  flex: 1;
}
.art {
  overflow: hidden;
  border-radius: var(--r-md);
}
.art-bar {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 6px 8px;
  border-bottom: 1px solid var(--line);
  background: var(--sunken);
}
.art-bar .btn.on {
  background: var(--selected);
  color: var(--ink);
}
.art-frame {
  display: block;
  width: 100%;
  height: 320px;
  border: 0;
  background: #ffffff;
  transition: height var(--t-med) var(--ease-out);
}
.art-frame.tall {
  height: 560px;
}
.art-code {
  margin: 0;
  padding: 12px 14px;
  max-height: 360px;
  overflow: auto;
  font-size: 12.5px;
  line-height: 1.5;
  background: var(--surface);
}
.art-mermaid {
  padding: 14px;
  overflow: auto;
  background: var(--surface);
  display: grid;
  place-items: center;
}
.mmd-svg :deep(svg) {
  max-width: 100%;
  height: auto;
}
.md :deep(figure.md-media) {
  margin: 10px 0;
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.md :deep(figure.md-media figcaption) {
  font-size: 12px;
  color: var(--ink-3);
}
.md :deep(img.md-img) {
  max-width: min(100%, 680px);
  max-height: 440px;
  object-fit: contain;
  border-radius: var(--r-md);
  border: 1px solid var(--line);
  cursor: zoom-in;
  background: var(--sunken);
}
.md :deep(video) {
  max-width: min(100%, 680px);
  height: auto;
  border-radius: var(--r-md);
  border: 1px solid var(--line);
  background: #000;
}
.md :deep(audio) {
  max-width: 100%;
  width: 420px;
}
.lightbox {
  padding: 0;
  border: 1px solid var(--line-strong);
  border-radius: var(--r-lg);
  background: var(--surface);
  color: var(--ink);
  max-width: 92vw;
  max-height: 90vh;
  box-shadow: var(--shadow-lg, 0 24px 64px rgba(0, 0, 0, 0.45));
}
.lightbox:modal {
  overscroll-behavior: contain;
}
.lightbox::backdrop {
  background: rgba(8, 10, 14, 0.72);
  overflow: hidden;
  overscroll-behavior: contain;
}
.lightbox[open] {
  display: flex;
  flex-direction: column;
}
.lb-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 8px 10px 8px 14px;
  border-bottom: 1px solid var(--line);
}
.lb-body {
  padding: 14px;
  overflow: auto;
  display: grid;
  place-items: center;
}
.lb-body img {
  max-width: 86vw;
  max-height: 78vh;
  object-fit: contain;
  border-radius: var(--r-sm);
}
.md :deep(.md-callout) {
  margin: 0.9em 0;
  padding: 10px 14px;
  border-radius: var(--r-md);
  border: 1px solid var(--line);
  border-left-width: 3px;
  background: var(--page);
}
.md :deep(.md-callout-title) {
  display: block;
  margin-bottom: 4px;
  font-size: 11px;
  letter-spacing: 0.05em;
}
.md :deep(.md-callout-note) {
  border-left-color: var(--series-1);
}
.md :deep(.md-callout-tip) {
  border-left-color: var(--good);
}
.md :deep(.md-callout-important) {
  border-left-color: #a074c4;
}
.md :deep(.md-callout-warning) {
  border-left-color: var(--warn);
}
.md :deep(.md-callout-caution) {
  border-left-color: var(--bad);
}
.md :deep(.md-math-block) {
  margin: 1em 0;
  padding: 10px 14px;
  overflow-x: auto;
  text-align: center;
}
.md :deep(mark) {
  background: color-mix(in srgb, #f5b700 35%, transparent);
  color: inherit;
  padding: 0 3px;
  border-radius: 3px;
}
.md :deep(details) {
  margin: 0.8em 0;
  padding: 8px 12px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--page);
}
.md :deep(details > summary) {
  cursor: pointer;
  font-weight: 600;
}
</style>
