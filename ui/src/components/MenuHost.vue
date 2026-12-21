<script setup lang="ts">
// Draws the one open menu (right-click or dropdown). Arrow keys, Home/End, type-ahead, Enter, Esc.
import { nextTick, onBeforeUnmount, ref, watch } from 'vue'
import { menu, closeMenu, type MenuItem } from '../ui'
import Icon from './Icon.vue'

const el = ref<HTMLElement | null>(null)
const pos = ref({ x: 0, y: 0, origin: 'top left' })
const active = ref(-1)
let typed = ''
let typedAt = 0

type Action = Extract<MenuItem, { label: string }>
const isAction = (it: MenuItem): it is Action => 'label' in it
const usable = (i: number) => {
  const it = menu.items[i]
  return it && isAction(it) && !it.disabled
}
function move(dir: 1 | -1, from = active.value) {
  const n = menu.items.length
  for (let step = 1; step <= n; step++) {
    const i = (((from + dir * step) % n) + n) % n
    if (usable(i)) {
      active.value = i
      return
    }
  }
}
function run(i: number) {
  const it = menu.items[i]
  if (!it || !isAction(it) || it.disabled) return
  closeMenu(true)
  it.run?.()
}
function onKey(e: KeyboardEvent) {
  if (e.key === 'ArrowDown') move(1)
  else if (e.key === 'ArrowUp') move(-1, active.value < 0 ? 0 : active.value)
  else if (e.key === 'Home') move(1, -1)
  else if (e.key === 'End') move(-1, 0)
  else if (e.key === 'Enter' || e.key === ' ') run(active.value)
  else if (e.key === 'Escape' || e.key === 'Tab') closeMenu(true)
  else if (e.key.length === 1) {
    const now = Date.now()
    typed = now - typedAt > 600 ? e.key : typed + e.key
    typedAt = now
    const i = menu.items.findIndex((it, idx) => usable(idx) && (it as Action).label.toLowerCase().startsWith(typed.toLowerCase()))
    if (i >= 0) active.value = i
    return
  } else return
  e.preventDefault()
  e.stopPropagation()
}

function dismiss(e: Event) {
  if (el.value && e.target instanceof Node && el.value.contains(e.target)) return
  closeMenu(false)
}
const off = () => closeMenu(false)

function onWindowKey(e: KeyboardEvent) {
  if (!menu.open) return
  if (e.key === 'Escape') {
    e.preventDefault()
    e.stopPropagation()
    closeMenu(true)
  }
}

watch(
  () => menu.open,
  async (open) => {
    if (!open) {
      window.removeEventListener('pointerdown', dismiss, true)
      window.removeEventListener('wheel', dismiss, true)
      window.removeEventListener('keydown', onWindowKey, true)
      window.removeEventListener('resize', off)
      window.removeEventListener('blur', off)
      return
    }
    active.value = -1
    pos.value = { x: menu.x, y: menu.y, origin: 'top left' }
    await nextTick()
    const m = el.value
    if (!m) return
    // Keep the whole menu on screen; flip above or to the left when there is no room.
    const w = m.offsetWidth
    const h = m.offsetHeight
    let x = menu.x
    let y = menu.y
    let ox = 'left'
    let oy = 'top'
    if (x + w > window.innerWidth - 8) {
      x = Math.max(8, menu.anchored ? window.innerWidth - w - 8 : menu.x - w)
      ox = 'right'
    }
    if (y + h > window.innerHeight - 8) {
      y = Math.max(8, menu.anchored ? menu.anchorTop - h - 4 : menu.y - h)
      oy = 'bottom'
    }
    pos.value = { x, y, origin: `${oy} ${ox}` }
    m.focus()
    window.addEventListener('pointerdown', dismiss, true)
    window.addEventListener('wheel', dismiss, true)
    window.addEventListener('keydown', onWindowKey, true)
    window.addEventListener('resize', off)
    window.addEventListener('blur', off)
  },
)
onBeforeUnmount(() => {
  window.removeEventListener('pointerdown', dismiss, true)
  window.removeEventListener('wheel', dismiss, true)
  window.removeEventListener('keydown', onWindowKey, true)
  window.removeEventListener('resize', off)
  window.removeEventListener('blur', off)
})
</script>

<template>
  <Teleport to="body">
    <Transition name="menu">
      <div
        v-if="menu.open"
        ref="el"
        class="ctx"
        role="menu"
        tabindex="-1"
        :style="{ left: pos.x + 'px', top: pos.y + 'px', minWidth: Math.max(200, menu.minWidth) + 'px', transformOrigin: pos.origin }"
        @keydown="onKey"
        @contextmenu.prevent
      >
        <template v-for="(it, i) in menu.items" :key="i">
          <hr v-if="'sep' in it" />
          <div v-else-if="'heading' in it" class="ctx-head">{{ it.heading }}</div>
          <button
            v-else
            class="ctx-row"
            :class="{ active: i === active, danger: it.danger }"
            role="menuitem"
            :disabled="it.disabled"
            tabindex="-1"
            @mouseenter="active = it.disabled ? -1 : i"
            @mouseleave="active = -1"
            @click="run(i)"
          >
            <span class="ctx-ico">
              <Icon v-if="it.checked" name="check" :size="15" />
              <Icon v-else-if="it.icon" :name="it.icon" :size="15" />
            </span>
            <span class="ctx-label truncate">{{ it.label }}</span>
            <span v-if="it.hint" class="ctx-hint truncate">{{ it.hint }}</span>
            <span v-if="it.kbd" class="ctx-kbd">{{ it.kbd }}</span>
          </button>
        </template>
      </div>
    </Transition>
  </Teleport>
</template>

<style>
.ctx {
  position: fixed;
  z-index: 120;
  max-width: min(440px, 94vw);
  max-height: min(70vh, 520px);
  overflow-y: auto;
  padding: 4px;
  border: 1px solid var(--line);
  border-radius: 10px;
  background: var(--raised);
  box-shadow: var(--shadow);
  outline: none;
  font-size: 13px;
}
.ctx hr {
  border: 0;
  border-top: 1px solid var(--line);
  margin: 4px -4px;
}
.ctx-head {
  padding: 6px 8px 3px;
  color: var(--ink-3);
  font-size: 11.5px;
  font-weight: 600;
}
.ctx-row {
  display: grid;
  grid-template-columns: 18px minmax(0, 1fr) auto auto;
  align-items: center;
  gap: 8px;
  width: 100%;
  height: 30px;
  padding: 0 8px 0 6px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  text-align: left;
  cursor: pointer;
  font-weight: 500;
}
.ctx-row.active {
  background: var(--selected);
}
.ctx-row:disabled {
  color: var(--ink-3);
  cursor: default;
}
.ctx-row.danger {
  color: var(--bad);
}
.ctx-row.danger.active {
  background: var(--bad-wash);
}
.ctx-ico {
  display: grid;
  place-items: center;
  color: var(--ink-2);
}
.ctx-row.danger .ctx-ico {
  color: inherit;
}
.ctx-hint {
  color: var(--ink-3);
  font-size: 12px;
  max-width: 220px;
  font-variant-numeric: tabular-nums;
}
.ctx-kbd {
  color: var(--ink-3);
  font-size: 11.5px;
  font-weight: 600;
  padding-left: 8px;
  white-space: nowrap;
}
.menu-enter-active {
  transition:
    opacity var(--t-fast) var(--ease-out),
    transform var(--t-med) var(--ease-out);
}
.menu-leave-active {
  transition: opacity 80ms ease;
}
.menu-enter-from {
  opacity: 0;
  transform: scale(0.94);
}
.menu-leave-to {
  opacity: 0;
}
@media (prefers-reduced-motion: reduce) {
  .menu-enter-from {
    transform: none;
  }
}
</style>
