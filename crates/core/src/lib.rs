//! keystone-core — the shared engine behind every Keystone frontend.
//!
//! One process, local only:
//! - **Seat router** drives the agent CLIs already installed and signed in on this machine
//!   (Claude Code, Codex, Gemini CLI, Copilot CLI, Ollama) and normalises their event streams.
//! - **Token-diet tools**: Smart Tiering, context budget tracking, fresh handoffs, repo optimizer,
//!   command-output filter, sliced file reads.
//! - **Memory**: SQLite + FTS5, recalled into new threads within a token budget.
//! - **Spend audit**: offline analysis of `~/.claude` and `~/.codex` session logs.
//!
//! Frontends (desktop shell, browser, editor extensions) talk to it over loopback HTTP.

pub mod approvals;
pub mod audit;
pub mod browser;
pub mod chrome;
pub mod computer;
pub mod debug;
pub mod design_system;
pub mod dream;
pub mod extensions;
pub mod files;
pub mod filter;
pub mod git;
pub mod guardrails;
pub mod lighthouse;
pub mod limits;
pub mod lsp;
pub mod mcp;
pub mod media;
pub mod memory;
pub mod openrouter;
pub mod optimizer;
pub mod outline;
pub mod power;
pub mod predict;
pub mod pricing;
pub mod runner;
pub mod seats;
pub mod security;
pub mod server;
pub mod setup;
pub mod slash;
pub mod store;
pub mod term;
pub mod tiering;
pub mod updater;
pub mod util;
pub mod vcs_ai;
pub mod voice;
pub mod web;
pub mod workstation;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Engine {
    pub store: store::Store,
    pub hub: runner::Hub,
    pub audit: audit::AuditState,
    pub data_dir: PathBuf,
    /// Installs and removals of seat CLIs started from the Seats screen.
    pub setup: setup::Jobs,
    /// Terminals shown inside the app while a CLI signs in or downloads something.
    pub terms: term::Sessions,
    /// Background 1-click installer for the offline Local Neural Voice Pack (Piper + Whisper).
    pub voice_install: voice::InstallState,
    /// Live in-app browser state and command bus shared between agents and the UI.
    pub browser: browser::BrowserHub,
    /// Interactive multi-runtime debugger (Node/TS V8 Inspector & Python bdb bridge).
    pub debug: debug::DebugHub,
    /// VS Code extension discovery, plugin catalog, and background services (Azurite, etc.).
    pub extensions: extensions::ExtensionHub,
    /// Pooled local stdio LSP servers (Vue Official, Tailwind, Pyright, rust-analyzer).
    pub lsp: lsp::LspHub,
    /// System power / wake-lock guard for background tasks.
    pub power: power::PowerGuard,
    /// Native full-desktop computer use hub.
    pub computer: computer::ComputerHub,
    /// Auto/live updater (GitHub Releases + `latest.json` manifest).
    pub updater: updater::UpdateHub,
    /// Background memory reflection / consolidation ("Dreaming") hub.
    pub dream: dream::DreamHub,
    /// Interactive tool/command approvals & local permission rules.
    pub approvals: approvals::ApprovalHub,
    /// Secure web search & fetch hub (rate limits + audit log).
    pub web: web::WebHub,
    /// Ultra-cheap, LRU-cached Codex-style next-prompt prediction hub.
    pub predict: predict::PredictHub,
    /// Per-launch split bearer tokens (admin UI token vs narrowly scoped agent capability token).
    pub auth: security::ApiAuthTokens,
    /// Active loopback HTTP URL (e.g. `http://127.0.0.1:4318`) once `server::start` binds.
    api_url: Mutex<String>,
    seats_cache: Mutex<Option<(Instant, Vec<seats::Seat>)>>,
}

impl Engine {
    pub fn open() -> Result<Arc<Engine>, String> {
        Self::open_at(util::data_dir())
    }

    pub fn open_at(data_dir: PathBuf) -> Result<Arc<Engine>, String> {
        let _ = std::fs::create_dir_all(&data_dir);
        let store = store::Store::open(&data_dir.join("keystone.db"))?;
        security::restrict_file_permissions(&data_dir.join("keystone.db"));
        security::migrate_plaintext_secrets(&store);
        security::migrate_existing_projects_trust(&store);
        let _ = store.audit_and_rescope_global_memories();
        let auth = security::ApiAuthTokens::generate();
        Ok(Arc::new(Engine {
            store,
            hub: runner::Hub::default(),
            audit: audit::AuditState::default(),
            data_dir,
            setup: setup::Jobs::default(),
            terms: term::Sessions::default(),
            voice_install: voice::InstallState::default(),
            browser: browser::BrowserHub::default(),
            debug: debug::DebugHub::default(),
            extensions: extensions::ExtensionHub::default(),
            lsp: lsp::LspHub::default(),
            power: power::PowerGuard::new(),
            computer: computer::ComputerHub::default(),
            updater: updater::UpdateHub::default(),
            dream: dream::DreamHub::default(),
            approvals: approvals::ApprovalHub::default(),
            web: web::WebHub::default(),
            predict: predict::PredictHub::default(),
            auth,
            api_url: Mutex::new(String::new()),
            seats_cache: Mutex::new(None),
        }))
    }

    pub fn set_api_url(&self, url: &str) {
        *self.api_url.lock().unwrap_or_else(|p| p.into_inner()) = url.to_string();
    }

    pub fn api_url(&self) -> String {
        let cur = self.api_url.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if cur.is_empty() {
            browser::discover_api_url(&self.data_dir)
        } else {
            cur
        }
    }

    /// Detected seats, cached for a minute (probing runs `--version` on each CLI).
    pub fn seats(&self, refresh: bool) -> Vec<seats::Seat> {
        {
            let g = self.seats_cache.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((at, list)) = g.as_ref() {
                if !refresh && at.elapsed() < Duration::from_secs(60) {
                    return list.clone();
                }
            }
        }
        let list = seats::detect_all(&self.store);
        *self.seats_cache.lock().unwrap_or_else(|p| p.into_inner()) = Some((Instant::now(), list.clone()));
        list
    }

    /// Ask one CLI again whether it is signed in, and refresh its live models when auth becomes ready.
    pub fn recheck_auth(&self, id: &str) -> Option<seats::Seat> {
        let seat = self.seat(id)?;
        if !seat.installed || seat.kind != "agent" {
            return self.seats(true).into_iter().find(|s| s.id == id);
        }
        let prev_ok = seat.auth.state == "ok";
        let auth = seats::check_auth(id, std::path::Path::new(&seat.path));
        if auth.state == "ok" && (!prev_ok || seat.models.len() <= 1) {
            return self.seats(true).into_iter().find(|s| s.id == id);
        }
        let mut g = self.seats_cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, list)) = g.as_mut() {
            if let Some(s) = list.iter_mut().find(|s| s.id == id) {
                s.auth = auth;
                return Some(s.clone());
            }
        }
        None
    }

    pub fn seat(&self, id: &str) -> Option<seats::Seat> {
        self.seats(false).into_iter().find(|s| s.id == id)
    }

    pub fn setting_bool(&self, key: &str, default: bool) -> bool {
        match self.store.get_setting(key).as_deref() {
            Some("true") | Some("1") => true,
            Some("false") | Some("0") => false,
            _ => default,
        }
    }

    pub fn setting_i64(&self, key: &str, default: i64) -> i64 {
        self.store.get_setting(key).and_then(|v| v.trim().parse().ok()).unwrap_or(default)
    }
}
