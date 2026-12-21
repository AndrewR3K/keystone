//! Seat router: runs one turn of a thread on a local agent CLI and normalises its event stream.
//!
//! Every seat is driven through its own non-interactive mode, using the login the CLI already has:
//!   claude  -p --output-format stream-json --verbose --include-partial-messages [--resume <id>]
//!   codex   exec --json [resume <id>]
//!   gemini  --output-format stream-json
//!   copilot --output-format json
//!   ollama  HTTP /api/chat (local, text only)
//!
//! Normalised thread events (what frontends render):
//!   user      {text, memories[], route{tier, model, reasons, note}}
//!   status    {text}
//!   delta     {id, k: "text"|"thinking", text}            (live only, never stored)
//!   text      {id, text}
//!   thinking  {id, text}
//!   tool      {id, name, summary, input?, status, output?, output_tokens?, sub?}
//!   error     {text}
//!   turn_end  {ok, error?, usage{..}, ctx_tokens, ctx_window, cost_usd?, duration_ms, model, requests}
//!   handoff   {thread_id}

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::guardrails::{self, RuntimeBundle};
use crate::seats::Seat;
use crate::store::{Event, Project, Store, Thread};
use crate::util::{command, est_tokens, home_dir, kill_tree, now_ms, truncate, truncate_middle, which};
use crate::{git, memory, tiering, Engine};

// ---------------------------------------------------------------------------------------------
// Live thread state + long-poll hub
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct QueuedMessage {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Value>,
}

pub struct Live {
    seq: Mutex<i64>,
    ephemeral: Mutex<Vec<Event>>,
    version: Mutex<u64>,
    cv: Condvar,
    pub running: AtomicBool,
    pub cancelled: AtomicBool,
    pub pid: Mutex<Option<u32>>,
    pub queue: Mutex<Vec<QueuedMessage>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Live {
    fn new(start_seq: i64) -> Live {
        Live {
            seq: Mutex::new(start_seq),
            ephemeral: Mutex::new(vec![]),
            version: Mutex::new(0),
            cv: Condvar::new(),
            running: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            pid: Mutex::new(None),
            queue: Mutex::new(vec![]),
        }
    }

    pub fn emit(&self, store: &Store, thread_id: &str, kind: &str, data: Value, persist: bool) -> i64 {
        let seq = {
            let mut s = lock(&self.seq);
            *s += 1;
            *s
        };
        let ev = Event { seq, ts: now_ms(), kind: kind.to_string(), data };
        if persist {
            store.insert_event(thread_id, &ev);
        } else {
            lock(&self.ephemeral).push(ev);
        }
        *lock(&self.version) += 1;
        self.cv.notify_all();
        seq
    }

    pub fn set_phase(&self, store: &Store, thread_id: &str, label: &str, detail: &str) {
        self.emit_phase(store, thread_id, label, detail);
    }

    fn emit_phase(&self, store: &Store, thread_id: &str, label: &str, detail: &str) {
        let mut eph = lock(&self.ephemeral);
        eph.retain(|e| e.kind != "phase");
        drop(eph);
        let _ = self.emit(store, thread_id, "phase", json!({ "label": label, "detail": detail }), false);
    }

    fn drop_deltas(&self, block_id: &str) {
        lock(&self.ephemeral).retain(|e| e.data.get("id").and_then(|x| x.as_str()) != Some(block_id));
    }

    fn clear_ephemeral(&self) {
        lock(&self.ephemeral).clear();
    }

    pub fn events_after(&self, store: &Store, thread_id: &str, after: i64) -> Vec<Event> {
        let mut out = store.events_after(thread_id, after);
        out.extend(lock(&self.ephemeral).iter().filter(|e| e.seq > after).cloned());
        out.sort_by_key(|e| e.seq);
        out
    }

    /// Long-poll: return as soon as there is something newer than `after`, or after `timeout`.
    pub fn wait_events(&self, store: &Store, thread_id: &str, after: i64, timeout: Duration) -> Vec<Event> {
        let deadline = Instant::now() + timeout;
        loop {
            let seen = *lock(&self.version);
            let evs = self.events_after(store, thread_id, after);
            if !evs.is_empty() {
                return evs;
            }
            let mut guard = lock(&self.version);
            while *guard == seen {
                let now = Instant::now();
                if now >= deadline {
                    return vec![];
                }
                let (g, _) = self.cv.wait_timeout(guard, deadline - now).unwrap_or_else(|p| p.into_inner());
                guard = g;
            }
        }
    }
}

#[derive(Default)]
pub struct Hub {
    map: Mutex<HashMap<String, Arc<Live>>>,
}

impl Hub {
    pub fn live(&self, store: &Store, thread_id: &str) -> Arc<Live> {
        let mut m = lock(&self.map);
        if let Some(l) = m.get(thread_id) {
            return l.clone();
        }
        let l = Arc::new(Live::new(store.max_seq(thread_id)));
        m.insert(thread_id.to_string(), l.clone());
        l
    }

    pub fn is_running(&self, thread_id: &str) -> bool {
        lock(&self.map).get(thread_id).map(|l| l.running.load(Ordering::SeqCst)).unwrap_or(false)
    }

    pub fn is_cancelled(&self, thread_id: &str) -> bool {
        lock(&self.map).get(thread_id).map(|l| l.cancelled.load(Ordering::SeqCst)).unwrap_or(false)
    }

    pub fn running_ids(&self) -> Vec<String> {
        lock(&self.map)
            .iter()
            .filter(|(_, l)| l.running.load(Ordering::SeqCst))
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub fn forget(&self, thread_id: &str) {
        lock(&self.map).remove(thread_id);
    }
}

// ---------------------------------------------------------------------------------------------
// Turn outcome
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub struct Usage {
    /// Uncached input tokens.
    pub input: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub output: i64,
}

#[derive(Debug, Default)]
struct Outcome {
    ok: bool,
    error: Option<String>,
    session: Option<String>,
    model: Option<String>,
    usage: Usage,
    ctx_tokens: i64,
    ctx_window: i64,
    cost_usd: Option<f64>,
    requests: i64,
    final_text: String,
    saw_result: bool,
}

struct Sink<'a> {
    eng: &'a Engine,
    live: &'a Live,
    thread_id: &'a str,
    out: Outcome,
    /// tool id -> name, so results can be attributed.
    tools: HashMap<String, String>,
    /// Project folder, stripped from tool summaries so rows read as repo-relative paths.
    root: String,
    /// Sequence number of this turn's user event: unique per turn, including turns that were
    /// stopped or failed, so item ids built from it never collide with an earlier turn's.
    turn: i64,
    /// Files edited during this turn (used for post-turn auto-formatting on non-hook CLIs).
    edited_files: Vec<String>,
    /// Files read or edited during this turn (used for thread stale-context drift tracking).
    touched_files: Vec<String>,
    /// False for ephemeral internal turns (e.g. Memory Dream reflection) so events never hit SQLite.
    persist: bool,
}

/// Remove the project folder prefix (either slash style, any case on Windows) from a summary line.
fn strip_root(text: &str, root: &str) -> String {
    let root = root.trim_end_matches(['/', '\\']);
    if root.len() < 4 {
        return text.to_string();
    }
    let norm = |x: &str| x.replace('\\', "/").to_lowercase();
    let (hay, needle) = (norm(text), norm(root));
    // Byte offsets only line up when lowercasing kept lengths, which holds for ASCII paths.
    if hay.len() != text.len() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(pos) = hay[i..].find(&needle) {
        let start = i + pos;
        let end = start + needle.len();
        out.push_str(&text[i..start]);
        match hay.as_bytes().get(end) {
            Some(b'/') => i = end + 1,
            None => {
                out.push('.');
                i = end;
            }
            _ => {
                out.push_str(&text[start..end]);
                i = end;
            }
        }
    }
    out.push_str(&text[i..]);
    out
}

impl<'a> Sink<'a> {
    fn emit(&self, kind: &str, data: Value, persist: bool) {
        if !self.persist {
            return;
        }
        self.live.emit(&self.eng.store, self.thread_id, kind, data, persist);
    }
    fn note_touched(&mut self, raw: &str) {
        let rel = strip_root(raw.trim(), &self.root).replace('\\', "/").trim_start_matches("./").to_string();
        if rel.is_empty() || rel.len() > 200 || rel.contains("..") || rel.starts_with('/') || rel.contains(':') {
            return;
        }
        if !self.touched_files.iter().any(|x| x.eq_ignore_ascii_case(&rel)) && self.touched_files.len() < 40 {
            self.touched_files.push(rel);
        }
    }
    fn status(&self, text: &str) {
        self.emit("status", json!({ "text": text }), true);
    }
    fn phase(&self, label: &str, detail: &str) {
        let clean = strip_root(detail, &self.root);
        let clean = truncate(clean.trim(), 180);
        self.live.emit_phase(&self.eng.store, &self.thread_id, label, &clean);
    }
    fn error(&self, text: &str) {
        self.emit("error", json!({ "text": text }), true);
    }
    fn delta(&self, id: &str, k: &str, text: &str) {
        if !text.is_empty() {
            self.emit("delta", json!({ "id": id, "k": k, "text": text }), false);
        }
    }
    fn text(&mut self, id: &str, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.emit("text", json!({ "id": id, "text": text }), true);
        self.live.drop_deltas(id);
        self.out.final_text = text.to_string();
    }
    fn thinking(&self, id: &str, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.emit("thinking", json!({ "id": id, "text": truncate(text, 12_000) }), true);
        self.live.drop_deltas(id);
    }
    fn tool_start(&mut self, id: &str, name: &str, summary: &str, input: Option<&Value>, sub: bool) {
        self.tools.insert(id.to_string(), name.to_string());
        let summary = strip_root(summary, &self.root);
        let mut d = json!({ "id": id, "name": name, "summary": truncate(&summary, 600), "status": "running" });
        if let Some(i) = input {
            for key in ["file_path", "path", "notebook_path"] {
                if let Some(p) = i.get(key).and_then(|x| x.as_str()) {
                    self.note_touched(p);
                }
            }
            d["input"] = Value::String(truncate(&i.to_string(), 2000));
        }
        if sub {
            d["sub"] = Value::Bool(true);
        }
        self.emit("tool", d, true);
    }
    fn tool_end(&mut self, id: &str, ok: bool, output: &str) {
        let name = self.tools.get(id).cloned().unwrap_or_default();
        let mut d = json!({
            "id": id,
            "status": if ok { "ok" } else { "error" },
            "output": truncate_middle(output, 6000),
            "output_tokens": est_tokens(output.len()),
        });
        if !name.is_empty() {
            d["name"] = Value::String(name);
        }
        self.emit("tool", d, true);
    }
}

fn s<'v>(v: &'v Value, key: &str) -> &'v str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}
fn n(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(|x| x.as_i64()).unwrap_or(0)
}

/// Extract a quick human-readable target (`file_path`, `command`, `pattern`, `query`, `url`)
/// from an incomplete streaming JSON tool-input buffer so the user sees what a tool is preparing
/// immediately instead of waiting 15+ seconds for the full file edit payload to finish generating.
fn extract_partial_tool_hint(frag: &str) -> Option<String> {
    for key in ["file_path", "path", "command", "cmd", "pattern", "query", "url", "description"] {
        let needle = format!("\"{}\"", key);
        let Some(pos) = frag.find(&needle) else { continue };
        let rest = &frag[pos + needle.len()..];
        let Some(colon) = rest.find(':') else { continue };
        let after = rest[colon + 1..].trim_start();
        if !after.starts_with('"') {
            continue;
        }
        let mut out = String::new();
        let mut esc = false;
        for ch in after[1..].chars() {
            if esc {
                match ch {
                    'n' => out.push(' '),
                    't' => out.push(' '),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    other => out.push(other),
                }
                esc = false;
                continue;
            }
            if ch == '\\' {
                esc = true;
                continue;
            }
            if ch == '"' {
                let clean = out.trim();
                if !clean.is_empty() {
                    return Some(clean.to_string());
                }
                break;
            }
            out.push(ch);
            if out.len() >= 140 {
                let clean = out.trim();
                if !clean.is_empty() {
                    return Some(clean.to_string());
                }
                break;
            }
        }
    }
    None
}

/// One-line description of a tool call from its input object.
fn tool_summary(input: &Value) -> String {
    for key in ["command", "file_path", "path", "notebook_path", "pattern", "query", "url", "prompt", "description", "skill", "subject", "code"] {
        if let Some(v) = input.get(key).and_then(|x| x.as_str()) {
            if !v.is_empty() {
                let extra = match key {
                    "pattern" => input.get("path").and_then(|x| x.as_str()).map(|p| format!("  in {}", p)).unwrap_or_default(),
                    "file_path" => match (input.get("offset").and_then(|x| x.as_i64()), input.get("limit").and_then(|x| x.as_i64())) {
                        (Some(o), Some(l)) => format!("  lines {}–{}", o, o + l),
                        (None, Some(l)) => format!("  first {} lines", l),
                        _ => String::new(),
                    },
                    _ => String::new(),
                };
                return format!("{}{}", v.lines().next().unwrap_or(v), extra);
            }
        }
    }
    let t = input.to_string();
    if t == "{}" || t == "null" {
        String::new()
    } else {
        truncate(&t, 200)
    }
}

/// Text of a tool_result / message content value (string or block array).
fn content_text(v: &Value) -> String {
    match v {
        Value::String(t) => t.clone(),
        Value::Array(arr) => {
            let mut out = String::new();
            for b in arr {
                match s(b, "type") {
                    "text" => {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str(s(b, "text"));
                    }
                    "image" => out.push_str("[image]"),
                    _ => {}
                }
            }
            out
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Process plumbing
// ---------------------------------------------------------------------------------------------

/// npm installs `.cmd` shims on Windows. Unwrap them directly so we avoid cmd.exe quoting limits
/// and an extra process layer: native binaries (`.exe`/`.com`, e.g. Claude Code) run directly,
/// while JS entrypoints (`.js`/`.mjs`/`.cjs`, e.g. Codex/Gemini/Copilot) run via `node`.
fn resolve_program(path: &str) -> (PathBuf, Vec<String>) {
    let p = PathBuf::from(path);
    if cfg!(windows) && path.to_lowercase().ends_with(".cmd") {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Some(idx) = text.find("%dp0%\\node_modules") {
                let rest = &text[idx + "%dp0%\\".len()..];
                if let Some(end) = rest.find('"') {
                    let target = p.parent().unwrap_or(Path::new(".")).join(&rest[..end]);
                    if target.is_file() {
                        let ext = target
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        // Native binary shims (e.g. `@anthropic-ai/claude-code/bin/claude.exe`)
                        // must be executed directly, never passed to `node`.
                        if matches!(ext.as_str(), "exe" | "com") {
                            return (target, vec![]);
                        }
                        if matches!(ext.as_str(), "js" | "mjs" | "cjs")
                            || text.contains("node.exe")
                            || text.contains("%_prog%")
                        {
                            let local_node = p.parent().unwrap_or(Path::new(".")).join("node.exe");
                            let node = if local_node.is_file() { Some(local_node) } else { which("node") };
                            if let Some(node) = node {
                                return (node, vec![target.to_string_lossy().to_string()]);
                            }
                        }
                    }
                }
            }
        }
    }
    (p, vec![])
}

/// If Keystone itself was started from inside an agent session, don't leak that session's
/// control variables into the CLIs it launches.
fn scrub_env(cmd: &mut Command) {
    if std::env::var_os("CLAUDECODE").is_none() {
        return;
    }
    for (k, _) in std::env::vars_os() {
        let key = k.to_string_lossy().to_string();
        if key.starts_with("CLAUDE_") || key == "CLAUDECODE" || key == "ANTHROPIC_BASE_URL" {
            cmd.env_remove(&k);
        }
    }
}

struct ProcResult {
    exit_ok: bool,
    stderr_tail: String,
    stray: String,
}

/// Spawn, feed the prompt on stdin, hand each stdout line to `on_line`.
fn run_process(live: &Live, mut cmd: Command, stdin_text: Option<&str>, mut on_line: impl FnMut(&str)) -> Result<ProcResult, String> {
    cmd.stdin(if stdin_text.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start the CLI: {}", e))?;
    *lock(&live.pid) = Some(child.id());

    if let (Some(text), Some(mut stdin)) = (stdin_text, child.stdin.take()) {
        let owned = text.to_string();
        std::thread::spawn(move || {
            let _ = stdin.write_all(owned.as_bytes());
            let _ = stdin.flush();
        });
    }
    let mut stderr = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(e) = stderr.as_mut() {
            let mut bytes = vec![];
            let _ = e.read_to_end(&mut bytes);
            buf = String::from_utf8_lossy(&bytes).to_string();
        }
        buf
    });

    let stdout = child.stdout.take().ok_or("no stdout")?;
    let mut reader = BufReader::with_capacity(1 << 16, stdout);
    let mut line: Vec<u8> = Vec::with_capacity(8192);
    let mut stray = String::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        let t = text.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('{') {
            on_line(t);
        } else if stray.len() < 4000 {
            stray.push_str(t);
            stray.push('\n');
        }
        if live.cancelled.load(Ordering::SeqCst) {
            break;
        }
    }
    if live.cancelled.load(Ordering::SeqCst) {
        kill_tree(child.id());
        let _ = child.kill();
    }
    let status = child.wait().ok();
    *lock(&live.pid) = None;
    let stderr_all = err_thread.join().unwrap_or_default();
    let tail_start = stderr_all.len().saturating_sub(3000);
    let mut ts = tail_start;
    while ts < stderr_all.len() && !stderr_all.is_char_boundary(ts) {
        ts += 1;
    }
    Ok(ProcResult { exit_ok: status.map(|s| s.success()).unwrap_or(false), stderr_tail: stderr_all[ts..].trim().to_string(), stray })
}

fn seat_model_ctx(seat: &Seat, model: &str) -> i64 {
    seat.models.iter().find(|m| m.id == model).map(|m| m.ctx).unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------------------------

fn run_claude(sink: &mut Sink, seat: &Seat, thread: &Thread, project: &Project, model: &str, effort: &str, prompt: &str, bundle: &RuntimeBundle) -> Result<ProcResult, String> {
    let (program, pre) = resolve_program(&seat.path);
    let mut cmd = command(&program);
    cmd.args(pre);
    cmd.args(["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages"]);
    if !model.is_empty() && model != "default" {
        cmd.args(["--model", model]);
    }
    let claude_effort = match effort {
        "none" | "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    };
    if let Some(eff) = claude_effort {
        cmd.args(["--effort", eff]);
    }
    let norm_mode = crate::approvals::normalize_mode(&thread.mode);
    let pm = match norm_mode {
        "plan" => "plan",
        "turbo" => "bypassPermissions",
        _ => "acceptEdits",
    };
    cmd.args(["--permission-mode", pm]);
    if !thread.cli_session.is_empty() {
        cmd.args(["--resume", &thread.cli_session]);
    }
    if let Some(settings_path) = &bundle.claude_settings {
        cmd.arg("--settings").arg(settings_path);
    }
    if let Some(plugin_dir) = &bundle.claude_plugin_dir {
        cmd.arg("--plugin-dir").arg(plugin_dir);
    }
    if !bundle.rules_prompt.is_empty() {
        cmd.args(["--append-system-prompt", &bundle.rules_prompt]);
    }
    if bundle.policy.in_app_browser {
        // Turn off Claude Code's external Chrome extension so web navigation stays in Keystone's in-app browser.
        cmd.arg("--no-chrome");
    }
    if sink.eng.setting_bool("claude.lean", false) {
        // Lean mode: skip MCP servers and skills so their tool definitions aren't re-sent on every request.
        // Hard guardrails in `--settings` still apply at zero token cost.
        cmd.args(["--strict-mcp-config", "--disable-slash-commands"]);
    } else if let Some(mcp_cfg) = crate::workstation::materialize_mcp_config(
        &sink.eng.data_dir,
        &sink.eng.store,
        &sink.eng.api_url(),
        bundle.policy.in_app_browser || bundle.policy.computer_use,
    ) {
        cmd.arg("--mcp-config").arg(mcp_cfg);
    }
    cmd.env("KEYSTONE_API_URL", sink.eng.api_url());
    cmd.env("KEYSTONE_THREAD_ID", &thread.id);
    cmd.env("KEYSTONE_PROJECT_ID", &project.id);
    cmd.env("KEYSTONE_MODE", norm_mode);
    cmd.env("KEYSTONE_SEAT", "claude");
    cmd.current_dir(&project.path);
    scrub_env(&mut cmd);

    let mut blocks: HashMap<String, usize> = HashMap::new();
    let mut pending_tools: HashMap<String, (String, String, bool)> = HashMap::new();
    let mut last_ctx = 0i64;
    let mut requests = 0i64;
    let live = sink.live;
    sink.phase("Connecting to Claude Code", model);
    let res = run_process(live, cmd, Some(prompt), |line| {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        let sub = v.get("parent_tool_use_id").map(|x| !x.is_null()).unwrap_or(false);
        match s(&v, "type") {
            "system" => match s(&v, "subtype") {
                "init" => {
                    sink.out.session = Some(s(&v, "session_id").to_string());
                    sink.out.model = Some(s(&v, "model").to_string());
                    sink.phase("Thinking", s(&v, "model"));
                }
                "api_retry" => sink.status("The API asked for a retry. Waiting…"),
                "task_started" | "task_progress" => {
                    let desc = s(&v, "description");
                    let desc = if desc.is_empty() { s(&v, "summary") } else { desc };
                    if !desc.is_empty() {
                        sink.phase("Subagent", desc);
                    }
                }
                "hook_started" => {
                    let hn = s(&v, "hook_name");
                    if !hn.is_empty() {
                        sink.phase("Running hook", hn);
                    }
                }
                _ => {}
            },
            "stream_event" => {
                if sub {
                    return;
                }
                let ev = &v["event"];
                let mid = s(&v, "api_message_id");
                match s(ev, "type") {
                    "content_block_start" => {
                        let id = format!("{}:{}", mid, n(ev, "index"));
                        let cb = &ev["content_block"];
                        match s(cb, "type") {
                            "thinking" => sink.phase("Thinking", ""),
                            "text" => sink.phase("Writing reply", ""),
                            "tool_use" => {
                                let tname = s(cb, "name").to_string();
                                if !tname.is_empty() {
                                    sink.phase(&format!("Preparing {}", tname), "");
                                    pending_tools.insert(id, (tname, String::new(), false));
                                }
                            }
                            _ => {}
                        }
                    }
                    "content_block_delta" => {
                        let id = format!("{}:{}", mid, n(ev, "index"));
                        let d = &ev["delta"];
                        match s(d, "type") {
                            "text_delta" => sink.delta(&id, "text", s(d, "text")),
                            "thinking_delta" => sink.delta(&id, "thinking", s(d, "thinking")),
                            "input_json_delta" => {
                                if let Some((tname, buf, hinted)) = pending_tools.get_mut(&id) {
                                    if !*hinted && buf.len() < 1200 {
                                        buf.push_str(s(d, "partial_json"));
                                        if let Some(hint) = extract_partial_tool_hint(buf) {
                                            *hinted = true;
                                            let lbl = format!("Preparing {}", tname);
                                            sink.phase(&lbl, &hint);
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    "content_block_stop" => {
                        let id = format!("{}:{}", mid, n(ev, "index"));
                        pending_tools.remove(&id);
                    }
                    "message_delta" => {
                        let u = &ev["usage"];
                        if u.is_object() {
                            last_ctx = n(u, "input_tokens") + n(u, "cache_read_input_tokens") + n(u, "cache_creation_input_tokens") + n(u, "output_tokens");
                            requests += 1;
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                let msg = &v["message"];
                let mid = s(msg, "id").to_string();
                if let Some(arr) = msg.get("content").and_then(|x| x.as_array()) {
                    for b in arr {
                        let idx = blocks.entry(mid.clone()).or_insert(0);
                        let id = format!("{}:{}", mid, *idx);
                        *idx += 1;
                        match s(b, "type") {
                            "text" if !sub => sink.text(&id, s(b, "text")),
                            "thinking" if !sub => sink.thinking(&id, s(b, "thinking")),
                            "tool_use" => {
                                let input = b.get("input").cloned().unwrap_or(Value::Null);
                                sink.tool_start(s(b, "id"), s(b, "name"), &tool_summary(&input), Some(&input), sub);
                            }
                            _ => {}
                        }
                    }
                }
            }
            "user" => {
                if let Some(arr) = v["message"].get("content").and_then(|x| x.as_array()) {
                    for b in arr {
                        if s(b, "type") == "tool_result" {
                            let is_err = b.get("is_error").and_then(|x| x.as_bool()).unwrap_or(false);
                            sink.tool_end(s(b, "tool_use_id"), !is_err, &content_text(&b["content"]));
                        }
                    }
                }
            }
            "rate_limit_event" => {
                if let Some(info) = v.get("rate_limit_info") {
                    let _ = sink.eng.store.set_setting("limits.claude", &json!({ "at": now_ms(), "info": info }).to_string());
                }
            }
            "result" => {
                sink.out.saw_result = true;
                let u = &v["usage"];
                sink.out.usage = Usage {
                    input: n(u, "input_tokens"),
                    cache_read: n(u, "cache_read_input_tokens"),
                    cache_write: n(u, "cache_creation_input_tokens"),
                    output: n(u, "output_tokens"),
                };
                // Newer CLIs report this turn's usage per model; that also names the model that really
                // ran (plan mode, for one, runs Sonnet when Haiku was asked for).
                let turn = v.get("model_usage_since_last_result").and_then(|x| x.as_object()).filter(|m| !m.is_empty());
                if let Some(per_model) = turn {
                    let mut total = 0.0;
                    let mut top: Option<(&String, f64)> = None;
                    for (name, mv) in per_model {
                        let c = mv.get("costUSD").and_then(|x| x.as_f64()).unwrap_or(0.0);
                        total += c;
                        if top.map(|(_, best)| c > best).unwrap_or(true) {
                            top = Some((name, c));
                        }
                    }
                    sink.out.cost_usd = Some(total);
                    if let Some((name, _)) = top {
                        sink.out.model = Some(name.clone());
                    }
                } else {
                    // Older CLIs only give total_cost_usd, which covers the whole CLI session including
                    // turns before a --resume. A thread maps to one CLI session, so what it has already
                    // booked is the prior total.
                    sink.out.cost_usd = v.get("total_cost_usd").and_then(|x| x.as_f64()).map(|total| {
                        if !thread.cli_session.is_empty() && total + 1e-9 >= thread.cost_usd {
                            total - thread.cost_usd
                        } else {
                            total
                        }
                    });
                }
                if !s(&v, "session_id").is_empty() {
                    sink.out.session = Some(s(&v, "session_id").to_string());
                }
                if let Some(mu) = v.get("modelUsage").and_then(|x| x.as_object()) {
                    for (_, mv) in mu {
                        sink.out.ctx_window = sink.out.ctx_window.max(n(mv, "contextWindow"));
                    }
                }
                let is_err = v.get("is_error").and_then(|x| x.as_bool()).unwrap_or(false);
                sink.out.ok = !is_err;
                if is_err {
                    let mut msg = s(&v, "result").to_string();
                    if msg.is_empty() {
                        msg = format!("Claude ended the turn with: {}", s(&v, "subtype"));
                    }
                    sink.out.error = Some(msg);
                } else if sink.out.final_text.is_empty() {
                    sink.out.final_text = s(&v, "result").to_string();
                }
            }
            _ => {}
        }
    })?;
    sink.out.ctx_tokens = last_ctx;
    sink.out.requests = requests.max(1);
    Ok(res)
}

// ---------------------------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------------------------

fn clean_shell(cmd: &str) -> String {
    // Codex on Windows wraps every command in a PowerShell launcher; show the command itself.
    if let Some(i) = cmd.find("-Command ") {
        let inner = cmd[i + 9..].trim();
        return inner.trim_matches(|c| c == '\'' || c == '"').to_string();
    }
    if let Some(rest) = cmd.strip_prefix("bash -lc ") {
        return rest.trim_matches(|c| c == '\'' || c == '"').to_string();
    }
    cmd.to_string()
}

fn run_codex(sink: &mut Sink, seat: &Seat, thread: &Thread, project: &Project, model: &str, effort: &str, prompt: &str, bundle: &RuntimeBundle, attachments: &[Value]) -> Result<ProcResult, String> {
    // Prefer Codex's first-party bidirectional JSON-RPC `app-server --stdio` protocol so
    // interactive approvals (commands, dev servers, file changes, sandbox escalations) work natively.
    // Fall back to `codex exec` only if the local Codex binary cannot complete the `app-server` handshake.
    match run_codex_app_server(sink, seat, thread, project, model, effort, prompt, bundle, attachments) {
        Ok(res) => Ok(res),
        Err(err) if err.starts_with("APP_SERVER_UNAVAILABLE:") => {
            run_codex_exec(sink, seat, thread, project, model, effort, prompt, bundle, attachments)
        }
        Err(err) => Err(err),
    }
}

fn write_rpc_line(stdin: &mut std::process::ChildStdin, v: &Value) -> Result<(), String> {
    let line = serde_json::to_string(v).map_err(|e| format!("RPC serialize error: {}", e))?;
    stdin
        .write_all(line.as_bytes())
        .and_then(|_| stdin.write_all(b"\n"))
        .and_then(|_| stdin.flush())
        .map_err(|e| format!("Codex app-server pipe closed: {}", e))
}

fn codex_file_change_kind(c: &Value) -> String {
    if let Some(k) = c.get("kind").and_then(|x| x.as_str()) {
        return k.to_string();
    }
    c.pointer("/kind/type").and_then(|x| x.as_str()).unwrap_or("update").to_string()
}

fn codex_command_string(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(arr) = v.as_array() {
        return arr
            .iter()
            .filter_map(|x| x.as_str())
            .collect::<Vec<_>>()
            .join(" ");
    }
    String::new()
}

fn run_codex_app_server(
    sink: &mut Sink,
    seat: &Seat,
    thread: &Thread,
    project: &Project,
    model: &str,
    effort: &str,
    prompt: &str,
    bundle: &RuntimeBundle,
    attachments: &[Value],
) -> Result<ProcResult, String> {
    let (program, pre) = resolve_program(&seat.path);
    let mut cmd = command(&program);
    cmd.args(pre);
    cmd.args(["app-server", "--stdio"]);

    let norm_mode = crate::approvals::normalize_mode(&thread.mode);
    let (sandbox, approval_policy) = match norm_mode {
        "plan" => ("read-only", "never"),
        "turbo" => ("danger-full-access", "never"),
        _ => ("workspace-write", "on-request"),
    };

    let api_url = sink.eng.api_url();
    if bundle.policy.in_app_browser || bundle.policy.computer_use {
        if let Some(cli) = guardrails::keystone_cli_path() {
            let cli_toml = serde_json::to_string(&cli.to_string_lossy()).unwrap_or_default();
            let url_toml = serde_json::to_string(&api_url).unwrap_or_default();
            cmd.args(["-c", &format!("mcp_servers.keystone.command={}", cli_toml)]);
            cmd.args(["-c", "mcp_servers.keystone.args=[\"mcp\"]"]);
            cmd.args(["-c", &format!("mcp_servers.keystone.env.KEYSTONE_API_URL={}", url_toml)]);
        }
    }
    if bundle.policy.computer_use {
        cmd.args(["-c", "features.computer_use=true"]);
    }
    let (mcp_args, mcp_envs) = crate::workstation::codex_mcp_args_and_env(&sink.eng.store);
    cmd.args(&mcp_args);
    for (k, v) in mcp_envs {
        cmd.env(k, v);
    }
    let codex_effort = match effort {
        "none" | "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "max" => Some("xhigh"),
        _ => None,
    };
    if let Some(eff) = codex_effort {
        cmd.args(["-c", &format!("model_reasoning_effort=\"{}\"", eff)]);
    }
    if effort != "none" {
        cmd.args(["-c", "model_reasoning_summary=\"detailed\""]);
    }
    cmd.env("KEYSTONE_API_URL", &api_url);
    cmd.current_dir(&project.path);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("APP_SERVER_UNAVAILABLE: Couldn't start Codex app-server: {}", e))?;
    let live = sink.live;
    *lock(&live.pid) = Some(child.id());

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "APP_SERVER_UNAVAILABLE: no stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "APP_SERVER_UNAVAILABLE: no stdout".to_string())?;
    let mut stderr = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(e) = stderr.as_mut() {
            let mut bytes = vec![];
            let _ = e.read_to_end(&mut bytes);
            buf = String::from_utf8_lossy(&bytes).to_string();
        }
        buf
    });

    let mut reader = BufReader::with_capacity(1 << 16, stdout);
    let mut line_buf: Vec<u8> = Vec::with_capacity(8192);
    let mut stray = String::new();

    sink.phase("Connecting to Codex", model);

    // 1. Initialize JSON-RPC session
    if let Err(e) = write_rpc_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": {
                    "name": "keystone",
                    "title": "Keystone",
                    "version": crate::VERSION
                }
            }
        }),
    ) {
        kill_tree(child.id());
        let _ = child.wait();
        return Err(format!("APP_SERVER_UNAVAILABLE: {}", e));
    }

    let mut init_ok = false;
    loop {
        line_buf.clear();
        match reader.read_until(b'\n', &mut line_buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line_buf);
        let t = text.trim();
        if t.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(t) else {
            if stray.len() < 4000 {
                stray.push_str(t);
                stray.push('\n');
            }
            continue;
        };
        if v.get("id").and_then(|x| x.as_i64()) == Some(1) {
            if v.get("error").is_some() {
                kill_tree(child.id());
                let _ = child.wait();
                return Err(format!("APP_SERVER_UNAVAILABLE: {}", v["error"]));
            }
            init_ok = true;
            break;
        }
    }
    if !init_ok {
        kill_tree(child.id());
        let _ = child.wait();
        return Err("APP_SERVER_UNAVAILABLE: Codex app-server closed before initialize response".into());
    }
    let _ = write_rpc_line(&mut stdin, &json!({ "jsonrpc": "2.0", "method": "initialized" }));

    // 2. Start or resume Codex thread
    let resuming = !thread.cli_session.is_empty();
    let mut thread_params = serde_json::Map::new();
    thread_params.insert("cwd".into(), json!(project.path));
    thread_params.insert("sandbox".into(), json!(sandbox));
    thread_params.insert("approvalPolicy".into(), json!(approval_policy));
    thread_params.insert("approvalsReviewer".into(), json!("user"));
    if !model.is_empty() && model != "default" {
        thread_params.insert("model".into(), json!(model));
    }
    if resuming {
        thread_params.insert("threadId".into(), json!(thread.cli_session));
    }
    let start_method = if resuming { "thread/resume" } else { "thread/start" };
    write_rpc_line(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": start_method, "params": Value::Object(thread_params.clone()) }),
    )?;

    let mut codex_tid = String::new();
    let mut waiting_id: i64 = 2;
    loop {
        line_buf.clear();
        match reader.read_until(b'\n', &mut line_buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line_buf);
        let t = text.trim();
        if t.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(t) else { continue };
        if v.get("id").and_then(|x| x.as_i64()) == Some(waiting_id) {
            if let Some(err) = v.get("error") {
                if resuming && waiting_id == 2 {
                    // Stale Codex session id: transparently start a fresh Codex thread.
                    thread_params.remove("threadId");
                    waiting_id = 3;
                    write_rpc_line(
                        &mut stdin,
                        &json!({ "jsonrpc": "2.0", "id": 3, "method": "thread/start", "params": Value::Object(thread_params.clone()) }),
                    )?;
                    continue;
                }
                let msg = err.get("message").and_then(|x| x.as_str()).unwrap_or("Codex thread start failed");
                kill_tree(child.id());
                let _ = child.wait();
                return Err(msg.to_string());
            }
            codex_tid = v
                .pointer("/result/thread/id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(m) = v.pointer("/result/model").and_then(|x| x.as_str()).filter(|x| !x.is_empty()) {
                sink.out.model = Some(m.to_string());
            }
            break;
        }
    }
    if codex_tid.is_empty() {
        kill_tree(child.id());
        let _ = child.wait();
        return Err("Codex app-server did not return a thread id.".into());
    }
    sink.out.session = Some(codex_tid.clone());

    // 3. Start turn
    let mut input_items: Vec<Value> = vec![json!({ "type": "text", "text": prompt })];
    for att in attachments {
        if s(att, "kind") == "image" {
            let p = s(att, "path");
            if !p.is_empty() && Path::new(&p).is_file() {
                input_items.push(json!({ "type": "localImage", "path": p }));
            }
        }
    }
    let mut turn_params = serde_json::Map::new();
    turn_params.insert("threadId".into(), json!(codex_tid));
    turn_params.insert("input".into(), Value::Array(input_items));
    turn_params.insert("cwd".into(), json!(project.path));
    turn_params.insert("approvalPolicy".into(), json!(approval_policy));
    turn_params.insert("approvalsReviewer".into(), json!("user"));
    if !model.is_empty() && model != "default" {
        turn_params.insert("model".into(), json!(model));
    }
    if let Some(eff) = codex_effort {
        turn_params.insert("effort".into(), json!(eff));
    }
    if effort != "none" {
        turn_params.insert("summary".into(), json!("detailed"));
    }
    write_rpc_line(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 4, "method": "turn/start", "params": Value::Object(turn_params) }),
    )?;

    // 4. Stream events & handle interactive server approval requests until `turn/completed`.
    let turn = sink.turn;
    let mut tool_calls = 0i64;
    let mut seen_len: HashMap<String, usize> = HashMap::new();
    let mut done_turn = false;

    while !done_turn {
        if live.cancelled.load(Ordering::SeqCst) {
            break;
        }
        line_buf.clear();
        match reader.read_until(b'\n', &mut line_buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line_buf);
        let t = text.trim();
        if t.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(t) else {
            if stray.len() < 4000 {
                stray.push_str(t);
                stray.push('\n');
            }
            continue;
        };

        // Check response to `turn/start` (id: 4) for immediate errors
        if v.get("id").and_then(|x| x.as_i64()) == Some(4) && v.get("method").is_none() {
            if let Some(err) = v.get("error") {
                sink.out.saw_result = true;
                sink.out.ok = false;
                sink.out.error = Some(err.get("message").and_then(|x| x.as_str()).unwrap_or("Codex turn/start failed").to_string());
                break;
            }
            continue;
        }

        let method = s(&v, "method");
        if method.is_empty() {
            continue;
        }
        let params = v.get("params").unwrap_or(&Value::Null);

        // --- Server Request (has both `method` and `id`) -> Interactive Approval! ---
        if let Some(req_id) = v.get("id").cloned() {
            match method {
                "item/commandExecution/requestApproval" | "execCommandApproval" => {
                    let raw_cmd = codex_command_string(&params["command"]);
                    let clean_cmd = clean_shell(&raw_cmd);
                    let cwd_s = s(params, "cwd");
                    let cwd_eff = if cwd_s.is_empty() { project.path.as_str() } else { cwd_s };
                    let reason_s = s(params, "reason");
                    // Enforce Keystone deterministic guardrails even on Codex commands!
                    let guardrail_err = guardrails::check_bash_command(&clean_cmd, Some(Path::new(cwd_eff)), &bundle.policy).err();
                    let codex_dec = if let Some(block_msg) = guardrail_err {
                        sink.status(&block_msg);
                        json!("decline")
                    } else {
                        let dec = crate::approvals::check_or_prompt(
                            sink.eng,
                            &thread.id,
                            &project.id,
                            "codex",
                            &thread.mode,
                            "command",
                            "Bash",
                            &clean_cmd,
                            cwd_eff,
                            reason_s,
                            params.clone(),
                            true,
                            Some(&live.cancelled),
                        );
                        match dec.action.as_str() {
                            "allow_prefix" => {
                                if let Some(prop) = params.get("proposedExecpolicyAmendment").and_then(|x| x.as_array()).filter(|a| !a.is_empty()) {
                                    json!({ "acceptWithExecpolicyAmendment": { "execpolicy_amendment": prop } })
                                } else {
                                    json!("accept")
                                }
                            }
                            "allow_thread" => json!("acceptForSession"),
                            "allow_once" => json!("accept"),
                            "cancel" => json!("cancel"),
                            _ => json!("decline"),
                        }
                    };
                    let _ = write_rpc_line(&mut stdin, &json!({ "jsonrpc": "2.0", "id": req_id, "result": { "decision": codex_dec } }));
                }
                "item/fileChange/requestApproval" | "applyPatchApproval" => {
                    let reason_s = s(params, "reason");
                    let dec = crate::approvals::check_or_prompt(
                        sink.eng,
                        &thread.id,
                        &project.id,
                        "codex",
                        &thread.mode,
                        "file_change",
                        "file_change",
                        "",
                        &project.path,
                        reason_s,
                        params.clone(),
                        true,
                        Some(&live.cancelled),
                    );
                    let codex_dec = match dec.action.as_str() {
                        "allow_thread" => "acceptForSession",
                        "allow_once" | "allow_prefix" => "accept",
                        "cancel" => "cancel",
                        _ => "decline",
                    };
                    let _ = write_rpc_line(&mut stdin, &json!({ "jsonrpc": "2.0", "id": req_id, "result": { "decision": codex_dec } }));
                }
                "item/permissions/requestApproval" => {
                    let reason_s = s(params, "reason");
                    let cwd_s = s(params, "cwd");
                    let dec = crate::approvals::check_or_prompt(
                        sink.eng,
                        &thread.id,
                        &project.id,
                        "codex",
                        &thread.mode,
                        "permissions",
                        "permissions",
                        "",
                        if cwd_s.is_empty() { &project.path } else { cwd_s },
                        reason_s,
                        params.clone(),
                        true,
                        Some(&live.cancelled),
                    );
                    let res_body = if dec.is_allowed() {
                        json!({
                            "permissions": params.get("permissions").cloned().unwrap_or_else(|| json!({})),
                            "scope": if dec.action == "allow_thread" { "session" } else { "turn" }
                        })
                    } else {
                        json!({ "permissions": {} })
                    };
                    let _ = write_rpc_line(&mut stdin, &json!({ "jsonrpc": "2.0", "id": req_id, "result": res_body }));
                }
                "item/tool/requestUserInput" => {
                    let dec = crate::approvals::check_or_prompt(
                        sink.eng,
                        &thread.id,
                        &project.id,
                        "codex",
                        &thread.mode,
                        "user_input",
                        "request_user_input",
                        "",
                        &project.path,
                        "Codex needs your answer to continue.",
                        params.clone(),
                        false,
                        Some(&live.cancelled),
                    );
                    let mut ans_map = serde_json::Map::new();
                    if let Some(obj) = dec.answers.as_object() {
                        for (k, val) in obj {
                            let arr: Vec<Value> = if let Some(a) = val.as_array() {
                                a.clone()
                            } else if let Some(st) = val.as_str() {
                                vec![json!(st)]
                            } else {
                                vec![]
                            };
                            ans_map.insert(k.clone(), json!({ "answers": arr }));
                        }
                    }
                    let _ = write_rpc_line(&mut stdin, &json!({ "jsonrpc": "2.0", "id": req_id, "result": { "answers": Value::Object(ans_map) } }));
                }
                _ => {
                    let _ = write_rpc_line(
                        &mut stdin,
                        &json!({ "jsonrpc": "2.0", "id": req_id, "error": { "code": -32601, "message": format!("Unsupported server request: {}", method) } }),
                    );
                }
            }
            continue;
        }

        // --- Server Notifications ---
        match method {
            "turn/started" => {
                sink.phase("Thinking", "");
            }
            "item/agentMessage/delta" => {
                let id = format!("{}:{}", turn, s(params, "itemId"));
                let chunk = s(params, "delta");
                if !chunk.is_empty() {
                    sink.delta(&id, "text", chunk);
                }
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let id = format!("{}:r{}", turn, s(params, "itemId"));
                let chunk = s(params, "delta");
                if !chunk.is_empty() {
                    sink.delta(&id, "thinking", chunk);
                }
            }
            "item/started" | "item/completed" => {
                let done = method == "item/completed";
                let it = &params["item"];
                let raw_id = s(it, "id");
                let id = format!("{}:{}", turn, raw_id);
                match s(it, "type") {
                    "agentMessage" | "agent_message" => {
                        let txt = s(it, "text");
                        if done && !txt.is_empty() {
                            seen_len.remove(&id);
                            sink.text(&id, txt);
                        }
                    }
                    "reasoning" => {
                        let mut parts: Vec<String> = vec![];
                        if let Some(arr) = it.get("summary").and_then(|x| x.as_array()) {
                            for p in arr {
                                if let Some(st) = p.as_str() {
                                    if !st.trim().is_empty() {
                                        parts.push(st.trim().to_string());
                                    }
                                }
                            }
                        }
                        if parts.is_empty() {
                            if let Some(arr) = it.get("content").and_then(|x| x.as_array()) {
                                for p in arr {
                                    if let Some(st) = p.as_str() {
                                        if !st.trim().is_empty() {
                                            parts.push(st.trim().to_string());
                                        }
                                    }
                                }
                            }
                        }
                        let txt = parts.join("\n\n");
                        let rid = format!("{}:r{}", turn, raw_id);
                        if done && !txt.is_empty() {
                            sink.thinking(&rid, &txt);
                        } else if !done {
                            sink.phase("Thinking", "");
                        }
                    }
                    "commandExecution" | "command_execution" => {
                        let cmd_clean = clean_shell(&codex_command_string(&it["command"]));
                        if !done {
                            if !sink.tools.contains_key(&id) {
                                tool_calls += 1;
                                sink.phase("Running shell", &cmd_clean);
                                sink.tool_start(&id, "shell", &cmd_clean, None, false);
                            }
                        } else {
                            if !sink.tools.contains_key(&id) {
                                tool_calls += 1;
                                sink.tool_start(&id, "shell", &cmd_clean, None, false);
                            }
                            let ok = it.get("exitCode").or_else(|| it.get("exit_code")).and_then(|x| x.as_i64()).unwrap_or(1) == 0
                                && s(it, "status") != "declined"
                                && s(it, "status") != "failed";
                            let out = {
                                let a = s(it, "aggregatedOutput");
                                if !a.is_empty() { a } else { s(it, "aggregated_output") }
                            };
                            sink.tool_end(&id, ok, out);
                        }
                    }
                    "fileChange" | "file_change" => {
                        if done {
                            let mut paths = vec![];
                            if let Some(ch) = it.get("changes").and_then(|x| x.as_array()) {
                                for c in ch {
                                    let kind = codex_file_change_kind(c);
                                    let path = s(c, "path");
                                    paths.push(format!("{} {}", kind, path));
                                    if kind != "delete" && !path.is_empty() {
                                        sink.edited_files.push(path.to_string());
                                    }
                                }
                            }
                            tool_calls += 1;
                            sink.tool_start(&id, "edit", &paths.join(", "), None, false);
                            sink.tool_end(&id, !matches!(s(it, "status"), "failed" | "declined"), &paths.join("\n"));
                        }
                    }
                    "mcpToolCall" | "mcp_tool_call" => {
                        let name = format!("{}.{}", s(it, "server"), s(it, "tool"));
                        if !sink.tools.contains_key(&id) {
                            tool_calls += 1;
                            sink.tool_start(&id, &name, &it.get("arguments").map(tool_summary).unwrap_or_default(), None, false);
                        }
                        if done {
                            let out = it.get("result").map(|r| r.to_string()).unwrap_or_else(|| it.get("error").map(|e| e.to_string()).unwrap_or_default());
                            sink.tool_end(&id, s(it, "status") != "failed", &out);
                        }
                    }
                    "webSearch" | "web_search" => {
                        if done {
                            tool_calls += 1;
                            sink.tool_start(&id, "web_search", s(it, "query"), None, false);
                            sink.tool_end(&id, true, "");
                        }
                    }
                    "plan" => {
                        if done && !s(it, "text").is_empty() {
                            sink.tool_start(&id, "plan", "Plan updated", None, false);
                            sink.tool_end(&id, true, s(it, "text"));
                        }
                    }
                    _ => {}
                }
            }
            "thread/tokenUsage/updated" => {
                let tu = &params["tokenUsage"];
                let last = &tu["last"];
                if last.is_object() {
                    let cached = n(last, "cachedInputTokens");
                    let cw = n(last, "cacheWriteInputTokens");
                    let inp = (n(last, "inputTokens") - cached - cw).max(0);
                    let out_t = n(last, "outputTokens");
                    sink.out.usage = Usage {
                        input: inp,
                        cache_read: cached,
                        cache_write: cw,
                        output: out_t,
                    };
                    sink.out.ctx_tokens = n(last, "inputTokens") + out_t;
                }
                let win = n(tu, "modelContextWindow");
                if win > 0 {
                    sink.out.ctx_window = win;
                }
            }
            "account/rateLimits/updated" => {
                if let Some(rl) = params.get("rateLimits").filter(|x| x.is_object()) {
                    let _ = sink.eng.store.set_setting("limits.codex", &json!({ "at": now_ms(), "info": rl }).to_string());
                }
            }
            "error" => {
                let msg = s(params, "message");
                if !msg.is_empty() && !params.get("willRetry").and_then(|x| x.as_bool()).unwrap_or(false) {
                    sink.error(msg);
                }
            }
            "turn/completed" => {
                done_turn = true;
                sink.out.saw_result = true;
                let st = s(&params["turn"], "status");
                sink.out.ok = st == "completed";
                if st != "completed" {
                    let err_msg = s(&params["turn"]["error"], "message");
                    if !err_msg.is_empty() {
                        sink.out.error = Some(err_msg.to_string());
                    } else if st == "interrupted" {
                        sink.out.error = Some("Stopped.".into());
                    } else {
                        sink.out.error = Some(format!("Codex turn ended with status '{}'", st));
                    }
                }
            }
            _ => {}
        }
    }

    drop(stdin);
    kill_tree(child.id());
    let _ = child.kill();
    let status = child.wait().ok();
    *lock(&live.pid) = None;
    let stderr_all = err_thread.join().unwrap_or_default();
    let mut ts = stderr_all.len().saturating_sub(2500);
    while ts < stderr_all.len() && !stderr_all.is_char_boundary(ts) {
        ts += 1;
    }

    sink.out.requests = tool_calls + 1;
    if sink.out.model.is_none() {
        sink.out.model = Some(model.to_string());
    }
    if sink.out.ctx_tokens == 0 {
        if let Some((ctx, window, limits)) = codex_context(&codex_tid) {
            sink.out.ctx_tokens = ctx;
            sink.out.ctx_window = window;
            if let Some(l) = limits {
                let _ = sink.eng.store.set_setting("limits.codex", &json!({ "at": now_ms(), "info": l }).to_string());
            }
        }
    }

    Ok(ProcResult {
        exit_ok: sink.out.ok || status.map(|s| s.success()).unwrap_or(false),
        stderr_tail: stderr_all[ts..].trim().to_string(),
        stray,
    })
}

fn run_codex_exec(sink: &mut Sink, seat: &Seat, thread: &Thread, project: &Project, model: &str, effort: &str, prompt: &str, bundle: &RuntimeBundle, attachments: &[Value]) -> Result<ProcResult, String> {
    let (program, pre) = resolve_program(&seat.path);
    let mut cmd = command(&program);
    cmd.args(pre);
    let sandbox = match crate::approvals::normalize_mode(&thread.mode) {
        "plan" => "read-only",
        "turbo" => "danger-full-access",
        _ => "workspace-write",
    };
    cmd.arg("exec");
    let resuming = !thread.cli_session.is_empty();
    if resuming {
        cmd.args(["resume", &thread.cli_session]);
    }
    cmd.args(["--json", "--skip-git-repo-check"]);
    cmd.args(["-c", &format!("sandbox_mode=\"{}\"", sandbox)]);
    let api_url = sink.eng.api_url();
    if bundle.policy.in_app_browser || bundle.policy.computer_use {
        if let Some(cli) = guardrails::keystone_cli_path() {
            let cli_toml = serde_json::to_string(&cli.to_string_lossy()).unwrap_or_default();
            let url_toml = serde_json::to_string(&api_url).unwrap_or_default();
            cmd.args(["-c", &format!("mcp_servers.keystone.command={}", cli_toml)]);
            cmd.args(["-c", "mcp_servers.keystone.args=[\"mcp\"]"]);
            cmd.args(["-c", &format!("mcp_servers.keystone.env.KEYSTONE_API_URL={}", url_toml)]);
        }
    }
    if bundle.policy.computer_use {
        cmd.args(["-c", "features.computer_use=true"]);
    }
    let (mcp_args, mcp_envs) = crate::workstation::codex_mcp_args_and_env(&sink.eng.store);
    cmd.args(&mcp_args);
    for (k, v) in mcp_envs {
        cmd.env(k, v);
    }
    if !model.is_empty() && model != "default" {
        cmd.args(["-m", model]);
    }
    let codex_effort = match effort {
        "none" | "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "max" => Some("xhigh"),
        _ => None,
    };
    if let Some(eff) = codex_effort {
        cmd.args(["-c", &format!("model_reasoning_effort=\"{}\"", eff)]);
    }
    if effort != "none" {
        cmd.args(["-c", "model_reasoning_summary=\"detailed\""]);
    }
    for att in attachments {
        if s(att, "kind") == "image" {
            let p = s(att, "path");
            if !p.is_empty() && Path::new(&p).is_file() {
                cmd.args(["-i", &p]);
            }
        }
    }
    cmd.arg("-");
    cmd.env("KEYSTONE_API_URL", &api_url);
    cmd.current_dir(&project.path);

    let turn = sink.turn;
    let mut started = false;
    let mut warned: Vec<String> = vec![];
    let mut tool_calls = 0i64;
    let mut seen_len: HashMap<String, usize> = HashMap::new();
    let live = sink.live;
    sink.phase("Connecting to Codex", model);
    let res = run_process(live, cmd, Some(prompt), |line| {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        match s(&v, "type") {
            "thread.started" => sink.out.session = Some(s(&v, "thread_id").to_string()),
            "turn.started" => {
                started = true;
                sink.phase("Thinking", "");
            }
            "response.reasoning_summary_text.delta" | "reasoning.delta" => {
                let id = format!("{}:r{}", turn, s(&v, "item_id"));
                let chunk = s(&v, "delta");
                if !chunk.is_empty() {
                    sink.delta(&id, "thinking", chunk);
                }
            }
            "item.started" | "item.updated" | "item.completed" => {
                let done = s(&v, "type") == "item.completed";
                let it = &v["item"];
                let id = format!("{}:{}", turn, s(it, "id"));
                match s(it, "type") {
                    "agent_message" => {
                        let txt = s(it, "text");
                        if done {
                            seen_len.remove(&id);
                            sink.text(&id, txt);
                        } else if !txt.is_empty() {
                            let prev = seen_len.get(&id).copied().unwrap_or(0);
                            if txt.len() > prev && txt.is_char_boundary(prev) {
                                sink.delta(&id, "text", &txt[prev..]);
                                seen_len.insert(id, txt.len());
                            }
                        }
                    }
                    "reasoning" => {
                        let txt = s(it, "text");
                        if done {
                            seen_len.remove(&id);
                            sink.thinking(&id, txt);
                        } else if !txt.is_empty() {
                            let prev = seen_len.get(&id).copied().unwrap_or(0);
                            if txt.len() > prev && txt.is_char_boundary(prev) {
                                sink.delta(&id, "thinking", &txt[prev..]);
                                seen_len.insert(id, txt.len());
                            }
                        } else {
                            sink.phase("Thinking", "");
                        }
                    }
                    "command_execution" => {
                        if !done {
                            if s(&v, "type") == "item.started" {
                                tool_calls += 1;
                                let cmd_clean = clean_shell(s(it, "command"));
                                sink.phase("Running shell", &cmd_clean);
                                sink.tool_start(&id, "shell", &cmd_clean, None, false);
                            }
                        } else {
                            if !sink.tools.contains_key(&id) {
                                tool_calls += 1;
                                sink.tool_start(&id, "shell", &clean_shell(s(it, "command")), None, false);
                            }
                            let ok = it.get("exit_code").and_then(|x| x.as_i64()).unwrap_or(1) == 0;
                            sink.tool_end(&id, ok, s(it, "aggregated_output"));
                        }
                    }
                    "file_change" => {
                        if done {
                            let mut paths = vec![];
                            if let Some(ch) = it.get("changes").and_then(|x| x.as_array()) {
                                for c in ch {
                                    let kind = s(c, "kind");
                                    let path = s(c, "path");
                                    paths.push(format!("{} {}", kind, path));
                                    if kind != "delete" && !path.is_empty() {
                                        sink.edited_files.push(path.to_string());
                                    }
                                }
                            }
                            tool_calls += 1;
                            sink.tool_start(&id, "edit", &paths.join(", "), None, false);
                            sink.tool_end(&id, s(it, "status") != "failed", &paths.join("\n"));
                        }
                    }
                    "mcp_tool_call" => {
                        let name = format!("{}.{}", s(it, "server"), s(it, "tool"));
                        if !sink.tools.contains_key(&id) {
                            tool_calls += 1;
                            sink.tool_start(&id, &name, &it.get("arguments").map(tool_summary).unwrap_or_default(), None, false);
                        }
                        if done {
                            let out = it.get("result").map(|r| r.to_string()).unwrap_or_default();
                            sink.tool_end(&id, s(it, "status") != "failed", &out);
                        }
                    }
                    "web_search" => {
                        if done {
                            tool_calls += 1;
                            sink.tool_start(&id, "web_search", s(it, "query"), None, false);
                            sink.tool_end(&id, true, "");
                        }
                    }
                    "todo_list" => {
                        if done {
                            let mut lines = vec![];
                            if let Some(items) = it.get("items").and_then(|x| x.as_array()) {
                                for t in items {
                                    let mark = if t.get("completed").and_then(|x| x.as_bool()).unwrap_or(false) { "x" } else { " " };
                                    lines.push(format!("[{}] {}", mark, s(t, "text")));
                                }
                            }
                            sink.tool_start(&id, "plan", &format!("{} steps", lines.len()), None, false);
                            sink.tool_end(&id, true, &lines.join("\n"));
                        }
                    }
                    "error" => {
                        let msg = s(it, "message").to_string();
                        if !started {
                            // Config warnings arrive before the turn starts; show each once, quietly.
                            if !warned.contains(&msg) {
                                sink.status(msg.lines().next().unwrap_or(&msg));
                                warned.push(msg);
                            }
                        } else {
                            sink.error(&msg);
                        }
                    }
                    _ => {}
                }
            }
            "turn.completed" => {
                sink.out.saw_result = true;
                sink.out.ok = true;
                let u = &v["usage"];
                let cached = n(u, "cached_input_tokens");
                let cw = n(u, "cache_write_input_tokens");
                sink.out.usage = Usage {
                    input: (n(u, "input_tokens") - cached - cw).max(0),
                    cache_read: cached,
                    cache_write: cw,
                    output: n(u, "output_tokens"),
                };
            }
            "turn.failed" => {
                sink.out.saw_result = true;
                sink.out.ok = false;
                sink.out.error = Some(s(&v["error"], "message").to_string());
            }
            "error" => {
                sink.out.error = Some(s(&v, "message").to_string());
            }
            _ => {}
        }
    })?;
    sink.out.requests = tool_calls + 1;
    sink.out.model = Some(model.to_string());
    // The exec stream reports totals per turn, not the live context size. Read that from the rollout log.
    if let Some(sid) = sink.out.session.clone().or_else(|| if resuming { Some(thread.cli_session.clone()) } else { None }) {
        if let Some((ctx, window, limits)) = codex_context(&sid) {
            sink.out.ctx_tokens = ctx;
            sink.out.ctx_window = window;
            if let Some(l) = limits {
                let _ = sink.eng.store.set_setting("limits.codex", &json!({ "at": now_ms(), "info": l }).to_string());
            }
        }
    }
    Ok(res)
}

/// Last reported context size for a Codex session, from the tail of its rollout file.
fn codex_context(session_id: &str) -> Option<(i64, i64, Option<Value>)> {
    fn find(dir: &Path, suffix: &str, depth: usize) -> Option<PathBuf> {
        let mut entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
        for ent in entries {
            let p = ent.path();
            if p.is_dir() {
                if depth > 0 {
                    if let Some(f) = find(&p, suffix, depth - 1) {
                        return Some(f);
                    }
                }
            } else if ent.file_name().to_string_lossy().ends_with(suffix) {
                return Some(p);
            }
        }
        None
    }
    let file = find(&home_dir().join(".codex").join("sessions"), &format!("{}.jsonl", session_id), 3)?;
    let mut f = std::fs::File::open(&file).ok()?;
    let len = f.metadata().ok()?.len();
    let take = len.min(768 * 1024);
    use std::io::Seek;
    f.seek(std::io::SeekFrom::Start(len - take)).ok()?;
    let mut buf = vec![];
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines().rev() {
        if !line.contains("\"token_count\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let info = &v["payload"]["info"];
        let last = &info["last_token_usage"];
        if last.is_object() {
            let ctx = n(last, "input_tokens") + n(last, "output_tokens");
            let limits = v["payload"].get("rate_limits").cloned().filter(|x| x.is_object());
            return Some((ctx, n(info, "model_context_window"), limits));
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Gemini CLI (format per its stream-json docs; not exercised on the build machine)
// ---------------------------------------------------------------------------------------------

fn run_gemini(sink: &mut Sink, seat: &Seat, thread: &Thread, project: &Project, model: &str, prompt: &str, bundle: &RuntimeBundle) -> Result<ProcResult, String> {
    let (program, pre) = resolve_program(&seat.path);
    let mut cmd = command(&program);
    cmd.args(pre);
    cmd.args(["--skip-trust", "--output-format", "stream-json"]);
    if let Some(policy_path) = &bundle.gemini_policy {
        cmd.arg("--policy").arg(policy_path);
    }
    if !model.is_empty() && model != "default" {
        cmd.args(["-m", model]);
    }
    match crate::approvals::normalize_mode(&thread.mode) {
        "plan" => {
            cmd.args(["--approval-mode", "plan"]);
        }
        "review" => {
            cmd.args(["--approval-mode", "default"]);
        }
        "turbo" => {
            cmd.args(["--approval-mode", "yolo"]);
        }
        _ => {
            cmd.args(["--approval-mode", "auto_edit"]);
        }
    }
    if !thread.cli_session.is_empty() {
        cmd.args(["--resume", &thread.cli_session]);
    }
    cmd.env("KEYSTONE_API_URL", sink.eng.api_url());
    cmd.current_dir(&project.path);
    let turn = sink.turn;
    let mut acc = String::new();
    let mut think_acc = String::new();
    let live = sink.live;
    let text_id = format!("{}:msg", turn);
    let think_id = format!("{}:think", turn);
    sink.phase("Connecting to Gemini CLI", model);
    let res = run_process(live, cmd, Some(prompt), |line| {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        match s(&v, "type") {
            "init" => {
                sink.out.session = Some(s(&v, "session_id").to_string());
                sink.out.model = Some(s(&v, "model").to_string());
                sink.phase("Thinking", s(&v, "model"));
            }
            "thought" | "thinking" | "reasoning" => {
                let chunk = {
                    let c = s(&v, "content");
                    if !c.is_empty() { c } else { s(&v, "text") }
                };
                if !chunk.is_empty() {
                    if v.get("delta").and_then(|x| x.as_bool()).unwrap_or(true) {
                        think_acc.push_str(chunk);
                        sink.delta(&think_id, "thinking", chunk);
                    } else {
                        think_acc = chunk.to_string();
                        sink.thinking(&think_id, chunk);
                    }
                }
            }
            "message" => {
                if s(&v, "role") == "assistant" {
                    let chunk = s(&v, "content");
                    let is_thought = v.get("thought").and_then(|x| x.as_bool()).unwrap_or(false);
                    if is_thought {
                        if v.get("delta").and_then(|x| x.as_bool()).unwrap_or(false) {
                            think_acc.push_str(chunk);
                            sink.delta(&think_id, "thinking", chunk);
                        } else if !chunk.is_empty() {
                            think_acc = chunk.to_string();
                            sink.thinking(&think_id, chunk);
                        }
                    } else if v.get("delta").and_then(|x| x.as_bool()).unwrap_or(false) {
                        if !think_acc.is_empty() {
                            sink.thinking(&think_id, &think_acc);
                            think_acc.clear();
                        }
                        acc.push_str(chunk);
                        sink.delta(&text_id, "text", chunk);
                    } else {
                        acc = chunk.to_string();
                    }
                }
            }
            "tool_use" => {
                let id = format!("{}:{}", turn, s(&v, "tool_id"));
                let name = s(&v, "tool_name");
                let params = v.get("parameters").cloned().unwrap_or(Value::Null);
                if matches!(name, "replace" | "write_file") {
                    let fp = s(&params, "file_path");
                    let fp = if fp.is_empty() { s(&params, "path") } else { fp };
                    if !fp.is_empty() {
                        sink.edited_files.push(fp.to_string());
                    }
                }
                sink.tool_start(&id, name, &tool_summary(&params), Some(&params), false);
            }
            "tool_result" => {
                let id = format!("{}:{}", turn, s(&v, "tool_id"));
                sink.tool_end(&id, s(&v, "status") != "error", &content_text(&v["output"]));
            }
            "error" => sink.error(s(&v, "message")),
            "result" => {
                sink.out.saw_result = true;
                sink.out.ok = s(&v, "status") != "error";
                let st = &v["stats"];
                let cached = n(st, "cached");
                sink.out.usage = Usage {
                    input: (n(st, "input_tokens") - cached).max(0),
                    cache_read: cached,
                    cache_write: 0,
                    output: n(st, "output_tokens"),
                };
                sink.out.ctx_tokens = n(st, "input_tokens") + n(st, "output_tokens");
                sink.out.requests = n(st, "tool_calls") + 1;
                if matches!(sink.out.model.as_deref(), None | Some("") | Some("auto")) {
                    if let Some(best) = st
                        .get("models")
                        .and_then(|x| x.as_object())
                        .and_then(|m| m.iter().max_by_key(|(_, mv)| n(mv, "total_tokens")))
                        .map(|(k, _)| k.clone())
                    {
                        sink.out.model = Some(best);
                    }
                }
            }
            _ => {}
        }
    })?;
    if !think_acc.is_empty() {
        sink.thinking(&think_id, &think_acc);
    }
    if !acc.is_empty() {
        sink.text(&text_id, &acc);
    }
    Ok(res)
}

// ---------------------------------------------------------------------------------------------
// Google Antigravity CLI (`agy -p "..." --output-format stream-json`)
// ---------------------------------------------------------------------------------------------

/// If `model` is a suffixed Antigravity variant (e.g. `gemini-4-neon-medium`) and the requested
/// `effort` corresponds to a sibling variant present on the seat (e.g. `gemini-4-neon-xhigh`),
/// switch to the matching sibling slug so Antigravity honors the exact effort tier.
fn resolve_antigravity_model_for_effort(seat: &Seat, model: &str, effort: &str) -> String {
    let target_sfx = match effort {
        "low" | "none" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" | "max" => "xhigh",
        _ => return model.to_string(),
    };
    for sfx in ["-low", "-medium", "-high", "-xhigh"] {
        if let Some(base) = model.strip_suffix(sfx) {
            let candidate = format!("{}-{}", base, target_sfx);
            if seat.models.iter().any(|m| m.id == candidate) {
                return candidate;
            }
            break;
        }
    }
    model.to_string()
}

/// Flags for one Antigravity CLI turn. Split out so the mapping can be unit-tested without `agy`.
fn antigravity_args(mode: &str, model: &str, effort: &str, session: &str, prompt: &str) -> (Vec<String>, Option<String>) {
    let mut a: Vec<String> = vec!["--output-format".into(), "stream-json".into()];
    if !model.is_empty() && model != "default" && model != "auto" {
        a.push("--model".into());
        a.push(model.to_string());
    }
    if matches!(effort, "none" | "low" | "medium" | "high" | "xhigh" | "max") {
        a.push("--effort".into());
        a.push(effort.to_string());
    }
    match crate::approvals::normalize_mode(mode) {
        "plan" => {
            a.push("--mode".into());
            a.push("plan".into());
        }
        "turbo" => {
            a.push("--dangerously-skip-permissions".into());
        }
        _ => {
            a.push("--mode".into());
            a.push("auto".into());
        }
    }
    if !session.is_empty() {
        a.push("--conversation".into());
        a.push(session.to_string());
    }
    if prompt.len() <= 16_000 {
        a.push("-p".into());
        a.push(prompt.to_string());
        (a, None)
    } else {
        a.push("-p".into());
        a.push("Follow the full instructions provided on stdin.".into());
        (a, Some(prompt.to_string()))
    }
}

fn run_antigravity(
    sink: &mut Sink,
    seat: &Seat,
    thread: &Thread,
    project: &Project,
    model: &str,
    effort: &str,
    prompt: &str,
    _bundle: &RuntimeBundle,
) -> Result<ProcResult, String> {
    let (program, pre) = resolve_program(&seat.path);
    let mut cmd = command(&program);
    cmd.args(pre);
    let eff_model = resolve_antigravity_model_for_effort(seat, model, effort);
    let (args, stdin_payload) = antigravity_args(&thread.mode, &eff_model, effort, &thread.cli_session, prompt);
    cmd.args(&args);
    cmd.env("KEYSTONE_API_URL", sink.eng.api_url());
    cmd.current_dir(&project.path);

    let turn = sink.turn;
    let mut acc = String::new();
    let mut think_acc = String::new();
    let mut tool_calls = 0i64;
    let text_id = format!("{}:msg", turn);
    let think_id = format!("{}:think", turn);
    let live = sink.live;
    let res = run_process(live, cmd, stdin_payload.as_deref(), |line| {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        let cid = s(&v, "conversation_id");
        let sid = if !cid.is_empty() { cid } else { s(&v, "session_id") };
        if !sid.is_empty() {
            sink.out.session = Some(sid.to_string());
        }
        let m_name = s(&v, "model");
        if !m_name.is_empty() {
            sink.out.model = Some(m_name.to_string());
        }

        match s(&v, "type") {
            "init" | "system" => {}
            "stream_event" => {
                let ev = &v["event"];
                match s(ev, "type") {
                    "content_block_start" => {
                        let cb = &ev["content_block"];
                        match s(cb, "type") {
                            "thinking" => sink.phase("Thinking", ""),
                            "text" => sink.phase("Writing reply", ""),
                            "tool_use" => {
                                let name = s(cb, "name");
                                if !name.is_empty() {
                                    sink.phase(&format!("Preparing {}", name), "");
                                }
                            }
                            _ => {}
                        }
                    }
                    "content_block_delta" => {
                        let d = &ev["delta"];
                        match s(d, "type") {
                            "text_delta" => {
                                let chunk = s(d, "text");
                                acc.push_str(chunk);
                                sink.delta(&text_id, "text", chunk);
                            }
                            "thinking_delta" => {
                                let chunk = s(d, "thinking");
                                think_acc.push_str(chunk);
                                sink.delta(&think_id, "thinking", chunk);
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            "thinking" | "reasoning" => {
                let chunk = {
                    let t = s(&v, "text");
                    if !t.is_empty() { t } else { s(&v, "content") }
                };
                if !chunk.is_empty() {
                    if v.get("delta").and_then(|x| x.as_bool()).unwrap_or(false) {
                        think_acc.push_str(chunk);
                        sink.delta(&think_id, "thinking", chunk);
                    } else {
                        sink.thinking(&think_id, chunk);
                    }
                }
            }
            "message" => {
                let role = s(&v, "role");
                if role.is_empty() || role == "assistant" || role == "model" {
                    let chunk = {
                        let c = s(&v, "content");
                        if !c.is_empty() { c } else { s(&v, "text") }
                    };
                    if v.get("delta").and_then(|x| x.as_bool()).unwrap_or(false) {
                        acc.push_str(chunk);
                        sink.delta(&text_id, "text", chunk);
                    } else if !chunk.is_empty() {
                        acc = chunk.to_string();
                    }
                }
            }
            "assistant" => {
                let msg = if v.get("message").map(|x| x.is_object()).unwrap_or(false) { &v["message"] } else { &v };
                if let Some(arr) = msg.get("content").and_then(|x| x.as_array()) {
                    for b in arr {
                        match s(b, "type") {
                            "text" => {
                                let t = s(b, "text");
                                if !t.is_empty() {
                                    acc = t.to_string();
                                }
                            }
                            "thinking" => {
                                let t = s(b, "thinking");
                                if !t.is_empty() {
                                    sink.thinking(&think_id, t);
                                }
                            }
                            "tool_use" | "tool_call" => {
                                let raw_id = {
                                    let a = s(b, "id");
                                    if !a.is_empty() { a } else { s(b, "tool_id") }
                                };
                                let id = format!("{}:{}", turn, raw_id);
                                let name = {
                                    let a = s(b, "name");
                                    if !a.is_empty() { a } else { s(b, "tool_name") }
                                };
                                let params = b.get("input").or_else(|| b.get("parameters")).cloned().unwrap_or(Value::Null);
                                tool_calls += 1;
                                sink.tool_start(&id, name, &tool_summary(&params), Some(&params), false);
                            }
                            _ => {}
                        }
                    }
                }
            }
            "tool_use" | "tool_call" => {
                let raw_id = {
                    let a = s(&v, "tool_id");
                    if !a.is_empty() {
                        a
                    } else if !s(&v, "tool_use_id").is_empty() {
                        s(&v, "tool_use_id")
                    } else {
                        s(&v, "id")
                    }
                };
                let id = format!("{}:{}", turn, raw_id);
                let name = {
                    let a = s(&v, "tool_name");
                    if !a.is_empty() { a } else { s(&v, "name") }
                };
                let params = v
                    .get("parameters")
                    .or_else(|| v.get("input"))
                    .or_else(|| v.get("arguments"))
                    .cloned()
                    .unwrap_or(Value::Null);
                if matches!(
                    name,
                    "replace" | "write_file" | "edit_file" | "write_to_file" | "replace_file_content" | "multi_replace_file_content"
                ) {
                    let fp = {
                        let a = s(&params, "file_path");
                        if !a.is_empty() {
                            a
                        } else if !s(&params, "path").is_empty() {
                            s(&params, "path")
                        } else if !s(&params, "TargetFile").is_empty() {
                            s(&params, "TargetFile")
                        } else {
                            s(&params, "Path")
                        }
                    };
                    if !fp.is_empty() {
                        sink.edited_files.push(fp.to_string());
                    }
                }
                tool_calls += 1;
                sink.tool_start(&id, name, &tool_summary(&params), Some(&params), false);
            }
            "tool_result" => {
                let raw_id = {
                    let a = s(&v, "tool_id");
                    if !a.is_empty() {
                        a
                    } else if !s(&v, "tool_use_id").is_empty() {
                        s(&v, "tool_use_id")
                    } else {
                        s(&v, "id")
                    }
                };
                let id = format!("{}:{}", turn, raw_id);
                let is_err = v.get("is_error").and_then(|x| x.as_bool()).unwrap_or(false)
                    || s(&v, "status").eq_ignore_ascii_case("error");
                let out_v = v.get("output").or_else(|| v.get("content")).unwrap_or(&Value::Null);
                sink.tool_end(&id, !is_err, &content_text(out_v));
            }
            "error" => {
                let msg = {
                    let m = s(&v, "message");
                    if !m.is_empty() { m } else { s(&v, "error") }
                };
                if !msg.is_empty() {
                    sink.error(msg);
                }
            }
            "result" => {
                sink.out.saw_result = true;
                let is_err = v.get("is_error").and_then(|x| x.as_bool()).unwrap_or(false)
                    || s(&v, "status").eq_ignore_ascii_case("error");
                sink.out.ok = !is_err;
                let u = if v.get("usage").map(|x| x.is_object()).unwrap_or(false) {
                    &v["usage"]
                } else {
                    &v["stats"]
                };
                if u.is_object() {
                    let cached = n(u, "cached_input_tokens")
                        .max(n(u, "cache_read_input_tokens"))
                        .max(n(u, "cached"));
                    let raw_in = n(u, "input_tokens").max(n(u, "prompt_tokens"));
                    let out_tok = n(u, "output_tokens").max(n(u, "completion_tokens"));
                    let cw = n(u, "cache_creation_input_tokens").max(n(u, "cache_write_input_tokens"));
                    sink.out.usage = Usage {
                        input: if raw_in >= cached { raw_in - cached } else { raw_in },
                        cache_read: cached,
                        cache_write: cw,
                        output: out_tok,
                    };
                    sink.out.ctx_tokens = raw_in.max(cached) + out_tok;
                }
                if let Some(c) = v.get("cost_usd").or_else(|| v.get("total_cost_usd")).and_then(|x| x.as_f64()) {
                    sink.out.cost_usd = Some(c);
                }
                let final_body = {
                    let r = s(&v, "result");
                    if !r.is_empty() {
                        r
                    } else if !s(&v, "text").is_empty() {
                        s(&v, "text")
                    } else {
                        s(&v, "response")
                    }
                };
                if is_err {
                    sink.out.error = Some(if !final_body.is_empty() {
                        final_body.to_string()
                    } else {
                        "Antigravity CLI ended with an error.".into()
                    });
                } else if acc.is_empty() && !final_body.is_empty() {
                    acc = final_body.to_string();
                }
            }
            _ => {}
        }
    })?;
    if !think_acc.is_empty() {
        sink.thinking(&think_id, &think_acc);
    }
    if !think_acc.is_empty() {
        sink.thinking(&think_id, &think_acc);
    }
    if !acc.is_empty() {
        sink.text(&text_id, &acc);
    }
    if !sink.out.saw_result && res.exit_ok && !acc.is_empty() {
        sink.out.saw_result = true;
        sink.out.ok = true;
    }
    sink.out.requests = tool_calls + 1;
    if sink.out.model.is_none() && !model.is_empty() {
        sink.out.model = Some(model.to_string());
    }
    Ok(res)
}

// ---------------------------------------------------------------------------------------------
// GitHub Copilot CLI (`copilot --output-format json`; event names per the Copilot session-event
// docs. Not exercised on the build machine.)
// ---------------------------------------------------------------------------------------------

/// Flags for one Copilot CLI turn. Split out so the mapping can be tested without the CLI.
fn copilot_args(mode: &str, model: &str, effort: &str, session: &str, resuming: bool, deny_rules: &[String]) -> Vec<String> {
    let mut a: Vec<String> = ["--output-format", "json", "--no-color", "--no-auto-update", "--no-ask-user"].iter().map(|x| x.to_string()).collect();
    if !model.is_empty() && model != "default" && model != "auto" {
        a.push(format!("--model={}", model));
    }
    let cop_effort = match effort {
        "none" | "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    };
    if let Some(eff) = cop_effort {
        a.push(format!("--effort={}", eff));
    }
    match crate::approvals::normalize_mode(mode) {
        // Read-only: deny rules win over every allow rule in this CLI.
        "plan" => a.extend(["--deny-tool=write".into(), "--deny-tool=shell".into()]),
        "turbo" => a.push("--allow-all".into()),
        // Edits and commands inside the project folder, without prompts.
        _ => a.extend(["--allow-tool=write".into(), "--allow-tool=shell".into(), "--allow-tool=keystone".into()]),
    }
    // Guardrail deny rules win even over `--allow-all`.
    a.extend(deny_rules.iter().cloned());
    // The CLI doesn't print its session id in this mode, so Keystone chooses it on the first turn.
    a.push(if resuming { format!("--resume={}", session) } else { format!("--session-id={}", session) });
    a
}

fn run_copilot(sink: &mut Sink, seat: &Seat, thread: &Thread, project: &Project, model: &str, effort: &str, prompt: &str, bundle: &RuntimeBundle) -> Result<ProcResult, String> {
    let resuming = !thread.cli_session.is_empty();
    let session = if resuming { thread.cli_session.clone() } else { crate::util::uuid_v4() };
    let (program, pre) = resolve_program(&seat.path);
    let mut cmd = command(&program);
    cmd.args(pre);
    cmd.args(copilot_args(&thread.mode, model, effort, &session, resuming, &bundle.copilot_deny_args));
    if thread.mode != "full" {
        for srv in crate::workstation::list_managed_mcp(&sink.eng.store) {
            if srv.enabled && !srv.name.trim().is_empty() {
                cmd.arg(format!("--allow-tool={}", srv.name.trim()));
            }
        }
    }
    let api_url = sink.eng.api_url();
    if let Some(mcp_cfg) = crate::workstation::materialize_mcp_config_for(
        "copilot",
        &sink.eng.data_dir,
        &sink.eng.store,
        &api_url,
        bundle.policy.in_app_browser || bundle.policy.computer_use,
    ) {
        // Copilot CLI requires `@` prefix when passing a JSON file path to `--additional-mcp-config`.
        cmd.arg("--additional-mcp-config").arg(format!("@{}", mcp_cfg.display()));
    }
    cmd.env("KEYSTONE_API_URL", &api_url);
    cmd.current_dir(&project.path);
    sink.out.session = Some(session);

    let turn = sink.turn;
    let live = sink.live;
    let mut started: std::collections::HashSet<String> = Default::default();
    let mut last_text = String::new();
    let mut last_id = format!("{}:msg", turn);
    let mut calls = 0i64;
    let mut saw_usage = false;
    let mut msg_out_tokens = 0i64;
    let mut premium: Option<i64> = None;
    let res = run_process(live, cmd, Some(prompt), |line| {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        let d = &v["data"];
        match s(&v, "type") {
            "session.start" => {
                if !s(d, "selectedModel").is_empty() {
                    sink.out.model = Some(s(d, "selectedModel").to_string());
                }
            }
            "session.model_change" => {
                if !s(d, "newModel").is_empty() {
                    sink.out.model = Some(s(d, "newModel").to_string());
                }
            }
            "assistant.turn_start" => {
                sink.phase("Thinking", "");
            }
            "assistant.intent" => {
                let intent = s(d, "intent");
                if !intent.is_empty() {
                    sink.phase("Intent", intent);
                }
            }
            "tool.execution_progress" => {
                let msg = s(d, "progressMessage");
                if !msg.is_empty() {
                    sink.phase("Running tool", msg);
                }
            }
            "subagent.started" => {
                let nm = s(d, "agentDisplayName");
                let nm = if nm.is_empty() { s(d, "agentName") } else { nm };
                if !nm.is_empty() {
                    sink.phase("Subagent", nm);
                }
            }
            "assistant.message_delta" => {
                let id = format!("{}:{}", turn, s(d, "messageId"));
                sink.delta(&id, "text", s(d, "deltaContent"));
            }
            "assistant.reasoning_delta" => {
                let id = format!("{}:r{}", turn, s(d, "reasoningId"));
                sink.delta(&id, "thinking", s(d, "deltaContent"));
            }
            "assistant.reasoning" => {
                let id = format!("{}:r{}", turn, s(d, "reasoningId"));
                sink.thinking(&id, s(d, "content"));
            }
            "assistant.message" => {
                let id = format!("{}:{}", turn, s(d, "messageId"));
                if !s(d, "model").is_empty() {
                    sink.out.model = Some(s(d, "model").to_string());
                }
                msg_out_tokens += n(d, "outputTokens");
                let text = s(d, "content");
                if !text.trim().is_empty() {
                    sink.text(&id, text);
                    last_text = text.to_string();
                    last_id = id;
                }
                for req in d["toolRequests"].as_array().into_iter().flatten() {
                    let tid = format!("{}:{}", turn, s(req, "toolCallId"));
                    if started.insert(tid.clone()) {
                        let name = s(req, "name");
                        let args = req.get("arguments").cloned().unwrap_or(Value::Null);
                        if matches!(name, "edit" | "create" | "write" | "write_file" | "replace" | "str_replace_editor") {
                            let fp = s(&args, "path");
                            let fp = if fp.is_empty() { s(&args, "file_path") } else { fp };
                            if !fp.is_empty() {
                                sink.edited_files.push(fp.to_string());
                            }
                        }
                        sink.tool_start(&tid, name, &tool_summary(&args), Some(&args), false);
                    }
                }
            }
            "tool.execution_start" => {
                let tid = format!("{}:{}", turn, s(d, "toolCallId"));
                if started.insert(tid.clone()) {
                    let name = s(d, "toolName");
                    let args = d.get("arguments").cloned().unwrap_or(Value::Null);
                    if matches!(name, "edit" | "create" | "write" | "write_file" | "replace" | "str_replace_editor") {
                        let fp = s(&args, "path");
                        let fp = if fp.is_empty() { s(&args, "file_path") } else { fp };
                        if !fp.is_empty() {
                            sink.edited_files.push(fp.to_string());
                        }
                    }
                    sink.tool_start(&tid, name, &tool_summary(&args), Some(&args), false);
                }
            }
            "tool.execution_complete" => {
                let tid = format!("{}:{}", turn, s(d, "toolCallId"));
                let ok = d.get("success").and_then(|x| x.as_bool()).unwrap_or(true);
                let body = if ok {
                    let r = &d["result"];
                    let long = s(r, "detailedContent");
                    if long.is_empty() { content_text(&r["content"]) } else { long.to_string() }
                } else {
                    s(&d["error"], "message").to_string()
                };
                sink.tool_end(&tid, ok, &truncate(&body, 20_000));
            }
            "assistant.usage" => {
                saw_usage = true;
                calls += 1;
                let cached = n(d, "cacheReadTokens");
                let input = n(d, "inputTokens");
                // Reported per model call: add them up for the turn.
                sink.out.usage.input += if input >= cached { input - cached } else { input };
                sink.out.usage.cache_read += cached;
                sink.out.usage.cache_write += n(d, "cacheWriteTokens");
                sink.out.usage.output += n(d, "outputTokens");
                sink.out.ctx_tokens = input.max(cached) + n(d, "outputTokens");
                if !s(d, "model").is_empty() {
                    sink.out.model = Some(s(d, "model").to_string());
                }
            }
            "session.usage_checkpoint" => {
                if let Some(p) = d.get("totalPremiumRequests").and_then(|x| x.as_i64()) {
                    premium = Some(p);
                }
                if !saw_usage {
                    if let Some(entry) = d.get("promptCacheBreakState").and_then(|x| x.as_array()).and_then(|a| a.first()) {
                        let active = s(entry, "lastActiveModel");
                        if !active.is_empty() && sink.out.model.is_none() {
                            sink.out.model = Some(active.to_string());
                        }
                        let stats = if !active.is_empty() {
                            entry.get("models").and_then(|m| m.get(active))
                        } else {
                            entry.get("models").and_then(|m| m.as_object()).and_then(|o| o.values().next())
                        };
                        if let Some(st) = stats {
                            let prompt_toks = n(st, "prompt_tokens");
                            let cache_read = n(st, "cache_read");
                            let cache_write = n(st, "cache_write");
                            let uncached = (prompt_toks - cache_read - cache_write).max(0);
                            sink.out.usage.input = uncached;
                            sink.out.usage.cache_read = cache_read;
                            sink.out.usage.cache_write = cache_write;
                            sink.out.usage.output = msg_out_tokens;
                            sink.out.ctx_tokens = prompt_toks + msg_out_tokens;
                        }
                    }
                }
            }
            "session.shutdown" => premium = d.get("totalPremiumRequests").and_then(|x| x.as_i64()),
            "session.error" => sink.error(s(d, "message")),
            "result" => {
                sink.out.saw_result = true;
                sink.out.ok = v.get("exitCode").and_then(|x| x.as_i64()).unwrap_or(0) == 0;
                if premium.is_none() {
                    premium = v.get("usage").and_then(|u| u.get("premiumRequests")).and_then(|x| x.as_i64());
                }
            }
            _ => {}
        }
    })?;
    if sink.out.final_text.is_empty() && !last_text.is_empty() {
        sink.text(&last_id, &last_text);
    }
    sink.out.requests = premium.unwrap_or(calls.max(1));
    Ok(res)
}

// ---------------------------------------------------------------------------------------------
// Ollama (local chat over HTTP)
// ---------------------------------------------------------------------------------------------

fn run_ollama(sink: &mut Sink, thread: &Thread, model: &str, prompt: &str, bundle: &RuntimeBundle, attachments: &[Value]) -> Result<(), String> {
    let base = crate::seats::ollama_base(&sink.eng.store);
    let mut messages: Vec<Value> = vec![];
    if !bundle.rules_prompt.is_empty() {
        messages.push(json!({ "role": "system", "content": bundle.rules_prompt }));
    }
    for ev in sink.eng.store.events_after(&thread.id, 0) {
        match ev.kind.as_str() {
            "user" => messages.push(json!({ "role": "user", "content": s(&ev.data, "text") })),
            "text" => messages.push(json!({ "role": "assistant", "content": s(&ev.data, "text") })),
            _ => {}
        }
    }
    // The newest user event is this turn's prompt; replace it with the full prompt (memory + brief) and any images.
    if messages.last().map(|m| m["role"] != "user").unwrap_or(true) {
        messages.push(json!({ "role": "user", "content": prompt }));
    }
    if let Some(last) = messages.last_mut() {
        if last["role"] == "user" {
            last["content"] = Value::String(prompt.to_string());
            let mut imgs: Vec<Value> = vec![];
            for att in attachments {
                if s(att, "kind") == "image" {
                    if let Ok(bytes) = std::fs::read(s(att, "path")) {
                        imgs.push(Value::String(crate::files::encode_base64(&bytes)));
                    }
                }
            }
            if !imgs.is_empty() {
                last["images"] = Value::Array(imgs);
            }
        }
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(4))
        .timeout_read(Duration::from_secs(600))
        .build();
    let resp = agent
        .post(&format!("{}/api/chat", base))
        .send_json(json!({ "model": model, "messages": messages, "stream": true }))
        .map_err(|e| format!("Couldn't reach Ollama at {}: {}", base, e))?;
    let id = format!("{}:msg", sink.turn);
    let think_id = format!("{}:think", sink.turn);
    let mut acc = String::new();
    let mut think_acc = String::new();
    let mut think_done = false;
    sink.phase("Thinking", model);
    let reader = BufReader::new(resp.into_reader());
    for line in reader.lines() {
        if sink.live.cancelled.load(Ordering::SeqCst) {
            break;
        }
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(err) = v.get("error").and_then(|x| x.as_str()) {
            return Err(err.to_string());
        }
        let tchunk = s(&v["message"], "thinking");
        if !tchunk.is_empty() {
            think_acc.push_str(tchunk);
            sink.delta(&think_id, "thinking", tchunk);
        }
        let chunk = s(&v["message"], "content");
        if !chunk.is_empty() {
            if !think_acc.is_empty() && !think_done {
                sink.thinking(&think_id, &think_acc);
                think_done = true;
            }
            acc.push_str(chunk);
            sink.delta(&id, "text", chunk);
        }
        if v.get("done").and_then(|x| x.as_bool()).unwrap_or(false) {
            if !think_acc.is_empty() && !think_done {
                sink.thinking(&think_id, &think_acc);
                think_done = true;
            }
            sink.out.usage = Usage { input: n(&v, "prompt_eval_count"), cache_read: 0, cache_write: 0, output: n(&v, "eval_count") };
            sink.out.ctx_tokens = n(&v, "prompt_eval_count") + n(&v, "eval_count");
            sink.out.saw_result = true;
        }
    }
    if !think_acc.is_empty() && !think_done {
        sink.thinking(&think_id, &think_acc);
    }
    sink.text(&id, &acc);
    sink.out.ok = true;
    sink.out.requests = 1;
    sink.out.model = Some(model.to_string());
    sink.out.cost_usd = Some(0.0);
    Ok(())
}

fn run_openrouter(sink: &mut Sink, thread: &Thread, project: &Project, model: &str, effort: &str, prompt: &str, bundle: &RuntimeBundle, attachments: &[Value]) -> Result<(), String> {
    let live = sink.live;
    let eng = sink.eng;
    let turn_seq = sink.turn;
    let res = crate::openrouter::run_turn(
        eng,
        live,
        thread,
        project,
        model,
        effort,
        prompt,
        bundle,
        attachments,
        turn_seq,
        |ev| match ev {
            crate::openrouter::TurnEvent::Delta { id, kind, text } => sink.delta(id, kind, text),
            crate::openrouter::TurnEvent::Text { id, text } => sink.text(id, text),
            crate::openrouter::TurnEvent::Thinking { id, text } => sink.thinking(id, text),
            crate::openrouter::TurnEvent::ToolStart { id, name, summary, input } => sink.tool_start(id, name, summary, input, false),
            crate::openrouter::TurnEvent::ToolEnd { id, ok, output } => sink.tool_end(id, ok, output),
        },
    )?;
    sink.out.saw_result = true;
    sink.out.ok = res.ok;
    sink.out.error = res.error;
    sink.out.model = res.model;
    sink.out.usage = Usage {
        input: res.input_tokens,
        cache_read: res.cache_read_tokens,
        cache_write: 0,
        output: res.output_tokens,
    };
    sink.out.ctx_tokens = res.ctx_tokens;
    sink.out.cost_usd = res.cost_usd;
    sink.out.requests = res.requests.max(1);
    if !res.final_text.is_empty() {
        sink.out.final_text = res.final_text;
    }
    sink.edited_files.extend(res.edited_files);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Sending a turn
// ---------------------------------------------------------------------------------------------

pub const HANDOFF_PROMPT: &str = "We are about to continue this work in a fresh thread to keep the context small. \
Write a handoff brief for the agent that will pick it up. It will have none of this conversation, so make the brief self-contained. \
Do not use any tools. Keep the brief under 400 words, in this shape:\n\n\
## Goal\nWhat we are trying to achieve, in one or two sentences.\n\n\
## State\nWhat is done and verified. What is in progress. Name exact files, functions, branches and commands.\n\n\
## Decisions\nChoices already made and the reason for each, so they are not re-argued.\n\n\
## Next steps\nThe ordered list of what to do next.\n\n\
## Gotchas\nAnything surprising that cost time (failing commands, environment quirks, things that looked right but were not).\n\n\
After the brief, if this conversation uncovered 1 to 4 genuinely durable facts worth remembering in FUTURE unrelated threads (architecture invariants, key decisions, or non-obvious build/env gotchas — never secrets or temporary task progress), append a JSON block in this exact tag (or omit if none):\n\
<keystone-memories-json>\n\
[{\"kind\":\"decision|gotcha|invariant\",\"title\":\"Short title\",\"body\":\"1-2 crisp sentences\",\"files\":[\"relative/path.ts\"],\"tags\":\"space separated\",\"pinned\":false}]\n\
</keystone-memories-json>";

struct RunGuard<'a>(&'a Live, &'a Engine);
impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_ephemeral();
        self.0.running.store(false, Ordering::SeqCst);
        self.0.cancelled.store(false, Ordering::SeqCst);
        *lock(&self.0.version) += 1;
        self.0.cv.notify_all();
        self.1.power.sync(self.1);
    }
}

/// Start a turn. Returns immediately; progress arrives as thread events.
pub fn send(eng: &Arc<Engine>, thread_id: &str, text: &str, handoff: bool) -> Result<Value, String> {
    send_with_attachments(eng, thread_id, text, handoff, vec![])
}

/// Start a turn with optional user-attached images/files.
pub fn send_with_attachments(eng: &Arc<Engine>, thread_id: &str, text: &str, handoff: bool, attachments: Vec<Value>) -> Result<Value, String> {
    let mut thread = eng.store.get_thread(thread_id).ok_or("Thread not found")?;
    let mut project = if thread.project_id.is_empty() {
        let scratch = eng.data_dir.join("scratch");
        let _ = std::fs::create_dir_all(&scratch);
        Project {
            id: String::new(),
            path: scratch.to_string_lossy().to_string(),
            name: "General".into(),
            created_at: 0,
            opened_at: 0,
            pinned: false,
        }
    } else {
        eng.store.get_project(&thread.project_id).ok_or("Project not found")?
    };
    // If this thread runs in an isolated git worktree, execute the agent inside that worktree.
    if !thread.worktree_path.is_empty() && Path::new(&thread.worktree_path).is_dir() {
        project.path = thread.worktree_path.clone();
    }
    if !Path::new(&project.path).is_dir() {
        return Err(format!("The project folder no longer exists: {}", project.path));
    }
    let seat = eng.seat(&thread.seat).ok_or_else(|| format!("Unknown seat: {}", thread.seat))?;
    if !seat.installed || seat.kind == "tool" {
        return Err(format!("{} isn't available on this machine. {}", seat.name, seat.note));
    }
    let user_text = if handoff { HANDOFF_PROMPT.to_string() } else { text.trim().to_string() };
    if user_text.is_empty() && attachments.is_empty() {
        return Err("Write a message or attach a file first.".into());
    }
    let slash_exp = if handoff {
        None
    } else {
        let proj_opt = if project.id.is_empty() { None } else { Some(&project) };
        crate::slash::expand_for_send(&eng.data_dir, &eng.store, proj_opt, &user_text)
    };
    let live = eng.hub.live(&eng.store, thread_id);
    if live.running.swap(true, Ordering::SeqCst) {
        return Err("This thread is still working. Stop it or wait for it to finish.".into());
    }
    live.cancelled.store(false, Ordering::SeqCst);
    eng.power.sync(eng);

    // --- routing (model + reasoning effort) ----------------------------------------------
    let (model, effort, route) = if seat.kind == "chat" {
        let m = if thread.model == "auto" || thread.model.is_empty() {
            seat.models.first().map(|m| m.id.clone()).unwrap_or_default()
        } else {
            thread.model.clone()
        };
        (m, String::new(), None)
    } else if handoff {
        // Summarise on the model that already has this context cached.
        let m = if thread.last_model.is_empty() { tiering::model_for(&eng.store, &seat, "standard").unwrap_or_default() } else { thread.last_model.clone() };
        (m, "low".to_string(), None)
    } else if thread.model == "auto" || thread.model.is_empty() {
        let mut r = tiering::route(&eng.store, &seat, &user_text, &thread.last_model, thread.ctx_tokens);
        if let Some(forced) = slash_exp.as_ref().and_then(|e| e.force_tier) {
            if let Some(fm) = tiering::model_for(&eng.store, &seat, forced) {
                r.tier = forced.to_string();
                r.model = fm;
                r.effort = tiering::effort_for(&eng.store, &seat, forced);
                r.held = false;
                r.reasons.insert(0, format!("{} workflow", slash_exp.as_ref().unwrap().badge));
            }
        }
        (r.model.clone(), r.effort.clone(), Some(r))
    } else {
        let eff = tiering::normalize_effort(&thread.effort);
        (thread.model.clone(), eff, None)
    };
    if seat.kind == "chat" && model.is_empty() {
        live.running.store(false, Ordering::SeqCst);
        return Err(format!("{} has no models available. {}", seat.name, seat.note));
    }

    // --- guardrails & runtime bundle (materialised cleanly under Keystone's data dir) ---
    let claude_lean = eng.setting_bool("claude.lean", false);
    let bundle = guardrails::materialize_runtime(&eng.data_dir, &eng.store, &project, &seat.id, claude_lean);

    // --- prompt assembly (rules, memory & handoff brief on turn 0 or right after switching seats) ---
    let first_turn = thread.turns == 0;
    let switched_seat = !first_turn && thread.cli_session.is_empty() && !thread.seed.is_empty();
    let fresh_session = first_turn || switched_seat;
    let mut prompt = String::new();
    let mut recalled: Vec<Value> = vec![];
    let mut memory_tokens = 0;
    if fresh_session && !handoff {
        if !bundle.rules_prompt.is_empty() && !matches!(seat.id.as_str(), "claude" | "ollama" | "openrouter") {
            prompt.push_str(&bundle.rules_prompt);
            prompt.push_str("\n\n");
        }
        if first_turn && eng.setting_bool("memory.inject", true) {
            let budget = eng.setting_i64("memory.budget", 600);
            let scope = if thread.project_id.is_empty() { None } else { Some(thread.project_id.as_str()) };
            let proj_path = if thread.project_id.is_empty() { None } else { Some(project.path.as_str()) };
            let att_paths: Vec<String> = attachments.iter().filter_map(|a| a.get("name").and_then(|x| x.as_str()).map(|s| s.to_string())).collect();
            let r = memory::recall_smart(&eng.store, &user_text, scope, proj_path, &att_paths, budget);
            memory_tokens = r.tokens;
            for d in &r.details {
                recalled.push(json!({
                    "id": d.memory.id,
                    "title": d.memory.title,
                    "kind": d.memory.kind,
                    "via": d.via,
                    "stale": matches!(d.freshness.state.as_str(), "stale" | "missing_files"),
                }));
            }
            prompt.push_str(&r.block);
        }
        if !thread.seed.is_empty() {
            prompt.push_str(&format!(
                "<handoff-brief note=\"Summary of prior conversation on this work. Continue from here.\">\n{}\n</handoff-brief>\n\n",
                thread.seed.trim()
            ));
        }
    }
    if !attachments.is_empty() && !handoff {
        let mut lines = vec![];
        for att in &attachments {
            let p = s(att, "path");
            if !p.is_empty() {
                lines.push(format!("- {} ({})", p, s(att, "mime")));
            }
        }
        if !lines.is_empty() {
            prompt.push_str("<attached-files note=\"Files attached by the user for this message. Inspect them if relevant.\">\n");
            prompt.push_str(&lines.join("\n"));
            prompt.push_str("\n</attached-files>\n\n");
        }
    }
    if let Some(ref exp) = slash_exp {
        prompt.push_str(&exp.prompt);
    } else {
        prompt.push_str(&user_text);
    }

    if first_turn && thread.title.is_empty() {
        let line = user_text
            .lines()
            .find(|l| !l.trim().is_empty())
            .or_else(|| attachments.first().and_then(|a| a.get("name").and_then(|x| x.as_str())))
            .unwrap_or("New thread")
            .trim();
        thread.title = if handoff { "Handoff".into() } else { line.chars().take(64).collect() };
    }
    if switched_seat {
        // Consume the temporary seat-switch seed so subsequent turns don't re-send it.
        thread.seed.clear();
    }
    thread.updated_at = now_ms();
    let _ = eng.store.save_thread(&thread);
    if !project.id.is_empty() {
        eng.store.touch_project(&project.id);
    }

    let mut ev = json!({
        "text": if handoff { "Write a handoff brief for a fresh thread." } else { user_text.as_str() },
        "model": model,
        "effort": effort,
        "handoff": handoff,
    });
    if !attachments.is_empty() {
        ev["attachments"] = Value::Array(attachments.clone());
    }
    if !recalled.is_empty() {
        ev["memories"] = Value::Array(recalled);
        ev["memory_tokens"] = json!(memory_tokens);
    }
    if let Some(r) = &route {
        ev["route"] = json!({ "tier": r.tier, "model": r.model, "effort": r.effort, "reasons": r.reasons, "held": r.held, "note": r.note });
    }
    if let Some(ref exp) = slash_exp {
        ev["slash"] = json!(exp.badge);
    }
    let turn_seq = live.emit(&eng.store, thread_id, "user", ev, true);

    let eng2 = eng.clone();
    let tid = thread_id.to_string();
    let model_out = model.clone();
    let tier = route.as_ref().map(|r| r.tier.clone()).unwrap_or_else(|| tiering::tier_of_model(&seat, &model));
    std::thread::spawn(move || {
        let live = eng2.hub.live(&eng2.store, &tid);
        let _guard = RunGuard(&live, &eng2);
        let started = Instant::now();
        let mut sink = Sink {
            eng: &eng2,
            live: &live,
            thread_id: &tid,
            out: Outcome::default(),
            tools: HashMap::new(),
            root: project.path.clone(),
            turn: turn_seq,
            edited_files: vec![],
            touched_files: memory::extract_file_paths(&user_text),
            persist: true,
        };

        let proc = match seat.id.as_str() {
            "claude" => run_claude(&mut sink, &seat, &thread, &project, &model, &effort, &prompt, &bundle).map(Some),
            "codex" => run_codex(&mut sink, &seat, &thread, &project, &model, &effort, &prompt, &bundle, &attachments).map(Some),
            "antigravity" => run_antigravity(&mut sink, &seat, &thread, &project, &model, &effort, &prompt, &bundle).map(Some),
            "gemini" => run_gemini(&mut sink, &seat, &thread, &project, &model, &prompt, &bundle).map(Some),
            "copilot" => run_copilot(&mut sink, &seat, &thread, &project, &model, &effort, &prompt, &bundle).map(Some),
            "openrouter" => run_openrouter(&mut sink, &thread, &project, &model, &effort, &prompt, &bundle, &attachments).map(|_| None),
            "ollama" => run_ollama(&mut sink, &thread, &model, &prompt, &bundle, &attachments).map(|_| None),
            other => Err(format!("No adapter for seat '{}'", other)),
        };
        let cancelled = live.cancelled.load(Ordering::SeqCst);
        // Post-turn auto-format for seats without native PostToolUse hooks (Claude already ran live per edit).
        if !cancelled && bundle.policy.auto_format && seat.id != "claude" && !sink.edited_files.is_empty() {
            let formatted = guardrails::format_edited_files(Path::new(&project.path), &sink.edited_files);
            if formatted > 0 {
                sink.status(&format!("Auto-formatted {} {}", formatted, if formatted == 1 { "file" } else { "files" }));
            }
        }
        let mut out = std::mem::take(&mut sink.out);
        match proc {
            Err(e) => {
                out.ok = false;
                out.error = Some(e);
            }
            Ok(Some(p)) => {
                if cancelled {
                    out.ok = false;
                    out.error = Some("Stopped.".into());
                } else if !out.saw_result {
                    out.ok = false;
                    if out.error.is_none() {
                        let detail = if !p.stderr_tail.is_empty() { p.stderr_tail } else { p.stray };
                        out.error = Some(if detail.trim().is_empty() {
                            format!("{} exited without a result{}.", seat.name, if p.exit_ok { "" } else { " (non-zero exit code)" })
                        } else {
                            truncate(detail.trim(), 1500)
                        });
                    }
                }
            }
            Ok(None) => {
                if cancelled {
                    out.ok = false;
                    out.error = Some("Stopped.".into());
                }
            }
        }
        if out.ctx_window == 0 {
            out.ctx_window = seat_model_ctx(&seat, &model);
        }

        // --- persist thread stats ---
        let mut t = eng2.store.get_thread(&tid).unwrap_or(thread.clone());
        if out.saw_result || out.ok {
            t.turns += 1;
        }
        t.requests += out.requests;
        t.tok_in += out.usage.input;
        t.tok_cache_read += out.usage.cache_read;
        t.tok_cache_write += out.usage.cache_write;
        t.tok_out += out.usage.output;
        t.cost_usd += out.cost_usd.unwrap_or(0.0);
        if out.ctx_tokens > 0 {
            t.ctx_tokens = out.ctx_tokens;
        }
        if out.ctx_window > 0 {
            t.ctx_window = out.ctx_window;
        }
        if let Some(sid) = out.session.as_ref().filter(|x| !x.is_empty()) {
            t.cli_session = sid.clone();
        }
        if out.saw_result {
            t.last_model = out.model.clone().filter(|m| !m.is_empty()).unwrap_or(model.clone());
            t.tier = tier.clone();
        }
        // Capture live git HEAD/branch and touched files for stale-context drift tracking.
        let mut head_sha_now = String::new();
        let mut branch_now = String::new();
        if !project.id.is_empty() {
            if let Some((sha, br)) = git::head_info(&project.path) {
                head_sha_now = sha.clone();
                branch_now = br.clone();
                t.last_git_sha = sha;
                t.last_git_branch = br;
            }
        }
        let mut turn_files: Vec<String> = sink.touched_files.clone();
        for ef in &sink.edited_files {
            let rel = strip_root(ef, &project.path).replace('\\', "/").trim_start_matches("./").to_string();
            if !rel.is_empty() && !turn_files.iter().any(|x| x.eq_ignore_ascii_case(&rel)) {
                turn_files.push(rel);
            }
        }
        if !turn_files.is_empty() {
            let merged = memory::merge_csv(&t.touched_files, &turn_files.join(", "));
            let capped: Vec<String> = memory::parse_files(&merged).into_iter().take(24).collect();
            t.touched_files = capped.join(", ");
        }
        t.updated_at = now_ms();
        let _ = eng2.store.save_thread(&t);

        if let Some(err) = out.error.as_ref().filter(|_| !out.ok) {
            live.emit(&eng2.store, &tid, "error", json!({ "text": err }), true);
        }
        let mut end = json!({
            "ok": out.ok,
            "usage": { "input": out.usage.input, "cache_read": out.usage.cache_read, "cache_write": out.usage.cache_write, "output": out.usage.output },
            "ctx_tokens": t.ctx_tokens,
            "ctx_window": t.ctx_window,
            "duration_ms": started.elapsed().as_millis() as i64,
            "model": out.model.clone().filter(|m| !m.is_empty()).unwrap_or(model.clone()),
            "tier": tier,
            "requests": out.requests,
        });
        if let Some(c) = out.cost_usd {
            end["cost_usd"] = json!(c);
        }
        live.emit(&eng2.store, &tid, "turn_end", end, true);
        let hook_root = if project.id.is_empty() { None } else { Some(Path::new(project.path.as_str())) };
        guardrails::run_after_turn_hooks(&eng2.data_dir, hook_root, &tid, out.ok, &sink.edited_files);

        if handoff && out.ok && !out.final_text.trim().is_empty() {
            let title = format!("{} (continued)", t.title.trim_end_matches(" (continued)"));
            let mem_scope = if t.project_id.is_empty() { "global" } else { t.project_id.as_str() };
            let (mut clean_brief, extracted) = memory::split_handoff_memories(&out.final_text, mem_scope, &head_sha_now, &t.id);
            let mut promoted: Vec<Value> = vec![];
            for item in extracted {
                if let Ok((mem, was_merged)) = memory::upsert_dedup(&eng2.store, &item) {
                    promoted.push(json!({ "id": mem.id, "title": mem.title, "kind": mem.kind, "merged": was_merged }));
                }
            }
            if !branch_now.is_empty() && !head_sha_now.is_empty() {
                clean_brief.push_str(&format!("\n\n_Snapshot at handoff: branch `{}` @ `{}`._", branch_now, head_sha_now));
            }
            if let Ok(nt) = eng2.store.create_thread(&t.project_id, &t.seat, &t.model, &t.mode, clean_brief.trim(), &t.id, &title) {
                // Stamp parent thread as reflected so auto-dream won't re-distill the same work.
                eng2.store.mark_thread_reflected(&t.id, now_ms());
                live.emit(
                    &eng2.store,
                    &tid,
                    "handoff",
                    json!({
                        "thread_id": nt.id,
                        "title": nt.title,
                        "promoted_memories": promoted,
                    }),
                    true,
                );
            }
        }

        // Release `running` lock before dispatching any queued follow-up message.
        drop(_guard);
        if !cancelled {
            let next_msg = {
                let mut q = lock(&live.queue);
                if q.is_empty() { None } else { Some(q.remove(0)) }
            };
            if let Some(qm) = next_msg {
                let remaining = lock(&live.queue).clone();
                live.emit(&eng2.store, &tid, "queue", json!({ "items": remaining }), false);
                let _ = send_with_attachments(&eng2, &tid, &qm.text, false, qm.attachments);
            }
        }
    });

    Ok(json!({ "ok": true, "model": model_out }))
}

pub fn queue_list(eng: &Engine, thread_id: &str) -> Vec<QueuedMessage> {
    let live = eng.hub.live(&eng.store, thread_id);
    let out = lock(&live.queue).clone();
    out
}

pub fn queue_add(eng: &Arc<Engine>, thread_id: &str, text: &str, attachments: Vec<Value>) -> Result<Value, String> {
    if eng.store.get_thread(thread_id).is_none() {
        return Err("Thread not found".into());
    }
    let clean = text.trim().to_string();
    if clean.is_empty() && attachments.is_empty() {
        return Err("Write a message first.".into());
    }
    let live = eng.hub.live(&eng.store, thread_id);
    if !live.running.load(Ordering::SeqCst) {
        return send_with_attachments(eng, thread_id, &clean, false, attachments);
    }
    let item = QueuedMessage { id: crate::util::new_id("q"), text: clean, attachments };
    let items = {
        let mut q = lock(&live.queue);
        q.push(item.clone());
        q.clone()
    };
    live.emit(&eng.store, thread_id, "queue", json!({ "items": items }), false);
    Ok(json!({ "queued": true, "item": item, "items": items }))
}

pub fn queue_remove(eng: &Engine, thread_id: &str, qid: &str) -> Vec<QueuedMessage> {
    let live = eng.hub.live(&eng.store, thread_id);
    let items = {
        let mut q = lock(&live.queue);
        q.retain(|x| x.id != qid);
        q.clone()
    };
    live.emit(&eng.store, thread_id, "queue", json!({ "items": items }), false);
    items
}

/// Fork a thread at a specific event sequence number, seeding the new thread with prior turns.
pub fn fork_thread(eng: &Engine, thread_id: &str, up_to_seq: i64, include_turn: bool) -> Result<Value, String> {
    let orig = eng.store.get_thread(thread_id).ok_or("Thread not found")?;
    let all = eng.store.events_after(thread_id, 0);
    let mut transcript = String::new();
    let mut edited_text = String::new();
    for ev in &all {
        if ev.seq == up_to_seq && ev.kind == "user" {
            edited_text = s(&ev.data, "text").to_string();
            if !include_turn {
                break;
            }
        }
        if ev.seq > up_to_seq {
            break;
        }
        match ev.kind.as_str() {
            "user" => {
                let txt = s(&ev.data, "text");
                if !txt.trim().is_empty() {
                    transcript.push_str("User:\n");
                    transcript.push_str(&truncate(txt, 2500));
                    transcript.push_str("\n\n");
                }
            }
            "text" => {
                let txt = s(&ev.data, "text");
                if !txt.trim().is_empty() {
                    transcript.push_str("Assistant:\n");
                    transcript.push_str(&truncate(txt, 3000));
                    transcript.push_str("\n\n");
                }
            }
            _ => {}
        }
    }
    let seed = if transcript.trim().is_empty() {
        orig.seed.clone()
    } else {
        let mut s_out = String::new();
        if !orig.seed.trim().is_empty() {
            s_out.push_str(orig.seed.trim());
            s_out.push_str("\n\n");
        }
        s_out.push_str("## Prior conversation before this fork\n\n");
        s_out.push_str(&truncate(transcript.trim(), 12_000));
        s_out
    };
    let title = format!("{} (fork)", orig.title.trim_end_matches(" (fork)"));
    let mut nt = eng.store.create_thread(&orig.project_id, &orig.seat, &orig.model, &orig.mode, &seed, &orig.id, &title)?;
    nt.effort = orig.effort.clone();
    if !orig.worktree_path.is_empty() || !nt.effort.is_empty() {
        nt.worktree_path = orig.worktree_path.clone();
        nt.worktree_branch = orig.worktree_branch.clone();
        let _ = eng.store.save_thread(&nt);
    }
    Ok(json!({ "thread": nt, "draft_text": if include_turn { "" } else { edited_text.as_str() } }))
}

pub fn cancel(eng: &Engine, thread_id: &str) -> bool {
    let live = eng.hub.live(&eng.store, thread_id);
    if !live.running.load(Ordering::SeqCst) {
        eng.approvals.cancel_for_thread(eng, thread_id);
        return false;
    }
    live.cancelled.store(true, Ordering::SeqCst);
    eng.approvals.cancel_for_thread(eng, thread_id);
    if let Some(pid) = *lock(&live.pid) {
        kill_tree(pid);
    }
    true
}

/// Run an ephemeral, read-only single-shot text completion on any installed seat without creating
/// a thread or persisting any events (used by Memory Reflection / "Dreaming").
pub fn run_oneshot_text(eng: &Arc<Engine>, seat: &Seat, model: &str, project_path: &str, prompt: &str) -> Result<String, String> {
    let work_dir = if !project_path.is_empty() && Path::new(project_path).is_dir() {
        project_path.to_string()
    } else {
        let scratch = eng.data_dir.join("scratch");
        let _ = std::fs::create_dir_all(&scratch);
        scratch.to_string_lossy().to_string()
    };
    let project = Project {
        id: String::new(),
        path: work_dir.clone(),
        name: "Reflection".into(),
        created_at: 0,
        opened_at: 0,
        pinned: false,
    };
    let thread = Thread {
        id: String::new(),
        project_id: String::new(),
        title: "Memory Reflection".into(),
        seat: seat.id.clone(),
        model: model.to_string(),
        mode: "plan".into(),
        ..Default::default()
    };
    let bundle = guardrails::materialize_runtime(&eng.data_dir, &eng.store, &project, &seat.id, true);
    let live = Live::new(0);
    let mut sink = Sink {
        eng,
        live: &live,
        thread_id: "",
        out: Outcome::default(),
        tools: HashMap::new(),
        root: work_dir,
        turn: 0,
        edited_files: vec![],
        touched_files: vec![],
        persist: false,
    };
    let res = match seat.id.as_str() {
        "claude" => run_claude(&mut sink, seat, &thread, &project, model, "low", prompt, &bundle).map(|_| ()),
        "codex" => run_codex(&mut sink, seat, &thread, &project, model, "low", prompt, &bundle, &[]).map(|_| ()),
        "gemini" => run_gemini(&mut sink, seat, &thread, &project, model, prompt, &bundle).map(|_| ()),
        "antigravity" => run_antigravity(&mut sink, seat, &thread, &project, model, "low", prompt, &bundle).map(|_| ()),
        "copilot" => run_copilot(&mut sink, seat, &thread, &project, model, "low", prompt, &bundle).map(|_| ()),
        "openrouter" => run_openrouter(&mut sink, &thread, &project, model, "low", prompt, &bundle, &[]),
        "ollama" => run_ollama(&mut sink, &thread, model, prompt, &bundle, &[]),
        other => Err(format!("One-shot completion does not support seat '{}'", other)),
    };
    res?;
    if !sink.out.ok {
        return Err(sink.out.error.unwrap_or_else(|| "Completion call returned no output".into()));
    }
    if sink.out.final_text.trim().is_empty() {
        return Err("Completion call returned empty text".into());
    }
    Ok(sink.out.final_text)
}

/// Answer an ephemeral `/btw` side-question without modifying files, blocking an active turn,
/// touching `cli_session`, or polluting the thread's context window.
pub fn run_btw(
    eng: &Arc<Engine>,
    thread_id: Option<&str>,
    project_id: Option<&str>,
    seat_override: Option<&str>,
    question: &str,
) -> Result<Value, String> {
    let q = question.trim();
    if q.is_empty() {
        return Err("Ask a question after /btw (e.g. /btw what port does Vite run on?).".into());
    }
    let started = Instant::now();
    let thread = thread_id.filter(|s| !s.is_empty()).and_then(|id| eng.store.get_thread(id));
    let eff_pid = thread
        .as_ref()
        .map(|t| t.project_id.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| project_id.map(str::to_string).filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let proj_path = if let Some(ref t) = thread {
        if !t.worktree_path.is_empty() && Path::new(&t.worktree_path).is_dir() {
            t.worktree_path.clone()
        } else if !eff_pid.is_empty() {
            eng.store.get_project(&eff_pid).map(|p| p.path).unwrap_or_default()
        } else {
            String::new()
        }
    } else if !eff_pid.is_empty() {
        eng.store.get_project(&eff_pid).map(|p| p.path).unwrap_or_default()
    } else {
        String::new()
    };

    let wanted_seat = seat_override
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| thread.as_ref().map(|t| t.seat.clone()).filter(|s| !s.is_empty()));
    let seats = eng.seats(false);
    let seat = wanted_seat
        .as_deref()
        .and_then(|id| seats.iter().find(|s| s.id == id && s.installed && s.kind != "tool"))
        .or_else(|| seats.iter().find(|s| s.installed && s.kind == "agent"))
        .or_else(|| seats.iter().find(|s| s.installed && s.kind != "tool"))
        .cloned()
        .ok_or("No installed agent seat available to answer /btw.")?;

    let model = if seat.kind == "chat" {
        seat.models.first().map(|m| m.id.clone()).unwrap_or_default()
    } else {
        tiering::model_for(&eng.store, &seat, "light")
            .or_else(|| tiering::model_for(&eng.store, &seat, "standard"))
            .unwrap_or_else(|| "auto".into())
    };

    // Build a bounded digest of the thread's recent turns so /btw has context without mutating the thread.
    let mut ctx_digest = String::new();
    if let Some(ref t) = thread {
        let mut pairs: Vec<String> = vec![];
        for ev in eng.store.events_after(&t.id, 0) {
            match ev.kind.as_str() {
                "user" => {
                    let txt = ev.data.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
                    if !txt.is_empty() {
                        pairs.push(format!("User: {}", truncate(txt, 500)));
                    }
                }
                "text" => {
                    let txt = ev.data.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
                    if !txt.is_empty() {
                        pairs.push(format!("Assistant: {}", truncate(txt, 700)));
                    }
                }
                _ => {}
            }
        }
        let recent: Vec<String> = pairs.into_iter().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect();
        if !recent.is_empty() {
            ctx_digest = format!(
                "<thread-context note=\"Recent turns from the active thread for background only. This is a read-only /btw side-question and will NOT be appended to the main thread.\">\n{}\n</thread-context>\n\n",
                truncate(&recent.join("\n\n"), 3600)
            );
        }
    }

    let prompt = format!(
        "{}You are answering a quick `/btw` side-question in read-only mode. Give a concise, direct, accurate answer grounded in the thread context and workspace if needed. Do NOT edit files or run destructive commands.\n\nSide question: {}",
        ctx_digest, q
    );

    let answer = run_oneshot_text(eng, &seat, &model, &proj_path, &prompt)?;
    Ok(json!({
        "question": q,
        "answer": answer,
        "seat": seat.id,
        "seat_name": seat.name,
        "model": model,
        "duration_ms": started.elapsed().as_millis() as i64,
    }))
}

#[cfg(test)]
mod path_tests {
    use super::strip_root;

    #[test]
    fn strips_project_prefix_in_both_slash_styles() {
        let root = r"C:\work\demo-repo";
        assert_eq!(strip_root(r"C:\work\demo-repo\src\price.ts", root), r"src\price.ts");
        assert_eq!(strip_root("c:/work/demo-repo/src/price.ts  lines 1–40", root), "src/price.ts  lines 1–40");
        assert_eq!(strip_root(r"C:\work\demo-repo", root), ".");
        assert_eq!(strip_root(r"C:\work\demo-repo-old\a.ts", root), r"C:\work\demo-repo-old\a.ts");
        assert_eq!(strip_root("npm test", root), "npm test");
    }
}

#[cfg(test)]
mod copilot_tests {
    use super::copilot_args;

    #[test]
    fn modes_map_to_copilot_permission_flags() {
        let deny = vec!["--deny-tool=read(.env)".to_string(), "--deny-tool=shell(rm -rf:*)".to_string()];
        let plan = copilot_args("plan", "auto", "", "11111111-1111-4111-8111-111111111111", false, &deny);
        assert!(plan.contains(&"--deny-tool=write".to_string()) && plan.contains(&"--deny-tool=shell".to_string()));
        assert!(plan.contains(&"--deny-tool=read(.env)".to_string()));
        assert!(!plan.iter().any(|a| a.starts_with("--allow") || a.starts_with("--model") || a.starts_with("--effort")));
        assert!(plan.contains(&"--session-id=11111111-1111-4111-8111-111111111111".to_string()));

        let edit = copilot_args("edit", "claude-sonnet-5.5", "high", "abc", true, &deny);
        assert!(edit.contains(&"--allow-tool=write".to_string()) && edit.contains(&"--allow-tool=shell".to_string()));
        assert!(edit.contains(&"--model=claude-sonnet-5.5".to_string()));
        assert!(edit.contains(&"--effort=high".to_string()));
        assert!(edit.contains(&"--resume=abc".to_string()));
        assert!(!edit.iter().any(|a| a == "--allow-all"));

        let full = copilot_args("full", "", "xhigh", "abc", true, &deny);
        assert!(full.contains(&"--allow-all".to_string()));
        assert!(full.contains(&"--effort=xhigh".to_string()));
        assert!(full.contains(&"--deny-tool=shell(rm -rf:*)".to_string()));
        // Never wait on a question nobody can answer.
        for args in [&plan, &edit, &full] {
            assert!(args.contains(&"--no-ask-user".to_string()));
            assert_eq!(&args[..2], ["--output-format".to_string(), "json".to_string()]);
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolve_program_runs_native_exe_shims_directly_and_js_shims_via_node() {
        let dir = std::env::temp_dir().join(format!("ks_shim_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let claude_bin = dir.join("node_modules").join("@anthropic-ai").join("claude-code").join("bin");
        let codex_bin = dir.join("node_modules").join("@openai").join("codex").join("bin");
        std::fs::create_dir_all(&claude_bin).unwrap();
        std::fs::create_dir_all(&codex_bin).unwrap();
        let claude_exe = claude_bin.join("claude.exe");
        let codex_js = codex_bin.join("codex.js");
        let fake_node = dir.join("node.exe");
        std::fs::write(&claude_exe, b"").unwrap();
        std::fs::write(&codex_js, b"").unwrap();
        std::fs::write(&fake_node, b"").unwrap();

        let claude_cmd = dir.join("claude.cmd");
        std::fs::write(
            &claude_cmd,
            "@ECHO off\r\n\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n",
        )
        .unwrap();
        let codex_cmd = dir.join("codex.cmd");
        std::fs::write(
            &codex_cmd,
            "@ECHO off\r\n\"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n",
        )
        .unwrap();

        let (prog_c, pre_c) = super::resolve_program(claude_cmd.to_str().unwrap());
        assert_eq!(prog_c, claude_exe);
        assert!(pre_c.is_empty());

        let (prog_x, pre_x) = super::resolve_program(codex_cmd.to_str().unwrap());
        assert_eq!((prog_x, pre_x), (fake_node, vec![codex_js.to_string_lossy().to_string()]));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod antigravity_tests {
    use super::antigravity_args;

    #[test]
    fn maps_modes_models_and_sessions_for_agy() {
        let (plan, stdin) = antigravity_args("plan", "Gemini 4 Neon", "high", "", "Review architecture");
        assert!(stdin.is_none());
        assert_eq!(&plan[..2], ["--output-format", "stream-json"]);
        assert!(plan.windows(2).any(|w| w == ["--model", "Gemini 4 Neon"]));
        assert!(plan.windows(2).any(|w| w == ["--effort", "high"]));
        assert!(plan.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(plan.windows(2).any(|w| w == ["-p", "Review architecture"]));

        let (edit, _) = antigravity_args("edit", "auto", "low", "conv-123", "Fix bug");
        assert!(!edit.iter().any(|a| a == "--model"));
        assert!(edit.windows(2).any(|w| w == ["--effort", "low"]));
        assert!(edit.windows(2).any(|w| w == ["--mode", "auto"]));
        assert!(edit.windows(2).any(|w| w == ["--conversation", "conv-123"]));

        let (full, _) = antigravity_args("full", "Orchestrator (Carbon)", "xhigh", "conv-123", "Ship it");
        assert!(full.iter().any(|a| a == "--dangerously-skip-permissions"));
        assert!(full.windows(2).any(|w| w == ["--effort", "xhigh"]));
        assert!(!full.iter().any(|a| a == "--mode"));

        let huge = "x".repeat(20_000);
        let (_, huge_stdin) = antigravity_args("edit", "", "", "", &huge);
        assert_eq!(huge_stdin.as_deref(), Some(huge.as_str()));
    }

    #[test]
    fn extracts_partial_tool_hints_from_streaming_json() {
        assert_eq!(
            super::extract_partial_tool_hint(r#"{"file_path": "ui/src/views/Workspace.vue", "old_str"#),
            Some("ui/src/views/Workspace.vue".to_string())
        );
        assert_eq!(
            super::extract_partial_tool_hint(r#"{"command":"cargo test -p keystone-core","desc"#),
            Some("cargo test -p keystone-core".to_string())
        );
        assert_eq!(super::extract_partial_tool_hint(r#"{"file_path": "incomplete"#), None);
    }
}
