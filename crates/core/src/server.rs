//! Loopback HTTP API + embedded UI. Every frontend (desktop shell, browser, editor extension)
//! talks to the engine through this.
//!
//! Safety: the API can start agents that edit files, so it is reachable only from this machine and
//! only by Keystone's own pages. The server binds 127.0.0.1, rejects requests whose Host header
//! isn't the loopback address (DNS-rebinding), and rejects any request carrying a foreign Origin
//! or a cross-site fetch marker (drive-by requests from web pages).

use rust_embed::RustEmbed;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tiny_http::{Header, Method, Request, Response, Server};

use crate::{approvals, audit, browser, chrome, computer, debug, design_system, dream, files, git, guardrails, lighthouse, media, memory, openrouter, optimizer, predict, pricing, runner, slash, tiering, updater, vcs_ai, voice, web, workstation, Engine};

#[derive(RustEmbed)]
#[folder = "../../ui/dist/"]
struct Ui;

struct Resp {
    status: u16,
    ctype: &'static str,
    body: Vec<u8>,
    cache: bool,
    extra: Vec<(&'static str, String)>,
}

fn ok(v: Value) -> Resp {
    Resp { status: 200, ctype: "application/json", body: v.to_string().into_bytes(), cache: false, extra: vec![] }
}
fn fail(status: u16, msg: impl Into<String>) -> Resp {
    Resp { status, ctype: "application/json", body: json!({ "error": msg.into() }).to_string().into_bytes(), cache: false, extra: vec![] }
}
fn from_res(r: Result<Value, String>) -> Resp {
    match r {
        Ok(v) => ok(v),
        Err(e) => fail(400, e),
    }
}

/// Serve a local file with optional HTTP Range support (for video/audio scrubbing).
fn serve_raw_file(path: &Path, kind: &str, ctype: &'static str, range_hdr: Option<&str>) -> Resp {
    use std::io::{Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return fail(404, "File not found");
    };
    let total = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut extra: Vec<(&'static str, String)> = vec![("Accept-Ranges", "bytes".into())];
    // Sandbox directly served HTML/SVG so they can never access Keystone's loopback API.
    if matches!(kind, "html" | "svg") {
        extra.push(("Content-Security-Policy", "sandbox allow-scripts".into()));
    }

    if let Some(hdr) = range_hdr.and_then(|h| h.strip_prefix("bytes=")) {
        if let Some((a, b)) = hdr.split_once('-') {
            let start = a.trim().parse::<u64>().ok();
            let end = b.trim().parse::<u64>().ok();
            let (s, e) = match (start, end) {
                (Some(s), Some(e)) if s <= e && s < total => (s, e.min(total.saturating_sub(1))),
                (Some(s), None) if s < total => (s, (s + 4 * 1024 * 1024 - 1).min(total.saturating_sub(1))),
                (None, Some(n)) if total > 0 => (total.saturating_sub(n), total - 1),
                _ => return fail(416, "Range not satisfiable"),
            };
            let len = (e - s + 1).min(16 * 1024 * 1024) as usize;
            let mut buf = vec![0u8; len];
            if f.seek(SeekFrom::Start(s)).is_ok() && f.read_exact(&mut buf).is_ok() {
                extra.push(("Content-Range", format!("bytes {}-{}/{}", s, s + len as u64 - 1, total)));
                return Resp { status: 206, ctype, body: buf, cache: false, extra };
            }
        }
    }

    // For non-ranged requests, cap raw memory read at 64 MB.
    if total > 64 * 1024 * 1024 {
        return fail(413, "File is too large for a single response; use Range requests");
    }
    let mut buf = Vec::with_capacity(total as usize);
    if f.read_to_end(&mut buf).is_err() {
        return fail(500, "Could not read file");
    }
    Resp { status: 200, ctype, body: buf, cache: false, extra }
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

struct Query(Vec<(String, String)>);
impl Query {
    fn parse(q: &str) -> Query {
        Query(
            q.split('&')
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let (k, v) = p.split_once('=').unwrap_or((p, ""));
                    (pct_decode(k), pct_decode(v))
                })
                .collect(),
        )
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
    fn int(&self, k: &str, default: i64) -> i64 {
        self.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
}

fn header<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
    req.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name)).map(|h| h.value.as_str())
}

fn allowed(req: &Request, port: u16) -> bool {
    let hosts = [format!("127.0.0.1:{}", port), format!("localhost:{}", port), format!("[::1]:{}", port)];
    match header(req, "Host") {
        Some(h) if hosts.iter().any(|x| x.eq_ignore_ascii_case(h)) => {}
        _ => return false,
    }
    if let Some(origin) = header(req, "Origin") {
        let dev = std::env::var("KEYSTONE_DEV_ORIGIN").unwrap_or_default();
        let fine = hosts.iter().any(|h| origin.eq_ignore_ascii_case(&format!("http://{}", h))) || (!dev.is_empty() && origin == dev);
        if !fine {
            return false;
        }
    }
    if let Some(site) = header(req, "Sec-Fetch-Site") {
        if site.eq_ignore_ascii_case("cross-site") {
            return false;
        }
    }
    true
}

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" | "map" => "application/json",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        _ => "application/octet-stream",
    }
}

fn static_file(path: &str) -> Resp {
    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    if rel.contains("..") || rel.contains('\\') {
        return fail(400, "bad path");
    }
    // Dev override: serve the UI straight from disk (strictly canonicalized inside KEYSTONE_UI_DIR).
    if let Ok(dir) = std::env::var("KEYSTONE_UI_DIR") {
        let base = PathBuf::from(&dir);
        if let Ok(canon_base) = std::fs::canonicalize(&base) {
            let p = crate::security::resolve_contained_path(&canon_base, rel, false)
                .ok()
                .filter(|f| f.is_file())
                .unwrap_or_else(|| canon_base.join("index.html"));
            if p.starts_with(&canon_base) {
                if let Ok(bytes) = std::fs::read(&p) {
                    return Resp { status: 200, ctype: mime(&p.to_string_lossy()), body: bytes, cache: false, extra: vec![] };
                }
            }
        }
    }
    if let Some(f) = Ui::get(rel) {
        return Resp { status: 200, ctype: mime(rel), body: f.data.into_owned(), cache: rel.starts_with("assets/"), extra: vec![] };
    }
    // Single-page app: unknown routes get the shell.
    match Ui::get("index.html") {
        Some(f) => Resp { status: 200, ctype: "text/html; charset=utf-8", body: f.data.into_owned(), cache: false, extra: vec![] },
        None => Resp {
            status: 200,
            ctype: "text/html; charset=utf-8",
            body: b"<h1>Keystone engine is running</h1><p>The UI bundle is missing. Run <code>npm run build</code> in <code>ui/</code> and rebuild.</p>".to_vec(),
            cache: false,
            extra: vec![],
        },
    }
}

fn thread_json(eng: &Engine, t: &crate::store::Thread) -> Value {
    let mut v = serde_json::to_value(t).unwrap_or(json!({}));
    v["running"] = json!(eng.hub.is_running(&t.id));
    v["steer_mode"] = json!(eng.hub.steer_mode(&t.id));
    v
}

fn quick_places(home: &Path) -> Vec<Value> {
    let mut places = vec![];
    let dev_candidates = ["Development", "Projects", "Code", "Repos", "dev", "workspace", "GitHub", "src"];
    for name in dev_candidates {
        let p = home.join(name);
        if p.is_dir() {
            places.push(json!({ "label": name, "path": p.to_string_lossy(), "kind": "dev" }));
        }
    }
    places.push(json!({ "label": "Home", "path": home.to_string_lossy(), "kind": "home" }));
    for (name, kind) in [("Desktop", "desktop"), ("Documents", "documents"), ("Downloads", "downloads")] {
        let p = home.join(name);
        if p.is_dir() {
            places.push(json!({ "label": name, "path": p.to_string_lossy(), "kind": kind }));
        }
    }
    places
}

fn browse(path: Option<&str>) -> Result<Value, String> {
    let home = crate::util::home_dir();
    let requested = path.map(str::trim).filter(|s| !s.is_empty());
    let dir = match requested {
        Some(p) => {
            let candidate = if p == "~" {
                home.clone()
            } else if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
                home.join(rest)
            } else {
                PathBuf::from(p)
            };
            if candidate.is_dir() {
                candidate
            } else {
                return Err(format!("Folder not found: {}", p));
            }
        }
        None => home.clone(),
    };
    let mut dirs = vec![];
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name.starts_with('$') || name == "node_modules" {
                continue;
            }
            if ent.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let p = ent.path();
                let is_repo = p.join(".git").exists();
                let modified_ms = ent
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                dirs.push(json!({
                    "name": name,
                    "path": p.to_string_lossy(),
                    "is_repo": is_repo,
                    "modified_ms": modified_ms,
                }));
            }
        }
    }
    dirs.sort_by(|a, b| a["name"].as_str().unwrap_or("").to_lowercase().cmp(&b["name"].as_str().unwrap_or("").to_lowercase()));
    let mut roots = vec![];
    if cfg!(windows) {
        for l in b'A'..=b'Z' {
            let p = format!("{}:\\", l as char);
            if Path::new(&p).is_dir() {
                roots.push(p);
            }
        }
    } else {
        roots.push("/".to_string());
    }
    let is_repo = dir.join(".git").exists();
    Ok(json!({
        "path": dir.to_string_lossy(),
        "parent": dir.parent().map(|p| p.to_string_lossy().to_string()),
        "dirs": dirs,
        "roots": roots,
        "places": quick_places(&home),
        "home": home.to_string_lossy(),
        "is_repo": is_repo,
    }))
}

fn browse_search(query: &str, base: Option<&str>) -> Value {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return json!({ "items": [] });
    }
    let home = crate::util::home_dir();
    let mut roots: Vec<(PathBuf, usize)> = vec![];
    if let Some(b) = base.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(b);
        if p.is_dir() {
            roots.push((p, 2));
        }
    }
    for name in ["Development", "Projects", "Code", "Repos", "dev", "workspace", "GitHub", "src", "Documents", "Desktop"] {
        let p = home.join(name);
        if p.is_dir() {
            roots.push((p, 2));
        }
    }
    roots.push((home.clone(), 1));

    let skip = [
        "node_modules",
        "target",
        "dist",
        "build",
        "appdata",
        "__pycache__",
        "venv",
        ".venv",
        "vendor",
        "library",
        "windows",
        "program files",
        "program files (x86)",
    ];
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut hits: Vec<(i32, String, Value)> = vec![];
    let mut visited = 0usize;
    let started = std::time::Instant::now();

    fn walk(
        dir: &Path,
        depth: usize,
        q: &str,
        skip: &[&str],
        seen: &mut std::collections::HashSet<String>,
        hits: &mut Vec<(i32, String, Value)>,
        visited: &mut usize,
        started: std::time::Instant,
    ) {
        if *visited >= 2400 || started.elapsed() > Duration::from_millis(180) {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for ent in rd.flatten() {
            if *visited >= 2400 || started.elapsed() > Duration::from_millis(180) {
                break;
            }
            let Ok(ft) = ent.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            let nl = name.to_lowercase();
            if name.starts_with('.') || name.starts_with('$') || skip.iter().any(|s| *s == nl) {
                continue;
            }
            *visited += 1;
            let p = ent.path();
            let ps = p.to_string_lossy().to_string();
            let norm = ps.replace('\\', "/").to_lowercase();
            if !seen.insert(norm.clone()) {
                continue;
            }
            let is_repo = p.join(".git").exists();
            let mut score = 0;
            if nl == q {
                score = 120;
            } else if nl.starts_with(q) {
                score = 95;
            } else if nl.contains(q) {
                score = 70;
            } else if norm.contains(q) {
                score = 30;
            }
            if score > 0 {
                if is_repo {
                    score += 18;
                }
                hits.push((
                    score,
                    nl.clone(),
                    json!({
                        "name": name,
                        "path": ps,
                        "is_repo": is_repo,
                    }),
                ));
            }
            // Don't recurse inside git repos during quick folder search; repos themselves are the targets.
            if depth > 1 && !is_repo {
                walk(&p, depth - 1, q, skip, seen, hits, visited, started);
            }
        }
    }

    for (root, depth) in roots {
        walk(&root, depth, &q, &skip, &mut seen, &mut hits, &mut visited, started);
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    hits.truncate(28);
    let items: Vec<Value> = hits.into_iter().map(|(_, _, v)| v).collect();
    json!({ "items": items })
}

fn browse_native_dialog(initial: &str) -> Result<Value, String> {
    let init_dir = if !initial.trim().is_empty() && Path::new(initial.trim()).is_dir() {
        initial.trim().to_string()
    } else {
        crate::util::home_dir().to_string_lossy().to_string()
    };
    #[cfg(windows)]
    {
        // Uses the modern native Windows Explorer IFileOpenDialog (FOS_PICKFOLDERS),
        // parented to the foreground Keystone window so it always opens in front.
        let script = r#"
$code = @'
using System;
using System.Runtime.InteropServices;
public static class KeystoneFolderDlg {
  [ComImport, Guid("DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7")] class FileOpenDialog {}
  [ComImport, Guid("42f85136-db7e-439c-85f1-e4075d135fc8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
  interface IFileOpenDialog {
    [PreserveSig] int Show(IntPtr parent);
    void SetFileTypes(); void SetFileTypeIndex(); void GetFileTypeIndex(); void Advise(); void Unadvise();
    void SetOptions(uint fos); void GetOptions(out uint fos);
    void SetDefaultFolder(IShellItem psi); void SetFolder(IShellItem psi); void GetFolder();
    void GetCurrentSelection(); void SetFileName(); void GetFileName();
    void SetTitle([MarshalAs(UnmanagedType.LPWStr)] string title);
    void SetOkButtonLabel([MarshalAs(UnmanagedType.LPWStr)] string text);
    void SetFileNameLabel();
    void GetResult(out IShellItem ppsi);
  }
  [ComImport, Guid("43826D1E-E718-42EE-BC55-A1E261C37BFE"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
  interface IShellItem {
    void BindToHandler(); void GetParent();
    void GetDisplayName(uint sigdnName, [MarshalAs(UnmanagedType.LPWStr)] out string ppszName);
  }
  [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
  static extern int SHCreateItemFromParsingName(string path, IntPtr pbc, ref Guid riid, out IShellItem ppv);
  [DllImport("user32.dll")]
  static extern IntPtr GetForegroundWindow();
  public static string Pick(string initialDir) {
    var dlg = (IFileOpenDialog)new FileOpenDialog();
    uint opts; dlg.GetOptions(out opts);
    dlg.SetOptions(opts | 0x20u | 0x40u | 0x1000u);
    dlg.SetTitle("Choose a project folder");
    dlg.SetOkButtonLabel("Select Folder");
    if (!string.IsNullOrEmpty(initialDir)) {
      Guid g = typeof(IShellItem).GUID; IShellItem item;
      if (SHCreateItemFromParsingName(initialDir, IntPtr.Zero, ref g, out item) == 0 && item != null) dlg.SetFolder(item);
    }
    int hr = dlg.Show(GetForegroundWindow());
    if (hr != 0) return "";
    IShellItem res; dlg.GetResult(out res);
    string path; res.GetDisplayName(0x80058000u, out path);
    return path ?? "";
  }
}
'@
Add-Type -TypeDefinition $code
$picked = [KeystoneFolderDlg]::Pick($env:KEYSTONE_INIT_DIR)
if ($picked) { [Console]::Out.Write($picked) }
"#;
        let out = crate::util::command(Path::new("powershell.exe"))
            .args(["-STA", "-NoProfile", "-NonInteractive", "-Command", script])
            .env("KEYSTONE_INIT_DIR", &init_dir)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("Couldn't open folder picker: {}", e))?;
        let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if picked.is_empty() {
            return Ok(json!({ "cancelled": true }));
        }
        return Ok(json!({ "path": picked }));
    }
    #[cfg(target_os = "macos")]
    {
        let out = crate::util::command(Path::new("osascript"))
            .args(["-e", "POSIX path of (choose folder with prompt \"Choose a project folder\")"])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("Couldn't open Finder picker: {}", e))?;
        if !out.status.success() {
            return Ok(json!({ "cancelled": true }));
        }
        let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Ok(if picked.is_empty() { json!({ "cancelled": true }) } else { json!({ "path": picked }) });
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if let Some(zenity) = crate::util::find_tool("zenity") {
            let out = crate::util::command(&zenity)
                .args(["--file-selection", "--directory", "--title=Choose a project folder"])
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| format!("Couldn't open folder picker: {}", e))?;
            let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(if picked.is_empty() { json!({ "cancelled": true }) } else { json!({ "path": picked }) });
        }
        Err("System folder picker isn't available on this desktop environment.".into())
    }
}

const DEFAULT_GITIGNORE: &str = "\
# Secrets
.env
.env.*
!.env.example
!.env.sample

# Dependencies & build output
node_modules/
dist/
build/
target/

# OS & logs
.DS_Store
Thumbs.db
*.log
";

fn validate_project_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("Enter a project name.".into());
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err("Project name must be a single folder name without slashes.".into());
    }
    if name.ends_with('.') || name.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')) {
        return Err("Project name contains characters not allowed in folder names.".into());
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    ) {
        return Err(format!("'{}' is a reserved system folder name.", name));
    }
    Ok(name.to_string())
}

fn create_project_dir(parent: &str, raw_name: &str, git_init: bool, readme: bool, gitignore: bool) -> Result<PathBuf, String> {
    let name = validate_project_name(raw_name)?;
    let parent_dir = if parent.trim().is_empty() {
        crate::util::home_dir()
    } else {
        PathBuf::from(parent.trim())
    };
    if !parent_dir.is_dir() {
        return Err(format!("Parent folder not found: {}", parent_dir.display()));
    }
    let target = parent_dir.join(&name);
    if target.exists() {
        return Err(format!("A folder or file named '{}' already exists in {}.", name, parent_dir.display()));
    }
    std::fs::create_dir(&target).map_err(|e| format!("Could not create folder: {}", e))?;
    if readme {
        let _ = std::fs::write(target.join("README.md"), format!("# {}\n", name));
    }
    if gitignore {
        let _ = std::fs::write(target.join(".gitignore"), DEFAULT_GITIGNORE);
    }
    if git_init {
        let _ = git::init_repo(&target);
    }
    Ok(target)
}

fn limits(eng: &Engine) -> Value {
    crate::limits::snapshot(eng)
}

fn public_settings(eng: &Engine) -> Value {
    let mut m = eng.store.all_settings();
    m.retain(|k, _| !k.starts_with("limits.") && !k.starts_with("audit.") && !k.starts_with("models.cache.") && !voice::is_secret_key(k));
    // Redact any embedded custom MCP header/env secrets inside `mcp.servers` JSON.
    if let Some(Value::String(raw_mcp)) = m.get("mcp.servers").cloned() {
        if let Ok(mut list) = serde_json::from_str::<Vec<Value>>(&raw_mcp) {
            for item in &mut list {
                if let Some(hdrs) = item.get_mut("headers").and_then(|x| x.as_object_mut()) {
                    for (_, v) in hdrs.iter_mut() {
                        *v = Value::String("[REDACTED]".into());
                    }
                }
                if let Some(envs) = item.get_mut("env").and_then(|x| x.as_object_mut()) {
                    for (ek, v) in envs.iter_mut() {
                        let up = ek.to_ascii_uppercase();
                        if up.contains("KEY") || up.contains("TOKEN") || up.contains("SECRET") || up.contains("AUTH") || up.contains("PASS") || up.contains("HEADER") {
                            *v = Value::String("[REDACTED]".into());
                        }
                    }
                }
            }
            if let Ok(clean) = serde_json::to_string(&list) {
                m.insert("mcp.servers".into(), Value::String(clean));
            }
        }
    }
    Value::Object(m)
}

fn security_status_json(eng: &Engine) -> Value {
    let trust_enforced = eng.setting_bool("security.workspace_trust", true);
    let trusted: Vec<String> = crate::security::list_trusted_workspaces(&eng.store).into_iter().collect();
    let pins: Vec<Value> = crate::security::list_mcp_pins(&eng.store)
        .into_values()
        .map(|p| json!(p))
        .collect();
    let projects_trust: Vec<Value> = eng
        .store
        .list_projects()
        .into_iter()
        .map(|p| {
            let trusted_flag = crate::security::is_workspace_trusted(&eng.store, Path::new(&p.path));
            json!({
                "id": p.id,
                "name": p.name,
                "path": p.path,
                "trusted": trusted_flag,
            })
        })
        .collect();
    json!({
        "workspace_trust_enforced": trust_enforced,
        "trusted_workspaces": trusted,
        "projects": projects_trust,
        "mcp_pins": pins,
        "dpapi_active": cfg!(windows),
        "api_auth_active": true,
        "kill_switch_hotkey": "Ctrl+Alt+Esc",
    })
}

fn resolve_git_dir(eng: &Engine, project_id: &str, thread_id: Option<&str>) -> Option<String> {
    if let Some(tid) = thread_id.filter(|s| !s.is_empty()) {
        if let Some(t) = eng.store.get_thread(tid) {
            if !t.worktree_path.is_empty() && Path::new(&t.worktree_path).is_dir() {
                return Some(t.worktree_path);
            }
        }
    }
    eng.store.get_project(project_id).map(|p| p.path)
}

fn api(eng: &Arc<Engine>, method: &Method, path: &str, q: &Query, body: &Value, range_hdr: Option<&str>) -> Resp {
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    let bs = |k: &str| body.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    match (method, seg.as_slice()) {
        (Method::Get, ["state"]) => ok(json!({
            "version": crate::VERSION,
            "seats": eng.seats(false),
            "projects": eng.store.list_projects(),
            "settings": public_settings(eng),
            "running": eng.hub.running_ids(),
            "data_dir": eng.data_dir.to_string_lossy(),
            "limits": limits(eng),
            "setup": eng.setup.all(),
            "voice": voice::status(eng),
            "power": eng.power.snapshot(eng),
            "computer": eng.computer.status(eng),
            "openrouter": openrouter::status(eng),
            "updates": eng.updater.snapshot(eng),
            "approvals": eng.approvals.list_pending(None),
            "permissions": approvals::snapshot(&eng.store),
            "security": security_status_json(eng),
        })),
        (Method::Post, ["auth", "cookie"]) => {
            let cookie = format!("ks_session={}; HttpOnly; SameSite=Strict; Path=/api/", eng.auth.admin_token);
            Resp {
                status: 200,
                ctype: "application/json",
                body: json!({ "ok": true }).to_string().into_bytes(),
                cache: false,
                extra: vec![("Set-Cookie", cookie)],
            }
        }
        (Method::Get, ["security", "status"]) => ok(security_status_json(eng)),
        (Method::Post, ["security", "scan"]) => {
            let pid = bs("project_id");
            let mode = {
                let m = bs("mode");
                if m.trim().is_empty() { "full".to_string() } else { m }
            };
            let run_ext = body.get("run_external").and_then(|x| x.as_bool()).unwrap_or(false);
            let root = if !pid.is_empty() {
                match eng.store.get_project(&pid) {
                    Some(p) => PathBuf::from(p.path),
                    None => return fail(404, "Project not found"),
                }
            } else {
                return fail(400, "project_id is required");
            };
            let mut rep = json!(crate::security::scan_repo(&root, &mode, run_ext));
            if let Some(obj) = rep.as_object_mut() {
                obj.insert("trusted".into(), json!(crate::security::is_workspace_trusted(&eng.store, &root)));
            }
            ok(rep)
        }
        (Method::Post, ["security", "trust"]) => {
            let trusted = body.get("trusted").and_then(|x| x.as_bool()).unwrap_or(true);
            let pid = bs("project_id");
            let path_opt = if !pid.is_empty() {
                eng.store.get_project(&pid).map(|p| PathBuf::from(p.path))
            } else {
                let raw = bs("path");
                if raw.trim().is_empty() { None } else { Some(PathBuf::from(raw)) }
            };
            let Some(root) = path_opt else {
                return fail(400, "Provide project_id or path");
            };
            let res = if trusted {
                crate::security::trust_workspace(&eng.store, &root)
            } else {
                crate::security::untrust_workspace(&eng.store, &root)
            };
            from_res(res.map(|_| security_status_json(eng)))
        }
        (Method::Post, ["security", "mcp-pins", "approve"]) => {
            let srv = bs("server");
            let sha = body.get("sha256").and_then(|x| x.as_str());
            from_res(crate::security::approve_mcp_pin(&eng.store, &srv, sha).map(|_| security_status_json(eng)))
        }
        (Method::Delete, ["security", "mcp-pins", server_name]) => {
            from_res(crate::security::remove_mcp_pin(&eng.store, server_name).map(|_| security_status_json(eng)))
        }
        (Method::Get, ["seats"]) => ok(json!({ "seats": eng.seats(q.get("refresh").is_some()), "limits": limits(eng), "setup": eng.setup.all() })),
        (Method::Get, ["limits"]) => ok(crate::limits::snapshot(eng)),
        (Method::Post, ["limits", "refresh"]) => {
            let probe_claude = body.get("claude").and_then(|x| x.as_bool()).unwrap_or(false);
            ok(crate::limits::refresh(eng, probe_claude))
        }
        // Install or remove a seat's CLI. The body names a seat and nothing else; the command is fixed.
        (Method::Post, ["seats", id, action @ ("install" | "uninstall")]) => match crate::setup::start(eng, id, action) {
            Ok(job) => ok(json!({ "job": job })),
            Err(e) => fail(400, e),
        },
        // ---- setup steps that need a terminal ----
        // The body names a seat and a step; `setup::terminal_command` decides what runs.
        (Method::Post, ["seats", id, "term"]) => {
            let n = |k: &str, d: u64| body.get(k).and_then(|x| x.as_u64()).unwrap_or(d) as u16;
            match crate::setup::open_terminal(eng, id, &bs("action"), &bs("model"), n("cols", 100), n("rows", 28)) {
                Ok(s) => ok(json!({ "session": s.info() })),
                Err(e) => fail(400, e),
            }
        }
        (Method::Post, ["seats", "ollama", "start"]) => match crate::setup::start_ollama(eng) {
            Ok(()) => ok(json!({ "seats": eng.seats(true) })),
            Err(e) => fail(400, e),
        },
        // Ask one CLI again whether it is signed in (the setup dialog polls this while a sign-in runs).
        (Method::Get, ["seats", id, "auth"]) => match eng.recheck_auth(id) {
            Some(seat) => ok(json!({ "seat": seat })),
            None => fail(404, "No such seat"),
        },
        (Method::Get, ["term", id, "read"]) => match eng.terms.get(id) {
            Some(s) => ok(s.read(q.int("after", 0).max(0) as u64, Duration::from_secs(if q.get("wait").is_some() { 20 } else { 0 }))),
            None => fail(404, "That terminal has closed"),
        },
        (Method::Post, ["term", id, "write"]) => match eng.terms.get(id) {
            Some(s) => match s.write(bs("data").as_bytes()) {
                Ok(()) => ok(json!({ "ok": true })),
                Err(e) => fail(400, e),
            },
            None => fail(404, "That terminal has closed"),
        },
        (Method::Post, ["term", id, "resize"]) => {
            if let Some(s) = eng.terms.get(id) {
                s.resize(body.get("cols").and_then(|x| x.as_u64()).unwrap_or(100) as u16, body.get("rows").and_then(|x| x.as_u64()).unwrap_or(28) as u16);
            }
            ok(json!({ "ok": true }))
        }
        (Method::Post, ["term", id, "close"]) => {
            eng.terms.close(id);
            ok(json!({ "ok": true }))
        }
        // Hide a seat from pickers without touching the CLI, or bring it back.
        (Method::Post, ["seats", id, flag @ ("hide" | "show")]) => {
            if !eng.seats(false).iter().any(|s| s.id == *id && s.kind != "tool") {
                return fail(404, "No such seat");
            }
            let _ = eng.store.set_setting(&format!("seat.{}.hidden", id), if *flag == "hide" { "1" } else { "0" });
            ok(json!({ "seats": eng.seats(true) }))
        }

        // ---- projects ----
        (Method::Get, ["projects"]) => ok(json!(eng.store.list_projects())),
        (Method::Get, ["projects", "known"]) => {
            let have: Vec<String> = eng.store.list_projects().into_iter().map(|p| p.path.to_lowercase()).collect();
            let list: Vec<Value> = audit::known_projects(eng).into_iter().filter(|p| !have.contains(&p["path"].as_str().unwrap_or("").to_lowercase())).collect();
            ok(json!(list))
        }
        (Method::Post, ["projects"]) => match eng.store.add_project(&bs("path")) {
            Ok(p) => {
                let trusted = crate::security::is_workspace_trusted(&eng.store, Path::new(&p.path));
                let trust_findings = if trusted {
                    vec![]
                } else {
                    crate::security::audit_untrusted_repo(Path::new(&p.path))
                };
                let mut v = json!(p);
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("trusted".into(), json!(trusted));
                    obj.insert("trust_findings".into(), json!(trust_findings));
                }
                ok(v)
            }
            Err(e) => fail(400, e),
        },
        (Method::Post, ["projects", "create"]) => {
            let parent = bs("parent");
            let name = bs("name");
            let git_init = body.get("git_init").and_then(|x| x.as_bool()).unwrap_or(true);
            let readme = body.get("readme").and_then(|x| x.as_bool()).unwrap_or(true);
            let gitignore = body.get("gitignore").and_then(|x| x.as_bool()).unwrap_or(true);
            match create_project_dir(&parent, &name, git_init, readme, gitignore) {
                Ok(dir) => {
                    // User explicitly created a fresh folder themselves -> auto-trust it.
                    let _ = crate::security::trust_workspace(&eng.store, &dir);
                    from_res(eng.store.add_project(&dir.to_string_lossy()).map(|p| json!(p)))
                }
                Err(msg) => fail(400, msg),
            }
        }
        (Method::Patch, ["projects", id]) => {
            if let Some(pinned) = body.get("pinned").and_then(|x| x.as_bool()) {
                from_res(eng.store.set_project_pinned(id, pinned).map(|p| json!(p)))
            } else {
                match eng.store.get_project(id) {
                    Some(p) => ok(json!(p)),
                    None => fail(404, "Project not found"),
                }
            }
        }
        (Method::Delete, ["projects", id]) => {
            for t in eng.store.list_threads(id) {
                runner::cancel(eng, &t.id);
                eng.hub.forget(&t.id);
            }
            from_res(eng.store.remove_project(id).map(|_| json!({ "ok": true })))
        }
        (Method::Get, ["projects", id, "threads"]) => {
            eng.store.touch_project(id);
            ok(json!(eng.store.list_threads(id).iter().map(|t| thread_json(eng, t)).collect::<Vec<_>>()))
        }
        (Method::Post, ["projects", id, "term"]) => match eng.store.get_project(id) {
            Some(p) => {
                let cols = body.get("cols").and_then(|x| x.as_u64()).unwrap_or(110) as u16;
                let rows = body.get("rows").and_then(|x| x.as_u64()).unwrap_or(18) as u16;
                let cwd_req = bs("cwd");
                let cwd = if !cwd_req.is_empty() {
                    let proj_root = Path::new(&p.path);
                    let in_proj = crate::security::resolve_contained_path(proj_root, &cwd_req, false)
                        .ok()
                        .filter(|d| d.is_dir());
                    let in_wt = eng.store.list_threads(id).into_iter().find_map(|t| {
                        if t.worktree_path.is_empty() {
                            None
                        } else {
                            crate::security::resolve_contained_path(Path::new(&t.worktree_path), &cwd_req, false)
                                .ok()
                                .filter(|d| d.is_dir())
                        }
                    });
                    match in_proj.or(in_wt) {
                        Some(safe_dir) => safe_dir,
                        None => return fail(403, "Terminal cwd must stay inside the project workspace or its worktrees."),
                    }
                } else {
                    PathBuf::from(&p.path)
                };
                match eng.terms.spawn_shell(id, &cwd, cols, rows) {
                    Ok(s) => ok(json!({ "session": s.info(), "cwd": cwd.to_string_lossy() })),
                    Err(e) => fail(400, e),
                }
            }
            None => fail(404, "Project not found"),
        },

        // ---- threads ----
        (Method::Get, ["threads"]) => ok(json!(eng.store.list_all_threads().iter().map(|t| thread_json(eng, t)).collect::<Vec<_>>())),
        (Method::Post, ["threads"]) => {
            let project_id = bs("project_id");
            let proj = if project_id.is_empty() {
                None
            } else {
                let Some(p) = eng.store.get_project(&project_id) else {
                    return fail(404, "Project not found");
                };
                Some(p)
            };
            let seat = if bs("seat").is_empty() { "claude".to_string() } else { bs("seat") };
            let model = if bs("model").is_empty() { "auto".to_string() } else { bs("model") };
            let effort = tiering::normalize_effort(&bs("effort"));
            let mode = if bs("mode").is_empty() {
                approvals::default_mode(&eng.store).to_string()
            } else {
                approvals::normalize_mode(&bs("mode")).to_string()
            };
            let wt_branch = bs("worktree_branch");
            let wt_base = bs("worktree_base");
            let mut wt_path = bs("worktree_path");
            if !wt_branch.is_empty() && wt_path.is_empty() {
                let Some(p) = proj.as_ref() else {
                    return fail(400, "Choose a workspace before creating a git worktree thread.");
                };
                let pol = guardrails::EffectivePolicy::resolve(&eng.store, Some(&project_id));
                match git::worktree_create(&p.path, &wt_branch, &wt_base, pol.no_agent_branches) {
                    Ok(v) => wt_path = v["path"].as_str().unwrap_or("").to_string(),
                    Err(e) => return fail(400, e),
                }
            }
            let title = if !wt_branch.is_empty() { wt_branch.clone() } else { bs("title") };
            from_res(eng.store.create_thread(&project_id, &seat, &model, &mode, "", "", &title).map(|mut t| {
                let mut dirty = false;
                if !effort.is_empty() {
                    t.effort = effort;
                    dirty = true;
                }
                if !wt_path.is_empty() {
                    t.worktree_path = wt_path;
                    t.worktree_branch = wt_branch;
                    dirty = true;
                }
                if dirty {
                    let _ = eng.store.save_thread(&t);
                }
                thread_json(eng, &t)
            }))
        }
        (Method::Get, ["threads", id]) => match eng.store.get_thread(id) {
            Some(t) => ok(thread_json(eng, &t)),
            None => fail(404, "Thread not found"),
        },
        (Method::Patch, ["threads", id]) => {
            let Some(mut t) = eng.store.get_thread(id) else { return fail(404, "Thread not found") };
            if let Some(v) = body.get("title").and_then(|x| x.as_str()) {
                t.title = v.chars().take(120).collect();
            }
            if let Some(v) = body.get("pinned").and_then(|x| x.as_bool()) {
                t.pinned = v;
            }
            if let Some(v) = body.get("model").and_then(|x| x.as_str()) {
                t.model = v.to_string();
            }
            if let Some(v) = body.get("effort").and_then(|x| x.as_str()) {
                t.effort = tiering::normalize_effort(v);
            }
            if let Some(v) = body.get("mode").and_then(|x| x.as_str()) {
                let norm = approvals::normalize_mode(v);
                if t.mode != norm {
                    eng.approvals.clear_thread_grants(&t.id);
                    t.mode = norm.to_string();
                }
            }
            if let Some(pid) = body.get("project_id").and_then(|x| x.as_str()) {
                if t.project_id != pid {
                    if eng.hub.is_running(&t.id) {
                        return fail(409, "Stop the active turn before changing workspace.");
                    }
                    let (target_name, target_path) = if pid.is_empty() {
                        ("No workspace".to_string(), eng.data_dir.join("scratch").to_string_lossy().to_string())
                    } else {
                        let Some(p) = eng.store.get_project(pid) else {
                            return fail(404, "Project not found");
                        };
                        (p.name, p.path)
                    };
                    t.project_id = pid.to_string();
                    t.worktree_path.clear();
                    t.worktree_branch.clear();
                    if !pid.is_empty() {
                        eng.store.migrate_thread_memories_to_project(&t.id, pid);
                    }
                    if t.turns > 0 {
                        // Start a fresh CLI session in the new workspace cwd with a lossless continuity bridge.
                        t.cli_session.clear();
                        let bridge = runner::build_continuity_seed(&eng.store, &t, &target_path, "switching workspace");
                        if !bridge.trim().is_empty() {
                            t.seed = bridge;
                        }
                        let live = eng.hub.live(&eng.store, &t.id);
                        live.emit(
                            &eng.store,
                            &t.id,
                            "status",
                            json!({ "text": format!("Workspace set to {} (carrying full context & workspace inventory).", target_name) }),
                            true,
                        );
                    }
                }
            }
            if let Some(v) = body.get("seat").and_then(|x| x.as_str()) {
                if !v.is_empty() && t.seat != v {
                    if eng.hub.is_running(&t.id) {
                        return fail(409, "Stop the active turn before switching local agents.");
                    }
                    t.seat = v.to_string();
                    if t.turns > 0 {
                        // Start a fresh CLI session on the newly selected local seat with a lossless continuity bridge.
                        t.cli_session.clear();
                        t.last_model.clear();
                        if body.get("model").is_none() {
                            t.model = "auto".to_string();
                        }
                        let proj_path = if !t.worktree_path.is_empty() {
                            t.worktree_path.clone()
                        } else if !t.project_id.is_empty() {
                            eng.store.get_project(&t.project_id).map(|p| p.path).unwrap_or_default()
                        } else {
                            eng.data_dir.join("scratch").to_string_lossy().to_string()
                        };
                        let bridge = runner::build_continuity_seed(&eng.store, &t, &proj_path, "switching agent");
                        if !bridge.trim().is_empty() {
                            t.seed = bridge;
                        }
                        let seat_name = eng
                            .seats(false)
                            .into_iter()
                            .find(|s| s.id == t.seat)
                            .map(|s| s.name)
                            .unwrap_or_else(|| t.seat.clone());
                        let live = eng.hub.live(&eng.store, &t.id);
                        live.emit(
                            &eng.store,
                            &t.id,
                            "status",
                            json!({ "text": format!("Switched agent to {} (carrying full context & workspace inventory).", seat_name) }),
                            true,
                        );
                    }
                }
            }
            from_res(eng.store.save_thread(&t).map(|_| thread_json(eng, &t)))
        }
        (Method::Delete, ["threads", id]) => {
            runner::cancel(eng, id);
            eng.hub.forget(id);
            from_res(eng.store.delete_thread(id).map(|_| json!({ "ok": true })))
        }
        (Method::Get, ["threads", id, "events"]) => {
            let after = q.int("after", 0);
            let live = eng.hub.live(&eng.store, id);
            let events = if q.get("wait").is_some() {
                live.wait_events(&eng.store, id, after, Duration::from_secs(20))
            } else {
                live.events_after(&eng.store, id, after)
            };
            let thread = eng.store.get_thread(id).map(|t| thread_json(eng, &t)).unwrap_or(Value::Null);
            let queue = runner::queue_list(eng, id);
            let pending_approvals = eng.approvals.list_pending(Some(id));
            let prediction = if after == 0 && !eng.hub.is_running(id) {
                eng.predict.latest_cached_for(id, eng.store.max_seq(id))
            } else {
                None
            };
            ok(json!({
                "events": events,
                "thread": thread,
                "queue": queue,
                "approvals": pending_approvals,
                "prediction": prediction,
            }))
        }
        (Method::Post, ["threads", id, "predict"]) => {
            let active_file = bs("active_file");
            let force = body.get("force").and_then(|x| x.as_bool()).unwrap_or(false);
            from_res(predict::predict_for_thread(eng, id, &active_file, force).map(|p| json!({ "prediction": p })))
        }
        (Method::Get, ["predict", "status"]) => ok(predict::status(eng)),
        (Method::Post, ["predict", "feedback"]) => {
            let id = body.get("id").and_then(|x| x.as_i64()).unwrap_or(0);
            let outcome = bs("outcome");
            if id <= 0 {
                return ok(json!({ "ok": true }));
            }
            from_res(eng.store.update_prediction_outcome(id, &outcome).map(|_| json!({ "ok": true, "stats": eng.store.prediction_stats() })))
        }
        (Method::Post, ["predict", "reset"]) => from_res(eng.store.reset_prediction_stats().map(|_| json!({ "ok": true, "status": predict::status(eng) }))),
        (Method::Post, ["threads", id, "send"]) => {
            let attachments = body.get("attachments").and_then(|x| x.as_array()).cloned().unwrap_or_default();
            from_res(runner::send_with_attachments(eng, id, &bs("text"), false, attachments))
        }
        (Method::Post, ["threads", id, "btw"]) => {
            let seat = body.get("seat").and_then(|x| x.as_str());
            from_res(runner::run_btw(eng, Some(id), None, seat, &bs("question")))
        }
        (Method::Post, ["btw"]) => {
            let tid = body.get("thread_id").and_then(|x| x.as_str());
            let pid = body.get("project_id").and_then(|x| x.as_str());
            let seat = body.get("seat").and_then(|x| x.as_str());
            from_res(runner::run_btw(eng, tid, pid, seat, &bs("question")))
        }
        (Method::Get, ["slash", "commands"]) => {
            let proj = q.get("project").filter(|s| !s.is_empty()).and_then(|id| eng.store.get_project(id));
            ok(slash::describe_commands(&eng.data_dir, &eng.store, proj.as_ref()))
        }
        (Method::Post, ["slash", "schedule"]) => {
            let raw = bs("args");
            let pid = bs("project_id");
            let seat = bs("seat");
            let Some(parsed) = slash::parse_schedule_input(&raw) else {
                return ok(json!({ "parsed": false }));
            };
            if pid.is_empty() || eng.store.get_project(&pid).is_none() {
                return fail(400, "Select a workspace first to schedule a recurring automation.");
            }
            let payload = json!({
                "project_id": pid,
                "name": parsed.name,
                "prompt": parsed.prompt,
                "seat": if seat.is_empty() { "claude".to_string() } else { seat },
                "model": "auto",
                "mode": parsed.mode,
                "interval_mins": parsed.interval_mins,
                "enabled": true,
            });
            match workstation::create_or_update_automation(&eng.store, &payload, None) {
                Ok(auto) => ok(json!({ "parsed": true, "cadence": parsed.cadence_label, "automation": auto })),
                Err(e) => fail(400, e),
            }
        }
        // ---- Keystone Craft editable Style System (DESIGN.md) ----
        (Method::Get, ["design-system"]) => {
            let Some(proj) = q.get("project").filter(|s| !s.is_empty()).and_then(|id| eng.store.get_project(id)) else {
                return fail(400, "Choose a project to inspect its Style System.");
            };
            ok(design_system::inspect_project(Path::new(&proj.path), &proj.name))
        }
        (Method::Post, ["design-system", "scan"]) => {
            let Some(proj) = eng.store.get_project(&bs("project_id")) else {
                return fail(404, "Project not found");
            };
            let save = body.get("save").and_then(|x| x.as_bool()).unwrap_or(true);
            let path = body.get("path").and_then(|x| x.as_str());
            from_res(design_system::scan_and_optionally_save(Path::new(&proj.path), &proj.name, save, path))
        }
        (Method::Put, ["design-system"]) => {
            let Some(proj) = eng.store.get_project(&bs("project_id")) else {
                return fail(404, "Project not found");
            };
            let md = body.get("markdown").and_then(|x| x.as_str());
            let structured: Option<design_system::StyleSystem> = body
                .get("parsed")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let path = body.get("path").and_then(|x| x.as_str());
            from_res(design_system::save_project(Path::new(&proj.path), &proj.name, md, structured.as_ref(), path))
        }
        (Method::Post, ["threads", id, "voice-event"]) => from_res(voice::record_thread_voice_event(eng, id, body)),
        (Method::Get, ["threads", id, "queue"]) => ok(json!({ "items": runner::queue_list(eng, id) })),
        (Method::Post, ["threads", id, "queue"]) => {
            let attachments = body.get("attachments").and_then(|x| x.as_array()).cloned().unwrap_or_default();
            from_res(runner::queue_add(eng, id, &bs("text"), attachments))
        }
        (Method::Delete, ["threads", id, "queue", qid]) => ok(json!({ "items": runner::queue_remove(eng, id, qid) })),
        (Method::Post, ["threads", id, "steer"]) => {
            let attachments = body.get("attachments").and_then(|x| x.as_array()).cloned().unwrap_or_default();
            let qid = body.get("queue_id").and_then(|x| x.as_str()).map(str::to_string);
            from_res(runner::steer(eng, id, &bs("text"), attachments, qid.as_deref()))
        }
        (Method::Post, ["threads", id, "fork"]) => {
            let seq = body.get("seq").and_then(|x| x.as_i64()).unwrap_or(i64::MAX);
            let include_turn = body.get("include_turn").and_then(|x| x.as_bool()).unwrap_or(true);
            from_res(runner::fork_thread(eng, id, seq, include_turn))
        }
        (Method::Post, ["threads", id, "compact"]) => from_res(runner::compact(eng, id, &bs("focus"))),
        (Method::Post, ["threads", id, "handoff"]) => {
            if body.get("fork").and_then(|x| x.as_bool()).unwrap_or(false) {
                from_res(runner::send(eng, id, "", true))
            } else {
                from_res(runner::compact(eng, id, &bs("focus")))
            }
        }
        (Method::Get, ["threads", id, "staleness"]) => match eng.store.get_thread(id) {
            Some(t) => {
                let proj_path = if !t.worktree_path.is_empty() && Path::new(&t.worktree_path).is_dir() {
                    Some(t.worktree_path.clone())
                } else if !t.project_id.is_empty() {
                    eng.store.get_project(&t.project_id).map(|p| p.path)
                } else {
                    None
                };
                ok(json!(memory::evaluate_thread_staleness(&eng.store, &t, proj_path.as_deref())))
            }
            None => fail(404, "Thread not found"),
        },
        (Method::Post, ["threads", id, "cancel"]) => ok(json!({ "cancelled": runner::cancel(eng, id) })),

        // ---- smart tier ----
        (Method::Post, ["tier", "preview"]) => {
            let Some(seat) = eng.seat(&bs("seat")) else { return fail(404, "Unknown seat") };
            let (cur, ctx) = eng.store.get_thread(&bs("thread_id")).map(|t| (t.last_model, t.ctx_tokens)).unwrap_or_default();
            ok(json!(tiering::route(&eng.store, &seat, &bs("text"), &cur, ctx)))
        }

        // ---- audit ----
        (Method::Get, ["audit"]) => ok(audit::report(eng, q.int("days", 30), q.get("provider").unwrap_or("all"))),
        (Method::Post, ["audit", "scan"]) => ok(json!({ "started": audit::start_scan(eng) })),
        (Method::Get, ["audit", "status"]) => ok(json!(eng.audit.snapshot())),
        (Method::Get, ["prices"]) => ok(json!({
            "defaults": audit::default_prices(),
            "live_updated_at": pricing::live_updated_at(&eng.store),
            "live_count": pricing::load_live_catalog(&eng.store).len(),
        })),
        (Method::Post, ["prices", "refresh"]) => match pricing::refresh_live_prices(&eng.store) {
            Ok(mut v) => {
                let seats = eng.seats(true);
                v["seats"] = json!(seats);
                ok(v)
            }
            Err(e) => fail(502, e),
        },

        // ---- system power, background tray & wake-lock ----
        (Method::Get, ["power"]) => ok(eng.power.snapshot(eng)),
        (Method::Post, ["power"]) => {
            if let Some(m) = body.get("mode").and_then(|x| x.as_str()) {
                let norm = crate::power::AwakeMode::parse(m).as_str();
                let _ = eng.store.set_setting("power.keep_awake", norm);
            }
            if let Some(d) = body.get("keep_display").and_then(|x| x.as_bool()) {
                let _ = eng.store.set_setting("power.keep_display", if d { "true" } else { "false" });
            }
            if let Some(t) = body.get("tray_on_close").and_then(|x| x.as_bool()) {
                let _ = eng.store.set_setting("app.tray_on_close", if t { "true" } else { "false" });
            }
            ok(eng.power.snapshot(eng))
        }

        // ---- native Computer Use (desktop vision, UI Automation, mouse/keyboard/windows) ----
        (Method::Get, ["computer", "status"]) => ok(eng.computer.status(eng)),
        (Method::Post, ["computer", "pause"]) => {
            let next = body
                .get("paused")
                .and_then(|x| x.as_bool())
                .unwrap_or(!eng.computer.is_paused());
            eng.computer.set_paused(next);
            ok(eng.computer.status(eng))
        }
        (Method::Post, ["computer", "action"]) => {
            let action = bs("action");
            let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
            let inc_b64 = body.get("include_base64").and_then(|x| x.as_bool()).unwrap_or(true);
            from_res(computer::dispatch(eng, &action, &params, inc_b64))
        }
        (Method::Get, ["computer", "shot", name]) => match computer::read_shot_file(&eng.data_dir, name) {
            Ok((bytes, ctype)) => Resp {
                status: 200,
                ctype,
                body: bytes,
                cache: true,
                extra: vec![],
            },
            Err(e) => fail(404, e),
        },

        // ---- OpenRouter configuration, model search & connection check ----
        (Method::Get, ["openrouter", "status"]) => ok(openrouter::status(eng)),
        (Method::Put, ["openrouter", "config"]) => from_res(openrouter::update_config(eng, body)),
        (Method::Post, ["openrouter", "test"]) => from_res(openrouter::test_connection(eng)),
        (Method::Get, ["openrouter", "models"]) => {
            ok(openrouter::search_catalog(&eng.store, q.get("q").unwrap_or(""), q.int("limit", 40) as usize))
        }

        // ---- memory v2 + reflection / dreaming ----
        (Method::Get, ["memories"]) => {
            let _ = eng.store.expire_working_memories();
            let scope = q.get("scope").filter(|s| !s.is_empty());
            let include_archived = q.get("include_archived").map(|v| v == "1" || v == "true").unwrap_or(false);
            let kind_filter = q.get("kind").unwrap_or("").trim().to_lowercase();
            let stale_only = q.get("stale_only").map(|v| v == "1" || v == "true").unwrap_or(false);
            let raw_list = match q.get("q").filter(|s| !s.trim().is_empty()) {
                Some(text) => eng.store.search_memories(&memory::fts_query(text), scope, 60),
                None => eng.store.list_memories_filtered(scope, include_archived),
            };
            let projects: std::collections::HashMap<String, String> = eng
                .store
                .list_projects()
                .into_iter()
                .map(|p| (p.id, p.path))
                .collect();
            let threads_map: std::collections::HashMap<String, String> = eng
                .store
                .list_all_threads()
                .into_iter()
                .map(|t| (t.id, t.title))
                .collect();
            let mut out = vec![];
            for m in raw_list {
                if !kind_filter.is_empty() && !m.kind.eq_ignore_ascii_case(&kind_filter) {
                    continue;
                }
                let proj_path = projects.get(&m.scope).map(|s| s.as_str());
                let mut enriched = memory::memory_with_freshness_json(&m, proj_path);
                if let Some(tid) = memory::thread_id_from_scope(&m.scope) {
                    let lbl = threads_map
                        .get(tid)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(|s| {
                            let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
                            if one_line.chars().count() > 44 {
                                format!("{}…", one_line.chars().take(43).collect::<String>())
                            } else {
                                one_line
                            }
                        })
                        .unwrap_or_else(|| tid.to_string());
                    if let Some(obj) = enriched.as_object_mut() {
                        obj.insert("scope_label".into(), Value::String(lbl));
                    }
                }
                if stale_only {
                    let st = enriched.get("freshness").and_then(|f| f.get("state")).and_then(|x| x.as_str()).unwrap_or("");
                    if !matches!(st, "stale" | "missing_files" | "aging" | "expired") {
                        continue;
                    }
                }
                out.push(enriched);
            }
            ok(Value::Array(out))
        }
        (Method::Post, ["memories"]) => {
            if bs("title").trim().is_empty() || bs("body").trim().is_empty() {
                return fail(400, "A note needs a title and some text.");
            }
            if memory::looks_like_secret(&bs("title")) || memory::looks_like_secret(&bs("body")) {
                return fail(400, "Refused to save note containing secret/token material.");
            }
            let scope = if bs("scope").is_empty() { "global".to_string() } else { bs("scope") };
            let kind = if bs("kind").is_empty() { "note".to_string() } else { bs("kind") };
            let proj_path = if scope != "global" { eng.store.get_project(&scope).map(|p| p.path) } else { None };
            let git_sha = proj_path.as_deref().and_then(git::head_info).map(|(sha, _)| sha).unwrap_or_default();
            let ttl_days = body.get("ttl_days").and_then(|x| x.as_i64()).unwrap_or(0);
            let expires_at = if ttl_days > 0 {
                crate::util::now_ms() + ttl_days.min(365) * 86_400_000
            } else {
                body.get("expires_at").and_then(|x| x.as_i64()).unwrap_or(0)
            };
            let title_clean = bs("title").trim().to_string();
            let body_clean = bs("body").trim().to_string();
            if memory::looks_like_secret(&title_clean) || memory::looks_like_secret(&body_clean) {
                return fail(400, "Refused to save memory containing secret or API token material.");
            }
            let input = crate::store::MemoryInput {
                scope,
                kind,
                title: title_clean,
                body: body_clean,
                tags: bs("tags").trim().to_string(),
                pinned: body.get("pinned").and_then(|x| x.as_bool()).unwrap_or(false),
                files: bs("files"),
                git_sha,
                confidence: Some(1.0),
                expires_at,
                source_thread: bs("source_thread"),
            };
            let dedup = body.get("dedup").and_then(|x| x.as_bool()).unwrap_or(false);
            let res = if dedup {
                memory::upsert_dedup(&eng.store, &input).map(|(m, _)| memory::memory_with_freshness_json(&m, proj_path.as_deref()))
            } else {
                eng.store.add_memory_full(&input).map(|m| memory::memory_with_freshness_json(&m, proj_path.as_deref()))
            };
            from_res(res)
        }
        (Method::Get, ["memories", "dream", "status"]) => {
            let scope = q.get("scope").filter(|s| !s.is_empty());
            let reflections = eng.store.list_reflections(scope, 12);
            ok(json!({
                "status": eng.dream.snapshot(),
                "reflections": reflections,
            }))
        }
        (Method::Post, ["memories", "dream", "run"]) => {
            let scope = if bs("scope").is_empty() { "global".to_string() } else { bs("scope") };
            let hygiene_only = body.get("hygiene_only").and_then(|x| x.as_bool()).unwrap_or(false);
            if hygiene_only {
                from_res(dream::run_hygiene_now(eng, &scope, "manual").map(|r| json!({ "run": r, "status": eng.dream.snapshot() })))
            } else {
                from_res(dream::start_dream_async(eng, scope, "manual".into(), false))
            }
        }
        (Method::Get, ["memories", "reflections"]) => {
            let scope = q.get("scope").filter(|s| !s.is_empty());
            let limit = q.int("limit", 15).clamp(1, 50);
            ok(json!(eng.store.list_reflections(scope, limit)))
        }
        (Method::Put, ["memories", id]) => {
            let Ok(id) = id.parse::<i64>() else { return fail(400, "bad id") };
            let Some(existing) = eng.store.get_memory(id) else { return fail(404, "Note not found") };
            let scope = if bs("scope").is_empty() { existing.scope.clone() } else { bs("scope") };
            let kind = if bs("kind").is_empty() { existing.kind.clone() } else { bs("kind") };
            let proj_path = if scope != "global" { eng.store.get_project(&scope).map(|p| p.path) } else { None };
            let git_sha = proj_path.as_deref().and_then(git::head_info).map(|(sha, _)| sha).unwrap_or_default();
            let ttl_days = body.get("ttl_days").and_then(|x| x.as_i64()).unwrap_or(0);
            let expires_at = if ttl_days > 0 {
                crate::util::now_ms() + ttl_days.min(365) * 86_400_000
            } else {
                body.get("expires_at").and_then(|x| x.as_i64()).unwrap_or(existing.expires_at)
            };
            let title_clean = bs("title").trim().to_string();
            let body_clean = bs("body").trim().to_string();
            if memory::looks_like_secret(&title_clean) || memory::looks_like_secret(&body_clean) {
                return fail(400, "Refused to save memory containing secret or API token material.");
            }
            let input = crate::store::MemoryInput {
                scope,
                kind,
                title: title_clean,
                body: body_clean,
                tags: bs("tags").trim().to_string(),
                pinned: body.get("pinned").and_then(|x| x.as_bool()).unwrap_or(existing.pinned),
                files: if body.get("files").is_some() { bs("files") } else { existing.files },
                git_sha,
                confidence: Some(1.0),
                expires_at,
                source_thread: existing.source_thread,
            };
            from_res(eng.store.update_memory_full(id, &input).map(|m| memory::memory_with_freshness_json(&m, proj_path.as_deref())))
        }
        (Method::Post, ["memories", id, "pin"]) => {
            let Ok(id) = id.parse::<i64>() else { return fail(400, "bad id") };
            let pinned = body.get("pinned").and_then(|x| x.as_bool()).unwrap_or(true);
            from_res(eng.store.set_memory_pinned(id, pinned).map(|m| {
                let p = if m.scope != "global" { eng.store.get_project(&m.scope).map(|x| x.path) } else { None };
                memory::memory_with_freshness_json(&m, p.as_deref())
            }))
        }
        (Method::Post, ["memories", id, "verify"]) => {
            let Ok(id) = id.parse::<i64>() else { return fail(400, "bad id") };
            let Some(existing) = eng.store.get_memory(id) else { return fail(404, "Note not found") };
            let p = if existing.scope != "global" { eng.store.get_project(&existing.scope).map(|x| x.path) } else { None };
            let sha = p.as_deref().and_then(git::head_info).map(|(s, _)| s).unwrap_or_default();
            from_res(eng.store.verify_memory(id, &sha).map(|m| memory::memory_with_freshness_json(&m, p.as_deref())))
        }
        (Method::Post, ["memories", id, "archive"]) => {
            let Ok(id) = id.parse::<i64>() else { return fail(400, "bad id") };
            let status = if bs("status") == "superseded" { "superseded" } else { "archived" };
            let sup = body.get("superseded_by").and_then(|x| x.as_i64()).unwrap_or(0);
            from_res(eng.store.archive_memory(id, status, sup).map(|m| json!(m)))
        }
        (Method::Post, ["memories", id, "restore"]) => {
            let Ok(id) = id.parse::<i64>() else { return fail(400, "bad id") };
            from_res(eng.store.restore_memory(id).map(|m| {
                let p = if m.scope != "global" { eng.store.get_project(&m.scope).map(|x| x.path) } else { None };
                memory::memory_with_freshness_json(&m, p.as_deref())
            }))
        }
        (Method::Delete, ["memories", id]) => {
            let Ok(id) = id.parse::<i64>() else { return fail(400, "bad id") };
            from_res(eng.store.delete_memory(id).map(|_| json!({ "ok": true })))
        }

        // ---- repo optimizer ----
        (Method::Post, ["optimize", "scan"]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => ok(optimizer::scan(&p.path)),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["optimize", "apply"]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => {
                let ids: Vec<String> = body.get("actions").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
                from_res(optimizer::apply(&p.path, &ids))
            }
            None => fail(404, "Project not found"),
        },

        // ---- git, VCS & AI-native source control ----
        (Method::Post, ["git", "init"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::init_repo(Path::new(&dir)).map(|_| git::status(&dir))),
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "status"]) => match resolve_git_dir(eng, q.get("project").unwrap_or(""), q.get("thread")) {
            Some(dir) => ok(git::status(&dir)),
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "diff"]) => match resolve_git_dir(eng, q.get("project").unwrap_or(""), q.get("thread")) {
            Some(dir) => {
                let scope = q.get("scope").unwrap_or("all");
                let commit = q.get("commit");
                from_res(git::diff_scoped(&dir, q.get("file").unwrap_or(""), scope, commit).map(|d| json!({ "diff": d })))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "hunk"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::apply_hunk(&dir, &bs("patch"), &bs("mode"))),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "stage"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let files: Vec<String> = body.get("files").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                from_res(git::stage(&dir, &files))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "unstage"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let files: Vec<String> = body.get("files").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                from_res(git::unstage(&dir, &files))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "revert"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let scope = body.get("scope").and_then(|x| x.as_str()).unwrap_or("all");
                from_res(git::revert_file_scoped(&dir, &bs("file"), scope))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "discard-all"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let include_untracked = body.get("include_untracked").and_then(|x| x.as_bool()).unwrap_or(false);
                from_res(git::discard_all(&dir, include_untracked))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "commit"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let stage_all = body.get("stage_all").and_then(|x| x.as_bool()).unwrap_or(false);
                let amend = body.get("amend").and_then(|x| x.as_bool()).unwrap_or(false);
                from_res(git::commit_opts(&dir, &bs("message"), stage_all, amend))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "undo-commit"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::undo_last_commit(&dir)),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "fetch"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let prune = body.get("prune").and_then(|x| x.as_bool()).unwrap_or(true);
                from_res(git::fetch(&dir, prune))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "pull"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let rebase = body.get("rebase").and_then(|x| x.as_bool()).unwrap_or(false);
                from_res(git::pull(&dir, rebase))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "push"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let set_upstream = body.get("set_upstream").and_then(|x| x.as_bool()).unwrap_or(false);
                from_res(git::push(&dir, set_upstream))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "pr"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let draft = body.get("draft").and_then(|x| x.as_bool()).unwrap_or(false);
                from_res(git::create_pr(&dir, &bs("title"), &bs("body"), &bs("base"), draft))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "branches"]) => match resolve_git_dir(eng, q.get("project").unwrap_or(""), q.get("thread")) {
            Some(dir) => from_res(git::branches_list(&dir)),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "branches", "checkout"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::branch_checkout(&dir, &bs("name"))),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "branches", "create"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let pid = bs("project_id");
                let pol = guardrails::EffectivePolicy::resolve(&eng.store, if pid.is_empty() { None } else { Some(pid.as_str()) });
                let checkout = body.get("checkout").and_then(|x| x.as_bool()).unwrap_or(true);
                from_res(git::branch_create(&dir, &bs("name"), &bs("base"), checkout, pol.no_agent_branches))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "branches", "delete"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let force = body.get("force").and_then(|x| x.as_bool()).unwrap_or(false);
                from_res(git::branch_delete(&dir, &bs("name"), force))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "merge"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::merge_branch(&dir, &bs("source"))),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "abort"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::abort_operation(&dir)),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "conflicts", "resolve"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::conflict_resolve(&dir, &bs("file"), &bs("strategy"))),
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "conflicts", "context"]) => match resolve_git_dir(eng, q.get("project").unwrap_or(""), q.get("thread")) {
            Some(dir) => from_res(git::conflict_context(&dir, q.get("file").unwrap_or(""))),
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "stashes"]) => match resolve_git_dir(eng, q.get("project").unwrap_or(""), q.get("thread")) {
            Some(dir) => from_res(git::stashes_list(&dir)),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "stashes"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let include_untracked = body.get("include_untracked").and_then(|x| x.as_bool()).unwrap_or(true);
                let snapshot_only = body.get("snapshot_only").and_then(|x| x.as_bool()).unwrap_or(false);
                from_res(git::stash_save(&dir, &bs("message"), include_untracked, snapshot_only))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "stashes", "apply"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let pop = body.get("pop").and_then(|x| x.as_bool()).unwrap_or(false);
                from_res(git::stash_apply(&dir, &bs("ref"), pop))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "stashes", "drop"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::stash_drop(&dir, &bs("ref"))),
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "stashes", "show"]) => match resolve_git_dir(eng, q.get("project").unwrap_or(""), q.get("thread")) {
            Some(dir) => from_res(git::stash_show(&dir, q.get("ref").unwrap_or("stash@{0}")).map(|d| json!({ "diff": d }))),
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "log"]) => match resolve_git_dir(eng, q.get("project").unwrap_or(""), q.get("thread")) {
            Some(dir) => {
                let limit = q.int("limit", 60).clamp(1, 200) as usize;
                let all = matches!(q.get("all"), Some("1") | Some("true"));
                let file = q.get("file").unwrap_or("");
                let search = q.get("search").unwrap_or("");
                from_res(git::log(&dir, limit, all, file, search))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "commit-detail"]) => match resolve_git_dir(eng, q.get("project").unwrap_or(""), q.get("thread")) {
            Some(dir) => from_res(git::commit_detail(&dir, q.get("sha").unwrap_or(""))),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "cherry-pick"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::cherry_pick(&dir, &bs("sha"))),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "revert-commit"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => from_res(git::revert_commit(&dir, &bs("sha"))),
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "blame"]) => match resolve_git_dir(eng, q.get("project").unwrap_or(""), q.get("thread")) {
            Some(dir) => from_res(git::blame(&dir, q.get("file").unwrap_or(""))),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "ai", "commit-message"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let tid = bs("thread_id");
                let scope = body.get("scope").and_then(|x| x.as_str()).unwrap_or("auto");
                from_res(vcs_ai::generate_commit_message(eng, &dir, if tid.is_empty() { None } else { Some(tid.as_str()) }, scope))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "ai", "pr-draft"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let tid = bs("thread_id");
                from_res(vcs_ai::generate_pr_draft(eng, &dir, if tid.is_empty() { None } else { Some(tid.as_str()) }, &bs("base")))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "ai", "review"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let tid = bs("thread_id");
                let scope = body.get("scope").and_then(|x| x.as_str()).unwrap_or("auto");
                from_res(vcs_ai::review_diff(eng, &dir, if tid.is_empty() { None } else { Some(tid.as_str()) }, scope))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "ai", "split-plan"]) => match resolve_git_dir(eng, &bs("project_id"), Some(&bs("thread_id"))) {
            Some(dir) => {
                let tid = bs("thread_id");
                from_res(vcs_ai::plan_commit_split(eng, &dir, if tid.is_empty() { None } else { Some(tid.as_str()) }))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["git", "worktrees"]) => match eng.store.get_project(q.get("project").unwrap_or("")) {
            Some(p) => from_res(git::worktrees_list(&p.path)),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["git", "worktrees"]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => {
                let pol = guardrails::EffectivePolicy::resolve(&eng.store, Some(&p.id));
                from_res(git::worktree_create(&p.path, &bs("branch"), &bs("base"), pol.no_agent_branches))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Delete, ["git", "worktrees"]) | (Method::Post, ["git", "worktrees", "remove"]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => {
                let force = body.get("force").and_then(|x| x.as_bool()).unwrap_or(false);
                from_res(git::worktree_remove(&p.path, &bs("path"), force))
            }
            None => fail(404, "Project not found"),
        },

        // ---- guardrails & default skills ----
        (Method::Get, ["guardrails"]) => {
            let proj = q.get("project").filter(|s| !s.is_empty()).and_then(|id| eng.store.get_project(id));
            ok(guardrails::describe(&eng.store, proj.as_ref()))
        }
        (Method::Put, ["guardrails"]) => {
            let key = bs("key");
            if !guardrails::is_valid_key(&key) {
                return fail(400, "Unknown guardrail or skill setting");
            }
            let pid = bs("project_id");
            let val = body.get("value");
            if pid.is_empty() {
                let on = val.and_then(|x| x.as_bool()).unwrap_or(true);
                let _ = eng.store.set_setting(&key, if on { "true" } else { "false" });
            } else {
                if eng.store.get_project(&pid).is_none() {
                    return fail(404, "Project not found");
                }
                let pkey = guardrails::project_override_key(&pid, &key);
                match val.and_then(|x| x.as_bool()) {
                    Some(on) => {
                        let _ = eng.store.set_setting(&pkey, if on { "true" } else { "false" });
                    }
                    None => {
                        let _ = eng.store.delete_setting(&pkey);
                    }
                }
            }
            let proj = if pid.is_empty() { None } else { eng.store.get_project(&pid) };
            ok(guardrails::describe(&eng.store, proj.as_ref()))
        }
        (Method::Get, ["skills", id]) => {
            let proj = q.get("project").filter(|s| !s.is_empty()).and_then(|pid| eng.store.get_project(pid));
            let root = proj.as_ref().map(|p| Path::new(p.path.as_str()));
            match guardrails::active_skill_content(root, id) {
                Some((content, repo_override)) => ok(json!({
                    "id": id,
                    "content": content,
                    "repo_override": repo_override,
                    "quick_prompt": guardrails::skill_quick_prompt(root, id),
                })),
                None => fail(404, "Unknown skill"),
            }
        }

        // ---- in-app browser bookmarks, history & Chrome import ----
        (Method::Get, ["browser", "data"]) => ok(json!({
            "bookmarks": eng.store.list_bookmarks(),
            "history": eng.store.list_browser_history(200),
            "chrome": chrome::list_profiles(),
        })),
        (Method::Post, ["browser", "import-chrome"]) => {
            let profile = bs("profile");
            let bm = body.get("bookmarks").and_then(|x| x.as_bool()).unwrap_or(true);
            let hist = body.get("history").and_then(|x| x.as_bool()).unwrap_or(true);
            match chrome::import_profile(&eng.store, &profile, bm, hist) {
                Ok(stats) => ok(json!({
                    "stats": stats,
                    "bookmarks": eng.store.list_bookmarks(),
                    "history": eng.store.list_browser_history(200),
                })),
                Err(e) => fail(400, e),
            }
        }
        (Method::Post, ["browser", "bookmarks"]) => {
            let url = bs("url");
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return fail(400, "Only http:// and https:// URLs can be bookmarked");
            }
            from_res(eng.store.upsert_bookmark(&bs("folder"), &bs("title"), &url, "keystone").map(|b| json!(b)))
        }
        (Method::Delete, ["browser", "bookmarks", id]) => {
            let Ok(id) = id.parse::<i64>() else { return fail(400, "bad id") };
            from_res(eng.store.delete_bookmark(id).map(|_| json!({ "ok": true })))
        }
        (Method::Post, ["browser", "visit"]) => {
            let url = bs("url");
            if url.starts_with("http://") || url.starts_with("https://") {
                let _ = eng.store.upsert_browser_history(&url, &bs("title"), 1, crate::util::now_ms());
            }
            ok(json!({ "ok": true }))
        }
        (Method::Get, ["browser", "state"]) => ok(eng.browser.snapshot()),
        (Method::Post, ["browser", "state"]) => {
            if let Ok(st) = serde_json::from_value::<browser::BrowserUiState>(body.clone()) {
                eng.browser.update_state(st);
            }
            ok(json!({ "ok": true }))
        }
        (Method::Get, ["browser", "events"]) => {
            let after = q.int("after", 0).max(0) as u64;
            let wait = if q.get("wait") == Some("1") { Duration::from_secs(20) } else { Duration::from_secs(0) };
            let (seq, commands) = eng.browser.wait_commands(after, wait);
            ok(json!({ "seq": seq, "commands": commands }))
        }
        (Method::Post, ["browser", "reply"]) => {
            let req_id = bs("req_id");
            if req_id.is_empty() {
                return fail(400, "req_id required");
            }
            let reply = browser::BrowserReply {
                ok: body.get("ok").and_then(|x| x.as_bool()).unwrap_or(true),
                data: body.get("data").cloned().unwrap_or(json!({})),
                error: bs("error"),
            };
            eng.browser.complete(&req_id, reply);
            ok(json!({ "ok": true }))
        }
        (Method::Get, ["browser", "comments"]) => ok(eng.browser.list_comments(q.get("url").unwrap_or(""))),
        (Method::Put, ["browser", "comments"]) => {
            let list: Vec<browser::BrowserComment> = body
                .get("comments")
                .and_then(|x| serde_json::from_value(x.clone()).ok())
                .unwrap_or_default();
            eng.browser.set_comments(list);
            ok(eng.browser.list_comments(""))
        }
        (Method::Delete, ["browser", "comments"]) => {
            eng.browser.set_comments(vec![]);
            ok(json!({ "count": 0, "comments": [] }))
        }
        (Method::Post, ["browser", "command"]) => {
            let action = bs("action");
            let mut params = body.get("params").cloned().unwrap_or_else(|| json!({}));
            if action == "tabs" {
                return ok(eng.browser.snapshot());
            }
            if action == "comments" {
                let u = params.get("url").and_then(|x| x.as_str()).unwrap_or("");
                return ok(eng.browser.list_comments(u));
            }
            if matches!(action.as_str(), "open" | "navigate") {
                let raw_url = params.get("url").and_then(|x| x.as_str()).unwrap_or("");
                match browser::normalize_http_url(raw_url) {
                    Ok(norm) => {
                        if let Some(obj) = params.as_object_mut() {
                            obj.insert("url".into(), Value::String(norm));
                        }
                    }
                    Err(e) => return fail(400, e),
                }
            }
            let supported = matches!(
                action.as_str(),
                "open"
                    | "navigate"
                    | "read"
                    | "eval"
                    | "screenshot"
                    | "console"
                    | "network"
                    | "click"
                    | "hover"
                    | "scroll"
                    | "type"
                    | "press"
                    | "select"
                    | "upload"
                    | "wait"
                    | "emulate"
                    | "dialog"
                    | "action"
                    | "close"
                    | "dock"
            );
            if !supported {
                return fail(400, format!("Unsupported browser action: {}", action));
            }
            let timeout = match action.as_str() {
                "wait" => {
                    let ms = params.get("timeout_ms").and_then(|x| x.as_u64()).unwrap_or(10_000).clamp(500, 30_000);
                    Duration::from_millis(ms + 4_000)
                }
                "open" | "navigate" => {
                    let ms = params.get("wait_ms").and_then(|x| x.as_u64()).unwrap_or(10_000).clamp(500, 30_000);
                    Duration::from_millis(ms + 5_000)
                }
                "screenshot" => Duration::from_secs(18),
                _ => Duration::from_secs(14),
            };
            from_res(eng.browser.dispatch(&action, params, timeout))
        }

        // ---- Lighthouse audits ----
        (Method::Get, ["lighthouse", "status"]) => ok(lighthouse::status(&eng.data_dir)),
        (Method::Post, ["lighthouse", "install"]) => match lighthouse::install_managed(&eng.data_dir) {
            Ok(_) => ok(lighthouse::status(&eng.data_dir)),
            Err(e) => fail(400, e),
        },
        (Method::Post, ["lighthouse", "run"]) => {
            let mut url = bs("url");
            if url.trim().is_empty() {
                let snap = eng.browser.snapshot();
                let active_id = snap.get("active_id").and_then(|x| x.as_str()).unwrap_or("");
                if let Some(tabs) = snap.get("tabs").and_then(|x| x.as_array()) {
                    url = tabs
                        .iter()
                        .find(|t| t.get("id").and_then(|x| x.as_str()) == Some(active_id))
                        .or_else(|| tabs.first())
                        .and_then(|t| t.get("url").and_then(|x| x.as_str()))
                        .unwrap_or("")
                        .to_string();
                }
            }
            if url.trim().is_empty() {
                return fail(400, "Pass a URL or open a page in Keystone's in-app browser first.");
            }
            let preset = bs("preset");
            let categories: Vec<String> = body
                .get("categories")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            from_res(lighthouse::run_audit(&eng.data_dir, &eng.api_url(), &url, &preset, &categories))
        }
        (Method::Get, ["lighthouse", "report", id]) => match lighthouse::read_report_html(&eng.data_dir, id) {
            Ok(html) => Resp {
                status: 200,
                ctype: "text/html; charset=utf-8",
                body: html.into_bytes(),
                cache: false,
                extra: vec![("Content-Security-Policy", "sandbox allow-scripts".into())],
            },
            Err(e) => fail(404, e),
        },

        // ---- secure web search & safe page fetch ----
        (Method::Get, ["web", "status"]) => ok(web::status(eng, q.get("project").filter(|s| !s.is_empty()))),
        (Method::Post, ["web", "config"]) => from_res(web::update_config(eng, body)),
        (Method::Post, ["web", "search"]) => {
            let pid = bs("project_id");
            let seat = bs("seat");
            let query = bs("query");
            let domains: Vec<String> = body
                .get("domains")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let max_r = body.get("max_results").and_then(|x| x.as_u64()).map(|n| n as usize);
            let fresh = body.get("freshness").and_then(|x| x.as_str());
            from_res(web::search(
                eng,
                if pid.is_empty() { None } else { Some(pid.as_str()) },
                if seat.is_empty() { "api" } else { seat.as_str() },
                &query,
                &domains,
                max_r,
                fresh,
            ))
        }
        (Method::Post, ["web", "fetch"]) => {
            let pid = bs("project_id");
            let seat = bs("seat");
            let url = bs("url");
            let max_c = body.get("max_chars").and_then(|x| x.as_u64()).map(|n| n as usize);
            from_res(web::fetch(
                eng,
                if pid.is_empty() { None } else { Some(pid.as_str()) },
                if seat.is_empty() { "api" } else { seat.as_str() },
                &url,
                max_c,
            ))
        }

        // ---- image generation & media ----
        (Method::Get, ["media", "status"]) => ok(media::status(eng)),
        (Method::Post, ["media", "generate"]) => {
            let req = media::GenerateRequest::from_json(body, false);
            from_res(media::generate(eng, req))
        }
        (Method::Get, ["media", "file", name]) => match media::read_generated_file(&eng.data_dir, name) {
            Ok((bytes, ctype)) => Resp {
                status: 200,
                ctype,
                body: bytes,
                cache: true,
                extra: vec![],
            },
            Err(e) => fail(404, e),
        },

        // ---- debugger (Node/TS V8 Inspector, Python bdb, .vscode/launch.json) ----
        (Method::Get, ["debug", "state"]) => ok(json!(eng.debug.snapshot())),
        (Method::Get, ["debug", "configs"]) => match eng.store.get_project(q.get("project").unwrap_or("")) {
            Some(p) => ok(debug::list_configs(&p.path)),
            None => ok(json!({ "has_launch_json": false, "configs": [] })),
        },
        (Method::Put, ["debug", "breakpoints"]) => {
            let list: Vec<debug::Breakpoint> = body
                .get("breakpoints")
                .and_then(|x| serde_json::from_value(x.clone()).ok())
                .unwrap_or_default();
            ok(json!(eng.debug.set_breakpoints(list)))
        }
        (Method::Post, ["debug", "start"]) => {
            let pid = bs("project_id");
            let Some(proj) = eng.store.get_project(&pid) else {
                return fail(404, "Project not found");
            };
            let req = debug::StartRequest {
                project_id: proj.id.clone(),
                project_root: proj.path.clone(),
                runtime: bs("runtime"),
                program: bs("program"),
                args: body
                    .get("args")
                    .and_then(|x| x.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default(),
                cwd: bs("cwd"),
                port: body.get("port").and_then(|x| x.as_u64()).map(|n| n as u16),
                label: bs("label"),
                stop_on_entry: body.get("stop_on_entry").and_then(|x| x.as_bool()).unwrap_or(false),
                npm_script: bs("npm_script"),
                breakpoints: body.get("breakpoints").and_then(|x| serde_json::from_value(x.clone()).ok()),
            };
            from_res(eng.debug.start(req).map(|s| json!(s)))
        }
        (Method::Post, ["debug", "stop"]) => ok(json!(eng.debug.stop())),
        (Method::Post, ["debug", "action"]) => from_res(eng.debug.action(&bs("action")).map(|s| json!(s))),
        (Method::Post, ["debug", "frame"]) => {
            let idx = body.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
            from_res(eng.debug.select_frame(idx).map(|s| json!(s)))
        }
        (Method::Post, ["debug", "eval"]) => {
            let frame_idx = body.get("frame").and_then(|x| x.as_u64()).map(|n| n as usize);
            let silent = body.get("silent").and_then(|x| x.as_bool()).unwrap_or(false);
            from_res(eng.debug.evaluate(&bs("expression"), frame_idx, silent))
        }

        // ---- VS Code extensions, LSP plugins & local services (Azurite, Vue, Nuxt, Tailwind, Pyright) ----
        (Method::Get, ["extensions"]) => {
            let proj = q.get("project").filter(|s| !s.is_empty()).and_then(|id| eng.store.get_project(id));
            ok(eng.extensions.snapshot(eng, proj.as_ref().map(|p| p.path.as_str())))
        }
        (Method::Put, ["extensions", id, "toggle"]) => {
            let on = body.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
            let official_map = match *id {
                "microsoft.outlook-mail" => Some("outlook_mail"),
                "microsoft.outlook-calendar" => Some("outlook_calendar"),
                "microsoft.teams" => Some("teams"),
                "notion.official" => Some("notion"),
                _ => None,
            };
            if let Some(oid) = official_map {
                if let Err(e) = workstation::configure_official_mcp(eng, &json!({ "id": oid, "enabled": on })) {
                    return fail(400, e);
                }
            } else {
                let _ = eng.store.set_setting(&format!("ext.enabled.{}", id), if on { "true" } else { "false" });
            }
            let proj = bs("project_id");
            let p = if proj.is_empty() { None } else { eng.store.get_project(&proj) };
            ok(eng.extensions.snapshot(eng, p.as_ref().map(|x| x.path.as_str())))
        }
        (Method::Post, ["extensions", id, "install"]) => {
            from_res(eng.extensions.install_plugin(&eng.data_dir, id).map(|j| json!(j)))
        }
        (Method::Post, ["extensions", "azurite", "start"]) => {
            let blob = body.get("blob_port").and_then(|x| x.as_u64()).unwrap_or(10000) as u16;
            let queue = body.get("queue_port").and_then(|x| x.as_u64()).unwrap_or(10001) as u16;
            let table = body.get("table_port").and_then(|x| x.as_u64()).unwrap_or(10002) as u16;
            from_res(eng.extensions.start_azurite(&eng.data_dir, blob, queue, table))
        }
        (Method::Post, ["extensions", "azurite", "stop"]) => from_res(eng.extensions.stop_azurite()),

        // ---- LSP bridge (Vue Official, Tailwind, Pyright, rust-analyzer) ----
        (Method::Post, ["lsp", "sync"]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => ok(eng.lsp.sync(eng, &p.path, &bs("path"), &bs("language"), &bs("text"))),
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["lsp", "diagnostics"]) => match eng.store.get_project(q.get("project").unwrap_or("")) {
            Some(p) => ok(eng.lsp.diagnostics(eng, &p.path, q.get("path").unwrap_or(""), q.get("language").unwrap_or(""))),
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["lsp", "hover"]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => {
                let line = body.get("line").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                let ch = body.get("character").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                ok(eng.lsp.hover(eng, &p.path, &bs("path"), &bs("language"), line, ch))
            }
            None => fail(404, "Project not found"),
        },
        (Method::Post, ["lsp", "complete"]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => {
                let line = body.get("line").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                let ch = body.get("character").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                ok(eng.lsp.complete(eng, &p.path, &bs("path"), &bs("language"), line, ch))
            }
            None => fail(404, "Project not found"),
        },

        // ---- voice & real-time live chat ----
        (Method::Get, ["voice", "status"]) => ok(voice::status(eng)),
        (Method::Put, ["voice", "keys"]) => from_res(voice::update_keys(eng, body)),
        (Method::Get, ["voice", "voices"]) => ok(voice::list_gemini_voices(eng)),
        (Method::Post, ["voice", "local", "install"]) => from_res(voice::start_local_install(eng, &bs("voice"))),
        (Method::Get, ["voice", "local", "install"]) => ok(json!({ "install": eng.voice_install.snapshot(), "status": voice::status(eng) })),
        (Method::Delete, ["voice", "local"]) => from_res(voice::remove_local_pack(eng)),
        (Method::Post, ["voice", "transcribe"]) => from_res(voice::transcribe(eng, body)),
        (Method::Post, ["voice", "speak"]) => from_res(voice::speak(eng, body)),
        (Method::Post, ["voice", "live", "session"]) => from_res(voice::create_live_session(eng, body)),
        (Method::Post, ["voice", "live", "transcribe-token"]) => from_res(voice::create_transcribe_live_token(eng)),

        // ---- MCP server manager, Official MCP connectors (Microsoft 365 & Notion), skills/rules & automations ----
        (Method::Get, ["mcp"]) => {
            let proj = q.get("project").filter(|s| !s.is_empty()).and_then(|id| eng.store.get_project(id));
            let mut out = workstation::mcp_overview(&eng.store, proj.as_ref());
            if let Some(obj) = out.as_object_mut() {
                obj.insert("official".into(), workstation::official_mcp_status(eng));
            }
            ok(out)
        }
        (Method::Put, ["mcp"]) => {
            match workstation::save_managed_mcp_payload(&eng.store, body) {
                Ok(()) => {
                    let mut out = workstation::mcp_overview(&eng.store, None);
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("official".into(), workstation::official_mcp_status(eng));
                    }
                    ok(out)
                }
                Err(e) => fail(400, e),
            }
        }
        (Method::Get, ["mcp", "official"]) => ok(workstation::official_mcp_status(eng)),
        (Method::Put, ["mcp", "official"]) => from_res(workstation::configure_official_mcp(eng, body)),
        (Method::Post, ["mcp", "official", "sync"]) => {
            from_res(workstation::sync_official_to_cli(eng, &bs("id"), &bs("cli")))
        }
        (Method::Post, ["mcp", "official", "auth"]) => {
            let cols = body.get("cols").and_then(|x| x.as_u64()).unwrap_or(100).clamp(40, 240) as u16;
            let rows = body.get("rows").and_then(|x| x.as_u64()).unwrap_or(24).clamp(10, 80) as u16;
            from_res(workstation::open_official_auth_terminal(eng, &bs("id"), &bs("target"), cols, rows).map(|s| {
                json!({
                    "id": s.id,
                    "command": s.command,
                })
            }))
        }
        (Method::Post, ["mcp", "official", "workiq", "install"]) => {
            from_res(eng.extensions.install_plugin(&eng.data_dir, "microsoft.workiq").map(|j| json!(j)))
        }
        (Method::Get, ["custom", "assets"]) => {
            let proj = q.get("project").filter(|s| !s.is_empty()).and_then(|id| eng.store.get_project(id));
            ok(workstation::list_custom_assets(&eng.data_dir, proj.as_ref()))
        }
        (Method::Put, ["custom", "skills"]) => {
            let scope = bs("scope");
            let proj = if scope.is_empty() || scope == "global" { None } else { eng.store.get_project(&scope) };
            from_res(workstation::save_custom_skill(&eng.data_dir, proj.as_ref(), &scope, &bs("slug"), &bs("content")))
        }
        (Method::Delete, ["custom", "skills"]) => {
            let scope = q.get("scope").unwrap_or("global");
            let slug = q.get("slug").unwrap_or("");
            let proj = if scope.is_empty() || scope == "global" { None } else { eng.store.get_project(scope) };
            from_res(workstation::delete_custom_skill(&eng.data_dir, proj.as_ref(), scope, slug).map(|_| json!({ "ok": true })))
        }
        (Method::Put, ["custom", "rules"]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => from_res(workstation::save_project_rule(&p, &bs("name"), &bs("content"))),
            None => fail(404, "Project not found"),
        },
        (Method::Delete, ["custom", "rules"]) => match eng.store.get_project(q.get("project").unwrap_or("")) {
            Some(p) => from_res(workstation::delete_project_rule(&p, q.get("name").unwrap_or("")).map(|_| json!({ "ok": true }))),
            None => fail(404, "Project not found"),
        },
        (Method::Get, ["custom", "hooks"]) => {
            let proj = q.get("project").filter(|s| !s.is_empty()).and_then(|id| eng.store.get_project(id));
            ok(json!({ "hooks": workstation::list_custom_hooks(&eng.data_dir, proj.as_ref()) }))
        }
        (Method::Put, ["custom", "hooks"]) => {
            let scope = bs("scope");
            let proj = if scope.is_empty() || scope == "global" { None } else { eng.store.get_project(&scope) };
            from_res(workstation::save_custom_hook(&eng.data_dir, proj.as_ref(), body).map(|h| json!(h)))
        }
        (Method::Delete, ["custom", "hooks"]) => {
            let scope = q.get("scope").unwrap_or("global");
            let id = q.get("id").unwrap_or("");
            let proj = if scope.is_empty() || scope == "global" { None } else { eng.store.get_project(scope) };
            from_res(workstation::delete_custom_hook(&eng.data_dir, proj.as_ref(), scope, id).map(|_| json!({ "ok": true })))
        }
        (Method::Get, ["automations"]) => ok(json!({ "items": eng.store.list_automations(q.get("project")) })),
        (Method::Post, ["automations"]) => from_res(workstation::create_or_update_automation(&eng.store, body, None).map(|a| json!(a))),
        (Method::Put, ["automations", id]) => from_res(workstation::create_or_update_automation(&eng.store, body, Some(id)).map(|a| json!(a))),
        (Method::Delete, ["automations", id]) => from_res(eng.store.delete_automation(id).map(|_| json!({ "ok": true }))),
        (Method::Post, ["automations", id, "run"]) => from_res(workstation::run_automation_now(eng, id)),

        // ---- interactive approvals & local permissions ----
        (Method::Get, ["approvals"]) => ok(json!({
            "pending": eng.approvals.list_pending(q.get("thread")),
            "permissions": approvals::snapshot(&eng.store),
        })),
        (Method::Post, ["approvals", id, "resolve"]) => {
            let dec = approvals::ApprovalDecision {
                action: bs("action"),
                pattern: bs("pattern"),
                scope: bs("scope"),
                reason: bs("reason"),
                answers: body.get("answers").cloned().unwrap_or(Value::Null),
            };
            from_res(eng.approvals.resolve(eng, id, dec))
        }
        (Method::Post, ["approvals", "ask"]) => {
            let thread_id = bs("thread_id");
            let project_id = bs("project_id");
            let seat = if bs("seat").is_empty() { "agent".to_string() } else { bs("seat") };
            let title = bs("title");
            let res = approvals::ask_user_blocking(eng, &thread_id, &project_id, &seat, &title, body, None);
            // Safety net: if the calling CLI timed out or finished its turn before the user answered,
            // auto-continue the thread with their answers instead of dropping them on a closed socket.
            if let Ok(ref formatted) = res {
                let eff_tid = formatted.get("thread_id").and_then(|x| x.as_str()).unwrap_or(&thread_id);
                let cancelled = formatted.get("cancelled").and_then(|x| x.as_bool()).unwrap_or(false);
                let skipped = formatted.get("skipped").and_then(|x| x.as_bool()).unwrap_or(false);
                if !cancelled && !skipped && !eff_tid.is_empty() && !eng.hub.is_running(eff_tid) {
                    let summary = formatted.get("summary").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                    if !summary.is_empty() {
                        let _ = runner::send(eng, eff_tid, &summary, false);
                    }
                }
            }
            from_res(res)
        }
        (Method::Post, ["approvals", "hook"]) => {
            let thread_id = bs("thread_id");
            let project_id = bs("project_id");
            let seat = if bs("seat").is_empty() { "claude".to_string() } else { bs("seat") };
            let mode = if bs("mode").is_empty() {
                eng.store
                    .get_thread(&thread_id)
                    .map(|t| t.mode)
                    .unwrap_or_else(|| approvals::default_mode(&eng.store).to_string())
            } else {
                bs("mode")
            };
            let tool_name = bs("tool_name");
            let command = bs("command");
            let cwd = bs("cwd");
            let reason = bs("reason");
            let kind = if !bs("kind").is_empty() {
                bs("kind")
            } else if !command.is_empty() || tool_name.eq_ignore_ascii_case("bash") {
                "command".into()
            } else if approvals::is_file_edit_tool(&tool_name) {
                "file_change".into()
            } else {
                "tool".into()
            };
            let details = body.get("details").cloned().unwrap_or_else(|| body.get("tool_input").cloned().unwrap_or(Value::Null));
            let is_escalated = body.get("escalated").and_then(|x| x.as_bool()).unwrap_or(false);
            let dec = approvals::check_or_prompt(
                eng,
                &thread_id,
                &project_id,
                &seat,
                &mode,
                &kind,
                &tool_name,
                &command,
                &cwd,
                &reason,
                details,
                is_escalated,
                None,
            );
            ok(json!({
                "allowed": dec.is_allowed(),
                "action": dec.action,
                "reason": dec.reason,
            }))
        }
        (Method::Get, ["permissions"]) => ok(approvals::snapshot(&eng.store)),
        (Method::Put, ["permissions", "default"]) => {
            from_res(approvals::set_default_mode(&eng.store, &bs("mode")).map(|_| approvals::snapshot(&eng.store)))
        }
        (Method::Post, ["permissions", "rules"]) => {
            let kind = bs("kind");
            let pattern = bs("pattern");
            let scope = bs("scope");
            from_res(approvals::add_rule(&eng.store, &kind, &pattern, &scope).map(|r| json!({ "rule": r, "permissions": approvals::snapshot(&eng.store) })))
        }
        (Method::Delete, ["permissions", "rules", id]) => {
            from_res(approvals::delete_rule(&eng.store, id).map(|_| approvals::snapshot(&eng.store)))
        }

        // ---- auto / live updates (GitHub Releases + latest.json) ----
        (Method::Get, ["updates"]) => ok(json!(eng.updater.snapshot(eng))),
        (Method::Put, ["updates", "config"]) => from_res(updater::save_config(eng, body).map(|s| json!(s))),
        (Method::Post, ["updates", "check"]) => from_res(updater::check_now(eng).map(|s| json!(s))),
        (Method::Post, ["updates", "download"]) => {
            let sync_mode = body.get("sync").and_then(|x| x.as_bool()).unwrap_or(false);
            if sync_mode {
                from_res(updater::download_blocking(eng).map(|s| json!(s)))
            } else {
                from_res(updater::start_download_async(eng.clone()).map(|s| json!(s)))
            }
        }
        (Method::Post, ["updates", "apply"]) => from_res(updater::apply_update(eng, Some(450))),

        // ---- settings / misc ----
        (Method::Get, ["settings"]) => ok(public_settings(eng)),
        (Method::Put, ["settings"]) => {
            if let Some(obj) = body.as_object() {
                for (k, v) in obj {
                    let valid = !k.is_empty() && k.len() < 80 && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-');
                    if !valid || k.starts_with("limits.") || k.starts_with("audit.") || voice::is_secret_key(k) {
                        continue;
                    }
                    let text = match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let _ = eng.store.set_setting(k, &text);
                    if k == "computer.cursor_overlay" && matches!(text.as_str(), "false" | "0") {
                        computer::hide_cursor_overlay();
                    }
                }
            }
            if body.as_object().map(|o| o.keys().any(|k| k.starts_with("seat.") || k == "prices")).unwrap_or(false) {
                eng.seats(true);
            }
            if body.as_object().map(|o| o.keys().any(|k| k.starts_with("power.") || k.starts_with("app."))).unwrap_or(false) {
                eng.power.sync(eng);
            }
            ok(public_settings(eng))
        }
        (Method::Get, ["browse"]) => from_res(browse(q.get("path"))),
        (Method::Get, ["browse", "search"]) => ok(browse_search(q.get("q").unwrap_or(""), q.get("base"))),
        (Method::Post, ["browse", "native"]) => from_res(browse_native_dialog(&bs("initial"))),
        // The desktop shell has no tab bar, so web links in agent replies open in the real browser.
        (Method::Post, ["open"]) => from_res(crate::util::open_url(&bs("url")).map(|_| json!({ "ok": true }))),
        // Right-click > "Show in file explorer". Only paths inside a registered project.
        (Method::Post, ["reveal"]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => from_res(crate::util::reveal_in_file_manager(std::path::Path::new(&p.path), &bs("file")).map(|_| json!({ "ok": true }))),
            None => fail(404, "No such project"),
        },

        // ---- raw media streaming & composer attachment uploads ----
        (Method::Get, ["fs", "raw"]) => match eng.store.get_project(q.get("project").unwrap_or("")) {
            Some(p) => match files::resolve_raw(&p.path, q.get("path").unwrap_or("")) {
                Ok((full, kind, ctype)) => serve_raw_file(&full, kind, ctype, range_hdr),
                Err(e) => fail(404, e),
            },
            None => fail(404, "No such project"),
        },
        (Method::Post, ["uploads"]) => from_res(files::save_upload(&eng.data_dir, &bs("name"), &bs("mime"), &bs("data_base64"))),
        (Method::Get, ["uploads", id, name]) => match files::resolve_upload(&eng.data_dir, id, name) {
            Ok((full, kind, ctype)) => serve_raw_file(&full, kind, ctype, range_hdr),
            Err(e) => fail(404, e),
        },

        // ---- project files (explorer and editor). Paths are relative to a registered project. ----
        (Method::Get, ["fs", what @ ("list" | "read" | "head" | "search")]) => match eng.store.get_project(q.get("project").unwrap_or("")) {
            Some(p) => from_res(match *what {
                "list" => files::list(&p.path, q.get("dir").unwrap_or("")),
                "read" => files::read(&p.path, q.get("path").unwrap_or("")),
                "head" => files::head(&p.path, q.get("path").unwrap_or("")),
                _ => files::search(&p.path, q.get("q").unwrap_or(""), 60),
            }),
            None => fail(404, "No such project"),
        },
        (Method::Post | Method::Put, ["fs", what @ ("stat" | "write" | "create" | "rename" | "trash")]) => match eng.store.get_project(&bs("project_id")) {
            Some(p) => match *what {
                "stat" => {
                    let paths: Vec<String> = body.get("paths").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                    from_res(files::stat(&p.path, &paths))
                }
                "write" => {
                    let Some(text) = body.get("text").and_then(|x| x.as_str()) else { return fail(400, "Nothing to save") };
                    let bom = body.get("bom").and_then(|x| x.as_bool()).unwrap_or(false);
                    match files::write(&p.path, &bs("path"), text, body.get("expect_mtime_ms").and_then(|x| x.as_i64()), bom) {
                        Ok(v) => ok(v),
                        Err(files::WriteError::Conflict(now)) => Resp {
                            status: 409,
                            ctype: "application/json",
                            body: json!({ "error": "This file changed on disk after you opened it", "conflict": true, "mtime_ms": now }).to_string().into_bytes(),
                            cache: false,
                            extra: vec![],
                        },
                        Err(files::WriteError::Other(e)) => fail(400, e),
                    }
                }
                "create" => from_res(files::create(&p.path, &bs("path"), body.get("dir").and_then(|x| x.as_bool()).unwrap_or(false))),
                "rename" => from_res(files::rename(&p.path, &bs("from"), &bs("to"))),
                _ => from_res(files::trash(&eng.data_dir, &p.path, &bs("path"))),
            },
            None => fail(404, "No such project"),
        },
        (Method::Post, ["fs", "restore"]) => from_res(files::restore(&eng.data_dir, &bs("token"))),
        _ => fail(404, "No such endpoint"),
    }
}

fn extract_bearer_token(req: &Request) -> Option<String> {
    let raw = header(req, "Authorization")?;
    let tok = raw.strip_prefix("Bearer ").or_else(|| raw.strip_prefix("bearer "))?.trim();
    if tok.is_empty() { None } else { Some(tok.to_string()) }
}

fn extract_cookie_token(req: &Request) -> Option<String> {
    let raw = header(req, "Cookie")?;
    for part in raw.split(';') {
        if let Some(v) = part.trim().strip_prefix("ks_session=") {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn is_media_get_route(rest: &str) -> bool {
    rest == "fs/raw"
        || rest.starts_with("uploads/")
        || rest.starts_with("media/file/")
        || rest.starts_with("computer/shot/")
        || rest.starts_with("browser/shot/")
        || rest.starts_with("lighthouse/report/")
}

fn handle(eng: &Arc<Engine>, mut req: Request, port: u16) {
    if !allowed(&req, port) {
        let _ = req.respond(Response::from_string("forbidden").with_status_code(403));
        return;
    }
    let method = req.method().clone();
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let resp = if let Some(rest) = path.strip_prefix("/api/") {
        let decoded_rest = pct_decode(rest);
        let q = Query::parse(query);

        // Enforce per-launch split-token authentication on all `/api/*` endpoints except `/api/health`.
        let method_str = method.as_str();
        let full_api_path = format!("/api/{}", decoded_rest);
        let auth_ok = if method == Method::Get && decoded_rest == "health" {
            Ok(())
        } else {
            let bearer = extract_bearer_token(&req);
            let mut scope = bearer
                .as_deref()
                .map(|t| eng.auth.verify(t))
                .unwrap_or(crate::security::AuthScope::None);
            // Media/blob/iframe GET endpoints also accept the HttpOnly SameSite=Strict admin cookie or ?token=.
            if scope == crate::security::AuthScope::None && method == Method::Get && is_media_get_route(&decoded_rest) {
                if let Some(ct) = extract_cookie_token(&req) {
                    scope = eng.auth.verify(&ct);
                }
                if scope == crate::security::AuthScope::None {
                    if let Some(qt) = q.get("token") {
                        scope = eng.auth.verify(qt);
                    }
                }
            }
            match scope {
                crate::security::AuthScope::Admin => Ok(()),
                crate::security::AuthScope::Agent => {
                    if crate::security::is_agent_allowed_route(method_str, &full_api_path) {
                        Ok(())
                    } else {
                        Err((403, "Forbidden: admin session required for this endpoint"))
                    }
                }
                crate::security::AuthScope::None => Err((401, "Unauthorized: missing or invalid Keystone bearer token")),
            }
        };

        if let Err((code, msg)) = auth_ok {
            fail(code, msg)
        } else {
            let mut raw = String::new();
            if matches!(method, Method::Post | Method::Put | Method::Patch | Method::Delete) {
                let _ = req.as_reader().take(16 * 1024 * 1024).read_to_string(&mut raw);
            }
            let body: Value = if raw.trim().is_empty() { json!({}) } else { serde_json::from_str(&raw).unwrap_or(json!({})) };
            // Mutations must be JSON: a cross-site form post can't set this header without a preflight.
            let is_json = header(&req, "Content-Type").map(|c| c.to_lowercase().starts_with("application/json")).unwrap_or(false);
            if matches!(method, Method::Post | Method::Put | Method::Patch | Method::Delete) && !is_json && !raw.is_empty() {
                fail(415, "Send JSON")
            } else {
                let range_hdr = header(&req, "Range").map(|s| s.to_string());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| api(eng, &method, &decoded_rest, &q, &body, range_hdr.as_deref()))) {
                    Ok(r) => r,
                    Err(_) => fail(500, "Internal error"),
                }
            }
        }
    } else if method == Method::Get {
        static_file(&pct_decode(path))
    } else {
        fail(405, "Method not allowed")
    };

    let mut response = Response::from_data(resp.body).with_status_code(resp.status);
    let mut add = |k: &str, v: &str| {
        if let Ok(h) = Header::from_bytes(k.as_bytes(), v.as_bytes()) {
            response.add_header(h);
        }
    };
    let has_custom_csp = resp.extra.iter().any(|(k, _)| k.eq_ignore_ascii_case("Content-Security-Policy"));
    add("Content-Type", resp.ctype);
    add("Cache-Control", if resp.cache { "public, max-age=31536000, immutable" } else { "no-store" });
    add("X-Content-Type-Options", "nosniff");
    add("Referrer-Policy", "no-referrer");
    if !has_custom_csp {
        add("X-Frame-Options", "DENY");
        add("Content-Security-Policy", "frame-ancestors 'none'");
    }
    for (k, v) in &resp.extra {
        add(k, v);
    }
    let _ = req.respond(response);
}

pub struct Running {
    pub port: u16,
    pub url: String,
}

/// Start serving on 127.0.0.1. `port` 0 picks a free port. Returns once the socket is bound.
pub fn start(eng: Arc<Engine>, port: u16) -> Result<Running, String> {
    let server = Server::http(("127.0.0.1", port)).map_err(|e| format!("Couldn't bind 127.0.0.1:{}: {}", port, e))?;
    let actual = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(port);
    let url = format!("http://127.0.0.1:{}", actual);
    eng.set_api_url(&url);
    browser::write_server_info(&eng.data_dir, &url, actual);
    // Persist ONLY the narrowly scoped agent capability token (0600) for local CLI/MCP helpers.
    // The admin token stays strictly in-memory and is injected only into the trusted main UI window.
    let _ = crate::security::write_restricted_file(&eng.data_dir.join("agent-token"), &eng.auth.agent_token);
    eng.power.sync(&eng);
    crate::computer::ComputerHub::ensure_kill_switch_watcher(&eng);
    pricing::maybe_refresh_background(&eng.data_dir, &eng.store);
    let server = Arc::new(server);
    workstation::start_scheduler(eng.clone());
    updater::start_background_checker(eng.clone());
    runner::recover_interrupted_runs(eng.clone());
    std::thread::spawn(move || {
        for req in server.incoming_requests() {
            let eng = eng.clone();
            std::thread::spawn(move || handle(&eng, req, actual));
        }
    });
    Ok(Running { port: actual, url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_project_name_rejects_bad_inputs() {
        assert!(validate_project_name("").is_err());
        assert!(validate_project_name("   ").is_err());
        assert!(validate_project_name("..").is_err());
        assert!(validate_project_name("a/b").is_err());
        assert!(validate_project_name(r"a\b").is_err());
        assert!(validate_project_name("bad:name").is_err());
        assert!(validate_project_name("CON").is_err());
        assert!(validate_project_name("trail.").is_err());
        assert_eq!(validate_project_name("  my-app_2  ").unwrap(), "my-app_2");
    }

    #[test]
    fn create_project_dir_scaffolds_and_blocks_duplicates() {
        let base = std::env::temp_dir().join(format!("ks-create-proj-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&base).unwrap();
        let created = create_project_dir(&base.to_string_lossy(), "demo-app", true, true, true).unwrap();
        assert!(created.is_dir());
        assert_eq!(std::fs::read_to_string(created.join("README.md")).unwrap(), "# demo-app\n");
        assert!(created.join(".gitignore").is_file());
        if crate::util::which("git").is_some() {
            assert!(created.join(".git").exists());
        }
        // Duplicate must fail without clobbering.
        assert!(create_project_dir(&base.to_string_lossy(), "demo-app", false, false, false).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
