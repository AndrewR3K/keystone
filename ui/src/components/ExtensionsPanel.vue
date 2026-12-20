<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { go, project, setSettingsTab } from '../store'
import { copyText } from '../ui'
import { extState, installPlugin, refreshExtensions, startAzurite, stopAzurite, togglePlugin } from '../extensions'
import Icon from './Icon.vue'

const props = defineProps<{ active?: boolean; compact?: boolean }>()

const q = ref('')
const showVscode = ref(true)

const filteredPlugins = computed(() => {
  const s = q.value.trim().toLowerCase()
  if (!s) return extState.plugins
  return extState.plugins.filter((p) => (p.name + ' ' + p.id + ' ' + p.description + ' ' + p.category).toLowerCase().includes(s))
})

const filteredVscode = computed(() => {
  const s = q.value.trim().toLowerCase()
  if (!s) return extState.vscodeExtensions
  return extState.vscodeExtensions.filter((e) => (e.name + ' ' + e.id + ' ' + e.description).toLowerCase().includes(s))
})

function sourceLabel(src: string): string {
  if (src === 'vscode') return 'From VS Code'
  if (src === 'keystone') return 'Active'
  if (src === 'path') return 'On PATH'
  if (src === 'project') return 'Nuxt detected'
  if (src === 'built-in') return 'Built-in'
  if (src === 'remote') return 'Official Remote'
  if (src === 'vscode-pylance') return 'VS Code Pylance'
  return 'Not installed'
}

function openOfficialSettings() {
  setSettingsTab('integrations')
  go('seats')
}

watch(
  () => [props.active, project.value?.id] as const,
  ([a]) => {
    if (a || !extState.loaded) void refreshExtensions()
  },
  { immediate: true },
)
onMounted(() => !extState.loaded && void refreshExtensions())
</script>

<template>
  <div class="ext-pane" :class="{ compact }">
    <header class="ext-head">
      <div class="ext-search">
        <Icon name="search" :size="13" class="faint" />
        <input v-model="q" type="text" placeholder="Filter plugins & VS Code extensions…" aria-label="Filter extensions" />
        <button v-if="q" type="button" class="icon-btn" aria-label="Clear filter" @click="q = ''"><Icon name="x" :size="12" /></button>
      </div>
      <button type="button" class="icon-btn" v-tip.bottom="'Rescan plugins & VS Code extensions'" aria-label="Refresh extensions" @click="refreshExtensions">
        <Icon name="refresh" :size="13" :class="{ turning: extState.loading }" />
      </button>
    </header>

    <div class="ext-scroll">
      <section class="ext-sec">
        <div class="ext-sec-head small">
          <span>Keystone Plugins &amp; Language Servers</span>
          <span class="faint num">{{ filteredPlugins.length }}</span>
        </div>

        <div class="ext-list">
          <article v-for="p in filteredPlugins" :key="p.id" class="ext-card panel">
            <div class="ext-top">
              <div class="ext-title-wrap">
                <strong class="truncate">{{ p.name }}</strong>
                <span v-if="p.official" class="chip good"><Icon name="verified" :size="11" /> {{ p.publisher }} · Official</span>
                <span v-else class="chip" :class="p.installed ? 'good' : ''">{{ sourceLabel(p.source) }}</span>
                <span class="chip">{{ p.category }}</span>
              </div>
              <input
                class="switch"
                type="checkbox"
                role="switch"
                :aria-label="'Enable ' + p.name"
                :checked="p.enabled"
                @change="togglePlugin(p.id, ($event.target as HTMLInputElement).checked)"
              />
            </div>

            <p class="small muted ext-desc">{{ p.description }}</p>

            <div v-if="p.official_mcp_id && !compact" class="ext-foot">
              <span class="small faint">Configure OAuth, Tenant ID, or Work IQ in Integrations</span>
              <span class="grow"></span>
              <button type="button" class="btn sm quiet" @click="openOfficialSettings">
                <Icon name="plug" :size="12" /> Configure
              </button>
            </div>

            <!-- Azurite live service controls -->
            <div v-if="p.id === 'azurite.azurite' && p.installed && p.service" class="az-box">
              <div class="az-row">
                <span class="chip" :class="p.service.running ? 'good' : ''">
                  {{ p.service.running ? 'Running' : 'Stopped' }}
                </span>
                <span class="mono small faint">Blob :{{ p.service.blob_port }} · Queue :{{ p.service.queue_port }} · Table :{{ p.service.table_port }}</span>
                <span class="grow"></span>
                <button v-if="!p.service.running" type="button" class="btn sm primary" @click="startAzurite()">
                  <Icon name="play" :size="12" /> Start
                </button>
                <button v-else type="button" class="btn sm quiet" @click="stopAzurite()">
                  <Icon name="stop" :size="12" /> Stop
                </button>
                <button
                  type="button"
                  class="btn sm quiet"
                  v-tip="'Copy Azurite connection string'"
                  @click="copyText(p.service.connection_string, 'Connection string copied')"
                >
                  <Icon name="copy" :size="12" /> Conn string
                </button>
              </div>
              <pre v-if="p.service.logs?.length" class="az-log mono">{{ p.service.logs.slice(-4).join('\n') }}</pre>
            </div>

            <!-- Install action when not yet installed -->
            <div v-if="!p.installed && p.can_install" class="ext-foot">
              <span class="mono faint small truncate">{{ p.install_hint }}</span>
              <span class="grow"></span>
              <button
                type="button"
                class="btn sm primary"
                :disabled="p.job?.state === 'running'"
                @click="installPlugin(p.id)"
              >
                <span v-if="p.job?.state === 'running'" class="spin sm"></span>
                <Icon v-else name="download" :size="12" />
                {{ p.job?.state === 'running' ? 'Installing…' : 'Install' }}
              </button>
            </div>
            <p v-if="p.job?.state === 'failed' && p.job.error" class="small ext-err">{{ p.job.error }}</p>
          </article>
        </div>
      </section>

      <!-- Scanned local ~/.vscode/extensions -->
      <section class="ext-sec">
        <button type="button" class="ext-sec-head ext-sec-toggle small" @click="showVscode = !showVscode">
          <Icon name="chevron" :size="13" class="twist" :class="{ open: showVscode }" />
          <span>Detected in VS Code</span>
          <span class="faint num">{{ filteredVscode.length }}</span>
        </button>

        <div v-if="showVscode" class="vs-list">
          <p v-if="!filteredVscode.length" class="small faint ext-pad">
            No local VS Code extensions found in <span class="mono">~/.vscode/extensions</span>.
          </p>
          <div v-for="e in filteredVscode" :key="e.id" class="vs-row">
            <div class="vs-top">
              <strong class="small truncate">{{ e.name }}</strong>
              <span class="mono faint vs-ver">{{ e.version }}</span>
              <span v-if="e.keystone_bridge" class="chip good vs-bridge">Bridged</span>
            </div>
            <p class="small faint truncate vs-id">{{ e.id }}<template v-if="e.keystone_bridge"> · {{ e.keystone_bridge }}</template></p>
          </div>
        </div>
      </section>
    </div>
  </div>
</template>

<style scoped>
.ext-pane {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-width: 0;
  min-height: 0;
  background: var(--surface);
  overflow: hidden;
}
.ext-pane.compact {
  background: transparent;
  height: auto;
}
.ext-head {
  flex: none;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 8px 10px;
  border-bottom: 1px solid var(--line);
  background: var(--page);
}
.ext-pane.compact .ext-head {
  padding: 0 0 10px;
  background: transparent;
  border-bottom: 0;
}
.ext-search {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 0 6px 0 9px;
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  background: var(--surface);
}
.ext-search input {
  flex: 1;
  min-width: 0;
  border: 0;
  outline: 0;
  background: transparent;
  color: var(--ink);
  font-size: 12.5px;
}
.ext-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 10px;
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.ext-pane.compact .ext-scroll {
  padding: 0;
  overflow: visible;
}
.ext-sec {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.ext-sec-head {
  display: flex;
  align-items: center;
  gap: 6px;
  font-weight: 700;
  font-size: 11.5px;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--ink-2);
}
.ext-sec-toggle {
  border: 0;
  background: transparent;
  padding: 2px 0;
  cursor: pointer;
  text-align: left;
}
.ext-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.ext-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px 12px;
}
.ext-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.ext-title-wrap {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  min-width: 0;
}
.ext-desc {
  margin: 0;
  line-height: 1.42;
}
.ext-foot {
  display: flex;
  align-items: center;
  gap: 8px;
  padding-top: 4px;
  border-top: 1px solid var(--line);
}
.ext-err {
  color: var(--bad);
  margin: 0;
}
.az-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px;
  border-radius: var(--r-sm);
  background: var(--page);
  border: 1px solid var(--line);
}
.az-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}
.az-log {
  margin: 0;
  padding: 6px 8px;
  border-radius: 4px;
  background: var(--code-bg);
  font-size: 11px;
  line-height: 1.4;
  max-height: 76px;
  overflow: auto;
  white-space: pre-wrap;
}
.vs-list {
  display: flex;
  flex-direction: column;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--page);
  overflow: hidden;
}
.vs-row {
  padding: 7px 10px;
  border-bottom: 1px solid var(--line);
}
.vs-row:last-child {
  border-bottom: 0;
}
.vs-top {
  display: flex;
  align-items: center;
  gap: 6px;
}
.vs-ver {
  font-size: 11px;
}
.vs-bridge {
  margin-left: auto;
  font-size: 10.5px;
}
.vs-id {
  margin: 2px 0 0;
  font-size: 11.5px;
}
.ext-pad {
  padding: 10px;
  margin: 0;
}
.turning {
  animation: spin 800ms linear infinite;
}
.twist {
  transition: transform var(--t-fast) ease;
}
.twist.open {
  transform: rotate(90deg);
}
.grow {
  flex: 1;
}
</style>
