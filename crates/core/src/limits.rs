//! Live subscription rate-limits, quota windows, credits, and overage status across CLIs & APIs:
//! - **Claude Code**: `rate_limit_event` (`unifiedWindows.five_hour`, `seven_day`, overage status) + non-secret plan tier.
//! - **Codex**: newest `~/.codex/sessions/.../*.jsonl` rollout `rate_limits` (`primary`, `secondary`, `credits`, `plan_type`, spend controls).
//! - **Gemini CLI**: Google Code Assist `loadCodeAssist` + `retrieveUserQuota` (per-model quota buckets, reset timestamps, tier & G1 credits) via Gemini CLI's own OAuth session, plus API-key / local session fallback.
//! - **GitHub Copilot**: `gh api /copilot_internal/user` (`copilot_plan`, `quota_reset_date_utc`, `quota_snapshots.premium_interactions` + overages).
//! - **OpenRouter**: `/api/v1/key` + `/api/v1/credits` (credit balance, key spend limit, daily/monthly usage).

use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use crate::util::{find_tool, home_dir, now_ms, run_capture};
use crate::Engine;

static COPILOT_REFRESHING: AtomicBool = AtomicBool::new(false);
static GEMINI_REFRESHING: AtomicBool = AtomicBool::new(false);
static OPENROUTER_REFRESHING: AtomicBool = AtomicBool::new(false);
static ANTIGRAVITY_REFRESHING: AtomicBool = AtomicBool::new(false);
const COPILOT_TTL_MS: i64 = 5 * 60 * 1000;
const GEMINI_TTL_MS: i64 = 3 * 60 * 1000;
const OPENROUTER_TTL_MS: i64 = 3 * 60 * 1000;
const ANTIGRAVITY_TTL_MS: i64 = 3 * 60 * 1000;

fn get_stored(eng: &Engine, key: &str) -> Option<Value> {
    eng.store
        .get_setting(key)
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
}

/// Parse an ISO-8601 / RFC-3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS(.fff)Z` or `YYYY-MM-DD`) into unix seconds.
pub fn parse_utc_timestamp(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() < 10 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (hh, mm, ss): (i64, i64, i64) = if s.len() >= 19 {
        (
            s.get(11..13)?.parse().ok()?,
            s.get(14..16)?.parse().ok()?,
            s.get(17..19)?.parse().ok()?,
        )
    } else {
        (0, 0, 0)
    };
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60 + ss)
}

/// Read strictly non-secret Claude subscription metadata (`subscriptionType`, `rateLimitTier`).
pub fn read_claude_plan_from(text: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(text).ok()?;
    let oauth = v.get("claudeAiOauth")?;
    let sub = oauth.get("subscriptionType").and_then(|x| x.as_str()).unwrap_or("").trim();
    let tier = oauth.get("rateLimitTier").and_then(|x| x.as_str()).unwrap_or("").trim();
    if sub.is_empty() && tier.is_empty() {
        return None;
    }
    Some(json!({
        "subscription_type": sub,
        "rate_limit_tier": tier,
    }))
}

fn read_claude_plan() -> Option<Value> {
    let text = std::fs::read_to_string(home_dir().join(".claude").join(".credentials.json")).ok()?;
    read_claude_plan_from(&text)
}

/// Extract the latest `payload.rate_limits` object from a Codex rollout JSONL chunk.
pub fn parse_codex_rollout_limits(text: &str) -> Option<Value> {
    for line in text.lines().rev() {
        if !line.contains("\"rate_limits\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if let Some(rl) = v.get("payload").and_then(|p| p.get("rate_limits")).filter(|x| x.is_object()) {
            if rl.get("primary").and_then(|x| x.as_object()).is_some()
                || rl.get("secondary").and_then(|x| x.as_object()).is_some()
                || rl.get("credits").and_then(|x| x.as_object()).is_some()
            {
                return Some(rl.clone());
            }
        }
    }
    None
}

/// Walk `~/.codex/sessions` and return `(mtime_ms, rate_limits)` from the newest rollout file that contains rate limits.
fn read_codex_latest() -> Option<(i64, Value)> {
    fn collect(dir: &Path, depth: usize, out: &mut Vec<(i64, PathBuf)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                if depth > 0 {
                    collect(&p, depth - 1, out);
                }
            } else if ent.file_name().to_string_lossy().ends_with(".jsonl") {
                let mtime = ent
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                out.push((mtime, p));
            }
        }
    }
    let root = home_dir().join(".codex").join("sessions");
    if !root.is_dir() {
        return None;
    }
    let mut files = vec![];
    collect(&root, 4, &mut files);
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (mtime, path) in files.into_iter().take(6) {
        let Ok(mut f) = std::fs::File::open(&path) else { continue };
        let Ok(meta) = f.metadata() else { continue };
        let len = meta.len();
        let take = len.min(512 * 1024);
        if f.seek(SeekFrom::Start(len - take)).is_err() {
            continue;
        }
        let mut buf = vec![];
        if f.read_to_end(&mut buf).is_err() {
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        if let Some(rl) = parse_codex_rollout_limits(&text) {
            return Some((mtime, rl));
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Gemini CLI quota (Google Code Assist `loadCodeAssist` + `retrieveUserQuota`)
// ---------------------------------------------------------------------------------------------

fn format_gemini_tier(raw_id: &str, raw_name: &str) -> String {
    let n = raw_name.trim();
    if !n.is_empty() {
        return n.to_string();
    }
    match raw_id.trim().to_ascii_lowercase().as_str() {
        "g1-ultra-tier" | "ultra-tier" => "AI Ultra".into(),
        "g1-pro-tier" | "pro-tier" => "AI Pro".into(),
        "standard-tier" => "Standard".into(),
        "free-tier" => "Free".into(),
        "legacy-tier" => "Legacy".into(),
        other if !other.is_empty() => other.replace('-', " "),
        _ => String::new(),
    }
}

fn gemini_bucket_family(model_id: &str) -> (&'static str, &'static str, i32) {
    let l = model_id.to_ascii_lowercase();
    if l.contains("flash-lite") || l.contains("lite") {
        ("Flash-Lite", "Lite", 2)
    } else if l.contains("pro") || l.contains("ultra") || l.contains("neon") || l.contains("carbon") {
        ("Pro models", "Pro", 0)
    } else if l.contains("flash") || l.contains("hydrogen") {
        ("Flash models", "Flash", 1)
    } else {
        ("Gemini models", "Gem", 3)
    }
}

/// Parse strictly non-secret Gemini Code Assist `loadCodeAssist` + `retrieveUserQuota` JSON into normalized quota windows.
pub fn parse_gemini_quota(load_res: &Value, quota_res: &Value) -> Option<Value> {
    let paid = load_res.get("paidTier").filter(|x| x.is_object());
    let cur = load_res.get("currentTier").filter(|x| x.is_object());
    let tier_obj = paid.or(cur);
    let tier_id = tier_obj.and_then(|t| t.get("id")).and_then(|x| x.as_str()).unwrap_or("");
    let tier_name = tier_obj.and_then(|t| t.get("name")).and_then(|x| x.as_str()).unwrap_or("");
    let plan = format_gemini_tier(tier_id, tier_name);

    let credits: i64 = paid
        .and_then(|t| t.get("availableCredits"))
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    c.get("creditAmount")
                        .and_then(|v| v.as_str().and_then(|s| s.parse::<i64>().ok()).or_else(|| v.as_i64()))
                })
                .sum()
        })
        .unwrap_or(0);

    let mut by_family: std::collections::BTreeMap<(i32, String), Value> = std::collections::BTreeMap::new();
    if let Some(buckets) = quota_res.get("buckets").and_then(|x| x.as_array()) {
        for b in buckets {
            let model_id = b.get("modelId").and_then(|x| x.as_str()).unwrap_or("").trim();
            if model_id.is_empty() {
                continue;
            }
            let Some(rem_frac) = b.get("remainingFraction").and_then(|x| x.as_f64()) else {
                continue;
            };
            let used_frac = (1.0 - rem_frac).clamp(0.0, 1.0);
            let reset_str = b.get("resetTime").and_then(|x| x.as_str()).unwrap_or("");
            let reset_at = parse_utc_timestamp(reset_str).unwrap_or(0);
            let rem_amount = b
                .get("remainingAmount")
                .and_then(|v| v.as_str().and_then(|s| s.parse::<i64>().ok()).or_else(|| v.as_i64()));
            let (family, short, rank) = gemini_bucket_family(model_id);
            let key = (rank, family.to_string());
            let entry = json!({
                "label": family,
                "short": short,
                "model_id": model_id,
                "used_fraction": used_frac,
                "remaining_fraction": rem_frac.clamp(0.0, 1.0),
                "remaining_amount": rem_amount,
                "reset_at": reset_at,
                "reset_time": reset_str,
            });
            // Keep the most-used (lowest remaining) bucket within each model family.
            let replace = match by_family.get(&key) {
                None => true,
                Some(prev) => used_frac > prev["used_fraction"].as_f64().unwrap_or(0.0),
            };
            if replace {
                by_family.insert(key, entry);
            }
        }
    }

    let buckets_out: Vec<Value> = by_family.into_values().collect();
    if buckets_out.is_empty() && plan.is_empty() && credits <= 0 {
        return None;
    }
    Some(json!({
        "plan": plan,
        "auth_mode": "oauth",
        "credits": credits,
        "buckets": buckets_out,
    }))
}

fn read_gemini_oauth_token() -> Option<(String, bool)> {
    let path = home_dir().join(".gemini").join("oauth_creds.json");
    let raw = std::fs::read_to_string(&path).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let tok = v.get("access_token").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if tok.is_empty() {
        return None;
    }
    let exp = v.get("expiry_date").and_then(|x| x.as_i64()).unwrap_or(0);
    let expired = exp > 0 && exp <= now_ms() + 60_000;
    Some((tok, expired))
}

fn call_code_assist(token: &str, method: &str, payload: &Value) -> Result<Value, u16> {
    let endpoint = std::env::var("CODE_ASSIST_ENDPOINT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://cloudcode-pa.googleapis.com".into());
    let ver = std::env::var("CODE_ASSIST_API_VERSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "v1internal".into());
    let url = format!("{}/{}:{}", endpoint.trim_end_matches('/'), ver, method);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(4))
        .timeout_read(Duration::from_secs(7))
        .build();
    match agent
        .post(&url)
        .set("Authorization", &format!("Bearer {}", token))
        .set("Content-Type", "application/json")
        .send_json(payload.clone())
    {
        Ok(r) => r.into_json::<Value>().map_err(|_| 500u16),
        Err(ureq::Error::Status(code, _)) => Err(code),
        Err(_) => Err(0),
    }
}

fn fetch_gemini_quota_with_token(token: &str) -> Result<Option<Value>, u16> {
    let env_proj = std::env::var("GOOGLE_CLOUD_PROJECT")
        .or_else(|_| std::env::var("GOOGLE_CLOUD_PROJECT_ID"))
        .unwrap_or_default();
    let mut load_req = json!({
        "metadata": {
            "ideType": "IDE_UNSPECIFIED",
            "platform": "PLATFORM_UNSPECIFIED",
            "pluginType": "GEMINI"
        }
    });
    if !env_proj.trim().is_empty() {
        load_req["cloudaicompanionProject"] = json!(env_proj.trim());
    }
    let load_res = call_code_assist(token, "loadCodeAssist", &load_req)?;
    let proj = load_res
        .get("cloudaicompanionProject")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            if env_proj.trim().is_empty() { None } else { Some(env_proj.trim().to_string()) }
        })
        .unwrap_or_default();
    let quota_res = if !proj.is_empty() {
        call_code_assist(token, "retrieveUserQuota", &json!({ "project": proj })).unwrap_or(json!({}))
    } else {
        json!({})
    };
    Ok(parse_gemini_quota(&load_res, &quota_res))
}

fn fetch_gemini_quota(allow_cli_refresh: bool) -> Option<Value> {
    if let Some((mut tok, expired)) = read_gemini_oauth_token() {
        if expired && allow_cli_refresh {
            if let Some(gem) = find_tool("gemini") {
                // Asking Gemini CLI to list models refreshes its OAuth token cleanly at 0 LLM tokens.
                let _ = run_capture(&gem, &["--list-models"], None, Duration::from_secs(10));
                if let Some((fresh, _)) = read_gemini_oauth_token() {
                    tok = fresh;
                }
            }
        }
        match fetch_gemini_quota_with_token(&tok) {
            Ok(Some(info)) => return Some(info),
            Err(401) if allow_cli_refresh => {
                if let Some(gem) = find_tool("gemini") {
                    let _ = run_capture(&gem, &["--list-models"], None, Duration::from_secs(10));
                    if let Some((fresh, _)) = read_gemini_oauth_token() {
                        if let Ok(Some(info)) = fetch_gemini_quota_with_token(&fresh) {
                            return Some(info);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    // Fallback: if Gemini is signed in via API key or Google account without Code Assist quota buckets.
    let has_env_key = std::env::var("GEMINI_API_KEY")
        .or_else(|_| std::env::var("GOOGLE_API_KEY"))
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let has_oauth_file = home_dir().join(".gemini").join("oauth_creds.json").is_file();
    if has_env_key || has_oauth_file {
        return Some(json!({
            "plan": if has_oauth_file { "Google account" } else { "API key" },
            "auth_mode": if has_oauth_file { "oauth" } else { "api_key" },
            "credits": 0,
            "buckets": [],
        }));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// OpenRouter credits & key usage limits
// ---------------------------------------------------------------------------------------------

pub fn parse_openrouter_quota(key_json: &Value, credits_json: &Value) -> Option<Value> {
    let kd = key_json.get("data").unwrap_or(key_json);
    let cd = credits_json.get("data").unwrap_or(credits_json);

    let limit = kd.get("limit").and_then(|x| x.as_f64());
    let limit_remaining = kd.get("limit_remaining").and_then(|x| x.as_f64());
    let usage = kd.get("usage").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let usage_daily = kd.get("usage_daily").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let usage_weekly = kd.get("usage_weekly").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let usage_monthly = kd.get("usage_monthly").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let is_free = kd.get("is_free_tier").and_then(|x| x.as_bool()).unwrap_or(false);

    let total_credits = cd.get("total_credits").and_then(|x| x.as_f64());
    let total_usage = cd.get("total_usage").and_then(|x| x.as_f64());
    let credits_remaining = match (total_credits, total_usage) {
        (Some(tot), Some(used)) => Some((tot - used).max(0.0)),
        _ => None,
    };

    if limit.is_none() && total_credits.is_none() && usage == 0.0 && !kd.is_object() {
        return None;
    }

    Some(json!({
        "plan": if is_free { "Free tier" } else { "Credits" },
        "is_free_tier": is_free,
        "usage_usd": usage,
        "usage_daily": usage_daily,
        "usage_weekly": usage_weekly,
        "usage_monthly": usage_monthly,
        "limit_usd": limit,
        "limit_remaining": limit_remaining,
        "credits_total": total_credits,
        "credits_used": total_usage,
        "credits_remaining": credits_remaining,
    }))
}

fn fetch_openrouter_quota(store: &crate::store::Store) -> Option<Value> {
    let (key, _) = crate::openrouter::resolve_key(store)?;
    let base = crate::openrouter::base_url(store);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(4))
        .timeout_read(Duration::from_secs(6))
        .build();
    let key_json = agent
        .get(&format!("{}/key", base))
        .set("Authorization", &format!("Bearer {}", key))
        .call()
        .ok()
        .and_then(|r| r.into_json::<Value>().ok())
        .unwrap_or(json!({}));
    let credits_json = agent
        .get(&format!("{}/credits", base))
        .set("Authorization", &format!("Bearer {}", key))
        .call()
        .ok()
        .and_then(|r| r.into_json::<Value>().ok())
        .unwrap_or(json!({}));
    parse_openrouter_quota(&key_json, &credits_json)
}

// ---------------------------------------------------------------------------------------------
// GitHub Copilot quota
// ---------------------------------------------------------------------------------------------

/// Parse strictly non-secret GitHub Copilot quota & overage fields from `gh api /copilot_internal/user`.
pub fn parse_copilot_quota(text: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(text).ok()?;
    let plan = v.get("copilot_plan").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let reset_utc = v
        .get("quota_reset_date_utc")
        .or_else(|| v.get("quota_reset_date"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let reset_at = parse_utc_timestamp(&reset_utc).unwrap_or(0);
    let snap = v.get("quota_snapshots");
    let prem = snap.and_then(|s| s.get("premium_interactions"));
    if plan.is_empty() && prem.is_none() {
        return None;
    }
    let pick_snap = |q: Option<&Value>| -> Value {
        let Some(q) = q else { return Value::Null };
        json!({
            "unlimited": q.get("unlimited").and_then(|x| x.as_bool()).unwrap_or(false),
            "entitlement": q.get("entitlement").and_then(|x| x.as_i64()).unwrap_or(0),
            "remaining": q.get("remaining").and_then(|x| x.as_i64()).unwrap_or(0),
            "percent_remaining": q.get("percent_remaining").and_then(|x| x.as_f64()).unwrap_or(100.0),
            "credits_used": q.get("credits_used").and_then(|x| x.as_i64()).unwrap_or(0),
            "overage_permitted": q.get("overage_permitted").and_then(|x| x.as_bool()).unwrap_or(false),
            "overage_count": q.get("overage_count").and_then(|x| x.as_i64()).unwrap_or(0),
            "overage_entitlement": q.get("overage_entitlement").and_then(|x| x.as_i64()).unwrap_or(0),
            "token_based_billing": q.get("token_based_billing").and_then(|x| x.as_bool()).unwrap_or(false),
        })
    };
    Some(json!({
        "plan": plan,
        "reset_date": reset_utc,
        "reset_at": reset_at,
        "premium": pick_snap(prem),
        "chat": pick_snap(snap.and_then(|s| s.get("chat"))),
    }))
}

fn fetch_copilot_quota() -> Option<Value> {
    let gh = find_tool("gh")?;
    let out = run_capture(&gh, &["api", "/copilot_internal/user"], None, Duration::from_secs(6))?;
    parse_copilot_quota(&out)
}

/// Extract `rate_limit_info` from Claude Code `stream-json` output lines.
pub fn parse_claude_stream_limits(text: &str) -> Option<Value> {
    let mut latest = None;
    for line in text.lines() {
        if !line.contains("\"rate_limit_event\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("type").and_then(|x| x.as_str()) == Some("rate_limit_event") {
            if let Some(info) = v.get("rate_limit_info").filter(|x| x.is_object()) {
                latest = Some(info.clone());
            }
        }
    }
    latest
}

/// Explicitly probe Claude Code for fresh 5h / weekly / overage rate limits (called only on user-initiated refresh).
fn probe_claude_limits(eng: &Engine) -> Option<Value> {
    let seat = eng.seats(false).into_iter().find(|s| s.id == "claude" && s.installed && !s.path.is_empty())?;
    let prog = PathBuf::from(&seat.path);
    let out = run_capture(
        &prog,
        &[
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--max-turns",
            "1",
            "--no-chrome",
            "--model",
            "haiku",
            "ok",
        ],
        None,
        Duration::from_secs(16),
    )?;
    let info = parse_claude_stream_limits(&out)?;
    let rec = json!({ "at": now_ms(), "info": info });
    let _ = eng.store.set_setting("limits.claude", &rec.to_string());
    Some(rec)
}

fn sync_codex_local(eng: &Engine) -> Option<Value> {
    let stored = get_stored(eng, "limits.codex");
    let prev_at = stored.as_ref().and_then(|v| v.get("at")).and_then(|x| x.as_i64()).unwrap_or(0);
    if let Some((mtime, rl)) = read_codex_latest() {
        if mtime > prev_at || stored.is_none() {
            let rec = json!({ "at": mtime, "info": rl });
            let _ = eng.store.set_setting("limits.codex", &rec.to_string());
            return Some(rec);
        }
    }
    stored
}

fn sync_copilot(eng: &Engine) -> Option<Value> {
    if let Some(info) = fetch_copilot_quota() {
        let rec = json!({ "at": now_ms(), "info": info });
        let _ = eng.store.set_setting("limits.copilot", &rec.to_string());
        return Some(rec);
    }
    get_stored(eng, "limits.copilot")
}

fn sync_gemini(eng: &Engine, allow_cli_refresh: bool) -> Option<Value> {
    if let Some(info) = fetch_gemini_quota(allow_cli_refresh) {
        let rec = json!({ "at": now_ms(), "info": info });
        let _ = eng.store.set_setting("limits.gemini", &rec.to_string());
        return Some(rec);
    }
    get_stored(eng, "limits.gemini")
}

fn sync_openrouter(eng: &Engine) -> Option<Value> {
    if crate::openrouter::resolve_key(&eng.store).is_none() {
        return None;
    }
    if let Some(info) = fetch_openrouter_quota(&eng.store) {
        let rec = json!({ "at": now_ms(), "info": info });
        let _ = eng.store.set_setting("limits.openrouter", &rec.to_string());
        return Some(rec);
    }
    get_stored(eng, "limits.openrouter")
}

/// Fast snapshot used by `/api/state`, `/api/seats`, and `/api/limits`.
/// Reads local Codex sessions synchronously (~1ms) and refreshes stale Copilot/Gemini/OpenRouter quotas in the background (0 LLM tokens).
pub fn snapshot(eng: &Engine) -> Value {
    let codex = sync_codex_local(eng).unwrap_or(Value::Null);

    let mut claude = get_stored(eng, "limits.claude").unwrap_or(Value::Null);
    if let Some(plan) = read_claude_plan() {
        if claude.is_object() {
            claude["plan"] = plan;
        } else {
            claude = json!({ "at": 0, "info": null, "plan": plan });
        }
    }

    let copilot = get_stored(eng, "limits.copilot").unwrap_or(Value::Null);
    let cop_at = copilot.get("at").and_then(|x| x.as_i64()).unwrap_or(0);
    if now_ms() - cop_at > COPILOT_TTL_MS
        && COPILOT_REFRESHING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    {
        let store_path = eng.data_dir.join("keystone.db");
        std::thread::spawn(move || {
            if let Some(info) = fetch_copilot_quota() {
                if let Ok(store) = crate::store::Store::open(&store_path) {
                    let rec = json!({ "at": now_ms(), "info": info });
                    let _ = store.set_setting("limits.copilot", &rec.to_string());
                }
            }
            COPILOT_REFRESHING.store(false, Ordering::SeqCst);
        });
    }

    let gemini = get_stored(eng, "limits.gemini").unwrap_or(Value::Null);
    let gem_at = gemini.get("at").and_then(|x| x.as_i64()).unwrap_or(0);
    if now_ms() - gem_at > GEMINI_TTL_MS
        && GEMINI_REFRESHING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    {
        let store_path = eng.data_dir.join("keystone.db");
        std::thread::spawn(move || {
            if let Some(info) = fetch_gemini_quota(true) {
                if let Ok(store) = crate::store::Store::open(&store_path) {
                    let rec = json!({ "at": now_ms(), "info": info });
                    let _ = store.set_setting("limits.gemini", &rec.to_string());
                }
            }
            GEMINI_REFRESHING.store(false, Ordering::SeqCst);
        });
    }

    let openrouter = if crate::openrouter::resolve_key(&eng.store).is_some() {
        let cur = get_stored(eng, "limits.openrouter").unwrap_or(Value::Null);
        let or_at = cur.get("at").and_then(|x| x.as_i64()).unwrap_or(0);
        if now_ms() - or_at > OPENROUTER_TTL_MS
            && OPENROUTER_REFRESHING
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            let store_path = eng.data_dir.join("keystone.db");
            std::thread::spawn(move || {
                if let Ok(store) = crate::store::Store::open(&store_path) {
                    if let Some(info) = fetch_openrouter_quota(&store) {
                        let rec = json!({ "at": now_ms(), "info": info });
                        let _ = store.set_setting("limits.openrouter", &rec.to_string());
                    }
                }
                OPENROUTER_REFRESHING.store(false, Ordering::SeqCst);
            });
        }
        cur
    } else {
        Value::Null
    };

    let antigravity = if crate::seats::find_antigravity_cli().is_some() {
        let cur = get_stored(eng, "limits.antigravity").unwrap_or(Value::Null);
        let agy_at = cur.get("at").and_then(|x| x.as_i64()).unwrap_or(0);
        if now_ms() - agy_at > ANTIGRAVITY_TTL_MS
            && ANTIGRAVITY_REFRESHING
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            let store_path = eng.data_dir.join("keystone.db");
            std::thread::spawn(move || {
                if let Some(info) = fetch_antigravity_quota() {
                    if let Ok(store) = crate::store::Store::open(&store_path) {
                        let rec = json!({ "at": now_ms(), "info": info });
                        let _ = store.set_setting("limits.antigravity", &rec.to_string());
                    }
                }
                ANTIGRAVITY_REFRESHING.store(false, Ordering::SeqCst);
            });
        }
        cur
    } else {
        Value::Null
    };

    json!({
        "claude": claude,
        "codex": codex,
        "antigravity": antigravity,
        "gemini": gemini,
        "copilot": copilot,
        "openrouter": openrouter,
    })
}

/// Parse `agy usage --json` stdout into normalized Antigravity quota buckets.
pub fn parse_antigravity_usage(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok().or_else(|| {
        trimmed
            .lines()
            .rev()
            .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
    })?;
    let data = v
        .pointer("/command/data")
        .or_else(|| v.get("data"))
        .unwrap_or(&v);
    let groups = data.get("groups").and_then(|x| x.as_array())?;
    let mut buckets: Vec<Value> = vec![];
    for g in groups {
        let gdesc = g.get("description").or_else(|| g.get("label")).and_then(|x| x.as_str()).unwrap_or("");
        for b in g.get("buckets").and_then(|x| x.as_array()).into_iter().flatten() {
            let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("");
            let rem = b
                .get("remaining_fraction")
                .or_else(|| b.get("remainingFraction"))
                .and_then(|x| x.as_f64())?;
            let used = (1.0 - rem).clamp(0.0, 1.0);
            let reset_str = b
                .get("reset_time")
                .or_else(|| b.get("resetTime"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let reset_at = parse_utc_timestamp(reset_str).filter(|&ts| ts > 86_400);
            let label = match id {
                "gemini-5h" => "Gemini 5-hour".to_string(),
                "gemini-weekly" => "Gemini weekly".to_string(),
                "3p-5h" => "Partner 5-hour".to_string(),
                "3p-weekly" => "Partner weekly".to_string(),
                _ => {
                    let bdesc = b.get("description").or_else(|| b.get("label")).and_then(|x| x.as_str()).unwrap_or("");
                    if !bdesc.is_empty() {
                        bdesc.to_string()
                    } else if !gdesc.is_empty() && !id.is_empty() {
                        format!("{} ({})", gdesc, id)
                    } else {
                        id.to_string()
                    }
                }
            };
            buckets.push(json!({
                "id": id,
                "label": label,
                "used_fraction": used,
                "remaining_fraction": rem.clamp(0.0, 1.0),
                "reset_at": reset_at,
            }));
        }
    }
    if buckets.is_empty() {
        return None;
    }
    let plan = data
        .get("plan")
        .or_else(|| data.get("tier"))
        .or_else(|| data.pointer("/account/plan"))
        .and_then(|x| x.as_str())
        .unwrap_or("Antigravity")
        .to_string();
    let credits = data
        .get("credits")
        .or_else(|| data.get("ai_credits"))
        .and_then(|x| x.as_i64());
    Some(json!({
        "plan": plan,
        "credits": credits,
        "buckets": buckets,
    }))
}

fn fetch_antigravity_quota() -> Option<Value> {
    let bin = crate::seats::find_antigravity_cli()?;
    let raw = run_capture(&bin, &["usage", "--json"], None, Duration::from_secs(10))?;
    parse_antigravity_usage(&raw)
}

pub fn sync_antigravity(eng: &Engine) -> Option<Value> {
    let info = fetch_antigravity_quota()?;
    let rec = json!({ "at": now_ms(), "info": info });
    let _ = eng.store.set_setting("limits.antigravity", &rec.to_string());
    Some(rec)
}

/// Explicit user-triggered refresh of live subscription limits, Gemini & Antigravity quotas, OpenRouter credits, and overages.
pub fn refresh(eng: &Engine, probe_claude: bool) -> Value {
    let _ = sync_codex_local(eng);
    let _ = sync_copilot(eng);
    let _ = sync_gemini(eng, true);
    let _ = sync_antigravity(eng);
    let _ = sync_openrouter(eng);
    if probe_claude {
        let _ = probe_claude_limits(eng);
    }
    snapshot(eng)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc3339_utc_to_unix() {
        assert_eq!(parse_utc_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_utc_timestamp("2027-01-01T00:00:00.000Z"), Some(1798761600));
        assert_eq!(parse_utc_timestamp("2027-01-01"), Some(1798761600));
        assert_eq!(parse_utc_timestamp("bad"), None);
    }

    #[test]
    fn parses_copilot_quota_and_overages() {
        let sample = r#"{
            "copilot_plan": "business",
            "quota_reset_date_utc": "2027-01-01T00:00:00.000Z",
            "quota_snapshots": {
                "premium_interactions": {
                    "overage_count": 12,
                    "overage_permitted": true,
                    "percent_remaining": 62.5,
                    "unlimited": false,
                    "credits_used": 112,
                    "remaining": 188,
                    "entitlement": 300,
                    "overage_entitlement": 500
                }
            }
        }"#;
        let q = parse_copilot_quota(sample).unwrap();
        assert_eq!(q["plan"], "business");
        assert_eq!(q["reset_at"], 1798761600);
        assert_eq!(q["premium"]["entitlement"], 300);
        assert_eq!(q["premium"]["remaining"], 188);
        assert_eq!(q["premium"]["overage_permitted"], true);
        assert_eq!(q["premium"]["overage_count"], 12);
    }

    #[test]
    fn parses_codex_rollout_limits_and_credits() {
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":14.5,"window_minutes":10080,"resets_at":1798323252},"secondary":null,"credits":{"has_credits":true,"unlimited":false,"balance":"25.00"},"plan_type":"prolite"}}}"#;
        let rl = parse_codex_rollout_limits(line).unwrap();
        assert_eq!(rl["plan_type"], "prolite");
        assert_eq!(rl["primary"]["used_percent"], 14.5);
        assert_eq!(rl["credits"]["balance"], "25.00");
    }

    #[test]
    fn parses_claude_rate_limit_event_and_overages() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","overageStatus":"rejected","overageDisabledReason":"org_level_disabled","isUsingOverage":false,"unifiedWindows":{"five_hour":{"utilization":0.54,"resetsAt":1797756600,"status":"allowed"},"seven_day":{"utilization":0.29,"resetsAt":1797793200,"status":"allowed"}}}}"#;
        let info = parse_claude_stream_limits(line).unwrap();
        assert_eq!(info["overageStatus"], "rejected");
        assert_eq!(info["unifiedWindows"]["five_hour"]["utilization"], 0.54);
        assert_eq!(info["unifiedWindows"]["seven_day"]["utilization"], 0.29);
    }

    #[test]
    fn parses_gemini_code_assist_buckets_and_tier() {
        let load = json!({
            "cloudaicompanionProject": "proj-123",
            "paidTier": {
                "id": "g1-pro-tier",
                "name": "Google AI Pro",
                "availableCredits": [{ "creditType": "GOOGLE_ONE_AI", "creditAmount": "1000" }]
            }
        });
        let quota = json!({
            "buckets": [
                { "modelId": "gemini-3.1-pro-preview", "remainingFraction": 0.72, "resetTime": "2027-01-01T00:00:00Z" },
                { "modelId": "gemini-3.8-flash", "remainingFraction": 0.94, "resetTime": "2027-01-01T00:00:00Z" },
                { "modelId": "gemini-3.5-flash-lite", "remainingFraction": 1.0, "resetTime": "2027-01-01T00:00:00Z" }
            ]
        });
        let parsed = parse_gemini_quota(&load, &quota).unwrap();
        assert_eq!(parsed["plan"], "Google AI Pro");
        assert_eq!(parsed["credits"], 1000);
        let buckets = parsed["buckets"].as_array().unwrap();
        assert_eq!(buckets.len(), 3);
        assert_eq!(buckets[0]["label"], "Pro models");
        assert!((buckets[0]["used_fraction"].as_f64().unwrap() - 0.28).abs() < 0.001);
        assert_eq!(buckets[0]["reset_at"], 1798761600);
    }

    #[test]
    fn parses_openrouter_key_and_credits() {
        let key = json!({ "data": { "usage": 3.5, "usage_daily": 0.42, "limit": 20.0, "limit_remaining": 16.5, "is_free_tier": false } });
        let cred = json!({ "data": { "total_credits": 25.0, "total_usage": 8.5 } });
        let parsed = parse_openrouter_quota(&key, &cred).unwrap();
        assert_eq!(parsed["plan"], "Credits");
        assert_eq!(parsed["credits_remaining"], 16.5);
        assert_eq!(parsed["limit_usd"], 20.0);
    }

    #[test]
    fn parses_antigravity_usage_json() {
        let sample = r#"{
            "command": {
                "data": {
                    "plan": "Google AI Pro",
                    "groups": [
                        {
                            "description": "Gemini models",
                            "buckets": [
                                { "id": "gemini-5h", "remaining_fraction": 0.65, "reset_time": "2027-01-01T00:00:00Z" },
                                { "id": "gemini-weekly", "remaining_fraction": 1.0, "reset_time": "1970-01-01T00:00:00Z" }
                            ]
                        },
                        {
                            "description": "Partner models",
                            "buckets": [
                                { "id": "3p-5h", "remaining_fraction": 0.80, "reset_time": "2027-01-01T00:00:00Z" }
                            ]
                        }
                    ]
                }
            }
        }"#;
        let parsed = parse_antigravity_usage(sample).unwrap();
        assert_eq!(parsed["plan"], "Google AI Pro");
        let buckets = parsed["buckets"].as_array().unwrap();
        assert_eq!(buckets.len(), 3);
        assert_eq!(buckets[0]["label"], "Gemini 5-hour");
        assert!((buckets[0]["used_fraction"].as_f64().unwrap() - 0.35).abs() < 0.001);
        assert_eq!(buckets[0]["reset_at"], 1798761600);
        assert!(buckets[1]["reset_at"].is_null());
        assert_eq!(buckets[2]["label"], "Partner 5-hour");
    }
}
