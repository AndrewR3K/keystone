<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { api, qs } from '../api'
import { state, project, projectById, usableSeats, seatById, selectProject, selectThread, startNewChat, pinProject, loadThreads, patchThread, hiddenThreads, reveal, go, openSettings, setting, saveSettings, EFFORT_LABEL, EFFORT_HINT, seatSupportsEffort, effortLevelsForSeat, PERMISSION_MODES, normalizePermissionMode, resolveApproval, isProjectTrusted, setWorkspaceTrust, type ApprovalRequest, type PermissionMode, type Project, type Thread } from '../store'
import { toast, undoable, confirm, openMenu, copyText, act, onAct, overlays, openProjectPicker, openRightTab, kbd, isMac, MOD, layoutPrefs, panels, setCodeChat, toggleWsChanges, toggleWsSide, updateLayoutPrefs, formatCodeRef, type CodeContextClip, type MenuItem } from '../ui'
import { activeTab } from '../editor'
import { tokens, money, duration, ago, shortModel, TIER_LABEL, MODE_LABEL } from '../format'
import {
  voiceState,
  DictationSession,
  speakText,
  stopSpeaking,
  voiceAutoSendEnabled,
  refreshVoiceStatus,
  installLocalVoicePack,
  hasNeuralTtsReady,
  localVoiceLabel,
} from '../voice'
import {
  live,
  startLiveSession,
  stopLiveSession,
  toggleLiveMute,
  interruptLive,
  sendTypedToNativeLive,
  syncLiveTarget,
  onSeatVoiceTurnEnd,
  type LiveMode,
} from '../liveVoice'
import Icon from '../components/Icon.vue'
import FileIcon from '../components/FileIcon.vue'
import Markdown from '../components/Markdown.vue'
import BudgetMeter from '../components/BudgetMeter.vue'
import KeystoneMark from '../components/KeystoneMark.vue'

const props = defineProps<{ docked?: boolean }>()

interface Item {
  kind: string
  id?: string
  seq: number
  open?: boolean
  streaming?: boolean
  fresh?: boolean
  [k: string]: any
}

// ---------------------------------------------------------------- thread stream
const items = ref<Item[]>([])
const byId = new Map<string, Item>()
const thread = ref<Thread | null>(null)
const scroller = ref<HTMLElement | null>(null)
const loadingThread = ref(false)
const atBottom = ref(true)
const stopping = ref(false)
const liveThoughts = ref(localStorage.getItem('ks.live_thoughts') !== '0')
const livePhase = ref<{ label: string; detail: string; ts: number } | null>(null)
// Interactive pending approval requests & follow-up queue for the active thread (declared before openThread's immediate watcher).
const pendingApprovals = ref<ApprovalRequest[]>([])
const activeApproval = computed<ApprovalRequest | null>(() => pendingApprovals.value[0] || null)
const apprBusy = ref(false)
const apprShowDenyNote = ref(false)
const apprDenyNote = ref('')
interface AskOption {
  label: string
  description: string
}
interface AskQuestion {
  id: string
  header: string
  question: string
  multi_select: boolean
  allow_other: boolean
  placeholder: string
  options: AskOption[]
}
interface AskDraft {
  selected: string[]
  otherOpen: boolean
  custom: string
}
const askStep = ref(0)
const askDrafts = reactive<Record<string, AskDraft>>({})

const activeAskQuestions = computed<AskQuestion[]>(() => {
  const req = activeApproval.value
  if (!req || req.kind !== 'user_input') return []
  const rawList = Array.isArray(req.details?.questions) ? req.details.questions : []
  return rawList.map((q: any, idx: number) => {
    const rawOpts = Array.isArray(q?.options) ? q.options : []
    const options: AskOption[] = rawOpts
      .map((o: any) =>
        typeof o === 'string'
          ? { label: o.trim(), description: '' }
          : { label: String(o?.label || o?.title || o?.value || '').trim(), description: String(o?.description || o?.detail || '').trim() },
      )
      .filter((o: AskOption) => o.label.length > 0)
    return {
      id: String(q?.id || `q${idx + 1}`),
      header: String(q?.header || q?.title || '').trim(),
      question: String(q?.question || q?.prompt || '').trim(),
      multi_select: !!(q?.multi_select || q?.is_multi_select || q?.multiSelect),
      allow_other: q?.allow_other !== false && q?.allowOther !== false,
      placeholder: String(q?.placeholder || '').trim(),
      options,
    }
  })
})
const currentAskQuestion = computed<AskQuestion | null>(() => activeAskQuestions.value[askStep.value] || null)

function ensureAskDraft(qid: string): AskDraft {
  if (!askDrafts[qid]) {
    askDrafts[qid] = { selected: [], otherOpen: false, custom: '' }
  }
  return askDrafts[qid]
}

function parseRecommended(label: string): { text: string; recommended: boolean } {
  const m = label.match(/^(.*?)\s*\(recommended\)\s*$/i)
  if (m) return { text: m[1].trim(), recommended: true }
  const m2 = label.match(/^\(recommended\)\s*(.+)$/i)
  if (m2) return { text: m2[1].trim(), recommended: true }
  return { text: label, recommended: false }
}

function isAskQuestionAnswered(q: AskQuestion): boolean {
  const d = askDrafts[q.id]
  if (!d) return false
  return d.selected.length > 0 || d.custom.trim().length > 0
}

const askAnsweredCount = computed(() => activeAskQuestions.value.filter(isAskQuestionAnswered).length)
const currentAskAnswered = computed(() => (currentAskQuestion.value ? isAskQuestionAnswered(currentAskQuestion.value) : false))

function selectAskOption(q: AskQuestion, optLabel: string) {
  const d = ensureAskDraft(q.id)
  if (q.multi_select) {
    const i = d.selected.indexOf(optLabel)
    if (i >= 0) d.selected.splice(i, 1)
    else d.selected.push(optLabel)
  } else {
    d.selected = [optLabel]
    d.otherOpen = false
  }
}

function activateAskOther(q: AskQuestion) {
  const d = ensureAskDraft(q.id)
  d.otherOpen = true
  if (!q.multi_select) {
    d.selected = []
  }
  nextTick(() => {
    const el = document.getElementById(`ask-other-${q.id}`) as HTMLInputElement | HTMLTextAreaElement | null
    el?.focus()
  })
}

function onAskCustomInput(q: AskQuestion) {
  const d = ensureAskDraft(q.id)
  if (d.custom.trim().length > 0) {
    d.otherOpen = true
    if (!q.multi_select) d.selected = []
  }
}

function submitOrNextAsk() {
  const qs = activeAskQuestions.value
  if (!qs.length || apprBusy.value) return
  if (askStep.value < qs.length - 1) {
    askStep.value += 1
    nextTick(() => {
      const nq = currentAskQuestion.value
      if (nq && nq.options.length === 0) {
        ;(document.getElementById(`ask-free-${nq.id}`) as HTMLTextAreaElement | null)?.focus()
      }
    })
    return
  }
  void answerApproval('allow_once')
}

watch(
  () => activeApproval.value?.id,
  () => {
    askStep.value = 0
    for (const k of Object.keys(askDrafts)) delete askDrafts[k]
    for (const q of activeAskQuestions.value) {
      askDrafts[q.id] = { selected: [], otherOpen: q.options.length === 0, custom: '' }
    }
    const first = activeAskQuestions.value[0]
    if (first && first.options.length === 0) {
      nextTick(() => (document.getElementById(`ask-free-${first.id}`) as HTMLTextAreaElement | null)?.focus())
    }
  },
  { immediate: true },
)

function onAskWindowKeydown(e: KeyboardEvent) {
  const req = activeApproval.value
  if (!req || req.kind !== 'user_input' || apprBusy.value) return
  const q = currentAskQuestion.value
  if (!q) return
  const target = e.target as HTMLElement | null
  const inAskCard = !!target?.closest('.ask-card')
  const inEditable = !!target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)
  if (inEditable && !inAskCard) return
  if (e.metaKey || e.ctrlKey || e.altKey) return

  if (e.key === 'Escape') {
    e.preventDefault()
    e.stopPropagation()
    void answerApproval('deny')
    return
  }
  if (inEditable) return

  if (e.key >= '1' && e.key <= '9') {
    const idx = Number(e.key) - 1
    if (idx < q.options.length) {
      e.preventDefault()
      selectAskOption(q, q.options[idx].label)
    } else if (idx === q.options.length && q.allow_other && q.options.length > 0) {
      e.preventDefault()
      activateAskOther(q)
    }
    return
  }
  if (e.key === 'ArrowLeft' && askStep.value > 0) {
    e.preventDefault()
    askStep.value -= 1
    return
  }
  if (e.key === 'ArrowRight' && askStep.value < activeAskQuestions.value.length - 1) {
    e.preventDefault()
    askStep.value += 1
    return
  }
  if (e.key === 'Enter' && (currentAskAnswered.value || askAnsweredCount.value > 0)) {
    e.preventDefault()
    submitOrNextAsk()
  }
}
interface Attachment {
  id: string
  name: string
  kind: string
  mime: string
  size: number
  path: string
  url: string
}
interface QueuedItem {
  id: string
  text: string
  attachments?: Attachment[]
}
const queued = ref<QueuedItem[]>([])
const queueing = ref(false)
const steering = ref(false)
const sendPopOpen = ref(false)
let sendPopOpenTimer: ReturnType<typeof setTimeout> | null = null
let sendPopCloseTimer: ReturnType<typeof setTimeout> | null = null
const altKeyCap = isMac ? '⌥' : 'Alt'
const steerMode = computed(() => thread.value?.steer_mode || '')
const steerActionTip = computed(() =>
  steerMode.value === 'live'
    ? 'Steer running turn live (no interrupt)'
    : 'Steer running turn now (pivots immediately)',
)
const canForkSend = computed(() => Boolean(state.threadId && thread.value && thread.value.turns > 0))

function clearSendPopTimers() {
  if (sendPopOpenTimer) {
    clearTimeout(sendPopOpenTimer)
    sendPopOpenTimer = null
  }
  if (sendPopCloseTimer) {
    clearTimeout(sendPopCloseTimer)
    sendPopCloseTimer = null
  }
}
function openSendPopNow() {
  clearSendPopTimers()
  sendPopOpen.value = true
}
function openSendPopHover() {
  if (sendPopCloseTimer) {
    clearTimeout(sendPopCloseTimer)
    sendPopCloseTimer = null
  }
  if (sendPopOpen.value) return
  sendPopOpenTimer = setTimeout(() => {
    sendPopOpen.value = true
    sendPopOpenTimer = null
  }, 110)
}
function scheduleCloseSendPop() {
  if (sendPopOpenTimer) {
    clearTimeout(sendPopOpenTimer)
    sendPopOpenTimer = null
  }
  sendPopCloseTimer = setTimeout(() => {
    sendPopOpen.value = false
    sendPopCloseTimer = null
  }, 170)
}
function closeSendPopNow() {
  clearSendPopTimers()
  sendPopOpen.value = false
}
function onSendWrapFocusOut(e: FocusEvent) {
  const wrap = e.currentTarget as HTMLElement | null
  const next = e.relatedTarget as Node | null
  if (!wrap || !next || !wrap.contains(next)) {
    closeSendPopNow()
  }
}
type ActivityView = 'compact' | 'expanded' | 'clean'
const savedActivityView = localStorage.getItem('ks.activity_view')
const activityView = ref<ActivityView>(
  savedActivityView === 'expanded' || savedActivityView === 'clean' || savedActivityView === 'compact' ? savedActivityView : 'compact',
)
const groupOpenOverrides = reactive<Record<string, boolean>>({})
let lastSeq = 0
let ctl: AbortController | null = null

const ACTIVITY_VIEW_META: Record<ActivityView, { label: string; short: string; desc: string; icon: string }> = {
  compact: {
    label: 'Compact steps',
    short: 'Compact',
    desc: 'Auto-minimize finished tool & thought batches; stay open while running',
    icon: 'collapse',
  },
  expanded: {
    label: 'All steps',
    short: 'All steps',
    desc: 'Keep every tool call group expanded (each group can still be minimized)',
    icon: 'layers',
  },
  clean: {
    label: 'Text focus',
    short: 'Text focus',
    desc: 'Minimize all tool & thought activity to subtle 1-line pills between messages',
    icon: 'chat',
  },
}

function setActivityView(mode: ActivityView) {
  activityView.value = mode
  localStorage.setItem('ks.activity_view', mode)
  updateLayoutPrefs({ activityView: mode })
  for (const k of Object.keys(groupOpenOverrides)) delete groupOpenOverrides[k]
  if (mode === 'clean') {
    for (const it of items.value) {
      if (it.kind === 'thinking') {
        it.open = false
        it.userToggled = false
      } else if (it.kind === 'tool') {
        it.open = false
      }
    }
  }
}

function activityViewMenu(e: MouseEvent) {
  const modes: ActivityView[] = ['compact', 'expanded', 'clean']
  openMenu(e, [
    ...modes.map((m) => ({
      label: `${ACTIVITY_VIEW_META[m].label}${activityView.value === m ? '  ✓' : ''}`,
      icon: ACTIVITY_VIEW_META[m].icon,
      run: () => setActivityView(m),
    })),
    { sep: true },
    {
      label: 'Minimize all activity in thread',
      icon: 'collapse',
      disabled: !hasActivitySteps.value,
      run: () => collapseAllActivity(),
    },
    {
      label: 'Expand all activity in thread',
      icon: 'layers',
      disabled: !hasActivitySteps.value,
      run: () => expandAllActivity(),
    },
  ])
}

function toggleLiveThoughts() {
  liveThoughts.value = !liveThoughts.value
  localStorage.setItem('ks.live_thoughts', liveThoughts.value ? '1' : '0')
  updateLayoutPrefs({ liveThoughts: liveThoughts.value })
  // Immediately apply to any actively streaming thought in the current turn.
  for (const it of items.value) {
    if (it.kind === 'thinking' && it.streaming && !it.userToggled) {
      it.open = liveThoughts.value
    }
  }
  if (liveThoughts.value) scrollDown()
}

function toggleThought(it: Item) {
  it.open = !it.open
  it.userToggled = true
}

function collapseAutoOpenedThoughts() {
  for (const it of items.value) {
    if (it.kind === 'thinking' && !it.streaming && !it.userToggled && it.open) {
      it.open = false
    }
  }
}

function cleanThoughtLine(raw: string): string {
  return raw
    .replace(/^#+\s*/, '')
    .replace(/\*\*(.+?)\*\*/g, '$1')
    .replace(/__(.+?)__/g, '$1')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/^\s*[-*•\d.)]+\s+/, '')
    .replace(/\s+/g, ' ')
    .trim()
}

/** Concise headline shown on a collapsed thought header (prefers first bold heading or first clear line). */
function thoughtHeadline(text?: string): string {
  if (!text) return ''
  const bold = text.match(/\*\*([^*\n]{4,96})\*\*/)
  if (bold?.[1]) return cleanThoughtLine(bold[1])
  for (const ln of text.split(/\r?\n/)) {
    const clean = cleanThoughtLine(ln)
    if (clean.length >= 6) return clean.length > 92 ? clean.slice(0, 91) + '…' : clean
  }
  return ''
}

/** Latest active sentence or heading from a streaming thought for the live activity ticker. */
function thoughtTail(text?: string): string {
  if (!text) return ''
  const lines = text
    .split(/\r?\n/)
    .map(cleanThoughtLine)
    .filter((l) => l.length >= 4)
  if (!lines.length) return ''
  const last = lines[lines.length - 1]
  return last.length > 108 ? '…' + last.slice(-107) : last
}

function thoughtDuration(it: Item): string {
  const start = it.startedAt || 0
  if (!start) return ''
  const end = it.streaming ? now.value : it.endedAt || start
  const sec = Math.max(1, Math.round((end - start) / 1000))
  return sec < 60 ? `${sec}s` : `${Math.floor(sec / 60)}m ${sec % 60}s`
}

function scrollLiveThoughts() {
  nextTick(() => {
    const host = scroller.value
    if (!host) return
    for (const el of host.querySelectorAll<HTMLElement>('.think-body.live')) {
      if (el.scrollHeight - el.scrollTop - el.clientHeight < 90) {
        el.scrollTop = el.scrollHeight
      }
    }
  })
}

function onScroll() {
  const el = scroller.value
  if (el) atBottom.value = el.scrollHeight - el.scrollTop - el.clientHeight < 80
}
function scrollDown(force = false, smooth = false) {
  nextTick(() => {
    const el = scroller.value
    if (!el || !(atBottom.value || force)) return
    el.scrollTo({ top: el.scrollHeight, behavior: smooth ? 'smooth' : 'auto' })
    if (force) atBottom.value = true
  })
}

interface PromptPrediction {
  id: number
  thread_id: string
  turn_seq: number
  text: string
  provider: string
  model: string
  input_tokens: number
  output_tokens: number
  cost_usd: number
  latency_ms: number
  cached?: boolean
}

const prediction = ref<PromptPrediction | null>(null)
const acceptedPrediction = ref<PromptPrediction | null>(null)
let predictDismissedSeq = -1
let predictReqTimer = 0
let predictReqCtl: AbortController | null = null

const predictEnabled = computed(() => setting('predict.enabled', 'true') !== 'false')

function cancelPendingPredictionReq() {
  window.clearTimeout(predictReqTimer)
  predictReqTimer = 0
  predictReqCtl?.abort()
  predictReqCtl = null
}

function applyPrediction(raw: any) {
  if (!predictEnabled.value) return
  if (!raw || typeof raw.text !== 'string') return
  const txt = raw.text.trim()
  if (!txt) return
  if (raw.thread_id && raw.thread_id !== state.threadId) return
  if (running.value) return
  if (typeof raw.turn_seq === 'number' && raw.turn_seq === predictDismissedSeq) return
  prediction.value = {
    id: Number(raw.id || 0),
    thread_id: String(raw.thread_id || state.threadId || ''),
    turn_seq: Number(raw.turn_seq || 0),
    text: txt,
    provider: String(raw.provider || ''),
    model: String(raw.model || ''),
    input_tokens: Number(raw.input_tokens || 0),
    output_tokens: Number(raw.output_tokens || 0),
    cost_usd: Number(raw.cost_usd || 0),
    latency_ms: Number(raw.latency_ms || 0),
    cached: !!raw.cached,
  }
}

function schedulePredictionFetch(threadId: string) {
  cancelPendingPredictionReq()
  if (!threadId || !predictEnabled.value || document.hidden) return
  predictReqTimer = window.setTimeout(async () => {
    if (state.threadId !== threadId || running.value || prediction.value || document.hidden || !predictEnabled.value) return
    const ac = new AbortController()
    predictReqCtl = ac
    try {
      const r = await api.post(
        `threads/${threadId}/predict`,
        { active_file: activeCodeTab.value?.path || '' },
        ac.signal,
      )
      if (ac.signal.aborted || state.threadId !== threadId || running.value) return
      if (r?.prediction) applyPrediction(r.prediction)
    } catch {
      /* prediction is strictly best-effort */
    } finally {
      if (predictReqCtl === ac) predictReqCtl = null
    }
  }, 320)
}

const ghostSuffix = computed(() => {
  if (!predictEnabled.value) return ''
  if (running.value || slashOpen.value || loadingThread.value) return ''
  if (!thread.value || !thread.value.turns) return ''
  if (live.activeMode === 'gemini' || live.activeMode === 'openai') return ''
  if (voiceState.dictating || voiceState.transcribing) return ''
  const p = prediction.value
  if (!p?.text || (p.thread_id && p.thread_id !== state.threadId)) return ''
  const cur = text.value
  if (cur.includes('\n') || cur.length >= p.text.length) return ''
  if (!cur) return p.text
  if (p.text.toLowerCase().startsWith(cur.toLowerCase())) {
    return p.text.slice(cur.length)
  }
  return ''
})

function acceptPrediction() {
  const p = prediction.value
  const suffix = ghostSuffix.value
  if (!p || !suffix) return
  text.value = text.value ? text.value + suffix : p.text
  acceptedPrediction.value = p
  prediction.value = null
  nextTick(() => {
    autosize()
    const el = input.value
    if (el) {
      el.focus()
      el.setSelectionRange(el.value.length, el.value.length)
    }
  })
}

function dismissPrediction(sendFeedback = true) {
  const p = prediction.value
  prediction.value = null
  if (p) {
    predictDismissedSeq = p.turn_seq
    if (sendFeedback && p.id > 0) {
      api.post('predict/feedback', { id: p.id, outcome: 'dismissed' }).catch(() => {})
    }
  }
}

watch(predictEnabled, (on) => {
  if (!on) {
    cancelPendingPredictionReq()
    prediction.value = null
    acceptedPrediction.value = null
  }
})

// `fresh` marks items that arrive while you watch, so only they animate in (history does not).
function apply(events: any[], fresh: boolean) {
  for (const ev of events) {
    if (ev.seq <= lastSeq) continue
    lastSeq = ev.seq
    const d = ev.data || {}
    switch (ev.kind) {
      case 'phase': {
        if (fresh) {
          livePhase.value = {
            label: String(d.label || 'Working'),
            detail: String(d.detail || ''),
            ts: ev.ts || Date.now(),
          }
        }
        break
      }
      case 'delta': {
        const kind = d.k === 'thinking' ? 'thinking' : 'text'
        if (fresh) livePhase.value = null
        let it = byId.get(d.id)
        if (!it) {
          if (kind === 'text' && fresh) collapseAutoOpenedThoughts()
          it = reactive({
            kind,
            id: d.id,
            seq: ev.seq,
            text: '',
            streaming: true,
            fresh,
            open: kind === 'thinking' ? liveThoughts.value : false,
            userToggled: false,
            startedAt: ev.ts || Date.now(),
          }) as Item
          byId.set(d.id, it)
          items.value.push(it)
        }
        if (it.streaming) {
          it.text += d.text
          if (kind === 'thinking') scrollLiveThoughts()
        }
        break
      }
      case 'text':
      case 'thinking': {
        if (fresh && ev.kind === 'text') {
          livePhase.value = null
          collapseAutoOpenedThoughts()
        }
        const it = byId.get(d.id)
        if (it) {
          it.text = d.text
          it.streaming = false
          it.endedAt = ev.ts || Date.now()
          if (ev.kind === 'thinking' && !it.userToggled && !running.value) {
            it.open = false
          }
        } else {
          const n = reactive({
            kind: ev.kind,
            id: d.id,
            seq: ev.seq,
            text: d.text,
            streaming: false,
            fresh,
            open: ev.kind === 'thinking' && fresh && liveThoughts.value && running.value,
            userToggled: false,
            startedAt: ev.ts || Date.now(),
            endedAt: ev.ts || Date.now(),
          }) as Item
          byId.set(d.id, n)
          items.value.push(n)
        }
        break
      }
      case 'tool': {
        if (fresh) livePhase.value = null
        const key = 'tool:' + d.id
        const it = byId.get(key)
        if (it) Object.assign(it, d)
        else {
          const n = reactive({ kind: 'tool', seq: ev.seq, open: false, fresh, ...d }) as Item
          byId.set(key, n)
          items.value.push(n)
        }
        if (fresh && d.name) {
          act('output:log', {
            ts: ev.ts || Date.now(),
            level: d.status === 'error' ? 'error' : 'info',
            source: 'tool',
            text: `${d.name}${d.summary ? ': ' + d.summary : ''} [${d.status || 'running'}]`,
          })
        }
        break
      }
      case 'queue':
        queued.value = Array.isArray(d.items) ? d.items : []
        break
      case 'approval_request': {
        const req = d as ApprovalRequest
        if (req?.id && !pendingApprovals.value.some((a) => a.id === req.id)) {
          pendingApprovals.value = [...pendingApprovals.value, req]
        }
        break
      }
      case 'approval_resolved': {
        const rid = String(d.id || '')
        if (rid) {
          pendingApprovals.value = pendingApprovals.value.filter((a) => a.id !== rid)
        }
        break
      }
      case 'prediction': {
        if (fresh && !running.value) {
          applyPrediction(d)
        }
        break
      }
      default:
        items.value.push(reactive({ kind: ev.kind, seq: ev.seq, ts: ev.ts, open: false, fresh, ...d }) as Item)
        if (fresh && (ev.kind === 'status' || ev.kind === 'error') && d.text) {
          act('output:log', {
            ts: ev.ts || Date.now(),
            level: ev.kind === 'error' ? 'error' : 'info',
            source: seat.value?.name || 'agent',
            text: String(d.text),
          })
        }
        if (ev.kind === 'compact') {
          livePhase.value = null
          loadThreads()
          void refreshStaleness()
        }
        if (ev.kind === 'turn_end') {
          stopping.value = false
          livePhase.value = null
          for (const it of items.value) {
            if (it.kind === 'tool' && it.status === 'running') it.status = 'ok'
            if (it.kind === 'thinking' && it.streaming) it.streaming = false
          }
          collapseAutoOpenedThoughts()
          act('git:refresh')
          loadThreads()
          if (fresh) {
            act('usage:refresh')
            act('output:log', {
              ts: ev.ts || Date.now(),
              level: 'ok',
              source: shortModel(d.model || '') || 'turn',
              text: `Turn finished · ${d.requests || 1} req · ${duration(d.duration_ms || 0)}`,
            })
          }
          if (fresh && live.activeMode === 'seat') {
            const reply = lastAssistantText()
            void onSeatVoiceTurnEnd(reply?.text || '', reply?.id || '')
          }
        }
        if (ev.kind === 'handoff') loadThreads()
    }
  }
  if (events.length) scrollDown()
}

async function openThread(id: string) {
  ctl?.abort()
  cancelPendingPredictionReq()
  prediction.value = null
  acceptedPrediction.value = null
  predictDismissedSeq = -1
  items.value = []
  byId.clear()
  lastSeq = 0
  thread.value = null
  atBottom.value = true
  stopping.value = false
  livePhase.value = null
  pendingApprovals.value = []
  apprDenyNote.value = ''
  apprShowDenyNote.value = false
  for (const k of Object.keys(groupOpenOverrides)) delete groupOpenOverrides[k]
  loadingThread.value = !!id
  if (!id) return
  const mine = new AbortController()
  ctl = mine
  thread.value = state.threads.find((t) => t.id === id) || null
  let first = true
  let failures = 0
  while (!mine.signal.aborted) {
    try {
      const r = await api.get(`threads/${id}/events` + qs({ after: lastSeq, wait: first ? undefined : 1 }), mine.signal)
      if (mine.signal.aborted) return
      failures = 0
      state.online = true
      if (!r.thread) {
        loadingThread.value = false
        selectThread('')
        return
      }
      thread.value = r.thread
      if (Array.isArray(r.queue)) queued.value = r.queue
      if (Array.isArray(r.approvals)) pendingApprovals.value = r.approvals
      patchThread(r.thread)
      apply(r.events, !first)
      if (first) {
        loadingThread.value = false
        scrollDown(true)
        if (r.prediction) {
          applyPrediction(r.prediction)
        } else if (!r.thread.running && r.thread.turns > 0 && predictEnabled.value) {
          schedulePredictionFetch(id)
        }
      }
      first = false
    } catch (e: any) {
      if (mine.signal.aborted) return
      if (++failures >= 2) state.online = false
      await new Promise((res) => setTimeout(res, 1500))
    }
  }
}
watch(() => state.threadId, openThread, { immediate: true })
onBeforeUnmount(() => {
  ctl?.abort()
  cancelPendingPredictionReq()
})

interface WorkGroup {
  kind: 'work'
  key: string
  fresh?: boolean
  steps: Item[]
  tools: Item[]
  thoughts: Item[]
  totalTokens: number
  errors: number
  running: boolean
  isActiveTail: boolean
  headline: string
  liveDetail: string
  badges: { label: string; count: number; kind: string }[]
}

type FeedGroup =
  | WorkGroup
  | { kind: string; key: string; fresh?: boolean; item?: Item; tools?: Item[] }

/** Shorten verbose absolute CLI wrapper paths in the 1-line tool summary row (full command stays intact when expanded). */
function prettyToolSummary(t: Item): string {
  const raw = String(t.summary || '').trim()
  if (!raw) return ''
  if (t.name === 'shell' || t.name === 'Bash' || t.name === 'run_command') {
    // Turn `& 'C:/Users/.../bin/keystone.exe' desktop click ...` into `keystone desktop click ...`
    return raw
      .replace(/^&\s*['"][^'"]*[/\\]([a-zA-Z0-9._-]+?)(?:\.exe|\.cmd|\.bat|\.ps1)?['"]\s*/i, '$1 ')
      .replace(/^['"][A-Za-z]:[/\\][^'"]*[/\\]([a-zA-Z0-9._-]+?)(?:\.exe|\.cmd|\.bat|\.ps1)?['"]\s*/i, '$1 ')
      .replace(/^[A-Za-z]:[/\\]\S*[/\\]([a-zA-Z0-9._-]+?)(?:\.exe|\.cmd|\.bat|\.ps1)(?=\s|$)/i, '$1')
      .trim()
  }
  return raw
}

function classifyToolBucket(name: string): { key: string; singular: string; plural: string; badge: string } {
  const n = name.toLowerCase()
  if (['edit', 'write', 'write_file', 'edit_file', 'replace', 'notebookedit', 'create', 'str_replace_editor', 'file_change'].includes(n) || n.includes('replace_file')) {
    return { key: 'edit', singular: 'file change', plural: 'file changes', badge: 'edit' }
  }
  if (['read', 'read_file', 'read_many_files', 'glob', 'grep', 'grep_search', 'list_files', 'ls', 'outline', 'read_symbol', 'read_lines'].includes(n) || n.includes('read_')) {
    return { key: 'read', singular: 'read', plural: 'reads', badge: 'read' }
  }
  if (['shell', 'bash', 'run_command', 'run_shell_command'].includes(n)) {
    return { key: 'shell', singular: 'command', plural: 'commands', badge: 'shell' }
  }
  if (n.includes('web_search') || n === 'websearch' || n.includes('web_fetch') || n === 'webfetch') {
    return { key: 'web', singular: 'web lookup', plural: 'web lookups', badge: 'web' }
  }
  if (n.includes('browser_')) {
    return { key: 'browser', singular: 'browser step', plural: 'browser steps', badge: 'browser' }
  }
  if (n.includes('desktop_')) {
    return { key: 'desktop', singular: 'desktop step', plural: 'desktop steps', badge: 'desktop' }
  }
  return { key: 'tool', singular: 'tool call', plural: 'tool calls', badge: n.replace(/^mcp__[^_]+__/, '') || 'tool' }
}

function buildWorkGroup(steps: Item[], isActiveTail: boolean): WorkGroup {
  const tools = steps.filter((s) => s.kind === 'tool')
  const thoughts = steps.filter((s) => s.kind === 'thinking')
  const totalTokens = tools.reduce((a, t) => a + (t.output_tokens || 0), 0)
  const errors = tools.filter((t) => t.status === 'error').length
  const isRun = steps.some((s) => (s.kind === 'tool' && s.status === 'running') || (s.kind === 'thinking' && s.streaming))

  const bucketMap = new Map<string, { singular: string; plural: string; badge: string; count: number }>()
  for (const t of tools) {
    const b = classifyToolBucket(String(t.name || 'tool'))
    const cur = bucketMap.get(b.key)
    if (cur) cur.count++
    else bucketMap.set(b.key, { singular: b.singular, plural: b.plural, badge: b.badge, count: 1 })
  }

  const parts: string[] = []
  const badges: { label: string; count: number; kind: string }[] = []
  for (const [k, info] of bucketMap.entries()) {
    parts.push(`${info.count} ${info.count === 1 ? info.singular : info.plural}`)
    badges.push({ label: info.badge, count: info.count, kind: k })
  }
  if (thoughts.length > 0) {
    parts.push(`${thoughts.length} ${thoughts.length === 1 ? 'thought' : 'thoughts'}`)
  }

  let liveDetail = ''
  const lastStep = steps[steps.length - 1]
  if (lastStep?.kind === 'tool') {
    const sum = prettyToolSummary(lastStep)
    liveDetail = sum ? `${lastStep.name} · ${sum}` : String(lastStep.name || '')
  } else if (lastStep?.kind === 'thinking') {
    liveDetail = lastStep.streaming ? thoughtTail(lastStep.text) : thoughtHeadline(lastStep.text)
  }

  const first = steps[0]
  return {
    kind: 'work',
    key: 'w:' + (first?.id || first?.seq || 0),
    fresh: steps.some((s) => s.fresh),
    steps,
    tools,
    thoughts,
    totalTokens,
    errors,
    running: isRun,
    isActiveTail,
    headline: parts.join(' · ') || `${steps.length} steps`,
    liveDetail,
    badges: badges.slice(0, 4),
  }
}

// Group consecutive agent work steps (tool calls + interleaved thoughts) between messages so
// long runs can be minimized in one click without burying conversation text.
const groups = computed<FeedGroup[]>(() => {
  const raw = items.value
  const out: FeedGroup[] = []
  let i = 0
  while (i < raw.length) {
    const it = raw[i]
    if (it.kind === 'tool' || it.kind === 'thinking') {
      const run: Item[] = []
      while (i < raw.length && (raw[i].kind === 'tool' || raw[i].kind === 'thinking')) {
        run.push(raw[i])
        i++
      }
      // Keep a lone thought (with no tools) as a single native think-card unless in Text focus mode.
      const hasTools = run.some((x) => x.kind === 'tool')
      if (!hasTools && run.length === 1 && activityView.value !== 'clean') {
        const lone = run[0]
        out.push({ kind: 'thinking', key: 'thinking:' + (lone.id || lone.seq), fresh: lone.fresh, item: lone })
      } else {
        const isActiveTail = i === raw.length
        out.push(buildWorkGroup(run, isActiveTail))
      }
    } else {
      out.push({ kind: it.kind, key: it.kind + ':' + (it.id || it.seq), fresh: it.fresh, item: it })
      i++
    }
  }
  return out
})
const running = computed(() => !!thread.value?.running)

function isWorkOpen(g: WorkGroup): boolean {
  if (g.key in groupOpenOverrides) return groupOpenOverrides[g.key]
  if (activityView.value === 'expanded') return true
  if (activityView.value === 'clean') return false
  // Compact mode: stay open while actively streaming at the tail of a live turn (or single-step runs),
  // then auto-collapse cleanly once the assistant writes text or the turn finishes.
  if (running.value && g.isActiveTail) return true
  return false
}

function toggleWorkGroup(g: WorkGroup) {
  groupOpenOverrides[g.key] = !isWorkOpen(g)
}

const hasActivitySteps = computed(() =>
  groups.value.some((g) => g.kind === 'work' || g.kind === 'thinking'),
)

const hasExpandedActivity = computed(() =>
  groups.value.some((g) => {
    if (g.kind === 'work') return isWorkOpen(g as WorkGroup)
    if (g.kind === 'thinking') return !!g.item?.open
    return false
  }),
)

function collapseAllActivity() {
  for (const g of groups.value) {
    if (g.kind === 'work') groupOpenOverrides[g.key] = false
  }
  for (const it of items.value) {
    if (it.kind === 'thinking') {
      it.open = false
      it.userToggled = true
    } else if (it.kind === 'tool') {
      it.open = false
    }
  }
}

function expandAllActivity() {
  for (const g of groups.value) {
    if (g.kind === 'work') groupOpenOverrides[g.key] = true
  }
}

function toggleAllActivity() {
  if (hasExpandedActivity.value) collapseAllActivity()
  else expandAllActivity()
}

// What the agent is doing right now, and for how long.
const now = ref(Date.now())
let tick = 0
watch(
  running,
  (on) => {
    window.clearInterval(tick)
    if (on) {
      now.value = Date.now()
      tick = window.setInterval(() => (now.value = Date.now()), 1000)
    }
  },
  { immediate: true },
)
onBeforeUnmount(() => window.clearInterval(tick))
const turnTelemetry = computed(() => {
  let tools = 0
  let thoughts = 0
  let lastTool: Item | null = null
  let lastThought: Item | null = null
  for (let i = items.value.length - 1; i >= 0; i--) {
    const it = items.value[i]
    if (it.kind === 'user') break
    if (it.kind === 'tool') {
      tools++
      if (!lastTool) lastTool = it
    } else if (it.kind === 'thinking') {
      thoughts++
      if (!lastThought) lastThought = it
    }
  }
  return { tools, thoughts, lastTool, lastThought }
})

const liveActivity = computed<{ label: string; detail: string; isThought?: boolean; isCode?: boolean }>(() => {
  if (stopping.value) return { label: 'Stopping', detail: '' }
  for (let i = items.value.length - 1; i >= 0; i--) {
    const it = items.value[i]
    if (it.kind === 'user') break
    if (it.kind === 'tool' && it.status === 'running') {
      return { label: 'Running ' + it.name, detail: it.summary || '', isCode: true }
    }
    if (it.streaming) {
      if (it.kind === 'thinking') {
        return { label: 'Thinking', detail: thoughtTail(it.text), isThought: true }
      }
      return { label: 'Writing reply', detail: '' }
    }
  }
  if (livePhase.value?.label) {
    return {
      label: livePhase.value.label,
      detail: livePhase.value.detail,
      isThought: livePhase.value.label === 'Thinking' || livePhase.value.label === 'Intent',
      isCode: livePhase.value.label.startsWith('Preparing ') || livePhase.value.label.startsWith('Running '),
    }
  }
  const tel = turnTelemetry.value
  if (tel.lastTool) {
    return {
      label: 'Reasoning next step',
      detail: `after ${tel.lastTool.name}${tel.lastTool.summary ? ' · ' + tel.lastTool.summary : ''}`,
      isThought: true,
    }
  }
  if (tel.lastThought) {
    return {
      label: 'Thinking',
      detail: thoughtHeadline(tel.lastThought.text),
      isThought: true,
    }
  }
  for (let i = items.value.length - 1; i >= 0; i--) {
    const it = items.value[i]
    if (it.kind === 'user') break
    if (it.kind === 'status' && it.text) return { label: it.text, detail: '' }
  }
  return { label: 'Thinking', detail: seat.value?.name ? `Waiting on ${seat.value.name}` : '' }
})

const turnStepSummary = computed(() => {
  const { tools, thoughts } = turnTelemetry.value
  const parts: string[] = []
  if (thoughts > 0) parts.push(`${thoughts} ${thoughts === 1 ? 'thought' : 'thoughts'}`)
  if (tools > 0) parts.push(`${tools} ${tools === 1 ? 'tool' : 'tools'}`)
  return parts.join(' · ')
})
const elapsed = computed(() => {
  let started = 0
  for (let i = items.value.length - 1; i >= 0; i--) {
    if (items.value[i].kind === 'user') {
      started = items.value[i].ts || 0
      break
    }
  }
  if (!started) return ''
  const s = Math.max(0, Math.round((now.value - started) / 1000))
  return s < 60 ? s + ' s' : Math.floor(s / 60) + ' min ' + (s % 60) + ' s'
})

// ---------------------------------------------------------------- composer
const draft = reactive({
  seat: localStorage.getItem('ks.seat') || '',
  model: localStorage.getItem('ks.model') || 'auto',
  effort: localStorage.getItem('ks.effort') || '',
  mode: localStorage.getItem('ks.mode') ? normalizePermissionMode(localStorage.getItem('ks.mode')) : ('' as string),
})
const permPopoverOpen = ref(false)

function closePermPopoverOnOutside(e: MouseEvent) {
  if (!permPopoverOpen.value) return
  const el = e.target as HTMLElement | null
  if (!el?.closest('.perm-wrap')) permPopoverOpen.value = false
}
onMounted(() => {
  window.addEventListener('pointerdown', closePermPopoverOnOutside)
  window.addEventListener('keydown', onAskWindowKeydown, true)
})
onBeforeUnmount(() => {
  clearSendPopTimers()
  window.removeEventListener('pointerdown', closePermPopoverOnOutside)
  window.removeEventListener('keydown', onAskWindowKeydown, true)
})

async function answerApproval(action: 'allow_once' | 'allow_prefix' | 'allow_thread' | 'deny' | 'cancel', scope: 'global' | 'project' = 'global') {
  const req = activeApproval.value
  if (!req || apprBusy.value) return
  apprBusy.value = true
  try {
    const answers: Record<string, { selected: string[]; custom: string; text: string }> = {}
    if (req.kind === 'user_input' && activeAskQuestions.value.length) {
      for (const q of activeAskQuestions.value) {
        const d = askDrafts[q.id] || { selected: [], otherOpen: false, custom: '' }
        const custom = d.custom.trim()
        const selected = [...d.selected]
        const parts = [...selected]
        if (custom && !parts.includes(custom)) parts.push(custom)
        answers[q.id] = {
          selected,
          custom,
          text: parts.join(' — '),
        }
      }
    }
    await resolveApproval(req.id, {
      action,
      pattern: action === 'allow_prefix' ? req.command_prefix || req.tool_name : '',
      scope,
      reason: action === 'deny' ? apprDenyNote.value.trim() : '',
      answers: req.kind === 'user_input' ? answers : undefined,
    })
    pendingApprovals.value = pendingApprovals.value.filter((a) => a.id !== req.id)
    apprDenyNote.value = ''
    apprShowDenyNote.value = false
    for (const k of Object.keys(askDrafts)) delete askDrafts[k]
    askStep.value = 0
    if (action === 'allow_prefix') {
      const pat = req.command_prefix || req.tool_name
      toast(pat ? `Always allowing "${pat}"` : 'Allow rule saved', 'success', { duration: 2200 })
    } else if (action === 'allow_thread') {
      toast('Approved remaining actions for this thread', 'success', { duration: 2000 })
    }
  } catch (e: any) {
    toast(e?.message || 'Could not resolve approval', 'error')
  } finally {
    apprBusy.value = false
  }
}

function approvalFileSummary(req: ApprovalRequest): string[] {
  const ch = req.details?.fileChanges
  if (ch && typeof ch === 'object') return Object.keys(ch).slice(0, 8)
  if (req.details?.tool_input?.file_path) return [String(req.details.tool_input.file_path)]
  if (req.details?.tool_input?.path) return [String(req.details.tool_input.path)]
  if (req.details?.grantRoot) return [String(req.details.grantRoot)]
  return []
}
const text = ref('')
const sending = ref(false)
const input = ref<HTMLTextAreaElement | null>(null)
const fileInput = ref<HTMLInputElement | null>(null)
const dragOver = ref(false)
const attachments = ref<Attachment[]>([])
const codeClips = ref<CodeContextClip[]>([])
const uploading = ref(false)

async function removeQueued(qid: string) {
  if (!state.threadId) return
  try {
    const r = await api.del(`threads/${state.threadId}/queue/${qid}`)
    queued.value = r.items || []
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function steerQueued(qm: QueuedItem) {
  if (!state.threadId || steering.value) return
  steering.value = true
  try {
    const r = await api.post(`threads/${state.threadId}/steer`, { queue_id: qm.id })
    if (Array.isArray(r.items)) queued.value = r.items
    atBottom.value = true
    if (r.mode === 'live') {
      toast('Steered live — agent received your message mid-turn', 'success', { duration: 2200 })
    } else if (r.mode === 'redirect') {
      toast('Steered — redirecting the agent now', 'success', { duration: 2200 })
    }
  } catch (e: any) {
    toast(e.message || 'Could not steer turn', 'error')
  } finally {
    steering.value = false
  }
}

async function forkFrom(seq: number, includeTurn: boolean) {
  if (!state.threadId) return
  try {
    const r = await api.post(`threads/${state.threadId}/fork`, { seq, include_turn: includeTurn })
    if (r.thread) {
      patchThread(r.thread)
      await loadThreads()
      selectThread(r.thread.id)
      await nextTick()
      if (r.draft_text) text.value = r.draft_text
      focusComposer()
      toast(includeTurn ? 'Forked thread from this turn' : 'Forked thread ready to edit and re-send', 'success', { duration: 2400 })
    }
  } catch (e: any) {
    toast(e.message || 'Could not fork thread', 'error')
  }
}

// Git worktree creation dialog for parallel isolated threads
const wtDlg = ref<HTMLDialogElement | null>(null)
const wtBranch = ref('')
const wtBase = ref('')
const wtBusy = ref(false)
function openWorktreeDialog() {
  if (!project.value) {
    overlays.picker = true
    return
  }
  wtBranch.value = ''
  wtBase.value = ''
  nextTick(() => wtDlg.value && !wtDlg.value.open && wtDlg.value.showModal())
}
async function createWorktreeThread() {
  if (!project.value || !wtBranch.value.trim() || wtBusy.value) return
  wtBusy.value = true
  try {
    const t: Thread = await api.post('threads', {
      project_id: project.value.id,
      seat: seatId.value,
      model: draft.model,
      effort: draft.effort,
      mode: draft.mode,
      worktree_branch: wtBranch.value.trim(),
      worktree_base: wtBase.value.trim(),
    })
    wtDlg.value?.close()
    patchThread(t)
    await loadThreads()
    selectThread(t.id)
    toast(`Created worktree thread on ${t.worktree_branch}`, 'success', { duration: 2600 })
    focusComposer()
  } catch (e: any) {
    toast(e.message || 'Could not create worktree', 'error')
  } finally {
    wtBusy.value = false
  }
}

function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const fr = new FileReader()
    fr.onload = () => resolve(String(fr.result || ''))
    fr.onerror = () => reject(new Error('Could not read file'))
    fr.readAsDataURL(file)
  })
}
async function attachFiles(files: FileList | File[]) {
  const list = Array.from(files)
  if (!list.length) return
  uploading.value = true
  try {
    for (const f of list.slice(0, 6)) {
      if (f.size > 16 * 1024 * 1024) {
        toast(`${f.name} is over 16 MB`, 'error')
        continue
      }
      const dataUrl = await readAsDataUrl(f)
      const up: Attachment = await api.post('uploads', {
        name: f.name || `paste-${Date.now()}.png`,
        mime: f.type || 'application/octet-stream',
        data_base64: dataUrl,
      })
      attachments.value.push(up)
    }
  } catch (e: any) {
    toast(e.message || 'Upload failed', 'error')
  } finally {
    uploading.value = false
  }
}
function onPickFiles(e: Event) {
  const el = e.target as HTMLInputElement
  if (el.files?.length) void attachFiles(el.files)
  el.value = ''
}
function onPaste(e: ClipboardEvent) {
  const files = Array.from(e.clipboardData?.files || [])
  if (files.length) {
    e.preventDefault()
    void attachFiles(files)
  }
}
function onDropFiles(e: DragEvent) {
  dragOver.value = false
  const files = Array.from(e.dataTransfer?.files || [])
  if (files.length) void attachFiles(files)
}

const seatId = computed(() => thread.value?.seat || draft.seat || usableSeats.value[0]?.id || '')
const seat = computed(() => seatById(seatId.value))
const model = computed(() => thread.value?.model || draft.model)
const effort = computed(() => (thread.value ? (thread.value.effort ?? '') : draft.effort))
const mode = computed<PermissionMode>(() => normalizePermissionMode(thread.value?.mode || draft.mode || state.permissions.default_mode))
const modeMeta = computed(() => PERMISSION_MODES.find((m) => m.id === mode.value) || PERMISSION_MODES[1])
const seatLocked = computed(() => running.value)
const isAgent = computed(() => seat.value?.kind === 'agent')
const isSmartTier = computed(() => isAgent.value && model.value === 'auto')
const showEffortPicker = computed(() => !isSmartTier.value && seatSupportsEffort(seatId.value))
const effortLabel = computed(() => EFFORT_LABEL[effort.value || ''] || effort.value)
const modelLabel = computed(() => {
  const m = model.value
  if (isAgent.value && m === 'auto') return 'Smart Tier'
  if (m === 'default') return 'CLI default'
  const list = seat.value?.models || []
  return list.find((x) => x.id === m)?.label || (m === 'auto' ? list[0]?.label : shortModel(m)) || 'Model'
})

watch(
  usableSeats,
  (list) => {
    if (!list.some((s) => s.id === draft.seat)) {
      const preferred = ['claude', 'codex', 'antigravity', 'gemini', 'copilot', 'openrouter', 'ollama'].find((id) => list.some((s) => s.id === id))
      draft.seat = preferred || list[0]?.id || ''
    }
  },
  { immediate: true },
)

watch(
  [seatId, model, mode],
  ([s, m, md]) => {
    syncLiveTarget({ seat: s, model: m, mode: md })
  },
  { immediate: true },
)

watch(
  () => state.projectId,
  () => {
    if (voiceState.liveActive) stopLiveSession()
  },
)

watch(
  () => [live.streamingUser, live.streamingAssistant],
  ([u, a]) => {
    if (u || a) scrollDown()
  },
)

async function setSeat(id: string) {
  if (running.value) {
    toast('Stop the active turn before switching local agents.', 'info')
    return
  }
  draft.seat = id
  draft.model = 'auto'
  localStorage.setItem('ks.seat', id)
  updateLayoutPrefs({ defaultSeat: id, defaultModel: 'auto' })
  if (thread.value && thread.value.seat !== id) {
    await patch({ seat: id, model: 'auto' })
  }
}
async function setModel(id: string) {
  draft.model = id
  localStorage.setItem('ks.model', id)
  updateLayoutPrefs({ defaultModel: id })
  if (thread.value) await patch({ model: id })
}
async function setEffort(id: string) {
  draft.effort = id
  localStorage.setItem('ks.effort', id)
  updateLayoutPrefs({ defaultEffort: id })
  if (thread.value) await patch({ effort: id })
}
async function setMode(id: string) {
  draft.mode = id
  localStorage.setItem('ks.mode', id)
  updateLayoutPrefs({ defaultMode: id })
  if (thread.value) await patch({ mode: id })
}

// Keep composer defaults & reading view synced when SQLite `ui.layout` hydrates on boot.
watch(
  () => [layoutPrefs.activityView, layoutPrefs.liveThoughts, layoutPrefs.defaultSeat, layoutPrefs.defaultModel, layoutPrefs.defaultEffort, layoutPrefs.defaultMode] as const,
  ([av, lt, ds, dm, de, dmode]) => {
    if (av && av !== activityView.value) activityView.value = av
    if (typeof lt === 'boolean' && lt !== liveThoughts.value) liveThoughts.value = lt
    if (ds && !draft.seat) draft.seat = ds
    if (dm && draft.model === 'auto' && dm !== 'auto') draft.model = dm
    if (de && !draft.effort) draft.effort = de
    if (dmode && !draft.mode) draft.mode = normalizePermissionMode(dmode)
  },
  { immediate: true },
)
async function patch(body: Record<string, unknown>) {
  if (!thread.value) return
  try {
    const t = await api.patch(`threads/${thread.value.id}`, body)
    thread.value = t
    patchThread(t)
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

const hasDraft = computed(() => !!(text.value.trim() || attachments.value.length || codeClips.value.length))
watch(hasDraft, (v) => {
  if (!v) closeSendPopNow()
})
const shortSeatName = computed(() => {
  const map: Record<string, string> = {
    claude: 'Claude',
    codex: 'Codex',
    antigravity: 'Antigravity',
    gemini: 'Gemini',
    copilot: 'Copilot',
    openrouter: 'OpenRouter',
    ollama: 'Ollama',
  }
  return map[seatId.value] || seat.value?.name || ''
})
const modelSecondaryLabel = computed(() => {
  if (showEffortPicker.value && effort.value) return effortLabel.value
  return shortSeatName.value
})
const shortModeLabel = computed(() => {
  if (mode.value === 'review') return 'Review'
  if (mode.value === 'plan') return 'Plan'
  if (mode.value === 'turbo') return 'Turbo'
  return 'Auto'
})
const modelTriggerTip = computed(() => {
  const parts = [seat.value?.name || 'Agent', modelLabel.value]
  if (showEffortPicker.value && effort.value) parts.push(`${effortLabel.value} effort`)
  return `${parts.join(' · ')} — switch agent, model, or effort`
})

function unifiedModelMenu(e: MouseEvent) {
  const list = seat.value?.models || []
  const levels = showEffortPicker.value ? effortLevelsForSeat(seatId.value) : []
  const items: (MenuItem | false | null)[] = [
    { heading: seatLocked.value ? 'Agent CLI (wait for turn to finish)' : 'Agent CLI' },
    ...usableSeats.value.map(
      (s): MenuItem => ({
        label: s.name,
        hint: s.version.match(/\d+\.\d+(\.\d+)?/)?.[0] || '',
        checked: s.id === seatId.value,
        disabled: seatLocked.value && s.id !== seatId.value,
        run: () => setSeat(s.id),
      }),
    ),
    { sep: true },
    { heading: seat.value ? `Model · ${seat.value.name}` : 'Model' },
    isAgent.value && {
      label: 'Smart Tier',
      icon: 'bolt',
      hint: 'Picks per request',
      checked: model.value === 'auto',
      run: () => setModel('auto'),
    },
    ...list.map((m): MenuItem => {
      const parts = [TIER_LABEL[m.tier] || '', m.badge || '', m.price_label || ''].filter(Boolean)
      return {
        label: m.label,
        hint: parts.join(' · '),
        checked: model.value === m.id || (!isAgent.value && model.value === 'auto' && m === list[0]),
        run: () => setModel(m.id),
      }
    }),
    isAgent.value && {
      label: 'CLI default',
      hint: 'Whatever the CLI picks',
      checked: model.value === 'default',
      run: () => setModel('default'),
    },
    ...(levels.length
      ? [
          { sep: true } as MenuItem,
          { heading: 'Reasoning effort' } as MenuItem,
          { label: 'Default effort', hint: 'Model decides', checked: !effort.value, run: () => setEffort('') } as MenuItem,
          ...levels.map(
            (lvl): MenuItem => ({
              label: EFFORT_LABEL[lvl] || lvl,
              hint: EFFORT_HINT[lvl] || '',
              checked: effort.value === lvl,
              run: () => setEffort(lvl),
            }),
          ),
        ]
      : []),
    { sep: true },
    { label: 'Agents, models & budgets…', icon: 'sliders', run: () => openSettings('models') },
  ]
  openMenu(e.currentTarget as HTMLElement, items)
}

function composerPlusMenu(e: MouseEvent) {
  const customCmds = slashCommands.value.filter((c) => c.category === 'Custom Skills')
  const repoSkills = activeSkills.value.filter((s) => ['deslop', 'diff_reviewer', 'dev_testing_guide', 'release_changelog'].includes(s.id))
  const items: (MenuItem | false | null)[] = [
    { heading: 'Attach & create' },
    { label: 'Attach file, image or PDF…', icon: 'paperclip', disabled: uploading.value, run: () => fileInput.value?.click() },
    { label: 'Generate image (Image Studio)', icon: 'image', hint: 'Nano Banana / GPT', run: () => (overlays.imageStudio = true) },
    ...(isAgent.value
      ? [
          { sep: true } as MenuItem,
          { heading: 'Workflows & slash commands (or type /)' } as MenuItem,
          { label: '/btw · Quick side-question', icon: 'chats', hint: '0 context bloat', run: () => useStarter('/btw ') } as MenuItem,
          { label: '/goal · Autonomous Goal Mode', icon: 'bolt', hint: 'Deep + verify', run: () => useStarter('/goal ') } as MenuItem,
          { label: '/grill-me · Architecture interview', icon: 'brain', hint: 'Spec first', run: () => useStarter('/grill-me ') } as MenuItem,
          { label: '/learn · Persist lesson / setup', icon: 'memory', hint: 'Memory/Rule/Skill', run: () => useStarter('/learn ') } as MenuItem,
          { label: '/babysit · Keep PR merge-ready', icon: 'pr', hint: 'CI + comments', run: () => useStarter('/babysit') } as MenuItem,
          { label: '/schedule · Recurring task', icon: 'schedule', hint: 'Scheduler', run: () => useStarter('/schedule 1h ') } as MenuItem,
          { sep: true } as MenuItem,
          { heading: 'Keystone Craft (Style System)' } as MenuItem,
          {
            label: 'Style System (/craft edit)',
            icon: 'palette',
            hint: hasDesignSystem.value ? 'DESIGN.md' : 'Right panel',
            run: () => openStyleSystemPanel(),
          } as MenuItem,
          { label: 'Learn Style System (/craft learn)', icon: 'refresh', hint: 'Auto-scan', run: () => void runCraftLearnInstant() } as MenuItem,
          ...(repoSkills.length
            ? [
                { sep: true } as MenuItem,
                { heading: 'Code & release skills' } as MenuItem,
                ...repoSkills.map(
                  (s): MenuItem => ({
                    label: SKILL_ACTION_LABEL[s.id] || s.title,
                    icon: s.id === 'diff_reviewer' ? 'diff' : 'sparkles',
                    hint: s.repo_override ? 'Repo skill' : 'Built-in',
                    run: () => {
                      if (s.quick_prompt) useStarter(s.quick_prompt)
                    },
                  }),
                ),
              ]
            : []),
          ...(customCmds.length
            ? [
                { sep: true } as MenuItem,
                { heading: 'Custom skills' } as MenuItem,
                ...customCmds.map(
                  (c): MenuItem => ({
                    label: c.name,
                    icon: 'sparkles',
                    hint: c.source,
                    run: () => useStarter(c.insert),
                  }),
                ),
              ]
            : []),
          { sep: true } as MenuItem,
          { label: 'Guardrails & hooks settings…', icon: 'shield', run: () => openSettings('guardrails') } as MenuItem,
        ]
      : []),
  ]
  openMenu(e.currentTarget as HTMLElement, items)
}

function seatMenu(e: MouseEvent) {
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Agent for this thread' },
    ...usableSeats.value.map((s): MenuItem => ({ label: s.name, hint: s.version.match(/\d+\.\d+(\.\d+)?/)?.[0] || '', checked: s.id === seatId.value, run: () => setSeat(s.id) })),
    { sep: true },
    { label: 'Manage seats', icon: 'bot', run: () => openSettings('seats') },
  ])
}
function modelMenu(e: MouseEvent) {
  const list = seat.value?.models || []
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Model' },
    isAgent.value && { label: 'Smart Tier', icon: 'bolt', hint: 'Picks per request', checked: model.value === 'auto', run: () => setModel('auto') },
    ...list.map((m): MenuItem => {
      const parts = [TIER_LABEL[m.tier] || '', m.badge || '', m.price_label || ''].filter(Boolean)
      const hint = parts.join(' · ')
      return { label: m.label, hint, checked: model.value === m.id || (!isAgent.value && model.value === 'auto' && m === list[0]), run: () => setModel(m.id) }
    }),
    isAgent.value && { label: 'CLI default', hint: 'Whatever the CLI picks', checked: model.value === 'default', run: () => setModel('default') },
  ])
}
function effortMenu(e: MouseEvent) {
  const levels = effortLevelsForSeat(seatId.value)
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Reasoning effort' },
    { label: 'Default', hint: 'Let the model / CLI decide', checked: !effort.value, run: () => setEffort('') },
    ...levels.map(
      (lvl): MenuItem => ({
        label: EFFORT_LABEL[lvl] || lvl,
        hint: EFFORT_HINT[lvl] || '',
        checked: effort.value === lvl,
        run: () => setEffort(lvl),
      }),
    ),
    { sep: true },
    { label: 'Configure Smart Tier effort…', icon: 'bolt', run: () => openSettings('models') },
  ])
}
function togglePermPopover() {
  permPopoverOpen.value = !permPopoverOpen.value
}
async function pickPermissionMode(id: PermissionMode) {
  permPopoverOpen.value = false
  await setMode(id)
}

// Default skills, slash commands & editable Style System for the active project.
interface SkillEntry {
  id: string
  title: string
  skill_slug: string
  effective: boolean
  repo_override: string | null
  quick_prompt: string | null
}
interface SlashCmd {
  name: string
  insert: string
  args: string
  category: string
  description: string
  icon: string
  mode: string
  aliases: string[]
  source: string
}
interface BtwNote {
  id: string
  question: string
  answer: string
  loading: boolean
  error: string
  model: string
  seatName: string
  durationMs: number
  collapsed: boolean
}
const activeSkills = ref<SkillEntry[]>([])
const slashCommands = ref<SlashCmd[]>([])
const hasDesignSystem = ref(false)
const slashDismissed = ref(false)

function openStyleSystemPanel() {
  if (!project.value && !state.projects.length) {
    toast('Add or open a project workspace first to edit its Style System.', 'info')
    return
  }
  openRightTab('design')
}
const slashIndex = ref(0)
const btwNotes = ref<BtwNote[]>([])

const SKILL_ACTION_LABEL: Record<string, string> = {
  deslop: 'Deslop local diff',
  diff_reviewer: 'Review diff (read-only)',
  dev_testing_guide: 'Write testing guide',
  release_changelog: 'Write release changelog',
}
async function loadActiveSkills() {
  try {
    const [g, sc] = await Promise.all([
      project.value ? api.get('guardrails' + qs({ project: project.value.id })).catch(() => ({ items: [] })) : Promise.resolve({ items: [] }),
      api.get('slash/commands' + qs({ project: project.value?.id || undefined })).catch(() => ({ commands: [] })),
    ])
    activeSkills.value = (g.items || []).filter((x: any) => x.kind === 'skill' && x.effective && x.quick_prompt)
    slashCommands.value = sc.commands || []
    hasDesignSystem.value = !!sc.has_design_system
  } catch {
    activeSkills.value = []
  }
}
watch(() => state.projectId, loadActiveSkills, { immediate: true })
watch(() => state.view, (v) => {
  if (v === 'workspace') loadActiveSkills()
})
let offDesignSaved: (() => void) | null = null
onMounted(() => {
  offDesignSaved = onAct('design:saved', () => {
    hasDesignSystem.value = true
    void loadActiveSkills()
  })
})
onBeforeUnmount(() => {
  offDesignSaved?.()
  offDesignSaved = null
})

// Live `/` autocomplete right above the composer.
const slashQuery = computed(() => {
  const raw = text.value
  if (!raw.startsWith('/') || raw.includes('\n')) return null
  // Close autocomplete once the user moves past the command word (unless typing `/craft <sub>`).
  const sp = raw.indexOf(' ')
  if (sp >= 0) {
    const first = raw.slice(0, sp).toLowerCase()
    if (first === '/craft' || first === '/impeccable' || first === '/design') {
      const rest = raw.slice(sp + 1)
      if (!rest.includes(' ')) return raw.toLowerCase()
    }
    return null
  }
  return raw.toLowerCase()
})

const slashFiltered = computed<SlashCmd[]>(() => {
  const q = slashQuery.value
  if (q === null) return []
  if (q === '/') return slashCommands.value
  const needle = q.slice(1)
  return slashCommands.value.filter((c) => {
    const name = c.name.toLowerCase().replace(/^\//, '')
    const hay = [name, ...c.aliases.map((a) => a.toLowerCase().replace(/^\//, '')), c.category.toLowerCase(), c.description.toLowerCase()].join(' ')
    return hay.includes(needle)
  })
})

const slashOpen = computed(() => !slashDismissed.value && slashQuery.value !== null && slashFiltered.value.length > 0)

watch(text, () => {
  slashDismissed.value = false
  slashIndex.value = 0
})

async function runCraftLearnInstant() {
  if (!project.value) {
    toast('Choose a project workspace first to learn its Style System.', 'info')
    return
  }
  toast(`Learning Style System from ${project.value.name}…`, 'info', { duration: 2000 })
  try {
    const r = await api.post('design-system/scan', { project_id: project.value.id, save: true })
    hasDesignSystem.value = true
    const cols = r.parsed?.colors?.length || 0
    const comps = r.parsed?.components?.length || 0
    toast(`Learned ${cols} colors & ${comps} components into ${r.path || 'DESIGN.md'}`, 'success', { duration: 2800 })
    openRightTab('design')
    act('design:reload')
    void loadActiveSkills()
  } catch (e: any) {
    toast(e?.message || 'Could not scan project Style System', 'error')
  }
}

async function runBtw(question: string) {
  const q = question.trim()
  if (!q) {
    toast('Type a question after /btw (e.g. /btw what port does the server run on?)', 'info')
    return
  }
  const id = 'btw_' + Date.now()
  const note = reactive<BtwNote>({
    id,
    question: q,
    answer: '',
    loading: true,
    error: '',
    model: '',
    seatName: seat.value?.name || '',
    durationMs: 0,
    collapsed: false,
  })
  btwNotes.value = [note, ...btwNotes.value].slice(0, 3)
  try {
    const r = state.threadId
      ? await api.post(`threads/${state.threadId}/btw`, { question: q, seat: seatId.value })
      : await api.post('btw', { project_id: project.value?.id || '', seat: seatId.value, question: q })
    note.answer = r.answer || ''
    note.model = r.model || ''
    note.seatName = r.seat_name || note.seatName
    note.durationMs = r.duration_ms || 0
  } catch (e: any) {
    note.error = e?.message || 'Could not answer /btw side question'
  } finally {
    note.loading = false
  }
}

function dismissBtw(id: string) {
  btwNotes.value = btwNotes.value.filter((b) => b.id !== id)
}

function insertBtwIntoComposer(b: BtwNote) {
  const snippet = b.answer.trim()
  if (!snippet) return
  text.value = text.value ? `${text.value}\n\n${snippet}` : snippet
  focusComposer()
}

function applySlashCommand(cmd: SlashCmd) {
  slashDismissed.value = true
  if (cmd.mode === 'craft_edit') {
    text.value = ''
    openStyleSystemPanel()
    return
  }
  if (cmd.mode === 'craft_learn') {
    text.value = ''
    void runCraftLearnInstant()
    return
  }
  if (cmd.mode === 'action') {
    text.value = ''
    if (cmd.name === '/compact' || cmd.name === '/handoff') {
      if (thread.value && !thread.value.running && thread.value.turns > 0) void compactThread(thread.value)
      else toast('Send at least one message first to compact context.', 'info')
    } else if (cmd.name === '/memory') {
      go('memory')
    } else if (cmd.name === '/clear') {
      newThread(project.value?.id || '')
    }
    return
  }
  text.value = cmd.insert
  focusComposer()
}

function skillsMenu(e: MouseEvent) {
  const customCmds = slashCommands.value.filter((c) => c.category === 'Custom Skills')
  const items: (MenuItem | false | null)[] = [
    { heading: 'Workflows & slash commands' },
    { label: '/btw · Quick side-question', icon: 'chats', hint: 'No context bloat', run: () => useStarter('/btw ') },
    { label: '/goal · Autonomous Goal Mode', icon: 'bolt', hint: 'Deep + verify', run: () => useStarter('/goal ') },
    { label: '/grill-me · Architecture interview', icon: 'brain', hint: 'Spec first', run: () => useStarter('/grill-me ') },
    { label: '/learn · Persist lesson / setup', icon: 'memory', hint: 'Memory/Rule/Skill', run: () => useStarter('/learn ') },
    { label: '/babysit · Keep PR merge-ready', icon: 'pr', hint: 'CI + comments', run: () => useStarter('/babysit') },
    { label: '/schedule · Recurring background task', icon: 'schedule', hint: 'Scheduler', run: () => useStarter('/schedule 1h ') },
    { sep: true },
    { heading: 'Keystone Craft (Style System)' },
    {
      label: 'Style System (/craft edit)',
      icon: 'palette',
      hint: hasDesignSystem.value ? 'DESIGN.md' : 'Right panel',
      run: () => openStyleSystemPanel(),
    },
    { label: 'Learn Style System from code (/craft learn)', icon: 'refresh', hint: 'Auto-scan', run: () => void runCraftLearnInstant() },
    { label: '/craft critique · UX & visual review', icon: 'palette', run: () => useStarter('/craft critique ') },
    { label: '/craft polish · Pre-ship craft pass', icon: 'sparkles', run: () => useStarter('/craft polish ') },
    { sep: true },
    { heading: 'Create customizations' },
    { label: '/create-skill · New Agent Skill', icon: 'sparkles', run: () => useStarter('/create-skill ') },
    { label: '/create-rule · New path rule', icon: 'shield', run: () => useStarter('/create-rule ') },
    { label: '/create-hook · New lifecycle hook', icon: 'terminal', run: () => useStarter('/create-hook ') },
    { label: '/create-automation · New scheduled task', icon: 'schedule', run: () => useStarter('/create-automation ') },
    { sep: true },
    { heading: 'Security & audit' },
    { label: '/security-audit · Full codebase security audit', icon: 'shield', hint: 'Deep', run: () => useStarter('/security-audit ') },
    { label: '/secret-scan · Scan for leaked credentials', icon: 'lock', hint: 'Fast', run: () => useStarter('/secret-scan') },
    { label: '/dep-audit · Supply-chain & CVE audit', icon: 'shield', hint: 'Deps + CI', run: () => useStarter('/dep-audit') },
    { label: '/pre-merge-sec · Diff-scoped PR security gate', icon: 'diff', hint: 'Diff only', run: () => useStarter('/pre-merge-sec') },
    { label: '/agent-trust-audit · Audit untrusted repo config', icon: 'shield-alert', hint: 'Pre-trust', run: () => useStarter('/agent-trust-audit') },
    { sep: true },
    { heading: 'Code & release skills' },
    ...activeSkills.value
      .filter((s) => ['deslop', 'diff_reviewer', 'dev_testing_guide', 'release_changelog'].includes(s.id))
      .map(
        (s): MenuItem => ({
          label: SKILL_ACTION_LABEL[s.id] || s.title,
          icon: s.id === 'diff_reviewer' ? 'diff' : 'sparkles',
          hint: s.repo_override ? 'Repo skill' : 'Built-in',
          run: () => {
            if (s.quick_prompt) useStarter(s.quick_prompt)
          },
        }),
      ),
    ...(customCmds.length
      ? [
          { sep: true } as MenuItem,
          { heading: 'Custom skills' } as MenuItem,
          ...customCmds.map(
            (c): MenuItem => ({
              label: c.name,
              icon: 'sparkles',
              hint: c.source,
              run: () => useStarter(c.insert),
            }),
          ),
        ]
      : []),
    { sep: true },
    { label: 'Guardrails & hooks settings', icon: 'shield', run: () => openSettings('guardrails') },
  ]
  openMenu(e.currentTarget as HTMLElement, items)
}

// Live Smart Tier preview: classified locally by the engine, no tokens spent.
const route = ref<any>(null)
let previewTimer = 0
watch([text, seatId, model, () => state.threadId], () => {
  window.clearTimeout(previewTimer)
  if (model.value !== 'auto' || !isAgent.value || text.value.trim().length < 8) {
    route.value = null
    return
  }
  previewTimer = window.setTimeout(async () => {
    try {
      route.value = await api.post('tier/preview', { text: text.value, seat: seatId.value, thread_id: state.threadId })
    } catch {
      route.value = null
    }
  }, 300)
})

const COMPOSER_H_KEY = 'ks.composer.h'
const composerWrap = ref<HTMLElement | null>(null)
const composerExpanded = ref(false)
const composerDragging = ref(false)
const composerManualH = ref<number>(
  (() => {
    const raw = Number(localStorage.getItem(COMPOSER_H_KEY) || 0)
    return Number.isFinite(raw) && raw >= 48 ? Math.round(raw) : 0
  })(),
)
const isMultiLineDraft = ref(false)
const showComposerExpandBtn = computed(
  () => composerExpanded.value || composerManualH.value > 0 || isMultiLineDraft.value || text.value.length >= 60,
)

function composerMaxHeight(): number {
  const vh = typeof window !== 'undefined' ? window.innerHeight : 900
  return Math.max(220, Math.min(540, Math.round(vh * 0.56)))
}
function composerAutoMax(): number {
  const vh = typeof window !== 'undefined' ? window.innerHeight : 900
  return Math.max(160, Math.min(300, Math.round(vh * 0.34)))
}
function composerExpandedTarget(): number {
  const vh = typeof window !== 'undefined' ? window.innerHeight : 900
  return Math.max(220, Math.min(440, Math.round(vh * 0.42)))
}

function autosize() {
  const el = input.value
  if (!el) return
  const maxH = composerMaxHeight()
  const autoMax = composerAutoMax()

  // Measure true unwrapped content height cleanly without scrollbar width distortion.
  el.style.overflowY = 'hidden'
  el.style.height = '0px'
  const natural = el.scrollHeight
  const baseMin = el.closest('.center-blank') ? 36 : 28
  isMultiLineDraft.value = !!el.value && (natural > baseMin + 12 || el.value.includes('\n'))

  if (composerExpanded.value) {
    const target = Math.min(maxH, Math.max(composerExpandedTarget(), Math.min(natural, maxH)))
    el.style.height = target + 'px'
    el.style.overflowY = natural > target + 2 ? 'auto' : 'hidden'
    return
  }

  if (composerManualH.value > 0) {
    const target = Math.min(maxH, Math.max(48, composerManualH.value))
    el.style.height = target + 'px'
    el.style.overflowY = natural > target + 2 ? 'auto' : 'hidden'
    return
  }

  if (!el.value) {
    el.style.height = ''
    el.style.overflowY = 'hidden'
    return
  }

  const target = Math.min(Math.max(natural, baseMin), autoMax)
  el.style.height = target + 'px'
  el.style.overflowY = natural > target + 2 ? 'auto' : 'hidden'
}

function toggleComposerExpand() {
  if (composerExpanded.value) {
    composerExpanded.value = false
  } else {
    composerExpanded.value = true
  }
  nextTick(() => {
    autosize()
    input.value?.focus()
  })
}

function resetComposerHeight() {
  composerExpanded.value = false
  composerManualH.value = 0
  localStorage.removeItem(COMPOSER_H_KEY)
  nextTick(autosize)
}

function startComposerResize(e: PointerEvent) {
  if (e.button !== 0) return
  const el = input.value
  if (!el) return
  e.preventDefault()
  const startY = e.clientY
  const startH = Math.round(el.getBoundingClientRect().height)
  const maxH = composerMaxHeight()
  composerExpanded.value = false
  composerDragging.value = true
  document.body.style.cursor = 'ns-resize'
  document.body.style.userSelect = 'none'

  const onMove = (ev: PointerEvent) => {
    const delta = startY - ev.clientY
    const nextH = Math.round(startH + delta)
    if (nextH <= 44) {
      composerManualH.value = 0
    } else {
      composerManualH.value = Math.min(maxH, Math.max(48, nextH))
    }
    autosize()
  }
  const onUp = () => {
    composerDragging.value = false
    document.body.style.cursor = ''
    document.body.style.userSelect = ''
    window.removeEventListener('pointermove', onMove)
    window.removeEventListener('pointerup', onUp)
    window.removeEventListener('pointercancel', onUp)
    if (composerManualH.value > 0) {
      localStorage.setItem(COMPOSER_H_KEY, String(composerManualH.value))
    } else {
      localStorage.removeItem(COMPOSER_H_KEY)
    }
    autosize()
  }
  window.addEventListener('pointermove', onMove)
  window.addEventListener('pointerup', onUp)
  window.addEventListener('pointercancel', onUp)
}

let composerRO: ResizeObserver | null = null

// Unsent text survives switching threads and restarting the app.
const draftKey = computed(() => 'ks.draft.' + (state.threadId || 'new'))
watch(
  draftKey,
  (k) => {
    text.value = localStorage.getItem(k) || ''
    nextTick(autosize)
  },
  { immediate: true },
)
watch(text, (v) => {
  if (v) localStorage.setItem(draftKey.value, v)
  else localStorage.removeItem(draftKey.value)
  nextTick(autosize)
})
watch([composerExpanded, composerManualH], () => nextTick(autosize))

// ---------------------------------------------------------------- code context clips (from Code / Markdown editor)
const activeCodeTab = computed(() => (props.docked && project.value ? activeTab(project.value.id) : null))
const activeCodeAlreadyAttached = computed(() => {
  const t = activeCodeTab.value
  if (!t) return true
  return codeClips.value.some((c) => c.path === t.path)
})

function clipFileName(path: string): string {
  const parts = path.replace(/\\/g, '/').split('/')
  return parts[parts.length - 1] || path
}
function clipLineLabel(c: CodeContextClip): string {
  if (!c.startLine) return c.linesOnly ? '@File' : 'File'
  const range = c.endLine && c.endLine !== c.startLine ? `L${c.startLine}–${c.endLine}` : `L${c.startLine}`
  return c.linesOnly ? `@${range}` : range
}
function clipTooltip(c: CodeContextClip): string {
  const header = formatCodeRef(c) + (c.linesOnly ? ' (line reference)' : '')
  if (!c.code) return `${header} — click to jump in editor`
  const preview = c.code.split(/\r?\n/).slice(0, 6).join('\n')
  return `${header}\n${preview}${c.code.split(/\r?\n/).length > 6 ? '\n…' : ''}`
}
function addCodeClip(clip: CodeContextClip) {
  const idx = codeClips.value.findIndex(
    (x) => x.path === clip.path && x.startLine === clip.startLine && x.endLine === clip.endLine && !!x.linesOnly === !!clip.linesOnly,
  )
  if (idx >= 0) {
    codeClips.value[idx] = clip
  } else {
    codeClips.value.push(clip)
  }
  // If starting a fresh unassigned chat, automatically link it to the code file's project so the agent can edit it.
  if (clip.projectId && !state.projectId && (!thread.value || thread.value.turns === 0)) {
    selectProject(clip.projectId)
  }
}
function attachActiveCodeFile() {
  const t = activeCodeTab.value
  if (!t || !project.value) return
  addCodeClip({
    id: `${t.path}:0-0:ref:${Date.now()}`,
    projectId: project.value.id,
    path: t.path,
    startLine: 0,
    endLine: 0,
    linesOnly: true,
  })
  focusComposer()
}
function jumpToClip(c: CodeContextClip) {
  if (c.projectId && c.projectId !== state.projectId) selectProject(c.projectId)
  go('code')
  nextTick(() => {
    act('code:open', c.path)
    if (c.startLine > 0) {
      window.setTimeout(() => act('debug:jump', { path: c.path, line: c.startLine, endLine: c.endLine }), 90)
    }
  })
}
function composeOutgoingText(raw: string, clips: CodeContextClip[]): string {
  if (!clips.length) return raw
  const blocks = clips.map((c) => {
    const loc = formatCodeRef(c)
    if (c.code && !c.linesOnly) {
      const lines = c.code.split(/\r?\n/)
      const start = c.startLine || 1
      const numbered = lines.map((ln, i) => `${start + i}: ${ln}`).join('\n')
      const fence = c.lang || ''
      return `Context \`${loc}\`:\n\`\`\`${fence}\n${numbered}\n\`\`\``
    }
    return `Context reference: \`${loc}\``
  })
  return raw ? `${blocks.join('\n\n')}\n\n${raw}` : blocks.join('\n\n')
}
function dockedThreadMenu(e: MouseEvent) {
  const curPid = project.value?.id || ''
  const projThreads = curPid
    ? state.threads.filter((t) => t.project_id === curPid).sort((a, b) => b.updated_at - a.updated_at).slice(0, 10)
    : []
  const otherThreads = state.threads
    .filter((t) => !curPid || t.project_id !== curPid)
    .sort((a, b) => b.updated_at - a.updated_at)
    .slice(0, 8)
  const items: (MenuItem | false | null)[] = [
    {
      label: project.value ? `New chat in ${project.value.name}` : 'New chat',
      icon: 'new-thread',
      run: () => newThread(project.value?.id || ''),
    },
    ...(projThreads.length
      ? [
          { sep: true } as MenuItem,
          { heading: project.value?.name || 'Workspace chats' } as MenuItem,
          ...projThreads.map((t) => ({
            label: t.title || 'New chat',
            icon: t.running ? 'bolt' : 'chat',
            hint: t.running ? 'working' : ago(t.updated_at),
            checked: t.id === state.threadId,
            run: () => selectThread(t.id),
          })),
        ]
      : []),
    ...(otherThreads.length
      ? [
          { sep: true } as MenuItem,
          { heading: 'Other chats' } as MenuItem,
          ...otherThreads.map((t) => ({
            label: t.title || 'New chat',
            icon: 'chat',
            hint: (t.project_id ? projectById(t.project_id)?.name : 'General') || '',
            checked: t.id === state.threadId,
            run: () => selectThread(t.id),
          })),
        ]
      : []),
  ]
  openMenu(e.currentTarget as HTMLElement, items)
}

function focusComposer() {
  nextTick(() => input.value?.focus())
}
async function send(runAction: 'steer' | 'queue' | 'fork' = 'steer') {
  closeSendPopNow()
  const rawBody = text.value.trim()
  const clips = [...codeClips.value]
  const atts = [...attachments.value]
  if ((!rawBody && !atts.length && !clips.length) || sending.value) return
  slashDismissed.value = true

  // Track predicted-prompt telemetry (accepted vs edited) without blocking send.
  const prevAccepted = acceptedPrediction.value
  const prevShown = prediction.value
  cancelPendingPredictionReq()
  prediction.value = null
  acceptedPrediction.value = null
  if (prevAccepted && prevAccepted.id > 0) {
    const exact = rawBody.toLowerCase() === prevAccepted.text.trim().toLowerCase()
    api.post('predict/feedback', { id: prevAccepted.id, outcome: exact ? 'accepted' : 'edited' }).catch(() => {})
  } else if (prevShown && prevShown.id > 0 && rawBody.toLowerCase() === prevShown.text.trim().toLowerCase()) {
    api.post('predict/feedback', { id: prevShown.id, outcome: 'accepted' }).catch(() => {})
  }

  // --- Client-handled instant slash commands (never block or pollute thread context!) ---
  if (rawBody.startsWith('/')) {
    const sp = rawBody.search(/\s/)
    const cmdWord = (sp >= 0 ? rawBody.slice(0, sp) : rawBody).toLowerCase()
    const restArgs = sp >= 0 ? rawBody.slice(sp + 1).trim() : ''

    // /btw <question>: non-blocking read-only side-question (works even while the main agent is busy!)
    if (cmdWord === '/btw') {
      text.value = ''
      void runBtw(restArgs)
      return
    }
    // Instant local UI actions
    if (cmdWord === '/compact' || cmdWord === '/handoff') {
      text.value = ''
      if (thread.value && !thread.value.running && thread.value.turns > 0) void compactThread(thread.value, restArgs)
      else toast('Send at least one message first to compact context.', 'info')
      return
    }
    if (cmdWord === '/memory') {
      text.value = ''
      go('memory')
      return
    }
    if (cmdWord === '/clear') {
      text.value = ''
      newThread(project.value?.id || '')
      return
    }
    // /craft edit | /impeccable edit | /design edit -> project-scoped Style System right panel tab
    if ((cmdWord === '/craft' || cmdWord === '/impeccable' || cmdWord === '/design') && restArgs.toLowerCase() === 'edit') {
      text.value = ''
      openStyleSystemPanel()
      return
    }
    // /craft learn (with no extra prompt) -> instant Rust codebase Style System scan + open Studio
    if (
      (cmdWord === '/craft' || cmdWord === '/impeccable' || cmdWord === '/design') &&
      (restArgs.toLowerCase() === 'learn' || restArgs.toLowerCase() === 'scan')
    ) {
      text.value = ''
      void runCraftLearnInstant()
      return
    }
    // /schedule <cadence> <prompt> (or /loop) -> instant native scheduler registration when concrete cadence + prompt are given
    if ((cmdWord === '/schedule' || cmdWord === '/loop') && restArgs) {
      try {
        const sr = await api.post('slash/schedule', {
          args: restArgs,
          project_id: project.value?.id || '',
          seat: seatId.value,
        })
        if (sr.parsed && sr.automation) {
          text.value = ''
          toast(`Scheduled "${sr.automation.name}" (${sr.cadence})`, 'success', {
            duration: 3800,
            action: {
              label: 'Automations',
              run: () => openSettings('automations'),
            },
          })
          return
        }
      } catch (e: any) {
        toast(e?.message || 'Could not create schedule', 'error')
        return
      }
    }
  }

  const body = composeOutgoingText(rawBody, clips)
  // When Gemini 4 Live or OpenAI Realtime is active in this thread, typed text goes straight into the live audio session.
  if (!atts.length && (live.activeMode === 'gemini' || live.activeMode === 'openai') && voiceState.liveActive) {
    const sent = await sendTypedToNativeLive(body)
    if (sent) {
      text.value = ''
      codeClips.value = []
      route.value = null
      atBottom.value = true
      return
    }
  }
  // Fork current thread and immediately send this draft in the new forked thread (Ctrl+Alt+Enter / menu click).
  if (runAction === 'fork' && state.threadId && canForkSend.value) {
    sending.value = true
    try {
      const fr = await api.post(`threads/${state.threadId}/fork`, { include_turn: true })
      if (!fr?.thread?.id) throw new Error('Could not fork thread')
      const fid: string = fr.thread.id
      patchThread(fr.thread)
      await loadThreads()
      selectThread(fid)
      await nextTick()
      await api.post(`threads/${fid}/send`, { text: body, attachments: atts })
      text.value = ''
      composerExpanded.value = false
      attachments.value = []
      codeClips.value = []
      route.value = null
      atBottom.value = true
      if (thread.value) thread.value.running = true
      toast('Sent in a forked thread', 'success', { duration: 2200 })
    } catch (e: any) {
      if (!text.value) text.value = rawBody
      if (!attachments.value.length && atts.length) attachments.value = atts
      if (!codeClips.value.length && clips.length) codeClips.value = clips
      toast(e?.message || 'Could not fork and send', 'error')
    } finally {
      sending.value = false
    }
    return
  }
  // If this thread is already running, steer immediately (Enter / Steer) or queue (Alt+Enter / Queue).
  if (running.value && state.threadId) {
    if (runAction === 'queue') {
      queueing.value = true
      try {
        const r = await api.post(`threads/${state.threadId}/queue`, { text: body, attachments: atts })
        if (Array.isArray(r.items)) queued.value = r.items
        text.value = ''
        composerExpanded.value = false
        attachments.value = []
        codeClips.value = []
        toast('Follow-up queued — will send when the current turn finishes', 'success', { duration: 2200 })
      } catch (e: any) {
        toast(e.message, 'error')
      } finally {
        queueing.value = false
      }
      return
    }
    steering.value = true
    try {
      const r = await api.post(`threads/${state.threadId}/steer`, { text: body, attachments: atts })
      if (Array.isArray(r.items)) queued.value = r.items
      text.value = ''
      composerExpanded.value = false
      attachments.value = []
      codeClips.value = []
      atBottom.value = true
      if (r.mode === 'live') {
        toast('Steered live — agent received your update mid-turn', 'success', { duration: 2200 })
      } else if (r.mode === 'redirect') {
        toast('Steered — redirecting the agent now', 'success', { duration: 2200 })
      }
    } catch (e: any) {
      toast(e.message || 'Could not steer turn', 'error')
    } finally {
      steering.value = false
    }
    return
  }
  if (running.value) return
  sending.value = true
  try {
    let id = state.threadId
    if (!id) {
      const t: Thread = await api.post('threads', { project_id: project.value?.id || '', seat: seatId.value, model: draft.model, effort: draft.effort, mode: draft.mode })
      localStorage.removeItem(draftKey.value)
      patchThread(t)
      selectThread(t.id)
      id = t.id
      await nextTick()
    }
    await api.post(`threads/${id}/send`, { text: body, attachments: atts })
    text.value = ''
    composerExpanded.value = false
    attachments.value = []
    codeClips.value = []
    route.value = null
    atBottom.value = true
    if (thread.value) thread.value.running = true
  } catch (e: any) {
    if (!text.value) text.value = rawBody
    if (!attachments.value.length && atts.length) attachments.value = atts
    if (!codeClips.value.length && clips.length) codeClips.value = clips
    toast(e.message, 'error')
  } finally {
    sending.value = false
  }
}
function lastUserText(): string {
  for (let i = items.value.length - 1; i >= 0; i--) if (items.value[i].kind === 'user') return items.value[i].text || ''
  return ''
}
function onKey(e: KeyboardEvent) {
  if (slashOpen.value) {
    const list = slashFiltered.value
    if (e.key === 'ArrowDown') {
      e.preventDefault()
      slashIndex.value = (slashIndex.value + 1) % list.length
      return
    }
    if (e.key === 'ArrowUp') {
      e.preventDefault()
      slashIndex.value = (slashIndex.value - 1 + list.length) % list.length
      return
    }
    if (e.key === 'Escape') {
      e.preventDefault()
      slashDismissed.value = true
      return
    }
    if (e.key === 'Tab') {
      e.preventDefault()
      const chosen = list[slashIndex.value] || list[0]
      if (chosen) applySlashCommand(chosen)
      return
    }
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      const chosen = list[slashIndex.value] || list[0]
      const raw = text.value.trim().toLowerCase()
      // If user typed an exact command (like `/babysit` or `/craft learn`), let Enter submit/run it directly;
      // otherwise complete the highlighted prefix first!
      if (chosen && chosen.name.toLowerCase() !== raw && !chosen.aliases.some((a) => a.toLowerCase() === raw)) {
        e.preventDefault()
        applySlashCommand(chosen)
        return
      }
    }
  }
  if (!slashOpen.value && ghostSuffix.value) {
    if (e.key === 'Tab' && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault()
      acceptPrediction()
      return
    }
    if (e.key === 'ArrowRight' && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey) {
      const el = input.value
      if (el && el.selectionStart === el.value.length && el.selectionEnd === el.value.length) {
        e.preventDefault()
        acceptPrediction()
        return
      }
    }
    if (e.key === 'Escape' && !running.value) {
      e.preventDefault()
      dismissPrediction(true)
      return
    }
  }
  if (e.key === 'Enter' && !e.shiftKey) {
    // IME-safe check (covers Chromium isComposing + Safari WebKit keyCode 229 ordering)
    if (e.isComposing || e.keyCode === 229) return
    const modPressed = isMac ? e.metaKey : e.ctrlKey
    if (modPressed && e.altKey && canForkSend.value) {
      e.preventDefault()
      void send('fork')
      return
    }
    if (running.value && (e.altKey || modPressed)) {
      e.preventDefault()
      void send('queue')
      return
    }
    if (!e.altKey && !e.ctrlKey && !e.metaKey) {
      e.preventDefault()
      void send('steer')
    }
  } else if (e.key === 'ArrowUp' && !text.value) {
    const last = lastUserText()
    if (last) {
      e.preventDefault()
      text.value = last
    }
  } else if (e.key === 'Escape' && running.value) {
    e.preventDefault()
    stop()
  }
}
async function stop() {
  if (!thread.value || stopping.value) return
  stopping.value = true
  try {
    await api.post(`threads/${thread.value.id}/cancel`)
  } catch (e: any) {
    stopping.value = false
    toast(e.message, 'error')
  }
}
const autoCompactOn = computed(() => setting('budget.auto_compact', 'true') !== 'false')

// Seamless in-place context compaction (like Claude Code / Codex `/compact` — zero modals, stays in thread).
async function compactThread(t: Thread | null = thread.value, focus = '') {
  if (!t || t.running || t.turns === 0) return
  if (t.id !== state.threadId) {
    selectThread(t.id)
    await nextTick()
  }
  try {
    await api.post(`threads/${t.id}/compact`, focus ? { focus } : {})
    if (thread.value?.id === t.id) thread.value.running = true
    atBottom.value = true
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

async function forkThreadNow(t: Thread | null = thread.value) {
  if (!t || t.running || t.turns === 0) return
  try {
    const r = await api.post(`threads/${t.id}/fork`, { seq: Number.MAX_SAFE_INTEGER, include_turn: true })
    await loadThreads()
    if (r?.thread?.id) selectThread(r.thread.id)
    toast('Forked into a fresh thread', 'success', { duration: 1800 })
  } catch (e: any) {
    toast(e.message, 'error')
  }
}

function compactMenu(e: MouseEvent) {
  const t = thread.value
  if (!t) return
  openMenu(e.currentTarget as HTMLElement, [
    {
      label: 'Compact context now',
      icon: 'collapse',
      hint: '/compact',
      disabled: t.running || t.turns === 0,
      run: () => void compactThread(t),
    },
    {
      label: `Auto-compact at threshold${autoCompactOn.value ? '  ✓' : ''}`,
      icon: 'sparkles',
      run: async () => {
        const next = !autoCompactOn.value
        await saveSettings({ 'budget.auto_compact': next })
        toast(next ? 'Auto-compact enabled' : 'Auto-compact paused', 'success', { duration: 1800 })
      },
    },
    { sep: true },
    {
      label: 'Fork into a new thread',
      icon: 'fork',
      disabled: t.running || t.turns === 0,
      run: () => void forkThreadNow(t),
    },
  ])
}

const compactHot = computed(() => overBudget.value || staleness.value?.level === 'stale')
const compactTip = computed(() => {
  const t = thread.value
  const base = 'Compact context in place (/compact) — summarizes history and resets tokens without leaving this chat.'
  if (staleness.value && staleness.value.level !== 'fresh' && staleness.value.reasons.length) {
    return `${staleness.value.reasons[0]}\n${base}`
  }
  return t ? `${base} (${tokens(t.ctx_tokens)} active)` : base
})
function newThread(projId = '') {
  startNewChat(projId)
  focusComposer()
}
function newThreadInProject(p: Project) {
  collapsedProjects[p.id] = false
  saveCollapsed()
  startNewChat(p.id)
  focusComposer()
}
function useStarter(prompt: string) {
  text.value = prompt
  focusComposer()
}
const repoStarters = [
  { label: 'Map this repo', prompt: 'Give me a short map of this repo: the main modules, the entry points, and how to build and test it. Read as little as you need.' },
  { label: 'Review my changes', prompt: 'Review my uncommitted changes. List real risks first, then smaller notes. Do not edit anything.' },
  { label: 'Fix the failing tests', prompt: 'Run the test suite, find what fails, and make the smallest change that fixes it.' },
]
const generalStarters = [
  { label: 'Brainstorm & plan', prompt: 'Help me think through a new project idea and outline the simplest architecture to get a first version working.' },
  { label: 'Explain clearly', prompt: 'Break down a tricky concept or bug step by step with concrete examples.' },
  { label: 'Draft a spec or doc', prompt: 'Help me write a crisp, structured plan or technical spec from a rough set of notes.' },
]
const activeStarters = computed(() => (project.value ? repoStarters : generalStarters))
const isBlankCanvas = computed(() => !loadingThread.value && (!thread.value || (!items.value.length && !running.value)))

async function assignWorkspace(targetProjectId: string, targetThread: Thread | null = thread.value) {
  if (targetThread) {
    if (targetThread.project_id === targetProjectId) return
    if (targetThread.running) {
      toast('Stop the active turn before changing workspace.', 'info')
      return
    }
    try {
      const updated: Thread = await api.patch(`threads/${targetThread.id}`, { project_id: targetProjectId })
      patchThread(updated)
      if (thread.value?.id === updated.id) {
        thread.value = updated
        state.projectId = updated.project_id || ''
        localStorage.setItem('ks.project', state.projectId)
      }
      const pName = targetProjectId ? projectById(targetProjectId)?.name || 'workspace' : 'No workspace'
      toast(`Workspace set to ${pName}`, 'success', { duration: 1800 })
    } catch (e: any) {
      toast(e?.message || 'Could not change workspace', 'error')
    }
    return
  }
  // Blank new chat: assign workspace right in place without clearing the typed draft!
  state.projectId = targetProjectId
  localStorage.setItem('ks.project', targetProjectId)
  focusComposer()
}

function workspacePickerMenu(e: MouseEvent, targetThread: Thread | null = thread.value) {
  const curId = targetThread ? targetThread.project_id : state.projectId
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Workspace for this chat' },
    {
      label: 'No workspace (general chat)',
      icon: 'chats',
      hint: 'Runs without tying to a folder',
      checked: !curId,
      run: () => void assignWorkspace('', targetThread),
    },
    ...(state.projects.length ? [{ sep: true } as MenuItem, { heading: 'Workspaces' } as MenuItem] : []),
    ...state.projects.map(
      (p): MenuItem => ({
        label: p.name,
        icon: p.pinned ? 'pin' : 'folder',
        hint: p.path.length > 34 ? '…' + p.path.slice(-32) : p.path,
        checked: curId === p.id,
        run: () => void assignWorkspace(p.id, targetThread),
      }),
    ),
    { sep: true },
    { label: 'New project…', icon: 'plus', run: () => openProjectPicker('create') },
    { label: 'Add existing folder…', icon: 'folder-plus', run: () => openProjectPicker('open') },
  ])
}

const overBudget = computed(() => {
  const t = thread.value
  if (!t) return false
  const window = t.ctx_window || 200_000
  const soft = Math.min(Number(setting('budget.ctx', '120000')), window * 0.6)
  return t.ctx_tokens > soft || t.turns > Number(setting('budget.turns', '40'))
})

// Live git + context staleness check (branch switch, touched-file drift, idle + commits, or high budget).
interface ThreadStaleness {
  level: 'fresh' | 'warn' | 'stale'
  reasons: string[]
  recommend_handoff: boolean
  branch_changed: boolean
  current_branch: string
  thread_branch: string
  commits_behind: number
  drifted_files: string[]
  hours_idle: number
  ctx_ratio: number
}
const staleness = ref<ThreadStaleness | null>(null)
async function refreshStaleness() {
  const id = state.threadId
  if (!id || !thread.value || thread.value.turns === 0) {
    staleness.value = null
    return
  }
  try {
    const r: ThreadStaleness = await api.get(`threads/${id}/staleness`)
    if (state.threadId === id) staleness.value = r
  } catch {
    staleness.value = null
  }
}
watch(() => [state.threadId, thread.value?.turns, running.value], () => {
  if (!running.value) void refreshStaleness()
}, { immediate: true })

// ---------------------------------------------------------------- sidebar (workspaces, pinned, resize)
const sideOpen = computed(() => panels.wsSide)
const toggleSide = toggleWsSide
const DEFAULT_SIDE_W = 268
const sideW = ref(Math.min(520, Math.max(200, Number(localStorage.getItem('ks.ws.w')) || DEFAULT_SIDE_W)))
const sideDragging = ref(false)
function setSideWidth(px: number) {
  sideW.value = Math.round(Math.min(520, Math.max(200, px)))
  localStorage.setItem('ks.ws.w', String(sideW.value))
}
function startSideResize(e: PointerEvent) {
  const startX = e.clientX
  const startW = sideW.value
  sideDragging.value = true
  panels.browserDragging = true
  const move = (ev: PointerEvent) => {
    setSideWidth(startW + (ev.clientX - startX))
  }
  const up = () => {
    sideDragging.value = false
    panels.browserDragging = false
    window.removeEventListener('pointermove', move)
    window.removeEventListener('pointerup', up)
    window.dispatchEvent(new Event('resize'))
  }
  window.addEventListener('pointermove', move)
  window.addEventListener('pointerup', up)
}
function sideResizeKey(e: KeyboardEvent) {
  if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return
  e.preventDefault()
  setSideWidth(sideW.value + (e.key === 'ArrowRight' ? 24 : -24))
}
function resetSideWidth() {
  setSideWidth(DEFAULT_SIDE_W)
}
const filter = ref('')
const renaming = ref('')
const renameText = ref('')
const pinnedOpen = ref(localStorage.getItem('ks.side.pinnedClosed') !== '1')
const collapsedProjects = reactive<Record<string, boolean>>(JSON.parse(localStorage.getItem('ks.side.collapsed') || '{}'))
const showMoreProjects = reactive<Record<string, boolean>>({})

function togglePinnedSection() {
  pinnedOpen.value = !pinnedOpen.value
  localStorage.setItem('ks.side.pinnedClosed', pinnedOpen.value ? '0' : '1')
}
function saveCollapsed() {
  localStorage.setItem('ks.side.collapsed', JSON.stringify(collapsedProjects))
}
function toggleProjectExpand(id: string) {
  collapsedProjects[id] = !collapsedProjects[id]
  saveCollapsed()
}
function isProjectExpanded(id: string): boolean {
  if (filter.value.trim()) return true
  return !collapsedProjects[id]
}

const filterQuery = computed(() => filter.value.trim().toLowerCase())
const matchesThread = (t: Thread) => {
  const q = filterQuery.value
  if (!q) return true
  const pName = t.project_id ? projectById(t.project_id)?.name || '' : 'general'
  return (t.title || 'new chat').toLowerCase().includes(q) || pName.toLowerCase().includes(q)
}

const pinnedProjects = computed(() => {
  const q = filterQuery.value
  return state.projects.filter((p) => p.pinned && (!q || p.name.toLowerCase().includes(q)))
})
const pinnedThreads = computed(() => state.threads.filter((t) => t.pinned && matchesThread(t)))
const unassignedThreads = computed(() =>
  state.threads
    .filter((t) => !t.project_id && (!t.pinned || !!filterQuery.value) && matchesThread(t))
    .sort((a, b) => b.updated_at - a.updated_at),
)

const projectGroups = computed(() => {
  const q = filterQuery.value
  return state.projects
    .map((p) => {
      const pMatches = !q || p.name.toLowerCase().includes(q)
      const allForProj = state.threads
        .filter((t) => t.project_id === p.id)
        .sort((a, b) => b.updated_at - a.updated_at)
      const matchedThreads = q && !pMatches ? allForProj.filter((t) => (t.title || 'new chat').toLowerCase().includes(q)) : allForProj
      const hasRunning = allForProj.some((t) => t.running)
      return { project: p, threads: matchedThreads, total: allForProj.length, hasRunning, visible: pMatches || matchedThreads.length > 0 }
    })
    .filter((g) => g.visible)
})

function visibleThreadsFor(group: { project: Project; threads: Thread[] }): Thread[] {
  if (filterQuery.value || showMoreProjects[group.project.id]) return group.threads
  return group.threads.slice(0, 5)
}

async function togglePinProject(p: Project) {
  try {
    const updated = await pinProject(p.id, !p.pinned)
    toast(updated.pinned ? `Pinned ${p.name}` : `Unpinned ${p.name}`, 'info', { duration: 1500 })
  } catch (e: any) {
    toast(e?.message || 'Could not update pin', 'error')
  }
}

function focusProjectFromPinned(p: Project) {
  collapsedProjects[p.id] = false
  saveCollapsed()
  void selectProject(p.id)
}

function startRename(t: Thread | null | undefined) {
  if (!t) return
  if (!sideOpen.value) toggleSide()
  renaming.value = t.id
  renameText.value = t.title
  nextTick(() => {
    const el = document.querySelector<HTMLInputElement>('.ws .rename')
    el?.focus()
    el?.select()
  })
}
async function commitRename(t: Thread) {
  if (renaming.value !== t.id) return
  renaming.value = ''
  const title = renameText.value.trim()
  if (!title || title === t.title) return
  try {
    const u = await api.patch(`threads/${t.id}`, { title })
    patchThread(u)
    if (thread.value?.id === t.id) thread.value = u
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
async function togglePin(t: Thread) {
  try {
    const u = await api.patch(`threads/${t.id}`, { pinned: !t.pinned })
    patchThread(u)
    if (thread.value?.id === t.id) thread.value = u
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
// Delete is instant and undoable: the row leaves now, the engine is told when Undo expires.
function removeThread(t: Thread) {
  const wasOpen = state.threadId === t.id
  hiddenThreads.add(t.id)
  state.threads = state.threads.filter((x) => x.id !== t.id)
  if (wasOpen) selectThread('')
  undoable(
    `Deleted "${(t.title || 'New chat').slice(0, 48)}"`,
    async () => {
      await api.del(`threads/${t.id}`)
      hiddenThreads.delete(t.id)
      localStorage.removeItem('ks.draft.' + t.id)
    },
    () => {
      hiddenThreads.delete(t.id)
      loadThreads().then(() => wasOpen && !state.threadId && selectThread(t.id))
    },
  )
}
function threadMenu(e: MouseEvent | HTMLElement, t: Thread) {
  openMenu(e, [
    t.id !== state.threadId && { label: 'Open', icon: 'chat', run: () => selectThread(t.id) },
    { label: 'Rename', icon: 'edit', kbd: 'F2', run: () => startRename(t) },
    { label: t.pinned ? 'Unpin chat' : 'Pin chat', icon: t.pinned ? 'unpin' : 'pin', run: () => togglePin(t) },
    {
      label: 'Assign workspace…',
      icon: 'folder',
      disabled: t.running,
      run: () => {
        const anchor = e instanceof HTMLElement ? e : (e.currentTarget as HTMLElement)
        workspacePickerMenu({ currentTarget: anchor } as unknown as MouseEvent, t)
      },
    },
    { label: 'Compact context', icon: 'collapse', disabled: t.turns === 0 || t.running, run: () => compactThread(t) },
    { label: 'Fork to new thread', icon: 'fork', disabled: t.turns === 0 || t.running, run: () => forkThreadNow(t) },
    { sep: true },
    { label: 'Copy title', icon: 'copy', run: () => copyText(t.title || 'New chat') },
    t.cli_session ? { label: 'Copy CLI session id', icon: 'terminal', run: () => copyText(t.cli_session, 'Session id copied') } : null,
    { sep: true },
    { label: 'Delete chat', icon: 'trash', danger: true, run: () => removeThread(t) },
  ])
}

function projectRowMenu(e: MouseEvent | HTMLElement, p: Project) {
  openMenu(e, [
    { label: 'New chat in ' + p.name, icon: 'new-thread', run: () => newThreadInProject(p) },
    {
      label: 'New worktree chat…',
      icon: 'branch',
      run: () => {
        state.projectId = p.id
        openWorktreeDialog()
      },
    },
    { label: p.pinned ? 'Unpin workspace' : 'Pin workspace', icon: p.pinned ? 'unpin' : 'pin', run: () => void togglePinProject(p) },
    { sep: true },
    { label: 'Show in file explorer', icon: 'reveal', run: () => reveal(p.id) },
    { label: 'Copy path', icon: 'copy', run: () => copyText(p.path, 'Path copied') },
    {
      label: 'Run repo diet',
      icon: 'sieve',
      run: () => {
        state.projectId = p.id
        go('diet')
      },
    },
    { sep: true },
    { label: 'Remove from Keystone', icon: 'trash', danger: true, run: () => void removeProject(p) },
  ])
}

async function removeProject(p: Project | null = project.value) {
  if (!p) return
  const n = state.threads.filter((t) => t.project_id === p.id).length
  const ok = await confirm({
    title: `Remove ${p.name} from Keystone?`,
    body: `${n === 0 ? 'It has no chats here.' : n === 1 ? 'Its 1 chat is deleted from Keystone.' : `Its ${n} chats are deleted from Keystone.`} The folder and its files are not touched.`,
    confirmLabel: 'Remove workspace',
    danger: true,
  })
  if (!ok) return
  try {
    await api.del(`projects/${p.id}`)
  } catch (e: any) {
    toast(e.message, 'error')
    return
  }
  state.projects = state.projects.filter((x) => x.id !== p.id)
  state.threads = state.threads.filter((t) => t.project_id !== p.id)
  if (state.projectId === p.id) {
    state.projectId = ''
    state.threadId = ''
  }
  toast(`Removed ${p.name}`, 'success')
}

function mention(path: string) {
  text.value = (text.value ? text.value.replace(/\s*$/, ' ') : '') + '`' + path + '` '
  focusComposer()
}

// ---------------------------------------------------------------- message actions
async function saveNote(body: string) {
  if (!body.trim()) return
  const title = (thread.value?.title || 'Note').slice(0, 80)
  try {
    await api.post('memories', { scope: project.value?.id || 'global', kind: 'note', title, body, tags: 'from-thread' })
    toast(project.value ? 'Saved to project memory' : 'Saved to global memory', 'success', { action: { label: 'Open Memory', run: () => go('memory') } })
  } catch (e: any) {
    toast(e.message, 'error')
  }
}
function pickedIn(e: MouseEvent): string {
  const sel = window.getSelection()
  const s = sel?.toString() || ''
  if (!s.trim() || !sel?.anchorNode) return ''
  return (e.currentTarget as HTMLElement).contains(sel.anchorNode) ? s : ''
}
function userMenu(e: MouseEvent, it: Item) {
  const picked = pickedIn(e)
  openMenu(e, [
    picked ? { label: 'Copy selection', icon: 'copy', kbd: kbd('mod+c'), run: () => copyText(picked) } : null,
    { label: 'Copy message', icon: 'copy', run: () => copyText(it.text) },
    { label: 'Edit & fork from here', icon: 'fork', run: () => forkFrom(it.seq, false) },
    { label: 'Fork thread after this turn', icon: 'branch', run: () => forkFrom(it.seq, true) },
    { label: 'Reuse text in composer', icon: 'edit', run: () => useStarter(it.text) },
  ])
}
function asstMenu(e: MouseEvent, it: Item) {
  const picked = pickedIn(e)
  const msgKey = String(it.id || it.seq)
  const reading = voiceState.speaking && voiceState.speakingId === msgKey
  openMenu(e, [
    picked ? { label: 'Copy selection', icon: 'copy', kbd: kbd('mod+c'), run: () => copyText(picked) } : null,
    picked ? { label: 'Save selection to memory', icon: 'save', run: () => saveNote(picked) } : null,
    picked ? { sep: true } : null,
    { label: reading ? 'Stop reading aloud' : 'Read reply aloud', icon: reading ? 'volume-x' : 'volume', disabled: !!it.streaming, run: () => toggleReadAloud(it) },
    { label: 'Copy reply as Markdown', icon: 'copy', run: () => copyText(it.text) },
    { label: 'Save reply to memory', icon: 'save', disabled: !!it.streaming, run: () => saveNote(it.text) },
    { label: 'Quote in message', icon: 'enter', run: () => useStarter('> ' + (picked || it.text).trim().split('\n').join('\n> ') + '\n\n') },
  ])
}
function toolMenu(e: MouseEvent, t: Item, group: Item[], workGroup?: WorkGroup) {
  const allOpen = group.every((x) => x.open)
  openMenu(e, [
    { label: t.open ? 'Collapse output' : 'Expand output', icon: 'chevron', run: () => (t.open = !t.open) },
    group.length > 1 ? { label: allOpen ? 'Collapse all outputs in group' : 'Expand all outputs in group', icon: 'down', run: () => group.forEach((x) => (x.open = !allOpen)) } : null,
    workGroup ? { label: 'Minimize this activity group', icon: 'collapse', run: () => (groupOpenOverrides[workGroup.key] = false) } : null,
    { label: 'Minimize all activity in thread', icon: 'collapse', run: () => collapseAllActivity() },
    { sep: true },
    { label: 'Copy summary', icon: 'copy', disabled: !t.summary, run: () => copyText(t.summary) },
    { label: 'Copy input', icon: 'copy', disabled: !t.input, run: () => copyText(t.input) },
    { label: 'Copy output', icon: 'copy', disabled: !t.output, run: () => copyText(t.output) },
  ])
}
function turnMenu(e: MouseEvent, it: Item) {
  const line = [shortModel(it.model), `${it.requests} requests`, `${tokens(it.usage.cache_read)} cached`, `${tokens(it.usage.input + it.usage.cache_write)} new in`, `${tokens(it.usage.output)} out`, it.cost_usd !== undefined ? money(it.cost_usd) : '', duration(it.duration_ms)]
    .filter(Boolean)
    .join(', ')
  openMenu(e, [
    { label: 'Copy turn stats', icon: 'copy', run: () => copyText(line) },
    { label: 'Open Spend audit', icon: 'bars', run: () => go('audit') },
  ])
}
function toolTotal(tools: Item[]) {
  return tools.reduce((a, t) => a + (t.output_tokens || 0), 0)
}

// ---------------------------------------------------------------- in-thread voice dictation & Live Voice
let dictation: DictationSession | null = null
const voiceBars = computed(() => {
  const lvl = voiceState.micLevel
  const weights = [0.45, 0.8, 1.0, 0.78, 0.5]
  return weights.map((w, i) => Math.max(18, Math.min(100, Math.round((lvl * w + (voiceState.dictating ? 0.08 * ((i + 1) % 3) : 0)) * 100))))
})
const liveBars = computed(() => {
  const speaking = live.phase === 'speaking'
  const energy = speaking ? voiceState.outputLevel : live.muted ? 0 : voiceState.micLevel
  const profile = [0.35, 0.65, 0.9, 1.0, 0.9, 0.65, 0.35]
  return profile.map((p, idx) => {
    const base = voiceState.liveActive && !live.muted ? 16 : 12
    const ripple = live.phase === 'connecting' || live.phase === 'thinking' ? 16 + ((idx * 19) % 24) : 0
    return Math.max(base, Math.min(100, Math.round(base + energy * p * 84 + ripple * 0.45)))
  })
})
const liveElapsedText = computed(() => {
  const s = live.elapsedSecs
  return `${String(Math.floor(s / 60)).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}`
})
const liveStatusText = computed(() => {
  switch (live.phase) {
    case 'connecting':
      return 'Connecting live audio…'
    case 'listening':
      return live.activeMode === 'seat' ? `Listening for ${seat.value?.name || 'agent'} — pause to send` : 'Listening — speak naturally'
    case 'thinking':
      return live.activeMode === 'seat' ? `${seat.value?.name || 'Agent'} is working…` : 'Thinking & checking project…'
    case 'speaking':
      return 'Speaking…'
    case 'muted':
      return 'Microphone muted'
    case 'error':
      return 'Voice connection error'
    default:
      return live.pausedForIdle ? 'Paused after inactivity' : 'Live Voice'
  }
})
const liveModeLabel = computed(() => {
  if (live.activeMode === 'gemini') return 'Gemini 4 Live'
  if (live.activeMode === 'openai') return 'OpenAI Realtime'
  if (live.activeMode === 'seat') return `${seat.value?.name || 'Seat'} · Live`
  return 'Live'
})

function toggleReadAloud(it: Item) {
  const key = String(it.id || it.seq)
  if (voiceState.speaking && voiceState.speakingId === key) {
    stopSpeaking()
    return
  }
  void speakText(it.text || '', { id: key })
}

function lastAssistantText(): { id: string; text: string } | null {
  for (let i = items.value.length - 1; i >= 0; i--) {
    const it = items.value[i]
    if (it.kind === 'user') break
    if (it.kind === 'text' && it.text?.trim()) {
      return { id: String(it.id || it.seq), text: it.text }
    }
  }
  return null
}

function startDictation() {
  if (voiceState.liveActive) {
    toast('End or mute Live Voice before single-shot dictation.', 'info')
    return
  }
  stopSpeaking()
  dictation?.cancel()
  const baseText = text.value
  const d = new DictationSession({
    autoStopOnSilence: false,
    onInterim: () => {},
    onError: (msg) => toast(msg, 'error'),
    onFinal: async (spoken, engine) => {
      const clean = spoken.trim()
      if (!clean) return
      text.value = baseText ? `${baseText.replace(/\s*$/, ' ')}${clean}` : clean
      focusComposer()
      if (voiceAutoSendEnabled() && !running.value && seat.value) {
        await nextTick()
        await send()
      } else if (engine && engine !== 'browser') {
        toast(`Transcribed with ${engine.replace('_', ' ')}`, 'info', { duration: 1800 })
      }
    },
  })
  dictation = d
  void d.start()
}

function toggleDictation() {
  if (voiceState.dictating) {
    void dictation?.stop()
  } else if (!voiceState.transcribing) {
    startDictation()
  }
}

function cancelDictation() {
  dictation?.cancel()
  dictation = null
}

const localVoiceOffer = ref(false)
const skippedLocalOffer = ref(false)
const localInstall = computed(() => voiceState.status?.local_pack?.install || null)
const localPackReady = computed(() => !!voiceState.status?.local_pack?.ready)

async function enableLocalVoiceAndStart(voiceId = '', autoStartSeat = true) {
  localVoiceOffer.value = false
  try {
    const ok = await installLocalVoicePack(voiceId)
    if (!ok) {
      toast(localInstall.value?.error || 'Could not install local neural voice.', 'error')
      return
    }
    const label = localVoiceLabel(voiceId)
    toast(voiceId ? `Local neural voice ready (${label})` : 'Local neural voice ready (Piper + Whisper)', 'success')
    if (autoStartSeat && !voiceState.liveActive) {
      await beginLive('seat', true)
    } else if (voiceState.liveActive && live.activeMode === 'seat') {
      live.voice = `${label} · local`
    }
  } catch (e: any) {
    toast(e?.message || 'Could not start local voice install.', 'error')
  }
}

async function beginLive(chosenMode: LiveMode, forceStart = false) {
  if (voiceState.dictating) cancelDictation()
  if (chosenMode === 'seat' && !forceStart && !skippedLocalOffer.value && !voiceState.installing) {
    const st = voiceState.status || (await refreshVoiceStatus())
    if (!hasNeuralTtsReady(st)) {
      localVoiceOffer.value = true
      return
    }
  }
  localVoiceOffer.value = false
  localStorage.setItem('ks.voice.liveMode', chosenMode)
  await startLiveSession({
    mode: chosenMode,
    target: { seat: seatId.value, model: model.value, mode: mode.value },
    agentRunning: running.value,
    onSeatSend: async (spoken) => {
      text.value = spoken
      await nextTick()
      await send()
    },
  })
}

function toggleQuickLive() {
  if (voiceState.liveActive || live.phase === 'connecting') {
    stopLiveSession()
    return
  }
  const last = localStorage.getItem('ks.voice.liveMode') as LiveMode | null
  if (last === 'seat' || last === 'gemini' || last === 'openai') {
    void beginLive(last)
    return
  }
  // Default to the user's selected seat loop if no preference saved, or Gemini 4 Live if preferred in settings.
  const pref = setting('voice.live_provider', 'auto')
  if (pref === 'gemini' && voiceState.status?.gemini.configured) void beginLive('gemini')
  else if (pref === 'openai' && voiceState.status?.openai.configured) void beginLive('openai')
  else void beginLive('seat')
}

async function switchLiveSeat(id: string) {
  const chosen = seatById(id)
  if (!chosen) return
  if (id !== seatId.value) {
    await setSeat(id)
    if (seatId.value !== id) return
  }
  if (voiceState.liveActive && live.activeMode === 'seat') {
    toast(`Switched live voice to ${chosen.name}`, 'success', { duration: 1800 })
  } else {
    await beginLive('seat')
  }
}

function liveMenu(e: MouseEvent) {
  void refreshVoiceStatus()
  const gemReady = !!voiceState.status?.gemini.configured
  const oaiReady = !!voiceState.status?.openai.configured
  const seats = usableSeats.value
  openMenu(e.currentTarget as HTMLElement, [
    { heading: 'Local seats (this machine)' },
    ...(seats.length
      ? seats.map((s): MenuItem => {
          const isCur = s.id === seatId.value
          const hint = isCur
            ? `${modelLabel.value}${s.kind === 'agent' ? ' · ' + MODE_LABEL[mode.value] : ''}${localPackReady.value ? ' · offline neural' : ''}`
            : s.kind === 'chat'
              ? 'Local chat model'
              : localPackReady.value
                ? 'Local CLI · offline neural'
                : 'Local CLI'
          return {
            label: `Talk to ${s.name}`,
            icon: 'headphones',
            hint,
            checked: live.activeMode === 'seat' && voiceState.liveActive && isCur,
            disabled: running.value && !isCur,
            run: () => void switchLiveSeat(s.id),
          }
        })
      : [{ label: 'No local seats installed', disabled: true, run: () => {} } as MenuItem]),
    { sep: true },
    { heading: 'Realtime audio APIs' },
    {
      label: 'Gemini 4 Live',
      icon: 'audio-lines',
      hint: gemReady ? 'Full-duplex · Ready' : 'Needs Gemini key',
      checked: live.activeMode === 'gemini' && voiceState.liveActive,
      run: () => void beginLive('gemini'),
    },
    {
      label: 'OpenAI Realtime',
      icon: 'radio',
      hint: oaiReady ? 'Full-duplex · Ready' : 'Needs OpenAI key',
      checked: live.activeMode === 'openai' && voiceState.liveActive,
      run: () => void beginLive('openai'),
    },
    ...(!localPackReady.value
      ? [
          { sep: true } as MenuItem,
          voiceState.installing
            ? ({
                label: 'Installing local neural voice…',
                icon: 'download',
                hint: `${localInstall.value?.percent || 0}%`,
                disabled: true,
                run: () => {},
              } as MenuItem)
            : ({
                label: 'Enable local neural voice',
                icon: 'download',
                hint: '1 click · offline (~225 MB)',
                run: () => void enableLocalVoiceAndStart('', true),
              } as MenuItem),
        ]
      : []),
    ...(voiceState.liveActive
      ? [
          { sep: true } as MenuItem,
          { label: live.muted ? 'Unmute microphone' : 'Mute microphone', icon: live.muted ? 'mic' : 'mic-off', run: toggleLiveMute } as MenuItem,
          { label: 'End live voice', icon: 'phone-off', danger: true, run: () => stopLiveSession() } as MenuItem,
        ]
      : []),
    { sep: true },
    { label: 'Voice & audio settings', icon: 'audio-lines', run: () => openSettings('voice') },
  ])
}

function liveVoicePickerMenu(e: MouseEvent) {
  const ttsPref = setting('voice.tts_engine', 'auto')
  const effTts = ttsPref === 'auto' ? voiceState.status?.recommended_tts_provider || 'browser' : ttsPref
  const useLocal = live.activeMode === 'seat' && effTts !== 'gemini' && effTts !== 'openai'

  if (useLocal) {
    const locals = voiceState.status?.local_pack?.available_voices || []
    const curLocal = setting('voice.local_voice', 'en_US-lessac-medium')
    const piperReady = !!voiceState.status?.local_pack?.piper_ready
    openMenu(e.currentTarget as HTMLElement, [
      { heading: 'Offline neural voices (Piper)' },
      ...locals.map(
        (v): MenuItem => ({
          label: v.label,
          hint: v.installed && piperReady ? v.hint || 'Installed' : '1-click download',
          checked: piperReady && !!v.installed && curLocal === v.id,
          run: async () => {
            if (piperReady && v.installed) {
              await saveSettings({ 'voice.local_voice': v.id, 'voice.tts_engine': 'auto' })
              await refreshVoiceStatus()
              live.voice = `${v.label} · local`
              toast(`Voice set to ${v.label}`, 'success', { duration: 1600 })
            } else {
              void enableLocalVoiceAndStart(v.id, false)
            }
          },
        }),
      ),
      { sep: true },
      { label: 'All voice settings', icon: 'audio-lines', run: () => openSettings('voice') },
    ])
    return
  }

  const isOai = live.activeMode === 'openai' || (live.activeMode === 'seat' && effTts === 'openai')
  const list = isOai ? voiceState.status?.openai_voices || [] : voiceState.status?.gemini_voices || []
  const key = isOai ? 'voice.openai_voice' : 'voice.gemini_voice'
  const cur = setting(key, isOai ? 'marin' : 'Kore')
  openMenu(e.currentTarget as HTMLElement, [
    { heading: isOai ? 'OpenAI neural voice' : 'Gemini neural voice' },
    ...list.map(
      (v): MenuItem => ({
        label: v.label,
        hint: v.hint || '',
        checked: cur === v.id,
        run: async () => {
          await saveSettings({ [key]: v.id })
          if (live.activeMode === 'gemini' || live.activeMode === 'openai') {
            toast(`Switched voice to ${v.label} — reconnecting…`, 'info', { duration: 2000 })
            await beginLive(live.activeMode)
          } else {
            live.voice = `${isOai ? 'OpenAI' : 'Gemini'} (${v.label})`
            toast(`Voice set to ${v.label}`, 'success', { duration: 1600 })
          }
        },
      }),
    ),
    { sep: true },
    { label: 'All voice settings', icon: 'audio-lines', run: () => openSettings('voice') },
  ])
}

onBeforeUnmount(() => {
  dictation?.cancel()
  dictation = null
})

// ---------------------------------------------------------------- commands from the palette and global keys
const offs: (() => void)[] = []
onMounted(() => {
  offs.push(
    onAct('thread:new', () => newThread('')),
    onAct('project:add', () => openProjectPicker('open')),
    onAct('project:create', () => openProjectPicker('create')),
    onAct('project:reveal', () => project.value && reveal(project.value.id)),
    onAct('thread:handoff', () => compactThread()),
    onAct('thread:compact', () => compactThread()),
    onAct('thread:rename', () => startRename(state.threads.find((t) => t.id === state.threadId))),
    onAct('changes:toggle', () => toggleWsChanges()),
    onAct('sidebar:toggle', toggleSide),
    onAct('composer:focus', focusComposer),
    onAct('composer:mention', (path: string) => mention(path)),
    onAct('composer:prefill', (prompt: string) => {
      if (typeof prompt === 'string') {
        text.value = prompt
        focusComposer()
      }
    }),
    onAct('composer:attach', (att: Attachment) => {
      if (att && att.path && !attachments.value.some((x) => x.path === att.path)) {
        attachments.value.push(att)
      }
      focusComposer()
    }),
    onAct('composer:insert', (val: string) => {
      text.value = text.value ? `${text.value.replace(/\s*$/, '\n\n')}${val}` : val
      focusComposer()
    }),
    onAct('composer:add-code-context', (payload: { clip?: CodeContextClip; focus?: boolean; prompt?: string }) => {
      if (payload?.clip) addCodeClip(payload.clip)
      if (payload?.prompt && !text.value.trim()) text.value = payload.prompt
      if (payload?.focus !== false) focusComposer()
    }),
    onAct('voice:dictate', toggleDictation),
    onAct('voice:handsfree', () => void beginLive('seat')),
    onAct('voice:live', toggleQuickLive),
  )
  nextTick(autosize)
  document.fonts?.ready.then(() => autosize()).catch(() => {})
  if (typeof ResizeObserver !== 'undefined' && composerWrap.value) {
    composerRO = new ResizeObserver(() => autosize())
    composerRO.observe(composerWrap.value)
  }
})
onBeforeUnmount(() => {
  offs.forEach((f) => f())
  composerRO?.disconnect()
  composerRO = null
})
</script>

<template>
  <div
    class="ws"
    :class="{ 'side-closed': !sideOpen || props.docked, 'side-dragging': sideDragging, docked: props.docked }"
    :style="{ '--side': !props.docked && sideOpen ? sideW + 'px' : '0px' }"
  >
    <!-- ------------------------------------------------------------ sidebar -->
    <aside v-if="!props.docked" class="side" :inert="!sideOpen">
      <div class="side-inner">
        <!-- Top actions: New unassigned chat + Add workspace -->
        <div class="side-top">
          <button v-tip.bottom="'New chat (starts unassigned)  ' + kbd('alt+n')" class="btn new-chat-btn grow" @click="newThread('')">
            <Icon name="new-thread" :size="15" /> New chat
          </button>
          <button v-tip.bottom="'Add or create a workspace'" class="icon-btn side-add-btn" aria-label="Add workspace" @click="openProjectPicker('open')">
            <Icon name="folder-plus" :size="15" />
          </button>
        </div>

        <!-- Search filter -->
        <div class="side-tools">
          <label class="filter grow">
            <Icon name="search" :size="13" />
            <input v-model="filter" type="text" placeholder="Search…" aria-label="Filter chats and workspaces" spellcheck="false" @keydown.esc.stop="filter = ''" />
            <button v-if="filter" class="icon-btn" aria-label="Clear filter" @click="filter = ''"><Icon name="x" :size="12" /></button>
          </label>
        </div>

        <div v-if="state.threadsLoading" class="threads" aria-hidden="true">
          <div v-for="i in 6" :key="i" class="th-sk"><span class="sk" :style="{ width: 44 + ((i * 31) % 40) + '%' }"></span><span class="sk thin" style="width: 38%"></span></div>
        </div>

        <!-- Projects + Pinned + General tree view -->
        <div v-else class="threads">
          <!-- Pinned projects & chats -->
          <div v-if="pinnedProjects.length || pinnedThreads.length" class="side-sec">
            <button type="button" class="sec-head" @click="togglePinnedSection">
              <span>Pinned</span>
              <Icon name="chevron" :size="12" class="sec-chev" :class="{ open: pinnedOpen }" />
            </button>
            <template v-if="pinnedOpen">
              <div v-for="p in pinnedProjects" :key="'pp:' + p.id" class="proj-row" :class="{ active: state.projectId === p.id && !state.threadId }" @contextmenu="projectRowMenu($event, p)">
                <button type="button" class="proj-main" @click="focusProjectFromPinned(p)">
                  <Icon name="folder" :size="14" class="proj-ic pinned" />
                  <span class="truncate">{{ p.name }}</span>
                </button>
                <div class="row-acts">
                  <button type="button" class="icon-btn row-act" v-tip="'New chat in ' + p.name" aria-label="New chat in workspace" @click.stop="newThreadInProject(p)">
                    <Icon name="plus" :size="13" />
                  </button>
                  <button type="button" class="icon-btn row-act pinned" v-tip="'Unpin workspace'" aria-label="Unpin workspace" @click.stop="togglePinProject(p)">
                    <Icon name="unpin" :size="13" />
                  </button>
                </div>
              </div>

              <div v-for="t in pinnedThreads" :key="'pt:' + t.id" class="th compact" :class="{ current: t.id === state.threadId }" @contextmenu="threadMenu($event, t)">
                <input
                  v-if="renaming === t.id"
                  v-model="renameText"
                  class="field rename"
                  aria-label="Chat title"
                  @keydown.enter="commitRename(t)"
                  @keydown.esc.stop="renaming = ''"
                  @blur="commitRename(t)"
                />
                <button v-else class="th-main single" @click="selectThread(t.id)" @dblclick="startRename(t)">
                  <span v-if="t.running" class="dot live"></span>
                  <Icon v-else :name="t.worktree_branch ? 'branch' : 'chat'" :size="13" class="th-ic" :class="{ wt: !!t.worktree_branch }" />
                  <span class="th-title truncate">{{ t.title || 'New chat' }}</span>
                </button>
                <div v-if="renaming !== t.id" class="th-acts">
                  <button class="icon-btn th-act pinned" v-tip="'Unpin chat'" aria-label="Unpin chat" @click.stop="togglePin(t)">
                    <Icon name="unpin" :size="13" />
                  </button>
                  <button class="icon-btn th-act" aria-label="Chat actions" aria-haspopup="menu" @click.stop="threadMenu($event.currentTarget as HTMLElement, t)">
                    <Icon name="more" :size="14" />
                  </button>
                </div>
              </div>
            </template>
          </div>

          <!-- Unassigned / General chats -->
          <div v-if="unassignedThreads.length" class="side-sec">
            <div class="sec-head static">
              <span>General</span>
              <span class="grow"></span>
              <button type="button" class="icon-btn sec-add" v-tip="'New unassigned chat'" aria-label="New general chat" @click="newThread('')">
                <Icon name="plus" :size="12" />
              </button>
            </div>
            <div v-for="t in unassignedThreads" :key="t.id" class="th compact" :class="{ current: t.id === state.threadId }" @contextmenu="threadMenu($event, t)">
              <input
                v-if="renaming === t.id"
                v-model="renameText"
                class="field rename"
                aria-label="Chat title"
                @keydown.enter="commitRename(t)"
                @keydown.esc.stop="renaming = ''"
                @blur="commitRename(t)"
              />
              <button v-else class="th-main single" @click="selectThread(t.id)" @dblclick="startRename(t)">
                <span v-if="t.running" class="dot live"></span>
                <Icon v-else name="chat" :size="13" class="th-ic" />
                <span class="th-title truncate">{{ t.title || 'New chat' }}</span>
              </button>
              <div v-if="renaming !== t.id" class="th-acts">
                <button class="icon-btn th-act" :class="{ pinned: t.pinned }" v-tip="t.pinned ? 'Unpin' : 'Pin chat'" :aria-label="t.pinned ? 'Unpin chat' : 'Pin chat'" @click.stop="togglePin(t)">
                  <Icon :name="t.pinned ? 'unpin' : 'pin'" :size="13" />
                </button>
                <button class="icon-btn th-act" aria-label="Chat actions" aria-haspopup="menu" @click.stop="threadMenu($event.currentTarget as HTMLElement, t)">
                  <Icon name="more" :size="14" />
                </button>
              </div>
            </div>
          </div>

          <!-- All Projects (Workspaces) -->
          <div class="side-sec">
            <div class="sec-head static">
              <span>Projects</span>
              <span class="grow"></span>
              <button type="button" class="icon-btn sec-add" v-tip="'Add or create workspace'" aria-label="Add workspace" @click="openProjectPicker('open')">
                <Icon name="plus" :size="12" />
              </button>
            </div>

            <div v-for="g in projectGroups" :key="g.project.id" class="proj-group">
              <div
                class="proj-row"
                :class="{ active: state.projectId === g.project.id && !state.threadId }"
                @contextmenu="projectRowMenu($event, g.project)"
              >
                <button type="button" class="proj-main" :aria-expanded="isProjectExpanded(g.project.id)" @click="toggleProjectExpand(g.project.id)">
                  <Icon :name="isProjectExpanded(g.project.id) ? 'reveal' : 'folder'" :size="14" class="proj-ic" />
                  <span class="truncate">{{ g.project.name }}</span>
                  <span v-if="g.hasRunning" class="dot live proj-live"></span>
                  <span v-else-if="!isProjectExpanded(g.project.id) && g.total" class="proj-cnt num">{{ g.total }}</span>
                </button>
                <div class="row-acts">
                  <button
                    type="button"
                    class="icon-btn row-act"
                    :class="{ pinned: g.project.pinned }"
                    v-tip="g.project.pinned ? 'Unpin workspace' : 'Pin workspace'"
                    :aria-label="g.project.pinned ? 'Unpin workspace' : 'Pin workspace'"
                    @click.stop="togglePinProject(g.project)"
                  >
                    <Icon :name="g.project.pinned ? 'unpin' : 'pin'" :size="13" />
                  </button>
                  <button type="button" class="icon-btn row-act" v-tip="'New chat in ' + g.project.name" aria-label="New chat in workspace" @click.stop="newThreadInProject(g.project)">
                    <Icon name="plus" :size="13" />
                  </button>
                  <button type="button" class="icon-btn row-act" aria-label="Workspace actions" aria-haspopup="menu" @click.stop="projectRowMenu($event.currentTarget as HTMLElement, g.project)">
                    <Icon name="more" :size="14" />
                  </button>
                </div>
              </div>

              <div v-if="isProjectExpanded(g.project.id)" class="proj-threads">
                <div v-for="t in visibleThreadsFor(g)" :key="t.id" class="th nested" :class="{ current: t.id === state.threadId }" @contextmenu="threadMenu($event, t)">
                  <input
                    v-if="renaming === t.id"
                    v-model="renameText"
                    class="field rename"
                    aria-label="Chat title"
                    @keydown.enter="commitRename(t)"
                    @keydown.esc.stop="renaming = ''"
                    @blur="commitRename(t)"
                  />
                  <button v-else class="th-main single" @click="selectThread(t.id)" @dblclick="startRename(t)">
                    <span v-if="t.running" class="dot live"></span>
                    <span class="th-title truncate">{{ t.title || 'New chat' }}</span>
                  </button>
                  <Icon v-if="renaming !== t.id && t.worktree_branch" name="branch" :size="13" class="th-wt-ic" />
                  <div v-if="renaming !== t.id" class="th-acts">
                    <button class="icon-btn th-act" :class="{ pinned: t.pinned }" v-tip="t.pinned ? 'Unpin' : 'Pin chat'" :aria-label="t.pinned ? 'Unpin chat' : 'Pin chat'" @click.stop="togglePin(t)">
                      <Icon :name="t.pinned ? 'unpin' : 'pin'" :size="13" />
                    </button>
                    <button class="icon-btn th-act" aria-label="Chat actions" aria-haspopup="menu" @click.stop="threadMenu($event.currentTarget as HTMLElement, t)">
                      <Icon name="more" :size="14" />
                    </button>
                  </div>
                </div>
                <button
                  v-if="!filterQuery && g.threads.length > 5 && !showMoreProjects[g.project.id]"
                  type="button"
                  class="show-more-btn"
                  @click="showMoreProjects[g.project.id] = true"
                >
                  Show more ({{ g.threads.length - 5 }})
                </button>
                <button
                  v-else-if="!g.threads.length"
                  type="button"
                  class="proj-empty-btn"
                  @click="newThreadInProject(g.project)"
                >
                  New chat in {{ g.project.name }}
                </button>
              </div>
            </div>

            <button v-if="!state.projects.length" type="button" class="add-first-proj" @click="openProjectPicker('open')">
              <Icon name="folder-plus" :size="14" /> Add a project folder
            </button>
            <p v-else-if="filter && !projectGroups.length && !unassignedThreads.length && !pinnedThreads.length" class="faint small hint">
              No chats or projects match "{{ filter }}".
            </p>
          </div>
        </div>
      </div>
    </aside>

    <div
      v-if="!props.docked && sideOpen"
      class="ws-resize"
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize sidebar"
      tabindex="0"
      @pointerdown.prevent="startSideResize"
      @keydown="sideResizeKey"
      @dblclick="resetSideWidth"
    ></div>

    <!-- ------------------------------------------------------------ centre -->
    <section class="center" :class="{ 'center-blank': isBlankCanvas }">
      <!-- Compact docked header when Chat sits beside the Code editor -->
      <header v-if="props.docked" class="docked-head">
        <button
          type="button"
          class="docked-th-btn truncate"
          aria-haspopup="menu"
          v-tip.bottom="'Switch or start chat thread'"
          @click="dockedThreadMenu"
        >
          <span v-if="running" class="dot live"></span>
          <Icon v-else name="chat" :size="14" class="docked-ic" />
          <span class="truncate">{{ thread?.title || 'Agent Chat' }}</span>
          <Icon name="down" :size="12" class="faint" />
        </button>
        <span class="grow"></span>
        <button
          v-if="hasActivitySteps"
          type="button"
          class="icon-btn"
          :class="{ active: !hasExpandedActivity }"
          v-tip.bottom="hasExpandedActivity ? 'Minimize all tool & thought steps' : 'Expand all tool & thought steps'"
          :aria-label="hasExpandedActivity ? 'Minimize all activity' : 'Expand all activity'"
          @click="toggleAllActivity"
        >
          <Icon :name="hasExpandedActivity ? 'collapse' : 'layers'" :size="14" />
        </button>
        <button
          v-if="thread && thread.turns > 0"
          type="button"
          class="icon-btn"
          :class="{ 'docked-handoff-hot': compactHot }"
          :disabled="running"
          v-tip.bottom="compactTip"
          aria-label="Compact context"
          @click="compactThread()"
        >
          <Icon name="collapse" :size="14" />
        </button>
        <button
          type="button"
          class="icon-btn"
          v-tip.bottom="'New chat in ' + (project?.name || 'General')"
          aria-label="New chat"
          @click="newThread(project?.id || '')"
        >
          <Icon name="new-thread" :size="14" />
        </button>
        <button
          type="button"
          class="icon-btn"
          v-tip.bottom="'Open full Workspace view'"
          aria-label="Expand chat to full workspace"
          @click="go('workspace')"
        >
          <Icon name="maximize" :size="13" />
        </button>
        <button
          type="button"
          class="icon-btn"
          v-tip.bottom="'Hide chat panel  ' + kbd('mod+l')"
          aria-label="Hide chat panel"
          @click="setCodeChat(false)"
        >
          <Icon name="x" :size="14" />
        </button>
      </header>

      <header v-if="!props.docked && thread && (thread.turns > 0 || thread.worktree_branch)" class="bar">
        <div class="bar-title">
          <button
            type="button"
            class="pill sm-pill"
            v-tip.bottom="'Assign or change workspace for this chat'"
            aria-haspopup="menu"
            @click="workspacePickerMenu($event, thread)"
          >
            <Icon :name="project ? 'folder' : 'chats'" :size="12" />
            <span class="truncate">{{ project ? project.name : 'No workspace' }}</span>
            <Icon name="down" :size="11" />
          </button>
          <span v-if="thread.worktree_branch" v-tip.bottom="thread.worktree_path" class="chip good"><Icon name="branch" :size="12" /> {{ thread.worktree_branch }}</span>
          <span v-if="thread.last_model" v-tip.bottom="'Model that ran the last turn'" class="chip">{{ shortModel(thread.last_model) }}</span>
          <button class="icon-btn" aria-label="Chat actions" aria-haspopup="menu" @click="threadMenu($event.currentTarget as HTMLElement, thread)"><Icon name="more" /></button>
        </div>
        <div class="bar-right">
          <div v-if="hasActivitySteps" class="act-ctl">
            <button
              type="button"
              class="pill sm-pill act-mode-btn"
              aria-haspopup="menu"
              v-tip.bottom="ACTIVITY_VIEW_META[activityView].desc"
              @click="activityViewMenu"
            >
              <Icon :name="ACTIVITY_VIEW_META[activityView].icon" :size="12" />
              <span>{{ ACTIVITY_VIEW_META[activityView].short }}</span>
              <Icon name="down" :size="11" />
            </button>
            <button
              type="button"
              class="icon-btn act-fold-btn"
              v-tip.bottom="hasExpandedActivity ? 'Minimize all tool calls & thoughts in this chat' : 'Expand all tool calls & thoughts in this chat'"
              :aria-label="hasExpandedActivity ? 'Minimize all activity' : 'Expand all activity'"
              @click="toggleAllActivity"
            >
              <Icon :name="hasExpandedActivity ? 'collapse' : 'layers'" :size="14" />
            </button>
          </div>
          <BudgetMeter :thread="thread" interactive @click="compactMenu" />
          <button
            type="button"
            v-tip.bottom="compactTip"
            class="btn sm compact-btn"
            :class="{ hot: compactHot }"
            :disabled="running"
            @click="compactThread()"
          >
            <span v-if="compactHot" class="compact-dot" aria-hidden="true"></span>
            <Icon name="collapse" :size="13" /> Compact
          </button>
        </div>
      </header>

      <div v-if="project && !isProjectTrusted(project.id)" class="trust-banner" role="status">
        <Icon name="shield-alert" :size="14" class="trust-ic" />
        <span class="small truncate">
          <strong>Untrusted workspace</strong> — repo hooks, formatters, skill overrides, and <span class="mono">.mcp.json</span> are blocked.
        </span>
        <span class="grow"></span>
        <button type="button" class="btn sm quiet" @click="useStarter('/agent-trust-audit')">
          Inspect
        </button>
        <button
          type="button"
          class="btn sm primary"
          @click="
            setWorkspaceTrust(project.id, true)
              .then(() => toast(`Trusted workspace ${project?.name || ''}`, 'success', { duration: 1800 }))
              .catch((e: any) => toast(e?.message || 'Could not trust workspace', 'error'))
          "
        >
          Trust workspace
        </button>
      </div>

      <div v-if="!isBlankCanvas" class="stream-wrap">
        <div ref="scroller" class="stream" @scroll.passive="onScroll">
          <div class="col">
            <!-- opening a thread -->
            <div v-if="loadingThread" class="sk-thread" aria-label="Loading thread" role="status">
              <span class="sk block u" style="width: 46%; height: 40px"></span>
              <span class="sk" style="width: 88%"></span><span class="sk" style="width: 94%"></span><span class="sk" style="width: 61%"></span>
              <span class="sk block" style="height: 64px"></span>
              <span class="sk" style="width: 82%"></span><span class="sk" style="width: 43%"></span>
            </div>

            <details v-if="thread?.seed && thread.turns === 0 && !loadingThread" class="seed panel" open>
              <summary><Icon name="book" /> Handoff brief from the previous thread, sent with your first message</summary>
              <Markdown :text="thread.seed" :project-id="project?.id || ''" />
            </details>

            <template v-for="g in groups" :key="g.key">
              <!-- user -->
              <div v-if="g.kind === 'user'" class="user" :class="{ 'item-in': g.fresh }">
                <div class="bubble" @contextmenu="userMenu($event, g.item!)">
                  <div v-if="g.item!.attachments?.length" class="user-atts">
                    <template v-for="a in g.item!.attachments" :key="a.id">
                      <a v-if="a.kind === 'image'" :href="a.url" target="_blank" rel="noopener noreferrer" class="att-thumb">
                        <img :src="a.url" :alt="a.name" loading="lazy" />
                      </a>
                      <video v-else-if="a.kind === 'video'" controls loading="lazy" preload="metadata" width="320" height="180" :src="a.url" class="att-video"></video>
                      <audio v-else-if="a.kind === 'audio'" controls loading="lazy" preload="metadata" :src="a.url"></audio>
                      <a v-else :href="a.url" target="_blank" rel="noopener noreferrer" class="chip"><Icon name="paperclip" :size="12" /> {{ a.name }}</a>
                    </template>
                  </div>
                  <span v-if="g.item!.text">{{ g.item!.text }}</span>
                </div>
                <div class="user-meta small">
                  <span v-if="g.item!.steered" class="chip accent">
                    <Icon name="handoff" :size="11" /> {{ g.item!.steer_mode === 'live' ? 'Steered live' : 'Steered' }}
                  </span>
                  <span v-if="g.item!.slash" class="chip slash-chip mono">
                    <Icon name="sparkles" :size="11" /> {{ g.item!.slash }}
                  </span>
                  <span v-if="g.item!.route" v-tip="(g.item!.route.reasons || []).join(', ')" class="chip accent">
                    <Icon name="bolt" :size="12" /> Smart Tier: {{ TIER_LABEL[g.item!.route.tier] }} on {{ shortModel(g.item!.route.model) }}<template v-if="g.item!.route.effort"> · {{ EFFORT_LABEL[g.item!.route.effort] || g.item!.route.effort }}</template>
                  </span>
                  <span v-else-if="g.item!.model" class="chip">
                    {{ shortModel(g.item!.model) }}<template v-if="g.item!.effort"> · {{ EFFORT_LABEL[g.item!.effort] || g.item!.effort }}</template>
                  </span>
                  <span
                    v-if="g.item!.memories?.length"
                    v-tip="g.item!.memories.map((m: any) => `${m.via ? '[' + m.via + '] ' : ''}${m.title}${m.stale ? ' (STALE)' : ''}`).join('\n')"
                    class="chip"
                    :class="{ warn: g.item!.memories.some((m: any) => m.stale) }"
                  >
                    <Icon name="memory" :size="12" /> {{ g.item!.memories.length }} memory {{ g.item!.memories.length === 1 ? 'note' : 'notes' }}, {{ tokens(g.item!.memory_tokens) }} tokens
                  </span>
                  <button v-tip="'Edit this prompt in a forked thread'" class="icon-btn user-fork-btn" aria-label="Edit and fork" @click="forkFrom(g.item!.seq, false)"><Icon name="fork" :size="12" /></button>
                </div>
                <p v-if="g.item!.route?.note" class="route-note small" :class="{ held: g.item!.route.held }">{{ g.item!.route.note }}</p>
              </div>

              <!-- assistant text -->
              <div v-else-if="g.kind === 'text'" class="asst" :class="{ 'item-in': g.fresh }" @contextmenu="asstMenu($event, g.item!)">
                <Markdown :text="g.item!.text" :project-id="project?.id || ''" />
                <span v-if="g.item!.streaming" class="caret"></span>
                <div v-else class="asst-actions">
                  <button
                    v-tip="voiceState.speaking && voiceState.speakingId === String(g.item!.id || g.item!.seq) ? 'Stop reading' : 'Read reply aloud'"
                    class="icon-btn"
                    :class="{ active: voiceState.speaking && voiceState.speakingId === String(g.item!.id || g.item!.seq) }"
                    :aria-label="voiceState.speaking && voiceState.speakingId === String(g.item!.id || g.item!.seq) ? 'Stop reading' : 'Read reply aloud'"
                    @click="toggleReadAloud(g.item!)"
                  >
                    <Icon :name="voiceState.speaking && voiceState.speakingId === String(g.item!.id || g.item!.seq) ? 'volume-x' : 'volume'" :size="14" />
                  </button>
                  <button v-tip="'Copy reply'" class="icon-btn" aria-label="Copy reply" @click="copyText(g.item!.text)"><Icon name="copy" :size="14" /></button>
                  <button v-tip="'Save to memory'" class="icon-btn" aria-label="Save to memory" @click="saveNote(g.item!.text)"><Icon name="save" :size="14" /></button>
                </div>
              </div>

              <!-- thinking (live auto-expanding train of thought) -->
              <div
                v-else-if="g.kind === 'thinking'"
                class="think-card"
                :class="{ live: g.item!.streaming, open: !!g.item!.open, 'item-in': g.fresh }"
              >
                <div class="think-head-row">
                  <button
                    type="button"
                    class="think-head"
                    :aria-expanded="!!g.item!.open"
                    @click="toggleThought(g.item!)"
                  >
                    <Icon name="brain" :size="14" class="think-ic" />
                    <span class="think-lbl">{{ g.item!.streaming ? 'Thinking' : 'Thought' }}</span>
                    <span v-if="thoughtDuration(g.item!)" class="think-dur num small">{{ thoughtDuration(g.item!) }}</span>
                    <span
                      v-if="!g.item!.open && (g.item!.streaming ? thoughtTail(g.item!.text) : thoughtHeadline(g.item!.text))"
                      class="think-preview truncate"
                    >
                      {{ g.item!.streaming ? thoughtTail(g.item!.text) : thoughtHeadline(g.item!.text) }}
                    </span>
                    <Icon name="chevron" :size="13" class="twist" :class="{ open: !!g.item!.open }" />
                  </button>
                  <button
                    v-if="g.item!.open && g.item!.text"
                    type="button"
                    class="icon-btn think-copy"
                    v-tip="'Copy train of thought'"
                    aria-label="Copy thought"
                    @click.stop="copyText(g.item!.text, 'Thought copied')"
                  >
                    <Icon name="copy" :size="12" />
                  </button>
                </div>
                <div v-if="g.item!.open" class="think-body" :class="{ live: g.item!.streaming }">
                  <Markdown :text="g.item!.text" :project-id="project?.id || ''" />
                  <span v-if="g.item!.streaming" class="caret"></span>
                </div>
              </div>

              <!-- collapsible agent work activity group (tool calls + interleaved thoughts) -->
              <div
                v-else-if="g.kind === 'work'"
                class="work-group panel"
                :class="{
                  open: isWorkOpen(g as WorkGroup),
                  clean: activityView === 'clean' && !isWorkOpen(g as WorkGroup),
                  live: (g as WorkGroup).running,
                  'has-err': (g as WorkGroup).errors > 0,
                  'item-in': g.fresh,
                }"
              >
                <button
                  type="button"
                  class="work-head"
                  :aria-expanded="isWorkOpen(g as WorkGroup)"
                  @click="toggleWorkGroup(g as WorkGroup)"
                >
                  <span v-if="(g as WorkGroup).running" class="spin st-spin"></span>
                  <span v-else class="st" :class="(g as WorkGroup).errors > 0 ? 'error' : 'ok'"></span>
                  <span class="work-headline">{{ (g as WorkGroup).headline }}</span>
                  <span v-if="(g as WorkGroup).errors > 0" class="work-err-badge small num">
                    {{ (g as WorkGroup).errors }} failed
                  </span>
                  <span
                    v-if="!isWorkOpen(g as WorkGroup) && (g as WorkGroup).liveDetail"
                    class="work-preview mono truncate"
                  >
                    {{ (g as WorkGroup).liveDetail }}
                  </span>
                  <span class="grow"></span>
                  <span
                    v-if="(g as WorkGroup).totalTokens > 0"
                    v-tip="'Tokens these tool results added to context'"
                    class="ttok num small"
                    :class="{ heavy: (g as WorkGroup).totalTokens > 4000 }"
                  >
                    +{{ tokens((g as WorkGroup).totalTokens) }}
                  </span>
                  <span class="work-toggle-lbl small">{{ isWorkOpen(g as WorkGroup) ? 'Minimize' : 'Show' }}</span>
                  <Icon name="chevron" :size="14" class="twist" :class="{ open: isWorkOpen(g as WorkGroup) }" />
                </button>

                <Transition name="expand">
                  <div v-if="isWorkOpen(g as WorkGroup)" class="work-fold">
                    <div class="work-body">
                      <template v-for="step in (g as WorkGroup).steps" :key="step.kind + ':' + (step.id || step.seq)">
                        <!-- interleaved thought inside work drawer -->
                        <div
                          v-if="step.kind === 'thinking'"
                          class="work-think"
                          :class="{ live: step.streaming, open: !!step.open }"
                        >
                          <div class="think-head-row">
                            <button
                              type="button"
                              class="think-head work-think-head"
                              :aria-expanded="!!step.open"
                              @click="toggleThought(step)"
                            >
                              <Icon name="brain" :size="13" class="think-ic" />
                              <span class="think-lbl">{{ step.streaming ? 'Thinking' : 'Thought' }}</span>
                              <span v-if="thoughtDuration(step)" class="think-dur num small">{{ thoughtDuration(step) }}</span>
                              <span
                                v-if="!step.open && (step.streaming ? thoughtTail(step.text) : thoughtHeadline(step.text))"
                                class="think-preview truncate"
                              >
                                {{ step.streaming ? thoughtTail(step.text) : thoughtHeadline(step.text) }}
                              </span>
                              <Icon name="chevron" :size="12" class="twist" :class="{ open: !!step.open }" />
                            </button>
                            <button
                              v-if="step.open && step.text"
                              type="button"
                              class="icon-btn think-copy"
                              v-tip="'Copy train of thought'"
                              aria-label="Copy thought"
                              @click.stop="copyText(step.text, 'Thought copied')"
                            >
                              <Icon name="copy" :size="12" />
                            </button>
                          </div>
                          <div v-if="step.open" class="think-body" :class="{ live: step.streaming }">
                            <Markdown :text="step.text" :project-id="project?.id || ''" />
                            <span v-if="step.streaming" class="caret"></span>
                          </div>
                        </div>

                        <!-- tool call row inside work drawer -->
                        <div v-else class="tool" :class="step.status">
                          <button
                            type="button"
                            class="tool-row"
                            :aria-expanded="!!step.open"
                            @click="step.open = !step.open"
                            @contextmenu="toolMenu($event, step, (g as WorkGroup).tools, g as WorkGroup)"
                          >
                            <span v-if="step.status === 'running'" class="spin st-spin"></span>
                            <span v-else class="st" :class="step.status"></span>
                            <span class="tname">{{ step.name }}</span>
                            <span class="tsum mono truncate">{{ prettyToolSummary(step) }}</span>
                            <span
                              v-if="step.output_tokens"
                              v-tip="'Tokens this result added to context. They are re-sent on every later request in the thread.'"
                              class="ttok num small"
                              :class="{ heavy: step.output_tokens > 4000 }"
                            >
                              +{{ tokens(step.output_tokens) }}
                            </span>
                            <Icon name="chevron" :size="14" class="twist" :class="{ open: step.open }" />
                          </button>
                          <Transition name="expand">
                            <div v-if="step.open" class="tool-fold">
                              <div class="tool-body">
                                <pre v-if="step.input" class="tin">{{ step.input }}</pre>
                                <pre v-if="step.output">{{ step.output }}</pre>
                                <p v-else-if="step.status !== 'running'" class="faint small">No output.</p>
                              </div>
                            </div>
                          </Transition>
                        </div>
                      </template>
                      <div v-if="(g as WorkGroup).tools.length > 1 && (g as WorkGroup).totalTokens > 0" class="tools-foot small faint num">
                        <span>{{ (g as WorkGroup).tools.length }} tool calls added about {{ tokens((g as WorkGroup).totalTokens) }} tokens to context</span>
                        <button type="button" class="work-foot-min" @click="toggleWorkGroup(g as WorkGroup)">
                          <Icon name="collapse" :size="11" /> Minimize
                        </button>
                      </div>
                    </div>
                  </div>
                </Transition>
              </div>

              <p v-else-if="g.kind === 'status'" class="status small faint">{{ g.item!.text }}</p>
              <p v-else-if="g.kind === 'error' && g.item!.text === 'Stopped.'" class="stopped small" :class="{ 'item-in': g.fresh }"><Icon name="stop" :size="12" /> You stopped this turn</p>
              <div v-else-if="g.kind === 'error'" class="err" :class="{ 'item-in': g.fresh }" @contextmenu="openMenu($event, [{ label: 'Copy error', icon: 'copy', run: () => copyText(g.item!.text) }])"><Icon name="warn" /> <span>{{ g.item!.text }}</span></div>

              <!-- end of turn: what it cost -->
              <div v-else-if="g.kind === 'turn_end'" class="turn small num" :class="{ 'item-in': g.fresh }" @contextmenu="turnMenu($event, g.item!)">
                <span v-if="g.item!.steered" class="turn-steered"><Icon name="handoff" :size="11" /> Steered</span>
                <span v-if="g.item!.model">{{ shortModel(g.item!.model) }}</span>
                <span v-if="g.item!.requests">{{ g.item!.requests }} {{ g.item!.requests === 1 ? 'request' : 'requests' }}</span>
                <template v-if="g.item!.usage">
                  <span v-tip="'Read from cache at a fraction of the input price'">{{ tokens(g.item!.usage.cache_read || 0) }} cached</span>
                  <span>{{ tokens((g.item!.usage.input || 0) + (g.item!.usage.cache_write || 0)) }} new in</span>
                  <span>{{ tokens(g.item!.usage.output || 0) }} out</span>
                </template>
                <span v-if="g.item!.cost_usd !== undefined" v-tip="'API-equivalent value reported by the CLI. Subscription seats are not billed per token.'">{{ money(g.item!.cost_usd) }}</span>
                <span v-if="g.item!.duration_ms !== undefined">{{ duration(g.item!.duration_ms) }}</span>
              </div>

              <!-- sleek Claude/Codex-style inline context compaction divider -->
              <div v-else-if="g.kind === 'compact'" class="compact-div" :class="{ open: !!g.item!.open, 'item-in': g.fresh }">
                <div class="compact-line">
                  <span class="compact-rule"></span>
                  <button
                    type="button"
                    class="compact-pill"
                    :aria-expanded="!!g.item!.open"
                    @click="g.item!.open = !g.item!.open"
                  >
                    <Icon name="collapse" :size="12" />
                    <span>{{ g.item!.auto ? 'Context auto-compacted' : 'Context compacted' }}</span>
                    <span v-if="g.item!.before_tokens > 0" class="compact-tok num">
                      {{ tokens(g.item!.before_tokens) }} → {{ tokens(g.item!.after_tokens || 0) }}
                    </span>
                    <span v-if="g.item!.promoted_memories?.length" class="compact-mem">
                      · {{ g.item!.promoted_memories.length }} {{ g.item!.promoted_memories.length === 1 ? 'note' : 'notes' }} saved
                    </span>
                    <Icon name="chevron" :size="12" class="twist" :class="{ open: !!g.item!.open }" />
                  </button>
                  <span class="compact-rule"></span>
                </div>
                <Transition name="expand">
                  <div v-if="g.item!.open" class="compact-fold">
                    <div class="compact-body panel">
                      <div class="compact-body-head small muted">
                        <span>Compacted summary (carried into next turns)</span>
                        <span v-if="g.item!.focus" class="chip">Focus: {{ g.item!.focus }}</span>
                        <span class="grow"></span>
                        <button v-if="g.item!.promoted_memories?.length" type="button" class="btn sm quiet" @click="go('memory')">
                          <Icon name="memory" :size="12" /> Memory
                        </button>
                        <button type="button" class="icon-btn" v-tip="'Copy compacted summary'" aria-label="Copy summary" @click="copyText(g.item!.summary, 'Summary copied')">
                          <Icon name="copy" :size="12" />
                        </button>
                      </div>
                      <Markdown :text="g.item!.summary" :project-id="project?.id || ''" />
                    </div>
                  </div>
                </Transition>
              </div>

              <!-- Persisted interactive Q&A summary card -->
              <div v-else-if="g.kind === 'qa'" class="qa-card panel" :class="{ skipped: g.item!.skipped, 'item-in': g.fresh }">
                <div class="qa-head small">
                  <Icon name="chat" :size="13" class="qa-ico" />
                  <strong>{{ g.item!.skipped ? 'Skipped question' : g.item!.title || 'Answered question' }}</strong>
                  <span v-if="g.item!.skipped" class="chip">Skipped</span>
                  <span v-else class="chip good">Answered</span>
                </div>
                <div v-if="Array.isArray(g.item!.items) && g.item!.items.length" class="qa-rows">
                  <div v-for="(qi, qidx) in g.item!.items" :key="qi.id || qidx" class="qa-row">
                    <div class="qa-q small muted">
                      <span v-if="qi.header" class="qa-hdr">{{ qi.header }}</span>
                      <span>{{ qi.question }}</span>
                    </div>
                    <div class="qa-a">
                      <span v-if="g.item!.skipped || !qi.answer" class="small faint italic">Skipped</span>
                      <span v-else class="qa-ans-pill">{{ qi.answer }}</span>
                    </div>
                  </div>
                </div>
              </div>

              <div v-else-if="g.kind === 'handoff'" class="handoff panel" :class="{ 'item-in': g.fresh }">
                <div>
                  <strong>Brief ready.</strong>
                  <span class="muted"> A fresh thread is set up with it, starting from a near-empty context.</span>
                  <span v-if="g.item!.promoted_memories?.length" class="handoff-mem small">
                    <Icon name="memory" :size="12" />
                    Promoted {{ g.item!.promoted_memories.length }} durable {{ g.item!.promoted_memories.length === 1 ? 'note' : 'notes' }} to
                    <a href="#memory" @click.prevent="go('memory')">Memory</a>.
                  </span>
                </div>
                <button class="btn primary sm" @click="selectThread(g.item!.thread_id)">Open the fresh thread <Icon name="arrow" :size="14" /></button>
              </div>
            </template>

            <!-- live in-flight voice transcript bubbles right inside the same thread -->
            <div v-if="live.streamingUser" class="user item-in">
              <div class="bubble">{{ live.streamingUser }}<span class="caret"></span></div>
              <div class="user-meta small">
                <span class="chip accent"><Icon name="mic" :size="12" /> Speaking…</span>
              </div>
            </div>
            <div v-if="live.streamingAssistant" class="asst item-in">
              <Markdown :text="live.streamingAssistant" :project-id="project?.id || ''" />
              <span class="caret"></span>
            </div>

            <div v-if="running" class="working-card" role="status" aria-live="polite">
              <div class="wk-left">
                <KeystoneMark :size="20" motion="seat" />
                <div class="wk-copy">
                  <div class="wk-top">
                    <span class="working-what">{{ liveActivity.label }}…</span>
                    <span v-if="turnStepSummary" class="wk-steps num small">{{ turnStepSummary }}</span>
                  </div>
                  <div
                    v-if="liveActivity.detail"
                    class="wk-detail truncate"
                    :class="{ mono: liveActivity.isCode, thought: liveActivity.isThought }"
                  >
                    {{ liveActivity.detail }}
                  </div>
                </div>
              </div>
              <div class="wk-right">
                <span v-if="elapsed" class="num faint small">{{ elapsed }}</span>
                <button
                  type="button"
                  class="wk-toggle"
                  :class="{ on: liveThoughts }"
                  :aria-pressed="liveThoughts"
                  v-tip="liveThoughts ? 'Auto-expanding live thoughts (click to keep compact)' : 'Show live train of thought as the agent reasons'"
                  @click="toggleLiveThoughts"
                >
                  <Icon name="brain" :size="12" />
                  <span>{{ liveThoughts ? 'Watching' : 'Thoughts' }}</span>
                </button>
              </div>
            </div>
          </div>
        </div>
        <Transition name="rise">
          <button v-if="!atBottom && items.length" class="jump" @click="scrollDown(true, true)"><Icon name="arrow-down" :size="14" /> {{ running ? 'Follow the agent' : 'Jump to latest' }}</button>
        </Transition>
      </div>

      <!-- Blank new-chat hero (centered Codex / Claude feel) -->
      <div v-if="isBlankCanvas" class="blank-hero view-in">
        <KeystoneMark :size="34" />
        <h1>{{ project ? `What should we build in ${project.name}?` : 'What should we build?' }}</h1>
        <details v-if="thread?.seed && thread.turns === 0" class="seed panel blank-seed" open>
          <summary><Icon name="book" /> Handoff brief from the previous thread</summary>
          <Markdown :text="thread.seed" :project-id="project?.id || ''" />
        </details>
      </div>

      <!-- composer (centered on blank new chat, bottom-docked once conversation starts) -->
      <footer class="composer-wrap" :class="{ centered: isBlankCanvas }">
        <div class="col">
          <Transition name="rise">
            <div v-if="route" class="preview small" :class="{ held: route.held }">
              <Icon name="bolt" :size="13" />
              <span v-if="route.held">{{ route.note }}</span>
              <span v-else>
                Smart Tier will use <strong>{{ shortModel(route.model) }}</strong> ({{ TIER_LABEL[route.tier]?.toLowerCase() }}<template v-if="route.effort"> · {{ (EFFORT_LABEL[route.effort] || route.effort).toLowerCase() }} effort</template>): {{ route.reasons.slice(0, 2).join(', ') }}
              </span>
            </div>
          </Transition>
          <div v-if="queued.length" class="q-stack">
            <div v-for="(qm, qi) in queued" :key="qm.id" class="q-item panel small">
              <span class="chip accent">Queued {{ qi + 1 }}</span>
              <span class="truncate grow">{{ qm.text || '(attachment)' }}</span>
              <button
                type="button"
                class="q-steer-btn"
                :disabled="steering"
                v-tip="steerActionTip"
                aria-label="Steer running turn with this queued message"
                @click="steerQueued(qm)"
              >
                <Icon name="handoff" :size="12" />
                <span>Steer</span>
              </button>
              <button type="button" v-tip="'Remove from queue'" class="icon-btn" aria-label="Remove queued message" @click="removeQueued(qm.id)"><Icon name="x" :size="13" /></button>
            </div>
          </div>

          <!-- Ephemeral /btw side-question cards (non-blocking, zero thread context pollution) -->
          <div v-if="btwNotes.length" class="btw-stack" aria-live="polite">
            <article v-for="b in btwNotes" :key="b.id" class="btw-card panel">
              <header class="btw-head">
                <span class="chip accent mono">/btw</span>
                <span class="small muted truncate grow">{{ b.question }}</span>
                <span v-if="b.loading" class="small faint">Answering…</span>
                <span v-else-if="b.model" class="small faint num">{{ shortModel(b.model) }} · {{ duration(b.durationMs) }}</span>
                <button
                  v-if="!b.loading && b.answer"
                  type="button"
                  class="icon-btn"
                  v-tip="'Copy side answer'"
                  aria-label="Copy side answer"
                  @click="copyText(b.answer, 'Side answer copied')"
                >
                  <Icon name="copy" :size="12" />
                </button>
                <button
                  v-if="!b.loading && b.answer"
                  type="button"
                  class="icon-btn"
                  v-tip="'Insert into composer'"
                  aria-label="Insert into composer"
                  @click="insertBtwIntoComposer(b)"
                >
                  <Icon name="plus" :size="12" />
                </button>
                <button
                  type="button"
                  class="icon-btn"
                  :aria-label="b.collapsed ? 'Expand side note' : 'Collapse side note'"
                  @click="b.collapsed = !b.collapsed"
                >
                  <Icon name="chevron" :size="12" class="twist" :class="{ open: !b.collapsed }" />
                </button>
                <button type="button" class="icon-btn" v-tip="'Dismiss (not saved to thread)'" aria-label="Dismiss side note" @click="dismissBtw(b.id)">
                  <Icon name="x" :size="12" />
                </button>
              </header>
              <div v-if="!b.collapsed" class="btw-body">
                <div v-if="b.loading" class="btw-loading small muted">
                  <span class="spin sm"></span>
                  <span>Answering in parallel on {{ b.seatName || 'fast model' }} without touching thread context…</span>
                </div>
                <p v-else-if="b.error" class="small btw-err">{{ b.error }}</p>
                <Markdown v-else :text="b.answer" :project-id="project?.id || ''" />
              </div>
            </article>
          </div>

          <div class="composer-stack">
          <!-- Live `/` Slash Command Autocomplete Popover -->
          <div v-if="slashOpen" class="slash-pop panel" role="listbox" aria-label="Slash commands">
            <div class="slash-pop-list">
              <button
                v-for="(cmd, idx) in slashFiltered"
                :key="cmd.name"
                type="button"
                role="option"
                class="slash-row"
                :class="{ active: idx === slashIndex }"
                :aria-selected="idx === slashIndex"
                @mousedown.prevent="applySlashCommand(cmd)"
                @mouseenter="slashIndex = idx"
              >
                <span class="slash-ic"><Icon :name="cmd.icon || 'sparkles'" :size="13" /></span>
                <span class="slash-main">
                  <span class="slash-top">
                    <strong class="mono">{{ cmd.name }}</strong>
                    <span v-if="cmd.args" class="slash-args mono faint">{{ cmd.args }}</span>
                    <span class="grow"></span>
                    <span class="chip slash-cat">{{ cmd.category }}</span>
                    <span v-if="cmd.source && cmd.source !== 'Built-in'" class="chip">{{ cmd.source }}</span>
                  </span>
                  <span class="slash-desc small muted truncate">{{ cmd.description }}</span>
                </span>
              </button>
            </div>
            <div class="slash-foot small faint">
              <span><kbd>↑</kbd><kbd>↓</kbd> navigate</span>
              <span><kbd>Tab</kbd> / <kbd>Enter</kbd> select</span>
              <span><kbd>Esc</kbd> close</span>
              <span class="grow"></span>
              <span>Type <span class="mono">/btw</span> anytime · even mid-turn</span>
            </div>
          </div>
          <!-- Codex / Claude-style Interactive Agent Question Card (single/multi-select + free response) -->
          <div
            v-if="activeApproval && activeApproval.kind === 'user_input' && currentAskQuestion"
            class="ask-card panel"
            role="dialog"
            aria-label="Agent question"
          >
            <div class="ask-head">
              <span class="ask-badge-ico" aria-hidden="true"><Icon name="chat" :size="14" /></span>
              <strong class="ask-title truncate">
                {{ activeAskQuestions.length > 1 ? `Question ${askStep + 1} of ${activeAskQuestions.length}` : activeApproval.title || 'Quick question' }}
              </strong>
              <span class="chip">{{ seatById(activeApproval.seat)?.name || activeApproval.seat }}</span>
              <span v-if="currentAskQuestion.multi_select" class="chip accent">Multi-select</span>
              <span class="grow"></span>
              <button
                type="button"
                class="icon-btn"
                v-tip="'Skip question  Esc'"
                aria-label="Skip question"
                :disabled="apprBusy"
                @click="answerApproval('deny')"
              >
                <Icon name="x" :size="14" />
              </button>
            </div>

            <!-- Multi-question clickable progress tabs -->
            <div v-if="activeAskQuestions.length > 1" class="ask-tabs" role="tablist" aria-label="Questions">
              <button
                v-for="(q, qi) in activeAskQuestions"
                :key="q.id"
                type="button"
                role="tab"
                class="ask-tab"
                :class="{ active: qi === askStep, done: isAskQuestionAnswered(q) }"
                :aria-selected="qi === askStep"
                @click="askStep = qi"
              >
                <span class="ask-tab-num num">{{ qi + 1 }}</span>
                <span class="truncate">{{ q.header || `Q${qi + 1}` }}</span>
                <Icon v-if="isAskQuestionAnswered(q)" name="check" :size="11" class="ask-tab-chk" />
              </button>
            </div>

            <div class="ask-body" :key="currentAskQuestion.id">
              <p class="ask-prompt">
                <span v-if="currentAskQuestion.header && activeAskQuestions.length === 1" class="ask-inline-hdr">{{ currentAskQuestion.header }} · </span>
                {{ currentAskQuestion.question }}
              </p>

              <!-- Multiple-choice options (single or multi-select) + built-in Other free response -->
              <div v-if="currentAskQuestion.options.length" class="ask-opts" :role="currentAskQuestion.multi_select ? 'group' : 'radiogroup'">
                <button
                  v-for="(opt, oi) in currentAskQuestion.options"
                  :key="opt.label"
                  type="button"
                  class="ask-opt"
                  :class="{ selected: ensureAskDraft(currentAskQuestion.id).selected.includes(opt.label) }"
                  :role="currentAskQuestion.multi_select ? 'checkbox' : 'radio'"
                  :aria-checked="ensureAskDraft(currentAskQuestion.id).selected.includes(opt.label)"
                  @click="selectAskOption(currentAskQuestion, opt.label)"
                >
                  <span class="ask-num mono">{{ oi + 1 }}</span>
                  <span class="ask-mark" :class="{ multi: currentAskQuestion.multi_select, on: ensureAskDraft(currentAskQuestion.id).selected.includes(opt.label) }">
                    <Icon v-if="currentAskQuestion.multi_select && ensureAskDraft(currentAskQuestion.id).selected.includes(opt.label)" name="check" :size="10" />
                  </span>
                  <span class="ask-opt-copy">
                    <span class="ask-opt-top">
                      <span class="ask-opt-lbl">{{ parseRecommended(opt.label).text }}</span>
                      <span v-if="parseRecommended(opt.label).recommended" class="ask-rec">Recommended</span>
                    </span>
                    <span v-if="opt.description" class="ask-opt-desc small muted">{{ opt.description }}</span>
                  </span>
                </button>

                <!-- Built-in free-response "Other" row -->
                <div
                  v-if="currentAskQuestion.allow_other"
                  class="ask-opt ask-other"
                  :class="{
                    selected:
                      ensureAskDraft(currentAskQuestion.id).otherOpen &&
                      (ensureAskDraft(currentAskQuestion.id).custom.trim().length > 0 || !currentAskQuestion.multi_select),
                  }"
                  @click="activateAskOther(currentAskQuestion)"
                >
                  <span class="ask-num mono">{{ currentAskQuestion.options.length + 1 }}</span>
                  <span
                    class="ask-mark"
                    :class="{
                      multi: currentAskQuestion.multi_select,
                      on:
                        ensureAskDraft(currentAskQuestion.id).custom.trim().length > 0 ||
                        (!currentAskQuestion.multi_select && ensureAskDraft(currentAskQuestion.id).otherOpen),
                    }"
                  >
                    <Icon v-if="currentAskQuestion.multi_select && ensureAskDraft(currentAskQuestion.id).custom.trim().length > 0" name="check" :size="10" />
                  </span>
                  <div class="ask-other-wrap">
                    <input
                      :id="'ask-other-' + currentAskQuestion.id"
                      v-model="ensureAskDraft(currentAskQuestion.id).custom"
                      type="text"
                      class="ask-other-in"
                      :placeholder="currentAskQuestion.placeholder || (currentAskQuestion.multi_select ? 'Add custom note or another option…' : 'Something else — type your own response…')"
                      @focus="activateAskOther(currentAskQuestion)"
                      @input="onAskCustomInput(currentAskQuestion)"
                      @keydown.enter.prevent="submitOrNextAsk"
                    />
                  </div>
                </div>
              </div>

              <!-- Pure free-response textarea (when agent asks an open-ended question without options) -->
              <div v-else class="ask-free">
                <textarea
                  :id="'ask-free-' + currentAskQuestion.id"
                  v-model="ensureAskDraft(currentAskQuestion.id).custom"
                  rows="2"
                  class="field ask-free-ta"
                  :placeholder="currentAskQuestion.placeholder || 'Type your response… (Enter to submit, Shift+Enter for newline)'"
                  @keydown.enter.exact.prevent="submitOrNextAsk"
                ></textarea>
              </div>
            </div>

            <div class="ask-foot">
              <button
                v-if="askStep > 0"
                type="button"
                class="btn sm quiet"
                :disabled="apprBusy"
                @click="askStep -= 1"
              >
                <Icon name="arrow-left" :size="12" /> Back
              </button>
              <button
                type="button"
                class="btn sm quiet"
                :disabled="apprBusy"
                @click="answerApproval('deny')"
              >
                Skip
              </button>
              <span class="ask-hint small faint">
                <template v-if="currentAskQuestion.options.length">
                  1–{{ currentAskQuestion.options.length + (currentAskQuestion.allow_other ? 1 : 0) }} pick ·
                </template>
                Enter {{ askStep < activeAskQuestions.length - 1 ? 'next' : 'submit' }} · Esc skip
              </span>
              <span class="grow"></span>
              <button
                type="button"
                class="btn sm primary"
                :disabled="apprBusy || (askStep === activeAskQuestions.length - 1 && askAnsweredCount === 0)"
                @click="submitOrNextAsk"
              >
                <span v-if="apprBusy" class="spin sm"></span>
                <template v-else-if="askStep < activeAskQuestions.length - 1">
                  Next <Icon name="arrow" :size="12" />
                </template>
                <template v-else>
                  <Icon name="send" :size="12" />
                  {{ activeAskQuestions.length > 1 ? `Submit ${askAnsweredCount}/${activeAskQuestions.length}` : 'Submit answer' }}
                </template>
              </button>
            </div>
          </div>

          <div v-else-if="activeApproval" class="appr-card panel" role="alertdialog" aria-label="Approval required">
            <div class="appr-head">
              <span class="dot live appr-dot" aria-hidden="true"></span>
              <Icon :name="activeApproval.kind === 'command' ? 'terminal' : activeApproval.kind === 'file_change' ? 'edit' : 'lock'" :size="14" />
              <strong class="appr-title truncate">{{ activeApproval.title }}</strong>
              <span class="chip">{{ seatById(activeApproval.seat)?.name || activeApproval.seat }}</span>
              <span v-if="activeApproval.risk === 'high'" class="chip warn">High risk</span>
              <span v-if="pendingApprovals.length > 1" class="chip accent num">1 of {{ pendingApprovals.length }}</span>
              <span class="grow"></span>
              <span class="small faint mono truncate appr-cwd" v-if="activeApproval.cwd">{{ activeApproval.cwd }}</span>
            </div>

            <pre v-if="activeApproval.command" class="appr-cmd mono">$ {{ activeApproval.command }}</pre>

            <div v-else-if="approvalFileSummary(activeApproval).length" class="appr-files small mono">
              <span v-for="fp in approvalFileSummary(activeApproval)" :key="fp" class="chip">{{ fp }}</span>
            </div>

            <p v-if="activeApproval.reason" class="appr-reason small muted">{{ activeApproval.reason }}</p>

            <div v-if="apprShowDenyNote" class="appr-deny-box">
              <input
                v-model="apprDenyNote"
                type="text"
                class="field"
                placeholder="Optional note to agent (e.g. 'Use port 5174 instead')…"
                @keydown.enter.prevent="answerApproval('deny')"
              />
            </div>

            <div class="appr-acts">
              <button type="button" class="btn sm primary" :disabled="apprBusy" @click="answerApproval('allow_once')">
                <Icon name="check" :size="12" /> Allow once
              </button>
              <button
                v-if="activeApproval.command_prefix || activeApproval.tool_name"
                type="button"
                class="btn sm"
                :disabled="apprBusy"
                v-tip="'Save a persistent rule so future matching actions run automatically'"
                @click="answerApproval('allow_prefix', 'global')"
              >
                <Icon name="shield" :size="12" />
                Always allow <span class="mono">{{ activeApproval.command_prefix || activeApproval.tool_name }}</span>
              </button>
              <button
                type="button"
                class="btn sm quiet"
                :disabled="apprBusy"
                v-tip="'Approve all remaining actions in this thread'"
                @click="answerApproval('allow_thread')"
              >
                Allow for thread
              </button>
              <span class="grow"></span>
              <button
                v-if="!apprShowDenyNote"
                type="button"
                class="btn sm quiet"
                :disabled="apprBusy"
                @click="apprShowDenyNote = true"
              >
                Deny with note…
              </button>
              <button type="button" class="btn sm quiet danger" :disabled="apprBusy" @click="answerApproval('deny')">
                <Icon name="x" :size="12" /> Deny
              </button>
            </div>
          </div>

          <!-- Attached workspace strip (shown on blank new chat to assign workspace before starting) -->
          <div v-if="isBlankCanvas" class="ws-dock">
            <button
              type="button"
              class="ws-dock-btn"
              :class="{ active: !project }"
              aria-haspopup="menu"
              @click="workspacePickerMenu($event)"
            >
              <Icon :name="project ? 'folder' : 'chats'" :size="14" />
              <span class="truncate">{{ project ? project.name : 'No workspace' }}</span>
            </button>
            <button
              type="button"
              class="ws-dock-btn subtle"
              aria-haspopup="menu"
              @click="workspacePickerMenu($event)"
            >
              <Icon name="folder" :size="13" />
              <span>{{ project ? 'Change workspace' : 'Choose project' }}</span>
              <Icon name="down" :size="12" />
            </button>
            <span class="grow"></span>
            <button
              v-if="project && isBlankCanvas"
              type="button"
              class="ws-dock-btn subtle"
              v-tip="'Start in an isolated git worktree branch'"
              @click="openWorktreeDialog"
            >
              <Icon name="branch" :size="13" /> Worktree
            </button>
          </div>

          <div
            class="composer panel"
            :class="{ running, drag: dragOver, 'has-ws-dock': isBlankCanvas, expanded: composerExpanded, resizing: composerDragging }"
            @dragover.prevent="dragOver = true"
            @dragleave.self="dragOver = false"
            @drop.prevent="onDropFiles"
          >
            <div
              class="composer-resize"
              role="separator"
              aria-orientation="horizontal"
              aria-label="Resize message input height"
              v-tip="'Drag to resize input · Double-click to reset'"
              @pointerdown="startComposerResize"
              @dblclick.stop="resetComposerHeight"
            >
              <span class="composer-resize-pill" aria-hidden="true"></span>
            </div>
            <div v-if="codeClips.length || (props.docked && activeCodeTab && !activeCodeAlreadyAttached)" class="clip-bar">
              <div
                v-for="(c, ci) in codeClips"
                :key="c.id"
                class="code-clip"
                :class="{ ref: c.linesOnly }"
                v-tip="clipTooltip(c)"
              >
                <button type="button" class="code-clip-main" @click="jumpToClip(c)">
                  <FileIcon :name="clipFileName(c.path)" :size="13" />
                  <span class="code-clip-path truncate">{{ c.path }}</span>
                  <span class="code-clip-lines mono">{{ clipLineLabel(c) }}</span>
                </button>
                <button type="button" class="icon-btn code-clip-x" aria-label="Remove code context" @click="codeClips.splice(ci, 1)">
                  <Icon name="x" :size="11" />
                </button>
              </div>
              <button
                v-if="props.docked && activeCodeTab && !activeCodeAlreadyAttached"
                type="button"
                class="code-clip-add"
                v-tip="'Attach current open file as context (or highlight lines and press ' + kbd('mod+l') + ')'"
                @click="attachActiveCodeFile"
              >
                <Icon name="plus" :size="11" />
                <FileIcon :name="activeCodeTab.name" :size="12" />
                <span class="truncate">{{ activeCodeTab.name }}</span>
              </button>
            </div>
            <div v-if="attachments.length" class="att-bar">
              <div v-for="(a, idx) in attachments" :key="a.id" class="att-chip">
                <img v-if="a.kind === 'image'" :src="a.url" :alt="a.name" />
                <Icon v-else :name="a.kind === 'video' ? 'video' : a.kind === 'audio' ? 'audio' : 'paperclip'" :size="14" />
                <span class="truncate small">{{ a.name }}</span>
                <button type="button" class="icon-btn" aria-label="Remove attachment" @click="attachments.splice(idx, 1)"><Icon name="x" :size="12" /></button>
              </div>
            </div>
            <!-- 1-click Local Neural Voice install progress / offer right inside composer -->
            <div v-if="voiceState.installing || (localInstall?.state === 'failed' && !localPackReady)" class="live-install" :class="localInstall?.state" role="status" aria-live="polite">
              <div class="live-install-top small">
                <span v-if="voiceState.installing" class="spin sm"></span>
                <Icon v-else name="warn" :size="14" />
                <strong class="truncate">{{ localInstall?.step || 'Installing local neural voice…' }}</strong>
                <span v-if="localInstall?.detail" class="muted num">{{ localInstall.detail }}</span>
                <span class="grow"></span>
                <span v-if="voiceState.installing" class="num faint">{{ localInstall?.percent || 0 }}%</span>
                <template v-else>
                  <button type="button" class="btn sm primary" @click="enableLocalVoiceAndStart('', true)">Retry</button>
                  <button type="button" class="btn sm quiet" @click="skippedLocalOffer = true; beginLive('seat', true)">Use basic OS voice</button>
                </template>
              </div>
              <div v-if="voiceState.installing" class="live-prog-track">
                <div class="live-prog-fill" :style="{ width: Math.max(4, localInstall?.percent || 4) + '%' }"></div>
              </div>
              <p v-else-if="localInstall?.error" class="small live-install-err">{{ localInstall.error }}</p>
            </div>
            <div v-else-if="localVoiceOffer && !voiceState.liveActive" class="live-offer" role="status">
              <Icon name="sparkles" :size="15" />
              <div class="live-offer-copy grow">
                <strong class="small">Enable offline neural voice in 1 click?</strong>
                <span class="small muted">Downloads human-sounding Piper voice + Whisper speech (~225 MB, zero API keys) and starts talking immediately.</span>
              </div>
              <button type="button" class="btn sm primary" @click="enableLocalVoiceAndStart('', true)">
                <Icon name="download" :size="13" /> Enable &amp; talk
              </button>
              <button type="button" class="btn sm quiet" @click="skippedLocalOffer = true; localVoiceOffer = false; beginLive('seat', true)">
                Basic OS voice
              </button>
              <button type="button" class="icon-btn" aria-label="Dismiss" @click="localVoiceOffer = false"><Icon name="x" :size="13" /></button>
            </div>

            <!-- inline Live Voice dock inside this thread's composer -->
            <div v-if="voiceState.liveActive || live.phase === 'connecting' || live.phase === 'error' || live.pausedForIdle" class="live-dock" :class="[live.phase]" role="status" aria-live="polite">
              <div class="live-dock-main">
                <span class="voice-bars live-dock-bars" aria-hidden="true">
                  <span
                    v-for="(h, i) in liveBars"
                    :key="i"
                    :class="{ out: live.phase === 'speaking', muted: live.muted }"
                    :style="{ height: h + '%' }"
                  ></span>
                </span>
                <div class="live-dock-info">
                  <div class="live-dock-top">
                    <button type="button" class="pill sm-pill" aria-haspopup="menu" @click="liveMenu">
                      <span class="dot" :class="{ live: voiceState.liveActive && !live.muted, on: live.muted }"></span>
                      <span>{{ liveModeLabel }}</span>
                      <Icon name="down" :size="12" />
                    </button>
                    <button
                      v-if="live.voice"
                      type="button"
                      class="pill sm-pill"
                      v-tip="'Switch neural voice'"
                      aria-haspopup="menu"
                      @click="liveVoicePickerMenu"
                    >
                      <Icon name="volume" :size="12" />
                      <span class="truncate">{{ live.voice }}</span>
                      <Icon name="down" :size="12" />
                    </button>
                    <span v-if="voiceState.liveActive" class="small faint num">{{ liveElapsedText }}</span>
                    <span v-if="live.usage.totalTokens > 0" class="small faint num">
                      {{ tokens(live.usage.totalTokens) }} tok<template v-if="live.usage.cachedTokens > 0"> ({{ tokens(live.usage.cachedTokens) }} cached)</template>
                    </span>
                  </div>
                  <span class="small muted truncate">{{ liveStatusText }}</span>
                </div>
                <span class="grow"></span>
                <div class="live-dock-actions">
                  <template v-if="voiceState.liveActive">
                    <button type="button" class="btn sm" :class="{ muted: live.muted }" :aria-pressed="live.muted" @click="toggleLiveMute">
                      <Icon :name="live.muted ? 'mic-off' : 'mic'" :size="13" /> {{ live.muted ? 'Unmute' : 'Mute' }}
                    </button>
                    <button v-if="live.phase === 'speaking' || live.phase === 'thinking'" type="button" class="btn sm" @click="interruptLive">
                      <Icon name="stop" :size="12" /> Interrupt
                    </button>
                    <button type="button" class="btn sm live-end-btn" @click="stopLiveSession()">
                      <Icon name="phone-off" :size="13" /> End
                    </button>
                  </template>
                  <template v-else>
                    <button type="button" class="btn sm primary" :disabled="live.phase === 'connecting'" @click="toggleQuickLive">
                      <span v-if="live.phase === 'connecting'" class="spin sm"></span>
                      <Icon v-else name="audio-lines" :size="13" /> Reconnect
                    </button>
                    <button type="button" class="icon-btn" aria-label="Dismiss" @click="stopLiveSession()"><Icon name="x" :size="14" /></button>
                  </template>
                </div>
              </div>
              <div v-if="live.error" class="live-dock-err small" role="alert">
                <Icon name="warn" :size="13" />
                <span class="grow">{{ live.error }}</span>
                <button type="button" class="btn sm quiet" @click="openSettings('voice')">Voice settings</button>
              </div>
            </div>

            <!-- single-shot dictation strip -->
            <div v-else-if="voiceState.dictating || voiceState.transcribing" class="voice-strip" role="status" aria-live="polite">
              <span class="voice-bars" aria-hidden="true">
                <span v-for="(h, i) in voiceBars" :key="i" :style="{ height: h + '%' }"></span>
              </span>
              <span class="voice-strip-text truncate small">
                <template v-if="voiceState.transcribing">Transcribing speech…</template>
                <template v-else>{{ voiceState.interimText || 'Listening… click Done or press Alt+M to finish' }}</template>
              </span>
              <span class="grow"></span>
              <button v-if="voiceState.dictating" type="button" class="btn sm primary" @click="toggleDictation"><Icon name="check" :size="12" /> Done</button>
              <button v-if="voiceState.dictating" type="button" class="btn sm quiet" @click="cancelDictation">Cancel</button>
            </div>
            <div
              ref="composerWrap"
              class="composer-input-wrap"
              :class="{ 'has-ghost': !!ghostSuffix, 'has-expand-btn': showComposerExpandBtn }"
            >
              <div v-if="ghostSuffix" class="ghost-layer" aria-hidden="true">
                <span class="ghost-typed">{{ text }}</span><span class="ghost-suffix">{{ ghostSuffix }}</span><button
                  type="button"
                  class="ghost-tab"
                  tabindex="-1"
                  :title="`Accept suggestion (Tab) · ${prediction?.provider || 'ai'}${prediction?.latency_ms ? ' · ' + prediction.latency_ms + 'ms' : ''}`"
                  @mousedown.prevent="acceptPrediction()"
                >Tab</button><button
                  type="button"
                  class="ghost-dismiss"
                  tabindex="-1"
                  title="Dismiss suggestion (Esc)"
                  @mousedown.prevent="dismissPrediction(true)"
                >×</button>
              </div>
              <textarea
                ref="input"
                v-model="text"
                rows="1"
                :placeholder="ghostSuffix ? '' : live.activeMode === 'gemini' || live.activeMode === 'openai' ? 'Speak aloud, or type a note…' : running ? 'Steer now (Enter), queue (Alt+Enter), or /btw <question>…' : 'Ask anything, / for actions'"
                aria-label="Message"
                @input="autosize"
                @keydown="onKey"
                @paste="onPaste"
              ></textarea>
              <button
                type="button"
                class="composer-expand"
                :class="{ visible: showComposerExpandBtn, on: composerExpanded }"
                v-tip="composerExpanded ? 'Collapse input' : composerManualH > 0 ? 'Expand input (or double-click top edge to reset)' : 'Expand input'"
                :aria-label="composerExpanded ? 'Collapse message input' : 'Expand message input'"
                :aria-pressed="composerExpanded"
                @click="toggleComposerExpand"
              >
                <Icon :name="composerExpanded ? 'minimize' : 'maximize'" :size="13" />
              </button>
            </div>
            <input ref="fileInput" type="file" multiple hidden accept="image/*,video/*,audio/*,.pdf,.html,.svg,.txt,.md,.json,.csv" @change="onPickFiles" />
            <div class="controls">
              <div class="ctrl-left">
                <button
                  type="button"
                  v-tip="'Attach files, generate images, skills & slash commands'"
                  class="c-icon"
                  :disabled="uploading"
                  aria-haspopup="menu"
                  aria-label="Attach files, generate images, or run skills"
                  @click="composerPlusMenu"
                >
                  <span v-if="uploading" class="spin sm"></span>
                  <Icon v-else name="plus" :size="16" />
                </button>
                <button
                  type="button"
                  v-tip="modelTriggerTip"
                  class="c-ghost c-model"
                  :class="{ smart: isSmartTier }"
                  :disabled="!seat"
                  aria-haspopup="menu"
                  @click="unifiedModelMenu"
                >
                  <Icon :name="isSmartTier ? 'bolt' : 'sparkles'" :size="14" class="c-model-ico" />
                  <span class="c-model-name truncate">{{ modelLabel }}</span>
                  <span v-if="modelSecondaryLabel" class="c-model-sub truncate">{{ modelSecondaryLabel }}</span>
                  <Icon name="down" :size="12" class="c-chev" />
                </button>
              </div>
              <div class="ctrl-right">
                <div v-if="isAgent" class="perm-wrap">
                  <button
                    type="button"
                    class="c-ghost c-perm"
                    :class="{ risky: mode === 'turbo', smart: mode === 'review' }"
                    aria-haspopup="menu"
                    :aria-expanded="permPopoverOpen"
                    v-tip="'Local Permissions — ' + modeMeta.label"
                    @click="togglePermPopover"
                  >
                    <Icon :name="modeMeta.icon" :size="14" />
                    <span class="c-perm-lbl">{{ shortModeLabel }}</span>
                    <Icon name="down" :size="11" class="c-chev" />
                  </button>
                  <Transition name="rise">
                    <div v-if="permPopoverOpen" class="perm-pop panel" role="menu" aria-label="Local Permissions">
                      <div class="perm-pop-head small muted">Local Permissions</div>
                      <button
                        v-for="opt in PERMISSION_MODES"
                        :key="opt.id"
                        type="button"
                        role="menuitemradio"
                        class="perm-opt"
                        :class="{ on: mode === opt.id, risky: opt.risky }"
                        :aria-checked="mode === opt.id"
                        @click="pickPermissionMode(opt.id)"
                      >
                        <Icon :name="opt.icon" :size="15" class="perm-opt-ico" />
                        <span class="perm-opt-body">
                          <span class="perm-opt-top">
                            <strong>{{ opt.label }}</strong>
                            <span v-if="opt.id === state.permissions.default_mode" class="perm-from-badge">From settings</span>
                          </span>
                          <span class="perm-opt-desc small muted">{{ opt.desc }}</span>
                        </span>
                        <Icon v-if="mode === opt.id" name="check" :size="14" class="perm-opt-chk" />
                      </button>
                      <div class="perm-pop-foot">
                        <button
                          type="button"
                          class="perm-foot-btn small muted"
                          @click="permPopoverOpen = false; openSettings('guardrails')"
                        >
                          <Icon name="sliders" :size="12" />
                          Default policy &amp; allowlist ({{ state.permissions.rules.length }})…
                        </button>
                      </div>
                    </div>
                  </Transition>
                </div>
                <button
                  type="button"
                  v-tip="(voiceState.dictating ? 'Finish dictation  ' : 'Dictate message  ') + kbd('alt+m')"
                  class="c-icon voice-mic-btn"
                  :class="{ active: voiceState.dictating, busy: voiceState.transcribing }"
                  :aria-label="voiceState.dictating ? 'Finish dictation' : 'Dictate message'"
                  :aria-pressed="voiceState.dictating"
                  :disabled="voiceState.transcribing"
                  @click="toggleDictation"
                >
                  <span v-if="voiceState.transcribing" class="spin sm"></span>
                  <Icon v-else :name="voiceState.dictating ? 'mic-off' : 'mic'" :size="15" />
                </button>
                <div
                  v-if="hasDraft"
                  class="send-wrap"
                  @mouseenter="openSendPopHover"
                  @mouseleave="scheduleCloseSendPop"
                  @focusin="openSendPopNow"
                  @focusout="onSendWrapFocusOut"
                  @keydown.esc.stop="closeSendPopNow"
                >
                  <Transition name="rise">
                    <div
                      v-if="sendPopOpen"
                      class="send-pop panel"
                      role="menu"
                      :aria-label="running ? 'Steer or queue options' : 'Send options'"
                    >
                      <template v-if="running">
                        <button
                          type="button"
                          role="menuitem"
                          class="send-pop-row"
                          :disabled="steering || queueing"
                          @click="send('steer')"
                        >
                          <span>{{ steerMode === 'live' ? 'Steer live' : 'Steer now' }}</span>
                          <span class="send-keys"><kbd class="send-kbd">↵</kbd></span>
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          class="send-pop-row"
                          :disabled="queueing || steering"
                          @click="send('queue')"
                        >
                          <span>Queue for next turn</span>
                          <span class="send-keys">
                            <kbd class="send-kbd">{{ altKeyCap }}</kbd>
                            <kbd class="send-kbd">↵</kbd>
                          </span>
                        </button>
                        <button
                          v-if="canForkSend"
                          type="button"
                          role="menuitem"
                          class="send-pop-row"
                          :disabled="sending || steering || queueing"
                          @click="send('fork')"
                        >
                          <span>Send in a forked thread</span>
                          <span class="send-keys">
                            <kbd class="send-kbd">{{ MOD }}</kbd>
                            <kbd class="send-kbd">{{ altKeyCap }}</kbd>
                            <kbd class="send-kbd">↵</kbd>
                          </span>
                        </button>
                      </template>
                      <template v-else>
                        <button
                          type="button"
                          role="menuitem"
                          class="send-pop-row"
                          :disabled="sending || !seat"
                          @click="send('steer')"
                        >
                          <span>Send</span>
                          <span class="send-keys"><kbd class="send-kbd">↵</kbd></span>
                        </button>
                        <button
                          v-if="canForkSend"
                          type="button"
                          role="menuitem"
                          class="send-pop-row"
                          :disabled="sending || !seat"
                          @click="send('fork')"
                        >
                          <span>Send in a forked thread</span>
                          <span class="send-keys">
                            <kbd class="send-kbd">{{ MOD }}</kbd>
                            <kbd class="send-kbd">{{ altKeyCap }}</kbd>
                            <kbd class="send-kbd">↵</kbd>
                          </span>
                        </button>
                      </template>
                    </div>
                  </Transition>
                  <button
                    type="button"
                    class="c-orb send"
                    :class="{ busy: sending || steering || queueing, steer: running }"
                    :disabled="running ? steering || queueing : sending || !seat"
                    :aria-label="running ? 'Steer running turn' : 'Send message'"
                    @click="send('steer')"
                  >
                    <span v-if="sending || steering || queueing" class="spin sm"></span>
                    <Icon v-else name="arrow-up" :size="15" />
                  </button>
                </div>
                <button
                  v-if="running"
                  type="button"
                  v-tip="'Stop current turn  Esc'"
                  class="c-orb stop"
                  :class="{ busy: stopping }"
                  :disabled="stopping"
                  aria-label="Stop"
                  @click="stop"
                >
                  <span v-if="stopping" class="spin sm"></span>
                  <Icon v-else name="stop" :size="11" />
                </button>
                <button
                  v-else-if="!hasDraft"
                  type="button"
                  v-tip="'Live Voice  ' + kbd('alt+v')"
                  class="c-orb voice"
                  :class="{ active: voiceState.liveActive }"
                  aria-haspopup="menu"
                  :aria-pressed="voiceState.liveActive"
                  aria-label="Live Voice"
                  @click="liveMenu"
                >
                  <Icon name="audio-lines" :size="15" />
                </button>
              </div>
            </div>
          </div>
          </div>

          <!-- Starter prompt chips under centered blank composer -->
          <div v-if="isBlankCanvas && !thread?.seed" class="starter-pills">
            <button v-for="s in activeStarters" :key="s.label" type="button" class="starter-pill" @click="useStarter(s.prompt)">
              {{ s.label }}
            </button>
          </div>

          <p v-if="!usableSeats.length" class="small warn-text">
            No agent CLI was found on this machine. <a href="#settings/seats" @click.prevent="openSettings('seats')">Check seats</a>
          </p>
          <p v-else-if="mode === 'turbo' && isAgent" class="small warn-text">Turbo lets the agent run any command without asking. Use it only in folders you can restore.</p>
        </div>
      </footer>
    </section>

    <!-- New Git Worktree Thread native <dialog> -->
    <dialog ref="wtDlg" class="wt-dlg" closedby="any" aria-labelledby="wt-title">
      <div class="wt-head">
        <h1 id="wt-title">New thread in isolated git worktree</h1>
        <button type="button" class="icon-btn" aria-label="Close" @click="wtDlg?.close()"><Icon name="x" :size="16" /></button>
      </div>
      <div class="wt-body">
        <p class="small muted">Creates a sibling git worktree on its own branch so this thread can edit, build, and test in parallel without touching your main checkout.</p>
        <label class="small">Branch name</label>
        <input v-model="wtBranch" class="field mono" placeholder="feature/my-task" autofocus @keydown.enter="createWorktreeThread" />
        <label class="small">Base branch or commit (optional)</label>
        <input v-model="wtBase" class="field mono" placeholder="main (leave blank for current HEAD)" @keydown.enter="createWorktreeThread" />
        <div class="wt-foot">
          <button type="button" class="btn quiet" @click="wtDlg?.close()">Cancel</button>
          <button type="button" class="btn primary" :disabled="!wtBranch.trim() || wtBusy" :class="{ busy: wtBusy }" @click="createWorktreeThread">
            <span v-if="wtBusy" class="spin"></span>Create worktree thread
          </button>
        </div>
      </div>
    </dialog>
  </div>
</template>

<style scoped>
.ws {
  container: ws / inline-size;
  --side: 268px;
  position: relative;
  display: flex;
  height: 100%;
  min-width: 0;
  overflow: hidden;
}
.ws.side-closed {
  --side: 0px;
}
.ws.side-dragging {
  user-select: none;
}
.grow {
  flex: 1;
}

/* sidebar */
.side {
  position: relative;
  flex: none;
  width: min(var(--side), 38cqi);
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  background: var(--surface);
  border-right: 1px solid var(--line);
  transition:
    width var(--panel-dur) var(--panel-ease),
    border-right-color var(--panel-dur) var(--panel-ease);
}
.ws.side-dragging .side,
.ws.side-dragging .side-inner {
  transition: none;
}
.side-closed .side {
  border-right-color: transparent;
}
.ws-resize {
  position: relative;
  flex: none;
  width: 7px;
  margin: 0 -4px 0 -3px;
  z-index: 25;
  cursor: col-resize;
}
.ws-resize:hover,
.ws-resize:focus-visible,
.ws.side-dragging .ws-resize {
  background: color-mix(in srgb, var(--accent) 45%, transparent);
  outline: 0;
}
.side-inner {
  display: flex;
  flex-direction: column;
  gap: 8px;
  width: min(var(--side), 38cqi);
  max-width: 100%;
  min-width: 0;
  height: 100%;
  padding: 12px 10px;
  opacity: 1;
  transform: translateX(0);
  transition:
    opacity var(--panel-dur) var(--panel-ease),
    transform var(--panel-dur) var(--panel-ease);
}
.side-closed .side-inner {
  opacity: 0;
  transform: translateX(-10px);
}
.side-top {
  display: flex;
  align-items: center;
  gap: 6px;
}
.new-chat-btn {
  height: 34px;
  justify-content: flex-start;
  padding: 0 11px;
  gap: 8px;
  background: var(--raised);
  border-color: var(--line);
  font-weight: 600;
}
.new-chat-btn:hover {
  border-color: var(--line-strong);
  background: var(--hover);
}
.side-add-btn {
  width: 34px;
  height: 34px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--raised);
  flex: none;
}
.side-add-btn:hover {
  border-color: var(--line-strong);
  background: var(--hover);
}
.side-tools {
  display: flex;
  align-items: center;
  gap: 6px;
}
.filter {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 4px 0 9px;
  border-radius: var(--r-md);
  background: var(--sunken);
  color: var(--ink-3);
}
.filter input {
  flex: 1;
  min-width: 0;
  border: 0;
  outline: 0;
  background: transparent;
  color: var(--ink);
  font-size: 12.5px;
}
.filter:focus-within {
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--accent) 45%, transparent);
}
.filter .icon-btn {
  width: 22px;
  height: 22px;
}
.threads {
  position: relative;
  flex: 1;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin: 0 -4px;
  padding: 0 4px 12px;
}
.side-sec {
  display: flex;
  flex-direction: column;
  gap: 1px;
  margin-top: 8px;
}
.side-sec:first-child {
  margin-top: 2px;
}
.sec-head {
  display: flex;
  align-items: center;
  gap: 5px;
  width: 100%;
  padding: 4px 8px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: var(--ink-3);
  font: inherit;
  font-size: 11.5px;
  font-weight: 600;
  letter-spacing: 0.01em;
  text-align: left;
  cursor: pointer;
}
.sec-head:not(.static):hover {
  color: var(--ink-2);
  background: var(--hover);
}
.sec-head.static {
  cursor: default;
}
.sec-chev {
  transition: transform var(--t-fast) var(--ease-out);
}
.sec-chev.open {
  transform: rotate(90deg);
}
.sec-add {
  width: 20px;
  height: 20px;
  color: var(--ink-3);
}
.sec-add:hover {
  color: var(--ink);
  background: var(--hover);
}
.proj-group {
  display: flex;
  flex-direction: column;
  gap: 1px;
  margin-top: 2px;
}
.proj-row {
  position: relative;
  display: flex;
  align-items: center;
  border-radius: var(--r-md);
  transition: background-color var(--t-fast) ease;
}
.proj-row:hover {
  background: var(--hover);
}
.proj-row.active {
  background: var(--selected);
}
.proj-main {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  min-width: 0;
  height: 31px;
  padding: 0 8px;
  border: 0;
  background: transparent;
  color: var(--ink);
  font: inherit;
  font-size: 13px;
  font-weight: 600;
  text-align: left;
  cursor: pointer;
}
.proj-row:hover .proj-main {
  padding-right: 76px;
}
.proj-ic {
  color: var(--ink-3);
  flex: none;
}
.proj-ic.pinned {
  color: var(--accent-strong);
}
.proj-live {
  width: 6px;
  height: 6px;
  flex: none;
}
.proj-cnt {
  margin-left: auto;
  font-size: 11px;
  color: var(--ink-3);
  font-weight: 500;
}
.proj-row:hover .proj-cnt {
  display: none;
}
.row-acts,
.th-acts {
  position: absolute;
  right: 4px;
  top: 50%;
  translate: 0 -50%;
  display: flex;
  align-items: center;
  gap: 1px;
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--t-fast) ease;
}
.proj-row:hover .row-acts,
.proj-row:focus-within .row-acts,
.th:hover .th-acts,
.th:focus-within .th-acts {
  opacity: 1;
  pointer-events: auto;
}
.row-act,
.th-act {
  width: 22px;
  height: 22px;
  color: var(--ink-3);
}
.row-act:hover,
.th-act:hover {
  color: var(--ink);
  background: var(--line);
}
.row-act.pinned,
.th-act.pinned {
  color: var(--accent-strong);
}
.proj-threads {
  display: flex;
  flex-direction: column;
  gap: 1px;
  margin-bottom: 4px;
}
.show-more-btn,
.proj-empty-btn {
  display: block;
  width: 100%;
  padding: 5px 10px 5px 28px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: var(--ink-3);
  font: inherit;
  font-size: 12px;
  text-align: left;
  cursor: pointer;
}
.show-more-btn:hover,
.proj-empty-btn:hover {
  color: var(--ink);
  background: var(--hover);
}
.add-first-proj {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 8px 10px;
  border: 1px dashed var(--line-strong);
  border-radius: var(--r-md);
  background: transparent;
  color: var(--ink-2);
  font: inherit;
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
}
.add-first-proj:hover {
  border-color: var(--accent);
  color: var(--ink);
  background: var(--hover);
}
.th {
  position: relative;
  border-radius: var(--r-md);
  transition: background-color var(--t-fast) ease;
}
.th:hover {
  background: var(--hover);
}
.th.current {
  background: var(--selected);
}
.th::before {
  content: '';
  position: absolute;
  left: 0;
  top: 7px;
  bottom: 7px;
  width: 3px;
  border-radius: 2px;
  background: var(--accent);
  transform: scaleY(0);
  transition: transform var(--t-med) var(--ease-spring);
}
.th.current::before {
  transform: scaleY(1);
}
.th-main {
  display: grid;
  grid-template-columns: 8px minmax(0, 1fr);
  gap: 1px 8px;
  align-items: center;
  width: 100%;
  padding: 6px 26px 6px 10px;
  border: 0;
  background: transparent;
  text-align: left;
  cursor: pointer;
}
.th-main.single {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 30px;
  padding: 0 26px 0 10px;
}
.th.nested .th-main.single {
  padding-left: 28px;
}
.th:hover .th-main {
  padding-right: 52px;
}
.th-ic {
  color: var(--ink-3);
  flex: none;
}
.th-ic.wt,
.th-wt-ic {
  color: var(--series-1);
}
.th-wt-ic {
  position: absolute;
  right: 8px;
  top: 50%;
  translate: 0 -50%;
  pointer-events: none;
}
.th:hover .th-wt-ic {
  opacity: 0;
}
.th-title {
  font-weight: 500;
  font-size: 13px;
  color: var(--ink);
}
.th.current .th-title {
  font-weight: 600;
}
.th-meta {
  grid-column: 2;
  font-size: 11.5px;
}
.rename {
  width: 100%;
  margin: 4px 0;
}
.th-sk {
  display: grid;
  gap: 7px;
  padding: 10px 10px 9px 26px;
}
.sk.thin {
  height: 9px;
}
.hint {
  padding: 10px;
}

/* centre */
.center {
  container: ws-center / inline-size;
  flex: 1;
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  height: 100%;
  overflow: hidden;
}
.center.center-blank {
  justify-content: center;
  padding-bottom: 7vh;
}
.blank-hero {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
  padding: 0 20px 18px;
  text-align: center;
}
.blank-hero h1 {
  font-size: 26px;
  font-weight: 700;
  letter-spacing: -0.02em;
  max-width: 28ch;
}
.blank-seed {
  width: 100%;
  max-width: 720px;
  text-align: left;
  margin-top: 8px;
}
.bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 16px;
  padding: 6px 18px 6px 14px;
  border-bottom: 1px solid var(--line);
  min-height: 40px;
}
.bar-title {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 220px;
}
.bar-title h2 {
  font-size: 15px;
  font-variation-settings: 'wdth' 100;
}
.bar-right {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: 8px 12px;
  min-width: 0;
}
.btn.quiet.on {
  background: var(--selected);
  color: var(--ink);
}
.stream-wrap {
  position: relative;
  flex: 1;
  min-height: 0;
}
.stream {
  height: 100%;
  overflow-y: auto;
  scrollbar-gutter: stable;
  padding: 22px 20px 12px;
}
.col {
  max-width: 820px;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.jump {
  position: absolute;
  left: 50%;
  bottom: 10px;
  translate: -50% 0;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 12px;
  border: 1px solid var(--line-strong);
  border-radius: 15px;
  background: var(--raised);
  box-shadow: var(--shadow);
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
}
.jump:hover {
  border-color: var(--ink-3);
}
.sk-thread {
  display: grid;
  gap: 12px;
  padding-top: 8px;
}
.sk-thread .u {
  justify-self: end;
  border-radius: 14px 14px 4px 14px;
}
.blank {
  margin: 8vh 0 0;
  display: grid;
  gap: 8px;
  max-width: 62ch;
}
.blank h2 {
  font-size: 22px;
}
.starters {
  display: grid;
  gap: 6px;
  margin-top: 14px;
}
.starter {
  display: grid;
  gap: 2px;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--surface);
  text-align: left;
  cursor: pointer;
  transition:
    border-color var(--t-fast) ease,
    background-color var(--t-fast) ease,
    transform var(--t-fast) ease;
}
.starter:hover {
  border-color: var(--line-strong);
  background: var(--raised);
  transform: translateX(2px);
}
.welcome {
  margin: 12vh auto 0;
  max-width: 580px;
  padding: 0 24px;
  display: grid;
  gap: 14px;
  justify-items: start;
}
.lockup {
  display: flex;
  align-items: center;
  gap: 14px;
  margin-bottom: 10px;
}
/* The wordmark: heavy, wide grotesque, set tight, as in the brand sheet. */
.wordmark {
  font-size: 34px;
  font-weight: 900;
  font-variation-settings: 'wdth' 125;
  letter-spacing: -0.035em;
  text-transform: uppercase;
  line-height: 1;
  /* starts as the start-up mark fades, so the lockup completes in one movement */
  animation: wordmark-in 520ms var(--ease-out) 640ms both;
}
@keyframes wordmark-in {
  from {
    opacity: 0;
    transform: translateX(-10px);
  }
}
.seat-line {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.welcome-cta {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 6px;
}
.btn.lg {
  height: 38px;
  padding: 0 16px;
  font-size: 14px;
}

.user {
  align-self: flex-end;
  max-width: 86%;
  display: grid;
  gap: 5px;
  justify-items: end;
  margin-top: 8px;
}
.bubble {
  padding: 9px 13px;
  border-radius: 14px 14px 4px 14px;
  border: 1px solid var(--user-bubble-line);
  background: var(--user-bubble);
  color: var(--user-bubble-ink);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.bubble::selection {
  background: var(--accent);
  color: var(--on-accent);
}
.user-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  justify-content: flex-end;
}
.route-note {
  color: var(--ink-2);
  max-width: 60ch;
  text-align: right;
}
.route-note.held {
  color: var(--warn);
}
.asst {
  position: relative;
  padding-right: 62px;
  overflow-wrap: anywhere;
}
.asst-actions {
  position: absolute;
  top: -4px;
  right: 0;
  display: flex;
  gap: 2px;
  opacity: 0;
  transition: opacity var(--t-fast) ease;
}
.asst:hover .asst-actions,
.asst-actions:focus-within {
  opacity: 1;
}
.caret {
  display: inline-block;
  width: 7px;
  height: 15px;
  background: var(--accent);
  vertical-align: text-bottom;
  clip-path: polygon(0 0, 100% 0, 78% 100%, 22% 100%);
  animation: pulse 1s steps(2) infinite;
}
.seed summary {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  cursor: pointer;
  color: var(--ink-2);
  font-size: 12.5px;
  font-weight: 600;
  list-style: none;
}
.twist {
  color: var(--ink-3);
  flex: none;
  transition: transform var(--t-med) var(--ease-out);
}
.twist.open {
  transform: rotate(90deg);
}
/* Live auto-expanding Train of Thought card */
.think-card {
  display: flex;
  flex-direction: column;
  min-width: 0;
  border-radius: var(--r-md);
  border: 1px solid transparent;
  transition:
    border-color var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.think-card.open {
  border-color: var(--line);
  background: color-mix(in srgb, var(--surface) 72%, transparent);
}
.think-card.live {
  border-color: color-mix(in srgb, var(--accent) 42%, var(--line));
  background: color-mix(in srgb, var(--accent) 5%, var(--surface));
}
.think-head-row {
  display: flex;
  align-items: center;
  gap: 4px;
  min-width: 0;
}
.think-head {
  flex: 1 1 0;
  min-width: 0;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink-2);
  font-size: 12.5px;
  font-weight: 600;
  text-align: left;
  cursor: pointer;
  transition: background-color var(--t-fast) ease, color var(--t-fast) ease;
}
.think-head:hover {
  background: var(--hover);
  color: var(--ink);
}
.think-ic {
  flex: none;
  color: var(--ink-3);
}
.think-card.live .think-ic {
  color: var(--accent-strong);
  animation: pulse 1.4s ease-in-out infinite;
}
.think-lbl {
  flex: none;
}
.think-dur {
  flex: none;
  color: var(--ink-3);
  font-weight: 500;
}
.think-preview {
  flex: 1 1 0;
  min-width: 0;
  color: var(--ink-3);
  font-weight: 400;
  font-size: 12px;
}
.think-copy {
  flex: none;
  width: 24px;
  height: 24px;
  margin-right: 4px;
  color: var(--ink-3);
}
.think-body {
  padding: 6px 12px 10px 14px;
  margin: 0 8px 8px 10px;
  border-left: 2px solid var(--line-strong);
  color: var(--ink-2);
  font-size: 13px;
  line-height: 1.55;
  overflow-wrap: anywhere;
  min-width: 0;
}
.think-body.live {
  border-left-color: var(--accent);
  max-height: 240px;
  overflow-y: auto;
  overscroll-behavior: contain;
}
.think-body :deep(p) {
  margin: 0 0 6px;
}
.think-body :deep(p:last-child) {
  margin-bottom: 0;
}
.think-body :deep(ul),
.think-body :deep(ol) {
  margin: 4px 0 6px;
  padding-left: 18px;
}
.think-body :deep(h1),
.think-body :deep(h2),
.think-body :deep(h3),
.think-body :deep(h4) {
  font-size: 13px;
  font-weight: 700;
  margin: 6px 0 4px;
  color: var(--ink);
}
.think-body :deep(code) {
  font-size: 12px;
}
.seed {
  padding: 12px 14px;
  display: grid;
  gap: 10px;
}

.tools {
  background: var(--surface);
  overflow: hidden;
}
.tool + .tool {
  border-top: 1px solid var(--line);
}
.tool-row {
  display: grid;
  grid-template-columns: 12px auto minmax(0, 1fr) auto 14px;
  align-items: center;
  gap: 9px;
  width: 100%;
  padding: 6px 10px 6px 12px;
  border: 0;
  background: transparent;
  text-align: left;
  cursor: pointer;
  transition: background-color var(--t-fast) ease;
}
.tool-row:hover {
  background: var(--hover);
}
.st {
  width: 8px;
  height: 8px;
  margin: 0 2px;
  border-radius: 2px;
  background: var(--ink-3);
}
.st.ok {
  background: var(--good);
}
.st.error {
  background: var(--bad);
}
.st-spin {
  width: 12px;
  height: 12px;
  border-width: 2px;
  color: var(--accent);
}
.tname {
  font-weight: 700;
  font-size: 12.5px;
}
.tsum {
  color: var(--ink-2);
  font-size: 12px;
}
.ttok {
  color: var(--ink-3);
}
.ttok.heavy {
  color: var(--warn);
  font-weight: 700;
}
/* open and close by animating the row track, so the height is never guessed */
.tool-fold {
  display: grid;
  grid-template-rows: 1fr;
}
.tool-fold > .tool-body {
  min-height: 0;
  overflow: hidden;
}
.expand-enter-active,
.expand-leave-active {
  transition:
    grid-template-rows var(--t-med) var(--ease-out),
    opacity var(--t-med) ease;
}
.expand-enter-from,
.expand-leave-to {
  grid-template-rows: 0fr;
  opacity: 0;
}
.tool-body {
  padding: 0 12px 0 33px;
  display: grid;
  gap: 6px;
}
.tool-body > :first-child {
  margin-top: 2px;
}
.tool-body > :last-child {
  margin-bottom: 10px;
}
.tool-body pre {
  margin: 0;
  padding: 8px 10px;
  background: var(--code-bg);
  border-radius: var(--r-sm);
  max-height: 320px;
  overflow: auto;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  font-size: 12px;
}
.tool-body .tin {
  color: var(--ink-2);
}
.tools-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 5px 12px;
  border-top: 1px solid var(--line);
  background: var(--sunken);
}
.work-foot-min {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 7px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink-3);
  font: inherit;
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
}
.work-foot-min:hover {
  background: var(--hover);
  color: var(--ink);
}

/* Collapsible agent work activity drawer (tools + interleaved thoughts) */
.act-ctl {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}
.act-mode-btn {
  color: var(--ink-2);
}
.act-fold-btn {
  width: 26px;
  height: 26px;
  color: var(--ink-3);
}
.act-fold-btn:hover {
  color: var(--ink);
}
.work-group {
  background: color-mix(in srgb, var(--surface) 78%, transparent);
  border-color: var(--line);
  overflow: hidden;
  transition:
    border-color var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.work-group.open {
  background: var(--surface);
}
.work-group.live {
  border-color: color-mix(in srgb, var(--accent) 42%, var(--line));
}
.work-group.clean {
  background: transparent;
  border-color: color-mix(in srgb, var(--line) 70%, transparent);
  border-style: dashed;
}
.work-head {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  min-height: 32px;
  padding: 5px 10px 5px 12px;
  border: 0;
  background: transparent;
  color: var(--ink-2);
  font: inherit;
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.work-head:hover {
  background: var(--hover);
  color: var(--ink);
}
.work-head:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}
.work-group.open > .work-head {
  border-bottom: 1px solid var(--line);
  background: color-mix(in srgb, var(--sunken) 65%, transparent);
}
.work-headline {
  flex: none;
  font-weight: 600;
  color: var(--ink);
  white-space: nowrap;
}
.work-group.clean .work-headline {
  font-weight: 500;
  color: var(--ink-2);
}
.work-err-badge {
  flex: none;
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--bad-wash);
  color: var(--bad);
  font-weight: 600;
  font-size: 11px;
}
.work-preview {
  flex: 1 1 80px;
  min-width: 0;
  color: var(--ink-3);
  font-size: 11.5px;
}
.work-toggle-lbl {
  flex: none;
  color: var(--ink-3);
  font-weight: 500;
  opacity: 0;
  transition: opacity var(--t-fast) ease;
}
.work-head:hover .work-toggle-lbl,
.work-head:focus-visible .work-toggle-lbl,
.work-group.open > .work-head .work-toggle-lbl {
  opacity: 1;
}
.work-fold {
  display: grid;
  grid-template-rows: 1fr;
}
.work-fold > .work-body {
  min-height: 0;
  overflow: hidden;
}
.work-body > .tool,
.work-body > .work-think {
  border-top: 1px solid var(--line);
}
.work-body > :first-child {
  border-top: 0;
}
.work-think {
  background: color-mix(in srgb, var(--sunken) 40%, transparent);
}
.work-think-head {
  padding: 5px 10px 5px 12px;
  border-radius: 0;
}
@media (prefers-reduced-motion: reduce) {
  .expand-enter-active,
  .expand-leave-active,
  .twist {
    transition: none !important;
  }
}
.status {
  text-align: center;
}
.err {
  display: flex;
  gap: 8px;
  align-items: flex-start;
  padding: 9px 12px;
  border-radius: var(--r-md);
  background: var(--bad-wash);
  color: var(--bad);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.err .icon {
  margin-top: 3px;
}
.stopped {
  display: flex;
  align-items: center;
  gap: 7px;
  color: var(--ink-2);
  font-weight: 600;
}
.turn {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 14px;
  color: var(--ink-3);
  padding-bottom: 10px;
  border-bottom: 1px dashed var(--line);
}
.compact-btn {
  position: relative;
}
.compact-btn.hot {
  border-color: color-mix(in srgb, var(--warn) 55%, var(--line-strong));
  color: var(--ink);
}
.compact-dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: var(--warn);
  flex: none;
}
/* Claude/Codex-style inline compaction divider */
.compact-div {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin: 4px 0;
}
.compact-line {
  display: flex;
  align-items: center;
  gap: 10px;
}
.compact-rule {
  flex: 1 1 0;
  height: 1px;
  background: var(--line);
}
.compact-pill {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 100%;
  padding: 3px 10px;
  border: 1px solid var(--line);
  border-radius: 999px;
  background: color-mix(in srgb, var(--surface) 75%, transparent);
  color: var(--ink-2);
  font: inherit;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    border-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.compact-pill:hover {
  background: var(--hover);
  border-color: var(--line-strong);
  color: var(--ink);
}
.compact-tok {
  color: var(--ink-3);
  font-size: 11.5px;
}
.compact-mem {
  color: var(--ink-3);
  font-size: 11.5px;
}
.compact-fold {
  display: grid;
  grid-template-rows: 1fr;
}
.compact-fold > .compact-body {
  min-height: 0;
  overflow: hidden;
}
.compact-body {
  padding: 10px 14px;
  font-size: 13px;
  color: var(--ink-2);
  background: color-mix(in srgb, var(--surface) 82%, transparent);
}
.compact-body-head {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 8px;
  padding-bottom: 6px;
  border-bottom: 1px solid var(--line);
}
.handoff {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding: 12px 14px;
  border-color: var(--accent);
  background: var(--accent-wash);
}
.working-card {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  min-width: 0;
  padding: 8px 11px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--surface) 88%, transparent);
  color: var(--ink-2);
  font-size: 13px;
}
.wk-left {
  display: flex;
  align-items: center;
  gap: 10px;
  flex: 1 1 0;
  min-width: 0;
}
.wk-copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1 1 0;
  min-width: 0;
}
.wk-top {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px 8px;
  min-width: 0;
}
.working-what {
  font-weight: 600;
  color: var(--ink);
}
.wk-steps {
  color: var(--ink-3);
}
.wk-detail {
  font-size: 12px;
  color: var(--ink-3);
  min-width: 0;
}
.wk-detail.thought {
  font-style: italic;
}
.wk-right {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
}
.wk-toggle {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 24px;
  padding: 0 8px;
  border: 1px solid var(--line);
  border-radius: 999px;
  background: transparent;
  color: var(--ink-3);
  font: inherit;
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  transition:
    border-color var(--t-fast) ease,
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.wk-toggle:hover {
  border-color: var(--ink-3);
  color: var(--ink);
}
.wk-toggle.on {
  border-color: color-mix(in srgb, var(--accent) 45%, var(--line));
  background: var(--accent-wash);
  color: var(--accent-strong);
}

.composer-wrap {
  padding: 4px 16px 12px;
  overflow: visible;
  min-width: 0;
  scrollbar-gutter: stable;
}
.composer-wrap.centered {
  padding: 0 20px 14px;
}
.ws.docked .composer-wrap {
  padding: 4px 10px 10px;
}
.composer-wrap.centered .col {
  max-width: 740px;
}
.composer-wrap .col {
  gap: 6px;
  min-width: 0;
}
.composer-stack {
  display: flex;
  flex-direction: column;
  min-width: 0;
}
/* Codex-style workspace strip docked seamlessly onto the composer */
.ws-dock {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 2px 4px;
  min-width: 0;
  padding: 5px 8px 11px;
  margin-bottom: -8px;
  border: 1px solid var(--line);
  border-bottom: 0;
  border-radius: 18px 18px 0 0;
  background: var(--surface);
}
.ws-dock-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 26px;
  min-width: 0;
  max-width: min(220px, 100%);
  padding: 0 8px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: var(--ink);
  font: inherit;
  font-size: 12.5px;
  font-weight: 600;
  white-space: nowrap;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.ws-dock-btn:hover {
  background: var(--hover);
}
.ws-dock-btn.subtle {
  color: var(--ink-3);
  font-weight: 500;
}
.ws-dock-btn.subtle:hover {
  color: var(--ink);
}
.composer.has-ws-dock {
  position: relative;
  z-index: 1;
}
.starter-pills {
  display: flex;
  flex-wrap: wrap;
  justify-content: center;
  gap: 8px;
  margin-top: 10px;
}
.starter-pill {
  height: 30px;
  padding: 0 12px;
  border: 1px solid var(--line);
  border-radius: 999px;
  background: var(--surface);
  color: var(--ink-2);
  font: inherit;
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
  transition:
    border-color var(--t-fast) ease,
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.starter-pill:hover {
  border-color: var(--line-strong);
  background: var(--raised);
  color: var(--ink);
}
.preview {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--ink-2);
  padding: 0 4px;
}
.preview.held {
  color: var(--warn);
}
.composer {
  position: relative;
  container-type: inline-size;
  background: var(--raised);
  border: 1px solid var(--line-strong);
  border-radius: 18px;
  padding: 9px 10px 7px 12px;
  box-shadow: 0 1px 2px rgba(28, 31, 33, 0.04), 0 4px 14px rgba(28, 31, 33, 0.05);
  transition:
    border-color var(--t-fast) ease,
    box-shadow var(--t-fast) ease;
}
.composer.resizing {
  border-color: color-mix(in srgb, var(--accent) 65%, var(--line-strong));
}
.composer-resize {
  position: absolute;
  top: -5px;
  left: 24px;
  right: 24px;
  height: 11px;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: ns-resize;
  z-index: 4;
  touch-action: none;
}
.composer-resize-pill {
  width: 36px;
  height: 3px;
  border-radius: 999px;
  background: var(--ink-3);
  opacity: 0;
  transition:
    opacity var(--t-fast) ease,
    width var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.composer:hover .composer-resize-pill,
.composer.expanded .composer-resize-pill {
  opacity: 0.42;
}
.composer-resize:hover .composer-resize-pill,
.composer.resizing .composer-resize-pill {
  opacity: 1;
  width: 52px;
  background: var(--accent);
}
.composer:focus-within {
  border-color: color-mix(in srgb, var(--accent) 55%, var(--line-strong));
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--accent) 16%, transparent);
}
.composer-input-wrap {
  position: relative;
  display: grid;
}
.composer-input-wrap > textarea,
.composer-input-wrap > .ghost-layer {
  grid-area: 1 / 1;
  width: 100%;
  padding: 2px 4px 6px;
  font: inherit;
  font-size: 14px;
  line-height: 1.48;
  white-space: pre-wrap;
  overflow-wrap: break-word;
  box-sizing: border-box;
}
.composer-input-wrap.has-expand-btn > textarea,
.composer-input-wrap.has-expand-btn > .ghost-layer {
  padding-right: 30px;
}
.composer textarea {
  position: relative;
  z-index: 1;
  display: block;
  width: 100%;
  min-height: 28px;
  border: 0;
  outline: 0;
  resize: none;
  background: transparent;
  overflow-y: hidden;
  caret-color: var(--ink);
}
.center-blank .composer textarea {
  min-height: 36px;
}
.composer-expand {
  position: absolute;
  top: 0;
  right: 0;
  z-index: 3;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  padding: 0;
  border: 0;
  border-radius: 7px;
  background: transparent;
  color: var(--ink-3);
  cursor: pointer;
  opacity: 0;
  pointer-events: none;
  transition:
    opacity var(--t-fast) ease,
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.composer-expand.visible {
  opacity: 0.72;
  pointer-events: auto;
}
.composer:hover .composer-expand {
  pointer-events: auto;
  opacity: 0.45;
}
.composer:hover .composer-expand.visible,
.composer-expand:hover,
.composer-expand:focus-visible,
.composer-expand.on {
  opacity: 1;
  pointer-events: auto;
}
.composer-expand:hover {
  background: var(--hover);
  color: var(--ink);
}
.composer-expand.on {
  color: var(--accent-strong);
  background: var(--accent-wash);
}
.ghost-layer {
  position: relative;
  z-index: 2;
  pointer-events: none;
  user-select: none;
  margin: 0;
  border: 0;
  color: transparent;
  overflow: hidden;
}
.ghost-typed {
  color: transparent;
}
.ghost-suffix {
  color: var(--ink-3);
  opacity: 0.78;
  animation: ghost-in 150ms var(--ease-out) both;
}
@keyframes ghost-in {
  from {
    opacity: 0;
  }
  to {
    opacity: 0.78;
  }
}
.ghost-tab {
  pointer-events: auto;
  display: inline-flex;
  align-items: center;
  vertical-align: 1px;
  margin-left: 7px;
  padding: 0 5px;
  height: 18px;
  border-radius: 5px;
  border: 1px solid var(--line-strong);
  background: var(--surface);
  color: var(--ink-2);
  font-family: var(--font-mono);
  font-size: 10.5px;
  font-weight: 600;
  line-height: 1;
  cursor: pointer;
  box-shadow: 0 1px 0 var(--line);
  transition:
    border-color var(--t-fast) ease,
    color var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.ghost-tab:hover {
  border-color: var(--accent);
  color: var(--accent);
  background: var(--accent-wash);
}
.ghost-dismiss {
  pointer-events: auto;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  vertical-align: 1px;
  margin-left: 3px;
  width: 17px;
  height: 17px;
  padding: 0;
  border: 0;
  border-radius: 4px;
  background: transparent;
  color: var(--ink-3);
  font-size: 13px;
  line-height: 1;
  cursor: pointer;
  opacity: 0.52;
  transition:
    opacity var(--t-fast) ease,
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.ghost-dismiss:hover {
  opacity: 1;
  background: var(--hover);
  color: var(--ink);
}
.controls {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  flex-wrap: nowrap;
  min-height: 30px;
  margin-top: 2px;
}
.ctrl-left {
  display: flex;
  align-items: center;
  gap: 2px;
  min-width: 0;
  flex: 1;
}
.ctrl-right {
  display: flex;
  align-items: center;
  gap: 3px;
  flex: none;
}
.c-icon {
  display: inline-grid;
  place-items: center;
  width: 28px;
  height: 28px;
  flex: none;
  padding: 0;
  border: 0;
  border-radius: 999px;
  background: transparent;
  color: var(--ink-2);
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.c-icon:hover:not(:disabled) {
  background: var(--hover);
  color: var(--ink);
}
.c-icon:disabled {
  opacity: 0.45;
  cursor: default;
}
.c-ghost {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 28px;
  min-width: 0;
  padding: 0 7px;
  border: 0;
  border-radius: 999px;
  background: transparent;
  color: var(--ink-2);
  font: inherit;
  font-size: 13px;
  font-weight: 500;
  white-space: nowrap;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.c-ghost:hover:not(:disabled) {
  background: var(--hover);
  color: var(--ink);
}
.c-ghost:disabled {
  opacity: 0.5;
  cursor: default;
}
.c-model {
  max-width: 100%;
}
.c-model-ico {
  flex: none;
  color: var(--ink-2);
}
.c-model.smart .c-model-ico {
  color: var(--accent-strong);
}
.c-model-name {
  color: var(--ink);
  font-weight: 500;
  min-width: 0;
}
.c-model-sub {
  color: var(--ink-3);
  font-weight: 400;
  min-width: 0;
}
.c-chev {
  flex: none;
  color: var(--ink-3);
  margin-left: -1px;
}
.c-perm.risky {
  color: var(--warn);
}
.c-perm.risky:hover {
  color: var(--warn);
  background: color-mix(in srgb, var(--warn) 12%, transparent);
}
.c-perm.smart {
  color: var(--accent-strong);
}
.c-orb {
  display: inline-grid;
  place-items: center;
  width: 30px;
  height: 30px;
  flex: none;
  padding: 0;
  border: 0;
  border-radius: 999px;
  cursor: pointer;
  transition:
    transform var(--t-fast) ease,
    background-color var(--t-fast) ease,
    opacity var(--t-fast) ease,
    box-shadow var(--t-fast) ease;
}
.c-orb:active:not(:disabled) {
  transform: scale(0.95);
}
.c-orb:disabled {
  opacity: 0.45;
  cursor: default;
}
.c-orb.voice {
  background: var(--ink);
  color: var(--page);
}
.c-orb.voice:hover:not(:disabled) {
  opacity: 0.9;
}
.c-orb.voice.active {
  background: var(--accent);
  color: var(--on-accent);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--accent) 28%, transparent);
}
.c-orb.send {
  background: var(--accent);
  color: var(--on-accent);
  border-radius: 10px;
}
.c-orb.send:hover:not(:disabled) {
  background: var(--accent-strong);
  color: #fff;
  box-shadow: 0 2px 10px color-mix(in srgb, var(--accent) 34%, transparent);
}
.c-orb.send:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}
.c-orb.stop {
  background: color-mix(in srgb, var(--bad) 16%, var(--surface));
  color: var(--bad);
  border: 1px solid color-mix(in srgb, var(--bad) 35%, transparent);
}
.c-orb.stop:hover:not(:disabled) {
  background: var(--danger);
  border-color: var(--danger);
  color: #fff;
}
.send-wrap {
  position: relative;
  display: inline-flex;
  align-items: center;
}
.send-pop {
  position: absolute;
  bottom: calc(100% + 10px);
  right: 0;
  left: auto;
  min-width: 248px;
  max-width: calc(100vw - 24px);
  padding: 5px;
  border-radius: 11px;
  background: var(--raised);
  border: 1px solid var(--line-strong);
  box-shadow: var(--shadow-lg);
  display: flex;
  flex-direction: column;
  gap: 2px;
  z-index: 48;
  transform-origin: bottom right;
}
/* Invisible hover bridge so moving pointer from the send button up into the popup never dismisses it */
.send-pop::after {
  content: '';
  position: absolute;
  left: 0;
  right: 0;
  top: 100%;
  height: 12px;
}
.send-pop-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  width: 100%;
  padding: 7px 9px;
  border: 0;
  border-radius: 7px;
  background: transparent;
  color: var(--ink);
  font-size: 13px;
  font-weight: 500;
  text-align: left;
  white-space: nowrap;
  cursor: pointer;
  transition:
    background-color var(--t-fast) ease,
    color var(--t-fast) ease,
    transform var(--t-fast) ease;
}
.send-pop-row:hover:not(:disabled) {
  background: var(--hover);
}
.send-pop-row:active:not(:disabled) {
  transform: scale(0.985);
}
.send-pop-row:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
  background: var(--hover);
}
.send-pop-row:disabled {
  opacity: 0.45;
  cursor: default;
}
.send-keys {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex: none;
}
.send-kbd {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 22px;
  height: 22px;
  padding: 0 5px;
  border-radius: 5px;
  border: 1px solid var(--line-strong);
  background: color-mix(in srgb, var(--page) 42%, transparent);
  color: var(--ink-muted);
  font-family: var(--font-sans, inherit);
  font-size: 11px;
  font-weight: 500;
  line-height: 1;
}
@container (max-width: 360px) {
  .c-model-sub {
    display: none;
  }
}
.ws.docked .c-model-sub {
  max-width: 74px;
}
.pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  max-width: 200px;
  padding: 0 9px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--surface);
  font-size: 13px;
  font-weight: 600;
  cursor: pointer;
  transition:
    border-color var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.pill:hover:not(:disabled) {
  border-color: var(--ink-3);
}
.pill:disabled {
  cursor: default;
  color: var(--ink-2);
}
.pill > .icon:last-child {
  color: var(--ink-3);
}
.pill.smart > .icon:first-child {
  color: var(--accent-strong);
}
.pill.risky {
  border-color: var(--warn);
  color: var(--warn);
}
.hint-keys {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-right: 4px;
}
.hint-keys kbd {
  height: 18px;
  min-width: 18px;
  font-size: 10.5px;
}
.btn.stop kbd {
  margin-left: 2px;
}
.warn-text {
  color: var(--warn);
  padding: 0 4px;
}

/* changes drawer */
.changes {
  position: relative;
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  border-left: 1px solid var(--line);
  background: var(--surface);
  animation: drawer-in var(--t-slow) var(--ease-out) both;
}
@keyframes drawer-in {
  from {
    opacity: 0;
    transform: translateX(18px);
  }
}
.resize {
  position: absolute;
  left: -4px;
  top: 0;
  bottom: 0;
  width: 8px;
  z-index: 5;
  cursor: col-resize;
}
.resize::after {
  content: '';
  position: absolute;
  left: 3px;
  top: 0;
  bottom: 0;
  width: 2px;
  background: var(--accent);
  opacity: 0;
  transition: opacity var(--t-fast) ease;
}
.resize:hover::after,
.resize:focus-visible::after,
.dragging .resize::after {
  opacity: 1;
}
.resize:focus-visible {
  outline: none;
}
.changes header {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 12px;
  border-bottom: 1px solid var(--line);
  min-height: 52px;
}
.turning {
  animation: spin 800ms linear infinite;
}
.pad {
  padding: 12px;
}
.sk-files {
  display: grid;
  gap: 12px;
  padding: 14px 12px;
}
.clean {
  display: grid;
  justify-items: center;
  gap: 4px;
  padding: 48px 20px;
  text-align: center;
  color: var(--good);
}
.clean strong {
  color: var(--ink);
}
.files {
  max-height: 34%;
  overflow-y: auto;
  padding: 4px;
  flex: none;
}
.file {
  display: grid;
  grid-template-columns: 18px minmax(0, 1fr) auto;
  gap: 8px;
  align-items: center;
  width: 100%;
  padding: 5px 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  text-align: left;
  cursor: pointer;
  font-size: 12px;
  transition: background-color var(--t-fast) ease;
}
.file:hover {
  background: var(--hover);
}
.file.current {
  background: var(--selected);
}
.fstate {
  font-weight: 800;
  font-size: 11px;
  color: var(--warn);
}
.fstate.untracked,
.fstate.added {
  color: var(--good);
}
.fstate.deleted {
  color: var(--bad);
}
.plus {
  color: var(--good);
}
.minus {
  color: var(--bad);
}
.diff {
  flex: 1;
  overflow: auto;
  border-top: 1px solid var(--line);
  padding: 6px 0;
  font-size: 12px;
  line-height: 1.5;
}
.dl {
  padding: 0 12px;
  white-space: pre;
}
.diff-inner {
  display: grid;
  min-width: max-content;
}
.dl.add {
  background: var(--good-wash);
}
.dl.del {
  background: var(--bad-wash);
}
.dl.hunk {
  color: var(--series-1);
}
.dl.meta {
  color: var(--ink-3);
}
.composer.drag {
  border-color: var(--accent);
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--accent) 30%, transparent);
}
.att-bar {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding: 8px 10px 0;
}
.att-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 220px;
  padding: 3px 6px 3px 4px;
  border-radius: var(--r-sm);
  border: 1px solid var(--line);
  background: var(--sunken);
}
.att-chip img {
  width: 26px;
  height: 26px;
  object-fit: cover;
  border-radius: 3px;
}
.user-atts {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-bottom: 8px;
}
.att-thumb img {
  display: block;
  max-width: 220px;
  max-height: 160px;
  object-fit: cover;
  border-radius: var(--r-sm);
  border: 1px solid var(--line);
}
.att-video {
  max-width: 320px;
  height: auto;
  border-radius: var(--r-sm);
}
.new-row {
  display: flex;
  gap: 5px;
  margin: 2px 0 4px;
}
.new-row .btn.new {
  margin: 0;
}
.wt-btn {
  flex: none;
  padding: 0 9px;
}
.q-stack {
  display: flex;
  flex-direction: column;
  gap: 4px;
  margin-bottom: 6px;
}
.q-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 5px 8px;
}
.q-steer-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 22px;
  padding: 0 8px;
  border-radius: 999px;
  border: 1px solid color-mix(in srgb, var(--accent) 40%, var(--line));
  background: color-mix(in srgb, var(--accent) 12%, transparent);
  color: var(--accent-strong);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  flex: none;
  transition:
    transform var(--t-fast) ease,
    background-color var(--t-fast) ease,
    border-color var(--t-fast) ease,
    color var(--t-fast) ease;
}
.q-steer-btn:hover:not(:disabled) {
  background: var(--accent);
  border-color: var(--accent);
  color: var(--on-accent);
}
.q-steer-btn:active:not(:disabled) {
  transform: scale(0.96);
}
.q-steer-btn:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}
.q-steer-btn:disabled {
  opacity: 0.45;
  cursor: default;
}
.turn-steered {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: var(--accent-strong);
  font-weight: 600;
}
.user-fork-btn {
  width: 22px;
  height: 22px;
  opacity: 0.55;
}
.user-fork-btn:hover {
  opacity: 1;
}
.cmt-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 8px 10px;
  border-bottom: 1px solid var(--line);
  background: var(--accent-wash);
}
.file-row {
  display: flex;
  align-items: center;
  gap: 2px;
  border-radius: var(--r-sm);
}
.file-row:hover {
  background: var(--hover);
}
.file-row .file {
  flex: 1;
  min-width: 0;
}
.file-acts {
  display: flex;
  gap: 1px;
  padding-right: 4px;
  opacity: 0.4;
}
.file-row:hover .file-acts {
  opacity: 1;
}
.staged-tag {
  font-size: 10.5px;
  padding: 0 5px;
}
.dl {
  display: flex;
  gap: 8px;
}
.dl.commentable {
  cursor: pointer;
}
.dl.commentable:hover {
  box-shadow: inset 0 0 0 999px var(--hover);
}
.dl-no {
  flex: none;
  width: 34px;
  text-align: right;
  color: var(--ink-3);
  user-select: none;
}
.dl-txt {
  white-space: pre;
}
.dl-cmt {
  display: flex;
  gap: 6px;
  padding: 6px 8px;
  background: var(--surface);
  border-top: 1px solid var(--line);
  border-bottom: 1px solid var(--line);
  font-family: var(--font);
}
.git-foot {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px;
  border-top: 1px solid var(--line);
  background: var(--page);
}
.git-commit-row,
.git-meta-row {
  display: flex;
  align-items: center;
  gap: 6px;
}
.pr-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: 6px;
  border-top: 1px solid var(--line);
}
.wt-dlg {
  padding: 0;
  border: 1px solid var(--line-strong);
  border-radius: var(--r-lg);
  background: var(--surface);
  color: var(--ink);
  width: min(440px, 92vw);
  box-shadow: var(--shadow-lg);
}
.wt-dlg:modal {
  overscroll-behavior: contain;
}
.wt-dlg::backdrop {
  background: var(--scrim);
  overflow: hidden;
  overscroll-behavior: contain;
}
.wt-dlg[open] {
  display: flex;
  flex-direction: column;
}
.wt-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 14px 14px 12px 18px;
  border-bottom: 1px solid var(--line);
}
.wt-head h1 {
  font-size: 16px;
  margin: 0;
}
.wt-body {
  padding: 16px 18px 18px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.wt-foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 8px;
}
@media (max-width: 900px) {
  .ws {
    --side: 220px;
  }
  .side-inner {
    width: 220px;
  }
  .hint-keys {
    display: none;
  }
}
@media (prefers-reduced-motion: reduce) {
  .side,
  .side-inner {
    transition: none;
  }
  .wordmark {
    animation: none;
  }
  .starter:hover {
    transform: none;
  }
  .expand-enter-active,
  .expand-leave-active {
    transition: none;
  }
}

/* voice controls in Workspace composer & stream */
.asst-actions .icon-btn.active {
  color: var(--accent-strong);
  background: var(--accent-wash);
}
.voice-strip {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 7px 10px;
  margin-bottom: 6px;
  border-radius: var(--r-md);
  background: var(--accent-wash);
  border: 1px solid color-mix(in srgb, var(--accent) 28%, var(--line));
}
.voice-strip-text {
  color: var(--ink);
  min-width: 0;
}
.voice-bars {
  display: inline-flex;
  align-items: center;
  gap: 2.5px;
  height: 16px;
  flex: none;
}
.voice-bars span {
  width: 3px;
  min-height: 3px;
  border-radius: 2px;
  background: var(--accent);
  transition: height 75ms linear;
}
.voice-mic-btn.active {
  color: var(--accent-strong);
  background: var(--accent-wash);
}
.voice-live-pill.active {
  color: var(--accent-strong);
  border-color: color-mix(in srgb, var(--accent) 45%, var(--line));
  background: var(--accent-wash);
}
.live-dock {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  margin-bottom: 6px;
  border-radius: var(--r-md);
  background: var(--page);
  border: 1px solid color-mix(in srgb, var(--accent) 36%, var(--line));
}
.live-dock.speaking {
  border-color: color-mix(in srgb, var(--good) 45%, var(--line));
}
.live-dock.muted {
  border-color: var(--line);
}
.live-dock-main {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}
.live-dock-bars {
  height: 22px;
  gap: 3px;
}
.live-dock-bars span.out {
  background: var(--good);
}
.live-dock-bars span.muted {
  background: var(--line-strong);
}
.live-dock-info {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.live-dock-top {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.sm-pill {
  height: 24px;
  padding: 0 8px;
  font-size: 12px;
}
.live-dock-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.live-dock-actions .btn.muted {
  color: var(--warn);
  background: var(--warn-wash);
  border-color: color-mix(in srgb, var(--warn) 40%, var(--line));
}
.live-end-btn {
  background: var(--danger);
  border-color: var(--danger);
  color: #fff;
}
.live-dock-err {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 8px;
  border-radius: var(--r-sm);
  background: var(--bad-wash);
  color: var(--bad);
}
.live-install,
.live-offer {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  margin-bottom: 6px;
  border-radius: var(--r-md);
  background: var(--accent-wash);
  border: 1px solid color-mix(in srgb, var(--accent) 32%, var(--line));
}
.live-install.failed {
  background: var(--bad-wash);
  border-color: color-mix(in srgb, var(--bad) 35%, var(--line));
}
.live-install-top {
  display: flex;
  align-items: center;
  gap: 8px;
}
.live-prog-track {
  height: 5px;
  border-radius: 3px;
  background: color-mix(in srgb, var(--ink) 12%, transparent);
  overflow: hidden;
}
.live-prog-fill {
  height: 100%;
  border-radius: 3px;
  background: var(--accent);
  transition: width 220ms ease;
}
.live-install-err {
  margin: 0;
  color: var(--bad);
}
.live-offer {
  flex-direction: row;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}
.live-offer > svg {
  flex: none;
  color: var(--accent-strong);
}
.live-offer-copy {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 200px;
}
/* ---- Docked Chat mode (beside Code editor) ---- */
.docked-head {
  flex: none;
  display: flex;
  align-items: center;
  gap: 4px;
  height: 38px;
  padding: 0 8px 0 10px;
  background: var(--page);
  border-bottom: 1px solid var(--line);
}
.docked-th-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: calc(100% - 96px);
  height: 26px;
  padding: 0 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink);
  font: inherit;
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
}
.docked-th-btn:hover {
  background: var(--hover);
}
.docked-ic {
  color: var(--accent-strong);
  flex: none;
}
.docked-handoff-hot {
  color: var(--warn);
}
.stale-bar {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 12px;
  border-bottom: 1px solid color-mix(in srgb, var(--warn) 38%, var(--line));
  background: var(--warn-wash);
  color: var(--ink);
  font-size: 12.5px;
}
.stale-bar > .icon {
  color: var(--warn);
  flex: none;
}
.stale-msg {
  flex: 1;
  min-width: 0;
}
.handoff-mem {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-left: 8px;
  color: var(--accent-strong);
}
.handoff-mem a {
  color: inherit;
  text-decoration: underline;
}
.ws.docked .center.center-blank {
  justify-content: flex-start;
  padding-bottom: 0;
  overflow-y: auto;
  overscroll-behavior: contain;
}
.ws.docked .docked-head {
  position: sticky;
  top: 0;
  z-index: 5;
  flex: none;
}
.ws.docked .center.center-blank .blank-hero {
  margin-top: auto;
}
.ws.docked .center.center-blank .composer-wrap.centered {
  margin-bottom: auto;
  padding: 0 10px 16px;
}
.ws.docked .blank-hero {
  gap: 6px;
  padding: 10px 14px 8px;
}
.ws.docked .blank-hero h1 {
  font-size: 17px;
}
.ws.docked .stream {
  padding: 14px 12px 10px;
}
.ws.docked .composer-wrap {
  padding: 6px 10px 10px;
}
.ws.docked .hint-keys {
  display: none;
}
.ws.docked .controls {
  gap: 4px;
}
.ws.docked .starters {
  gap: 6px;
  padding: 0 10px;
}
/* ---- Code context chips inside composer ---- */
.clip-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
  padding: 2px 2px 8px;
  border-bottom: 1px solid var(--line);
  margin-bottom: 6px;
}
.code-clip {
  display: inline-flex;
  align-items: center;
  max-width: 100%;
  height: 24px;
  padding: 0 3px 0 7px;
  border-radius: 6px;
  border: 1px solid color-mix(in srgb, var(--accent) 34%, var(--line));
  background: color-mix(in srgb, var(--accent) 10%, var(--sunken));
  color: var(--ink);
  font-size: 11.5px;
  gap: 2px;
}
.code-clip.ref {
  border-style: dashed;
  border-color: var(--line-strong);
  background: var(--sunken);
}
.code-clip.ref .code-clip-lines {
  background: var(--hover);
  color: var(--ink-2);
}
.code-clip-main {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
  border: 0;
  padding: 0;
  background: transparent;
  color: inherit;
  font: inherit;
  cursor: pointer;
}
.code-clip-path {
  max-width: 180px;
  font-weight: 500;
}
.code-clip-lines {
  flex: none;
  padding: 1px 5px;
  border-radius: 4px;
  background: color-mix(in srgb, var(--accent) 20%, transparent);
  color: var(--accent-strong);
  font-size: 10.5px;
  font-weight: 600;
}
.code-clip-x {
  width: 18px;
  height: 18px;
  color: var(--ink-3);
}
.code-clip-x:hover {
  color: var(--ink);
}
.code-clip-add {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 24px;
  max-width: 190px;
  padding: 0 8px;
  border: 1px dashed var(--line-strong);
  border-radius: 6px;
  background: transparent;
  color: var(--ink-3);
  font: inherit;
  font-size: 11.5px;
  cursor: pointer;
  transition:
    color var(--t-fast) ease,
    border-color var(--t-fast) ease,
    background-color var(--t-fast) ease;
}
.code-clip-add:hover {
  color: var(--ink);
  border-color: var(--accent);
  background: var(--hover);
}
.slash-chip {
  background: color-mix(in srgb, var(--accent) 14%, var(--surface));
  border-color: color-mix(in srgb, var(--accent) 34%, var(--line));
  color: var(--accent-strong, var(--accent));
}
.composer-stack {
  position: relative;
}
.slash-pop {
  position: absolute;
  left: 0;
  right: 0;
  bottom: calc(100% + 6px);
  z-index: 40;
  display: flex;
  flex-direction: column;
  max-height: min(360px, 50vh);
  overflow: hidden;
  border: 1px solid var(--line-strong, var(--line));
  box-shadow: var(--shadow-lg);
  background: var(--raised);
}
.composer-wrap.centered .slash-pop {
  top: calc(100% + 6px);
  bottom: auto;
  max-height: min(268px, 33vh);
}
.slash-pop-list {
  overflow-y: auto;
  padding: 5px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.slash-row {
  display: flex;
  align-items: flex-start;
  gap: 9px;
  width: 100%;
  padding: 7px 9px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink);
  font: inherit;
  text-align: left;
  cursor: pointer;
  transition: background-color var(--t-fast) ease;
}
.slash-row:hover,
.slash-row.active {
  background: color-mix(in srgb, var(--accent) 13%, var(--hover));
}
.slash-ic {
  width: 24px;
  height: 24px;
  border-radius: 6px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: var(--sunken);
  color: var(--ink-2);
  flex: none;
  margin-top: 1px;
}
.slash-row.active .slash-ic {
  background: color-mix(in srgb, var(--accent) 18%, transparent);
  color: var(--accent-strong);
}
.slash-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.slash-top {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
}
.slash-args {
  font-size: 11px;
}
.slash-cat {
  font-size: 10.5px;
}
.slash-desc {
  display: block;
  font-size: 11.5px;
}
.slash-foot {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 10px;
  border-top: 1px solid var(--line);
  background: color-mix(in srgb, var(--sunken) 55%, var(--surface));
  font-size: 11px;
}
.btw-stack {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-bottom: 6px;
}
.btw-card {
  border-color: color-mix(in srgb, var(--accent) 36%, var(--line));
  background: color-mix(in srgb, var(--accent) 4%, var(--surface));
  overflow: hidden;
}
.btw-head {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--line);
  background: color-mix(in srgb, var(--sunken) 45%, var(--surface));
}
.btw-body {
  padding: 9px 12px;
  max-height: 220px;
  overflow-y: auto;
  font-size: 13px;
}
.btw-loading {
  display: flex;
  align-items: center;
  gap: 8px;
}
.btw-err {
  color: var(--bad, #dc2626);
}
.ds-modal-body {
  max-height: 76vh;
  overflow-y: auto;
  padding-right: 2px;
}

/* Codex / Claude-style Interactive Agent Question Card */
.ask-card {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 13px 15px;
  margin-bottom: 8px;
  border-radius: 16px;
  border: 1px solid color-mix(in srgb, var(--accent) 44%, var(--line-strong));
  background: color-mix(in srgb, var(--accent) 4%, var(--surface));
  box-shadow: var(--shadow);
}
.ask-head {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.ask-badge-ico {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  border-radius: 7px;
  background: var(--accent-wash);
  color: var(--accent-strong);
  flex: none;
}
.ask-title {
  font-size: 13px;
  font-weight: 700;
}
.ask-tabs {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
}
.ask-tab {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 170px;
  height: 26px;
  padding: 0 9px 0 6px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: var(--raised);
  color: var(--ink-2);
  font: inherit;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: border-color var(--t-fast) ease, background-color var(--t-fast) ease, color var(--t-fast) ease;
}
.ask-tab:hover {
  border-color: var(--line-strong);
  color: var(--ink);
}
.ask-tab.active {
  border-color: var(--accent);
  background: var(--accent-wash);
  color: var(--ink);
  font-weight: 600;
}
.ask-tab.done:not(.active) {
  border-color: color-mix(in srgb, var(--good) 45%, var(--line));
}
.ask-tab-num {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  border-radius: 999px;
  background: var(--surface);
  font-size: 10.5px;
  font-weight: 600;
  flex: none;
}
.ask-tab-chk {
  color: var(--good);
  flex: none;
}
.ask-body {
  display: flex;
  flex-direction: column;
  gap: 9px;
}
.ask-prompt {
  margin: 0;
  font-size: 14px;
  font-weight: 600;
  line-height: 1.45;
  color: var(--ink);
}
.ask-inline-hdr {
  color: var(--accent-strong);
}
.ask-opts {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.ask-opt {
  display: flex;
  align-items: flex-start;
  gap: 9px;
  width: 100%;
  padding: 9px 11px;
  border-radius: 11px;
  border: 1px solid var(--line);
  background: var(--raised);
  color: var(--ink);
  font: inherit;
  text-align: left;
  cursor: pointer;
  transition:
    border-color var(--t-fast) ease,
    background-color var(--t-fast) ease,
    box-shadow var(--t-fast) ease;
}
.ask-opt:hover {
  border-color: var(--line-strong);
  background: var(--hover);
}
.ask-opt.selected {
  border-color: color-mix(in srgb, var(--accent) 68%, var(--line-strong));
  background: var(--accent-wash);
}
.ask-num {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  margin-top: 1px;
  border-radius: 6px;
  border: 1px solid var(--line);
  background: var(--surface);
  color: var(--ink-3);
  font-size: 11px;
  font-weight: 600;
  flex: none;
}
.ask-opt.selected .ask-num {
  border-color: color-mix(in srgb, var(--accent) 55%, var(--line));
  color: var(--accent-strong);
}
.ask-mark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  margin-top: 3px;
  border-radius: 999px;
  border: 1.5px solid var(--line-strong);
  background: var(--surface);
  color: var(--on-accent);
  flex: none;
  transition: border-color var(--t-fast) ease, background-color var(--t-fast) ease;
}
.ask-mark.multi {
  border-radius: 5px;
}
.ask-mark.on {
  border-color: var(--accent);
  background: var(--accent);
}
.ask-mark:not(.multi).on::after {
  content: '';
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: var(--on-accent);
}
.ask-opt-copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1;
}
.ask-opt-top {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 7px;
}
.ask-opt-lbl {
  font-size: 13.5px;
  font-weight: 500;
  line-height: 1.38;
}
.ask-rec {
  display: inline-flex;
  align-items: center;
  height: 18px;
  padding: 0 6px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--accent) 16%, transparent);
  color: var(--accent-strong);
  font-size: 10.5px;
  font-weight: 600;
}
.ask-opt-desc {
  line-height: 1.38;
}
.ask-other {
  align-items: center;
  padding: 6px 11px;
  cursor: text;
}
.ask-other .ask-num,
.ask-other .ask-mark {
  margin-top: 0;
}
.ask-other-wrap {
  flex: 1;
  min-width: 0;
}
.ask-other-in {
  width: 100%;
  border: 0;
  outline: 0;
  background: transparent;
  color: var(--ink);
  font: inherit;
  font-size: 13.5px;
  padding: 3px 0;
}
.ask-other-in::placeholder {
  color: var(--ink-3);
}
.ask-free-ta {
  width: 100%;
  min-height: 68px;
  max-height: 180px;
  resize: vertical;
  font-size: 13.5px;
  line-height: 1.48;
  padding: 9px 11px;
}
.ask-foot {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  padding-top: 2px;
}
.ask-hint {
  opacity: 0.85;
}

/* Persisted Q&A recap card inside thread timeline */
.qa-card {
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 10px 12px;
  border-radius: 12px;
  border: 1px solid var(--line);
  background: var(--surface);
}
.qa-head {
  display: flex;
  align-items: center;
  gap: 7px;
}
.qa-ico {
  color: var(--accent-strong);
}
.qa-rows {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.qa-row {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding-top: 5px;
  border-top: 1px solid color-mix(in srgb, var(--line) 65%, transparent);
}
.qa-row:first-child {
  padding-top: 0;
  border-top: 0;
}
.qa-q {
  line-height: 1.4;
}
.qa-hdr {
  font-weight: 600;
  color: var(--ink-2);
  margin-right: 6px;
}
.qa-ans-pill {
  display: inline-block;
  padding: 3px 9px;
  border-radius: 8px;
  background: var(--accent-wash);
  color: var(--ink);
  font-size: 13px;
  font-weight: 500;
  line-height: 1.4;
}

/* Interactive Approval Card */
.appr-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 11px 13px;
  margin-bottom: 8px;
  border-color: color-mix(in srgb, var(--warn) 55%, var(--line));
  background: color-mix(in srgb, var(--warn) 7%, var(--surface));
  box-shadow: var(--shadow);
}
.appr-head {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}
.appr-dot {
  background: var(--warn);
}
.appr-title {
  font-size: 13px;
}
.appr-cwd {
  max-width: 240px;
}
.appr-cmd {
  margin: 0;
  padding: 8px 10px;
  border-radius: var(--r-sm);
  background: var(--code-bg, var(--sunken));
  border: 1px solid var(--line);
  font-size: 12px;
  white-space: pre-wrap;
  word-break: break-all;
  max-height: 120px;
  overflow-y: auto;
}
.appr-files {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.appr-reason {
  margin: 0;
}
.appr-qs {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.appr-q {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.appr-q p {
  margin: 0;
}
.appr-opts {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.appr-q-input {
  width: 100%;
}
.appr-deny-box {
  display: flex;
}
.appr-deny-box .field {
  flex: 1;
}
.appr-acts {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

/* Local Permissions Popover (Antigravity / Codex style) */
.perm-wrap {
  position: relative;
  display: inline-flex;
}
.perm-pop {
  position: absolute;
  bottom: calc(100% + 8px);
  right: 0;
  left: auto;
  width: 340px;
  max-width: calc(100vw - 32px);
  padding: 6px;
  z-index: 45;
  display: flex;
  flex-direction: column;
  gap: 2px;
  background: var(--raised);
  box-shadow: var(--shadow-lg);
}
.perm-pop-head {
  padding: 5px 9px 6px;
  font-weight: 600;
  letter-spacing: 0.01em;
}
.perm-opt {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  width: 100%;
  padding: 8px 9px;
  border: 1px solid transparent;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--ink);
  text-align: left;
  cursor: pointer;
  transition: background-color var(--t-fast) ease, border-color var(--t-fast) ease;
}
.perm-opt:hover {
  background: var(--hover);
}
.perm-opt.on {
  background: var(--selected);
  border-color: var(--line-strong);
}
.perm-opt.risky.on {
  border-color: color-mix(in srgb, var(--bad) 45%, var(--line));
}
.perm-opt-ico {
  margin-top: 2px;
  color: var(--ink-2);
}
.perm-opt.risky .perm-opt-ico {
  color: var(--warn);
}
.perm-opt-body {
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1;
  min-width: 0;
}
.perm-opt-top {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 13px;
}
.perm-from-badge {
  display: inline-flex;
  align-items: center;
  padding: 1px 6px;
  border-radius: 99px;
  font-size: 10.5px;
  font-weight: 500;
  color: var(--ink-2);
  background: var(--sunken);
  border: 1px solid var(--line);
}
.perm-opt-desc {
  line-height: 1.35;
}
.perm-opt-chk {
  margin-top: 2px;
  color: var(--ink);
  flex: none;
}
.perm-pop-foot {
  margin-top: 4px;
  padding-top: 4px;
  border-top: 1px solid var(--line);
}
.perm-foot-btn {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  padding: 6px 9px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  cursor: pointer;
  text-align: left;
}
.perm-foot-btn:hover {
  background: var(--hover);
  color: var(--ink);
}
.trust-banner {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 14px;
  border-bottom: 1px solid color-mix(in srgb, var(--warn) 35%, var(--line));
  background: var(--warn-wash);
  color: var(--ink);
  flex-shrink: 0;
}
.trust-ic {
  color: var(--warn);
  flex-shrink: 0;
}
@container ws-center (inline-size < 540px) {
  .bar {
    padding: 6px 10px;
    gap: 6px 10px;
  }
  .stream {
    padding: 14px 12px 10px;
  }
  .composer-wrap {
    padding: 6px 10px 10px;
  }
  .composer-wrap.centered {
    padding: 0 10px;
  }
  .hint-keys {
    display: none;
  }
  .controls {
    gap: 4px;
  }
  .handoff {
    flex-direction: column;
    align-items: flex-start;
  }
  .stale-bar {
    flex-wrap: wrap;
    padding: 6px 10px;
  }
  .blank-hero h1 {
    font-size: 20px;
  }
  .working-card {
    flex-wrap: wrap;
    padding: 7px 9px;
  }
  .wk-toggle span {
    display: none;
  }
}
</style>
