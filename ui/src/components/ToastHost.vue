<script setup lang="ts">
import { watch } from "vue";
import { toasts, dismissToast, runToastAction, holdToast } from "../ui";
import Icon from "./Icon.vue";

const ICON: Record<string, string> = {
  info: "info",
  success: "success",
  error: "error",
};

// A leaving toast is taken out of the stack so the others can slide into its place. Its box is
// measured before each update, while it is still laid out, and pinned as it leaves; measured any
// later it would already have re-wrapped against the emptied container.
type Box = { w: number; h: number; left: number; bottom: number };
const boxes = new WeakMap<Element, Box>();
// Synchronous, so it runs on the very change that removes a toast, before anything re-renders.
watch(
  () => toasts.length,
  () => {
    const host = document.querySelector<HTMLElement>(".toasts");
    if (!host) return;
    for (const el of Array.from(host.children) as HTMLElement[]) {
      if (el.classList.contains("toast-leave-active")) continue;
      boxes.set(el, {
        w: el.offsetWidth,
        h: el.offsetHeight,
        left: el.offsetLeft,
        bottom: host.offsetHeight - el.offsetTop - el.offsetHeight,
      });
    }
  },
  { flush: "sync" },
);
function pin(el: Element) {
  const b = boxes.get(el);
  if (!b) return;
  const s = (el as HTMLElement).style;
  s.width = b.w + "px";
  s.maxWidth = "none";
  s.height = b.h + "px";
  s.left = b.left + "px";
  s.bottom = b.bottom + "px";
}
</script>

<template>
  <Teleport to="body">
    <TransitionGroup
      name="toast"
      tag="div"
      class="toasts"
      aria-live="polite"
      @before-leave="pin"
    >
      <div
        v-for="t in toasts"
        :key="t.id"
        class="toast"
        :class="[t.kind, { paused: t.paused }]"
        :role="t.kind === 'error' ? 'alert' : 'status'"
        @mouseenter="holdToast(t.id, true)"
        @mouseleave="holdToast(t.id, false)"
      >
        <Icon :name="ICON[t.kind]" :size="16" />
        <span class="toast-text">{{ t.text }}</span>
        <button v-if="t.action" class="toast-act" @click="runToastAction(t.id)">
          {{ t.action.label }}
        </button>
        <button
          class="toast-x"
          aria-label="Dismiss"
          @click="dismissToast(t.id)"
        >
          <Icon name="x" :size="14" />
        </button>
        <span
          v-if="t.action"
          class="toast-time"
          :style="{ animationDuration: t.duration + 'ms' }"
        ></span>
      </div>
    </TransitionGroup>
  </Teleport>
</template>

<style>
/* Bottom left, beside the rail: clear of the message box and of page content. */
.toasts {
  position: fixed;
  left: 68px;
  bottom: 16px;
  z-index: 150;
  display: flex;
  flex-direction: column-reverse;
  align-items: flex-start;
  gap: 8px;
  width: max-content;
  max-width: min(520px, calc(100vw - 84px));
  pointer-events: none;
}
.toast {
  position: relative;
  display: flex;
  align-items: center;
  gap: 9px;
  min-height: 40px;
  max-width: 100%;
  padding: 8px 8px 8px 12px;
  border-radius: 10px;
  background: var(--inverse);
  color: var(--on-inverse);
  font-size: 13px;
  font-weight: 600;
  box-shadow: var(--shadow);
  pointer-events: auto;
  overflow: hidden;
}
.toast.success > .icon {
  color: #6fdc8c;
}
.toast.error {
  background: var(--danger);
  color: #fff;
}
.toast-text {
  overflow-wrap: anywhere;
}
.toast-act {
  height: 26px;
  padding: 0 10px;
  border: 0;
  border-radius: 6px;
  background: var(--accent);
  color: var(--on-accent);
  font-weight: 700;
  font-size: 12.5px;
  cursor: pointer;
  flex: none;
}
.toast-act:hover {
  filter: brightness(1.08);
}
.toast-x {
  display: grid;
  place-items: center;
  width: 24px;
  height: 24px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: inherit;
  opacity: 0.6;
  cursor: pointer;
  flex: none;
}
.toast-x:hover {
  opacity: 1;
}
/* how long Undo stays available */
.toast-time {
  position: absolute;
  left: 0;
  bottom: 0;
  height: 2px;
  width: 100%;
  background: var(--accent);
  transform-origin: left;
  animation: toast-time linear forwards;
}
.toast.paused .toast-time {
  animation-play-state: paused;
}
@keyframes toast-time {
  to {
    transform: scaleX(0);
  }
}
.toast-move,
.toast-enter-active {
  transition:
    transform var(--t-slow) var(--ease-spring),
    opacity var(--t-med) ease;
}
.toast-leave-active {
  transition:
    transform var(--t-med) var(--ease-in),
    opacity var(--t-med) ease;
  position: absolute;
}
.toast-enter-from {
  opacity: 0;
  transform: translateY(14px) scale(0.96);
}
.toast-leave-to {
  opacity: 0;
  transform: translateY(6px) scale(0.98);
}
@media (prefers-reduced-motion: reduce) {
  .toast-enter-from,
  .toast-leave-to {
    transform: none;
  }
  .toast-move {
    transition: none;
  }
}
</style>
