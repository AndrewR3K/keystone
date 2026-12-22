//! Auto / live updates for Keystone (GitHub Releases + `latest.json` manifest).
//!
//! Designed to hook cleanly into GitHub Actions release builds:
//! - Checks either a configured `manifest_url`, `https://github.com/{repo}/releases/latest/download/latest.json`,
//!   or the GitHub Releases API (including prereleases on the `beta` channel and private repos via optional PAT).
//! - Streams downloads with live progress into `<data_dir>/updates/<version>/`.
//! - Verifies SHA-256 digests and optional Ed25519 signatures (`ring`) before staging or applying.
//! - Applies updates atomically with `.bak` rollback safety and auto-relaunch on Windows, macOS, and Linux.

use ring::signature::{UnparsedPublicKey, ED25519};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::files::decode_base64;
use crate::store::Store;
use crate::util::now_ms;
use crate::Engine;

const COMPILE_TIME_REPO: Option<&str> = option_env!("KEYSTONE_UPDATE_REPO");
const COMPILE_TIME_MANIFEST_URL: Option<&str> = option_env!("KEYSTONE_UPDATE_MANIFEST_URL");
const COMPILE_TIME_PUBKEY: Option<&str> = option_env!("KEYSTONE_UPDATE_PUBKEY");

const MAX_UPDATE_BYTES: u64 = 512 * 1024 * 1024;
const CHECK_INTERVAL_SECS: u64 = 4 * 60 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    /// GitHub repository slug (`owner/repo`).
    pub repo: String,
    /// Optional direct URL to a `latest.json` manifest (overrides GitHub repo URL).
    pub manifest_url: String,
    /// `"stable"` or `"beta"`.
    pub channel: String,
    /// Automatically check on startup and every 4 hours.
    pub auto_check: bool,
    /// Automatically download verified updates in the background when found.
    pub auto_download: bool,
    /// Optional Ed25519 public key (base64 or hex) for signature verification.
    pub public_key: String,
    /// True when a private GitHub token is configured (token itself is never exposed).
    pub has_github_token: bool,
    /// True when either `repo` or `manifest_url` is configured.
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub version: String,
    pub channel: String,
    pub pub_date: String,
    pub notes: String,
    pub html_url: String,
    pub asset_url: String,
    pub asset_name: String,
    pub asset_kind: String, // "portable" | "nsis" | "dmg" | "deb" | "appimage"
    pub sha256: String,
    pub signature: String,
    pub size: u64,
    pub cli_url: String,
    pub cli_sha256: String,
    pub cli_signature: String,
    pub is_api_asset: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateSnapshot {
    /// `idle` | `checking` | `up_to_date` | `available` | `downloading` | `ready` | `applying` | `error`
    pub state: String,
    pub current_version: String,
    pub platform: String,
    pub target_kind: String, // "desktop" | "cli"
    pub config: UpdateConfig,
    pub latest: Option<ReleaseInfo>,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: u8,
    pub staged_path: String,
    pub staged_cli_path: String,
    pub checked_at: i64,
    pub error: String,
    pub verified_sha256: bool,
    pub verified_signature: bool,
}

#[derive(Default)]
struct InnerState {
    state: String,
    latest: Option<ReleaseInfo>,
    downloaded_bytes: u64,
    total_bytes: u64,
    percent: u8,
    staged_path: String,
    staged_cli_path: String,
    checked_at: i64,
    error: String,
    verified_sha256: bool,
    verified_signature: bool,
}

pub struct UpdateHub {
    inner: Mutex<InnerState>,
    busy_check: AtomicBool,
    busy_download: AtomicBool,
}

impl Default for UpdateHub {
    fn default() -> Self {
        Self {
            inner: Mutex::new(InnerState {
                state: "idle".into(),
                ..InnerState::default()
            }),
            busy_check: AtomicBool::new(false),
            busy_download: AtomicBool::new(false),
        }
    }
}

pub fn platform_key() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x86_64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "darwin-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "darwin-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
    )))]
    {
        "unknown"
    }
}

fn is_desktop_binary() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()))
        .map(|s| s.contains("desktop"))
        .unwrap_or(false)
}

pub fn normalize_repo(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for prefix in [
        "https://github.com/",
        "http://github.com/",
        "github.com/",
        "git@github.com:",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
        }
    }
    if let Some(stripped) = s.strip_suffix(".git") {
        s = stripped.to_string();
    }
    let s = s.trim_matches('/').to_string();
    let parts: Vec<&str> = s.split('/').filter(|p| !p.trim().is_empty()).collect();
    if parts.len() >= 2 {
        format!("{}/{}", parts[0].trim(), parts[1].trim())
    } else {
        String::new()
    }
}

pub fn default_channel_for_version(version: &str) -> &'static str {
    if parse_semver(version).map(|sv| !sv.pre.is_empty()).unwrap_or(false) {
        "beta"
    } else {
        "stable"
    }
}

pub fn normalize_channel(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "beta" | "prerelease" | "pre" | "canary" | "nightly" => "beta",
        _ => "stable",
    }
}

fn read_github_token(store: &Store) -> String {
    store
        .get_setting("update.github_token")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("KEYSTONE_UPDATE_GITHUB_TOKEN").ok())
        .unwrap_or_default()
        .trim()
        .to_string()
}

pub fn read_config(store: &Store) -> UpdateConfig {
    let repo_raw = store
        .get_setting("update.repo")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("KEYSTONE_UPDATE_REPO").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| COMPILE_TIME_REPO.map(String::from).filter(|s| !s.trim().is_empty()))
        .unwrap_or_default();
    let repo = normalize_repo(&repo_raw);

    let manifest_url = store
        .get_setting("update.manifest_url")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("KEYSTONE_UPDATE_MANIFEST_URL").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| COMPILE_TIME_MANIFEST_URL.map(String::from).filter(|s| !s.trim().is_empty()))
        .unwrap_or_default()
        .trim()
        .to_string();

    let channel = match store.get_setting("update.channel") {
        Some(ref raw) if !raw.trim().is_empty() => normalize_channel(raw).to_string(),
        _ => default_channel_for_version(crate::VERSION).to_string(),
    };

    let auto_check = match store.get_setting("update.auto_check").as_deref() {
        Some("false") | Some("0") => false,
        _ => true,
    };
    let auto_download = matches!(
        store.get_setting("update.auto_download").as_deref(),
        Some("true") | Some("1")
    );

    // Compile-time signing key ALWAYS takes strict precedence over mutable SQLite/env overrides
    // so an attacker with SQLite write access cannot swap or strip the release verification key.
    let public_key = COMPILE_TIME_PUBKEY
        .map(String::from)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("KEYSTONE_UPDATE_PUBKEY").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| store.get_setting("update.public_key").filter(|s| !s.trim().is_empty()))
        .unwrap_or_default()
        .trim()
        .to_string();

    let has_github_token = !read_github_token(store).is_empty();
    let configured = !repo.is_empty() || !manifest_url.is_empty();

    UpdateConfig {
        repo,
        manifest_url,
        channel,
        auto_check,
        auto_download,
        public_key,
        has_github_token,
        configured,
    }
}

pub fn save_config(eng: &Engine, body: &Value) -> Result<UpdateSnapshot, String> {
    if let Some(v) = body.get("repo").and_then(|x| x.as_str()) {
        let trimmed = v.trim();
        let norm = if trimmed.is_empty() {
            String::new()
        } else {
            let n = normalize_repo(trimmed);
            if n.is_empty() {
                return Err("GitHub repository must be in 'owner/repo' format (or a GitHub URL).".into());
            }
            n
        };
        eng.store.set_setting("update.repo", &norm)?;
    }
    if let Some(v) = body.get("manifest_url").and_then(|x| x.as_str()) {
        let trimmed = v.trim();
        if !trimmed.is_empty() && !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
            return Err("Manifest URL must start with https:// or http://".into());
        }
        eng.store.set_setting("update.manifest_url", trimmed)?;
    }
    if let Some(v) = body.get("channel").and_then(|x| x.as_str()) {
        eng.store.set_setting("update.channel", normalize_channel(v))?;
    }
    if let Some(v) = body.get("auto_check").and_then(|x| x.as_bool()) {
        eng.store.set_setting("update.auto_check", if v { "true" } else { "false" })?;
    }
    if let Some(v) = body.get("auto_download").and_then(|x| x.as_bool()) {
        eng.store.set_setting("update.auto_download", if v { "true" } else { "false" })?;
    }
    if let Some(v) = body.get("public_key").and_then(|x| x.as_str()) {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            decode_ed25519_pubkey(trimmed)?;
        }
        eng.store.set_setting("update.public_key", trimmed)?;
    }
    if let Some(v) = body.get("github_token").and_then(|x| x.as_str()) {
        eng.store.set_setting("update.github_token", v.trim())?;
    }
    if body.get("clear_github_token").and_then(|x| x.as_bool()).unwrap_or(false) {
        eng.store.set_setting("update.github_token", "")?;
    }
    Ok(eng.updater.snapshot(eng))
}

impl UpdateHub {
    pub fn snapshot(&self, eng: &Engine) -> UpdateSnapshot {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        UpdateSnapshot {
            state: if g.state.is_empty() { "idle".into() } else { g.state.clone() },
            current_version: crate::VERSION.to_string(),
            platform: platform_key().to_string(),
            target_kind: if is_desktop_binary() { "desktop" } else { "cli" }.into(),
            config: read_config(&eng.store),
            latest: g.latest.clone(),
            downloaded_bytes: g.downloaded_bytes,
            total_bytes: g.total_bytes,
            percent: g.percent,
            staged_path: g.staged_path.clone(),
            staged_cli_path: g.staged_cli_path.clone(),
            checked_at: g.checked_at,
            error: g.error.clone(),
            verified_sha256: g.verified_sha256,
            verified_signature: g.verified_signature,
        }
    }

    fn update_inner(&self, f: impl FnOnce(&mut InnerState)) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut g);
    }
}

pub fn parse_semver(raw: &str) -> Option<Version> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    Version::parse(clean).ok()
}

pub fn is_newer_version(candidate: &str, current: &str, channel: &str) -> bool {
    let (Some(cand), Some(cur)) = (parse_semver(candidate), parse_semver(current)) else {
        return false;
    };
    if channel == "stable" && !cand.pre.is_empty() {
        return false;
    }
    cand > cur
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(raw: &str) -> Option<Vec<u8>> {
    let clean: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if clean.len() % 2 != 0 || clean.is_empty() {
        return None;
    }
    let bytes = clean.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for i in (0..bytes.len()).step_by(2) {
        let s = std::str::from_utf8(&bytes[i..i + 2]).ok()?;
        let val = u8::from_str_radix(s, 16).ok()?;
        out.push(val);
    }
    Some(out)
}

pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    hex_encode(&digest)
}

pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<(), String> {
    let exp = expected_hex.trim().to_ascii_lowercase();
    if exp.is_empty() {
        return Ok(());
    }
    let got = compute_sha256_hex(bytes);
    if got != exp {
        return Err(format!("SHA-256 mismatch (expected {}, got {})", exp, got));
    }
    Ok(())
}

/// Decodes an Ed25519 public key from 32-byte raw base64/hex or 44-byte SubjectPublicKeyInfo DER (base64/PEM).
pub fn decode_ed25519_pubkey(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty public key".into());
    }
    // Strip PEM headers if someone pasted an Ed25519 PEM public key.
    let body: String = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("");

    // Try 64-char hex first.
    if body.len() == 64 && body.chars().all(|c| c.is_ascii_hexdigit()) {
        if let Some(b) = hex_decode(&body) {
            if b.len() == 32 {
                return Ok(b);
            }
        }
    }
    // Try base64.
    let decoded = decode_base64(&body).map_err(|_| "Ed25519 public key must be valid base64 or 64-char hex".to_string())?;
    if decoded.len() == 32 {
        return Ok(decoded);
    }
    // Standard X.509 SPKI DER for Ed25519 is 44 bytes: 12-byte ASN.1 prefix + 32-byte raw public key.
    const ED25519_SPKI_PREFIX: &[u8] = &[0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
    if decoded.len() == 44 && decoded.starts_with(ED25519_SPKI_PREFIX) {
        return Ok(decoded[12..].to_vec());
    }
    Err(format!(
        "Ed25519 public key must decode to 32 raw bytes or a 44-byte SPKI key (got {} bytes)",
        decoded.len()
    ))
}

pub fn decode_ed25519_signature(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Update signature is missing".into());
    }
    if trimmed.len() == 128 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        if let Some(b) = hex_decode(trimmed) {
            if b.len() == 64 {
                return Ok(b);
            }
        }
    }
    let decoded = decode_base64(trimmed).map_err(|_| "Update signature is not valid base64 or hex".to_string())?;
    if decoded.len() != 64 {
        return Err(format!("Ed25519 signature must be 64 bytes (got {})", decoded.len()));
    }
    Ok(decoded)
}

pub fn verify_ed25519(bytes: &[u8], signature: &str, public_key: &str) -> Result<(), String> {
    let pk = decode_ed25519_pubkey(public_key)?;
    let sig = decode_ed25519_signature(signature)?;
    let verifier = UnparsedPublicKey::new(&ED25519, &pk);
    verifier
        .verify(bytes, &sig)
        .map_err(|_| "Ed25519 signature verification failed — update aborted".to_string())
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").trim().to_string()
}

fn filename_from_url(url: &str) -> String {
    url.split('?')
        .next()
        .unwrap_or(url)
        .rsplit('/')
        .next()
        .unwrap_or("keystone-update")
        .to_string()
}

/// Parse a `latest.json` manifest (Keystone format or Tauri v2 updater format).
pub fn parse_manifest_json(
    raw: &str,
    platform: &str,
    prefer_desktop: bool,
) -> Result<ReleaseInfo, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("Invalid update manifest JSON: {}", e))?;
    let version = str_field(&v, "version").trim_start_matches(['v', 'V']).to_string();
    if parse_semver(&version).is_none() {
        return Err(format!("Update manifest has invalid semver version '{}'", version));
    }
    let channel = {
        let c = str_field(&v, "channel");
        if !c.is_empty() {
            normalize_channel(&c).to_string()
        } else if parse_semver(&version).map(|sv| !sv.pre.is_empty()).unwrap_or(false) {
            "beta".into()
        } else {
            "stable".into()
        }
    };
    let pub_date = str_field(&v, "pub_date");
    let notes = str_field(&v, "notes");
    let html_url = str_field(&v, "html_url");

    let platforms = v
        .get("platforms")
        .and_then(|x| x.as_object())
        .ok_or_else(|| "Update manifest is missing 'platforms' map".to_string())?;

    let plat = platforms
        .get(platform)
        .or_else(|| {
            // Accept Tauri-style platform aliases (e.g. "windows-x86_64-nsis" or "windows-x86_64-portable").
            platforms
                .iter()
                .find(|(k, _)| k.starts_with(platform))
                .map(|(_, val)| val)
        })
        .ok_or_else(|| format!("No release artifact found in manifest for platform '{}'", platform))?;

    let desktop_url = str_field(plat, "url");
    let desktop_sha = str_field(plat, "sha256");
    let desktop_sig = str_field(plat, "signature");
    let cli_url = str_field(plat, "cli_url");
    let cli_sha = str_field(plat, "cli_sha256");
    let cli_sig = str_field(plat, "cli_signature");

    let (asset_url, sha256, signature) = if prefer_desktop || cli_url.is_empty() {
        (desktop_url, desktop_sha, desktop_sig)
    } else {
        (cli_url.clone(), cli_sha.clone(), cli_sig.clone())
    };
    if asset_url.is_empty() {
        return Err(format!("Manifest entry for '{}' is missing a download URL", platform));
    }
    let asset_name = {
        let explicit = str_field(plat, "name");
        if !explicit.is_empty() && prefer_desktop {
            explicit
        } else {
            filename_from_url(&asset_url)
        }
    };
    let asset_kind = {
        let k = str_field(plat, "kind");
        if !k.is_empty() {
            k
        } else if asset_name.to_ascii_lowercase().contains("setup") || asset_name.to_ascii_lowercase().ends_with(".msi") {
            "nsis".into()
        } else if asset_name.to_ascii_lowercase().ends_with(".dmg") {
            "dmg".into()
        } else if asset_name.to_ascii_lowercase().ends_with(".deb") {
            "deb".into()
        } else if asset_name.to_ascii_lowercase().ends_with(".appimage") {
            "appimage".into()
        } else {
            "portable".into()
        }
    };
    let size = plat.get("size").and_then(|x| x.as_u64()).unwrap_or(0);

    Ok(ReleaseInfo {
        version,
        channel,
        pub_date,
        notes,
        html_url,
        asset_url,
        asset_name,
        asset_kind,
        sha256,
        signature,
        size,
        cli_url: if prefer_desktop { cli_url } else { String::new() },
        cli_sha256: if prefer_desktop { cli_sha } else { String::new() },
        cli_signature: if prefer_desktop { cli_sig } else { String::new() },
        is_api_asset: false,
    })
}

fn parse_sha256sums(text: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        if let (Some(hash), Some(file)) = (parts.next(), parts.next()) {
            let clean_file = file.trim_start_matches('*').trim();
            if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) && !clean_file.is_empty() {
                out.push((clean_file.to_string(), hash.to_ascii_lowercase()));
            }
        }
    }
    out
}

fn asset_matches_platform(name_lc: &str, platform: &str) -> bool {
    match platform {
        "windows-x86_64" => {
            (name_lc.contains("windows") || name_lc.contains("win64") || name_lc.ends_with(".exe") || name_lc.ends_with(".msi"))
                && !name_lc.contains("arm64")
                && !name_lc.contains("aarch64")
        }
        "windows-aarch64" => (name_lc.contains("windows") || name_lc.ends_with(".exe")) && (name_lc.contains("arm64") || name_lc.contains("aarch64")),
        "darwin-aarch64" => {
            (name_lc.contains("darwin") || name_lc.contains("macos"))
                && (name_lc.contains("arm64")
                    || name_lc.contains("aarch64")
                    || name_lc.contains("universal")
                    || (name_lc.ends_with(".dmg") && !name_lc.contains("x86_64") && !name_lc.contains("x64") && !name_lc.contains("intel")))
        }
        "darwin-x86_64" => {
            (name_lc.contains("darwin") || name_lc.contains("macos"))
                && (name_lc.contains("x86_64")
                    || name_lc.contains("x64")
                    || name_lc.contains("amd64")
                    || name_lc.contains("intel")
                    || name_lc.contains("universal")
                    || (name_lc.ends_with(".dmg") && !name_lc.contains("arm64") && !name_lc.contains("aarch64")))
        }
        "linux-x86_64" => name_lc.contains("linux") && (name_lc.contains("x86_64") || name_lc.contains("x64") || name_lc.contains("amd64")),
        "linux-aarch64" => name_lc.contains("linux") && (name_lc.contains("arm64") || name_lc.contains("aarch64")),
        _ => false,
    }
}

/// Pick the best GitHub Release from a `/releases` array or `/releases/latest` object.
pub fn select_github_release<'a>(releases: &'a [Value], channel: &str) -> Option<&'a Value> {
    let mut best: Option<(Version, &'a Value)> = None;
    for r in releases {
        if r.get("draft").and_then(|x| x.as_bool()).unwrap_or(false) {
            continue;
        }
        let is_pre = r.get("prerelease").and_then(|x| x.as_bool()).unwrap_or(false);
        let tag = str_field(r, "tag_name");
        let Some(ver) = parse_semver(&tag) else {
            continue;
        };
        if channel == "stable" && (is_pre || !ver.pre.is_empty()) {
            continue;
        }
        if best.as_ref().map(|(bv, _)| &ver > bv).unwrap_or(true) {
            best = Some((ver, r));
        }
    }
    best.map(|(_, r)| r)
}

/// Parse a GitHub Release JSON object into a `ReleaseInfo` by matching platform assets.
pub fn parse_github_release(
    release: &Value,
    platform: &str,
    prefer_desktop: bool,
    checksums: &[(String, String)],
    use_api_asset_url: bool,
) -> Result<ReleaseInfo, String> {
    let tag = str_field(release, "tag_name");
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if parse_semver(&version).is_none() {
        return Err(format!("GitHub release tag '{}' is not valid semver", tag));
    }
    let is_pre = release.get("prerelease").and_then(|x| x.as_bool()).unwrap_or(false)
        || parse_semver(&version).map(|v| !v.pre.is_empty()).unwrap_or(false);
    let assets = release
        .get("assets")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "GitHub release has no assets".to_string())?;

    let pick_url = |a: &Value| -> String {
        if use_api_asset_url {
            let api_u = str_field(a, "url");
            if !api_u.is_empty() {
                return api_u;
            }
        }
        str_field(a, "browser_download_url")
    };

    let mut desktop_portable: Option<&Value> = None;
    let mut desktop_installer: Option<&Value> = None;
    let mut cli_asset: Option<&Value> = None;

    for a in assets {
        let name = str_field(a, "name");
        let lc = name.to_ascii_lowercase();
        if lc.ends_with(".sig") || lc.ends_with(".json") || lc.ends_with(".txt") || lc.ends_with(".sha256") {
            continue;
        }
        if !asset_matches_platform(&lc, platform) {
            continue;
        }
        if lc.contains("desktop")
            || lc.contains("setup")
            || lc.ends_with(".msi")
            || lc.ends_with(".dmg")
            || lc.ends_with(".deb")
            || lc.ends_with(".appimage")
        {
            if lc.contains("setup")
                || lc.ends_with(".msi")
                || lc.ends_with(".dmg")
                || lc.ends_with(".deb")
                || lc.ends_with(".appimage")
            {
                desktop_installer = Some(a);
            } else {
                desktop_portable = Some(a);
            }
        } else if lc.starts_with("keystone") {
            cli_asset = Some(a);
        }
    }

    let chosen = if prefer_desktop {
        desktop_installer.or(desktop_portable).or(cli_asset)
    } else {
        cli_asset.or(desktop_installer).or(desktop_portable)
    }
    .ok_or_else(|| format!("No compatible release binary found for '{}' in {}", platform, tag))?;

    let asset_name = str_field(chosen, "name");
    let asset_url = pick_url(chosen);
    let size = chosen.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
    let name_lc = asset_name.to_ascii_lowercase();
    let asset_kind = if name_lc.contains("setup") || name_lc.ends_with(".msi") {
        "nsis".into()
    } else if name_lc.ends_with(".dmg") {
        "dmg".into()
    } else if name_lc.ends_with(".deb") {
        "deb".into()
    } else if name_lc.ends_with(".appimage") {
        "appimage".into()
    } else {
        "portable".into()
    };

    let lookup_sha = |fname: &str| -> String {
        checksums
            .iter()
            .find(|(f, _)| f.eq_ignore_ascii_case(fname))
            .map(|(_, h)| h.clone())
            .unwrap_or_default()
    };

    let (cli_url, cli_sha256) = if prefer_desktop {
        if let Some(ca) = cli_asset {
            let cname = str_field(ca, "name");
            (pick_url(ca), lookup_sha(&cname))
        } else {
            (String::new(), String::new())
        }
    } else {
        (String::new(), String::new())
    };

    Ok(ReleaseInfo {
        version,
        channel: if is_pre { "beta".into() } else { "stable".into() },
        pub_date: str_field(release, "published_at"),
        notes: str_field(release, "body"),
        html_url: str_field(release, "html_url"),
        asset_url,
        asset_name: asset_name.clone(),
        asset_kind,
        sha256: lookup_sha(&asset_name),
        signature: String::new(),
        size,
        cli_url,
        cli_sha256,
        cli_signature: String::new(),
        is_api_asset: use_api_asset_url,
    })
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(12))
        .timeout_read(Duration::from_secs(60))
        .build()
}

fn gh_cli_token() -> String {
    let Some(gh) = crate::util::find_tool("gh") else {
        return String::new();
    };
    crate::util::run_capture(&gh, &["auth", "token"], None, Duration::from_secs(5))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.contains('\n') && !s.contains('\r'))
        .unwrap_or_default()
}

fn is_auth_or_not_found_err(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("status code 404")
        || m.contains("status code 401")
        || m.contains("status code 403")
        || m.contains(" 404")
        || m.contains(" 401")
        || m.contains(" 403")
}

fn private_repo_hint(repo: &str, err: &str) -> String {
    if is_auth_or_not_found_err(err) {
        format!(
            "Couldn't access {} (private repo or missing permission). Sign in with GitHub CLI (`gh auth login`) on this computer, or add a read-only GitHub token in Settings → General → Updates → Advanced. ({})",
            repo, err
        )
    } else {
        err.to_string()
    }
}

fn is_github_https_url(url: &str) -> bool {
    let l = url.trim().to_ascii_lowercase();
    l.starts_with("https://github.com/") || l.starts_with("https://api.github.com/")
}

fn apply_github_headers(mut req: ureq::Request, url: &str, token: &str, accept: &str) -> ureq::Request {
    req = req
        .set("User-Agent", &format!("Keystone/{}", crate::VERSION))
        .set("Accept", accept);
    // Only ever transmit the GitHub token to official GitHub HTTPS origins!
    if !token.is_empty() && is_github_https_url(url) {
        req = req.set("Authorization", &format!("Bearer {}", token));
    }
    req
}

fn fetch_text(url: &str, token: &str, accept: &str) -> Result<String, String> {
    let req = apply_github_headers(http_agent().get(url), url, token, accept);
    let resp = req.call().map_err(|e| format!("Request to {} failed: {}", url, e))?;
    let mut buf = String::new();
    resp.into_reader()
        .take(2 * 1024 * 1024)
        .read_to_string(&mut buf)
        .map_err(|e| format!("Failed reading response from {}: {}", url, e))?;
    Ok(buf)
}

fn fetch_latest_release_info(cfg: &UpdateConfig, token: &str) -> Result<ReleaseInfo, String> {
    let platform = platform_key();
    let prefer_desktop = is_desktop_binary();

    // 1. Explicit manifest URL always takes precedence (supports custom CDN or local test server).
    if !cfg.manifest_url.is_empty() {
        let raw = fetch_text(&cfg.manifest_url, token, "application/json")?;
        return parse_manifest_json(&raw, platform, prefer_desktop);
    }

    if cfg.repo.is_empty() {
        return Err("No update repository configured. Set your GitHub repository (owner/repo) in Settings → General → Updates.".into());
    }

    // 2. For public stable repos without a token, fast-path direct `latest.json` download first.
    if cfg.channel == "stable" && token.is_empty() {
        let direct_url = format!("https://github.com/{}/releases/latest/download/latest.json", cfg.repo);
        if let Ok(raw) = fetch_text(&direct_url, "", "application/json") {
            if let Ok(mut info) = parse_manifest_json(&raw, platform, prefer_desktop) {
                if info.html_url.is_empty() {
                    info.html_url = format!("https://github.com/{}/releases/tag/v{}", cfg.repo, info.version);
                }
                return Ok(info);
            }
        }
    }

    // 3. GitHub Releases API (supports beta prereleases, private repos with token, and asset fallback).
    let list_url = format!("https://api.github.com/repos/{}/releases?per_page=30", cfg.repo);
    let raw_api = if cfg.channel == "beta" {
        fetch_text(&list_url, token, "application/vnd.github+json")?
    } else {
        let latest_url = format!("https://api.github.com/repos/{}/releases/latest", cfg.repo);
        match fetch_text(&latest_url, token, "application/vnd.github+json") {
            Ok(txt) => txt,
            Err(e) if e.contains("status code 404") => {
                // GitHub returns 404 on `/releases/latest` when all published releases are prereleases.
                // Re-check `/releases` so we report an honest message instead of falsely blaming repo privacy.
                fetch_text(&list_url, token, "application/vnd.github+json")?
            }
            Err(e) => return Err(e),
        }
    };
    let parsed: Value = serde_json::from_str(&raw_api).map_err(|e| format!("Invalid GitHub Releases JSON: {}", e))?;

    let releases: Vec<Value> = if let Some(arr) = parsed.as_array() {
        arr.clone()
    } else {
        vec![parsed]
    };
    let Some(rel) = select_github_release(&releases, &cfg.channel) else {
        let has_pre = releases.iter().any(|r| {
            !r.get("draft").and_then(|x| x.as_bool()).unwrap_or(false)
                && (r.get("prerelease").and_then(|x| x.as_bool()).unwrap_or(false)
                    || parse_semver(&str_field(r, "tag_name")).map(|v| !v.pre.is_empty()).unwrap_or(false))
        });
        if cfg.channel == "stable" && has_pre {
            return Err(format!(
                "No stable release published yet in {} (only prereleases found — switch Channel to Beta in Settings → General → Updates).",
                cfg.repo
            ));
        }
        return Err(format!("No published {} releases found in {}", cfg.channel, cfg.repo));
    };

    let use_api_asset = !token.is_empty();
    let assets = rel.get("assets").and_then(|x| x.as_array()).cloned().unwrap_or_default();

    // If the GitHub Release includes `latest.json`, prefer it so we get exact SHA-256 + Ed25519 signatures.
    if let Some(m_asset) = assets.iter().find(|a| str_field(a, "name").eq_ignore_ascii_case("latest.json")) {
        let m_url = if use_api_asset {
            str_field(m_asset, "url")
        } else {
            str_field(m_asset, "browser_download_url")
        };
        let accept = if use_api_asset { "application/octet-stream" } else { "application/json" };
        if let Ok(m_raw) = fetch_text(&m_url, token, accept) {
            if let Ok(mut info) = parse_manifest_json(&m_raw, platform, prefer_desktop) {
                if info.html_url.is_empty() {
                    info.html_url = str_field(rel, "html_url");
                }
                if info.notes.is_empty() {
                    info.notes = str_field(rel, "body");
                }
                // For private repos, rewrite asset URLs to GitHub API asset URLs if a matching asset exists.
                if use_api_asset {
                    let target_name = filename_from_url(&info.asset_url);
                    if let Some(a) = assets.iter().find(|a| str_field(a, "name").eq_ignore_ascii_case(&target_name)) {
                        let api_u = str_field(a, "url");
                        if !api_u.is_empty() {
                            info.asset_url = api_u;
                            info.is_api_asset = true;
                        }
                    }
                    if !info.cli_url.is_empty() {
                        let cname = filename_from_url(&info.cli_url);
                        if let Some(a) = assets.iter().find(|a| str_field(a, "name").eq_ignore_ascii_case(&cname)) {
                            let api_u = str_field(a, "url");
                            if !api_u.is_empty() {
                                info.cli_url = api_u;
                            }
                        }
                    }
                }
                return Ok(info);
            }
        }
    }

    // Fallback: parse `SHA256SUMS.txt` if present and match binaries directly.
    let mut checksums = vec![];
    if let Some(cs_asset) = assets.iter().find(|a| {
        let n = str_field(a, "name").to_ascii_lowercase();
        n == "sha256sums.txt" || n == "checksums.txt"
    }) {
        let cs_url = if use_api_asset {
            str_field(cs_asset, "url")
        } else {
            str_field(cs_asset, "browser_download_url")
        };
        let accept = if use_api_asset { "application/octet-stream" } else { "text/plain" };
        if let Ok(txt) = fetch_text(&cs_url, token, accept) {
            checksums = parse_sha256sums(&txt);
        }
    }

    parse_github_release(rel, platform, prefer_desktop, &checksums, use_api_asset)
}

/// Synchronously check for updates and update `eng.updater` state.
pub fn check_now(eng: &Arc<Engine>) -> Result<UpdateSnapshot, String> {
    if eng.updater.busy_check.swap(true, Ordering::SeqCst) {
        return Ok(eng.updater.snapshot(eng));
    }
    struct Reset<'a>(&'a AtomicBool);
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    let _guard = Reset(&eng.updater.busy_check);

    let cfg = read_config(&eng.store);
    let explicit_token = read_github_token(&eng.store);
    if !cfg.configured {
        eng.updater.update_inner(|st| {
            st.state = "idle".into();
            st.error = String::new();
            st.checked_at = now_ms();
        });
        return Ok(eng.updater.snapshot(eng));
    }

    eng.updater.update_inner(|st| {
        st.state = "checking".into();
        st.error = String::new();
    });

    let mut result = fetch_latest_release_info(&cfg, &explicit_token);
    // Private repos return 404/401/403 when unauthenticated; automatically fall back to `gh auth token`.
    if let Err(ref e) = result {
        if explicit_token.is_empty() && cfg.manifest_url.is_empty() && is_auth_or_not_found_err(e) {
            let gh_tok = gh_cli_token();
            if !gh_tok.is_empty() {
                result = fetch_latest_release_info(&cfg, &gh_tok);
            }
        }
    }
    if let Err(e) = result {
        let msg = if cfg.manifest_url.is_empty() && !cfg.repo.is_empty() {
            private_repo_hint(&cfg.repo, &e)
        } else {
            e
        };
        result = Err(msg);
    }

    match result {
        Ok(info) => {
            let newer = is_newer_version(&info.version, crate::VERSION, &cfg.channel);
            eng.updater.update_inner(|st| {
                st.checked_at = now_ms();
                st.error = String::new();
                // Keep "ready" state if this exact version is already staged on disk.
                let already_ready = st.state == "ready"
                    && st.latest.as_ref().map(|l| l.version == info.version).unwrap_or(false)
                    && !st.staged_path.is_empty()
                    && Path::new(&st.staged_path).is_file();
                st.latest = Some(info.clone());
                if !already_ready {
                    st.state = if newer { "available".into() } else { "up_to_date".into() };
                }
            });
            Ok(eng.updater.snapshot(eng))
        }
        Err(e) => {
            eng.updater.update_inner(|st| {
                st.state = "error".into();
                st.checked_at = now_ms();
                st.error = e.clone();
            });
            Err(e)
        }
    }
}

fn download_verified_file(
    url: &str,
    dest: &Path,
    token: &str,
    is_api_asset: bool,
    expected_sha256: &str,
    signature: &str,
    public_key: &str,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(bool, bool), String> {
    let accept = if is_api_asset { "application/octet-stream" } else { "*/*" };
    let req = apply_github_headers(http_agent().get(url), url, token, accept);
    let resp = req.call().map_err(|e| format!("Download failed: {}", e))?;
    let total = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    if total > MAX_UPDATE_BYTES {
        return Err(format!("Update asset is too large ({} bytes)", total));
    }

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create updates folder: {}", e))?;
    }
    let tmp = dest.with_extension("part");
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&tmp).map_err(|e| format!("Could not create staging file: {}", e))?;
    let mut hasher = Sha256::new();
    let mut all_bytes = if !public_key.is_empty() { Some(Vec::with_capacity(total.min(64 * 1024 * 1024) as usize)) } else { None };
    let mut buf = [0u8; 64 * 1024];
    let mut got: u64 = 0;

    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("Interrupted while downloading update: {}", e)
        })?;
        if n == 0 {
            break;
        }
        got += n as u64;
        if got > MAX_UPDATE_BYTES {
            let _ = std::fs::remove_file(&tmp);
            return Err("Update download exceeded 512 MB safety limit".into());
        }
        file.write_all(&buf[..n]).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("Disk write error: {}", e)
        })?;
        hasher.update(&buf[..n]);
        if let Some(ref mut v) = all_bytes {
            v.extend_from_slice(&buf[..n]);
        }
        on_progress(got, total);
    }
    file.flush().map_err(|e| format!("Flush error: {}", e))?;
    drop(file);

    let computed_sha = hex_encode(&hasher.finalize());
    let verified_sha256 = if !expected_sha256.trim().is_empty() {
        let exp = expected_sha256.trim().to_ascii_lowercase();
        if computed_sha != exp {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("SHA-256 verification failed (expected {}, got {})", exp, computed_sha));
        }
        true
    } else if public_key.trim().is_empty() {
        let _ = std::fs::remove_file(&tmp);
        return Err("Blocked unverified update: release manifest omitted both SHA-256 checksum and Ed25519 signature.".into());
    } else {
        false
    };

    let verified_signature = if !public_key.trim().is_empty() {
        let bytes = all_bytes.as_deref().unwrap_or(&[]);
        if let Err(e) = verify_ed25519(bytes, signature, public_key) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        true
    } else {
        false
    };

    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Could not finalize staged update: {}", e)
    })?;

    Ok((verified_sha256, verified_signature))
}

/// Download and verify the latest update synchronously (blocking).
pub fn download_blocking(eng: &Arc<Engine>) -> Result<UpdateSnapshot, String> {
    if eng.updater.busy_download.swap(true, Ordering::SeqCst) {
        return Ok(eng.updater.snapshot(eng));
    }
    struct Reset<'a>(&'a AtomicBool);
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    let _guard = Reset(&eng.updater.busy_download);

    let mut snap = eng.updater.snapshot(eng);
    if snap.latest.is_none() {
        snap = check_now(eng)?;
    }
    let Some(rel) = snap.latest.clone() else {
        return Err("No release metadata available. Check for updates first.".into());
    };
    let cfg = read_config(&eng.store);
    let mut token = read_github_token(&eng.store);
    if token.is_empty() && rel.is_api_asset {
        token = gh_cli_token();
    }

    if !is_newer_version(&rel.version, crate::VERSION, &cfg.channel) {
        return Err(format!("Already running v{} (latest is v{})", crate::VERSION, rel.version));
    }

    let stage_dir = eng.data_dir.join("updates").join(&rel.version);
    let safe_name: String = rel
        .asset_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let safe_name = if safe_name.is_empty() {
        if cfg!(windows) { "keystone-update.exe".into() } else { "keystone-update".into() }
    } else {
        safe_name
    };
    let dest = stage_dir.join(&safe_name);

    eng.updater.update_inner(|st| {
        st.state = "downloading".into();
        st.downloaded_bytes = 0;
        st.total_bytes = rel.size;
        st.percent = 0;
        st.error = String::new();
    });

    let hub_ref = eng.clone();
    let res = match download_verified_file(
        &rel.asset_url,
        &dest,
        &token,
        rel.is_api_asset,
        &rel.sha256,
        &rel.signature,
        &cfg.public_key,
        |got, total| {
            let eff_total = if total > 0 { total } else { rel.size };
            let pct = if eff_total > 0 {
                ((got.saturating_mul(100)) / eff_total).min(100) as u8
            } else {
                0
            };
            hub_ref.updater.update_inner(|st| {
                st.downloaded_bytes = got;
                st.total_bytes = eff_total;
                st.percent = pct;
            });
        },
    ) {
        Err(e) if token.is_empty() && is_github_https_url(&rel.asset_url) && is_auth_or_not_found_err(&e) => {
            let gh_tok = gh_cli_token();
            if gh_tok.is_empty() {
                Err(private_repo_hint(&cfg.repo, &e))
            } else {
                token = gh_tok;
                download_verified_file(
                    &rel.asset_url,
                    &dest,
                    &token,
                    rel.is_api_asset,
                    &rel.sha256,
                    &rel.signature,
                    &cfg.public_key,
                    |got, total| {
                        let eff_total = if total > 0 { total } else { rel.size };
                        let pct = if eff_total > 0 {
                            ((got.saturating_mul(100)) / eff_total).min(100) as u8
                        } else {
                            0
                        };
                        hub_ref.updater.update_inner(|st| {
                            st.downloaded_bytes = got;
                            st.total_bytes = eff_total;
                            st.percent = pct;
                        });
                    },
                )
            }
        }
        other => other,
    };

    let (v_sha, v_sig) = match res {
        Ok(flags) => flags,
        Err(e) => {
            eng.updater.update_inner(|st| {
                st.state = "error".into();
                st.error = e.clone();
            });
            return Err(e);
        }
    };

    // If running the desktop binary and a companion CLI binary exists next to it, stage the CLI update too.
    let mut staged_cli = String::new();
    if is_desktop_binary() && !rel.cli_url.is_empty() && sibling_cli_path().is_some() {
        let cli_name = filename_from_url(&rel.cli_url);
        let cli_dest = stage_dir.join(if cli_name.is_empty() { "keystone.exe" } else { &cli_name });
        if download_verified_file(
            &rel.cli_url,
            &cli_dest,
            &token,
            rel.is_api_asset,
            &rel.cli_sha256,
            &rel.cli_signature,
            &cfg.public_key,
            |_, _| {},
        )
        .is_ok()
        {
            staged_cli = cli_dest.to_string_lossy().to_string();
        }
    }

    eng.updater.update_inner(|st| {
        st.state = "ready".into();
        st.percent = 100;
        st.staged_path = dest.to_string_lossy().to_string();
        st.staged_cli_path = staged_cli;
        st.verified_sha256 = v_sha;
        st.verified_signature = v_sig;
        st.error = String::new();
    });

    Ok(eng.updater.snapshot(eng))
}

/// Start downloading the latest update in a background thread and return immediately.
pub fn start_download_async(eng: Arc<Engine>) -> Result<UpdateSnapshot, String> {
    let snap = eng.updater.snapshot(&eng);
    if snap.latest.is_none() {
        return Err("Check for updates first before downloading.".into());
    }
    if eng.updater.busy_download.load(Ordering::SeqCst) {
        return Ok(snap);
    }
    eng.updater.update_inner(|st| {
        st.state = "downloading".into();
        st.percent = 0;
        st.downloaded_bytes = 0;
        st.error = String::new();
    });
    let worker = eng.clone();
    std::thread::spawn(move || {
        let _ = download_blocking(&worker);
    });
    Ok(eng.updater.snapshot(&eng))
}

fn sibling_cli_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let name = if cfg!(windows) { "keystone.exe" } else { "keystone" };
    let cand = dir.join(name);
    if cand.is_file() && cand != exe {
        Some(cand)
    } else {
        None
    }
}

/// Apply a staged update and schedule clean self-exit + relaunch.
pub fn apply_update(eng: &Arc<Engine>, exit_after_ms: Option<u64>) -> Result<Value, String> {
    let snap = eng.updater.snapshot(eng);
    if snap.state != "ready" || snap.staged_path.is_empty() {
        return Err("No downloaded update is ready to install.".into());
    }
    let staged = PathBuf::from(&snap.staged_path);
    if !staged.is_file() {
        return Err("Staged update file is missing on disk. Please download it again.".into());
    }
    let rel = snap
        .latest
        .as_ref()
        .ok_or_else(|| "Missing release metadata for staged update".to_string())?;
    let cfg = read_config(&eng.store);

    // Re-verify integrity right before replacing the live binary.
    let bytes = std::fs::read(&staged).map_err(|e| format!("Could not read staged update: {}", e))?;
    verify_sha256(&bytes, &rel.sha256)?;
    if !cfg.public_key.is_empty() {
        verify_ed25519(&bytes, &rel.signature, &cfg.public_key)?;
    }

    let current_exe = std::env::current_exe().map_err(|e| format!("Could not locate current executable: {}", e))?;
    let current_pid = std::process::id();

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;

        if rel.asset_kind == "nsis" || staged.to_string_lossy().to_ascii_lowercase().ends_with("-setup.exe") {
            std::process::Command::new(&staged)
                .creation_flags(DETACHED_PROCESS)
                .spawn()
                .map_err(|e| format!("Could not launch installer: {}", e))?;
        } else {
            let script_path = eng.data_dir.join("updates").join("apply-update.ps1");
            let script = r#"param(
  [int]$TargetPid,
  [string]$CurrentExe,
  [string]$StagedExe,
  [string]$SiblingCli = "",
  [string]$StagedCli = ""
)
$ErrorActionPreference = 'Stop'
for ($i = 0; $i -lt 120; $i++) {
  if (-not (Get-Process -Id $TargetPid -ErrorAction SilentlyContinue)) { break }
  Start-Sleep -Milliseconds 250
}
Start-Sleep -Milliseconds 250

function Replace-Binary([string]$dst, [string]$src) {
  $bak = "$dst.bak"
  for ($attempt = 0; $attempt -lt 25; $attempt++) {
    try {
      if (Test-Path -LiteralPath $bak) { Remove-Item -LiteralPath $bak -Force -ErrorAction SilentlyContinue }
      if (Test-Path -LiteralPath $dst) { Move-Item -LiteralPath $dst -Destination $bak -Force }
      Copy-Item -LiteralPath $src -Destination $dst -Force
      Remove-Item -LiteralPath $bak -Force -ErrorAction SilentlyContinue
      return $true
    } catch {
      if ((-not (Test-Path -LiteralPath $dst)) -and (Test-Path -LiteralPath $bak)) {
        Move-Item -LiteralPath $bak -Destination $dst -Force -ErrorAction SilentlyContinue
      }
      Start-Sleep -Milliseconds 350
    }
  }
  return $false
}

$ok = Replace-Binary -dst $CurrentExe -src $StagedExe
if ($ok -and $SiblingCli -and $StagedCli -and (Test-Path -LiteralPath $StagedCli)) {
  [void](Replace-Binary -dst $SiblingCli -src $StagedCli)
}
$workDir = Split-Path -Parent $CurrentExe
Start-Process -FilePath $CurrentExe -WorkingDirectory $workDir
"#;
            std::fs::write(&script_path, script).map_err(|e| format!("Could not write updater helper script: {}", e))?;

            let mut cmd = std::process::Command::new("powershell.exe");
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
            ])
            .arg(&script_path)
            .args(["-TargetPid", &current_pid.to_string(), "-CurrentExe"])
            .arg(&current_exe)
            .arg("-StagedExe")
            .arg(&staged);

            if !snap.staged_cli_path.is_empty() {
                if let Some(sib) = sibling_cli_path() {
                    cmd.arg("-SiblingCli").arg(sib).arg("-StagedCli").arg(&snap.staged_cli_path);
                }
            }
            cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("Could not start Windows updater helper: {}", e))?;
        }
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let staged_lc = staged.to_string_lossy().to_ascii_lowercase();
        let is_dmg = rel.asset_kind == "dmg" || staged_lc.ends_with(".dmg");
        let is_deb = rel.asset_kind == "deb" || staged_lc.ends_with(".deb");
        let script_path = eng.data_dir.join("updates").join("apply-update.sh");

        if is_dmg {
            let script = r#"#!/usr/bin/env sh
set -eu
PID="$1"
DST="$2"
DMG="$3"
i=0
while kill -0 "$PID" 2>/dev/null && [ "$i" -lt 120 ]; do
  sleep 0.25
  i=$((i + 1))
done
case "$DST" in
  *.app/Contents/MacOS/*)
    APP_BUNDLE="${DST%/Contents/MacOS/*}"
    ;;
  *)
    open "$DMG" >/dev/null 2>&1 || true
    exit 0
    ;;
esac
MNT="$(mktemp -d /tmp/ks-dmg.XXXXXX)"
cleanup() {
  hdiutil detach "$MNT" -quiet 2>/dev/null || true
  rmdir "$MNT" 2>/dev/null || true
}
trap cleanup EXIT
hdiutil attach "$DMG" -nobrowse -quiet -mountpoint "$MNT"
APP_SRC="$(find "$MNT" -maxdepth 1 -name '*.app' -print -quit)"
if [ -z "$APP_SRC" ]; then
  open "$DMG" >/dev/null 2>&1 || true
  exit 1
fi
PARENT="$(dirname "$APP_BUNDLE")"
if [ ! -w "$PARENT" ]; then
  open "$DMG" >/dev/null 2>&1 || true
  exit 0
fi
BAK="${APP_BUNDLE}.bak"
rm -rf "$BAK" 2>/dev/null || true
mv "$APP_BUNDLE" "$BAK" 2>/dev/null || true
if ditto "$APP_SRC" "$APP_BUNDLE"; then
  xattr -dr com.apple.quarantine "$APP_BUNDLE" 2>/dev/null || true
  rm -rf "$BAK" 2>/dev/null || true
else
  rm -rf "$APP_BUNDLE" 2>/dev/null || true
  mv "$BAK" "$APP_BUNDLE" 2>/dev/null || true
  open "$DMG" >/dev/null 2>&1 || true
  exit 1
fi
open -n "$APP_BUNDLE" >/dev/null 2>&1 || true
"#;
            std::fs::write(&script_path, script).map_err(|e| format!("Could not write updater script: {}", e))?;
            let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));
            std::process::Command::new("sh")
                .arg(&script_path)
                .arg(current_pid.to_string())
                .arg(&current_exe)
                .arg(&staged)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("Could not start macOS updater script: {}", e))?;
        } else if is_deb {
            let _ = std::process::Command::new("xdg-open")
                .arg(&staged)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("Could not open .deb package installer: {}", e))?;
        } else {
            let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
            let script = r#"#!/usr/bin/env sh
set -eu
PID="$1"
DST="$2"
SRC="$3"
CLI_DST="${4:-}"
CLI_SRC="${5:-}"
i=0
while kill -0 "$PID" 2>/dev/null && [ "$i" -lt 120 ]; do
  sleep 0.25
  i=$((i + 1))
done
BAK="${DST}.bak"
cp "$DST" "$BAK" 2>/dev/null || true
if mv -f "$SRC" "$DST"; then
  chmod +x "$DST" || true
  if [ "$(uname -s)" = "Darwin" ]; then
    xattr -d com.apple.quarantine "$DST" 2>/dev/null || true
  fi
  rm -f "$BAK" || true
else
  mv -f "$BAK" "$DST" 2>/dev/null || true
  exit 1
fi
if [ -n "$CLI_DST" ] && [ -n "$CLI_SRC" ] && [ -f "$CLI_SRC" ]; then
  mv -f "$CLI_SRC" "$CLI_DST" 2>/dev/null && chmod +x "$CLI_DST" || true
fi
if [ "$(uname -s)" = "Darwin" ]; then
  case "$DST" in
    *.app/Contents/MacOS/*)
      APP_BUNDLE="${DST%/Contents/MacOS/*}"
      open -n "$APP_BUNDLE" >/dev/null 2>&1 || nohup "$DST" >/dev/null 2>&1 &
      ;;
    *)
      nohup "$DST" >/dev/null 2>&1 &
      ;;
  esac
else
  nohup "$DST" >/dev/null 2>&1 &
fi
"#;
            std::fs::write(&script_path, script).map_err(|e| format!("Could not write updater script: {}", e))?;
            let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));

            let mut cmd = std::process::Command::new("sh");
            cmd.arg(&script_path)
                .arg(current_pid.to_string())
                .arg(&current_exe)
                .arg(&staged);
            if !snap.staged_cli_path.is_empty() {
                if let Some(sib) = sibling_cli_path() {
                    cmd.arg(sib).arg(&snap.staged_cli_path);
                }
            }
            cmd.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("Could not start updater script: {}", e))?;
        }
    }

    eng.updater.update_inner(|st| {
        st.state = "applying".into();
        st.error = String::new();
    });

    if let Some(delay) = exit_after_ms {
        let eng_exit = eng.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay));
            eng_exit.power.release();
            std::process::exit(0);
        });
    }

    Ok(json!({
        "ok": true,
        "applying": true,
        "version": rel.version,
        "target": current_exe.to_string_lossy(),
    }))
}

/// Start periodic background update checks (15s after launch, then every 4 hours).
pub fn start_background_checker(eng: Arc<Engine>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(15));
        loop {
            let cfg = read_config(&eng.store);
            if cfg.configured && cfg.auto_check {
                if let Ok(snap) = check_now(&eng) {
                    if snap.state == "available" && cfg.auto_download {
                        let _ = download_blocking(&eng);
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(CHECK_INTERVAL_SECS));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::encode_base64;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn normalizes_repo_slugs_and_channels() {
        assert_eq!(normalize_repo("octocat/keystone"), "octocat/keystone");
        assert_eq!(normalize_repo("https://github.com/octocat/keystone.git"), "octocat/keystone");
        assert_eq!(normalize_repo("git@github.com:octocat/keystone.git"), "octocat/keystone");
        assert_eq!(normalize_repo("invalid"), "");
        assert_eq!(normalize_channel("BETA"), "beta");
        assert_eq!(normalize_channel("prerelease"), "beta");
        assert_eq!(normalize_channel("stable"), "stable");
        assert_eq!(default_channel_for_version("0.1.0-rc.9"), "beta");
        assert_eq!(default_channel_for_version("0.1.0"), "stable");
    }

    #[test]
    fn semver_respects_stable_and_beta_channels() {
        assert!(is_newer_version("0.2.0", "0.1.0", "stable"));
        assert!(!is_newer_version("0.1.0", "0.1.0", "stable"));
        assert!(!is_newer_version("0.2.0-beta.1", "0.1.0", "stable"));
        assert!(is_newer_version("0.2.0-beta.1", "0.1.0", "beta"));
        assert!(is_newer_version("v0.2.0", "0.2.0-beta.1", "beta"));
    }

    #[test]
    fn parses_manifest_for_desktop_and_cli() {
        let raw = r#"{
            "version": "v0.4.2",
            "channel": "stable",
            "pub_date": "2026-12-20T18:00:00Z",
            "notes": "Auto updates & effort routing",
            "platforms": {
                "windows-x86_64": {
                    "url": "https://example.com/keystone-desktop-windows-x86_64.exe",
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "signature": "sig-desktop",
                    "size": 12345,
                    "kind": "portable",
                    "cli_url": "https://example.com/keystone-windows-x86_64.exe",
                    "cli_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "cli_signature": "sig-cli"
                }
            }
        }"#;
        let desktop = parse_manifest_json(raw, "windows-x86_64", true).unwrap();
        assert_eq!(desktop.version, "0.4.2");
        assert_eq!(desktop.asset_name, "keystone-desktop-windows-x86_64.exe");
        assert_eq!(desktop.cli_url, "https://example.com/keystone-windows-x86_64.exe");
        assert_eq!(desktop.sha256.len(), 64);

        let cli = parse_manifest_json(raw, "windows-x86_64", false).unwrap();
        assert_eq!(cli.asset_name, "keystone-windows-x86_64.exe");
        assert_eq!(cli.signature, "sig-cli");
    }

    #[test]
    fn parses_github_release_list_and_checksums() {
        let releases = vec![
            json!({
                "tag_name": "v0.3.0-beta.1",
                "draft": false,
                "prerelease": true,
                "html_url": "https://github.com/acme/keystone/releases/tag/v0.3.0-beta.1",
                "body": "Beta build",
                "assets": [
                    { "name": "keystone-desktop-windows-x86_64.exe", "browser_download_url": "https://dl/beta.exe", "size": 500 }
                ]
            }),
            json!({
                "tag_name": "v0.2.1",
                "draft": false,
                "prerelease": false,
                "html_url": "https://github.com/acme/keystone/releases/tag/v0.2.1",
                "body": "Stable build",
                "assets": [
                    { "name": "keystone-desktop-windows-x86_64.exe", "browser_download_url": "https://dl/stable.exe", "size": 400 },
                    { "name": "keystone-windows-x86_64.exe", "browser_download_url": "https://dl/cli.exe", "size": 200 }
                ]
            }),
        ];
        let stable = select_github_release(&releases, "stable").unwrap();
        assert_eq!(stable["tag_name"], "v0.2.1");
        let beta = select_github_release(&releases, "beta").unwrap();
        assert_eq!(beta["tag_name"], "v0.3.0-beta.1");

        let sums = parse_sha256sums("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  keystone-desktop-windows-x86_64.exe\n");
        let info = parse_github_release(stable, "windows-x86_64", true, &sums, false).unwrap();
        assert_eq!(info.version, "0.2.1");
        assert_eq!(info.sha256, "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
        assert_eq!(info.cli_url, "https://dl/cli.exe");
    }

    #[test]
    fn verifies_sha256_and_ed25519_signatures() {
        let payload = b"keystone release binary payload";
        let sha = compute_sha256_hex(payload);
        assert!(verify_sha256(payload, &sha).is_ok());
        assert!(verify_sha256(b"tampered", &sha).is_err());

        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let sig = kp.sign(payload);
        let pub_b64 = encode_base64(kp.public_key().as_ref());
        let sig_b64 = encode_base64(sig.as_ref());

        assert!(verify_ed25519(payload, &sig_b64, &pub_b64).is_ok());
        assert!(verify_ed25519(b"tampered", &sig_b64, &pub_b64).is_err());
        assert!(verify_ed25519(payload, "", &pub_b64).is_err());

        // Also test SPKI 44-byte DER wrapped public key (format emitted by Node crypto).
        let mut spki = vec![0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
        spki.extend_from_slice(kp.public_key().as_ref());
        let spki_b64 = encode_base64(&spki);
        assert!(verify_ed25519(payload, &sig_b64, &spki_b64).is_ok());
    }

    #[test]
    fn private_repo_errors_give_actionable_hint_and_guard_token_origin() {
        assert!(is_github_https_url("https://api.github.com/repos/AndrewR3K/keystone/releases"));
        assert!(is_github_https_url("https://github.com/AndrewR3K/keystone/releases/download/v1/app"));
        assert!(!is_github_https_url("https://objects.githubusercontent.com/signed-asset"));
        assert!(!is_github_https_url("https://evil.example/api.github.com"));
        assert!(is_auth_or_not_found_err("Request failed: status code 404"));
        let msg = private_repo_hint("AndrewR3K/keystone", "status code 404");
        assert!(msg.contains("gh auth login"));
        assert!(msg.contains("AndrewR3K/keystone"));
    }
}
