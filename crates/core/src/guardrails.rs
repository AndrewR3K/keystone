//! Guardrails, default skills, and native cross-CLI enforcement.
//!
//! All built-in guardrails and default skills are enabled out of the box and can be toggled
//! globally or overridden per project in Settings:
//! - Hard blocks run deterministically with zero prompt tokens (Claude `--settings` + native
//!   `keystone hook` commands, Gemini `--policy` TOML, Copilot `--deny-tool` flags).
//! - Soft rules (attribution, branch naming, handoff reminders) and progressive-disclosure skill
//!   pointers are injected once per thread so prompt caches stay stable.
//! - Project-local skills in `.agents/skills/<id>/SKILL.md` or `.claude/skills/<id>/SKILL.md`
//!   always override Keystone's built-in templates.

use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use crate::store::{Project, Store};
use crate::util::{est_tokens, find_tool, run_capture};

// ---------------------------------------------------------------------------------------------
// Built-in catalog
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct CatalogItem {
    pub id: &'static str,
    pub key: &'static str,
    /// "guardrail" | "skill"
    pub kind: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// "hard" | "hook" | "soft" | "skill"
    pub enforcement: &'static str,
    /// Estimated prompt tokens added per thread when enabled (0 for deterministic hooks/deny).
    pub tokens: i64,
    pub default_on: bool,
    /// Skill directory name under `.agents/skills/<name>/SKILL.md` (empty for guardrails).
    pub skill_slug: &'static str,
}

pub const CATALOG: &[CatalogItem] = &[
    CatalogItem {
        id: "block_secrets",
        key: "guard.block_secrets",
        kind: "guardrail",
        title: "Block .env secret reads",
        description: "Denies reading .env and .env.* files (allows .env.example/.sample templates). Hard-enforced in Claude, Gemini and Copilot; rule-enforced in Codex.",
        enforcement: "hard",
        tokens: 0,
        default_on: true,
        skill_slug: "",
    },
    CatalogItem {
        id: "block_destructive",
        key: "guard.block_destructive",
        kind: "guardrail",
        title: "Block destructive shell & git commands",
        description: "Blocks rm -rf, git push --force/-f, and git reset --hard unless run explicitly by you. Also guards raw prisma migrate/db commands when scripts/with-db-target.* exists.",
        enforcement: "hard",
        tokens: 0,
        default_on: true,
        skill_slug: "",
    },
    CatalogItem {
        id: "no_attribution",
        key: "guard.no_attribution",
        kind: "guardrail",
        title: "Strip AI attribution",
        description: "Omits Co-authored-by trailers, AI authorship credits, and session URLs from commits, PRs, comments, and docs.",
        enforcement: "soft",
        tokens: 30,
        default_on: true,
        skill_slug: "",
    },
    CatalogItem {
        id: "no_agent_branches",
        key: "guard.no_agent_branches",
        kind: "guardrail",
        title: "No agent-named branches or worktrees",
        description: "Prevents creating claude/, codex/, or antigravity/ branches or worktree folders; uses task-type names instead.",
        enforcement: "soft",
        tokens: 25,
        default_on: true,
        skill_slug: "",
    },
    CatalogItem {
        id: "auto_format",
        key: "guard.auto_format",
        kind: "guardrail",
        title: "Auto-format edited files",
        description: "Runs local repo formatters after edits (ESLint --fix, Biome, Prettier, Prisma format/validate, rustfmt, ruff) only when installed in the project.",
        enforcement: "hook",
        tokens: 0,
        default_on: true,
        skill_slug: "",
    },
    CatalogItem {
        id: "deslop_handoff",
        key: "guard.deslop_handoff",
        kind: "guardrail",
        title: "Remind deslop & diff check before handoff",
        description: "Reminds agents to review their diff with deslop and run git diff --check before finishing a coding task.",
        enforcement: "soft",
        tokens: 25,
        default_on: true,
        skill_slug: "",
    },
    CatalogItem {
        id: "in_app_browser",
        key: "guard.in_app_browser",
        kind: "guardrail",
        title: "Use Keystone's in-app browser for agents",
        description: "Disables Claude's external Chrome extension (--no-chrome), exposes Keystone's side-by-side browser MCP & CLI tools, and blocks shell commands from launching external browsers.",
        enforcement: "hard",
        tokens: 30,
        default_on: true,
        skill_slug: "",
    },
    CatalogItem {
        id: "computer_use",
        key: "guard.computer_use",
        kind: "guardrail",
        title: "Full desktop Computer Use for agents",
        description: "Exposes Keystone's DPI-aware native desktop vision, Windows UI Automation Set-of-Marks inspection, mouse/keyboard/window control, clipboard, and app launching to every agent seat (with live Emergency Stop).",
        enforcement: "hard",
        tokens: 35,
        default_on: true,
        skill_slug: "",
    },
    CatalogItem {
        id: "deslop",
        key: "skill.deslop",
        kind: "skill",
        title: "deslop",
        description: "Remove AI-generated code slop, narration comments, abnormal defensive guards, type-cast escapes, and single-use abstractions.",
        enforcement: "skill",
        tokens: 25,
        default_on: true,
        skill_slug: "deslop",
    },
    CatalogItem {
        id: "diff_reviewer",
        key: "skill.diff_reviewer",
        kind: "skill",
        title: "diff-reviewer",
        description: "Read-only diff reviewer that applies the deslop checklist, checks attribution and git diff --check, and reports concrete findings.",
        enforcement: "skill",
        tokens: 25,
        default_on: true,
        skill_slug: "diff-reviewer",
    },
    CatalogItem {
        id: "dev_testing_guide",
        key: "skill.dev_testing_guide",
        kind: "skill",
        title: "dev-testing-guide",
        description: "Write a plain-language QA testing guide from the current git branch and PRs. Automatically yields to a repo's own .agents/skills/dev-testing-guide.",
        enforcement: "skill",
        tokens: 25,
        default_on: true,
        skill_slug: "dev-testing-guide",
    },
    CatalogItem {
        id: "release_changelog",
        key: "skill.release_changelog",
        kind: "skill",
        title: "release-changelog",
        description: "Turn unreleased git changes into a concise, plain-language release changelog for non-technical readers. Automatically yields to a repo's own skill.",
        enforcement: "skill",
        tokens: 25,
        default_on: true,
        skill_slug: "release-changelog",
    },
];

pub fn catalog_item(id_or_key: &str) -> Option<&'static CatalogItem> {
    CATALOG.iter().find(|c| c.id == id_or_key || c.key == id_or_key || (!c.skill_slug.is_empty() && c.skill_slug == id_or_key))
}

pub fn is_valid_key(key: &str) -> bool {
    CATALOG.iter().any(|c| c.key == key)
}

pub fn project_override_key(project_id: &str, key: &str) -> String {
    format!("project.{}.{}", project_id, key)
}

// ---------------------------------------------------------------------------------------------
// Built-in default skill & agent templates
// ---------------------------------------------------------------------------------------------

pub const SKILL_DESLOP: &str = r#"---
name: deslop
description: 'Remove AI-generated code slop and polish code changes for human developer readability. Use when cleaning AI-authored or AI-assisted code, reviewing a local diff, removing unnecessary comments, over-defensive checks, broad try/catch blocks, awkward abstractions, any/type casts, inline imports, inconsistent style, or code that feels unlike the surrounding codebase.'
---

# Remove Code Slop

Polish code changes until they read like intentional work by a maintainer who knows the codebase. Prefer smaller, clearer, more local edits over cleverness, ceremony, or generic assistant-shaped scaffolding.

## Workflow

1. Establish the review scope. Prefer files or diffs named by the user. If none are given, inspect local changes with `git status --short`, `git diff --stat`, and the relevant local diff. If a base branch is obvious, compare against it; otherwise use the working tree diff.
2. **Study local patterns.** Read surrounding code—especially similar functions, error handling, naming conventions, test structure, comment style, type practices, and abstraction choices. Identify what human maintainers actually do in this codebase, not what generic patterns suggest.
3. Apply local patterns while removing slop. Match the file's existing imports, error handling, naming, abstractions, and conventions.
4. Remove slop while preserving the intended behavior.
5. Run the smallest useful formatter, typecheck, test, or lint command available for the touched area, plus `git diff --check`.
6. Report only the meaningful cleanup in 1-3 sentences, plus any verification that ran or could not run.

## Remove

- Obvious narration comments, section comments, implementation play-by-play, and comments that restate code.
- Defensive guards that are abnormal for the call path, especially when inputs are already validated or trusted nearby.
- Broad `try`/`catch` blocks, swallowed errors, generic fallbacks, and placeholder recovery logic that hides real failures.
- `any`, `unknown`, non-null assertions, type casts, `# type: ignore`, or equivalent escapes used to silence the type system instead of modeling the value correctly.
- Inline imports or imports placed away from the file's normal import section without a strong reason.
- New abstractions, helpers, constants, wrappers, or config options that are only used once and make the change harder to scan.
- Mechanical over-parameterization, excessive optionality, "future-proof" branches, or generic names that obscure the actual domain.
- Formatting, naming, logging, or test patterns that do not match the surrounding file.

## Keep

- Comments that explain non-obvious constraints, tradeoffs, external behavior, or surprising decisions.
- Validation and error handling that match the local codebase's trust boundaries.
- Explicitness that improves readability for the next maintainer.
- Tests that cover changed behavior without overspecifying implementation details.

## Editing Principles

- Prefer deleting code to rearranging it when deletion preserves behavior.
- Prefer existing local helpers and patterns over introducing new utilities.
- Prefer precise types and narrow control flow over casts and broad guards.
- Avoid unrelated refactors, renames, dependency changes, or formatting churn.
- Treat generated-looking code as suspicious, but verify each change against the surrounding context before removing it.
"#;

pub const AGENT_DIFF_REVIEWER: &str = r#"---
name: diff-reviewer
description: Read-only reviewer that runs the deslop checklist and repository handoff checks on the current diff without modifying files.
tools: [Read, Grep, Glob, Bash]
---

Review the current working tree or branch diff without modifying any files:

1. Inspect `git status --short`, `git diff --stat`, and `git diff` (or the diff against the base branch when reviewing committed work).
2. Check real correctness and regression risks first: broken edge cases, swallowed errors, missing validation at trust boundaries, race conditions, or unintended edits.
3. Apply the `deslop` checklist: flag narration comments, abnormal defensive guards, broad `try`/`catch`, `any`/type casts, single-use abstractions, and style mismatches with surrounding code.
4. Check repository hygiene: `git diff --check`, no stray debug prints, no committed secrets, and no AI attribution footers or `Co-authored-by:` trailers.
5. Report only concrete findings with file paths and line numbers, ordered by severity—or confirm the diff is clean.
"#;

pub const SKILL_DEV_TESTING_GUIDE: &str = r#"---
name: dev-testing-guide
description: 'Write a plain-language Development Testing Guide for QA testers from the current git branch and any extra PRs, with a dev-only PR outline, overview, test steps, affected areas, and a feedback table. Use when asked for a testing guide, QA guide, or "what should testers check".'
---

# Development Testing Guide

Turn a branch's changes into a guide testers can follow on a staging/dev environment without knowing the code. Only Section 1 is for developers; everything after it describes what a user sees and does.

## 1. Gather inputs (read-only git)

Never commit, push, tag, fetch, or change branches.

1. **Current branch:** `git branch --show-current`.
2. **Base branch** (first match wins):
   - The open PR's base branch via `gh pr list --head <branch> --state open --json number,title,url,baseRefName` (if `gh` is available).
   - `origin/development` or `origin/main` or `git symbolic-ref refs/remotes/origin/HEAD`.
3. **Extra PRs** named by the user: inspect via `gh pr view <n>` and `gh pr diff <n>` (or git merge-commit fallback if `gh` is unavailable).
4. **Branch changes:**
   - `git log --no-merges --format='%h %ad %an | %s' --date=short <base>..HEAD`
   - `git diff --stat <base>...HEAD`, then read diffs for user-visible files.

## 2. Read the diff, not just PR text

PR descriptions state intent; the diff shows what actually shipped. When they disagree, trust the diff.

- Trace changed UI routes, screens, menus, buttons, and helper text to the exact labels users see.
- Identify changed roles, permissions, feature flags, migrations, or prerequisite test data.
- Keep internal-only changes (refactors, tests, linting, CI, dev tooling) out of tester sections; list them only in Section 1.

## 3. Structure

Write sections in this fixed order:

1. **Pull Requests (Dev Team Only):** Group PRs (or the branch if no PR exists) under the same feature names used in Section 5, with PR number, title, status, and one-line technical summary.
2. **Overview:** 2-4 plain sentences on what changed, plus 1-2 `[SCREENSHOT: exactly what to capture]` placeholders where helpful.
3. **Outside the Scope** *(optional)*: Include only if a pattern was applied to some pages/features and intentionally deferred elsewhere.
4. **How to Test:** Environment URL/setup, login role or permissions needed, prerequisite data, and known limitations shown in the diff.
5. **What to Look Out For:**
   - Affected pages/areas table (area, page/feature, required role or data).
   - 3-5 concrete scenarios per feature in the form: *"Open X, do Y, expect Z."*
   - Regression checks for existing behavior in the touched areas.
6. **Feedback:** An empty markdown table (`| Tester | Area | What happened | Expected | Notes |`).

## 4. Tone & Verification

- Sections 2-6 must use plain user-facing language: no file paths, component names, endpoint paths, branch names, or words like "refactor", "migration", or "prop".
- Never invent URLs, roles, or behavior that the diff does not show. Mark unknowns with `[CONFIRM LINK]` or list them as open questions at the end.
- Save to `docs/testing-guides/<kebab-feature-slug>.md` when the user wants a file written (do not commit), and summarize open questions and placeholders in your reply.
"#;

pub const SKILL_RELEASE_CHANGELOG: &str = r#"---
name: release-changelog
description: 'Write a concise, plain-language release changelog for non-technical teammates from unreleased git changes. Use on release days or when asked for release notes, a changelog, or "what is changing".'
---

# Release Changelog

Turn unreleased code changes into a short, friendly update that non-technical teammates can read in under a minute. Readers care about what they can now do or will notice, not how the code works.

## 1. Find the changes (read-only git)

Never commit, push, tag, fetch, or change branches.

1. Find the last release point: `git tag --sort=-creatordate | head -5` and `git log -1 origin/main` (or the repo's default release branch).
2. List unreleased commits: `git log --no-merges --format='%h %ad %an | %s' --date=short <base>..HEAD` (scope to a person, branch, or feature area if the user asked).
3. Inspect the final state of changed code (`git show --stat <sha>`, UI headings, labels, menus, permissions, migrations) so you describe how each feature looks **now**, not intermediate commit renames.

## 2. Decide what to include

- **Include:** new screens or workflows, new user capabilities, renamed or moved UI, access/permission changes, automatic data conversions, and user-noticeable bug fixes or speedups.
- **Leave out:** refactors, tests, linting, CI/Docker/dev tooling, and internal cleanup (summarize what was left out briefly after the changelog so the author can add anything back).
- **Hidden or admin-only features:** put them under an optional single **Coming soon** line, or leave them out.

## 3. Format (ready to paste into Slack / Teams / email)

```markdown
🚀 **Release update**
Here's what's going out in this release:

<emoji> **<Feature area users recognize>**
- **<Short benefit headline>:** <One short sentence (~15-20 words) on what changed and why it helps.>

🔜 **Coming soon:** <optional one-liner for hidden/admin-only work>
```

## 4. Style rules

- 2-6 bullets per feature area. Cut anything a non-technical reader wouldn't miss.
- Use visible UI names (tabs, menu paths, button labels, roles).
- No file paths, table names, API routes, branch names, commit hashes, or engineering jargon ("schema", "migration", "endpoint", "refactor").
- State who is affected when relevant ("Administrators can...", "Editors can...").
- After the ready-to-copy post, briefly note (a) what technical items were left out and (b) any open questions where the code didn't settle the wording.
"#;

pub fn builtin_skill_body(id_or_slug: &str) -> Option<&'static str> {
    match id_or_slug {
        "deslop" => Some(SKILL_DESLOP),
        "diff_reviewer" | "diff-reviewer" => Some(AGENT_DIFF_REVIEWER),
        "dev_testing_guide" | "dev-testing-guide" => Some(SKILL_DEV_TESTING_GUIDE),
        "release_changelog" | "release-changelog" => Some(SKILL_RELEASE_CHANGELOG),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Policy resolution
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct EffectivePolicy {
    pub block_secrets: bool,
    pub block_destructive: bool,
    pub no_attribution: bool,
    pub no_agent_branches: bool,
    pub auto_format: bool,
    pub deslop_handoff: bool,
    pub in_app_browser: bool,
    pub computer_use: bool,
    pub skill_deslop: bool,
    pub skill_diff_reviewer: bool,
    pub skill_dev_testing_guide: bool,
    pub skill_release_changelog: bool,
}

fn parse_bool(s: Option<String>) -> Option<bool> {
    match s.as_deref() {
        Some("true") | Some("1") => Some(true),
        Some("false") | Some("0") => Some(false),
        _ => None,
    }
}

pub fn resolve_key(store: &Store, project_id: Option<&str>, key: &str, default_on: bool) -> (bool, Option<bool>, bool) {
    let global = parse_bool(store.get_setting(key)).unwrap_or(default_on);
    let proj = project_id.and_then(|pid| {
        if pid.is_empty() {
            None
        } else {
            parse_bool(store.get_setting(&project_override_key(pid, key)))
        }
    });
    let effective = proj.unwrap_or(global);
    (global, proj, effective)
}

impl EffectivePolicy {
    pub fn resolve(store: &Store, project_id: Option<&str>) -> Self {
        let on = |key: &str| {
            let def = catalog_item(key).map(|c| c.default_on).unwrap_or(true);
            resolve_key(store, project_id, key, def).2
        };
        Self {
            block_secrets: on("guard.block_secrets"),
            block_destructive: on("guard.block_destructive"),
            no_attribution: on("guard.no_attribution"),
            no_agent_branches: on("guard.no_agent_branches"),
            auto_format: on("guard.auto_format"),
            deslop_handoff: on("guard.deslop_handoff"),
            in_app_browser: on("guard.in_app_browser"),
            computer_use: on("guard.computer_use"),
            skill_deslop: on("skill.deslop"),
            skill_diff_reviewer: on("skill.diff_reviewer"),
            skill_dev_testing_guide: on("skill.dev_testing_guide"),
            skill_release_changelog: on("skill.release_changelog"),
        }
    }

    pub fn skill_enabled(&self, slug: &str) -> bool {
        match slug {
            "deslop" => self.skill_deslop,
            "diff-reviewer" | "diff_reviewer" => self.skill_diff_reviewer,
            "dev-testing-guide" | "dev_testing_guide" => self.skill_dev_testing_guide,
            "release-changelog" | "release_changelog" => self.skill_release_changelog,
            _ => false,
        }
    }
}

/// If the target repo already defines its own version of a skill or agent, return its repo-relative path.
pub fn repo_skill_override(project_path: &Path, slug: &str) -> Option<String> {
    let candidates: Vec<String> = if slug == "diff-reviewer" {
        vec![
            ".claude/agents/diff-reviewer.md".into(),
            ".agents/skills/diff-reviewer/SKILL.md".into(),
            ".claude/skills/diff-reviewer/SKILL.md".into(),
        ]
    } else {
        vec![
            format!(".agents/skills/{}/SKILL.md", slug),
            format!(".claude/skills/{}/SKILL.md", slug),
        ]
    };
    for rel in candidates {
        if project_path.join(&rel).is_file() {
            return Some(rel);
        }
    }
    None
}

/// Return the active markdown content for a skill (repo override if present, else Keystone default).
pub fn active_skill_content(project_path: Option<&Path>, id_or_slug: &str) -> Option<(String, Option<String>)> {
    let item = catalog_item(id_or_slug)?;
    if item.skill_slug.is_empty() {
        return None;
    }
    if let Some(root) = project_path {
        if let Some(rel) = repo_skill_override(root, item.skill_slug) {
            if let Ok(text) = std::fs::read_to_string(root.join(&rel)) {
                return Some((text, Some(rel)));
            }
        }
    }
    builtin_skill_body(item.skill_slug).map(|s| (s.to_string(), None))
}

/// Build a ready-to-send prompt for a Workspace quick action.
pub fn skill_quick_prompt(project_path: Option<&Path>, id_or_slug: &str) -> Option<String> {
    let item = catalog_item(id_or_slug)?;
    let repo_rel = project_path.and_then(|root| repo_skill_override(root, item.skill_slug));
    let source = repo_rel
        .as_deref()
        .map(|r| format!("Follow `{}` in this repository.", r))
        .unwrap_or_else(|| format!("Follow the `{}` skill workflow.", item.skill_slug));
    let prompt = match item.skill_slug {
        "deslop" => format!(
            "{} Inspect my local diff (`git status --short` and `git diff`), remove AI code slop while preserving behavior and matching local patterns, run the smallest relevant check plus `git diff --check`, and report the cleanup in 1-3 sentences.",
            source
        ),
        "diff-reviewer" => format!(
            "{} Review my uncommitted changes (or branch diff if the tree is clean) without editing any files. Flag real risks first, then deslop and hygiene issues with file paths and line numbers.",
            source
        ),
        "dev-testing-guide" => format!(
            "{} Generate a Development Testing Guide from the current git branch and its PRs. Inspect the diff, write plain-language tester steps, and list any placeholders or open questions.",
            source
        ),
        "release-changelog" => format!(
            "{} Write a plain-language release changelog from the unreleased git changes since the last release or default branch, ready to share with non-technical teammates.",
            source
        ),
        _ => return None,
    };
    Some(prompt)
}

/// Detect which local auto-formatters exist in a project (no network calls, pure disk check).
pub fn detect_formatters(root: &Path) -> Vec<&'static str> {
    let mut out = vec![];
    if has_local_bin(root, "eslint") && has_eslint_config(root) {
        out.push("eslint");
    }
    if has_local_bin(root, "biome") && (root.join("biome.json").is_file() || root.join("biome.jsonc").is_file()) {
        out.push("biome");
    }
    if has_local_bin(root, "prettier") && has_prettier_config(root) {
        out.push("prettier");
    }
    if has_local_bin(root, "prisma") && (root.join("prisma").is_dir() || root.join("schema.prisma").is_file()) {
        out.push("prisma");
    }
    if root.join("Cargo.toml").is_file() && find_tool("rustfmt").is_some() {
        out.push("rustfmt");
    }
    let has_py = root.join("pyproject.toml").is_file() || root.join("ruff.toml").is_file() || root.join(".ruff.toml").is_file();
    if has_py && find_tool("ruff").is_some() {
        out.push("ruff");
    }
    out
}

#[derive(Serialize)]
pub struct CatalogEntryView {
    pub id: &'static str,
    pub key: &'static str,
    pub kind: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub enforcement: &'static str,
    pub tokens: i64,
    pub default_on: bool,
    pub global: bool,
    pub project_override: Option<bool>,
    pub effective: bool,
    pub skill_slug: &'static str,
    pub repo_override: Option<String>,
    pub quick_prompt: Option<String>,
}

/// Snapshot of all guardrails and default skills for the UI (global or scoped to one project).
pub fn describe(store: &Store, project: Option<&Project>) -> Value {
    let pid = project.map(|p| p.id.as_str());
    let root = project.map(|p| Path::new(p.path.as_str()));
    let mut items = Vec::with_capacity(CATALOG.len());
    let mut active_tokens = 0i64;

    for c in CATALOG {
        let (global, project_override, effective) = resolve_key(store, pid, c.key, c.default_on);
        let repo_override = if !c.skill_slug.is_empty() {
            root.and_then(|r| repo_skill_override(r, c.skill_slug))
        } else {
            None
        };
        if effective {
            active_tokens += c.tokens;
        }
        let quick_prompt = if !c.skill_slug.is_empty() {
            skill_quick_prompt(root, c.skill_slug)
        } else {
            None
        };
        items.push(CatalogEntryView {
            id: c.id,
            key: c.key,
            kind: c.kind,
            title: c.title,
            description: c.description,
            enforcement: c.enforcement,
            tokens: c.tokens,
            default_on: c.default_on,
            global,
            project_override,
            effective,
            skill_slug: c.skill_slug,
            repo_override,
            quick_prompt,
        });
    }

    let formatters = root.map(detect_formatters).unwrap_or_default();
    let has_db_wrapper = root.map(has_db_target_wrapper).unwrap_or(false);
    json!({
        "project_id": pid.unwrap_or(""),
        "items": items,
        "active_tokens": active_tokens,
        "detected_formatters": formatters,
        "has_db_wrapper": has_db_wrapper,
    })
}

// ---------------------------------------------------------------------------------------------
// Runtime materialization for all 5 CLIs
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RuntimeBundle {
    pub policy: EffectivePolicy,
    /// Path to generated Claude `--settings` JSON (if any Claude setting/hook is active).
    pub claude_settings: Option<PathBuf>,
    /// Path to generated Claude `--plugin-dir` directory (only when non-overridden skills are enabled and not lean).
    pub claude_plugin_dir: Option<PathBuf>,
    /// Path to generated Gemini `--policy` TOML file (if any Gemini deny rule is active).
    pub gemini_policy: Option<PathBuf>,
    /// Extra `--deny-tool=...` flags for Copilot CLI.
    pub copilot_deny_args: Vec<String>,
    /// Directory containing staged built-in `SKILL.md` files for on-demand reading by any seat.
    pub skills_dir: PathBuf,
    /// Compact instruction prompt for soft rules and progressive-disclosure skill pointers.
    pub rules_prompt: String,
    /// Estimated token cost of `rules_prompt`.
    pub rules_tokens: i64,
}

/// Locate the `keystone` CLI executable (sibling of the running binary first, then PATH/tool dirs).
pub fn keystone_cli_path() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) { "keystone.exe" } else { "keystone" };
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let sibling = dir.join(exe_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    find_tool("keystone")
}

/// Format a path with forward slashes so quoted commands work in cmd.exe, PowerShell, Git Bash, and POSIX sh.
fn shell_path(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Build the compact cross-CLI rules prompt. Returns empty string if nothing soft is active.
pub fn build_rules_prompt(
    policy: &EffectivePolicy,
    project_path: &Path,
    skills_dir: &Path,
    seat_id: &str,
    include_skills: bool,
) -> String {
    let mut rules: Vec<String> = vec![];
    // For seats without native hard hooks/policies (Codex, Ollama) or partial shell matching (Copilot),
    // reinforce the active safety guardrails in one short line.
    if policy.block_secrets && matches!(seat_id, "codex" | "ollama") {
        rules.push("Never read or print `.env` or `.env.*` secret files (`.env.example` / `.env.sample` are fine).".into());
    }
    if policy.block_destructive && matches!(seat_id, "codex" | "copilot") {
        let mut msg = "Never run `rm -rf`, `git push --force`/`-f`, or `git reset --hard` without explicit user approval.".to_string();
        if has_db_target_wrapper(project_path) {
            msg.push_str(" Use the repo's `npm run db:*` wrappers (`scripts/with-db-target.*`) instead of raw `prisma migrate`/`db push` commands.");
        }
        rules.push(msg);
    }
    if policy.no_attribution {
        rules.push("Omit AI authorship credits, `Co-authored-by:` trailers, \"generated by\" footers, and session links from commits, PRs, comments, and docs.".into());
    }
    if policy.no_agent_branches {
        rules.push("Never create agent-named branches or worktree paths (`claude/`, `codex/`, `antigravity/`); use task-type names like `feature/...` or `bugfix/...`.".into());
    }
    if policy.deslop_handoff && seat_id != "ollama" {
        rules.push("Before handing off code changes, apply the `deslop` checklist to your diff and run `git diff --check` plus the narrowest relevant check.".into());
    }
    if policy.in_app_browser && seat_id != "ollama" {
        let cli_hint = keystone_cli_path()
            .map(|p| format!("\"{}\"", shell_path(&p)))
            .unwrap_or_else(|| "keystone".into());
        if matches!(seat_id, "claude" | "codex" | "copilot") {
            rules.push(format!(
                "When opening, previewing, testing, auditing, or visually verifying any URL or web page, ALWAYS use Keystone's in-app browser MCP tools (`browser_open`, `browser_screenshot`, `browser_console`, `browser_network`, `browser_lighthouse`, `browser_comments`, `browser_click`, `browser_type`, `browser_press`, `browser_hover`, `browser_scroll`, `browser_select`, `browser_upload`, `browser_wait`, `browser_emulate`, `browser_read`, `browser_eval`, `browser_tabs`, `browser_action`, or `{} browser ...`) so pages open side-by-side next to the chat — never use Chrome extensions or launch external browsers.",
                cli_hint
            ));
        } else {
            rules.push(format!(
                "When opening, previewing, testing, auditing, or visually verifying any URL or web page, ALWAYS run `{} browser open|screenshot|console|network|lighthouse|comments|click|type|press|wait|emulate|read <args>` so pages open side-by-side inside Keystone's in-app browser — never launch external Chrome or system browser commands.",
                cli_hint
            ));
        }
    }
    if seat_id != "ollama" {
        let cli_hint = keystone_cli_path()
            .map(|p| format!("\"{}\"", shell_path(&p)))
            .unwrap_or_else(|| "keystone".into());
        if matches!(seat_id, "claude" | "codex" | "copilot" | "openrouter") {
            rules.push(format!(
                "To generate or edit images (icons, illustrations, mockups, hero assets), call Keystone's `image_generate` / `image_models` MCP tools or run `{} image generate \"<prompt>\" --out <path>`.",
                cli_hint
            ));
        } else {
            rules.push(format!(
                "To generate or edit images (icons, illustrations, mockups, hero assets), run `{} image generate \"<prompt>\" --out <path>` (check configured models with `{} image status`).",
                cli_hint, cli_hint
            ));
        }
    }
    if policy.computer_use && seat_id != "ollama" {
        let cli_hint = keystone_cli_path()
            .map(|p| format!("\"{}\"", shell_path(&p)))
            .unwrap_or_else(|| "keystone".into());
        if matches!(seat_id, "claude" | "codex" | "copilot" | "openrouter") {
            rules.push(format!(
                "For full Windows desktop control outside the browser (apps, OS dialogs, multi-monitor GUI workflows), use Keystone's Computer Use tools (`desktop_screenshot` with `annotate:true`/`grid:true` or `window_title`, `desktop_inspect`, `desktop_click_element`, `desktop_mouse`, `desktop_type`, `desktop_key`, `desktop_windows`, `desktop_launch`, `desktop_clipboard`, `desktop_wait`, or `{} desktop ...`). Prefer `desktop_click_element` (with `type_text` for inputs) when a UI Automation control is available — Keystone invokes it in the background with its own bright orange cursor without taking over the user's real mouse. Pass (x, y) in the latest screenshot's image coordinates.",
                cli_hint
            ));
        } else {
            rules.push(format!(
                "For full Windows desktop control outside the browser, run `{} desktop screenshot [--annotate] [--grid]`, `inspect`, `click-element`, `mouse`, `type`, `key`, `windows`, `launch`, `clipboard`, or `wait`.",
                cli_hint
            ));
        }
    }
    if matches!(seat_id, "claude" | "codex" | "copilot" | "openrouter") {
        rules.push(
            "Keep Keystone memory accurate: if recalled `<keystone-memory>` includes a `[STALE]` note or you discover a saved note is outdated, fix it with `memory_update`, confirm it with `memory_verify`, or archive it with `memory_delete`. Save genuinely reusable decisions/gotchas via `memory_save` with anchored `files`."
                .into(),
        );
    }

    let mut skill_lines: Vec<String> = vec![];
    if include_skills && seat_id != "ollama" {
        let entries = [
            ("deslop", policy.skill_deslop, "clean AI code slop from a diff"),
            ("diff-reviewer", policy.skill_diff_reviewer, "read-only diff review using deslop & hygiene checks"),
            ("dev-testing-guide", policy.skill_dev_testing_guide, "write a plain-language QA testing guide from branch/PRs"),
            ("release-changelog", policy.skill_release_changelog, "write a plain-language release changelog from unreleased commits"),
        ];
        for (slug, enabled, blurb) in entries {
            if !enabled {
                continue;
            }
            if let Some(rel) = repo_skill_override(project_path, slug) {
                skill_lines.push(format!("- `{}` ({}): read `{}` when needed.", slug, blurb, rel));
            } else {
                let path = if slug == "diff-reviewer" {
                    skills_dir.join("diff-reviewer").join("SKILL.md")
                } else {
                    skills_dir.join(slug).join("SKILL.md")
                };
                skill_lines.push(format!("- `{}` ({}): read `{}` when needed.", slug, blurb, shell_path(&path)));
            }
        }
    }

    if rules.is_empty() && skill_lines.is_empty() {
        return String::new();
    }

    let mut out = String::from("<keystone-rules>\n");
    for r in &rules {
        out.push_str("- ");
        out.push_str(r);
        out.push('\n');
    }
    if !skill_lines.is_empty() {
        out.push_str("Available skills (read on demand only when relevant):\n");
        for s in &skill_lines {
            out.push_str(s);
            out.push('\n');
        }
    }
    out.push_str("</keystone-rules>");
    out
}

/// Generate managed runtime config files under `<data_dir>/runtime/<project_id>/` without touching the repo.
pub fn materialize_runtime(data_dir: &Path, store: &Store, project: &Project, seat_id: &str, claude_lean: bool) -> RuntimeBundle {
    let policy = EffectivePolicy::resolve(store, Some(&project.id));
    let root = Path::new(&project.path);
    let safe_id: String = project.id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let dir = data_dir.join("runtime").join(if safe_id.is_empty() { "default" } else { &safe_id });
    let skills_dir = dir.join("skills");
    let _ = std::fs::create_dir_all(&skills_dir);

    // Stage built-in skills on disk (only the enabled ones not overridden by the repo).
    let built_ins: &[(&str, bool, &str)] = &[
        ("deslop", policy.skill_deslop, SKILL_DESLOP),
        ("diff-reviewer", policy.skill_diff_reviewer, AGENT_DIFF_REVIEWER),
        ("dev-testing-guide", policy.skill_dev_testing_guide, SKILL_DEV_TESTING_GUIDE),
        ("release-changelog", policy.skill_release_changelog, SKILL_RELEASE_CHANGELOG),
    ];
    for (slug, enabled, body) in built_ins {
        let sdir = skills_dir.join(slug);
        if *enabled && repo_skill_override(root, slug).is_none() {
            let _ = std::fs::create_dir_all(&sdir);
            let _ = std::fs::write(sdir.join("SKILL.md"), body);
        } else if sdir.exists() {
            let _ = std::fs::remove_dir_all(&sdir);
        }
    }

    // --- Claude Code: --settings JSON + --plugin-dir ---
    let mut claude_settings = None;
    let mut claude_plugin_dir = None;
    if seat_id == "claude" {
        let mut settings = serde_json::Map::new();
        if policy.no_attribution {
            settings.insert("attribution".into(), json!({ "commit": "", "pr": "", "sessionUrl": false }));
        }
        let mut deny: Vec<Value> = vec![];
        if policy.block_secrets {
            deny.push(json!("Read(.env)"));
            deny.push(json!("Read(.env.*)"));
        }
        if policy.block_destructive {
            deny.push(json!("Bash(rm -rf *)"));
        }
        let mut allow: Vec<Value> = vec![];
        if policy.in_app_browser {
            deny.push(json!("mcp__claude-in-chrome__*"));
        }
        if policy.in_app_browser || policy.computer_use {
            allow.push(json!("mcp__keystone__*"));
        }
        if !claude_lean {
            for srv in crate::workstation::list_managed_mcp(store) {
                if srv.enabled && !srv.name.trim().is_empty() {
                    allow.push(json!(format!("mcp__{}__*", srv.name.trim())));
                }
            }
        }
        if !deny.is_empty() || !allow.is_empty() {
            let mut perms = serde_json::Map::new();
            if !allow.is_empty() {
                perms.insert("allow".into(), Value::Array(allow));
            }
            if !deny.is_empty() {
                perms.insert("deny".into(), Value::Array(deny));
            }
            settings.insert("permissions".into(), Value::Object(perms));
        }
        if let Some(cli) = keystone_cli_path() {
            let cli_s = shell_path(&cli);
            let cwd_s = shell_path(root);
            let mut hooks = serde_json::Map::new();
            if policy.block_destructive || policy.block_secrets || policy.in_app_browser {
                let cmd = format!("\"{}\" hook pre-tool --project \"{}\" --cwd \"{}\"", cli_s, project.id, cwd_s);
                hooks.insert(
                    "PreToolUse".into(),
                    json!([{ "matcher": "Bash", "hooks": [{ "type": "command", "command": cmd, "timeout": 5 }] }]),
                );
            }
            if policy.auto_format {
                let cmd = format!("\"{}\" hook post-edit --project \"{}\" --cwd \"{}\"", cli_s, project.id, cwd_s);
                hooks.insert(
                    "PostToolUse".into(),
                    json!([{ "matcher": "Edit|Write", "hooks": [{ "type": "command", "command": cmd, "timeout": 20 }] }]),
                );
            }
            if !hooks.is_empty() {
                settings.insert("hooks".into(), Value::Object(hooks));
            }
        }
        if !settings.is_empty() {
            let p = dir.join("claude-settings.json");
            if std::fs::write(&p, serde_json::to_string_pretty(&Value::Object(settings)).unwrap_or_default() + "\n").is_ok() {
                claude_settings = Some(p);
            }
        }

        // Local Claude plugin dir for enabled non-overridden skills + diff-reviewer agent (skipped in Lean mode).
        let plugin_dir = dir.join("claude-plugin");
        let _ = std::fs::remove_dir_all(&plugin_dir);
        if !claude_lean {
            let mut added_any = false;
            let plugin_skills = plugin_dir.join("skills");
            for (slug, enabled, body) in [
                ("deslop", policy.skill_deslop, SKILL_DESLOP),
                ("dev-testing-guide", policy.skill_dev_testing_guide, SKILL_DEV_TESTING_GUIDE),
                ("release-changelog", policy.skill_release_changelog, SKILL_RELEASE_CHANGELOG),
            ] {
                if enabled && repo_skill_override(root, slug).is_none() {
                    let sdir = plugin_skills.join(slug);
                    if std::fs::create_dir_all(&sdir).is_ok() && std::fs::write(sdir.join("SKILL.md"), body).is_ok() {
                        added_any = true;
                    }
                }
            }
            if policy.skill_diff_reviewer && repo_skill_override(root, "diff-reviewer").is_none() {
                let adir = plugin_dir.join("agents");
                if std::fs::create_dir_all(&adir).is_ok() && std::fs::write(adir.join("diff-reviewer.md"), AGENT_DIFF_REVIEWER).is_ok() {
                    added_any = true;
                }
            }
            // Also include any user-authored global custom skills from `<data_dir>/custom-skills/`.
            let gskills = crate::workstation::global_skills_dir(data_dir);
            if let Ok(rd) = std::fs::read_dir(&gskills) {
                for ent in rd.flatten() {
                    if !ent.path().is_dir() {
                        continue;
                    }
                    let slug = ent.file_name().to_string_lossy().to_string();
                    if repo_skill_override(root, &slug).is_some() {
                        continue;
                    }
                    let src = ent.path().join("SKILL.md");
                    if let Ok(body) = std::fs::read_to_string(&src) {
                        let sdir = plugin_skills.join(&slug);
                        if std::fs::create_dir_all(&sdir).is_ok() && std::fs::write(sdir.join("SKILL.md"), body).is_ok() {
                            added_any = true;
                        }
                    }
                }
            }
            if added_any {
                let meta = plugin_dir.join(".claude-plugin");
                if std::fs::create_dir_all(&meta).is_ok()
                    && std::fs::write(
                        meta.join("plugin.json"),
                        "{\"name\":\"keystone-defaults\",\"description\":\"Keystone built-in skills and diff reviewer\",\"version\":\"1.0.0\"}\n",
                    )
                    .is_ok()
                {
                    claude_plugin_dir = Some(plugin_dir);
                }
            }
        }
    }

    // --- Gemini CLI: --policy TOML ---
    let mut gemini_policy = None;
    if seat_id == "gemini" {
        let toml = build_gemini_policy_toml(&policy, root);
        if !toml.is_empty() {
            let p = dir.join("gemini-policy.toml");
            if std::fs::write(&p, toml).is_ok() {
                gemini_policy = Some(p);
            }
        }
    }

    // --- Copilot CLI: --deny-tool flags ---
    let mut copilot_deny_args = vec![];
    if seat_id == "copilot" {
        if policy.block_secrets {
            copilot_deny_args.push("--deny-tool=read(.env)".into());
            copilot_deny_args.push("--deny-tool=read(.env.*)".into());
            copilot_deny_args.push("--deny-tool=write(.env)".into());
            copilot_deny_args.push("--deny-tool=write(.env.*)".into());
        }
        if policy.block_destructive {
            copilot_deny_args.push("--deny-tool=shell(rm -rf:*)".into());
            copilot_deny_args.push("--deny-tool=shell(rm -fr:*)".into());
        }
    }

    // For Claude, skills are loaded natively via --plugin-dir (so omit the skill path list from prompt to save tokens).
    let include_skill_list = seat_id != "claude" && !(seat_id == "claude" && claude_lean);
    let rules_prompt = build_rules_prompt(&policy, root, &skills_dir, seat_id, include_skill_list);
    let rules_tokens = est_tokens(rules_prompt.len());

    RuntimeBundle {
        policy,
        claude_settings,
        claude_plugin_dir,
        gemini_policy,
        copilot_deny_args,
        skills_dir,
        rules_prompt,
        rules_tokens,
    }
}

/// Generate a valid Gemini CLI Policy Engine TOML file (flat RE2 patterns that pass Gemini's ReDoS check).
pub fn build_gemini_policy_toml(policy: &EffectivePolicy, project_path: &Path) -> String {
    let mut out = String::new();
    if policy.block_secrets {
        out.push_str(
            "# Keystone guardrail: block reading .env secret files\n\
             [[rule]]\n\
             toolName = [\"read_file\", \"read_many_files\"]\n\
             argsPattern = '[/\\\\\"]\\.env[\"\\s]'\n\
             decision = \"deny\"\n\
             priority = 500\n\
             denyMessage = \"Blocked by Keystone guardrail: reading .env secret files is disabled.\"\n\n\
             [[rule]]\n\
             toolName = [\"read_file\", \"read_many_files\"]\n\
             argsPattern = '[/\\\\\"]\\.env\\.(local|dev|development|prod|production|staging|test|secret|secrets)[\"\\s]'\n\
             decision = \"deny\"\n\
             priority = 500\n\
             denyMessage = \"Blocked by Keystone guardrail: reading .env secret files is disabled.\"\n\n",
        );
    }
    if policy.block_destructive {
        out.push_str(
            "# Keystone guardrail: block recursive force delete and destructive git commands\n\
             [[rule]]\n\
             toolName = \"run_shell_command\"\n\
             commandPrefix = [\"rm -rf\", \"rm -fr\", \"rm -r -f\", \"rm -f -r\"]\n\
             decision = \"deny\"\n\
             priority = 500\n\
             denyMessage = \"Blocked by Keystone guardrail: rm -rf requires explicit user approval.\"\n\n\
             [[rule]]\n\
             toolName = \"run_shell_command\"\n\
             commandPrefix = [\"git push --force\", \"git push -f\", \"git reset --hard\"]\n\
             decision = \"deny\"\n\
             priority = 500\n\
             denyMessage = \"Blocked by Keystone guardrail: destructive git commands require explicit user approval.\"\n\n\
             [[rule]]\n\
             toolName = \"run_shell_command\"\n\
             commandRegex = 'git push .*--force'\n\
             decision = \"deny\"\n\
             priority = 500\n\
             denyMessage = \"Blocked by Keystone guardrail: git force push requires explicit user approval.\"\n\n\
             [[rule]]\n\
             toolName = \"run_shell_command\"\n\
             commandRegex = 'git push .* -f(\\s|$)'\n\
             decision = \"deny\"\n\
             priority = 500\n\
             denyMessage = \"Blocked by Keystone guardrail: git force push requires explicit user approval.\"\n\n\
             [[rule]]\n\
             toolName = \"run_shell_command\"\n\
             commandRegex = 'git reset .*--hard'\n\
             decision = \"deny\"\n\
             priority = 500\n\
             denyMessage = \"Blocked by Keystone guardrail: git reset --hard requires explicit user approval.\"\n\n",
        );
        if has_db_target_wrapper(project_path) {
            out.push_str(
                "# Keystone guardrail: require repo DB target wrapper for Prisma migrations\n\
                 [[rule]]\n\
                 toolName = \"run_shell_command\"\n\
                 commandPrefix = [\"prisma migrate\", \"npx prisma migrate\", \"prisma db push\", \"npx prisma db push\", \"prisma db execute\", \"npx prisma db execute\"]\n\
                 decision = \"deny\"\n\
                 priority = 500\n\
                 denyMessage = \"Blocked by Keystone guardrail: use the repo npm run db:* wrapper scripts instead of raw prisma migrate/db commands.\"\n\n",
            );
        }
    }
    if policy.in_app_browser {
        out.push_str(
            "# Keystone guardrail: route URL opens into Keystone's in-app browser instead of external browsers\n\
             [[rule]]\n\
             toolName = \"run_shell_command\"\n\
             commandPrefix = [\"chrome \", \"chrome.exe \", \"google-chrome \", \"msedge \", \"msedge.exe \", \"start http\", \"open http\", \"xdg-open http\", \"Start-Process http\"]\n\
             decision = \"deny\"\n\
             priority = 500\n\
             denyMessage = \"Blocked by Keystone: use `keystone browser open <url>` so pages open side-by-side inside Keystone's in-app browser instead of an external browser.\"\n\n",
        );
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Native PreToolUse command guard (cross-platform, zero bash/node overhead)
// ---------------------------------------------------------------------------------------------

pub fn has_db_target_wrapper(root: &Path) -> bool {
    ["scripts/with-db-target.mjs", "scripts/with-db-target.js", "scripts/with-db-target.ts", "scripts/with-db-target.cjs"]
        .iter()
        .any(|rel| root.join(rel).is_file())
}

/// Evaluate a shell command against active guardrails. Returns `Err(reason)` if blocked.
pub fn check_bash_command(cmd: &str, project_path: Option<&Path>, policy: &EffectivePolicy) -> Result<(), String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    if policy.block_destructive {
        static RM_RF: OnceLock<Regex> = OnceLock::new();
        let rm_rf = RM_RF.get_or_init(|| {
            Regex::new(r"(?i)(^|[;&|(\s])rm\s+((-[a-z]*r[a-z]*f|-[a-z]*f[a-z]*r)(\s|$)|(-r\s+-f|-f\s+-r)(\s|$)|--recursive\s+--force|--force\s+--recursive)").unwrap()
        });
        if rm_rf.is_match(trimmed) {
            return Err("Blocked by Keystone guardrail: `rm -rf` requires explicit user approval (toggle off in Settings if needed).".into());
        }

        static GIT_FORCE_PUSH: OnceLock<Regex> = OnceLock::new();
        let git_force = GIT_FORCE_PUSH.get_or_init(|| {
            Regex::new(r"(^|[;&|(\s])git\s+push\s+([^;&|]*\s)?(--force\S*|-f(\s|$))").unwrap()
        });
        if git_force.is_match(trimmed) {
            return Err("Blocked by Keystone guardrail: `git push --force/-f` requires explicit user approval.".into());
        }

        static GIT_HARD_RESET: OnceLock<Regex> = OnceLock::new();
        let git_reset = GIT_HARD_RESET.get_or_init(|| {
            Regex::new(r"(^|[;&|(\s])git\s+reset\s+([^;&|]*\s)?--hard(\s|$)").unwrap()
        });
        if git_reset.is_match(trimmed) {
            return Err("Blocked by Keystone guardrail: `git reset --hard` requires explicit user approval.".into());
        }

        if project_path.map(has_db_target_wrapper).unwrap_or(false) {
            static PRISMA_RAW: OnceLock<Regex> = OnceLock::new();
            let prisma_raw = PRISMA_RAW.get_or_init(|| {
                Regex::new(r"(^|[;&|(\s])(npx\s+|pnpm\s+exec\s+|yarn\s+)?prisma\s+(migrate\s+(dev|deploy|reset|resolve)|db\s+(push|execute))(\s|$)").unwrap()
            });
            if prisma_raw.is_match(trimmed) {
                return Err("Blocked by Keystone guardrail: use the repo `npm run db:*` wrappers (`scripts/with-db-target.*`) instead of raw `prisma migrate`/`db` commands.".into());
            }
        }
    }

    if policy.block_secrets {
        static ENV_READ: OnceLock<Regex> = OnceLock::new();
        let env_read = ENV_READ.get_or_init(|| {
            Regex::new(r#"(?i)(^|[;&|(\s])(cat|head|tail|less|more|type|gc|get-content)\s+([^;&|]*[\s"'/\\])?(\.env(\.[a-z0-9_-]+)?)([\s"']|$)"#).unwrap()
        });
        for cap in env_read.captures_iter(trimmed) {
            let name = cap.get(4).map(|m| m.as_str().to_lowercase()).unwrap_or_default();
            let safe_template = matches!(name.as_str(), ".env.example" | ".env.sample" | ".env.template" | ".env.dist");
            if !safe_template {
                return Err(format!("Blocked by Keystone guardrail: reading `{}` is disabled to protect secrets.", name));
            }
        }
    }

    if policy.in_app_browser {
        static EXT_URL_OPEN: OnceLock<Regex> = OnceLock::new();
        let ext_url = EXT_URL_OPEN.get_or_init(|| {
            Regex::new(r#"(?i)(^|[;&|(]\s*)(start|cmd(\.exe)?\s+/c\s+start|start-process|saps|explorer(\.exe)?|open|xdg-open|rundll32(\.exe)?\s+url\.dll\S*)\s+([^;&|]*\s)?["']?https?://"#).unwrap()
        });
        static EXT_BROWSER_BIN: OnceLock<Regex> = OnceLock::new();
        let ext_bin = EXT_BROWSER_BIN.get_or_init(|| {
            Regex::new(r#"(?i)(^|[;&|(]\s*)["']?([^;&|\s"']*[/\\])?(chrome(\.exe)?|google-chrome|chromium|msedge(\.exe)?|firefox(\.exe)?|brave(\.exe)?)["']?(\s|$)"#).unwrap()
        });
        if ext_url.is_match(trimmed) || ext_bin.is_match(trimmed) {
            return Err("Blocked by Keystone: open URLs inside Keystone's in-app browser instead of launching an external browser (use the `browser_open` MCP tool or `keystone browser open <url>`).".into());
        }
    }

    Ok(())
}

/// Entry point for `keystone hook pre-tool`. Reads Claude hook JSON from stdin; returns exit code (0 allow, 2 block).
pub fn run_hook_pre_tool(store: &Store, project_id: Option<&str>, cwd: Option<&Path>, stdin_json: &str) -> (i32, String) {
    let Ok(v) = serde_json::from_str::<Value>(stdin_json) else { return (0, String::new()) };
    let cmd = v
        .get("tool_input")
        .and_then(|ti| ti.get("command"))
        .and_then(|c| c.as_str())
        .unwrap_or("");
    if cmd.is_empty() {
        return (0, String::new());
    }
    let policy = EffectivePolicy::resolve(store, project_id);
    match check_bash_command(cmd, cwd, &policy) {
        Ok(()) => (0, String::new()),
        Err(msg) => (2, msg),
    }
}

// ---------------------------------------------------------------------------------------------
// Native PostToolUse / Post-Turn auto-formatter
// ---------------------------------------------------------------------------------------------

fn local_bin(root: &Path, name: &str) -> Option<PathBuf> {
    let dir = root.join("node_modules").join(".bin");
    let exts: &[&str] = if cfg!(windows) { &[".cmd", ".exe", ""] } else { &[""] };
    for ext in exts {
        let p = dir.join(format!("{}{}", name, ext));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn has_local_bin(root: &Path, name: &str) -> bool {
    local_bin(root, name).is_some()
}

fn has_eslint_config(root: &Path) -> bool {
    let names = [
        "eslint.config.js",
        "eslint.config.mjs",
        "eslint.config.cjs",
        "eslint.config.ts",
        "eslint.config.mts",
        ".eslintrc",
        ".eslintrc.js",
        ".eslintrc.cjs",
        ".eslintrc.json",
        ".eslintrc.yml",
        ".eslintrc.yaml",
    ];
    if names.iter().any(|n| root.join(n).is_file()) {
        return true;
    }
    std::fs::read_to_string(root.join("package.json"))
        .map(|s| s.contains("\"eslintConfig\""))
        .unwrap_or(false)
}

fn has_prettier_config(root: &Path) -> bool {
    let names = [
        ".prettierrc",
        ".prettierrc.json",
        ".prettierrc.js",
        ".prettierrc.cjs",
        ".prettierrc.mjs",
        ".prettierrc.yml",
        ".prettierrc.yaml",
        "prettier.config.js",
        "prettier.config.cjs",
        "prettier.config.mjs",
    ];
    if names.iter().any(|n| root.join(n).is_file()) {
        return true;
    }
    std::fs::read_to_string(root.join("package.json"))
        .map(|s| s.contains("\"prettier\""))
        .unwrap_or(false)
}

fn cargo_edition(root: &Path) -> &'static str {
    let text = std::fs::read_to_string(root.join("Cargo.toml")).unwrap_or_default();
    if text.contains("\"2024\"") {
        "2024"
    } else if text.contains("\"2018\"") {
        "2018"
    } else {
        "2021"
    }
}

fn should_skip_path(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    norm.split('/').any(|seg| matches!(seg, ".git" | "node_modules" | "target" | "dist" | ".nuxt" | ".output" | ".next" | "build" | ".venv" | "venv"))
}

/// Format one edited file using the repo's own installed formatter.
/// Returns `Ok(true)` if a formatter ran, `Ok(false)` if skipped, or `Err(msg)` on hard validation failure (e.g. `prisma validate`).
pub fn format_file(project_path: &Path, raw_file: &str) -> Result<bool, String> {
    let trimmed = raw_file.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let candidate = PathBuf::from(trimmed);
    let abs = if candidate.is_absolute() { candidate } else { project_path.join(&candidate) };
    if !abs.is_file() {
        return Ok(false);
    }
    // Never format files outside the project folder.
    let canon_root = std::fs::canonicalize(project_path).unwrap_or_else(|_| project_path.to_path_buf());
    let canon_file = std::fs::canonicalize(&abs).unwrap_or(abs);
    let Ok(rel) = canon_file.strip_prefix(&canon_root) else { return Ok(false) };
    if should_skip_path(&rel.to_string_lossy()) {
        return Ok(false);
    }

    let ext = canon_file.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let file_str = canon_file.to_string_lossy().trim_start_matches(r"\\?\").to_string();

    match ext.as_str() {
        "prisma" => {
            let Some(prisma) = local_bin(project_path, "prisma") else { return Ok(false) };
            let _ = run_capture(&prisma, &["format"], Some(project_path), Duration::from_secs(15));
            let mut cmd = crate::util::command(&prisma);
            cmd.args(["validate"]).current_dir(project_path);
            if let Ok(out) = cmd.output() {
                if !out.status.success() {
                    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let msg = if msg.is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_string() } else { msg };
                    return Err(if msg.is_empty() { "prisma validate failed".into() } else { msg });
                }
            }
            Ok(true)
        }
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "jsx" | "tsx" | "vue" => {
            if let Some(eslint) = local_bin(project_path, "eslint") {
                if has_eslint_config(project_path) {
                    let _ = run_capture(&eslint, &["--fix", &file_str], Some(project_path), Duration::from_secs(15));
                    return Ok(true);
                }
            }
            if let Some(biome) = local_bin(project_path, "biome") {
                if project_path.join("biome.json").is_file() || project_path.join("biome.jsonc").is_file() {
                    let _ = run_capture(&biome, &["format", "--write", &file_str], Some(project_path), Duration::from_secs(10));
                    return Ok(true);
                }
            }
            if let Some(prettier) = local_bin(project_path, "prettier") {
                if has_prettier_config(project_path) {
                    let _ = run_capture(&prettier, &["--write", &file_str], Some(project_path), Duration::from_secs(10));
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "rs" => {
            if !project_path.join("Cargo.toml").is_file() {
                return Ok(false);
            }
            let Some(rustfmt) = find_tool("rustfmt") else { return Ok(false) };
            let ed = cargo_edition(project_path);
            let _ = run_capture(&rustfmt, &["--edition", ed, &file_str], Some(project_path), Duration::from_secs(10));
            Ok(true)
        }
        "py" => {
            let has_py = project_path.join("pyproject.toml").is_file() || project_path.join("ruff.toml").is_file() || project_path.join(".ruff.toml").is_file();
            if !has_py {
                return Ok(false);
            }
            let Some(ruff) = find_tool("ruff") else { return Ok(false) };
            let _ = run_capture(&ruff, &["format", &file_str], Some(project_path), Duration::from_secs(10));
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Entry point for `keystone hook post-edit`. Reads Claude hook JSON from stdin; returns exit code (0 ok, 2 validation error).
pub fn run_hook_post_edit(store: &Store, project_id: Option<&str>, cwd: Option<&Path>, stdin_json: &str) -> (i32, String) {
    let policy = EffectivePolicy::resolve(store, project_id);
    if !policy.auto_format {
        return (0, String::new());
    }
    let Ok(v) = serde_json::from_str::<Value>(stdin_json) else { return (0, String::new()) };
    let file_path = v
        .get("tool_input")
        .and_then(|ti| ti.get("file_path").or_else(|| ti.get("path")))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    if file_path.is_empty() {
        return (0, String::new());
    }
    let fallback_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let root = cwd.unwrap_or(&fallback_cwd);
    match format_file(root, file_path) {
        Ok(_) => (0, String::new()),
        Err(msg) => (2, msg),
    }
}

/// Post-turn formatter for CLIs without native PostToolUse hooks (Codex, Gemini, Copilot).
/// Returns the number of files formatted.
pub fn format_edited_files(project_path: &Path, files: &[String]) -> usize {
    let mut seen = std::collections::HashSet::new();
    let mut count = 0usize;
    for f in files {
        let key = f.trim().replace('\\', "/");
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        if matches!(format_file(project_path, f), Ok(true)) {
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_on() -> EffectivePolicy {
        EffectivePolicy {
            block_secrets: true,
            block_destructive: true,
            no_attribution: true,
            no_agent_branches: true,
            auto_format: true,
            deslop_handoff: true,
            in_app_browser: true,
            computer_use: true,
            skill_deslop: true,
            skill_diff_reviewer: true,
            skill_dev_testing_guide: true,
            skill_release_changelog: true,
        }
    }

    #[test]
    fn defaults_and_project_overrides_resolve_cleanly() {
        let store = Store::open_memory().unwrap();
        let p_default = EffectivePolicy::resolve(&store, Some("p_1"));
        assert!(p_default.block_secrets && p_default.auto_format && p_default.skill_deslop);

        store.set_setting("guard.auto_format", "false").unwrap();
        assert!(!EffectivePolicy::resolve(&store, Some("p_1")).auto_format);

        // Project override wins over global.
        store.set_setting(&project_override_key("p_1", "guard.auto_format"), "true").unwrap();
        assert!(EffectivePolicy::resolve(&store, Some("p_1")).auto_format);
        assert!(!EffectivePolicy::resolve(&store, Some("p_2")).auto_format);

        // Clearing project override falls back to global.
        store.delete_setting(&project_override_key("p_1", "guard.auto_format")).unwrap();
        assert!(!EffectivePolicy::resolve(&store, Some("p_1")).auto_format);
    }

    #[test]
    fn bash_guard_blocks_dangerous_commands_and_allows_safe_ones() {
        let p = all_on();
        // Blocked
        assert!(check_bash_command("rm -rf dist", None, &p).is_err());
        assert!(check_bash_command("echo hi && rm -fr /tmp/x", None, &p).is_err());
        assert!(check_bash_command("git push origin main --force", None, &p).is_err());
        assert!(check_bash_command("git push -f origin main", None, &p).is_err());
        assert!(check_bash_command("git push --force-with-lease origin feat", None, &p).is_err());
        assert!(check_bash_command("git reset --hard HEAD~1", None, &p).is_err());
        assert!(check_bash_command("cat .env", None, &p).is_err());
        assert!(check_bash_command("Get-Content .env.local", None, &p).is_err());
        assert!(check_bash_command("start https://example.com", None, &p).is_err());
        assert!(check_bash_command("cmd /c start \"\" \"http://localhost:5173\"", None, &p).is_err());
        assert!(check_bash_command("Start-Process https://docs.rs", None, &p).is_err());
        assert!(check_bash_command("chrome.exe http://localhost:3000", None, &p).is_err());

        // Allowed
        assert!(check_bash_command("git push origin main", None, &p).is_ok());
        assert!(check_bash_command("git push origin feature/fix-login", None, &p).is_ok());
        assert!(check_bash_command("git reset --soft HEAD~1", None, &p).is_ok());
        assert!(check_bash_command("rm temp.txt", None, &p).is_ok());
        assert!(check_bash_command("cat .env.example", None, &p).is_ok());
        assert!(check_bash_command("cat .env.sample", None, &p).is_ok());
        assert!(check_bash_command("curl http://localhost:3000", None, &p).is_ok());
        assert!(check_bash_command("npm start", None, &p).is_ok());
        assert!(check_bash_command("keystone browser open http://localhost:3000", None, &p).is_ok());

        // Conditional Prisma wrapper check
        let tmp = std::env::temp_dir().join(format!("keystone-guard-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(tmp.join("scripts")).unwrap();
        assert!(check_bash_command("npx prisma migrate dev", Some(&tmp), &p).is_ok());
        std::fs::write(tmp.join("scripts/with-db-target.mjs"), "").unwrap();
        assert!(check_bash_command("npx prisma migrate dev", Some(&tmp), &p).is_err());
        assert!(check_bash_command("npm run db:migrate:local", Some(&tmp), &p).is_ok());
        let _ = std::fs::remove_dir_all(&tmp);

        // Disabled toggles allow everything
        let mut off = all_on();
        off.block_destructive = false;
        off.block_secrets = false;
        assert!(check_bash_command("rm -rf dist && git push -f && cat .env", None, &off).is_ok());
    }

    #[test]
    fn materialize_respects_repo_overrides_and_lean_mode() {
        let store = Store::open_memory().unwrap();
        let data = std::env::temp_dir().join(format!("keystone-data-{}", crate::util::new_id("t")));
        let repo = std::env::temp_dir().join(format!("keystone-repo-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(repo.join(".agents/skills/dev-testing-guide")).unwrap();
        std::fs::write(repo.join(".agents/skills/dev-testing-guide/SKILL.md"), "# Custom repo guide\n").unwrap();
        let proj = Project { id: "p_test".into(), path: repo.to_string_lossy().into(), name: "repo".into(), created_at: 0, opened_at: 0, pinned: false };

        // Normal Claude run: plugin gets deslop + release-changelog + diff-reviewer, NOT dev-testing-guide (overridden by repo).
        let b = materialize_runtime(&data, &store, &proj, "claude", false);
        assert!(b.claude_settings.as_ref().unwrap().is_file());
        let plugin = b.claude_plugin_dir.as_ref().unwrap();
        assert!(plugin.join("skills/deslop/SKILL.md").is_file());
        assert!(plugin.join("skills/release-changelog/SKILL.md").is_file());
        assert!(plugin.join("agents/diff-reviewer.md").is_file());
        assert!(!plugin.join("skills/dev-testing-guide/SKILL.md").exists());

        // Lean mode: settings (hard deny + attribution) still emitted, plugin skipped.
        let b_lean = materialize_runtime(&data, &store, &proj, "claude", true);
        assert!(b_lean.claude_settings.as_ref().unwrap().is_file());
        assert!(b_lean.claude_plugin_dir.is_none());

        // Gemini: valid TOML policy generated, and prompt references repo override for dev-testing-guide.
        let b_gem = materialize_runtime(&data, &store, &proj, "gemini", false);
        let toml = std::fs::read_to_string(b_gem.gemini_policy.unwrap()).unwrap();
        assert!(toml.contains("read_file") && toml.contains("run_shell_command") && toml.contains("priority = 500"));
        assert!(b_gem.rules_prompt.contains(".agents/skills/dev-testing-guide/SKILL.md"));

        // Copilot: deny args generated.
        let b_cop = materialize_runtime(&data, &store, &proj, "copilot", false);
        assert!(b_cop.copilot_deny_args.contains(&"--deny-tool=read(.env)".to_string()));
        assert!(b_cop.copilot_deny_args.contains(&"--deny-tool=shell(rm -rf:*)".to_string()));

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&repo);
    }
}
