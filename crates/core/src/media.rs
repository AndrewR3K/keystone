//! Multi-provider image generation & editing engine callable from the UI, HTTP API, CLI
//! (`keystone image generate`), and MCP (`image_generate` / `image_models`) so every agent CLI
//! (Claude Code, Codex, Gemini CLI, Copilot CLI, OpenRouter, Ollama) can generate visual assets.
//!
//! Supported providers (both signed-in CLIs AND API keys!):
//! - **Codex CLI (`codex_cli`)**: Uses the installed, signed-in `codex` CLI's built-in
//!   `image_generation` capability (no separate OpenAI API key needed!).
//! - **Gemini CLI (`gemini_cli`)**: Uses the installed, signed-in `gemini` CLI (Google login /
//!   installed image extensions such as `nanobanana`, no separate API key needed!).
//! - **OpenRouter (`openrouter`)**: `google/gemini-2.5-flash-image-preview`, `openai/gpt-5-image`,
//!   `black-forest-labs/flux.2-pro`, etc. via `/api/v1/chat/completions` (`modalities: ["image", "text"]`).
//! - **Gemini API (`gemini`)**: Nano Banana 2.1 / 3 / Pro / 2 Lite via v1beta Interactions API.
//! - **OpenAI API (`openai`)**: `gpt-image-1`, `gpt-image-1-mini`, `dall-e-3` via `/v1/images/generations`.
//! - **Local / Custom (`local`)**: Any OpenAI-compatible `/v1/images/generations` endpoint.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::files::{decode_base64, encode_base64};
use crate::util::{command, new_id, now_ms, truncate};
use crate::{openrouter, pricing, voice, Engine};

pub const DEFAULT_GEMINI_IMAGE_MODEL: &str = "gemini-nano-banana-2.1";
pub const DEFAULT_OPENAI_IMAGE_MODEL: &str = "gpt-image-1";
pub const DEFAULT_OPENROUTER_IMAGE_MODEL: &str = "google/gemini-2.5-flash-image-preview";

pub fn generated_dir(data_dir: &Path) -> PathBuf {
    let d = data_dir.join("generated");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn gemini_image_models() -> Value {
    json!([
        { "id": "gemini-nano-banana-2.1", "label": "Nano Banana 2.1", "hint": "Fast, up to 4K, edits & refs · ~$0.04/img", "cost": "~$0.04/img" },
        { "id": "gemini-nano-banana-3", "label": "Nano Banana 3", "hint": "Flagship, up to 8K, transparent PNG · ~$0.06/img", "cost": "~$0.06/img" },
        { "id": "gemini-3-pro-image", "label": "Nano Banana Pro", "hint": "High-fidelity multi-reference · ~$0.08/img", "cost": "~$0.08/img" },
        { "id": "gemini-3.1-flash-lite-image", "label": "Nano Banana 2 Lite", "hint": "Ultra-fast drafts · ~$0.02/img", "cost": "~$0.02/img" }
    ])
}

pub fn openai_image_models() -> Value {
    json!([
        { "id": "gpt-image-1", "label": "GPT Image 1", "hint": "High quality, transparent · ~$0.04–$0.17/img", "cost": "~$0.04–$0.17/img" },
        { "id": "gpt-image-1-mini", "label": "GPT Image 1 Mini", "hint": "Fast & cost-efficient · ~$0.02/img", "cost": "~$0.02/img" },
        { "id": "dall-e-3", "label": "DALL-E 3", "hint": "Stylized illustrations · ~$0.04–$0.08/img", "cost": "~$0.04–$0.08/img" }
    ])
}

pub fn codex_cli_image_models() -> Value {
    json!([
        { "id": "default", "label": "Codex built-in image gen", "hint": "Uses signed-in Codex CLI · Included in sub", "cost": "CLI sub" }
    ])
}

pub fn gemini_cli_image_models() -> Value {
    json!([
        { "id": "default", "label": "Gemini CLI (auto / nanobanana)", "hint": "Uses signed-in Gemini CLI · Google login", "cost": "CLI login" }
    ])
}

fn setting_str(eng: &Engine, key: &str, fallback: &str) -> String {
    eng.store
        .get_setting(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn local_image_url(eng: &Engine) -> Option<String> {
    let u = setting_str(eng, "media.local_url", "");
    if u.is_empty() {
        std::env::var("KEYSTONE_IMAGE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        Some(u)
    }
}

fn cli_seat_ready(eng: &Engine, id: &str) -> Option<PathBuf> {
    let s = eng.seat(id)?;
    if s.installed && !s.path.is_empty() && s.auth.state != "none" {
        Some(PathBuf::from(s.path))
    } else {
        None
    }
}

pub fn list_recent(data_dir: &Path, limit: usize) -> Vec<Value> {
    let dir = generated_dir(data_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else { return vec![] };
    let mut meta_files: Vec<(u64, PathBuf)> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
        .map(|e| {
            let m = e
                .metadata()
                .ok()
                .and_then(|x| x.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            (m, e.path())
        })
        .collect();
    meta_files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = vec![];
    for (_, p) in meta_files.into_iter().take(limit) {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                out.push(v);
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
struct Avail {
    codex_cli: bool,
    gemini_cli: bool,
    gemini: bool,
    openai: bool,
    openrouter: bool,
    local: bool,
}

fn resolve_provider_name(pref: &str, a: Avail) -> Option<&'static str> {
    match pref.trim().to_lowercase().as_str() {
        "codex_cli" | "codex" if a.codex_cli => Some("codex_cli"),
        "gemini_cli" if a.gemini_cli => Some("gemini_cli"),
        "gemini" if a.gemini => Some("gemini"),
        "openai" if a.openai => Some("openai"),
        "openrouter" if a.openrouter => Some("openrouter"),
        "local" if a.local => Some("local"),
        "auto" | "" => {
            if a.gemini {
                Some("gemini")
            } else if a.openai {
                Some("openai")
            } else if a.openrouter {
                Some("openrouter")
            } else if a.codex_cli {
                Some("codex_cli")
            } else if a.gemini_cli {
                Some("gemini_cli")
            } else if a.local {
                Some("local")
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn status(eng: &Engine) -> Value {
    let gem = voice::resolve_gemini_key(&eng.store);
    let oai = voice::resolve_openai_key(&eng.store);
    let or_key = openrouter::resolve_key(&eng.store);
    let codex_bin = cli_seat_ready(eng, "codex");
    let gemini_bin = cli_seat_ready(eng, "gemini");
    let local = local_image_url(eng);
    let pref = setting_str(eng, "media.provider", "auto");
    let avail = Avail {
        codex_cli: codex_bin.is_some(),
        gemini_cli: gemini_bin.is_some(),
        gemini: gem.is_some(),
        openai: oai.is_some(),
        openrouter: or_key.is_some(),
        local: local.is_some(),
    };
    let active_provider = resolve_provider_name(&pref, avail);
    json!({
        "ready": active_provider.is_some(),
        "preferred_provider": pref,
        "active_provider": active_provider.unwrap_or(""),
        "codex_cli": {
            "configured": avail.codex_cli,
            "source": if avail.codex_cli { "cli" } else { "none" },
            "path": codex_bin.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
            "default_model": "default",
            "models": codex_cli_image_models(),
        },
        "gemini_cli": {
            "configured": avail.gemini_cli,
            "source": if avail.gemini_cli { "cli" } else { "none" },
            "path": gemini_bin.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
            "default_model": "default",
            "models": gemini_cli_image_models(),
        },
        "gemini": {
            "configured": gem.is_some(),
            "source": gem.as_ref().map(|(_, s)| *s).unwrap_or("none"),
            "default_model": setting_str(eng, "media.gemini_model", DEFAULT_GEMINI_IMAGE_MODEL),
            "models": gemini_image_models(),
        },
        "openai": {
            "configured": oai.is_some(),
            "source": oai.as_ref().map(|(_, s)| *s).unwrap_or("none"),
            "default_model": setting_str(eng, "media.openai_model", DEFAULT_OPENAI_IMAGE_MODEL),
            "models": openai_image_models(),
        },
        "openrouter": {
            "configured": or_key.is_some(),
            "source": or_key.as_ref().map(|(_, s)| *s).unwrap_or("none"),
            "default_model": setting_str(eng, "media.openrouter_model", DEFAULT_OPENROUTER_IMAGE_MODEL),
            "models": openrouter::image_models(&eng.store),
        },
        "local": {
            "configured": local.is_some(),
            "url": local.unwrap_or_default(),
            "default_model": setting_str(eng, "media.local_model", "flux"),
        },
        "default_aspect_ratio": setting_str(eng, "media.aspect_ratio", "1:1"),
        "recent": list_recent(&eng.data_dir, 12),
    })
}

fn ureq_err_msg(err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                if let Some(m) = v
                    .pointer("/error/message")
                    .or_else(|| v.get("message"))
                    .and_then(|x| x.as_str())
                {
                    return format!("HTTP {}: {}", code, m);
                }
            }
            let trim = body.trim();
            if trim.is_empty() {
                format!("HTTP {}", code)
            } else {
                format!("HTTP {}: {}", code, truncate(trim, 240))
            }
        }
        ureq::Error::Transport(t) => t.to_string(),
    }
}

fn mime_for_path(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/png",
    }
}

fn ext_for_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    }
}

fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.len() >= 6 && (&bytes[..6] == b"GIF89a" || &bytes[..6] == b"GIF87a") {
        Some("image/gif")
    } else {
        None
    }
}

fn parse_data_image_uri(raw: &str) -> Option<(Vec<u8>, String)> {
    let rest = raw.trim().strip_prefix("data:")?;
    let (meta, b64) = rest.split_once(",")?;
    if !meta.to_ascii_lowercase().contains(";base64") {
        return None;
    }
    let mime = meta.split(';').next().unwrap_or("image/png").trim().to_string();
    let bytes = decode_base64(b64.trim()).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some((bytes, mime))
}

/// Recursively scan a temporary staging directory for any raster image file produced by a CLI run.
fn find_newest_image_in(dir: &Path) -> Option<(PathBuf, Vec<u8>, &'static str)> {
    fn walk(d: &Path, depth: usize, out: &mut Vec<(u64, PathBuf)>) {
        if depth == 0 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                walk(&p, depth - 1, out);
            } else {
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif") {
                    let m = ent
                        .metadata()
                        .ok()
                        .and_then(|x| x.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|t| t.as_millis() as u64)
                        .unwrap_or(0);
                    out.push((m, p));
                }
            }
        }
    }
    let mut found = vec![];
    walk(dir, 3, &mut found);
    found.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in found {
        if let Ok(bytes) = std::fs::read(&p) {
            if let Some(mime) = sniff_image_mime(&bytes) {
                return Some((p, bytes, mime));
            }
        }
    }
    None
}

/// Extract base64 image data + mime type + optional text from a Gemini Interactions REST response.
pub fn extract_gemini_interaction_image(v: &Value) -> Option<(String, String, String)> {
    let mut note = String::new();
    if let Some(d) = v.pointer("/output_image/data").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
        let mime = v.pointer("/output_image/mime_type").and_then(|x| x.as_str()).unwrap_or("image/png");
        let t = v.get("output_text").and_then(|x| x.as_str()).unwrap_or("").to_string();
        return Some((d.to_string(), mime.to_string(), t));
    }
    if let Some(steps) = v.get("steps").and_then(|x| x.as_array()) {
        for step in steps.iter().rev() {
            if let Some(content) = step.get("content").and_then(|x| x.as_array()) {
                for block in content {
                    if block.get("type").and_then(|x| x.as_str()) == Some("text") {
                        if let Some(t) = block.get("text").and_then(|x| x.as_str()) {
                            if note.is_empty() {
                                note = t.trim().to_string();
                            }
                        }
                    }
                }
                for block in content.iter().rev() {
                    if block.get("type").and_then(|x| x.as_str()) == Some("image") {
                        if let Some(d) = block.get("data").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                            let mime = block.get("mime_type").and_then(|x| x.as_str()).unwrap_or("image/png");
                            return Some((d.to_string(), mime.to_string(), note));
                        }
                    }
                }
            }
        }
    }
    if let Some(outputs) = v.get("outputs").and_then(|x| x.as_array()) {
        for block in outputs.iter().rev() {
            if block.get("type").and_then(|x| x.as_str()) == Some("image") {
                if let Some(d) = block.get("data").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                    let mime = block.get("mime_type").and_then(|x| x.as_str()).unwrap_or("image/png");
                    return Some((d.to_string(), mime.to_string(), note));
                }
            }
        }
    }
    None
}

/// Extract image bytes + mime from an OpenRouter `/chat/completions` (`modalities: ["image", "text"]`) response.
pub fn extract_openrouter_image(v: &Value) -> Option<(Vec<u8>, String, String)> {
    let msg = v.pointer("/choices/0/message")?;
    let note = msg.get("content").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if let Some(imgs) = msg.get("images").and_then(|x| x.as_array()) {
        for im in imgs {
            if let Some(u) = im
                .pointer("/image_url/url")
                .or_else(|| im.get("url"))
                .and_then(|x| x.as_str())
            {
                if let Some((bytes, mime)) = parse_data_image_uri(u) {
                    return Some((bytes, mime, note));
                }
            }
            if let Some(b64) = im.get("b64_json").or_else(|| im.get("data")).and_then(|x| x.as_str()) {
                if let Ok(bytes) = decode_base64(b64) {
                    let mime = sniff_image_mime(&bytes).unwrap_or("image/png").to_string();
                    return Some((bytes, mime, note));
                }
            }
        }
    }
    if let Some(parts) = msg.get("content").and_then(|x| x.as_array()) {
        let mut txt = String::new();
        for p in parts {
            if p.get("type").and_then(|x| x.as_str()) == Some("text") {
                if let Some(t) = p.get("text").and_then(|x| x.as_str()) {
                    txt.push_str(t);
                }
            }
            if let Some(u) = p.pointer("/image_url/url").and_then(|x| x.as_str()) {
                if let Some((bytes, mime)) = parse_data_image_uri(u) {
                    return Some((bytes, mime, txt.trim().to_string()));
                }
            }
        }
    }
    None
}

fn generate_codex_cli(
    eng: &Engine,
    codex_path: &Path,
    prompt: &str,
    aspect_ratio: &str,
    transparent: bool,
    refs: &[PathBuf],
) -> Result<(Vec<u8>, String, String), String> {
    let stage = generated_dir(&eng.data_dir).join(format!("tmp_codex_{}", new_id("g")));
    std::fs::create_dir_all(&stage).map_err(|e| format!("Could not create temp staging folder: {}", e))?;
    let target = stage.join("output.png");

    let mut full_prompt = format!(
        "Generate a high-quality PNG image using your built-in image_generation tool and save the final image file to `{}`.\n\
         Prompt: {}\n\
         Aspect ratio: {}.\n",
        target.file_name().unwrap().to_string_lossy(),
        prompt,
        aspect_ratio
    );
    if transparent {
        full_prompt.push_str("Use a transparent background (PNG with alpha).\n");
    }
    full_prompt.push_str("Do not ask questions; generate the image and save it directly to output.png, then reply briefly with the saved path.");

    let mut cmd = command(codex_path);
    cmd.args([
        "exec",
        "--json",
        "--skip-git-repo-check",
        "-c",
        "sandbox_mode=\"workspace-write\"",
        "-c",
        "features.image_generation=true",
    ]);
    for rp in refs.iter().take(4) {
        if rp.is_file() {
            cmd.arg("-i").arg(rp);
        }
    }
    cmd.arg("-");
    cmd.current_dir(&stage)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        let _ = std::fs::remove_dir_all(&stage);
        format!("Could not start Codex CLI: {}", e)
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(full_prompt.as_bytes());
        let _ = stdin.flush();
    }
    let out = child.wait_with_output().map_err(|e| {
        let _ = std::fs::remove_dir_all(&stage);
        format!("Codex CLI image run failed: {}", e)
    })?;

    let stdout_str = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr_str = String::from_utf8_lossy(&out.stderr).to_string();

    let mut found_img: Option<(Vec<u8>, String, String)> = None;
    let mut note = String::new();
    let mut mentioned_paths: Vec<PathBuf> = vec![];

    // Inspect JSONL stream for any embedded image data, saved path, or agent summary.
    for line in stdout_str.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if let Some(it) = v.get("item") {
            let it_type = it.get("type").and_then(|x| x.as_str()).unwrap_or("");
            if it_type == "agent_message" {
                if let Some(t) = it.get("text").and_then(|x| x.as_str()) {
                    note = t.trim().to_string();
                }
            }
            if let Some(b64) = it
                .get("result")
                .or_else(|| it.get("image_base64"))
                .or_else(|| it.get("b64_json"))
                .and_then(|x| x.as_str())
                .filter(|s| s.len() > 256)
            {
                if let Some((bytes, mime)) = parse_data_image_uri(b64) {
                    found_img = Some((bytes, mime, note.clone()));
                } else if let Ok(bytes) = decode_base64(b64) {
                    if let Some(mime) = sniff_image_mime(&bytes) {
                        found_img = Some((bytes, mime.to_string(), note.clone()));
                    }
                }
            }
            if let Some(p) = it.get("saved_path").or_else(|| it.get("path")).and_then(|x| x.as_str()) {
                mentioned_paths.push(PathBuf::from(p));
            }
        }
    }

    if found_img.is_none() {
        if let Ok(bytes) = std::fs::read(&target) {
            if let Some(mime) = sniff_image_mime(&bytes) {
                found_img = Some((bytes, mime.to_string(), note.clone()));
            }
        }
    }
    if found_img.is_none() {
        if let Some((_, bytes, mime)) = find_newest_image_in(&stage) {
            found_img = Some((bytes, mime.to_string(), note.clone()));
        }
    }
    if found_img.is_none() {
        for p in mentioned_paths {
            let full = if p.is_absolute() { p } else { stage.join(p) };
            if let Ok(bytes) = std::fs::read(&full) {
                if let Some(mime) = sniff_image_mime(&bytes) {
                    found_img = Some((bytes, mime.to_string(), note.clone()));
                    break;
                }
            }
        }
    }

    let _ = std::fs::remove_dir_all(&stage);

    found_img.ok_or_else(|| {
        let detail = if !note.is_empty() {
            truncate(&note, 260)
        } else if !stderr_str.trim().is_empty() {
            truncate(stderr_str.trim(), 260)
        } else {
            "Codex CLI finished without saving a PNG/JPG/WEBP file.".into()
        };
        format!("Codex CLI image generation produced no image file: {}", detail)
    })
}

fn generate_gemini_cli(
    eng: &Engine,
    gemini_path: &Path,
    prompt: &str,
    aspect_ratio: &str,
    transparent: bool,
    refs: &[PathBuf],
) -> Result<(Vec<u8>, String, String), String> {
    let stage = generated_dir(&eng.data_dir).join(format!("tmp_gemini_{}", new_id("g")));
    std::fs::create_dir_all(&stage).map_err(|e| format!("Could not create temp staging folder: {}", e))?;
    let target = stage.join("output.png");

    let mut full_prompt = format!(
        "Generate a high-quality raster image and save it directly to `{}`.\n\
         Prompt: {}\n\
         Aspect ratio: {}.\n",
        target.to_string_lossy(),
        prompt,
        aspect_ratio
    );
    if transparent {
        full_prompt.push_str("Use a transparent PNG background.\n");
    }
    if !refs.is_empty() {
        full_prompt.push_str("Reference images:\n");
        for rp in refs.iter().take(4) {
            full_prompt.push_str(&format!("- {}\n", rp.display()));
        }
    }
    full_prompt.push_str("Use any installed image generation tool/extension (such as nanobanana) to create the PNG at output.png without asking questions.");

    let mut cmd = command(gemini_path);
    cmd.args(["--output-format", "stream-json", "--approval-mode", "auto_edit"]);
    cmd.current_dir(&stage)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        let _ = std::fs::remove_dir_all(&stage);
        format!("Could not start Gemini CLI: {}", e)
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(full_prompt.as_bytes());
        let _ = stdin.flush();
    }
    let out = child.wait_with_output().map_err(|e| {
        let _ = std::fs::remove_dir_all(&stage);
        format!("Gemini CLI image run failed: {}", e)
    })?;

    let stdout_str = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr_str = String::from_utf8_lossy(&out.stderr).to_string();
    let mut note = String::new();
    for line in stdout_str.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("type").and_then(|x| x.as_str()) == Some("message") && v.get("role").and_then(|x| x.as_str()) == Some("assistant") {
            if let Some(c) = v.get("content").and_then(|x| x.as_str()) {
                note.push_str(c);
            }
        }
    }

    let found = std::fs::read(&target)
        .ok()
        .and_then(|b| sniff_image_mime(&b).map(|m| (b, m.to_string(), note.trim().to_string())))
        .or_else(|| find_newest_image_in(&stage).map(|(_, b, m)| (b, m.to_string(), note.trim().to_string())));

    let _ = std::fs::remove_dir_all(&stage);

    found.ok_or_else(|| {
        let tail = if !note.trim().is_empty() {
            truncate(note.trim(), 220)
        } else {
            truncate(stderr_str.trim(), 220)
        };
        format!(
            "Gemini CLI didn't produce an image file (install its nanobanana extension with `gemini extensions install https://github.com/gemini-cli-extensions/nanobanana`, switch provider to Codex CLI, or add a Gemini/OpenRouter API key). {}",
            tail
        )
    })
}

fn generate_openrouter(
    base_url: &str,
    api_key: &str,
    model: &str,
    prompt: &str,
    aspect_ratio: &str,
    refs: &[PathBuf],
) -> Result<(Vec<u8>, String, String), String> {
    let mut content: Value = Value::String(prompt.to_string());
    if !refs.is_empty() {
        let mut parts = vec![json!({ "type": "text", "text": prompt })];
        for rp in refs.iter().take(4) {
            let bytes = std::fs::read(rp).map_err(|e| format!("Could not read reference image {}: {}", rp.display(), e))?;
            parts.push(json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{};base64,{}", mime_for_path(rp), encode_base64(&bytes)) }
            }));
        }
        content = Value::Array(parts);
    }
    let mut payload = json!({
        "model": model,
        "messages": [{ "role": "user", "content": content }],
        "modalities": ["image", "text"],
    });
    if !aspect_ratio.trim().is_empty() {
        payload["image_config"] = json!({ "aspect_ratio": aspect_ratio.trim() });
    }
    let resp = ureq::post(&format!("{}/chat/completions", base_url.trim_end_matches('/')))
        .timeout(Duration::from_secs(180))
        .set("Authorization", &format!("Bearer {}", api_key))
        .set("Content-Type", "application/json")
        .set("HTTP-Referer", "https://keystone.local")
        .set("X-Title", "Keystone")
        .send_json(payload)
        .map_err(|e| format!("OpenRouter image generation ({}) failed: {}", model, ureq_err_msg(e)))?;
    let v: Value = resp.into_json().map_err(|e| format!("Invalid OpenRouter JSON response: {}", e))?;
    extract_openrouter_image(&v).ok_or_else(|| "OpenRouter returned no image output for this model/prompt.".into())
}

fn generate_gemini(
    key: &str,
    model: &str,
    prompt: &str,
    aspect_ratio: &str,
    image_size: &str,
    transparent: bool,
    refs: &[PathBuf],
) -> Result<(Vec<u8>, String, String), String> {
    let mut input = vec![json!({ "type": "text", "text": prompt })];
    for rp in refs.iter().take(6) {
        let bytes = std::fs::read(rp).map_err(|e| format!("Could not read reference image {}: {}", rp.display(), e))?;
        if bytes.len() > 12 * 1024 * 1024 {
            return Err(format!("Reference image {} exceeds 12 MB limit.", rp.display()));
        }
        input.push(json!({
            "type": "image",
            "mime_type": mime_for_path(rp),
            "data": encode_base64(&bytes),
        }));
    }

    let mut fmt = json!({ "type": "image" });
    if !aspect_ratio.trim().is_empty() {
        fmt["aspect_ratio"] = json!(aspect_ratio.trim());
    }
    if !image_size.trim().is_empty() {
        fmt["image_size"] = json!(image_size.trim().to_uppercase());
    }
    if transparent && model.contains("nano-banana-3") {
        fmt["background"] = json!("transparent");
        fmt["mime_type"] = json!("image/png");
    }

    let payload = json!({
        "model": model,
        "input": input,
        "response_format": fmt,
    });

    let resp = ureq::post("https://generativelanguage.googleapis.com/v1beta/interactions")
        .timeout(Duration::from_secs(180))
        .set("x-goog-api-key", key)
        .set("Content-Type", "application/json")
        .set("Api-Revision", "2026-05-20")
        .send_json(payload)
        .map_err(|e| format!("Gemini image generation ({}) failed: {}", model, ureq_err_msg(e)))?;

    let v: Value = resp.into_json().map_err(|e| format!("Invalid Gemini JSON response: {}", e))?;
    let Some((b64, mime, note)) = extract_gemini_interaction_image(&v) else {
        return Err("Gemini returned no image output for this prompt.".into());
    };
    let bytes = decode_base64(&b64)?;
    Ok((bytes, mime, note))
}

fn openai_size_for_aspect(aspect: &str, model: &str) -> &'static str {
    let is_dalle = model.starts_with("dall-e");
    match aspect.trim() {
        "16:9" | "3:2" | "4:3" | "5:4" | "4:1" | "8:1" => {
            if is_dalle { "1792x1024" } else { "1536x1024" }
        }
        "9:16" | "2:3" | "3:4" | "4:5" | "1:4" | "1:8" => {
            if is_dalle { "1024x1792" } else { "1024x1536" }
        }
        _ => "1024x1024",
    }
}

fn generate_openai_compat(
    endpoint: &str,
    api_key: Option<&str>,
    model: &str,
    prompt: &str,
    aspect_ratio: &str,
    transparent: bool,
) -> Result<(Vec<u8>, String, String), String> {
    let size = openai_size_for_aspect(aspect_ratio, model);
    let mut payload = json!({
        "model": model,
        "prompt": prompt,
        "n": 1,
        "size": size,
    });
    if model.starts_with("gpt-image") {
        payload["output_format"] = json!("png");
        if transparent {
            payload["background"] = json!("transparent");
        }
    } else {
        payload["response_format"] = json!("b64_json");
    }

    let mut req = ureq::post(endpoint)
        .timeout(Duration::from_secs(180))
        .set("Content-Type", "application/json");
    if let Some(k) = api_key {
        req = req.set("Authorization", &format!("Bearer {}", k));
    }

    let resp = req
        .send_json(payload)
        .map_err(|e| format!("Image generation ({}) failed: {}", model, ureq_err_msg(e)))?;
    let v: Value = resp.into_json().map_err(|e| format!("Invalid image API JSON: {}", e))?;
    let first = v
        .get("data")
        .and_then(|d| d.as_array())
        .and_then(|a| a.first())
        .ok_or("Image API returned an empty data array.")?;
    let note = first
        .get("revised_prompt")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();

    if let Some(b64) = first.get("b64_json").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
        let bytes = decode_base64(b64)?;
        return Ok((bytes, "image/png".into(), note));
    }
    if let Some(url) = first.get("url").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
        let r = ureq::get(url)
            .timeout(Duration::from_secs(60))
            .call()
            .map_err(|e| format!("Failed to download generated image: {}", ureq_err_msg(e)))?;
        let mime = r.content_type().to_string();
        let mut bytes = Vec::new();
        r.into_reader()
            .take(32 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("Failed to read generated image bytes: {}", e))?;
        return Ok((bytes, if mime.starts_with("image/") { mime } else { "image/png".into() }, note));
    }
    Err("Image API response contained neither b64_json nor url.".into())
}

pub struct GenerateRequest {
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub aspect_ratio: String,
    pub image_size: String,
    pub transparent: bool,
    pub output_path: String,
    pub reference_images: Vec<String>,
    pub include_base64: bool,
}

impl GenerateRequest {
    pub fn from_json(body: &Value, include_base64: bool) -> Self {
        let s = |k: &str| body.get(k).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        let refs = body
            .get("reference_images")
            .and_then(|x| x.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|x| x.trim().to_string())).filter(|x| !x.is_empty()).collect())
            .unwrap_or_default();
        Self {
            prompt: s("prompt"),
            provider: s("provider"),
            model: s("model"),
            aspect_ratio: s("aspect_ratio"),
            image_size: s("image_size"),
            transparent: body.get("transparent").and_then(|x| x.as_bool()).unwrap_or(false),
            output_path: s("output_path"),
            reference_images: refs,
            include_base64,
        }
    }
}

pub fn generate(eng: &Engine, req: GenerateRequest) -> Result<Value, String> {
    if req.prompt.trim().is_empty() {
        return Err("prompt is required.".into());
    }
    let gem = voice::resolve_gemini_key(&eng.store);
    let oai = voice::resolve_openai_key(&eng.store);
    let or_key = openrouter::resolve_key(&eng.store);
    let codex_bin = cli_seat_ready(eng, "codex");
    let gemini_bin = cli_seat_ready(eng, "gemini");
    let local = local_image_url(eng);

    let avail = Avail {
        codex_cli: codex_bin.is_some(),
        gemini_cli: gemini_bin.is_some(),
        gemini: gem.is_some(),
        openai: oai.is_some(),
        openrouter: or_key.is_some(),
        local: local.is_some(),
    };

    let pref = if req.provider.is_empty() || req.provider.eq_ignore_ascii_case("auto") {
        setting_str(eng, "media.provider", "auto")
    } else {
        req.provider.clone()
    };

    let err_none = "No image generation provider is ready. Sign in to Codex CLI / Gemini CLI, or add a Gemini, OpenAI, OpenRouter API key, or local image URL in Settings.";
    let provider = if !req.model.is_empty() && (pref.is_empty() || pref == "auto") {
        if req.model.contains('/') && avail.openrouter {
            "openrouter"
        } else if req.model.starts_with("gemini-") && avail.gemini {
            "gemini"
        } else if (req.model.starts_with("gpt-image") || req.model.starts_with("dall-e")) && avail.openai {
            "openai"
        } else {
            resolve_provider_name(&pref, avail).ok_or(err_none)?
        }
    } else {
        resolve_provider_name(&pref, avail).ok_or(err_none)?
    };

    let aspect = if req.aspect_ratio.is_empty() {
        setting_str(eng, "media.aspect_ratio", "1:1")
    } else {
        req.aspect_ratio.clone()
    };

    let active_proj_root: Option<PathBuf> = std::env::var("KEYSTONE_PROJECT_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .and_then(|id| eng.store.get_project(&id))
        .map(|p| PathBuf::from(p.path))
        .or_else(|| std::env::current_dir().ok());
    let mut ref_paths: Vec<PathBuf> = vec![];
    for raw_ref in &req.reference_images {
        let safe = crate::security::resolve_allowed_attachment_path(
            &eng.data_dir,
            active_proj_root.as_deref(),
            raw_ref,
        )?;
        ref_paths.push(safe);
    }
    let (model, (bytes, mime, note)) = match provider {
        "codex_cli" => {
            let bin = codex_bin.ok_or("Codex CLI is not installed or signed in.")?;
            let res = generate_codex_cli(eng, &bin, &req.prompt, &aspect, req.transparent, &ref_paths)?;
            ("codex-cli (built-in)".to_string(), res)
        }
        "gemini_cli" => {
            let bin = gemini_bin.ok_or("Gemini CLI is not installed or signed in.")?;
            let res = generate_gemini_cli(eng, &bin, &req.prompt, &aspect, req.transparent, &ref_paths)?;
            ("gemini-cli".to_string(), res)
        }
        "openrouter" => {
            let (key, _) = or_key.ok_or("OpenRouter API key is not configured.")?;
            let base = openrouter::base_url(&eng.store);
            let m = if req.model.is_empty() {
                setting_str(eng, "media.openrouter_model", DEFAULT_OPENROUTER_IMAGE_MODEL)
            } else {
                req.model.clone()
            };
            let res = generate_openrouter(&base, &key, &m, &req.prompt, &aspect, &ref_paths)?;
            (m, res)
        }
        "gemini" => {
            let (key, _) = gem.ok_or("Gemini API key is not configured.")?;
            let m = if req.model.is_empty() {
                setting_str(eng, "media.gemini_model", DEFAULT_GEMINI_IMAGE_MODEL)
            } else {
                req.model.clone()
            };
            let res = generate_gemini(&key, &m, &req.prompt, &aspect, &req.image_size, req.transparent, &ref_paths)?;
            (m, res)
        }
        "openai" => {
            let (key, _) = oai.ok_or("OpenAI API key is not configured.")?;
            let m = if req.model.is_empty() {
                setting_str(eng, "media.openai_model", DEFAULT_OPENAI_IMAGE_MODEL)
            } else {
                req.model.clone()
            };
            let res = generate_openai_compat(
                "https://api.openai.com/v1/images/generations",
                Some(&key),
                &m,
                &req.prompt,
                &aspect,
                req.transparent,
            )?;
            (m, res)
        }
        "local" => {
            let url = local.ok_or("Local image generation URL is not configured.")?;
            let m = if req.model.is_empty() {
                setting_str(eng, "media.local_model", "flux")
            } else {
                req.model.clone()
            };
            let res = generate_openai_compat(&url, None, &m, &req.prompt, &aspect, req.transparent)?;
            (m, res)
        }
        other => return Err(format!("Unsupported image provider: {}", other)),
    };

    if bytes.is_empty() {
        return Err("Image model returned 0 bytes.".into());
    }

    let id = new_id("img");
    let ext = ext_for_mime(&mime);
    let filename = format!("{}.{}", id, ext);
    let archive_path = generated_dir(&eng.data_dir).join(&filename);
    std::fs::write(&archive_path, &bytes).map_err(|e| format!("Could not save generated image: {}", e))?;

    let mut final_path = archive_path.clone();
    if !req.output_path.is_empty() {
        let gen_dir = generated_dir(&eng.data_dir);
        let safe_out = if let Some(ref root) = active_proj_root {
            crate::security::resolve_contained_path(root, &req.output_path, true)
                .or_else(|_| crate::security::resolve_contained_path(&gen_dir, &req.output_path, true))
                .map_err(|_| "output_path must stay inside the active project workspace or Keystone generated folder.".to_string())?
        } else {
            crate::security::resolve_contained_path(&gen_dir, &req.output_path, true)
                .map_err(|_| "output_path must stay inside Keystone's generated folder.".to_string())?
        };
        if let Some(parent) = safe_out.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| format!("Could not create output folder: {}", e))?;
        }
        std::fs::write(&safe_out, &bytes).map_err(|e| format!("Could not write output_path {}: {}", safe_out.display(), e))?;
        final_path = std::fs::canonicalize(&safe_out).unwrap_or(safe_out);
    }

    let mut path_str = final_path.to_string_lossy().to_string();
    if let Some(s) = path_str.strip_prefix(r"\\?\") {
        path_str = s.to_string();
    }
    let url = format!("/api/media/file/{}", filename);

    let meta = json!({
        "id": id,
        "filename": filename,
        "name": final_path.file_name().and_then(|x| x.to_str()).unwrap_or(&filename),
        "kind": "image",
        "path": path_str,
        "url": url,
        "mime": mime,
        "size": bytes.len(),
        "provider": provider,
        "model": model,
        "cost_hint": pricing::image_model_cost_hint(&model),
        "aspect_ratio": aspect,
        "prompt": req.prompt,
        "note": note,
        "created_at": now_ms(),
    });
    let _ = std::fs::write(generated_dir(&eng.data_dir).join(format!("{}.json", id)), serde_json::to_string_pretty(&meta).unwrap_or_default());

    let mut out = meta;
    if req.include_base64 {
        out["base64"] = json!(encode_base64(&bytes));
    }
    Ok(out)
}

pub fn read_generated_file(data_dir: &Path, raw_name: &str) -> Result<(Vec<u8>, &'static str), String> {
    if raw_name.is_empty() || raw_name.contains('/') || raw_name.contains('\\') || raw_name.contains("..") {
        return Err("Invalid file name".into());
    }
    let path = generated_dir(data_dir).join(raw_name);
    if !path.is_file() {
        return Err("Generated image not found".into());
    }
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    Ok((bytes, mime_for_path(&path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_image_from_gemini_interactions_steps() {
        let sample = json!({
            "id": "v1_test",
            "steps": [
                { "type": "user_input", "content": [{ "type": "text", "text": "draw a cat" }] },
                {
                    "type": "model_output",
                    "content": [
                        { "type": "text", "text": "Here is your cat." },
                        { "type": "image", "mime_type": "image/png", "data": "iVBORw0KGgo=" }
                    ]
                }
            ]
        });
        let (b64, mime, note) = extract_gemini_interaction_image(&sample).unwrap();
        assert_eq!(b64, "iVBORw0KGgo=");
        assert_eq!(mime, "image/png");
        assert_eq!(note, "Here is your cat.");
    }

    #[test]
    fn extracts_image_from_openrouter_response() {
        let sample = json!({
            "choices": [{
                "message": {
                    "content": "Done!",
                    "images": [{ "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw0KGgo=" } }]
                }
            }]
        });
        let (bytes, mime, note) = extract_openrouter_image(&sample).unwrap();
        assert!(!bytes.is_empty());
        assert_eq!(mime, "image/png");
        assert_eq!(note, "Done!");
    }

    #[test]
    fn maps_aspect_ratios_for_openai() {
        assert_eq!(openai_size_for_aspect("16:9", "gpt-image-1"), "1536x1024");
        assert_eq!(openai_size_for_aspect("9:16", "gpt-image-1"), "1024x1536");
        assert_eq!(openai_size_for_aspect("1:1", "gpt-image-1"), "1024x1024");
        assert_eq!(openai_size_for_aspect("16:9", "dall-e-3"), "1792x1024");
    }

    #[test]
    fn resolves_auto_provider_priority_including_clis_and_openrouter() {
        let all = Avail { codex_cli: true, gemini_cli: true, gemini: true, openai: true, openrouter: true, local: true };
        assert_eq!(resolve_provider_name("auto", all), Some("gemini"));
        let cli_only = Avail { codex_cli: true, gemini_cli: true, gemini: false, openai: false, openrouter: false, local: false };
        assert_eq!(resolve_provider_name("auto", cli_only), Some("codex_cli"));
        assert_eq!(resolve_provider_name("gemini_cli", cli_only), Some("gemini_cli"));
        let or_only = Avail { codex_cli: false, gemini_cli: false, gemini: false, openai: false, openrouter: true, local: false };
        assert_eq!(resolve_provider_name("auto", or_only), Some("openrouter"));
    }
}
