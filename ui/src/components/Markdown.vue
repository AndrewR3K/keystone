<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { marked } from 'marked'
import DOMPurify from 'dompurify'
import katex from 'katex'
import 'katex/dist/katex.min.css'
import { api } from '../api'
import { inDesktopShell } from '../store'
import { copyText, isDarkTheme } from '../ui'
import { navigateBrowser } from '../browserBridge'
import Icon from './Icon.vue'
import ChartBlock from './ChartBlock.vue'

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
  kind: 'md' | 'html' | 'svg' | 'mermaid' | 'chart'
  key: string
  content: string
  title?: string
  streaming?: boolean
}

function parseFenceTitle(meta: string): string {
  const m = (meta || '').match(/\btitle\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s]+))/i)
  return (m?.[1] ?? m?.[2] ?? m?.[3] ?? '').trim()
}

function normalizeFenceKind(raw: string): 'html' | 'svg' | 'mermaid' | 'chart' {
  const l = raw.toLowerCase()
  if (l === 'chart' || l === 'json-chart') return 'chart'
  if (l === 'svg') return 'svg'
  if (l === 'mermaid') return 'mermaid'
  return 'html'
}

// Split out fenced html/widget/svg/mermaid/chart blocks so they render as rich interactive cards
// (including streaming-safe unclosed trailing fences) while prose keeps full GFM + math + media.
const blocks = computed<Block[]>(() => {
  const src = props.text || ''
  const re = /```(html|htm|widget|svg|mermaid|json-chart|chart)(?:[ \t]+([^\r\n]*))?\r?\n([\s\S]*?)```/gi
  const out: Block[] = []
  let last = 0
  let idx = 0
  let m: RegExpExecArray | null
  while ((m = re.exec(src)) !== null) {
    if (m.index > last) {
      out.push({ kind: 'md', key: `md-${idx++}`, content: src.slice(last, m.index) })
    }
    const kind = normalizeFenceKind(m[1])
    out.push({ kind, key: `${kind}-${idx++}`, content: m[3], title: parseFenceTitle(m[2] || '') })
    last = re.lastIndex
  }
  const tail = src.slice(last)
  // Handle an unclosed rich fence cleanly while the agent is still streaming output.
  const openRe = /```(html|htm|widget|svg|mermaid|json-chart|chart)(?:[ \t]+([^\r\n]*))?\r?\n([\s\S]*)$/i
  const om = openRe.exec(tail)
  if (om) {
    const before = tail.slice(0, om.index)
    if (before.trim()) out.push({ kind: 'md', key: `md-${idx++}`, content: before })
    const kind = normalizeFenceKind(om[1])
    out.push({ kind, key: `${kind}-${idx++}`, content: om[3], title: parseFenceTitle(om[2] || ''), streaming: true })
  } else if (tail.length || !out.length) {
    out.push({ kind: 'md', key: `md-${idx++}`, content: tail })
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
    ADD_TAGS: [
      'video', 'audio', 'source', 'figure', 'figcaption', 'mark', 'details', 'summary',
      'kbd', 'abbr', 'sub', 'sup', 'progress', 'meter', 'dl', 'dt', 'dd',
      'section', 'article', 'header', 'footer', 'small', 'time', 'samp', 'var', 'ins', 'del', 's', 'u',
      'caption', 'colgroup', 'col', 'thead', 'tbody', 'tfoot', 'tr', 'th', 'td',
      'math', 'semantics', 'mrow', 'mi', 'mo', 'mn', 'msup', 'msub', 'mfrac', 'msqrt', 'annotation',
    ],
    FORBID_TAGS: ['style', 'form', 'button', 'iframe', 'script', 'object', 'embed'],
    FORBID_ATTR: ['onerror', 'onclick', 'onload', 'onmouseover', 'style'],
    ADD_ATTR: [
      'target', 'controls', 'loading', 'preload', 'width', 'height', 'src', 'alt', 'class', 'open',
      'aria-hidden', 'xmlns', 'encoding', 'type', 'checked', 'disabled',
      'title', 'value', 'min', 'max', 'low', 'high', 'optimum', 'datetime', 'colspan', 'rowspan', 'align',
    ],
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

// Per-block view state (preview vs code), expanded height toggle, and validated auto-height map.
const modes = reactive<Record<string, 'preview' | 'code'>>({})
const tall = reactive<Record<string, boolean>>({})
const frameHeights = reactive<Record<string, number>>({})
const frameEls = new Map<string, HTMLIFrameElement>()
const frameNonce = Math.random().toString(36).slice(2, 10)
const frameIdOf = (key: string) => `ks-${frameNonce}-${key}`

function setFrameRef(key: string, el: unknown) {
  if (el instanceof HTMLIFrameElement) frameEls.set(key, el)
  else frameEls.delete(key)
}

function onFrameMsg(ev: MessageEvent) {
  const d = ev.data
  if (!d || d.type !== 'ks-resize' || typeof d.id !== 'string') return
  const h = Number(d.height)
  if (!Number.isFinite(h) || h < 20) return
  for (const [key, el] of frameEls.entries()) {
    if (frameIdOf(key) === d.id && ev.source === el.contentWindow) {
      frameHeights[key] = Math.round(Math.max(80, Math.min(1400, h + 2)))
      return
    }
  }
}

function modeOf(key: string) {
  return modes[key] || 'preview'
}

// Inject strict CSP (no external scripts/fetch exfiltration), Keystone theme tokens, and auto-resize observer.
function buildSandboxedDoc(raw: string, key: string, kind: 'html' | 'svg'): string {
  const dark = isDarkTheme.value
  const bg = dark ? '#16181a' : '#fcfbf8'
  const surf = dark ? '#1d2023' : '#ffffff'
  const sunk = dark ? '#111315' : '#f2efe8'
  const ink = dark ? '#ece9e0' : '#1c1f21'
  const muted = dark ? '#a6a49c' : '#5f6468'
  const line = dark ? '#2f3439' : '#ddd8cc'
  const fid = JSON.stringify(frameIdOf(key))
  const csp = `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline' https:; img-src data: https:; font-src data: https:; connect-src 'none';">`
  const baseStyle = `<style>:root{color-scheme:${dark ? 'dark' : 'light'};--bg:${bg};--surface:${surf};--sunken:${sunk};--ink:${ink};--muted:${muted};--line:${line};--accent:#ff671f;--good:#2ea043;--warn:#e3b341;--bad:#f85149}*{box-sizing:border-box}html,body{margin:0;padding:0;background:var(--bg);color:var(--ink);font:13.5px/1.5 ui-sans-serif,-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif}${kind === 'svg' ? 'body{min-height:120px;padding:12px;display:grid;place-items:center}svg{max-width:100%;height:auto}' : 'body{padding:14px}'}</style>`
  const resizeScript = `<script>(function(){var id=${fid};function send(){var h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);if(h>0)parent.postMessage({type:'ks-resize',id:id,height:h},'*')}if(window.ResizeObserver){new ResizeObserver(send).observe(document.documentElement)}window.addEventListener('load',send);setTimeout(send,60);setTimeout(send,240);})()<` + `/script>`
  const trimmed = (raw || '').trim()
  if (kind === 'html' && /<html[\s>]/i.test(trimmed)) {
    const withHead = /<head[\s>]/i.test(trimmed)
      ? trimmed.replace(/<head[^>]*>/i, (m) => `${m}${csp}${baseStyle}`)
      : trimmed.replace(/<html[^>]*>/i, (m) => `${m}<head>${csp}${baseStyle}</head>`)
    return /<\/body>/i.test(withHead) ? withHead.replace(/<\/body>/i, `${resizeScript}</body>`) : withHead + resizeScript
  }
  return `<!doctype html><html><head><meta charset="utf-8">${csp}${baseStyle}</head><body>${raw}${resizeScript}</body></html>`
}

function downloadArtifact(b: Block) {
  const ext = b.kind === 'svg' ? 'svg' : 'html'
  const mime = b.kind === 'svg' ? 'image/svg+xml' : 'text/html'
  const slug = (b.title || `keystone-${b.kind}`).toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || `keystone-${b.kind}`
  const blob = new Blob([b.content], { type: mime + ';charset=utf-8' })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = `${slug}.${ext}`
  document.body.appendChild(a)
  a.click()
  a.remove()
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}

// Lazy Mermaid rendering (only downloads chunk when a mermaid block appears)
const mermaidSvg = reactive<Record<string, string>>({})
const mermaidErr = reactive<Record<string, string>>({})
let mermaidReady = false
let mermaidSeq = 0

async function renderMermaids() {
  const targets = blocks.value.filter((b) => b.kind === 'mermaid' && !b.streaming)
  if (!targets.length) return
  const dark = isDarkTheme.value
  try {
    const mod = await import('mermaid')
    const mermaid = mod.default
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: 'strict',
      theme: dark ? 'dark' : 'neutral',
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
  () => [props.text, isDarkTheme.value],
  () => {
    if (blocks.value.some((b) => b.kind === 'mermaid' && !b.streaming)) nextTick(renderMermaids)
  },
  { immediate: true },
)
onMounted(() => {
  window.addEventListener('message', onFrameMsg)
  if (!mermaidReady && blocks.value.some((b) => b.kind === 'mermaid' && !b.streaming)) renderMermaids()
})
onBeforeUnmount(() => {
  window.removeEventListener('message', onFrameMsg)
  frameEls.clear()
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

      <ChartBlock v-else-if="b.kind === 'chart'" :raw="b.content" :title="b.title" :streaming="b.streaming" />

      <div v-else-if="b.kind === 'html' || b.kind === 'svg'" class="art panel">
        <header class="art-bar small">
          <span class="chip accent">{{ b.kind.toUpperCase() }} preview</span>
          <strong v-if="b.title" class="art-title truncate">{{ b.title }}</strong>
          <span class="grow"></span>
          <button class="btn sm quiet" :class="{ on: modeOf(b.key) === 'preview' }" @click="modes[b.key] = 'preview'">Preview</button>
          <button class="btn sm quiet" :class="{ on: modeOf(b.key) === 'code' }" @click="modes[b.key] = 'code'">Code</button>
          <button v-if="modeOf(b.key) === 'preview' && !b.streaming" v-tip="'Toggle tall preview'" class="icon-btn" aria-label="Toggle height" @click="tall[b.key] = !tall[b.key]">
            <Icon name="maximize" :size="13" />
          </button>
          <button v-if="!b.streaming" v-tip="'Download .' + b.kind" class="icon-btn" :aria-label="'Download ' + b.kind" @click="downloadArtifact(b)">
            <Icon name="download" :size="13" />
          </button>
          <button v-tip="'Copy source'" class="icon-btn" aria-label="Copy source" @click="copyText(b.content, 'Source copied')">
            <Icon name="copy" :size="13" />
          </button>
        </header>
        <div v-if="b.streaming && modeOf(b.key) === 'preview'" class="art-stream small faint">
          <span class="spin sm"></span> Building {{ b.kind.toUpperCase() }} preview…
        </div>
        <iframe
          v-else-if="modeOf(b.key) === 'preview'"
          :ref="(el) => setFrameRef(b.key, el)"
          sandbox="allow-scripts"
          referrerpolicy="no-referrer"
          :srcdoc="buildSandboxedDoc(b.content, b.key, b.kind)"
          class="art-frame"
          :class="{ tall: tall[b.key] }"
          :style="!tall[b.key] && frameHeights[b.key] ? { height: frameHeights[b.key] + 'px' } : undefined"
          :title="b.title || b.kind + ' preview'"
        ></iframe>
        <pre v-else class="art-code mono"><code>{{ b.content }}</code></pre>
      </div>

      <div v-else-if="b.kind === 'mermaid'" class="art panel">
        <header class="art-bar small">
          <span class="chip">Mermaid diagram</span>
          <strong v-if="b.title" class="art-title truncate">{{ b.title }}</strong>
          <span class="grow"></span>
          <button class="btn sm quiet" :class="{ on: modeOf(b.key) === 'preview' }" @click="modes[b.key] = 'preview'">Diagram</button>
          <button class="btn sm quiet" :class="{ on: modeOf(b.key) === 'code' }" @click="modes[b.key] = 'code'">Source</button>
          <button v-tip="'Copy diagram source'" class="icon-btn" aria-label="Copy source" @click="copyText(b.content, 'Mermaid copied')">
            <Icon name="copy" :size="13" />
          </button>
        </header>
        <div v-if="b.streaming && modeOf(b.key) === 'preview'" class="art-stream small faint">
          <span class="spin sm"></span> Building diagram…
        </div>
        <div v-else-if="modeOf(b.key) === 'preview'" class="art-mermaid">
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
.art-title {
  font-size: 12.5px;
  color: var(--ink);
}
.art-stream {
  padding: 18px 16px;
  display: flex;
  align-items: center;
  gap: 8px;
  background: var(--surface);
}
.art-frame {
  display: block;
  width: 100%;
  height: 280px;
  border: 0;
  background: var(--surface);
  transition: height var(--t-med) var(--ease-out);
}
.art-frame.tall {
  height: 620px;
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
  box-shadow: var(--shadow-lg);
}
.lightbox:modal {
  overscroll-behavior: contain;
}
.lightbox::backdrop {
  background: var(--scrim);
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
  border-left-color: var(--important);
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
.md :deep(kbd) {
  display: inline-block;
  padding: 1px 5px;
  font: 600 11px/1.3 var(--mono, ui-monospace, monospace);
  border: 1px solid var(--line-strong);
  border-bottom-width: 2px;
  border-radius: 4px;
  background: var(--sunken);
  color: var(--ink);
}
.md :deep(progress) {
  width: 180px;
  max-width: 100%;
  height: 8px;
  accent-color: var(--accent);
  vertical-align: middle;
}
.md :deep(meter) {
  width: 140px;
  max-width: 100%;
  vertical-align: middle;
}
.md :deep(dl) {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 4px 14px;
  margin: 0.8em 0;
}
.md :deep(dt) {
  font-weight: 600;
  color: var(--ink);
}
.md :deep(dd) {
  margin: 0;
  color: var(--ink-2);
}
</style>
