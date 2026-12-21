//! Native full-desktop Computer Use engine for Keystone.
//!
//! Gives every agent (Claude Code, Codex, Gemini CLI, Copilot CLI, and OpenRouter) fast,
//! DPI-accurate, multi-monitor desktop perception and control:
//! - Native Win32 GDI screen / monitor / window / region capture with optional coordinate grid,
//!   cursor crosshair, and Windows UI Automation Set-of-Marks numbered element overlays.
//! - Native Win32 `SendInput` mouse (move, click, double/triple/right/middle click, smooth drag,
//!   vertical & horizontal scroll) with automatic image-to-screen coordinate mapping.
//! - Unicode-safe typing (`KEYEVENTF_UNICODE` + optional clipboard paste) and full keyboard chords.
//! - Native Windows UI Automation accessibility inspection & semantic element clicking.
//! - Top-level window enumeration & control (focus, minimize, maximize, restore, move/resize, close).
//! - System clipboard read/write, app launching, smart wait-and-capture, and live emergency pause.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::files::encode_base64;
use crate::util::{command, new_id, now_ms, truncate};
use crate::Engine;

const MAX_HISTORY: usize = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShotTransform {
    pub origin_x: i32,
    pub origin_y: i32,
    pub screen_width: i32,
    pub screen_height: i32,
    pub image_width: u32,
    pub image_height: u32,
    pub scale_x: f64,
    pub scale_y: f64,
    pub captured_at: i64,
    pub shot_file: String,
    pub shot_url: String,
}

impl ShotTransform {
    /// Convert image pixel coordinates from the last screenshot back to physical virtual-screen coordinates.
    pub fn image_to_screen(&self, x: f64, y: f64) -> (i32, i32) {
        let sx = self.origin_x as f64 + x * self.scale_x;
        let sy = self.origin_y as f64 + y * self.scale_y;
        (sx.round() as i32, sy.round() as i32)
    }

    /// Convert physical virtual-screen coordinates into image pixel coordinates.
    pub fn screen_to_image(&self, sx: i32, sy: i32) -> (i32, i32) {
        let ix = ((sx - self.origin_x) as f64 / self.scale_x.max(0.001)).round() as i32;
        let iy = ((sy - self.origin_y) as f64 / self.scale_y.max(0.001)).round() as i32;
        (ix, iy)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiElement {
    pub id: usize,
    pub name: String,
    pub control_type: String,
    #[serde(default)]
    pub automation_id: String,
    #[serde(default)]
    pub value: String,
    pub enabled: bool,
    pub screen_x: i32,
    pub screen_y: i32,
    pub screen_w: i32,
    pub screen_h: i32,
    /// Center coordinates in the latest screenshot's image space (or screen space if no shot yet).
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionLog {
    pub id: String,
    pub ts: i64,
    pub action: String,
    pub summary: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub shot_url: String,
}

const MAX_MUTATING_ACTIONS_PER_MIN: usize = 30;
const MAX_STORED_SHOTS: usize = 40;

#[derive(Default)]
pub struct ComputerHub {
    paused: AtomicBool,
    kill_switch_started: AtomicBool,
    last_shot: Mutex<Option<ShotTransform>>,
    last_elements: Mutex<Vec<UiElement>>,
    /// The agent's own independent cursor position in physical screen coordinates.
    agent_cursor: Mutex<Option<(i32, i32)>>,
    history: Mutex<VecDeque<ActionLog>>,
    action_times: Mutex<VecDeque<std::time::Instant>>,
}

impl ComputerHub {
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, paused: bool) -> bool {
        self.paused.store(paused, Ordering::SeqCst);
        if paused {
            #[cfg(windows)]
            win::overlay_hide();
        }
        paused
    }

    fn check_rate_limit(&self) -> Result<(), String> {
        let mut q = self.action_times.lock().unwrap_or_else(|p| p.into_inner());
        let now = std::time::Instant::now();
        while let Some(&front) = q.front() {
            if now.duration_since(front) > Duration::from_secs(60) {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.len() >= MAX_MUTATING_ACTIONS_PER_MIN {
            return Err(format!(
                "Computer Use rate limit reached ({} mutating actions/min). Wait a few seconds before continuing.",
                MAX_MUTATING_ACTIONS_PER_MIN
            ));
        }
        q.push_back(now);
        Ok(())
    }

    /// Start the OS-level Emergency Stop hotkey watcher (`Ctrl+Alt+Esc`) once per process on Windows.
    #[cfg(windows)]
    pub fn ensure_kill_switch_watcher(eng: &std::sync::Arc<Engine>) {
        if eng.computer.kill_switch_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = std::sync::Arc::downgrade(eng);
        std::thread::spawn(move || {
            #[link(name = "user32")]
            extern "system" {
                fn GetAsyncKeyState(v_key: i32) -> i16;
            }
            const VK_CONTROL: i32 = 0x11;
            const VK_MENU: i32 = 0x12; // Alt
            const VK_ESCAPE: i32 = 0x1B;
            loop {
                std::thread::sleep(Duration::from_millis(80));
                let Some(e) = weak.upgrade() else { break };
                let pressed = unsafe {
                    (GetAsyncKeyState(VK_CONTROL) as u16 & 0x8000) != 0
                        && (GetAsyncKeyState(VK_MENU) as u16 & 0x8000) != 0
                        && (GetAsyncKeyState(VK_ESCAPE) as u16 & 0x8000) != 0
                };
                if pressed && !e.computer.is_paused() {
                    e.computer.set_paused(true);
                    e.computer.record(
                        "kill_switch",
                        "Global Ctrl+Alt+Esc Emergency Stop triggered".into(),
                        true,
                        String::new(),
                        String::new(),
                    );
                }
            }
        });
    }

    #[cfg(not(windows))]
    pub fn ensure_kill_switch_watcher(_eng: &std::sync::Arc<Engine>) {}

    pub fn agent_cursor(&self) -> Option<(i32, i32)> {
        *self.agent_cursor.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn set_agent_cursor(&self, x: i32, y: i32) {
        *self.agent_cursor.lock().unwrap_or_else(|p| p.into_inner()) = Some((x, y));
    }

    pub fn last_shot(&self) -> Option<ShotTransform> {
        self.last_shot.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn set_last_shot(&self, shot: ShotTransform) {
        *self.last_shot.lock().unwrap_or_else(|p| p.into_inner()) = Some(shot);
    }

    pub fn last_elements(&self) -> Vec<UiElement> {
        self.last_elements.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn set_last_elements(&self, els: Vec<UiElement>) {
        *self.last_elements.lock().unwrap_or_else(|p| p.into_inner()) = els;
    }

    fn record(&self, action: &str, summary: String, ok: bool, error: String, shot_url: String) {
        let mut h = self.history.lock().unwrap_or_else(|p| p.into_inner());
        h.push_front(ActionLog {
            id: new_id("cu"),
            ts: now_ms(),
            action: action.to_string(),
            summary: truncate(&summary, 220),
            ok,
            error: truncate(&error, 260),
            shot_url,
        });
        while h.len() > MAX_HISTORY {
            h.pop_back();
        }
    }

    pub fn status(&self, eng: &Engine) -> Value {
        let enabled = is_enabled(eng);
        let paused = self.is_paused();
        let cursor_overlay = cursor_overlay_enabled(eng);
        let cursor_mode = cursor_mode(eng);
        let agent_cursor = self.agent_cursor();
        let last_shot = self.last_shot();
        let history: Vec<ActionLog> = self.history.lock().unwrap_or_else(|p| p.into_inner()).iter().cloned().collect();
        let monitors = list_monitors();
        json!({
            "supported": cfg!(windows) || cfg!(target_os = "macos"),
            "platform": std::env::consts::OS,
            "enabled": enabled,
            "paused": paused,
            "cursor_overlay": cursor_overlay,
            "cursor_mode": cursor_mode,
            "agent_cursor": agent_cursor.map(|(x, y)| json!({ "screen_x": x, "screen_y": y })),
            "monitors": monitors,
            "last_shot": last_shot,
            "history": history,
        })
    }
}

pub fn is_enabled(eng: &Engine) -> bool {
    eng.setting_bool("guard.computer_use", true) && eng.setting_bool("computer.enabled", true)
}

pub fn cursor_overlay_enabled(eng: &Engine) -> bool {
    eng.setting_bool("computer.cursor_overlay", true)
}

/// Cursor input isolation mode:
/// - `"independent"` (default): agent has its own separate bright orange cursor; glides, scrolls,
///   UIA element invocations, and native Win32 clicks never touch the user's real mouse, and only
///   stubborn Chromium/DirectX clicks perform an atomic `<20ms` click-and-restore-your-mouse fallback.
/// - `"strict"`: strictly hands-off — NEVER moves the user's real mouse (`SetCursorPos`/`SendInput`
///   mouse events are completely bypassed; uses pure UIA patterns + `PostMessageW`).
/// - `"shared"`: classic OS cursor control (`SendInput` glides the hardware cursor directly).
pub fn cursor_mode(eng: &Engine) -> &'static str {
    let val = eng.store.get_setting("computer.cursor_mode").unwrap_or_default();
    match val.trim().to_ascii_lowercase().as_str() {
        "strict" => "strict",
        "shared" => "shared",
        _ => "independent",
    }
}

pub fn hide_cursor_overlay() {
    #[cfg(windows)]
    win::overlay_hide();
}

pub fn shots_dir(data_dir: &Path) -> PathBuf {
    let d = data_dir.join("computer-shots");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn read_shot_file(data_dir: &Path, raw_name: &str) -> Result<(Vec<u8>, &'static str), String> {
    if raw_name.is_empty() || raw_name.contains('/') || raw_name.contains('\\') || raw_name.contains("..") {
        return Err("Invalid screenshot name".into());
    }
    let path = shots_dir(data_dir).join(raw_name);
    if !path.is_file() {
        return Err("Screenshot not found".into());
    }
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    Ok((bytes, "image/png"))
}

/// True if a window title or process belongs to a protected high-security surface that Computer Use
/// must NEVER screenshot, inspect, focus, type into, or click (password managers, credential vaults,
/// terminals, UAC/admin tools, banking/MFA dialogs, and Keystone's own approval window).
pub fn is_protected_window(title: &str, process: &str) -> bool {
    let t = title.trim().to_ascii_lowercase();
    let p = process.trim().to_ascii_lowercase();
    let proc_stem = p.strip_suffix(".exe").unwrap_or(&p);

    if matches!(
        proc_stem,
        "1password"
            | "bitwarden"
            | "keepass"
            | "keepassxc"
            | "dashlane"
            | "lastpass"
            | "protonpass"
            | "keychain access"
            | "credentialuibroker"
            | "consent"
            | "regedit"
            | "taskmgr"
            | "mmc"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "windowsterminal"
            | "wt"
            | "conhost"
            | "terminal"
            | "iterm2"
            | "keystone-desktop"
    ) {
        return true;
    }
    if t == "keystone" || t.starts_with("keystone —") || t.starts_with("keystone -") {
        return true;
    }
    for kw in [
        "1password",
        "bitwarden",
        "keepass",
        "dashlane",
        "lastpass",
        "proton pass",
        "keychain access",
        "credential manager",
        "user account control",
        "windows security",
        "registry editor",
        "task manager",
        "command prompt",
        "windows powershell",
        "administrator:",
        "two-factor",
        "2fa verification",
        "authenticator",
    ] {
        if t.contains(kw) {
            return true;
        }
    }
    false
}

/// True for dangerous OS-level hotkeys that can bypass shell guardrails or terminate user sessions.
pub fn is_blocked_key_chord(raw: &str) -> bool {
    let norm = raw
        .trim()
        .to_ascii_lowercase()
        .replace("control", "ctrl")
        .replace("command", "win")
        .replace("meta", "win")
        .replace("super", "win")
        .replace(' ', "");
    matches!(
        norm.as_str(),
        "win+r"
            | "r+win"
            | "win+x"
            | "ctrl+alt+del"
            | "ctrl+alt+delete"
            | "ctrl+shift+esc"
            | "ctrl+shift+escape"
            | "alt+f4"
            | "win+l"
            | "win+space"
    )
}

fn check_foreground_window_safe() -> Result<(), String> {
    #[cfg(windows)]
    {
        if let Some(w) = win::list_windows().into_iter().find(|w| w.focused) {
            if is_protected_window(&w.title, &w.process) {
                return Err(format!(
                    "Blocked by Keystone Computer Use security guard: foreground window '{}' ({}) is a protected sensitive window (password manager, terminal, admin prompt, or Keystone UI).",
                    w.title, w.process
                ));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(w) = macos::list_windows().into_iter().find(|w| w.focused) {
            if is_protected_window(&w.title, &w.process) {
                return Err(format!(
                    "Blocked by Keystone Computer Use security guard: foreground window '{}' ({}) is a protected sensitive window.",
                    w.title, w.process
                ));
            }
        }
    }
    Ok(())
}

fn prune_old_shots(data_dir: &Path) {
    let dir = shots_dir(data_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mut files: Vec<_> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".png"))
        .collect();
    if files.len() > MAX_STORED_SHOTS {
        files.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
        for old in files.iter().take(files.len() - MAX_STORED_SHOTS) {
            let _ = std::fs::remove_file(old.path());
        }
    }
}

/// Forward a computer-use command to the live Keystone HTTP server when running inside `keystone mcp`
/// or `keystone desktop`, so pause state, coordinate transforms, and UI history stay shared.
pub fn call_remote(data_dir: &Path, action: &str, params: Value) -> Result<Value, String> {
    let base = crate::browser::discover_api_url(data_dir);
    if !base.is_empty() {
        let url = format!("{}/api/computer/action", base.trim_end_matches('/'));
        let tok = crate::security::read_agent_token(data_dir);
        let mut req = ureq::post(&url)
            .timeout(Duration::from_secs(35))
            .set("Content-Type", "application/json");
        if !tok.is_empty() {
            req = req.set("Authorization", &format!("Bearer {}", tok));
        }
        let resp = req.send_json(json!({ "action": action, "params": params }));
        match resp {
            Ok(r) => return r.into_json::<Value>().map_err(|e| format!("Invalid JSON from Keystone engine: {}", e)),
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                if let Ok(v) = serde_json::from_str::<Value>(&body) {
                    if let Some(err) = v.get("error").and_then(|x| x.as_str()) {
                        return Err(err.to_string());
                    }
                }
                return Err(format!("Computer Use failed (HTTP {}): {}", code, truncate(body.trim(), 240)));
            }
            Err(ureq::Error::Transport(_)) => {
                // Only fall back when Keystone server is genuinely not running; never bypass pause!
            }
        }
    }
    let eng = Engine::open()?;
    dispatch(&eng, action, &params, true)
}

fn ensure_not_paused(eng: &Engine) -> Result<(), String> {
    if !is_enabled(eng) {
        return Err("Computer Use is disabled in Settings -> Guardrails & skills.".into());
    }
    if eng.computer.is_paused() {
        return Err("Computer Use is currently paused (Emergency Stop active — press Resume in Keystone to continue).".into());
    }
    Ok(())
}

fn ensure_can_mutate(eng: &Engine) -> Result<(), String> {
    ensure_not_paused(eng)?;
    eng.computer.check_rate_limit()?;
    check_foreground_window_safe()?;
    Ok(())
}

fn str_arg<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

fn f64_arg(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64())
}

fn i64_arg(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| x.as_i64())
}

fn bool_arg(v: &Value, k: &str, default: bool) -> bool {
    v.get(k).and_then(|x| x.as_bool()).unwrap_or(default)
}

/// Unified entry point for all Computer Use actions (called by HTTP API, MCP server, OpenRouter loop, and CLI).
pub fn dispatch(eng: &Engine, action: &str, params: &Value, include_base64: bool) -> Result<Value, String> {
    if !is_enabled(eng) {
        return Err("Computer Use is disabled in Settings -> Guardrails & skills.".into());
    }
    if action != "status" {
        // Emergency Stop halts BOTH mutating and read-side spying (`screenshot`, `inspect`, `clipboard`, `windows`).
        ensure_not_paused(eng)?;
    }
    // Block targeting protected windows by title/process on screenshot, inspect, windows, and click_element.
    let target_title = str_arg(params, "window_title");
    let target_title2 = str_arg(params, "title");
    let target_proc = str_arg(params, "process");
    if (!target_title.is_empty() && is_protected_window(target_title, ""))
        || (!target_title2.is_empty() && is_protected_window(target_title2, target_proc))
        || (!target_proc.is_empty() && is_protected_window("", target_proc))
    {
        return Err("Blocked by Keystone Computer Use security guard: cannot target a protected window (password manager, terminal, admin prompt, or Keystone UI).".into());
    }
    let res = match action {
        "status" => Ok(eng.computer.status(eng)),
        "screenshot" => {
            check_foreground_window_safe()?;
            capture_screenshot(eng, params, include_base64)
        }
        "mouse" => {
            ensure_can_mutate(eng)?;
            mouse_action(eng, params)
        }
        "type" => {
            ensure_can_mutate(eng)?;
            type_action(eng, params)
        }
        "key" | "press" => {
            ensure_can_mutate(eng)?;
            key_action(eng, params)
        }
        "windows" => windows_action(eng, params),
        "inspect" => {
            check_foreground_window_safe()?;
            inspect_action(eng, params)
        }
        "click_element" => {
            ensure_can_mutate(eng)?;
            click_element_action(eng, params)
        }
        "launch" => {
            ensure_can_mutate(eng)?;
            launch_action(eng, params)
        }
        "clipboard" => clipboard_action(eng, params),
        "wait" => wait_action(eng, params, include_base64),
        "preview_cursor" => preview_cursor_action(eng, params),
        other => Err(format!("Unknown desktop action: {}", other)),
    };
    if action != "status" {
        let summary = summarize_action(action, params);
        match &res {
            Ok(v) => {
                let shot_url = v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
                eng.computer.record(action, summary, true, String::new(), shot_url);
            }
            Err(e) => {
                eng.computer.record(action, summary, false, e.clone(), String::new());
            }
        }
    }
    res
}

fn summarize_action(action: &str, p: &Value) -> String {
    match action {
        "screenshot" => {
            let wt = str_arg(p, "window_title");
            if !wt.is_empty() {
                format!("Screenshot window '{}'", wt)
            } else if bool_arg(p, "annotate", false) {
                "Annotated screenshot (UI elements)".into()
            } else {
                "Desktop screenshot".into()
            }
        }
        "mouse" => {
            let kind = str_arg(p, "action");
            let x = f64_arg(p, "x").map(|n| n.round() as i64).unwrap_or(0);
            let y = f64_arg(p, "y").map(|n| n.round() as i64).unwrap_or(0);
            format!("Mouse {} ({}, {})", if kind.is_empty() { "click" } else { kind }, x, y)
        }
        "type" => format!("Type {} chars", str_arg(p, "text").chars().count()),
        "key" | "press" => format!("Key {}", str_arg(p, "key")),
        "windows" => {
            let op = str_arg(p, "action");
            let t = str_arg(p, "title");
            if t.is_empty() { format!("Windows: {}", if op.is_empty() { "list" } else { op }) } else { format!("Window {} '{}'", op, t) }
        }
        "inspect" => {
            let wt = str_arg(p, "window_title");
            if wt.is_empty() { "Inspect active window UI".into() } else { format!("Inspect '{}'", wt) }
        }
        "click_element" => {
            let name = str_arg(p, "name");
            if let Some(id) = i64_arg(p, "element_id") {
                format!("Click element [{}]", id)
            } else {
                format!("Click element '{}'", name)
            }
        }
        "launch" => format!("Launch {}", str_arg(p, "target")),
        "clipboard" => format!("Clipboard {}", str_arg(p, "action")),
        "wait" => format!("Wait {}ms", i64_arg(p, "ms").unwrap_or(500)),
        "preview_cursor" => "Preview bright orange agent cursor".into(),
        _ => action.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Pure-Rust RGBA drawing helpers (5x7 bitmap font, boxes, grid, cursor crosshair, PNG encoder)
// ---------------------------------------------------------------------------------------------

fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((width * height) as usize);
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(|e| format!("PNG header error: {}", e))?;
        writer.write_image_data(rgba).map_err(|e| format!("PNG write error: {}", e))?;
    }
    Ok(out)
}

fn downscale_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let mut dst = vec![0u8; (dw * dh * 4) as usize];
    let sx_ratio = sw as f64 / dw as f64;
    let sy_ratio = sh as f64 / dh as f64;
    for y in 0..dh {
        let fy = (y as f64 + 0.5) * sy_ratio - 0.5;
        let y0 = (fy.floor().max(0.0) as u32).min(sh.saturating_sub(1));
        let y1 = (y0 + 1).min(sh.saturating_sub(1));
        let wy = (fy - y0 as f64).clamp(0.0, 1.0);
        for x in 0..dw {
            let fx = (x as f64 + 0.5) * sx_ratio - 0.5;
            let x0 = (fx.floor().max(0.0) as u32).min(sw.saturating_sub(1));
            let x1 = (x0 + 1).min(sw.saturating_sub(1));
            let wx = (fx - x0 as f64).clamp(0.0, 1.0);

            let i00 = ((y0 * sw + x0) * 4) as usize;
            let i10 = ((y0 * sw + x1) * 4) as usize;
            let i01 = ((y1 * sw + x0) * 4) as usize;
            let i11 = ((y1 * sw + x1) * 4) as usize;
            let di = ((y * dw + x) * 4) as usize;
            for c in 0..3 {
                let top = src[i00 + c] as f64 * (1.0 - wx) + src[i10 + c] as f64 * wx;
                let bot = src[i01 + c] as f64 * (1.0 - wx) + src[i11 + c] as f64 * wx;
                dst[di + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
            }
            dst[di + 3] = 255;
        }
    }
    dst
}

fn blend_px(buf: &mut [u8], w: u32, h: u32, x: i32, y: i32, rgba: [u8; 4]) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let idx = ((y as u32 * w + x as u32) * 4) as usize;
    let a = rgba[3] as u32;
    let inv = 255 - a;
    buf[idx] = ((rgba[0] as u32 * a + buf[idx] as u32 * inv) / 255) as u8;
    buf[idx + 1] = ((rgba[1] as u32 * a + buf[idx + 1] as u32 * inv) / 255) as u8;
    buf[idx + 2] = ((rgba[2] as u32 * a + buf[idx + 2] as u32 * inv) / 255) as u8;
    buf[idx + 3] = 255;
}

fn draw_rect_fill(buf: &mut [u8], w: u32, h: u32, x: i32, y: i32, rw: i32, rh: i32, col: [u8; 4]) {
    for yy in y..(y + rh) {
        for xx in x..(x + rw) {
            blend_px(buf, w, h, xx, yy, col);
        }
    }
}

fn draw_rect_outline(buf: &mut [u8], w: u32, h: u32, x: i32, y: i32, rw: i32, rh: i32, col: [u8; 4]) {
    for xx in x..(x + rw) {
        blend_px(buf, w, h, xx, y, col);
        blend_px(buf, w, h, xx, y + rh - 1, col);
    }
    for yy in y..(y + rh) {
        blend_px(buf, w, h, x, yy, col);
        blend_px(buf, w, h, x + rw - 1, yy, col);
    }
}

fn digit_glyph(c: char) -> [u8; 5] {
    match c {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b001, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        _ => [0, 0, 0, 0, 0],
    }
}

fn draw_badge(buf: &mut [u8], w: u32, h: u32, x: i32, y: i32, label: &str, bg: [u8; 4], fg: [u8; 4]) {
    let chars: Vec<char> = label.chars().collect();
    let bw = (chars.len() as i32) * 4 + 3;
    let bh = 9;
    let bx = x.clamp(0, (w as i32 - bw).max(0));
    let by = y.clamp(0, (h as i32 - bh).max(0));
    draw_rect_fill(buf, w, h, bx, by, bw, bh, bg);
    for (ci, ch) in chars.iter().enumerate() {
        let g = digit_glyph(*ch);
        let gx = bx + 2 + (ci as i32) * 4;
        for (ry, row) in g.iter().enumerate() {
            for rx in 0..3 {
                if (row >> (2 - rx)) & 1 == 1 {
                    blend_px(buf, w, h, gx + rx, by + 2 + ry as i32, fg);
                }
            }
        }
    }
}

fn draw_grid_overlay(buf: &mut [u8], w: u32, h: u32) {
    let line = [255, 110, 40, 85];
    let bg = [18, 20, 24, 210];
    let fg = [255, 255, 255, 255];
    let mut x = 100;
    while x < w as i32 {
        for y in 0..h as i32 {
            blend_px(buf, w, h, x, y, line);
        }
        draw_badge(buf, w, h, x + 2, 2, &x.to_string(), bg, fg);
        x += 100;
    }
    let mut y = 100;
    while y < h as i32 {
        for x in 0..w as i32 {
            blend_px(buf, w, h, x, y, line);
        }
        draw_badge(buf, w, h, 2, y + 2, &y.to_string(), bg, fg);
        y += 100;
    }
}

fn draw_cursor_crosshair(buf: &mut [u8], w: u32, h: u32, cx: i32, cy: i32) {
    if cx < 0 || cy < 0 || cx >= w as i32 || cy >= h as i32 {
        return;
    }
    let outer = [0, 0, 0, 210];
    let inner = [255, 102, 0, 255];
    for d in -9..=9 {
        blend_px(buf, w, h, cx + d, cy - 1, outer);
        blend_px(buf, w, h, cx + d, cy + 1, outer);
        blend_px(buf, w, h, cx - 1, cy + d, outer);
        blend_px(buf, w, h, cx + 1, cy + d, outer);
    }
    for d in -8..=8 {
        blend_px(buf, w, h, cx + d, cy, inner);
        blend_px(buf, w, h, cx, cy + d, inner);
    }
}

// ---------------------------------------------------------------------------------------------
// Bright orange animated agent cursor: pure-Rust SDF rasterizer + smooth Bezier glide math
// ---------------------------------------------------------------------------------------------

const CURSOR_CANVAS: usize = 128;
const CURSOR_HOT_X: f32 = 44.0;
const CURSOR_HOT_Y: f32 = 44.0;

/// Sharp, high-visibility pointer silhouette (tip at exact hotspot `(0, 0)`).
const CURSOR_POLY: [(f32, f32); 7] = [
    (0.0, 0.0),
    (0.0, 32.0),
    (8.6, 24.4),
    (14.2, 35.0),
    (19.0, 32.6),
    (13.4, 22.0),
    (24.0, 22.0),
];

#[derive(Clone, Copy, Debug)]
struct RippleFx {
    /// 0.0 ..= 1.0 animation progress
    progress: f32,
    /// Right/middle clicks tint amber-gold; left clicks are vivid bright orange
    amber: bool,
    /// Double/triple click emits a staggered second ring
    multi: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct CursorVisualParams {
    /// 0.0..=1.0 breathing phase (radians)
    phase: f32,
    /// Velocity vector in pixels/frame (for smooth orange motion wake)
    vx: f32,
    vy: f32,
    /// True while holding mouse button (drag)
    pressed: bool,
    /// Optional active click ripple
    ripple: Option<RippleFx>,
}

/// Signed distance to a closed polygon: negative inside, positive outside.
fn sdf_polygon(px: f32, py: f32, poly: &[(f32, f32)]) -> f32 {
    let n = poly.len();
    let mut min_d2 = f32::MAX;
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (ax, ay) = poly[j];
        let (bx, by) = poly[i];
        let ex = bx - ax;
        let ey = by - ay;
        let wx = px - ax;
        let wy = py - ay;
        let denom = (ex * ex + ey * ey).max(1e-6);
        let t = ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0);
        let dx = wx - ex * t;
        let dy = wy - ey * t;
        let d2 = dx * dx + dy * dy;
        if d2 < min_d2 {
            min_d2 = d2;
        }
        // Standard ray-casting parity test
        if ((ay > py) != (by > py)) && (px < (bx - ax) * (py - ay) / (by - ay) + ax) {
            inside = !inside;
        }
        j = i;
    }
    let d = min_d2.sqrt();
    if inside { -d } else { d }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn over_straight(dst: &mut [f32; 4], r: f32, g: f32, b: f32, a: f32) {
    if a <= 0.0005 {
        return;
    }
    let out_a = a + dst[3] * (1.0 - a);
    if out_a <= 0.0005 {
        return;
    }
    dst[0] = (r * a + dst[0] * dst[3] * (1.0 - a)) / out_a;
    dst[1] = (g * a + dst[1] * dst[3] * (1.0 - a)) / out_a;
    dst[2] = (b * a + dst[2] * dst[3] * (1.0 - a)) / out_a;
    dst[3] = out_a;
}

/// Render a crisp 128x128 bright-orange agent cursor frame into premultiplied BGRA (for Win32
/// `UpdateLayeredWindow`) or straight RGBA when `bgra_premul == false` (for PNG inspection/tests).
fn render_agent_cursor(out: &mut [u8], fx: CursorVisualParams, bgra_premul: bool) {
    let speed = (fx.vx * fx.vx + fx.vy * fx.vy).sqrt();
    let (dir_x, dir_y) = if speed > 0.25 {
        (-fx.vx / speed, -fx.vy / speed)
    } else {
        (0.0, 0.0)
    };
    let wake_len = (speed * 2.2).clamp(0.0, 34.0);
    let breathe = 0.5 + 0.5 * fx.phase.sin();
    let glow_boost = if fx.pressed { 0.28 } else { 0.0 } + (speed * 0.014).min(0.22);

    for py_i in 0..CURSOR_CANVAS {
        let ly = py_i as f32 + 0.5 - CURSOR_HOT_Y;
        for px_i in 0..CURSOR_CANVAS {
            let lx = px_i as f32 + 0.5 - CURSOR_HOT_X;
            let mut c = [0.0f32; 4];

            // 1) Radiant bright-orange beacon halo around pointer & hotspot
            let tip_dist = (lx * lx + ly * ly).sqrt();
            let halo_cx = lx - 6.0;
            let halo_cy = ly - 11.0;
            let halo_dist = (halo_cx * halo_cx + halo_cy * halo_cy).sqrt();
            if halo_dist < 38.0 {
                let fall = (1.0 - halo_dist / 38.0).powf(2.2);
                let halo_a = fall * (0.28 + 0.08 * breathe + glow_boost).clamp(0.0, 0.58);
                over_straight(&mut c, 255.0, 108.0, 0.0, halo_a);
            }
            if tip_dist < 16.0 {
                let tip_a = (1.0 - tip_dist / 16.0).powf(1.8) * (0.34 + 0.14 * breathe);
                over_straight(&mut c, 255.0, 136.0, 20.0, tip_a);
            }

            // 2) Smooth bright-orange motion comet tail while gliding between points
            if wake_len > 2.0 {
                let proj = lx * dir_x + ly * dir_y;
                if proj > 0.0 && proj < wake_len {
                    let perp = (lx - dir_x * proj).hypot(ly - dir_y * proj);
                    let frac = 1.0 - proj / wake_len;
                    let width = 3.0 + 7.5 * frac;
                    if perp < width {
                        let wa = frac * frac * (1.0 - perp / width).powf(1.6) * 0.55;
                        over_straight(&mut c, 255.0, 122.0, 12.0, wa);
                    }
                }
            }

            // 3) Drag/pressed tight bright-orange orbit ring at the tip
            if fx.pressed {
                let ring_d = (tip_dist - (12.5 + 1.5 * breathe)).abs();
                if ring_d < 3.2 {
                    let ra = (1.0 - smoothstep(0.9, 3.2, ring_d)) * 0.92;
                    over_straight(&mut c, 255.0, 118.0, 0.0, ra);
                }
            }

            // 4) Animated expanding click ripple shockwave
            if let Some(rip) = fx.ripple {
                let draw_ring = |c: &mut [f32; 4], p: f32, amber: bool| {
                    if p <= 0.0 || p >= 1.0 {
                        return;
                    }
                    let eased = 1.0 - (1.0 - p).powi(3);
                    let rad = 5.0 + eased * 35.0;
                    let fade = (1.0 - p).powf(1.45);
                    let rd = (tip_dist - rad).abs();
                    if rd < 3.8 {
                        let outer_a = (1.0 - smoothstep(0.8, 3.8, rd)) * fade * 0.95;
                        if amber {
                            over_straight(c, 255.0, 184.0, 18.0, outer_a);
                        } else {
                            over_straight(c, 255.0, 96.0, 0.0, outer_a);
                        }
                    }
                    if rd < 1.3 {
                        let core_a = (1.0 - smoothstep(0.3, 1.3, rd)) * fade * 0.85;
                        over_straight(c, 255.0, 236.0, 196.0, core_a);
                    }
                };
                draw_ring(&mut c, rip.progress, rip.amber);
                if rip.multi && rip.progress > 0.16 {
                    draw_ring(&mut c, ((rip.progress - 0.16) / 0.84).clamp(0.0, 1.0), rip.amber);
                }
            }

            // 5) Drop shadow + crisp white border + vivid bright orange arrow pointer
            let sd_shadow = sdf_polygon(lx - 1.8, ly - 2.6, &CURSOR_POLY);
            if sd_shadow < 6.5 {
                let sh_a = (1.0 - smoothstep(-0.5, 6.5, sd_shadow)) * 0.46;
                over_straight(&mut c, 8.0, 6.0, 4.0, sh_a);
            }

            let sd = sdf_polygon(lx, ly, &CURSOR_POLY);
            // Thin dark outer keyline so the white outline stays crisp on pure-white apps too
            if sd < 3.4 {
                let dark_a = (1.0 - smoothstep(2.4, 3.4, sd)) * 0.65;
                over_straight(&mut c, 32.0, 14.0, 0.0, dark_a);
            }
            // Crisp pure white border (2.4px)
            if sd < 2.4 {
                let white_a = 1.0 - smoothstep(1.5, 2.4, sd);
                over_straight(&mut c, 255.0, 255.0, 255.0, white_a);
            }
            // Vivid bright orange interior gradient (#FF8E18 top -> #FF5A00 bottom)
            if sd < 0.7 {
                let fill_a = 1.0 - smoothstep(-0.55, 0.55, sd);
                let gy = (ly / 35.0).clamp(0.0, 1.0);
                let r = 255.0;
                let g = 144.0 * (1.0 - gy) + 84.0 * gy;
                let b = 22.0 * (1.0 - gy) + 0.0 * gy;
                over_straight(&mut c, r, g, b, fill_a);
                // Subtle specular sheen along upper left spine for crisp depth
                if sd < -1.0 && lx < 9.0 && ly < 19.0 {
                    let sheen = (1.0 - (lx / 9.0).clamp(0.0, 1.0)) * (1.0 - (ly / 19.0).clamp(0.0, 1.0)) * 0.24;
                    over_straight(&mut c, 255.0, 224.0, 168.0, sheen * fill_a);
                }
            }

            let idx = (py_i * CURSOR_CANVAS + px_i) * 4;
            let a_clamped = c[3].clamp(0.0, 1.0);
            let a_u8 = (a_clamped * 255.0).round() as u8;
            if bgra_premul {
                let r_p = (c[0].clamp(0.0, 255.0) * a_clamped).round() as u8;
                let g_p = (c[1].clamp(0.0, 255.0) * a_clamped).round() as u8;
                let b_p = (c[2].clamp(0.0, 255.0) * a_clamped).round() as u8;
                out[idx] = b_p;
                out[idx + 1] = g_p;
                out[idx + 2] = r_p;
                out[idx + 3] = a_u8;
            } else {
                out[idx] = c[0].round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = c[1].round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = c[2].round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = a_u8;
            }
        }
    }
}

/// Smooth cubic ease-in-out in `[0, 1]`.
pub(crate) fn ease_in_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Compute an interpolated screen point along a smooth quadratic Bezier glide path.
/// When `arc == false` (used for drags), follows a straight eased line so drag tracks are exact.
pub(crate) fn cursor_path_point(x0: f64, y0: f64, x1: f64, y1: f64, raw_t: f64, arc: bool) -> (f64, f64) {
    let u = ease_in_out_cubic(raw_t);
    let dx = x1 - x0;
    let dy = y1 - y0;
    let mut cx = x0 + dx * u;
    let mut cy = y0 + dy * u;
    if arc {
        let dist = dx.hypot(dy);
        if dist > 24.0 {
            // Subtle curved arc peaking at u=0.5 (zero at endpoints so landing is exact)
            let bend = (dist * 0.065).min(30.0) * 4.0 * u * (1.0 - u);
            let nx = -dy / dist;
            let ny = dx / dist;
            // Prefer gentle upward/consistent curve direction
            let sign = if ny <= 0.0 { 1.0 } else { -1.0 };
            cx += nx * bend * sign;
            cy += ny * bend * sign;
        }
    }
    (cx, cy)
}

/// Distance-adaptive glide duration in ms (fast enough to feel snappy, slow enough to track easily).
pub(crate) fn cursor_glide_duration_ms(dist_px: f64) -> u64 {
    if dist_px < 3.0 {
        return 0;
    }
    (155.0 + dist_px.sqrt() * 12.0).clamp(180.0, 560.0).round() as u64
}

fn draw_som_annotations(buf: &mut [u8], w: u32, h: u32, elements: &[UiElement], tr: &ShotTransform) {
    let box_col = [255, 112, 46, 220];
    let bg = [232, 82, 24, 240];
    let fg = [255, 255, 255, 255];
    for el in elements {
        let (x0, y0) = tr.screen_to_image(el.screen_x, el.screen_y);
        let (x1, y1) = tr.screen_to_image(el.screen_x + el.screen_w, el.screen_y + el.screen_h);
        let rw = (x1 - x0).max(4);
        let rh = (y1 - y0).max(4);
        if x1 < 0 || y1 < 0 || x0 >= w as i32 || y0 >= h as i32 {
            continue;
        }
        draw_rect_outline(buf, w, h, x0, y0, rw, rh, box_col);
        draw_badge(buf, w, h, x0, (y0 - 9).max(0), &el.id.to_string(), bg, fg);
    }
}

// ---------------------------------------------------------------------------------------------
// Windows native Win32 FFI implementation
// ---------------------------------------------------------------------------------------------

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::OnceLock;

    pub type HWND = isize;
    pub type HDC = isize;
    pub type HBITMAP = isize;
    pub type HGDIOBJ = isize;
    pub type HMONITOR = isize;
    pub type HGLOBAL = isize;
    pub type HANDLE = isize;
    pub type BOOL = i32;

    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;
    const SRCCOPY: u32 = 0x00CC_0020;
    const CAPTUREBLT: u32 = 0x4000_0000;
    const DIB_RGB_COLORS: u32 = 0;
    const BI_RGB: u32 = 0;
    const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;

    const INPUT_MOUSE: u32 = 0;
    const INPUT_KEYBOARD: u32 = 1;
    const MOUSEEVENTF_MOVE: u32 = 0x0001;
    const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
    const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
    const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
    const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
    const MOUSEEVENTF_WHEEL: u32 = 0x0800;
    const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
    const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
    const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;

    const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const KEYEVENTF_UNICODE: u32 = 0x0004;

    const SW_HIDE: i32 = 0;
    const SW_RESTORE: i32 = 9;
    const SW_MINIMIZE: i32 = 6;
    const SW_MAXIMIZE: i32 = 3;
    const WM_CLOSE: u32 = 0x0010;
    const WM_MOUSEACTIVATE: u32 = 0x0021;
    const WM_NCHITTEST: u32 = 0x0084;
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_KEYUP: u32 = 0x0101;
    const WM_CHAR: u32 = 0x0102;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONDOWN: u32 = 0x0204;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_RBUTTONDBLCLK: u32 = 0x0206;
    const WM_MBUTTONDOWN: u32 = 0x0207;
    const WM_MBUTTONUP: u32 = 0x0208;
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const WM_MOUSEHWHEEL: u32 = 0x020E;
    const MK_LBUTTON: usize = 0x0001;
    const MK_RBUTTON: usize = 0x0002;
    const MK_MBUTTON: usize = 0x0010;
    const CWP_SKIPINVISIBLE: u32 = 0x0001;
    const CWP_SKIPTRANSPARENT: u32 = 0x0004;
    const GA_ROOT: u32 = 2;
    const HTTRANSPARENT: isize = -1;
    const MA_NOACTIVATE: isize = 3;
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const HWND_TOPMOST: HWND = -1;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const ULW_ALPHA: u32 = 0x0000_0002;
    const AC_SRC_OVER: u8 = 0x00;
    const AC_SRC_ALPHA: u8 = 0x01;
    const PM_REMOVE: u32 = 0x0001;
    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct RECT {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct POINT {
        pub x: i32,
        pub y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SIZE {
        cx: i32,
        cy: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct BLENDFUNCTION {
        blend_op: u8,
        blend_flags: u8,
        source_constant_alpha: u8,
        alpha_format: u8,
    }

    #[repr(C)]
    struct WNDCLASSEXW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: extern "system" fn(HWND, u32, usize, isize) -> isize,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: HANDLE,
        h_icon: HANDLE,
        h_cursor: HANDLE,
        hbr_background: HANDLE,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: HANDLE,
    }

    #[repr(C)]
    #[derive(Default)]
    struct MSG {
        hwnd: HWND,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: POINT,
        l_private: u32,
    }

    #[repr(C)]
    struct MONITORINFO {
        cb_size: u32,
        rc_monitor: RECT,
        rc_work: RECT,
        dw_flags: u32,
    }

    #[repr(C)]
    struct BITMAPINFOHEADER {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    struct BITMAPINFO {
        bmi_header: BITMAPINFOHEADER,
        bmi_colors: [u32; 1],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MOUSEINPUT {
        dx: i32,
        dy: i32,
        mouse_data: u32,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KEYBDINPUT {
        w_vk: u16,
        w_scan: u16,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct HARDWAREINPUT {
        u_msg: u32,
        w_param_l: u16,
        w_param_h: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union INPUT_UNION {
        mi: MOUSEINPUT,
        ki: KEYBDINPUT,
        hi: HARDWAREINPUT,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct INPUT {
        kind: u32,
        u: INPUT_UNION,
    }

    #[link(name = "user32")]
    extern "system" {
        fn SetProcessDpiAwarenessContext(value: isize) -> BOOL;
        fn GetSystemMetrics(index: i32) -> i32;
        fn GetDC(hwnd: HWND) -> HDC;
        fn ReleaseDC(hwnd: HWND, hdc: HDC) -> i32;
        fn GetCursorPos(pt: *mut POINT) -> BOOL;
        fn SetCursorPos(x: i32, y: i32) -> BOOL;
        fn SendInput(c_inputs: u32, p_inputs: *const INPUT, cb_size: i32) -> u32;
        fn EnumDisplayMonitors(hdc: HDC, lprc_clip: *const RECT, lpfn_enum: extern "system" fn(HMONITOR, HDC, *mut RECT, isize) -> BOOL, dw_data: isize) -> BOOL;
        fn GetMonitorInfoW(hmonitor: HMONITOR, lpmi: *mut MONITORINFO) -> BOOL;
        fn EnumWindows(lpfn: extern "system" fn(HWND, isize) -> BOOL, lparam: isize) -> BOOL;
        fn IsWindowVisible(hwnd: HWND) -> BOOL;
        fn IsIconic(hwnd: HWND) -> BOOL;
        fn IsZoomed(hwnd: HWND) -> BOOL;
        fn GetWindowTextW(hwnd: HWND, lp_string: *mut u16, n_max_count: i32) -> i32;
        fn GetWindowTextLengthW(hwnd: HWND) -> i32;
        fn GetWindowRect(hwnd: HWND, rect: *mut RECT) -> BOOL;
        fn GetForegroundWindow() -> HWND;
        fn SetForegroundWindow(hwnd: HWND) -> BOOL;
        fn ShowWindow(hwnd: HWND, cmd: i32) -> BOOL;
        fn MoveWindow(hwnd: HWND, x: i32, y: i32, w: i32, h: i32, repaint: BOOL) -> BOOL;
        fn PostMessageW(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> BOOL;
        fn PrintWindow(hwnd: HWND, hdc: HDC, flags: u32) -> BOOL;
        fn GetWindowThreadProcessId(hwnd: HWND, pid: *mut u32) -> u32;
        fn OpenClipboard(hwnd: HWND) -> BOOL;
        fn CloseClipboard() -> BOOL;
        fn EmptyClipboard() -> BOOL;
        fn GetClipboardData(format: u32) -> HANDLE;
        fn SetClipboardData(format: u32, hmem: HANDLE) -> HANDLE;
        fn RegisterClassExW(wc: *const WNDCLASSEXW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            hwnd_parent: HWND,
            h_menu: HANDLE,
            h_instance: HANDLE,
            lp_param: *mut std::ffi::c_void,
        ) -> HWND;
        fn DefWindowProcW(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn PeekMessageW(lp_msg: *mut MSG, hwnd: HWND, filter_min: u32, filter_max: u32, remove_msg: u32) -> BOOL;
        fn TranslateMessage(lp_msg: *const MSG) -> BOOL;
        fn DispatchMessageW(lp_msg: *const MSG) -> isize;
        fn UpdateLayeredWindow(
            hwnd: HWND,
            hdc_dst: HDC,
            ppt_dst: *const POINT,
            psize: *const SIZE,
            hdc_src: HDC,
            ppt_src: *const POINT,
            cr_key: u32,
            pblend: *const BLENDFUNCTION,
            dw_flags: u32,
        ) -> BOOL;
        fn SetWindowPos(hwnd: HWND, hwnd_insert_after: HWND, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> BOOL;
        fn SetWindowDisplayAffinity(hwnd: HWND, affinity: u32) -> BOOL;
        fn WindowFromPoint(pt: POINT) -> HWND;
        fn ChildWindowFromPointEx(hwnd: HWND, pt: POINT, flags: u32) -> HWND;
        fn ScreenToClient(hwnd: HWND, pt: *mut POINT) -> BOOL;
        fn GetClassNameW(hwnd: HWND, lp_class_name: *mut u16, n_max_count: i32) -> i32;
        fn GetAncestor(hwnd: HWND, ga_flags: u32) -> HWND;
        fn EnumChildWindows(hwnd_parent: HWND, lpfn: extern "system" fn(HWND, isize) -> BOOL, lparam: isize) -> BOOL;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateCompatibleDC(hdc: HDC) -> HDC;
        fn DeleteDC(hdc: HDC) -> BOOL;
        fn CreateCompatibleBitmap(hdc: HDC, cx: i32, cy: i32) -> HBITMAP;
        fn CreateDIBSection(
            hdc: HDC,
            pbmi: *const BITMAPINFO,
            usage: u32,
            ppv_bits: *mut *mut std::ffi::c_void,
            h_section: HANDLE,
            offset: u32,
        ) -> HBITMAP;
        fn SelectObject(hdc: HDC, obj: HGDIOBJ) -> HGDIOBJ;
        fn DeleteObject(obj: HGDIOBJ) -> BOOL;
        fn BitBlt(hdc: HDC, x: i32, y: i32, cx: i32, cy: i32, hdc_src: HDC, x1: i32, y1: i32, rop: u32) -> BOOL;
        fn GetDIBits(hdc: HDC, hbm: HBITMAP, start: u32, lines: u32, bits: *mut u8, bmi: *mut BITMAPINFO, usage: u32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: BOOL, pid: u32) -> HANDLE;
        fn CloseHandle(h: HANDLE) -> BOOL;
        fn QueryFullProcessImageNameW(hproc: HANDLE, flags: u32, exe_name: *mut u16, size: *mut u32) -> BOOL;
        fn GlobalAlloc(flags: u32, bytes: usize) -> HGLOBAL;
        fn GlobalLock(hmem: HGLOBAL) -> *mut u8;
        fn GlobalUnlock(hmem: HGLOBAL) -> BOOL;
        fn GetModuleHandleW(lp_module_name: *const u16) -> HANDLE;
    }

    pub fn init_dpi() {
        static INIT: OnceLock<()> = OnceLock::new();
        INIT.get_or_init(|| unsafe {
            // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4
            let _ = SetProcessDpiAwarenessContext(-4isize);
        });
    }

    pub fn virtual_bounds() -> RECT {
        init_dpi();
        unsafe {
            RECT {
                left: GetSystemMetrics(SM_XVIRTUALSCREEN),
                top: GetSystemMetrics(SM_YVIRTUALSCREEN),
                right: GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                bottom: GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }

    pub fn cursor_pos() -> (i32, i32) {
        init_dpi();
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        (pt.x, pt.y)
    }

    #[derive(Debug, Clone, Serialize)]
    pub struct MonitorInfo {
        pub index: usize,
        pub x: i32,
        pub y: i32,
        pub width: i32,
        pub height: i32,
        pub primary: bool,
    }

    pub fn list_monitors() -> Vec<MonitorInfo> {
        init_dpi();
        extern "system" fn cb(hmon: HMONITOR, _hdc: HDC, _rc: *mut RECT, data: isize) -> BOOL {
            let out = unsafe { &mut *(data as *mut Vec<MonitorInfo>) };
            let mut mi = MONITORINFO {
                cb_size: std::mem::size_of::<MONITORINFO>() as u32,
                rc_monitor: RECT::default(),
                rc_work: RECT::default(),
                dw_flags: 0,
            };
            if unsafe { GetMonitorInfoW(hmon, &mut mi) } != 0 {
                let idx = out.len();
                out.push(MonitorInfo {
                    index: idx,
                    x: mi.rc_monitor.left,
                    y: mi.rc_monitor.top,
                    width: mi.rc_monitor.right - mi.rc_monitor.left,
                    height: mi.rc_monitor.bottom - mi.rc_monitor.top,
                    primary: (mi.dw_flags & 1) != 0,
                });
            }
            1
        }
        let mut list: Vec<MonitorInfo> = vec![];
        unsafe {
            EnumDisplayMonitors(0, std::ptr::null(), cb, (&mut list as *mut Vec<MonitorInfo>) as isize);
        }
        // Put primary monitor first so monitor=0 is always the user's primary display.
        list.sort_by_key(|m| !m.primary);
        for (i, m) in list.iter_mut().enumerate() {
            m.index = i;
        }
        list
    }

    #[derive(Debug, Clone, Serialize)]
    pub struct WinInfo {
        pub hwnd: i64,
        pub title: String,
        pub process: String,
        pub pid: u32,
        pub x: i32,
        pub y: i32,
        pub width: i32,
        pub height: i32,
        pub minimized: bool,
        pub maximized: bool,
        pub focused: bool,
    }

    fn process_name(pid: u32) -> String {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h == 0 {
                return String::new();
            }
            let mut buf = [0u16; 520];
            let mut sz = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut sz) != 0;
            let _ = CloseHandle(h);
            if !ok || sz == 0 {
                return String::new();
            }
            let full = String::from_utf16_lossy(&buf[..sz as usize]);
            Path::new(&full)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string()
        }
    }

    pub fn list_windows() -> Vec<WinInfo> {
        init_dpi();
        let fg = unsafe { GetForegroundWindow() };
        struct Ctx {
            fg: HWND,
            out: Vec<WinInfo>,
        }
        extern "system" fn cb(hwnd: HWND, lparam: isize) -> BOOL {
            let ctx = unsafe { &mut *(lparam as *mut Ctx) };
            unsafe {
                if IsWindowVisible(hwnd) == 0 {
                    return 1;
                }
                let len = GetWindowTextLengthW(hwnd);
                if len <= 0 {
                    return 1;
                }
                let mut buf = vec![0u16; (len + 1) as usize];
                let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1);
                if got <= 0 {
                    return 1;
                }
                let title = String::from_utf16_lossy(&buf[..got as usize]).trim().to_string();
                if title.is_empty() {
                    return 1;
                }
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc) == 0 {
                    return 1;
                }
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                if w < 24 || h < 24 {
                    return 1;
                }
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, &mut pid);
                ctx.out.push(WinInfo {
                    hwnd: hwnd as i64,
                    title,
                    process: process_name(pid),
                    pid,
                    x: rc.left,
                    y: rc.top,
                    width: w,
                    height: h,
                    minimized: IsIconic(hwnd) != 0,
                    maximized: IsZoomed(hwnd) != 0,
                    focused: hwnd == ctx.fg,
                });
            }
            1
        }
        let mut ctx = Ctx { fg, out: vec![] };
        unsafe {
            EnumWindows(cb, (&mut ctx as *mut Ctx) as isize);
        }
        ctx.out
    }

    pub fn find_window(hwnd: Option<i64>, title_sub: &str, proc_sub: &str) -> Option<WinInfo> {
        let all = list_windows();
        if let Some(h) = hwnd {
            if let Some(w) = all.iter().find(|w| w.hwnd == h) {
                return Some(w.clone());
            }
        }
        let tl = title_sub.trim().to_lowercase();
        let pl = proc_sub.trim().to_lowercase();
        if !tl.is_empty() {
            if let Some(w) = all.iter().find(|w| w.title.to_lowercase().contains(&tl)) {
                return Some(w.clone());
            }
        }
        if !pl.is_empty() {
            if let Some(w) = all.iter().find(|w| w.process.to_lowercase().contains(&pl)) {
                return Some(w.clone());
            }
        }
        None
    }

    pub fn focus_window(hwnd: HWND) {
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }

    pub fn window_control(hwnd: HWND, op: &str, x: Option<i32>, y: Option<i32>, w: Option<i32>, h: Option<i32>) -> Result<(), String> {
        unsafe {
            match op {
                "focus" => focus_window(hwnd),
                "minimize" => {
                    ShowWindow(hwnd, SW_MINIMIZE);
                }
                "maximize" => {
                    ShowWindow(hwnd, SW_MAXIMIZE);
                }
                "restore" => {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                "close" => {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                "move_resize" => {
                    let mut rc = RECT::default();
                    GetWindowRect(hwnd, &mut rc);
                    let nx = x.unwrap_or(rc.left);
                    let ny = y.unwrap_or(rc.top);
                    let nw = w.unwrap_or(rc.right - rc.left).max(120);
                    let nh = h.unwrap_or(rc.bottom - rc.top).max(80);
                    MoveWindow(hwnd, nx, ny, nw, nh, 1);
                }
                other => return Err(format!("Unsupported window action: {}", other)),
            }
        }
        Ok(())
    }

    /// Capture screen region `(x, y, w, h)` into tightly packed RGBA bytes.
    pub fn capture_rect_rgba(x: i32, y: i32, w: i32, h: i32, target_hwnd: Option<HWND>) -> Result<Vec<u8>, String> {
        init_dpi();
        if w <= 0 || h <= 0 {
            return Err("Capture dimensions must be positive.".into());
        }
        unsafe {
            let screen_dc = GetDC(0);
            if screen_dc == 0 {
                return Err("GetDC(0) failed (desktop may be locked or headless).".into());
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmp = CreateCompatibleBitmap(screen_dc, w, h);
            if mem_dc == 0 || bmp == 0 {
                if bmp != 0 {
                    DeleteObject(bmp);
                }
                if mem_dc != 0 {
                    DeleteDC(mem_dc);
                }
                ReleaseDC(0, screen_dc);
                return Err("Could not allocate GDI capture surface.".into());
            }
            let old = SelectObject(mem_dc, bmp);
            let mut captured = false;
            if let Some(hwnd) = target_hwnd {
                captured = PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT) != 0;
            }
            if !captured {
                captured = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY | CAPTUREBLT) != 0;
            }
            let mut bmi = BITMAPINFO {
                bmi_header: BITMAPINFOHEADER {
                    bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    bi_width: w,
                    bi_height: -h, // top-down DIB
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: BI_RGB,
                    bi_size_image: 0,
                    bi_x_pels_per_meter: 0,
                    bi_y_pels_per_meter: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                bmi_colors: [0],
            };
            let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
            let rows = if captured {
                GetDIBits(mem_dc, bmp, 0, h as u32, bgra.as_mut_ptr(), &mut bmi, DIB_RGB_COLORS)
            } else {
                0
            };
            SelectObject(mem_dc, old);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            ReleaseDC(0, screen_dc);
            if rows == 0 {
                return Err("Screen capture failed (the Windows desktop may be locked).".into());
            }
            // Convert BGRA -> RGBA with opaque alpha.
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }
            Ok(bgra)
        }
    }

    fn send_inputs(inputs: &[INPUT]) {
        if inputs.is_empty() {
            return;
        }
        unsafe {
            SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn mouse_input(dx: i32, dy: i32, mouse_data: u32, dw_flags: u32) -> INPUT {
        INPUT {
            kind: INPUT_MOUSE,
            u: INPUT_UNION {
                mi: MOUSEINPUT { dx, dy, mouse_data, dw_flags, time: 0, dw_extra_info: 0 },
            },
        }
    }

    fn key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
        INPUT {
            kind: INPUT_KEYBOARD,
            u: INPUT_UNION {
                ki: KEYBDINPUT { w_vk: vk, w_scan: scan, dw_flags: flags, time: 0, dw_extra_info: 0 },
            },
        }
    }

    pub fn move_cursor(x: i32, y: i32) {
        init_dpi();
        let vb = virtual_bounds();
        let vw = (vb.right - vb.left).max(1);
        let vh = (vb.bottom - vb.top).max(1);
        let nx = (((x - vb.left) as f64 * 65535.0) / (vw - 1).max(1) as f64).round().clamp(0.0, 65535.0) as i32;
        let ny = (((y - vb.top) as f64 * 65535.0) / (vh - 1).max(1) as f64).round().clamp(0.0, 65535.0) as i32;
        unsafe {
            let _ = SetCursorPos(x, y);
        }
        send_inputs(&[mouse_input(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]);
    }

    // ---- Native Win32 layered topmost bright-orange agent cursor overlay ----

    struct OverlayState {
        visible: bool,
        x: i32,
        y: i32,
        vx: f32,
        vy: f32,
        pressed: bool,
        last_activity: Instant,
        shown_since: Instant,
        ripple_started: Option<Instant>,
        ripple_amber: bool,
        ripple_multi: bool,
        reassert_topmost: bool,
    }

    struct OverlayHandle {
        shared: Arc<(Mutex<OverlayState>, Condvar)>,
    }

    extern "system" fn overlay_wnd_proc(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
        match msg {
            WM_NCHITTEST => HTTRANSPARENT,
            WM_MOUSEACTIVATE => MA_NOACTIVATE,
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn overlay_handle() -> &'static OverlayHandle {
        static HANDLE: OnceLock<OverlayHandle> = OnceLock::new();
        HANDLE.get_or_init(|| {
            let now = Instant::now();
            let shared = Arc::new((
                Mutex::new(OverlayState {
                    visible: false,
                    x: 0,
                    y: 0,
                    vx: 0.0,
                    vy: 0.0,
                    pressed: false,
                    last_activity: now,
                    shown_since: now,
                    ripple_started: None,
                    ripple_amber: false,
                    ripple_multi: false,
                    reassert_topmost: false,
                }),
                Condvar::new(),
            ));
            let shared_bg = shared.clone();
            std::thread::Builder::new()
                .name("keystone-agent-cursor".into())
                .spawn(move || run_overlay_thread(shared_bg))
                .ok();
            OverlayHandle { shared }
        })
    }

    fn run_overlay_thread(shared: Arc<(Mutex<OverlayState>, Condvar)>) {
        init_dpi();
        let class_name: Vec<u16> = OsStr::new("KeystoneAgentCursorOverlay")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let title: Vec<u16> = OsStr::new("Keystone Agent Cursor")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSEXW {
                cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfn_wnd_proc: overlay_wnd_proc,
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinst,
                h_icon: 0,
                h_cursor: 0,
                hbr_background: 0,
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: class_name.as_ptr(),
                h_icon_sm: 0,
            };
            let _ = RegisterClassExW(&wc);

            let ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                -2000,
                -2000,
                CURSOR_CANVAS as i32,
                CURSOR_CANVAS as i32,
                0,
                0,
                hinst,
                std::ptr::null_mut(),
            );
            if hwnd == 0 {
                return;
            }
            // Keep the bright orange cursor visible to the user while excluding it from BitBlt agent captures.
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

            let screen_dc = GetDC(0);
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmi = BITMAPINFO {
                bmi_header: BITMAPINFOHEADER {
                    bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    bi_width: CURSOR_CANVAS as i32,
                    bi_height: -(CURSOR_CANVAS as i32), // top-down DIB
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: BI_RGB,
                    bi_size_image: 0,
                    bi_x_pels_per_meter: 0,
                    bi_y_pels_per_meter: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                bmi_colors: [0],
            };
            let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, 0, 0);
            if mem_dc == 0 || dib == 0 || bits_ptr.is_null() {
                if dib != 0 {
                    DeleteObject(dib);
                }
                if mem_dc != 0 {
                    DeleteDC(mem_dc);
                }
                if screen_dc != 0 {
                    ReleaseDC(0, screen_dc);
                }
                return;
            }
            let _old = SelectObject(mem_dc, dib);
            if screen_dc != 0 {
                ReleaseDC(0, screen_dc);
            }

            let dib_slice = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, CURSOR_CANVAS * CURSOR_CANVAS * 4);
            let sz = SIZE { cx: CURSOR_CANVAS as i32, cy: CURSOR_CANVAS as i32 };
            let pt_src = POINT { x: 0, y: 0 };
            let mut win_shown = false;
            let start_clock = Instant::now();

            const IDLE_HOLD_MS: f32 = 5500.0;
            const FADE_OUT_MS: f32 = 450.0;
            const FADE_IN_MS: f32 = 85.0;
            const RIPPLE_MS: f32 = 380.0;

            loop {
                // Drain Win32 window messages so the layered window never looks hung.
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let (mu, cv) = &*shared;
                let snap = {
                    let mut st = mu.lock().unwrap_or_else(|p| p.into_inner());
                    if !st.visible {
                        if win_shown {
                            ShowWindow(hwnd, SW_HIDE);
                            win_shown = false;
                        }
                        let _ = cv.wait_timeout(st, Duration::from_millis(250));
                        continue;
                    }
                    let now = Instant::now();
                    let idle_ms = now.duration_since(st.last_activity).as_millis() as f32;
                    if !st.pressed && idle_ms >= IDLE_HOLD_MS + FADE_OUT_MS {
                        st.visible = false;
                        st.vx = 0.0;
                        st.vy = 0.0;
                        st.ripple_started = None;
                        if win_shown {
                            ShowWindow(hwnd, SW_HIDE);
                            win_shown = false;
                        }
                        continue;
                    }
                    let fade_in = (now.duration_since(st.shown_since).as_millis() as f32 / FADE_IN_MS).clamp(0.0, 1.0);
                    let fade_out = if !st.pressed && idle_ms > IDLE_HOLD_MS {
                        1.0 - ((idle_ms - IDLE_HOLD_MS) / FADE_OUT_MS).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    let alpha = (fade_in * fade_out * 255.0).round().clamp(1.0, 255.0) as u8;
                    let ripple = st.ripple_started.and_then(|rs| {
                        let p = now.duration_since(rs).as_millis() as f32 / RIPPLE_MS;
                        if p >= 1.0 {
                            None
                        } else {
                            Some(RippleFx { progress: p, amber: st.ripple_amber, multi: st.ripple_multi })
                        }
                    });
                    if ripple.is_none() {
                        st.ripple_started = None;
                    }
                    let reassert = st.reassert_topmost;
                    st.reassert_topmost = false;
                    let cur = (st.x, st.y, st.vx, st.vy, st.pressed, alpha, ripple, reassert);
                    // Decay velocity wake smoothly once movement stops.
                    st.vx *= 0.72;
                    st.vy *= 0.72;
                    if st.vx.abs() < 0.08 {
                        st.vx = 0.0;
                    }
                    if st.vy.abs() < 0.08 {
                        st.vy = 0.0;
                    }
                    cur
                };

                let (cx, cy, vx, vy, pressed, alpha, ripple, reassert) = snap;
                let phase = start_clock.elapsed().as_secs_f32() * 4.2;
                let fx = CursorVisualParams { phase, vx, vy, pressed, ripple };
                render_agent_cursor(dib_slice, fx, true);

                let pt_dst = POINT {
                    x: cx - CURSOR_HOT_X as i32,
                    y: cy - CURSOR_HOT_Y as i32,
                };
                let blend = BLENDFUNCTION {
                    blend_op: AC_SRC_OVER,
                    blend_flags: 0,
                    source_constant_alpha: alpha,
                    alpha_format: AC_SRC_ALPHA,
                };
                let _ = UpdateLayeredWindow(hwnd, 0, &pt_dst, &sz, mem_dc, &pt_src, 0, &blend, ULW_ALPHA);
                if !win_shown || reassert {
                    SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    win_shown = true;
                }

                let active_motion = vx.hypot(vy) > 0.3 || ripple.is_some() || alpha < 255;
                std::thread::sleep(Duration::from_millis(if active_motion { 10 } else { 22 }));
            }
        }
    }

    pub fn overlay_move(x: i32, y: i32, vx: f32, vy: f32) {
        let h = overlay_handle();
        let (mu, cv) = &*h.shared;
        let mut st = mu.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        if !st.visible {
            st.visible = true;
            st.shown_since = now;
            st.reassert_topmost = true;
        }
        st.x = x;
        st.y = y;
        st.vx = vx;
        st.vy = vy;
        st.last_activity = now;
        cv.notify_all();
    }

    pub fn overlay_pulse(x: i32, y: i32, button: &str, multi: bool) {
        let h = overlay_handle();
        let (mu, cv) = &*h.shared;
        let mut st = mu.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        if !st.visible {
            st.visible = true;
            st.shown_since = now;
        }
        st.x = x;
        st.y = y;
        st.ripple_started = Some(now);
        st.ripple_amber = button.eq_ignore_ascii_case("right") || button.eq_ignore_ascii_case("middle");
        st.ripple_multi = multi;
        st.last_activity = now;
        st.reassert_topmost = true;
        cv.notify_all();
    }

    pub fn overlay_set_pressed(pressed: bool) {
        let h = overlay_handle();
        let (mu, cv) = &*h.shared;
        let mut st = mu.lock().unwrap_or_else(|p| p.into_inner());
        st.pressed = pressed;
        st.last_activity = Instant::now();
        cv.notify_all();
    }

    pub fn overlay_hide() {
        let h = overlay_handle();
        let (mu, cv) = &*h.shared;
        let mut st = mu.lock().unwrap_or_else(|p| p.into_inner());
        st.visible = false;
        st.pressed = false;
        st.ripple_started = None;
        cv.notify_all();
    }

    #[allow(dead_code)]
    #[derive(Debug, Clone)]
    pub struct TargetWindow {
        pub hwnd: HWND,
        pub root_hwnd: HWND,
        pub class_name: String,
        pub client_x: i32,
        pub client_y: i32,
        pub is_chromium: bool,
    }

    #[inline]
    fn make_lparam(x: i32, y: i32) -> isize {
        let lo = (x as i16 as u16) as usize;
        let hi = (y as i16 as u16) as usize;
        ((hi << 16) | lo) as isize
    }

    fn class_name_of(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if n <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..n as usize])
        }
    }

    /// Resolve the deepest visible child window at physical screen point `(sx, sy)`, automatically
    /// descending into Chromium/Electron `Chrome_RenderWidgetHostHWND` children when present.
    pub fn target_hwnd_at(sx: i32, sy: i32) -> Option<TargetWindow> {
        init_dpi();
        unsafe {
            let mut hwnd = WindowFromPoint(POINT { x: sx, y: sy });
            if hwnd == 0 {
                return None;
            }
            for _ in 0..8 {
                let mut pt = POINT { x: sx, y: sy };
                if ScreenToClient(hwnd, &mut pt) == 0 {
                    break;
                }
                let child = ChildWindowFromPointEx(hwnd, pt, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT);
                if child == 0 || child == hwnd {
                    break;
                }
                hwnd = child;
            }

            let mut cls = class_name_of(hwnd);
            let root_hwnd = {
                let r = GetAncestor(hwnd, GA_ROOT);
                if r != 0 { r } else { hwnd }
            };

            // For Chrome / Edge / Discord / VS Code / Slack / Electron windows, find the inner
            // `Chrome_RenderWidgetHostHWND` child covering `(sx, sy)` so PostMessageW reaches content.
            if cls.starts_with("Chrome_WidgetWin_") || class_name_of(root_hwnd).starts_with("Chrome_WidgetWin_") {
                struct SearchCtx {
                    sx: i32,
                    sy: i32,
                    found: HWND,
                }
                extern "system" fn find_render_host(child: HWND, lparam: isize) -> BOOL {
                    let ctx = unsafe { &mut *(lparam as *mut SearchCtx) };
                    unsafe {
                        if IsWindowVisible(child) == 0 {
                            return 1;
                        }
                        let mut rc = RECT::default();
                        if GetWindowRect(child, &mut rc) == 0 {
                            return 1;
                        }
                        if ctx.sx < rc.left || ctx.sx > rc.right || ctx.sy < rc.top || ctx.sy > rc.bottom {
                            return 1;
                        }
                        let c = class_name_of(child);
                        if c == "Chrome_RenderWidgetHostHWND" || c.contains("RenderWidgetHost") {
                            ctx.found = child;
                            return 0;
                        }
                    }
                    1
                }
                let mut ctx = SearchCtx { sx, sy, found: 0 };
                EnumChildWindows(root_hwnd, find_render_host, (&mut ctx as *mut SearchCtx) as isize);
                if ctx.found != 0 {
                    hwnd = ctx.found;
                    cls = class_name_of(hwnd);
                }
            }

            let mut client = POINT { x: sx, y: sy };
            let _ = ScreenToClient(hwnd, &mut client);
            let root_cls = class_name_of(root_hwnd);
            let is_chromium = cls.starts_with("Chrome_")
                || cls.contains("RenderWidgetHost")
                || cls.contains("Intermediate D3D")
                || root_cls.starts_with("Chrome_WidgetWin_");
            Some(TargetWindow {
                hwnd,
                root_hwnd,
                class_name: cls,
                client_x: client.x,
                client_y: client.y,
                is_chromium,
            })
        }
    }

    /// Background click via `PostMessageW` directly to the deepest `HWND` at `(sx, sy)`.
    /// Never moves the user's real OS cursor and never steals window focus.
    pub fn bg_click_at(sx: i32, sy: i32, button: &str, clicks: i64) -> Result<TargetWindow, String> {
        let tw = target_hwnd_at(sx, sy).ok_or_else(|| "No visible window at target coordinates.".to_string())?;
        let lp = make_lparam(tw.client_x, tw.client_y);
        let (down_msg, up_msg, dbl_msg, mk) = match button {
            "right" => (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_RBUTTONDBLCLK, MK_RBUTTON),
            "middle" => (WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MBUTTONDOWN, MK_MBUTTON),
            _ => (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, MK_LBUTTON),
        };
        unsafe {
            let _ = PostMessageW(tw.hwnd, WM_MOUSEMOVE, 0, lp);
            std::thread::sleep(Duration::from_millis(8));
            for c in 0..clicks.clamp(1, 3) {
                let dmsg = if c == 1 { dbl_msg } else { down_msg };
                let _ = PostMessageW(tw.hwnd, dmsg, mk, lp);
                std::thread::sleep(Duration::from_millis(16));
                let _ = PostMessageW(tw.hwnd, up_msg, 0, lp);
                if c + 1 < clicks {
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
        }
        Ok(tw)
    }

    /// Background mouse wheel scroll via `PostMessageW` (`WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL`).
    /// Never moves the user's real OS cursor.
    pub fn bg_scroll_at(sx: i32, sy: i32, delta_x: i32, delta_y: i32) -> Result<TargetWindow, String> {
        let tw = target_hwnd_at(sx, sy).ok_or_else(|| "No visible window at scroll coordinates.".to_string())?;
        // Per Win32 spec, WM_MOUSEWHEEL/WM_MOUSEHWHEEL lParam uses SCREEN coordinates.
        let lp = make_lparam(sx, sy);
        unsafe {
            if delta_y != 0 {
                let wp = (((-delta_y) as i16 as u16) as usize) << 16;
                let _ = PostMessageW(tw.hwnd, WM_MOUSEWHEEL, wp, lp);
            }
            if delta_x != 0 {
                let wp = ((delta_x as i16 as u16) as usize) << 16;
                let _ = PostMessageW(tw.hwnd, WM_MOUSEHWHEEL, wp, lp);
            }
        }
        Ok(tw)
    }

    /// Background drag via `PostMessageW` directly into the window at `(sx1, sy1)`.
    /// Never moves the user's real OS cursor.
    pub fn bg_drag(eng: &Engine, sx1: i32, sy1: i32, sx2: i32, sy2: i32, button: &str, dur_ms: u64) -> Result<TargetWindow, String> {
        let tw = target_hwnd_at(sx1, sy1).ok_or_else(|| "No visible window at drag start.".to_string())?;
        let show_overlay = cursor_overlay_enabled(eng);
        let (down_msg, up_msg, mk) = match button {
            "right" => (WM_RBUTTONDOWN, WM_RBUTTONUP, MK_RBUTTON),
            "middle" => (WM_MBUTTONDOWN, WM_MBUTTONUP, MK_MBUTTON),
            _ => (WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON),
        };
        unsafe {
            let lp1 = make_lparam(tw.client_x, tw.client_y);
            let _ = PostMessageW(tw.hwnd, WM_MOUSEMOVE, 0, lp1);
            let _ = PostMessageW(tw.hwnd, down_msg, mk, lp1);
        }
        if show_overlay {
            overlay_set_pressed(true);
        }
        let started = Instant::now();
        let total = Duration::from_millis(dur_ms.max(120));
        let mut prev_x = sx1 as f64;
        let mut prev_y = sy1 as f64;
        loop {
            if eng.computer.is_paused() {
                unsafe {
                    let mut pt = POINT { x: prev_x.round() as i32, y: prev_y.round() as i32 };
                    let _ = ScreenToClient(tw.hwnd, &mut pt);
                    let _ = PostMessageW(tw.hwnd, up_msg, 0, make_lparam(pt.x, pt.y));
                }
                overlay_hide();
                return Err("Computer Use paused during drag.".into());
            }
            let raw_t = (started.elapsed().as_secs_f64() / total.as_secs_f64()).min(1.0);
            let (fx, fy) = cursor_path_point(sx1 as f64, sy1 as f64, sx2 as f64, sy2 as f64, raw_t, false);
            let cx = fx.round() as i32;
            let cy = fy.round() as i32;
            let vx = (fx - prev_x) as f32;
            let vy = (fy - prev_y) as f32;
            prev_x = fx;
            prev_y = fy;
            eng.computer.set_agent_cursor(cx, cy);
            if show_overlay {
                overlay_move(cx, cy, vx, vy);
            }
            unsafe {
                let mut pt = POINT { x: cx, y: cy };
                let _ = ScreenToClient(tw.hwnd, &mut pt);
                let _ = PostMessageW(tw.hwnd, WM_MOUSEMOVE, mk, make_lparam(pt.x, pt.y));
            }
            if raw_t >= 1.0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        unsafe {
            let mut pt = POINT { x: sx2, y: sy2 };
            let _ = ScreenToClient(tw.hwnd, &mut pt);
            let _ = PostMessageW(tw.hwnd, up_msg, 0, make_lparam(pt.x, pt.y));
        }
        if show_overlay {
            overlay_set_pressed(false);
            overlay_pulse(sx2, sy2, button, false);
        }
        Ok(tw)
    }

    /// Background typing via `PostMessageW` (`WM_CHAR` / `WM_KEYDOWN`). Never steals focus.
    pub fn bg_type_to_hwnd(hwnd: HWND, text: &str) {
        unsafe {
            for ch in text.chars() {
                if ch == '\r' {
                    continue;
                }
                if ch == '\n' {
                    let _ = PostMessageW(hwnd, WM_KEYDOWN, 0x0D, 0);
                    let _ = PostMessageW(hwnd, WM_KEYUP, 0x0D, 0);
                } else if ch == '\t' {
                    let _ = PostMessageW(hwnd, WM_KEYDOWN, 0x09, 0);
                    let _ = PostMessageW(hwnd, WM_KEYUP, 0x09, 0);
                } else {
                    let mut utf16 = [0u16; 2];
                    for u in ch.encode_utf16(&mut utf16).iter().copied() {
                        let _ = PostMessageW(hwnd, WM_CHAR, u as usize, 0);
                    }
                }
            }
        }
    }

    /// Background single-key press via `PostMessageW`.
    pub fn bg_key_to_hwnd(hwnd: HWND, key: &str) -> bool {
        if let Some((vk, _)) = key_vk(key) {
            unsafe {
                let _ = PostMessageW(hwnd, WM_KEYDOWN, vk as usize, 0);
                let _ = PostMessageW(hwnd, WM_KEYUP, vk as usize, 0);
            }
            true
        } else {
            false
        }
    }

    /// Atomic `<20ms` micro-click fallback used ONLY in `independent` mode when a Chromium/Electron
    /// or DirectX target ignores background messages: saves the user's real OS cursor, fires the
    /// click at `(sx, sy)`, and immediately restores the user's real OS cursor back to `(ux, uy)`.
    pub fn atomic_micro_click_and_restore(sx: i32, sy: i32, button: &str, clicks: i64, mods: &[String]) {
        let (ux, uy) = cursor_pos();
        move_cursor(sx, sy);
        std::thread::sleep(Duration::from_millis(8));
        hold_modifiers(mods, true);
        for c in 0..clicks.clamp(1, 3) {
            mouse_button(button, true);
            std::thread::sleep(Duration::from_millis(12));
            mouse_button(button, false);
            if c + 1 < clicks {
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        hold_modifiers(mods, false);
        std::thread::sleep(Duration::from_millis(6));
        unsafe {
            let _ = SetCursorPos(ux, uy);
        }
    }

    /// Invoke or set value on a Windows UI Automation element completely in the background
    /// (zero cursor movement, zero focus change) using standard UIA Control Patterns.
    pub fn uia_invoke_at(data_dir: &Path, sx: i32, sy: i32, type_text: &str) -> Value {
        let dir = data_dir.join("runtime");
        let _ = std::fs::create_dir_all(&dir);
        let script_path = dir.join("uia_invoke.ps1");
        let ps_code = r#"
param([int]$X = 0, [int]$Y = 0, [string]$Text = '')
$ErrorActionPreference = 'SilentlyContinue'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName WindowsBase
$pt = New-Object System.Windows.Point($X, $Y)
$el = [System.Windows.Automation.AutomationElement]::FromPoint($pt)
if ($el -eq $null) { Write-Output '{"handled":false}'; exit 0 }
$walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker
$cur = $el
for ($depth = 0; $depth -lt 4 -and $cur -ne $null; $depth++) {
  if ($Text -ne '') {
    $vp = $null
    if ($cur.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$vp)) {
      if (-not $vp.Current.IsReadOnly) {
        $vp.SetValue($Text)
        @{ handled = $true; pattern = 'ValuePattern'; name = [string]$cur.Current.Name } | ConvertTo-Json -Compress
        exit 0
      }
    }
  } else {
    $inv = $null
    if ($cur.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$inv)) {
      $inv.Invoke()
      @{ handled = $true; pattern = 'InvokePattern'; name = [string]$cur.Current.Name } | ConvertTo-Json -Compress
      exit 0
    }
    $tog = $null
    if ($cur.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$tog)) {
      $tog.Toggle()
      @{ handled = $true; pattern = 'TogglePattern'; name = [string]$cur.Current.Name } | ConvertTo-Json -Compress
      exit 0
    }
    $sel = $null
    if ($cur.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$sel)) {
      $sel.Select()
      @{ handled = $true; pattern = 'SelectionItemPattern'; name = [string]$cur.Current.Name } | ConvertTo-Json -Compress
      exit 0
    }
    $exp = $null
    if ($cur.TryGetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern, [ref]$exp)) {
      if ($exp.Current.ExpandCollapseState -eq [System.Windows.Automation.ExpandCollapseState]::Expanded) { $exp.Collapse() } else { $exp.Expand() }
      @{ handled = $true; pattern = 'ExpandCollapsePattern'; name = [string]$cur.Current.Name } | ConvertTo-Json -Compress
      exit 0
    }
  }
  $cur = $walker.GetParent($cur)
}
Write-Output '{"handled":false}'
"#;
        let _ = std::fs::write(&script_path, ps_code);
        let xs = sx.to_string();
        let ys = sy.to_string();
        let out = crate::util::run_capture(
            Path::new("powershell.exe"),
            &[
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &script_path.to_string_lossy(),
                "-X",
                &xs,
                "-Y",
                &ys,
                "-Text",
                type_text,
            ],
            None,
            Duration::from_secs(4),
        )
        .unwrap_or_else(|| r#"{"handled":false}"#.into());
        serde_json::from_str(out.trim()).unwrap_or_else(|_| json!({ "handled": false }))
    }

    /// Smoothly animate the bright-orange agent cursor (and optionally the OS cursor when
    /// `move_os_mouse == true`) from the starting point to `(tx, ty)`.
    pub fn animate_cursor_to(
        eng: &Engine,
        tx: i32,
        ty: i32,
        arc: bool,
        duration_override_ms: Option<u64>,
        move_os_mouse: bool,
    ) -> Result<(), String> {
        init_dpi();
        let show_overlay = cursor_overlay_enabled(eng) || !move_os_mouse;
        let (sx, sy) = if move_os_mouse {
            cursor_pos()
        } else {
            eng.computer.agent_cursor().unwrap_or_else(|| {
                list_monitors()
                    .first()
                    .map(|m| (m.x + m.width / 2, m.y + m.height / 2))
                    .unwrap_or_else(cursor_pos)
            })
        };
        let dist = ((tx - sx) as f64).hypot((ty - sy) as f64);
        let dur_ms = duration_override_ms.unwrap_or_else(|| cursor_glide_duration_ms(dist));

        if dur_ms == 0 || dist < 3.0 {
            if move_os_mouse {
                move_cursor(tx, ty);
            }
            eng.computer.set_agent_cursor(tx, ty);
            if show_overlay {
                overlay_move(tx, ty, 0.0, 0.0);
            }
            return Ok(());
        }

        if show_overlay {
            overlay_move(sx, sy, 0.0, 0.0);
        }
        let started = Instant::now();
        let total = Duration::from_millis(dur_ms);
        let mut prev_x = sx as f64;
        let mut prev_y = sy as f64;

        loop {
            if eng.computer.is_paused() {
                overlay_hide();
                return Err("Computer Use paused during cursor movement.".into());
            }
            let elapsed = started.elapsed();
            let raw_t = (elapsed.as_secs_f64() / total.as_secs_f64()).min(1.0);
            let (fx, fy) = cursor_path_point(sx as f64, sy as f64, tx as f64, ty as f64, raw_t, arc);
            let cx = fx.round() as i32;
            let cy = fy.round() as i32;
            let vx = (fx - prev_x) as f32;
            let vy = (fy - prev_y) as f32;
            prev_x = fx;
            prev_y = fy;

            if move_os_mouse {
                move_cursor(cx, cy);
            }
            eng.computer.set_agent_cursor(cx, cy);
            if show_overlay {
                overlay_move(cx, cy, vx, vy);
            }
            if raw_t >= 1.0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(8));
        }

        // Guarantee exact pixel landing on the target.
        if move_os_mouse {
            move_cursor(tx, ty);
        }
        eng.computer.set_agent_cursor(tx, ty);
        if show_overlay {
            overlay_move(tx, ty, 0.0, 0.0);
        }
        Ok(())
    }

    pub fn mouse_button(button: &str, down: bool) {
        let flag = match (button, down) {
            ("right", true) => MOUSEEVENTF_RIGHTDOWN,
            ("right", false) => MOUSEEVENTF_RIGHTUP,
            ("middle", true) => MOUSEEVENTF_MIDDLEDOWN,
            ("middle", false) => MOUSEEVENTF_MIDDLEUP,
            (_, true) => MOUSEEVENTF_LEFTDOWN,
            (_, false) => MOUSEEVENTF_LEFTUP,
        };
        send_inputs(&[mouse_input(0, 0, 0, flag)]);
    }

    pub fn mouse_scroll(delta_x: i32, delta_y: i32) {
        let mut evs = vec![];
        if delta_y != 0 {
            // Positive delta_y = scroll down in browser/web conventions; Win32 WHEEL_DELTA negative scrolls down.
            evs.push(mouse_input(0, 0, (-delta_y) as u32, MOUSEEVENTF_WHEEL));
        }
        if delta_x != 0 {
            evs.push(mouse_input(0, 0, delta_x as u32, MOUSEEVENTF_HWHEEL));
        }
        send_inputs(&evs);
    }

    pub fn key_vk(name: &str) -> Option<(u16, bool)> {
        let lower = name.trim().to_ascii_lowercase();
        let pair = match lower.as_str() {
            "ctrl" | "control" => (0x11, false),
            "lctrl" => (0xA2, false),
            "rctrl" => (0xA3, true),
            "shift" => (0x10, false),
            "alt" | "option" => (0x12, false),
            "win" | "meta" | "super" | "cmd" | "command" => (0x5B, true),
            "enter" | "return" => (0x0D, false),
            "esc" | "escape" => (0x1B, false),
            "tab" => (0x09, false),
            "space" | " " => (0x20, false),
            "backspace" | "bksp" => (0x08, false),
            "delete" | "del" => (0x2E, true),
            "insert" | "ins" => (0x2D, true),
            "home" => (0x24, true),
            "end" => (0x23, true),
            "pageup" | "pgup" => (0x21, true),
            "pagedown" | "pgdn" => (0x22, true),
            "up" | "arrowup" => (0x26, true),
            "down" | "arrowdown" => (0x28, true),
            "left" | "arrowleft" => (0x25, true),
            "right" | "arrowright" => (0x27, true),
            "capslock" => (0x14, false),
            "printscreen" | "prtsc" => (0x2C, true),
            "f1" => (0x70, false),
            "f2" => (0x71, false),
            "f3" => (0x72, false),
            "f4" => (0x73, false),
            "f5" => (0x74, false),
            "f6" => (0x75, false),
            "f7" => (0x76, false),
            "f8" => (0x77, false),
            "f9" => (0x78, false),
            "f10" => (0x79, false),
            "f11" => (0x7A, false),
            "f12" => (0x7B, false),
            "-" | "minus" => (0xBD, false),
            "=" | "equal" | "plus" => (0xBB, false),
            "[" => (0xDB, false),
            "]" => (0xDD, false),
            "\\" => (0xDC, false),
            ";" => (0xBA, false),
            "'" => (0xDE, false),
            "," => (0xBC, false),
            "." => (0xBE, false),
            "/" => (0xBF, false),
            "`" | "backquote" => (0xC0, false),
            s if s.len() == 1 => {
                let b = s.as_bytes()[0];
                if b.is_ascii_alphanumeric() {
                    (b.to_ascii_uppercase() as u16, false)
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        Some(pair)
    }

    pub fn press_chord(chord: &str) -> Result<(), String> {
        let parts: Vec<&str> = chord.split('+').map(str::trim).filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            return Err("Key chord cannot be empty.".into());
        }
        let mut vks = vec![];
        for p in &parts {
            let Some(vk) = key_vk(p) else {
                return Err(format!("Unknown key token: '{}'", p));
            };
            vks.push(vk);
        }
        let mut inputs = Vec::with_capacity(vks.len() * 2);
        for &(vk, ext) in &vks {
            inputs.push(key_input(vk, 0, if ext { KEYEVENTF_EXTENDEDKEY } else { 0 }));
        }
        for &(vk, ext) in vks.iter().rev() {
            inputs.push(key_input(vk, 0, KEYEVENTF_KEYUP | if ext { KEYEVENTF_EXTENDEDKEY } else { 0 }));
        }
        send_inputs(&inputs);
        Ok(())
    }

    pub fn hold_modifiers(mods: &[String], down: bool) {
        let mut inputs = vec![];
        for m in mods {
            if let Some((vk, ext)) = key_vk(m) {
                let mut f = if ext { KEYEVENTF_EXTENDEDKEY } else { 0 };
                if !down {
                    f |= KEYEVENTF_KEYUP;
                }
                inputs.push(key_input(vk, 0, f));
            }
        }
        send_inputs(&inputs);
    }

    pub fn type_unicode(text: &str, delay_ms: u64) {
        let mut batch: Vec<INPUT> = vec![];
        for ch in text.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\n' {
                if !batch.is_empty() {
                    send_inputs(&batch);
                    batch.clear();
                }
                let _ = press_chord("enter");
            } else if ch == '\t' {
                if !batch.is_empty() {
                    send_inputs(&batch);
                    batch.clear();
                }
                let _ = press_chord("tab");
            } else {
                let mut utf16 = [0u16; 2];
                for u in ch.encode_utf16(&mut utf16).iter().copied() {
                    batch.push(key_input(0, u, KEYEVENTF_UNICODE));
                    batch.push(key_input(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                }
                if delay_ms > 0 {
                    send_inputs(&batch);
                    batch.clear();
                    std::thread::sleep(Duration::from_millis(delay_ms.min(80)));
                }
            }
        }
        if !batch.is_empty() {
            send_inputs(&batch);
        }
    }

    pub fn clipboard_get() -> Result<String, String> {
        unsafe {
            if OpenClipboard(0) == 0 {
                return Err("Could not open clipboard.".into());
            }
            let h = GetClipboardData(CF_UNICODETEXT);
            if h == 0 {
                CloseClipboard();
                return Ok(String::new());
            }
            let ptr = GlobalLock(h) as *const u16;
            let text = if ptr.is_null() {
                String::new()
            } else {
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 1_000_000 {
                    len += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
            };
            GlobalUnlock(h);
            CloseClipboard();
            Ok(text)
        }
    }

    pub fn clipboard_set(text: &str) -> Result<(), String> {
        let wide: Vec<u16> = OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * 2;
        unsafe {
            if OpenClipboard(0) == 0 {
                return Err("Could not open clipboard.".into());
            }
            EmptyClipboard();
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if h == 0 {
                CloseClipboard();
                return Err("GlobalAlloc failed for clipboard.".into());
            }
            let dst = GlobalLock(h);
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, dst, bytes);
                GlobalUnlock(h);
                SetClipboardData(CF_UNICODETEXT, h);
            }
            CloseClipboard();
        }
        Ok(())
    }

    /// Inspect interactive UI Automation elements for a window using Windows' built-in `.NET` UIAutomationClient.
    pub fn uia_inspect(data_dir: &Path, hwnd: Option<i64>, max_items: usize) -> Result<Vec<UiElement>, String> {
        let dir = data_dir.join("runtime");
        let _ = std::fs::create_dir_all(&dir);
        let script_path = dir.join("uia_inspect.ps1");
        let ps_code = r#"
param([long]$Hwnd = 0, [int]$Limit = 90)
$ErrorActionPreference = 'SilentlyContinue'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
if ($Hwnd -ne 0) {
  $root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]$Hwnd)
} else {
  $root = [System.Windows.Automation.AutomationElement]::FocusedElement
  if ($root -ne $null) {
    $walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker
    $cur = $root
    while ($cur -ne $null) {
      $p = $walker.GetParent($cur)
      if ($p -eq $null -or $p.Current.ControlType -eq [System.Windows.Automation.ControlType]::Desktop) { break }
      $cur = $p
    }
    $root = $cur
  }
}
if ($root -eq $null) { Write-Output '[]'; exit 0 }
$cond = [System.Windows.Automation.Condition]::TrueCondition
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $cond)
$allowed = @(
  'ControlType.Button','ControlType.Edit','ControlType.Document','ControlType.MenuItem',
  'ControlType.TabItem','ControlType.ListItem','ControlType.TreeItem','ControlType.CheckBox',
  'ControlType.RadioButton','ControlType.ComboBox','ControlType.Hyperlink','ControlType.Slider',
  'ControlType.SplitButton','ControlType.DataItem'
)
$res = New-Object System.Collections.Generic.List[object]
for ($i = 0; $i -lt $all.Count -and $res.Count -lt $Limit; $i++) {
  $el = $all.Item($i)
  $cur = $el.Current
  if ($cur.IsOffscreen) { continue }
  $ct = $cur.ControlType.ProgrammaticName
  if ($allowed -notcontains $ct) { continue }
  $rect = $cur.BoundingRectangle
  if ([double]::IsInfinity($rect.Width) -or [double]::IsNaN($rect.Width) -or $rect.Width -lt 4 -or $rect.Height -lt 4) { continue }
  $name = [string]$cur.Name
  $aid = [string]$cur.AutomationId
  if ([string]::IsNullOrWhiteSpace($name) -and [string]::IsNullOrWhiteSpace($aid) -and $ct -ne 'ControlType.Edit' -and $ct -ne 'ControlType.Document') { continue }
  $val = ''
  $vp = $null
  if ($el.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$vp)) {
    $val = [string]$vp.Current.Value
    if ($val.Length -gt 120) { $val = $val.Substring(0, 120) }
  }
  $res.Add([PSCustomObject]@{
    name = $name
    control_type = $ct.Replace('ControlType.', '')
    automation_id = $aid
    value = $val
    enabled = [bool]$cur.IsEnabled
    screen_x = [int][Math]::Round($rect.X)
    screen_y = [int][Math]::Round($rect.Y)
    screen_w = [int][Math]::Round($rect.Width)
    screen_h = [int][Math]::Round($rect.Height)
  })
}
if ($res.Count -eq 0) { Write-Output '[]' } else { $res | ConvertTo-Json -Compress -Depth 3 }
"#;
        let _ = std::fs::write(&script_path, ps_code);
        let hwnd_str = hwnd.unwrap_or(0).to_string();
        let lim_str = max_items.clamp(10, 140).to_string();
        let out = crate::util::run_capture(
            Path::new("powershell.exe"),
            &[
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &script_path.to_string_lossy(),
                "-Hwnd",
                &hwnd_str,
                "-Limit",
                &lim_str,
            ],
            None,
            Duration::from_secs(9),
        )
        .unwrap_or_else(|| "[]".into());
        let trimmed = out.trim();
        let parsed: Value = serde_json::from_str(if trimmed.is_empty() { "[]" } else { trimmed }).unwrap_or(json!([]));
        let arr: Vec<Value> = match parsed {
            Value::Array(a) => a,
            Value::Object(o) => vec![Value::Object(o)],
            _ => vec![],
        };
        let mut els = Vec::with_capacity(arr.len());
        for (i, item) in arr.into_iter().enumerate() {
            let sx = item["screen_x"].as_i64().unwrap_or(0) as i32;
            let sy = item["screen_y"].as_i64().unwrap_or(0) as i32;
            let sw = item["screen_w"].as_i64().unwrap_or(0) as i32;
            let sh = item["screen_h"].as_i64().unwrap_or(0) as i32;
            els.push(UiElement {
                id: i + 1,
                name: item["name"].as_str().unwrap_or("").to_string(),
                control_type: item["control_type"].as_str().unwrap_or("").to_string(),
                automation_id: item["automation_id"].as_str().unwrap_or("").to_string(),
                value: item["value"].as_str().unwrap_or("").to_string(),
                enabled: item["enabled"].as_bool().unwrap_or(true),
                screen_x: sx,
                screen_y: sy,
                screen_w: sw,
                screen_h: sh,
                x: sx + sw / 2,
                y: sy + sh / 2,
                width: sw,
                height: sh,
            });
        }
        Ok(els)
    }
}

// ---------------------------------------------------------------------------------------------
// macOS native Computer Use implementation (CoreGraphics + Accessibility + screencapture + JXA)
// ---------------------------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::io::{Cursor, Write};
    use std::process::Stdio;

    #[derive(Debug, Clone, Serialize)]
    pub struct MonitorInfo {
        pub index: usize,
        pub x: i32,
        pub y: i32,
        pub width: i32,
        pub height: i32,
        pub primary: bool,
    }

    #[derive(Debug, Clone, Serialize)]
    pub struct WinInfo {
        pub hwnd: i64,
        pub title: String,
        pub process: String,
        pub pid: u32,
        pub x: i32,
        pub y: i32,
        pub width: i32,
        pub height: i32,
        pub minimized: bool,
        pub maximized: bool,
        pub focused: bool,
    }

    fn run_jxa(script: &str, envs: &[(&str, &str)], timeout: Duration) -> Result<String, String> {
        let mut cmd = command(Path::new("/usr/bin/osascript"));
        cmd.args(["-l", "JavaScript", "-e", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| format!("Could not run osascript: {}", e))?;
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if started.elapsed() > timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("macOS automation timed out (check System Settings → Privacy & Security → Accessibility).".into());
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(format!("osascript wait failed: {}", e)),
            }
        };
        let mut out = String::new();
        let mut err = String::new();
        if let Some(mut s) = child.stdout.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut out);
        }
        if let Some(mut s) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut err);
        }
        if !status.success() {
            let msg = err.trim();
            if msg.contains("not allowed assistive access") || msg.contains("1002") || msg.contains("-1719") {
                return Err("macOS Accessibility permission required: open System Settings → Privacy & Security → Accessibility and enable Keystone.".into());
            }
            return Err(if msg.is_empty() {
                format!("macOS automation failed (exit {})", status.code().unwrap_or(-1))
            } else {
                truncate(msg, 280)
            });
        }
        Ok(out.trim().to_string())
    }

    pub fn list_monitors() -> Vec<MonitorInfo> {
        let js = r#"
ObjC.import('AppKit');
var screens = $.NSScreen.screens;
var count = screens.count;
var primaryH = count > 0 ? screens.objectAtIndex(0).frame.size.height : 0;
var out = [];
for (var i = 0; i < count; i++) {
  var f = screens.objectAtIndex(i).frame;
  var x = Math.round(f.origin.x);
  var y = Math.round(primaryH - (f.origin.y + f.size.height));
  out.push({ index: i, x: x, y: y, width: Math.round(f.size.width), height: Math.round(f.size.height), primary: i === 0 });
}
JSON.stringify(out);
"#;
        let Ok(raw) = run_jxa(js, &[], Duration::from_secs(4)) else {
            return vec![];
        };
        let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) else {
            return vec![];
        };
        arr.into_iter()
            .enumerate()
            .map(|(i, v)| MonitorInfo {
                index: v.get("index").and_then(|x| x.as_u64()).unwrap_or(i as u64) as usize,
                x: v.get("x").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                y: v.get("y").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                width: v.get("width").and_then(|x| x.as_i64()).unwrap_or(1440) as i32,
                height: v.get("height").and_then(|x| x.as_i64()).unwrap_or(900) as i32,
                primary: v.get("primary").and_then(|x| x.as_bool()).unwrap_or(i == 0),
            })
            .collect()
    }

    pub fn virtual_bounds() -> (i32, i32, i32, i32) {
        let mons = list_monitors();
        if mons.is_empty() {
            return (0, 0, 1440, 900);
        }
        let min_x = mons.iter().map(|m| m.x).min().unwrap_or(0);
        let min_y = mons.iter().map(|m| m.y).min().unwrap_or(0);
        let max_x = mons.iter().map(|m| m.x + m.width).max().unwrap_or(1440);
        let max_y = mons.iter().map(|m| m.y + m.height).max().unwrap_or(900);
        (min_x, min_y, (max_x - min_x).max(1), (max_y - min_y).max(1))
    }

    pub fn cursor_pos() -> (i32, i32) {
        let js = r#"
ObjC.import('CoreGraphics');
var ev = $.CGEventCreate(null);
var pt = $.CGEventGetLocation(ev);
JSON.stringify([Math.round(pt.x), Math.round(pt.y)]);
"#;
        if let Ok(raw) = run_jxa(js, &[], Duration::from_secs(3)) {
            if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&raw) {
                let x = a.first().and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let y = a.get(1).and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                return (x, y);
            }
        }
        (0, 0)
    }

    pub fn list_windows() -> Vec<WinInfo> {
        let js = r#"
ObjC.import('CoreGraphics');
ObjC.import('AppKit');
var front = $.NSWorkspace.sharedWorkspace.frontmostApplication;
var frontPid = front ? Number(front.processIdentifier) : -1;
var list = $.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly | $.kCGWindowListExcludeDesktopElements, $.kCGNullWindowID);
var count = list ? list.count : 0;
var out = [];
var firstFront = true;
for (var i = 0; i < count; i++) {
  var d = ObjC.deepUnwrap(list.objectAtIndex(i));
  if (!d) continue;
  if ((d.kCGWindowLayer || 0) !== 0) continue;
  var b = d.kCGWindowBounds || {};
  var w = Math.round(b.Width || 0), h = Math.round(b.Height || 0);
  if (w < 60 || h < 40) continue;
  var owner = String(d.kCGWindowOwnerName || '');
  var title = String(d.kCGWindowName || '');
  if (!owner && !title) continue;
  var pid = Number(d.kCGWindowOwnerPID || 0);
  var focused = pid === frontPid && firstFront;
  if (focused) firstFront = false;
  out.push({
    hwnd: Number(d.kCGWindowNumber || 0),
    title: title || owner,
    process: owner,
    pid: pid,
    x: Math.round(b.X || 0),
    y: Math.round(b.Y || 0),
    width: w,
    height: h,
    minimized: false,
    maximized: false,
    focused: focused
  });
}
JSON.stringify(out);
"#;
        let Ok(raw) = run_jxa(js, &[], Duration::from_secs(5)) else {
            return vec![];
        };
        let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) else {
            return vec![];
        };
        arr.into_iter()
            .map(|v| WinInfo {
                hwnd: v.get("hwnd").and_then(|x| x.as_i64()).unwrap_or(0),
                title: v.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                process: v.get("process").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                pid: v.get("pid").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                x: v.get("x").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                y: v.get("y").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                width: v.get("width").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                height: v.get("height").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                minimized: v.get("minimized").and_then(|x| x.as_bool()).unwrap_or(false),
                maximized: v.get("maximized").and_then(|x| x.as_bool()).unwrap_or(false),
                focused: v.get("focused").and_then(|x| x.as_bool()).unwrap_or(false),
            })
            .collect()
    }

    pub fn find_window(hwnd: Option<i64>, title_q: &str, proc_q: &str) -> Option<WinInfo> {
        let all = list_windows();
        if let Some(h) = hwnd {
            if let Some(w) = all.iter().find(|w| w.hwnd == h) {
                return Some(w.clone());
            }
        }
        let tq = title_q.trim().to_lowercase();
        let pq = proc_q.trim().to_lowercase();
        all.into_iter().find(|w| {
            let tok = tq.is_empty() || w.title.to_lowercase().contains(&tq) || w.process.to_lowercase().contains(&tq);
            let pok = pq.is_empty() || w.process.to_lowercase().contains(&pq);
            tok && pok && (!tq.is_empty() || !pq.is_empty())
        })
    }

    pub fn window_control(target: &WinInfo, op: &str, x: Option<i32>, y: Option<i32>, w: Option<i32>, h: Option<i32>) -> Result<(), String> {
        let js = r#"
ObjC.import('stdlib');
ObjC.import('AppKit');
var procName = $.getenv('KS_PROC') || '';
var op = $.getenv('KS_OP') || 'focus';
var se = Application('System Events');
var procs = se.applicationProcesses.whose({ name: procName });
if (procs.length === 0) throw new Error('Process not found: ' + procName);
var p = procs[0];
if (op === 'focus' || op === 'restore') {
  p.frontmost = true;
  if (p.windows.length > 0) {
    try { p.windows[0].attributes.byName('AXMinimized').value = false; } catch (_) {}
    try { p.windows[0].actions.byName('AXRaise').perform(); } catch (_) {}
  }
} else if (op === 'minimize') {
  if (p.windows.length > 0) p.windows[0].attributes.byName('AXMinimized').value = true;
} else if (op === 'maximize') {
  p.frontmost = true;
  if (p.windows.length > 0) {
    var f = $.NSScreen.mainScreen.visibleFrame;
    var h = $.NSScreen.screens.objectAtIndex(0).frame.size.height;
    p.windows[0].position = [Math.round(f.origin.x), Math.round(h - (f.origin.y + f.size.height))];
    p.windows[0].size = [Math.round(f.size.width), Math.round(f.size.height)];
  }
} else if (op === 'move_resize') {
  if (p.windows.length > 0) {
    var nx = $.getenv('KS_X'), ny = $.getenv('KS_Y'), nw = $.getenv('KS_W'), nh = $.getenv('KS_H');
    var curPos = p.windows[0].position();
    var curSz = p.windows[0].size();
    p.windows[0].position = [nx ? Number(nx) : curPos[0], ny ? Number(ny) : curPos[1]];
    p.windows[0].size = [nw ? Number(nw) : curSz[0], nh ? Number(nh) : curSz[1]];
  }
} else if (op === 'close') {
  if (p.windows.length > 0) {
    var btns = p.windows[0].buttons.whose({ subrole: 'AXCloseButton' });
    if (btns.length > 0) btns[0].click();
  }
}
'ok';
"#;
        let xs = x.map(|v| v.to_string()).unwrap_or_default();
        let ys = y.map(|v| v.to_string()).unwrap_or_default();
        let ws = w.map(|v| v.to_string()).unwrap_or_default();
        let hs = h.map(|v| v.to_string()).unwrap_or_default();
        let _ = run_jxa(
            js,
            &[
                ("KS_PROC", &target.process),
                ("KS_OP", op),
                ("KS_X", &xs),
                ("KS_Y", &ys),
                ("KS_W", &ws),
                ("KS_H", &hs),
            ],
            Duration::from_secs(5),
        )?;
        Ok(())
    }

    pub fn decode_png_rgba(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
        let mut reader = decoder.read_info().map_err(|e| format!("Failed decoding macOS PNG: {}", e))?;
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
        let info = reader.next_frame(&mut buf).map_err(|e| format!("Failed reading PNG frame: {}", e))?;
        let raw = &buf[..info.buffer_size()];
        let rgba = match info.color_type {
            png::ColorType::Rgba => raw.to_vec(),
            png::ColorType::Rgb => {
                let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
                for px in raw.chunks_exact(3) {
                    out.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                out
            }
            png::ColorType::GrayscaleAlpha => {
                let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
                for px in raw.chunks_exact(2) {
                    out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                }
                out
            }
            png::ColorType::Grayscale => {
                let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
                for &g in raw {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
                out
            }
            _ => return Err("Unsupported PNG color format from screencapture".into()),
        };
        Ok((rgba, info.width, info.height))
    }

    pub fn capture_rect_rgba(ox: i32, oy: i32, sw: i32, sh: i32, window_id: Option<i64>) -> Result<(Vec<u8>, u32, u32), String> {
        let tmp = std::env::temp_dir().join(format!("ks-mac-shot-{}.png", new_id("m")));
        let mut cmd = command(Path::new("/usr/sbin/screencapture"));
        cmd.args(["-x", "-t", "png"]);
        if let Some(wid) = window_id {
            cmd.args(["-o", "-l", &wid.to_string()]);
        } else {
            cmd.args(["-R", &format!("{},{},{},{}", ox, oy, sw.max(1), sh.max(1))]);
        }
        cmd.arg(&tmp).stdin(Stdio::null());
        let out = cmd.output().map_err(|e| format!("Could not run screencapture: {}", e))?;
        if !out.status.success() || !tmp.is_file() {
            let _ = std::fs::remove_file(&tmp);
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "macOS screen capture failed (grant Screen Recording permission in System Settings → Privacy & Security → Screen Recording). {}",
                truncate(err.trim(), 180)
            ));
        }
        let bytes = std::fs::read(&tmp).map_err(|e| format!("Could not read screenshot: {}", e))?;
        let _ = std::fs::remove_file(&tmp);
        decode_png_rgba(&bytes)
    }

    pub fn ax_inspect(process_name: Option<&str>, limit: usize) -> Result<Vec<UiElement>, String> {
        let js = r#"
ObjC.import('stdlib');
var targetProc = $.getenv('KS_PROC') || '';
var limit = Math.max(10, Math.min(140, Number($.getenv('KS_LIMIT') || '80')));
var se = Application('System Events');
var proc = null;
if (targetProc) {
  var list = se.applicationProcesses.whose({ name: targetProc });
  if (list.length > 0) proc = list[0];
}
if (!proc) {
  var fl = se.applicationProcesses.whose({ frontmost: true });
  if (fl.length > 0) proc = fl[0];
}
if (!proc || proc.windows.length === 0) { '[]'; } else {
  var keep = { AXButton:1, AXTextField:1, AXTextArea:1, AXCheckBox:1, AXRadioButton:1, AXPopUpButton:1, AXComboBox:1, AXMenuButton:1, AXTab:1, AXLink:1, AXSlider:1, AXMenuItem:1, AXCell:1, AXRow:1 };
  var out = [];
  var root = proc.windows[0];
  var els = [];
  try { els = root.entireContents(); } catch (_) { els = []; }
  for (var i = 0; i < els.length && out.length < limit; i++) {
    try {
      var el = els[i];
      var role = String(el.role() || '');
      if (!keep[role]) continue;
      var pos = el.position();
      var sz = el.size();
      var w = Math.round(sz[0] || 0), h = Math.round(sz[1] || 0);
      if (w < 6 || h < 6) continue;
      var name = '';
      try { name = String(el.title() || ''); } catch (_) {}
      if (!name) try { name = String(el.description() || ''); } catch (_) {}
      if (!name) try { name = String(el.name() || ''); } catch (_) {}
      var val = '';
      try { var v = el.value(); if (v !== null && v !== undefined && typeof v !== 'object') val = String(v).slice(0, 120); } catch (_) {}
      var aid = '';
      try { aid = String(el.attributes.byName('AXIdentifier').value() || ''); } catch (_) {}
      var enabled = true;
      try { enabled = Boolean(el.enabled()); } catch (_) {}
      var sx = Math.round(pos[0] || 0), sy = Math.round(pos[1] || 0);
      out.push({
        id: out.length + 1,
        name: name.slice(0, 120),
        control_type: role.replace(/^AX/, ''),
        automation_id: aid.slice(0, 80),
        value: val,
        enabled: enabled,
        screen_x: sx,
        screen_y: sy,
        screen_w: w,
        screen_h: h,
        x: sx + Math.round(w / 2),
        y: sy + Math.round(h / 2),
        width: w,
        height: h
      });
    } catch (_) {}
  }
  JSON.stringify(out);
}
"#;
        let raw = run_jxa(
            js,
            &[("KS_PROC", process_name.unwrap_or("")), ("KS_LIMIT", &limit.to_string())],
            Duration::from_secs(8),
        )?;
        let els: Vec<UiElement> = serde_json::from_str(&raw).unwrap_or_default();
        Ok(els)
    }

    pub fn mouse_event(kind: &str, x: i32, y: i32, button: &str, clicks: i64, dx: i32, dy: i32, to_x: i32, to_y: i32) -> Result<(), String> {
        let js = r#"
ObjC.import('stdlib');
ObjC.import('CoreGraphics');
var kind = $.getenv('KS_KIND') || 'click';
var x = Number($.getenv('KS_X') || '0');
var y = Number($.getenv('KS_Y') || '0');
var btn = $.getenv('KS_BTN') || 'left';
var clicks = Math.max(1, Math.min(3, Number($.getenv('KS_CLICKS') || '1')));
var dx = Number($.getenv('KS_DX') || '0');
var dy = Number($.getenv('KS_DY') || '0');
var x2 = Number($.getenv('KS_X2') || '0');
var y2 = Number($.getenv('KS_Y2') || '0');

function post(ev) { $.CGEventPost($.kCGHIDEventTap, ev); }
function pt(px, py) { return $.CGPointMake(px, py); }

if (kind === 'move') {
  post($.CGEventCreateMouseEvent(null, $.kCGEventMouseMoved, pt(x, y), $.kCGMouseButtonLeft));
} else if (kind === 'scroll') {
  post($.CGEventCreateMouseEvent(null, $.kCGEventMouseMoved, pt(x, y), $.kCGMouseButtonLeft));
  var stepsY = Math.round(-dy / 24);
  var stepsX = Math.round(-dx / 24);
  var sev = $.CGEventCreateScrollWheelEvent(null, $.kCGScrollEventUnitLine, 2, stepsY, stepsX);
  post(sev);
} else if (kind === 'drag') {
  var downT = btn === 'right' ? $.kCGEventRightMouseDown : $.kCGEventLeftMouseDown;
  var dragT = btn === 'right' ? $.kCGEventRightMouseDragged : $.kCGEventLeftMouseDragged;
  var upT = btn === 'right' ? $.kCGEventRightMouseUp : $.kCGEventLeftMouseUp;
  var bCode = btn === 'right' ? $.kCGMouseButtonRight : $.kCGMouseButtonLeft;
  post($.CGEventCreateMouseEvent(null, $.kCGEventMouseMoved, pt(x, y), bCode));
  delay(0.02);
  post($.CGEventCreateMouseEvent(null, downT, pt(x, y), bCode));
  var steps = 16;
  for (var i = 1; i <= steps; i++) {
    var t = i / steps;
    post($.CGEventCreateMouseEvent(null, dragT, pt(x + (x2 - x) * t, y + (y2 - y) * t), bCode));
    delay(0.015);
  }
  post($.CGEventCreateMouseEvent(null, upT, pt(x2, y2), bCode));
} else {
  var downT = btn === 'right' ? $.kCGEventRightMouseDown : (btn === 'middle' ? $.kCGEventOtherMouseDown : $.kCGEventLeftMouseDown);
  var upT = btn === 'right' ? $.kCGEventRightMouseUp : (btn === 'middle' ? $.kCGEventOtherMouseUp : $.kCGEventLeftMouseUp);
  var bCode = btn === 'right' ? $.kCGMouseButtonRight : (btn === 'middle' ? $.kCGMouseButtonCenter : $.kCGMouseButtonLeft);
  post($.CGEventCreateMouseEvent(null, $.kCGEventMouseMoved, pt(x, y), bCode));
  delay(0.015);
  for (var c = 1; c <= clicks; c++) {
    var d = $.CGEventCreateMouseEvent(null, downT, pt(x, y), bCode);
    $.CGEventSetIntegerValueField(d, $.kCGMouseEventClickState, c);
    post(d);
    delay(0.018);
    var u = $.CGEventCreateMouseEvent(null, upT, pt(x, y), bCode);
    $.CGEventSetIntegerValueField(u, $.kCGMouseEventClickState, c);
    post(u);
    if (c < clicks) delay(0.04);
  }
}
'ok';
"#;
        let _ = run_jxa(
            js,
            &[
                ("KS_KIND", kind),
                ("KS_X", &x.to_string()),
                ("KS_Y", &y.to_string()),
                ("KS_BTN", button),
                ("KS_CLICKS", &clicks.to_string()),
                ("KS_DX", &dx.to_string()),
                ("KS_DY", &dy.to_string()),
                ("KS_X2", &to_x.to_string()),
                ("KS_Y2", &to_y.to_string()),
            ],
            Duration::from_secs(6),
        )?;
        Ok(())
    }

    pub fn press_chord(chord: &str) -> Result<(), String> {
        let js = r#"
ObjC.import('stdlib');
var raw = ($.getenv('KS_CHORD') || '').trim();
var parts = raw === '+' ? ['+'] : raw.split('+').map(function(s){ return s.trim(); }).filter(Boolean);
var key = parts.pop() || '';
var mods = [];
parts.forEach(function(m){
  var l = m.toLowerCase();
  if (l === 'cmd' || l === 'command' || l === 'meta' || l === 'super' || l === 'win') mods.push('command down');
  else if (l === 'ctrl' || l === 'control') mods.push('control down');
  else if (l === 'alt' || l === 'opt' || l === 'option') mods.push('option down');
  else if (l === 'shift') mods.push('shift down');
});
var codes = {
  enter: 36, return: 36, tab: 48, space: 49, backspace: 51, delete: 117, del: 117, escape: 53, esc: 53,
  left: 123, arrowleft: 123, right: 124, arrowright: 124, down: 125, arrowdown: 125, up: 126, arrowup: 126,
  home: 115, end: 119, pageup: 116, pagedown: 121,
  f1: 122, f2: 120, f3: 99, f4: 118, f5: 96, f6: 97, f7: 98, f8: 100, f9: 101, f10: 109, f11: 103, f12: 111
};
var se = Application('System Events');
var opts = mods.length ? { using: mods } : {};
var kl = key.toLowerCase();
if (codes[kl] !== undefined) {
  se.keyCode(codes[kl], opts);
} else if (key.length > 0) {
  se.keystroke(key.length === 1 ? key.toLowerCase() : key, opts);
}
'ok';
"#;
        let _ = run_jxa(js, &[("KS_CHORD", chord)], Duration::from_secs(4))?;
        Ok(())
    }

    pub fn type_text(text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        // Use clipboard paste for multi-line, long, or non-ASCII text so Unicode never drops on macOS.
        if text.len() > 80 || !text.is_ascii() || text.contains('\n') {
            let prev = clipboard_get().ok();
            clipboard_set(text)?;
            std::thread::sleep(Duration::from_millis(25));
            press_chord("cmd+v")?;
            std::thread::sleep(Duration::from_millis(45));
            if let Some(old) = prev {
                let _ = clipboard_set(&old);
            }
            return Ok(());
        }
        let js = r#"
ObjC.import('stdlib');
var txt = $.getenv('KS_TEXT') || '';
Application('System Events').keystroke(txt);
'ok';
"#;
        let _ = run_jxa(js, &[("KS_TEXT", text)], Duration::from_secs(5))?;
        Ok(())
    }

    pub fn clipboard_get() -> Result<String, String> {
        let out = command(Path::new("/usr/bin/pbpaste"))
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("pbpaste failed: {}", e))?;
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    pub fn clipboard_set(text: &str) -> Result<(), String> {
        let mut child = command(Path::new("/usr/bin/pbcopy"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("pbcopy failed: {}", e))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        }
        let st = child.wait().map_err(|e| e.to_string())?;
        if !st.success() {
            return Err("pbcopy exited with an error".into());
        }
        Ok(())
    }
}

#[cfg(windows)]
fn list_monitors() -> Value {
    json!(win::list_monitors())
}

#[cfg(target_os = "macos")]
fn list_monitors() -> Value {
    json!(macos::list_monitors())
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn list_monitors() -> Value {
    json!([])
}

// ---------------------------------------------------------------------------------------------
// High-level actions
// ---------------------------------------------------------------------------------------------

fn capture_screenshot(eng: &Engine, params: &Value, include_base64: bool) -> Result<Value, String> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (eng, params, include_base64);
        return Err("Native desktop Computer Use is supported on Windows and macOS.".into());
    }
    #[cfg(target_os = "macos")]
    {
        let monitors = macos::list_monitors();
        let window_title = str_arg(params, "window_title");
        let hwnd_arg = i64_arg(params, "hwnd");
        let mut target_wid: Option<i64> = None;
        let mut target_window_info: Option<macos::WinInfo> = None;

        let (ox, oy, sw, sh) = if let Some(reg) = params.get("region").and_then(|x| x.as_object()) {
            let rx = reg.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let ry = reg.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let rw = reg.get("width").and_then(|v| v.as_i64()).unwrap_or(800).max(32) as i32;
            let rh = reg.get("height").and_then(|v| v.as_i64()).unwrap_or(600).max(32) as i32;
            (rx, ry, rw, rh)
        } else if !window_title.is_empty() || hwnd_arg.is_some() {
            let winfo = macos::find_window(hwnd_arg, window_title, "")
                .ok_or_else(|| format!("No visible macOS window matched '{}'.", window_title))?;
            target_wid = Some(winfo.hwnd);
            let coords = (winfo.x, winfo.y, winfo.width.max(32), winfo.height.max(32));
            target_window_info = Some(winfo);
            coords
        } else if str_arg(params, "monitor").eq_ignore_ascii_case("all") {
            macos::virtual_bounds()
        } else {
            let idx = i64_arg(params, "monitor").unwrap_or(0).max(0) as usize;
            if let Some(m) = monitors.get(idx).or_else(|| monitors.first()) {
                (m.x, m.y, m.width, m.height)
            } else {
                macos::virtual_bounds()
            }
        };

        let (raw_rgba, raw_w, raw_h) = macos::capture_rect_rgba(ox, oy, sw, sh, target_wid)?;
        let max_w = i64_arg(params, "max_width").unwrap_or(1280).clamp(320, 3840) as u32;
        let full_res = bool_arg(params, "full_res", false);
        let (dw, dh) = if !full_res && raw_w > max_w {
            let ratio = max_w as f64 / raw_w as f64;
            (max_w, ((raw_h as f64 * ratio).round() as u32).max(1))
        } else {
            (raw_w, raw_h)
        };
        let mut rgba = downscale_rgba(&raw_rgba, raw_w, raw_h, dw, dh);
        let scale_x = sw as f64 / dw.max(1) as f64;
        let scale_y = sh as f64 / dh.max(1) as f64;

        let id = new_id("shot");
        let filename = format!("{}.png", id);
        let shot_url = format!("/api/computer/shot/{}", filename);

        let tr = ShotTransform {
            origin_x: ox,
            origin_y: oy,
            screen_width: sw,
            screen_height: sh,
            image_width: dw,
            image_height: dh,
            scale_x,
            scale_y,
            captured_at: now_ms(),
            shot_file: filename.clone(),
            shot_url: shot_url.clone(),
        };

        let mut elements_out: Option<Vec<UiElement>> = None;
        if bool_arg(params, "annotate", false) {
            let proc_name = target_window_info.as_ref().map(|w| w.process.as_str());
            let mut els = macos::ax_inspect(proc_name, 75).unwrap_or_default();
            for el in &mut els {
                let (cx, cy) = tr.screen_to_image(el.screen_x + el.screen_w / 2, el.screen_y + el.screen_h / 2);
                el.x = cx;
                el.y = cy;
                el.width = ((el.screen_w as f64) / scale_x).round() as i32;
                el.height = ((el.screen_h as f64) / scale_y).round() as i32;
            }
            draw_som_annotations(&mut rgba, dw, dh, &els, &tr);
            eng.computer.set_last_elements(els.clone());
            elements_out = Some(els);
        }

        if bool_arg(params, "grid", false) {
            draw_grid_overlay(&mut rgba, dw, dh);
        }

        let (cur_sx, cur_sy) = macos::cursor_pos();
        let (cur_ix, cur_iy) = tr.screen_to_image(cur_sx, cur_sy);
        if bool_arg(params, "cursor", true) {
            draw_cursor_crosshair(&mut rgba, dw, dh, cur_ix, cur_iy);
        }

        let png_bytes = encode_rgba_png(&rgba, dw, dh)?;
        let out_path = shots_dir(&eng.data_dir).join(&filename);
        std::fs::write(&out_path, &png_bytes).map_err(|e| format!("Failed saving screenshot: {}", e))?;
        eng.computer.set_last_shot(tr);

        let active_win = target_window_info.or_else(|| macos::list_windows().into_iter().find(|w| w.focused));
        let mut res = json!({
            "ok": true,
            "path": out_path.to_string_lossy(),
            "url": shot_url,
            "mime": "image/png",
            "bytes": png_bytes.len(),
            "width": dw,
            "height": dh,
            "screen_x": ox,
            "screen_y": oy,
            "screen_width": sw,
            "screen_height": sh,
            "scale_x": scale_x,
            "scale_y": scale_y,
            "coord_space_hint": "Pass (x, y) in this image's pixel coordinates (0..width, 0..height) to desktop_mouse; Keystone scales them automatically.",
            "cursor_mode": cursor_mode(eng),
            "cursor": { "x": cur_ix, "y": cur_iy, "screen_x": cur_sx, "screen_y": cur_sy },
            "active_window": active_win,
            "monitors": monitors,
        });
        if let Some(els) = elements_out {
            res["elements"] = json!(els);
        }
        if include_base64 {
            res["base64"] = json!(encode_base64(&png_bytes));
        }
        Ok(res)
    }
    #[cfg(windows)]
    {
        win::init_dpi();
        let monitors = win::list_monitors();
        let window_title = str_arg(params, "window_title");
        let hwnd_arg = i64_arg(params, "hwnd");
        let mut target_hwnd: Option<win::HWND> = None;
        let mut target_window_info: Option<win::WinInfo> = None;

        let (ox, oy, sw, sh) = if let Some(reg) = params.get("region").and_then(|x| x.as_object()) {
            let rx = reg.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let ry = reg.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let rw = reg.get("width").and_then(|v| v.as_i64()).unwrap_or(800).max(32) as i32;
            let rh = reg.get("height").and_then(|v| v.as_i64()).unwrap_or(600).max(32) as i32;
            (rx, ry, rw, rh)
        } else if !window_title.is_empty() || hwnd_arg.is_some() {
            let winfo = win::find_window(hwnd_arg, window_title, "")
                .ok_or_else(|| format!("No visible window matched '{}'.", window_title))?;
            if winfo.minimized {
                win::window_control(winfo.hwnd as win::HWND, "restore", None, None, None, None)?;
                std::thread::sleep(Duration::from_millis(180));
            }
            target_hwnd = Some(winfo.hwnd as win::HWND);
            let coords = (winfo.x, winfo.y, winfo.width, winfo.height);
            target_window_info = Some(winfo);
            coords
        } else if str_arg(params, "monitor").eq_ignore_ascii_case("all") {
            let vb = win::virtual_bounds();
            (vb.left, vb.top, vb.right - vb.left, vb.bottom - vb.top)
        } else {
            let idx = i64_arg(params, "monitor").unwrap_or(0).max(0) as usize;
            if let Some(m) = monitors.get(idx).or_else(|| monitors.first()) {
                (m.x, m.y, m.width, m.height)
            } else {
                let vb = win::virtual_bounds();
                (vb.left, vb.top, vb.right - vb.left, vb.bottom - vb.top)
            }
        };

        let raw_rgba = win::capture_rect_rgba(ox, oy, sw, sh, target_hwnd)?;
        let max_w = i64_arg(params, "max_width").unwrap_or(1280).clamp(320, 3840) as u32;
        let full_res = bool_arg(params, "full_res", false);
        let (dw, dh) = if !full_res && sw as u32 > max_w {
            let ratio = max_w as f64 / sw as f64;
            (max_w, ((sh as f64 * ratio).round() as u32).max(1))
        } else {
            (sw as u32, sh as u32)
        };
        let mut rgba = downscale_rgba(&raw_rgba, sw as u32, sh as u32, dw, dh);
        let scale_x = sw as f64 / dw as f64;
        let scale_y = sh as f64 / dh as f64;

        let id = new_id("shot");
        let filename = format!("{}.png", id);
        let shot_url = format!("/api/computer/shot/{}", filename);

        let tr = ShotTransform {
            origin_x: ox,
            origin_y: oy,
            screen_width: sw,
            screen_height: sh,
            image_width: dw,
            image_height: dh,
            scale_x,
            scale_y,
            captured_at: now_ms(),
            shot_file: filename.clone(),
            shot_url: shot_url.clone(),
        };

        let mut elements_out: Option<Vec<UiElement>> = None;
        if bool_arg(params, "annotate", false) {
            let uia_hwnd = target_hwnd.map(|h| h as i64).or_else(|| {
                win::list_windows().into_iter().find(|w| w.focused).map(|w| w.hwnd)
            });
            let mut els = win::uia_inspect(&eng.data_dir, uia_hwnd, 75).unwrap_or_default();
            for el in &mut els {
                let (cx, cy) = tr.screen_to_image(el.screen_x + el.screen_w / 2, el.screen_y + el.screen_h / 2);
                el.x = cx;
                el.y = cy;
                el.width = ((el.screen_w as f64) / scale_x).round() as i32;
                el.height = ((el.screen_h as f64) / scale_y).round() as i32;
            }
            draw_som_annotations(&mut rgba, dw, dh, &els, &tr);
            eng.computer.set_last_elements(els.clone());
            elements_out = Some(els);
        }

        if bool_arg(params, "grid", false) {
            draw_grid_overlay(&mut rgba, dw, dh);
        }

        let mode = cursor_mode(eng);
        let (cur_sx, cur_sy) = if mode != "shared" {
            eng.computer.agent_cursor().unwrap_or_else(win::cursor_pos)
        } else {
            win::cursor_pos()
        };
        let (cur_ix, cur_iy) = tr.screen_to_image(cur_sx, cur_sy);
        if bool_arg(params, "cursor", true) {
            draw_cursor_crosshair(&mut rgba, dw, dh, cur_ix, cur_iy);
        }

        let png_bytes = encode_rgba_png(&rgba, dw, dh)?;
        let out_path = shots_dir(&eng.data_dir).join(&filename);
        std::fs::write(&out_path, &png_bytes).map_err(|e| format!("Failed saving screenshot: {}", e))?;
        prune_old_shots(&eng.data_dir);
        eng.computer.set_last_shot(tr.clone());

        let active_win = target_window_info.or_else(|| win::list_windows().into_iter().find(|w| w.focused));
        let mut res = json!({
            "ok": true,
            "path": out_path.to_string_lossy(),
            "url": shot_url,
            "mime": "image/png",
            "bytes": png_bytes.len(),
            "width": dw,
            "height": dh,
            "screen_x": ox,
            "screen_y": oy,
            "screen_width": sw,
            "screen_height": sh,
            "scale_x": scale_x,
            "scale_y": scale_y,
            "coord_space_hint": "Pass (x, y) in this image's pixel coordinates (0..width, 0..height) to desktop_mouse; Keystone scales them automatically.",
            "cursor_mode": mode,
            "cursor": { "x": cur_ix, "y": cur_iy, "screen_x": cur_sx, "screen_y": cur_sy },
            "active_window": active_win,
            "monitors": monitors,
        });
        if let Some(els) = elements_out {
            res["elements"] = json!(els);
        }
        if include_base64 {
            res["base64"] = json!(encode_base64(&png_bytes));
        }
        Ok(res)
    }
}

fn resolve_coords(eng: &Engine, params: &Value, x_key: &str, y_key: &str) -> Result<(i32, i32), String> {
    let x = f64_arg(params, x_key).ok_or_else(|| format!("{} coordinate is required.", x_key))?;
    let y = f64_arg(params, y_key).ok_or_else(|| format!("{} coordinate is required.", y_key))?;
    let space = str_arg(params, "coord_space");
    if space.eq_ignore_ascii_case("screen") {
        return Ok((x.round() as i32, y.round() as i32));
    }
    if let Some(tr) = eng.computer.last_shot() {
        Ok(tr.image_to_screen(x, y))
    } else {
        Ok((x.round() as i32, y.round() as i32))
    }
}

fn mouse_action(eng: &Engine, params: &Value) -> Result<Value, String> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (eng, params);
        return Err("Mouse control is supported on Windows and macOS.".into());
    }
    #[cfg(target_os = "macos")]
    {
        let kind_owned = str_arg(params, "action").to_ascii_lowercase();
        let kind = match kind_owned.as_str() {
            "" => "click",
            k => k,
        };
        if kind == "drag" {
            let (sx1, sy1) = if f64_arg(params, "from_x").is_some() {
                resolve_coords(eng, params, "from_x", "from_y")?
            } else {
                resolve_coords(eng, params, "x", "y")?
            };
            let (sx2, sy2) = resolve_coords(eng, params, "to_x", "to_y")?;
            let button = match str_arg(params, "button") { "" => "left", b => b };
            macos::mouse_event("drag", sx1, sy1, button, 1, 0, 0, sx2, sy2)?;
            eng.computer.set_agent_cursor(sx2, sy2);
            return Ok(json!({ "ok": true, "action": "drag", "from": [sx1, sy1], "to": [sx2, sy2], "delivery": "macos_cgevent" }));
        }
        let (cx, cy) = if f64_arg(params, "x").is_some() && f64_arg(params, "y").is_some() {
            resolve_coords(eng, params, "x", "y")?
        } else {
            eng.computer.agent_cursor().unwrap_or_else(macos::cursor_pos)
        };
        eng.computer.set_agent_cursor(cx, cy);
        if kind == "move" {
            macos::mouse_event("move", cx, cy, "left", 1, 0, 0, 0, 0)?;
            return Ok(json!({ "ok": true, "action": "move", "screen_x": cx, "screen_y": cy, "delivery": "macos_cgevent" }));
        }
        if kind == "scroll" {
            let dx = i64_arg(params, "delta_x").unwrap_or(0) as i32;
            let dy = i64_arg(params, "delta_y").unwrap_or(360) as i32;
            macos::mouse_event("scroll", cx, cy, "left", 1, dx, dy, 0, 0)?;
            return Ok(json!({ "ok": true, "action": "scroll", "screen_x": cx, "screen_y": cy, "delta_x": dx, "delta_y": dy, "delivery": "macos_cgevent" }));
        }
        let (button, clicks) = match kind {
            "click" => (match str_arg(params, "button") { "" => "left", b => b }, i64_arg(params, "click_count").unwrap_or(1).clamp(1, 3)),
            "double_click" => ("left", 2),
            "triple_click" => ("left", 3),
            "right_click" => ("right", 1),
            "middle_click" => ("middle", 1),
            other => return Err(format!("Unsupported mouse action: {}", other)),
        };
        macos::mouse_event("click", cx, cy, button, clicks, 0, 0, 0, 0)?;
        Ok(json!({ "ok": true, "action": kind, "button": button, "clicks": clicks, "screen_x": cx, "screen_y": cy, "delivery": "macos_cgevent" }))
    }
    #[cfg(windows)]
    {
        win::init_dpi();
        let kind_owned = str_arg(params, "action").to_ascii_lowercase();
        let kind = match kind_owned.as_str() {
            "" => "click",
            k => k,
        };
        let mods: Vec<String> = params
            .get("modifiers")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();

        let mode = cursor_mode(eng);
        let shared_os = mode == "shared";
        let show_overlay = cursor_overlay_enabled(eng) || !shared_os;

        if kind == "drag" {
            let (sx1, sy1) = if f64_arg(params, "from_x").is_some() {
                resolve_coords(eng, params, "from_x", "from_y")?
            } else {
                resolve_coords(eng, params, "x", "y")?
            };
            let (sx2, sy2) = resolve_coords(eng, params, "to_x", "to_y")?;
            let button = match str_arg(params, "button") {
                "" => "left",
                b => b,
            };
            let drag_dur = i64_arg(params, "duration_ms")
                .map(|m| m.clamp(120, 2500) as u64)
                .or_else(|| i64_arg(params, "steps").map(|s| (s.clamp(4, 60) as u64) * 14));
            if mode == "strict" {
                win::animate_cursor_to(eng, sx1, sy1, true, None, false)?;
                std::thread::sleep(Duration::from_millis(20));
                win::bg_drag(eng, sx1, sy1, sx2, sy2, button, drag_dur.unwrap_or(320))?;
                return Ok(json!({ "ok": true, "action": "drag", "from": [sx1, sy1], "to": [sx2, sy2], "delivery": "background_postmessage" }));
            }
            // In independent mode, glide ONLY the orange agent cursor to the start point, then
            // save & restore the user's real OS mouse around the hardware drag so it snaps back.
            let saved_user_cursor = if !shared_os { Some(win::cursor_pos()) } else { None };
            win::animate_cursor_to(eng, sx1, sy1, true, None, shared_os)?;
            if !shared_os {
                win::move_cursor(sx1, sy1);
            }
            std::thread::sleep(Duration::from_millis(24));
            win::hold_modifiers(&mods, true);
            win::mouse_button(button, true);
            if show_overlay {
                win::overlay_set_pressed(true);
            }
            std::thread::sleep(Duration::from_millis(24));
            let drag_res = win::animate_cursor_to(eng, sx2, sy2, false, drag_dur, true);
            win::mouse_button(button, false);
            win::hold_modifiers(&mods, false);
            if let Some((ux, uy)) = saved_user_cursor {
                win::move_cursor(ux, uy);
            }
            if show_overlay {
                win::overlay_set_pressed(false);
                if drag_res.is_ok() {
                    win::overlay_pulse(sx2, sy2, button, false);
                }
            }
            drag_res?;
            return Ok(json!({
                "ok": true,
                "action": "drag",
                "from": [sx1, sy1],
                "to": [sx2, sy2],
                "delivery": if shared_os { "shared_sendinput" } else { "independent_restore" },
            }));
        }

        let dur_override = i64_arg(params, "duration_ms").map(|m| m.clamp(0, 2500) as u64);
        let target_xy = if f64_arg(params, "x").is_some() && f64_arg(params, "y").is_some() {
            let (sx, sy) = resolve_coords(eng, params, "x", "y")?;
            win::animate_cursor_to(eng, sx, sy, true, dur_override, shared_os)?;
            std::thread::sleep(Duration::from_millis(14));
            Some((sx, sy))
        } else {
            None
        };

        let cur_agent_xy = || {
            target_xy
                .or_else(|| if !shared_os { eng.computer.agent_cursor() } else { None })
                .unwrap_or_else(win::cursor_pos)
        };

        if kind == "move" {
            let (cx, cy) = cur_agent_xy();
            return Ok(json!({
                "ok": true,
                "action": "move",
                "screen_x": cx,
                "screen_y": cy,
                "delivery": if shared_os { "shared_sendinput" } else { "independent_overlay" },
            }));
        }
        if kind == "scroll" {
            let dx = i64_arg(params, "delta_x").unwrap_or(0) as i32;
            let dy = i64_arg(params, "delta_y").unwrap_or(360) as i32;
            let (cx, cy) = cur_agent_xy();
            if show_overlay {
                win::overlay_move(cx, cy, 0.0, (dy as f32 / 24.0).clamp(-14.0, 14.0));
            }
            let delivery = if !shared_os {
                if win::bg_scroll_at(cx, cy, dx, dy).is_ok() {
                    "background_postmessage"
                } else if mode == "strict" {
                    return Err("No scrollable window found under agent cursor in strict hands-off mode.".into());
                } else {
                    let (ux, uy) = win::cursor_pos();
                    win::move_cursor(cx, cy);
                    win::mouse_scroll(dx, dy);
                    win::move_cursor(ux, uy);
                    "micro_scroll_restore"
                }
            } else {
                win::mouse_scroll(dx, dy);
                "shared_sendinput"
            };
            return Ok(json!({ "ok": true, "action": "scroll", "screen_x": cx, "screen_y": cy, "delta_x": dx, "delta_y": dy, "delivery": delivery }));
        }

        let (button, clicks) = match kind {
            "click" => (match str_arg(params, "button") { "" => "left", b => b }, i64_arg(params, "click_count").unwrap_or(1).clamp(1, 3)),
            "double_click" => ("left", 2),
            "triple_click" => ("left", 3),
            "right_click" => ("right", 1),
            "middle_click" => ("middle", 1),
            "down" => {
                let b = match str_arg(params, "button") { "" => "left", b => b };
                if mode == "strict" {
                    let (cx, cy) = cur_agent_xy();
                    let _ = win::bg_click_at(cx, cy, b, 1);
                } else {
                    win::hold_modifiers(&mods, true);
                    win::mouse_button(b, true);
                }
                if show_overlay {
                    win::overlay_set_pressed(true);
                }
                return Ok(json!({ "ok": true, "action": "down", "button": b }));
            }
            "up" => {
                let b = match str_arg(params, "button") { "" => "left", b => b };
                if mode != "strict" {
                    win::mouse_button(b, false);
                    win::hold_modifiers(&mods, false);
                }
                if show_overlay {
                    win::overlay_set_pressed(false);
                }
                return Ok(json!({ "ok": true, "action": "up", "button": b }));
            }
            other => return Err(format!("Unsupported mouse action: {}", other)),
        };

        let (cx, cy) = cur_agent_xy();
        if show_overlay {
            win::overlay_pulse(cx, cy, button, clicks > 1);
        }

        let delivery = if shared_os {
            win::hold_modifiers(&mods, true);
            for c in 0..clicks {
                win::mouse_button(button, true);
                std::thread::sleep(Duration::from_millis(18));
                win::mouse_button(button, false);
                if c + 1 < clicks {
                    std::thread::sleep(Duration::from_millis(45));
                }
            }
            win::hold_modifiers(&mods, false);
            "shared_sendinput"
        } else if mode == "strict" {
            // Strictly hands-off: NEVER move the user's real OS mouse.
            if button == "left" && clicks == 1 && mods.is_empty() {
                let uia = win::uia_invoke_at(&eng.data_dir, cx, cy, "");
                if uia["handled"].as_bool().unwrap_or(false) {
                    "uia_pattern"
                } else {
                    win::bg_click_at(cx, cy, button, clicks)?;
                    "background_postmessage"
                }
            } else {
                win::bg_click_at(cx, cy, button, clicks)?;
                "background_postmessage"
            }
        } else {
            // Independent mode (default):
            // 1) Native Win32/WPF/WinUI windows without modifiers -> 100% hands-off PostMessageW!
            // 2) Chromium/Electron/DirectX or modifier chords -> atomic <20ms micro-click that
            //    immediately snaps the user's real cursor back so your mouse never wanders!
            let tw = win::target_hwnd_at(cx, cy);
            let can_bg = mods.is_empty() && tw.as_ref().map(|t| !t.is_chromium).unwrap_or(false);
            if can_bg && win::bg_click_at(cx, cy, button, clicks).is_ok() {
                "background_postmessage"
            } else {
                win::atomic_micro_click_and_restore(cx, cy, button, clicks, &mods);
                "micro_click_restore"
            }
        };
        Ok(json!({ "ok": true, "action": kind, "button": button, "clicks": clicks, "screen_x": cx, "screen_y": cy, "delivery": delivery }))
    }
}

fn type_action(eng: &Engine, params: &Value) -> Result<Value, String> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (eng, params);
        return Err("Keyboard typing is supported on Windows and macOS.".into());
    }
    #[cfg(target_os = "macos")]
    {
        let text = str_arg(params, "text");
        if text.is_empty() && !bool_arg(params, "clear", false) && !bool_arg(params, "submit", false) {
            return Err("text is required.".into());
        }
        if f64_arg(params, "x").is_some() && f64_arg(params, "y").is_some() {
            let (sx, sy) = resolve_coords(eng, params, "x", "y")?;
            macos::mouse_event("click", sx, sy, "left", 1, 0, 0, 0, 0)?;
            std::thread::sleep(Duration::from_millis(40));
        }
        if bool_arg(params, "clear", false) {
            macos::press_chord("cmd+a")?;
            std::thread::sleep(Duration::from_millis(25));
            macos::press_chord("backspace")?;
            std::thread::sleep(Duration::from_millis(25));
        }
        if !text.is_empty() {
            macos::type_text(text)?;
        }
        if bool_arg(params, "submit", false) {
            std::thread::sleep(Duration::from_millis(25));
            macos::press_chord("enter")?;
        }
        Ok(json!({ "ok": true, "typed_chars": text.chars().count(), "submitted": bool_arg(params, "submit", false) }))
    }
    #[cfg(windows)]
    {
        let text = str_arg(params, "text");
        if text.is_empty() && !bool_arg(params, "clear", false) && !bool_arg(params, "submit", false) {
            return Err("text is required.".into());
        }
        let mode = cursor_mode(eng);
        let shared_os = mode == "shared";
        let show_overlay = cursor_overlay_enabled(eng) || !shared_os;
        let mut bg_target_hwnd: Option<win::HWND> = None;

        if f64_arg(params, "x").is_some() && f64_arg(params, "y").is_some() {
            let (sx, sy) = resolve_coords(eng, params, "x", "y")?;
            win::animate_cursor_to(eng, sx, sy, true, None, shared_os)?;
            std::thread::sleep(Duration::from_millis(14));
            if show_overlay {
                win::overlay_pulse(sx, sy, "left", false);
            }
            // In independent/strict mode, try UIA ValuePattern completely in the background first!
            if !shared_os && !text.is_empty() && !bool_arg(params, "submit", false) {
                let uia = win::uia_invoke_at(&eng.data_dir, sx, sy, text);
                if uia["handled"].as_bool().unwrap_or(false) {
                    return Ok(json!({
                        "ok": true,
                        "typed_chars": text.chars().count(),
                        "submitted": false,
                        "delivery": "uia_value_pattern",
                    }));
                }
            }
            if mode == "strict" {
                if let Ok(tw) = win::bg_click_at(sx, sy, "left", 1) {
                    bg_target_hwnd = Some(tw.hwnd);
                }
            } else if !shared_os {
                win::atomic_micro_click_and_restore(sx, sy, "left", 1, &[]);
                std::thread::sleep(Duration::from_millis(28));
            } else {
                win::mouse_button("left", true);
                std::thread::sleep(Duration::from_millis(16));
                win::mouse_button("left", false);
                std::thread::sleep(Duration::from_millis(35));
            }
        } else if mode == "strict" {
            if let Some((ax, ay)) = eng.computer.agent_cursor() {
                bg_target_hwnd = win::target_hwnd_at(ax, ay).map(|t| t.hwnd);
            }
        }
        if mode == "strict" {
            if let Some(hwnd) = bg_target_hwnd {
                if !text.is_empty() {
                    win::bg_type_to_hwnd(hwnd, text);
                }
                if bool_arg(params, "submit", false) {
                    std::thread::sleep(Duration::from_millis(20));
                    let _ = win::bg_key_to_hwnd(hwnd, "enter");
                }
                return Ok(json!({
                    "ok": true,
                    "typed_chars": text.chars().count(),
                    "submitted": bool_arg(params, "submit", false),
                    "delivery": "background_postmessage",
                }));
            }
        }
        if bool_arg(params, "clear", false) {
            win::press_chord("ctrl+a")?;
            std::thread::sleep(Duration::from_millis(25));
            win::press_chord("backspace")?;
            std::thread::sleep(Duration::from_millis(25));
        }
        if !text.is_empty() {
            if bool_arg(params, "paste", false) || text.len() > 280 {
                let prev = win::clipboard_get().ok();
                win::clipboard_set(text)?;
                std::thread::sleep(Duration::from_millis(20));
                win::press_chord("ctrl+v")?;
                std::thread::sleep(Duration::from_millis(40));
                if let Some(old) = prev {
                    let _ = win::clipboard_set(&old);
                }
            } else {
                let delay = i64_arg(params, "delay_ms").unwrap_or(0).max(0) as u64;
                win::type_unicode(text, delay);
            }
        }
        if bool_arg(params, "submit", false) {
            std::thread::sleep(Duration::from_millis(25));
            win::press_chord("enter")?;
        }
        Ok(json!({ "ok": true, "typed_chars": text.chars().count(), "submitted": bool_arg(params, "submit", false) }))
    }
}

fn key_action(_eng: &Engine, params: &Value) -> Result<Value, String> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = params;
        return Err("Keyboard control is supported on Windows and macOS.".into());
    }
    #[cfg(target_os = "macos")]
    {
        let repeat = i64_arg(params, "repeat").unwrap_or(1).clamp(1, 20);
        if let Some(arr) = params.get("keys").and_then(|v| v.as_array()) {
            let mut ran = vec![];
            for item in arr {
                if let Some(k) = item.as_str() {
                    macos::press_chord(k)?;
                    ran.push(k.to_string());
                    std::thread::sleep(Duration::from_millis(35));
                }
            }
            return Ok(json!({ "ok": true, "keys": ran }));
        }
        let key = str_arg(params, "key");
        if key.trim().is_empty() {
            return Err("key or keys is required.".into());
        }
        for i in 0..repeat {
            macos::press_chord(key)?;
            if i + 1 < repeat {
                std::thread::sleep(Duration::from_millis(35));
            }
        }
        Ok(json!({ "ok": true, "key": key, "repeat": repeat }))
    }
    #[cfg(windows)]
    {
        let repeat = i64_arg(params, "repeat").unwrap_or(1).clamp(1, 20);
        if let Some(arr) = params.get("keys").and_then(|v| v.as_array()) {
            let mut ran = vec![];
            for item in arr {
                if let Some(k) = item.as_str() {
                    if is_blocked_key_chord(k) {
                        return Err(format!("Blocked by Keystone Computer Use security guard: dangerous OS chord `{}` is not allowed.", k));
                    }
                    win::press_chord(k)?;
                    ran.push(k.to_string());
                    std::thread::sleep(Duration::from_millis(35));
                }
            }
            return Ok(json!({ "ok": true, "keys": ran }));
        }
        let key = str_arg(params, "key");
        if key.trim().is_empty() {
            return Err("key or keys is required.".into());
        }
        if is_blocked_key_chord(key) {
            return Err(format!("Blocked by Keystone Computer Use security guard: dangerous OS chord `{}` is not allowed.", key));
        }
        for i in 0..repeat {
            win::press_chord(key)?;
            if i + 1 < repeat {
                std::thread::sleep(Duration::from_millis(35));
            }
        }
        Ok(json!({ "ok": true, "key": key, "repeat": repeat }))
    }
}

fn windows_action(eng: &Engine, params: &Value) -> Result<Value, String> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (eng, params);
        return Err("Window management is supported on Windows and macOS.".into());
    }
    #[cfg(target_os = "macos")]
    {
        let op_owned = str_arg(params, "action").to_ascii_lowercase();
        let op = match op_owned.as_str() { "" => "list", a => a };
        if op == "list" {
            let filter = str_arg(params, "filter").to_lowercase();
            let mut wins = macos::list_windows();
            if !filter.is_empty() {
                wins.retain(|w| w.title.to_lowercase().contains(&filter) || w.process.to_lowercase().contains(&filter));
            }
            return Ok(json!({ "ok": true, "count": wins.len(), "windows": wins }));
        }
        ensure_can_mutate(eng)?;
        let target = macos::find_window(i64_arg(params, "hwnd"), str_arg(params, "title"), str_arg(params, "process"))
            .ok_or("No matching visible macOS window found.")?;
        macos::window_control(
            &target,
            op,
            i64_arg(params, "x").map(|n| n as i32),
            i64_arg(params, "y").map(|n| n as i32),
            i64_arg(params, "width").map(|n| n as i32),
            i64_arg(params, "height").map(|n| n as i32),
        )?;
        Ok(json!({ "ok": true, "action": op, "window": target }))
    }
    #[cfg(windows)]
    {
        let op_owned = str_arg(params, "action").to_ascii_lowercase();
        let op = match op_owned.as_str() {
            "" => "list",
            a => a,
        };
        if op == "list" {
            let filter = str_arg(params, "filter").to_lowercase();
            let mut wins = win::list_windows();
            if !filter.is_empty() {
                wins.retain(|w| w.title.to_lowercase().contains(&filter) || w.process.to_lowercase().contains(&filter));
            }
            return Ok(json!({ "ok": true, "count": wins.len(), "windows": wins }));
        }
        ensure_can_mutate(eng)?;
        let target = win::find_window(i64_arg(params, "hwnd"), str_arg(params, "title"), str_arg(params, "process"))
            .ok_or("No matching visible window found.")?;
        win::window_control(
            target.hwnd as win::HWND,
            op,
            i64_arg(params, "x").map(|n| n as i32),
            i64_arg(params, "y").map(|n| n as i32),
            i64_arg(params, "width").map(|n| n as i32),
            i64_arg(params, "height").map(|n| n as i32),
        )?;
        Ok(json!({ "ok": true, "action": op, "window": target }))
    }
}

fn inspect_action(eng: &Engine, params: &Value) -> Result<Value, String> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (eng, params);
        return Err("Accessibility inspection is supported on Windows and macOS.".into());
    }
    #[cfg(target_os = "macos")]
    {
        let wt = str_arg(params, "window_title");
        let target = if !wt.is_empty() || i64_arg(params, "hwnd").is_some() {
            macos::find_window(i64_arg(params, "hwnd"), wt, "")
        } else {
            macos::list_windows().into_iter().find(|w| w.focused)
        };
        let limit = i64_arg(params, "limit").unwrap_or(80).clamp(10, 140) as usize;
        let query = str_arg(params, "query").to_lowercase();
        let mut els = macos::ax_inspect(target.as_ref().map(|w| w.process.as_str()), limit)?;
        if let Some(tr) = eng.computer.last_shot() {
            for el in &mut els {
                let (cx, cy) = tr.screen_to_image(el.screen_x + el.screen_w / 2, el.screen_y + el.screen_h / 2);
                el.x = cx;
                el.y = cy;
                el.width = ((el.screen_w as f64) / tr.scale_x).round() as i32;
                el.height = ((el.screen_h as f64) / tr.scale_y).round() as i32;
            }
        }
        eng.computer.set_last_elements(els.clone());
        if !query.is_empty() {
            els.retain(|e| {
                e.name.to_lowercase().contains(&query)
                    || e.control_type.to_lowercase().contains(&query)
                    || e.automation_id.to_lowercase().contains(&query)
                    || e.value.to_lowercase().contains(&query)
            });
        }
        Ok(json!({ "ok": true, "window": target, "count": els.len(), "elements": els }))
    }
    #[cfg(windows)]
    {
        let wt = str_arg(params, "window_title");
        let target = if !wt.is_empty() || i64_arg(params, "hwnd").is_some() {
            win::find_window(i64_arg(params, "hwnd"), wt, "")
        } else {
            win::list_windows().into_iter().find(|w| w.focused)
        };
        let limit = i64_arg(params, "limit").unwrap_or(80).clamp(10, 140) as usize;
        let query = str_arg(params, "query").to_lowercase();
        let mut els = win::uia_inspect(&eng.data_dir, target.as_ref().map(|w| w.hwnd), limit)?;
        if let Some(tr) = eng.computer.last_shot() {
            for el in &mut els {
                let (cx, cy) = tr.screen_to_image(el.screen_x + el.screen_w / 2, el.screen_y + el.screen_h / 2);
                el.x = cx;
                el.y = cy;
                el.width = ((el.screen_w as f64) / tr.scale_x).round() as i32;
                el.height = ((el.screen_h as f64) / tr.scale_y).round() as i32;
            }
        }
        eng.computer.set_last_elements(els.clone());
        if !query.is_empty() {
            els.retain(|e| {
                e.name.to_lowercase().contains(&query)
                    || e.control_type.to_lowercase().contains(&query)
                    || e.automation_id.to_lowercase().contains(&query)
                    || e.value.to_lowercase().contains(&query)
            });
        }
        Ok(json!({
            "ok": true,
            "window": target,
            "count": els.len(),
            "elements": els,
        }))
    }
}

fn click_element_action(eng: &Engine, params: &Value) -> Result<Value, String> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (eng, params);
        return Err("UI element clicking is supported on Windows and macOS.".into());
    }
    #[cfg(target_os = "macos")]
    {
        let el_id = i64_arg(params, "element_id").map(|n| n as usize);
        let name_q = str_arg(params, "name").trim().to_lowercase();
        let aid_q = str_arg(params, "automation_id").trim().to_lowercase();
        let type_q = str_arg(params, "control_type").trim().to_lowercase();

        let mut pool = eng.computer.last_elements();
        if pool.is_empty() || !str_arg(params, "window_title").is_empty() {
            let wt = str_arg(params, "window_title");
            let target = if !wt.is_empty() {
                macos::find_window(None, wt, "")
            } else {
                macos::list_windows().into_iter().find(|w| w.focused)
            };
            pool = macos::ax_inspect(target.as_ref().map(|w| w.process.as_str()), 90)?;
            eng.computer.set_last_elements(pool.clone());
        }

        let found = if let Some(id) = el_id {
            pool.into_iter().find(|e| e.id == id)
        } else {
            pool.into_iter().find(|e| {
                let name_ok = name_q.is_empty() || e.name.to_lowercase().contains(&name_q);
                let aid_ok = aid_q.is_empty() || e.automation_id.to_lowercase().contains(&aid_q);
                let type_ok = type_q.is_empty() || e.control_type.to_lowercase() == type_q;
                name_ok && aid_ok && type_ok && (!name_q.is_empty() || !aid_q.is_empty() || !type_q.is_empty())
            })
        }
        .ok_or("No matching UI element found. Run desktop_inspect or desktop_screenshot(annotate=true) first.")?;

        let sx = found.screen_x + found.screen_w / 2;
        let sy = found.screen_y + found.screen_h / 2;
        let button = match str_arg(params, "button") { "" => "left", b => b };
        let clicks = i64_arg(params, "click_count").unwrap_or(1).clamp(1, 3);
        let type_text = str_arg(params, "type_text");

        macos::mouse_event("click", sx, sy, button, clicks, 0, 0, 0, 0)?;
        eng.computer.set_agent_cursor(sx, sy);
        if !type_text.is_empty() {
            std::thread::sleep(Duration::from_millis(45));
            if bool_arg(params, "clear", false) {
                macos::press_chord("cmd+a")?;
                macos::press_chord("backspace")?;
            }
            macos::type_text(type_text)?;
            if bool_arg(params, "submit", false) {
                macos::press_chord("enter")?;
            }
        }
        Ok(json!({
            "ok": true,
            "element": found,
            "clicked_screen": [sx, sy],
            "typed": !type_text.is_empty(),
            "delivery": "macos_cgevent",
        }))
    }
    #[cfg(windows)]
    {
        let el_id = i64_arg(params, "element_id").map(|n| n as usize);
        let name_q = str_arg(params, "name").trim().to_lowercase();
        let aid_q = str_arg(params, "automation_id").trim().to_lowercase();
        let type_q = str_arg(params, "control_type").trim().to_lowercase();

        let mut pool = eng.computer.last_elements();
        if pool.is_empty() || (!str_arg(params, "window_title").is_empty()) {
            let wt = str_arg(params, "window_title");
            let target = if !wt.is_empty() {
                win::find_window(None, wt, "")
            } else {
                win::list_windows().into_iter().find(|w| w.focused)
            };
            pool = win::uia_inspect(&eng.data_dir, target.as_ref().map(|w| w.hwnd), 90)?;
            eng.computer.set_last_elements(pool.clone());
        }

        let found = if let Some(id) = el_id {
            pool.into_iter().find(|e| e.id == id)
        } else {
            pool.into_iter().find(|e| {
                let name_ok = name_q.is_empty() || e.name.to_lowercase().contains(&name_q);
                let aid_ok = aid_q.is_empty() || e.automation_id.to_lowercase().contains(&aid_q);
                let type_ok = type_q.is_empty() || e.control_type.to_lowercase() == type_q;
                name_ok && aid_ok && type_ok && (!name_q.is_empty() || !aid_q.is_empty() || !type_q.is_empty())
            })
        }
        .ok_or("No matching UI element found. Run desktop_inspect or desktop_screenshot(annotate=true) first.")?;

        let sx = found.screen_x + found.screen_w / 2;
        let sy = found.screen_y + found.screen_h / 2;
        let mode = cursor_mode(eng);
        let shared_os = mode == "shared";
        let show_overlay = cursor_overlay_enabled(eng) || !shared_os;
        let button = match str_arg(params, "button") { "" => "left", b => b };
        let clicks = i64_arg(params, "click_count").unwrap_or(1).clamp(1, 3);
        let type_text = str_arg(params, "type_text");

        win::animate_cursor_to(eng, sx, sy, true, None, shared_os)?;
        std::thread::sleep(Duration::from_millis(14));
        if show_overlay {
            win::overlay_pulse(sx, sy, button, clicks > 1);
        }

        // In independent / strict mode, try Windows UI Automation Control Patterns first —
        // 100% background, zero mouse takeover, zero window focus stealing!
        if !shared_os && button == "left" && clicks == 1 {
            if !type_text.is_empty() && !bool_arg(params, "submit", false) {
                let uia = win::uia_invoke_at(&eng.data_dir, sx, sy, type_text);
                if uia["handled"].as_bool().unwrap_or(false) {
                    return Ok(json!({
                        "ok": true,
                        "element": found,
                        "clicked_screen": [sx, sy],
                        "typed": true,
                        "delivery": "uia_value_pattern",
                        "pattern": uia["pattern"],
                    }));
                }
            } else if type_text.is_empty() {
                let uia = win::uia_invoke_at(&eng.data_dir, sx, sy, "");
                if uia["handled"].as_bool().unwrap_or(false) {
                    return Ok(json!({
                        "ok": true,
                        "element": found,
                        "clicked_screen": [sx, sy],
                        "typed": false,
                        "delivery": "uia_pattern",
                        "pattern": uia["pattern"],
                    }));
                }
            }
        }

        let delivery = if shared_os {
            for c in 0..clicks {
                win::mouse_button(button, true);
                std::thread::sleep(Duration::from_millis(18));
                win::mouse_button(button, false);
                if c + 1 < clicks {
                    std::thread::sleep(Duration::from_millis(45));
                }
            }
            "shared_sendinput"
        } else if mode == "strict" {
            let tw = win::bg_click_at(sx, sy, button, clicks)?;
            if !type_text.is_empty() {
                std::thread::sleep(Duration::from_millis(25));
                win::bg_type_to_hwnd(tw.hwnd, type_text);
                if bool_arg(params, "submit", false) {
                    let _ = win::bg_key_to_hwnd(tw.hwnd, "enter");
                }
            }
            return Ok(json!({
                "ok": true,
                "element": found,
                "clicked_screen": [sx, sy],
                "typed": !type_text.is_empty(),
                "delivery": "background_postmessage",
            }));
        } else {
            let tw = win::target_hwnd_at(sx, sy);
            let can_bg = type_text.is_empty() && tw.as_ref().map(|t| !t.is_chromium).unwrap_or(false);
            if can_bg && win::bg_click_at(sx, sy, button, clicks).is_ok() {
                "background_postmessage"
            } else {
                win::atomic_micro_click_and_restore(sx, sy, button, clicks, &[]);
                "micro_click_restore"
            }
        };

        if !type_text.is_empty() {
            std::thread::sleep(Duration::from_millis(45));
            if bool_arg(params, "clear", false) {
                win::press_chord("ctrl+a")?;
                win::press_chord("backspace")?;
            }
            win::type_unicode(type_text, 0);
            if bool_arg(params, "submit", false) {
                win::press_chord("enter")?;
            }
        }
        Ok(json!({
            "ok": true,
            "element": found,
            "clicked_screen": [sx, sy],
            "typed": !type_text.is_empty(),
            "delivery": delivery,
        }))
    }
}

fn launch_action(_eng: &Engine, params: &Value) -> Result<Value, String> {
    let target = str_arg(params, "target").trim();
    if target.is_empty() {
        return Err("target app or executable is required.".into());
    }
    if target.chars().any(|c| matches!(c, '&' | '|' | ';' | '>' | '<' | '`' | '$' | '\n' | '\r')) {
        return Err("Blocked by Keystone security guard: target contains disallowed shell metacharacters.".into());
    }
    let base_name = Path::new(target)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(target)
        .to_ascii_lowercase();
    let stem = base_name.strip_suffix(".exe").or_else(|| base_name.strip_suffix(".cmd")).or_else(|| base_name.strip_suffix(".bat")).unwrap_or(&base_name);
    if matches!(
        stem,
        "cmd" | "powershell" | "pwsh" | "sh" | "bash" | "zsh" | "wscript" | "cscript" | "mshta"
            | "regedit" | "reg" | "rundll32" | "certutil" | "bitsadmin" | "msiexec" | "wt" | "windowsterminal"
    ) {
        return Err(format!("Blocked by Keystone Computer Use security guard: launching shell/system binary `{}` via desktop_launch is not allowed.", target));
    }
    if target.starts_with("\\\\") || target.starts_with("file://") {
        return Err("Blocked by Keystone security guard: launching UNC paths or file:// URIs via desktop_launch is not allowed.".into());
    }
    let args: Vec<String> = params
        .get("args")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();

    #[cfg(windows)]
    {
        if args.is_empty() && (target.starts_with("http://") || target.starts_with("https://")) {
            return Err("Open web URLs inside Keystone's in-app browser (`browser_open`) instead of desktop_launch.".into());
        }
        // Resolve directly without `cmd /C start` to prevent shell command injection.
        let resolved = crate::util::which(target).unwrap_or_else(|| PathBuf::from(target));
        let mut cmd = command(&resolved);
        cmd.args(&args);
        cmd.spawn().map_err(|e| format!("Could not launch '{}': {}", target, e))?;
    }
    #[cfg(target_os = "macos")]
    {
        if args.is_empty() && !target.contains('/') && !target.contains("://") {
            command(Path::new("/usr/bin/open"))
                .args(["-a", target])
                .spawn()
                .map_err(|e| format!("Could not launch macOS app '{}': {}", target, e))?;
        } else {
            let mut cmd = command(Path::new(target));
            cmd.args(&args);
            cmd.spawn().map_err(|e| format!("Could not launch '{}': {}", target, e))?;
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let mut cmd = command(Path::new(target));
        cmd.args(&args);
        cmd.spawn().map_err(|e| format!("Could not launch '{}': {}", target, e))?;
    }
    Ok(json!({ "ok": true, "launched": target, "args": args }))
}

fn clipboard_action(eng: &Engine, params: &Value) -> Result<Value, String> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (eng, params);
        return Err("Clipboard access is supported on Windows and macOS.".into());
    }
    #[cfg(target_os = "macos")]
    {
        let op_owned = str_arg(params, "action").to_ascii_lowercase();
        let op = match op_owned.as_str() {
            "" => if params.get("text").is_some() { "write" } else { "read" },
            a => a,
        };
        match op {
            "read" | "get" => {
                let text = macos::clipboard_get()?;
                Ok(json!({ "ok": true, "text": text, "chars": text.chars().count() }))
            }
            "write" | "set" => {
                ensure_can_mutate(eng)?;
                let text = str_arg(params, "text");
                macos::clipboard_set(text)?;
                Ok(json!({ "ok": true, "chars": text.chars().count() }))
            }
            other => Err(format!("Unsupported clipboard action: {} (use read or write)", other)),
        }
    }
    #[cfg(windows)]
    {
        let op_owned = str_arg(params, "action").to_ascii_lowercase();
        let op = match op_owned.as_str() {
            "" => if params.get("text").is_some() { "write" } else { "read" },
            a => a,
        };
        match op {
            "read" | "get" => {
                let raw_text = win::clipboard_get()?;
                if crate::security::contains_secret(&raw_text) {
                    return Err("Blocked by Keystone security guard: clipboard currently contains secret/credential material.".into());
                }
                let text = crate::security::strip_invisible_unicode(&raw_text);
                Ok(json!({ "ok": true, "text": text, "chars": text.chars().count() }))
            }
            "write" | "set" => {
                ensure_can_mutate(eng)?;
                let text = str_arg(params, "text");
                win::clipboard_set(text)?;
                Ok(json!({ "ok": true, "chars": text.chars().count() }))
            }
            other => Err(format!("Unsupported clipboard action: {} (use read or write)", other)),
        }
    }
}

fn wait_action(eng: &Engine, params: &Value, include_base64: bool) -> Result<Value, String> {
    let wait_title = str_arg(params, "window_title");
    let timeout_ms = i64_arg(params, "ms")
        .or_else(|| i64_arg(params, "timeout_ms"))
        .unwrap_or(if wait_title.is_empty() { 700 } else { 8000 })
        .clamp(50, 15_000) as u64;

    let started = Instant::now();
    let mut matched_window: Option<Value> = None;
    if wait_title.is_empty() {
        std::thread::sleep(Duration::from_millis(timeout_ms));
    } else {
        #[cfg(windows)]
        {
            while started.elapsed() < Duration::from_millis(timeout_ms) {
                if let Some(w) = win::find_window(None, wait_title, "") {
                    matched_window = Some(json!(w));
                    break;
                }
                std::thread::sleep(Duration::from_millis(180));
            }
        }
        #[cfg(target_os = "macos")]
        {
            while started.elapsed() < Duration::from_millis(timeout_ms) {
                if let Some(w) = macos::find_window(None, wait_title, "") {
                    matched_window = Some(json!(w));
                    break;
                }
                std::thread::sleep(Duration::from_millis(180));
            }
        }
    }

    let mut out = json!({
        "ok": true,
        "waited_ms": started.elapsed().as_millis() as i64,
    });
    if let Some(w) = matched_window {
        out["window"] = w;
    }
    if bool_arg(params, "screenshot", false) {
        let shot = capture_screenshot(eng, params, include_base64)?;
        out["screenshot"] = shot;
    }
    Ok(out)
}

/// Non-destructive on-screen visual preview of the bright orange animated agent cursor.
/// Glides the overlay smoothly across a short figure-path and pulses click ripples without
/// firing any real OS clicks or hijacking the user's real mouse.
fn preview_cursor_action(eng: &Engine, _params: &Value) -> Result<Value, String> {
    #[cfg(not(windows))]
    {
        let _ = eng;
        return Err("Agent cursor overlay is currently implemented for Windows.".into());
    }
    #[cfg(windows)]
    {
        win::init_dpi();
        let mons = win::list_monitors();
        let (cx, cy) = if let Some(m) = mons.first() {
            (m.x + m.width / 2, m.y + m.height / 2)
        } else {
            win::cursor_pos()
        };
        let waypoints = [
            (cx - 210, cy - 90),
            (cx + 190, cy - 60),
            (cx + 120, cy + 120),
            (cx - 80, cy + 40),
        ];
        let mut prev = eng.computer.agent_cursor().unwrap_or((cx, cy));
        win::overlay_move(prev.0, prev.1, 0.0, 0.0);
        for (idx, &(wx, wy)) in waypoints.iter().enumerate() {
            let started = Instant::now();
            let total = Duration::from_millis(340);
            let mut lx = prev.0 as f64;
            let mut ly = prev.1 as f64;
            loop {
                let raw_t = (started.elapsed().as_secs_f64() / total.as_secs_f64()).min(1.0);
                let (fx, fy) = cursor_path_point(prev.0 as f64, prev.1 as f64, wx as f64, wy as f64, raw_t, true);
                let vx = (fx - lx) as f32;
                let vy = (fy - ly) as f32;
                lx = fx;
                ly = fy;
                let rx = fx.round() as i32;
                let ry = fy.round() as i32;
                eng.computer.set_agent_cursor(rx, ry);
                win::overlay_move(rx, ry, vx, vy);
                if raw_t >= 1.0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            win::overlay_pulse(wx, wy, if idx == 2 { "right" } else { "left" }, idx == 1);
            std::thread::sleep(Duration::from_millis(220));
            prev = (wx, wy);
        }
        Ok(json!({ "ok": true, "previewed": true, "waypoints": waypoints.len() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shot_transform_round_trips_scaled_multi_monitor_coordinates() {
        let tr = ShotTransform {
            origin_x: -1920,
            origin_y: 0,
            screen_width: 3840,
            screen_height: 2160,
            image_width: 1280,
            image_height: 720,
            scale_x: 3.0,
            scale_y: 3.0,
            captured_at: 0,
            shot_file: "s.png".into(),
            shot_url: "/api/computer/shot/s.png".into(),
        };
        assert_eq!(tr.image_to_screen(0.0, 0.0), (-1920, 0));
        assert_eq!(tr.image_to_screen(640.0, 360.0), (0, 1080));
        assert_eq!(tr.screen_to_image(0, 1080), (640, 360));
    }

    #[test]
    fn encodes_and_downscales_png_cleanly() {
        let rgba = vec![200u8; 8 * 8 * 4];
        let mut small = downscale_rgba(&rgba, 8, 8, 4, 4);
        draw_grid_overlay(&mut small, 4, 4);
        draw_cursor_crosshair(&mut small, 4, 4, 2, 2);
        let bytes = encode_rgba_png(&small, 4, 4).unwrap();
        assert_eq!(&bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }

    #[test]
    fn cursor_glide_path_lands_accurately_and_curves_smoothly() {
        let (x0, y0) = cursor_path_point(100.0, 200.0, 900.0, 600.0, 0.0, true);
        let (x1, y1) = cursor_path_point(100.0, 200.0, 900.0, 600.0, 1.0, true);
        assert!((x0 - 100.0).abs() < 1e-6 && (y0 - 200.0).abs() < 1e-6);
        assert!((x1 - 900.0).abs() < 1e-6 && (y1 - 600.0).abs() < 1e-6);
        // Drag mode (arc=false) stays strictly linear at midpoint.
        let (mx, my) = cursor_path_point(100.0, 200.0, 900.0, 600.0, 0.5, false);
        assert!((mx - 500.0).abs() < 1e-6 && (my - 400.0).abs() < 1e-6);
        // Normal move (arc=true) bows smoothly off the chord at midpoint.
        let (ax, ay) = cursor_path_point(100.0, 200.0, 900.0, 600.0, 0.5, true);
        assert!((ax - 500.0).hypot(ay - 400.0) > 10.0);
        assert_eq!(cursor_glide_duration_ms(1.0), 0);
        assert!(cursor_glide_duration_ms(600.0) >= 180 && cursor_glide_duration_ms(600.0) <= 560);
    }

    #[test]
    fn renders_bright_orange_cursor_with_white_outline_and_click_ripple() {
        let mut rgba = vec![0u8; CURSOR_CANVAS * CURSOR_CANVAS * 4];
        render_agent_cursor(
            &mut rgba,
            CursorVisualParams {
                phase: 0.7,
                vx: 8.0,
                vy: 4.0,
                pressed: false,
                ripple: Some(RippleFx { progress: 0.45, amber: false, multi: true }),
            },
            false,
        );
        // Corner pixel should be transparent
        assert_eq!(rgba[3], 0);
        // Interior pixel of the pointer arrow (relative +5, +14 from hotspot 44,44) should be vivid bright orange
        let ix = (CURSOR_HOT_X as usize + 5) + (CURSOR_HOT_Y as usize + 14) * CURSOR_CANVAS;
        let px = &rgba[ix * 4..ix * 4 + 4];
        assert!(px[0] >= 245 && px[1] >= 80 && px[1] <= 155 && px[2] <= 30 && px[3] >= 245, "expected bright orange interior, got {:?}", px);
        // Should encode cleanly to PNG
        let png = encode_rgba_png(&rgba, CURSOR_CANVAS as u32, CURSOR_CANVAS as u32).unwrap();
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }

    #[test]
    fn computer_use_guards_block_protected_windows_and_dangerous_chords() {
        for (title, proc_name) in [
            ("1Password - Vault", "1password.exe"),
            ("Bitwarden", "bitwarden.exe"),
            ("Windows PowerShell", "powershell.exe"),
            ("User Account Control", "consent.exe"),
            ("Registry Editor", "regedit.exe"),
            ("Keystone", "keystone-desktop.exe"),
        ] {
            assert!(is_protected_window(title, proc_name), "expected protected window block for {} ({})", title, proc_name);
        }
        assert!(!is_protected_window("Stardew Valley - Browser", "msedge.exe"));

        for chord in ["win+r", "ctrl+alt+del", "alt+f4", "win+x", "ctrl+shift+esc"] {
            assert!(is_blocked_key_chord(chord), "expected blocked key chord for {}", chord);
        }
        assert!(!is_blocked_key_chord("ctrl+c"));
        assert!(!is_blocked_key_chord("enter"));
    }
}
