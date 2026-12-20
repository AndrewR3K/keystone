//! System power management & wake-lock guard.
//!
//! Keeps the computer awake while Keystone or any agent/automation is running — including when
//! the display turns off or Windows is locked (`Win+L`) — using native OS power assertions:
//! - **Windows**: dedicated keeper thread holding `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`
//!   (plus optional `ES_DISPLAY_REQUIRED` when the user enables keeping the display awake).
//!   Because `SetThreadExecutionState` is per-thread in Win32, holding it on one persistent thread
//!   guarantees the assertion survives across short-lived HTTP / worker threads and releases cleanly
//!   the moment Keystone becomes idle or exits.
//! - **macOS**: spawns `caffeinate -i` (or `-di`) tied to Keystone's PID (`-w`).
//! - **Linux**: spawns `systemd-inhibit --what=idle` when available.

use serde::Serialize;
use serde_json::{json, Value};
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;

use crate::store::Store;
use crate::Engine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwakeMode {
    Off,
    WhileRunning,
    Always,
}

impl AwakeMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always" | "on" | "1" | "true" => Self::Always,
            "off" | "never" | "0" | "false" => Self::Off,
            _ => Self::WhileRunning,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WhileRunning => "while_running",
            Self::Always => "always",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AssertionTarget {
    pub system: bool,
    pub display: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PowerStatus {
    /// "while_running" | "always" | "off"
    pub mode: String,
    pub keep_display: bool,
    pub tray_on_close: bool,
    pub awake_active: bool,
    pub display_active: bool,
    pub running_threads: usize,
    pub locked_safe: bool,
    pub platform: &'static str,
}

enum Cmd {
    Set(AssertionTarget),
    Shutdown,
}

pub struct PowerGuard {
    tx: Mutex<Option<Sender<Cmd>>>,
    state: Mutex<AssertionTarget>,
}

impl Default for PowerGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl PowerGuard {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Cmd>();
        std::thread::Builder::new()
            .name("keystone-power".into())
            .spawn(move || keeper_loop(rx))
            .ok();
        Self {
            tx: Mutex::new(Some(tx)),
            state: Mutex::new(AssertionTarget::default()),
        }
    }

    pub fn compute_target(mode: AwakeMode, keep_display: bool, running_threads: usize) -> AssertionTarget {
        let system = match mode {
            AwakeMode::Off => false,
            AwakeMode::WhileRunning => running_threads > 0,
            AwakeMode::Always => true,
        };
        AssertionTarget {
            system,
            display: system && keep_display,
        }
    }

    pub fn read_mode(store: &Store) -> AwakeMode {
        store
            .get_setting("power.keep_awake")
            .map(|s| AwakeMode::parse(&s))
            .unwrap_or(AwakeMode::WhileRunning)
    }

    pub fn read_keep_display(store: &Store) -> bool {
        matches!(store.get_setting("power.keep_display").as_deref(), Some("true" | "1"))
    }

    pub fn read_tray_on_close(store: &Store) -> bool {
        match store.get_setting("app.tray_on_close").as_deref() {
            Some("false" | "0") => false,
            _ => true,
        }
    }

    /// Re-evaluate settings + active thread count and update the OS power assertion if changed.
    pub fn sync(&self, eng: &Engine) -> PowerStatus {
        let mode = Self::read_mode(&eng.store);
        let keep_display = Self::read_keep_display(&eng.store);
        let tray_on_close = Self::read_tray_on_close(&eng.store);
        let running_threads = eng.hub.running_ids().len();
        let target = Self::compute_target(mode, keep_display, running_threads);

        let mut cur = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if *cur != target {
            *cur = target;
            if let Some(tx) = self.tx.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                let _ = tx.send(Cmd::Set(target));
            }
        }
        PowerStatus {
            mode: mode.as_str().into(),
            keep_display,
            tray_on_close,
            awake_active: target.system,
            display_active: target.display,
            running_threads,
            locked_safe: true,
            platform: std::env::consts::OS,
        }
    }

    pub fn snapshot(&self, eng: &Engine) -> Value {
        json!(self.sync(eng))
    }

    /// Explicitly release any held wake lock before process exit.
    pub fn release(&self) {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) = AssertionTarget::default();
        if let Some(tx) = self.tx.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = tx.send(Cmd::Shutdown);
        }
    }
}

impl Drop for PowerGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(windows)]
mod platform {
    use super::AssertionTarget;

    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
    const ES_AWAYMODE_REQUIRED: u32 = 0x0000_0040;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(esFlags: u32) -> u32;
    }

    pub struct PlatformGuard;

    impl PlatformGuard {
        pub fn new() -> Self {
            Self
        }

        pub fn apply(&mut self, target: AssertionTarget) {
            let mut flags = ES_CONTINUOUS;
            if target.system {
                flags |= ES_SYSTEM_REQUIRED | ES_AWAYMODE_REQUIRED;
            }
            if target.display {
                flags |= ES_DISPLAY_REQUIRED;
            }
            // SAFETY: Standard Win32 kernel32 call with valid bitmask flags on our dedicated keeper thread.
            let prev = unsafe { SetThreadExecutionState(flags) };
            // If Away Mode is rejected on a system without away-mode support, retry cleanly without it.
            if prev == 0 && target.system {
                let mut fallback = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
                if target.display {
                    fallback |= ES_DISPLAY_REQUIRED;
                }
                unsafe {
                    SetThreadExecutionState(fallback);
                }
            }
        }
    }

    impl Drop for PlatformGuard {
        fn drop(&mut self) {
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::AssertionTarget;
    use std::process::{Child, Command, Stdio};

    pub struct PlatformGuard {
        child: Option<Child>,
    }

    impl PlatformGuard {
        pub fn new() -> Self {
            Self { child: None }
        }

        fn stop(&mut self) {
            if let Some(mut c) = self.child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }

        pub fn apply(&mut self, target: AssertionTarget) {
            self.stop();
            if !target.system {
                return;
            }
            #[cfg(target_os = "macos")]
            {
                let pid = std::process::id().to_string();
                let mut cmd = Command::new("caffeinate");
                cmd.arg(if target.display { "-di" } else { "-i" })
                    .args(["-w", &pid])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                self.child = cmd.spawn().ok();
            }
            #[cfg(target_os = "linux")]
            {
                let what = if target.display { "idle:sleep" } else { "sleep" };
                let mut cmd = Command::new("systemd-inhibit");
                cmd.args([
                    &format!("--what={}", what),
                    "--who=Keystone",
                    "--why=Agent tasks running",
                    "sleep",
                    "infinity",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
                self.child = cmd.spawn().ok();
            }
        }
    }

    impl Drop for PlatformGuard {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

fn keeper_loop(rx: mpsc::Receiver<Cmd>) {
    let mut guard = platform::PlatformGuard::new();
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Set(target) => guard.apply(target),
            Cmd::Shutdown => {
                guard.apply(AssertionTarget::default());
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn awake_target_respects_mode_and_active_runs() {
        assert_eq!(PowerGuard::compute_target(AwakeMode::Off, true, 3), AssertionTarget { system: false, display: false });
        assert_eq!(PowerGuard::compute_target(AwakeMode::WhileRunning, false, 0), AssertionTarget { system: false, display: false });
        assert_eq!(PowerGuard::compute_target(AwakeMode::WhileRunning, false, 1), AssertionTarget { system: true, display: false });
        assert_eq!(PowerGuard::compute_target(AwakeMode::WhileRunning, true, 2), AssertionTarget { system: true, display: true });
        assert_eq!(PowerGuard::compute_target(AwakeMode::Always, false, 0), AssertionTarget { system: true, display: false });
        assert_eq!(PowerGuard::compute_target(AwakeMode::Always, true, 0), AssertionTarget { system: true, display: true });
    }

    #[test]
    fn parses_mode_aliases_cleanly() {
        assert_eq!(AwakeMode::parse("always"), AwakeMode::Always);
        assert_eq!(AwakeMode::parse("off"), AwakeMode::Off);
        assert_eq!(AwakeMode::parse("while_running"), AwakeMode::WhileRunning);
        assert_eq!(AwakeMode::parse(""), AwakeMode::WhileRunning);
    }
}
