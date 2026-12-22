<script setup lang="ts">
// Guided setup for one seat: install it, sign in (or, for Ollama, start it and get a model), then
// send a test message. Every step runs the CLI's own command; the ones that need typing or a
// browser hand-off run in a terminal inside this dialog.
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { api } from '../api'
import { state, refreshSeats, seatNeed, type Seat, type SetupJob } from '../store'
import { toast, confirm, copyText } from '../ui'
import Modal from './Modal.vue'
import Icon from './Icon.vue'
import Term from './Term.vue'

const props = defineProps<{ seatId: string }>()
const emit = defineEmits<{ close: []; install: [seat: Seat]; next: [seatId: string] }>()

const seat = computed(() => state.seats.find((s) => s.id === props.seatId) as Seat)
const isOllama = computed(() => props.seatId === 'ollama')
const job = computed<SetupJob | null>(() => state.setup[props.seatId] || null)
const installing = computed(() => job.value?.state === 'running' && job.value.action === 'install')

interface Session {
  id: string
  action: string
  command: string
  exited: boolean
  code: number | null
  /** Whether the seat was already signed in when this step began. */
  wasOk: boolean
  /** Whether we already showed the sign-in toast for this session. */
  announced: boolean
}
const session = ref<Session | null>(null)
const starting = ref('')
const termRef = ref<InstanceType<typeof Term> | null>(null)
const testedAt = ref(Number(localStorage.getItem('ks.setup.tested.' + props.seatId) || 0))
const testFailed = ref(false)
const modelName = ref('')

const STARTERS = [
  { id: 'llama3.2:3b', size: '2.0 GB' },
  { id: 'gemma3:4b', size: '3.4 GB' },
]

const HINTS: Record<string, string> = {
  'claude:install': 'Installs Claude Code automatically. When it finishes, click Sign in.',
  'claude:login': 'Your browser opens to sign in to Claude. If it gives you a code, paste it into the terminal below.',
  'codex:install': 'Installs Node.js (if needed) and Codex CLI automatically. When it finishes, click Sign in.',
  'codex:login': 'Your browser opens to sign in with ChatGPT. This step finishes by itself when you are done there.',
  'codex:login-device': 'Open the link shown below on any device and enter the one-time code.',
  'antigravity:install': 'Runs Google Antigravity CLI\'s official installer from antigravity.google. When it finishes, click Sign in.',
  'antigravity:login': 'Your browser opens to sign in with Google (or Workspace / enterprise SSO) for the Antigravity CLI.',
  'antigravity:login-device': 'Open the link shown below in any browser and paste the authorization code back into the terminal.',
  'gemini:install': 'Installs Node.js (if needed) and Gemini CLI automatically. When it finishes, click Sign in.',
  'gemini:login': 'This is Gemini\'s own first screen. Choose how to sign in with the arrow keys and Enter. With "Sign in with Google" you finish in your browser, and Keystone closes this terminal once you are signed in.',
  'gemini:logout': 'Clears cached Gemini CLI Google credentials (~/.gemini/oauth_creds.json and google_accounts.json).',
  'copilot:install': 'Installs Node.js (if needed) and GitHub Copilot CLI automatically. When it finishes, click Sign in.',
  'copilot:login': 'Your browser opens to sign in with GitHub. Answer any prompt in the terminal below to finish.',
  'copilot:open': 'This is the Copilot CLI itself. Type /user switch to change accounts, /logout to sign out, /exit to leave.',
  'ollama:install': "Runs Ollama's own installer. Your system may ask for permission.",
  'ollama:pull': 'Downloading from ollama.com. Closing this dialog stops the download; it picks up where it left off next time.',
  'ollama:test': 'Sends one short message to the local model. The first answer is slow while the model loads.',
  '*:logout': 'Signs this CLI out on this computer, for every app that uses it.',
  '*:test': 'Sends one short message through the CLI. It uses a few tokens of your plan.',
}
// Which step the open terminal belongs to.
const owner = computed<StepKey | ''>(() => {
  const a = session.value?.action || ''
  if (!a) return ''
  if (a === 'install' || a === 'test') return a
  return a === 'pull' ? 'model' : 'signin'
})
const hint = computed(() => (session.value ? HINTS[`${props.seatId}:${session.value.action}`] || HINTS[`*:${session.value.action}`] || '' : ''))

const has = (action: string) => seat.value.actions.includes(action)
const signedIn = computed(() => seat.value.auth.state === 'ok')
const serverUp = computed(() => seat.value.installed && seat.value.auth.need !== 'server')
const hasModel = computed(() => seat.value.models.length > 0)
const tested = computed(() => testedAt.value > 0)

type StepKey = 'install' | 'signin' | 'server' | 'model' | 'test'
interface Step {
  key: StepKey
  title: string
  done: boolean
  /** Can't be acted on until an earlier step is finished. */
  locked: boolean
  detail: string
}
const steps = computed<Step[]>(() => {
  const s = seat.value
  const install: Step = {
    key: 'install',
    title: 'Install',
    done: s.installed,
    locked: false,
    detail: s.installed
      ? [s.version, s.path].filter(Boolean).join(', ')
      : s.note || (s.install.available ? '' : s.install.reason),
  }
  const test: Step = {
    key: 'test',
    title: 'Check it works',
    done: tested.value,
    locked: !s.installed || (isOllama.value && !hasModel.value),
    detail: tested.value ? 'Answered a test message ' + ago(testedAt.value) : testFailed.value ? "The last test didn't finish. The terminal shows what the CLI said." : '',
  }
  if (isOllama.value) {
    return [
      install,
      { key: 'server', title: 'Start Ollama', done: serverUp.value, locked: !s.installed, detail: serverUp.value ? 'The local server is answering' : s.installed ? "The server isn't running" : '' },
      {
        key: 'model',
        title: 'Download a model',
        done: hasModel.value,
        locked: !serverUp.value,
        detail: hasModel.value ? s.models.map((m) => m.id).join(', ') : '',
      },
      test,
    ]
  }
  const unknown = s.installed && s.auth.state === 'unknown'
  const signinDone = signedIn.value || (unknown && tested.value)
  return [
    install,
    {
      key: 'signin',
      title: 'Sign in',
      done: signinDone,
      locked: !s.installed,
      detail: signedIn.value
        ? s.auth.detail
        : unknown && tested.value
          ? 'Confirmed by test message'
          : unknown
            ? "This CLI doesn't report its sign-in. Sign in, then send a test message to confirm."
            : s.installed
              ? 'Not signed in yet'
              : '',
    },
    test,
  ]
})
// The step to do next: the first one that isn't finished. A sign-in Keystone can't read doesn't hold up the test.
const current = computed<StepKey | ''>(() => {
  for (const st of steps.value) {
    if (st.done) continue
    if (st.key === 'signin' && seat.value.auth.state === 'unknown' && session.value?.exited && session.value.action === 'login' && session.value.code === 0) continue
    return st.key
  }
  return ''
})
const allDone = computed(() => steps.value.every((s) => s.done))
const nextSeat = computed(() => state.seats.find((s) => s.id !== props.seatId && !s.hidden && s.kind !== 'tool' && (s.installed || s.install.available) && seatNeed(s)))

function ago(ms: number) {
  const mins = Math.round((Date.now() - ms) / 60_000)
  if (mins < 2) return 'just now'
  if (mins < 90) return mins + ' min ago'
  const h = Math.round(mins / 60)
  return h < 36 ? h + ' h ago' : Math.round(h / 24) + ' days ago'
}

// ---- running a step -------------------------------------------------------------------------
let alive = true
let autoAdvancing = false
let switchPending = false

async function switchAccount() {
  if (starting.value || !has('logout') || !has('login')) return
  const ok = await confirm({
    title: `Switch ${seat.value.name} account?`,
    body: `This signs ${seat.value.name} out on this computer and immediately opens sign-in so you can choose a different account.`,
    confirmLabel: 'Switch account',
  })
  if (!ok) return
  switchPending = true
  await run('logout', '', { skipConfirm: true })
}

async function run(action: string, model = '', opts: { skipConfirm?: boolean } = {}) {
  if (starting.value) return
  if (action === 'logout' && !opts.skipConfirm) {
    switchPending = false
    const ok = await confirm({
      title: `Sign out of ${seat.value.name}?`,
      body: 'This signs the CLI out on this computer, for every app that uses it. You can sign in again from here.',
      confirmLabel: 'Sign out',
      danger: true,
    })
    if (!ok) return
  }
  if (action === 'install' && !opts.skipConfirm) {
    const cmd = seat.value.install.command || ''
    const srcHost = cmd.includes('claude.ai')
      ? 'claude.ai'
      : cmd.includes('antigravity.google')
        ? 'antigravity.google'
        : cmd.includes('ollama.com')
          ? 'ollama.com'
          : cmd.includes('brew install')
            ? 'Homebrew and npmjs.com'
            : cmd.includes('fnm.vercel.app')
              ? 'fnm.vercel.app, nodejs.org, and npmjs.com'
              : cmd.includes('winget install')
                ? 'winget (OpenJS.NodeJS.LTS) and npmjs.com'
                : 'npmjs.com'
    const ok = await confirm({
      title: `Install ${seat.value.name}?`,
      body: `Keystone will run the official installer on your computer. It downloads from ${srcHost} and installs ${seat.value.name} for every app that uses it, not only Keystone.`,
      code: cmd,
      confirmLabel: 'Install',
    })
    if (!ok) return
  }
  starting.value = action
  try {
    if (session.value && !session.value.exited) await api.post(`term/${session.value.id}/close`).catch(() => {})
    const r = await api.post(`seats/${props.seatId}/term`, { action, model, cols: 100, rows: 22 })
    if (action === 'test') testFailed.value = false
    session.value = { ...r.session, exited: false, code: null, wasOk: signedIn.value, announced: false }
  } catch (e: any) {
    if (action === 'logout') switchPending = false
    toast(e.message, 'error')
  } finally {
    starting.value = ''
  }
}

async function advanceAfterStep(completed: 'install' | 'signin') {
  if (!alive || autoAdvancing) return
  autoAdvancing = true
  try {
    await new Promise((r) => window.setTimeout(r, 450))
    if (!alive) return
    if (completed === 'install') {
      if (!seat.value.installed) return
      if (isOllama.value) {
        if (!serverUp.value) await startServer()
        return
      }
      if (!signedIn.value && has('login')) {
        await run('login', '', { skipConfirm: true })
      } else if (signedIn.value && has('test') && !tested.value) {
        await run('test', '', { skipConfirm: true })
      }
      return
    }
    if (completed === 'signin') {
      if (seat.value.installed && has('test') && !tested.value) {
        await run('test', '', { skipConfirm: true })
      }
    }
  } finally {
    autoAdvancing = false
  }
}

async function recheck() {
  try {
    const r = await api.get(`seats/${props.seatId}/auth`)
    const i = state.seats.findIndex((s) => s.id === props.seatId)
    if (i >= 0 && r.seat) state.seats[i] = r.seat
  } catch {
    /* the next poll tries again */
  }
}

async function onExit(code: number | null) {
  const s = session.value
  if (!s || s.exited) return
  s.exited = true
  s.code = code
  if (s.action === 'test') {
    if (code === 0) {
      testedAt.value = Date.now()
      localStorage.setItem('ks.setup.tested.' + props.seatId, String(testedAt.value))
      await refreshSeats(true).catch(() => recheck())
      toast(`${seat.value.name} answered. It's ready to use.`, 'success')
    } else {
      testFailed.value = true
    }
    return
  }
  if (s.action === 'install' || s.action === 'pull') {
    await refreshSeats(true).catch(() => {})
    if (s.action === 'pull' && code === 0) {
      toast('Model downloaded', 'success')
      if (has('test') && !tested.value) void advanceAfterStep('signin')
      return
    }
    if (s.action === 'install') {
      if (seat.value.installed) {
        toast(`${seat.value.name} installed — continuing setup…`, 'success', { duration: 2200 })
        void advanceAfterStep('install')
      } else if (code === 0) {
        toast(`Installer finished, but ${seat.value.name} was not found automatically. Click "Set path" on the seat card if installed in a custom folder.`, 'info', { duration: 4500 })
      }
    }
    return
  }
  await refreshSeats(true).catch(() => recheck())
  if (!s.wasOk && signedIn.value && !s.announced) {
    s.announced = true
    toast(`Signed in to ${seat.value.name} — checking connection…`, 'success', { duration: 2200 })
  }
  if (s.action.startsWith('login') && (signedIn.value || (code === 0 && seat.value.auth.state === 'unknown'))) {
    void advanceAfterStep('signin')
  }
  if (s.action === 'logout' && code === 0) {
    testedAt.value = 0
    localStorage.removeItem('ks.setup.tested.' + props.seatId)
    if (switchPending && alive) {
      switchPending = false
      window.setTimeout(() => {
        if (alive && has('login')) void run('login', '', { skipConfirm: true })
      }, 350)
    }
  } else if (s.action === 'logout') {
    switchPending = false
  }
}

async function stop() {
  const s = session.value
  if (!s) return
  await api.post(`term/${s.id}/close`).catch(() => {})
  if (!s.exited) onExit(null)
}
function dismissTerminal() {
  if (session.value?.exited) session.value = null
}

// While a sign-in is under way, ask the CLI every few seconds whether it has finished. Gemini's
// sign-in happens inside its interactive screen, which never exits by itself, so that terminal is
// closed here once the credential appears.
let poll = 0
watch(
  () => (session.value && !session.value.exited && (session.value.action.startsWith('login') || session.value.action === 'open') ? session.value.id : ''),
  (id) => {
    window.clearInterval(poll)
    poll = 0
    if (!id) return
    poll = window.setInterval(async () => {
      const s = session.value
      if (!s || s.id !== id || s.exited) return
      await recheck()
      if (signedIn.value && !s.wasOk && !s.announced) {
        s.announced = true
        toast(`Signed in to ${seat.value.name} — checking connection…`, 'success', { duration: 2200 })
        if (props.seatId === 'gemini' && session.value?.id === id && !s.exited) {
          await api.post(`term/${id}/close`).catch(() => {})
          s.exited = true
          s.code = 0
          await refreshSeats(true).catch(() => {})
          void advanceAfterStep('signin')
        } else if (s.action.startsWith('login')) {
          window.setTimeout(async () => {
            if (!alive || !session.value || session.value.id !== id || session.value.exited) return
            await api.post(`term/${id}/close`).catch(() => {})
            if (session.value && session.value.id === id) {
              session.value.exited = true
              session.value.code = 0
            }
            await refreshSeats(true).catch(() => {})
            void advanceAfterStep('signin')
          }, 1500)
        }
      }
    }, 2500)
  },
)

// ---- Ollama ---------------------------------------------------------------------------------
const startingServer = ref(false)
async function startServer() {
  startingServer.value = true
  try {
    const r = await api.post('seats/ollama/start')
    state.seats = r.seats
    toast('Ollama is running', 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e.message, 'error')
  } finally {
    startingServer.value = false
  }
}
function pull(name: string) {
  const n = name.trim()
  if (!n) return
  run('pull', n)
}

// An npm install started from here finishes in the background; pick the new state up when it ends and auto-advance.
watch(
  () => job.value?.state,
  async (now, was) => {
    if (was === 'running' && now === 'ok') {
      await refreshSeats(true).catch(() => recheck())
      if (seat.value.installed) void advanceAfterStep('install')
    }
  },
)

async function close() {
  const s = session.value
  if (s && !s.exited) {
    const ok = await confirm({ title: 'Stop this step?', body: 'The command in the terminal is still running. Closing stops it.', code: s.command, confirmLabel: 'Stop and close', danger: true })
    if (!ok) return
  }
  emit('close')
}
onBeforeUnmount(() => {
  alive = false
  window.clearInterval(poll)
  const s = session.value
  if (s && !s.exited) api.post(`term/${s.id}/close`).catch(() => {})
})

const stateLabel = computed(() => {
  const s = session.value
  if (!s) return ''
  if (!s.exited) return 'Running'
  if (s.code === 0) return 'Finished'
  return s.code === null ? 'Stopped' : `Ended with code ${s.code}`
})
function openDocs() {
  api.post('open', { url: seat.value.docs_url }).catch((e: any) => toast(e.message, 'error'))
}
</script>

<template>
  <Modal :title="`Set up ${seat.name}`" :width="820" @close="close">
    <div class="su" :class="{ running: !!session && !session.exited }">
      <ol class="su-steps">
        <li v-for="(st, i) in steps" :key="st.key" class="su-step" :class="{ done: st.done, now: current === st.key, locked: st.locked, owner: owner === st.key }">
          <span class="su-mark" aria-hidden="true">
            <Icon v-if="st.done" name="check" :size="14" />
            <template v-else>{{ i + 1 }}</template>
          </span>
          <div class="su-body">
            <div class="su-line">
              <h3>{{ st.title }}</h3>
              <span v-if="st.done" class="small su-ok">Done</span>
            </div>
            <p v-if="st.detail" class="small muted su-detail" :class="{ mono: st.key === 'install' && st.done }">{{ st.detail }}</p>

            <!-- Install -->
            <template v-if="st.key === 'install' && !st.done">
              <p v-if="seat.install.command" class="small">
                <span class="muted">Runs </span><code>{{ seat.install.command }}</code>
                <button v-tip="'Copy command'" class="icon-btn inline-copy" aria-label="Copy install command" @click="copyText(seat.install.command, 'Command copied')"><Icon name="copy" :size="13" /></button>
              </p>
              <div class="su-actions">
                <button v-if="seat.install.available && has('install')" class="btn sm primary" :class="{ busy: starting === 'install' }" :disabled="!!starting" @click="run('install')">
                  <Icon name="download" :size="14" /> Install
                </button>
                <button v-else-if="seat.install.available" class="btn sm primary" :class="{ busy: installing }" :disabled="installing" @click="emit('install', seat)">
                  <span v-if="installing" class="spin"></span><Icon v-else name="download" :size="14" /> {{ installing ? 'Installing' : 'Install' }}
                </button>
                <button v-if="seat.docs_url" class="btn sm quiet" @click="openDocs"><Icon name="external" :size="14" /> Install guide</button>
              </div>
              <div v-if="job && job.action === 'install'" class="su-job" :class="job.state">
                <p class="small">
                  <span v-if="job.state === 'running'" class="spin"></span>
                  {{ job.state === 'running' ? 'Installing. This can take a minute.' : job.message }}
                </p>
                <pre v-if="job.log || job.state === 'failed'" class="su-log mono">{{ '> ' + job.command + '\n' + job.log }}</pre>
              </div>
            </template>

            <!-- Sign in -->
            <div v-if="st.key === 'signin' && !st.locked" class="su-actions wrap">
              <button v-if="has('login')" class="btn sm" :class="{ primary: current === 'signin', busy: starting === 'login' }" :disabled="!!starting" @click="run('login')">
                <Icon name="key" :size="14" /> {{ st.done ? 'Sign in again' : 'Sign in' }}
              </button>
              <button v-if="has('logout') && has('login') && (st.done || seat.auth.state === 'unknown')" class="btn sm" :disabled="!!starting" @click="switchAccount">
                <Icon name="refresh" :size="14" /> Switch account
              </button>
              <button v-if="has('login-device') && !st.done" v-tip="'For when a browser can\'t open on this computer'" class="btn sm quiet" :disabled="!!starting" @click="run('login-device')">Use a one-time code</button>
              <button v-if="has('open')" class="btn sm quiet" :disabled="!!starting" @click="run('open')"><Icon name="terminal" :size="14" /> {{ props.seatId === 'copilot' ? 'Open CLI (switch / logout)' : 'Open the CLI' }}</button>
              <span class="grow"></span>
              <button v-if="has('logout') && (st.done || seat.auth.state === 'unknown')" class="btn sm quiet" :disabled="!!starting" @click="run('logout')">Sign out</button>
            </div>

            <!-- Ollama: server -->
            <div v-if="st.key === 'server' && !st.locked && !st.done" class="su-actions">
              <button class="btn sm primary" :class="{ busy: startingServer }" :disabled="startingServer" @click="startServer">
                <span v-if="startingServer" class="spin"></span><Icon v-else name="play" :size="14" /> {{ startingServer ? 'Starting' : 'Start Ollama' }}
              </button>
            </div>

            <!-- Ollama: models -->
            <template v-if="st.key === 'model' && !st.locked">
              <div class="su-actions wrap">
                <button v-for="m in STARTERS" :key="m.id" class="btn sm" :class="{ primary: current === 'model' && m === STARTERS[0] }" :disabled="!!starting || seat.models.some((x) => x.id === m.id)" @click="pull(m.id)">
                  <Icon name="download" :size="14" /> {{ m.id }} <span class="faint">{{ m.size }}</span>
                </button>
              </div>
              <form class="su-actions" @submit.prevent="pull(modelName)">
                <input v-model="modelName" class="field grow mono" placeholder="Or any model from ollama.com, such as mistral:7b" aria-label="Model name" spellcheck="false" />
                <button class="btn sm" type="submit" :disabled="!!starting || !modelName.trim()">Download</button>
              </form>
            </template>

            <!-- Test -->
            <div v-if="st.key === 'test' && !st.locked" class="su-actions">
              <button class="btn sm" :class="{ primary: current === 'test', busy: starting === 'test' }" :disabled="!!starting" @click="run('test')">
                <Icon name="play" :size="14" /> {{ st.done ? 'Test again' : 'Send a test message' }}
              </button>
            </div>
          </div>
        </li>
      </ol>

      <section v-if="session" class="su-term" :class="{ ended: session.exited }">
        <p v-if="hint && !session.exited" class="small su-hint">{{ hint }}</p>
        <header class="su-term-head">
          <code class="truncate">&gt; {{ session.command }}</code>
          <span class="grow"></span>
          <span class="small su-state" :class="{ run: !session.exited, ok: session.exited && session.code === 0, bad: session.exited && !!session.code }">
            <span v-if="!session.exited" class="spin"></span>{{ stateLabel }}
          </span>
          <button v-if="!session.exited" class="btn sm su-dark" @click="stop"><Icon name="stop" :size="12" /> Stop</button>
          <button v-else v-tip="'Close the terminal'" class="icon-btn su-dark" aria-label="Close the terminal" @click="dismissTerminal"><Icon name="x" :size="14" /></button>
        </header>
        <Term :key="session.id" ref="termRef" :session="session.id" class="su-term-body" @exit="onExit" />
      </section>
    </div>

    <template #footer>
      <span class="small muted su-foot-note">Each step runs the CLI's own command on your computer. Keystone doesn't see or store your password or token.</span>
      <span class="grow"></span>
      <button v-if="allDone && nextSeat" class="btn" @click="emit('next', nextSeat.id)">Next: {{ nextSeat.name }} <Icon name="arrow" :size="14" /></button>
      <button class="btn" :class="{ primary: allDone }" @click="close">{{ allDone ? 'Done' : 'Close' }}</button>
    </template>
  </Modal>
</template>

<style scoped>
.su {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  gap: 12px;
  min-height: 0;
  overflow: hidden;
  padding: 6px 20px 4px;
}
.su-steps {
  display: grid;
  flex: 0 1 auto;
  min-height: 112px;
  margin: 0;
  padding: 0 4px 0 0;
  overflow: auto;
  list-style: none;
}
/* While a command is running, fold other steps to their titles so the live terminal has room.
   Once it finishes, unfold immediately so the next step's action button is always visible. */
.su.running .su-step:not(.owner) .su-body > :not(.su-line) {
  display: none;
}
.su.running .su-step {
  padding-bottom: 10px;
}
.su-step {
  position: relative;
  display: grid;
  grid-template-columns: 26px 1fr;
  gap: 12px;
  padding-bottom: 16px;
}
/* The line that joins one step's marker to the next. */
.su-step:not(:last-child)::before {
  content: '';
  position: absolute;
  left: 12px;
  top: 28px;
  bottom: 2px;
  width: 2px;
  border-radius: 1px;
  background: var(--line);
}
.su-step.done:not(:last-child)::before {
  background: var(--good);
  opacity: 0.45;
}
.su-step:last-child {
  padding-bottom: 2px;
}
.su-mark {
  display: grid;
  place-items: center;
  width: 26px;
  height: 26px;
  border: 2px solid var(--line-strong);
  border-radius: 50%;
  color: var(--muted, var(--ink));
  font-size: 12px;
  font-weight: 650;
  font-variant-numeric: tabular-nums;
  background: var(--surface);
  transition:
    border-color var(--t-med) var(--ease-out),
    background var(--t-med) var(--ease-out),
    color var(--t-med) var(--ease-out);
}
.su-step.now .su-mark {
  border-color: var(--accent);
  color: var(--ink);
}
.su-step.done .su-mark {
  border-color: var(--good);
  background: var(--good);
  color: var(--surface);
}
.su-step.locked {
  opacity: 0.55;
}
.su-body {
  display: grid;
  gap: 6px;
  min-width: 0;
  padding-top: 2px;
}
.su-line {
  display: flex;
  align-items: baseline;
  gap: 10px;
}
.su-line h3 {
  margin: 0;
  font-size: 14.5px;
  font-weight: 650;
}
.su-ok {
  color: var(--good);
  font-weight: 600;
}
.su-detail {
  margin: 0;
  overflow-wrap: anywhere;
}
.su-body > p {
  margin: 0;
}
.su-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 2px;
}
.su-actions.wrap {
  flex-wrap: wrap;
}
.su-actions .field {
  flex: 1 1 auto;
  min-width: 0;
  max-width: 420px;
}
.su-job p {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 2px 0 0;
}
.su-job.failed p {
  color: var(--bad);
}
.su-log {
  margin: 6px 0 0;
  padding: 8px 10px;
  max-height: 140px;
  overflow: auto;
  border-radius: var(--r-md);
  background: var(--code-bg);
  font-size: 12px;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.su-term {
  display: flex;
  flex-direction: column;
  flex: none;
  border: 1px solid var(--term-line);
  border-radius: var(--r-md);
  overflow: hidden;
  background: var(--term-bg);
  animation: su-in var(--t-slow) var(--ease-out);
}
@keyframes su-in {
  from {
    opacity: 0;
    transform: translateY(6px);
  }
}
.su-hint {
  margin: 0;
  padding: 9px 12px;
  color: var(--ink);
  background: var(--accent-wash);
  line-height: 1.45;
}
.su-term-head {
  display: flex;
  align-items: center;
  gap: 10px;
  min-height: 36px;
  padding: 4px 8px 4px 12px;
  border-bottom: 1px solid var(--term-line);
  color: var(--term-muted);
}
.su-term-head code {
  padding: 0;
  background: none;
  color: var(--term-ink);
  font-size: 12.5px;
}
.su-state {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--term-muted);
  white-space: nowrap;
}
.su-state.ok {
  color: var(--good);
}
.su-state.bad {
  color: var(--bad);
}
.su-dark {
  color: var(--term-ink);
  border-color: var(--term-line);
  background: transparent;
}
.su-dark:hover {
  background: var(--hover);
}
.su-term-body {
  height: min(300px, 34vh);
}
.su-term.ended .su-term-body {
  height: min(190px, 24vh);
  opacity: 0.88;
}
.su-foot-note {
  max-width: 46ch;
  line-height: 1.4;
  text-align: left;
}
@media (prefers-reduced-motion: reduce) {
  .su-term {
    animation: none;
  }
}
</style>
