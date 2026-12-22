<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { api, qs } from '../api'
import {
  state,
  go,
  refreshSeats,
  refreshPower,
  updatePower,
  refreshComputer,
  toggleComputerPause,
  refreshUpdates,
  saveUpdateConfig,
  checkForUpdates,
  downloadUpdate,
  applyUpdateNow,
  EFFORT_LABEL,
  EFFORT_HINT,
  seatSupportsEffort,
  effortLevelsForSeat,
  defaultEffortForTier,
  PERMISSION_MODES,
  refreshPermissions,
  setDefaultPermissionMode,
  addPermissionRule,
  deletePermissionRule,
  refreshSecurity,
  setWorkspaceTrust,
  setWorkspaceTrustEnforced,
  runSecurityScan,
  approveMcpPin,
  removeMcpPin,
  type SecurityScanReport,
  type PermissionMode,
  seatNeed,
  setting,
  settingBool,
  saveSettings,
  setSettingsTab,
  SETTINGS_TABS,
  type Seat,
  type SetupJob,
  type SettingsTab,
} from '../store'
import { hasWindowControls, hideToTray, quitApp } from '../window'
import { toast, openMenu, copyText, confirm, act, onAct, theme, setTheme, overlays, kbd, setBrowserDock, type Theme } from '../ui'
import { TIER_LABEL, tokens } from '../format'
import { limitGroupFor, resetText, limitsAge } from '../limits'
import {
  voiceState,
  refreshVoiceStatus,
  listBrowserVoices,
  speakText,
  stopSpeaking,
  installLocalVoicePack,
  removeLocalVoicePack,
  localVoiceLabel,
} from '../voice'
import Icon from '../components/Icon.vue'
import Picker from '../components/Picker.vue'
import SeatSetup from '../components/SeatSetup.vue'
import WorkstationPanels from '../components/WorkstationPanels.vue'
import ExtensionsPanel from '../components/ExtensionsPanel.vue'

// ------------------------------------------------------------------ navigation & tablist
const activeTab = computed<SettingsTab>(() => state.settingsTab)
const tabFilter = ref('')
const tablistEl = ref<HTMLElement | null>(null)
const bodyEl = ref<HTMLElement | null>(null)

const TAB_GROUPS = ['Agents & AI', 'Workflow & Tools', 'Application'] as const

const filteredTabs = computed(() => {
  const q = tabFilter.value.trim().toLowerCase()
  if (!q) return SETTINGS_TABS
  return SETTINGS_TABS.filter((t) => (t.label + ' ' + t.subtitle + ' ' + t.words + ' ' + t.group).toLowerCase().includes(q))
})

const groupedTabs = computed(() =>
  TAB_GROUPS.map((g) => ({
    name: g,
    items: filteredTabs.value.filter((t) => t.group === g),
  })).filter((g) => g.items.length > 0),
)

const activeMeta = computed(() => SETTINGS_TABS.find((t) => t.id === activeTab.value) || SETTINGS_TABS[0])

function selectTab(tab: SettingsTab, focusButton = false) {
  setSettingsTab(tab)
  nextTick(() => {
    const btn = tablistEl.value?.querySelector<HTMLButtonElement>(`#stab-${tab}`)
    btn?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
    if (focusButton) btn?.focus()
    if (bodyEl.value) bodyEl.value.scrollTop = 0
  })
}

function onTabKeyDown(e: KeyboardEvent) {
  const tabs = filteredTabs.value
  if (!tabs.length) return
  const idx = tabs.findIndex((t) => t.id === activeTab.value)
  let next = -1
  if (e.key === 'ArrowDown' || e.key === 'ArrowRight') next = (idx + 1 + tabs.length) % tabs.length
  else if (e.key === 'ArrowUp' || e.key === 'ArrowLeft') next = (idx - 1 + tabs.length) % tabs.length
  else if (e.key === 'Home') next = 0
  else if (e.key === 'End') next = tabs.length - 1
  else return
  e.preventDefault()
  selectTab(tabs[next].id, true)
}

function jumpFirstFiltered() {
  const first = filteredTabs.value[0]
  if (first) selectTab(first.id)
}

// Live nav badges
const panelCounts = reactive({ mcp: 0, automationsActive: 0, automationsTotal: 0, assets: 0 })
function onMcpCounts(c: { mcp: number }) {
  panelCounts.mcp = c.mcp
}
function onAutoCounts(c: { automationsActive: number; automationsTotal: number }) {
  panelCounts.automationsActive = c.automationsActive
  panelCounts.automationsTotal = c.automationsTotal
}
function onAssetsCounts(c: { assets: number }) {
  panelCounts.assets = c.assets
}

// ------------------------------------------------------------------ seats & discovery
function shortVersion(v: string) {
  return v.match(/\d+\.\d+(\.\d+)?/)?.[0] || ''
}

const refreshing = ref(false)
async function refresh() {
  refreshing.value = true
  try {
    await refreshSeats(true)
    const n = state.seats.filter((x) => x.kind !== 'tool' && x.installed).length
    toast(`Checked this machine: ${n} ${n === 1 ? 'seat' : 'seats'} ready`, 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    refreshing.value = false
  }
}

const agents = computed(() => state.seats.filter((s) => s.kind !== 'tool' && !s.hidden))
const readyAgentsCount = computed(() => agents.value.filter((s) => s.installed && !seatNeed(s)).length)
const hiddenSeats = computed(() => state.seats.filter((s) => s.kind !== 'tool' && s.hidden))
const tools = computed(() => state.seats.filter((s) => s.kind === 'tool'))
const tierSeats = computed(() => state.seats.filter((s) => s.kind === 'agent' && s.installed && !s.hidden && s.models.length > 1))

// ---- guided setup: install, sign in, test ----------------------------------------------------
const setupFor = ref('')
const NEED_LABEL: Record<string, string> = { signin: 'Sign-in needed', server: 'Not running', model: 'No models yet' }
function canSetUp(s: Seat) {
  return s.installed ? s.actions.length > 0 : s.install.available
}
const needSetup = computed(() => agents.value.filter((s) => canSetUp(s) && seatNeed(s)))

// ---- install, uninstall, hide ---------------------------------------------------------------
const anyBusy = computed(() => Object.values(state.setup).some((j) => j.state === 'running'))
const dismissed = reactive<Record<string, number>>(JSON.parse(localStorage.getItem('ks.setup.dismissed') || '{}'))
const logOpen = reactive<Record<string, boolean>>({})
function jobFor(s: Seat): SetupJob | null {
  const j = state.setup[s.id]
  return j && dismissed[s.id] !== j.started_ms ? j : null
}
function dismissJob(s: Seat) {
  const j = state.setup[s.id]
  if (!j) return
  dismissed[s.id] = j.started_ms
  localStorage.setItem('ks.setup.dismissed', JSON.stringify(dismissed))
}
function jobTitle(j: SetupJob) {
  if (j.state === 'running') return (j.action === 'install' ? 'Installing' : 'Uninstalling') + '. This can take a minute.'
  return j.message
}
function showLog(s: Seat, j: SetupJob) {
  return logOpen[s.id] ?? j.state === 'failed'
}

let poll = 0
function watchJobs() {
  if (poll) return
  poll = window.setInterval(async () => {
    const before: Record<string, string> = {}
    for (const [id, j] of Object.entries(state.setup)) before[id] = j.state
    try {
      await refreshSeats(false)
    } catch {
      return
    }
    for (const [id, j] of Object.entries(state.setup)) {
      if (before[id] === 'running' && j.state !== 'running') toast(j.message, j.state === 'ok' ? 'success' : 'error')
    }
    if (!anyBusy.value) {
      window.clearInterval(poll)
      poll = 0
    }
  }, 900)
}
onMounted(() => anyBusy.value && watchJobs())
onBeforeUnmount(() => window.clearInterval(poll))

async function startJob(s: Seat, action: 'install' | 'uninstall') {
  try {
    const r = await api.post(`seats/${s.id}/${action}`)
    state.setup = { ...state.setup, [s.id]: r.job }
    delete logOpen[s.id]
    watchJobs()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function install(s: Seat) {
  const ok = await confirm({
    title: `Install ${s.name}?`,
    body: `Keystone will run this command on your computer. It downloads the package from the npm registry and adds ${s.name} for every app that uses it, not only Keystone.`,
    code: s.install.command,
    confirmLabel: 'Install',
  })
  if (ok) await startJob(s, 'install')
}
async function uninstall(s: Seat) {
  if (!s.uninstall.available) {
    const hide = await confirm({
      title: `Keystone can't uninstall ${s.name}`,
      body: `${s.uninstall.reason}\n\nYou can hide it instead. It stays on your computer and leaves Keystone's pickers.`,
      confirmLabel: 'Hide it',
    })
    if (hide) await setHidden(s, true)
    return
  }
  const ok = await confirm({
    title: `Uninstall ${s.name}?`,
    body: `Keystone will run this command. It removes ${s.name} from this computer for every app that uses it, not only Keystone. Your sign-in and its settings folder stay. Threads on this seat keep their history but can't continue until you install it again.`,
    code: s.uninstall.command,
    confirmLabel: 'Uninstall',
    danger: true,
  })
  if (ok) await startJob(s, 'uninstall')
}
async function setHidden(s: Seat, hidden: boolean) {
  try {
    const r = await api.post(`seats/${s.id}/${hidden ? 'hide' : 'show'}`)
    state.seats = r.seats
    if (hidden) toast(`${s.name} is hidden. Nothing was uninstalled.`, 'success', { action: { label: 'Undo', run: () => setHidden(s, false) } })
    else toast(`${s.name} is back`, 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
function openDocs(s: Seat) {
  api.post('open', { url: s.docs_url }).catch((e: any) => toast(e.message, 'error'))
}

// ---- subscription windows & overages (shared with UsagePill via limits.ts) -----------------
function limitsFor(seat: Seat) {
  const g = limitGroupFor(seat.id)
  if (!g || (!g.windows.length && !g.overage && !g.alert)) return null
  return g
}

// ---- seat path override ------------------------------------------------------------------
const pathEdit = ref('')
const pathText = ref('')
function editPath(s: Seat) {
  pathEdit.value = s.id
  pathText.value = setting(`seat.${s.id}.path`, '')
}
async function savePath(s: Seat) {
  try {
    await saveSettings({ [`seat.${s.id}.path`]: pathText.value.trim() })
    pathEdit.value = ''
    await refresh()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
function seatMenu(e: MouseEvent, s: Seat) {
  openMenu(e, [
    { label: 'Copy path', icon: 'copy', disabled: !s.path, run: () => copyText(s.path, 'Path copied') },
    { label: 'Copy version', icon: 'copy', disabled: !s.version, run: () => copyText(s.version) },
    !s.installed && s.install.command ? { label: 'Copy install command', icon: 'terminal', run: () => copyText(s.install.command, 'Command copied') } : null,
    { sep: true },
    canSetUp(s) ? { label: s.installed ? 'Switch account / test' : 'Set up', icon: s.installed ? 'key' : 'download', run: () => (setupFor.value = s.id) } : null,
    s.docs_url ? { label: 'Open install guide', icon: 'external', run: () => openDocs(s) } : null,
    { label: setting(`seat.${s.id}.path`) ? 'Change custom path' : 'Set path by hand', icon: 'edit', run: () => editPath(s) },
    { label: 'Check again', icon: 'refresh', run: refresh },
    { sep: true },
    { label: 'Hide from Keystone', icon: 'hide', run: () => setHidden(s, true) },
    s.installed ? { label: 'Uninstall from this computer', icon: 'trash', danger: true, disabled: anyBusy.value, run: () => uninstall(s) } : null,
  ])
}
const expandedModels = reactive<Record<string, boolean>>({})
function modelHint(m: { tier: string; badge?: string; price_label?: string }) {
  const parts = [TIER_LABEL[m.tier] || '', m.badge || '', m.price_label || ''].filter(Boolean)
  return parts.join(' · ')
}
function tierDefaultModel(seat: Seat, tier: string) {
  if (seat.id === 'claude') {
    return (
      (tier === 'light'
        ? seat.models.find((x) => x.tier === 'light')
        : tier === 'deep'
          ? seat.models.find((x) => x.id.includes('opus')) || seat.models.find((x) => x.tier === 'deep')
          : seat.models.find((x) => x.tier === 'standard')) || null
    )
  }
  const concrete = seat.models.filter((x) => x.id !== 'auto' && x.id !== 'openrouter/auto')
  return concrete.find((x) => x.tier === tier) || concrete.find((x) => x.tier === 'standard') || concrete[0] || seat.models[0] || null
}
function tierOptions(seat: Seat, tier: string) {
  const defModel = tierDefaultModel(seat, tier)
  const defHint = defModel ? modelHint(defModel) : ''
  return [
    { value: '', label: `Default (${tierDefault(seat, tier)})`, hint: defHint },
    ...seat.models.map((m) => ({ value: m.id, label: m.label, hint: modelHint(m) })),
  ]
}

// ---- Smart Tier mapping ------------------------------------------------------------------
const TIERS = ['light', 'standard', 'deep'] as const
function tierValue(seat: Seat, tier: string) {
  return setting(`tier.${seat.id}.${tier}`, '')
}
function tierDefault(seat: Seat, tier: string) {
  const m = tierDefaultModel(seat, tier)
  if (m) return m.label
  if (seat.id === 'claude') return tier === 'light' ? 'Haiku' : tier === 'deep' ? 'Opus' : 'Sonnet'
  return ''
}
async function setTier(seat: Seat, tier: string, value: string) {
  await saveSettings({ [`tier.${seat.id}.${tier}`]: value })
  toast('Smart Tier mapping saved', 'success', { duration: 1600 })
}
function tierEffortValue(seat: Seat, tier: string) {
  return setting(`tier.${seat.id}.${tier}.effort`, '')
}
function tierEffortOptions(seat: Seat, tier: string) {
  const def = defaultEffortForTier(tier)
  const levels = effortLevelsForSeat(seat.id)
  return [
    { value: '', label: `Auto (${EFFORT_LABEL[def] || def})`, hint: 'Smart Tier default for this tier' },
    ...levels.map((lvl) => ({ value: lvl, label: EFFORT_LABEL[lvl] || lvl, hint: EFFORT_HINT[lvl] || '' })),
    { value: 'default', label: 'CLI default', hint: 'Do not pass an effort flag' },
  ]
}
async function setTierEffort(seat: Seat, tier: string, value: string) {
  await saveSettings({ [`tier.${seat.id}.${tier}.effort`]: value })
  toast('Smart Tier reasoning effort saved', 'success', { duration: 1600 })
}

// ---- budgets -----------------------------------------------------------------------------
const budget = reactive({ ctx: setting('budget.ctx', '120000'), turns: setting('budget.turns', '40') })
async function saveBudget() {
  const ctx = Math.max(20000, Math.round(Number(budget.ctx) || 120000))
  const turns = Math.max(5, Math.round(Number(budget.turns) || 40))
  budget.ctx = String(ctx)
  budget.turns = String(turns)
  if (String(ctx) === setting('budget.ctx', '120000') && String(turns) === setting('budget.turns', '40')) return
  await saveSettings({ 'budget.ctx': ctx, 'budget.turns': turns })
  toast('Context budget saved', 'success', { duration: 1600 })
}
const lean = computed(() => settingBool('claude.lean', false))
const autoCompact = computed(() => settingBool('budget.auto_compact', true))
const toolsDefer = computed(() => settingBool('tools.defer', true))
const claudeDisableFastMode = computed(() => settingBool('claude.disable_fast_mode', true))
const claudeCacheTtl = computed(() => setting('claude.cache_ttl', 'auto') || 'auto')
const claudeCacheTtlOptions = [
  { value: 'auto', label: 'Auto (CLI default)', hint: '1h on Claude subscriptions, 5m on API keys' },
  { value: '1h', label: '1 hour (recommended for API keys)', hint: 'Avoids cache re-writes after 5–60 min pauses' },
  { value: '5m', label: '5 minutes (rapid back-to-back)', hint: 'Lower write rate (1.25× vs 2×) when turns never pause' },
]
async function setLean(on: boolean) {
  await saveSettings({ 'claude.lean': on })
  toast(on ? 'Lean mode is on for new Claude Code turns' : 'Lean mode is off', 'success', { duration: 2200 })
}
async function setAutoCompact(on: boolean) {
  await saveSettings({ 'budget.auto_compact': on })
  toast(on ? 'Auto-compact enabled (compacts in place automatically)' : 'Auto-compact paused (use /compact anytime)', 'success', { duration: 2200 })
}
async function setToolsDefer(on: boolean) {
  await saveSettings({ 'tools.defer': on })
  toast(on ? 'Tool deferral enabled (lazy-loads specialized schemas on demand)' : 'Tool deferral off (all tool schemas loaded upfront)', 'success', { duration: 2200 })
}
async function setClaudeDisableFastMode(on: boolean) {
  await saveSettings({ 'claude.disable_fast_mode': on })
  toast(on ? 'Claude Fast Mode blocked (protects against 2× surcharge)' : 'Claude Fast Mode allowed (uses 2× pricing when enabled)', 'success', { duration: 2200 })
}
async function setClaudeCacheTtl(val: string) {
  await saveSettings({ 'claude.cache_ttl': val })
  toast(`Claude prompt cache TTL set to ${val === 'auto' ? 'Auto' : val}`, 'success', { duration: 2000 })
}

// ---- image generation (shared across UI, MCP & all agent CLIs) ---------------------------
interface MediaStatus {
  ready: boolean
  preferred_provider: string
  active_provider: string
  codex_cli?: { configured: boolean; source: string; path: string; default_model: string; models: { id: string; label: string; hint?: string }[] }
  gemini_cli?: { configured: boolean; source: string; path: string; default_model: string; models: { id: string; label: string; hint?: string }[] }
  openrouter?: { configured: boolean; source: string; default_model: string; models: { id: string; label: string; hint?: string }[] }
  gemini: { configured: boolean; source: string; default_model: string; models: { id: string; label: string; hint?: string }[] }
  openai: { configured: boolean; source: string; default_model: string; models: { id: string; label: string; hint?: string }[] }
  local: { configured: boolean; url: string; default_model: string }
  default_aspect_ratio: string
}
const mediaStatus = ref<MediaStatus | null>(null)
const mediaForm = reactive({
  localUrl: setting('media.local_url', ''),
  localModel: setting('media.local_model', 'flux'),
})
const mediaProviderOptions = computed(() => {
  const st = mediaStatus.value
  return [
    { value: 'auto', label: 'Auto (best configured)', hint: 'API -> OpenRouter -> Signed-in CLI -> Local' },
    { value: 'codex_cli', label: 'Codex CLI (signed-in)', hint: st?.codex_cli?.configured ? 'Ready · built-in · CLI sub' : 'Codex CLI not signed in' },
    { value: 'gemini_cli', label: 'Gemini CLI (signed-in)', hint: st?.gemini_cli?.configured ? 'Ready · Google login' : 'Gemini CLI not signed in' },
    { value: 'openrouter', label: 'OpenRouter', hint: st?.openrouter?.configured ? 'Ready · Gemini / GPT-5 / FLUX' : 'Needs OpenRouter key' },
    { value: 'gemini', label: 'Gemini API (Nano Banana)', hint: st?.gemini?.configured ? 'Ready · Nano Banana 2.1 / 3' : 'Needs GEMINI_API_KEY' },
    { value: 'openai', label: 'OpenAI API', hint: st?.openai?.configured ? 'Ready · GPT Image 1 / DALL-E 3' : 'Needs OPENAI_API_KEY' },
    { value: 'local', label: 'Custom local endpoint', hint: st?.local?.configured ? 'Ready · local URL' : 'OpenAI-compatible HTTP URL' },
  ]
})
const mediaAspectOptions = [
  { value: '1:1', label: '1:1 Square' },
  { value: '16:9', label: '16:9 Wide' },
  { value: '9:16', label: '9:16 Portrait' },
  { value: '4:3', label: '4:3 Standard' },
  { value: '3:4', label: '3:4 Vertical' },
  { value: '3:2', label: '3:2 Photo' },
]
const geminiImageModelOptions = computed(() =>
  (mediaStatus.value?.gemini?.models || [
    { id: 'gemini-nano-banana-2.1', label: 'Nano Banana 2.1', hint: 'Fast, up to 4K, edits & refs · ~$0.04/img' },
    { id: 'gemini-nano-banana-3', label: 'Nano Banana 3', hint: 'Flagship, up to 8K, transparent PNG · ~$0.06/img' },
    { id: 'gemini-3-pro-image', label: 'Nano Banana Pro', hint: 'High-fidelity multi-reference · ~$0.08/img' },
    { id: 'gemini-3.1-flash-lite-image', label: 'Nano Banana 2 Lite', hint: 'Ultra-fast drafts · ~$0.02/img' },
  ]).map((m) => ({ value: m.id, label: m.label, hint: m.hint })),
)
const openaiImageModelOptions = computed(() =>
  (mediaStatus.value?.openai?.models || [
    { id: 'gpt-image-1', label: 'GPT Image 1', hint: 'High quality, transparent · ~$0.04–$0.17/img' },
    { id: 'gpt-image-1-mini', label: 'GPT Image 1 Mini', hint: 'Fast & cost-efficient · ~$0.02/img' },
    { id: 'dall-e-3', label: 'DALL-E 3', hint: 'Stylized illustrations · ~$0.04–$0.08/img' },
  ]).map((m) => ({ value: m.id, label: m.label, hint: m.hint })),
)
const openrouterImageModelOptions = computed(() =>
  (mediaStatus.value?.openrouter?.models || [
    { id: 'google/gemini-2.5-flash-image-preview', label: 'Gemini 2.5 Flash Image', hint: 'Fast multimodal · ~$0.04/img' },
    { id: 'openai/gpt-5-image', label: 'GPT-5 Image', hint: 'Flagship · ~$0.04–$0.17/img' },
    { id: 'black-forest-labs/flux.2-pro', label: 'FLUX.2 Pro', hint: 'Photorealistic · ~$0.03–$0.05/img' },
  ]).map((m) => ({ value: m.id, label: m.label, hint: m.hint })),
)
const mediaReadyLabel = computed(() => {
  const st = mediaStatus.value
  if (!st) return 'Checking...'
  if (!st.ready) return 'Needs CLI login or API key'
  if (st.active_provider === 'codex_cli') return 'Ready · Codex CLI'
  if (st.active_provider === 'gemini_cli') return 'Ready · Gemini CLI'
  if (st.active_provider === 'openrouter') return 'Ready · OpenRouter'
  if (st.active_provider === 'gemini') return 'Ready · Gemini API'
  if (st.active_provider === 'openai') return 'Ready · OpenAI API'
  if (st.active_provider === 'local') return 'Ready · Local URL'
  return 'Ready'
})
async function loadMediaStatus() {
  try {
    mediaStatus.value = await api.get('media/status')
    mediaForm.localUrl = setting('media.local_url', mediaStatus.value?.local?.url || '')
    mediaForm.localModel = setting('media.local_model', mediaStatus.value?.local?.default_model || 'flux')
  } catch {
    /* ignore */
  }
}
async function setMediaSetting(key: string, value: string) {
  await saveSettings({ [key]: value })
  await loadMediaStatus()
  toast('Image generation setting saved', 'success', { duration: 1500 })
}
async function saveMediaLocal() {
  await saveSettings({
    'media.local_url': mediaForm.localUrl.trim(),
    'media.local_model': mediaForm.localModel.trim() || 'flux',
  })
  await loadMediaStatus()
  toast('Local image endpoint saved', 'success', { duration: 1500 })
}
onMounted(() => loadMediaStatus())

// ---- Predicted Next Prompts (Codex-style inline ghost text) ------------------------------
interface PredictStats {
  total: number
  shown: number
  accepted: number
  edited: number
  dismissed: number
  accept_rate: number
  input_tokens: number
  output_tokens: number
  cost_usd: number
  avg_latency_ms: number
}
interface PredictStatus {
  enabled: boolean
  provider: string
  model: string
  active_provider: string
  active_model: string
  available: {
    gemini: boolean
    openai: boolean
    openrouter: boolean
    ollama: string | null
    cli: boolean
    heuristic: boolean
  }
  stats: PredictStats
}
const predictStatus = ref<PredictStatus | null>(null)
const predictModelDraft = ref('')
const predictResetting = ref(false)
const predictEnabled = computed(() => setting('predict.enabled', 'true') !== 'false')
const autoResumeEnabled = computed(() => setting('runner.auto_resume', 'true') !== 'false')
async function setAutoResume(on: boolean) {
  await saveSettings({ 'runner.auto_resume': on })
  toast(on ? 'Interrupted runs will auto-resume after a restart or crash' : 'Auto-resume after restart disabled', 'success', { duration: 2200 })
}
const predictProvider = computed(() => setting('predict.provider', 'auto') || 'auto')

const predictProviderOptions = computed(() => {
  const av = predictStatus.value?.available
  return [
    {
      value: 'auto',
      label: 'Auto (fastest & cheapest)',
      hint: 'Direct ultra-fast API -> local Ollama ($0) -> light CLI ($0) -> 0-tok heuristics',
    },
    {
      value: 'gemini',
      label: 'Gemini Flash-Lite (direct API)',
      hint: av?.gemini ? 'Ready · ~220 ms · ~$0.00008/call · 0 thinking tokens' : 'Add Gemini API key in Voice & live',
    },
    {
      value: 'openai',
      label: 'OpenAI Nano (direct API)',
      hint: av?.openai ? 'Ready · ~260 ms · ~$0.00008/call' : 'Add OpenAI API key in Voice & live',
    },
    {
      value: 'openrouter',
      label: 'OpenRouter (direct API)',
      hint: av?.openrouter ? 'Ready · Flash-Lite w/ reasoning disabled · ~$0.00008/call' : 'Add OpenRouter API key in Agents & seats',
    },
    {
      value: 'ollama',
      label: 'Local Ollama ($0)',
      hint: av?.ollama ? `Ready · auto-picked ${av.ollama}` : 'Start Ollama & pull a fast <=9B model',
    },
    {
      value: 'cli',
      label: 'Subscription CLI (light seat)',
      hint: av?.cli ? 'Ready · uses your signed-in CLI light model ($0 extra)' : 'Install & sign in to a CLI seat',
    },
    {
      value: 'heuristic',
      label: 'Local heuristics only (0 tokens)',
      hint: 'Zero API calls · browser comments, context overflow & closing offers',
    },
  ]
})

const predictActiveLabel = computed(() => {
  const st = predictStatus.value
  if (!st) return 'Checking…'
  if (!predictEnabled.value) return 'Off'
  const names: Record<string, string> = {
    gemini: 'Gemini API',
    openai: 'OpenAI API',
    openrouter: 'OpenRouter',
    ollama: 'Ollama',
    cli: 'Light CLI',
    heuristic: 'Local 0-tok',
  }
  const p = names[st.active_provider] || st.active_provider
  const m = st.active_model && st.active_model !== 'local-0tok' ? ` · ${st.active_model}` : ''
  return `${p}${m}`
})

const predictAcceptLabel = computed(() => {
  const s = predictStatus.value?.stats
  if (!s || (!s.shown && !s.accepted && !s.edited && !s.dismissed)) return '—'
  return `${Math.round(s.accept_rate * 100)}%`
})

const predictCostLabel = computed(() => {
  const c = predictStatus.value?.stats?.cost_usd || 0
  if (c <= 0) return '$0'
  if (c < 0.0001) return '<$0.0001'
  if (c < 0.01) return `$${c.toFixed(4)}`
  return `$${c.toFixed(2)}`
})

async function loadPredictStatus() {
  try {
    const r: PredictStatus = await api.get('predict/status')
    predictStatus.value = r
    predictModelDraft.value = r.model || setting('predict.model', '')
  } catch {
    /* ignore */
  }
}

async function setPredictEnabled(on: boolean) {
  await saveSettings({ 'predict.enabled': on })
  await loadPredictStatus()
  toast(on ? 'Predicted next prompts enabled' : 'Predicted next prompts turned off', 'success', { duration: 1500 })
}

async function setPredictProvider(val: string) {
  await saveSettings({ 'predict.provider': val })
  await loadPredictStatus()
  toast('Prediction backend updated', 'success', { duration: 1500 })
}

async function savePredictModel() {
  const clean = predictModelDraft.value.trim()
  if (clean === setting('predict.model', '')) return
  await saveSettings({ 'predict.model': clean })
  await loadPredictStatus()
  toast(clean ? `Prediction model set to ${clean}` : 'Using default fastest prediction model', 'success', { duration: 1600 })
}

async function resetPredictStats() {
  predictResetting.value = true
  try {
    const r = await api.post('predict/reset')
    if (r?.status) predictStatus.value = r.status
    else await loadPredictStatus()
    toast('Prediction stats cleared', 'success', { duration: 1500 })
  } catch (e: any) {
    toast(e?.message || 'Could not reset prediction stats', 'error')
  } finally {
    predictResetting.value = false
  }
}

onMounted(() => void loadPredictStatus())
watch(activeTab, (tab) => {
  if (tab === 'models') void loadPredictStatus()
})

// ---- guardrails & default skills ---------------------------------------------------------
interface GuardItem {
  id: string
  key: string
  kind: 'guardrail' | 'skill'
  title: string
  description: string
  enforcement: 'hard' | 'hook' | 'soft' | 'skill'
  tokens: number
  default_on: boolean
  global: boolean
  project_override: boolean | null
  effective: boolean
  skill_slug: string
  repo_override: string | null
  quick_prompt: string | null
}
interface GuardSnapshot {
  project_id: string
  items: GuardItem[]
  active_tokens: number
  detected_formatters: string[]
  has_db_wrapper: boolean
}
const guardScope = ref('')
const guardData = ref<GuardSnapshot | null>(null)
const guardBusy = ref(false)
const openSkill = ref('')
const skillPreview = reactive<Record<string, { content: string; repo_override: string | null; loading?: boolean }>>({})

const guardScopeOptions = computed(() => [
  { value: '', label: 'Global defaults', hint: 'Every project' },
  ...state.projects.map((p) => ({ value: p.id, label: p.name, hint: 'Project override' })),
])
const guardRules = computed(() => (guardData.value?.items || []).filter((x) => x.kind === 'guardrail'))
const defaultSkills = computed(() => (guardData.value?.items || []).filter((x) => x.kind === 'skill'))
const browserGuard = computed(() => guardRules.value.find((x) => x.id === 'inapp_browser' || x.key.includes('browser')))
const computerGuard = computed(() => guardRules.value.find((x) => x.id === 'computer_use' || x.key === 'guard.computer_use'))
const webGuard = computed(() => guardRules.value.find((x) => x.id === 'web_search' || x.key === 'guard.web_search'))

// ---- Secure Web Search & Fetch (shared across all model seats) ---------------------------
interface WebAuditEntry {
  id: string
  ts: number
  kind: string
  target: string
  domain: string
  provider: string
  seat: string
  ok: boolean
  results: number
  bytes: number
  blocked_reason: string
}
interface WebStatus {
  enabled: boolean
  provider: string
  active_provider: string
  safe_search: string
  https_only: boolean
  require_approval_fetch: boolean
  allowed_domains: string[]
  blocked_domains: string[]
  searxng_url: string
  keys: Record<string, { configured: boolean; source: string }>
  audit: WebAuditEntry[]
}
const webStatus = ref<WebStatus | null>(null)
const webSaving = ref(false)
const webTesting = ref(false)
const webForm = reactive({
  allowedDomains: '',
  blockedDomains: '',
  searxngUrl: '',
  tavilyKey: '',
  braveKey: '',
  exaKey: '',
  serperKey: '',
})
const WEB_PROVIDER_OPTS = [
  { value: 'auto', label: 'Auto (best configured)', hint: 'Configured API -> SearXNG -> Built-in DuckDuckGo' },
  { value: 'duckduckgo', label: 'Built-in DuckDuckGo (zero API key)', hint: 'Privacy-first keyless search + Wikipedia fallback' },
  { value: 'tavily', label: 'Tavily Search API', hint: 'AI-optimized search snippets (needs API key)' },
  { value: 'brave', label: 'Brave Search API', hint: 'Independent web index (needs API key)' },
  { value: 'exa', label: 'Exa Search API', hint: 'Neural & semantic search (needs API key)' },
  { value: 'serper', label: 'Serper (Google Search API)', hint: 'Google organic results (needs API key)' },
  { value: 'searxng', label: 'Self-hosted SearXNG', hint: 'Private metasearch instance URL' },
]
const WEB_SAFE_SEARCH_OPTS = [
  { value: 'strict', label: 'Strict', hint: 'Filter explicit results' },
  { value: 'moderate', label: 'Moderate (Recommended)', hint: 'Balanced filtering' },
  { value: 'off', label: 'Off', hint: 'Unfiltered results' },
]
const webProviderBadge = computed(() => {
  const st = webStatus.value
  if (!st) return 'Checking…'
  if (!st.enabled) return 'Disabled'
  const labels: Record<string, string> = {
    duckduckgo: 'Ready · DuckDuckGo (keyless)',
    tavily: 'Ready · Tavily',
    brave: 'Ready · Brave Search',
    exa: 'Ready · Exa',
    serper: 'Ready · Serper',
    searxng: 'Ready · SearXNG',
  }
  return labels[st.active_provider] || 'Ready'
})
async function loadWebStatus() {
  try {
    const r: WebStatus = await api.get('web/status')
    webStatus.value = r
    webForm.allowedDomains = (r.allowed_domains || []).join(', ')
    webForm.blockedDomains = (r.blocked_domains || []).join(', ')
    webForm.searxngUrl = r.searxng_url || ''
  } catch {
    /* ignore */
  }
}
async function updateWebConfig(patch: Record<string, any>, msg = 'Web search setting saved') {
  webSaving.value = true
  try {
    webStatus.value = await api.post('web/config', patch)
    if (webStatus.value) {
      webForm.allowedDomains = (webStatus.value.allowed_domains || []).join(', ')
      webForm.blockedDomains = (webStatus.value.blocked_domains || []).join(', ')
      webForm.searxngUrl = webStatus.value.searxng_url || ''
    }
    toast(msg, 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e?.message || 'Could not save web search setting', 'error')
  } finally {
    webSaving.value = false
  }
}
async function saveWebDomains() {
  await updateWebConfig(
    {
      allowed_domains: webForm.allowedDomains,
      blocked_domains: webForm.blockedDomains,
    },
    'Web domain security policy saved',
  )
}
async function saveWebProviderKeys() {
  const patch: Record<string, any> = { searxng_url: webForm.searxngUrl.trim() }
  if (webForm.tavilyKey.trim()) patch.tavily_api_key = webForm.tavilyKey.trim()
  if (webForm.braveKey.trim()) patch.brave_api_key = webForm.braveKey.trim()
  if (webForm.exaKey.trim()) patch.exa_api_key = webForm.exaKey.trim()
  if (webForm.serperKey.trim()) patch.serper_api_key = webForm.serperKey.trim()
  await updateWebConfig(patch, 'Search provider credentials saved')
  webForm.tavilyKey = ''
  webForm.braveKey = ''
  webForm.exaKey = ''
  webForm.serperKey = ''
}
async function testWebSearch() {
  webTesting.value = true
  try {
    const r = await api.post('web/search', { query: 'Rust programming language official site', max_results: 3, seat: 'settings-test' })
    await loadWebStatus()
    toast(`Found ${r.count ?? r.results?.length ?? 0} results via ${r.provider || 'web'}`, 'success')
  } catch (e: any) {
    await loadWebStatus()
    toast(e?.message || 'Web search test failed', 'error')
  } finally {
    webTesting.value = false
  }
}
onMounted(() => void loadWebStatus())

// ---- OpenRouter configuration & live catalog browser -------------------------------------
const orForm = reactive({
  apiKey: '',
  baseUrl: state.openrouter?.base_url || 'https://openrouter.ai/api/v1',
})
const orSaving = ref(false)
const orTesting = ref(false)
const orCatalogOpen = ref(false)
const orSearch = ref('')
const orCatalog = ref<{ id: string; name: string; ctx: number; price_label: string; supports_tools: boolean; supports_image_out: boolean; pinned: boolean }[]>([])
const orCatalogTotal = ref(0)
const orLoadingCatalog = ref(false)

async function loadOpenRouterStatus() {
  try {
    state.openrouter = await api.get('openrouter/status')
    if (state.openrouter?.base_url) orForm.baseUrl = state.openrouter.base_url
  } catch {
    /* ignore */
  }
}
async function saveOpenRouterKey(clear = false) {
  orSaving.value = true
  try {
    const key = clear ? '' : orForm.apiKey.trim()
    if (!clear && !key) return
    state.openrouter = await api.put('openrouter/config', { api_key: key, base_url: orForm.baseUrl.trim() })
    orForm.apiKey = ''
    await refreshSeats(true)
    await loadMediaStatus()
    toast(clear ? 'OpenRouter API key cleared' : 'OpenRouter API key saved locally', 'success')
  } catch (e: any) {
    toast(e?.message || 'Could not save OpenRouter key', 'error')
  } finally {
    orSaving.value = false
  }
}
async function saveOpenRouterBase() {
  try {
    state.openrouter = await api.put('openrouter/config', { base_url: orForm.baseUrl.trim() })
    toast('OpenRouter base URL saved', 'success', { duration: 1500 })
  } catch (e: any) {
    toast(e?.message || 'Invalid OpenRouter base URL', 'error')
  }
}
async function testOpenRouter() {
  orTesting.value = true
  try {
    const r = await api.post('openrouter/test')
    const rem = typeof r.limit_remaining === 'number' ? ` · $${r.limit_remaining.toFixed(2)} remaining` : ''
    toast(`OpenRouter connected${r.label ? ' (' + r.label + ')' : ''}${rem}`, 'success')
    await refreshSeats(false)
  } catch (e: any) {
    toast(e?.message || 'OpenRouter test failed', 'error')
  } finally {
    orTesting.value = false
  }
}
async function searchOpenRouterModels() {
  orLoadingCatalog.value = true
  try {
    const r = await api.get('openrouter/models' + qs({ q: orSearch.value.trim() || undefined, limit: 35 }))
    orCatalog.value = r.items || []
    orCatalogTotal.value = r.total || 0
  } catch {
    /* ignore */
  } finally {
    orLoadingCatalog.value = false
  }
}
async function toggleOpenRouterPin(modelId: string) {
  const cur = new Set(state.openrouter?.pinned_models || [])
  if (cur.has(modelId)) cur.delete(modelId)
  else cur.add(modelId)
  try {
    state.openrouter = await api.put('openrouter/config', { pinned_models: Array.from(cur) })
    await refreshSeats(true)
    await searchOpenRouterModels()
    toast(cur.has(modelId) ? `Pinned ${modelId} to dropdowns` : `Unpinned ${modelId}`, 'success', { duration: 1600 })
  } catch (e: any) {
    toast(e?.message || 'Could not update pinned models', 'error')
  }
}
onMounted(() => void loadOpenRouterStatus())

// ---- Native Computer Use status & test capture -------------------------------------------
const cuTesting = ref(false)
const cuPreviewingCursor = ref(false)
const cuPreview = ref<{ url: string; width: number; height: number; elements: number } | null>(null)
const cuCursorOverlay = computed(() => settingBool('computer.cursor_overlay', true))
const cuCursorMode = computed(() => setting('computer.cursor_mode', 'independent'))
const CU_CURSOR_MODE_OPTS = [
  {
    value: 'independent',
    label: 'Independent orange cursor (Recommended)',
    hint: 'Glides, scrolls, UIA clicks & native Win32 never touch your mouse; <20ms snap-back fallback only on Electron/DirectX',
  },
  {
    value: 'strict',
    label: 'Strict hands-off (Never touch my mouse)',
    hint: '100% UIA patterns & background PostMessageW — guarantees your OS cursor is never moved',
  },
  {
    value: 'shared',
    label: 'Shared OS cursor (Direct SendInput)',
    hint: 'Classic hardware input moving the system cursor along with the orange overlay',
  },
]
async function setCursorMode(mode: string) {
  try {
    await saveSettings({ 'computer.cursor_mode': mode })
    await refreshComputer()
    toast('Agent cursor mode updated', 'success', { duration: 1600 })
  } catch (e: any) {
    toast(e?.message || 'Could not update cursor mode', 'error')
  }
}
async function toggleCursorOverlay(on: boolean) {
  try {
    await saveSettings({ 'computer.cursor_overlay': on })
    await refreshComputer()
    toast(on ? 'Animated orange agent cursor enabled' : 'Agent cursor overlay hidden', 'success', { duration: 1600 })
  } catch (e: any) {
    toast(e?.message || 'Could not update cursor overlay', 'error')
  }
}
async function previewAgentCursor() {
  cuPreviewingCursor.value = true
  try {
    await api.post('computer/action', { action: 'preview_cursor', params: {}, include_base64: false })
  } catch (e: any) {
    toast(e?.message || 'Cursor preview failed', 'error')
  } finally {
    cuPreviewingCursor.value = false
  }
}
async function testComputerCapture() {
  cuTesting.value = true
  try {
    const r = await api.post('computer/action', { action: 'screenshot', params: { annotate: true, grid: true, max_width: 960 }, include_base64: false })
    cuPreview.value = { url: r.url, width: r.width, height: r.height, elements: Array.isArray(r.elements) ? r.elements.length : 0 }
    await refreshComputer()
    toast(`Captured ${r.width}×${r.height} with ${cuPreview.value.elements} UI Automation controls`, 'success')
  } catch (e: any) {
    toast(e?.message || 'Desktop capture failed', 'error')
  } finally {
    cuTesting.value = false
  }
}
onMounted(() => void refreshComputer())

// ---- Background tray & keep-awake power controls -----------------------------------------
const AWAKE_MODE_OPTS = [
  { value: 'while_running', label: 'While agents are running (Recommended)', hint: 'Auto-sleeps when idle · safe while locked' },
  { value: 'always', label: 'Always while Keystone is open', hint: 'Runs 24/7 in tray / menu bar & while screen is locked' },
  { value: 'off', label: 'Off', hint: 'Allow OS default sleep schedule' },
]
async function setPowerMode(mode: string) {
  try {
    await updatePower({ mode: mode as 'while_running' | 'always' | 'off' })
    toast('Keep-awake mode saved', 'success', { duration: 1600 })
  } catch (e: any) {
    toast(e?.message || 'Could not update power setting', 'error')
  }
}
async function setPowerFlag(key: 'keep_display' | 'tray_on_close', val: boolean) {
  try {
    await updatePower({ [key]: val })
    toast(key === 'tray_on_close' ? (val ? 'Closing the window will keep Keystone in the system tray' : 'Closing the window will quit Keystone') : (val ? 'Display will stay awake while active' : 'Display can sleep & lock while system keeps working'), 'success', { duration: 2200 })
  } catch (e: any) {
    toast(e?.message || 'Could not update setting', 'error')
  }
}
onMounted(() => void refreshPower())

// ---- Auto / Live Updates (GitHub Releases + latest.json) ---------------------------------
const UPDATE_CHANNELS = [
  { value: 'stable', label: 'Stable (Recommended)', hint: 'Full production releases only' },
  { value: 'beta', label: 'Beta / Pre-release', hint: 'Includes -beta and -rc tags from GitHub Releases' },
]
const updForm = reactive({
  repo: '',
  manifestUrl: '',
  publicKey: '',
  tokenInput: '',
  showAdvanced: false,
})
const updBusy = ref(false)
const updSaving = ref(false)

function syncUpdForm() {
  const cfg = state.updates?.config
  if (!cfg) return
  updForm.repo = cfg.repo || ''
  updForm.manifestUrl = cfg.manifest_url || ''
  updForm.publicKey = cfg.public_key || ''
}
watch(() => state.updates?.config, syncUpdForm, { immediate: true, deep: true })
onMounted(async () => {
  await refreshUpdates()
  syncUpdForm()
})

function fmtBytes(n: number): string {
  if (!n || n <= 0) return '0 B'
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / (1024 * 1024)).toFixed(1)} MB`
}

async function saveUpdaterFields(patch?: Record<string, unknown>) {
  updSaving.value = true
  try {
    const payload: Record<string, unknown> = patch || {
      repo: updForm.repo.trim(),
      manifest_url: updForm.manifestUrl.trim(),
      public_key: updForm.publicKey.trim(),
    }
    await saveUpdateConfig(payload)
    toast('Update settings saved', 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e?.message || 'Could not save update settings', 'error')
  } finally {
    updSaving.value = false
  }
}

async function saveUpdateToken() {
  const tok = updForm.tokenInput.trim()
  if (!tok) return
  updSaving.value = true
  try {
    await saveUpdateConfig({ github_token: tok })
    updForm.tokenInput = ''
    toast('Private GitHub token saved locally', 'success', { duration: 2000 })
  } catch (e: any) {
    toast(e?.message || 'Could not save token', 'error')
  } finally {
    updSaving.value = false
  }
}

async function clearUpdateToken() {
  updSaving.value = true
  try {
    await saveUpdateConfig({ clear_github_token: true })
    toast('GitHub token removed', 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e?.message || 'Could not remove token', 'error')
  } finally {
    updSaving.value = false
  }
}

async function runUpdateCheck() {
  updBusy.value = true
  try {
    // Save pending repo / manifest edits first so Check works in one click.
    const cfg = state.updates?.config
    if (
      cfg &&
      (updForm.repo.trim() !== (cfg.repo || '') ||
        updForm.manifestUrl.trim() !== (cfg.manifest_url || '') ||
        updForm.publicKey.trim() !== (cfg.public_key || ''))
    ) {
      await saveUpdateConfig({
        repo: updForm.repo.trim(),
        manifest_url: updForm.manifestUrl.trim(),
        public_key: updForm.publicKey.trim(),
      })
    }
    await checkForUpdates(false)
  } finally {
    updBusy.value = false
  }
}

async function openReleasePage(url: string) {
  if (!url) return
  try {
    await api.post('open', { url })
  } catch {
    window.open(url, '_blank', 'noopener,noreferrer')
  }
}
const ENFORCE_LABEL: Record<string, string> = {
  hard: 'Hard block',
  hook: 'Auto hook',
  soft: 'Rule',
  skill: 'On demand',
}

async function loadGuardrails() {
  guardBusy.value = true
  try {
    guardData.value = await api.get('guardrails' + qs({ project: guardScope.value || undefined }))
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    guardBusy.value = false
  }
}
async function setGuardrail(item: GuardItem, value: boolean | null) {
  try {
    guardData.value = await api.put('guardrails', {
      project_id: guardScope.value,
      key: item.key,
      value,
    })
    if (value === null) toast(`${item.title} now inherits the global default`, 'success', { duration: 1800 })
    else toast(`${item.title} ${value ? 'enabled' : 'disabled'}${guardScope.value ? ' for this project' : ''}`, 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function toggleSkillPreview(item: GuardItem) {
  if (openSkill.value === item.id) {
    openSkill.value = ''
    return
  }
  openSkill.value = item.id
  const cacheKey = `${guardScope.value}:${item.id}`
  if (skillPreview[cacheKey]?.content) return
  skillPreview[cacheKey] = { content: '', repo_override: item.repo_override, loading: true }
  try {
    const r = await api.get(`skills/${item.id}` + qs({ project: guardScope.value || undefined }))
    skillPreview[cacheKey] = { content: r.content, repo_override: r.repo_override }
  } catch (e: any) {
    skillPreview[cacheKey] = { content: e.message || 'Could not load skill.', repo_override: null }
  }
}
watch(guardScope, () => {
  openSkill.value = ''
  loadGuardrails()
})
onMounted(() => loadGuardrails())

// ---- Local Permissions default mode & always-allow rules ---------------------------------
const permRuleForm = reactive({
  kind: 'command' as 'command' | 'tool',
  pattern: '',
})
const permRuleBusy = ref(false)
onMounted(() => {
  void refreshPermissions()
  void refreshSecurity()
})

// ---- Security Center, Workspace Trust & MCP Schema Pins ----------------------------------
const secScanBusy = ref<Record<string, boolean>>({})
const secScanReports = reactive<Record<string, SecurityScanReport>>({})
const secTrustBusy = ref<Record<string, boolean>>({})
const secPinBusy = ref<Record<string, boolean>>({})

async function toggleTrustEnforcement(enforced: boolean) {
  try {
    await setWorkspaceTrustEnforced(enforced)
    toast(enforced ? 'Workspace Trust enforcement enabled' : 'Workspace Trust enforcement disabled', 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e?.message || 'Could not update Workspace Trust setting', 'error')
  }
}

async function toggleProjectTrust(projectId: string, name: string, trusted: boolean) {
  if (secTrustBusy.value[projectId]) return
  secTrustBusy.value[projectId] = true
  try {
    await setWorkspaceTrust(projectId, trusted)
    toast(trusted ? `Trusted workspace "${name}"` : `Marked "${name}" as untrusted`, 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e?.message || 'Could not update workspace trust', 'error')
  } finally {
    secTrustBusy.value[projectId] = false
  }
}

async function auditProjectSecurity(projectId: string, name: string) {
  if (secScanBusy.value[projectId]) return
  secScanBusy.value[projectId] = true
  try {
    const rep = await runSecurityScan(projectId, 'full', true)
    secScanReports[projectId] = rep
    const crit = rep.summary.critical
    const high = rep.summary.high
    if (crit > 0 || high > 0) {
      toast(`${name}: ${crit} critical, ${high} high finding${crit + high === 1 ? '' : 's'}`, 'error', { duration: 3600 })
    } else if (rep.summary.total > 0) {
      toast(`${name}: ${rep.summary.total} medium/low finding${rep.summary.total === 1 ? '' : 's'}`, 'info', { duration: 2800 })
    } else {
      toast(`${name}: clean scan (${rep.files_scanned} files checked)`, 'success', { duration: 2200 })
    }
  } catch (e: any) {
    toast(e?.message || 'Security scan failed', 'error')
  } finally {
    secScanBusy.value[projectId] = false
  }
}

async function reapprovePin(server: string, pendingSha?: string) {
  if (secPinBusy.value[server]) return
  secPinBusy.value[server] = true
  try {
    await approveMcpPin(server, pendingSha || undefined)
    toast(`Approved updated MCP schema for ${server}`, 'success', { duration: 2000 })
  } catch (e: any) {
    toast(e?.message || 'Could not approve MCP pin', 'error')
  } finally {
    secPinBusy.value[server] = false
  }
}

async function resetPin(server: string) {
  if (secPinBusy.value[server]) return
  secPinBusy.value[server] = true
  try {
    await removeMcpPin(server)
    toast(`Reset MCP schema pin for ${server}`, 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e?.message || 'Could not remove MCP pin', 'error')
  } finally {
    secPinBusy.value[server] = false
  }
}

async function pickDefaultPermMode(mode: PermissionMode) {
  try {
    await setDefaultPermissionMode(mode)
    toast(`Default Local Permissions set to ${PERMISSION_MODES.find((m) => m.id === mode)?.label || mode}`, 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e?.message || 'Could not update default permission mode', 'error')
  }
}

async function createAllowRule() {
  const pat = permRuleForm.pattern.trim()
  if (!pat || permRuleBusy.value) return
  permRuleBusy.value = true
  try {
    await addPermissionRule(permRuleForm.kind, pat, guardScope.value || 'global')
    permRuleForm.pattern = ''
    toast(`Always allowing "${pat}"`, 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e?.message || 'Could not add allow rule', 'error')
  } finally {
    permRuleBusy.value = false
  }
}

async function removeAllowRule(id: string) {
  try {
    await deletePermissionRule(id)
    toast('Allow rule removed', 'success', { duration: 1600 })
  } catch (e: any) {
    toast(e?.message || 'Could not remove rule', 'error')
  }
}

// ---- Lighthouse & in-app browser integration ---------------------------------------------
interface LighthouseStatus {
  installed: boolean
  lighthouse_path: string
  browser_found: boolean
  browser_path: string
  ready: boolean
  recent: any[]
}
const lhStatus = ref<LighthouseStatus | null>(null)
const lhInstalling = ref(false)
async function loadLighthouseStatus() {
  try {
    lhStatus.value = await api.get('lighthouse/status')
  } catch {
    /* ignore */
  }
}
async function installLighthouse() {
  lhInstalling.value = true
  try {
    lhStatus.value = await api.post('lighthouse/install')
    toast('Lighthouse installed and ready', 'success')
  } catch (e: any) {
    toast(e?.message || 'Could not install Lighthouse', 'error')
  } finally {
    lhInstalling.value = false
  }
}
onMounted(() => loadLighthouseStatus())

// ---- prices ------------------------------------------------------------------------------
interface Price {
  pattern: string
  input: number
  output: number
  cache_read: number
  cache_write: number
  cache_write_1h?: number
}
const defaults = ref<Price[]>([])
const livePricesAt = ref(0)
const livePricesCount = ref(0)
const refreshingPrices = ref(false)
onMounted(() => refreshSeats(false).catch(() => {}))
const custom = ref<Price[]>([])
const showDefaults = ref(false)
async function loadPricesMeta() {
  try {
    const r = await api.get('prices')
    defaults.value = r.defaults || []
    livePricesAt.value = r.live_updated_at || 0
    livePricesCount.value = r.live_count || 0
  } catch {
    /* table simply stays empty */
  }
}
async function refreshLivePricesNow() {
  refreshingPrices.value = true
  try {
    const r = await api.post('prices/refresh')
    livePricesAt.value = r.updated_at || Date.now()
    livePricesCount.value = r.count || livePricesCount.value
    if (Array.isArray(r.seats)) state.seats = r.seats
    else await refreshSeats(true)
    if (orCatalogOpen.value) await searchOpenRouterModels()
    toast(`Synced live prices for ${r.count} models`, 'success')
  } catch (e: any) {
    toast(e?.message || 'Could not sync live model prices', 'error')
  } finally {
    refreshingPrices.value = false
  }
}
onMounted(async () => {
  await loadPricesMeta()
  try {
    custom.value = JSON.parse(setting('prices', '[]'))
  } catch {
    custom.value = []
  }
  savedPrices.value = JSON.stringify(custom.value)
})
const savedPrices = ref('[]')
const savingPrices = ref(false)
const pricesDirty = computed(() => JSON.stringify(custom.value) !== savedPrices.value)
function addPrice() {
  custom.value.push({ pattern: '', input: 0, output: 0, cache_read: 0, cache_write: 0 })
}
async function savePrices() {
  const rows = custom.value
    .filter((p) => p.pattern.trim())
    .map((p) => ({ pattern: p.pattern.trim(), input: +p.input || 0, output: +p.output || 0, cache_read: +p.cache_read || 0, cache_write: +p.cache_write || 0 }))
  savingPrices.value = true
  try {
    await saveSettings({ prices: JSON.stringify(rows) })
    custom.value = rows
    savedPrices.value = JSON.stringify(rows)
    toast('Prices saved. The spend audit uses them straight away.', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    savingPrices.value = false
  }
}

// ---- voice & live chat settings ----------------------------------------------------------
const voiceForm = reactive({
  whisperUrl: setting('voice.whisper_url', ''),
  whisperCliPath: setting('voice.whisper_cli_path', ''),
  whisperModel: setting('voice.whisper_model', ''),
  ttsUrl: setting('voice.tts_url', ''),
  ttsRate: setting('voice.tts_rate', '1.05'),
  vadSilence: setting('voice.vad_silence_ms', '1500'),
  language: setting('voice.language', 'en'),
  geminiKey: '',
  openaiKey: '',
})
const savingKey = ref<'' | 'gemini' | 'openai'>('')
const loadingGeminiVoices = ref(false)
const extraGeminiVoices = ref<{ value: string; label: string; hint?: string }[]>([])
const browserVoices = ref<{ value: string; label: string; hint?: string }[]>([])

function loadBrowserVoices() {
  const list = listBrowserVoices()
  browserVoices.value = [
    { value: '', label: 'Automatic (best natural OS voice)' },
    ...list.slice(0, 80).map((v) => ({ value: v.name, label: v.name, hint: v.lang })),
  ]
}
onMounted(() => {
  void refreshVoiceStatus()
  loadBrowserVoices()
  if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
    window.speechSynthesis.addEventListener?.('voiceschanged', loadBrowserVoices)
  }
})
const offVoiceAct = onAct('settings:voice', () => {
  selectTab('voice')
})
onBeforeUnmount(() => {
  offVoiceAct()
  if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
    window.speechSynthesis.removeEventListener?.('voiceschanged', loadBrowserVoices)
  }
})

const isWindowsHost = computed(() => state.computer?.platform === 'windows' || (typeof navigator !== 'undefined' && /win/i.test(navigator.platform || navigator.userAgent || '')))
const sttOptions = computed(() => {
  const base = [
    { value: 'auto', label: 'Auto (local-first)', hint: 'Whisper -> API -> OS / browser' },
    { value: 'local', label: 'Local only (offline)', hint: isWindowsHost.value ? 'Whisper or Windows Speech' : 'Offline Whisper' },
    { value: 'browser', label: 'Browser Web Speech', hint: 'Built-in when supported' },
    { value: 'whisper_http', label: 'Local Whisper HTTP', hint: 'whisper.cpp / faster-whisper' },
    { value: 'whisper_cli', label: 'Local whisper-cli', hint: 'Offline CLI executable' },
  ]
  if (isWindowsHost.value) {
    base.push({ value: 'windows_speech', label: 'Windows offline Speech', hint: 'Built-in System.Speech' })
  }
  base.push(
    { value: 'gemini', label: 'Gemini (Live Transcribe / API)', hint: 'Needs Gemini key' },
    { value: 'openai', label: 'OpenAI Whisper API', hint: 'Needs OpenAI key' },
  )
  return base
})

const localPack = computed(() => voiceState.status?.local_pack || null)
const localInstall = computed(() => localPack.value?.install || null)
const localPackReady = computed(() => !!localPack.value?.ready)
const localVoiceOptions = computed(() =>
  (localPack.value?.available_voices || []).map((v) => ({
    value: v.id,
    label: v.label,
    hint: v.installed ? (v.hint ? `Installed · ${v.hint}` : 'Installed') : `1-click download (~63 MB)${v.hint ? ' · ' + v.hint : ''}`,
  })),
)

const ttsOptions = [
  { value: 'auto', label: 'Auto (best neural voice)', hint: 'Offline Piper -> Gemini -> OpenAI -> OS' },
  { value: 'piper', label: 'Local neural voice (Piper)', hint: '100% offline · 1-click install' },
  { value: 'gemini', label: 'Gemini 3.8 Flash-Lite TTS', hint: 'Studio neural voice (Gemini key)' },
  { value: 'openai', label: 'OpenAI TTS (neural)', hint: 'gpt-4o-mini-tts (OpenAI key)' },
  { value: 'local_http', label: 'Custom local TTS server', hint: 'OpenAI-compatible URL' },
  { value: 'browser', label: 'System / OS voice', hint: 'Basic offline fallback' },
]

const resolvedTtsBadge = computed(() => {
  const pref = setting('voice.tts_engine', 'auto')
  const eff = pref === 'auto' ? voiceState.status?.recommended_tts_provider || 'browser' : pref
  if (eff === 'piper') return `Offline Neural (${localVoiceLabel()})`
  if (eff === 'gemini') return `Gemini 3.8 Neural (${setting('voice.gemini_voice', 'Kore')})`
  if (eff === 'openai') return `OpenAI Neural (${setting('voice.openai_voice', 'marin')})`
  if (eff === 'local_http') return 'Local Neural TTS'
  return 'Basic OS voice'
})

async function enableLocalPack(voiceId = '') {
  try {
    const ok = await installLocalVoicePack(voiceId)
    if (ok) {
      toast(voiceId ? `Local voice ready: ${localVoiceLabel(voiceId)}` : 'Local neural voice ready (Piper + Whisper)', 'success')
    } else {
      toast(localInstall.value?.error || 'Could not install local neural voice', 'error')
    }
  } catch (e: any) {
    toast(e?.message || 'Could not start local voice install', 'error')
  }
}

async function selectLocalVoice(voiceId: string) {
  const installed = !!localPack.value?.installed_voices?.includes(voiceId)
  if (installed && localPack.value?.piper_ready) {
    const patch: Record<string, string> = { 'voice.local_voice': voiceId }
    if (setting('voice.tts_engine', 'auto') === 'browser') patch['voice.tts_engine'] = 'auto'
    await saveSettings(patch)
    await refreshVoiceStatus()
    toast(`Local voice set to ${localVoiceLabel(voiceId)}`, 'success', { duration: 1600 })
  } else {
    await enableLocalPack(voiceId)
  }
}

async function uninstallLocalPack() {
  const ok = await confirm({
    title: 'Remove local neural voice pack?',
    body: 'Deletes the downloaded Piper neural voices and Whisper model from ~/.keystone/voice. You can re-enable them in one click anytime.',
    confirmLabel: 'Remove pack',
    danger: true,
  })
  if (!ok) return
  try {
    await removeLocalVoicePack()
    toast('Local neural voice pack removed', 'success')
  } catch (e: any) {
    toast(e?.message || 'Could not remove local voice pack', 'error')
  }
}

const liveProviderOptions = [
  { value: 'auto', label: 'Auto', hint: 'Uses active seat or live API' },
  { value: 'local', label: 'Active thread seat', hint: 'Uses Workspace seat, model & mode' },
  { value: 'gemini', label: 'Gemini 4 Live', hint: 'Full-duplex WebSocket in thread' },
  { value: 'openai', label: 'OpenAI Realtime', hint: 'Full-duplex WebRTC in thread' },
]

const geminiThinkingOptions = [
  { value: 'minimal', label: 'Fast (lowest latency)', hint: 'Instant replies' },
  { value: 'low', label: 'Background reasoning (Low)', hint: 'Speaks updates while thinking' },
  { value: 'medium', label: 'Background reasoning (Medium)', hint: 'Deeper multi-step reasoning' },
]

const geminiVoiceOptions = computed(() => {
  if (extraGeminiVoices.value.length) return extraGeminiVoices.value
  const fromStatus = voiceState.status?.gemini_voices || []
  return fromStatus.map((v) => ({ value: v.id, label: v.label, hint: v.hint }))
})

const openaiVoiceOptions = computed(() => {
  const fromStatus = voiceState.status?.openai_voices || []
  return fromStatus.map((v) => ({ value: v.id, label: v.label, hint: v.hint }))
})

async function setVoiceSetting(key: string, value: string | boolean | number) {
  await saveSettings({ [key]: value })
  await refreshVoiceStatus()
  toast('Voice setting saved', 'success', { duration: 1500 })
}

async function saveVoiceEndpoints() {
  const rate = Math.max(0.6, Math.min(1.8, Number(voiceForm.ttsRate) || 1.05))
  const vad = Math.max(600, Math.min(4000, Math.round(Number(voiceForm.vadSilence) || 1500)))
  voiceForm.ttsRate = String(rate)
  voiceForm.vadSilence = String(vad)
  await saveSettings({
    'voice.whisper_url': voiceForm.whisperUrl.trim(),
    'voice.whisper_cli_path': voiceForm.whisperCliPath.trim(),
    'voice.whisper_model': voiceForm.whisperModel.trim(),
    'voice.tts_url': voiceForm.ttsUrl.trim(),
    'voice.tts_rate': rate,
    'voice.vad_silence_ms': vad,
    'voice.language': voiceForm.language.trim() || 'en',
  })
  await refreshVoiceStatus()
  toast('Voice settings saved', 'success', { duration: 1600 })
}

async function saveVoiceKey(provider: 'gemini' | 'openai', clear = false) {
  savingKey.value = provider
  try {
    const val = clear ? '' : (provider === 'gemini' ? voiceForm.geminiKey : voiceForm.openaiKey).trim()
    if (!clear && !val) return
    const payload = provider === 'gemini' ? { gemini_api_key: val } : { openai_api_key: val }
    voiceState.status = await api.put('voice/keys', payload)
    void loadMediaStatus()
    if (provider === 'gemini') voiceForm.geminiKey = ''
    else voiceForm.openaiKey = ''
    toast(clear ? `${provider === 'gemini' ? 'Gemini' : 'OpenAI'} voice key cleared` : `${provider === 'gemini' ? 'Gemini' : 'OpenAI'} voice key saved locally`, 'success')
  } catch (e: any) {
    toast(e?.message || 'Could not update key', 'error')
  } finally {
    savingKey.value = ''
  }
}

async function loadMoreGeminiVoices() {
  loadingGeminiVoices.value = true
  try {
    const r = await api.get('voice/voices')
    extraGeminiVoices.value = (r.voices || []).map((v: any) => ({ value: v.id, label: v.label, hint: v.hint }))
    toast(`Loaded ${extraGeminiVoices.value.length} preset voices`, 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e?.message || 'Could not load voices', 'error')
  } finally {
    loadingGeminiVoices.value = false
  }
}

function testSpeak() {
  if (voiceState.speaking) {
    stopSpeaking()
    return
  }
  void speakText('Keystone voice is ready. Speak naturally to talk with your coding agents.', { markdown: false })
}

// ---- appearance themes -------------------------------------------------------------------
const THEME_CHOICES: { id: Theme; label: string; desc: string; icon: string }[] = [
  { id: 'system', label: 'Match system', desc: 'Follows your OS light or dark preference.', icon: 'monitor' },
  { id: 'light', label: 'Light', desc: 'Warm alabaster canvas with obsidian rail.', icon: 'sun' },
  { id: 'dark', label: 'Dark', desc: 'Low-glare charcoal canvas for long sessions.', icon: 'moon' },
]

function openDockedBrowser() {
  setBrowserDock(true)
  go('workspace')
}
</script>

<template>
  <div class="settings-host">
  <div class="settings-shell view-in">
    <!-- Left Settings Navigation -->
    <aside class="s-nav" aria-label="Settings navigation">
      <div class="s-nav-top">
        <div class="s-nav-head">
          <h2>Settings</h2>
          <kbd class="s-nav-kbd">{{ kbd('mod+,') }}</kbd>
        </div>
        <div class="searchbox s-filter">
          <Icon name="search" :size="14" />
          <input
            v-model="tabFilter"
            type="text"
            placeholder="Filter settings…"
            aria-label="Filter settings pages"
            @keydown.enter.prevent="jumpFirstFiltered"
            @keydown.esc.stop="tabFilter = ''"
          />
          <button v-if="tabFilter" type="button" class="icon-btn" aria-label="Clear filter" @click="tabFilter = ''">
            <Icon name="x" :size="13" />
          </button>
        </div>
      </div>

      <div ref="tablistEl" class="s-tablist" role="tablist" aria-label="Settings sections" @keydown="onTabKeyDown">
        <template v-for="g in groupedTabs" :key="g.name">
          <div class="s-nav-group" role="presentation">{{ g.name }}</div>
          <button
            v-for="t in g.items"
            :id="'stab-' + t.id"
            :key="t.id"
            type="button"
            role="tab"
            class="s-tab"
            :aria-selected="activeTab === t.id ? 'true' : 'false'"
            :tabindex="activeTab === t.id ? 0 : -1"
            @click="selectTab(t.id)"
          >
            <Icon :name="t.icon" :size="15" />
            <span class="s-tab-lbl truncate">{{ t.label }}</span>
            <span v-if="t.id === 'seats' && needSetup.length" class="s-tab-dot warn" :title="needSetup.length + ' need setup'"></span>
            <span v-else-if="t.id === 'seats'" class="s-tab-badge num">{{ readyAgentsCount }}</span>
            <span v-else-if="t.id === 'integrations' && panelCounts.mcp > 0" class="s-tab-badge num">{{ panelCounts.mcp }}</span>
            <span v-else-if="t.id === 'automations' && panelCounts.automationsActive > 0" class="s-tab-badge accent num">{{ panelCounts.automationsActive }}</span>
          </button>
        </template>
        <p v-if="!filteredTabs.length" class="s-nav-empty small faint">No settings match "{{ tabFilter }}".</p>
      </div>

      <div class="s-nav-foot">
        <button
          type="button"
          v-tip="'Copy local data folder path (' + state.dataDir + ')'"
          class="s-foot-btn small faint"
          @click="copyText(state.dataDir, 'Data folder path copied')"
        >
          <Icon name="folder" :size="13" />
          <span class="truncate">Local data folder</span>
          <Icon name="copy" :size="12" class="s-foot-copy" />
        </button>
      </div>
    </aside>

    <!-- Right Settings Content Canvas -->
    <div ref="bodyEl" class="s-body">
      <div class="s-content">
        <!-- Contextual Page Header -->
        <header class="s-head">
          <div class="s-head-text">
            <span class="s-eyebrow">{{ activeMeta.group }}</span>
            <h1>{{ activeMeta.label }}</h1>
            <p class="muted">{{ activeMeta.subtitle }}</p>
          </div>
          <div class="s-head-act">
            <button
              v-if="activeTab === 'seats'"
              type="button"
              v-tip.bottom="'Look for agent CLIs and re-read their versions'"
              class="btn"
              :class="{ busy: refreshing }"
              :disabled="refreshing"
              @click="refresh"
            >
              <span v-if="refreshing" class="spin"></span><Icon v-else name="refresh" :size="14" /> {{ refreshing ? 'Checking' : 'Check again' }}
            </button>

            <Picker
              v-else-if="activeTab === 'guardrails' && state.projects.length"
              v-model="guardScope"
              label="Guardrails scope"
              heading="Apply settings to"
              :options="guardScopeOptions"
              style="min-width: 195px"
            />

            <button
              v-else-if="activeTab === 'voice'"
              type="button"
              class="btn primary"
              @click="go('workspace'), nextTick(() => act('voice:live'))"
            >
              <Icon name="audio-lines" :size="14" /> Start Live Voice
            </button>

            <button
              v-else-if="activeTab === 'integrations'"
              type="button"
              class="btn"
              @click="openDockedBrowser"
            >
              <Icon name="globe" :size="14" /> Open browser
            </button>
          </div>
        </header>

        <!-- Panels container (zero gap so hidden="until-found" panels occupy zero vertical space) -->
        <div class="s-panels">
          <!-- ================================================================ TAB 1: AGENTS & SEATS -->
          <div
            role="tabpanel"
            aria-labelledby="stab-seats"
            :hidden="activeTab !== 'seats' ? ('until-found' as any) : undefined"
            @beforematch="selectTab('seats')"
          >
            <div class="s-pane">
              <div v-if="needSetup.length" class="setup-bar" role="status">
                <Icon name="info" :size="16" />
                <span class="grow">
                  {{ needSetup.length === 1 ? needSetup[0].name + ' needs' : needSetup.length + ' seats need' }} a few steps before {{ needSetup.length === 1 ? 'it' : 'they' }} can answer. Keystone launches each CLI locally without seeing your credentials.
                </span>
                <button type="button" class="btn sm primary" @click="setupFor = needSetup[0].id">Set up {{ needSetup[0].name }}</button>
              </div>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Installed &amp; available CLIs</h3>
                    <p class="small muted">Right-click any seat card for path, version, and install actions.</p>
                  </div>
                  <span class="chip num">{{ readyAgentsCount }} / {{ agents.length }} ready</span>
                </div>

                <div class="seats-grid">
                  <article
                    v-for="s in agents"
                    :key="s.id"
                    class="panel seat"
                    :class="{ off: !s.installed, checking: refreshing }"
                    @contextmenu="seatMenu($event, s)"
                  >
                    <header class="seat-top">
                      <span class="dot" :class="{ on: s.installed && !seatNeed(s) }"></span>
                      <div class="seat-id grow">
                        <h4>{{ s.name }}</h4>
                        <span class="faint small">{{ s.vendor }}</span>
                      </div>
                      <span
                        v-if="s.installed && s.kind === 'agent' && !s.verified"
                        v-tip="'The adapter follows this CLI\'s documented output format but has not been run end to end on this machine.'"
                        class="chip warn"
                      >
                        <Icon name="warn" :size="12" /> Untested
                      </span>
                      <span v-else-if="s.installed && seatNeed(s)" class="chip warn">
                        <Icon name="warn" :size="12" /> {{ NEED_LABEL[seatNeed(s)] }}
                      </span>
                      <span v-else-if="s.installed" class="chip good">
                        <Icon name="success" :size="12" /> Ready
                      </span>
                      <span v-else class="chip">Not installed</span>
                    </header>

                    <p v-if="s.installed" v-tip="s.path" class="small muted mono truncate">
                      {{ s.version ? s.version + ' · ' : '' }}{{ s.path }}
                    </p>
                    <p v-if="s.installed && s.auth.detail" class="small auth-line" :class="s.auth.state">
                      <Icon :name="s.auth.state === 'ok' ? 'key' : 'warn'" :size="13" /> {{ s.auth.detail }}
                    </p>
                    <p v-if="s.note" class="small muted">{{ s.note }}</p>
                    <p v-if="!s.installed && s.install.command" class="small">
                      <span class="muted">Install runs </span><code>{{ s.install.command }}</code>
                      <button
                        type="button"
                        v-tip="'Copy command'"
                        class="icon-btn inline-copy"
                        aria-label="Copy install command"
                        @click="copyText(s.install.command, 'Command copied')"
                      >
                        <Icon name="copy" :size="13" />
                      </button>
                    </p>
                    <p v-if="!s.installed && s.install.reason" class="small muted">{{ s.install.reason }}</p>

                    <div v-if="jobFor(s)" class="job" :class="jobFor(s)!.state" role="status">
                      <div class="job-top small">
                        <span v-if="jobFor(s)!.state === 'running'" class="spin"></span>
                        <Icon v-else :name="jobFor(s)!.state === 'ok' ? 'success' : 'warn'" :size="14" />
                        <span class="grow">{{ jobTitle(jobFor(s)!) }}</span>
                        <button v-if="jobFor(s)!.state !== 'running'" type="button" v-tip="'Dismiss'" class="icon-btn" aria-label="Dismiss" @click="dismissJob(s)">
                          <Icon name="x" :size="13" />
                        </button>
                      </div>
                      <div class="job-actions">
                        <button type="button" class="btn sm quiet" :aria-expanded="showLog(s, jobFor(s)!)" @click="logOpen[s.id] = !showLog(s, jobFor(s)!)">
                          <Icon name="terminal" :size="13" /> {{ showLog(s, jobFor(s)!) ? 'Hide output' : 'Show output' }}
                        </button>
                        <button v-if="jobFor(s)!.log" type="button" class="btn sm quiet" @click="copyText(jobFor(s)!.command + '\n' + jobFor(s)!.log, 'Output copied')">
                          <Icon name="copy" :size="13" /> Copy output
                        </button>
                        <button v-if="jobFor(s)!.state === 'ok' && jobFor(s)!.action === 'install' && seatNeed(s)" type="button" class="btn sm primary" @click="setupFor = s.id">
                          Continue setup <Icon name="arrow" :size="13" />
                        </button>
                      </div>
                      <pre v-if="showLog(s, jobFor(s)!)" class="job-log mono">{{ '> ' + jobFor(s)!.command + '\n' + (jobFor(s)!.log || (jobFor(s)!.state === 'running' ? 'Waiting for npm' : 'npm printed nothing.')) }}</pre>
                    </div>

                    <div v-if="limitsFor(s)" class="limits">
                      <div v-for="w in limitsFor(s)!.windows" :key="w.label" class="limit">
                        <div class="limit-top small">
                          <span>{{ w.label }}</span>
                          <span class="num">
                            <template v-if="w.used !== null">{{ Math.round(w.used * 100) }}% used</template>
                            <template v-else>{{ w.detail || 'Unlimited' }}</template>
                            <template v-if="w.resets">, {{ resetText(w.resets) }}</template>
                          </span>
                        </div>
                        <div v-if="w.used !== null" class="track">
                          <div class="fillbar" :class="w.severity" :style="{ width: Math.max(1, Math.min(100, w.used * 100)) + '%' }"></div>
                        </div>
                      </div>
                      <div class="limit-foot small">
                        <span v-if="limitsFor(s)!.overage" :class="['ov-lbl', limitsFor(s)!.overage!.tone]">{{ limitsFor(s)!.overage!.label }}</span>
                        <span v-if="limitsFor(s)!.at" class="faint">Updated {{ limitsAge(limitsFor(s)!.at) }}</span>
                      </div>
                    </div>

                    <div v-if="s.models.length" class="models">
                      <span
                        v-for="m in expandedModels[s.id] ? s.models : s.models.slice(0, 6)"
                        :key="m.id"
                        v-tip="m.id + (m.badge ? ' · ' + m.badge : '') + (m.price_label ? ' · ' + m.price_label : '')"
                        class="chip"
                        @contextmenu="openMenu($event, [{ label: 'Copy model id', icon: 'copy', run: () => copyText(m.id) }])"
                      >
                        {{ m.label }}<span v-if="m.badge" class="faint"> {{ m.badge }}</span><span v-if="m.price_label" class="faint num"> · {{ m.price_label }}</span>
                      </span>
                      <button v-if="s.models.length > 6" type="button" class="chip chip-btn" @click="expandedModels[s.id] = !expandedModels[s.id]">
                        {{ expandedModels[s.id] ? 'Show fewer' : `+${s.models.length - 6} more` }}
                      </button>
                    </div>

                    <div v-if="s.kind !== 'tool'" class="pathrow">
                      <template v-if="pathEdit === s.id">
                        <input
                          v-model="pathText"
                          class="field grow mono"
                          placeholder="Full path to the executable. Leave empty to detect."
                          aria-label="Path to the executable"
                          @keydown.enter="savePath(s)"
                          @keydown.esc.stop="pathEdit = ''"
                        />
                        <button type="button" class="btn sm primary" @click="savePath(s)">Save</button>
                        <button type="button" class="btn sm quiet" @click="pathEdit = ''">Cancel</button>
                      </template>
                      <template v-else>
                        <button v-if="canSetUp(s) && seatNeed(s)" type="button" class="btn sm primary" :class="{ busy: state.setup[s.id]?.state === 'running' }" @click="setupFor = s.id">
                          <Icon :name="s.installed ? 'key' : 'download'" :size="13" /> {{ s.installed ? 'Finish setup' : 'Set up' }}
                        </button>
                        <button v-else-if="canSetUp(s)" type="button" v-tip="'Switch account, sign out, or send a test message'" class="btn sm" @click="setupFor = s.id">
                          <Icon name="key" :size="13" /> Account &amp; test
                        </button>
                        <button v-else-if="!s.installed && s.docs_url" type="button" class="btn sm" @click="openDocs(s)">
                          <Icon name="external" :size="13" /> Install guide
                        </button>
                        <button type="button" class="btn sm quiet" @click="editPath(s)">
                          {{ setting(`seat.${s.id}.path`) ? 'Custom path' : 'Set path' }}
                        </button>
                        <span class="grow"></span>
                        <button type="button" v-tip="'Hide from pickers without uninstalling'" class="btn sm quiet" @click="setHidden(s, true)">
                          <Icon name="hide" :size="13" /> Hide
                        </button>
                        <button
                          v-if="s.installed"
                          type="button"
                          v-tip="s.uninstall.available ? 'Remove this CLI from your computer' : s.uninstall.reason"
                          class="btn sm quiet danger"
                          :disabled="anyBusy"
                          @click="uninstall(s)"
                        >
                          <Icon name="trash" :size="13" />
                        </button>
                      </template>
                    </div>
                  </article>
                </div>
              </section>

              <!-- OpenRouter setup & live 300+ model catalog browser -->
              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>OpenRouter (300+ models via one key)</h3>
                    <p class="small muted">Use Claude, GPT-5, Gemini, DeepSeek, Grok, and Qwen with full file, shell, browser, image, and Computer Use tool calling.</p>
                  </div>
                  <div class="s-group-actions">
                    <span v-if="state.openrouter?.configured" class="chip good">
                      <Icon name="key" :size="11" /> {{ state.openrouter.source === 'env' ? 'OPENROUTER_API_KEY env' : 'API key saved' }}
                    </span>
                    <span v-else class="chip">Not configured</span>
                  </div>
                </div>
                <div class="panel s-surface">
                  <div class="s-row s-row-stack">
                    <div class="v-key-row">
                      <input
                        v-model="orForm.apiKey"
                        type="password"
                        class="field grow mono"
                        autocomplete="off"
                        aria-label="OpenRouter API key"
                        :placeholder="state.openrouter?.configured ? 'Replace saved OpenRouter API key…' : 'Paste sk-or-v1-… (from openrouter.ai/keys)'"
                        @keydown.enter="saveOpenRouterKey(false)"
                      />
                      <button type="button" class="btn sm primary" :disabled="!orForm.apiKey.trim() || orSaving" @click="saveOpenRouterKey(false)">Save</button>
                      <button v-if="state.openrouter?.configured" type="button" class="btn sm" :class="{ busy: orTesting }" :disabled="orTesting" @click="testOpenRouter">
                        <span v-if="orTesting" class="spin sm"></span><Icon v-else name="bolt" :size="12" /> Test
                      </button>
                      <button v-if="state.openrouter?.source === 'saved'" type="button" class="btn sm quiet" :disabled="orSaving" @click="saveOpenRouterKey(true)">Clear</button>
                    </div>
                    <div class="v-grid">
                      <div>
                        <label class="lbl" for="or-base">Base URL (optional)</label>
                        <input id="or-base" v-model="orForm.baseUrl" class="field wide mono" placeholder="https://openrouter.ai/api/v1" @change="saveOpenRouterBase" />
                      </div>
                      <div class="or-cat-ctrl">
                        <label class="lbl">Model catalog &amp; live prices</label>
                        <div class="s-group-actions">
                          <button
                            type="button"
                            class="btn sm"
                            @click="orCatalogOpen = !orCatalogOpen; if (orCatalogOpen && !orCatalog.length) searchOpenRouterModels()"
                          >
                            <Icon name="search" :size="13" /> {{ orCatalogOpen ? 'Hide catalog' : `Browse ${state.openrouter?.catalog_count || livePricesCount || ''} models` }}
                          </button>
                          <button type="button" class="btn sm quiet" :disabled="refreshingPrices" @click="refreshLivePricesNow">
                            <Icon name="refresh" :size="12" :class="{ turning: refreshingPrices }" /> Sync prices
                          </button>
                        </div>
                      </div>
                    </div>
                    <div v-if="orCatalogOpen" class="or-catalog">
                      <div class="v-key-row">
                        <input
                          v-model="orSearch"
                          class="field grow"
                          placeholder="Filter OpenRouter models (e.g. claude, gpt-5, gemini, deepseek, free)…"
                          @input="searchOpenRouterModels"
                        />
                        <span class="small faint num">{{ orCatalogTotal }} total</span>
                      </div>
                      <div v-if="orLoadingCatalog" class="small muted pad">Loading live catalog…</div>
                      <div v-else-if="orCatalog.length" class="or-list">
                        <div v-for="m in orCatalog" :key="m.id" class="or-item">
                          <div class="grow minw0">
                            <div class="or-item-top">
                              <strong class="truncate">{{ m.name }}</strong>
                              <span class="chip num">{{ m.price_label }}</span>
                              <span v-if="m.supports_image_out" class="chip">Image</span>
                            </div>
                            <div class="small faint mono truncate">{{ m.id }} · {{ Math.round(m.ctx / 1000) }}k ctx</div>
                          </div>
                          <button type="button" class="btn sm" :class="m.pinned ? 'primary' : 'quiet'" @click="toggleOpenRouterPin(m.id)">
                            <Icon name="pin" :size="12" /> {{ m.pinned ? 'Pinned' : 'Pin' }}
                          </button>
                        </div>
                      </div>
                      <p v-else class="small muted">No cached catalog yet. Click <strong>Sync prices</strong> to download live OpenRouter models and pricing.</p>
                    </div>
                  </div>
                </div>
              </section>

              <section v-if="hiddenSeats.length" class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Hidden seats</h3>
                    <p class="small muted">Removed from Workspace pickers without uninstalling.</p>
                  </div>
                </div>
                <div class="panel s-surface">
                  <div class="s-row">
                    <div class="models">
                      <button v-for="h in hiddenSeats" :key="h.id" type="button" v-tip="'Restore ' + h.name" class="chip chip-btn" @click="setHidden(h, false)">
                        <Icon name="show" :size="12" /> {{ h.name }}
                      </button>
                    </div>
                  </div>
                </div>
              </section>

              <section v-if="tools.length" class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Companion tools</h3>
                    <p class="small muted">Detected locally for git diffs, PR creation, and workspace actions.</p>
                  </div>
                </div>
                <div class="panel s-surface">
                  <div class="s-row">
                    <div class="models">
                      <span v-for="t in tools" :key="t.id" v-tip="t.note || t.path" class="chip" :class="t.installed ? 'good' : 'warn'">
                        <Icon :name="t.installed ? 'success' : 'warn'" :size="11" />
                        {{ t.name }} {{ t.installed ? shortVersion(t.version) : 'missing' }}
                      </span>
                    </div>
                  </div>
                </div>
              </section>
            </div>
          </div>

          <!-- ================================================================ TAB 2: MODELS & BUDGETS -->
          <div
            role="tabpanel"
            aria-labelledby="stab-models"
            :hidden="activeTab !== 'models' ? ('until-found' as any) : undefined"
            @beforematch="selectTab('models')"
          >
            <div class="s-pane">
              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Smart Tier routing</h3>
                    <p class="small muted">
                      Classifies each request locally and automatically sets both the model and reasoning effort for Light, Standard, or Deep. Every model dropdown shows live per-1M token costs.
                    </p>
                  </div>
                  <div class="s-group-actions">
                    <span v-if="livePricesAt" class="chip good">Live prices · {{ limitsAge(livePricesAt) }}</span>
                    <button type="button" class="btn sm" :disabled="refreshingPrices" @click="refreshLivePricesNow">
                      <Icon name="refresh" :size="12" :class="{ turning: refreshingPrices }" /> {{ refreshingPrices ? 'Syncing…' : 'Refresh prices' }}
                    </button>
                  </div>
                </div>
                <div class="panel s-table-wrap">
                  <table class="tbl">
                    <thead>
                      <tr>
                        <th>Seat</th>
                        <th v-for="t in TIERS" :key="t">{{ TIER_LABEL[t] }}</th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr v-for="s in tierSeats" :key="s.id">
                        <td><strong>{{ s.name }}</strong></td>
                        <td v-for="t in TIERS" :key="t">
                          <div class="s-tier-cell">
                            <Picker
                              :model-value="tierValue(s, t)"
                              :label="`${s.name} ${t} model`"
                              :heading="`${TIER_LABEL[t]} model for ${s.name}`"
                              :options="tierOptions(s, t)"
                              style="width: 100%"
                              @update:model-value="setTier(s, t, $event)"
                            />
                            <div v-if="seatSupportsEffort(s.id)" class="s-tier-effort">
                              <span class="s-tier-effort-lbl small faint"><Icon name="brain" :size="11" /> Effort</span>
                              <Picker
                                :model-value="tierEffortValue(s, t)"
                                :label="`${s.name} ${t} reasoning effort`"
                                :heading="`${TIER_LABEL[t]} reasoning effort for ${s.name}`"
                                :options="tierEffortOptions(s, t)"
                                style="flex: 1; min-width: 0"
                                @update:model-value="setTierEffort(s, t, $event)"
                              />
                            </div>
                          </div>
                        </td>
                      </tr>
                    </tbody>
                  </table>
                  <p v-if="!tierSeats.length" class="small muted pad">No installed seat offers more than one model.</p>
                </div>
                <p class="small faint">Light covers lookups and small edits. Standard covers everyday feature work. Deep covers architecture, hard debugging, and multi-file refactors.</p>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Context compaction &amp; Claude Code</h3>
                    <p class="small muted">Controls seamless in-place context compaction (like Claude Code / Codex) without splitting threads.</p>
                  </div>
                </div>
                <div class="panel s-surface">
                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Auto-compact context in place</span>
                      <p class="small muted">Automatically summarizes and resets the context window inside the same thread once it passes the threshold below — zero popups or duplicate threads.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input class="switch" type="checkbox" role="switch" :checked="autoCompact" @change="setAutoCompact(($event.target as HTMLInputElement).checked)" />
                    </div>
                  </label>

                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Defer specialized tool schemas (lazy tool loading)</span>
                      <p class="small muted">Loads only core tools upfront and hydrates browser, desktop, web, image, and specialized MCP schemas on demand via <code>tool_search</code> — cutting 3k–6k prompt tokens per turn on OpenRouter, Ollama, Codex, and Copilot (Claude Code defers MCP natively).</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input class="switch" type="checkbox" role="switch" :checked="toolsDefer" @change="setToolsDefer(($event.target as HTMLInputElement).checked)" />
                    </div>
                  </label>

                  <div class="s-row">
                    <div class="s-row-info">
                      <label class="s-row-title" for="b-ctx">Auto-compact threshold</label>
                      <p class="small muted">Context token level that triggers automatic in-place compaction (and automatically caps lower before 2×–5× model surcharge cliffs like Haiku 5.5 at 90k or OpenAI at 250k).</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        id="b-ctx"
                        v-model="budget.ctx"
                        class="field num s-num-field"
                        type="number"
                        min="20000"
                        step="10000"
                        @change="saveBudget"
                        @keydown.enter="($event.target as HTMLInputElement).blur()"
                      />
                      <span class="small faint">tokens</span>
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <label class="s-row-title" for="b-turns">Turn count hint</label>
                      <p class="small muted">Highlights the Compact button after this many turns in a thread.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        id="b-turns"
                        v-model="budget.turns"
                        class="field num s-num-field"
                        type="number"
                        min="5"
                        step="5"
                        @change="saveBudget"
                        @keydown.enter="($event.target as HTMLInputElement).blur()"
                      />
                      <span class="small faint">turns</span>
                    </div>
                  </div>

                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Block Claude Fast Mode (avoid 2× surcharge)</span>
                      <p class="small muted">Sets <code>CLAUDE_CODE_DISABLE_FAST_MODE=1</code> so Claude Code cannot toggle 2× Fast Mode pricing or force a full cache rewrite at fast-tier rates.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input class="switch" type="checkbox" role="switch" :checked="claudeDisableFastMode" @change="setClaudeDisableFastMode(($event.target as HTMLInputElement).checked)" />
                    </div>
                  </label>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Claude prompt cache TTL</span>
                      <p class="small muted">Controls <code>CLAUDE_CODE_PROMPT_CACHE_TTL</code>. Use <strong>1 hour</strong> on API keys when you pause more than 5 minutes between turns to avoid paying full cache re-writes.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="claudeCacheTtl"
                        label="Claude prompt cache TTL"
                        heading="Prompt cache TTL"
                        :options="claudeCacheTtlOptions"
                        @update:model-value="setClaudeCacheTtl"
                      />
                    </div>
                  </div>

                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Claude Code Lean mode</span>
                      <p class="small muted">Starts Claude Code without MCP servers or slash-command skills to cut per-request prompt overhead. Hard guardrails and deny rules still run at 0 tokens.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input class="switch" type="checkbox" role="switch" :checked="lean" @change="setLean(($event.target as HTMLInputElement).checked)" />
                    </div>
                  </label>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Predicted next prompts</h3>
                    <p class="small muted">
                      Pre-warms your most likely follow-up on turn end as inline ghost text (<kbd>Tab</kbd> or <kbd>→</kbd> to accept, <kbd>Esc</kbd> to dismiss). Uses ~600 input tokens with zero thinking overhead and caches per turn.
                    </p>
                  </div>
                  <div class="s-group-actions">
                    <span class="chip" :class="predictEnabled ? 'good' : ''">{{ predictActiveLabel }}</span>
                  </div>
                </div>
                <div class="panel s-surface">
                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Inline ghost-text predictions</span>
                      <p class="small muted">Shows a single high-confidence predicted prompt inside the chat composer, calibrated to your phrasing style and live git/browser context.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :checked="predictEnabled"
                        @change="setPredictEnabled(($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </label>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Prediction backend</span>
                      <p class="small muted">Auto picks the fastest ultra-cheap direct API first (~220 ms, &lt;$0.0001/call), then local Ollama ($0), then your signed-in CLI light seat ($0).</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="predictProvider"
                        label="Prediction backend"
                        heading="Predicted next prompt backend"
                        :options="predictProviderOptions"
                        style="width: 100%"
                        @update:model-value="setPredictProvider"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <label class="s-row-title" for="pred-model">Custom model override (optional)</label>
                      <p class="small muted">Leave blank to use the fastest low-cost model for the active backend (e.g. <span class="mono">gemini-3.5-flash-lite</span>, <span class="mono">gpt-4.1-nano</span>, or a small local Ollama model).</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <input
                        id="pred-model"
                        v-model="predictModelDraft"
                        class="field mono"
                        style="width: 100%"
                        placeholder="Default fastest model"
                        @blur="savePredictModel"
                        @keydown.enter="($event.target as HTMLInputElement).blur()"
                      />
                    </div>
                  </div>

                  <div v-if="predictStatus" class="s-row predict-stats-row">
                    <div class="predict-metrics">
                      <div class="pm-cell">
                        <span class="pm-val num">{{ predictAcceptLabel }}</span>
                        <span class="pm-lbl small faint">Accept rate</span>
                      </div>
                      <div class="pm-cell">
                        <span class="pm-val num">{{ predictStatus.stats.avg_latency_ms ? predictStatus.stats.avg_latency_ms + ' ms' : '—' }}</span>
                        <span class="pm-lbl small faint">Avg latency</span>
                      </div>
                      <div class="pm-cell">
                        <span class="pm-val num">{{ tokens((predictStatus.stats.input_tokens || 0) + (predictStatus.stats.output_tokens || 0)) }}</span>
                        <span class="pm-lbl small faint">Tokens ({{ predictStatus.stats.shown || 0 }} shown)</span>
                      </div>
                      <div class="pm-cell">
                        <span class="pm-val num">{{ predictCostLabel }}</span>
                        <span class="pm-lbl small faint">Est. cost</span>
                      </div>
                    </div>
                    <div class="s-row-ctrl">
                      <button
                        type="button"
                        class="btn sm quiet"
                        :disabled="predictResetting || !predictStatus.stats.total"
                        @click="resetPredictStats"
                      >
                        Reset stats
                      </button>
                    </div>
                  </div>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Image generation</h3>
                    <p class="small muted">
                      Generate and edit visual assets from Image Studio, MCP (<span class="mono">image_generate</span>), or <span class="mono">keystone image generate</span> across every agent CLI.
                    </p>
                  </div>
                  <div class="s-group-actions">
                    <span class="chip" :class="mediaStatus?.ready ? 'good' : ''">{{ mediaReadyLabel }}</span>
                    <button type="button" class="btn sm" @click="overlays.imageStudio = true">
                      <Icon name="image" :size="13" /> Open Image Studio
                    </button>
                  </div>
                </div>
                <div class="panel s-surface">
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Default image provider</span>
                      <p class="small muted">Used automatically when you or an agent CLI calls <span class="mono">image_generate</span> without specifying a provider.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="setting('media.provider', 'auto')"
                        label="Default image provider"
                        heading="Image generation provider"
                        :options="mediaProviderOptions"
                        style="width: 100%"
                        @update:model-value="setMediaSetting('media.provider', $event)"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Gemini model (Nano Banana)</span>
                      <p class="small muted">Supports text-to-image, reference-image editing, 1K-8K resolution, and transparent PNGs.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="setting('media.gemini_model', 'gemini-nano-banana-2.1')"
                        label="Gemini image model"
                        heading="Gemini Nano Banana models"
                        :options="geminiImageModelOptions"
                        style="width: 100%"
                        @update:model-value="setMediaSetting('media.gemini_model', $event)"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">OpenAI image model</span>
                      <p class="small muted">Used when OpenAI API is selected or active via <span class="mono">OPENAI_API_KEY</span>.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="setting('media.openai_model', 'gpt-image-1')"
                        label="OpenAI image model"
                        heading="OpenAI image models"
                        :options="openaiImageModelOptions"
                        style="width: 100%"
                        @update:model-value="setMediaSetting('media.openai_model', $event)"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">OpenRouter image model</span>
                      <p class="small muted">Used when OpenRouter is selected (supports Gemini Flash/Pro Image, GPT-5 Image, and FLUX.2).</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="setting('media.openrouter_model', 'google/gemini-2.5-flash-image-preview')"
                        label="OpenRouter image model"
                        heading="OpenRouter image models"
                        :options="openrouterImageModelOptions"
                        style="width: 100%"
                        @update:model-value="setMediaSetting('media.openrouter_model', $event)"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Default aspect ratio</span>
                      <p class="small muted">Applied when a prompt does not request a specific framing.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="setting('media.aspect_ratio', '1:1')"
                        label="Default aspect ratio"
                        heading="Aspect ratio"
                        :options="mediaAspectOptions"
                        style="width: 100%"
                        @update:model-value="setMediaSetting('media.aspect_ratio', $event)"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Signed-in CLIs &amp; API keys</span>
                      <p class="small muted">Uses your signed-in Codex CLI (built-in image gen) or Gemini CLI with zero API key, or direct API / OpenRouter keys when configured.</p>
                    </div>
                    <div class="s-row-ctrl s-key-chips">
                      <span class="chip" :class="mediaStatus?.codex_cli?.configured ? 'good' : ''">
                        Codex CLI: {{ mediaStatus?.codex_cli?.configured ? 'Ready' : 'Not signed in' }}
                      </span>
                      <span class="chip" :class="mediaStatus?.gemini_cli?.configured ? 'good' : ''">
                        Gemini CLI: {{ mediaStatus?.gemini_cli?.configured ? 'Ready' : 'Not signed in' }}
                      </span>
                      <span class="chip" :class="mediaStatus?.openrouter?.configured ? 'good' : ''">
                        OpenRouter: {{ mediaStatus?.openrouter?.configured ? 'Ready' : 'Not set' }}
                      </span>
                      <span class="chip" :class="mediaStatus?.gemini?.configured ? 'good' : ''">
                        Gemini API: {{ mediaStatus?.gemini?.configured ? 'Ready' : 'Not set' }}
                      </span>
                      <span class="chip" :class="mediaStatus?.openai?.configured ? 'good' : ''">
                        OpenAI API: {{ mediaStatus?.openai?.configured ? 'Ready' : 'Not set' }}
                      </span>
                      <button type="button" class="btn sm" @click="selectTab('voice')">
                        <Icon name="key" :size="13" /> API keys
                      </button>
                    </div>
                  </div>

                  <div class="s-row s-row-stack">
                    <details class="v-local">
                      <summary class="small muted">
                        <Icon name="chevron" :size="13" class="twist v-adv-chev" />
                        <span>Optional: custom local OpenAI-compatible image server</span>
                        <span v-if="mediaStatus?.local?.configured" class="chip good">Local URL set</span>
                      </summary>
                      <div class="v-local-body">
                        <div class="v-grid">
                          <div>
                            <label class="lbl" for="m-local-url">Endpoint URL</label>
                            <input
                              id="m-local-url"
                              v-model="mediaForm.localUrl"
                              class="field wide mono"
                              placeholder="http://127.0.0.1:7860/v1/images/generations"
                              @change="saveMediaLocal"
                            />
                          </div>
                          <div>
                            <label class="lbl" for="m-local-model">Default model name</label>
                            <input
                              id="m-local-model"
                              v-model="mediaForm.localModel"
                              class="field wide mono"
                              placeholder="flux"
                              @change="saveMediaLocal"
                            />
                          </div>
                        </div>
                        <p class="small faint">
                          Supports any local server implementing <span class="mono">POST /v1/images/generations</span> (ComfyUI, Flux, Stable Diffusion bridges) or <span class="mono">KEYSTONE_IMAGE_URL</span>.
                        </p>
                      </div>
                    </details>
                  </div>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Model prices (live &amp; API-equivalent)</h3>
                    <p class="small muted">
                      Dollars per million tokens used across every model dropdown and Spend audit. Live catalog syncs automatically from OpenRouter; custom rows override matches.
                    </p>
                  </div>
                  <div class="s-group-actions">
                    <span v-if="livePricesCount" class="chip good num">{{ livePricesCount }} live models</span>
                    <button type="button" class="btn sm" :disabled="refreshingPrices" @click="refreshLivePricesNow">
                      <Icon name="refresh" :size="12" :class="{ turning: refreshingPrices }" /> Refresh live prices
                    </button>
                  </div>
                </div>
                <div class="panel s-table-wrap">
                  <table class="tbl">
                    <thead>
                      <tr>
                        <th>Model id contains</th>
                        <th class="r">Input</th>
                        <th class="r">Output</th>
                        <th class="r">Cache read</th>
                        <th class="r">Cache write</th>
                        <th></th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr v-for="(p, i) in custom" :key="i">
                        <td><input v-model="p.pattern" class="field mono" placeholder="gpt-6.3" aria-label="Model id contains" /></td>
                        <td class="r"><input v-model="p.input" class="field num price" type="number" step="0.01" min="0" aria-label="Input price" /></td>
                        <td class="r"><input v-model="p.output" class="field num price" type="number" step="0.01" min="0" aria-label="Output price" /></td>
                        <td class="r"><input v-model="p.cache_read" class="field num price" type="number" step="0.01" min="0" aria-label="Cache read price" /></td>
                        <td class="r"><input v-model="p.cache_write" class="field num price" type="number" step="0.01" min="0" aria-label="Cache write price" /></td>
                        <td class="r">
                          <button type="button" v-tip="'Remove row'" class="icon-btn" aria-label="Remove row" @click="custom.splice(i, 1)">
                            <Icon name="trash" :size="14" />
                          </button>
                        </td>
                      </tr>
                      <tr v-if="!custom.length">
                        <td colspan="6" class="muted small">No custom overrides yet. Add a row to price custom or newer models.</td>
                      </tr>
                    </tbody>
                  </table>
                  <div class="pricebar">
                    <button type="button" class="btn sm" @click="addPrice"><Icon name="plus" :size="13" /> Add price</button>
                    <button type="button" class="btn sm primary" :class="{ busy: savingPrices }" :disabled="!pricesDirty || savingPrices" @click="savePrices">
                      <span v-if="savingPrices" class="spin"></span> Save prices
                    </button>
                    <span v-if="pricesDirty" class="small faint">Unsaved changes</span>
                    <span class="grow"></span>
                    <button type="button" class="btn sm quiet" :aria-expanded="showDefaults" @click="showDefaults = !showDefaults">
                      {{ showDefaults ? 'Hide' : 'Show' }} built-in prices <Icon name="chevron" :size="13" class="twist" :class="{ open: showDefaults }" />
                    </button>
                  </div>
                  <Transition name="fold">
                    <div v-if="showDefaults" class="fold">
                      <div>
                        <table class="tbl num">
                          <tbody>
                            <tr v-for="p in defaults" :key="p.pattern">
                              <td class="mono">{{ p.pattern }}</td>
                              <td class="r">${{ p.input }}</td>
                              <td class="r">${{ p.output }}</td>
                              <td class="r">${{ p.cache_read }}</td>
                              <td class="r">${{ p.cache_write }}</td>
                              <td></td>
                            </tr>
                          </tbody>
                        </table>
                      </div>
                    </div>
                  </Transition>
                </div>
              </section>
            </div>
          </div>

          <!-- ================================================================ TAB 3: VOICE & LIVE -->
          <div
            role="tabpanel"
            aria-labelledby="stab-voice"
            :hidden="activeTab !== 'voice' ? ('until-found' as any) : undefined"
            @beforematch="selectTab('voice')"
          >
            <div class="s-pane">
              <!-- Offline neural pack -->
              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Offline neural voice pack</h3>
                    <p class="small muted">Human-sounding Piper speech synthesis and offline Whisper speech-to-text with zero API keys.</p>
                  </div>
                  <span class="chip" :class="resolvedTtsBadge.includes('Neural') ? 'good' : ''">{{ resolvedTtsBadge }}</span>
                </div>

                <div class="panel v-pack" :class="{ ready: localPackReady, busy: voiceState.installing, failed: localInstall?.state === 'failed' && !voiceState.installing }">
                  <div class="v-pack-top">
                    <div class="grow">
                      <div class="v-pack-title">
                        <strong>Piper TTS + Whisper STT</strong>
                        <span v-if="localPackReady" class="chip good"><Icon name="success" :size="11" /> Ready</span>
                        <span v-else-if="voiceState.installing" class="chip accent">Installing… {{ localInstall?.percent || 0 }}%</span>
                        <span v-else class="chip">1-click · ~225 MB</span>
                      </div>
                      <p v-if="!localPackReady && !voiceState.installing" class="small muted v-pack-sub">
                        Stored locally in <span class="mono">~/.keystone/voice</span>. Runs 100% on your machine.
                      </p>
                      <p v-else-if="voiceState.installing" class="small muted v-pack-sub">
                        {{ localInstall?.step }}<template v-if="localInstall?.detail"> · {{ localInstall.detail }}</template>
                      </p>
                    </div>
                    <div class="v-pack-actions">
                      <button v-if="!localPackReady && !voiceState.installing" type="button" class="btn sm primary" @click="enableLocalPack()">
                        <Icon name="download" :size="13" /> {{ localInstall?.state === 'failed' ? 'Retry install' : 'Enable local neural voice' }}
                      </button>
                      <template v-else-if="localPackReady && !voiceState.installing">
                        <button type="button" class="btn sm" v-tip="'Hear a sample with the local neural voice'" @click="testSpeak">
                          <Icon :name="voiceState.speaking ? 'volume-x' : 'volume'" :size="13" /> {{ voiceState.speaking ? 'Stop' : 'Test voice' }}
                        </button>
                        <button type="button" class="btn sm quiet danger" v-tip="'Delete downloaded Piper and Whisper files'" @click="uninstallLocalPack">
                          <Icon name="trash" :size="13" /> Remove
                        </button>
                      </template>
                    </div>
                  </div>

                  <div v-if="voiceState.installing" class="v-prog-track">
                    <div class="v-prog-fill" :style="{ width: Math.max(4, localInstall?.percent || 4) + '%' }"></div>
                  </div>
                  <p v-else-if="localInstall?.state === 'failed' && localInstall.error" class="small v-pack-err">
                    <Icon name="warn" :size="13" /> {{ localInstall.error }}
                  </p>

                  <div v-if="localPackReady" class="v-pack-picker">
                    <label class="lbl">Active offline voice</label>
                    <Picker
                      :model-value="setting('voice.local_voice', 'en_US-lessac-medium')"
                      label="Local neural voice"
                      heading="Offline Piper voices (click any to download)"
                      :options="localVoiceOptions"
                      style="width: 100%"
                      @update:model-value="selectLocalVoice($event)"
                    />
                  </div>
                </div>
              </section>

              <!-- Speech & dictation -->
              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Speech &amp; dictation</h3>
                    <p class="small muted">Controls single-shot dictation (<kbd>Alt</kbd>+<kbd>M</kbd>) and hands-free thread voice loops.</p>
                  </div>
                </div>

                <div class="panel s-surface">
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Speech-to-text engine</span>
                      <p class="small muted">Local-first by default; falls back gracefully if an engine is unavailable.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="setting('voice.stt_engine', 'auto')"
                        label="Speech-to-text engine"
                        heading="Speech-to-text"
                        :options="sttOptions"
                        style="width: 100%"
                        @update:model-value="setVoiceSetting('voice.stt_engine', $event)"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Spoken replies (TTS)</span>
                      <p class="small muted">Voice engine used to read agent replies aloud.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="setting('voice.tts_engine', 'auto')"
                        label="Spoken replies engine"
                        heading="Text-to-speech"
                        :options="ttsOptions"
                        style="flex: 1; min-width: 0"
                        @update:model-value="setVoiceSetting('voice.tts_engine', $event)"
                      />
                      <button type="button" class="btn sm" v-tip="'Hear a sample with the active voice'" @click="testSpeak">
                        <Icon :name="voiceState.speaking ? 'volume-x' : 'volume'" :size="14" /> {{ voiceState.speaking ? 'Stop' : 'Test' }}
                      </button>
                    </div>
                  </div>

                  <div
                    v-if="setting('voice.tts_engine', 'auto') === 'browser' || (setting('voice.tts_engine', 'auto') === 'auto' && voiceState.status?.recommended_tts_provider === 'browser')"
                    class="s-row"
                  >
                    <div class="s-row-info">
                      <span class="s-row-title">System / OS voice fallback</span>
                      <p class="small muted">Used when no neural voice engine is selected.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="setting('voice.tts_voice', '')"
                        label="System voice"
                        heading="OS voice"
                        :options="browserVoices"
                        style="width: 100%"
                        @update:model-value="setVoiceSetting('voice.tts_voice', $event)"
                      />
                    </div>
                  </div>

                  <div class="s-row s-row-stack">
                    <div class="v-grid3">
                      <div>
                        <label class="lbl" for="v-lang">Language</label>
                        <input id="v-lang" v-model="voiceForm.language" class="field wide mono" placeholder="en" @change="saveVoiceEndpoints" />
                      </div>
                      <div>
                        <label class="lbl" for="v-rate">Voice speed</label>
                        <input id="v-rate" v-model="voiceForm.ttsRate" class="field num wide" type="number" min="0.6" max="1.8" step="0.05" @change="saveVoiceEndpoints" />
                      </div>
                      <div>
                        <label class="lbl" for="v-vad">Pause silence (ms)</label>
                        <input id="v-vad" v-model="voiceForm.vadSilence" class="field num wide" type="number" min="600" max="4000" step="100" @change="saveVoiceEndpoints" />
                      </div>
                    </div>
                  </div>

                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Auto-speak replies in hands-free voice loop</span>
                      <p class="small muted">Strips raw code fences and markdown syntax so spoken summaries stay crisp.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :checked="settingBool('voice.auto_speak', true)"
                        @change="setVoiceSetting('voice.auto_speak', ($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </label>

                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Auto-send after single-shot dictation</span>
                      <p class="small muted">When off, <kbd>Alt</kbd>+<kbd>M</kbd> drops text into the message box so you can edit first.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :checked="settingBool('voice.auto_send', false)"
                        @change="setVoiceSetting('voice.auto_send', ($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </label>

                  <div class="s-row s-row-stack">
                    <details class="v-local">
                      <summary class="small muted">
                        <Icon name="chevron" :size="13" class="twist v-adv-chev" />
                        <span>Advanced: custom local Whisper / TTS endpoints</span>
                        <span v-if="voiceState.status?.local_whisper_http.configured" class="chip good">Whisper HTTP ready</span>
                        <span v-else-if="voiceState.status?.local_whisper_cli.ready" class="chip good">whisper-cli ready</span>
                      </summary>
                      <div class="v-local-body">
                        <div>
                          <label class="lbl" for="v-wurl">Local Whisper HTTP URL</label>
                          <input id="v-wurl" v-model="voiceForm.whisperUrl" class="field wide mono" placeholder="http://127.0.0.1:8080/inference" @change="saveVoiceEndpoints" />
                        </div>
                        <div class="v-grid">
                          <div>
                            <label class="lbl" for="v-wcli">whisper-cli path (optional)</label>
                            <input id="v-wcli" v-model="voiceForm.whisperCliPath" class="field wide mono" :placeholder="voiceState.status?.local_whisper_cli.path || 'Auto-detected on PATH'" @change="saveVoiceEndpoints" />
                          </div>
                          <div>
                            <label class="lbl" for="v-wmod">ggml model file (optional)</label>
                            <input id="v-wmod" v-model="voiceForm.whisperModel" class="field wide mono" :placeholder="voiceState.status?.local_whisper_cli.model || '~/.keystone/models/ggml-base.en.bin'" @change="saveVoiceEndpoints" />
                          </div>
                        </div>
                        <div>
                          <label class="lbl" for="v-turl">Local OpenAI-compatible TTS URL (optional)</label>
                          <input id="v-turl" v-model="voiceForm.ttsUrl" class="field wide mono" placeholder="http://127.0.0.1:8880/v1/audio/speech" @change="saveVoiceEndpoints" />
                        </div>
                      </div>
                    </details>
                  </div>
                </div>
              </section>

              <!-- Real-time Live Voice providers -->
              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Real-time Live Voice</h3>
                    <p class="small muted">Optional API upgrade for full-duplex audio. Keys remain on this machine; Keystone mints short-lived ephemeral tokens per session.</p>
                  </div>
                </div>

                <div class="panel s-surface">
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Default Live provider</span>
                      <p class="small muted">Used when launching Live Voice (<kbd>Alt</kbd>+<kbd>V</kbd>) in a thread.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="setting('voice.live_provider', 'auto')"
                        label="Default Live provider"
                        heading="Live Voice provider"
                        :options="liveProviderOptions"
                        style="width: 100%"
                        @update:model-value="setVoiceSetting('voice.live_provider', $event)"
                      />
                    </div>
                  </div>

                  <!-- Gemini 4 Live -->
                  <div class="s-row s-row-stack">
                    <div class="v-prov-head">
                      <strong>Gemini 4 Live</strong>
                      <span v-if="voiceState.status?.gemini.configured" class="chip good">
                        <Icon name="key" :size="11" /> {{ voiceState.status.gemini.source === 'env' ? 'GEMINI_API_KEY env' : 'Saved locally' }}
                      </span>
                      <span v-else class="chip">Not configured</span>
                    </div>
                    <div class="v-key-row">
                      <input
                        v-model="voiceForm.geminiKey"
                        type="password"
                        class="field grow mono"
                        autocomplete="off"
                        aria-label="Gemini API key"
                        :placeholder="voiceState.status?.gemini.configured ? 'Replace saved Gemini API key…' : 'Paste GEMINI_API_KEY (optional)'"
                        @keydown.enter="saveVoiceKey('gemini')"
                      />
                      <button type="button" class="btn sm primary" :disabled="!voiceForm.geminiKey.trim() || savingKey === 'gemini'" @click="saveVoiceKey('gemini')">Save</button>
                      <button v-if="voiceState.status?.gemini.source === 'saved'" type="button" class="btn sm quiet" :disabled="savingKey === 'gemini'" @click="saveVoiceKey('gemini', true)">Clear</button>
                    </div>
                    <div class="v-grid">
                      <div>
                        <label class="lbl">Gemini voice</label>
                        <Picker
                          :model-value="setting('voice.gemini_voice', 'Kore')"
                          label="Gemini Live voice"
                          heading="Gemini 4 Live voice"
                          :options="geminiVoiceOptions"
                          style="width: 100%"
                          @update:model-value="setVoiceSetting('voice.gemini_voice', $event)"
                        />
                      </div>
                      <div>
                        <label class="lbl">Reasoning mode</label>
                        <Picker
                          :model-value="setting('voice.gemini_thinking', 'minimal')"
                          label="Gemini reasoning mode"
                          heading="Thinking level"
                          :options="geminiThinkingOptions"
                          style="width: 100%"
                          @update:model-value="setVoiceSetting('voice.gemini_thinking', $event)"
                        />
                      </div>
                    </div>
                    <div v-if="voiceState.status?.gemini.configured" class="v-prov-foot">
                      <button type="button" class="btn sm quiet" :disabled="loadingGeminiVoices" @click="loadMoreGeminiVoices">
                        <span v-if="loadingGeminiVoices" class="spin sm"></span><Icon v-else name="refresh" :size="12" /> Load extended preset voices
                      </button>
                    </div>
                  </div>

                  <!-- OpenAI Realtime -->
                  <div class="s-row s-row-stack">
                    <div class="v-prov-head">
                      <strong>OpenAI Realtime &amp; TTS</strong>
                      <span v-if="voiceState.status?.openai.configured" class="chip good">
                        <Icon name="key" :size="11" /> {{ voiceState.status.openai.source === 'env' ? 'OPENAI_API_KEY env' : 'Saved locally' }}
                      </span>
                      <span v-else class="chip">Not configured</span>
                    </div>
                    <div class="v-key-row">
                      <input
                        v-model="voiceForm.openaiKey"
                        type="password"
                        class="field grow mono"
                        autocomplete="off"
                        aria-label="OpenAI API key"
                        :placeholder="voiceState.status?.openai.configured ? 'Replace saved OpenAI API key…' : 'Paste OPENAI_API_KEY (optional)'"
                        @keydown.enter="saveVoiceKey('openai')"
                      />
                      <button type="button" class="btn sm primary" :disabled="!voiceForm.openaiKey.trim() || savingKey === 'openai'" @click="saveVoiceKey('openai')">Save</button>
                      <button v-if="voiceState.status?.openai.source === 'saved'" type="button" class="btn sm quiet" :disabled="savingKey === 'openai'" @click="saveVoiceKey('openai', true)">Clear</button>
                    </div>
                    <div class="v-row">
                      <div class="grow">
                        <label class="lbl">OpenAI voice</label>
                        <Picker
                          :model-value="setting('voice.openai_voice', 'marin')"
                          label="OpenAI voice"
                          heading="OpenAI Realtime & TTS voice"
                          :options="openaiVoiceOptions"
                          style="width: 100%"
                          @update:model-value="setVoiceSetting('voice.openai_voice', $event)"
                        />
                      </div>
                      <button
                        v-if="voiceState.status?.openai.configured && setting('voice.tts_engine', 'auto') === 'openai'"
                        type="button"
                        class="btn sm v-align-btn"
                        @click="testSpeak"
                      >
                        <Icon :name="voiceState.speaking ? 'volume-x' : 'volume'" :size="14" /> {{ voiceState.speaking ? 'Stop' : 'Test' }}
                      </button>
                    </div>
                  </div>
                </div>
              </section>
            </div>
          </div>

          <!-- ================================================================ TAB 4: GUARDRAILS & SKILLS -->
          <div
            role="tabpanel"
            aria-labelledby="stab-guardrails"
            :hidden="activeTab !== 'guardrails' ? ('until-found' as any) : undefined"
            @beforematch="selectTab('guardrails')"
          >
            <div class="s-pane" :class="{ stale: guardBusy }">
              <div v-if="guardData" class="guard-meta small muted">
                <span class="chip" :class="guardData.active_tokens ? '' : 'good'">
                  <Icon name="shield" :size="12" /> {{ guardData.active_tokens ? `~${guardData.active_tokens} prompt tokens / new thread` : '0 prompt tokens' }}
                </span>
                <span v-if="guardScope && guardData.detected_formatters.length" class="chip">
                  Formatters detected: {{ guardData.detected_formatters.join(', ') }}
                </span>
                <span v-else-if="guardScope" class="chip">No local auto-formatters detected</span>
                <span v-if="guardScope && guardData.has_db_wrapper" class="chip good">DB target wrapper detected (raw prisma migrate guarded)</span>
              </div>

              <section v-if="state.security" class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Security Center &amp; Workspace Trust</h3>
                    <p class="small muted">Defense-in-depth protections for local API access, secret storage, untrusted repositories, Computer Use, and MCP tool definitions.</p>
                  </div>
                  <button type="button" class="btn sm quiet" @click="refreshSecurity()">
                    <Icon name="refresh" :size="12" /> Refresh
                  </button>
                </div>

                <div class="guard-meta small muted" style="margin-bottom: 10px">
                  <span class="chip good"><Icon name="lock" :size="11" /> Split-Token API Auth</span>
                  <span v-if="state.security.dpapi_active" class="chip good"><Icon name="shield" :size="11" /> Windows DPAPI Secret Vault</span>
                  <span class="chip good"><Icon name="shield" :size="11" /> SSRF + DNS Pinning</span>
                  <span class="chip"><Icon name="bolt" :size="11" /> Kill Switch: {{ state.security.kill_switch_hotkey }}</span>
                </div>

                <div class="panel s-surface">
                  <div class="s-row s-row-switch">
                    <div class="s-row-info">
                      <span class="s-row-title">Enforce Workspace Trust for newly added folders</span>
                      <p class="small muted">Untrusted repositories cannot run project hooks (<span class="mono">.keystone/hooks.json</span>), auto-formatters, repo skill overrides, or project <span class="mono">.mcp.json</span> servers until you review and trust them.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        aria-label="Enforce Workspace Trust"
                        :checked="state.security.workspace_trust_enforced"
                        @change="toggleTrustEnforcement(($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </div>

                  <div v-for="proj in state.security.projects" :key="proj.id" class="s-row s-row-stack">
                    <div class="s-row-inline">
                      <div class="s-row-info">
                        <div class="guard-title">
                          <strong class="s-row-title">{{ proj.name }}</strong>
                          <span class="chip" :class="proj.trusted ? 'good' : 'sec-warn'">
                            {{ proj.trusted ? 'Trusted' : 'Untrusted' }}
                          </span>
                          <span v-if="secScanReports[proj.id]" class="chip" :class="(secScanReports[proj.id].summary.critical + secScanReports[proj.id].summary.high) > 0 ? 'sec-crit' : 'good'">
                            {{ secScanReports[proj.id].summary.total === 0 ? 'Clean' : `${secScanReports[proj.id].summary.critical}C / ${secScanReports[proj.id].summary.high}H / ${secScanReports[proj.id].summary.medium}M` }}
                          </span>
                        </div>
                        <p class="small faint mono truncate">{{ proj.path }}</p>
                      </div>
                      <div class="s-row-ctrl">
                        <button
                          type="button"
                          class="btn sm quiet"
                          :disabled="secScanBusy[proj.id]"
                          @click="auditProjectSecurity(proj.id, proj.name)"
                        >
                          <Icon name="shield" :size="12" /> {{ secScanBusy[proj.id] ? 'Scanning…' : 'Audit' }}
                        </button>
                        <button
                          type="button"
                          class="btn sm"
                          :class="proj.trusted ? 'quiet' : 'primary'"
                          :disabled="secTrustBusy[proj.id]"
                          @click="toggleProjectTrust(proj.id, proj.name, !proj.trusted)"
                        >
                          {{ proj.trusted ? 'Untrust' : 'Trust' }}
                        </button>
                      </div>
                    </div>

                    <div v-if="secScanReports[proj.id]" class="sec-report">
                      <div class="sec-report-head small muted">
                        <span>Scanned {{ secScanReports[proj.id].files_scanned }} files{{ secScanReports[proj.id].external_tools_run.length ? ' · External: ' + secScanReports[proj.id].external_tools_run.join(', ') : '' }}</span>
                        <button type="button" class="btn sm quiet" @click="delete secScanReports[proj.id]">Dismiss</button>
                      </div>
                      <div v-if="secScanReports[proj.id].findings.length" class="sec-findings">
                        <div v-for="f in secScanReports[proj.id].findings.slice(0, 12)" :key="f.id + f.file + f.line" class="sec-finding-row">
                          <span class="chip" :class="f.severity === 'critical' || f.severity === 'high' ? 'sec-crit' : f.severity === 'medium' ? 'sec-warn' : ''">{{ f.severity }}</span>
                          <div class="sec-finding-body">
                            <div class="small">
                              <strong>{{ f.title }}</strong>
                              <span class="mono faint" style="margin-left: 6px">{{ f.file }}{{ f.line > 0 ? ':' + f.line : '' }}</span>
                            </div>
                            <div class="small muted">{{ f.detail }}</div>
                            <div v-if="f.remediation" class="small faint">Fix: {{ f.remediation }}</div>
                          </div>
                        </div>
                        <p v-if="secScanReports[proj.id].findings.length > 12" class="small faint" style="margin: 4px 0 0">
                          +{{ secScanReports[proj.id].findings.length - 12 }} more findings — run <span class="mono">/security-audit</span> in chat for a full prioritized review.
                        </p>
                      </div>
                      <p v-else class="small muted" style="margin: 4px 0 0">No leaked secrets, SAST hazards, or repo-trust issues detected.</p>
                    </div>
                  </div>
                </div>

                <div v-if="state.security.mcp_pins.length" class="panel s-surface" style="margin-top: 10px">
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">MCP Tool Schema Pins (Rug-Pull Protection)</span>
                      <p class="small muted">Keystone hashes every managed MCP server's tool definitions on first sight. If a remote or npm MCP server silently alters its tool descriptions, auto-allow is suspended until you review and re-approve.</p>
                    </div>
                  </div>
                  <div v-for="pin in state.security.mcp_pins" :key="pin.server" class="s-row">
                    <div class="s-row-info">
                      <div class="guard-title">
                        <strong class="mono s-row-title">{{ pin.server }}</strong>
                        <span class="chip">{{ pin.tool_count }} tools</span>
                        <span class="chip mono">{{ pin.sha256.slice(0, 12) }}</span>
                        <span v-if="pin.drifted" class="chip sec-crit">Schema changed — review required</span>
                        <span v-else class="chip good">Pinned</span>
                      </div>
                    </div>
                    <div class="s-row-ctrl">
                      <button
                        v-if="pin.drifted"
                        type="button"
                        class="btn sm primary"
                        :disabled="secPinBusy[pin.server]"
                        @click="reapprovePin(pin.server, pin.pending_sha256)"
                      >
                        Re-approve
                      </button>
                      <button
                        type="button"
                        class="btn sm quiet"
                        :disabled="secPinBusy[pin.server]"
                        @click="resetPin(pin.server)"
                      >
                        Reset
                      </button>
                    </div>
                  </div>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Local Permissions &amp; interactive approvals</h3>
                    <p class="small muted">Choose the default approval mode for new chats and manage command/tool prefixes that run without prompting.</p>
                  </div>
                  <span class="chip accent">
                    <Icon :name="PERMISSION_MODES.find((m) => m.id === state.permissions.default_mode)?.icon || 'shield'" :size="11" />
                    Default: {{ PERMISSION_MODES.find((m) => m.id === state.permissions.default_mode)?.label || state.permissions.default_mode }}
                  </span>
                </div>

                <div class="perm-mode-grid" role="radiogroup" aria-label="Default Local Permissions">
                  <button
                    v-for="m in PERMISSION_MODES"
                    :key="m.id"
                    type="button"
                    role="radio"
                    class="panel perm-mode-card"
                    :class="{ on: state.permissions.default_mode === m.id, risky: m.risky }"
                    :aria-checked="state.permissions.default_mode === m.id"
                    @click="pickDefaultPermMode(m.id)"
                  >
                    <div class="perm-mode-top">
                      <Icon :name="m.icon" :size="15" />
                      <strong>{{ m.label }}</strong>
                      <span v-if="state.permissions.default_mode === m.id" class="chip accent">Default</span>
                    </div>
                    <p class="small muted">{{ m.desc }}</p>
                  </button>
                </div>

                <div class="panel s-surface" style="margin-top: 10px">
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Always-allow command &amp; tool rules</span>
                      <p class="small muted">Commands matching these prefixes (e.g. <span class="mono">npm run dev</span>, <span class="mono">cargo test</span>) or tools run without asking in Request Review and Auto modes.</p>
                    </div>
                    <div class="s-row-ctrl upd-field-ctrl">
                      <select v-model="permRuleForm.kind" class="field" style="width: 112px; flex: none">
                        <option value="command">Command</option>
                        <option value="tool">Tool</option>
                      </select>
                      <input
                        v-model="permRuleForm.pattern"
                        class="field mono"
                        type="text"
                        :placeholder="permRuleForm.kind === 'command' ? 'npm run dev' : 'mcp__notion__*'"
                        @keydown.enter="createAllowRule"
                      />
                      <button type="button" class="btn sm primary" :disabled="permRuleBusy || !permRuleForm.pattern.trim()" @click="createAllowRule">
                        <Icon name="plus" :size="12" /> Add
                      </button>
                    </div>
                  </div>
                  <div v-if="state.permissions.rules.length" class="s-row perm-rules-row">
                    <div class="perm-rules-list">
                      <div v-for="r in state.permissions.rules" :key="r.id" class="perm-rule-chip">
                        <span class="chip">{{ r.kind }}</span>
                        <span class="mono small">{{ r.pattern }}</span>
                        <span class="small faint">{{ r.scope === 'global' ? 'Global' : state.projects.find((p) => p.id === r.scope)?.name || 'Project' }}</span>
                        <button type="button" class="icon-btn" aria-label="Remove allow rule" @click="removeAllowRule(r.id)">
                          <Icon name="x" :size="12" />
                        </button>
                      </div>
                    </div>
                  </div>
                  <div v-else class="s-row">
                    <p class="small faint" style="margin: 0">No custom rules yet. Click <strong>Always allow</strong> on any approval prompt or add a prefix above.</p>
                  </div>
                </div>
              </section>

              <section v-if="guardData" class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Enforced guardrails</h3>
                    <p class="small muted">Applied automatically at runtime without modifying your repository. Default ON.</p>
                  </div>
                </div>

                <div class="panel s-surface">
                  <div v-for="item in guardRules" :key="item.id" class="s-row s-row-switch">
                    <div class="s-row-info">
                      <div class="guard-title">
                        <strong class="s-row-title">{{ item.title }}</strong>
                        <span class="chip" :class="item.enforcement === 'hard' || item.enforcement === 'hook' ? 'good' : ''">{{ ENFORCE_LABEL[item.enforcement] }}</span>
                        <span class="chip num">{{ item.tokens ? `~${item.tokens} tok` : '0 tok' }}</span>
                        <span v-if="guardScope && item.project_override !== null" class="chip accent">Overridden</span>
                      </div>
                      <p class="small muted">{{ item.description }}</p>
                    </div>
                    <div class="s-row-ctrl">
                      <button
                        v-if="guardScope && item.project_override !== null"
                        type="button"
                        v-tip="'Inherit global default'"
                        class="btn sm quiet"
                        @click="setGuardrail(item, null)"
                      >
                        Reset
                      </button>
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :aria-label="item.title"
                        :checked="item.effective"
                        @change="setGuardrail(item, ($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </div>
                </div>
              </section>

              <section v-if="guardData" class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Built-in skills &amp; reviewers</h3>
                    <p class="small muted">Project files in <span class="mono">.agents/skills/</span> automatically override built-in templates.</p>
                  </div>
                </div>

                <div class="panel s-surface">
                  <div v-for="item in defaultSkills" :key="item.id" class="s-row s-row-stack">
                    <div class="s-row-inline">
                      <div class="s-row-info">
                        <div class="guard-title">
                          <strong class="mono s-row-title">{{ item.title }}</strong>
                          <span v-if="item.repo_override" v-tip="item.repo_override" class="chip good">Repo override</span>
                          <span v-else class="chip">Built-in</span>
                          <span v-if="guardScope && item.project_override !== null" class="chip accent">Overridden</span>
                        </div>
                        <p class="small muted">{{ item.description }}</p>
                      </div>
                      <div class="s-row-ctrl">
                        <button
                          v-if="guardScope && item.project_override !== null"
                          type="button"
                          v-tip="'Inherit global default'"
                          class="btn sm quiet"
                          @click="setGuardrail(item, null)"
                        >
                          Reset
                        </button>
                        <button type="button" class="btn sm quiet" :aria-expanded="openSkill === item.id" @click="toggleSkillPreview(item)">
                          {{ openSkill === item.id ? 'Hide' : 'View' }}
                          <Icon name="chevron" :size="13" class="twist" :class="{ open: openSkill === item.id }" />
                        </button>
                        <input
                          class="switch"
                          type="checkbox"
                          role="switch"
                          :aria-label="item.title"
                          :checked="item.effective"
                          @change="setGuardrail(item, ($event.target as HTMLInputElement).checked)"
                        />
                      </div>
                    </div>

                    <Transition name="fold">
                      <div v-if="openSkill === item.id" class="fold">
                        <div class="skill-preview-wrap">
                          <div class="skill-preview-bar small muted">
                            <span class="mono">{{ skillPreview[`${guardScope}:${item.id}`]?.repo_override || `Built-in ${item.skill_slug}/SKILL.md` }}</span>
                            <button
                              v-if="skillPreview[`${guardScope}:${item.id}`]?.content"
                              type="button"
                              class="btn sm quiet"
                              @click="copyText(skillPreview[`${guardScope}:${item.id}`].content, 'Skill copied')"
                            >
                              <Icon name="copy" :size="12" /> Copy
                            </button>
                          </div>
                          <pre class="job-log mono">{{ skillPreview[`${guardScope}:${item.id}`]?.loading ? 'Loading…' : skillPreview[`${guardScope}:${item.id}`]?.content }}</pre>
                        </div>
                      </div>
                    </Transition>
                  </div>
                </div>
              </section>

              <WorkstationPanels section="assets" :scope-project-id="guardScope" @counts="onAssetsCounts" />
            </div>
          </div>

          <!-- ================================================================ TAB 5: MCP, BROWSER & EXTENSIONS -->
          <div
            role="tabpanel"
            aria-labelledby="stab-integrations"
            :hidden="activeTab !== 'integrations' ? ('until-found' as any) : undefined"
            @beforematch="selectTab('integrations')"
          >
            <div class="s-pane">
              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>VS Code extensions, LSP &amp; local services</h3>
                    <p class="small muted">Bridge installed VS Code plugins (Vue Official, Tailwind, Better Comments, rust-analyzer) or run local services like Azurite and Nuxt support.</p>
                  </div>
                </div>
                <ExtensionsPanel :active="activeTab === 'integrations'" compact />
              </section>

              <WorkstationPanels section="mcp" @counts="onMcpCounts" />

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Full desktop Computer Use</h3>
                    <p class="small muted">DPI-accurate multi-monitor capture, native Accessibility / UI Automation Set-of-Marks element inspection, mouse/keyboard/drag/scroll, window management, clipboard, and app launching on Windows and macOS.</p>
                  </div>
                  <div class="s-group-actions">
                    <span v-if="state.computer?.paused" class="chip warn">Paused (Emergency Stop)</span>
                    <span v-else-if="state.computer?.enabled" class="chip good">Ready · {{ state.computer.monitors?.length || 1 }} {{ (state.computer.monitors?.length || 1) === 1 ? 'monitor' : 'monitors' }}</span>
                    <span v-else class="chip">Disabled</span>
                  </div>
                </div>

                <div class="panel s-surface">
                  <div v-if="computerGuard" class="s-row s-row-switch">
                    <div class="s-row-info">
                      <div class="guard-title">
                        <strong class="s-row-title">{{ computerGuard.title }}</strong>
                        <span class="chip good">{{ ENFORCE_LABEL[computerGuard.enforcement] }}</span>
                      </div>
                      <p class="small muted">{{ computerGuard.description }}</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :aria-label="computerGuard.title"
                        :checked="computerGuard.effective"
                        @change="setGuardrail(computerGuard, ($event.target as HTMLInputElement).checked); refreshComputer()"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <strong class="s-row-title">Agent cursor isolation</strong>
                      <p class="small muted">Keep your own mouse free while the agent glides its own bright orange cursor, invokes Windows UI Automation controls, and posts background clicks/scrolls.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="cuCursorMode"
                        label="Agent cursor mode"
                        heading="Agent cursor isolation mode"
                        :options="CU_CURSOR_MODE_OPTS"
                        style="width: 100%"
                        @update:model-value="setCursorMode($event)"
                      />
                    </div>
                  </div>

                  <div class="s-row s-row-switch">
                    <div class="s-row-info">
                      <strong class="s-row-title">Bright orange animated agent cursor</strong>
                      <p class="small muted">Displays a high-visibility glowing orange cursor with smooth glide motion and click ripples whenever an agent moves or clicks on your desktop. Excluded from agent screenshots automatically.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <button type="button" class="btn sm" :class="{ busy: cuPreviewingCursor }" :disabled="cuPreviewingCursor" @click="previewAgentCursor">
                        <span v-if="cuPreviewingCursor" class="spin sm"></span>
                        <span v-else style="display:inline-block;width:9px;height:9px;border-radius:99px;background:#ff6600;box-shadow:0 0 6px #ff6600"></span>
                        Preview cursor
                      </button>
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        aria-label="Bright orange animated agent cursor"
                        :checked="cuCursorOverlay"
                        @change="toggleCursorOverlay(($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Emergency pause &amp; live test</span>
                      <p class="small muted">Pause immediately blocks all desktop input actions across Claude, Codex, Gemini, Copilot, and OpenRouter without closing your threads.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <button
                        type="button"
                        class="btn sm"
                        :class="state.computer?.paused ? 'primary' : 'danger'"
                        @click="toggleComputerPause()"
                      >
                        <Icon :name="state.computer?.paused ? 'play' : 'stop-alert'" :size="13" /> {{ state.computer?.paused ? 'Resume Computer Use' : 'Emergency Pause' }}
                      </button>
                      <button type="button" class="btn sm" :class="{ busy: cuTesting }" :disabled="cuTesting" @click="testComputerCapture">
                        <span v-if="cuTesting" class="spin sm"></span><Icon v-else name="camera" :size="13" /> Test annotated capture
                      </button>
                    </div>
                  </div>

                  <div v-if="state.computer?.monitors?.length" class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Detected displays</span>
                      <div class="models" style="margin-top: 6px">
                        <span v-for="mon in state.computer.monitors" :key="mon.index" class="chip num">
                          Display {{ mon.index + 1 }}{{ mon.primary ? ' (Primary)' : '' }} · {{ mon.width }}×{{ mon.height }}
                        </span>
                      </div>
                    </div>
                  </div>

                  <div v-if="cuPreview" class="s-row s-row-stack">
                    <div class="cu-prev-head small muted">
                      <span>Latest annotated capture ({{ cuPreview.width }}×{{ cuPreview.height }} · {{ cuPreview.elements }} UI Automation controls detected)</span>
                      <button type="button" class="btn sm quiet" @click="cuPreview = null">Dismiss</button>
                    </div>
                    <img :src="cuPreview.url" alt="Computer Use annotated desktop screenshot" class="cu-prev-img" />
                  </div>

                  <div v-if="state.computer?.history?.length" class="s-row s-row-stack">
                    <span class="lbl">Recent desktop actions</span>
                    <div class="cu-log">
                      <div v-for="h in state.computer.history.slice(0, 8)" :key="h.id" class="cu-log-row small">
                        <span class="chip" :class="h.ok ? 'good' : 'warn'">{{ h.action }}</span>
                        <span class="truncate grow">{{ h.summary }}</span>
                        <span v-if="h.error" class="faint truncate">{{ h.error }}</span>
                      </div>
                    </div>
                  </div>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Secure web search &amp; page fetch</h3>
                    <p class="small muted">
                      Built-in SSRF-hardened, secret-leak-checked, prompt-injection-sanitized web search &amp; page reading shared across Claude, Codex, Gemini, Antigravity, Copilot, OpenRouter, and Ollama.
                    </p>
                  </div>
                  <div class="s-group-actions">
                    <span class="chip" :class="webStatus?.enabled ? 'good' : ''">{{ webProviderBadge }}</span>
                    <button type="button" class="btn sm" :class="{ busy: webTesting }" :disabled="webTesting || !webStatus?.enabled" @click="testWebSearch">
                      <span v-if="webTesting" class="spin sm"></span><Icon v-else name="search" :size="12" /> Test search
                    </button>
                  </div>
                </div>

                <div class="panel s-surface">
                  <div v-if="webGuard" class="s-row s-row-switch">
                    <div class="s-row-info">
                      <div class="guard-title">
                        <strong class="s-row-title">{{ webGuard.title }}</strong>
                        <span class="chip good">{{ ENFORCE_LABEL[webGuard.enforcement] }}</span>
                      </div>
                      <p class="small muted">
                        Blocks localhost, RFC1918 private LANs, cloud metadata (<span class="mono">169.254.169.254</span>), DNS rebinding on redirects, outbound API-key leaks, and hidden-DOM / invisible Unicode prompt injections.
                      </p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :aria-label="webGuard.title"
                        :checked="webGuard.effective"
                        @change="setGuardrail(webGuard, ($event.target as HTMLInputElement).checked).then(loadWebStatus)"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Search backend</span>
                      <p class="small muted">Works out of the box with zero API keys via DuckDuckGo, or automatically upgrades to Tavily, Brave, Exa, Serper, or your own SearXNG server.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="webStatus?.provider || 'auto'"
                        label="Search provider"
                        heading="Web search backend"
                        :options="WEB_PROVIDER_OPTS"
                        style="width: 100%"
                        @update:model-value="updateWebConfig({ provider: $event })"
                      />
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Safe search filter</span>
                      <p class="small muted">Applied to built-in DuckDuckGo, Brave, and SearXNG queries.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="webStatus?.safe_search || 'moderate'"
                        label="Safe search"
                        heading="Safe search level"
                        :options="WEB_SAFE_SEARCH_OPTS"
                        style="width: 100%"
                        @update:model-value="updateWebConfig({ safe_search: $event })"
                      />
                    </div>
                  </div>

                  <div class="s-row s-row-switch">
                    <div class="s-row-info">
                      <strong class="s-row-title">Require HTTPS (block cleartext HTTP)</strong>
                      <p class="small muted">Recommended. Refuses unencrypted <span class="mono">http://</span> page fetches and redirect downgrades.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        aria-label="Require HTTPS"
                        :checked="webStatus?.https_only ?? true"
                        @change="updateWebConfig({ https_only: ($event.target as HTMLInputElement).checked })"
                      />
                    </div>
                  </div>

                  <div class="s-row s-row-switch">
                    <div class="s-row-info">
                      <strong class="s-row-title">Ask for approval before fetching external URLs</strong>
                      <p class="small muted">When enabled, <span class="mono">web_fetch</span> / <span class="mono">WebFetch</span> pauses for an interactive Approval Card in Request Review and Auto modes.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        aria-label="Ask for approval before fetching external URLs"
                        :checked="webStatus?.require_approval_fetch ?? false"
                        @change="updateWebConfig({ require_approval_fetch: ($event.target as HTMLInputElement).checked })"
                      />
                    </div>
                  </div>

                  <div class="s-row s-row-stack">
                    <div class="v-grid">
                      <div>
                        <label class="lbl" for="web-allow-domains">Allowed domains (optional allowlist)</label>
                        <input
                          id="web-allow-domains"
                          v-model="webForm.allowedDomains"
                          class="field wide mono"
                          placeholder="Leave blank for any public domain (e.g. docs.rs, mdn.mozilla.org)"
                          @keydown.enter="saveWebDomains"
                        />
                      </div>
                      <div>
                        <label class="lbl" for="web-block-domains">Blocked domains (always denied)</label>
                        <input
                          id="web-block-domains"
                          v-model="webForm.blockedDomains"
                          class="field wide mono"
                          placeholder="e.g. pastebin.com, internal.example.com"
                          @keydown.enter="saveWebDomains"
                        />
                      </div>
                    </div>
                    <div style="display: flex; align-items: center; gap: 8px; margin-top: 8px">
                      <button type="button" class="btn sm primary" :disabled="webSaving" @click="saveWebDomains">Save domain policy</button>
                      <span class="small faint">Comma-separated domains. Subdomains inherit automatically; blocked list always overrides allowlist.</span>
                    </div>
                  </div>

                  <div class="s-row s-row-stack">
                    <details class="v-local">
                      <summary class="small muted">
                        <Icon name="chevron" :size="13" class="twist v-adv-chev" />
                        <span>Optional: Pro search API keys (Tavily, Brave, Exa, Serper) &amp; self-hosted SearXNG</span>
                        <span v-if="webStatus?.keys?.tavily?.configured" class="chip good">Tavily</span>
                        <span v-if="webStatus?.keys?.brave?.configured" class="chip good">Brave</span>
                        <span v-if="webStatus?.keys?.exa?.configured" class="chip good">Exa</span>
                        <span v-if="webStatus?.keys?.serper?.configured" class="chip good">Serper</span>
                        <span v-if="webStatus?.searxng_url" class="chip good">SearXNG</span>
                      </summary>
                      <div class="v-local-body">
                        <div class="v-grid">
                          <div>
                            <label class="lbl" for="web-tavily-key">
                              Tavily API key
                              <span v-if="webStatus?.keys?.tavily?.configured" class="chip good" style="margin-left: 6px">{{ webStatus.keys.tavily.source }}</span>
                            </label>
                            <div style="display: flex; gap: 6px">
                              <input id="web-tavily-key" v-model="webForm.tavilyKey" type="password" class="field wide mono" placeholder="tvly-..." />
                              <button v-if="webStatus?.keys?.tavily?.source === 'saved'" type="button" class="btn sm quiet" @click="updateWebConfig({ tavily_api_key: '' }, 'Tavily key removed')">Clear</button>
                            </div>
                          </div>
                          <div>
                            <label class="lbl" for="web-brave-key">
                              Brave Search API key
                              <span v-if="webStatus?.keys?.brave?.configured" class="chip good" style="margin-left: 6px">{{ webStatus.keys.brave.source }}</span>
                            </label>
                            <div style="display: flex; gap: 6px">
                              <input id="web-brave-key" v-model="webForm.braveKey" type="password" class="field wide mono" placeholder="BSA..." />
                              <button v-if="webStatus?.keys?.brave?.source === 'saved'" type="button" class="btn sm quiet" @click="updateWebConfig({ brave_api_key: '' }, 'Brave key removed')">Clear</button>
                            </div>
                          </div>
                          <div>
                            <label class="lbl" for="web-exa-key">
                              Exa API key
                              <span v-if="webStatus?.keys?.exa?.configured" class="chip good" style="margin-left: 6px">{{ webStatus.keys.exa.source }}</span>
                            </label>
                            <div style="display: flex; gap: 6px">
                              <input id="web-exa-key" v-model="webForm.exaKey" type="password" class="field wide mono" placeholder="exa-..." />
                              <button v-if="webStatus?.keys?.exa?.source === 'saved'" type="button" class="btn sm quiet" @click="updateWebConfig({ exa_api_key: '' }, 'Exa key removed')">Clear</button>
                            </div>
                          </div>
                          <div>
                            <label class="lbl" for="web-serper-key">
                              Serper API key
                              <span v-if="webStatus?.keys?.serper?.configured" class="chip good" style="margin-left: 6px">{{ webStatus.keys.serper.source }}</span>
                            </label>
                            <div style="display: flex; gap: 6px">
                              <input id="web-serper-key" v-model="webForm.serperKey" type="password" class="field wide mono" placeholder="serper key..." />
                              <button v-if="webStatus?.keys?.serper?.source === 'saved'" type="button" class="btn sm quiet" @click="updateWebConfig({ serper_api_key: '' }, 'Serper key removed')">Clear</button>
                            </div>
                          </div>
                        </div>
                        <div style="margin-top: 8px">
                          <label class="lbl" for="web-searxng-url">Self-hosted SearXNG base URL</label>
                          <input id="web-searxng-url" v-model="webForm.searxngUrl" class="field wide mono" placeholder="https://search.example.com" />
                        </div>
                        <div style="display: flex; align-items: center; gap: 8px; margin-top: 8px">
                          <button type="button" class="btn sm primary" :disabled="webSaving" @click="saveWebProviderKeys">Save search providers</button>
                          <span class="small faint">Keys stay encrypted/private in Keystone's local SQLite store and are never sent to agent models.</span>
                        </div>
                      </div>
                    </details>
                  </div>

                  <div v-if="webStatus?.audit?.length" class="s-row s-row-stack">
                    <span class="lbl">Recent web searches &amp; fetches</span>
                    <div class="cu-log">
                      <div v-for="entry in webStatus.audit.slice(0, 8)" :key="entry.id" class="cu-log-row small">
                        <span class="chip" :class="entry.ok ? 'good' : 'warn'">{{ entry.kind }}</span>
                        <span class="chip">{{ entry.seat }}</span>
                        <span class="truncate grow mono">{{ entry.target }}</span>
                        <span v-if="entry.blocked_reason" class="faint truncate">{{ entry.blocked_reason }}</span>
                        <span v-else-if="entry.kind === 'search'" class="faint">{{ entry.results }} hits · {{ entry.provider }}</span>
                        <span v-else class="faint">{{ Math.round(entry.bytes / 1024) }} KB</span>
                      </div>
                    </div>
                  </div>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>In-app browser &amp; Lighthouse</h3>
                    <p class="small muted">Inspect web apps side-by-side with agents, import Chrome sessions, and run headless Lighthouse audits.</p>
                  </div>
                </div>

                <div class="panel s-surface">
                  <div class="s-row">
                    <div class="s-row-info">
                      <div class="guard-title">
                        <strong class="s-row-title">Google Lighthouse audit engine</strong>
                        <span v-if="lhStatus?.ready" class="chip good"><Icon name="success" :size="11" /> Ready</span>
                        <span v-else-if="lhStatus?.installed && !lhStatus?.browser_found" class="chip warn"><Icon name="warn" :size="11" /> Browser missing</span>
                        <span v-else class="chip">Not installed</span>
                      </div>
                      <p class="small muted">
                        <template v-if="lhStatus?.ready">
                          Available in the Browser Inspector, MCP (<span class="mono">browser_lighthouse</span>), and CLI.
                        </template>
                        <template v-else-if="lhStatus?.installed && !lhStatus?.browser_found">
                          Lighthouse is installed, but Chrome or Edge was not found on this machine.
                        </template>
                        <template v-else>
                          Install Lighthouse locally into <span class="mono">~/.keystone/tools/lighthouse</span> to run Performance, Accessibility, Best Practices, and SEO audits.
                        </template>
                      </p>
                      <p v-if="lhStatus?.ready && lhStatus.browser_path" class="small faint mono truncate">{{ lhStatus.browser_path }}</p>
                    </div>
                    <div class="s-row-ctrl">
                      <button v-if="lhStatus?.ready" type="button" class="btn sm" @click="go('browser')">
                        <Icon name="gauge" :size="13" /> Open inspector
                      </button>
                      <button
                        v-else
                        type="button"
                        class="btn sm primary"
                        :class="{ busy: lhInstalling }"
                        :disabled="lhInstalling"
                        @click="installLighthouse"
                      >
                        <span v-if="lhInstalling" class="spin"></span><Icon v-else name="download" :size="13" />
                        {{ lhInstalling ? 'Installing…' : 'Install Lighthouse' }}
                      </button>
                    </div>
                  </div>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Side-by-side browser &amp; Chrome import</span>
                      <p class="small muted">Toggle next to chat anytime with <kbd>Alt</kbd>+<kbd>B</kbd>, or import bookmarks and cookies from Chrome inside the browser pane.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <button type="button" class="btn sm" @click="openDockedBrowser"><Icon name="columns" :size="13" /> Dock beside chat</button>
                      <button type="button" class="btn sm quiet" @click="go('browser')">Full width</button>
                    </div>
                  </div>

                  <div v-if="browserGuard" class="s-row s-row-switch">
                    <div class="s-row-info">
                      <div class="guard-title">
                        <strong class="s-row-title">{{ browserGuard.title }}</strong>
                        <span class="chip good">{{ ENFORCE_LABEL[browserGuard.enforcement] }}</span>
                      </div>
                      <p class="small muted">{{ browserGuard.description }}</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :aria-label="browserGuard.title"
                        :checked="browserGuard.effective"
                        @change="setGuardrail(browserGuard, ($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </div>
                </div>
              </section>
            </div>
          </div>

          <!-- ================================================================ TAB 6: AUTOMATIONS -->
          <div
            role="tabpanel"
            aria-labelledby="stab-automations"
            :hidden="activeTab !== 'automations' ? ('until-found' as any) : undefined"
            @beforematch="selectTab('automations')"
          >
            <div class="s-pane">
              <WorkstationPanels section="automations" @counts="onAutoCounts" />
            </div>
          </div>

          <!-- ================================================================ TAB 7: GENERAL -->
          <div
            role="tabpanel"
            aria-labelledby="stab-general"
            :hidden="activeTab !== 'general' ? ('until-found' as any) : undefined"
            @beforematch="selectTab('general')"
          >
            <div class="s-pane">
              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Appearance</h3>
                    <p class="small muted">Choose how Keystone looks across workspaces and editors.</p>
                  </div>
                </div>
                <div class="theme-grid" role="group" aria-label="Color theme">
                  <button
                    v-for="opt in THEME_CHOICES"
                    :key="opt.id"
                    type="button"
                    class="panel theme-card"
                    :aria-pressed="theme.value === opt.id"
                    @click="setTheme(opt.id)"
                  >
                    <div class="theme-preview" :class="opt.id" aria-hidden="true">
                      <span class="tp-rail"></span>
                      <span class="tp-canvas">
                        <span class="tp-bar"></span>
                        <span class="tp-card"></span>
                        <span class="tp-accent"></span>
                      </span>
                    </div>
                    <div class="theme-meta">
                      <span class="theme-name">
                        <Icon :name="opt.icon" :size="14" />
                        <strong>{{ opt.label }}</strong>
                        <span v-if="theme.value === opt.id" class="chip accent">Active</span>
                      </span>
                      <span class="small muted">{{ opt.desc }}</span>
                    </div>
                  </button>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Software updates &amp; GitHub Releases</h3>
                    <p class="small muted">
                      Automatically check, verify (SHA-256 + optional Ed25519 signature), download, and apply live Keystone releases published by GitHub Actions.
                    </p>
                  </div>
                  <span
                    class="chip"
                    :class="
                      state.updates?.state === 'ready' || state.updates?.state === 'available'
                        ? 'accent'
                        : state.updates?.state === 'up_to_date'
                          ? 'good'
                          : state.updates?.state === 'error'
                            ? 'warn'
                            : ''
                    "
                  >
                    <Icon
                      :name="
                        state.updates?.state === 'ready'
                          ? 'check'
                          : state.updates?.state === 'available' || state.updates?.state === 'downloading'
                            ? 'download'
                            : state.updates?.state === 'error'
                              ? 'warn'
                              : 'verified'
                      "
                      :size="11"
                    />
                    <template v-if="state.updates?.state === 'checking'">Checking…</template>
                    <template v-else-if="state.updates?.state === 'downloading'">Downloading {{ state.updates.percent }}%</template>
                    <template v-else-if="state.updates?.state === 'ready'">Ready: v{{ state.updates.latest?.version }}</template>
                    <template v-else-if="state.updates?.state === 'available'">v{{ state.updates.latest?.version }} available</template>
                    <template v-else-if="state.updates?.state === 'applying'">Installing &amp; restarting…</template>
                    <template v-else-if="state.updates?.state === 'up_to_date'">Up to date · v{{ state.updates.current_version }}</template>
                    <template v-else-if="state.updates?.state === 'error'">Check failed</template>
                    <template v-else>v{{ state.updates?.current_version || state.version }}</template>
                  </span>
                </div>

                <div class="panel s-surface">
                  <!-- Live status & action bar -->
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">
                        Keystone v{{ state.updates?.current_version || state.version }}
                        <span class="small faint mono">({{ state.updates?.platform || 'local' }})</span>
                      </span>
                      <p class="small muted">
                        <template v-if="state.updates?.state === 'ready' && state.updates.latest">
                          v{{ state.updates.latest.version }} downloaded and verified
                          <span v-if="state.updates.verified_sha256"> · SHA-256 ok</span>
                          <span v-if="state.updates.verified_signature"> · Ed25519 ok</span>.
                          Restart to swap binaries automatically.
                        </template>
                        <template v-else-if="state.updates?.state === 'available' && state.updates.latest">
                          New {{ state.updates.latest.channel }} release v{{ state.updates.latest.version }} found
                          <span v-if="state.updates.latest.size"> ({{ fmtBytes(state.updates.latest.size) }})</span>.
                        </template>
                        <template v-else-if="state.updates?.state === 'downloading'">
                          Downloading v{{ state.updates.latest?.version }} — {{ fmtBytes(state.updates.downloaded_bytes) }}
                          <template v-if="state.updates.total_bytes"> / {{ fmtBytes(state.updates.total_bytes) }}</template>
                          ({{ state.updates.percent }}%)
                        </template>
                        <template v-else-if="state.updates?.state === 'error'">
                          {{ state.updates.error }}
                        </template>
                        <template v-else-if="state.updates?.config?.configured">
                          Connected to <span class="mono">{{ state.updates.config.manifest_url || state.updates.config.repo }}</span>
                          <span v-if="state.updates.checked_at"> · checked {{ limitsAge(state.updates.checked_at) }}</span>
                        </template>
                        <template v-else>
                          Enter your GitHub repository (<span class="mono">owner/repo</span>) below to enable live updates from GitHub Actions.
                        </template>
                      </p>
                      <div v-if="state.updates?.state === 'downloading'" class="upd-prog">
                        <div class="upd-prog-fill" :style="{ width: Math.max(4, state.updates.percent || 4) + '%' }"></div>
                      </div>
                    </div>
                    <div class="s-row-ctrl">
                      <button
                        v-if="state.updates?.state === 'ready'"
                        type="button"
                        class="btn sm primary"
                        @click="applyUpdateNow()"
                      >
                        <Icon name="refresh" :size="13" /> Restart &amp; install v{{ state.updates.latest?.version }}
                      </button>
                      <button
                        v-else-if="state.updates?.state === 'available'"
                        type="button"
                        class="btn sm primary"
                        @click="downloadUpdate()"
                      >
                        <Icon name="download" :size="13" /> Download v{{ state.updates.latest?.version }}
                      </button>
                      <button
                        type="button"
                        class="btn sm"
                        :disabled="updBusy || state.updates?.state === 'checking' || state.updates?.state === 'downloading'"
                        @click="runUpdateCheck"
                      >
                        <Icon name="refresh" :size="13" :class="{ turning: updBusy || state.updates?.state === 'checking' }" />
                        {{ updBusy || state.updates?.state === 'checking' ? 'Checking…' : 'Check now' }}
                      </button>
                      <button
                        v-if="state.updates?.latest?.html_url"
                        type="button"
                        class="btn sm quiet"
                        @click="openReleasePage(state.updates.latest.html_url)"
                      >
                        <Icon name="external" :size="13" /> Release
                      </button>
                    </div>
                  </div>

                  <div v-if="state.updates?.latest?.notes" class="s-row upd-notes-row">
                    <details class="upd-notes">
                      <summary class="small muted">Release notes for v{{ state.updates.latest.version }}</summary>
                      <pre class="upd-notes-pre small">{{ state.updates.latest.notes }}</pre>
                    </details>
                  </div>

                  <!-- GitHub Repository -->
                  <div class="s-row">
                    <div class="s-row-info">
                      <label class="s-row-title" for="upd-repo">GitHub repository</label>
                      <p class="small muted">Repository running <span class="mono">.github/workflows/release.yml</span> (e.g. <span class="mono">your-org/keystone</span>).</p>
                    </div>
                    <div class="s-row-ctrl upd-field-ctrl">
                      <input
                        id="upd-repo"
                        v-model="updForm.repo"
                        class="field mono"
                        type="text"
                        placeholder="owner/keystone"
                        @keydown.enter="saveUpdaterFields()"
                      />
                      <button type="button" class="btn sm" :disabled="updSaving" @click="saveUpdaterFields()">Save</button>
                    </div>
                  </div>

                  <!-- Release channel -->
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Release channel</span>
                      <p class="small muted">Choose whether to receive only tagged stable builds or include <span class="mono">-beta</span> / <span class="mono">-rc</span> pre-releases.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="state.updates?.config?.channel || 'stable'"
                        label="Release channel"
                        heading="Update channel"
                        :options="UPDATE_CHANNELS"
                        style="width: 100%"
                        @update:model-value="saveUpdaterFields({ channel: $event })"
                      />
                    </div>
                  </div>

                  <!-- Auto-check & auto-download switches -->
                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Check for updates automatically</span>
                      <p class="small muted">Checks quietly 15 seconds after launch and every 4 hours in the background.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :checked="state.updates?.config?.auto_check ?? true"
                        @change="saveUpdaterFields({ auto_check: ($event.target as HTMLInputElement).checked })"
                      />
                    </div>
                  </label>

                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Download verified updates in background</span>
                      <p class="small muted">Downloads and verifies SHA-256/signature automatically so updates are ready with one click.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :checked="state.updates?.config?.auto_download ?? false"
                        @change="saveUpdaterFields({ auto_download: ($event.target as HTMLInputElement).checked })"
                      />
                    </div>
                  </label>

                  <!-- Advanced: custom manifest, Ed25519 key, private repo PAT -->
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Signing, custom feed &amp; private repo access</span>
                      <p class="small muted">Optional Ed25519 public key, self-hosted <span class="mono">latest.json</span> URL, or read-only GitHub token for private repos.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <button type="button" class="btn sm quiet" @click="updForm.showAdvanced = !updForm.showAdvanced">
                        {{ updForm.showAdvanced ? 'Hide advanced' : 'Advanced' }}
                        <Icon :name="updForm.showAdvanced ? 'down' : 'chevron'" :size="12" />
                      </button>
                    </div>
                  </div>

                  <template v-if="updForm.showAdvanced">
                    <div class="s-row">
                      <div class="s-row-info">
                        <label class="s-row-title" for="upd-manifest">Custom manifest URL (optional)</label>
                        <p class="small muted">Overrides the GitHub repository feed with a direct <span class="mono">latest.json</span> endpoint.</p>
                      </div>
                      <div class="s-row-ctrl upd-field-ctrl">
                        <input
                          id="upd-manifest"
                          v-model="updForm.manifestUrl"
                          class="field mono"
                          type="url"
                          placeholder="https://releases.example.com/latest.json"
                          @keydown.enter="saveUpdaterFields()"
                        />
                        <button type="button" class="btn sm" :disabled="updSaving" @click="saveUpdaterFields()">Save</button>
                      </div>
                    </div>

                    <div class="s-row">
                      <div class="s-row-info">
                        <label class="s-row-title" for="upd-pubkey">Ed25519 signing public key (optional)</label>
                        <p class="small muted">Base64 or 64-char hex key from <span class="mono">node scripts/generate-update-manifest.mjs --keygen</span>. When set, unsigned updates are rejected.</p>
                      </div>
                      <div class="s-row-ctrl upd-field-ctrl">
                        <input
                          id="upd-pubkey"
                          v-model="updForm.publicKey"
                          class="field mono"
                          type="text"
                          placeholder="Base64 Ed25519 public key"
                          @keydown.enter="saveUpdaterFields()"
                        />
                        <button type="button" class="btn sm" :disabled="updSaving" @click="saveUpdaterFields()">Save</button>
                      </div>
                    </div>

                    <div class="s-row">
                      <div class="s-row-info">
                        <label class="s-row-title" for="upd-token">Private repo GitHub token (optional)</label>
                        <p class="small muted">
                          Leave blank to reuse your local GitHub CLI (<span class="mono">gh auth login</span>) session automatically, or store a read-only token locally (never returned over HTTP).
                          <span v-if="state.updates?.config?.has_github_token" class="chip good" style="margin-left: 6px">Token configured</span>
                        </p>
                      </div>
                      <div class="s-row-ctrl upd-field-ctrl">
                        <input
                          id="upd-token"
                          v-model="updForm.tokenInput"
                          class="field mono"
                          type="password"
                          autocomplete="off"
                          :placeholder="state.updates?.config?.has_github_token ? '•••••••• (replace token)' : 'github_pat_…'"
                          @keydown.enter="saveUpdateToken"
                        />
                        <button type="button" class="btn sm" :disabled="updSaving || !updForm.tokenInput.trim()" @click="saveUpdateToken">Save</button>
                        <button v-if="state.updates?.config?.has_github_token" type="button" class="btn sm quiet danger" :disabled="updSaving" @click="clearUpdateToken">Clear</button>
                      </div>
                    </div>
                  </template>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Background, system tray &amp; keep awake</h3>
                    <p class="small muted">Keep Keystone alive in the system tray and prevent your PC from sleeping while agents or automations work — including while Windows is locked (<kbd>Win</kbd>+<kbd>L</kbd>).</p>
                  </div>
                  <span class="chip" :class="state.power.awake_active ? 'good' : ''">
                    <Icon name="bolt" :size="11" />
                    {{ state.power.awake_active ? (state.power.display_active ? 'PC + Display awake' : 'Keeping PC awake') : state.power.mode === 'while_running' ? 'Standby · auto on run' : 'Sleep normal' }}
                  </span>
                </div>
                <div class="panel s-surface">
                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Keep running in the background / system tray on close</span>
                      <p class="small muted">Closing the Keystone window hides it to the system tray instead of exiting, so running agents, MCP tools, and scheduled automations keep running. Use tray menu → Quit to exit completely.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :checked="state.power.tray_on_close"
                        @change="setPowerFlag('tray_on_close', ($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </label>

                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Keep computer awake</span>
                      <p class="small muted">Uses Windows <span class="mono">ES_SYSTEM_REQUIRED</span> power assertions so background agents finish cleanly even when your screen turns off or the computer is locked.</p>
                    </div>
                    <div class="s-row-ctrl s-picker-ctrl">
                      <Picker
                        :model-value="state.power.mode"
                        label="Keep computer awake"
                        heading="Power & wake-lock mode"
                        :options="AWAKE_MODE_OPTS"
                        style="width: 100%"
                        @update:model-value="setPowerMode($event)"
                      />
                    </div>
                  </div>

                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Keep display awake too</span>
                      <p class="small muted">Optional: keeps the monitor active while the wake-lock is engaged (useful for unattended GUI Computer Use runs).</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :checked="state.power.keep_display"
                        @change="setPowerFlag('keep_display', ($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </label>

                  <label class="s-row s-row-switch s-row-click">
                    <div class="s-row-info">
                      <span class="s-row-title">Auto-resume interrupted runs</span>
                      <p class="small muted">If Keystone restarts or crashes mid-turn, automatically pick up where the agent left off without repeating completed work (and preserve queued follow-ups).</p>
                    </div>
                    <div class="s-row-ctrl">
                      <input
                        class="switch"
                        type="checkbox"
                        role="switch"
                        :checked="autoResumeEnabled"
                        @change="setAutoResume(($event.target as HTMLInputElement).checked)"
                      />
                    </div>
                  </label>

                  <div v-if="hasWindowControls" class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Desktop tray actions</span>
                      <p class="small muted">Click the Keystone tray icon anytime to restore the window immediately.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <button type="button" class="btn sm" @click="hideToTray"><Icon name="hide" :size="13" /> Minimize to tray now</button>
                      <button type="button" class="btn sm quiet danger" @click="quitApp"><Icon name="x" :size="13" /> Quit Keystone</button>
                    </div>
                  </div>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Keyboard &amp; quick commands</h3>
                    <p class="small muted">Fast navigation without leaving the keyboard.</p>
                  </div>
                </div>
                <div class="panel s-surface">
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Command palette</span>
                      <p class="small muted">Jump to any project, thread, settings page, or action.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <kbd>{{ kbd('mod+k') }}</kbd>
                      <button type="button" class="btn sm" @click="overlays.palette = true">Open palette</button>
                    </div>
                  </div>
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Keyboard shortcuts</span>
                      <p class="small muted">Inspect all shortcuts for Workspace, Code editor, Browser, and Settings.</p>
                    </div>
                    <div class="s-row-ctrl">
                      <kbd>{{ kbd('mod+/') }}</kbd>
                      <button type="button" class="btn sm" @click="overlays.shortcuts = true">View shortcuts</button>
                    </div>
                  </div>
                </div>
              </section>

              <section class="s-group">
                <div class="s-group-head">
                  <div>
                    <h3>Storage &amp; about</h3>
                    <p class="small muted">All threads, memory notes, audit indexes, and settings stay local to your machine.</p>
                  </div>
                </div>
                <div class="panel s-surface">
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Local data folder</span>
                      <p class="small muted mono truncate">{{ state.dataDir }}</p>
                    </div>
                    <div class="s-row-ctrl">
                      <button type="button" class="btn sm" @click="copyText(state.dataDir, 'Data folder path copied')">
                        <Icon name="copy" :size="13" /> Copy path
                      </button>
                    </div>
                  </div>
                  <div class="s-row">
                    <div class="s-row-info">
                      <span class="s-row-title">Keystone engine</span>
                      <p class="small muted">Version <span class="mono">{{ state.version }}</span></p>
                    </div>
                    <div class="s-row-ctrl">
                      <span class="chip" :class="state.online ? 'good' : 'warn'">
                        <span class="dot" :class="{ on: state.online }"></span>
                        {{ state.online ? 'Connected' : 'Reconnecting' }}
                      </span>
                      <button type="button" class="btn sm quiet" :class="{ busy: refreshing }" :disabled="refreshing" @click="refresh">
                        <Icon name="refresh" :size="13" /> Re-check CLIs
                      </button>
                    </div>
                  </div>
                </div>
              </section>
            </div>
          </div>
        </div>
      </div>
    </div>

    <SeatSetup v-if="setupFor" :key="setupFor" :seat-id="setupFor" @close="setupFor = ''" @install="install" @next="setupFor = $event" />
  </div>
  </div>
</template>

<style scoped>
@property --fade-start {
  syntax: '<length>';
  inherits: false;
  initial-value: 0px;
}
@property --fade-end {
  syntax: '<length>';
  inherits: false;
  initial-value: 0px;
}

.settings-host {
  container-type: inline-size;
  container-name: settings;
  height: 100%;
  min-height: 0;
  overflow: hidden;
}
.settings-shell {
  display: grid;
  grid-template-columns: 236px minmax(0, 1fr);
  height: 100%;
  min-height: 0;
  overflow: hidden;
  background: var(--page);
}

/* ------------------------------------------------------------------ Left settings sidebar */
.s-nav {
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--surface);
  border-right: 1px solid var(--line);
}
.s-nav-top {
  padding: 16px 14px 10px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  flex: none;
}
.s-nav-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 0 2px;
}
.s-nav-head h2 {
  font-size: 15px;
  font-weight: 800;
  letter-spacing: -0.015em;
}
.s-nav-kbd {
  font-size: 10.5px;
  height: 18px;
  min-width: 18px;
}
.s-filter {
  height: 30px;
  font-size: 12.5px;
  background: var(--page);
  border-color: var(--line);
}
.s-tablist {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 4px 10px 14px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.s-nav-group {
  padding: 12px 8px 4px;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--ink-3);
}
.s-nav-group:first-child {
  padding-top: 4px;
}
.s-tab {
  position: relative;
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  height: 34px;
  padding: 0 10px;
  border: 0;
  border-radius: 7px;
  background: transparent;
  color: var(--ink-2);
  font-size: 13px;
  font-weight: 500;
  text-align: left;
  cursor: pointer;
  flex: none;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.s-tab:hover {
  background: var(--hover);
  color: var(--ink);
}
.s-tab[aria-selected='true'] {
  background: var(--selected);
  color: var(--ink);
}
.s-tab[aria-selected='true']::before {
  content: '';
  position: absolute;
  left: 0;
  top: 7px;
  bottom: 7px;
  border-inline-start: 2.5px solid var(--accent);
  border-radius: 2px;
}
.s-tab[aria-selected='true'] :deep(.icon) {
  color: var(--accent-strong);
}
.s-tab-lbl {
  flex: 1;
  min-width: 0;
}
.s-tab-badge {
  font-size: 11px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 99px;
  background: var(--sunken);
  color: var(--ink-2);
}
.s-tab-badge.accent {
  background: var(--accent-wash);
  color: var(--accent-strong);
}
.s-tab-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--warn);
  flex: none;
}
.s-nav-empty {
  padding: 14px 8px;
}
.s-nav-foot {
  padding: 8px 10px;
  border-top: 1px solid var(--line);
  flex: none;
}
.s-foot-btn {
  display: flex;
  align-items: center;
  gap: 7px;
  width: 100%;
  height: 30px;
  padding: 0 8px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.s-foot-btn:hover {
  background: var(--hover);
  color: var(--ink);
}
.s-foot-copy {
  margin-left: auto;
  opacity: 0.65;
}

/* ------------------------------------------------------------------ Right settings content */
.s-body {
  min-width: 0;
  min-height: 0;
  height: 100%;
  overflow-y: auto;
  overflow-x: clip;
  scrollbar-gutter: stable;
  padding: clamp(16px, 2.6cqi, 28px) clamp(14px, 3.2cqi, 36px) 60px;
}
.s-content {
  max-width: 860px;
  margin: 0 auto;
}
.s-head {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
  padding-bottom: 18px;
  margin-bottom: 22px;
  border-bottom: 1px solid var(--line);
}
.s-head-text {
  min-width: 0;
}
.s-eyebrow {
  display: block;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--ink-3);
  margin-bottom: 4px;
}
.s-head h1 {
  font-size: 23px;
  font-variation-settings: 'wdth' 108;
  line-height: 1.2;
}
.s-head p {
  margin-top: 5px;
  max-width: 64ch;
  font-size: 13.5px;
}
.s-head-act {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
}

/* Panels container: zero gap, zero padding/border on [role="tabpanel"] itself (required for hidden="until-found") */
.s-panels {
  display: block;
}
.s-pane {
  display: flex;
  flex-direction: column;
  gap: 24px;
}

/* ------------------------------------------------------------------ Reusable section rhythm */
.s-group {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.s-group-head {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}
.s-group-head h3 {
  font-size: 14px;
  font-weight: 700;
  color: var(--ink);
}
.s-group-head p {
  margin-top: 3px;
  max-width: 68ch;
}
.s-surface {
  overflow: hidden;
}
.s-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 13px 16px;
  border-top: 1px solid var(--line);
}
.s-row:first-child {
  border-top: 0;
}
.s-row-click {
  cursor: pointer;
}
.s-row-click:hover {
  background: color-mix(in srgb, var(--hover) 45%, transparent);
}
.s-row-stack {
  flex-direction: column;
  align-items: stretch;
  gap: 10px;
}
.s-row-inline {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 14px;
}
.s-row-info {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.s-row-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ink);
}
.s-row-ctrl {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
}
.s-picker-ctrl {
  width: 280px;
  max-width: 100%;
}
.s-num-field {
  width: 112px;
  text-align: right;
}
.s-table-wrap {
  overflow-x: auto;
}

/* ------------------------------------------------------------------ Seats grid & cards */
.grow {
  flex: 1;
  min-width: 0;
}
.seats-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(300px, 100%), 1fr));
  gap: 12px;
}
.seat {
  padding: 14px 16px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
  transition:
    opacity var(--t-med) ease,
    border-color var(--t-fast) ease;
}
.seat.checking {
  opacity: 0.6;
}
.seat.off {
  background: transparent;
  border-style: dashed;
}
.seat-top {
  display: flex;
  align-items: center;
  gap: 8px;
}
.seat-id {
  display: flex;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
}
.seat-id h4 {
  font-size: 15px;
  font-weight: 700;
}
.inline-copy {
  display: inline-grid;
  width: 22px;
  height: 22px;
  vertical-align: middle;
}
.twist {
  transition: transform var(--t-med) var(--ease-out);
}
.twist.open {
  transform: rotate(90deg);
}
.setup-bar {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 11px 14px;
  border-radius: var(--r-md);
  border: 1px solid color-mix(in srgb, var(--accent) 30%, var(--line));
  background: var(--accent-wash);
  font-size: 13px;
  line-height: 1.45;
}
.setup-bar > svg {
  flex: none;
  color: var(--accent-strong);
}
.auth-line {
  display: flex;
  align-items: center;
  gap: 6px;
  margin: 0;
  color: var(--warn);
}
.auth-line.ok {
  color: var(--good);
}
.job {
  display: grid;
  gap: 6px;
  padding: 9px 11px;
  border-radius: var(--r-md);
  background: var(--sunken);
  border: 1px solid var(--line-strong);
}
.job.running {
  background: color-mix(in srgb, var(--accent-wash) 45%, var(--sunken));
  border-color: color-mix(in srgb, var(--accent) 45%, var(--line));
}
.job.ok {
  background: color-mix(in srgb, var(--good-wash) 45%, var(--sunken));
  border-color: color-mix(in srgb, var(--good) 40%, var(--line));
}
.job.failed {
  background: color-mix(in srgb, var(--bad-wash) 50%, var(--sunken));
  border-color: color-mix(in srgb, var(--bad) 45%, var(--line));
}
.job-top {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  line-height: 1.45;
}
.job-top > .spin,
.job-top > svg {
  flex: none;
  margin-top: 3px;
}
.job.ok .job-top > svg {
  color: var(--good);
}
.job.failed .job-top > svg {
  color: var(--bad);
}
.job-actions {
  display: flex;
  gap: 4px;
  margin-left: -6px;
}
.job-log {
  margin: 0;
  padding: 8px 10px;
  max-height: 180px;
  overflow: auto;
  border-radius: var(--r-sm);
  background: var(--code-bg);
  border: 1px solid var(--line);
  font-size: 12px;
  line-height: 1.5;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  user-select: text;
}
.limits {
  display: grid;
  gap: 6px;
  padding: 10px 12px;
  border-radius: var(--r-md);
  background: var(--sunken);
}
.limit-top {
  display: flex;
  justify-content: space-between;
  gap: 10px;
}
.limit-foot {
  display: flex;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}
.ov-lbl {
  color: var(--ink-2);
  font-weight: 600;
}
.ov-lbl.good {
  color: var(--good);
}
.ov-lbl.warn {
  color: var(--warn);
}
.ov-lbl.bad {
  color: var(--bad);
}
.track {
  height: 5px;
  border-radius: 3px;
  background: var(--line);
  overflow: hidden;
}
.fillbar {
  height: 100%;
  border-radius: 3px;
  background: var(--ink-2);
  transform-origin: left;
  animation: limit-in 600ms var(--ease-out) both;
  transition: width var(--t-slow) var(--ease-out);
}
.fillbar.warn {
  background: var(--warn);
}
.fillbar.bad {
  background: var(--bad);
}
@keyframes limit-in {
  from {
    transform: scaleX(0);
  }
}
.models {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  align-items: center;
}
.pathrow {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  align-items: center;
  padding-top: 6px;
  margin-top: auto;
  border-top: 1px solid var(--line);
}
.chip-btn {
  cursor: pointer;
  border: 0;
  font: inherit;
  font-size: 12px;
}
.chip-btn:hover {
  background: var(--hover);
}
.pad {
  padding: 14px 16px;
}
.wide {
  width: 100%;
}

/* ------------------------------------------------------------------ Guardrails & skills */
.guard-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  align-items: center;
}
.stale {
  opacity: 0.65;
  transition: opacity var(--t-fast) ease;
}
.guard-title {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}
.skill-preview-wrap {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: 6px;
}
.skill-preview-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

/* ------------------------------------------------------------------ Prices */
.price {
  width: 82px;
  text-align: right;
}
.pricebar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding: 10px 12px;
  border-top: 1px solid var(--line);
}

/* ------------------------------------------------------------------ Voice */
.v-pack {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 14px 16px;
}
.v-pack.ready {
  border-color: color-mix(in srgb, var(--good) 40%, var(--line));
}
.v-pack.busy {
  border-color: color-mix(in srgb, var(--accent) 45%, var(--line));
}
.v-pack.failed {
  border-color: color-mix(in srgb, var(--bad) 45%, var(--line));
}
.v-pack-top {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}
.v-pack-title {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}
.v-pack-sub {
  margin-top: 3px;
  line-height: 1.4;
}
.v-pack-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}
.v-pack-picker {
  padding-top: 10px;
  border-top: 1px solid var(--line);
}
.v-prog-track {
  height: 5px;
  border-radius: 3px;
  background: var(--line);
  overflow: hidden;
}
.v-prog-fill {
  height: 100%;
  border-radius: 3px;
  background: var(--accent);
  transition: width 260ms var(--ease-out);
}
.v-pack-err {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--bad);
  margin: 0;
}
.s-group-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  flex: none;
}
.s-key-chips {
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 6px;
}
.v-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}
.v-grid3 {
  display: grid;
  grid-template-columns: 1fr 1fr 1fr;
  gap: 10px;
}
.v-row {
  display: flex;
  align-items: flex-end;
  gap: 8px;
}
.v-align-btn {
  height: 32px;
  flex: none;
}
.v-local {
  width: 100%;
}
.v-local summary {
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  user-select: none;
  list-style: none;
  font-weight: 600;
}
.v-local summary::-webkit-details-marker {
  display: none;
}
.v-local[open] .v-adv-chev {
  transform: rotate(90deg);
}
.v-local-body {
  display: flex;
  flex-direction: column;
  gap: 10px;
  margin-top: 12px;
}
.v-prov-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.v-key-row {
  display: flex;
  align-items: center;
  gap: 6px;
}
.v-prov-foot {
  display: flex;
  justify-content: flex-end;
}

/* ------------------------------------------------------------------ General / Theme cards */
.theme-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 12px;
}
.theme-card {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px;
  text-align: left;
  cursor: pointer;
  transition:
    border-color var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.theme-card:hover {
  border-color: var(--line-strong);
}
.theme-card[aria-pressed='true'] {
  border-color: var(--accent);
  background: color-mix(in srgb, var(--accent-wash) 24%, var(--surface));
}
.theme-preview {
  display: grid;
  grid-template-columns: 16px 1fr;
  height: 68px;
  border-radius: 7px;
  border: 1px solid var(--line);
  overflow: hidden;
}
.theme-preview .tp-rail {
  background: #17191a;
}
.theme-preview .tp-canvas {
  position: relative;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px;
}
.theme-preview .tp-bar {
  height: 6px;
  width: 55%;
  border-radius: 3px;
}
.theme-preview .tp-card {
  flex: 1;
  border-radius: 4px;
}
.theme-preview .tp-accent {
  position: absolute;
  right: 8px;
  top: 8px;
  width: 14px;
  height: 6px;
  border-radius: 3px;
  background: var(--accent);
}
.theme-preview.light .tp-rail {
  background: #e7e3d8;
  border-right: 1px solid #d1ccbe;
}
.theme-preview.light .tp-canvas {
  background: #f5f3ee;
}
.theme-preview.light .tp-bar {
  background: #c4bfb0;
}
.theme-preview.light .tp-card {
  background: #ffffff;
  border: 1px solid #ddd9cd;
}
.theme-preview.dark .tp-rail {
  background: #0d0f10;
}
.theme-preview.dark .tp-canvas {
  background: #151718;
}
.theme-preview.dark .tp-bar {
  background: #3a4044;
}
.theme-preview.dark .tp-card {
  background: #1f2223;
  border: 1px solid #33383b;
}
.theme-preview.system .tp-rail {
  background: linear-gradient(to bottom, #e7e3d8 50%, #0d0f10 50%);
}
.theme-preview.system .tp-canvas {
  background: linear-gradient(to right, #f5f3ee 50%, #151718 50%);
}
.theme-preview.system .tp-bar {
  background: linear-gradient(to right, #c4c0b2 50%, #3a4044 50%);
}
.theme-preview.system .tp-card {
  background: linear-gradient(to right, #ffffff 50%, #1f2223 50%);
  border: 1px solid #565b5f;
}
.theme-meta {
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.theme-name {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 13.5px;
}

/* ------------------------------------------------------------------ Responsive compact layout */
@container settings (max-width: 820px) {
  .settings-shell {
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: auto minmax(0, 1fr);
  }
  .s-nav {
    min-width: 0;
    border-right: 0;
    border-bottom: 1px solid var(--line);
  }
  .s-nav-top {
    flex-direction: row;
    align-items: center;
    justify-content: space-between;
    padding: 10px 14px 6px;
  }
  .s-nav-kbd,
  .s-nav-group,
  .s-nav-foot {
    display: none;
  }
  .s-filter {
    width: 200px;
  }
  .s-tablist {
    flex: none;
    flex-direction: row;
    overflow-x: auto;
    overflow-y: hidden;
    padding: 0 12px 8px;
    gap: 4px;
    scroll-snap-type: inline proximity;
    scrollbar-width: none;
    --fade-size: 2.25rem;
    scroll-padding-inline: var(--fade-size);
    mask:
      linear-gradient(black, black) no-clip subtract,
      linear-gradient(to right, black, transparent) 0 0 / var(--fade-start) 100% no-repeat no-clip,
      linear-gradient(to right, transparent, black) 100% 0 / var(--fade-end) 100% no-repeat no-clip;
    animation: reveal-fade-start linear both, hide-fade-end linear both;
    animation-timeline: scroll(self inline);
    animation-range: 0 var(--fade-size), calc(100% - var(--fade-size)) 100%;
  }
  .s-tablist::-webkit-scrollbar {
    display: none;
  }
  .s-tab {
    width: auto;
    height: 32px;
    padding: 0 10px;
    white-space: nowrap;
    scroll-snap-align: start;
  }
  .s-tab[aria-selected='true']::before {
    left: 8px;
    right: 8px;
    top: auto;
    bottom: 0;
    border-inline-start: 0;
    border-block-end: 2.5px solid var(--accent);
  }
  .s-body {
    padding: 20px 18px 48px;
  }
  .s-row:not(.s-row-switch) {
    flex-direction: column;
    align-items: stretch;
    gap: 10px;
  }
  .s-row:not(.s-row-switch) .s-row-ctrl,
  .s-row:not(.s-row-switch) .s-picker-ctrl {
    width: 100%;
    justify-content: flex-end;
  }
  .v-grid,
  .v-grid3,
  .theme-grid {
    grid-template-columns: 1fr;
  }
  .seats-grid {
    grid-template-columns: 1fr;
  }
}

@keyframes reveal-fade-start {
  to {
    --fade-start: var(--fade-size);
  }
}
@keyframes hide-fade-end {
  from {
    --fade-end: var(--fade-size);
  }
}

@media (forced-colors: active) {
  .s-tab[aria-selected='true']::before {
    border-color: Highlight;
  }
  .theme-card[aria-pressed='true'] {
    border-color: Highlight;
  }
}

@media (prefers-reduced-motion: reduce) {
  .fillbar,
  .turning {
    animation: none;
  }
}

.minw0 {
  min-width: 0;
}

.or-cat-ctrl {
  display: flex;
  flex-direction: column;
  justify-content: flex-end;
  gap: 6px;
}

.or-catalog {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-top: 10px;
  border-top: 1px solid var(--border);
}

.or-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 300px;
  overflow-y: auto;
  padding-right: 4px;
}

.or-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 12px;
  padding: 8px 10px;
  border-radius: var(--r-md, 8px);
  background: var(--bg-2);
  border: 1px solid var(--border);
  min-width: 0;
}

.or-item-top {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  margin-bottom: 2px;
}

.cu-prev-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.cu-prev-img {
  width: 100%;
  max-height: 360px;
  object-fit: contain;
  border-radius: var(--r-md, 8px);
  border: 1px solid var(--border);
  background: var(--bg-0);
}

.cu-log {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.cu-log-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 8px;
  border-radius: var(--r-sm, 6px);
  background: var(--bg-2);
  min-width: 0;
}

.perm-mode-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(210px, 1fr));
  gap: 8px;
}
.perm-mode-card {
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding: 11px 12px;
  text-align: left;
  cursor: pointer;
  border: 1px solid var(--line);
  transition: border-color var(--t-fast) ease, background-color var(--t-fast) ease;
}
.perm-mode-card:hover {
  background: var(--hover);
}
.perm-mode-card.on {
  border-color: var(--accent);
  background: color-mix(in srgb, var(--accent-wash) 26%, var(--surface));
}
.perm-mode-card.risky.on {
  border-color: var(--warn);
}
.perm-mode-top {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 13px;
}
.perm-mode-card p {
  margin: 0;
  line-height: 1.38;
}
.perm-rules-row {
  padding-top: 8px;
  padding-bottom: 10px;
}
.perm-rules-list {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  width: 100%;
}
.perm-rule-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 6px 4px 8px;
  border-radius: var(--r-sm, 6px);
  border: 1px solid var(--line);
  background: var(--sunken);
}

.s-tier-cell {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.s-tier-effort {
  display: flex;
  align-items: center;
  gap: 6px;
}

.s-tier-effort-lbl {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  white-space: nowrap;
  flex: none;
}

.upd-field-ctrl {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  width: min(280px, 100%);
}

.upd-field-ctrl .field {
  flex: 1;
  min-width: 0;
}

.upd-prog {
  margin-top: 8px;
  height: 5px;
  width: 100%;
  max-width: 320px;
  border-radius: 99px;
  background: var(--line);
  overflow: hidden;
}

.upd-prog-fill {
  height: 100%;
  border-radius: 99px;
  background: var(--accent);
  transition: width 0.2s ease;
}

.upd-notes-row {
  padding-top: 8px;
  padding-bottom: 10px;
}

.upd-notes {
  width: 100%;
}

.upd-notes summary {
  cursor: pointer;
  user-select: none;
}

.upd-notes-pre {
  margin: 8px 0 0;
  padding: 10px 12px;
  border-radius: var(--r-sm, 6px);
  background: var(--sunken);
  border: 1px solid var(--line);
  white-space: pre-wrap;
  max-height: 220px;
  overflow: auto;
  font-family: var(--mono);
}

.turning {
  animation: seats-spin 0.8s linear infinite;
}

.predict-stats-row {
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}
.predict-metrics {
  display: grid;
  grid-template-columns: repeat(4, minmax(92px, 1fr));
  gap: 10px;
  flex: 1;
  min-width: 0;
}
@media (max-width: 640px) {
  .predict-metrics {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}
.pm-cell {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 7px 10px;
  border-radius: var(--r-sm, 6px);
  background: var(--sunken);
  border: 1px solid var(--line);
  min-width: 0;
}
.pm-val {
  font-size: 14px;
  font-weight: 700;
  color: var(--ink);
  line-height: 1.2;
}
.pm-lbl {
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.chip.sec-warn {
  background: var(--warn-wash);
  border-color: color-mix(in srgb, var(--warn) 40%, transparent);
  color: var(--warn);
}
.chip.sec-crit {
  background: var(--bad-wash);
  border-color: color-mix(in srgb, var(--bad) 42%, transparent);
  color: var(--bad);
}
.sec-report {
  margin-top: 8px;
  padding: 10px 12px;
  border-radius: var(--r-sm, 6px);
  background: var(--sunken);
  border: 1px solid var(--line);
}
.sec-report-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 6px;
}
.sec-findings {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.sec-finding-row {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding-top: 6px;
  border-top: 1px solid var(--line);
}
.sec-finding-row:first-child {
  border-top: 0;
  padding-top: 0;
}
.sec-finding-body {
  min-width: 0;
  flex: 1;
}

@keyframes seats-spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
