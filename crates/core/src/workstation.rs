//! Workstation power features:
//! - MCP server manager (Keystone-managed servers + discovery of repo `.mcp.json` / `~/.claude.json`)
//! - Custom skills & path-scoped rules editor (global `<data_dir>/custom-skills/` and project `.agents/skills/` + `.claude/rules/`)
//! - Scheduled automations (recurring per-project prompts with a lightweight background ticker)

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::store::{Automation, Project, Store};
use crate::util::{command, home_dir, new_id, now_ms};
use crate::{runner, Engine};

// ---------------------------------------------------------------------------------------------
// MCP server manager & strictly Official MCP Connectors (Microsoft 365 + Notion)
// ---------------------------------------------------------------------------------------------

pub const OFFICIAL_NOTION_REMOTE_URL: &str = "https://mcp.notion.com/mcp";
pub const OFFICIAL_NOTION_LOCAL_PKG: &str = "@notionhq/notion-mcp-server";
pub const OFFICIAL_WORKIQ_PKG: &str = "@microsoft/workiq";
pub const OFFICIAL_WORKIQ_REMOTE_URL: &str = "https://workiq.svc.cloud.microsoft/mcp";
pub const OFFICIAL_AGENT365_BASE: &str = "https://agent365.svc.cloud.microsoft/agents/tenants";

pub const OFFICIAL_M365_DOCS: &str = "https://learn.microsoft.com/en-us/microsoft-agent-365/tooling-servers-overview";
pub const OFFICIAL_WORKIQ_DOCS: &str = "https://github.com/microsoft/work-iq";
pub const OFFICIAL_NOTION_DOCS: &str = "https://developers.notion.com/docs/mcp";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct McpServer {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub official_id: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub docs_url: String,
    #[serde(default)]
    pub auth_kind: String,
    #[serde(default)]
    pub secret_key: String,
    #[serde(default)]
    pub secret_format: String,
}

fn default_true() -> bool {
    true
}

pub fn list_managed_mcp(store: &Store) -> Vec<McpServer> {
    store
        .get_setting("mcp.servers")
        .and_then(|raw| serde_json::from_str::<Vec<McpServer>>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_managed_mcp(store: &Store, list: &[McpServer]) -> Result<(), String> {
    let raw = serde_json::to_string(list).map_err(|e| e.to_string())?;
    store.set_setting("mcp.servers", &raw)
}

/// Save managed MCP list from API body, storing any supplied `bearer_token` in a private
/// `mcp.secret.<id>` setting (never stored in the public server JSON or returned to the UI).
pub fn save_managed_mcp_payload(store: &Store, body: &Value) -> Result<(), String> {
    let Some(arr) = body.get("servers").and_then(|v| v.as_array()) else {
        return Err("Missing servers array".into());
    };
    let mut list: Vec<McpServer> = vec![];
    for item in arr {
        let mut srv: McpServer = serde_json::from_value(item.clone()).map_err(|e| e.to_string())?;
        // Never allow raw Authorization headers inside the public JSON record if a bearer_token field is used.
        if let Some(tok) = item.get("bearer_token").and_then(|v| v.as_str()) {
            let trimmed = tok.trim();
            let skey = if !srv.secret_key.is_empty() && srv.secret_key.starts_with("mcp.secret.") {
                srv.secret_key.clone()
            } else {
                format!("mcp.secret.{}", clean_mcp_id(&srv.id))
            };
            if trimmed.is_empty() {
                if item.get("clear_secret").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let _ = store.set_setting(&skey, "");
                }
            } else {
                store.set_setting(&skey, trimmed)?;
                srv.secret_key = skey;
                if srv.secret_format.is_empty() {
                    srv.secret_format = "bearer_header".into();
                }
                if srv.auth_kind.is_empty() {
                    srv.auth_kind = "bearer".into();
                }
            }
        }
        list.push(srv);
    }
    save_managed_mcp(store, &list)
}

fn clean_mcp_id(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    if s.is_empty() { "srv".into() } else { s }
}

fn secret_value(store: &Store, key: &str) -> Option<String> {
    if key.is_empty() || !key.starts_with("mcp.secret.") {
        return None;
    }
    store.get_setting(key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn read_external_mcp(path: &Path, source: &str) -> Vec<Value> {
    let Ok(raw) = std::fs::read_to_string(path) else { return vec![] };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else { return vec![] };
    let Some(map) = v.get("mcpServers").and_then(|x| x.as_object()) else { return vec![] };
    map.iter()
        .map(|(name, cfg)| {
            let url = cfg
                .get("url")
                .or_else(|| cfg.get("httpUrl"))
                .or_else(|| cfg.get("serverUrl"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            json!({
                "name": name,
                "source": source,
                "command": cfg.get("command").and_then(|x| x.as_str()).unwrap_or(""),
                "url": url,
            })
        })
        .collect()
}

/// Lightweight parser for `[mcp_servers.<name>]` entries in `~/.codex/config.toml`.
fn read_codex_external_mcp(path: &Path) -> Vec<Value> {
    let Ok(raw) = std::fs::read_to_string(path) else { return vec![] };
    let mut out = vec![];
    let mut cur_name: Option<String> = None;
    let mut cur_url = String::new();
    let mut cur_cmd = String::new();
    let flush = |out: &mut Vec<Value>, name: &mut Option<String>, url: &mut String, cmd: &mut String| {
        if let Some(n) = name.take() {
            out.push(json!({
                "name": n,
                "source": "~/.codex/config.toml",
                "command": std::mem::take(cmd),
                "url": std::mem::take(url),
            }));
        }
    };
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            let header = &t[1..t.len() - 1].trim();
            if let Some(rest) = header.strip_prefix("mcp_servers.") {
                if !rest.contains('.') {
                    flush(&mut out, &mut cur_name, &mut cur_url, &mut cur_cmd);
                    cur_name = Some(rest.trim_matches('"').to_string());
                    continue;
                }
            }
            if !header.starts_with("mcp_servers.") {
                flush(&mut out, &mut cur_name, &mut cur_url, &mut cur_cmd);
            }
            continue;
        }
        if cur_name.is_some() {
            if let Some((k, v)) = t.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                if key == "url" {
                    cur_url = val;
                } else if key == "command" {
                    cur_cmd = val;
                }
            }
        }
    }
    flush(&mut out, &mut cur_name, &mut cur_url, &mut cur_cmd);
    out
}

pub fn mcp_overview(store: &Store, project: Option<&Project>) -> Value {
    let managed: Vec<Value> = list_managed_mcp(store)
        .into_iter()
        .map(|s| {
            let has_secret = secret_value(store, &s.secret_key).is_some();
            let mut v = serde_json::to_value(&s).unwrap_or(json!({}));
            if let Some(obj) = v.as_object_mut() {
                // Mask raw header/env values in API responses so tokens never leak via `/api/mcp`.
                if let Some(hdrs) = obj.get_mut("headers").and_then(|x| x.as_object_mut()) {
                    for (_, val) in hdrs.iter_mut() {
                        *val = Value::String("[REDACTED]".into());
                    }
                }
                if let Some(envs) = obj.get_mut("env").and_then(|x| x.as_object_mut()) {
                    for (k, val) in envs.iter_mut() {
                        let up = k.to_ascii_uppercase();
                        if up.contains("KEY") || up.contains("TOKEN") || up.contains("SECRET") || up.contains("AUTH") || up.contains("PASS") || up.contains("HEADER") {
                            *val = Value::String("[REDACTED]".into());
                        }
                    }
                }
                obj.insert("has_secret".into(), json!(has_secret));
            }
            v
        })
        .collect();
    let home = home_dir();
    let mut external = read_external_mcp(&home.join(".claude.json"), "~/.claude.json");
    external.extend(read_external_mcp(&home.join(".gemini").join("config").join("mcp_config.json"), "~/.gemini/config/mcp_config.json"));
    external.extend(read_external_mcp(&home.join(".gemini").join("settings.json"), "~/.gemini/settings.json"));
    external.extend(read_external_mcp(&home.join(".copilot").join("mcp-config.json"), "~/.copilot/mcp-config.json"));
    external.extend(read_codex_external_mcp(&home.join(".codex").join("config.toml")));
    if let Some(p) = project {
        external.extend(read_external_mcp(&Path::new(&p.path).join(".mcp.json"), ".mcp.json"));
        external.extend(read_external_mcp(&Path::new(&p.path).join(".agents").join("mcp_config.json"), ".agents/mcp_config.json"));
    }
    json!({ "managed": managed, "external": external })
}

/// Write a `{ "mcpServers": { ... } }` config for enabled Keystone-managed MCP servers.
/// `client` is `"claude"` (default) or `"copilot"` (which also expects `"tools": ["*"]`).
pub fn materialize_mcp_config_for(
    client: &str,
    data_dir: &Path,
    store: &Store,
    api_url: &str,
    include_keystone: bool,
) -> Option<PathBuf> {
    let enabled: Vec<McpServer> = list_managed_mcp(store)
        .into_iter()
        .filter(|m| m.enabled && !m.name.trim().is_empty())
        .collect();
    let mut servers = Map::new();
    let is_copilot = client == "copilot";
    if include_keystone {
        if let Some(cli) = crate::guardrails::keystone_cli_path() {
            let mut env = Map::new();
            if !api_url.is_empty() {
                env.insert("KEYSTONE_API_URL".into(), json!(api_url));
            }
            let agent_tok = crate::security::read_agent_token(data_dir);
            if !agent_tok.is_empty() {
                env.insert("KEYSTONE_AGENT_TOKEN".into(), json!(agent_tok));
            }
            let defer_mcp = client != "claude" && crate::openrouter::tools_defer_enabled(store);
            let mut entry = Map::new();
            entry.insert("command".into(), json!(cli.to_string_lossy()));
            entry.insert(
                "args".into(),
                if defer_mcp { json!(["mcp", "--deferred"]) } else { json!(["mcp"]) },
            );
            if !env.is_empty() {
                entry.insert("env".into(), Value::Object(env));
            }
            if is_copilot {
                entry.insert("tools".into(), json!(["*"]));
            }
            servers.insert("keystone".into(), Value::Object(entry));
        }
    }
    for s in enabled {
        let mut entry = Map::new();
        let secret = secret_value(store, &s.secret_key);
        if !s.url.trim().is_empty() {
            entry.insert("type".into(), json!("http"));
            entry.insert("url".into(), json!(s.url.trim()));
            let mut hdrs = s.headers.clone();
            if let Some(tok) = secret.as_deref() {
                if s.secret_format.is_empty() || s.secret_format == "bearer_header" {
                    let val = if tok.to_ascii_lowercase().starts_with("bearer ") {
                        tok.to_string()
                    } else {
                        format!("Bearer {}", tok)
                    };
                    hdrs.insert("Authorization".into(), val);
                }
            }
            if !hdrs.is_empty() {
                entry.insert("headers".into(), json!(hdrs));
            }
        } else if !s.command.trim().is_empty() {
            entry.insert("command".into(), json!(s.command.trim()));
            entry.insert("args".into(), json!(s.args));
            let mut env = s.env.clone();
            if let Some(tok) = secret.as_deref() {
                if s.secret_format == "notion_openapi_headers" {
                    let hdr_json = json!({
                        "Authorization": format!("Bearer {}", tok),
                        "Notion-Version": "2022-06-28",
                    })
                    .to_string();
                    env.insert("OPENAPI_MCP_HEADERS".into(), hdr_json);
                }
            }
            if !env.is_empty() {
                entry.insert("env".into(), json!(env));
            }
        } else {
            continue;
        }
        if is_copilot {
            entry.insert("tools".into(), json!(["*"]));
        }
        servers.insert(s.name.trim().to_string(), Value::Object(entry));
    }
    if servers.is_empty() {
        return None;
    }
    let dir = data_dir.join("runtime");
    let _ = std::fs::create_dir_all(&dir);
    let fname = if is_copilot { "mcp-servers-copilot.json" } else { "mcp-servers.json" };
    let path = dir.join(fname);
    let body = serde_json::to_string_pretty(&json!({ "mcpServers": Value::Object(servers) })).unwrap_or_default() + "\n";
    if crate::security::write_restricted_file(&path, &body).is_ok() {
        Some(path)
    } else {
        None
    }
}

/// Write a standard `{ "mcpServers": { ... } }` config for enabled Keystone-managed MCP servers,
/// optionally including the built-in `keystone` MCP server (in-app browser, sliced reads, memory).
pub fn materialize_mcp_config(data_dir: &Path, store: &Store, api_url: &str, include_keystone: bool) -> Option<PathBuf> {
    materialize_mcp_config_for("claude", data_dir, store, api_url, include_keystone)
}

/// Build Codex CLI `-c mcp_servers.<name>.*` arguments plus ephemeral environment variables
/// so managed MCP servers (including Official Microsoft 365 & Notion servers) work in Codex CLI
/// without ever putting bearer tokens or integration secrets onto the command line.
pub fn codex_mcp_args_and_env(store: &Store) -> (Vec<String>, Vec<(String, String)>) {
    let mut args = vec![];
    let mut envs = vec![];
    let enabled: Vec<McpServer> = list_managed_mcp(store)
        .into_iter()
        .filter(|m| m.enabled && !m.name.trim().is_empty())
        .collect();
    for (idx, s) in enabled.iter().enumerate() {
        let key = clean_mcp_id(s.name.trim());
        let secret = secret_value(store, &s.secret_key);
        if !s.url.trim().is_empty() {
            let url_toml = serde_json::to_string(s.url.trim()).unwrap_or_default();
            args.push("-c".into());
            args.push(format!("mcp_servers.{}.url={}", key, url_toml));
            if let Some(tok) = secret {
                if s.secret_format.is_empty() || s.secret_format == "bearer_header" {
                    let clean_tok = tok.strip_prefix("Bearer ").or_else(|| tok.strip_prefix("bearer ")).unwrap_or(&tok).trim().to_string();
                    let env_name = format!("KEYSTONE_MCP_BEARER_{}", idx);
                    args.push("-c".into());
                    args.push(format!("mcp_servers.{}.bearer_token_env_var=\"{}\"", key, env_name));
                    envs.push((env_name, clean_tok));
                }
            }
            for (hk, hv) in &s.headers {
                let hk_toml = serde_json::to_string(hk).unwrap_or_default();
                let hv_toml = serde_json::to_string(hv).unwrap_or_default();
                args.push("-c".into());
                args.push(format!("mcp_servers.{}.http_headers.{}={}", key, hk_toml, hv_toml));
            }
        } else if !s.command.trim().is_empty() {
            let cmd_toml = serde_json::to_string(s.command.trim()).unwrap_or_default();
            args.push("-c".into());
            args.push(format!("mcp_servers.{}.command={}", key, cmd_toml));
            if !s.args.is_empty() {
                let arr_toml = serde_json::to_string(&s.args).unwrap_or_else(|_| "[]".into());
                args.push("-c".into());
                args.push(format!("mcp_servers.{}.args={}", key, arr_toml));
            }
            // Pass env secrets via child process environment + `env_vars` list so tokens NEVER appear in CLI argv!
            let mut env_var_names: Vec<String> = vec![];
            for (ek, ev) in &s.env {
                env_var_names.push(ek.clone());
                envs.push((ek.clone(), ev.clone()));
            }
            if let Some(tok) = secret {
                if s.secret_format == "notion_openapi_headers" {
                    let hdr_json = json!({
                        "Authorization": format!("Bearer {}", tok),
                        "Notion-Version": "2022-06-28",
                    })
                    .to_string();
                    env_var_names.push("OPENAPI_MCP_HEADERS".into());
                    envs.push(("OPENAPI_MCP_HEADERS".into(), hdr_json));
                }
            }
            if !env_var_names.is_empty() {
                let arr_toml = serde_json::to_string(&env_var_names).unwrap_or_else(|_| "[]".into());
                args.push("-c".into());
                args.push(format!("mcp_servers.{}.env_vars={}", key, arr_toml));
            }
        }
    }
    (args, envs)
}

// ---------------------------------------------------------------------------------------------
// Strictly Official MCP Connectors (Microsoft Outlook Email, Outlook Calendar, Teams & Notion)
// ---------------------------------------------------------------------------------------------

fn valid_tenant_id(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("Enter your Microsoft Entra Tenant ID (GUID or verified domain like contoso.onmicrosoft.com).".into());
    }
    if t.len() > 128 || !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')) || t.contains("..") {
        return Err("Invalid Microsoft Entra Tenant ID. Use a GUID or verified domain (e.g. contoso.onmicrosoft.com).".into());
    }
    Ok(t.to_string())
}

fn agent365_url(tenant_id: &str, server_id: &str) -> String {
    format!("{}/{}/servers/{}", OFFICIAL_AGENT365_BASE, tenant_id, server_id)
}

fn workiq_cmd_and_args(data_dir: &Path, tenant_id: &str) -> (String, Vec<String>) {
    let mut args: Vec<String> = vec![];
    let (cmd, prefix): (String, Vec<String>) = if let Some((bin, _)) = crate::extensions::resolve_workiq_bin(data_dir) {
        (bin.to_string_lossy().to_string(), vec![])
    } else {
        let npx = if cfg!(windows) { "npx.cmd" } else { "npx" };
        (npx.to_string(), vec!["-y".into(), OFFICIAL_WORKIQ_PKG.into()])
    };
    args.extend(prefix);
    if !tenant_id.trim().is_empty() {
        args.push("--tenant-id".into());
        args.push(tenant_id.trim().to_string());
    }
    args.push("mcp".into());
    (cmd, args)
}

fn official_default_mode(id: &str) -> &'static str {
    match id {
        "outlook_mail" | "outlook_calendar" | "teams" => "workiq_cli",
        "notion" => "remote_oauth",
        _ => "",
    }
}

fn official_mode(store: &Store, id: &str) -> String {
    store
        .get_setting(&format!("mcp.official.{}.mode", id))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| official_default_mode(id).to_string())
}

fn official_enabled(store: &Store, id: &str) -> bool {
    store
        .get_setting(&format!("mcp.official.{}.enabled", id))
        .map(|v| matches!(v.as_str(), "true" | "1" | "yes"))
        .unwrap_or(false)
}

/// Snapshot of all strictly first-party Official MCP Connectors supported by Keystone.
pub fn official_mcp_status(eng: &Engine) -> Value {
    let store = &eng.store;
    let tenant_id = store.get_setting("mcp.m365.tenant_id").unwrap_or_default();
    let m365_has_bearer = secret_value(store, "mcp.secret.m365_bearer").is_some();
    let notion_has_token = secret_value(store, "mcp.secret.official_notion_token").is_some();
    let wiq_bin = crate::extensions::resolve_workiq_bin(&eng.data_dir);
    let wiq_job = eng.extensions.install_job("microsoft.workiq");
    let managed = list_managed_mcp(store);

    let seats = eng.seats(false);
    let cli_installed = |id: &str| seats.iter().any(|s| s.id == id && s.installed);
    let clis = json!({
        "claude": cli_installed("claude"),
        "codex": cli_installed("codex"),
        "antigravity": cli_installed("antigravity"),
        "gemini": cli_installed("gemini"),
        "copilot": cli_installed("copilot"),
    });

    let m365_item = |id: &str, name: &str, category: &str, agent365_srv: &str, desc: &str| {
        let mode = official_mode(store, id);
        let enabled = official_enabled(store, id);
        let server_name = if mode == "agent365" {
            match id {
                "outlook_mail" => "outlook_mail",
                "outlook_calendar" => "outlook_calendar",
                "teams" => "microsoft_teams",
                _ => id,
            }
        } else {
            "microsoft_workiq"
        };
        let resolved_endpoint = match mode.as_str() {
            "agent365" => {
                if tenant_id.trim().is_empty() {
                    format!("{}/{{tenantId}}/servers/{}", OFFICIAL_AGENT365_BASE, agent365_srv)
                } else {
                    agent365_url(tenant_id.trim(), agent365_srv)
                }
            }
            "workiq_http" => OFFICIAL_WORKIQ_REMOTE_URL.to_string(),
            _ => {
                if let Some((ref p, _)) = wiq_bin {
                    format!("{} mcp", p.display())
                } else {
                    format!("npx -y {} mcp", OFFICIAL_WORKIQ_PKG)
                }
            }
        };
        let active_in_managed = managed.iter().any(|m| m.enabled && m.name == server_name);
        json!({
            "id": id,
            "name": name,
            "publisher": "Microsoft",
            "official": true,
            "family": "microsoft365",
            "category": category,
            "description": desc,
            "docs_url": if mode == "agent365" { OFFICIAL_M365_DOCS } else { OFFICIAL_WORKIQ_DOCS },
            "enabled": enabled && active_in_managed,
            "mode": mode,
            "server_name": server_name,
            "resolved_endpoint": resolved_endpoint,
            "needs_tenant": mode == "agent365" && tenant_id.trim().is_empty(),
            "has_secret": m365_has_bearer,
            "modes": [
                {
                    "id": "workiq_cli",
                    "label": "Work IQ CLI (@microsoft/workiq)",
                    "badge": "Recommended",
                    "transport": "stdio",
                    "detail": "Official Microsoft 365 Work IQ MCP CLI — interactive Microsoft Entra browser login; shares one fast server across Mail, Calendar & Teams."
                },
                {
                    "id": "agent365",
                    "label": format!("Agent 365 Remote ({})", agent365_srv),
                    "badge": "Dedicated",
                    "transport": "http",
                    "detail": format!("Official Microsoft Agent 365 remote MCP server: {}/{{tenantId}}/servers/{}", OFFICIAL_AGENT365_BASE, agent365_srv)
                },
                {
                    "id": "workiq_http",
                    "label": "Work IQ Remote HTTP",
                    "badge": "Remote",
                    "transport": "http",
                    "detail": format!("Official Microsoft Work IQ hosted Streamable HTTP endpoint ({}).", OFFICIAL_WORKIQ_REMOTE_URL)
                }
            ]
        })
    };

    let notion_mode = official_mode(store, "notion");
    let notion_enabled = official_enabled(store, "notion") && managed.iter().any(|m| m.enabled && m.name == "notion");
    let notion_endpoint = if notion_mode == "local_token" {
        format!("npx -y {}", OFFICIAL_NOTION_LOCAL_PKG)
    } else {
        OFFICIAL_NOTION_REMOTE_URL.to_string()
    };

    let connectors = vec![
        m365_item(
            "outlook_mail",
            "Outlook Email",
            "Email",
            "mcp_MailTools",
            "Search, read, draft, reply to, and send Microsoft 365 Outlook emails via Microsoft's official Work IQ or Agent 365 Mail MCP server.",
        ),
        m365_item(
            "outlook_calendar",
            "Outlook Calendar",
            "Calendar",
            "mcp_CalendarTools",
            "Inspect schedule availability, list upcoming meetings, and create, update, or respond to Outlook Calendar events via Microsoft's official MCP server.",
        ),
        m365_item(
            "teams",
            "Microsoft Teams",
            "Chat & Meetings",
            "mcp_TeamsServer",
            "Read Teams chats, channels, and meeting context, and collaborate in Microsoft Teams via Microsoft's official Work IQ or Agent 365 Teams MCP server.",
        ),
        json!({
            "id": "notion",
            "name": "Notion",
            "publisher": "Notion",
            "official": true,
            "family": "notion",
            "category": "Docs & Wiki",
            "description": "Search workspaces, read & edit pages in Markdown, and query databases using Notion's official hosted MCP server (OAuth 2.0 PKCE) or official npm package.",
            "docs_url": OFFICIAL_NOTION_DOCS,
            "enabled": notion_enabled,
            "mode": notion_mode,
            "server_name": "notion",
            "resolved_endpoint": notion_endpoint,
            "needs_tenant": false,
            "has_secret": notion_has_token,
            "modes": [
                {
                    "id": "remote_oauth",
                    "label": "Official Hosted Remote (OAuth 2.0)",
                    "badge": "Recommended",
                    "transport": "http",
                    "detail": format!("Notion's official Streamable HTTP server ({}) — OAuth 2.0 PKCE sign-in, no manual API token needed.", OFFICIAL_NOTION_REMOTE_URL)
                },
                {
                    "id": "local_token",
                    "label": "Official Local Package (Integration Token)",
                    "badge": "Token",
                    "transport": "stdio",
                    "detail": format!("Notion's official {} package using a scoped internal integration secret (ntn_…).", OFFICIAL_NOTION_LOCAL_PKG)
                }
            ]
        }),
    ];

    json!({
        "official_only": true,
        "connectors": connectors,
        "m365": {
            "tenant_id": tenant_id,
            "has_bearer": m365_has_bearer,
            "workiq_installed": wiq_bin.is_some(),
            "workiq_source": wiq_bin.as_ref().map(|(_, s)| *s).unwrap_or("none"),
            "workiq_path": wiq_bin.as_ref().map(|(p, _)| p.to_string_lossy().to_string()).unwrap_or_default(),
            "workiq_job": wiq_job,
        },
        "notion": {
            "has_token": notion_has_token,
            "remote_url": OFFICIAL_NOTION_REMOTE_URL,
        },
        "clis": clis,
    })
}

/// Reconcile Keystone's managed MCP server list to match the saved state of all Official Connectors.
fn reconcile_official_servers(eng: &Engine) -> Result<(), String> {
    let store = &eng.store;
    let tenant_id = store.get_setting("mcp.m365.tenant_id").unwrap_or_default();
    let mut managed: Vec<McpServer> = list_managed_mcp(store)
        .into_iter()
        .filter(|m| m.official_id.is_empty())
        .collect();

    let mut need_workiq_cli = false;
    let mut need_workiq_http = false;

    for (id, srv_name, a365_srv) in [
        ("outlook_mail", "outlook_mail", "mcp_MailTools"),
        ("outlook_calendar", "outlook_calendar", "mcp_CalendarTools"),
        ("teams", "microsoft_teams", "mcp_TeamsServer"),
    ] {
        if !official_enabled(store, id) {
            continue;
        }
        let mode = official_mode(store, id);
        match mode.as_str() {
            "agent365" => {
                let tid = valid_tenant_id(&tenant_id)?;
                managed.push(McpServer {
                    id: format!("official_{}", id),
                    name: srv_name.into(),
                    command: String::new(),
                    args: vec![],
                    env: BTreeMap::new(),
                    headers: BTreeMap::new(),
                    url: agent365_url(&tid, a365_srv),
                    enabled: true,
                    official_id: id.into(),
                    publisher: "Microsoft".into(),
                    docs_url: OFFICIAL_M365_DOCS.into(),
                    auth_kind: "oauth".into(),
                    secret_key: "mcp.secret.m365_bearer".into(),
                    secret_format: "bearer_header".into(),
                });
            }
            "workiq_http" => {
                need_workiq_http = true;
            }
            _ => {
                need_workiq_cli = true;
            }
        }
    }

    if need_workiq_cli {
        let (cmd, args) = workiq_cmd_and_args(&eng.data_dir, &tenant_id);
        managed.push(McpServer {
            id: "official_workiq".into(),
            name: "microsoft_workiq".into(),
            command: cmd,
            args,
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            url: String::new(),
            enabled: true,
            official_id: "workiq".into(),
            publisher: "Microsoft".into(),
            docs_url: OFFICIAL_WORKIQ_DOCS.into(),
            auth_kind: "cli_oauth".into(),
            secret_key: String::new(),
            secret_format: String::new(),
        });
    } else if need_workiq_http {
        managed.push(McpServer {
            id: "official_workiq".into(),
            name: "microsoft_workiq".into(),
            command: String::new(),
            args: vec![],
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            url: OFFICIAL_WORKIQ_REMOTE_URL.into(),
            enabled: true,
            official_id: "workiq".into(),
            publisher: "Microsoft".into(),
            docs_url: OFFICIAL_WORKIQ_DOCS.into(),
            auth_kind: "oauth".into(),
            secret_key: "mcp.secret.m365_bearer".into(),
            secret_format: "bearer_header".into(),
        });
    }

    if official_enabled(store, "notion") {
        let mode = official_mode(store, "notion");
        if mode == "local_token" {
            let npx = if cfg!(windows) { "npx.cmd" } else { "npx" };
            managed.push(McpServer {
                id: "official_notion".into(),
                name: "notion".into(),
                command: npx.into(),
                args: vec!["-y".into(), OFFICIAL_NOTION_LOCAL_PKG.into()],
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                url: String::new(),
                enabled: true,
                official_id: "notion".into(),
                publisher: "Notion".into(),
                docs_url: OFFICIAL_NOTION_DOCS.into(),
                auth_kind: "token".into(),
                secret_key: "mcp.secret.official_notion_token".into(),
                secret_format: "notion_openapi_headers".into(),
            });
        } else {
            managed.push(McpServer {
                id: "official_notion".into(),
                name: "notion".into(),
                command: String::new(),
                args: vec![],
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                url: OFFICIAL_NOTION_REMOTE_URL.into(),
                enabled: true,
                official_id: "notion".into(),
                publisher: "Notion".into(),
                docs_url: OFFICIAL_NOTION_DOCS.into(),
                auth_kind: "oauth".into(),
                secret_key: String::new(),
                secret_format: String::new(),
            });
        }
    }

    save_managed_mcp(store, &managed)
}

/// Update shared Microsoft 365 / Notion official MCP settings and/or enable/disable a connector.
pub fn configure_official_mcp(eng: &Engine, body: &Value) -> Result<Value, String> {
    let store = &eng.store;

    if let Some(tid) = body.get("tenant_id").and_then(|v| v.as_str()) {
        let trimmed = tid.trim();
        if !trimmed.is_empty() {
            valid_tenant_id(trimmed)?;
        }
        store.set_setting("mcp.m365.tenant_id", trimmed)?;
    }
    if let Some(tok) = body.get("m365_bearer").and_then(|v| v.as_str()) {
        store.set_setting("mcp.secret.m365_bearer", tok.trim())?;
    }
    if body.get("clear_m365_bearer").and_then(|v| v.as_bool()).unwrap_or(false) {
        store.set_setting("mcp.secret.m365_bearer", "")?;
    }
    if let Some(tok) = body.get("notion_token").and_then(|v| v.as_str()) {
        store.set_setting("mcp.secret.official_notion_token", tok.trim())?;
    }
    if body.get("clear_notion_token").and_then(|v| v.as_bool()).unwrap_or(false) {
        store.set_setting("mcp.secret.official_notion_token", "")?;
    }

    if let Some(id) = body.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        if !matches!(id, "outlook_mail" | "outlook_calendar" | "teams" | "notion") {
            return Err(format!("Unknown official connector '{}'. Only official Microsoft (Outlook Email, Outlook Calendar, Teams) and Notion connectors are allowed.", id));
        }
        let next_mode = body
            .get("mode")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| official_mode(store, id));

        let valid_mode = match id {
            "notion" => matches!(next_mode.as_str(), "remote_oauth" | "local_token"),
            _ => matches!(next_mode.as_str(), "workiq_cli" | "agent365" | "workiq_http"),
        };
        if !valid_mode {
            return Err(format!("Unsupported official mode '{}' for '{}'.", next_mode, id));
        }

        let next_enabled = body
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or_else(|| official_enabled(store, id));

        if next_enabled && next_mode == "agent365" {
            let tid = store.get_setting("mcp.m365.tenant_id").unwrap_or_default();
            valid_tenant_id(&tid)?;
        }
        if next_enabled && id == "notion" && next_mode == "local_token" && secret_value(store, "mcp.secret.official_notion_token").is_none() {
            return Err("Save your Notion internal integration token (ntn_…) first, or use Official Hosted Remote (OAuth 2.0).".into());
        }

        store.set_setting(&format!("mcp.official.{}.mode", id), &next_mode)?;
        store.set_setting(&format!("mcp.official.{}.enabled", id), if next_enabled { "true" } else { "false" })?;
    }

    reconcile_official_servers(eng)?;
    Ok(json!({
        "official": official_mcp_status(eng),
        "mcp": mcp_overview(store, None),
    }))
}

fn find_managed_for_official(store: &Store, official_id: &str) -> Result<McpServer, String> {
    let managed = list_managed_mcp(store);
    let target_name = if matches!(official_id, "outlook_mail" | "outlook_calendar" | "teams") {
        let mode = official_mode(store, official_id);
        if mode == "agent365" {
            match official_id {
                "outlook_mail" => "outlook_mail",
                "outlook_calendar" => "outlook_calendar",
                "teams" => "microsoft_teams",
                _ => official_id,
            }
        } else {
            "microsoft_workiq"
        }
    } else if official_id == "notion" {
        "notion"
    } else {
        return Err(format!("Unknown official connector '{}'.", official_id));
    };
    managed
        .into_iter()
        .find(|m| m.enabled && m.name == target_name)
        .ok_or_else(|| "Enable this official connector first.".to_string())
}

fn run_cli_quick(bin: &Path, args: &[String]) -> Result<String, String> {
    let mut cmd = command(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let out = cmd.output().map_err(|e| format!("Could not run {}: {}", bin.display(), e))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    )
    .trim()
    .to_string();
    if out.status.success() {
        Ok(combined)
    } else {
        Err(if combined.is_empty() { format!("Exited with {}", out.status) } else { combined })
    }
}

/// Sync an enabled official MCP connector into one or all installed CLIs (`claude`, `codex`, `gemini`, `all`).
pub fn sync_official_to_cli(eng: &Engine, official_id: &str, target_cli: &str) -> Result<Value, String> {
    let srv = find_managed_for_official(&eng.store, official_id)?;
    let secret = secret_value(&eng.store, &srv.secret_key);
    let seats = eng.seats(false);
    let targets: Vec<&str> = match target_cli {
        "claude" | "codex" | "antigravity" | "gemini" => vec![target_cli],
        "" | "all" => vec!["claude", "codex", "antigravity", "gemini"],
        other => return Err(format!("Unsupported CLI target '{}'.", other)),
    };

    let mut results = Map::new();
    for cli in targets {
        let Some(seat) = seats.iter().find(|s| s.id == cli && s.installed && !s.path.is_empty()) else {
            results.insert(cli.into(), json!({ "ok": false, "skipped": true, "message": "CLI not installed" }));
            continue;
        };
        let bin = PathBuf::from(&seat.path);
        let res = match cli {
            "claude" => {
                let _ = run_cli_quick(&bin, &["mcp".into(), "remove".into(), srv.name.clone(), "-s".into(), "user".into()]);
                let mut args = vec!["mcp".into(), "add".into(), "--scope".into(), "user".into()];
                if !srv.url.is_empty() {
                    args.extend(["--transport".into(), "http".into()]);
                    if let Some(ref tok) = secret {
                        if srv.secret_format.is_empty() || srv.secret_format == "bearer_header" {
                            args.extend(["--header".into(), format!("Authorization: Bearer {}", tok)]);
                        }
                    }
                    args.push(srv.name.clone());
                    args.push(srv.url.clone());
                } else {
                    if let Some(ref tok) = secret {
                        if srv.secret_format == "notion_openapi_headers" {
                            let h = json!({ "Authorization": format!("Bearer {}", tok), "Notion-Version": "2022-06-28" }).to_string();
                            args.extend(["-e".into(), format!("OPENAPI_MCP_HEADERS={}", h)]);
                        }
                    }
                    args.push(srv.name.clone());
                    args.push("--".into());
                    args.push(srv.command.clone());
                    args.extend(srv.args.clone());
                }
                run_cli_quick(&bin, &args)
            }
            "codex" => {
                let _ = run_cli_quick(&bin, &["mcp".into(), "remove".into(), srv.name.clone()]);
                let mut args = vec!["mcp".into(), "add".into(), srv.name.clone()];
                if !srv.url.is_empty() {
                    args.extend(["--url".into(), srv.url.clone()]);
                } else {
                    if let Some(ref tok) = secret {
                        if srv.secret_format == "notion_openapi_headers" {
                            let h = json!({ "Authorization": format!("Bearer {}", tok), "Notion-Version": "2022-06-28" }).to_string();
                            args.extend(["--env".into(), format!("OPENAPI_MCP_HEADERS={}", h)]);
                        }
                    }
                    args.push("--".into());
                    args.push(srv.command.clone());
                    args.extend(srv.args.clone());
                }
                run_cli_quick(&bin, &args)
            }
            "antigravity" => {
                let _ = run_cli_quick(&bin, &["mcp".into(), "remove".into(), srv.name.clone()]);
                let mut args = vec!["mcp".into(), "add".into()];
                if !srv.url.is_empty() {
                    args.extend(["--type".into(), "http".into()]);
                    if let Some(ref tok) = secret {
                        if srv.secret_format.is_empty() || srv.secret_format == "bearer_header" {
                            args.extend(["--header".into(), format!("Authorization: Bearer {}", tok)]);
                        }
                    }
                    args.push(srv.name.clone());
                    args.push(srv.url.clone());
                } else {
                    if let Some(ref tok) = secret {
                        if srv.secret_format == "notion_openapi_headers" {
                            let h = json!({ "Authorization": format!("Bearer {}", tok), "Notion-Version": "2022-06-28" }).to_string();
                            args.extend(["--env".into(), format!("OPENAPI_MCP_HEADERS={}", h)]);
                        }
                    }
                    args.push(srv.name.clone());
                    args.push("--".into());
                    args.push(srv.command.clone());
                    args.extend(srv.args.clone());
                }
                run_cli_quick(&bin, &args)
            }
            "gemini" => {
                let _ = run_cli_quick(&bin, &["mcp".into(), "remove".into(), srv.name.clone(), "--scope".into(), "user".into()]);
                let mut args = vec!["mcp".into(), "add".into(), "--scope".into(), "user".into()];
                if !srv.url.is_empty() {
                    args.extend(["--transport".into(), "http".into(), srv.name.clone(), srv.url.clone()]);
                } else {
                    if let Some(ref tok) = secret {
                        if srv.secret_format == "notion_openapi_headers" {
                            let h = json!({ "Authorization": format!("Bearer {}", tok), "Notion-Version": "2022-06-28" }).to_string();
                            args.extend(["-e".into(), format!("OPENAPI_MCP_HEADERS={}", h)]);
                        }
                    }
                    args.push(srv.name.clone());
                    args.push(srv.command.clone());
                    args.extend(srv.args.clone());
                }
                run_cli_quick(&bin, &args)
            }
            _ => Err("Unsupported CLI".into()),
        };
        match res {
            Ok(msg) => {
                results.insert(cli.into(), json!({ "ok": true, "message": if msg.is_empty() { format!("Synced {} to {}", srv.name, cli) } else { msg } }));
            }
            Err(e) => {
                results.insert(cli.into(), json!({ "ok": false, "message": e }));
            }
        }
    }

    Ok(json!({ "server": srv.name, "results": results }))
}

/// Launch an interactive PTY terminal inside Keystone to complete official OAuth / Microsoft Entra sign-in.
pub fn open_official_auth_terminal(
    eng: &Arc<Engine>,
    official_id: &str,
    target: &str,
    cols: u16,
    rows: u16,
) -> Result<Arc<crate::term::Session>, String> {
    let dir = crate::setup::setup_dir(&eng.data_dir);
    let slot = format!("mcp-auth-{}", clean_mcp_id(official_id));
    eng.terms.close_seat(&slot);

    if target == "workiq" {
        let tenant_id = eng.store.get_setting("mcp.m365.tenant_id").unwrap_or_default();
        let (prog, mut args) = if let Some((bin, _)) = crate::extensions::resolve_workiq_bin(&eng.data_dir) {
            (bin, vec![])
        } else {
            let npx = if cfg!(windows) { "npx.cmd" } else { "npx" };
            (PathBuf::from(npx), vec!["-y".into(), OFFICIAL_WORKIQ_PKG.into()])
        };
        if !tenant_id.trim().is_empty() {
            args.push("--tenant-id".into());
            args.push(tenant_id.trim().to_string());
        }
        args.extend(["ask".into(), "-q".into(), "What meetings do I have today?".into()]);
        let display = format!("workiq {}", args.join(" "));
        return eng.terms.spawn(&slot, "workiq-login", &display, &prog, &args, &dir, cols, rows);
    }

    let srv = find_managed_for_official(&eng.store, official_id)?;
    let _ = sync_official_to_cli(eng, official_id, target);
    let seats = eng.seats(false);
    let seat = seats
        .iter()
        .find(|s| s.id == target && s.installed && !s.path.is_empty())
        .ok_or_else(|| format!("{} CLI is not installed yet.", target))?;
    let prog = PathBuf::from(&seat.path);
    let (args, display) = match target {
        "claude" => (vec!["mcp".into(), "login".into(), srv.name.clone()], format!("claude mcp login {}", srv.name)),
        "codex" => (vec!["mcp".into(), "login".into(), srv.name.clone()], format!("codex mcp login {}", srv.name)),
        "antigravity" => (vec![], format!("agy (type /mcp to authenticate {})", srv.name)),
        "gemini" => (vec!["--skip-trust".into()], format!("gemini (type /mcp auth {})", srv.name)),
        other => return Err(format!("Interactive OAuth login is not available for '{}'.", other)),
    };
    eng.terms.spawn(&slot, "mcp-login", &display, &prog, &args, &dir, cols, rows)
}

// ---------------------------------------------------------------------------------------------
// Custom skills & path-scoped rules editor
// ---------------------------------------------------------------------------------------------

fn clean_slug(raw: &str) -> Result<String, String> {
    let s: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() || s.len() > 64 {
        return Err("Name must be 1-64 letters, numbers, hyphens, or underscores.".into());
    }
    Ok(s)
}

pub fn global_skills_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("custom-skills")
}

/// List all user-created global skills and project `.agents/skills/` + `.claude/rules/`.
pub fn list_custom_assets(data_dir: &Path, project: Option<&Project>) -> Value {
    let mut skills = vec![];

    // Global custom skills under `<data_dir>/custom-skills/<slug>/SKILL.md`
    let gdir = global_skills_dir(data_dir);
    if let Ok(rd) = std::fs::read_dir(&gdir) {
        for ent in rd.flatten() {
            if !ent.path().is_dir() {
                continue;
            }
            let slug = ent.file_name().to_string_lossy().to_string();
            let md = ent.path().join("SKILL.md");
            if let Ok(content) = std::fs::read_to_string(&md) {
                skills.push(json!({ "scope": "global", "slug": slug, "path": md.to_string_lossy(), "content": content }));
            }
        }
    }

    let mut rules = vec![];
    if let Some(p) = project {
        let root = Path::new(&p.path);
        let pskills = root.join(".agents").join("skills");
        if let Ok(rd) = std::fs::read_dir(&pskills) {
            for ent in rd.flatten() {
                if !ent.path().is_dir() {
                    continue;
                }
                let slug = ent.file_name().to_string_lossy().to_string();
                let md = ent.path().join("SKILL.md");
                if let Ok(content) = std::fs::read_to_string(&md) {
                    skills.push(json!({ "scope": p.id, "slug": slug, "path": format!(".agents/skills/{}/SKILL.md", slug), "content": content }));
                }
            }
        }
        let prules = root.join(".claude").join("rules");
        if let Ok(rd) = std::fs::read_dir(&prules) {
            for ent in rd.flatten() {
                let path = ent.path();
                if path.extension().and_then(|e| e.to_str()) != Some("md") {
                    continue;
                }
                let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
                if let Ok(content) = std::fs::read_to_string(&path) {
                    rules.push(json!({ "name": name, "path": format!(".claude/rules/{}.md", name), "content": content }));
                }
            }
        }
    }

    skills.sort_by(|a, b| a["slug"].as_str().cmp(&b["slug"].as_str()));
    rules.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let hooks = list_custom_hooks(data_dir, project);
    json!({ "skills": skills, "rules": rules, "hooks": hooks })
}

pub fn save_custom_skill(data_dir: &Path, project: Option<&Project>, scope: &str, raw_slug: &str, content: &str) -> Result<Value, String> {
    let slug = clean_slug(raw_slug)?;
    if content.trim().is_empty() {
        return Err("Skill content cannot be empty.".into());
    }
    if scope == "global" || scope.is_empty() {
        let dir = global_skills_dir(data_dir).join(&slug);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let p = dir.join("SKILL.md");
        std::fs::write(&p, content).map_err(|e| e.to_string())?;
        Ok(json!({ "scope": "global", "slug": slug, "path": p.to_string_lossy() }))
    } else {
        let proj = project.ok_or("Project not found")?;
        let root = Path::new(&proj.path);
        let dir = root.join(".agents").join("skills").join(&slug);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("SKILL.md"), content).map_err(|e| e.to_string())?;
        // Write thin pointer shim in `.claude/skills/<slug>/SKILL.md` so Claude Code discovers it too.
        let cdir = root.join(".claude").join("skills").join(&slug);
        if std::fs::create_dir_all(&cdir).is_ok() {
            let shim = format!(
                "---\nname: {}\ndescription: Project skill defined in .agents/skills/{}/SKILL.md\n---\n\nRead and follow `../../../.agents/skills/{}/SKILL.md`.\n",
                slug, slug, slug
            );
            let _ = std::fs::write(cdir.join("SKILL.md"), shim);
        }
        Ok(json!({ "scope": proj.id, "slug": slug, "path": format!(".agents/skills/{}/SKILL.md", slug) }))
    }
}

pub fn delete_custom_skill(data_dir: &Path, project: Option<&Project>, scope: &str, raw_slug: &str) -> Result<(), String> {
    let slug = clean_slug(raw_slug)?;
    if scope == "global" || scope.is_empty() {
        let dir = global_skills_dir(data_dir).join(&slug);
        if dir.is_dir() {
            std::fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
    } else {
        let proj = project.ok_or("Project not found")?;
        let root = Path::new(&proj.path);
        let dir = root.join(".agents").join("skills").join(&slug);
        if dir.is_dir() {
            std::fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let cdir = root.join(".claude").join("skills").join(&slug);
        if cdir.is_dir() {
            let _ = std::fs::remove_dir_all(cdir);
        }
    }
    Ok(())
}

pub fn save_project_rule(project: &Project, raw_name: &str, content: &str) -> Result<Value, String> {
    let name = clean_slug(raw_name)?;
    if content.trim().is_empty() {
        return Err("Rule content cannot be empty.".into());
    }
    let dir = Path::new(&project.path).join(".claude").join("rules");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let p = dir.join(format!("{}.md", name));
    std::fs::write(&p, content).map_err(|e| e.to_string())?;
    Ok(json!({ "name": name, "path": format!(".claude/rules/{}.md", name) }))
}

pub fn delete_project_rule(project: &Project, raw_name: &str) -> Result<(), String> {
    let name = clean_slug(raw_name)?;
    let p = Path::new(&project.path).join(".claude").join("rules").join(format!("{}.md", name));
    if p.is_file() {
        std::fs::remove_file(p).map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Custom Lifecycle Hooks (`<data_dir>/hooks.json` global & `.keystone/hooks.json` project)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomHook {
    pub id: String,
    #[serde(default)]
    pub scope: String,
    pub event: String,
    #[serde(default)]
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub matcher: String,
    #[serde(default = "default_hook_timeout")]
    pub timeout: u64,
    #[serde(default)]
    pub fail_closed: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub path: String,
}

fn default_hook_timeout() -> u64 {
    10
}

pub fn valid_hook_event(ev: &str) -> Option<&'static str> {
    match ev.trim() {
        "preToolUse" | "PreToolUse" | "pre_tool" => Some("preToolUse"),
        "beforeShellExecution" | "before_shell" => Some("beforeShellExecution"),
        "postEdit" | "PostToolUse" | "afterFileEdit" | "post_edit" => Some("postEdit"),
        "afterTurn" | "stop" | "Stop" | "after_turn" => Some("afterTurn"),
        _ => None,
    }
}

fn hooks_file_path(data_dir: &Path, project: Option<&Project>, scope: &str) -> Result<PathBuf, String> {
    if scope.is_empty() || scope == "global" {
        Ok(data_dir.join("hooks.json"))
    } else {
        let proj = project.ok_or("Project not found")?;
        Ok(Path::new(&proj.path).join(".keystone").join("hooks.json"))
    }
}

fn read_hooks_file(path: &Path, scope: &str, display_path: &str) -> Vec<CustomHook> {
    let Ok(raw) = std::fs::read_to_string(path) else { return vec![] };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else { return vec![] };
    let Some(map) = v.get("hooks").and_then(|x| x.as_object()) else { return vec![] };
    let mut out = vec![];
    for (ev_key, arr) in map {
        let Some(norm_ev) = valid_hook_event(ev_key) else { continue };
        for (idx, item) in arr.as_array().into_iter().flatten().enumerate() {
            let cmd = item.get("command").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if cmd.is_empty() {
                continue;
            }
            let id = item
                .get("id")
                .and_then(|x| x.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("{}_{}", norm_ev, idx + 1));
            let name = item
                .get("name")
                .and_then(|x| x.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| id.clone());
            let matcher = item.get("matcher").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let timeout = item.get("timeout").and_then(|x| x.as_u64()).unwrap_or(10).clamp(1, 60);
            let fail_closed = item
                .get("fail_closed")
                .or_else(|| item.get("failClosed"))
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let enabled = item.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
            out.push(CustomHook {
                id,
                scope: scope.to_string(),
                event: norm_ev.to_string(),
                name,
                command: cmd,
                matcher,
                timeout,
                fail_closed,
                enabled,
                path: display_path.to_string(),
            });
        }
    }
    out
}

fn write_hooks_file(path: &Path, list: &[CustomHook]) -> Result<(), String> {
    let mut hooks_map: Map<String, Value> = Map::new();
    for h in list {
        let entry = json!({
            "id": h.id,
            "name": h.name,
            "command": h.command,
            "matcher": h.matcher,
            "timeout": h.timeout.clamp(1, 60),
            "failClosed": h.fail_closed,
            "enabled": h.enabled,
        });
        hooks_map
            .entry(h.event.clone())
            .or_insert_with(|| Value::Array(vec![]))
            .as_array_mut()
            .unwrap()
            .push(entry);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let doc = json!({ "version": 1, "hooks": Value::Object(hooks_map) });
    let body = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())? + "\n";
    std::fs::write(path, body).map_err(|e| e.to_string())
}

pub fn list_custom_hooks(data_dir: &Path, project: Option<&Project>) -> Vec<CustomHook> {
    let gpath = data_dir.join("hooks.json");
    let mut out = read_hooks_file(&gpath, "global", &gpath.to_string_lossy());
    if let Some(p) = project {
        let root = Path::new(&p.path);
        let ppath = root.join(".keystone").join("hooks.json");
        out.extend(read_hooks_file(&ppath, &p.id, ".keystone/hooks.json"));
    }
    out
}

/// Load all enabled hooks for one event across global `<data_dir>/hooks.json` and project `.keystone/hooks.json`.
pub fn load_hooks_for_event(data_dir: &Path, project_path: Option<&Path>, event: &str) -> Vec<CustomHook> {
    let Some(norm) = valid_hook_event(event) else { return vec![] };
    let mut out = read_hooks_file(&data_dir.join("hooks.json"), "global", "hooks.json");
    if let Some(root) = project_path {
        out.extend(read_hooks_file(&root.join(".keystone").join("hooks.json"), "project", ".keystone/hooks.json"));
    }
    out.into_iter()
        .filter(|h| {
            if !h.enabled {
                return false;
            }
            if norm == "preToolUse" || norm == "beforeShellExecution" {
                h.event == "preToolUse" || h.event == "beforeShellExecution"
            } else {
                h.event == norm
            }
        })
        .collect()
}

pub fn save_custom_hook(data_dir: &Path, project: Option<&Project>, body: &Value) -> Result<CustomHook, String> {
    let s = |k: &str| body.get(k).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let scope = {
        let sc = s("scope");
        if sc.is_empty() { "global".into() } else { sc }
    };
    let event = valid_hook_event(&s("event"))
        .ok_or("Hook event must be one of: preToolUse, beforeShellExecution, postEdit, afterTurn.")?
        .to_string();
    let command = s("command");
    if command.is_empty() {
        return Err("Hook command cannot be empty.".into());
    }
    let matcher = s("matcher");
    if !matcher.is_empty() {
        regex::Regex::new(&matcher).map_err(|e| format!("Invalid regex matcher: {}", e))?;
    }
    let name = {
        let n = s("name");
        if n.is_empty() {
            command.split_whitespace().next().unwrap_or("hook").to_string()
        } else {
            n
        }
    };
    let id = {
        let raw_id = s("id");
        if raw_id.is_empty() { new_id("hook") } else { clean_slug(&raw_id)? }
    };
    let timeout = body.get("timeout").and_then(|x| x.as_u64()).unwrap_or(10).clamp(1, 60);
    let fail_closed = body
        .get("fail_closed")
        .or_else(|| body.get("failClosed"))
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let enabled = body.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);

    let file = hooks_file_path(data_dir, project, &scope)?;
    let display = if scope == "global" {
        file.to_string_lossy().to_string()
    } else {
        ".keystone/hooks.json".to_string()
    };
    let mut existing = read_hooks_file(&file, &scope, &display);
    let hook = CustomHook {
        id: id.clone(),
        scope: scope.clone(),
        event,
        name,
        command,
        matcher,
        timeout,
        fail_closed,
        enabled,
        path: display,
    };
    if let Some(slot) = existing.iter_mut().find(|h| h.id == id) {
        *slot = hook.clone();
    } else {
        existing.push(hook.clone());
    }
    write_hooks_file(&file, &existing)?;
    Ok(hook)
}

pub fn delete_custom_hook(data_dir: &Path, project: Option<&Project>, scope: &str, id: &str) -> Result<(), String> {
    let sc = if scope.is_empty() { "global" } else { scope };
    let file = hooks_file_path(data_dir, project, sc)?;
    if !file.is_file() {
        return Ok(());
    }
    let display = file.to_string_lossy().to_string();
    let mut existing = read_hooks_file(&file, sc, &display);
    existing.retain(|h| h.id != id);
    write_hooks_file(&file, &existing)
}

// ---------------------------------------------------------------------------------------------
// Scheduled automations
// ---------------------------------------------------------------------------------------------

pub fn create_or_update_automation(store: &Store, body: &Value, existing_id: Option<&str>) -> Result<Automation, String> {
    let s = |k: &str| body.get(k).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let project_id = s("project_id");
    if store.get_project(&project_id).is_none() {
        return Err("Choose a valid project.".into());
    }
    let name = s("name");
    let prompt = s("prompt");
    if name.is_empty() || prompt.is_empty() {
        return Err("An automation needs both a name and a prompt.".into());
    }
    let interval_mins = body.get("interval_mins").and_then(|x| x.as_i64()).unwrap_or(60).clamp(1, 43_200);
    let enabled = body.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
    let seat = {
        let v = s("seat");
        if v.is_empty() { "claude".into() } else { v }
    };
    let model = {
        let v = s("model");
        if v.is_empty() { "auto".into() } else { v }
    };
    let mode = {
        let v = s("mode");
        if ["plan", "edit", "full"].contains(&v.as_str()) { v } else { "plan".into() }
    };
    let now = now_ms();
    let prev = existing_id.and_then(|id| store.get_automation(id));
    let id = existing_id.map(|x| x.to_string()).unwrap_or_else(|| new_id("auto"));
    let auto = Automation {
        id,
        project_id,
        name,
        prompt,
        seat,
        model,
        mode,
        interval_mins,
        enabled,
        last_run_at: prev.as_ref().map(|p| p.last_run_at).unwrap_or(0),
        next_run_at: if enabled { now + interval_mins * 60_000 } else { 0 },
        last_thread_id: prev.as_ref().map(|p| p.last_thread_id.clone()).unwrap_or_default(),
        last_status: prev.as_ref().map(|p| p.last_status.clone()).unwrap_or_default(),
        created_at: prev.as_ref().map(|p| p.created_at).unwrap_or(now),
    };
    store.save_automation(&auto)
}

/// Trigger one automation immediately, creating a thread and sending its prompt.
pub fn run_automation_now(eng: &Arc<Engine>, id: &str) -> Result<Value, String> {
    let mut a = eng.store.get_automation(id).ok_or("Automation not found")?;
    let title = format!("[Auto] {}", a.name);
    let thread = eng.store.create_thread(&a.project_id, &a.seat, &a.model, &a.mode, "", "", &title)?;
    let now = now_ms();
    a.last_run_at = now;
    a.next_run_at = if a.enabled { now + a.interval_mins.max(1) * 60_000 } else { 0 };
    a.last_thread_id = thread.id.clone();
    match runner::send(eng, &thread.id, &a.prompt, false) {
        Ok(_) => {
            a.last_status = "started".into();
            let saved = eng.store.save_automation(&a)?;
            Ok(json!({ "automation": saved, "thread": thread }))
        }
        Err(e) => {
            a.last_status = format!("error: {}", e);
            let _ = eng.store.save_automation(&a);
            Err(e)
        }
    }
}

/// Spawn the background scheduler thread (ticks every 30s while Keystone is running).
pub fn start_scheduler(eng: Arc<Engine>) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(30));
        let now = now_ms();
        for a in eng.store.list_automations(None) {
            if a.enabled && a.next_run_at > 0 && a.next_run_at <= now {
                let _ = run_automation_now(&eng, &a.id);
            }
        }
        // Idle memory reflection ("Auto-Dream") — only runs when no threads are active and cooldown elapsed.
        crate::dream::maybe_auto_dream(&eng);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_config_materializes_only_enabled_servers() {
        let store = Store::open_memory().unwrap();
        let dir = std::env::temp_dir().join(format!("ks-mcp-{}", new_id("m")));
        save_managed_mcp(
            &store,
            &[
                McpServer {
                    id: "1".into(),
                    name: "docs".into(),
                    command: "npx".into(),
                    args: vec!["-y".into(), "docs-mcp".into()],
                    enabled: true,
                    ..Default::default()
                },
                McpServer {
                    id: "2".into(),
                    name: "off".into(),
                    command: "node".into(),
                    enabled: false,
                    ..Default::default()
                },
            ],
        )
        .unwrap();
        let cfg = materialize_mcp_config(&dir, &store, "http://127.0.0.1:4318", false).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert!(v["mcpServers"]["docs"].is_object());
        assert!(v["mcpServers"]["off"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn official_connectors_configure_m365_and_notion_without_leaking_secrets() {
        let dir = std::env::temp_dir().join(format!("ks-off-{}", new_id("o")));
        let eng = Engine::open_at(dir.clone()).unwrap();

        // 1. Enable Notion in default Official Hosted Remote OAuth mode
        configure_official_mcp(&eng, &json!({ "id": "notion", "enabled": true })).unwrap();
        let managed = list_managed_mcp(&eng.store);
        let notion = managed.iter().find(|m| m.name == "notion").unwrap();
        assert_eq!(notion.url, OFFICIAL_NOTION_REMOTE_URL);
        assert_eq!(notion.publisher, "Notion");

        // 2. Agent 365 requires a valid tenant ID
        assert!(configure_official_mcp(&eng, &json!({ "id": "outlook_mail", "enabled": true, "mode": "agent365" })).is_err());
        assert!(configure_official_mcp(&eng, &json!({ "tenant_id": "../bad", "id": "outlook_mail", "enabled": true, "mode": "agent365" })).is_err());

        // 3. Configure Outlook Email, Calendar, and Teams on Agent 365 with bearer secret
        configure_official_mcp(
            &eng,
            &json!({
                "tenant_id": "contoso.onmicrosoft.com",
                "m365_bearer": "eyJ-super-secret-entra-token",
                "id": "outlook_mail",
                "enabled": true,
                "mode": "agent365"
            }),
        )
        .unwrap();
        configure_official_mcp(&eng, &json!({ "id": "outlook_calendar", "enabled": true, "mode": "agent365" })).unwrap();
        configure_official_mcp(&eng, &json!({ "id": "teams", "enabled": true, "mode": "agent365" })).unwrap();

        // Public overview & official status MUST NOT leak raw secret
        let overview_str = mcp_overview(&eng.store, None).to_string();
        assert!(!overview_str.contains("eyJ-super-secret-entra-token"));
        let status_str = official_mcp_status(&eng).to_string();
        assert!(!status_str.contains("eyJ-super-secret-entra-token"));

        // Materialized runtime config injects Bearer header and official Agent 365 URLs
        let cfg = materialize_mcp_config_for("copilot", &dir, &eng.store, "", false).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(
            v["mcpServers"]["outlook_mail"]["url"],
            "https://agent365.svc.cloud.microsoft/agents/tenants/contoso.onmicrosoft.com/servers/mcp_MailTools"
        );
        assert_eq!(
            v["mcpServers"]["outlook_calendar"]["url"],
            "https://agent365.svc.cloud.microsoft/agents/tenants/contoso.onmicrosoft.com/servers/mcp_CalendarTools"
        );
        assert_eq!(
            v["mcpServers"]["microsoft_teams"]["url"],
            "https://agent365.svc.cloud.microsoft/agents/tenants/contoso.onmicrosoft.com/servers/mcp_TeamsServer"
        );
        assert_eq!(
            v["mcpServers"]["outlook_mail"]["headers"]["Authorization"],
            "Bearer eyJ-super-secret-entra-token"
        );
        assert_eq!(v["mcpServers"]["notion"]["url"], "https://mcp.notion.com/mcp");
        assert_eq!(v["mcpServers"]["notion"]["tools"], json!(["*"]));

        // Verify Copilot uses deferred MCP by default when Keystone MCP is included, while Claude keeps native mcp
        if crate::guardrails::keystone_cli_path().is_some() {
            let cop_cfg = materialize_mcp_config_for("copilot", &dir, &eng.store, "", true).unwrap();
            let cv: Value = serde_json::from_str(&std::fs::read_to_string(&cop_cfg).unwrap()).unwrap();
            assert_eq!(cv["mcpServers"]["keystone"]["args"], json!(["mcp", "--deferred"]));

            let cl_cfg = materialize_mcp_config_for("claude", &dir, &eng.store, "", true).unwrap();
            let clv: Value = serde_json::from_str(&std::fs::read_to_string(&cl_cfg).unwrap()).unwrap();
            assert_eq!(clv["mcpServers"]["keystone"]["args"], json!(["mcp"]));

            eng.store.set_setting("tools.defer", "false").unwrap();
            let cop_off = materialize_mcp_config_for("copilot", &dir, &eng.store, "", true).unwrap();
            let cv_off: Value = serde_json::from_str(&std::fs::read_to_string(&cop_off).unwrap()).unwrap();
            assert_eq!(cv_off["mcpServers"]["keystone"]["args"], json!(["mcp"]));
            let _ = eng.store.delete_setting("tools.defer");
        }

        // Codex args never include the raw bearer token on the command line (uses env var)
        let (cargs, cenvs) = codex_mcp_args_and_env(&eng.store);
        assert!(!cargs.join(" ").contains("eyJ-super-secret-entra-token"));
        assert!(cargs.iter().any(|a| a.contains("mcp_servers.notion.url=\"https://mcp.notion.com/mcp\"")));
        assert!(cenvs.iter().any(|(_, val)| val == "eyJ-super-secret-entra-token"));

        // 4. Switch Outlook Mail to official Work IQ CLI mode -> creates single microsoft_workiq server
        configure_official_mcp(&eng, &json!({ "id": "outlook_mail", "enabled": true, "mode": "workiq_cli" })).unwrap();
        let managed2 = list_managed_mcp(&eng.store);
        assert!(managed2.iter().any(|m| m.name == "microsoft_workiq" && m.args.iter().any(|a| a == "mcp")));

        // 5. Reject unofficial/unknown connector IDs
        assert!(configure_official_mcp(&eng, &json!({ "id": "random_third_party", "enabled": true })).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
