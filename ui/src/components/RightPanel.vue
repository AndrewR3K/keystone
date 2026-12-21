<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { go, project, state } from '../store'
import {
  ALL_RIGHT_TABS,
  act,
  onAct,
  closeRightTab,
  kbd,
  openMenu,
  openProjectPicker,
  openRightTab,
  panels,
  setRightOpen,
  setRightWidth,
  type MenuItem,
  type RightTabId,
} from '../ui'
import { browserVisible, syncNativeBrowser } from '../browserBridge'
import { dbg } from '../debug'
import Browser from '../views/Browser.vue'
import ChangesPanel from './ChangesPanel.vue'
import DebugPanel from './DebugPanel.vue'
import DesignSystemEditor from './DesignSystemEditor.vue'
import ExtensionsPanel from './ExtensionsPanel.vue'
import FileTree from './FileTree.vue'
import Icon from './Icon.vue'

const dockEl = ref<HTMLElement | null>(null)
const parentWidth = ref(typeof window !== 'undefined' ? Math.max(640, window.innerWidth - 48) : 1312)
let parentObserver: ResizeObserver | null = null

function measureParent() {
  const pw = dockEl.value?.parentElement?.getBoundingClientRect().width
  if (pw && pw > 200) {
    parentWidth.value = Math.round(pw)
  } else if (typeof window !== 'undefined') {
    parentWidth.value = Math.max(640, window.innerWidth - 48)
  }
}

onMounted(() => {
  measureParent()
  window.addEventListener('resize', measureParent)
  const par = dockEl.value?.parentElement
  if (par && typeof ResizeObserver !== 'undefined') {
    parentObserver = new ResizeObserver(measureParent)
    parentObserver.observe(par)
  }
  offDesignReload = onAct('design:reload', () => {
    nextTick(() => designEditorRef.value?.reload())
  })
})

// Keep the chat column comfortable even when reopening on a smaller window (without overwriting the user's saved wide width).
const sidebarReserve = computed(() => (state.view === 'workspace' && panels.wsSide ? 248 : 0))
const maxRightWidth = computed(() => {
  const avail = parentWidth.value - sidebarReserve.value
  // Always reserve comfortable room for the chat composer (440px on standard/wide windows, 360px on narrow windows).
  const minMain = avail >= 860 ? 440 : 360
  return Math.max(300, Math.round(avail - minMain))
})
const effectiveRightWidth = computed(() => Math.min(panels.rightWidth, maxRightWidth.value))

const isFullBrowser = computed(() => state.view === 'browser')
const isExpanded = computed(() => isFullBrowser.value || (panels.rightOpen && panels.rightTabs.length > 0))

// Lazy-mount each tab on first activation and keep alive so Browser WebView2, diffs, and scroll state survive switching.
const browserSeen = ref(false)
const changesSeen = ref(false)
const filesSeen = ref(false)
const designSeen = ref(false)
const debugSeen = ref(false)
const extSeen = ref(false)
const designEditorRef = ref<InstanceType<typeof DesignSystemEditor> | null>(null)
let offDesignReload: (() => void) | null = null

watch(
  [() => state.view, () => panels.rightOpen, () => panels.rightActiveTab, browserVisible],
  ([v, open, tab, bv]) => {
    if (v === 'browser' || bv || (open && tab === 'browser')) browserSeen.value = true
    if (open && tab === 'changes') changesSeen.value = true
    if (open && tab === 'files') filesSeen.value = true
    if (open && tab === 'design') designSeen.value = true
    if (open && tab === 'debug') debugSeen.value = true
    if (open && tab === 'extensions') extSeen.value = true
  },
  { immediate: true },
)

// Track transition state so the native WebView2 child hides cleanly during the 220ms open/close slide and snaps into final bounds at transitionend.
let transitionTimer = 0
watch(
  [isExpanded, isFullBrowser],
  () => {
    if (panels.rightDragging) return
    panels.rightTransitioning = true
    window.clearTimeout(transitionTimer)
    transitionTimer = window.setTimeout(() => {
      panels.rightTransitioning = false
      void syncNativeBrowser()
    }, 250)
  },
)

function onTransitionEnd(e: TransitionEvent) {
  if (e.propertyName !== 'width') return
  window.clearTimeout(transitionTimer)
  panels.rightTransitioning = false
  void syncNativeBrowser()
}

onBeforeUnmount(() => {
  window.clearTimeout(transitionTimer)
  panels.rightTransitioning = false
  window.removeEventListener('resize', measureParent)
  parentObserver?.disconnect()
  parentObserver = null
  offDesignReload?.()
  offDesignReload = null
})

function startResize(e: PointerEvent) {
  const target = e.currentTarget as HTMLElement | null
  try {
    target?.setPointerCapture(e.pointerId)
  } catch {
    /* ignore */
  }
  const startX = e.clientX
  const renderedW = dockEl.value?.getBoundingClientRect().width
  const startW = renderedW && renderedW > 0 ? Math.round(renderedW) : effectiveRightWidth.value
  measureParent()
  const maxW = maxRightWidth.value
  panels.rightDragging = true
  panels.browserDragging = true
  const move = (ev: PointerEvent) => {
    setRightWidth(startW + (startX - ev.clientX), maxW)
  }
  const up = () => {
    try {
      if (target?.hasPointerCapture(e.pointerId)) target.releasePointerCapture(e.pointerId)
    } catch {
      /* ignore */
    }
    panels.rightDragging = false
    panels.browserDragging = false
    window.removeEventListener('pointermove', move)
    window.removeEventListener('pointerup', up)
    window.removeEventListener('pointercancel', up)
    void syncNativeBrowser()
  }
  window.addEventListener('pointermove', move)
  window.addEventListener('pointerup', up)
  window.addEventListener('pointercancel', up)
}
function resizeKey(e: KeyboardEvent) {
  if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return
  e.preventDefault()
  measureParent()
  setRightWidth(effectiveRightWidth.value + (e.key === 'ArrowLeft' ? 28 : -28), maxRightWidth.value)
}
function resetWidth() {
  measureParent()
  setRightWidth(Math.min(Math.round((parentWidth.value - sidebarReserve.value) * 0.45), maxRightWidth.value))
}

function tabMeta(id: RightTabId) {
  return ALL_RIGHT_TABS.find((t) => t.id === id) || ALL_RIGHT_TABS[0]
}
function tabBadge(id: RightTabId): number {
  if (id === 'changes') return panels.changesCount
  if (id === 'browser') return panels.browserCommentCount
  if (id === 'debug') return dbg.breakpoints.length
  return 0
}

function addTabMenu(e: MouseEvent) {
  const items: MenuItem[] = [
    { heading: 'Right panel tabs' },
    ...ALL_RIGHT_TABS.map((t) => ({
      label: t.label,
      icon: t.icon,
      hint: panels.rightTabs.includes(t.id) ? (panels.rightActiveTab === t.id ? 'Active' : 'Open') : t.desc,
      checked: panels.rightTabs.includes(t.id) && panels.rightActiveTab === t.id,
      run: () => openRightTab(t.id),
    })),
  ]
  openMenu(e.currentTarget as HTMLElement, items)
}

function openFileInEditor(path: string) {
  go('code')
  nextTick(() => act('code:open', path))
}

const dockStyle = computed(() => {
  if (isFullBrowser.value) return undefined
  return {
    '--rp-w': `${effectiveRightWidth.value}px`,
    '--rp-max-w': `${maxRightWidth.value}px`,
  }
})
</script>

<template>
  <aside
    ref="dockEl"
    class="right-dock"
    :class="{
      open: isExpanded,
      full: isFullBrowser,
      dragging: panels.rightDragging,
    }"
    :style="dockStyle"
    :inert="!isExpanded"
    aria-label="Workspace right panel"
    @transitionend="onTransitionEnd"
  >
    <div
      v-if="!isFullBrowser && isExpanded"
      class="rp-resize"
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize right panel"
      tabindex="0"
      @pointerdown.prevent="startResize"
      @keydown="resizeKey"
      @dblclick="resetWidth"
    ></div>

    <div class="rp-inner">
      <!-- Codex-style panel tab strip (hidden when Browser is expanded to full-page view) -->
      <header v-if="!isFullBrowser" class="rp-bar">
        <div class="rp-tabs" role="tablist" aria-label="Right panel tabs">
          <button
            v-for="id in panels.rightTabs"
            :key="id"
            type="button"
            role="tab"
            class="rp-tab"
            :class="{ on: panels.rightActiveTab === id }"
            :aria-selected="panels.rightActiveTab === id"
            @click="openRightTab(id)"
            @auxclick.middle.prevent="closeRightTab(id)"
          >
            <Icon :name="tabMeta(id).icon" :size="13" />
            <span class="truncate">{{ tabMeta(id).label }}</span>
            <span v-if="tabBadge(id) > 0" class="rp-badge num">{{ tabBadge(id) }}</span>
            <span
              class="rp-x"
              role="button"
              :aria-label="'Close ' + tabMeta(id).label + ' tab'"
              @click.stop="closeRightTab(id)"
            >
              <Icon name="x" :size="11" />
            </span>
          </button>

          <button
            type="button"
            v-tip.bottom="'Open or add a right panel tab'"
            class="icon-btn rp-add"
            aria-label="Add right panel tab"
            aria-haspopup="menu"
            @click="addTabMenu"
          >
            <Icon name="plus" :size="14" />
          </button>
        </div>

        <div class="rp-acts">
          <button
            v-if="panels.rightActiveTab === 'browser'"
            type="button"
            v-tip.bottom="'Expand browser to full view'"
            class="icon-btn"
            aria-label="Expand browser full view"
            @click="go('browser')"
          >
            <Icon name="maximize" :size="13" />
          </button>
          <button
            type="button"
            v-tip.bottom="'Hide right panel  ' + kbd('alt+r')"
            class="icon-btn"
            aria-label="Hide right panel"
            @click="setRightOpen(false)"
          >
            <Icon name="x" :size="14" />
          </button>
        </div>
      </header>

      <!-- Tab panes -->
      <div class="rp-body">
        <div v-if="browserSeen" v-show="isFullBrowser || panels.rightActiveTab === 'browser'" class="rp-pane">
          <Browser :docked="!isFullBrowser" />
        </div>

        <div v-if="changesSeen" v-show="!isFullBrowser && panels.rightActiveTab === 'changes'" class="rp-pane">
          <ChangesPanel :active="!isFullBrowser && isExpanded && panels.rightActiveTab === 'changes'" />
        </div>

        <div v-if="debugSeen" v-show="!isFullBrowser && panels.rightActiveTab === 'debug'" class="rp-pane">
          <DebugPanel :active="!isFullBrowser && isExpanded && panels.rightActiveTab === 'debug'" />
        </div>

        <div v-if="extSeen" v-show="!isFullBrowser && panels.rightActiveTab === 'extensions'" class="rp-pane">
          <ExtensionsPanel :active="!isFullBrowser && isExpanded && panels.rightActiveTab === 'extensions'" />
        </div>

        <div v-if="designSeen" v-show="!isFullBrowser && panels.rightActiveTab === 'design'" class="rp-pane rp-design">
          <div v-if="!project" class="rp-empty">
            <Icon name="palette" :size="22" class="faint" />
            <strong>No project open</strong>
            <p class="small muted">Open a project folder to learn and edit its Style System (<span class="mono">DESIGN.md</span>).</p>
            <button type="button" class="btn sm primary" @click="openProjectPicker('open')"><Icon name="folder-plus" :size="13" /> Open project</button>
          </div>
          <div v-else class="rp-design-scroll">
            <DesignSystemEditor
              ref="designEditorRef"
              :project-id="project.id"
              compact
              @saved="act('design:saved')"
            />
          </div>
        </div>

        <div v-if="filesSeen" v-show="!isFullBrowser && panels.rightActiveTab === 'files'" class="rp-pane rp-files">
          <div v-if="!project" class="rp-empty">
            <Icon name="folder" :size="22" class="faint" />
            <strong>No project open</strong>
            <p class="small muted">Open a project folder to browse its files beside chat.</p>
            <button type="button" class="btn sm primary" @click="openProjectPicker('open')"><Icon name="folder-plus" :size="13" /> Open project</button>
          </div>
          <template v-else>
            <div class="rp-files-head small">
              <Icon name="folder" :size="13" class="faint" />
              <strong class="truncate">{{ project.name }}</strong>
              <span class="grow"></span>
              <button type="button" class="btn sm quiet" @click="go('code')">Open editor</button>
            </div>
            <FileTree
              :project="project"
              current=""
              :visible="!isFullBrowser && isExpanded && panels.rightActiveTab === 'files'"
              @open="openFileInEditor"
            />
          </template>
        </div>
      </div>
    </div>
  </aside>
</template>

<style scoped>
.right-dock {
  position: relative;
  display: flex;
  flex-direction: row;
  flex: none;
  width: 0;
  max-width: var(--rp-max-w, calc(100% - 360px));
  min-width: 0;
  min-height: 0;
  height: 100%;
  background: var(--page);
  overflow: hidden;
  transition: width var(--panel-dur) var(--panel-ease);
}
.right-dock.open {
  width: var(--rp-w, 520px);
}
.right-dock.dragging {
  transition: none;
}
.right-dock.full {
  flex: 1;
  width: auto !important;
  min-width: 0;
  max-width: none;
  transition: none;
}
.rp-inner {
  display: flex;
  flex-direction: column;
  flex: 1 1 0;
  height: 100%;
  min-width: 0;
  min-height: 0;
  opacity: 0;
  transform: translateX(10px);
  transition:
    opacity var(--panel-dur) var(--panel-ease),
    transform var(--panel-dur) var(--panel-ease);
}
.right-dock.open .rp-inner,
.right-dock.full .rp-inner {
  opacity: 1;
  transform: translateX(0);
}
.right-dock.dragging .rp-inner,
.right-dock.full .rp-inner {
  transition: none;
}
/* Dedicated full-height flex sash column so the native WebView2 child window never overlaps or clips it. */
.rp-resize {
  position: relative;
  flex: none;
  width: 6px;
  height: 100%;
  background: var(--page);
  z-index: 25;
  cursor: col-resize;
  touch-action: none;
}
.rp-resize::before {
  content: '';
  position: absolute;
  top: 0;
  bottom: 0;
  left: 0;
  width: 1px;
  background: var(--line);
  transition:
    width var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.rp-resize:hover::before,
.rp-resize:focus-visible::before,
.right-dock.dragging .rp-resize::before {
  width: 4px;
  background: color-mix(in srgb, var(--accent) 82%, transparent);
}
.rp-resize:focus-visible {
  outline: 0;
}
.rp-bar {
  flex: none;
  display: flex;
  align-items: center;
  gap: 6px;
  height: 36px;
  padding: 0 8px;
  background: var(--page);
  border-bottom: 1px solid var(--line);
}
.rp-tabs {
  display: flex;
  align-items: center;
  gap: 3px;
  flex: 1;
  min-width: 0;
  overflow-x: auto;
}
.rp-tabs::-webkit-scrollbar {
  display: none;
}
.rp-tab {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 26px;
  max-width: 168px;
  padding: 0 5px 0 9px;
  border: 1px solid transparent;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  flex: none;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease,
    border-color var(--t-fast) ease;
}
.rp-tab:hover {
  background: var(--hover);
  color: var(--ink);
}
.rp-tab.on {
  background: var(--surface);
  border-color: var(--line);
  color: var(--ink);
  font-weight: 600;
}
.rp-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 16px;
  height: 16px;
  padding: 0 4px;
  border-radius: 99px;
  background: var(--accent-wash);
  color: var(--accent-strong);
  font-size: 10.5px;
  font-weight: 700;
}
.rp-x {
  display: inline-grid;
  place-items: center;
  width: 17px;
  height: 17px;
  border-radius: 4px;
  opacity: 0.45;
  transition:
    opacity var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.rp-tab:hover .rp-x,
.rp-tab.on .rp-x {
  opacity: 0.85;
}
.rp-x:hover {
  opacity: 1 !important;
  background: var(--hover);
}
.rp-add {
  width: 24px;
  height: 24px;
  flex: none;
}
.rp-acts {
  display: flex;
  align-items: center;
  gap: 2px;
  flex: none;
}
.rp-acts .icon-btn {
  width: 26px;
  height: 26px;
}
.rp-body {
  position: relative;
  flex: 1;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
}
.rp-pane {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
}
.rp-files {
  background: var(--surface);
}
.rp-design {
  background: var(--page);
}
.rp-design-scroll {
  flex: 1 1 0;
  min-height: 0;
  overflow-y: auto;
  overscroll-behavior: contain;
  padding: 12px 14px 20px;
}
.rp-files-head {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 36px;
  padding: 0 10px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
  flex: none;
}
.rp-empty {
  display: grid;
  justify-items: center;
  align-content: center;
  gap: 8px;
  flex: 1;
  padding: 28px 24px;
  text-align: center;
}
.grow {
  flex: 1;
}
</style>
