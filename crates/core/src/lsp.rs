//! Lightweight stdio Language Server Protocol (LSP) client pool bridging real language servers
//! (Vue Official / Volar, Tailwind CSS, Pyright, rust-analyzer) into Keystone's Monaco editor.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::{extensions, Engine};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct LspClient {
    _child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    next_id: Arc<Mutex<u64>>,
    pending: Arc<Mutex<HashMap<u64, Arc<(Mutex<Option<Value>>, Condvar)>>>>,
    diagnostics: Arc<Mutex<HashMap<String, Vec<Value>>>>,
    opened: Mutex<HashMap<String, i32>>,
}

impl LspClient {
    fn spawn(program: &str, args: &[String], root_path: &str) -> Result<Arc<Self>, String> {
        let mut cmd = Command::new(program);
        for a in args {
            cmd.arg(a);
        }
        cmd.current_dir(root_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|e| format!("Could not start LSP '{}': {}", program, e))?;
        let stdin = child.stdin.take().ok_or("No LSP stdin")?;
        let stdout = child.stdout.take().ok_or("No LSP stdout")?;

        let pending: Arc<Mutex<HashMap<u64, Arc<(Mutex<Option<Value>>, Condvar)>>>> = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: Arc<Mutex<HashMap<String, Vec<Value>>>> = Arc::new(Mutex::new(HashMap::new()));
        let client = Arc::new(Self {
            _child: child,
            stdin: Arc::new(Mutex::new(stdin)),
            next_id: Arc::new(Mutex::new(1)),
            pending: pending.clone(),
            diagnostics: diagnostics.clone(),
            opened: Mutex::new(HashMap::new()),
        });

        let pending_r = pending.clone();
        let diag_r = diagnostics.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(msg) = read_lsp_message(&mut reader) {
                if let Some(id) = msg.get("id").and_then(|x| x.as_u64()) {
                    if let Some(w) = pending_r.lock().unwrap_or_else(|p| p.into_inner()).remove(&id) {
                        let (m, cv) = &*w;
                        *m.lock().unwrap_or_else(|p| p.into_inner()) = Some(msg);
                        cv.notify_all();
                    }
                    continue;
                }
                if msg.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics") {
                    if let Some(uri) = msg.pointer("/params/uri").and_then(|x| x.as_str()) {
                        let items = msg
                            .pointer("/params/diagnostics")
                            .and_then(|x| x.as_array())
                            .cloned()
                            .unwrap_or_default();
                        diag_r.lock().unwrap_or_else(|p| p.into_inner()).insert(uri.to_string(), items);
                    }
                }
            }
        });

        // Send LSP initialize handshake
        let root_uri = path_to_file_uri(root_path);
        let _ = client.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {
                    "textDocument": {
                        "hover": { "contentFormat": ["markdown", "plaintext"] },
                        "completion": { "completionItem": { "snippetSupport": false } },
                        "publishDiagnostics": {}
                    }
                }
            }),
            Duration::from_secs(6),
        )?;
        let _ = client.notify("initialized", json!({}));
        Ok(client)
    }

    fn write_msg(&self, val: &Value) -> Result<(), String> {
        let body = val.to_string();
        let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        let mut w = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
        w.write_all(framed.as_bytes()).map_err(|e| format!("LSP write: {}", e))?;
        w.flush().map_err(|e| format!("LSP flush: {}", e))
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write_msg(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = {
            let mut n = self.next_id.lock().unwrap_or_else(|p| p.into_inner());
            let cur = *n;
            *n += 1;
            cur
        };
        let waiter = Arc::new((Mutex::new(None::<Value>), Condvar::new()));
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).insert(id, waiter.clone());
        self.write_msg(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;

        let (m, cv) = &*waiter;
        let mut g = m.lock().unwrap_or_else(|p| p.into_inner());
        let deadline = Instant::now() + timeout;
        while g.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                return Err(format!("LSP {} timed out", method));
            }
            let (ng, _) = cv.wait_timeout(g, left).unwrap_or_else(|p| p.into_inner());
            g = ng;
        }
        let resp = g.take().unwrap_or(Value::Null);
        if let Some(err) = resp.get("error") {
            return Err(err.get("message").and_then(|x| x.as_str()).unwrap_or("LSP error").to_string());
        }
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    fn sync_doc(&self, uri: &str, language_id: &str, text: &str) -> Result<(), String> {
        let mut opened = self.opened.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ver) = opened.get_mut(uri) {
            *ver += 1;
            let v = *ver;
            drop(opened);
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": v },
                    "contentChanges": [{ "text": text }]
                }),
            )
        } else {
            opened.insert(uri.to_string(), 1);
            drop(opened);
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language_id,
                        "version": 1,
                        "text": text
                    }
                }),
            )
        }
    }
}

fn read_lsp_message(reader: &mut BufReader<impl Read>) -> Option<Value> {
    let mut content_len: usize = 0;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(v) = trimmed.strip_prefix("Content-Length:").or_else(|| trimmed.strip_prefix("content-length:")) {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }
    if content_len == 0 || content_len > 16 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; content_len];
    reader.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

pub fn path_to_file_uri(path: &str) -> String {
    let norm = path.replace('\\', "/");
    let encoded = norm.replace(' ', "%20");
    if encoded.starts_with('/') {
        format!("file://{}", encoded)
    } else {
        format!("file:///{}", encoded)
    }
}

#[derive(Default)]
pub struct LspHub {
    clients: Mutex<HashMap<String, Arc<LspClient>>>,
}

impl LspHub {
    fn get_or_spawn(&self, eng: &Engine, project_root: &str, language_id: &str) -> Option<Arc<LspClient>> {
        let (server_key, prog, args) = extensions::resolve_lsp_command(eng, language_id)?;
        let cache_key = format!("{}:{}", server_key, project_root.to_lowercase());
        if let Some(existing) = self.clients.lock().unwrap_or_else(|p| p.into_inner()).get(&cache_key).cloned() {
            return Some(existing);
        }
        let client = LspClient::spawn(&prog, &args, project_root).ok()?;
        self.clients.lock().unwrap_or_else(|p| p.into_inner()).insert(cache_key, client.clone());
        Some(client)
    }

    pub fn sync(&self, eng: &Engine, project_root: &str, rel_path: &str, language_id: &str, text: &str) -> Value {
        let abs = Path::new(project_root).join(rel_path).to_string_lossy().to_string();
        let uri = path_to_file_uri(&abs);
        let Some(c) = self.get_or_spawn(eng, project_root, language_id) else {
            return json!({ "active": false, "diagnostics": [] });
        };
        let _ = c.sync_doc(&uri, language_id, text);
        let diags = c.diagnostics.lock().unwrap_or_else(|p| p.into_inner()).get(&uri).cloned().unwrap_or_default();
        json!({ "active": true, "uri": uri, "diagnostics": diags })
    }

    pub fn diagnostics(&self, eng: &Engine, project_root: &str, rel_path: &str, language_id: &str) -> Value {
        let abs = Path::new(project_root).join(rel_path).to_string_lossy().to_string();
        let uri = path_to_file_uri(&abs);
        let Some(c) = self.get_or_spawn(eng, project_root, language_id) else {
            return json!({ "active": false, "diagnostics": [] });
        };
        let diags = c.diagnostics.lock().unwrap_or_else(|p| p.into_inner()).get(&uri).cloned().unwrap_or_default();
        json!({ "active": true, "diagnostics": diags })
    }

    pub fn hover(&self, eng: &Engine, project_root: &str, rel_path: &str, language_id: &str, line: u32, character: u32) -> Value {
        let abs = Path::new(project_root).join(rel_path).to_string_lossy().to_string();
        let uri = path_to_file_uri(&abs);
        let Some(c) = self.get_or_spawn(eng, project_root, language_id) else {
            return Value::Null;
        };
        c.request(
            "textDocument/hover",
            json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } }),
            Duration::from_millis(1200),
        )
        .unwrap_or(Value::Null)
    }

    pub fn complete(&self, eng: &Engine, project_root: &str, rel_path: &str, language_id: &str, line: u32, character: u32) -> Value {
        let abs = Path::new(project_root).join(rel_path).to_string_lossy().to_string();
        let uri = path_to_file_uri(&abs);
        let Some(c) = self.get_or_spawn(eng, project_root, language_id) else {
            return json!([]);
        };
        c.request(
            "textDocument/completion",
            json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } }),
            Duration::from_millis(1200),
        )
        .unwrap_or_else(|_| json!([]))
    }
}
