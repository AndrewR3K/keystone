// Shared reactive state and engine bridge for Keystone's in-app browser.
// Runs from app boot so CLI agents (`keystone mcp`, `keystone browser`) can open, dock,
// visually screenshot, read live CDP console/network logs, and dispatch trusted native input
// right next to the chat — even before the user has manually opened the Browser panel.

import { computed, nextTick, reactive, ref } from 'vue'
import { api, qs } from './api'
import { go, inDesktopShell, state } from './store'
import { confirmState, menu, overlays, panels, setBrowserDock } from './ui'

export interface BrowserTab {
  id: string
  title: string
  url: string
  ok?: boolean
  httpStatus?: number
  webError?: string
  consoleErrors?: number
  networkErrors?: number
  emulation?: Record<string, any> | null
  openDialog?: { kind: string; message: string; default_prompt?: string } | null
  muted?: boolean
}

export const tauriCore = () => (window as any).__TAURI__?.core
export const tauriEvent = () => (window as any).__TAURI__?.event
export const hasNativeBrowser = computed(() => inDesktopShell && !!tauriCore()?.invoke)

export function invokeBrowser<T = any>(cmd: string, args: Record<string, unknown> = {}): Promise<T | undefined> {
  const c = tauriCore()
  if (!c?.invoke) return Promise.resolve(undefined)
  return c.invoke(cmd, args)
}

let seq = 1
export const browserState = reactive({
  tabs: [{ id: 'tab-1', title: 'New tab', url: '', consoleErrors: 0, networkErrors: 0 }] as BrowserTab[],
  activeId: 'tab-1',
  address: '',
  frameKey: 0,
  importOpen: false,
  showSuggestions: false,
})

export const activeBrowserTab = computed(
  () => browserState.tabs.find((t) => t.id === browserState.activeId) || browserState.tabs[0],
)

export const browserVisible = computed(
  () => state.view === 'browser' || (panels.rightOpen && panels.rightActiveTab === 'browser' && panels.rightTabs.includes('browser')),
)

export const browserOccluded = computed(
  () =>
    !browserVisible.value ||
    panels.rightDragging ||
    panels.rightTransitioning ||
    panels.bottomDragging ||
    panels.browserDragging ||
    overlays.palette ||
    overlays.shortcuts ||
    overlays.picker ||
    overlays.imageStudio ||
    overlays.activeModals > 0 ||
    overlays.activePopovers > 0 ||
    menu.open ||
    confirmState.open ||
    browserState.importOpen ||
    browserState.showSuggestions ||
    !activeBrowserTab.value?.url,
)

export function normalizeBrowserUrl(raw: string): string {
  const s = raw.trim()
  if (!s) return ''
  if (/^https?:\/\//i.test(s)) return s
  if (/^(localhost|127\.0\.0\.1|\[::1\]|0\.0\.0\.0)(:\d+)?(\/|$)/i.test(s)) return 'http://' + s
  if (/^[a-z0-9-]+(\.[a-z0-9-]+)+(:\d+)?(\/|$)/i.test(s) && !s.includes(' ')) return 'https://' + s
  return 'https://www.google.com/search?q=' + encodeURIComponent(s)
}

export function hostTitle(url: string): string {
  try {
    const u = new URL(url)
    return u.hostname + (u.port ? ':' + u.port : '')
  } catch {
    return url
  }
}

type RectFn = () => { x: number; y: number; width: number; height: number }
let getHostRect: RectFn | null = null
const hostReadyWaiters: (() => void)[] = []

export function registerBrowserHost(fn: RectFn | null) {
  getHostRect = fn
  if (fn) {
    while (hostReadyWaiters.length) hostReadyWaiters.shift()?.()
  }
}

function waitForHost(timeoutMs = 1500): Promise<void> {
  if (getHostRect) {
    const r = getHostRect()
    if (r.width >= 20 && r.height >= 20) return Promise.resolve()
  }
  return new Promise((resolve) => {
    const start = performance.now()
    const check = () => {
      if (getHostRect) {
        const r = getHostRect()
        if (r.width >= 20 && r.height >= 20) {
          resolve()
          return
        }
      }
      if (performance.now() - start >= timeoutMs) {
        resolve()
        return
      }
      window.setTimeout(check, 40)
    }
    hostReadyWaiters.push(check)
    check()
  })
}

export function publishBrowserState() {
  api
    .post('browser/state', {
      tabs: browserState.tabs.map((t) => ({
        id: t.id,
        title: t.title,
        url: t.url,
        active: t.id === browserState.activeId,
      })),
      active_id: browserState.activeId,
      visible: browserVisible.value,
      docked: panels.rightOpen && panels.rightActiveTab === 'browser' && state.view !== 'browser',
      native: hasNativeBrowser.value,
    })
    .catch(() => {})
}

export async function syncNativeBrowser() {
  if (!hasNativeBrowser.value) return
  if (browserOccluded.value) {
    await invokeBrowser('browser_hide_all').catch(() => {})
    return
  }
  const tab = activeBrowserTab.value
  if (!tab?.url || !getHostRect) {
    await invokeBrowser('browser_hide_all').catch(() => {})
    return
  }
  const r = getHostRect()
  if (r.width < 10 || r.height < 10) return
  await invokeBrowser('browser_bounds', { id: tab.id, x: r.x, y: r.y, width: r.width, height: r.height, visible: true }).catch(() => {})
}

export async function navigateBrowser(
  raw: string,
  opts: { newTab?: boolean; dock?: boolean; waitLoad?: boolean; waitMs?: number } = {},
) {
  const url = normalizeBrowserUrl(raw)
  browserState.showSuggestions = false
  if (!url) return null

  if (opts.dock !== false && state.view !== 'browser') {
    setBrowserDock(true)
  }

  let tab = activeBrowserTab.value
  if (opts.newTab || !tab) {
    const id = `tab-${++seq}`
    tab = { id, title: hostTitle(url), url: '', consoleErrors: 0, networkErrors: 0 }
    browserState.tabs.push(tab)
    browserState.activeId = id
  }
  tab.url = url
  tab.title = hostTitle(url)
  tab.webError = ''
  browserState.address = url
  api.post('browser/visit', { url, title: tab.title }).catch(() => {})
  publishBrowserState()

  let navMeta: any = null
  if (hasNativeBrowser.value) {
    await nextTick()
    await waitForHost(1500)
    const r = getHostRect ? getHostRect() : { x: 400, y: 120, width: 540, height: 600 }
    navMeta = await invokeBrowser('browser_open', {
      id: tab.id,
      url,
      x: r.x,
      y: r.y,
      width: Math.max(100, r.width),
      height: Math.max(100, r.height),
      forceNav: true,
      waitLoad: !!opts.waitLoad,
      waitMs: opts.waitMs,
    }).catch(() => null)
    if (navMeta) applyMetaToTab(tab, navMeta)
    window.setTimeout(() => void syncNativeBrowser(), 220)
  } else {
    browserState.frameKey++
  }
  return { tab, navMeta }
}

function applyMetaToTab(tab: BrowserTab, p: any) {
  if (!p) return
  if (typeof p.title === 'string' && p.title.trim()) tab.title = p.title.trim().slice(0, 80)
  if (typeof p.url === 'string' && /^https?:\/\//i.test(p.url)) {
    tab.url = p.url
    if (tab.id === browserState.activeId) browserState.address = p.url
  }
  if (typeof p.ok === 'boolean') tab.ok = p.ok
  if (typeof p.http_status === 'number') tab.httpStatus = p.http_status
  if (typeof p.web_error === 'string') tab.webError = p.web_error
  if (typeof p.console_errors === 'number') tab.consoleErrors = p.console_errors
  if (typeof p.network_errors === 'number') tab.networkErrors = p.network_errors
  if ('emulation' in p) tab.emulation = p.emulation || null
  if ('open_dialog' in p) tab.openDialog = p.open_dialog || null
}

export async function setBrowserTabMute(id: string, muted: boolean) {
  const tab = browserState.tabs.find((t) => t.id === id)
  if (!tab) return
  tab.muted = muted
  if (hasNativeBrowser.value) {
    await invokeBrowser('browser_set_muted', { id, muted }).catch(() => {})
  }
}

export function toggleBrowserTabMute(id: string) {
  const tab = browserState.tabs.find((t) => t.id === id)
  if (!tab) return
  return setBrowserTabMute(id, !tab.muted)
}

export async function selectBrowserTab(id: string) {
  if (!browserState.tabs.some((t) => t.id === id)) return
  browserState.activeId = id
  browserState.address = activeBrowserTab.value?.url || ''
  publishBrowserState()
  if (!hasNativeBrowser.value) return
  await invokeBrowser('browser_hide_all').catch(() => {})
  if (activeBrowserTab.value?.url && !browserOccluded.value) {
    await nextTick()
    await waitForHost(800)
    const r = getHostRect ? getHostRect() : { x: 400, y: 120, width: 540, height: 600 }
    await invokeBrowser('browser_open', {
      id: activeBrowserTab.value.id,
      url: activeBrowserTab.value.url,
      x: r.x,
      y: r.y,
      width: Math.max(100, r.width),
      height: Math.max(100, r.height),
      forceNav: false,
    }).catch(() => {})
  }
}

export function addBrowserTab(url = '') {
  const id = `tab-${++seq}`
  browserState.tabs.push({ id, title: url ? hostTitle(url) : 'New tab', url: '', consoleErrors: 0, networkErrors: 0 })
  browserState.activeId = id
  browserState.address = url
  publishBrowserState()
  if (url) void navigateBrowser(url, { dock: state.view !== 'browser' })
  else void invokeBrowser('browser_hide_all').catch(() => {})
}

export async function closeBrowserTab(id: string) {
  await invokeBrowser('browser_close', { id }).catch(() => {})
  const i = browserState.tabs.findIndex((t) => t.id === id)
  if (i < 0) return
  browserState.tabs.splice(i, 1)
  if (!browserState.tabs.length) {
    browserState.tabs.push({ id: `tab-${++seq}`, title: 'New tab', url: '', consoleErrors: 0, networkErrors: 0 })
  }
  if (browserState.activeId === id) {
    await selectBrowserTab(browserState.tabs[Math.min(i, browserState.tabs.length - 1)].id)
  } else {
    publishBrowserState()
  }
}

export async function runBrowserNavAction(action: 'back' | 'forward' | 'reload' | 'hard_reload' | 'devtools', tabId?: string) {
  const target = (tabId && browserState.tabs.find((t) => t.id === tabId)) || activeBrowserTab.value
  if (!target?.url) return
  if (hasNativeBrowser.value) {
    await invokeBrowser('browser_action', { id: target.id, action })
  } else if (action === 'reload' || action === 'hard_reload') {
    browserState.frameKey++
  }
}

export async function captureBrowserScreenshot(opts: { tabId?: string; fullPage?: boolean } = {}) {
  const target = resolveTab(opts.tabId)
  return await invokeBrowser('browser_screenshot', { id: target.id, fullPage: !!opts.fullPage })
}

export async function evalBrowser(script: string, tabId?: string) {
  const target = resolveTab(tabId)
  return await invokeBrowser('browser_eval', { id: target.id, script })
}

export async function fetchBrowserConsole(opts: { tabId?: string; level?: string; clear?: boolean; limit?: number } = {}) {
  const target = resolveTab(opts.tabId)
  return await invokeBrowser('browser_console', {
    id: target.id,
    level: opts.level || 'all',
    clear: !!opts.clear,
    limit: opts.limit || 100,
  })
}

export async function fetchBrowserNetwork(opts: { tabId?: string; failedOnly?: boolean; requestId?: string; clear?: boolean; limit?: number } = {}) {
  const target = resolveTab(opts.tabId)
  return await invokeBrowser('browser_network', {
    id: target.id,
    failedOnly: !!opts.failedOnly,
    requestId: opts.requestId || undefined,
    clear: !!opts.clear,
    limit: opts.limit || 100,
  })
}

export async function emulateBrowser(opts: {
  tabId?: string
  width?: number
  height?: number
  deviceScaleFactor?: number
  mobile?: boolean
  colorScheme?: string
  reset?: boolean
}) {
  const target = resolveTab(opts.tabId)
  return await invokeBrowser('browser_emulate', {
    id: target.id,
    width: opts.width,
    height: opts.height,
    deviceScaleFactor: opts.deviceScaleFactor,
    mobile: opts.mobile,
    colorScheme: opts.colorScheme,
    reset: !!opts.reset,
  })
}

function resolveTab(tabId?: string): BrowserTab {
  const target = (tabId && browserState.tabs.find((t) => t.id === tabId)) || activeBrowserTab.value
  if (!target?.url) throw new Error('No page is currently loaded in Keystone browser.')
  if (!hasNativeBrowser.value) {
    throw new Error('This browser capability requires the Keystone desktop app (WebView2).')
  }
  return target
}

async function evalInTab(script: string, tabId?: string): Promise<any> {
  const target = resolveTab(tabId)
  return await invokeBrowser('browser_eval', { id: target.id, script })
}

function buildReadScript(selector?: string): string {
  if (selector && selector.trim()) {
    const selJson = JSON.stringify(selector.trim())
    return `(() => {
      const el = document.querySelector(${selJson});
      if (!el) return { found: false, selector: ${selJson} };
      const r = el.getBoundingClientRect();
      const cs = getComputedStyle(el);
      const attrs = {};
      for (const a of Array.from(el.attributes || []).slice(0, 20)) attrs[a.name] = a.value.slice(0, 120);
      return {
        found: true,
        selector: ${selJson},
        tag: el.tagName.toLowerCase(),
        text: (el.innerText || el.textContent || '').trim().slice(0, 1200),
        value: 'value' in el ? String(el.value ?? '').slice(0, 400) : undefined,
        checked: 'checked' in el ? Boolean(el.checked) : undefined,
        disabled: Boolean(el.disabled),
        visible: r.width > 0 && r.height > 0 && cs.visibility !== 'hidden' && cs.display !== 'none' && parseFloat(cs.opacity || '1') > 0,
        rect: { x: Math.round(r.left), y: Math.round(r.top), width: Math.round(r.width), height: Math.round(r.height) },
        styles: {
          display: cs.display, position: cs.position, color: cs.color, backgroundColor: cs.backgroundColor,
          fontSize: cs.fontSize, fontFamily: cs.fontFamily, fontWeight: cs.fontWeight, lineHeight: cs.lineHeight,
          padding: cs.padding, margin: cs.margin, borderRadius: cs.borderRadius, zIndex: cs.zIndex,
          overflow: cs.overflow, opacity: cs.opacity, visibility: cs.visibility, pointerEvents: cs.pointerEvents
        },
        attrs,
        outerHTML: (el.outerHTML || '').slice(0, 700)
      };
    })()`
  }
  return `(() => {
    const cssEscape = (s) => (window.CSS && CSS.escape) ? CSS.escape(s) : String(s).replace(/([^a-zA-Z0-9_-])/g, '\\\\$1');
    const bestSelector = (el) => {
      if (el.id) return '#' + cssEscape(el.id);
      const dt = el.getAttribute('data-testid') || el.getAttribute('data-test');
      if (dt) return '[data-testid="' + dt.replace(/"/g, '\\\\"') + '"]';
      const name = el.getAttribute('name');
      if (name) return el.tagName.toLowerCase() + '[name="' + name.replace(/"/g, '\\\\"') + '"]';
      const aria = el.getAttribute('aria-label');
      if (aria && aria.length < 48) return el.tagName.toLowerCase() + '[aria-label="' + aria.replace(/"/g, '\\\\"') + '"]';
      const parts = [];
      let cur = el;
      for (let d = 0; cur && cur.nodeType === 1 && d < 4; d++) {
        let seg = cur.tagName.toLowerCase();
        if (cur.id) { parts.unshift('#' + cssEscape(cur.id)); break; }
        const parent = cur.parentElement;
        if (parent) {
          const sibs = Array.from(parent.children).filter(c => c.tagName === cur.tagName);
          if (sibs.length > 1) seg += ':nth-of-type(' + (sibs.indexOf(cur) + 1) + ')';
        }
        parts.unshift(seg);
        cur = parent;
      }
      return parts.join(' > ');
    };
    const vis = (el) => {
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return null;
      const cs = getComputedStyle(el);
      if (cs.display === 'none' || cs.visibility === 'hidden' || parseFloat(cs.opacity || '1') === 0) return null;
      return { x: Math.round(r.left), y: Math.round(r.top), w: Math.round(r.width), h: Math.round(r.height) };
    };
    const text = ((document.body && document.body.innerText) || '').replace(/\\n{3,}/g, '\\n\\n').trim().slice(0, 12000);
    const headings = Array.from(document.querySelectorAll('h1,h2,h3')).slice(0, 20).map(h => ({
      tag: h.tagName.toLowerCase(),
      text: (h.textContent || '').trim().replace(/\\s+/g, ' ').slice(0, 100)
    })).filter(h => h.text);
    const broken_images = Array.from(document.querySelectorAll('img')).filter(img => img.complete && img.naturalWidth === 0).slice(0, 15).map(img => ({
      src: img.currentSrc || img.getAttribute('src') || '',
      alt: (img.alt || '').slice(0, 60)
    }));
    const interactive = [];
    for (const el of Array.from(document.querySelectorAll('a[href],button,input,textarea,select,[role="button"],[role="link"],[role="tab"],[contenteditable="true"]'))) {
      if (interactive.length >= 60) break;
      const rect = vis(el);
      if (!rect) continue;
      const item = {
        tag: el.tagName.toLowerCase(),
        selector: bestSelector(el),
        text: (el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.innerText || el.textContent || '').trim().replace(/\\s+/g, ' ').slice(0, 80),
        rect
      };
      if (el.tagName === 'A' && el.href) item.href = el.href;
      if (el.getAttribute('type')) item.type = el.getAttribute('type');
      if ('value' in el && el.tagName !== 'BUTTON' && el.value) item.value = String(el.value).slice(0, 80);
      if ('checked' in el && (el.type === 'checkbox' || el.type === 'radio')) item.checked = Boolean(el.checked);
      if (el.disabled) item.disabled = true;
      interactive.push(item);
    }
    const de = document.documentElement;
    return {
      title: document.title || '',
      url: location.href,
      readyState: document.readyState,
      viewport: {
        width: window.innerWidth,
        height: window.innerHeight,
        scrollWidth: de ? de.scrollWidth : 0,
        scrollHeight: de ? de.scrollHeight : 0,
        scrollX: Math.round(window.scrollX),
        scrollY: Math.round(window.scrollY),
        horizontalOverflow: de ? de.scrollWidth > window.innerWidth + 2 : false
      },
      headings,
      broken_images,
      interactive,
      text
    };
  })()`
}

async function resolveElementCenter(
  tabId: string | undefined,
  opts: { selector?: string; text?: string; x?: number; y?: number },
): Promise<{ x: number; y: number; tag?: string; text?: string; disabled?: boolean }> {
  if (typeof opts.x === 'number' && typeof opts.y === 'number' && !opts.selector && !opts.text) {
    return { x: opts.x, y: opts.y }
  }
  const selJson = JSON.stringify((opts.selector || '').trim())
  const txtJson = JSON.stringify((opts.text || '').trim().toLowerCase())
  const script = `(() => {
    let el = null;
    const sel = ${selJson};
    const txt = ${txtJson};
    if (sel) {
      el = document.querySelector(sel);
    } else if (txt) {
      const cands = Array.from(document.querySelectorAll('button,a,[role="button"],[role="link"],[role="tab"],[role="menuitem"],label,summary,input[type="submit"],input[type="button"]'));
      el = cands.find(e => (e.innerText || e.textContent || e.getAttribute('aria-label') || e.value || '').trim().toLowerCase() === txt)
        || cands.find(e => (e.innerText || e.textContent || e.getAttribute('aria-label') || e.value || '').trim().toLowerCase().includes(txt));
    }
    if (!el) return { found: false };
    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    if (r.width <= 0 || r.height <= 0 || cs.display === 'none' || cs.visibility === 'hidden') {
      return { found: true, hidden: true, tag: el.tagName.toLowerCase() };
    }
    return {
      found: true,
      x: Math.round(r.left + r.width / 2),
      y: Math.round(r.top + r.height / 2),
      tag: el.tagName.toLowerCase(),
      text: (el.innerText || el.textContent || el.getAttribute('aria-label') || '').trim().replace(/\\s+/g, ' ').slice(0, 80),
      disabled: Boolean(el.disabled)
    };
  })()`
  const r = await evalInTab(script, tabId)
  if (!r?.found) {
    throw new Error(opts.selector ? `No element matched selector: ${opts.selector}` : `No clickable element matched text: ${opts.text}`)
  }
  if (r.hidden) {
    throw new Error(`Matched <${r.tag}> is hidden or has zero size and cannot be clicked`)
  }
  return { x: r.x, y: r.y, tag: r.tag, text: r.text, disabled: r.disabled }
}

async function waitForCondition(
  tabId: string | undefined,
  opts: { selector?: string; text?: string; urlContains?: string; state?: string; timeoutMs?: number },
) {
  const timeout = Math.max(500, Math.min(30_000, Number(opts.timeoutMs) || 10_000))
  const start = performance.now()
  const wantState = (opts.state || 'visible').toLowerCase()
  const selJson = JSON.stringify((opts.selector || '').trim())
  const txtJson = JSON.stringify((opts.text || '').trim().toLowerCase())
  const urlJson = JSON.stringify((opts.urlContains || '').trim().toLowerCase())
  const checkScript = `(() => {
    const sel = ${selJson};
    const txt = ${txtJson};
    const urlSub = ${urlJson};
    const state = ${JSON.stringify(wantState)};
    const curUrl = location.href;
    if (urlSub && !curUrl.toLowerCase().includes(urlSub)) return { ok: false, url: curUrl };
    if (sel) {
      const el = document.querySelector(sel);
      const visible = !!el && (() => {
        const r = el.getBoundingClientRect();
        const cs = getComputedStyle(el);
        return r.width > 0 && r.height > 0 && cs.display !== 'none' && cs.visibility !== 'hidden' && parseFloat(cs.opacity || '1') > 0;
      })();
      if (state === 'hidden') {
        if (visible) return { ok: false, url: curUrl };
      } else if (state === 'attached') {
        if (!el) return { ok: false, url: curUrl };
      } else {
        if (!visible) return { ok: false, url: curUrl };
      }
    }
    if (txt) {
      const bodyTxt = ((document.body && document.body.innerText) || '').toLowerCase();
      const has = bodyTxt.includes(txt);
      if (state === 'hidden' ? has : !has) return { ok: false, url: curUrl };
    }
    return { ok: true, url: curUrl, title: document.title || '' };
  })()`

  while (performance.now() - start < timeout) {
    try {
      const r = await evalInTab(checkScript, tabId)
      if (r?.ok) {
        return { ok: true, elapsed_ms: Math.round(performance.now() - start), url: r.url, title: r.title }
      }
    } catch {
      /* page may be mid-navigation */
    }
    await new Promise((res) => window.setTimeout(res, 120))
  }
  const nav = await invokeBrowser('browser_nav_status', { id: resolveTab(tabId).id }).catch(() => null)
  throw new Error(
    `Timed out after ${timeout}ms waiting for ${opts.selector || opts.text || opts.urlContains || 'condition'} (current url: ${nav?.url || 'unknown'})`,
  )
}

async function handleEngineCommand(cmd: { seq: number; req_id: string; action: string; params: any }) {
  const p = cmd.params || {}
  try {
    let data: any = {}
    switch (cmd.action) {
      case 'open':
      case 'navigate': {
        const wantDock = p.dock !== false
        if (wantDock && state.view !== 'browser') {
          setBrowserDock(true)
        }
        const res = await navigateBrowser(String(p.url || ''), {
          newTab: !!p.new_tab,
          dock: wantDock,
          waitLoad: true,
          waitMs: typeof p.wait_ms === 'number' ? p.wait_ms : 10_000,
        })
        if (!res?.tab) throw new Error('Invalid URL')
        const { tab, navMeta } = res
        let preview = ''
        let readyState = ''
        if (hasNativeBrowser.value && navMeta?.ok !== false) {
          try {
            const snap = await evalInTab(
              `(() => ({ readyState: document.readyState, title: document.title || '', text: ((document.body && document.body.innerText) || '').replace(/\\s+/g, ' ').trim().slice(0, 400) }))()`,
              tab.id,
            )
            readyState = snap?.readyState || ''
            preview = snap?.text || ''
            if (snap?.title) {
              tab.title = String(snap.title).slice(0, 80)
              publishBrowserState()
            }
          } catch {
            /* ignore */
          }
        }
        data = {
          tab_id: tab.id,
          url: tab.url,
          title: tab.title,
          ok: navMeta ? !!navMeta.ok : true,
          http_status: navMeta?.http_status ?? 0,
          navigation_error: navMeta?.web_error || null,
          ready_state: readyState || undefined,
          rendered_text_preview: preview,
          has_content: preview.length > 0,
          console_errors: navMeta?.console_errors ?? tab.consoleErrors ?? 0,
          network_errors: navMeta?.network_errors ?? tab.networkErrors ?? 0,
          docked: panels.browser && state.view !== 'browser',
          visible: browserVisible.value,
        }
        break
      }
      case 'screenshot': {
        data = await captureBrowserScreenshot({ tabId: p.tab_id || undefined, fullPage: !!p.full_page })
        break
      }
      case 'console': {
        data = await fetchBrowserConsole({
          tabId: p.tab_id || undefined,
          level: p.level || 'all',
          clear: !!p.clear,
          limit: typeof p.limit === 'number' ? p.limit : 100,
        })
        break
      }
      case 'network': {
        data = await fetchBrowserNetwork({
          tabId: p.tab_id || undefined,
          failedOnly: !!p.failed_only,
          requestId: p.request_id || undefined,
          clear: !!p.clear,
          limit: typeof p.limit === 'number' ? p.limit : 100,
        })
        break
      }
      case 'click': {
        const target = resolveTab(p.tab_id || undefined)
        const loc = await resolveElementCenter(target.id, {
          selector: p.selector,
          text: p.text,
          x: typeof p.x === 'number' ? p.x : undefined,
          y: typeof p.y === 'number' ? p.y : undefined,
        })
        await invokeBrowser('browser_input', {
          id: target.id,
          kind: 'click',
          params: {
            x: loc.x,
            y: loc.y,
            button: p.button || 'left',
            click_count: typeof p.click_count === 'number' ? p.click_count : 1,
          },
        })
        data = { ok: true, trusted: true, ...loc }
        break
      }
      case 'hover': {
        const target = resolveTab(p.tab_id || undefined)
        const loc = await resolveElementCenter(target.id, {
          selector: p.selector,
          x: typeof p.x === 'number' ? p.x : undefined,
          y: typeof p.y === 'number' ? p.y : undefined,
        })
        await invokeBrowser('browser_input', {
          id: target.id,
          kind: 'hover',
          params: { x: loc.x, y: loc.y },
        })
        data = { ok: true, trusted: true, ...loc }
        break
      }
      case 'scroll': {
        const target = resolveTab(p.tab_id || undefined)
        let x = 200
        let y = 200
        if (p.selector) {
          const loc = await resolveElementCenter(target.id, { selector: p.selector })
          x = loc.x
          y = loc.y
        } else {
          const vp = await evalInTab(`({ x: Math.round(window.innerWidth/2), y: Math.round(window.innerHeight/2) })`, target.id).catch(() => null)
          if (vp?.x) x = vp.x
          if (vp?.y) y = vp.y
        }
        const dx = typeof p.delta_x === 'number' ? p.delta_x : 0
        const dy = typeof p.delta_y === 'number' ? p.delta_y : 500
        await invokeBrowser('browser_input', {
          id: target.id,
          kind: 'scroll',
          params: { x, y, delta_x: dx, delta_y: dy },
        })
        data = { ok: true, trusted: true, delta_x: dx, delta_y: dy }
        break
      }
      case 'type': {
        const target = resolveTab(p.tab_id || undefined)
        if (p.selector) {
          const loc = await resolveElementCenter(target.id, { selector: p.selector })
          await invokeBrowser('browser_input', {
            id: target.id,
            kind: 'click',
            params: { x: loc.x, y: loc.y, button: 'left', click_count: 1 },
          })
          await new Promise((res) => window.setTimeout(res, 40))
        }
        data = await invokeBrowser('browser_input', {
          id: target.id,
          kind: 'type',
          params: { text: String(p.text ?? ''), clear: !!p.clear, submit: !!p.submit },
        })
        break
      }
      case 'press': {
        const target = resolveTab(p.tab_id || undefined)
        data = await invokeBrowser('browser_input', {
          id: target.id,
          kind: 'press',
          params: { key: String(p.key || '') },
        })
        break
      }
      case 'select': {
        const selJson = JSON.stringify(String(p.selector || ''))
        const valJson = JSON.stringify(p.value !== undefined ? String(p.value) : null)
        const lblJson = JSON.stringify(p.label !== undefined ? String(p.label) : null)
        const r = await evalInTab(
          `(() => {
            const el = document.querySelector(${selJson});
            if (!el || el.tagName !== 'SELECT') return { ok: false, error: 'No <select> matched selector' };
            const wantVal = ${valJson};
            const wantLbl = ${lblJson};
            const opts = Array.from(el.options);
            const match = wantVal !== null
              ? opts.find(o => o.value === wantVal)
              : opts.find(o => (o.label || o.text || '').trim().toLowerCase() === String(wantLbl || '').trim().toLowerCase());
            if (!match) return { ok: false, error: 'No matching <option> found' };
            const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')?.set;
            if (setter) setter.call(el, match.value);
            else el.value = match.value;
            el.dispatchEvent(new Event('input', { bubbles: true }));
            el.dispatchEvent(new Event('change', { bubbles: true }));
            return { ok: true, value: el.value, label: match.label || match.text };
          })()`,
          p.tab_id || undefined,
        )
        if (!r?.ok) throw new Error(r?.error || 'Select failed')
        data = r
        break
      }
      case 'upload': {
        const target = resolveTab(p.tab_id || undefined)
        data = await invokeBrowser('browser_upload', {
          id: target.id,
          selector: String(p.selector || ''),
          files: Array.isArray(p.files) ? p.files : [],
        })
        break
      }
      case 'wait': {
        data = await waitForCondition(p.tab_id || undefined, {
          selector: p.selector,
          text: p.text,
          urlContains: p.url_contains,
          state: p.state,
          timeoutMs: p.timeout_ms,
        })
        break
      }
      case 'emulate': {
        data = await emulateBrowser({
          tabId: p.tab_id || undefined,
          width: typeof p.width === 'number' ? p.width : undefined,
          height: typeof p.height === 'number' ? p.height : undefined,
          deviceScaleFactor: typeof p.device_scale_factor === 'number' ? p.device_scale_factor : undefined,
          mobile: typeof p.mobile === 'boolean' ? p.mobile : undefined,
          colorScheme: p.color_scheme || undefined,
          reset: !!p.reset,
        })
        break
      }
      case 'dialog': {
        const target = resolveTab(p.tab_id || undefined)
        data = await invokeBrowser('browser_dialog', {
          id: target.id,
          accept: !!p.accept,
          promptText: p.prompt_text ?? undefined,
        })
        break
      }
      case 'read': {
        const target = resolveTab(p.tab_id || undefined)
        const snap = await evalInTab(buildReadScript(p.selector || undefined), target.id)
        const nav = await invokeBrowser('browser_nav_status', { id: target.id }).catch(() => null)
        if (snap?.title) {
          target.title = String(snap.title).slice(0, 80)
          publishBrowserState()
        }
        data = {
          ...snap,
          tab_id: target.id,
          http_status: nav?.http_status ?? 0,
          navigation_error: nav?.web_error || null,
          console_errors: nav?.console_errors ?? 0,
          network_errors: nav?.network_errors ?? 0,
          open_dialog: nav?.open_dialog || null,
          emulation: nav?.emulation || null,
        }
        break
      }
      case 'eval': {
        const res = await evalInTab(String(p.script || ''), p.tab_id || undefined)
        data = { result: res }
        break
      }
      case 'action': {
        const act = String(p.action || '')
        if (act === 'focus') {
          const id = String(p.tab_id || '')
          if (!id || !browserState.tabs.some((t) => t.id === id)) {
            throw new Error(`Unknown tab id: ${id}`)
          }
          await selectBrowserTab(id)
          data = { ok: true, active_id: id }
        } else if (['back', 'forward', 'reload', 'hard_reload', 'devtools'].includes(act)) {
          await runBrowserNavAction(act as any, p.tab_id || undefined)
          data = { ok: true, action: act }
        } else {
          throw new Error(`Unsupported action: ${act}`)
        }
        break
      }
      case 'close': {
        const id = p.tab_id || browserState.activeId
        await closeBrowserTab(id)
        data = { ok: true, closed: id }
        break
      }
      case 'dock': {
        const mode = String(p.mode || 'dock')
        if (mode === 'full') {
          go('browser')
        } else if (mode === 'hide') {
          setBrowserDock(false)
        } else {
          setBrowserDock(true)
          if (state.view === 'browser') go('workspace')
        }
        publishBrowserState()
        data = { visible: browserVisible.value, docked: panels.browser && state.view !== 'browser' }
        break
      }
      default:
        throw new Error(`Unknown browser command: ${cmd.action}`)
    }
    await api.post('browser/reply', { req_id: cmd.req_id, ok: true, data }).catch(() => {})
  } catch (e: any) {
    await api.post('browser/reply', { req_id: cmd.req_id, ok: false, error: e?.message || String(e) }).catch(() => {})
  }
}

const bridgeRunning = ref(false)
let pollCtl: AbortController | null = null
const unlisteners: (() => void)[] = []

export function startBrowserBridge() {
  if (bridgeRunning.value) return
  bridgeRunning.value = true
  pollCtl = new AbortController()
  const signal = pollCtl.signal

  publishBrowserState()

  const ev = tauriEvent()
  if (ev?.listen) {
    ev.listen('browser:nav', (event: any) => {
      const p = event?.payload || {}
      const tab = browserState.tabs.find((t) => t.id === p.id)
      if (!tab || !p.url) return
      tab.url = p.url
      if (!tab.title || tab.title === 'New tab') tab.title = hostTitle(p.url)
      if (tab.id === browserState.activeId) browserState.address = p.url
      api.post('browser/visit', { url: p.url, title: tab.title }).catch(() => {})
      publishBrowserState()
    })
      .then((un: () => void) => unlisteners.push(un))
      .catch(() => {})

    ev.listen('browser:meta', (event: any) => {
      const p = event?.payload || {}
      const tab = browserState.tabs.find((t) => t.id === p.id)
      if (!tab) return
      applyMetaToTab(tab, p)
      publishBrowserState()
    })
      .then((un: () => void) => unlisteners.push(un))
      .catch(() => {})

    ev.listen('browser:new_tab', (event: any) => {
      const url = event?.payload?.url
      if (typeof url === 'string' && /^https?:\/\//i.test(url)) {
        addBrowserTab(url)
      }
    })
      .then((un: () => void) => unlisteners.push(un))
      .catch(() => {})
  }

  void (async () => {
    let after = 0
    try {
      const init = await api.get('browser/state', signal)
      if (typeof init?.seq === 'number') after = init.seq
    } catch {
      /* ignore */
    }
    while (!signal.aborted) {
      try {
        const r = await api.get('browser/events' + qs({ after, wait: 1 }), signal)
        if (signal.aborted) break
        if (typeof r?.seq === 'number' && r.seq > after) after = r.seq
        const cmds = Array.isArray(r?.commands) ? r.commands : []
        for (const cmd of cmds) {
          if (cmd.seq > after) after = cmd.seq
          void handleEngineCommand(cmd)
        }
      } catch {
        if (signal.aborted) break
        await new Promise((res) => window.setTimeout(res, 1500))
      }
    }
  })()
}

export function stopBrowserBridge() {
  bridgeRunning.value = false
  pollCtl?.abort()
  pollCtl = null
  while (unlisteners.length) unlisteners.pop()?.()
}
