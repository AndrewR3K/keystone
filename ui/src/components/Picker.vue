<script setup lang="ts">
// A select drawn with the app's own menu, so every dropdown looks and behaves the same.
import { computed } from 'vue'
import { openMenu, type MenuItem } from '../ui'
import Icon from './Icon.vue'

export interface Option {
  value: string
  label: string
  hint?: string
  icon?: string
}
const props = defineProps<{ modelValue: string; options: Option[]; label: string; heading?: string; disabled?: boolean; id?: string }>()
const emit = defineEmits<{ 'update:modelValue': [value: string] }>()

const current = computed(() => props.options.find((o) => o.value === props.modelValue))
function open(e: Event) {
  openMenu(e.currentTarget as HTMLElement, [
    props.heading ? { heading: props.heading } : null,
    ...props.options.map((o): MenuItem => ({ label: o.label, hint: o.hint, icon: o.icon, checked: o.value === props.modelValue, run: () => o.value !== props.modelValue && emit('update:modelValue', o.value) })),
  ])
}
</script>

<template>
  <button :id="id" type="button" class="field picker" :disabled="disabled" aria-haspopup="menu" :aria-label="label + ': ' + (current?.label || 'none')" @click="open" @keydown.down.prevent="open">
    <Icon v-if="current?.icon" :name="current.icon" :size="15" />
    <span class="truncate">{{ current?.label || 'Choose' }}</span>
    <Icon name="down" :size="14" />
  </button>
</template>

<style>
.picker {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  max-width: 100%;
  font-weight: 600;
  font-size: 13px;
  cursor: pointer;
  text-align: left;
}
.picker > .truncate {
  flex: 1;
}
.picker > .icon:last-child {
  color: var(--ink-3);
}
.picker:disabled {
  opacity: 0.55;
  cursor: default;
}
</style>
