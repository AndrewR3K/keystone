// In-thread Real-Time Live Voice controller for Keystone.
// Lives directly inside the active Workspace thread — no separate sidebar!
//
// Three seamless live modes using the exact same Workspace thread:
//   1. `seat`   — Hands-free live voice loop driving your chosen Workspace seat (Claude Code, Codex,
//                 Gemini CLI, Copilot CLI, Ollama) with your selected Model / Smart Tier & Permission mode,
//                 and neural-first spoken replies (Gemini 3.8 Flash-Lite TTS / OpenAI TTS / local TTS / natural OS voice).
//   2. `gemini` — Full-duplex real-time native audio via Gemini 4 Live (`gemini-4-live`) over WebSocket
//                 using short-lived ephemeral tokens; transcripts & project tool calls persist directly
//                 into THIS thread, and `dispatch_to_agent` runs on your chosen composer seat/model/mode.
//   3. `openai` — Full-duplex real-time native audio via OpenAI Realtime (`gpt-realtime`) over WebRTC;
//                 transcripts & tool calls persist directly into THIS thread too.

import { reactive } from 'vue'
import { api, qs } from './api'
import {
  state,
  project,
  currentThread,
  usableSeats,
  seatById,
  patchThread,
  selectThread,
  loadThreads,
  setting,
  type Thread,
} from './store'
import { toast } from './ui'
import {
  voiceState,
  startMicCapture,
  PcmPlayer,
  int16ToBase64,
  DictationSession,
  speakText,
  stopSpeaking,
  refreshVoiceStatus,
  voiceAutoSpeakEnabled,
  localVoiceLabel,
  type MicCapture,
  type LivePhase,
} from './voice'

export type LiveMode = 'seat' | 'gemini' | 'openai'

export interface ThreadTarget {
  seat: string
  model: string
  mode: string
}

export const live = reactive({
  /** Which voice mode is active inside the current Workspace thread. */
  activeMode: '' as '' | LiveMode,
  /** Thread this live session is attached to. */
  threadId: '',
  model: '',
  voice: '',
  thinkingLevel: 'minimal',
  phase: 'idle' as LivePhase,
  muted: false,
  error: '',
  startedAt: 0,
  elapsedSecs: 0,
  usage: { totalTokens: 0, cachedTokens: 0 },
  pausedForIdle: false,
  /** Live in-flight spoken transcript buffers rendered right inside the Workspace thread stream before commit. */
  streamingUser: '',
  streamingAssistant: '',
  /** Last composer selection snapshot so live sessions ALWAYS honor the user's picked seat/model/mode. */
  target: { seat: '', model: 'auto', mode: 'edit' } as ThreadTarget,
})

function setPhase(p: LivePhase) {
  live.phase = p
  voiceState.livePhase = p
  voiceState.liveActive = p !== 'idle' && p !== 'error'
}

function defaultSeatId(): string {
  const saved = localStorage.getItem('ks.seat')
  if (saved && usableSeats.value.some((s) => s.id === saved)) return saved
  for (const pref of ['claude', 'codex', 'gemini', 'copilot', 'ollama']) {
    if (usableSeats.value.some((s) => s.id === pref)) return pref
  }
  return usableSeats.value[0]?.id || 'claude'
}

/** Ensure an open thread exists in SQLite using the exact seat/model/mode selected in Workspace (works with or without a workspace!). */
async function ensureThread(): Promise<string> {
  if (state.threadId) {
    live.threadId = state.threadId
    return state.threadId
  }
  const seat = live.target.seat || defaultSeatId()
  const model = live.target.model || localStorage.getItem('ks.model') || 'auto'
  const mode = live.target.mode || localStorage.getItem('ks.mode') || 'edit'
  const t: Thread = await api.post('threads', { project_id: project.value?.id || '', seat, model, mode })
  patchThread(t)
  selectThread(t.id)
  live.threadId = t.id
  return t.id
}

async function emitThreadEvent(kind: 'user' | 'text' | 'tool' | 'status', data: Record<string, any>) {
  try {
    const tid = live.threadId || (await ensureThread())
    const r = await api.post(`threads/${tid}/voice-event`, { kind, data })
    if (r?.thread) patchThread(r.thread)
  } catch {
    /* keep audio flowing even if persistence hiccups */
  }
}

function commitStreamingUser() {
  const txt = live.streamingUser.trim()
  live.streamingUser = ''
  if (!txt) return
  void emitThreadEvent('user', { text: txt, model: live.model, voice: true })
}

function commitStreamingAssistant() {
  const txt = live.streamingAssistant.trim()
  live.streamingAssistant = ''
  if (!txt) return
  void emitThreadEvent('text', { id: `live_${Date.now().toString(36)}`, text: txt, model: live.model, voice: true })
}

// -----------------------------------------------------------------------------
// Shared Keystone workspace tools exposed to Gemini 4 Live & OpenAI Realtime
// -----------------------------------------------------------------------------

interface ToolSpec {
  name: string
  description: string
  parameters: Record<string, any>
}

const LIVE_TOOLS: ToolSpec[] = [
  {
    name: 'list_project_files',
    description: 'List files and folders inside the active Keystone project directory.',
    parameters: {
      type: 'object',
      properties: {
        dir: { type: 'string', description: 'Optional project-relative subfolder path (empty for project root).' },
      },
    },
  },
  {
    name: 'read_project_file',
    description: 'Read a text file inside the active Keystone project (returns up to ~6,000 characters).',
    parameters: {
      type: 'object',
      properties: {
        path: { type: 'string', description: 'Project-relative file path, e.g. src/main.ts.' },
      },
      required: ['path'],
    },
  },
  {
    name: 'search_project_files',
    description: 'Find project files whose path matches a filename or path fragment.',
    parameters: {
      type: 'object',
      properties: {
        query: { type: 'string', description: 'Filename or path fragment to search for.' },
      },
      required: ['query'],
    },
  },
  {
    name: 'git_status',
    description: 'Check the current Git branch and list modified or untracked files in the active project.',
    parameters: {
      type: 'object',
      properties: {},
    },
  },
  {
    name: 'search_memory',
    description: 'Search saved Keystone memory notes for this project and global notes.',
    parameters: {
      type: 'object',
      properties: {
        query: { type: 'string', description: 'Keywords to search in Keystone memory.' },
      },
      required: ['query'],
    },
  },
  {
    name: 'save_memory',
    description: 'Save a concise decision, convention, or note into Keystone project memory.',
    parameters: {
      type: 'object',
      properties: {
        title: { type: 'string', description: 'Short note title.' },
        body: { type: 'string', description: 'Concise note content.' },
      },
      required: ['title', 'body'],
    },
  },
  {
    name: 'dispatch_to_agent',
    description:
      'Run a concrete coding task inside this exact Keystone thread using the user-selected coding seat (Claude Code, Codex, Gemini CLI, Copilot CLI, or Ollama) so it can edit files or run commands.',
    parameters: {
      type: 'object',
      properties: {
        prompt: { type: 'string', description: 'Clear, actionable task prompt for the coding agent.' },
      },
      required: ['prompt'],
    },
  },
]

function buildSystemInstruction(contextBrief: string): string {
  const seatName = seatById(live.target.seat)?.name || 'the active coding agent'
  const base = [
    'You are speaking live inside the active Keystone workspace thread.',
    'Keep spoken replies natural, concise, and conversational — avoid reading raw punctuation, long code blocks, or long paths character by character.',
    'When the user asks about files, git changes, or saved notes in the active project, use your tools to inspect the real codebase before answering.',
    `If the user asks to edit files or run commands, use dispatch_to_agent to hand the task to ${seatName} inside this exact thread, and confirm concisely what you dispatched.`,
  ]
  if (contextBrief.trim()) {
    base.push('Current Keystone workspace context:\n' + contextBrief.trim())
  }
  return base.join('\n\n')
}

async function runKeystoneTool(name: string, args: Record<string, any>): Promise<Record<string, any>> {
  const p = project.value
  const callId = `vtool_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`
  const summary = String(args?.path || args?.query || args?.dir || args?.title || args?.prompt || '').slice(0, 140)
  void emitThreadEvent('tool', { id: callId, name, summary, status: 'running' })
  try {
    let result: Record<string, any>
    switch (name) {
      case 'list_project_files': {
        if (!p) throw new Error('No project is open in Keystone.')
        const r = await api.get('fs/list' + qs({ project: p.id, dir: String(args?.dir || '') }))
        const names = (r.entries || []).slice(0, 60).map((e: any) => (e.dir ? `${e.name}/` : e.name))
        result = { dir: args?.dir || '.', entries: names, total: (r.entries || []).length }
        break
      }
      case 'read_project_file': {
        if (!p) throw new Error('No project is open in Keystone.')
        const path = String(args?.path || '').trim()
        if (!path) throw new Error('Missing file path.')
        const r = await api.get('fs/read' + qs({ project: p.id, path }))
        const text = String(r.text || '')
        result = { path, truncated: text.length > 6000, content: text.slice(0, 6000) }
        break
      }
      case 'search_project_files': {
        if (!p) throw new Error('No project is open in Keystone.')
        const q = String(args?.query || '').trim()
        const r = await api.get('fs/search' + qs({ project: p.id, q }))
        result = { matches: (r.matches || []).slice(0, 30) }
        break
      }
      case 'git_status': {
        if (!p) throw new Error('No project is open in Keystone.')
        const r = await api.get('git/status' + qs({ project: p.id }))
        result = {
          is_repo: !!r.is_repo,
          branch: r.branch || '',
          files: (r.files || []).slice(0, 25).map((f: any) => ({ path: f.path, state: f.state, added: f.added, deleted: f.deleted })),
        }
        break
      }
      case 'search_memory': {
        const q = String(args?.query || '').trim()
        const r = await api.get('memories' + qs({ scope: p?.id, q }))
        result = {
          notes: (Array.isArray(r) ? r : []).slice(0, 8).map((m: any) => ({ title: m.title, body: String(m.body || '').slice(0, 400) })),
        }
        break
      }
      case 'save_memory': {
        const title = String(args?.title || '').trim()
        const body = String(args?.body || '').trim()
        if (!title || !body) throw new Error('Title and body are required.')
        await api.post('memories', { scope: p?.id || 'global', kind: 'note', title, body, tags: 'live-voice' })
        result = { saved: true, title }
        break
      }
      case 'dispatch_to_agent': {
        const prompt = String(args?.prompt || '').trim()
        if (!prompt) throw new Error('Prompt is empty.')
        const tid = await ensureThread()
        const t = currentThread.value
        if (t?.running) {
          await api.post(`threads/${tid}/queue`, { text: prompt, attachments: [] })
          toast('Queued task in this thread', 'info')
          result = { dispatched: true, queued: true, thread_id: tid }
        } else {
          await api.post(`threads/${tid}/send`, { text: prompt, attachments: [] })
          void loadThreads()
          const sname = seatById(t?.seat || live.target.seat)?.name || 'agent'
          toast(`Dispatched to ${sname} in this thread`, 'success')
          result = { dispatched: true, queued: false, thread_id: tid, seat: sname }
        }
        break
      }
      default:
        throw new Error(`Unknown tool: ${name}`)
    }
    void emitThreadEvent('tool', { id: callId, name, summary, status: 'ok', output: JSON.stringify(result, null, 2).slice(0, 2000) })
    return result
  } catch (e: any) {
    const msg = e?.message || 'Tool execution failed'
    void emitThreadEvent('tool', { id: callId, name, summary, status: 'error', output: msg })
    return { error: msg }
  }
}

// -----------------------------------------------------------------------------
// Active transport handles
// -----------------------------------------------------------------------------

let timerHandle = 0
let idleMuteTimer = 0
let ws: WebSocket | null = null
let mic: MicCapture | null = null
let player: PcmPlayer | null = null
let pc: RTCPeerConnection | null = null
let dc: RTCDataChannel | null = null
let remoteAudioEl: HTMLAudioElement | null = null
let remoteAudioCtx: AudioContext | null = null
let remoteLevelRaf = 0
let seatDictation: DictationSession | null = null
let seatSendCb: ((spoken: string) => Promise<void>) | null = null
let geminiResumptionHandle = ''
let geminiSetupDone = false
let geminiReconnecting = false

function startClock() {
  window.clearInterval(timerHandle)
  live.startedAt = Date.now()
  live.elapsedSecs = 0
  timerHandle = window.setInterval(() => {
    if (live.startedAt) live.elapsedSecs = Math.max(0, Math.floor((Date.now() - live.startedAt) / 1000))
  }, 1000)
}

function stopClock() {
  window.clearInterval(timerHandle)
  timerHandle = 0
}

function clearIdleMuteTimer() {
  window.clearTimeout(idleMuteTimer)
  idleMuteTimer = 0
}

function cleanupTransports() {
  clearIdleMuteTimer()
  stopClock()
  geminiSetupDone = false
  if (live.streamingUser.trim()) commitStreamingUser()
  if (live.streamingAssistant.trim()) commitStreamingAssistant()
  live.streamingUser = ''
  live.streamingAssistant = ''

  if (ws) {
    try {
      ws.onclose = null
      ws.onerror = null
      ws.onmessage = null
      ws.close(1000, 'client_closed')
    } catch {
      /* ignore */
    }
    ws = null
  }
  if (mic) {
    mic.stop()
    mic = null
  }
  if (player) {
    player.close()
    player = null
  }
  if (dc) {
    try {
      dc.close()
    } catch {
      /* ignore */
    }
    dc = null
  }
  if (pc) {
    try {
      pc.close()
    } catch {
      /* ignore */
    }
    pc = null
  }
  if (remoteAudioEl) {
    try {
      remoteAudioEl.pause()
      remoteAudioEl.srcObject = null
    } catch {
      /* ignore */
    }
    remoteAudioEl = null
  }
  cancelAnimationFrame(remoteLevelRaf)
  remoteLevelRaf = 0
  if (remoteAudioCtx) {
    void remoteAudioCtx.close().catch(() => {})
    remoteAudioCtx = null
  }
  if (seatDictation) {
    seatDictation.cancel()
    seatDictation = null
  }
  stopSpeaking()
  voiceState.micLevel = 0
  voiceState.outputLevel = 0
}

// -----------------------------------------------------------------------------
// Gemini 4 Live (`gemini-4-live`) WebSocket driver — streams into THIS thread
// -----------------------------------------------------------------------------

function geminiDeclarations() {
  return LIVE_TOOLS.map((t) => ({
    name: t.name,
    description: t.description,
    behavior: 'NON_BLOCKING',
    parameters: {
      type: 'OBJECT',
      properties: Object.fromEntries(
        Object.entries(t.parameters.properties || {}).map(([k, v]: [string, any]) => [
          k,
          { type: String(v.type || 'string').toUpperCase(), description: v.description },
        ]),
      ),
      ...(t.parameters.required ? { required: t.parameters.required } : {}),
    },
  }))
}

async function connectGeminiLive(session: any, resumeHandle = '') {
  const voiceName = session.voice || setting('voice.gemini_voice', 'Kore') || 'Kore'
  const thinking = (session.thinking_level || setting('voice.gemini_thinking', 'minimal') || 'minimal').toLowerCase()
  const model = session.model || 'gemini-4-live'

  live.activeMode = 'gemini'
  live.model = model
  live.voice = voiceName
  live.thinkingLevel = thinking
  live.pausedForIdle = false

  player = new PcmPlayer({
    onLevel: (lvl) => (voiceState.outputLevel = lvl),
    onPlaying: (playing) => {
      if (live.phase === 'idle' || live.phase === 'error') return
      if (playing) setPhase('speaking')
      else if (live.muted) setPhase('muted')
      else setPhase('listening')
    },
  })

  const socket = new WebSocket(session.ws_url)
  ws = socket
  geminiSetupDone = false

  const generationConfig: Record<string, any> = {
    responseModalities: ['AUDIO'],
    speechConfig: {
      voiceConfig: {
        prebuiltVoiceConfig: { voiceName },
      },
    },
  }
  if (thinking === 'low' || thinking === 'medium' || thinking === 'high') {
    generationConfig.thinkingConfig = { thinkingLevel: thinking.toUpperCase() }
  }

  const setupMsg: Record<string, any> = {
    setup: {
      model: `models/${model}`,
      generationConfig,
      systemInstruction: {
        parts: [{ text: buildSystemInstruction(session.context_brief || '') }],
      },
      tools: [{ functionDeclarations: geminiDeclarations() }],
      inputAudioTranscription: {},
      outputAudioTranscription: {},
      contextWindowCompression: { slidingWindow: {} },
      sessionResumption: resumeHandle ? { handle: resumeHandle } : {},
    },
  }

  await new Promise<void>((resolve, reject) => {
    const timeout = window.setTimeout(() => reject(new Error('Timed out connecting to Gemini 4 Live.')), 12000)

    socket.onopen = () => {
      socket.send(JSON.stringify(setupMsg))
    }

    socket.onerror = () => {
      window.clearTimeout(timeout)
      reject(new Error('WebSocket error connecting to Gemini 4 Live.'))
    }

    socket.onclose = (ev) => {
      window.clearTimeout(timeout)
      if (!geminiSetupDone) {
        reject(new Error(ev.reason || `Gemini 4 Live closed before setup completed (${ev.code}).`))
        return
      }
      if (ws !== socket || geminiReconnecting) return
      if (ev.code === 1000) {
        stopLiveSession()
        return
      }
      if (ev.code === 1008 && /inactivity/i.test(ev.reason || '')) {
        live.pausedForIdle = true
        toast('Gemini 4 Live paused after 2 minutes of inactivity.', 'info')
        stopLiveSession(true)
        return
      }
      live.error = ev.reason || `Gemini 4 Live disconnected (code ${ev.code}).`
      setPhase('error')
      cleanupTransports()
    }

    socket.onmessage = async (ev) => {
      const raw = typeof ev.data === 'string' ? ev.data : await (ev.data as Blob).text()
      let msg: any
      try {
        msg = JSON.parse(raw)
      } catch {
        return
      }

      if (msg.setupComplete) {
        window.clearTimeout(timeout)
        geminiSetupDone = true
        resolve()
        return
      }

      if (msg.usageMetadata) {
        live.usage.totalTokens = msg.usageMetadata.totalTokenCount || live.usage.totalTokens
        live.usage.cachedTokens = msg.usageMetadata.cachedContentTokenCount || live.usage.cachedTokens
      }

      if (msg.sessionResumptionUpdate?.resumable && msg.sessionResumptionUpdate?.newHandle) {
        geminiResumptionHandle = msg.sessionResumptionUpdate.newHandle
      }

      if (msg.goAway && !geminiReconnecting) {
        geminiReconnecting = true
        void reconnectGeminiSession()
        return
      }

      const sc = msg.serverContent
      if (sc) {
        if (sc.interrupted) {
          player?.interrupt()
          commitStreamingAssistant()
          if (!live.muted) setPhase('listening')
        }
        if (sc.inputTranscription?.text) {
          if (live.streamingAssistant.trim()) commitStreamingAssistant()
          live.streamingUser += sc.inputTranscription.text
        }
        if (sc.outputTranscription?.text) {
          if (live.streamingUser.trim()) commitStreamingUser()
          live.streamingAssistant += sc.outputTranscription.text
        }
        if (sc.modelTurn?.parts) {
          if (live.streamingUser.trim()) commitStreamingUser()
          for (const part of sc.modelTurn.parts) {
            if (part.inlineData?.data) {
              const rate = /rate=(\d+)/.exec(part.inlineData.mimeType || '')?.[1]
              player?.enqueueBase64Pcm(part.inlineData.data, rate ? Number(rate) : 24000)
            } else if (part.text && !part.thought) {
              live.streamingAssistant += part.text
            }
          }
        }
        if (sc.interactionStatus === 'IN_PROGRESS' && live.phase !== 'speaking') {
          setPhase('thinking')
        }
        if (sc.interactionStatus === 'IDLE' || (thinking === 'minimal' && sc.turnComplete)) {
          commitStreamingAssistant()
          if (live.phase === 'thinking') {
            setPhase(live.muted ? 'muted' : 'listening')
          }
        }
      }

      if (msg.toolCall?.functionCalls?.length) {
        if (live.streamingUser.trim()) commitStreamingUser()
        setPhase('thinking')
        for (const call of msg.toolCall.functionCalls) {
          void (async () => {
            const response = await runKeystoneTool(call.name, call.args || {})
            if (ws && ws.readyState === WebSocket.OPEN) {
              ws.send(
                JSON.stringify({
                  toolResponse: {
                    functionResponses: [{ id: call.id, name: call.name, response }],
                  },
                }),
              )
            }
          })()
        }
      }
    }
  })

  mic = await startMicCapture({
    onLevel: (lvl) => (voiceState.micLevel = lvl),
    onPcm16k: (pcm) => {
      if (!ws || ws.readyState !== WebSocket.OPEN || !geminiSetupDone || live.muted) return
      ws.send(
        JSON.stringify({
          realtimeInput: {
            audio: {
              data: int16ToBase64(pcm),
              mimeType: 'audio/pcm;rate=16000',
            },
          },
        }),
      )
    },
  })
  if (live.muted) mic.setMuted(true)
  setPhase(live.muted ? 'muted' : 'listening')
}

async function reconnectGeminiSession() {
  const handle = geminiResumptionHandle
  try {
    const sess = await api.post('voice/live/session', {
      provider: 'gemini',
      project_id: project.value?.id || '',
      thread_id: live.threadId || state.threadId || '',
      voice: live.voice,
      thinking_level: live.thinkingLevel,
    })
    cleanupTransports()
    startClock()
    await connectGeminiLive(sess, handle)
  } catch (e: any) {
    live.error = e?.message || 'Could not refresh Gemini 4 Live session.'
    setPhase('error')
    cleanupTransports()
  } finally {
    geminiReconnecting = false
  }
}

// -----------------------------------------------------------------------------
// OpenAI Realtime (`gpt-realtime`) WebRTC driver — streams into THIS thread
// -----------------------------------------------------------------------------

function openaiTools() {
  return LIVE_TOOLS.map((t) => ({
    type: 'function',
    name: t.name,
    description: t.description,
    parameters: t.parameters,
  }))
}

async function connectOpenAiLive(session: any) {
  live.activeMode = 'openai'
  live.model = session.model || 'gpt-realtime'
  live.voice = session.voice || setting('voice.openai_voice', 'marin') || 'marin'

  if (!navigator.mediaDevices?.getUserMedia || typeof RTCPeerConnection === 'undefined') {
    throw new Error('WebRTC audio is not available in this environment.')
  }
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
    video: false,
  })

  const AudioCtx = window.AudioContext || (window as any).webkitAudioContext
  const ctx: AudioContext = new AudioCtx()
  remoteAudioCtx = ctx
  const micSrc = ctx.createMediaStreamSource(stream)
  const micAnalyser = ctx.createAnalyser()
  micAnalyser.fftSize = 128
  micSrc.connect(micAnalyser)
  const micBuf = new Uint8Array(micAnalyser.frequencyBinCount)

  let outAnalyser: AnalyserNode | null = null
  let outBuf = new Uint8Array(64)

  const pump = () => {
    if (!pc) return
    if (!live.muted) {
      micAnalyser.getByteTimeDomainData(micBuf)
      let s = 0
      for (let i = 0; i < micBuf.length; i++) {
        const v = (micBuf[i] - 128) / 128
        s += v * v
      }
      voiceState.micLevel = Math.min(1, Math.sqrt(s / micBuf.length) * 6.5)
    } else {
      voiceState.micLevel = 0
    }
    if (outAnalyser) {
      outAnalyser.getByteTimeDomainData(outBuf)
      let s = 0
      for (let i = 0; i < outBuf.length; i++) {
        const v = (outBuf[i] - 128) / 128
        s += v * v
      }
      const lvl = Math.min(1, Math.sqrt(s / outBuf.length) * 5.2)
      voiceState.outputLevel = lvl
      if (lvl > 0.04 && live.phase !== 'speaking') setPhase('speaking')
    }
    remoteLevelRaf = requestAnimationFrame(pump)
  }

  const peer = new RTCPeerConnection()
  pc = peer
  const [audioTrack] = stream.getAudioTracks()
  if (audioTrack) peer.addTrack(audioTrack, stream)

  mic = {
    stream,
    setMuted(m: boolean) {
      for (const t of stream.getAudioTracks()) t.enabled = !m
    },
    stop() {
      for (const t of stream.getTracks()) t.stop()
    },
  }

  const el = document.createElement('audio')
  el.autoplay = true
  remoteAudioEl = el
  peer.ontrack = (ev) => {
    const remoteStream = ev.streams[0]
    if (!remoteStream) return
    el.srcObject = remoteStream
    void el.play().catch(() => {})
    try {
      const rSrc = ctx.createMediaStreamSource(remoteStream)
      outAnalyser = ctx.createAnalyser()
      outAnalyser.fftSize = 128
      rSrc.connect(outAnalyser)
      outBuf = new Uint8Array(outAnalyser.frequencyBinCount)
    } catch {
      /* ignore */
    }
  }

  const channel = peer.createDataChannel('oai-events')
  dc = channel

  channel.onopen = () => {
    channel.send(
      JSON.stringify({
        type: 'session.update',
        session: {
          instructions: buildSystemInstruction(session.context_brief || ''),
          voice: live.voice,
          input_audio_transcription: { model: 'whisper-1' },
          turn_detection: { type: 'server_vad' },
          tools: openaiTools(),
          tool_choice: 'auto',
        },
      }),
    )
    setPhase(live.muted ? 'muted' : 'listening')
    pump()
  }

  channel.onmessage = (ev) => {
    let msg: any
    try {
      msg = JSON.parse(ev.data)
    } catch {
      return
    }
    switch (msg.type) {
      case 'input_audio_buffer.speech_started':
        commitStreamingAssistant()
        setPhase('listening')
        break
      case 'conversation.item.input_audio_transcription.completed':
        if (msg.transcript?.trim()) {
          void emitThreadEvent('user', { text: msg.transcript.trim(), model: live.model, voice: true })
        }
        break
      case 'response.audio_transcript.delta':
      case 'response.output_audio_transcript.delta':
        if (msg.delta) {
          live.streamingAssistant += msg.delta
          setPhase('speaking')
        }
        break
      case 'response.audio_transcript.done':
      case 'response.output_audio_transcript.done':
      case 'response.done':
        commitStreamingAssistant()
        if (msg.response?.usage?.total_tokens) {
          live.usage.totalTokens += msg.response.usage.total_tokens
        }
        setPhase(live.muted ? 'muted' : 'listening')
        break
      case 'response.function_call_arguments.done': {
        const name = msg.name || ''
        const callId = msg.call_id || ''
        let args: Record<string, any> = {}
        try {
          args = JSON.parse(msg.arguments || '{}')
        } catch {
          args = {}
        }
        setPhase('thinking')
        void (async () => {
          const out = await runKeystoneTool(name, args)
          if (dc && dc.readyState === 'open') {
            dc.send(
              JSON.stringify({
                type: 'conversation.item.create',
                item: { type: 'function_call_output', call_id: callId, output: JSON.stringify(out) },
              }),
            )
            dc.send(JSON.stringify({ type: 'response.create' }))
          }
        })()
        break
      }
      case 'error':
        live.error = msg.error?.message || 'OpenAI Realtime error'
        break
    }
  }

  peer.onconnectionstatechange = () => {
    if (peer.connectionState === 'failed' || peer.connectionState === 'disconnected') {
      live.error = 'OpenAI Realtime connection ended.'
      setPhase('error')
      cleanupTransports()
    }
  }

  const offer = await peer.createOffer()
  await peer.setLocalDescription(offer)

  const resp = await fetch(session.webrtc_url, {
    method: 'POST',
    body: offer.sdp,
    headers: {
      Authorization: `Bearer ${session.client_secret}`,
      'Content-Type': 'application/sdp',
    },
  })
  if (!resp.ok) {
    const errText = await resp.text().catch(() => '')
    throw new Error(`OpenAI Realtime handshake failed (${resp.status}): ${errText.slice(0, 180)}`)
  }
  const answerSdp = await resp.text()
  await peer.setRemoteDescription({ type: 'answer', sdp: answerSdp })
}

// -----------------------------------------------------------------------------
// Active Seat Hands-Free Voice Loop — drives Workspace's selected seat/model/mode
// -----------------------------------------------------------------------------

export function listenNextSeatTurn() {
  if (live.activeMode !== 'seat' || live.muted || live.phase === 'idle' || live.phase === 'error') return
  seatDictation?.cancel()
  setPhase('listening')
  const dict = new DictationSession({
    autoStopOnSilence: true,
    onLevel: (lvl) => (voiceState.micLevel = lvl),
    onInterim: (txt) => (live.streamingUser = txt),
    onState: (s) => {
      if (live.activeMode !== 'seat') return
      if (s === 'transcribing') setPhase('thinking')
    },
    onError: (msg) => {
      if (live.activeMode !== 'seat') return
      live.error = msg
      setPhase('error')
    },
    onFinal: async (spoken) => {
      live.streamingUser = ''
      if (live.activeMode !== 'seat') return
      const clean = spoken.trim()
      if (!clean) {
        if (!live.muted) listenNextSeatTurn()
        return
      }
      setPhase('thinking')
      try {
        if (seatSendCb) {
          await seatSendCb(clean)
        } else {
          const tid = await ensureThread()
          await api.post(`threads/${tid}/send`, { text: clean, attachments: [] })
        }
      } catch (e: any) {
        toast(e?.message || 'Could not send voice turn', 'error')
        if (!live.muted) listenNextSeatTurn()
      }
    },
  })
  seatDictation = dict
  void dict.start()
}

/** Called by Workspace when the active seat finishes a turn while Seat Voice Loop is running. */
export async function onSeatVoiceTurnEnd(replyText: string, replyId: string) {
  if (live.activeMode !== 'seat' || !voiceState.liveActive) return
  if (replyText.trim() && voiceAutoSpeakEnabled()) {
    setPhase('speaking')
    await speakText(replyText, { id: replyId })
  }
  if (live.activeMode === 'seat' && !live.muted && voiceState.liveActive) {
    listenNextSeatTurn()
  }
}

// -----------------------------------------------------------------------------
// Public controls (used directly by Workspace.vue)
// -----------------------------------------------------------------------------

export function syncLiveTarget(target: ThreadTarget) {
  live.target = { ...target }
  if (live.activeMode === 'seat') {
    const s = seatById(target.seat)
    live.model = s ? s.name : target.seat
  }
}

export async function startLiveSession(opts: {
  mode: LiveMode
  target: ThreadTarget
  onSeatSend?: (spoken: string) => Promise<void>
  agentRunning?: boolean
}) {
  if (live.phase === 'connecting') return
  cleanupTransports()
  live.error = ''
  live.pausedForIdle = false
  live.muted = false
  live.usage = { totalTokens: 0, cachedTokens: 0 }
  live.target = { ...opts.target }
  seatSendCb = opts.onSeatSend || null
  geminiResumptionHandle = ''

  setPhase('connecting')
  startClock()

  try {
    const tid = await ensureThread()
    live.threadId = tid

    if (opts.mode === 'seat') {
      const s = seatById(opts.target.seat)
      if (!s) throw new Error('Select an installed agent seat first.')
      live.activeMode = 'seat'
      live.model = s.name
      const st = voiceState.status || (await refreshVoiceStatus())
      const tts = setting('voice.tts_engine', 'auto')
      const resolvedTts = tts === 'auto' ? st?.recommended_tts_provider || 'browser' : tts
      live.voice =
        resolvedTts === 'piper'
          ? `${localVoiceLabel()} · local`
          : resolvedTts === 'gemini'
            ? `Gemini (${setting('voice.gemini_voice', 'Kore')})`
            : resolvedTts === 'openai'
              ? `OpenAI (${setting('voice.openai_voice', 'marin')})`
              : resolvedTts === 'local_http'
                ? 'Local neural TTS'
                : 'System voice'
      if (opts.agentRunning) {
        setPhase('thinking')
      } else {
        listenNextSeatTurn()
      }
      return
    }

    const sess = await api.post('voice/live/session', {
      provider: opts.mode,
      project_id: project.value?.id || '',
      thread_id: tid,
    })

    if (sess.provider === 'gemini') {
      await connectGeminiLive(sess)
    } else if (sess.provider === 'openai') {
      await connectOpenAiLive(sess)
    } else {
      throw new Error('Could not start native live audio session.')
    }
  } catch (e: any) {
    live.error = e?.message || 'Could not start live voice session.'
    setPhase('error')
    cleanupTransports()
  }
}

export function stopLiveSession(keepPausedNotice = false) {
  cleanupTransports()
  live.activeMode = ''
  live.muted = false
  if (!keepPausedNotice) live.pausedForIdle = false
  setPhase('idle')
}

export function toggleLiveMute() {
  if (!voiceState.liveActive) return
  live.muted = !live.muted
  clearIdleMuteTimer()

  if (live.activeMode === 'gemini') {
    mic?.setMuted(live.muted)
    if (live.muted) {
      if (ws && ws.readyState === WebSocket.OPEN) {
        try {
          ws.send(JSON.stringify({ realtimeInput: { audioStreamEnd: true } }))
        } catch {
          /* ignore */
        }
      }
      setPhase('muted')
      idleMuteTimer = window.setTimeout(() => {
        if (live.muted && live.activeMode === 'gemini') {
          live.pausedForIdle = true
          toast('Gemini 4 Live paused while muted. Click Start to reconnect.', 'info')
          stopLiveSession(true)
        }
      }, 105_000)
    } else {
      setPhase('listening')
    }
    return
  }

  if (live.activeMode === 'openai') {
    mic?.setMuted(live.muted)
    setPhase(live.muted ? 'muted' : 'listening')
    return
  }

  if (live.activeMode === 'seat') {
    if (live.muted) {
      seatDictation?.cancel()
      seatDictation = null
      setPhase('muted')
    } else {
      listenNextSeatTurn()
    }
  }
}

export function interruptLive() {
  if (live.activeMode === 'gemini') {
    player?.interrupt()
    commitStreamingAssistant()
    if (!live.muted) setPhase('listening')
  } else if (live.activeMode === 'openai') {
    if (dc && dc.readyState === 'open') {
      dc.send(JSON.stringify({ type: 'response.cancel' }))
    }
    commitStreamingAssistant()
    if (!live.muted) setPhase('listening')
  } else if (live.activeMode === 'seat') {
    stopSpeaking()
    if (!live.muted) listenNextSeatTurn()
  }
}

/** Send a typed message directly into an active Gemini 4 Live or OpenAI Realtime session inside the thread. */
export async function sendTypedToNativeLive(raw: string): Promise<boolean> {
  const text = raw.trim()
  if (!text) return false
  if (live.activeMode === 'gemini' && ws && ws.readyState === WebSocket.OPEN) {
    void emitThreadEvent('user', { text, model: live.model, voice: true })
    ws.send(JSON.stringify({ realtimeInput: { text } }))
    setPhase('thinking')
    return true
  }
  if (live.activeMode === 'openai' && dc && dc.readyState === 'open') {
    void emitThreadEvent('user', { text, model: live.model, voice: true })
    dc.send(
      JSON.stringify({
        type: 'conversation.item.create',
        item: { type: 'message', role: 'user', content: [{ type: 'input_text', text }] },
      }),
    )
    dc.send(JSON.stringify({ type: 'response.create' }))
    setPhase('thinking')
    return true
  }
  return false
}
