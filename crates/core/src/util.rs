//! Small shared helpers: ids, time, paths, process spawning.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn now_secs() -> i64 {
    now_ms() / 1000
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Sortable, collision-resistant local id (time + counter + address entropy).
pub fn new_id(prefix: &str) -> String {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let salt = (&n as *const u64 as usize as u64) ^ (std::process::id() as u64).rotate_left(17);
    format!("{}_{:x}{:02x}{:04x}", prefix, t / 1000, n & 0xff, salt & 0xffff)
}

pub fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

/// Keystone's own data directory. `KEYSTONE_HOME` overrides; default `~/.keystone`.
pub fn data_dir() -> PathBuf {
    let d = std::env::var_os("KEYSTONE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".keystone"));
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Days since epoch -> YYYY-MM-DD (UTC). Howard Hinnant's civil-from-days.
pub fn day_from_unix(secs: i64) -> String {
    let z = secs.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}", y, m, d)
}

pub fn today() -> String {
    day_from_unix(now_secs())
}

pub fn days_ago(n: i64) -> String {
    day_from_unix(now_secs() - n * 86400)
}

/// Rough token estimate used everywhere Keystone has only bytes (≈4 bytes/token).
pub fn est_tokens(bytes: usize) -> i64 {
    if bytes == 0 {
        0
    } else {
        ((bytes as i64) / 4).max(1)
    }
}

/// Truncate on a char boundary, appending a marker when cut.
pub fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… [{} more bytes hidden]", &s[..end], s.len() - end)
}

/// Keep the head and tail of a long text, dropping the middle.
pub fn truncate_middle(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let half = max / 2;
    let mut a = half;
    while a > 0 && !s.is_char_boundary(a) {
        a -= 1;
    }
    let mut b = s.len() - half;
    while b < s.len() && !s.is_char_boundary(b) {
        b += 1;
    }
    format!("{}\n… [{} bytes hidden] …\n{}", &s[..a], b - a, &s[b..])
}

pub fn basename(p: &str) -> String {
    let t = p.trim_end_matches(['/', '\\']);
    t.rsplit(['/', '\\']).next().unwrap_or(t).to_string()
}

/// Locate an executable on PATH (PATHEXT-aware on Windows).
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<&str> = if cfg!(windows) {
        vec![".exe", ".cmd", ".bat", ".com"]
    } else {
        vec![""]
    };
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for ext in &exts {
            let cand = dir.join(format!("{}{}", name, ext));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Folders where package managers put command-line tools, whether or not they are on PATH. An app
/// started from the desktop keeps the PATH it was given at sign-in, so a tool installed since then
/// (or by a version manager that only edits the shell profile) is on disk but not on PATH.
fn tool_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = vec![];
    let home = home_dir();
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    // npm's global folder: beside npm itself on Windows, `<prefix>/bin` elsewhere.
    if let Some(npm) = which("npm") {
        if let Some(dir) = npm.parent() {
            dirs.push(dir.to_path_buf());
        }
    }
    if let Some(prefix) = env("NPM_CONFIG_PREFIX") {
        dirs.push(prefix.join("bin"));
        dirs.push(prefix);
    }
    if cfg!(windows) {
        if let Some(app) = env("APPDATA") {
            dirs.push(app.join("npm"));
        }
        if let Some(local) = env("LOCALAPPDATA") {
            dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
            dirs.push(local.join("pnpm"));
            dirs.push(local.join("Yarn").join("bin"));
            dirs.push(local.join("Volta").join("bin"));
        }
        if let Some(nvm) = env("NVM_SYMLINK") {
            dirs.push(nvm);
        }
        dirs.push(home.join("scoop").join("shims"));
    } else {
        dirs.push(home.join(".npm-global").join("bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/sbin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join(".yarn").join("bin"));
        dirs.push(home.join(".volta").join("bin"));
        dirs.push(home.join(".asdf").join("shims"));
        dirs.push(home.join(".mise").join("shims"));
        dirs.push(home.join(".local").join("share").join("mise").join("shims"));
        #[cfg(target_os = "macos")]
        {
            dirs.push(home.join("Library").join("pnpm"));
            dirs.push(PathBuf::from("/Applications/Antigravity.app/Contents/Resources/app/bin"));
            dirs.push(PathBuf::from("/Applications/Ollama.app/Contents/Resources"));
            dirs.push(home.join("Library/Application Support/fnm"));
            if let Ok(rd) = std::fs::read_dir(home.join("Library/Application Support/fnm/node-versions")) {
                let mut versions: Vec<PathBuf> = rd.flatten().map(|e| e.path().join("installation/bin")).filter(|p| p.is_dir()).collect();
                versions.sort();
                dirs.extend(versions.into_iter().rev());
            }
        }
        // nvm keeps one folder per Node version; take the newest that has a bin folder.
        if let Ok(rd) = std::fs::read_dir(home.join(".nvm").join("versions").join("node")) {
            let mut versions: Vec<PathBuf> = rd.flatten().map(|e| e.path().join("bin")).filter(|p| p.is_dir()).collect();
            versions.sort();
            dirs.extend(versions.into_iter().rev());
        }
        // fnm on macOS/Linux (and custom ~/.local/share/fnm installs)
        dirs.push(home.join(".local/share/fnm"));
        if let Ok(rd) = std::fs::read_dir(home.join(".local/share/fnm/node-versions")) {
            let mut versions: Vec<PathBuf> = rd.flatten().map(|e| e.path().join("installation/bin")).filter(|p| p.is_dir()).collect();
            versions.sort();
            dirs.extend(versions.into_iter().rev());
        }
    }
    if let Some(pnpm) = env("PNPM_HOME") {
        dirs.push(pnpm);
    }
    dirs.push(home.join(".local").join("bin"));
    dirs.push(home.join(".bun").join("bin"));
    dirs
}

/// Locate a command-line tool: PATH first, then the folders package managers install into.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    if let Some(p) = which(name) {
        return Some(p);
    }
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    for dir in tool_dirs() {
        for ext in exts {
            let cand = dir.join(format!("{}{}", name, ext));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// A random version-4 UUID, for CLIs that accept a caller-chosen session id.
pub fn uuid_v4() -> String {
    use std::hash::{BuildHasher, Hasher};
    // RandomState is seeded from the operating system's random source.
    let word = || {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(now_ms() as u64);
        h.finish()
    };
    let (a, b) = (word(), word());
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        (a >> 16) as u16,
        a as u16 & 0x0fff,
        ((b >> 48) as u16 & 0x3fff) | 0x8000,
        b & 0xffff_ffff_ffff
    )
}

/// On macOS/Linux, apps launched from Finder/Dock inherit a minimal launchd PATH (`/usr/bin:/bin`)
/// that omits Homebrew, nvm, volta, cargo, and `~/.local/bin`, causing `#!/usr/bin/env node` CLIs to fail.
/// Build a cached enriched PATH once and apply it to child commands.
#[cfg(not(windows))]
pub fn enriched_path_os() -> Option<std::ffi::OsString> {
    use std::sync::{Mutex, OnceLock};
    // Short TTL cache so tools installed while Keystone is running (Homebrew, fnm, Claude, etc.)
    // become usable immediately without restarting the app.
    static PATH_CACHE: OnceLock<Mutex<(std::time::Instant, std::ffi::OsString)>> = OnceLock::new();
    let cell = PATH_CACHE.get_or_init(|| Mutex::new((std::time::Instant::now() - Duration::from_secs(60), std::ffi::OsString::new())));
    let mut guard = cell.lock().unwrap_or_else(|p| p.into_inner());
    if guard.1.is_empty() || guard.0.elapsed() > Duration::from_secs(2) {
        let mut seen = std::collections::HashSet::<PathBuf>::new();
        let mut parts = Vec::<PathBuf>::new();
        let mut push_dir = |p: PathBuf| {
            if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
                parts.push(p);
            }
        };
        if let Some(cur) = std::env::var_os("PATH") {
            for d in std::env::split_paths(&cur) {
                push_dir(d);
            }
        }
        for d in tool_dirs() {
            if d.is_dir() {
                push_dir(d);
            }
        }
        guard.1 = std::env::join_paths(parts).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default());
        guard.0 = std::time::Instant::now();
    }
    Some(guard.1.clone())
}

#[cfg(windows)]
pub fn enriched_path_os() -> Option<std::ffi::OsString> {
    None
}

/// Build a Command that never flashes a console window on Windows and carries an enriched PATH on macOS/Linux.
pub fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        if let Some(path) = enriched_path_os() {
            c.env("PATH", path);
        }
    }
    c
}

/// Run a short command and capture stdout (trimmed), killing it after `timeout`.
pub fn run_capture(program: &Path, args: &[&str], cwd: Option<&Path>, timeout: Duration) -> Option<String> {
    let mut c = command(program);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    let mut child = c.spawn().ok()?;
    let start = Instant::now();
    // Drain stdout on a helper thread so a chatty child can't block on a full pipe.
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut out, &mut s);
        s
    });
    let mut err = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err.as_mut() {
            let _ = std::io::Read::read_to_string(e, &mut s);
        }
        s
    });
    let exit_ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) => {
                if start.elapsed() > timeout {
                    kill_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return None,
        }
    };
    let _ = exit_ok;
    let stdout = reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    let text = if stdout.trim().is_empty() { stderr } else { stdout };
    Some(text.trim().to_string())
}

/// Like `run_capture`, but also returns whether the command exited successfully (exit code 0)
/// plus combined stdout + stderr.
pub fn run_capture_status(program: &Path, args: &[&str], cwd: Option<&Path>, timeout: Duration) -> Option<(bool, String)> {
    let mut c = command(program);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    let mut child = c.spawn().ok()?;
    let start = Instant::now();
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut out, &mut s);
        s
    });
    let mut err = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err.as_mut() {
            let _ = std::io::Read::read_to_string(e, &mut s);
        }
        s
    });
    let exit_ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) => {
                if start.elapsed() > timeout {
                    kill_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return None,
        }
    };
    let stdout = reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    let combined = format!("{}\n{}", stdout.trim(), stderr.trim()).trim().to_string();
    Some((exit_ok, combined))
}

/// Kill a process and all its descendants (CLI shims spawn node -> native binaries).
pub fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let tk = PathBuf::from(sys).join("System32").join("taskkill.exe");
        let _ = command(&tk)
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("pkill")
            .args(["-TERM", "-P", &pid.to_string()])
            .status();
        let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
    }
}

pub fn fmt_tokens(n: i64) -> String {
    let a = n.abs() as f64;
    if a >= 1e9 {
        format!("{:.2}B", n as f64 / 1e9)
    } else if a >= 1e6 {
        format!("{:.2}M", n as f64 / 1e6)
    } else if a >= 1e3 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(day_from_unix(0), "1970-01-01");
        assert_eq!(day_from_unix(1_700_000_000), "2023-11-14");
        assert_eq!(day_from_unix(951_782_400), "2000-02-29");
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        let s = "héllo wörld ".repeat(50);
        let t = truncate(&s, 17);
        assert!(t.starts_with("héllo"));
        let m = truncate_middle(&s, 40);
        assert!(m.contains("hidden"));
    }
}

/// Open a web address in the user's default browser. Only http and https are accepted, and the
/// address is passed as a single argument (never through a shell), so it cannot carry a command.
pub fn open_url(url: &str) -> Result<(), String> {
    let ok = (url.starts_with("http://") || url.starts_with("https://")) && url.len() < 2048 && !url.chars().any(|c| c.is_control() || c == '"');
    if !ok {
        return Err("Only http and https links can be opened".into());
    }
    #[cfg(windows)]
    let res = command(Path::new("rundll32")).args(["url.dll,FileProtocolHandler", url]).spawn();
    #[cfg(target_os = "macos")]
    let res = Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let res = Command::new("xdg-open").arg(url).spawn();
    res.map(|_| ()).map_err(|e| format!("Couldn't open the browser: {}", e))
}

/// Show a file or folder in the system file manager. `root` is a registered project folder and
/// `rel` an optional path inside it; anything that resolves outside the project is refused.
pub fn reveal_in_file_manager(root: &Path, rel: &str) -> Result<(), String> {
    let root = root.canonicalize().map_err(|_| "That project folder no longer exists".to_string())?;
    let target = if rel.is_empty() { root.clone() } else { root.join(rel).canonicalize().map_err(|_| "That file no longer exists".to_string())? };
    if !target.starts_with(&root) {
        return Err("That path is outside the project".into());
    }
    // Windows canonical paths carry a \\?\ prefix that Explorer does not accept.
    let shown = target.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    let is_dir = target.is_dir();
    #[cfg(windows)]
    let res = if is_dir { command(Path::new("explorer")).arg(&shown).spawn() } else { command(Path::new("explorer")).arg("/select,").arg(&shown).spawn() };
    #[cfg(target_os = "macos")]
    let res = if is_dir { Command::new("open").arg(&shown).spawn() } else { Command::new("open").arg("-R").arg(&shown).spawn() };
    #[cfg(all(unix, not(target_os = "macos")))]
    let res = {
        let dir = if is_dir { target.clone() } else { target.parent().map(|p| p.to_path_buf()).unwrap_or(target.clone()) };
        let _ = &shown;
        Command::new("xdg-open").arg(dir).spawn()
    };
    res.map(|_| ()).map_err(|e| format!("Couldn't open the file manager: {}", e))
}
