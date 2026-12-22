<script setup lang="ts">
// Floating, non-blocking update notification card with one-click download and restart-to-install.
import { computed, ref, watch } from 'vue'
import { state, downloadUpdate, applyUpdateNow, openSettings } from '../store'
import Icon from './Icon.vue'

const dismissedKey = ref(sessionStorage.getItem('ks.update.dismissed') || '')

const u = computed(() => state.updates)
const ver = computed(() => u.value?.latest?.version || '')
const currentKey = computed(() => {
  if (!u.value || !ver.value) return ''
  if (u.value.state === 'available' || u.value.state === 'ready' || u.value.state === 'error') {
    return `${u.value.state}:${ver.value}`
  }
  return ''
})

// Reset dismissal if the update transitions to a new state (e.g. available -> ready) or newer version.
watch(currentKey, (k) => {
  if (k && dismissedKey.value && dismissedKey.value !== k) {
    dismissedKey.value = ''
    sessionStorage.removeItem('ks.update.dismissed')
  }
})

const visible = computed(() => {
  if (!u.value) return false
  if (u.value.state === 'downloading') return dismissedKey.value !== `downloading:${ver.value}`
  if (!currentKey.value) return false
  return dismissedKey.value !== currentKey.value
})

const notePreview = computed(() => {
  const raw = (u.value?.latest?.notes || '').trim()
  if (!raw) return ''
  const firstLine = raw
    .split('\n')
    .map((l) => l.trim())
    .find((l) => l && !l.startsWith('#') && !l.startsWith('|') && !l.startsWith('---'))
  if (!firstLine) return ''
  const clean = firstLine.replace(/^[-*]\s+/, '').replace(/\*\*/g, '')
  return clean.length > 110 ? clean.slice(0, 108) + '…' : clean
})

function dismiss() {
  if (!u.value) return
  const key = u.value.state === 'downloading' ? `downloading:${ver.value}` : currentKey.value
  dismissedKey.value = key
  if (key) sessionStorage.setItem('ks.update.dismissed', key)
}

function openDetails() {
  dismiss()
  openSettings('general')
}
</script>

<template>
  <Teleport to="body">
    <Transition name="ut-pop">
      <aside v-if="visible && u" class="ut-card panel" role="status" aria-live="polite" aria-label="Keystone update notification">
        <div class="ut-head">
          <span class="ut-ico" :class="u.state">
            <Icon :name="u.state === 'ready' ? 'check' : u.state === 'error' ? 'warn' : 'download'" :size="14" />
          </span>
          <div class="ut-copy">
            <strong v-if="u.state === 'ready'">Keystone v{{ ver }} is ready</strong>
            <strong v-else-if="u.state === 'downloading'">Downloading v{{ ver }}</strong>
            <strong v-else-if="u.state === 'error'">Update failed</strong>
            <strong v-else>Keystone v{{ ver }} available</strong>

            <span v-if="u.state === 'ready'" class="small muted">Verified installer downloaded. Restart to finish updating.</span>
            <span v-else-if="u.state === 'downloading'" class="small muted num">{{ u.percent }}% complete</span>
            <span v-else-if="u.state === 'error'" class="small muted">{{ u.error || 'Could not download update.' }}</span>
            <span v-else class="small muted">{{ notePreview || `You're on v${u.current_version}. Update in one click.` }}</span>
          </div>
          <button type="button" class="icon-btn sm ut-close" aria-label="Dismiss update notification" @click="dismiss">
            <Icon name="x" :size="13" />
          </button>
        </div>

        <div v-if="u.state === 'downloading'" class="ut-bar" aria-hidden="true">
          <div class="ut-fill" :style="{ width: Math.max(4, Math.min(100, u.percent)) + '%' }"></div>
        </div>

        <div v-else class="ut-actions">
          <button v-if="u.state === 'ready'" type="button" class="btn sm primary" @click="applyUpdateNow()">
            <Icon name="refresh" :size="13" /> Restart &amp; update
          </button>
          <button v-else-if="u.state === 'error'" type="button" class="btn sm primary" @click="downloadUpdate()">
            <Icon name="refresh" :size="13" /> Retry
          </button>
          <button v-else type="button" class="btn sm primary" @click="downloadUpdate()">
            <Icon name="download" :size="13" /> Update now
          </button>

          <button type="button" class="btn sm quiet" @click="dismiss">Later</button>
          <span class="grow"></span>
          <button type="button" class="btn sm quiet" @click="openDetails">Details</button>
        </div>
      </aside>
    </Transition>
  </Teleport>
</template>

<style scoped>
.ut-card {
  position: fixed;
  right: 16px;
  bottom: 16px;
  z-index: 95;
  width: 340px;
  max-width: calc(100vw - 32px);
  padding: 13px 14px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  background: var(--surface);
  border: 1px solid var(--line-strong);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-lg, 0 14px 36px rgba(0, 0, 0, 0.28));
}
.ut-head {
  display: flex;
  align-items: flex-start;
  gap: 10px;
}
.ut-ico {
  width: 28px;
  height: 28px;
  border-radius: 8px;
  display: grid;
  place-items: center;
  flex: none;
  background: color-mix(in srgb, var(--accent) 16%, transparent);
  color: var(--accent);
}
.ut-ico.ready {
  background: color-mix(in srgb, var(--good) 16%, transparent);
  color: var(--good);
}
.ut-ico.error {
  background: color-mix(in srgb, var(--bad) 16%, transparent);
  color: var(--bad);
}
.ut-copy {
  display: grid;
  gap: 2px;
  min-width: 0;
  flex: 1;
}
.ut-copy strong {
  font-size: 13.5px;
  line-height: 1.25;
}
.ut-close {
  flex: none;
  margin: -2px -4px 0 0;
}
.ut-bar {
  height: 5px;
  border-radius: 999px;
  background: var(--sunken);
  overflow: hidden;
}
.ut-fill {
  height: 100%;
  border-radius: 999px;
  background: var(--accent);
  transition: width 180ms ease;
}
.ut-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.ut-pop-enter-active,
.ut-pop-leave-active {
  transition:
    opacity 180ms ease,
    transform 220ms cubic-bezier(0.2, 0.8, 0.2, 1);
}
.ut-pop-enter-from,
.ut-pop-leave-to {
  opacity: 0;
  transform: translateY(10px) scale(0.98);
}
</style>
