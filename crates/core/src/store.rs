//! Local SQLite store: projects, threads, thread events, memory, settings, audit tables.
//! Everything lives in one file under the Keystone data dir. Nothing leaves the machine.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use crate::util::{basename, new_id, now_ms};

pub struct Store {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub path: String,
    pub name: String,
    pub created_at: i64,
    pub opened_at: i64,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Thread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub seat: String,
    /// "auto" (Smart Tier picks) or an explicit model id.
    pub model: String,
    /// Optional explicit reasoning/effort level when not in Smart Tier: "" | none | low | medium | high | xhigh | max
    #[serde(default)]
    pub effort: String,
    /// Model actually used on the last turn.
    pub last_model: String,
    pub tier: String,
    /// plan | edit | full
    pub mode: String,
    pub cli_session: String,
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub turns: i64,
    pub requests: i64,
    pub ctx_tokens: i64,
    pub ctx_window: i64,
    pub tok_in: i64,
    pub tok_cache_read: i64,
    pub tok_cache_write: i64,
    pub tok_out: i64,
    pub cost_usd: f64,
    pub seed: String,
    pub parent_id: String,
    #[serde(default)]
    pub worktree_path: String,
    #[serde(default)]
    pub worktree_branch: String,
    #[serde(default)]
    pub last_git_sha: String,
    #[serde(default)]
    pub last_git_branch: String,
    #[serde(default)]
    pub touched_files: String,
    #[serde(default)]
    pub reflected_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub folder: String,
    pub title: String,
    pub url: String,
    pub source: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visits: i64,
    pub visited_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Automation {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub prompt: String,
    pub seat: String,
    pub model: String,
    pub mode: String,
    pub interval_mins: i64,
    pub enabled: bool,
    pub last_run_at: i64,
    pub next_run_at: i64,
    pub last_thread_id: String,
    pub last_status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub seq: i64,
    pub ts: i64,
    pub kind: String,
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: i64,
    /// "global" or a project id.
    pub scope: String,
    /// invariant | decision | gotcha | working | note
    pub kind: String,
    pub title: String,
    pub body: String,
    pub tags: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub uses: i64,
    #[serde(default)]
    pub tokens: i64,
    #[serde(default)]
    pub pinned: bool,
    /// Comma-separated repo-relative file paths anchored to this note.
    #[serde(default)]
    pub files: String,
    /// Git HEAD SHA when this memory was written or last verified.
    #[serde(default)]
    pub git_sha: String,
    #[serde(default)]
    pub verified_at: i64,
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    /// Epoch ms when a `working` note expires (0 = never).
    #[serde(default)]
    pub expires_at: i64,
    /// active | archived | superseded
    #[serde(default = "default_active_status")]
    pub status: String,
    #[serde(default)]
    pub superseded_by: i64,
    #[serde(default)]
    pub source_thread: String,
    #[serde(default)]
    pub last_used_at: i64,
}

fn default_confidence() -> f64 {
    1.0
}

fn default_active_status() -> String {
    "active".to_string()
}

#[derive(Debug, Clone, Default)]
pub struct MemoryInput {
    pub scope: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub tags: String,
    pub pinned: bool,
    pub files: String,
    pub git_sha: String,
    pub confidence: Option<f64>,
    pub expires_at: i64,
    pub source_thread: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflectionRun {
    pub id: i64,
    pub scope: String,
    pub trigger: String,
    pub status: String,
    pub seat: String,
    pub model: String,
    pub threads_scanned: i64,
    pub memories_scanned: i64,
    pub created_count: i64,
    pub updated_count: i64,
    pub merged_count: i64,
    pub archived_count: i64,
    pub verified_count: i64,
    pub summary: String,
    pub details: Value,
    pub started_at: i64,
    pub finished_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveRun {
    pub thread_id: String,
    pub turn_seq: i64,
    pub prompt: String,
    pub attachments: String,
    pub handoff: bool,
    pub queue_json: String,
    pub attempts: i64,
    pub started_at: i64,
    pub updated_at: i64,
}

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS projects(
  id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, name TEXT NOT NULL,
  created_at INTEGER NOT NULL, opened_at INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS threads(
  id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL DEFAULT '',
  seat TEXT NOT NULL, model TEXT NOT NULL DEFAULT 'auto', last_model TEXT NOT NULL DEFAULT '',
  tier TEXT NOT NULL DEFAULT '', mode TEXT NOT NULL DEFAULT 'edit',
  cli_session TEXT NOT NULL DEFAULT '', pinned INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  turns INTEGER NOT NULL DEFAULT 0, requests INTEGER NOT NULL DEFAULT 0,
  ctx_tokens INTEGER NOT NULL DEFAULT 0, ctx_window INTEGER NOT NULL DEFAULT 0,
  tok_in INTEGER NOT NULL DEFAULT 0, tok_cache_read INTEGER NOT NULL DEFAULT 0,
  tok_cache_write INTEGER NOT NULL DEFAULT 0, tok_out INTEGER NOT NULL DEFAULT 0,
  cost_usd REAL NOT NULL DEFAULT 0, seed TEXT NOT NULL DEFAULT '', parent_id TEXT NOT NULL DEFAULT '');
CREATE INDEX IF NOT EXISTS threads_project ON threads(project_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS events(
  thread_id TEXT NOT NULL, seq INTEGER NOT NULL, ts INTEGER NOT NULL,
  kind TEXT NOT NULL, data TEXT NOT NULL, PRIMARY KEY(thread_id, seq));

CREATE TABLE IF NOT EXISTS memories(
  id INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT NOT NULL DEFAULT 'global',
  kind TEXT NOT NULL DEFAULT 'note', title TEXT NOT NULL, body TEXT NOT NULL,
  tags TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  uses INTEGER NOT NULL DEFAULT 0);
CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
  title, body, tags, content='memories', content_rowid='id', tokenize='porter unicode61');
CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
  INSERT INTO memories_fts(rowid, title, body, tags) VALUES (new.id, new.title, new.body, new.tags);
END;
CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
  INSERT INTO memories_fts(memories_fts, rowid, title, body, tags) VALUES ('delete', old.id, old.title, old.body, old.tags);
END;
CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
  INSERT INTO memories_fts(memories_fts, rowid, title, body, tags) VALUES ('delete', old.id, old.title, old.body, old.tags);
  INSERT INTO memories_fts(rowid, title, body, tags) VALUES (new.id, new.title, new.body, new.tags);
END;

CREATE TABLE IF NOT EXISTS audit_files(
  path TEXT PRIMARY KEY, provider TEXT NOT NULL, mtime INTEGER NOT NULL, size INTEGER NOT NULL,
  session TEXT NOT NULL DEFAULT '', project TEXT NOT NULL DEFAULT '');
CREATE TABLE IF NOT EXISTS audit_usage(
  key TEXT PRIMARY KEY, file TEXT NOT NULL, provider TEXT NOT NULL, session TEXT NOT NULL,
  project TEXT NOT NULL, day TEXT NOT NULL, model TEXT NOT NULL,
  inp INTEGER NOT NULL, cw INTEGER NOT NULL, cr INTEGER NOT NULL, outp INTEGER NOT NULL,
  reason INTEGER NOT NULL DEFAULT 0, ctx INTEGER NOT NULL DEFAULT 0, side INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS audit_usage_day ON audit_usage(day);
CREATE INDEX IF NOT EXISTS audit_usage_file ON audit_usage(file);
CREATE TABLE IF NOT EXISTS audit_tools(
  file TEXT NOT NULL, provider TEXT NOT NULL, project TEXT NOT NULL, day TEXT NOT NULL,
  tool TEXT NOT NULL, calls INTEGER NOT NULL, result_tokens INTEGER NOT NULL,
  PRIMARY KEY(file, day, tool));
CREATE TABLE IF NOT EXISTS audit_reads(
  file TEXT NOT NULL, project TEXT NOT NULL, day TEXT NOT NULL, path TEXT NOT NULL,
  reads INTEGER NOT NULL, tokens INTEGER NOT NULL, PRIMARY KEY(file, day, path));

CREATE TABLE IF NOT EXISTS browser_bookmarks(
  id INTEGER PRIMARY KEY AUTOINCREMENT, folder TEXT NOT NULL DEFAULT 'Bookmarks bar',
  title TEXT NOT NULL, url TEXT UNIQUE NOT NULL, source TEXT NOT NULL DEFAULT 'keystone',
  created_at INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS browser_history(
  url TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', visits INTEGER NOT NULL DEFAULT 1,
  visited_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS browser_history_recent ON browser_history(visited_at DESC);

CREATE TABLE IF NOT EXISTS automations(
  id TEXT PRIMARY KEY, project_id TEXT NOT NULL, name TEXT NOT NULL, prompt TEXT NOT NULL,
  seat TEXT NOT NULL DEFAULT 'claude', model TEXT NOT NULL DEFAULT 'auto', mode TEXT NOT NULL DEFAULT 'edit',
  interval_mins INTEGER NOT NULL DEFAULT 60, enabled INTEGER NOT NULL DEFAULT 1,
  last_run_at INTEGER NOT NULL DEFAULT 0, next_run_at INTEGER NOT NULL DEFAULT 0,
  last_thread_id TEXT NOT NULL DEFAULT '', last_status TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS memory_reflections(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  scope TEXT NOT NULL DEFAULT 'global',
  trigger TEXT NOT NULL DEFAULT 'manual',
  status TEXT NOT NULL DEFAULT 'running',
  seat TEXT NOT NULL DEFAULT '',
  model TEXT NOT NULL DEFAULT '',
  threads_scanned INTEGER NOT NULL DEFAULT 0,
  memories_scanned INTEGER NOT NULL DEFAULT 0,
  created_count INTEGER NOT NULL DEFAULT 0,
  updated_count INTEGER NOT NULL DEFAULT 0,
  merged_count INTEGER NOT NULL DEFAULT 0,
  archived_count INTEGER NOT NULL DEFAULT 0,
  verified_count INTEGER NOT NULL DEFAULT 0,
  summary TEXT NOT NULL DEFAULT '',
  details TEXT NOT NULL DEFAULT '[]',
  started_at INTEGER NOT NULL,
  finished_at INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS memory_reflections_scope ON memory_reflections(scope, started_at DESC);

CREATE TABLE IF NOT EXISTS prompt_predictions(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  thread_id TEXT NOT NULL,
  turn_seq INTEGER NOT NULL,
  project_id TEXT NOT NULL DEFAULT '',
  suggestion TEXT NOT NULL,
  provider TEXT NOT NULL DEFAULT '',
  model TEXT NOT NULL DEFAULT '',
  input_tokens INTEGER NOT NULL DEFAULT 0,
  output_tokens INTEGER NOT NULL DEFAULT 0,
  cost_usd REAL NOT NULL DEFAULT 0,
  latency_ms INTEGER NOT NULL DEFAULT 0,
  outcome TEXT NOT NULL DEFAULT 'shown',
  created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS prompt_predictions_recent ON prompt_predictions(created_at DESC);
CREATE INDEX IF NOT EXISTS prompt_predictions_outcome ON prompt_predictions(project_id, outcome, created_at DESC);

CREATE TABLE IF NOT EXISTS active_runs(
  thread_id TEXT PRIMARY KEY,
  turn_seq INTEGER NOT NULL DEFAULT 0,
  prompt TEXT NOT NULL DEFAULT '',
  attachments TEXT NOT NULL DEFAULT '[]',
  handoff INTEGER NOT NULL DEFAULT 0,
  queue_json TEXT NOT NULL DEFAULT '[]',
  attempts INTEGER NOT NULL DEFAULT 0,
  started_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL);
"#;

const THREAD_COLS: &str = "id, project_id, title, seat, model, last_model, tier, mode, cli_session, pinned, \
  created_at, updated_at, turns, requests, ctx_tokens, ctx_window, tok_in, tok_cache_read, tok_cache_write, \
  tok_out, cost_usd, seed, parent_id, worktree_path, worktree_branch, effort, \
  last_git_sha, last_git_branch, touched_files, reflected_at";

const MEMORY_COLS: &str = "id, scope, kind, title, body, tags, created_at, updated_at, uses, \
  pinned, files, git_sha, verified_at, confidence, expires_at, status, superseded_by, source_thread, last_used_at";

const MEMORY_COLS_M: &str = "m.id, m.scope, m.kind, m.title, m.body, m.tags, m.created_at, m.updated_at, m.uses, \
  m.pinned, m.files, m.git_sha, m.verified_at, m.confidence, m.expires_at, m.status, m.superseded_by, m.source_thread, m.last_used_at";

fn row_thread(r: &rusqlite::Row) -> rusqlite::Result<Thread> {
    Ok(Thread {
        id: r.get(0)?,
        project_id: r.get(1)?,
        title: r.get(2)?,
        seat: r.get(3)?,
        model: r.get(4)?,
        effort: r.get(25)?,
        last_model: r.get(5)?,
        tier: r.get(6)?,
        mode: r.get(7)?,
        cli_session: r.get(8)?,
        pinned: r.get::<_, i64>(9)? != 0,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
        turns: r.get(12)?,
        requests: r.get(13)?,
        ctx_tokens: r.get(14)?,
        ctx_window: r.get(15)?,
        tok_in: r.get(16)?,
        tok_cache_read: r.get(17)?,
        tok_cache_write: r.get(18)?,
        tok_out: r.get(19)?,
        cost_usd: r.get(20)?,
        seed: r.get(21)?,
        parent_id: r.get(22)?,
        worktree_path: r.get(23)?,
        worktree_branch: r.get(24)?,
        last_git_sha: r.get(26)?,
        last_git_branch: r.get(27)?,
        touched_files: r.get(28)?,
        reflected_at: r.get(29)?,
    })
}

fn migrate(conn: &Connection) {
    // Idempotent column upgrades for existing local databases.
    let _ = conn.execute("ALTER TABLE projects ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0", []);
    let _ = conn.execute("ALTER TABLE threads ADD COLUMN worktree_path TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE threads ADD COLUMN worktree_branch TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE threads ADD COLUMN effort TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE threads ADD COLUMN last_git_sha TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE threads ADD COLUMN last_git_branch TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE threads ADD COLUMN touched_files TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE threads ADD COLUMN reflected_at INTEGER NOT NULL DEFAULT 0", []);

    let _ = conn.execute("ALTER TABLE memories ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0", []);
    let _ = conn.execute("ALTER TABLE memories ADD COLUMN files TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE memories ADD COLUMN git_sha TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE memories ADD COLUMN verified_at INTEGER NOT NULL DEFAULT 0", []);
    let _ = conn.execute("ALTER TABLE memories ADD COLUMN confidence REAL NOT NULL DEFAULT 1.0", []);
    let _ = conn.execute("ALTER TABLE memories ADD COLUMN expires_at INTEGER NOT NULL DEFAULT 0", []);
    let _ = conn.execute("ALTER TABLE memories ADD COLUMN status TEXT NOT NULL DEFAULT 'active'", []);
    let _ = conn.execute("ALTER TABLE memories ADD COLUMN superseded_by INTEGER NOT NULL DEFAULT 0", []);
    let _ = conn.execute("ALTER TABLE memories ADD COLUMN source_thread TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE memories ADD COLUMN last_used_at INTEGER NOT NULL DEFAULT 0", []);
    let _ = conn.execute("CREATE INDEX IF NOT EXISTS memories_scope_status ON memories(scope, status, pinned DESC, updated_at DESC)", []);
}

fn row_memory(r: &rusqlite::Row) -> rusqlite::Result<Memory> {
    let body: String = r.get(4)?;
    let title: String = r.get(3)?;
    Ok(Memory {
        id: r.get(0)?,
        scope: r.get(1)?,
        kind: r.get(2)?,
        tokens: crate::util::est_tokens(body.len() + title.len()),
        title,
        body,
        tags: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        uses: r.get(8)?,
        pinned: r.get::<_, i64>(9)? != 0,
        files: r.get(10)?,
        git_sha: r.get(11)?,
        verified_at: r.get(12)?,
        confidence: r.get(13)?,
        expires_at: r.get(14)?,
        status: r.get(15)?,
        superseded_by: r.get(16)?,
        source_thread: r.get(17)?,
        last_used_at: r.get(18)?,
    })
}

fn row_reflection(r: &rusqlite::Row) -> rusqlite::Result<ReflectionRun> {
    let details_raw: String = r.get(14)?;
    Ok(ReflectionRun {
        id: r.get(0)?,
        scope: r.get(1)?,
        trigger: r.get(2)?,
        status: r.get(3)?,
        seat: r.get(4)?,
        model: r.get(5)?,
        threads_scanned: r.get(6)?,
        memories_scanned: r.get(7)?,
        created_count: r.get(8)?,
        updated_count: r.get(9)?,
        merged_count: r.get(10)?,
        archived_count: r.get(11)?,
        verified_count: r.get(12)?,
        summary: r.get(13)?,
        details: serde_json::from_str(&details_raw).unwrap_or_else(|_| Value::Array(vec![])),
        started_at: r.get(15)?,
        finished_at: r.get(16)?,
    })
}

pub type Res<T> = Result<T, String>;

fn e<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

impl Store {
    pub fn open(path: &Path) -> Res<Store> {
        let conn = Connection::open(path).map_err(e)?;
        conn.busy_timeout(std::time::Duration::from_secs(10)).map_err(e)?;
        conn.execute_batch(SCHEMA).map_err(e)?;
        migrate(&conn);
        Ok(Store { conn: Mutex::new(conn) })
    }

    pub fn open_memory() -> Res<Store> {
        let conn = Connection::open_in_memory().map_err(e)?;
        conn.execute_batch(SCHEMA).map_err(e)?;
        migrate(&conn);
        Ok(Store { conn: Mutex::new(conn) })
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ---- settings -------------------------------------------------------

    pub fn get_setting(&self, key: &str) -> Option<String> {
        let raw: String = self
            .conn()
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()?;
        if crate::voice::is_secret_key(key) {
            Some(crate::security::decrypt_secret_from_storage(&raw))
        } else {
            Some(raw)
        }
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Res<()> {
        let stored = if crate::voice::is_secret_key(key) && !value.trim().is_empty() {
            crate::security::encrypt_secret_for_storage(value)
        } else {
            value.to_string()
        };
        self.set_setting_raw(key, &stored)
    }

    pub fn set_setting_raw(&self, key: &str, value: &str) -> Res<()> {
        self.conn()
            .execute(
                "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, value],
            )
            .map(|_| ())
            .map_err(e)
    }

    pub fn delete_setting(&self, key: &str) -> Res<()> {
        self.conn()
            .execute("DELETE FROM settings WHERE key=?1", [key])
            .map(|_| ())
            .map_err(e)
    }

    pub fn all_settings(&self) -> serde_json::Map<String, Value> {
        let c = self.conn();
        let mut out = serde_json::Map::new();
        if let Ok(mut st) = c.prepare("SELECT key, value FROM settings") {
            if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                for (k, v) in rows.flatten() {
                    out.insert(k, Value::String(v));
                }
            }
        }
        out
    }

    // ---- projects -------------------------------------------------------

    pub fn list_projects(&self) -> Vec<Project> {
        let c = self.conn();
        let mut st = match c.prepare("SELECT id, path, name, created_at, opened_at, pinned FROM projects ORDER BY pinned DESC, opened_at DESC") {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([], |r| {
            Ok(Project {
                id: r.get(0)?,
                path: r.get(1)?,
                name: r.get(2)?,
                created_at: r.get(3)?,
                opened_at: r.get(4)?,
                pinned: r.get::<_, i64>(5)? != 0,
            })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    pub fn get_project(&self, id: &str) -> Option<Project> {
        self.conn()
            .query_row("SELECT id, path, name, created_at, opened_at, pinned FROM projects WHERE id=?1", [id], |r| {
                Ok(Project {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    name: r.get(2)?,
                    created_at: r.get(3)?,
                    opened_at: r.get(4)?,
                    pinned: r.get::<_, i64>(5)? != 0,
                })
            })
            .optional()
            .ok()
            .flatten()
    }

    pub fn add_project(&self, path: &str) -> Res<Project> {
        let canon = std::fs::canonicalize(path).map_err(|_| format!("Folder not found: {}", path))?;
        if !canon.is_dir() {
            return Err(format!("Not a folder: {}", path));
        }
        let mut p = canon.to_string_lossy().to_string();
        if let Some(stripped) = p.strip_prefix(r"\\?\") {
            p = stripped.to_string();
        }
        let now = now_ms();
        let existing: Option<String> = self
            .conn()
            .query_row("SELECT id FROM projects WHERE path=?1 COLLATE NOCASE", [&p], |r| r.get(0))
            .optional()
            .map_err(e)?;
        if let Some(id) = existing {
            self.conn().execute("UPDATE projects SET opened_at=?1 WHERE id=?2", params![now, id]).map_err(e)?;
            return self.get_project(&id).ok_or_else(|| "project vanished".to_string());
        }
        let proj = Project { id: new_id("p"), name: basename(&p), path: p, created_at: now, opened_at: now, pinned: false };
        self.conn()
            .execute(
                "INSERT INTO projects(id,path,name,created_at,opened_at,pinned) VALUES(?1,?2,?3,?4,?5,0)",
                params![proj.id, proj.path, proj.name, proj.created_at, proj.opened_at],
            )
            .map_err(e)?;
        Ok(proj)
    }

    pub fn set_project_pinned(&self, id: &str, pinned: bool) -> Res<Project> {
        self.conn()
            .execute("UPDATE projects SET pinned=?2 WHERE id=?1", params![id, pinned as i64])
            .map_err(e)?;
        self.get_project(id).ok_or_else(|| "Project not found".to_string())
    }

    pub fn touch_project(&self, id: &str) {
        let _ = self.conn().execute("UPDATE projects SET opened_at=?1 WHERE id=?2", params![now_ms(), id]);
    }

    pub fn remove_project(&self, id: &str) -> Res<()> {
        let c = self.conn();
        c.execute("DELETE FROM events WHERE thread_id IN (SELECT id FROM threads WHERE project_id=?1)", [id]).map_err(e)?;
        c.execute("DELETE FROM threads WHERE project_id=?1", [id]).map_err(e)?;
        c.execute("DELETE FROM projects WHERE id=?1", [id]).map_err(e)?;
        Ok(())
    }

    // ---- threads --------------------------------------------------------

    pub fn list_threads(&self, project_id: &str) -> Vec<Thread> {
        let c = self.conn();
        let sql = format!("SELECT {} FROM threads WHERE project_id=?1 ORDER BY pinned DESC, updated_at DESC", THREAD_COLS);
        let mut st = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([project_id], row_thread).map(|r| r.flatten().collect()).unwrap_or_default()
    }

    pub fn list_all_threads(&self) -> Vec<Thread> {
        let c = self.conn();
        let sql = format!("SELECT {} FROM threads ORDER BY pinned DESC, updated_at DESC", THREAD_COLS);
        let mut st = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([], row_thread).map(|r| r.flatten().collect()).unwrap_or_default()
    }

    pub fn get_thread(&self, id: &str) -> Option<Thread> {
        let sql = format!("SELECT {} FROM threads WHERE id=?1", THREAD_COLS);
        self.conn().query_row(&sql, [id], row_thread).optional().ok().flatten()
    }

    pub fn create_thread(&self, project_id: &str, seat: &str, model: &str, mode: &str, seed: &str, parent: &str, title: &str) -> Res<Thread> {
        let now = now_ms();
        let id = new_id("t");
        self.conn()
            .execute(
                "INSERT INTO threads(id, project_id, title, seat, model, mode, created_at, updated_at, seed, parent_id) \
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?7,?8,?9)",
                params![id, project_id, title, seat, model, mode, now, seed, parent],
            )
            .map_err(e)?;
        self.get_thread(&id).ok_or_else(|| "thread insert failed".to_string())
    }

    pub fn save_thread(&self, t: &Thread) -> Res<()> {
        self.conn()
            .execute(
                "UPDATE threads SET project_id=?23, title=?2, seat=?3, model=?4, last_model=?5, tier=?6, mode=?7, cli_session=?8, pinned=?9, \
                 updated_at=?10, turns=?11, requests=?12, ctx_tokens=?13, ctx_window=?14, tok_in=?15, tok_cache_read=?16, \
                 tok_cache_write=?17, tok_out=?18, cost_usd=?19, seed=?20, worktree_path=?21, worktree_branch=?22, effort=?24, \
                 last_git_sha=?25, last_git_branch=?26, touched_files=?27, reflected_at=?28 WHERE id=?1",
                params![
                    t.id, t.title, t.seat, t.model, t.last_model, t.tier, t.mode, t.cli_session, t.pinned as i64,
                    t.updated_at, t.turns, t.requests, t.ctx_tokens, t.ctx_window, t.tok_in, t.tok_cache_read,
                    t.tok_cache_write, t.tok_out, t.cost_usd, t.seed, t.worktree_path, t.worktree_branch, t.project_id, t.effort,
                    t.last_git_sha, t.last_git_branch, t.touched_files, t.reflected_at
                ],
            )
            .map(|_| ())
            .map_err(e)
    }

    pub fn mark_thread_reflected(&self, id: &str, ts: i64) {
        let _ = self.conn().execute("UPDATE threads SET reflected_at=?2 WHERE id=?1", params![id, ts]);
    }

    pub fn list_unreflected_threads(&self, project_id: Option<&str>, min_turns: i64, limit: i64) -> Vec<Thread> {
        let c = self.conn();
        let (sql, arg): (String, Option<&str>) = match project_id {
            Some("global") => (
                format!(
                    "SELECT {} FROM threads WHERE project_id='' AND turns>=?1 AND updated_at > reflected_at ORDER BY updated_at DESC LIMIT ?2",
                    THREAD_COLS
                ),
                None,
            ),
            Some(pid) if !pid.is_empty() => (
                format!(
                    "SELECT {} FROM threads WHERE project_id=?1 AND turns>=?2 AND updated_at > reflected_at ORDER BY updated_at DESC LIMIT ?3",
                    THREAD_COLS
                ),
                Some(pid),
            ),
            _ => (
                format!(
                    "SELECT {} FROM threads WHERE turns>=?1 AND updated_at > reflected_at ORDER BY updated_at DESC LIMIT ?2",
                    THREAD_COLS
                ),
                None,
            ),
        };
        let mut st = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let rows = match arg {
            Some(pid) => st.query_map(params![pid, min_turns, limit], row_thread).map(|r| r.flatten().collect::<Vec<_>>()),
            None => st.query_map(params![min_turns, limit], row_thread).map(|r| r.flatten().collect::<Vec<_>>()),
        };
        rows.unwrap_or_default()
    }

    // ---- browser bookmarks & history ------------------------------------

    pub fn list_bookmarks(&self) -> Vec<Bookmark> {
        let c = self.conn();
        let mut st = match c.prepare("SELECT id, folder, title, url, source, created_at FROM browser_bookmarks ORDER BY folder, id") {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([], |r| {
            Ok(Bookmark { id: r.get(0)?, folder: r.get(1)?, title: r.get(2)?, url: r.get(3)?, source: r.get(4)?, created_at: r.get(5)? })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    pub fn upsert_bookmark(&self, folder: &str, title: &str, url: &str, source: &str) -> Res<Bookmark> {
        let now = now_ms();
        let clean_folder = if folder.trim().is_empty() { "Bookmarks bar" } else { folder.trim() };
        let clean_title = if title.trim().is_empty() { url.trim() } else { title.trim() };
        self.conn()
            .execute(
                "INSERT INTO browser_bookmarks(folder, title, url, source, created_at) VALUES(?1,?2,?3,?4,?5) \
                 ON CONFLICT(url) DO UPDATE SET folder=excluded.folder, title=excluded.title",
                params![clean_folder, clean_title, url.trim(), source, now],
            )
            .map_err(e)?;
        self.conn()
            .query_row(
                "SELECT id, folder, title, url, source, created_at FROM browser_bookmarks WHERE url=?1",
                [url.trim()],
                |r| Ok(Bookmark { id: r.get(0)?, folder: r.get(1)?, title: r.get(2)?, url: r.get(3)?, source: r.get(4)?, created_at: r.get(5)? }),
            )
            .map_err(e)
    }

    pub fn delete_bookmark(&self, id: i64) -> Res<()> {
        self.conn().execute("DELETE FROM browser_bookmarks WHERE id=?1", [id]).map(|_| ()).map_err(e)
    }

    pub fn list_browser_history(&self, limit: i64) -> Vec<HistoryEntry> {
        let c = self.conn();
        let mut st = match c.prepare("SELECT url, title, visits, visited_at FROM browser_history ORDER BY visited_at DESC LIMIT ?1") {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([limit], |r| Ok(HistoryEntry { url: r.get(0)?, title: r.get(1)?, visits: r.get(2)?, visited_at: r.get(3)? }))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    pub fn upsert_browser_history(&self, url: &str, title: &str, visits: i64, visited_at: i64) -> Res<()> {
        self.conn()
            .execute(
                "INSERT INTO browser_history(url, title, visits, visited_at) VALUES(?1,?2,?3,?4) \
                 ON CONFLICT(url) DO UPDATE SET \
                   title=CASE WHEN excluded.title != '' THEN excluded.title ELSE browser_history.title END, \
                   visits=MAX(browser_history.visits + 1, excluded.visits), \
                   visited_at=MAX(browser_history.visited_at, excluded.visited_at)",
                params![url.trim(), title.trim(), visits.max(1), visited_at],
            )
            .map(|_| ())
            .map_err(e)
    }

    // ---- scheduled automations ------------------------------------------

    pub fn list_automations(&self, project_id: Option<&str>) -> Vec<Automation> {
        let c = self.conn();
        let base = "SELECT id, project_id, name, prompt, seat, model, mode, interval_mins, enabled, last_run_at, next_run_at, last_thread_id, last_status, created_at FROM automations";
        let map_row = |r: &rusqlite::Row| -> rusqlite::Result<Automation> {
            Ok(Automation {
                id: r.get(0)?,
                project_id: r.get(1)?,
                name: r.get(2)?,
                prompt: r.get(3)?,
                seat: r.get(4)?,
                model: r.get(5)?,
                mode: r.get(6)?,
                interval_mins: r.get(7)?,
                enabled: r.get::<_, i64>(8)? != 0,
                last_run_at: r.get(9)?,
                next_run_at: r.get(10)?,
                last_thread_id: r.get(11)?,
                last_status: r.get(12)?,
                created_at: r.get(13)?,
            })
        };
        match project_id.filter(|s| !s.is_empty()) {
            Some(pid) => c
                .prepare(&format!("{} WHERE project_id=?1 ORDER BY created_at DESC", base))
                .ok()
                .and_then(|mut st| st.query_map([pid], map_row).ok().map(|rows| rows.flatten().collect()))
                .unwrap_or_default(),
            None => c
                .prepare(&format!("{} ORDER BY created_at DESC", base))
                .ok()
                .and_then(|mut st| st.query_map([], map_row).ok().map(|rows| rows.flatten().collect()))
                .unwrap_or_default(),
        }
    }

    pub fn get_automation(&self, id: &str) -> Option<Automation> {
        self.list_automations(None).into_iter().find(|a| a.id == id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_automation(&self, a: &Automation) -> Res<Automation> {
        self.conn()
            .execute(
                "INSERT INTO automations(id, project_id, name, prompt, seat, model, mode, interval_mins, enabled, last_run_at, next_run_at, last_thread_id, last_status, created_at) \
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14) \
                 ON CONFLICT(id) DO UPDATE SET name=excluded.name, prompt=excluded.prompt, seat=excluded.seat, model=excluded.model, mode=excluded.mode, \
                 interval_mins=excluded.interval_mins, enabled=excluded.enabled, last_run_at=excluded.last_run_at, next_run_at=excluded.next_run_at, \
                 last_thread_id=excluded.last_thread_id, last_status=excluded.last_status",
                params![
                    a.id, a.project_id, a.name, a.prompt, a.seat, a.model, a.mode, a.interval_mins.max(1),
                    a.enabled as i64, a.last_run_at, a.next_run_at, a.last_thread_id, a.last_status, a.created_at
                ],
            )
            .map_err(e)?;
        self.get_automation(&a.id).ok_or_else(|| "automation save failed".into())
    }

    pub fn delete_automation(&self, id: &str) -> Res<()> {
        self.conn().execute("DELETE FROM automations WHERE id=?1", [id]).map(|_| ()).map_err(e)
    }

    // ---- predicted next prompts telemetry & style calibration ------------

    #[allow(clippy::too_many_arguments)]
    pub fn record_prediction(
        &self,
        thread_id: &str,
        turn_seq: i64,
        project_id: &str,
        suggestion: &str,
        provider: &str,
        model: &str,
        input_tokens: i64,
        output_tokens: i64,
        cost_usd: f64,
        latency_ms: i64,
        outcome: &str,
    ) -> Res<i64> {
        let c = self.conn();
        let now = now_ms();
        c.execute(
            "INSERT INTO prompt_predictions(thread_id, turn_seq, project_id, suggestion, provider, model, input_tokens, output_tokens, cost_usd, latency_ms, outcome, created_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![thread_id, turn_seq, project_id, suggestion, provider, model, input_tokens, output_tokens, cost_usd, latency_ms, outcome, now],
        )
        .map_err(e)?;
        let id = c.last_insert_rowid();
        // Keep the telemetry table bounded to the most recent 500 predictions so SQLite stays lean forever.
        let _ = c.execute(
            "DELETE FROM prompt_predictions WHERE id NOT IN (SELECT id FROM prompt_predictions ORDER BY id DESC LIMIT 500)",
            [],
        );
        Ok(id)
    }

    pub fn update_prediction_outcome(&self, id: i64, outcome: &str) -> Res<()> {
        let norm = match outcome.trim().to_ascii_lowercase().as_str() {
            "accepted" | "edited" | "dismissed" | "shown" | "skipped" => outcome.trim().to_ascii_lowercase(),
            _ => return Err("Invalid prediction outcome".into()),
        };
        self.conn()
            .execute("UPDATE prompt_predictions SET outcome=?1 WHERE id=?2", params![norm, id])
            .map(|_| ())
            .map_err(e)
    }

    pub fn prediction_stats(&self) -> Value {
        let c = self.conn();
        let row = c.query_row(
            "SELECT \
               COUNT(*), \
               SUM(CASE WHEN outcome != 'skipped' AND suggestion != '' THEN 1 ELSE 0 END), \
               SUM(CASE WHEN outcome = 'accepted' THEN 1 ELSE 0 END), \
               SUM(CASE WHEN outcome = 'edited' THEN 1 ELSE 0 END), \
               SUM(CASE WHEN outcome = 'dismissed' THEN 1 ELSE 0 END), \
               COALESCE(SUM(input_tokens), 0), \
               COALESCE(SUM(output_tokens), 0), \
               COALESCE(SUM(cost_usd), 0.0), \
               COALESCE(AVG(CASE WHEN latency_ms > 0 THEN latency_ms END), 0.0) \
             FROM prompt_predictions",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                    r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, f64>(7)?,
                    r.get::<_, f64>(8)?,
                ))
            },
        );
        let (total, shown, accepted, edited, dismissed, tok_in, tok_out, cost_usd, avg_ms) =
            row.unwrap_or((0, 0, 0, 0, 0, 0, 0, 0.0, 0.0));
        let decided = accepted + edited + dismissed;
        let denom = if decided > 0 { decided } else { shown };
        let accept_rate = if denom > 0 {
            ((accepted + edited) as f64 / denom as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        serde_json::json!({
            "total": total,
            "shown": shown,
            "accepted": accepted,
            "edited": edited,
            "dismissed": dismissed,
            "accept_rate": accept_rate,
            "input_tokens": tok_in,
            "output_tokens": tok_out,
            "cost_usd": cost_usd,
            "avg_latency_ms": avg_ms.round() as i64,
        })
    }

    pub fn reset_prediction_stats(&self) -> Res<()> {
        self.conn().execute("DELETE FROM prompt_predictions", []).map(|_| ()).map_err(e)
    }

    /// Return recent short user messages (project-scoped first, then global) for phrasing calibration.
    pub fn recent_user_prompts(&self, project_id: &str, exclude_thread: &str, limit: usize) -> Vec<String> {
        let c = self.conn();
        let mut out: Vec<String> = vec![];
        let push_from_sql = |sql: &str, p1: Option<&str>, dest: &mut Vec<String>| {
            let Ok(mut st) = c.prepare(sql) else { return };
            let rows: Vec<String> = match p1 {
                Some(v) => st.query_map([v], |r| r.get::<_, String>(0)).ok().map(|it| it.flatten().collect()).unwrap_or_default(),
                None => st.query_map([], |r| r.get::<_, String>(0)).ok().map(|it| it.flatten().collect()).unwrap_or_default(),
            };
            for raw in rows {
                if dest.len() >= limit {
                    break;
                }
                let Ok(v) = serde_json::from_str::<Value>(&raw) else { continue };
                if v.get("handoff").and_then(|x| x.as_bool()).unwrap_or(false) {
                    continue;
                }
                let txt = v.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
                if txt.len() < 4 || txt.len() > 140 || txt.contains('\n') || txt.contains("```") {
                    continue;
                }
                let clean = txt.split_whitespace().collect::<Vec<_>>().join(" ");
                if !dest.iter().any(|x| x.eq_ignore_ascii_case(&clean)) {
                    dest.push(clean);
                }
            }
        };
        if !project_id.is_empty() {
            push_from_sql(
                "SELECT e.data FROM events e JOIN threads t ON t.id = e.thread_id \
                 WHERE e.kind = 'user' AND t.project_id = ?1 \
                 ORDER BY e.ts DESC LIMIT 40",
                Some(project_id),
                &mut out,
            );
        }
        if out.len() < limit {
            push_from_sql(
                "SELECT e.data FROM events e WHERE e.kind = 'user' AND e.thread_id != ?1 \
                 ORDER BY e.ts DESC LIMIT 40",
                Some(exclude_thread),
                &mut out,
            );
        }
        out.truncate(limit);
        out
    }

    /// Return recent user-accepted predictions for positive style reinforcement.
    pub fn recent_accepted_predictions(&self, project_id: &str, limit: usize) -> Vec<String> {
        let c = self.conn();
        let sql = if project_id.is_empty() {
            "SELECT suggestion FROM prompt_predictions WHERE outcome IN ('accepted','edited') AND suggestion != '' ORDER BY id DESC LIMIT 12"
        } else {
            "SELECT suggestion FROM prompt_predictions WHERE outcome IN ('accepted','edited') AND suggestion != '' ORDER BY CASE WHEN project_id = ?1 THEN 0 ELSE 1 END, id DESC LIMIT 12"
        };
        let Ok(mut st) = c.prepare(sql) else { return vec![] };
        let rows: Vec<String> = if project_id.is_empty() {
            st.query_map([], |r| r.get::<_, String>(0)).ok().map(|it| it.flatten().collect()).unwrap_or_default()
        } else {
            st.query_map([project_id], |r| r.get::<_, String>(0)).ok().map(|it| it.flatten().collect()).unwrap_or_default()
        };
        let mut out = vec![];
        for s in rows {
            let t = s.trim();
            if !t.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(t)) {
                out.push(t.to_string());
            }
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    pub fn delete_thread(&self, id: &str) -> Res<()> {
        let c = self.conn();
        let _ = c.execute("DELETE FROM active_runs WHERE thread_id=?1", [id]);
        c.execute("DELETE FROM events WHERE thread_id=?1", [id]).map_err(e)?;
        c.execute("DELETE FROM threads WHERE id=?1", [id]).map_err(e)?;
        Ok(())
    }

    // ---- active runs (crash / restart auto-resume checkpoints) ----------

    pub fn upsert_active_run(&self, r: &ActiveRun) -> Res<()> {
        let now = now_ms();
        self.conn()
            .execute(
                "INSERT INTO active_runs(thread_id, turn_seq, prompt, attachments, handoff, queue_json, attempts, started_at, updated_at) \
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) \
                 ON CONFLICT(thread_id) DO UPDATE SET \
                 turn_seq=excluded.turn_seq, prompt=excluded.prompt, attachments=excluded.attachments, \
                 handoff=excluded.handoff, queue_json=excluded.queue_json, attempts=excluded.attempts, \
                 started_at=excluded.started_at, updated_at=excluded.updated_at",
                params![
                    r.thread_id,
                    r.turn_seq,
                    r.prompt,
                    r.attachments,
                    r.handoff as i64,
                    r.queue_json,
                    r.attempts,
                    if r.started_at > 0 { r.started_at } else { now },
                    now,
                ],
            )
            .map(|_| ())
            .map_err(e)
    }

    pub fn update_active_run_turn_seq(&self, thread_id: &str, turn_seq: i64) {
        let now = now_ms();
        let _ = self.conn().execute(
            "UPDATE active_runs SET turn_seq=?2, updated_at=?3 WHERE thread_id=?1",
            params![thread_id, turn_seq, now],
        );
    }

    pub fn update_active_run_queue(&self, thread_id: &str, queue_json: &str) {
        let now = now_ms();
        let _ = self.conn().execute(
            "UPDATE active_runs SET queue_json=?2, updated_at=?3 WHERE thread_id=?1",
            params![thread_id, queue_json, now],
        );
    }

    pub fn clear_active_run(&self, thread_id: &str) {
        let _ = self.conn().execute("DELETE FROM active_runs WHERE thread_id=?1", [thread_id]);
    }

    pub fn list_active_runs(&self) -> Vec<ActiveRun> {
        let c = self.conn();
        let Ok(mut st) = c.prepare(
            "SELECT thread_id, turn_seq, prompt, attachments, handoff, queue_json, attempts, started_at, updated_at \
             FROM active_runs ORDER BY started_at ASC",
        ) else {
            return vec![];
        };
        st.query_map([], |r| {
            Ok(ActiveRun {
                thread_id: r.get(0)?,
                turn_seq: r.get(1)?,
                prompt: r.get(2)?,
                attachments: r.get(3)?,
                handoff: r.get::<_, i64>(4)? != 0,
                queue_json: r.get(5)?,
                attempts: r.get(6)?,
                started_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    // ---- events ---------------------------------------------------------

    pub fn max_seq(&self, thread_id: &str) -> i64 {
        self.conn()
            .query_row("SELECT COALESCE(MAX(seq),0) FROM events WHERE thread_id=?1", [thread_id], |r| r.get(0))
            .unwrap_or(0)
    }

    pub fn insert_event(&self, thread_id: &str, ev: &Event) {
        let _ = self.conn().execute(
            "INSERT OR REPLACE INTO events(thread_id, seq, ts, kind, data) VALUES(?1,?2,?3,?4,?5)",
            params![thread_id, ev.seq, ev.ts, ev.kind, ev.data.to_string()],
        );
    }

    pub fn events_after(&self, thread_id: &str, after: i64) -> Vec<Event> {
        let c = self.conn();
        let mut st = match c.prepare("SELECT seq, ts, kind, data FROM events WHERE thread_id=?1 AND seq>?2 ORDER BY seq") {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map(params![thread_id, after], |r| {
            let data: String = r.get(3)?;
            Ok(Event { seq: r.get(0)?, ts: r.get(1)?, kind: r.get(2)?, data: serde_json::from_str(&data).unwrap_or(Value::Null) })
        })
        .map(|r| r.flatten().collect())
        .unwrap_or_default()
    }

    // ---- memory ---------------------------------------------------------

    pub fn list_memories(&self, scope: Option<&str>) -> Vec<Memory> {
        self.list_memories_filtered(scope, false)
    }

    pub fn list_memories_filtered(&self, scope: Option<&str>, include_archived: bool) -> Vec<Memory> {
        let c = self.conn();
        let status_clause = if include_archived { "" } else { "status='active'" };
        let (sql, arg): (String, Option<&str>) = match (scope, status_clause.is_empty()) {
            (Some(s), true) => (format!("SELECT {} FROM memories WHERE scope=?1 OR scope='global' ORDER BY pinned DESC, updated_at DESC", MEMORY_COLS), Some(s)),
            (Some(s), false) => (format!("SELECT {} FROM memories WHERE (scope=?1 OR scope='global') AND {} ORDER BY pinned DESC, updated_at DESC", MEMORY_COLS, status_clause), Some(s)),
            (None, true) => (format!("SELECT {} FROM memories ORDER BY pinned DESC, updated_at DESC", MEMORY_COLS), None),
            (None, false) => (format!("SELECT {} FROM memories WHERE {} ORDER BY pinned DESC, updated_at DESC", MEMORY_COLS, status_clause), None),
        };
        let mut st = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let rows = match arg {
            Some(a) => st.query_map([a], row_memory).map(|r| r.flatten().collect::<Vec<_>>()),
            None => st.query_map([], row_memory).map(|r| r.flatten().collect::<Vec<_>>()),
        };
        rows.unwrap_or_default()
    }

    pub fn list_pinned_memories(&self, scope: Option<&str>) -> Vec<Memory> {
        let c = self.conn();
        let (sql, arg): (String, Option<&str>) = match scope.filter(|s| !s.is_empty()) {
            Some(s) => (
                format!(
                    "SELECT {} FROM memories WHERE status='active' AND pinned=1 AND (scope=?1 OR scope='global') \
                     ORDER BY CASE WHEN scope=?1 THEN 0 ELSE 1 END, updated_at DESC",
                    MEMORY_COLS
                ),
                Some(s),
            ),
            None => (
                format!("SELECT {} FROM memories WHERE status='active' AND pinned=1 AND scope='global' ORDER BY updated_at DESC", MEMORY_COLS),
                None,
            ),
        };
        let mut st = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let rows = match arg {
            Some(a) => st.query_map([a], row_memory).map(|r| r.flatten().collect::<Vec<_>>()),
            None => st.query_map([], row_memory).map(|r| r.flatten().collect::<Vec<_>>()),
        };
        rows.unwrap_or_default()
    }

    pub fn get_memory(&self, id: i64) -> Option<Memory> {
        let sql = format!("SELECT {} FROM memories WHERE id=?1", MEMORY_COLS);
        self.conn().query_row(&sql, [id], row_memory).optional().ok().flatten()
    }

    pub fn add_memory(&self, scope: &str, kind: &str, title: &str, body: &str, tags: &str) -> Res<Memory> {
        self.add_memory_full(&MemoryInput {
            scope: scope.to_string(),
            kind: kind.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            tags: tags.to_string(),
            ..Default::default()
        })
    }

    pub fn add_memory_full(&self, m: &MemoryInput) -> Res<Memory> {
        let now = now_ms();
        let scope = if m.scope.trim().is_empty() { "global" } else { m.scope.trim() };
        let kind = normalize_memory_kind(&m.kind);
        let pinned = if kind == "invariant" { true } else { m.pinned };
        let expires_at = if m.expires_at > 0 {
            m.expires_at
        } else if kind == "working" {
            now + 7 * 24 * 60 * 60 * 1000
        } else {
            0
        };
        let conf = m.confidence.unwrap_or(1.0).clamp(0.1, 1.0);
        let verified_at = if !m.git_sha.trim().is_empty() { now } else { 0 };
        let c = self.conn();
        c.execute(
            "INSERT INTO memories(scope, kind, title, body, tags, created_at, updated_at, pinned, files, git_sha, verified_at, confidence, expires_at, status, superseded_by, source_thread, last_used_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?6,?7,?8,?9,?10,?11,?12,'active',0,?13,0)",
            params![
                scope,
                kind,
                m.title.trim(),
                m.body.trim(),
                m.tags.trim(),
                now,
                pinned as i64,
                normalize_csv_paths(&m.files),
                m.git_sha.trim(),
                verified_at,
                conf,
                expires_at,
                m.source_thread.trim(),
            ],
        )
        .map_err(e)?;
        let id = c.last_insert_rowid();
        drop(c);
        self.get_memory(id).ok_or_else(|| "memory insert failed".to_string())
    }

    pub fn update_memory(&self, id: i64, scope: &str, kind: &str, title: &str, body: &str, tags: &str) -> Res<Memory> {
        let existing = self.get_memory(id).ok_or_else(|| "memory not found".to_string())?;
        self.update_memory_full(
            id,
            &MemoryInput {
                scope: scope.to_string(),
                kind: kind.to_string(),
                title: title.to_string(),
                body: body.to_string(),
                tags: tags.to_string(),
                pinned: existing.pinned,
                files: existing.files,
                git_sha: existing.git_sha,
                confidence: Some(existing.confidence),
                expires_at: existing.expires_at,
                source_thread: existing.source_thread,
            },
        )
    }

    pub fn update_memory_full(&self, id: i64, m: &MemoryInput) -> Res<Memory> {
        let now = now_ms();
        let existing = self.get_memory(id).ok_or_else(|| "memory not found".to_string())?;
        let scope = if m.scope.trim().is_empty() { existing.scope.as_str() } else { m.scope.trim() };
        let kind = normalize_memory_kind(if m.kind.trim().is_empty() { &existing.kind } else { &m.kind });
        let git_sha = if m.git_sha.trim().is_empty() { existing.git_sha.clone() } else { m.git_sha.trim().to_string() };
        let verified_at = if !m.git_sha.trim().is_empty() { now } else { existing.verified_at };
        let conf = m.confidence.unwrap_or(existing.confidence).clamp(0.1, 1.0);
        let expires_at = if m.expires_at > 0 {
            m.expires_at
        } else if kind == "working" && existing.expires_at == 0 {
            now + 7 * 24 * 60 * 60 * 1000
        } else if kind != "working" {
            0
        } else {
            existing.expires_at
        };
        self.conn()
            .execute(
                "UPDATE memories SET scope=?2, kind=?3, title=?4, body=?5, tags=?6, updated_at=?7, \
                 pinned=?8, files=?9, git_sha=?10, verified_at=?11, confidence=?12, expires_at=?13 WHERE id=?1",
                params![
                    id,
                    scope,
                    kind,
                    m.title.trim(),
                    m.body.trim(),
                    m.tags.trim(),
                    now,
                    m.pinned as i64,
                    normalize_csv_paths(&m.files),
                    git_sha,
                    verified_at,
                    conf,
                    expires_at,
                ],
            )
            .map_err(e)?;
        self.get_memory(id).ok_or_else(|| "memory not found".to_string())
    }

    pub fn set_memory_pinned(&self, id: i64, pinned: bool) -> Res<Memory> {
        self.conn()
            .execute("UPDATE memories SET pinned=?2, updated_at=?3 WHERE id=?1", params![id, pinned as i64, now_ms()])
            .map_err(e)?;
        self.get_memory(id).ok_or_else(|| "memory not found".to_string())
    }

    pub fn verify_memory(&self, id: i64, git_sha: &str) -> Res<Memory> {
        let now = now_ms();
        self.conn()
            .execute(
                "UPDATE memories SET git_sha=CASE WHEN ?2 != '' THEN ?2 ELSE git_sha END, verified_at=?3, confidence=1.0, status='active', updated_at=?3 WHERE id=?1",
                params![id, git_sha.trim(), now],
            )
            .map_err(e)?;
        self.get_memory(id).ok_or_else(|| "memory not found".to_string())
    }

    pub fn archive_memory(&self, id: i64, status: &str, superseded_by: i64) -> Res<Memory> {
        let st = match status {
            "superseded" => "superseded",
            _ => "archived",
        };
        self.conn()
            .execute(
                "UPDATE memories SET status=?2, superseded_by=?3, pinned=0, updated_at=?4 WHERE id=?1",
                params![id, st, superseded_by, now_ms()],
            )
            .map_err(e)?;
        self.get_memory(id).ok_or_else(|| "memory not found".to_string())
    }

    pub fn restore_memory(&self, id: i64) -> Res<Memory> {
        self.conn()
            .execute(
                "UPDATE memories SET status='active', superseded_by=0, expires_at=0, confidence=MAX(confidence, 0.8), updated_at=?2 WHERE id=?1",
                params![id, now_ms()],
            )
            .map_err(e)?;
        self.get_memory(id).ok_or_else(|| "memory not found".to_string())
    }

    pub fn expire_working_memories(&self) -> Vec<Memory> {
        let now = now_ms();
        let c = self.conn();
        let sql = format!("SELECT {} FROM memories WHERE status='active' AND expires_at > 0 AND expires_at <= ?1", MEMORY_COLS);
        let expired: Vec<Memory> = c
            .prepare(&sql)
            .ok()
            .and_then(|mut st| st.query_map([now], row_memory).ok().map(|r| r.flatten().collect()))
            .unwrap_or_default();
        if !expired.is_empty() {
            let _ = c.execute(
                "UPDATE memories SET status='archived', pinned=0, updated_at=?1 WHERE status='active' AND expires_at > 0 AND expires_at <= ?1",
                [now],
            );
        }
        expired
    }

    pub fn delete_memory(&self, id: i64) -> Res<()> {
        self.conn().execute("DELETE FROM memories WHERE id=?1", [id]).map(|_| ()).map_err(e)
    }

    /// Re-scope all `thread:<thread_id>` memories to `project_id` when a standalone thread
    /// is assigned to a project workspace.
    pub fn migrate_thread_memories_to_project(&self, thread_id: &str, project_id: &str) -> i64 {
        let tid = thread_id.trim();
        let pid = project_id.trim();
        if tid.is_empty() || pid.is_empty() {
            return 0;
        }
        let from_scope = crate::memory::thread_scope(tid);
        let now = now_ms();
        self.conn()
            .execute(
                "UPDATE memories SET scope=?1, updated_at=?2 WHERE scope=?3",
                params![pid, now, from_scope],
            )
            .unwrap_or(0) as i64
    }

    /// Audit active `global` memories and move any project-specific or file-anchored notes
    /// out of `global` into their matching project or `thread:<id>` scope (or archive orphaned
    /// project-specific notes so they never pollute unrelated workspaces).
    /// Returns `(moved_or_archived_count, action_log)`.
    pub fn audit_and_rescope_global_memories(&self) -> (i64, Vec<Value>) {
        let globals: Vec<Memory> = self
            .list_memories_filtered(Some("global"), false)
            .into_iter()
            .filter(|m| m.scope == "global")
            .collect();
        if globals.is_empty() {
            return (0, vec![]);
        }

        let projects = self.list_projects();
        let threads = self.list_all_threads();
        let mut thread_tokens: Option<Vec<(Thread, std::collections::HashSet<String>, Vec<String>)>> = None;

        let mut moved = 0i64;
        let mut actions: Vec<Value> = vec![];
        let now = now_ms();

        for m in globals {
            let valid_global = crate::memory::is_valid_global_memory(&m.title, &m.body, &m.files);
            if valid_global {
                continue;
            }

            let mut target_scope: Option<String> = None;
            let mut target_source_thread = m.source_thread.clone();
            let mut reason = String::new();

            // 1) Direct source_thread match
            if !m.source_thread.is_empty() {
                if let Some(t) = threads.iter().find(|t| t.id == m.source_thread) {
                    if !t.project_id.is_empty() {
                        target_scope = Some(t.project_id.clone());
                        reason = format!("Moved project-specific note from global to project {}", t.project_id);
                    } else {
                        target_scope = Some(crate::memory::thread_scope(&t.id));
                        reason = format!("Scoped thread-specific note from global to thread {}", t.id);
                    }
                }
            }

            // 2) Match against registered projects by anchored files on disk or explicit project name
            if target_scope.is_none() {
                let files = crate::memory::parse_files(&m.files);
                if !files.is_empty() {
                    let mut best_proj: Option<(&Project, usize)> = None;
                    for p in &projects {
                        let root = Path::new(&p.path);
                        let hits = files.iter().filter(|f| root.join(f).exists()).count();
                        if hits > 0 && best_proj.map(|(_, c)| hits > c).unwrap_or(true) {
                            best_proj = Some((p, hits));
                        }
                    }
                    if let Some((p, _)) = best_proj {
                        target_scope = Some(p.id.clone());
                        reason = format!("Matched anchored files on disk to project {}", p.name);
                    }
                }
            }
            if target_scope.is_none() {
                let title_tags = format!("{} {}", m.title, m.tags).to_ascii_lowercase();
                for p in &projects {
                    let pname = p.name.trim().to_ascii_lowercase();
                    if pname.len() >= 4 && title_tags.contains(&pname) {
                        target_scope = Some(p.id.clone());
                        reason = format!("Matched project name '{}' in note", p.name);
                        break;
                    }
                }
            }

            // 3) Match against threads (preferring unassigned threads) by touched files & content token overlap
            if target_scope.is_none() && !threads.is_empty() {
                let cache = thread_tokens.get_or_insert_with(|| {
                    threads
                        .iter()
                        .map(|t| {
                            let mut text = format!("{} {}", t.title, t.touched_files);
                            let evs = self.events_after(&t.id, 0);
                            let mut sampled = 0usize;
                            for ev in evs.iter() {
                                if matches!(ev.kind.as_str(), "user" | "text" | "compact") {
                                    if let Some(s) = ev.data.get("text").or_else(|| ev.data.get("summary")).and_then(|x| x.as_str()) {
                                        text.push(' ');
                                        text.push_str(&s.chars().take(600).collect::<String>());
                                        sampled += 1;
                                        if sampled >= 10 {
                                            break;
                                        }
                                    }
                                }
                            }
                            let toks = crate::memory::token_set(&text);
                            let tfiles = crate::memory::parse_files(&t.touched_files);
                            (t.clone(), toks, tfiles)
                        })
                        .collect()
                });

                let m_toks = crate::memory::token_set(&format!("{} {} {} {}", m.title, m.body, m.tags, m.files));
                let m_files = crate::memory::parse_files(&m.files);
                let mut best: Option<(&Thread, usize)> = None;
                for (t, t_toks, t_files) in cache.iter() {
                    let mut score = m_toks.intersection(t_toks).count();
                    for mf in &m_files {
                        let mf_l = mf.to_ascii_lowercase();
                        if t_files.iter().any(|tf| {
                            let tf_l = tf.to_ascii_lowercase();
                            tf_l == mf_l || tf_l.ends_with(&format!("/{}", mf_l)) || mf_l.ends_with(&format!("/{}", tf_l))
                        }) {
                            score += 6;
                        }
                    }
                    // Slight preference for unassigned threads since polluted globals originate there
                    if t.project_id.is_empty() && score >= 2 {
                        score += 2;
                    }
                    if score >= 3 && best.map(|(_, bs)| score > bs).unwrap_or(true) {
                        best = Some((t, score));
                    }
                }
                if let Some((t, _)) = best {
                    target_source_thread = t.id.clone();
                    if !t.project_id.is_empty() {
                        target_scope = Some(t.project_id.clone());
                        reason = format!("Matched thread '{}' → project {}", t.title, t.project_id);
                    } else {
                        target_scope = Some(crate::memory::thread_scope(&t.id));
                        reason = format!("Scoped thread-specific note to thread '{}'", t.title);
                    }
                }
            }

            if let Some(new_scope) = target_scope {
                if self
                    .conn()
                    .execute(
                        "UPDATE memories SET scope=?2, source_thread=?3, updated_at=?4 WHERE id=?1",
                        params![m.id, new_scope, target_source_thread, now],
                    )
                    .is_ok()
                {
                    moved += 1;
                    actions.push(serde_json::json!({
                        "op": "rescope",
                        "id": m.id,
                        "title": m.title,
                        "scope": new_scope,
                        "reason": reason,
                    }));
                }
            } else {
                // Truly orphaned project/file-specific note with no matching project or thread in DB:
                // archive (non-destructive) so it never pollutes unrelated projects.
                if self.archive_memory(m.id, "archived", 0).is_ok() {
                    moved += 1;
                    actions.push(serde_json::json!({
                        "op": "archive",
                        "id": m.id,
                        "title": m.title,
                        "reason": "Archived project-specific note from global scope (no matching project or thread)"
                    }));
                }
            }
        }
        (moved, actions)
    }

    pub fn bump_memory_use(&self, ids: &[i64]) {
        let now = now_ms();
        let c = self.conn();
        for id in ids {
            let _ = c.execute("UPDATE memories SET uses=uses+1, last_used_at=?2 WHERE id=?1", params![id, now]);
        }
    }

    pub fn add_memory_uses(&self, id: i64, extra_uses: i64) {
        if extra_uses <= 0 {
            return;
        }
        let _ = self.conn().execute("UPDATE memories SET uses=uses+?2 WHERE id=?1", params![id, extra_uses]);
    }

    /// Full-text search (bm25), restricted to active notes in global + the given project scope.
    pub fn search_memories(&self, fts_query: &str, scope: Option<&str>, limit: i64) -> Vec<Memory> {
        if fts_query.trim().is_empty() {
            return vec![];
        }
        let c = self.conn();
        let sql = format!(
            "SELECT {} FROM memories_fts f JOIN memories m ON m.id=f.rowid \
             WHERE memories_fts MATCH ?1 AND m.status = 'active' AND (?2 = '' OR m.scope = 'global' OR m.scope = ?2) \
             ORDER BY bm25(memories_fts, 4.0, 1.0, 2.0) LIMIT ?3",
            MEMORY_COLS_M
        );
        let mut st = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map(params![fts_query, scope.unwrap_or(""), limit], row_memory)
            .map(|r| r.flatten().collect())
            .unwrap_or_default()
    }

    // ---- memory reflections (dream journal) -----------------------------

    pub fn start_reflection(&self, scope: &str, trigger: &str, seat: &str, model: &str) -> Res<i64> {
        let now = now_ms();
        let c = self.conn();
        c.execute(
            "INSERT INTO memory_reflections(scope, trigger, status, seat, model, started_at) VALUES(?1,?2,'running',?3,?4,?5)",
            params![scope, trigger, seat, model, now],
        )
        .map_err(e)?;
        Ok(c.last_insert_rowid())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_reflection(
        &self,
        id: i64,
        status: &str,
        seat: &str,
        model: &str,
        threads_scanned: i64,
        memories_scanned: i64,
        created_count: i64,
        updated_count: i64,
        merged_count: i64,
        archived_count: i64,
        verified_count: i64,
        summary: &str,
        details: &Value,
    ) -> Res<ReflectionRun> {
        let now = now_ms();
        self.conn()
            .execute(
                "UPDATE memory_reflections SET status=?2, seat=?3, model=?4, threads_scanned=?5, memories_scanned=?6, \
                 created_count=?7, updated_count=?8, merged_count=?9, archived_count=?10, verified_count=?11, \
                 summary=?12, details=?13, finished_at=?14 WHERE id=?1",
                params![
                    id,
                    status,
                    seat,
                    model,
                    threads_scanned,
                    memories_scanned,
                    created_count,
                    updated_count,
                    merged_count,
                    archived_count,
                    verified_count,
                    summary,
                    details.to_string(),
                    now,
                ],
            )
            .map_err(e)?;
        self.get_reflection(id).ok_or_else(|| "reflection not found".into())
    }

    pub fn get_reflection(&self, id: i64) -> Option<ReflectionRun> {
        self.conn()
            .query_row(
                "SELECT id, scope, trigger, status, seat, model, threads_scanned, memories_scanned, \
                 created_count, updated_count, merged_count, archived_count, verified_count, summary, details, started_at, finished_at \
                 FROM memory_reflections WHERE id=?1",
                [id],
                row_reflection,
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn list_reflections(&self, scope: Option<&str>, limit: i64) -> Vec<ReflectionRun> {
        let c = self.conn();
        let base = "SELECT id, scope, trigger, status, seat, model, threads_scanned, memories_scanned, \
                    created_count, updated_count, merged_count, archived_count, verified_count, summary, details, started_at, finished_at \
                    FROM memory_reflections";
        let (sql, arg): (String, Option<&str>) = match scope.filter(|s| !s.is_empty()) {
            Some(s) => (format!("{} WHERE scope=?1 ORDER BY started_at DESC LIMIT ?2", base), Some(s)),
            None => (format!("{} ORDER BY started_at DESC LIMIT ?1", base), None),
        };
        let mut st = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let rows = match arg {
            Some(s) => st.query_map(params![s, limit], row_reflection).map(|r| r.flatten().collect::<Vec<_>>()),
            None => st.query_map([limit], row_reflection).map(|r| r.flatten().collect::<Vec<_>>()),
        };
        rows.unwrap_or_default()
    }
}

pub fn normalize_memory_kind(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "invariant" | "rule" | "convention" => "invariant",
        "decision" | "architecture" | "adr" => "decision",
        "gotcha" | "pitfall" | "quirk" | "bug" => "gotcha",
        "working" | "wip" | "task" => "working",
        _ => "note",
    }
}

pub fn normalize_csv_paths(raw: &str) -> String {
    let mut out: Vec<String> = vec![];
    for part in raw.split(|c| c == ',' || c == '\n' || c == ';') {
        let clean = part.trim().trim_matches('`').replace('\\', "/").trim_start_matches("./").to_string();
        if !clean.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(&clean)) {
            out.push(clean);
        }
        if out.len() >= 24 {
            break;
        }
    }
    out.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_pin_and_unassigned_threads_reassign_cleanly() {
        let s = Store::open_memory().unwrap();
        let d1 = std::env::temp_dir().join(format!("ks-p1-{}", new_id("d")));
        let d2 = std::env::temp_dir().join(format!("ks-p2-{}", new_id("d")));
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();

        let p1 = s.add_project(&d1.to_string_lossy()).unwrap();
        let p2 = s.add_project(&d2.to_string_lossy()).unwrap();
        assert!(!p1.pinned);
        let p1_pinned = s.set_project_pinned(&p1.id, true).unwrap();
        assert!(p1_pinned.pinned);
        let projs = s.list_projects();
        assert_eq!(projs[0].id, p1.id);

        // Unassigned thread (empty project_id) + project thread appear together in list_all_threads
        let mut t_free = s.create_thread("", "claude", "auto", "edit", "", "", "General chat").unwrap();
        let t_proj = s.create_thread(&p2.id, "codex", "auto", "edit", "", "", "Project chat").unwrap();
        assert_eq!(t_free.project_id, "");
        assert_eq!(s.list_all_threads().len(), 2);

        // Reassign unassigned thread into p1
        t_free.project_id = p1.id.clone();
        s.save_thread(&t_free).unwrap();
        let reloaded = s.get_thread(&t_free.id).unwrap();
        assert_eq!(reloaded.project_id, p1.id);
        assert_eq!(s.list_threads(&p1.id).len(), 1);
        assert_eq!(s.list_threads(&p2.id)[0].id, t_proj.id);

        let _ = std::fs::remove_dir_all(&d1);
        let _ = std::fs::remove_dir_all(&d2);
    }
}
