//! Interactive multi-runtime debugger for Keystone:
//! - **Node.js / TypeScript / JS / Attach**: native V8 Inspector CDP over local RFC-6455 WebSocket
//!   (`node --inspect-brk=0`, Node 22+/24 native TS strip-types, `npm run`, or attach to `:9229`).
//! - **Python**: zero-dependency `bdb` loopback JSON bridge working on any stock Python install.
//! - **`.vscode/launch.json`**: automatic JSONC parser + smart presets for current file / attach.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::util::{new_id, now_ms};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Breakpoint {
    #[serde(default)]
    pub id: String,
    pub path: String,
    pub line: u32,
    #[serde(default)]
    pub condition: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub verified: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackFrame {
    pub id: String,
    pub name: String,
    pub path: String,
    pub line: u32,
    pub column: u32,
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Variable {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scope {
    pub name: String,
    pub variables: Vec<Variable>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebugOutput {
    pub seq: u64,
    pub ts: i64,
    pub stream: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DebugSnapshot {
    pub status: String,
    pub runtime: String,
    pub label: String,
    pub project_id: String,
    pub pid: Option<u32>,
    pub frames: Vec<StackFrame>,
    pub active_frame: usize,
    pub scopes: Vec<Scope>,
    pub breakpoints: Vec<Breakpoint>,
    pub output: Vec<DebugOutput>,
    pub error: String,
}

#[derive(Clone)]
enum SessionTransport {
    NodeWs {
        writer: Arc<Mutex<TcpStream>>,
        next_id: Arc<Mutex<u64>>,
        pending: Arc<Mutex<HashMap<u64, Arc<(Mutex<Option<Value>>, Condvar)>>>>,
        v8_bp_ids: Arc<Mutex<Vec<String>>>,
        v8_call_frames: Arc<Mutex<Vec<Value>>>,
    },
    PythonTcp {
        writer: Arc<Mutex<TcpStream>>,
        next_id: Arc<Mutex<u64>>,
        pending: Arc<Mutex<HashMap<u64, Arc<(Mutex<Option<Value>>, Condvar)>>>>,
    },
}

struct SessionState {
    status: String,
    runtime: String,
    label: String,
    project_id: String,
    project_root: String,
    pid: Option<u32>,
    child: Option<Child>,
    transport: Option<SessionTransport>,
    frames: Vec<StackFrame>,
    active_frame: usize,
    scopes: Vec<Scope>,
    breakpoints: Vec<Breakpoint>,
    output: Vec<DebugOutput>,
    out_seq: u64,
    error: String,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            status: "idle".into(),
            runtime: String::new(),
            label: String::new(),
            project_id: String::new(),
            project_root: String::new(),
            pid: None,
            child: None,
            transport: None,
            frames: vec![],
            active_frame: 0,
            scopes: vec![],
            breakpoints: vec![],
            output: vec![],
            out_seq: 0,
            error: String::new(),
        }
    }
}

impl SessionState {
    fn push_output(&mut self, stream: &str, text: impl Into<String>) {
        let txt = text.into();
        if txt.is_empty() {
            return;
        }
        self.out_seq += 1;
        self.output.push(DebugOutput {
            seq: self.out_seq,
            ts: now_ms(),
            stream: stream.into(),
            text: txt,
        });
        if self.output.len() > 400 {
            let drain = self.output.len() - 400;
            self.output.drain(0..drain);
        }
    }

    fn snapshot(&self) -> DebugSnapshot {
        DebugSnapshot {
            status: self.status.clone(),
            runtime: self.runtime.clone(),
            label: self.label.clone(),
            project_id: self.project_id.clone(),
            pid: self.pid,
            frames: self.frames.clone(),
            active_frame: self.active_frame,
            scopes: self.scopes.clone(),
            breakpoints: self.breakpoints.clone(),
            output: self.output.clone(),
            error: self.error.clone(),
        }
    }
}

#[derive(Default)]
pub struct DebugHub {
    inner: Arc<Mutex<SessionState>>,
}

#[derive(Debug, Deserialize)]
pub struct StartRequest {
    pub project_id: String,
    pub project_root: String,
    #[serde(default)]
    pub runtime: String,
    #[serde(default)]
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub stop_on_entry: bool,
    #[serde(default)]
    pub npm_script: String,
    #[serde(default)]
    pub breakpoints: Option<Vec<Breakpoint>>,
}

impl DebugHub {
    pub fn snapshot(&self) -> DebugSnapshot {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).snapshot()
    }

    pub fn set_breakpoints(&self, mut list: Vec<Breakpoint>) -> DebugSnapshot {
        for bp in &mut list {
            if bp.id.is_empty() {
                bp.id = new_id("bp");
            }
            bp.path = normalize_rel(&bp.path);
        }
        let (transport_clone, project_root) = {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.breakpoints = list.clone();
            let root = st.project_root.clone();
            let t = clone_transport_ref(&st.transport);
            (t, root)
        };
        if let Some(tr) = transport_clone {
            sync_breakpoints_live(&tr, &project_root, &list, &self.inner);
        }
        self.snapshot()
    }

    pub fn stop(&self) -> DebugSnapshot {
        let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(mut ch) = st.child.take() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
        st.transport = None;
        st.pid = None;
        st.frames.clear();
        st.scopes.clear();
        st.active_frame = 0;
        if st.status != "idle" {
            st.status = "idle".into();
            st.push_output("system", "Debug session stopped.");
        }
        st.snapshot()
    }

    pub fn start(&self, req: StartRequest) -> Result<DebugSnapshot, String> {
        // Stop any previous session cleanly first.
        let _ = self.stop();

        let runtime = if !req.runtime.is_empty() {
            req.runtime.to_lowercase()
        } else if req.port.is_some() {
            "attach".into()
        } else if req.program.ends_with(".py") {
            "python".into()
        } else {
            "node".into()
        };

        {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(bps) = req.breakpoints.clone() {
                st.breakpoints = bps
                    .into_iter()
                    .map(|mut b| {
                        if b.id.is_empty() {
                            b.id = new_id("bp");
                        }
                        b.path = normalize_rel(&b.path);
                        b.verified = false;
                        b
                    })
                    .collect();
            }
            st.status = "launching".into();
            st.runtime = runtime.clone();
            st.project_id = req.project_id.clone();
            st.project_root = req.project_root.clone();
            st.label = if req.label.is_empty() {
                if !req.program.is_empty() {
                    req.program.clone()
                } else if !req.npm_script.is_empty() {
                    format!("npm run {}", req.npm_script)
                } else {
                    format!("{} debug", runtime)
                }
            } else {
                req.label.clone()
            };
            st.frames.clear();
            st.scopes.clear();
            st.output.clear();
            st.out_seq = 0;
            st.error.clear();
            let launch_msg = format!("Launching {} ({})...", st.label, runtime);
            st.push_output("system", launch_msg);
        }

        let res = match runtime.as_str() {
            "python" | "py" => self.start_python(&req),
            "attach" => self.start_node_attach(&req),
            _ => self.start_node(&req),
        };

        if let Err(e) = res {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.status = "idle".into();
            st.error = e.clone();
            st.push_output("stderr", format!("Launch failed: {}", e));
            return Err(e);
        }
        Ok(self.snapshot())
    }

    pub fn action(&self, act: &str) -> Result<DebugSnapshot, String> {
        let tr = {
            let st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            clone_transport_ref(&st.transport)
        }
        .ok_or_else(|| "No active debug session.".to_string())?;

        match &tr {
            SessionTransport::NodeWs { .. } => {
                let method = match act {
                    "continue" => "Debugger.resume",
                    "pause" => "Debugger.pause",
                    "step_over" => "Debugger.stepOver",
                    "step_into" => "Debugger.stepInto",
                    "step_out" => "Debugger.stepOut",
                    _ => return Err(format!("Unknown debug action '{}'", act)),
                };
                let _ = cdp_call(&tr, method, json!({}), Duration::from_secs(4))?;
            }
            SessionTransport::PythonTcp { .. } => {
                let cmd = match act {
                    "continue" | "pause" | "step_over" | "step_into" | "step_out" => act,
                    _ => return Err(format!("Unknown debug action '{}'", act)),
                };
                let _ = py_call(&tr, json!({ "cmd": cmd }), Duration::from_secs(4))?;
            }
        }
        Ok(self.snapshot())
    }

    pub fn select_frame(&self, index: usize) -> Result<DebugSnapshot, String> {
        let (tr, frame_id) = {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if index >= st.frames.len() {
                return Ok(st.snapshot());
            }
            st.active_frame = index;
            (clone_transport_ref(&st.transport), st.frames[index].id.clone())
        };
        if let Some(tr) = tr {
            match &tr {
                SessionTransport::NodeWs { v8_call_frames, .. } => {
                    let cf = v8_call_frames.lock().unwrap_or_else(|p| p.into_inner()).get(index).cloned();
                    if let Some(cf) = cf {
                        let scopes = fetch_v8_scopes(&tr, &cf);
                        let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                        st.scopes = scopes;
                    }
                }
                SessionTransport::PythonTcp { .. } => {
                    if let Ok(resp) = py_call(&tr, json!({ "cmd": "scopes", "frame_id": frame_id }), Duration::from_secs(3)) {
                        if let Some(scopes) = parse_py_scopes(&resp) {
                            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                            st.scopes = scopes;
                        }
                    }
                }
            }
        }
        Ok(self.snapshot())
    }

    pub fn evaluate(&self, expr: &str, frame_idx: Option<usize>, silent: bool) -> Result<Value, String> {
        let expr = expr.trim();
        if expr.is_empty() {
            return Err("Expression is empty.".into());
        }
        let (tr, active_frame, frame_id) = {
            let st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let idx = frame_idx.unwrap_or(st.active_frame);
            let fid = st.frames.get(idx).map(|f| f.id.clone()).unwrap_or_default();
            (clone_transport_ref(&st.transport), idx, fid)
        };
        let tr = tr.ok_or_else(|| "No active debug session.".to_string())?;
        let out = match &tr {
            SessionTransport::NodeWs { .. } => {
                let res = if !frame_id.is_empty() {
                    cdp_call(
                        &tr,
                        "Debugger.evaluateOnCallFrame",
                        json!({
                            "callFrameId": frame_id,
                            "expression": expr,
                            "generatePreview": true,
                            "returnByValue": false
                        }),
                        Duration::from_secs(4),
                    )?
                } else {
                    cdp_call(
                        &tr,
                        "Runtime.evaluate",
                        json!({ "expression": expr, "generatePreview": true }),
                        Duration::from_secs(4),
                    )?
                };
                if let Some(exc) = res.get("exceptionDetails") {
                    let msg = exc
                        .pointer("/exception/description")
                        .or_else(|| exc.get("text"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("Evaluation error");
                    json!({ "ok": false, "value": msg, "kind": "error" })
                } else {
                    let r = res.get("result").cloned().unwrap_or(Value::Null);
                    json!({ "ok": true, "value": format_v8_remote_object(&r), "kind": r.get("type").and_then(|x| x.as_str()).unwrap_or("") })
                }
            }
            SessionTransport::PythonTcp { .. } => {
                let res = py_call(
                    &tr,
                    json!({ "cmd": "eval", "expr": expr, "frame_idx": active_frame }),
                    Duration::from_secs(4),
                )?;
                let ok = res.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                json!({
                    "ok": ok,
                    "value": res.get("value").and_then(|x| x.as_str()).unwrap_or(""),
                    "kind": res.get("kind").and_then(|x| x.as_str()).unwrap_or(if ok { "value" } else { "error" }),
                })
            }
        };
        if !silent {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.push_output("eval", format!("> {}\n{}", expr, out["value"].as_str().unwrap_or("")));
        }
        Ok(out)
    }

    fn start_node(&self, req: &StartRequest) -> Result<(), String> {
        let cwd = resolve_cwd(&req.project_root, &req.cwd);
        let mut cmd = if !req.npm_script.is_empty() {
            let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
            let mut c = Command::new(npm);
            c.arg("run").arg(&req.npm_script);
            c.env("NODE_OPTIONS", "--inspect-brk=127.0.0.1:0");
            c
        } else {
            let target = resolve_target(&req.project_root, &req.program)?;
            let mut c = Command::new("node");
            c.arg("--inspect-brk=127.0.0.1:0");
            c.arg(&target);
            for a in &req.args {
                c.arg(a);
            }
            c
        };
        cmd.current_dir(&cwd).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|e| format!("Could not start node debugger: {}", e))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.pid = Some(pid);
            st.child = Some(child);
        }

        // Pipe stdout directly to Debug Console.
        if let Some(out) = stdout {
            let inner = self.inner.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(out);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_string();
                    if !trimmed.is_empty() {
                        inner.lock().unwrap_or_else(|p| p.into_inner()).push_output("stdout", trimmed);
                    }
                    line.clear();
                }
            });
        }

        // Wait up to 8s for Node stderr to announce `Debugger listening on ws://...`.
        let ws_pair = Arc::new((Mutex::new(None::<String>), Condvar::new()));
        if let Some(err) = stderr {
            let inner = self.inner.clone();
            let pair = ws_pair.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(err);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_string();
                    if let Some(idx) = trimmed.find("ws://") {
                        let url = trimmed[idx..].split_whitespace().next().unwrap_or("").to_string();
                        if !url.is_empty() {
                            let (m, cv) = &*pair;
                            let mut g = m.lock().unwrap_or_else(|p| p.into_inner());
                            if g.is_none() {
                                *g = Some(url);
                                cv.notify_all();
                            }
                        }
                    }
                    if !trimmed.is_empty() && !trimmed.starts_with("For help, see:") && !trimmed.starts_with("Debugger attached.") {
                        inner.lock().unwrap_or_else(|p| p.into_inner()).push_output("stderr", trimmed);
                    }
                    line.clear();
                }
                let mut st = inner.lock().unwrap_or_else(|p| p.into_inner());
                if st.status != "idle" {
                    st.status = "exited".into();
                    st.frames.clear();
                    st.scopes.clear();
                    st.transport = None;
                    st.push_output("system", "Process exited.");
                }
            });
        }

        let ws_url = {
            let (m, cv) = &*ws_pair;
            let mut g = m.lock().unwrap_or_else(|p| p.into_inner());
            let deadline = Instant::now() + Duration::from_secs(8);
            while g.is_none() {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                let (ng, _) = cv.wait_timeout(g, left).unwrap_or_else(|p| p.into_inner());
                g = ng;
            }
            g.clone()
        }
        .ok_or_else(|| "Timed out waiting for Node V8 Inspector WebSocket URL.".to_string())?;

        self.attach_v8_ws(&ws_url, req.stop_on_entry, true)
    }

    fn start_node_attach(&self, req: &StartRequest) -> Result<(), String> {
        let port = req.port.unwrap_or(9229);
        let url = format!("http://127.0.0.1:{}/json/list", port);
        let resp: Value = ureq::get(&url)
            .timeout(Duration::from_secs(4))
            .call()
            .map_err(|e| format!("Could not reach Node inspector on port {}: {}", port, e))?
            .into_json()
            .map_err(|e| format!("Invalid inspector JSON: {}", e))?;
        let ws_url = resp
            .as_array()
            .and_then(|arr| arr.iter().find_map(|x| x.get("webSocketDebuggerUrl").and_then(|u| u.as_str())))
            .ok_or_else(|| format!("No active debuggable Node target found on port {}", port))?
            .to_string();
        self.attach_v8_ws(&ws_url, req.stop_on_entry, false)
    }

    fn attach_v8_ws(&self, ws_url: &str, stop_on_entry: bool, is_launch: bool) -> Result<(), String> {
        let stream = ws_connect(ws_url)?;
        let reader_stream = stream.try_clone().map_err(|e| format!("ws clone: {}", e))?;
        let writer = Arc::new(Mutex::new(stream));
        let next_id = Arc::new(Mutex::new(1u64));
        let pending: Arc<Mutex<HashMap<u64, Arc<(Mutex<Option<Value>>, Condvar)>>>> = Arc::new(Mutex::new(HashMap::new()));
        let v8_bp_ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let v8_call_frames = Arc::new(Mutex::new(Vec::<Value>::new()));

        let tr = SessionTransport::NodeWs {
            writer: writer.clone(),
            next_id: next_id.clone(),
            pending: pending.clone(),
            v8_bp_ids: v8_bp_ids.clone(),
            v8_call_frames: v8_call_frames.clone(),
        };

        let (bps, project_root) = {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.transport = Some(clone_transport_ref(&Some(tr)).unwrap());
            st.status = "running".into();
            (st.breakpoints.clone(), st.project_root.clone())
        };

        // Start background CDP event reader thread.
        let inner = self.inner.clone();
        let tr_for_reader = {
            let st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            clone_transport_ref(&st.transport).unwrap()
        };
        let writer_pong = writer.clone();
        let pending_r = pending.clone();
        let cf_r = v8_call_frames.clone();
        let root_r = project_root.clone();
        let auto_resume_entry = Arc::new(AtomicBool::new(is_launch && !stop_on_entry));
        let pause_gen = Arc::new(AtomicU64::new(0));
        std::thread::spawn(move || {
            let mut rs = reader_stream;
            let mut script_urls: HashMap<String, String> = HashMap::new();
            while let Ok(frame) = ws_read_frame(&mut rs) {
                match frame.opcode {
                    0x8 => break, // close
                    0x9 => {
                        let _ = ws_write_frame(&writer_pong, 0xA, &frame.payload);
                        continue;
                    }
                    0x1 => {
                        let Ok(val) = serde_json::from_slice::<Value>(&frame.payload) else { continue };
                        if let Some(id) = val.get("id").and_then(|x| x.as_u64()) {
                            if let Some(waiter) = pending_r.lock().unwrap_or_else(|p| p.into_inner()).remove(&id) {
                                let (m, cv) = &*waiter;
                                *m.lock().unwrap_or_else(|p| p.into_inner()) = Some(val);
                                cv.notify_all();
                            }
                            continue;
                        }
                        let method = val.get("method").and_then(|x| x.as_str()).unwrap_or("");
                        let params = val.get("params").cloned().unwrap_or(Value::Null);
                        match method {
                            "Debugger.scriptParsed" => {
                                if let (Some(sid), Some(url)) = (
                                    params.get("scriptId").and_then(|x| x.as_str()),
                                    params.get("url").and_then(|x| x.as_str()),
                                ) {
                                    if !url.is_empty() {
                                        script_urls.insert(sid.to_string(), url.to_string());
                                    }
                                }
                            }
                            "Debugger.paused" => {
                                let hit_bps = params
                                    .get("hitBreakpoints")
                                    .and_then(|x| x.as_array())
                                    .map(|a| !a.is_empty())
                                    .unwrap_or(false);
                                let reason = params.get("reason").and_then(|x| x.as_str()).unwrap_or("");
                                if auto_resume_entry.swap(false, Ordering::SeqCst)
                                    && !hit_bps
                                    && (reason == "Break on start" || reason == "other" || reason.is_empty())
                                {
                                    // Never call cdp_call on the reader thread (it waits for reader responses).
                                    let tr_resume = tr_for_reader.clone();
                                    std::thread::spawn(move || {
                                        let _ = cdp_call(&tr_resume, "Debugger.resume", json!({}), Duration::from_secs(3));
                                    });
                                    continue;
                                }
                                let raw_frames = params.get("callFrames").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                                *cf_r.lock().unwrap_or_else(|p| p.into_inner()) = raw_frames.clone();
                                let frames: Vec<StackFrame> = raw_frames
                                    .iter()
                                    .map(|cf| {
                                        let id = cf.get("callFrameId").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                        let name = cf
                                            .get("functionName")
                                            .and_then(|x| x.as_str())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or("(anonymous)")
                                            .to_string();
                                        let mut url = cf.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                        if url.is_empty() {
                                            if let Some(sid) = cf.pointer("/location/scriptId").and_then(|x| x.as_str()) {
                                                if let Some(mapped) = script_urls.get(sid) {
                                                    url = mapped.clone();
                                                }
                                            }
                                        }
                                        let line = cf.pointer("/location/lineNumber").and_then(|x| x.as_u64()).unwrap_or(0) as u32 + 1;
                                        let column = cf.pointer("/location/columnNumber").and_then(|x| x.as_u64()).unwrap_or(0) as u32 + 1;
                                        let path = url_to_rel_path(&url, &root_r);
                                        StackFrame { id, name, path, line, column, url }
                                    })
                                    .collect();
                                let my_gen = pause_gen.fetch_add(1, Ordering::SeqCst) + 1;
                                let first_cf = raw_frames.first().cloned();
                                let tr_scopes = tr_for_reader.clone();
                                let inner_scopes = inner.clone();
                                let gen_scopes = pause_gen.clone();
                                // Fetch V8 scope properties on a helper thread so the WS reader loop never deadlocks.
                                std::thread::spawn(move || {
                                    let scopes = first_cf
                                        .as_ref()
                                        .map(|cf| fetch_v8_scopes(&tr_scopes, cf))
                                        .unwrap_or_default();
                                    if gen_scopes.load(Ordering::SeqCst) == my_gen {
                                        let mut st = inner_scopes.lock().unwrap_or_else(|p| p.into_inner());
                                        st.status = "paused".into();
                                        st.frames = frames;
                                        st.active_frame = 0;
                                        st.scopes = scopes;
                                    }
                                });
                            }
                            "Debugger.resumed" => {
                                pause_gen.fetch_add(1, Ordering::SeqCst);
                                let mut st = inner.lock().unwrap_or_else(|p| p.into_inner());
                                if st.status == "paused" {
                                    st.status = "running".into();
                                    st.frames.clear();
                                    st.scopes.clear();
                                }
                            }
                            "Runtime.consoleAPICalled" => {
                                let args = params.get("args").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                                let msg = args.iter().map(format_v8_remote_object).collect::<Vec<_>>().join(" ");
                                let kind = params.get("type").and_then(|x| x.as_str()).unwrap_or("log");
                                let stream = if kind == "error" { "stderr" } else { "console" };
                                inner.lock().unwrap_or_else(|p| p.into_inner()).push_output(stream, msg);
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            let mut st = inner.lock().unwrap_or_else(|p| p.into_inner());
            if st.status != "idle" {
                st.status = "exited".into();
                st.frames.clear();
                st.scopes.clear();
                st.transport = None;
            }
        });

        let tr_init = {
            let st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            clone_transport_ref(&st.transport).unwrap()
        };
        let _ = cdp_call(&tr_init, "Runtime.enable", json!({}), Duration::from_secs(4));
        let _ = cdp_call(&tr_init, "Debugger.enable", json!({}), Duration::from_secs(4));
        sync_breakpoints_live(&tr_init, &project_root, &bps, &self.inner);
        let _ = cdp_call(&tr_init, "Runtime.runIfWaitingForDebugger", json!({}), Duration::from_secs(4));
        Ok(())
    }

    fn start_python(&self, req: &StartRequest) -> Result<(), String> {
        let target = resolve_target(&req.project_root, &req.program)?;
        let cwd = resolve_cwd(&req.project_root, &req.cwd);
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind debug bridge: {}", e))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        listener.set_nonblocking(false).ok();

        let py = if command_exists("python") { "python" } else { "python3" };
        let mut cmd = Command::new(py);
        cmd.arg("-u").arg("-c").arg(PYTHON_BDB_BRIDGE).arg(&target);
        for a in &req.args {
            cmd.arg(a);
        }
        cmd.current_dir(&cwd)
            .env("KEYSTONE_DBG_PORT", port.to_string())
            .env("KEYSTONE_DBG_STOP_ENTRY", if req.stop_on_entry { "1" } else { "0" })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|e| format!("Could not launch {}: {}", py, e))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.pid = Some(pid);
            st.child = Some(child);
        }
        if let Some(out) = stdout {
            let inner = self.inner.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(out);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    inner.lock().unwrap_or_else(|p| p.into_inner()).push_output("stdout", line.trim_end_matches(&['\r', '\n'][..]));
                    line.clear();
                }
            });
        }
        if let Some(err) = stderr {
            let inner = self.inner.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(err);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    inner.lock().unwrap_or_else(|p| p.into_inner()).push_output("stderr", line.trim_end_matches(&['\r', '\n'][..]));
                    line.clear();
                }
            });
        }

        // Wait up to 6s for Python debugger bridge to connect back.
        let (tx_sock, rx_sock) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx_sock.send(listener.accept());
        });
        let (stream, _) = rx_sock
            .recv_timeout(Duration::from_secs(6))
            .map_err(|_| "Timed out waiting for Python debugger bridge.".to_string())?
            .map_err(|e| format!("Python bridge accept failed: {}", e))?;

        let reader_stream = stream.try_clone().map_err(|e| e.to_string())?;
        let writer = Arc::new(Mutex::new(stream));
        let next_id = Arc::new(Mutex::new(1u64));
        let pending: Arc<Mutex<HashMap<u64, Arc<(Mutex<Option<Value>>, Condvar)>>>> = Arc::new(Mutex::new(HashMap::new()));
        let tr = SessionTransport::PythonTcp {
            writer: writer.clone(),
            next_id: next_id.clone(),
            pending: pending.clone(),
        };

        let (bps, project_root) = {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.transport = Some(clone_transport_ref(&Some(tr)).unwrap());
            st.status = "running".into();
            (st.breakpoints.clone(), st.project_root.clone())
        };

        let inner = self.inner.clone();
        let pending_r = pending.clone();
        let root_r = project_root.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(reader_stream);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
                    if let Some(id) = val.get("id").and_then(|x| x.as_u64()) {
                        if let Some(w) = pending_r.lock().unwrap_or_else(|p| p.into_inner()).remove(&id) {
                            let (m, cv) = &*w;
                            *m.lock().unwrap_or_else(|p| p.into_inner()) = Some(val);
                            cv.notify_all();
                        }
                    } else if let Some(ev) = val.get("event").and_then(|x| x.as_str()) {
                        match ev {
                            "paused" => {
                                let frames: Vec<StackFrame> = val
                                    .get("frames")
                                    .and_then(|x| x.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .map(|f| StackFrame {
                                                id: f.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                                name: f.get("name").and_then(|x| x.as_str()).unwrap_or("<module>").to_string(),
                                                path: abs_to_rel_path(f.get("path").and_then(|x| x.as_str()).unwrap_or(""), &root_r),
                                                line: f.get("line").and_then(|x| x.as_u64()).unwrap_or(1) as u32,
                                                column: 1,
                                                url: String::new(),
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let scopes = parse_py_scopes(&val).unwrap_or_default();
                                let mut st = inner.lock().unwrap_or_else(|p| p.into_inner());
                                st.status = "paused".into();
                                st.frames = frames;
                                st.active_frame = 0;
                                st.scopes = scopes;
                            }
                            "resumed" => {
                                let mut st = inner.lock().unwrap_or_else(|p| p.into_inner());
                                st.status = "running".into();
                                st.frames.clear();
                                st.scopes.clear();
                            }
                            "exited" => {
                                let mut st = inner.lock().unwrap_or_else(|p| p.into_inner());
                                st.status = "exited".into();
                                st.frames.clear();
                                st.scopes.clear();
                                st.transport = None;
                                st.push_output("system", "Python script exited.");
                            }
                            _ => {}
                        }
                    }
                }
                line.clear();
            }
            let mut st = inner.lock().unwrap_or_else(|p| p.into_inner());
            if st.status != "idle" {
                st.status = "exited".into();
                st.frames.clear();
                st.scopes.clear();
                st.transport = None;
            }
        });

        let tr_init = {
            let st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            clone_transport_ref(&st.transport).unwrap()
        };
        sync_breakpoints_live(&tr_init, &project_root, &bps, &self.inner);
        let _ = py_call(&tr_init, json!({ "cmd": "start" }), Duration::from_secs(4));
        Ok(())
    }
}

fn clone_transport_ref(tr: &Option<SessionTransport>) -> Option<SessionTransport> {
    match tr {
        None => None,
        Some(SessionTransport::NodeWs { writer, next_id, pending, v8_bp_ids, v8_call_frames }) => Some(SessionTransport::NodeWs {
            writer: writer.clone(),
            next_id: next_id.clone(),
            pending: pending.clone(),
            v8_bp_ids: v8_bp_ids.clone(),
            v8_call_frames: v8_call_frames.clone(),
        }),
        Some(SessionTransport::PythonTcp { writer, next_id, pending }) => Some(SessionTransport::PythonTcp {
            writer: writer.clone(),
            next_id: next_id.clone(),
            pending: pending.clone(),
        }),
    }
}

fn cdp_call(tr: &SessionTransport, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
    let SessionTransport::NodeWs { writer, next_id, pending, .. } = tr else {
        return Err("Not a Node V8 session".into());
    };
    let id = {
        let mut n = next_id.lock().unwrap_or_else(|p| p.into_inner());
        let cur = *n;
        *n += 1;
        cur
    };
    let waiter = Arc::new((Mutex::new(None::<Value>), Condvar::new()));
    pending.lock().unwrap_or_else(|p| p.into_inner()).insert(id, waiter.clone());
    let payload = json!({ "id": id, "method": method, "params": params }).to_string();
    ws_write_frame(writer, 0x1, payload.as_bytes())?;

    let (m, cv) = &*waiter;
    let mut g = m.lock().unwrap_or_else(|p| p.into_inner());
    let deadline = Instant::now() + timeout;
    while g.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
            return Err(format!("Timed out waiting for CDP {}", method));
        }
        let (ng, _) = cv.wait_timeout(g, left).unwrap_or_else(|p| p.into_inner());
        g = ng;
    }
    let val = g.take().unwrap_or(Value::Null);
    if let Some(err) = val.get("error") {
        return Err(err.get("message").and_then(|x| x.as_str()).unwrap_or("CDP error").to_string());
    }
    Ok(val.get("result").cloned().unwrap_or(Value::Null))
}

fn py_call(tr: &SessionTransport, mut msg: Value, timeout: Duration) -> Result<Value, String> {
    let SessionTransport::PythonTcp { writer, next_id, pending } = tr else {
        return Err("Not a Python session".into());
    };
    let id = {
        let mut n = next_id.lock().unwrap_or_else(|p| p.into_inner());
        let cur = *n;
        *n += 1;
        cur
    };
    if let Some(obj) = msg.as_object_mut() {
        obj.insert("id".into(), json!(id));
    }
    let waiter = Arc::new((Mutex::new(None::<Value>), Condvar::new()));
    pending.lock().unwrap_or_else(|p| p.into_inner()).insert(id, waiter.clone());
    {
        let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
        let line = format!("{}\n", msg);
        w.write_all(line.as_bytes()).map_err(|e| format!("py write: {}", e))?;
        let _ = w.flush();
    }
    let (m, cv) = &*waiter;
    let mut g = m.lock().unwrap_or_else(|p| p.into_inner());
    let deadline = Instant::now() + timeout;
    while g.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
            return Err("Timed out waiting for Python debugger".into());
        }
        let (ng, _) = cv.wait_timeout(g, left).unwrap_or_else(|p| p.into_inner());
        g = ng;
    }
    Ok(g.take().unwrap_or(Value::Null))
}

fn sync_breakpoints_live(tr: &SessionTransport, project_root: &str, list: &[Breakpoint], inner: &Arc<Mutex<SessionState>>) {
    match tr {
        SessionTransport::NodeWs { v8_bp_ids, .. } => {
            let old = {
                let mut ids = v8_bp_ids.lock().unwrap_or_else(|p| p.into_inner());
                std::mem::take(&mut *ids)
            };
            for id in old {
                let _ = cdp_call(tr, "Debugger.removeBreakpoint", json!({ "breakpointId": id }), Duration::from_secs(2));
            }
            let mut new_ids = vec![];
            let mut verified_flags = vec![];
            for bp in list {
                if !bp.enabled {
                    verified_flags.push(false);
                    continue;
                }
                let abs = Path::new(project_root).join(&bp.path);
                let url_regex = build_v8_url_regex(&abs);
                let mut params = json!({
                    "lineNumber": bp.line.saturating_sub(1),
                    "urlRegex": url_regex,
                });
                if !bp.condition.trim().is_empty() {
                    params["condition"] = json!(bp.condition.trim());
                }
                match cdp_call(tr, "Debugger.setBreakpointByUrl", params, Duration::from_secs(2)) {
                    Ok(r) => {
                        if let Some(id) = r.get("breakpointId").and_then(|x| x.as_str()) {
                            new_ids.push(id.to_string());
                            verified_flags.push(true);
                        } else {
                            verified_flags.push(false);
                        }
                    }
                    Err(_) => verified_flags.push(false),
                }
            }
            *v8_bp_ids.lock().unwrap_or_else(|p| p.into_inner()) = new_ids;
            let mut st = inner.lock().unwrap_or_else(|p| p.into_inner());
            for (bp, v) in st.breakpoints.iter_mut().zip(verified_flags.into_iter()) {
                bp.verified = v;
            }
        }
        SessionTransport::PythonTcp { .. } => {
            let items: Vec<Value> = list
                .iter()
                .filter(|b| b.enabled)
                .map(|b| {
                    let abs = Path::new(project_root).join(&b.path).to_string_lossy().to_string();
                    json!({ "path": abs, "line": b.line, "condition": b.condition })
                })
                .collect();
            let ok = py_call(tr, json!({ "cmd": "breakpoints", "items": items }), Duration::from_secs(3)).is_ok();
            let mut st = inner.lock().unwrap_or_else(|p| p.into_inner());
            for bp in &mut st.breakpoints {
                bp.verified = ok && bp.enabled;
            }
        }
    }
}

fn fetch_v8_scopes(tr: &SessionTransport, cf: &Value) -> Vec<Scope> {
    let mut out = vec![];
    let Some(chain) = cf.get("scopeChain").and_then(|x| x.as_array()) else { return out };
    for sc in chain {
        let kind = sc.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if kind == "global" {
            continue;
        }
        let Some(oid) = sc.pointer("/object/objectId").and_then(|x| x.as_str()) else { continue };
        let Ok(props) = cdp_call(
            tr,
            "Runtime.getProperties",
            json!({ "objectId": oid, "ownProperties": true, "generatePreview": true }),
            Duration::from_secs(2),
        ) else {
            continue;
        };
        let mut vars = vec![];
        if let Some(arr) = props.get("result").and_then(|x| x.as_array()) {
            for p in arr.iter().take(40) {
                let name = p.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if name.is_empty() || name == "__proto__" {
                    continue;
                }
                let val_obj = p.get("value").cloned().unwrap_or(Value::Null);
                vars.push(Variable {
                    name,
                    value: format_v8_remote_object(&val_obj),
                    kind: val_obj.get("type").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                });
            }
        }
        let label = match kind {
            "local" => "Local",
            "closure" => "Closure",
            "block" => "Block",
            "script" => "Script",
            "module" => "Module",
            _ => kind,
        };
        out.push(Scope { name: label.to_string(), variables: vars });
    }
    out
}

fn format_v8_remote_object(v: &Value) -> String {
    let t = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
    if t == "undefined" {
        return "undefined".into();
    }
    if let Some(sub) = v.get("subtype").and_then(|x| x.as_str()) {
        if sub == "null" {
            return "null".into();
        }
    }
    if let Some(val) = v.get("value") {
        if let Some(s) = val.as_str() {
            return format!("{:?}", s);
        }
        return val.to_string();
    }
    if let Some(desc) = v.get("description").and_then(|x| x.as_str()) {
        if let Some(props) = v.pointer("/preview/properties").and_then(|x| x.as_array()) {
            let preview = props
                .iter()
                .take(6)
                .map(|p| {
                    format!(
                        "{}: {}",
                        p.get("name").and_then(|x| x.as_str()).unwrap_or(""),
                        p.get("value").and_then(|x| x.as_str()).unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            if !preview.is_empty() {
                return format!("{} {{ {} }}", desc, preview);
            }
        }
        return desc.to_string();
    }
    t.to_string()
}

fn parse_py_scopes(v: &Value) -> Option<Vec<Scope>> {
    let arr = v.get("scopes")?.as_array()?;
    Some(
        arr.iter()
            .map(|sc| Scope {
                name: sc.get("name").and_then(|x| x.as_str()).unwrap_or("Locals").to_string(),
                variables: sc
                    .get("variables")
                    .and_then(|x| x.as_array())
                    .map(|vs| {
                        vs.iter()
                            .map(|x| Variable {
                                name: x.get("name").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                                value: x.get("value").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                                kind: x.get("kind").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect(),
    )
}

/// Discover `.vscode/launch.json` configurations plus smart presets for a project.
pub fn list_configs(project_root: &str) -> Value {
    let mut configs: Vec<Value> = vec![];
    let launch_path = Path::new(project_root).join(".vscode").join("launch.json");
    if let Ok(raw) = std::fs::read_to_string(&launch_path) {
        let cleaned = strip_jsonc(&raw);
        if let Ok(val) = serde_json::from_str::<Value>(&cleaned) {
            if let Some(arr) = val.get("configurations").and_then(|x| x.as_array()) {
                for c in arr {
                    let name = c.get("name").and_then(|x| x.as_str()).unwrap_or("Launch").to_string();
                    let ty = c.get("type").and_then(|x| x.as_str()).unwrap_or("node").to_lowercase();
                    let req = c.get("request").and_then(|x| x.as_str()).unwrap_or("launch").to_lowercase();
                    let runtime = if req == "attach" {
                        "attach"
                    } else if ty.contains("python") || ty == "debugpy" {
                        "python"
                    } else {
                        "node"
                    };
                    let program = c
                        .get("program")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .replace("${workspaceFolder}/", "")
                        .replace("${workspaceFolder}\\", "")
                        .replace("${workspaceFolder}", "");
                    let args: Vec<String> = c
                        .get("args")
                        .and_then(|x| x.as_array())
                        .map(|a| a.iter().filter_map(|s| s.as_str().map(|x| x.to_string())).collect())
                        .unwrap_or_default();
                    let port = c.get("port").and_then(|x| x.as_u64()).map(|n| n as u16);
                    configs.push(json!({
                        "id": format!("launch:{}", name),
                        "name": name,
                        "source": ".vscode/launch.json",
                        "runtime": runtime,
                        "program": program,
                        "args": args,
                        "port": port,
                    }));
                }
            }
        }
    }

    // Smart built-in presets
    configs.push(json!({
        "id": "preset:current-node",
        "name": "Debug active file (Node.js / TS)",
        "source": "built-in",
        "runtime": "node",
        "program": "${file}",
        "args": [],
    }));
    configs.push(json!({
        "id": "preset:current-python",
        "name": "Debug active file (Python)",
        "source": "built-in",
        "runtime": "python",
        "program": "${file}",
        "args": [],
    }));
    configs.push(json!({
        "id": "preset:attach-node",
        "name": "Attach to Node Inspector (:9229)",
        "source": "built-in",
        "runtime": "attach",
        "port": 9229,
    }));

    // Detect package.json scripts as quick debuggable targets
    if let Ok(pkg_raw) = std::fs::read_to_string(Path::new(project_root).join("package.json")) {
        if let Ok(pkg) = serde_json::from_str::<Value>(&pkg_raw) {
            if let Some(scripts) = pkg.get("scripts").and_then(|x| x.as_object()) {
                for key in ["dev", "start", "test"] {
                    if scripts.contains_key(key) {
                        configs.push(json!({
                            "id": format!("npm:{}", key),
                            "name": format!("npm run {} (Node inspect)", key),
                            "source": "package.json",
                            "runtime": "node",
                            "npm_script": key,
                        }));
                    }
                }
            }
        }
    }

    json!({
        "has_launch_json": launch_path.is_file(),
        "configs": configs,
    })
}

fn strip_jsonc(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            out.push(c as char);
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            out.push(c as char);
            i += 1;
        }
    }
    // Strip trailing commas before `}` or `]`
    regex::Regex::new(r",(\s*[}\]])")
        .map(|re| re.replace_all(&out, "$1").to_string())
        .unwrap_or(out)
}

fn build_v8_url_regex(abs_path: &Path) -> String {
    let norm = abs_path.to_string_lossy().replace('\\', "/");
    let mut out = String::with_capacity(norm.len() * 4 + 8);
    for ch in norm.chars() {
        if ch == '/' {
            out.push_str("[/\\\\]");
        } else if ch == ' ' {
            out.push_str("(?: |%20)");
        } else if (cfg!(windows) || cfg!(target_os = "macos")) && ch.is_ascii_alphabetic() {
            out.push('[');
            out.push(ch.to_ascii_lowercase());
            out.push(ch.to_ascii_uppercase());
            out.push(']');
        } else if matches!(ch, '.' | '+' | '*' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\') {
            out.push('\\');
            out.push(ch);
        } else {
            out.push(ch);
        }
    }
    out.push('$');
    out
}

fn normalize_rel(p: &str) -> String {
    p.trim().replace('\\', "/").trim_start_matches("./").to_string()
}

fn resolve_cwd(root: &str, cwd: &str) -> PathBuf {
    if cwd.trim().is_empty() {
        PathBuf::from(root)
    } else {
        let p = PathBuf::from(cwd);
        if p.is_absolute() { p } else { Path::new(root).join(p) }
    }
}

fn resolve_target(root: &str, program: &str) -> Result<PathBuf, String> {
    let p = program.trim();
    if p.is_empty() {
        return Err("No target file specified to debug.".into());
    }
    let pb = PathBuf::from(p);
    let full = if pb.is_absolute() { pb } else { Path::new(root).join(p) };
    if !full.is_file() {
        return Err(format!("Target file not found: {}", full.display()));
    }
    Ok(full)
}

fn url_to_rel_path(url: &str, root: &str) -> String {
    let mut s = url.trim().to_string();
    if let Some(rest) = s.strip_prefix("file:///") {
        s = rest.to_string();
        let looks_like_drive = s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':';
        if !looks_like_drive && !s.starts_with('/') {
            s = format!("/{}", s);
        }
    }
    s = s.replace("%20", " ");
    abs_to_rel_path(&s, root)
}

fn abs_to_rel_path(abs: &str, root: &str) -> String {
    let a = abs.replace('\\', "/");
    let r = root.replace('\\', "/").trim_end_matches('/').to_string();
    if !r.is_empty() {
        let al = a.to_lowercase();
        let rl = format!("{}/", r.to_lowercase());
        if al.starts_with(&rl) {
            return a[rl.len()..].to_string();
        }
    }
    a
}

fn command_exists(name: &str) -> bool {
    let which = if cfg!(windows) { "where" } else { "which" };
    let mut cmd = Command::new(which);
    cmd.arg(name).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

// ------------------------------------------------------------------ minimal RFC-6455 local WebSocket client
struct WsFrame {
    opcode: u8,
    payload: Vec<u8>,
}

fn ws_connect(ws_url: &str) -> Result<TcpStream, String> {
    let rest = ws_url.strip_prefix("ws://").ok_or_else(|| format!("Unsupported WebSocket URL: {}", ws_url))?;
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let mut stream = TcpStream::connect(host_port).map_err(|e| format!("WS connect {}: {}", host_port, e))?;
    stream.set_nodelay(true).ok();
    let key = "dGhlIHNhbXBsZSBub25jZQ==";
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        path, host_port, key
    );
    stream.write_all(req.as_bytes()).map_err(|e| format!("WS handshake write: {}", e))?;
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).map_err(|e| format!("WS handshake read: {}", e))?;
        buf.push(byte[0]);
        if buf.len() > 8192 {
            return Err("WS handshake header too large".into());
        }
    }
    let header = String::from_utf8_lossy(&buf);
    if !header.contains("101") {
        return Err(format!("WS upgrade rejected: {}", header.lines().next().unwrap_or("")));
    }
    Ok(stream)
}

fn ws_write_frame(writer: &Arc<Mutex<TcpStream>>, opcode: u8, payload: &[u8]) -> Result<(), String> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len <= 125 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask = [0x37u8, 0xfa, 0x21, 0x3d];
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i & 3]);
    }
    let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
    w.write_all(&frame).map_err(|e| format!("WS write: {}", e))?;
    w.flush().map_err(|e| format!("WS flush: {}", e))
}

fn ws_read_frame(stream: &mut TcpStream) -> Result<WsFrame, String> {
    let mut acc_opcode = 0u8;
    let mut acc_payload = Vec::new();
    loop {
        let mut h = [0u8; 2];
        stream.read_exact(&mut h).map_err(|e| format!("WS read: {}", e))?;
        let fin = (h[0] & 0x80) != 0;
        let opcode = h[0] & 0x0f;
        let masked = (h[1] & 0x80) != 0;
        let mut len = (h[1] & 0x7f) as u64;
        if len == 126 {
            let mut b = [0u8; 2];
            stream.read_exact(&mut b).map_err(|e| e.to_string())?;
            len = u16::from_be_bytes(b) as u64;
        } else if len == 127 {
            let mut b = [0u8; 8];
            stream.read_exact(&mut b).map_err(|e| e.to_string())?;
            len = u64::from_be_bytes(b);
        }
        let mut mask = [0u8; 4];
        if masked {
            stream.read_exact(&mut mask).map_err(|e| e.to_string())?;
        }
        let mut data = vec![0u8; len as usize];
        stream.read_exact(&mut data).map_err(|e| e.to_string())?;
        if masked {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
        if opcode != 0 {
            acc_opcode = opcode;
        }
        acc_payload.extend_from_slice(&data);
        if fin {
            return Ok(WsFrame { opcode: acc_opcode, payload: acc_payload });
        }
    }
}

// ------------------------------------------------------------------ embedded Python bdb debugger bridge
const PYTHON_BDB_BRIDGE: &str = r#"
import bdb, json, os, socket, sys, traceback

port = int(os.environ['KEYSTONE_DBG_PORT'])
stop_entry = os.environ.get('KEYSTONE_DBG_STOP_ENTRY') == '1'
target = os.path.abspath(sys.argv[1])
sys.argv = sys.argv[1:]
sys.path.insert(0, os.path.dirname(target))

sock = socket.create_connection(('127.0.0.1', port))
f_in = sock.makefile('r', encoding='utf-8')
f_out = sock.makefile('w', encoding='utf-8')

def send(obj):
    f_out.write(json.dumps(obj) + '\n')
    f_out.flush()

def fmt_vars(d):
    out = []
    for k, v in list(d.items())[:40]:
        if str(k).startswith('__'): continue
        try: val = repr(v)[:240]
        except Exception: val = '<unprintable>'
        out.append({'name': str(k), 'value': val, 'kind': type(v).__name__})
    return out

class KSDebug(bdb.Bdb):
    def __init__(self):
        super().__init__()
        self.frames = []
        self.ready = False
        self.started_run = False

    def apply_bps(self, items):
        self.clear_all_breaks()
        for it in items:
            p = self.canonic(it['path'])
            cond = (it.get('condition') or '').strip() or None
            self.set_break(p, int(it['line']), cond=cond)

    def handle_loop(self, cur_frame):
        stack, _ = self.get_stack(cur_frame, None)
        user_frames = [
            fr for fr, _ in reversed(stack)
            if fr.f_code.co_filename != '<string>' and not fr.f_code.co_filename.endswith('bdb.py')
        ]
        self.frames = user_frames
        frames_json = [
            {'id': str(i), 'name': fr.f_code.co_name, 'path': os.path.abspath(fr.f_code.co_filename), 'line': fr.f_lineno}
            for i, fr in enumerate(user_frames)
        ]
        scopes = []
        if user_frames:
            scopes.append({'name': 'Locals', 'variables': fmt_vars(user_frames[0].f_locals)})
            scopes.append({'name': 'Globals', 'variables': fmt_vars(user_frames[0].f_globals)})
        send({'event': 'paused', 'frames': frames_json, 'scopes': scopes})
        for raw in f_in:
            if not raw.strip(): continue
            msg = json.loads(raw)
            mid = msg.get('id')
            cmd = msg.get('cmd')
            if cmd == 'breakpoints':
                self.apply_bps(msg.get('items', []))
                send({'id': mid, 'ok': True})
            elif cmd == 'continue':
                send({'id': mid, 'ok': True})
                send({'event': 'resumed'})
                self.set_continue()
                return
            elif cmd == 'step_over':
                send({'id': mid, 'ok': True})
                send({'event': 'resumed'})
                self.set_next(cur_frame)
                return
            elif cmd == 'step_into':
                send({'id': mid, 'ok': True})
                send({'event': 'resumed'})
                self.set_step()
                return
            elif cmd == 'step_out':
                send({'id': mid, 'ok': True})
                send({'event': 'resumed'})
                self.set_return(cur_frame)
                return
            elif cmd == 'scopes':
                idx = int(msg.get('frame_id', 0))
                fr = self.frames[idx] if 0 <= idx < len(self.frames) else cur_frame
                send({'id': mid, 'scopes': [
                    {'name': 'Locals', 'variables': fmt_vars(fr.f_locals)},
                    {'name': 'Globals', 'variables': fmt_vars(fr.f_globals)},
                ]})
            elif cmd == 'eval':
                idx = int(msg.get('frame_idx', 0))
                fr = self.frames[idx] if 0 <= idx < len(self.frames) else cur_frame
                try:
                    val = eval(msg['expr'], fr.f_globals, fr.f_locals)
                    send({'id': mid, 'ok': True, 'value': repr(val)[:500], 'kind': type(val).__name__})
                except Exception as e:
                    send({'id': mid, 'ok': False, 'value': f'{type(e).__name__}: {e}', 'kind': 'error'})

    def user_line(self, frame):
        fn = frame.f_code.co_filename
        if fn == '<string>' or fn.endswith('bdb.py'):
            return
        if not self.ready:
            return
        if not self.started_run:
            self.started_run = True
            if not stop_entry and not self.break_here(frame):
                self.set_continue()
                return
        self.handle_loop(frame)

dbg = KSDebug()
# Receive initial breakpoints + start command before executing script
for raw in f_in:
    if not raw.strip(): continue
    msg = json.loads(raw)
    mid = msg.get('id')
    cmd = msg.get('cmd')
    if cmd == 'breakpoints':
        dbg.apply_bps(msg.get('items', []))
        send({'id': mid, 'ok': True})
    elif cmd == 'start':
        send({'id': mid, 'ok': True})
        break

dbg.ready = True
with open(target, 'rb') as fp:
    code = compile(fp.read(), target, 'exec')
globs = {'__name__': '__main__', '__file__': target}
try:
    dbg.run(code, globs, globs)
except bdb.BdbQuit:
    pass
except Exception:
    traceback.print_exc()
finally:
    sys.settrace(None)
    send({'event': 'exited'})
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_jsonc_handles_comments_and_trailing_commas() {
        let src = r#"{
            // comment
            "configurations": [
                { "name": "App", "type": "node", /* inline */ },
            ],
        }"#;
        let v: Value = serde_json::from_str(&strip_jsonc(src)).expect("valid json");
        assert_eq!(v["configurations"][0]["name"], "App");
    }

    #[test]
    fn url_and_abs_paths_normalize_relative_to_project() {
        assert_eq!(
            url_to_rel_path("file:///C:/Users/dev/app/src/index.ts", "C:\\Users\\dev\\app"),
            "src/index.ts"
        );
        assert_eq!(
            url_to_rel_path("file:///C:/Users/dev/My%20App/src/index.mjs", "C:\\Users\\dev\\My App"),
            "src/index.mjs"
        );
        assert_eq!(
            url_to_rel_path("file:///Users/dev/My%20App/src/index.mjs", "/Users/dev/My App"),
            "src/index.mjs"
        );
        assert_eq!(abs_to_rel_path("C:\\repo\\main.py", "C:\\repo"), "main.py");
        assert_eq!(abs_to_rel_path("/Users/dev/repo/main.py", "/Users/dev/repo"), "main.py");
    }

    #[test]
    fn v8_url_regex_matches_encoded_file_urls_without_pcre_flags() {
        let pat = build_v8_url_regex(Path::new("C:\\Users\\dev\\Feather Framework\\__ks_dbg_verify.mjs"));
        assert!(!pat.contains("(?i)"), "V8 RegExp rejects PCRE (?i) flags");
        let re = regex::Regex::new(&pat).expect("valid regex");
        assert!(re.is_match("file:///C:/Users/dev/Feather%20Framework/__ks_dbg_verify.mjs"));
        if cfg!(windows) || cfg!(target_os = "macos") {
            assert!(re.is_match("file:///c:/users/dev/feather%20framework/__ks_dbg_verify.mjs"));
        }
        assert!(re.is_match("C:\\Users\\dev\\Feather Framework\\__ks_dbg_verify.mjs"));

        let mac_pat = build_v8_url_regex(Path::new("/Users/dev/My App/index.mjs"));
        let mac_re = regex::Regex::new(&mac_pat).expect("valid mac regex");
        assert!(mac_re.is_match("file:///Users/dev/My%20App/index.mjs"));
    }
}
