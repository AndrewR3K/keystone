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

fn tool_defs(mode: &str, in_app_browser: bool, computer_use: bool) -> Vec<Value> {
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
    ];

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
    let p = PathBuf::from(rel);
    let full = if p.is_absolute() { p } else { root.join(p) };
    let norm_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if let Ok(canon) = std::fs::canonicalize(&full) {
        if !canon.starts_with(&norm_root) {
            return Err("Path escapes the workspace folder.".into());
        }
        return Ok(canon);
    }
    if rel.contains("..") {
        return Err("Relative '..' path traversal is not allowed.".into());
    }
    Ok(full)
}

fn is_secret_env_path(rel: &str) -> bool {
    let fname = Path::new(rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if fname == ".env" {
        return true;
    }
    if fname.starts_with(".env.") {
        return !matches!(fname.as_str(), ".env.example" | ".env.sample" | ".env.template");
    }
    false
}

fn execute_tool(
    eng: &Engine,
    project: &Project,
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
            match resolve_ws_path(root, &rel) {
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
            let mut cmd = if cfg!(windows) {
                let mut c = command(Path::new("powershell.exe"));
                c.args(["-NoProfile", "-NonInteractive", "-Command", &cmd_str]);
                c
            } else {
                let mut c = command(Path::new("/bin/sh"));
                c.args(["-c", &cmd_str]);
                c
            };
            cmd.current_dir(root);
            match cmd.output() {
                Ok(o) => {
                    let mut text = String::from_utf8_lossy(&o.stdout).to_string();
                    let err = String::from_utf8_lossy(&o.stderr);
                    if !err.trim().is_empty() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&err);
                    }
                    let code = o.status.code().unwrap_or(-1);
                    let out = format!("{}\n[exit code: {}]", truncate_middle(text.trim(), 12_000), code);
                    (o.status.success(), out, None)
                }
                Err(e) => (false, format!("Command failed: {}", e), None),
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
                    .map(|m| format!("## {}\n{}", m.title, truncate(&m.body, 1200)))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                (true, txt, None)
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
        "browser_open" | "browser_screenshot" | "browser_read" => {
            let act = name.strip_prefix("browser_").unwrap_or("read");
            match browser::call_remote(&eng.data_dir, act, args.clone()) {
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
        t if t.starts_with("desktop_") => {
            let act = t.strip_prefix("desktop_").unwrap_or("status");
            if mode == "plan" && matches!(act, "mouse" | "type" | "key" | "click_element" | "launch") {
                return (false, "Read-only Plan mode blocks desktop input actions. Switch thread mode to Edit or Full.".into(), None);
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

    let mut messages: Vec<Value> = vec![json!({ "role": "system", "content": sys })];
    let prior = eng.store.events_after(&thread.id, 0);
    for ev in &prior {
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
            if let Ok(bytes) = std::fs::read(p) {
                img_parts.push(json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{};base64,{}", mime, encode_base64(&bytes)) }
                }));
            }
        }
    }
    if img_parts.is_empty() {
        messages.push(json!({ "role": "user", "content": prompt }));
    } else {
        let mut parts = vec![json!({ "type": "text", "text": prompt })];
        parts.extend(img_parts);
        messages.push(json!({ "role": "user", "content": parts }));
    }

    let tools = tool_defs(&thread.mode, bundle.policy.in_app_browser, computer_on);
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

    for step in 0..32 {
        if live.cancelled.load(Ordering::SeqCst) {
            out.ok = false;
            out.error = Some("Stopped.".into());
            break;
        }
        out.requests += 1;
        let mut payload = json!({
            "model": chosen_model,
            "messages": messages,
            "tools": tools,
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

        let resp = agent
            .post(&endpoint)
            .set("Authorization", &format!("Bearer {}", api_key))
            .set("Content-Type", "application/json")
            .set("HTTP-Referer", "https://keystone.local")
            .set("X-Title", "Keystone")
            .send_json(payload);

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
            if live.cancelled.load(Ordering::SeqCst) {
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

        if tc_map.is_empty() || live.cancelled.load(Ordering::SeqCst) {
            break;
        }

        // Record assistant message with tool_calls and execute each tool.
        let mut assistant_calls = vec![];
        let mut tool_results: Vec<(String, String, Option<(String, String)>)> = vec![];
        for (idx, (raw_id, name, raw_args)) in tc_map {
            let call_id = if raw_id.is_empty() { format!("call_{}_{}", step, idx) } else { raw_id };
            let parsed_args: Value = serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({}));
            assistant_calls.push(json!({
                "id": call_id,
                "type": "function",
                "function": { "name": name, "arguments": if raw_args.is_empty() { "{}".to_string() } else { raw_args.clone() } }
            }));
            let ui_id = format!("{}:tc:{}:{}", turn_seq, step, call_id);
            let sum = parsed_args
                .get("command")
                .or_else(|| parsed_args.get("path"))
                .or_else(|| parsed_args.get("url"))
                .or_else(|| parsed_args.get("action"))
                .or_else(|| parsed_args.get("query"))
                .or_else(|| parsed_args.get("target"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            on_event(TurnEvent::ToolStart { id: &ui_id, name: &name, summary: &sum, input: Some(&parsed_args) });
            let kind = if name == "run_command" {
                "command"
            } else if crate::approvals::is_file_edit_tool(&name) {
                "file_change"
            } else {
                "tool"
            };
            let cmd_str = parsed_args.get("command").and_then(|x| x.as_str()).unwrap_or("");
            let dec = crate::approvals::check_or_prompt(
                eng,
                &thread.id,
                &project.id,
                "openrouter",
                &thread.mode,
                kind,
                &name,
                cmd_str,
                &project.path,
                "",
                parsed_args.clone(),
                false,
                Some(&live.cancelled),
            );
            let (ok, output, img) = if dec.is_allowed() {
                execute_tool(eng, project, &thread.mode, bundle, &name, &parsed_args, &mut out.edited_files)
            } else {
                let msg = if !dec.reason.is_empty() {
                    format!("Denied by user: {}", dec.reason)
                } else {
                    "Denied by user in Keystone.".into()
                };
                (false, msg, None)
            };
            on_event(TurnEvent::ToolEnd { id: &ui_id, ok, output: &output });
            tool_results.push((call_id, output, img));
            if dec.action == "cancel" {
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
