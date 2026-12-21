// Thin client for the engine's loopback API.

export class ApiError extends Error {
  /** HTTP status, and the response body when the engine sent one. */
  status = 0
  data: any = null
}

async function call<T>(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  const res = await fetch('/api/' + path, {
    method,
    headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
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
  del: <T = any>(path: string) => call<T>('DELETE', path, {}),
}

export function qs(params: Record<string, string | number | undefined | null>): string {
  const parts: string[] = []
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined || v === null || v === '') continue
    parts.push(encodeURIComponent(k) + '=' + encodeURIComponent(String(v)))
  }
  return parts.length ? '?' + parts.join('&') : ''
}
