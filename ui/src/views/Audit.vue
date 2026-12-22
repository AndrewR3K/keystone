<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { api, qs } from '../api'
import { state, go, openSettings, toast, addProject, selectProject } from '../store'
import { openMenu, copyText, onAct } from '../ui'
import { tokens, money, pct, shortModel } from '../format'
import Icon from '../components/Icon.vue'

const days = ref(Number(localStorage.getItem('ks.audit.days') || 30))
const provider = ref(localStorage.getItem('ks.audit.provider') || 'all')
const rep = ref<any>(null)
const loading = ref(false)
const status = ref<any>(null)
let poll = 0

async function load() {
  loading.value = true
  try {
    rep.value = await api.get('audit' + qs({ days: days.value, provider: provider.value }))
    status.value = rep.value.status
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    loading.value = false
  }
}
const scanning = ref(false)
async function scan(announce = false) {
  if (scanning.value) return
  scanning.value = true
  try {
    await api.post('audit/scan')
    watchScan(announce)
  } catch (e: any) {
    scanning.value = false
    toast(e.message, 'error')
  }
}
function watchScan(announce: boolean) {
  window.clearInterval(poll)
  poll = window.setInterval(async () => {
    try {
      status.value = await api.get('audit/status')
    } catch {
      return // engine briefly unreachable: keep polling
    }
    if (!status.value.running) {
      window.clearInterval(poll)
      scanning.value = false
      await load()
      if (announce) toast('Usage logs are up to date', 'success')
    }
  }, 500)
}
watch([days, provider], () => {
  localStorage.setItem('ks.audit.days', String(days.value))
  localStorage.setItem('ks.audit.provider', provider.value)
  load()
})
onMounted(async () => {
  await load()
  // Pick up anything written since the last scan; cheap when nothing changed.
  scan()
})
const offRescan = onAct('audit:rescan', () => scan(true))
onBeforeUnmount(() => {
  window.clearInterval(poll)
  offRescan()
})

// ---- right-click actions ---------------------------------------------------------------------
function csv(): string {
  if (!chart.value) return ''
  const keys = [...topModels.value, ...(chart.value.hasOther ? ['Other'] : [])]
  const head = ['day', ...keys.map((k) => shortModel(k)), 'total'].join(',')
  const lines = chart.value.cols.map((c) => [c.day, ...keys.map((k) => c.parts.find((p) => p.key === k)?.value || 0), c.total].join(','))
  return [head, ...lines].join('\n')
}
function chartMenu(e: MouseEvent) {
  openMenu(e, [
    { label: showTable.value ? 'Show chart' : 'Show as table', icon: showTable.value ? 'bars' : 'book', run: () => (showTable.value = !showTable.value) },
    { label: 'Copy data as CSV', icon: 'copy', run: () => copyText(csv(), 'Copied as CSV') },
  ])
}
function projectMenu(e: MouseEvent, path: string, name: string) {
  const known = state.projects.find((p) => p.path.toLowerCase() === (path || '').toLowerCase())
  openMenu(e, [
    known
      ? { label: 'Open in Workspace', icon: 'chat', run: () => (go('workspace'), selectProject(known.id)) }
      : { label: 'Add as a project', icon: 'folder-plus', disabled: !path, run: () => addProject(path).then(() => go('workspace'), (err) => toast(err.message, 'error')) },
    { sep: true },
    { label: 'Copy path', icon: 'copy', disabled: !path, run: () => copyText(path, 'Path copied') },
    { label: 'Copy name', icon: 'copy', run: () => copyText(name) },
  ])
}
function copyMenu(e: MouseEvent, items: [string, string][]) {
  openMenu(
    e,
    items.filter(([, v]) => v).map(([label, v]) => ({ label, icon: 'copy', run: () => copyText(v) })),
  )
}

const PROVIDER_LABEL: Record<string, string> = {
  all: 'All seats',
  claude: 'Claude Code',
  codex: 'Codex',
  antigravity: 'Antigravity',
  gemini: 'Gemini',
  copilot: 'Copilot',
  openrouter: 'OpenRouter',
  ollama: 'Ollama',
}
const seatTabs = computed(() => {
  const order = ['claude', 'codex', 'antigravity', 'gemini', 'copilot', 'openrouter', 'ollama']
  const configured = state.seats
    .filter((s) => s.kind !== 'tool' && !s.hidden && (s.installed || s.auth?.state === 'ok'))
    .map((s) => s.id)
  const seenInData = (rep.value?.providers || []).map((p: any) => String(p.provider || ''))
  const ids = new Set<string>(['claude', 'codex', ...configured, ...seenInData].filter(Boolean))
  const sorted = [...ids].sort((a, b) => {
    const ia = order.indexOf(a)
    const ib = order.indexOf(b)
    return (ia < 0 ? 99 : ia) - (ib < 0 ? 99 : ib) || a.localeCompare(b)
  })
  return ['all', ...sorted].map((id) => ({ id, label: PROVIDER_LABEL[id] || id }))
})

const isCost = computed(() => rep.value?.metric === 'cost')
const fmt = (v: number) => (isCost.value ? money(v) : tokens(v))
const hasCost = computed(() => (rep.value?.totals?.cost || 0) > 0)
const unpriced = computed<string[]>(() => (rep.value?.models || []).filter((m: any) => m.cost === null).map((m: any) => shortModel(m.model)))
const unpricedCount = computed(() => unpriced.value.length)
const unpricedNames = computed(() => {
  const u = unpriced.value
  return u.length <= 2 ? u.join(' and ') : `${u[0]}, ${u[1]} and ${u.length - 2} more`
})
const unit = computed(() => (isCost.value ? 'API-equivalent cost' : 'weighted tokens'))

// ---- chart: spend per day, stacked by model ------------------------------------------------
const SERIES = ['var(--series-1)', 'var(--series-2)', 'var(--series-3)', 'var(--series-4)']
const topModels = computed<string[]>(() => (rep.value?.models || []).slice(0, 4).map((m: any) => m.model))
function colorOf(model: string) {
  const i = topModels.value.indexOf(model)
  return i >= 0 ? SERIES[i] : 'var(--series-other)'
}
const chart = computed(() => {
  if (!rep.value) return null
  const byDay = new Map<string, Record<string, number>>()
  for (const r of rep.value.by_day) {
    const key = topModels.value.includes(r.model) ? r.model : 'Other'
    const d = byDay.get(r.day) || {}
    d[key] = (d[key] || 0) + r.value
    byDay.set(r.day, d)
  }
  const out: { day: string; parts: { key: string; value: number }[]; total: number }[] = []
  const start = new Date(rep.value.from + 'T00:00:00Z')
  const end = new Date()
  for (let d = new Date(start); d <= end; d.setUTCDate(d.getUTCDate() + 1)) {
    const day = d.toISOString().slice(0, 10)
    const rec = byDay.get(day) || {}
    const parts = [...topModels.value, 'Other'].filter((k) => rec[k] > 0).map((k) => ({ key: k, value: rec[k] }))
    out.push({ day, parts, total: parts.reduce((a, p) => a + p.value, 0) })
  }
  const max = Math.max(1e-9, ...out.map((o) => o.total))
  // Round the axis top up to a clean number.
  const mag = Math.pow(10, Math.floor(Math.log10(max)))
  const top = Math.ceil(max / mag) * mag
  const hasOther = out.some((o) => o.parts.some((p) => p.key === 'Other'))
  return { cols: out, top, ticks: [top, top / 2, 0], hasOther }
})
const hover = ref<{ i: number; x: number } | null>(null)
function dayLabel(day: string) {
  return new Date(day + 'T00:00:00Z').toLocaleDateString(undefined, { month: 'short', day: 'numeric', timeZone: 'UTC' })
}
const showTable = ref(false)

function share(v: number, list: any[], key = 'value') {
  const max = Math.max(1e-9, ...list.map((x) => x[key] || 0))
  return Math.max(0.5, (v / max) * 100) + '%'
}
const levelLabel: Record<string, string> = { high: 'High impact', medium: 'Worth fixing', good: 'Healthy' }
const levelClass: Record<string, string> = { high: 'bad', medium: 'warn', good: 'good' }
</script>

<template>
  <div class="page">
    <div class="page-inner view-in">
      <div class="page-head">
        <div>
          <h1>Spend audit</h1>
          <p>
            Where your tokens went across all accounts — from Claude Code &amp; Codex logs plus Keystone turns for every other configured provider. Nothing is uploaded.
          </p>
        </div>
        <div class="filters">
          <div class="seg" role="group" aria-label="Seat">
            <button v-for="t in seatTabs" :key="t.id" :aria-pressed="provider === t.id" @click="provider = t.id">
              {{ t.label }}
            </button>
          </div>
          <div class="seg" role="group" aria-label="Period">
            <button v-for="d in [7, 30, 90]" :key="d" :aria-pressed="days === d" @click="days = d">{{ d }} days</button>
          </div>
          <button v-tip.bottom="'Read any log files written since the last scan'" class="btn" :class="{ busy: scanning }" :disabled="scanning" @click="scan(true)">
            <span v-if="scanning" class="spin"></span><Icon v-else name="refresh" /> {{ scanning ? 'Scanning' : 'Rescan' }}
          </button>
        </div>
      </div>

      <Transition name="rise">
        <div v-if="status?.running && status.files_total" class="scanbar panel small" role="status">
          <span class="num">Reading {{ status.files_done }} of {{ status.files_total }} changed log files</span>
          <div class="track"><div class="fillbar live" :style="{ width: (status.bytes_done / Math.max(1, status.bytes_total)) * 100 + '%' }"></div></div>
        </div>
      </Transition>

      <!-- first load: the page's shape, before its numbers -->
      <div v-if="!rep" class="sk-audit" aria-label="Loading spend audit" role="status">
        <div class="tiles">
          <div v-for="i in 4" :key="i" class="tile panel"><span class="sk" style="width: 55%"></span><span class="sk" style="width: 42%; height: 30px; margin: 6px 0"></span><span class="sk" style="width: 78%"></span></div>
        </div>
        <span class="sk" style="width: 150px; height: 18px; margin-top: 30px"></span>
        <div class="findings"><span v-for="i in 3" :key="i" class="sk block" style="height: 132px"></span></div>
        <span class="sk block" style="height: 290px; margin-top: 26px"></span>
      </div>

      <div v-else-if="!rep.totals.requests" class="panel empty">
        <h3>No agent activity in this period</h3>
        <p>Keystone reads local logs for Claude Code (<code>~/.claude/projects</code>) and Codex (<code>~/.codex/sessions</code>), plus turns run inside Keystone for Antigravity, Gemini, Copilot, OpenRouter, and Ollama.</p>
        <div class="empty-act">
          <button v-if="days < 90" class="btn" @click="days = 90">Look at 90 days</button>
          <button class="btn" :disabled="scanning" @click="scan(true)"><Icon name="refresh" /> Rescan</button>
        </div>
      </div>

      <div v-else class="report" :class="{ stale: loading }">
        <!-- headline figures -->
        <div class="tiles">
          <div class="tile panel">
            <span class="k">{{ hasCost ? 'API-equivalent cost' : 'Weighted tokens' }}</span>
            <strong class="v">{{ hasCost ? money(rep.totals.cost) : tokens(rep.totals.weight) }}</strong>
            <span v-if="isCost" class="small muted">At list prices. Subscription seats are not billed per token.</span>
            <span v-else-if="hasCost" class="small muted">Priced models only. {{ unpricedNames }} {{ unpricedCount === 1 ? 'has' : 'have' }} no price set, so the charts below compare seats in weighted tokens.</span>
            <span v-else class="small muted">Cache reads count 0.1×, output 5×. Add prices in Seats and settings to see dollars.</span>
          </div>
          <div class="tile panel">
            <span class="k">Cache hit rate</span>
            <strong class="v">{{ pct(rep.totals.cache_hit, 1) }}</strong>
            <span class="small muted">{{ tokens(rep.totals.cache_read) }} read, {{ tokens(rep.totals.cache_write) }} written</span>
          </div>
          <div class="tile panel">
            <span class="k">Model requests</span>
            <strong class="v">{{ rep.totals.requests.toLocaleString() }}</strong>
            <span class="small muted">across {{ rep.totals.sessions }} sessions</span>
          </div>
          <div class="tile panel">
            <span class="k">Tokens processed</span>
            <strong class="v">{{ tokens(rep.totals.total) }}</strong>
            <span class="small muted">{{ tokens(rep.totals.input) }} fresh input, {{ tokens(rep.totals.output) }} output</span>
          </div>
        </div>

        <!-- findings -->
        <section class="block">
          <h2>What to change</h2>
          <div class="findings">
            <article v-for="f in rep.insights" :key="f.id" class="finding panel" :class="levelClass[f.level]">
              <span class="chip" :class="levelClass[f.level]"><Icon :name="f.level === 'good' ? 'success' : 'warn'" :size="12" /> {{ levelLabel[f.level] }}</span>
              <h3>{{ f.title }}</h3>
              <p class="muted">{{ f.detail }}</p>
              <p v-if="f.action" class="act">{{ f.action }}</p>
            </article>
          </div>
        </section>

        <!-- per day -->
        <section v-if="chart" class="block panel chart-card" @contextmenu="chartMenu">
          <header class="chart-head">
            <div>
              <h2>Spend per day</h2>
              <p class="small muted">{{ unit }}, stacked by model</p>
            </div>
            <div class="legend small">
              <span v-for="m in topModels" :key="m" class="lg"><i :style="{ background: colorOf(m) }"></i>{{ shortModel(m) }}</span>
              <span v-if="chart.hasOther" class="lg"><i style="background: var(--series-other)"></i>Other</span>
              <button class="btn sm quiet" @click="showTable = !showTable">{{ showTable ? 'Show chart' : 'Show as table' }}</button>
            </div>
          </header>

          <div v-if="!showTable" class="plot" @mouseleave="hover = null">
            <div class="yaxis small num faint">
              <span v-for="t in chart.ticks" :key="t">{{ fmt(t) }}</span>
            </div>
            <div class="area">
              <div class="gridline" style="top: 0"></div>
              <div class="gridline" style="top: 50%"></div>
              <div class="cols">
                <div v-for="(c, i) in chart.cols" :key="c.day" class="colwrap" :class="{ hot: hover?.i === i }" @mouseenter="hover = { i, x: i / chart.cols.length }">
                  <div class="stack" :style="{ height: (c.total / chart.top) * 100 + '%', '--i': i }">
                    <div v-for="p in [...c.parts].reverse()" :key="p.key" class="segm" :style="{ flex: p.value, background: p.key === 'Other' ? 'var(--series-other)' : colorOf(p.key) }"></div>
                  </div>
                </div>
              </div>
              <div v-if="hover" class="tip panel small" :style="hover.x > 0.6 ? { right: (1 - hover.x) * 100 + '%' } : { left: hover.x * 100 + 2 + '%' }">
                <strong>{{ dayLabel(chart.cols[hover.i].day) }}</strong>
                <div v-for="p in chart.cols[hover.i].parts" :key="p.key" class="tiprow num">
                  <i :style="{ background: p.key === 'Other' ? 'var(--series-other)' : colorOf(p.key) }"></i>
                  <span>{{ shortModel(p.key) }}</span>
                  <span>{{ fmt(p.value) }}</span>
                </div>
                <div class="tiprow num total"><span></span><span>Total</span><span>{{ fmt(chart.cols[hover.i].total) }}</span></div>
              </div>
            </div>
            <div class="xaxis small num faint">
              <span>{{ dayLabel(chart.cols[0].day) }}</span>
              <span>{{ dayLabel(chart.cols[Math.floor(chart.cols.length / 2)].day) }}</span>
              <span>{{ dayLabel(chart.cols[chart.cols.length - 1].day) }}</span>
            </div>
          </div>
          <div v-else class="tablewrap">
            <table class="tbl num">
              <thead>
                <tr>
                  <th>Day</th>
                  <th v-for="m in topModels" :key="m" class="r">{{ shortModel(m) }}</th>
                  <th v-if="chart.hasOther" class="r">Other</th>
                  <th class="r">Total</th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="c in chart.cols.filter((x) => x.total > 0)" :key="c.day">
                  <td>{{ dayLabel(c.day) }}</td>
                  <td v-for="m in topModels" :key="m" class="r">{{ fmt(c.parts.find((p) => p.key === m)?.value || 0) }}</td>
                  <td v-if="chart.hasOther" class="r">{{ fmt(c.parts.find((p) => p.key === 'Other')?.value || 0) }}</td>
                  <td class="r">{{ fmt(c.total) }}</td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>

        <div class="two">
          <!-- models -->
          <section class="panel card">
            <h2>By model</h2>
            <div v-for="m in rep.models" :key="m.provider + m.model" class="brow" @contextmenu="copyMenu($event, [['Copy model id', m.model]])">
              <div class="brow-top">
                <span class="truncate"><strong>{{ shortModel(m.model) }}</strong> <span class="faint small">{{ m.provider }}</span></span>
                <span class="num">{{ m.cost !== null ? money(m.cost) : tokens(m.total) + ' tokens' }}</span>
              </div>
              <div class="track"><div class="fillbar" :style="{ width: share(m.weight, rep.models, 'weight'), background: colorOf(m.model) }"></div></div>
              <div class="small faint num">{{ m.requests.toLocaleString() }} requests, {{ pct(m.cache_hit) }} cached, {{ tokens(m.output) }} output<span v-if="m.cost === null">, no price set</span></div>
            </div>
          </section>

          <!-- projects -->
          <section class="panel card">
            <h2>By project</h2>
            <div v-for="p in rep.projects" :key="p.path" v-tip="p.path" class="brow" @contextmenu="projectMenu($event, p.path, p.project)">
              <div class="brow-top">
                <span class="truncate"><strong>{{ p.project }}</strong></span>
                <span class="num">{{ fmt(p.value) }}</span>
              </div>
              <div class="track"><div class="fillbar" :style="{ width: share(p.value, rep.projects) }"></div></div>
            </div>
          </section>
        </div>

        <div class="two">
          <section class="panel card">
            <h2>What filled the context</h2>
            <p class="small muted">Tool output fed back to the model. Each token here is re-sent on every later request in its session.</p>
            <div v-for="t in rep.tools" :key="t.provider + t.tool" class="brow" @contextmenu="copyMenu($event, [['Copy tool name', t.tool]])">
              <div class="brow-top">
                <span class="truncate"><strong>{{ t.tool }}</strong> <span class="faint small">{{ t.provider }}</span></span>
                <span class="num">{{ tokens(t.result_tokens) }}</span>
              </div>
              <div class="track"><div class="fillbar" :style="{ width: share(t.result_tokens, rep.tools, 'result_tokens') }"></div></div>
              <div class="small faint num">{{ t.calls.toLocaleString() }} calls, {{ tokens(t.avg) }} per call</div>
            </div>
          </section>

          <section class="panel card">
            <h2>Most expensive file reads</h2>
            <p class="small muted">Files Claude Code read most heavily. Repeats are candidates for a memory note or a slice read.</p>
            <div v-for="r in rep.reads" :key="r.path" v-tip="r.path" class="brow" @contextmenu="copyMenu($event, [['Copy path', r.path], ['Copy file name', r.name]])">
              <div class="brow-top">
                <span class="truncate mono">{{ r.name }}</span>
                <span class="num">{{ tokens(r.tokens) }}</span>
              </div>
              <div class="track"><div class="fillbar" :style="{ width: share(r.tokens, rep.reads, 'tokens') }"></div></div>
              <div class="small faint num">read {{ r.reads }} {{ r.reads === 1 ? 'time' : 'times' }}</div>
            </div>
            <p v-if="!rep.reads.length" class="small faint">No file reads recorded for this selection.</p>
          </section>
        </div>

        <section class="panel card block">
          <h2>Heaviest sessions</h2>
          <p class="small muted">A session past about 150 requests re-bills its whole context hundreds of times, even when nearly all of it is cached.</p>
          <div class="tablewrap">
            <table class="tbl">
              <thead>
                <tr>
                  <th>Project</th>
                  <th>Seat</th>
                  <th>Main model</th>
                  <th class="r">Requests</th>
                  <th class="r">Peak context</th>
                  <th class="r">Tokens</th>
                  <th class="r">{{ isCost ? 'Cost' : 'Weighted' }}</th>
                  <th>Active</th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="s in rep.sessions" :key="s.session" @contextmenu="copyMenu($event, [['Copy session id', s.session], ['Copy project name', s.project], ['Copy model id', s.model]])">
                  <td class="truncate" style="max-width: 220px"><strong>{{ s.project }}</strong></td>
                  <td>{{ s.provider }}</td>
                  <td>{{ shortModel(s.model) }}</td>
                  <td class="r num" :class="{ hotnum: s.requests >= 150 }">{{ s.requests.toLocaleString() }}</td>
                  <td class="r num">{{ tokens(s.peak_ctx) }}</td>
                  <td class="r num">{{ tokens(s.total) }}</td>
                  <td class="r num">{{ fmt(s.value) }}</td>
                  <td class="num faint">{{ s.first === s.last ? dayLabel(s.first) : dayLabel(s.first) + ' to ' + dayLabel(s.last) }}</td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>

        <p class="small faint foot">
          Indexed {{ rep.files }} log sources (Claude Code &amp; Codex logs plus Keystone thread history for other providers). Requests are deduplicated per API message where logs provide IDs.
          <a href="#settings/models" @click.prevent="openSettings('models')">Edit model prices</a>
        </p>
      </div>
    </div>
  </div>
</template>

<style scoped>
.filters {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  align-items: center;
}
.filters .seg {
  flex-wrap: wrap;
  max-width: 100%;
}
.scanbar {
  padding: 10px 14px;
  margin-bottom: 14px;
  display: grid;
  gap: 6px;
}
.tiles {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 12px;
}
.tile {
  padding: 14px 16px;
  display: grid;
  gap: 2px;
  align-content: start;
  min-width: 0;
}
.tile .k {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ink-2);
}
.tile .v {
  font-size: clamp(22px, 2.2cqi + 12px, 30px);
  font-weight: 800;
  font-variation-settings: 'wdth' 110;
  letter-spacing: -0.02em;
  line-height: 1.15;
}
.block {
  margin-top: 26px;
}
.block > h2 {
  margin-bottom: 10px;
}
.findings {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(280px, 100%), 1fr));
  gap: 12px;
}
.finding {
  padding: 14px 16px;
  display: grid;
  gap: 7px;
  align-content: start;
  justify-items: start;
  min-width: 0;
  border-left-width: 3px;
}
.finding.bad {
  border-left-color: var(--bad);
}
.finding.warn {
  border-left-color: var(--warn);
}
.finding.good {
  border-left-color: var(--good);
}
.finding h3 {
  font-size: 15px;
}
.act {
  display: flex;
  align-items: center;
  gap: 6px;
  font-weight: 600;
  font-size: 13px;
}
.chart-card {
  padding: 16px 18px 12px;
}
.chart-head {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 14px;
  flex-wrap: wrap;
  margin-bottom: 14px;
}
.legend {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
  color: var(--ink-2);
}
.lg {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
.lg i,
.tiprow i {
  width: 10px;
  height: 10px;
  border-radius: 2px;
  display: inline-block;
}
.plot {
  display: grid;
  grid-template-columns: auto 1fr;
  grid-template-rows: 200px auto;
  gap: 4px 8px;
}
.yaxis {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  text-align: right;
  line-height: 1;
  transform: translateY(-5px);
  height: calc(100% + 10px);
}
.area {
  position: relative;
  border-bottom: 1px solid var(--line-strong);
}
.gridline {
  position: absolute;
  left: 0;
  right: 0;
  border-top: 1px solid var(--grid);
}
.cols {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: flex-end;
  gap: 2px;
}
.colwrap {
  flex: 1;
  height: 100%;
  display: flex;
  align-items: flex-end;
  justify-content: center;
  min-width: 0;
}
.colwrap.hot {
  background: color-mix(in srgb, var(--ink) 6%, transparent);
}
.stack {
  width: min(100%, 22px);
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-height: 0;
}
.segm {
  min-height: 1px;
}
.segm:first-child {
  border-radius: 4px 4px 0 0;
}
.tip {
  position: absolute;
  top: 4px;
  z-index: 5;
  padding: 8px 10px;
  background: var(--raised);
  box-shadow: var(--shadow);
  pointer-events: none;
  min-width: 190px;
  display: grid;
  gap: 3px;
}
.tiprow {
  display: grid;
  grid-template-columns: 10px 1fr auto;
  gap: 7px;
  align-items: center;
}
.tiprow.total {
  border-top: 1px solid var(--line);
  padding-top: 3px;
  font-weight: 700;
}
.xaxis {
  grid-column: 2;
  display: flex;
  justify-content: space-between;
}
.tablewrap {
  max-height: 360px;
  overflow: auto;
  min-width: 0;
  max-width: 100%;
}
.two {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  gap: 12px;
  margin-top: 12px;
}
.card {
  padding: 16px 18px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}
.card.block {
  margin-top: 12px;
}
.brow {
  display: grid;
  gap: 3px;
}
.brow-top {
  display: flex;
  justify-content: space-between;
  gap: 12px;
  align-items: baseline;
}
.track {
  height: 6px;
  border-radius: 3px;
  background: var(--sunken);
  overflow: hidden;
}
.fillbar {
  height: 100%;
  border-radius: 3px;
  background: var(--ink-2);
  transition: width var(--t-slow) var(--ease-out);
}
/* scan progress: the fill carries a moving sheen while work is in flight */
.fillbar.live {
  background: linear-gradient(90deg, var(--accent) 0%, var(--accent) 40%, #ffb38a 50%, var(--accent) 60%, var(--accent) 100%);
  background-size: 200% 100%;
  animation: sheen 1100ms linear infinite;
}
@keyframes sheen {
  from {
    background-position: 100% 0;
  }
  to {
    background-position: -100% 0;
  }
}
.report {
  transition: opacity var(--t-med) ease;
}
.report.stale {
  opacity: 0.5;
  pointer-events: none;
}
.sk-audit {
  display: grid;
}
.sk-audit .findings {
  margin-top: 10px;
}
.empty-act {
  display: flex;
  justify-content: center;
  gap: 8px;
  margin-top: 14px;
}
.brow {
  border-radius: var(--r-sm);
}
tbody tr {
  transition: background-color var(--t-fast) ease;
}
tbody tr:hover {
  background: var(--hover);
}
/* the one entrance on this page: bars rise from the baseline, left to right */
.stack {
  transform-origin: bottom;
  animation: bar-rise 520ms var(--ease-out) both;
  animation-delay: calc(var(--i, 0) * 9ms);
}
@keyframes bar-rise {
  from {
    transform: scaleY(0);
  }
}
.finding {
  transition:
    border-color var(--t-fast) ease,
    transform var(--t-fast) ease;
}
@media (prefers-reduced-motion: reduce) {
  .stack,
  .fillbar.live {
    animation: none;
  }
}
.hotnum {
  color: var(--warn);
  font-weight: 700;
}
.foot {
  margin-top: 16px;
}
@container page (inline-size < 840px) {
  .tiles {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  .two {
    grid-template-columns: minmax(0, 1fr);
  }
}
@container page (inline-size < 460px) {
  .tiles {
    grid-template-columns: minmax(0, 1fr);
  }
}
@media (max-width: 980px) {
  .tiles {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  .two {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
