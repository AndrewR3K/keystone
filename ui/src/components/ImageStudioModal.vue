<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue'
import { api } from '../api'
import { go, openSettings, project } from '../store'
import { act, copyText, toast } from '../ui'
import Icon from './Icon.vue'
import Modal from './Modal.vue'
import Picker from './Picker.vue'

const emit = defineEmits<{ close: [] }>()

interface GenImage {
  id: string
  filename: string
  name: string
  kind: 'image'
  path: string
  url: string
  mime: string
  size: number
  provider: string
  model: string
  aspect_ratio: string
  prompt: string
  note?: string
  created_at: number
}

const status = ref<any>(null)
const loading = ref(true)
const generating = ref(false)
const current = ref<GenImage | null>(null)
const recent = ref<GenImage[]>([])

const form = reactive({
  prompt: '',
  provider: 'auto',
  model: '',
  aspect: '1:1',
  imageSize: '1K',
  transparent: false,
  saveRel: '',
})

const PROVIDER_OPTS = computed(() => {
  const st = status.value
  return [
    { value: 'auto', label: 'Auto (best configured)', hint: 'API -> OpenRouter -> Signed-in CLI -> Local' },
    { value: 'codex_cli', label: 'Codex CLI (signed-in)', hint: st?.codex_cli?.configured ? 'Ready · built-in image gen' : 'Codex CLI not signed in' },
    { value: 'gemini_cli', label: 'Gemini CLI (signed-in)', hint: st?.gemini_cli?.configured ? 'Ready · Google CLI / nanobanana' : 'Gemini CLI not signed in' },
    { value: 'openrouter', label: 'OpenRouter', hint: st?.openrouter?.configured ? 'Ready · Gemini / GPT-5 / FLUX' : 'Needs OpenRouter key' },
    { value: 'gemini', label: 'Gemini API (Nano Banana)', hint: st?.gemini?.configured ? 'Ready · Nano Banana 2.1 / 3' : 'Needs GEMINI_API_KEY' },
    { value: 'openai', label: 'OpenAI API', hint: st?.openai?.configured ? 'Ready · GPT Image 1 / DALL-E 3' : 'Needs OPENAI_API_KEY' },
    { value: 'local', label: 'Local / Custom URL', hint: st?.local?.configured ? 'Ready · local endpoint' : 'OpenAI-compatible URL' },
  ]
})

const ASPECT_OPTS = [
  { value: '1:1', label: '1:1 Square' },
  { value: '16:9', label: '16:9 Wide' },
  { value: '9:16', label: '9:16 Portrait' },
  { value: '4:3', label: '4:3 Standard' },
  { value: '3:4', label: '3:4 Vertical' },
  { value: '3:2', label: '3:2 Photo' },
]

const SIZE_OPTS = [
  { value: '1K', label: '1K (Fast)' },
  { value: '2K', label: '2K (Crisp)' },
  { value: '4K', label: '4K (Ultra)' },
]

const effectiveProvider = computed(() => {
  if (form.provider !== 'auto') return form.provider
  return status.value?.active_provider || ''
})

const modelOptions = computed(() => {
  const st = status.value
  if (!st) return [{ value: '', label: 'Provider default' }]
  const eff = effectiveProvider.value
  const list =
    eff === 'openai'
      ? st.openai?.models || []
      : eff === 'gemini'
        ? st.gemini?.models || []
        : eff === 'openrouter'
          ? st.openrouter?.models || []
          : eff === 'codex_cli'
            ? st.codex_cli?.models || []
            : eff === 'gemini_cli'
              ? st.gemini_cli?.models || []
              : []
  const def =
    eff === 'openai'
      ? st.openai?.default_model
      : eff === 'gemini'
        ? st.gemini?.default_model
        : eff === 'openrouter'
          ? st.openrouter?.default_model
          : eff === 'codex_cli'
            ? 'Codex built-in'
            : eff === 'gemini_cli'
              ? 'Gemini CLI'
              : st.local?.default_model
  return [
    { value: '', label: def ? `Default (${def})` : 'Provider default' },
    ...list.map((m: any) => ({ value: m.id, label: m.label, hint: m.hint })),
  ]
})

const canGenerate = computed(() => !!form.prompt.trim() && !!status.value?.ready && !generating.value)

async function loadStatus() {
  loading.value = true
  try {
    const r = await api.get('media/status')
    status.value = r
    form.aspect = r.default_aspect_ratio || '1:1'
    recent.value = r.recent || []
    if (!current.value && recent.value.length) current.value = recent.value[0]
  } catch (e: any) {
    toast(e?.message || 'Could not load image generation status', 'error')
  } finally {
    loading.value = false
  }
}

async function runGenerate() {
  if (!canGenerate.value) return
  generating.value = true
  try {
    let outputPath = ''
    const rel = form.saveRel.trim()
    if (rel) {
      if (/^[a-zA-Z]:[\\/]|^\//.test(rel) || !project.value?.path) {
        outputPath = rel
      } else {
        const sep = project.value.path.includes('\\') ? '\\' : '/'
        outputPath = project.value.path.replace(/[\\/]+$/, '') + sep + rel.replace(/^[\\/]+/, '')
      }
    }
    const res: GenImage = await api.post('media/generate', {
      prompt: form.prompt.trim(),
      provider: form.provider,
      model: form.model,
      aspect_ratio: form.aspect,
      image_size: effectiveProvider.value === 'gemini' ? form.imageSize : '',
      transparent: form.transparent,
      output_path: outputPath,
    })
    current.value = res
    recent.value = [res, ...recent.value.filter((x) => x.id !== res.id)].slice(0, 12)
    toast(`Generated with ${res.model}`, 'success', { duration: 2200 })
  } catch (e: any) {
    toast(e?.message || 'Image generation failed', 'error')
  } finally {
    generating.value = false
  }
}

function attachToChat(img: GenImage) {
  go('workspace')
  act('composer:attach', {
    id: img.id,
    name: img.name || img.filename,
    kind: 'image',
    mime: img.mime || 'image/png',
    size: img.size || 0,
    path: img.path,
    url: img.url,
  })
  emit('close')
  toast('Attached generated image to chat', 'success', { duration: 1800 })
}

function openMediaSettings() {
  emit('close')
  openSettings('models')
}

onMounted(() => void loadStatus())
</script>

<template>
  <Modal title="Generate image" :width="860" @close="emit('close')">
    <div class="im-wrap">
      <div v-if="!loading && !status?.ready" class="im-warn small" role="status">
        <Icon name="warn" :size="15" />
        <span class="grow">No image provider ready yet. Sign in to Codex CLI / Gemini CLI, or add a Gemini, OpenAI, OpenRouter API key, or local URL in Settings.</span>
        <button type="button" class="btn sm primary" @click="openMediaSettings">Configure in Settings</button>
      </div>

      <div class="im-cols">
        <form class="im-form" @submit.prevent="runGenerate">
          <div>
            <label class="lbl" for="im-prompt">Prompt</label>
            <textarea
              id="im-prompt"
              v-model="form.prompt"
              data-autofocus
              class="field wide"
              rows="4"
              placeholder="Describe the image, icon, hero visual, or UI mockup you want to create…"
              @keydown.ctrl.enter.prevent="runGenerate"
              @keydown.meta.enter.prevent="runGenerate"
            ></textarea>
          </div>

          <div class="im-grid2">
            <div>
              <label class="lbl">Provider</label>
              <Picker v-model="form.provider" label="Image provider" heading="Image provider" :options="PROVIDER_OPTS" style="width: 100%" @update:model-value="form.model = ''" />
            </div>
            <div>
              <label class="lbl">Model</label>
              <Picker v-model="form.model" label="Image model" heading="Model" :options="modelOptions" style="width: 100%" />
            </div>
          </div>

          <div class="im-grid2">
            <div>
              <label class="lbl">Aspect ratio</label>
              <Picker v-model="form.aspect" label="Aspect ratio" heading="Aspect ratio" :options="ASPECT_OPTS" style="width: 100%" />
            </div>
            <div v-if="effectiveProvider === 'gemini'">
              <label class="lbl">Resolution</label>
              <Picker v-model="form.imageSize" label="Resolution" heading="Gemini image size" :options="SIZE_OPTS" style="width: 100%" />
            </div>
            <div v-else>
              <label class="lbl" for="im-out">Save into project (optional)</label>
              <input id="im-out" v-model="form.saveRel" class="field wide mono" placeholder="public/hero.png" />
            </div>
          </div>

          <div v-if="effectiveProvider === 'gemini'">
            <label class="lbl" for="im-out-g">Save into project (optional)</label>
            <input id="im-out-g" v-model="form.saveRel" class="field wide mono" placeholder="public/assets/hero.png" />
          </div>

          <label class="check small">
            <input v-model="form.transparent" class="switch" type="checkbox" role="switch" />
            <span>Transparent PNG background <span class="faint">(Nano Banana 3 &amp; GPT Image 1)</span></span>
          </label>

          <div class="im-foot">
            <span class="small faint">Agents can also call <code class="mono">image_generate</code> directly.</span>
            <button type="submit" class="btn primary" :class="{ busy: generating }" :disabled="!canGenerate">
              <span v-if="generating" class="spin"></span><Icon v-else name="sparkles" :size="14" />
              {{ generating ? 'Generating…' : 'Generate' }}
            </button>
          </div>
        </form>

        <div class="im-preview-col">
          <div class="im-stage">
            <div v-if="generating" class="im-empty muted">
              <span class="spin"></span>
              <span class="small">Generating image…</span>
            </div>
            <img v-else-if="current" :src="current.url" :alt="current.prompt" class="im-img" />
            <div v-else class="im-empty faint small">
              <Icon name="image" :size="24" />
              <span>Generated images appear here</span>
            </div>
          </div>

          <div v-if="current" class="im-meta">
            <div class="im-meta-top small">
              <span class="chip">{{ current.model }}</span>
              <span v-if="current.aspect_ratio" class="chip">{{ current.aspect_ratio }}</span>
              <span class="grow"></span>
              <button type="button" class="btn sm quiet" @click="copyText(current.path, 'Image path copied')"><Icon name="copy" :size="12" /> Copy path</button>
              <button type="button" class="btn sm primary" @click="attachToChat(current)"><Icon name="paperclip" :size="12" /> Attach to chat</button>
            </div>
            <p class="small faint mono truncate" :title="current.path">{{ current.path }}</p>
          </div>

          <div v-if="recent.length > 1" class="im-strip">
            <button
              v-for="img in recent"
              :key="img.id"
              type="button"
              class="im-thumb"
              :class="{ on: current?.id === img.id }"
              :title="img.prompt"
              @click="current = img"
            >
              <img :src="img.url" :alt="img.prompt" />
            </button>
          </div>
        </div>
      </div>
    </div>
  </Modal>
</template>

<style scoped>
.im-wrap {
  padding: 6px 18px 18px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  overflow-y: auto;
  min-height: 0;
}
.im-warn {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 9px 12px;
  border-radius: var(--r-md);
  background: var(--warn-wash);
  color: var(--warn);
}
.im-cols {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  gap: 18px;
  align-items: start;
}
.im-form {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-width: 0;
}
.im-grid2 {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  gap: 10px;
}
@media (max-width: 720px) {
  .im-cols,
  .im-grid2 {
    grid-template-columns: minmax(0, 1fr);
  }
}
.wide {
  width: 100%;
}
.check {
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
}
.im-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding-top: 4px;
}
.im-preview-col {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.im-stage {
  height: 300px;
  border-radius: var(--r-md);
  border: 1px solid var(--line);
  background: var(--sunken);
  display: grid;
  place-items: center;
  overflow: hidden;
}
.im-img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
}
.im-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}
.im-meta {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.im-meta-top {
  display: flex;
  align-items: center;
  gap: 6px;
}
.im-strip {
  display: flex;
  gap: 6px;
  overflow-x: auto;
  padding: 2px 0;
}
.im-thumb {
  width: 48px;
  height: 48px;
  padding: 0;
  border-radius: 6px;
  border: 2px solid transparent;
  overflow: hidden;
  background: var(--sunken);
  cursor: pointer;
  flex: none;
}
.im-thumb.on {
  border-color: var(--accent);
}
.im-thumb img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.grow {
  flex: 1;
  min-width: 0;
}
@media (max-width: 760px) {
  .im-cols {
    grid-template-columns: 1fr;
  }
}
</style>
