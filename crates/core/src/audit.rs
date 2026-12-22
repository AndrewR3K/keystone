//! Offline spend audit. Reads the session logs the CLIs already write to disk
//! (`~/.claude/projects/**/*.jsonl`, `~/.codex/sessions/**/*.jsonl`), ingests per-request usage
//! into SQLite once per changed file, and answers every report from SQL.
//!
//! Accuracy notes:
//! - Claude Code writes one log line per content block, each repeating the request's usage, and
//!   resumed or forked sessions copy earlier lines into new files. Requests are therefore keyed by
//!   API message id and de-duplicated globally. Summing lines naively overstates usage several-fold.
//! - Codex reports `input_tokens` inclusive of cached tokens; they are split here.
//! - Tool-result sizes are estimated at ~4 bytes per token.

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use crate::util::{basename, day_from_unix, days_ago, est_tokens, home_dir, now_ms};
use crate::Engine;

// ---------------------------------------------------------------------------------------------
// Prices (USD per million tokens). Claude figures are Anthropic's published API list prices;
// subscription seats aren't billed per token, so treat dollar figures as API-equivalent value.
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Price {
    /// Substring matched against the model id; first match wins.
    pub pattern: String,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    #[serde(default)]
    pub cache_write_1h: f64,
}

fn p(pattern: &str, input: f64, output: f64, cache_read: f64, cw: f64, cw1h: f64) -> Price {
    Price { pattern: pattern.into(), input, output, cache_read, cache_write: cw, cache_write_1h: cw1h }
}

pub fn default_prices() -> Vec<Price> {
    vec![
        // Anthropic Claude
        p("fable-5-2", 8.0, 40.0, 0.20, 10.0, 16.0),
        p("mythos-5-2", 8.0, 40.0, 0.20, 10.0, 16.0),
        p("fable-5-1", 10.0, 50.0, 0.25, 12.5, 20.0),
        p("mythos-5-1", 10.0, 50.0, 0.25, 12.5, 20.0),
        p("fable-5", 10.0, 50.0, 1.0, 12.5, 20.0),
        p("mythos-5", 10.0, 50.0, 1.0, 12.5, 20.0),
        p("opus-5-5", 4.0, 20.0, 0.20, 5.0, 8.0),
        p("opus-5", 5.0, 25.0, 0.50, 6.25, 10.0),
        p("opus-4-8", 5.0, 25.0, 0.50, 6.25, 10.0),
        p("opus-4-7", 5.0, 25.0, 0.50, 6.25, 10.0),
        p("opus-4-6", 5.0, 25.0, 0.50, 6.25, 10.0),
        p("opus-4-5", 5.0, 25.0, 0.50, 6.25, 10.0),
        p("opus-4", 15.0, 75.0, 1.50, 18.75, 30.0),
        p("opus", 5.0, 25.0, 0.50, 6.25, 10.0),
        p("sonnet-5-5", 2.0, 10.0, 0.10, 2.5, 4.0),
        p("sonnet-5", 2.0, 10.0, 0.20, 2.5, 4.0),
        p("sonnet-4", 3.0, 15.0, 0.30, 3.75, 6.0),
        p("sonnet", 3.0, 15.0, 0.30, 3.75, 6.0),
        p("haiku-5-5", 0.10, 0.50, 0.01, 0.125, 0.20),
        p("haiku-4-5", 1.0, 5.0, 0.10, 1.25, 2.0),
        p("haiku", 1.0, 5.0, 0.10, 1.25, 2.0),
        // OpenAI / Codex
        p("gpt-6-3-astra", 2.50, 15.0, 0.25, 0.0, 0.0),
        p("gpt-6-3-terra", 1.75, 10.0, 0.175, 0.0, 0.0),
        p("gpt-6-3-sol", 1.25, 7.50, 0.125, 0.0, 0.0),
        p("gpt-6-3-luna", 0.25, 2.0, 0.025, 0.0, 0.0),
        p("gpt-5-4-pro", 30.0, 180.0, 3.0, 0.0, 0.0),
        p("gpt-5-4-mini", 0.75, 4.50, 0.075, 0.0, 0.0),
        p("gpt-5-4-nano", 0.20, 1.25, 0.02, 0.0, 0.0),
        p("gpt-5-4", 2.50, 15.0, 0.25, 0.0, 0.0),
        p("gpt-5-3-codex", 1.75, 14.0, 0.175, 0.0, 0.0),
        p("gpt-5-2-codex", 1.75, 14.0, 0.175, 0.0, 0.0),
        p("gpt-5-2", 1.75, 14.0, 0.175, 0.0, 0.0),
        p("gpt-5-1-codex-mini", 0.25, 2.0, 0.025, 0.0, 0.0),
        p("gpt-5-1-codex", 1.25, 10.0, 0.125, 0.0, 0.0),
        p("gpt-5-mini", 0.25, 2.0, 0.025, 0.0, 0.0),
        p("gpt-5-nano", 0.05, 0.40, 0.005, 0.0, 0.0),
        p("gpt-5", 1.25, 10.0, 0.125, 0.0, 0.0),
        p("gpt-4-1-nano", 0.10, 0.40, 0.025, 0.0, 0.0),
        p("gpt-4-1-mini", 0.40, 1.60, 0.10, 0.0, 0.0),
        p("gpt-4-1", 2.0, 8.0, 0.50, 0.0, 0.0),
        p("o4-mini", 1.10, 4.40, 0.275, 0.0, 0.0),
        p("o3-mini", 1.10, 4.40, 0.55, 0.0, 0.0),
        p("o3", 2.0, 8.0, 0.50, 0.0, 0.0),
        // Google Gemini & Antigravity
        p("orchestrator-neon", 2.0, 12.0, 0.20, 0.0, 0.0),
        p("orchestrator-carbon", 1.25, 10.0, 0.125, 0.0, 0.0),
        p("gemini-4-neon", 2.0, 12.0, 0.20, 0.0, 0.0),
        p("gemini-4-carbon", 1.25, 10.0, 0.125, 0.0, 0.0),
        p("gemini-helium", 0.50, 3.0, 0.05, 0.0, 0.0),
        p("gemini-4-hydrogen", 0.30, 2.50, 0.03, 0.0, 0.0),
        p("gemini-3-8-flash", 0.30, 2.50, 0.03, 0.0, 0.0),
        p("gemini-3-5-flash-lite", 0.10, 0.40, 0.01, 0.0, 0.0),
        p("gemini-3-1-pro", 2.0, 12.0, 0.20, 0.0, 0.0),
        p("gemini-3-1-flash-lite", 0.10, 0.40, 0.01, 0.0, 0.0),
        p("gemini-3-pro", 2.0, 12.0, 0.20, 0.0, 0.0),
        p("gemini-3-flash", 0.50, 3.0, 0.05, 0.0, 0.0),
        p("gemini-2-5-pro", 1.25, 10.0, 0.125, 0.0, 0.0),
        p("gemini-2-5-flash-lite", 0.10, 0.40, 0.01, 0.0, 0.0),
        p("gemini-2-5-flash", 0.30, 2.50, 0.03, 0.0, 0.0),
        // xAI, DeepSeek, Qwen
        p("grok-4", 3.0, 15.0, 0.75, 0.0, 0.0),
        p("grok-3-mini", 0.30, 0.50, 0.075, 0.0, 0.0),
        p("grok-3", 3.0, 15.0, 0.75, 0.0, 0.0),
        p("deepseek-r1", 0.55, 2.19, 0.14, 0.0, 0.0),
        p("deepseek-v3", 0.27, 1.10, 0.07, 0.0, 0.0),
        p("qwen3-coder", 0.20, 0.80, 0.04, 0.0, 0.0),
    ]
}

/// User-entered prices (setting `prices`, JSON array) take precedence over the built-in table.
pub fn load_prices(eng: &Engine) -> Vec<Price> {
    let mut out: Vec<Price> = eng
        .store
        .get_setting("prices")
        .and_then(|s| serde_json::from_str::<Vec<Price>>(&s).ok())
        .unwrap_or_default();
    out.retain(|x| !x.pattern.trim().is_empty());
    out.extend(default_prices());
    out
}

#[derive(Debug, Clone, Copy, Default)]
struct Tok {
    inp: i64,
    cw: i64,
    cw1h: i64,
    cr: i64,
    out: i64,
    requests: i64,
}

impl Tok {
    fn add(&mut self, o: &Tok) {
        self.inp += o.inp;
        self.cw += o.cw;
        self.cw1h += o.cw1h;
        self.cr += o.cr;
        self.out += o.out;
        self.requests += o.requests;
    }
    fn total(&self) -> i64 {
        self.inp + self.cw + self.cr + self.out
    }
    /// Input-equivalent tokens: a price-free way to compare how expensive usage is.
    /// Cache reads count 0.1×, cache writes 1.25× (2× for 1-hour), output 5×.
    fn weight(&self) -> f64 {
        let cw5 = (self.cw - self.cw1h).max(0) as f64;
        self.inp as f64 + cw5 * 1.25 + self.cw1h as f64 * 2.0 + self.cr as f64 * 0.1 + self.out as f64 * 5.0
    }
    fn cost(&self, prices: &[Price], live: &[crate::pricing::LiveModelEntry], provider: &str, model: &str) -> Option<f64> {
        if provider == "ollama" {
            return Some(0.0);
        }
        let m = model.trim().to_lowercase();
        if m.is_empty() {
            return None;
        }
        let slug = crate::pricing::norm_slug(&m);
        let cw5 = (self.cw - self.cw1h).max(0) as f64;
        if let Some(pr) = prices.iter().find(|x| {
            let pat = x.pattern.trim().to_lowercase();
            if pat.is_empty() {
                return false;
            }
            let pat_slug = crate::pricing::norm_slug(&pat);
            m.contains(&pat) || (!slug.is_empty() && !pat_slug.is_empty() && slug.contains(&pat_slug))
        }) {
            let w1h = if pr.cache_write_1h > 0.0 { pr.cache_write_1h } else { pr.cache_write };
            return Some((self.inp as f64 * pr.input + cw5 * pr.cache_write + self.cw1h as f64 * w1h + self.cr as f64 * pr.cache_read + self.out as f64 * pr.output) / 1e6);
        }
        if !slug.is_empty() {
            if let Some(e) = live.iter().find(|e| {
                e.input_per_m >= 0.0
                    && e.output_per_m >= 0.0
                    && !e.id.ends_with(":free")
                    && crate::pricing::norm_slug(&e.id) == slug
            }) {
                return Some((self.inp as f64 * e.input_per_m + self.cw as f64 * e.cache_write_per_m + self.cr as f64 * e.cache_read_per_m + self.out as f64 * e.output_per_m) / 1e6);
            }
        }
        None
    }
    fn json(&self) -> Value {
        let denom = (self.inp + self.cw + self.cr) as f64;
        json!({
            "input": self.inp, "cache_write": self.cw, "cache_read": self.cr, "output": self.out,
            "requests": self.requests, "total": self.total(), "weight": self.weight().round() as i64,
            "cache_hit": if denom > 0.0 { self.cr as f64 / denom } else { 0.0 },
        })
    }
}

/// Accumulates tokens plus cost across models, tracking whether every model had a price.
#[derive(Default, Clone)]
struct Acc {
    tok: Tok,
    cost: f64,
    unpriced_weight: f64,
}

impl Acc {
    fn add(&mut self, t: &Tok, prices: &[Price], live: &[crate::pricing::LiveModelEntry], provider: &str, model: &str) {
        self.tok.add(t);
        match t.cost(prices, live, provider, model) {
            Some(c) => self.cost += c,
            None => self.unpriced_weight += t.weight(),
        }
    }
    fn json(&self) -> Value {
        let mut v = self.tok.json();
        v["cost"] = json!(self.cost);
        v["priced"] = json!(self.unpriced_weight < self.tok.weight() * 0.01 + 1.0);
        v
    }
}

// ---------------------------------------------------------------------------------------------
// Scan state
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Default)]
pub struct ScanStatus {
    pub running: bool,
    pub files_total: usize,
    pub files_done: usize,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub started_at: i64,
    pub finished_at: i64,
    pub error: String,
}

#[derive(Default)]
pub struct AuditState {
    pub status: Mutex<ScanStatus>,
    running: AtomicBool,
}

impl AuditState {
    pub fn snapshot(&self) -> ScanStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

struct UsageRow {
    key: String,
    day: String,
    model: String,
    inp: i64,
    cw: i64,
    cw1h: i64,
    cr: i64,
    out: i64,
    reason: i64,
    ctx: i64,
    side: bool,
}

#[derive(Default)]
struct FileResult {
    path: String,
    provider: String,
    mtime: i64,
    size: u64,
    session: String,
    project: String,
    usage: Vec<UsageRow>,
    tools: HashMap<(String, String), (i64, i64)>,
    reads: HashMap<(String, String), (i64, i64)>,
    latest_limits: Option<Value>,
}

fn walk_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for ent in rd.flatten() {
        let p = ent.path();
        match ent.file_type() {
            Ok(t) if t.is_dir() => walk_jsonl(&p, out),
            Ok(_) => {
                if p.extension().map(|e| e == "jsonl").unwrap_or(false) {
                    out.push(p);
                }
            }
            Err(_) => {}
        }
    }
}

fn value_text_len(v: &Value) -> usize {
    match v {
        Value::String(s) => s.len(),
        Value::Array(a) => a.iter().map(|b| b.get("text").and_then(|t| t.as_str()).map(|t| t.len()).unwrap_or(0)).sum(),
        Value::Null => 0,
        other => other.to_string().len(),
    }
}

// ---- Claude Code -----------------------------------------------------------------------------

#[derive(Deserialize)]
struct CLine {
    #[serde(rename = "type")]
    ty: Option<String>,
    timestamp: Option<String>,
    cwd: Option<String>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    #[serde(rename = "isSidechain")]
    side: Option<bool>,
    message: Option<CMsg>,
}
#[derive(Deserialize)]
struct CMsg {
    id: Option<String>,
    model: Option<String>,
    usage: Option<CUsage>,
    content: Option<Value>,
}
#[derive(Deserialize)]
struct CUsage {
    input_tokens: Option<i64>,
    cache_creation_input_tokens: Option<i64>,
    cache_read_input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cache_creation: Option<CCache>,
}
#[derive(Deserialize)]
struct CCache {
    ephemeral_1h_input_tokens: Option<i64>,
}

fn parse_claude(path: &Path, fallback_day: &str) -> FileResult {
    let mut res = FileResult { provider: "claude".into(), ..Default::default() };
    let Ok(f) = std::fs::File::open(path) else { return res };
    let mut reader = BufReader::with_capacity(1 << 20, f);
    let mut line: Vec<u8> = Vec::with_capacity(1 << 16);
    let mut by_id: HashMap<String, UsageRow> = HashMap::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();
    let mut tool_files: HashMap<String, String> = HashMap::new();
    let mut anon = 0u64;
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // Fast path: most bytes in these logs are request snapshots we never need.
        if line.starts_with(b"{\"type\":\"") && !line.starts_with(b"{\"type\":\"assistant\"") && !line.starts_with(b"{\"type\":\"user\"") {
            continue;
        }
        let Ok(d) = serde_json::from_slice::<CLine>(&line) else { continue };
        let ty = d.ty.as_deref().unwrap_or("");
        if ty != "assistant" && ty != "user" {
            continue;
        }
        if res.project.is_empty() {
            if let Some(c) = d.cwd.as_ref() {
                res.project = c.clone();
            }
        }
        if res.session.is_empty() {
            if let Some(sid) = d.session_id.as_ref() {
                res.session = sid.clone();
            }
        }
        let day = d.timestamp.as_deref().filter(|t| t.len() >= 10).map(|t| t[..10].to_string()).unwrap_or_else(|| fallback_day.to_string());
        let Some(msg) = d.message else { continue };
        if let Some(u) = msg.usage.as_ref() {
            let model = msg.model.clone().unwrap_or_default();
            let inp = u.input_tokens.unwrap_or(0);
            let cw = u.cache_creation_input_tokens.unwrap_or(0);
            let cr = u.cache_read_input_tokens.unwrap_or(0);
            let out = u.output_tokens.unwrap_or(0);
            if model != "<synthetic>" && inp + cw + cr + out > 0 {
                let key = match msg.id.as_ref() {
                    Some(id) => format!("c:{}", id),
                    None => {
                        anon += 1;
                        format!("c:{}:{}", path.to_string_lossy(), anon)
                    }
                };
                let row = UsageRow {
                    key: key.clone(),
                    day: day.clone(),
                    model,
                    inp,
                    cw,
                    cw1h: u.cache_creation.as_ref().and_then(|c| c.ephemeral_1h_input_tokens).unwrap_or(0),
                    cr,
                    out,
                    reason: 0,
                    ctx: inp + cw + cr + out,
                    side: d.side.unwrap_or(false),
                };
                // Same message id repeats once per content block; the last line carries final output tokens.
                match by_id.get_mut(&key) {
                    Some(prev) => {
                        if row.out >= prev.out {
                            *prev = row;
                        }
                    }
                    None => {
                        by_id.insert(key, row);
                    }
                }
            }
        }
        if let Some(Value::Array(blocks)) = msg.content.as_ref() {
            for b in blocks {
                match b.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                    "tool_use" => {
                        let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("unknown").to_string();
                        let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        res.tools.entry((day.clone(), name.clone())).or_insert((0, 0)).0 += 1;
                        if name == "Read" {
                            if let Some(fp) = b.get("input").and_then(|i| i.get("file_path")).and_then(|x| x.as_str()) {
                                tool_files.insert(id.clone(), fp.to_string());
                                res.reads.entry((day.clone(), fp.to_string())).or_insert((0, 0)).0 += 1;
                            }
                        }
                        if !id.is_empty() {
                            tool_names.insert(id, name);
                        }
                    }
                    "tool_result" => {
                        let id = b.get("tool_use_id").and_then(|x| x.as_str()).unwrap_or("");
                        let toks = est_tokens(b.get("content").map(value_text_len).unwrap_or(0));
                        let name = tool_names.get(id).cloned().unwrap_or_else(|| "unknown".into());
                        res.tools.entry((day.clone(), name)).or_insert((0, 0)).1 += toks;
                        if let Some(fp) = tool_files.get(id) {
                            res.reads.entry((day.clone(), fp.clone())).or_insert((0, 0)).1 += toks;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    res.usage = by_id.into_values().collect();
    if res.project.is_empty() {
        res.project = path.parent().map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string()).unwrap_or_default();
    }
    if res.session.is_empty() {
        res.session = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    }
    res
}

// ---- Codex -----------------------------------------------------------------------------------

fn head_has(line: &[u8], needle: &[u8], within: usize) -> bool {
    let end = line.len().min(within);
    line[..end].windows(needle.len()).any(|w| w == needle)
}

fn parse_codex(path: &Path, fallback_day: &str) -> FileResult {
    let mut res = FileResult { provider: "codex".into(), ..Default::default() };
    let Ok(f) = std::fs::File::open(path) else { return res };
    let mut reader = BufReader::with_capacity(1 << 20, f);
    let mut line: Vec<u8> = Vec::with_capacity(1 << 16);
    let mut model = String::new();
    let mut records: Vec<UsageRow> = vec![];
    let mut fallback: Vec<UsageRow> = vec![];
    let mut last_total = -1i64;
    let mut call_names: HashMap<String, String> = HashMap::new();
    let mut n_rec = 0u64;
    let gi = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // Only a handful of record types matter; decide from the first bytes before parsing.
        let kind = if head_has(&line, b"\"type\":\"token_usage_record\"", 160) {
            1
        } else if head_has(&line, b"\"type\":\"turn_context\"", 160) {
            2
        } else if head_has(&line, b"\"type\":\"session_meta\"", 160) {
            3
        } else if head_has(&line, b"\"type\":\"response_item\"", 160) && (head_has(&line, b"_call\"", 260) || head_has(&line, b"_call_output\"", 260)) {
            4
        } else if head_has(&line, b"\"type\":\"event_msg\"", 160) && head_has(&line, b"\"type\":\"token_count\"", 260) {
            5
        } else {
            0
        };
        if kind == 0 {
            continue;
        }
        let Ok(d) = serde_json::from_slice::<Value>(&line) else { continue };
        let day = d.get("timestamp").and_then(|x| x.as_str()).filter(|t| t.len() >= 10).map(|t| t[..10].to_string()).unwrap_or_else(|| fallback_day.to_string());
        let pl = &d["payload"];
        match kind {
            3 => {
                if let Some(c) = pl.get("cwd").and_then(|x| x.as_str()) {
                    res.project = c.to_string();
                }
                if let Some(id) = pl.get("id").or_else(|| pl.get("session_id")).and_then(|x| x.as_str()) {
                    res.session = id.to_string();
                }
            }
            2 => {
                if let Some(m) = pl.get("model").and_then(|x| x.as_str()) {
                    model = m.to_string();
                }
                if res.project.is_empty() {
                    if let Some(c) = pl.get("cwd").and_then(|x| x.as_str()) {
                        res.project = c.to_string();
                    }
                }
            }
            1 => {
                let u = &pl["usage"];
                if !u.is_object() {
                    continue;
                }
                n_rec += 1;
                let input = gi(u, "input_tokens");
                let cached = gi(u, "cached_input_tokens");
                let cw = gi(u, "cache_write_input_tokens");
                let out = gi(u, "output_tokens");
                let key = match pl.get("response_id").and_then(|x| x.as_str()) {
                    Some(r) if !r.is_empty() => format!("x:{}", r),
                    _ => format!("x:{}:{}", path.to_string_lossy(), n_rec),
                };
                records.push(UsageRow {
                    key,
                    day,
                    model: pl.get("model").and_then(|x| x.as_str()).map(|x| x.to_string()).unwrap_or_else(|| model.clone()),
                    inp: (input - cached - cw).max(0),
                    cw,
                    cw1h: 0,
                    cr: cached,
                    out,
                    reason: gi(u, "reasoning_output_tokens"),
                    ctx: input + out,
                    side: false,
                });
            }
            5 => {
                if let Some(rl) = pl.get("rate_limits").filter(|x| x.is_object()) {
                    res.latest_limits = Some(rl.clone());
                }
                let info = &pl["info"];
                let total = gi(&info["total_token_usage"], "total_tokens");
                let last = &info["last_token_usage"];
                if last.is_object() && total != last_total {
                    last_total = total;
                    let input = gi(last, "input_tokens");
                    let cached = gi(last, "cached_input_tokens");
                    let out = gi(last, "output_tokens");
                    fallback.push(UsageRow {
                        key: format!("x:{}:tc:{}", path.to_string_lossy(), fallback.len()),
                        day,
                        model: model.clone(),
                        inp: (input - cached).max(0),
                        cw: 0,
                        cw1h: 0,
                        cr: cached,
                        out,
                        reason: gi(last, "reasoning_output_tokens"),
                        ctx: input + out,
                        side: false,
                    });
                }
            }
            4 => {
                let pt = pl.get("type").and_then(|x| x.as_str()).unwrap_or("");
                let call_id = pl.get("call_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if pt.ends_with("_call_output") {
                    let name = call_names.get(&call_id).cloned().unwrap_or_else(|| "unknown".into());
                    let toks = est_tokens(pl.get("output").map(value_text_len).unwrap_or(0));
                    res.tools.entry((day, name)).or_insert((0, 0)).1 += toks;
                } else if pt.ends_with("_call") {
                    let name = pl.get("name").and_then(|x| x.as_str()).unwrap_or(pt).to_string();
                    res.tools.entry((day, name.clone())).or_insert((0, 0)).0 += 1;
                    if !call_id.is_empty() {
                        call_names.insert(call_id, name);
                    }
                }
            }
            _ => {}
        }
    }
    res.usage = if records.is_empty() { fallback } else { records };
    if res.session.is_empty() {
        res.session = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    }
    if res.project.is_empty() {
        res.project = "unknown".into();
    }
    res
}

// ---------------------------------------------------------------------------------------------
// Ingestion
// ---------------------------------------------------------------------------------------------

fn discover() -> Vec<(PathBuf, &'static str)> {
    let home = home_dir();
    let mut out = vec![];
    let mut v = vec![];
    walk_jsonl(&home.join(".claude").join("projects"), &mut v);
    out.extend(v.drain(..).map(|p| (p, "claude")));
    walk_jsonl(&home.join(".codex").join("sessions"), &mut v);
    walk_jsonl(&home.join(".codex").join("archived_sessions"), &mut v);
    out.extend(v.drain(..).map(|p| (p, "codex")));
    out
}

fn store_result(eng: &Engine, r: &FileResult) -> rusqlite::Result<()> {
    let mut c = eng.store.conn();
    let tx = c.transaction()?;
    tx.execute("DELETE FROM audit_usage WHERE file=?1", [&r.path])?;
    tx.execute("DELETE FROM audit_tools WHERE file=?1", [&r.path])?;
    tx.execute("DELETE FROM audit_reads WHERE file=?1", [&r.path])?;
    {
        let mut st = tx.prepare(
            "INSERT OR IGNORE INTO audit_usage(key,file,provider,session,project,day,model,inp,cw,cr,outp,reason,ctx,side) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        )?;
        for u in &r.usage {
            // `reason` doubles as the 1-hour cache-write portion for Claude rows (Codex never reports one).
            let extra = if r.provider == "claude" { u.cw1h } else { u.reason };
            st.execute(params![u.key, r.path, r.provider, r.session, r.project, u.day, u.model, u.inp, u.cw, u.cr, u.out, extra, u.ctx, u.side as i64])?;
        }
        let mut st = tx.prepare("INSERT OR REPLACE INTO audit_tools(file,provider,project,day,tool,calls,result_tokens) VALUES(?1,?2,?3,?4,?5,?6,?7)")?;
        for ((day, tool), (calls, toks)) in &r.tools {
            st.execute(params![r.path, r.provider, r.project, day, tool, calls, toks])?;
        }
        let mut st = tx.prepare("INSERT OR REPLACE INTO audit_reads(file,project,day,path,reads,tokens) VALUES(?1,?2,?3,?4,?5,?6)")?;
        for ((day, path), (reads, toks)) in &r.reads {
            st.execute(params![r.path, r.project, day, path, reads, toks])?;
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO audit_files(path,provider,mtime,size,session,project) VALUES(?1,?2,?3,?4,?5,?6)",
        params![r.path, r.provider, r.mtime, r.size as i64, r.session, r.project],
    )?;
    tx.commit()
}

/// Index persisted `turn_end` events from Keystone threads for providers without local JSONL logs
/// (`antigravity`, `gemini`, `copilot`, `openrouter`, `ollama`). Skips `claude` and `codex` to avoid double-counting.
fn sync_keystone_turns(eng: &Engine) -> Result<(), String> {
    let mut known: HashMap<String, (i64, i64)> = HashMap::new();
    let mut rows_by_thread: HashMap<String, (String, String, i64, Vec<UsageRow>)> = HashMap::new();
    {
        let c = eng.store.conn();
        if let Ok(mut st) = c.prepare("SELECT path, mtime, size FROM audit_files WHERE path LIKE 'keystone://thread/%'") {
            if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))) {
                for (path, mtime, size) in rows.flatten() {
                    known.insert(path, (mtime, size));
                }
            }
        }
        let mut st = c
            .prepare(
                "SELECT t.id, t.seat, COALESCE(p.path, ''), e.seq, e.ts, e.data \
                 FROM events e \
                 JOIN threads t ON t.id = e.thread_id \
                 LEFT JOIN projects p ON p.id = t.project_id \
                 WHERE e.kind = 'turn_end' \
                 ORDER BY t.id, e.seq",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for (tid, tseat, proj, seq, ts, raw) in rows.flatten() {
            let Ok(v) = serde_json::from_str::<Value>(&raw) else { continue };
            let seat = v
                .get("seat")
                .and_then(|x| x.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(tseat.as_str())
                .trim()
                .to_ascii_lowercase();
            if seat.is_empty() || seat == "claude" || seat == "codex" {
                continue;
            }
            let u = &v["usage"];
            let inp = u.get("input").and_then(|x| x.as_i64()).unwrap_or(0).max(0);
            let cr = u.get("cache_read").and_then(|x| x.as_i64()).unwrap_or(0).max(0);
            let cw = u.get("cache_write").and_then(|x| x.as_i64()).unwrap_or(0).max(0);
            let out = u.get("output").and_then(|x| x.as_i64()).unwrap_or(0).max(0);
            if inp + cr + cw + out <= 0 {
                continue;
            }
            let model = v.get("model").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let ctx = v.get("ctx_tokens").and_then(|x| x.as_i64()).unwrap_or(inp + cr + cw + out);
            let day = day_from_unix(ts / 1000);
            let entry = rows_by_thread.entry(tid.clone()).or_insert_with(|| (seat.clone(), proj.clone(), 0, vec![]));
            entry.0 = seat;
            if entry.1.is_empty() && !proj.is_empty() {
                entry.1 = proj;
            }
            entry.2 = entry.2.max(ts);
            entry.3.push(UsageRow {
                key: format!("k:{}:{}", tid, seq),
                day,
                model,
                inp,
                cw,
                cw1h: 0,
                cr,
                out,
                reason: 0,
                ctx,
                side: false,
            });
        }
    }
    for (tid, (seat, proj, max_ts, usage)) in rows_by_thread {
        let vpath = format!("keystone://thread/{}", tid);
        let size = usage.len() as i64;
        if known.get(&vpath) == Some(&(max_ts, size)) {
            continue;
        }
        let r = FileResult {
            path: vpath,
            provider: seat,
            mtime: max_ts,
            size: usage.len() as u64,
            session: tid,
            project: if proj.is_empty() { "General".into() } else { proj },
            usage,
            ..Default::default()
        };
        store_result(eng, &r).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Ingest new or changed log files. Returns false if a scan is already running.
pub fn start_scan(eng: &Arc<Engine>) -> bool {
    if eng.audit.running.swap(true, Ordering::SeqCst) {
        return false;
    }
    {
        let mut st = eng.audit.status.lock().unwrap_or_else(|p| p.into_inner());
        *st = ScanStatus { running: true, started_at: now_ms(), ..Default::default() };
    }
    let eng = eng.clone();
    std::thread::spawn(move || {
        let err = scan(&eng).err().unwrap_or_default();
        let mut st = eng.audit.status.lock().unwrap_or_else(|p| p.into_inner());
        st.running = false;
        st.finished_at = now_ms();
        st.error = err;
        eng.audit.running.store(false, Ordering::SeqCst);
        let _ = eng.store.set_setting("audit.last_scan", &now_ms().to_string());
    });
    true
}

pub fn scan_blocking(eng: &Arc<Engine>) -> Result<(), String> {
    if eng.audit.running.swap(true, Ordering::SeqCst) {
        return Err("A scan is already running".into());
    }
    let r = scan(eng);
    eng.audit.running.store(false, Ordering::SeqCst);
    let _ = eng.store.set_setting("audit.last_scan", &now_ms().to_string());
    r
}

fn scan(eng: &Arc<Engine>) -> Result<(), String> {
    let mut known: HashMap<String, (i64, i64)> = HashMap::new();
    {
        let c = eng.store.conn();
        let mut st = c.prepare("SELECT path, mtime, size FROM audit_files").map_err(|e| e.to_string())?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))).map_err(|e| e.to_string())?;
        for (path, mtime, size) in rows.flatten() {
            known.insert(path, (mtime, size));
        }
    }
    let mut work: Vec<(PathBuf, &'static str, i64, u64)> = vec![];
    for (path, provider) in discover() {
        let Ok(md) = std::fs::metadata(&path) else { continue };
        let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        let key = path.to_string_lossy().to_string();
        if known.get(&key) == Some(&(mtime, md.len() as i64)) {
            continue;
        }
        work.push((path, provider, mtime, md.len()));
    }
    // Biggest first so workers stay evenly loaded.
    work.sort_by_key(|w| std::cmp::Reverse(w.3));
    {
        let mut st = eng.audit.status.lock().unwrap_or_else(|p| p.into_inner());
        st.files_total = work.len();
        st.bytes_total = work.iter().map(|w| w.3).sum();
    }
    if work.is_empty() {
        return sync_keystone_turns(eng);
    }
    let queue = Arc::new(Mutex::new(work));
    let (tx, rx) = mpsc::channel::<FileResult>();
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
    let mut handles = vec![];
    for _ in 0..workers {
        let queue = queue.clone();
        let tx = tx.clone();
        handles.push(std::thread::spawn(move || loop {
            let job = queue.lock().unwrap_or_else(|p| p.into_inner()).pop();
            let Some((path, provider, mtime, size)) = job else { break };
            let fallback_day = day_from_unix(mtime);
            let mut r = if provider == "claude" { parse_claude(&path, &fallback_day) } else { parse_codex(&path, &fallback_day) };
            r.path = path.to_string_lossy().to_string();
            r.mtime = mtime;
            r.size = size;
            if tx.send(r).is_err() {
                break;
            }
        }));
    }
    drop(tx);
    let mut first_err = String::new();
    for r in rx {
        if r.provider == "codex" {
            if let Some(rl) = &r.latest_limits {
                let at_ms = r.mtime.saturating_mul(1000);
                let prev_at = eng
                    .store
                    .get_setting("limits.codex")
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v.get("at").and_then(|x| x.as_i64()))
                    .unwrap_or(0);
                if at_ms > prev_at {
                    let _ = eng.store.set_setting("limits.codex", &json!({ "at": at_ms, "info": rl }).to_string());
                }
            }
        }
        if let Err(e) = store_result(eng, &r) {
            if first_err.is_empty() {
                first_err = format!("{}: {}", basename(&r.path), e);
            }
        }
        let mut st = eng.audit.status.lock().unwrap_or_else(|p| p.into_inner());
        st.files_done += 1;
        st.bytes_done += r.size;
    }
    for h in handles {
        let _ = h.join();
    }
    if let Err(e) = sync_keystone_turns(eng) {
        if first_err.is_empty() {
            first_err = e;
        }
    }
    if first_err.is_empty() {
        Ok(())
    } else {
        Err(first_err)
    }
}

// ---------------------------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------------------------

fn tok_from(r: &rusqlite::Row, at: usize, is_claude: bool) -> rusqlite::Result<Tok> {
    let reason: i64 = r.get(at + 4)?;
    Ok(Tok {
        inp: r.get(at)?,
        cw: r.get(at + 1)?,
        cr: r.get(at + 2)?,
        out: r.get(at + 3)?,
        cw1h: if is_claude { reason } else { 0 },
        requests: r.get(at + 5)?,
    })
}

const SUMS: &str = "COALESCE(SUM(inp),0), COALESCE(SUM(cw),0), COALESCE(SUM(cr),0), COALESCE(SUM(outp),0), COALESCE(SUM(reason),0), COUNT(*)";

fn top_tier(model: &str) -> bool {
    let m = model.to_lowercase();
    m.contains("opus") || m.contains("fable") || m.contains("mythos") || m.contains("astra")
}

/// Build the audit report for the last `days` days. `provider` is "all" or any seat id.
pub fn report(eng: &Engine, days: i64, provider: &str) -> Value {
    let prices = load_prices(eng);
    let live = crate::pricing::load_live_catalog(&eng.store);
    let cutoff = days_ago(days.max(1) - 1);
    let pf = match provider {
        "claude" | "codex" | "antigravity" | "gemini" | "copilot" | "openrouter" | "ollama" => provider,
        _ => "",
    };
    let c = eng.store.conn();
    let filter = "day >= ?1 AND (?2 = '' OR provider = ?2)";

    // --- by model ---
    let mut total = Acc::default();
    let mut by_provider: HashMap<String, Acc> = HashMap::new();
    let mut models: Vec<(String, String, Tok, Option<f64>)> = vec![];
    let mut top_weight = 0.0;
    let mut top_cost = 0.0;
    if let Ok(mut st) = c.prepare(&format!("SELECT provider, model, {} FROM audit_usage WHERE {} GROUP BY provider, model", SUMS, filter)) {
        let rows = st.query_map(params![cutoff, pf], |r| {
            let prov: String = r.get(0)?;
            let model: String = r.get(1)?;
            let t = tok_from(r, 2, prov == "claude")?;
            Ok((prov, model, t))
        });
        if let Ok(rows) = rows {
            for (prov, model, t) in rows.flatten() {
                total.add(&t, &prices, &live, &prov, &model);
                by_provider.entry(prov.clone()).or_default().add(&t, &prices, &live, &prov, &model);
                if top_tier(&model) {
                    top_weight += t.weight();
                    top_cost += t.cost(&prices, &live, &prov, &model).unwrap_or(0.0);
                }
                let cost = t.cost(&prices, &live, &prov, &model);
                models.push((prov, model, t, cost));
            }
        }
    }
    models.sort_by(|a, b| b.2.weight().partial_cmp(&a.2.weight()).unwrap_or(std::cmp::Ordering::Equal));
    let all_priced = total.unpriced_weight < total.tok.weight() * 0.01 + 1.0;
    let metric = if all_priced && total.cost > 0.0 { "cost" } else { "weight" };
    let val = |t: &Tok, prov: &str, model: &str| -> f64 {
        if metric == "cost" {
            t.cost(&prices, &live, prov, model).unwrap_or(0.0)
        } else {
            t.weight()
        }
    };

    // --- by day × model ---
    let mut day_rows: Vec<Value> = vec![];
    if let Ok(mut st) = c.prepare(&format!("SELECT day, provider, model, {} FROM audit_usage WHERE {} GROUP BY day, provider, model ORDER BY day", SUMS, filter)) {
        let rows = st.query_map(params![cutoff, pf], |r| {
            let prov: String = r.get(1)?;
            let is_c = prov == "claude";
            Ok((r.get::<_, String>(0)?, prov, r.get::<_, String>(2)?, tok_from(r, 3, is_c)?))
        });
        if let Ok(rows) = rows {
            for (day, prov, model, t) in rows.flatten() {
                day_rows.push(json!({ "day": day, "model": model, "value": val(&t, &prov, &model), "total": t.total(), "requests": t.requests }));
            }
        }
    }

    // --- by project ---
    let mut projects: HashMap<String, (Acc, f64)> = HashMap::new();
    if let Ok(mut st) = c.prepare(&format!("SELECT project, provider, model, {} FROM audit_usage WHERE {} GROUP BY project, provider, model", SUMS, filter)) {
        let rows = st.query_map(params![cutoff, pf], |r| {
            let prov: String = r.get(1)?;
            let is_c = prov == "claude";
            Ok((r.get::<_, String>(0)?, prov, r.get::<_, String>(2)?, tok_from(r, 3, is_c)?))
        });
        if let Ok(rows) = rows {
            for (project, prov, model, t) in rows.flatten() {
                let e = projects.entry(project).or_default();
                e.0.add(&t, &prices, &live, &prov, &model);
                e.1 += val(&t, &prov, &model);
            }
        }
    }
    let mut project_list: Vec<Value> = projects
        .into_iter()
        .map(|(path, (acc, v))| {
            let mut j = acc.json();
            j["project"] = json!(basename(&path));
            j["path"] = json!(path);
            j["value"] = json!(v);
            j
        })
        .collect();
    project_list.sort_by(|a, b| b["value"].as_f64().partial_cmp(&a["value"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
    project_list.truncate(12);

    // --- sessions ---
    struct Sess {
        provider: String,
        project: String,
        acc: Acc,
        value: f64,
        peak_ctx: i64,
        first: String,
        last: String,
        model: String,
        model_w: f64,
    }
    let mut sessions: HashMap<String, Sess> = HashMap::new();
    if let Ok(mut st) = c.prepare(&format!(
        "SELECT session, provider, project, model, {}, MAX(ctx), MIN(day), MAX(day) FROM audit_usage WHERE {} AND side = 0 GROUP BY session, provider, project, model",
        SUMS, filter
    )) {
        let rows = st.query_map(params![cutoff, pf], |r| {
            let prov: String = r.get(1)?;
            let t = tok_from(r, 4, prov == "claude")?;
            Ok((r.get::<_, String>(0)?, prov, r.get::<_, String>(2)?, r.get::<_, String>(3)?, t, r.get::<_, i64>(10)?, r.get::<_, String>(11)?, r.get::<_, String>(12)?))
        });
        if let Ok(rows) = rows {
            for (session, prov, project, model, t, peak, first, last) in rows.flatten() {
                let e = sessions.entry(session).or_insert_with(|| Sess {
                    provider: prov.clone(),
                    project: project.clone(),
                    acc: Acc::default(),
                    value: 0.0,
                    peak_ctx: 0,
                    first: first.clone(),
                    last: last.clone(),
                    model: String::new(),
                    model_w: -1.0,
                });
                e.acc.add(&t, &prices, &live, &prov, &model);
                e.value += val(&t, &prov, &model);
                e.peak_ctx = e.peak_ctx.max(peak);
                if first < e.first {
                    e.first = first;
                }
                if last > e.last {
                    e.last = last;
                }
                if t.weight() > e.model_w {
                    e.model_w = t.weight();
                    e.model = model;
                }
            }
        }
    }
    let session_count = sessions.len();
    let marathon_cut = 150;
    let mut marathon_value = 0.0;
    let mut marathon_n = 0;
    let mut all_value = 0.0;
    let mut cache_break_sessions = 0usize;
    let mut cache_break_value = 0.0f64;
    let mut cliff_sessions = 0usize;
    let mut cliff_examples: Vec<String> = vec![];
    for s in sessions.values() {
        all_value += s.value;
        if s.acc.tok.requests >= marathon_cut {
            marathon_value += s.value;
            marathon_n += 1;
        }
        let s_denom = s.acc.tok.inp + s.acc.tok.cw + s.acc.tok.cr;
        if s.acc.tok.requests >= 3 && s_denom >= 5_000 {
            let s_hit = s.acc.tok.cr as f64 / (s_denom as f64);
            if s_hit < 0.80 {
                cache_break_sessions += 1;
                cache_break_value += s.value;
            }
        }
        if let Some((cliff, _, _)) = crate::runner::model_surcharge_cliff(&s.model) {
            if s.peak_ctx >= cliff {
                cliff_sessions += 1;
                if cliff_examples.len() < 3 && !cliff_examples.iter().any(|x| x == &s.model) {
                    cliff_examples.push(s.model.clone());
                }
            }
        }
    }
    let mut sess_list: Vec<(&String, &Sess)> = sessions.iter().collect();
    sess_list.sort_by(|a, b| b.1.value.partial_cmp(&a.1.value).unwrap_or(std::cmp::Ordering::Equal));
    let session_json: Vec<Value> = sess_list
        .iter()
        .take(12)
        .map(|(id, s)| {
            let mut j = s.acc.json();
            j["session"] = json!(id);
            j["provider"] = json!(s.provider);
            j["project"] = json!(basename(&s.project));
            j["value"] = json!(s.value);
            j["peak_ctx"] = json!(s.peak_ctx);
            j["first"] = json!(s.first);
            j["last"] = json!(s.last);
            j["model"] = json!(s.model);
            j
        })
        .collect();

    // --- tools ---
    let mut tools: Vec<Value> = vec![];
    let mut tool_tokens_total = 0i64;
    if let Ok(mut st) = c.prepare(&format!(
        "SELECT provider, tool, SUM(calls), SUM(result_tokens) FROM audit_tools WHERE {} GROUP BY provider, tool ORDER BY SUM(result_tokens) DESC",
        filter
    )) {
        let rows = st.query_map(params![cutoff, pf], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)));
        if let Ok(rows) = rows {
            for (prov, tool, calls, toks) in rows.flatten() {
                tool_tokens_total += toks;
                if tools.len() < 12 {
                    tools.push(json!({ "provider": prov, "tool": tool, "calls": calls, "result_tokens": toks, "avg": if calls > 0 { toks / calls } else { 0 } }));
                }
            }
        }
    }

    // --- file reads ---
    let mut reads: Vec<Value> = vec![];
    let mut reread_tokens = 0i64;
    if let Ok(mut st) = c.prepare(
        "SELECT path, SUM(reads), SUM(tokens) FROM audit_reads WHERE day >= ?1 GROUP BY path ORDER BY SUM(tokens) DESC LIMIT 200",
    ) {
        if pf != "codex" {
            let rows = st.query_map(params![cutoff], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)));
            if let Ok(rows) = rows {
                for (path, n, toks) in rows.flatten() {
                    if n > 1 {
                        reread_tokens += toks - toks / n;
                    }
                    if reads.len() < 12 {
                        reads.push(json!({ "path": path, "name": basename(&path), "reads": n, "tokens": toks }));
                    }
                }
            }
        }
    }

    // --- subagents ---
    let side_tok: i64 = c
        .query_row(&format!("SELECT COALESCE(SUM(inp+cw+cr+outp),0) FROM audit_usage WHERE {} AND side = 1", filter), params![cutoff, pf], |r| r.get(0))
        .unwrap_or(0);
    let files: i64 = c.query_row("SELECT COUNT(*) FROM audit_files", [], |r| r.get(0)).unwrap_or(0);
    drop(c);

    // --- insights ---
    let mut insights: Vec<Value> = vec![];
    let t = &total.tok;
    let tw = t.weight().max(1.0);
    let metric_word = if metric == "cost" { "spend" } else { "weighted tokens" };
    if t.requests > 0 {
        let share = if metric == "cost" && total.cost > 0.0 { top_cost / total.cost } else { top_weight / tw };
        if share > 0.5 {
            insights.push(json!({
                "id": "tiering", "level": "high",
                "title": format!("{:.0}% of {} ran on top-tier models", share * 100.0, metric_word),
                "detail": "Routine edits, searches and shell commands rarely need the largest model. Smart Tier starts new threads on the lightest model that fits the request and only steps up when the work calls for it.",
                "action": "Use Smart Tier for new threads",
            }));
        }
        if session_count > 0 && marathon_n > 0 && all_value > 0.0 {
            insights.push(json!({
                "id": "marathon", "level": if marathon_value / all_value > 0.4 { "high" } else { "medium" },
                "title": format!("{} long sessions account for {:.0}% of {}", marathon_n, marathon_value / all_value * 100.0, metric_word),
                "detail": format!("Each request re-sends the whole conversation. Even at a high cache-hit rate, a session past {} requests re-bills its context hundreds of times. Hand off to a fresh thread when the budget meter turns amber.", marathon_cut),
                "action": "Hand off at the amber mark",
            }));
        }
        let denom = (t.inp + t.cw + t.cr).max(1) as f64;
        let hit = t.cr as f64 / denom;
        let churn = t.cw as f64 / ((t.cw + t.cr).max(1) as f64);
        if hit < 0.8 {
            let extra = if cache_break_sessions > 0 {
                format!(" ({} multi-turn {} fell below 80%)", cache_break_sessions, if cache_break_sessions == 1 { "session" } else { "sessions" })
            } else {
                String::new()
            };
            insights.push(json!({
                "id": "cache-low", "level": "high",
                "title": format!("Cache hit rate is {:.0}%{}", hit * 100.0, extra),
                "detail": "Healthy agent sessions sit above 84–94% (below 80% means something is breaking the prefix). Common causes: switching model or reasoning effort mid-thread, mutating tools or instruction files mid-session, or 5+ minute idle pauses on API keys.",
                "action": "Keep model & effort stable per thread; set Claude prompt cache TTL to 1h for API keys",
            }));
        } else if churn > 0.12 {
            insights.push(json!({
                "id": "cache-churn", "level": "medium",
                "title": format!("{:.0}% of cached tokens were written rather than read", churn * 100.0),
                "detail": "Cache writes cost 1.25×–2× plain input (25×–50× a read). A high write share points to many short sessions, frequent model/effort switches, or sessions resumed after the 5-minute TTL expired.",
                "action": "Batch related work into one thread; enable 1h cache TTL if pauses exceed 5 minutes",
            }));
        } else {
            insights.push(json!({
                "id": "cache-ok", "level": "good",
                "title": format!("Prompt caching is working: {:.1}% hit rate", hit * 100.0),
                "detail": "Don't try to fix this. The remaining spend comes from how much context is carried and which model carries it.",
                "action": "",
            }));
        }
        if hit >= 0.8 && cache_break_sessions > 0 {
            let share_str = if all_value > 0.0 {
                format!(" ({:.0}% of {})", cache_break_value / all_value * 100.0, metric_word)
            } else {
                String::new()
            };
            insights.push(json!({
                "id": "cache-breaks", "level": "medium",
                "title": format!("{} {} dropped below 80% cache hit rate{}", cache_break_sessions, if cache_break_sessions == 1 { "session" } else { "sessions" }, share_str),
                "detail": "Overall caching is healthy, but those specific multi-turn sessions re-billed uncached input — usually after a 5+ minute idle gap on an API key or a mid-thread model/effort/MCP change.",
                "action": "Use 1h Claude cache TTL for paused API-key threads and avoid mid-thread switches",
            }));
        }
        if cliff_sessions > 0 {
            let models_txt = if cliff_examples.is_empty() {
                "long-prompt surcharge models".to_string()
            } else {
                cliff_examples.join(", ")
            };
            insights.push(json!({
                "id": "long-prompt-cliff", "level": "high",
                "title": format!("{} {} crossed a 2×–5× long-prompt surcharge cliff", cliff_sessions, if cliff_sessions == 1 { "session" } else { "sessions" }),
                "detail": format!("Sessions on {} exceeded a discrete pricing cliff (Haiku 5.5 bills 5× >100k, Gemini 3.1 Pro & Grok 2× >200k, OpenAI GPT-5/6 2×/1.5× >272k). Keystone's auto-compact now caps strictly below each model's cliff.", models_txt),
                "action": "Keep Auto-compact enabled so threads compact before hitting surcharge cliffs",
            }));
        }
        if tool_tokens_total > 0 {
            if let Some(first) = tools.first() {
                insights.push(json!({
                    "id": "tools", "level": "medium",
                    "title": format!("Tool output injected about {} tokens into context", crate::util::fmt_tokens(tool_tokens_total)),
                    "detail": format!("The largest source is {} ({} tokens over {} calls). Every injected token is re-sent on each later request in that session. Filter noisy command output and read slices instead of whole files.",
                        first["tool"].as_str().unwrap_or(""), crate::util::fmt_tokens(first["result_tokens"].as_i64().unwrap_or(0)), first["calls"]),
                    "action": "Run noisy commands through `keystone run --`",
                }));
            }
        }
        if reread_tokens > 50_000 {
            insights.push(json!({
                "id": "rereads", "level": "medium",
                "title": format!("About {} tokens went to re-reading the same files", crate::util::fmt_tokens(reread_tokens)),
                "detail": "Files that agents open again and again are good candidates for a short note in memory or the project instructions, so the answer is already in context.",
                "action": "Save a memory note for the most re-read files",
            }));
        }
        if side_tok > 0 && (side_tok as f64) / (t.total().max(1) as f64) > 0.25 {
            insights.push(json!({
                "id": "subagents", "level": "medium",
                "title": format!("Subagents used {:.0}% of all tokens", side_tok as f64 / t.total().max(1) as f64 * 100.0),
                "detail": "Each subagent starts cold and pays for its own context. They pay off for wide searches, not for small lookups.",
                "action": "",
            }));
        }
    }

    let mut providers: Vec<Value> = by_provider
        .into_iter()
        .map(|(k, acc)| {
            let mut j = acc.json();
            j["provider"] = json!(k);
            j
        })
        .collect();
    providers.sort_by(|a, b| b["weight"].as_i64().cmp(&a["weight"].as_i64()));

    let mut totals = total.json();
    totals["sessions"] = json!(session_count);
    totals["subagent_tokens"] = json!(side_tok);
    totals["tool_result_tokens"] = json!(tool_tokens_total);
    totals["cache_break_sessions"] = json!(cache_break_sessions);
    totals["cliff_sessions"] = json!(cliff_sessions);

    json!({
        "days": days,
        "provider": if pf.is_empty() { "all" } else { pf },
        "from": cutoff,
        "metric": metric,
        "files": files,
        "totals": totals,
        "providers": providers,
        "models": models.iter().map(|(prov, model, t, cost)| {
            let mut j = t.json();
            j["provider"] = json!(prov);
            j["model"] = json!(model);
            j["cost"] = json!(cost);
            j["value"] = json!(val(t, prov, model));
            j["top_tier"] = json!(top_tier(model));
            j
        }).collect::<Vec<_>>(),
        "by_day": day_rows,
        "projects": project_list,
        "sessions": session_json,
        "tools": tools,
        "reads": reads,
        "insights": insights,
        "status": eng.audit.snapshot(),
        "last_scan": eng.store.get_setting("audit.last_scan").and_then(|s| s.parse::<i64>().ok()),
    })
}

fn is_scratch_or_worktree_path(path: &str, sessions: i64) -> bool {
    let lower = path.replace('\\', "/").to_lowercase();
    let name = basename(path).to_lowercase();
    if lower.contains("/.claude/worktrees/") || name.starts_with("scratch-") {
        return true;
    }
    let in_temp_root = lower.contains("/temp/")
        || lower.contains("/tmp/")
        || lower.contains("/appdata/local/temp")
        || lower.contains("/appdata/local/claude-data")
        || lower.contains("/scratch-workspaces/");
    // Keep heavily used real projects even if they live inside a scratch workspace.
    in_temp_root && sessions < 5
}

/// Project folders seen in agent logs, most-used first — offered as one-click projects.
pub fn known_projects(eng: &Engine) -> Vec<Value> {
    let c = eng.store.conn();
    let mut out = vec![];
    if let Ok(mut st) = c.prepare("SELECT project, COUNT(DISTINCT session), MAX(day) FROM audit_usage GROUP BY project ORDER BY MAX(day) DESC, COUNT(*) DESC LIMIT 100") {
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)));
        if let Ok(rows) = rows {
            for (path, sessions, last) in rows.flatten() {
                let p = Path::new(&path);
                if p.is_dir() {
                    let is_repo = p.join(".git").exists();
                    let is_scratch = is_scratch_or_worktree_path(&path, sessions);
                    out.push(json!({
                        "path": path,
                        "name": basename(&path),
                        "sessions": sessions,
                        "last": last,
                        "is_repo": is_repo,
                        "is_scratch": is_scratch,
                    }));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_classifier_keeps_real_and_heavily_used_projects() {
        assert!(!is_scratch_or_worktree_path(r"C:\Users\dev\Development\example-ide", 54));
        assert!(!is_scratch_or_worktree_path(r"C:\Users\dev\.gemini\antigravity\scratch\example-app", 92));
        assert!(!is_scratch_or_worktree_path(r"C:\Users\dev\AppData\Local\Claude-Data\scratch-workspaces\abc\keystone", 7));
        assert!(is_scratch_or_worktree_path(r"C:\Users\dev\AppData\Local\Claude-Data\scratch-2026-12-19-830518", 1));
        assert!(is_scratch_or_worktree_path(r"C:\Users\dev\AppData\Local\Temp\claude\setup", 1));
        assert!(is_scratch_or_worktree_path(r"C:\Users\dev\Development\example-ide\.claude\worktrees\exciting-chatelet", 1));
    }

    #[test]
    fn dotted_models_match_hyphenated_prices_and_live_fallback() {
        let prices = default_prices();
        let astra = Tok { inp: 26_700_000, cw: 11_900, cw1h: 0, cr: 1_840_000_000, out: 3_440_000, requests: 13_091 };
        let c = astra.cost(&prices, &[], "codex", "gpt-6.3-astra").expect("gpt-6.3-astra should match gpt-6-3-astra");
        assert!((c - 578.35).abs() < 0.05, "unexpected cost: {}", c);

        let sonnet = Tok { inp: 1_000_000, cw: 0, cw1h: 0, cr: 0, out: 1_000_000, requests: 1 };
        let sc = sonnet.cost(&prices, &[], "copilot", "claude-sonnet-5.5").expect("claude-sonnet-5.5 should match sonnet-5-5");
        assert!((sc - 12.0).abs() < 0.001, "unexpected sonnet cost: {}", sc);

        let live = vec![crate::pricing::LiveModelEntry {
            id: "openai/gpt-6.2-sol".into(),
            name: "GPT-6.2 Sol".into(),
            ctx: 200_000,
            input_per_m: 1.5,
            output_per_m: 6.0,
            cache_read_per_m: 0.15,
            cache_write_per_m: 0.0,
            supports_image_out: false,
            supports_tools: true,
        }];
        let lc = sonnet.cost(&prices, &live, "openrouter", "gpt-6.2-sol").expect("exact live slug fallback should match");
        assert!((lc - 7.5).abs() < 0.001, "unexpected live cost: {}", lc);
        assert_eq!(sonnet.cost(&prices, &live, "ollama", "qwen3:8b"), Some(0.0));
        assert!(sonnet.cost(&prices, &live, "codex", "codex-auto-review").is_none());
    }
}
