// Thin client for the engine's loopback API (authenticated with per-launch Bearer token).

export class ApiError extends Error {
  /** HTTP status, and the response body when the engine sent one. */
  status = 0
  data: any = null
}

const SESSION_TOKEN_KEY = 'ks.admin_token'
let cachedAdminToken: string | null = null

function readTokenFromHash(): string {
  try {
    const h = window.location.hash || ''
    const m = h.match(/(?:^#|&)ks_token=([a-zA-Z0-9_-]+)/)
    if (m && m[1]) {
      const tok = m[1]
      try {
        sessionStorage.setItem(SESSION_TOKEN_KEY, tok)
      } catch {
        /* ignore */
      }
      // Strip the token from the URL bar / history immediately.
      const cleaned = h
        .replace(/^#/, '')
        .split('&')
        .filter((p) => p && !p.startsWith('ks_token='))
        .join('&')
      const nextUrl = window.location.pathname + window.location.search + (cleaned ? '#' + cleaned : '')
      try {
        window.history.replaceState(null, '', nextUrl)
      } catch {
        /* ignore */
      }
      return tok
    }
  } catch {
    /* ignore */
  }
  return ''
}

export function getAdminToken(): string {
  if (cachedAdminToken) return cachedAdminToken
  const injected = typeof window !== 'undefined' ? (window as any).__KEYSTONE_ADMIN_TOKEN__ : ''
  if (typeof injected === 'string' && injected.length > 0) {
    cachedAdminToken = injected
    return cachedAdminToken
  }
  const fromHash = readTokenFromHash()
  if (fromHash) {
    cachedAdminToken = fromHash
    return cachedAdminToken
  }
  try {
    const stored = sessionStorage.getItem(SESSION_TOKEN_KEY) || ''
    if (stored) {
      cachedAdminToken = stored
      return cachedAdminToken
    }
  } catch {
    /* ignore */
  }
  return ''
}

// Capture & strip any `#ks_token=` immediately at module load, before view hash routing runs.
if (typeof window !== 'undefined') {
  getAdminToken()
}

export function authHeaders(extra?: Record<string, string>): Record<string, string> {
  const h: Record<string, string> = { ...(extra || {}) }
  const tok = getAdminToken()
  if (tok) h['Authorization'] = `Bearer ${tok}`
  return h
}

let cookieInitPromise: Promise<void> | null = null
/** Exchange the Bearer token once for an HttpOnly SameSite=Strict cookie scoped to GET media/raw/iframe endpoints. */
export function initAuthCookie(): Promise<void> {
  if (!getAdminToken()) return Promise.resolve()
  if (!cookieInitPromise) {
    cookieInitPromise = call('POST', 'auth/cookie', {})
      .then(() => {})
      .catch(() => {
        cookieInitPromise = null
      })
  }
  return cookieInitPromise
}

async function call<T>(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  const headers = authHeaders(body === undefined ? undefined : { 'Content-Type': 'application/json' })
  const res = await fetch('/api/' + path, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    signal,
  })
  let data: any = null
  try {
    data = await res.json()
  } catch {
    /* empty body */
  }
  if (!res.ok) {
    const err = new ApiError(data?.error || `Request failed (${res.status})`)
    err.status = res.status
    err.data = data
    throw err
  }
  return data as T
}

export const api = {
  get: <T = any>(path: string, signal?: AbortSignal) => call<T>('GET', path, undefined, signal),
  post: <T = any>(path: string, body: unknown = {}, signal?: AbortSignal) => call<T>('POST', path, body, signal),
  put: <T = any>(path: string, body: unknown = {}) => call<T>('PUT', path, body),
  patch: <T = any>(path: string, body: unknown = {}) => call<T>('PATCH', path, body),
  del: <T = any>(path: string, body: unknown = {}) => call<T>('DELETE', path, body),
}

export function qs(params: Record<string, string | number | undefined | null>): string {
  const parts: string[] = []
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined || v === null || v === '') continue
    parts.push(encodeURIComponent(k) + '=' + encodeURIComponent(String(v)))
  }
  return parts.length ? '?' + parts.join('&') : ''
}
