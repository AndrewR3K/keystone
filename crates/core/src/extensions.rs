//! VS Code Extension discovery, first-class plugin runtime catalog, 1-click installer, and
//! local background service plugins (Azurite Azure Storage Emulator, Vue Official / Nuxt,
//! Tailwind CSS IntelliSense, Python / Pyright, rust-analyzer, Better Comments).

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use crate::util::now_ms;
use crate::Engine;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
pub struct VscodeExtInfo {
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: String,
    pub description: String,
    pub path: String,
    pub keystone_bridge: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallJob {
    pub id: String,
    pub state: String,
    pub log: String,
    pub error: String,
    pub updated_at: i64,
}

struct ServiceProc {
    child: Option<Child>,
    running: bool,
    started_at: i64,
    logs: Vec<String>,
    blob_port: u16,
    queue_port: u16,
    table_port: u16,
}

impl Default for ServiceProc {
    fn default() -> Self {
        Self {
            child: None,
            running: false,
            started_at: 0,
            logs: vec![],
            blob_port: 10000,
            queue_port: 10001,
            table_port: 10002,
        }
    }
}

#[derive(Default)]
pub struct ExtensionHub {
    installs: Arc<Mutex<HashMap<String, InstallJob>>>,
    azurite: Arc<Mutex<ServiceProc>>,
}

pub fn plugins_root(data_dir: &Path) -> PathBuf {
    let d = data_dir.join("plugins");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn vscode_extensions_dir() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let p = PathBuf::from(home).join(".vscode").join("extensions");
    if p.is_dir() { Some(p) } else { None }
}

/// Scan `~/.vscode/extensions` for installed VS Code extensions and report which ones Keystone bridges natively.
pub fn scan_vscode_extensions() -> Vec<VscodeExtInfo> {
    let Some(root) = vscode_extensions_dir() else { return vec![] };
    let Ok(rd) = std::fs::read_dir(&root) else { return vec![] };
    let mut by_id: HashMap<String, VscodeExtInfo> = HashMap::new();
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().to_string();
        if dir_name.starts_with('.') {
            continue;
        }
        let pkg_path = dir.join("package.json");
        let Ok(raw) = std::fs::read_to_string(&pkg_path) else { continue };
        let Ok(pkg) = serde_json::from_str::<Value>(&raw) else { continue };
        let publisher = pkg.get("publisher").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let pkg_name = pkg.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if publisher.is_empty() || pkg_name.is_empty() {
            continue;
        }
        let id = format!("{}.{}", publisher.to_lowercase(), pkg_name.to_lowercase());
        let display = pkg
            .get("displayName")
            .and_then(|x| x.as_str())
            .filter(|s| !s.starts_with('%'))
            .unwrap_or(&pkg_name)
            .to_string();
        let desc = pkg
            .get("description")
            .and_then(|x| x.as_str())
            .filter(|s| !s.starts_with('%'))
            .unwrap_or("")
            .to_string();
        let version = pkg.get("version").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let bridge = match id.as_str() {
            "vue.volar" => "Vue Language Server (LSP) bridged natively".into(),
            "bradlc.vscode-tailwindcss" => "Tailwind CSS Language Server bridged natively".into(),
            "aaron-bond.better-comments" => "Editor comment decorations bridged natively".into(),
            "ms-python.debugpy" => "Python Debugger bridged natively".into(),
            "ms-python.vscode-pylance" | "ms-python.python" => "Supported via Pyright LSP".into(),
            "azurite.azurite" => "Azurite storage service bridged natively".into(),
            "rust-lang.rust-analyzer" => "rust-analyzer LSP bridged natively".into(),
            "esbenp.prettier-vscode" | "dbaeumer.vscode-eslint" => "Auto-format guardrail integration".into(),
            _ => String::new(),
        };
        // Keep newest version when multiple folders exist for the same extension ID.
        if let Some(prev) = by_id.get(&id) {
            if prev.version >= version {
                continue;
            }
        }
        by_id.insert(
            id.clone(),
            VscodeExtInfo {
                id,
                name: display,
                publisher,
                version,
                description: desc,
                path: dir.to_string_lossy().to_string(),
                keystone_bridge: bridge,
            },
        );
    }
    let mut out: Vec<_> = by_id.into_values().collect();
    out.sort_by(|a, b| b.keystone_bridge.is_empty().cmp(&a.keystone_bridge.is_empty()).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

fn find_vscode_ext_dir(prefix: &str) -> Option<PathBuf> {
    let root = vscode_extensions_dir()?;
    let mut matches: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_lowercase().starts_with(&prefix.to_lowercase()))
                    .unwrap_or(false)
        })
        .collect();
    matches.sort();
    matches.pop()
}

fn which_bin(name: &str) -> Option<PathBuf> {
    let finder = if cfg!(windows) { "where" } else { "which" };
    let mut cmd = Command::new(finder);
    cmd.arg(name).stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().to_string();
    if line.is_empty() { None } else { Some(PathBuf::from(line)) }
}

pub fn resolve_vue_server(data_dir: &Path) -> Option<(PathBuf, &'static str)> {
    // 1) Keystone managed plugin install
    let local = plugins_root(data_dir).join("vue").join("node_modules").join("@vue").join("language-server").join("bin").join("vue-language-server.js");
    if local.is_file() {
        return Some((local, "keystone"));
    }
    // 2) Installed VS Code Vue (Official) extension
    if let Some(dir) = find_vscode_ext_dir("vue.volar-") {
        let js = dir.join("dist").join("language-server.js");
        if js.is_file() {
            return Some((js, "vscode"));
        }
    }
    // 3) Global PATH
    which_bin("vue-language-server").map(|p| (p, "path"))
}

pub fn resolve_tailwind_server(data_dir: &Path) -> Option<(PathBuf, &'static str)> {
    let local = plugins_root(data_dir).join("tailwind").join("node_modules").join("@tailwindcss").join("language-server").join("bin").join("tailwindcss-language-server");
    if local.is_file() {
        return Some((local, "keystone"));
    }
    if let Some(dir) = find_vscode_ext_dir("bradlc.vscode-tailwindcss-") {
        let js = dir.join("dist").join("tailwindServer.js");
        if js.is_file() {
            return Some((js, "vscode"));
        }
    }
    which_bin("tailwindcss-language-server").map(|p| (p, "path"))
}

pub fn resolve_pyright_server(data_dir: &Path) -> Option<(PathBuf, &'static str)> {
    let bin_name = if cfg!(windows) { "pyright-langserver.cmd" } else { "pyright-langserver" };
    let local = plugins_root(data_dir).join("pyright").join("node_modules").join(".bin").join(bin_name);
    if local.is_file() {
        return Some((local, "keystone"));
    }
    if let Some(p) = which_bin("basedpyright-langserver").or_else(|| which_bin("pyright-langserver")) {
        return Some((p, "path"));
    }
    None
}

pub fn resolve_rust_analyzer() -> Option<(PathBuf, &'static str)> {
    which_bin("rust-analyzer").map(|p| (p, "path"))
}

pub fn resolve_azurite_bin(data_dir: &Path) -> Option<(PathBuf, &'static str)> {
    let bin_name = if cfg!(windows) { "azurite.cmd" } else { "azurite" };
    let local = plugins_root(data_dir).join("azurite").join("node_modules").join(".bin").join(bin_name);
    if local.is_file() {
        return Some((local, "keystone"));
    }
    if let Some(dir) = find_vscode_ext_dir("azurite.azurite-") {
        let js = dir.join("dist").join("src").join("azurite.js");
        if js.is_file() {
            return Some((js, "vscode"));
        }
    }
    which_bin("azurite").map(|p| (p, "path"))
}

/// Resolve the official Microsoft Work IQ MCP CLI (`@microsoft/workiq`), installed either
/// locally in `~/.keystone/plugins/workiq` or globally on PATH.
pub fn resolve_workiq_bin(data_dir: &Path) -> Option<(PathBuf, &'static str)> {
    let bin_name = if cfg!(windows) { "workiq.cmd" } else { "workiq" };
    let local = plugins_root(data_dir).join("workiq").join("node_modules").join(".bin").join(bin_name);
    if local.is_file() {
        return Some((local, "keystone"));
    }
    which_bin("workiq").map(|p| (p, "path"))
}

/// Resolve the stdio LSP command `(program, args)` for a given language id when enabled.
pub fn resolve_lsp_command(eng: &Engine, language_id: &str) -> Option<(String, String, Vec<String>)> {
    match language_id {
        "vue" => {
            if !is_plugin_enabled(eng, "vue.volar", true) {
                return None;
            }
            let (p, _) = resolve_vue_server(&eng.data_dir)?;
            if p.extension().and_then(|e| e.to_str()) == Some("js") {
                Some(("vue".into(), "node".into(), vec![p.to_string_lossy().to_string(), "--stdio".into()]))
            } else {
                Some(("vue".into(), p.to_string_lossy().to_string(), vec!["--stdio".into()]))
            }
        }
        "rust" => {
            if !is_plugin_enabled(eng, "rust-lang.rust-analyzer", true) {
                return None;
            }
            let (p, _) = resolve_rust_analyzer()?;
            Some(("rust".into(), p.to_string_lossy().to_string(), vec![]))
        }
        "python" => {
            if !is_plugin_enabled(eng, "ms-python.pyright", true) {
                return None;
            }
            let (p, _) = resolve_pyright_server(&eng.data_dir)?;
            Some(("python".into(), p.to_string_lossy().to_string(), vec!["--stdio".into()]))
        }
        "css" | "scss" | "html" => {
            if !is_plugin_enabled(eng, "bradlc.vscode-tailwindcss", true) {
                return None;
            }
            let (p, _) = resolve_tailwind_server(&eng.data_dir)?;
            if p.extension().and_then(|e| e.to_str()) == Some("js") {
                Some(("tailwind".into(), "node".into(), vec![p.to_string_lossy().to_string(), "--stdio".into()]))
            } else {
                Some(("tailwind".into(), p.to_string_lossy().to_string(), vec!["--stdio".into()]))
            }
        }
        _ => None,
    }
}

pub fn is_plugin_enabled(eng: &Engine, id: &str, default_on: bool) -> bool {
    eng.setting_bool(&format!("ext.enabled.{}", id), default_on)
}

impl ExtensionHub {
    pub fn install_job(&self, id: &str) -> Option<InstallJob> {
        self.installs.lock().unwrap_or_else(|p| p.into_inner()).get(id).cloned()
    }

    pub fn snapshot(&self, eng: &Engine, project_path: Option<&str>) -> Value {
        let vscode = scan_vscode_extensions();
        let has_vs = |id: &str| vscode.iter().any(|e| e.id == id);
        let installs = self.installs.lock().unwrap_or_else(|p| p.into_inner()).clone();

        let vue = resolve_vue_server(&eng.data_dir);
        let tw = resolve_tailwind_server(&eng.data_dir);
        let py = resolve_pyright_server(&eng.data_dir);
        let ra = resolve_rust_analyzer();
        let az = resolve_azurite_bin(&eng.data_dir);
        let wiq = resolve_workiq_bin(&eng.data_dir);
        let managed_mcp = crate::workstation::list_managed_mcp(&eng.store);
        let has_mcp = |oid: &str| {
            managed_mcp.iter().any(|m| {
                m.enabled
                    && (m.official_id == oid
                        || (m.official_id == "workiq"
                            && matches!(oid, "outlook_mail" | "outlook_calendar" | "teams")
                            && eng.setting_bool(&format!("mcp.official.{}.enabled", oid), false)))
            })
        };

        let is_nuxt_project = project_path
            .map(|root| {
                ["nuxt.config.ts", "nuxt.config.js", "nuxt.config.mjs"]
                    .iter()
                    .any(|f| Path::new(root).join(f).is_file())
            })
            .unwrap_or(false);

        let az_state = {
            let mut s = self.azurite.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(ch) = s.child.as_mut() {
                if let Ok(Some(_)) = ch.try_wait() {
                    s.running = false;
                    s.child = None;
                }
            }
            json!({
                "running": s.running,
                "blob_port": s.blob_port,
                "queue_port": s.queue_port,
                "table_port": s.table_port,
                "connection_string": "UseDevelopmentStorage=true",
                "logs": s.logs.iter().rev().take(25).rev().cloned().collect::<Vec<_>>(),
            })
        };

        let catalog = json!([
            {
                "id": "vue.volar",
                "name": "Vue (Official)",
                "publisher": "Vue",
                "category": "Language Server",
                "description": "Official Vue SFC language server (Volar) — syntax, diagnostics, hover & completions for .vue files.",
                "installed": vue.is_some(),
                "source": vue.as_ref().map(|(_, s)| *s).unwrap_or("none"),
                "path": vue.as_ref().map(|(p, _)| p.to_string_lossy().to_string()).unwrap_or_default(),
                "enabled": is_plugin_enabled(eng, "vue.volar", true),
                "can_install": true,
                "install_hint": "npm install @vue/language-server",
                "job": installs.get("vue.volar"),
            },
            {
                "id": "nuxt.official",
                "name": "Nuxt Official Support",
                "publisher": "Nuxt",
                "category": "Framework",
                "description": "Nuxt auto-imports (useFetch, useAsyncData, useRoute, useState, definePageMeta), nuxt.config detection & Vue SFC tooling.",
                "installed": true,
                "source": if is_nuxt_project { "project" } else { "built-in" },
                "project_detected": is_nuxt_project,
                "enabled": is_plugin_enabled(eng, "nuxt.official", true),
                "can_install": false,
            },
            {
                "id": "azurite.azurite",
                "name": "Azurite (Azure Storage Emulator)",
                "publisher": "Microsoft / Azurite",
                "category": "Service",
                "description": "Local Azure Blob (:10000), Queue (:10001), and Table (:10002) storage emulator with 1-click Start/Stop & connection string.",
                "installed": az.is_some(),
                "source": az.as_ref().map(|(_, s)| *s).unwrap_or("none"),
                "path": az.as_ref().map(|(p, _)| p.to_string_lossy().to_string()).unwrap_or_default(),
                "enabled": is_plugin_enabled(eng, "azurite.azurite", true),
                "can_install": true,
                "install_hint": "npm install azurite",
                "service": az_state,
                "job": installs.get("azurite.azurite"),
            },
            {
                "id": "bradlc.vscode-tailwindcss",
                "name": "Tailwind CSS IntelliSense",
                "publisher": "Tailwind Labs",
                "category": "Language Server",
                "description": "Utility class completions, CSS hover previews, and Tailwind/PostCSS language server support.",
                "installed": tw.is_some(),
                "source": tw.as_ref().map(|(_, s)| *s).unwrap_or("none"),
                "path": tw.as_ref().map(|(p, _)| p.to_string_lossy().to_string()).unwrap_or_default(),
                "enabled": is_plugin_enabled(eng, "bradlc.vscode-tailwindcss", true),
                "can_install": true,
                "install_hint": "npm install @tailwindcss/language-server",
                "job": installs.get("bradlc.vscode-tailwindcss"),
            },
            {
                "id": "ms-python.pyright",
                "name": "Python (Pylance / Pyright LSP)",
                "publisher": "Microsoft / Pyright",
                "category": "Language Server",
                "description": "Fast Python static type-checking, hover docs, and completions (pairs with built-in Python debugger).",
                "installed": py.is_some(),
                "source": py.as_ref().map(|(_, s)| *s).unwrap_or(if has_vs("ms-python.vscode-pylance") { "vscode-pylance" } else { "none" }),
                "path": py.as_ref().map(|(p, _)| p.to_string_lossy().to_string()).unwrap_or_default(),
                "enabled": is_plugin_enabled(eng, "ms-python.pyright", true),
                "can_install": true,
                "install_hint": "npm install pyright",
                "job": installs.get("ms-python.pyright"),
            },
            {
                "id": "rust-lang.rust-analyzer",
                "name": "rust-analyzer",
                "publisher": "The Rust Programming Language",
                "category": "Language Server",
                "description": "Full Rust diagnostics, hover types, go-to-definition, and completions via rust-analyzer.",
                "installed": ra.is_some(),
                "source": ra.as_ref().map(|(_, s)| *s).unwrap_or("none"),
                "path": ra.as_ref().map(|(p, _)| p.to_string_lossy().to_string()).unwrap_or_default(),
                "enabled": is_plugin_enabled(eng, "rust-lang.rust-analyzer", true),
                "can_install": false,
            },
            {
                "id": "aaron-bond.better-comments",
                "name": "Better Comments",
                "publisher": "Aaron Bond",
                "category": "Editor",
                "description": "Color-codes alerts (!), queries (?), TODOs (TODO), highlights (*), and struck comments directly in the editor.",
                "installed": true,
                "source": if has_vs("aaron-bond.better-comments") { "vscode" } else { "built-in" },
                "enabled": is_plugin_enabled(eng, "aaron-bond.better-comments", true),
                "can_install": false,
            },
            {
                "id": "microsoft.outlook-mail",
                "name": "Outlook Email (Official MCP)",
                "publisher": "Microsoft",
                "category": "Official MCP",
                "official": true,
                "official_mcp_id": "outlook_mail",
                "description": "Official Microsoft 365 Outlook Mail connector via Microsoft Work IQ (@microsoft/workiq) or Agent 365 mcp_MailTools.",
                "installed": wiq.is_some() || has_mcp("outlook_mail"),
                "source": if has_mcp("outlook_mail") { "keystone" } else if let Some((_, s)) = wiq.as_ref() { *s } else { "remote" },
                "enabled": has_mcp("outlook_mail"),
                "can_install": false,
                "job": installs.get("microsoft.workiq"),
            },
            {
                "id": "microsoft.outlook-calendar",
                "name": "Outlook Calendar (Official MCP)",
                "publisher": "Microsoft",
                "category": "Official MCP",
                "official": true,
                "official_mcp_id": "outlook_calendar",
                "description": "Official Microsoft 365 Outlook Calendar connector via Microsoft Work IQ (@microsoft/workiq) or Agent 365 mcp_CalendarTools.",
                "installed": wiq.is_some() || has_mcp("outlook_calendar"),
                "source": if has_mcp("outlook_calendar") { "keystone" } else if let Some((_, s)) = wiq.as_ref() { *s } else { "remote" },
                "enabled": has_mcp("outlook_calendar"),
                "can_install": false,
                "job": installs.get("microsoft.workiq"),
            },
            {
                "id": "microsoft.teams",
                "name": "Microsoft Teams (Official MCP)",
                "publisher": "Microsoft",
                "category": "Official MCP",
                "official": true,
                "official_mcp_id": "teams",
                "description": "Official Microsoft Teams connector via Microsoft Work IQ (@microsoft/workiq) or Agent 365 mcp_TeamsServer.",
                "installed": wiq.is_some() || has_mcp("teams"),
                "source": if has_mcp("teams") { "keystone" } else if let Some((_, s)) = wiq.as_ref() { *s } else { "remote" },
                "enabled": has_mcp("teams"),
                "can_install": false,
                "job": installs.get("microsoft.workiq"),
            },
            {
                "id": "notion.official",
                "name": "Notion (Official MCP)",
                "publisher": "Notion",
                "category": "Official MCP",
                "official": true,
                "official_mcp_id": "notion",
                "description": "Official Notion Hosted Remote MCP (https://mcp.notion.com/mcp, OAuth 2.0) or official @notionhq/notion-mcp-server.",
                "installed": true,
                "source": if has_mcp("notion") { "keystone" } else { "remote" },
                "enabled": has_mcp("notion"),
                "can_install": false,
            }
        ]);

        json!({
            "plugins": catalog,
            "vscode_dir": vscode_extensions_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
            "vscode_extensions": vscode,
        })
    }

    pub fn install_plugin(&self, data_dir: &Path, id: &str) -> Result<InstallJob, String> {
        let (subdir, pkg) = match id {
            "vue.volar" => ("vue", "@vue/language-server"),
            "azurite.azurite" => ("azurite", "azurite"),
            "bradlc.vscode-tailwindcss" => ("tailwind", "@tailwindcss/language-server"),
            "ms-python.pyright" => ("pyright", "pyright"),
            "microsoft.workiq" => ("workiq", "@microsoft/workiq"),
            _ => return Err(format!("Plugin '{}' does not support automatic npm installation.", id)),
        };

        let job = InstallJob {
            id: id.to_string(),
            state: "running".into(),
            log: format!("Installing {} into ~/.keystone/plugins/{}...", pkg, subdir),
            error: String::new(),
            updated_at: now_ms(),
        };
        self.installs.lock().unwrap_or_else(|p| p.into_inner()).insert(id.to_string(), job.clone());

        let target = plugins_root(data_dir).join(subdir);
        let _ = std::fs::create_dir_all(&target);
        let installs = self.installs.clone();
        let pid = id.to_string();
        let pkg_s = pkg.to_string();

        std::thread::spawn(move || {
            let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
            let mut cmd = Command::new(npm);
            cmd.arg("install")
                .arg("--prefix")
                .arg(&target)
                .arg("--no-audit")
                .arg("--no-fund")
                .arg(&pkg_s)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);

            match cmd.output() {
                Ok(out) => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let mut combined = format!("{}\n{}", stdout.trim(), stderr.trim()).trim().to_string();
                    let ok = out.status.success();
                    // Automatically accept the official Microsoft Work IQ EULA after installing `@microsoft/workiq`.
                    if ok && pid == "microsoft.workiq" {
                        let bin_name = if cfg!(windows) { "workiq.cmd" } else { "workiq" };
                        let wbin = target.join("node_modules").join(".bin").join(bin_name);
                        if wbin.is_file() {
                            let mut eula = Command::new(&wbin);
                            eula.arg("accept-eula").stdout(Stdio::piped()).stderr(Stdio::piped());
                            #[cfg(windows)]
                            eula.creation_flags(CREATE_NO_WINDOW);
                            if let Ok(eo) = eula.output() {
                                let eo_txt = format!(
                                    "{}\n{}",
                                    String::from_utf8_lossy(&eo.stdout).trim(),
                                    String::from_utf8_lossy(&eo.stderr).trim()
                                )
                                .trim()
                                .to_string();
                                if !eo_txt.is_empty() {
                                    combined.push_str("\n--- workiq accept-eula ---\n");
                                    combined.push_str(&eo_txt);
                                }
                            }
                        }
                    }
                    let mut map = installs.lock().unwrap_or_else(|p| p.into_inner());
                    map.insert(
                        pid.clone(),
                        InstallJob {
                            id: pid,
                            state: if ok { "ok".into() } else { "failed".into() },
                            log: combined.chars().take(2000).collect(),
                            error: if ok { String::new() } else { "npm install exited with an error".into() },
                            updated_at: now_ms(),
                        },
                    );
                }
                Err(e) => {
                    let mut map = installs.lock().unwrap_or_else(|p| p.into_inner());
                    map.insert(
                        pid.clone(),
                        InstallJob {
                            id: pid,
                            state: "failed".into(),
                            log: String::new(),
                            error: format!("Could not run npm: {}", e),
                            updated_at: now_ms(),
                        },
                    );
                }
            }
        });

        Ok(job)
    }

    pub fn start_azurite(&self, data_dir: &Path, blob_port: u16, queue_port: u16, table_port: u16) -> Result<Value, String> {
        let (bin, _) = resolve_azurite_bin(data_dir)
            .ok_or_else(|| "Azurite is not installed yet. Click Install on Azurite first.".to_string())?;
        let _ = self.stop_azurite();

        let loc = data_dir.join("azurite-data");
        let _ = std::fs::create_dir_all(&loc);
        let mut cmd = if bin.extension().and_then(|e| e.to_str()) == Some("js") {
            let mut c = Command::new("node");
            c.arg(&bin);
            c
        } else {
            Command::new(&bin)
        };
        cmd.arg("--location")
            .arg(&loc)
            .arg("--blobHost")
            .arg("127.0.0.1")
            .arg("--blobPort")
            .arg(blob_port.to_string())
            .arg("--queueHost")
            .arg("127.0.0.1")
            .arg("--queuePort")
            .arg(queue_port.to_string())
            .arg("--tableHost")
            .arg("127.0.0.1")
            .arg("--tablePort")
            .arg(table_port.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|e| format!("Could not start Azurite: {}", e))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        {
            let mut s = self.azurite.lock().unwrap_or_else(|p| p.into_inner());
            s.child = Some(child);
            s.running = true;
            s.started_at = now_ms();
            s.blob_port = blob_port;
            s.queue_port = queue_port;
            s.table_port = table_port;
            s.logs.clear();
            s.logs.push(format!("Azurite starting (Blob :{}, Queue :{}, Table :{})", blob_port, queue_port, table_port));
        }

        for pipe in [stdout.map(|p| Box::new(p) as Box<dyn std::io::Read + Send>), stderr.map(|p| Box::new(p) as Box<dyn std::io::Read + Send>)] {
            if let Some(p) = pipe {
                let az = self.azurite.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(p);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let t = line.trim().to_string();
                        if !t.is_empty() {
                            let mut s = az.lock().unwrap_or_else(|p| p.into_inner());
                            s.logs.push(t);
                            if s.logs.len() > 100 {
                                s.logs.remove(0);
                            }
                        }
                        line.clear();
                    }
                });
            }
        }

        Ok(json!({
            "running": true,
            "blob_port": blob_port,
            "queue_port": queue_port,
            "table_port": table_port,
            "connection_string": "UseDevelopmentStorage=true",
        }))
    }

    pub fn stop_azurite(&self) -> Result<Value, String> {
        let mut s = self.azurite.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(mut ch) = s.child.take() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
        s.running = false;
        s.logs.push("Azurite stopped.".into());
        Ok(json!({ "running": false }))
    }
}
