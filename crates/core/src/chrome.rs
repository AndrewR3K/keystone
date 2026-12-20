//! Local Chrome profile discovery and safe bookmarks + history importer.
//!
//! Only reads unencrypted Chrome Bookmarks JSON and a read-only snapshot of Chrome's History
//! SQLite database. Never touches or decrypts Chrome's cookies, passwords, or Login Data.

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::store::Store;
use crate::util::{home_dir, new_id, now_ms};

#[derive(Debug, Clone, Serialize)]
pub struct ChromeProfile {
    pub dir: String,
    pub name: String,
    pub has_bookmarks: bool,
    pub has_history: bool,
    pub bookmark_count: usize,
}

/// Locate the platform's Chrome User Data directory.
pub fn chrome_user_data_dir() -> Option<PathBuf> {
    let cand = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Local"))
            .join("Google")
            .join("Chrome")
            .join("User Data")
    } else if cfg!(target_os = "macos") {
        home_dir().join("Library").join("Application Support").join("Google").join("Chrome")
    } else {
        home_dir().join(".config").join("google-chrome")
    };
    if cand.is_dir() {
        Some(cand)
    } else {
        None
    }
}

fn count_bookmarks(v: &Value) -> usize {
    match v.get("type").and_then(|x| x.as_str()) {
        Some("url") => 1,
        Some("folder") => v
            .get("children")
            .and_then(|c| c.as_array())
            .map(|a| a.iter().map(count_bookmarks).sum())
            .unwrap_or(0),
        _ => 0,
    }
}

fn collect_bookmarks(v: &Value, folder: &str, out: &mut Vec<(String, String, String)>) {
    match v.get("type").and_then(|x| x.as_str()) {
        Some("url") => {
            let url = v.get("url").and_then(|x| x.as_str()).unwrap_or("").trim();
            let title = v.get("name").and_then(|x| x.as_str()).unwrap_or(url).trim();
            if url.starts_with("http://") || url.starts_with("https://") {
                out.push((folder.to_string(), title.to_string(), url.to_string()));
            }
        }
        Some("folder") => {
            let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let next = if folder.is_empty() {
                name.to_string()
            } else if name.is_empty() {
                folder.to_string()
            } else {
                format!("{}/{}", folder, name)
            };
            if let Some(children) = v.get("children").and_then(|c| c.as_array()) {
                for ch in children {
                    collect_bookmarks(ch, &next, out);
                }
            }
        }
        _ => {}
    }
}

/// List local Chrome profiles available for bookmark/history import.
pub fn list_profiles() -> Value {
    let Some(base) = chrome_user_data_dir() else {
        return json!({ "found": false, "path": "", "profiles": [] });
    };
    let local_state: Value = std::fs::read_to_string(base.join("Local State"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let info_cache = local_state.get("profile").and_then(|p| p.get("info_cache")).and_then(|x| x.as_object());

    let mut profiles: Vec<ChromeProfile> = vec![];
    if let Ok(rd) = std::fs::read_dir(&base) {
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_dir() {
                continue;
            }
            let dir = ent.file_name().to_string_lossy().to_string();
            if dir != "Default" && !dir.starts_with("Profile ") {
                continue;
            }
            let bm_path = p.join("Bookmarks");
            let hist_path = p.join("History");
            let has_bookmarks = bm_path.is_file();
            let has_history = hist_path.is_file();
            if !has_bookmarks && !has_history {
                continue;
            }
            let bookmark_count = std::fs::read_to_string(&bm_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.get("roots").and_then(|r| r.as_object()).map(|roots| roots.values().map(count_bookmarks).sum()))
                .unwrap_or(0);
            let name = info_cache
                .and_then(|m| m.get(&dir))
                .and_then(|entry| entry.get("name").and_then(|x| x.as_str()))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&dir)
                .to_string();
            profiles.push(ChromeProfile { dir, name, has_bookmarks, has_history, bookmark_count });
        }
    }
    profiles.sort_by(|a, b| a.dir.cmp(&b.dir));
    json!({
        "found": true,
        "path": base.to_string_lossy(),
        "profiles": profiles,
    })
}

fn parse_bookmarks_file(path: &Path) -> Result<Vec<(String, String, String)>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("Could not read Chrome Bookmarks: {}", e))?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("Invalid Chrome Bookmarks JSON: {}", e))?;
    let mut out = vec![];
    if let Some(roots) = v.get("roots").and_then(|r| r.as_object()) {
        for (root_name, node) in roots {
            let label = match root_name.as_str() {
                "bookmark_bar" => "Bookmarks bar",
                "other" => "Other",
                "synced" => "Mobile",
                other => other,
            };
            if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
                for ch in children {
                    collect_bookmarks(ch, label, &mut out);
                }
            }
        }
    }
    Ok(out)
}

fn read_history_snapshot(hist_path: &Path, limit: usize) -> Result<Vec<(String, String, i64, i64)>, String> {
    // Copy Chrome's History DB to a temp file so importing works smoothly even while Chrome is running.
    let tmp = std::env::temp_dir().join(format!("keystone-chrome-hist-{}.sqlite", new_id("h")));
    std::fs::copy(hist_path, &tmp).map_err(|e| format!("Could not snapshot Chrome History: {}", e))?;
    let res = (|| -> Result<Vec<(String, String, i64, i64)>, String> {
        let conn = Connection::open(&tmp).map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT url, title, visit_count, last_visit_time FROM urls WHERE hidden = 0 AND (url LIKE 'http://%' OR url LIKE 'https://%') ORDER BY last_visit_time DESC LIMIT ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([limit as i64], |r| {
                let url: String = r.get(0)?;
                let title: String = r.get::<_, Option<String>>(1)?.unwrap_or_default();
                let visits: i64 = r.get::<_, Option<i64>>(2)?.unwrap_or(1);
                // Chrome timestamps are microseconds since 1601-01-01 UTC; convert to Unix ms.
                let chrome_us: i64 = r.get::<_, Option<i64>>(3)?.unwrap_or(0);
                let unix_ms = if chrome_us > 11_644_473_600_000_000 {
                    (chrome_us - 11_644_473_600_000_000) / 1000
                } else {
                    now_ms()
                };
                Ok((url, title, visits, unix_ms))
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().collect())
    })();
    let _ = std::fs::remove_file(&tmp);
    res
}

/// Import bookmarks and/or recent history from a chosen Chrome profile into Keystone's store.
pub fn import_profile(store: &Store, profile_dir: &str, import_bookmarks: bool, import_history: bool) -> Result<Value, String> {
    if profile_dir.contains("..") || profile_dir.contains('/') || profile_dir.contains('\\') {
        return Err("Invalid profile name".into());
    }
    let base = chrome_user_data_dir().ok_or("Chrome User Data folder was not found on this machine")?;
    let pdir = base.join(profile_dir);
    if !pdir.is_dir() {
        return Err(format!("Chrome profile '{}' not found", profile_dir));
    }
    let mut bookmarks_imported = 0usize;
    let mut history_imported = 0usize;

    if import_bookmarks {
        let bm_path = pdir.join("Bookmarks");
        if bm_path.is_file() {
            let items = parse_bookmarks_file(&bm_path)?;
            for (folder, title, url) in items.into_iter().take(500) {
                if store.upsert_bookmark(&folder, &title, &url, "chrome").is_ok() {
                    bookmarks_imported += 1;
                }
            }
        }
    }
    if import_history {
        let hist_path = pdir.join("History");
        if hist_path.is_file() {
            let items = read_history_snapshot(&hist_path, 250)?;
            for (url, title, visits, visited_at) in items {
                if store.upsert_browser_history(&url, &title, visits, visited_at).is_ok() {
                    history_imported += 1;
                }
            }
        }
    }
    Ok(json!({
        "profile": profile_dir,
        "bookmarks_imported": bookmarks_imported,
        "history_imported": history_imported,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chrome_bookmarks_recursively() {
        let tmp = std::env::temp_dir().join(format!("ks-bm-{}.json", new_id("b")));
        std::fs::write(
            &tmp,
            r#"{
              "roots": {
                "bookmark_bar": {
                  "type": "folder",
                  "children": [
                    { "type": "url", "name": "Local", "url": "http://localhost:3000" },
                    { "type": "url", "name": "Bad", "url": "javascript:alert(1)" },
                    { "type": "folder", "name": "Work", "children": [
                      { "type": "url", "name": "GitHub", "url": "https://github.com" }
                    ]}
                  ]
                }
              }
            }"#,
        )
        .unwrap();
        let out = parse_bookmarks_file(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], ("Bookmarks bar".into(), "Local".into(), "http://localhost:3000".into()));
        assert_eq!(out[1], ("Bookmarks bar/Work".into(), "GitHub".into(), "https://github.com".into()));
    }
}
