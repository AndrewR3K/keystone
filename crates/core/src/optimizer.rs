//! Repo Token-Diet: find what in a repository wastes agent context, then write the guard rails
//! each CLI actually honours.
//!
//! - Claude Code: `permissions.deny` `Read(...)` rules in `.claude/settings.json`.
//!   (A `.claudeignore` file has no effect in Claude Code, so Keystone doesn't write one.)
//! - Gemini CLI: `.geminiignore`.
//! - Codex (and everything else that reads it): an `AGENTS.md` section with token discipline rules.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::util::{est_tokens, which};

const LOCKFILES: &[&str] = &[
    "package-lock.json", "pnpm-lock.yaml", "yarn.lock", "bun.lockb", "bun.lock", "Cargo.lock", "poetry.lock", "uv.lock",
    "Pipfile.lock", "composer.lock", "Gemfile.lock", "go.sum", "npm-shrinkwrap.json",
];
const GENERATED_DIRS: &[&str] = &[
    "node_modules", ".nuxt", ".output", ".next", "dist", "build", "out", ".venv", "venv", "__pycache__", "target", "coverage",
    ".turbo", ".cache", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".tox", "logs", ".parcel-cache", ".svelte-kit",
    "__snapshots__", ".terraform", "htmlcov",
];
const BINARY_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "tiff", "pdf", "zip", "gz", "tgz", "tar", "7z", "rar", "woff", "woff2",
    "ttf", "otf", "eot", "mp4", "mp3", "wav", "mov", "avi", "exe", "dll", "so", "dylib", "bin", "sqlite", "db", "parquet",
    "pyc", "class", "jar", "wasm", "psd", "ai", "xlsx", "docx", "pptx",
];
const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "tiff"];
const DATA_EXT: &[&str] = &["csv", "tsv", "json", "jsonl", "ndjson", "xml", "log", "txt", "sql", "dump", "geojson"];

const BLOCK_START: &str = "<!-- keystone:token-diet:start -->";
const BLOCK_END: &str = "<!-- keystone:token-diet:end -->";
const GUARD_START: &str = "<!-- keystone:guardrails:start -->";
const GUARD_END: &str = "<!-- keystone:guardrails:end -->";
const IGNORE_START: &str = "# >>> keystone token-diet >>>";
const IGNORE_END: &str = "# <<< keystone token-diet <<<";
const SEC_IGNORE_START: &str = "# >>> keystone security-ignore >>>";
const SEC_IGNORE_END: &str = "# <<< keystone security-ignore <<<";

const SENSITIVE_CLAUDE_DENY_RULES: &[&str] = &[
    "Read(.env)",
    "Read(.env.*)",
    "Read(**/.env)",
    "Read(**/.env.*)",
    "Edit(.env)",
    "Edit(.env.*)",
    "Edit(**/.env)",
    "Edit(**/.env.*)",
    "Read(**/*.pem)",
    "Read(**/*.key)",
    "Read(**/*.p12)",
    "Read(**/*.pfx)",
    "Read(**/*.jks)",
    "Read(**/*.keystore)",
    "Read(**/id_rsa*)",
    "Read(**/id_ed25519*)",
    "Read(**/*credentials*.json)",
    "Read(**/*service-account*.json)",
    "Read(**/.npmrc)",
    "Read(**/.pypirc)",
    "Read(**/.netrc)",
];

const SENSITIVE_IGNORE_PATTERNS: &[&str] = &[
    ".env",
    ".env.*",
    "!.env.example",
    "!.env.sample",
    "!.env.template",
    "*.pem",
    "*.key",
    "*.p12",
    "*.pfx",
    "*.jks",
    "*.keystore",
    "id_rsa*",
    "id_ed25519*",
    "*credentials*.json",
    "*service-account*.json",
    ".npmrc",
    ".pypirc",
    ".netrc",
];

fn security_ignore_block() -> String {
    let mut out = format!(
        "{}\n# Sensitive secret & credential files. Managed by Keystone; edit outside this block.\n",
        SEC_IGNORE_START
    );
    for p in SENSITIVE_IGNORE_PATTERNS {
        out.push_str(p);
        out.push('\n');
    }
    out.push_str(SEC_IGNORE_END);
    out.push('\n');
    out
}

fn gitignore_covers_secrets(content: &str) -> bool {
    if content.contains(SEC_IGNORE_START) {
        return true;
    }
    let mut has_env = false;
    let mut has_pem = false;
    let mut has_key = false;
    for raw in content.lines() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with('!') {
            continue;
        }
        let norm = l.trim_start_matches("./").trim_start_matches("**/");
        if matches!(norm, ".env" | ".env*" | ".env.*" | "*.env") {
            has_env = true;
        }
        if matches!(norm, "*.pem" | "*.p12") {
            has_pem = true;
        }
        if matches!(norm, "*.key" | "*.keystore") {
            has_key = true;
        }
    }
    has_env && has_pem && has_key
}

/// Detect sensitive files (`.env`, private keys, credential stores) present on disk OR tracked in git.
/// Only inspects file names — NEVER reads secret file contents.
fn detect_sensitive_files(root: &Path) -> (Vec<String>, Vec<String>) {
    let mut on_disk: Vec<String> = vec![];
    let mut checked = 0usize;
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .git_ignore(false)
        .git_exclude(false)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git" | "node_modules" | "target" | "dist" | "build" | "out" | ".next" | ".nuxt" | ".output" | ".venv" | "venv" | "__pycache__"
            )
        })
        .build();
    for ent in walker.flatten() {
        if checked >= 15_000 || on_disk.len() >= 25 {
            break;
        }
        if !ent.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        checked += 1;
        if crate::security::is_sensitive_path(ent.path()) {
            let rel = ent.path().strip_prefix(root).unwrap_or(ent.path()).to_string_lossy().replace('\\', "/");
            if !on_disk.contains(&rel) {
                on_disk.push(rel);
            }
        }
    }
    on_disk.sort();

    let mut git_tracked: Vec<String> = vec![];
    if root.join(".git").exists() {
        let mut g = crate::util::command(Path::new("git"));
        g.args(["-c", "core.fsmonitor=false", "-C", &root.to_string_lossy(), "ls-files"]);
        if let Ok(out) = g.output() {
            let txt = String::from_utf8_lossy(&out.stdout);
            for line in txt.lines().map(str::trim).filter(|s| !s.is_empty()) {
                if crate::security::is_sensitive_path(Path::new(line)) {
                    let norm = line.replace('\\', "/");
                    if !git_tracked.contains(&norm) {
                        git_tracked.push(norm);
                        if git_tracked.len() >= 25 {
                            break;
                        }
                    }
                }
            }
        }
    }
    git_tracked.sort();
    (on_disk, git_tracked)
}

fn security_checkup(
    root: &Path,
    have_claude_deny: &HashSet<String>,
    gemini_ignore_raw: &str,
    gitignore_raw: &str,
) -> (Value, bool, usize, bool, bool) {
    let (sensitive_on_disk, tracked_sensitive) = detect_sensitive_files(root);
    let claude_missing: Vec<&str> = SENSITIVE_CLAUDE_DENY_RULES
        .iter()
        .copied()
        .filter(|r| !have_claude_deny.contains(*r))
        .collect();
    let sec_ig = security_ignore_block();
    let gemini_secret_ok = gemini_ignore_raw.contains(sec_ig.trim());
    let gitignore_ok = gitignore_covers_secrets(gitignore_raw);
    let shields_done = claude_missing.is_empty() && gemini_secret_ok && gitignore_ok;

    // Deterministic secret & repo-trust checks (zero tokens, no external commands).
    let secret_scan = crate::security::scan_repo(root, "secrets", false);
    let mut findings: Vec<Value> = secret_scan
        .get("findings")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();

    // Ensure every tracked sensitive file (including *.pem, *.key, credentials.json) is surfaced as critical.
    for tf in &tracked_sensitive {
        let already = findings
            .iter()
            .any(|f| f.get("file").and_then(|x| x.as_str()) == Some(tf.as_str()) && f.get("category").and_then(|x| x.as_str()) == Some("secret"));
        if !already {
            findings.push(json!({
                "id": "git-tracked-secret-file",
                "category": "secret",
                "severity": "critical",
                "file": tf,
                "line": 1,
                "title": format!("Sensitive file `{}` is tracked in git", tf),
                "detail": "Secret and key files committed to git leak credentials across every clone and CI log.",
                "remediation": format!("Add `{}` to `.gitignore`, run `git rm --cached {}`, and rotate any exposed credentials.", tf, tf),
            }));
        }
    }

    let trust_findings = crate::security::audit_untrusted_repo(root);
    let trust_count = trust_findings.len();
    for tf in trust_findings {
        if let Ok(v) = serde_json::to_value(tf) {
            findings.push(v);
        }
    }

    let mut crit = 0usize;
    let mut high = 0usize;
    let mut med = 0usize;
    let mut low = 0usize;
    let mut secret_finding_count = 0usize;
    for f in &findings {
        match f.get("severity").and_then(|x| x.as_str()).unwrap_or("low") {
            "critical" => crit += 1,
            "high" => high += 1,
            "medium" => med += 1,
            _ => low += 1,
        }
        if f.get("category").and_then(|x| x.as_str()) == Some("secret") {
            secret_finding_count += 1;
        }
    }

    let agent_check_status = if claude_missing.is_empty() && gemini_secret_ok {
        "pass"
    } else if !sensitive_on_disk.is_empty() {
        "warn"
    } else {
        "warn"
    };
    let agent_check_detail = if claude_missing.is_empty() && gemini_secret_ok {
        "Claude Code (.claude/settings.json) and Gemini CLI (.geminiignore) both block .env, keys, and credential files.".to_string()
    } else {
        let mut gaps = vec![];
        if !claude_missing.is_empty() {
            gaps.push(format!("{} Claude deny rules missing", claude_missing.len()));
        }
        if !gemini_secret_ok {
            gaps.push(".geminiignore missing secret block".into());
        }
        if !sensitive_on_disk.is_empty() {
            format!("{} — {} sensitive {} on disk could be read by agents.", gaps.join("; "), sensitive_on_disk.len(), if sensitive_on_disk.len() == 1 { "file" } else { "files" })
        } else {
            format!("{}. Apply secret shields below.", gaps.join("; "))
        }
    };

    let gitignore_status = if !tracked_sensitive.is_empty() {
        "critical"
    } else if gitignore_ok {
        "pass"
    } else {
        "warn"
    };
    let gitignore_detail = if !tracked_sensitive.is_empty() {
        format!("{} sensitive {} tracked in git ({}). Remove from git index and rotate credentials.", tracked_sensitive.len(), if tracked_sensitive.len() == 1 { "file is" } else { "files are" }, tracked_sensitive.iter().take(3).cloned().collect::<Vec<_>>().join(", "))
    } else if gitignore_ok {
        ".gitignore covers .env files and private key extensions (.pem, .key).".to_string()
    } else {
        ".gitignore does not explicitly exclude .env, *.pem, and *.key files.".to_string()
    };

    let secrets_status = if secret_finding_count > 0 { "critical" } else { "pass" };
    let secrets_detail = if secret_finding_count > 0 {
        format!("{} potential hardcoded secret or tracked env {} detected in repo files.", secret_finding_count, if secret_finding_count == 1 { "issue" } else { "issues" })
    } else {
        "No hardcoded API keys, tokens, or private keys detected in tracked source files.".to_string()
    };

    let trust_status = if trust_count == 0 {
        "pass"
    } else if findings.iter().any(|f| f.get("category").and_then(|x| x.as_str()) != Some("secret") && matches!(f.get("severity").and_then(|x| x.as_str()), Some("critical" | "high"))) {
        "critical"
    } else {
        "warn"
    };
    let trust_detail = if trust_count == 0 {
        "No suspicious repo hooks, unpinned MCP configs, or hidden prompt-injection characters found.".to_string()
    } else {
        format!("{} repo-config or prompt-safety {} flagged for review.", trust_count, if trust_count == 1 { "item" } else { "items" })
    };

    let overall = if crit > 0 || !tracked_sensitive.is_empty() || secrets_status == "critical" || trust_status == "critical" {
        "critical"
    } else if !shields_done || high > 0 || med > 0 || trust_count > 0 {
        "attention"
    } else {
        "clean"
    };

    findings.truncate(40);
    let report = json!({
        "status": overall,
        "shields_done": shields_done,
        "sensitive_files": sensitive_on_disk,
        "tracked_sensitive_files": tracked_sensitive,
        "summary": {
            "critical": crit,
            "high": high,
            "medium": med,
            "low": low,
            "total": crit + high + med + low,
        },
        "checks": [
            { "id": "agent_shields", "label": "Agent CLI secret shields", "status": agent_check_status, "detail": agent_check_detail },
            { "id": "gitignore_hygiene", "label": ".gitignore secret hygiene", "status": gitignore_status, "detail": gitignore_detail },
            { "id": "hardcoded_secrets", "label": "Hardcoded secrets scan", "status": secrets_status, "detail": secrets_detail },
            { "id": "repo_trust", "label": "Repo hooks & prompt safety", "status": trust_status, "detail": trust_detail },
        ],
        "findings": findings,
    });
    (report, shields_done, claude_missing.len(), gemini_secret_ok, gitignore_ok)
}

fn guardrails_export_block() -> String {
    format!(
        "{}\n## Engineering guardrails\n\n\
         - Omit AI authorship credits, `Co-authored-by:` trailers, and session links from commits, PRs, comments, and docs.\n\
         - Never create agent-named branches or worktree paths (`claude/`, `codex/`, `antigravity/`); use task-type names instead.\n\
         - Never run `rm -rf`, `git push --force`/`-f`, or `git reset --hard` without explicit user approval.\n\
         - Before handing off changes, run the [deslop skill](.agents/skills/deslop/SKILL.md) on your diff and run `git diff --check`.\n{}\n",
        GUARD_START, GUARD_END
    )
}

#[derive(Default)]
struct Rule {
    why: &'static str,
    tokens: i64,
    files: i64,
}

fn ext_of(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

fn detect_stacks(root: &Path) -> Vec<&'static str> {
    let has = |p: &str| root.join(p).exists();
    let mut s = vec![];
    let pkg = std::fs::read_to_string(root.join("package.json")).unwrap_or_default();
    if has("nuxt.config.ts") || has("nuxt.config.js") || pkg.contains("\"nuxt\"") {
        s.push("nuxt");
    } else if pkg.contains("\"vue\"") {
        s.push("vue");
    }
    if has("package.json") {
        s.push("node");
    }
    if has("tsconfig.json") {
        s.push("typescript");
    }
    let py = has("pyproject.toml") || has("requirements.txt") || has("setup.py") || has("Pipfile");
    if py {
        s.push("python");
    }
    let reqs = std::fs::read_to_string(root.join("requirements.txt")).unwrap_or_default() + &std::fs::read_to_string(root.join("pyproject.toml")).unwrap_or_default();
    if has("dags") || reqs.to_lowercase().contains("apache-airflow") {
        s.push("airflow");
    }
    if has("Cargo.toml") {
        s.push("rust");
    }
    if has("go.mod") {
        s.push("go");
    }
    if has("Dockerfile") || has("docker-compose.yml") || has("compose.yaml") {
        s.push("docker");
    }
    let nuxt_cfg = std::fs::read_to_string(root.join("nuxt.config.ts")).unwrap_or_default();
    if has("host.json") || has("azure.yaml") || has("azure-pipelines.yml") || pkg.contains("\"@azure/") || nuxt_cfg.contains("azure") {
        s.push("azure");
    }
    let pkg_db = ["\"pg\"", "\"mssql\"", "\"tedious\"", "\"prisma\"", "\"@prisma/client\"", "\"knex\"", "\"drizzle-orm\"", "\"typeorm\"", "\"sequelize\""];
    let py_db = ["sqlalchemy", "psycopg", "pyodbc", "pymssql", "asyncpg", "alembic"];
    let reqs_l = reqs.to_lowercase();
    if has("migrations") || has("prisma") || has("alembic.ini") || pkg_db.iter().any(|d| pkg.contains(d)) || py_db.iter().any(|d| reqs_l.contains(d)) {
        s.push("database");
    }
    s
}

fn instruction_block(stacks: &[&str], never: &[String]) -> String {
    let has = |x: &str| stacks.contains(&x);
    let mut l: Vec<String> = vec![
        "## Token discipline".into(),
        String::new(),
        "- Search first, then read only the lines you need. Use `rg` (or the Grep tool) to locate code, then read that range with an offset and limit. Don't open whole files over ~300 lines.".into(),
    ];
    if !never.is_empty() {
        l.push(format!("- Never read lockfiles, build output, vendored dependencies, images or data dumps. In this repo that means: {}.", never.join(", ")));
    }
    l.push("- Never read, print, or commit `.env`, `.env.*`, private keys (`*.pem`, `*.key`, `id_rsa*`), or credential files; inspect `.env.example` for variable names instead.".into());
    if which("keystone").is_some() {
        l.push("- Keep command output short. Use quiet flags, and run anything noisy as `keystone run -- <command>`: it prints failures and the summary, and saves the full log to a file you can grep.".into());
    } else {
        l.push("- Keep command output short. Use quiet flags and pipe long output through `tail -n 40` or a targeted `rg`.".into());
    }
    if has("python") || has("airflow") {
        l.push("- Python tests: `pytest -q --tb=short -x <path>`. Run one test file while iterating; run the full suite once at the end.".into());
    }
    if has("airflow") {
        l.push("- Airflow: read the single task or DAG definition you are changing, not the whole `dags/` folder. Validate with `python -c \"import dags.<module>\"` before running `airflow dags test`.".into());
    }
    if has("node") || has("typescript") {
        l.push("- Type-check with `tsc --noEmit --pretty false`. Unit tests: `vitest run --reporter=dot` (or `jest --silent`). Builds: add `--silent` / `--logLevel error`.".into());
    }
    if has("nuxt") {
        l.push("- Nuxt: API routes live in `server/api/**`; `composables/**` and `components/**` are auto-imported, so don't search `node_modules` or `.nuxt` for them. In a `.vue` file read only the block you need (`<script setup>`, `<template>` or `<style>`).".into());
    } else if has("vue") {
        l.push("- Vue: in a `.vue` file read only the block you need (`<script setup>`, `<template>` or `<style>`).".into());
    }
    if has("rust") {
        l.push("- Rust: `cargo check -q --message-format short` while iterating; `cargo test -q` for tests.".into());
    }
    if has("docker") {
        l.push("- Docker: `docker build -q` and `docker compose up -d --quiet-pull`; read logs with `--tail 50`.".into());
    }
    if has("azure") {
        l.push("- Azure CLI: always pass `--output tsv --query <jmespath>` (or `--output none`) so full JSON never lands in context.".into());
    }
    if has("database") {
        l.push("- Database schema: query the catalog for the table you need (`information_schema.columns`, `\\d table`, `sp_help`) instead of reading migration history.".into());
    }
    l.push("- When a thread runs long, write a short handoff summary and continue in a fresh thread rather than carrying the whole history.".into());
    format!("{}\n{}\n{}\n", BLOCK_START, l.join("\n"), BLOCK_END)
}

/// Replace (or append) a marker-delimited block in `existing`.
fn upsert_block(existing: &str, start: &str, end: &str, block: &str) -> String {
    if let (Some(a), Some(b)) = (existing.find(start), existing.find(end)) {
        if b > a {
            let tail = &existing[b + end.len()..];
            return format!("{}{}{}", &existing[..a], block.trim_end(), tail);
        }
    }
    if existing.trim().is_empty() {
        block.to_string()
    } else {
        format!("{}\n\n{}", existing.trim_end(), block)
    }
}

fn ignore_block(patterns: &[String]) -> String {
    let mut out = format!("{}\n# Paths that waste agent context. Managed by Keystone; edit outside this block.\n", IGNORE_START);
    for p in patterns {
        out.push_str(p);
        out.push('\n');
    }
    out.push_str(IGNORE_END);
    out.push('\n');
    out
}

struct Plan {
    stacks: Vec<&'static str>,
    files_seen: i64,
    tokens_seen: i64,
    hogs: Vec<Value>,
    rules: Vec<(String, Rule)>,
    instruction_files: Vec<Value>,
}

fn analyse(root: &Path) -> Plan {
    let stacks = detect_stacks(root);
    let mut rules: BTreeMap<String, Rule> = BTreeMap::new();
    let mut hogs: Vec<(i64, Value)> = vec![];
    let mut files_seen = 0i64;
    let mut tokens_seen = 0i64;

    // Vendor / build folders are usually gitignored, which hides them from search but not from a
    // direct read. Guard any that exist on disk.
    for d in GENERATED_DIRS {
        if root.join(d).is_dir() {
            rules.entry(format!("{}/**", d)).or_insert(Rule { why: "generated or vendored folder", tokens: 0, files: 0 });
        }
    }

    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .git_ignore(true)
        .git_exclude(true)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    for ent in walker.flatten() {
        if files_seen > 150_000 {
            break;
        }
        if !ent.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let Ok(md) = ent.metadata() else { continue };
        let size = md.len();
        let rel = ent.path().strip_prefix(root).unwrap_or(ent.path()).to_string_lossy().replace('\\', "/");
        let name = ent.file_name().to_string_lossy().to_string();
        let ext = ext_of(&name);
        files_seen += 1;
        let is_binary = BINARY_EXT.contains(&ext.as_str());
        let toks = if IMAGE_EXT.contains(&ext.as_str()) {
            1500.min(est_tokens(size as usize))
        } else if is_binary {
            0
        } else {
            est_tokens(size as usize)
        };
        tokens_seen += toks;

        let gen_dir = rel.split('/').find(|seg| GENERATED_DIRS.contains(seg));
        let (pattern, why, kind): (Option<String>, &'static str, &'static str) = if let Some(d) = gen_dir {
            (Some(format!("{}/**", d)), "generated or vendored folder", "generated")
        } else if LOCKFILES.contains(&name.as_str()) {
            (Some(name.clone()), "lockfile: huge, machine-written, never useful to read", "lockfile")
        } else if name.ends_with(".min.js") || name.ends_with(".min.css") {
            (Some("*.min.*".into()), "minified bundle", "minified")
        } else if ext == "map" {
            (Some("*.map".into()), "source map", "minified")
        } else if ext == "snap" {
            (Some("*.snap".into()), "test snapshot", "generated")
        } else if is_binary {
            (Some(format!("*.{}", ext)), if IMAGE_EXT.contains(&ext.as_str()) { "image: costs tokens, rarely needed" } else { "binary file" }, "binary")
        } else if DATA_EXT.contains(&ext.as_str()) && size > 200 * 1024 {
            (Some(rel.clone()), if ext == "sql" || ext == "dump" { "large SQL dump" } else { "large data file" }, "data")
        } else if size > 400 * 1024 {
            (None, "very large source file: read it in slices", "large")
        } else {
            (None, "", "")
        };
        if let Some(p) = pattern {
            let r = rules.entry(p).or_insert(Rule { why, tokens: 0, files: 0 });
            r.tokens += toks;
            r.files += 1;
        }
        if !kind.is_empty() && (toks >= 5_000 || kind == "large") {
            hogs.push((toks, json!({ "path": rel, "kind": kind, "bytes": size, "tokens": toks, "why": why })));
        }
    }
    hogs.sort_by_key(|h| std::cmp::Reverse(h.0));
    hogs.truncate(25);

    let mut instruction_files = vec![];
    for f in ["CLAUDE.md", "AGENTS.md", "GEMINI.md", ".github/copilot-instructions.md"] {
        let p = root.join(f);
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        let lines = text.lines().count();
        let toks = est_tokens(text.len());
        let over_200 = lines > 200;
        let heavy = over_200 || toks > 2500;
        let advice = if over_200 {
            "Over 200 lines — paid on every turn and lowers rule adherence. Trim to non-obvious human-written rules and move path-specific rules into .claude/rules/*.md with paths: frontmatter."
        } else if toks > 2500 {
            "Over ~2.5k tokens — paid on every turn. Move multi-step procedures into on-demand skills or path-scoped .claude/rules/*.md."
        } else {
            ""
        };
        instruction_files.push(json!({
            "name": f,
            "exists": p.is_file(),
            "lines": lines,
            "tokens": toks,
            "managed": text.contains(BLOCK_START),
            "over_200_lines": over_200,
            "heavy": heavy,
            "advice": advice,
        }));
    }

    let mut rule_list: Vec<(String, Rule)> = rules.into_iter().collect();
    rule_list.sort_by(|a, b| b.1.tokens.cmp(&a.1.tokens).then(a.0.cmp(&b.0)));
    Plan { stacks, files_seen, tokens_seen, hogs: hogs.into_iter().map(|h| h.1).collect(), rules: rule_list, instruction_files }
}

fn claude_deny_rules(patterns: &[String]) -> Vec<String> {
    patterns.iter().map(|p| format!("Read({})", p)).collect()
}

fn gitignore_patterns(patterns: &[String]) -> Vec<String> {
    patterns.iter().map(|p| p.strip_suffix("/**").map(|d| format!("{}/", d)).unwrap_or_else(|| p.clone())).collect()
}

fn existing_deny(root: &Path) -> (Value, HashSet<String>) {
    let p = root.join(".claude").join("settings.json");
    let v: Value = std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}));
    let set = v["permissions"]["deny"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    (v, set)
}

/// Analyse a repo and describe the changes Keystone would make. Writes nothing.
pub fn scan(project_path: &str) -> Value {
    let root = Path::new(project_path);
    let plan = analyse(root);
    let patterns: Vec<String> = plan.rules.iter().map(|r| r.0.clone()).collect();
    let shielded: i64 = plan.rules.iter().map(|r| r.1.tokens).sum();
    let (_, have) = existing_deny(root);
    let deny = claude_deny_rules(&patterns);
    let missing: Vec<&String> = deny.iter().filter(|d| !have.contains(*d)).collect();
    let never: Vec<String> = gitignore_patterns(&patterns).into_iter().take(14).map(|p| format!("`{}`", p)).collect();
    let block = instruction_block(&plan.stacks, &never);

    let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap_or_default();
    let gemini_ignore_raw = read(".geminiignore");
    let gitignore_raw = read(".gitignore");
    let (security_report, sec_shields_done, claude_sec_missing, gemini_sec_ok, gitignore_sec_ok) =
        security_checkup(root, &have, &gemini_ignore_raw, &gitignore_raw);

    let ig = ignore_block(&gitignore_patterns(&patterns));
    let ignore_current = gemini_ignore_raw.contains(ig.trim());
    let agents_current = read("AGENTS.md").contains(block.trim());
    let claude_md = read("CLAUDE.md");
    let claude_md_ok = claude_md.contains("@AGENTS.md") || claude_md.contains(block.trim());

    let mut actions = vec![];
    let sec_preview = format!(
        ".claude/settings.json (permissions.deny):\n{}\n\n.geminiignore & .gitignore:\n{}",
        SENSITIVE_CLAUDE_DENY_RULES.join("\n"),
        security_ignore_block().trim_end()
    );
    let sec_detail = if sec_shields_done {
        "Claude Code deny rules, .geminiignore, and .gitignore already shield .env files, private keys, and credential stores.".to_string()
    } else {
        let mut parts: Vec<String> = vec![];
        if claude_sec_missing > 0 {
            parts.push(format!("adds {} Claude Read/Edit deny rules", claude_sec_missing));
        }
        if !gemini_sec_ok {
            parts.push("adds managed secret patterns to .geminiignore".into());
        }
        if !gitignore_sec_ok {
            parts.push("adds .env & private key rules to .gitignore".into());
        }
        format!("Shields secrets from agent reads and accidental commits ({}). Keeps .env.example readable and preserves all existing rules.", parts.join(", "))
    };
    actions.push(json!({
        "id": "secret-shields",
        "category": "security",
        "title": "Block agents & git from reading or leaking .env, keys, and secrets",
        "file": ".claude/settings.json, .geminiignore, .gitignore",
        "detail": sec_detail,
        "done": sec_shields_done,
        "preview": sec_preview,
    }));

    if !patterns.is_empty() {
        actions.push(json!({
            "id": "claude-deny",
            "title": "Block Claude Code from reading junk paths",
            "file": ".claude/settings.json",
            "detail": if missing.is_empty() {
                "Every path below already has a Read deny rule in permissions.deny.".to_string()
            } else {
                format!("Adds {} Read deny {} to permissions.deny. Claude Code applies them to Read and, best effort, to Grep and Glob. Existing settings are kept.", missing.len(), if missing.len() == 1 { "rule" } else { "rules" })
            },
            "done": missing.is_empty(),
            "preview": deny.join("\n"),
        }));
        actions.push(json!({
            "id": "ignore-files",
            "title": "Write ignore file for Gemini CLI",
            "file": ".geminiignore",
            "detail": "Adds a managed block of ignore patterns. Anything you wrote outside the block is left alone.",
            "done": ignore_current,
            "preview": ig,
        }));
    }
    actions.push(json!({
        "id": "instructions",
        "title": "Add token discipline rules to the project instructions",
        "file": if claude_md.is_empty() { "AGENTS.md, CLAUDE.md" } else { "AGENTS.md, CLAUDE.md (existing file kept)" },
        "detail": "Codex, Gemini and Copilot read AGENTS.md; Claude Code reads CLAUDE.md. The rules are tailored to the stacks found in this repo and cost about 250 tokens per session.",
        "done": agents_current && claude_md_ok,
        "preview": block,
    }));

    let (settings_val, _) = existing_deny(root);
    let has_env_deny = have.contains("Read(.env)") && have.contains("Read(.env.*)") && have.contains("Bash(rm -rf *)");
    let has_no_attr = settings_val.get("attribution").and_then(|a| a.get("sessionUrl")).and_then(|b| b.as_bool()) == Some(false);
    let has_deslop = root.join(".agents/skills/deslop/SKILL.md").is_file();
    let has_guard_block = read("AGENTS.md").contains(GUARD_START);
    let guard_preview = format!(
        ".claude/settings.json:\n  attribution: commit=\"\", pr=\"\", sessionUrl=false\n  permissions.deny: Read(.env), Read(.env.*), Bash(rm -rf *)\n\n.agents/skills/deslop/SKILL.md + .claude/skills/deslop/SKILL.md (kept if already present)\n\nAGENTS.md:\n{}",
        guardrails_export_block()
    );
    actions.push(json!({
        "id": "guardrails-export",
        "title": "Export Keystone guardrails and deslop skill to this repo",
        "file": ".claude/settings.json, .agents/skills/deslop/SKILL.md, AGENTS.md",
        "detail": "Keystone already enforces your enabled guardrails at runtime. Export them into the repo so teammates running agent CLIs outside Keystone get the same protection. Existing skills are kept.",
        "done": has_env_deny && has_no_attr && has_deslop && has_guard_block,
        "optional": true,
        "preview": guard_preview,
    }));

    json!({
        "path": project_path,
        "stacks": plan.stacks,
        "files_seen": plan.files_seen,
        "tokens_seen": plan.tokens_seen,
        "tokens_shielded": shielded,
        "hogs": plan.hogs,
        "rules": plan.rules.iter().map(|(p, r)| json!({ "pattern": p, "why": r.why, "tokens": r.tokens, "files": r.files })).collect::<Vec<_>>(),
        "instruction_files": plan.instruction_files,
        "security": security_report,
        "actions": actions,
    })
}

/// Apply the chosen actions. Returns the files written.
pub fn apply(project_path: &str, action_ids: &[String]) -> Result<Value, String> {
    let root = Path::new(project_path);
    if !root.is_dir() {
        return Err("Project folder not found".into());
    }
    let plan = analyse(root);
    let patterns: Vec<String> = plan.rules.iter().map(|r| r.0.clone()).collect();
    let mut written: Vec<String> = vec![];
    let es = |e: std::io::Error| e.to_string();

    if action_ids.iter().any(|a| a == "secret-shields") {
        let (mut settings, have) = existing_deny(root);
        if !settings.is_object() {
            settings = json!({});
        }
        let obj = settings.as_object_mut().unwrap();
        let perms = obj.entry("permissions").or_insert_with(|| Value::Object(Map::new()));
        if !perms.is_object() {
            *perms = Value::Object(Map::new());
        }
        let deny = perms.as_object_mut().unwrap().entry("deny").or_insert_with(|| json!([]));
        if !deny.is_array() {
            *deny = json!([]);
        }
        let arr = deny.as_array_mut().unwrap();
        let mut changed_claude = false;
        for rule in SENSITIVE_CLAUDE_DENY_RULES {
            if !have.contains(*rule) {
                arr.push(Value::String((*rule).into()));
                changed_claude = true;
            }
        }
        if changed_claude || !root.join(".claude").join("settings.json").is_file() {
            std::fs::create_dir_all(root.join(".claude")).map_err(es)?;
            std::fs::write(
                root.join(".claude").join("settings.json"),
                serde_json::to_string_pretty(&settings).unwrap_or_default() + "\n",
            )
            .map_err(es)?;
            if !written.iter().any(|w| w == ".claude/settings.json") {
                written.push(".claude/settings.json".into());
            }
        }

        let sec_block = security_ignore_block();
        let existing_gem = std::fs::read_to_string(root.join(".geminiignore")).unwrap_or_default();
        let next_gem = upsert_block(&existing_gem, SEC_IGNORE_START, SEC_IGNORE_END, &sec_block);
        if next_gem != existing_gem {
            std::fs::write(root.join(".geminiignore"), next_gem).map_err(es)?;
            if !written.iter().any(|w| w == ".geminiignore") {
                written.push(".geminiignore".into());
            }
        }

        let existing_gi = std::fs::read_to_string(root.join(".gitignore")).unwrap_or_default();
        if !gitignore_covers_secrets(&existing_gi) || existing_gi.contains(SEC_IGNORE_START) {
            let next_gi = upsert_block(&existing_gi, SEC_IGNORE_START, SEC_IGNORE_END, &sec_block);
            if next_gi != existing_gi {
                std::fs::write(root.join(".gitignore"), next_gi).map_err(es)?;
                if !written.iter().any(|w| w == ".gitignore") {
                    written.push(".gitignore".into());
                }
            }
        }
    }

    if action_ids.iter().any(|a| a == "claude-deny") && !patterns.is_empty() {
        let (mut settings, have) = existing_deny(root);
        if !settings.is_object() {
            settings = json!({});
        }
        let obj = settings.as_object_mut().unwrap();
        let perms = obj.entry("permissions").or_insert_with(|| Value::Object(Map::new()));
        if !perms.is_object() {
            *perms = Value::Object(Map::new());
        }
        let deny = perms.as_object_mut().unwrap().entry("deny").or_insert_with(|| json!([]));
        if !deny.is_array() {
            *deny = json!([]);
        }
        let arr = deny.as_array_mut().unwrap();
        for rule in claude_deny_rules(&patterns) {
            if !have.contains(&rule) {
                arr.push(Value::String(rule));
            }
        }
        std::fs::create_dir_all(root.join(".claude")).map_err(es)?;
        std::fs::write(root.join(".claude").join("settings.json"), serde_json::to_string_pretty(&settings).unwrap_or_default() + "\n").map_err(es)?;
        written.push(".claude/settings.json".into());
    }

    if action_ids.iter().any(|a| a == "ignore-files") && !patterns.is_empty() {
        let block = ignore_block(&gitignore_patterns(&patterns));
        for f in [".geminiignore"] {
            let existing = std::fs::read_to_string(root.join(f)).unwrap_or_default();
            std::fs::write(root.join(f), upsert_block(&existing, IGNORE_START, IGNORE_END, &block)).map_err(es)?;
            written.push(f.into());
        }
    }

    if action_ids.iter().any(|a| a == "instructions") {
        let never: Vec<String> = gitignore_patterns(&patterns).into_iter().take(14).map(|p| format!("`{}`", p)).collect();
        let block = instruction_block(&plan.stacks, &never);
        let agents = std::fs::read_to_string(root.join("AGENTS.md")).unwrap_or_default();
        std::fs::write(root.join("AGENTS.md"), upsert_block(&agents, BLOCK_START, BLOCK_END, &block)).map_err(es)?;
        written.push("AGENTS.md".into());
        let claude_path = root.join("CLAUDE.md");
        let claude = std::fs::read_to_string(&claude_path).unwrap_or_default();
        if claude.trim().is_empty() {
            std::fs::write(&claude_path, "@AGENTS.md\n").map_err(es)?;
            written.push("CLAUDE.md".into());
        } else if !claude.contains("@AGENTS.md") {
            std::fs::write(&claude_path, upsert_block(&claude, BLOCK_START, BLOCK_END, &block)).map_err(es)?;
            written.push("CLAUDE.md".into());
        }
    }

    if action_ids.iter().any(|a| a == "guardrails-export") {
        let (mut settings, have) = existing_deny(root);
        if !settings.is_object() {
            settings = json!({});
        }
        let obj = settings.as_object_mut().unwrap();
        obj.entry("attribution").or_insert_with(|| json!({ "commit": "", "pr": "", "sessionUrl": false }));
        let perms = obj.entry("permissions").or_insert_with(|| Value::Object(Map::new()));
        if !perms.is_object() {
            *perms = Value::Object(Map::new());
        }
        let deny = perms.as_object_mut().unwrap().entry("deny").or_insert_with(|| json!([]));
        if !deny.is_array() {
            *deny = json!([]);
        }
        let arr = deny.as_array_mut().unwrap();
        for rule in ["Read(.env)", "Read(.env.*)", "Bash(rm -rf *)"] {
            if !have.contains(rule) {
                arr.push(Value::String(rule.into()));
            }
        }
        std::fs::create_dir_all(root.join(".claude")).map_err(es)?;
        std::fs::write(root.join(".claude").join("settings.json"), serde_json::to_string_pretty(&settings).unwrap_or_default() + "\n").map_err(es)?;
        if !written.iter().any(|w| w == ".claude/settings.json") {
            written.push(".claude/settings.json".into());
        }

        let deslop_path = root.join(".agents").join("skills").join("deslop").join("SKILL.md");
        if !deslop_path.is_file() {
            std::fs::create_dir_all(deslop_path.parent().unwrap()).map_err(es)?;
            std::fs::write(&deslop_path, crate::guardrails::SKILL_DESLOP).map_err(es)?;
            written.push(".agents/skills/deslop/SKILL.md".into());
        }
        let claude_deslop = root.join(".claude").join("skills").join("deslop").join("SKILL.md");
        if !claude_deslop.is_file() {
            std::fs::create_dir_all(claude_deslop.parent().unwrap()).map_err(es)?;
            std::fs::write(
                &claude_deslop,
                "---\nname: deslop\ndescription: Review the final task diff for unnecessary complexity and clean it up using the repository's shared deslop workflow.\n---\n\nRead and follow the [shared deslop skill](../../../.agents/skills/deslop/SKILL.md) on the current task's changes.\n",
            )
            .map_err(es)?;
            written.push(".claude/skills/deslop/SKILL.md".into());
        }

        let agents = std::fs::read_to_string(root.join("AGENTS.md")).unwrap_or_default();
        std::fs::write(root.join("AGENTS.md"), upsert_block(&agents, GUARD_START, GUARD_END, &guardrails_export_block())).map_err(es)?;
        if !written.iter().any(|w| w == "AGENTS.md") {
            written.push("AGENTS.md".into());
        }
        let claude_path = root.join("CLAUDE.md");
        if !claude_path.is_file() {
            std::fs::write(&claude_path, "@AGENTS.md\n").map_err(es)?;
            if !written.iter().any(|w| w == "CLAUDE.md") {
                written.push("CLAUDE.md".into());
            }
        }
    }
    let mut uniq_written: Vec<String> = vec![];
    for w in written {
        if !uniq_written.contains(&w) {
            uniq_written.push(w);
        }
    }
    Ok(json!({ "written": uniq_written }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_upsert_is_idempotent() {
        let a = upsert_block("# Mine\n", BLOCK_START, BLOCK_END, &format!("{}\nv1\n{}\n", BLOCK_START, BLOCK_END));
        let b = upsert_block(&a, BLOCK_START, BLOCK_END, &format!("{}\nv2\n{}\n", BLOCK_START, BLOCK_END));
        assert!(b.starts_with("# Mine"));
        assert!(b.contains("v2") && !b.contains("v1"));
        assert_eq!(b.matches(BLOCK_START).count(), 1);
    }

    #[test]
    fn scan_and_apply_on_temp_repo() {
        let dir = std::env::temp_dir().join(format!("keystone-opt-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(dir.join("node_modules/x")).unwrap();
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        std::fs::write(dir.join("package.json"), "{\"dependencies\":{\"nuxt\":\"3\"}}").unwrap();
        std::fs::write(dir.join("pnpm-lock.yaml"), "x".repeat(100_000)).unwrap();
        std::fs::write(dir.join("logo.png"), vec![0u8; 9000]).unwrap();
        std::fs::write(dir.join(".claude/settings.json"), "{\"model\":\"sonnet\",\"permissions\":{\"allow\":[\"Bash(ls)\"]}}").unwrap();
        let s = scan(&dir.to_string_lossy());
        assert!(s["stacks"].as_array().unwrap().iter().any(|x| x == "nuxt"));
        assert!(s["tokens_shielded"].as_i64().unwrap() > 20_000);
        let ids: Vec<String> = vec!["secret-shields".into(), "claude-deny".into(), "ignore-files".into(), "instructions".into(), "guardrails-export".into()];
        apply(&dir.to_string_lossy(), &ids).unwrap();
        let settings: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".claude/settings.json")).unwrap()).unwrap();
        assert_eq!(settings["model"], "sonnet");
        assert_eq!(settings["permissions"]["allow"][0], "Bash(ls)");
        assert_eq!(settings["attribution"]["sessionUrl"], false);
        let deny: Vec<&str> = settings["permissions"]["deny"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert!(deny.contains(&"Read(pnpm-lock.yaml)") && deny.contains(&"Read(node_modules/**)") && deny.contains(&"Read(*.png)"));
        assert!(deny.contains(&"Read(.env)") && deny.contains(&"Bash(rm -rf *)"));
        assert!(dir.join(".agents/skills/deslop/SKILL.md").is_file());
        assert!(dir.join(".claude/skills/deslop/SKILL.md").is_file());
        assert!(std::fs::read_to_string(dir.join(".geminiignore")).unwrap().contains("node_modules/"));
        assert_eq!(std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap().trim(), "@AGENTS.md");
        // Second pass changes nothing and reports everything done.
        apply(&dir.to_string_lossy(), &ids).unwrap();
        let s2 = scan(&dir.to_string_lossy());
        assert!(s2["actions"].as_array().unwrap().iter().all(|a| a["done"] == true), "{}", s2["actions"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flags_instruction_file_over_200_lines() {
        let dir = std::env::temp_dir().join(format!("keystone-opt-lines-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        // 220 short lines (< 2500 tokens) — must still be flagged as over_200_lines + heavy with path-scoped advice.
        let body = (1..=220).map(|i| format!("- Rule {}", i)).collect::<Vec<_>>().join("\n");
        std::fs::write(dir.join("CLAUDE.md"), body).unwrap();
        let s = scan(&dir.to_string_lossy());
        let claude = s["instruction_files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["name"] == "CLAUDE.md")
            .unwrap();
        assert_eq!(claude["lines"].as_u64(), Some(220));
        assert_eq!(claude["over_200_lines"].as_bool(), Some(true));
        assert_eq!(claude["heavy"].as_bool(), Some(true));
        assert!(claude["advice"].as_str().unwrap().contains(".claude/rules/*.md"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn security_checkup_detects_env_and_applies_secret_shields() {
        let dir = std::env::temp_dir().join(format!("keystone-opt-sec-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".env"), "DATABASE_URL=postgres://localhost/app\n").unwrap();
        std::fs::write(dir.join(".env.example"), "DATABASE_URL=\n").unwrap();
        std::fs::write(dir.join("server.pem"), "dummy").unwrap();
        std::fs::write(dir.join(".gitignore"), "dist/\n").unwrap();

        let s1 = scan(&dir.to_string_lossy());
        let sec1 = &s1["security"];
        assert_eq!(sec1["shields_done"], false);
        assert_eq!(sec1["status"], "attention");
        let on_disk: Vec<&str> = sec1["sensitive_files"].as_array().unwrap().iter().filter_map(|x| x.as_str()).collect();
        assert!(on_disk.contains(&".env"), "expected .env in {:?}", on_disk);
        assert!(on_disk.contains(&"server.pem"), "expected server.pem in {:?}", on_disk);
        assert!(!on_disk.contains(&".env.example"), ".env.example must stay allowed");

        let sec_act = s1["actions"].as_array().unwrap().iter().find(|a| a["id"] == "secret-shields").unwrap();
        assert_eq!(sec_act["done"], false);
        assert_eq!(sec_act["category"], "security");

        apply(&dir.to_string_lossy(), &["secret-shields".into()]).unwrap();

        let claude_cfg: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".claude/settings.json")).unwrap()).unwrap();
        let deny: Vec<&str> = claude_cfg["permissions"]["deny"].as_array().unwrap().iter().filter_map(|x| x.as_str()).collect();
        assert!(deny.contains(&"Read(.env)") && deny.contains(&"Read(**/.env.*)") && deny.contains(&"Edit(.env)") && deny.contains(&"Read(**/*.pem)"));
        let gem = std::fs::read_to_string(dir.join(".geminiignore")).unwrap();
        assert!(gem.contains(".env.*") && gem.contains("!.env.example") && gem.contains("*.pem"));
        let gi = std::fs::read_to_string(dir.join(".gitignore")).unwrap();
        assert!(gi.contains("dist/") && gi.contains(".env.*") && gi.contains("!.env.example"));

        let s2 = scan(&dir.to_string_lossy());
        assert_eq!(s2["security"]["shields_done"], true);
        assert_eq!(s2["security"]["status"], "clean");
        let sec_act2 = s2["actions"].as_array().unwrap().iter().find(|a| a["id"] == "secret-shields").unwrap();
        assert_eq!(sec_act2["done"], true);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
