// Shared reactive plugin & VS Code extensions state (Vue Official, Nuxt, Azurite, Tailwind, Pyright, Better Comments).
import { reactive } from 'vue'
import { api, qs } from './api'
import { project } from './store'
import { toast } from './ui'

export interface PluginItem {
  id: string
  name: string
  publisher: string
  category: string
  official?: boolean
  official_mcp_id?: string
  description: string
  installed: boolean
  source: string
  path?: string
  project_detected?: boolean
  enabled: boolean
  can_install: boolean
  install_hint?: string
  service?: {
    running: boolean
    blob_port: number
    queue_port: number
    table_port: number
    connection_string: string
    logs: string[]
  }
  job?: {
    id: string
    state: string
    log: string
    error: string
    updated_at: number
  } | null
}

export interface VscodeExt {
  id: string
  name: string
  publisher: string
  version: string
  description: string
  path: string
  keystone_bridge: string
}

export const extState = reactive({
  loading: false,
  plugins: [] as PluginItem[],
  vscodeDir: '',
  vscodeExtensions: [] as VscodeExt[],
  loaded: false,
})

let pollTimer = 0

export function pluginEnabled(id: string): boolean {
  const p = extState.plugins.find((x) => x.id === id)
  return p ? p.enabled : true
}

export async function refreshExtensions() {
  extState.loading = true
  try {
    const r = await api.get('extensions' + qs({ project: project.value?.id || undefined }))
    extState.plugins = r.plugins || []
    extState.vscodeDir = r.vscode_dir || ''
    extState.vscodeExtensions = r.vscode_extensions || []
    extState.loaded = true
    const anyInstalling = extState.plugins.some((p) => p.job?.state === 'running')
    if (anyInstalling && !pollTimer) {
      pollTimer = window.setInterval(() => void refreshExtensions(), 1800)
    } else if (!anyInstalling && pollTimer) {
      window.clearInterval(pollTimer)
      pollTimer = 0
    }
  } catch {
    /* ignore */
  } finally {
    extState.loading = false
  }
}

export async function togglePlugin(id: string, enabled: boolean) {
  try {
    const r = await api.put(`extensions/${encodeURIComponent(id)}/toggle`, {
      enabled,
      project_id: project.value?.id || '',
    })
    extState.plugins = r.plugins || extState.plugins
    toast(`${id} ${enabled ? 'enabled' : 'disabled'}`, 'success', { duration: 1500 })
  } catch (e: any) {
    toast(e?.message || 'Could not update plugin', 'error')
  }
}

export async function installPlugin(id: string) {
  try {
    await api.post(`extensions/${encodeURIComponent(id)}/install`)
    toast(`Installing ${id}...`, 'info', { duration: 2400 })
    await refreshExtensions()
  } catch (e: any) {
    toast(e?.message || 'Could not install plugin', 'error')
  }
}

export async function startAzurite(blobPort = 10000, queuePort = 10001, tablePort = 10002) {
  try {
    await api.post('extensions/azurite/start', { blob_port: blobPort, queue_port: queuePort, table_port: tablePort })
    toast(`Azurite started (Blob :${blobPort}, Queue :${queuePort}, Table :${tablePort})`, 'success')
    await refreshExtensions()
  } catch (e: any) {
    toast(e?.message || 'Could not start Azurite', 'error')
  }
}

export async function stopAzurite() {
  try {
    await api.post('extensions/azurite/stop')
    toast('Azurite stopped', 'info', { duration: 1600 })
    await refreshExtensions()
  } catch (e: any) {
    toast(e?.message || 'Could not stop Azurite', 'error')
  }
}
