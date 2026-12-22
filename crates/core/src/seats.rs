//! Seat detection: which agent CLIs are installed locally, where, and what models they offer.
//! Keystone never stores credentials — each seat uses the CLI's own login.

use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::store::Store;
use crate::util::{find_tool, home_dir, run_capture, which};

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    /// light | standard | deep
    pub tier: String,
    pub ctx: i64,
    /// Optional usage/cost badge reported by the CLI (e.g. "0.33x", "1x", "15x" from Copilot).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub badge: String,
    /// API-equivalent or live price in USD per 1M input tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_per_m: Option<f64>,
    /// API-equivalent or live price in USD per 1M output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_per_m: Option<f64>,
    /// Optional cached input read price in USD per 1M tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_per_m: Option<f64>,
    /// Formatted cost label for dropdowns (e.g. "$3/$15 /1M", "Free · local").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub price_label: String,
    /// Where the price came from: "live" | "custom" | "builtin" | "local"
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub price_source: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Seat {
    pub id: String,
    pub name: String,
    pub vendor: String,
    /// agent (edits files, runs tools) | chat (text only) | tool (helper CLI, not a seat)
    pub kind: String,
    pub installed: bool,
    pub path: String,
    pub version: String,
    pub note: String,
    /// True when Keystone's adapter for this seat has been exercised end to end.
    pub verified: bool,
    pub models: Vec<ModelInfo>,
    pub install_hint: String,
    /// Hidden by the user: kept out of pickers, still listed under Seats.
    pub hidden: bool,
    /// How Keystone can add this CLI, if it can.
    pub install: Setup,
    /// How Keystone can remove this CLI, if it can.
    pub uninstall: Setup,
    /// Where to read about installing it by hand.
    pub docs_url: String,
    /// Whether the CLI is signed in and able to answer.
    pub auth: Auth,
    /// Setup actions Keystone can run for this seat in its own terminal:
    /// install, login, logout, open, start, pull.
    pub actions: Vec<String>,
}

/// What still stands between an installed seat and a working one.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Auth {
    /// ok | none | unknown
    pub state: String,
    /// What is missing when it isn't ok: signin | server | model
    pub need: String,
    /// One line for the seat card, such as "Signed in with ChatGPT".
    pub detail: String,
}

fn auth(state: &str, need: &str, detail: &str) -> Auth {
    Auth { state: state.into(), need: need.into(), detail: detail.into() }
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Read a Claude Code `auth status` reply.
pub fn parse_claude_auth(text: &str) -> Auth {
    let Ok(v) = serde_json::from_str::<Value>(text.trim()) else { return auth("unknown", "", "") };
    if v.get("loggedIn").and_then(|x| x.as_bool()) == Some(true) || matches!(v.get("authMethod").and_then(|x| x.as_str()), Some(m) if m != "none") {
        let plan = v.get("subscriptionType").and_then(|x| x.as_str()).unwrap_or("");
        let how = match v.get("authMethod").and_then(|x| x.as_str()).unwrap_or("") {
            "claude.ai" if !plan.is_empty() => format!("Signed in with Claude ({} plan)", plan),
            "claude.ai" => "Signed in with Claude".into(),
            "api_key" | "api_key_helper" => "Using an API key".into(),
            "third_party" => "Using a cloud provider".into(),
            _ => "Signed in".into(),
        };
        auth("ok", "", &how)
    } else {
        auth("none", "signin", "Not signed in")
    }
}

/// Read a `codex login status` reply: a line of plain words.
pub fn parse_status_line(text: &str) -> Auth {
    let clean = strip_ansi(text);
    let lower = clean.to_lowercase();
    if lower.contains("not logged in") || lower.contains("not authenticated") || lower.contains("logged out") {
        return auth("none", "signin", "Not signed in");
    }
    if let Some(line) = clean.lines().map(str::trim).find(|l| l.to_lowercase().starts_with("logged in")) {
        // Keep the method ("using ChatGPT"), drop anything that names the account.
        let short = line.split(" as ").next().unwrap_or(line).split('(').next().unwrap_or(line).trim();
        return auth("ok", "", &short.replacen("Logged in", "Signed in", 1));
    }
    auth("unknown", "", "")
}

/// Read Copilot CLI's `~/.copilot/config.json` (JSONC) to check whether a user is signed in.
/// Only checks presence of login entries; never keeps usernames or tokens.
pub fn parse_copilot_config(text: &str) -> Auth {
    let stripped: String = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let Ok(v) = serde_json::from_str::<Value>(&stripped) else {
        return auth("unknown", "", "");
    };
    let has_users = v.get("loggedInUsers").and_then(|x| x.as_array()).map(|a| !a.is_empty()).unwrap_or(false);
    let has_last = v.get("lastLoggedInUser").map(|x| x.is_object()).unwrap_or(false);
    let has_tokens = v.get("authTokens").and_then(|x| x.as_object()).map(|m| !m.is_empty()).unwrap_or(false);
    if has_users || has_last || has_tokens {
        auth("ok", "", "Signed in with GitHub")
    } else {
        auth("none", "signin", "Not signed in")
    }
}

/// Parse `agy login --status` output (and exit status).
pub fn parse_antigravity_auth(text: &str, exit_ok: bool) -> Auth {
    let clean = strip_ansi(text);
    let lower = clean.to_lowercase();
    if lower.contains("not logged in")
        || lower.contains("not signed in")
        || lower.contains("not authenticated")
        || lower.contains("logged out")
        || lower.contains("unauthenticated")
    {
        return auth("none", "signin", "Not signed in");
    }
    if exit_ok || lower.contains("logged in") || lower.contains("signed in") || lower.contains("authenticated") {
        let detail = if lower.contains("api key") {
            "Using an API key"
        } else if lower.contains("workspace") || lower.contains("enterprise") || lower.contains("sso") {
            "Signed in with Google Workspace"
        } else {
            "Signed in with Google"
        };
        return auth("ok", "", detail);
    }
    auth("none", "signin", "Not signed in")
}

/// Ask an installed CLI whether it is signed in. Only checks; never reads a credential's contents.
pub fn check_auth(seat_id: &str, path: &Path) -> Auth {
    let ask = |args: &[&str]| run_capture(path, args, None, Duration::from_secs(10)).unwrap_or_default();
    let has_env = |names: &[&str]| names.iter().any(|n| std::env::var_os(n).map(|v| !v.is_empty()).unwrap_or(false));
    match seat_id {
        "claude" => parse_claude_auth(&ask(&["auth", "status"])),
        "codex" => parse_status_line(&ask(&["login", "status"])),
        "antigravity" => match crate::util::run_capture_status(path, &["login", "--status"], None, Duration::from_secs(8)) {
            Some((exit_ok, combined)) => parse_antigravity_auth(&combined, exit_ok),
            None => auth("unknown", "", ""),
        },
        "gemini" => {
            let dir = home_dir().join(".gemini");
            let has_google_acct = std::fs::read_to_string(dir.join("google_accounts.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .and_then(|v| v.get("active").and_then(|x| x.as_str()).map(|s| !s.trim().is_empty()))
                .unwrap_or(false);
            if dir.join("oauth_creds.json").is_file() || has_google_acct {
                return auth("ok", "", "Signed in with Google");
            }
            if has_env(&["GEMINI_API_KEY", "GOOGLE_API_KEY"]) {
                return auth("ok", "", "Using an API key");
            }
            // Vertex AI and other non-browser methods leave their choice in the settings file.
            let picked = std::fs::read_to_string(dir.join("settings.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .and_then(|v| v["security"]["auth"]["selectedType"].as_str().map(String::from))
                .unwrap_or_default();
            match picked.as_str() {
                "" | "oauth-personal" => auth("none", "signin", "Not signed in"),
                _ => auth("unknown", "", ""),
            }
        }
        "copilot" => {
            if has_env(&["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"]) {
                return auth("ok", "", "Using a GitHub token from the environment");
            }
            let cfg = home_dir().join(".copilot").join("config.json");
            match std::fs::read_to_string(&cfg) {
                Ok(text) => parse_copilot_config(&text),
                Err(_) => auth("none", "signin", "Not signed in"),
            }
        }
        _ => auth("unknown", "", ""),
    }
}

fn finish(mut seat: Seat) -> Seat {
    if seat.installed && seat.kind == "agent" && seat.auth.state.is_empty() {
        seat.auth = check_auth(&seat.id, Path::new(&seat.path));
    }
    seat
}

/// One setup action Keystone offers for a seat. The command is fixed here, never taken from a request.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Setup {
    /// True when the button can run right now.
    pub available: bool,
    /// The exact command the button runs, shown to the user before they confirm.
    pub command: String,
    /// Why it isn't available, in plain words.
    pub reason: String,
}

/// The npm package that provides a seat's CLI, for the seats Keystone can install itself.
pub fn npm_package(seat_id: &str) -> Option<&'static str> {
    match seat_id {
        "claude" => Some("@anthropic-ai/claude-code"),
        "codex" => Some("@openai/codex"),
        "gemini" => Some("@google/gemini-cli"),
        "copilot" => Some("@github/copilot"),
        _ => None,
    }
}

fn docs_url(seat_id: &str) -> &'static str {
    match seat_id {
        "claude" => "https://code.claude.com/docs/en/setup",
        "codex" => "https://developers.openai.com/codex/cli",
        "gemini" => "https://github.com/google-gemini/gemini-cli",
        "antigravity" => "https://antigravity.google/product/antigravity-cli/",
        "copilot" => "https://docs.github.com/copilot/how-tos/set-up/install-copilot-cli",
        "ollama" => "https://ollama.com/download",
        "openrouter" => "https://openrouter.ai/keys",
        _ => "",
    }
}

/// True when `path` is the launcher npm created for a global install of `pkg`: the package folder
/// sits beside it (Windows) or under `../lib` (macOS, Linux).
pub fn npm_managed(path: &Path, pkg: &str) -> bool {
    let Some(bin_dir) = path.parent() else { return false };
    let rel: PathBuf = pkg.split('/').collect();
    if bin_dir.join("node_modules").join(&rel).is_dir() {
        return true;
    }
    bin_dir.parent().map(|prefix| prefix.join("lib").join("node_modules").join(&rel).is_dir()).unwrap_or(false)
}

/// Detect a crash/missing-binary message mistakenly printed by `--version` (e.g. broken npm optional deps).
fn looks_broken_output(s: &str) -> bool {
    let lc = s.to_ascii_lowercase();
    (lc.contains("enoent") && (lc.contains("spawn") || lc.contains("vendor") || lc.contains("node_modules")))
        || lc.contains("error: spawn")
        || lc.contains("module_not_found")
        || lc.contains("cannot find module")
        || lc.contains("dyld: library not loaded")
}

/// Fill in what Keystone can do about a seat: install it, remove it, or point at its docs.
fn decorate(mut seat: Seat, store: &Store, npm: Option<&Path>) -> Seat {
    if seat.installed && looks_broken_output(&seat.version) {
        seat.installed = false;
        seat.version.clear();
        seat.note = format!(
            "This copy of {} looks incomplete or broken (missing native binary). Click Set up to repair it.",
            seat.name
        );
        seat.auth = Auth::default();
    }
    seat.hidden = store.get_setting(&format!("seat.{}.hidden", seat.id)).map(|v| v == "1" || v == "true").unwrap_or(false);
    seat.docs_url = docs_url(&seat.id).to_string();
    seat.actions = crate::setup::actions_for(&seat);
    crate::pricing::enrich_models(store, &seat.id, &mut seat.models);
    if seat.id == "openrouter" {
        return seat;
    }
    if seat.id == "antigravity" {
        seat.install.command = crate::setup::antigravity_install_command().to_string();
        seat.install.available = !seat.installed;
        seat.uninstall.reason = "Antigravity CLI is installed with its own installer (typically ~/.local/bin/agy). Remove it from there.".into();
        return seat;
    }
    if seat.id == "ollama" {
        // Ollama ships its own installer script; Keystone runs it in a terminal the user can see.
        seat.install.command = crate::setup::ollama_install_command().to_string();
        seat.install.available = !seat.installed;
        seat.uninstall.reason = if cfg!(target_os = "macos") {
            "Ollama was installed with its own installer. Drag Ollama.app to Trash or run `brew uninstall ollama`.".into()
        } else {
            "Ollama was installed with its own installer. Remove it the same way (on Windows: Settings, Apps, Installed apps).".into()
        };
        return seat;
    }
    let Some(pkg) = npm_package(&seat.id) else {
        if seat.kind != "tool" {
            seat.install.reason = format!("{} comes with its own installer.", seat.name);
            seat.uninstall.reason = format!("{} was installed with its own installer. Remove it the same way.", seat.name);
        }
        return seat;
    };
    seat.install.command = format!("npm install -g --include=optional {}", pkg);
    seat.uninstall.command = format!("npm uninstall -g {}", pkg);
    if npm.is_none() {
        // Still offer automated guided-terminal setup even when Node.js/npm isn't installed yet
        // (native installer for Claude Code; Homebrew/fnm/winget Node LTS + npm for the rest).
        seat.install.available = !seat.installed;
        seat.install.command = crate::setup::bootstrap_install_command(&seat.id, pkg);
        if !seat.installed {
            seat.actions = vec!["install".into()];
        }
        if seat.installed && !npm_managed(Path::new(&seat.path), pkg) {
            seat.uninstall.reason = format!("This copy of {} wasn't installed with npm, so Keystone leaves it alone. Remove it with whatever installed it.", seat.name);
        } else {
            seat.uninstall.reason = "Needs Node.js (npm) to remove this copy.".into();
        }
        return seat;
    }
    seat.actions.retain(|a| a != "install");
    seat.install.available = !seat.installed;
    if seat.installed {
        if npm_managed(Path::new(&seat.path), pkg) {
            seat.uninstall.available = true;
        } else {
            seat.uninstall.reason = format!("This copy of {} wasn't installed with npm, so Keystone leaves it alone. Remove it with whatever installed it.", seat.name);
        }
    }
    seat
}

fn m(id: &str, label: &str, tier: &str, ctx: i64) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        label: label.into(),
        tier: tier.into(),
        ctx,
        badge: String::new(),
        input_per_m: None,
        output_per_m: None,
        cache_read_per_m: None,
        price_label: String::new(),
        price_source: String::new(),
    }
}

fn mb(id: &str, label: &str, tier: &str, ctx: i64, badge: &str) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        label: label.into(),
        tier: tier.into(),
        ctx,
        badge: badge.into(),
        input_per_m: None,
        output_per_m: None,
        cache_read_per_m: None,
        price_label: String::new(),
        price_source: String::new(),
    }
}

fn load_cached_models(store: &Store, seat_id: &str) -> Vec<ModelInfo> {
    store
        .get_setting(&format!("models.cache.{}", seat_id))
        .and_then(|s| serde_json::from_str::<Vec<ModelInfo>>(&s).ok())
        .unwrap_or_default()
}

fn save_cached_models(store: &Store, seat_id: &str, models: &[ModelInfo]) {
    if !models.is_empty() {
        if let Ok(raw) = serde_json::to_string(models) {
            let _ = store.set_setting(&format!("models.cache.{}", seat_id), &raw);
        }
    }
}

fn infer_tier(id: &str, price_cat: &str) -> &'static str {
    match price_cat.to_lowercase().as_str() {
        "low" => return "light",
        "medium" => return "standard",
        "high" | "very_high" => return "deep",
        _ => {}
    }
    let s = id.to_lowercase();
    if s == "auto" {
        return "standard";
    }
    let has = |tok: &str| s.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t == tok);
    if has("haiku") || has("lite") || has("mini") || has("nano") || has("luna") || has("spark") || has("hydrogen") {
        "light"
    } else if has("opus") || has("fable") || has("astra") || has("pro") || has("carbon") || has("ultra") {
        "deep"
    } else {
        "standard"
    }
}

/// Parse Claude Code's local account model catalog (`~/.claude/cache/model-catalog/*-cc.json`).
pub fn parse_claude_catalog(text: &str) -> Vec<ModelInfo> {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return vec![] };
    let Some(arr) = v.pointer("/catalog/config/models").and_then(|x| x.as_array()) else { return vec![] };
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    for item in arr {
        if item.get("section").and_then(|x| x.as_str()) == Some("deprecated") {
            continue;
        }
        let id = item.get("id").and_then(|x| x.as_str()).unwrap_or("").trim();
        if id.is_empty() || !seen.insert(id.to_string()) {
            continue;
        }
        let label = item.get("name").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or(id);
        let ctx = item.pointer("/runtime/max_input_tokens").and_then(|x| x.as_i64()).unwrap_or(200_000);
        out.push(m(id, label, infer_tier(id, ""), ctx));
    }
    out
}

fn claude_models(store: &Store) -> Vec<ModelInfo> {
    let dir = home_dir().join(".claude").join("cache").join("model-catalog");
    let mut files: Vec<(std::time::SystemTime, bool, PathBuf)> = vec![];
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            let is_cc = name.ends_with("-cc.json");
            let mtime = ent.metadata().and_then(|md| md.modified()).unwrap_or(std::time::UNIX_EPOCH);
            files.push((mtime, is_cc, p));
        }
    }
    // Prefer newest `-cc.json` (Claude Code surface) over `-ccd.json`.
    files.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
    for (_, _, path) in files {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let parsed = parse_claude_catalog(&text);
            if !parsed.is_empty() {
                save_cached_models(store, "claude", &parsed);
                return parsed;
            }
        }
    }
    let cached = load_cached_models(store, "claude");
    if !cached.is_empty() {
        return cached;
    }
    vec![
        m("haiku", "Haiku", "light", 200_000),
        m("sonnet", "Sonnet", "standard", 200_000),
        m("opus", "Opus", "deep", 200_000),
    ]
}

/// Parse `gemini --list-models` output into live available models for the connected account.
pub fn parse_gemini_list_models(text: &str) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = vec![];
    let mut seen = std::collections::HashSet::new();
    let mut cur: Option<ModelInfo> = None;

    for raw in text.lines() {
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with("Available ") || line.starts_with("Warning:") {
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if let Some(prev) = cur.take() {
                if seen.insert(prev.id.clone()) {
                    out.push(prev);
                }
            }
            // Format: `gemini-3.8-flash (gemini-3.8-flash)` or `auto (Auto)`
            let (id, label) = match line.split_once(" (") {
                Some((a, b)) => (a.trim(), b.trim_end_matches(')').trim()),
                None => (line.trim(), line.trim()),
            };
            if !id.is_empty() && !id.contains(' ') {
                let nice = if label.is_empty() { id } else { label };
                cur = Some(m(id, nice, infer_tier(id, ""), 1_048_576));
            }
        } else if let Some(ref mut item) = cur {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("Context limit:") {
                let digits: String = rest.split("input").next().unwrap_or("").chars().filter(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<i64>() {
                    if n > 0 {
                        item.ctx = n;
                    }
                }
            }
        }
    }
    if let Some(prev) = cur.take() {
        if seen.insert(prev.id.clone()) {
            out.push(prev);
        }
    }
    out
}

fn gemini_models(path: Option<&Path>, store: &Store) -> Vec<ModelInfo> {
    if let Some(p) = path {
        if let Some(out) = run_capture(p, &["--list-models"], None, Duration::from_secs(10)) {
            let parsed = parse_gemini_list_models(&out);
            if !parsed.is_empty() {
                save_cached_models(store, "gemini", &parsed);
                return parsed;
            }
        }
    }
    let cached = load_cached_models(store, "gemini");
    if !cached.is_empty() {
        return cached;
    }
    vec![
        m("gemini-3.5-flash-lite", "gemini-3.5-flash-lite", "light", 1_048_576),
        m("gemini-3.8-flash", "gemini-3.8-flash", "standard", 1_048_576),
        m("gemini-3.1-pro-preview", "gemini-3.1-pro-preview", "deep", 1_048_576),
        m("gemini-2.5-pro", "gemini-2.5-pro", "deep", 1_048_576),
    ]
}

/// Parse the JSON-RPC `session/new` response from `copilot --acp`.
pub fn parse_copilot_acp_models(json_line: &str) -> Vec<ModelInfo> {
    let Ok(v) = serde_json::from_str::<Value>(json_line) else { return vec![] };
    let Some(arr) = v.pointer("/result/models/availableModels").and_then(|x| x.as_array()) else { return vec![] };
    let mut out: Vec<ModelInfo> = vec![];
    for item in arr {
        let id = item.get("modelId").and_then(|x| x.as_str()).unwrap_or("").trim();
        if id.is_empty() {
            continue;
        }
        let meta = item.get("_meta");
        if let Some(en) = meta.and_then(|m| m.get("copilotEnablement")).and_then(|x| x.as_str()) {
            if !en.is_empty() && en != "enabled" {
                continue;
            }
        }
        let label = item.get("name").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or(id);
        let usage = meta.and_then(|m| m.get("copilotUsage")).and_then(|x| x.as_str()).unwrap_or("");
        let cat = meta.and_then(|m| m.get("copilotPriceCategory")).and_then(|x| x.as_str()).unwrap_or("");
        let tier = infer_tier(id, cat);
        let entry = mb(id, label, tier, 200_000, usage);
        // Copilot emits `auto` twice (once bare, once with `_meta`); keep the richer one.
        if let Some(existing) = out.iter_mut().find(|x| x.id == id) {
            if existing.badge.is_empty() && !entry.badge.is_empty() {
                *existing = entry;
            }
        } else {
            out.push(entry);
        }
    }
    out
}

/// Query Copilot CLI live over ACP stdio (`initialize` + `session/new`) for the exact models
/// enabled on the signed-in GitHub Copilot account.
fn copilot_models(path: Option<&Path>, store: &Store) -> Vec<ModelInfo> {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    if let Some(p) = path {
        let mut cmd = crate::util::command(p);
        cmd.args(["--acp", "--no-auto-update"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Ok(mut child) = cmd.spawn() {
            let cwd = std::env::temp_dir().to_string_lossy().to_string();
            let init = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": 1, "clientCapabilities": {}, "clientInfo": { "name": "keystone", "version": crate::VERSION } }
            });
            let sess = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": { "cwd": cwd, "mcpServers": [] }
            });
            let mut stdin_guard = child.stdin.take();
            if let Some(stdin) = stdin_guard.as_mut() {
                let _ = writeln!(stdin, "{}", init);
                let _ = writeln!(stdin, "{}", sess);
                let _ = stdin.flush();
            }
            let (tx, rx) = std::sync::mpsc::channel::<Vec<ModelInfo>>();
            if let Some(stdout) = child.stdout.take() {
                std::thread::spawn(move || {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().flatten() {
                        if line.contains("\"availableModels\"") {
                            let parsed = parse_copilot_acp_models(&line);
                            if !parsed.is_empty() {
                                let _ = tx.send(parsed);
                                break;
                            }
                        }
                    }
                });
            }
            let live = rx.recv_timeout(Duration::from_secs(9)).ok().unwrap_or_default();
            drop(stdin_guard);
            crate::util::kill_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            if !live.is_empty() {
                save_cached_models(store, "copilot", &live);
                return live;
            }
        }
    }
    let cached = load_cached_models(store, "copilot");
    if !cached.is_empty() {
        return cached;
    }
    vec![m("auto", "Auto", "standard", 200_000)]
}

fn first_line(s: &str) -> String {
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()
}

fn version_of(path: &Path) -> String {
    run_capture(path, &["--version"], None, Duration::from_secs(8))
        .map(|s| first_line(&s))
        .unwrap_or_default()
}

fn configured_path(store: &Store, seat: &str) -> Option<PathBuf> {
    let v = store.get_setting(&format!("seat.{}.path", seat))?;
    let p = PathBuf::from(v.trim());
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

/// Find `claude.exe` bundled with the Claude desktop app when the CLI isn't on PATH.
fn find_bundled_claude() -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = vec![];
    for var in ["LOCALAPPDATA", "APPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            let base = PathBuf::from(base);
            roots.push(base.join("Claude-Data"));
            roots.push(base.join("Claude"));
            roots.push(base.join("AnthropicClaude"));
        }
    }
    roots.push(home_dir().join("Library/Application Support/Claude"));
    let exe = if cfg!(windows) { "claude.exe" } else { "claude" };
    let mut found: Vec<PathBuf> = vec![];
    fn walk(dir: &Path, depth: usize, in_cc: bool, exe: &str, out: &mut Vec<PathBuf>) {
        if depth == 0 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for ent in rd.flatten() {
            let p = ent.path();
            let name = ent.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if in_cc || name == "claude-code" || depth > 3 {
                    walk(&p, depth - 1, in_cc || name == "claude-code", exe, out);
                }
            } else if in_cc && name == exe {
                out.push(p);
            }
        }
    }
    for r in roots {
        if r.is_dir() {
            walk(&r, 5, false, exe, &mut found);
        }
    }
    found.sort();
    found.pop()
}

fn detect_claude(store: &Store) -> Seat {
    let mut note = String::new();
    let mut path = configured_path(store, "claude").or_else(|| find_tool("claude"));
    if path.is_none() {
        for cand in [
            home_dir().join(".local/bin/claude.exe"),
            home_dir().join(".local/bin/claude"),
            home_dir().join(".claude/local/claude.exe"),
            home_dir().join(".claude/local/claude"),
        ] {
            if cand.is_file() {
                path = Some(cand);
                break;
            }
        }
    }
    if path.is_none() {
        if let Some(p) = find_bundled_claude() {
            note = "Using the copy bundled with the Claude desktop app (claude is not on PATH).".into();
            path = Some(p);
        }
    }
    let version = path.as_deref().map(version_of).unwrap_or_default();
    let models = if path.is_some() { claude_models(store) } else { vec![] };
    Seat {
        id: "claude".into(),
        name: "Claude Code".into(),
        vendor: "Anthropic".into(),
        kind: "agent".into(),
        installed: path.is_some(),
        path: path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        version,
        note,
        verified: true,
        models,
        install_hint: "npm install -g @anthropic-ai/claude-code".into(),
        hidden: false,
        install: Setup::default(),
        uninstall: Setup::default(),
        docs_url: String::new(),
        auth: Auth::default(),
        actions: vec![],
    }
}

fn codex_tier(slug: &str) -> &'static str {
    let s = slug.to_lowercase();
    if s.contains("luna") || s.contains("mini") || s.contains("nano") || s.contains("spark") {
        "light"
    } else if s.contains("sol") || s.contains("terra") {
        "standard"
    } else {
        "deep"
    }
}

/// Codex keeps its own model catalogue on disk; read it instead of hard-coding names.
fn codex_models(store: &Store) -> Vec<ModelInfo> {
    let base = home_dir().join(".codex");
    let mut candidates = vec![base.join("models_cache.json")];
    if let Ok(rd) = std::fs::read_dir(&base) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if name.starts_with("models_cache.") && name.ends_with(".json") && name != "models_cache.json" {
                candidates.push(ent.path());
            }
        }
    }
    let mut out = vec![];
    for p in candidates {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(arr) = v.get("models").and_then(|x| x.as_array()) {
                    for it in arr {
                        let slug = it.get("slug").and_then(|x| x.as_str()).unwrap_or("");
                        if slug.is_empty() || it.get("visibility").and_then(|x| x.as_str()) != Some("list") {
                            continue;
                        }
                        let label = it.get("display_name").and_then(|x| x.as_str()).unwrap_or(slug);
                        let ctx = it.get("context_window").and_then(|x| x.as_i64()).unwrap_or(272_000);
                        out.push(m(slug, label, codex_tier(slug), ctx));
                    }
                }
            }
        }
        if !out.is_empty() {
            save_cached_models(store, "codex", &out);
            return out;
        }
    }
    load_cached_models(store, "codex")
}

fn detect_codex(store: &Store) -> Seat {
    let path = configured_path(store, "codex").or_else(|| find_tool("codex"));
    let version = path.as_deref().map(version_of).unwrap_or_default();
    let models = if path.is_some() { codex_models(store) } else { vec![] };
    Seat {
        id: "codex".into(),
        name: "Codex".into(),
        vendor: "OpenAI".into(),
        kind: "agent".into(),
        installed: path.is_some(),
        path: path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        version,
        note: String::new(),
        verified: true,
        models,
        install_hint: "npm install -g @openai/codex".into(),
        hidden: false,
        install: Setup::default(),
        uninstall: Setup::default(),
        docs_url: String::new(),
        auth: Auth::default(),
        actions: vec![],
    }
}

fn detect_gemini(store: &Store) -> Seat {
    let path = configured_path(store, "gemini").or_else(|| find_tool("gemini"));
    let version = path.as_deref().map(version_of).unwrap_or_default();
    let models = if path.is_some() { gemini_models(path.as_deref(), store) } else { vec![] };
    // Antigravity keeps its data in ~/.gemini, which is easy to mistake for the Gemini CLI.
    let antigravity_only = path.is_none() && home_dir().join(".gemini").join("antigravity").is_dir();
    Seat {
        id: "gemini".into(),
        name: "Gemini CLI".into(),
        vendor: "Google".into(),
        kind: "agent".into(),
        installed: path.is_some(),
        path: path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        version,
        note: if antigravity_only {
            "Antigravity is installed, but the Gemini CLI is a separate program with its own `gemini` command. Install it to use Google models here.".into()
        } else {
            String::new()
        },
        verified: true,
        models,
        install_hint: "npm install -g @google/gemini-cli".into(),
        hidden: false,
        install: Setup::default(),
        uninstall: Setup::default(),
        docs_url: String::new(),
        auth: Auth::default(),
        actions: vec![],
    }
}

/// GitHub Copilot CLI: the standalone `copilot` agent, not the older `gh copilot` extension.
fn detect_copilot(store: &Store) -> Seat {
    let path = configured_path(store, "copilot").or_else(|| find_tool("copilot"));
    let version = path.as_deref().map(version_of).unwrap_or_default();
    let models = if path.is_some() { copilot_models(path.as_deref(), store) } else { vec![] };
    Seat {
        id: "copilot".into(),
        name: "Copilot CLI".into(),
        vendor: "GitHub".into(),
        kind: "agent".into(),
        installed: path.is_some(),
        path: path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        version,
        note: "Needs a GitHub Copilot plan.".into(),
        verified: true,
        models,
        install_hint: "npm install -g @github/copilot".into(),
        hidden: false,
        install: Setup::default(),
        uninstall: Setup::default(),
        docs_url: String::new(),
        auth: Auth::default(),
        actions: vec![],
    }
}

pub fn ollama_base(store: &Store) -> String {
    store
        .get_setting("seat.ollama.url")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:11434".to_string())
}

fn detect_ollama(store: &Store) -> Seat {
    let path = find_tool("ollama");
    let base = ollama_base(store);
    let mut models = vec![];
    let mut note = String::new();
    let mut server_up = false;
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_millis(1200)).build();
    match agent.get(&format!("{}/api/tags", base)).call() {
        Ok(resp) => {
            server_up = true;
            if let Ok(v) = resp.into_json::<Value>() {
                if let Some(arr) = v.get("models").and_then(|x| x.as_array()) {
                    for it in arr {
                        let name = it.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        if name.is_empty() || name.contains("embed") {
                            continue;
                        }
                        models.push(m(name, name, "light", 32_000));
                    }
                }
            }
        }
        Err(_) => {
            if path.is_some() {
                note = "Installed, but the Ollama server isn't running. Start it from Finish setup.".into();
            }
        }
    }
    let ready = if !models.is_empty() {
        auth("ok", "", &format!("{} local {}", models.len(), if models.len() == 1 { "model" } else { "models" }))
    } else if server_up {
        auth("none", "model", "No models downloaded yet")
    } else {
        auth("none", "server", "The Ollama server isn't running")
    };
    Seat {
        id: "ollama".into(),
        name: "Ollama (local)".into(),
        vendor: "Local".into(),
        kind: "chat".into(),
        installed: path.is_some() || !models.is_empty(),
        path: path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        version: String::new(),
        note: if note.is_empty() {
            "Runs on this machine: zero subscription tokens. Text only: it can't edit files or run tools.".into()
        } else {
            note
        },
        verified: true,
        models,
        install_hint: "ollama.com/download".into(),
        hidden: false,
        install: Setup::default(),
        uninstall: Setup::default(),
        docs_url: String::new(),
        auth: ready,
        actions: vec![],
    }
}

/// Locate the standalone Google Antigravity CLI (`agy`) binary without confusing it with the IDE.
pub fn find_antigravity_cli() -> Option<PathBuf> {
    if let Some(p) = which("agy") {
        return Some(p);
    }
    let home = home_dir();
    let mut candidates = vec![];
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let b = PathBuf::from(local);
            // Official `https://antigravity.google/cli/install.ps1` default install path:
            candidates.push(b.join("agy").join("bin").join("agy.exe"));
            candidates.push(b.join("agy").join("agy.exe"));
            candidates.push(b.join("antigravity-cli").join("bin").join("agy.exe"));
            candidates.push(b.join("antigravity-cli").join("agy.exe"));
            candidates.push(b.join("Programs").join("antigravity-cli").join("agy.exe"));
            candidates.push(b.join("Programs").join("Antigravity").join("bin").join("agy.exe"));
        }
    }
    if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from("/Applications/Antigravity.app/Contents/Resources/app/bin/agy"));
        candidates.push(PathBuf::from("/opt/homebrew/bin/agy"));
        candidates.push(PathBuf::from("/usr/local/bin/agy"));
    }
    let bin = if cfg!(windows) { "agy.exe" } else { "agy" };
    candidates.push(home.join(".local").join("bin").join(bin));
    candidates.push(home.join(".agy").join("bin").join(bin));
    candidates.push(home.join(".antigravity").join("bin").join(bin));
    candidates.push(home.join(".gemini").join("antigravity-cli").join("bin").join(bin));
    candidates.into_iter().find(|p| p.is_file())
}

/// Parse `agy models` stdout into ModelInfo rows (supports both bullet/table text and JSON arrays).
pub fn parse_antigravity_models(text: &str) -> Vec<ModelInfo> {
    let clean = strip_ansi(text);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return vec![];
    }
    let mut out: Vec<ModelInfo> = vec![];
    let mut seen: std::collections::HashSet<String> = Default::default();
    let push_model = |out: &mut Vec<ModelInfo>, seen: &mut std::collections::HashSet<String>, id: &str, label: &str| {
        let id = id.trim();
        if id.is_empty() || !seen.insert(id.to_lowercase()) {
            return;
        }
        let lbl = if label.trim().is_empty() { id } else { label.trim() };
        let tier = infer_tier(id, "");
        out.push(m(id, lbl, tier, 1_000_000));
    };

    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            let arr = v
                .as_array()
                .or_else(|| v.get("models").and_then(|x| x.as_array()))
                .or_else(|| v.pointer("/command/data/models").and_then(|x| x.as_array()));
            if let Some(items) = arr {
                for it in items {
                    if let Some(s) = it.as_str() {
                        push_model(&mut out, &mut seen, s, s);
                    } else if let Some(id) = it.get("id").or_else(|| it.get("slug")).or_else(|| it.get("name")).and_then(|x| x.as_str()) {
                        let lbl = it.get("displayName").or_else(|| it.get("label")).or_else(|| it.get("name")).and_then(|x| x.as_str()).unwrap_or(id);
                        push_model(&mut out, &mut seen, id, lbl);
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
        }
    }

    for line in trimmed.lines() {
        let l = line.trim().trim_start_matches(|c: char| matches!(c, '*' | '-' | '•' | '>' | '✓')).trim();
        if l.is_empty()
            || l.to_lowercase().starts_with("available ")
            || l.to_lowercase().starts_with("model ")
            || l.starts_with("---")
            || l.starts_with("===")
            || l.to_lowercase().starts_with("use ")
            || l.to_lowercase().starts_with("tip:")
        {
            continue;
        }
        // Format: `slug   Display Name ...`, `slug Display Name`, `slug - description`, or `Display Name`
        if let Some((left, right)) = l.split_once("  ") {
            let id = left.trim();
            let lbl = right.trim().split("  ").next().unwrap_or(id).trim();
            if !id.is_empty() && id.len() <= 80 {
                push_model(&mut out, &mut seen, id, if lbl.is_empty() || lbl.len() > 64 { id } else { lbl });
                continue;
            }
        }
        if let Some((left, _)) = l.split_once(" - ") {
            let id = left.trim();
            if !id.is_empty() && id.len() <= 80 {
                push_model(&mut out, &mut seen, id, id);
                continue;
            }
        }
        if let Some((first, rest)) = l.split_once(char::is_whitespace) {
            let id = first.trim();
            let lbl = rest.trim();
            let looks_like_slug = !id.is_empty()
                && id.len() <= 64
                && id.contains('-')
                && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | '_' | '/'));
            if looks_like_slug && !lbl.is_empty() {
                push_model(&mut out, &mut seen, id, lbl);
                continue;
            }
        }
        if l.len() <= 64
            && (l.to_lowercase().contains("gemini")
                || l.to_lowercase().contains("orchestrator")
                || l.to_lowercase().contains("neon")
                || l.to_lowercase().contains("carbon")
                || l.to_lowercase().contains("hydrogen")
                || l.to_lowercase().contains("helium")
                || l.to_lowercase().contains("claude")
                || l.to_lowercase().contains("gpt"))
        {
            push_model(&mut out, &mut seen, l, l);
        }
    }
    out
}

fn default_antigravity_models() -> Vec<ModelInfo> {
    vec![
        m("gemini-4-hydrogen-medium", "Gemini Hydrogen (Medium)", "light", 1_000_000),
        m("gemini-4-neon-medium", "Gemini Neon (Medium)", "standard", 1_000_000),
        m("gemini-4-neon-high", "Gemini Neon (High)", "deep", 1_000_000),
        m("gemini-pro-orchestrator-neon", "Orchestrator (Neon)", "standard", 1_000_000),
        m("gemini-4-carbon-high", "Gemini Carbon (High)", "deep", 1_000_000),
        m("gemini-pro-orchestrator", "Orchestrator (Carbon)", "deep", 1_000_000),
    ]
}

fn detect_antigravity(store: &Store) -> Seat {
    let path = configured_path(store, "antigravity").or_else(find_antigravity_cli);
    let version = path.as_deref().map(version_of).unwrap_or_default();
    let seat_auth = path
        .as_deref()
        .map(|p| check_auth("antigravity", p))
        .unwrap_or_default();
    let mut models = if let Some(ref p) = path {
        if seat_auth.state == "ok" {
            let live = run_capture(p, &["models"], None, Duration::from_secs(8))
                .map(|out| parse_antigravity_models(&out))
                .unwrap_or_default();
            if !live.is_empty() {
                save_cached_models(store, "antigravity", &live);
                live
            } else {
                load_cached_models(store, "antigravity")
            }
        } else {
            load_cached_models(store, "antigravity")
        }
    } else {
        vec![]
    };
    if models.is_empty() {
        models = default_antigravity_models();
    }
    Seat {
        id: "antigravity".into(),
        name: "Antigravity CLI".into(),
        vendor: "Google".into(),
        kind: "agent".into(),
        installed: path.is_some(),
        path: path.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        version,
        note: if path.is_some() {
            String::new()
        } else {
            "Google's Antigravity CLI (`agy`) — Gemini 4 Hydrogen, Neon, Carbon & Orchestrator with headless streaming and MCP.".into()
        },
        verified: true,
        models,
        install_hint: crate::setup::antigravity_install_command().into(),
        hidden: false,
        install: Setup::default(),
        uninstall: Setup::default(),
        docs_url: String::new(),
        auth: seat_auth,
        actions: vec![],
    }
}

fn detect_tool(id: &str, name: &str, bin: &str, vendor: &str, hint: &str) -> Seat {
    let path = find_tool(bin);
    let version = path.as_deref().map(version_of).unwrap_or_default();
    Seat {
        id: id.into(),
        name: name.into(),
        vendor: vendor.into(),
        kind: "tool".into(),
        installed: path.is_some(),
        path: path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        version,
        note: String::new(),
        verified: true,
        models: vec![],
        install_hint: hint.into(),
        hidden: false,
        install: Setup::default(),
        uninstall: Setup::default(),
        docs_url: String::new(),
        auth: Auth::default(),
        actions: vec![],
    }
}

fn detect_openrouter(store: &Store) -> Seat {
    let key = crate::openrouter::resolve_key(store);
    let base = crate::openrouter::base_url(store);
    let models = crate::openrouter::seat_models(store);
    let ready = match key {
        Some((_, "env")) => auth("ok", "", "Using OPENROUTER_API_KEY from environment"),
        Some((_, _)) => auth("ok", "", "API key saved locally"),
        None => auth("none", "signin", "Add an OpenRouter API key"),
    };
    let configured = ready.state == "ok";
    Seat {
        id: "openrouter".into(),
        name: "OpenRouter".into(),
        vendor: "OpenRouter".into(),
        kind: "agent".into(),
        installed: configured,
        path: base,
        version: "API".into(),
        note: "300+ models from Anthropic, OpenAI, Google, DeepSeek, xAI & Qwen with full file, shell, browser, image, and Computer Use tool calling.".into(),
        verified: true,
        models,
        install_hint: "Add OPENROUTER_API_KEY in Settings".into(),
        hidden: false,
        install: Setup::default(),
        uninstall: Setup::default(),
        docs_url: String::new(),
        auth: ready,
        actions: vec![],
    }
}

/// Probe every known seat. Runs `--version` on each, so callers should cache the result.
pub fn detect_all(store: &Store) -> Vec<Seat> {
    // Probes are independent; run them side by side so the first paint isn't slow.
    std::thread::scope(|s| {
        let a = s.spawn(|| finish(detect_claude(store)));
        let b = s.spawn(|| finish(detect_codex(store)));
        let agy = s.spawn(|| finish(detect_antigravity(store)));
        let c = s.spawn(|| finish(detect_gemini(store)));
        let i = s.spawn(|| finish(detect_copilot(store)));
        let or = s.spawn(|| detect_openrouter(store));
        let e = s.spawn(|| detect_ollama(store));
        let g = s.spawn(|| detect_tool("git", "Git", "git", "Git", "git-scm.com"));
        let h = s.spawn(|| detect_tool("gh", "GitHub CLI", "gh", "GitHub", "cli.github.com"));
        let npm = find_tool("npm");
        vec![a, b, agy, c, i, or, e, g, h]
            .into_iter()
            .filter_map(|j| j.join().ok())
            .map(|seat| decorate(seat, store, npm.as_deref()))
            .collect()
    })
}

#[cfg(test)]
mod auth_tests {
    use super::*;

    #[test]
    fn claude_status_json_is_read_without_keeping_account_details() {
        let a = parse_claude_auth(r#"{"loggedIn":true,"authMethod":"claude.ai","email":"someone@example.com","subscriptionType":"max"}"#);
        assert_eq!((a.state.as_str(), a.detail.as_str()), ("ok", "Signed in with Claude (max plan)"));
        let b = parse_claude_auth(r#"{"loggedIn":false,"authMethod":"none"}"#);
        assert_eq!((b.state.as_str(), b.need.as_str()), ("none", "signin"));
        assert_eq!(parse_claude_auth("not json").state, "unknown");
        assert_eq!(parse_claude_auth(r#"{"authMethod":"api_key"}"#).detail, "Using an API key");
    }

    #[test]
    fn plain_status_lines_are_read() {
        assert_eq!(parse_status_line("Logged in using ChatGPT\n").detail, "Signed in using ChatGPT");
        assert_eq!(parse_status_line("\u{1b}[32m✓ Login successful!\u{1b}[0m\nLogged in as someone@example.com\n").detail, "Signed in");
        assert_eq!(parse_status_line("Not logged in").state, "none");
        assert_eq!(parse_status_line("").state, "unknown");
    }

    #[test]
    fn detects_broken_codex_enoent_version_output() {
        assert!(looks_broken_output(
            "Error: spawn /Users/me/.nvm/versions/node/v22.20.0/lib/node_modules/@openai/codex/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/codex/codex ENOENT"
        ));
        assert!(looks_broken_output("Error: Cannot find module './dist/cli.js'"));
        assert!(!looks_broken_output("codex-cli 0.42.0"));
        assert!(!looks_broken_output("2.1.50 (Claude Code)"));
    }

    #[test]
    fn copilot_jsonc_config_is_read_without_keeping_tokens() {
        let signed = "// User settings belong in settings.json.\n{\n  \"loggedInUsers\": [{\"login\": \"someone\"}],\n  \"lastLoggedInUser\": {\"login\": \"someone\"}\n}";
        let a = parse_copilot_config(signed);
        assert_eq!((a.state.as_str(), a.detail.as_str()), ("ok", "Signed in with GitHub"));
        let empty = "// User settings belong in settings.json.\n{\"loggedInUsers\": []}";
        let b = parse_copilot_config(empty);
        assert_eq!((b.state.as_str(), b.need.as_str()), ("none", "signin"));
        assert_eq!(parse_copilot_config("not json").state, "unknown");
    }

    #[test]
    fn parses_live_models_for_copilot_claude_and_gemini() {
        let cop_json = r#"{"jsonrpc":"2.0","id":2,"result":{"models":{"availableModels":[
            {"modelId":"auto","name":"Auto"},
            {"modelId":"auto","name":"Auto","_meta":{"copilotUsage":"1x","copilotEnablement":"enabled"}},
            {"modelId":"claude-haiku-4.5","name":"Claude Haiku 4.5","_meta":{"copilotUsage":"0.33x","copilotEnablement":"enabled","copilotPriceCategory":"low"}},
            {"modelId":"claude-opus-5.5","name":"Claude Opus 5.5","_meta":{"copilotUsage":"15x","copilotEnablement":"enabled","copilotPriceCategory":"high"}},
            {"modelId":"org-blocked-model","name":"Blocked","_meta":{"copilotEnablement":"disabled"}}
        ]}}}"#;
        let cm = parse_copilot_acp_models(cop_json);
        assert_eq!(cm.len(), 3);
        assert_eq!(cm[0].id, "auto");
        assert_eq!(cm[0].badge, "1x");
        assert_eq!((cm[1].id.as_str(), cm[1].tier.as_str(), cm[1].badge.as_str()), ("claude-haiku-4.5", "light", "0.33x"));
        assert_eq!((cm[2].id.as_str(), cm[2].tier.as_str(), cm[2].badge.as_str()), ("claude-opus-5.5", "deep", "15x"));

        let claude_json = r#"{"catalog":{"config":{"models":[
            {"id":"claude-opus-5-5","name":"Opus 5.5","section":"main","runtime":{"max_input_tokens":1000000}},
            {"id":"claude-haiku-5-5","name":"Haiku 5.5","section":"main","runtime":{"max_input_tokens":1000000}},
            {"id":"claude-sonnet-4-6","name":"Sonnet 4.6","section":"deprecated","runtime":{"max_input_tokens":1000000}}
        ]}}}"#;
        let cl = parse_claude_catalog(claude_json);
        assert_eq!(cl.len(), 2);
        assert_eq!((cl[0].id.as_str(), cl[0].tier.as_str(), cl[0].ctx), ("claude-opus-5-5", "deep", 1_000_000));
        assert_eq!(cl[1].tier, "light");

        let gem_txt = "Available Gemini Models:\n\nauto (Auto)\n  Context limit: 1,048,576 input tokens / 65,536 output tokens\n\ngemini-3.5-flash-lite (gemini-3.5-flash-lite)\n  Context limit: 1,048,576 input tokens\n\ngemini-3.1-pro-preview-customtools (gemini-3.1-pro-preview)\n  Context limit: 1,048,576 input tokens\n";
        let gm = parse_gemini_list_models(gem_txt);
        assert_eq!(gm.len(), 3);
        assert_eq!((gm[1].id.as_str(), gm[1].tier.as_str(), gm[1].ctx), ("gemini-3.5-flash-lite", "light", 1_048_576));
        assert_eq!((gm[2].id.as_str(), gm[2].label.as_str(), gm[2].tier.as_str()), ("gemini-3.1-pro-preview-customtools", "gemini-3.1-pro-preview", "deep"));
    }

    #[test]
    fn parses_antigravity_auth_and_models() {
        assert_eq!(parse_antigravity_auth("Logged in as user@example.com", true).state, "ok");
        assert_eq!(parse_antigravity_auth("Not logged in", false).state, "none");
        assert_eq!(parse_antigravity_auth("", true).state, "ok");
        assert_eq!(parse_antigravity_auth("", false).state, "none");

        let txt = "Available models:\n  gemini-4-hydrogen-low Gemini Hydrogen (Low)\n  gemini-4-neon-high Gemini Neon (High)\n  Orchestrator (Neon)\n  gemini-4-carbon-medium Gemini Carbon (Medium)\n";
        let am = parse_antigravity_models(txt);
        assert_eq!(am.len(), 4);
        assert_eq!((am[0].id.as_str(), am[0].label.as_str(), am[0].tier.as_str()), ("gemini-4-hydrogen-low", "Gemini Hydrogen (Low)", "light"));
        assert_eq!((am[1].id.as_str(), am[1].label.as_str(), am[1].tier.as_str()), ("gemini-4-neon-high", "Gemini Neon (High)", "standard"));
        assert_eq!((am[3].id.as_str(), am[3].label.as_str(), am[3].tier.as_str()), ("gemini-4-carbon-medium", "Gemini Carbon (Medium)", "deep"));
    }
}
