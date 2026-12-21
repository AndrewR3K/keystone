//! Keystone Slash Command Registry, Autocomplete Catalog, Schedule Parser & Prompt Expander.
//!
//! Unifies built-in workflow commands (`/btw`, `/goal`, `/grill-me`, `/learn`, `/babysit`,
//! `/schedule`, `/create-skill`, `/create-rule`, `/create-hook`, `/create-automation`,
//! `/craft` / `/impeccable` / `/design`), built-in code skills (`/deslop`, `/diff-reviewer`,
//! `/dev-testing-guide`, `/release-changelog`), thread actions (`/handoff`, `/memory`, `/clear`),
//! and every user-authored global or project custom skill (`/<slug>`).

use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use crate::design_system;
use crate::guardrails;
use crate::store::{Project, Store};

#[derive(Debug, Clone, Serialize)]
pub struct SlashCommand {
    pub name: String,
    pub insert: String,
    pub args: String,
    pub category: String,
    pub description: String,
    pub icon: String,
    /// "btw" | "prompt" | "schedule" | "craft" | "craft_edit" | "craft_learn" | "action"
    pub mode: String,
    pub aliases: Vec<String>,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct SlashExpansion {
    pub command: String,
    pub badge: String,
    pub prompt: String,
    pub force_tier: Option<&'static str>,
}

/// Extract `description:` from YAML frontmatter of a `SKILL.md` file (falling back to first heading/line).
pub fn parse_skill_description(md: &str) -> String {
    let mut lines = md.lines();
    if lines.next().map(|l| l.trim()) == Some("---") {
        let mut collecting = false;
        let mut desc = String::new();
        for line in lines {
            let t = line.trim();
            if t == "---" {
                break;
            }
            if let Some(rest) = t.strip_prefix("description:") {
                let v = rest.trim().trim_matches('"').trim_matches('\'');
                if v == ">-" || v == ">" || v == "|" || v == "|-" {
                    collecting = true;
                } else if !v.is_empty() {
                    return v.to_string();
                }
            } else if collecting {
                if line.starts_with(' ') || line.starts_with('\t') {
                    if !desc.is_empty() {
                        desc.push(' ');
                    }
                    desc.push_str(t);
                } else {
                    break;
                }
            }
        }
        if !desc.trim().is_empty() {
            return desc.trim().to_string();
        }
    }
    md.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("---") && !l.starts_with('#'))
        .unwrap_or("Custom skill workflow")
        .chars()
        .take(140)
        .collect()
}

/// Discover all custom skills (project `.agents/skills`, `.claude/skills` when trusted, and global `<data_dir>/custom-skills`).
pub fn discover_custom_skills(data_dir: &Path, project: Option<&Project>) -> Vec<(String, String, String, String)> {
    discover_custom_skills_with_trust(data_dir, project, true)
}

fn discover_custom_skills_with_trust(
    data_dir: &Path,
    project: Option<&Project>,
    workspace_trusted: bool,
) -> Vec<(String, String, String, String)> {
    // Returns (slug, scope_label, path, content)
    let mut out = vec![];
    let mut seen: HashSet<String> = HashSet::new();

    if workspace_trusted {
        if let Some(p) = project {
            let root = Path::new(&p.path);
            for (dir_rel, label) in [(".agents/skills", "Repo"), (".claude/skills", "Repo")] {
                let base = root.join(dir_rel);
                if let Ok(rd) = std::fs::read_dir(&base) {
                    for ent in rd.flatten() {
                        if !ent.path().is_dir() {
                            continue;
                        }
                        let slug = ent.file_name().to_string_lossy().to_string();
                        if seen.contains(&slug) || guardrails::is_protected_security_skill(&slug) {
                            continue;
                        }
                        let md_path = ent.path().join("SKILL.md");
                        if let Ok(content) = std::fs::read_to_string(&md_path) {
                            seen.insert(slug.clone());
                            out.push((
                                slug.clone(),
                                label.to_string(),
                                format!("{}/{}/SKILL.md", dir_rel, slug),
                                content,
                            ));
                        }
                    }
                }
            }
        }
    }

    let gdir = crate::workstation::global_skills_dir(data_dir);
    if let Ok(rd) = std::fs::read_dir(&gdir) {
        for ent in rd.flatten() {
            if !ent.path().is_dir() {
                continue;
            }
            let slug = ent.file_name().to_string_lossy().to_string();
            if seen.contains(&slug) {
                continue;
            }
            let md_path = ent.path().join("SKILL.md");
            if let Ok(content) = std::fs::read_to_string(&md_path) {
                seen.insert(slug.clone());
                out.push((slug, "Global".into(), md_path.to_string_lossy().to_string(), content));
            }
        }
    }

    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Build the full list of slash commands available for autocomplete in the active workspace.
pub fn catalog(data_dir: &Path, store: &Store, project: Option<&Project>) -> Vec<SlashCommand> {
    let pol = guardrails::EffectivePolicy::resolve(store, project.map(|p| p.id.as_str()));
    let root = project.map(|p| Path::new(p.path.as_str()));
    let has_design = root.and_then(design_system::find_design_doc).is_some();

    let mut list: Vec<SlashCommand> = vec![
        SlashCommand {
            name: "/btw".into(),
            insert: "/btw ".into(),
            args: "<question>".into(),
            category: "Quick".into(),
            description: "Ask a fast side-question without polluting thread context or interrupting an active turn.".into(),
            icon: "chats".into(),
            mode: "btw".into(),
            aliases: vec![],
            source: "Built-in".into(),
        },
    ];

    if pol.skill_goal {
        list.push(SlashCommand {
            name: "/goal".into(),
            insert: "/goal ".into(),
            args: "<objective>".into(),
            category: "Workflow".into(),
            description: "Persistent autonomous mode: track milestones, verify builds/tests/UI, and don't stop until the goal is achieved.".into(),
            icon: "bolt".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: skill_source(root, "goal"),
        });
    }
    if pol.skill_grill_me {
        list.push(SlashCommand {
            name: "/grill-me".into(),
            insert: "/grill-me ".into(),
            args: "[topic or spec]".into(),
            category: "Workflow".into(),
            description: "Interactive architecture & design interview to resolve every decision before writing code.".into(),
            icon: "brain".into(),
            mode: "prompt".into(),
            aliases: vec!["/grill".into()],
            source: skill_source(root, "grill-me"),
        });
    }
    if pol.skill_learn {
        list.push(SlashCommand {
            name: "/learn".into(),
            insert: "/learn ".into(),
            args: "[what to remember]".into(),
            category: "Workflow".into(),
            description: "Persist a correction, setup, or pattern into Keystone Memory, a project Rule, or a reusable Skill.".into(),
            icon: "memory".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: skill_source(root, "learn"),
        });
    }
    if pol.skill_babysit {
        list.push(SlashCommand {
            name: "/babysit".into(),
            insert: "/babysit ".into(),
            args: "[PR# or branch]".into(),
            category: "Workflow".into(),
            description: "Keep a PR merge-ready: resolve clear conflicts, triage review comments, and fix scoped CI failures.".into(),
            icon: "pr".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: skill_source(root, "babysit"),
        });
    }
    if pol.skill_schedule {
        list.push(SlashCommand {
            name: "/schedule".into(),
            insert: "/schedule ".into(),
            args: "[interval] <task>".into(),
            category: "Automation".into(),
            description: "Schedule a recurring background task (e.g. /schedule 30m check CI, or /schedule daily summarize PRs).".into(),
            icon: "schedule".into(),
            mode: "schedule".into(),
            aliases: vec!["/loop".into()],
            source: skill_source(root, "schedule"),
        });
    }

    if pol.skill_craft {
        let ds_hint = if has_design { "DESIGN.md active" } else { "Auto-learns style system" };
        list.push(SlashCommand {
            name: "/craft".into(),
            insert: "/craft ".into(),
            args: "[learn|edit|shape|critique|audit|polish|bolder|quieter|…] [target]".into(),
            category: "Design".into(),
            description: format!("Keystone Craft (Impeccable): learn & edit this codebase's style system, shape, critique, audit, or polish UI ({}).", ds_hint),
            icon: "palette".into(),
            mode: "craft".into(),
            aliases: vec!["/impeccable".into(), "/design".into()],
            source: skill_source(root, "craft"),
        });
        list.push(SlashCommand {
            name: "/craft learn".into(),
            insert: "/craft learn".into(),
            args: "".into(),
            category: "Design".into(),
            description: "Scan this codebase's CSS vars, Tailwind theme, fonts, radii, motion & components into editable DESIGN.md.".into(),
            icon: "palette".into(),
            mode: "craft_learn".into(),
            aliases: vec!["/impeccable learn".into(), "/design learn".into()],
            source: "Style System".into(),
        });
        list.push(SlashCommand {
            name: "/craft edit".into(),
            insert: "/craft edit".into(),
            args: "".into(),
            category: "Design".into(),
            description: "Open Keystone's visual & Markdown Style System Editor to customize colors, typography, principles & bans.".into(),
            icon: "sliders".into(),
            mode: "craft_edit".into(),
            aliases: vec!["/impeccable edit".into(), "/design edit".into()],
            source: "Style System".into(),
        });
        list.push(SlashCommand {
            name: "/craft critique".into(),
            insert: "/craft critique ".into(),
            args: "[target]".into(),
            category: "Design".into(),
            description: "Heuristic UX/UI design review against your project's DESIGN.md style system and live browser preview.".into(),
            icon: "palette".into(),
            mode: "craft".into(),
            aliases: vec![],
            source: "Craft".into(),
        });
        list.push(SlashCommand {
            name: "/craft polish".into(),
            insert: "/craft polish ".into(),
            args: "[target]".into(),
            category: "Design".into(),
            description: "Final visual & craft quality pass before shipping: alignment, spacing rhythm, states, micro-copy, and visual check.".into(),
            icon: "sparkles".into(),
            mode: "craft".into(),
            aliases: vec![],
            source: "Craft".into(),
        });
    }

    if pol.skill_create_skill {
        list.push(SlashCommand {
            name: "/create-skill".into(),
            insert: "/create-skill ".into(),
            args: "[what it should do]".into(),
            category: "Create".into(),
            description: "Author a reusable global or project SKILL.md that becomes a live /command across all agent CLIs.".into(),
            icon: "sparkles".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: skill_source(root, "create-skill"),
        });
    }
    if pol.skill_create_rule {
        list.push(SlashCommand {
            name: "/create-rule".into(),
            insert: "/create-rule ".into(),
            args: "[convention or file glob]".into(),
            category: "Create".into(),
            description: "Create a persistent path-scoped coding rule in .claude/rules/<name>.md.".into(),
            icon: "shield".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: skill_source(root, "create-rule"),
        });
    }
    if pol.skill_create_hook {
        list.push(SlashCommand {
            name: "/create-hook".into(),
            insert: "/create-hook ".into(),
            args: "[event & behavior]".into(),
            category: "Create".into(),
            description: "Create a live Keystone lifecycle hook (preToolUse, beforeShellExecution, postEdit, afterTurn).".into(),
            icon: "terminal".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: skill_source(root, "create-hook"),
        });
    }
    if pol.skill_create_automation {
        list.push(SlashCommand {
            name: "/create-automation".into(),
            insert: "/create-automation ".into(),
            args: "[workflow idea]".into(),
            category: "Create".into(),
            description: "Interactively design, test-run, and register a recurring Keystone scheduled automation.".into(),
            icon: "schedule".into(),
            mode: "prompt".into(),
            aliases: vec!["/automate".into()],
            source: skill_source(root, "create-automation"),
        });
    }

    // Existing built-in code/release skills
    if pol.skill_deslop {
        list.push(SlashCommand {
            name: "/deslop".into(),
            insert: "/deslop ".into(),
            args: "[files or diff]".into(),
            category: "Code".into(),
            description: "Remove AI code slop, narration comments, type-cast escapes, and awkward abstractions from your diff.".into(),
            icon: "diet".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: skill_source(root, "deslop"),
        });
    }
    if pol.skill_diff_reviewer {
        list.push(SlashCommand {
            name: "/diff-reviewer".into(),
            insert: "/diff-reviewer".into(),
            args: "[branch]".into(),
            category: "Code".into(),
            description: "Read-only diff review checking correctness, regressions, deslop rules, and git hygiene.".into(),
            icon: "diff".into(),
            mode: "prompt".into(),
            aliases: vec!["/review".into()],
            source: skill_source(root, "diff-reviewer"),
        });
    }
    if pol.skill_dev_testing_guide {
        list.push(SlashCommand {
            name: "/dev-testing-guide".into(),
            insert: "/dev-testing-guide".into(),
            args: "[extra PRs]".into(),
            category: "Code".into(),
            description: "Write a plain-language QA testing guide from the current git branch and PRs.".into(),
            icon: "todo".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: skill_source(root, "dev-testing-guide"),
        });
    }
    if pol.skill_release_changelog {
        list.push(SlashCommand {
            name: "/release-changelog".into(),
            insert: "/release-changelog".into(),
            args: "[scope]".into(),
            category: "Code".into(),
            description: "Turn unreleased git commits into a crisp, non-technical release update.".into(),
            icon: "scroll-text".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: skill_source(root, "release-changelog"),
        });
    }

    // Built-in Security Audit & Verification skills (cannot be overridden by untrusted repos)
    if pol.skill_security_audit {
        list.push(SlashCommand {
            name: "/security-audit".into(),
            insert: "/security-audit ".into(),
            args: "[scope or focus]".into(),
            category: "Security".into(),
            description: "Hybrid deterministic + manual security audit (OWASP Top 10, Agentic ASI01–ASI10, secrets, auth, SSRF, injection).".into(),
            icon: "shield".into(),
            mode: "prompt".into(),
            aliases: vec!["/sec-audit".into()],
            source: "Built-in".into(),
        });
    }
    if pol.skill_secret_scan {
        list.push(SlashCommand {
            name: "/secret-scan".into(),
            insert: "/secret-scan".into(),
            args: "[path]".into(),
            category: "Security".into(),
            description: "Fast credential & secret leak scan across files, configs, and uncommitted diffs (values redacted).".into(),
            icon: "shield".into(),
            mode: "prompt".into(),
            aliases: vec!["/secrets".into()],
            source: "Built-in".into(),
        });
    }
    if pol.skill_dep_audit {
        list.push(SlashCommand {
            name: "/dep-audit".into(),
            insert: "/dep-audit".into(),
            args: "".into(),
            category: "Security".into(),
            description: "Supply-chain & dependency audit: lockfiles, lifecycle scripts, GitHub Actions SHA pinning, MCP configs, CVEs.".into(),
            icon: "shield".into(),
            mode: "prompt".into(),
            aliases: vec!["/supply-chain".into()],
            source: "Built-in".into(),
        });
    }
    if pol.skill_pre_merge_sec {
        list.push(SlashCommand {
            name: "/pre-merge-sec".into(),
            insert: "/pre-merge-sec".into(),
            args: "[branch]".into(),
            category: "Security".into(),
            description: "Diff-scoped pre-merge security gate checking changed lines for secrets, auth regressions, and injections.".into(),
            icon: "shield".into(),
            mode: "prompt".into(),
            aliases: vec!["/sec-review".into()],
            source: "Built-in".into(),
        });
    }
    if pol.skill_agent_trust_audit {
        list.push(SlashCommand {
            name: "/agent-trust-audit".into(),
            insert: "/agent-trust-audit".into(),
            args: "".into(),
            category: "Security".into(),
            description: "Inspect untrusted repo CLAUDE.md, AGENTS.md, hooks, skills, and .mcp.json for prompt injections before trusting.".into(),
            icon: "shield".into(),
            mode: "prompt".into(),
            aliases: vec!["/trust-audit".into()],
            source: "Built-in".into(),
        });
    }

    // Thread / app quick actions
    list.push(SlashCommand {
        name: "/compact".into(),
        insert: "/compact ".into(),
        args: "[optional focus]".into(),
        category: "Thread".into(),
        description: "Compact this thread's context in place (like Claude Code / Codex) without starting a new thread.".into(),
        icon: "collapse".into(),
        mode: "action".into(),
        aliases: vec!["/handoff".into()],
        source: "Built-in".into(),
    });
    list.push(SlashCommand {
        name: "/memory".into(),
        insert: "/memory".into(),
        args: "".into(),
        category: "Thread".into(),
        description: "Open Keystone Memory to inspect pinned invariants, file-anchored facts, and reflection logs.".into(),
        icon: "memory".into(),
        mode: "action".into(),
        aliases: vec![],
        source: "Built-in".into(),
    });
    list.push(SlashCommand {
        name: "/clear".into(),
        insert: "/clear".into(),
        args: "".into(),
        category: "Thread".into(),
        description: "Start a fresh chat thread in the current workspace.".into(),
        icon: "new-thread".into(),
        mode: "action".into(),
        aliases: vec![],
        source: "Built-in".into(),
    });

    // User-authored custom skills (global & trusted project-local) not already listed as built-ins
    let workspace_trusted = root.map(|r| crate::security::is_workspace_trusted(store, r)).unwrap_or(true);
    let builtin_names: HashSet<String> = list.iter().map(|c| c.name.trim_start_matches('/').to_string()).collect();
    for (slug, scope_label, _path, content) in discover_custom_skills_with_trust(data_dir, project, workspace_trusted) {
        if builtin_names.contains(&slug) {
            continue;
        }
        list.push(SlashCommand {
            name: format!("/{}", slug),
            insert: format!("/{} ", slug),
            args: "[target]".into(),
            category: "Custom Skills".into(),
            description: parse_skill_description(&content),
            icon: "sparkles".into(),
            mode: "prompt".into(),
            aliases: vec![],
            source: scope_label,
        });
    }

    list
}

fn skill_source(root: Option<&Path>, slug: &str) -> String {
    if root.and_then(|r| guardrails::repo_skill_override(r, slug)).is_some() {
        "Repo skill".into()
    } else {
        "Built-in".into()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ParsedSchedule {
    pub interval_mins: i64,
    pub cadence_label: String,
    pub mode: String,
    pub name: String,
    pub prompt: String,
}

fn interval_to_mins(num: i64, unit: &str) -> Option<i64> {
    let u = unit.to_ascii_lowercase();
    let mins = match u.as_str() {
        "m" | "min" | "mins" | "minute" | "minutes" => num,
        "h" | "hr" | "hrs" | "hour" | "hours" => num.saturating_mul(60),
        "d" | "day" | "days" => num.saturating_mul(1440),
        "w" | "wk" | "wks" | "week" | "weeks" => num.saturating_mul(10_080),
        _ => return None,
    };
    Some(mins.clamp(1, 43_200))
}

pub fn format_cadence(mins: i64) -> String {
    if mins % 10_080 == 0 && mins >= 10_080 {
        let w = mins / 10_080;
        if w == 1 { "Weekly".into() } else { format!("Every {}w", w) }
    } else if mins % 1440 == 0 && mins >= 1440 {
        let d = mins / 1440;
        if d == 1 { "Daily".into() } else { format!("Every {}d", d) }
    } else if mins % 60 == 0 && mins >= 60 {
        let h = mins / 60;
        if h == 1 { "Every hour".into() } else { format!("Every {}h", h) }
    } else {
        format!("Every {}m", mins)
    }
}

/// Parse inline `/schedule [interval] <prompt>` or `/loop [interval] <prompt>` into an executable schedule.
/// Returns `None` if no concrete cadence or prompt was supplied (so caller can fall back to interactive agent mode).
pub fn parse_schedule_input(raw_args: &str) -> Option<ParsedSchedule> {
    let mut text = raw_args.trim().to_string();
    if text.is_empty() {
        return None;
    }

    // Optional permission flag: `--edit`, `--full`, `--plan`
    let mut mode = "plan".to_string();
    for (flag, m) in [("--edit", "edit"), ("--full", "full"), ("--plan", "plan")] {
        if text.contains(flag) {
            mode = m.to_string();
            text = text.replace(flag, " ").trim().to_string();
        }
    }

    static LEAD_NUM: OnceLock<Regex> = OnceLock::new();
    let lead_num = LEAD_NUM.get_or_init(|| {
        Regex::new(r"(?i)^(?:every\s+)?(\d+)\s*(m|mins?|minutes?|h|hrs?|hours?|d|days?|w|wks?|weeks?)\b\s*(.*)$").unwrap()
    });
    static LEAD_WORD: OnceLock<Regex> = OnceLock::new();
    let lead_word = LEAD_WORD.get_or_init(|| {
        Regex::new(r"(?i)^(?:every\s+)?(hourly|hour|daily|day|weekly|week)\b\s*(.*)$").unwrap()
    });
    static TRAIL_NUM: OnceLock<Regex> = OnceLock::new();
    let trail_num = TRAIL_NUM.get_or_init(|| {
        Regex::new(r"(?i)^(.*?)\s+every\s+(\d+)\s*(m|mins?|minutes?|h|hrs?|hours?|d|days?|w|wks?|weeks?)\s*$").unwrap()
    });
    static TRAIL_WORD: OnceLock<Regex> = OnceLock::new();
    let trail_word = TRAIL_WORD.get_or_init(|| {
        Regex::new(r"(?i)^(.*?)\s+(?:every\s+)?(hourly|daily|weekly)\s*$").unwrap()
    });

    let (mins, prompt) = if let Some(cap) = lead_num.captures(&text) {
        let num = cap[1].parse::<i64>().ok()?;
        let m = interval_to_mins(num, &cap[2])?;
        (m, cap[3].trim().to_string())
    } else if let Some(cap) = lead_word.captures(&text) {
        let m = match cap[1].to_ascii_lowercase().as_str() {
            "hourly" | "hour" => 60,
            "daily" | "day" => 1440,
            "weekly" | "week" => 10_080,
            _ => return None,
        };
        (m, cap[2].trim().to_string())
    } else if let Some(cap) = trail_num.captures(&text) {
        let num = cap[2].parse::<i64>().ok()?;
        let m = interval_to_mins(num, &cap[3])?;
        (m, cap[1].trim().to_string())
    } else if let Some(cap) = trail_word.captures(&text) {
        let m = match cap[2].to_ascii_lowercase().as_str() {
            "hourly" => 60,
            "daily" => 1440,
            "weekly" => 10_080,
            _ => return None,
        };
        (m, cap[1].trim().to_string())
    } else {
        return None;
    };

    if prompt.is_empty() {
        return None;
    }

    let name: String = prompt
        .lines()
        .next()
        .unwrap_or(&prompt)
        .trim()
        .chars()
        .take(56)
        .collect();

    Some(ParsedSchedule {
        interval_mins: mins,
        cadence_label: format_cadence(mins),
        mode,
        name,
        prompt,
    })
}

fn craft_subcommand_guidance(sub: &str) -> Option<(&'static str, &'static str)> {
    let s = match sub {
        "learn" | "scan" | "document" | "teach" => (
            "learn",
            "Scan the codebase's real style system (CSS custom properties, Tailwind theme, fonts, radii, shadows, motion curves, theme mode, and reusable components). Call `design_system_scan` (with `save: true`), then inspect key layout/component files and refine `DESIGN.md` with accurate register, visual voice, component usage notes, and anti-patterns via `design_system_save`. Summarize what was learned concisely.",
        ),
        "shape" => (
            "shape",
            "Plan UX, information architecture, states (empty/loading/error/responsive), and visual direction BEFORE editing code. Inspect the existing `DESIGN.md` tokens & components first, propose a concise concrete design spec with component reuse plan and key tradeoffs, and confirm before implementing.",
        ),
        "critique" => (
            "critique",
            "Perform a rigorous heuristic UX & visual craft critique of the target UI. Open it in Keystone's in-app browser (`browser_open` + `browser_screenshot` + `browser_read`), score visual hierarchy, clarity, density, contrast, consistency with `DESIGN.md`, and anti-slop discipline, then list prioritized concrete fixes with file paths.",
        ),
        "audit" => (
            "audit",
            "Run a technical frontend quality audit: accessibility (semantic HTML, ARIA, keyboard focus, contrast), responsive behavior (`browser_emulate` mobile/tablet/desktop), Core Web Vitals (`browser_lighthouse`), console/network errors (`browser_console`, `browser_network`), and token adherence against `DESIGN.md`. Report actionable fixes ordered by impact.",
        ),
        "polish" => (
            "polish",
            "Run a final pre-shipping polish pass on the target UI: tighten alignment, spacing rhythm, hover/focus/active/disabled states, empty/loading/error handling, micro-copy clarity, and strict `DESIGN.md` token consistency. Verify visually with `browser_screenshot` before finishing.",
        ),
        "bolder" => (
            "bolder",
            "Amplify a bland or overly safe interface while staying loyal to the project's `DESIGN.md` identity: strengthen typographic scale contrast, intentional color commitment, focal hierarchy, and layout rhythm without falling into generic AI clichés.",
        ),
        "quieter" => (
            "quieter",
            "Tone down an overstimulating or noisy interface: reduce competing accents, drop redundant containers/borders, restore calm hierarchy and whitespace rhythm using the project's `DESIGN.md` tokens.",
        ),
        "distill" => (
            "distill",
            "Strip the target UI to its essence: remove unnecessary chrome, redundant labels, nested cards, and cognitive clutter while preserving every real user capability.",
        ),
        "harden" => (
            "harden",
            "Harden the target UI for production: handle long strings/truncation, empty states, loading skeletons, error recovery, narrow viewports, keyboard navigation, and edge cases cleanly.",
        ),
        "onboard" => (
            "onboard",
            "Design or upgrade the first-run flow, empty state, and activation path so a new user immediately understands value and reaches their first success with minimal friction.",
        ),
        "animate" => (
            "animate",
            "Add purposeful, restrained motion using compositor-only properties (`transform`, `opacity`) and crisp exponential ease-out curves matching `DESIGN.md` motion tokens. Respect `prefers-reduced-motion`.",
        ),
        "colorize" => (
            "colorize",
            "Introduce strategic, semantic color into an overly monochromatic UI using the project's `DESIGN.md` accent/status palette and tinted neutrals — purposeful emphasis, never rainbow noise.",
        ),
        "typeset" => (
            "typeset",
            "Upgrade typographic hierarchy, scale contrast (>=1.25 steps), weight discipline, tabular numerals for numbers, and 65-75ch body line-length caps using `DESIGN.md` font stacks.",
        ),
        "layout" => (
            "layout",
            "Fix spatial hierarchy, alignment, container queries, and spacing rhythm. Eliminate unnecessary nested cards and uniform monotonous padding; verify across desktop and narrow widths in Keystone's in-app browser.",
        ),
        "clarify" => (
            "clarify",
            "Tighten UX copy, button labels, headings, helper text, and error messages so every word earns its place — concrete, scannable, action-oriented, with zero restated headings or filler.",
        ),
        "adapt" => (
            "adapt",
            "Make the target UI gracefully responsive across desktop, tablet, split-pane, and narrow/mobile widths. Use `browser_emulate` + `browser_screenshot` to verify zero horizontal overflow or clipping.",
        ),
        "optimize" => (
            "optimize",
            "Diagnose and fix frontend rendering/runtime performance: layout thrash, heavy re-renders, bundle/image weight, LCP/CLS/INP. Verify with `browser_lighthouse` and console metrics.",
        ),
        "extract" => (
            "extract",
            "Extract repeated visual patterns, colors, radii, or UI blocks into reusable tokens in `DESIGN.md` + stylesheets and shared components, replacing duplicated ad-hoc styling.",
        ),
        "live" => (
            "live",
            "Interactive live browser iteration: inspect pinned user element annotations via `browser_comments`, inspect the live DOM via `browser_read` + `browser_screenshot`, propose or apply focused visual refinements, and visually re-verify in Keystone's side-by-side browser.",
        ),
        _ => return None,
    };
    Some(s)
}

/// If `user_text` starts with a recognized `/command`, expand it into the full agent prompt
/// (keeping the displayed user text clean in chat history). Returns `None` for normal messages.
pub fn expand_for_send(
    data_dir: &Path,
    store: &Store,
    project: Option<&Project>,
    user_text: &str,
) -> Option<SlashExpansion> {
    let trimmed = user_text.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let raw_cmd = parts.next()?.trim();
    let rest = parts.next().unwrap_or("").trim();
    let cmd_lower = raw_cmd.to_ascii_lowercase();
    let slug_raw = cmd_lower.trim_start_matches('/');
    if slug_raw.is_empty() || !slug_raw.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }

    let root = project.map(|p| Path::new(p.path.as_str()));
    let project_name = project.map(|p| p.name.as_str()).unwrap_or("Project");

    // Map aliases to canonical skill slugs.
    let canonical = match slug_raw {
        "impeccable" | "design" => "craft",
        "grill" => "grill-me",
        "loop" => "schedule",
        "automate" => "create-automation",
        "review" => "diff-reviewer",
        "sec-audit" => "security-audit",
        "secrets" => "secret-scan",
        "supply-chain" => "dep-audit",
        "sec-review" => "pre-merge-sec",
        "trust-audit" => "agent-trust-audit",
        other => other,
    };
    let workspace_trusted = root.map(|r| crate::security::is_workspace_trusted(store, r)).unwrap_or(true);
    let trusted_root = if workspace_trusted { root } else { None };

    // Special rich handling for `/craft` (`/impeccable`, `/design`) with live editable Style System context!
    if canonical == "craft" {
        let mut sub_parts = rest.splitn(2, char::is_whitespace);
        let first_word = sub_parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let after_first = sub_parts.next().unwrap_or("").trim();

        let (sub_name, sub_guide, target) = if first_word.is_empty() {
            (
                "menu",
                "No subcommand was passed. Briefly show the current project's Style System status (`DESIGN.md`) and list the available `/craft` commands grouped by category (Build: `learn`, `edit`, `shape`, `extract`; Evaluate: `critique`, `audit`; Refine: `polish`, `bolder`, `quieter`, `distill`, `harden`, `onboard`; Enhance: `animate`, `colorize`, `typeset`, `layout`; Fix: `clarify`, `adapt`, `optimize`; Iterate: `live`), then ask what the user wants to craft.",
                "",
            )
        } else if let Some((sn, sg)) = craft_subcommand_guidance(&first_word) {
            (sn, sg, after_first)
        } else {
            (
                "craft",
                "Shape, build, or refine the requested UI with exceptional craft. Respect the project's learned Style System tokens and components, avoid AI slop patterns, and verify visually in Keystone's in-app browser.",
                rest,
            )
        };

        let style_block = if let Some(r) = root {
            if let Some(rel) = design_system::find_design_doc(r) {
                let md = std::fs::read_to_string(r.join(&rel)).unwrap_or_default();
                let sanitized = crate::security::strip_invisible_unicode(&md).replace("</project-style-system>", "&lt;/project-style-system&gt;");
                let preview = crate::util::truncate(sanitized.trim(), 5500);
                format!(
                    "<project-style-system path=\"{}\" status=\"saved\">\n{}\n</project-style-system>",
                    rel, preview
                )
            } else {
                // Auto-learn preview on the fly so the agent immediately knows the codebase's real tokens!
                let scanned = design_system::scan_project(r);
                let md = design_system::render_markdown(project_name, &scanned);
                let sanitized = crate::security::strip_invisible_unicode(&md).replace("</project-style-system>", "&lt;/project-style-system&gt;");
                let preview = crate::util::truncate(sanitized.trim(), 4500);
                format!(
                    "<project-style-system path=\"DESIGN.md\" status=\"auto-scanned-unsaved\" note=\"Auto-learned from the codebase just now. Call design_system_save or design_system_scan(save=true) to persist an editable DESIGN.md.\">\n{}\n</project-style-system>",
                    preview
                )
            }
        } else {
            "<project-style-system status=\"no-workspace\">No project workspace attached yet.</project-style-system>".to_string()
        };

        let skill_body = guardrails::active_skill_content(trusted_root, "craft")
            .map(|(b, _)| b)
            .unwrap_or_else(|| guardrails::SKILL_CRAFT.to_string());

        let badge = if sub_name == "menu" || sub_name == "craft" {
            "/craft".to_string()
        } else {
            format!("/craft {}", sub_name)
        };
        let prompt = format!(
            "<keystone-slash command=\"{}\">\n{}\n\n## Active Subcommand: `{}`\n{}\n</keystone-slash>\n\n{}\n\nUser request: {}",
            badge,
            skill_body.trim(),
            sub_name,
            sub_guide,
            style_block,
            if target.is_empty() {
                format!("Run `/craft {}` on this project.", sub_name)
            } else {
                target.to_string()
            }
        );

        return Some(SlashExpansion {
            command: badge.clone(),
            badge,
            prompt,
            force_tier: if matches!(sub_name, "shape" | "critique" | "audit" | "craft") {
                Some("deep")
            } else {
                None
            },
        });
    }

    // Built-in catalog skills (with automatic repo override support only in trusted workspaces, never for security skills)
    if let Some((body, repo_rel)) = guardrails::active_skill_content(trusted_root, canonical) {
        let source_note = repo_rel
            .as_deref()
            .map(|r| format!(" (loaded from repo `{}`)", r))
            .unwrap_or_default();
        let cmd_badge = format!("/{}", canonical);
        let fallback_request = guardrails::skill_quick_prompt(trusted_root, canonical)
            .unwrap_or_else(|| format!("Execute the `{}` workflow.", canonical));
        let user_part = if rest.is_empty() { fallback_request } else { rest.to_string() };
        let prompt = format!(
            "<keystone-slash command=\"{}\"{}>\n{}\n</keystone-slash>\n\nUser request: {}",
            cmd_badge,
            source_note,
            body.trim(),
            user_part
        );
        let force_tier = match canonical {
            "goal" | "grill-me" | "security-audit" => Some("deep"),
            "dep-audit" | "pre-merge-sec" => Some("standard"),
            "secret-scan" | "agent-trust-audit" => Some("light"),
            _ => None,
        };
        return Some(SlashExpansion {
            command: cmd_badge.clone(),
            badge: cmd_badge,
            prompt,
            force_tier,
        });
    }

    // User-authored custom skills (trusted project `.agents/skills/<slug>/SKILL.md` or global `<data_dir>/custom-skills/<slug>/SKILL.md`)
    for (slug, scope_label, path, content) in discover_custom_skills_with_trust(data_dir, project, workspace_trusted) {
        if slug.eq_ignore_ascii_case(canonical) {
            let cmd_badge = format!("/{}", slug);
            let user_part = if rest.is_empty() {
                format!("Run the `{}` skill workflow now.", slug)
            } else {
                rest.to_string()
            };
            let prompt = format!(
                "<keystone-slash command=\"{}\" source=\"{}\" path=\"{}\">\n{}\n</keystone-slash>\n\nUser request: {}",
                cmd_badge,
                scope_label,
                path,
                content.trim(),
                user_part
            );
            return Some(SlashExpansion {
                command: cmd_badge.clone(),
                badge: cmd_badge,
                prompt,
                force_tier: None,
            });
        }
    }

    let _ = store;
    None
}

/// JSON helper for `/api/slash/commands`.
pub fn describe_commands(data_dir: &Path, store: &Store, project: Option<&Project>) -> Value {
    let cmds = catalog(data_dir, store, project);
    json!({
        "commands": cmds,
        "has_design_system": project
            .map(|p| design_system::find_design_doc(Path::new(&p.path)).is_some())
            .unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use crate::util::new_id;

    #[test]
    fn parses_leading_trailing_and_word_schedules() {
        let a = parse_schedule_input("15m check open PRs").unwrap();
        assert_eq!(a.interval_mins, 15);
        assert_eq!(a.mode, "plan");
        assert_eq!(a.prompt, "check open PRs");

        let b = parse_schedule_input("daily --edit run lint and report").unwrap();
        assert_eq!(b.interval_mins, 1440);
        assert_eq!(b.mode, "edit");
        assert_eq!(b.prompt, "run lint and report");

        let c = parse_schedule_input("check deploy status every 2 hours").unwrap();
        assert_eq!(c.interval_mins, 120);
        assert_eq!(c.prompt, "check deploy status");

        assert!(parse_schedule_input("remind me sometime").is_none());
        assert!(parse_schedule_input("30m").is_none());
    }

    #[test]
    fn expands_builtin_craft_and_custom_skills() {
        let store = Store::open_memory().unwrap();
        let data = std::env::temp_dir().join(format!("ks-slash-{}", new_id("s")));
        let repo = std::env::temp_dir().join(format!("ks-repo-{}", new_id("r")));
        std::fs::create_dir_all(repo.join(".agents/skills/my-audit")).unwrap();
        std::fs::write(
            repo.join(".agents/skills/my-audit/SKILL.md"),
            "---\nname: my-audit\ndescription: Audit API endpoints.\n---\n\n# Audit API\nCheck auth.",
        )
        .unwrap();
        let proj = Project {
            id: "p1".into(),
            path: repo.to_string_lossy().into(),
            name: "Demo".into(),
            created_at: 0,
            opened_at: 0,
            pinned: false,
        };
        crate::security::trust_workspace(&store, &repo).unwrap();

        let g = expand_for_send(&data, &store, Some(&proj), "/goal ship billing v2").unwrap();
        assert_eq!(g.badge, "/goal");
        assert_eq!(g.force_tier, Some("deep"));
        assert!(g.prompt.contains("ship billing v2"));

        let c = expand_for_send(&data, &store, Some(&proj), "/impeccable polish header").unwrap();
        assert_eq!(c.badge, "/craft polish");
        assert!(c.prompt.contains("<project-style-system"));
        assert!(c.prompt.contains("header"));

        let custom = expand_for_send(&data, &store, Some(&proj), "/my-audit check /users").unwrap();
        assert_eq!(custom.badge, "/my-audit");

        // All 5 built-in security slash skills are listed and expand with expected tiers.
        let cat = catalog(&data, &store, Some(&proj));
        for cmd in ["/security-audit", "/secret-scan", "/dep-audit", "/pre-merge-sec", "/agent-trust-audit"] {
            assert!(cat.iter().any(|c| c.name == cmd), "missing built-in security slash command {}", cmd);
        }
        let sec = expand_for_send(&data, &store, Some(&proj), "/security-audit check api routes").unwrap();
        assert_eq!(sec.badge, "/security-audit");
        assert_eq!(sec.force_tier, Some("deep"));
        assert!(sec.prompt.contains("security_scan"));

        let trust = expand_for_send(&data, &store, Some(&proj), "/agent-trust-audit").unwrap();
        assert_eq!(trust.badge, "/agent-trust-audit");
        assert_eq!(trust.force_tier, Some("light"));
        assert!(custom.prompt.contains("Audit API"));

        let cmds = catalog(&data, &store, Some(&proj));
        assert!(cmds.iter().any(|x| x.name == "/btw"));
        assert!(cmds.iter().any(|x| x.name == "/craft"));
        assert!(cmds.iter().any(|x| x.name == "/my-audit" && x.description == "Audit API endpoints."));

        // Untrusted workspace must NOT load repo custom skills!
        crate::security::untrust_workspace(&store, &repo).unwrap();
        assert!(expand_for_send(&data, &store, Some(&proj), "/my-audit check /users").is_none());
        let cmds_untrusted = catalog(&data, &store, Some(&proj));
        assert!(!cmds_untrusted.iter().any(|x| x.name == "/my-audit"));

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&repo);
    }
}
