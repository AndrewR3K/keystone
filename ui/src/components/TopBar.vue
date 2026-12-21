<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import {
  state,
  project,
  currentThread,
  NAV_SECTIONS,
  SETTINGS_TABS,
  go,
  openSettings,
  selectProject,
  startNewChat,
  reveal,
  canGoBack,
  canGoForward,
  backTargetLabel,
  forwardTargetLabel,
  goBack,
  goForward,
  updatePower,
  toggleComputerPause,
  checkForUpdates,
  downloadUpdate,
  applyUpdateNow,
} from '../store'
import {
  act,
  copyText,
  kbd,
  openMenu,
  openProjectPicker,
  openRightTab,
  overlays,
  panels,
  setRightOpen,
  setTheme,
  setWsSide,
  theme,
  toggleCodeSide,
  toggleRightPanel,
  toggleTerminal,
  toggleWsSide,
  type MenuItem,
} from '../ui'
import { activeTab } from '../editor'
import {
  closeWindow,
  hasWindowControls,
  hideToTray,
  isMac,
  isMaximized,
  minimizeWindow,
  onDragMouseDown,
  quitApp,
  toggleMaximizeWindow,
} from '../window'
import Icon from './Icon.vue'
import KeystoneMark from './KeystoneMark.vue'
import UsagePill from './UsagePill.vue'
import { voiceState } from '../voice'

const barEl = ref<HTMLElement | null>(null)

const running = computed(() => state.threads.filter((t) => t.running).length)
const currentSection = computed(() => {
  if (state.view === 'seats') {
    const tab = SETTINGS_TABS.find((t) => t.id === state.settingsTab)
    return { id: 'seats', label: tab ? `Settings / ${tab.label}` : 'Settings', icon: 'settings' }
  }
  return NAV_SECTIONS.find((n) => n.id === state.view) || NAV_SECTIONS[0]
})
const activeCodeTab = computed(() => (project.value ? activeTab(project.value.id) : null))

const sideActive = computed(() => {
  if (state.view === 'workspace') return panels.wsSide
  if (state.view === 'code') return panels.codeSide
  return false
})
const sideAligned = computed(() => (state.view === 'workspace' && panels.wsSide) || (state.view === 'code' && panels.codeSide && !!project.value))

const sideTipLabel = computed(() => {
  if (state.view === 'code') return panels.codeSide ? 'Hide file list' : 'Show file list'
  if (state.view === 'workspace') return panels.wsSide ? 'Hide thread list' : 'Show thread list'
  return 'Show thread list'
})
const sideTip = computed(() => sideTipLabel.value + '  ' + kbd('mod+b'))

const crumbTitle = computed(() => {
  if (state.view === 'workspace') return currentThread.value?.title || 'New chat'
  if (state.view === 'code') return activeCodeTab.value?.name || 'Code'
  return currentSection.value.label
})
const crumbRunning = computed(() => state.view === 'workspace' && !!currentThread.value?.running)
const crumbDirty = computed(() => state.view === 'code' && !!activeCodeTab.value?.dirty)

function onToggleSide() {
  if (state.view === 'code') {
    toggleCodeSide()
  } else if (state.view === 'workspace') {
    toggleWsSide()
  } else {
    setWsSide(true)
    go('workspace')
  }
}

function toggleCodeView() {
  if (state.view === 'code') go('workspace')
  else go('code')
}

function onToggleRightPanel() {
  if (state.view === 'browser') {
    setRightOpen(true)
    openRightTab('browser')
    go('workspace')
  } else {
    toggleRightPanel()
  }
}

function sectionMenuItems(): MenuItem[] {
  return [
    ...NAV_SECTIONS.map((n, i) => ({
      label: n.label,
      icon: n.icon,
      kbd: kbd('alt+' + (i + 1)),
      checked: state.view === n.id,
      run: () => go(n.id),
    })),
    {
      label: 'Settings',
      icon: 'settings',
      kbd: kbd('mod+,'),
      checked: state.view === 'seats',
      run: () => openSettings(),
    },
  ]
}

function brandMenu(e: MouseEvent) {
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Keystone' },
    ...sectionMenuItems(),
    { sep: true },
    {
      label: 'New thread',
      icon: 'new-thread',
      kbd: kbd('alt+n'),
      run: () => {
        go('workspace')
        nextTick(() => act('thread:new'))
      },
    },
    { label: 'New project', icon: 'plus', run: () => openProjectPicker('create') },
    { label: 'Add existing folder', icon: 'folder-plus', run: () => openProjectPicker('open') },
    { sep: true },
    { heading: 'Appearance' },
    { label: 'Match system', icon: 'sun-moon', checked: theme.value === 'system', run: () => setTheme('system') },
    { label: 'Light', icon: 'sun', checked: theme.value === 'light', run: () => setTheme('light') },
    { label: 'Dark', icon: 'moon', checked: theme.value === 'dark', run: () => setTheme('dark') },
    { sep: true },
    { label: 'Keyboard shortcuts', icon: 'keyboard', kbd: kbd('mod+/'), run: () => (overlays.shortcuts = true) },
    state.version ? { heading: 'Version ' + state.version } : null,
  ])
}

function projectMenu(e: MouseEvent) {
  const p = project.value
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Workspaces' },
    {
      label: 'No workspace (general chat)',
      icon: 'chats',
      checked: !state.projectId,
      run: () => {
        go('workspace')
        startNewChat('')
      },
    },
    ...(state.projects.length ? [{ sep: true } as MenuItem] : []),
    ...state.projects.map(
      (item): MenuItem => ({
        label: item.name,
        icon: item.pinned ? 'pin' : 'folder',
        hint: item.path.length > 34 ? '…' + item.path.slice(-32) : item.path,
        checked: item.id === state.projectId,
        run: () => item.id !== state.projectId && selectProject(item.id),
      }),
    ),
    { sep: true },
    { label: 'New project', icon: 'plus', run: () => openProjectPicker('create') },
    { label: 'Add existing folder', icon: 'folder-plus', run: () => openProjectPicker('open') },
    ...(p
      ? [
          { sep: true } as MenuItem,
          { label: 'Show in file explorer', icon: 'reveal', run: () => reveal(p.id) } as MenuItem,
          { label: 'Copy project path', icon: 'copy', run: () => copyText(p.path, 'Path copied') } as MenuItem,
        ]
      : []),
  ])
}

function contextMenu(e: MouseEvent) {
  if (state.view === 'code' && project.value) {
    act('code:quick-open')
    return
  }
  if (state.view === 'seats') {
    openMenu(e.currentTarget as HTMLElement, [
      { heading: 'Settings pages' },
      ...SETTINGS_TABS.map((t) => ({
        label: t.label,
        icon: t.icon,
        checked: state.settingsTab === t.id,
        run: () => openSettings(t.id),
      })),
      { sep: true },
      { heading: 'Go to' },
      ...sectionMenuItems(),
    ])
    return
  }
  const t = currentThread.value
  if (state.view === 'workspace' && t) {
    openMenu(e.currentTarget as HTMLElement, [
      { heading: t.title || 'Current thread' },
      { label: 'Rename thread', icon: 'edit', kbd: 'F2', run: () => act('thread:rename') },
      { label: 'Compact context', icon: 'collapse', disabled: t.turns === 0 || t.running, run: () => act('thread:compact') },
      { label: 'Copy title', icon: 'copy', run: () => copyText(t.title || 'New thread') },
      t.cli_session ? { label: 'Copy CLI session id', icon: 'terminal', run: () => copyText(t.cli_session, 'Session id copied') } : null,
      { sep: true },
      { heading: 'Go to' },
      ...sectionMenuItems(),
    ])
    return
  }
  openMenu(e.currentTarget as HTMLElement, [{ heading: 'Go to' }, ...sectionMenuItems()])
}

function moreMenu(e: MouseEvent) {
  const t = currentThread.value
  const contextItems: (MenuItem | false | null)[] = []
  if (state.view === 'workspace') {
    contextItems.push(
      { label: 'New thread', icon: 'new-thread', kbd: kbd('alt+n'), run: () => act('thread:new') },
      t ? { label: 'Rename thread', icon: 'edit', kbd: 'F2', run: () => act('thread:rename') } : null,
      t ? { label: 'Compact context', icon: 'collapse', disabled: t.turns === 0 || t.running, run: () => act('thread:compact') } : null,
    )
  } else if (state.view === 'code' && project.value) {
    contextItems.push({ label: 'Go to file', icon: 'search', kbd: kbd('mod+p'), run: () => act('code:quick-open') })
  } else if (state.view === 'audit') {
    contextItems.push({ label: 'Rescan usage logs', icon: 'refresh', run: () => act('audit:rescan') })
  } else if (state.view === 'memory') {
    contextItems.push({ label: 'New memory note', icon: 'save', run: () => act('memory:new') })
  }

  openMenu(e.currentTarget as HTMLElement, [
    ...(contextItems.filter(Boolean).length ? [...contextItems, { sep: true } as MenuItem] : []),
    {
      label: voiceState.liveActive ? 'End Live Voice' : 'Start Live Voice',
      icon: 'audio-lines',
      kbd: kbd('alt+v'),
      checked: voiceState.liveActive,
      run: () => (go('workspace'), nextTick(() => act('voice:live'))),
    },
    {
      label: state.view === 'code' ? 'Back to workspace' : 'Open code editor',
      icon: 'editor',
      kbd: kbd(state.view === 'code' ? 'alt+1' : 'alt+2'),
      run: toggleCodeView,
    },
    { sep: true },
    { heading: 'Right panel tabs' },
    {
      label: 'Changes (Git diff)',
      icon: 'diff',
      kbd: kbd('alt+c'),
      checked: panels.rightOpen && panels.rightActiveTab === 'changes',
      run: () => (state.view === 'browser' && go('workspace'), openRightTab('changes')),
    },
    {
      label: 'In-app Browser',
      icon: 'globe',
      kbd: kbd('alt+b'),
      checked: panels.rightOpen && panels.rightActiveTab === 'browser',
      run: () => (state.view === 'browser' && go('workspace'), openRightTab('browser')),
    },
    {
      label: 'Project Files',
      icon: 'folder',
      checked: panels.rightOpen && panels.rightActiveTab === 'files',
      run: () => (state.view === 'browser' && go('workspace'), openRightTab('files')),
    },
    { sep: true },
    { heading: 'Sections' },
    ...sectionMenuItems(),
    { sep: true },
    { heading: 'Appearance' },
    { label: 'Match system', icon: 'sun-moon', checked: theme.value === 'system', run: () => setTheme('system') },
    { label: 'Light', icon: 'sun', checked: theme.value === 'light', run: () => setTheme('light') },
    { label: 'Dark', icon: 'moon', checked: theme.value === 'dark', run: () => setTheme('dark') },
    { sep: true },
    { label: 'Keyboard shortcuts', icon: 'keyboard', kbd: kbd('mod+/'), run: () => (overlays.shortcuts = true) },
    {
      label:
        state.updates?.state === 'ready' && state.updates.latest
          ? `Restart to install v${state.updates.latest.version}`
          : state.updates?.state === 'available' && state.updates.latest
            ? `Update available (v${state.updates.latest.version})`
            : 'Check for updates…',
      icon: state.updates?.state === 'ready' ? 'refresh' : 'download',
      run: () => {
        openSettings('general')
        void checkForUpdates(false)
      },
    },
    { label: 'Copy section link', icon: 'copy', run: () => copyText(location.origin + '/#' + state.view, 'Link copied') },
    { sep: true },
    { heading: 'System & background' },
    {
      label: state.power.mode === 'always' ? 'Keep PC awake: Always' : state.power.mode === 'while_running' ? 'Keep PC awake: While running' : 'Keep PC awake: Off',
      icon: 'coffee',
      checked: state.power.awake_active,
      run: () => {
        const next = state.power.mode === 'always' ? 'while_running' : 'always'
        void updatePower({ mode: next })
      },
    },
    state.computer
      ? {
          label: state.computer.paused ? 'Resume Computer Use' : 'Emergency pause Computer Use',
          icon: state.computer.paused ? 'play' : 'stop-alert',
          danger: !state.computer.paused,
          checked: state.computer.paused,
          run: () => void toggleComputerPause(),
        }
      : null,
    hasWindowControls.value ? { label: 'Hide to system tray', icon: 'hide', run: () => void hideToTray() } : null,
    hasWindowControls.value ? { label: 'Quit Keystone', icon: 'x', danger: true, run: () => void quitApp() } : null,
  ])
}

// Fallback roving tabindex only when native HTML `focusgroup` is unavailable.
let removeRoving: (() => void) | null = null
onMounted(() => {
  const bar = barEl.value
  if (!bar || 'focusGroup' in HTMLElement.prototype) return
  const getItems = () => Array.from(bar.querySelectorAll<HTMLButtonElement>('button:not([hidden])'))
  const init = () => {
    const items = getItems()
    if (!items.length) return
    const activeIdx = Math.max(
      0,
      items.findIndex((b) => b.tabIndex === 0),
    )
    items.forEach((b, i) => (b.tabIndex = i === activeIdx ? 0 : -1))
  }
  init()
  const onFocusIn = (e: FocusEvent) => {
    const target = e.target as HTMLButtonElement | null
    const items = getItems()
    if (target && items.includes(target)) items.forEach((b) => (b.tabIndex = b === target ? 0 : -1))
  }
  const onKeyDown = (e: KeyboardEvent) => {
    const items = getItems()
    const i = items.indexOf(document.activeElement as HTMLButtonElement)
    if (i < 0) return
    const rtl = getComputedStyle(bar).direction === 'rtl'
    let next = -1
    if (e.key === 'ArrowRight') next = (i + (rtl ? -1 : 1) + items.length) % items.length
    else if (e.key === 'ArrowLeft') next = (i + (rtl ? 1 : -1) + items.length) % items.length
    else if (e.key === 'Home') next = 0
    else if (e.key === 'End') next = items.length - 1
    else return
    e.preventDefault()
    items[next].focus()
  }
  bar.addEventListener('focusin', onFocusIn)
  bar.addEventListener('keydown', onKeyDown)
  removeRoving = () => {
    bar.removeEventListener('focusin', onFocusIn)
    bar.removeEventListener('keydown', onKeyDown)
  }
})
onBeforeUnmount(() => removeRoving?.())
</script>

<template>
  <header
    ref="barEl"
    class="topbar"
    :class="{ 'mac-chrome': hasWindowControls && isMac }"
    role="toolbar"
    focusgroup="toolbar wrap"
    aria-label="Workspace navigation"
    @mousedown="onDragMouseDown"
  >
    <div class="tb-left" :class="{ aligned: sideAligned }" role="group" aria-label="Navigation">
      <button
        type="button"
        class="tb-btn tb-brand"
        aria-label="Keystone menu"
        aria-haspopup="menu"
        v-tip.bottom="'Keystone menu'"
        @click="brandMenu"
      >
        <span class="tb-mark-wrap">
          <KeystoneMark :size="18" />
          <span v-if="running && state.view !== 'workspace'" class="tb-live" :title="running + ' running'"></span>
        </span>
        <Icon name="down" :size="12" class="tb-chev" />
      </button>

      <button
        type="button"
        class="tb-btn"
        :aria-label="sideTipLabel"
        :aria-pressed="sideActive"
        v-tip.bottom="sideTip"
        @click="onToggleSide"
      >
        <Icon name="sidebar" :size="16" />
      </button>

      <button
        type="button"
        class="tb-btn"
        :aria-label="backTargetLabel ? 'Back to ' + backTargetLabel : 'Back'"
        :aria-disabled="!canGoBack ? 'true' : undefined"
        v-tip.bottom="(backTargetLabel ? 'Back to ' + backTargetLabel : 'Back') + '  ' + kbd('alt+←')"
        @click="canGoBack && goBack()"
      >
        <Icon name="arrow-left" :size="15" />
      </button>

      <button
        type="button"
        class="tb-btn"
        :aria-label="forwardTargetLabel ? 'Forward to ' + forwardTargetLabel : 'Forward'"
        :aria-disabled="!canGoForward ? 'true' : undefined"
        v-tip.bottom="(forwardTargetLabel ? 'Forward to ' + forwardTargetLabel : 'Forward') + '  ' + kbd('alt+→')"
        @click="canGoForward && goForward()"
      >
        <Icon name="arrow" :size="15" />
      </button>

      <button
        type="button"
        class="tb-btn"
        aria-label="Search commands, projects and threads"
        v-tip.bottom="'Search  ' + kbd('mod+k')"
        @click="overlays.palette = true"
      >
        <Icon name="search" :size="15" />
      </button>
    </div>

    <div class="tb-crumb" role="group" aria-label="Current location">
      <template v-if="project || state.view === 'workspace'">
        <button
          type="button"
          class="crumb-btn crumb-proj truncate"
          aria-haspopup="menu"
          v-tip.bottom="'Switch workspace'"
          @click="projectMenu"
        >
          {{ project ? project.name : 'General' }}
        </button>
        <span class="crumb-sep" aria-hidden="true">/</span>
        <button
          type="button"
          class="crumb-btn crumb-title truncate"
          :aria-haspopup="state.view === 'code' ? undefined : 'menu'"
          v-tip.bottom="state.view === 'code' ? 'Go to file  ' + kbd('mod+p') : crumbTitle"
          @click="contextMenu"
        >
          <span v-if="crumbRunning" class="dot live crumb-dot" aria-hidden="true"></span>
          <span v-else-if="crumbDirty" class="crumb-dirty" aria-hidden="true"></span>
          <span class="truncate">{{ crumbTitle }}</span>
        </button>
      </template>
      <template v-else>
        <button type="button" class="crumb-btn crumb-proj" aria-haspopup="menu" @click="brandMenu">Keystone</button>
        <span class="crumb-sep" aria-hidden="true">/</span>
        <button type="button" class="crumb-btn crumb-title truncate" aria-haspopup="menu" @click="contextMenu">
          {{ currentSection.label }}
        </button>
      </template>
    </div>

    <div class="tb-spacer" aria-hidden="true"></div>

    <div class="tb-right" role="group" aria-label="Workspace panels and actions">
      <button
        v-if="voiceState.liveActive"
        type="button"
        class="tb-btn tb-voice active"
        aria-label="Live Voice active in thread"
        aria-pressed="true"
        v-tip.bottom="'End Live Voice  ' + kbd('alt+v')"
        @click="go('workspace'), nextTick(() => act('voice:live'))"
      >
        <span class="dot live tb-voice-dot" aria-hidden="true"></span>
        <Icon name="audio-lines" :size="14" />
        <span class="tb-voice-lbl">Live</span>
      </button>

      <button
        v-if="state.computer?.paused"
        type="button"
        class="tb-btn tb-voice active"
        aria-label="Computer Use is paused"
        v-tip.bottom="'Computer Use paused — click to resume'"
        @click="toggleComputerPause(false)"
      >
        <Icon name="stop-alert" :size="13" />
        <span class="tb-voice-lbl">CU paused</span>
      </button>

      <button
        v-if="state.updates?.state === 'ready' && state.updates.latest"
        type="button"
        class="tb-btn tb-update ready"
        :aria-label="'Restart to install Keystone v' + state.updates.latest.version"
        v-tip.bottom="'Verified update ready — click to restart & install v' + state.updates.latest.version"
        @click="applyUpdateNow()"
      >
        <Icon name="refresh" :size="13" />
        <span class="tb-voice-lbl">Restart · v{{ state.updates.latest.version }}</span>
      </button>

      <button
        v-else-if="state.updates?.state === 'available' && state.updates.latest"
        type="button"
        class="tb-btn tb-update"
        :aria-label="'Update Keystone to v' + state.updates.latest.version"
        v-tip.bottom="'Keystone v' + state.updates.latest.version + ' available — click to download'"
        @click="downloadUpdate()"
      >
        <Icon name="download" :size="13" />
        <span class="tb-voice-lbl">Update v{{ state.updates.latest.version }}</span>
      </button>

      <button
        v-else-if="state.updates?.state === 'downloading'"
        type="button"
        class="tb-btn tb-update"
        aria-label="Downloading update"
        v-tip.bottom="'Downloading Keystone update (' + state.updates.percent + '%) — click for details'"
        @click="openSettings('general')"
      >
        <Icon name="download" :size="13" />
        <span class="tb-voice-lbl num">{{ state.updates.percent }}%</span>
      </button>

      <button
        v-if="state.power.awake_active"
        type="button"
        class="tb-btn tb-awake"
        aria-label="Keeping computer awake"
        v-tip.bottom="'Keeping computer awake (runs even when locked) — click for power settings'"
        @click="openSettings('general')"
      >
        <Icon name="coffee" :size="13" />
      </button>

      <UsagePill />

      <div class="tb-cluster" role="group" aria-label="Panels">
        <button
          type="button"
          class="tb-btn tb-seg"
          :aria-label="panels.terminal ? 'Hide bottom panel' : 'Show bottom panel'"
          :aria-pressed="panels.terminal"
          v-tip.bottom="(panels.terminal ? 'Hide bottom panel  ' : 'Show bottom panel (Terminal, Console, Output)  ') + kbd('mod+`')"
          @click="toggleTerminal"
        >
          <Icon name="panel-bottom" :size="14" />
        </button>

        <button
          type="button"
          class="tb-btn tb-seg"
          :aria-label="panels.rightOpen && state.view !== 'browser' ? 'Hide right panel' : 'Show right panel'"
          :aria-pressed="panels.rightOpen && state.view !== 'browser'"
          v-tip.bottom="(panels.rightOpen && state.view !== 'browser' ? 'Hide right panel  ' : 'Show right panel (Changes, Browser, Files, Style System)  ') + kbd('alt+r')"
          @click="onToggleRightPanel"
        >
          <Icon name="panel-right" :size="14" />
        </button>
      </div>

      <button
        type="button"
        class="tb-btn tb-more"
        aria-label="More options"
        aria-haspopup="menu"
        v-tip.bottom="'More options'"
        @click="moreMenu"
      >
        <Icon name="more-vertical" :size="14" />
      </button>
    </div>

    <div v-if="hasWindowControls && !isMac" class="tb-win" role="group" aria-label="Window controls">
      <button type="button" class="win-btn" aria-label="Minimize" @click="minimizeWindow">
        <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true">
          <path d="M1.2 5.5h8.6" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" />
        </svg>
      </button>
      <button type="button" class="win-btn" :aria-label="isMaximized ? 'Restore' : 'Maximize'" @click="toggleMaximizeWindow">
        <svg v-if="isMaximized" width="11" height="11" viewBox="0 0 11 11" fill="none" aria-hidden="true">
          <rect x="1.5" y="3.2" width="6.2" height="6.2" rx="0.9" stroke="currentColor" stroke-width="1.15" />
          <path d="M3.4 3.2V2.1a.9.9 0 0 1 .9-.9h4.6a.9.9 0 0 1 .9.9v4.6a.9.9 0 0 1-.9.9H7.7" stroke="currentColor" stroke-width="1.15" />
        </svg>
        <svg v-else width="11" height="11" viewBox="0 0 11 11" fill="none" aria-hidden="true">
          <rect x="1.6" y="1.6" width="7.8" height="7.8" rx="1" stroke="currentColor" stroke-width="1.15" />
        </svg>
      </button>
      <button type="button" class="win-btn win-close" aria-label="Close" @click="closeWindow">
        <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true">
          <path d="M2 2l7 7M9 2l-7 7" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
        </svg>
      </button>
    </div>
  </header>
</template>

<style scoped>
.topbar {
  container: topbar / inline-size;
  display: flex;
  align-items: center;
  height: 40px;
  min-width: 0;
  overflow: hidden;
  padding: 0 8px 0 10px;
  background: var(--topbar);
  color: var(--topbar-muted);
  user-select: none;
  flex: none;
}
/* Reserve space for native macOS traffic lights when using TitleBarStyle::Overlay */
.topbar.mac-chrome {
  padding-left: 78px;
}

.tb-left,
.tb-right,
.tb-win {
  display: flex;
  align-items: center;
  flex: none;
}
.tb-left {
  gap: 2px;
  padding-right: 10px;
  width: min(174px, 24cqi);
  transition: width var(--panel-dur) var(--panel-ease);
}
.tb-left.aligned {
  width: min(310px, 30cqi);
}
.tb-right {
  gap: 4px;
}
.tb-cluster {
  display: inline-flex;
  align-items: center;
  gap: 1px;
  padding: 2px;
  border-radius: 7px;
  border: 1px solid var(--topbar-line);
  background: color-mix(in srgb, var(--topbar-ink) 4%, transparent);
}
.tb-seg {
  min-inline-size: 24px;
  min-block-size: 22px;
  padding: 0 4px;
  border-radius: 5px;
}
.tb-more {
  min-inline-size: 26px;
  min-block-size: 26px;
  padding: 0 4px;
}

.tb-btn {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-inline-size: 28px;
  min-block-size: 28px;
  padding: 0 6px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  color: var(--topbar-muted);
  cursor: pointer;
}
.tb-brand {
  gap: 4px;
  padding: 0 6px 0 7px;
  margin-right: 4px;
}
.tb-mark-wrap {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.tb-chev {
  color: var(--topbar-dim);
}
.tb-live {
  position: absolute;
  top: -2px;
  right: -3px;
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--accent);
  box-shadow: 0 0 0 2px var(--topbar);
  animation: pulse 1.2s ease-in-out infinite;
}

.tb-btn[aria-disabled='true'] {
  color: var(--topbar-dim);
  opacity: 0.45;
  cursor: default;
}
.tb-btn[aria-pressed='true'] {
  background: var(--topbar-on);
  color: var(--topbar-ink);
  border-color: color-mix(in srgb, var(--topbar-ink) 14%, transparent);
}
.tb-btn:active:not([aria-disabled='true']) {
  transform: scale(0.95);
}
.tb-voice {
  gap: 5px;
}
.tb-voice.active {
  color: var(--accent-strong);
  background: var(--accent-wash);
  border-color: color-mix(in srgb, var(--accent) 40%, transparent);
}
.tb-voice-dot {
  width: 6px;
  height: 6px;
}
.tb-voice-lbl {
  font-size: 12px;
  font-weight: 600;
}
.tb-awake {
  color: var(--good);
  min-inline-size: 24px;
  padding: 0 5px;
}

.tb-crumb {
  display: flex;
  align-items: center;
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  gap: 2px;
  font-size: 13px;
  line-height: 1.2;
}
.crumb-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  max-width: 320px;
  min-block-size: 26px;
  padding: 0 6px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  font-size: 13px;
  font-weight: 500;
  letter-spacing: -0.005em;
  cursor: pointer;
}
.crumb-proj {
  color: var(--topbar-muted);
  max-width: 190px;
}
.crumb-title {
  color: var(--topbar-ink);
  max-width: 360px;
}
.crumb-sep {
  color: var(--topbar-dim);
  font-size: 13px;
  padding: 0 1px;
  flex: none;
}
.crumb-dot {
  width: 6px;
  height: 6px;
}
.crumb-dirty {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--accent);
  flex: none;
}

.tb-spacer {
  flex: 0 1 24px;
  min-width: 6px;
  height: 100%;
}

.tb-win {
  gap: 2px;
  margin-left: 8px;
  padding-left: 8px;
  border-left: 1px solid var(--topbar-line);
}
.win-btn {
  display: inline-grid;
  place-items: center;
  min-inline-size: 30px;
  min-block-size: 28px;
  padding: 0;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  color: var(--topbar-muted);
  cursor: pointer;
}

@media (hover: hover) {
  .tb-btn:hover:not([aria-disabled='true']) {
    background: var(--topbar-hover);
    color: var(--topbar-ink);
  }
  .tb-brand:hover .tb-chev {
    color: var(--topbar-ink);
  }
  .tb-brand:hover :deep(.wedge) {
    animation: brand-nudge 420ms var(--ease-spring);
  }
  .crumb-btn:hover {
    background: var(--topbar-hover);
    color: var(--topbar-ink);
  }
  .win-btn:hover {
    background: var(--topbar-hover);
    color: var(--topbar-ink);
  }
  .win-btn.win-close:hover {
    background: var(--danger);
    color: #fff;
  }
}

@media (prefers-reduced-motion: no-preference) {
  .tb-btn,
  .crumb-btn,
  .win-btn {
    transition:
      background-color var(--t-fast) ease,
      border-color var(--t-fast) ease,
      color var(--t-fast) ease,
      transform var(--t-fast) ease;
  }
}

@keyframes brand-nudge {
  40% {
    transform: translateY(-8px);
  }
}

@container topbar (inline-size < 920px) {
  .tb-left,
  .tb-left.aligned {
    width: auto;
    padding-right: 6px;
  }
  .tb-voice-lbl {
    display: none;
  }
  .crumb-proj {
    max-width: 120px;
  }
  .crumb-title {
    max-width: 200px;
  }
}
@container topbar (inline-size < 680px) {
  .crumb-proj,
  .crumb-sep {
    display: none;
  }
  .crumb-title {
    max-width: 140px;
  }
}
@media (max-width: 780px) {
  .tb-left,
  .tb-left.aligned {
    width: auto;
  }
  .crumb-proj {
    max-width: 110px;
  }
  .crumb-title {
    max-width: 180px;
  }
}

@media (pointer: coarse) {
  .tb-btn,
  .win-btn {
    min-inline-size: 36px;
    min-block-size: 36px;
  }
}

@media (forced-colors: active) {
  .tb-btn[aria-pressed='true'] {
    border-color: Highlight;
    color: Highlight;
  }
  .tb-win {
    border-left-color: ButtonText;
  }
}

@media (prefers-reduced-motion: reduce) {
  .tb-brand:hover :deep(.wedge),
  .tb-live {
    animation: none;
  }
}

.tb-update {
  gap: 5px;
  padding: 0 8px;
  border: 1px solid color-mix(in srgb, var(--accent) 40%, transparent);
  background: color-mix(in srgb, var(--accent) 12%, transparent);
  color: var(--topbar-ink);
  font-size: 11.5px;
  font-weight: 500;
}

.tb-update.ready {
  border-color: color-mix(in srgb, var(--good) 45%, transparent);
  background: color-mix(in srgb, var(--good) 15%, transparent);
}
</style>
