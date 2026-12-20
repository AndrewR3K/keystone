// Shared client-side voice utilities: 16kHz PCM mic capture with VAD, 24kHz gapless PCM playback,
// WAV encoding, dictation (Web Speech / Gemini Live Transcribe / local-first backend STT),
// markdown-to-speech cleaning, and OS/API text-to-speech.

import { reactive } from 'vue'
import { api } from './api'
import { state, setting, settingBool } from './store'

export interface VoiceOption {
  id: string
  label: string
  hint?: string
}

export interface LocalVoiceOption extends VoiceOption {
  installed?: boolean
}

export interface LocalInstallSnapshot {
  state: 'idle' | 'running' | 'ok' | 'failed'
  step: string
  detail: string
  percent: number
  downloaded_bytes: number
  total_bytes: number
  error: string
}

export interface VoiceStatus {
  gemini: {
    configured: boolean
    source: 'env' | 'saved' | 'none'
    live_model: string
    transcribe_live_model: string
    stt_model: string
    tts_model?: string
  }
  openai: {
    configured: boolean
    source: 'env' | 'saved' | 'none'
    live_model: string
    stt_model: string
    tts_model: string
  }
  local_pack: {
    ready: boolean
    piper_ready: boolean
    whisper_ready: boolean
    installed_voices: string[]
    available_voices: LocalVoiceOption[]
    install: LocalInstallSnapshot
  }
  local_whisper_cli: {
    found: boolean
    ready: boolean
    path: string
    model: string
  }
  local_whisper_http: {
    configured: boolean
    url: string
  }
  local_tts_http: {
    configured: boolean
    url: string
  }
  windows_speech: {
    supported: boolean
  }
  recommended_live_provider: 'gemini' | 'openai' | 'local'
  recommended_stt_provider: string
  recommended_tts_provider?: 'piper' | 'local_http' | 'gemini' | 'openai' | 'browser'
  gemini_voices: VoiceOption[]
  openai_voices: VoiceOption[]
}

export type LivePhase = 'idle' | 'connecting' | 'listening' | 'thinking' | 'speaking' | 'muted' | 'error'

export const voiceState = reactive({
  status: null as VoiceStatus | null,
  installing: false,
  speaking: false,
  speakingId: '',
  speakingEngine: '',
  dictating: false,
  transcribing: false,
  liveActive: false,
  livePhase: 'idle' as LivePhase,
  micLevel: 0,
  outputLevel: 0,
  interimText: '',
})

export function localVoiceLabel(id = ''): string {
  const wanted = id || setting('voice.local_voice', 'en_US-lessac-medium')
  const match = voiceState.status?.local_pack?.available_voices?.find((v) => v.id === wanted)
  if (match) return match.label
  if (wanted.includes('ryan')) return 'Ryan (US)'
  if (wanted.includes('amy')) return 'Amy (US)'
  if (wanted.includes('cori')) return 'Cori (UK)'
  return 'Lessac (US)'
}

export function hasNeuralTtsReady(st: VoiceStatus | null = voiceState.status): boolean {
  if (!st) return false
  return !!(st.local_pack?.piper_ready || st.local_tts_http?.configured || st.gemini?.configured || st.openai?.configured)
}

let installPollPromise: Promise<boolean> | null = null

export function pollLocalVoiceInstall(): Promise<boolean> {
  if (installPollPromise) return installPollPromise
  installPollPromise = (async () => {
    voiceState.installing = true
    try {
      while (true) {
        const res = await api.get('voice/local/install')
        if (res?.status) {
          voiceState.status = res.status
          state.voice = res.status
        }
        const snap: LocalInstallSnapshot | undefined = res?.install || res?.status?.local_pack?.install
        if (!snap || snap.state !== 'running') {
          voiceState.installing = false
          if (snap?.state === 'ok') {
            try {
              state.settings = await api.get('settings')
            } catch {
              /* ignore */
            }
            return true
          }
          return false
        }
        await new Promise((r) => setTimeout(r, 350))
      }
    } catch {
      voiceState.installing = false
      return false
    } finally {
      installPollPromise = null
    }
  })()
  return installPollPromise
}

export async function installLocalVoicePack(voiceId = ''): Promise<boolean> {
  voiceState.installing = true
  try {
    const res = await api.post('voice/local/install', voiceId ? { voice: voiceId } : {})
    if (res?.status) {
      voiceState.status = res.status
      state.voice = res.status
    }
    return await pollLocalVoiceInstall()
  } catch (e) {
    voiceState.installing = false
    throw e
  }
}

export async function removeLocalVoicePack(): Promise<VoiceStatus | null> {
  const s = (await api.del('voice/local')) as VoiceStatus
  voiceState.status = s
  state.voice = s
  voiceState.installing = false
  return s
}

export async function refreshVoiceStatus(): Promise<VoiceStatus | null> {
  try {
    const s = (await api.get('voice/status')) as VoiceStatus
    voiceState.status = s
    state.voice = s
    voiceState.installing = s.local_pack?.install?.state === 'running'
    if (voiceState.installing) void pollLocalVoiceInstall()
    return s
  } catch {
    return voiceState.status
  }
}

export function browserSpeechSupported(): boolean {
  const w = window as any
  return !!(w.SpeechRecognition || w.webkitSpeechRecognition)
}

export function micSupported(): boolean {
  return !!navigator.mediaDevices?.getUserMedia
}

export function speechSynthesisSupported(): boolean {
  return typeof window !== 'undefined' && 'speechSynthesis' in window
}

// -----------------------------------------------------------------------------
// PCM / WAV encoding & base64 helpers
// -----------------------------------------------------------------------------

export function downsampleTo16k(input: Float32Array, fromRate: number): Int16Array {
  if (fromRate === 16000) {
    const out = new Int16Array(input.length)
    for (let i = 0; i < input.length; i++) {
      const s = Math.max(-1, Math.min(1, input[i]))
      out[i] = s < 0 ? s * 0x8000 : s * 0x7fff
    }
    return out
  }
  const ratio = fromRate / 16000
  const outLen = Math.max(1, Math.floor(input.length / ratio))
  const out = new Int16Array(outLen)
  for (let i = 0; i < outLen; i++) {
    const pos = i * ratio
    const idx = Math.floor(pos)
    const frac = pos - idx
    const a = input[idx] ?? 0
    const b = input[Math.min(idx + 1, input.length - 1)] ?? a
    const s = Math.max(-1, Math.min(1, a + (b - a) * frac))
    out[i] = s < 0 ? s * 0x8000 : s * 0x7fff
  }
  return out
}

export function bytesToBase64(bytes: Uint8Array): string {
  let bin = ''
  const chunk = 0x8000
  for (let i = 0; i < bytes.length; i += chunk) {
    const sub = bytes.subarray(i, i + chunk)
    bin += String.fromCharCode(...sub)
  }
  return btoa(bin)
}

export function int16ToBase64(pcm: Int16Array): string {
  return bytesToBase64(new Uint8Array(pcm.buffer, pcm.byteOffset, pcm.byteLength))
}

export function base64ToInt16(b64: string): Int16Array {
  const bin = atob(b64)
  const len = bin.length
  const bytes = new Uint8Array(len)
  for (let i = 0; i < len; i++) bytes[i] = bin.charCodeAt(i)
  return new Int16Array(bytes.buffer, 0, Math.floor(len / 2))
}

export function encodeWavBase64(chunks: Int16Array[], sampleRate = 16000): string {
  let totalSamples = 0
  for (const c of chunks) totalSamples += c.length
  const dataBytes = totalSamples * 2
  const buf = new ArrayBuffer(44 + dataBytes)
  const view = new DataView(buf)
  const writeStr = (off: number, s: string) => {
    for (let i = 0; i < s.length; i++) view.setUint8(off + i, s.charCodeAt(i))
  }
  writeStr(0, 'RIFF')
  view.setUint32(4, 36 + dataBytes, true)
  writeStr(8, 'WAVE')
  writeStr(12, 'fmt ')
  view.setUint32(16, 16, true) // PCM fmt chunk size
  view.setUint16(20, 1, true) // PCM format
  view.setUint16(22, 1, true) // mono
  view.setUint32(24, sampleRate, true)
  view.setUint32(28, sampleRate * 2, true) // byte rate
  view.setUint16(32, 2, true) // block align
  view.setUint16(34, 16, true) // bits per sample
  writeStr(36, 'data')
  view.setUint32(40, dataBytes, true)

  const out = new Int16Array(buf, 44, totalSamples)
  let offset = 0
  for (const c of chunks) {
    out.set(c, offset)
    offset += c.length
  }
  return bytesToBase64(new Uint8Array(buf))
}

// -----------------------------------------------------------------------------
// 16kHz PCM microphone capture with AudioWorklet (+ ScriptProcessor fallback)
// -----------------------------------------------------------------------------

const WORKLET_CODE = `
class KeystonePcmProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this._buf = [];
    this._len = 0;
  }
  process(inputs) {
    const ch = inputs[0]?.[0];
    if (!ch || !ch.length) return true;
    const copy = new Float32Array(ch.length);
    copy.set(ch);
    this._buf.push(copy);
    this._len += copy.length;
    if (this._len >= 2048) {
      const merged = new Float32Array(this._len);
      let off = 0;
      for (const b of this._buf) {
        merged.set(b, off);
        off += b.length;
      }
      this._buf = [];
      this._len = 0;
      this.port.postMessage(merged, [merged.buffer]);
    }
    return true;
  }
}
registerProcessor('keystone-pcm', KeystonePcmProcessor);
`

export interface MicCaptureOptions {
  onPcm16k: (pcm: Int16Array, rms: number) => void
  onLevel?: (level: number) => void
  deviceId?: string
}

export interface MicCapture {
  stream: MediaStream
  stop: () => void
  setMuted: (muted: boolean) => void
}

export async function startMicCapture(opts: MicCaptureOptions): Promise<MicCapture> {
  if (!micSupported()) {
    throw new Error('Microphone access is not available in this browser or window.')
  }
  const constraints: MediaStreamConstraints = {
    audio: {
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
      channelCount: 1,
      ...(opts.deviceId ? { deviceId: { ideal: opts.deviceId } } : {}),
    },
    video: false,
  }
  let stream: MediaStream
  try {
    stream = await navigator.mediaDevices.getUserMedia(constraints)
  } catch (e: any) {
    if (e?.name === 'NotAllowedError' || e?.name === 'PermissionDeniedError') {
      throw new Error('Microphone permission was denied. Allow microphone access and try again.')
    }
    if (e?.name === 'NotFoundError') {
      throw new Error('No microphone was found on this machine.')
    }
    throw new Error(e?.message || 'Could not open the microphone.')
  }

  const AudioCtx = window.AudioContext || (window as any).webkitAudioContext
  const ctx: AudioContext = new AudioCtx()
  if (ctx.state === 'suspended') {
    await ctx.resume().catch(() => {})
  }
  const source = ctx.createMediaStreamSource(stream)
  const sink = ctx.createGain()
  sink.gain.value = 0
  sink.connect(ctx.destination)

  let muted = false
  let stopped = false
  let workletNode: AudioWorkletNode | null = null
  let scriptNode: ScriptProcessorNode | null = null
  let workletUrl = ''

  const handleFloat = (frame: Float32Array) => {
    if (stopped) return
    if (muted) {
      opts.onLevel?.(0)
      return
    }
    let sum = 0
    for (let i = 0; i < frame.length; i++) sum += frame[i] * frame[i]
    const rms = Math.sqrt(sum / Math.max(1, frame.length))
    const norm = Math.min(1, rms * 6.5)
    opts.onLevel?.(norm)
    const pcm = downsampleTo16k(frame, ctx.sampleRate)
    opts.onPcm16k(pcm, rms)
  }

  let usedWorklet = false
  if (ctx.audioWorklet && typeof Blob !== 'undefined') {
    try {
      const blob = new Blob([WORKLET_CODE], { type: 'application/javascript' })
      workletUrl = URL.createObjectURL(blob)
      await ctx.audioWorklet.addModule(workletUrl)
      workletNode = new AudioWorkletNode(ctx, 'keystone-pcm')
      workletNode.port.onmessage = (e) => {
        if (e.data instanceof Float32Array) handleFloat(e.data)
      }
      source.connect(workletNode)
      workletNode.connect(sink)
      usedWorklet = true
    } catch {
      usedWorklet = false
    }
  }

  if (!usedWorklet) {
    scriptNode = ctx.createScriptProcessor(2048, 1, 1)
    scriptNode.onaudioprocess = (ev) => {
      const ch = ev.inputBuffer.getChannelData(0)
      handleFloat(ch)
    }
    source.connect(scriptNode)
    scriptNode.connect(sink)
  }

  return {
    stream,
    setMuted(m: boolean) {
      muted = m
      for (const track of stream.getAudioTracks()) track.enabled = !m
      if (m) opts.onLevel?.(0)
    },
    stop() {
      if (stopped) return
      stopped = true
      opts.onLevel?.(0)
      try {
        workletNode?.disconnect()
        scriptNode?.disconnect()
        source.disconnect()
        sink.disconnect()
      } catch {
        /* already disconnected */
      }
      if (workletUrl) URL.revokeObjectURL(workletUrl)
      for (const track of stream.getTracks()) track.stop()
      void ctx.close().catch(() => {})
    },
  }
}

// -----------------------------------------------------------------------------
// 24kHz gapless PCM audio playback queue (for Gemini 4 Live output)
// -----------------------------------------------------------------------------

export class PcmPlayer {
  private ctx: AudioContext | null = null
  private analyser: AnalyserNode | null = null
  private nextTime = 0
  private active = new Set<AudioBufferSourceNode>()
  private raf = 0
  private levelBuf = new Uint8Array(64)
  private onLevel?: (n: number) => void
  private onPlaying?: (playing: boolean) => void
  private isPlaying = false

  constructor(opts: { onLevel?: (n: number) => void; onPlaying?: (playing: boolean) => void } = {}) {
    this.onLevel = opts.onLevel
    this.onPlaying = opts.onPlaying
  }

  private ensure(): AudioContext {
    if (!this.ctx) {
      const AudioCtx = window.AudioContext || (window as any).webkitAudioContext
      this.ctx = new AudioCtx({ sampleRate: 24000 })
      this.analyser = this.ctx.createAnalyser()
      this.analyser.fftSize = 128
      this.analyser.connect(this.ctx.destination)
      this.levelBuf = new Uint8Array(this.analyser.frequencyBinCount)
      this.pumpLevel()
    }
    if (this.ctx.state === 'suspended') {
      void this.ctx.resume().catch(() => {})
    }
    return this.ctx
  }

  private pumpLevel() {
    if (!this.ctx || !this.analyser) return
    if (this.active.size > 0) {
      this.analyser.getByteTimeDomainData(this.levelBuf)
      let sum = 0
      for (let i = 0; i < this.levelBuf.length; i++) {
        const v = (this.levelBuf[i] - 128) / 128
        sum += v * v
      }
      const rms = Math.sqrt(sum / this.levelBuf.length)
      this.onLevel?.(Math.min(1, rms * 5.2))
    } else {
      this.onLevel?.(0)
    }
    this.raf = requestAnimationFrame(() => this.pumpLevel())
  }

  enqueueBase64Pcm(b64: string, sampleRate = 24000) {
    const pcm = base64ToInt16(b64)
    if (!pcm.length) return
    const ctx = this.ensure()
    const buf = ctx.createBuffer(1, pcm.length, sampleRate)
    const ch = buf.getChannelData(0)
    for (let i = 0; i < pcm.length; i++) ch[i] = pcm[i] / 0x8000

    const src = ctx.createBufferSource()
    src.buffer = buf
    src.connect(this.analyser || ctx.destination)

    const now = ctx.currentTime
    if (this.nextTime < now + 0.015) this.nextTime = now + 0.025
    const startAt = this.nextTime
    this.nextTime += buf.duration

    this.active.add(src)
    if (!this.isPlaying) {
      this.isPlaying = true
      this.onPlaying?.(true)
    }
    src.onended = () => {
      this.active.delete(src)
      if (this.active.size === 0 && this.isPlaying) {
        this.isPlaying = false
        this.onPlaying?.(false)
        this.onLevel?.(0)
      }
    }
    src.start(startAt)
  }

  interrupt() {
    for (const src of this.active) {
      try {
        src.onended = null
        src.stop()
        src.disconnect()
      } catch {
        /* ignore */
      }
    }
    this.active.clear()
    this.nextTime = 0
    if (this.isPlaying) {
      this.isPlaying = false
      this.onPlaying?.(false)
    }
    this.onLevel?.(0)
  }

  close() {
    this.interrupt()
    cancelAnimationFrame(this.raf)
    this.raf = 0
    if (this.ctx) {
      void this.ctx.close().catch(() => {})
      this.ctx = null
      this.analyser = null
    }
  }
}

// -----------------------------------------------------------------------------
// Markdown -> natural spoken text + TTS engine (OS SpeechSynthesis + optional API)
// -----------------------------------------------------------------------------

export function markdownToSpeech(md: string): string {
  if (!md) return ''
  let codeBlocks = 0
  let s = md
    // Collapse fenced code blocks so TTS never drones through raw syntax.
    .replace(/```[\s\S]*?```/g, () => {
      codeBlocks++
      return codeBlocks === 1 ? ' Code block shown in the thread. ' : ' '
    })
    // Links -> readable label
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    // Strip HTML tags
    .replace(/<[^>]+>/g, ' ')
    // Inline code backticks
    .replace(/`([^`]+)`/g, '$1')
    // Markdown headings, emphasis, lists, blockquotes, horizontal rules, tables
    .replace(/^\s*#{1,6}\s+/gm, '')
    .replace(/^\s*[-*+]\s+/gm, '')
    .replace(/^\s*>\s?/gm, '')
    .replace(/^\s*\|?[-:| ]+\|?\s*$/gm, ' ')
    .replace(/\|/g, ', ')
    .replace(/[*_~]{1,3}/g, '')
    // Shorten bare URLs to domain
    .replace(/https?:\/\/([^/\s]+)[^\s]*/g, '$1')
    // Collapse whitespace
    .replace(/\s+/g, ' ')
    .trim()

  if (s.length > 2600) {
    const cut = s.slice(0, 2600)
    const lastStop = Math.max(cut.lastIndexOf('. '), cut.lastIndexOf('! '), cut.lastIndexOf('? '))
    s = (lastStop > 400 ? cut.slice(0, lastStop + 1) : cut) + ' The rest of the reply is in the thread.'
  }
  return s
}

function splitSpeechChunks(text: string, maxLen = 220): string[] {
  const sentences = text.match(/[^.!?]+[.!?]+(?:\s|$)|[^.!?]+$/g) || [text]
  const out: string[] = []
  let cur = ''
  for (const raw of sentences) {
    const s = raw.trim()
    if (!s) continue
    if (cur && cur.length + 1 + s.length > maxLen) {
      out.push(cur)
      cur = s
    } else {
      cur = cur ? `${cur} ${s}` : s
    }
  }
  if (cur) out.push(cur)
  return out
}

export function listBrowserVoices(): SpeechSynthesisVoice[] {
  if (!speechSynthesisSupported()) return []
  return window.speechSynthesis.getVoices() || []
}

export function pickBestBrowserVoice(wantedName = ''): SpeechSynthesisVoice | null {
  const voices = listBrowserVoices()
  if (!voices.length) return null
  if (wantedName) {
    const exact = voices.find((v) => v.name === wantedName)
    if (exact) return exact
  }
  const score = (v: SpeechSynthesisVoice): number => {
    let s = 0
    const n = v.name
    if (/^en\b/i.test(v.lang)) s += 20
    if (/en-US/i.test(v.lang)) s += 5
    // Prefer modern neural/online voices over robotic legacy Windows SAPI voices (David/Zira/Mark).
    if (/online \(natural\)/i.test(n)) s += 100
    if (/neural|natural/i.test(n)) s += 70
    if (/aria|andrew|ava|brian|emma|jenny|guy|google us english|samantha/i.test(n)) s += 40
    if (/microsoft (david|zira|mark)\b/i.test(n)) s -= 60
    if (v.default) s += 3
    return s
  }
  return [...voices].sort((a, b) => score(b) - score(a))[0] || null
}

let activeAudioEl: HTMLAudioElement | null = null
let activeAudioUrl = ''
let speakToken = 0

export function stopSpeaking() {
  speakToken++
  if (speechSynthesisSupported()) {
    try {
      window.speechSynthesis.cancel()
    } catch {
      /* ignore */
    }
  }
  if (activeAudioEl) {
    try {
      activeAudioEl.pause()
      activeAudioEl.src = ''
    } catch {
      /* ignore */
    }
    activeAudioEl = null
  }
  if (activeAudioUrl) {
    URL.revokeObjectURL(activeAudioUrl)
    activeAudioUrl = ''
  }
  voiceState.speaking = false
  voiceState.speakingId = ''
  voiceState.speakingEngine = ''
}

export async function speakText(rawText: string, opts: { id?: string; markdown?: boolean } = {}): Promise<void> {
  const text = opts.markdown === false ? rawText.trim() : markdownToSpeech(rawText)
  if (!text) return
  stopSpeaking()
  const myToken = ++speakToken
  voiceState.speaking = true
  voiceState.speakingId = opts.id || ''

  // Default to neural-first auto cascade (local neural TTS -> Gemini 3.8 Flash-Lite TTS -> OpenAI TTS -> best OS neural voice).
  const engine = setting('voice.tts_engine', 'auto')
  const rate = Math.max(0.6, Math.min(1.8, Number(setting('voice.tts_rate', '1.05')) || 1.05))

  if (engine !== 'browser') {
    try {
      const voice =
        engine === 'openai'
          ? setting('voice.openai_voice', 'marin')
          : engine === 'gemini'
            ? setting('voice.gemini_voice', 'Kore')
            : engine === 'piper' || (engine === 'auto' && voiceState.status?.local_pack?.piper_ready)
              ? setting('voice.local_voice', 'en_US-lessac-medium')
              : ''
      const r = await api.post('voice/speak', { text, engine, voice, speed: rate })
      if (myToken !== speakToken) return
      if (r?.audio_base64) {
        voiceState.speakingEngine = r.engine || engine
        const bin = atob(r.audio_base64)
        const bytes = new Uint8Array(bin.length)
        for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i)
        const blob = new Blob([bytes], { type: r.mime || 'audio/wav' })
        const url = URL.createObjectURL(blob)
        activeAudioUrl = url
        const el = new Audio(url)
        el.playbackRate = r.engine === 'openai' || r.engine === 'piper' || r.engine === 'local_http' ? 1.0 : rate
        activeAudioEl = el
        await new Promise<void>((resolve) => {
          const done = () => {
            if (myToken === speakToken) {
              voiceState.speaking = false
              voiceState.speakingId = ''
              voiceState.speakingEngine = ''
            }
            if (activeAudioUrl === url) {
              URL.revokeObjectURL(url)
              activeAudioUrl = ''
            }
            if (activeAudioEl === el) activeAudioEl = null
            resolve()
          }
          el.onended = done
          el.onerror = done
          void el.play().catch(done)
        })
        return
      }
    } catch {
      // Fall through cleanly to OS speech synthesis if API/local server failed.
      if (myToken !== speakToken) return
    }
  }

  if (!speechSynthesisSupported()) {
    if (myToken === speakToken) {
      voiceState.speaking = false
      voiceState.speakingId = ''
      voiceState.speakingEngine = ''
    }
    return
  }

  voiceState.speakingEngine = 'browser'
  const chosen = pickBestBrowserVoice(setting('voice.tts_voice', ''))
  const chunks = splitSpeechChunks(text)
  for (const chunk of chunks) {
    if (myToken !== speakToken) return
    await new Promise<void>((resolve) => {
      const u = new SpeechSynthesisUtterance(chunk)
      u.rate = rate
      if (chosen) u.voice = chosen
      u.onend = () => resolve()
      u.onerror = () => resolve()
      window.speechSynthesis.speak(u)
    })
  }
  if (myToken === speakToken) {
    voiceState.speaking = false
    voiceState.speakingId = ''
    voiceState.speakingEngine = ''
  }
}

// -----------------------------------------------------------------------------
// Dictation Session (Browser SpeechRecognition + Gemini Live Transcribe + WAV VAD fallback)
// -----------------------------------------------------------------------------

export interface DictationCallbacks {
  onInterim?: (text: string) => void
  onFinal: (text: string, engine: string) => void
  onError?: (msg: string) => void
  onState?: (s: 'listening' | 'transcribing' | 'idle') => void
  onLevel?: (n: number) => void
  /** Auto-finalize after silence when true (hands-free voice loop). */
  autoStopOnSilence?: boolean
  silenceMs?: number
}

export class DictationSession {
  private cb: DictationCallbacks
  private active = false
  private mode: 'none' | 'browser' | 'gemini_live' | 'wav' = 'none'
  private rec: any = null
  private capture: MicCapture | null = null
  private ws: WebSocket | null = null
  private wavChunks: Int16Array[] = []
  private speechDetected = false
  private lastSpeechAt = 0
  private startedAt = 0
  private browserBuffer = ''
  private silenceTimer = 0
  private geminiBuffer = ''
  private geminiReady = false
  private geminiPendingAudio: string[] = []

  constructor(cb: DictationCallbacks) {
    this.cb = cb
  }

  async start() {
    if (this.active) return
    this.active = true
    this.speechDetected = false
    this.lastSpeechAt = Date.now()
    this.startedAt = Date.now()
    this.wavChunks = []
    this.browserBuffer = ''
    this.geminiBuffer = ''
    this.geminiReady = false
    this.geminiPendingAudio = []

    const pref = setting('voice.stt_engine', 'auto')
    const st = voiceState.status || (await refreshVoiceStatus())

    // 1. Explicit Gemini streaming transcription (`gemini-transcribe-live-1`) or auto with Gemini key when no local Whisper is set.
    const wantGeminiLive =
      pref === 'gemini_live' ||
      (pref === 'gemini' && !!st?.gemini.configured) ||
      (pref === 'auto' && !st?.local_whisper_http.configured && !st?.local_whisper_cli.ready && !!st?.gemini.configured)

    if (wantGeminiLive && st?.gemini.configured) {
      try {
        await this.startGeminiTranscribe()
        return
      } catch {
        // Fall through cleanly to WAV/browser fallback.
        if (!this.active) return
      }
    }

    // 2. Explicit browser SpeechRecognition, or auto when no local Whisper / cloud key is configured.
    const wantBrowser =
      browserSpeechSupported() &&
      (pref === 'browser' ||
        (pref === 'auto' &&
          !st?.local_whisper_http.configured &&
          !st?.local_whisper_cli.ready &&
          !st?.gemini.configured &&
          !st?.openai.configured))

    if (wantBrowser) {
      const ok = this.startBrowserSpeech()
      if (ok) return
    }

    // 3. Universal PCM 16kHz WAV capture + VAD -> backend `/api/voice/transcribe` (local Whisper / Windows Speech / Gemini / OpenAI).
    await this.startWavCapture()
  }

  private startBrowserSpeech(): boolean {
    const w = window as any
    const SR = w.SpeechRecognition || w.webkitSpeechRecognition
    if (!SR) return false
    try {
      const rec = new SR()
      const lang = setting('voice.language', 'en')
      if (lang && lang !== 'auto') rec.lang = lang.includes('-') ? lang : `${lang}-US`
      rec.continuous = true
      rec.interimResults = true
      this.rec = rec
      this.mode = 'browser'
      voiceState.dictating = true
      voiceState.interimText = ''
      this.cb.onState?.('listening')

      const resetSilence = () => {
        window.clearTimeout(this.silenceTimer)
        if (!this.cb.autoStopOnSilence) return
        const ms = this.cb.silenceMs ?? Math.max(900, Number(setting('voice.vad_silence_ms', '1500')) || 1500)
        this.silenceTimer = window.setTimeout(() => {
          if (this.active && this.mode === 'browser' && this.browserBuffer.trim()) {
            void this.stop()
          }
        }, ms)
      }

      rec.onresult = (ev: any) => {
        if (!this.active) return
        let finals = ''
        let interim = ''
        for (let i = 0; i < ev.results.length; i++) {
          const r = ev.results[i]
          const t = r[0]?.transcript || ''
          if (r.isFinal) finals += t + ' '
          else interim += t
        }
        this.browserBuffer = (finals + interim).trim()
        voiceState.interimText = this.browserBuffer
        this.cb.onInterim?.(this.browserBuffer)
        if (this.browserBuffer) resetSilence()
      }

      rec.onerror = (ev: any) => {
        const code = ev?.error || ''
        if (!this.active) return
        // WebView2 and Chromium without Google Speech keys fire `network` or `service-not-allowed`.
        // Automatically switch to local/backend WAV capture!
        if (code === 'network' || code === 'service-not-allowed' || code === 'audio-capture') {
          window.clearTimeout(this.silenceTimer)
          try {
            rec.onend = null
            rec.abort()
          } catch {
            /* ignore */
          }
          this.rec = null
          this.mode = 'none'
          void this.startWavCapture()
          return
        }
        if (code === 'no-speech' && this.cb.autoStopOnSilence) {
          return
        }
        this.cleanup()
        this.cb.onError?.(code === 'not-allowed' ? 'Microphone permission was denied.' : `Speech recognition error (${code}).`)
      }

      rec.onend = () => {
        if (!this.active || this.mode !== 'browser') return
        const finalText = this.browserBuffer.trim()
        this.cleanup()
        if (finalText) this.cb.onFinal(finalText, 'browser')
      }

      rec.start()
      return true
    } catch {
      return false
    }
  }

  private async startGeminiTranscribe() {
    const tok = await api.post('voice/live/transcribe-token', {})
    if (!this.active) return

    this.mode = 'gemini_live'
    voiceState.dictating = true
    voiceState.interimText = ''
    this.cb.onState?.('listening')

    const silenceMs = this.cb.silenceMs ?? Math.max(1000, Number(setting('voice.vad_silence_ms', '1500')) || 1500)
    const ws = new WebSocket(tok.ws_url)
    this.ws = ws

    await new Promise<void>((resolve, reject) => {
      const timer = window.setTimeout(() => reject(new Error('Gemini Live Transcribe timed out.')), 10000)
      ws.onopen = () => {
        const lang = setting('voice.language', 'en')
        ws.send(
          JSON.stringify({
            setup: {
              model: `models/${tok.model || 'gemini-transcribe-live-1'}`,
              generationConfig: { responseModalities: ['TEXT'], speechConfig: { voiceConfig: {} } },
              inputAudioTranscription: {
                mode: 'SMART',
                ...(lang && lang !== 'auto' ? { languageCodes: [lang] } : {}),
              },
            },
          }),
        )
      }
      ws.onerror = () => {
        window.clearTimeout(timer)
        reject(new Error('Could not connect to Gemini Live Transcribe.'))
      }
      ws.onmessage = async (ev) => {
        const raw = typeof ev.data === 'string' ? ev.data : await (ev.data as Blob).text()
        let msg: any
        try {
          msg = JSON.parse(raw)
        } catch {
          return
        }
        if (msg.setupComplete) {
          window.clearTimeout(timer)
          this.geminiReady = true
          for (const b64 of this.geminiPendingAudio) {
            if (ws.readyState === WebSocket.OPEN) {
              ws.send(JSON.stringify({ realtimeInput: { audio: { data: b64, mimeType: 'audio/pcm;rate=16000' } } }))
            }
          }
          this.geminiPendingAudio = []
          resolve()
          return
        }
        const sc = msg.serverContent
        if (!sc) return
        if (sc.interimInputTranscription?.text) {
          const preview = [this.geminiBuffer, sc.interimInputTranscription.text].filter(Boolean).join(' ').trim()
          voiceState.interimText = preview
          this.cb.onInterim?.(preview)
        }
        if (sc.inputTranscription) {
          // SMART mode returns full cumulative transcript — replace rather than append.
          this.geminiBuffer = (sc.inputTranscription.text ?? '').trim()
          voiceState.interimText = this.geminiBuffer
          this.cb.onInterim?.(this.geminiBuffer)
        }
      }
    })

    if (!this.active) {
      ws.close(1000)
      return
    }

    this.capture = await startMicCapture({
      onLevel: (lvl) => {
        voiceState.micLevel = lvl
        this.cb.onLevel?.(lvl)
      },
      onPcm16k: (pcm, rms) => {
        if (!this.active || this.mode !== 'gemini_live') return
        const now = Date.now()
        if (rms > 0.015) {
          this.speechDetected = true
          this.lastSpeechAt = now
        }
        const b64 = int16ToBase64(pcm)
        if (this.geminiReady && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ realtimeInput: { audio: { data: b64, mimeType: 'audio/pcm;rate=16000' } } }))
        } else if (this.geminiPendingAudio.length < 40) {
          this.geminiPendingAudio.push(b64)
        }
        if (this.cb.autoStopOnSilence && this.speechDetected && now - this.lastSpeechAt > silenceMs && now - this.startedAt > 700) {
          void this.stop()
        } else if (now - this.startedAt > 60_000) {
          void this.stop()
        }
      },
    })
  }

  private async startWavCapture() {
    if (!this.active) return
    const silenceMs = this.cb.silenceMs ?? Math.max(1000, Number(setting('voice.vad_silence_ms', '1500')) || 1500)
    try {
      this.mode = 'wav'
      voiceState.dictating = true
      voiceState.interimText = ''
      this.cb.onState?.('listening')
      this.capture = await startMicCapture({
        onLevel: (lvl) => {
          voiceState.micLevel = lvl
          this.cb.onLevel?.(lvl)
        },
        onPcm16k: (pcm, rms) => {
          if (!this.active || this.mode !== 'wav') return
          this.wavChunks.push(pcm)
          const now = Date.now()
          if (rms > 0.014) {
            this.speechDetected = true
            this.lastSpeechAt = now
          }
          if (this.cb.autoStopOnSilence && this.speechDetected && now - this.lastSpeechAt > silenceMs && now - this.startedAt > 700) {
            void this.stop()
          } else if (now - this.startedAt > 60_000) {
            void this.stop()
          }
        },
      })
    } catch (e: any) {
      this.cleanup()
      this.cb.onError?.(e?.message || 'Could not start microphone.')
    }
  }

  async stop() {
    if (!this.active) return
    const mode = this.mode
    if (mode === 'browser') {
      const finalText = this.browserBuffer.trim()
      this.cleanup()
      if (finalText) this.cb.onFinal(finalText, 'browser')
      return
    }
    if (mode === 'gemini_live') {
      this.capture?.stop()
      this.capture = null
      voiceState.dictating = false
      voiceState.transcribing = true
      this.cb.onState?.('transcribing')
      const ws = this.ws
      if (ws && ws.readyState === WebSocket.OPEN) {
        try {
          ws.send(JSON.stringify({ realtimeInput: { audioStreamEnd: true } }))
        } catch {
          /* ignore */
        }
        // Brief grace period for final SMART transcript chunk.
        await new Promise((r) => setTimeout(r, 450))
      }
      const text = (this.geminiBuffer || voiceState.interimText).trim()
      this.cleanup()
      if (text) this.cb.onFinal(text, 'gemini-transcribe-live-1')
      return
    }
    if (mode === 'wav') {
      const chunks = this.wavChunks
      this.wavChunks = []
      this.capture?.stop()
      this.capture = null
      this.mode = 'none'
      this.active = false
      voiceState.dictating = false
      voiceState.micLevel = 0
      if (!chunks.length) {
        this.cb.onState?.('idle')
        return
      }
      voiceState.transcribing = true
      this.cb.onState?.('transcribing')
      try {
        const wavB64 = encodeWavBase64(chunks, 16000)
        const engine = setting('voice.stt_engine', 'auto')
        const res = await api.post('voice/transcribe', {
          audio_base64: wavB64,
          mime: 'audio/wav',
          engine: engine === 'browser' ? 'auto' : engine,
          language: setting('voice.language', 'en'),
        })
        const text = (res.text || '').trim()
        if (text) this.cb.onFinal(text, res.engine || 'local')
      } catch (e: any) {
        this.cb.onError?.(e?.message || 'Transcription failed.')
      } finally {
        voiceState.transcribing = false
        this.cb.onState?.('idle')
      }
    }
  }

  cancel() {
    this.cleanup()
  }

  private cleanup() {
    this.active = false
    this.mode = 'none'
    window.clearTimeout(this.silenceTimer)
    if (this.rec) {
      try {
        this.rec.onend = null
        this.rec.onerror = null
        this.rec.abort()
      } catch {
        /* ignore */
      }
      this.rec = null
    }
    if (this.capture) {
      this.capture.stop()
      this.capture = null
    }
    if (this.ws) {
      try {
        this.ws.close(1000)
      } catch {
        /* ignore */
      }
      this.ws = null
    }
    voiceState.dictating = false
    voiceState.transcribing = false
    voiceState.micLevel = 0
    voiceState.interimText = ''
    this.cb.onState?.('idle')
  }
}

export function voiceAutoSpeakEnabled(): boolean {
  return settingBool('voice.auto_speak', true)
}

export function voiceAutoSendEnabled(): boolean {
  return settingBool('voice.auto_send', false)
}
