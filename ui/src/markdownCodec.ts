// Lossless bidirectional Markdown <-> Tiptap/ProseMirror codec for Notion-style inline .md editing.
import { marked } from 'marked'
import DOMPurify from 'dompurify'

marked.setOptions({ gfm: true, breaks: false })

export function resolveDocImageUrl(raw: string, projectId?: string): string {
  const s = (raw || '').trim()
  if (!s) return ''
  if (/^(https?:\/\/|\/api\/|data:image\/)/i.test(s)) return s
  if (!projectId) return s
  const clean = s.replace(/^\.?\//, '').replace(/\\/g, '/')
  if (clean.includes('..') || /^[a-z]:/i.test(clean)) return s
  return `/api/fs/raw?project=${encodeURIComponent(projectId)}&path=${encodeURIComponent(clean)}`
}

export function unresolveDocImageUrl(src: string): string {
  const m = (src || '').match(/^\/api\/fs\/raw\?[^#]*path=([^&]+)/)
  if (m) {
    try {
      return decodeURIComponent(m[1])
    } catch {
      return src
    }
  }
  return src
}

/** Convert standard GFM Markdown (with task lists, tables, highlights, callouts, math) to Tiptap HTML. */
export function markdownToTiptapHtml(md: string, projectId?: string): string {
  if (!md.trim()) return '<p></p>'

  // Convert display $$...$$ blocks into fenced ```math blocks so they survive round-trip cleanly.
  let src = md.replace(/\r\n/g, '\n')
  src = src.replace(/(^|\n)\$\$\n([\s\S]*?)\n\$\$(?=\n|$)/g, (_, pre, body) => `${pre}\`\`\`math\n${body}\n\`\`\``)
  // Support ==highlighted text==
  src = src.replace(/==([^=\n]+)==/g, '<mark>$1</mark>')

  const rawHtml = marked.parse(src, { async: false }) as string
  const clean = DOMPurify.sanitize(rawHtml, {
    ADD_TAGS: ['mark', 'input'],
    ADD_ATTR: ['type', 'checked', 'disabled', 'class', 'data-type', 'data-checked', 'colspan', 'rowspan'],
  })

  const doc = new DOMParser().parseFromString(clean, 'text/html')

  // Convert GFM checkbox lists (`<li><input type="checkbox"> ...</li>`) into Tiptap TaskList/TaskItem DOM.
  for (const ul of Array.from(doc.querySelectorAll('ul'))) {
    const items = Array.from(ul.children).filter((c) => c.tagName === 'LI')
    const hasTask = items.some((li) => li.querySelector(':scope > input[type="checkbox"], :scope > p > input[type="checkbox"]'))
    if (!hasTask) continue
    ul.setAttribute('data-type', 'taskList')
    for (const li of items) {
      const cb = li.querySelector(':scope > input[type="checkbox"], :scope > p > input[type="checkbox"]') as HTMLInputElement | null
      const checked = !!cb?.hasAttribute('checked')
      cb?.remove()
      li.setAttribute('data-type', 'taskItem')
      li.setAttribute('data-checked', checked ? 'true' : 'false')
    }
  }

  // Resolve relative image URLs so images inside the repo render inline right inside the doc.
  for (const img of Array.from(doc.querySelectorAll('img'))) {
    const rawSrc = img.getAttribute('src') || ''
    const resolved = resolveDocImageUrl(rawSrc, projectId)
    if (resolved) img.setAttribute('src', resolved)
  }

  return doc.body.innerHTML || '<p></p>'
}

// ------------------------------------------------------------------ ProseMirror JSON -> clean GFM Markdown
function escapeMdText(text: string): string {
  return text.replace(/\u00a0/g, ' ')
}

function serializeInline(nodes: any[] = []): string {
  let out = ''
  for (const n of nodes) {
    if (n.type === 'text') {
      let s = escapeMdText(n.text || '')
      const marks: any[] = n.marks || []
      const hasCode = marks.some((m) => m.type === 'code')
      if (hasCode) {
        const ticks = s.includes('`') ? '``' : '`'
        s = `${ticks}${s}${ticks}`
      }
      for (const m of marks) {
        if (m.type === 'bold') s = `**${s}**`
        else if (m.type === 'italic') s = `*${s}*`
        else if (m.type === 'strike') s = `~~${s}~~`
        else if (m.type === 'highlight') s = `==${s}==`
        else if (m.type === 'link') {
          const href = m.attrs?.href || ''
          if (href) s = `[${s}](${href})`
        }
      }
      out += s
    } else if (n.type === 'hardBreak') {
      out += '  \n'
    } else if (n.type === 'image') {
      const alt = n.attrs?.alt || ''
      const src = unresolveDocImageUrl(n.attrs?.src || '')
      out += `![${alt}](${src})`
    }
  }
  return out
}

function serializeTable(node: any): string {
  const rows: any[] = node.content || []
  if (!rows.length) return ''
  const matrix: string[][] = rows.map((r) =>
    (r.content || []).map((cell: any) =>
      (cell.content || [])
        .map((p: any) => serializeInline(p.content))
        .join(' ')
        .replace(/\|/g, '\\|')
        .replace(/\n/g, ' ')
        .trim(),
    ),
  )
  const cols = Math.max(1, ...matrix.map((r) => r.length))
  const pad = (r: string[]) => Array.from({ length: cols }, (_, i) => r[i] || '')
  const head = pad(matrix[0])
  const lines = [
    `| ${head.join(' | ')} |`,
    `| ${head.map(() => '---').join(' | ')} |`,
    ...matrix.slice(1).map((r) => `| ${pad(r).join(' | ')} |`),
  ]
  return lines.join('\n')
}

function serializeBlock(node: any, indent = ''): string {
  switch (node.type) {
    case 'paragraph':
      return serializeInline(node.content)
    case 'heading': {
      const lvl = Math.min(6, Math.max(1, Number(node.attrs?.level) || 1))
      return `${'#'.repeat(lvl)} ${serializeInline(node.content)}`
    }
    case 'horizontalRule':
      return '---'
    case 'image': {
      const alt = node.attrs?.alt || ''
      const src = unresolveDocImageUrl(node.attrs?.src || '')
      return `![${alt}](${src})`
    }
    case 'codeBlock': {
      const lang = (node.attrs?.language || '').trim()
      const text = (node.content || []).map((c: any) => c.text || '').join('')
      if (lang === 'math') {
        return `$$\n${text}\n$$`
      }
      const fence = text.includes('```') ? '````' : '```'
      return `${fence}${lang}\n${text}\n${fence}`
    }
    case 'blockquote': {
      const inner = (node.content || []).map((c: any) => serializeBlock(c)).join('\n\n')
      return inner
        .split('\n')
        .map((line: string) => (line.trim() ? `> ${line}` : '>'))
        .join('\n')
    }
    case 'bulletList': {
      return (node.content || [])
        .map((li: any) => serializeListItem(li, `${indent}- `, `${indent}  `))
        .join('\n')
    }
    case 'orderedList': {
      const start = Number(node.attrs?.start) || 1
      return (node.content || [])
        .map((li: any, idx: number) => serializeListItem(li, `${indent}${start + idx}. `, `${indent}   `))
        .join('\n')
    }
    case 'taskList': {
      return (node.content || [])
        .map((li: any) => {
          const mark = li.attrs?.checked ? '[x]' : '[ ]'
          return serializeListItem(li, `${indent}- ${mark} `, `${indent}  `)
        })
        .join('\n')
    }
    case 'table':
      return serializeTable(node)
    default:
      if (node.content) return (node.content || []).map((c: any) => serializeBlock(c, indent)).join('\n\n')
      return ''
  }
}

function serializeListItem(li: any, firstPrefix: string, contIndent: string): string {
  const children: any[] = li.content || []
  if (!children.length) return firstPrefix.trimEnd()
  const parts: string[] = []
  children.forEach((child, idx) => {
    if (child.type === 'bulletList' || child.type === 'orderedList' || child.type === 'taskList') {
      parts.push(serializeBlock(child, contIndent))
    } else {
      const text = serializeBlock(child, contIndent)
      if (idx === 0) parts.push(`${firstPrefix}${text}`)
      else parts.push(`${contIndent}${text}`)
    }
  })
  return parts.join('\n')
}

export function tiptapJsonToMarkdown(doc: any): string {
  if (!doc || !Array.isArray(doc.content)) return ''
  const blocks = doc.content.map((n: any) => serializeBlock(n))
  return blocks.join('\n\n').replace(/\n{3,}/g, '\n\n') + '\n'
}
