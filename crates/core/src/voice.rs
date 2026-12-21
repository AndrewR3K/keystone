//! Voice and real-time live chat support for Keystone.
//!
//! Local-first with optional cloud upgrades:
//! - Local STT: optional local Whisper HTTP server (whisper.cpp / faster-whisper), local
//!   `whisper-cli` / `whisper` binary, or built-in Windows offline speech recognition
//!   (`System.Speech`) when running on Windows without cloud keys.
//! - Optional cloud STT/TTS: Gemini (`gemini-4-hydrogen` / `gemini-transcribe-live-1`) and
//!   OpenAI (`gpt-4o-mini-transcribe` / `whisper-1`, `gpt-4o-mini-tts` / `tts-1`), plus any
//!   local OpenAI-compatible TTS endpoint (e.g. Piper / Kokoro).
//! - Native real-time Live audio: mints short-lived ephemeral tokens on the engine so long-lived
//!   API keys never reach the browser/webview:
//!     - Gemini 4 Live (`gemini-4-live`) via `POST /v1beta/auth_tokens` -> `BidiGenerateContentConstrained`
//!     - OpenAI Realtime (`gpt-realtime`) via `POST /v1/realtime/sessions` -> WebRTC client secret

use serde::Serialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::files::{decode_base64, encode_base64};
use crate::git;
use crate::store::Store;
use crate::util::{command, day_from_unix, find_tool, home_dir, kill_tree, new_id, now_ms, now_secs, truncate};
use crate::Engine;

/// Keys stored in SQLite settings that must NEVER be returned by `GET /api/settings` or `/api/state`.
pub const SECRET_KEYS: &[&str] = &[
    "voice.gemini_api_key",
    "voice.openai_api_key",
    "openrouter.api_key",
    "update.github_token",
    "web.tavily_api_key",
    "web.brave_api_key",
    "web.exa_api_key",
    "web.serper_api_key",
];

const MAX_AUDIO_BYTES: usize = 16 * 1024 * 1024;
const GEMINI_LIVE_MODEL: &str = "gemini-4-live";
const GEMINI_TRANSCRIBE_LIVE_MODEL: &str = "gemini-transcribe-live-1";
const GEMINI_STT_MODEL: &str = "gemini-4-hydrogen";
const GEMINI_TTS_MODEL: &str = "gemini-3.8-flash-lite-tts";
const GEMINI_TTS_FALLBACK_MODEL: &str = "gemini-3.8-flash-tts";
const OPENAI_LIVE_MODEL: &str = "gpt-realtime";
const OPENAI_LIVE_FALLBACK_MODEL: &str = "gpt-4o-realtime-preview";

pub const DEFAULT_GEMINI_VOICES: &[(&str, &str)] = &[
    ("Kore", "Clear, grounded"),
    ("Puck", "Upbeat, conversational"),
    ("Charon", "Warm, informative"),
    ("Fenrir", "Crisp, direct"),
    ("Aoede", "Bright, expressive"),
    ("Zephyr", "Light, calm"),
    ("Leda", "Gentle, steady"),
    ("Orus", "Firm, resonant"),
];

pub const DEFAULT_OPENAI_VOICES: &[(&str, &str)] = &[
    ("marin", "Natural, balanced"),
    ("cedar", "Warm, calm"),
    ("alloy", "Neutral, clear"),
    ("ash", "Crisp, direct"),
    ("coral", "Bright, conversational"),
    ("sage", "Measured, steady"),
    ("verse", "Expressive"),
    ("shimmer", "Light, friendly"),
];

/// Curated 100% offline Piper neural voices downloaded on demand from `rhasspy/piper-voices`.
/// Tuple: (id, label, hint, huggingface relative path stem without extension).
pub const LOCAL_PIPER_VOICES: &[(&str, &str, &str, &str)] = &[
    ("en_US-lessac-medium", "Lessac (US)", "Crisp, clear neural voice", "en/en_US/lessac/medium/en_US-lessac-medium"),
    ("en_US-ryan-medium", "Ryan (US)", "Warm, natural male", "en/en_US/ryan/medium/en_US-ryan-medium"),
    ("en_US-amy-medium", "Amy (US)", "Natural conversational", "en/en_US/amy/medium/en_US-amy-medium"),
    ("en_GB-cori-medium", "Cori (UK)", "Clear British neural", "en/en_GB/cori/medium/en_GB-cori-medium"),
];

const PIPER_WIN_URL: &str = "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_windows_amd64.zip";
const PIPER_LINUX_URL: &str = "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_linux_x86_64.tar.gz";
const PIPER_MAC_ARM_URL: &str = "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_macos_aarch64.tar.gz";
const PIPER_MAC_X64_URL: &str = "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_macos_x64.tar.gz";
const WHISPER_MODEL_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en.bin";
const WHISPER_WIN_FALLBACK_URL: &str = "https://github.com/ggml-org/whisper.cpp/releases/download/v1.7.6/whisper-bin-x64.zip";

#[derive(Debug, Clone, Serialize)]
pub struct InstallSnapshot {
    /// idle | running | ok | failed
    pub state: String,
    pub step: String,
    pub detail: String,
    pub percent: u8,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub error: String,
}

impl Default for InstallSnapshot {
    fn default() -> Self {
        Self {
            state: "idle".into(),
            step: String::new(),
            detail: String::new(),
            percent: 0,
            downloaded_bytes: 0,
            total_bytes: 0,
            error: String::new(),
        }
    }
}

#[derive(Default)]
pub struct InstallState {
    inner: Mutex<InstallSnapshot>,
}

impl InstallState {
    pub fn snapshot(&self) -> InstallSnapshot {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
    fn update(&self, f: impl FnOnce(&mut InstallSnapshot)) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut g);
    }
}

pub fn is_secret_key(k: &str) -> bool {
    SECRET_KEYS.contains(&k) || k.starts_with("mcp.secret.")
}

fn env_nonempty(names: &[&str]) -> Option<String> {
    for n in names {
        if let Ok(v) = std::env::var(n) {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

/// Resolve the Gemini API key: saved setting first, then `GEMINI_API_KEY` / `GOOGLE_API_KEY`.
pub fn resolve_gemini_key(store: &Store) -> Option<(String, &'static str)> {
    if let Some(v) = store.get_setting("voice.gemini_api_key") {
        let t = v.trim();
        if !t.is_empty() {
            return Some((t.to_string(), "saved"));
        }
    }
    env_nonempty(&["GEMINI_API_KEY", "GOOGLE_API_KEY"]).map(|k| (k, "env"))
}

/// Resolve the OpenAI API key: saved setting first, then `OPENAI_API_KEY`.
pub fn resolve_openai_key(store: &Store) -> Option<(String, &'static str)> {
    if let Some(v) = store.get_setting("voice.openai_api_key") {
        let t = v.trim();
        if !t.is_empty() {
            return Some((t.to_string(), "saved"));
        }
    }
    env_nonempty(&["OPENAI_API_KEY"]).map(|k| (k, "env"))
}

/// Format unix seconds as UTC RFC3339 (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn rfc3339_utc(secs: i64) -> String {
    let day = day_from_unix(secs);
    let rem = secs.rem_euclid(86_400);
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    format!("{}T{:02}:{:02}:{:02}Z", day, h, m, s)
}

fn valid_http_url(u: &str) -> bool {
    let t = u.trim();
    (t.starts_with("http://") || t.starts_with("https://"))
        && t.len() < 1024
        && !t.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn voice_root(data_dir: &Path) -> PathBuf {
    data_dir.join("voice")
}

fn find_file_named(dir: &Path, names: &[&str], depth: usize) -> Option<PathBuf> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut subdirs = vec![];
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_file() {
            let fname = ent.file_name().to_string_lossy().to_lowercase();
            if names.iter().any(|n| *n == fname) {
                return Some(p);
            }
        } else if depth > 0 && p.is_dir() {
            subdirs.push(p);
        }
    }
    for sub in subdirs {
        if let Some(found) = find_file_named(&sub, names, depth - 1) {
            return Some(found);
        }
    }
    None
}

fn detect_piper_cli(data_dir: &Path) -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) { &["piper.exe"] } else { &["piper"] };
    if let Some(p) = find_file_named(&voice_root(data_dir).join("piper"), names, 3) {
        return Some(p);
    }
    find_tool("piper")
}

fn installed_piper_voices(data_dir: &Path) -> Vec<String> {
    let dir = voice_root(data_dir).join("voices");
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if let Some(stem) = name.strip_suffix(".onnx") {
                if dir.join(format!("{}.onnx.json", stem)).is_file() {
                    out.push(stem.to_string());
                }
            }
        }
    }
    out.sort();
    out
}

fn detect_piper_model(store: &Store, data_dir: &Path, wanted: &str) -> Option<(PathBuf, String)> {
    let dir = voice_root(data_dir).join("voices");
    let pick = if !wanted.is_empty() {
        wanted.to_string()
    } else {
        store.get_setting("voice.local_voice").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "en_US-lessac-medium".into())
    };
    let exact = dir.join(format!("{}.onnx", pick));
    if exact.is_file() && dir.join(format!("{}.onnx.json", pick)).is_file() {
        return Some((exact, pick));
    }
    if let Some(first) = installed_piper_voices(data_dir).into_iter().next() {
        let p = dir.join(format!("{}.onnx", first));
        if p.is_file() {
            return Some((p, first));
        }
    }
    None
}

fn detect_whisper_cli(store: &Store, data_dir: &Path) -> Option<PathBuf> {
    if let Some(custom) = store.get_setting("voice.whisper_cli_path") {
        let p = PathBuf::from(custom.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let names: &[&str] = if cfg!(windows) { &["whisper-cli.exe", "main.exe"] } else { &["whisper-cli", "main"] };
    if let Some(p) = find_file_named(&voice_root(data_dir).join("whisper"), names, 3) {
        return Some(p);
    }
    for name in ["whisper-cli", "whisper-cpp", "whisper"] {
        if let Some(p) = find_tool(name) {
            return Some(p);
        }
    }
    None
}

fn detect_whisper_model(store: &Store, data_dir: &Path) -> Option<PathBuf> {
    if let Some(custom) = store.get_setting("voice.whisper_model") {
        let p = PathBuf::from(custom.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let home = home_dir();
    let dirs = [
        voice_root(data_dir).join("models"),
        data_dir.join("models"),
        home.join(".cache").join("whisper"),
        home.join(".local").join("share").join("whisper.cpp"),
    ];
    for dir in dirs {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_file() {
                    let name = ent.file_name().to_string_lossy().to_lowercase();
                    if name.starts_with("ggml") && name.ends_with(".bin") {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

fn is_python_whisper(bin: &Path) -> bool {
    let stem = bin.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    stem == "whisper"
}

/// Capabilities and readiness summary for the Voice UI and Settings screen.
/// Never returns raw API keys.
pub fn status(eng: &Engine) -> Value {
    let gem = resolve_gemini_key(&eng.store);
    let oai = resolve_openai_key(&eng.store);
    let w_cli = detect_whisper_cli(&eng.store, &eng.data_dir);
    let w_model = detect_whisper_model(&eng.store, &eng.data_dir);
    let piper_cli = detect_piper_cli(&eng.data_dir);
    let piper_voices = installed_piper_voices(&eng.data_dir);
    let piper_ready = piper_cli.is_some() && !piper_voices.is_empty();
    let w_url = eng.store.get_setting("voice.whisper_url").unwrap_or_default();
    let w_url_ok = valid_http_url(&w_url);
    let tts_url = eng.store.get_setting("voice.tts_url").unwrap_or_default();
    let tts_url_ok = valid_http_url(&tts_url);

    let cli_ready = w_cli.as_ref().map(|p| is_python_whisper(p) || w_model.is_some()).unwrap_or(false);
    let pack_ready = if cfg!(windows) { piper_ready && cli_ready } else { piper_ready };

    let rec_live = if gem.is_some() {
        "gemini"
    } else if oai.is_some() {
        "openai"
    } else {
        "local"
    };

    let rec_stt = if w_url_ok {
        "whisper_http"
    } else if cli_ready {
        "whisper_cli"
    } else if gem.is_some() {
        "gemini"
    } else if oai.is_some() {
        "openai"
    } else if cfg!(windows) {
        "windows_speech"
    } else {
        "browser"
    };

    let rec_tts = if piper_ready {
        "piper"
    } else if tts_url_ok {
        "local_http"
    } else if gem.is_some() {
        "gemini"
    } else if oai.is_some() {
        "openai"
    } else {
        "browser"
    };

    let gemini_voices: Vec<Value> = DEFAULT_GEMINI_VOICES.iter().map(|(id, desc)| json!({ "id": id, "label": id, "hint": desc })).collect();
    let openai_voices: Vec<Value> = DEFAULT_OPENAI_VOICES.iter().map(|(id, desc)| json!({ "id": id, "label": id, "hint": desc })).collect();
    let local_voices: Vec<Value> = LOCAL_PIPER_VOICES
        .iter()
        .map(|(id, label, hint, _)| {
            json!({
                "id": id,
                "label": label,
                "hint": hint,
                "installed": piper_voices.iter().any(|v| v == id),
            })
        })
        .collect();

    json!({
        "gemini": {
            "configured": gem.is_some(),
            "source": gem.as_ref().map(|(_, src)| *src).unwrap_or("none"),
            "live_model": GEMINI_LIVE_MODEL,
            "transcribe_live_model": GEMINI_TRANSCRIBE_LIVE_MODEL,
            "stt_model": GEMINI_STT_MODEL,
            "tts_model": GEMINI_TTS_MODEL,
        },
        "openai": {
            "configured": oai.is_some(),
            "source": oai.as_ref().map(|(_, src)| *src).unwrap_or("none"),
            "live_model": eng.store.get_setting("voice.openai_live_model").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| OPENAI_LIVE_MODEL.into()),
            "stt_model": "gpt-4o-mini-transcribe",
            "tts_model": "gpt-4o-mini-tts",
        },
        "local_pack": {
            "ready": pack_ready,
            "piper_ready": piper_ready,
            "whisper_ready": cli_ready,
            "installed_voices": piper_voices,
            "available_voices": local_voices,
            "install": eng.voice_install.snapshot(),
        },
        "local_whisper_cli": {
            "found": w_cli.is_some(),
            "ready": cli_ready,
            "path": w_cli.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
            "model": w_model.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        },
        "local_whisper_http": {
            "configured": w_url_ok,
            "url": w_url.trim(),
        },
        "local_tts_http": {
            "configured": tts_url_ok,
            "url": tts_url.trim(),
        },
        "windows_speech": {
            "supported": cfg!(windows),
        },
        "recommended_live_provider": rec_live,
        "recommended_stt_provider": rec_stt,
        "recommended_tts_provider": rec_tts,
        "gemini_voices": gemini_voices,
        "openai_voices": openai_voices,
    })
}

/// Update optional voice API keys without exposing secrets back to the client.
pub fn update_keys(eng: &Engine, body: &Value) -> Result<Value, String> {
    if let Some(v) = body.get("gemini_api_key").and_then(|x| x.as_str()) {
        let t = v.trim();
        if t.is_empty() {
            eng.store.delete_setting("voice.gemini_api_key")?;
        } else {
            eng.store.set_setting("voice.gemini_api_key", t)?;
        }
    }
    if let Some(v) = body.get("openai_api_key").and_then(|x| x.as_str()) {
        let t = v.trim();
        if t.is_empty() {
            eng.store.delete_setting("voice.openai_api_key")?;
        } else {
            eng.store.set_setting("voice.openai_api_key", t)?;
        }
    }
    Ok(status(eng))
}

/// RAII cleanup guard for temporary audio files created during local CLI / OS transcription.
struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_temp_audio(data_dir: &Path, bytes: &[u8], ext: &str) -> Result<TempFile, String> {
    let dir = data_dir.join("tmp-voice");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't prepare temp voice folder: {}", e))?;
    let path = dir.join(format!("{}.{}", new_id("v"), ext));
    std::fs::write(&path, bytes).map_err(|e| format!("Couldn't write temp audio: {}", e))?;
    Ok(TempFile(path))
}

/// Build a standard `multipart/form-data` body carrying a WAV file and extra text fields.
pub fn build_multipart_wav(boundary: &str, file_field: &str, filename: &str, mime: &str, bytes: &[u8], fields: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 512);
    for (k, v) in fields {
        if v.is_empty() {
            continue;
        }
        out.extend_from_slice(format!("--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n", boundary, k, v).as_bytes());
    }
    out.extend_from_slice(
        format!(
            "--{}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
            boundary, file_field, filename, mime
        )
        .as_bytes(),
    );
    out.extend_from_slice(bytes);
    out.extend_from_slice(format!("\r\n--{}--\r\n", boundary).as_bytes());
    out
}

fn ureq_error_detail(err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, resp) => {
            let text = resp.into_string().unwrap_or_default();
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(msg) = v.pointer("/error/message").and_then(|x| x.as_str()) {
                    return format!("HTTP {}: {}", code, truncate(msg, 300));
                }
            }
            if text.trim().is_empty() {
                format!("HTTP {}", code)
            } else {
                format!("HTTP {}: {}", code, truncate(text.trim(), 300))
            }
        }
        ureq::Error::Transport(t) => format!("Network error: {}", t),
    }
}

/// Extract plain transcript text from a Gemini `generateContent` JSON response.
pub fn extract_gemini_text(v: &Value) -> String {
    let mut out = String::new();
    if let Some(parts) = v.pointer("/candidates/0/content/parts").and_then(|x| x.as_array()) {
        for p in parts {
            if let Some(t) = p.get("text").and_then(|x| x.as_str()) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(t.trim());
            }
        }
    }
    out.trim().to_string()
}

fn transcribe_whisper_http(url: &str, bytes: &[u8], mime: &str, lang: &str) -> Result<String, String> {
    if !valid_http_url(url) {
        return Err("Local Whisper URL must start with http:// or https://".into());
    }
    let boundary = format!("----keystone{}", new_id("mp"));
    let mut fields: Vec<(&str, &str)> = vec![("response_format", "json")];
    if !lang.is_empty() && lang != "auto" {
        fields.push(("language", lang));
    }
    if url.contains("/audio/transcriptions") {
        fields.push(("model", "whisper-1"));
    }
    let body = build_multipart_wav(&boundary, "file", "speech.wav", mime, bytes, &fields);
    let ctype = format!("multipart/form-data; boundary={}", boundary);
    let resp = ureq::post(url.trim())
        .timeout(Duration::from_secs(45))
        .set("Content-Type", &ctype)
        .send_bytes(&body)
        .map_err(|e| format!("Local Whisper server failed: {}", ureq_error_detail(e)))?;
    let raw = resp.into_string().map_err(|e| format!("Couldn't read Whisper response: {}", e))?;
    if let Ok(v) = serde_json::from_str::<Value>(&raw) {
        if let Some(t) = v.get("text").and_then(|x| x.as_str()) {
            return Ok(t.trim().to_string());
        }
    }
    Ok(raw.trim().to_string())
}

fn transcribe_whisper_cli(eng: &Engine, bytes: &[u8], lang: &str) -> Result<String, String> {
    let Some(bin) = detect_whisper_cli(&eng.store, &eng.data_dir) else {
        return Err("Local Whisper isn't installed yet. Click \"Enable local neural voice\" to install it in one click.".into());
    };
    let wav = write_temp_audio(&eng.data_dir, bytes, "wav")?;
    let wav_str = wav.0.to_string_lossy().to_string();

    if is_python_whisper(&bin) {
        // OpenAI Python `whisper` CLI writes `<stem>.txt` into `--output_dir`.
        let out_dir = eng.data_dir.join("tmp-voice");
        let mut c = command(&bin);
        c.arg(&wav_str)
            .args(["--output_format", "txt", "--output_dir"])
            .arg(&out_dir)
            .args(["--fp16", "False"]);
        if !lang.is_empty() && lang != "auto" {
            c.args(["--language", lang]);
        }
        let status = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| format!("Couldn't run whisper: {}", e))?;
        let txt_path = wav.0.with_extension("txt");
        let text = std::fs::read_to_string(&txt_path).unwrap_or_default();
        let _ = std::fs::remove_file(&txt_path);
        if !status.status.success() && text.trim().is_empty() {
            let err = String::from_utf8_lossy(&status.stderr);
            return Err(format!("whisper CLI failed: {}", truncate(err.trim(), 240)));
        }
        return Ok(text.trim().to_string());
    }

    // whisper.cpp (`whisper-cli -m <model> -f <wav> -nt --no-prints`)
    let Some(model) = detect_whisper_model(&eng.store, &eng.data_dir) else {
        return Err("Whisper model isn't installed yet. Click \"Enable local neural voice\" to install it automatically.".into());
    };
    let mut c = command(&bin);
    if let Some(parent) = bin.parent() {
        c.current_dir(parent);
    }
    c.arg("-m").arg(&model).arg("-f").arg(&wav_str).arg("-nt").arg("--no-prints");
    if !lang.is_empty() && lang != "auto" {
        c.arg("-l").arg(lang);
    }
    let out = c.stdin(Stdio::null()).output().map_err(|e| format!("Couldn't run whisper-cli: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("whisper-cli failed: {}", truncate(err.trim(), 240)));
    }
    let text = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('['))
        .collect::<Vec<_>>()
        .join(" ");
    Ok(text.trim().to_string())
}

fn transcribe_windows_speech(eng: &Engine, bytes: &[u8], lang: &str) -> Result<String, String> {
    if !cfg!(windows) {
        return Err("Built-in Windows speech recognition is only available on Windows.".into());
    }
    let wav = write_temp_audio(&eng.data_dir, bytes, "wav")?;
    // Pass the WAV path via environment variable (never interpolated into PowerShell script text).
    let script = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Speech
$rec = $null
$lang = $env:KEYSTONE_VOICE_LANG
try {
  if ($lang -and $lang -ne 'auto') {
    try { $rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine([System.Globalization.CultureInfo]::GetCultureInfo($lang)) } catch { $rec = $null }
  }
  if (-not $rec) {
    $installed = [System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers()
    if (-not $installed -or $installed.Count -eq 0) {
      Write-Error 'No Windows offline speech recognizer is installed.'
      exit 2
    }
    $rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine($installed[0].Culture)
  }
  $rec.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar))
  $rec.SetInputToWaveFile($env:KEYSTONE_WAV)
  $parts = @()
  while ($true) {
    $r = $rec.Recognize()
    if (-not $r) { break }
    if ($r.Text) { $parts += $r.Text }
  }
  Write-Output ($parts -join ' ')
} finally {
  if ($rec) { $rec.Dispose() }
}
"#;
    let ps = Path::new("powershell.exe");
    let mut c = command(ps);
    c.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("KEYSTONE_WAV", &wav.0)
        .env("KEYSTONE_VOICE_LANG", lang)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("Couldn't start Windows Speech recognizer: {}", e))?;
    let start = Instant::now();
    let timeout = Duration::from_secs(25);
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let stdout_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let stderr_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let exit_ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) => {
                if start.elapsed() > timeout {
                    kill_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("Windows Speech recognition timed out.".into());
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(e) => return Err(format!("Windows Speech failed: {}", e)),
        }
    };
    let stdout = stdout_t.join().unwrap_or_default();
    let stderr = stderr_t.join().unwrap_or_default();
    if !exit_ok {
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            "Windows offline speech recognition isn't available on this machine. Configure local Whisper or a Gemini/OpenAI API key under Seats and settings.".into()
        } else {
            format!("Windows Speech unavailable: {}", truncate(msg, 240))
        });
    }
    Ok(stdout.trim().to_string())
}

fn transcribe_gemini(key: &str, bytes: &[u8], mime: &str, lang: &str) -> Result<String, String> {
    let b64 = encode_base64(bytes);
    let lang_hint = if !lang.is_empty() && lang != "auto" {
        format!(" The speaker's primary language is {}.", lang)
    } else {
        String::new()
    };
    let prompt = format!(
        "Transcribe the spoken words in this audio accurately for a software developer. Return only the clean transcript text with proper punctuation and technical terms, with no commentary or quotes. If there is only silence or background noise, return an empty string.{}",
        lang_hint
    );
    let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent", GEMINI_STT_MODEL);
    let payload = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": prompt },
                { "inlineData": { "mimeType": mime, "data": b64 } }
            ]
        }],
        "generationConfig": {
            "temperature": 0.0
        }
    });
    let resp = ureq::post(&url)
        .timeout(Duration::from_secs(30))
        .set("x-goog-api-key", key)
        .set("Content-Type", "application/json")
        .send_json(payload)
        .map_err(|e| format!("Gemini transcription failed: {}", ureq_error_detail(e)))?;
    let v: Value = resp.into_json().map_err(|e| format!("Invalid Gemini response: {}", e))?;
    Ok(extract_gemini_text(&v))
}

fn transcribe_openai(key: &str, bytes: &[u8], mime: &str, lang: &str) -> Result<String, String> {
    let attempt = |model: &str| -> Result<String, ureq::Error> {
        let boundary = format!("----keystone{}", new_id("oai"));
        let mut fields = vec![("model", model), ("response_format", "json")];
        if !lang.is_empty() && lang != "auto" {
            fields.push(("language", lang));
        }
        let body = build_multipart_wav(&boundary, "file", "speech.wav", mime, bytes, &fields);
        let ctype = format!("multipart/form-data; boundary={}", boundary);
        let resp = ureq::post("https://api.openai.com/v1/audio/transcriptions")
            .timeout(Duration::from_secs(30))
            .set("Authorization", &format!("Bearer {}", key))
            .set("Content-Type", &ctype)
            .send_bytes(&body)?;
        let v: Value = resp.into_json().unwrap_or(json!({}));
        Ok(v.get("text").and_then(|x| x.as_str()).unwrap_or("").trim().to_string())
    };
    match attempt("gpt-4o-mini-transcribe") {
        Ok(t) => Ok(t),
        Err(ureq::Error::Status(400 | 403 | 404, _)) => attempt("whisper-1").map_err(|e| format!("OpenAI transcription failed: {}", ureq_error_detail(e))),
        Err(e) => Err(format!("OpenAI transcription failed: {}", ureq_error_detail(e))),
    }
}

/// Transcribe a WAV/audio clip using the requested engine (or local-first auto cascade).
pub fn transcribe(eng: &Engine, body: &Value) -> Result<Value, String> {
    let raw = body.get("audio_base64").and_then(|x| x.as_str()).unwrap_or("");
    let b64 = raw.split_once(',').map(|(_, r)| r).unwrap_or(raw);
    let bytes = decode_base64(b64)?;
    if bytes.is_empty() {
        return Err("Empty audio recording.".into());
    }
    if bytes.len() > MAX_AUDIO_BYTES {
        return Err("Audio recording exceeds 16 MB limit.".into());
    }
    let mime = body.get("mime").and_then(|x| x.as_str()).filter(|s| !s.is_empty()).unwrap_or("audio/wav");
    let lang = body
        .get("language")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| eng.store.get_setting("voice.language"))
        .unwrap_or_else(|| "en".into());
    let requested = body
        .get("engine")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| eng.store.get_setting("voice.stt_engine"))
        .unwrap_or_else(|| "auto".into());

    match requested.as_str() {
        "whisper_http" => {
            let url = eng.store.get_setting("voice.whisper_url").unwrap_or_default();
            let text = transcribe_whisper_http(&url, &bytes, mime, &lang)?;
            Ok(json!({ "text": text, "engine": "whisper_http" }))
        }
        "whisper_cli" => {
            let text = transcribe_whisper_cli(eng, &bytes, &lang)?;
            Ok(json!({ "text": text, "engine": "whisper_cli" }))
        }
        "windows_speech" => {
            let text = transcribe_windows_speech(eng, &bytes, &lang)?;
            Ok(json!({ "text": text, "engine": "windows_speech" }))
        }
        "gemini" => {
            let Some((key, _)) = resolve_gemini_key(&eng.store) else {
                return Err("Gemini transcription needs a Gemini API key (GEMINI_API_KEY or Voice settings).".into());
            };
            let text = transcribe_gemini(&key, &bytes, mime, &lang)?;
            Ok(json!({ "text": text, "engine": "gemini" }))
        }
        "openai" => {
            let Some((key, _)) = resolve_openai_key(&eng.store) else {
                return Err("OpenAI transcription needs an OpenAI API key (OPENAI_API_KEY or Voice settings).".into());
            };
            let text = transcribe_openai(&key, &bytes, mime, &lang)?;
            Ok(json!({ "text": text, "engine": "openai" }))
        }
        "local" => {
            let mut errs: Vec<String> = vec![];
            if let Some(url) = eng.store.get_setting("voice.whisper_url").filter(|u| valid_http_url(u)) {
                match transcribe_whisper_http(&url, &bytes, mime, &lang) {
                    Ok(text) => return Ok(json!({ "text": text, "engine": "whisper_http" })),
                    Err(e) => errs.push(e),
                }
            }
            if detect_whisper_cli(&eng.store, &eng.data_dir).is_some() {
                match transcribe_whisper_cli(eng, &bytes, &lang) {
                    Ok(text) => return Ok(json!({ "text": text, "engine": "whisper_cli" })),
                    Err(e) => errs.push(e),
                }
            }
            if cfg!(windows) {
                match transcribe_windows_speech(eng, &bytes, &lang) {
                    Ok(text) => return Ok(json!({ "text": text, "engine": "windows_speech" })),
                    Err(e) => errs.push(e),
                }
            }
            Err(if errs.is_empty() {
                "No local speech-to-text backend is ready. Click \"Enable local neural voice\" to install offline Whisper in one click.".into()
            } else {
                errs.join(" • ")
            })
        }
        _ => {
            // Auto cascade: local Whisper HTTP -> local whisper-cli -> Gemini key -> OpenAI key -> Windows offline Speech.
            let mut errs: Vec<String> = vec![];
            if let Some(url) = eng.store.get_setting("voice.whisper_url").filter(|u| valid_http_url(u)) {
                match transcribe_whisper_http(&url, &bytes, mime, &lang) {
                    Ok(text) => return Ok(json!({ "text": text, "engine": "whisper_http" })),
                    Err(e) => errs.push(e),
                }
            }
            if let Some(bin) = detect_whisper_cli(&eng.store, &eng.data_dir) {
                if is_python_whisper(&bin) || detect_whisper_model(&eng.store, &eng.data_dir).is_some() {
                    match transcribe_whisper_cli(eng, &bytes, &lang) {
                        Ok(text) => return Ok(json!({ "text": text, "engine": "whisper_cli" })),
                        Err(e) => errs.push(e),
                    }
                }
            }
            if let Some((key, _)) = resolve_gemini_key(&eng.store) {
                match transcribe_gemini(&key, &bytes, mime, &lang) {
                    Ok(text) => return Ok(json!({ "text": text, "engine": "gemini" })),
                    Err(e) => errs.push(e),
                }
            }
            if let Some((key, _)) = resolve_openai_key(&eng.store) {
                match transcribe_openai(&key, &bytes, mime, &lang) {
                    Ok(text) => return Ok(json!({ "text": text, "engine": "openai" })),
                    Err(e) => errs.push(e),
                }
            }
            if cfg!(windows) {
                match transcribe_windows_speech(eng, &bytes, &lang) {
                    Ok(text) => return Ok(json!({ "text": text, "engine": "windows_speech" })),
                    Err(e) => errs.push(e),
                }
            }
            Err(if errs.is_empty() {
                "No transcription backend is available. Configure a local Whisper server/CLI, or add a Gemini/OpenAI API key under Seats and settings.".into()
            } else {
                errs.join(" • ")
            })
        }
    }
}

/// Extract base64 audio data (and mime type) from a Gemini Interactions TTS response.
pub fn extract_gemini_interaction_audio(v: &Value) -> Option<(String, String)> {
    // Convenience field if returned directly.
    if let Some(d) = v.pointer("/output_audio/data").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
        let mime = v.pointer("/output_audio/mime_type").and_then(|x| x.as_str()).unwrap_or("audio/wav");
        return Some((d.to_string(), mime.to_string()));
    }
    // Standard raw REST Interactions shape: steps[].content[] where type == "audio".
    if let Some(steps) = v.get("steps").and_then(|x| x.as_array()) {
        for step in steps.iter().rev() {
            if let Some(content) = step.get("content").and_then(|x| x.as_array()) {
                for block in content.iter().rev() {
                    if block.get("type").and_then(|x| x.as_str()) == Some("audio") {
                        if let Some(d) = block.get("data").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                            let mime = block.get("mime_type").and_then(|x| x.as_str()).unwrap_or("audio/wav");
                            return Some((d.to_string(), mime.to_string()));
                        }
                    }
                }
            }
        }
    }
    // Alternate outputs[] shape.
    if let Some(outputs) = v.get("outputs").and_then(|x| x.as_array()) {
        for block in outputs.iter().rev() {
            if block.get("type").and_then(|x| x.as_str()) == Some("audio") {
                if let Some(d) = block.get("data").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                    let mime = block.get("mime_type").and_then(|x| x.as_str()).unwrap_or("audio/wav");
                    return Some((d.to_string(), mime.to_string()));
                }
            }
        }
    }
    None
}

fn speak_gemini(key: &str, text: &str, voice: &str) -> Result<Value, String> {
    let call = |model: &str| -> Result<Value, ureq::Error> {
        let payload = json!({
            "model": model,
            "input": [{
                "type": "user_input",
                "content": [{
                    "type": "text",
                    "text": text,
                    "annotations": [{
                        "type": "speech_metadata",
                        "style": "natural, clear, conversational software engineering teammate"
                    }]
                }]
            }],
            "response_format": { "type": "audio" },
            "generation_config": {
                "speech_config": [{ "voice": voice }]
            }
        });
        let resp = ureq::post("https://generativelanguage.googleapis.com/v1beta/interactions")
            .timeout(Duration::from_secs(30))
            .set("x-goog-api-key", key)
            .set("Content-Type", "application/json")
            .send_json(payload)?;
        Ok(resp.into_json().unwrap_or(json!({})))
    };

    let v = match call(GEMINI_TTS_MODEL) {
        Ok(val) => val,
        Err(ureq::Error::Status(400 | 403 | 404, _)) => {
            call(GEMINI_TTS_FALLBACK_MODEL).map_err(|e| format!("Gemini TTS failed: {}", ureq_error_detail(e)))?
        }
        Err(e) => return Err(format!("Gemini TTS failed: {}", ureq_error_detail(e))),
    };
    let Some((b64, mime)) = extract_gemini_interaction_audio(&v) else {
        return Err("Gemini TTS returned no audio payload.".into());
    };
    Ok(json!({ "audio_base64": b64, "mime": mime, "engine": "gemini", "voice": voice }))
}

fn speak_openai(key: &str, text: &str, voice: &str, speed: f64) -> Result<Value, String> {
    let call = |model: &str, v: &str| -> Result<Vec<u8>, ureq::Error> {
        let resp = ureq::post("https://api.openai.com/v1/audio/speech")
            .timeout(Duration::from_secs(30))
            .set("Authorization", &format!("Bearer {}", key))
            .set("Content-Type", "application/json")
            .send_json(json!({ "model": model, "voice": v, "input": text, "speed": speed, "response_format": "mp3" }))?;
        let mut bytes = Vec::new();
        let _ = resp.into_reader().take(12 * 1024 * 1024).read_to_end(&mut bytes);
        Ok(bytes)
    };
    let bytes = match call("gpt-4o-mini-tts", voice) {
        Ok(b) => b,
        Err(ureq::Error::Status(400 | 403 | 404, _)) => call("tts-1", "alloy").map_err(|e| format!("OpenAI TTS failed: {}", ureq_error_detail(e)))?,
        Err(e) => return Err(format!("OpenAI TTS failed: {}", ureq_error_detail(e))),
    };
    Ok(json!({ "audio_base64": encode_base64(&bytes), "mime": "audio/mpeg", "engine": "openai", "voice": voice }))
}

fn speak_local_http(url: &str, text: &str, voice: &str, speed: f64) -> Result<Value, String> {
    if !valid_http_url(url) {
        return Err("Set a local TTS endpoint URL (http://127.0.0.1:...) under Voice settings.".into());
    }
    let resp = ureq::post(url.trim())
        .timeout(Duration::from_secs(30))
        .set("Content-Type", "application/json")
        .send_json(json!({ "model": "tts-1", "voice": voice, "input": text, "speed": speed, "response_format": "mp3" }))
        .map_err(|e| format!("Local TTS server failed: {}", ureq_error_detail(e)))?;
    let ctype = resp.content_type().to_string();
    let mut bytes = Vec::new();
    resp.into_reader().take(12 * 1024 * 1024).read_to_end(&mut bytes).map_err(|e| format!("Couldn't read TTS audio: {}", e))?;
    Ok(json!({ "audio_base64": encode_base64(&bytes), "mime": if ctype.is_empty() { "audio/mpeg" } else { &ctype }, "engine": "local_http" }))
}

fn speak_piper(eng: &Engine, text: &str, wanted_voice: &str, speed: f64) -> Result<Value, String> {
    let Some(bin) = detect_piper_cli(&eng.data_dir) else {
        return Err("Local neural voice isn't installed yet. Click \"Enable local neural voice\" to install it in one click.".into());
    };
    let Some((model_path, voice_id)) = detect_piper_model(&eng.store, &eng.data_dir, wanted_voice) else {
        return Err("No local Piper voice model is installed yet. Click \"Enable local neural voice\" to download one.".into());
    };
    let dir = eng.data_dir.join("tmp-voice");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't prepare temp voice folder: {}", e))?;
    let out_wav = TempFile(dir.join(format!("{}.wav", new_id("tts"))));
    let length_scale = format!("{:.3}", (1.0 / speed.clamp(0.6, 1.8)));

    let mut c = command(&bin);
    if let Some(parent) = bin.parent() {
        c.current_dir(parent);
        let espeak = parent.join("espeak-ng-data");
        if espeak.is_dir() {
            c.args(["--espeak_data"]).arg(&espeak);
        }
    }
    c.args(["--model"])
        .arg(&model_path)
        .args(["--output_file"])
        .arg(&out_wav.0)
        .args(["--length_scale", &length_scale])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = c.spawn().map_err(|e| format!("Couldn't start Piper neural TTS: {}", e))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let start = Instant::now();
    let timeout = Duration::from_secs(25);
    let mut err_pipe = child.stderr.take();
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let ok_exit = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) => {
                if start.elapsed() > timeout {
                    kill_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("Local neural TTS timed out.".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("Piper TTS failed: {}", e)),
        }
    };
    let stderr = err_t.join().unwrap_or_default();
    let bytes = std::fs::read(&out_wav.0).unwrap_or_default();
    if !ok_exit || bytes.len() <= 44 {
        return Err(format!("Piper neural TTS failed: {}", truncate(stderr.trim(), 240)));
    }
    Ok(json!({
        "audio_base64": encode_base64(&bytes),
        "mime": "audio/wav",
        "engine": "piper",
        "voice": voice_id,
    }))
}

/// Neural-first TTS: supports 1-click offline Piper neural TTS, local OpenAI-compatible TTS
/// (Kokoro / Piper HTTP), Gemini 3.8 Flash-Lite TTS, OpenAI `gpt-4o-mini-tts`, or `auto` cascade.
pub fn speak(eng: &Engine, body: &Value) -> Result<Value, String> {
    let text = body.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
    if text.is_empty() {
        return Err("Nothing to speak.".into());
    }
    let clipped = truncate(text, 4000);
    let speed = body.get("speed").and_then(|x| x.as_f64()).unwrap_or(1.0).clamp(0.5, 2.0);
    let engine = body
        .get("engine")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| eng.store.get_setting("voice.tts_engine"))
        .unwrap_or_else(|| "auto".into());
    let req_voice = body.get("voice").and_then(|x| x.as_str()).map(str::trim).unwrap_or("");
    let gem_voice = if !req_voice.is_empty() {
        req_voice.to_string()
    } else {
        eng.store.get_setting("voice.gemini_voice").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "Kore".into())
    };
    let oai_voice = if !req_voice.is_empty() {
        req_voice.to_string()
    } else {
        eng.store.get_setting("voice.openai_voice").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "marin".into())
    };

    match engine.as_str() {
        "piper" => speak_piper(eng, &clipped, req_voice, speed),
        "local_http" => {
            let url = eng.store.get_setting("voice.tts_url").unwrap_or_default();
            speak_local_http(&url, &clipped, if req_voice.is_empty() { "alloy" } else { req_voice }, speed)
        }
        "gemini" => {
            let Some((key, _)) = resolve_gemini_key(&eng.store) else {
                return Err("Gemini TTS needs a Gemini API key (GEMINI_API_KEY or Voice settings).".into());
            };
            speak_gemini(&key, &clipped, &gem_voice)
        }
        "openai" => {
            let Some((key, _)) = resolve_openai_key(&eng.store) else {
                return Err("OpenAI TTS needs an OpenAI API key (OPENAI_API_KEY or Voice settings).".into());
            };
            speak_openai(&key, &clipped, &oai_voice, speed)
        }
        "browser" => Ok(json!({ "fallback": "browser" })),
        _ => {
            // Auto neural-first cascade: offline Piper neural -> local TTS HTTP -> Gemini 3.8 TTS -> OpenAI TTS -> browser voice.
            if detect_piper_cli(&eng.data_dir).is_some() && !installed_piper_voices(&eng.data_dir).is_empty() {
                if let Ok(v) = speak_piper(eng, &clipped, req_voice, speed) {
                    return Ok(v);
                }
            }
            if let Some(url) = eng.store.get_setting("voice.tts_url").filter(|u| valid_http_url(u)) {
                if let Ok(v) = speak_local_http(&url, &clipped, "alloy", speed) {
                    return Ok(v);
                }
            }
            if let Some((key, _)) = resolve_gemini_key(&eng.store) {
                if let Ok(v) = speak_gemini(&key, &clipped, &gem_voice) {
                    return Ok(v);
                }
            }
            if let Some((key, _)) = resolve_openai_key(&eng.store) {
                if let Ok(v) = speak_openai(&key, &clipped, &oai_voice, speed) {
                    return Ok(v);
                }
            }
            Ok(json!({ "fallback": "browser" }))
        }
    }
}

// -----------------------------------------------------------------------------
// 1-Click Local Neural Voice Pack installer (Piper TTS + whisper.cpp + models)
// -----------------------------------------------------------------------------

fn fmt_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

fn download_with_progress(url: &str, dest: &Path, state: &InstallState, step: &str, base_pct: u8, span_pct: u8) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't create {}: {}", parent.display(), e))?;
    }
    let resp = ureq::get(url)
        .timeout(Duration::from_secs(300))
        .set("User-Agent", "Keystone/0.1")
        .call()
        .map_err(|e| format!("Download failed ({}): {}", step, ureq_error_detail(e)))?;
    let total = resp.header("Content-Length").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let mut tmp_os = dest.as_os_str().to_os_string();
    tmp_os.push(".part");
    let tmp = PathBuf::from(tmp_os);
    let mut file = std::fs::File::create(&tmp).map_err(|e| format!("Couldn't write {}: {}", tmp.display(), e))?;
    let mut reader = resp.into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut got: u64 = 0;
    let mut last_tick = Instant::now();
    state.update(|s| {
        s.step = step.into();
        s.total_bytes = total;
        s.downloaded_bytes = 0;
        s.percent = base_pct;
        s.detail = if total > 0 { format!("0.0 / {}", fmt_mb(total)) } else { "Downloading…".into() };
    });
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("Download interrupted ({}): {}", step, e))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| format!("Disk write error: {}", e))?;
        got += n as u64;
        if last_tick.elapsed() >= Duration::from_millis(120) {
            last_tick = Instant::now();
            let frac = if total > 0 { (got as f64 / total as f64).min(1.0) } else { 0.5 };
            let pct = base_pct.saturating_add((frac * span_pct as f64) as u8).min(99);
            let detail = if total > 0 { format!("{} / {}", fmt_mb(got), fmt_mb(total)) } else { fmt_mb(got) };
            state.update(|s| {
                s.downloaded_bytes = got;
                s.percent = pct;
                s.detail = detail;
            });
        }
    }
    file.flush().map_err(|e| format!("Flush failed: {}", e))?;
    drop(file);
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("Couldn't finalize {}: {}", dest.display(), e))?;
    Ok(())
}

fn extract_archive(archive: &Path, dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("Couldn't create folder: {}", e))?;
    let name = archive.file_name().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    if name.ends_with(".zip") {
        #[cfg(windows)]
        {
            let out = command(Path::new("powershell.exe"))
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "$ProgressPreference='SilentlyContinue'; Expand-Archive -LiteralPath $env:KEYSTONE_ZIP -DestinationPath $env:KEYSTONE_DEST -Force",
                ])
                .env("KEYSTONE_ZIP", archive)
                .env("KEYSTONE_DEST", dest_dir)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("Couldn't extract archive: {}", e))?;
            if !out.status.success() {
                return Err(format!("Extract failed: {}", truncate(&String::from_utf8_lossy(&out.stderr), 220)));
            }
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let out = command(Path::new("unzip"))
                .args(["-o"])
                .arg(archive)
                .args(["-d"])
                .arg(dest_dir)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("Couldn't extract zip: {}", e))?;
            if !out.status.success() {
                return Err(format!("unzip failed: {}", truncate(&String::from_utf8_lossy(&out.stderr), 220)));
            }
            return Ok(());
        }
    }
    let out = command(Path::new("tar"))
        .args(["-xzf"])
        .arg(archive)
        .args(["-C"])
        .arg(dest_dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't extract tar.gz: {}", e))?;
    if !out.status.success() {
        return Err(format!("tar failed: {}", truncate(&String::from_utf8_lossy(&out.stderr), 220)));
    }
    Ok(())
}

fn resolve_whisper_windows_url() -> String {
    if let Ok(resp) = ureq::get("https://api.github.com/repos/ggml-org/whisper.cpp/releases/latest")
        .timeout(Duration::from_secs(12))
        .set("User-Agent", "Keystone/0.1")
        .call()
    {
        if let Ok(v) = resp.into_json::<Value>() {
            if let Some(assets) = v.get("assets").and_then(|x| x.as_array()) {
                for a in assets {
                    let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    if name.eq_ignore_ascii_case("whisper-bin-x64.zip") {
                        if let Some(url) = a.get("browser_download_url").and_then(|x| x.as_str()) {
                            return url.to_string();
                        }
                    }
                }
            }
        }
    }
    WHISPER_WIN_FALLBACK_URL.to_string()
}

fn piper_archive_url() -> (&'static str, &'static str) {
    if cfg!(windows) {
        (PIPER_WIN_URL, "piper.zip")
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            (PIPER_MAC_ARM_URL, "piper.tar.gz")
        } else {
            (PIPER_MAC_X64_URL, "piper.tar.gz")
        }
    } else {
        (PIPER_LINUX_URL, "piper.tar.gz")
    }
}

/// Start a background 1-click install of the offline Local Neural Voice Pack (Piper TTS + neural voice +
/// whisper.cpp + ggml-base.en). If binaries are already present and only a new voice id is requested,
/// downloads only that voice model (~63 MB).
pub fn start_local_install(eng: &Arc<Engine>, voice_id_opt: &str) -> Result<Value, String> {
    {
        let mut g = eng.voice_install.inner.lock().unwrap_or_else(|p| p.into_inner());
        if g.state == "running" {
            return Ok(json!({ "install": g.clone(), "status": status(eng) }));
        }
        *g = InstallSnapshot {
            state: "running".into(),
            step: "Preparing local neural voice…".into(),
            detail: String::new(),
            percent: 2,
            downloaded_bytes: 0,
            total_bytes: 0,
            error: String::new(),
        };
    }

    let voice_entry = LOCAL_PIPER_VOICES
        .iter()
        .find(|(id, _, _, _)| *id == voice_id_opt)
        .unwrap_or(&LOCAL_PIPER_VOICES[0]);
    let voice_id = voice_entry.0.to_string();
    let voice_label = voice_entry.1.to_string();
    let voice_stem = voice_entry.3.to_string();

    let eng2 = eng.clone();
    std::thread::spawn(move || {
        let res: Result<(), String> = (|| {
            let root = voice_root(&eng2.data_dir);
            let tmp_dir = root.join("tmp");
            std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("Couldn't create voice folder: {}", e))?;

            let need_piper = detect_piper_cli(&eng2.data_dir).is_none();
            let voices_dir = root.join("voices");
            let onnx_path = voices_dir.join(format!("{}.onnx", voice_id));
            let json_path = voices_dir.join(format!("{}.onnx.json", voice_id));
            let need_voice = !onnx_path.is_file() || !json_path.is_file();
            let need_whisper = detect_whisper_cli(&eng2.store, &eng2.data_dir).is_none() && cfg!(windows);
            let need_wmodel = detect_whisper_model(&eng2.store, &eng2.data_dir).is_none();

            let only_voice = !need_piper && need_voice && !need_whisper && !need_wmodel;

            // 1. Piper neural TTS binary
            if need_piper {
                let (url, fname) = piper_archive_url();
                let archive = tmp_dir.join(fname);
                download_with_progress(url, &archive, &eng2.voice_install, "Downloading Piper neural voice engine", 4, 18)?;
                eng2.voice_install.update(|s| {
                    s.step = "Extracting Piper voice engine…".into();
                    s.detail = String::new();
                    s.percent = 23;
                });
                extract_archive(&archive, &root.join("piper"))?;
                let _ = std::fs::remove_file(&archive);
                #[cfg(target_os = "macos")]
                {
                    // Clear Gatekeeper quarantine and ensure executable bit on downloaded macOS Piper binaries.
                    let _ = command(Path::new("/usr/bin/xattr"))
                        .args(["-dr", "com.apple.quarantine"])
                        .arg(root.join("piper"))
                        .stdin(Stdio::null())
                        .output();
                    if let Some(bin) = detect_piper_cli(&eng2.data_dir) {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755));
                    }
                }
            }

            // 2. Piper neural voice model (.onnx + .onnx.json)
            if need_voice {
                let onnx_url = format!("https://huggingface.co/rhasspy/piper-voices/resolve/v1.0.0/{}.onnx", voice_stem);
                let json_url = format!("https://huggingface.co/rhasspy/piper-voices/resolve/v1.0.0/{}.onnx.json", voice_stem);
                let (base, span, jbase) = if only_voice { (5, 86, 92) } else { (25, 25, 50) };
                download_with_progress(&onnx_url, &onnx_path, &eng2.voice_install, &format!("Downloading {} neural voice", voice_label), base, span)?;
                download_with_progress(&json_url, &json_path, &eng2.voice_install, &format!("Downloading {} voice config", voice_label), jbase, 3)?;
            }

            // 3. whisper.cpp binary (Windows x64 prebuilt zip)
            if need_whisper {
                let url = resolve_whisper_windows_url();
                let archive = tmp_dir.join("whisper-bin-x64.zip");
                download_with_progress(&url, &archive, &eng2.voice_install, "Downloading Whisper speech engine", 54, 12)?;
                eng2.voice_install.update(|s| {
                    s.step = "Extracting Whisper speech engine…".into();
                    s.detail = String::new();
                    s.percent = 67;
                });
                extract_archive(&archive, &root.join("whisper"))?;
                let _ = std::fs::remove_file(&archive);
            }

            // 4. Whisper base.en model (~148 MB)
            if need_wmodel {
                let model_dest = root.join("models").join("ggml-base.en.bin");
                download_with_progress(WHISPER_MODEL_URL, &model_dest, &eng2.voice_install, "Downloading Whisper speech model (base.en)", 68, 30)?;
            }

            let _ = std::fs::remove_dir_all(&tmp_dir);
            let _ = eng2.store.set_setting("voice.local_voice", &voice_id);
            // Auto-upgrade away from robotic legacy browser voice/STT so 1 click immediately sounds great.
            if matches!(eng2.store.get_setting("voice.tts_engine").as_deref(), None | Some("") | Some("browser")) {
                let _ = eng2.store.set_setting("voice.tts_engine", "auto");
            }
            if matches!(eng2.store.get_setting("voice.stt_engine").as_deref(), None | Some("") | Some("browser")) {
                let _ = eng2.store.set_setting("voice.stt_engine", "auto");
            }
            Ok(())
        })();

        match res {
            Ok(()) => eng2.voice_install.update(|s| {
                s.state = "ok".into();
                s.step = "Local neural voice ready".into();
                s.detail = format!("{} voice + offline Whisper installed", voice_label);
                s.percent = 100;
                s.error = String::new();
            }),
            Err(e) => eng2.voice_install.update(|s| {
                s.state = "failed".into();
                s.step = "Install failed".into();
                s.error = e;
            }),
        }
    });

    Ok(json!({ "install": eng.voice_install.snapshot(), "status": status(eng) }))
}

/// Remove the downloaded `~/.keystone/voice` pack to reclaim disk space.
pub fn remove_local_pack(eng: &Engine) -> Result<Value, String> {
    if eng.voice_install.snapshot().state == "running" {
        return Err("Wait for the current voice download to finish first.".into());
    }
    let root = voice_root(&eng.data_dir);
    if root.exists() {
        std::fs::remove_dir_all(&root).map_err(|e| format!("Couldn't remove local voice pack: {}", e))?;
    }
    eng.voice_install.update(|s| *s = InstallSnapshot::default());
    Ok(status(eng))
}

/// Persist a live voice event (user speech, assistant speech, tool call, or status) directly into
/// a Workspace thread so native Live Voice sessions live inside the exact same thread stream.
pub fn record_thread_voice_event(eng: &Engine, thread_id: &str, body: &Value) -> Result<Value, String> {
    let Some(mut thread) = eng.store.get_thread(thread_id) else {
        return Err("Thread not found".into());
    };
    let kind = body.get("kind").and_then(|x| x.as_str()).unwrap_or("").trim();
    if !matches!(kind, "user" | "text" | "tool" | "status") {
        return Err("Unsupported voice event kind".into());
    }
    let data = body.get("data").cloned().unwrap_or_else(|| json!({}));
    let live = eng.hub.live(&eng.store, thread_id);
    let seq = live.emit(&eng.store, thread_id, kind, data.clone(), true);

    if kind == "user" && thread.title.trim().is_empty() {
        if let Some(t) = data.get("text").and_then(|x| x.as_str()) {
            let clean = t.trim().lines().next().unwrap_or("").trim();
            if !clean.is_empty() {
                thread.title = clean.chars().take(72).collect();
            }
        }
    }
    thread.updated_at = now_ms();
    let _ = eng.store.save_thread(&thread);
    Ok(json!({ "seq": seq, "thread": thread }))
}

/// Build a compact project + thread context summary injected into Live Voice system instructions.
pub fn build_context_brief(eng: &Engine, project_id: &str, thread_id: &str) -> String {
    let mut parts: Vec<String> = vec![];
    if let Some(p) = eng.store.get_project(project_id) {
        parts.push(format!("Active project: {} ({})", p.name, p.path));
        let st = git::status(&p.path);
        if st.get("is_repo").and_then(|x| x.as_bool()) == Some(true) {
            let branch = st.get("branch").and_then(|x| x.as_str()).unwrap_or("");
            let files: Vec<String> = st
                .get("files")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .take(15)
                        .filter_map(|f| {
                            let path = f.get("path").and_then(|x| x.as_str())?;
                            let state = f.get("state").and_then(|x| x.as_str()).unwrap_or("");
                            Some(format!("{} ({})", path, state))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !branch.is_empty() {
                parts.push(format!("Git branch: {}", branch));
            }
            if !files.is_empty() {
                parts.push(format!("Uncommitted changes: {}", files.join(", ")));
            }
        }
        // Include up to 4 recent project memory notes.
        let mems = eng.store.list_memories(Some(&p.id));
        if !mems.is_empty() {
            let notes: Vec<String> = mems
                .iter()
                .take(4)
                .map(|m| format!("- {}: {}", m.title, truncate(m.body.trim(), 220)))
                .collect();
            parts.push(format!("Project memory notes:\n{}", notes.join("\n")));
        }
    }

    if !thread_id.is_empty() {
        if let Some(t) = eng.store.get_thread(thread_id) {
            parts.push(format!(
                "Active thread: \"{}\" on seat {} (mode: {}, {} turns)",
                if t.title.is_empty() { "New thread" } else { &t.title },
                t.seat,
                t.mode,
                t.turns
            ));
            let evs = eng.store.events_after(thread_id, 0);
            let mut recent: Vec<String> = vec![];
            for ev in evs.iter().rev() {
                if recent.len() >= 6 {
                    break;
                }
                match ev.kind.as_str() {
                    "user" => {
                        if let Some(txt) = ev.data.get("text").and_then(|x| x.as_str()) {
                            recent.push(format!("User: {}", truncate(txt.trim(), 320)));
                        }
                    }
                    "text" => {
                        if let Some(txt) = ev.data.get("text").and_then(|x| x.as_str()) {
                            recent.push(format!("Agent: {}", truncate(txt.trim(), 420)));
                        }
                    }
                    _ => {}
                }
            }
            recent.reverse();
            if !recent.is_empty() {
                parts.push(format!("Recent thread context:\n{}", recent.join("\n")));
            }
        }
    }

    parts.join("\n\n")
}

/// Mint a short-lived Gemini Live ephemeral token via `POST /v1beta/auth_tokens`.
/// Long-lived `GEMINI_API_KEY` stays strictly on the local Rust engine.
fn mint_gemini_ephemeral_token(key: &str, expire_secs: i64, new_session_secs: i64) -> Result<String, String> {
    let now = now_secs();
    let payload = json!({
        "uses": 1,
        "expireTime": rfc3339_utc(now + expire_secs),
        "newSessionExpireTime": rfc3339_utc(now + new_session_secs),
    });
    let resp = ureq::post("https://generativelanguage.googleapis.com/v1beta/auth_tokens")
        .timeout(Duration::from_secs(15))
        .set("x-goog-api-key", key)
        .set("Content-Type", "application/json")
        .send_json(payload)
        .map_err(|e| format!("Couldn't create Gemini Live ephemeral token: {}", ureq_error_detail(e)))?;
    let v: Value = resp.into_json().map_err(|e| format!("Invalid Gemini auth_tokens reply: {}", e))?;
    let token = v.get("name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if token.is_empty() {
        return Err("Gemini auth_tokens returned an empty token.".into());
    }
    Ok(token)
}

fn pct_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Mint a short-lived ephemeral session for Gemini 4 Live or OpenAI Realtime.
pub fn create_live_session(eng: &Engine, body: &Value) -> Result<Value, String> {
    let requested = body
        .get("provider")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| eng.store.get_setting("voice.live_provider"))
        .unwrap_or_else(|| "auto".into());
    let project_id = body.get("project_id").and_then(|x| x.as_str()).unwrap_or("");
    let thread_id = body.get("thread_id").and_then(|x| x.as_str()).unwrap_or("");
    let context_brief = build_context_brief(eng, project_id, thread_id);

    let provider = match requested.as_str() {
        "gemini" => "gemini",
        "openai" => "openai",
        "local" => "local",
        _ => {
            if resolve_gemini_key(&eng.store).is_some() {
                "gemini"
            } else if resolve_openai_key(&eng.store).is_some() {
                "openai"
            } else {
                "local"
            }
        }
    };

    match provider {
        "local" => Ok(json!({
            "provider": "local",
            "context_brief": context_brief,
        })),
        "gemini" => {
            let Some((key, _)) = resolve_gemini_key(&eng.store) else {
                return Err("Gemini 4 Live needs a Gemini API key (GEMINI_API_KEY env var or saved in Voice settings).".into());
            };
            let token = mint_gemini_ephemeral_token(&key, 30 * 60, 2 * 60)?;
            let ws_url = format!(
                "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained?access_token={}",
                pct_encode_query(&token)
            );
            let voice = body
                .get("voice")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| eng.store.get_setting("voice.gemini_voice"))
                .unwrap_or_else(|| "Kore".into());
            let thinking = body
                .get("thinking_level")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| eng.store.get_setting("voice.gemini_thinking"))
                .unwrap_or_else(|| "minimal".into());
            Ok(json!({
                "provider": "gemini",
                "model": GEMINI_LIVE_MODEL,
                "ws_url": ws_url,
                "voice": voice,
                "thinking_level": thinking,
                "context_brief": context_brief,
                "expires_in_secs": 1800,
            }))
        }
        "openai" => {
            let Some((key, _)) = resolve_openai_key(&eng.store) else {
                return Err("OpenAI Realtime needs an OpenAI API key (OPENAI_API_KEY env var or saved in Voice settings).".into());
            };
            let preferred_model = eng
                .store
                .get_setting("voice.openai_live_model")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| OPENAI_LIVE_MODEL.into());
            let voice = body
                .get("voice")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| eng.store.get_setting("voice.openai_voice"))
                .unwrap_or_else(|| "marin".into());

            let create = |model: &str, v: &str| -> Result<(String, Value), ureq::Error> {
                let resp = ureq::post("https://api.openai.com/v1/realtime/sessions")
                    .timeout(Duration::from_secs(15))
                    .set("Authorization", &format!("Bearer {}", key))
                    .set("Content-Type", "application/json")
                    .send_json(json!({ "model": model, "voice": v }))?;
                let data: Value = resp.into_json().unwrap_or(json!({}));
                Ok((model.to_string(), data))
            };
            let (model_used, data) = match create(&preferred_model, &voice) {
                Ok(ok) => ok,
                Err(ureq::Error::Status(400 | 404, _)) if preferred_model != OPENAI_LIVE_FALLBACK_MODEL => {
                    create(OPENAI_LIVE_FALLBACK_MODEL, "alloy").map_err(|e| format!("OpenAI Realtime session failed: {}", ureq_error_detail(e)))?
                }
                Err(e) => return Err(format!("OpenAI Realtime session failed: {}", ureq_error_detail(e))),
            };
            let secret = data
                .pointer("/client_secret/value")
                .and_then(|x| x.as_str())
                .or_else(|| data.get("value").and_then(|x| x.as_str()))
                .unwrap_or("")
                .to_string();
            if secret.is_empty() {
                return Err("OpenAI Realtime didn't return an ephemeral client secret.".into());
            }
            Ok(json!({
                "provider": "openai",
                "model": model_used,
                "client_secret": secret,
                "webrtc_url": format!("https://api.openai.com/v1/realtime?model={}", pct_encode_query(&model_used)),
                "voice": voice,
                "context_brief": context_brief,
            }))
        }
        _ => Err("Unknown live voice provider.".into()),
    }
}

/// Mint a short-lived Gemini Live token for streaming dictation via `gemini-transcribe-live-1`.
pub fn create_transcribe_live_token(eng: &Engine) -> Result<Value, String> {
    let Some((key, _)) = resolve_gemini_key(&eng.store) else {
        return Err("Gemini Live Transcribe needs a Gemini API key.".into());
    };
    let token = mint_gemini_ephemeral_token(&key, 10 * 60, 60)?;
    let ws_url = format!(
        "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained?access_token={}",
        pct_encode_query(&token)
    );
    Ok(json!({
        "model": GEMINI_TRANSCRIBE_LIVE_MODEL,
        "ws_url": ws_url,
    }))
}

/// List preset Gemini voices from `GET /v1beta/voices?type=prebuilt` (falling back to built-ins).
pub fn list_gemini_voices(eng: &Engine) -> Value {
    let fallback: Vec<Value> = DEFAULT_GEMINI_VOICES.iter().map(|(id, desc)| json!({ "id": id, "label": id, "hint": desc })).collect();
    let Some((key, _)) = resolve_gemini_key(&eng.store) else {
        return json!({ "voices": fallback, "source": "builtin" });
    };
    let res = ureq::get("https://generativelanguage.googleapis.com/v1beta/voices?type=prebuilt&pageSize=60")
        .timeout(Duration::from_secs(10))
        .set("x-goog-api-key", &key)
        .call();
    let Ok(resp) = res else {
        return json!({ "voices": fallback, "source": "builtin" });
    };
    let Ok(v) = resp.into_json::<Value>() else {
        return json!({ "voices": fallback, "source": "builtin" });
    };
    let mut out: Vec<Value> = vec![];
    if let Some(arr) = v.get("voices").and_then(|x| x.as_array()) {
        for item in arr {
            let name = item.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
            let id = name.rsplit('/').next().unwrap_or(name).trim();
            if id.is_empty() {
                continue;
            }
            let display = item.get("displayName").and_then(|x| x.as_str()).unwrap_or(id);
            let desc = item.get("description").and_then(|x| x.as_str()).unwrap_or("");
            out.push(json!({ "id": id, "label": display, "hint": truncate(desc, 60) }));
        }
    }
    if out.is_empty() {
        json!({ "voices": fallback, "source": "builtin" })
    } else {
        json!({ "voices": out, "source": "api" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_formats_utc_correctly() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn multipart_wav_contains_headers_and_bytes() {
        let wav = b"RIFF1234WAVE";
        let body = build_multipart_wav("bnd", "file", "speech.wav", "audio/wav", wav, &[("model", "whisper-1"), ("language", "en")]);
        let s = String::from_utf8_lossy(&body);
        assert!(s.contains("--bnd\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n"));
        assert!(s.contains("name=\"file\"; filename=\"speech.wav\""));
        assert!(s.contains("Content-Type: audio/wav"));
        assert!(s.contains("RIFF1234WAVE"));
        assert!(s.ends_with("--bnd--\r\n"));
    }

    #[test]
    fn gemini_text_extraction_handles_parts() {
        let v = json!({
            "candidates": [{
                "content": {
                    "parts": [{ "text": "Fix the bug" }, { "text": "in server.rs" }]
                }
            }]
        });
        assert_eq!(extract_gemini_text(&v), "Fix the bug in server.rs");
    }

    #[test]
    fn secret_keys_are_marked_private() {
        assert!(is_secret_key("voice.gemini_api_key"));
        assert!(is_secret_key("voice.openai_api_key"));
        assert!(is_secret_key("openrouter.api_key"));
        assert!(is_secret_key("mcp.secret.official_notion"));
        assert!(is_secret_key("mcp.secret.m365_bearer"));
        assert!(!is_secret_key("voice.gemini_voice"));
        assert!(!is_secret_key("voice.stt_engine"));
    }

    #[test]
    fn percent_encode_preserves_unreserved() {
        assert_eq!(pct_encode_query("auth_tokens/abc+1=2"), "auth_tokens%2Fabc%2B1%3D2");
    }

    #[test]
    fn gemini_interaction_audio_extraction_handles_steps() {
        let v = json!({
            "steps": [{
                "type": "model_output",
                "content": [{ "type": "audio", "data": "UklGRg==", "mime_type": "audio/wav" }]
            }]
        });
        assert_eq!(extract_gemini_interaction_audio(&v), Some(("UklGRg==".into(), "audio/wav".into())));
    }

    #[test]
    fn local_pack_detection_finds_nested_binaries_and_voices() {
        let root = std::env::temp_dir().join(format!("ks-voice-test-{}", new_id("t")));
        let piper_sub = root.join("voice").join("piper").join("piper");
        let voices_dir = root.join("voice").join("voices");
        let whisper_sub = root.join("voice").join("whisper").join("Release");
        let models_dir = root.join("voice").join("models");
        std::fs::create_dir_all(&piper_sub).unwrap();
        std::fs::create_dir_all(&voices_dir).unwrap();
        std::fs::create_dir_all(&whisper_sub).unwrap();
        std::fs::create_dir_all(&models_dir).unwrap();

        let piper_bin = piper_sub.join(if cfg!(windows) { "piper.exe" } else { "piper" });
        let whisper_bin = whisper_sub.join(if cfg!(windows) { "whisper-cli.exe" } else { "whisper-cli" });
        std::fs::write(&piper_bin, b"stub").unwrap();
        std::fs::write(&whisper_bin, b"stub").unwrap();
        std::fs::write(models_dir.join("ggml-base.en.bin"), b"stub").unwrap();
        std::fs::write(voices_dir.join("en_US-lessac-medium.onnx"), b"stub").unwrap();
        std::fs::write(voices_dir.join("en_US-lessac-medium.onnx.json"), b"{}").unwrap();
        // Incomplete voice without .onnx.json should be ignored.
        std::fs::write(voices_dir.join("en_US-orphan.onnx"), b"stub").unwrap();

        assert_eq!(detect_piper_cli(&root), Some(piper_bin));
        assert_eq!(installed_piper_voices(&root), vec!["en_US-lessac-medium".to_string()]);
        let store = Store::open(&root.join("test.db")).unwrap();
        assert_eq!(detect_whisper_cli(&store, &root), Some(whisper_bin));
        assert_eq!(detect_whisper_model(&store, &root), Some(models_dir.join("ggml-base.en.bin")));
        let found = detect_piper_model(&store, &root, "");
        assert_eq!(found.map(|(_, id)| id), Some("en_US-lessac-medium".to_string()));

        let _ = std::fs::remove_dir_all(&root);
    }
}
