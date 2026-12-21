//! OpenRouter first-class seat:
//! - Live model discovery & search over OpenRouter's `/api/v1/models` catalog (with exact live pricing).
//! - Full streaming SSE + reasoning + multi-step agentic tool-calling loop (`run_turn`) with workspace
//!   file/shell tools, memory, in-app browser, image generation, and native Computer Use with vision!
//! - Exact USD cost reporting from OpenRouter's `usage.cost` (with live catalog pricing fallback).

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::files::encode_base64;
use crate::guardrails::RuntimeBundle;
use crate::pricing::{self, LiveModelEntry};
use crate::seats::ModelInfo;
use crate::store::{Project, Store, Thread};
use crate::util::{command, truncate, truncate_middle};
use crate::{browser, computer, media, memory, Engine};

pub const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";

/// Curated default models shown on the OpenRouter seat (matched against live catalog when available).
const CURATED_SLUGS: &[(&str, &str, &str, i64)] = &[
    ("openrouter/auto", "OpenRouter Auto", "standard", 200_000),
    ("anthropic/claude-sonnet-4.6", "Claude Sonnet 4.6", "standard", 1_000_000),
    ("anthropic/claude-opus-4.6", "Claude Opus 4.6", "deep", 1_000_000),
    ("anthropic/claude-haiku-4.5", "Claude Haiku 4.5", "light", 200_000),
    ("openai/gpt-5.4", "GPT-5.4", "deep", 400_000),
    ("openai/gpt-5.4-mini", "GPT-5.4 Mini", "light", 400_000),
    ("openai/gpt-5.3-codex", "GPT-5.3 Codex", "deep", 400_000),
    ("google/gemini-3.1-pro-preview", "Gemini 3.1 Pro", "deep", 1_048_576),
    ("google/gemini-2.5-flash", "Gemini 2.5 Flash", "light", 1_048_576),
    ("deepseek/deepseek-r1", "DeepSeek R1", "deep", 163_840),
    ("deepseek/deepseek-chat-v3-0324", "DeepSeek V3", "light", 163_840),
    ("x-ai/grok-4", "Grok 4", "deep", 256_000),
    ("qwen/qwen3-coder", "Qwen3 Coder", "standard", 262_144),
];

pub fn resolve_key(store: &Store) -> Option<(String, &'static str)> {
    if let Some(v) = store.get_setting("openrouter.api_key") {
        let t = v.trim();
        if !t.is_empty() {
            return Some((t.to_string(), "saved"));
        }
    }
    if let Ok(v) = std::env::var("OPENROUTER_API_KEY") {
        let t = v.trim();
        if !t.is_empty() {
            return Some((t.to_string(), "env"));
        }
    }
    None
}

pub fn base_url(store: &Store) -> String {
    store
        .get_setting("openrouter.base_url")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
}

pub fn pinned_models(store: &Store) -> Vec<String> {
    store
        .get_setting("openrouter.pinned_models")
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

fn infer_or_tier(id: &str, input_per_m: f64) -> &'static str {
    let l = id.to_ascii_lowercase();
    if l == "openrouter/auto" {
        return "standard";
    }
    if l.contains("haiku") || l.contains("mini") || l.contains("nano") || l.contains("flash-lite") || l.contains("flash") || l.ends_with(":free") || (input_per_m >= 0.0 && input_per_m <= 0.6) {
        "light"
    } else if l.contains("opus") || l.contains("pro") || l.contains("codex") || l.contains("r1") || l.contains("grok-4") || l.contains("o3") || input_per_m >= 2.2 {
        "deep"
    } else {
        "standard"
    }
}

fn short_or_label(id: &str, live_name: &str) -> String {
    if let Some((_, after)) = live_name.split_once(": ") {
        if !after.trim().is_empty() {
            return after.trim().to_string();
        }
    }
    if !live_name.trim().is_empty() && live_name != id {
        return live_name.trim().to_string();
    }
    id.rsplit('/').next().unwrap_or(id).to_string()
}

/// Build the OpenRouter seat's model list combining `openrouter/auto`, user-pinned models, and curated popular models
/// matched against the live OpenRouter catalog.
pub fn seat_models(store: &Store) -> Vec<ModelInfo> {
    let live = pricing::load_live_catalog(store);
    let mut out: Vec<ModelInfo> = vec![];
    let mut seen = std::collections::HashSet::new();

    let push_slug = |slug: &str, fallback_label: &str, fallback_tier: &str, fallback_ctx: i64, out: &mut Vec<ModelInfo>, seen: &mut std::collections::HashSet<String>| {
        if !seen.insert(slug.to_string()) {
            return;
        }
        if let Some(e) = live.iter().find(|x| x.id.eq_ignore_ascii_case(slug)) {
            let tier = if slug == "openrouter/auto" { "standard" } else { infer_or_tier(&e.id, e.input_per_m) };
            out.push(ModelInfo {
                id: e.id.clone(),
                label: short_or_label(&e.id, &e.name),
                tier: tier.into(),
                ctx: e.ctx,
                badge: if e.id.ends_with(":free") { "Free".into() } else { String::new() },
                input_per_m: None,
                output_per_m: None,
                cache_read_per_m: None,
                price_label: String::new(),
                price_source: String::new(),
            });
        } else {
            out.push(ModelInfo {
                id: slug.to_string(),
                label: if fallback_label.is_empty() { short_or_label(slug, slug) } else { fallback_label.to_string() },
                tier: fallback_tier.into(),
                ctx: fallback_ctx,
                badge: if slug.ends_with(":free") { "Free".into() } else { String::new() },
                input_per_m: None,
                output_per_m: None,
                cache_read_per_m: None,
                price_label: String::new(),
                price_source: String::new(),
            });
        }
    };

    // Always put openrouter/auto first.
    push_slug("openrouter/auto", "OpenRouter Auto", "standard", 200_000, &mut out, &mut seen);

    // User-pinned models next so custom choices are right at the top.
    for slug in pinned_models(store) {
        let tier = infer_or_tier(&slug, 1.5);
        push_slug(&slug, "", tier, 200_000, &mut out, &mut seen);
    }

    // Curated coding & reasoning models.
    for &(slug, label, tier, ctx) in CURATED_SLUGS {
        if slug == "openrouter/auto" {
            continue;
        }
        // When live catalog exists, only include curated entries that exist or are flagship defaults.
        if live.is_empty() || live.iter().any(|x| x.id.eq_ignore_ascii_case(slug)) {
            push_slug(slug, label, tier, ctx, &mut out, &mut seen);
        }
    }

    // Also include up to 12 additional popular live coding models (Claude, GPT, Gemini, DeepSeek, Qwen, Grok) if live catalog is loaded.
    if !live.is_empty() {
        let prefixes = ["anthropic/claude-", "openai/gpt-5", "openai/o3", "openai/o4", "google/gemini-3", "google/gemini-2.5", "deepseek/", "x-ai/grok-", "qwen/qwen3"];
        let mut added = 0;
        for e in &live {
            if added >= 16 || e.input_per_m < 0.0 || !e.supports_tools {
                continue;
            }
            if prefixes.iter().any(|p| e.id.starts_with(p)) && !e.id.contains(":extended") && !seen.contains(&e.id) {
                let tier = infer_or_tier(&e.id, e.input_per_m);
                push_slug(&e.id, &e.name, tier, e.ctx, &mut out, &mut seen);
                added += 1;
            }
        }
    }

    out
}

pub fn image_models(store: &Store) -> Value {
    let live = pricing::load_live_catalog(store);
    let curated = [
        ("google/gemini-2.5-flash-image-preview", "Gemini 2.5 Flash Image", "Fast multimodal image generation"),
        ("google/gemini-3-pro-image-preview", "Gemini 3 Pro Image", "High-fidelity image generation"),
        ("openai/gpt-5-image", "GPT-5 Image", "Flagship OpenAI image model"),
        ("openai/gpt-5-image-mini", "GPT-5 Image Mini", "Fast & affordable OpenAI image"),
        ("black-forest-labs/flux.2-pro", "FLUX.2 Pro", "Photorealistic & graphic design"),
    ];
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    for (id, label, hint) in curated {
        seen.insert(id.to_string());
        let cost = pricing::image_model_cost_hint(id);
        out.push(json!({
            "id": id,
            "label": label,
            "hint": if cost.is_empty() { hint.to_string() } else { format!("{} · {}", hint, cost) },
            "cost": cost,
        }));
    }
    for e in &live {
        if e.supports_image_out && seen.insert(e.id.clone()) && out.len() < 16 {
            let cost = pricing::image_model_cost_hint(&e.id);
            out.push(json!({
                "id": e.id,
                "label": short_or_label(&e.id, &e.name),
                "hint": if cost.is_empty() { "OpenRouter image model".to_string() } else { cost.to_string() },
                "cost": cost,
            }));
        }
    }
    Value::Array(out)
}

pub fn search_catalog(store: &Store, query: &str, limit: usize) -> Value {
    let live = pricing::load_live_catalog(store);
    let q = query.trim().to_ascii_lowercase();
    let pinned = pinned_models(store);
    let mut hits: Vec<&LiveModelEntry> = live
        .iter()
        .filter(|e| {
            if q.is_empty() {
                true
            } else {
                e.id.to_ascii_lowercase().contains(&q) || e.name.to_ascii_lowercase().contains(&q)
            }
        })
        .collect();
    if q.is_empty() {
        hits.sort_by(|a, b| {
            let pa = pinned.contains(&a.id);
            let pb = pinned.contains(&b.id);
            pb.cmp(&pa).then(b.ctx.cmp(&a.ctx))
        });
    }
    let items: Vec<Value> = hits
        .into_iter()
        .take(limit.clamp(1, 80))
        .map(|e| {
            let price = if e.input_per_m >= 0.0 && e.output_per_m >= 0.0 {
                pricing::format_price_label(e.input_per_m, e.output_per_m)
            } else {
                "Dynamic".into()
            };
            json!({
                "id": e.id,
                "name": short_or_label(&e.id, &e.name),
                "full_name": e.name,
                "ctx": e.ctx,
                "input_per_m": e.input_per_m,
                "output_per_m": e.output_per_m,
                "price_label": price,
                "supports_tools": e.supports_tools,
                "supports_image_out": e.supports_image_out,
                "pinned": pinned.contains(&e.id),
            })
        })
        .collect();
    json!({
        "total": live.len(),
        "updated_at": pricing::live_updated_at(store),
        "items": items,
    })
}

pub fn status(eng: &Engine) -> Value {
    let key = resolve_key(&eng.store);
    let live = pricing::load_live_catalog(&eng.store);
    json!({
        "configured": key.is_some(),
        "source": key.as_ref().map(|(_, s)| *s).unwrap_or("none"),
        "base_url": base_url(&eng.store),
        "pinned_models": pinned_models(&eng.store),
        "catalog_count": live.len(),
        "catalog_updated_at": pricing::live_updated_at(&eng.store),
    })
}

pub fn update_config(eng: &Engine, body: &Value) -> Result<Value, String> {
    if let Some(k) = body.get("api_key").and_then(|x| x.as_str()) {
        let t = k.trim();
        if t.is_empty() {
            let _ = eng.store.delete_setting("openrouter.api_key");
        } else {
            eng.store.set_setting("openrouter.api_key", t)?;
        }
    }
    if let Some(u) = body.get("base_url").and_then(|x| x.as_str()) {
        let t = u.trim();
        if t.is_empty() {
            let _ = eng.store.delete_setting("openrouter.base_url");
        } else if t.starts_with("http://") || t.starts_with("https://") {
            eng.store.set_setting("openrouter.base_url", t)?;
        } else {
            return Err("Base URL must start with http:// or https://".into());
        }
    }
    if let Some(arr) = body.get("pinned_models").and_then(|x| x.as_array()) {
        let list: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect();
        let _ = eng.store.set_setting("openrouter.pinned_models", &serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()));
    }
    // Warm live pricing & model catalog in background if missing.
    pricing::maybe_refresh_background(&eng.data_dir, &eng.store);
    eng.seats(true);
    Ok(status(eng))
}

pub fn test_connection(eng: &Engine) -> Result<Value, String> {
    let (key, src) = resolve_key(&eng.store).ok_or("No OpenRouter API key configured.")?;
    let base = base_url(&eng.store);
    let resp = ureq::get(&format!("{}/key", base))
        .timeout(Duration::from_secs(10))
        .set("Authorization", &format!("Bearer {}", key))
        .call()
        .map_err(|e| format!("OpenRouter connection failed: {}", e))?;
    let v: Value = resp.into_json().map_err(|e| format!("Invalid JSON from OpenRouter: {}", e))?;
    let _ = crate::limits::refresh(eng, false);
    Ok(json!({
        "ok": true,
        "source": src,
        "label": v.pointer("/data/label").and_then(|x| x.as_str()).unwrap_or(""),
        "usage": v.pointer("/data/usage").and_then(|x| x.as_f64()).unwrap_or(0.0),
        "limit_remaining": v.pointer("/data/limit_remaining").and_then(|x| x.as_f64()),
        "is_free_tier": v.pointer("/data/is_free_tier").and_then(|x| x.as_bool()).unwrap_or(false),
    }))
}

// ---------------------------------------------------------------------------------------------
// Agentic tool-calling OpenRouter runner
// ---------------------------------------------------------------------------------------------

pub struct TurnOutcome {
    pub ok: bool,
    pub error: Option<String>,
    pub model: Option<String>,
    pub input_tokens: i64,
    pub cache_read_tokens: i64,
    pub output_tokens: i64,
    pub ctx_tokens: i64,
    pub cost_usd: Option<f64>,
    pub requests: i64,
    pub final_text: String,
    pub edited_files: Vec<String>,
}

/// Returns true when Keystone's Tool Deferral (lazy tool loading) is enabled (default: true).
pub fn tools_defer_enabled(store: &Store) -> bool {
    store
        .get_setting("tools.defer")
        .map(|v| !matches!(v.as_str(), "false" | "0" | "no"))
        .unwrap_or(true)
}

fn tool_def_name(def: &Value) -> &str {
    def.pointer("/function/name").and_then(|x| x.as_str()).unwrap_or("")
}

fn tool_def_desc(def: &Value) -> &str {
    def.pointer("/function/description").and_then(|x| x.as_str()).unwrap_or("")
}

pub fn openrouter_tool_category(name: &str) -> &'static str {
    if matches!(name, "read_file" | "list_files" | "grep_search" | "write_file" | "edit_file" | "run_command" | "memory_save" | "ask_user") {
        "core"
    } else if name.starts_with("web_") {
        "web"
    } else if name.starts_with("memory_") {
        "memory"
    } else if name == "image_generate" {
        "image"
    } else if name.starts_with("browser_") {
        "browser"
    } else if name.starts_with("desktop_") {
        "desktop"
    } else {
        "other"
    }
}

/// Fast zero-roundtrip prompt heuristic: pre-hydrate specialized categories only when the user's
/// message explicitly mentions them, keeping normal coding turns super lean.
pub fn prehydrate_categories_for_prompt(prompt: &str) -> Vec<&'static str> {
    let p = prompt.to_ascii_lowercase();
    let mut cats: Vec<&'static str> = vec![];
    if p.contains("http://")
        || p.contains("https://")
        || p.contains("web search")
        || p.contains("search the web")
        || p.contains("look up")
        || p.contains("research ")
        || p.contains("wiki")
        || p.contains("latest docs")
        || p.contains("fetch url")
    {
        cats.push("web");
    }
    if p.contains("browser")
        || p.contains("localhost:")
        || p.contains("127.0.0.1:")
        || p.contains("webpage")
        || p.contains("web page")
        || p.contains("live preview")
        || p.contains("dom ")
    {
        cats.push("browser");
    }
    if p.contains("desktop")
        || p.contains("computer use")
        || p.contains("screenshot")
        || p.contains("screen ")
        || p.contains("monitor")
        || p.contains("mouse")
        || p.contains("click ")
        || p.contains("type into")
        || p.contains("window")
        || p.contains("notepad")
    {
        cats.push("desktop");
    }
    if p.contains("generate image")
        || p.contains("generate an image")
        || p.contains("create an image")
        || p.contains("draw ")
        || p.contains("logo")
        || p.contains("illustration")
        || p.contains("sprite")
        || p.contains("artwork")
    {
        cats.push("image");
    }
    if p.contains("memory") || p.contains("remember") || p.contains("stale note") || p.contains("forgot") {
        cats.push("memory");
    }
    cats
}

pub fn tool_search_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "tool_search",
            "description": "Discover full parameter schemas for deferred tools (web, memory, browser, desktop, image). Pass keywords, a category name, or 'select:tool_a,tool_b'. Invoke discovered tools via `tool_call(name, arguments)` so the prompt prefix stays cache-stable.",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Category, keywords (e.g. 'desktop screenshot', 'web search', 'browser', 'image'), or 'select:tool_a,tool_b'" },
                    "max_results": { "type": "integer", "description": "Max tools to return (1-10, default 6)" }
                },
                "required": ["query"]
            }
        }
    })
}

pub fn tool_call_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "tool_call",
            "description": "Invoke any deferred tool by name with its JSON arguments (use `tool_search` first to inspect required parameters). Keeps the active tool list byte-stable across turns for maximum prompt caching.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Exact deferred tool name (e.g. 'web_search', 'browser_open', 'desktop_screenshot')" },
                    "arguments": { "type": "object", "description": "Arguments object matching the tool's parameters schema" }
                },
                "required": ["name"]
            }
        }
    })
}

/// Partition full tool definitions into a byte-stable `(active_tools, deferred_pool, system_catalog_note)`.
///
/// Crucially, when `defer == true`, the returned `active_tools` and `system_catalog_note` are
/// independent of the current user prompt so the `tools` + `system` prefix stays 100% byte-identical
/// across turns and tool-loop steps (protecting prompt caching on Anthropic, Gemini, OpenAI, and local KV caches).
pub fn build_initial_tool_state(all_tools: &[Value], defer: bool, _prompt: &str) -> (Vec<Value>, Vec<Value>, String) {
    if !defer {
        return (all_tools.to_vec(), vec![], String::new());
    }
    let mut active: Vec<Value> = vec![];
    let mut deferred: Vec<Value> = vec![];
    for t in all_tools {
        let cat = openrouter_tool_category(tool_def_name(t));
        if cat == "core" {
            active.push(t.clone());
        } else {
            deferred.push(t.clone());
        }
    }
    if deferred.is_empty() {
        return (active, deferred, String::new());
    }
    active.push(tool_search_schema());
    active.push(tool_call_schema());

    // Deterministic, sorted 1-line catalog grouped by category so `system` stays byte-identical across turns.
    let mut by_cat: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for t in &deferred {
        let name = tool_def_name(t);
        by_cat.entry(openrouter_tool_category(name)).or_default().push(name);
    }
    let groups: Vec<String> = by_cat
        .into_iter()
        .map(|(cat, mut names)| {
            names.sort_unstable();
            format!("{} [{}]", cat, names.join(", "))
        })
        .collect();
    let note = format!(
        "Deferred tools (call `tool_search(query)` to inspect parameter schemas, then invoke via `tool_call(name, arguments)`): {}.",
        groups.join("; ")
    );
    (active, deferred, note)
}

/// Search deferred tools and return their full schemas WITHOUT mutating `active_tools`
/// (preserving byte-stable `tools` prefixes for prompt caching across every loop step).
pub fn search_deferred_tools(deferred_pool: &[Value], query: &str, max_results: usize) -> Value {
    let q = query.trim().to_ascii_lowercase();
    let cap = max_results.clamp(1, 10);
    let mut scored: Vec<(i32, usize)> = vec![];

    if let Some(sel) = q.strip_prefix("select:") {
        let wanted: Vec<String> = sel
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for (i, t) in deferred_pool.iter().enumerate() {
            let name = tool_def_name(t).to_ascii_lowercase();
            if wanted.iter().any(|w| name == *w) {
                scored.push((100, i));
            }
        }
    } else {
        let tokens: Vec<&str> = q
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| s.len() >= 2)
            .collect();
        for (i, t) in deferred_pool.iter().enumerate() {
            let name = tool_def_name(t);
            let name_l = name.to_ascii_lowercase();
            let desc_l = tool_def_desc(t).to_ascii_lowercase();
            let cat = openrouter_tool_category(name);
            let mut score = 0i32;
            if tokens.is_empty() {
                score = 1;
            } else {
                for tok in &tokens {
                    if name_l == *tok {
                        score += 20;
                    } else if name_l.contains(tok) {
                        score += 10;
                    }
                    if cat == *tok
                        || (*tok == "computer" && cat == "desktop")
                        || (*tok == "screenshot" && (cat == "browser" || cat == "desktop"))
                    {
                        score += 8;
                    }
                    if desc_l.contains(tok) {
                        score += 3;
                    }
                }
            }
            if score > 0 {
                scored.push((score, i));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }

    let matches: Vec<Value> = scored
        .into_iter()
        .take(cap)
        .map(|(_, idx)| {
            let t = &deferred_pool[idx];
            let name = tool_def_name(t);
            json!({
                "name": name,
                "category": openrouter_tool_category(name),
                "description": tool_def_desc(t),
                "parameters": t.pointer("/function/parameters").cloned().unwrap_or_else(|| json!({})),
            })
        })
        .collect();

    json!({
        "matches": matches,
        "total_deferred": deferred_pool.len(),
        "how_to_call": "Invoke any matched tool via `tool_call({\"name\": \"<tool_name>\", \"arguments\": {...}})`. You do not need to re-search a tool once you have its schema.",
    })
}

fn is_anthropic_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("claude") || m.starts_with("anthropic/")
}

fn is_gemini_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("gemini") || m.starts_with("google/")
}

/// True when the OpenRouter target model benefits from explicit `cache_control: {"type": "ephemeral"}`
/// breakpoints in chat-completions content blocks (Anthropic Claude and Google Gemini).
pub fn model_uses_explicit_cache_control(model: &str) -> bool {
    is_anthropic_model(model) || is_gemini_model(model)
}

fn attach_ephemeral_cache_control(msg: &mut Value, allow_tool_role: bool) -> bool {
    let role = msg.get("role").and_then(|x| x.as_str()).unwrap_or("");
    if role == "tool" && !allow_tool_role {
        return false;
    }
    match msg.get_mut("content") {
        Some(Value::String(s)) if !s.is_empty() => {
            let text = s.clone();
            msg["content"] = json!([{
                "type": "text",
                "text": text,
                "cache_control": { "type": "ephemeral" }
            }]);
            true
        }
        Some(Value::Array(arr)) if !arr.is_empty() => {
            if let Some(last_obj) = arr.iter_mut().rev().find_map(|p| p.as_object_mut()) {
                last_obj.insert("cache_control".into(), json!({ "type": "ephemeral" }));
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Build a request-scoped copy of `messages` with up to 3 `cache_control: {"type": "ephemeral"}`
/// breakpoints for Anthropic Claude / Google Gemini models on OpenRouter.
///
/// Breakpoints are computed fresh per request from clean `messages`, so Anthropic's 4-breakpoint limit
/// is never exceeded:
/// 1) `messages[0]` (`system`) — locks `tools + system` (Anthropic prefix order is `tools -> system -> messages`).
/// 2) Last cacheable message — locks the full prefix up to this request for the next loop step / turn.
/// 3) On Anthropic multi-turn threads (`len >= 4`), an earlier rolling anchor so prior turns stay cached too.
pub fn apply_openrouter_cache_control(chosen_model: &str, messages: &[Value]) -> Vec<Value> {
    let mut req = messages.to_vec();
    if !model_uses_explicit_cache_control(chosen_model) || req.is_empty() {
        return req;
    }
    let anthropic = is_anthropic_model(chosen_model);
    let mut marked: Vec<usize> = vec![];

    // Breakpoint 1: system prompt (caches tools + system prefix).
    if req[0].get("role").and_then(|x| x.as_str()) == Some("system")
        && attach_ephemeral_cache_control(&mut req[0], anthropic)
    {
        marked.push(0);
    }

    // Breakpoint 2: latest cacheable message so the next step/turn hits the full prefix.
    let mut last_marked: Option<usize> = None;
    for idx in (1..req.len()).rev() {
        if attach_ephemeral_cache_control(&mut req[idx], anthropic) {
            marked.push(idx);
            last_marked = Some(idx);
            break;
        }
    }

    // Breakpoint 3 (Anthropic only): rolling history anchor before the latest message
    // so multi-turn conversations stay cached even when a new turn appends fresh content.
    if anthropic && req.len() >= 4 {
        if let Some(lm) = last_marked {
            for idx in (1..lm).rev() {
                if !marked.contains(&idx) && attach_ephemeral_cache_control(&mut req[idx], true) {
                    marked.push(idx);
                    break;
                }
            }
        }
    }

    req
}

/// Offload oversized tool output to a restorable `.log` file under `<data_dir>/runs/` and return a
/// concise head+tail preview with the exact path so the agent can inspect omitted slices via `read_file`
/// instead of re-running the command or bloating the context window.
pub fn offload_large_output(data_dir: &Path, label: &str, full_text: &str, max_inline_chars: usize) -> String {
    let total_chars = full_text.chars().count();
    if total_chars <= max_inline_chars {
        return full_text.to_string();
    }
    let runs_dir = data_dir.join("runs");
    let _ = std::fs::create_dir_all(&runs_dir);
    let safe_label: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(24)
        .collect();
    let safe_label = if safe_label.is_empty() { "cmd".to_string() } else { safe_label };
    let log_path = runs_dir.join(format!("or-{}-{}.log", crate::util::new_id("r"), safe_label));
    let redacted_full = crate::security::redact_secrets(full_text);
    let saved = crate::security::write_restricted_file(&log_path, &redacted_full).is_ok();

    let head_keep = (max_inline_chars / 5).clamp(1200, 2200);
    let tail_keep = (max_inline_chars / 5).clamp(1200, 2200);
    let head: String = full_text.chars().take(head_keep).collect();
    let tail: String = full_text
        .chars()
        .rev()
        .take(tail_keep)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let omitted_chars = total_chars.saturating_sub(head_keep + tail_keep);
    let total_lines = full_text.lines().count();
    if saved {
        format!(
            "{}\n\n... [omitted {} chars; full untruncated output ({} bytes, {} lines) saved to {} — call `read_file` with `path` and `start_line`/`end_line` to inspect omitted lines without re-running] ...\n\n{}",
            head.trim_end(),
            omitted_chars,
            full_text.len(),
            total_lines,
            log_path.display(),
            tail.trim_start()
        )
    } else {
        truncate_middle(full_text, max_inline_chars)
    }
}

/// Hydrate matching tools from `deferred_pool` into `active_tools` and return a concise JSON summary.
pub fn hydrate_tools_for_query(active_tools: &mut Vec<Value>, deferred_pool: &mut Vec<Value>, query: &str, max_results: usize) -> Value {
    let q = query.trim().to_ascii_lowercase();
    let cap = max_results.clamp(1, 10);
    let mut scored: Vec<(i32, usize)> = vec![];

    if let Some(sel) = q.strip_prefix("select:") {
        let wanted: Vec<String> = sel
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for (i, t) in deferred_pool.iter().enumerate() {
            let name = tool_def_name(t).to_ascii_lowercase();
            if wanted.iter().any(|w| name == *w) {
                scored.push((100, i));
            }
        }
    } else {
        let tokens: Vec<&str> = q
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| s.len() >= 2)
            .collect();
        for (i, t) in deferred_pool.iter().enumerate() {
            let name = tool_def_name(t);
            let name_l = name.to_ascii_lowercase();
            let desc_l = tool_def_desc(t).to_ascii_lowercase();
            let cat = openrouter_tool_category(name);
            let mut score = 0i32;
            if tokens.is_empty() {
                score = 1;
            } else {
                for tok in &tokens {
                    if name_l == *tok {
                        score += 20;
                    } else if name_l.contains(tok) {
                        score += 10;
                    }
                    if cat == *tok || (*tok == "computer" && cat == "desktop") || (*tok == "screenshot" && (cat == "browser" || cat == "desktop")) {
                        score += 8;
                    }
                    if desc_l.contains(tok) {
                        score += 3;
                    }
                }
            }
            if score > 0 {
                scored.push((score, i));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0));
    }

    let mut pick_indices: Vec<usize> = scored.into_iter().take(cap).map(|(_, idx)| idx).collect();
    pick_indices.sort_unstable();
    pick_indices.dedup();

    let mut loaded: Vec<Value> = vec![];
    for idx in pick_indices.into_iter().rev() {
        let t = deferred_pool.remove(idx);
        loaded.push(json!({
            "name": tool_def_name(&t),
            "category": openrouter_tool_category(tool_def_name(&t)),
            "description": tool_def_desc(&t),
        }));
        active_tools.push(t);
    }
    loaded.reverse();

    let active_names: Vec<&str> = active_tools.iter().map(tool_def_name).collect();
    json!({
        "loaded_now": loaded,
        "remaining_deferred": deferred_pool.len(),
        "active_tools": active_names,
        "note": if loaded.is_empty() {
            "No new deferred tools matched; matching tools may already be active (see active_tools)."
        } else {
            "The loaded_now tools are now active with full schemas — call them directly on your next step."
        }
    })
}

fn tool_defs(mode: &str, in_app_browser: bool, computer_use: bool, web_search: bool) -> Vec<Value> {
    let can_write = mode != "plan";
    let mut defs = vec![
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a text file in the workspace (supports optional 1-based start_line and end_line).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "start_line": { "type": "integer" },
                        "end_line": { "type": "integer" }
                    },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_files",
                "description": "List files and subdirectories in the workspace.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "dir": { "type": "string", "description": "Relative directory path (empty for workspace root)" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "grep_search",
                "description": "Search workspace files for a text substring or pattern.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" }
                    },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "memory_search",
                "description": "Search saved project and global memory notes.",
                "parameters": {
                    "type": "object",
                    "properties": { "query": { "type": "string" } },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "ask_user",
                "description": "Ask the user 1–4 interactive questions in Keystone with selectable multiple-choice options (single or multi-select, plus free-response 'Other') or pure free-response input (when options are empty). Waits for the user's answer so you can continue immediately.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Optional short card heading" },
                        "questions": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "header": { "type": "string" },
                                    "question": { "type": "string" },
                                    "multi_select": { "type": "boolean" },
                                    "allow_other": { "type": "boolean" },
                                    "placeholder": { "type": "string" },
                                    "options": {
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "label": { "type": "string" },
                                                "description": { "type": "string" }
                                            },
                                            "required": ["label"]
                                        }
                                    }
                                },
                                "required": ["question"]
                            }
                        }
                    },
                    "required": ["questions"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "memory_save",
                "description": "Persist a durable fact into Keystone Memory (automatically deduplicated). Use this proactively when the user locks in a tech stack/architecture, answers key project specs/constraints, or confirms a non-obvious decision or gotcha. Never save secrets.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Short descriptive title" },
                        "body": { "type": "string", "description": "1-3 concrete sentences capturing the decision, spec, stack, or gotcha" },
                        "kind": { "type": "string", "enum": ["invariant", "decision", "gotcha", "working", "note"] },
                        "files": { "type": "string", "description": "Comma-separated repo-relative file paths this note is anchored to" },
                        "tags": { "type": "string", "description": "Space-separated keywords" },
                        "pinned": { "type": "boolean", "description": "Pin as an always-recalled project invariant (for locked-in stack or core specs)" },
                        "global": { "type": "boolean", "description": "Save to personal global scope instead of the current workspace" }
                    },
                    "required": ["title", "body"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "memory_update",
                "description": "Update an existing Keystone memory note by id and re-verify it against current git HEAD.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer" },
                        "title": { "type": "string" },
                        "body": { "type": "string" },
                        "kind": { "type": "string", "enum": ["invariant", "decision", "gotcha", "working", "note"] },
                        "files": { "type": "string" },
                        "tags": { "type": "string" },
                        "pinned": { "type": "boolean" }
                    },
                    "required": ["id"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "memory_verify",
                "description": "Mark a recalled [STALE] memory note as verified still accurate against current code.",
                "parameters": {
                    "type": "object",
                    "properties": { "id": { "type": "integer" } },
                    "required": ["id"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "memory_delete",
                "description": "Soft-archive an outdated or superseded Keystone memory note by id (reversible).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer" },
                        "superseded_by": { "type": "integer" }
                    },
                    "required": ["id"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "security_scan",
                "description": "Run Keystone's deterministic local security scanner on the active workspace (secrets, SAST, untrusted repo hooks/prompt-injections, GitHub Actions pinning, and optional external CVE scanners).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "mode": { "type": "string", "enum": ["full", "secrets", "trust", "deps"] },
                        "run_external": { "type": "boolean" }
                    }
                }
            }
        }),
    ];

    if web_search {
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "web_search",
                "description": "Securely search the public web (blocks secret leaks, enforces domain policy, strips prompt-injection characters). Returns titles, URLs, and snippets.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search query" },
                        "domains": { "type": "array", "items": { "type": "string" }, "description": "Optional domain allowlist for this query" },
                        "max_results": { "type": "integer", "description": "Max results (1-15, default 6)" },
                        "freshness": { "type": "string", "enum": ["day", "week", "month", "year"] }
                    },
                    "required": ["query"]
                }
            }
        }));
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "web_fetch",
                "description": "Securely fetch and read a public HTTPS web page as clean sanitized text (SSRF/private-IP blocked on every redirect hop; hidden DOM & zero-width chars stripped).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "Public https:// URL to fetch" },
                        "max_chars": { "type": "integer", "description": "Max characters to return (default 12000)" }
                    },
                    "required": ["url"]
                }
            }
        }));
    }

    if can_write {
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Create or overwrite a file inside the workspace.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"]
                }
            }
        }));
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "edit_file",
                "description": "Replace an exact string occurrence in a workspace file.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "target": { "type": "string" },
                        "replacement": { "type": "string" }
                    },
                    "required": ["path", "target", "replacement"]
                }
            }
        }));
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "run_command",
                "description": "Run a shell command in the workspace folder and return stdout/stderr + exit code.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string" }
                    },
                    "required": ["command"]
                }
            }
        }));
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "image_generate",
                "description": "Generate an image using Keystone's configured image provider (CLI, Gemini, OpenAI, or OpenRouter).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "prompt": { "type": "string" },
                        "output_path": { "type": "string" },
                        "aspect_ratio": { "type": "string" }
                    },
                    "required": ["prompt"]
                }
            }
        }));
    }

    if in_app_browser {
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "browser_open",
                "description": "Open a URL in Keystone's in-app browser.",
                "parameters": { "type": "object", "properties": { "url": { "type": "string" } }, "required": ["url"] }
            }
        }));
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "browser_screenshot",
                "description": "Take a visual screenshot of Keystone's in-app browser.",
                "parameters": { "type": "object", "properties": { "full_page": { "type": "boolean" } } }
            }
        }));
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "browser_read",
                "description": "Read headings, text, and interactive DOM elements from Keystone's in-app browser.",
                "parameters": { "type": "object", "properties": { "selector": { "type": "string" } } }
            }
        }));
    }

    if computer_use {
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "desktop_screenshot",
                "description": "Capture the Windows desktop, a monitor, or a specific window. Set annotate=true for numbered UI elements and grid=true for coordinate rulers.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "window_title": { "type": "string" },
                        "monitor": { "type": "integer" },
                        "annotate": { "type": "boolean" },
                        "grid": { "type": "boolean" }
                    }
                }
            }
        }));
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "desktop_windows",
                "description": "List open desktop windows or focus/minimize/maximize/close a window.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["list", "focus", "minimize", "maximize", "restore", "move_resize", "close"] },
                        "title": { "type": "string" },
                        "process": { "type": "string" }
                    }
                }
            }
        }));
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "desktop_inspect",
                "description": "Inspect interactive Windows UI Automation controls (buttons, inputs, tabs, menus) with exact click coordinates.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "window_title": { "type": "string" },
                        "query": { "type": "string" }
                    }
                }
            }
        }));
        if can_write {
            defs.push(json!({
                "type": "function",
                "function": {
                    "name": "desktop_mouse",
                    "description": "Control the OS mouse pointer in screenshot image coordinates (click, double_click, right_click, move, drag, scroll).",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "action": { "type": "string", "enum": ["move", "click", "double_click", "triple_click", "right_click", "middle_click", "drag", "scroll"] },
                            "x": { "type": "number" },
                            "y": { "type": "number" },
                            "to_x": { "type": "number" },
                            "to_y": { "type": "number" },
                            "delta_y": { "type": "integer" },
                            "delta_x": { "type": "integer" }
                        },
                        "required": ["action"]
                    }
                }
            }));
            defs.push(json!({
                "type": "function",
                "function": {
                    "name": "desktop_type",
                    "description": "Type Unicode text into the focused window or at (x, y).",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "text": { "type": "string" },
                            "x": { "type": "number" },
                            "y": { "type": "number" },
                            "clear": { "type": "boolean" },
                            "submit": { "type": "boolean" }
                        },
                        "required": ["text"]
                    }
                }
            }));
            defs.push(json!({
                "type": "function",
                "function": {
                    "name": "desktop_key",
                    "description": "Press a keyboard key or shortcut chord (e.g. ctrl+c, alt+tab, win+r, enter, escape).",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string" },
                            "keys": { "type": "array", "items": { "type": "string" } }
                        }
                    }
                }
            }));
            defs.push(json!({
                "type": "function",
                "function": {
                    "name": "desktop_click_element",
                    "description": "Click a UI Automation control by Set-of-Marks element_id or semantic name, and optionally type into it.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "element_id": { "type": "integer" },
                            "name": { "type": "string" },
                            "control_type": { "type": "string" },
                            "type_text": { "type": "string" },
                            "submit": { "type": "boolean" }
                        }
                    }
                }
            }));
            defs.push(json!({
                "type": "function",
                "function": {
                    "name": "desktop_launch",
                    "description": "Launch a Windows application, executable, folder, or URI (e.g. notepad, calc, ms-settings:).",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "target": { "type": "string" },
                            "args": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": ["target"]
                    }
                }
            }));
            defs.push(json!({
                "type": "function",
                "function": {
                    "name": "desktop_clipboard",
                    "description": "Read or write system clipboard text.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "action": { "type": "string", "enum": ["read", "write"] },
                            "text": { "type": "string" }
                        }
                    }
                }
            }));
            defs.push(json!({
                "type": "function",
                "function": {
                    "name": "desktop_wait",
                    "description": "Wait for ms or until window_title appears, optionally taking a fresh screenshot.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "ms": { "type": "integer" },
                            "window_title": { "type": "string" },
                            "screenshot": { "type": "boolean" },
                            "annotate": { "type": "boolean" }
                        }
                    }
                }
            }));
        }
    }
    defs
}

fn resolve_ws_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    crate::security::resolve_contained_path(root, rel, false)
}

/// Resolve a path for `read_file`: allows workspace files AND read-only `.log` files offloaded into
/// `<data_dir>/runs/` (preventing path traversal and blocking non-log files outside the workspace).
fn resolve_readable_path(root: &Path, data_dir: &Path, rel: &str) -> Result<PathBuf, String> {
    if let Ok(ws) = resolve_ws_path(root, rel) {
        return Ok(ws);
    }
    let p = PathBuf::from(rel);
    if p.is_absolute() && !rel.contains("..") {
        let runs_dir = data_dir.join("runs");
        if let (Ok(canon_runs), Ok(canon_file)) = (std::fs::canonicalize(&runs_dir), std::fs::canonicalize(&p)) {
            let is_log = canon_file
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("log"))
                .unwrap_or(false);
            if canon_file.starts_with(&canon_runs) && canon_file.is_file() && is_log {
                return Ok(canon_file);
            }
        }
    }
    Err("Path escapes the workspace folder.".into())
}

fn is_secret_env_path(rel: &str) -> bool {
    crate::security::is_sensitive_path(Path::new(rel))
}

fn execute_tool(
    eng: &Engine,
    project: &Project,
    thread_id: &str,
    mode: &str,
    bundle: &RuntimeBundle,
    name: &str,
    args: &Value,
    edited_files: &mut Vec<String>,
) -> (bool, String, Option<(String, String)>) {
    let s = |k: &str| args.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let root = Path::new(&project.path);

    match name {
        "read_file" => {
            let rel = s("path");
            if bundle.policy.block_secrets && is_secret_env_path(&rel) {
                return (false, "Blocked by guardrail: reading .env secret files is not allowed.".into(), None);
            }
            match resolve_readable_path(root, &eng.data_dir, &rel) {
                Ok(full) => match std::fs::read_to_string(&full) {
                    Ok(content) => {
                        let start = args.get("start_line").and_then(|x| x.as_u64()).unwrap_or(1).max(1) as usize;
                        let end = args.get("end_line").and_then(|x| x.as_u64()).unwrap_or(start as u64 + 350) as usize;
                        let lines: Vec<&str> = content.lines().collect();
                        let from = (start - 1).min(lines.len());
                        let to = end.min(lines.len());
                        let slice: Vec<String> = lines[from..to]
                            .iter()
                            .enumerate()
                            .map(|(i, l)| format!("{}: {}", from + i + 1, l))
                            .collect();
                        (true, truncate_middle(&slice.join("\n"), 18_000), None)
                    }
                    Err(e) => (false, format!("Could not read {}: {}", rel, e), None),
                },
                Err(e) => (false, e, None),
            }
        }
        "list_files" => match crate::files::list(&project.path, &s("dir")) {
            Ok(v) => (true, serde_json::to_string_pretty(&v).unwrap_or_default(), None),
            Err(e) => (false, e, None),
        },
        "grep_search" => match crate::files::search(&project.path, &s("query"), 40) {
            Ok(v) => (true, serde_json::to_string_pretty(&v).unwrap_or_default(), None),
            Err(e) => (false, e, None),
        },
        "write_file" => {
            if mode == "plan" {
                return (false, "Read-only Plan mode blocks writing files.".into(), None);
            }
            let rel = s("path");
            if bundle.policy.block_secrets && is_secret_env_path(&rel) {
                return (false, "Blocked by guardrail: editing .env secret files is not allowed.".into(), None);
            }
            match resolve_ws_path(root, &rel) {
                Ok(full) => {
                    if let Some(par) = full.parent() {
                        let _ = std::fs::create_dir_all(par);
                    }
                    match std::fs::write(&full, s("content")) {
                        Ok(()) => {
                            edited_files.push(full.to_string_lossy().to_string());
                            (true, format!("Wrote {}", rel), None)
                        }
                        Err(e) => (false, format!("Write failed: {}", e), None),
                    }
                }
                Err(e) => (false, e, None),
            }
        }
        "edit_file" => {
            if mode == "plan" {
                return (false, "Read-only Plan mode blocks editing files.".into(), None);
            }
            let rel = s("path");
            if bundle.policy.block_secrets && is_secret_env_path(&rel) {
                return (false, "Blocked by guardrail: editing sensitive credential/.env files is not allowed.".into(), None);
            }
            let target = s("target");
            let replacement = s("replacement");
            match resolve_ws_path(root, &rel) {
                Ok(full) => match std::fs::read_to_string(&full) {
                    Ok(cur) => {
                        if !cur.contains(&target) {
                            (false, format!("Target snippet not found in {}", rel), None)
                        } else {
                            let next = cur.replacen(&target, &replacement, 1);
                            match std::fs::write(&full, next) {
                                Ok(()) => {
                                    edited_files.push(full.to_string_lossy().to_string());
                                    (true, format!("Updated {}", rel), None)
                                }
                                Err(e) => (false, format!("Save failed: {}", e), None),
                            }
                        }
                    }
                    Err(e) => (false, format!("Could not read {}: {}", rel, e), None),
                },
                Err(e) => (false, e, None),
            }
        }
        "run_command" => {
            if mode == "plan" {
                return (false, "Read-only Plan mode blocks shell commands.".into(), None);
            }
            let cmd_str = s("command");
            if let Err(reason) = crate::guardrails::check_bash_command(&cmd_str, Some(root), &bundle.policy) {
                return (false, reason, None);
            }
            let hook_payload = json!({
                "event": "beforeShellExecution",
                "command": cmd_str,
                "project_id": project.id,
                "cwd": project.path,
            });
            if let Err(reason) = crate::guardrails::run_custom_hooks(&eng.data_dir, Some(root), "beforeShellExecution", &cmd_str, &hook_payload) {
                return (false, reason, None);
            }
            let mut cmd = if cfg!(windows) {
                let mut c = command(Path::new("powershell.exe"));
                c.args(["-NoProfile", "-NonInteractive", "-Command", &cmd_str]);
                c
            } else {
                let mut c = command(Path::new("/bin/sh"));
                c.args(["-c", &cmd_str]);
                c
            };
            cmd.current_dir(root)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            match cmd.spawn() {
                Ok(mut child) => {
                    let deadline = std::time::Instant::now() + Duration::from_secs(120);
                    let mut timed_out = false;
                    loop {
                        match child.try_wait() {
                            Ok(Some(_)) => break,
                            Ok(None) => {
                                if std::time::Instant::now() >= deadline {
                                    let _ = child.kill();
                                    timed_out = true;
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(40));
                            }
                            Err(_) => break,
                        }
                    }
                    match child.wait_with_output() {
                        Ok(o) => {
                            let mut text = String::from_utf8_lossy(&o.stdout).to_string();
                            let err = String::from_utf8_lossy(&o.stderr);
                            if !err.trim().is_empty() {
                                if !text.is_empty() {
                                    text.push('\n');
                                }
                                text.push_str(&err);
                            }
                            if timed_out {
                                text.push_str("\n[Command timed out after 120s and was terminated]");
                            }
                            let code = o.status.code().unwrap_or(-1);
                            let trimmed = text.trim();
                            let body = offload_large_output(&eng.data_dir, "cmd", trimmed, 10_000);
                            let out = format!("{}\n[exit code: {}]", body, code);
                            (o.status.success() && !timed_out, out, None)
                        }
                        Err(e) => (false, format!("Command failed: {}", e), None),
                    }
                }
                Err(e) => (false, format!("Command failed: {}", e), None),
            }
        }
        "web_search" => {
            let domains: Vec<String> = args
                .get("domains")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let max_r = args.get("max_results").and_then(|x| x.as_u64()).map(|n| n as usize);
            let fresh = args.get("freshness").and_then(|x| x.as_str());
            let pid = if project.id.is_empty() { None } else { Some(project.id.as_str()) };
            match crate::web::search(eng, pid, "openrouter", &s("query"), &domains, max_r, fresh) {
                Ok(v) => (true, serde_json::to_string_pretty(&v).unwrap_or_default(), None),
                Err(e) => (false, e, None),
            }
        }
        "web_fetch" => {
            let max_c = args.get("max_chars").and_then(|x| x.as_u64()).map(|n| n as usize);
            let pid = if project.id.is_empty() { None } else { Some(project.id.as_str()) };
            match crate::web::fetch(eng, pid, "openrouter", &s("url"), max_c) {
                Ok(v) => (true, serde_json::to_string_pretty(&v).unwrap_or_default(), None),
                Err(e) => (false, e, None),
            }
        }
        "memory_search" => {
            let scope = if project.id.is_empty() { None } else { Some(project.id.as_str()) };
            let hits = eng.store.search_memories(&memory::fts_query(&s("query")), scope, 6);
            if hits.is_empty() {
                (true, "No matching memory notes.".into(), None)
            } else {
                let txt = hits
                    .into_iter()
                    .map(|m| format!("## #{} [{}] {}\n{}", m.id, m.kind, m.title, truncate(&m.body, 1200)))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                (true, txt, None)
            }
        }
        "ask_user" => {
            let title = s("title");
            match crate::approvals::ask_user_blocking(eng, thread_id, &project.id, "openrouter", &title, args, None) {
                Ok(res) => {
                    let summary = res.get("summary").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let raw_json = serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string());
                    let msg = if summary.is_empty() { raw_json } else { format!("{}\n\n{}", summary, raw_json) };
                    (true, msg, None)
                }
                Err(e) => (false, e, None),
            }
        }
        "memory_save" => {
            let title = s("title");
            let body = s("body");
            if title.trim().is_empty() || body.trim().is_empty() {
                return (false, "title and body are required".into(), None);
            }
            if memory::looks_like_secret(&title) || memory::looks_like_secret(&body) {
                return (false, "Refused to save note containing secret/token material.".into(), None);
            }
            let files = s("files");
            let want_global = args.get("global").and_then(|v| v.as_bool()).unwrap_or(false);
            let default_scope = if !project.id.is_empty() {
                project.id.clone()
            } else if !thread_id.is_empty() {
                memory::thread_scope(thread_id)
            } else {
                String::new()
            };
            let mut demoted_global = false;
            let scope = if want_global && memory::is_valid_global_memory(&title, &body, &files) {
                "global".to_string()
            } else if !default_scope.is_empty() {
                if want_global {
                    demoted_global = true;
                }
                default_scope
            } else if memory::is_valid_global_memory(&title, &body, &files) {
                "global".to_string()
            } else {
                return (
                    false,
                    "Global memory is strictly for universal cross-project developer preferences (no project-specific specs or file paths). Assign a project workspace or thread first.".into(),
                    None,
                );
            };
            let is_proj_scope = scope != "global" && !memory::is_thread_scope(&scope);
            let git_sha = if is_proj_scope {
                crate::git::head_info(&project.path).map(|(sha, _)| sha).unwrap_or_default()
            } else {
                String::new()
            };
            let mut kind = s("kind");
            if kind.trim().is_empty() {
                kind = "decision".into();
            }
            let pinned = args.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false);
            match memory::upsert_dedup(
                &eng.store,
                &crate::store::MemoryInput {
                    scope: scope.clone(),
                    kind,
                    title,
                    body,
                    tags: s("tags"),
                    pinned,
                    files: if scope == "global" { String::new() } else { files },
                    git_sha,
                    confidence: Some(1.0),
                    expires_at: 0,
                    source_thread: if memory::is_thread_scope(&scope) { thread_id.to_string() } else { String::new() },
                },
            ) {
                Ok((m, merged)) => {
                    let note_suffix = if demoted_global {
                        format!(" (kept in {} scope — global is reserved for universal cross-project rules)", m.scope)
                    } else {
                        String::new()
                    };
                    (
                        true,
                        if merged {
                            format!("Updated existing similar memory #{} ({}).{}", m.id, m.title, note_suffix)
                        } else {
                            format!("Saved {} memory #{} ({}).{}", m.kind, m.id, m.title, note_suffix)
                        },
                        None,
                    )
                }
                Err(e) => (false, e, None),
            }
        }
        "memory_update" => {
            let Some(id) = args.get("id").and_then(|v| v.as_i64()) else {
                return (false, "id is required".into(), None);
            };
            let Some(existing) = eng.store.get_memory(id) else {
                return (false, format!("Note #{} not found", id), None);
            };
            let title = args.get("title").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.title);
            let body = args.get("body").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.body);
            if memory::looks_like_secret(&title) || memory::looks_like_secret(&body) {
                return (false, "Refused to save note containing secret/token material.".into(), None);
            }
            let git_sha = if existing.scope != "global" {
                eng.store.get_project(&existing.scope).and_then(|p| crate::git::head_info(&p.path)).map(|(sha, _)| sha).unwrap_or_default()
            } else {
                String::new()
            };
            match eng.store.update_memory_full(
                id,
                &crate::store::MemoryInput {
                    scope: existing.scope,
                    kind: args.get("kind").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.kind),
                    title,
                    body,
                    tags: args.get("tags").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.tags),
                    pinned: args.get("pinned").and_then(|v| v.as_bool()).unwrap_or(existing.pinned),
                    files: args.get("files").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.files),
                    git_sha,
                    confidence: Some(1.0),
                    expires_at: existing.expires_at,
                    source_thread: existing.source_thread,
                },
            ) {
                Ok(m) => (true, format!("Updated & verified memory #{} ({}).", m.id, m.title), None),
                Err(e) => (false, e, None),
            }
        }
        "memory_verify" => {
            let Some(id) = args.get("id").and_then(|v| v.as_i64()) else {
                return (false, "id is required".into(), None);
            };
            let Some(existing) = eng.store.get_memory(id) else {
                return (false, format!("Note #{} not found", id), None);
            };
            let git_sha = if existing.scope != "global" {
                eng.store.get_project(&existing.scope).and_then(|p| crate::git::head_info(&p.path)).map(|(sha, _)| sha).unwrap_or_default()
            } else {
                String::new()
            };
            match eng.store.verify_memory(id, &git_sha) {
                Ok(m) => (true, format!("Verified memory #{} ({}) against current HEAD.", m.id, m.title), None),
                Err(e) => (false, e, None),
            }
        }
        "memory_delete" => {
            let Some(id) = args.get("id").and_then(|v| v.as_i64()) else {
                return (false, "id is required".into(), None);
            };
            let sup = args.get("superseded_by").and_then(|v| v.as_i64()).unwrap_or(0);
            let status = if sup > 0 { "superseded" } else { "archived" };
            match eng.store.archive_memory(id, status, sup) {
                Ok(m) => (true, format!("Archived memory #{} ({}).", m.id, m.title), None),
                Err(e) => (false, e, None),
            }
        }
        "image_generate" => {
            let req = media::GenerateRequest::from_json(args, true);
            match media::generate(eng, req) {
                Ok(mut v) => {
                    let b64 = v.get("base64").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let mime = v.get("mime").and_then(|x| x.as_str()).unwrap_or("image/png").to_string();
                    if let Some(o) = v.as_object_mut() {
                        o.remove("base64");
                    }
                    let img = if b64.is_empty() { None } else { Some((mime, b64)) };
                    (true, serde_json::to_string_pretty(&v).unwrap_or_default(), img)
                }
                Err(e) => (false, e, None),
            }
        }
        "security_scan" => {
            let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("full");
            let run_ext = args.get("run_external").and_then(|v| v.as_bool()).unwrap_or(false);
            let rep = crate::security::scan_repo(root, mode, run_ext);
            (true, serde_json::to_string_pretty(&rep).unwrap_or_default(), None)
        }
        "browser_open" | "browser_screenshot" | "browser_read" => {
            let act = name.strip_prefix("browser_").unwrap_or("read");
            if act == "open" {
                let u = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
                if !u.trim().is_empty() {
                    let api_url = browser::discover_api_url(&eng.data_dir);
                    if let Err(e) = crate::web::validate_browser_or_audit_url(Some(&eng.store), &api_url, u) {
                        return (false, e, None);
                    }
                }
            }
            match browser::call_remote(&eng.data_dir, act, args.clone()) {
                Ok(mut v) => {
                    let b64 = v.get("base64").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let mime = v.get("mime").and_then(|x| x.as_str()).unwrap_or("image/png").to_string();
                    if let Some(o) = v.as_object_mut() {
                        o.remove("base64");
                    }
                    let img = if b64.is_empty() { None } else { Some((mime, b64)) };
                    let rendered = serde_json::to_string_pretty(&v).unwrap_or_default();
                    let out = if act == "read" {
                        crate::security::fence_untrusted_content("untrusted-browser-content", "browser_read", &rendered)
                    } else {
                        rendered
                    };
                    (true, out, img)
                }
                Err(e) => (false, e, None),
            }
        }
        t if t.starts_with("desktop_") => {
            let act = t.strip_prefix("desktop_").unwrap_or("status");
            let mutating_windows = act == "windows"
                && args.get("action").and_then(|x| x.as_str()).map(|a| a != "list").unwrap_or(false);
            let mutating_clipboard = act == "clipboard"
                && args.get("action").and_then(|x| x.as_str()).map(|a| a == "write").unwrap_or(false);
            if mode == "plan"
                && (matches!(act, "mouse" | "type" | "key" | "click_element" | "launch")
                    || mutating_windows
                    || mutating_clipboard)
            {
                return (false, "Read-only Plan mode blocks desktop mutations. Switch thread mode to Request Review, Auto, or Turbo.".into(), None);
            }
            match computer::dispatch(eng, act, args, true) {
                Ok(mut v) => {
                    let mut img: Option<(String, String)> = None;
                    if let Some(b64) = v.get("base64").and_then(|x| x.as_str()).filter(|x| !x.is_empty()) {
                        let mime = v.get("mime").and_then(|x| x.as_str()).unwrap_or("image/png").to_string();
                        img = Some((mime, b64.to_string()));
                        if let Some(o) = v.as_object_mut() {
                            o.remove("base64");
                        }
                    } else if let Some(b64) = v.pointer("/screenshot/base64").and_then(|x| x.as_str()).filter(|x| !x.is_empty()) {
                        img = Some(("image/png".into(), b64.to_string()));
                        if let Some(so) = v.get_mut("screenshot").and_then(|x| x.as_object_mut()) {
                            so.remove("base64");
                        }
                    }
                    (true, serde_json::to_string_pretty(&v).unwrap_or_default(), img)
                }
                Err(e) => (false, e, None),
            }
        }
        other => (false, format!("Unknown tool: {}", other), None),
    }
}

pub enum TurnEvent<'a> {
    Delta { id: &'a str, kind: &'a str, text: &'a str },
    Text { id: &'a str, text: &'a str },
    Thinking { id: &'a str, text: &'a str },
    ToolStart { id: &'a str, name: &'a str, summary: &'a str, input: Option<&'a Value> },
    ToolEnd { id: &'a str, ok: bool, output: &'a str },
}

/// Run a streaming, multi-step agentic turn on OpenRouter.
#[allow(clippy::too_many_arguments)]
pub fn run_turn(
    eng: &Engine,
    live: &crate::runner::Live,
    thread: &Thread,
    project: &Project,
    model: &str,
    effort: &str,
    prompt: &str,
    bundle: &RuntimeBundle,
    attachments: &[Value],
    turn_seq: i64,
    mut on_event: impl FnMut(TurnEvent<'_>),
) -> Result<TurnOutcome, String> {
    let (api_key, _) = resolve_key(&eng.store).ok_or("OpenRouter API key is not configured. Add it in Settings -> Agents & seats.")?;
    let base = base_url(&eng.store);
    let endpoint = format!("{}/chat/completions", base);
    let chosen_model = if model.trim().is_empty() || model == "default" || model == "auto" {
        "openrouter/auto"
    } else {
        model.trim()
    };

    let computer_on = computer::is_enabled(eng);
    let all_tools = tool_defs(&thread.mode, bundle.policy.in_app_browser, computer_on, bundle.policy.web_search);
    let defer_on = tools_defer_enabled(&eng.store);
    let (active_tools, deferred_pool, deferred_note) = build_initial_tool_state(&all_tools, defer_on, prompt);

    // Keep `messages[0]` (system) 100% byte-stable across turns so prompt caches (Anthropic, Gemini,
    // OpenAI, DeepSeek, xAI) never invalidate on per-turn recalled memory!
    let mut sys = format!(
        "You are an autonomous AI coding and computer-use assistant running inside Keystone.\nWorkspace folder: {}\nPermission mode: {} ({}).\nBe concise, accurate, and verify your changes.",
        project.path,
        thread.mode,
        match thread.mode.as_str() {
            "plan" => "read-only; do not mutate files or send desktop input",
            "full" => "full autonomous access",
            _ => "workspace edits and desktop actions allowed",
        }
    );
    if !bundle.rules_prompt.is_empty() {
        sys.push_str("\n\n");
        sys.push_str(&bundle.rules_prompt);
    }
    if !deferred_note.is_empty() {
        sys.push_str("\n\n");
        sys.push_str(&deferred_note);
    }

    // Per-turn recalled Keystone Memory is volatile — attach it to the newest user turn, NOT `system`.
    let mut recalled_memory_block = String::new();
    if eng.setting_bool("memory.inject", true) {
        let base_budget = eng.setting_i64("memory.budget", 600);
        let budget = if thread.turns > 0 { base_budget.max(1200) } else { base_budget };
        let (resolved_scope, _) = crate::runner::resolve_memory_scope_for_thread(eng, thread, &project.path);
        let scope = Some(resolved_scope.as_str());
        let proj_path = if thread.project_id.is_empty() { None } else { Some(project.path.as_str()) };
        let mut extra_files = memory::parse_files(&thread.touched_files);
        for a in attachments {
            if let Some(name) = a.get("name").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                extra_files.push(name.to_string());
            }
        }
        let mut query = String::new();
        if !thread.title.trim().is_empty() {
            query.push_str(thread.title.trim());
            query.push('\n');
        }
        query.push_str(prompt);
        let recalled = memory::recall_smart(&eng.store, &query, scope, proj_path, &extra_files, budget);
        if !recalled.block.trim().is_empty() {
            recalled_memory_block = recalled.block.trim().to_string();
        }
    }

    let mut messages: Vec<Value> = vec![json!({ "role": "system", "content": sys })];
    let prior = eng.store.events_after(&thread.id, 0);
    let last_compact = prior.iter().rposition(|ev| ev.kind == "compact" && ev.seq < turn_seq);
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
            messages.push(json!({ "role": "assistant", "content": "Understood — I have the locked-in plan, user answers, and verified workspace artifacts, and will continue seamlessly without redoing or re-asking anything already established." }));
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
        if ev.seq == turn_seq {
            continue;
        }
        match ev.kind.as_str() {
            "user" => {
                let txt = ev.data.get("text").and_then(|x| x.as_str()).unwrap_or("");
                if !txt.trim().is_empty() {
                    messages.push(json!({ "role": "user", "content": txt }));
                }
            }
            "text" => {
                let txt = ev.data.get("text").and_then(|x| x.as_str()).unwrap_or("");
                if !txt.trim().is_empty() {
                    messages.push(json!({ "role": "assistant", "content": txt }));
                }
            }
            _ => {}
        }
    }

    // Build current user message (multimodal when image attachments are present).
    let mut img_parts: Vec<Value> = vec![];
    for att in attachments {
        if att.get("kind").and_then(|x| x.as_str()) == Some("image") {
            let p = att.get("path").and_then(|x| x.as_str()).unwrap_or("");
            let mime = att.get("mime").and_then(|x| x.as_str()).unwrap_or("image/png");
            if let Ok(safe_p) = crate::security::resolve_allowed_attachment_path(&eng.data_dir, Some(Path::new(&project.path)), p) {
                if let Ok(bytes) = std::fs::read(&safe_p) {
                    img_parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{};base64,{}", mime, encode_base64(&bytes)) }
                    }));
                }
            }
        }
    }
    let user_prompt_content = if recalled_memory_block.is_empty() {
        prompt.to_string()
    } else {
        format!("{}\n\n{}", recalled_memory_block, prompt)
    };
    if img_parts.is_empty() {
        messages.push(json!({ "role": "user", "content": user_prompt_content }));
    } else {
        let mut parts = vec![json!({ "type": "text", "text": user_prompt_content })];
        parts.extend(img_parts);
        messages.push(json!({ "role": "user", "content": parts }));
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(300))
        .build();

    let mut out = TurnOutcome {
        ok: true,
        error: None,
        model: Some(chosen_model.to_string()),
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        ctx_tokens: 0,
        cost_usd: None,
        requests: 0,
        final_text: String::new(),
        edited_files: vec![],
    };
    let mut total_cost = 0.0f64;
    let mut saw_cost = false;

    live.set_steer_mode("live");
    let push_steers = |messages: &mut Vec<Value>, steers: Vec<crate::runner::QueuedMessage>| -> bool {
        let mut added = false;
        for sm in steers {
            let mut img_parts: Vec<Value> = vec![];
            for att in &sm.attachments {
                if att.get("kind").and_then(|x| x.as_str()) == Some("image") {
                    let p = att.get("path").and_then(|x| x.as_str()).unwrap_or("");
                    let mime = att.get("mime").and_then(|x| x.as_str()).unwrap_or("image/png");
                    if let Ok(safe_p) = crate::security::resolve_allowed_attachment_path(&eng.data_dir, Some(Path::new(&project.path)), p) {
                        if let Ok(bytes) = std::fs::read(&safe_p) {
                            img_parts.push(json!({
                                "type": "image_url",
                                "image_url": { "url": format!("data:{};base64,{}", mime, encode_base64(&bytes)) }
                            }));
                        }
                    }
                }
            }
            if img_parts.is_empty() {
                if !sm.text.trim().is_empty() {
                    messages.push(json!({ "role": "user", "content": sm.text }));
                    added = true;
                }
            } else {
                let mut parts = vec![json!({ "type": "text", "text": sm.text })];
                parts.extend(img_parts);
                messages.push(json!({ "role": "user", "content": parts }));
                added = true;
            }
        }
        added
    };

    for step in 0..48 {
        if live.cancelled.load(Ordering::SeqCst) {
            out.ok = false;
            out.error = Some("Stopped.".into());
            break;
        }
        out.requests += 1;
        let req_messages = apply_openrouter_cache_control(chosen_model, &messages);
        let mut payload = json!({
            "model": chosen_model,
            "messages": req_messages,
            "tools": active_tools,
            "stream": true,
            "stream_options": { "include_usage": true }
        });
        match effort {
            "none" => {
                payload["reasoning"] = json!({ "enabled": false });
            }
            "low" | "medium" | "high" | "xhigh" => {
                payload["reasoning"] = json!({ "effort": effort });
            }
            "max" => {
                payload["reasoning"] = json!({ "effort": "xhigh" });
            }
            _ => {}
        }

        let mut req = agent
            .post(&endpoint)
            .set("Authorization", &format!("Bearer {}", api_key))
            .set("Content-Type", "application/json")
            .set("HTTP-Referer", "https://keystone.local")
            .set("X-Title", "Keystone");
        let ml = chosen_model.to_ascii_lowercase();
        if ml.starts_with("x-ai/") || ml.contains("grok") {
            req = req.set("x-grok-conv-id", &thread.id);
        }
        let resp = req.send_json(payload);

        let resp = match resp {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                let msg = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|v| v.pointer("/error/message").and_then(|x| x.as_str()).map(String::from))
                    .unwrap_or_else(|| truncate(body.trim(), 280));
                return Err(format!("OpenRouter HTTP {}: {}", code, msg));
            }
            Err(ureq::Error::Transport(e)) => return Err(format!("OpenRouter network error: {}", e)),
        };

        let msg_id = format!("{}:or:{}", turn_seq, step);
        let think_id = format!("{}:or:r{}", turn_seq, step);
        let mut text_acc = String::new();
        let mut think_acc = String::new();
        // index -> (id, name, args_json)
        let mut tc_map: BTreeMap<usize, (String, String, String)> = BTreeMap::new();

        let reader = BufReader::new(resp.into_reader());
        for line in reader.lines() {
            if live.cancelled.load(Ordering::SeqCst) || live.has_steers() {
                break;
            }
            let Ok(line) = line else { break };
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(':') {
                continue;
            }
            let Some(data) = trimmed.strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if data == "[DONE]" {
                break;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(err) = v.pointer("/error/message").and_then(|x| x.as_str()) {
                return Err(format!("OpenRouter error: {}", err));
            }
            if let Some(m) = v.get("model").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                out.model = Some(m.to_string());
            }
            if let Some(u) = v.get("usage").filter(|x| x.is_object()) {
                let pt = u.get("prompt_tokens").and_then(|x| x.as_i64()).unwrap_or(0);
                let cr = u.pointer("/prompt_tokens_details/cached_tokens").and_then(|x| x.as_i64()).unwrap_or(0);
                let ct = u.get("completion_tokens").and_then(|x| x.as_i64()).unwrap_or(0);
                out.input_tokens += (pt - cr).max(0);
                out.cache_read_tokens += cr;
                out.output_tokens += ct;
                out.ctx_tokens = pt + ct;
                if let Some(c) = u.get("cost").and_then(|x| x.as_f64()) {
                    total_cost += c;
                    saw_cost = true;
                }
            }
            if let Some(delta) = v.pointer("/choices/0/delta") {
                if let Some(r) = delta
                    .get("reasoning")
                    .or_else(|| delta.get("reasoning_content"))
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                {
                    think_acc.push_str(r);
                    on_event(TurnEvent::Delta { id: &think_id, kind: "thinking", text: r });
                }
                if let Some(c) = delta.get("content").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                    text_acc.push_str(c);
                    on_event(TurnEvent::Delta { id: &msg_id, kind: "text", text: c });
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(|x| x.as_array()) {
                    for tc in tcs {
                        let idx = tc.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                        let entry = tc_map.entry(idx).or_insert_with(|| (String::new(), String::new(), String::new()));
                        if let Some(id) = tc.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                            entry.0 = id.to_string();
                        }
                        if let Some(name) = tc.pointer("/function/name").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                            entry.1.push_str(name);
                        }
                        if let Some(a) = tc.pointer("/function/arguments").and_then(|x| x.as_str()) {
                            entry.2.push_str(a);
                        }
                    }
                }
            }
        }

        if !think_acc.trim().is_empty() {
            on_event(TurnEvent::Thinking { id: &think_id, text: &think_acc });
        }
        if !text_acc.trim().is_empty() {
            on_event(TurnEvent::Text { id: &msg_id, text: &text_acc });
            out.final_text = text_acc.clone();
        }

        if live.cancelled.load(Ordering::SeqCst) {
            break;
        }
        if tc_map.is_empty() {
            let steers = live.take_steers();
            if !steers.is_empty() {
                if !text_acc.trim().is_empty() {
                    messages.push(json!({ "role": "assistant", "content": text_acc }));
                }
                if push_steers(&mut messages, steers) {
                    live.set_phase(&eng.store, &thread.id, "Pivoting to steer", chosen_model);
                    continue;
                }
            }
            break;
        }

        // Record assistant message with tool_calls and execute each tool.
        let mut assistant_calls = vec![];
        let mut tool_results: Vec<(String, String, Option<(String, String)>)> = vec![];
        let mut steered_mid_batch = false;
        for (idx, (raw_id, name, raw_args)) in tc_map {
            let call_id = if raw_id.is_empty() { format!("call_{}_{}", step, idx) } else { raw_id };
            let parsed_args: Value = serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({}));
            assistant_calls.push(json!({
                "id": call_id,
                "type": "function",
                "function": { "name": name, "arguments": if raw_args.is_empty() { "{}".to_string() } else { raw_args.clone() } }
            }));
            // If user steered mid-batch, skip remaining queued tool calls cleanly while still returning
            // matching `role: "tool"` entries so the next LLM step satisfies OpenAI/OpenRouter schemas.
            if steered_mid_batch || live.has_steers() {
                steered_mid_batch = true;
                tool_results.push((
                    call_id,
                    "Skipped because the user steered this turn mid-batch. Follow the user's new instruction immediately.".into(),
                    None,
                ));
                continue;
            }
            // Unwrap cache-stable `tool_call` gateway wrapper so approvals and UI reflect the real inner tool.
            let (eff_name, eff_args, bad_wrapper) = if name == "tool_call" {
                let inner_name = parsed_args.get("name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                let inner_args = match parsed_args.get("arguments") {
                    Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({})),
                    Some(v) if v.is_object() => v.clone(),
                    _ => json!({}),
                };
                if inner_name.is_empty() || inner_name == "tool_call" || inner_name == "tool_search" {
                    (name.clone(), parsed_args.clone(), Some("Invalid deferred tool name in `tool_call`.".to_string()))
                } else {
                    (inner_name, inner_args, None)
                }
            } else {
                (name.clone(), parsed_args.clone(), None)
            };

            let ui_id = format!("{}:tc:{}:{}", turn_seq, step, call_id);
            let sum = eff_args
                .get("command")
                .or_else(|| eff_args.get("path"))
                .or_else(|| eff_args.get("url"))
                .or_else(|| eff_args.get("action"))
                .or_else(|| eff_args.get("query"))
                .or_else(|| eff_args.get("target"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            on_event(TurnEvent::ToolStart { id: &ui_id, name: &eff_name, summary: &sum, input: Some(&eff_args) });

            let mut cancelled_by_user = false;
            let (ok, output, img) = if let Some(err) = bad_wrapper {
                (false, err, None)
            } else if eff_name == "tool_search" {
                let q = eff_args.get("query").and_then(|x| x.as_str()).unwrap_or("");
                let mr = eff_args.get("max_results").and_then(|x| x.as_u64()).unwrap_or(6) as usize;
                let res = search_deferred_tools(&deferred_pool, q, mr);
                (true, serde_json::to_string_pretty(&res).unwrap_or_default(), None)
            } else {
                let kind = if eff_name == "run_command" {
                    "command"
                } else if crate::approvals::is_file_edit_tool(&eff_name) {
                    "file_change"
                } else {
                    "tool"
                };
                let cmd_str = eff_args.get("command").and_then(|x| x.as_str()).unwrap_or("");
                let dec = crate::approvals::check_or_prompt(
                    eng,
                    &thread.id,
                    &project.id,
                    "openrouter",
                    &thread.mode,
                    kind,
                    &eff_name,
                    cmd_str,
                    &project.path,
                    "",
                    eff_args.clone(),
                    false,
                    Some(&live.cancelled),
                );
                if dec.action == "cancel" {
                    cancelled_by_user = true;
                }
                if dec.is_allowed() {
                    // Execute directly (including deferred tools) WITHOUT mutating `active_tools` so
                    // the top-level `tools` prefix stays byte-stable for prompt caching!
                    execute_tool(eng, project, &thread.id, &thread.mode, bundle, &eff_name, &eff_args, &mut out.edited_files)
                } else {
                    let msg = if !dec.reason.is_empty() {
                        format!("Denied by user: {}", dec.reason)
                    } else {
                        "Denied by user in Keystone.".into()
                    };
                    (false, msg, None)
                }
            };
            on_event(TurnEvent::ToolEnd { id: &ui_id, ok, output: &output });
            tool_results.push((call_id, output, img));
            if cancelled_by_user {
                break;
            }
        }

        messages.push(json!({
            "role": "assistant",
            "content": if text_acc.is_empty() { Value::Null } else { Value::String(text_acc) },
            "tool_calls": assistant_calls,
        }));

        let mut follow_images: Vec<Value> = vec![];
        for (call_id, output, img) in tool_results {
            messages.push(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": output,
            }));
            if let Some((mime, b64)) = img {
                follow_images.push(json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{};base64,{}", mime, b64) }
                }));
            }
        }
        if !follow_images.is_empty() {
            let mut parts = vec![json!({ "type": "text", "text": "Here is the visual output from the previous tool call:" })];
            parts.extend(follow_images);
            messages.push(json!({ "role": "user", "content": parts }));
        }
        let post_steers = live.take_steers();
        if !post_steers.is_empty() && push_steers(&mut messages, post_steers) {
            live.set_phase(&eng.store, &thread.id, "Pivoting to steer", chosen_model);
        }
    }

    if saw_cost {
        out.cost_usd = Some(total_cost);
    } else if out.input_tokens > 0 || out.output_tokens > 0 {
        let live_cat = pricing::load_live_catalog(&eng.store);
        let builtin = crate::audit::default_prices();
        let used_model = out.model.as_deref().unwrap_or(chosen_model);
        if let Some(rp) = pricing::resolve_model_price("openrouter", used_model, &[], &live_cat, &builtin) {
            let c = (out.input_tokens as f64 * rp.input_per_m
                + out.cache_read_tokens as f64 * rp.cache_read_per_m
                + out.output_tokens as f64 * rp.output_per_m)
                / 1e6;
            out.cost_usd = Some(c);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openrouter_exposes_and_executes_memory_save_and_blocks_secrets() {
        let defs = tool_defs("plan", false, false, false);
        let names: Vec<&str> = defs
            .iter()
            .filter_map(|d| d.pointer("/function/name").and_then(|x| x.as_str()))
            .collect();
        assert!(names.contains(&"memory_search"));
        assert!(names.contains(&"memory_save"));
        assert!(names.contains(&"memory_update"));
        assert!(names.contains(&"memory_verify"));
        assert!(names.contains(&"memory_delete"));

        let dir = std::env::temp_dir().join(format!("ks-or-mem-{}", crate::util::new_id("t")));
        let _ = std::fs::remove_dir_all(&dir);
        let eng = Engine::open_at(dir.clone()).unwrap();
        let proj = Project {
            id: "p_cards".into(),
            path: dir.to_string_lossy().to_string(),
            name: "cards".into(),
            created_at: 0,
            opened_at: 0,
            pinned: false,
        };
        let bundle = crate::guardrails::materialize_runtime(&eng.data_dir, &eng.store, &proj, "openrouter", true);
        let mut edited = vec![];

        let (ok, msg, _) = execute_tool(
            &eng,
            &proj,
            "t_cards",
            "plan",
            &bundle,
            "memory_save",
            &json!({
                "title": "3D stack is Three.js",
                "body": "Card dispenser previewer uses Vite + Three.js in src/ (do not switch to OpenSCAD).",
                "kind": "invariant",
                "pinned": true,
                "files": "package.json, src/main.ts"
            }),
            &mut edited,
        );
        assert!(ok, "expected memory_save to succeed: {}", msg);
        let saved = eng.store.list_memories_filtered(Some("p_cards"), false);
        assert_eq!(saved.len(), 1);
        assert!(saved[0].pinned);
        assert!(saved[0].body.contains("Three.js"));

        // File-anchored note requesting global:true must stay scoped to project, never pollute global
        let (ok_demote, msg_demote, _) = execute_tool(
            &eng,
            &proj,
            "t_cards",
            "plan",
            &bundle,
            "memory_save",
            &json!({
                "title": "Lucky Draw servo layout",
                "body": "Four SG90 servos wired to PCA9685.",
                "files": "model.js",
                "global": true
            }),
            &mut edited,
        );
        assert!(ok_demote && msg_demote.contains("p_cards"), "expected demotion to p_cards: {}", msg_demote);
        assert!(eng.store.list_memories_filtered(Some("global"), false).is_empty());

        // Secret material must be refused
        let (ok_sec, msg_sec, _) = execute_tool(
            &eng,
            &proj,
            "t_cards",
            "plan",
            &bundle,
            "memory_save",
            &json!({ "title": "API key", "body": "sk-ant-1234567890abcdef" }),
            &mut edited,
        );
        assert!(!ok_sec && msg_sec.to_lowercase().contains("secret"));

        drop(eng);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tool_deferral_is_byte_stable_across_prompts_and_returns_schemas_without_mutating() {
        let all = tool_defs("edit", true, true, true);
        assert!(all.len() >= 25, "expected full OpenRouter catalog, got {}", all.len());

        // 1. Different prompts MUST produce byte-identical active_tools & system catalog note for prompt caching!
        let (active_a, deferred_a, note_a) = build_initial_tool_state(&all, true, "Refactor src/App.vue to split the sidebar");
        let (active_b, deferred_b, note_b) = build_initial_tool_state(&all, true, "Take a desktop screenshot and search the web");
        assert_eq!(active_a, active_b, "active_tools must stay byte-stable across different prompts");
        assert_eq!(deferred_a.len(), deferred_b.len());
        assert_eq!(note_a, note_b, "system catalog note must stay byte-stable across different prompts");

        assert!(active_a.len() <= 10, "expected lean core + tool_search + tool_call, got {}", active_a.len());
        assert!(active_a.iter().any(|t| tool_def_name(t) == "ask_user"));
        assert!(deferred_a.len() >= 16, "expected specialized tools deferred, got {}", deferred_a.len());
        assert!(active_a.iter().any(|t| tool_def_name(t) == "tool_search"));
        assert!(active_a.iter().any(|t| tool_def_name(t) == "tool_call"));
        assert!(note_a.contains("Deferred tools") && note_a.contains("desktop") && note_a.contains("browser"));

        let full_bytes = Value::Array(all.clone()).to_string().len();
        let active_bytes = Value::Array(active_a.clone()).to_string().len();
        assert!(
            active_bytes * 2 < full_bytes,
            "deferred active schemas ({} bytes) should be >50% smaller than full ({} bytes)",
            active_bytes,
            full_bytes
        );

        // 2. search_deferred_tools returns full parameter schemas WITHOUT mutating active_tools
        let res = search_deferred_tools(&deferred_a, "browser", 5);
        let matches = res["matches"].as_array().unwrap();
        let names: Vec<&str> = matches.iter().filter_map(|x| x["name"].as_str()).collect();
        assert!(names.contains(&"browser_open") && names.contains(&"browser_screenshot"));
        assert!(matches.iter().all(|m| m["parameters"].is_object()));

        // 3. Turning deferral off exposes the entire catalog eagerly
        let (active_off, deferred_off, note_off) = build_initial_tool_state(&all, false, "hi");
        assert_eq!(active_off.len(), all.len());
        assert!(deferred_off.is_empty() && note_off.is_empty());
    }

    #[test]
    fn openrouter_cache_control_breakpoints_and_restorable_log_offload() {
        let msgs = vec![
            json!({ "role": "system", "content": "Static system prompt" }),
            json!({ "role": "user", "content": "First user turn" }),
            json!({ "role": "assistant", "content": Value::Null, "tool_calls": [{ "id": "c1" }] }),
            json!({ "role": "tool", "tool_call_id": "c1", "content": "Tool output 1" }),
            json!({ "role": "assistant", "content": "Assistant reply 1" }),
            json!({ "role": "user", "content": "Second user turn" }),
        ];

        // Anthropic Claude gets <= 3 explicit ephemeral breakpoints (system + rolling anchor + latest)
        let claude_msgs = apply_openrouter_cache_control("anthropic/claude-sonnet-4.6", &msgs);
        let count_cc = |arr: &[Value]| -> usize {
            arr.iter()
                .filter_map(|m| m.get("content").and_then(|c| c.as_array()))
                .flatten()
                .filter(|p| p.pointer("/cache_control/type").and_then(|x| x.as_str()) == Some("ephemeral"))
                .count()
        };
        assert_eq!(count_cc(&claude_msgs), 3);
        assert!(claude_msgs[0]["content"][0]["cache_control"]["type"] == "ephemeral");
        assert!(claude_msgs[5]["content"][0]["cache_control"]["type"] == "ephemeral");
        assert!(claude_msgs[2]["content"].is_null(), "null tool-call assistant content must stay null");

        // Gemini gets system + latest non-tool message breakpoints
        let gemini_msgs = apply_openrouter_cache_control("google/gemini-3.1-pro-preview", &msgs);
        assert_eq!(count_cc(&gemini_msgs), 2);

        // OpenAI / openrouter/auto do NOT get cache_control injected
        let oai_msgs = apply_openrouter_cache_control("openai/gpt-5.4", &msgs);
        assert_eq!(count_cc(&oai_msgs), 0);
        let auto_msgs = apply_openrouter_cache_control("openrouter/auto", &msgs);
        assert_eq!(count_cc(&auto_msgs), 0);

        // Restorable file offload writes full log under <data_dir>/runs/ and resolve_readable_path allows reading it
        let dir = std::env::temp_dir().join(format!("ks-or-offload-{}", crate::util::new_id("t")));
        let ws = dir.join("ws");
        let data = dir.join("data");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let big = (1..=600).map(|i| format!("log line #{:04}: deterministic payload data", i)).collect::<Vec<_>>().join("\n");
        let preview = offload_large_output(&data, "pytest", &big, 4_000);
        assert!(preview.contains("saved to "));
        assert!(preview.contains("read_file"));

        let runs_dir = data.join("runs");
        let log_file = std::fs::read_dir(&runs_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.extension().and_then(|e| e.to_str()) == Some("log"))
            .expect("expected offloaded .log file");
        assert_eq!(std::fs::read_to_string(&log_file).unwrap(), big);
        assert!(resolve_readable_path(&ws, &data, log_file.to_str().unwrap()).is_ok());

        // Non-.log files inside data_dir must still be blocked
        let secret = data.join("keystone.db");
        std::fs::write(&secret, "db").unwrap();
        assert!(resolve_readable_path(&ws, &data, secret.to_str().unwrap()).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
