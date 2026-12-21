<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { api, qs } from '../api'
import { go, project, selectProject, selectThread, state, usableSeats } from '../store'
import { refreshExtensions } from '../extensions'
import { ago } from '../format'
import { confirm, toast } from '../ui'
import Icon from './Icon.vue'
import Picker from './Picker.vue'
import Modal from './Modal.vue'
import Term from './Term.vue'

const props = defineProps<{
  section?: 'mcp' | 'assets' | 'automations'
  scopeProjectId?: string
}>()

const emit = defineEmits<{
  counts: [payload: { mcp: number; automationsActive: number; automationsTotal: number; assets: number }]
}>()

const showMcp = computed(() => !props.section || props.section === 'mcp')
const showAssets = computed(() => !props.section || props.section === 'assets')
const showAutomations = computed(() => !props.section || props.section === 'automations')

// ------------------------------------------------------------------ MCP Server Manager & Official Connectors
interface McpServer {
  id: string
  name: string
  command: string
  args: string[]
  env: Record<string, string>
  headers?: Record<string, string>
  url: string
  enabled: boolean
  official_id?: string
  publisher?: string
  docs_url?: string
  auth_kind?: string
  secret_key?: string
  secret_format?: string
  has_secret?: boolean
  bearer_token?: string
  clear_secret?: boolean
}
interface ExternalMcp {
  name: string
  source: string
  command: string
  url: string
}
interface OfficialMode {
  id: string
  label: string
  badge: string
  transport: 'stdio' | 'http'
  detail: string
}
interface OfficialConnector {
  id: 'outlook_mail' | 'outlook_calendar' | 'teams' | 'notion'
  name: string
  publisher: string
  official: boolean
  family: 'microsoft365' | 'notion'
  category: string
  description: string
  docs_url: string
  enabled: boolean
  mode: string
  server_name: string
  resolved_endpoint: string
  needs_tenant: boolean
  has_secret: boolean
  modes: OfficialMode[]
}
interface OfficialStatus {
  official_only: boolean
  connectors: OfficialConnector[]
  m365: {
    tenant_id: string
    has_bearer: boolean
    workiq_installed: boolean
    workiq_source: string
    workiq_path: string
    workiq_job?: { state: string; log: string; error: string } | null
  }
  notion: {
    has_token: boolean
    remote_url: string
  }
  clis: {
    claude: boolean
    codex: boolean
    antigravity: boolean
    gemini: boolean
    copilot: boolean
  }
}

const managedMcp = ref<McpServer[]>([])
const externalMcp = ref<ExternalMcp[]>([])
const official = ref<OfficialStatus | null>(null)
const officialBusy = ref('')
const syncingId = ref('')
const m365Form = reactive({ tenantId: '', bearer: '' })
const notionTokenInput = ref('')
const mcpFormOpen = ref(false)
const mcpDraft = reactive({ name: '', transport: 'stdio' as 'stdio' | 'http', command: '', argsText: '', url: '', bearer: '' })
const authModal = ref<{ id: string; title: string; target: string; sessionId: string; command: string; hint: string; exited: boolean } | null>(null)
let workiqPoll = 0

function connectorIcon(id: string): string {
  if (id === 'outlook_mail') return 'mail'
  if (id === 'outlook_calendar') return 'calendar'
  if (id === 'teams') return 'users'
  if (id === 'notion') return 'book'
  return 'plug'
}

function syncWorkiqPoll() {
  const running = official.value?.m365?.workiq_job?.state === 'running'
  if (running && !workiqPoll) {
    workiqPoll = window.setInterval(() => void loadMcp(), 1800)
  } else if (!running && workiqPoll) {
    window.clearInterval(workiqPoll)
    workiqPoll = 0
  }
}

function applyOfficial(off: OfficialStatus | null) {
  if (!off) return
  official.value = off
  if (m365Form.tenantId !== (off.m365?.tenant_id || '')) {
    m365Form.tenantId = off.m365?.tenant_id || ''
  }
  syncWorkiqPoll()
}

async function loadMcp() {
  try {
    const r = await api.get('mcp' + qs({ project: state.projectId || undefined }))
    managedMcp.value = r.managed || []
    externalMcp.value = r.external || []
    if (r.official) applyOfficial(r.official)
    emitCounts()
  } catch {
    /* ignore */
  }
}
async function persistMcp(list: McpServer[], msg = 'MCP servers saved') {
  try {
    const r = await api.put('mcp', { servers: list })
    managedMcp.value = r.managed || list
    if (r.official) applyOfficial(r.official)
    emitCounts()
    void refreshExtensions()
    toast(msg, 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function addMcp() {
  const name = mcpDraft.name.trim()
  if (!name) return
  if (mcpDraft.transport === 'stdio' && !mcpDraft.command.trim()) {
    toast('Enter a command for stdio MCP server', 'error')
    return
  }
  if (mcpDraft.transport === 'http' && !mcpDraft.url.trim()) {
    toast('Enter an HTTP URL for remote MCP server', 'error')
    return
  }
  const args = mcpDraft.argsText.trim() ? mcpDraft.argsText.trim().split(/\s+/) : []
  const next: McpServer[] = [
    ...managedMcp.value,
    {
      id: 'mcp_' + Date.now(),
      name,
      command: mcpDraft.transport === 'stdio' ? mcpDraft.command.trim() : '',
      args: mcpDraft.transport === 'stdio' ? args : [],
      env: {},
      url: mcpDraft.transport === 'http' ? mcpDraft.url.trim() : '',
      bearer_token: mcpDraft.transport === 'http' && mcpDraft.bearer.trim() ? mcpDraft.bearer.trim() : undefined,
      enabled: true,
    },
  ]
  await persistMcp(next, `Added MCP server "${name}"`)
  Object.assign(mcpDraft, { name: '', command: '', argsText: '', url: '', bearer: '' })
  mcpFormOpen.value = false
}
async function toggleMcp(s: McpServer, on: boolean) {
  const next = managedMcp.value.map((x) => (x.id === s.id ? { ...x, enabled: on } : x))
  await persistMcp(next, `${s.name} ${on ? 'enabled' : 'disabled'}`)
}
async function removeMcp(s: McpServer) {
  const next = managedMcp.value.filter((x) => x.id !== s.id)
  await persistMcp(next, `Removed ${s.name}`)
}

async function updateOfficial(payload: Record<string, any>, successMsg?: string) {
  officialBusy.value = payload.id || 'global'
  try {
    const r = await api.put('mcp/official', payload)
    if (r.official) applyOfficial(r.official)
    if (r.mcp) {
      managedMcp.value = r.mcp.managed || managedMcp.value
      externalMcp.value = r.mcp.external || externalMcp.value
    }
    emitCounts()
    void refreshExtensions()
    if (successMsg) toast(successMsg, 'success', { duration: 2000 })
  } catch (e: any) {
    toast(e.message || 'Could not update official connector', 'error')
  } finally {
    officialBusy.value = ''
  }
}

async function saveM365Tenant() {
  await updateOfficial({ tenant_id: m365Form.tenantId.trim() }, m365Form.tenantId.trim() ? 'Microsoft Entra Tenant ID saved' : 'Microsoft Entra Tenant ID cleared')
}

async function saveM365Bearer(clear = false) {
  if (!clear && !m365Form.bearer.trim()) return
  await updateOfficial(
    clear ? { clear_m365_bearer: true } : { m365_bearer: m365Form.bearer.trim() },
    clear ? 'Entra bearer token cleared' : 'Entra bearer token saved securely',
  )
  m365Form.bearer = ''
}

async function saveNotionToken(clear = false) {
  if (!clear && !notionTokenInput.value.trim()) return
  await updateOfficial(
    clear ? { clear_notion_token: true } : { notion_token: notionTokenInput.value.trim() },
    clear ? 'Notion token cleared' : 'Notion internal integration token saved securely',
  )
  notionTokenInput.value = ''
}

async function installWorkiq() {
  try {
    await api.post('mcp/official/workiq/install')
    toast('Installing official @microsoft/workiq and accepting EULA…', 'info', { duration: 3000 })
    await loadMcp()
  } catch (e: any) {
    toast(e.message || 'Could not install @microsoft/workiq', 'error')
  }
}

async function syncConnectorToClis(c: OfficialConnector, cli = 'all') {
  syncingId.value = c.id + ':' + cli
  try {
    const r = await api.post('mcp/official/sync', { id: c.id, cli })
    const res = r.results || {}
    const okNames = Object.entries(res)
      .filter(([, v]: any) => v?.ok)
      .map(([k]) => k)
    const failEntry = Object.entries(res).find(([, v]: any) => !v?.ok && !v?.skipped) as [string, any] | undefined
    if (okNames.length) {
      toast(`Synced ${c.name} (${r.server}) to ${okNames.join(', ')}`, 'success', { duration: 2400 })
      await loadMcp()
    } else if (failEntry) {
      toast(`${failEntry[0]}: ${failEntry[1]?.message || 'sync failed'}`, 'error')
    } else {
      toast('No installed CLIs to sync', 'info')
    }
  } catch (e: any) {
    toast(e.message || 'CLI sync failed', 'error')
  } finally {
    syncingId.value = ''
  }
}

async function startOfficialAuth(id: string, title: string, target: 'workiq' | 'claude' | 'codex' | 'antigravity' | 'gemini') {
  try {
    const r = await api.post('mcp/official/auth', { id, target, cols: 100, rows: 22 })
    const hint =
      target === 'workiq'
        ? 'Your browser opens to sign in with your Microsoft 365 Entra account. Complete sign-in there and wait for Work IQ to reply.'
        : target === 'antigravity'
          ? `Type /mcp inside Antigravity CLI and select Authenticate for ${title} to complete browser OAuth sign-in, then press Ctrl+D twice or close.`
          : target === 'gemini'
            ? `Type /mcp auth ${id === 'notion' ? 'notion' : 'microsoft_workiq'} inside Gemini to complete OAuth sign-in, then press Ctrl+C or close.`
            : `Your browser opens to complete official OAuth sign-in for ${title}. Close this window once authentication succeeds.`
    authModal.value = {
      id,
      title: `${title} · ${target === 'workiq' ? 'Microsoft Entra sign-in' : `${target} OAuth login`}`,
      target,
      sessionId: r.id,
      command: r.command,
      hint,
      exited: false,
    }
  } catch (e: any) {
    toast(e.message || 'Could not start sign-in terminal', 'error')
  }
}

async function closeAuthModal() {
  const cur = authModal.value
  authModal.value = null
  if (cur?.sessionId) {
    await api.del(`term/${cur.sessionId}`).catch(() => {})
  }
  await loadMcp()
}

function openExternalUrl(url: string) {
  if (!url) return
  void api.post('open', { url }).catch(() => window.open(url, '_blank', 'noopener'))
}

function modeOptions(c: OfficialConnector) {
  return c.modes.map((m) => ({
    value: m.id,
    label: m.label,
    hint: m.badge,
  }))
}

function activeModeObj(c: OfficialConnector): OfficialMode | undefined {
  return c.modes.find((m) => m.id === c.mode) || c.modes[0]
}

onBeforeUnmount(() => {
  if (workiqPoll) window.clearInterval(workiqPoll)
})

// ------------------------------------------------------------------ Custom Skills, Rules & Hooks Editor
interface CustomSkill {
  scope: string
  slug: string
  path: string
  content: string
}
interface ProjectRule {
  name: string
  path: string
  content: string
}
interface CustomHook {
  id: string
  scope: string
  event: string
  name: string
  command: string
  matcher: string
  timeout: number
  fail_closed: boolean
  enabled: boolean
  path: string
}

const assetProjectId = ref(props.scopeProjectId ?? state.projectId ?? '')
const customSkills = ref<CustomSkill[]>([])
const projectRules = ref<ProjectRule[]>([])
const customHooks = ref<CustomHook[]>([])
const editorTab = ref<'skill' | 'rule' | 'hook'>('skill')
const skillScope = ref('global')
const skillSlug = ref('')
const skillBody = ref('')
const ruleName = ref('')
const ruleBody = ref('')
const hookDraft = reactive({
  id: '',
  scope: 'global',
  event: 'beforeShellExecution',
  name: '',
  command: '',
  matcher: '',
  timeout: 10,
  fail_closed: false,
  enabled: true,
})
const savingAsset = ref(false)

const HOOK_EVENTS = [
  { value: 'beforeShellExecution', label: 'beforeShellExecution (gate shell commands)' },
  { value: 'preToolUse', label: 'preToolUse (before tool calls)' },
  { value: 'postEdit', label: 'postEdit (after file edits)' },
  { value: 'afterTurn', label: 'afterTurn (when agent finishes a turn)' },
]

const SKILL_TEMPLATE = `---\nname: my-skill\ndescription: Short description of when agents should use this workflow.\n---\n\n# My Skill\n\n1. Inspect the relevant files first.\n2. Apply the checklist cleanly.\n3. Verify with the narrowest test or check.\n`
const RULE_TEMPLATE = `---\npaths:\n  - "src/**/*.ts"\n---\n\n# Rule title\n\n- Keep conventions concise and verifiable.\n`

const projectOptions = computed(() => [
  { value: '', label: 'Global only', hint: 'All projects' },
  ...state.projects.map((p) => ({ value: p.id, label: p.name, hint: 'Project' })),
])
const skillScopeOptions = computed(() => [
  { value: 'global', label: 'Global (all projects)' },
  ...state.projects.map((p) => ({ value: p.id, label: `Project: ${p.name}` })),
])

async function loadAssets() {
  try {
    const r = await api.get('custom/assets' + qs({ project: assetProjectId.value || undefined }))
    customSkills.value = r.skills || []
    projectRules.value = r.rules || []
    customHooks.value = r.hooks || []
    emitCounts()
  } catch {
    /* ignore */
  }
}
function editSkill(s: CustomSkill) {
  editorTab.value = 'skill'
  skillScope.value = s.scope
  skillSlug.value = s.slug
  skillBody.value = s.content
}
function newSkill() {
  editorTab.value = 'skill'
  skillScope.value = assetProjectId.value || 'global'
  skillSlug.value = ''
  skillBody.value = SKILL_TEMPLATE
}
function editRule(r: ProjectRule) {
  editorTab.value = 'rule'
  ruleName.value = r.name
  ruleBody.value = r.content
}
function newRule() {
  editorTab.value = 'rule'
  ruleName.value = ''
  ruleBody.value = RULE_TEMPLATE
}
async function saveSkill() {
  if (!skillSlug.value.trim() || !skillBody.value.trim()) return
  savingAsset.value = true
  try {
    await api.put('custom/skills', { scope: skillScope.value, slug: skillSlug.value.trim(), content: skillBody.value })
    toast(`Saved skill "${skillSlug.value.trim()}"`, 'success')
    await loadAssets()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    savingAsset.value = false
  }
}
async function deleteSkill(s: CustomSkill) {
  const ok = await confirm({ title: `Delete skill "${s.slug}"?`, body: `Removes ${s.path}.`, confirmLabel: 'Delete', danger: true })
  if (!ok) return
  try {
    await api.del('custom/skills' + qs({ scope: s.scope, slug: s.slug }))
    toast(`Deleted skill "${s.slug}"`, 'success')
    await loadAssets()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function saveRule() {
  if (!assetProjectId.value || !ruleName.value.trim() || !ruleBody.value.trim()) return
  savingAsset.value = true
  try {
    await api.put('custom/rules', { project_id: assetProjectId.value, name: ruleName.value.trim(), content: ruleBody.value })
    toast(`Saved rule "${ruleName.value.trim()}.md"`, 'success')
    await loadAssets()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    savingAsset.value = false
  }
}
async function deleteRule(r: ProjectRule) {
  if (!assetProjectId.value) return
  const ok = await confirm({ title: `Delete rule "${r.name}.md"?`, body: `Removes ${r.path}.`, confirmLabel: 'Delete', danger: true })
  if (!ok) return
  try {
    await api.del('custom/rules' + qs({ project: assetProjectId.value, name: r.name }))
    toast(`Deleted rule "${r.name}.md"`, 'success')
    await loadAssets()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
function newHook() {
  editorTab.value = 'hook'
  Object.assign(hookDraft, {
    id: '',
    scope: assetProjectId.value || 'global',
    event: 'beforeShellExecution',
    name: '',
    command: '',
    matcher: '',
    timeout: 10,
    fail_closed: false,
    enabled: true,
  })
}
function editHook(h: CustomHook) {
  editorTab.value = 'hook'
  Object.assign(hookDraft, {
    id: h.id,
    scope: h.scope || 'global',
    event: h.event,
    name: h.name,
    command: h.command,
    matcher: h.matcher || '',
    timeout: h.timeout || 10,
    fail_closed: !!h.fail_closed,
    enabled: h.enabled !== false,
  })
}
async function saveHook() {
  if (!hookDraft.command.trim()) return
  savingAsset.value = true
  try {
    await api.put('custom/hooks', {
      id: hookDraft.id || undefined,
      scope: hookDraft.scope,
      event: hookDraft.event,
      name: hookDraft.name.trim(),
      command: hookDraft.command.trim(),
      matcher: hookDraft.matcher.trim(),
      timeout: Number(hookDraft.timeout) || 10,
      fail_closed: hookDraft.fail_closed,
      enabled: hookDraft.enabled,
    })
    toast(`Saved hook "${hookDraft.name.trim() || hookDraft.event}"`, 'success')
    await loadAssets()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    savingAsset.value = false
  }
}
async function toggleHook(h: CustomHook, enabled: boolean) {
  try {
    await api.put('custom/hooks', { ...h, enabled })
    await loadAssets()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function deleteHook(h: CustomHook) {
  const ok = await confirm({ title: `Delete hook "${h.name}"?`, body: `Removes this hook from ${h.path}.`, confirmLabel: 'Delete', danger: true })
  if (!ok) return
  try {
    await api.del('custom/hooks' + qs({ scope: h.scope || 'global', id: h.id }))
    toast(`Deleted hook "${h.name}"`, 'success')
    await loadAssets()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

// ------------------------------------------------------------------ Scheduled Automations
interface Automation {
  id: string
  project_id: string
  name: string
  prompt: string
  seat: string
  model: string
  mode: string
  interval_mins: number
  enabled: boolean
  last_run_at: number
  next_run_at: number
  last_thread_id: string
  last_status: string
}

const automations = ref<Automation[]>([])
const autoFormOpen = ref(false)
const autoRunning = ref('')
const autoDraft = reactive({
  project_id: state.projectId || state.projects[0]?.id || '',
  name: '',
  prompt: '',
  seat: usableSeats.value[0]?.id || 'claude',
  mode: 'plan',
  interval_mins: 60,
})

const INTERVALS = [
  { value: '5', label: 'Every 5 min' },
  { value: '15', label: 'Every 15 min' },
  { value: '30', label: 'Every 30 min' },
  { value: '60', label: 'Every hour' },
  { value: '360', label: 'Every 6 hours' },
  { value: '1440', label: 'Daily' },
  { value: '10080', label: 'Weekly' },
]

function intervalLabel(mins: number) {
  if (mins >= 10080 && mins % 10080 === 0) return mins === 10080 ? 'Weekly' : `Every ${mins / 10080}w`
  if (mins >= 1440) return `Every ${Math.round(mins / 1440)}d`
  if (mins >= 60) return `Every ${Math.round(mins / 60)}h`
  return `Every ${mins}m`
}
function projectName(pid: string) {
  return state.projects.find((p) => p.id === pid)?.name || pid
}

async function loadAutomations() {
  try {
    const r = await api.get('automations')
    automations.value = r.items || []
    emitCounts()
  } catch {
    /* ignore */
  }
}
async function createAutomation() {
  if (!autoDraft.project_id || !autoDraft.name.trim() || !autoDraft.prompt.trim()) return
  try {
    await api.post('automations', {
      project_id: autoDraft.project_id,
      name: autoDraft.name.trim(),
      prompt: autoDraft.prompt.trim(),
      seat: autoDraft.seat,
      model: 'auto',
      mode: autoDraft.mode,
      interval_mins: Number(autoDraft.interval_mins) || 60,
      enabled: true,
    })
    Object.assign(autoDraft, { name: '', prompt: '' })
    autoFormOpen.value = false
    toast('Automation scheduled', 'success')
    await loadAutomations()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function toggleAutomation(a: Automation, enabled: boolean) {
  try {
    await api.put(`automations/${a.id}`, { ...a, enabled })
    await loadAutomations()
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function runAutomationNow(a: Automation) {
  autoRunning.value = a.id
  try {
    const r = await api.post(`automations/${a.id}/run`)
    toast(`Started "${a.name}"`, 'success', {
      action: r.thread?.id
        ? {
            label: 'Open thread',
            run: () => openAutoThread(a.project_id, r.thread.id),
          }
        : undefined,
    })
    await loadAutomations()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    autoRunning.value = ''
  }
}
async function deleteAutomation(a: Automation) {
  const ok = await confirm({ title: `Delete automation "${a.name}"?`, body: 'Existing threads it created will stay.', confirmLabel: 'Delete', danger: true })
  if (!ok) return
  try {
    await api.del(`automations/${a.id}`)
    await loadAutomations()
    toast('Automation deleted', 'success')
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function openAutoThread(pid: string, tid: string) {
  if (pid && pid !== state.projectId) await selectProject(pid)
  go('workspace')
  selectThread(tid)
}

function emitCounts() {
  emit('counts', {
    mcp: managedMcp.value.filter((x) => x.enabled).length + externalMcp.value.length,
    automationsActive: automations.value.filter((x) => x.enabled).length,
    automationsTotal: automations.value.length,
    assets: customSkills.value.length + projectRules.value.length + customHooks.value.length,
  })
}

watch(
  () => props.scopeProjectId,
  (id) => {
    if (id !== undefined) assetProjectId.value = id
  },
)
watch(assetProjectId, () => {
  if (showAssets.value) loadAssets()
})
watch(
  () => state.projectId,
  (id) => {
    if (id && !assetProjectId.value && props.scopeProjectId === undefined) assetProjectId.value = id
    if (id && !autoDraft.project_id) autoDraft.project_id = id
    if (showMcp.value) loadMcp()
  },
)
onMounted(() => {
  if (project.value) {
    if (props.scopeProjectId === undefined) assetProjectId.value = project.value.id
    autoDraft.project_id = project.value.id
  }
  if (showMcp.value) loadMcp()
  if (showAssets.value) loadAssets()
  if (showAutomations.value) loadAutomations()
})

defineExpose({
  openNewMcp: () => {
    mcpFormOpen.value = true
  },
  openNewAutomation: () => {
    autoFormOpen.value = true
  },
})
</script>

<template>
  <!-- Strictly Official MCP Connectors (Microsoft 365 & Notion) -->
  <section v-if="showMcp && official" class="wp-group">
    <div class="wp-head">
      <div>
        <div class="wp-row-title">
          <h3>Official MCP connectors</h3>
          <span class="chip good"><Icon name="verified" :size="11" /> Official Only · First-Party</span>
        </div>
        <p class="small muted">
          Verified first-party MCP servers published directly by <strong>Microsoft</strong> (Outlook Email, Outlook Calendar, Teams) and <strong>Notion</strong>. Zero third-party wrappers. Automatically attached across Claude Code, Codex CLI, Copilot CLI, and Gemini CLI.
        </p>
      </div>
    </div>

    <!-- Shared Microsoft 365 Work IQ & Entra ID bar -->
    <div class="panel off-m365-bar">
      <div class="off-m365-top">
        <div class="wp-row-main">
          <div class="wp-row-title">
            <strong>Microsoft 365 Work IQ &amp; Entra ID</strong>
            <span class="chip" :class="official.m365.workiq_installed ? 'good' : ''">
              {{ official.m365.workiq_installed ? `Work IQ installed (${official.m365.workiq_source})` : 'Work IQ via npx' }}
            </span>
            <span v-if="official.m365.has_bearer" class="chip good"><Icon name="key" :size="11" /> Entra bearer saved</span>
          </div>
          <p class="small muted">
            Microsoft recommends official <span class="mono">@microsoft/workiq</span> for Mail, Calendar, and Teams (interactive Entra sign-in). Enter a Tenant ID below only if targeting a specific Entra tenant or dedicated Agent 365 endpoints.
          </p>
        </div>
        <div class="wp-row-ctrl off-actions-wrap">
          <button
            v-if="!official.m365.workiq_installed"
            type="button"
            class="btn sm primary"
            :disabled="official.m365.workiq_job?.state === 'running'"
            @click="installWorkiq"
          >
            <span v-if="official.m365.workiq_job?.state === 'running'" class="spin sm"></span>
            <Icon v-else name="download" :size="12" />
            {{ official.m365.workiq_job?.state === 'running' ? 'Installing…' : 'Install Work IQ + EULA' }}
          </button>
          <button type="button" class="btn sm" @click="startOfficialAuth('outlook_mail', 'Microsoft 365 Work IQ', 'workiq')">
            <Icon name="key" :size="12" /> Sign in with Microsoft
          </button>
        </div>
      </div>
      <p v-if="official.m365.workiq_job?.state === 'failed' && official.m365.workiq_job.error" class="small off-err">
        <Icon name="warn" :size="12" /> {{ official.m365.workiq_job.error }}
      </p>
      <div class="row-grid">
        <div>
          <label class="lbl" for="m365-tenant">Microsoft Entra Tenant ID (optional for Work IQ, required for Agent 365)</label>
          <div class="off-inline">
            <input
              id="m365-tenant"
              v-model="m365Form.tenantId"
              class="field mono grow"
              placeholder="contoso.onmicrosoft.com or tenant GUID"
              @keydown.enter="saveM365Tenant"
            />
            <button type="button" class="btn sm" :disabled="officialBusy === 'global'" @click="saveM365Tenant">Save</button>
          </div>
        </div>
        <div>
          <label class="lbl" for="m365-bearer">Entra Bearer Token (optional · Agent 365 / Work IQ HTTP)</label>
          <div class="off-inline">
            <input
              id="m365-bearer"
              v-model="m365Form.bearer"
              type="password"
              autocomplete="off"
              class="field mono grow"
              :placeholder="official.m365.has_bearer ? 'Replace saved bearer token…' : 'Optional OAuth bearer token'"
              @keydown.enter="saveM365Bearer(false)"
            />
            <button type="button" class="btn sm" :disabled="!m365Form.bearer.trim() || officialBusy === 'global'" @click="saveM365Bearer(false)">Save</button>
            <button v-if="official.m365.has_bearer" type="button" class="btn sm quiet" @click="saveM365Bearer(true)">Clear</button>
          </div>
        </div>
      </div>
    </div>

    <!-- 4 Official Connector Cards: Outlook Email, Outlook Calendar, Microsoft Teams, Notion -->
    <div class="off-grid">
      <article v-for="c in official.connectors" :key="c.id" class="panel off-card" :class="{ on: c.enabled }">
        <div class="off-card-top">
          <div class="off-card-title">
            <span class="off-icon" :class="{ on: c.enabled }">
              <Icon :name="connectorIcon(c.id)" :size="15" />
            </span>
            <div class="off-card-meta">
              <div class="wp-row-title">
                <strong>{{ c.name }}</strong>
                <span class="chip good"><Icon name="verified" :size="10" /> {{ c.publisher }} · Official</span>
              </div>
              <span class="small faint">{{ c.category }}</span>
            </div>
          </div>
          <input
            class="switch"
            type="checkbox"
            role="switch"
            :aria-label="'Enable official ' + c.name + ' MCP'"
            :disabled="officialBusy === c.id"
            :checked="c.enabled"
            @change="updateOfficial({ id: c.id, enabled: ($event.target as HTMLInputElement).checked }, `${c.name} ${($event.target as HTMLInputElement).checked ? 'enabled' : 'disabled'}`)"
          />
        </div>

        <p class="small muted off-desc">{{ c.description }}</p>

        <div class="off-mode-row">
          <label class="lbl">Official transport</label>
          <Picker
            :model-value="c.mode"
            :label="c.name + ' transport'"
            :heading="'Official ' + c.name + ' endpoints'"
            :options="modeOptions(c)"
            style="width: 100%"
            @update:model-value="updateOfficial({ id: c.id, mode: $event }, `${c.name} transport updated`)"
          />
          <p v-if="activeModeObj(c)" class="small faint">{{ activeModeObj(c)!.detail }}</p>
        </div>

        <!-- Notion optional local integration token -->
        <div v-if="c.id === 'notion' && c.mode === 'local_token'" class="off-token-row">
          <label class="lbl" for="notion-tok">Notion Internal Integration Token</label>
          <div class="off-inline">
            <input
              id="notion-tok"
              v-model="notionTokenInput"
              type="password"
              autocomplete="off"
              class="field mono grow"
              :placeholder="official.notion.has_token ? 'Replace saved ntn_… token' : 'Paste ntn_… from notion.so/profile/integrations'"
              @keydown.enter="saveNotionToken(false)"
            />
            <button type="button" class="btn sm primary" :disabled="!notionTokenInput.trim()" @click="saveNotionToken(false)">Save</button>
            <button v-if="official.notion.has_token" type="button" class="btn sm quiet" @click="saveNotionToken(true)">Clear</button>
          </div>
        </div>

        <div v-if="c.needs_tenant" class="small off-warn">
          <Icon name="warn" :size="12" /> Enter your Microsoft Entra Tenant ID above to activate this Agent 365 endpoint.
        </div>

        <div class="off-endpoint mono small truncate" v-tip="c.resolved_endpoint">
          {{ c.resolved_endpoint }}
        </div>

        <div class="off-card-foot">
          <template v-if="c.enabled">
            <template v-if="c.mode === 'workiq_cli'">
              <button type="button" class="btn sm primary" @click="startOfficialAuth(c.id, c.name, 'workiq')">
                <Icon name="key" :size="12" /> Sign in
              </button>
              <button type="button" class="btn sm" :disabled="syncingId === c.id + ':all'" @click="syncConnectorToClis(c, 'all')">
                <Icon name="refresh" :size="12" /> Sync CLIs
              </button>
            </template>
            <template v-else-if="c.mode !== 'local_token'">
              <button v-if="official.clis.claude" type="button" class="btn sm primary" @click="startOfficialAuth(c.id, c.name, 'claude')">
                <Icon name="key" :size="12" /> Claude OAuth
              </button>
              <button v-if="official.clis.codex" type="button" class="btn sm" @click="startOfficialAuth(c.id, c.name, 'codex')">
                <Icon name="key" :size="12" /> Codex OAuth
              </button>
              <button v-if="official.clis.antigravity" type="button" class="btn sm" @click="startOfficialAuth(c.id, c.name, 'antigravity')">
                <Icon name="key" :size="12" /> Antigravity OAuth
              </button>
              <button v-if="official.clis.gemini" type="button" class="btn sm quiet" :disabled="syncingId === c.id + ':gemini'" @click="syncConnectorToClis(c, 'gemini')">
                Sync Gemini
              </button>
            </template>
            <template v-else>
              <button type="button" class="btn sm" :disabled="syncingId === c.id + ':all'" @click="syncConnectorToClis(c, 'all')">
                <Icon name="refresh" :size="12" /> Sync CLIs
              </button>
            </template>
          </template>
          <span class="grow"></span>
          <button type="button" class="btn sm quiet" @click="openExternalUrl(c.docs_url)">
            <Icon name="external" :size="12" /> Official docs
          </button>
        </div>
      </article>
    </div>

    <!-- Interactive OAuth / Entra sign-in terminal modal -->
    <Modal v-if="authModal" :title="authModal.title" :width="680" @close="closeAuthModal">
      <div class="off-auth-modal">
        <p class="small muted">{{ authModal.hint }}</p>
        <p class="small faint mono truncate">{{ authModal.command }}</p>
        <div class="off-term-wrap">
          <Term :session="authModal.sessionId" @exit="authModal && (authModal.exited = true)" />
        </div>
        <div class="row-end">
          <span v-if="authModal.exited" class="chip good">Process finished</span>
          <span class="grow"></span>
          <button type="button" class="btn sm primary" @click="closeAuthModal">Done</button>
        </div>
      </div>
    </Modal>
  </section>

  <!-- MCP Server Manager -->
  <section v-if="showMcp" class="wp-group">
    <div class="wp-head">
      <div>
        <h3>All MCP servers</h3>
        <p class="small muted">
          Attach stdio or HTTP servers across Claude Code, Codex CLI, Antigravity CLI, Copilot CLI, and Gemini CLI (skipped in Claude Lean mode). Servers in <span class="mono">.mcp.json</span>, <span class="mono">~/.claude.json</span>, <span class="mono">~/.codex/config.toml</span>, <span class="mono">~/.gemini/config/mcp_config.json</span>, and <span class="mono">~/.gemini/settings.json</span> appear automatically.
        </p>
      </div>
      <button type="button" class="btn sm primary" @click="mcpFormOpen = !mcpFormOpen">
        <Icon :name="mcpFormOpen ? 'x' : 'plus'" :size="13" /> {{ mcpFormOpen ? 'Cancel' : 'Add server' }}
      </button>
    </div>

    <div v-if="mcpFormOpen" class="panel wp-form">
      <div class="row-grid">
        <div>
          <label class="lbl" for="mcp-name">Server name</label>
          <input id="mcp-name" v-model="mcpDraft.name" class="field wide" placeholder="linear, postgres, github" />
        </div>
        <div>
          <label class="lbl" for="mcp-transport">Transport</label>
          <select id="mcp-transport" v-model="mcpDraft.transport" class="field wide">
            <option value="stdio">Local command (stdio)</option>
            <option value="http">Remote URL (HTTP)</option>
          </select>
        </div>
      </div>
      <div v-if="mcpDraft.transport === 'stdio'" class="row-grid">
        <div>
          <label class="lbl" for="mcp-cmd">Command</label>
          <input id="mcp-cmd" v-model="mcpDraft.command" class="field mono wide" placeholder="npx, uvx, node" />
        </div>
        <div>
          <label class="lbl" for="mcp-args">Arguments</label>
          <input id="mcp-args" v-model="mcpDraft.argsText" class="field mono wide" placeholder="-y @modelcontextprotocol/server-github" />
        </div>
      </div>
      <div v-else class="row-grid">
        <div>
          <label class="lbl" for="mcp-url">Server URL</label>
          <input id="mcp-url" v-model="mcpDraft.url" class="field mono wide" placeholder="https://mcp.example.com/mcp" />
        </div>
        <div>
          <label class="lbl" for="mcp-bearer">Bearer token (optional · stored privately)</label>
          <input id="mcp-bearer" v-model="mcpDraft.bearer" type="password" autocomplete="off" class="field mono wide" placeholder="Optional Authorization bearer token" />
        </div>
      </div>
      <div class="row-end">
        <button type="button" class="btn sm quiet" @click="mcpFormOpen = false">Cancel</button>
        <button type="button" class="btn sm primary" :disabled="!mcpDraft.name.trim()" @click="addMcp">Save server</button>
      </div>
    </div>

    <div class="panel wp-list">
      <div v-if="!managedMcp.length && !externalMcp.length" class="wp-empty small muted">
        <Icon name="plug" :size="16" />
        <span>No MCP servers configured yet. Enable an Official connector above, add a custom server, or declare servers in <span class="mono">.mcp.json</span>.</span>
      </div>
      <div v-for="s in managedMcp" :key="s.id" class="wp-row">
        <div class="wp-row-main">
          <div class="wp-row-title">
            <strong class="mono">{{ s.name }}</strong>
            <span v-if="s.official_id" class="chip good"><Icon name="verified" :size="10" /> {{ s.publisher || 'Official' }} · Official</span>
            <span v-else class="chip">Managed</span>
            <span v-if="s.has_secret" class="chip"><Icon name="key" :size="10" /> Token saved</span>
          </div>
          <span class="small muted mono truncate">{{ s.url || [s.command, ...s.args].join(' ') }}</span>
        </div>
        <div class="wp-row-ctrl">
          <input
            class="switch"
            type="checkbox"
            role="switch"
            :aria-label="'Enable ' + s.name"
            :checked="s.enabled"
            @change="toggleMcp(s, ($event.target as HTMLInputElement).checked)"
          />
          <button type="button" v-tip="'Remove server'" class="icon-btn" aria-label="Remove MCP server" @click="removeMcp(s)">
            <Icon name="trash" :size="14" />
          </button>
        </div>
      </div>
      <div v-for="e in externalMcp" :key="e.source + ':' + e.name" class="wp-row">
        <div class="wp-row-main">
          <div class="wp-row-title">
            <strong class="mono">{{ e.name }}</strong>
            <span class="chip">{{ e.source }}</span>
          </div>
          <span class="small muted mono truncate">{{ e.url || e.command }}</span>
        </div>
        <div class="wp-row-ctrl">
          <span class="small faint">Read-only</span>
        </div>
      </div>
    </div>
  </section>

  <!-- Custom Skills, Rules & Hooks Editor -->
  <section v-if="showAssets" class="wp-group">
    <div class="wp-head">
      <div>
        <h3>Custom skills, project rules &amp; lifecycle hooks</h3>
        <p class="small muted">
          Author global or project <span class="mono">.agents/skills/</span> (live as <span class="mono">/slug</span>), <span class="mono">.claude/rules/</span> path rules, and executable <span class="mono">.keystone/hooks.json</span> hooks.
        </p>
      </div>
      <Picker
        v-if="state.projects.length && scopeProjectId === undefined"
        v-model="assetProjectId"
        label="Project for custom skills, rules and hooks"
        heading="Project"
        :options="projectOptions"
        style="min-width: 180px"
      />
    </div>

    <div class="wp-split">
      <div class="panel wp-pane">
        <div class="wp-pane-head">
          <h4>Saved items</h4>
          <div class="row-end">
            <button type="button" class="btn sm" @click="newSkill"><Icon name="plus" :size="12" /> Skill</button>
            <button v-if="assetProjectId" type="button" class="btn sm" @click="newRule"><Icon name="plus" :size="12" /> Rule</button>
            <button type="button" class="btn sm" @click="newHook"><Icon name="plus" :size="12" /> Hook</button>
          </div>
        </div>

        <div v-if="!customSkills.length && !projectRules.length && !customHooks.length" class="wp-empty small muted">
          <span>No custom skills, rules, or hooks yet. Create one here or run <span class="mono">/create-skill</span>, <span class="mono">/create-rule</span>, or <span class="mono">/create-hook</span>.</span>
        </div>

        <div v-else class="wp-sublist">
          <div v-for="s in customSkills" :key="s.scope + ':' + s.slug" class="wp-subrow">
            <div class="wp-row-main">
              <div class="wp-row-title">
                <strong class="mono">/{{ s.slug }}</strong>
                <span class="chip" :class="s.scope === 'global' ? 'accent' : 'good'">{{ s.scope === 'global' ? 'Global' : 'Repo' }}</span>
              </div>
              <span class="small faint mono truncate">{{ s.path }}</span>
            </div>
            <div class="wp-row-ctrl">
              <button type="button" class="btn sm quiet" @click="editSkill(s)">Edit</button>
              <button type="button" class="icon-btn" aria-label="Delete skill" @click="deleteSkill(s)"><Icon name="trash" :size="14" /></button>
            </div>
          </div>

          <div v-for="r in projectRules" :key="r.name" class="wp-subrow">
            <div class="wp-row-main">
              <div class="wp-row-title">
                <strong class="mono">{{ r.name }}.md</strong>
                <span class="chip">Path rule</span>
              </div>
              <span class="small faint mono truncate">{{ r.path }}</span>
            </div>
            <div class="wp-row-ctrl">
              <button type="button" class="btn sm quiet" @click="editRule(r)">Edit</button>
              <button type="button" class="icon-btn" aria-label="Delete rule" @click="deleteRule(r)"><Icon name="trash" :size="14" /></button>
            </div>
          </div>

          <div v-for="h in customHooks" :key="h.scope + ':' + h.id" class="wp-subrow">
            <div class="wp-row-main">
              <div class="wp-row-title">
                <strong>{{ h.name }}</strong>
                <span class="chip accent mono">{{ h.event }}</span>
                <span v-if="h.matcher" class="chip mono">{{ h.matcher }}</span>
                <span class="chip">{{ h.scope === 'global' ? 'Global' : 'Repo' }}</span>
              </div>
              <span class="small faint mono truncate">{{ h.command }}</span>
            </div>
            <div class="wp-row-ctrl">
              <input
                class="switch"
                type="checkbox"
                role="switch"
                :aria-label="'Enable hook ' + h.name"
                :checked="h.enabled"
                @change="toggleHook(h, ($event.target as HTMLInputElement).checked)"
              />
              <button type="button" class="btn sm quiet" @click="editHook(h)">Edit</button>
              <button type="button" class="icon-btn" aria-label="Delete hook" @click="deleteHook(h)"><Icon name="trash" :size="14" /></button>
            </div>
          </div>
        </div>
      </div>

      <div class="panel wp-pane">
        <div class="wp-pane-head">
          <h4>
            {{
              editorTab === 'skill'
                ? 'Skill editor (SKILL.md)'
                : editorTab === 'rule'
                  ? 'Rule editor (.claude/rules/*.md)'
                  : 'Hook editor (.keystone/hooks.json)'
            }}
          </h4>
          <div class="seg" role="group" aria-label="Editor kind">
            <button type="button" :aria-pressed="editorTab === 'skill'" @click="editorTab = 'skill'">Skill</button>
            <button v-if="assetProjectId" type="button" :aria-pressed="editorTab === 'rule'" @click="editorTab = 'rule'">Rule</button>
            <button type="button" :aria-pressed="editorTab === 'hook'" @click="editorTab = 'hook'">Hook</button>
          </div>
        </div>

        <div class="wp-editor">
          <template v-if="editorTab === 'skill'">
            <div class="row-grid">
              <div>
                <label class="lbl" for="sk-slug">Skill slug</label>
                <input id="sk-slug" v-model="skillSlug" class="field mono wide" placeholder="api-audit" />
              </div>
              <div>
                <label class="lbl">Scope</label>
                <Picker v-model="skillScope" label="Skill scope" heading="Save skill to" :options="skillScopeOptions" style="width: 100%" />
              </div>
            </div>
            <div>
              <label class="lbl" for="sk-body">SKILL.md content</label>
              <textarea id="sk-body" v-model="skillBody" class="field mono ed-area wide" rows="8" placeholder="Write SKILL.md markdown with YAML frontmatter…"></textarea>
            </div>
            <div class="row-end">
              <button type="button" class="btn sm primary" :disabled="!skillSlug.trim() || !skillBody.trim() || savingAsset" @click="saveSkill">Save skill</button>
            </div>
          </template>

          <template v-else-if="editorTab === 'rule'">
            <div>
              <label class="lbl" for="rl-name">Rule filename</label>
              <input id="rl-name" v-model="ruleName" class="field mono wide" placeholder="rule-name (saved as .claude/rules/<name>.md)" />
            </div>
            <div>
              <label class="lbl" for="rl-body">Rule content</label>
              <textarea id="rl-body" v-model="ruleBody" class="field mono ed-area wide" rows="8" placeholder="Write path-scoped markdown rule…"></textarea>
            </div>
            <div class="row-end">
              <button type="button" class="btn sm primary" :disabled="!assetProjectId || !ruleName.trim() || !ruleBody.trim() || savingAsset" @click="saveRule">Save rule</button>
            </div>
          </template>

          <template v-else>
            <div class="row-grid">
              <div>
                <label class="lbl" for="hk-name">Hook name</label>
                <input id="hk-name" v-model="hookDraft.name" class="field wide" placeholder="Guard production deploys" />
              </div>
              <div>
                <label class="lbl">Scope</label>
                <Picker v-model="hookDraft.scope" label="Hook scope" heading="Save hook to" :options="skillScopeOptions" style="width: 100%" />
              </div>
            </div>
            <div class="row-grid">
              <div>
                <label class="lbl" for="hk-ev">Lifecycle event</label>
                <select id="hk-ev" v-model="hookDraft.event" class="field wide">
                  <option v-for="ev in HOOK_EVENTS" :key="ev.value" :value="ev.value">{{ ev.label }}</option>
                </select>
              </div>
              <div>
                <label class="lbl" for="hk-match">Matcher regex (optional)</label>
                <input id="hk-match" v-model="hookDraft.matcher" class="field mono wide" placeholder="curl|wget or \.prisma$" />
              </div>
            </div>
            <div>
              <label class="lbl" for="hk-cmd">Command (receives event JSON on stdin · exit 2 blocks)</label>
              <input id="hk-cmd" v-model="hookDraft.command" class="field mono wide" placeholder="node .keystone/hooks/check.mjs" />
            </div>
            <div class="row-grid">
              <div>
                <label class="lbl" for="hk-to">Timeout (seconds)</label>
                <input id="hk-to" v-model.number="hookDraft.timeout" type="number" min="1" max="60" class="field num wide" />
              </div>
              <label class="hk-toggle">
                <input v-model="hookDraft.fail_closed" class="switch" type="checkbox" role="switch" />
                <span class="small">Fail closed (block on error/timeout)</span>
              </label>
            </div>
            <div class="row-end">
              <button type="button" class="btn sm primary" :disabled="!hookDraft.command.trim() || savingAsset" @click="saveHook">Save hook</button>
            </div>
          </template>
        </div>
      </div>
    </div>
  </section>

  <!-- Scheduled Automations -->
  <section v-if="showAutomations" class="wp-group">
    <div class="wp-head">
      <div>
        <h3>Scheduled tasks</h3>
        <p class="small muted">
          Each run executes in the background while Keystone is open and creates a reviewable thread in Workspace.
        </p>
      </div>
      <button type="button" class="btn sm primary" :disabled="!state.projects.length" @click="autoFormOpen = !autoFormOpen">
        <Icon :name="autoFormOpen ? 'x' : 'plus'" :size="13" /> {{ autoFormOpen ? 'Cancel' : 'New automation' }}
      </button>
    </div>

    <div v-if="autoFormOpen" class="panel wp-form">
      <div class="row-grid">
        <div>
          <label class="lbl" for="auto-name">Name</label>
          <input id="auto-name" v-model="autoDraft.name" class="field wide" placeholder="Daily lint & test audit" />
        </div>
        <div>
          <label class="lbl" for="auto-proj">Project</label>
          <select id="auto-proj" v-model="autoDraft.project_id" class="field wide">
            <option v-for="p in state.projects" :key="p.id" :value="p.id">{{ p.name }}</option>
          </select>
        </div>
      </div>
      <div class="row-grid3">
        <div>
          <label class="lbl" for="auto-seat">Agent seat</label>
          <select id="auto-seat" v-model="autoDraft.seat" class="field wide">
            <option v-for="s in usableSeats" :key="s.id" :value="s.id">{{ s.name }}</option>
          </select>
        </div>
        <div>
          <label class="lbl" for="auto-mode">Permissions</label>
          <select id="auto-mode" v-model="autoDraft.mode" class="field wide">
            <option value="plan">Read-only (Plan)</option>
            <option value="edit">Can edit files</option>
          </select>
        </div>
        <div>
          <label class="lbl" for="auto-iv">Interval</label>
          <select id="auto-iv" v-model="autoDraft.interval_mins" class="field wide">
            <option v-for="iv in INTERVALS" :key="iv.value" :value="Number(iv.value)">{{ iv.label }}</option>
          </select>
        </div>
      </div>
      <div>
        <label class="lbl" for="auto-prompt">Prompt</label>
        <textarea id="auto-prompt" v-model="autoDraft.prompt" class="field wide" rows="3" placeholder="Prompt to run on each schedule tick…"></textarea>
      </div>
      <div class="row-end">
        <button type="button" class="btn sm quiet" @click="autoFormOpen = false">Cancel</button>
        <button
          type="button"
          class="btn sm primary"
          :disabled="!autoDraft.name.trim() || !autoDraft.prompt.trim() || !autoDraft.project_id"
          @click="createAutomation"
        >
          Schedule automation
        </button>
      </div>
    </div>

    <div class="panel wp-list">
      <div v-if="!automations.length" class="wp-empty small muted">
        <Icon name="clock" :size="16" />
        <span>No scheduled automations yet. Create one for nightly tests, dependency audits, or daily summaries.</span>
      </div>
      <div v-for="a in automations" :key="a.id" class="wp-row">
        <div class="wp-row-main">
          <div class="wp-row-title">
            <strong>{{ a.name }}</strong>
            <span class="chip">{{ projectName(a.project_id) }}</span>
            <span class="chip accent">{{ intervalLabel(a.interval_mins) }}</span>
            <span class="chip">{{ a.seat }} · {{ a.mode }}</span>
          </div>
          <span class="small muted truncate">{{ a.prompt }}</span>
          <span v-if="a.last_run_at" class="small faint">
            Last run {{ ago(a.last_run_at) }}{{ a.last_status ? ` (${a.last_status})` : '' }}
          </span>
        </div>
        <div class="wp-row-ctrl">
          <button v-if="a.last_thread_id" type="button" class="btn sm quiet" @click="openAutoThread(a.project_id, a.last_thread_id)">Last run</button>
          <button
            type="button"
            class="btn sm"
            :class="{ busy: autoRunning === a.id }"
            :disabled="autoRunning === a.id"
            @click="runAutomationNow(a)"
          >
            <Icon name="play" :size="12" /> Run
          </button>
          <input
            class="switch"
            type="checkbox"
            role="switch"
            :aria-label="'Enable ' + a.name"
            :checked="a.enabled"
            @change="toggleAutomation(a, ($event.target as HTMLInputElement).checked)"
          />
          <button type="button" class="icon-btn" aria-label="Delete automation" @click="deleteAutomation(a)">
            <Icon name="trash" :size="14" />
          </button>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
.wp-group {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.wp-head {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 14px;
  flex-wrap: wrap;
}
.wp-head h3 {
  font-size: 14px;
  font-weight: 700;
  color: var(--ink);
}
.wp-head p {
  margin-top: 3px;
  max-width: 68ch;
}
.wp-form {
  padding: 14px 16px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.wp-list {
  overflow: hidden;
}
.wp-empty {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 18px 16px;
}
.wp-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding: 12px 16px;
  border-top: 1px solid var(--line);
}
.wp-row:first-child {
  border-top: 0;
}
.wp-row-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.wp-row-title {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}
.wp-row-ctrl {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
}
.wp-split {
  display: grid;
  grid-template-columns: minmax(220px, 0.95fr) minmax(0, 1.35fr);
  gap: 12px;
  align-items: start;
}
.wp-pane {
  overflow: hidden;
}
.wp-pane-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 10px 14px;
  border-bottom: 1px solid var(--line);
  background: color-mix(in srgb, var(--sunken) 45%, var(--surface));
}
.wp-pane-head h4 {
  font-size: 13px;
  font-weight: 700;
}
.wp-sublist {
  display: flex;
  flex-direction: column;
}
.wp-subrow {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 14px;
  border-top: 1px solid var(--line);
}
.wp-subrow:first-child {
  border-top: 0;
}
.wp-editor {
  padding: 14px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.wide {
  width: 100%;
}
.row-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}
.row-grid3 {
  display: grid;
  grid-template-columns: 1fr 1fr 1fr;
  gap: 10px;
}
.row-end {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
}
.ed-area {
  min-height: 170px;
  resize: vertical;
  font-size: 12.5px;
  line-height: 1.5;
}
.hk-toggle {
  display: flex;
  align-items: center;
  gap: 8px;
  padding-top: 18px;
  cursor: pointer;
}
@container settings (max-width: 720px) {
  .wp-split,
  .row-grid,
  .row-grid3 {
    grid-template-columns: 1fr;
  }
  .wp-row {
    flex-direction: column;
    align-items: flex-start;
  }
  .wp-row-ctrl {
    width: 100%;
    justify-content: flex-end;
  }
}
@media (max-width: 820px) {
  .wp-split,
  .row-grid,
  .row-grid3,
  .off-grid {
    grid-template-columns: 1fr;
  }
}

.off-m365-bar {
  padding: 14px 16px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.off-m365-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}
.off-actions-wrap {
  flex-wrap: wrap;
}
.off-inline {
  display: flex;
  align-items: center;
  gap: 6px;
}
.off-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
}
.off-card {
  padding: 14px 16px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  transition: border-color 0.16s ease;
}
.off-card.on {
  border-color: color-mix(in srgb, var(--accent) 45%, var(--line));
}
.off-card-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
}
.off-card-title {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}
.off-card-meta {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.off-icon {
  width: 32px;
  height: 32px;
  border-radius: 8px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: var(--sunken);
  color: var(--ink-2);
  flex: none;
}
.off-icon.on {
  background: color-mix(in srgb, var(--accent) 16%, transparent);
  color: var(--accent);
}
.off-desc {
  line-height: 1.45;
}
.off-mode-row,
.off-token-row {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.off-endpoint {
  padding: 6px 8px;
  border-radius: var(--r-sm);
  background: var(--sunken);
  color: var(--ink-2);
  font-size: 11.5px;
}
.off-card-foot {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: auto;
  padding-top: 4px;
}
.off-warn {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--warn, #d97706);
}
.off-err {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--danger, #dc2626);
}
.off-auth-modal {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.off-term-wrap {
  height: 320px;
  border-radius: var(--r-md, 8px);
  overflow: hidden;
  border: 1px solid var(--term-line);
  background: var(--term-bg);
}
@container settings (max-width: 720px) {
  .off-grid {
    grid-template-columns: 1fr;
  }
}
</style>
