// Thin wrapper over Tauri v2's global window API when running inside keystone-desktop.
// In a regular browser tab (`keystone serve`), every helper is a quiet no-op and window chrome buttons stay hidden.
import { ref } from 'vue'
import { checkForUpdates, go, inDesktopShell, openSettings, startNewChat, state } from './store'
import { act } from './ui'

interface TauriWindow {
  startDragging: () => Promise<void>
  minimize: () => Promise<void>
  toggleMaximize: () => Promise<void>
  close: () => Promise<void>
  isMaximized: () => Promise<boolean>
  onResized?: (cb: () => void) => Promise<() => void>
}

function getWin(): TauriWindow | null {
  const api = (window as any).__TAURI__?.window
  if (api?.getCurrentWindow) return api.getCurrentWindow() as TauriWindow
  return null
}

export const isMac = typeof navigator !== 'undefined' && /mac|iphone|ipad/i.test(navigator.platform || navigator.userAgent || '')
export const hasWindowControls = ref(false)
export const isMaximized = ref(false)

let unlistenResize: (() => void) | null = null
let unlistenTrayNew: (() => void) | null = null
let unlistenTrayUpdates: (() => void) | null = null
let unlistenPower: (() => void) | null = null
let removeDomResize: (() => void) | null = null

export async function initWindowControls() {
  if (!inDesktopShell) return
  const win = getWin()
  if (!win) return
  hasWindowControls.value = true
  const sync = async () => {
    try {
      isMaximized.value = await win.isMaximized()
    } catch {
      /* ignore */
    }
  }
  await sync()
  window.addEventListener('resize', sync)
  removeDomResize = () => window.removeEventListener('resize', sync)
  try {
    if (win.onResized) unlistenResize = await win.onResized(sync)
  } catch {
    /* resize listener above still keeps state current */
  }
  const evApi = (window as any).__TAURI__?.event
  if (evApi?.listen) {
    try {
      unlistenTrayNew = await evApi.listen('tray:new-chat', () => {
        go('workspace')
        startNewChat('')
        act('composer:focus')
      })
      unlistenTrayUpdates = await evApi.listen('tray:check-updates', () => {
        openSettings('general')
        void checkForUpdates(false)
      })
      unlistenPower = await evApi.listen('power:changed', (ev: any) => {
        if (ev?.payload && typeof ev.payload === 'object') {
          state.power = ev.payload
        }
      })
    } catch {
      /* ignore */
    }
  }
}

export function disposeWindowControls() {
  removeDomResize?.()
  removeDomResize = null
  unlistenResize?.()
  unlistenResize = null
  unlistenTrayNew?.()
  unlistenTrayNew = null
  unlistenTrayUpdates?.()
  unlistenTrayUpdates = null
  unlistenPower?.()
  unlistenPower = null
}

export function onDragMouseDown(e: MouseEvent) {
  if (!hasWindowControls.value || e.button !== 0) return
  const el = e.target as HTMLElement | null
  if (el?.closest('button, a, input, select, textarea, [role="menuitem"]')) return
  const win = getWin()
  if (!win) return
  if (e.detail === 2) {
    void toggleMaximizeWindow()
  } else {
    void win.startDragging().catch(() => {})
  }
}

export async function minimizeWindow() {
  await getWin()?.minimize().catch(() => {})
}

export async function toggleMaximizeWindow() {
  const win = getWin()
  if (!win) return
  await win.toggleMaximize().catch(() => {})
  try {
    isMaximized.value = await win.isMaximized()
  } catch {
    /* ignore */
  }
}

export async function closeWindow() {
  await getWin()?.close().catch(() => {})
}

export async function hideToTray() {
  const invoke = (window as any).__TAURI__?.core?.invoke
  if (invoke) {
    await invoke('app_hide_to_tray').catch(() => {})
  }
}

export async function quitApp() {
  const invoke = (window as any).__TAURI__?.core?.invoke
  if (invoke) {
    await invoke('app_quit').catch(() => {})
  }
}
