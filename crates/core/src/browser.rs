//! Live in-app browser hub: bridges agent CLIs (`keystone mcp`, `keystone browser`) and HTTP API
//! calls to the running desktop/UI browser pane without exposing any Tauri IPC to web pages.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::util::{new_id, now_ms};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserTabState {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub active: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BrowserComment {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub tab_id: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub selector: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub rect: Value,
    #[serde(default)]
    pub styles: Value,
    #[serde(default)]
    pub html: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub screenshot_path: String,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BrowserUiState {
    #[serde(default)]
    pub tabs: Vec<BrowserTabState>,
    #[serde(default)]
    pub active_id: String,
    #[serde(default)]
    pub visible: bool,
    #[serde(default)]
    pub docked: bool,
    #[serde(default)]
    pub native: bool,
    #[serde(default)]
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserCommand {
    pub seq: u64,
    pub req_id: String,
    pub action: String,
    pub params: Value,
    pub ts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserReply {
    pub ok: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub error: String,
}

struct Inner {
    seq: u64,
    commands: Vec<BrowserCommand>,
    replies: HashMap<String, BrowserReply>,
    state: BrowserUiState,
    comments: Vec<BrowserComment>,
    ui_last_seen_ms: i64,
}

pub struct BrowserHub {
    inner: Mutex<Inner>,
    cmd_cv: Condvar,
    reply_cv: Condvar,
}

impl Default for BrowserHub {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                seq: 0,
                commands: Vec::new(),
                replies: HashMap::new(),
                state: BrowserUiState::default(),
                comments: Vec::new(),
                ui_last_seen_ms: 0,
            }),
            cmd_cv: Condvar::new(),
            reply_cv: Condvar::new(),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl BrowserHub {
    /// Update the live snapshot reported by the UI.
    pub fn update_state(&self, mut st: BrowserUiState) {
        let now = now_ms();
        st.updated_ms = now;
        let mut g = lock(&self.inner);
        g.state = st;
        g.ui_last_seen_ms = now;
    }

    pub fn set_comments(&self, comments: Vec<BrowserComment>) {
        let mut g = lock(&self.inner);
        g.comments = comments;
    }

    pub fn list_comments(&self, url_filter: &str) -> Value {
        let g = lock(&self.inner);
        let f = url_filter.trim().to_lowercase();
        let items: Vec<&BrowserComment> = if f.is_empty() {
            g.comments.iter().collect()
        } else {
            g.comments.iter().filter(|c| c.url.to_lowercase().contains(&f)).collect()
        };
        json!({ "count": items.len(), "comments": items })
    }

    pub fn snapshot(&self) -> Value {
        let g = lock(&self.inner);
        let ui_connected = g.ui_last_seen_ms > 0 && now_ms().saturating_sub(g.ui_last_seen_ms) < 45_000;
        json!({
            "connected": ui_connected,
            "seq": g.seq,
            "visible": g.state.visible,
            "docked": g.state.docked,
            "native": g.state.native,
            "active_id": g.state.active_id,
            "tabs": g.state.tabs,
        })
    }

    /// Long-poll for UI clients waiting for browser commands newer than `after`.
    pub fn wait_commands(&self, after: u64, timeout: Duration) -> (u64, Vec<BrowserCommand>) {
        let deadline = Instant::now() + timeout;
        let mut g = lock(&self.inner);
        g.ui_last_seen_ms = now_ms();
        loop {
            let pending: Vec<BrowserCommand> = g.commands.iter().filter(|c| c.seq > after).cloned().collect();
            if !pending.is_empty() {
                return (g.seq, pending);
            }
            let now = Instant::now();
            if now >= deadline {
                return (g.seq, vec![]);
            }
            let (ng, _) = self.cmd_cv.wait_timeout(g, deadline - now).unwrap_or_else(|p| p.into_inner());
            g = ng;
            g.ui_last_seen_ms = now_ms();
        }
    }

    /// Record the UI's reply to a command `req_id`.
    pub fn complete(&self, req_id: &str, reply: BrowserReply) {
        let mut g = lock(&self.inner);
        g.ui_last_seen_ms = now_ms();
        if g.replies.len() > 256 {
            g.replies.clear();
        }
        g.replies.insert(req_id.to_string(), reply);
        self.reply_cv.notify_all();
    }

    /// Enqueue a command for the UI and wait up to `timeout` for its reply.
    pub fn dispatch(&self, action: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let req_id = new_id("br");
        let cmd = {
            let mut g = lock(&self.inner);
            g.seq += 1;
            let c = BrowserCommand {
                seq: g.seq,
                req_id: req_id.clone(),
                action: action.to_string(),
                params,
                ts: now_ms(),
            };
            g.commands.push(c.clone());
            if g.commands.len() > 128 {
                let drop_n = g.commands.len() - 128;
                g.commands.drain(0..drop_n);
            }
            c
        };
        self.cmd_cv.notify_all();

        let deadline = Instant::now() + timeout;
        let mut g = lock(&self.inner);
        loop {
            if let Some(reply) = g.replies.remove(&cmd.req_id) {
                return if reply.ok {
                    Ok(reply.data)
                } else {
                    Err(if reply.error.is_empty() { "Browser command failed".into() } else { reply.error })
                };
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("Keystone desktop UI did not respond to the browser command (make sure the Keystone window is open).".into());
            }
            let (ng, _) = self.reply_cv.wait_timeout(g, deadline - now).unwrap_or_else(|p| p.into_inner());
            g = ng;
        }
    }
}

/// Normalize a user/agent-supplied URL for the in-app browser.
pub fn normalize_http_url(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("URL is required".into());
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        return Ok(s.to_string());
    }
    let lower = s.to_lowercase();
    if lower.starts_with("localhost")
        || lower.starts_with("127.0.0.1")
        || lower.starts_with("[::1]")
        || lower.starts_with("0.0.0.0")
    {
        return Ok(format!("http://{}", s));
    }
    if !s.contains("://") && !s.contains(' ') && s.contains('.') {
        return Ok(format!("https://{}", s));
    }
    Err("Only http:// and https:// URLs are supported in Keystone's in-app browser.".into())
}

/// Persist the running loopback API URL so `keystone mcp` and `keystone browser` subprocesses
/// always find the active desktop engine even when launched outside `runner.rs`.
pub fn write_server_info(data_dir: &Path, url: &str, port: u16) {
    let dir = data_dir.join("runtime");
    let _ = std::fs::create_dir_all(&dir);
    let body = json!({
        "url": url,
        "port": port,
        "pid": std::process::id(),
        "updated_ms": now_ms(),
    });
    let _ = std::fs::write(dir.join("server.json"), body.to_string());
}

/// Discover the active Keystone engine loopback URL from `KEYSTONE_API_URL`, `runtime/server.json`,
/// or the default desktop/CLI ports (`4318`, `4317`).
pub fn discover_api_url(data_dir: &Path) -> String {
    if let Ok(u) = std::env::var("KEYSTONE_API_URL") {
        let trimmed = u.trim().trim_end_matches('/');
        if trimmed.starts_with("http://127.0.0.1:") {
            return trimmed.to_string();
        }
    }
    if let Ok(raw) = std::fs::read_to_string(data_dir.join("runtime").join("server.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(u) = v.get("url").and_then(|x| x.as_str()) {
                let trimmed = u.trim().trim_end_matches('/');
                if trimmed.starts_with("http://127.0.0.1:") {
                    return trimmed.to_string();
                }
            }
        }
    }
    "http://127.0.0.1:4318".into()
}

/// Call a browser command on the running Keystone HTTP API (used by `keystone mcp` and `keystone browser`).
pub fn call_remote(data_dir: &Path, action: &str, params: Value) -> Result<Value, String> {
    let base = discover_api_url(data_dir);
    let endpoint = format!("{}/api/browser/command", base);
    let body = json!({ "action": action, "params": params });
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(38)).build();
    let tok = crate::security::read_agent_token(data_dir);
    let mut req = agent.post(&endpoint).set("Content-Type", "application/json");
    if !tok.is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", tok));
    }
    match req.send_json(body) {
        Ok(resp) => resp.into_json::<Value>().map_err(|e| format!("Bad response from Keystone: {}", e)),
        Err(ureq::Error::Status(_, resp)) => {
            let text = resp.into_string().unwrap_or_default();
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(err) = v.get("error").and_then(|x| x.as_str()) {
                    return Err(err.to_string());
                }
            }
            Err(if text.is_empty() { "Keystone browser request failed".into() } else { text })
        }
        Err(e) => Err(format!("Could not reach Keystone engine at {}: {}", base, e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn normalizes_urls_safely() {
        assert_eq!(normalize_http_url("localhost:5173").unwrap(), "http://localhost:5173");
        assert_eq!(normalize_http_url("127.0.0.1:3000/app").unwrap(), "http://127.0.0.1:3000/app");
        assert_eq!(normalize_http_url("example.com/docs").unwrap(), "https://example.com/docs");
        assert_eq!(normalize_http_url("https://docs.rs").unwrap(), "https://docs.rs");
        assert!(normalize_http_url("javascript:alert(1)").is_err());
        assert!(normalize_http_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn hub_dispatches_and_receives_reply() {
        let hub = Arc::new(BrowserHub::default());
        let hub_ui = hub.clone();
        let handle = std::thread::spawn(move || {
            let (_, cmds) = hub_ui.wait_commands(0, Duration::from_secs(2));
            assert_eq!(cmds.len(), 1);
            assert_eq!(cmds[0].action, "open");
            hub_ui.complete(
                &cmds[0].req_id,
                BrowserReply { ok: true, data: json!({ "tab_id": "tab-1", "url": "http://localhost:3000" }), error: String::new() },
            );
        });
        let res = hub.dispatch("open", json!({ "url": "http://localhost:3000" }), Duration::from_secs(2)).unwrap();
        assert_eq!(res["tab_id"], "tab-1");
        handle.join().unwrap();
    }
}
