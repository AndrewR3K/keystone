<script setup lang="ts">
// Offline-first, theme-aware interactive SVG charts for ```chart fenced blocks in chat.
// Zero external CDNs, zero eval, safe against malformed/streaming LLM JSON specs.
import { computed, reactive, ref } from 'vue'
import { copyText } from '../ui'
import Icon from './Icon.vue'

const props = defineProps<{ raw: string; title?: string; streaming?: boolean }>()

type ChartType = 'bar' | 'stacked_bar' | 'hbar' | 'line' | 'area' | 'pie' | 'donut' | 'scatter'
interface Pt {
  x: number
  y: number
  label?: string
}
interface Series {
  name: string
  color: string
  data: number[]
  points: Pt[]
}
interface Spec {
  type: ChartType
  title: string
  subtitle: string
  unit: string
  prefix: boolean
  labels: string[]
  series: Series[]
  xLabel: string
  yLabel: string
}

const PALETTE = [
  'var(--series-1, #ff671f)',
  'var(--series-2, #2f81f7)',
  'var(--series-3, #2ea043)',
  'var(--series-4, #a371f7)',
  '#e3b341',
  '#39c5cf',
  '#f85149',
  '#8b949e',
]

function normType(raw: unknown): ChartType {
  const s = String(raw || 'bar').trim().toLowerCase().replace(/[\s-]+/g, '_')
  if (s === 'stacked' || s === 'stacked_bar' || s === 'stacked_column' || s === 'stack') return 'stacked_bar'
  if (s === 'hbar' || s === 'horizontal' || s === 'horizontal_bar') return 'hbar'
  if (s === 'line' || s === 'spline') return 'line'
  if (s === 'area' || s === 'stacked_area') return 'area'
  if (s === 'pie') return 'pie'
  if (s === 'donut' || s === 'doughnut' || s === 'ring') return 'donut'
  if (s === 'scatter' || s === 'xy' || s === 'points') return 'scatter'
  return 'bar'
}

const parsed = computed<{ spec: Spec | null; error: string }>(() => {
  if (props.streaming) return { spec: null, error: '' }
  let v: any
  try {
    v = JSON.parse((props.raw || '').trim())
  } catch (e: any) {
    return { spec: null, error: e?.message || 'Invalid chart JSON' }
  }
  if (!v || typeof v !== 'object') return { spec: null, error: 'Chart spec must be a JSON object.' }

  const type = normType(v.type || v.chart || v.kind)
  const title = String(v.title || props.title || '').trim()
  const subtitle = String(v.subtitle || v.description || '').trim()
  const unit = String(v.unit || '').trim()
  const prefix = unit === '$' || unit === '€' || unit === '£' || unit === '¥'
  const xLabel = String(v.xLabel || v.x_label || '').trim()
  const yLabel = String(v.yLabel || v.y_label || '').trim()

  let labels: string[] = Array.isArray(v.labels)
    ? v.labels.map(String)
    : Array.isArray(v.categories)
      ? v.categories.map(String)
      : Array.isArray(v.x)
        ? v.x.map(String)
        : []

  const series: Series[] = []
  const toNum = (x: unknown) => {
    const n = Number(x)
    return Number.isFinite(n) ? n : 0
  }

  if (Array.isArray(v.series) && v.series.length) {
    v.series.forEach((s: any, idx: number) => {
      if (!s || typeof s !== 'object') return
      const name = String(s.name || s.label || `Series ${idx + 1}`)
      const color = typeof s.color === 'string' && /^#[0-9a-f]{3,8}$/i.test(s.color.trim()) ? s.color.trim() : PALETTE[idx % PALETTE.length]
      const rawArr = Array.isArray(s.data) ? s.data : Array.isArray(s.values) ? s.values : Array.isArray(s.points) ? s.points : []
      if (type === 'scatter') {
        const points: Pt[] = rawArr.map((p: any, i: number) => {
          if (Array.isArray(p)) return { x: toNum(p[0]), y: toNum(p[1]), label: p[2] ? String(p[2]) : '' }
          if (p && typeof p === 'object') return { x: toNum(p.x), y: toNum(p.y), label: p.label ? String(p.label) : '' }
          return { x: i, y: toNum(p), label: '' }
        })
        series.push({ name, color, data: points.map((p) => p.y), points })
      } else {
        const data = rawArr.map((item: any) => {
          if (item && typeof item === 'object') {
            return toNum(item.y ?? item.value ?? item.v ?? 0)
          }
          return toNum(item)
        })
        if (!labels.length && rawArr.length && rawArr[0] && typeof rawArr[0] === 'object') {
          labels = rawArr.map((item: any, i: number) => String(item.label ?? item.name ?? item.x ?? i + 1))
        }
        series.push({ name, color, data, points: [] })
      }
    })
  } else if (Array.isArray(v.data) && v.data.length) {
    if (v.data[0] && typeof v.data[0] === 'object' && !Array.isArray(v.data[0])) {
      if (type === 'scatter') {
        const points: Pt[] = v.data.map((d: any) => ({
          x: toNum(d.x),
          y: toNum(d.y ?? d.value),
          label: d.label || d.name || '',
        }))
        series.push({ name: title || 'Points', color: PALETTE[0], data: points.map((p) => p.y), points })
      } else {
        labels = v.data.map((d: any, i: number) => String(d.label ?? d.name ?? d.category ?? d.x ?? i + 1))
        const vals = v.data.map((d: any) => toNum(d.value ?? d.y ?? d.count ?? d.v ?? 0))
        series.push({ name: String(v.seriesName || title || 'Value'), color: PALETTE[0], data: vals, points: [] })
      }
    } else if (type === 'scatter' && Array.isArray(v.data[0])) {
      const points: Pt[] = v.data.map((p: any) => ({ x: toNum(p[0]), y: toNum(p[1]), label: p[2] ? String(p[2]) : '' }))
      series.push({ name: title || 'Points', color: PALETTE[0], data: points.map((p) => p.y), points })
    } else {
      series.push({ name: String(v.seriesName || title || 'Value'), color: PALETTE[0], data: v.data.map(toNum), points: [] })
    }
  } else if (Array.isArray(v.values) && v.values.length) {
    series.push({ name: String(v.seriesName || title || 'Value'), color: PALETTE[0], data: v.values.map(toNum), points: [] })
  }

  if (!series.length) return { spec: null, error: 'Chart spec needs a non-empty `series` or `data` array.' }

  if (type !== 'scatter') {
    const maxLen = Math.max(labels.length, ...series.map((s) => s.data.length))
    while (labels.length < maxLen) labels.push(String(labels.length + 1))
    for (const s of series) {
      while (s.data.length < maxLen) s.data.push(0)
    }
  }

  return { spec: { type, title, subtitle, unit, prefix, labels, series, xLabel, yLabel }, error: '' }
})

const viewMode = ref<'chart' | 'table' | 'json'>('chart')
const hiddenSeries = reactive<Record<number, boolean>>({})
const hoverIdx = ref<number | null>(null)
const hoverTip = ref<{ x: number; y: number; title: string; rows: { name: string; color: string; value: string }[] } | null>(null)

const spec = computed(() => parsed.value.spec)
const activeSeries = computed(() => {
  const s = spec.value
  if (!s) return []
  return s.series.map((ser, idx) => ({ ser, idx })).filter((x) => !hiddenSeries[x.idx])
})

function fmtVal(n: number): string {
  const s = spec.value
  const abs = Math.abs(n)
  const core =
    abs >= 1e9
      ? (n / 1e9).toFixed(2) + 'B'
      : abs >= 1e6
        ? (n / 1e6).toFixed(2) + 'M'
        : abs >= 1e4
          ? (n / 1e3).toFixed(1) + 'k'
          : Number.isInteger(n)
            ? n.toLocaleString()
            : n.toFixed(Math.abs(n) < 10 ? 2 : 1).replace(/\.?0+$/, '')
  if (!s?.unit) return core
  return s.prefix ? (n < 0 ? `-${s.unit}${core.slice(1)}` : `${s.unit}${core}`) : `${core} ${s.unit}`
}

function niceBounds(minRaw: number, maxRaw: number): { min: number; max: number; ticks: number[] } {
  let lo = Math.min(0, minRaw)
  let hi = Math.max(0, maxRaw)
  if (hi === lo) hi = lo + 1
  const span = hi - lo
  const mag = Math.pow(10, Math.floor(Math.log10(span)))
  const norm = span / mag
  const step = (norm <= 1.5 ? 0.25 : norm <= 3 ? 0.5 : norm <= 7 ? 1 : 2) * mag
  lo = Math.floor(lo / step) * step
  hi = Math.ceil(hi / step) * step
  const ticks: number[] = []
  for (let i = 0; i <= 4; i++) {
    ticks.push(lo + ((hi - lo) * i) / 4)
  }
  return { min: lo, max: hi, ticks }
}

// Geometry for vertical bar / stacked / line / area
const W = 640
const H = 260
const PAD = { t: 18, r: 20, b: 36, l: 58 }
const PW = W - PAD.l - PAD.r
const PH = H - PAD.t - PAD.b

const cartesian = computed(() => {
  const s = spec.value
  const list = activeSeries.value
  if (!s || !list.length || s.type === 'pie' || s.type === 'donut' || s.type === 'hbar' || s.type === 'scatter') return null
  const n = Math.max(1, s.labels.length)
  let lo = 0
  let hi = 0
  if (s.type === 'stacked_bar') {
    for (let i = 0; i < n; i++) {
      let pos = 0
      let neg = 0
      for (const { ser } of list) {
        const v = ser.data[i] || 0
        if (v >= 0) pos += v
        else neg += v
      }
      if (pos > hi) hi = pos
      if (neg < lo) lo = neg
    }
  } else {
    for (const { ser } of list) {
      for (const v of ser.data) {
        if (v > hi) hi = v
        if (v < lo) lo = v
      }
    }
  }
  const b = niceBounds(lo, hi)
  const yOf = (val: number) => PAD.t + PH - ((val - b.min) / Math.max(1e-9, b.max - b.min)) * PH
  const xStep = s.type === 'line' || s.type === 'area' ? (n > 1 ? PW / (n - 1) : 0) : PW / n
  const xCenter = (i: number) => (s.type === 'line' || s.type === 'area' ? (n > 1 ? PAD.l + i * xStep : PAD.l + PW / 2) : PAD.l + (i + 0.5) * xStep)
  const yZero = yOf(0)

  const linePaths = list.map(({ ser, idx }) => {
    const pts = ser.data.map((v, i) => ({ x: xCenter(i), y: yOf(v), v }))
    const d = pts.map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ')
    const areaD = pts.length ? `${d} L${pts[pts.length - 1].x.toFixed(1)},${yZero.toFixed(1)} L${pts[0].x.toFixed(1)},${yZero.toFixed(1)} Z` : ''
    return { idx, name: ser.name, color: ser.color, pts, d, areaD }
  })

  const bars: { key: string; x: number; y: number; w: number; h: number; color: string; i: number }[] = []
  if (s.type === 'bar') {
    const slotW = xStep * 0.72
    const bw = Math.max(2, slotW / list.length - (list.length > 1 ? 2 : 0))
    for (let i = 0; i < n; i++) {
      const startX = PAD.l + i * xStep + (xStep - slotW) / 2
      list.forEach(({ ser, idx }, si) => {
        const v = ser.data[i] || 0
        const yV = yOf(v)
        bars.push({
          key: `${idx}-${i}`,
          x: startX + si * (bw + (list.length > 1 ? 2 : 0)),
          y: Math.min(yV, yZero),
          w: bw,
          h: Math.max(1.5, Math.abs(yZero - yV)),
          color: ser.color,
          i,
        })
      })
    }
  } else if (s.type === 'stacked_bar') {
    const bw = Math.max(4, Math.min(54, xStep * 0.62))
    for (let i = 0; i < n; i++) {
      let accPos = 0
      let accNeg = 0
      list.forEach(({ ser, idx }) => {
        const v = ser.data[i] || 0
        const y0 = yOf(v >= 0 ? accPos : accNeg)
        const y1 = yOf(v >= 0 ? (accPos += v) : (accNeg += v))
        bars.push({
          key: `${idx}-${i}`,
          x: xCenter(i) - bw / 2,
          y: Math.min(y0, y1),
          w: bw,
          h: Math.max(1, Math.abs(y1 - y0)),
          color: ser.color,
          i,
        })
      })
    }
  }

  const labelStep = Math.max(1, Math.ceil(n / 10))
  return { n, bounds: b, yOf, xCenter, xStep, yZero, linePaths, bars, labelStep }
})

const hbarData = computed(() => {
  const s = spec.value
  const list = activeSeries.value
  if (!s || s.type !== 'hbar' || !list.length) return null
  const first = list[0].ser
  const rows = s.labels.map((label, i) => ({
    label,
    val: first.data[i] || 0,
    color: s.series.length === 1 ? PALETTE[i % PALETTE.length] : first.color,
    i,
  }))
  const max = Math.max(1e-9, ...rows.map((r) => Math.abs(r.val)))
  return { rows, max, seriesName: first.name }
})

const pieData = computed(() => {
  const s = spec.value
  const list = activeSeries.value
  if (!s || (s.type !== 'pie' && s.type !== 'donut') || !list.length) return null
  const first = list[0].ser
  const items = s.labels.map((label, i) => ({
    label,
    val: Math.max(0, first.data[i] || 0),
    color: PALETTE[i % PALETTE.length],
    i,
  }))
  const total = Math.max(1e-9, items.reduce((a, b) => a + b.val, 0))
  let ang = -Math.PI / 2
  const cx = 135
  const cy = 122
  const rOut = 92
  const rIn = s.type === 'donut' ? 54 : 0
  const slices = items.map((it) => {
    const frac = it.val / total
    const a0 = ang
    const a1 = ang + frac * Math.PI * 2
    ang = a1
    const large = frac > 0.5 ? 1 : 0
    if (frac >= 0.9999) {
      const d =
        rIn > 0
          ? `M${cx},${cy - rOut} A${rOut},${rOut} 0 1,1 ${cx - 0.01},${cy - rOut} Z M${cx},${cy - rIn} A${rIn},${rIn} 0 1,0 ${cx - 0.01},${cy - rIn} Z`
          : `M${cx},${cy - rOut} A${rOut},${rOut} 0 1,1 ${cx - 0.01},${cy - rOut} Z`
      return { ...it, frac, d }
    }
    const x0 = cx + Math.cos(a0) * rOut
    const y0 = cy + Math.sin(a0) * rOut
    const x1 = cx + Math.cos(a1) * rOut
    const y1 = cy + Math.sin(a1) * rOut
    const d =
      rIn > 0
        ? `M${x0.toFixed(2)},${y0.toFixed(2)} A${rOut},${rOut} 0 ${large},1 ${x1.toFixed(2)},${y1.toFixed(2)} L${(cx + Math.cos(a1) * rIn).toFixed(2)},${(cy + Math.sin(a1) * rIn).toFixed(2)} A${rIn},${rIn} 0 ${large},0 ${(cx + Math.cos(a0) * rIn).toFixed(2)},${(cy + Math.sin(a0) * rIn).toFixed(2)} Z`
        : `M${cx},${cy} L${x0.toFixed(2)},${y0.toFixed(2)} A${rOut},${rOut} 0 ${large},1 ${x1.toFixed(2)},${y1.toFixed(2)} Z`
    return { ...it, frac, d }
  })
  return { slices, total: items.reduce((a, b) => a + b.val, 0), cx, cy }
})

const scatterData = computed(() => {
  const s = spec.value
  const list = activeSeries.value
  if (!s || s.type !== 'scatter' || !list.length) return null
  const allPts = list.flatMap(({ ser }) => ser.points)
  if (!allPts.length) return null
  const xMin = Math.min(...allPts.map((p) => p.x))
  const xMax = Math.max(...allPts.map((p) => p.x))
  const yMin = Math.min(...allPts.map((p) => p.y))
  const yMax = Math.max(...allPts.map((p) => p.y))
  const xb = niceBounds(xMin, xMax)
  const yb = niceBounds(yMin, yMax)
  const xOf = (x: number) => PAD.l + ((x - xb.min) / Math.max(1e-9, xb.max - xb.min)) * PW
  const yOf = (y: number) => PAD.t + PH - ((y - yb.min) / Math.max(1e-9, yb.max - yb.min)) * PH
  const groups = list.map(({ ser, idx }) => ({
    idx,
    name: ser.name,
    color: ser.color,
    pts: ser.points.map((p, pi) => ({ ...p, sx: xOf(p.x), sy: yOf(p.y), pi })),
  }))
  return { xb, yb, xOf, yOf, groups }
})

function showCartTip(i: number) {
  const s = spec.value
  const c = cartesian.value
  if (!s || !c) return
  hoverIdx.value = i
  const rows = activeSeries.value.map(({ ser }) => ({
    name: ser.name,
    color: ser.color,
    value: fmtVal(ser.data[i] || 0),
  }))
  hoverTip.value = { x: (c.xCenter(i) / W) * 100, y: 8, title: s.labels[i] || String(i + 1), rows }
}
function clearTip() {
  hoverIdx.value = null
  hoverTip.value = null
}

function csvText(): string {
  const s = spec.value
  if (!s) return ''
  if (s.type === 'scatter') {
    const lines = ['series,x,y,label']
    for (const ser of s.series) for (const p of ser.points) lines.push(`${JSON.stringify(ser.name)},${p.x},${p.y},${JSON.stringify(p.label || '')}`)
    return lines.join('\n')
  }
  const head = ['label', ...s.series.map((x) => x.name)].join(',')
  const rows = s.labels.map((lbl, i) => [JSON.stringify(lbl), ...s.series.map((x) => x.data[i] ?? '')].join(','))
  return [head, ...rows].join('\n')
}
</script>

<template>
  <div class="chart-card panel">
    <header class="cb-bar small">
      <span class="chip accent">Chart</span>
      <strong v-if="spec?.title || title" class="cb-title truncate">{{ spec?.title || title }}</strong>
      <span class="grow"></span>
      <template v-if="!streaming && spec">
        <button type="button" class="btn sm quiet" :class="{ on: viewMode === 'chart' }" @click="viewMode = 'chart'">Chart</button>
        <button type="button" class="btn sm quiet" :class="{ on: viewMode === 'table' }" @click="viewMode = 'table'">Table</button>
        <button type="button" class="btn sm quiet" :class="{ on: viewMode === 'json' }" @click="viewMode = 'json'">JSON</button>
        <button type="button" v-tip="'Copy data as CSV'" class="icon-btn" aria-label="Copy CSV" @click="copyText(csvText(), 'Copied as CSV')">
          <Icon name="copy" :size="13" />
        </button>
      </template>
    </header>

    <div v-if="streaming" class="cb-msg small faint">
      <span class="spin sm"></span> Building chart…
    </div>
    <div v-else-if="parsed.error" class="cb-err small">
      <p class="muted">Couldn't render chart: {{ parsed.error }}</p>
      <pre class="cb-code mono"><code>{{ raw }}</code></pre>
    </div>
    <div v-else-if="spec && viewMode === 'json'">
      <pre class="cb-code mono"><code>{{ raw }}</code></pre>
    </div>
    <div v-else-if="spec && viewMode === 'table'" class="cb-tablewrap">
      <table v-if="spec.type !== 'scatter'" class="tbl num">
        <thead>
          <tr>
            <th>Label</th>
            <th v-for="(ser, idx) in spec.series" :key="idx" class="r">{{ ser.name }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="(lbl, i) in spec.labels" :key="i">
            <td>{{ lbl }}</td>
            <td v-for="(ser, idx) in spec.series" :key="idx" class="r">{{ fmtVal(ser.data[i] || 0) }}</td>
          </tr>
        </tbody>
      </table>
      <table v-else class="tbl num">
        <thead>
          <tr>
            <th>Series</th>
            <th class="r">X</th>
            <th class="r">Y</th>
            <th>Label</th>
          </tr>
        </thead>
        <tbody>
          <template v-for="(ser, idx) in spec.series" :key="idx">
            <tr v-for="(p, pi) in ser.points" :key="`${idx}-${pi}`">
              <td>{{ ser.name }}</td>
              <td class="r">{{ p.x }}</td>
              <td class="r">{{ fmtVal(p.y) }}</td>
              <td>{{ p.label || '' }}</td>
            </tr>
          </template>
        </tbody>
      </table>
    </div>

    <div v-else-if="spec" class="cb-body">
      <p v-if="spec.subtitle" class="cb-sub small muted">{{ spec.subtitle }}</p>

      <!-- Bar / Stacked Bar / Line / Area -->
      <div v-if="cartesian" class="cb-stage" @mouseleave="clearTip">
        <svg :viewBox="`0 0 ${W} ${H}`" class="cb-svg" role="img" :aria-label="spec.title || 'Chart'">
          <g v-for="(tk, ti) in cartesian.bounds.ticks" :key="ti">
            <line :x1="PAD.l" :x2="W - PAD.r" :y1="cartesian.yOf(tk)" :y2="cartesian.yOf(tk)" class="cb-grid" />
            <text :x="PAD.l - 8" :y="cartesian.yOf(tk) + 4" text-anchor="end" class="cb-tick">{{ fmtVal(tk) }}</text>
          </g>
          <line :x1="PAD.l" :x2="W - PAD.r" :y1="cartesian.yZero" :y2="cartesian.yZero" class="cb-axis" />

          <!-- Bars -->
          <rect
            v-for="b in cartesian.bars"
            :key="b.key"
            :x="b.x"
            :y="b.y"
            :width="b.w"
            :height="b.h"
            rx="3"
            :fill="b.color"
            :opacity="hoverIdx === null || hoverIdx === b.i ? 0.92 : 0.35"
            class="cb-bar-el"
          />

          <!-- Area / Line -->
          <template v-if="spec.type === 'line' || spec.type === 'area'">
            <template v-if="spec.type === 'area'">
              <path v-for="lp in cartesian.linePaths" :key="'a' + lp.idx" :d="lp.areaD" :fill="lp.color" opacity="0.16" />
            </template>
            <path v-for="lp in cartesian.linePaths" :key="'l' + lp.idx" :d="lp.d" fill="none" :stroke="lp.color" stroke-width="2.4" stroke-linejoin="round" stroke-linecap="round" />
            <template v-for="lp in cartesian.linePaths" :key="'p' + lp.idx">
              <circle
                v-for="(pt, pi) in lp.pts"
                :key="pi"
                :cx="pt.x"
                :cy="pt.y"
                :r="hoverIdx === pi ? 5 : 3.2"
                :fill="lp.color"
                class="cb-pt"
              />
            </template>
          </template>

          <!-- X labels -->
          <text
            v-for="(lbl, i) in spec.labels"
            v-show="i % cartesian.labelStep === 0 || i === spec.labels.length - 1"
            :key="'x' + i"
            :x="cartesian.xCenter(i)"
            :y="H - 12"
            text-anchor="middle"
            class="cb-tick"
          >
            {{ lbl.length > 14 ? lbl.slice(0, 12) + '…' : lbl }}
          </text>

          <!-- Invisible hover columns -->
          <rect
            v-for="(_, i) in spec.labels"
            :key="'h' + i"
            :x="spec.type === 'line' || spec.type === 'area' ? cartesian.xCenter(i) - Math.max(12, cartesian.xStep / 2) : PAD.l + i * cartesian.xStep"
            :y="PAD.t"
            :width="Math.max(18, cartesian.xStep)"
            :height="PH"
            fill="transparent"
            @mouseenter="showCartTip(i)"
          />
        </svg>

        <div v-if="hoverTip" class="cb-tip panel small" :style="hoverTip.x > 62 ? { right: 100 - hoverTip.x + 2 + '%' } : { left: hoverTip.x + 2 + '%' }">
          <strong>{{ hoverTip.title }}</strong>
          <div v-for="(r, ri) in hoverTip.rows" :key="ri" class="cb-tip-row num">
            <i :style="{ background: r.color }"></i>
            <span>{{ r.name }}</span>
            <span>{{ r.value }}</span>
          </div>
        </div>
      </div>

      <!-- Horizontal Bar -->
      <div v-else-if="hbarData" class="cb-hbar">
        <div v-for="row in hbarData.rows" :key="row.i" class="cb-hb-row">
          <div class="cb-hb-top small">
            <span class="truncate">{{ row.label }}</span>
            <strong class="num">{{ fmtVal(row.val) }}</strong>
          </div>
          <div class="cb-hb-track">
            <div class="cb-hb-fill" :style="{ width: Math.max(1.5, (Math.abs(row.val) / hbarData.max) * 100) + '%', background: row.color }"></div>
          </div>
        </div>
      </div>

      <!-- Pie / Donut -->
      <div v-else-if="pieData" class="cb-pie-wrap" @mouseleave="clearTip">
        <svg viewBox="0 0 270 244" class="cb-pie-svg" role="img" :aria-label="spec.title || 'Chart'">
          <path
            v-for="sl in pieData.slices"
            :key="sl.i"
            :d="sl.d"
            :fill="sl.color"
            :opacity="hoverIdx === null || hoverIdx === sl.i ? 0.94 : 0.4"
            class="cb-slice"
            @mouseenter="hoverIdx = sl.i"
          />
          <template v-if="spec.type === 'donut'">
            <text :x="pieData.cx" :y="pieData.cy - 2" text-anchor="middle" class="cb-donut-val num">{{ fmtVal(pieData.total) }}</text>
            <text :x="pieData.cx" :y="pieData.cy + 14" text-anchor="middle" class="cb-tick">Total</text>
          </template>
        </svg>
        <div class="cb-pie-legend">
          <div
            v-for="sl in pieData.slices"
            :key="sl.i"
            class="cb-pl-row small"
            :class="{ hot: hoverIdx === sl.i }"
            @mouseenter="hoverIdx = sl.i"
          >
            <i :style="{ background: sl.color }"></i>
            <span class="truncate">{{ sl.label }}</span>
            <span class="num muted">{{ (sl.frac * 100).toFixed(1) }}%</span>
            <strong class="num">{{ fmtVal(sl.val) }}</strong>
          </div>
        </div>
      </div>

      <!-- Scatter -->
      <div v-else-if="scatterData" class="cb-stage" @mouseleave="clearTip">
        <svg :viewBox="`0 0 ${W} ${H}`" class="cb-svg" role="img" :aria-label="spec.title || 'Scatter plot'">
          <g v-for="(tk, ti) in scatterData.yb.ticks" :key="'y' + ti">
            <line :x1="PAD.l" :x2="W - PAD.r" :y1="scatterData.yOf(tk)" :y2="scatterData.yOf(tk)" class="cb-grid" />
            <text :x="PAD.l - 8" :y="scatterData.yOf(tk) + 4" text-anchor="end" class="cb-tick">{{ fmtVal(tk) }}</text>
          </g>
          <g v-for="(tk, ti) in scatterData.xb.ticks" :key="'x' + ti">
            <text :x="scatterData.xOf(tk)" :y="H - 12" text-anchor="middle" class="cb-tick">{{ tk.toFixed(1).replace(/\.0$/, '') }}</text>
          </g>
          <g v-for="g in scatterData.groups" :key="g.idx">
            <circle
              v-for="p in g.pts"
              :key="p.pi"
              :cx="p.sx"
              :cy="p.sy"
              r="5"
              :fill="g.color"
              opacity="0.86"
              class="cb-pt"
              @mouseenter="hoverTip = { x: (p.sx / W) * 100, y: 8, title: p.label || g.name, rows: [{ name: spec.xLabel || 'X', color: g.color, value: String(p.x) }, { name: spec.yLabel || 'Y', color: g.color, value: fmtVal(p.y) }] }"
            />
          </g>
        </svg>
        <div v-if="hoverTip" class="cb-tip panel small" :style="hoverTip.x > 62 ? { right: 100 - hoverTip.x + 2 + '%' } : { left: hoverTip.x + 2 + '%' }">
          <strong>{{ hoverTip.title }}</strong>
          <div v-for="(r, ri) in hoverTip.rows" :key="ri" class="cb-tip-row num">
            <i :style="{ background: r.color }"></i>
            <span>{{ r.name }}</span>
            <span>{{ r.value }}</span>
          </div>
        </div>
      </div>

      <!-- Interactive series legend -->
      <div v-if="spec.series.length > 1 && spec.type !== 'pie' && spec.type !== 'donut' && spec.type !== 'hbar'" class="cb-legend small">
        <button
          v-for="(ser, idx) in spec.series"
          :key="idx"
          type="button"
          class="cb-lg-btn"
          :class="{ off: !!hiddenSeries[idx] }"
          :aria-pressed="!hiddenSeries[idx]"
          @click="hiddenSeries[idx] = !hiddenSeries[idx]"
        >
          <i :style="{ background: ser.color }"></i>
          <span>{{ ser.name }}</span>
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.chart-card {
  overflow: hidden;
  border-radius: var(--r-md);
  background: var(--surface);
}
.cb-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  border-bottom: 1px solid var(--line);
  background: var(--sunken);
}
.cb-title {
  font-size: 12.5px;
  color: var(--ink);
}
.cb-bar .btn.on {
  background: var(--selected);
  color: var(--ink);
}
.grow {
  flex: 1;
}
.cb-msg {
  padding: 18px 16px;
  display: flex;
  align-items: center;
  gap: 8px;
}
.cb-err {
  padding: 12px 14px;
  display: grid;
  gap: 8px;
}
.cb-code {
  margin: 0;
  padding: 12px 14px;
  max-height: 320px;
  overflow: auto;
  font-size: 12px;
  line-height: 1.5;
  background: var(--surface);
}
.cb-tablewrap {
  max-height: 320px;
  overflow: auto;
  padding: 4px 10px 10px;
}
.cb-body {
  padding: 12px 14px;
  display: grid;
  gap: 10px;
}
.cb-sub {
  margin: 0;
}
.cb-stage {
  position: relative;
}
.cb-svg {
  width: 100%;
  height: auto;
  display: block;
}
.cb-grid {
  stroke: var(--grid, var(--line));
  stroke-width: 1;
}
.cb-axis {
  stroke: var(--line-strong, var(--line));
  stroke-width: 1.2;
}
.cb-tick {
  fill: var(--ink-3, var(--ink-2));
  font-size: 10.5px;
  font-family: inherit;
}
.cb-bar-el,
.cb-pt,
.cb-slice {
  transition: opacity 140ms ease;
}
.cb-tip {
  position: absolute;
  top: 6px;
  z-index: 4;
  padding: 7px 10px;
  background: var(--raised, var(--surface));
  border: 1px solid var(--line-strong, var(--line));
  box-shadow: var(--shadow);
  pointer-events: none;
  min-width: 130px;
  display: grid;
  gap: 3px;
}
.cb-tip-row {
  display: grid;
  grid-template-columns: 9px 1fr auto;
  gap: 6px;
  align-items: center;
}
.cb-tip-row i,
.cb-lg-btn i,
.cb-pl-row i {
  width: 9px;
  height: 9px;
  border-radius: 2px;
  display: inline-block;
  flex: none;
}
.cb-hbar {
  display: grid;
  gap: 9px;
}
.cb-hb-top {
  display: flex;
  justify-content: space-between;
  gap: 10px;
  margin-bottom: 3px;
}
.cb-hb-track {
  height: 8px;
  border-radius: 999px;
  background: var(--sunken);
  overflow: hidden;
}
.cb-hb-fill {
  height: 100%;
  border-radius: 999px;
  transition: width 240ms ease;
}
.cb-pie-wrap {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: center;
  gap: 18px;
}
.cb-pie-svg {
  width: 240px;
  max-width: 100%;
  height: auto;
  flex: none;
}
.cb-donut-val {
  fill: var(--ink);
  font-size: 16px;
  font-weight: 700;
}
.cb-pie-legend {
  display: grid;
  gap: 6px;
  min-width: 180px;
  flex: 1;
}
.cb-pl-row {
  display: grid;
  grid-template-columns: 10px 1fr auto auto;
  gap: 8px;
  align-items: center;
  padding: 3px 6px;
  border-radius: var(--r-sm);
}
.cb-pl-row.hot {
  background: var(--hover);
}
.cb-legend {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.cb-lg-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 8px;
  border-radius: var(--r-sm);
  border: 1px solid var(--line);
  background: transparent;
  color: var(--ink-2);
  font-size: 12px;
  cursor: pointer;
}
.cb-lg-btn:hover {
  background: var(--hover);
  color: var(--ink);
}
.cb-lg-btn.off {
  opacity: 0.45;
  text-decoration: line-through;
}
</style>
