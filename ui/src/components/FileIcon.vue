<script setup lang="ts">
// VS Code Seti-style file symbols for the explorer, editor tabs, quick open, and changes list.
import { computed } from 'vue'

const props = defineProps<{ name: string; size?: number }>()

type IconKind =
  | 'vue'
  | 'nuxt'
  | 'vite'
  | 'tailwind'
  | 'postcss'
  | 'js'
  | 'ts'
  | 'react'
  | 'css'
  | 'scss'
  | 'html'
  | 'md'
  | 'info'
  | 'json'
  | 'yarn'
  | 'lock'
  | 'git'
  | 'license'
  | 'image'
  | 'svg'
  | 'video'
  | 'audio'
  | 'pdf'
  | 'rust'
  | 'python'
  | 'go'
  | 'c'
  | 'cpp'
  | 'csharp'
  | 'java'
  | 'ruby'
  | 'php'
  | 'lua'
  | 'shell'
  | 'sql'
  | 'prisma'
  | 'graphql'
  | 'docker'
  | 'yaml'
  | 'toml'
  | 'env'
  | 'xml'
  | 'svelte'
  | 'astro'
  | 'text'
  | 'default'

const kind = computed<IconKind>(() => {
  const n = (props.name || '').toLowerCase()
  const ext = n.includes('.') ? n.split('.').pop()! : ''

  // Exact filename matches first (just like VS Code Seti)
  if (/^readme(\.[a-z0-9]+)?$/.test(n)) return 'info'
  if (/^(license|licence|copying)(\.[a-z0-9]+)?$/.test(n)) return 'license'
  if (n === 'yarn.lock' || n === '.yarnrc' || n === '.yarnrc.yml') return 'yarn'
  if (n === 'package-lock.json' || n === 'pnpm-lock.yaml' || n === 'cargo.lock' || n === 'bun.lock' || n === 'bun.lockb' || ext === 'lock') return 'lock'
  if (n.startsWith('vite.config.') || n.startsWith('vitest.config.')) return 'vite'
  if (n.startsWith('nuxt.config.') || n === '.nuxtignore' || n === '.nuxtrc') return 'nuxt'
  if (n.startsWith('tailwind.config.')) return 'tailwind'
  if (n.startsWith('postcss.config.') || ext === 'postcss' || ext === 'pcss') return 'postcss'
  if (n === 'dockerfile' || n.startsWith('dockerfile.') || n === '.dockerignore' || n === 'docker-compose.yml' || n === 'docker-compose.yaml' || n === 'compose.yml' || n === 'compose.yaml') return 'docker'
  if (n === '.gitignore' || n === '.gitattributes' || n === '.gitmodules' || n === '.gitkeep') return 'git'
  if (n === '.env' || n.startsWith('.env.')) return 'env'
  if (n === 'cargo.toml') return 'rust'

  switch (ext) {
    case 'vue':
      return 'vue'
    case 'svelte':
      return 'svelte'
    case 'astro':
      return 'astro'
    case 'js':
    case 'mjs':
    case 'cjs':
      return 'js'
    case 'ts':
    case 'mts':
    case 'cts':
      return 'ts'
    case 'jsx':
    case 'tsx':
      return 'react'
    case 'css':
      return 'css'
    case 'scss':
    case 'sass':
    case 'less':
    case 'styl':
      return 'scss'
    case 'html':
    case 'htm':
    case 'njk':
    case 'hbs':
      return 'html'
    case 'md':
    case 'mdx':
    case 'markdown':
      return 'md'
    case 'json':
    case 'jsonc':
    case 'json5':
    case 'webmanifest':
      return 'json'
    case 'png':
    case 'jpg':
    case 'jpeg':
    case 'gif':
    case 'webp':
    case 'avif':
    case 'ico':
    case 'bmp':
      return 'image'
    case 'svg':
      return 'svg'
    case 'mp4':
    case 'webm':
    case 'mov':
    case 'mkv':
    case 'avi':
      return 'video'
    case 'mp3':
    case 'wav':
    case 'ogg':
    case 'flac':
    case 'm4a':
      return 'audio'
    case 'pdf':
      return 'pdf'
    case 'rs':
      return 'rust'
    case 'py':
    case 'pyw':
    case 'pyi':
    case 'ipynb':
      return 'python'
    case 'go':
      return 'go'
    case 'c':
    case 'h':
      return 'c'
    case 'cc':
    case 'cpp':
    case 'cxx':
    case 'hpp':
    case 'hh':
      return 'cpp'
    case 'cs':
    case 'csx':
      return 'csharp'
    case 'java':
    case 'kt':
    case 'kts':
    case 'scala':
      return 'java'
    case 'rb':
    case 'erb':
      return 'ruby'
    case 'php':
      return 'php'
    case 'lua':
      return 'lua'
    case 'sh':
    case 'bash':
    case 'zsh':
    case 'fish':
    case 'ps1':
    case 'psm1':
    case 'bat':
    case 'cmd':
      return 'shell'
    case 'sql':
    case 'sqlite':
    case 'db':
      return 'sql'
    case 'prisma':
      return 'prisma'
    case 'gql':
    case 'graphql':
      return 'graphql'
    case 'yml':
    case 'yaml':
      return 'yaml'
    case 'toml':
      return 'toml'
    case 'ini':
    case 'cfg':
    case 'conf':
    case 'properties':
    case 'editorconfig':
      return 'env'
    case 'xml':
    case 'plist':
    case 'csproj':
    case 'xaml':
      return 'xml'
    case 'txt':
    case 'log':
    case 'csv':
    case 'tsv':
      return 'text'
    default:
      return 'default'
  }
})

const px = computed(() => props.size || 16)
</script>

<template>
  <svg
    class="ficon"
    :width="px"
    :height="px"
    viewBox="0 0 24 24"
    fill="none"
    aria-hidden="true"
  >
    <!-- Vue (.vue) -->
    <template v-if="kind === 'vue'">
      <path d="M2.2 4.5h4.2L12 14.3l5.6-9.8h4.2L12 21.2 2.2 4.5z" fill="#41b883" />
      <path d="M6.4 4.5h3.5L12 8.3l2.1-3.8h3.5L12 14.3 6.4 4.5z" fill="#35495e" />
    </template>

    <!-- Nuxt (nuxt.config.*) -->
    <template v-else-if="kind === 'nuxt'">
      <path d="M10.4 5.2L2.4 19h6.2l4.8-8.3-3-5.5z" fill="#00dc82" />
      <path d="M14.6 9.3L9.1 19h12.5l-7-9.7z" fill="#00c16a" />
      <path d="M13.2 12.1L9.2 19h5.6l-1.6-6.9z" fill="#183b2e" opacity="0.45" />
    </template>

    <!-- Vite (vite.config.*) -->
    <template v-else-if="kind === 'vite'">
      <path d="M13.8 2.4L5.6 13.2h5.1l-1.4 8.4 9.1-11.4h-5.2l.6-7.8z" fill="#f6c915" />
    </template>

    <!-- Tailwind -->
    <template v-else-if="kind === 'tailwind'">
      <path d="M12 6.5c-2.6 0-4.2 1.3-4.9 3.9 1-1.3 2.1-1.8 3.5-1.5.7.2 1.3.7 1.9 1.4 1 1 2.2 2.2 4.7 2.2 2.6 0 4.2-1.3 4.9-3.9-1 1.3-2.1 1.8-3.5 1.5-.7-.2-1.3-.7-1.9-1.4-1-1-2.2-2.2-4.7-2.2zM7.1 12.4c-2.6 0-4.2 1.3-4.9 3.9 1-1.3 2.1-1.8 3.5-1.5.7.2 1.3.7 1.9 1.4 1 1 2.2 2.2 4.7 2.2 2.6 0 4.2-1.3 4.9-3.9-1 1.3-2.1 1.8-3.5 1.5-.7-.2-1.3-.7-1.9-1.4-1-1-2.2-2.2-4.7-2.2z" fill="#38bdf8" />
    </template>

    <!-- PostCSS -->
    <template v-else-if="kind === 'postcss'">
      <path d="M4 6.5h16v2.1H4V6.5zm0 4.4h12.5v2.1H4v-2.1zm0 4.4h15v2.1H4v-2.1z" fill="#8b949a" />
    </template>

    <!-- CSS (#) -->
    <template v-else-if="kind === 'css'">
      <path d="M9.6 4.2L8.2 19.8m7.6-15.6l-1.4 15.6M4.8 9.2h14.8M4.2 14.8h14.8" stroke="#519aba" stroke-width="2.1" stroke-linecap="round" />
    </template>

    <!-- SCSS / SASS -->
    <template v-else-if="kind === 'scss'">
      <text x="12" y="17.5" text-anchor="middle" font-size="14" font-weight="800" font-style="italic" fill="#f55385" font-family="Georgia, serif">S</text>
    </template>

    <!-- JavaScript -->
    <template v-else-if="kind === 'js'">
      <text x="12" y="16.8" text-anchor="middle" font-size="11.5" font-weight="800" letter-spacing="-0.6" fill="#cbcb41" font-family="'Segoe UI', system-ui, sans-serif">JS</text>
    </template>

    <!-- TypeScript -->
    <template v-else-if="kind === 'ts'">
      <text x="12" y="16.8" text-anchor="middle" font-size="11.5" font-weight="800" letter-spacing="-0.6" fill="#519aba" font-family="'Segoe UI', system-ui, sans-serif">TS</text>
    </template>

    <!-- React JSX/TSX -->
    <template v-else-if="kind === 'react'">
      <circle cx="12" cy="12" r="2.1" fill="#519aba" />
      <ellipse cx="12" cy="12" rx="9" ry="3.7" stroke="#519aba" stroke-width="1.5" />
      <ellipse cx="12" cy="12" rx="9" ry="3.7" stroke="#519aba" stroke-width="1.5" transform="rotate(60 12 12)" />
      <ellipse cx="12" cy="12" rx="9" ry="3.7" stroke="#519aba" stroke-width="1.5" transform="rotate(120 12 12)" />
    </template>

    <!-- HTML (<>) -->
    <template v-else-if="kind === 'html'">
      <path d="M8.5 7.2L3.5 12l5 4.8M15.5 7.2l5 4.8-5 4.8M13.4 5.5l-2.8 13" stroke="#e37933" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" />
    </template>

    <!-- Svelte -->
    <template v-else-if="kind === 'svelte'">
      <path d="M16.4 5.4c-1.5-2.1-4.5-2.6-6.6-1.1L6.7 6.3C5.3 7.3 4.6 9 4.9 10.7c.2.8.5 1.5 1 2-.5.8-.7 1.8-.5 2.8.4 2.4 2.7 4 5.1 3.6.7-.1 1.4-.4 2-.8l3.1-2c1.4-1 2.1-2.7 1.8-4.4-.2-.8-.5-1.5-1-2 .5-.8.7-1.8.5-2.8-.1-.6-.3-1.2-.5-1.7z" stroke="#ff3e00" stroke-width="2" />
    </template>

    <!-- Astro -->
    <template v-else-if="kind === 'astro'">
      <path d="M9 17.5L12 4.5l3 13-3-1.8-3 1.8z" fill="#ff5d01" />
      <path d="M10.2 18.8c.5 1.1 1.8 1.6 2.9 1.2" stroke="#ff5d01" stroke-width="1.8" stroke-linecap="round" />
    </template>

    <!-- Markdown (Seti down arrow) -->
    <template v-else-if="kind === 'md'">
      <path d="M12 4.5v10.2m0 0l-4.6-4.6M12 14.7l4.6-4.6" stroke="#519aba" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" />
      <path d="M6.5 18.8h11" stroke="#519aba" stroke-width="2.2" stroke-linecap="round" />
    </template>

    <!-- README (Seti blue circled i) -->
    <template v-else-if="kind === 'info'">
      <circle cx="12" cy="12" r="8.2" stroke="#519aba" stroke-width="1.8" />
      <circle cx="12" cy="8.4" r="1.15" fill="#519aba" />
      <path d="M12 11.4v5.1" stroke="#519aba" stroke-width="2" stroke-linecap="round" />
    </template>

    <!-- JSON ({}) -->
    <template v-else-if="kind === 'json'">
      <path d="M9.4 5.2C7.8 5.2 7.2 6 7.2 7.5v2.3c0 1.2-.5 2-1.7 2.2 1.2.2 1.7 1 1.7 2.2v2.3c0 1.5.6 2.3 2.2 2.3M14.6 5.2c1.6 0 2.2.8 2.2 2.3v2.3c0 1.2.5 2 1.7 2.2-1.2.2-1.7 1-1.7 2.2v2.3c0 1.5-.6 2.3-2.2 2.3" stroke="#cbcb41" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" />
    </template>

    <!-- Yarn lock -->
    <template v-else-if="kind === 'yarn'">
      <path d="M8 6.5l1.5 2.5h5L16 6.5l.8 4.2c1.3 1.2 1.7 3 1.2 4.8-.7 2.3-3 3.5-6 3.5s-5.3-1.2-6-3.5c-.5-1.8-.1-3.6 1.2-4.8L8 6.5z" fill="#519aba" />
    </template>

    <!-- Lockfile -->
    <template v-else-if="kind === 'lock'">
      <rect x="5.5" y="10.5" width="13" height="9" rx="2" stroke="#8dc149" stroke-width="1.8" />
      <path d="M8.5 10.5V8a3.5 3.5 0 0 1 7 0v2.5" stroke="#8dc149" stroke-width="1.8" />
    </template>

    <!-- Git (.gitignore) -->
    <template v-else-if="kind === 'git'">
      <path d="M12 3.4l8.6 8.6-8.6 8.6L3.4 12 12 3.4z" fill="#5c636a" />
      <circle cx="12" cy="9.2" r="1.4" fill="#181a1b" />
      <circle cx="12" cy="15.2" r="1.4" fill="#181a1b" />
      <circle cx="15.2" cy="12" r="1.4" fill="#181a1b" />
      <path d="M12 9.2v6M12 10.4l3.2 1.6" stroke="#181a1b" stroke-width="1.4" />
    </template>

    <!-- License (yellow ribbon) -->
    <template v-else-if="kind === 'license'">
      <circle cx="12" cy="9.2" r="4.6" fill="#cbcb41" />
      <path d="M9.4 13l-1.2 7.2 3.8-2 3.8 2-1.2-7.2" fill="#b5b532" />
    </template>

    <!-- Image (purple frame) -->
    <template v-else-if="kind === 'image'">
      <rect x="3.4" y="4.8" width="17.2" height="14.4" rx="2" stroke="#a074c4" stroke-width="1.8" />
      <circle cx="8.6" cy="9.4" r="1.6" fill="#a074c4" />
      <path d="M4.8 17.4l4.4-4.6 3.2 3 2.8-3.4 4 5H4.8z" fill="#a074c4" />
    </template>

    <!-- SVG -->
    <template v-else-if="kind === 'svg'">
      <polygon points="12,3.5 20,18.5 4,18.5" stroke="#ffb13b" stroke-width="1.8" fill="none" />
      <circle cx="12" cy="13.5" r="2.2" fill="#ffb13b" />
    </template>

    <!-- Video -->
    <template v-else-if="kind === 'video'">
      <rect x="3.5" y="5.5" width="17" height="13" rx="2" stroke="#fd971f" stroke-width="1.8" />
      <polygon points="10,9 16,12 10,15" fill="#fd971f" />
    </template>

    <!-- Audio -->
    <template v-else-if="kind === 'audio'">
      <path d="M9 17.5a2.3 2.3 0 1 1-4.6 0 2.3 2.3 0 0 1 4.6 0zm10-2a2.3 2.3 0 1 1-4.6 0 2.3 2.3 0 0 1 4.6 0zM9 17.5V6.5l10-2v11" stroke="#a074c4" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
    </template>

    <!-- PDF -->
    <template v-else-if="kind === 'pdf'">
      <rect x="4" y="3.5" width="16" height="17" rx="2" stroke="#cc3e44" stroke-width="1.7" />
      <text x="12" y="15" text-anchor="middle" font-size="7.5" font-weight="800" fill="#cc3e44" font-family="'Segoe UI', sans-serif">PDF</text>
    </template>

    <!-- Rust -->
    <template v-else-if="kind === 'rust'">
      <circle cx="12" cy="12" r="6.5" stroke="#e37933" stroke-width="2" />
      <text x="12" y="15.3" text-anchor="middle" font-size="10" font-weight="900" fill="#e37933" font-family="Georgia, serif">R</text>
    </template>

    <!-- Python -->
    <template v-else-if="kind === 'python'">
      <path d="M12 3.8c-3.5 0-3.3 1.5-3.3 1.5v1.6h3.4v.6H7.3S4.2 7.2 4.2 11c0 3.7 2.7 3.6 2.7 3.6h1.6v-1.8s-.1-2.7 2.6-2.7h4.5s2.5 0 2.5-2.4V5.4S18.5 3.8 12 3.8z" fill="#3776ab" />
      <path d="M12 20.2c3.5 0 3.3-1.5 3.3-1.5v-1.6h-3.4v-.6h4.8s3.1.3 3.1-3.5c0-3.7-2.7-3.6-2.7-3.6h-1.6v1.8s.1 2.7-2.6 2.7H8.4s-2.5 0-2.5 2.4v2.3s-.4 1.6 6.1 1.6z" fill="#ffd343" />
    </template>

    <!-- Go -->
    <template v-else-if="kind === 'go'">
      <text x="12" y="16.5" text-anchor="middle" font-size="11.5" font-weight="800" fill="#519aba" font-family="'Segoe UI', sans-serif">GO</text>
    </template>

    <!-- C / C++ / C# -->
    <template v-else-if="kind === 'c' || kind === 'cpp' || kind === 'csharp'">
      <text x="12" y="16.4" text-anchor="middle" font-size="10.5" font-weight="800" :fill="kind === 'csharp' ? '#689f38' : '#519aba'" font-family="'Segoe UI', sans-serif">
        {{ kind === 'c' ? 'C' : kind === 'cpp' ? 'C++' : 'C#' }}
      </text>
    </template>

    <!-- Java / Ruby / PHP / Lua -->
    <template v-else-if="kind === 'java' || kind === 'ruby' || kind === 'php' || kind === 'lua'">
      <text
        x="12"
        y="16"
        text-anchor="middle"
        font-size="9"
        font-weight="800"
        :fill="kind === 'java' ? '#cc3e44' : kind === 'ruby' ? '#cc3e44' : kind === 'php' ? '#a074c4' : '#519aba'"
        font-family="'Segoe UI', sans-serif"
      >
        {{ kind === 'java' ? 'JV' : kind === 'ruby' ? 'RB' : kind === 'php' ? 'PHP' : 'LUA' }}
      </text>
    </template>

    <!-- Shell / PowerShell -->
    <template v-else-if="kind === 'shell'">
      <path d="M5 7.5l5 4.5-5 4.5M12 16.5h7" stroke="#8dc149" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" />
    </template>

    <!-- SQL / DB -->
    <template v-else-if="kind === 'sql'">
      <ellipse cx="12" cy="6.8" rx="6.8" ry="2.6" stroke="#f55385" stroke-width="1.7" />
      <path d="M5.2 6.8v10.4c0 1.4 3 2.6 6.8 2.6s6.8-1.2 6.8-2.6V6.8M5.2 12c0 1.4 3 2.6 6.8 2.6s6.8-1.2 6.8-2.6" stroke="#f55385" stroke-width="1.7" />
    </template>

    <!-- Prisma -->
    <template v-else-if="kind === 'prisma'">
      <path d="M11.2 4L4.6 15.6l5 4.2L19.4 16 11.2 4z" stroke="#519aba" stroke-width="1.8" stroke-linejoin="round" />
      <path d="M11.2 4l-1.6 15.8" stroke="#519aba" stroke-width="1.5" />
    </template>

    <!-- GraphQL -->
    <template v-else-if="kind === 'graphql'">
      <polygon points="12,3.8 19.2,8 19.2,16 12,20.2 4.8,16 4.8,8" stroke="#f55385" stroke-width="1.7" />
      <circle cx="12" cy="3.8" r="1.4" fill="#f55385" />
      <circle cx="19.2" cy="16" r="1.4" fill="#f55385" />
      <circle cx="4.8" cy="16" r="1.4" fill="#f55385" />
    </template>

    <!-- Docker -->
    <template v-else-if="kind === 'docker'">
      <rect x="6" y="9" width="2.6" height="2.4" fill="#519aba" />
      <rect x="9.4" y="9" width="2.6" height="2.4" fill="#519aba" />
      <rect x="12.8" y="9" width="2.6" height="2.4" fill="#519aba" />
      <rect x="9.4" y="6" width="2.6" height="2.4" fill="#519aba" />
      <path d="M3.5 13h15.5c-.6 3.5-3.4 5.6-7.7 5.6-4.5 0-7.5-2.1-7.8-5.6z" fill="#519aba" />
    </template>

    <!-- YAML / TOML -->
    <template v-else-if="kind === 'yaml' || kind === 'toml'">
      <path d="M6 6.5h12M6 12h8.5M6 17.5h10.5" :stroke="kind === 'yaml' ? '#a074c4' : '#e37933'" stroke-width="2" stroke-linecap="round" />
    </template>

    <!-- ENV / INI / Config -->
    <template v-else-if="kind === 'env'">
      <circle cx="12" cy="12" r="3" stroke="#cbcb41" stroke-width="1.8" />
      <path d="M12 4.2v2.4m0 10.8v2.4M4.2 12h2.4m10.8 0h2.4M6.5 6.5l1.7 1.7m7.6 7.6l1.7 1.7m0-11l-1.7 1.7m-7.6 7.6l-1.7 1.7" stroke="#cbcb41" stroke-width="1.8" stroke-linecap="round" />
    </template>

    <!-- XML -->
    <template v-else-if="kind === 'xml'">
      <path d="M8.5 7.2L3.5 12l5 4.8M15.5 7.2l5 4.8-5 4.8" stroke="#e37933" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" />
    </template>

    <!-- Plain text / Default file -->
    <template v-else>
      <path d="M6.2 3.8h7.4l4.2 4.2v12.2a1.2 1.2 0 0 1-1.2 1.2H6.2a1.2 1.2 0 0 1-1.2-1.2V5a1.2 1.2 0 0 1 1.2-1.2z" stroke="#8e959a" stroke-width="1.6" />
      <path d="M13.5 3.8V8h4.2" stroke="#8e959a" stroke-width="1.6" />
      <path v-if="kind === 'text'" d="M8.2 12h7.6M8.2 15.5h5.4" stroke="#8e959a" stroke-width="1.5" stroke-linecap="round" />
    </template>
  </svg>
</template>

<style scoped>
.ficon {
  flex: none;
  display: block;
}
</style>
