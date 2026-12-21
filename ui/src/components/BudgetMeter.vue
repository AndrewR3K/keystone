<script setup lang="ts">
import { computed } from 'vue'
import { setting, type Thread } from '../store'
import { tokens } from '../format'

const props = defineProps<{ thread: Thread; interactive?: boolean }>()
const emit = defineEmits<{ click: [e: MouseEvent] }>()

const BLOCKS = 14

const m = computed(() => {
  const t = props.thread
  const window = t.ctx_window || 200_000
  // The handoff mark: where carrying the context starts to cost more than a fresh thread.
  const soft = Math.min(Number(setting('budget.ctx', '120000')), Math.round(window * 0.6))
  const softTurns = Number(setting('budget.turns', '40'))
  const scale = Math.min(window, soft * 2)
  const fill = Math.min(1, t.ctx_tokens / scale)
  const markAt = Math.min(BLOCKS - 1, Math.round((soft / scale) * BLOCKS))
  let level: 'ok' | 'amber' | 'red' = 'ok'
  if (t.ctx_tokens > soft || t.turns > softTurns) level = 'amber'
  if (t.ctx_tokens > soft * 1.75 || t.ctx_tokens > window * 0.85 || t.turns > softTurns * 2) level = 'red'
  return { window, soft, fill, markAt, level, filled: Math.round(fill * BLOCKS) }
})

const title = computed(() => {
  const t = props.thread
  const autoOn = setting('budget.auto_compact', 'true') !== 'false'
  return (
    `Context: ${tokens(t.ctx_tokens)} of a ${tokens(m.value.window)} window. ` +
    `The orange mark is ${tokens(m.value.soft)} (${autoOn ? 'auto-compacts in place here' : 'recommended compaction point'}).` +
    (props.interactive ? ' Click to compact or toggle auto-compact.' : '')
  )
})
</script>

<template>
  <component
    :is="interactive ? 'button' : 'div'"
    :type="interactive ? 'button' : undefined"
    v-tip.bottom="title"
    class="meter"
    :class="[m.level, { clickable: interactive }]"
    :role="interactive ? undefined : 'img'"
    :aria-haspopup="interactive ? 'menu' : undefined"
    :aria-label="title"
    @click="interactive && emit('click', $event)"
  >
    <div class="blocks" aria-hidden="true">
      <span v-for="i in BLOCKS" :key="i" class="b" :class="{ on: i <= m.filled, mark: i - 1 === m.markAt }"></span>
    </div>
    <span class="num label">
      <strong>{{ tokens(thread.ctx_tokens) }}</strong> context
      <span class="sep"></span>
      {{ thread.turns }} {{ thread.turns === 1 ? 'turn' : 'turns' }}
    </span>
  </component>
</template>

<style scoped>
.meter {
  display: inline-flex;
  align-items: center;
  gap: 10px;
  white-space: nowrap;
  border: 0;
  background: transparent;
  padding: 3px 6px;
  border-radius: var(--r-sm);
  font: inherit;
  color: inherit;
}
.meter.clickable {
  cursor: pointer;
  transition: background-color var(--t-fast) ease;
}
.meter.clickable:hover {
  background: var(--hover);
}
.blocks {
  display: flex;
  align-items: flex-end;
  gap: 2px;
  height: 16px;
}
.b {
  width: 7px;
  height: 12px;
  border-radius: 1.5px;
  background: var(--line-strong);
  transition: background-color var(--t-slow) ease;
}
.b.on {
  background: var(--ink-2);
}
/* The keystone: the wedge block that holds the arch. Past it, hand off. */
.b.mark {
  width: 10px;
  height: 16px;
  border-radius: 0;
  background: var(--accent);
  clip-path: polygon(0 0, 100% 0, 78% 100%, 22% 100%);
  opacity: 0.45;
}
.b.mark.on {
  opacity: 1;
}
.amber .b.on:not(.mark) {
  background: var(--warn);
}
.red .b.on:not(.mark) {
  background: var(--bad);
}
.label {
  font-size: 12.5px;
  color: var(--ink-2);
}
.label strong {
  color: var(--ink);
  font-weight: 700;
}
.amber .label strong {
  color: var(--warn);
}
.red .label strong {
  color: var(--bad);
}
.sep {
  display: inline-block;
  width: 1px;
  height: 10px;
  margin: 0 7px;
  background: var(--line-strong);
}
</style>
