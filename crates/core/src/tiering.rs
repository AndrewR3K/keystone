//! Smart Tiering: a zero-token, local classifier that picks light / standard / deep for a prompt,
//! plus the cache-aware rule for when switching models mid-thread is actually worth it.
//!
//! Why the switch rule matters: prompt caches are per model. Changing model in a long thread throws
//! the cached prefix away and re-bills the whole context once at the new model's full input rate.
//! So Keystone picks the tier when a thread starts, escalates when the work clearly needs it, and
//! only steps *down* mid-thread while the context is still small.

use regex::Regex;
use serde::Serialize;
use std::sync::OnceLock;

use crate::seats::Seat;
use crate::store::Store;

#[derive(Debug, Clone, Serialize)]
pub struct TierDecision {
    pub tier: String,
    pub score: i32,
    pub reasons: Vec<String>,
}

struct Rule {
    re: Regex,
    weight: i32,
    why: &'static str,
}

fn rules() -> &'static Vec<Rule> {
    static R: OnceLock<Vec<Rule>> = OnceLock::new();
    R.get_or_init(|| {
        let mk = |p: &str, weight: i32, why: &'static str| Rule { re: Regex::new(p).unwrap(), weight, why };
        vec![
            // --- deep signals ---
            mk(r"(?i)\b(architect\w*|system design|design doc|rfc|trade-?offs?)\b", 3, "architecture or design work"),
            mk(r"(?i)\b(root cause|race condition|deadlock|memory leak|heisenbug|flaky|intermittent|corrupt\w*)\b", 3, "hard debugging"),
            mk(r"(?i)\b(refactor|restructure|rewrite|migrate|migration|redesign|overhaul)\b", 2, "broad refactor or migration"),
            mk(r"(?i)\b(security|vulnerab\w+|threat model|auth(entication|orization)? flow|injection)\b", 2, "security-sensitive"),
            mk(r"(?i)\b(performance|optimi[sz]e|bottleneck|profil\w+|scal\w+|concurren\w+)\b", 2, "performance or concurrency"),
            mk(r"(?i)\b(why (does|is|did|do)|figure out|investigate|diagnose|debug)\b", 2, "open-ended investigation"),
            mk(r"(?i)\b(plan|strategy|approach|evaluate|compare|review (this|the|my) (design|architecture|pr))\b", 1, "planning or review"),
            mk(r"(?i)\b(across (the )?(codebase|repo|services|modules)|end[- ]to[- ]end|multi[- ]step)\b", 2, "spans many files"),
            mk(r"(?m)^\s*(Traceback \(most recent call last\)|at .+\(.+:\d+:\d+\)|panicked at|Caused by:)", 2, "includes a stack trace"),
            // --- light signals ---
            mk(r"(?i)\b(typo|rename|reformat|format|lint|prettier|whitespace|indent\w*|spelling)\b", -3, "mechanical edit"),
            mk(r"(?i)\b(bump|upgrade) (the )?(version|dependenc\w+)\b", -2, "version bump"),
            mk(r"(?i)\b(add|update|fix) (a |the )?(comment|docstring|log line|readme|changelog|import)s?\b", -2, "small text change"),
            mk(r"(?i)\b(run|re-?run) (the )?(tests?|build|lint\w*|type ?check)\b", -2, "run a command"),
            mk(r"(?i)\b(git (status|add|commit|push|pull|log)|commit (this|these|the changes)|write (a )?commit message)\b", -3, "git chore"),
            mk(r"(?i)\b(list|show|print|find|grep|search for|where is|locate|count)\b", -1, "lookup"),
            mk(r"(?i)^\s*(what|which|where|who|when|how many)\b.{0,120}\?\s*$", -2, "short factual question"),
            mk(r"(?i)\b(summari[sz]e|tl;?dr|explain (this|the) (file|function|error))\b", -1, "summary or explanation"),
            mk(r"(?i)\b(boilerplate|scaffold|stub|skeleton|sample data|fixture)\b", -1, "boilerplate"),
        ]
    })
}

/// Classify a prompt. Pure function of the text: no model call, no tokens.
pub fn classify(text: &str) -> TierDecision {
    let mut score = 0;
    let mut reasons: Vec<String> = vec![];
    for r in rules() {
        if r.re.is_match(text) {
            score += r.weight;
            reasons.push(r.why.to_string());
        }
    }
    let len = text.chars().count();
    if len > 2500 {
        score += 2;
        reasons.push("long, detailed brief".into());
    } else if len > 900 {
        score += 1;
        reasons.push("detailed brief".into());
    } else if len < 140 && score <= 0 {
        score -= 1;
        reasons.push("short request".into());
    }
    let tier = if score >= 3 {
        "deep"
    } else if score <= -2 {
        "light"
    } else {
        "standard"
    };
    if reasons.is_empty() {
        reasons.push("everyday coding, no strong signals".into());
    }
    reasons.dedup();
    TierDecision { tier: tier.to_string(), score, reasons }
}

fn rank(tier: &str) -> i32 {
    match tier {
        "light" => 0,
        "standard" => 1,
        "deep" => 2,
        _ => 1,
    }
}

/// Normalize a reasoning/effort setting to one of `""`, `"none"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`.
pub fn normalize_effort(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "minimal" => "none".into(),
        "low" => "low".into(),
        "medium" | "med" => "medium".into(),
        "high" => "high".into(),
        "xhigh" | "extra" | "extra-high" | "extra_high" => "xhigh".into(),
        "max" => "max".into(),
        _ => String::new(),
    }
}

pub fn default_effort_for_tier(tier: &str) -> &'static str {
    match tier {
        "light" => "low",
        "deep" => "high",
        _ => "medium",
    }
}

/// The reasoning/effort level a seat uses for a Smart Tier. Users can override any mapping
/// via `tier.<seat>.<tier>.effort` (or set `"default"` to let the CLI pick its own default).
pub fn effort_for(store: &Store, seat: &Seat, tier: &str) -> String {
    if let Some(v) = store.get_setting(&format!("tier.{}.{}.effort", seat.id, tier)) {
        let t = v.trim();
        if t.eq_ignore_ascii_case("default") {
            return String::new();
        }
        let norm = normalize_effort(t);
        if !norm.is_empty() {
            return norm;
        }
    }
    default_effort_for_tier(tier).to_string()
}

/// The model a seat uses for a tier. Users can pin any mapping via `tier.<seat>.<tier>`.
pub fn model_for(store: &Store, seat: &Seat, tier: &str) -> Option<String> {
    if let Some(v) = store.get_setting(&format!("tier.{}.{}", seat.id, tier)) {
        if !v.trim().is_empty() {
            return Some(v.trim().to_string());
        }
    }
    // Defaults: first concrete (non-auto) discovered model matching the tier.
    // For Claude deep, prefer Opus over Fable when both are present.
    if seat.id == "claude" {
        let pick = match tier {
            "light" => seat.models.iter().find(|m| m.tier == "light"),
            "deep" => seat.models.iter().find(|m| m.id.contains("opus")).or_else(|| seat.models.iter().find(|m| m.tier == "deep")),
            _ => seat.models.iter().find(|m| m.tier == "standard"),
        };
        if let Some(m) = pick {
            return Some(m.id.clone());
        }
        return Some(match tier {
            "light" => "haiku",
            "deep" => "opus",
            _ => "sonnet",
        }
        .to_string());
    }
    seat.models
        .iter()
        .find(|m| m.id != "auto" && m.tier == tier)
        .or_else(|| seat.models.iter().find(|m| m.id != "auto" && m.tier == "standard"))
        .or_else(|| seat.models.iter().find(|m| m.id != "auto"))
        .or_else(|| seat.models.first())
        .map(|m| m.id.clone())
}

pub fn tier_of_model(seat: &Seat, model: &str) -> String {
    let ml = model.to_lowercase();
    for m in &seat.models {
        if ml == m.id.to_lowercase() || ml.contains(&m.id.to_lowercase()) {
            return m.tier.clone();
        }
    }
    if ml.contains("haiku") || ml.contains("mini") || ml.contains("luna") || ml.contains("flash") || ml.contains("nano") {
        "light".into()
    } else if ml.contains("opus") || ml.contains("fable") || ml.contains("astra") || ml.contains("pro") {
        "deep".into()
    } else {
        "standard".into()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Route {
    pub tier: String,
    pub model: String,
    pub effort: String,
    pub reasons: Vec<String>,
    /// True when Keystone kept the thread's current model to protect the prompt cache.
    pub held: bool,
    pub note: String,
}

/// Context size (tokens) under which a mid-thread model change costs little.
pub const SWITCH_FREE_CTX: i64 = 20_000;

/// Decide the model and reasoning effort for the next turn of a thread on Smart Tier.
pub fn route(store: &Store, seat: &Seat, prompt: &str, current_model: &str, ctx_tokens: i64) -> Route {
    let d = classify(prompt);
    let wanted = model_for(store, seat, &d.tier).unwrap_or_default();
    let eff = effort_for(store, seat, &d.tier);
    if current_model.is_empty() || ctx_tokens <= 0 {
        return Route { tier: d.tier, model: wanted, effort: eff, reasons: d.reasons, held: false, note: String::new() };
    }
    let cur_tier = tier_of_model(seat, current_model);
    if rank(&d.tier) == rank(&cur_tier) || wanted == current_model {
        return Route { tier: cur_tier, model: current_model.to_string(), effort: eff, reasons: d.reasons, held: false, note: String::new() };
    }
    if rank(&d.tier) > rank(&cur_tier) {
        // Escalate: quality matters more than one re-cache.
        return Route {
            tier: d.tier,
            model: wanted,
            effort: eff,
            reasons: d.reasons,
            held: false,
            note: format!("Stepped up from {} because this turn needs deeper reasoning.", current_model),
        };
    }
    // Wants a cheaper tier than the thread is on.
    if ctx_tokens <= SWITCH_FREE_CTX {
        return Route {
            tier: d.tier,
            model: wanted,
            effort: eff,
            reasons: d.reasons,
            held: false,
            note: format!("Stepped down from {}. Context is still small, so the switch is nearly free.", current_model),
        };
    }
    Route {
        tier: cur_tier,
        model: current_model.to_string(),
        effort: eff,
        reasons: d.reasons,
        held: true,
        note: format!(
            "This looks routine, but switching models now would discard {} cached tokens. Staying on {}; start a fresh thread to run it on a lighter model.",
            crate::util::fmt_tokens(ctx_tokens),
            current_model
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_obvious_cases() {
        assert_eq!(classify("fix the typo in README").tier, "light");
        assert_eq!(classify("commit these changes").tier, "light");
        assert_eq!(classify("Add a retry with backoff to the fetchOrders composable and cover it with a unit test").tier, "standard");
        assert_eq!(
            classify("Investigate why the Airflow DAG deadlocks intermittently and propose an architecture to fix the race condition").tier,
            "deep"
        );
    }

    #[test]
    fn smart_tier_resolves_default_and_custom_reasoning_effort() {
        let store = Store::open_memory().unwrap();
        let mut seat = Seat::default();
        seat.id = "claude".into();
        assert_eq!(effort_for(&store, &seat, "light"), "low");
        assert_eq!(effort_for(&store, &seat, "standard"), "medium");
        assert_eq!(effort_for(&store, &seat, "deep"), "high");

        store.set_setting("tier.claude.deep.effort", "max").unwrap();
        store.set_setting("tier.claude.light.effort", "default").unwrap();
        assert_eq!(effort_for(&store, &seat, "deep"), "max");
        assert_eq!(effort_for(&store, &seat, "light"), "");

        let r = route(&store, &seat, "Investigate deadlock race condition in architecture", "", 0);
        assert_eq!(r.tier, "deep");
        assert_eq!(r.effort, "max");
    }
}
