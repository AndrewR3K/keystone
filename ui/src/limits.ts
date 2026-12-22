// Shared subscription rate-limit, quota, and overage formatting for Claude Code, Codex, and Copilot CLI.
import { state, seatById } from './store'

export interface LimitWindow {
  label: string
  shortLabel: string
  /** 0..1 when capped by a percentage quota; null when unlimited. */
  used: number | null
  /** Optional secondary value such as "594 used · Unlimited" or "112 / 300". */
  detail?: string
  /** Unix timestamp in seconds when the window resets (0 if unknown). */
  resets: number
  severity: '' | 'warn' | 'bad'
}

export interface OverageInfo {
  label: string
  tone: '' | 'good' | 'warn' | 'bad'
  active?: boolean
  resets?: number
}

export interface SeatLimitGroup {
  seatId: string
  name: string
  plan: string
  at: number // unix ms
  windows: LimitWindow[]
  overage: OverageInfo | null
  alert: string
  needsCheck?: boolean
}

function severityFor(used: number | null, status = ''): '' | 'warn' | 'bad' {
  if (status === 'rejected') return 'bad'
  if (status === 'allowed_warning') return 'warn'
  if (used === null) return ''
  if (used >= 0.9) return 'bad'
  if (used >= 0.75) return 'warn'
  return ''
}

function formatClaudePlan(plan: any): string {
  const tier = String(plan?.rate_limit_tier || '').toLowerCase()
  const sub = String(plan?.subscription_type || '').toLowerCase()
  if (tier.includes('20x')) return 'Max 20x'
  if (tier.includes('5x')) return 'Max 5x'
  if (sub === 'max') return 'Max'
  if (sub === 'pro') return 'Pro'
  if (sub === 'team') return 'Team'
  if (sub === 'enterprise') return 'Enterprise'
  return sub ? sub[0].toUpperCase() + sub.slice(1) : ''
}

function formatPlanWord(raw: string): string {
  const v = raw.trim().toLowerCase()
  if (!v) return ''
  if (v === 'prolite') return 'Pro Lite'
  if (v === 'pro_plus') return 'Pro+'
  return v
    .split(/[_\s-]+/)
    .filter(Boolean)
    .map((w) => w[0].toUpperCase() + w.slice(1))
    .join(' ')
}

function formatClaudeOverageReason(reason: string): string {
  switch (reason) {
    case 'org_level_disabled':
      return 'Overage off (org)'
    case 'out_of_credits':
      return 'Overage out of credits'
    case 'spend_limit_reached':
      return 'Overage cap reached'
    case 'disabled':
      return 'Overage disabled'
    default:
      return reason ? `Overage off (${reason.replace(/_/g, ' ')})` : 'Overage off'
  }
}

export function limitGroupFor(seatId: string): SeatLimitGroup | null {
  const rec = state.limits?.[seatId]
  const seat = seatById(seatId)
  const name =
    seat?.name ||
    (seatId === 'claude'
      ? 'Claude Code'
      : seatId === 'codex'
        ? 'Codex'
        : seatId === 'antigravity'
          ? 'Antigravity CLI'
          : seatId === 'gemini'
            ? 'Gemini CLI'
            : seatId === 'copilot'
              ? 'Copilot CLI'
              : seatId === 'openrouter'
                ? 'OpenRouter'
                : seatId)

  if (seatId === 'claude') {
    const info = rec?.info
    const plan = formatClaudePlan(rec?.plan)
    if (!info || typeof info !== 'object') {
      if (seat?.installed && !seat.hidden && seat.auth?.state === 'ok') {
        return { seatId, name, plan: plan || 'Claude', at: 0, windows: [], overage: null, alert: '', needsCheck: true }
      }
      return null
    }
    const windows: LimitWindow[] = []
    const uw = info.unifiedWindows || {}
    const pushWin = (key: string, label: string, shortLabel: string) => {
      const w = uw[key]
      if (!w || typeof w !== 'object') return
      const used = Number(w.utilization)
      if (!Number.isFinite(used)) return
      windows.push({
        label,
        shortLabel,
        used: Math.max(0, used),
        resets: Number(w.resetsAt || w.resets_at) || 0,
        severity: severityFor(used, String(w.status || '')),
      })
    }
    pushWin('five_hour', '5-hour window', '5h')
    pushWin('seven_day', 'Weekly window', '7d')
    pushWin('seven_day_sonnet', 'Weekly (Sonnet)', '7d S')
    pushWin('seven_day_opus', 'Weekly (Opus)', '7d O')
    if (!windows.length && typeof info.utilization === 'number') {
      const kind = String(info.rateLimitType || 'five_hour')
      windows.push({
        label: kind.includes('seven') ? 'Weekly window' : '5-hour window',
        shortLabel: kind.includes('seven') ? '7d' : '5h',
        used: Math.max(0, Number(info.utilization) || 0),
        resets: Number(info.resetsAt) || 0,
        severity: severityFor(Number(info.utilization) || 0, String(info.status || '')),
      })
    }

    let overage: OverageInfo | null = null
    if (info.isUsingOverage === true) {
      overage = { label: 'Using overage', tone: 'warn', active: true, resets: Number(info.overageResetsAt) || 0 }
    } else if (info.overageStatus === 'allowed') {
      overage = { label: 'Extra usage enabled', tone: 'good', resets: Number(info.overageResetsAt) || 0 }
    } else if (info.overageStatus === 'rejected') {
      const reason = String(info.overageDisabledReason || '')
      overage = {
        label: formatClaudeOverageReason(reason),
        tone: reason === 'out_of_credits' || reason === 'spend_limit_reached' ? 'warn' : '',
        resets: Number(info.overageResetsAt) || 0,
      }
    }

    const alert = info.status === 'rejected' ? 'Rate limit reached' : ''
    if (!windows.length && !overage && !alert) return null
    return { seatId, name, plan, at: Number(rec?.at) || 0, windows, overage, alert }
  }

  if (seatId === 'codex') {
    const info = rec?.info
    if (!info || typeof info !== 'object') {
      if (seat?.installed && !seat.hidden && seat.auth?.state === 'ok') {
        return { seatId, name, plan: 'Codex', at: 0, windows: [], overage: null, alert: '', needsCheck: true }
      }
      return null
    }
    const windows: LimitWindow[] = []
    for (const key of ['primary', 'secondary'] as const) {
      const w = info[key]
      if (!w || typeof w !== 'object') continue
      const mins = Number(w.window_minutes) || 0
      const label =
        mins >= 10080
          ? 'Weekly window'
          : mins >= 1440
            ? `${Math.round(mins / 1440)}-day window`
            : `${Math.max(1, Math.round(mins / 60))}-hour window`
      const shortLabel = mins >= 10080 ? '7d' : mins >= 1440 ? `${Math.round(mins / 1440)}d` : `${Math.max(1, Math.round(mins / 60))}h`
      const used = Math.max(0, (Number(w.used_percent) || 0) / 100)
      windows.push({
        label,
        shortLabel,
        used,
        resets: Number(w.resets_at) || 0,
        severity: severityFor(used),
      })
    }

    let overage: OverageInfo | null = null
    const cr = info.credits
    if (cr && typeof cr === 'object') {
      const balNum = Number(cr.balance)
      if (cr.unlimited) {
        overage = { label: 'Unlimited credits', tone: 'good' }
      } else if (cr.has_credits || (Number.isFinite(balNum) && balNum > 0)) {
        overage = { label: `Extra credits: ${cr.balance}`, tone: 'good' }
      } else {
        overage = { label: 'No extra credits', tone: '' }
      }
    }

    let alert = ''
    if (info.rate_limit_reached_type) alert = `Rate limit reached (${String(info.rate_limit_reached_type).replace(/_/g, ' ')})`
    else if (info.spend_control_reached) alert = 'Spend control cap reached'

    if (!windows.length && !overage && !alert) return null
    return {
      seatId,
      name,
      plan: formatPlanWord(String(info.plan_type || '')),
      at: Number(rec?.at) || 0,
      windows,
      overage,
      alert,
    }
  }

  if (seatId === 'copilot') {
    const info = rec?.info
    if (!info || typeof info !== 'object') {
      if (seat?.installed && !seat.hidden && seat.auth?.state === 'ok') {
        return { seatId, name, plan: 'Copilot', at: 0, windows: [], overage: null, alert: '', needsCheck: true }
      }
      return null
    }
    const prem = info.premium
    if (!prem || typeof prem !== 'object') return null
    const windows: LimitWindow[] = []
    const resets = Number(info.reset_at) || 0
    const unlimited = !!prem.unlimited
    const ent = Number(prem.entitlement) || 0
    const rem = Number(prem.remaining) || 0
    const creditsUsed = Number(prem.credits_used) || 0
    if (unlimited) {
      windows.push({
        label: 'Premium requests',
        shortLabel: 'Prem',
        used: null,
        detail: creditsUsed > 0 ? `${creditsUsed.toLocaleString()} used · Unlimited` : 'Unlimited',
        resets,
        severity: '',
      })
    } else {
      const pctRem = Number(prem.percent_remaining)
      const used = Number.isFinite(pctRem) ? Math.max(0, Math.min(1, (100 - pctRem) / 100)) : ent > 0 ? Math.max(0, (ent - rem) / ent) : 0
      const usedCount = ent > 0 ? Math.max(0, ent - rem) : creditsUsed
      windows.push({
        label: 'Premium requests',
        shortLabel: 'Prem',
        used,
        detail: ent > 0 ? `${usedCount.toLocaleString()} / ${ent.toLocaleString()}` : undefined,
        resets,
        severity: severityFor(used),
      })
    }

    const ovCount = Number(prem.overage_count) || 0
    const ovAllowed = !!prem.overage_permitted
    const overage: OverageInfo =
      ovCount > 0
        ? { label: `Overage: ${ovCount} req`, tone: 'warn', active: true }
        : ovAllowed
          ? { label: 'Overages permitted (0)', tone: 'good' }
          : { label: 'Overages disabled', tone: '' }

    return {
      seatId,
      name,
      plan: formatPlanWord(String(info.plan || '')),
      at: Number(rec?.at) || 0,
      windows,
      overage,
      alert: '',
    }
  }

  if (seatId === 'antigravity') {
    const info = rec?.info
    if (!info || typeof info !== 'object') {
      if (seat?.installed && !seat.hidden && seat.auth?.state === 'ok') {
        return {
          seatId,
          name,
          plan: 'Antigravity',
          at: 0,
          windows: [],
          overage: null,
          alert: '',
          needsCheck: true,
        }
      }
      return null
    }
    const windows: LimitWindow[] = []
    const buckets = Array.isArray(info.buckets) ? info.buckets : []
    for (const b of buckets) {
      const used = Number(b.used_fraction)
      if (!Number.isFinite(used)) continue
      const clamped = Math.max(0, Math.min(1, used))
      const bid = String(b.id || '')
      const shortLabel = bid === 'gemini-5h' ? '5h' : bid === 'gemini-weekly' ? '7d' : bid === '3p-5h' ? '3P 5h' : bid === '3p-weekly' ? '3P 7d' : 'AGY'
      windows.push({
        label: String(b.label || bid || 'Quota'),
        shortLabel,
        used: clamped,
        resets: Number(b.reset_at) || 0,
        severity: severityFor(clamped),
      })
    }
    if (!windows.length) return null
    const credits = Number(info.credits) || 0
    const overage: OverageInfo | null = credits > 0 ? { label: `AI credits: ${credits.toLocaleString()}`, tone: 'good' } : null
    const alert = windows.some((w) => w.used !== null && w.used >= 0.999) ? 'Antigravity quota exhausted' : ''
    return {
      seatId,
      name,
      plan: String(info.plan || 'Antigravity'),
      at: Number(rec?.at) || 0,
      windows,
      overage,
      alert,
    }
  }

  if (seatId === 'gemini') {
    const info = rec?.info
    if (!info || typeof info !== 'object') {
      if (seat?.installed && !seat.hidden && seat.auth?.state === 'ok') {
        return {
          seatId,
          name,
          plan: seat.auth.detail?.includes('API') ? 'API key' : 'Google',
          at: 0,
          windows: [],
          overage: null,
          alert: '',
          needsCheck: true,
        }
      }
      return null
    }
    const windows: LimitWindow[] = []
    const buckets = Array.isArray(info.buckets) ? info.buckets : []
    for (const b of buckets) {
      const used = Number(b.used_fraction)
      if (!Number.isFinite(used)) continue
      const clamped = Math.max(0, Math.min(1, used))
      const remAmt = typeof b.remaining_amount === 'number' && b.remaining_amount > 0 ? `${b.remaining_amount.toLocaleString()} left` : undefined
      windows.push({
        label: String(b.label || b.model_id || 'Quota'),
        shortLabel: String(b.short || 'Gem'),
        used: clamped,
        detail: remAmt,
        resets: Number(b.reset_at) || 0,
        severity: severityFor(clamped),
      })
    }
    if (!windows.length) {
      windows.push({
        label: info.auth_mode === 'api_key' ? 'Billing mode' : 'Daily quota',
        shortLabel: 'Gem',
        used: null,
        detail: info.auth_mode === 'api_key' ? 'Pay-as-you-go API key' : 'Active (click Refresh)',
        resets: 0,
        severity: '',
      })
    }
    const credits = Number(info.credits) || 0
    const overage: OverageInfo | null =
      credits > 0
        ? { label: `AI credits: ${credits.toLocaleString()}`, tone: 'good' }
        : info.auth_mode === 'api_key'
          ? { label: 'API key billing', tone: '' }
          : null
    const alert = windows.some((w) => w.used !== null && w.used >= 0.999) ? 'Model quota exhausted' : ''
    return {
      seatId,
      name,
      plan: String(info.plan || (info.auth_mode === 'api_key' ? 'API key' : 'Google')),
      at: Number(rec?.at) || 0,
      windows,
      overage,
      alert,
    }
  }

  if (seatId === 'openrouter') {
    const info = rec?.info
    if (!info || typeof info !== 'object') {
      if (seat?.installed && !seat.hidden && seat.auth?.state === 'ok') {
        return { seatId, name, plan: 'API key', at: 0, windows: [], overage: null, alert: '', needsCheck: true }
      }
      return null
    }
    const windows: LimitWindow[] = []
    const fmtUsd = (n: number) => `$${n < 0.1 && n > 0 ? n.toFixed(3) : n.toFixed(2)}`
    const lim = typeof info.limit_usd === 'number' && info.limit_usd > 0 ? info.limit_usd : null
    const limRem = typeof info.limit_remaining === 'number' ? info.limit_remaining : null
    const credTot = typeof info.credits_total === 'number' && info.credits_total > 0 ? info.credits_total : null
    const credUsed = typeof info.credits_used === 'number' ? info.credits_used : 0
    const credRem = typeof info.credits_remaining === 'number' ? info.credits_remaining : null

    if (lim !== null) {
      const usedUsd = limRem !== null ? Math.max(0, lim - limRem) : Number(info.usage_usd) || 0
      const ratio = Math.max(0, Math.min(1, usedUsd / lim))
      windows.push({
        label: 'Key spend limit',
        shortLabel: 'OR',
        used: ratio,
        detail: `${fmtUsd(usedUsd)} / ${fmtUsd(lim)}`,
        resets: 0,
        severity: severityFor(ratio),
      })
    } else if (credTot !== null) {
      const ratio = Math.max(0, Math.min(1, credUsed / credTot))
      windows.push({
        label: 'Account credits',
        shortLabel: 'OR',
        used: ratio,
        detail: `${fmtUsd(credUsed)} / ${fmtUsd(credTot)}`,
        resets: 0,
        severity: severityFor(ratio),
      })
    } else {
      const usedUsd = Number(info.usage_usd) || 0
      windows.push({
        label: 'Total spend',
        shortLabel: 'OR',
        used: null,
        detail: fmtUsd(usedUsd),
        resets: 0,
        severity: '',
      })
    }
    const daily = Number(info.usage_daily) || 0
    const overage: OverageInfo | null =
      credRem !== null
        ? { label: `Remaining: ${fmtUsd(credRem)}${daily > 0 ? ` · ${fmtUsd(daily)} today` : ''}`, tone: credRem > 1 ? 'good' : 'warn' }
        : daily > 0
          ? { label: `Today: ${fmtUsd(daily)}`, tone: '' }
          : null
    const alert = credRem !== null && credRem <= 0.01 ? 'Out of OpenRouter credits' : ''
    return {
      seatId,
      name,
      plan: String(info.plan || 'Credits'),
      at: Number(rec?.at) || 0,
      windows,
      overage,
      alert,
    }
  }

  if (seatId === 'ollama') {
    if (!seat?.installed || seat.hidden) return null
    return {
      seatId,
      name: seat.name || 'Ollama',
      plan: 'Local',
      at: 0,
      windows: [{ label: 'Usage', shortLabel: 'Local', used: null, detail: 'Free · runs locally', resets: 0, severity: '' }],
      overage: null,
      alert: '',
    }
  }

  return null
}

export function windowsForSeatId(seatId: string): LimitWindow[] {
  return limitGroupFor(seatId)?.windows || []
}

export function allLimitGroups(): SeatLimitGroup[] {
  const order = ['claude', 'codex', 'antigravity', 'gemini', 'copilot', 'openrouter', 'ollama']
  const seen = new Set<string>()
  const out: SeatLimitGroup[] = []
  for (const id of [...order, ...Object.keys(state.limits || {})]) {
    if (seen.has(id)) continue
    seen.add(id)
    const g = limitGroupFor(id)
    if (g) out.push(g)
  }
  return out
}

export function resetText(unix: number): string {
  if (!unix) return ''
  const d = unix * 1000 - Date.now()
  if (d <= 0) return 'resets now'
  const h = d / 3_600_000
  if (h < 1) return 'resets in ' + Math.max(1, Math.round(d / 60_000)) + 'm'
  if (h < 48) return 'resets in ' + Math.round(h) + 'h'
  return 'resets in ' + Math.round(h / 24) + 'd'
}

export function limitsAge(at: number): string {
  if (!at) return ''
  const mins = Math.round((Date.now() - at) / 60_000)
  return mins < 2 ? 'just now' : mins < 90 ? `${mins}m ago` : `${Math.round(mins / 60)}h ago`
}
