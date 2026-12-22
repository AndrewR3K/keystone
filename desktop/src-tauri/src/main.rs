//! Keystone desktop shell.
//!
//! Runs the engine in-process on a loopback port and hosts Keystone's UI plus native child
//! WebView2 browser panes inside one frameless window. Child browser webviews run in their own
//! persistent WebView2 profile and have zero Tauri IPC capabilities.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browser_cdp;

use browser_cdp::BrowserRuntime;
use keystone_core::{audit, power, server, updater, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder};
#[cfg(target_os = "macos")]
use tauri::menu::SubmenuBuilder;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
#[cfg(not(windows))]
use tauri::webview::PageLoadEvent;
use tauri::webview::{NewWindowResponse, WebviewBuilder};
use tauri::window::{Color, WindowBuilder};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WindowEvent};

const DESKTOP_PORT: u16 = 4318;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedWindowState {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    maximized: bool,
}

impl Default for SavedWindowState {
    fn default() -> Self {
        Self { x: 0, y: 0, width: 1440, height: 900, maximized: false }
    }
}

struct WindowPersist {
    state: SavedWindowState,
    has_bounds: bool,
    last_saved: Instant,
}

struct BrowserProfile(PathBuf);
struct DesktopState {
    engine: Arc<Engine>,
    quitting: AtomicBool,
    win_persist: Mutex<WindowPersist>,
}

fn load_saved_window(store: &keystone_core::store::Store) -> Option<SavedWindowState> {
    let raw = store.get_setting("desktop.window")?;
    let parsed: SavedWindowState = serde_json::from_str(&raw).ok()?;
    if parsed.width < 640 || parsed.height < 520 {
        return None;
    }
    Some(parsed)
}

fn persist_window_now(engine: &Engine, st: &SavedWindowState) {
    if st.width < 640 || st.height < 520 {
        return;
    }
    if let Ok(s) = serde_json::to_string(st) {
        let _ = engine.store.set_setting("desktop.window", &s);
    }
}

fn capture_and_maybe_save_window(win: &tauri::Window, desktop: &DesktopState, force_flush: bool) {
    if win.is_minimized().unwrap_or(false) {
        return;
    }
    let maximized = win.is_maximized().unwrap_or(false);
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);

    let mut guard = desktop.win_persist.lock().unwrap_or_else(|p| p.into_inner());
    let mut changed = guard.state.maximized != maximized;
    guard.state.maximized = maximized;

    // Only capture normal (restored) x/y/w/h when not maximized so un-maximizing remembers real bounds.
    if !maximized {
        if let Ok(size) = win.inner_size() {
            let lw = (size.width as f64 / scale).round() as u32;
            let lh = (size.height as f64 / scale).round() as u32;
            if lw >= 640 && lh >= 520 && lw <= 10_000 && lh <= 6_000 {
                if guard.state.width != lw || guard.state.height != lh {
                    guard.state.width = lw;
                    guard.state.height = lh;
                    changed = true;
                }
                guard.has_bounds = true;
            }
        }
        if let Ok(pos) = win.outer_position() {
            let lx = (pos.x as f64 / scale).round() as i32;
            let ly = (pos.y as f64 / scale).round() as i32;
            // Ignore Windows' minimized offscreen sentinel coordinates (-32000, -32000).
            if lx > -16_000 && ly > -16_000 && lx < 32_000 && ly < 16_000 {
                if guard.state.x != lx || guard.state.y != ly {
                    guard.state.x = lx;
                    guard.state.y = ly;
                    changed = true;
                }
            }
        }
    }

    if !guard.has_bounds {
        return;
    }
    let elapsed = guard.last_saved.elapsed() >= Duration::from_millis(350);
    if force_flush || (changed && elapsed) {
        let snap = guard.state.clone();
        guard.last_saved = Instant::now();
        drop(guard);
        persist_window_now(&desktop.engine, &snap);
    }
}

fn bounds_visible_on_monitors(app: &AppHandle, st: &SavedWindowState) -> bool {
    let Ok(monitors) = app.available_monitors() else {
        return false;
    };
    if monitors.is_empty() {
        return false;
    }
    let wx1 = st.x as f64;
    let wy1 = st.y as f64;
    let wx2 = wx1 + st.width as f64;
    let wy2 = wy1 + st.height as f64;
    for m in monitors {
        let s = m.scale_factor().max(0.5);
        let mx1 = m.position().x as f64 / s;
        let my1 = m.position().y as f64 / s;
        let mx2 = mx1 + m.size().width as f64 / s;
        let my2 = my1 + m.size().height as f64 / s;
        let ix = (wx2.min(mx2) - wx1.max(mx1)).max(0.0);
        let iy = (wy2.min(my2) - wy1.max(my1)).max(0.0);
        if ix >= 120.0 && iy >= 80.0 {
            return true;
        }
    }
    false
}

fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

fn hide_main_to_tray(app: &AppHandle) {
    if let (Some(win), Some(st)) = (app.get_window("main"), app.try_state::<Arc<DesktopState>>()) {
        capture_and_maybe_save_window(&win, &st, true);
    }
    for (lbl, wv) in app.webviews() {
        if lbl.starts_with("browser_") {
            let _ = wv.hide();
        }
    }
    if let Some(win) = app.get_window("main") {
        let _ = win.hide();
    }
}

#[tauri::command]
async fn app_hide_to_tray(app: AppHandle) -> Result<(), String> {
    hide_main_to_tray(&app);
    Ok(())
}

#[tauri::command]
async fn app_quit(app: AppHandle) -> Result<(), String> {
    let st = app.state::<Arc<DesktopState>>();
    if let Some(win) = app.get_window("main") {
        capture_and_maybe_save_window(&win, &st, true);
    }
    st.quitting.store(true, Ordering::SeqCst);
    st.engine.power.release();
    app.exit(0);
    Ok(())
}

fn browser_label(id: &str) -> Result<String, String> {
    let clean: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').take(36).collect();
    if clean.is_empty() {
        return Err("Invalid browser tab id".into());
    }
    Ok(format!("browser_{}", clean))
}

fn parse_http_url(raw: &str) -> Result<tauri::Url, String> {
    let trimmed = raw.trim();
    let parsed = tauri::Url::parse(trimmed).map_err(|e| format!("Invalid URL: {}", e))?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed),
        _ => Err("Only http:// and https:// URLs are supported".into()),
    }
}

fn is_blocked_browser_url(u: &tauri::Url, ks_port: Option<u16>) -> bool {
    let scheme = u.scheme();
    if !matches!(scheme, "http" | "https") {
        return false;
    }
    let host = u.host_str().unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
    let port = u.port_or_known_default().unwrap_or(if scheme == "https" { 443 } else { 80 });
    // NEVER let a child browser tab hit Keystone's own loopback API server!
    if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]") || host.ends_with(".localhost") {
        if let Some(kp) = ks_port {
            if port == kp {
                return true;
            }
        }
    }
    // Block cloud metadata & link-local SSRF targets inside the in-app browser.
    if host == "169.254.169.254" || host == "metadata.google.internal" || host == "metadata.goog" || host.starts_with("169.254.") {
        return true;
    }
    false
}

fn keystone_api_port(app: &AppHandle) -> Option<u16> {
    let url = app.state::<Arc<DesktopState>>().engine.api_url();
    tauri::Url::parse(&url).ok().and_then(|u| u.port_or_known_default())
}

#[tauri::command]
async fn browser_open(
    app: AppHandle,
    id: String,
    url: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    force_nav: Option<bool>,
    wait_load: Option<bool>,
    wait_ms: Option<u64>,
) -> Result<Value, String> {
    let label = browser_label(&id)?;
    let parsed = parse_http_url(&url)?;
    let ks_port = keystone_api_port(&app);
    if is_blocked_browser_url(&parsed, ks_port) {
        return Err("Blocked by Keystone security guard: browser tabs cannot navigate to Keystone's own API port or cloud metadata endpoints.".into());
    }
    let pos = LogicalPosition::new(x.max(0.0), y.max(0.0));
    let size = LogicalSize::new(width.max(1.0), height.max(1.0));
    let rt = app.state::<Arc<BrowserRuntime>>().inner().clone();

    // Hide other browser webviews so only the active tab is visible.
    for (lbl, wv) in app.webviews() {
        if lbl.starts_with("browser_") && lbl != label {
            let _ = wv.hide();
        }
    }

    let mut expected_seq: Option<u64> = None;

    if let Some(existing) = app.get_webview(&label) {
        let _ = existing.set_position(pos);
        let _ = existing.set_size(size);
        browser_cdp::attach_tab_cdp(&existing, app.clone(), rt.clone(), id.clone());
        if force_nav.unwrap_or(true) {
            let seq = rt.begin_navigation(&id, parsed.as_str());
            expected_seq = Some(seq);
            let _ = existing.navigate(parsed);
        }
        let _ = existing.show();
    } else {
        let win = app.get_window("main").ok_or("Main window not found")?;
        let profile_dir = app.state::<BrowserProfile>().0.clone();
        let _ = std::fs::create_dir_all(&profile_dir);

        let app_nav = app.clone();
        let id_nav = id.clone();
        let app_load = app.clone();
        let id_load = id.clone();
        #[cfg(not(windows))]
        let rt_load = rt.clone();
        let app_new = app.clone();

        let ks_port_nav = ks_port;
        let ks_port_new = ks_port;
        // Start on about:blank so CDP Console/Network/NavigationCompleted hooks attach BEFORE the first navigation.
        let blank: tauri::Url = "about:blank".parse().unwrap();
        let builder = WebviewBuilder::new(&label, WebviewUrl::External(blank))
            .data_directory(profile_dir);
        #[cfg(not(windows))]
        let builder = builder.initialization_script(browser_cdp::MUTE_INIT_SCRIPT);
        let builder = builder
            .on_navigation(move |u| {
                if is_blocked_browser_url(u, ks_port_nav) {
                    return false;
                }
                let ok = matches!(u.scheme(), "http" | "https" | "about" | "blob");
                if ok && matches!(u.scheme(), "http" | "https") {
                    let _ = app_nav.emit_to("main", "browser:nav", json!({ "id": id_nav, "url": u.as_str() }));
                }
                ok
            })
            .on_page_load(move |wv_ref, payload| {
                let u = payload.url();
                if matches!(u.scheme(), "http" | "https") {
                    let _ = app_load.emit_to("main", "browser:nav", json!({ "id": id_load, "url": u.as_str() }));
                    #[cfg(not(windows))]
                    if matches!(payload.event(), PageLoadEvent::Finished) {
                        let _ = wv_ref.eval(browser_cdp::NON_WIN_TELEMETRY_HOOK);
                        if rt_load.is_muted(&id_load) {
                            let _ = wv_ref.eval(&browser_cdp::mute_eval_script(true));
                        }
                        rt_load.finish_navigation(
                            &app_load,
                            &id_load,
                            true,
                            200,
                            String::new(),
                            Some(u.as_str().to_string()),
                            None,
                        );
                    }
                    #[cfg(windows)]
                    let _ = (&wv_ref, payload.event());
                }
            })
            .on_new_window(move |u, features| {
                // Strictly deny non-http(s) schemes and any popup targeting Keystone's API or metadata endpoints.
                if !matches!(u.scheme(), "http" | "https") || is_blocked_browser_url(&u, ks_port_new) {
                    return NewWindowResponse::Deny;
                }
                // Keep small explicit popup windows (e.g. OAuth login popups with window.opener) working,
                // while routing normal target="_blank" links into a new tab inside Keystone's browser.
                let is_sized_popup = features.size().is_some();
                if !is_sized_popup {
                    let _ = app_new.emit_to("main", "browser:new_tab", json!({ "url": u.as_str() }));
                    NewWindowResponse::Deny
                } else {
                    NewWindowResponse::Allow
                }
            });

        let wv = win.add_child(builder, pos, size).map_err(|e| format!("Could not open browser pane: {}", e))?;
        browser_cdp::attach_tab_cdp(&wv, app.clone(), rt.clone(), id.clone());
        if rt.is_muted(&id) {
            let _ = browser_cdp::set_tab_muted(&wv, true);
        }
        // Give CDP domain enable messages a brief moment on the UI thread before starting navigation.
        let _ = tauri::async_runtime::spawn_blocking(|| std::thread::sleep(Duration::from_millis(60))).await;
        let seq = rt.begin_navigation(&id, parsed.as_str());
        expected_seq = Some(seq);
        let _ = wv.navigate(parsed);
        let _ = wv.show();
    }

    if wait_load.unwrap_or(false) {
        if let Some(seq) = expected_seq {
            let timeout = Duration::from_millis(wait_ms.unwrap_or(10_000).clamp(500, 30_000));
            let rt_wait = rt.clone();
            let id_wait = id.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                let nav = rt_wait.wait_navigation(&id_wait, seq, timeout);
                if nav.ok {
                    // Brief paint settle so SPA hydration / first paint completes before returning.
                    std::thread::sleep(Duration::from_millis(160));
                }
            })
            .await;
        }
    }

    Ok(rt.nav_snapshot(&id))
}

#[tauri::command]
async fn browser_bounds(app: AppHandle, id: String, x: f64, y: f64, width: f64, height: f64, visible: bool) -> Result<(), String> {
    let label = browser_label(&id)?;
    let Some(wv) = app.get_webview(&label) else { return Ok(()) };
    if visible && width > 2.0 && height > 2.0 {
        let _ = wv.set_position(LogicalPosition::new(x.max(0.0), y.max(0.0)));
        let _ = wv.set_size(LogicalSize::new(width.max(1.0), height.max(1.0)));
        let _ = wv.show();
    } else {
        let _ = wv.hide();
    }
    Ok(())
}

#[tauri::command]
async fn browser_action(app: AppHandle, id: String, action: String) -> Result<(), String> {
    let label = browser_label(&id)?;
    let Some(wv) = app.get_webview(&label) else { return Ok(()) };
    match action.as_str() {
        "back" => wv.eval("window.history.back()").map_err(|e| e.to_string())?,
        "forward" => wv.eval("window.history.forward()").map_err(|e| e.to_string())?,
        "reload" => wv.eval("window.location.reload()").map_err(|e| e.to_string())?,
        "hard_reload" => {
            #[cfg(windows)]
            browser_cdp::cdp_call(&wv, "Page.reload", json!({ "ignoreCache": true }), Duration::from_secs(6)).await?;
            #[cfg(not(windows))]
            wv.eval("window.location.reload()").map_err(|e| e.to_string())?;
        }
        "devtools" => {
            if wv.is_devtools_open() {
                wv.close_devtools();
            } else {
                wv.open_devtools();
            }
        }
        _ => {}
    }
    Ok(())
}

#[tauri::command]
async fn browser_close(app: AppHandle, id: String) -> Result<(), String> {
    let label = browser_label(&id)?;
    let rt = app.state::<Arc<BrowserRuntime>>().inner().clone();
    rt.remove_tab(&id);
    if let Some(wv) = app.get_webview(&label) {
        let _ = wv.close();
    }
    Ok(())
}

#[tauri::command]
async fn browser_hide_all(app: AppHandle) -> Result<(), String> {
    for (lbl, wv) in app.webviews() {
        if lbl.starts_with("browser_") {
            let _ = wv.hide();
        }
    }
    Ok(())
}

/// Execute JavaScript in a child browser WebView2 and return its JSON result without exposing
/// any Tauri IPC capabilities to the loaded web page.
#[tauri::command]
async fn browser_eval(app: AppHandle, id: String, script: String) -> Result<Value, String> {
    let label = browser_label(&id)?;
    let wv = app.get_webview(&label).ok_or_else(|| "No active browser page loaded in this tab".to_string())?;
    #[cfg(windows)]
    {
        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        wv.with_webview(move |platform_wv| {
            let controller = platform_wv.controller();
            let core = match unsafe { controller.CoreWebView2() } {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(Err(format!("WebView2 not ready: {}", e)));
                    return;
                }
            };
            let pw = webview2_com::CoTaskMemPWSTR::from(script.as_str());
            let tx_cb = tx.clone();
            let handler = webview2_com::ExecuteScriptCompletedHandler::create(Box::new(move |hr, res| {
                match hr {
                    Ok(()) => {
                        let _ = tx_cb.send(Ok(res));
                    }
                    Err(e) => {
                        let _ = tx_cb.send(Err(format!("Script error: {}", e)));
                    }
                }
                Ok(())
            }));
            if let Err(e) = unsafe { core.ExecuteScript(*pw.as_ref().as_pcwstr(), &handler) } {
                let _ = tx.send(Err(format!("ExecuteScript failed: {}", e)));
            }
        })
        .map_err(|e| format!("Could not access browser webview: {}", e))?;

        let raw = tauri::async_runtime::spawn_blocking(move || {
            rx.recv_timeout(Duration::from_secs(6))
                .map_err(|_| "Timed out waiting for browser script evaluation".to_string())?
        })
        .await
        .map_err(|e| format!("Eval join error: {}", e))??;

        let parsed = serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
        Ok(parsed)
    }
    #[cfg(target_os = "macos")]
    {
        browser_cdp::macos_eval_js(&wv, &script, Duration::from_secs(6)).await
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (wv, script);
        Err("Live script inspection is supported on Windows and macOS desktop shells.".into())
    }
}

/// Capture a live PNG screenshot via CDP `Page.captureScreenshot`, persist to `<data_dir>/browser-shots/`,
/// and return base64 + dimensions so multimodal agents can inspect layout visually.
#[tauri::command]
async fn browser_screenshot(app: AppHandle, id: String, full_page: Option<bool>) -> Result<Value, String> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (app, id, full_page);
        return Err("In-app browser screenshots are supported on Windows and macOS.".into());
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let label = browser_label(&id)?;
        let wv = app.get_webview(&label).ok_or_else(|| "No active browser page loaded in this tab".to_string())?;
        let rt = app.state::<Arc<BrowserRuntime>>().inner().clone();
        let b64: String = {
            #[cfg(windows)]
            {
                let mut params = json!({
                    "format": "png",
                    "fromSurface": true,
                });
                if full_page.unwrap_or(false) {
                    params["captureBeyondViewport"] = Value::Bool(true);
                }
                let res = browser_cdp::cdp_call(&wv, "Page.captureScreenshot", params, Duration::from_secs(10)).await?;
                res.get("data")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .ok_or("WebView2 returned an empty screenshot")?
                    .to_string()
            }
            #[cfg(target_os = "macos")]
            {
                let _ = full_page;
                browser_cdp::macos_capture_png(&wv, Duration::from_secs(10)).await?
            }
        };
        let (path, bytes, width, height) = rt.save_screenshot_png(&id, &b64)?;
        let nav = rt.nav_snapshot(&id);
        Ok(json!({
            "tab_id": id,
            "path": path.to_string_lossy(),
            "mime": "image/png",
            "width": width,
            "height": height,
            "bytes": bytes,
            "url": nav["url"],
            "title": nav["title"],
            "base64": b64,
        }))
    }
}

/// Read captured console logs, uncaught JS exceptions, and browser log entries for a tab.
#[tauri::command]
async fn browser_console(app: AppHandle, id: String, level: Option<String>, clear: Option<bool>, limit: Option<usize>) -> Result<Value, String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(label) = browser_label(&id) {
            if let Some(wv) = app.get_webview(&label) {
                let clear_js = if clear.unwrap_or(false) { "window.__ksConsole = [];" } else { "" };
                let script = format!("(function(){{ var out = (window.__ksConsole || []).slice(); {clear_js} return out; }})()");
                if let Ok(Value::Array(items)) = browser_cdp::macos_eval_js(&wv, &script, Duration::from_secs(4)).await {
                    let filt = level.as_deref().unwrap_or("all").trim().to_lowercase();
                    let filtered: Vec<Value> = items
                        .into_iter()
                        .filter(|c| {
                            let lv = c.get("level").and_then(|x| x.as_str()).unwrap_or("log");
                            match filt.as_str() {
                                "" | "all" => true,
                                "error" | "errors" => lv == "error" || lv == "exception",
                                "warn" | "warning" | "warnings" => matches!(lv, "warn" | "warning" | "error" | "exception"),
                                other => lv == other,
                            }
                        })
                        .collect();
                    let error_count = filtered
                        .iter()
                        .filter(|c| matches!(c.get("level").and_then(|x| x.as_str()), Some("error" | "exception")))
                        .count();
                    let cap = limit.unwrap_or(100).clamp(1, 250);
                    let total = filtered.len();
                    let entries = if total > cap { filtered[total - cap..].to_vec() } else { filtered };
                    return Ok(json!({ "tab_id": id, "total": total, "error_count": error_count, "entries": entries }));
                }
            }
        }
    }
    let rt = app.state::<Arc<BrowserRuntime>>().inner().clone();
    Ok(rt.read_console(&id, level.as_deref().unwrap_or("all"), clear.unwrap_or(false), limit.unwrap_or(100)))
}

/// Read captured network requests/responses/failures, or fetch a single request's response body.
#[tauri::command]
async fn browser_network(
    app: AppHandle,
    id: String,
    failed_only: Option<bool>,
    request_id: Option<String>,
    clear: Option<bool>,
    limit: Option<usize>,
) -> Result<Value, String> {
    #[cfg(target_os = "macos")]
    if request_id.as_deref().map(|s| s.trim().is_empty()).unwrap_or(true) {
        if let Ok(label) = browser_label(&id) {
            if let Some(wv) = app.get_webview(&label) {
                let clear_js = if clear.unwrap_or(false) { "window.__ksNetwork = [];" } else { "" };
                let script = format!("(function(){{ var out = (window.__ksNetwork || []).slice(); {clear_js} return out; }})()");
                if let Ok(Value::Array(items)) = browser_cdp::macos_eval_js(&wv, &script, Duration::from_secs(4)).await {
                    let fo = failed_only.unwrap_or(false);
                    let filtered: Vec<Value> = items
                        .into_iter()
                        .filter(|n| !fo || n.get("failed").and_then(|x| x.as_bool()).unwrap_or(false) || n.get("status").and_then(|x| x.as_i64()).unwrap_or(0) >= 400)
                        .collect();
                    let failed_count = filtered
                        .iter()
                        .filter(|n| n.get("failed").and_then(|x| x.as_bool()).unwrap_or(false) || n.get("status").and_then(|x| x.as_i64()).unwrap_or(0) >= 400)
                        .count();
                    let cap = limit.unwrap_or(100).clamp(1, 300);
                    let total = filtered.len();
                    let entries = if total > cap { filtered[total - cap..].to_vec() } else { filtered };
                    return Ok(json!({ "tab_id": id, "total": total, "failed_count": failed_count, "entries": entries }));
                }
            }
        }
    }
    let rt = app.state::<Arc<BrowserRuntime>>().inner().clone();
    if let Some(req_id) = request_id.filter(|s| !s.trim().is_empty()) {
        let label = browser_label(&id)?;
        let wv = app.get_webview(&label).ok_or_else(|| "No active browser page loaded in this tab".to_string())?;
        let res = browser_cdp::cdp_call(&wv, "Network.getResponseBody", json!({ "requestId": req_id }), Duration::from_secs(6)).await?;
        return Ok(json!({
            "tab_id": id,
            "request_id": req_id,
            "body": res.get("body").and_then(|x| x.as_str()).unwrap_or(""),
            "base64_encoded": res.get("base64Encoded").and_then(|x| x.as_bool()).unwrap_or(false),
        }));
    }
    Ok(rt.read_network(&id, failed_only.unwrap_or(false), clear.unwrap_or(false), limit.unwrap_or(100)))
}

/// Dispatch real trusted native input events (`isTrusted === true`) via CDP `Input.*`.
#[tauri::command]
async fn browser_input(app: AppHandle, id: String, kind: String, params: Value) -> Result<Value, String> {
    let label = browser_label(&id)?;
    let wv = app.get_webview(&label).ok_or_else(|| "No active browser page loaded in this tab".to_string())?;
    match kind.as_str() {
        "click" | "hover" | "scroll" => {
            let x = params.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let y = params.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let button = params.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            let click_count = params.get("click_count").and_then(|v| v.as_i64()).unwrap_or(1);
            let dx = params.get("delta_x").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let dy = params.get("delta_y").and_then(|v| v.as_f64()).unwrap_or(0.0);
            browser_cdp::dispatch_mouse(&wv, &kind, x, y, button, click_count, dx, dy).await?;
            Ok(json!({ "ok": true, "kind": kind, "x": x, "y": y }))
        }
        "type" => {
            let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let clear = params.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
            let submit = params.get("submit").and_then(|v| v.as_bool()).unwrap_or(false);
            browser_cdp::dispatch_type(&wv, text, clear, submit).await?;
            Ok(json!({ "ok": true, "typed": text.len(), "submitted": submit }))
        }
        "press" => {
            let key = params.get("key").and_then(|v| v.as_str()).unwrap_or("");
            if key.trim().is_empty() {
                return Err("key is required".into());
            }
            browser_cdp::dispatch_key_chord(&wv, key).await?;
            Ok(json!({ "ok": true, "key": key }))
        }
        other => Err(format!("Unsupported input kind: {}", other)),
    }
}

/// Attach local files to an `<input type="file">` via CDP `DOM.setFileInputFiles`.
/// Enforces workspace / uploads containment and blocks all sensitive credential files.
#[tauri::command]
async fn browser_upload(app: AppHandle, id: String, selector: String, files: Vec<String>) -> Result<Value, String> {
    let label = browser_label(&id)?;
    let wv = app.get_webview(&label).ok_or_else(|| "No active browser page loaded in this tab".to_string())?;
    let eng = app.state::<Arc<DesktopState>>().engine.clone();
    let projects = eng.store.list_projects();
    let mut safe_files: Vec<String> = vec![];
    for raw in &files {
        let mut resolved = keystone_core::security::resolve_allowed_attachment_path(&eng.data_dir, None, raw).ok();
        if resolved.is_none() {
            for p in &projects {
                if let Ok(ok_p) = keystone_core::security::resolve_allowed_attachment_path(
                    &eng.data_dir,
                    Some(std::path::Path::new(&p.path)),
                    raw,
                ) {
                    resolved = Some(ok_p);
                    break;
                }
            }
        }
        let canon = resolved.ok_or_else(|| {
            format!(
                "Blocked by Keystone security guard: `{}` is outside registered workspaces/uploads or is a sensitive credential file.",
                raw
            )
        })?;
        safe_files.push(canon.to_string_lossy().trim_start_matches(r"\\?\").to_string());
    }
    browser_cdp::upload_files(&wv, &selector, &safe_files).await
}

/// Emulate responsive viewports (mobile/tablet/desktop) and `prefers-color-scheme` dark/light mode.
#[tauri::command]
async fn browser_emulate(
    app: AppHandle,
    id: String,
    width: Option<i64>,
    height: Option<i64>,
    device_scale_factor: Option<f64>,
    mobile: Option<bool>,
    color_scheme: Option<String>,
    reset: Option<bool>,
) -> Result<Value, String> {
    let label = browser_label(&id)?;
    let wv = app.get_webview(&label).ok_or_else(|| "No active browser page loaded in this tab".to_string())?;
    let rt = app.state::<Arc<BrowserRuntime>>().inner().clone();
    let t = Duration::from_secs(5);
    if reset.unwrap_or(false) {
        let _ = browser_cdp::cdp_call(&wv, "Emulation.clearDeviceMetricsOverride", json!({}), t).await;
        let _ = browser_cdp::cdp_call(&wv, "Emulation.setEmulatedMedia", json!({ "features": [] }), t).await;
        rt.set_emulation(&app, &id, None);
        return Ok(json!({ "ok": true, "reset": true }));
    }
    let mut applied = serde_json::Map::new();
    if let (Some(w), Some(h)) = (width, height) {
        let mob = mobile.unwrap_or(w <= 480);
        let dpr = device_scale_factor.unwrap_or(if mob { 2.0 } else { 1.0 });
        browser_cdp::cdp_call(
            &wv,
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": w.clamp(240, 3840),
                "height": h.clamp(240, 2160),
                "deviceScaleFactor": dpr,
                "mobile": mob,
            }),
            t,
        )
        .await?;
        applied.insert("width".into(), json!(w));
        applied.insert("height".into(), json!(h));
        applied.insert("mobile".into(), json!(mob));
        applied.insert("device_scale_factor".into(), json!(dpr));
    }
    if let Some(cs) = color_scheme.filter(|s| !s.trim().is_empty()) {
        let features = if cs == "reset" || cs == "none" {
            json!([])
        } else {
            json!([{ "name": "prefers-color-scheme", "value": cs }])
        };
        browser_cdp::cdp_call(&wv, "Emulation.setEmulatedMedia", json!({ "features": features }), t).await?;
        applied.insert("color_scheme".into(), json!(cs));
    }
    let em_val = if applied.is_empty() { None } else { Some(Value::Object(applied.clone())) };
    rt.set_emulation(&app, &id, em_val.clone());
    Ok(json!({ "ok": true, "emulation": em_val }))
}

/// Accept or dismiss an open JavaScript `alert()`/`confirm()`/`prompt()` dialog.
#[tauri::command]
async fn browser_dialog(app: AppHandle, id: String, accept: bool, prompt_text: Option<String>) -> Result<Value, String> {
    let label = browser_label(&id)?;
    let wv = app.get_webview(&label).ok_or_else(|| "No active browser page loaded in this tab".to_string())?;
    let rt = app.state::<Arc<BrowserRuntime>>().inner().clone();
    let mut params = json!({ "accept": accept });
    if let Some(pt) = prompt_text {
        params["promptText"] = Value::String(pt);
    }
    browser_cdp::cdp_call(&wv, "Page.handleJavaScriptDialog", params, Duration::from_secs(5)).await?;
    rt.mark_dialog_handled(&app, &id);
    Ok(json!({ "ok": true, "accept": accept }))
}

/// Mute or unmute audio for a single browser tab webview (remembered across navigations).
#[tauri::command]
async fn browser_set_muted(app: AppHandle, id: String, muted: bool) -> Result<Value, String> {
    let label = browser_label(&id)?;
    let rt = app.state::<Arc<BrowserRuntime>>().inner().clone();
    rt.set_muted(&id, muted);
    if let Some(wv) = app.get_webview(&label) {
        browser_cdp::set_tab_muted(&wv, muted)?;
    }
    Ok(json!({ "ok": true, "id": id, "muted": muted }))
}

/// Return current navigation status, HTTP code, error state, and live telemetry counts for a tab.
#[tauri::command]
async fn browser_nav_status(app: AppHandle, id: String) -> Result<Value, String> {
    let rt = app.state::<Arc<BrowserRuntime>>().inner().clone();
    Ok(rt.nav_snapshot(&id))
}

fn main() {
    let engine = match Engine::open() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("keystone: {}", e);
            std::process::exit(1);
        }
    };
    let browser_profile = engine.data_dir.join("browser-profile");
    let browser_runtime = BrowserRuntime::new(engine.data_dir.join("browser-shots"));
    let running = match server::start(engine.clone(), DESKTOP_PORT).or_else(|_| server::start(engine.clone(), 0)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("keystone: {}", e);
            std::process::exit(1);
        }
    };
    let warm = engine.clone();
    std::thread::spawn(move || {
        warm.seats(false);
        audit::start_scan(&warm);
    });

    let initial_saved_win = load_saved_window(&engine.store);
    let desktop_state = Arc::new(DesktopState {
        engine: engine.clone(),
        quitting: AtomicBool::new(false),
        win_persist: Mutex::new(WindowPersist {
            state: initial_saved_win.clone().unwrap_or_default(),
            has_bounds: initial_saved_win.is_some(),
            last_saved: Instant::now() - Duration::from_secs(10),
        }),
    });
    // Sync initial Keep-Awake policy right on launch (e.g. if user chose "always").
    engine.power.sync(&engine);

    let url = format!("{}/?shell=desktop", running.url);
    let setup_state = desktop_state.clone();
    tauri::Builder::default()
        .manage(BrowserProfile(browser_profile))
        .manage(browser_runtime)
        .manage(desktop_state)
        .invoke_handler(tauri::generate_handler![
            browser_open,
            browser_bounds,
            browser_action,
            browser_close,
            browser_hide_all,
            browser_eval,
            browser_screenshot,
            browser_console,
            browser_network,
            browser_input,
            browser_upload,
            browser_emulate,
            browser_dialog,
            browser_set_muted,
            browser_nav_status,
            app_hide_to_tray,
            app_quit,
        ])
        .setup(move |app| {
            // On macOS, attach standard App/Edit/Window menus so Cmd+C/V/X/A/Z/Q/H/M work natively in WKWebView.
            #[cfg(target_os = "macos")]
            {
                let app_sub = SubmenuBuilder::new(app, "Keystone")
                    .about(None)
                    .separator()
                    .hide()
                    .hide_others()
                    .show_all()
                    .separator()
                    .quit()
                    .build()?;
                let edit_sub = SubmenuBuilder::new(app, "Edit")
                    .undo()
                    .redo()
                    .separator()
                    .cut()
                    .copy()
                    .paste()
                    .select_all()
                    .build()?;
                let win_sub = SubmenuBuilder::new(app, "Window")
                    .minimize()
                    .close_window()
                    .build()?;
                let app_menu = MenuBuilder::new(app)
                    .item(&app_sub)
                    .item(&edit_sub)
                    .item(&win_sub)
                    .build()?;
                let _ = app.set_menu(app_menu);
            }

            let saved_win = load_saved_window(&setup_state.engine.store);
            let (default_w, default_h) = app
                .primary_monitor()
                .ok()
                .flatten()
                .map(|m| {
                    let s = m.scale_factor().max(0.5);
                    let mw = m.size().width as f64 / s;
                    let mh = m.size().height as f64 / s;
                    ((mw * 0.86).clamp(1120.0, 1520.0).round(), (mh * 0.88).clamp(740.0, 960.0).round())
                })
                .unwrap_or((1440.0, 900.0));

            let mut win_builder = WindowBuilder::new(app, "main")
                .title("Keystone")
                .min_inner_size(640.0, 520.0)
                .shadow(true)
                .visible(false);
            let mut restore_maximized = false;
            if let Some(ref sw) = saved_win {
                restore_maximized = sw.maximized;
                if bounds_visible_on_monitors(app.handle(), sw) {
                    win_builder = win_builder
                        .inner_size(sw.width as f64, sw.height as f64)
                        .position(sw.x as f64, sw.y as f64);
                } else {
                    win_builder = win_builder
                        .inner_size((sw.width as f64).min(default_w), (sw.height as f64).min(default_h))
                        .center();
                }
            } else {
                win_builder = win_builder.inner_size(default_w, default_h).center();
            }
            #[cfg(target_os = "macos")]
            {
                win_builder = win_builder
                    .decorations(true)
                    .title_bar_style(tauri::TitleBarStyle::Overlay)
                    .hidden_title(true);
            }
            #[cfg(not(target_os = "macos"))]
            {
                win_builder = win_builder.decorations(false);
            }
            let window = win_builder.build()?;

            let saved_theme = setup_state
                .engine
                .store
                .get_setting("ui.layout")
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .and_then(|v| v.get("theme").and_then(|t| t.as_str()).map(str::to_string));
            let dark = match saved_theme.as_deref() {
                Some("dark") => true,
                Some("light") => false,
                _ => matches!(window.theme(), Ok(tauri::Theme::Dark)),
            };
            let chrome = if dark { Color(0x0d, 0x0f, 0x10, 0xff) } else { Color(0xe7, 0xe3, 0xd8, 0xff) };
            let _ = window.set_background_color(Some(chrome));

            if restore_maximized {
                let _ = window.maximize();
            }

            let target: tauri::Url = url.parse().expect("loopback URL is valid");
            let expected_scheme = target.scheme().to_string();
            let expected_host = target.host_str().unwrap_or("127.0.0.1").to_string();
            let expected_port = target.port_or_known_default();
            let admin_token_script = format!(
                "Object.defineProperty(window, '__KEYSTONE_ADMIN_TOKEN__', {{ value: {}, writable: false, configurable: false, enumerable: false }});",
                serde_json::to_string(&setup_state.engine.auth.admin_token).unwrap_or_else(|_| "\"\"".into())
            );
            let main_builder = WebviewBuilder::new("main", WebviewUrl::External(target))
                .initialization_script(&admin_token_script)
                .on_navigation(move |u| {
                    u.scheme() == expected_scheme
                        && u.host_str() == Some(expected_host.as_str())
                        && u.port_or_known_default() == expected_port
                });

            let scale = window.scale_factor().unwrap_or(1.0);
            let phys = window.inner_size().unwrap_or(tauri::PhysicalSize::new(default_w as u32, default_h as u32));
            let init_logical = phys.to_logical::<f64>(scale);
            let main_wv = window.add_child(main_builder, LogicalPosition::new(0.0, 0.0), init_logical)?;

            // Build native system tray icon + menu so Keystone can stay alive in the background.
            let initial_power = setup_state.engine.power.sync(&setup_state.engine);
            let status_item = MenuItemBuilder::with_id("tray_status", "Keystone · Ready")
                .enabled(false)
                .build(app)?;
            let show_item = MenuItemBuilder::with_id("tray_show", "Show Keystone").build(app)?;
            let new_chat_item = MenuItemBuilder::with_id("tray_new_chat", "New chat").build(app)?;
            let update_item = MenuItemBuilder::with_id("tray_updates", "Check for updates…").build(app)?;
            let awake_item = CheckMenuItemBuilder::with_id("tray_awake", "Keep computer awake (always)")
                .checked(initial_power.mode == "always")
                .build(app)?;
            let bg_item = CheckMenuItemBuilder::with_id("tray_bg", "Keep running in tray on close")
                .checked(initial_power.tray_on_close)
                .build(app)?;
            let quit_item = MenuItemBuilder::with_id("tray_quit", "Quit Keystone").build(app)?;

            let tray_menu = MenuBuilder::new(app)
                .item(&status_item)
                .separator()
                .item(&show_item)
                .item(&new_chat_item)
                .item(&update_item)
                .separator()
                .item(&awake_item)
                .item(&bg_item)
                .separator()
                .item(&quit_item)
                .build()?;

            let tray_state = setup_state.clone();
            let awake_click = awake_item.clone();
            let bg_click = bg_item.clone();
            let mut tray_builder = TrayIconBuilder::with_id("main-tray")
                .menu(&tray_menu)
                .tooltip("Keystone — Ready")
                .show_menu_on_left_click(cfg!(target_os = "macos"))
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                })
                .on_menu_event(move |app_h, ev| match ev.id().as_ref() {
                    "tray_show" => show_main_window(app_h),
                    "tray_new_chat" => {
                        show_main_window(app_h);
                        let _ = app_h.emit_to("main", "tray:new-chat", json!({}));
                    }
                    "tray_updates" => {
                        show_main_window(app_h);
                        let eng_chk = tray_state.engine.clone();
                        std::thread::spawn(move || {
                            let _ = updater::check_now(&eng_chk);
                        });
                        let _ = app_h.emit_to("main", "tray:check-updates", json!({}));
                    }
                    "tray_awake" => {
                        let cur = power::PowerGuard::read_mode(&tray_state.engine.store);
                        let next = if cur == power::AwakeMode::Always { "while_running" } else { "always" };
                        let _ = tray_state.engine.store.set_setting("power.keep_awake", next);
                        let st = tray_state.engine.power.sync(&tray_state.engine);
                        let _ = awake_click.set_checked(st.mode == "always");
                        let _ = app_h.emit_to("main", "power:changed", json!(st));
                    }
                    "tray_bg" => {
                        let cur = power::PowerGuard::read_tray_on_close(&tray_state.engine.store);
                        let next = !cur;
                        let _ = tray_state.engine.store.set_setting("app.tray_on_close", if next { "true" } else { "false" });
                        let st = tray_state.engine.power.sync(&tray_state.engine);
                        let _ = bg_click.set_checked(st.tray_on_close);
                        let _ = app_h.emit_to("main", "power:changed", json!(st));
                    }
                    "tray_quit" => {
                        if let Some(win) = app_h.get_window("main") {
                            capture_and_maybe_save_window(&win, &tray_state, true);
                        }
                        tray_state.quitting.store(true, Ordering::SeqCst);
                        tray_state.engine.power.release();
                        app_h.exit(0);
                    }
                    _ => {}
                });
            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            let tray = tray_builder.build(app)?;

            // Keep tray tooltip & check items synchronized with active runs and settings.
            let sync_state = setup_state.clone();
            let status_sync = status_item.clone();
            let update_sync = update_item.clone();
            let awake_sync = awake_item.clone();
            let bg_sync = bg_item.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(2));
                if sync_state.quitting.load(Ordering::SeqCst) {
                    break;
                }
                let st = sync_state.engine.power.sync(&sync_state.engine);
                let host_noun = if cfg!(target_os = "macos") { "Mac" } else { "computer" };
                let label = match (st.running_threads, st.awake_active) {
                    (0, true) => format!("Keystone · Idle (Keeping {} awake)", host_noun),
                    (0, false) => "Keystone · Ready (background)".to_string(),
                    (1, true) => "Keystone · 1 agent running · Awake".to_string(),
                    (n, true) => format!("Keystone · {} agents running · Awake", n),
                    (1, false) => "Keystone · 1 agent running".to_string(),
                    (n, false) => format!("Keystone · {} agents running", n),
                };
                let _ = status_sync.set_text(&label);
                let _ = tray.set_tooltip(Some(&label));
                let _ = awake_sync.set_checked(st.mode == "always");
                let _ = bg_sync.set_checked(st.tray_on_close);
                let up = sync_state.engine.updater.snapshot(&sync_state.engine);
                let up_label = match (up.state.as_str(), up.latest.as_ref()) {
                    ("ready", Some(r)) => format!("Restart to install v{}", r.version),
                    ("available", Some(r)) => format!("Update available (v{})…", r.version),
                    ("downloading", Some(r)) => format!("Downloading v{} ({}%)…", r.version, up.percent),
                    _ => "Check for updates…".to_string(),
                };
                let _ = update_sync.set_text(&up_label);
            });

            // Keep the main UI webview sized to the window whenever resized or maximized,
            // and hide to the system tray on close when background tray mode is enabled.
            let win_resize = window.clone();
            let wv_resize = main_wv.clone();
            let close_state = setup_state.clone();
            let app_close = app.handle().clone();
            window.on_window_event(move |ev| match ev {
                WindowEvent::Resized(new_size) => {
                    let s = win_resize.scale_factor().unwrap_or(1.0);
                    let _ = wv_resize.set_size(new_size.to_logical::<f64>(s));
                    capture_and_maybe_save_window(&win_resize, &close_state, false);
                }
                WindowEvent::Moved(_) => {
                    capture_and_maybe_save_window(&win_resize, &close_state, false);
                }
                WindowEvent::CloseRequested { api, .. } => {
                    capture_and_maybe_save_window(&win_resize, &close_state, true);
                    if !close_state.quitting.load(Ordering::SeqCst)
                        && power::PowerGuard::read_tray_on_close(&close_state.engine.store)
                    {
                        api.prevent_close();
                        hide_main_to_tray(&app_close);
                    } else {
                        close_state.engine.power.release();
                    }
                }
                _ => {}
            });

            window.show()?;
            if restore_maximized {
                let s = window.scale_factor().unwrap_or(1.0);
                if let Ok(cur) = window.inner_size() {
                    let _ = main_wv.set_size(cur.to_logical::<f64>(s));
                }
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Keystone couldn't build its desktop app")
        .run(|app_handle, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { has_visible_windows, .. } = event {
                if !has_visible_windows {
                    show_main_window(app_handle);
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app_handle, event);
        });
}
