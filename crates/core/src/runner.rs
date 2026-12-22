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
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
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

pub type LiveSteerHook = Box<dyn Fn(&QueuedMessage) -> Result<(), String> + Send + Sync>;

pub struct Live {
    seq: Mutex<i64>,
    ephemeral: Mutex<Vec<Event>>,
    version: Mutex<u64>,
    cv: Condvar,
    pub running: AtomicBool,
    pub cancelled: AtomicBool,
    pub steered_interrupt: AtomicBool,
    pub pid: Mutex<Option<u32>>,
    pub queue: Mutex<Vec<QueuedMessage>>,
    pub steer_inbox: Mutex<Vec<QueuedMessage>>,
    pub steer_redirect: Mutex<Option<QueuedMessage>>,
    pub steer_mode: Mutex<String>,
    pub live_steer_hook: Mutex<Option<LiveSteerHook>>,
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
            steered_interrupt: AtomicBool::new(false),
            pid: Mutex::new(None),
            queue: Mutex::new(vec![]),
            steer_inbox: Mutex::new(vec![]),
            steer_redirect: Mutex::new(None),
            steer_mode: Mutex::new(String::new()),
            live_steer_hook: Mutex::new(None),
        }
    }

    pub fn has_steers(&self) -> bool {
        !lock(&self.steer_inbox).is_empty()
    }

    pub fn take_steers(&self) -> Vec<QueuedMessage> {
        std::mem::take(&mut *lock(&self.steer_inbox))
    }

    pub fn set_steer_mode(&self, mode: &str) {
        *lock(&self.steer_mode) = mode.to_string();
    }

    pub fn steer_capability(&self) -> String {
        if !self.running.load(Ordering::SeqCst) {
            return String::new();
        }
        let m = lock(&self.steer_mode).clone();
        if m.is_empty() { "redirect".into() } else { m }
    }

    pub fn set_live_steer_hook(&self, hook: Option<LiveSteerHook>) {
        *lock(&self.live_steer_hook) = hook;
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

    pub fn steer_mode(&self, thread_id: &str) -> String {
        lock(&self.map).get(thread_id).map(|l| l.steer_capability()).unwrap_or_default()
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
    for key in [
        "command",
        "CommandLine",
        "file_path",
        "TargetFile",
        "AbsolutePath",
        "DirectoryPath",
        "path",
        "Path",
        "notebook_path",
        "pattern",
        "query",
        "Query",
        "url",
        "Url",
        "prompt",
        "description",
        "skill",
        "subject",
        "code",
    ] {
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

/// Directories under Keystone's data dir that hold user-attached images/files or tool screenshots.
/// Passed to CLIs via `--add-dir` / `--include-directories` so `Read` works outside the project root.
fn keystone_attachment_dirs(data_dir: &Path, bundle: &RuntimeBundle) -> Vec<PathBuf> {
    let mut dirs = vec![];
    let uploads = data_dir.join("uploads");
    let _ = std::fs::create_dir_all(&uploads);
    dirs.push(uploads);
    let generated = data_dir.join("generated");
    if generated.is_dir() {
        dirs.push(generated);
    }
    if bundle.policy.computer_use {
        let shots = data_dir.join("computer-shots");
        let _ = std::fs::create_dir_all(&shots);
        dirs.push(shots);
    }
    if bundle.policy.in_app_browser {
        let shots = data_dir.join("browser-shots");
        if shots.is_dir() {
            dirs.push(shots);
        }
    }
    dirs
}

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
    // Grant read access to Keystone's uploads/screenshots folders (kept write-protected by PreToolUse hook).
    for dir in keystone_attachment_dirs(&sink.eng.data_dir, bundle) {
        cmd.arg("--add-dir").arg(dir);
    }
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
    let workspace_trusted = crate::security::is_workspace_trusted(&sink.eng.store, Path::new(&project.path));
    if sink.eng.setting_bool("claude.lean", false) || !workspace_trusted {
        // Lean mode OR untrusted workspace: skip repo `.mcp.json` and slash-command auto-loading.
        // Hard guardrails in `--settings` still apply at zero token cost.
        cmd.arg("--strict-mcp-config");
        if sink.eng.setting_bool("claude.lean", false) {
            cmd.arg("--disable-slash-commands");
        }
    }
    if !sink.eng.setting_bool("claude.lean", false) {
        if let Some(mcp_cfg) = crate::workstation::materialize_mcp_config(
            &sink.eng.data_dir,
            &sink.eng.store,
            &sink.eng.api_url(),
            bundle.policy.in_app_browser || bundle.policy.computer_use || bundle.policy.web_search,
        ) {
            cmd.arg("--mcp-config").arg(mcp_cfg);
        }
    }
    cmd.env("KEYSTONE_API_URL", sink.eng.api_url());
    cmd.env("KEYSTONE_AGENT_TOKEN", &sink.eng.auth.agent_token);
    cmd.env("KEYSTONE_THREAD_ID", &thread.id);
    cmd.env("KEYSTONE_PROJECT_ID", &project.id);
    cmd.env("KEYSTONE_MODE", norm_mode);
    cmd.env("KEYSTONE_SEAT", "claude");
    cmd.current_dir(&project.path);
    scrub_env(&mut cmd);

    // Apply Keystone's Claude Code cost/caching guards AFTER `scrub_env` so parent env scrubbing
    // can never clear them.
    if sink.eng.setting_bool("claude.disable_fast_mode", true) {
        // Block accidental 2x Fast Mode surcharges and mid-session cache rewrites at fast pricing.
        cmd.env("CLAUDE_CODE_DISABLE_FAST_MODE", "1");
    }
    let cache_ttl = sink
        .eng
        .store
        .get_setting("claude.cache_ttl")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match cache_ttl.as_str() {
        "1h" => {
            cmd.env("CLAUDE_CODE_PROMPT_CACHE_TTL", "1h");
            cmd.env("ENABLE_PROMPT_CACHING_1H", "1");
        }
        "5m" => {
            cmd.env("CLAUDE_CODE_PROMPT_CACHE_TTL", "5m");
            cmd.env("FORCE_PROMPT_CACHING_5M", "1");
        }
        _ => {}
    }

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
            if crate::approvals::normalize_mode(&thread.mode) == "review" {
                return Err("Codex app-server is unavailable; refusing to fall back to non-interactive `codex exec` in Request Review mode.".into());
            }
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
    if bundle.policy.in_app_browser || bundle.policy.computer_use || bundle.policy.web_search {
        if let Some(cli) = guardrails::keystone_cli_path() {
            let cli_toml = serde_json::to_string(&cli.to_string_lossy()).unwrap_or_default();
            let url_toml = serde_json::to_string(&api_url).unwrap_or_default();
            let mcp_args = if crate::openrouter::tools_defer_enabled(&sink.eng.store) {
                "mcp_servers.keystone.args=[\"mcp\",\"--deferred\"]"
            } else {
                "mcp_servers.keystone.args=[\"mcp\"]"
            };
            cmd.args(["-c", &format!("mcp_servers.keystone.command={}", cli_toml)]);
            cmd.args(["-c", mcp_args]);
            cmd.args(["-c", "mcp_servers.keystone.startup_timeout_sec=30"]);
            cmd.args(["-c", "mcp_servers.keystone.tool_timeout_sec=1860"]);
            cmd.args(["-c", &format!("mcp_servers.keystone.env.KEYSTONE_API_URL={}", url_toml)]);
            let tid_toml = serde_json::to_string(&thread.id).unwrap_or_default();
            cmd.args(["-c", &format!("mcp_servers.keystone.env.KEYSTONE_THREAD_ID={}", tid_toml)]);
            cmd.args(["-c", "mcp_servers.keystone.env.KEYSTONE_SEAT=\"codex\""]);
            if !project.id.is_empty() {
                let pid_toml = serde_json::to_string(&project.id).unwrap_or_default();
                cmd.args(["-c", &format!("mcp_servers.keystone.env.KEYSTONE_PROJECT_ID={}", pid_toml)]);
            }
        }
    }
    let web_pol = crate::web::load_policy(&sink.eng.store, Some(&project.id));
    let allow_native_codex_search =
        web_pol.enabled && web_pol.allowed_domains.is_empty() && web_pol.blocked_domains.is_empty();
    cmd.args([
        "-c",
        if allow_native_codex_search {
            "web_search=\"live\""
        } else {
            "web_search=\"disabled\""
        },
    ]);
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
    cmd.env("KEYSTONE_AGENT_TOKEN", &sink.eng.auth.agent_token);
    cmd.env("KEYSTONE_THREAD_ID", &thread.id);
    cmd.env("KEYSTONE_PROJECT_ID", &project.id);
    cmd.env("KEYSTONE_MODE", crate::approvals::normalize_mode(&thread.mode));
    cmd.env("KEYSTONE_SEAT", &seat.id);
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
            if let Ok(safe) = crate::security::resolve_allowed_attachment_path(&sink.eng.data_dir, Some(Path::new(&project.path)), &p) {
                input_items.push(json!({ "type": "localImage", "path": safe.to_string_lossy().to_string() }));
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

    // Share `stdin` and `active_turn_id` so `runner::steer` can send native Codex `turn/steer`
    // JSON-RPC requests mid-turn without interrupting the session or invalidating prompt cache.
    let stdin_shared = Arc::new(Mutex::new(stdin));
    let active_turn_id = Arc::new(Mutex::new(String::new()));
    let steer_rpc_id = Arc::new(AtomicI64::new(100));
    {
        let stdin_for_steer = stdin_shared.clone();
        let turn_id_for_steer = active_turn_id.clone();
        let rpc_id_for_steer = steer_rpc_id.clone();
        let codex_tid_for_steer = codex_tid.clone();
        let data_dir_for_steer = sink.eng.data_dir.clone();
        let proj_path_for_steer = project.path.clone();
        live.set_steer_mode("live");
        live.set_live_steer_hook(Some(Box::new(move |msg: &QueuedMessage| {
            let expected_turn = lock(&turn_id_for_steer).clone();
            if expected_turn.is_empty() {
                return Err("Codex turn has not started yet".into());
            }
            let mut steer_items: Vec<Value> = vec![];
            if !msg.text.trim().is_empty() {
                steer_items.push(json!({ "type": "text", "text": msg.text }));
            }
            for att in &msg.attachments {
                if s(att, "kind") == "image" {
                    let p = s(att, "path");
                    if let Ok(safe) = crate::security::resolve_allowed_attachment_path(
                        &data_dir_for_steer,
                        Some(Path::new(&proj_path_for_steer)),
                        p,
                    ) {
                        steer_items.push(json!({ "type": "localImage", "path": safe.to_string_lossy().to_string() }));
                    }
                }
            }
            if steer_items.is_empty() {
                return Err("Empty steer message".into());
            }
            let req_id = rpc_id_for_steer.fetch_add(1, Ordering::SeqCst);
            let payload = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "turn/steer",
                "params": {
                    "threadId": codex_tid_for_steer,
                    "expectedTurnId": expected_turn,
                    "input": steer_items,
                }
            });
            let mut st_guard = lock(&stdin_for_steer);
            write_rpc_line(&mut *st_guard, &payload)
        })));
    }
    struct CodexSteerCleanup<'a>(&'a Live);
    impl Drop for CodexSteerCleanup<'_> {
        fn drop(&mut self) {
            self.0.set_live_steer_hook(None);
        }
    }
    let _steer_cleanup = CodexSteerCleanup(live);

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

        // Check response to `turn/start` (id: 4) and `turn/steer` (id >= 100)
        if v.get("method").is_none() {
            if let Some(resp_id) = v.get("id").and_then(|x| x.as_i64()) {
                if resp_id == 4 {
                    if let Some(err) = v.get("error") {
                        sink.out.saw_result = true;
                        sink.out.ok = false;
                        sink.out.error = Some(err.get("message").and_then(|x| x.as_str()).unwrap_or("Codex turn/start failed").to_string());
                        break;
                    }
                    if let Some(tid_s) = v.pointer("/result/turn/id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        *lock(&active_turn_id) = tid_s.to_string();
                    }
                    continue;
                }
                if resp_id >= 100 {
                    if let Some(err) = v.get("error") {
                        let emsg = err.get("message").and_then(|x| x.as_str()).unwrap_or("Live steer rejected");
                        sink.status(&format!("Codex live steer note: {}", emsg));
                    }
                    continue;
                }
            }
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
                    let _ = write_rpc_line(&mut *lock(&stdin_shared), &json!({ "jsonrpc": "2.0", "id": req_id, "result": { "decision": codex_dec } }));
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
                    let _ = write_rpc_line(&mut *lock(&stdin_shared), &json!({ "jsonrpc": "2.0", "id": req_id, "result": { "decision": codex_dec } }));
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
                    let _ = write_rpc_line(&mut *lock(&stdin_shared), &json!({ "jsonrpc": "2.0", "id": req_id, "result": res_body }));
                }
                "item/tool/requestUserInput" => {
                    let mut ans_map = serde_json::Map::new();
                    if let Ok(res) = crate::approvals::ask_user_blocking(
                        sink.eng,
                        &thread.id,
                        &project.id,
                        "codex",
                        "Codex has a question",
                        params,
                        Some(&live.cancelled),
                    ) {
                        if let Some(obj) = res.get("answers").and_then(|x| x.as_object()) {
                            for (k, val) in obj {
                                let arr: Vec<Value> = val
                                    .get("answers")
                                    .and_then(|x| x.as_array())
                                    .cloned()
                                    .unwrap_or_default();
                                ans_map.insert(k.clone(), json!({ "answers": arr }));
                            }
                        }
                    }
                    let _ = write_rpc_line(&mut *lock(&stdin_shared), &json!({ "jsonrpc": "2.0", "id": req_id, "result": { "answers": Value::Object(ans_map) } }));
                }
                _ => {
                    let _ = write_rpc_line(
                        &mut *lock(&stdin_shared),
                        &json!({ "jsonrpc": "2.0", "id": req_id, "error": { "code": -32601, "message": format!("Unsupported server request: {}", method) } }),
                    );
                }
            }
            continue;
        }

        // --- Server Notifications ---
        match method {
            "turn/started" => {
                if let Some(tid_s) = params.pointer("/turn/id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                    *lock(&active_turn_id) = tid_s.to_string();
                }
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

    drop(_steer_cleanup);
    drop(stdin_shared);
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
    if bundle.policy.in_app_browser || bundle.policy.computer_use || bundle.policy.web_search {
        if let Some(cli) = guardrails::keystone_cli_path() {
            let cli_toml = serde_json::to_string(&cli.to_string_lossy()).unwrap_or_default();
            let url_toml = serde_json::to_string(&api_url).unwrap_or_default();
            let mcp_args = if crate::openrouter::tools_defer_enabled(&sink.eng.store) {
                "mcp_servers.keystone.args=[\"mcp\",\"--deferred\"]"
            } else {
                "mcp_servers.keystone.args=[\"mcp\"]"
            };
            cmd.args(["-c", &format!("mcp_servers.keystone.command={}", cli_toml)]);
            cmd.args(["-c", mcp_args]);
            cmd.args(["-c", "mcp_servers.keystone.startup_timeout_sec=30"]);
            cmd.args(["-c", "mcp_servers.keystone.tool_timeout_sec=1860"]);
            cmd.args(["-c", &format!("mcp_servers.keystone.env.KEYSTONE_API_URL={}", url_toml)]);
            let tid_toml = serde_json::to_string(&thread.id).unwrap_or_default();
            cmd.args(["-c", &format!("mcp_servers.keystone.env.KEYSTONE_THREAD_ID={}", tid_toml)]);
            cmd.args(["-c", "mcp_servers.keystone.env.KEYSTONE_SEAT=\"codex\""]);
            if !project.id.is_empty() {
                let pid_toml = serde_json::to_string(&project.id).unwrap_or_default();
                cmd.args(["-c", &format!("mcp_servers.keystone.env.KEYSTONE_PROJECT_ID={}", pid_toml)]);
            }
        }
    }
    let web_pol = crate::web::load_policy(&sink.eng.store, Some(&project.id));
    let allow_native_codex_search =
        web_pol.enabled && web_pol.allowed_domains.is_empty() && web_pol.blocked_domains.is_empty();
    cmd.args([
        "-c",
        if allow_native_codex_search {
            "web_search=\"live\""
        } else {
            "web_search=\"disabled\""
        },
    ]);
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
            if let Ok(safe) = crate::security::resolve_allowed_attachment_path(&sink.eng.data_dir, Some(Path::new(&project.path)), &p) {
                cmd.arg("-i").arg(safe);
            }
        }
    }
    cmd.arg("-");
    cmd.env("KEYSTONE_API_URL", &api_url);
    cmd.env("KEYSTONE_AGENT_TOKEN", &sink.eng.auth.agent_token);
    cmd.env("KEYSTONE_THREAD_ID", &thread.id);
    cmd.env("KEYSTONE_PROJECT_ID", &project.id);
    cmd.env("KEYSTONE_MODE", crate::approvals::normalize_mode(&thread.mode));
    cmd.env("KEYSTONE_SEAT", &seat.id);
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
    let workspace_trusted = crate::security::is_workspace_trusted(&sink.eng.store, Path::new(&project.path));
    if workspace_trusted {
        cmd.arg("--skip-trust");
    }
    cmd.args(["--output-format", "stream-json"]);
    for dir in keystone_attachment_dirs(&sink.eng.data_dir, bundle) {
        cmd.arg("--include-directories").arg(dir);
    }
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
    cmd.env("KEYSTONE_AGENT_TOKEN", &sink.eng.auth.agent_token);
    cmd.env("KEYSTONE_THREAD_ID", &thread.id);
    cmd.env("KEYSTONE_PROJECT_ID", &project.id);
    cmd.env("KEYSTONE_MODE", crate::approvals::normalize_mode(&thread.mode));
    cmd.env("KEYSTONE_SEAT", &seat.id);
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
    let candidates: &[&str] = match effort {
        "low" | "none" => &["low"],
        "medium" => &["medium"],
        "high" => &["high"],
        "xhigh" | "max" => &["xhigh", "high"],
        _ => return model.to_string(),
    };
    for sfx in ["-low", "-medium", "-high", "-xhigh"] {
        if let Some(base) = model.strip_suffix(sfx) {
            for target_sfx in candidates {
                let candidate = format!("{}-{}", base, target_sfx);
                if seat.models.iter().any(|m| m.id == candidate) {
                    return candidate;
                }
            }
            break;
        }
    }
    model.to_string()
}

/// Flags for one Antigravity CLI turn. Split out so the mapping can be unit-tested without `agy`.
fn antigravity_args(mode: &str, model: &str, effort: &str, session: &str, prompt: &str) -> (Vec<String>, Option<String>) {
    let mut a: Vec<String> = vec!["--output-format".into(), "stream-json".into()];
    let explicit_model = !model.is_empty() && model != "default" && model != "auto";
    if explicit_model {
        a.push("--model".into());
        a.push(model.to_string());
    }
    // `agy 1.6+` hard-rejects `--effort` when `--model` already encodes its effort suffix
    // (`-low`/`-medium`/`-high`/`-xhigh`) with any mismatch (e.g. `none`, `max`, or unsupported
    // `xhigh` on Carbon/Claude), and rejects `--effort` outright on Orchestrator models.
    let m_low = model.to_ascii_lowercase();
    let model_encodes_effort = m_low.ends_with("-low")
        || m_low.ends_with("-medium")
        || m_low.ends_with("-high")
        || m_low.ends_with("-xhigh");
    let model_is_orchestrator = m_low.contains("orchestrator");
    if !model_encodes_effort
        && !model_is_orchestrator
        && matches!(effort, "none" | "low" | "medium" | "high" | "xhigh" | "max")
    {
        a.push("--effort".into());
        a.push(effort.to_string());
    }
    match crate::approvals::normalize_mode(mode) {
        "plan" => {
            a.push("--mode".into());
            a.push("plan".into());
        }
        "review" => {
            a.push("--mode".into());
            a.push("accept-edits".into());
        }
        "turbo" => {
            a.push("--mode".into());
            a.push("auto".into());
            a.push("--dangerously-skip-permissions".into());
        }
        _ => {
            // Headless `agy` print mode defaults to `request-review` (which has no TTY to approve
            // commands/edits) unless `--dangerously-skip-permissions` is passed in Auto mode.
            a.push("--mode".into());
            a.push("auto".into());
            a.push("--dangerously-skip-permissions".into());
        }
    }
    if !session.is_empty() {
        a.push("--conversation".into());
        a.push(session.to_string());
    }
    if prompt.len() <= 12_000 {
        a.push("-p".into());
        a.push(prompt.to_string());
        (a, None)
    } else {
        // Use `agy`'s native `--input-format stream-json` NDJSON stdin protocol for long prompts
        // (avoids Windows CreateProcess 32KB command-line limit when carrying continuity bridges!).
        a.push("--input-format".into());
        a.push("stream-json".into());
        let line = format!("{}\n", json!({ "event": "user", "message": { "content": prompt } }));
        (a, Some(line))
    }
}

#[derive(Default)]
struct AgyStreamState {
    step_text: HashMap<i64, String>,
    step_think: HashMap<i64, String>,
    started_tools: std::collections::HashSet<i64>,
    ended_tools: std::collections::HashSet<i64>,
    legacy_acc: String,
    legacy_think: String,
    emitted_any_text: bool,
    step_usage_seen: bool,
    api_requests: i64,
    tool_calls: i64,
    num_turns: i64,
}

fn parse_agy_usage(u: &Value) -> Option<(Usage, i64)> {
    if !u.is_object() {
        return None;
    }
    let cached = n(u, "cache_read_tokens")
        .max(n(u, "cached_input_tokens"))
        .max(n(u, "cache_read_input_tokens"))
        .max(n(u, "cached"));
    let raw_in = n(u, "input_tokens").max(n(u, "prompt_tokens"));
    let out_tok = n(u, "output_tokens").max(n(u, "completion_tokens"));
    let cw = n(u, "cache_creation_input_tokens").max(n(u, "cache_write_input_tokens"));
    if raw_in == 0 && out_tok == 0 && cached == 0 && cw == 0 {
        return None;
    }
    // Native `agy 1.6+` reports `input_tokens` as already-uncached (so `total_tokens == input_tokens + output_tokens`),
    // whereas legacy/OpenAI-style payloads include `cached` inside `input_tokens`.
    let total_reported = n(u, "total_tokens");
    let raw_in_excludes_cache = u.get("cache_read_tokens").is_some()
        || (total_reported > 0 && (total_reported - (raw_in + out_tok)).abs() <= 2)
        || raw_in < cached;
    let new_in = if raw_in_excludes_cache { raw_in } else { raw_in - cached };
    let ctx = new_in + cached + cw + out_tok;
    Some((
        Usage {
            input: new_in,
            cache_read: cached,
            cache_write: cw,
            output: out_tok,
        },
        ctx,
    ))
}

fn add_agy_step_usage(st: &mut AgyStreamState, sink: &mut Sink, u: &Value) {
    if let Some((delta, ctx)) = parse_agy_usage(u) {
        if !st.step_usage_seen {
            sink.out.usage = delta;
            st.step_usage_seen = true;
        } else {
            sink.out.usage.input += delta.input;
            sink.out.usage.cache_read += delta.cache_read;
            sink.out.usage.cache_write += delta.cache_write;
            sink.out.usage.output += delta.output;
        }
        sink.out.ctx_tokens = ctx;
    }
}

fn apply_agy_usage(sink: &mut Sink, u: &Value) {
    if let Some((usage, ctx)) = parse_agy_usage(u) {
        sink.out.usage = usage;
        sink.out.ctx_tokens = ctx;
    }
}

fn track_agy_edited_file(sink: &mut Sink, name: &str, params: &Value) {
    if matches!(
        name,
        "replace"
            | "write_file"
            | "edit_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "sed_file"
            | "notebook_edit"
    ) {
        for k in ["file_path", "TargetFile", "AbsolutePath", "path", "Path", "notebook_path"] {
            let fp = s(params, k);
            if !fp.is_empty() {
                sink.edited_files.push(fp.to_string());
                break;
            }
        }
    }
}

fn handle_antigravity_event(st: &mut AgyStreamState, sink: &mut Sink, v: &Value) {
    let turn = sink.turn;
    let cid = s(v, "conversation_id");
    let sid = if !cid.is_empty() { cid } else { s(v, "session_id") };
    if !sid.is_empty() {
        sink.out.session = Some(sid.to_string());
    }
    let m_name = s(v, "model");
    if !m_name.is_empty() {
        sink.out.model = Some(m_name.to_string());
    }

    // Native `agy 1.6+` NDJSON envelope: `{ "event": "init" | "step_update" | "result" | "error", ... }`
    let ev_name = s(v, "event");
    if !ev_name.is_empty() {
        match ev_name {
            "init" => {
                let init = &v["init"];
                let im = s(init, "model");
                if !im.is_empty() {
                    sink.out.model = Some(im.to_string());
                    sink.phase("Thinking", im);
                } else {
                    sink.phase("Thinking", "Antigravity");
                }
            }
            "step_update" => {
                let su = &v["step_update"];
                if !su.is_object() {
                    return;
                }
                let scid = s(su, "conversation_id");
                if !scid.is_empty() {
                    sink.out.session = Some(scid.to_string());
                }
                let idx = n(su, "step_index");
                let state = s(su, "state");
                let step_type = s(su, "step_type");
                match step_type {
                    "agent_response" => {
                        let think_id = format!("{}:think:{}", turn, idx);
                        let msg_id = format!("{}:msg:{}", turn, idx);
                        let t_delta = {
                            let a = s(su, "thinking_delta");
                            if !a.is_empty() {
                                a
                            } else if !s(su, "thought_delta").is_empty() {
                                s(su, "thought_delta")
                            } else {
                                s(su, "reasoning_delta")
                            }
                        };
                        if !t_delta.is_empty() {
                            st.step_think.entry(idx).or_default().push_str(t_delta);
                            sink.delta(&think_id, "thinking", t_delta);
                        }
                        let delta = s(su, "text_delta");
                        if !delta.is_empty() {
                            if let Some(th) = st.step_think.remove(&idx) {
                                if !th.is_empty() {
                                    sink.thinking(&think_id, &th);
                                }
                            }
                            st.step_text.entry(idx).or_default().push_str(delta);
                            st.emitted_any_text = true;
                            sink.delta(&msg_id, "text", delta);
                        }
                        if state.eq_ignore_ascii_case("DONE") {
                            st.api_requests += 1;
                            if let Some(th) = st.step_think.remove(&idx) {
                                if !th.is_empty() {
                                    sink.thinking(&think_id, &th);
                                }
                            }
                            if let Some(txt) = st.step_text.remove(&idx) {
                                if !txt.is_empty() {
                                    st.emitted_any_text = true;
                                    sink.text(&msg_id, &txt);
                                }
                            }
                            add_agy_step_usage(st, sink, &su["usage"]);
                        }
                    }
                    "tool" => {
                        let tid = format!("{}:step:{}", turn, idx);
                        let info = &su["tool_info"];
                        let name = {
                            let a = s(su, "tool_name");
                            if !a.is_empty() { a } else { s(info, "name") }
                        };
                        let params = info
                            .get("parameters")
                            .or_else(|| info.get("input"))
                            .or_else(|| info.get("arguments"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        if st.started_tools.insert(idx) {
                            st.tool_calls += 1;
                            track_agy_edited_file(sink, name, &params);
                            sink.tool_start(&tid, name, &tool_summary(&params), Some(&params), false);
                        }
                        if matches!(state.to_ascii_uppercase().as_str(), "DONE" | "ERROR" | "FAILED" | "CANCELLED")
                            && st.ended_tools.insert(idx)
                        {
                            let err_s = s(info, "error");
                            let ok = state.eq_ignore_ascii_case("DONE") && err_s.is_empty();
                            let out_txt = if !err_s.is_empty() {
                                err_s.to_string()
                            } else {
                                content_text(info.get("output").or_else(|| info.get("result")).unwrap_or(&Value::Null))
                            };
                            sink.tool_end(&tid, ok, &out_txt);
                        }
                    }
                    "error" => {
                        let msg = {
                            let a = s(su, "error");
                            if !a.is_empty() { a } else { s(su, "message") }
                        };
                        if !msg.is_empty() {
                            sink.error(msg);
                        }
                    }
                    _ => {}
                }
            }
            "result" => {
                let r = &v["result"];
                let rcid = s(r, "conversation_id");
                if !rcid.is_empty() {
                    sink.out.session = Some(rcid.to_string());
                }
                sink.out.saw_result = true;
                let status = s(r, "status");
                let err_s = s(r, "error");
                let is_err = !err_s.is_empty()
                    || matches!(status.to_ascii_uppercase().as_str(), "ERROR" | "FAILED" | "CANCELLED");
                sink.out.ok = !is_err;
                // `result.usage` in `agy` is cumulative across the entire conversation; prefer
                // per-step usage accumulated during THIS turn so resumed turns don't double-bill.
                if !st.step_usage_seen {
                    apply_agy_usage(sink, &r["usage"]);
                }
                let nt = n(r, "num_turns");
                if nt > 0 {
                    st.num_turns = nt;
                }
                if let Some(c) = r.get("cost_usd").or_else(|| r.get("total_cost_usd")).and_then(|x| x.as_f64()) {
                    sink.out.cost_usd = Some(c);
                }
                if is_err {
                    sink.out.error = Some(if !err_s.is_empty() {
                        err_s.to_string()
                    } else if !s(r, "response").is_empty() {
                        s(r, "response").to_string()
                    } else {
                        "Antigravity CLI ended with an error.".into()
                    });
                } else {
                    // Flush any still-open step buffers first.
                    let open_keys: Vec<i64> = st.step_text.keys().copied().collect();
                    for k in open_keys {
                        if let Some(txt) = st.step_text.remove(&k) {
                            if !txt.is_empty() {
                                st.emitted_any_text = true;
                                sink.text(&format!("{}:msg:{}", turn, k), &txt);
                            }
                        }
                    }
                    let resp = s(r, "response").trim();
                    if !st.emitted_any_text && !resp.is_empty() {
                        st.emitted_any_text = true;
                        sink.text(&format!("{}:msg", turn), resp);
                    }
                }
            }
            "error" => {
                let msg = {
                    let a = s(v, "message");
                    if !a.is_empty() { a } else { s(v, "error") }
                };
                if !msg.is_empty() {
                    sink.error(msg);
                }
            }
            _ => {}
        }
        return;
    }

    // Legacy / Anthropic-shaped `"type"` fallback (kept for compatibility with older/alternate builds).
    let text_id = format!("{}:msg", turn);
    let think_id = format!("{}:think", turn);
    match s(v, "type") {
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
                            st.legacy_acc.push_str(chunk);
                            sink.delta(&text_id, "text", chunk);
                        }
                        "thinking_delta" => {
                            let chunk = s(d, "thinking");
                            st.legacy_think.push_str(chunk);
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
                let t = s(v, "text");
                if !t.is_empty() { t } else { s(v, "content") }
            };
            if !chunk.is_empty() {
                if v.get("delta").and_then(|x| x.as_bool()).unwrap_or(false) {
                    st.legacy_think.push_str(chunk);
                    sink.delta(&think_id, "thinking", chunk);
                } else {
                    sink.thinking(&think_id, chunk);
                }
            }
        }
        "message" => {
            let role = s(v, "role");
            if role.is_empty() || role == "assistant" || role == "model" {
                let chunk = {
                    let c = s(v, "content");
                    if !c.is_empty() { c } else { s(v, "text") }
                };
                if v.get("delta").and_then(|x| x.as_bool()).unwrap_or(false) {
                    st.legacy_acc.push_str(chunk);
                    sink.delta(&text_id, "text", chunk);
                } else if !chunk.is_empty() {
                    st.legacy_acc = chunk.to_string();
                }
            }
        }
        "assistant" => {
            let msg = if v.get("message").map(|x| x.is_object()).unwrap_or(false) { &v["message"] } else { v };
            if let Some(arr) = msg.get("content").and_then(|x| x.as_array()) {
                for b in arr {
                    match s(b, "type") {
                        "text" => {
                            let t = s(b, "text");
                            if !t.is_empty() {
                                st.legacy_acc = t.to_string();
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
                            st.tool_calls += 1;
                            track_agy_edited_file(sink, name, &params);
                            sink.tool_start(&id, name, &tool_summary(&params), Some(&params), false);
                        }
                        _ => {}
                    }
                }
            }
        }
        "tool_use" | "tool_call" => {
            let raw_id = {
                let a = s(v, "tool_id");
                if !a.is_empty() {
                    a
                } else if !s(v, "tool_use_id").is_empty() {
                    s(v, "tool_use_id")
                } else {
                    s(v, "id")
                }
            };
            let id = format!("{}:{}", turn, raw_id);
            let name = {
                let a = s(v, "tool_name");
                if !a.is_empty() { a } else { s(v, "name") }
            };
            let params = v
                .get("parameters")
                .or_else(|| v.get("input"))
                .or_else(|| v.get("arguments"))
                .cloned()
                .unwrap_or(Value::Null);
            track_agy_edited_file(sink, name, &params);
            st.tool_calls += 1;
            sink.tool_start(&id, name, &tool_summary(&params), Some(&params), false);
        }
        "tool_result" => {
            let raw_id = {
                let a = s(v, "tool_id");
                if !a.is_empty() {
                    a
                } else if !s(v, "tool_use_id").is_empty() {
                    s(v, "tool_use_id")
                } else {
                    s(v, "id")
                }
            };
            let id = format!("{}:{}", turn, raw_id);
            let is_err = v.get("is_error").and_then(|x| x.as_bool()).unwrap_or(false)
                || s(v, "status").eq_ignore_ascii_case("error");
            let out_v = v.get("output").or_else(|| v.get("content")).unwrap_or(&Value::Null);
            sink.tool_end(&id, !is_err, &content_text(out_v));
        }
        "error" => {
            let msg = {
                let m = s(v, "message");
                if !m.is_empty() { m } else { s(v, "error") }
            };
            if !msg.is_empty() {
                sink.error(msg);
            }
        }
        "result" => {
            sink.out.saw_result = true;
            let is_err = v.get("is_error").and_then(|x| x.as_bool()).unwrap_or(false)
                || s(v, "status").eq_ignore_ascii_case("error");
            sink.out.ok = !is_err;
            let u = if v.get("usage").map(|x| x.is_object()).unwrap_or(false) {
                &v["usage"]
            } else {
                &v["stats"]
            };
            apply_agy_usage(sink, u);
            if let Some(c) = v.get("cost_usd").or_else(|| v.get("total_cost_usd")).and_then(|x| x.as_f64()) {
                sink.out.cost_usd = Some(c);
            }
            let final_body = {
                let r = s(v, "result");
                if !r.is_empty() {
                    r
                } else if !s(v, "text").is_empty() {
                    s(v, "text")
                } else {
                    s(v, "response")
                }
            };
            if is_err {
                sink.out.error = Some(if !final_body.is_empty() {
                    final_body.to_string()
                } else {
                    "Antigravity CLI ended with an error.".into()
                });
            } else if st.legacy_acc.is_empty() && !final_body.is_empty() {
                st.legacy_acc = final_body.to_string();
            }
        }
        _ => {}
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
    cmd.env("KEYSTONE_AGENT_TOKEN", &sink.eng.auth.agent_token);
    cmd.env("KEYSTONE_THREAD_ID", &thread.id);
    cmd.env("KEYSTONE_PROJECT_ID", &project.id);
    cmd.env("KEYSTONE_MODE", crate::approvals::normalize_mode(&thread.mode));
    cmd.env("KEYSTONE_SEAT", &seat.id);
    cmd.current_dir(&project.path);

    let turn = sink.turn;
    let mut st = AgyStreamState::default();
    let live = sink.live;
    sink.phase("Connecting to Antigravity CLI", &eff_model);
    let res = run_process(live, cmd, stdin_payload.as_deref(), |line| {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        handle_antigravity_event(&mut st, sink, &v);
    })?;

    // Flush any remaining open step buffers
    for (k, th) in st.step_think.drain() {
        if !th.is_empty() {
            sink.thinking(&format!("{}:think:{}", turn, k), &th);
        }
    }
    for (k, txt) in st.step_text.drain() {
        if !txt.is_empty() {
            st.emitted_any_text = true;
            sink.text(&format!("{}:msg:{}", turn, k), &txt);
        }
    }
    if !st.legacy_think.is_empty() {
        sink.thinking(&format!("{}:think", turn), &st.legacy_think);
    }
    if !st.legacy_acc.is_empty() {
        st.emitted_any_text = true;
        sink.text(&format!("{}:msg", turn), &st.legacy_acc);
    }
    if !sink.out.saw_result && res.exit_ok && st.emitted_any_text {
        sink.out.saw_result = true;
        sink.out.ok = true;
    }
    sink.out.requests = if st.api_requests > 0 {
        st.api_requests
    } else {
        st.num_turns.max(st.tool_calls + 1)
    };
    if sink.out.model.is_none() && !eff_model.is_empty() {
        sink.out.model = Some(eff_model);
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
        // Request Review: block unreviewed shell execution in headless Copilot mode.
        "review" => a.extend(["--deny-tool=shell".into(), "--allow-tool=keystone".into()]),
        "turbo" => a.push("--allow-all".into()),
        // Auto (formerly edit): edits and commands inside the project folder.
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
    let norm_cop_mode = crate::approvals::normalize_mode(&thread.mode);
    let workspace_trusted = crate::security::is_workspace_trusted(&sink.eng.store, Path::new(&project.path));
    if norm_cop_mode == "auto" && workspace_trusted {
        let pins = crate::security::list_mcp_pins(&sink.eng.store);
        for srv in crate::workstation::list_managed_mcp(&sink.eng.store) {
            let drifted = pins.get(srv.name.trim()).map(|p| p.drifted).unwrap_or(false);
            if srv.enabled && !srv.name.trim().is_empty() && !drifted {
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
        bundle.policy.in_app_browser || bundle.policy.computer_use || bundle.policy.web_search,
    ) {
        // Copilot CLI requires `@` prefix when passing a JSON file path to `--additional-mcp-config`.
        cmd.arg("--additional-mcp-config").arg(format!("@{}", mcp_cfg.display()));
    }
    cmd.env("KEYSTONE_API_URL", &api_url);
    cmd.env("KEYSTONE_AGENT_TOKEN", &sink.eng.auth.agent_token);
    cmd.env("KEYSTONE_THREAD_ID", &thread.id);
    cmd.env("KEYSTONE_PROJECT_ID", &project.id);
    cmd.env("KEYSTONE_MODE", norm_cop_mode);
    cmd.env("KEYSTONE_SEAT", &seat.id);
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
    // Keep `messages[0]` (system) 100% static across turns so Ollama / llama.cpp KV prefix caching stays warm!
    let mut sys_parts: Vec<String> = vec![];
    if !bundle.rules_prompt.is_empty() {
        sys_parts.push(bundle.rules_prompt.clone());
    }
    let mut recalled_memory_block = String::new();
    if sink.eng.setting_bool("memory.inject", true) {
        let base_budget = sink.eng.setting_i64("memory.budget", 600);
        let budget = if thread.turns > 0 { base_budget.max(1200) } else { base_budget };
        let (resolved_scope, _) = resolve_memory_scope_for_thread(sink.eng, thread, &sink.root);
        let scope = Some(resolved_scope.as_str());
        let proj_path = if thread.project_id.is_empty() { None } else { Some(sink.root.as_str()) };
        let extra_files = memory::parse_files(&thread.touched_files);
        let mut query = String::new();
        if !thread.title.trim().is_empty() {
            query.push_str(thread.title.trim());
            query.push('\n');
        }
        query.push_str(prompt);
        let recalled = memory::recall_smart(&sink.eng.store, &query, scope, proj_path, &extra_files, budget);
        if !recalled.block.trim().is_empty() {
            recalled_memory_block = recalled.block.trim().to_string();
        }
    }
    if !sys_parts.is_empty() {
        messages.push(json!({ "role": "system", "content": sys_parts.join("\n\n") }));
    }
    let prior = sink.eng.store.events_after(&thread.id, 0);
    let last_compact = prior.iter().rposition(|ev| ev.kind == "compact" && ev.seq < sink.turn);
    let start_idx = if let Some(ci) = last_compact {
        let bridge = prior[ci]
            .data
            .get("bridge")
            .or_else(|| prior[ci].data.get("summary"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim();
        if !bridge.is_empty() {
            messages.push(json!({
                "role": "user",
                "content": format!(
                    "<continuity-bridge note=\"Seamless in-place continuation of this thread. Treat the locked-in plan, user answers, and verified workspace artifacts below as ground truth. Do NOT re-ask already-answered requirements, do NOT rethink the agreed architecture, and do NOT propose rebuilding or switching tools for artifacts that already exist on disk.\">\n{}\n</continuity-bridge>",
                    bridge
                )
            }));
            messages.push(json!({ "role": "assistant", "content": "Understood — continuing seamlessly from the locked-in plan, user answers, and verified workspace state." }));
        }
        ci + 1
    } else {
        if !thread.seed.trim().is_empty() {
            messages.push(json!({
                "role": "user",
                "content": format!(
                    "<continuity-bridge note=\"Seamless continuation of this thread. Treat the locked-in plan, user answers, and verified workspace artifacts below as ground truth. Do NOT re-ask already-answered requirements or propose switching tools for artifacts already built on disk.\">\n{}\n</continuity-bridge>",
                    thread.seed.trim()
                )
            }));
            messages.push(json!({ "role": "assistant", "content": "Understood — continuing seamlessly from the established plan and verified workspace state." }));
        }
        0
    };
    for ev in &prior[start_idx..] {
        if ev.seq == sink.turn {
            continue;
        }
        match ev.kind.as_str() {
            "user" => messages.push(json!({ "role": "user", "content": s(&ev.data, "text") })),
            "text" => messages.push(json!({ "role": "assistant", "content": s(&ev.data, "text") })),
            _ => {}
        }
    }
    // The newest user event is this turn's prompt; attach volatile recalled memory here (never in system) + images.
    let newest_user_content = if recalled_memory_block.is_empty() {
        prompt.to_string()
    } else {
        format!("{}\n\n{}", recalled_memory_block, prompt)
    };
    if messages.last().map(|m| m["role"] != "user").unwrap_or(true) {
        messages.push(json!({ "role": "user", "content": newest_user_content.clone() }));
    }
    if let Some(last) = messages.last_mut() {
        if last["role"] == "user" {
            last["content"] = Value::String(newest_user_content);
            let mut imgs: Vec<Value> = vec![];
            for att in attachments {
                if s(att, "kind") == "image" {
                    let p = s(att, "path");
                    if let Ok(safe) = crate::security::resolve_allowed_attachment_path(&sink.eng.data_dir, Some(Path::new(&sink.root)), &p) {
                        if let Ok(bytes) = std::fs::read(&safe) {
                            imgs.push(Value::String(crate::files::encode_base64(&bytes)));
                        }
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

    let mut full_ollama_tools: Vec<Value> = vec![];
    if bundle.policy.web_search {
        full_ollama_tools.push(json!({
            "type": "function",
            "function": {
                "name": "web_search",
                "description": "Securely search the public web (blocks secret leaks, enforces domain policy, sanitizes snippets).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search query" },
                        "domains": { "type": "array", "items": { "type": "string" } },
                        "max_results": { "type": "integer" }
                    },
                    "required": ["query"]
                }
            }
        }));
        full_ollama_tools.push(json!({
            "type": "function",
            "function": {
                "name": "web_fetch",
                "description": "Securely fetch and read a public HTTPS web page as clean sanitized text (SSRF & prompt-injection hardened).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "Public https:// URL" },
                        "max_chars": { "type": "integer" }
                    },
                    "required": ["url"]
                }
            }
        }));
    }
    full_ollama_tools.push(json!({
        "type": "function",
        "function": {
            "name": "memory_search",
            "description": "Search saved project and global Keystone memory notes.",
            "parameters": {
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"]
            }
        }
    }));
    full_ollama_tools.push(json!({
        "type": "function",
        "function": {
            "name": "memory_save",
            "description": "Save a durable decision, spec, or gotcha to Keystone Memory (no secrets).",
            "parameters": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "kind": { "type": "string", "enum": ["invariant", "decision", "gotcha", "working", "note"] },
                    "tags": { "type": "string" }
                },
                "required": ["title", "body"]
            }
        }
    }));

    // Local LLM Tool Deferral: keep initial `tools` + `system` 100% byte-stable across turns and steps
    // (exposing only `tool_search` + `tool_call`) so llama.cpp KV prefix caching stays warm and small
    // local models don't suffer attention degradation.
    let defer_on = crate::openrouter::tools_defer_enabled(&sink.eng.store);
    let (active_ollama_tools, deferred_ollama_pool, deferred_note) = if defer_on && sink.persist && !full_ollama_tools.is_empty() {
        let active = vec![crate::openrouter::tool_search_schema(), crate::openrouter::tool_call_schema()];
        let mut names: Vec<&str> = full_ollama_tools
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(|x| x.as_str()))
            .collect();
        names.sort_unstable();
        let note = format!(
            "Deferred tools (call `tool_search(query)` to inspect schemas, then invoke via `tool_call(name, arguments)`): [{}].",
            names.join(", ")
        );
        (active, full_ollama_tools, note)
    } else {
        (full_ollama_tools, vec![], String::new())
    };
    if !deferred_note.is_empty() {
        if messages.first().map(|m| m["role"] == "system").unwrap_or(false) {
            let prev = messages[0]["content"].as_str().unwrap_or("").to_string();
            messages[0]["content"] = Value::String(format!("{}\n\n{}", prev, deferred_note));
        } else {
            messages.insert(0, json!({ "role": "system", "content": deferred_note }));
        }
    }

    let mut use_tools = sink.persist && !active_ollama_tools.is_empty();
    let mut requests = 0i64;
    let mut total_in = 0i64;
    let mut total_out = 0i64;
    let mut last_ctx = 0i64;
    let pid_opt = if thread.project_id.is_empty() { None } else { Some(thread.project_id.as_str()) };
    sink.live.set_steer_mode("live");

    for step in 0..16 {
        if sink.live.cancelled.load(Ordering::SeqCst) {
            break;
        }
        let mut payload = json!({ "model": model, "messages": messages, "stream": true });
        if use_tools {
            payload["tools"] = Value::Array(active_ollama_tools.clone());
        }
        let resp = match agent.post(&format!("{}/api/chat", base)).send_json(payload) {
            Ok(r) => r,
            Err(ureq::Error::Status(400, r)) if use_tools => {
                let err_txt = r.into_string().unwrap_or_default();
                if err_txt.to_ascii_lowercase().contains("tool") {
                    // Model does not support Ollama tool calling — transparently retry without tools.
                    use_tools = false;
                    agent
                        .post(&format!("{}/api/chat", base))
                        .send_json(json!({ "model": model, "messages": messages, "stream": true }))
                        .map_err(|e| format!("Couldn't reach Ollama at {}: {}", base, e))?
                } else {
                    return Err(format!("Ollama HTTP 400: {}", truncate(err_txt.trim(), 280)));
                }
            }
            Err(e) => return Err(format!("Couldn't reach Ollama at {}: {}", base, e)),
        };

        requests += 1;
        let id = format!("{}:msg:{}", sink.turn, step);
        let think_id = format!("{}:think:{}", sink.turn, step);
        let mut acc = String::new();
        let mut think_acc = String::new();
        let mut think_done = false;
        let mut tool_calls: Vec<Value> = vec![];
        sink.phase("Thinking", model);
        let reader = BufReader::new(resp.into_reader());
        for line in reader.lines() {
            if sink.live.cancelled.load(Ordering::SeqCst) || sink.live.has_steers() {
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
            if let Some(tcs) = v.pointer("/message/tool_calls").and_then(|x| x.as_array()) {
                for tc in tcs {
                    tool_calls.push(tc.clone());
                }
            }
            if v.get("done").and_then(|x| x.as_bool()).unwrap_or(false) {
                if !think_acc.is_empty() && !think_done {
                    sink.thinking(&think_id, &think_acc);
                    think_done = true;
                }
                let pi = n(&v, "prompt_eval_count");
                let eo = n(&v, "eval_count");
                total_in += pi;
                total_out += eo;
                last_ctx = pi + eo;
                sink.out.saw_result = true;
            }
        }
        if !think_acc.is_empty() && !think_done {
            sink.thinking(&think_id, &think_acc);
        }
        if !acc.trim().is_empty() {
            sink.text(&id, &acc);
        }
        if sink.live.cancelled.load(Ordering::SeqCst) {
            break;
        }
        if tool_calls.is_empty() {
            let steers = sink.live.take_steers();
            if !steers.is_empty() {
                if !acc.trim().is_empty() {
                    messages.push(json!({ "role": "assistant", "content": acc }));
                }
                for sm in steers {
                    if !sm.text.trim().is_empty() {
                        messages.push(json!({ "role": "user", "content": sm.text }));
                    }
                }
                sink.phase("Pivoting to steer", model);
                continue;
            }
            break;
        }

        messages.push(json!({
            "role": "assistant",
            "content": acc,
            "tool_calls": tool_calls,
        }));

        for (idx, tc) in tool_calls.iter().enumerate() {
            let raw_name = tc.pointer("/function/name").and_then(|x| x.as_str()).unwrap_or("");
            let args_raw = tc.pointer("/function/arguments").cloned().unwrap_or_else(|| json!({}));
            let raw_args = if let Some(s_args) = args_raw.as_str() {
                serde_json::from_str::<Value>(s_args).unwrap_or_else(|_| json!({}))
            } else {
                args_raw
            };
            let (tname_owned, args, bad_wrapper) = if raw_name == "tool_call" {
                let inner_name = raw_args.get("name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                let inner_args = match raw_args.get("arguments") {
                    Some(Value::String(s_in)) => serde_json::from_str::<Value>(s_in).unwrap_or_else(|_| json!({})),
                    Some(v) if v.is_object() => v.clone(),
                    _ => json!({}),
                };
                if inner_name.is_empty() || inner_name == "tool_call" || inner_name == "tool_search" {
                    (raw_name.to_string(), raw_args, Some("Invalid deferred tool name in `tool_call`.".to_string()))
                } else {
                    (inner_name, inner_args, None)
                }
            } else {
                (raw_name.to_string(), raw_args, None)
            };
            let tname = tname_owned.as_str();
            let tid = format!("{}:oll:{}:{}", sink.turn, step, idx);
            let sum = tool_summary(&args);
            sink.tool_start(&tid, tname, &sum, Some(&args), false);
            let mut cancelled_by_user = false;
            let (ok, output) = if let Some(err) = bad_wrapper {
                (false, err)
            } else if tname == "tool_search" {
                let q = args.get("query").and_then(|x| x.as_str()).unwrap_or("");
                let mr = args.get("max_results").and_then(|x| x.as_u64()).unwrap_or(6) as usize;
                let res = crate::openrouter::search_deferred_tools(&deferred_ollama_pool, q, mr);
                (true, serde_json::to_string_pretty(&res).unwrap_or_default())
            } else {
                let dec = crate::approvals::check_or_prompt(
                    sink.eng,
                    &thread.id,
                    &thread.project_id,
                    "ollama",
                    &thread.mode,
                    "tool",
                    tname,
                    "",
                    &sink.root,
                    "",
                    args.clone(),
                    false,
                    Some(&sink.live.cancelled),
                );
                if dec.action == "cancel" {
                    cancelled_by_user = true;
                }
                if !dec.is_allowed() {
                    (false, if !dec.reason.is_empty() { dec.reason } else { "Denied by user in Keystone.".into() })
                } else {
                    match tname {
                        "web_search" => {
                            let q = args.get("query").and_then(|x| x.as_str()).unwrap_or("");
                            let doms: Vec<String> = args
                                .get("domains")
                                .and_then(|x| x.as_array())
                                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                                .unwrap_or_default();
                            let max_r = args.get("max_results").and_then(|x| x.as_u64()).map(|n| n as usize);
                            match crate::web::search(sink.eng, pid_opt, "ollama", q, &doms, max_r, None) {
                                Ok(v) => (true, serde_json::to_string_pretty(&v).unwrap_or_default()),
                                Err(e) => (false, e),
                            }
                        }
                        "web_fetch" => {
                            let u = args.get("url").and_then(|x| x.as_str()).unwrap_or("");
                            let mc = args.get("max_chars").and_then(|x| x.as_u64()).map(|n| n as usize);
                            match crate::web::fetch(sink.eng, pid_opt, "ollama", u, mc) {
                                Ok(v) => (true, serde_json::to_string_pretty(&v).unwrap_or_default()),
                                Err(e) => (false, e),
                            }
                        }
                        "memory_search" => {
                            let q = args.get("query").and_then(|x| x.as_str()).unwrap_or("");
                            let hits = sink.eng.store.search_memories(&memory::fts_query(q), pid_opt, 6);
                            if hits.is_empty() {
                                (true, "No matching memory notes.".into())
                            } else {
                                let txt = hits
                                    .into_iter()
                                    .map(|m| format!("## #{} [{}] {}\n{}", m.id, m.kind, m.title, truncate(&m.body, 1200)))
                                    .collect::<Vec<_>>()
                                    .join("\n\n");
                                (true, txt)
                            }
                        }
                        "memory_save" => {
                            let title = args.get("title").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                            let body = args.get("body").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                            if title.is_empty() || body.is_empty() {
                                (false, "title and body are required".into())
                            } else if memory::looks_like_secret(&title) || memory::looks_like_secret(&body) {
                                (false, "Refused to save note containing secret/token material.".into())
                            } else {
                                let scope = pid_opt.unwrap_or("global").to_string();
                                let mut kind = args.get("kind").and_then(|x| x.as_str()).unwrap_or("decision").to_string();
                                if scope == "global" && kind == "invariant" {
                                    kind = "decision".into();
                                }
                                match memory::upsert_dedup(
                                    &sink.eng.store,
                                    &crate::store::MemoryInput {
                                        scope,
                                        kind,
                                        title,
                                        body,
                                        tags: args.get("tags").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                        pinned: false,
                                        files: String::new(),
                                        git_sha: String::new(),
                                        confidence: Some(1.0),
                                        expires_at: 0,
                                        source_thread: thread.id.clone(),
                                    },
                                ) {
                                    Ok((m, merged)) => (
                                        true,
                                        if merged {
                                            format!("Updated existing memory #{} ({}).", m.id, m.title)
                                        } else {
                                            format!("Saved {} memory #{} ({}).", m.kind, m.id, m.title)
                                        },
                                    ),
                                    Err(e) => (false, e),
                                }
                            }
                        }
                        other => (false, format!("Unsupported tool for Ollama: {}", other)),
                    }
                }
            };
            sink.tool_end(&tid, ok, &output);
            messages.push(json!({ "role": "tool", "content": output }));
            if cancelled_by_user {
                break;
            }
        }
        let post_steers = sink.live.take_steers();
        if !post_steers.is_empty() {
            for sm in post_steers {
                if !sm.text.trim().is_empty() {
                    messages.push(json!({ "role": "user", "content": sm.text }));
                }
            }
            sink.phase("Pivoting to steer", model);
        }
    }

    sink.out.usage = Usage { input: total_in, cache_read: 0, cache_write: 0, output: total_out };
    sink.out.ctx_tokens = last_ctx;
    sink.out.ok = true;
    sink.out.requests = requests.max(1);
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
// Zero-Amnesia Context Continuity Bridge & Ground-Truth Workspace Inventory
// ---------------------------------------------------------------------------------------------

fn is_ignored_inventory_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".next"
            | ".nuxt"
            | ".svelte-kit"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".cache"
            | ".idea"
            | ".vscode"
            | "coverage"
            | ".turbo"
            | ".parcel-cache"
            | "obj"
            | "out"
            | ".pytest_cache"
    )
}

fn push_unique_path(out: &mut Vec<String>, raw: &str) {
    let cleaned = raw.trim().trim_matches(|c| matches!(c, '`' | '"' | '\'' | ',' | ';'));
    if cleaned.len() < 2 || cleaned.len() > 260 || cleaned.starts_with("http://") || cleaned.starts_with("https://") {
        return;
    }
    if !out.iter().any(|x| x.eq_ignore_ascii_case(cleaned)) {
        out.push(cleaned.to_string());
    }
}

/// Extract existing absolute file/directory paths mentioned in free text (e.g., PowerShell tool summaries).
fn extract_existing_abs_paths(text: &str) -> Vec<String> {
    let mut found: Vec<String> = vec![];
    // Scan quoted substrings first (handles paths with spaces), then whitespace tokens.
    for quote in ['"', '\''] {
        let mut rest = text;
        while let Some(i) = rest.find(quote) {
            let after = &rest[i + 1..];
            let Some(j) = after.find(quote) else { break };
            let cand = after[..j].trim();
            if cand.len() >= 4 && cand.len() <= 240 && (cand.as_bytes().get(1) == Some(&b':') || cand.starts_with('/')) {
                let p = Path::new(cand);
                if p.exists() {
                    push_unique_path(&mut found, cand);
                }
            }
            rest = &after[j + 1..];
        }
    }
    for tok in text.split(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';')) {
        let cand = tok.trim_end_matches(|c| matches!(c, '.' | ':' | ')' | ']'));
        if cand.len() >= 4 && cand.len() <= 240 && (cand.as_bytes().get(1) == Some(&b':') || (cand.starts_with('/') && cand[1..].contains('/'))) {
            let p = Path::new(cand);
            if p.exists() {
                push_unique_path(&mut found, cand);
            }
        }
    }
    found
}

/// Extract file paths created, edited, or referenced by a persisted `tool` event.
fn extract_paths_from_tool_event(ev: &Event, edited_out: &mut Vec<String>, abs_hints: &mut Vec<String>) {
    let name = s(&ev.data, "name").to_ascii_lowercase();
    let summary = s(&ev.data, "summary");
    let is_write_tool = matches!(
        name.as_str(),
        "write"
            | "edit"
            | "multiedit"
            | "notebookedit"
            | "replace"
            | "write_file"
            | "edit_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "apply_patch"
            | "file_change"
            | "create_file"
    );

    if let Some(inp) = ev.data.get("input").filter(|v| v.is_object()) {
        for key in ["file_path", "path", "TargetFile", "Path", "notebook_path", "file", "cwd", "directory"] {
            if let Some(val) = inp.get(key).and_then(|x| x.as_str()).filter(|x| !x.trim().is_empty()) {
                if is_write_tool && key != "cwd" && key != "directory" {
                    push_unique_path(edited_out, val);
                }
                if Path::new(val).is_absolute() && Path::new(val).exists() {
                    push_unique_path(abs_hints, val);
                }
            }
        }
    }

    if is_write_tool && !summary.is_empty() {
        for part in summary.split(',') {
            let mut p = part.trim();
            for prefix in ["add ", "update ", "create ", "modify ", "write ", "edit ", "delete "] {
                if let Some(rest) = p.strip_prefix(prefix) {
                    p = rest.trim();
                    break;
                }
            }
            if !p.is_empty() {
                push_unique_path(edited_out, p);
            }
        }
    }

    for ap in extract_existing_abs_paths(summary) {
        push_unique_path(abs_hints, &ap);
    }
}

/// Walk up from an existing file/directory path to locate its project root (manifest or `.git`).
fn find_manifest_root(path: &Path) -> Option<PathBuf> {
    let start = if path.is_file() { path.parent()? } else { path };
    if !start.is_dir() {
        return None;
    }
    let home = home_dir();
    let mut cur = Some(start);
    for _ in 0..6 {
        let Some(dir) = cur else { break };
        if dir == home.as_path() || dir.parent().is_none() {
            break;
        }
        if dir.join("package.json").is_file()
            || dir.join("Cargo.toml").is_file()
            || dir.join("pyproject.toml").is_file()
            || dir.join("go.mod").is_file()
            || dir.join(".git").exists()
        {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

fn summarize_manifest_stack(root: &Path) -> Vec<String> {
    let mut lines: Vec<String> = vec![];

    // package.json (Node / Vite / Three.js / React / Vue / TS / etc.)
    let pkg_path = root.join("package.json");
    if let Ok(raw) = std::fs::read_to_string(&pkg_path) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            let pkg_name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
            let mut deps: Vec<String> = vec![];
            for section in ["dependencies", "devDependencies"] {
                if let Some(obj) = v.get(section).and_then(|x| x.as_object()) {
                    for k in obj.keys() {
                        if !deps.contains(k) {
                            deps.push(k.clone());
                        }
                    }
                }
            }
            deps.sort();
            let scripts: Vec<String> = v
                .get("scripts")
                .and_then(|x| x.as_object())
                .map(|o| {
                    let mut ks: Vec<String> = o.keys().cloned().collect();
                    ks.sort();
                    ks.into_iter().take(10).collect()
                })
                .unwrap_or_default();
            let mut desc = if pkg_name.is_empty() {
                "Node/JS (`package.json`)".to_string()
            } else {
                format!("Node/JS (`package.json`, name `{}`)", pkg_name)
            };
            if !deps.is_empty() {
                let shown: Vec<String> = deps.iter().take(28).cloned().collect();
                let extra = if deps.len() > 28 { format!(" (+{} more)", deps.len() - 28) } else { String::new() };
                desc.push_str(&format!(": packages [{}]{}", shown.join(", "), extra));
            }
            if !scripts.is_empty() {
                desc.push_str(&format!("; scripts [{}]", scripts.join(", ")));
            }
            lines.push(desc);
        }
    }

    // Cargo.toml (Rust)
    let cargo_path = root.join("Cargo.toml");
    if let Ok(raw) = std::fs::read_to_string(&cargo_path) {
        let mut crate_name = String::new();
        let mut deps: Vec<String> = vec![];
        let mut section = String::new();
        for line in raw.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            if t.starts_with('[') && t.ends_with(']') {
                section = t.trim_matches(|c| c == '[' || c == ']').trim().to_string();
                continue;
            }
            if let Some((k, val)) = t.split_once('=') {
                let key = k.trim();
                if section == "package" && key == "name" && crate_name.is_empty() {
                    crate_name = val.trim().trim_matches('"').to_string();
                } else if matches!(section.as_str(), "dependencies" | "workspace.dependencies")
                    && !key.is_empty()
                    && !deps.contains(&key.to_string())
                {
                    deps.push(key.to_string());
                }
            }
        }
        let mut desc = if crate_name.is_empty() {
            "Rust (`Cargo.toml`)".to_string()
        } else {
            format!("Rust (`Cargo.toml`, crate `{}`)", crate_name)
        };
        if !deps.is_empty() {
            let shown: Vec<String> = deps.iter().take(20).cloned().collect();
            desc.push_str(&format!(": crates [{}]", shown.join(", ")));
        }
        lines.push(desc);
    }

    // pyproject.toml / requirements.txt (Python)
    if root.join("pyproject.toml").is_file() {
        lines.push("Python (`pyproject.toml`)".to_string());
    } else if let Ok(raw) = std::fs::read_to_string(root.join("requirements.txt")) {
        let pkgs: Vec<String> = raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.split(&['=', '<', '>', '~', '[', ' '][..]).next().unwrap_or(l).trim().to_string())
            .filter(|s| !s.is_empty())
            .take(16)
            .collect();
        if !pkgs.is_empty() {
            lines.push(format!("Python (`requirements.txt`): packages [{}]", pkgs.join(", ")));
        }
    }

    // go.mod (Go)
    if let Ok(raw) = std::fs::read_to_string(root.join("go.mod")) {
        if let Some(m) = raw.lines().find_map(|l| l.trim().strip_prefix("module ").map(str::trim)) {
            lines.push(format!("Go (`go.mod`, module `{}`)", m));
        }
    }

    lines
}

fn collect_workspace_files(root: &Path, max_files: usize) -> (Vec<String>, usize) {
    let mut files: Vec<String> = vec![];
    let mut total = 0usize;
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> = std::collections::VecDeque::new();
    queue.push_back((root.to_path_buf(), 0));

    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for ent in entries {
            let name_os = ent.file_name();
            let name = name_os.to_string_lossy();
            if name.starts_with('.') && name != ".env.example" && name != ".gitignore" {
                continue;
            }
            let p = ent.path();
            let Ok(ft) = ent.file_type() else { continue };
            if ft.is_dir() {
                if depth < 3 && !is_ignored_inventory_dir(&name) {
                    queue.push_back((p, depth + 1));
                }
            } else if ft.is_file() {
                total += 1;
                if files.len() < max_files {
                    if let Ok(rel) = p.strip_prefix(root) {
                        files.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
            if total >= 400 {
                break;
            }
        }
        if total >= 400 {
            break;
        }
    }
    files.sort();
    (files, total)
}

fn git_short_status(root: &Path) -> Vec<String> {
    let mut cmd = command(Path::new("git"));
    cmd.args(["status", "--short", "--untracked-files=normal"]).current_dir(root);
    let Ok(out) = cmd.output() else { return vec![] };
    if !out.status.success() {
        return vec![];
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .take(18)
        .map(String::from)
        .collect()
}

fn infer_thread_roots_and_edits(store: &Store, thread: &Thread, project_path: &str) -> (Vec<PathBuf>, Vec<String>) {
    let mut edited_files: Vec<String> = memory::parse_files(&thread.touched_files);
    let mut abs_hints: Vec<String> = vec![];
    for f in &edited_files {
        if Path::new(f).is_absolute() && Path::new(f).exists() {
            push_unique_path(&mut abs_hints, f);
        }
    }
    for ev in store.events_after(&thread.id, 0) {
        if ev.kind == "tool" {
            extract_paths_from_tool_event(&ev, &mut edited_files, &mut abs_hints);
        } else if ev.kind == "text" {
            for ap in extract_existing_abs_paths(s(&ev.data, "text")) {
                push_unique_path(&mut abs_hints, &ap);
            }
        }
    }

    let mut roots: Vec<PathBuf> = vec![];
    let add_root = |roots: &mut Vec<PathBuf>, p: PathBuf| {
        if roots.len() >= 2 || !p.is_dir() {
            return;
        }
        let norm = p.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
        if !roots.iter().any(|r| r.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_ascii_lowercase() == norm) {
            roots.push(p);
        }
    };

    let primary = Path::new(project_path);
    if !thread.project_id.is_empty() && primary.is_dir() {
        add_root(&mut roots, primary.to_path_buf());
    } else if primary.is_dir() {
        // For "No workspace" scratch folders, only include scratch as a root if it actually has files.
        let (scratch_files, _) = collect_workspace_files(primary, 1);
        if !scratch_files.is_empty() {
            add_root(&mut roots, primary.to_path_buf());
        }
    }
    for hint in &abs_hints {
        if let Some(mr) = find_manifest_root(Path::new(hint)) {
            add_root(&mut roots, mr);
        }
    }

    (roots, edited_files)
}

/// Build a deterministic, ground-truth Markdown inventory of the real workspace stack, manifests
/// (`package.json`, `Cargo.toml`, etc.), existing files on disk, git state, and files created or
/// edited in this thread. Prevents agents from forgetting what has already been built after
/// compaction, seat switching, or workspace switching.
pub fn build_ground_truth_inventory(store: &Store, thread: &Thread, project_path: &str) -> String {
    let (roots, edited_files) = infer_thread_roots_and_edits(store, thread, project_path);
    let mut sections: Vec<String> = vec![];

    for root in &roots {
        let root_str = root.to_string_lossy().to_string();
        let mut lines: Vec<String> = vec![format!("- **Workspace directory**: `{}`", root_str)];
        if let Some((sha, branch)) = git::head_info(&root_str) {
            lines.push(format!("- **Git**: branch `{}` @ `{}`", branch, &sha[..sha.len().min(7)]));
        }
        let stack = summarize_manifest_stack(root);
        if !stack.is_empty() {
            lines.push(format!("- **Detected stack (verified on disk)**: {}", stack.join(" | ")));
        }
        let (files, total) = collect_workspace_files(root, 44);
        if !files.is_empty() {
            let suffix = if total > files.len() { format!(" (+{} more)", total - files.len()) } else { String::new() };
            lines.push(format!("- **Existing files on disk**: {}{}", files.join(", "), suffix));
        }
        let status = git_short_status(root);
        if !status.is_empty() {
            lines.push(format!("- **Uncommitted git changes**: {}", status.join("; ")));
        }
        sections.push(lines.join("\n"));
    }

    if !edited_files.is_empty() {
        let rel_edits: Vec<String> = edited_files
            .iter()
            .map(|f| strip_root(f, project_path).replace('\\', "/").trim_start_matches("./").to_string())
            .filter(|f| !f.is_empty())
            .take(30)
            .collect();
        if !rel_edits.is_empty() {
            sections.push(format!("- **Files created/edited in this thread**: {}", rel_edits.join(", ")));
        }
    }

    if sections.is_empty() {
        return String::new();
    }
    let body = format!(
        "## Verified Workspace & Artifact Inventory (Ground Truth)\n{}",
        sections.join("\n")
    );
    truncate(&body, 3800)
}

/// Merge consecutive `text` blocks per turn and skip internal handoff prompts.
fn collect_clean_turns(events: &[Event], before_seq: Option<i64>) -> Vec<(String, String)> {
    let mut turns: Vec<(String, String)> = vec![];
    for ev in events {
        if let Some(limit) = before_seq {
            if ev.seq >= limit {
                break;
            }
        }
        match ev.kind.as_str() {
            "user" => {
                if ev.data.get("handoff").and_then(|x| x.as_bool()).unwrap_or(false) {
                    continue;
                }
                let txt = s(&ev.data, "text").trim();
                if txt.is_empty() || txt == "Write a handoff brief for a fresh thread." {
                    continue;
                }
                turns.push(("User".to_string(), txt.to_string()));
            }
            "qa" => {
                if ev.data.get("skipped").and_then(|x| x.as_bool()).unwrap_or(false) {
                    continue;
                }
                if let Some(items) = ev.data.get("items").and_then(|x| x.as_array()) {
                    let mut qa_lines: Vec<String> = vec![];
                    for it in items {
                        let q = s(it, "question").trim();
                        let a = s(it, "answer").trim();
                        if !q.is_empty() && !a.is_empty() {
                            qa_lines.push(format!("Q: {} -> A: {}", q, a));
                        }
                    }
                    if !qa_lines.is_empty() {
                        turns.push(("User (Q&A)".to_string(), qa_lines.join("\n")));
                    }
                }
            }
            "text" => {
                let txt = s(&ev.data, "text").trim();
                if txt.is_empty() {
                    continue;
                }
                if let Some((role, prev)) = turns.last_mut() {
                    if role == "Assistant" {
                        prev.push_str("\n\n");
                        prev.push_str(txt);
                        continue;
                    }
                }
                turns.push(("Assistant".to_string(), txt.to_string()));
            }
            _ => {}
        }
    }
    turns
}

/// Verbatim anchor of the opening user goal + last 3 exchanges so compacted continuations never
/// lose original constraints or immediate momentum.
pub fn build_recent_anchor(store: &Store, thread_id: &str, before_seq: Option<i64>, max_chars: usize) -> String {
    let events = store.events_after(thread_id, 0);
    let turns = collect_clean_turns(&events, before_seq);
    if turns.is_empty() || max_chars < 400 {
        return String::new();
    }

    let mut out = String::new();
    // Preserve the opening user goal & initial plan if the conversation has moved past the first 3 exchanges.
    if turns.len() > 6 {
        let mut head = String::new();
        for (role, txt) in turns.iter().take(2) {
            head.push_str(&format!("**{}**: {}\n\n", role, truncate(txt, 850)));
        }
        if !head.trim().is_empty() {
            out.push_str("## Original Goal & Initial Plan (Verbatim Anchor)\n");
            out.push_str(head.trim());
            out.push_str("\n\n");
        }
    }

    let tail_slice = if turns.len() > 6 { &turns[turns.len() - 6..] } else { &turns[..] };
    let mut tail_parts: Vec<String> = vec![];
    let per_msg_cap = ((max_chars.saturating_sub(out.len())) / tail_slice.len().max(1)).clamp(420, 1200);
    for (role, txt) in tail_slice {
        tail_parts.push(format!("**{}**: {}", role, truncate(txt, per_msg_cap)));
    }
    if !tail_parts.is_empty() {
        out.push_str("## Recent Exchanges (Verbatim)\n");
        out.push_str(&tail_parts.join("\n\n"));
    }

    truncate(out.trim(), max_chars)
}

/// Build a lossless continuity seed for seat switches, workspace switches, or fresh CLI restarts.
/// Always preserves:
/// 1) Latest compaction summary OR opening goal/answers/plan (NEVER chopped off),
/// 2) Live ground-truth workspace & artifact inventory (real stack + files on disk),
/// 3) Recent conversation exchanges up to a generous budget (~14k chars).
pub fn build_continuity_seed(store: &Store, thread: &Thread, project_path: &str, reason: &str) -> String {
    let events = store.events_after(&thread.id, 0);
    let last_compact_idx = events.iter().rposition(|ev| ev.kind == "compact");
    let mut parts: Vec<String> = vec![format!("## Thread Continuity Bridge ({})", reason)];

    if let Some(ci) = last_compact_idx {
        let sum = events[ci].data.get("summary").and_then(|x| x.as_str()).unwrap_or("").trim();
        if !sum.is_empty() {
            parts.push(format!("### Prior Compacted Summary\n{}", sum));
        }
        let after_turns = collect_clean_turns(&events[ci + 1..], None);
        if !after_turns.is_empty() {
            let mut formatted: Vec<String> = vec![];
            let mut total = 0usize;
            for (role, txt) in after_turns.iter().rev() {
                let entry = format!("**{}**:\n{}", role, truncate(txt, 1600));
                if total + entry.len() > 9500 && !formatted.is_empty() {
                    break;
                }
                total += entry.len();
                formatted.push(entry);
            }
            formatted.reverse();
            parts.push(format!("### Turns Since Last Compaction\n{}", formatted.join("\n\n")));
        }
    } else {
        if !thread.parent_id.is_empty()
            && !thread.seed.trim().is_empty()
            && !thread.seed.contains("Verified Workspace & Artifact Inventory")
        {
            parts.push(format!("### Prior Handoff Brief\n{}", truncate(thread.seed.trim(), 3200)));
        }
        let turns = collect_clean_turns(&events, None);
        if !turns.is_empty() {
            let full_entries: Vec<String> = turns
                .iter()
                .map(|(role, txt)| format!("**{}**:\n{}", role, truncate(txt, 1800)))
                .collect();
            let full_len: usize = full_entries.iter().map(|s| s.len() + 2).sum();
            if full_len <= 12_500 {
                parts.push(format!("### Conversation History\n{}", full_entries.join("\n\n")));
            } else {
                // Keep BOTH opening 2 exchanges (goal, user answers, locked-in plan) AND recent tail!
                let head_count = 4.min(turns.len());
                let mut head_entries: Vec<String> = vec![];
                let mut head_len = 0usize;
                for (role, txt) in &turns[..head_count] {
                    let e = format!("**{}**:\n{}", role, truncate(txt, 1100));
                    if head_len + e.len() > 4000 && !head_entries.is_empty() {
                        break;
                    }
                    head_len += e.len();
                    head_entries.push(e);
                }

                let mut tail_entries: Vec<String> = vec![];
                let mut tail_len = 0usize;
                let mut tail_taken = 0usize;
                for (role, txt) in turns[head_count..].iter().rev() {
                    let e = format!("**{}**:\n{}", role, truncate(txt, 1500));
                    if tail_len + e.len() > 8500 && !tail_entries.is_empty() {
                        break;
                    }
                    tail_len += e.len();
                    tail_entries.push(e);
                    tail_taken += 1;
                }
                tail_entries.reverse();
                let omitted = turns.len().saturating_sub(head_count + tail_taken);
                let mut conv = head_entries.join("\n\n");
                if omitted > 0 {
                    conv.push_str(&format!("\n\n_[... {} middle messages condensed; verified files & stack are listed below ...]_ \n\n", omitted));
                } else {
                    conv.push_str("\n\n");
                }
                conv.push_str(&tail_entries.join("\n\n"));
                parts.push(format!("### Conversation History (Opening Plan + Recent Turns)\n{}", conv));
            }
        }
    }

    let inv = build_ground_truth_inventory(store, thread, project_path);
    if !inv.is_empty() {
        parts.push(inv);
    }

    if parts.len() <= 1 {
        return String::new();
    }
    parts.join("\n\n")
}

// ---------------------------------------------------------------------------------------------
// Sending a turn
// ---------------------------------------------------------------------------------------------

pub const COMPACT_PROMPT: &str = "Compact this conversation into a thorough, lossless continuation brief so we can reset the context window in-place and continue seamlessly WITHOUT forgetting the plan, user answers, or already-built code/tools. \
Do not use any tools. Do not address the user or add preamble. Aim for 600 to 1,000 words (preserve every concrete spec, dimension, file path, library, and user answer). Use this exact structure:\n\n\
## Goal & Locked-In Plan\nWhat we are building and the exact architecture / tech stack already locked in (e.g., Three.js, React, Rust, etc.). State explicitly what NOT to rethink or replace.\n\n\
## User Answers & Fixed Requirements (DO NOT RE-ASK)\nEvery concrete answer, dimension, hardware spec, preference, budget/free-vs-paid choice, or constraint the user ALREADY gave. Be exhaustive so the next turn NEVER re-asks answered questions.\n\n\
## Already Built & Verified Artifacts\nExact file paths, packages/libraries installed, working components/features, and verified commands/URLs. Ground this in the `<verified-workspace-state>` provided below.\n\n\
## Key Decisions & Rejected Approaches\nTechnical choices made and approaches/tools explicitly rejected or superseded (so the agent does not re-propose rejected tools).\n\n\
## Current State & Exact Next Step\nPrecisely what is finished, what is in progress, and the immediate next action to take.\n\n\
## Gotchas & Environment\nImportant environment quirks, failing commands, paths, or edge cases discovered.\n\n\
At the very end, extract 1 to 6 durable facts into Keystone Memory so future sessions and model switches automatically recall the locked-in stack, architecture, user specs, and gotchas (never secrets). Use `\"kind\":\"invariant\",\"pinned\":true` for locked-in tech stack choices and fixed project requirements, and list relevant file paths in `files`:\n\
<keystone-memories-json>\n\
[{\"kind\":\"invariant|decision|gotcha\",\"title\":\"Short title\",\"body\":\"1-3 concrete sentences with exact stack/specs/files\",\"files\":[\"relative/path.ts\"],\"tags\":\"space separated\",\"pinned\":true}]\n\
</keystone-memories-json>";

/// Known provider long-prompt surcharge cliffs: returns `(cliff_tokens, compact_target_tokens, reason)`.
///
/// Crossing these thresholds multiplies the cost of EVERY token in the request (2x to 5x), so
/// auto-compaction caps strictly below the cliff even when the user's global `budget.ctx` is higher.
pub fn model_surcharge_cliff(model: &str) -> Option<(i64, i64, &'static str)> {
    let m = model.to_ascii_lowercase();
    if m.is_empty() || m == "auto" || m == "default" {
        return None;
    }
    if m.contains("haiku-5-5") || m.contains("haiku-5.5") || m.contains("haiku 5.5") {
        return Some((100_000, 90_000, "Haiku 5.5 bills 5x on all tokens above 100k"));
    }
    if m.contains("gemini-3.1-pro") || m.contains("gemini-3-1-pro") || m.contains("gemini 3.1 pro") {
        return Some((200_000, 185_000, "Gemini 3.1 Pro doubles input pricing above 200k tokens"));
    }
    if m.contains("grok") {
        return Some((200_000, 185_000, "xAI Grok doubles all rates at 200k+ prompt tokens"));
    }
    if m.contains("gpt-5") || m.contains("gpt-6") || m.contains("codex") {
        return Some((272_000, 250_000, "OpenAI bills 2x input / 1.5x output above 272k tokens"));
    }
    None
}

/// Effective auto-compaction token threshold for a thread, honoring both the user's `budget.ctx`
/// setting, 75% of the model's context window, and any model-specific long-prompt surcharge cliff.
pub fn effective_compact_threshold(store: &Store, thread: &Thread) -> (i64, Option<&'static str>) {
    let window = if thread.ctx_window > 0 { thread.ctx_window } else { 200_000 };
    let soft_cfg = store.get_setting("budget.ctx").and_then(|s| s.parse::<i64>().ok()).unwrap_or(120_000);
    let mut soft = soft_cfg.min((window as f64 * 0.75).round() as i64).max(20_000);
    let active_model = if !thread.last_model.is_empty() {
        thread.last_model.as_str()
    } else {
        thread.model.as_str()
    };
    let mut cliff_reason = None;
    if let Some((_, cliff_target, reason)) = model_surcharge_cliff(active_model) {
        let cap = cliff_target.max(20_000);
        if cap < soft {
            soft = cap;
            cliff_reason = Some(reason);
        }
    }
    (soft, cliff_reason)
}

/// Returns true when automatic in-place compaction should run before the next turn.
pub fn should_auto_compact(store: &Store, thread: &Thread) -> bool {
    let enabled = store
        .get_setting("budget.auto_compact")
        .map(|v| !matches!(v.as_str(), "false" | "0" | "no"))
        .unwrap_or(true);
    if !enabled || thread.turns < 3 || thread.ctx_tokens <= 0 {
        return false;
    }
    let (soft, _) = effective_compact_threshold(store, thread);
    thread.ctx_tokens >= soft
}

fn last_thread_effort(store: &Store, thread: &Thread) -> String {
    let events = store.events_after(&thread.id, 0);
    for ev in events.iter().rev() {
        if ev.kind == "user" {
            let e = ev.data.get("effort").and_then(|x| x.as_str()).unwrap_or("").trim();
            if !e.is_empty() {
                return e.to_string();
            }
            break;
        }
    }
    thread.effort.clone()
}

/// Walk `parent_id` up to the root thread for unassigned thread lineages so forked branches
/// share the same isolated `thread:<root_id>` memory scope.
fn root_unassigned_thread_id(store: &Store, thread: &Thread) -> String {
    let mut cur = thread.clone();
    let mut hops = 0;
    while !cur.parent_id.is_empty() && hops < 8 {
        let Some(parent) = store.get_thread(&cur.parent_id) else { break };
        if !parent.project_id.is_empty() {
            break;
        }
        cur = parent;
        hops += 1;
    }
    cur.id
}

/// Resolve the best memory scope for a thread: its explicit project_id, or a matching registered
/// project inferred from edited/touched file roots (for `No workspace` threads), else an isolated
/// `thread:<root_thread_id>` scope (NEVER `"global"`, which is strictly reserved for cross-project rules).
pub(crate) fn resolve_memory_scope_for_thread(eng: &Engine, thread: &Thread, project_path: &str) -> (String, bool) {
    if !thread.project_id.is_empty() {
        return (thread.project_id.clone(), true);
    }
    let (roots, _) = infer_thread_roots_and_edits(&eng.store, thread, project_path);
    if !roots.is_empty() {
        let projects = eng.store.list_projects();
        for root in &roots {
            let norm_r = root.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
            for p in &projects {
                let norm_p = p.path.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
                if norm_r == norm_p || norm_r.starts_with(&format!("{}/", norm_p)) {
                    return (p.id.clone(), true);
                }
            }
        }
    }
    // Standalone thread without a registered project: isolate inside `thread:<root_id>` so its
    // decisions/specs stay pinned & recalled here without EVER leaking into global or other projects.
    let root_tid = root_unassigned_thread_id(&eng.store, thread);
    (memory::thread_scope(&root_tid), true)
}

/// Silently compact a thread's context in-place (like Claude Code / Codex `/compact`):
/// summarizes using the active cached session grounded in live workspace truth, promotes durable
/// memories quietly, resets `cli_session` and `ctx_tokens`, stores a lossless continuity bridge
/// (summary + ground-truth inventory + verbatim recent exchanges) in `seed` & `compact.bridge`,
/// and emits one sleek `compact` divider event.
fn compact_in_place_sync(
    eng: &Arc<Engine>,
    live: &Live,
    thread: &Thread,
    project: &Project,
    seat: &Seat,
    focus: &str,
    auto: bool,
) -> Result<(Thread, Value), String> {
    let started = Instant::now();
    let before_tokens = thread.ctx_tokens;
    let detail = if before_tokens > 0 {
        format!("{} context", crate::util::fmt_tokens(before_tokens))
    } else {
        "Summarizing thread".into()
    };
    live.set_phase(&eng.store, &thread.id, if auto { "Auto-compacting context" } else { "Compacting context" }, &detail);

    let model = if !thread.last_model.is_empty() {
        thread.last_model.clone()
    } else if thread.model != "auto" && !thread.model.is_empty() {
        thread.model.clone()
    } else {
        tiering::model_for(&eng.store, seat, "standard")
            .or_else(|| seat.models.first().map(|m| m.id.clone()))
            .unwrap_or_default()
    };
    // Use medium effort so compaction never lazily drops user specs or built artifacts.
    let effort = if seat.kind == "chat" { String::new() } else { "medium".to_string() };

    let inventory = build_ground_truth_inventory(&eng.store, thread, &project.path);
    let mut compact_prompt = String::new();
    // If a CLI seat has no cached cli_session (e.g. after switching seat/workspace), feed the full transcript
    // so compaction never summarizes an empty session.
    if !matches!(seat.id.as_str(), "openrouter" | "ollama") && thread.cli_session.is_empty() {
        let fallback_ctx = build_continuity_seed(&eng.store, thread, &project.path, "compacting context");
        if !fallback_ctx.is_empty() {
            compact_prompt.push_str("<thread-history>\n");
            compact_prompt.push_str(&fallback_ctx);
            compact_prompt.push_str("\n</thread-history>\n\n");
        }
    }
    compact_prompt.push_str(COMPACT_PROMPT);
    if !inventory.is_empty() {
        compact_prompt.push_str("\n\n<verified-workspace-state note=\"Ground truth scanned directly from disk right now. Make sure your summary accurately lists this tech stack and existing files.\">\n");
        compact_prompt.push_str(&inventory);
        compact_prompt.push_str("\n</verified-workspace-state>");
    }
    let focus_clean = focus.trim();
    if !focus_clean.is_empty() {
        compact_prompt.push_str(&format!("\n\nExtra focus requested by the user: {}", focus_clean));
    }

    // Run read-only with `persist: false` so zero fake user bubbles or raw JSON dumps appear in chat.
    let mut plan_thread = thread.clone();
    plan_thread.mode = "plan".into();
    let bundle = guardrails::materialize_runtime(&eng.data_dir, &eng.store, project, &seat.id, true);
    let mut sink = Sink {
        eng,
        live,
        thread_id: &thread.id,
        out: Outcome::default(),
        tools: HashMap::new(),
        root: project.path.clone(),
        turn: eng.store.max_seq(&thread.id) + 1,
        edited_files: vec![],
        touched_files: vec![],
        persist: false,
    };

    let proc = match seat.id.as_str() {
        "claude" => run_claude(&mut sink, seat, &plan_thread, project, &model, &effort, &compact_prompt, &bundle).map(Some),
        "codex" => run_codex(&mut sink, seat, &plan_thread, project, &model, &effort, &compact_prompt, &bundle, &[]).map(Some),
        "antigravity" => run_antigravity(&mut sink, seat, &plan_thread, project, &model, &effort, &compact_prompt, &bundle).map(Some),
        "gemini" => run_gemini(&mut sink, seat, &plan_thread, project, &model, &compact_prompt, &bundle).map(Some),
        "copilot" => run_copilot(&mut sink, seat, &plan_thread, project, &model, &effort, &compact_prompt, &bundle).map(Some),
        "openrouter" => run_openrouter(&mut sink, &plan_thread, project, &model, &effort, &compact_prompt, &bundle, &[]).map(|_| None),
        "ollama" => run_ollama(&mut sink, &plan_thread, &model, &compact_prompt, &bundle, &[]).map(|_| None),
        other => Err(format!("No adapter for seat '{}'", other)),
    };

    if live.cancelled.load(Ordering::SeqCst) {
        return Err("Stopped.".into());
    }
    if let Err(e) = proc {
        return Err(e);
    }
    let out = std::mem::take(&mut sink.out);
    if !out.ok || out.final_text.trim().is_empty() {
        return Err(out.error.unwrap_or_else(|| "Could not generate a compaction summary.".into()));
    }

    let mut head_sha_now = String::new();
    let mut branch_now = String::new();
    if !project.id.is_empty() {
        if let Some((sha, br)) = git::head_info(&project.path) {
            head_sha_now = sha;
            branch_now = br;
        }
    }

    let (mem_scope, allow_pin) = resolve_memory_scope_for_thread(eng, thread, &project.path);
    let (mut clean_summary, extracted) = memory::split_handoff_memories(&out.final_text, &mem_scope, &head_sha_now, &thread.id);
    let mut promoted: Vec<Value> = vec![];
    for mut item in extracted {
        if !allow_pin {
            // Avoid pinning unscoped global memories so they don't appear in unrelated workspaces;
            // they are still recalled automatically via FTS5 + file anchors.
            item.pinned = false;
            if item.kind == "invariant" {
                item.kind = "decision".into();
            }
        }
        if let Ok((mem, was_merged)) = memory::upsert_dedup(&eng.store, &item) {
            promoted.push(json!({ "id": mem.id, "title": mem.title, "kind": mem.kind, "merged": was_merged }));
        }
    }
    if !branch_now.is_empty() && !head_sha_now.is_empty() {
        clean_summary.push_str(&format!("\n\n_Snapshot at compaction: branch `{}` @ `{}`._", branch_now, head_sha_now));
    }

    // Build the full lossless continuity bridge (structured summary + verified disk inventory + verbatim recent anchor).
    let recent_anchor = build_recent_anchor(&eng.store, &thread.id, None, 4200);
    let mut full_bridge = clean_summary.trim().to_string();
    if !inventory.is_empty() {
        full_bridge.push_str("\n\n");
        full_bridge.push_str(&inventory);
    }
    if !recent_anchor.is_empty() {
        full_bridge.push_str("\n\n");
        full_bridge.push_str(&recent_anchor);
    }

    let after_tokens = est_tokens(full_bridge.len());
    let mut t = eng.store.get_thread(&thread.id).unwrap_or_else(|| thread.clone());
    t.cli_session.clear();
    t.seed = full_bridge.clone();
    t.ctx_tokens = after_tokens;
    t.requests += out.requests.max(1);
    t.tok_in += out.usage.input;
    t.tok_cache_read += out.usage.cache_read;
    t.tok_cache_write += out.usage.cache_write;
    t.tok_out += out.usage.output;
    t.cost_usd += out.cost_usd.unwrap_or(0.0);
    if !head_sha_now.is_empty() {
        t.last_git_sha = head_sha_now;
        t.last_git_branch = branch_now;
    }
    t.updated_at = now_ms();
    let _ = eng.store.save_thread(&t);
    eng.store.mark_thread_reflected(&t.id, now_ms());

    let ev_data = json!({
        "summary": clean_summary.trim(),
        "bridge": full_bridge,
        "before_tokens": before_tokens,
        "after_tokens": after_tokens,
        "auto": auto,
        "focus": focus_clean,
        "promoted_memories": promoted,
        "duration_ms": started.elapsed().as_millis() as i64,
        "model": out.model.unwrap_or(model),
    });
    live.emit(&eng.store, &thread.id, "compact", ev_data.clone(), true);
    Ok((t, ev_data))
}

/// Compact a thread's context in-place asynchronously (invoked by `/compact` or the Compact button).
pub fn compact(eng: &Arc<Engine>, thread_id: &str, focus: &str) -> Result<Value, String> {
    let thread = eng.store.get_thread(thread_id).ok_or("Thread not found")?;
    if thread.turns == 0 {
        return Err("Nothing to compact yet — send at least one message first.".into());
    }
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
    if !thread.worktree_path.is_empty() && Path::new(&thread.worktree_path).is_dir() {
        project.path = thread.worktree_path.clone();
    }
    let seat = eng.seat(&thread.seat).ok_or_else(|| format!("Unknown seat: {}", thread.seat))?;
    if !seat.installed || seat.kind == "tool" {
        return Err(format!("{} isn't available on this machine. {}", seat.name, seat.note));
    }

    let live = eng.hub.live(&eng.store, thread_id);
    if live.running.swap(true, Ordering::SeqCst) {
        return Err("This thread is still working. Wait for it to finish before compacting.".into());
    }
    live.cancelled.store(false, Ordering::SeqCst);
    eng.power.sync(eng);

    let eng2 = eng.clone();
    let tid = thread_id.to_string();
    let focus_owned = focus.trim().to_string();
    std::thread::spawn(move || {
        let live = eng2.hub.live(&eng2.store, &tid);
        let _guard = RunGuard(&live, &eng2);
        if let Err(err) = compact_in_place_sync(&eng2, &live, &thread, &project, &seat, &focus_owned, false) {
            if err != "Stopped." {
                live.emit(&eng2.store, &tid, "error", json!({ "text": format!("Compaction failed: {}", err) }), true);
            }
        }
    });

    Ok(json!({ "ok": true, "compacting": true }))
}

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
        self.0.steered_interrupt.store(false, Ordering::SeqCst);
        self.0.set_live_steer_hook(None);
        self.0.set_steer_mode("");
        lock(&self.0.steer_inbox).clear();
        *lock(&self.0.version) += 1;
        self.0.cv.notify_all();
        self.1.power.sync(self.1);
    }
}

/// Start a turn. Returns immediately; progress arrives as thread events.
pub fn send(eng: &Arc<Engine>, thread_id: &str, text: &str, handoff: bool) -> Result<Value, String> {
    send_with_attachments(eng, thread_id, text, handoff, vec![])
}

struct ResumeContext {
    orig_turn_seq: i64,
    continuation_prompt: String,
    attempts: i64,
    started_at: i64,
}

struct SteerContext {
    continuation_prompt: String,
}

/// Start a turn with optional user-attached images/files.
pub fn send_with_attachments(eng: &Arc<Engine>, thread_id: &str, text: &str, handoff: bool, attachments: Vec<Value>) -> Result<Value, String> {
    send_inner(eng, thread_id, text, handoff, attachments, None, None)
}

fn send_inner(
    eng: &Arc<Engine>,
    thread_id: &str,
    text: &str,
    handoff: bool,
    attachments: Vec<Value>,
    resume: Option<ResumeContext>,
    steer: Option<SteerContext>,
) -> Result<Value, String> {
    let is_resume = resume.is_some();
    let is_steer = steer.is_some();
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
    let slash_exp = if handoff || is_resume {
        None
    } else {
        let proj_opt = if project.id.is_empty() { None } else { Some(&project) };
        crate::slash::expand_for_send(&eng.data_dir, &eng.store, proj_opt, &user_text)
    };
    let live = eng.hub.live(&eng.store, thread_id);
    if live.running.swap(true, Ordering::SeqCst) {
        return Err("This thread is still working. Stop it or wait for it to finish.".into());
    }
    eng.predict.invalidate_thread(thread_id);
    live.cancelled.store(false, Ordering::SeqCst);
    live.steered_interrupt.store(false, Ordering::SeqCst);
    lock(&live.steer_inbox).clear();
    live.set_steer_mode(if matches!(seat.id.as_str(), "openrouter" | "ollama" | "codex") {
        "live"
    } else {
        "redirect"
    });
    eng.power.sync(eng);

    // On crash/restart recovery OR mid-turn redirect steering, start a fresh CLI session seeded
    // with our full continuity bridge so an interrupted CLI transcript with an unmatched tool_use
    // never causes a 400 error.
    let effective_prompt_text = if let Some(ref rc) = resume {
        if !matches!(seat.id.as_str(), "openrouter" | "ollama") {
            thread.cli_session.clear();
            if thread.turns > 0 {
                let bridge = build_continuity_seed(&eng.store, &thread, &project.path, "resuming interrupted turn");
                if !bridge.trim().is_empty() {
                    thread.seed = bridge;
                }
            }
        }
        rc.continuation_prompt.clone()
    } else if let Some(ref sc) = steer {
        if !matches!(seat.id.as_str(), "openrouter" | "ollama") {
            thread.cli_session.clear();
            if thread.turns > 0 {
                let bridge = build_continuity_seed(&eng.store, &thread, &project.path, "steering mid-turn");
                if !bridge.trim().is_empty() {
                    thread.seed = bridge;
                }
            }
        }
        sc.continuation_prompt.clone()
    } else {
        user_text.clone()
    };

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
        let prev_effort = last_thread_effort(&eng.store, &thread);
        let mut r = tiering::route_with_effort(&eng.store, &seat, &user_text, &thread.last_model, &prev_effort, thread.ctx_tokens);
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
    let will_auto_compact = !handoff && !is_resume && !is_steer && should_auto_compact(&eng.store, &thread);
    let is_http_seat = matches!(seat.id.as_str(), "openrouter" | "ollama");

    // Shared prompt assembler used for normal turns, manual /compact resumes, seat/workspace switches,
    // and auto-compaction so Keystone Memory + continuity bridge + workspace truth NEVER diverge.
    fn assemble_turn_prompt(
        eng: &Engine,
        t_cur: &Thread,
        project: &Project,
        seat: &Seat,
        bundle: &RuntimeBundle,
        user_text: &str,
        slash_exp: Option<&crate::slash::SlashExpansion>,
        attachments: &[Value],
        handoff: bool,
        recalled_out: &mut Vec<Value>,
        mem_tok_out: &mut i64,
    ) -> (String, bool) {
        let is_http = matches!(seat.id.as_str(), "openrouter" | "ollama");
        let first_turn = t_cur.turns == 0;
        let fresh_after_reset = !first_turn && !is_http && t_cur.cli_session.is_empty();
        let fresh_session = first_turn || fresh_after_reset;
        let mut consumed_mid_seed = false;
        let mut p = String::new();

        if fresh_session && !handoff {
            if !bundle.rules_prompt.is_empty() && !matches!(seat.id.as_str(), "claude" | "ollama" | "openrouter") {
                p.push_str(&bundle.rules_prompt);
                p.push_str("\n\n");
            }
            // Recall Keystone Memory on EVERY fresh session (turn 0, post-compact, post-seat-switch,
            // post-workspace-switch, and post-handoff/fork) — never skip memory after a reset!
            if !is_http && eng.setting_bool("memory.inject", true) {
                let base_budget = eng.setting_i64("memory.budget", 600);
                let budget = if fresh_after_reset { base_budget.max(1200) } else { base_budget };
                let (resolved_scope, _) = resolve_memory_scope_for_thread(eng, t_cur, &project.path);
                let scope = Some(resolved_scope.as_str());
                let proj_path = if t_cur.project_id.is_empty() { None } else { Some(project.path.as_str()) };
                let mut extra_files = memory::parse_files(&t_cur.touched_files);
                for a in attachments {
                    if let Some(name) = a.get("name").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        extra_files.push(name.to_string());
                    }
                }
                let mut recall_query = String::new();
                if !t_cur.title.trim().is_empty() {
                    recall_query.push_str(t_cur.title.trim());
                    recall_query.push('\n');
                }
                if !t_cur.seed.trim().is_empty() {
                    recall_query.push_str(&truncate(t_cur.seed.trim(), 1200));
                    recall_query.push('\n');
                }
                recall_query.push_str(user_text);

                let r = memory::recall_smart(&eng.store, &recall_query, scope, proj_path, &extra_files, budget);
                *mem_tok_out = r.tokens;
                for d in &r.details {
                    recalled_out.push(json!({
                        "id": d.memory.id,
                        "title": d.memory.title,
                        "kind": d.memory.kind,
                        "via": d.via,
                        "stale": matches!(d.freshness.state.as_str(), "stale" | "missing_files"),
                    }));
                }
                p.push_str(&r.block);
            }

            if !is_http {
                let bridge_body = if !t_cur.seed.trim().is_empty() {
                    if fresh_after_reset {
                        consumed_mid_seed = true;
                    }
                    t_cur.seed.trim().to_string()
                } else if fresh_after_reset {
                    // Safety net: if a CLI session ever dropped/cleared on a turns > 0 thread without a seed,
                    // automatically synthesize a lossless bridge so the agent NEVER launches blank!
                    build_continuity_seed(&eng.store, t_cur, &project.path, "resuming fresh session")
                } else {
                    String::new()
                };
                if !bridge_body.trim().is_empty() {
                    p.push_str(&format!(
                        "<continuity-bridge note=\"Seamless in-place continuation of this thread. Treat the locked-in plan, user answers, and verified workspace artifacts below as ground truth. Do NOT re-ask already-answered requirements, do NOT rethink the agreed architecture, and do NOT propose rebuilding or switching tools for artifacts that already exist on disk.\">\n{}\n</continuity-bridge>\n\n",
                        bridge_body.trim()
                    ));
                }
            }
        }
        if !attachments.is_empty() && !handoff {
            let mut lines = vec![];
            for att in attachments {
                let ap = s(att, "path");
                if !ap.is_empty() {
                    lines.push(format!("- {} ({})", ap, s(att, "mime")));
                }
            }
            if !lines.is_empty() {
                p.push_str("<attached-files note=\"Files attached by the user for this message. Inspect them if relevant.\">\n");
                p.push_str(&lines.join("\n"));
                p.push_str("\n</attached-files>\n\n");
            }
        }
        if let Some(exp) = slash_exp {
            p.push_str(&exp.prompt);
        } else {
            p.push_str(user_text);
        }
        (p, consumed_mid_seed)
    }

    let first_turn = thread.turns == 0;
    if first_turn && thread.title.is_empty() {
        let line = user_text
            .lines()
            .find(|l| !l.trim().is_empty())
            .or_else(|| attachments.first().and_then(|a| a.get("name").and_then(|x| x.as_str())))
            .unwrap_or("New thread")
            .trim();
        thread.title = if handoff { "Handoff".into() } else { line.chars().take(64).collect() };
    }

    let mut recalled: Vec<Value> = vec![];
    let mut memory_tokens = 0;
    let (initial_prompt, initial_consumed_mid_seed) = if will_auto_compact {
        (String::new(), false)
    } else {
        assemble_turn_prompt(
            eng,
            &thread,
            &project,
            &seat,
            &bundle,
            &effective_prompt_text,
            slash_exp.as_ref(),
            &attachments,
            handoff,
            &mut recalled,
            &mut memory_tokens,
        )
    };
    thread.updated_at = now_ms();
    let _ = eng.store.save_thread(&thread);
    if !project.id.is_empty() {
        eng.store.touch_project(&project.id);
    }

    let make_user_ev = |recalled_list: &[Value], mem_toks: i64| -> Value {
        let mut ev = json!({
            "text": if handoff { "Write a handoff brief for a fresh thread." } else { user_text.as_str() },
            "model": model,
            "effort": effort,
            "handoff": handoff,
        });
        if !attachments.is_empty() {
            ev["attachments"] = Value::Array(attachments.clone());
        }
        if !recalled_list.is_empty() {
            ev["memories"] = Value::Array(recalled_list.to_vec());
            ev["memory_tokens"] = json!(mem_toks);
        }
        if let Some(r) = &route {
            ev["route"] = json!({ "tier": r.tier, "model": r.model, "effort": r.effort, "reasons": r.reasons, "held": r.held, "note": r.note });
        }
        if let Some(ref exp) = slash_exp {
            ev["slash"] = json!(exp.badge);
        }
        if is_steer {
            ev["steered"] = json!(true);
            ev["steer_mode"] = json!("redirect");
        }
        ev
    };

    // Emit the user message immediately on normal turns; on crash/restart resume, DO NOT duplicate
    // the user bubble — emit a clean status notice under the existing interrupted turn instead.
    let pre_turn_seq = if let Some(ref rc) = resume {
        live.emit(
            &eng.store,
            thread_id,
            "status",
            json!({ "text": "Keystone restarted mid-turn — picking up right where it left off…" }),
            true,
        );
        live.set_phase(&eng.store, thread_id, "Resuming interrupted turn", &model);
        rc.orig_turn_seq
    } else if will_auto_compact {
        0
    } else {
        live.emit(&eng.store, thread_id, "user", make_user_ev(&recalled, memory_tokens), true)
    };
    let user_ev_base = if will_auto_compact { Some(make_user_ev(&[], 0)) } else { None };

    // Persist durable active-run checkpoint so a crash or app restart automatically resumes this turn!
    let queue_snapshot = serde_json::to_string(&*lock(&live.queue)).unwrap_or_else(|_| "[]".into());
    let att_snapshot = serde_json::to_string(&attachments).unwrap_or_else(|_| "[]".into());
    let (cp_attempts, cp_started) = match &resume {
        Some(rc) => (rc.attempts, rc.started_at),
        None => (0, now_ms()),
    };
    let _ = eng.store.upsert_active_run(&crate::store::ActiveRun {
        thread_id: thread_id.to_string(),
        turn_seq: pre_turn_seq,
        prompt: user_text.clone(),
        attachments: att_snapshot,
        handoff,
        queue_json: queue_snapshot,
        attempts: cp_attempts,
        started_at: cp_started,
        updated_at: now_ms(),
    });

    let eng2 = eng.clone();
    let tid = thread_id.to_string();
    let model_out = model.clone();
    let tier = route.as_ref().map(|r| r.tier.clone()).unwrap_or_else(|| tiering::tier_of_model(&seat, &model));
    std::thread::spawn(move || {
        let live = eng2.hub.live(&eng2.store, &tid);
        let _guard = RunGuard(&live, &eng2);

        // Transparent Claude/Codex-style auto-compaction right before running the turn when over threshold.
        let mut thread = thread;
        let (prompt, turn_seq, consumed_mid_seed) = if will_auto_compact {
            if let Ok((compacted, _)) = compact_in_place_sync(&eng2, &live, &thread, &project, &seat, "", true) {
                thread = compacted;
            }
            let mut post_recalled: Vec<Value> = vec![];
            let mut post_mem_tokens = 0i64;
            let (p, consumed_seed) = assemble_turn_prompt(
                &eng2,
                &thread,
                &project,
                &seat,
                &bundle,
                &user_text,
                slash_exp.as_ref(),
                &attachments,
                false,
                &mut post_recalled,
                &mut post_mem_tokens,
            );
            let mut uev = user_ev_base.unwrap_or_else(|| json!({ "text": user_text.as_str() }));
            if !post_recalled.is_empty() {
                uev["memories"] = Value::Array(post_recalled);
                uev["memory_tokens"] = json!(post_mem_tokens);
            }
            let seq = live.emit(&eng2.store, &tid, "user", uev, true);
            eng2.store.update_active_run_turn_seq(&tid, seq);
            (p, seq, consumed_seed)
        } else {
            (initial_prompt, pre_turn_seq, initial_consumed_mid_seed)
        };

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
        let steered_redirect = live.steered_interrupt.swap(false, Ordering::SeqCst);
        let cancelled = live.cancelled.load(Ordering::SeqCst) && !steered_redirect;
        // Post-turn auto-format for seats without native PostToolUse hooks (only in trusted workspaces!).
        if !cancelled
            && !steered_redirect
            && bundle.policy.auto_format
            && seat.id != "claude"
            && !sink.edited_files.is_empty()
            && crate::security::is_workspace_trusted(&eng2.store, Path::new(&project.path))
        {
            let formatted = guardrails::format_edited_files(Path::new(&project.path), &sink.edited_files);
            if formatted > 0 {
                sink.status(&format!("Auto-formatted {} {}", formatted, if formatted == 1 { "file" } else { "files" }));
            }
        }
        let mut out = std::mem::take(&mut sink.out);
        if steered_redirect {
            out.ok = true;
            out.error = None;
        } else {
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
        // Only clear a mid-thread continuity seed AFTER the turn actually succeeds!
        // If a turn fails or is cancelled, the seed stays intact for retry so context is never lost.
        if consumed_mid_seed && out.ok && !is_http_seat {
            t.seed.clear();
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
            "seat": t.seat,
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
        if steered_redirect {
            end["steered"] = json!(true);
        }
        live.emit(&eng2.store, &tid, "turn_end", end, true);
        let hook_root = if project.id.is_empty() { None } else { Some(Path::new(project.path.as_str())) };
        guardrails::run_after_turn_hooks(&eng2.data_dir, hook_root, &tid, out.ok, &sink.edited_files);

        if handoff && out.ok && !out.final_text.trim().is_empty() {
            let title = format!("{} (continued)", t.title.trim_end_matches(" (continued)"));
            let (mem_scope, _) = resolve_memory_scope_for_thread(&eng2, &t, &project.path);
            let (mut clean_brief, extracted) = memory::split_handoff_memories(&out.final_text, &mem_scope, &head_sha_now, &t.id);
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

        // Clear active-run checkpoint before releasing lock (if a steer or queued follow-up starts
        // right below, `send_inner` immediately writes a fresh checkpoint for that next turn).
        eng2.store.clear_active_run(&tid);

        let pending_steer = if steered_redirect {
            lock(&live.steer_redirect).take()
        } else {
            None
        };

        // Release `running` lock before dispatching any steer redirect or queued follow-up message.
        drop(_guard);
        if let Some(sm) = pending_steer {
            let continuation_prompt =
                build_steer_continuation_prompt(&eng2.store, &t, &project.path, turn_seq, &sm.text);
            let _ = send_inner(
                &eng2,
                &tid,
                &sm.text,
                false,
                sm.attachments,
                None,
                Some(SteerContext { continuation_prompt }),
            );
        } else if !cancelled {
            let next_msg = {
                let mut q = lock(&live.queue);
                if q.is_empty() { None } else { Some(q.remove(0)) }
            };
            if let Some(qm) = next_msg {
                let remaining = lock(&live.queue).clone();
                live.emit(&eng2.store, &tid, "queue", json!({ "items": remaining }), false);
                let _ = send_with_attachments(&eng2, &tid, &qm.text, false, qm.attachments);
            } else if out.ok && !handoff {
                crate::predict::spawn_for_turn_end(eng2.clone(), tid.clone());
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
    if let Ok(qj) = serde_json::to_string(&items) {
        eng.store.update_active_run_queue(thread_id, &qj);
    }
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
    if let Ok(qj) = serde_json::to_string(&items) {
        eng.store.update_active_run_queue(thread_id, &qj);
    }
    live.emit(&eng.store, thread_id, "queue", json!({ "items": items }), false);
    items
}

/// Steer an actively running turn immediately.
///
/// - On **Codex app-server**, invokes native `turn/steer` JSON-RPC in place (zero interrupt, warm cache).
/// - On **OpenRouter / Ollama**, injects directly into the active Rust tool/stream loop (`steer_inbox`).
/// - On one-shot CLI seats (**Claude Code, Antigravity, Gemini CLI, Copilot CLI**), gracefully interrupts
///   the active subprocess without emitting an error and immediately launches a continuation turn with
///   `<mid-turn-steer>` progress context while keeping remaining queued messages intact.
/// - If `queue_id` is supplied, atomically pops that queued item and steers with its text/attachments.
/// - If the thread is no longer running (e.g. finished milliseconds earlier), sends the message normally.
pub fn steer(
    eng: &Arc<Engine>,
    thread_id: &str,
    text: &str,
    attachments: Vec<Value>,
    queue_id: Option<&str>,
) -> Result<Value, String> {
    if eng.store.get_thread(thread_id).is_none() {
        return Err("Thread not found".into());
    }
    let live = eng.hub.live(&eng.store, thread_id);

    // Optionally promote a queued follow-up directly into an immediate steer.
    let mut clean = text.trim().to_string();
    let mut eff_atts = attachments;
    let mut remaining_queue = lock(&live.queue).clone();
    if let Some(qid) = queue_id.map(str::trim).filter(|s| !s.is_empty()) {
        let popped = {
            let mut q = lock(&live.queue);
            if let Some(pos) = q.iter().position(|x| x.id == qid) {
                let item = q.remove(pos);
                remaining_queue = q.clone();
                Some(item)
            } else {
                remaining_queue = q.clone();
                None
            }
        };
        if let Some(item) = popped {
            if clean.is_empty() {
                clean = item.text;
            }
            if eff_atts.is_empty() {
                eff_atts = item.attachments;
            }
            if let Ok(qj) = serde_json::to_string(&remaining_queue) {
                eng.store.update_active_run_queue(thread_id, &qj);
            }
            live.emit(&eng.store, thread_id, "queue", json!({ "items": remaining_queue }), false);
        }
    }

    if clean.is_empty() && eff_atts.is_empty() {
        return Err("Write a steering message first.".into());
    }

    // If the turn already finished, send normally right away.
    if !live.running.load(Ordering::SeqCst) {
        let mut res = send_with_attachments(eng, thread_id, &clean, false, eff_atts)?;
        if let Some(obj) = res.as_object_mut() {
            obj.insert("steered".into(), json!(false));
            obj.insert("mode".into(), json!("sent"));
            obj.insert("items".into(), json!(remaining_queue));
        }
        return Ok(res);
    }

    let msg = QueuedMessage {
        id: crate::util::new_id("st"),
        text: clean.clone(),
        attachments: eff_atts.clone(),
    };

    // 1. Live RPC hook (Codex app-server native `turn/steer`)
    let hook_res = {
        let guard = lock(&live.live_steer_hook);
        guard.as_ref().map(|hook| hook(&msg))
    };
    if let Some(Ok(())) = hook_res {
        let mut uev = json!({
            "text": msg.text,
            "steered": true,
            "steer_mode": "live",
        });
        if !msg.attachments.is_empty() {
            uev["attachments"] = Value::Array(msg.attachments.clone());
        }
        live.emit(&eng.store, thread_id, "user", uev, true);
        live.set_phase(&eng.store, thread_id, "Steered live", "");
        return Ok(json!({ "steered": true, "mode": "live", "items": remaining_queue }));
    }

    // 2. Native Rust tool/stream loop injection (OpenRouter & Ollama)
    let is_loop_live = hook_res.is_none() && lock(&live.steer_mode).as_str() == "live";
    if is_loop_live {
        lock(&live.steer_inbox).push(msg.clone());
        let mut uev = json!({
            "text": msg.text,
            "steered": true,
            "steer_mode": "live",
        });
        if !msg.attachments.is_empty() {
            uev["attachments"] = Value::Array(msg.attachments.clone());
        }
        live.emit(&eng.store, thread_id, "user", uev, true);
        live.set_phase(&eng.store, thread_id, "Steering turn", "");
        return Ok(json!({ "steered": true, "mode": "live", "items": remaining_queue }));
    }

    // 3. Graceful interrupt + immediate continuation redirect (Claude, Antigravity, Gemini, Copilot, Codex fallback)
    {
        let mut slot = lock(&live.steer_redirect);
        if let Some(prev) = slot.as_mut() {
            if !msg.text.is_empty() {
                if !prev.text.is_empty() {
                    prev.text.push_str("\n\n");
                }
                prev.text.push_str(&msg.text);
            }
            prev.attachments.extend(msg.attachments.clone());
        } else {
            *slot = Some(msg);
        }
    }
    live.steered_interrupt.store(true, Ordering::SeqCst);
    live.cancelled.store(true, Ordering::SeqCst);
    live.set_phase(&eng.store, thread_id, "Redirecting turn", "");
    eng.approvals.cancel_for_thread(eng, thread_id);
    if let Some(pid) = *lock(&live.pid) {
        kill_tree(pid);
    }
    Ok(json!({ "steered": true, "mode": "redirect", "items": remaining_queue }))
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
    let proj_path = if !orig.worktree_path.is_empty() {
        orig.worktree_path.clone()
    } else if !orig.project_id.is_empty() {
        eng.store.get_project(&orig.project_id).map(|p| p.path).unwrap_or_default()
    } else {
        eng.data_dir.join("scratch").to_string_lossy().to_string()
    };
    let inv = build_ground_truth_inventory(&eng.store, &orig, &proj_path);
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
        if !inv.is_empty() {
            s_out.push_str("\n\n");
            s_out.push_str(&inv);
        }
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
    // Intentional user stop: clear active-run checkpoint and any pending steer so this thread
    // stops cleanly without auto-resuming or pivoting.
    eng.store.clear_active_run(thread_id);
    let live = eng.hub.live(&eng.store, thread_id);
    live.steered_interrupt.store(false, Ordering::SeqCst);
    *lock(&live.steer_redirect) = None;
    lock(&live.steer_inbox).clear();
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

/// Build a focused `<mid-turn-steer>` continuation prompt summarizing tools/partial output from
/// `orig_turn_seq` right before a redirect steer, so CLI seats pivot immediately without repeating work.
pub fn build_steer_continuation_prompt(
    store: &Store,
    thread: &Thread,
    project_path: &str,
    orig_turn_seq: i64,
    steer_text: &str,
) -> String {
    let post_events = store.events_after(&thread.id, orig_turn_seq);
    let mut tool_order: Vec<String> = vec![];
    let mut tool_info: HashMap<String, (String, String, String)> = HashMap::new();
    let mut partial_text = String::new();

    for ev in &post_events {
        match ev.kind.as_str() {
            "tool" => {
                let id = s(&ev.data, "id").to_string();
                let name = s(&ev.data, "name");
                let summary = s(&ev.data, "summary");
                let status = s(&ev.data, "status");
                let key = if id.is_empty() { format!("seq-{}", ev.seq) } else { id };
                if !tool_info.contains_key(&key) {
                    tool_order.push(key.clone());
                }
                let entry = tool_info.entry(key).or_insert_with(|| (String::new(), String::new(), String::new()));
                if !name.is_empty() {
                    entry.0 = name.to_string();
                }
                if !summary.is_empty() {
                    entry.1 = summary.to_string();
                }
                if !status.is_empty() {
                    entry.2 = status.to_string();
                }
            }
            "text" => {
                let txt = s(&ev.data, "text").trim();
                if !txt.is_empty() {
                    if !partial_text.is_empty() {
                        partial_text.push_str("\n\n");
                    }
                    partial_text.push_str(txt);
                }
            }
            _ => {}
        }
    }

    let mut out = String::from(
        "<mid-turn-steer>\n\
         The user steered you mid-turn while you were working. Pivot immediately to their new instruction below:\n\
         - Treat any completed edits or commands listed below as already done — do NOT repeat them.\n\
         - If an in-flight tool was interrupted when the user steered, inspect disk state only if relevant to the new direction.\n\n",
    );
    if !tool_order.is_empty() {
        out.push_str("Progress already executed before this steer:\n");
        for key in tool_order.iter().rev().take(12).rev() {
            if let Some((name, summary, status)) = tool_info.get(key) {
                let lbl = if name.is_empty() { "tool" } else { name.as_str() };
                let st = if status == "ok" || status == "error" { status.as_str() } else { "interrupted by steer" };
                if summary.is_empty() {
                    out.push_str(&format!("- {} ({})\n", lbl, st));
                } else {
                    out.push_str(&format!("- {}: {} ({})\n", lbl, truncate(summary, 140), st));
                }
            }
        }
        out.push('\n');
    }
    if !partial_text.trim().is_empty() {
        out.push_str("Partial assistant output already shown before the steer:\n");
        out.push_str(truncate(partial_text.trim(), 900).trim());
        out.push_str("\n\n");
    }
    let inv = build_ground_truth_inventory(store, thread, project_path);
    if !inv.is_empty() {
        out.push_str("Current workspace snapshot:\n");
        out.push_str(&truncate(&inv, 1000));
        out.push_str("\n\n");
    }
    out.push_str("User's steering instruction:\n");
    out.push_str(steer_text.trim());
    out.push_str("\n</mid-turn-steer>");
    out
}

/// Build a concise continuation prompt summarizing what already executed before an app restart/crash
/// cut off `orig_turn_seq`, so the resumed turn picks up seamlessly without repeating completed work.
pub fn build_interrupted_recovery_prompt(
    store: &Store,
    thread: &Thread,
    project_path: &str,
    orig_turn_seq: i64,
    orig_prompt: &str,
) -> String {
    let post_events = store.events_after(&thread.id, orig_turn_seq);
    // Track each tool's final status during the interrupted turn.
    let mut tool_order: Vec<String> = vec![];
    let mut tool_info: HashMap<String, (String, String, String)> = HashMap::new(); // id -> (name, summary, status)
    let mut partial_text = String::new();

    for ev in &post_events {
        match ev.kind.as_str() {
            "tool" => {
                let id = s(&ev.data, "id");
                let key = if id.is_empty() { format!("seq:{}", ev.seq) } else { id.to_string() };
                let name = s(&ev.data, "name");
                let summary = s(&ev.data, "summary");
                let status = s(&ev.data, "status");
                if !tool_info.contains_key(&key) {
                    tool_order.push(key.clone());
                }
                let entry = tool_info
                    .entry(key)
                    .or_insert_with(|| (String::new(), String::new(), "in_progress".into()));
                if !name.is_empty() {
                    entry.0 = name.to_string();
                }
                if !summary.is_empty() {
                    entry.1 = summary.to_string();
                }
                if !status.is_empty() {
                    entry.2 = status.to_string();
                }
            }
            "text" => {
                let txt = s(&ev.data, "text").trim();
                if !txt.is_empty() {
                    if !partial_text.is_empty() {
                        partial_text.push_str("\n\n");
                    }
                    partial_text.push_str(txt);
                }
            }
            _ => {}
        }
    }

    let mut out = String::from(
        "<interrupted-turn-recovery>\n\
         Keystone restarted or recovered while you were mid-turn on the user's request below.\n\
         Pick up seamlessly right where you left off:\n\
         - Do NOT repeat completed edits, commands, or explanations already shown to the user.\n\
         - If a tool call was interrupted mid-flight, quickly inspect disk state if needed before continuing.\n\
         - Finish the remaining work and deliver the complete response.\n\n",
    );
    out.push_str(&format!("Original user request:\n{}\n", truncate(orig_prompt.trim(), 3200)));

    if !tool_order.is_empty() {
        out.push_str("\nTools executed before interruption:\n");
        for key in tool_order.iter().rev().take(18).rev() {
            if let Some((name, summary, status)) = tool_info.get(key) {
                let lbl = if name.is_empty() { "tool" } else { name.as_str() };
                let st = if status == "ok" || status == "error" { status.as_str() } else { "interrupted mid-flight" };
                if summary.is_empty() {
                    out.push_str(&format!("- {} ({})\n", lbl, st));
                } else {
                    out.push_str(&format!("- {}: {} ({})\n", lbl, truncate(summary, 140), st));
                }
            }
        }
    }

    if !partial_text.trim().is_empty() {
        out.push_str("\nPartial assistant response already shown to the user (continue from here without repeating it):\n");
        let tail = if partial_text.len() > 1400 {
            let mut idx = partial_text.len() - 1400;
            while idx < partial_text.len() && !partial_text.is_char_boundary(idx) {
                idx += 1;
            }
            format!("…{}", &partial_text[idx..])
        } else {
            partial_text
        };
        out.push_str(tail.trim());
        out.push('\n');
    }

    let inv = build_ground_truth_inventory(store, thread, project_path);
    if !inv.is_empty() {
        out.push_str("\nCurrent verified workspace files on disk:\n");
        out.push_str(&truncate(&inv, 1400));
        out.push('\n');
    }
    out.push_str("</interrupted-turn-recovery>");
    out
}

/// Detect any recent thread whose persisted event log has a `user` turn without a closing `turn_end`
/// (catches turns interrupted prior to `active_runs` checkpointing or during an abrupt power loss).
pub fn detect_uncheckpointed_interrupted_runs(store: &Store, max_age_ms: i64) -> Vec<crate::store::ActiveRun> {
    let now = now_ms();
    let existing: std::collections::HashSet<String> = store.list_active_runs().into_iter().map(|r| r.thread_id).collect();
    let mut found: Vec<crate::store::ActiveRun> = vec![];
    for t in store.list_all_threads() {
        if existing.contains(&t.id) || t.updated_at <= 0 || now - t.updated_at > max_age_ms {
            continue;
        }
        let evs = store.events_after(&t.id, 0);
        let mut last_user: Option<&Event> = None;
        let mut last_end_seq = 0i64;
        let mut stopped_after = false;
        for ev in &evs {
            match ev.kind.as_str() {
                "user" => {
                    last_user = Some(ev);
                    stopped_after = false;
                }
                "turn_end" => {
                    last_end_seq = ev.seq;
                }
                "error" => {
                    if s(&ev.data, "text").eq_ignore_ascii_case("Stopped.") {
                        stopped_after = true;
                    }
                }
                _ => {}
            }
        }
        if let Some(u) = last_user {
            if u.seq > last_end_seq && !stopped_after {
                let prompt = s(&u.data, "text").trim().to_string();
                let handoff = u.data.get("handoff").and_then(|x| x.as_bool()).unwrap_or(false);
                let attachments = u
                    .data
                    .get("attachments")
                    .and_then(|x| serde_json::to_string(x).ok())
                    .unwrap_or_else(|| "[]".into());
                if !prompt.is_empty() {
                    found.push(crate::store::ActiveRun {
                        thread_id: t.id,
                        turn_seq: u.seq,
                        prompt,
                        attachments,
                        handoff,
                        queue_json: "[]".into(),
                        attempts: 0,
                        started_at: u.ts,
                        updated_at: t.updated_at,
                    });
                }
            }
        }
    }
    found
}

/// Automatically recover and resume any turns that were cut off by an app restart or crash.
/// Runs once in the background right after the local server binds.
pub fn recover_interrupted_runs(eng: Arc<Engine>) {
    std::thread::spawn(move || {
        // Give the desktop UI and seat detection ~1.8s to finish booting before spawning agent processes.
        std::thread::sleep(Duration::from_millis(1800));

        let mut runs = eng.store.list_active_runs();
        runs.extend(detect_uncheckpointed_interrupted_runs(&eng.store, 30 * 60 * 1000));
        if runs.is_empty() {
            return;
        }

        let auto_resume = eng.setting_bool("runner.auto_resume", true);
        let now = now_ms();
        let max_resume_age_ms = 6 * 3_600_000i64; // 6 hours

        for run in runs {
            let Some(thread) = eng.store.get_thread(&run.thread_id) else {
                eng.store.clear_active_run(&run.thread_id);
                continue;
            };
            if eng.hub.is_running(&run.thread_id) {
                continue;
            }
            let live = eng.hub.live(&eng.store, &run.thread_id);

            let close_gracefully = |msg: &str, is_err: bool| {
                if is_err {
                    live.emit(&eng.store, &run.thread_id, "error", json!({ "text": msg }), true);
                } else {
                    live.emit(&eng.store, &run.thread_id, "status", json!({ "text": msg }), true);
                }
                live.emit(
                    &eng.store,
                    &run.thread_id,
                    "turn_end",
                    json!({ "ok": false, "interrupted": true }),
                    true,
                );
                eng.store.clear_active_run(&run.thread_id);
            };

            if !auto_resume {
                close_gracefully(
                    "Previous run was cut off when Keystone restarted. Send 'continue' to pick up where it left off (enable Auto-resume in Settings to resume automatically).",
                    false,
                );
                continue;
            }
            if run.started_at > 0 && now - run.started_at > max_resume_age_ms {
                close_gracefully(
                    "Previous run was interrupted over 6 hours ago. Send 'continue' if you still want to pick up where it left off.",
                    false,
                );
                continue;
            }
            if run.attempts >= 2 {
                close_gracefully(
                    "This turn was interrupted twice in a row before completing. Auto-resume paused to prevent a restart loop — send 'continue' to retry.",
                    true,
                );
                continue;
            }

            // Restore any queued follow-up messages that were waiting behind the interrupted turn!
            if let Ok(q_items) = serde_json::from_str::<Vec<QueuedMessage>>(&run.queue_json) {
                if !q_items.is_empty() {
                    let mut q = lock(&live.queue);
                    if q.is_empty() {
                        *q = q_items.clone();
                    }
                    drop(q);
                    live.emit(&eng.store, &run.thread_id, "queue", json!({ "items": q_items }), false);
                }
            }

            let proj_path = if !thread.worktree_path.is_empty() && Path::new(&thread.worktree_path).is_dir() {
                thread.worktree_path.clone()
            } else if !thread.project_id.is_empty() {
                eng.store
                    .get_project(&thread.project_id)
                    .map(|p| p.path)
                    .unwrap_or_default()
            } else {
                eng.data_dir.join("scratch").to_string_lossy().to_string()
            };

            let attachments: Vec<Value> = serde_json::from_str(&run.attachments).unwrap_or_default();
            let continuation_prompt =
                build_interrupted_recovery_prompt(&eng.store, &thread, &proj_path, run.turn_seq, &run.prompt);
            let next_attempts = run.attempts + 1;

            // Update checkpoint attempt counter BEFORE launching so a crash mid-resume increments cleanly.
            let _ = eng.store.upsert_active_run(&crate::store::ActiveRun {
                attempts: next_attempts,
                updated_at: now,
                ..run.clone()
            });

            let rc = ResumeContext {
                orig_turn_seq: run.turn_seq,
                continuation_prompt,
                attempts: next_attempts,
                started_at: run.started_at,
            };

            if let Err(err) = send_inner(&eng, &run.thread_id, &run.prompt, run.handoff, attachments, Some(rc), None) {
                close_gracefully(&format!("Couldn't auto-resume interrupted turn: {}", err), true);
            }
        }
    });
}

/// Run an ephemeral, read-only single-shot text completion on any installed seat without creating
/// a thread or persisting any events (used by Memory Reflection / "Dreaming").
pub fn run_oneshot_text(eng: &Arc<Engine>, seat: &Seat, model: &str, _project_path: &str, prompt: &str) -> Result<String, String> {
    // Always run oneshot background reflections in Keystone's isolated scratch directory
    // so untrusted project hooks, CLAUDE.md, or .mcp.json can never execute during Dreaming.
    let scratch = eng.data_dir.join("scratch");
    let _ = std::fs::create_dir_all(&scratch);
    let work_dir = scratch.to_string_lossy().to_string();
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
        let (plan, stdin) = antigravity_args("plan", "gemini-4-neon", "high", "", "Review architecture");
        assert!(stdin.is_none());
        assert_eq!(&plan[..2], ["--output-format", "stream-json"]);
        assert!(plan.windows(2).any(|w| w == ["--model", "gemini-4-neon"]));
        assert!(plan.windows(2).any(|w| w == ["--effort", "high"]));
        assert!(plan.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(plan.windows(2).any(|w| w == ["-p", "Review architecture"]));

        let (edit, _) = antigravity_args("edit", "auto", "low", "conv-123", "Fix bug");
        assert!(!edit.iter().any(|a| a == "--model"));
        assert!(edit.windows(2).any(|w| w == ["--effort", "low"]));
        assert!(edit.windows(2).any(|w| w == ["--mode", "auto"]));
        assert!(edit.windows(2).any(|w| w == ["--conversation", "conv-123"]));

        // Orchestrator models reject `--effort` outright in `agy 1.6+`.
        let (full, _) = antigravity_args("full", "gemini-pro-orchestrator-neon", "xhigh", "conv-123", "Ship it");
        assert!(full.iter().any(|a| a == "--dangerously-skip-permissions"));
        assert!(!full.iter().any(|a| a == "--effort"));
        assert!(full.windows(2).any(|w| w == ["--mode", "auto"]));

        // Suffixed models (`-low`/`-medium`/`-high`/`-xhigh`) already encode effort and must not
        // pass `--effort`, which conflicts whenever Smart Tier selects another level or `xhigh`/`max`.
        let (review, _) = antigravity_args("review", "gemini-4-neon-high", "medium", "", "Check diff");
        assert!(review.windows(2).any(|w| w == ["--mode", "accept-edits"]));
        assert!(!review.iter().any(|a| a == "--dangerously-skip-permissions"));
        assert!(!review.iter().any(|a| a == "--effort"));

        // Sibling effort resolution steps down `xhigh` -> `high` when a family lacks `-xhigh`.
        let mk_model = |id: &str, tier: &str| crate::seats::ModelInfo {
            id: id.into(),
            label: id.into(),
            tier: tier.into(),
            ctx: 1_000_000,
            badge: String::new(),
            input_per_m: None,
            output_per_m: None,
            cache_read_per_m: None,
            price_label: String::new(),
            price_source: String::new(),
        };
        let mut fake_seat = crate::seats::Seat {
            id: "antigravity".into(),
            models: vec![
                mk_model("gemini-4-carbon-low", "standard"),
                mk_model("gemini-4-carbon-high", "deep"),
                mk_model("gemini-4-neon-medium", "standard"),
                mk_model("gemini-4-neon-high", "deep"),
            ],
            ..Default::default()
        };
        assert_eq!(super::resolve_antigravity_model_for_effort(&fake_seat, "gemini-4-carbon-low", "xhigh"), "gemini-4-carbon-high");
        assert_eq!(super::resolve_antigravity_model_for_effort(&fake_seat, "gemini-4-neon-high", "medium"), "gemini-4-neon-medium");
        fake_seat.models.clear();
        assert_eq!(super::resolve_antigravity_model_for_effort(&fake_seat, "gemini-4-neon-high", "medium"), "gemini-4-neon-high");

        let huge = "x".repeat(20_000);
        let (huge_args, huge_stdin) = antigravity_args("edit", "", "", "", &huge);
        assert!(huge_args.windows(2).any(|w| w == ["--input-format", "stream-json"]));
        let parsed_in: serde_json::Value = serde_json::from_str(huge_stdin.as_deref().unwrap()).unwrap();
        assert_eq!(parsed_in["event"], "user");
        assert_eq!(parsed_in["message"]["content"], huge);
    }

    #[test]
    #[ignore]
    fn live_antigravity_cli_turn_resume_and_long_prompt() {
        let dir = std::env::temp_dir().join(format!("ks-agy-live-{}", crate::util::new_id("a")));
        let eng = crate::Engine::open_at(dir.clone()).unwrap();
        let seat = eng.seats(true).into_iter().find(|s| s.id == "antigravity" && s.installed).expect("agy installed");
        let project = crate::store::Project {
            id: "p_live".into(),
            name: "LiveTest".into(),
            path: dir.to_string_lossy().to_string(),
            created_at: 0,
            opened_at: 0,
            pinned: false,
        };
        let mut t = eng.store.create_thread("", "antigravity", "gemini-4-neon-high", "auto", "", "", "Live agy").unwrap();
        let bundle = crate::guardrails::materialize_runtime(&eng.data_dir, &eng.store, &project, "antigravity", true);

        // Turn 1: Smart-Tier style `gemini-4-neon-high` + `medium` effort
        let live = eng.hub.live(&eng.store, &t.id);
        let mut sink1 = super::Sink {
            eng: &eng, live: &live, thread_id: &t.id, out: super::Outcome::default(),
            tools: std::collections::HashMap::new(), root: project.path.clone(), turn: 1,
            edited_files: vec![], touched_files: vec![], persist: true,
        };
        let r1 = super::run_antigravity(&mut sink1, &seat, &t, &project, "gemini-4-neon-high", "medium", "Reply with ONLY the word: ALPHA", &bundle).unwrap();
        assert!(r1.exit_ok, "turn 1 exit failed: {}", r1.stderr_tail);
        assert!(sink1.out.saw_result && sink1.out.ok, "turn 1 outcome failed: {:?}", sink1.out.error);
        let sess = sink1.out.session.clone().expect("turn 1 conversation_id");
        assert!(sink1.out.final_text.contains("ALPHA"), "turn 1 text: {}", sink1.out.final_text);
        assert!(sink1.out.usage.output > 0, "turn 1 output tokens");
        println!("TURN 1 OK: model={:?} sess={} in={} cached={} out={} ctx={} text={:?}",
            sink1.out.model, sess, sink1.out.usage.input, sink1.out.usage.cache_read, sink1.out.usage.output, sink1.out.ctx_tokens, sink1.out.final_text.trim());

        // Turn 2: Resume conversation + long (>13KB) prompt via `--input-format stream-json`
        t.cli_session = sess.clone();
        let mut sink2 = super::Sink {
            eng: &eng, live: &live, thread_id: &t.id, out: super::Outcome::default(),
            tools: std::collections::HashMap::new(), root: project.path.clone(), turn: 2,
            edited_files: vec![], touched_files: vec![], persist: true,
        };
        let long_prompt = format!("{}\n\nWhat single word did you reply with in turn 1? Reply with ONLY that word plus ' BETA'.", "context padding line.\n".repeat(700));
        assert!(long_prompt.len() > 12_000);
        let r2 = super::run_antigravity(&mut sink2, &seat, &t, &project, "gemini-4-neon-high", "medium", &long_prompt, &bundle).unwrap();
        assert!(r2.exit_ok, "turn 2 exit failed: {}", r2.stderr_tail);
        assert!(sink2.out.saw_result && sink2.out.ok, "turn 2 outcome failed: {:?}", sink2.out.error);
        assert_eq!(sink2.out.session.as_deref(), Some(sess.as_str()));
        assert!(sink2.out.final_text.contains("ALPHA") && sink2.out.final_text.contains("BETA"), "turn 2 text: {}", sink2.out.final_text);
        println!("TURN 2 OK: model={:?} sess={:?} in={} cached={} out={} ctx={} text={:?}",
            sink2.out.model, sink2.out.session, sink2.out.usage.input, sink2.out.usage.cache_read, sink2.out.usage.output, sink2.out.ctx_tokens, sink2.out.final_text.trim());

        drop(eng);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_agy_v1_stream_json_events_tools_and_usage() {
        let dir = std::env::temp_dir().join(format!("ks-agy-parse-{}", crate::util::new_id("a")));
        let eng = crate::Engine::open_at(dir.clone()).unwrap();
        let t = eng.store.create_thread("", "antigravity", "auto", "auto", "", "", "Test agy").unwrap();
        let live = eng.hub.live(&eng.store, &t.id);
        let mut sink = super::Sink {
            eng: &eng,
            live: &live,
            thread_id: &t.id,
            out: super::Outcome::default(),
            tools: std::collections::HashMap::new(),
            root: dir.to_string_lossy().to_string(),
            turn: 2,
            edited_files: vec![],
            touched_files: vec![],
            persist: true,
        };
        let mut st = super::AgyStreamState::default();
        // Simulated resumed turn (turn 2): step_update has THIS turn's uncached input + cache_read,
        // while `result.usage` has cumulative totals across turn 1 + turn 2.
        let lines = [
            r#"{"event":"init","conversation_id":"conv-abc","init":{"model":"gemini-4-neon-medium","cwd":"C:\\proj","permission_mode":"always-proceed"}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv-abc","step_index":2,"state":"DONE","step_type":"user_input"}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv-abc","step_index":3,"state":"ACTIVE","step_type":"tool","tool_name":"replace_file_content","tool_info":{"name":"replace_file_content","parameters":{"TargetFile":"model.js"}}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv-abc","step_index":3,"state":"DONE","step_type":"tool","tool_name":"replace_file_content","tool_info":{"name":"replace_file_content","parameters":{"TargetFile":"model.js"},"output":"Updated model.js"}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv-abc","step_index":4,"state":"ACTIVE","step_type":"agent_response","text_delta":"Fixed "}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv-abc","step_index":4,"state":"DONE","step_type":"agent_response","text_delta":"overlaps.","usage":{"input_tokens":2416,"output_tokens":120,"thinking_tokens":40,"cache_read_tokens":17131,"total_tokens":2536}}}"#,
            r#"{"event":"result","result":{"conversation_id":"conv-abc","status":"SUCCESS","response":"Fixed overlaps.\n","num_turns":2,"usage":{"input_tokens":21738,"output_tokens":171,"thinking_tokens":85,"cache_read_tokens":17131,"total_tokens":21909}}}"#,
        ];
        for l in lines {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            super::handle_antigravity_event(&mut st, &mut sink, &v);
        }
        assert!(sink.out.saw_result);
        assert!(sink.out.ok);
        assert_eq!(sink.out.session.as_deref(), Some("conv-abc"));
        assert_eq!(sink.out.model.as_deref(), Some("gemini-4-neon-medium"));
        assert_eq!(sink.out.usage.cache_read, 17131);
        assert_eq!(sink.out.usage.input, 2416);
        assert_eq!(sink.out.usage.output, 120);
        assert_eq!(sink.out.ctx_tokens, 2416 + 17131 + 120);
        assert_eq!(sink.out.final_text, "Fixed overlaps.");
        assert_eq!(sink.edited_files, vec!["model.js".to_string()]);
        assert_eq!(st.tool_calls, 1);
        assert_eq!(st.api_requests, 1);

        drop(eng);
        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn auto_compact_threshold_respects_setting_and_turns() {
        let store = crate::store::Store::open_memory().unwrap();
        let mut t = crate::store::Thread {
            turns: 2,
            ctx_tokens: 150_000,
            ctx_window: 200_000,
            ..Default::default()
        };
        assert!(!super::should_auto_compact(&store, &t)); // fewer than 3 turns
        t.turns = 4;
        assert!(super::should_auto_compact(&store, &t)); // >= 120k default threshold
        t.ctx_tokens = 80_000;
        assert!(!super::should_auto_compact(&store, &t)); // below 120k
        t.ctx_tokens = 150_000;
        store.set_setting("budget.auto_compact", "false").unwrap();
        assert!(!super::should_auto_compact(&store, &t)); // explicitly disabled
    }

    #[test]
    fn ground_truth_inventory_detects_stack_and_built_files_including_no_workspace() {
        let dir = std::env::temp_dir().join(format!("ks_inv_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src_dir = dir.join("src").join("scene");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"name":"card-dispenser","scripts":{"dev":"vite","build":"vite build"},"dependencies":{"three":"^0.172.0","react":"^19.0.0"},"devDependencies":{"vite":"^6.0.0","typescript":"^5.7.0"}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("src").join("App.tsx"), "export default function App() { return null; }").unwrap();
        let scene_file = src_dir.join("Dispenser.ts");
        std::fs::write(&scene_file, "import * as THREE from 'three';").unwrap();

        let store = crate::store::Store::open_memory().unwrap();
        let t = store.create_thread("p_cards", "claude", "auto", "edit", "", "", "Card dispenser").unwrap();
        store.insert_event(
            &t.id,
            &crate::store::Event {
                seq: 1,
                ts: 1,
                kind: "tool".into(),
                data: serde_json::json!({
                    "name": "write_file",
                    "summary": "src/scene/Dispenser.ts",
                    "input": { "file_path": scene_file.to_string_lossy().to_string() },
                    "status": "done"
                }),
            },
        );

        let inv = super::build_ground_truth_inventory(&store, &t, dir.to_str().unwrap());
        assert!(inv.contains("card-dispenser"), "expected pkg name in inventory:\n{}", inv);
        assert!(inv.contains("three"), "expected three dependency in inventory:\n{}", inv);
        assert!(inv.contains("vite"), "expected vite dependency in inventory:\n{}", inv);
        assert!(inv.contains("src/App.tsx"), "expected existing file on disk in inventory:\n{}", inv);
        assert!(inv.contains("src/scene/Dispenser.ts"), "expected edited file in inventory:\n{}", inv);

        // Also test a "No workspace" thread (project_id == "") whose scratch dir is empty,
        // ensuring inferred absolute roots from tool events still detect the real Three.js project!
        let scratch = std::env::temp_dir().join(format!("ks_inv_scratch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).unwrap();
        let t_general = store.create_thread("", "codex", "auto", "edit", "", "", "General card chat").unwrap();
        store.insert_event(
            &t_general.id,
            &crate::store::Event {
                seq: 1,
                ts: 1,
                kind: "tool".into(),
                data: serde_json::json!({
                    "name": "write_file",
                    "summary": scene_file.to_string_lossy().to_string(),
                    "input": { "file_path": scene_file.to_string_lossy().to_string() },
                    "status": "done"
                }),
            },
        );
        let inv_general = super::build_ground_truth_inventory(&store, &t_general, scratch.to_str().unwrap());
        assert!(inv_general.contains("three"), "No-workspace thread should infer project root & detect three:\n{}", inv_general);
        assert!(inv_general.contains("src/App.tsx"), "No-workspace thread should list existing files:\n{}", inv_general);

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn continuity_seed_preserves_opening_plan_answers_and_recent_turns() {
        let dir = std::env::temp_dir().join(format!("ks_seed_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("package.json"), r#"{"name":"dispenser-3d","dependencies":{"three":"^0.172.0"}}"#).unwrap();
        std::fs::write(dir.join("src").join("main.ts"), "// threejs entry").unwrap();

        let store = crate::store::Store::open_memory().unwrap();
        let t = store.create_thread("p_cards", "codex", "auto", "edit", "", "", "Card dispenser").unwrap();
        let mut seq = 1i64;
        // Opening goal + user answers (must NEVER be chopped off on seat switch!)
        store.insert_event(
            &t.id,
            &crate::store::Event {
                seq,
                ts: seq,
                kind: "user".into(),
                data: serde_json::json!({
                    "text": "Build a Three.js 3D card dispenser previewer. Printer bed is 256x256mm Bambu P1S, cards are standard 63x88mm poker size, and this is a FREE home build (no coin slot)."
                }),
            },
        );
        seq += 1;
        store.insert_event(
            &t.id,
            &crate::store::Event {
                seq,
                ts: seq,
                kind: "text".into(),
                data: serde_json::json!({
                    "text": "Locked-in plan: Vite + Three.js interactive 3D simulator (not OpenSCAD), sized for 256x256mm bed and 63x88mm cards, free-play button trigger."
                }),
            },
        );
        seq += 1;

        // Add 14 bulky middle turns (>20,000 chars total, way past the old 6,000-byte cutoff).
        let filler = "Iterating on roller friction coefficient and feeder chute bevel geometry. ".repeat(18);
        for i in 1..=14 {
            store.insert_event(
                &t.id,
                &crate::store::Event {
                    seq,
                    ts: seq,
                    kind: "user".into(),
                    data: serde_json::json!({ "text": format!("Middle tweak #{}: {}", i, filler) }),
                },
            );
            seq += 1;
            store.insert_event(
                &t.id,
                &crate::store::Event {
                    seq,
                    ts: seq,
                    kind: "text".into(),
                    data: serde_json::json!({ "text": format!("Applied middle tweak #{}: {}", i, filler) }),
                },
            );
            seq += 1;
        }

        // Latest turn
        store.insert_event(
            &t.id,
            &crate::store::Event {
                seq,
                ts: seq,
                kind: "user".into(),
                data: serde_json::json!({ "text": "Now add the animated exit chute door in Three.js." }),
            },
        );
        seq += 1;
        store.insert_event(
            &t.id,
            &crate::store::Event {
                seq,
                ts: seq,
                kind: "text".into(),
                data: serde_json::json!({ "text": "Added the hinged chute door mesh in src/main.ts and wired the spring animation." }),
            },
        );

        let seed = super::build_continuity_seed(&store, &t, dir.to_str().unwrap(), "switching agent");
        assert!(seed.contains("256x256mm"), "opening bed size must survive seat switch:\n{}", seed);
        assert!(seed.contains("63x88mm"), "opening card size must survive seat switch:\n{}", seed);
        assert!(seed.contains("FREE home build"), "opening free/paid answer must survive:\n{}", seed);
        assert!(seed.contains("three"), "ground-truth Three.js stack must be present:\n{}", seed);
        assert!(seed.contains("src/main.ts"), "verified disk files must be present:\n{}", seed);
        assert!(seed.contains("hinged chute door"), "most recent turn must survive:\n{}", seed);

        let anchor = super::build_recent_anchor(&store, &t.id, None, 4200);
        assert!(anchor.contains("Original Goal & Initial Plan"), "anchor should include original goal:\n{}", anchor);
        assert!(anchor.contains("256x256mm"), "anchor should preserve original user answers:\n{}", anchor);
        assert!(anchor.contains("hinged chute door"), "anchor should preserve recent exchange:\n{}", anchor);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interrupted_turn_checkpoint_detection_and_recovery_prompt() {
        let store = crate::store::Store::open_memory().unwrap();
        let mut t = store
            .create_thread("", "codex", "auto", "edit", "", "", "Lucky Draw interactive")
            .unwrap();
        let now = crate::util::now_ms();
        t.updated_at = now - 30_000;
        store.save_thread(&t).unwrap();

        // Turn 1 finished cleanly
        store.insert_event(
            &t.id,
            &crate::store::Event { seq: 1, ts: now - 120_000, kind: "user".into(), data: serde_json::json!({ "text": "Build model.js" }) },
        );
        store.insert_event(
            &t.id,
            &crate::store::Event { seq: 2, ts: now - 110_000, kind: "turn_end".into(), data: serde_json::json!({ "ok": true }) },
        );

        // Turn 2 was cut off mid-flight (tool 1 finished, tool 2 in-progress, partial text streamed, no turn_end!)
        store.insert_event(
            &t.id,
            &crate::store::Event {
                seq: 3,
                ts: now - 40_000,
                kind: "user".into(),
                data: serde_json::json!({ "text": "Make the card dispenser clickable and animated" }),
            },
        );
        store.insert_event(
            &t.id,
            &crate::store::Event {
                seq: 4,
                ts: now - 35_000,
                kind: "tool".into(),
                data: serde_json::json!({ "id": "call_1", "name": "edit_file", "summary": "viewer.js", "status": "ok" }),
            },
        );
        store.insert_event(
            &t.id,
            &crate::store::Event {
                seq: 5,
                ts: now - 32_000,
                kind: "tool".into(),
                data: serde_json::json!({ "id": "call_2", "name": "bash", "summary": "node mechanism.test.mjs", "status": "running" }),
            },
        );
        store.insert_event(
            &t.id,
            &crate::store::Event {
                seq: 6,
                ts: now - 31_000,
                kind: "text".into(),
                data: serde_json::json!({ "text": "Wired raycasting click handlers in viewer.js; verifying physics next." }),
            },
        );

        // Uncheckpointed detector picks it up automatically
        let detected = super::detect_uncheckpointed_interrupted_runs(&store, 10 * 60 * 1000);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].thread_id, t.id);
        assert_eq!(detected[0].turn_seq, 3);

        // Recovery prompt captures original request, completed tool, mid-flight tool, and partial text
        let rec_prompt = super::build_interrupted_recovery_prompt(
            &store,
            &t,
            "",
            3,
            "Make the card dispenser clickable and animated",
        );
        assert!(rec_prompt.contains("Make the card dispenser clickable and animated"));
        assert!(rec_prompt.contains("edit_file: viewer.js (ok)"));
        assert!(rec_prompt.contains("bash: node mechanism.test.mjs (interrupted mid-flight)"));
        assert!(rec_prompt.contains("Wired raycasting click handlers"));

        // Explicit active_runs CRUD + queue update + clear work cleanly
        store.upsert_active_run(&detected[0]).unwrap();
        store.update_active_run_queue(&t.id, r#"[{"id":"q1","text":"Follow up","attachments":[]}]"#);
        let listed = store.list_active_runs();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].queue_json.contains("Follow up"));
        // Once checkpointed, uncheckpointed detector does not duplicate it
        assert!(super::detect_uncheckpointed_interrupted_runs(&store, 10 * 60 * 1000).is_empty());
        store.clear_active_run(&t.id);
        assert!(store.list_active_runs().is_empty());
    }

    #[test]
    fn surcharge_cliff_caps_auto_compact_threshold() {
        let store = crate::store::Store::open_memory().unwrap();
        let mut t = store.create_thread("", "claude", "claude-haiku-5-5", "edit", "", "", "Haiku run").unwrap();
        t.last_model = "claude-haiku-5-5".into();
        t.turns = 4;
        t.ctx_window = 200_000;
        t.ctx_tokens = 91_000;

        // Default budget.ctx is 120k, but Haiku 5.5 bills 5x above 100k -> auto-compact MUST cap at 90k!
        let (thr, reason) = super::effective_compact_threshold(&store, &t);
        assert_eq!(thr, 90_000);
        assert!(reason.unwrap().contains("5x"));
        assert!(super::should_auto_compact(&store, &t));

        // Sonnet 5.5 has no 100k cliff -> stays at 120k and does NOT compact at 91k.
        t.last_model = "claude-sonnet-5-5".into();
        let (thr_s, reason_s) = super::effective_compact_threshold(&store, &t);
        assert_eq!(thr_s, 120_000);
        assert!(reason_s.is_none());
        assert!(!super::should_auto_compact(&store, &t));

        // When user raises budget.ctx to 300k, Gemini 3.1 Pro caps at 185k and GPT-5.4 caps at 250k.
        store.set_setting("budget.ctx", "300000").unwrap();
        t.ctx_window = 1_000_000;
        t.last_model = "google/gemini-3.1-pro-preview".into();
        assert_eq!(super::effective_compact_threshold(&store, &t).0, 185_000);
        t.last_model = "openai/gpt-5.4".into();
        assert_eq!(super::effective_compact_threshold(&store, &t).0, 250_000);
    }

    #[test]
    fn steering_supports_live_rpc_hook_loop_inbox_redirect_and_queue_promotion() {
        let dir = std::env::temp_dir().join(format!("ks-steer-{}", crate::util::new_id("s")));
        let eng = std::sync::Arc::new(crate::Engine::open_at(dir.clone()).unwrap());
        let t = eng.store.create_thread("", "codex", "auto", "auto", "", "", "Steer test").unwrap();
        let live = eng.hub.live(&eng.store, &t.id);
        live.running.store(true, std::sync::atomic::Ordering::SeqCst);

        // 1. Live RPC hook path (Codex `turn/steer`)
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_clone = seen.clone();
        live.set_steer_mode("live");
        live.set_live_steer_hook(Some(Box::new(move |msg| {
            seen_clone.lock().unwrap().push(msg.text.clone());
            Ok(())
        })));
        let r1 = super::steer(&eng, &t.id, "Also include an inventory table", vec![], None).unwrap();
        assert_eq!(r1["steered"], true);
        assert_eq!(r1["mode"], "live");
        assert_eq!(*seen.lock().unwrap(), vec!["Also include an inventory table".to_string()]);
        let evs = eng.store.events_after(&t.id, 0);
        assert!(evs.iter().any(|e| e.kind == "user" && e.data["steered"] == true && e.data["steer_mode"] == "live"));

        // 2. Native loop inbox path (OpenRouter / Ollama) + promoting a queued item by queue_id
        live.set_live_steer_hook(None);
        let qres = super::queue_add(&eng, &t.id, "Add dark mode toggle", vec![]).unwrap();
        let qid = qres["item"]["id"].as_str().unwrap().to_string();
        assert_eq!(super::queue_list(&eng, &t.id).len(), 1);
        let r2 = super::steer(&eng, &t.id, "", vec![], Some(&qid)).unwrap();
        assert_eq!(r2["steered"], true);
        assert_eq!(r2["mode"], "live");
        assert!(super::queue_list(&eng, &t.id).is_empty(), "promoted item must be popped from queue");
        let drained = live.take_steers();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].text, "Add dark mode toggle");

        // 3. Redirect path (Claude / Antigravity / Gemini / Copilot) preserves remaining queue & flags steer interrupt
        live.set_steer_mode("redirect");
        let _ = super::queue_add(&eng, &t.id, "Later queued task", vec![]).unwrap();
        let r3 = super::steer(&eng, &t.id, "Switch to TypeScript first", vec![], None).unwrap();
        assert_eq!(r3["steered"], true);
        assert_eq!(r3["mode"], "redirect");
        assert!(live.steered_interrupt.load(std::sync::atomic::Ordering::SeqCst));
        assert!(live.cancelled.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(super::queue_list(&eng, &t.id).len(), 1, "remaining queued items stay queued");
        assert_eq!(
            super::lock(&live.steer_redirect).as_ref().map(|m| m.text.as_str()),
            Some("Switch to TypeScript first")
        );

        // 4. Steer continuation prompt summarizes prior turn tools & embeds new instruction cleanly
        let turn_seq = eng.store.max_seq(&t.id);
        live.emit(&eng.store, &t.id, "tool", serde_json::json!({ "id": "t1", "name": "edit_file", "summary": "src/app.ts", "status": "ok" }), true);
        live.emit(&eng.store, &t.id, "tool", serde_json::json!({ "id": "t2", "name": "bash", "summary": "npm test", "status": "running" }), true);
        let cont = super::build_steer_continuation_prompt(&eng.store, &t, "", turn_seq, "Switch to TypeScript first");
        assert!(cont.contains("<mid-turn-steer>"));
        assert!(cont.contains("edit_file: src/app.ts (ok)"));
        assert!(cont.contains("bash: npm test (interrupted by steer)"));
        assert!(cont.contains("Switch to TypeScript first"));

        // 5. Explicit cancel clears pending steer state
        assert!(super::cancel(&eng, &t.id));
        assert!(!live.steered_interrupt.load(std::sync::atomic::Ordering::SeqCst));
        assert!(super::lock(&live.steer_redirect).is_none());

        live.running.store(false, std::sync::atomic::Ordering::SeqCst);
        drop(eng);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
