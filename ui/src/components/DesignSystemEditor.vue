<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { api, qs } from '../api'
import { project as activeProject, state } from '../store'
import { toast } from '../ui'
import Icon from './Icon.vue'
import Picker from './Picker.vue'

export interface ColorToken {
  name: string
  value: string
  dark_value: string
  role: string
  source?: string
}
export interface TokenEntry {
  name: string
  value: string
  source?: string
}
export interface ComponentEntry {
  name: string
  path: string
}
export interface StyleSystem {
  register: string
  theme_mode: string
  stack: string[]
  token_sources: string[]
  colors: ColorToken[]
  fonts: TokenEntry[]
  radii: TokenEntry[]
  spacing: TokenEntry[]
  shadows: TokenEntry[]
  motion: TokenEntry[]
  components: ComponentEntry[]
  principles: string[]
  bans: string[]
  notes: string
  scanned_at?: number
}

const props = defineProps<{
  projectId?: string
  compact?: boolean
}>()

const emit = defineEmits<{
  saved: [payload: { path: string }]
}>()

const localPid = ref('')
const pid = computed(() => props.projectId || localPid.value || state.projectId || activeProject.value?.id || state.projects[0]?.id || '')
const projName = computed(() => state.projects.find((p) => p.id === pid.value)?.name || 'Project')
const projectChoices = computed(() => state.projects.map((p) => ({ value: p.id, label: p.name })))

watch(
  () => [props.projectId, state.projectId, state.projects.length],
  () => {
    if (props.projectId) localPid.value = props.projectId
    else if (!localPid.value) localPid.value = state.projectId || state.projects[0]?.id || ''
  },
  { immediate: true },
)

const loading = ref(false)
const scanning = ref(false)
const saving = ref(false)
const dirty = ref(false)
const exists = ref(false)
const filePath = ref('DESIGN.md')
const productPath = ref<string | null>(null)
const viewMode = ref<'visual' | 'markdown'>('visual')
const markdown = ref('')
const parsed = ref<StyleSystem>({
  register: 'product',
  theme_mode: 'adaptive',
  stack: [],
  token_sources: [],
  colors: [],
  fonts: [],
  radii: [],
  spacing: [],
  shadows: [],
  motion: [],
  components: [],
  principles: [],
  bans: [],
  notes: '',
})

const newPrinciple = ref('')
const newBan = ref('')

const REGISTER_OPTIONS = [
  { value: 'product', label: 'Product UI', hint: 'Apps, dashboards, tools' },
  { value: 'brand', label: 'Brand & Marketing', hint: 'Landing pages, editorial' },
]
const THEME_OPTIONS = [
  { value: 'adaptive', label: 'Adaptive (Light + Dark)' },
  { value: 'dark', label: 'Dark-first' },
  { value: 'light', label: 'Light-first' },
]
const ROLE_OPTIONS = ['surface', 'text', 'accent', 'border', 'status', 'palette']

function applyResponse(r: any) {
  exists.value = !!r.exists
  filePath.value = r.path || 'DESIGN.md'
  productPath.value = r.product_path || null
  markdown.value = r.markdown || ''
  if (r.parsed) {
    parsed.value = {
      register: r.parsed.register || 'product',
      theme_mode: r.parsed.theme_mode || 'adaptive',
      stack: Array.isArray(r.parsed.stack) ? [...r.parsed.stack] : [],
      token_sources: Array.isArray(r.parsed.token_sources) ? [...r.parsed.token_sources] : [],
      colors: Array.isArray(r.parsed.colors) ? r.parsed.colors.map((c: any) => ({ ...c })) : [],
      fonts: Array.isArray(r.parsed.fonts) ? r.parsed.fonts.map((f: any) => ({ ...f })) : [],
      radii: Array.isArray(r.parsed.radii) ? r.parsed.radii.map((x: any) => ({ ...x })) : [],
      spacing: Array.isArray(r.parsed.spacing) ? r.parsed.spacing.map((x: any) => ({ ...x })) : [],
      shadows: Array.isArray(r.parsed.shadows) ? r.parsed.shadows.map((x: any) => ({ ...x })) : [],
      motion: Array.isArray(r.parsed.motion) ? r.parsed.motion.map((x: any) => ({ ...x })) : [],
      components: Array.isArray(r.parsed.components) ? r.parsed.components.map((x: any) => ({ ...x })) : [],
      principles: Array.isArray(r.parsed.principles) ? [...r.parsed.principles] : [],
      bans: Array.isArray(r.parsed.bans) ? [...r.parsed.bans] : [],
      notes: r.parsed.notes || '',
      scanned_at: r.parsed.scanned_at || 0,
    }
  }
  dirty.value = false
}

async function load() {
  if (!pid.value) return
  loading.value = true
  try {
    const r = await api.get('design-system' + qs({ project: pid.value }))
    applyResponse(r)
  } catch (e: any) {
    toast(e?.message || 'Could not load Style System', 'error')
  } finally {
    loading.value = false
  }
}

async function scan(saveToDisk = true) {
  if (!pid.value || scanning.value) return
  scanning.value = true
  try {
    const r = await api.post('design-system/scan', { project_id: pid.value, save: saveToDisk })
    applyResponse(r)
    toast(
      saveToDisk
        ? `Learned ${parsed.value.colors.length} color tokens, ${parsed.value.fonts.length} font stacks & ${parsed.value.components.length} components into ${filePath.value}`
        : 'Style system preview refreshed',
      'success',
      { duration: 2600 },
    )
    if (saveToDisk) emit('saved', { path: filePath.value })
  } catch (e: any) {
    toast(e?.message || 'Codebase scan failed', 'error')
  } finally {
    scanning.value = false
  }
}

async function save() {
  if (!pid.value || saving.value) return
  saving.value = true
  try {
    const payload =
      viewMode.value === 'markdown'
        ? { project_id: pid.value, markdown: markdown.value, path: filePath.value }
        : { project_id: pid.value, parsed: parsed.value, path: filePath.value }
    const r = await api.put('design-system', payload)
    applyResponse(r)
    toast(`Saved ${filePath.value}`, 'success', { duration: 2000 })
    emit('saved', { path: filePath.value })
  } catch (e: any) {
    toast(e?.message || 'Could not save Style System', 'error')
  } finally {
    saving.value = false
  }
}

function isHex(v: string): boolean {
  return /^#([0-9a-fA-F]{6}|[0-9a-fA-F]{3})$/.test((v || '').trim())
}
function hex6(v: string): string {
  const t = (v || '').trim()
  if (/^#[0-9a-fA-F]{6}$/.test(t)) return t
  if (/^#[0-9a-fA-F]{3}$/.test(t)) return '#' + t[1] + t[1] + t[2] + t[2] + t[3] + t[3]
  return '#888888'
}
function swatchBg(v: string): string {
  const t = (v || '').trim()
  return t && !t.startsWith('var(') ? t : 'transparent'
}
function copyToken(name: string) {
  const snippet = name.startsWith('--') ? `var(${name})` : name
  navigator.clipboard?.writeText(snippet).catch(() => {})
  toast(`Copied ${snippet}`, 'success', { duration: 1300 })
}
function copyMarkdown() {
  navigator.clipboard?.writeText(markdown.value).catch(() => {})
  toast(`Copied ${filePath.value}`, 'success', { duration: 1400 })
}
function addColor() {
  parsed.value.colors.push({ name: '--custom-color', value: '#e05a2b', dark_value: '', role: 'accent' })
  dirty.value = true
}
function removeColor(idx: number) {
  parsed.value.colors.splice(idx, 1)
  dirty.value = true
}
function addFont() {
  parsed.value.fonts.push({ name: '--font-display', value: '"Inter", system-ui, sans-serif' })
  dirty.value = true
}
function removeFont(idx: number) {
  parsed.value.fonts.splice(idx, 1)
  dirty.value = true
}
function addPrinciple() {
  const t = newPrinciple.value.trim()
  if (!t) return
  parsed.value.principles.push(t)
  newPrinciple.value = ''
  dirty.value = true
}
function removePrinciple(idx: number) {
  parsed.value.principles.splice(idx, 1)
  dirty.value = true
}
function addBan() {
  const t = newBan.value.trim()
  if (!t) return
  parsed.value.bans.push(t)
  newBan.value = ''
  dirty.value = true
}
function removeBan(idx: number) {
  parsed.value.bans.splice(idx, 1)
  dirty.value = true
}
async function switchMode(next: 'visual' | 'markdown') {
  if (next === viewMode.value) return
  if (dirty.value && pid.value) {
    // Sync before flipping mode so edits are never lost across Visual <-> Markdown views.
    await save()
  }
  viewMode.value = next
}

watch(pid, () => void load(), { immediate: true })

defineExpose({ reload: load, scan })
</script>

<template>
  <section class="ds-root" :class="{ compact }">
    <div v-if="!pid" class="panel ds-empty small muted">
      <Icon name="palette" :size="16" />
      <span>Select a project workspace to learn and edit its Style System (<span class="mono">DESIGN.md</span>).</span>
    </div>

    <template v-else>
      <div class="ds-head">
        <div class="ds-head-info">
          <div class="ds-title-row">
            <h3>Style System · {{ projName }}</h3>
            <span class="chip" :class="exists ? 'good' : 'accent'">
              <Icon :name="exists ? 'verified' : 'sparkles'" :size="11" />
              {{ exists ? `${filePath} active` : 'Auto-learned preview (unsaved)' }}
            </span>
            <span v-if="productPath" class="chip">{{ productPath }}</span>
            <span v-if="dirty" class="chip warn">Unsaved edits</span>
          </div>
          <p class="small muted">
            Keystone Craft learns your real colors, fonts, radii, motion curves, and components from code and keeps them editable in <span class="mono">{{ filePath }}</span>. Every <span class="mono">/craft</span> run follows this automatically.
          </p>
        </div>

        <div class="ds-head-actions">
          <Picker
            v-if="!props.projectId && state.projects.length > 1"
            :model-value="pid"
            label="Style System project"
            heading="Project"
            :options="projectChoices"
            style="min-width: 150px"
            @update:model-value="localPid = $event"
          />
          <div class="seg" role="group" aria-label="Style System editor view">
            <button type="button" :aria-pressed="viewMode === 'visual'" @click="switchMode('visual')">Visual</button>
            <button type="button" :aria-pressed="viewMode === 'markdown'" @click="switchMode('markdown')">Markdown</button>
          </div>
          <button
            type="button"
            class="btn sm"
            :class="{ busy: scanning }"
            :disabled="scanning || loading"
            v-tip="'Re-scan CSS vars, Tailwind theme, fonts, and components from code (preserves your custom principles, bans & notes)'"
            @click="scan(true)"
          >
            <span v-if="scanning" class="spin sm"></span>
            <Icon v-else name="refresh" :size="12" />
            {{ exists ? 'Re-learn from code' : 'Learn & save DESIGN.md' }}
          </button>
          <button
            type="button"
            class="btn sm primary"
            :class="{ busy: saving }"
            :disabled="saving || loading"
            @click="save"
          >
            <span v-if="saving" class="spin sm"></span>
            <Icon v-else name="disk" :size="12" />
            Save
          </button>
        </div>
      </div>

      <div v-if="loading" class="panel ds-empty small muted">
        <span class="spin sm"></span>
        <span>Inspecting {{ projName }} style system…</span>
      </div>

      <!-- Visual Studio Editor -->
      <div v-else-if="viewMode === 'visual'" class="ds-visual">
        <!-- Register, Theme & Detected Stack -->
        <div class="panel ds-card">
          <div class="ds-meta-grid">
            <div>
              <label class="lbl">Register</label>
              <Picker
                :model-value="parsed.register"
                label="Design register"
                heading="Design register"
                :options="REGISTER_OPTIONS"
                style="width: 100%"
                @update:model-value="parsed.register = $event; dirty = true"
              />
            </div>
            <div>
              <label class="lbl">Theme mode</label>
              <Picker
                :model-value="parsed.theme_mode"
                label="Theme mode"
                heading="Theme mode"
                :options="THEME_OPTIONS"
                style="width: 100%"
                @update:model-value="parsed.theme_mode = $event; dirty = true"
              />
            </div>
            <div class="ds-stack-col">
              <label class="lbl">Detected stack &amp; token sources</label>
              <div class="ds-chips">
                <span v-for="s in parsed.stack" :key="s" class="chip">{{ s }}</span>
                <span v-for="src in parsed.token_sources.slice(0, 4)" :key="src" class="chip mono">{{ src }}</span>
                <span v-if="!parsed.stack.length && !parsed.token_sources.length" class="small faint">Click “Learn from code” to scan</span>
              </div>
            </div>
          </div>
        </div>

        <!-- Color Tokens Palette -->
        <div class="panel ds-card">
          <div class="ds-sec-head">
            <div>
              <h4>Color tokens <span class="chip num">{{ parsed.colors.length }}</span></h4>
              <p class="small muted">Click a token name to copy <span class="mono">var(--name)</span>. Edit base/light and dark values inline.</p>
            </div>
            <button type="button" class="btn sm" @click="addColor"><Icon name="plus" :size="12" /> Add color</button>
          </div>
          <div v-if="!parsed.colors.length" class="small muted ds-none">No color tokens yet. Scan the codebase or add tokens manually.</div>
          <div v-else class="ds-color-grid">
            <div v-for="(c, idx) in parsed.colors" :key="idx" class="ds-color-row">
              <div class="ds-swatches">
                <label class="ds-swatch" :style="{ background: swatchBg(c.value) }" v-tip="'Base / Light: ' + (c.value || 'unset')">
                  <input
                    v-if="isHex(c.value)"
                    type="color"
                    :value="hex6(c.value)"
                    aria-label="Pick base color"
                    @input="c.value = ($event.target as HTMLInputElement).value; dirty = true"
                  />
                </label>
                <label v-if="c.dark_value || parsed.theme_mode === 'adaptive'" class="ds-swatch dark" :style="{ background: swatchBg(c.dark_value) }" v-tip="'Dark: ' + (c.dark_value || 'same as base')">
                  <input
                    v-if="isHex(c.dark_value)"
                    type="color"
                    :value="hex6(c.dark_value)"
                    aria-label="Pick dark color"
                    @input="c.dark_value = ($event.target as HTMLInputElement).value; dirty = true"
                  />
                </label>
              </div>
              <div class="ds-color-fields">
                <div class="ds-color-top">
                  <input v-model="c.name" class="field mono ds-tok-name" aria-label="Token name" @input="dirty = true" />
                  <select v-model="c.role" class="field ds-role" aria-label="Role" @change="dirty = true">
                    <option v-for="r in ROLE_OPTIONS" :key="r" :value="r">{{ r }}</option>
                  </select>
                  <button type="button" class="icon-btn" v-tip="'Copy CSS var'" aria-label="Copy token" @click="copyToken(c.name)">
                    <Icon name="copy" :size="12" />
                  </button>
                  <button type="button" class="icon-btn" aria-label="Remove color" @click="removeColor(idx)">
                    <Icon name="x" :size="12" />
                  </button>
                </div>
                <div class="ds-color-vals">
                  <input v-model="c.value" class="field mono ds-val" placeholder="Base / Light (#hex or oklch)" @input="dirty = true" />
                  <input v-model="c.dark_value" class="field mono ds-val" placeholder="Dark override (optional)" @input="dirty = true" />
                </div>
              </div>
            </div>
          </div>
        </div>

        <!-- Typography + Components Split -->
        <div class="ds-two">
          <div class="panel ds-card">
            <div class="ds-sec-head">
              <h4>Typography <span class="chip num">{{ parsed.fonts.length }}</span></h4>
              <button type="button" class="btn sm" @click="addFont"><Icon name="plus" :size="12" /> Font</button>
            </div>
            <div v-if="!parsed.fonts.length" class="small muted ds-none">No font stacks learned yet.</div>
            <div v-else class="ds-list">
              <div v-for="(f, idx) in parsed.fonts" :key="idx" class="ds-font-item">
                <div class="ds-font-row">
                  <input v-model="f.name" class="field mono ds-fn-k" @input="dirty = true" />
                  <input v-model="f.value" class="field mono grow" @input="dirty = true" />
                  <button type="button" class="icon-btn" aria-label="Remove font" @click="removeFont(idx)"><Icon name="x" :size="12" /></button>
                </div>
                <span class="ds-font-sample" :style="{ fontFamily: f.value }">Aa Bb Cc 0123 — The quick brown fox</span>
              </div>
            </div>
            <div v-if="parsed.radii.length || parsed.motion.length" class="ds-extra-tokens">
              <span v-for="r in parsed.radii.slice(0, 6)" :key="'r:' + r.name" class="chip mono">{{ r.name }}: {{ r.value }}</span>
              <span v-for="m in parsed.motion.slice(0, 4)" :key="'m:' + m.name" class="chip mono">{{ m.name }}: {{ m.value }}</span>
            </div>
          </div>

          <div class="panel ds-card">
            <div class="ds-sec-head">
              <h4>Reusable components <span class="chip num">{{ parsed.components.length }}</span></h4>
              <span class="small faint">Reused before inventing new UI</span>
            </div>
            <div v-if="!parsed.components.length" class="small muted ds-none">No shared components detected under <span class="mono">components/</span>.</div>
            <div v-else class="ds-chips ds-comp-wrap">
              <span v-for="c in parsed.components" :key="c.path + c.name" class="chip mono" v-tip="c.path">{{ c.name }}</span>
            </div>
          </div>
        </div>

        <!-- Principles & Anti-Slop Bans -->
        <div class="ds-two">
          <div class="panel ds-card">
            <div class="ds-sec-head">
              <h4>Design principles</h4>
            </div>
            <div class="ds-rules">
              <div v-for="(_, idx) in parsed.principles" :key="'p:' + idx" class="ds-rule-row">
                <input v-model="parsed.principles[idx]" class="field grow" @input="dirty = true" />
                <button type="button" class="icon-btn" aria-label="Remove principle" @click="removePrinciple(idx)"><Icon name="x" :size="12" /></button>
              </div>
              <div class="ds-rule-row">
                <input v-model="newPrinciple" class="field grow" placeholder="Add a design principle…" @keydown.enter.prevent="addPrinciple" />
                <button type="button" class="btn sm" :disabled="!newPrinciple.trim()" @click="addPrinciple">Add</button>
              </div>
            </div>
          </div>

          <div class="panel ds-card">
            <div class="ds-sec-head">
              <h4>Anti-patterns &amp; bans</h4>
            </div>
            <div class="ds-rules">
              <div v-for="(_, idx) in parsed.bans" :key="'b:' + idx" class="ds-rule-row">
                <input v-model="parsed.bans[idx]" class="field grow" @input="dirty = true" />
                <button type="button" class="icon-btn" aria-label="Remove ban" @click="removeBan(idx)"><Icon name="x" :size="12" /></button>
              </div>
              <div class="ds-rule-row">
                <input v-model="newBan" class="field grow" placeholder="Add a visual anti-pattern or ban…" @keydown.enter.prevent="addBan" />
                <button type="button" class="btn sm" :disabled="!newBan.trim()" @click="addBan">Add</button>
              </div>
            </div>
          </div>
        </div>

        <!-- Custom Notes (Preserved on Rescan) -->
        <div class="panel ds-card">
          <div class="ds-sec-head">
            <div>
              <h4>Custom guidelines &amp; voice notes</h4>
              <p class="small muted">Always preserved when you click <strong>Re-learn from code</strong>.</p>
            </div>
          </div>
          <textarea
            v-model="parsed.notes"
            class="field wide ds-notes"
            rows="3"
            placeholder="Brand personality, layout preferences, anti-references, or component guidance…"
            @input="dirty = true"
          ></textarea>
        </div>
      </div>

      <!-- Raw Markdown Mode -->
      <div v-else class="panel ds-card ds-md-wrap">
        <div class="ds-sec-head">
          <span class="mono small muted">{{ filePath }}</span>
          <button type="button" class="btn sm quiet" @click="copyMarkdown">
            <Icon name="copy" :size="12" /> Copy Markdown
          </button>
        </div>
        <textarea
          v-model="markdown"
          class="field mono wide ds-md-area"
          rows="18"
          spellcheck="false"
          @input="dirty = true"
        ></textarea>
      </div>
    </template>
  </section>
</template>

<style scoped>
.ds-root {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  container-type: inline-size;
}
.ds-root.compact .ds-card {
  padding: 10px 11px;
}
.ds-root.compact .ds-head {
  gap: 8px;
}
.ds-head {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}
.ds-head-info {
  flex: 1;
  min-width: 220px;
}
.ds-head-info h3 {
  font-size: 14px;
  font-weight: 700;
  color: var(--ink);
}
.ds-head-info p {
  margin-top: 3px;
  max-width: 72ch;
}
.ds-title-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}
.ds-head-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}
.ds-empty {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 16px;
}
.ds-visual {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.ds-card {
  padding: 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}
.ds-sec-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}
.ds-sec-head h4 {
  font-size: 13px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
.ds-meta-grid {
  display: grid;
  grid-template-columns: 180px 210px minmax(0, 1fr);
  gap: 10px;
  align-items: start;
}
.ds-stack-col {
  min-width: 0;
}
.ds-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-top: 4px;
}
.ds-comp-wrap {
  max-height: 150px;
  overflow-y: auto;
}
.ds-color-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(280px, 1fr));
  gap: 8px;
  max-height: 310px;
  overflow-y: auto;
  padding-right: 2px;
}
.ds-color-row {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 8px;
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  background: color-mix(in srgb, var(--sunken) 45%, var(--surface));
}
.ds-swatches {
  display: flex;
  flex-direction: column;
  gap: 4px;
  flex: none;
}
.ds-swatch {
  position: relative;
  width: 24px;
  height: 24px;
  border-radius: 6px;
  border: 1px solid color-mix(in srgb, var(--ink) 22%, transparent);
  cursor: pointer;
  overflow: hidden;
  background-image: linear-gradient(45deg, rgba(128, 128, 128, 0.14) 25%, transparent 25%),
    linear-gradient(-45deg, rgba(128, 128, 128, 0.14) 25%, transparent 25%);
  background-size: 8px 8px;
}
.ds-swatch.dark {
  height: 16px;
  border-radius: 4px;
}
.ds-swatch input[type='color'] {
  position: absolute;
  inset: 0;
  opacity: 0;
  width: 100%;
  height: 100%;
  cursor: pointer;
}
.ds-color-fields {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.ds-color-top {
  display: flex;
  align-items: center;
  gap: 4px;
}
.ds-tok-name {
  flex: 1;
  min-width: 0;
  font-size: 11.5px;
  padding: 3px 6px;
  height: 26px;
}
.ds-role {
  width: 78px;
  font-size: 11px;
  padding: 2px 5px;
  height: 26px;
}
.ds-color-vals {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 4px;
}
.ds-val {
  min-width: 0;
  font-size: 11px;
  padding: 3px 6px;
  height: 24px;
}
.ds-two {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  gap: 10px;
}
.ds-list,
.ds-rules {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.ds-font-item {
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.ds-font-row,
.ds-rule-row {
  display: flex;
  align-items: center;
  gap: 6px;
}
.ds-fn-k {
  width: 130px;
  flex: none;
  font-size: 11.5px;
}
.ds-font-sample {
  font-size: 12.5px;
  color: var(--ink-2);
  padding-left: 2px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ds-extra-tokens {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  padding-top: 6px;
  border-top: 1px solid var(--line);
}
.ds-notes {
  resize: vertical;
  font-size: 12.5px;
  line-height: 1.5;
}
.ds-md-area {
  resize: vertical;
  min-height: 320px;
  font-size: 12.5px;
  line-height: 1.55;
}
.ds-none {
  padding: 4px 0;
}
.wide {
  width: 100%;
}
.grow {
  flex: 1;
  min-width: 0;
}
@container (max-width: 680px) {
  .ds-meta-grid,
  .ds-two {
    grid-template-columns: 1fr;
  }
  .ds-color-grid {
    grid-template-columns: 1fr;
  }
  .ds-fn-k {
    width: 104px;
  }
}
@media (max-width: 820px) {
  .ds-meta-grid,
  .ds-two {
    grid-template-columns: 1fr;
  }
}
</style>
