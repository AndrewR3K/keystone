<script setup lang="ts">
import { computed, defineAsyncComponent, onBeforeUnmount, onMounted, ref, watch, watchEffect } from 'vue'
import { state, boot, go, goBack, goForward, NAV_SECTIONS, SETTINGS_TABS, openSettings, seatNeed, project, refreshUpdates, type SettingsTab, type View } from './store'
import { act, applyTheme, closeMenu, copyText, isTyping, kbd, menu, openMenu, overlays, panels, setBrowserDock, setCodeChatWidth, setTheme, theme, toggleBrowserDock, toggleCodeSide, toggleRightPanel, toggleTerminal, toggleWsChanges, toggleWsSide } from './ui'
import { startBrowserBridge, stopBrowserBridge } from './browserBridge'
import { disposeWindowControls, initWindowControls, isMaximized } from './window'
import Workspace from './views/Workspace.vue'
import Audit from './views/Audit.vue'
import Memory from './views/Memory.vue'
import Diet from './views/Diet.vue'
import Seats from './views/Seats.vue'
// The editor (Monaco) is large, so it loads the first time the Code section opens.
const Code = defineAsyncComponent(() => import('./views/Code.vue'))
import Icon from './components/Icon.vue'
import KeystoneMark from './components/KeystoneMark.vue'
import TopBar from './components/TopBar.vue'
import RightPanel from './components/RightPanel.vue'
import MenuHost from './components/MenuHost.vue'
import ToastHost from './components/ToastHost.vue'
import UpdateToast from './components/UpdateToast.vue'
import ConfirmHost from './components/ConfirmHost.vue'
import CommandPalette from './components/CommandPalette.vue'
import ShortcutsSheet from './components/ShortcutsSheet.vue'
import FolderPicker from './components/FolderPicker.vue'
import ImageStudioModal from './components/ImageStudioModal.vue'
import TerminalDrawer from './components/TerminalDrawer.vue'
import { voiceState, pollLocalVoiceInstall } from './voice'
import { stopLiveSession } from './liveVoice'

const navIndex = computed(() => NAV_SECTIONS.findIndex((n) => n.id === state.view))
// Once opened, Code stays mounted so editor tabs survive switching sections.
const codeSeen = ref(false)
watch(
  () => [state.view, state.settingsTab, overlays.palette, overlays.shortcuts, overlays.picker, overlays.imageStudio],
  () => {
    if (menu.open) closeMenu(false)
  },
)
watch(
  () => state.view,
  (v) => {
    if (v === 'code') codeSeen.value = true
  },
  { immediate: true },
)
const showCodeChat = computed(() => state.view === 'code' && panels.codeChat)

function startCodeChatResize(e: PointerEvent) {
  const startX = e.clientX
  const startW = panels.codeChatWidth
  panels.codeChatDragging = true
  panels.browserDragging = true
  const move = (ev: PointerEvent) => {
    setCodeChatWidth(startW + (startX - ev.clientX))
  }
  const up = () => {
    panels.codeChatDragging = false
    panels.browserDragging = false
    window.removeEventListener('pointermove', move)
    window.removeEventListener('pointerup', up)
    window.dispatchEvent(new Event('resize'))
  }
  window.addEventListener('pointermove', move)
  window.addEventListener('pointerup', up)
}
function codeChatResizeKey(e: KeyboardEvent) {
  if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return
  e.preventDefault()
  setCodeChatWidth(panels.codeChatWidth + (e.key === 'ArrowLeft' ? 28 : -28))
}
function resetCodeChatWidth() {
  setCodeChatWidth(430)
}

const running = computed(() => state.threads.filter((t) => t.running).length)
const seatsNeedAttention = computed(() => {
  const agents = state.seats.filter((s) => s.kind !== 'tool' && !s.hidden)
  if (!agents.length) return false
  return agents.some((s) => (s.installed ? !!seatNeed(s) : false)) || !agents.some((s) => s.installed)
})

function settingsRailMenu(e: MouseEvent) {
  openMenu(e, [
    { heading: 'Settings' },
    ...SETTINGS_TABS.map((t) => ({
      label: t.label,
      icon: t.icon,
      checked: state.view === 'seats' && state.settingsTab === t.id,
      run: () => openSettings(t.id),
    })),
    { sep: true },
    { label: 'Copy link to Settings', icon: 'copy', run: () => copyText(location.origin + '/#settings/' + state.settingsTab, 'Link copied') },
  ])
}

function themeMenu(e: MouseEvent) {
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Appearance' },
    { label: 'Match system', icon: 'sun-moon', checked: theme.value === 'system', run: () => setTheme('system') },
    { label: 'Light', icon: 'sun', checked: theme.value === 'light', run: () => setTheme('light') },
    { label: 'Dark', icon: 'moon', checked: theme.value === 'dark', run: () => setTheme('dark') },
  ])
}
function railMenu(e: MouseEvent, n: (typeof NAV_SECTIONS)[number], i: number) {
  openMenu(e, [
    { label: 'Open ' + n.label, icon: n.icon, kbd: kbd('alt+' + (i + 1)), run: () => go(n.id) },
    { label: 'Copy link to this section', icon: 'copy', run: () => copyText(location.origin + '/#' + n.id, 'Link copied') },
  ])
}

function syncFromHash() {
  const raw = location.hash.replace(/^#/, '')
  if (raw === 'seats' || raw === 'settings') {
    state.view = 'seats'
    return
  }
  if (raw.startsWith('settings/')) {
    const tab = raw.slice('settings/'.length) as SettingsTab
    if (SETTINGS_TABS.some((t) => t.id === tab)) {
      state.settingsTab = tab
      sessionStorage.setItem('ks.settings.tab', tab)
    }
    state.view = 'seats'
    return
  }
  const h = raw as View
  if (NAV_SECTIONS.some((n) => n.id === h)) state.view = h
}

// ------------------------------------------------------------------ start-up
// The mark in index.html assembles while the engine answers; it fades once the app is ready.
function dropBootMark() {
  const el = document.getElementById('boot')
  if (!el) return
  const still = window.matchMedia('(prefers-reduced-motion: reduce)').matches
  const wait = still ? 0 : Math.max(0, 760 - performance.now())
  window.setTimeout(() => {
    el.classList.add('gone')
    window.setTimeout(() => el.remove(), 260)
  }, wait)
}
let updateCheckTimer = 0
async function start() {
  await boot()
  if (state.voice) {
    voiceState.status = state.voice
    if (state.voice.local_pack?.install?.state === 'running') void pollLocalVoiceInstall()
  }
  if (state.ready) {
    startBrowserBridge()
    // Sync background auto-check status shortly after boot and periodically while open in tray.
    window.setTimeout(() => void refreshUpdates(), 18_000)
    window.clearInterval(updateCheckTimer)
    updateCheckTimer = window.setInterval(() => void refreshUpdates(), 15 * 60_000)
  }
  dropBootMark()
}

// ------------------------------------------------------------------ global keys
function onKey(e: KeyboardEvent) {
  const mod = e.ctrlKey || e.metaKey
  const k = e.key.toLowerCase()
  if (mod && !e.shiftKey && !e.altKey && k === 'k') {
    e.preventDefault()
    if (menu.open) closeMenu(false)
    overlays.palette = !overlays.palette
    return
  }
  if (mod && !e.shiftKey && !e.altKey && (e.code === 'Backquote' || k === '`')) {
    e.preventDefault()
    toggleTerminal()
    return
  }
  if (mod && !e.altKey && (k === '/' || k === '?')) {
    e.preventDefault()
    if (menu.open) closeMenu(false)
    overlays.shortcuts = !overlays.shortcuts
    return
  }
  if (mod && !e.shiftKey && !e.altKey && k === ',') {
    e.preventDefault()
    if (menu.open) closeMenu(false)
    openSettings()
    return
  }
  if (overlays.palette || overlays.shortcuts || overlays.picker || overlays.imageStudio || menu.open) return
  if (e.altKey && !mod && !e.shiftKey) {
    // By physical key: on a Mac, Option changes the character a key types.
    const digit = /^Digit[1-6]$/.test(e.code) ? Number(e.code.slice(5)) : 0
    if (digit && NAV_SECTIONS[digit - 1]) {
      e.preventDefault()
      go(NAV_SECTIONS[digit - 1].id)
    } else if (e.key === 'ArrowLeft') {
      e.preventDefault()
      void goBack()
    } else if (e.key === 'ArrowRight') {
      e.preventDefault()
      void goForward()
    } else if (e.code === 'KeyN') {
      e.preventDefault()
      go('workspace')
      act('thread:new')
    } else if (e.code === 'KeyV') {
      e.preventDefault()
      go('workspace')
      act('voice:live')
    } else if (e.code === 'KeyM') {
      e.preventDefault()
      go('workspace')
      act('voice:dictate')
    } else if (e.code === 'KeyC') {
      e.preventDefault()
      if (state.view === 'browser') go('workspace')
      toggleWsChanges()
    } else if (e.code === 'KeyR') {
      e.preventDefault()
      if (state.view === 'browser') go('workspace')
      toggleRightPanel()
    } else if (e.code === 'KeyB') {
      e.preventDefault()
      if (state.view === 'browser') {
        setBrowserDock(true)
        go('workspace')
      } else {
        toggleBrowserDock()
      }
    }
    return
  }
  if (mod && !e.altKey && k === 'l') {
    if (e.defaultPrevented) return
    e.preventDefault()
    if (state.view === 'code') {
      act('code:send-selection-to-chat', { linesOnly: e.shiftKey })
    } else {
      if (state.view !== 'workspace') go('workspace')
      act('composer:focus')
    }
    return
  }
  if (mod && !e.shiftKey && !e.altKey && k === 'b') {
    if (state.view === 'workspace') {
      e.preventDefault()
      toggleWsSide()
      return
    }
    if (state.view === 'code') {
      e.preventDefault()
      toggleCodeSide()
      return
    }
  }
  if (isTyping(e) || mod || e.altKey) return
  if (k === '/' && state.view === 'workspace') {
    e.preventDefault()
    act('composer:focus')
  } else if (k === 'f2' && state.view === 'workspace') {
    e.preventDefault()
    act('thread:rename')
  }
}

// The webview's own right-click menu (Back, Reload, Inspect) has no place in the app. Text fields
// keep theirs for cut, copy and paste; selected text gets a Copy item; Shift+right-click passes through.
function onContext(e: MouseEvent) {
  if (e.shiftKey || isTyping(e)) return
  // The code editor has its own menu.
  if ((e.target as HTMLElement | null)?.closest?.('.monaco-editor, .monaco-diff-editor, .xterm')) return
  const picked = window.getSelection()?.toString() || ''
  if (picked.trim()) {
    openMenu(e, [{ label: 'Copy', icon: 'copy', kbd: kbd('mod+c'), run: () => copyText(picked) }])
    return
  }
  e.preventDefault()
}

watchEffect(() => {
  const section =
    state.view === 'seats'
      ? `Settings · ${SETTINGS_TABS.find((t) => t.id === state.settingsTab)?.label || 'General'}`
      : NAV_SECTIONS.find((n) => n.id === state.view)?.label || ''
  const t = state.threads.find((x) => x.id === state.threadId)
  const what = state.view === 'workspace' ? t?.title || project.value?.name || '' : section
  document.title = (running.value ? '● ' : '') + (what ? what + ' | Keystone' : 'Keystone')
})

function onUnload() {
  stopLiveSession()
}
onMounted(() => {
  applyTheme()
  syncFromHash()
  void initWindowControls()
  // Back/forward and pasted links move between sections.
  window.addEventListener('hashchange', syncFromHash)
  window.addEventListener('keydown', onKey)
  window.addEventListener('contextmenu', onContext)
  window.addEventListener('beforeunload', onUnload)
  start()
})
onBeforeUnmount(() => {
  window.clearInterval(updateCheckTimer)
  window.removeEventListener('hashchange', syncFromHash)
  window.removeEventListener('keydown', onKey)
  window.removeEventListener('contextmenu', onContext)
  window.removeEventListener('beforeunload', onUnload)
  stopLiveSession()
  stopBrowserBridge()
  disposeWindowControls()
})
</script>

<template>
  <div class="shell" :class="{ max: isMaximized }">
    <TopBar />

    <div class="body">
      <nav class="rail" aria-label="Sections">
        <div class="rail-nav">
          <span v-if="navIndex >= 0" class="rail-ind" :style="{ transform: `translateY(${navIndex * 42}px)` }"></span>
          <button
            v-for="(n, i) in NAV_SECTIONS"
            :key="n.id"
            v-tip.right="n.label + '  ' + kbd('alt+' + (i + 1))"
            class="rail-btn"
            :aria-current="state.view === n.id ? 'page' : undefined"
            :aria-label="n.label"
            @click="go(n.id)"
            @contextmenu="railMenu($event, n, i)"
          >
            <Icon :name="n.icon" :size="20" />
            <span v-if="n.id === 'workspace' && running && state.view !== 'workspace'" class="rail-live" :title="running + ' running'"></span>
          </button>
        </div>

        <span class="grow"></span>
        <div class="rail-util">
          <button v-tip.right="'Command palette  ' + kbd('mod+k')" class="rail-btn" aria-label="Command palette" @click="overlays.palette = true"><Icon name="command" :size="18" /></button>
          <button v-tip.right="'Keyboard shortcuts  ' + kbd('mod+/')" class="rail-btn" aria-label="Keyboard shortcuts" @click="overlays.shortcuts = true"><Icon name="keyboard" :size="18" /></button>
          <button v-tip.right="'Appearance'" class="rail-btn" aria-label="Appearance" aria-haspopup="menu" @click="themeMenu">
            <Icon :name="theme.value === 'system' ? 'sun-moon' : theme.value === 'light' ? 'sun' : 'moon'" :size="18" />
          </button>
          <span class="rail-sep" aria-hidden="true"></span>
          <button
            v-tip.right="'Settings  ' + kbd('mod+,')"
            class="rail-btn rail-settings"
            :aria-current="state.view === 'seats' ? 'page' : undefined"
            aria-label="Settings"
            @click="openSettings()"
            @contextmenu="settingsRailMenu"
          >
            <span v-if="state.view === 'seats'" class="rail-cog-ind" aria-hidden="true"></span>
            <Icon name="settings" :size="19" />
            <span v-if="seatsNeedAttention && state.view !== 'seats'" class="rail-warn" title="Seats need setup"></span>
          </button>
        </div>
        <span class="ver">{{ state.version }}</span>
      </nav>

      <main class="main">
        <Transition name="rise">
          <div v-if="state.ready && !state.online" class="offline" role="status"><span class="spin"></span> Reconnecting to the Keystone engine…</div>
        </Transition>

        <div v-if="state.bootError" class="boot-error view-in">
          <KeystoneMark :size="44" />
          <h2>Keystone can't reach its engine</h2>
          <p class="muted">{{ state.bootError }}</p>
          <p class="muted">If you opened this page in a browser, start the engine with <code>keystone serve</code>. In the desktop app, close and reopen the window.</p>
          <div><button class="btn primary" @click="start"><Icon name="refresh" /> Try again</button></div>
        </div>
        <template v-else-if="state.ready">
          <div class="main-row" :class="{ 'browser-dragging': panels.rightDragging || panels.codeChatDragging }">
            <div v-show="state.view !== 'browser'" class="main-view">
              <div class="main-view-body" :class="{ 'split-code-chat': showCodeChat }">
                <div v-if="codeSeen" v-show="state.view === 'code'" class="code-pane">
                  <Code />
                </div>
                <div
                  v-if="showCodeChat"
                  class="code-chat-resize"
                  role="separator"
                  aria-orientation="vertical"
                  aria-label="Resize docked chat panel"
                  tabindex="0"
                  @pointerdown.prevent="startCodeChatResize"
                  @keydown="codeChatResizeKey"
                  @dblclick="resetCodeChatWidth"
                ></div>
                <Workspace
                  v-show="state.view === 'workspace' || showCodeChat"
                  :docked="showCodeChat"
                  :style="showCodeChat ? { '--code-chat-w': panels.codeChatWidth + 'px' } : undefined"
                  class="ws-host"
                  :class="{ docked: showCodeChat }"
                />
                <Audit v-if="state.view === 'audit'" />
                <Memory v-if="state.view === 'memory'" />
                <Diet v-if="state.view === 'diet'" />
                <Seats v-if="state.view === 'seats'" />
              </div>
            </div>
            <RightPanel />
          </div>
          <TerminalDrawer />
        </template>
      </main>
    </div>

    <FolderPicker v-if="overlays.picker" @close="overlays.picker = false" />
    <ImageStudioModal v-if="overlays.imageStudio" @close="overlays.imageStudio = false" />
    <CommandPalette />
    <ShortcutsSheet />
    <ConfirmHost />
    <MenuHost />
    <ToastHost />
    <UpdateToast />
  </div>
</template>

<style scoped>
.shell {
  display: grid;
  grid-template-rows: 40px minmax(0, 1fr);
  height: 100%;
  background: var(--topbar);
}
.body {
  display: grid;
  grid-template-columns: 52px minmax(0, 1fr);
  min-width: 0;
  min-height: 0;
  height: 100%;
}
.rail {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 4px;
  padding: 8px 0 10px;
  background: var(--rail);
  color: var(--rail-ink);
}
.rail-nav {
  position: relative;
  display: flex;
  flex-direction: column;
  gap: 4px;
}
/* One indicator that travels between sections instead of five that blink. */
.rail-ind {
  position: absolute;
  left: -7px;
  top: 9px;
  width: 3px;
  height: 20px;
  border-radius: 2px;
  background: var(--accent);
  transition: transform var(--t-slow) var(--ease-spring);
}
.rail-btn {
  position: relative;
  display: grid;
  place-items: center;
  width: 38px;
  height: 38px;
  border: 0;
  border-radius: 9px;
  background: transparent;
  color: inherit;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease,
    transform var(--t-fast) ease;
}
.rail-btn:hover {
  color: var(--rail-ink-on);
  background: var(--rail-hover);
}
.rail-btn:active {
  transform: scale(0.94);
}
.rail-btn[aria-current='page'] {
  color: var(--rail-ink-on);
  background: var(--rail-on);
}
.rail-live {
  position: absolute;
  top: 7px;
  right: 7px;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--accent);
  box-shadow: 0 0 0 2px var(--rail);
  animation: pulse 1.2s ease-in-out infinite;
}
.rail-util {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 4px;
}
.rail-sep {
  width: 22px;
  height: 1px;
  margin: 4px 0;
  background: var(--rail-line);
}
.rail-cog-ind {
  position: absolute;
  left: -7px;
  top: 9px;
  width: 3px;
  height: 20px;
  border-radius: 2px;
  background: var(--accent);
}
.rail-warn {
  position: absolute;
  top: 7px;
  right: 7px;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--warn);
  box-shadow: 0 0 0 2px var(--rail);
}
.rail-settings:hover :deep(.icon) {
  transform: rotate(30deg);
}
.rail-settings :deep(.icon) {
  transition: transform var(--t-med) var(--ease-out);
}
.grow {
  flex: 1;
}
.ver {
  margin-top: 4px;
  font-size: 10.5px;
  color: var(--rail-dim);
  font-variant-numeric: tabular-nums;
}
.main {
  position: relative;
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  height: 100%;
  border-top: 1px solid var(--topbar-line);
  border-left: 1px solid var(--topbar-line);
  border-top-left-radius: 10px;
  background: var(--page);
  overflow: hidden;
}
.main-row {
  container: mainrow / inline-size;
  position: relative;
  flex: 1;
  display: flex;
  min-height: 0;
  min-width: 0;
  overflow: hidden;
}
.main-row.browser-dragging {
  user-select: none;
  cursor: col-resize;
}
.main-view {
  container: mainview / inline-size;
  position: relative;
  flex: 1;
  min-height: 0;
  min-width: 0;
  overflow: hidden;
}
.main-view-body {
  width: 100%;
  height: 100%;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
}
.main-view-body.split-code-chat {
  display: flex;
}
.code-pane {
  height: 100%;
  min-width: 0;
  min-height: 0;
}
.main-view-body.split-code-chat .code-pane {
  flex: 1 1 0;
  min-width: 0;
}
.main-view-body.split-code-chat .ws-host.docked {
  flex: none;
  width: var(--code-chat-w, 430px);
  min-width: 240px;
  max-width: calc(100% - 240px);
  border-left: 1px solid var(--line);
}
.code-chat-resize {
  position: relative;
  flex: none;
  width: 7px;
  margin: 0 -4px 0 -3px;
  z-index: 25;
  cursor: col-resize;
}
.code-chat-resize:hover,
.code-chat-resize:focus-visible,
.main-row.browser-dragging .code-chat-resize {
  background: color-mix(in srgb, var(--accent) 45%, transparent);
  outline: 0;
}
/* Below 780px container width (narrow window or Right Panel open), stack Code & Chat vertically so neither is crushed */
@container mainview (inline-size < 780px) {
  .main-view-body.split-code-chat {
    flex-direction: column;
  }
  .main-view-body.split-code-chat .code-pane {
    flex: 1 1 56%;
    width: 100%;
    height: auto;
    min-height: 200px;
  }
  .main-view-body.split-code-chat .code-chat-resize {
    display: none;
  }
  .main-view-body.split-code-chat .ws-host.docked {
    flex: 1 1 44%;
    width: 100%;
    min-width: 0;
    height: auto;
    min-height: 220px;
    border-left: 0;
    border-top: 1px solid var(--line);
  }
}
@media (max-width: 680px) {
  .body {
    grid-template-columns: 44px minmax(0, 1fr);
  }
  .rail-btn {
    width: 34px;
    height: 34px;
  }
}
.shell.max .main {
  border-top-left-radius: 0;
  border-left: 0;
}
.offline {
  position: absolute;
  top: 10px;
  left: 50%;
  z-index: 35;
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 7px 14px;
  border-radius: 20px;
  background: var(--warn-wash);
  color: var(--warn);
  font-size: 13px;
  font-weight: 600;
  box-shadow: var(--shadow);
  translate: -50% 0;
}
.boot-error {
  max-width: 520px;
  margin: 16vh auto 0;
  padding: 0 24px;
  display: grid;
  gap: 12px;
}
@media (prefers-reduced-motion: reduce) {
  .rail-ind,
  .rail-settings :deep(.icon) {
    transition: none;
  }
  .rail-settings:hover :deep(.icon) {
    transform: none;
  }
  .rail-live {
    animation: none;
  }
}
</style>
