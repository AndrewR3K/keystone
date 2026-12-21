//! Lighthouse integration: runs Google Lighthouse headless against any HTTP(S) URL (including
//! localhost dev servers) and parses the output into a compact, actionable summary of category
//! scores, Core Web Vitals, and top failing/opportunity audits, plus a full official HTML report.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::util::{command, kill_tree, new_id, now_ms, which};

pub fn managed_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("tools").join("lighthouse")
}

pub fn reports_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("lighthouse")
}

/// Locate the Lighthouse executable (Keystone's managed install first, then PATH).
pub fn find_lighthouse(data_dir: &Path) -> Option<PathBuf> {
    let bin_dir = managed_dir(data_dir).join("node_modules").join(".bin");
    let names: &[&str] = if cfg!(windows) { &["lighthouse.cmd", "lighthouse.exe", "lighthouse"] } else { &["lighthouse"] };
    for n in names {
        let p = bin_dir.join(n);
        if p.is_file() {
            return Some(p);
        }
    }
    which("lighthouse")
}

/// Resolve a `.cmd` shim for lighthouse directly to `node <entry.js>` when possible so we never
/// flash a shell or leave orphaned cmd.exe children on Windows.
fn resolve_lighthouse_cmd(bin: &Path) -> (PathBuf, Vec<String>) {
    #[cfg(windows)]
    {
        if bin.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("cmd")).unwrap_or(false) {
            if let Some(dir) = bin.parent() {
                let entry = dir.parent().map(|nm| nm.join("lighthouse").join("cli").join("index.js"));
                if let Some(js) = entry.filter(|p| p.is_file()) {
                    if let Some(node) = which("node") {
                        return (node, vec![js.to_string_lossy().to_string()]);
                    }
                }
            }
        }
    }
    (bin.to_path_buf(), vec![])
}

/// Locate Chrome, Edge, Brave, or Chromium for Lighthouse's `CHROME_PATH`.
pub fn find_browser_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("CHROME_PATH") {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(pb);
        }
    }
    #[cfg(windows)]
    {
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
        let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let candidates = [
            PathBuf::from(&pf).join(r"Google\Chrome\Application\chrome.exe"),
            PathBuf::from(&pf86).join(r"Google\Chrome\Application\chrome.exe"),
            PathBuf::from(&local).join(r"Google\Chrome\Application\chrome.exe"),
            PathBuf::from(&pf86).join(r"Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(&pf).join(r"Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(&pf).join(r"BraveSoftware\Brave-Browser\Application\brave.exe"),
        ];
        for c in candidates {
            if c.is_file() {
                return Some(c);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for p in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ] {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }
    for name in ["google-chrome", "chromium", "chromium-browser", "microsoft-edge", "chrome", "msedge"] {
        if let Some(p) = which(name) {
            return Some(p);
        }
    }
    None
}

/// Install `lighthouse` locally into `<data_dir>/tools/lighthouse` using npm.
pub fn install_managed(data_dir: &Path) -> Result<PathBuf, String> {
    if let Some(existing) = find_lighthouse(data_dir) {
        return Ok(existing);
    }
    let npm = which("npm").ok_or("Node.js / npm is required to install Lighthouse.")?;
    let dir = managed_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create tools dir: {}", e))?;
    let pkg = dir.join("package.json");
    if !pkg.is_file() {
        let _ = std::fs::write(&pkg, "{\"name\":\"keystone-lighthouse\",\"private\":true}\n");
    }
    let mut cmd = command(&npm);
    cmd.args(["install", "--no-audit", "--no-fund", "lighthouse"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| format!("Could not run npm install lighthouse: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { "npm install lighthouse failed".into() } else { err });
    }
    find_lighthouse(data_dir).ok_or_else(|| "Lighthouse installed, but its binary was not found.".into())
}

pub fn status(data_dir: &Path) -> Value {
    let lh = find_lighthouse(data_dir);
    let browser = find_browser_binary();
    let recent = list_recent_reports(data_dir, 10);
    json!({
        "installed": lh.is_some(),
        "lighthouse_path": lh.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "browser_found": browser.is_some(),
        "browser_path": browser.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "ready": lh.is_some() && browser.is_some(),
        "recent": recent,
    })
}

pub fn list_recent_reports(data_dir: &Path, limit: usize) -> Vec<Value> {
    let dir = reports_dir(data_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else { return vec![] };
    let mut files: Vec<_> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".summary.json"))
        .collect();
    files.sort_by_key(|e| std::cmp::Reverse(e.metadata().and_then(|m| m.modified()).ok()));
    let mut out = vec![];
    for f in files.into_iter().take(limit) {
        if let Ok(raw) = std::fs::read_to_string(f.path()) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                out.push(v);
            }
        }
    }
    out
}

pub fn read_report_html(data_dir: &Path, id: &str) -> Result<String, String> {
    let clean: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    if clean.is_empty() || clean != id {
        return Err("Invalid report id".into());
    }
    let path = reports_dir(data_dir).join(format!("{}.report.html", clean));
    std::fs::read_to_string(&path).map_err(|_| "Lighthouse report not found".into())
}

/// Run Lighthouse headless against `url` and return a structured summary + full HTML report URL.
pub fn run_audit(
    data_dir: &Path,
    api_url: &str,
    raw_url: &str,
    preset: &str,
    categories: &[String],
) -> Result<Value, String> {
    let url = crate::web::validate_browser_or_audit_url(None, api_url, raw_url)?;
    let lh_bin = match find_lighthouse(data_dir) {
        Some(p) => p,
        None => install_managed(data_dir)?,
    };
    let browser_bin = find_browser_binary()
        .ok_or("No Chromium-based browser (Chrome, Edge, or Brave) was found for Lighthouse.")?;

    let dir = reports_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create lighthouse report dir: {}", e))?;

    // Prune older reports beyond 25 runs.
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut summaries: Vec<_> = rd
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".summary.json"))
            .collect();
        if summaries.len() > 25 {
            summaries.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
            for old in summaries.iter().take(summaries.len() - 25) {
                let stem = old.file_name().to_string_lossy().trim_end_matches(".summary.json").to_string();
                let _ = std::fs::remove_file(dir.join(format!("{}.summary.json", stem)));
                let _ = std::fs::remove_file(dir.join(format!("{}.report.html", stem)));
                let _ = std::fs::remove_file(dir.join(format!("{}.report.json", stem)));
            }
        }
    }

    let report_id = new_id("lh");
    let base_out = dir.join(&report_id);
    let form_factor = if preset.eq_ignore_ascii_case("desktop") { "desktop" } else { "mobile" };
    let valid_cats: Vec<String> = categories
        .iter()
        .map(|c| c.trim().to_lowercase())
        .filter(|c| matches!(c.as_str(), "performance" | "accessibility" | "best-practices" | "seo"))
        .collect();
    let cats: Vec<String> = if valid_cats.is_empty() {
        vec!["performance".into(), "accessibility".into(), "best-practices".into(), "seo".into()]
    } else {
        valid_cats
    };

    let (program, pre) = resolve_lighthouse_cmd(&lh_bin);
    let mut cmd = command(&program);
    cmd.args(pre);
    cmd.arg(&url)
        .arg("--output=json")
        .arg("--output=html")
        .arg(format!("--output-path={}", base_out.display()))
        .arg(format!("--only-categories={}", cats.join(",")))
        .arg("--quiet")
        .arg("--no-enable-error-reporting")
        .arg("--chrome-flags=--headless=new --disable-gpu --no-first-run --no-default-browser-check");
    if form_factor == "desktop" {
        cmd.arg("--preset=desktop");
    }
    cmd.env("CHROME_PATH", &browser_bin)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| format!("Failed to start Lighthouse: {}", e))?;
    let mut stderr_pipe = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr_pipe.as_mut() {
            let _ = std::io::Read::read_to_string(e, &mut s);
        }
        s
    });
    let mut stdout_pipe = child.stdout.take();
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = stdout_pipe.as_mut() {
            let _ = std::io::Read::read_to_string(o, &mut s);
        }
        s
    });

    let timeout = Duration::from_secs(90);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() > timeout {
                    kill_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("Lighthouse timed out after 90s.".into());
                }
                std::thread::sleep(Duration::from_millis(80));
            }
            Err(e) => return Err(format!("Lighthouse wait failed: {}", e)),
        }
    }
    let stderr = err_reader.join().unwrap_or_default();
    let stdout = out_reader.join().unwrap_or_default();

    let json_path = dir.join(format!("{}.report.json", report_id));
    let html_path = dir.join(format!("{}.report.html", report_id));
    let raw_json = std::fs::read_to_string(&json_path).map_err(|_| {
        let detail = if !stderr.trim().is_empty() { stderr.trim() } else { stdout.trim() };
        format!(
            "Lighthouse did not produce a report{}",
            if detail.is_empty() { String::new() } else { format!(": {}", crate::util::truncate(detail, 500)) }
        )
    })?;

    let lhr: Value = serde_json::from_str(&raw_json).map_err(|e| format!("Could not parse Lighthouse JSON: {}", e))?;
    let report_url = format!("{}/api/lighthouse/report/{}", api_url.trim_end_matches('/'), report_id);
    let summary = summarize_lhr(&lhr, &report_id, form_factor, started.elapsed().as_millis() as i64, &html_path, &report_url);
    let _ = std::fs::write(
        dir.join(format!("{}.summary.json", report_id)),
        serde_json::to_string_pretty(&summary).unwrap_or_default(),
    );
    // Keep HTML report and compact summary; delete giant raw JSON after parsing to save disk space.
    let _ = std::fs::remove_file(&json_path);
    Ok(summary)
}

/// Parse a raw Lighthouse JSON result (`LHR`) into a compact, high-signal summary for UI + agents.
pub fn summarize_lhr(
    lhr: &Value,
    report_id: &str,
    form_factor: &str,
    duration_ms: i64,
    html_path: &Path,
    report_url: &str,
) -> Value {
    let final_url = lhr
        .get("finalDisplayedUrl")
        .or_else(|| lhr.get("finalUrl"))
        .or_else(|| lhr.get("requestedUrl"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let runtime_error = lhr.pointer("/runtimeError/message").and_then(|x| x.as_str()).filter(|s| !s.is_empty());

    // 1. Category scores (0..100)
    let mut scores = serde_json::Map::new();
    if let Some(cats) = lhr.get("categories").and_then(|x| x.as_object()) {
        for (cid, cv) in cats {
            if let Some(sc) = cv.get("score").and_then(|x| x.as_f64()) {
                scores.insert(cid.clone(), json!((sc * 100.0).round() as i64));
            }
        }
    }

    // 2. Core Web Vitals & primary timing metrics
    let metric_keys = [
        ("lcp", "largest-contentful-paint"),
        ("cls", "cumulative-layout-shift"),
        ("tbt", "total-blocking-time"),
        ("fcp", "first-contentful-paint"),
        ("si", "speed-index"),
        ("tti", "interactive"),
        ("ttfb", "server-response-time"),
    ];
    let audits = lhr.get("audits").and_then(|x| x.as_object());
    let mut metrics = serde_json::Map::new();
    if let Some(amap) = audits {
        for (short, id) in metric_keys {
            if let Some(a) = amap.get(id) {
                let display = a.get("displayValue").and_then(|x| x.as_str()).unwrap_or("");
                let numeric = a.get("numericValue").and_then(|x| x.as_f64());
                let score = a.get("score").and_then(|x| x.as_f64()).map(|s| (s * 100.0).round() as i64);
                if !display.is_empty() || numeric.is_some() {
                    metrics.insert(
                        short.into(),
                        json!({
                            "display": display,
                            "value": numeric,
                            "score": score,
                        }),
                    );
                }
            }
        }
    }

    // 3. Top failing audits & performance opportunities per category
    let mut issues: Vec<Value> = vec![];
    if let (Some(cats), Some(amap)) = (lhr.get("categories").and_then(|x| x.as_object()), audits) {
        let mut seen = std::collections::HashSet::new();
        for (cid, cv) in cats {
            let Some(refs) = cv.get("auditRefs").and_then(|x| x.as_array()) else { continue };
            let mut cat_issues: Vec<(f64, Value)> = vec![];
            for r in refs {
                let aid = r.get("id").and_then(|x| x.as_str()).unwrap_or("");
                if aid.is_empty() || !seen.insert(format!("{}:{}", cid, aid)) {
                    continue;
                }
                let weight = r.get("weight").and_then(|x| x.as_f64()).unwrap_or(0.0);
                let Some(a) = amap.get(aid) else { continue };
                let Some(score) = a.get("score").and_then(|x| x.as_f64()) else { continue };
                if score >= 0.9 {
                    continue;
                }
                let mode = a.get("scoreDisplayMode").and_then(|x| x.as_str()).unwrap_or("");
                if matches!(mode, "informative" | "notApplicable" | "manual") {
                    continue;
                }
                let title = a.get("title").and_then(|x| x.as_str()).unwrap_or(aid);
                let display = a.get("displayValue").and_then(|x| x.as_str()).unwrap_or("");
                let savings_ms = a.pointer("/details/overallSavingsMs").and_then(|x| x.as_f64()).unwrap_or(0.0);
                let savings_bytes = a.pointer("/details/overallSavingsBytes").and_then(|x| x.as_f64()).unwrap_or(0.0);
                // Extract up to 3 concrete failing items (CSS selector or URL) so agents can fix directly.
                let mut targets: Vec<String> = vec![];
                if let Some(items) = a.pointer("/details/items").and_then(|x| x.as_array()) {
                    for it in items.iter().take(3) {
                        if let Some(sel) = it.pointer("/node/selector").and_then(|x| x.as_str()) {
                            targets.push(sel.to_string());
                        } else if let Some(u) = it.get("url").and_then(|x| x.as_str()) {
                            targets.push(u.to_string());
                        }
                    }
                }
                let rank = (1.0 - score) * (weight.max(1.0) + savings_ms / 100.0 + savings_bytes / 10_000.0);
                let mut item = json!({
                    "category": cid,
                    "id": aid,
                    "title": title,
                    "score": (score * 100.0).round() as i64,
                });
                if !display.is_empty() {
                    item["display"] = json!(display);
                }
                if savings_ms > 0.0 {
                    item["savings_ms"] = json!(savings_ms.round() as i64);
                }
                if savings_bytes > 0.0 {
                    item["savings_bytes"] = json!(savings_bytes.round() as i64);
                }
                if !targets.is_empty() {
                    item["targets"] = json!(targets);
                }
                cat_issues.push((rank, item));
            }
            cat_issues.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            for (_, it) in cat_issues.into_iter().take(6) {
                issues.push(it);
            }
        }
    }

    json!({
        "id": report_id,
        "url": final_url,
        "preset": form_factor,
        "ts": now_ms(),
        "duration_ms": duration_ms,
        "runtime_error": runtime_error,
        "scores": Value::Object(scores),
        "metrics": Value::Object(metrics),
        "issues": issues,
        "html_report_path": html_path.to_string_lossy(),
        "report_url": report_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_lhr_scores_cwv_and_top_issues() {
        let sample = json!({
            "finalDisplayedUrl": "https://example.com/",
            "categories": {
                "performance": {
                    "score": 0.84,
                    "auditRefs": [
                        { "id": "largest-contentful-paint", "weight": 25 },
                        { "id": "unused-javascript", "weight": 0 }
                    ]
                },
                "accessibility": {
                    "score": 0.92,
                    "auditRefs": [
                        { "id": "image-alt", "weight": 10 }
                    ]
                }
            },
            "audits": {
                "largest-contentful-paint": { "title": "Largest Contentful Paint", "score": 0.72, "displayValue": "3.1 s", "numericValue": 3100.0, "scoreDisplayMode": "numeric" },
                "cumulative-layout-shift": { "title": "CLS", "score": 1.0, "displayValue": "0.01", "numericValue": 0.01, "scoreDisplayMode": "numeric" },
                "unused-javascript": {
                    "title": "Reduce unused JavaScript",
                    "score": 0.4,
                    "displayValue": "Potential savings of 120 KiB",
                    "scoreDisplayMode": "numeric",
                    "details": { "overallSavingsMs": 450, "overallSavingsBytes": 122880, "items": [{ "url": "https://example.com/app.js" }] }
                },
                "image-alt": {
                    "title": "Image elements have [alt] attributes",
                    "score": 0.0,
                    "scoreDisplayMode": "binary",
                    "details": { "items": [{ "node": { "selector": "main > img.hero" } }] }
                }
            }
        });
        let s = summarize_lhr(&sample, "lh_test", "mobile", 4200, Path::new("report.html"), "http://127.0.0.1:4318/api/lighthouse/report/lh_test");
        assert_eq!(s["scores"]["performance"], 84);
        assert_eq!(s["scores"]["accessibility"], 92);
        assert_eq!(s["metrics"]["lcp"]["display"], "3.1 s");
        assert_eq!(s["metrics"]["cls"]["display"], "0.01");
        let issues = s["issues"].as_array().unwrap();
        assert!(issues.iter().any(|i| i["id"] == "image-alt" && i["targets"][0] == "main > img.hero"));
        assert!(issues.iter().any(|i| i["id"] == "unused-javascript" && i["savings_ms"] == 450));
    }
}
