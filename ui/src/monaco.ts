// Monaco (the editor inside VS Code), configured with proper VS Code grammars for Vue SFCs,
// Svelte, Astro, TOML, PostCSS/Tailwind, Prisma, Dotenv, plus rich Dark+/Light+ syntax colours.
import * as monaco from 'monaco-editor'
import EditorWorker from 'monaco-editor/editor/editor.worker?worker'
import JsonWorker from 'monaco-editor/language/json/json.worker?worker'
import CssWorker from 'monaco-editor/language/css/css.worker?worker'
import HtmlWorker from 'monaco-editor/language/html/html.worker?worker'
import TsWorker from 'monaco-editor/language/typescript/ts.worker?worker'

;(self as any).MonacoEnvironment = {
  getWorker(_: unknown, label: string) {
    if (label === 'json') return new JsonWorker()
    if (label === 'css' || label === 'scss' || label === 'less' || label === 'postcss') return new CssWorker()
    if (label === 'html' || label === 'handlebars' || label === 'razor' || label === 'vue' || label === 'svelte' || label === 'astro') return new HtmlWorker()
    if (label === 'typescript' || label === 'javascript') return new TsWorker()
    return new EditorWorker()
  },
}

// Configure TypeScript/JavaScript workers with modern ESNext + JSX + module support.
const ts = (monaco as any).typescript ?? (monaco.languages as any).typescript
for (const d of [ts?.typescriptDefaults, ts?.javascriptDefaults]) {
  d?.setDiagnosticsOptions({ noSemanticValidation: true, noSyntaxValidation: false })
  d?.setCompilerOptions({
    ...d.getCompilerOptions(),
    target: 99 /* ESNext */,
    module: 99 /* ESNext */,
    moduleResolution: 2 /* NodeJs */,
    allowJs: true,
    allowNonTsExtensions: true,
    esModuleInterop: true,
    jsx: 4 /* react-jsx */,
  })
}

// ------------------------------------------------------------------ custom VS Code-grade Monarch grammars
let customRegistered = false
function registerCustomLanguages() {
  if (customRegistered) return
  customRegistered = true

  // 1) Vue Single-File Components (.vue): proper <template> directives & {{ mustache }},
  //    embedded TypeScript/JavaScript inside <script [setup] [lang="ts"]>, and CSS/SCSS inside <style>.
  monaco.languages.register({ id: 'vue', extensions: ['.vue'], aliases: ['Vue', 'vue'], mimetypes: ['text/x-vue'] })
  monaco.languages.setLanguageConfiguration('vue', {
    comments: { blockComment: ['<!--', '-->'] },
    brackets: [
      ['<!--', '-->'],
      ['<', '>'],
      ['{', '}'],
      ['(', ')'],
      ['[', ']'],
    ],
    autoClosingPairs: [
      { open: '{', close: '}' },
      { open: '[', close: ']' },
      { open: '(', close: ')' },
      { open: '"', close: '"' },
      { open: "'", close: "'" },
      { open: '`', close: '`' },
      { open: '<!--', close: '-->', notIn: ['comment', 'string'] },
    ],
    surroundingPairs: [
      { open: '"', close: '"' },
      { open: "'", close: "'" },
      { open: '{', close: '}' },
      { open: '[', close: ']' },
      { open: '(', close: ')' },
      { open: '<', close: '>' },
    ],
  })
  monaco.languages.setMonarchTokensProvider('vue', {
    defaultToken: '',
    tokenPostfix: '.vue',
    ignoreCase: false,
    tokenizer: {
      root: [
        [/<!--/, 'comment', '@comment'],
        // <script ... lang="ts|tsx"> -> embedded TypeScript
        [/(<)(script)(?=\s[^>]*lang\s*=\s*["']tsx?["'])/, ['delimiter', { token: 'tag', next: '@scriptTsTag' }]],
        // <script ...> -> embedded JavaScript
        [/(<)(script)(?=[\s>])/, ['delimiter', { token: 'tag', next: '@scriptJsTag' }]],
        // <style ... lang="scss|sass|less"> -> embedded SCSS
        [/(<)(style)(?=\s[^>]*lang\s*=\s*["'](scss|sass|less)["'])/, ['delimiter', { token: 'tag', next: '@styleScssTag' }]],
        // <style ...> -> embedded CSS
        [/(<)(style)(?=[\s>])/, ['delimiter', { token: 'tag', next: '@styleCssTag' }]],
        // Mustache interpolation {{ expr }}
        [/\{\{/, { token: 'delimiter.bracket', next: '@mustache' }],
        // Opening / closing tags (PascalCase Vue components get emerald type.identifier)
        [/(<\/)([A-Z][\w:-]*)/, ['delimiter', { token: 'type.identifier', next: '@tag' }]],
        [/(<\/)([a-z][\w:-]*)/, ['delimiter', { token: 'tag', next: '@tag' }]],
        [/(<)([A-Z][\w:-]*)/, ['delimiter', { token: 'type.identifier', next: '@tag' }]],
        [/(<)([a-z][\w:-]*)/, ['delimiter', { token: 'tag', next: '@tag' }]],
        [/[^<{]+/, ''],
      ],
      comment: [
        [/-->/, 'comment', '@pop'],
        [/[^-]+/, 'comment'],
        [/./, 'comment'],
      ],
      mustache: [
        [/\}\}/, { token: 'delimiter.bracket', next: '@pop' }],
        [/\b(true|false|null|undefined|typeof|in|of|new|return)\b/, 'keyword'],
        [/'([^'\\]|\\.)*'/, 'string'],
        [/"([^"\\]|\\.)*"/, 'string'],
        [/\d+(\.\d+)?/, 'number'],
        [/[A-Za-z_$][\w$]*/, 'variable'],
        [/[+\-*/%=!<>&|?:.,()[\]]+/, 'operator'],
        [/\s+/, ''],
      ],
      tag: [
        [/\/?>/, 'delimiter', '@pop'],
        // Vue directives: v-if, v-for, v-model, v-on, v-bind, :prop, @event, #slot
        [/(v-[\w-]+|[:@#][\w.-]+)(\s*)(=)/, ['keyword', '', 'delimiter']],
        [/v-[\w-]+|[:@#][\w.-]+/, 'keyword'],
        [/([\w-]+)(\s*)(=)/, ['attribute.name', '', 'delimiter']],
        [/[\w-]+/, 'attribute.name'],
        [/"([^"\\]|\\.)*"/, 'attribute.value'],
        [/'([^'\\]|\\.)*'/, 'attribute.value'],
        [/\s+/, ''],
      ],
      scriptTsTag: [
        [/>/, { token: 'delimiter', next: '@scriptTsBody', nextEmbedded: 'text/typescript' }],
        [/[\w-]+/, 'attribute.name'],
        [/=/, 'delimiter'],
        [/"[^"]*"|'[^']*'/, 'attribute.value'],
        [/\s+/, ''],
      ],
      scriptTsBody: [
        [/<\/script\s*>/, { token: '@rematch', next: '@pop', nextEmbedded: '@pop' }],
        [/[^<]+/, ''],
      ],
      scriptJsTag: [
        [/>/, { token: 'delimiter', next: '@scriptJsBody', nextEmbedded: 'text/javascript' }],
        [/[\w-]+/, 'attribute.name'],
        [/=/, 'delimiter'],
        [/"[^"]*"|'[^']*'/, 'attribute.value'],
        [/\s+/, ''],
      ],
      scriptJsBody: [
        [/<\/script\s*>/, { token: '@rematch', next: '@pop', nextEmbedded: '@pop' }],
        [/[^<]+/, ''],
      ],
      styleScssTag: [
        [/>/, { token: 'delimiter', next: '@styleScssBody', nextEmbedded: 'text/x-scss' }],
        [/[\w-]+/, 'attribute.name'],
        [/=/, 'delimiter'],
        [/"[^"]*"|'[^']*'/, 'attribute.value'],
        [/\s+/, ''],
      ],
      styleScssBody: [
        [/<\/style\s*>/, { token: '@rematch', next: '@pop', nextEmbedded: '@pop' }],
        [/[^<]+/, ''],
      ],
      styleCssTag: [
        [/>/, { token: 'delimiter', next: '@styleCssBody', nextEmbedded: 'text/css' }],
        [/[\w-]+/, 'attribute.name'],
        [/=/, 'delimiter'],
        [/"[^"]*"|'[^']*'/, 'attribute.value'],
        [/\s+/, ''],
      ],
      styleCssBody: [
        [/<\/style\s*>/, { token: '@rematch', next: '@pop', nextEmbedded: '@pop' }],
        [/[^<]+/, ''],
      ],
    },
  })

  // 2) Svelte & Astro reuse SFC structure cleanly
  for (const id of ['svelte', 'astro']) {
    monaco.languages.register({ id, extensions: ['.' + id], aliases: [id[0].toUpperCase() + id.slice(1), id] })
    monaco.languages.setMonarchTokensProvider(id, {
      defaultToken: '',
      tokenizer: {
        root: [
          [/^---$/, { token: 'delimiter', next: '@frontmatter', nextEmbedded: 'text/typescript' }],
          [/<!--/, 'comment', '@comment'],
          [/(<)(script)(?=\s[^>]*lang\s*=\s*["']ts["'])/, ['delimiter', { token: 'tag', next: '@scriptTsTag' }]],
          [/(<)(script)(?=[\s>])/, ['delimiter', { token: 'tag', next: '@scriptJsTag' }]],
          [/(<)(style)(?=[\s>])/, ['delimiter', { token: 'tag', next: '@styleCssTag' }]],
          [/\{[#/ :@]?/, 'delimiter.bracket'],
          [/\}/, 'delimiter.bracket'],
          [/(<\/?)([A-Z][\w:-]*)/, ['delimiter', { token: 'type.identifier', next: '@tag' }]],
          [/(<\/?)([a-z][\w:-]*)/, ['delimiter', { token: 'tag', next: '@tag' }]],
        ],
        frontmatter: [
          [/^---$/, { token: '@rematch', next: '@pop', nextEmbedded: '@pop' }],
        ],
        comment: [
          [/-->/, 'comment', '@pop'],
          [/./, 'comment'],
        ],
        tag: [
          [/\/?>/, 'delimiter', '@pop'],
          [/[\w:-]+/, 'attribute.name'],
          [/=/, 'delimiter'],
          [/"[^"]*"|'[^']*'/, 'attribute.value'],
          [/\s+/, ''],
        ],
        scriptTsTag: [
          [/>/, { token: 'delimiter', next: '@scriptTsBody', nextEmbedded: 'text/typescript' }],
          [/[\w-]+/, 'attribute.name'],
          [/=/, 'delimiter'],
          [/"[^"]*"|'[^']*'/, 'attribute.value'],
        ],
        scriptTsBody: [[/<\/script\s*>/, { token: '@rematch', next: '@pop', nextEmbedded: '@pop' }]],
        scriptJsTag: [
          [/>/, { token: 'delimiter', next: '@scriptJsBody', nextEmbedded: 'text/javascript' }],
          [/[\w-]+/, 'attribute.name'],
          [/=/, 'delimiter'],
          [/"[^"]*"|'[^']*'/, 'attribute.value'],
        ],
        scriptJsBody: [[/<\/script\s*>/, { token: '@rematch', next: '@pop', nextEmbedded: '@pop' }]],
        styleCssTag: [
          [/>/, { token: 'delimiter', next: '@styleCssBody', nextEmbedded: 'text/css' }],
          [/[\w-]+/, 'attribute.name'],
          [/=/, 'delimiter'],
          [/"[^"]*"|'[^']*'/, 'attribute.value'],
        ],
        styleCssBody: [[/<\/style\s*>/, { token: '@rematch', next: '@pop', nextEmbedded: '@pop' }]],
      },
    })
  }

  // 3) TOML (.toml, Cargo.toml, pyproject.toml)
  monaco.languages.register({ id: 'toml', extensions: ['.toml'], aliases: ['TOML', 'toml'] })
  monaco.languages.setLanguageConfiguration('toml', {
    comments: { lineComment: '#' },
    brackets: [
      ['{', '}'],
      ['[', ']'],
    ],
    autoClosingPairs: [
      { open: '{', close: '}' },
      { open: '[', close: ']' },
      { open: '"', close: '"' },
      { open: "'", close: "'" },
    ],
  })
  monaco.languages.setMonarchTokensProvider('toml', {
    tokenizer: {
      root: [
        [/#.*$/, 'comment'],
        [/^\s*\[\[[^\]]+\]\]/, 'type.identifier'],
        [/^\s*\[[^\]]+\]/, 'type.identifier'],
        [/"""/, 'string', '@mlString'],
        [/"([^"\\]|\\.)*"/, 'string'],
        [/'[^']*'/, 'string'],
        [/\b(true|false)\b/, 'keyword'],
        [/\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?)?\b/, 'number'],
        [/[+-]?(?:0x[\da-fA-F_]+|0o[0-7_]+|0b[01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d[\d_]*)?)/, 'number'],
        [/([A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*)(\s*)(=)/, ['attribute.name', '', 'delimiter']],
        [/[{}[\],.=]/, 'delimiter'],
      ],
      mlString: [
        [/"""/, 'string', '@pop'],
        [/[^"]+/, 'string'],
        [/./, 'string'],
      ],
    },
  })

  // 4) Dotenv (.env, .env.local, .env.production)
  monaco.languages.register({ id: 'dotenv', aliases: ['Dotenv', 'env'] })
  monaco.languages.setMonarchTokensProvider('dotenv', {
    tokenizer: {
      root: [
        [/^\s*#.*$/, 'comment'],
        [/^(\s*)(export\s+)([A-Za-z_][\w.-]*)(\s*)(=)/, ['', 'keyword', 'variable', '', 'delimiter']],
        [/^(\s*)([A-Za-z_][\w.-]*)(\s*)(=)/, ['', 'variable', '', 'delimiter']],
        [/"([^"\\]|\\.)*"/, 'string'],
        [/'[^']*'/, 'string'],
        [/\$\{[^}]+\}/, 'variable'],
        [/\b(true|false)\b/i, 'keyword'],
        [/\b\d+\b/, 'number'],
      ],
    },
  })

  // 5) Prisma (.prisma)
  monaco.languages.register({ id: 'prisma', extensions: ['.prisma'], aliases: ['Prisma', 'prisma'] })
  monaco.languages.setMonarchTokensProvider('prisma', {
    tokenizer: {
      root: [
        [/\/\/.*$/, 'comment'],
        [/\b(model|enum|type|datasource|generator|view)\b/, 'keyword'],
        [/\b(String|Int|BigInt|Float|Decimal|Boolean|DateTime|Json|Bytes)\b/, 'type'],
        [/@@?[\w.]+/, 'annotation'],
        [/"([^"\\]|\\.)*"/, 'string'],
        [/\b\d+\b/, 'number'],
        [/[{}()[\]=?,]/, 'delimiter'],
      ],
    },
  })
}
registerCustomLanguages()

// File types mapped to exact Monaco language IDs.
const ALIAS: Record<string, string> = {
  vue: 'vue',
  svelte: 'svelte',
  astro: 'astro',
  toml: 'toml',
  prisma: 'prisma',
  postcss: 'scss',
  pcss: 'scss',
  env: 'dotenv',
  conf: 'ini',
  cfg: 'ini',
  properties: 'ini',
  editorconfig: 'ini',
  gitignore: 'ini',
  jsonc: 'json',
  json5: 'json',
  webmanifest: 'json',
  lock: 'toml',
  mdx: 'markdown',
  md: 'markdown',
  zsh: 'shell',
  fish: 'shell',
  bash: 'shell',
  sh: 'shell',
  ps1: 'powershell',
  psm1: 'powershell',
  csproj: 'xml',
  svg: 'xml',
  plist: 'xml',
  tf: 'hcl',
  mjs: 'javascript',
  cjs: 'javascript',
  jsx: 'javascript',
  mts: 'typescript',
  cts: 'typescript',
  tsx: 'typescript',
}
const BY_NAME: Record<string, string> = {
  dockerfile: 'dockerfile',
  makefile: 'shell',
  'cargo.toml': 'toml',
  'cargo.lock': 'toml',
  'pyproject.toml': 'toml',
  '.gitignore': 'ini',
  '.dockerignore': 'ini',
  '.npmrc': 'ini',
  '.env': 'dotenv',
}

/** The Monaco language id for a file, or undefined to let Monaco decide from the name. */
export function languageFor(path: string): string | undefined {
  const name = path.split('/').pop()!.toLowerCase()
  const known = new Set(monaco.languages.getLanguages().map((l) => l.id))
  const pick =
    BY_NAME[name] ||
    (name.startsWith('.env') ? 'dotenv' : '') ||
    (name.startsWith('dockerfile.') ? 'dockerfile' : '') ||
    ALIAS[name.includes('.') ? name.split('.').pop()! : '']
  if (!pick) return undefined
  return known.has(pick) ? pick : 'plaintext'
}

/** Keystone editor theme with full VS Code Dark+ / Light+ semantic syntax palette. */
export function applyEditorTheme(dark: boolean) {
  monaco.editor.defineTheme(
    'keystone',
    dark
      ? {
          base: 'vs-dark',
          inherit: true,
          rules: [
            { token: 'comment', foreground: '6a9955', fontStyle: 'italic' },
            { token: 'keyword', foreground: 'c586c0' },
            { token: 'keyword.control', foreground: 'c586c0' },
            { token: 'storage', foreground: '569cd6' },
            { token: 'string', foreground: 'ce9178' },
            { token: 'string.escape', foreground: 'd7ba7d' },
            { token: 'number', foreground: 'b5cea8' },
            { token: 'regexp', foreground: 'd16969' },
            { token: 'type', foreground: '4ec9b0' },
            { token: 'type.identifier', foreground: '4ec9b0' },
            { token: 'identifier.function', foreground: 'dcdcaa' },
            { token: 'function', foreground: 'dcdcaa' },
            { token: 'variable', foreground: '9cdcfe' },
            { token: 'tag', foreground: '569cd6' },
            { token: 'attribute.name', foreground: '9cdcfe' },
            { token: 'attribute.value', foreground: 'ce9178' },
            { token: 'delimiter', foreground: '808080' },
            { token: 'delimiter.bracket', foreground: 'ffd700' },
            { token: 'operator', foreground: 'd4d4d4' },
            { token: 'annotation', foreground: 'dcdcaa' },
            { token: 'constant', foreground: '4fc1ff' },
          ],
          colors: {
            'editor.background': '#1f2223',
            'editor.foreground': '#e6e4dc',
            'editorLineNumber.foreground': '#5f666b',
            'editorLineNumber.activeForeground': '#e9e6dc',
            'editor.lineHighlightBackground': '#262a2c',
            'editor.lineHighlightBorder': '#2b2f31',
            'editor.selectionBackground': '#ff671f48',
            'editor.inactiveSelectionBackground': '#ff671f24',
            'editor.selectionHighlightBackground': '#ff671f20',
            'editor.findMatchBackground': '#ff671f80',
            'editor.findMatchHighlightBackground': '#ff671f33',
            'editorCursor.foreground': '#ff7a3a',
            'editorIndentGuide.background1': '#2b2f31',
            'editorIndentGuide.activeBackground1': '#4a5055',
            'editorWidget.background': '#151718',
            'editorWidget.border': '#34383b',
            'editorSuggestWidget.background': '#151718',
            'editorSuggestWidget.border': '#34383b',
            'editorSuggestWidget.selectedBackground': '#2a2e30',
            'editorHoverWidget.background': '#151718',
            'editorHoverWidget.border': '#34383b',
            'editorStickyScroll.background': '#1f2223',
            'editorGutter.background': '#1f2223',
            'minimap.background': '#1f2223',
            'scrollbarSlider.background': '#f3f1ea1f',
            'scrollbarSlider.hoverBackground': '#f3f1ea33',
            'scrollbarSlider.activeBackground': '#f3f1ea4d',
            'input.background': '#111314',
            'input.border': '#34383b',
            focusBorder: '#ff671f',
            'menu.background': '#151718',
            'menu.foreground': '#e9e6dc',
            'menu.selectionBackground': '#2a2e30',
            'menu.selectionForeground': '#ffffff',
            'menu.border': '#34383b',
            'diffEditor.insertedTextBackground': '#2ea04333',
            'diffEditor.removedTextBackground': '#f8514933',
          },
        }
      : {
          base: 'vs',
          inherit: true,
          rules: [
            { token: 'comment', foreground: '5e6659', fontStyle: 'italic' },
            { token: 'keyword', foreground: '8c2d8f' },
            { token: 'string', foreground: '9a3412' },
            { token: 'number', foreground: '0f6e52' },
            { token: 'type', foreground: '0e647a' },
            { token: 'type.identifier', foreground: '0e647a' },
            { token: 'identifier.function', foreground: '7c4d12' },
            { token: 'function', foreground: '7c4d12' },
            { token: 'variable', foreground: '1e3a5f' },
            { token: 'tag', foreground: '8b2c2c' },
            { token: 'attribute.name', foreground: 'a62c2b' },
            { token: 'attribute.value', foreground: '1d4ed8' },
            { token: 'delimiter', foreground: '5f6468' },
            { token: 'delimiter.bracket', foreground: '7c4d12' },
            { token: 'operator', foreground: '3b4045' },
            { token: 'annotation', foreground: '7c4d12' },
            { token: 'constant', foreground: '0f5ea8' },
          ],
          colors: {
            'editor.background': '#fcfbf8',
            'editor.foreground': '#1c1f21',
            'editorLineNumber.foreground': '#726e63',
            'editorLineNumber.activeForeground': '#1c1f21',
            'editor.lineHighlightBackground': '#f2efe7',
            'editor.lineHighlightBorder': '#e7e3d8',
            'editor.selectionBackground': '#ff671f33',
            'editor.inactiveSelectionBackground': '#ff671f1c',
            'editor.selectionHighlightBackground': '#ff671f1a',
            'editor.findMatchBackground': '#ff671f66',
            'editor.findMatchHighlightBackground': '#ff671f28',
            'editorCursor.foreground': '#b83a05',
            'editorIndentGuide.background1': '#e3dfd3',
            'editorIndentGuide.activeBackground1': '#c4bfb0',
            'editorOverviewRuler.border': '#ddd9cd',
            'editorWidget.background': '#ffffff',
            'editorWidget.border': '#d4cfc1',
            'editorSuggestWidget.background': '#ffffff',
            'editorSuggestWidget.border': '#d4cfc1',
            'editorSuggestWidget.selectedBackground': '#e8e4da',
            'editorSuggestWidget.focusHighlightForeground': '#b83a05',
            'editorHoverWidget.background': '#ffffff',
            'editorHoverWidget.border': '#d4cfc1',
            'editorStickyScroll.background': '#fcfbf8',
            'editorGutter.background': '#fcfbf8',
            'minimap.background': '#fcfbf8',
            'scrollbarSlider.background': '#1c1f211c',
            'scrollbarSlider.hoverBackground': '#1c1f2130',
            'scrollbarSlider.activeBackground': '#1c1f2148',
            'input.background': '#ffffff',
            'input.border': '#c4bfb0',
            focusBorder: '#ff671f',
            'menu.background': '#ffffff',
            'menu.foreground': '#1c1f21',
            'menu.selectionBackground': '#e8e4da',
            'menu.selectionForeground': '#1c1f21',
            'menu.border': '#d4cfc1',
            'list.hoverBackground': '#f1eee6',
            'diffEditor.insertedTextBackground': '#0f7b2a24',
            'diffEditor.removedTextBackground': '#b8292824',
            'diffEditor.insertedLineBackground': '#0f7b2a12',
            'diffEditor.removedLineBackground': '#b8292812',
          },
        },
  )
  monaco.editor.setTheme('keystone')
}

export { monaco }
