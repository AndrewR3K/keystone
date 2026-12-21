//! Persistent memory v2: local SQLite + FTS5 + git-anchored freshness + 4-tier hybrid recall
//! (pinned invariants -> file-anchored notes -> recency/freshness-ranked FTS5) + deduplication +
//! thread stale-context detection + handoff distillation.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

use crate::git;
use crate::store::{normalize_csv_paths, normalize_memory_kind, Memory, MemoryInput, Store, Thread};
use crate::util::{est_tokens, now_ms};

const STOP: &[&str] = &[
    "the", "and", "for", "that", "this", "with", "from", "have", "has", "are", "was", "were", "will", "would", "should",
    "could", "can", "you", "your", "our", "their", "them", "then", "than", "into", "onto", "about", "what", "when", "where",
    "which", "who", "why", "how", "does", "did", "not", "but", "all", "any", "some", "use", "using", "used", "make", "made",
    "need", "want", "please", "also", "just", "like", "get", "set", "add", "fix", "new", "file", "files", "code", "its",
    "it's", "let", "lets", "there", "here", "been", "being", "more", "most", "very", "each", "per", "via", "out", "now",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Freshness {
    /// fresh | aging | stale | missing_files | expired | archived
    pub state: String,
    pub reason: String,
    pub commits_behind: i64,
    pub missing_files: Vec<String>,
    pub modified_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadStaleness {
    /// fresh | warn | stale
    pub level: String,
    pub reasons: Vec<String>,
    pub recommend_handoff: bool,
    pub branch_changed: bool,
    pub current_branch: String,
    pub thread_branch: String,
    pub commits_behind: i64,
    pub drifted_files: Vec<String>,
    pub hours_idle: f64,
    pub ctx_ratio: f64,
}

#[derive(Debug, Clone)]
pub struct RecalledItem {
    pub memory: Memory,
    /// pinned | file | search
    pub via: String,
    pub freshness: Freshness,
}

pub struct Recall {
    pub items: Vec<Memory>,
    pub details: Vec<RecalledItem>,
    pub block: String,
    pub tokens: i64,
}

pub const THREAD_SCOPE_PREFIX: &str = "thread:";

/// Build the isolated memory scope identifier for an unassigned ("No workspace") thread.
pub fn thread_scope(thread_id: &str) -> String {
    format!("{}{}", THREAD_SCOPE_PREFIX, thread_id.trim())
}

/// Extract the underlying thread ID from a `thread:<id>` memory scope.
pub fn thread_id_from_scope(scope: &str) -> Option<&str> {
    scope.trim().strip_prefix(THREAD_SCOPE_PREFIX).filter(|s| !s.is_empty())
}

pub fn is_thread_scope(scope: &str) -> bool {
    thread_id_from_scope(scope).is_some()
}

/// Returns `true` ONLY if a memory is genuinely eligible to live in `scope = "global"`
/// — i.e., a universal cross-project developer preference, machine/OS quirk, or general
/// workflow rule that helps agents on ANY project.
///
/// Rejects file-anchored notes, notes citing repo/source file paths, and single-project,
/// product, game, or hardware architecture/spec notes.
pub fn is_valid_global_memory(title: &str, body: &str, files: &str) -> bool {
    if !parse_files(files).is_empty() {
        return false;
    }
    let clean_title = title.trim();
    let clean_body = body.trim();
    if clean_title.is_empty() || clean_body.is_empty() {
        return false;
    }
    let combined = format!("{}\n{}", clean_title, clean_body);
    if !extract_file_paths(&combined).is_empty() {
        return false;
    }
    let title_l = clean_title.to_ascii_lowercase();
    for bad_title in [
        "architecture",
        "project:",
        "viewer stack",
        "mechanism:",
        "requirements",
        "locked specs",
        "refill ",
        "electronics ",
        "dispenser",
        "vending machine",
        "farming sim",
    ] {
        if title_l.contains(bad_title) {
            return false;
        }
    }
    let lower = combined.to_ascii_lowercase();
    let universal_signals = [
        "always ",
        "never ",
        "prefer ",
        "prefers ",
        "user prefers",
        "user expects",
        "on this machine",
        "on windows",
        "on mac",
        "on macos",
        "on linux",
        "powershell",
        "npm.cmd",
        "cargo_target_dir",
        "coding style",
        "commit style",
        "response style",
        "communication style",
        "across projects",
        "all projects",
        "every project",
        "global preference",
        "my workflow",
        "agreed plan",
        "do not re-plan",
        "concise responses",
    ];
    let has_universal = universal_signals.iter().any(|k| lower.contains(k));

    let project_specific_signals = [
        "project:",
        "project is",
        "referred to as",
        "architecture",
        "stack is",
        "viewer stack",
        "refill",
        "dispenser",
        "vending machine",
        "magazine",
        "servo",
        "esp32",
        "xiao ",
        "pca9685",
        "mcp23017",
        "gc9a01",
        "pinout",
        "first grader",
        "1st grad",
        "3d mockup",
        "3d-printed",
        "bambu",
        "farming sim",
        "stardew",
        "lucky draw",
        "pivoting feeler",
        "roller feed",
        "torque-hinge",
        "quarter-turn latch",
        "endpoint",
        "database schema",
        "migration",
        "route /",
        "api/",
        "src/",
        "crates/",
        "ui/src",
    ];
    let has_project_specific = project_specific_signals.iter().any(|k| lower.contains(k));
    if has_project_specific && !has_universal {
        return false;
    }
    true
}

/// Parse comma/newline-separated repo-relative file paths.
pub fn parse_files(csv: &str) -> Vec<String> {
    csv.split(|c| c == ',' || c == '\n' || c == ';')
        .map(|p| p.trim().trim_matches('`').replace('\\', "/").trim_start_matches("./").to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Merge two comma-separated lists (files or space/comma tags) deduplicated case-insensitively.
pub fn merge_csv(a: &str, b: &str) -> String {
    let mut out = parse_files(a);
    for p in parse_files(b) {
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
            out.push(p);
        }
    }
    out.join(", ")
}

pub fn merge_tags(a: &str, b: &str) -> String {
    let mut out: Vec<String> = vec![];
    for src in [a, b] {
        for tok in src.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
            let t = tok.trim().to_lowercase();
            if !t.is_empty() && !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out.join(" ")
}

/// Turn free text into a safe FTS5 query: distinct meaningful terms OR-ed together.
pub fn fts_query(text: &str) -> String {
    let mut seen = HashSet::new();
    let mut terms: Vec<String> = vec![];
    for raw in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        let t = raw.to_lowercase();
        if t.len() < 3 || t.len() > 40 || STOP.contains(&t.as_str()) || t.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if seen.insert(t.clone()) {
            terms.push(format!("\"{}\"", t));
        }
        if terms.len() >= 16 {
            break;
        }
    }
    terms.join(" OR ")
}

/// Extract normalized significant tokens for deduplication similarity.
pub fn token_set(text: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for raw in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        let t = raw.to_lowercase();
        if t.len() >= 3 && t.len() <= 40 && !STOP.contains(&t.as_str()) {
            set.insert(t);
        }
    }
    set
}

pub fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let uni = a.union(b).count() as f64;
    if uni <= 0.0 { 0.0 } else { inter / uni }
}

/// Extract candidate repo-relative file paths mentioned in a prompt (including `Context \`path:L1-20\`` clips).
pub fn extract_file_paths(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for raw in text.split(|c: char| c.is_whitespace() || matches!(c, '`' | '\'' | '"' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';')) {
        let mut s = raw.trim().replace('\\', "/");
        if s.is_empty() || s.starts_with("http://") || s.starts_with("https://") {
            continue;
        }
        // Strip trailing :line or :start-end or :L1-L20 suffixes.
        if let Some((path_part, rest)) = s.split_once(':') {
            if !path_part.is_empty() && rest.chars().next().map(|c| c.is_ascii_digit() || c == 'L').unwrap_or(false) {
                s = path_part.to_string();
            }
        }
        s = s.trim_start_matches("./").trim_end_matches('.').to_string();
        if s.len() < 3 || s.len() > 180 || s.contains("..") {
            continue;
        }
        let has_ext = s
            .rsplit('/')
            .next()
            .and_then(|f| f.rsplit_once('.'))
            .map(|(stem, ext)| !stem.is_empty() && (1..=10).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or(false);
        if has_ext
            && (s.contains('/')
                || s.ends_with(".rs")
                || s.ends_with(".ts")
                || s.ends_with(".tsx")
                || s.ends_with(".jsx")
                || s.ends_with(".vue")
                || s.ends_with(".js")
                || s.ends_with(".html")
                || s.ends_with(".css")
                || s.ends_with(".py")
                || s.ends_with(".scad")
                || s.ends_with(".stl")
                || s.ends_with(".json")
                || s.ends_with(".toml")
                || s.ends_with(".yaml")
                || s.ends_with(".yml")
                || s.ends_with(".md"))
        {
            if !out.iter().any(|x| x.eq_ignore_ascii_case(&s)) {
                out.push(s);
            }
            if out.len() >= 16 {
                break;
            }
        }
    }
    out
}

/// Evaluate local git/time freshness of a memory note (0 LLM tokens, fast local check).
pub fn evaluate_freshness(mem: &Memory, project_path: Option<&str>) -> Freshness {
    let now = now_ms();
    if mem.status != "active" {
        return Freshness {
            state: "archived".into(),
            reason: if mem.status == "superseded" && mem.superseded_by > 0 {
                format!("Superseded by note #{}", mem.superseded_by)
            } else {
                "Archived".into()
            },
            commits_behind: 0,
            missing_files: vec![],
            modified_files: vec![],
        };
    }
    if mem.expires_at > 0 && now >= mem.expires_at {
        return Freshness {
            state: "expired".into(),
            reason: "Working note TTL expired".into(),
            commits_behind: 0,
            missing_files: vec![],
            modified_files: vec![],
        };
    }

    let files = parse_files(&mem.files);
    if !files.is_empty() {
        if let Some(root_str) = project_path.filter(|p| !p.is_empty()) {
            let root = Path::new(root_str);
            if root.is_dir() {
                let mut missing = vec![];
                let mut existing = vec![];
                for f in &files {
                    if root.join(f).exists() {
                        existing.push(f.clone());
                    } else {
                        missing.push(f.clone());
                    }
                }
                if !missing.is_empty() {
                    return Freshness {
                        state: "missing_files".into(),
                        reason: format!("Anchored file missing: {}", missing.join(", ")),
                        commits_behind: 0,
                        missing_files: missing,
                        modified_files: vec![],
                    };
                }
                if !existing.is_empty() && !mem.git_sha.is_empty() {
                    let (commits, modified) = git::file_drift_since(root_str, &mem.git_sha, &existing);
                    if commits > 0 || !modified.is_empty() {
                        let reason = if commits > 0 {
                            format!(
                                "{} {} changed {} since {}",
                                commits,
                                if commits == 1 { "commit" } else { "commits" },
                                modified.join(", "),
                                &mem.git_sha[..mem.git_sha.len().min(7)]
                            )
                        } else {
                            format!("Uncommitted edits in {}", modified.join(", "))
                        };
                        return Freshness {
                            state: "stale".into(),
                            reason,
                            commits_behind: commits,
                            missing_files: vec![],
                            modified_files: modified,
                        };
                    }
                }
            }
        }
    }

    // Age check for non-invariant notes that haven't been verified or touched in 45+ days.
    let ref_ts = mem.verified_at.max(mem.updated_at);
    let age_days = ((now - ref_ts).max(0) as f64) / 86_400_000.0;
    if mem.kind != "invariant" && age_days >= 45.0 {
        return Freshness {
            state: "aging".into(),
            reason: format!("Not verified in {} days", age_days.round() as i64),
            commits_behind: 0,
            missing_files: vec![],
            modified_files: vec![],
        };
    }

    Freshness {
        state: "fresh".into(),
        reason: if mem.verified_at > 0 && !mem.git_sha.is_empty() {
            format!("Verified at {}", &mem.git_sha[..mem.git_sha.len().min(7)])
        } else {
            "Fresh".into()
        },
        commits_behind: 0,
        missing_files: vec![],
        modified_files: vec![],
    }
}

/// Serialize a `Memory` together with its live `freshness` evaluation for API / UI responses.
pub fn memory_with_freshness_json(mem: &Memory, project_path: Option<&str>) -> Value {
    let mut v = json!(mem);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("freshness".into(), json!(evaluate_freshness(mem, project_path)));
    }
    v
}

/// Evaluate whether an active thread's context has gone stale (branch switch, touched files drifted,
/// context budget exceeded, or long idle gap with new commits).
pub fn evaluate_thread_staleness(store: &Store, thread: &Thread, project_path: Option<&str>) -> ThreadStaleness {
    let mut reasons: Vec<String> = vec![];
    let mut branch_changed = false;
    let mut current_branch = String::new();
    let mut commits_behind = 0i64;
    let mut drifted_files: Vec<String> = vec![];

    let window = if thread.ctx_window > 0 { thread.ctx_window } else { 200_000 };
    let soft_cfg = store.get_setting("budget.ctx").and_then(|s| s.parse::<i64>().ok()).unwrap_or(120_000);
    let soft_turns = store.get_setting("budget.turns").and_then(|s| s.parse::<i64>().ok()).unwrap_or(40);
    let soft = soft_cfg.min((window as f64 * 0.6).round() as i64).max(16_000);
    let ctx_ratio = (thread.ctx_tokens as f64) / (window as f64).max(1.0);
    let hours_idle = if thread.turns > 0 && thread.updated_at > 0 {
        ((now_ms() - thread.updated_at).max(0) as f64) / 3_600_000.0
    } else {
        0.0
    };

    if thread.turns == 0 {
        return ThreadStaleness {
            level: "fresh".into(),
            reasons,
            recommend_handoff: false,
            branch_changed,
            current_branch,
            thread_branch: thread.last_git_branch.clone(),
            commits_behind,
            drifted_files,
            hours_idle: 0.0,
            ctx_ratio: 0.0,
        };
    }

    let mut severity = 0u8; // 0 = fresh, 1 = warn, 2 = stale

    // 1) Context budget / turn bloat
    if thread.ctx_tokens > (soft as f64 * 1.45) as i64 || ctx_ratio >= 0.80 || thread.turns > soft_turns * 2 {
        severity = severity.max(2);
        reasons.push(format!("Context window is heavily loaded ({}k / {}k tokens, {} turns)", thread.ctx_tokens / 1000, window / 1000, thread.turns));
    } else if thread.ctx_tokens > soft || thread.turns > soft_turns {
        severity = severity.max(1);
        reasons.push(format!("Context past compact threshold ({}k tokens, {} turns)", thread.ctx_tokens / 1000, thread.turns));
    }

    // 2) Git branch switch & commit/file drift
    if let Some(root) = project_path.filter(|p| !p.is_empty()) {
        if let Some((_sha, branch)) = git::head_info(root) {
            current_branch = branch.clone();
            if !thread.last_git_branch.is_empty() && branch != thread.last_git_branch {
                branch_changed = true;
                severity = severity.max(2);
                reasons.push(format!("Git branch changed from `{}` to `{}` since last turn", thread.last_git_branch, branch));
            }
        }
        if !thread.last_git_sha.is_empty() {
            let (behind, changed) = git::drift_since(root, &thread.last_git_sha);
            commits_behind = behind;
            let touched = parse_files(&thread.touched_files);
            if !touched.is_empty() && behind > 0 {
                // Only count committed changes for drift (uncommitted edits might be from this thread itself).
                let (_c, committed_touched) = git::file_drift_since(root, &thread.last_git_sha, &touched);
                drifted_files = committed_touched;
            }
            if !drifted_files.is_empty() && behind > 0 {
                severity = severity.max(2);
                let sample: Vec<String> = drifted_files.iter().take(3).cloned().collect();
                let extra = if drifted_files.len() > 3 { format!(" +{} more", drifted_files.len() - 3) } else { String::new() };
                reasons.push(format!("Files from this thread changed in git ({}{})", sample.join(", "), extra));
            } else if behind >= 5 {
                severity = severity.max(2);
                reasons.push(format!("Repository moved ahead by {} commits since last turn", behind));
            } else if behind >= 2 {
                severity = severity.max(1);
                reasons.push(format!("Repository moved ahead by {} commits since last turn", behind));
            }
            let _ = changed;
        }
    }

    // 3) Long idle gap combined with repo movement (or multi-day dormancy)
    if hours_idle >= 48.0 {
        severity = severity.max(1);
        reasons.push(format!("Thread has been idle for {} days", (hours_idle / 24.0).round() as i64));
    } else if hours_idle >= 12.0 && commits_behind > 0 {
        severity = severity.max(1);
        reasons.push(format!("Idle {}h while new commits landed", hours_idle.round() as i64));
    }

    let level = match severity {
        2 => "stale",
        1 => "warn",
        _ => "fresh",
    };

    ThreadStaleness {
        level: level.into(),
        reasons,
        recommend_handoff: severity >= 1,
        branch_changed,
        current_branch,
        thread_branch: thread.last_git_branch.clone(),
        commits_behind,
        drifted_files,
        hours_idle: (hours_idle * 10.0).round() / 10.0,
        ctx_ratio: (ctx_ratio * 1000.0).round() / 1000.0,
    }
}

/// Insert a memory or merge cleanly into an existing active near-duplicate in the same scope.
/// Returns `(memory, was_merged)`.
pub fn upsert_dedup(store: &Store, input: &MemoryInput) -> Result<(Memory, bool), String> {
    let scope = if input.scope.trim().is_empty() { "global" } else { input.scope.trim() };
    let title_clean = input.title.trim();
    let body_clean = input.body.trim();
    if title_clean.is_empty() || body_clean.is_empty() {
        return Err("Memory title and body are required".into());
    }

    let existing = store.list_memories_filtered(Some(scope), false);
    let cand_title_lower = title_clean.to_lowercase();
    let cand_tokens = token_set(&format!("{} {}", title_clean, body_clean));

    let mut best: Option<(Memory, f64)> = None;
    for m in existing.into_iter().filter(|m| m.scope == scope) {
        if m.title.trim().to_lowercase() == cand_title_lower {
            best = Some((m, 1.0));
            break;
        }
        let m_toks = token_set(&format!("{} {}", m.title, m.body));
        let sim = jaccard(&cand_tokens, &m_toks);
        if sim >= 0.78 && best.as_ref().map(|(_, s)| sim > *s).unwrap_or(true) {
            best = Some((m, sim));
        }
    }

    if let Some((hit, _)) = best {
        let merged_body = if body_clean.len() >= hit.body.len() {
            body_clean.to_string()
        } else if hit.body.to_lowercase().contains(&body_clean.to_lowercase()) {
            hit.body.clone()
        } else {
            format!("{}\n{}", hit.body.trim(), body_clean)
        };
        let merged_kind = if input.kind.is_empty() || input.kind == "note" {
            hit.kind.clone()
        } else {
            normalize_memory_kind(&input.kind).to_string()
        };
        let merged_files = merge_csv(&hit.files, &input.files);
        let merged_tags = merge_tags(&hit.tags, &input.tags);
        let merged_pinned = hit.pinned || input.pinned || merged_kind == "invariant";
        let updated = store.update_memory_full(
            hit.id,
            &MemoryInput {
                scope: hit.scope,
                kind: merged_kind,
                title: title_clean.to_string(),
                body: merged_body,
                tags: merged_tags,
                pinned: merged_pinned,
                files: merged_files,
                git_sha: if input.git_sha.is_empty() { hit.git_sha } else { input.git_sha.clone() },
                confidence: Some(1.0),
                expires_at: if input.expires_at > 0 { input.expires_at } else { hit.expires_at },
                source_thread: if input.source_thread.is_empty() { hit.source_thread } else { input.source_thread.clone() },
            },
        )?;
        return Ok((updated, true));
    }

    let created = store.add_memory_full(input)?;
    Ok((created, false))
}

fn kind_weight(kind: &str) -> f64 {
    match kind {
        "invariant" => 1.25,
        "gotcha" => 1.20,
        "decision" => 1.15,
        "working" => 0.95,
        _ => 1.0,
    }
}

fn freshness_weight(state: &str) -> f64 {
    match state {
        "fresh" => 1.0,
        "aging" => 0.85,
        "stale" => 0.45,
        "missing_files" => 0.15,
        _ => 0.0,
    }
}

fn recency_weight(mem: &Memory, now: i64) -> f64 {
    let latest = mem.updated_at.max(mem.verified_at).max(mem.last_used_at);
    let age_days = ((now - latest).max(0) as f64) / 86_400_000.0;
    // Smooth 60-day half-life floored at 0.55 so timeless knowledge never vanishes.
    0.55 + 0.45 * (-age_days / 60.0).exp()
}

fn format_recall_entry(mem: &Memory, freshness: &Freshness) -> String {
    let tag_kind = if mem.kind.is_empty() || mem.kind == "note" {
        if mem.pinned { "[pinned] " } else { "" }.to_string()
    } else if mem.pinned {
        format!("[{}·pinned] ", mem.kind)
    } else {
        format!("[{}] ", mem.kind)
    };
    let files_part = if mem.files.trim().is_empty() {
        String::new()
    } else {
        format!(" (files: {})", mem.files.trim())
    };
    let stale_note = match freshness.state.as_str() {
        "stale" | "missing_files" => format!(
            " [STALE: {} — verify against current code; fix with memory_update #{} or archive with memory_delete #{}]",
            freshness.reason, mem.id, mem.id
        ),
        _ => String::new(),
    };
    format!(
        "- #{id} {kind}{title}{files}: {body}{stale}\n",
        id = mem.id,
        kind = tag_kind,
        title = mem.title.trim(),
        files = files_part,
        body = mem.body.trim().replace('\n', "\n  "),
        stale = stale_note,
    )
}

/// Backward-compatible wrapper (used by existing unit tests & simple callers).
pub fn recall(store: &Store, prompt: &str, scope: Option<&str>, budget_tokens: i64) -> Recall {
    recall_smart(store, prompt, scope, None, &[], budget_tokens)
}

/// Proven 4-tier hybrid memory recall:
/// 0) Expire stale `working` notes past TTL.
/// 1) Always-on Pinned invariants (capped at 45% of budget unless budget is small).
/// 2) File-anchored memories matching files mentioned in the prompt or attached code clips.
/// 3) Hybrid-scored FTS5 recall (BM25 × scope × kind × recency × confidence × git freshness).
pub fn recall_smart(
    store: &Store,
    prompt: &str,
    scope: Option<&str>,
    project_path: Option<&str>,
    extra_files: &[String],
    budget_tokens: i64,
) -> Recall {
    // 0) Deterministic TTL cleanup so expired working notes never pollute recall.
    let _ = store.expire_working_memories();

    if budget_tokens <= 0 {
        return Recall { items: vec![], details: vec![], block: String::new(), tokens: 0 };
    }

    let now = now_ms();
    let mut picked_ids: HashSet<i64> = HashSet::new();
    let mut details: Vec<RecalledItem> = vec![];
    let mut block = String::new();
    let mut used = 0i64;

    let mut try_add = |mem: Memory, via: &str, cap: i64| -> bool {
        if picked_ids.contains(&mem.id) {
            return false;
        }
        let fresh = evaluate_freshness(&mem, project_path);
        if fresh.state == "expired" || fresh.state == "archived" {
            return false;
        }
        let entry = format_recall_entry(&mem, &fresh);
        let cost = est_tokens(entry.len());
        if used + cost > cap {
            return false;
        }
        used += cost;
        picked_ids.insert(mem.id);
        block.push_str(&entry);
        details.push(RecalledItem { memory: mem, via: via.into(), freshness: fresh });
        true
    };

    // Tier 1: Pinned invariants (always recalled within 45% budget reserve so short prompts still get project rules)
    let pin_cap = ((budget_tokens as f64) * 0.45).round().max(180.0).min(budget_tokens as f64) as i64;
    for mem in store.list_pinned_memories(scope) {
        try_add(mem, "pinned", pin_cap);
    }

    // Tier 2: File-anchored memories overlapping files in prompt / code-context clips / attachments
    let mut target_files = extract_file_paths(prompt);
    for f in extra_files {
        let clean = f.trim().replace('\\', "/").trim_start_matches("./").to_string();
        if !clean.is_empty() && !target_files.iter().any(|x| x.eq_ignore_ascii_case(&clean)) {
            target_files.push(clean);
        }
    }
    if !target_files.is_empty() {
        let all_active = store.list_memories_filtered(scope, false);
        let mut file_hits: Vec<(Memory, f64)> = vec![];
        for mem in all_active {
            if mem.files.trim().is_empty() {
                continue;
            }
            let anchored = parse_files(&mem.files);
            let overlap = anchored.iter().any(|af| {
                let af_low = af.to_lowercase();
                target_files.iter().any(|tf| {
                    let tf_low = tf.to_lowercase();
                    af_low == tf_low || af_low.ends_with(&format!("/{}", tf_low)) || tf_low.ends_with(&format!("/{}", af_low))
                })
            });
            if overlap {
                let fresh = evaluate_freshness(&mem, project_path);
                let score = kind_weight(&mem.kind) * recency_weight(&mem, now) * freshness_weight(&fresh.state).max(0.25) * mem.confidence;
                file_hits.push((mem, score));
            }
        }
        file_hits.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        for (mem, _) in file_hits {
            try_add(mem, "file", budget_tokens);
        }
    }

    // Tier 3: Hybrid-ranked FTS5 candidates
    let q = fts_query(prompt);
    let hits = store.search_memories(&q, scope, 24);
    let total_hits = hits.len().max(1) as f64;
    let mut scored: Vec<(Memory, f64)> = hits
        .into_iter()
        .enumerate()
        .map(|(rank, mem)| {
            // Rank-normalized BM25 relevance in [0.45, 1.0]
            let bm25_norm = 1.0 - (rank as f64 / total_hits) * 0.55;
            let scope_mult = if scope.map(|s| !s.is_empty() && mem.scope == s).unwrap_or(false) { 1.35 } else { 1.0 };
            let fresh = evaluate_freshness(&mem, project_path);
            let score = bm25_norm
                * scope_mult
                * kind_weight(&mem.kind)
                * recency_weight(&mem, now)
                * mem.confidence.clamp(0.2, 1.0)
                * freshness_weight(&fresh.state);
            (mem, score)
        })
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    for (mem, score) in scored {
        if score <= 0.05 {
            continue;
        }
        try_add(mem, "search", budget_tokens);
    }

    if !details.is_empty() {
        block = format!(
            "<keystone-memory note=\"Durable notes from earlier work (pinned invariants, file-anchored facts, and relevant history). Verify any [STALE] note against current code before trusting it; use memory_update/memory_delete to keep notes accurate.\">\n{}</keystone-memory>\n\n",
            block
        );
        let ids: Vec<i64> = details.iter().map(|d| d.memory.id).collect();
        store.bump_memory_use(&ids);
    }

    let items: Vec<Memory> = details.iter().map(|d| d.memory.clone()).collect();
    Recall { tokens: est_tokens(block.len()), items, details, block }
}

/// Strip `<keystone-memories-json>[...]</keystone-memories-json>` from a handoff brief and parse
/// candidate durable memories to promote into project memory.
pub fn split_handoff_memories(raw: &str, scope: &str, git_sha: &str, source_thread: &str) -> (String, Vec<MemoryInput>) {
    const OPEN: &str = "<keystone-memories-json>";
    const CLOSE: &str = "</keystone-memories-json>";
    let Some(start) = raw.find(OPEN) else {
        return (raw.trim().to_string(), vec![]);
    };
    let after_open = start + OPEN.len();
    let Some(rel_end) = raw[after_open..].find(CLOSE) else {
        return (raw[..start].trim().to_string(), vec![]);
    };
    let json_raw = raw[after_open..after_open + rel_end].trim();
    let json_clean = json_raw
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();

    let mut clean_brief = String::new();
    clean_brief.push_str(raw[..start].trim_end());
    let tail = raw[after_open + rel_end + CLOSE.len()..].trim();
    if !tail.is_empty() {
        if !clean_brief.is_empty() {
            clean_brief.push_str("\n\n");
        }
        clean_brief.push_str(tail);
    }

    let mut out: Vec<MemoryInput> = vec![];
    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(json_clean) {
        for item in arr.into_iter().take(8) {
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let body = item.get("body").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if title.len() < 3 || body.len() < 10 || looks_like_secret(&body) || looks_like_secret(&title) {
                continue;
            }
            let kind = normalize_memory_kind(item.get("kind").and_then(|v| v.as_str()).unwrap_or("decision")).to_string();
            let tags = item.get("tags").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let files = if let Some(arr_f) = item.get("files").and_then(|v| v.as_array()) {
                normalize_csv_paths(
                    &arr_f
                        .iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                )
            } else {
                normalize_csv_paths(item.get("files").and_then(|v| v.as_str()).unwrap_or(""))
            };
            let pinned = item.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false) || kind == "invariant";
            out.push(MemoryInput {
                scope: scope.to_string(),
                kind,
                title,
                body,
                tags,
                pinned,
                files,
                git_sha: git_sha.to_string(),
                confidence: Some(0.95),
                expires_at: 0,
                source_thread: source_thread.to_string(),
            });
        }
    }

    (clean_brief, out)
}

pub fn looks_like_secret(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("sk-ant-")
        || lower.contains("sk-proj-")
        || lower.contains("ghp_")
        || lower.contains("github_pat_")
        || lower.contains("-----begin private key")
        || lower.contains("-----begin rsa private key")
        || lower.contains("xoxb-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_is_scoped_and_budgeted() {
        let s = Store::open_memory().unwrap();
        s.add_memory("global", "note", "Postgres migrations", "Always run alembic upgrade head inside the api container.", "db").unwrap();
        s.add_memory("p_other", "note", "Other project migrations", "Uses flyway for migrations.", "db").unwrap();
        s.add_memory("p_1", "note", "Nuxt build", "nuxt build needs NITRO_PRESET=azure for the function app.", "nuxt").unwrap();
        let r = recall(&s, "how do I run the database migrations?", Some("p_1"), 500);
        assert_eq!(r.items.len(), 1);
        assert!(r.block.contains("alembic"));
        assert!(!r.block.contains("flyway"));
        let none = recall(&s, "how do I run the database migrations?", Some("p_1"), 3);
        assert!(none.items.is_empty());
    }

    #[test]
    fn pinned_and_file_anchored_recall_work_on_short_prompts() {
        let s = Store::open_memory().unwrap();
        s.add_memory_full(&MemoryInput {
            scope: "p_1".into(),
            kind: "invariant".into(),
            title: "Build command".into(),
            body: "Always use npm.cmd on Windows PowerShell 5.1.".into(),
            pinned: true,
            ..Default::default()
        })
        .unwrap();
        s.add_memory_full(&MemoryInput {
            scope: "p_1".into(),
            kind: "gotcha".into(),
            title: "Code.vue TDZ ordering".into(),
            body: "Define showEditor computed before inNotionMode watcher.".into(),
            files: "ui/src/views/Code.vue".into(),
            ..Default::default()
        })
        .unwrap();
        // Short prompt with no overlapping keywords, only a file clip reference!
        let r = recall_smart(&s, "Context `ui/src/views/Code.vue:12-25` fix this", Some("p_1"), None, &[], 600);
        assert_eq!(r.items.len(), 2);
        assert!(r.details.iter().any(|d| d.via == "pinned" && d.memory.title == "Build command"));
        assert!(r.details.iter().any(|d| d.via == "file" && d.memory.title == "Code.vue TDZ ordering"));
    }

    #[test]
    fn working_memory_expires_and_dedup_merges_cleanly() {
        let s = Store::open_memory().unwrap();
        // Expired working note
        s.add_memory_full(&MemoryInput {
            scope: "p_1".into(),
            kind: "working".into(),
            title: "Temp WIP debug".into(),
            body: "Investigating temp bug.".into(),
            expires_at: now_ms() - 10_000,
            ..Default::default()
        })
        .unwrap();
        let r = recall_smart(&s, "investigating temp debug", Some("p_1"), None, &[], 600);
        assert!(r.items.is_empty(), "expired working notes must auto-archive and never recall");

        // Dedup merge
        let (m1, merged1) = upsert_dedup(
            &s,
            &MemoryInput {
                scope: "p_1".into(),
                kind: "decision".into(),
                title: "SQLite WAL mode".into(),
                body: "Store uses SQLite WAL mode for concurrent reads.".into(),
                files: "crates/core/src/store.rs".into(),
                tags: "db sqlite".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!merged1);
        let (m2, merged2) = upsert_dedup(
            &s,
            &MemoryInput {
                scope: "p_1".into(),
                kind: "decision".into(),
                title: "SQLite WAL mode".into(),
                body: "Store uses SQLite WAL mode with 10s busy timeout for concurrent reads.".into(),
                files: "crates/core/src/memory.rs".into(),
                tags: "concurrency".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(merged2);
        assert_eq!(m1.id, m2.id);
        assert!(m2.files.contains("store.rs") && m2.files.contains("memory.rs"));
        assert!(m2.tags.contains("concurrency"));
    }

    #[test]
    fn split_handoff_memories_strips_json_and_blocks_secrets() {
        let raw = "## Goal\nShip memory v2.\n\n<keystone-memories-json>\n[\n  {\"kind\":\"gotcha\",\"title\":\"No raw secrets\",\"body\":\"Never paste sk-ant-123456 into notes\",\"files\":[\"a.rs\"]},\n  {\"kind\":\"decision\",\"title\":\"Use FTS5 porter\",\"body\":\"Memories index title, body and tags via SQLite FTS5 porter unicode61.\",\"files\":[\"crates/core/src/store.rs\"],\"tags\":\"memory fts5\"}\n]\n</keystone-memories-json>";
        let (brief, mems) = split_handoff_memories(raw, "p_1", "abc1234", "t_1");
        assert_eq!(brief, "## Goal\nShip memory v2.");
        assert_eq!(mems.len(), 1);
        assert_eq!(mems[0].title, "Use FTS5 porter");
        assert_eq!(mems[0].files, "crates/core/src/store.rs");
    }

    #[test]
    fn fts_query_is_injection_safe() {
        let q = fts_query("NEAR(\"x\" AND) * migrations -- drop");
        assert!(q.contains("\"migrations\""));
        assert!(!q.contains('*'));
    }

    #[test]
    fn global_scope_validation_and_rescope_hygiene_isolate_thread_and_project_notes() {
        assert!(!is_valid_global_memory(
            "Lucky Draw child-focused engineering requirements",
            "Four independently driven card magazines for first graders.",
            "model.js, viewer.js, mechanism.js"
        ));
        assert!(!is_valid_global_memory(
            "Card dispenser project: locked specs and priorities",
            "Four card magazines, Bambu P1S build plate, roller feed.",
            ""
        ));
        assert!(!is_valid_global_memory(
            "Lucky Draw electronics architecture",
            "Use XIAO ESP32-C6, four SG90 servos, PCA9685, MCP23017.",
            ""
        ));
        assert!(is_valid_global_memory(
            "Use npm.cmd on Windows PowerShell 5.1",
            "Always run npm.cmd instead of npm on Windows PowerShell 5.1 to avoid execution policy errors.",
            ""
        ));
        assert!(is_valid_global_memory(
            "Follow agreed plan without re-planning",
            "User expects the agreed plan to be followed directly rather than re-planning.",
            ""
        ));

        let s = Store::open_memory().unwrap();
        let mut t_lucky = s
            .create_thread("", "codex", "auto", "edit", "", "", "I want to make card dispenser game for 1st graders")
            .unwrap();
        t_lucky.turns = 6;
        s.save_thread(&t_lucky).unwrap();
        s.insert_event(
            &t_lucky.id,
            &crate::store::Event {
                seq: 1,
                ts: 1,
                kind: "user".into(),
                data: json!({ "text": "Build Lucky Draw card dispenser with roller feed and model.js viewer." }),
            },
        );

        // Polluted global notes (with and without source_thread, with and without files)
        let n_src = s
            .add_memory_full(&MemoryInput {
                scope: "global".into(),
                kind: "decision".into(),
                title: "Lucky Draw electronics architecture".into(),
                body: "Use XIAO ESP32-C6 and four SG90 servos.".into(),
                files: "model.js".into(),
                source_thread: t_lucky.id.clone(),
                ..Default::default()
            })
            .unwrap();
        let n_unlinked = s
            .add_memory_full(&MemoryInput {
                scope: "global".into(),
                kind: "decision".into(),
                title: "Card dispenser project: locked specs and priorities".into(),
                body: "Four card magazines with roller feed for first graders.".into(),
                ..Default::default()
            })
            .unwrap();
        // Genuine cross-project global preference
        let n_true_global = s
            .add_memory_full(&MemoryInput {
                scope: "global".into(),
                kind: "invariant".into(),
                title: "Use npm.cmd on Windows PowerShell 5.1".into(),
                body: "Always use npm.cmd on Windows PowerShell 5.1 across projects.".into(),
                pinned: true,
                ..Default::default()
            })
            .unwrap();

        let (moved, _actions) = s.audit_and_rescope_global_memories();
        assert_eq!(moved, 2);

        let expected_ts = thread_scope(&t_lucky.id);
        assert_eq!(s.get_memory(n_src.id).unwrap().scope, expected_ts);
        assert_eq!(s.get_memory(n_unlinked.id).unwrap().scope, expected_ts);
        assert_eq!(s.get_memory(n_true_global.id).unwrap().scope, "global");

        // Recall inside an unrelated project MUST NOT see Lucky Draw notes, only true global!
        let r_other = recall_smart(&s, "card dispenser electronics servo model.js", Some("p_unrelated"), None, &[], 800);
        assert!(r_other.items.iter().all(|m| m.id == n_true_global.id), "got {:?}", r_other.items);

        // Recall inside the Lucky Draw thread sees BOTH Lucky Draw notes and true global!
        let r_lucky = recall_smart(&s, "card dispenser electronics model.js", Some(&expected_ts), None, &[], 800);
        assert!(r_lucky.items.iter().any(|m| m.id == n_src.id));
        assert!(r_lucky.items.iter().any(|m| m.id == n_true_global.id));

        // Assigning the thread to a project migrates its thread-scoped notes seamlessly!
        let mig = s.migrate_thread_memories_to_project(&t_lucky.id, "p_lucky");
        assert_eq!(mig, 2);
        assert_eq!(s.get_memory(n_src.id).unwrap().scope, "p_lucky");
        assert_eq!(s.get_memory(n_unlinked.id).unwrap().scope, "p_lucky");
    }
}
