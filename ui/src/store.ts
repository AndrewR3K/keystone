import { reactive, computed } from 'vue'
import { api, initAuthCookie } from './api'
import { hydrateLayoutFromSettings, toast, updateLayoutPrefs } from './ui'

export interface ModelInfo {
  id: string
  label: string
  tier: string
  ctx: number
  badge?: string
  input_per_m?: number
  output_per_m?: number
  cache_read_per_m?: number
  price_label?: string
  price_source?: string
}

export interface PowerStatus {
  mode: 'while_running' | 'always' | 'off'
  keep_display: boolean
  tray_on_close: boolean
  awake_active: boolean
  display_active: boolean
  running_threads: number
  locked_safe: boolean
  platform: string
}

export interface ComputerStatus {
  supported: boolean
  platform: string
  enabled: boolean
  paused: boolean
  cursor_overlay?: boolean
  cursor_mode?: 'independent' | 'strict' | 'shared'
  agent_cursor?: { screen_x: number; screen_y: number } | null
  monitors: { index: number; x: number; y: number; width: number; height: number; primary: boolean }[]
  last_shot: any
  history: { id: string; ts: number; action: string; summary: string; ok: boolean; error?: string; shot_url?: string }[]
}

export interface OpenRouterStatus {
  configured: boolean
  source: string
  base_url: string
  pinned_models: string[]
  catalog_count: number
  catalog_updated_at: number
}

export interface UpdateConfig {
  repo: string
  manifest_url: string
  channel: 'stable' | 'beta' | string
  auto_check: boolean
  auto_download: boolean
  public_key: string
  has_github_token: boolean
  configured: boolean
}

export interface ReleaseInfo {
  version: string
  channel: string
  pub_date: string
  notes: string
  html_url: string
  asset_url: string
  asset_name: string
  asset_kind: string
  sha256: string
  signature: string
  size: number
  cli_url: string
  cli_sha256: string
  cli_signature: string
  is_api_asset: boolean
}

export interface UpdateSnapshot {
  state: 'idle' | 'checking' | 'up_to_date' | 'available' | 'downloading' | 'ready' | 'applying' | 'error' | string
  current_version: string
  platform: string
  target_kind: 'desktop' | 'cli' | string
  config: UpdateConfig
  latest: ReleaseInfo | null
  downloaded_bytes: number
  total_bytes: number
  percent: number
  staged_path: string
  staged_cli_path: string
  checked_at: number
  error: string
  verified_sha256: boolean
  verified_signature: boolean
}

export type PermissionMode = 'plan' | 'review' | 'auto' | 'turbo'

export function normalizePermissionMode(raw?: string | null): PermissionMode {
  switch ((raw || '').trim().toLowerCase()) {
    case 'plan':
    case 'readonly':
    case 'read-only':
      return 'plan'
    case 'review':
    case 'request_review':
    case 'ask':
    case 'manual':
      return 'review'
    case 'turbo':
    case 'full':
    case 'yolo':
    case 'bypass':
      return 'turbo'
    default:
      return 'auto'
  }
}

export const PERMISSION_MODES: {
  id: PermissionMode
  label: string
  icon: string
  desc: string
  risky?: boolean
}[] = [
  {
    id: 'review',
    label: 'Request Review',
    icon: 'lock',
    desc: 'Run in sandbox; ask interactively before commands & sensitive operations.',
  },
  {
    id: 'auto',
    label: 'Auto',
    icon: 'shield',
    desc: 'Automatically decide if commands run; ask before risky or escalated actions.',
  },
  {
    id: 'turbo',
    label: 'Turbo',
    icon: 'shield-alert',
    desc: 'Run all commands and edits without restrictions.',
    risky: true,
  },
  {
    id: 'plan',
    label: 'Plan only',
    icon: 'show',
    desc: 'Read files and propose plans; no edits or shell commands.',
  },
]

export interface AllowRule {
  id: string
  kind: 'command' | 'tool' | string
  pattern: string
  scope: string
  created_at: number
}

export interface PermissionsState {
  default_mode: PermissionMode
  rules: AllowRule[]
}

export interface SecurityFinding {
  id: string
  severity: 'critical' | 'high' | 'medium' | 'low' | string
  category: string
  file: string
  line: number
  title: string
  detail: string
  remediation: string
}

export interface SecurityScanReport {
  root: string
  mode: string
  files_scanned: number
  trusted?: boolean
  external_tools_run: string[]
  summary: { critical: number; high: number; medium: number; low: number; total: number }
  findings: SecurityFinding[]
}

export interface McpToolPin {
  server: string
  sha256: string
  tool_count: number
  tool_names: string[]
  approved_at: number
  drifted: boolean
  pending_sha256: string
}

export interface ProjectTrustInfo {
  id: string
  name: string
  path: string
  trusted: boolean
}

export interface SecurityStatus {
  workspace_trust_enforced: boolean
  trusted_workspaces: string[]
  projects: ProjectTrustInfo[]
  mcp_pins: McpToolPin[]
  dpapi_active: boolean
  api_auth_active: boolean
  kill_switch_hotkey: string
}

export interface ApprovalRequest {
  id: string
  thread_id: string
  project_id: string
  seat: string
  kind: 'command' | 'file_change' | 'permissions' | 'tool' | 'user_input' | string
  title: string
  command: string
  command_prefix: string
  cwd: string
  tool_name: string
  reason: string
  risk: 'safe' | 'moderate' | 'high' | string
  details: any
  created_at: number
  status: string
}

export const EFFORT_LABEL: Record<string, string> = {
  '': 'Default',
  default: 'Default',
  none: 'Off',
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  xhigh: 'Extra High',
  max: 'Max',
}

export const EFFORT_HINT: Record<string, string> = {
  none: 'Minimal / no extended thinking',
  low: 'Fast answers, light reasoning',
  medium: 'Balanced depth & speed',
  high: 'Deep reasoning for complex work',
  xhigh: 'Extended deep reasoning',
  max: 'Peak thinking budget',
}

export function seatSupportsEffort(seatId: string): boolean {
  return ['claude', 'codex', 'antigravity', 'copilot', 'openrouter'].includes(seatId)
}

export function effortLevelsForSeat(seatId: string): string[] {
  switch (seatId) {
    case 'claude':
    case 'copilot':
      return ['low', 'medium', 'high', 'xhigh', 'max']
    case 'codex':
      return ['low', 'medium', 'high', 'xhigh']
    case 'antigravity':
      return ['none', 'low', 'medium', 'high', 'xhigh', 'max']
    case 'openrouter':
      return ['none', 'low', 'medium', 'high', 'xhigh']
    default:
      return []
  }
}

export function defaultEffortForTier(tier: string): string {
  if (tier === 'light') return 'low'
  if (tier === 'deep') return 'high'
  return 'medium'
}
export interface Seat {
  id: string
  name: string
  vendor: string
  kind: 'agent' | 'chat' | 'tool'
  installed: boolean
  path: string
  version: string
  note: string
  verified: boolean
  models: ModelInfo[]
  install_hint: string
  /** Hidden by the user: listed under Seats, left out of pickers. */
  hidden: boolean
  install: SeatSetup
  uninstall: SeatSetup
  docs_url: string
  /** Whether the CLI is signed in and able to answer, as far as Keystone can tell. */
  auth: { state: 'ok' | 'none' | 'unknown' | ''; need: '' | 'signin' | 'server' | 'model'; detail: string }
  /** Setup steps the engine can run for this seat in a terminal. */
  actions: string[]
}
/** What a seat still needs before it can answer, if anything. */
export function seatNeed(s: Seat): '' | 'install' | 'signin' | 'server' | 'model' {
  if (s.kind === 'tool') return ''
  if (!s.installed) return 'install'
  return s.auth?.state === 'none' ? s.auth.need || 'signin' : ''
}
/** One thing Keystone can do to a seat's CLI: the fixed command, or why it can't. */
export interface SeatSetup {
  available: boolean
  command: string
  reason: string
}
/** An install or removal started from the Seats screen. */
export interface SetupJob {
  seat: string
  action: 'install' | 'uninstall'
  command: string
  state: 'running' | 'ok' | 'failed'
  log: string
  message: string
  started_ms: number
  finished_ms: number
}
export interface Project {
  id: string
  path: string
  name: string
  opened_at: number
  pinned?: boolean
}
export interface Thread {
  id: string
  project_id: string
  title: string
  seat: string
  model: string
  last_model: string
  tier: string
  effort?: string
  mode: string
  cli_session: string
  pinned: boolean
  created_at: number
  updated_at: number
  turns: number
  requests: number
  ctx_tokens: number
  ctx_window: number
  tok_in: number
  tok_cache_read: number
  tok_cache_write: number
  tok_out: number
  cost_usd: number
  seed: string
  parent_id: string
  worktree_path?: string
  worktree_branch?: string
  running: boolean
  steer_mode?: 'live' | 'redirect' | ''
}

// The desktop shell loads the UI with ?shell=desktop; remembered for the life of the window.
if (new URLSearchParams(location.search).get('shell') === 'desktop') sessionStorage.setItem('ks.shell', 'desktop')
export const inDesktopShell = sessionStorage.getItem('ks.shell') === 'desktop'

export type View = 'workspace' | 'code' | 'browser' | 'audit' | 'memory' | 'diet' | 'seats'

export type SettingsTab = 'seats' | 'models' | 'voice' | 'guardrails' | 'integrations' | 'automations' | 'general'

export interface SettingsTabMeta {
  id: SettingsTab
  group: 'Agents & AI' | 'Workflow & Tools' | 'Application'
  label: string
  subtitle: string
  icon: string
  words: string
}

export const SETTINGS_TABS: SettingsTabMeta[] = [
  {
    id: 'seats',
    group: 'Agents & AI',
    label: 'Agents & seats',
    subtitle: 'Manage local agent CLIs, sign-in status, rate-limit windows, and discovered models.',
    icon: 'bot',
    words: 'seats cli claude codex antigravity agy neon carbon hydrogen orchestrator gemini copilot openrouter ollama install uninstall sign in auth path models tools',
  },
  {
    id: 'models',
    group: 'Agents & AI',
    label: 'Models & budgets',
    subtitle: 'Configure Smart Tier model & reasoning effort routing, predicted next prompts, image generation models, thread context budgets, and API-equivalent prices.',
    icon: 'sliders',
    words: 'smart tier routing light standard deep effort reasoning thinking level low medium high xhigh max context budget tokens turns lean mode model prices cost image generate nano banana gpt-image media dall-e predict predicted prompt ghost text tab autocomplete suggestion',
  },
  {
    id: 'voice',
    group: 'Agents & AI',
    label: 'Voice & live',
    subtitle: 'Configure offline neural speech, dictation, spoken replies, and optional real-time Live Voice providers.',
    icon: 'audio-lines',
    words: 'voice live audio speech dictation stt tts piper whisper gemini openai realtime api key microphone',
  },
  {
    id: 'guardrails',
    group: 'Workflow & Tools',
    label: 'Guardrails & skills',
    subtitle: 'Configure Local Permissions (Request Review / Auto / Turbo), always-allow rules, safety guardrails, and skills.',
    icon: 'shield',
    words: 'permissions approval approvals local request review auto turbo plan allowlist allow rules sandbox guardrails safety hooks rules skills deslop reviewer changelog formatters custom skill.md path',
  },
  {
    id: 'integrations',
    group: 'Workflow & Tools',
    label: 'Extensions, MCP & browser',
    subtitle: 'Manage official Microsoft 365 & Notion MCP connectors, secure web search, VS Code plugins, custom MCP servers, and the built-in browser.',
    icon: 'plug',
    words: 'extensions plugins vscode vue nuxt azurite tailwind pyright pylance rust-analyzer better comments lsp mcp servers stdio http external browser chrome lighthouse audit performance devtools computer use desktop screen mouse keyboard outlook email mail calendar teams microsoft workiq agent365 notion official web search fetch ssrf domain allowlist blocklist tavily brave exa serper searxng duckduckgo https',
  },
  {
    id: 'automations',
    group: 'Workflow & Tools',
    label: 'Automations',
    subtitle: 'Schedule recurring background prompts per project while Keystone is open.',
    icon: 'schedule',
    words: 'automations schedule recurring cron nightly daily background prompts interval',
  },
  {
    id: 'general',
    group: 'Application',
    label: 'General',
    subtitle: 'Appearance theme, automatic live updates, system tray, keyboard shortcuts, and local storage.',
    icon: 'settings',
    words: 'general appearance theme dark light system shortcuts version data folder storage about tray background sleep awake lock power updates auto update live release github actions channel beta stable download install signature ed25519',
  },
]

export const NAV_SECTIONS: { id: View; label: string; icon: string }[] = [
  { id: 'workspace', label: 'Workspace', icon: 'chat' },
  { id: 'code', label: 'Code', icon: 'code' },
  { id: 'browser', label: 'Browser', icon: 'globe' },
  { id: 'audit', label: 'Spend audit', icon: 'bars' },
  { id: 'memory', label: 'Memory', icon: 'memory' },
  { id: 'diet', label: 'Repo diet', icon: 'diet' },
]

export interface NavEntry {
  view: View
  projectId: string
  threadId: string
}

export const navHistory = reactive({
  stack: [] as NavEntry[],
  index: -1,
  traversing: false,
})

function sameEntry(a: NavEntry | undefined, b: NavEntry): boolean {
  return !!a && a.view === b.view && a.projectId === b.projectId && a.threadId === b.threadId
}

export function pushHistory() {
  if (!state.ready || navHistory.traversing) return
  const entry: NavEntry = { view: state.view, projectId: state.projectId, threadId: state.threadId }
  if (sameEntry(navHistory.stack[navHistory.index], entry)) return
  navHistory.stack.splice(navHistory.index + 1)
  navHistory.stack.push(entry)
  if (navHistory.stack.length > 50) navHistory.stack.shift()
  navHistory.index = navHistory.stack.length - 1
}

export const canGoBack = computed(() => navHistory.index > 0)
export const canGoForward = computed(() => navHistory.index >= 0 && navHistory.index < navHistory.stack.length - 1)

function describeEntry(e: NavEntry | undefined): string {
  if (!e) return ''
  if (e.view === 'workspace') {
    const t = e.projectId === state.projectId ? state.threads.find((x) => x.id === e.threadId) : null
    if (t?.title) return t.title
    const p = state.projects.find((x) => x.id === e.projectId)
    return p ? p.name : 'Workspace'
  }
  if (e.view === 'seats') return 'Settings'
  return NAV_SECTIONS.find((s) => s.id === e.view)?.label || e.view
}

export const backTargetLabel = computed(() => (canGoBack.value ? describeEntry(navHistory.stack[navHistory.index - 1]) : ''))
export const forwardTargetLabel = computed(() => (canGoForward.value ? describeEntry(navHistory.stack[navHistory.index + 1]) : ''))

async function restoreEntry(entry: NavEntry) {
  navHistory.traversing = true
  try {
    state.view = entry.view
    location.hash = entry.view === 'seats' ? `settings/${state.settingsTab}` : entry.view
    if (entry.projectId && entry.projectId !== state.projectId && state.projects.some((p) => p.id === entry.projectId)) {
      await selectProject(entry.projectId)
    }
    if (entry.view === 'workspace') {
      if (!entry.threadId || state.threads.some((t) => t.id === entry.threadId)) {
        state.threadId = entry.threadId
        if (state.projectId) localStorage.setItem('ks.thread.' + state.projectId, entry.threadId)
      }
    }
  } finally {
    navHistory.traversing = false
  }
}

export async function goBack() {
  if (!canGoBack.value) return
  navHistory.index -= 1
  await restoreEntry(navHistory.stack[navHistory.index])
}

export async function goForward() {
  if (!canGoForward.value) return
  navHistory.index += 1
  await restoreEntry(navHistory.stack[navHistory.index])
}

export const state = reactive({
  ready: false,
  bootError: '',
  version: '',
  dataDir: '',
  seats: [] as Seat[],
  limits: {} as Record<string, any>,
  setup: {} as Record<string, SetupJob>,
  voice: null as any,
  power: {
    mode: 'while_running',
    keep_display: false,
    tray_on_close: true,
    awake_active: false,
    display_active: false,
    running_threads: 0,
    locked_safe: true,
    platform: 'windows',
  } as PowerStatus,
  computer: null as ComputerStatus | null,
  openrouter: null as OpenRouterStatus | null,
  updates: null as UpdateSnapshot | null,
  permissions: { default_mode: 'auto', rules: [] } as PermissionsState,
  approvals: [] as ApprovalRequest[],
  security: null as SecurityStatus | null,
  projects: [] as Project[],
  settings: {} as Record<string, string>,
  view: 'workspace' as View,
  settingsTab: (SETTINGS_TABS.some((t) => t.id === sessionStorage.getItem('ks.settings.tab'))
    ? (sessionStorage.getItem('ks.settings.tab') as SettingsTab)
    : 'seats') as SettingsTab,
  projectId: '',
  threads: [] as Thread[],
  threadId: '',
  threadsLoading: false,
  /** False while the engine cannot be reached (the long-poll keeps retrying). */
  online: true,
})

export { toast } from './ui'

export function projectById(id: string) {
  return state.projects.find((p) => p.id === id) || null
}
export const project = computed(() => state.projects.find((p) => p.id === state.projectId) || null)
export const currentThread = computed(() => state.threads.find((t) => t.id === state.threadId) || null)
export const usableSeats = computed(() => state.seats.filter((s) => s.kind !== 'tool' && s.installed && !s.hidden))
export function seatById(id: string) {
  return state.seats.find((s) => s.id === id)
}

export function setting(key: string, fallback = ''): string {
  const v = state.settings[key]
  return v === undefined || v === '' ? fallback : v
}
export function settingBool(key: string, fallback: boolean): boolean {
  const v = state.settings[key]
  if (v === 'true' || v === '1') return true
  if (v === 'false' || v === '0') return false
  return fallback
}
export async function saveSettings(patch: Record<string, string | number | boolean>) {
  const out: Record<string, string> = {}
  for (const [k, v] of Object.entries(patch)) out[k] = String(v)
  state.settings = await api.put('settings', out)
}

export async function boot() {
  state.bootError = ''
  try {
    const [, s] = await Promise.all([initAuthCookie().catch(() => {}), api.get('state')])
    state.version = s.version
    state.dataDir = s.data_dir
    state.seats = s.seats
    state.limits = s.limits || {}
    state.setup = s.setup || {}
    state.voice = s.voice || null
    if (s.power) state.power = s.power
    if (s.computer) state.computer = s.computer
    if (s.openrouter) state.openrouter = s.openrouter
    if (s.updates) state.updates = s.updates
    if (s.permissions) state.permissions = { default_mode: normalizePermissionMode(s.permissions.default_mode), rules: s.permissions.rules || [] }
    if (Array.isArray(s.approvals)) state.approvals = s.approvals
    if (s.security) state.security = s.security
    state.projects = s.projects
    state.settings = s.settings
    const hydrated = hydrateLayoutFromSettings(s.settings?.['ui.layout'])
    if (hydrated?.lastView && !location.hash.replace(/^#/, '')) {
      const hv = hydrated.lastView as View
      if (NAV_SECTIONS.some((n) => n.id === hv)) state.view = hv
    }
    state.threadsLoading = true
    try {
      await loadThreads()
    } finally {
      state.threadsLoading = false
    }
    const lastThread = hydrated?.lastThreadId || localStorage.getItem('ks.lastThread')
    const foundThread = lastThread ? state.threads.find((t) => t.id === lastThread) : null
    if (foundThread) {
      state.threadId = foundThread.id
      state.projectId = foundThread.project_id || ''
    } else {
      const lastProj = hydrated?.lastProjectId || localStorage.getItem('ks.project')
      const pick = state.projects.find((p) => p.id === lastProj)
      state.projectId = pick ? pick.id : ''
      state.threadId = ''
    }
    state.ready = true
    navHistory.stack = [{ view: state.view, projectId: state.projectId, threadId: state.threadId }]
    navHistory.index = 0
  } catch (e: any) {
    state.bootError = e?.message || String(e)
  }
}

export async function refreshSeats(force = false) {
  const r = await api.get('seats' + (force ? '?refresh=1' : ''))
  state.seats = r.seats
  state.limits = r.limits || {}
  state.setup = r.setup || {}
}

export async function refreshPower() {
  try {
    state.power = await api.get('power')
  } catch {
    /* ignore */
  }
}

export async function updatePower(patch: Partial<{ mode: 'while_running' | 'always' | 'off'; keep_display: boolean; tray_on_close: boolean }>) {
  state.power = await api.post('power', patch)
  if (patch.mode !== undefined) state.settings['power.keep_awake'] = patch.mode
  if (patch.keep_display !== undefined) state.settings['power.keep_display'] = String(patch.keep_display)
  if (patch.tray_on_close !== undefined) state.settings['app.tray_on_close'] = String(patch.tray_on_close)
  return state.power
}

export async function refreshComputer() {
  try {
    state.computer = await api.get('computer/status')
  } catch {
    /* ignore */
  }
}

export async function toggleComputerPause(paused?: boolean) {
  state.computer = await api.post('computer/pause', paused === undefined ? {} : { paused })
  return state.computer
}

let updatePollTimer: number | null = null
export function stopUpdatePoll() {
  if (updatePollTimer !== null) {
    window.clearInterval(updatePollTimer)
    updatePollTimer = null
  }
}

export async function refreshUpdates() {
  try {
    state.updates = await api.get('updates')
    if (state.updates?.state === 'downloading' && updatePollTimer === null) {
      startUpdatePoll()
    } else if (state.updates?.state !== 'downloading') {
      stopUpdatePoll()
    }
  } catch {
    /* ignore */
  }
  return state.updates
}

function startUpdatePoll() {
  stopUpdatePoll()
  updatePollTimer = window.setInterval(async () => {
    try {
      const snap: UpdateSnapshot = await api.get('updates')
      state.updates = snap
      if (snap.state !== 'downloading') {
        stopUpdatePoll()
        if (snap.state === 'ready') {
          toast(`Keystone v${snap.latest?.version || ''} verified and ready to install`, 'success', { duration: 4000 })
        } else if (snap.state === 'error' && snap.error) {
          toast(snap.error, 'error')
        }
      }
    } catch {
      stopUpdatePoll()
    }
  }, 450)
}

export async function saveUpdateConfig(patch: Record<string, unknown>) {
  state.updates = await api.put('updates/config', patch)
  return state.updates
}

export async function checkForUpdates(silent = false) {
  try {
    const snap: UpdateSnapshot = await api.post('updates/check', {})
    state.updates = snap
    if (!silent) {
      if (!snap.config.configured) {
        toast('Configure your GitHub repository (owner/repo) first', 'info')
      } else if (snap.state === 'available' && snap.latest) {
        toast(`Keystone v${snap.latest.version} is available`, 'success', { duration: 3500 })
      } else if (snap.state === 'ready' && snap.latest) {
        toast(`Keystone v${snap.latest.version} is ready to install`, 'success', { duration: 3500 })
      } else if (snap.state === 'up_to_date') {
        toast(`Keystone v${snap.current_version} is up to date`, 'success', { duration: 2200 })
      }
    }
    return snap
  } catch (e: any) {
    await refreshUpdates()
    if (!silent) toast(e.message || 'Update check failed', 'error')
    return state.updates
  }
}

export async function downloadUpdate() {
  try {
    const snap: UpdateSnapshot = await api.post('updates/download', {})
    state.updates = snap
    if (snap.state === 'downloading') startUpdatePoll()
    return snap
  } catch (e: any) {
    await refreshUpdates()
    toast(e.message || 'Update download failed', 'error')
    return state.updates
  }
}

export async function applyUpdateNow() {
  try {
    const res = await api.post('updates/apply', {})
    toast(`Restarting Keystone to install v${res.version || state.updates?.latest?.version || ''}…`, 'success', { duration: 6000 })
    if (state.updates) state.updates = { ...state.updates, state: 'applying' }
    return res
  } catch (e: any) {
    toast(e.message || 'Could not apply update', 'error')
    return null
  }
}

export async function refreshPermissions() {
  try {
    const r = await api.get('permissions')
    state.permissions = { default_mode: normalizePermissionMode(r.default_mode), rules: r.rules || [] }
  } catch {
    /* ignore */
  }
  return state.permissions
}

export async function setDefaultPermissionMode(mode: PermissionMode) {
  const r = await api.put('permissions/default', { mode })
  state.permissions = { default_mode: normalizePermissionMode(r.default_mode), rules: r.rules || [] }
  return state.permissions
}

export async function addPermissionRule(kind: 'command' | 'tool', pattern: string, scope = 'global') {
  const r = await api.post('permissions/rules', { kind, pattern, scope })
  if (r.permissions) {
    state.permissions = { default_mode: normalizePermissionMode(r.permissions.default_mode), rules: r.permissions.rules || [] }
  }
  return r
}

export async function deletePermissionRule(id: string) {
  const r = await api.del(`permissions/rules/${id}`)
  state.permissions = { default_mode: normalizePermissionMode(r.default_mode), rules: r.rules || [] }
  return state.permissions
}

export async function resolveApproval(
  id: string,
  decision: { action: 'allow_once' | 'allow_prefix' | 'allow_thread' | 'deny' | 'cancel'; pattern?: string; scope?: string; reason?: string; answers?: any },
) {
  const r = await api.post(`approvals/${id}/resolve`, decision)
  state.approvals = state.approvals.filter((a) => a.id !== id)
  if (r.rule) {
    void refreshPermissions()
  }
  return r
}

export async function refreshSecurity() {
  try {
    state.security = await api.get('security/status')
  } catch {
    /* ignore */
  }
  return state.security
}

export function isProjectTrusted(projectId?: string | null): boolean {
  if (!projectId) return true
  const sec = state.security
  if (!sec || !sec.workspace_trust_enforced) return true
  const match = sec.projects.find((p) => p.id === projectId)
  return match ? match.trusted : true
}

export async function setWorkspaceTrust(projectId: string, trusted: boolean) {
  state.security = await api.post('security/trust', { project_id: projectId, trusted })
  return state.security
}

export async function setWorkspaceTrustEnforced(enforced: boolean) {
  await saveSettings({ 'security.workspace_trust': enforced })
  return refreshSecurity()
}

export async function runSecurityScan(projectId: string, mode: 'full' | 'secrets' | 'trust' | 'deps' = 'full', runExternal = true): Promise<SecurityScanReport> {
  return api.post<SecurityScanReport>('security/scan', { project_id: projectId, mode, run_external: runExternal })
}

export async function approveMcpPin(server: string, sha256?: string) {
  state.security = await api.post('security/mcp-pins/approve', sha256 ? { server, sha256 } : { server })
  return state.security
}

export async function removeMcpPin(server: string) {
  state.security = await api.del(`security/mcp-pins/${encodeURIComponent(server)}`)
  return state.security
}

export async function loadThreads() {
  const list: Thread[] = await api.get('threads')
  state.threads = list.filter((t) => !hiddenThreads.has(t.id))
}
/** Threads deleted with Undo still pending: gone from view, not yet from disk. */
export const hiddenThreads = new Set<string>()

export async function selectProject(id: string) {
  state.projectId = id
  localStorage.setItem('ks.project', id)
  if (!state.threads.length) {
    state.threadsLoading = true
    try {
      await loadThreads()
    } finally {
      state.threadsLoading = false
    }
  }
  const cur = currentThread.value
  if (cur && cur.project_id === id) {
    pushHistory()
    return
  }
  const last = localStorage.getItem('ks.thread.' + (id || '_free'))
  const match = last ? state.threads.find((t) => t.id === last && t.project_id === id) : null
  if (match) {
    state.threadId = match.id
    localStorage.setItem('ks.lastThread', match.id)
  } else {
    state.threadId = ''
    localStorage.removeItem('ks.lastThread')
  }
  updateLayoutPrefs({ lastProjectId: state.projectId, lastThreadId: state.threadId })
  pushHistory()
}

export function selectThread(id: string) {
  state.threadId = id
  if (id) {
    const t = state.threads.find((x) => x.id === id)
    if (t) {
      state.projectId = t.project_id || ''
      localStorage.setItem('ks.project', state.projectId)
      localStorage.setItem('ks.thread.' + (state.projectId || '_free'), id)
    }
    localStorage.setItem('ks.lastThread', id)
  } else {
    localStorage.removeItem('ks.lastThread')
  }
  updateLayoutPrefs({ lastProjectId: state.projectId, lastThreadId: state.threadId })
  pushHistory()
}

/** Start a fresh chat (defaults to unassigned / no workspace unless a projectId is given). */
export function startNewChat(projectId = '') {
  state.projectId = projectId
  state.threadId = ''
  localStorage.setItem('ks.project', projectId)
  localStorage.removeItem('ks.lastThread')
  updateLayoutPrefs({ lastProjectId: projectId, lastThreadId: '' })
  pushHistory()
}

export async function pinProject(id: string, pinned: boolean) {
  const updated: Project = await api.patch(`projects/${id}`, { pinned })
  const i = state.projects.findIndex((p) => p.id === id)
  if (i >= 0) state.projects[i] = updated
  state.projects.sort((a, b) => Number(!!b.pinned) - Number(!!a.pinned) || (b.opened_at || 0) - (a.opened_at || 0))
  return updated
}

export async function addProject(path: string) {
  const p: Project & { trusted?: boolean; trust_findings?: SecurityFinding[] } = await api.post('projects', { path })
  const i = state.projects.findIndex((x) => x.id === p.id)
  if (i >= 0) state.projects[i] = p
  else state.projects.unshift(p)
  state.projects.sort((a, b) => Number(!!b.pinned) - Number(!!a.pinned) || (b.opened_at || 0) - (a.opened_at || 0))
  void refreshSecurity()
  if (p.trusted === false) {
    const n = Array.isArray(p.trust_findings) ? p.trust_findings.length : 0
    toast(
      n > 0
        ? `Added ${p.name} as untrusted (${n} config/hook alert${n === 1 ? '' : 's'} found). Run /agent-trust-audit before trusting.`
        : `Added ${p.name} in untrusted mode — repo hooks & .mcp.json stay blocked until you trust it.`,
      'info',
      { duration: 4800 },
    )
  }
  // If user is on a blank new chat, assign this workspace cleanly without losing their draft!
  if (!state.threadId) {
    state.projectId = p.id
    localStorage.setItem('ks.project', p.id)
    pushHistory()
  } else {
    await selectProject(p.id)
  }
  return p
}

export async function createProject(opts: { parent: string; name: string; git_init: boolean; readme: boolean; gitignore: boolean }) {
  const p: Project = await api.post('projects/create', opts)
  const i = state.projects.findIndex((x) => x.id === p.id)
  if (i >= 0) state.projects[i] = p
  else state.projects.unshift(p)
  state.projects.sort((a, b) => Number(!!b.pinned) - Number(!!a.pinned) || (b.opened_at || 0) - (a.opened_at || 0))
  void refreshSecurity()
  if (!state.threadId) {
    state.projectId = p.id
    localStorage.setItem('ks.project', p.id)
    pushHistory()
  } else {
    await selectProject(p.id)
  }
  return p
}

export function patchThread(t: Thread) {
  const i = state.threads.findIndex((x) => x.id === t.id)
  if (i >= 0) state.threads[i] = t
  else state.threads.unshift(t)
}

export function go(view: View) {
  state.view = view
  location.hash = view === 'seats' ? `settings/${state.settingsTab}` : view
  updateLayoutPrefs({ lastView: view })
  pushHistory()
}

export function setSettingsTab(tab: SettingsTab) {
  state.settingsTab = tab
  sessionStorage.setItem('ks.settings.tab', tab)
  if (state.view === 'seats') {
    const nextHash = `#settings/${tab}`
    if (location.hash !== nextHash) history.replaceState(null, '', nextHash)
  }
}

export function openSettings(tab?: SettingsTab) {
  if (tab) {
    state.settingsTab = tab
    sessionStorage.setItem('ks.settings.tab', tab)
  }
  go('seats')
}

/** Show a project folder, or a file inside it, in the system file manager. */
export async function reveal(projectId: string, file = '') {
  try {
    await api.post('reveal', { project_id: projectId, file })
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
