<script setup lang="ts">
// Ctrl/Cmd+K: every command, project and thread, one search box away.
import { computed, nextTick, ref, watch } from 'vue'
import { state, project, projectById, go, openSettings, selectProject, selectThread, seatById, SETTINGS_TABS, type View } from '../store'
import { act, overlays, kbd, openRightTab, setTheme, theme, toggleBrowserDock, toggleCodeChat, toggleRightPanel, toggleTerminal } from '../ui'
import { ago } from '../format'
import { voiceState } from '../voice'
import Modal from './Modal.vue'
import Icon from './Icon.vue'

interface Cmd {
  id: string
  group: string
  label: string
  hint?: string
  icon: string
  kbd?: string
  words?: string
  run: () => void
}

const q = ref('')
const sel = ref(0)
const list = ref<HTMLElement | null>(null)

function inWorkspace(action: string) {
  return () => {
    go('workspace')
    nextTick(() => act(action))
  }
}

const commands = computed<Cmd[]>(() => {
  const out: Cmd[] = []
  const has = !!project.value
  out.push({ id: 'new', group: 'Actions', label: 'New chat', hint: 'Starts unassigned; assign any workspace on start', icon: 'new-thread', kbd: 'alt+n', words: 'new thread chat session', run: inWorkspace('thread:new') })
  out.push({ id: 'create-project', group: 'Actions', label: 'New project', hint: 'Create a new folder and git repo', icon: 'plus', words: 'create init scaffold folder repo new project', run: inWorkspace('project:create') })
  out.push({ id: 'add', group: 'Actions', label: 'Add existing folder', hint: 'Open an existing project directory', icon: 'folder-plus', words: 'open folder repo add project', run: inWorkspace('project:add') })
  if (state.threadId) {
    out.push({ id: 'compact', group: 'Actions', label: 'Compact context', hint: 'Summarize in place & reset token budget (/compact)', icon: 'collapse', words: 'summarise compact handoff brief context', run: inWorkspace('thread:compact') })
    out.push({ id: 'rename', group: 'Actions', label: 'Rename this thread', icon: 'edit', kbd: 'F2', run: inWorkspace('thread:rename') })
  }
  out.push({ id: 'sidebar', group: 'Actions', label: 'Show or hide the sidebar', icon: 'sidebar', kbd: 'mod+b', run: inWorkspace('sidebar:toggle') })
  if (has) {
    out.push({ id: 'changes', group: 'Actions', label: 'Show or hide changes', icon: 'diff', kbd: 'alt+c', words: 'git diff', run: inWorkspace('changes:toggle') })
    out.push({ id: 'reveal', group: 'Actions', label: 'Show the project folder', icon: 'reveal', words: 'explorer finder open', run: () => act('project:reveal') })
  }
  out.push({
    id: 'code-chat-dock',
    group: 'Actions',
    label: 'Toggle Agent Chat beside Code',
    hint: 'Keep chatting while reading and editing files',
    icon: 'chat',
    kbd: 'mod+l',
    words: 'code chat split docked context selection lines editor',
    run: () => (state.view === 'code' ? toggleCodeChat() : (go('code'), nextTick(() => toggleCodeChat()))),
  })
  out.push({
    id: 'right-panel',
    group: 'Actions',
    label: 'Toggle right panel',
    hint: 'Changes, Browser, and Files tabs',
    icon: 'panel-right',
    kbd: 'alt+r',
    words: 'panel dock right browser changes files split',
    run: () => (state.view === 'browser' && go('workspace'), toggleRightPanel()),
  })
  out.push({
    id: 'bottom-panel',
    group: 'Actions',
    label: 'Toggle bottom panel',
    hint: 'Terminal, Output, and Browser Console tabs',
    icon: 'panel-bottom',
    kbd: 'mod+`',
    words: 'terminal output console bottom drawer logs',
    run: () => toggleTerminal(),
  })
  out.push({
    id: 'browser-dock',
    group: 'Actions',
    label: 'Open Browser in right panel',
    hint: 'Live in-app browser & Comment Mode',
    icon: 'globe',
    kbd: 'alt+b',
    words: 'web preview localhost chrome split',
    run: () => toggleBrowserDock(),
  })
  out.push({
    id: 'debug-dock',
    group: 'Actions',
    label: 'Open Debug panel',
    hint: 'Breakpoints, step-through, variables & call stack',
    icon: 'bug',
    kbd: 'F5',
    words: 'debug breakpoint step over into watch launch.json node python',
    run: () => (state.view === 'browser' && go('workspace'), openRightTab('debug')),
  })
  out.push({
    id: 'extensions-dock',
    group: 'Actions',
    label: 'Open Extensions & VS Code plugins',
    hint: 'Vue Official, Nuxt, Azurite, Pyright, Tailwind & Better Comments',
    icon: 'blocks',
    words: 'extensions plugins vscode vue nuxt azurite tailwind pyright lsp',
    run: () => (state.view === 'browser' && go('workspace'), openRightTab('extensions')),
  })
  out.push({
    id: 'files-dock',
    group: 'Actions',
    label: 'Open Files in right panel',
    hint: 'Browse project files beside chat',
    icon: 'folder-tree',
    words: 'files tree explorer right panel',
    run: () => (state.view === 'browser' && go('workspace'), openRightTab('files')),
  })
  if (has) out.push({ id: 'gotofile', group: 'Actions', label: 'Go to file', hint: 'Open a file in the editor', icon: 'file', kbd: 'mod+p', words: 'open quick editor code', run: () => (go('code'), nextTick(() => act('code:quick-open'))) })
  out.push({
    id: 'voice-live',
    group: 'Actions',
    label: voiceState.liveActive ? 'End Live Voice in thread' : 'Start Live Voice in thread',
    hint: 'Hands-free seat loop, Gemini 4 Live, or OpenAI Realtime',
    icon: 'audio-lines',
    kbd: 'alt+v',
    words: 'voice live audio talk gemini realtime speech call',
    run: inWorkspace('voice:live'),
  })
  out.push({
    id: 'voice-dictate',
    group: 'Actions',
    label: 'Dictate message',
    hint: 'Speak into the workspace composer',
    icon: 'mic',
    kbd: 'alt+m',
    words: 'voice speech microphone transcribe stt',
    run: inWorkspace('voice:dictate'),
  })
  out.push({
    id: 'voice-loop',
    group: 'Actions',
    label: 'Talk to active thread seat',
    hint: 'Hands-free voice loop using the selected seat, model and mode',
    icon: 'headphones',
    words: 'voice hands free talk speak tts seat',
    run: inWorkspace('voice:handsfree'),
  })
  out.push({
    id: 'image-gen',
    group: 'Actions',
    label: 'Generate image',
    hint: 'Nano Banana, GPT Image, or local model',
    icon: 'image',
    words: 'image generate picture nano banana gpt-image draw mockup icon',
    run: () => (overlays.imageStudio = true),
  })
  out.push({ id: 'note', group: 'Actions', label: 'New memory note', icon: 'save', run: () => (go('memory'), nextTick(() => act('memory:new'))) })
  out.push({ id: 'dream', group: 'Actions', label: 'Reflect / Dream memory now', hint: 'Consolidate threads, merge duplicates & audit stale notes', icon: 'brain', words: 'memory dream reflect consolidate stale hygiene', run: () => (go('memory'), nextTick(() => act('memory:dream'))) })
  out.push({ id: 'rescan', group: 'Actions', label: 'Rescan usage logs', icon: 'refresh', words: 'audit spend', run: () => (go('audit'), nextTick(() => act('audit:rescan'))) })

  const nav: [View, string, string][] = [
    ['workspace', 'Workspace', 'chat'],
    ['code', 'Code', 'code'],
    ['browser', 'Browser', 'globe'],
    ['audit', 'Spend audit', 'bars'],
    ['memory', 'Memory', 'memory'],
    ['diet', 'Repo diet', 'diet'],
  ]
  nav.forEach(([id, label, icon], i) => out.push({ id: 'go:' + id, group: 'Go to', label, icon, kbd: 'alt+' + (i + 1), run: () => go(id) }))
  out.push({ id: 'go:settings', group: 'Go to', label: 'Settings', hint: 'Preferences, seats, voice & tools', icon: 'settings', kbd: 'mod+,', words: 'preferences config options', run: () => openSettings() })

  for (const st of SETTINGS_TABS) {
    out.push({
      id: 'settings:' + st.id,
      group: 'Settings',
      label: st.label,
      hint: st.group,
      icon: st.icon,
      words: 'settings ' + st.words,
      run: () => openSettings(st.id),
    })
  }

  for (const t of ['system', 'light', 'dark'] as const) {
    out.push({
      id: 'theme:' + t,
      group: 'Appearance',
      label: t === 'system' ? 'Match the system theme' : t === 'light' ? 'Light theme' : 'Dark theme',
      hint: theme.value === t ? 'Current' : undefined,
      icon: t === 'system' ? 'monitor' : t === 'light' ? 'sun' : 'moon',
      words: 'appearance colour color mode',
      run: () => setTheme(t),
    })
  }
  out.push({ id: 'keys', group: 'Appearance', label: 'Keyboard shortcuts', icon: 'keyboard', kbd: 'mod+/', run: () => (overlays.shortcuts = true) })

  for (const p of state.projects) {
    if (p.id === state.projectId) continue
    out.push({ id: 'p:' + p.id, group: 'Projects', label: p.name, hint: p.path, icon: 'folder', run: () => (go('workspace'), selectProject(p.id)) })
  }
  for (const t of state.threads) {
    const pName = t.project_id ? projectById(t.project_id)?.name : 'General'
    out.push({
      id: 't:' + t.id,
      group: 'Chats',
      label: t.title || 'New chat',
      hint: [pName, seatById(t.seat)?.name, ago(t.updated_at)].filter(Boolean).join(' · '),
      icon: t.worktree_branch ? 'branch' : 'chat',
      run: () => (go('workspace'), selectThread(t.id)),
    })
  }
  return out
})

// Subsequence match; consecutive letters and word starts score higher.
function score(text: string, query: string): number {
  const t = text.toLowerCase()
  const at = t.indexOf(query)
  if (at >= 0) return 1000 - at * 2 - (t.length - query.length) * 0.1 + (at === 0 || t[at - 1] === ' ' ? 50 : 0)
  let ti = 0
  let s = 0
  let streak = 0
  for (const ch of query) {
    const found = t.indexOf(ch, ti)
    if (found < 0) return -1
    streak = found === ti ? streak + 1 : 0
    s += 4 + streak * 3 + (found === 0 || t[found - 1] === ' ' ? 6 : 0) - Math.min(6, found - ti)
    ti = found + 1
  }
  return s
}

const results = computed(() => {
  const query = q.value.trim().toLowerCase()
  if (!query) return commands.value
  return commands.value
    .map((c) => ({ c, s: Math.max(score(c.label, query), score(c.words || '', query) - 30, score(c.hint || '', query) - 60) }))
    .filter((x) => x.s > 0)
    .sort((a, b) => b.s - a.s)
    .slice(0, 40)
    .map((x) => x.c)
})
const grouped = computed(() => !q.value.trim())

watch(q, () => (sel.value = 0))
watch(
  () => overlays.palette,
  (open) => {
    if (open) {
      q.value = ''
      sel.value = 0
    }
  },
)
watch(sel, () => nextTick(() => list.value?.querySelector('.pal-row.sel')?.scrollIntoView({ block: 'nearest' })))

function close() {
  overlays.palette = false
}
function run(c?: Cmd) {
  if (!c) return
  close()
  nextTick(() => c.run())
}
function onKey(e: KeyboardEvent) {
  const n = results.value.length
  if (e.key === 'ArrowDown') sel.value = n ? (sel.value + 1) % n : 0
  else if (e.key === 'ArrowUp') sel.value = n ? (sel.value - 1 + n) % n : 0
  else if (e.key === 'Home' && !q.value) sel.value = 0
  else if (e.key === 'End' && !q.value) sel.value = Math.max(0, n - 1)
  else if (e.key === 'Enter') run(results.value[sel.value])
  else return
  e.preventDefault()
}
</script>

<template>
  <Modal v-if="overlays.palette" bare top label="Command palette" :width="620" @close="close">
    <div class="pal-search">
      <Icon name="search" :size="17" />
      <input v-model="q" data-autofocus type="text" placeholder="Search commands, projects and threads" aria-label="Search commands, projects and threads" spellcheck="false" autocomplete="off" @keydown="onKey" />
      <button type="button" class="pal-esc" aria-label="Close command palette" @click="close"><kbd>Esc</kbd></button>
    </div>
    <div ref="list" class="pal-list" role="listbox">
      <template v-for="(c, i) in results" :key="c.id">
        <div v-if="grouped && (i === 0 || results[i - 1].group !== c.group)" class="pal-group">{{ c.group }}</div>
        <button class="pal-row" :class="{ sel: i === sel }" role="option" :aria-selected="i === sel" tabindex="-1" @mousemove="sel = i" @click="run(c)">
          <Icon :name="c.icon" :size="16" />
          <span class="pal-label truncate">{{ c.label }}</span>
          <span v-if="c.hint" class="pal-hint truncate">{{ c.hint }}</span>
          <span v-if="c.kbd" class="pal-kbd"><kbd v-for="k in kbd(c.kbd).split(' ')" :key="k">{{ k }}</kbd></span>
        </button>
      </template>
      <p v-if="!results.length" class="pal-none muted">Nothing matches "{{ q }}".</p>
    </div>
    <footer class="pal-foot faint">
      <span><kbd>↑</kbd><kbd>↓</kbd> move</span>
      <span><kbd>Enter</kbd> choose</span>
    </footer>
  </Modal>
</template>

<style>
.pal-search {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 0 14px;
  height: 52px;
  border-bottom: 1px solid var(--line);
  color: var(--ink-2);
}
.pal-search input {
  flex: 1;
  min-width: 0;
  height: 100%;
  border: 0;
  outline: 0;
  background: transparent;
  color: var(--ink);
  font-size: 15px;
}
.pal-esc {
  border: 0;
  background: transparent;
  padding: 0;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
}
.pal-esc:hover kbd {
  border-color: var(--line-strong);
  color: var(--ink);
}
.pal-list {
  overflow-y: auto;
  max-height: min(52vh, 440px);
  padding: 6px;
}
.pal-group {
  padding: 8px 10px 4px;
  color: var(--ink-3);
  font-size: 11.5px;
  font-weight: 600;
}
.pal-row {
  display: grid;
  grid-template-columns: 18px auto minmax(0, 1fr) auto;
  align-items: center;
  gap: 10px;
  width: 100%;
  height: 36px;
  padding: 0 10px;
  border: 0;
  border-radius: 7px;
  background: transparent;
  text-align: left;
  cursor: pointer;
  scroll-margin: 6px;
}
.pal-row > .icon {
  color: var(--ink-2);
}
.pal-row.sel {
  background: var(--selected);
  box-shadow: inset 3px 0 0 var(--accent);
}
.pal-row.sel > .icon {
  color: var(--ink);
}
.pal-label {
  font-weight: 600;
}
.pal-hint {
  color: var(--ink-3);
  font-size: 12.5px;
}
.pal-kbd {
  display: flex;
  gap: 3px;
  grid-column: 4;
}
.pal-none {
  padding: 26px 10px;
  text-align: center;
}
.pal-foot {
  display: flex;
  gap: 16px;
  padding: 8px 14px;
  border-top: 1px solid var(--line);
  font-size: 12px;
}
.pal-foot span {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
</style>
