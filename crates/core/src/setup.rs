//! Installing and removing seat CLIs when the user asks for it.
//!
//! A request names a seat and an action, nothing else. The command that runs is the fixed
//! `npm install -g <package>` / `npm uninstall -g <package>` for that seat (see `seats::npm_package`),
//! so the API cannot be used to run anything of the caller's choosing. Removal is only offered for
//! a copy npm itself installed; a CLI that came from its own installer is left alone.

use serde::Serialize;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::seats::{npm_package, Seat};
use crate::util::{command, find_tool, kill_tree, now_ms};
use crate::Engine;

const LOG_MAX: usize = 16_000;
const TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub seat: String,
    /// install | uninstall
    pub action: String,
    pub command: String,
    /// running | ok | failed
    pub state: String,
    /// What the command printed, newest last, capped.
    pub log: String,
    /// One line for the user once it has finished.
    pub message: String,
    pub started_ms: i64,
    pub finished_ms: i64,
}

/// The most recent job per seat. Kept in memory only.
#[derive(Default)]
pub struct Jobs {
    inner: Mutex<HashMap<String, Job>>,
}

impl Jobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Job>> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn all(&self) -> HashMap<String, Job> {
        self.lock().clone()
    }
    fn running(&self) -> bool {
        self.lock().values().any(|j| j.state == "running")
    }
    fn append(&self, seat: &str, line: &str) {
        if let Some(j) = self.lock().get_mut(seat) {
            j.log.push_str(line);
            j.log.push('\n');
            if j.log.len() > LOG_MAX {
                let mut cut = j.log.len() - LOG_MAX;
                while !j.log.is_char_boundary(cut) {
                    cut += 1;
                }
                j.log.drain(..cut);
            }
        }
    }
    fn finish(&self, seat: &str, ok: bool, message: String) {
        if let Some(j) = self.lock().get_mut(seat) {
            j.state = if ok { "ok" } else { "failed" }.into();
            j.message = message;
            j.finished_ms = now_ms();
        }
    }
}

/// Drop terminal colour codes and carriage-return progress redraws from a line of tool output.
fn clean(line: &str) -> String {
    // Windows tools end lines with \r\n; only a \r inside the line is a progress redraw.
    let line = line.trim_end_matches(['\r', '\n']);
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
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
        } else if c == '\r' {
            out.clear();
        } else if !c.is_control() || c == '\t' {
            out.push(c);
        }
    }
    out.trim_end().to_string()
}

/// Run a program to completion, handing each line it prints (stdout and stderr) to `on_line`.
/// Returns whether it exited successfully. Killed, with its children, after `timeout`.
pub fn run_logged(program: &Path, args: &[&str], timeout: Duration, on_line: impl Fn(&str) + Send + Sync + 'static) -> Result<bool, String> {
    let mut cmd = command(program);
    // Ensure sibling binaries (e.g. `node` beside `npm` under nvm/fnm/Homebrew) are always on PATH.
    if let Some(dir) = program.parent() {
        let cur = cmd
            .get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new("PATH"))
            .and_then(|(_, v)| v.map(|x| x.to_os_string()))
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        let mut parts = vec![dir.to_path_buf()];
        parts.extend(std::env::split_paths(&cur));
        if let Ok(joined) = std::env::join_paths(parts) {
            cmd.env("PATH", joined);
        }
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("NO_COLOR", "1")
        .env("npm_config_fund", "false")
        .env("npm_config_audit", "false")
        .env("npm_config_progress", "false")
        .env("npm_config_update_notifier", "false");
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start {}: {}", program.display(), e))?;
    let on_line = Arc::new(on_line);
    fn pump(src: Option<impl Read + Send + 'static>, on_line: Arc<dyn Fn(&str) + Send + Sync>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let Some(src) = src else { return };
            let mut reader = BufReader::new(src);
            let mut buf: Vec<u8> = vec![];
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let line = clean(&String::from_utf8_lossy(&buf));
                if !line.is_empty() {
                    on_line(&line);
                }
            }
        })
    }
    let a = pump(child.stdout.take(), on_line.clone());
    let b = pump(child.stderr.take(), on_line.clone());
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if started.elapsed() > timeout {
                    kill_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("Stopped after {} minutes without finishing.", timeout.as_secs() / 60));
                }
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(e) => return Err(format!("Lost track of the process: {}", e)),
        }
    };
    let _ = a.join();
    let _ = b.join();
    Ok(status.success())
}

/// Start installing or removing a seat's CLI. Returns at once; progress is in `Jobs`.
pub fn start(eng: &Arc<Engine>, seat_id: &str, action: &str) -> Result<Job, String> {
    if action != "install" && action != "uninstall" {
        return Err("Unknown action".into());
    }
    let seat = eng.seats(true).into_iter().find(|s| s.id == seat_id).ok_or("No such seat")?;
    let pkg = npm_package(&seat.id).ok_or_else(|| format!("Keystone can't {} {} for you.", action, seat.name))?;
    let setup = if action == "install" { &seat.install } else { &seat.uninstall };
    if !setup.available {
        let fallback = if action == "install" { format!("{} is already installed.", seat.name) } else { format!("{} isn't installed.", seat.name) };
        return Err(if setup.reason.is_empty() { fallback } else { setup.reason.clone() });
    }
    let npm = find_tool("npm").ok_or("npm isn't installed yet. Use the Set up wizard to install Node.js automatically.")?;
    if action == "uninstall" && !eng.hub.running_ids().is_empty() {
        return Err("A thread is still running. Stop it first, then remove the CLI.".into());
    }
    if eng.setup.running() {
        return Err("Another install or removal is still running. Wait for it to finish.".into());
    }
    let job = Job {
        seat: seat.id.clone(),
        action: action.to_string(),
        command: setup.command.clone(),
        state: "running".into(),
        log: String::new(),
        message: String::new(),
        started_ms: now_ms(),
        finished_ms: 0,
    };
    eng.setup.lock().insert(seat.id.clone(), job.clone());

    let eng2 = eng.clone();
    let id = seat.id.clone();
    let name = seat.name.clone();
    let verb = action.to_string();
    std::thread::spawn(move || {
        let log_eng = eng2.clone();
        let log_id = id.clone();
        let npm_args: Vec<&str> = if verb == "install" {
            vec!["install", "-g", "--include=optional", pkg]
        } else {
            vec![verb.as_str(), "-g", pkg]
        };
        let res = run_logged(&npm, &npm_args, TIMEOUT, move |line| log_eng.setup.append(&log_id, line));
        let now = eng2.seats(true).into_iter().find(|s| s.id == id);
        let installed = now.as_ref().map(|s| s.installed).unwrap_or(false);
        let (ok, message) = match (res, verb.as_str()) {
            (Err(e), _) => (false, e),
            (Ok(false), "install") => (false, format!("npm couldn't install {}. The output below says why.", name)),
            (Ok(false), _) => (false, format!("npm couldn't remove {}. The output below says why.", name)),
            (Ok(true), "install") if installed => (true, format!("{} is installed. Next: sign in.", name)),
            (Ok(true), "install") => (
                false,
                format!("npm finished, but the {} command still isn't on PATH. npm's global folder may be missing from PATH; restart Keystone after fixing it.", name),
            ),
            (Ok(true), _) if installed => (
                true,
                format!("Removed the npm copy. Another copy of {} is still on this machine at {}.", name, now.map(|s| s.path).unwrap_or_default()),
            ),
            (Ok(true), _) => (true, format!("{} is removed. Your sign-in and its settings folder were left in place.", name)),
        };
        eng2.setup.finish(&id, ok, message);
    });
    Ok(job)
}

// ---------------------------------------------------------------------------------------------
// Setup steps that need a terminal: signing in, signing out, a test message, and Ollama's
// installer and model downloads. Each is a fixed command for a known seat. The request picks a
// seat and an action by name; the only free text is an Ollama model name, which is checked.

/// A short prompt with no characters a shell would treat specially.
pub const TEST_PROMPT: &str = "Reply with the single word ready";

pub const OLLAMA_INSTALL_WINDOWS: &str = "irm https://ollama.com/install.ps1 | iex";
pub const OLLAMA_INSTALL_UNIX: &str = "curl -fsSL https://ollama.com/install.sh | sh";
pub const ANTIGRAVITY_INSTALL_WINDOWS: &str = "irm https://antigravity.google/cli/install.ps1 | iex";
pub const ANTIGRAVITY_INSTALL_UNIX: &str = "curl -fsSL https://antigravity.google/cli/install.sh | bash";
pub const CLAUDE_INSTALL_WINDOWS: &str = "irm https://claude.ai/install.ps1 | iex";
pub const CLAUDE_INSTALL_UNIX: &str = "curl -fsSL https://claude.ai/install.sh | bash";

pub fn ollama_install_command() -> &'static str {
    if cfg!(windows) {
        OLLAMA_INSTALL_WINDOWS
    } else {
        OLLAMA_INSTALL_UNIX
    }
}

pub fn antigravity_install_command() -> &'static str {
    if cfg!(windows) {
        ANTIGRAVITY_INSTALL_WINDOWS
    } else {
        ANTIGRAVITY_INSTALL_UNIX
    }
}

/// Automated install command when `npm` isn't available yet (used inside the guided setup terminal).
pub fn bootstrap_install_command(seat_id: &str, pkg: &str) -> String {
    if seat_id == "claude" {
        return if cfg!(windows) { CLAUDE_INSTALL_WINDOWS } else { CLAUDE_INSTALL_UNIX }.to_string();
    }
    if cfg!(windows) {
        format!(
            "winget install --id OpenJS.NodeJS.LTS -e --accept-package-agreements --accept-source-agreements; $env:PATH = [Environment]::GetEnvironmentVariable('PATH','Machine') + ';' + [Environment]::GetEnvironmentVariable('PATH','User') + ';C:\\Program Files\\nodejs'; npm install -g --include=optional {}",
            pkg
        )
    } else if find_tool("brew").is_some() {
        format!("brew install node && npm install -g --include=optional {}", pkg)
    } else {
        format!(
            "export FNM_DIR=\"$HOME/.local/share/fnm\" && curl -fsSL https://fnm.vercel.app/install | bash -s -- --install-dir \"$FNM_DIR\" --skip-shell --force-install && export PATH=\"$FNM_DIR:$PATH\" && eval \"$(\"$FNM_DIR/fnm\" env --shell bash)\" && fnm install --lts && npm install -g --include=optional {}",
            pkg
        )
    }
}

/// Which terminal actions a seat offers right now.
pub fn actions_for(seat: &Seat) -> Vec<String> {
    let list: &[&str] = match (seat.id.as_str(), seat.installed) {
        ("ollama", false) => &["install"],
        ("ollama", true) => &["start", "pull", "test"],
        ("antigravity", false) => &["install"],
        ("antigravity", true) => &["login", "login-device", "logout", "test"],
        ("claude" | "codex" | "gemini" | "copilot", false) => &["install"],
        (_, false) => &[],
        ("claude", true) => &["login", "logout", "test"],
        ("codex", true) => &["login", "login-device", "logout", "test"],
        ("gemini", true) => &["login", "logout", "test"],
        ("copilot", true) => &["login", "open", "test"],
        _ => &[],
    };
    list.iter().map(|s| s.to_string()).collect()
}

pub fn valid_model_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && name.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false)
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'))
}

#[derive(Debug, Clone, PartialEq)]
pub struct TermCmd {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The command as the user would type it.
    pub display: String,
}

/// The exact command a terminal action runs.
pub fn terminal_command(seat: &Seat, action: &str, model: &str) -> Result<TermCmd, String> {
    if !actions_for(seat).iter().any(|a| a == action) || action == "start" {
        return Err(format!("{} doesn't have that setup step.", seat.name));
    }
    if (seat.id == "ollama" || seat.id == "antigravity" || npm_package(&seat.id).is_some()) && action == "install" {
        let (win_cmd, unix_cmd) = if seat.id == "antigravity" {
            (ANTIGRAVITY_INSTALL_WINDOWS.to_string(), ANTIGRAVITY_INSTALL_UNIX.to_string())
        } else if seat.id == "ollama" {
            (OLLAMA_INSTALL_WINDOWS.to_string(), OLLAMA_INSTALL_UNIX.to_string())
        } else if let Some(pkg) = npm_package(&seat.id) {
            let cmd = if find_tool("npm").is_some() {
                format!("npm install -g --include=optional {}", pkg)
            } else {
                bootstrap_install_command(&seat.id, pkg)
            };
            (cmd.clone(), cmd)
        } else {
            return Err("No automated installer for this seat.".into());
        };
        return Ok(if cfg!(windows) {
            let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
            TermCmd {
                program: Path::new(&sys).join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"),
                args: ["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &win_cmd].iter().map(|s| s.to_string()).collect(),
                display: win_cmd,
            }
        } else {
            TermCmd { program: PathBuf::from("/bin/sh"), args: vec!["-c".into(), unix_cmd.clone()], display: unix_cmd }
        });
    }
    if seat.id == "gemini" && action == "logout" {
        return Ok(if cfg!(windows) {
            let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
            let ps_cmd = "Remove-Item -Force -ErrorAction SilentlyContinue \"$env:USERPROFILE\\.gemini\\oauth_creds.json\",\"$env:USERPROFILE\\.gemini\\google_accounts.json\"; Write-Output 'Signed out of Gemini CLI.'";
            TermCmd {
                program: Path::new(&sys).join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"),
                args: ["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", ps_cmd].iter().map(|s| s.to_string()).collect(),
                display: "Remove cached Gemini CLI credentials".into(),
            }
        } else {
            let sh_cmd = "rm -f \"$HOME/.gemini/oauth_creds.json\" \"$HOME/.gemini/google_accounts.json\" && echo 'Signed out of Gemini CLI.'";
            TermCmd {
                program: PathBuf::from("/bin/sh"),
                args: vec!["-c".into(), sh_cmd.into()],
                display: "rm -f ~/.gemini/oauth_creds.json ~/.gemini/google_accounts.json".into(),
            }
        });
    }
    let bin = match seat.id.as_str() {
        "claude" => "claude",
        "codex" => "codex",
        "gemini" => "gemini",
        "antigravity" => "agy",
        "copilot" => "copilot",
        "ollama" => "ollama",
        _ => return Err("No such seat".into()),
    };
    let model = model.trim();
    let args: Vec<&str> = match (seat.id.as_str(), action) {
        ("claude", "login") => vec!["auth", "login"],
        ("claude", "logout") => vec!["auth", "logout"],
        ("claude", "test") => vec!["-p", TEST_PROMPT],
        ("codex", "login") => vec!["login"],
        ("codex", "login-device") => vec!["login", "--device-auth"],
        ("codex", "logout") => vec!["logout"],
        ("codex", "test") => vec!["exec", "--skip-git-repo-check", TEST_PROMPT],
        ("antigravity", "login") => vec!["login"],
        ("antigravity", "login-device") => vec!["login", "--no-browser"],
        ("antigravity", "logout") => vec!["logout"],
        ("antigravity", "test") => vec!["-p", TEST_PROMPT, "--output-format", "text"],
        // Gemini signs in from its own first screen; there is no separate login command.
        ("gemini", "login") => vec!["--skip-trust"],
        ("gemini", "test") => {
            if let Some(m) = seat.models.iter().find(|m| m.tier == "light").or_else(|| seat.models.first()) {
                vec!["--skip-trust", "-m", m.id.as_str(), "-p", TEST_PROMPT]
            } else {
                vec!["--skip-trust", "-p", TEST_PROMPT]
            }
        }
        ("copilot", "login") => vec!["login"],
        ("copilot", "open") => vec![],
        ("copilot", "test") => vec!["--no-auto-update", "-p", TEST_PROMPT],
        ("ollama", "pull") | ("ollama", "test") => {
            let name = if model.is_empty() && action == "test" { seat.models.first().map(|m| m.id.as_str()).unwrap_or("") } else { model };
            if name.is_empty() {
                return Err(if action == "test" { "Download a model first.".into() } else { "Type a model name, such as llama3.2:3b.".into() });
            }
            if !valid_model_name(name) {
                return Err("That doesn't look like a model name. Use the form name:tag, such as llama3.2:3b.".into());
            }
            return Ok(TermCmd {
                program: PathBuf::from(&seat.path),
                args: if action == "pull" { vec!["pull".into(), name.into()] } else { vec!["run".into(), name.into(), TEST_PROMPT.into()] },
                display: if action == "pull" { format!("ollama pull {}", name) } else { format!("ollama run {} \"{}\"", name, TEST_PROMPT) },
            });
        }
        _ => return Err(format!("{} doesn't have that setup step.", seat.name)),
    };
    let display = std::iter::once(bin.to_string()).chain(args.iter().map(|a| if a.contains(' ') { format!("\"{}\"", a) } else { a.to_string() })).collect::<Vec<_>>().join(" ");
    Ok(TermCmd { program: PathBuf::from(&seat.path), args: args.iter().map(|a| a.to_string()).collect(), display })
}

/// An empty folder for setup terminals to run in, so a CLI started there has nothing to read.
pub fn setup_dir(data_dir: &Path) -> PathBuf {
    let dir = data_dir.join("setup");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Open a terminal for a setup step.
pub fn open_terminal(eng: &Arc<Engine>, seat_id: &str, action: &str, model: &str, cols: u16, rows: u16) -> Result<Arc<crate::term::Session>, String> {
    let seat = eng.seats(false).into_iter().find(|s| s.id == seat_id).ok_or("No such seat")?;
    let cmd = terminal_command(&seat, action, model)?;
    if matches!(action, "logout") && !eng.hub.running_ids().is_empty() {
        return Err("A thread is still running. Stop it first, then sign out.".into());
    }
    // One terminal per seat: starting a step ends the previous one.
    eng.terms.close_seat(&seat.id);
    eng.terms.spawn(&seat.id, action, &cmd.display, &cmd.program, &cmd.args, &setup_dir(&eng.data_dir), cols, rows)
}

/// Start the Ollama server in the background and wait for it to answer.
pub fn start_ollama(eng: &Arc<Engine>) -> Result<(), String> {
    let seat = eng.seats(false).into_iter().find(|s| s.id == "ollama").ok_or("No such seat")?;
    let bin = if seat.path.is_empty() { find_tool("ollama") } else { Some(PathBuf::from(&seat.path)) }.ok_or("Ollama isn't installed yet.")?;
    let base = crate::seats::ollama_base(&eng.store);
    let up = |ms: u64| ureq::AgentBuilder::new().timeout(Duration::from_millis(ms)).build().get(&format!("{}/api/version", base)).call().is_ok();
    if up(800) {
        return Ok(());
    }
    command(&bin)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Couldn't start Ollama: {}", e))?;
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(400));
        if up(600) {
            return Ok(());
        }
    }
    Err(format!("Ollama was started but isn't answering at {} yet. Give it a moment, then check again.", base))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_strips_colour_and_redraws() {
        assert_eq!(clean("\u{1b}[32madded\u{1b}[0m 12 packages\r\n"), "added 12 packages");
        assert_eq!(clean("\u{1b}[32madded\u{1b}[0m 12 packages\n"), "added 12 packages");
        assert_eq!(clean("10%\r50%\rdone"), "done");
    }

    #[test]
    fn run_logged_collects_both_streams_and_exit_status() {
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = lines.clone();
        #[cfg(windows)]
        let (prog, args) = (std::path::PathBuf::from("cmd"), vec!["/c", "echo one& echo two 1>&2"]);
        #[cfg(not(windows))]
        let (prog, args) = (std::path::PathBuf::from("sh"), vec!["-c", "echo one; echo two 1>&2"]);
        let ok = run_logged(&prog, &args, Duration::from_secs(20), move |l| sink.lock().unwrap().push(l.to_string())).unwrap();
        assert!(ok);
        let mut got = lines.lock().unwrap().clone();
        got.sort();
        assert_eq!(got, vec!["one".to_string(), "two".to_string()]);

        #[cfg(windows)]
        let (prog, args) = (std::path::PathBuf::from("cmd"), vec!["/c", "exit 3"]);
        #[cfg(not(windows))]
        let (prog, args) = (std::path::PathBuf::from("sh"), vec!["-c", "exit 3"]);
        assert!(!run_logged(&prog, &args, Duration::from_secs(20), |_| {}).unwrap());
    }

    #[test]
    fn npm_managed_recognises_both_layouts() {
        use crate::seats::npm_managed;
        let base = std::env::temp_dir().join(format!("ks-npm-{}", crate::util::new_id("t")));
        // Windows layout: launcher and node_modules side by side.
        let win = base.join("win");
        std::fs::create_dir_all(win.join("node_modules").join("@google").join("gemini-cli")).unwrap();
        assert!(npm_managed(&win.join("gemini.cmd"), "@google/gemini-cli"));
        assert!(!npm_managed(&win.join("gemini.cmd"), "@github/copilot"));
        // Unix layout: prefix/bin/launcher, prefix/lib/node_modules/package.
        let unix = base.join("unix");
        std::fs::create_dir_all(unix.join("bin")).unwrap();
        std::fs::create_dir_all(unix.join("lib").join("node_modules").join("@openai").join("codex")).unwrap();
        assert!(npm_managed(&unix.join("bin").join("codex"), "@openai/codex"));
        // A CLI from its own installer has no package folder nearby.
        let own = base.join("own");
        std::fs::create_dir_all(&own).unwrap();
        assert!(!npm_managed(&own.join("claude.exe"), "@anthropic-ai/claude-code"));
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod id_tests {
    #[test]
    fn uuid_v4_has_the_standard_shape() {
        let a = crate::util::uuid_v4();
        let b = crate::util::uuid_v4();
        assert_ne!(a, b);
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.iter().map(|p| p.len()).collect::<Vec<_>>(), vec![8, 4, 4, 4, 12]);
        assert!(parts[2].starts_with('4'));
        assert!(matches!(parts[3].chars().next(), Some('8' | '9' | 'a' | 'b')));
        assert!(a.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
    }
}

#[cfg(test)]
mod term_tests {
    use super::*;

    fn seat(id: &str, installed: bool) -> Seat {
        let mut s = Seat::default();
        s.id = id.into();
        s.name = id.into();
        s.kind = "agent".into();
        s.installed = installed;
        s.path = format!("/bin/{}", id);
        s
    }

    #[test]
    fn terminal_commands_are_fixed_per_seat() {
        let c = terminal_command(&seat("claude", true), "login", "").unwrap();
        assert_eq!(c.args, ["auth", "login"]);
        assert_eq!(c.display, "claude auth login");
        assert_eq!(terminal_command(&seat("codex", true), "login-device", "").unwrap().display, "codex login --device-auth");
        assert_eq!(terminal_command(&seat("codex", true), "logout", "").unwrap().display, "codex logout");
        let t = terminal_command(&seat("gemini", true), "test", "").unwrap();
        assert_eq!(t.args, ["--skip-trust", "-p", TEST_PROMPT]);
        assert!(t.display.ends_with("\"Reply with the single word ready\""));
        let mut gem_with_models = seat("gemini", true);
        gem_with_models.models.push(crate::seats::ModelInfo {
            id: "gemini-3.5-flash-lite".into(),
            label: "Gemini 3.5 Flash-Lite".into(),
            tier: "light".into(),
            ctx: 1_048_576,
            badge: String::new(),
            input_per_m: None,
            output_per_m: None,
            cache_read_per_m: None,
            price_label: String::new(),
            price_source: String::new(),
        });
        let tm = terminal_command(&gem_with_models, "test", "").unwrap();
        assert_eq!(tm.args, ["--skip-trust", "-m", "gemini-3.5-flash-lite", "-p", TEST_PROMPT]);
        let cp = terminal_command(&seat("copilot", true), "test", "").unwrap();
        assert_eq!(cp.args, ["--no-auto-update", "-p", TEST_PROMPT]);
        assert_eq!(terminal_command(&seat("antigravity", false), "install", "").unwrap().display, antigravity_install_command());
        assert_eq!(terminal_command(&seat("antigravity", true), "login", "").unwrap().display, "agy login");
        assert_eq!(terminal_command(&seat("antigravity", true), "login-device", "").unwrap().display, "agy login --no-browser");
        assert_eq!(terminal_command(&seat("antigravity", true), "logout", "").unwrap().display, "agy logout");
        assert_eq!(terminal_command(&seat("antigravity", true), "test", "").unwrap().args, ["-p", TEST_PROMPT, "--output-format", "text"]);
        // Every CLI seat supports automated install even when npm is missing.
        for id in ["claude", "codex", "gemini", "copilot", "antigravity", "ollama"] {
            let cmd = terminal_command(&seat(id, false), "install", "").unwrap();
            assert!(!cmd.display.trim().is_empty(), "empty install command for {}", id);
        }
        // Nothing to run for a missing CLI login, an unknown step, or another seat's step.
        assert!(terminal_command(&seat("claude", false), "login", "").is_err());
        assert!(terminal_command(&seat("claude", true), "rm -rf", "").is_err());
        assert!(terminal_command(&seat("gemini", true), "logout", "").is_ok());
        assert!(terminal_command(&seat("ollama", true), "start", "").is_err());
    }

    #[test]
    fn ollama_model_names_are_checked() {
        let o = seat("ollama", true);
        assert_eq!(terminal_command(&o, "pull", " llama3.2:3b ").unwrap().args, ["pull", "llama3.2:3b"]);
        assert!(terminal_command(&o, "pull", "hf.co/org/Model-GGUF:Q4_K_M").is_ok());
        for bad in ["", "x; rm -rf /", "a b", "--insecure", "a&b", "a|b", "$(x)", "a\"b"] {
            assert!(terminal_command(&o, "pull", bad).is_err(), "{:?} should be refused", bad);
        }
        assert!(terminal_command(&o, "test", "").is_err());
        assert_eq!(terminal_command(&seat("ollama", false), "install", "").unwrap().display, ollama_install_command());
        assert!(TEST_PROMPT.chars().all(|c| c.is_ascii_alphabetic() || c == ' '));
    }
}
