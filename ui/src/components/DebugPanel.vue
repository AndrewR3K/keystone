<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { go, project } from '../store'
import { act, openProjectPicker } from '../ui'
import {
  addWatch,
  clearBreakpoints,
  dbg,
  debugAction,
  loadDebugConfigs,
  refreshDebugState,
  removeBreakpoint,
  removeWatch,
  selectDebugFrame,
  setBreakpointCondition,
  setBreakpointEnabled,
  startDebug,
  stopDebug,
} from '../debug'
import Icon from './Icon.vue'
import FileIcon from './FileIcon.vue'

const props = defineProps<{ active: boolean }>()

const watchInput = ref('')
const editingBpId = ref('')
const editingCond = ref('')

const isActive = computed(() => dbg.status === 'launching' || dbg.status === 'running' || dbg.status === 'paused')

function submitWatch() {
  if (!watchInput.value.trim()) return
  addWatch(watchInput.value)
  watchInput.value = ''
}

function startCondEdit(id: string, cur: string) {
  editingBpId.value = id
  editingCond.value = cur
}
function commitCond(id: string) {
  setBreakpointCondition(id, editingCond.value.trim())
  editingBpId.value = ''
}

function jumpTo(path: string, line: number) {
  if (!path || path.startsWith('node:')) return
  go('code')
  act('debug:jump', { path, line })
}

watch(
  () => [props.active, project.value?.id] as const,
  ([actv, pid]) => {
    if (pid) void loadDebugConfigs(pid)
    if (actv) void refreshDebugState()
  },
  { immediate: true },
)

onMounted(() => void refreshDebugState())
</script>

<template>
  <div class="dbg-pane">
    <div v-if="!project" class="dbg-empty">
      <Icon name="bug" :size="22" class="faint" />
      <strong>No project open</strong>
      <p class="small muted">Open a project folder to set breakpoints, step through code, and inspect variables.</p>
      <button type="button" class="btn sm primary" @click="openProjectPicker('open')"><Icon name="folder-plus" :size="13" /> Open project</button>
    </div>

    <template v-else>
      <!-- Launch bar -->
      <header class="dbg-launch">
        <div class="dbg-launch-row">
          <select v-model="dbg.selectedConfigId" class="field dbg-select" aria-label="Debug configuration">
            <option v-for="c in dbg.configs" :key="c.id" :value="c.id">
              {{ c.name }}{{ c.source === '.vscode/launch.json' ? ' (launch.json)' : '' }}
            </option>
          </select>
          <button
            v-if="!isActive"
            type="button"
            class="btn sm primary"
            :disabled="dbg.busy"
            v-tip.bottom="'Start debugging (F5)'"
            @click="startDebug()"
          >
            <span v-if="dbg.busy" class="spin sm"></span>
            <Icon v-else name="play" :size="12" /> Run
          </button>
          <button
            v-else
            type="button"
            class="btn sm dbg-stop"
            v-tip.bottom="'Stop debugging (Shift+F5)'"
            @click="stopDebug"
          >
            <Icon name="stop" :size="12" /> Stop
          </button>
        </div>

        <div class="dbg-meta small">
          <label class="check">
            <input v-model="dbg.stopOnEntry" type="checkbox" />
            <span class="muted">Stop on entry</span>
          </label>
          <span class="grow"></span>
          <span class="chip" :class="dbg.status === 'paused' ? 'accent' : dbg.status === 'running' ? 'good' : ''">
            {{ dbg.status === 'paused' ? 'Paused' : dbg.status === 'running' ? 'Running' : dbg.status === 'launching' ? 'Starting…' : 'Idle' }}
          </span>
        </div>

        <!-- Step controls when active -->
        <div v-if="isActive" class="dbg-steps" role="toolbar" aria-label="Debugger controls">
          <button
            v-if="dbg.status === 'paused'"
            type="button"
            class="btn sm primary"
            v-tip.bottom="'Continue (F5)'"
            @click="debugAction('continue')"
          >
            <Icon name="play" :size="12" /> Continue
          </button>
          <button
            v-else
            type="button"
            class="btn sm"
            v-tip.bottom="'Pause (F6)'"
            @click="debugAction('pause')"
          >
            Pause
          </button>
          <button type="button" class="btn sm quiet" :disabled="dbg.status !== 'paused'" v-tip.bottom="'Step Over (F10)'" @click="debugAction('step_over')">
            Over
          </button>
          <button type="button" class="btn sm quiet" :disabled="dbg.status !== 'paused'" v-tip.bottom="'Step Into (F11)'" @click="debugAction('step_into')">
            Into
          </button>
          <button type="button" class="btn sm quiet" :disabled="dbg.status !== 'paused'" v-tip.bottom="'Step Out (Shift+F11)'" @click="debugAction('step_out')">
            Out
          </button>
          <button type="button" class="icon-btn" v-tip.bottom="'Restart'" aria-label="Restart debug session" @click="startDebug()">
            <Icon name="refresh" :size="13" />
          </button>
        </div>

        <p v-if="dbg.error" class="small dbg-err">{{ dbg.error }}</p>
      </header>

      <div class="dbg-scroll">
        <!-- Variables -->
        <details class="dbg-sec" open>
          <summary><span>Variables</span><span v-if="dbg.scopes.length" class="faint num">{{ dbg.scopes.reduce((a, s) => a + s.variables.length, 0) }}</span></summary>
          <div class="dbg-sec-body">
            <p v-if="dbg.status !== 'paused'" class="small faint dbg-pad">Pause or hit a breakpoint to inspect local variables.</p>
            <p v-else-if="!dbg.scopes.length" class="small faint dbg-pad">No local variables in this frame.</p>
            <details v-for="sc in dbg.scopes" :key="sc.name" class="dbg-scope" open>
              <summary class="small">{{ sc.name }} <span class="faint">({{ sc.variables.length }})</span></summary>
              <div class="dbg-vars mono">
                <div v-for="v in sc.variables" :key="v.name" class="dbg-var">
                  <span class="dbg-vn">{{ v.name }}</span>
                  <span class="faint">=</span>
                  <span class="dbg-vv truncate" :class="v.kind" :title="v.value">{{ v.value }}</span>
                </div>
              </div>
            </details>
          </div>
        </details>

        <!-- Watch -->
        <details class="dbg-sec" open>
          <summary><span>Watch</span><span v-if="dbg.watches.length" class="faint num">{{ dbg.watches.length }}</span></summary>
          <div class="dbg-sec-body">
            <div class="dbg-watch-add">
              <input
                v-model="watchInput"
                class="field mono grow"
                placeholder="Add watch expression…"
                @keydown.enter="submitWatch"
              />
              <button type="button" class="icon-btn" aria-label="Add watch" @click="submitWatch"><Icon name="plus" :size="14" /></button>
            </div>
            <div v-if="dbg.watches.length" class="dbg-vars mono">
              <div v-for="w in dbg.watches" :key="w.id" class="dbg-var">
                <span class="dbg-vn">{{ w.expr }}</span>
                <span class="faint">=</span>
                <span class="dbg-vv truncate" :class="w.ok ? w.kind : 'err'" :title="w.value">{{ w.value }}</span>
                <button type="button" class="icon-btn dbg-x" aria-label="Remove watch" @click="removeWatch(w.id)"><Icon name="x" :size="11" /></button>
              </div>
            </div>
          </div>
        </details>

        <!-- Call Stack -->
        <details class="dbg-sec" open>
          <summary><span>Call Stack</span><span v-if="dbg.frames.length" class="faint num">{{ dbg.frames.length }}</span></summary>
          <div class="dbg-sec-body">
            <p v-if="!dbg.frames.length" class="small faint dbg-pad">Not paused.</p>
            <button
              v-for="(f, i) in dbg.frames"
              :key="f.id + ':' + i"
              type="button"
              class="dbg-row"
              :class="{ on: i === dbg.activeFrame }"
              @click="selectDebugFrame(i)"
            >
              <span class="truncate">{{ f.name }}</span>
              <span class="mono faint small truncate">{{ f.path }}:{{ f.line }}</span>
            </button>
          </div>
        </details>

        <!-- Breakpoints -->
        <details class="dbg-sec" open>
          <summary>
            <span>Breakpoints</span>
            <span v-if="dbg.breakpoints.length" class="faint num">{{ dbg.breakpoints.length }}</span>
            <span class="grow"></span>
            <button
              v-if="dbg.breakpoints.length"
              type="button"
              class="icon-btn dbg-x"
              v-tip="'Remove all breakpoints'"
              aria-label="Clear all breakpoints"
              @click.stop="clearBreakpoints"
            >
              <Icon name="trash" :size="12" />
            </button>
          </summary>
          <div class="dbg-sec-body">
            <p v-if="!dbg.breakpoints.length" class="small faint dbg-pad">Click the left line gutter in Code (or press F9) to set breakpoints.</p>
            <div v-for="bp in dbg.breakpoints" :key="bp.id" class="dbg-bp-wrap">
              <div class="dbg-bp">
                <input
                  type="checkbox"
                  :checked="bp.enabled"
                  :aria-label="'Toggle breakpoint at ' + bp.path + ':' + bp.line"
                  @change="setBreakpointEnabled(bp.id, ($event.target as HTMLInputElement).checked)"
                />
                <span class="bp-dot" :class="{ off: !bp.enabled, cond: !!bp.condition }"></span>
                <button type="button" class="dbg-bp-btn" @click="jumpTo(bp.path, bp.line)">
                  <FileIcon :name="bp.path.split('/').pop() || bp.path" :size="14" />
                  <span class="truncate">{{ bp.path.split('/').pop() }}</span>
                  <span class="mono faint small">:{{ bp.line }}</span>
                </button>
                <button
                  type="button"
                  class="icon-btn dbg-x"
                  v-tip="'Edit condition'"
                  aria-label="Edit condition"
                  @click="startCondEdit(bp.id, bp.condition)"
                >
                  <Icon name="edit" :size="11" />
                </button>
                <button type="button" class="icon-btn dbg-x" aria-label="Remove breakpoint" @click="removeBreakpoint(bp.id)">
                  <Icon name="x" :size="11" />
                </button>
              </div>
              <div v-if="editingBpId === bp.id" class="dbg-cond-edit">
                <input
                  v-model="editingCond"
                  class="field mono grow"
                  placeholder="Condition, e.g. count > 5"
                  @keydown.enter="commitCond(bp.id)"
                  @keydown.esc.stop="editingBpId = ''"
                />
                <button type="button" class="btn sm primary" @click="commitCond(bp.id)">Save</button>
              </div>
              <p v-else-if="bp.condition" class="small mono muted dbg-cond-hint">when: {{ bp.condition }}</p>
            </div>
          </div>
        </details>
      </div>
    </template>
  </div>
</template>

<style scoped>
.dbg-pane {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-width: 0;
  min-height: 0;
  background: var(--surface);
  overflow: hidden;
}
.dbg-empty {
  display: grid;
  justify-items: center;
  align-content: center;
  gap: 8px;
  flex: 1;
  padding: 28px 24px;
  text-align: center;
}
.dbg-launch {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 10px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
}
.dbg-launch-row {
  display: flex;
  align-items: center;
  gap: 6px;
}
.dbg-select {
  flex: 1;
  min-width: 0;
  height: 28px;
  font-size: 12px;
}
.dbg-stop {
  background: var(--danger);
  border-color: var(--danger);
  color: #fff;
}
.dbg-meta {
  display: flex;
  align-items: center;
  gap: 8px;
}
.dbg-steps {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
  padding-top: 2px;
}
.dbg-err {
  color: var(--bad);
  margin: 0;
}
.dbg-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}
.dbg-sec {
  border-bottom: 1px solid var(--line);
}
.dbg-sec > summary {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 10px;
  font-size: 11.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--ink-2);
  background: var(--page);
  cursor: pointer;
  user-select: none;
  list-style: none;
}
.dbg-sec > summary::-webkit-details-marker {
  display: none;
}
.dbg-sec-body {
  padding: 4px 0 6px;
}
.dbg-pad {
  padding: 6px 12px;
  margin: 0;
}
.dbg-scope > summary {
  padding: 3px 12px;
  font-weight: 600;
  color: var(--ink-2);
  cursor: pointer;
}
.dbg-vars {
  display: flex;
  flex-direction: column;
  padding: 0 10px;
  font-size: 12px;
}
.dbg-var {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 2px 4px;
  border-radius: 4px;
}
.dbg-var:hover {
  background: var(--hover);
}
.dbg-vn {
  color: var(--series-1);
  flex: none;
}
.dbg-vv {
  color: var(--ink);
  flex: 1;
  min-width: 0;
}
.dbg-vv.string {
  color: var(--good);
}
.dbg-vv.number,
.dbg-vv.int,
.dbg-vv.float {
  color: var(--warn);
}
.dbg-vv.err,
.dbg-vv.error {
  color: var(--bad);
}
.dbg-watch-add {
  display: flex;
  gap: 4px;
  padding: 4px 10px 6px;
}
.dbg-watch-add .field {
  height: 26px;
  font-size: 12px;
}
.dbg-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  padding: 5px 12px;
  border: 0;
  background: transparent;
  color: var(--ink);
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
}
.dbg-row:hover {
  background: var(--hover);
}
.dbg-row.on {
  background: var(--accent-wash);
  color: var(--accent-strong);
  font-weight: 600;
}
.dbg-bp-wrap {
  padding: 2px 8px;
}
.dbg-bp {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 26px;
}
.bp-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: #e53935;
  flex: none;
}
.bp-dot.off {
  background: var(--ink-3);
  opacity: 0.5;
}
.bp-dot.cond {
  box-shadow: 0 0 0 2px color-mix(in srgb, #e53935 35%, transparent);
}
.dbg-bp-btn {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 5px;
  border: 0;
  background: transparent;
  color: var(--ink);
  font-size: 12.5px;
  cursor: pointer;
  padding: 2px 4px;
  border-radius: 4px;
}
.dbg-bp-btn:hover {
  background: var(--hover);
}
.dbg-cond-edit {
  display: flex;
  gap: 5px;
  padding: 4px 0 4px 20px;
}
.dbg-cond-edit .field {
  height: 25px;
  font-size: 12px;
}
.dbg-cond-hint {
  margin: 0 0 4px 24px;
  font-size: 11px;
}
.dbg-x {
  width: 20px;
  height: 20px;
}
.grow {
  flex: 1;
}
</style>
