//! Project files for the built-in explorer and editor.
//!
//! Every path a request carries is relative to a registered project folder. It is checked twice:
//! lexically (no `..`, no drive or root) and after resolving links, so nothing outside the project
//! can be listed, read or written. `.git` is never listed and never written to.
//! Deleting moves the item into Keystone's own trash folder so it can be put back.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::util::{command, new_id, now_ms, which};

/// Largest file the editor opens as text. Media files stream directly without this cap.
pub const MAX_EDIT_BYTES: u64 = 3 * 1024 * 1024;
/// Largest single uploaded attachment (16 MB).
pub const MAX_UPLOAD_BYTES: usize = 16 * 1024 * 1024;
const MAX_DIR_ENTRIES: usize = 5000;
const MAX_INDEX_FILES: usize = 40_000;
const TRASH_KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

/// Classify a file extension for rich preview and HTTP Content-Type.
pub fn media_info(path: &Path) -> (&'static str, &'static str) {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    match ext.as_str() {
        "png" => ("image", "image/png"),
        "jpg" | "jpeg" => ("image", "image/jpeg"),
        "gif" => ("image", "image/gif"),
        "webp" => ("image", "image/webp"),
        "avif" => ("image", "image/avif"),
        "bmp" => ("image", "image/bmp"),
        "ico" => ("image", "image/x-icon"),
        "svg" => ("svg", "image/svg+xml"),
        "mp4" | "m4v" => ("video", "video/mp4"),
        "webm" => ("video", "video/webm"),
        "mov" => ("video", "video/quicktime"),
        "ogv" => ("video", "video/ogg"),
        "mp3" => ("audio", "audio/mpeg"),
        "wav" => ("audio", "audio/wav"),
        "ogg" | "oga" => ("audio", "audio/ogg"),
        "flac" => ("audio", "audio/flac"),
        "m4a" | "aac" => ("audio", "audio/mp4"),
        "pdf" => ("pdf", "application/pdf"),
        "html" | "htm" => ("html", "text/html; charset=utf-8"),
        "css" => ("text", "text/css; charset=utf-8"),
        "js" | "mjs" => ("text", "text/javascript; charset=utf-8"),
        "json" => ("text", "application/json; charset=utf-8"),
        "txt" | "md" | "log" => ("text", "text/plain; charset=utf-8"),
        _ => ("other", "application/octet-stream"),
    }
}

/// Safely resolve a project-relative file path for raw media streaming.
pub fn resolve_raw(project_path: &str, rel: &str) -> Result<(PathBuf, &'static str, &'static str), String> {
    let root = canon_root(project_path)?;
    let (full, clean) = resolve(&root, rel)?;
    if touches_git(&clean) {
        return Err("Keystone doesn't serve files from .git".into());
    }
    let meta = std::fs::metadata(&full).map_err(|_| "File not found".to_string())?;
    if !meta.is_file() {
        return Err("Not a file".into());
    }
    let (kind, mime) = media_info(&full);
    Ok((full, kind, mime))
}

/// Decode a standard base64 string (ignoring whitespace).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return Err("Invalid base64 data".into()),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

pub fn encode_base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for c in bytes.chunks(3) {
        let b0 = c[0] as u32;
        let b1 = c.get(1).copied().unwrap_or(0) as u32;
        let b2 = c.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if c.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// Save a user-attached image/media/file under `<data_dir>/uploads/<id>/<safe_name>`.
pub fn save_upload(data_dir: &Path, raw_name: &str, mime_hint: &str, data_b64: &str) -> Result<Value, String> {
    let b64 = data_b64.split_once(",").map(|(_, rest)| rest).unwrap_or(data_b64);
    let bytes = decode_base64(b64)?;
    if bytes.is_empty() {
        return Err("Empty attachment".into());
    }
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err("Attachment exceeds 16 MB limit".into());
    }
    let clean_name: String = Path::new(raw_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment.bin")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let name = if clean_name.is_empty() || clean_name.starts_with('.') {
        "attachment.bin".to_string()
    } else {
        clean_name
    };
    let id = new_id("up");
    let dir = data_dir.join("uploads").join(&id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let full = dir.join(&name);
    std::fs::write(&full, &bytes).map_err(|e| e.to_string())?;
    let (ext_kind, ext_mime) = media_info(&full);
    let kind = if !matches!(ext_kind, "other") {
        ext_kind
    } else if mime_hint.starts_with("image/") {
        "image"
    } else if mime_hint.starts_with("video/") {
        "video"
    } else if mime_hint.starts_with("audio/") {
        "audio"
    } else if mime_hint == "application/pdf" {
        "pdf"
    } else {
        "file"
    };
    let mime = if ext_mime != "application/octet-stream" { ext_mime } else if !mime_hint.is_empty() { mime_hint } else { ext_mime };
    Ok(json!({
        "id": id,
        "name": name,
        "kind": kind,
        "mime": mime,
        "size": bytes.len(),
        "path": full.to_string_lossy(),
        "url": format!("/api/uploads/{}/{}", id, name),
    }))
}

/// Safely resolve a previously uploaded file under `<data_dir>/uploads/<id>/<name>`.
pub fn resolve_upload(data_dir: &Path, id: &str, name: &str) -> Result<(PathBuf, &'static str, &'static str), String> {
    let ok_seg = |s: &str| !s.is_empty() && !s.contains("..") && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !ok_seg(id) || !ok_seg(name) {
        return Err("Invalid upload path".into());
    }
    let full = data_dir.join("uploads").join(id).join(name);
    if !full.is_file() {
        return Err("Upload not found".into());
    }
    let (kind, mime) = media_info(&full);
    Ok((full, kind, mime))
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub name: String,
    /// Path inside the project, with forward slashes.
    pub path: String,
    pub dir: bool,
    pub size: u64,
    /// Matched by a .gitignore rule: shown dimmed.
    pub ignored: bool,
}

fn canon_root(project_path: &str) -> Result<PathBuf, String> {
    Path::new(project_path).canonicalize().map_err(|_| "That project folder no longer exists".to_string())
}

/// A request path as a relative path, or an error if it tries to leave the project.
fn clean_rel(rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim().trim_start_matches(['/', '\\']);
    let mut out = PathBuf::new();
    for c in Path::new(rel).components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return Err("That path is outside the project".into()),
        }
    }
    Ok(out)
}

fn touches_git(rel: &Path) -> bool {
    rel.components().any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
}

/// Resolve `rel` inside the project. Every path component is checked with `symlink_metadata`
/// (rejecting symlinks/junctions including dangling symlinks), and the nearest existing ancestor
/// must canonicalize strictly inside `root`.
fn resolve(root: &Path, rel: &str) -> Result<(PathBuf, PathBuf), String> {
    let rel = clean_rel(rel)?;
    let mut cur = root.to_path_buf();
    for seg in rel.components() {
        cur.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err("Symlinks are not allowed across workspace boundaries".into());
            }
        }
    }
    let full = cur;
    let mut probe = full.clone();
    loop {
        if let Ok(real) = probe.canonicalize() {
            if !real.starts_with(root) {
                return Err("That path is outside the project".into());
            }
            break;
        }
        if !probe.pop() {
            return Err("That path is outside the project".into());
        }
    }
    Ok((full, rel))
}

fn slash(rel: &Path) -> String {
    rel.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/")
}

fn mtime_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Names in `dir` that git would not ignore.
fn kept_names(dir: &Path) -> HashSet<std::ffi::OsString> {
    let mut keep = HashSet::new();
    let walk = ignore::WalkBuilder::new(dir).max_depth(Some(1)).hidden(false).require_git(false).parents(true).build();
    for ent in walk.flatten() {
        if ent.depth() == 1 {
            keep.insert(ent.file_name().to_os_string());
        }
    }
    keep
}

/// One folder's contents: folders first, then files, each A to Z.
pub fn list(project_path: &str, dir: &str) -> Result<Value, String> {
    let root = canon_root(project_path)?;
    let (full, rel) = resolve(&root, dir)?;
    if touches_git(&rel) {
        return Err("Keystone doesn't open the .git folder".into());
    }
    let rd = std::fs::read_dir(&full).map_err(|_| "That folder no longer exists".to_string())?;
    let keep = kept_names(&full);
    let mut entries: Vec<Entry> = vec![];
    let mut truncated = false;
    for ent in rd.flatten() {
        let name = ent.file_name();
        if name.eq_ignore_ascii_case(".git") {
            continue;
        }
        if entries.len() >= MAX_DIR_ENTRIES {
            truncated = true;
            break;
        }
        let meta = match ent.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        // Follow links for the folder/file question, so a linked folder still opens.
        let is_dir = if meta.file_type().is_symlink() { ent.path().is_dir() } else { meta.is_dir() };
        entries.push(Entry {
            name: name.to_string_lossy().to_string(),
            path: slash(&rel.join(&name)),
            dir: is_dir,
            size: if is_dir { 0 } else { meta.len() },
            ignored: !keep.contains(&name),
        });
    }
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(json!({ "dir": slash(&rel), "entries": entries, "truncated": truncated }))
}

/// A file's text for the editor, with what the editor needs to save it back unchanged in form.
pub fn read(project_path: &str, rel: &str) -> Result<Value, String> {
    let root = canon_root(project_path)?;
    let (full, rel) = resolve(&root, rel)?;
    if touches_git(&rel) {
        return Err("Keystone doesn't open the .git folder".into());
    }
    let meta = std::fs::metadata(&full).map_err(|_| "That file no longer exists".to_string())?;
    if meta.is_dir() {
        return Err("That is a folder".into());
    }
    let base = json!({ "path": slash(&rel), "size": meta.len(), "mtime_ms": mtime_ms(&full) });
    let with = |extra: Value| {
        let mut v = base.clone();
        if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
            for (k, val) in e {
                o.insert(k.clone(), val.clone());
            }
        }
        v
    };
    let (media_kind, media_mime) = media_info(&full);
    if matches!(media_kind, "image" | "video" | "audio" | "pdf") {
        return Ok(with(json!({ "text": "", "kind": media_kind, "mime": media_mime })));
    }
    if meta.len() > MAX_EDIT_BYTES {
        return Ok(with(json!({ "text": "", "kind": "large" })));
    }
    let bytes = std::fs::read(&full).map_err(|e| format!("Couldn't read the file: {}", e))?;
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return Ok(with(json!({ "text": "", "kind": "binary" })));
    }
    let (body, bom) = match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(rest) => (rest, true),
        None => (&bytes[..], false),
    };
    let previewable = matches!(media_kind, "html" | "svg");
    match std::str::from_utf8(body) {
        Ok(text) => Ok(with(json!({ "text": text, "kind": "text", "bom": bom, "previewable": previewable, "media_kind": media_kind }))),
        // Saving a lossy decode would damage the file, so it opens read-only.
        Err(_) => Ok(with(json!({ "text": String::from_utf8_lossy(body), "kind": "text", "bom": false, "readonly": true, "previewable": previewable, "media_kind": media_kind }))),
    }
}

/// Modified times for the files the editor has open, so it can notice an agent's edits.
pub fn stat(project_path: &str, paths: &[String]) -> Result<Value, String> {
    let root = canon_root(project_path)?;
    let mut out = serde_json::Map::new();
    for p in paths.iter().take(200) {
        let t = resolve(&root, p).map(|(full, _)| if full.is_file() { mtime_ms(&full) } else { 0 }).unwrap_or(0);
        out.insert(p.clone(), json!(t));
    }
    Ok(Value::Object(out))
}

pub enum WriteError {
    /// The file changed on disk after the editor read it.
    Conflict(i64),
    Other(String),
}

/// Save the editor's text. `expect_mtime_ms` is the time the editor last saw; when the file has
/// changed since, nothing is written and the caller decides what to do.
pub fn write(project_path: &str, rel: &str, text: &str, expect_mtime_ms: Option<i64>, bom: bool) -> Result<Value, WriteError> {
    let other = WriteError::Other;
    let root = canon_root(project_path).map_err(other)?;
    let (full, rel) = resolve(&root, rel).map_err(other)?;
    if rel.as_os_str().is_empty() || touches_git(&rel) {
        return Err(other("Keystone doesn't write there".into()));
    }
    if full.is_dir() {
        return Err(other("That is a folder".into()));
    }
    if text.len() as u64 > MAX_EDIT_BYTES * 2 {
        return Err(other("That is too large to save from the editor".into()));
    }
    if full.exists() {
        let now = mtime_ms(&full);
        if let Some(seen) = expect_mtime_ms {
            if seen != 0 && now != seen {
                return Err(WriteError::Conflict(now));
            }
        }
    } else if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|e| other(format!("Couldn't create the folder: {}", e)))?;
    }
    let mut bytes = Vec::with_capacity(text.len() + 3);
    if bom {
        bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    bytes.extend_from_slice(text.as_bytes());
    // Written in place (not swapped in) so permissions, links and watchers on the file survive.
    std::fs::write(&full, &bytes).map_err(|e| other(format!("Couldn't save the file: {}", e)))?;
    forget_index(project_path);
    Ok(json!({ "path": slash(&rel), "mtime_ms": mtime_ms(&full), "size": bytes.len() }))
}

pub fn create(project_path: &str, rel: &str, dir: bool) -> Result<Value, String> {
    let root = canon_root(project_path)?;
    let (full, rel) = resolve(&root, rel)?;
    if rel.as_os_str().is_empty() || touches_git(&rel) {
        return Err("Keystone doesn't write there".into());
    }
    if full.exists() {
        return Err(format!("{} already exists", slash(&rel)));
    }
    if dir {
        std::fs::create_dir_all(&full).map_err(|e| format!("Couldn't create the folder: {}", e))?;
    } else {
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't create the folder: {}", e))?;
        }
        std::fs::OpenOptions::new().write(true).create_new(true).open(&full).map_err(|e| format!("Couldn't create the file: {}", e))?;
    }
    forget_index(project_path);
    Ok(json!({ "path": slash(&rel), "dir": dir }))
}

pub fn rename(project_path: &str, from: &str, to: &str) -> Result<Value, String> {
    let root = canon_root(project_path)?;
    let (src, src_rel) = resolve(&root, from)?;
    let (dst, dst_rel) = resolve(&root, to)?;
    if src_rel.as_os_str().is_empty() || dst_rel.as_os_str().is_empty() || touches_git(&src_rel) || touches_git(&dst_rel) {
        return Err("Keystone doesn't write there".into());
    }
    if !src.exists() {
        return Err("That file no longer exists".into());
    }
    // A change of letter case only is the same file on Windows and macOS, and is allowed.
    let case_only = slash(&src_rel).to_lowercase() == slash(&dst_rel).to_lowercase();
    if dst.exists() && !case_only {
        return Err(format!("{} already exists", slash(&dst_rel)));
    }
    if dst.starts_with(&src) && !case_only {
        return Err("A folder can't be moved into itself".into());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't create the folder: {}", e))?;
    }
    std::fs::rename(&src, &dst).map_err(|e| format!("Couldn't rename it: {}", e))?;
    forget_index(project_path);
    Ok(json!({ "from": slash(&src_rel), "path": slash(&dst_rel), "dir": dst.is_dir() }))
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for ent in std::fs::read_dir(from)? {
            let ent = ent?;
            copy_tree(&ent.path(), &to.join(ent.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

/// Move a file or folder, falling back to copy-then-remove across drives.
fn move_any(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_tree(from, to)?;
    if from.is_dir() {
        std::fs::remove_dir_all(from)
    } else {
        std::fs::remove_file(from)
    }
}

fn prune_trash(trash: &Path) {
    let Ok(rd) = std::fs::read_dir(trash) else { return };
    for ent in rd.flatten() {
        let old = ent.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|age| age > TRASH_KEEP).unwrap_or(false);
        if old {
            let _ = std::fs::remove_dir_all(ent.path());
        }
    }
}

/// Delete from the project by moving the item into `<data dir>/trash`. Returns a token for `restore`.
pub fn trash(data_dir: &Path, project_path: &str, rel: &str) -> Result<Value, String> {
    let root = canon_root(project_path)?;
    let (full, rel) = resolve(&root, rel)?;
    if rel.as_os_str().is_empty() || touches_git(&rel) {
        return Err("Keystone doesn't delete that".into());
    }
    if !full.exists() {
        return Err("That file no longer exists".into());
    }
    let trash = data_dir.join("trash");
    prune_trash(&trash);
    let token = new_id("del");
    let slot = trash.join(&token);
    std::fs::create_dir_all(&slot).map_err(|e| format!("Couldn't prepare the trash folder: {}", e))?;
    let name = full.file_name().ok_or("Nothing to delete")?;
    let note = json!({ "project": root.to_string_lossy(), "rel": slash(&rel), "at": now_ms() });
    std::fs::write(slot.join("keystone-trash.json"), note.to_string()).map_err(|e| format!("Couldn't prepare the trash folder: {}", e))?;
    let held = slot.join("item").join(name);
    std::fs::create_dir_all(slot.join("item")).map_err(|e| format!("Couldn't prepare the trash folder: {}", e))?;
    move_any(&full, &held).map_err(|e| format!("Couldn't delete it: {}", e))?;
    forget_index(project_path);
    Ok(json!({ "token": token, "path": slash(&rel) }))
}

/// Put back something `trash` removed. Refuses if a file has since taken its place.
pub fn restore(data_dir: &Path, token: &str) -> Result<Value, String> {
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err("Nothing to restore".into());
    }
    let slot = data_dir.join("trash").join(token);
    let note: Value = std::fs::read_to_string(slot.join("keystone-trash.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).ok_or("That item is no longer in the trash")?;
    let project = note["project"].as_str().unwrap_or("");
    let root = canon_root(project)?;
    let (full, rel) = resolve(&root, note["rel"].as_str().unwrap_or(""))?;
    if full.exists() {
        return Err(format!("{} exists again, so the deleted copy was left in the trash", slash(&rel)));
    }
    let held = std::fs::read_dir(slot.join("item")).ok().and_then(|mut rd| rd.next()).and_then(|e| e.ok()).map(|e| e.path()).ok_or("That item is no longer in the trash")?;
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't restore it: {}", e))?;
    }
    move_any(&held, &full).map_err(|e| format!("Couldn't restore it: {}", e))?;
    let _ = std::fs::remove_dir_all(&slot);
    forget_index(project);
    Ok(json!({ "path": slash(&rel) }))
}

/// The file as of the last commit, for the editor's compare view.
pub fn head(project_path: &str, rel: &str) -> Result<Value, String> {
    let root = canon_root(project_path)?;
    let (_, rel) = resolve(&root, rel)?;
    let git = which("git").ok_or("git isn't installed")?;
    let spec = format!("HEAD:./{}", slash(&rel));
    let out = command(&git).args(["show", &spec]).current_dir(&root).stdin(std::process::Stdio::null()).output().map_err(|e| format!("Couldn't run git: {}", e))?;
    if !out.status.success() {
        // Not in the last commit: a new file. The compare view shows it against nothing.
        return Ok(json!({ "exists": false, "text": "" }));
    }
    if out.stdout.len() as u64 > MAX_EDIT_BYTES || out.stdout.iter().take(8000).any(|b| *b == 0) {
        return Err("The committed version is too large or not text".into());
    }
    Ok(json!({ "exists": true, "text": String::from_utf8_lossy(&out.stdout) }))
}

// ------------------------------------------------------------------------------- go to file

type Index = Arc<Vec<String>>;
fn index_cache() -> &'static Mutex<HashMap<String, (Instant, Index)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, Index)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}
fn forget_index(project_path: &str) {
    index_cache().lock().unwrap_or_else(|p| p.into_inner()).remove(project_path);
}

/// Every file git would track or show as new, as project-relative paths. Cached briefly.
fn file_index(project_path: &str) -> Result<Index, String> {
    if let Some((at, idx)) = index_cache().lock().unwrap_or_else(|p| p.into_inner()).get(project_path) {
        if at.elapsed() < Duration::from_secs(20) {
            return Ok(idx.clone());
        }
    }
    let root = canon_root(project_path)?;
    let mut files = vec![];
    let walk = ignore::WalkBuilder::new(&root).hidden(false).require_git(false).filter_entry(|e| !e.file_name().eq_ignore_ascii_case(".git")).build();
    for ent in walk.flatten() {
        if ent.file_type().map(|t| t.is_file()).unwrap_or(false) {
            if let Ok(rel) = ent.path().strip_prefix(&root) {
                files.push(slash(rel));
            }
            if files.len() >= MAX_INDEX_FILES {
                break;
            }
        }
    }
    files.sort();
    let idx = Arc::new(files);
    index_cache().lock().unwrap_or_else(|p| p.into_inner()).insert(project_path.to_string(), (Instant::now(), idx.clone()));
    Ok(idx)
}

/// Score `path` against a typed query: every query character must appear in order. Matches in the
/// file name, at the start of a word and in a row score higher. None when it doesn't match.
pub fn fuzzy_score(path: &str, query: &str) -> Option<i64> {
    let p: Vec<char> = path.chars().collect();
    let lower: Vec<char> = path.to_lowercase().chars().collect();
    if lower.len() != p.len() {
        return None;
    }
    let name_start = p.iter().rposition(|c| *c == '/').map(|i| i + 1).unwrap_or(0);
    let mut score: i64 = 0;
    let mut at = 0usize;
    let mut last: Option<usize> = None;
    for qc in query.to_lowercase().chars().filter(|c| !c.is_whitespace()) {
        let qc = if qc == '\\' { '/' } else { qc };
        let found = (at..lower.len()).find(|i| lower[*i] == qc)?;
        score += 1;
        if found >= name_start {
            score += 3;
        }
        if found == name_start || (found > 0 && matches!(p[found - 1], '/' | '_' | '-' | '.' | ' ')) || (p[found].is_uppercase() && found > 0 && p[found - 1].is_lowercase()) {
            score += 6;
        }
        if last.map(|l| l + 1 == found).unwrap_or(false) {
            score += 8;
        }
        last = Some(found);
        at = found + 1;
    }
    Some(score * 100 - p.len() as i64)
}

pub fn search(project_path: &str, query: &str, limit: usize) -> Result<Value, String> {
    let idx = file_index(project_path)?;
    let q = query.trim();
    let mut hits: Vec<(i64, &String)> = if q.is_empty() {
        idx.iter().take(limit).map(|p| (0, p)).collect()
    } else {
        idx.iter().filter_map(|p| fuzzy_score(p, q).map(|s| (s, p))).collect()
    };
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    let files: Vec<&String> = hits.into_iter().take(limit).map(|(_, p)| p).collect();
    Ok(json!({ "files": files, "total": idx.len(), "capped": idx.len() >= MAX_INDEX_FILES }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ks-files-{}", new_id("t")));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules").join("x")).unwrap();
        std::fs::write(dir.join(".gitignore"), "node_modules/\n*.log\n").unwrap();
        std::fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("debug.log"), "noise").unwrap();
        std::fs::write(dir.join("node_modules").join("x").join("index.js"), "x").unwrap();
        dir
    }

    #[test]
    fn paths_outside_the_project_are_refused() {
        let dir = temp_project();
        let p = dir.to_string_lossy().to_string();
        for bad in ["../x", "src/../../x", "C:\\Windows\\win.ini", "/etc/passwd/../../x", "..\\x"] {
            assert!(read(&p, bad).is_err() || read(&p, bad).unwrap().get("text").is_none(), "{} was readable", bad);
            assert!(matches!(write(&p, bad, "x", None, false), Err(_)) || !dir.parent().unwrap().join("x").exists());
        }
        assert!(!dir.parent().unwrap().join("x").exists());
        assert!(write(&p, ".git/config", "x", None, false).is_err());
        assert!(create(&p, ".git/hooks/pre-commit", false).is_err());
        assert!(trash(&dir.join("data"), &p, "").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_sorts_folders_first_and_marks_ignored() {
        let dir = temp_project();
        let v = list(&dir.to_string_lossy(), "").unwrap();
        let names: Vec<(String, bool, bool)> = v["entries"].as_array().unwrap().iter().map(|e| (e["name"].as_str().unwrap().to_string(), e["dir"].as_bool().unwrap(), e["ignored"].as_bool().unwrap())).collect();
        assert_eq!(
            names,
            vec![
                ("node_modules".to_string(), true, true),
                ("src".to_string(), true, false),
                (".gitignore".to_string(), false, false),
                ("debug.log".to_string(), false, true),
            ]
        );
        let sub = list(&dir.to_string_lossy(), "src").unwrap();
        assert_eq!(sub["entries"][0]["path"], "src/main.rs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_detects_a_change_on_disk_and_keeps_a_bom() {
        let dir = temp_project();
        let p = dir.to_string_lossy().to_string();
        let first = read(&p, "src/main.rs").unwrap();
        let seen = first["mtime_ms"].as_i64().unwrap();
        assert_eq!(first["kind"], "text");
        // Someone else (an agent) rewrites the file; make sure the clock moves.
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(dir.join("src").join("main.rs"), "fn main() { agent(); }\n").unwrap();
        let other = mtime_ms(&dir.join("src").join("main.rs"));
        if other != seen {
            assert!(matches!(write(&p, "src/main.rs", "mine", Some(seen), false), Err(WriteError::Conflict(_))));
            assert_eq!(std::fs::read_to_string(dir.join("src").join("main.rs")).unwrap(), "fn main() { agent(); }\n");
        }
        assert!(write(&p, "src/main.rs", "mine", Some(other), true).is_ok());
        assert_eq!(std::fs::read(dir.join("src").join("main.rs")).unwrap(), b"\xEF\xBB\xBFmine");
        let again = read(&p, "src/main.rs").unwrap();
        assert_eq!(again["text"], "mine");
        assert_eq!(again["bom"], true);
        // A new file in a new folder.
        assert!(write(&p, "docs/notes/a.md", "# a", None, false).is_ok());
        assert!(dir.join("docs").join("notes").join("a.md").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_files_are_not_opened_as_text() {
        let dir = temp_project();
        std::fs::write(dir.join("a.bin"), [1u8, 0, 2, 3]).unwrap();
        assert_eq!(read(&dir.to_string_lossy(), "a.bin").unwrap()["kind"], "binary");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_rename_trash_and_restore() {
        let dir = temp_project();
        let data = dir.join("ks-data");
        let p = dir.to_string_lossy().to_string();
        create(&p, "lib/util.ts", false).unwrap();
        assert!(create(&p, "lib/util.ts", false).is_err());
        rename(&p, "lib/util.ts", "lib/helpers.ts").unwrap();
        assert!(dir.join("lib").join("helpers.ts").is_file());
        assert!(rename(&p, "lib", "lib/inner").is_err());
        std::fs::write(dir.join("lib").join("helpers.ts"), "export {}").unwrap();
        let t = trash(&data, &p, "lib").unwrap();
        assert!(!dir.join("lib").exists());
        restore(&data, t["token"].as_str().unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("lib").join("helpers.ts")).unwrap(), "export {}");
        assert!(restore(&data, t["token"].as_str().unwrap()).is_err());
        assert!(restore(&data, "../../x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_ranks_file_names_and_skips_ignored_files() {
        let dir = temp_project();
        let p = dir.to_string_lossy().to_string();
        std::fs::write(dir.join("src").join("domain.rs"), "").unwrap();
        let v = search(&p, "main", 10).unwrap();
        let files: Vec<&str> = v["files"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert_eq!(files[0], "src/main.rs");
        assert!(!files.iter().any(|f| f.contains("node_modules") || f.ends_with(".log")));
        assert!(fuzzy_score("src/main.rs", "smr").is_some());
        assert!(fuzzy_score("src/main.rs", "xyz").is_none());
        assert!(fuzzy_score("src/main.rs", "main").unwrap() > fuzzy_score("src/domain.rs", "main").unwrap_or(i64::MIN));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
