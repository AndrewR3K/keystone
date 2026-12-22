//! Native WebView2 Chrome DevTools Protocol (CDP) bridge, telemetry ring buffers, navigation
//! verification, visual screenshots, and trusted input dispatch.
//!
//! Security: all CDP calls execute strictly inside the Rust host via COM `ICoreWebView2` and are
//! invoked exclusively from Keystone's own `"main"` loopback UI webview. External web pages loaded
//! in `browser_*` child webviews still have zero Tauri IPC permissions.

use base64::Engine as _;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Webview};

const MAX_CONSOLE: usize = 250;
const MAX_NETWORK: usize = 300;
const MAX_DIALOGS: usize = 20;

fn now_ms() -> i64 {
    keystone_core::util::now_ms()
}

#[derive(Debug, Clone, Serialize)]
pub struct ConsoleEntry {
    pub ts: i64,
    pub level: String,
    pub text: String,
    pub source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stack: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NetworkEntry {
    pub id: String,
    pub ts: i64,
    pub method: String,
    pub url: String,
    pub resource_type: String,
    pub status: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status_text: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mime_type: String,
    pub failed: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error_text: String,
    pub finished: bool,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DialogEntry {
    pub ts: i64,
    pub kind: String,
    pub message: String,
    pub default_prompt: String,
    pub handled: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct NavStatus {
    pub start_seq: u64,
    pub done_seq: u64,
    pub in_flight: bool,
    pub url: String,
    pub title: String,
    pub ok: bool,
    pub http_status: i32,
    pub web_error: String,
    pub finished_ms: i64,
}

#[derive(Default)]
struct TabTelemetry {
    attached: bool,
    console: VecDeque<ConsoleEntry>,
    network: VecDeque<NetworkEntry>,
    dialogs: VecDeque<DialogEntry>,
    nav: NavStatus,
    emulation: Option<Value>,
    muted: bool,
}

impl TabTelemetry {
    fn console_error_count(&self) -> usize {
        self.console.iter().filter(|c| c.level == "error" || c.level == "exception").count()
    }
    fn network_error_count(&self) -> usize {
        self.network.iter().filter(|n| n.failed || n.status >= 400).count()
    }
}

pub struct BrowserRuntime {
    tabs: Mutex<HashMap<String, TabTelemetry>>,
    nav_cv: Condvar,
    pub shots_dir: PathBuf,
}

impl BrowserRuntime {
    pub fn new(shots_dir: PathBuf) -> Arc<Self> {
        let _ = std::fs::create_dir_all(&shots_dir);
        Arc::new(Self {
            tabs: Mutex::new(HashMap::new()),
            nav_cv: Condvar::new(),
            shots_dir,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, TabTelemetry>> {
        self.tabs.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn remove_tab(&self, id: &str) {
        self.lock().remove(id);
    }

    pub fn set_muted(&self, id: &str, muted: bool) {
        let mut map = self.lock();
        map.entry(id.to_string()).or_default().muted = muted;
    }

    pub fn is_muted(&self, id: &str) -> bool {
        self.lock().get(id).map(|t| t.muted).unwrap_or(false)
    }

    pub fn begin_navigation(&self, id: &str, url: &str) -> u64 {
        let mut map = self.lock();
        let tab = map.entry(id.to_string()).or_default();
        tab.nav.start_seq += 1;
        tab.nav.in_flight = true;
        tab.nav.url = url.to_string();
        tab.nav.ok = false;
        tab.nav.http_status = 0;
        tab.nav.web_error.clear();
        tab.nav.start_seq
    }

    pub fn finish_navigation(&self, app: &AppHandle, id: &str, ok: bool, http_status: i32, web_error: String, url: Option<String>, title: Option<String>) {
        let meta = {
            let mut map = self.lock();
            let tab = map.entry(id.to_string()).or_default();
            if tab.nav.start_seq == 0 {
                tab.nav.start_seq = 1;
            }
            tab.nav.done_seq = tab.nav.start_seq;
            tab.nav.in_flight = false;
            tab.nav.ok = ok;
            tab.nav.http_status = http_status;
            tab.nav.web_error = web_error;
            tab.nav.finished_ms = now_ms();
            if let Some(u) = url.filter(|s| !s.is_empty()) {
                tab.nav.url = u;
            }
            if let Some(t) = title.filter(|s| !s.is_empty()) {
                tab.nav.title = t;
            }
            self.nav_cv.notify_all();
            meta_payload(id, tab)
        };
        let _ = app.emit_to("main", "browser:meta", meta);
    }

    pub fn set_title(&self, app: &AppHandle, id: &str, title: String) {
        let meta = {
            let mut map = self.lock();
            let tab = map.entry(id.to_string()).or_default();
            tab.nav.title = title;
            meta_payload(id, tab)
        };
        let _ = app.emit_to("main", "browser:meta", meta);
    }

    pub fn wait_navigation(&self, id: &str, expected_seq: u64, timeout: Duration) -> NavStatus {
        let deadline = Instant::now() + timeout;
        let mut map = self.lock();
        loop {
            if let Some(tab) = map.get(id) {
                if tab.nav.done_seq >= expected_seq && !tab.nav.in_flight {
                    return tab.nav.clone();
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return map.get(id).map(|t| t.nav.clone()).unwrap_or_default();
            }
            let (ng, _) = self.nav_cv.wait_timeout(map, deadline - now).unwrap_or_else(|p| p.into_inner());
            map = ng;
        }
    }

    pub fn nav_snapshot(&self, id: &str) -> Value {
        let map = self.lock();
        if let Some(tab) = map.get(id) {
            meta_payload(id, tab)
        } else {
            json!({
                "id": id,
                "ok": false,
                "http_status": 0,
                "web_error": "",
                "title": "",
                "url": "",
                "console_errors": 0,
                "network_errors": 0,
                "open_dialog": Value::Null,
                "emulation": Value::Null,
            })
        }
    }

    pub fn set_emulation(&self, app: &AppHandle, id: &str, em: Option<Value>) {
        let meta = {
            let mut map = self.lock();
            let tab = map.entry(id.to_string()).or_default();
            tab.emulation = em;
            meta_payload(id, tab)
        };
        let _ = app.emit_to("main", "browser:meta", meta);
    }

    pub fn push_console(&self, app: &AppHandle, id: &str, entry: ConsoleEntry) {
        let meta = {
            let mut map = self.lock();
            let tab = map.entry(id.to_string()).or_default();
            if tab.console.len() >= MAX_CONSOLE {
                tab.console.pop_front();
            }
            tab.console.push_back(entry);
            meta_payload(id, tab)
        };
        let _ = app.emit_to("main", "browser:meta", meta);
    }

    pub fn on_network_event(&self, app: &AppHandle, id: &str, event_name: &str, v: &Value) {
        let mut emit_meta = None;
        {
            let mut map = self.lock();
            let tab = map.entry(id.to_string()).or_default();
            let req_id = v.get("requestId").and_then(|x| x.as_str()).unwrap_or("").to_string();
            match event_name {
                "Network.requestWillBeSent" => {
                    let req = &v["request"];
                    let url = req.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    if url.starts_with("data:") {
                        return;
                    }
                    let method = req.get("method").and_then(|x| x.as_str()).unwrap_or("GET").to_string();
                    let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("Other").to_string();
                    if tab.network.len() >= MAX_NETWORK {
                        tab.network.pop_front();
                    }
                    tab.network.push_back(NetworkEntry {
                        id: req_id,
                        ts: now_ms(),
                        method,
                        url,
                        resource_type: rtype,
                        status: 0,
                        status_text: String::new(),
                        mime_type: String::new(),
                        failed: false,
                        error_text: String::new(),
                        finished: false,
                        duration_ms: 0,
                    });
                }
                "Network.responseReceived" => {
                    let resp = &v["response"];
                    let status = resp.get("status").and_then(|x| x.as_i64()).unwrap_or(0);
                    let status_text = resp.get("statusText").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let mime_type = resp.get("mimeType").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    if let Some(entry) = tab.network.iter_mut().rev().find(|n| n.id == req_id) {
                        entry.status = status;
                        entry.status_text = status_text;
                        entry.mime_type = mime_type;
                        entry.duration_ms = (now_ms() - entry.ts).max(0);
                        if status >= 400 {
                            entry.failed = true;
                            emit_meta = Some(meta_payload(id, tab));
                        }
                    }
                }
                "Network.loadingFailed" => {
                    let err = v.get("errorText").and_then(|x| x.as_str()).unwrap_or("Request failed").to_string();
                    let canceled = v.get("canceled").and_then(|x| x.as_bool()).unwrap_or(false);
                    if let Some(entry) = tab.network.iter_mut().rev().find(|n| n.id == req_id) {
                        entry.failed = !canceled;
                        entry.error_text = if canceled { format!("Canceled ({})", err) } else { err };
                        entry.finished = true;
                        entry.duration_ms = (now_ms() - entry.ts).max(0);
                        if !canceled {
                            emit_meta = Some(meta_payload(id, tab));
                        }
                    }
                }
                "Network.loadingFinished" => {
                    if let Some(entry) = tab.network.iter_mut().rev().find(|n| n.id == req_id) {
                        entry.finished = true;
                        entry.duration_ms = (now_ms() - entry.ts).max(0);
                    }
                }
                _ => {}
            }
        }
        if let Some(meta) = emit_meta {
            let _ = app.emit_to("main", "browser:meta", meta);
        }
    }

    pub fn push_dialog(&self, app: &AppHandle, id: &str, kind: String, message: String, default_prompt: String) {
        let meta = {
            let mut map = self.lock();
            let tab = map.entry(id.to_string()).or_default();
            if tab.dialogs.len() >= MAX_DIALOGS {
                tab.dialogs.pop_front();
            }
            tab.dialogs.push_back(DialogEntry {
                ts: now_ms(),
                kind,
                message,
                default_prompt,
                handled: false,
            });
            meta_payload(id, tab)
        };
        let _ = app.emit_to("main", "browser:meta", meta);
    }

    pub fn mark_dialog_handled(&self, app: &AppHandle, id: &str) {
        let meta = {
            let mut map = self.lock();
            let tab = map.entry(id.to_string()).or_default();
            if let Some(d) = tab.dialogs.iter_mut().rev().find(|d| !d.handled) {
                d.handled = true;
            }
            meta_payload(id, tab)
        };
        let _ = app.emit_to("main", "browser:meta", meta);
    }

    pub fn read_console(&self, id: &str, level: &str, clear: bool, limit: usize) -> Value {
        let mut map = self.lock();
        let tab = map.entry(id.to_string()).or_default();
        let filt = level.trim().to_lowercase();
        let all: Vec<ConsoleEntry> = tab
            .console
            .iter()
            .filter(|c| match filt.as_str() {
                "" | "all" => true,
                "error" | "errors" => c.level == "error" || c.level == "exception",
                "warn" | "warning" | "warnings" => c.level == "warning" || c.level == "warn" || c.level == "error" || c.level == "exception",
                other => c.level == other,
            })
            .cloned()
            .collect();
        let total = all.len();
        let cap = limit.clamp(1, MAX_CONSOLE);
        let entries = if all.len() > cap { all[all.len() - cap..].to_vec() } else { all };
        let error_count = tab.console_error_count();
        if clear {
            tab.console.clear();
        }
        json!({
            "tab_id": id,
            "total": total,
            "error_count": error_count,
            "entries": entries,
        })
    }

    pub fn read_network(&self, id: &str, failed_only: bool, clear: bool, limit: usize) -> Value {
        let mut map = self.lock();
        let tab = map.entry(id.to_string()).or_default();
        let all: Vec<NetworkEntry> = tab
            .network
            .iter()
            .filter(|n| !failed_only || n.failed || n.status >= 400)
            .cloned()
            .collect();
        let total = all.len();
        let cap = limit.clamp(1, MAX_NETWORK);
        let entries = if all.len() > cap { all[all.len() - cap..].to_vec() } else { all };
        let failed_count = tab.network_error_count();
        if clear {
            tab.network.clear();
        }
        json!({
            "tab_id": id,
            "total": total,
            "failed_count": failed_count,
            "entries": entries,
        })
    }

    pub fn save_screenshot_png(&self, id: &str, b64: &str) -> Result<(PathBuf, usize, u32, u32), String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .map_err(|e| format!("Failed to decode screenshot PNG: {}", e))?;
        let (w, h) = png_dimensions(&bytes);
        let safe: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').take(24).collect();
        let _ = std::fs::create_dir_all(&self.shots_dir);
        // Prune older screenshots beyond 40 files so disk doesn't grow unbounded.
        if let Ok(rd) = std::fs::read_dir(&self.shots_dir) {
            let mut files: Vec<_> = rd.flatten().filter(|e| e.path().is_file()).collect();
            if files.len() > 40 {
                files.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
                for old in files.iter().take(files.len() - 40) {
                    let _ = std::fs::remove_file(old.path());
                }
            }
        }
        let path = self.shots_dir.join(format!("shot-{}-{}.png", safe, now_ms()));
        std::fs::write(&path, &bytes).map_err(|e| format!("Could not save screenshot: {}", e))?;
        Ok((path, bytes.len(), w, h))
    }
}

fn meta_payload(id: &str, tab: &TabTelemetry) -> Value {
    let open_dialog = tab.dialogs.iter().rev().find(|d| !d.handled).cloned();
    json!({
        "id": id,
        "url": tab.nav.url,
        "title": tab.nav.title,
        "ok": tab.nav.ok,
        "http_status": tab.nav.http_status,
        "web_error": tab.nav.web_error,
        "in_flight": tab.nav.in_flight,
        "console_errors": tab.console_error_count(),
        "network_errors": tab.network_error_count(),
        "open_dialog": open_dialog,
        "emulation": tab.emulation,
    })
}

fn png_dimensions(bytes: &[u8]) -> (u32, u32) {
    if bytes.len() >= 24 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (w, h);
    }
    (0, 0)
}

#[cfg(windows)]
fn format_remote_arg(arg: &Value) -> String {
    if let Some(s) = arg.get("value").and_then(|v| v.as_str()) {
        return s.to_string();
    }
    if let Some(v) = arg.get("value") {
        if !v.is_null() {
            return v.to_string();
        }
    }
    if let Some(d) = arg.get("description").and_then(|v| v.as_str()) {
        return d.to_string();
    }
    if let Some(u) = arg.get("unserializableValue").and_then(|v| v.as_str()) {
        return u.to_string();
    }
    arg.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string()
}

#[cfg(windows)]
fn format_stack(stack: &Value) -> String {
    let Some(frames) = stack.get("callFrames").and_then(|x| x.as_array()) else {
        return String::new();
    };
    let mut lines = vec![];
    for f in frames.iter().take(6) {
        let fn_name = f.get("functionName").and_then(|x| x.as_str()).filter(|s| !s.is_empty()).unwrap_or("(anonymous)");
        let url = f.get("url").and_then(|x| x.as_str()).unwrap_or("");
        let line = f.get("lineNumber").and_then(|x| x.as_i64()).unwrap_or(0) + 1;
        let col = f.get("columnNumber").and_then(|x| x.as_i64()).unwrap_or(0) + 1;
        lines.push(format!("  at {} ({}:{}:{})", fn_name, url, line, col));
    }
    lines.join("\n")
}

#[cfg(windows)]
fn web_error_name(status: webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_WEB_ERROR_STATUS) -> String {
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    match status {
        COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN => String::new(),
        COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT => "ERR_CONNECTION_REFUSED (CannotConnect — nothing appears to be listening on this address/port)".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED => "ERR_CONNECTION_ABORTED".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET => "ERR_CONNECTION_RESET".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => "ERR_INTERNET_DISCONNECTED".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => "ERR_NAME_NOT_RESOLVED (DNS lookup failed)".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => "ERR_TIMED_OUT".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE => "ERR_ADDRESS_UNREACHABLE".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED => "ERR_TOO_MANY_REDIRECTS".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED => "ERR_ABORTED (navigation canceled)".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_ERROR_HTTP_INVALID_SERVER_RESPONSE => "ERR_INVALID_HTTP_RESPONSE".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT => "ERR_CERT_COMMON_NAME_INVALID".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED => "ERR_CERT_DATE_INVALID".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID => "ERR_CERT_INVALID".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED => "ERR_CERT_REVOKED".into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_UNEXPECTED_ERROR => "ERR_UNEXPECTED".into(),
        other => format!("WebErrorStatus({})", other.0),
    }
}

/// Pure DOM media/WebAudio mute helper injected on non-Windows WebViews (zero IPC access).
/// Windows WebView2 uses native engine-level `ICoreWebView2_8::SetIsMuted` instead.
#[cfg(not(windows))]
pub const MUTE_INIT_SCRIPT: &str = r#"(function(){
  if (window.__ksMuteInit) return;
  window.__ksMuteInit = true;
  var muted = false;
  var prevMuted = new WeakMap();
  var audioCtxs = new Set();
  var suspendedByMute = new WeakSet();
  var origPlay = HTMLMediaElement.prototype.play;
  var applyEl = function(el) {
    if (!el || !(el instanceof HTMLMediaElement)) return;
    if (muted) {
      if (!prevMuted.has(el)) prevMuted.set(el, !!el.muted);
      if (!el.muted) el.muted = true;
    } else if (prevMuted.has(el)) {
      el.muted = prevMuted.get(el);
      prevMuted.delete(el);
    }
  };
  var scan = function() {
    var list = document.querySelectorAll ? document.querySelectorAll('audio,video') : [];
    for (var i = 0; i < list.length; i++) applyEl(list[i]);
  };
  var wrapCtx = function(name) {
    var Orig = window[name];
    if (typeof Orig !== 'function') return;
    function Wrapped() {
      var args = Array.prototype.slice.call(arguments);
      var ctx = new (Function.prototype.bind.apply(Orig, [null].concat(args)))();
      try {
        audioCtxs.add(ctx);
        if (muted && ctx.state === 'running' && ctx.suspend) {
          suspendedByMute.add(ctx);
          ctx.suspend().catch(function(){});
        }
      } catch (e) {}
      return ctx;
    }
    Wrapped.prototype = Orig.prototype;
    try { Object.defineProperty(Wrapped, 'name', { value: name }); } catch (e) {}
    window[name] = Wrapped;
  };
  wrapCtx('AudioContext');
  wrapCtx('webkitAudioContext');
  document.addEventListener('play', function(ev) {
    if (muted) applyEl(ev.target);
  }, true);
  if (typeof origPlay === 'function') {
    HTMLMediaElement.prototype.play = function() {
      if (muted) applyEl(this);
      return origPlay.apply(this, arguments);
    };
  }
  window.__ksSetMuted = function(on) {
    muted = !!on;
    scan();
    audioCtxs.forEach(function(ctx) {
      try {
        if (muted) {
          if (ctx.state === 'running' && ctx.suspend) {
            suspendedByMute.add(ctx);
            ctx.suspend().catch(function(){});
          }
        } else if (suspendedByMute.has(ctx) && ctx.resume) {
          suspendedByMute.delete(ctx);
          ctx.resume().catch(function(){});
        }
      } catch (e) {}
    });
  };
  var obs = new MutationObserver(function() { if (muted) scan(); });
  var attach = function() {
    if (document.documentElement) obs.observe(document.documentElement, { childList: true, subtree: true });
    if (muted) scan();
  };
  if (document.documentElement) attach();
  else document.addEventListener('DOMContentLoaded', attach, { once: true });
})();"#;

#[cfg(not(windows))]
pub fn mute_eval_script(muted: bool) -> String {
    format!("{}\nif (window.__ksSetMuted) window.__ksSetMuted({});", MUTE_INIT_SCRIPT, if muted { "true" } else { "false" })
}

/// Apply native engine-level mute on Windows WebView2 (`ICoreWebView2_8::SetIsMuted`),
/// or DOM/WebAudio mute on macOS/Linux WebViews.
pub fn set_tab_muted(wv: &Webview, muted: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        wv.with_webview(move |platform_wv| {
            use webview2_com::Microsoft::Web::WebView2::Win32::*;
            use windows_core::Interface;
            let res = (|| {
                let controller = platform_wv.controller();
                let core = unsafe { controller.CoreWebView2() }.map_err(|e| e.to_string())?;
                let core8: ICoreWebView2_8 = core.cast().map_err(|e| format!("WebView2 mute requires Runtime 90+: {}", e))?;
                unsafe { core8.SetIsMuted(muted) }.map_err(|e| e.to_string())
            })();
            let _ = tx.send(res);
        })
        .map_err(|e| format!("Could not access WebView2: {}", e))?;
        return rx.recv_timeout(Duration::from_secs(3)).unwrap_or_else(|_| Err("Timed out muting tab".into()));
    }
    #[cfg(not(windows))]
    {
        wv.eval(&mute_eval_script(muted)).map_err(|e| format!("Could not mute tab: {}", e))
    }
}

/// Attach WebView2 NavigationCompleted, DocumentTitleChanged, and CDP Runtime/Log/Network/Page
/// event listeners once per child browser WebView2.
#[cfg(windows)]
pub fn attach_tab_cdp(wv: &Webview, app: AppHandle, runtime: Arc<BrowserRuntime>, id: String) {
    {
        let mut map = runtime.lock();
        let tab = map.entry(id.clone()).or_default();
        if tab.attached {
            return;
        }
        tab.attached = true;
    }

    let _ = wv.with_webview(move |platform_wv| {
        use webview2_com::Microsoft::Web::WebView2::Win32::*;
        use windows_core::Interface;

        let controller = platform_wv.controller();
        let Ok(core) = (unsafe { controller.CoreWebView2() }) else { return };

        // 1. NavigationCompleted -> real HTTP status + WebErrorStatus + title + url.
        {
            let rt = runtime.clone();
            let app_c = app.clone();
            let id_c = id.clone();
            let handler = webview2_com::NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                let mut is_ok = windows_core::BOOL(0);
                let mut err_status = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                let mut http_status: i32 = 0;
                if let Some(a) = args.as_ref() {
                    let _ = unsafe { a.IsSuccess(&mut is_ok) };
                    let _ = unsafe { a.WebErrorStatus(&mut err_status) };
                    if let Ok(a2) = a.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                        let _ = unsafe { a2.HttpStatusCode(&mut http_status) };
                    }
                }
                let mut url_opt = None;
                let mut title_opt = None;
                if let Some(s) = sender.as_ref() {
                    let mut pw_u = windows_core::PWSTR::null();
                    if unsafe { s.Source(&mut pw_u) }.is_ok() {
                        url_opt = Some(webview2_com::take_pwstr(pw_u));
                    }
                    let mut pw_t = windows_core::PWSTR::null();
                    if unsafe { s.DocumentTitle(&mut pw_t) }.is_ok() {
                        title_opt = Some(webview2_com::take_pwstr(pw_t));
                    }
                }
                if url_opt.as_deref() == Some("about:blank") {
                    return Ok(());
                }
                let ok = is_ok.as_bool() && (http_status == 0 || http_status < 400);
                let err_msg = if !is_ok.as_bool() {
                    let msg = web_error_name(err_status);
                    if msg.is_empty() && http_status >= 400 {
                        format!("HTTP {}", http_status)
                    } else if msg.is_empty() {
                        "Navigation failed".into()
                    } else {
                        msg
                    }
                } else if http_status >= 400 {
                    format!("HTTP {}", http_status)
                } else {
                    String::new()
                };
                rt.finish_navigation(&app_c, &id_c, ok, http_status, err_msg, url_opt, title_opt);
                Ok(())
            }));
            let mut token = 0i64;
            let _ = unsafe { core.add_NavigationCompleted(&handler, &mut token) };
        }

        // 2. DocumentTitleChanged -> live page titles in tab bar.
        {
            let rt = runtime.clone();
            let app_c = app.clone();
            let id_c = id.clone();
            let handler = webview2_com::DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
                if let Some(s) = sender.as_ref() {
                    let mut pw = windows_core::PWSTR::null();
                    if unsafe { s.DocumentTitle(&mut pw) }.is_ok() {
                        let title = webview2_com::take_pwstr(pw);
                        if !title.trim().is_empty() {
                            rt.set_title(&app_c, &id_c, title);
                        }
                    }
                }
                Ok(())
            }));
            let mut token = 0i64;
            let _ = unsafe { core.add_DocumentTitleChanged(&handler, &mut token) };
        }

        // 3. Subscribe to CDP Console, Exceptions, Log, Network, and JS Dialog events.
        let events = [
            "Runtime.consoleAPICalled",
            "Runtime.exceptionThrown",
            "Log.entryAdded",
            "Network.requestWillBeSent",
            "Network.responseReceived",
            "Network.loadingFailed",
            "Network.loadingFinished",
            "Page.javascriptDialogOpening",
        ];
        for ev_name in events {
            let pw_ev = webview2_com::CoTaskMemPWSTR::from(ev_name);
            let Ok(receiver) = (unsafe { core.GetDevToolsProtocolEventReceiver(*pw_ev.as_ref().as_pcwstr()) }) else {
                continue;
            };
            let rt = runtime.clone();
            let app_c = app.clone();
            let id_c = id.clone();
            let ev_owned = ev_name.to_string();
            let handler = webview2_com::DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(a) = args.as_ref() else { return Ok(()) };
                let mut pw = windows_core::PWSTR::null();
                if unsafe { a.ParameterObjectAsJson(&mut pw) }.is_err() {
                    return Ok(());
                }
                let raw = webview2_com::take_pwstr(pw);
                let Ok(v) = serde_json::from_str::<Value>(&raw) else { return Ok(()) };
                match ev_owned.as_str() {
                    "Runtime.consoleAPICalled" => {
                        let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("log");
                        let level = match kind {
                            "warning" => "warn",
                            other => other,
                        };
                        let text = v
                            .get("args")
                            .and_then(|x| x.as_array())
                            .map(|arr| arr.iter().map(format_remote_arg).collect::<Vec<_>>().join(" "))
                            .unwrap_or_default();
                        let stack = v.get("stackTrace").map(format_stack).unwrap_or_default();
                        let (url, line) = v
                            .pointer("/stackTrace/callFrames/0")
                            .map(|f| {
                                (
                                    f.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                    f.get("lineNumber").and_then(|x| x.as_i64()).map(|n| n + 1),
                                )
                            })
                            .unwrap_or_default();
                        rt.push_console(
                            &app_c,
                            &id_c,
                            ConsoleEntry {
                                ts: now_ms(),
                                level: level.to_string(),
                                text,
                                source: "console".into(),
                                url,
                                line,
                                stack,
                            },
                        );
                    }
                    "Runtime.exceptionThrown" => {
                        let det = &v["exceptionDetails"];
                        let text = det
                            .pointer("/exception/description")
                            .and_then(|x| x.as_str())
                            .or_else(|| det.get("text").and_then(|x| x.as_str()))
                            .unwrap_or("Uncaught exception")
                            .to_string();
                        let url = det.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let line = det.get("lineNumber").and_then(|x| x.as_i64()).map(|n| n + 1);
                        let stack = det.get("stackTrace").map(format_stack).unwrap_or_default();
                        rt.push_console(
                            &app_c,
                            &id_c,
                            ConsoleEntry {
                                ts: now_ms(),
                                level: "exception".into(),
                                text,
                                source: "exception".into(),
                                url,
                                line,
                                stack,
                            },
                        );
                    }
                    "Log.entryAdded" => {
                        let e = &v["entry"];
                        let level = e.get("level").and_then(|x| x.as_str()).unwrap_or("info");
                        let level = if level == "warning" { "warn" } else { level };
                        let text = e.get("text").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let source = e.get("source").and_then(|x| x.as_str()).unwrap_or("browser").to_string();
                        let url = e.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let line = e.get("lineNumber").and_then(|x| x.as_i64());
                        rt.push_console(
                            &app_c,
                            &id_c,
                            ConsoleEntry {
                                ts: now_ms(),
                                level: level.to_string(),
                                text,
                                source,
                                url,
                                line,
                                stack: String::new(),
                            },
                        );
                    }
                    "Page.javascriptDialogOpening" => {
                        let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("alert").to_string();
                        let msg = v.get("message").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let def = v.get("defaultPrompt").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        rt.push_dialog(&app_c, &id_c, kind, msg, def);
                    }
                    other if other.starts_with("Network.") => {
                        rt.on_network_event(&app_c, &id_c, other, &v);
                    }
                    _ => {}
                }
                Ok(())
            }));
            let mut token = 0i64;
            let _ = unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token) };
        }

        // 4. Enable CDP domains immediately so events capture from the very first navigation.
        for domain_enable in ["Runtime.enable", "Log.enable", "Network.enable", "Page.enable"] {
            let pw_m = webview2_com::CoTaskMemPWSTR::from(domain_enable);
            let pw_p = webview2_com::CoTaskMemPWSTR::from("{}");
            let cb = webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
            let _ = unsafe { core.CallDevToolsProtocolMethod(*pw_m.as_ref().as_pcwstr(), *pw_p.as_ref().as_pcwstr(), &cb) };
        }
    });
}

#[cfg(not(windows))]
pub fn attach_tab_cdp(_wv: &Webview, _app: AppHandle, _runtime: Arc<BrowserRuntime>, _id: String) {}

/// Native macOS WKWebView JavaScript evaluation returning a JSON value without exposing Tauri IPC.
#[cfg(target_os = "macos")]
pub async fn macos_eval_js(wv: &Webview, script: &str, timeout: Duration) -> Result<Value, String> {
    use block2::RcBlock;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSError, NSString};
    use objc2_web_kit::WKWebView;
    use std::sync::Mutex;

    // Wrap the user script so WKWebView always hands back a JSON-encoded NSString.
    let wrapped = format!(
        "(function(){{ try {{ var __r = (function(){{ return ({}); }})(); return JSON.stringify(__r === undefined ? null : __r); }} catch(__e) {{ return JSON.stringify({{ __ks_eval_err: String(__e && __e.message ? __e.message : __e) }}); }} }})()",
        script
    );
    let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let tx_cell = Arc::new(Mutex::new(Some(tx)));

    wv.with_webview(move |platform_wv| {
        let ptr = platform_wv.inner() as *const WKWebView;
        if ptr.is_null() {
            if let Some(s) = tx_cell.lock().ok().and_then(|mut g| g.take()) {
                let _ = s.send(Err("WKWebView handle is not ready".into()));
            }
            return;
        }
        let js_str = NSString::from_str(&wrapped);
        let cell_cb = tx_cell.clone();
        let block = RcBlock::new(move |obj: *mut AnyObject, err: *mut NSError| {
            let Some(sender) = cell_cb.lock().ok().and_then(|mut g| g.take()) else {
                return;
            };
            if !err.is_null() {
                let msg = unsafe { (&*err).localizedDescription().to_string() };
                let _ = sender.send(Err(format!("Script error: {}", msg)));
                return;
            }
            if obj.is_null() {
                let _ = sender.send(Ok("null".into()));
                return;
            }
            let raw = unsafe {
                let any: &AnyObject = &*obj;
                if let Some(ns) = any.downcast_ref::<NSString>() {
                    ns.to_string()
                } else {
                    "null".into()
                }
            };
            let _ = sender.send(Ok(raw));
        });
        unsafe {
            (&*ptr).evaluateJavaScript_completionHandler(&js_str, Some(&block));
        }
    })
    .map_err(|e| format!("Could not access WKWebView: {}", e))?;

    let raw = tauri::async_runtime::spawn_blocking(move || {
        rx.recv_timeout(timeout)
            .map_err(|_| "Timed out waiting for WKWebView script evaluation".to_string())?
    })
    .await
    .map_err(|e| format!("Eval join error: {}", e))??;

    let parsed = serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
    if let Some(err) = parsed.get("__ks_eval_err").and_then(|x| x.as_str()) {
        return Err(err.to_string());
    }
    Ok(parsed)
}

/// Native macOS WKWebView PNG screenshot via `takeSnapshotWithConfiguration:completionHandler:`.
#[cfg(target_os = "macos")]
pub async fn macos_capture_png(wv: &Webview, timeout: Duration) -> Result<String, String> {
    use block2::RcBlock;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSBitmapImageRepPropertyKey, NSImage};
    use objc2_foundation::{NSDictionary, NSError};
    use objc2_web_kit::WKWebView;
    use std::sync::Mutex;

    let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<u8>, String>>();
    let tx_cell = Arc::new(Mutex::new(Some(tx)));

    wv.with_webview(move |platform_wv| {
        let ptr = platform_wv.inner() as *const WKWebView;
        if ptr.is_null() {
            if let Some(s) = tx_cell.lock().ok().and_then(|mut g| g.take()) {
                let _ = s.send(Err("WKWebView handle is not ready".into()));
            }
            return;
        }
        let cell_cb = tx_cell.clone();
        let block = RcBlock::new(move |img: *mut NSImage, err: *mut NSError| {
            let Some(sender) = cell_cb.lock().ok().and_then(|mut g| g.take()) else {
                return;
            };
            if !err.is_null() {
                let msg = unsafe { (&*err).localizedDescription().to_string() };
                let _ = sender.send(Err(format!("Snapshot failed: {}", msg)));
                return;
            }
            if img.is_null() {
                let _ = sender.send(Err("WKWebView returned an empty snapshot".into()));
                return;
            }
            let png_res: Result<Vec<u8>, String> = (|| unsafe {
                let ns_img: &NSImage = &*img;
                let tiff = ns_img.TIFFRepresentation().ok_or_else(|| "Could not read snapshot TIFF data".to_string())?;
                let rep = NSBitmapImageRep::imageRepWithData(&tiff).ok_or_else(|| "Could not build bitmap rep".to_string())?;
                let props: objc2::rc::Retained<NSDictionary<NSBitmapImageRepPropertyKey, AnyObject>> = NSDictionary::new();
                let png = rep
                    .representationUsingType_properties(NSBitmapImageFileType::PNG, &props)
                    .ok_or_else(|| "Could not encode snapshot PNG".to_string())?;
                Ok(png.to_vec())
            })();
            let _ = sender.send(png_res);
        });
        unsafe {
            (&*ptr).takeSnapshotWithConfiguration_completionHandler(None, &block);
        }
    })
    .map_err(|e| format!("Could not access WKWebView: {}", e))?;

    let bytes = tauri::async_runtime::spawn_blocking(move || {
        rx.recv_timeout(timeout)
            .map_err(|_| "Timed out waiting for WKWebView snapshot".to_string())?
    })
    .await
    .map_err(|e| format!("Snapshot join error: {}", e))??;

    Ok(base64::engine::general_purpose::STANDARD.encode(&bytes))
}

/// Lightweight telemetry hook injected into macOS/Linux child pages (read-only, zero Tauri IPC).
#[cfg(not(windows))]
pub const NON_WIN_TELEMETRY_HOOK: &str = r#"(function(){
  if (window.__ksMonInstalled) return;
  window.__ksMonInstalled = true;
  window.__ksConsole = [];
  window.__ksNetwork = [];
  var maxC = 200, maxN = 200;
  function pushC(level, args, src) {
    try {
      var text = Array.prototype.map.call(args, function(a){
        if (typeof a === 'string') return a;
        try { return JSON.stringify(a); } catch(_) { return String(a); }
      }).join(' ');
      window.__ksConsole.push({ ts: Date.now(), level: level, text: text, source: src || 'console' });
      if (window.__ksConsole.length > maxC) window.__ksConsole.shift();
    } catch(_) {}
  }
  ['log','info','warn','error','debug'].forEach(function(k){
    var orig = console[k];
    if (typeof orig === 'function') {
      console[k] = function(){ pushC(k, arguments, 'console'); return orig.apply(console, arguments); };
    }
  });
  window.addEventListener('error', function(e){
    pushC('exception', [e.message || 'Uncaught error'], 'exception');
  });
  window.addEventListener('unhandledrejection', function(e){
    pushC('exception', [String(e.reason || 'Unhandled rejection')], 'exception');
  });
  if (typeof window.fetch === 'function') {
    var origFetch = window.fetch;
    window.fetch = function(input, init) {
      var ts = Date.now();
      var url = typeof input === 'string' ? input : (input && input.url) || '';
      var method = (init && init.method) || (input && input.method) || 'GET';
      var rec = { id: 'f_' + ts + '_' + Math.random().toString(36).slice(2,6), ts: ts, method: String(method).toUpperCase(), url: url, resource_type: 'Fetch', status: 0, status_text: '', mime_type: '', failed: false, error_text: '', finished: false, duration_ms: 0 };
      window.__ksNetwork.push(rec);
      if (window.__ksNetwork.length > maxN) window.__ksNetwork.shift();
      return origFetch.apply(this, arguments).then(function(res){
        rec.status = res.status || 0;
        rec.status_text = res.statusText || '';
        rec.mime_type = (res.headers && res.headers.get('content-type')) || '';
        rec.failed = rec.status >= 400;
        rec.finished = true;
        rec.duration_ms = Date.now() - ts;
        return res;
      }, function(err){
        rec.failed = true;
        rec.error_text = String(err && err.message ? err.message : err);
        rec.finished = true;
        rec.duration_ms = Date.now() - ts;
        throw err;
      });
    };
  }
})();"#;

/// Execute a Chrome DevTools Protocol method asynchronously on a child browser WebView2.
pub async fn cdp_call(wv: &Webview, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
    #[cfg(windows)]
    {
        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        let method_s = method.to_string();
        let params_s = params.to_string();
        wv.with_webview(move |platform_wv| {
            let controller = platform_wv.controller();
            let core = match unsafe { controller.CoreWebView2() } {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(Err(format!("WebView2 not ready: {}", e)));
                    return;
                }
            };
            let pw_m = webview2_com::CoTaskMemPWSTR::from(method_s.as_str());
            let pw_p = webview2_com::CoTaskMemPWSTR::from(params_s.as_str());
            let tx_cb = tx.clone();
            let handler = webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, res| {
                match hr {
                    Ok(()) => {
                        let _ = tx_cb.send(Ok(res));
                    }
                    Err(e) => {
                        let _ = tx_cb.send(Err(format!("CDP error: {}", e)));
                    }
                }
                Ok(())
            }));
            if let Err(e) = unsafe { core.CallDevToolsProtocolMethod(*pw_m.as_ref().as_pcwstr(), *pw_p.as_ref().as_pcwstr(), &handler) } {
                let _ = tx.send(Err(format!("CallDevToolsProtocolMethod({}) failed: {}", method_s, e)));
            }
        })
        .map_err(|e| format!("Could not access browser webview: {}", e))?;

        let raw = tauri::async_runtime::spawn_blocking(move || {
            rx.recv_timeout(timeout)
                .map_err(|_| format!("Timed out waiting for CDP method"))?
        })
        .await
        .map_err(|e| format!("CDP join error: {}", e))??;

        let parsed = serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
        Ok(parsed)
    }
    #[cfg(not(windows))]
    {
        let _ = (wv, method, params, timeout);
        Err("CDP automation requires the Windows WebView2 shell.".into())
    }
}

/// Map a key name (e.g. `"Enter"`, `"Escape"`, `"Tab"`, `"ArrowDown"`, `"a"`) to `(key, code, vk, text)`.
fn key_descriptor(raw: &str) -> (String, String, i32, Option<String>) {
    match raw {
        "Enter" | "Return" => ("Enter".into(), "Enter".into(), 13, Some("\r".into())),
        "Tab" => ("Tab".into(), "Tab".into(), 9, None),
        "Escape" | "Esc" => ("Escape".into(), "Escape".into(), 27, None),
        "Backspace" => ("Backspace".into(), "Backspace".into(), 8, None),
        "Delete" | "Del" => ("Delete".into(), "Delete".into(), 46, None),
        "Space" | " " => (" ".into(), "Space".into(), 32, Some(" ".into())),
        "ArrowUp" | "Up" => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
        "ArrowDown" | "Down" => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
        "ArrowLeft" | "Left" => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
        "ArrowRight" | "Right" => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
        "Home" => ("Home".into(), "Home".into(), 36, None),
        "End" => ("End".into(), "End".into(), 35, None),
        "PageUp" => ("PageUp".into(), "PageUp".into(), 33, None),
        "PageDown" => ("PageDown".into(), "PageDown".into(), 34, None),
        "Insert" => ("Insert".into(), "Insert".into(), 45, None),
        k if k.starts_with('F') && k[1..].parse::<i32>().map(|n| (1..=12).contains(&n)).unwrap_or(false) => {
            let n: i32 = k[1..].parse().unwrap();
            (k.into(), k.into(), 111 + n, None)
        }
        single if single.chars().count() == 1 => {
            let ch = single.chars().next().unwrap();
            let up = ch.to_ascii_uppercase();
            let (code, vk) = if ch.is_ascii_alphabetic() {
                (format!("Key{}", up), up as i32)
            } else if ch.is_ascii_digit() {
                (format!("Digit{}", ch), ch as i32)
            } else {
                (String::new(), ch as i32)
            };
            (single.into(), code, vk, Some(single.into()))
        }
        other => (other.into(), other.into(), 0, None),
    }
}

/// Dispatch a keyboard shortcut or key press (`"Enter"`, `"Control+a"`, `"Shift+Tab"`).
pub async fn dispatch_key_chord(wv: &Webview, chord: &str) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let (key, code, _, _) = key_descriptor(chord.split('+').last().unwrap_or(chord).trim());
        let lower = chord.to_lowercase();
        let ctrl = lower.contains("ctrl+") || lower.contains("control+");
        let meta = lower.contains("meta+") || lower.contains("cmd+") || lower.contains("command+");
        let alt = lower.contains("alt+") || lower.contains("option+");
        let shift = lower.contains("shift+");
        let js = format!(
            "(function(){{ var el = document.activeElement || document.body; var init = {{ key: {}, code: {}, bubbles: true, cancelable: true, ctrlKey: {}, metaKey: {}, altKey: {}, shiftKey: {} }}; el.dispatchEvent(new KeyboardEvent('keydown', init)); if ({} === 'Enter' && el && el.form && el.tagName === 'INPUT') el.form.requestSubmit ? el.form.requestSubmit() : el.form.submit(); el.dispatchEvent(new KeyboardEvent('keyup', init)); }})()",
            serde_json::to_string(&key).unwrap_or_else(|_| "\"\"".into()),
            serde_json::to_string(&code).unwrap_or_else(|_| "\"\"".into()),
            ctrl,
            meta,
            alt,
            shift,
            serde_json::to_string(&key).unwrap_or_else(|_| "\"\"".into()),
        );
        return wv.eval(&js).map_err(|e| e.to_string());
    }
    #[cfg(windows)]
    {
        let mut modifiers = 0i32;
        let mut key_part = chord.trim();
        if chord.contains('+') && chord != "+" {
            let parts: Vec<&str> = chord.split('+').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
            if let Some((last, mods)) = parts.split_last() {
                key_part = last;
                for m in mods {
                    match m.to_lowercase().as_str() {
                        "alt" | "option" => modifiers |= 1,
                        "ctrl" | "control" => modifiers |= 2,
                        "meta" | "cmd" | "command" | "super" => modifiers |= 4,
                        "shift" => modifiers |= 8,
                        _ => {}
                    }
                }
            }
        }
        let (key, code, vk, text) = key_descriptor(key_part);
        let mut down = json!({
            "type": if text.is_some() && (modifiers & 6) == 0 { "keyDown" } else { "rawKeyDown" },
            "key": key,
            "code": code,
            "windowsVirtualKeyCode": vk,
            "nativeVirtualKeyCode": vk,
            "modifiers": modifiers,
        });
        if let Some(t) = text.as_ref().filter(|_| (modifiers & 6) == 0) {
            down["text"] = Value::String(t.clone());
            down["unmodifiedText"] = Value::String(t.clone());
        }
        cdp_call(wv, "Input.dispatchKeyEvent", down, Duration::from_secs(4)).await?;
        let up = json!({
            "type": "keyUp",
            "key": key,
            "code": code,
            "windowsVirtualKeyCode": vk,
            "nativeVirtualKeyCode": vk,
            "modifiers": modifiers,
        });
        cdp_call(wv, "Input.dispatchKeyEvent", up, Duration::from_secs(4)).await?;
        Ok(())
    }
}

/// Dispatch mouse click/hover/wheel events (CDP on Windows WebView2, DOM events on macOS/Linux).
pub async fn dispatch_mouse(
    wv: &Webview,
    kind: &str,
    x: f64,
    y: f64,
    button: &str,
    click_count: i64,
    delta_x: f64,
    delta_y: f64,
) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let btn_num = match button {
            "right" => 2,
            "middle" => 1,
            _ => 0,
        };
        let js = match kind {
            "hover" => format!(
                "(function(){{ var el = document.elementFromPoint({x}, {y}); if (!el) return; el.dispatchEvent(new MouseEvent('mousemove', {{ clientX: {x}, clientY: {y}, bubbles: true }})); el.dispatchEvent(new MouseEvent('mouseover', {{ clientX: {x}, clientY: {y}, bubbles: true }})); }})()"
            ),
            "scroll" => format!(
                "(function(){{ var el = document.elementFromPoint({x}, {y}); if (el) el.dispatchEvent(new WheelEvent('wheel', {{ clientX: {x}, clientY: {y}, deltaX: {dx}, deltaY: {dy}, bubbles: true, cancelable: true }})); window.scrollBy({dx}, {dy}); }})()",
                x = x,
                y = y,
                dx = delta_x,
                dy = delta_y
            ),
            "click" => format!(
                "(function(){{ var el = document.elementFromPoint({x}, {y}); if (!el) return; if (typeof el.focus === 'function') el.focus(); var opts = {{ clientX: {x}, clientY: {y}, button: {btn}, detail: {cnt}, bubbles: true, cancelable: true }}; el.dispatchEvent(new PointerEvent('pointerdown', opts)); el.dispatchEvent(new MouseEvent('mousedown', opts)); el.dispatchEvent(new PointerEvent('pointerup', opts)); el.dispatchEvent(new MouseEvent('mouseup', opts)); if ({btn} === 0) {{ if (typeof el.click === 'function') el.click(); else el.dispatchEvent(new MouseEvent('click', opts)); if ({cnt} >= 2) el.dispatchEvent(new MouseEvent('dblclick', opts)); }} else if ({btn} === 2) {{ el.dispatchEvent(new MouseEvent('contextmenu', opts)); }} }})()",
                x = x,
                y = y,
                btn = btn_num,
                cnt = click_count.clamp(1, 3)
            ),
            other => return Err(format!("Unsupported mouse action: {}", other)),
        };
        return wv.eval(&js).map_err(|e| e.to_string());
    }
    #[cfg(windows)]
    {
        let t = Duration::from_secs(4);
        match kind {
            "hover" => {
                cdp_call(wv, "Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }), t).await?;
            }
            "scroll" => {
                cdp_call(
                    wv,
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": delta_x, "deltaY": delta_y }),
                    t,
                )
                .await?;
            }
            "click" => {
                let btn = match button {
                    "right" => "right",
                    "middle" => "middle",
                    _ => "left",
                };
                let btn_mask = match btn {
                    "right" => 2,
                    "middle" => 4,
                    _ => 1,
                };
                cdp_call(wv, "Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }), t).await?;
                let count = click_count.clamp(1, 3);
                for i in 1..=count {
                    cdp_call(
                        wv,
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mousePressed", "x": x, "y": y, "button": btn, "buttons": btn_mask, "clickCount": i }),
                        t,
                    )
                    .await?;
                    cdp_call(
                        wv,
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseReleased", "x": x, "y": y, "button": btn, "buttons": 0, "clickCount": i }),
                        t,
                    )
                    .await?;
                }
            }
            other => return Err(format!("Unsupported mouse action: {}", other)),
        }
        Ok(())
    }
}

/// Dispatch text input (CDP on Windows WebView2, native input value/execCommand on macOS/Linux).
pub async fn dispatch_type(wv: &Webview, text: &str, clear: bool, submit: bool) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let txt_json = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
        let js = format!(
            "(function(){{ var el = document.activeElement; if (!el) return; if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') {{ var proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; var desc = Object.getOwnPropertyDescriptor(proto, 'value'); var next = ({clear} ? '' : (el.value || '')) + {txt}; if (desc && desc.set) desc.set.call(el, next); else el.value = next; el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); }} else if (el.isContentEditable) {{ if ({clear}) el.textContent = ''; document.execCommand('insertText', false, {txt}); }} }})()",
            clear = clear,
            txt = txt_json
        );
        wv.eval(&js).map_err(|e| e.to_string())?;
        if submit {
            dispatch_key_chord(wv, "Enter").await?;
        }
        return Ok(());
    }
    #[cfg(windows)]
    {
        if clear {
            dispatch_key_chord(wv, "Control+a").await?;
            dispatch_key_chord(wv, "Backspace").await?;
        }
        if !text.is_empty() {
            cdp_call(wv, "Input.insertText", json!({ "text": text }), Duration::from_secs(5)).await?;
        }
        if submit {
            dispatch_key_chord(wv, "Enter").await?;
        }
        Ok(())
    }
}

/// Attach real local files to `<input type="file">` via CDP `DOM.setFileInputFiles`.
pub async fn upload_files(wv: &Webview, selector: &str, files: &[String]) -> Result<Value, String> {
    if files.is_empty() {
        return Err("At least one file path is required".into());
    }
    for f in files {
        if !std::path::Path::new(f).is_file() {
            return Err(format!("File not found: {}", f));
        }
    }
    let t = Duration::from_secs(6);
    let _ = cdp_call(wv, "DOM.enable", json!({}), t).await;
    let doc = cdp_call(wv, "DOM.getDocument", json!({ "depth": 1, "pierce": true }), t).await?;
    let root_id = doc.pointer("/root/nodeId").and_then(|x| x.as_i64()).ok_or("Could not get document root")?;
    let q = cdp_call(wv, "DOM.querySelector", json!({ "nodeId": root_id, "selector": selector }), t).await?;
    let node_id = q.get("nodeId").and_then(|x| x.as_i64()).filter(|&n| n > 0).ok_or_else(|| format!("No element matched selector `{}`", selector))?;
    cdp_call(wv, "DOM.setFileInputFiles", json!({ "nodeId": node_id, "files": files }), t).await?;
    Ok(json!({ "ok": true, "selector": selector, "files": files }))
}
