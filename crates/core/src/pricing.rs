//! Live model pricing catalog & per-model cost enrichment.
//!
//! Keeps model pricing current automatically by syncing OpenRouter's public `/api/v1/models`
//! pricing catalog (zero API key required, covers Anthropic, OpenAI, Google, xAI, DeepSeek,
//! Meta, Mistral, Qwen, and hundreds of models) into SQLite, merged with user overrides and
//! an up-to-date built-in fallback table.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::audit::{default_prices, Price};
use crate::seats::ModelInfo;
use crate::store::Store;
use crate::util::now_ms;

const LIVE_CATALOG_TTL_MS: i64 = 6 * 60 * 60 * 1000; // 6 hours
static LIVE_REFRESHING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveModelEntry {
    pub id: String,
    pub name: String,
    pub ctx: i64,
    pub input_per_m: f64,
    pub output_per_m: f64,
    #[serde(default)]
    pub cache_read_per_m: f64,
    #[serde(default)]
    pub cache_write_per_m: f64,
    #[serde(default)]
    pub supports_image_out: bool,
    #[serde(default)]
    pub supports_tools: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedPrice {
    pub input_per_m: f64,
    pub output_per_m: f64,
    pub cache_read_per_m: f64,
    pub source: &'static str, // "custom" | "live" | "builtin" | "local"
    pub label: String,
}

fn parse_per_token_to_per_m(v: Option<&Value>) -> Option<f64> {
    let raw = v?;
    let n = if let Some(s) = raw.as_str() {
        s.trim().parse::<f64>().ok()?
    } else {
        raw.as_f64()?
    };
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some((n * 1_000_000.0 * 10_000.0).round() / 10_000.0)
}

/// Parse OpenRouter `/api/v1/models` JSON into compact cached entries.
pub fn parse_openrouter_models_json(v: &Value) -> Vec<LiveModelEntry> {
    let Some(arr) = v.get("data").and_then(|x| x.as_array()) else {
        return vec![];
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item.get("id").and_then(|x| x.as_str()).unwrap_or("").trim();
        if id.is_empty() {
            continue;
        }
        let name = item
            .get("name")
            .and_then(|x| x.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(id)
            .to_string();
        let ctx = item
            .get("context_length")
            .or_else(|| item.pointer("/top_provider/context_length"))
            .and_then(|x| x.as_i64())
            .unwrap_or(128_000);
        let pricing = item.get("pricing");
        let input_per_m = parse_per_token_to_per_m(pricing.and_then(|p| p.get("prompt"))).unwrap_or(-1.0);
        let output_per_m = parse_per_token_to_per_m(pricing.and_then(|p| p.get("completion"))).unwrap_or(-1.0);
        let cache_read_per_m = parse_per_token_to_per_m(pricing.and_then(|p| p.get("input_cache_read"))).unwrap_or(0.0);
        let cache_write_per_m = parse_per_token_to_per_m(pricing.and_then(|p| p.get("input_cache_write"))).unwrap_or(0.0);

        let supports_image_out = item
            .pointer("/architecture/output_modalities")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().any(|m| m.as_str() == Some("image")))
            .unwrap_or(false);
        let supports_tools = item
            .get("supported_parameters")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().any(|p| p.as_str() == Some("tools")))
            .unwrap_or(true);

        out.push(LiveModelEntry {
            id: id.to_string(),
            name,
            ctx,
            input_per_m,
            output_per_m,
            cache_read_per_m,
            cache_write_per_m,
            supports_image_out,
            supports_tools,
        });
    }
    out
}

/// Fetch live pricing & model catalog directly from OpenRouter's public `/api/v1/models` endpoint.
pub fn fetch_live_catalog(base_url: Option<&str>) -> Result<Vec<LiveModelEntry>, String> {
    let base = base_url
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("https://openrouter.ai/api/v1")
        .trim_end_matches('/');
    let url = format!("{}/models", base);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(12))
        .build();
    let resp = agent
        .get(&url)
        .set("Accept", "application/json")
        .set("HTTP-Referer", "https://keystone.local")
        .set("X-Title", "Keystone")
        .call()
        .map_err(|e| format!("Could not fetch live model prices: {}", e))?;
    let v: Value = resp.into_json().map_err(|e| format!("Invalid model catalog JSON: {}", e))?;
    let list = parse_openrouter_models_json(&v);
    if list.is_empty() {
        return Err("Model catalog returned 0 entries.".into());
    }
    Ok(list)
}

pub fn load_live_catalog(store: &Store) -> Vec<LiveModelEntry> {
    store
        .get_setting("prices.live_catalog")
        .and_then(|s| serde_json::from_str::<Vec<LiveModelEntry>>(&s).ok())
        .unwrap_or_default()
}

pub fn live_updated_at(store: &Store) -> i64 {
    store
        .get_setting("prices.live_updated_at")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0)
}

pub fn save_live_catalog(store: &Store, entries: &[LiveModelEntry]) -> i64 {
    let ts = now_ms();
    if let Ok(raw) = serde_json::to_string(entries) {
        let _ = store.set_setting("prices.live_catalog", &raw);
        let _ = store.set_setting("prices.live_updated_at", &ts.to_string());
    }
    ts
}

/// Synchronously refresh live prices from OpenRouter and persist to SQLite.
pub fn refresh_live_prices(store: &Store) -> Result<Value, String> {
    let custom_base = store.get_setting("openrouter.base_url");
    let list = fetch_live_catalog(custom_base.as_deref())?;
    let count = list.len();
    let updated_at = save_live_catalog(store, &list);
    Ok(json!({
        "ok": true,
        "count": count,
        "updated_at": updated_at,
        "source": "openrouter.ai/api/v1/models",
    }))
}

/// Non-blocking background sync if the live pricing cache is missing or >6h old.
pub fn maybe_refresh_background(data_dir: &Path, store: &Store) {
    let last = live_updated_at(store);
    if now_ms() - last < LIVE_CATALOG_TTL_MS && !load_live_catalog(store).is_empty() {
        return;
    }
    if LIVE_REFRESHING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let db_path = data_dir.join("keystone.db");
    let custom_base = store.get_setting("openrouter.base_url");
    std::thread::spawn(move || {
        if let Ok(list) = fetch_live_catalog(custom_base.as_deref()) {
            if let Ok(st) = Store::open(&db_path) {
                save_live_catalog(&st, &list);
            }
        }
        LIVE_REFRESHING.store(false, Ordering::SeqCst);
    });
}

/// Format a single USD-per-1M figure crisply (`$0.10`, `$1.25`, `$3`, `$15`).
pub fn fmt_usd_m(v: f64) -> String {
    if v <= 0.0001 {
        return "$0".into();
    }
    if v < 0.1 {
        let s = format!("{:.3}", v);
        format!("${}", s.trim_end_matches('0').trim_end_matches('.'))
    } else if (v - v.round()).abs() < 0.005 {
        format!("${}", v.round() as i64)
    } else {
        let s = format!("{:.2}", v);
        format!("${}", s.trim_end_matches('0').trim_end_matches('.'))
    }
}

pub fn format_price_label(input: f64, output: f64) -> String {
    if input <= 0.0001 && output <= 0.0001 {
        "Free".into()
    } else {
        format!("{}/{} /1M", fmt_usd_m(input), fmt_usd_m(output))
    }
}

/// Normalize a model slug so `claude-sonnet-4-6` and `anthropic/claude-sonnet-4.6` match reliably.
pub(crate) fn norm_slug(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    let no_tag = tail.split(':').next().unwrap_or(tail);
    let mut s = no_tag.replace(['.', '_', ' '], "-").replace(['(', ')'], "");
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    for suffix in ["-customtools", "-latest", "-thinking", "-xhigh", "-high", "-medium", "-low"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.to_string();
        }
    }
    s
}

/// Look up exact or pattern-matched pricing for any model across custom overrides, live OpenRouter cache, and built-ins.
pub fn resolve_model_price(
    seat_id: &str,
    model_id: &str,
    custom: &[Price],
    live: &[LiveModelEntry],
    builtin: &[Price],
) -> Option<ResolvedPrice> {
    if seat_id == "ollama" {
        return Some(ResolvedPrice {
            input_per_m: 0.0,
            output_per_m: 0.0,
            cache_read_per_m: 0.0,
            source: "local",
            label: "Free · local".into(),
        });
    }
    let trimmed = model_id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("default") {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    let needle = norm_slug(trimmed);

    // 1. User custom overrides take highest priority.
    if let Some(pr) = custom.iter().find(|p| {
        let pat = p.pattern.trim().to_ascii_lowercase();
        !pat.is_empty() && (lower.contains(&pat) || needle.contains(&norm_slug(&pat)))
    }) {
        return Some(ResolvedPrice {
            input_per_m: pr.input,
            output_per_m: pr.output,
            cache_read_per_m: pr.cache_read,
            source: "custom",
            label: format_price_label(pr.input, pr.output),
        });
    }

    // 2. Live OpenRouter catalog (exact match first, then normalized slug match).
    if let Some(e) = live.iter().find(|e| e.id.eq_ignore_ascii_case(trimmed) && e.input_per_m >= 0.0 && e.output_per_m >= 0.0) {
        return Some(ResolvedPrice {
            input_per_m: e.input_per_m,
            output_per_m: e.output_per_m,
            cache_read_per_m: e.cache_read_per_m,
            source: "live",
            label: format_price_label(e.input_per_m, e.output_per_m),
        });
    }
    if !needle.is_empty() {
        let mut best: Option<&LiveModelEntry> = None;
        for e in live {
            if e.input_per_m < 0.0 || e.output_per_m < 0.0 || e.id.ends_with(":free") {
                continue;
            }
            let en = norm_slug(&e.id);
            if en == needle {
                best = Some(e);
                break;
            }
            if best.is_none() && (en.starts_with(&needle) || needle.starts_with(&en)) && (en.len().abs_diff(needle.len()) <= 10) {
                best = Some(e);
            }
        }
        if let Some(e) = best {
            return Some(ResolvedPrice {
                input_per_m: e.input_per_m,
                output_per_m: e.output_per_m,
                cache_read_per_m: e.cache_read_per_m,
                source: "live",
                label: format_price_label(e.input_per_m, e.output_per_m),
            });
        }
    }

    // 3. Built-in pricing table (supports normalized dashes/dots/spaces/parens too).
    if let Some(pr) = builtin.iter().find(|p| {
        let pat = p.pattern.to_ascii_lowercase();
        lower.contains(&pat) || needle.contains(&norm_slug(&pat))
    }) {
        return Some(ResolvedPrice {
            input_per_m: pr.input,
            output_per_m: pr.output,
            cache_read_per_m: pr.cache_read,
            source: "builtin",
            label: format_price_label(pr.input, pr.output),
        });
    }
    None
}

/// Populate `input_per_m`, `output_per_m`, `cache_read_per_m`, `price_label`, and `price_source`
/// on every discovered model of a seat.
pub fn enrich_models(store: &Store, seat_id: &str, models: &mut [ModelInfo]) {
    let custom: Vec<Price> = store
        .get_setting("prices")
        .and_then(|s| serde_json::from_str::<Vec<Price>>(&s).ok())
        .unwrap_or_default();
    let live = load_live_catalog(store);
    let builtin = default_prices();

    for m in models.iter_mut() {
        if m.id == "openrouter/auto" {
            m.price_label = "Dynamic".into();
            m.price_source = "live".into();
            continue;
        }
        if let Some(rp) = resolve_model_price(seat_id, &m.id, &custom, &live, &builtin) {
            m.input_per_m = Some(rp.input_per_m);
            m.output_per_m = Some(rp.output_per_m);
            m.cache_read_per_m = if rp.cache_read_per_m > 0.0 { Some(rp.cache_read_per_m) } else { None };
            m.price_label = rp.label;
            m.price_source = rp.source.to_string();
        }
    }
}

/// Approximate per-image cost hint for image generation dropdowns.
pub fn image_model_cost_hint(model_id: &str) -> &'static str {
    let l = model_id.to_ascii_lowercase();
    if l.contains("nano-banana-3") {
        "~$0.06/img"
    } else if l.contains("nano-banana-2.1") || l.contains("flash-image") {
        "~$0.04/img"
    } else if l.contains("3-pro-image") {
        "~$0.08/img"
    } else if l.contains("flash-lite-image") {
        "~$0.02/img"
    } else if l.contains("gpt-image-1-mini") || l.contains("gpt-5-image-mini") {
        "~$0.02/img"
    } else if l.contains("gpt-image-1") || l.contains("gpt-5-image") {
        "~$0.04–$0.17/img"
    } else if l.contains("dall-e-3") {
        "~$0.04–$0.08/img"
    } else if l.contains("flux") {
        "~$0.03–$0.05/img"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_matches_live_openrouter_pricing() {
        let sample = json!({
            "data": [
                {
                    "id": "anthropic/claude-sonnet-4.6",
                    "name": "Anthropic: Claude Sonnet 4.6",
                    "context_length": 1000000,
                    "pricing": { "prompt": "0.000003", "completion": "0.000015", "input_cache_read": "0.0000003" }
                },
                {
                    "id": "openai/gpt-5.4",
                    "name": "OpenAI: GPT-5.4",
                    "context_length": 400000,
                    "pricing": { "prompt": "0.0000025", "completion": "0.000015" }
                }
            ]
        });
        let live = parse_openrouter_models_json(&sample);
        assert_eq!(live.len(), 2);
        let rp = resolve_model_price("claude", "claude-sonnet-4-6", &[], &live, &[]).unwrap();
        assert_eq!(rp.source, "live");
        assert_eq!(rp.label, "$3/$15 /1M");
        let rp2 = resolve_model_price("codex", "gpt-5.4", &[], &live, &[]).unwrap();
        assert_eq!(rp2.label, "$2.5/$15 /1M");
        let loc = resolve_model_price("ollama", "llama3.2:3b", &[], &live, &[]).unwrap();
        assert_eq!(loc.label, "Free · local");
    }
}
