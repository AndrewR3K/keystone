export function tokens(n: number | undefined | null): string {
  const v = Number(n || 0)
  const a = Math.abs(v)
  if (a >= 1e9) return (v / 1e9).toFixed(2) + 'B'
  if (a >= 1e6) return (v / 1e6).toFixed(a >= 1e7 ? 1 : 2) + 'M'
  if (a >= 1e3) return (v / 1e3).toFixed(a >= 1e5 ? 0 : 1) + 'k'
  return String(Math.round(v))
}

export function money(n: number | undefined | null): string {
  const v = Number(n || 0)
  if (v >= 1000) return '$' + Math.round(v).toLocaleString('en-US')
  if (v >= 10) return '$' + v.toFixed(0)
  if (v >= 0.1) return '$' + v.toFixed(2)
  if (v >= 0.001) return '$' + v.toFixed(3)
  if (v > 0) return 'under $0.001'
  return '$0'
}

export function pct(n: number | undefined | null, digits = 0): string {
  return (Number(n || 0) * 100).toFixed(digits) + '%'
}

export function duration(ms: number): string {
  if (ms < 1000) return ms + ' ms'
  const s = ms / 1000
  if (s < 60) return s.toFixed(1) + ' s'
  const m = Math.floor(s / 60)
  return m + ' min ' + Math.round(s - m * 60) + ' s'
}

export function ago(ts: number): string {
  const d = Date.now() - ts
  if (d < 60_000) return 'just now'
  if (d < 3_600_000) return Math.floor(d / 60_000) + ' min ago'
  if (d < 86_400_000) return Math.floor(d / 3_600_000) + ' h ago'
  const days = Math.floor(d / 86_400_000)
  if (days < 14) return days + ' d ago'
  return new Date(ts).toLocaleDateString(undefined, { month: 'short', day: 'numeric' })
}

export function shortModel(m: string | undefined | null): string {
  if (!m) return ''
  return m.replace(/^claude-/, '').replace(/-\d{8}$/, '')
}

export const TIER_LABEL: Record<string, string> = { light: 'Light', standard: 'Standard', deep: 'Deep' }
export const MODE_LABEL: Record<string, string> = {
  plan: 'Plan only',
  review: 'Request Review',
  auto: 'Auto',
  turbo: 'Turbo',
  edit: 'Auto',
  full: 'Turbo',
}
