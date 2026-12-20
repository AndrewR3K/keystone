//! Sliced reader: a cheap symbol outline for a source file, and reads of one symbol or line range.
//! An outline costs a few hundred tokens; the agent then reads the 40 lines it needs instead of
//! the 1,200-line file. Regex-based on purpose: fast, dependency-free, good enough to navigate.

use regex::Regex;
use serde::Serialize;
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize)]
pub struct Symbol {
    pub name: String,
    pub kind: String,
    /// 1-based, inclusive.
    pub start: usize,
    pub end: usize,
    pub indent: usize,
}

struct Lang {
    re: Regex,
}

fn lang_for(ext: &str) -> Option<&'static Lang> {
    static RS: OnceLock<Lang> = OnceLock::new();
    static PY: OnceLock<Lang> = OnceLock::new();
    static JS: OnceLock<Lang> = OnceLock::new();
    static GO: OnceLock<Lang> = OnceLock::new();
    static SQL: OnceLock<Lang> = OnceLock::new();
    static MD: OnceLock<Lang> = OnceLock::new();
    static JAVA: OnceLock<Lang> = OnceLock::new();
    let mk = |p: &str| Lang { re: Regex::new(p).unwrap() };
    match ext {
        "rs" => Some(RS.get_or_init(|| {
            mk(r"^(?P<i>\s*)(?:pub(?:\([^)]*\))?\s+)?(?:async\s+|unsafe\s+|const\s+|extern\s+(?:\x22[^\x22]*\x22\s+)?)*(?P<k>fn|struct|enum|trait|impl|mod|type|macro_rules!)\s+(?P<n>[A-Za-z_][\w:<>, ']*)")
        })),
        "py" | "pyi" => Some(PY.get_or_init(|| mk(r"^(?P<i>\s*)(?:async\s+)?(?P<k>def|class)\s+(?P<n>\w+)"))),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => Some(JS.get_or_init(|| {
            mk(r"^(?P<i>\s*)(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(?P<k>function\*?|class|interface|type|enum|const|let|var)\s+(?P<n>[A-Za-z_$][\w$]*)")
        })),
        "go" => Some(GO.get_or_init(|| mk(r"^(?P<i>)(?P<k>func|type)\s+(?:\([^)]*\)\s*)?(?P<n>\w+)"))),
        "sql" => Some(SQL.get_or_init(|| {
            mk(r"(?i)^(?P<i>\s*)create\s+(?:or\s+(?:replace|alter)\s+)?(?:unique\s+|materialized\s+|temp(?:orary)?\s+)?(?P<k>table|view|function|procedure|proc|index|trigger|type|schema)\s+(?:if\s+not\s+exists\s+)?(?P<n>[\w.\[\]\x22`]+)")
        })),
        "md" | "mdx" => Some(MD.get_or_init(|| mk(r"^(?P<i>)(?P<k>#{1,4})\s+(?P<n>.+?)\s*$"))),
        "java" | "kt" | "cs" | "php" | "swift" => Some(JAVA.get_or_init(|| {
            mk(r"^(?P<i>\s*)(?:(?:public|private|protected|internal|static|final|abstract|sealed|open|override|async|suspend|data)\s+)*(?P<k>class|interface|enum|record|struct|fun|func|function|namespace)\s+(?P<n>\w+)")
        })),
        _ => None,
    }
}

fn indent_of(s: &str) -> usize {
    s.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

pub fn outline_text(ext: &str, text: &str) -> Vec<Symbol> {
    let lines: Vec<&str> = text.lines().collect();
    let mut syms: Vec<Symbol> = vec![];
    // Vue / Svelte single-file components: the top-level blocks are the first-class slices.
    if ext == "vue" || ext == "svelte" {
        let mut open: Option<(String, usize)> = None;
        for (i, l) in lines.iter().enumerate() {
            for tag in ["script", "template", "style"] {
                if open.is_none() && l.starts_with(&format!("<{}", tag)) {
                    let label = if l.contains("setup") { format!("<{} setup>", tag) } else { format!("<{}>", tag) };
                    open = Some((label, i + 1));
                } else if let Some((label, start)) = open.clone() {
                    if l.starts_with(&format!("</{}>", tag)) && label.starts_with(&format!("<{}", tag)) {
                        syms.push(Symbol { name: label, kind: "block".into(), start, end: i + 1, indent: 0 });
                        open = None;
                    }
                }
            }
        }
    }
    let Some(lang) = lang_for(ext) else { return syms };
    let mut found: Vec<Symbol> = vec![];
    let mut in_fence = false;
    for (i, l) in lines.iter().enumerate() {
        if ext == "md" || ext == "mdx" {
            if l.trim_start().starts_with("```") {
                in_fence = !in_fence;
            }
            if in_fence {
                continue;
            }
        }
        if let Some(c) = lang.re.captures(l) {
            let indent = indent_of(c.name("i").map(|m| m.as_str()).unwrap_or(""));
            let kind = c.name("k").map(|m| m.as_str()).unwrap_or("").to_string();
            // Locals inside function bodies aren't navigation targets.
            if matches!(kind.as_str(), "const" | "let" | "var") && indent > 2 {
                continue;
            }
            let (kind, indent) = if kind.starts_with('#') { ("heading".to_string(), kind.len() - 1) } else { (kind, indent) };
            let name = c.name("n").map(|m| m.as_str()).unwrap_or("").trim().trim_end_matches(['{', '(', ':', '<']).trim().to_string();
            found.push(Symbol { name, kind, start: i + 1, end: lines.len(), indent });
        }
    }
    // A symbol ends where the next symbol at the same or shallower indent begins.
    for i in 0..found.len() {
        let mut end = lines.len();
        for j in (i + 1)..found.len() {
            if found[j].indent <= found[i].indent {
                end = found[j].start - 1;
                break;
            }
        }
        while end > found[i].start && lines.get(end - 1).map(|l| l.trim().is_empty()).unwrap_or(false) {
            end -= 1;
        }
        found[i].end = end;
    }
    syms.extend(found);
    syms.sort_by_key(|s| s.start);
    syms
}

fn ext_of(path: &str) -> String {
    path.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

pub fn outline_file(path: &str) -> Result<(Vec<Symbol>, usize), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("Can't read {}: {}", path, e))?;
    let total = text.lines().count();
    Ok((outline_text(&ext_of(path), &text), total))
}

/// Compact outline, one symbol per line: `  12-48  fn parse_claude`.
pub fn render_outline(path: &str) -> Result<String, String> {
    let (syms, total) = outline_file(path)?;
    let mut out = format!("{}: {} lines, {} symbols\n", path, total, syms.len());
    if syms.is_empty() {
        out.push_str("(no outline for this file type; read a line range instead)\n");
    }
    for s in syms {
        out.push_str(&format!("{:>5}-{:<5} {}{} {}\n", s.start, s.end, " ".repeat(s.indent.min(8)), s.kind, s.name));
    }
    Ok(out)
}

/// Lines `start..=end` (1-based) with line numbers. Capped so a bad range can't flood context.
pub fn read_lines(path: &str, start: usize, end: usize) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("Can't read {}: {}", path, e))?;
    let lines: Vec<&str> = text.lines().collect();
    let start = start.max(1);
    let end = end.min(lines.len()).min(start + 399);
    if start > lines.len() {
        return Err(format!("{} has only {} lines", path, lines.len()));
    }
    let mut out = String::new();
    for i in start..=end {
        out.push_str(&format!("{:>5}  {}\n", i, lines[i - 1]));
    }
    if end < lines.len() {
        out.push_str(&format!("… {} more lines (file has {})\n", lines.len() - end, lines.len()));
    }
    Ok(out)
}

pub fn read_symbol(path: &str, symbol: &str) -> Result<String, String> {
    let (syms, _) = outline_file(path)?;
    let want = symbol.trim().to_lowercase();
    let hit = syms
        .iter()
        .find(|s| s.name.to_lowercase() == want)
        .or_else(|| syms.iter().find(|s| s.name.to_lowercase().contains(&want)))
        .ok_or_else(|| {
            let names: Vec<String> = syms.iter().take(40).map(|s| s.name.clone()).collect();
            format!("No symbol named '{}' in {}. Available: {}", symbol, path, names.join(", "))
        })?;
    read_lines(path, hit.start, hit.end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_outline() {
        let src = "import os\n\nclass Loader:\n    def load(self):\n        x = 1\n        return x\n\n    def save(self):\n        pass\n\ndef main():\n    Loader().load()\n";
        let s = outline_text("py", src);
        let names: Vec<_> = s.iter().map(|x| (x.name.as_str(), x.start, x.end)).collect();
        assert_eq!(names, vec![("Loader", 3, 9), ("load", 4, 6), ("save", 8, 9), ("main", 11, 12)]);
    }

    #[test]
    fn vue_blocks_and_script_symbols() {
        let src = "<script setup lang=\"ts\">\nconst count = ref(0)\nfunction inc() {\n  count.value++\n}\n</script>\n\n<template>\n  <button @click=\"inc\">{{ count }}</button>\n</template>\n\n<style scoped>\nbutton { color: red }\n</style>\n";
        let s = outline_text("vue", src);
        assert!(s.iter().any(|x| x.name == "<script setup>" && x.start == 1 && x.end == 6));
        assert!(s.iter().any(|x| x.name == "<template>" && x.start == 8 && x.end == 10));
        assert!(s.iter().any(|x| x.name == "inc" && x.start == 3));
    }

    #[test]
    fn sql_outline() {
        let src = "CREATE TABLE IF NOT EXISTS public.orders (\n  id int\n);\n\ncreate or replace view v_orders as select 1;\n";
        let s = outline_text("sql", src);
        assert_eq!(s[0].name, "public.orders");
        assert_eq!(s[1].kind.to_lowercase(), "view");
    }
}
