<script setup lang="ts">
// Compact Rate Limits & Quotas indicator tucked into the top bar.
// Shows real 5-hour / weekly windows, Copilot premium quotas, and overage state (never dollar estimates).
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { api } from '../api'
import { state, currentThread, go, openSettings, setting } from '../store'
import { onAct, overlays, toast } from '../ui'
import { tokens } from '../format'
import { allLimitGroups, resetText, limitsAge, type LimitWindow, type SeatLimitGroup } from '../limits'
import Icon from './Icon.vue'

const open = ref(false)
let countedOverlay = false
watch(open, (isOpen) => {
  if (isOpen && !countedOverlay) {
    countedOverlay = true
    overlays.activePopovers += 1
  } else if (!isOpen && countedOverlay) {
    countedOverlay = false
    overlays.activePopovers = Math.max(0, overlays.activePopovers - 1)
  }
})
const btnEl = ref<HTMLButtonElement | null>(null)
const popEl = ref<HTMLElement | null>(null)
const refreshing = ref(false)
const probingClaude = ref(false)
const pos = reactive({ top: 44, right: 12 })

const limitGroups = computed(() => allLimitGroups())

const activeAlert = computed(() => {
  for (const g of limitGroups.value) {
    if (g.alert) return { kind: 'bad' as const, label: 'LIMIT', detail: `${g.name}: ${g.alert}` }
  }
  for (const g of limitGroups.value) {
    if (g.overage?.active) return { kind: 'warn' as const, label: 'OVER', detail: `${g.name}: ${g.overage.label}` }
  }
  return null
})

/** Headline capped rate-limit window shown in the closed indicator (prefers active seat, else highest %). */
const primaryLimit = computed<{ group: SeatLimitGroup; w: LimitWindow } | null>(() => {
  const groups = limitGroups.value
  if (!groups.length) return null
  const activeSeat = currentThread.value?.seat || localStorage.getItem('ks.seat') || ''
  const capped = (g: SeatLimitGroup) => g.windows.filter((w) => w.used !== null)
  const pref = groups.find((g) => g.seatId === activeSeat && capped(g).length > 0)
  if (pref) {
    const top = [...capped(pref)].sort((a, b) => (b.used ?? 0) - (a.used ?? 0))[0]
    if (top) return { group: pref, w: top }
  }
  let best: { group: SeatLimitGroup; w: LimitWindow } | null = null
  for (const g of groups) {
    for (const w of capped(g)) {
      if (!best || (w.used ?? 0) > (best.w.used ?? 0)) best = { group: g, w }
    }
  }
  return best
})

const limitPct = computed(() => (primaryLimit.value && primaryLimit.value.w.used !== null ? Math.round(primaryLimit.value.w.used * 100) : null))

const limitSeverity = computed(() => {
  if (activeAlert.value) return activeAlert.value.kind
  return primaryLimit.value?.w.severity || ''
})

const pillTooltip = computed(() => {
  if (activeAlert.value) return activeAlert.value.detail + ' — click for limits'
  const parts: string[] = []
  for (const g of limitGroups.value) {
    const ws = g.windows
      .map((w) => (w.used !== null ? `${w.shortLabel} ${Math.round(w.used * 100)}%` : w.detail || w.shortLabel))
      .join(', ')
    if (ws) parts.push(`${g.name}: ${ws}`)
  }
  if (!parts.length) return 'Rate limits & quotas'
  return parts.join(' · ')
})

const threadCtx = computed(() => {
  const t = currentThread.value
  if (!t || !t.ctx_tokens) return null
  const budget = Math.max(20_000, Number(setting('budget.ctx', '120000')) || 120_000)
  const ratio = t.ctx_tokens / budget
  return {
    used: t.ctx_tokens,
    budget,
    turns: t.turns,
    ratio,
    warn: ratio >= 0.85,
    bad: ratio >= 1.0,
  }
})

async function fetchLimits(probeClaude = false) {
  if (refreshing.value) return
  refreshing.value = true
  if (probeClaude) probingClaude.value = true
  try {
    const res = probeClaude
      ? await api.post('limits/refresh', { claude: true })
      : await api.post('limits/refresh', { claude: false })
    if (res && typeof res === 'object') {
      state.limits = res
    }
  } catch (e: any) {
    if (probeClaude) toast(e?.message || 'Could not refresh limits', 'error')
  } finally {
    refreshing.value = false
    probingClaude.value = false
  }
}

function updatePosition() {
  const r = btnEl.value?.getBoundingClientRect()
  if (!r) return
  pos.top = Math.round(r.bottom + 6)
  pos.right = Math.max(8, Math.round(window.innerWidth - r.right))
}

function toggle() {
  if (open.value) {
    open.value = false
    return
  }
  updatePosition()
  open.value = true
  void fetchLimits(false)
}

function jumpAudit() {
  open.value = false
  go('audit')
}
function jumpSeats() {
  open.value = false
  openSettings('seats')
}

function onDocDown(e: MouseEvent) {
  if (!open.value) return
  const t = e.target as Node | null
  if (btnEl.value?.contains(t) || popEl.value?.contains(t)) return
  open.value = false
}
function onKey(e: KeyboardEvent) {
  if (open.value && e.key === 'Escape') {
    e.stopPropagation()
    open.value = false
  }
}

let offRefresh: (() => void) | null = null
let bgTimer = 0
onMounted(() => {
  window.addEventListener('mousedown', onDocDown)
  window.addEventListener('keydown', onKey)
  window.addEventListener('resize', updatePosition)
  offRefresh = onAct('usage:refresh', () => void fetchLimits(false))
  // Pick up background Copilot quota refresh shortly after boot if it completed asynchronously.
  bgTimer = window.setTimeout(async () => {
    if (!state.ready) return
    try {
      const r = await api.get('limits')
      if (r && typeof r === 'object') state.limits = r
    } catch {}
  }, 2200)
})
onBeforeUnmount(() => {
  if (countedOverlay) {
    countedOverlay = false
    overlays.activePopovers = Math.max(0, overlays.activePopovers - 1)
  }
  window.clearTimeout(bgTimer)
  window.removeEventListener('mousedown', onDocDown)
  window.removeEventListener('keydown', onKey)
  window.removeEventListener('resize', updatePosition)
  offRefresh?.()
})
</script>

<template>
  <button
    ref="btnEl"
    type="button"
    class="limit-pill"
    :class="[limitSeverity, { open, compact: !activeAlert && limitPct === null }]"
    :aria-expanded="open"
    aria-haspopup="dialog"
    aria-label="Rate limits and quotas"
    v-tip.bottom="pillTooltip"
    @click="toggle"
  >
    <template v-if="activeAlert">
      <Icon name="warn" :size="12" />
      <span class="lp-num">{{ activeAlert.label }}</span>
    </template>
    <template v-else-if="limitPct !== null">
      <span class="lp-track" aria-hidden="true">
        <span class="lp-fill" :class="limitSeverity" :style="{ width: Math.max(8, Math.min(100, limitPct)) + '%' }"></span>
      </span>
      <span class="lp-num num">{{ limitPct }}%</span>
    </template>
    <template v-else>
      <Icon name="gauge" :size="14" />
    </template>
  </button>

  <Teleport to="body">
    <Transition name="lp-pop">
      <section
        v-if="open"
        ref="popEl"
        class="lp-popover panel"
        role="dialog"
        aria-label="Rate limits and quotas"
        :style="{ top: pos.top + 'px', right: pos.right + 'px' }"
      >
        <header class="lp-head">
          <strong>Limits &amp; quotas</strong>
          <span class="grow"></span>
          <button
            type="button"
            class="btn sm quiet lp-refresh"
            v-tip="'Refresh Claude, Codex, Gemini, Copilot, and OpenRouter quotas'"
            :disabled="refreshing"
            @click="fetchLimits(true)"
          >
            <Icon name="refresh" :size="12" :class="{ turning: refreshing }" />
            <span>{{ probingClaude ? 'Checking…' : 'Refresh' }}</span>
          </button>
        </header>

        <div v-if="limitGroups.length" class="lp-groups">
          <div v-for="g in limitGroups" :key="g.seatId" class="lp-group">
            <div class="lp-ghead">
              <div class="lp-gtitle">
                <span class="lp-gname">{{ g.name }}</span>
                <span v-if="g.plan" class="chip lp-plan">{{ g.plan }}</span>
              </div>
              <span v-if="g.at" class="faint tiny">{{ limitsAge(g.at) }}</span>
            </div>

            <div v-if="g.alert" class="lp-alert tiny">
              <Icon name="warn" :size="12" /> {{ g.alert }}
            </div>

            <template v-if="g.needsCheck">
              <div class="lp-check-row">
                <span class="faint tiny">{{
                  g.seatId === 'gemini' || g.seatId === 'antigravity'
                    ? 'Quota buckets load on first check.'
                    : g.seatId === 'copilot'
                      ? 'Loads on Refresh (via gh api).'
                      : g.seatId === 'openrouter'
                        ? 'Click Check now to load credits.'
                        : g.seatId === 'codex'
                          ? 'Loads from Codex sessions on first turn.'
                          : '5-hour & weekly windows load on first turn or check.'
                }}</span>
                <button type="button" class="btn sm" :disabled="refreshing" @click="fetchLimits(g.seatId === 'claude')">
                  <span v-if="g.seatId === 'claude' ? probingClaude : refreshing" class="spin sm"></span>
                  <span>{{ (g.seatId === 'claude' ? probingClaude : refreshing) ? 'Checking' : 'Check now' }}</span>
                </button>
              </div>
            </template>

            <div v-for="w in g.windows" :key="w.label" class="lp-win">
              <div class="lp-wtop">
                <span class="muted">{{ w.label }}</span>
                <span class="num">
                  <strong v-if="w.used !== null">{{ Math.round(w.used * 100) }}%</strong>
                  <strong v-else>{{ w.detail || 'Unlimited' }}</strong>
                  <span v-if="w.used !== null && w.detail" class="faint"> ({{ w.detail }})</span>
                  <span v-if="w.resets" class="faint"> · {{ resetText(w.resets) }}</span>
                </span>
              </div>
              <div v-if="w.used !== null" class="lp-bar">
                <div
                  class="lp-bar-fill"
                  :class="w.severity"
                  :style="{ width: Math.max(2, Math.min(100, w.used * 100)) + '%' }"
                ></div>
              </div>
            </div>

            <div v-if="g.overage" class="lp-ov">
              <span class="faint tiny">Overages</span>
              <span class="lp-ov-val tiny" :class="g.overage.tone">
                {{ g.overage.label }}<template v-if="g.overage.resets"> · {{ resetText(g.overage.resets) }}</template>
              </span>
            </div>
          </div>
        </div>
        <p v-else class="faint tiny lp-empty">
          No subscription limits reported yet. Click Refresh or send a turn with Claude Code, Codex, Gemini CLI, Copilot CLI, or OpenRouter.
        </p>

        <!-- Active thread context budget (tokens, not money) -->
        <div v-if="threadCtx" class="lp-sec">
          <div class="lp-wtop">
            <span class="lp-sec-lbl">Thread context</span>
            <span class="tiny num" :class="threadCtx.bad ? 'bad-txt' : threadCtx.warn ? 'warn-txt' : 'muted'">
              {{ tokens(threadCtx.used) }} / {{ tokens(threadCtx.budget) }} · {{ threadCtx.turns }}t
            </span>
          </div>
          <div class="lp-bar">
            <div
              class="lp-bar-fill"
              :class="{ warn: threadCtx.warn, bad: threadCtx.bad }"
              :style="{ width: Math.max(2, Math.min(100, threadCtx.ratio * 100)) + '%' }"
            ></div>
          </div>
        </div>

        <footer class="lp-foot">
          <button type="button" class="btn sm quiet" @click="jumpAudit">
            <Icon name="bars" :size="12" /> Spend audit
          </button>
          <span class="grow"></span>
          <button type="button" class="btn sm quiet" @click="jumpSeats">
            <Icon name="cpu" :size="12" /> Agents &amp; seats
          </button>
        </footer>
      </section>
    </Transition>
  </Teleport>
</template>

<style scoped>
.limit-pill {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  min-inline-size: 26px;
  block-size: 24px;
  padding: 0 6px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  color: var(--topbar-muted);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    border-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.limit-pill.compact {
  padding: 0;
  inline-size: 26px;
}
.limit-pill:hover,
.limit-pill.open {
  background: var(--topbar-hover);
  color: var(--topbar-ink);
}
.limit-pill.warn {
  color: var(--warn);
}
.limit-pill.bad {
  color: var(--bad);
  background: color-mix(in srgb, var(--bad) 12%, transparent);
}
.lp-track {
  width: 18px;
  height: 4px;
  border-radius: 2px;
  background: color-mix(in srgb, var(--topbar-muted) 28%, transparent);
  overflow: hidden;
  flex: none;
}
.lp-fill {
  display: block;
  height: 100%;
  border-radius: 2px;
  background: currentColor;
  opacity: 0.9;
  transition: width var(--t-med) ease;
}
.lp-fill.warn {
  background: var(--warn);
  opacity: 1;
}
.lp-fill.bad {
  background: var(--bad);
  opacity: 1;
}
.lp-num {
  letter-spacing: -0.01em;
}

.lp-popover {
  position: fixed;
  z-index: 90;
  width: 318px;
  max-width: calc(100vw - 16px);
  max-height: calc(100vh - 60px);
  overflow-y: auto;
  overscroll-behavior: contain;
  padding: 11px 13px 9px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  background: var(--surface);
  border: 1px solid var(--line-strong);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow);
}
.lp-head {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
}
.lp-refresh {
  height: 24px;
  padding: 0 7px;
  font-size: 11.5px;
}
.lp-groups {
  display: flex;
  flex-direction: column;
}
.lp-group {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 9px 0;
  border-top: 1px solid var(--line);
}
.lp-group:last-child {
  padding-bottom: 2px;
}
.lp-ghead {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.lp-gtitle {
  display: flex;
  align-items: center;
  gap: 6px;
}
.lp-gname {
  font-size: 12.5px;
  font-weight: 700;
}
.lp-plan {
  height: 18px;
  padding: 0 6px;
  font-size: 10.5px;
}
.lp-alert {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 5px 8px;
  border-radius: var(--r-sm);
  background: var(--bad-wash);
  color: var(--bad);
  font-weight: 600;
}
.lp-check-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.lp-win {
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.lp-wtop {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
  font-size: 12px;
}
.lp-bar {
  height: 5px;
  border-radius: 3px;
  background: var(--sunken);
  overflow: hidden;
}
.lp-bar-fill {
  height: 100%;
  border-radius: 3px;
  background: var(--ink-2);
  transition: width var(--t-med) ease;
}
.lp-bar-fill.warn {
  background: var(--warn);
}
.lp-bar-fill.bad {
  background: var(--bad);
}
.lp-ov {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-top: 2px;
}
.lp-ov-val {
  font-weight: 600;
  color: var(--ink-2);
}
.lp-ov-val.good {
  color: var(--good);
}
.lp-ov-val.warn {
  color: var(--warn);
}
.lp-ov-val.bad {
  color: var(--bad);
}
.lp-empty {
  margin: 0;
  padding: 8px 0;
  border-top: 1px solid var(--line);
  line-height: 1.45;
}
.lp-sec {
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding-top: 8px;
  border-top: 1px solid var(--line);
}
.lp-sec-lbl {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--ink-3);
}
.lp-foot {
  display: flex;
  align-items: center;
  gap: 6px;
  padding-top: 8px;
  border-top: 1px solid var(--line);
}
.tiny {
  font-size: 11.5px;
}
.grow {
  flex: 1;
}
.warn-txt {
  color: var(--warn);
}
.bad-txt {
  color: var(--bad);
}
.turning {
  animation: spin 0.7s linear infinite;
}
.lp-pop-enter-active,
.lp-pop-leave-active {
  transition:
    opacity 120ms ease,
    transform 120ms var(--ease-out);
}
.lp-pop-enter-from,
.lp-pop-leave-to {
  opacity: 0;
  transform: translateY(-4px) scale(0.98);
}
</style>
