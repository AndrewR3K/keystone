//! Predicted Next Prompts — Codex-style, ultra-cheap, high-precision ghost-text prediction.
//!
//! Designed for scale and minimal token overhead:
//! - **Tight context budget (~550–800 input tokens, <= 44 output tokens):** packs only the last
//!   exchange (tail-weighted assistant reply), last 3 tool outcomes, compact git status, active
//!   editor/browser signals, and 5–6 short recent user prompts for personal phrasing calibration.
//! - **Multi-tier routing (fastest & cheapest first):**
//!   0. Deterministic zero-token fast path (<2 ms, $0) for unambiguous structural signals
//!      (pinned browser comments, severe context overflow -> `/handoff`, or `heuristic` mode).
//!   1. Direct ultra-fast HTTP APIs (~200–450 ms, ~$0.00008–$0.00015/call, zero thinking tokens):
//!      Gemini (`gemini-2.5-flash-lite` w/ `thinkingBudget: 0`), OpenAI (`gpt-4.1-nano`), or
//!      OpenRouter (`google/gemini-2.5-flash-lite` w/ `reasoning.enabled: false`).
//!   2. Local Ollama HTTP ($0, ~150–400 ms on GPU, auto-selects smallest fast model <= 9B).
//!   3. Subscription Light CLI fallback ($0 marginal cost) via `runner::run_oneshot_text`.
//! - **Scale guards:** bounded 64-entry LRU cache keyed by `(thread_id, seq, file, comments)`,
//!   single-flight in-flight deduplication, global concurrency cap (max 2), and per-thread
//!   generation counters that discard stale results immediately when a new turn starts.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::store::{Project, Store, Thread};
use crate::util::{est_tokens, run_capture, truncate, which};
use crate::{memory, openrouter, runner, seats, tiering, voice, Engine};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub const DEFAULT_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4.1-nano";
pub const DEFAULT_OPENROUTER_MODEL: &str = "google/gemini-2.5-flash-lite";

const MAX_CACHE_ENTRIES: usize = 64;
const CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_CONCURRENT_CALLS: usize = 2;
const OLLAMA_PROBE_TTL: Duration = Duration::from_secs(60);

const SYSTEM_PROMPT: &str = "\
Predict the SINGLE next message the developer is most likely to type right now in this coding workstation.
Rules:
- Output ONLY the predicted user message on one plain line. No quotes, no markdown, no labels, no explanation.
- Match the developer's exact phrasing style, casing, and brevity shown in <user-style>.
- Ground the prediction in concrete unfinished actions: closing offers/questions, failing tests/builds, dirty git files, pinned UI comments, or the obvious next workflow step (e.g. build/test/verify/commit/push/review/fix).
- Keep it concise (typically 3 to 14 words, max 120 chars). You may suggest a Keystone slash command (`/deslop`, `/handoff`, `/babysit`, `/craft polish`, `/learn`) only when clearly fitting.
- Precision over recall: if there is no high-confidence next prompt (or you would only output generic filler like 'thanks', 'sounds good', 'continue', 'tell me more'), output exactly: NONE";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prediction {
    pub id: i64,
    pub thread_id: String,
    pub turn_seq: i64,
    pub text: String,
    pub provider: String,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_usd: f64,
    pub latency_ms: i64,
    pub cached: bool,
}

#[derive(Clone)]
struct CacheEntry {
    pred: Prediction,
    at: Instant,
}

struct OllamaCache {
    checked_at: Instant,
    model: Option<String>,
}

pub struct PredictHub {
    cache: Mutex<HashMap<String, CacheEntry>>,
    inflight: Mutex<HashSet<String>>,
    generations: Mutex<HashMap<String, u64>>,
    active: AtomicUsize,
    ollama_probe: Mutex<Option<OllamaCache>>,
    last_error: Mutex<String>,
}

impl Default for PredictHub {
    fn default() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            inflight: Mutex::new(HashSet::new()),
            generations: Mutex::new(HashMap::new()),
            active: AtomicUsize::new(0),
            ollama_probe: Mutex::new(None),
            last_error: Mutex::new(String::new()),
        }
    }
}

struct ActiveGuard<'a>(&'a AtomicUsize);
impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct InflightGuard<'a>(&'a Mutex<HashSet<String>>, String);
impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        lock(self.0).remove(&self.1);
    }
}

impl PredictHub {
    /// Bump a thread's generation counter and drop cached entries for it whenever a new turn begins.
    pub fn invalidate_thread(&self, thread_id: &str) {
        if thread_id.is_empty() {
            return;
        }
        {
            let mut g = lock(&self.generations);
            let next = g.get(thread_id).copied().unwrap_or(0).wrapping_add(1);
            g.insert(thread_id.to_string(), next);
            if g.len() > 256 {
                g.clear();
            }
        }
        let prefix = format!("{}|", thread_id);
        lock(&self.cache).retain(|k, _| !k.starts_with(&prefix));
    }

    fn current_gen(&self, thread_id: &str) -> u64 {
        lock(&self.generations).get(thread_id).copied().unwrap_or(0)
    }

    fn get_cached(&self, key: &str) -> Option<Prediction> {
        let mut c = lock(&self.cache);
        if let Some(ent) = c.get(key) {
            if ent.at.elapsed() <= CACHE_TTL {
                let mut p = ent.pred.clone();
                p.cached = true;
                return Some(p);
            }
            c.remove(key);
        }
        None
    }

    fn put_cached(&self, key: String, pred: Prediction) {
        let mut c = lock(&self.cache);
        if c.len() >= MAX_CACHE_ENTRIES {
            if let Some(oldest) = c.iter().min_by_key(|(_, v)| v.at).map(|(k, _)| k.clone()) {
                c.remove(&oldest);
            }
        }
        c.insert(key, CacheEntry { pred, at: Instant::now() });
    }

    /// Return any cached prediction for a thread at its latest seq (zero latency, zero tokens).
    pub fn latest_cached_for(&self, thread_id: &str, min_seq: i64) -> Option<Prediction> {
        let prefix = format!("{}|", thread_id);
        let c = lock(&self.cache);
        c.iter()
            .filter(|(k, v)| k.starts_with(&prefix) && v.at.elapsed() <= CACHE_TTL && v.pred.turn_seq >= min_seq)
            .max_by_key(|(_, v)| v.pred.turn_seq)
            .map(|(_, v)| {
                let mut p = v.pred.clone();
                p.cached = true;
                p
            })
    }

    fn probe_ollama_model(&self, store: &Store) -> Option<String> {
        {
            let g = lock(&self.ollama_probe);
            if let Some(ref cached) = *g {
                if cached.checked_at.elapsed() < OLLAMA_PROBE_TTL {
                    return cached.model.clone();
                }
            }
        }
        let base = seats::ollama_base(store);
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_millis(450)).build();
        let found = agent
            .get(&format!("{}/api/tags", base.trim_end_matches('/')))
            .call()
            .ok()
            .and_then(|r| r.into_json::<Value>().ok())
            .and_then(|v| pick_fastest_ollama_model(&v));
        *lock(&self.ollama_probe) = Some(OllamaCache {
            checked_at: Instant::now(),
            model: found.clone(),
        });
        found
    }
}

/// Prefer compact fast local models (1B–9B) over slow 32B/70B models for ghost-text prediction.
fn pick_fastest_ollama_model(tags_json: &Value) -> Option<String> {
    let models = tags_json.get("models").and_then(|x| x.as_array())?;
    let mut ranked: Vec<(i32, u64, String)> = vec![];
    for m in models {
        let name = m.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        // Skip embedding-only or vision-only models.
        if lower.contains("embed") || lower.contains("bge") || lower.contains("nomic") || lower.contains("mxbai") {
            continue;
        }
        let size = m.get("size").and_then(|x| x.as_u64()).unwrap_or(u64::MAX);
        let score = if lower.contains("1b") || lower.contains("2b") || lower.contains("3b") || lower.contains("4b") {
            0
        } else if lower.contains("7b") || lower.contains("8b") || lower.contains("9b") || lower.contains("mini") || lower.contains("flash") {
            1
        } else if size < 7_000_000_000 {
            2
        } else {
            3
        };
        ranked.push((score, size, name.to_string()));
    }
    ranked.sort_by_key(|(sc, sz, _)| (*sc, *sz));
    ranked.into_iter().next().map(|(_, _, n)| n)
}

pub fn enabled(eng: &Engine) -> bool {
    eng.setting_bool("predict.enabled", true)
}

pub fn configured_provider(eng: &Engine) -> String {
    eng.store
        .get_setting("predict.provider")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "auto".to_string())
}

pub fn configured_model(eng: &Engine) -> String {
    eng.store
        .get_setting("predict.model")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Build the ordered backend candidate chain. In `auto` mode, cascades automatically on transient errors/429s.
fn resolve_candidate_chain(eng: &Engine, preferred_seat: Option<&str>) -> Vec<(&'static str, String)> {
    let pref = configured_provider(eng);
    let custom_model = configured_model(eng);
    let pick_model = |default: &str| {
        if custom_model.is_empty() {
            default.to_string()
        } else {
            custom_model.clone()
        }
    };

    let has_gemini = voice::resolve_gemini_key(&eng.store).is_some();
    let has_openai = voice::resolve_openai_key(&eng.store).is_some();
    let has_openrouter = openrouter::resolve_key(&eng.store).is_some();
    let ollama_model = if matches!(pref.as_str(), "auto" | "ollama") {
        eng.predict.probe_ollama_model(&eng.store)
    } else {
        None
    };

    let pick_cli = || -> Option<String> {
        let seats = eng.seats(false);
        let seat = preferred_seat
            .and_then(|id| seats.iter().find(|s| s.id == id && s.installed && s.kind == "agent"))
            .or_else(|| seats.iter().find(|s| s.installed && s.kind == "agent"))?;
        let m = if !custom_model.is_empty() {
            custom_model.clone()
        } else {
            tiering::model_for(&eng.store, seat, "light")
                .or_else(|| tiering::model_for(&eng.store, seat, "standard"))
                .unwrap_or_else(|| "auto".into())
        };
        Some(format!("{}:{}", seat.id, m))
    };

    match pref.as_str() {
        "heuristic" => vec![("heuristic", "local-0tok".into())],
        "gemini" if has_gemini => vec![("gemini", pick_model(DEFAULT_GEMINI_MODEL))],
        "openai" if has_openai => vec![("openai", pick_model(DEFAULT_OPENAI_MODEL))],
        "openrouter" if has_openrouter => vec![("openrouter", pick_model(DEFAULT_OPENROUTER_MODEL))],
        "ollama" => match ollama_model {
            Some(m) => vec![("ollama", if custom_model.is_empty() { m } else { custom_model })],
            None => vec![("heuristic", "local-0tok".into())],
        },
        "cli" => match pick_cli() {
            Some(sm) => vec![("cli", sm)],
            None => vec![("heuristic", "local-0tok".into())],
        },
        _ => {
            let mut chain = vec![];
            if has_gemini {
                chain.push(("gemini", pick_model(DEFAULT_GEMINI_MODEL)));
            }
            if has_openai {
                chain.push(("openai", pick_model(DEFAULT_OPENAI_MODEL)));
            }
            if has_openrouter {
                chain.push(("openrouter", pick_model(DEFAULT_OPENROUTER_MODEL)));
            }
            if let Some(m) = ollama_model {
                chain.push(("ollama", if custom_model.is_empty() { m } else { custom_model.clone() }));
            }
            if let Some(sm) = pick_cli() {
                chain.push(("cli", sm));
            }
            if chain.is_empty() {
                chain.push(("heuristic", "local-0tok".into()));
            }
            chain
        }
    }
}

/// Resolve the primary provider + model that will serve predictions right now (without spending tokens).
pub fn resolve_backend(eng: &Engine, preferred_seat: Option<&str>) -> (&'static str, String) {
    resolve_candidate_chain(eng, preferred_seat)
        .into_iter()
        .next()
        .unwrap_or(("heuristic", "local-0tok".into()))
}

pub fn status(eng: &Engine) -> Value {
    let (active_provider, active_model) = resolve_backend(eng, None);
    let ollama_m = eng.predict.probe_ollama_model(&eng.store);
    let cli_ready = eng.seats(false).iter().any(|s| s.installed && s.kind == "agent");
    let last_error = lock(&eng.predict.last_error).clone();
    json!({
        "enabled": enabled(eng),
        "provider": configured_provider(eng),
        "model": configured_model(eng),
        "active_provider": active_provider,
        "active_model": active_model,
        "last_error": last_error,
        "available": {
            "gemini": voice::resolve_gemini_key(&eng.store).is_some(),
            "openai": voice::resolve_openai_key(&eng.store).is_some(),
            "openrouter": openrouter::resolve_key(&eng.store).is_some(),
            "ollama": ollama_m,
            "cli": cli_ready,
            "heuristic": true,
        },
        "stats": eng.store.prediction_stats(),
    })
}

/// Compact context pack assembled with strict byte/token ceilings (~550–800 tokens total).
#[derive(Debug, Clone)]
pub struct ContextPack {
    pub prompt: String,
    pub last_user: String,
    pub last_assistant: String,
    pub last_tool_failed: Option<String>,
    pub git_dirty: bool,
    pub browser_comments_count: usize,
    pub first_browser_comment: String,
    pub over_budget: bool,
    pub est_input_tokens: i64,
}

fn tail_weighted(text: &str, head_max: usize, tail_max: usize) -> String {
    let clean = text.trim();
    if clean.len() <= head_max + tail_max + 24 {
        return clean.to_string();
    }
    let head = truncate(clean, head_max);
    let mut start = clean.len().saturating_sub(tail_max);
    while start < clean.len() && !clean.is_char_boundary(start) {
        start += 1;
    }
    format!("{}\n[…]\n{}", head.trim_end(), clean[start..].trim_start())
}

fn compact_git_status(project_path: &str) -> (String, bool) {
    if project_path.is_empty() || !Path::new(project_path).is_dir() {
        return (String::new(), false);
    }
    let Some(git_bin) = which("git") else { return (String::new(), false) };
    let Some(out) = run_capture(&git_bin, &["status", "--short", "--branch"], Some(Path::new(project_path)), Duration::from_millis(1200)) else {
        return (String::new(), false);
    };
    let lines: Vec<&str> = out.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return (String::new(), false);
    }
    let dirty = lines.len() > 1;
    let shown: Vec<&str> = lines.iter().copied().take(9).collect();
    let mut s = shown.join("\n");
    if lines.len() > 9 {
        s.push_str(&format!("\n(+{} more files)", lines.len() - 9));
    }
    (s, dirty)
}

pub fn build_context_pack(
    eng: &Engine,
    thread: &Thread,
    project: Option<&Project>,
    active_file: &str,
) -> ContextPack {
    let events = eng.store.events_after(&thread.id, 0);
    let mut users: Vec<String> = vec![];
    let mut assistants: Vec<String> = vec![];
    let mut recent_tools: Vec<(String, String, String)> = vec![];

    for ev in &events {
        match ev.kind.as_str() {
            "user" => {
                if ev.data.get("handoff").and_then(|x| x.as_bool()).unwrap_or(false) {
                    continue;
                }
                let txt = ev.data.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
                if !txt.is_empty() && !memory::looks_like_secret(txt) {
                    users.push(txt.to_string());
                    recent_tools.clear();
                }
            }
            "text" => {
                let txt = ev.data.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
                if !txt.is_empty() && !memory::looks_like_secret(txt) {
                    assistants.push(txt.to_string());
                }
            }
            "tool" => {
                let status = ev.data.get("status").and_then(|x| x.as_str()).unwrap_or("");
                if matches!(status, "ok" | "error") {
                    let name = ev.data.get("name").and_then(|x| x.as_str()).unwrap_or("tool").to_string();
                    let summary = ev.data.get("summary").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    recent_tools.push((name, status.to_string(), truncate(summary.trim(), 90)));
                }
            }
            _ => {}
        }
    }

    let last_user = users.last().cloned().unwrap_or_default();
    let prev_user = if users.len() >= 2 { users[users.len() - 2].clone() } else { String::new() };
    let last_assistant = assistants.last().cloned().unwrap_or_default();
    let tail_tools: Vec<(String, String, String)> = recent_tools.into_iter().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect();
    let last_tool_failed = tail_tools
        .last()
        .filter(|(_, st, _)| st == "error")
        .map(|(n, _, sum)| if sum.is_empty() { n.clone() } else { format!("{} ({})", n, sum) });

    let proj_path = if !thread.worktree_path.is_empty() && Path::new(&thread.worktree_path).is_dir() {
        thread.worktree_path.as_str()
    } else {
        project.map(|p| p.path.as_str()).unwrap_or("")
    };
    let (git_status, git_dirty) = compact_git_status(proj_path);

    let comments_v = eng.browser.list_comments("");
    let browser_comments_count = comments_v.get("count").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
    let first_browser_comment = comments_v
        .get("comments")
        .and_then(|x| x.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("note"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let ctx_win = if thread.ctx_window > 0 { thread.ctx_window } else { 200_000 };
    let soft_ctx = eng.setting_i64("budget.ctx", 120_000).min((ctx_win as f64 * 0.85) as i64);
    let over_budget = (thread.ctx_tokens >= soft_ctx && thread.turns >= 10) || thread.turns >= 45;

    // Personal style calibration: user's recent short prompts + accepted predictions.
    let mut style_samples = eng.store.recent_user_prompts(&thread.project_id, &thread.id, 5);
    for acc in eng.store.recent_accepted_predictions(&thread.project_id, 3) {
        if !style_samples.iter().any(|x| x.eq_ignore_ascii_case(&acc)) {
            style_samples.push(acc);
        }
    }
    style_samples.truncate(6);

    let mut prompt = String::with_capacity(2400);
    if !style_samples.is_empty() {
        prompt.push_str("<user-style>\n");
        for s in &style_samples {
            prompt.push_str("- ");
            prompt.push_str(&truncate(s, 120));
            prompt.push('\n');
        }
        prompt.push_str("</user-style>\n");
    }

    prompt.push_str("<workspace>\n");
    if let Some(p) = project {
        prompt.push_str(&format!("project: {}\n", p.name));
    }
    if !active_file.trim().is_empty() {
        prompt.push_str(&format!("open_file: {}\n", truncate(active_file.trim(), 120)));
    }
    if !git_status.is_empty() {
        prompt.push_str("git:\n");
        prompt.push_str(&git_status);
        prompt.push('\n');
    }
    if browser_comments_count > 0 {
        prompt.push_str(&format!(
            "pinned_browser_comments: {} (top: {})\n",
            browser_comments_count,
            truncate(&first_browser_comment, 100)
        ));
    }
    if over_budget {
        prompt.push_str(&format!("context_warning: {} / {} tokens ({} turns)\n", thread.ctx_tokens, ctx_win, thread.turns));
    }
    prompt.push_str("</workspace>\n");

    if !tail_tools.is_empty() {
        prompt.push_str("<recent-tools>\n");
        for (name, st, sum) in &tail_tools {
            prompt.push_str(&format!("- {} [{}]: {}\n", name, st, sum));
        }
        prompt.push_str("</recent-tools>\n");
    }

    prompt.push_str("<conversation>\n");
    if !prev_user.is_empty() {
        prompt.push_str(&format!("Earlier user: {}\n", truncate(&prev_user, 180)));
    }
    if !last_user.is_empty() {
        prompt.push_str(&format!("Last user: {}\n", truncate(&last_user, 360)));
    }
    if !last_assistant.is_empty() {
        prompt.push_str("Last assistant:\n");
        prompt.push_str(&tail_weighted(&last_assistant, 240, 1100));
        prompt.push('\n');
    }
    prompt.push_str("</conversation>\nNext user message:");

    let est_input_tokens = est_tokens(SYSTEM_PROMPT.len() + prompt.len());
    ContextPack {
        prompt,
        last_user,
        last_assistant,
        last_tool_failed,
        git_dirty,
        browser_comments_count,
        first_browser_comment,
        over_budget,
        est_input_tokens,
    }
}

/// Zero-token deterministic fast path.
/// When `strict_only` is true (default before an LLM call), only fires on unmistakable structural
/// workspace triggers so the fast LLM handles natural phrasing. When `strict_only` is false
/// (`heuristic` mode / offline fallback), also extracts closing offers & build/git next steps.
pub fn try_heuristic_predict(ctx: &ContextPack, strict_only: bool) -> Option<String> {
    if ctx.browser_comments_count > 0 {
        if ctx.browser_comments_count == 1 && !ctx.first_browser_comment.is_empty() {
            return Some(format!("Fix the pinned browser comment: {}", truncate(&ctx.first_browser_comment, 80)));
        }
        return Some(format!("Fix the {} pinned browser UI comments", ctx.browser_comments_count));
    }
    if ctx.over_budget && !ctx.last_assistant.to_ascii_lowercase().contains("compact") {
        return Some("/compact".into());
    }
    if strict_only {
        return None;
    }

    // Look at the closing 260 chars of the assistant reply for a direct single-action offer.
    let tail = {
        let s = ctx.last_assistant.trim();
        if s.len() > 260 {
            let mut idx = s.len() - 260;
            while idx < s.len() && !s.is_char_boundary(idx) {
                idx += 1;
            }
            &s[idx..]
        } else {
            s
        }
    };
    static OFFER_RE: OnceLock<Regex> = OnceLock::new();
    let offer_re = OFFER_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:would you like me to|want me to|should i|shall i)\s+([^?.!\n]{6,85})\?").unwrap()
    });
    if let Some(cap) = offer_re.captures(tail) {
        let action = cap[1].trim().trim_end_matches(" now").trim_end_matches(" right now");
        if !action.contains(" or ") && !action.is_empty() {
            return Some(format!("yes, {}", action));
        }
    }

    if let Some(ref fail) = ctx.last_tool_failed {
        let low = fail.to_ascii_lowercase();
        if low == "bash" || low == "shell" || low == "run_command" || low == "run_shell_command" {
            return Some("fix the failing command".into());
        }
        return Some(format!("fix the failing {}", truncate(fail, 64)));
    }
    if ctx.git_dirty {
        let low = ctx.last_assistant.to_ascii_lowercase();
        if low.contains("passed") || low.contains("deployed") || low.contains("fixed") {
            return Some("commit and push these changes".into());
        }
    }
    None
}

/// Clean & quality-gate raw model output so ghost text is crisp, single-line, and never generic fluff.
pub fn clean_prediction(raw: &str, last_user: &str) -> Option<String> {
    let mut s = raw.trim().to_string();
    // Drop fenced code wrappers if a model wrapped its line.
    if s.starts_with("```") {
        s = s
            .lines()
            .filter(|l| !l.trim().starts_with("```"))
            .collect::<Vec<_>>()
            .join(" ");
    }
    // Take first non-empty line only.
    s = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();

    // Strip common model prefixes/quotes.
    for prefix in [
        "Next user message:",
        "Predicted prompt:",
        "Prediction:",
        "User:",
        "Prompt:",
        "- ",
        "* ",
        "> ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_string();
        }
    }
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
        || (s.starts_with('`') && s.ends_with('`') && s.len() >= 2)
    {
        s = s[1..s.len() - 1].trim().to_string();
    }
    // Collapse internal whitespace.
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.len() < 3 || s.len() > 160 {
        return None;
    }

    let low = s.to_ascii_lowercase();
    let trimmed_punct = low.trim_end_matches(['.', '!', '?']);
    if matches!(
        trimmed_punct,
        "none"
            | "null"
            | "n/a"
            | "nothing"
            | "no"
            | "ok"
            | "okay"
            | "thanks"
            | "thank you"
            | "great"
            | "nice"
            | "cool"
            | "awesome"
            | "sounds good"
            | "looks good"
            | "got it"
            | "continue"
            | "tell me more"
            | "explain more"
    ) {
        return None;
    }
    if low.starts_with("none ") || low.starts_with("no prediction") || low.starts_with("i cannot") || low.starts_with("i can't") {
        return None;
    }
    // Never echo back the exact prompt the user just sent.
    if !last_user.is_empty() && s.eq_ignore_ascii_case(last_user.trim()) {
        return None;
    }
    Some(s)
}

pub fn estimate_cost_usd(provider: &str, model: &str, tok_in: i64, tok_out: i64) -> f64 {
    if matches!(provider, "ollama" | "cli" | "heuristic") {
        return 0.0;
    }
    let ml = model.to_ascii_lowercase();
    let (pin, pout) = if ml.contains("3.5-flash-lite") {
        (0.30, 2.50)
    } else if ml.contains("flash-lite") || ml.contains("nano") {
        (0.10, 0.40)
    } else if ml.contains("flash") || ml.contains("mini") {
        (0.25, 1.00)
    } else if ml.contains("haiku") {
        (0.80, 4.00)
    } else {
        (0.15, 0.60)
    };
    ((tok_in as f64) * pin + (tok_out as f64) * pout) / 1_000_000.0
}

fn ureq_err_msg(err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            let clean = body.split_whitespace().collect::<Vec<_>>().join(" ");
            if clean.is_empty() {
                format!("HTTP {}", code)
            } else {
                format!("HTTP {}: {}", code, truncate(&clean, 160))
            }
        }
        ureq::Error::Transport(t) => format!("network: {}", t),
    }
}

fn call_gemini_once(key: &str, model: &str, prompt: &str, include_thinking: bool) -> Result<(String, i64, i64), (u16, String)> {
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent",
        model.trim()
    );
    let mut gen_cfg = json!({
        "maxOutputTokens": 48,
        "temperature": 0.2,
        "stopSequences": ["\n"]
    });
    if include_thinking {
        let ml = model.trim().to_ascii_lowercase();
        if ml.starts_with("gemini-3") {
            gen_cfg["thinkingConfig"] = json!({ "thinkingLevel": "MINIMAL" });
        } else if ml.starts_with("gemini-2.5") {
            gen_cfg["thinkingConfig"] = json!({ "thinkingBudget": 0 });
        }
    }
    let body = json!({
        "systemInstruction": { "parts": [{ "text": SYSTEM_PROMPT }] },
        "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
        "generationConfig": gen_cfg
    });
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(6)).build();
    let resp = agent
        .post(&url)
        .set("x-goog-api-key", key)
        .set("Content-Type", "application/json")
        .send_json(body)
        .map_err(|e| {
            let code = match &e {
                ureq::Error::Status(c, _) => *c,
                _ => 0,
            };
            (code, ureq_err_msg(e))
        })?;
    let v: Value = resp.into_json().map_err(|e| (0, e.to_string()))?;
    let text = v
        .pointer("/candidates/0/content/parts/0/text")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let tok_in = v.pointer("/usageMetadata/promptTokenCount").and_then(|x| x.as_i64()).unwrap_or(0);
    let tok_out = v.pointer("/usageMetadata/candidatesTokenCount").and_then(|x| x.as_i64()).unwrap_or(0);
    Ok((text, tok_in, tok_out))
}

fn call_gemini_http(key: &str, model: &str, prompt: &str) -> Result<(String, i64, i64, String), String> {
    match call_gemini_once(key, model, prompt, true) {
        Ok((t, i, o)) => Ok((t, i, o, model.trim().to_string())),
        Err((400, _)) => call_gemini_once(key, model, prompt, false)
            .map(|(t, i, o)| (t, i, o, model.trim().to_string()))
            .map_err(|(_, m)| m),
        Err((404, _)) if model.trim() == DEFAULT_GEMINI_MODEL => {
            let alt = "gemini-2.5-flash-lite";
            call_gemini_once(key, alt, prompt, true)
                .map(|(t, i, o)| (t, i, o, alt.to_string()))
                .map_err(|(_, m)| m)
        }
        Err((_, msg)) => Err(msg),
    }
}

fn call_openai_compat_http(
    url: &str,
    key: &str,
    model: &str,
    prompt: &str,
    is_openrouter: bool,
) -> Result<(String, i64, i64), String> {
    let mut body = json!({
        "model": model.trim(),
        "messages": [
            { "role": "system", "content": SYSTEM_PROMPT },
            { "role": "user", "content": prompt }
        ],
        "temperature": 0.2,
        "stop": ["\n"],
    });
    if is_openrouter {
        body["max_tokens"] = json!(48);
        body["reasoning"] = json!({ "enabled": false });
    } else {
        body["max_completion_tokens"] = json!(48);
    }
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(6)).build();
    let mut req = agent
        .post(url)
        .set("Authorization", &format!("Bearer {}", key))
        .set("Content-Type", "application/json");
    if is_openrouter {
        req = req.set("HTTP-Referer", "https://keystone.local").set("X-Title", "Keystone");
    }
    let resp = req.send_json(body).map_err(ureq_err_msg)?;
    let v: Value = resp.into_json().map_err(|e| e.to_string())?;
    let text = v
        .pointer("/choices/0/message/content")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let tok_in = v.pointer("/usage/prompt_tokens").and_then(|x| x.as_i64()).unwrap_or(0);
    let tok_out = v.pointer("/usage/completion_tokens").and_then(|x| x.as_i64()).unwrap_or(0);
    Ok((text, tok_in, tok_out))
}

fn call_ollama_http(base: &str, model: &str, prompt: &str) -> Result<(String, i64, i64), String> {
    let url = format!("{}/api/chat", base.trim_end_matches('/'));
    let body = json!({
        "model": model.trim(),
        "stream": false,
        "think": false,
        "messages": [
            { "role": "system", "content": SYSTEM_PROMPT },
            { "role": "user", "content": prompt }
        ],
        "options": {
            "num_predict": 48,
            "temperature": 0.2,
            "stop": ["\n"]
        }
    });
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
    let resp = agent
        .post(&url)
        .set("Content-Type", "application/json")
        .send_json(body)
        .map_err(ureq_err_msg)?;
    let v: Value = resp.into_json().map_err(|e| e.to_string())?;
    let text = v.pointer("/message/content").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let tok_in = v.get("prompt_eval_count").and_then(|x| x.as_i64()).unwrap_or(0);
    let tok_out = v.get("eval_count").and_then(|x| x.as_i64()).unwrap_or(0);
    Ok((text, tok_in, tok_out))
}

/// Predict the next user prompt for an idle thread (with LRU caching, single-flight dedup & fallback).
pub fn predict_for_thread(
    eng: &Arc<Engine>,
    thread_id: &str,
    active_file: &str,
    force: bool,
) -> Result<Option<Prediction>, String> {
    if !enabled(eng) && !force {
        return Ok(None);
    }
    let Some(thread) = eng.store.get_thread(thread_id) else {
        return Ok(None);
    };
    if thread.turns == 0 || eng.hub.is_running(thread_id) {
        return Ok(None);
    }

    let last_seq = eng.store.max_seq(thread_id);
    let comment_cnt = eng.browser.list_comments("").get("count").and_then(|x| x.as_u64()).unwrap_or(0);
    let cache_key = format!("{}|{}|{}|{}", thread_id, last_seq, active_file.trim(), comment_cnt);

    if !force {
        if let Some(hit) = eng.predict.get_cached(&cache_key) {
            return Ok(if hit.text.is_empty() { None } else { Some(hit) });
        }
    }

    // Single-flight dedup + global concurrency cap.
    {
        let mut inf = lock(&eng.predict.inflight);
        if !inf.insert(cache_key.clone()) {
            return Ok(None);
        }
    }
    let _inf_guard = InflightGuard(&eng.predict.inflight, cache_key.clone());

    let prev_active = eng.predict.active.fetch_add(1, Ordering::SeqCst);
    let _act_guard = ActiveGuard(&eng.predict.active);
    if prev_active >= MAX_CONCURRENT_CALLS && !force {
        return Ok(None);
    }

    let gen_start = eng.predict.current_gen(thread_id);
    let started = Instant::now();
    let project = if thread.project_id.is_empty() {
        None
    } else {
        eng.store.get_project(&thread.project_id)
    };
    let ctx = build_context_pack(eng, &thread, project.as_ref(), active_file);
    if ctx.last_assistant.trim().is_empty() && ctx.browser_comments_count == 0 {
        return Ok(None);
    }

    let candidates = resolve_candidate_chain(eng, Some(&thread.seat));
    let first_provider = candidates.first().map(|(p, _)| *p).unwrap_or("heuristic");

    // Stage 0: Unambiguous zero-token structural fast path (always runs first!).
    let strict_heuristic = first_provider != "heuristic";
    if let Some(h_text) = try_heuristic_predict(&ctx, strict_heuristic) {
        if let Some(clean) = clean_prediction(&h_text, &ctx.last_user) {
            let latency_ms = started.elapsed().as_millis() as i64;
            let id = eng
                .store
                .record_prediction(thread_id, last_seq, &thread.project_id, &clean, "heuristic", "local-0tok", 0, 0, 0.0, latency_ms, "shown")
                .unwrap_or(0);
            let pred = Prediction {
                id,
                thread_id: thread_id.to_string(),
                turn_seq: last_seq,
                text: clean,
                provider: "heuristic".into(),
                model: "local-0tok".into(),
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: 0.0,
                latency_ms,
                cached: false,
            };
            eng.predict.put_cached(cache_key, pred.clone());
            return Ok(Some(pred));
        }
    }

    if first_provider == "heuristic" {
        return Ok(None);
    }

    // Stage 1–3: Fast LLM inference with automatic cascade on errors/429s in `auto` mode.
    let mut llm_ok: Option<(&'static str, String, i64, i64, String)> = None;
    for (prov, model_spec) in candidates {
        if prov == "heuristic" {
            continue;
        }
        if eng.predict.current_gen(thread_id) != gen_start || eng.hub.is_running(thread_id) {
            return Ok(None);
        }
        let attempt: Result<(String, i64, i64, String), String> = match prov {
            "gemini" => match voice::resolve_gemini_key(&eng.store) {
                Some((key, _)) => call_gemini_http(&key, &model_spec, &ctx.prompt),
                None => Err("no gemini key".into()),
            },
            "openai" => match voice::resolve_openai_key(&eng.store) {
                Some((key, _)) => call_openai_compat_http("https://api.openai.com/v1/chat/completions", &key, &model_spec, &ctx.prompt, false)
                    .map(|(t, i, o)| (t, i, o, model_spec.clone())),
                None => Err("no openai key".into()),
            },
            "openrouter" => match openrouter::resolve_key(&eng.store) {
                Some((key, _)) => {
                    let url = format!("{}/chat/completions", openrouter::base_url(&eng.store));
                    call_openai_compat_http(&url, &key, &model_spec, &ctx.prompt, true)
                        .map(|(t, i, o)| (t, i, o, model_spec.clone()))
                }
                None => Err("no openrouter key".into()),
            },
            "ollama" => {
                let base = seats::ollama_base(&eng.store);
                call_ollama_http(&base, &model_spec, &ctx.prompt).map(|(t, i, o)| (t, i, o, model_spec.clone()))
            }
            "cli" => {
                let (seat_id, m_id) = model_spec.split_once(':').unwrap_or((&thread.seat, "auto"));
                let seats = eng.seats(false);
                match seats.iter().find(|s| s.id == seat_id && s.installed) {
                    Some(seat) => {
                        let combined = format!("{}\n\n{}", SYSTEM_PROMPT, ctx.prompt);
                        let proj_path = project.as_ref().map(|p| p.path.as_str()).unwrap_or("");
                        runner::run_oneshot_text(eng, seat, m_id, proj_path, &combined).map(|t| {
                            let out_tok = est_tokens(t.len());
                            (t, ctx.est_input_tokens, out_tok, format!("{}:{}", seat.id, m_id))
                        })
                    }
                    None => Err("cli seat unavailable".into()),
                }
            }
            _ => continue,
        };
        match attempt {
            Ok((raw, ti, to, eff)) => {
                llm_ok = Some((prov, raw, ti, to, eff));
                *lock(&eng.predict.last_error) = String::new();
                break;
            }
            Err(err) => {
                *lock(&eng.predict.last_error) = format!("{}: {}", prov, err);
            }
        }
    }

    // Discard stale prediction if a new turn started while we were waiting on the network/CLI.
    if eng.predict.current_gen(thread_id) != gen_start || eng.hub.is_running(thread_id) {
        return Ok(None);
    }

    let latency_ms = started.elapsed().as_millis() as i64;
    let (provider, raw_text, mut tok_in, mut tok_out, eff_model) = match llm_ok {
        Some(tuple) => tuple,
        None => {
            // Silent graceful fallback to zero-token heuristic if all configured backends failed.
            if let Some(h) = try_heuristic_predict(&ctx, false).and_then(|t| clean_prediction(&t, &ctx.last_user)) {
                let id = eng
                    .store
                    .record_prediction(thread_id, last_seq, &thread.project_id, &h, "heuristic", "local-0tok", 0, 0, 0.0, latency_ms, "shown")
                    .unwrap_or(0);
                let pred = Prediction {
                    id,
                    thread_id: thread_id.to_string(),
                    turn_seq: last_seq,
                    text: h,
                    provider: "heuristic".into(),
                    model: "local-0tok".into(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cost_usd: 0.0,
                    latency_ms,
                    cached: false,
                };
                eng.predict.put_cached(cache_key, pred.clone());
                return Ok(Some(pred));
            }
            return Ok(None);
        }
    };

    if tok_in == 0 {
        tok_in = ctx.est_input_tokens;
    }
    if tok_out == 0 {
        tok_out = est_tokens(raw_text.len());
    }
    let cost_usd = estimate_cost_usd(provider, &eff_model, tok_in, tok_out);
    let cleaned = clean_prediction(&raw_text, &ctx.last_user);
    let outcome = if cleaned.is_some() { "shown" } else { "skipped" };
    let text = cleaned.clone().unwrap_or_default();

    let id = eng
        .store
        .record_prediction(thread_id, last_seq, &thread.project_id, &text, provider, &eff_model, tok_in, tok_out, cost_usd, latency_ms, outcome)
        .unwrap_or(0);

    let pred = Prediction {
        id,
        thread_id: thread_id.to_string(),
        turn_seq: last_seq,
        text: text.clone(),
        provider: provider.to_string(),
        model: eff_model,
        input_tokens: tok_in,
        output_tokens: tok_out,
        cost_usd,
        latency_ms,
        cached: false,
    };
    eng.predict.put_cached(cache_key, pred.clone());

    Ok(if text.is_empty() { None } else { Some(pred) })
}

/// Asynchronously pre-warm the next-prompt prediction right when a turn ends, pushing an
/// ephemeral `"prediction"` event on `Live` so Workspace shows ghost text with near-zero delay.
pub fn spawn_for_turn_end(eng: Arc<Engine>, thread_id: String) {
    if !enabled(&eng) {
        return;
    }
    std::thread::spawn(move || {
        // Brief pause so `runner` finishes releasing the `running` lock and any immediate follow-up queue dispatch.
        std::thread::sleep(Duration::from_millis(160));
        if eng.hub.is_running(&thread_id) {
            return;
        }
        if let Ok(Some(pred)) = predict_for_thread(&eng, &thread_id, "", false) {
            if eng.hub.is_running(&thread_id) {
                return;
            }
            let live = eng.hub.live(&eng.store, &thread_id);
            live.emit(&eng.store, &thread_id, "prediction", json!(pred), false);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_prediction_strips_wrappers_and_rejects_fluff() {
        assert_eq!(
            clean_prediction("\"commit and push these changes\"", "fix tests"),
            Some("commit and push these changes".into())
        );
        assert_eq!(
            clean_prediction("Next user message: build and deploy\nsecond line ignored", "edit navbar"),
            Some("build and deploy".into())
        );
        assert_eq!(clean_prediction("NONE", "hello"), None);
        assert_eq!(clean_prediction("Thanks!", "hello"), None);
        assert_eq!(clean_prediction("Sounds good.", "hello"), None);
        assert_eq!(clean_prediction("fix tests", "fix tests"), None);
        assert_eq!(clean_prediction("`build and launch`", "done"), Some("build and launch".into()));
    }

    #[test]
    fn heuristic_detects_browser_comments_overflow_and_closing_offer() {
        let mut ctx = ContextPack {
            prompt: String::new(),
            last_user: "update header".into(),
            last_assistant: "Done updating the header. Would you like me to run the test suite and commit?".into(),
            last_tool_failed: None,
            git_dirty: true,
            browser_comments_count: 1,
            first_browser_comment: "Make the save button slightly darker".into(),
            over_budget: false,
            est_input_tokens: 400,
        };
        assert_eq!(
            try_heuristic_predict(&ctx, true),
            Some("Fix the pinned browser comment: Make the save button slightly darker".into())
        );

        ctx.browser_comments_count = 0;
        ctx.over_budget = true;
        assert_eq!(try_heuristic_predict(&ctx, true), Some("/compact".into()));

        ctx.over_budget = false;
        assert_eq!(try_heuristic_predict(&ctx, true), None);
        assert_eq!(
            try_heuristic_predict(&ctx, false),
            Some("yes, run the test suite and commit".into())
        );
    }

    #[test]
    fn ollama_model_picker_prefers_small_fast_models_and_skips_embeddings() {
        let tags = json!({
            "models": [
                { "name": "nomic-embed-text:latest", "size": 300_000_000u64 },
                { "name": "llama3.3:70b", "size": 42_000_000_000u64 },
                { "name": "qwen3:4b", "size": 2_600_000_000u64 },
                { "name": "llama3.1:8b", "size": 4_900_000_000u64 }
            ]
        });
        assert_eq!(pick_fastest_ollama_model(&tags), Some("qwen3:4b".into()));
    }

    #[test]
    fn cost_estimator_and_tail_weighting_keep_budget_tiny() {
        let c = estimate_cost_usd("gemini", "gemini-2.5-flash-lite", 700, 15);
        assert!(c > 0.0 && c < 0.0002, "expected sub-0.02-cent cost, got {}", c);
        assert_eq!(estimate_cost_usd("ollama", "qwen3:4b", 700, 15), 0.0);

        let long = format!("START_BLOCK {} END_OFFER: Want me to deploy?", "x".repeat(4000));
        let w = tail_weighted(&long, 100, 200);
        assert!(w.starts_with("START_BLOCK"));
        assert!(w.contains("END_OFFER: Want me to deploy?"));
        assert!(w.len() < 400);
    }

    #[test]
    fn cache_and_invalidation_prevent_stale_predictions() {
        let hub = PredictHub::default();
        let pred = Prediction {
            id: 1,
            thread_id: "th_1".into(),
            turn_seq: 10,
            text: "push it".into(),
            provider: "gemini".into(),
            model: "gemini-2.5-flash-lite".into(),
            input_tokens: 600,
            output_tokens: 4,
            cost_usd: 0.00006,
            latency_ms: 210,
            cached: false,
        };
        hub.put_cached("th_1|10||0".into(), pred);
        assert!(hub.get_cached("th_1|10||0").unwrap().cached);
        assert_eq!(hub.latest_cached_for("th_1", 10).unwrap().text, "push it");
        hub.invalidate_thread("th_1");
        assert!(hub.get_cached("th_1|10||0").is_none());
        assert_eq!(hub.current_gen("th_1"), 1);
    }
}
