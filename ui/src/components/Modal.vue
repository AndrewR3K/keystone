<script setup lang="ts">
// The one dialog shell: scrim, pop-in, focus trap, Esc and click-outside to close,
// focus returned to whatever opened it.
import { nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import { menu, overlays } from '../ui'
import Icon from './Icon.vue'

const props = withDefaults(defineProps<{ title?: string; width?: number; bare?: boolean; top?: boolean; label?: string }>(), { width: 480 })
const emit = defineEmits<{ close: [] }>()

const box = ref<HTMLElement | null>(null)
let returnTo: HTMLElement | null = null

function focusables(): HTMLElement[] {
  if (!box.value) return []
  return Array.from(box.value.querySelectorAll<HTMLElement>('button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])')).filter(
    (el) => !el.hasAttribute('disabled') && el.offsetParent !== null,
  )
}
function onKey(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    if (menu.open) return
    e.preventDefault()
    e.stopPropagation()
    emit('close')
    return
  }
  if (e.key !== 'Tab') return
  const f = focusables()
  if (!f.length) return
  const first = f[0]
  const last = f[f.length - 1]
  if (e.shiftKey && document.activeElement === first) {
    e.preventDefault()
    last.focus()
  } else if (!e.shiftKey && document.activeElement === last) {
    e.preventDefault()
    first.focus()
  }
}
function onWindowKey(e: KeyboardEvent) {
  if (e.key === 'Escape' && !menu.open) {
    e.preventDefault()
    e.stopPropagation()
    emit('close')
  }
}
onMounted(() => {
  overlays.activeModals++
  returnTo = document.activeElement as HTMLElement | null
  window.addEventListener('keydown', onWindowKey, true)
  nextTick(() => {
    const auto = box.value?.querySelector<HTMLElement>('[data-autofocus]')
    ;(auto || focusables().find((el) => !el.classList.contains('modal-x')) || box.value)?.focus()
  })
})
onBeforeUnmount(() => {
  overlays.activeModals = Math.max(0, overlays.activeModals - 1)
  window.removeEventListener('keydown', onWindowKey, true)
  returnTo?.focus?.()
})
</script>

<template>
  <Teleport to="body">
    <Transition name="fade" appear>
      <div class="modal-scrim" :class="{ top }" @mousedown.self="emit('close')" @keydown="onKey">
        <Transition name="pop" appear>
          <div ref="box" class="modal" :class="{ bare }" role="dialog" aria-modal="true" :aria-label="label || title" tabindex="-1" :style="{ width: `min(${props.width}px, calc(100dvw - 24px))` }">
            <header v-if="title && !bare" class="modal-head">
              <h2>{{ title }}</h2>
              <button class="icon-btn modal-x" aria-label="Close" @click="emit('close')"><Icon name="x" /></button>
            </header>
            <slot />
            <footer v-if="$slots.footer" class="modal-foot"><slot name="footer" /></footer>
          </div>
        </Transition>
      </div>
    </Transition>
  </Teleport>
</template>

<style>
.modal-scrim {
  position: fixed;
  inset: 0;
  z-index: 60;
  display: grid;
  place-items: center;
  padding: 16px;
  background: var(--scrim);
}
.modal-scrim.top {
  place-items: start center;
  padding-top: 12vh;
}
.modal {
  display: flex;
  flex-direction: column;
  max-width: 100%;
  max-height: min(86dvh, calc(100dvh - 32px));
  border: 1px solid var(--line);
  border-radius: var(--r-lg);
  background: var(--surface);
  box-shadow: var(--shadow);
  outline: none;
  transform-origin: 50% 30%;
  overflow: hidden;
}
.modal-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 16px 16px 8px 20px;
}
.modal-foot {
  display: flex;
  justify-content: flex-end;
  align-items: center;
  gap: 8px;
  padding: 12px 16px 16px;
}
</style>
