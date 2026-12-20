//! Terminal sessions shown inside the app, so a CLI's own sign-in screen (browser hand-off, one-time
//! code, arrow-key menus) works without leaving Keystone.
//!
//! A session is a real pseudo-terminal: the program believes it is talking to a terminal window.
//! What it prints is kept in a bounded buffer that the UI long-polls; keys typed in the UI are
//! written back. Which program runs is decided by `setup::terminal_command`, never by the request.

use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::util::{now_ms, uuid_v4};

const BUF_MAX: usize = 512 * 1024;
const MAX_LIVE: usize = 12;

struct Out {
    buf: Vec<u8>,
    /// Stream offset of `buf[0]`: output older than this was dropped to stay within `BUF_MAX`.
    base: u64,
    exited: bool,
    code: Option<u32>,
    ended_at: Option<Instant>,
}

pub struct Session {
    pub id: String,
    pub seat: String,
    pub action: String,
    /// The command as the user would type it, for display.
    pub command: String,
    pub started_ms: i64,
    out: Mutex<Out>,
    cond: Condvar,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Session {
    pub fn info(&self) -> Value {
        let o = lock(&self.out);
        json!({ "id": self.id, "seat": self.seat, "action": self.action, "command": self.command, "started_ms": self.started_ms, "exited": o.exited, "code": o.code })
    }

    /// Output after stream offset `after`, waiting up to `wait` for some to arrive.
    pub fn read(&self, after: u64, wait: Duration) -> Value {
        let deadline = Instant::now() + wait;
        let mut o = lock(&self.out);
        loop {
            let end = o.base + o.buf.len() as u64;
            if end > after || o.exited {
                let from = after.max(o.base);
                let slice = &o.buf[(from - o.base) as usize..];
                return json!({ "data": base64(slice), "next": end, "skipped": from > after, "exited": o.exited, "code": o.code });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return json!({ "data": "", "next": end, "skipped": false, "exited": false, "code": null });
            }
            o = self.cond.wait_timeout(o, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    pub fn write(&self, data: &[u8]) -> Result<(), String> {
        let mut w = lock(&self.writer);
        let w = w.as_mut().ok_or("That program has finished")?;
        w.write_all(data).and_then(|_| w.flush()).map_err(|e| format!("Couldn't send input: {}", e))
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Some(m) = lock(&self.master).as_ref() {
            let _ = m.resize(PtySize { rows: rows.clamp(4, 200), cols: cols.clamp(20, 400), pixel_width: 0, pixel_height: 0 });
        }
    }

    /// Stop the program. Closing the terminal also ends anything it started.
    pub fn kill(&self) {
        if let Some(k) = lock(&self.killer).as_mut() {
            let _ = k.kill();
        }
        lock(&self.writer).take();
        lock(&self.master).take();
    }

    fn push(&self, bytes: &[u8]) {
        let mut o = lock(&self.out);
        o.buf.extend_from_slice(bytes);
        if o.buf.len() > BUF_MAX {
            let cut = o.buf.len() - BUF_MAX;
            o.buf.drain(..cut);
            o.base += cut as u64;
        }
        self.cond.notify_all();
    }
}

#[derive(Default)]
pub struct Sessions {
    map: Mutex<HashMap<String, Arc<Session>>>,
}

impl Sessions {
    pub fn get(&self, id: &str) -> Option<Arc<Session>> {
        lock(&self.map).get(id).cloned()
    }
    pub fn close(&self, id: &str) {
        if let Some(s) = lock(&self.map).remove(id) {
            s.kill();
        }
    }
    /// Stop every session for a seat (its sign-in finished, or the dialog closed).
    pub fn close_seat(&self, seat: &str) {
        let ids: Vec<String> = lock(&self.map).values().filter(|s| s.seat == seat).map(|s| s.id.clone()).collect();
        for id in ids {
            self.close(&id);
        }
    }

    /// Start the user's interactive shell in `cwd`.
    pub fn spawn_shell(&self, owner: &str, cwd: &Path, cols: u16, rows: u16) -> Result<Arc<Session>, String> {
        let (program, args, label): (std::path::PathBuf, Vec<String>, String) = if cfg!(windows) {
            if let Some(pwsh) = crate::util::which("pwsh") {
                (pwsh, vec!["-NoLogo".into()], "pwsh".into())
            } else if let Some(ps) = crate::util::which("powershell") {
                (ps, vec!["-NoLogo".into()], "powershell".into())
            } else {
                let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
                (Path::new(&sys).join("System32").join("cmd.exe"), vec![], "cmd".into())
            }
        } else {
            let fallback = if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/bash" };
            let sh = std::env::var("SHELL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| fallback.into());
            let p = std::path::PathBuf::from(&sh);
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("sh").to_string();
            let args = if cfg!(target_os = "macos") && (name == "zsh" || name == "bash") {
                vec!["-l".into()]
            } else {
                vec![]
            };
            (p, args, name)
        };
        self.spawn(owner, "shell", &label, &program, &args, cwd, cols, rows)
    }

    /// Start `program` in a new pseudo-terminal.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(&self, seat: &str, action: &str, display: &str, program: &Path, args: &[String], cwd: &Path, cols: u16, rows: u16) -> Result<Arc<Session>, String> {
        {
            // Forget sessions that ended a while ago, and refuse to pile up live ones.
            let mut map = lock(&self.map);
            map.retain(|_, s| lock(&s.out).ended_at.map(|t| t.elapsed() < Duration::from_secs(600)).unwrap_or(true));
            if map.values().filter(|s| !lock(&s.out).exited).count() >= MAX_LIVE {
                return Err("Too many setup terminals are open. Close one first.".into());
            }
        }
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize { rows: rows.clamp(4, 200), cols: cols.clamp(20, 400), pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("Couldn't open a terminal: {}", e))?;

        // npm installs CLIs on Windows as .cmd launchers, which only the command interpreter can
        // run. The launcher's folder goes on PATH and the bare name is used, so no path needs quoting.
        let ext = program.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let mut cmd = if cfg!(windows) && (ext == "cmd" || ext == "bat") {
            let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
            let mut c = CommandBuilder::new(Path::new(&sys).join("System32").join("cmd.exe"));
            c.args(["/d", "/c"]);
            c.arg(program.file_stem().unwrap_or_default());
            if let Some(dir) = program.parent() {
                let path = std::env::var_os("PATH").unwrap_or_default();
                let mut parts = vec![dir.to_path_buf()];
                parts.extend(std::env::split_paths(&path));
                if let Ok(joined) = std::env::join_paths(parts) {
                    c.env("PATH", joined);
                }
            }
            c
        } else {
            CommandBuilder::new(program)
        };
        cmd.args(args);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if let Some(enriched) = crate::util::enriched_path_os() {
            cmd.env("PATH", enriched);
        }

        let mut child = pair.slave.spawn_command(cmd).map_err(|e| format!("Couldn't start {}: {}", display, e))?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| format!("Couldn't read the terminal: {}", e))?;
        let writer = pair.master.take_writer().map_err(|e| format!("Couldn't write to the terminal: {}", e))?;
        let killer = child.clone_killer();

        let session = Arc::new(Session {
            id: format!("term_{}", uuid_v4()),
            seat: seat.to_string(),
            action: action.to_string(),
            command: display.to_string(),
            started_ms: now_ms(),
            out: Mutex::new(Out { buf: Vec::new(), base: 0, exited: false, code: None, ended_at: None }),
            cond: Condvar::new(),
            writer: Mutex::new(Some(writer)),
            master: Mutex::new(Some(pair.master)),
            killer: Mutex::new(Some(killer)),
        });

        let s = session.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            // Windows opens a pseudo-terminal by asking where the cursor is and waits for the
            // answer before it runs anything. Answer that first question here, so the program
            // starts even if no window is showing it yet; later questions go to the UI's terminal.
            let mut greeted = !cfg!(windows);
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut data = &chunk[..n];
                        let mut rest: Vec<u8>;
                        if !greeted {
                            const ASK: &[u8] = b"\x1b[6n";
                            if let Some(i) = data.windows(ASK.len()).position(|w| w == ASK) {
                                greeted = true;
                                let _ = s.write(b"\x1b[1;1R");
                                rest = data[..i].to_vec();
                                rest.extend_from_slice(&data[i + ASK.len()..]);
                                data = &rest;
                            }
                        }
                        if !data.is_empty() {
                            s.push(data);
                        }
                    }
                }
            }
        });
        let s = session.clone();
        std::thread::spawn(move || {
            let code = child.wait().ok().map(|st| st.exit_code());
            // Give the last output a moment to arrive, then close the terminal. On Windows the
            // reader only sees the end once the terminal itself is closed.
            std::thread::sleep(Duration::from_millis(250));
            lock(&s.writer).take();
            lock(&s.master).take();
            let mut o = lock(&s.out);
            o.exited = true;
            o.code = code;
            o.ended_at = Some(Instant::now());
            s.cond.notify_all();
        });

        lock(&self.map).insert(session.id.clone(), session.clone());
        Ok(session)
    }
}

pub fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0xfd]), "//79");
    }

    fn unbase64(s: &str) -> Vec<u8> {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let vals: Vec<u32> = s.bytes().filter(|b| *b != b'=').map(|b| T.iter().position(|t| *t == b).unwrap() as u32).collect();
        let mut out = vec![];
        for c in vals.chunks(4) {
            let n = c.iter().enumerate().fold(0u32, |a, (i, v)| a | v << (18 - 6 * i));
            out.push((n >> 16) as u8);
            if c.len() > 2 {
                out.push((n >> 8) as u8);
            }
            if c.len() > 3 {
                out.push(n as u8);
            }
        }
        out
    }

    #[test]
    fn a_program_runs_in_a_terminal_and_its_output_and_exit_code_come_back() {
        let sessions = Sessions::default();
        #[cfg(windows)]
        let (prog, args) = (std::path::PathBuf::from("C:\\Windows\\System32\\cmd.exe"), vec!["/d".to_string(), "/c".to_string(), "echo keystone-pty-ok& exit 3".to_string()]);
        #[cfg(not(windows))]
        let (prog, args) = (std::path::PathBuf::from("/bin/sh"), vec!["-c".to_string(), "echo keystone-pty-ok; exit 3".to_string()]);
        let s = sessions.spawn("test", "open", "echo", &prog, &args, &std::env::temp_dir(), 80, 24).unwrap();
        let mut seen = Vec::new();
        let mut after = 0u64;
        let started = Instant::now();
        loop {
            let r = s.read(after, Duration::from_secs(2));
            seen.extend(unbase64(r["data"].as_str().unwrap()));
            after = r["next"].as_u64().unwrap();
            if r["exited"].as_bool().unwrap() {
                assert_eq!(r["code"], 3);
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(30), "the program never finished");
        }
        assert!(String::from_utf8_lossy(&seen).contains("keystone-pty-ok"), "got {:?}", String::from_utf8_lossy(&seen));
        assert!(s.write(b"x").is_err());
        sessions.close(&s.id);
        assert!(sessions.get(&s.id).is_none());
    }

    #[test]
    fn input_reaches_the_program() {
        let sessions = Sessions::default();
        #[cfg(windows)]
        let (prog, args) = (std::path::PathBuf::from("C:\\Windows\\System32\\cmd.exe"), vec!["/d".to_string(), "/q".to_string(), "/k".to_string(), "prompt $G".to_string()]);
        #[cfg(not(windows))]
        let (prog, args) = (std::path::PathBuf::from("/bin/sh"), vec![]);
        let s = sessions.spawn("test", "open", "shell", &prog, &args, &std::env::temp_dir(), 80, 24).unwrap();
        s.write(b"echo typed-%OS%-$HOME\r\n").unwrap();
        s.write(b"exit\r\n").unwrap();
        let mut seen = Vec::new();
        let mut after = 0u64;
        let started = Instant::now();
        loop {
            let r = s.read(after, Duration::from_secs(2));
            seen.extend(unbase64(r["data"].as_str().unwrap()));
            after = r["next"].as_u64().unwrap();
            if r["exited"].as_bool().unwrap() || started.elapsed() > Duration::from_secs(30) {
                break;
            }
        }
        let text = String::from_utf8_lossy(&seen).to_string();
        assert!(text.contains("typed-"), "got {:?}", text);
        sessions.close(&s.id);
    }
}
