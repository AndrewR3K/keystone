<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { api } from '../api'
import { state, project, go, selectProject, reveal } from '../store'
import { toast, confirm, openMenu, copyText, overlays, act } from '../ui'
import { tokens } from '../format'
import Icon from '../components/Icon.vue'
import Picker from '../components/Picker.vue'

const scan = ref<any>(null)
const busy = ref(false)
const applying = ref(false)
const failed = ref('')
const picked = ref<string[]>([])
const openPreview = ref('')
const showSecFindings = ref(false)

const sec = computed(() => scan.value?.security || null)
const secStatusLabel = computed(() => {
  const st = sec.value?.status
  if (st === 'critical') return 'Critical issues'
  if (st === 'attention') return 'Needs attention'
  return 'All clear'
})
function runDeepSecurityAudit() {
  go('workspace')
  setTimeout(() => act('composer:insert', '/security-audit '), 60)
}

async function run() {
  const p = project.value
  if (!p) return
  busy.value = true
  failed.value = ''
  try {
    const r = await api.post('optimize/scan', { project_id: p.id })
    if (project.value?.id !== p.id) return // switched project while scanning
    scan.value = r
    picked.value = r.actions.filter((a: any) => !a.done && !a.optional).map((a: any) => a.id)
  } catch (e: any) {
    failed.value = e.message
  } finally {
    busy.value = false
  }
}
// Applying writes files into the repo, so it names them and asks first.
async function apply() {
  const p = project.value
  if (!p || !picked.value.length || applying.value) return
  const files = [
    ...new Set<string>(
      scan.value.actions
        .filter((a: any) => picked.value.includes(a.id))
        .flatMap((a: any) => String(a.file || '').split(',').map((s: string) => s.trim().replace(/\s*\(.*\)$/, '')).filter(Boolean)),
    ),
  ]
  const ok = await confirm({
    title: `Write these files into ${p.name}?`,
    body: files.join('\n') + '\n\nExisting settings and anything outside Keystone\'s marked blocks are kept. Review the result in your git diff.',
    confirmLabel: picked.value.length === 1 ? 'Apply 1 change' : `Apply ${picked.value.length} changes`,
  })
  if (!ok) return
  applying.value = true
  try {
    const r = await api.post('optimize/apply', { project_id: p.id, actions: picked.value })
    toast('Wrote ' + r.written.join(', '), 'success', { duration: 6000, action: { label: 'Show folder', run: () => reveal(p.id) } })
    await run()
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    applying.value = false
  }
}
const projectOptions = computed(() => state.projects.map((p) => ({ value: p.id, label: p.name, icon: 'folder' })))
function pathMenu(e: MouseEvent, path: string, isFile = true) {
  const p = project.value
  if (!p) return
  openMenu(e, [
    { label: isFile ? 'Copy path' : 'Copy pattern', icon: 'copy', run: () => copyText(path) },
    isFile ? { label: 'Show in file explorer', icon: 'reveal', run: () => reveal(p.id, path) } : null,
  ])
}
function actionMenu(e: MouseEvent, a: any) {
  openMenu(e, [
    { label: openPreview.value === a.id ? 'Hide preview' : 'Preview', icon: 'book', run: () => (openPreview.value = openPreview.value === a.id ? '' : a.id) },
    { label: 'Copy what would be written', icon: 'copy', run: () => copyText(a.preview) },
    { label: 'Copy file name', icon: 'copy', run: () => copyText(a.file) },
  ])
}
watch(
  () => state.projectId,
  () => {
    scan.value = null
    if (project.value) run()
  },
  { immediate: true },
)
const kindLabel: Record<string, string> = { lockfile: 'Lockfile', generated: 'Generated', minified: 'Minified', binary: 'Binary', data: 'Data dump', large: 'Large source' }
</script>

<template>
  <div class="page">
    <div class="page-inner view-in">
      <div class="page-head">
        <div>
          <h1>Repo diet &amp; security checkup</h1>
          <p>
            Finds files that waste agent context and checks for exposed <span class="mono">.env</span> files, private keys, leaked secrets, and risky repo hooks — then writes the guard rails each CLI honours.
          </p>
        </div>
        <div class="head-actions">
          <Picker v-if="state.projects.length" :model-value="state.projectId" label="Project" heading="Project to scan" :options="projectOptions" style="min-width: 180px" @update:model-value="selectProject" />
          <button class="btn" :class="{ busy: busy && !!scan }" :disabled="busy || !project" @click="run"><span v-if="busy && scan" class="spin"></span><Icon v-else name="refresh" /> Scan again</button>
        </div>
      </div>

      <div v-if="!project" class="panel empty">
        <span class="icon-wrap"><Icon name="sieve" :size="20" /></span>
        <h3>Add a project first</h3>
        <p>Repo diet works on a project folder.</p>
        <button class="btn primary" style="margin-top: 12px" @click="go('workspace'), (overlays.picker = true)"><Icon name="folder-plus" /> Add a project</button>
      </div>
      <div v-else-if="failed && !scan" class="panel empty">
        <span class="icon-wrap"><Icon name="warn" :size="20" /></span>
        <h3>The scan didn't finish</h3>
        <p>{{ failed }}</p>
        <button class="btn" style="margin-top: 12px" @click="run"><Icon name="refresh" /> Try again</button>
      </div>
      <div v-else-if="!scan" class="sk-diet" role="status" :aria-label="'Scanning ' + project.name">
        <p class="muted scanning"><span class="spin"></span> Scanning {{ project.name }}</p>
        <span class="sk block" style="height: 96px"></span>
        <span class="sk" style="width: 160px; height: 18px; margin-top: 18px"></span>
        <span v-for="i in 3" :key="i" class="sk block" style="height: 84px"></span>
      </div>

      <div v-else class="report" :class="{ stale: busy }">
        <div class="summary panel">
          <div>
            <span class="k">Visible to agents</span>
            <strong class="v num">{{ tokens(scan.tokens_seen) }}</strong>
            <span class="small muted">tokens across {{ scan.files_seen.toLocaleString() }} files not excluded by .gitignore</span>
          </div>
          <div>
            <span class="k">Shielded by these rules</span>
            <strong class="v num accent">{{ tokens(scan.tokens_shielded) }}</strong>
            <span class="small muted">tokens of lockfiles, dumps, bundles and images an agent could otherwise read</span>
          </div>
          <div>
            <span class="k">Stack detected</span>
            <div class="chips">
              <span v-for="s in scan.stacks" :key="s" class="chip">{{ s }}</span>
              <span v-if="!scan.stacks.length" class="muted small">Nothing specific. Generic rules apply.</span>
            </div>
          </div>
        </div>

        <section v-if="sec" class="panel sec-card" :class="sec.status">
          <header class="sec-head">
            <div class="sec-head-l">
              <Icon :name="sec.status === 'clean' ? 'shield' : 'shield-alert'" :size="16" class="sec-ico" />
              <div>
                <div class="sec-title-row">
                  <h2>Security checkup</h2>
                  <span class="chip" :class="sec.status === 'clean' ? 'good' : sec.status === 'critical' ? 'bad' : 'warn'">
                    {{ secStatusLabel }}
                  </span>
                </div>
                <p class="small muted">
                  Zero-token local scan for <span class="mono">.env</span> &amp; key read shields, <span class="mono">.gitignore</span> hygiene, hardcoded secrets, and suspicious repo hooks.
                </p>
              </div>
            </div>
            <button type="button" class="btn sm quiet" @click="runDeepSecurityAudit">
              <Icon name="shield" :size="12" /> Deep /security-audit
            </button>
          </header>

          <div class="sec-grid">
            <div v-for="c in sec.checks" :key="c.id" class="sec-check" :class="c.status">
              <div class="sec-check-top">
                <span class="sec-dot" :class="c.status" aria-hidden="true"></span>
                <strong>{{ c.label }}</strong>
              </div>
              <p class="small muted">{{ c.detail }}</p>
            </div>
          </div>

          <div v-if="sec.sensitive_files?.length" class="sec-files small">
            <Icon name="lock" :size="13" class="sec-lock-ic" />
            <span class="muted">Sensitive files on disk:</span>
            <div class="sec-file-chips">
              <span
                v-for="sf in sec.sensitive_files"
                :key="sf"
                class="chip mono"
                :class="sec.tracked_sensitive_files?.includes(sf) ? 'bad' : sec.shields_done ? 'good' : 'warn'"
                @contextmenu="pathMenu($event, sf)"
              >
                {{ sf }}
              </span>
            </div>
          </div>

          <div v-if="sec.findings?.length" class="sec-findings-wrap">
            <button
              type="button"
              class="btn sm quiet sec-findings-toggle"
              :aria-expanded="showSecFindings"
              @click="showSecFindings = !showSecFindings"
            >
              <Icon name="warn" :size="12" />
              <span>{{ sec.findings.length }} security {{ sec.findings.length === 1 ? 'finding' : 'findings' }} to review</span>
              <Icon name="chevron" :size="13" class="twist" :class="{ open: showSecFindings }" />
            </button>
            <Transition name="fold">
              <div v-if="showSecFindings" class="fold">
                <div class="sec-findings">
                  <div v-for="(f, fi) in sec.findings" :key="(f.id || 'f') + ':' + fi" class="sec-finding">
                    <div class="sec-f-top">
                      <span class="chip" :class="f.severity === 'critical' || f.severity === 'high' ? 'bad' : 'warn'">{{ f.severity }}</span>
                      <strong>{{ f.title }}</strong>
                      <span v-if="f.file" class="mono small faint truncate">{{ f.file }}{{ f.line ? ':' + f.line : '' }}</span>
                    </div>
                    <p v-if="f.remediation" class="small muted">{{ f.remediation }}</p>
                  </div>
                </div>
              </div>
            </Transition>
          </div>
        </section>

        <section class="block">
          <h2>Changes to apply</h2>
          <div class="actions-list">
            <article v-for="a in scan.actions" :key="a.id" class="panel action" :class="{ done: a.done, on: picked.includes(a.id), sec: a.category === 'security' }" @contextmenu="actionMenu($event, a)">
              <label class="check">
                <input v-model="picked" type="checkbox" :value="a.id" :disabled="a.done" />
                <span>
                  <strong>{{ a.title }}</strong>
                  <span v-if="a.category === 'security'" class="chip accent"><Icon name="shield" :size="11" /> Security</span>
                  <span v-if="a.done" class="chip good"><Icon name="success" :size="12" /> In place</span>
                  <span v-else-if="a.optional" class="chip">Optional</span>
                </span>
              </label>
              <p class="muted small">{{ a.detail }}</p>
              <div class="fileline small">
                <span class="mono">{{ a.file }}</span>
                <button class="btn sm quiet" :aria-expanded="openPreview === a.id" @click="openPreview = openPreview === a.id ? '' : a.id">
                  {{ openPreview === a.id ? 'Hide' : 'Preview' }} <Icon name="chevron" :size="13" class="twist" :class="{ open: openPreview === a.id }" />
                </button>
              </div>
              <Transition name="fold">
                <div v-if="openPreview === a.id" class="fold"><pre class="preview mono">{{ a.preview }}</pre></div>
              </Transition>
            </article>
          </div>
          <div class="applybar">
            <span class="small muted">Existing settings and anything outside Keystone's marked blocks are kept.</span>
            <button class="btn primary" :class="{ busy: applying }" :disabled="busy || applying || !picked.length" @click="apply">
              <span v-if="applying" class="spin"></span>{{ picked.length ? `Apply ${picked.length} ${picked.length === 1 ? 'change' : 'changes'}` : 'Nothing to apply' }}
            </button>
          </div>
        </section>

        <div class="two">
          <section class="panel card">
            <h2>Paths to guard</h2>
            <div class="tablewrap">
              <table class="tbl">
                <thead>
                  <tr>
                    <th>Pattern</th>
                    <th>Why</th>
                    <th class="r">Files</th>
                    <th class="r">Tokens</th>
                  </tr>
                </thead>
                <tbody>
                  <tr v-for="r in scan.rules" :key="r.pattern" @contextmenu="pathMenu($event, r.pattern, false)">
                    <td class="mono">{{ r.pattern }}</td>
                    <td class="muted">{{ r.why }}</td>
                    <td class="r num">{{ r.files || '' }}</td>
                    <td class="r num">{{ r.tokens ? tokens(r.tokens) : '' }}</td>
                  </tr>
                </tbody>
              </table>
            </div>
            <p v-if="!scan.rules.length" class="small muted">Nothing risky found. This repo is already lean.</p>
          </section>

          <section class="panel card">
            <h2>Heaviest single files</h2>
            <div v-for="h in scan.hogs" :key="h.path" class="hog" @contextmenu="pathMenu($event, h.path)">
              <span class="chip" :class="h.kind === 'large' ? 'warn' : ''">{{ kindLabel[h.kind] || h.kind }}</span>
              <span v-tip="h.path" class="mono truncate">{{ h.path }}</span>
              <span class="num">{{ tokens(h.tokens) }}</span>
            </div>
            <p v-if="!scan.hogs.length" class="small muted">No single file over about 5k tokens.</p>

            <h2 style="margin-top: 14px">Instruction files</h2>
            <p class="small muted">Loaded into every session, so keep root files under 200 human-written lines (move path-specific rules to <code>.claude/rules/*.md</code>).</p>
            <template v-for="f in scan.instruction_files.filter((x: any) => x.exists)" :key="f.name">
              <div class="hog" @contextmenu="pathMenu($event, f.name)">
                <span class="chip" :class="f.heavy ? 'warn' : 'good'">{{ f.over_200_lines ? '>200 lines' : f.heavy ? 'Heavy' : 'Fine' }}</span>
                <span class="mono truncate">{{ f.name }}</span>
                <span class="num">{{ f.lines ? `${f.lines}L · ` : '' }}{{ tokens(f.tokens) }}</span>
              </div>
              <p v-if="f.advice" class="small muted" style="margin: 2px 0 8px 4px">{{ f.advice }}</p>
            </template>
            <p v-if="!scan.instruction_files.some((x: any) => x.exists)" class="small muted">None yet. Applying the instruction rules creates AGENTS.md and CLAUDE.md.</p>
          </section>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.report {
  transition: opacity var(--t-med) ease;
}
.report.stale {
  opacity: 0.55;
}
.sk-diet {
  display: grid;
  gap: 10px;
}
.scanning {
  display: flex;
  align-items: center;
  gap: 9px;
}
.action {
  transition: border-color var(--t-fast) ease;
}
.action.on {
  border-color: var(--line-strong);
}
.twist {
  transition: transform var(--t-med) var(--ease-out);
}
.twist.open {
  transform: rotate(90deg);
}
.hog {
  border-radius: var(--r-sm);
}
tbody tr {
  transition: background-color var(--t-fast) ease;
}
tbody tr:hover {
  background: var(--hover);
}
.head-actions {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}
.summary {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 16px 20px;
  padding: 16px 18px;
}
.summary > div {
  display: grid;
  gap: 2px;
  align-content: start;
  min-width: 0;
}
.k {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ink-2);
}
.v {
  font-size: 30px;
  font-weight: 800;
  font-variation-settings: 'wdth' 110;
  letter-spacing: -0.02em;
  line-height: 1.15;
}
.v.accent {
  color: var(--accent-strong);
}
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-top: 6px;
}
.block {
  margin-top: 26px;
}
.block > h2 {
  margin-bottom: 10px;
}
.actions-list {
  display: grid;
  gap: 10px;
}
.action {
  padding: 12px 14px;
  display: grid;
  gap: 6px;
}
.action.done {
  opacity: 0.75;
}
.check {
  display: flex;
  gap: 10px;
  align-items: flex-start;
  cursor: pointer;
}
.check input {
  margin-top: 4px;
  accent-color: var(--accent);
}
.check span {
  display: flex;
  gap: 8px;
  align-items: center;
  flex-wrap: wrap;
}
.action p,
.fileline,
.preview {
  margin-left: 23px;
}
.fileline {
  display: flex;
  align-items: center;
  gap: 10px;
  color: var(--ink-2);
}
.preview {
  padding: 10px 12px;
  background: var(--code-bg);
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  max-height: 280px;
  overflow: auto;
  white-space: pre-wrap;
  font-size: 12px;
}
.applybar {
  display: flex;
  justify-content: space-between;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px 12px;
  margin-top: 12px;
}
.tablewrap {
  overflow-x: auto;
  min-width: 0;
  max-width: 100%;
}
.two {
  display: grid;
  grid-template-columns: minmax(0, 1.2fr) minmax(0, 1fr);
  gap: 12px;
  margin-top: 26px;
}
.card {
  padding: 16px 18px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.hog {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) auto;
  gap: 8px;
  align-items: center;
  font-size: 12.5px;
}
.sec-card {
  margin-top: 16px;
  padding: 15px 18px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.sec-card.critical {
  border-color: color-mix(in srgb, var(--bad) 45%, var(--line));
}
.sec-card.attention {
  border-color: color-mix(in srgb, var(--warn) 40%, var(--line));
}
.sec-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}
.sec-head-l {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  min-width: 0;
  flex: 1;
}
.sec-ico {
  flex: none;
  margin-top: 3px;
  color: var(--good);
}
.sec-card.attention .sec-ico {
  color: var(--warn);
}
.sec-card.critical .sec-ico {
  color: var(--bad);
}
.sec-title-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.sec-title-row h2 {
  margin: 0;
  font-size: 15px;
}
.sec-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
}
.sec-check {
  padding: 9px 11px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--sunken) 40%, var(--surface));
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.sec-check.critical {
  border-color: color-mix(in srgb, var(--bad) 38%, var(--line));
}
.sec-check.warn {
  border-color: color-mix(in srgb, var(--warn) 34%, var(--line));
}
.sec-check-top {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12.5px;
}
.sec-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  flex: none;
  background: var(--good);
}
.sec-dot.warn {
  background: var(--warn);
}
.sec-dot.critical {
  background: var(--bad);
}
.sec-files {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  padding-top: 4px;
  border-top: 1px solid var(--line);
}
.sec-lock-ic {
  color: var(--ink-2);
  flex: none;
}
.sec-file-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.sec-findings-wrap {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.sec-findings-toggle {
  align-self: flex-start;
}
.sec-findings {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-top: 4px;
}
.sec-finding {
  padding: 8px 10px;
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  background: var(--surface);
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.sec-f-top {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-wrap: wrap;
  font-size: 12.5px;
}
@container page (inline-size < 840px) {
  .summary,
  .sec-grid,
  .two {
    grid-template-columns: minmax(0, 1fr);
  }
}
@media (max-width: 980px) {
  .summary,
  .sec-grid,
  .two {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
