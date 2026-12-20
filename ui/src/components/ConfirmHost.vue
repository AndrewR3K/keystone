<script setup lang="ts">
import { confirmState, answerConfirm, answerAlt } from '../ui'
import Modal from './Modal.vue'
</script>

<template>
  <Modal v-if="confirmState.open" :title="confirmState.opts.title" :width="440" @close="answerConfirm(false)">
    <p v-if="confirmState.opts.body" class="confirm-body muted">{{ confirmState.opts.body }}</p>
    <pre v-if="confirmState.opts.code" class="confirm-code mono">{{ confirmState.opts.code }}</pre>
    <template #footer>
      <button class="btn" @click="answerConfirm(false)">{{ confirmState.opts.cancelLabel || 'Cancel' }}</button>
      <button v-if="confirmState.opts.altLabel" class="btn" @click="answerAlt()">{{ confirmState.opts.altLabel }}</button>
      <button class="btn" :class="confirmState.opts.danger ? 'danger-solid' : 'primary'" data-autofocus @click="answerConfirm(true)">
        {{ confirmState.opts.confirmLabel || 'Confirm' }}
      </button>
    </template>
  </Modal>
</template>

<style>
.confirm-body {
  padding: 2px 20px 6px;
  white-space: pre-line;
}
.confirm-code {
  margin: 6px 20px 8px;
  padding: 9px 11px;
  border-radius: var(--r-md);
  background: var(--sunken);
  font-size: 12.5px;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  user-select: text;
}
.btn.danger-solid {
  background: var(--danger);
  border-color: var(--danger);
  color: #fff;
}
.btn.danger-solid:hover:not(:disabled) {
  filter: brightness(1.1);
  border-color: var(--danger);
}
</style>
