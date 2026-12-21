//! Keystone Craft — Native editable project Style System ("our own version of Impeccable").
//!
//! Learns a codebase's real design system directly from source files (CSS custom properties,
//! light/dark theme tokens, Tailwind theme config, typography, radii, shadows, motion curves,
//! UI stack, and reusable component inventory), renders a clean human-editable `DESIGN.md`,
//! parses any edited `DESIGN.md` back into structured tokens for live UI editing, and merges
//! future rescans without clobbering custom principles, bans, or notes.

use ignore::WalkBuilder;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::util::now_ms;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ColorToken {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub dark_value: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TokenEntry {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ComponentEntry {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StyleSystem {
    pub register: String,
    pub theme_mode: String,
    pub stack: Vec<String>,
    pub token_sources: Vec<String>,
    pub colors: Vec<ColorToken>,
    pub fonts: Vec<TokenEntry>,
    pub radii: Vec<TokenEntry>,
    pub spacing: Vec<TokenEntry>,
    pub shadows: Vec<TokenEntry>,
    pub motion: Vec<TokenEntry>,
    pub components: Vec<ComponentEntry>,
    pub principles: Vec<String>,
    pub bans: Vec<String>,
    pub notes: String,
    #[serde(default)]
    pub scanned_at: i64,
}

/// Candidate locations for a project's editable `DESIGN.md`, ordered by precedence.
const DESIGN_CANDIDATES: &[&str] = &[
    "DESIGN.md",
    ".keystone/DESIGN.md",
    ".agents/context/DESIGN.md",
    "docs/DESIGN.md",
    "design.md",
    ".keystone/design.md",
];

const PRODUCT_CANDIDATES: &[&str] = &[
    "PRODUCT.md",
    ".keystone/PRODUCT.md",
    ".agents/context/PRODUCT.md",
    "docs/PRODUCT.md",
    "product.md",
];

pub fn find_design_doc(root: &Path) -> Option<String> {
    for rel in DESIGN_CANDIDATES {
        if root.join(rel).is_file() {
            return Some((*rel).to_string());
        }
    }
    None
}

pub fn find_product_doc(root: &Path) -> Option<String> {
    for rel in PRODUCT_CANDIDATES {
        if root.join(rel).is_file() {
            return Some((*rel).to_string());
        }
    }
    None
}

pub fn default_principles(register: &str) -> Vec<String> {
    if register == "brand" {
        vec![
            "Commit to one unmistakable visual direction and color strategy rather than safe defaults.".into(),
            "Establish clear typographic hierarchy (>= 1.25 scale contrast) and cap long body lines at 65-75ch.".into(),
            "Vary spacing rhythm intentionally across sections; avoid repetitive identical card grids.".into(),
            "Animate only compositor properties (transform, opacity) using crisp exponential ease-out curves.".into(),
            "Reuse existing project tokens and components before introducing new CSS variables or primitives.".into(),
        ]
    } else {
        vec![
            "Design serves the workflow: prioritize scannability, visual hierarchy, and crisp density over decoration.".into(),
            "Reuse existing CSS tokens, theme variables, and shared UI components before adding new styles.".into(),
            "Keep typography disciplined (>= 1.25 heading contrast, tabular numerals for metrics, clear muted hierarchy).".into(),
            "Prefer inline, progressive disclosure over unprompted modals; reserve overlays for focused decisions.".into(),
            "Verify every visual change live in Keystone's in-app browser across desktop and narrow widths.".into(),
        ]
    }
}

pub fn default_bans() -> Vec<String> {
    vec![
        "Never use raw #000 or #fff when tinted surface/ink tokens exist in the style system.".into(),
        "No decorative thick side-stripe accent borders (border-left > 1px) on generic cards or alerts.".into(),
        "No decorative gradient text (background-clip: text) or gratuitous glassmorphism blur.".into(),
        "No repetitive identical icon+heading+paragraph SaaS card grids or hero-metric clichés.".into(),
        "Do not hardcode one-off colors or fonts when a matching token exists in DESIGN.md.".into(),
    ]
}

fn should_skip_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".next"
            | ".nuxt"
            | ".output"
            | ".svelte-kit"
            | ".turbo"
            | ".cache"
            | "coverage"
            | "vendor"
            | "__pycache__"
            | ".venv"
            | "venv"
            | "bin"
    )
}

fn rel_unix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn looks_like_color_value(val: &str) -> bool {
    let v = val.trim().to_ascii_lowercase();
    if v.is_empty() || v.len() > 90 {
        return false;
    }
    if v.starts_with('#') && matches!(v.len(), 4 | 5 | 7 | 9) {
        return v[1..].chars().all(|c| c.is_ascii_hexdigit());
    }
    v.starts_with("rgb(")
        || v.starts_with("rgba(")
        || v.starts_with("hsl(")
        || v.starts_with("hsla(")
        || v.starts_with("oklch(")
        || v.starts_with("oklab(")
        || v.starts_with("lch(")
        || v.starts_with("lab(")
        || v.starts_with("color-mix(")
        || v.starts_with("light-dark(")
}

fn infer_color_role(name: &str) -> &'static str {
    let n = name.to_ascii_lowercase();
    if n.contains("accent") || n.contains("primary") || n.contains("brand") || n.contains("focus") || n.contains("ring") {
        "accent"
    } else if n.contains("bg")
        || n.contains("page")
        || n.contains("surface")
        || n.contains("panel")
        || n.contains("card")
        || n.contains("sunken")
        || n.contains("elev")
        || n.contains("canvas")
    {
        "surface"
    } else if n.contains("ink") || n.contains("text") || n.contains("fg") || n.contains("muted") || n.contains("faint") || n.contains("heading") {
        "text"
    } else if n.contains("line") || n.contains("border") || n.contains("divider") || n.contains("stroke") {
        "border"
    } else if n.contains("good")
        || n.contains("ok")
        || n.contains("success")
        || n.contains("green")
        || n.contains("warn")
        || n.contains("amber")
        || n.contains("bad")
        || n.contains("danger")
        || n.contains("err")
        || n.contains("red")
        || n.contains("info")
    {
        "status"
    } else {
        "palette"
    }
}

fn role_order(role: &str) -> u8 {
    match role {
        "surface" => 0,
        "text" => 1,
        "accent" => 2,
        "border" => 3,
        "status" => 4,
        _ => 5,
    }
}

fn css_var_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(--[a-zA-Z0-9_-]{1,52})\s*:\s*([^;{}\r\n]{1,160});").unwrap())
}

fn font_family_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)font-family\s*:\s*([^;{}\r\n]{2,140});").unwrap())
}

fn keyframes_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"@keyframes\s+([a-zA-Z0-9_-]{2,48})").unwrap())
}

fn hex_color_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"#(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{3})\b").unwrap())
}

fn tw_color_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"['"]?([a-zA-Z0-9_-]{2,32})['"]?\s*:\s*['"](#[0-9a-fA-F]{3,8}|(?:oklch|hsl|rgb)a?\([^'"]{3,60}\))['"]"#).unwrap())
}

fn extract_style_blocks(text: &str, ext: &str) -> String {
    if matches!(ext, "css" | "scss" | "sass" | "less" | "pcss") {
        return text.to_string();
    }
    if !matches!(ext, "vue" | "svelte" | "astro" | "html") {
        return String::new();
    }
    let mut out = String::new();
    let lower = text.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(start_rel) = lower[pos..].find("<style") {
        let tag_start = pos + start_rel;
        let Some(gt_rel) = lower[tag_start..].find('>') else { break };
        let body_start = tag_start + gt_rel + 1;
        let Some(end_rel) = lower[body_start..].find("</style>") else { break };
        out.push_str(&text[body_start..body_start + end_rel]);
        out.push('\n');
        pos = body_start + end_rel + 8;
    }
    out
}

/// Walk CSS text tracking brace nesting so we know whether a `--token` is in a dark-mode
/// block (`prefers-color-scheme: dark`, `[data-theme="dark"]`, `.dark`) or light/base scope.
fn scan_css_tokens(
    css: &str,
    rel: &str,
    colors: &mut BTreeMap<String, ColorToken>,
    fonts: &mut BTreeMap<String, TokenEntry>,
    radii: &mut BTreeMap<String, TokenEntry>,
    spacing: &mut BTreeMap<String, TokenEntry>,
    shadows: &mut BTreeMap<String, TokenEntry>,
    motion: &mut BTreeMap<String, TokenEntry>,
    saw_dark: &mut bool,
    saw_light: &mut bool,
    token_sources: &mut BTreeSet<String>,
) {
    // Strip /* ... */ block comments first so commented-out vars don't pollute tokens.
    let mut clean = String::with_capacity(css.len());
    let bytes = css.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            let ch = css[i..].chars().next().unwrap();
            clean.push(ch);
            i += ch.len_utf8();
        }
    }

    let mut stack: Vec<String> = vec![];
    let mut header = String::new();
    let mut stmt = String::new();

    let mut record_decl = |decl: &str, ctx: &[String]| {
        let Some(cap) = css_var_re().captures(decl) else { return };
        let name = cap[1].trim().to_string();
        let val = cap[2].trim().to_string();
        if val.is_empty() || val.starts_with("var(") && val.matches(')').count() == 1 && !looks_like_color_value(&val) && !name.contains("font") {
            // Still allow var() alias for color/font tokens if nothing else exists later; skip pure layout aliases unless color-named.
        }
        let ctx_joined = ctx.join(" ").to_ascii_lowercase();
        let in_dark = ctx_joined.contains("prefers-color-scheme: dark")
            || ctx_joined.contains("prefers-color-scheme:dark")
            || ctx_joined.contains("theme=\"dark\"")
            || ctx_joined.contains("theme='dark'")
            || ctx_joined.contains("theme=dark")
            || ctx_joined.contains(".dark");
        let in_light = ctx_joined.contains("prefers-color-scheme: light")
            || ctx_joined.contains("prefers-color-scheme:light")
            || ctx_joined.contains("theme=\"light\"")
            || ctx_joined.contains("theme='light'")
            || ctx_joined.contains("theme=light")
            || ctx_joined.contains(".light");
        let in_root_like = ctx.is_empty()
            || ctx_joined.contains(":root")
            || ctx_joined.contains("@theme")
            || ctx_joined.contains("html")
            || ctx_joined.contains("body")
            || in_dark
            || in_light;

        if in_dark {
            *saw_dark = true;
        }
        if in_light {
            *saw_light = true;
        }
        if !in_root_like {
            return;
        }

        token_sources.insert(rel.to_string());
        let nl = name.to_ascii_lowercase();

        if looks_like_color_value(&val)
            || nl.contains("color")
            || nl.contains("accent")
            || nl.contains("primary")
            || nl.contains("brand")
            || nl.contains("surface")
            || nl.contains("ink")
            || nl.contains("bg")
            || nl.contains("line")
            || nl.contains("border")
        {
            if val.starts_with("var(") && !colors.contains_key(&name) && !looks_like_color_value(&val) {
                // Keep var-based aliases only if semantic
                if !nl.contains("color") && !nl.contains("accent") && !nl.contains("bg") && !nl.contains("surface") && !nl.contains("ink") {
                    return;
                }
            }
            let entry = colors.entry(name.clone()).or_insert_with(|| ColorToken {
                name: name.clone(),
                value: String::new(),
                dark_value: String::new(),
                role: infer_color_role(&name).to_string(),
                source: rel.to_string(),
            });
            if in_dark {
                if entry.dark_value.is_empty() {
                    entry.dark_value = val;
                }
            } else if entry.value.is_empty() || in_light {
                entry.value = val;
            }
            return;
        }

        if nl.contains("font") || nl.contains("mono") || nl.contains("sans") || nl.contains("serif") {
            fonts.entry(name.clone()).or_insert_with(|| TokenEntry {
                name,
                value: val,
                source: rel.to_string(),
            });
        } else if nl.starts_with("--r-") || nl.contains("radius") || nl.contains("round") {
            radii.entry(name.clone()).or_insert_with(|| TokenEntry {
                name,
                value: val,
                source: rel.to_string(),
            });
        } else if nl.contains("shadow") || nl.contains("elev") {
            shadows.entry(name.clone()).or_insert_with(|| TokenEntry {
                name,
                value: val,
                source: rel.to_string(),
            });
        } else if nl.contains("ease") || nl.contains("dur") || nl.starts_with("--t-") || nl.contains("motion") || nl.contains("anim") {
            motion.entry(name.clone()).or_insert_with(|| TokenEntry {
                name,
                value: val,
                source: rel.to_string(),
            });
        } else if nl.contains("space") || nl.contains("gap") || nl.contains("pad") || nl.contains("gutter") || nl.contains("sidebar") || nl.contains("topbar") {
            spacing.entry(name.clone()).or_insert_with(|| TokenEntry {
                name,
                value: val,
                source: rel.to_string(),
            });
        }
    };

    for ch in clean.chars() {
        match ch {
            '{' => {
                let sel = header.trim().to_string();
                header.clear();
                stmt.clear();
                stack.push(sel);
            }
            '}' => {
                if !stmt.trim().is_empty() {
                    let mut d = stmt.trim().to_string();
                    if !d.ends_with(';') {
                        d.push(';');
                    }
                    record_decl(&d, &stack);
                }
                stmt.clear();
                header.clear();
                stack.pop();
            }
            ';' => {
                stmt.push(';');
                record_decl(&stmt, &stack);
                stmt.clear();
                header.clear();
            }
            '\n' | '\r' => {
                header.push(' ');
                stmt.push(' ');
            }
            _ => {
                header.push(ch);
                stmt.push(ch);
            }
        }
    }

    // Also pick up primary font-family declarations if few `--font*` vars exist.
    for cap in font_family_re().captures_iter(&clean) {
        let fam = cap[1].trim();
        if fam.is_empty() || fam.starts_with("var(") || fam.eq_ignore_ascii_case("inherit") {
            continue;
        }
        let key = if fam.to_ascii_lowercase().contains("mono") || fam.to_ascii_lowercase().contains("code") || fam.to_ascii_lowercase().contains("consolas") {
            "font-family (mono)".to_string()
        } else {
            "font-family (body)".to_string()
        };
        fonts.entry(key.clone()).or_insert_with(|| TokenEntry {
            name: key,
            value: fam.to_string(),
            source: rel.to_string(),
        });
    }

    // Pick up named @keyframes as motion signals if motion tokens are sparse.
    let mut kf_names: BTreeSet<String> = BTreeSet::new();
    for cap in keyframes_re().captures_iter(&clean) {
        kf_names.insert(cap[1].to_string());
    }
    if !kf_names.is_empty() && motion.len() < 12 {
        let list: Vec<String> = kf_names.into_iter().take(10).collect();
        motion.entry("@keyframes".into()).or_insert_with(|| TokenEntry {
            name: "@keyframes".into(),
            value: list.join(", "),
            source: rel.to_string(),
        });
    }
}

fn detect_stack_from_package_json(path: &Path, stack: &mut BTreeSet<String>) {
    let Ok(raw) = std::fs::read_to_string(path) else { return };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else { return };
    let mut deps: BTreeMap<String, String> = BTreeMap::new();
    for field in ["dependencies", "devDependencies", "peerDependencies"] {
        if let Some(obj) = v.get(field).and_then(|x| x.as_object()) {
            for (k, ver) in obj {
                deps.insert(k.to_ascii_lowercase(), ver.as_str().unwrap_or("").to_string());
            }
        }
    }
    let has = |name: &str| deps.contains_key(name);
    if has("nuxt") {
        stack.insert("Nuxt".into());
    }
    if has("vue") {
        stack.insert("Vue".into());
    }
    if has("next") {
        stack.insert("Next.js".into());
    }
    if has("react") {
        stack.insert("React".into());
    }
    if has("@sveltejs/kit") {
        stack.insert("SvelteKit".into());
    } else if has("svelte") {
        stack.insert("Svelte".into());
    }
    if has("solid-js") {
        stack.insert("SolidJS".into());
    }
    if has("astro") {
        stack.insert("Astro".into());
    }
    if has("@angular/core") {
        stack.insert("Angular".into());
    }
    if let Some(tw) = deps.get("tailwindcss") {
        if tw.contains("4.") || tw.starts_with("^4") || tw.starts_with("~4") {
            stack.insert("Tailwind CSS v4".into());
        } else {
            stack.insert("Tailwind CSS".into());
        }
    }
    if has("unocss") {
        stack.insert("UnoCSS".into());
    }
    if has("sass") || has("sass-embedded") {
        stack.insert("SCSS / Sass".into());
    }
    if has("styled-components") {
        stack.insert("styled-components".into());
    }
    if has("@emotion/react") {
        stack.insert("Emotion".into());
    }
    if has("radix-vue") || has("reka-ui") || deps.keys().any(|k| k.starts_with("@radix-ui/")) {
        stack.insert("Radix UI".into());
    }
    if has("@headlessui/vue") || has("@headlessui/react") {
        stack.insert("Headless UI".into());
    }
    if has("@mui/material") {
        stack.insert("MUI".into());
    }
    if has("@chakra-ui/react") {
        stack.insert("Chakra UI".into());
    }
    if has("daisyui") {
        stack.insert("DaisyUI".into());
    }
    if has("lucide-vue-next") || has("lucide-react") || has("lucide") {
        stack.insert("Lucide Icons".into());
    }
    if has("@tauri-apps/api") {
        stack.insert("Tauri".into());
    }
    if has("electron") {
        stack.insert("Electron".into());
    }
}

fn is_dark_hex(hex: &str) -> Option<bool> {
    let h = hex.trim().strip_prefix('#')?;
    let (r, g, b) = if h.len() == 3 {
        let mut ch = h.chars();
        let d = |c: char| u8::from_str_radix(&format!("{}{}", c, c), 16).ok();
        (d(ch.next()?)?, d(ch.next()?)?, d(ch.next()?)?)
    } else if h.len() >= 6 {
        (
            u8::from_str_radix(&h[0..2], 16).ok()?,
            u8::from_str_radix(&h[2..4], 16).ok()?,
            u8::from_str_radix(&h[4..6], 16).ok()?,
        )
    } else {
        return None;
    };
    let lum = 0.2126 * (r as f64) + 0.7152 * (g as f64) + 0.0722 * (b as f64);
    Some(lum < 110.0)
}

/// Scan a project directory on disk to learn its live style system.
pub fn scan_project(root: &Path) -> StyleSystem {
    let mut stack: BTreeSet<String> = BTreeSet::new();
    let mut token_sources: BTreeSet<String> = BTreeSet::new();
    let mut colors_map: BTreeMap<String, ColorToken> = BTreeMap::new();
    let mut fonts_map: BTreeMap<String, TokenEntry> = BTreeMap::new();
    let mut radii_map: BTreeMap<String, TokenEntry> = BTreeMap::new();
    let mut spacing_map: BTreeMap<String, TokenEntry> = BTreeMap::new();
    let mut shadows_map: BTreeMap<String, TokenEntry> = BTreeMap::new();
    let mut motion_map: BTreeMap<String, TokenEntry> = BTreeMap::new();
    let mut components: Vec<ComponentEntry> = vec![];
    let mut hex_counts: HashMap<String, usize> = HashMap::new();
    let mut saw_dark = false;
    let mut saw_light = false;
    let mut product_signals = 0usize;
    let mut brand_signals = 0usize;

    // Inspect root & common sub-package manifests first.
    for cand in ["package.json", "ui/package.json", "web/package.json", "frontend/package.json", "app/package.json"] {
        let p = root.join(cand);
        if p.is_file() {
            detect_stack_from_package_json(&p, &mut stack);
        }
    }
    if root.join("components.json").is_file() || root.join("ui/components.json").is_file() {
        stack.insert("shadcn/ui".into());
    }

    let mut walker = WalkBuilder::new(root);
    walker
        .max_depth(Some(7))
        .hidden(false)
        .git_ignore(true)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) && should_skip_dir(&name) {
                return false;
            }
            true
        });

    let mut scanned_files = 0usize;
    for entry in walker.build().flatten() {
        if scanned_files >= 550 {
            break;
        }
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        let rel = rel_unix(root, path);
        let lower_rel = rel.to_ascii_lowercase();
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();

        if fname.ends_with(".min.css") || fname.ends_with(".min.js") || fname.ends_with(".d.ts") {
            continue;
        }

        // Track reusable UI components under `components/`.
        if (lower_rel.contains("/components/") || lower_rel.starts_with("components/"))
            && matches!(ext.as_str(), "vue" | "tsx" | "jsx" | "svelte")
            && !lower_rel.contains(".test.")
            && !lower_rel.contains(".spec.")
            && !lower_rel.contains(".stories.")
            && components.len() < 45
        {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if stem != "index" {
                    components.push(ComponentEntry {
                        name: stem.to_string(),
                        path: rel.clone(),
                    });
                }
            }
        }

        // Register clues from file/route names.
        if lower_rel.contains("workspace")
            || lower_rel.contains("dashboard")
            || lower_rel.contains("settings")
            || lower_rel.contains("sidebar")
            || lower_rel.contains("topbar")
            || lower_rel.contains("admin")
        {
            product_signals += 1;
        }
        if lower_rel.contains("landing")
            || lower_rel.contains("marketing")
            || lower_rel.contains("pricing")
            || lower_rel.contains("blog")
            || lower_rel.contains("hero")
        {
            brand_signals += 1;
        }

        let is_tailwind_cfg = fname.starts_with("tailwind.config.");
        let is_style_file = matches!(ext.as_str(), "css" | "scss" | "sass" | "less" | "pcss");
        let is_ui_sfc = matches!(ext.as_str(), "vue" | "svelte" | "astro");
        if !is_style_file && !is_ui_sfc && !is_tailwind_cfg {
            continue;
        }

        let Ok(meta) = std::fs::metadata(path) else { continue };
        if meta.len() > 260_000 {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(path) else { continue };
        scanned_files += 1;

        if is_tailwind_cfg {
            token_sources.insert(rel.clone());
            for cap in tw_color_re().captures_iter(&content) {
                let k = format!("tw.{}", &cap[1]);
                let v = cap[2].to_string();
                colors_map.entry(k.clone()).or_insert_with(|| ColorToken {
                    name: k.clone(),
                    value: v,
                    dark_value: String::new(),
                    role: infer_color_role(&k).to_string(),
                    source: rel.clone(),
                });
            }
            continue;
        }

        let css = extract_style_blocks(&content, &ext);
        if css.is_empty() {
            continue;
        }

        // Prioritize pure CSS/SCSS files & main style sheets; also scan SFC `<style>` for :root vars and palette frequencies.
        if is_style_file || css.contains(":root") || css.contains("@theme") {
            scan_css_tokens(
                &css,
                &rel,
                &mut colors_map,
                &mut fonts_map,
                &mut radii_map,
                &mut spacing_map,
                &mut shadows_map,
                &mut motion_map,
                &mut saw_dark,
                &mut saw_light,
                &mut token_sources,
            );
        }

        // Track raw hex color frequencies as fallback for non-tokenized repos.
        for m in hex_color_re().find_iter(&css) {
            let h = m.as_str().to_ascii_lowercase();
            *hex_counts.entry(h).or_insert(0) += 1;
        }
    }

    if !colors_map.is_empty() && token_sources.iter().any(|s| s.ends_with(".css") || s.ends_with(".scss")) {
        stack.insert("CSS Custom Properties".into());
    }

    // Fallback palette when a project has few CSS variables.
    if colors_map.len() < 4 && !hex_counts.is_empty() {
        let mut ranked: Vec<(String, usize)> = hex_counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (idx, (hex, _)) in ranked.into_iter().take(12).enumerate() {
            let name = format!("palette-{}", idx + 1);
            colors_map.insert(
                name.clone(),
                ColorToken {
                    name,
                    value: hex,
                    dark_value: String::new(),
                    role: "palette".into(),
                    source: "inferred".into(),
                },
            );
        }
    }

    let mut colors: Vec<ColorToken> = colors_map
        .into_values()
        .filter(|c| !c.value.is_empty() || !c.dark_value.is_empty())
        .collect();
    colors.sort_by(|a, b| {
        role_order(&a.role)
            .cmp(&role_order(&b.role))
            .then_with(|| a.name.cmp(&b.name))
    });
    colors.truncate(48);

    // Infer theme mode from explicit dark/light blocks or surface luminance.
    let theme_mode = if saw_dark && saw_light {
        "adaptive".to_string()
    } else if saw_dark && colors.iter().any(|c| !c.value.is_empty() && !c.dark_value.is_empty()) {
        "adaptive".to_string()
    } else {
        let surface_hex = colors
            .iter()
            .find(|c| c.role == "surface" && c.value.starts_with('#'))
            .map(|c| c.value.as_str());
        match surface_hex.and_then(is_dark_hex) {
            Some(true) => "dark".into(),
            Some(false) => {
                if saw_dark {
                    "adaptive".into()
                } else {
                    "light".into()
                }
            }
            None => {
                if saw_dark {
                    "dark".into()
                } else {
                    "light".into()
                }
            }
        }
    };

    let register = if stack.contains("Tauri") || stack.contains("Electron") || product_signals >= brand_signals {
        "product".to_string()
    } else {
        "brand".to_string()
    };

    components.sort_by(|a, b| a.name.cmp(&b.name));

    StyleSystem {
        register: register.clone(),
        theme_mode,
        stack: stack.into_iter().collect(),
        token_sources: token_sources.into_iter().take(12).collect(),
        colors,
        fonts: fonts_map.into_values().take(12).collect(),
        radii: radii_map.into_values().take(12).collect(),
        spacing: spacing_map.into_values().take(14).collect(),
        shadows: shadows_map.into_values().take(10).collect(),
        motion: motion_map.into_values().take(12).collect(),
        components,
        principles: default_principles(&register),
        bans: default_bans(),
        notes: String::new(),
        scanned_at: now_ms(),
    }
}

/// Render a `StyleSystem` to clean, human-editable `DESIGN.md`.
pub fn render_markdown(project_name: &str, ds: &StyleSystem) -> String {
    let mut out = String::new();
    let title = if project_name.trim().is_empty() {
        "Design System".to_string()
    } else {
        format!("{} — Design System", project_name.trim())
    };
    out.push_str(&format!("# {}\n\n", title));
    out.push_str(&format!(
        "- **Register:** `{}`\n- **Theme:** `{}`\n",
        if ds.register.is_empty() { "product" } else { &ds.register },
        if ds.theme_mode.is_empty() { "adaptive" } else { &ds.theme_mode }
    ));
    if !ds.stack.is_empty() {
        out.push_str(&format!("- **Stack:** {}\n", ds.stack.join(", ")));
    }
    if !ds.token_sources.is_empty() {
        out.push_str(&format!(
            "- **Token sources:** {}\n",
            ds.token_sources.iter().map(|s| format!("`{}`", s)).collect::<Vec<_>>().join(", ")
        ));
    }
    out.push('\n');

    out.push_str("## Color Tokens\n\n");
    if ds.colors.is_empty() {
        out.push_str("_No color tokens discovered yet. Add your palette tokens here or run `/craft learn`._\n\n");
    } else {
        out.push_str("| Token | Base / Light | Dark | Role |\n|---|---|---|---|\n");
        for c in &ds.colors {
            let base = if c.value.is_empty() { "—" } else { c.value.as_str() };
            let dark = if c.dark_value.is_empty() { "—" } else { c.dark_value.as_str() };
            let role = if c.role.is_empty() { "palette" } else { c.role.as_str() };
            out.push_str(&format!("| `{}` | `{}` | `{}` | {} |\n", c.name, base, dark, role));
        }
        out.push('\n');
    }

    out.push_str("## Typography\n\n");
    if ds.fonts.is_empty() {
        out.push_str("_Add primary UI, display, and monospace font stacks here._\n\n");
    } else {
        for f in &ds.fonts {
            out.push_str(&format!("- `{}`: `{}`\n", f.name, f.value));
        }
        out.push('\n');
    }

    if !ds.radii.is_empty() || !ds.spacing.is_empty() || !ds.shadows.is_empty() {
        out.push_str("## Radius, Spacing & Elevation\n\n");
        for r in &ds.radii {
            out.push_str(&format!("- **Radius** `{}`: `{}`\n", r.name, r.value));
        }
        for s in &ds.spacing {
            out.push_str(&format!("- **Spacing** `{}`: `{}`\n", s.name, s.value));
        }
        for sh in &ds.shadows {
            out.push_str(&format!("- **Shadow** `{}`: `{}`\n", sh.name, sh.value));
        }
        out.push('\n');
    }

    if !ds.motion.is_empty() {
        out.push_str("## Motion & Transitions\n\n");
        for m in &ds.motion {
            out.push_str(&format!("- `{}`: `{}`\n", m.name, m.value));
        }
        out.push('\n');
    }

    if !ds.components.is_empty() {
        out.push_str("## Reusable Components\n\n");
        for c in &ds.components {
            out.push_str(&format!("- `{}` (`{}`)\n", c.name, c.path));
        }
        out.push('\n');
    }

    out.push_str("## Design Principles\n\n");
    let principles = if ds.principles.is_empty() {
        default_principles(&ds.register)
    } else {
        ds.principles.clone()
    };
    for p in principles {
        out.push_str(&format!("- {}\n", p.trim()));
    }
    out.push('\n');

    out.push_str("## Anti-Patterns & Bans\n\n");
    let bans = if ds.bans.is_empty() { default_bans() } else { ds.bans.clone() };
    for b in bans {
        out.push_str(&format!("- {}\n", b.trim()));
    }
    out.push('\n');

    out.push_str("## Custom Guidelines & Notes\n\n");
    if ds.notes.trim().is_empty() {
        out.push_str("<!-- Add brand tone, component rules, or project-specific visual notes below. Preserved across rescans. -->\n");
    } else {
        out.push_str(ds.notes.trim());
        out.push('\n');
    }

    out
}

fn clean_md_cell(s: &str) -> String {
    let t = s.trim().trim_matches('`').trim();
    if t == "—" || t == "-" || t == "N/A" {
        String::new()
    } else {
        t.to_string()
    }
}

/// Parse an editable `DESIGN.md` (Keystone-generated or hand-edited) back into a `StyleSystem`.
pub fn parse_markdown(md: &str) -> StyleSystem {
    let mut ds = StyleSystem {
        register: "product".into(),
        theme_mode: "adaptive".into(),
        ..Default::default()
    };
    let mut section = String::new();
    let mut notes_lines: Vec<String> = vec![];

    for raw_line in md.lines() {
        let line = raw_line.trim();
        if let Some(h) = line.strip_prefix("## ") {
            section = h.trim().to_ascii_lowercase();
            continue;
        }
        if section.is_empty() {
            if let Some(rest) = line.strip_prefix("- **Register:**") {
                let v = clean_md_cell(rest).to_ascii_lowercase();
                if !v.is_empty() {
                    ds.register = v;
                }
            } else if let Some(rest) = line.strip_prefix("- **Theme:**") {
                let v = clean_md_cell(rest).to_ascii_lowercase();
                if !v.is_empty() {
                    ds.theme_mode = v;
                }
            } else if let Some(rest) = line.strip_prefix("- **Stack:**") {
                ds.stack = rest
                    .split(',')
                    .map(|x| x.trim().trim_matches('`').to_string())
                    .filter(|x| !x.is_empty())
                    .collect();
            } else if let Some(rest) = line.strip_prefix("- **Token sources:**") {
                ds.token_sources = rest
                    .split(',')
                    .map(|x| x.trim().trim_matches('`').to_string())
                    .filter(|x| !x.is_empty())
                    .collect();
            }
            continue;
        }

        if section.contains("color") {
            if line.starts_with('|') && line.ends_with('|') {
                let cols: Vec<&str> = line.trim_matches('|').split('|').collect();
                if cols.len() >= 2 {
                    let c0 = clean_md_cell(cols[0]);
                    if c0.is_empty() || c0.eq_ignore_ascii_case("token") || c0.chars().all(|c| c == '-' || c == ':') {
                        continue;
                    }
                    let val = clean_md_cell(cols[1]);
                    let dark = cols.get(2).map(|x| clean_md_cell(x)).unwrap_or_default();
                    let role = cols
                        .get(3)
                        .map(|x| clean_md_cell(x))
                        .filter(|x| !x.is_empty())
                        .unwrap_or_else(|| infer_color_role(&c0).to_string());
                    ds.colors.push(ColorToken {
                        name: c0,
                        value: val,
                        dark_value: dark,
                        role,
                        source: "DESIGN.md".into(),
                    });
                }
            } else if let Some(item) = line.strip_prefix("- ") {
                if let Some((k, v)) = item.split_once(':') {
                    let name = clean_md_cell(k);
                    let val = clean_md_cell(v);
                    if !name.is_empty() && !val.is_empty() {
                        ds.colors.push(ColorToken {
                            role: infer_color_role(&name).to_string(),
                            name,
                            value: val,
                            dark_value: String::new(),
                            source: "DESIGN.md".into(),
                        });
                    }
                }
            }
        } else if section.contains("typography") || section.contains("font") {
            if let Some(item) = line.strip_prefix("- ") {
                if let Some((k, v)) = item.split_once(':') {
                    let name = clean_md_cell(k);
                    let val = clean_md_cell(v);
                    if !name.is_empty() && !val.is_empty() {
                        ds.fonts.push(TokenEntry {
                            name,
                            value: val,
                            source: "DESIGN.md".into(),
                        });
                    }
                }
            }
        } else if section.contains("radius") || section.contains("spacing") || section.contains("elevation") {
            if let Some(item) = line.strip_prefix("- ") {
                if let Some(rest) = item.strip_prefix("**Radius**") {
                    if let Some((k, v)) = rest.split_once(':') {
                        ds.radii.push(TokenEntry { name: clean_md_cell(k), value: clean_md_cell(v), source: "DESIGN.md".into() });
                    }
                } else if let Some(rest) = item.strip_prefix("**Spacing**") {
                    if let Some((k, v)) = rest.split_once(':') {
                        ds.spacing.push(TokenEntry { name: clean_md_cell(k), value: clean_md_cell(v), source: "DESIGN.md".into() });
                    }
                } else if let Some(rest) = item.strip_prefix("**Shadow**") {
                    if let Some((k, v)) = rest.split_once(':') {
                        ds.shadows.push(TokenEntry { name: clean_md_cell(k), value: clean_md_cell(v), source: "DESIGN.md".into() });
                    }
                }
            }
        } else if section.contains("motion") || section.contains("transition") {
            if let Some(item) = line.strip_prefix("- ") {
                if let Some((k, v)) = item.split_once(':') {
                    ds.motion.push(TokenEntry {
                        name: clean_md_cell(k),
                        value: clean_md_cell(v),
                        source: "DESIGN.md".into(),
                    });
                }
            }
        } else if section.contains("component") {
            if let Some(item) = line.strip_prefix("- ") {
                if let Some((left, right)) = item.split_once('(') {
                    let name = clean_md_cell(left);
                    let path = clean_md_cell(right.trim_end_matches(')'));
                    if !name.is_empty() {
                        ds.components.push(ComponentEntry { name, path });
                    }
                } else {
                    let name = clean_md_cell(item);
                    if !name.is_empty() {
                        ds.components.push(ComponentEntry { name, path: String::new() });
                    }
                }
            }
        } else if section.contains("principle") {
            if let Some(item) = line.strip_prefix("- ") {
                let t = item.trim();
                if !t.is_empty() {
                    ds.principles.push(t.to_string());
                }
            }
        } else if section.contains("anti-pattern") || section.contains("ban") {
            if let Some(item) = line.strip_prefix("- ") {
                let t = item.trim();
                if !t.is_empty() {
                    ds.bans.push(t.to_string());
                }
            }
        } else if section.contains("custom") || section.contains("notes") {
            if !line.starts_with("<!--") {
                notes_lines.push(raw_line.to_string());
            }
        }
    }

    ds.notes = notes_lines.join("\n").trim().to_string();
    ds
}

/// Merge freshly scanned codebase tokens with an existing user-edited `StyleSystem`,
/// preserving custom register/theme choices, principles, bans, and notes.
pub fn merge_scan_with_existing(mut scanned: StyleSystem, existing: &StyleSystem) -> StyleSystem {
    if !existing.register.is_empty() {
        scanned.register = existing.register.clone();
    }
    if !existing.principles.is_empty() {
        scanned.principles = existing.principles.clone();
    }
    if !existing.bans.is_empty() {
        scanned.bans = existing.bans.clone();
    }
    if !existing.notes.trim().is_empty() {
        scanned.notes = existing.notes.clone();
    }
    scanned
}

/// Load a project's editable `DESIGN.md` if present, otherwise return a live preview scan (without writing disk).
pub fn inspect_project(root: &Path, project_name: &str) -> Value {
    let product_path = find_product_doc(root);
    if let Some(rel) = find_design_doc(root) {
        let markdown = std::fs::read_to_string(root.join(&rel)).unwrap_or_default();
        let parsed = parse_markdown(&markdown);
        json!({
            "exists": true,
            "path": rel,
            "product_path": product_path,
            "markdown": markdown,
            "parsed": parsed,
        })
    } else {
        let preview = scan_project(root);
        let markdown = render_markdown(project_name, &preview);
        json!({
            "exists": false,
            "path": "DESIGN.md",
            "product_path": product_path,
            "markdown": markdown,
            "parsed": preview,
        })
    }
}

/// Scan the project codebase and optionally save/merge into `DESIGN.md` (or custom relative path).
pub fn scan_and_optionally_save(
    root: &Path,
    project_name: &str,
    save: bool,
    target_rel: Option<&str>,
) -> Result<Value, String> {
    let scanned = scan_project(root);
    let existing_rel = find_design_doc(root);
    let merged = if let Some(ref rel) = existing_rel {
        if let Ok(raw) = std::fs::read_to_string(root.join(rel)) {
            merge_scan_with_existing(scanned, &parse_markdown(&raw))
        } else {
            scanned
        }
    } else {
        scanned
    };
    let rel = target_rel
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(existing_rel)
        .unwrap_or_else(|| "DESIGN.md".to_string());
    let safe_path = resolve_design_path(root, &rel)?;
    let markdown = render_markdown(project_name, &merged);
    if save {
        if let Some(parent) = safe_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&safe_path, &markdown).map_err(|e| e.to_string())?;
    }
    Ok(json!({
        "exists": save || safe_path.is_file(),
        "saved": save,
        "path": rel,
        "product_path": find_product_doc(root),
        "markdown": markdown,
        "parsed": merged,
    }))
}

fn resolve_design_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let norm = rel.trim().replace('\\', "/");
    if norm.is_empty() || norm.starts_with('/') || norm.contains("..") || norm.contains(':') {
        return Err("Style system path must be a safe repo-relative markdown path (e.g. DESIGN.md or .keystone/DESIGN.md).".into());
    }
    if !norm.to_ascii_lowercase().ends_with(".md") {
        return Err("Style system file must end in .md".into());
    }
    Ok(root.join(norm))
}

/// Save user-edited Markdown (or a structured `StyleSystem` payload rendered to Markdown).
pub fn save_project(
    root: &Path,
    project_name: &str,
    markdown: Option<&str>,
    structured: Option<&StyleSystem>,
    target_rel: Option<&str>,
) -> Result<Value, String> {
    let rel = target_rel
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| find_design_doc(root))
        .unwrap_or_else(|| "DESIGN.md".to_string());
    let abs = resolve_design_path(root, &rel)?;
    let body = if let Some(ds) = structured {
        render_markdown(project_name, ds)
    } else if let Some(md) = markdown {
        if md.trim().is_empty() {
            return Err("DESIGN.md content cannot be empty.".into());
        }
        md.to_string()
    } else {
        return Err("Provide either markdown or structured style system fields to save.".into());
    };
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&abs, &body).map_err(|e| e.to_string())?;
    let parsed = parse_markdown(&body);
    Ok(json!({
        "exists": true,
        "saved": true,
        "path": rel,
        "product_path": find_product_doc(root),
        "markdown": body,
        "parsed": parsed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::new_id;

    #[test]
    fn scans_css_tokens_light_dark_stack_and_components_and_preserves_edits() {
        let dir = std::env::temp_dir().join(format!("keystone-ds-{}", new_id("t")));
        std::fs::create_dir_all(dir.join("src/components")).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"dependencies":{"vue":"^3.5.0","lucide-vue-next":"^0.400.0"},"devDependencies":{"tailwindcss":"^4.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("src/styles.css"),
            r#"
            :root {
              --page: #f7f6f3;
              --ink: #1a1918;
              --accent: #e05a2b;
              --line: #e4e2dc;
              --font-sans: "Inter", system-ui, sans-serif;
              --r-md: 8px;
              --ease-out: cubic-bezier(0.16, 1, 0.3, 1);
            }
            @media (prefers-color-scheme: dark) {
              :root {
                --page: #131312;
                --ink: #efeee9;
                --accent: #ff6a33;
              }
            }
            "#,
        )
        .unwrap();
        std::fs::write(dir.join("src/components/ActionCard.vue"), "<template><div/></template>").unwrap();
        std::fs::write(dir.join("src/components/WorkspaceSidebar.vue"), "<template><aside/></template>").unwrap();

        let scanned = scan_project(&dir);
        assert_eq!(scanned.register, "product");
        assert_eq!(scanned.theme_mode, "adaptive");
        assert!(scanned.stack.contains(&"Vue".to_string()));
        assert!(scanned.stack.contains(&"Tailwind CSS v4".to_string()));
        assert!(scanned.stack.contains(&"Lucide Icons".to_string()));

        let accent = scanned.colors.iter().find(|c| c.name == "--accent").expect("accent token");
        assert_eq!(accent.value, "#e05a2b");
        assert_eq!(accent.dark_value, "#ff6a33");
        assert_eq!(accent.role, "accent");
        assert!(scanned.fonts.iter().any(|f| f.name == "--font-sans"));
        assert!(scanned.radii.iter().any(|r| r.name == "--r-md"));
        assert!(scanned.motion.iter().any(|m| m.name == "--ease-out"));
        assert!(scanned.components.iter().any(|c| c.name == "ActionCard"));

        // Save, add custom user notes/principles, rescan, and verify custom sections survive.
        let mut edited = scanned.clone();
        edited.notes = "Always keep toolbar icons monochrome except active states.".into();
        edited.principles = vec!["Custom user principle #1.".into()];
        save_project(&dir, "DemoApp", None, Some(&edited), None).unwrap();

        let rescanned = scan_and_optionally_save(&dir, "DemoApp", true, None).unwrap();
        let md = rescanned["markdown"].as_str().unwrap();
        assert!(md.contains("Always keep toolbar icons monochrome except active states."));
        assert!(md.contains("Custom user principle #1."));
        assert!(md.contains("--accent"));

        let parsed_back = parse_markdown(md);
        assert_eq!(parsed_back.notes, "Always keep toolbar icons monochrome except active states.");
        assert_eq!(parsed_back.principles, vec!["Custom user principle #1.".to_string()]);
        assert!(parsed_back.colors.iter().any(|c| c.name == "--accent" && c.dark_value == "#ff6a33"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
