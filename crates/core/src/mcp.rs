//! Minimal MCP server over stdio (`keystone mcp`). Gives any MCP-capable agent — Claude Code,
//! Codex, Copilot agent mode, Gemini CLI — full native control over Keystone's side-by-side
//! in-app WebView2 browser (screenshots, console, network, trusted input, DOM inspection,
//! viewport emulation) plus shared memory and sliced file reads.
//!
//! Tool descriptions are kept crisp so schemas stay token-efficient.

use serde_json::{json, Value};
use std::io::{BufRead, Write};

use crate::{browser, computer, design_system, git, lighthouse, media, memory, outline, web, workstation, Engine};
use crate::store::MemoryInput;
use crate::util::now_ms;

fn mcp_tool_category(name: &str) -> &'static str {
    if name.starts_with("web_") {
        "web"
    } else if name.starts_with("browser_") || name == "lighthouse_audit" {
        "browser"
    } else if name.starts_with("image_") {
        "image"
    } else if name.starts_with("desktop_") {
        "desktop"
    } else if name.starts_with("memory_") {
        "memory"
    } else if name.starts_with("design_system_") {
        "design"
    } else if matches!(name, "file_outline" | "file_slice" | "project_map") {
        "code"
    } else if matches!(name, "skill_save" | "rule_save" | "hook_save") {
        "customize"
    } else if name.starts_with("automation_") {
        "automation"
    } else if name.starts_with("security_") {
        "security"
    } else {
        "other"
    }
}

fn is_eager_deferred_mcp_tool(name: &str) -> bool {
    matches!(name, "web_search" | "memory_search" | "memory_save" | "ask_user")
}

/// Search deferred Keystone MCP tool schemas by `select:a,b`, category, or keywords.
pub fn search_tools(query: &str, max_results: usize) -> Value {
    let all = match tools() {
        Value::Array(a) => a,
        _ => vec![],
    };
    let total_deferred = all
        .iter()
        .filter(|t| !is_eager_deferred_mcp_tool(t.get("name").and_then(|x| x.as_str()).unwrap_or("")))
        .count();
    let q = query.trim().to_ascii_lowercase();
    let cap = max_results.clamp(1, 12);

    let mut scored: Vec<(i32, &Value)> = vec![];
    if let Some(sel) = q.strip_prefix("select:") {
        let wanted: Vec<String> = sel
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for t in &all {
            let name = t.get("name").and_then(|x| x.as_str()).unwrap_or("").to_ascii_lowercase();
            if wanted.iter().any(|w| name == *w || name.ends_with(&format!("__{}", w))) {
                scored.push((100, t));
            }
        }
    } else {
        let tokens: Vec<&str> = q
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| s.len() >= 2)
            .collect();
        for t in &all {
            let name = t.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let name_l = name.to_ascii_lowercase();
            let desc_l = t.get("description").and_then(|x| x.as_str()).unwrap_or("").to_ascii_lowercase();
            let cat = mcp_tool_category(name);
            let mut score = 0i32;
            if tokens.is_empty() {
                if !is_eager_deferred_mcp_tool(name) {
                    score = 1;
                }
            } else {
                for tok in &tokens {
                    if name_l == *tok {
                        score += 20;
                    } else if name_l.contains(tok) {
                        score += 10;
                    }
                    if cat == *tok || (*tok == "computer" && cat == "desktop") || (*tok == "screenshot" && (cat == "browser" || cat == "desktop")) {
                        score += 8;
                    }
                    if desc_l.contains(tok) {
                        score += 3;
                    }
                }
            }
            if score > 0 {
                scored.push((score, t));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0));
    }

    let matched: Vec<Value> = scored
        .into_iter()
        .take(cap)
        .map(|(_, t)| {
            let name = t.get("name").and_then(|x| x.as_str()).unwrap_or("");
            json!({
                "name": name,
                "category": mcp_tool_category(name),
                "description": t.get("description").cloned().unwrap_or(Value::Null),
                "inputSchema": t.get("inputSchema").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();

    json!({
        "matched": matched.len(),
        "total_deferred": total_deferred,
        "hint": "Invoke any returned tool via `tool_call` with { \"name\": \"<tool_name>\", \"arguments\": { ... } } (or call it directly).",
        "tools": matched,
    })
}

/// Return either the full MCP catalog (for clients with native deferral like Claude Code)
/// or the ultra-lean 6-tool Deferred Gateway (`web_search`, `memory_search`, `memory_save`,
/// `ask_user`, `tool_search`, `tool_call`) saving ~6k prompt tokens per turn on Codex, Copilot, and Gemini.
pub fn tools_for_mode(deferred: bool) -> Value {
    if !deferred {
        return tools();
    }
    let all = match tools() {
        Value::Array(a) => a,
        _ => vec![],
    };
    let mut out: Vec<Value> = all
        .into_iter()
        .filter(|t| is_eager_deferred_mcp_tool(t.get("name").and_then(|x| x.as_str()).unwrap_or("")))
        .collect();
    out.push(json!({
        "name": "tool_search",
        "description": "Search full input schemas for 48 deferred Keystone tools on demand. Categories: browser (open, screenshot, click, type, read, console, network, eval, viewport, lighthouse, tabs, comments), desktop (screenshot, inspect, click_element, mouse, type, key, windows, launch, clipboard, wait), image (image_generate), web (web_fetch), memory (list, update, verify, delete), code (file_outline, file_slice, project_map), design (design_system_get/scan/save), customize (skill_save, rule_save, hook_save), automation (automation_list/create). Pass keywords, a category, or `select:tool_a,tool_b`.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Keywords, category (e.g. 'desktop', 'browser', 'image', 'design'), or 'select:browser_open,browser_screenshot'" },
                "max_results": { "type": "integer", "description": "Max schemas to return (1-12, default 6)" }
            },
            "required": ["query"]
        }
    }));
    out.push(json!({
        "name": "tool_call",
        "description": "Invoke any deferred Keystone tool discovered via `tool_search` by passing its exact `name` and `arguments` object.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Exact deferred Keystone tool name (e.g. 'browser_open', 'desktop_screenshot', 'image_generate')" },
                "arguments": { "type": "object", "description": "Arguments matching the tool's inputSchema from `tool_search`" }
            },
            "required": ["name"]
        }
    }));
    Value::Array(out)
}

fn tools() -> Value {
    let mut list: Vec<Value> = vec![];
    for chunk in [web_tools(), interaction_tools(), browser_and_image_tools(), desktop_tools(), core_tools()] {
        if let Value::Array(arr) = chunk {
            list.extend(arr);
        }
    }
    Value::Array(list)
}

fn interaction_tools() -> Value {
    json!([
        {
            "name": "ask_user",
            "description": "Ask the user 1–4 interactive clarifying questions inside Keystone (multiple-choice single/multi-select with optional descriptions + free-response 'Other', or pure free-response when `options` is omitted/empty). Blocks until the user submits or skips, then returns their exact answers so you can continue immediately.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Optional short card heading (e.g. 'Quick design choices')" },
                    "questions": {
                        "type": "array",
                        "description": "1 to 4 concise questions",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "Stable short key (e.g. 'storage', 'auth')" },
                                "header": { "type": "string", "description": "Short 1–3 word tab label (e.g. 'Storage', 'Layout')" },
                                "question": { "type": "string", "description": "Clear question text" },
                                "multi_select": { "type": "boolean", "description": "Allow selecting multiple options (default false)" },
                                "allow_other": { "type": "boolean", "description": "Include free-response 'Other' text input (default true)" },
                                "placeholder": { "type": "string", "description": "Optional placeholder for free-response input" },
                                "options": {
                                    "type": "array",
                                    "description": "Choice options (omit or leave empty for pure free-response). Put recommended option first with '(Recommended)' suffix.",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "label": { "type": "string" },
                                            "description": { "type": "string" }
                                        },
                                        "required": ["label"]
                                    }
                                }
                            },
                            "required": ["question"]
                        }
                    }
                },
                "required": ["questions"]
            }
        }
    ])
}

fn web_tools() -> Value {
    json!([
        {
            "name": "web_search",
            "description": "Secure, privacy-first web search across the public web. Blocks secret leaks, enforces configured domain allow/block lists, strips invisible prompt-injection characters, and returns clean titles, URLs, and snippets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query (max 500 chars; never include secrets or tokens)" },
                    "domains": { "type": "array", "items": { "type": "string" }, "description": "Optional domain allowlist for this query (e.g. [\"stardewvalleywiki.com\", \"docs.rs\"])" },
                    "max_results": { "type": "integer", "description": "Maximum results to return (1-15, default 6)" },
                    "freshness": { "type": "string", "enum": ["day", "week", "month", "year"], "description": "Optional recency filter" }
                },
                "required": ["query"]
            }
        },
        {
            "name": "web_fetch",
            "description": "Securely fetch and read a public HTTPS web page as clean sanitized text. Blocks SSRF, private/local IPs, cloud metadata endpoints, insecure HTTP (by default), and hidden prompt-injection DOM/Unicode payloads on every redirect hop.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Public https:// URL to read" },
                    "max_chars": { "type": "integer", "description": "Max characters of cleaned text to return (500-32000, default 12000)" }
                },
                "required": ["url"]
            }
        }
    ])
}

fn browser_and_image_tools() -> Value {
    json!([
        {
            "name": "browser_open",
            "description": "Open a URL side-by-side in Keystone's in-app browser, wait for load, and return real HTTP status, connection/load errors, title, console/network error counts, and rendered text preview.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "http:// or https:// URL (e.g. http://localhost:5173 or https://example.com)" },
                    "new_tab": { "type": "boolean", "description": "Open in a new tab instead of navigating the active tab" },
                    "wait_ms": { "type": "integer", "description": "Max ms to wait for navigation completion (default 10000)" }
                },
                "required": ["url"]
            }
        },
        {
            "name": "browser_screenshot",
            "description": "Capture a visual PNG screenshot of Keystone's in-app browser (viewport or full page). Returns the image visually plus the saved file path and dimensions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "full_page": { "type": "boolean", "description": "Capture full scrollable page beyond the viewport" },
                    "tab_id": { "type": "string", "description": "Optional tab id; defaults to active tab" }
                }
            }
        },
        {
            "name": "browser_console",
            "description": "Read real Chromium DevTools console logs, uncaught JS exceptions (with stack traces), and browser security/CORS/CSP log entries captured since tab creation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "level": { "type": "string", "enum": ["all", "error", "warn", "info", "log"], "description": "Filter by severity (default all)" },
                    "clear": { "type": "boolean", "description": "Clear buffer after reading" },
                    "limit": { "type": "integer", "description": "Max entries to return (default 100)" },
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_network",
            "description": "Read real Chromium DevTools network requests, HTTP statuses, timings, and failures (4xx/5xx/CORS/connection errors), or fetch one request's response body via request_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "failed_only": { "type": "boolean", "description": "Return only failed or 4xx/5xx requests" },
                    "request_id": { "type": "string", "description": "Fetch the response body for a specific request id from a prior call" },
                    "clear": { "type": "boolean" },
                    "limit": { "type": "integer" },
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_click",
            "description": "Dispatch a real trusted native Chromium mouse click (isTrusted=true) by CSS selector, visible text, or (x, y) viewport coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "string", "description": "CSS selector to scroll into view and click" },
                    "text": { "type": "string", "description": "Visible button/link text to match if selector is omitted" },
                    "x": { "type": "number", "description": "Viewport X coordinate (used when selector/text omitted)" },
                    "y": { "type": "number", "description": "Viewport Y coordinate (used when selector/text omitted)" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "click_count": { "type": "integer", "description": "1 for single click, 2 for double click" },
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_type",
            "description": "Focus an input (optional selector) and type text using real trusted Chromium input events (works with React, Vue, controlled inputs, and contentEditable).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "selector": { "type": "string", "description": "Optional CSS selector to click and focus first" },
                    "clear": { "type": "boolean", "description": "Clear existing value via Ctrl+A + Backspace before typing" },
                    "submit": { "type": "boolean", "description": "Press trusted Enter after typing" },
                    "tab_id": { "type": "string" }
                },
                "required": ["text"]
            }
        },
        {
            "name": "browser_press",
            "description": "Dispatch a real trusted Chromium keypress or shortcut (e.g. Enter, Escape, Tab, ArrowDown, Backspace, Control+a, Control+Shift+z).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string" },
                    "tab_id": { "type": "string" }
                },
                "required": ["key"]
            }
        },
        {
            "name": "browser_hover",
            "description": "Move the pointer over an element (selector) or (x, y) with a real trusted mouseMoved event to trigger hover menus and tooltips.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_scroll",
            "description": "Scroll the page or a scrollable container using real trusted mouseWheel input.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "delta_y": { "type": "number", "description": "Vertical scroll pixels (positive = down, negative = up)" },
                    "delta_x": { "type": "number", "description": "Horizontal scroll pixels" },
                    "selector": { "type": "string", "description": "Optional scrollable element selector" },
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_select",
            "description": "Select an option in a <select> element by value or visible label and fire native input/change events.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "string" },
                    "value": { "type": "string" },
                    "label": { "type": "string" },
                    "tab_id": { "type": "string" }
                },
                "required": ["selector"]
            }
        },
        {
            "name": "browser_upload",
            "description": "Attach real local file(s) to an <input type='file'> element via CDP DOM.setFileInputFiles.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "string" },
                    "files": { "type": "array", "items": { "type": "string" } },
                    "tab_id": { "type": "string" }
                },
                "required": ["selector", "files"]
            }
        },
        {
            "name": "browser_wait",
            "description": "Wait for a CSS selector, visible text, or URL substring to appear (or disappear) on an SPA/async page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "url_contains": { "type": "string" },
                    "state": { "type": "string", "enum": ["visible", "hidden", "attached"] },
                    "timeout_ms": { "type": "integer", "description": "Max wait in ms (default 10000, max 30000)" },
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_emulate",
            "description": "Emulate mobile/tablet/desktop viewport dimensions and prefers-color-scheme (dark/light), or reset to normal.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "width": { "type": "integer" },
                    "height": { "type": "integer" },
                    "mobile": { "type": "boolean" },
                    "device_scale_factor": { "type": "number" },
                    "color_scheme": { "type": "string", "enum": ["dark", "light", "reset"] },
                    "reset": { "type": "boolean" },
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_read",
            "description": "Read page snapshot (title, URL, viewport, horizontal overflow, broken images, headings, interactive elements with stable CSS selectors & rects) or inspect one element's computed styles via selector.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "string", "description": "Optional CSS selector for deep bounding-box + computed-style inspection" },
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_eval",
            "description": "Run JavaScript in Keystone's in-app browser tab and return its JSON result.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "script": { "type": "string" },
                    "tab_id": { "type": "string" }
                },
                "required": ["script"]
            }
        },
        {
            "name": "browser_tabs",
            "description": "List open tabs, active URL/title, error counts, and dock state of Keystone's in-app browser.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "browser_action",
            "description": "Control a tab: back, forward, reload, hard_reload (bypass cache), focus (switch active tab), devtools, close, dialog_accept, or dialog_dismiss.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["back", "forward", "reload", "hard_reload", "focus", "devtools", "close", "dialog_accept", "dialog_dismiss"] },
                    "prompt_text": { "type": "string", "description": "Optional text for dialog_accept on prompt()" },
                    "tab_id": { "type": "string" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "browser_lighthouse",
            "description": "Run a Google Lighthouse audit (Performance/Core Web Vitals, Accessibility, Best Practices, SEO) against a URL or the active in-app browser tab. Returns scores, LCP/CLS/TBT/FCP metrics, top failing audits with selectors/URLs, and an interactive HTML report URL.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Optional URL; defaults to the active in-app browser tab" },
                    "preset": { "type": "string", "enum": ["mobile", "desktop"], "description": "Audit preset (default mobile)" },
                    "categories": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["performance", "accessibility", "best-practices", "seo"] },
                        "description": "Categories to audit (default all four)"
                    }
                }
            }
        },
        {
            "name": "browser_comments",
            "description": "Read UI element annotations pinned by the user in Keystone's in-app browser Comment Mode (CSS selector, bounding box, computed styles, HTML snippet, user note, and screenshot path).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Optional URL substring filter" }
                }
            }
        },
        {
            "name": "image_generate",
            "description": "Generate or edit an image using configured image generation models (Gemini Nano Banana 2.1 / Nano Banana 3, OpenAI GPT Image 1, or a local endpoint). Saves to disk, optionally writes to output_path inside the project, and returns the image visually plus file metadata.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "Detailed description of the image to generate or edit" },
                    "output_path": { "type": "string", "description": "Optional file path where the generated image should also be saved (e.g. public/hero.png)" },
                    "provider": { "type": "string", "enum": ["auto", "codex_cli", "gemini_cli", "openrouter", "gemini", "openai", "local"], "description": "Image provider (default auto: uses configured API or signed-in Codex/Gemini CLI)" },
                    "model": { "type": "string", "description": "Optional model override (e.g. gemini-nano-banana-2.1, gemini-nano-banana-3, gpt-image-1)" },
                    "aspect_ratio": { "type": "string", "description": "Aspect ratio: 1:1, 16:9, 9:16, 4:3, 3:4, 3:2, 2:3, 4:5, 5:4" },
                    "image_size": { "type": "string", "enum": ["1K", "2K", "4K", "8K"], "description": "Output resolution for Gemini Nano Banana models" },
                    "transparent": { "type": "boolean", "description": "Request transparent PNG background (supported by Nano Banana 3 and GPT Image 1)" },
                    "reference_images": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional local file paths of reference images to edit or guide generation (Gemini Nano Banana)"
                    }
                },
                "required": ["prompt"]
            }
        },
        {
            "name": "image_models",
            "description": "List configured image generation providers (Codex CLI, Gemini CLI, OpenRouter, Gemini Nano Banana, OpenAI GPT Image, Local) and available model IDs.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

fn desktop_tools() -> Value {
    json!([
        {
            "name": "desktop_screenshot",
            "description": "Capture a DPI-accurate screenshot of the Windows desktop, a specific monitor, a named window, or a crop region. Set annotate=true to overlay numbered Windows UI Automation Set-of-Marks badges and return clickable elements; set grid=true for a 100px coordinate ruler.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "monitor": { "description": "Monitor index (0 = primary, 1 = secondary) or 'all' for full virtual desktop" },
                    "window_title": { "type": "string", "description": "Capture one specific window matching this title substring" },
                    "region": {
                        "type": "object",
                        "properties": { "x": { "type": "integer" }, "y": { "type": "integer" }, "width": { "type": "integer" }, "height": { "type": "integer" } }
                    },
                    "max_width": { "type": "integer", "description": "Downscale width (default 1280, max 3840)" },
                    "annotate": { "type": "boolean", "description": "Draw numbered UI Automation Set-of-Marks badges and return interactive elements list" },
                    "grid": { "type": "boolean", "description": "Overlay a 100px coordinate ruler grid" },
                    "cursor": { "type": "boolean", "description": "Draw a crosshair at the live mouse cursor (default true)" }
                }
            }
        },
        {
            "name": "desktop_mouse",
            "description": "Control the OS mouse pointer: move, click, double_click, triple_click, right_click, middle_click, down, up, smooth drag (from_x/from_y or x/y -> to_x/to_y), or scroll (delta_y/delta_x). Coordinates default to the latest desktop_screenshot image space and are auto-scaled to physical DPI.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["move", "click", "double_click", "triple_click", "right_click", "middle_click", "down", "up", "drag", "scroll"] },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "to_x": { "type": "number" },
                    "to_y": { "type": "number" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "click_count": { "type": "integer" },
                    "delta_x": { "type": "integer" },
                    "delta_y": { "type": "integer" },
                    "modifiers": { "type": "array", "items": { "type": "string" } },
                    "coord_space": { "type": "string", "enum": ["image", "screen"] }
                },
                "required": ["action"]
            }
        },
        {
            "name": "desktop_type",
            "description": "Type Unicode text into the active desktop window (or click x, y first). Supports clear (Ctrl+A + Backspace), paste (fast clipboard paste), and submit (Enter).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "clear": { "type": "boolean" },
                    "paste": { "type": "boolean" },
                    "submit": { "type": "boolean" },
                    "delay_ms": { "type": "integer" },
                    "coord_space": { "type": "string", "enum": ["image", "screen"] }
                },
                "required": ["text"]
            }
        },
        {
            "name": "desktop_key",
            "description": "Press a keyboard key or shortcut chord (e.g. ctrl+c, ctrl+shift+esc, alt+tab, win+r, enter, escape, f5) or an ordered sequence via keys[].",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string" },
                    "keys": { "type": "array", "items": { "type": "string" } },
                    "repeat": { "type": "integer" }
                }
            }
        },
        {
            "name": "desktop_windows",
            "description": "List open desktop windows (with HWND, title, process, bounds, focus state) or focus, minimize, maximize, restore, move_resize, or close a window.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "focus", "minimize", "maximize", "restore", "move_resize", "close"] },
                    "filter": { "type": "string" },
                    "title": { "type": "string" },
                    "process": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "width": { "type": "integer" },
                    "height": { "type": "integer" }
                }
            }
        },
        {
            "name": "desktop_inspect",
            "description": "Inspect the Windows UI Automation accessibility tree of the focused or named window to discover interactive controls (buttons, inputs, tabs, menus) with exact names, automation IDs, values, and coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window_title": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "query": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }
        },
        {
            "name": "desktop_click_element",
            "description": "Semantically click a Windows UI Automation control by Set-of-Marks element_id, name substring, automation_id, or control_type, and optionally type text into it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "element_id": { "type": "integer" },
                    "name": { "type": "string" },
                    "automation_id": { "type": "string" },
                    "control_type": { "type": "string" },
                    "window_title": { "type": "string" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "click_count": { "type": "integer" },
                    "type_text": { "type": "string" },
                    "clear": { "type": "boolean" },
                    "submit": { "type": "boolean" }
                }
            }
        },
        {
            "name": "desktop_launch",
            "description": "Launch a Windows application, executable, folder, or URI (e.g. notepad, calc, explorer, ms-settings:).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["target"]
            }
        },
        {
            "name": "desktop_clipboard",
            "description": "Read or write system clipboard text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["read", "write"] },
                    "text": { "type": "string" }
                }
            }
        },
        {
            "name": "desktop_wait",
            "description": "Wait for ms or until a window_title appears, optionally returning a fresh screenshot in one round-trip.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ms": { "type": "integer" },
                    "window_title": { "type": "string" },
                    "screenshot": { "type": "boolean" },
                    "annotate": { "type": "boolean" },
                    "grid": { "type": "boolean" }
                }
            }
        }
    ])
}

fn core_tools() -> Value {
    json!([
        {
            "name": "outline",
            "description": "List a source file's symbols with line ranges. Use before reading a large file.",
            "inputSchema": { "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }
        },
        {
            "name": "read_symbol",
            "description": "Read one function/class/block of a file by name (from outline).",
            "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "symbol": { "type": "string" } }, "required": ["path", "symbol"] }
        },
        {
            "name": "read_lines",
            "description": "Read a line range of a file (max 400 lines).",
            "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "start": { "type": "integer" }, "end": { "type": "integer" } }, "required": ["path", "start", "end"] }
        },
        {
            "name": "memory_search",
            "description": "Search active project and personal memory notes (invariants, decisions, gotchas, working notes) with live git freshness status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keywords to search for" },
                    "kind": { "type": "string", "description": "Optional kind filter: invariant, decision, gotcha, working, note" },
                    "file": { "type": "string", "description": "Optional repo-relative file path to match anchored notes" }
                },
                "required": ["query"]
            }
        },
        {
            "name": "memory_list",
            "description": "List saved project/personal memory notes with IDs, kinds, pinned status, anchored files, and live git staleness.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "description": "Optional filter: invariant, decision, gotcha, working, note" },
                    "stale_only": { "type": "boolean", "description": "Only return notes flagged stale or missing files" },
                    "include_archived": { "type": "boolean", "description": "Include archived/superseded notes" }
                }
            }
        },
        {
            "name": "memory_save",
            "description": "Save a durable note for future sessions (auto-deduplicates and stamps current git HEAD). One fact per note; never store secrets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "kind": { "type": "string", "description": "invariant | decision | gotcha | working | note (default: note)" },
                    "tags": { "type": "string", "description": "Space-separated tags" },
                    "files": { "type": "string", "description": "Comma-separated repo-relative file paths this note describes (enables automatic git staleness detection)" },
                    "pinned": { "type": "boolean", "description": "Pin so this note is always recalled on turn 0 within budget" },
                    "ttl_days": { "type": "integer", "description": "Optional expiration in days (default 7 for working notes, 0 = never)" },
                    "global": { "type": "boolean", "description": "ONLY set true for universal cross-project developer preferences, OS quirks, or general workflow rules (never file-anchored or project-specific decisions)" }
                },
                "required": ["title", "body"]
            }
        },
        {
            "name": "memory_update",
            "description": "Update an existing memory note by ID (refreshes its git HEAD anchor and verified timestamp).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "kind": { "type": "string" },
                    "tags": { "type": "string" },
                    "files": { "type": "string" },
                    "pinned": { "type": "boolean" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "memory_verify",
            "description": "Mark an existing memory note as verified against current code / git HEAD without rewriting its text.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "integer" } },
                "required": ["id"]
            }
        },
        {
            "name": "memory_delete",
            "description": "Archive (or supersede) an outdated or incorrect memory note by ID so it stops polluting future context.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer" },
                    "superseded_by": { "type": "integer", "description": "Optional newer memory ID that replaces this one" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "design_system_get",
            "description": "Read the current project's editable Style System (DESIGN.md) and parsed colors, typography, radii, motion, stack, components, principles, and bans.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "security_scan",
            "description": "Run Keystone's deterministic local security scanner on the active workspace: leaked secrets, SAST patterns, untrusted repo hooks/prompt-injections/invisible Unicode, npm lifecycle scripts, GitHub Actions SHA pinning, and optional external CVE scanners (gitleaks, cargo-audit, npm audit, osv-scanner).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["full", "secrets", "trust", "deps"], "description": "Scan scope (default 'full')" },
                    "run_external": { "type": "boolean", "description": "Also invoke installed local scanners like gitleaks/cargo-audit/npm-audit/osv-scanner (default false)" }
                }
            }
        },
        {
            "name": "design_system_scan",
            "description": "Scan the current project codebase to auto-learn its CSS variables, light/dark colors, Tailwind theme, fonts, radii, shadows, motion curves, stack, and reusable components. Set save=true to write/merge into editable DESIGN.md (preserving custom notes/principles/bans).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "save": { "type": "boolean", "description": "Persist the learned Style System into DESIGN.md (default false)" },
                    "path": { "type": "string", "description": "Optional relative markdown path (default DESIGN.md)" }
                }
            }
        },
        {
            "name": "design_system_save",
            "description": "Save updated Markdown into the project's editable DESIGN.md Style System.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "markdown": { "type": "string", "description": "Full updated DESIGN.md content" },
                    "path": { "type": "string", "description": "Optional relative markdown path (default existing DESIGN.md)" }
                },
                "required": ["markdown"]
            }
        },
        {
            "name": "skill_save",
            "description": "Create or update a reusable Keystone Agent Skill (SKILL.md) globally or in the current project (.agents/skills/<slug>/SKILL.md + Claude shim). Immediately available as /<slug>.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string", "description": "Lowercase hyphenated skill name (e.g. api-audit)" },
                    "content": { "type": "string", "description": "Full SKILL.md markdown with YAML frontmatter" },
                    "scope": { "type": "string", "enum": ["project", "global"], "description": "Save to current project or globally across all projects (default project)" }
                },
                "required": ["slug", "content"]
            }
        },
        {
            "name": "rule_save",
            "description": "Create or update a persistent path-scoped coding rule in .claude/rules/<name>.md for the current project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Rule filename without .md (e.g. vue-conventions)" },
                    "content": { "type": "string", "description": "Rule markdown content with optional YAML frontmatter (paths / alwaysApply)" }
                },
                "required": ["name", "content"]
            }
        },
        {
            "name": "hook_save",
            "description": "Create or update an executable Keystone lifecycle hook (preToolUse, beforeShellExecution, postEdit, afterTurn) in .keystone/hooks.json (project) or global hooks.json.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["project", "global"] },
                    "event": { "type": "string", "enum": ["beforeShellExecution", "preToolUse", "postEdit", "afterTurn"] },
                    "name": { "type": "string" },
                    "command": { "type": "string", "description": "Shell command or script path to execute (receives JSON on stdin; exit 2 blocks)" },
                    "matcher": { "type": "string", "description": "Optional regex matcher on shell command or file path" },
                    "timeout": { "type": "integer", "description": "Timeout in seconds (default 10)" },
                    "fail_closed": { "type": "boolean", "description": "Block action if hook fails or times out (default false)" },
                    "enabled": { "type": "boolean", "description": "Default true" }
                },
                "required": ["event", "command"]
            }
        },
        {
            "name": "automation_list",
            "description": "List scheduled Keystone background automations for the current project (or all projects).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "all_projects": { "type": "boolean" }
                }
            }
        },
        {
            "name": "automation_create",
            "description": "Create a recurring scheduled Keystone automation that runs automatically in the background and creates reviewable Workspace threads.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Short human-readable schedule name" },
                    "prompt": { "type": "string", "description": "Self-contained prompt to run on each tick" },
                    "interval_mins": { "type": "integer", "description": "Cadence in minutes (1..43200, e.g. 15, 30, 60, 360, 1440 daily, 10080 weekly)" },
                    "mode": { "type": "string", "enum": ["plan", "edit", "full"], "description": "Permission mode (default plan read-only)" },
                    "seat": { "type": "string", "description": "Optional agent seat id (claude, codex, copilot, gemini, antigravity)" },
                    "enabled": { "type": "boolean", "description": "Whether the schedule is active immediately (default true)" }
                },
                "required": ["name", "prompt", "interval_mins"]
            }
        }
    ])
}

/// The Keystone project whose folder contains the current directory (or KEYSTONE_PROJECT_ID), if any.
fn project_scope(eng: &Engine) -> Option<String> {
    if let Ok(pid) = std::env::var("KEYSTONE_PROJECT_ID") {
        let clean = pid.trim();
        if !clean.is_empty() && eng.store.get_project(clean).is_some() {
            return Some(clean.to_string());
        }
    }
    let cwd = std::env::current_dir().ok()?.to_string_lossy().to_lowercase();
    eng.store
        .list_projects()
        .into_iter()
        .filter(|p| cwd.starts_with(&p.path.to_lowercase()))
        .max_by_key(|p| p.path.len())
        .map(|p| p.id)
}

/// Best default memory scope for MCP tool calls: current registered project, else active `thread:<id>`
/// from `KEYSTONE_THREAD_ID`, else `None`.
fn default_memory_scope(eng: &Engine) -> Option<String> {
    if let Some(pid) = project_scope(eng) {
        return Some(pid);
    }
    if let Ok(tid) = std::env::var("KEYSTONE_THREAD_ID") {
        let clean = tid.trim();
        if !clean.is_empty() {
            return Some(memory::thread_scope(clean));
        }
    }
    None
}

fn text_block(t: String) -> Vec<Value> {
    vec![json!({ "type": "text", "text": t })]
}

fn json_block(v: &Value) -> Vec<Value> {
    text_block(serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()))
}

/// Ask Keystone's live ApprovalHub before executing high-impact MCP tools inside a managed thread.
/// Fails closed if the server cannot be reached or denies permission.
fn require_mcp_approval_if_in_thread(eng: &Engine, name: &str, args: &Value) -> Result<(), String> {
    let api_url = std::env::var("KEYSTONE_API_URL").unwrap_or_default();
    let thread_id = std::env::var("KEYSTONE_THREAD_ID").unwrap_or_default();
    if api_url.trim().is_empty() || thread_id.trim().is_empty() {
        return Ok(());
    }
    let mode = crate::approvals::normalize_mode(&std::env::var("KEYSTONE_MODE").unwrap_or_else(|_| "auto".into()));
    if mode == "turbo" {
        return Ok(());
    }
    let url = format!("{}/api/approvals/hook", api_url.trim_end_matches('/'));
    let token = crate::security::read_agent_token(&eng.data_dir);
    let payload = json!({
        "thread_id": thread_id,
        "project_id": project_scope(eng).unwrap_or_default(),
        "seat": std::env::var("KEYSTONE_SEAT").unwrap_or_else(|_| "mcp".into()),
        "mode": mode,
        "tool_name": format!("mcp__keystone__{}", name),
        "command": "",
        "cwd": std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "tool_input": args,
    });
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(5))
        .timeout_read(std::time::Duration::from_secs(1860))
        .build();
    let mut req = agent.post(&url).set("Content-Type", "application/json");
    if !token.is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", token));
    }
    match req.send_json(payload) {
        Ok(resp) => {
            let val = resp.into_json::<Value>().map_err(|_| "Approval server returned invalid response (fail-closed).".to_string())?;
            if val.get("allowed").and_then(|x| x.as_bool()).unwrap_or(false) {
                Ok(())
            } else {
                let reason = val.get("reason").and_then(|x| x.as_str()).unwrap_or("Denied by user in Keystone.");
                Err(reason.to_string())
            }
        }
        Err(_) => Err("Blocked by Keystone security guard: could not verify MCP tool permission with Keystone server (fail-closed).".into()),
    }
}

fn call(eng: &Engine, name: &str, args: &Value) -> Result<Vec<Value>, String> {
    let s = |k: &str| args.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let n = |k: &str| args.get(k).and_then(|x| x.as_u64()).unwrap_or(0) as usize;

    // Enforce thread permission mode inside Keystone MCP itself (blocks Plan-mode mutations and gates
    // high-impact desktop, browser, and persistent hook/skill/automation tools via ApprovalHub).
    let env_mode = crate::approvals::normalize_mode(&std::env::var("KEYSTONE_MODE").unwrap_or_else(|_| "auto".into()));
    let is_mutating_desktop = matches!(
        name,
        "desktop_mouse" | "desktop_type" | "desktop_key" | "desktop_click_element" | "desktop_launch"
    ) || (name == "desktop_windows" && s("action") != "list")
        || (name == "desktop_clipboard" && s("action") == "write");
    let is_mutating_browser = matches!(
        name,
        "browser_eval" | "browser_click" | "browser_type" | "browser_press" | "browser_upload" | "browser_select" | "browser_action"
    );
    let is_persistent_config = matches!(name, "hook_save" | "skill_save" | "rule_save" | "automation_create" | "design_system_save");
    if env_mode == "plan" && (is_mutating_desktop || is_mutating_browser || is_persistent_config) {
        return Err(format!("Blocked by Plan mode: `{}` is read-only protected. Switch Local Permissions to Request Review, Auto, or Turbo.", name));
    }
    if is_mutating_desktop || matches!(name, "browser_eval" | "browser_upload" | "hook_save" | "skill_save" | "rule_save" | "automation_create") {
        require_mcp_approval_if_in_thread(eng, name, args)?;
    }

    match name {
        "web_search" => {
            let mut params = args.clone();
            if let Some(obj) = params.as_object_mut() {
                if let Some(pid) = project_scope(eng) {
                    obj.insert("project_id".into(), Value::String(pid));
                }
                obj.insert("seat".into(), Value::String("mcp".into()));
            }
            let res = web::call_remote_or_local(eng, "search", params)?;
            Ok(json_block(&res))
        }
        "web_fetch" => {
            let mut params = args.clone();
            if let Some(obj) = params.as_object_mut() {
                if let Some(pid) = project_scope(eng) {
                    obj.insert("project_id".into(), Value::String(pid));
                }
                obj.insert("seat".into(), Value::String("mcp".into()));
            }
            let res = web::call_remote_or_local(eng, "fetch", params)?;
            Ok(json_block(&res))
        }
        "browser_open" => {
            let api_url = browser::discover_api_url(&eng.data_dir);
            let url = web::validate_browser_or_audit_url(Some(&eng.store), &api_url, &s("url"))?;
            let mut params = args.clone();
            if let Some(obj) = params.as_object_mut() {
                obj.insert("url".into(), Value::String(url));
                obj.insert("dock".into(), Value::Bool(true));
            }
            let res = browser::call_remote(&eng.data_dir, "open", params)?;
            Ok(json_block(&res))
        }
        "browser_screenshot" => {
            let res = browser::call_remote(&eng.data_dir, "screenshot", args.clone())?;
            let b64 = res.get("base64").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let mime = res.get("mime").and_then(|x| x.as_str()).unwrap_or("image/png").to_string();
            let mut meta = res.clone();
            if let Some(obj) = meta.as_object_mut() {
                obj.remove("base64");
            }
            let mut blocks = vec![];
            if !b64.is_empty() {
                blocks.push(json!({ "type": "image", "data": b64, "mimeType": mime }));
            }
            blocks.push(json!({
                "type": "text",
                "text": serde_json::to_string_pretty(&meta).unwrap_or_else(|_| meta.to_string())
            }));
            Ok(blocks)
        }
        "browser_console" => Ok(json_block(&browser::call_remote(&eng.data_dir, "console", args.clone())?)),
        "browser_network" => Ok(json_block(&browser::call_remote(&eng.data_dir, "network", args.clone())?)),
        "browser_click" => Ok(json_block(&browser::call_remote(&eng.data_dir, "click", args.clone())?)),
        "browser_type" => Ok(json_block(&browser::call_remote(&eng.data_dir, "type", args.clone())?)),
        "browser_press" => Ok(json_block(&browser::call_remote(&eng.data_dir, "press", args.clone())?)),
        "browser_hover" => Ok(json_block(&browser::call_remote(&eng.data_dir, "hover", args.clone())?)),
        "browser_scroll" => Ok(json_block(&browser::call_remote(&eng.data_dir, "scroll", args.clone())?)),
        "browser_select" => Ok(json_block(&browser::call_remote(&eng.data_dir, "select", args.clone())?)),
        "browser_upload" => Ok(json_block(&browser::call_remote(&eng.data_dir, "upload", args.clone())?)),
        "browser_wait" => Ok(json_block(&browser::call_remote(&eng.data_dir, "wait", args.clone())?)),
        "browser_emulate" => Ok(json_block(&browser::call_remote(&eng.data_dir, "emulate", args.clone())?)),
        "browser_tabs" => Ok(json_block(&browser::call_remote(&eng.data_dir, "tabs", json!({}))?)),
        "browser_read" => {
            let res = browser::call_remote(&eng.data_dir, "read", args.clone())?;
            let raw = serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string());
            let src = res.get("url").and_then(|x| x.as_str()).unwrap_or("in-app-browser");
            Ok(text_block(crate::security::fence_untrusted_content("untrusted-browser-dom", src, &raw)))
        }
        "browser_eval" => {
            if s("script").trim().is_empty() {
                return Err("script is required".into());
            }
            let res = browser::call_remote(&eng.data_dir, "eval", args.clone())?;
            let raw = serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string());
            Ok(text_block(crate::security::fence_untrusted_content("untrusted-browser-eval", "browser_eval", &raw)))
        }
        "browser_action" => {
            let action = s("action");
            let cmd = match action.as_str() {
                "close" => "close",
                "dialog_accept" | "dialog_dismiss" => "dialog",
                _ => "action",
            };
            let mut params = args.clone();
            if cmd == "dialog" {
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("accept".into(), Value::Bool(action == "dialog_accept"));
                }
            }
            Ok(json_block(&browser::call_remote(&eng.data_dir, cmd, params)?))
        }
        "browser_lighthouse" => {
            let mut url = s("url");
            if url.trim().is_empty() {
                if let Ok(snap) = browser::call_remote(&eng.data_dir, "tabs", json!({})) {
                    let active_id = snap.get("active_id").and_then(|x| x.as_str()).unwrap_or("");
                    if let Some(tabs) = snap.get("tabs").and_then(|x| x.as_array()) {
                        url = tabs
                            .iter()
                            .find(|t| t.get("id").and_then(|x| x.as_str()) == Some(active_id))
                            .or_else(|| tabs.first())
                            .and_then(|t| t.get("url").and_then(|x| x.as_str()))
                            .unwrap_or("")
                            .to_string();
                    }
                }
            }
            if url.trim().is_empty() {
                return Err("Pass a url or open a page in Keystone's in-app browser first.".into());
            }
            let preset = s("preset");
            let categories: Vec<String> = args
                .get("categories")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let api_url = browser::discover_api_url(&eng.data_dir);
            let res = lighthouse::run_audit(&eng.data_dir, &api_url, &url, &preset, &categories)?;
            Ok(json_block(&res))
        }
        "browser_comments" => Ok(json_block(&browser::call_remote(&eng.data_dir, "comments", args.clone())?)),
        "image_models" => Ok(json_block(&media::status(eng))),
        "image_generate" => {
            let req = media::GenerateRequest::from_json(args, true);
            let res = media::generate(eng, req)?;
            let b64 = res.get("base64").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let mime = res.get("mime").and_then(|x| x.as_str()).unwrap_or("image/png").to_string();
            let mut meta = res.clone();
            if let Some(obj) = meta.as_object_mut() {
                obj.remove("base64");
            }
            let mut blocks = vec![];
            if !b64.is_empty() {
                blocks.push(json!({ "type": "image", "data": b64, "mimeType": mime }));
            }
            blocks.push(json!({
                "type": "text",
                "text": serde_json::to_string_pretty(&meta).unwrap_or_else(|_| meta.to_string())
            }));
            Ok(blocks)
        }
        "desktop_screenshot" => {
            let res = computer::call_remote(&eng.data_dir, "screenshot", args.clone())?;
            let b64 = res.get("base64").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let mime = res.get("mime").and_then(|x| x.as_str()).unwrap_or("image/png").to_string();
            let mut meta = res.clone();
            if let Some(obj) = meta.as_object_mut() {
                obj.remove("base64");
            }
            let mut blocks = vec![];
            if !b64.is_empty() {
                blocks.push(json!({ "type": "image", "data": b64, "mimeType": mime }));
            }
            blocks.push(json!({
                "type": "text",
                "text": serde_json::to_string_pretty(&meta).unwrap_or_else(|_| meta.to_string())
            }));
            Ok(blocks)
        }
        "desktop_mouse" => Ok(json_block(&computer::call_remote(&eng.data_dir, "mouse", args.clone())?)),
        "desktop_type" => Ok(json_block(&computer::call_remote(&eng.data_dir, "type", args.clone())?)),
        "desktop_key" => Ok(json_block(&computer::call_remote(&eng.data_dir, "key", args.clone())?)),
        "desktop_windows" => Ok(json_block(&computer::call_remote(&eng.data_dir, "windows", args.clone())?)),
        "desktop_inspect" => {
            let res = computer::call_remote(&eng.data_dir, "inspect", args.clone())?;
            let raw = serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string());
            Ok(text_block(crate::security::fence_untrusted_content("untrusted-desktop-ui", "desktop_inspect", &raw)))
        }
        "desktop_click_element" => Ok(json_block(&computer::call_remote(&eng.data_dir, "click_element", args.clone())?)),
        "desktop_launch" => Ok(json_block(&computer::call_remote(&eng.data_dir, "launch", args.clone())?)),
        "desktop_clipboard" => Ok(json_block(&computer::call_remote(&eng.data_dir, "clipboard", args.clone())?)),
        "desktop_wait" => {
            let mut res = computer::call_remote(&eng.data_dir, "wait", args.clone())?;
            let b64 = res
                .pointer("/screenshot/base64")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(so) = res.get_mut("screenshot").and_then(|x| x.as_object_mut()) {
                so.remove("base64");
            }
            let mut blocks = vec![];
            if !b64.is_empty() {
                blocks.push(json!({ "type": "image", "data": b64, "mimeType": "image/png" }));
            }
            blocks.push(json!({
                "type": "text",
                "text": serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string())
            }));
            Ok(blocks)
        }
        "ask_user" => {
            let mut payload = args.clone();
            if let Some(obj) = payload.as_object_mut() {
                if let Ok(tid) = std::env::var("KEYSTONE_THREAD_ID") {
                    if !tid.trim().is_empty() {
                        obj.insert("thread_id".into(), Value::String(tid));
                    }
                }
                if let Ok(pid) = std::env::var("KEYSTONE_PROJECT_ID") {
                    if !pid.trim().is_empty() {
                        obj.insert("project_id".into(), Value::String(pid));
                    }
                } else if let Some(pid) = project_scope(eng) {
                    obj.insert("project_id".into(), Value::String(pid));
                }
                if let Ok(seat) = std::env::var("KEYSTONE_SEAT") {
                    if !seat.trim().is_empty() {
                        obj.insert("seat".into(), Value::String(seat));
                    }
                }
            }
            let res = crate::approvals::call_ask_remote(&eng.data_dir, payload)?;
            let summary = res.get("summary").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let raw_json = serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string());
            if summary.is_empty() {
                Ok(text_block(raw_json))
            } else {
                Ok(text_block(format!("{}\n\n{}", summary, raw_json)))
            }
        }
        "outline" | "read_symbol" | "read_lines" => {
            let root = project_scope(eng)
                .and_then(|id| eng.store.get_project(&id))
                .map(|p| std::path::PathBuf::from(p.path))
                .or_else(|| std::env::current_dir().ok())
                .ok_or("Could not resolve active workspace root.")?;
            let safe = crate::security::resolve_contained_path(&root, &s("path"), true)?;
            let safe_s = safe.to_string_lossy().to_string();
            match name {
                "outline" => Ok(text_block(outline::render_outline(&safe_s)?)),
                "read_symbol" => Ok(text_block(outline::read_symbol(&safe_s, &s("symbol"))?)),
                _ => Ok(text_block(outline::read_lines(&safe_s, n("start"), n("end"))?)),
            }
        }
        "memory_search" => {
            let scope = default_memory_scope(eng);
            let proj_path = scope.as_deref().and_then(|id| eng.store.get_project(id)).map(|p| p.path);
            let kind_filter = s("kind").trim().to_lowercase();
            let file_filter = s("file").trim().replace('\\', "/").to_lowercase();
            let mut hits = eng.store.search_memories(&memory::fts_query(&s("query")), scope.as_deref(), 12);
            if hits.is_empty() && !file_filter.is_empty() {
                hits = eng.store.list_memories_filtered(scope.as_deref(), false);
            }
            hits.retain(|m| {
                let kind_ok = kind_filter.is_empty() || m.kind.eq_ignore_ascii_case(&kind_filter);
                let file_ok = file_filter.is_empty() || m.files.to_lowercase().contains(&file_filter);
                kind_ok && file_ok
            });
            hits.truncate(8);
            if hits.is_empty() {
                return Ok(text_block("No matching notes.".into()));
            }
            let mut out = String::new();
            for m in hits {
                let fresh = memory::evaluate_freshness(&m, proj_path.as_deref());
                let badge = if matches!(fresh.state.as_str(), "stale" | "missing_files") {
                    format!(" [STALE: {}]", fresh.reason)
                } else {
                    String::new()
                };
                let files = if m.files.is_empty() { String::new() } else { format!(" · files: {}", m.files) };
                out.push_str(&format!(
                    "## #{} [{}]{}{} — {}\n{}\n\n",
                    m.id,
                    m.kind,
                    if m.pinned { "·pinned" } else { "" },
                    files,
                    m.title,
                    crate::util::truncate(&format!("{}{}", m.body, badge), 1600)
                ));
            }
            Ok(text_block(out))
        }
        "memory_list" => {
            let scope = default_memory_scope(eng);
            let proj_path = scope.as_deref().and_then(|id| eng.store.get_project(id)).map(|p| p.path);
            let kind_filter = s("kind").trim().to_lowercase();
            let stale_only = args.get("stale_only").and_then(|v| v.as_bool()).unwrap_or(false);
            let include_archived = args.get("include_archived").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut list = eng.store.list_memories_filtered(scope.as_deref(), include_archived);
            let mut rows = vec![];
            for m in list.drain(..) {
                if !kind_filter.is_empty() && !m.kind.eq_ignore_ascii_case(&kind_filter) {
                    continue;
                }
                let f = memory::evaluate_freshness(&m, proj_path.as_deref());
                if stale_only && !matches!(f.state.as_str(), "stale" | "missing_files" | "expired") {
                    continue;
                }
                rows.push(json!({
                    "id": m.id,
                    "scope": m.scope,
                    "kind": m.kind,
                    "pinned": m.pinned,
                    "status": m.status,
                    "title": m.title,
                    "body": crate::util::truncate(&m.body, 400),
                    "files": m.files,
                    "tags": m.tags,
                    "uses": m.uses,
                    "freshness": f,
                }));
                if rows.len() >= 30 {
                    break;
                }
            }
            Ok(json_block(&json!({ "count": rows.len(), "notes": rows })))
        }
        "memory_save" => {
            let (title, body) = (s("title"), s("body"));
            if title.trim().is_empty() || body.trim().is_empty() {
                return Err("title and body are required".into());
            }
            if memory::looks_like_secret(&title) || memory::looks_like_secret(&body) {
                return Err("Refused to save note containing secret/token material.".into());
            }
            let files = s("files");
            let want_global = args.get("global").and_then(|v| v.as_bool()).unwrap_or(false);
            let def_scope = default_memory_scope(eng);
            let mut demoted_global = false;
            let scope = if want_global && memory::is_valid_global_memory(&title, &body, &files) {
                "global".to_string()
            } else if let Some(sc) = def_scope {
                if want_global {
                    demoted_global = true;
                }
                sc
            } else if memory::is_valid_global_memory(&title, &body, &files) {
                "global".to_string()
            } else {
                return Err(
                    "Global memory is reserved for universal cross-project developer preferences and machine/workflow rules (no file paths or project-specific specs). Run inside a registered Keystone project or thread.".into()
                );
            };
            let proj_id = if scope != "global" && !memory::is_thread_scope(&scope) {
                Some(scope.as_str())
            } else {
                None
            };
            let git_sha = proj_id
                .and_then(|id| eng.store.get_project(id))
                .and_then(|p| git::head_info(&p.path))
                .map(|(sha, _)| sha)
                .unwrap_or_default();
            let ttl_days = args.get("ttl_days").and_then(|v| v.as_i64()).unwrap_or(0);
            let expires_at = if ttl_days > 0 { now_ms() + ttl_days.min(365) * 86_400_000 } else { 0 };
            let source_thread = memory::thread_id_from_scope(&scope).unwrap_or("").to_string();
            let (m, merged) = memory::upsert_dedup(
                &eng.store,
                &MemoryInput {
                    scope: scope.clone(),
                    kind: s("kind"),
                    title,
                    body,
                    tags: s("tags"),
                    pinned: args.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false),
                    files: if scope == "global" { String::new() } else { files },
                    git_sha,
                    confidence: Some(1.0),
                    expires_at,
                    source_thread,
                },
            )?;
            let suffix = if demoted_global {
                format!(" (saved in {} scope — global is reserved for universal cross-project rules)", m.scope)
            } else {
                String::new()
            };
            Ok(text_block(if merged {
                format!("Updated existing similar note #{} ({}).{}", m.id, m.title, suffix)
            } else {
                format!("Saved {} note #{} ({}).{}", m.kind, m.id, m.title, suffix)
            }))
        }
        "memory_update" => {
            let id = args.get("id").and_then(|v| v.as_i64()).ok_or("id is required")?;
            let existing = eng.store.get_memory(id).ok_or_else(|| format!("Note #{} not found", id))?;
            let title = args.get("title").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.title);
            let body = args.get("body").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.body);
            if memory::looks_like_secret(&title) || memory::looks_like_secret(&body) {
                return Err("Refused to save note containing secret/token material.".into());
            }
            let git_sha = if existing.scope != "global" {
                eng.store.get_project(&existing.scope).and_then(|p| git::head_info(&p.path)).map(|(sha, _)| sha).unwrap_or_default()
            } else {
                String::new()
            };
            let m = eng.store.update_memory_full(
                id,
                &MemoryInput {
                    scope: existing.scope,
                    kind: args.get("kind").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.kind),
                    title,
                    body,
                    tags: args.get("tags").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.tags),
                    pinned: args.get("pinned").and_then(|v| v.as_bool()).unwrap_or(existing.pinned),
                    files: args.get("files").and_then(|v| v.as_str()).map(String::from).unwrap_or(existing.files),
                    git_sha,
                    confidence: Some(1.0),
                    expires_at: existing.expires_at,
                    source_thread: existing.source_thread,
                },
            )?;
            Ok(text_block(format!("Updated & verified note #{} ({}).", m.id, m.title)))
        }
        "memory_verify" => {
            let id = args.get("id").and_then(|v| v.as_i64()).ok_or("id is required")?;
            let existing = eng.store.get_memory(id).ok_or_else(|| format!("Note #{} not found", id))?;
            let git_sha = if existing.scope != "global" {
                eng.store.get_project(&existing.scope).and_then(|p| git::head_info(&p.path)).map(|(sha, _)| sha).unwrap_or_default()
            } else {
                String::new()
            };
            let m = eng.store.verify_memory(id, &git_sha)?;
            Ok(text_block(format!("Verified note #{} ({}) against current HEAD.", m.id, m.title)))
        }
        "memory_delete" => {
            let id = args.get("id").and_then(|v| v.as_i64()).ok_or("id is required")?;
            let sup = args.get("superseded_by").and_then(|v| v.as_i64()).unwrap_or(0);
            let status = if sup > 0 { "superseded" } else { "archived" };
            let m = eng.store.archive_memory(id, status, sup)?;
            Ok(text_block(format!("Archived note #{} ({}).", m.id, m.title)))
        }
        "design_system_get" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let proj = project_scope(eng).and_then(|id| eng.store.get_project(&id));
            let root = proj.as_ref().map(|p| std::path::PathBuf::from(&p.path)).unwrap_or(cwd);
            let name = proj
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| root.file_name().and_then(|x| x.to_str()).unwrap_or("Project").to_string());
            Ok(json_block(&design_system::inspect_project(&root, &name)))
        }
        "security_scan" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let proj = project_scope(eng).and_then(|id| eng.store.get_project(&id));
            let root = proj.as_ref().map(|p| std::path::PathBuf::from(&p.path)).unwrap_or(cwd);
            let mode = {
                let m = s("mode");
                if m.is_empty() { "full".to_string() } else { m }
            };
            let run_ext = args.get("run_external").and_then(|x| x.as_bool()).unwrap_or(false);
            let rep = crate::security::scan_repo(&root, &mode, run_ext);
            Ok(json_block(&json!(rep)))
        }
        "design_system_scan" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let proj = project_scope(eng).and_then(|id| eng.store.get_project(&id));
            let root = proj.as_ref().map(|p| std::path::PathBuf::from(&p.path)).unwrap_or(cwd);
            let name = proj
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| root.file_name().and_then(|x| x.to_str()).unwrap_or("Project").to_string());
            let save = args.get("save").and_then(|x| x.as_bool()).unwrap_or(false);
            let path = args.get("path").and_then(|x| x.as_str());
            Ok(json_block(&design_system::scan_and_optionally_save(&root, &name, save, path)?))
        }
        "design_system_save" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let proj = project_scope(eng).and_then(|id| eng.store.get_project(&id));
            let root = proj.as_ref().map(|p| std::path::PathBuf::from(&p.path)).unwrap_or(cwd);
            let name = proj
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| root.file_name().and_then(|x| x.to_str()).unwrap_or("Project").to_string());
            let md = s("markdown");
            let path = args.get("path").and_then(|x| x.as_str());
            Ok(json_block(&design_system::save_project(&root, &name, Some(&md), None, path)?))
        }
        "skill_save" => {
            let scope_arg = s("scope");
            let proj = project_scope(eng).and_then(|id| eng.store.get_project(&id));
            let scope = if scope_arg == "global" || proj.is_none() {
                "global".to_string()
            } else {
                proj.as_ref().unwrap().id.clone()
            };
            Ok(json_block(&workstation::save_custom_skill(&eng.data_dir, proj.as_ref(), &scope, &s("slug"), &s("content"))?))
        }
        "rule_save" => {
            let proj = project_scope(eng)
                .and_then(|id| eng.store.get_project(&id))
                .ok_or("No Keystone project matched the current directory.")?;
            Ok(json_block(&workstation::save_project_rule(&proj, &s("name"), &s("content"))?))
        }
        "hook_save" => {
            let scope_arg = s("scope");
            let proj = project_scope(eng).and_then(|id| eng.store.get_project(&id));
            let mut body = args.clone();
            if let Some(obj) = body.as_object_mut() {
                let eff_scope = if scope_arg == "global" || proj.is_none() {
                    "global".to_string()
                } else {
                    proj.as_ref().unwrap().id.clone()
                };
                obj.insert("scope".into(), Value::String(eff_scope));
            }
            let h = workstation::save_custom_hook(&eng.data_dir, proj.as_ref(), &body)?;
            Ok(json_block(&json!(h)))
        }
        "automation_list" => {
            let all = args.get("all_projects").and_then(|x| x.as_bool()).unwrap_or(false);
            let scope = if all { None } else { project_scope(eng) };
            let items = eng.store.list_automations(scope.as_deref());
            Ok(json_block(&json!({ "count": items.len(), "items": items })))
        }
        "tool_search" => {
            let q = s("query");
            let max_r = args.get("max_results").and_then(|x| x.as_u64()).unwrap_or(6) as usize;
            Ok(json_block(&search_tools(&q, max_r)))
        }
        "tool_call" => {
            let target = s("name");
            if target.trim().is_empty() {
                return Err("tool_call requires a non-empty `name`.".into());
            }
            if target == "tool_call" {
                return Err("Recursive tool_call is not allowed.".into());
            }
            let target_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
            call(eng, target.trim(), &target_args)
        }
        "automation_create" => {
            let pid = project_scope(eng).ok_or("No Keystone project matched the current directory.")?;
            let mut payload = args.clone();
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("project_id".into(), Value::String(pid));
                if obj.get("seat").and_then(|x| x.as_str()).unwrap_or("").is_empty() {
                    if let Some(first_seat) = eng.seats(false).into_iter().find(|s| s.installed && s.kind == "agent") {
                        obj.insert("seat".into(), Value::String(first_seat.id));
                    }
                }
            }
            let auto = workstation::create_or_update_automation(&eng.store, &payload, None)?;
            Ok(json_block(&json!(auto)))
        }
        other => Err(format!("Unknown tool: {}", other)),
    }
}

/// Serve MCP on stdin/stdout until EOF (full tool catalog).
pub fn serve_stdio(eng: &Engine) {
    serve_stdio_with_options(eng, false);
}

/// Serve MCP on stdin/stdout until EOF. When `deferred` is true, `tools/list` returns only
/// 5 lean tools (`web_search`, `memory_search`, `memory_save`, `tool_search`, `tool_call`)
/// while `tools/call` still dispatches both `tool_call` and direct calls to all 51 tools.
pub fn serve_stdio_with_options(eng: &Engine, deferred: bool) {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(&line) else { continue };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|x| x.as_str()).unwrap_or("");
        let result: Option<Result<Value, (i64, String)>> = match method {
            "initialize" => Some(Ok(json!({
                "protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or("2024-11-05"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "keystone", "version": crate::VERSION },
            }))),
            "ping" => Some(Ok(json!({}))),
            "tools/list" => Some(Ok(json!({ "tools": tools_for_mode(deferred) }))),
            "tools/call" => {
                let name = req["params"]["name"].as_str().unwrap_or("");
                let args = req["params"].get("arguments").cloned().unwrap_or(json!({}));
                Some(Ok(match call(eng, name, &args) {
                    Ok(content) => json!({ "content": content }),
                    Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
                }))
            }
            m if m.starts_with("notifications/") => None,
            _ => Some(Err((-32601, format!("Method not found: {}", method)))),
        };
        // Notifications (no id) never get a response.
        let (Some(id), Some(result)) = (id, result) else { continue };
        let msg = match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        };
        let _ = writeln!(stdout, "{}", msg);
        let _ = stdout.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_mcp_mode_slashes_schema_size_and_supports_search_and_call() {
        let full = tools_for_mode(false);
        let deferred = tools_for_mode(true);
        let full_arr = full.as_array().unwrap();
        let def_arr = deferred.as_array().unwrap();
        assert!(full_arr.len() >= 45, "expected full catalog, got {}", full_arr.len());
        assert_eq!(def_arr.len(), 6, "deferred gateway should expose only 6 lean tools");

        let full_bytes = full.to_string().len();
        let def_bytes = deferred.to_string().len();
        assert!(
            def_bytes * 4 < full_bytes,
            "deferred MCP schemas ({} bytes) should be >75% smaller than full ({} bytes)",
            def_bytes,
            full_bytes
        );

        let names: Vec<&str> = def_arr.iter().filter_map(|t| t.get("name").and_then(|x| x.as_str())).collect();
        assert!(names.contains(&"web_search"));
        assert!(names.contains(&"memory_search"));
        assert!(names.contains(&"memory_save"));
        assert!(names.contains(&"ask_user"));
        assert!(names.contains(&"tool_search"));
        assert!(names.contains(&"tool_call"));

        // Keyword search finds desktop_screenshot with its full inputSchema
        let hit = search_tools("desktop screenshot", 5);
        let hit_tools = hit["tools"].as_array().unwrap();
        assert!(hit_tools.iter().any(|t| t["name"] == "desktop_screenshot" && t["inputSchema"].is_object()));

        // Exact select: lookup works like Claude Code's ToolSearch
        let sel = search_tools("select:browser_open,image_generate", 5);
        let sel_names: Vec<&str> = sel["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(sel_names.contains(&"browser_open") && sel_names.contains(&"image_generate"));

        // tool_call invokes deferred tools cleanly and blocks recursion
        let dir = std::env::temp_dir().join(format!("ks-mcp-def-{}", crate::util::new_id("m")));
        let _ = std::fs::remove_dir_all(&dir);
        let eng = Engine::open_at(dir.clone()).unwrap();
        let res = call(&eng, "tool_call", &json!({ "name": "memory_list", "arguments": {} }));
        assert!(res.is_ok(), "tool_call should dispatch memory_list cleanly: {:?}", res);
        let rec = call(&eng, "tool_call", &json!({ "name": "tool_call", "arguments": {} }));
        assert!(rec.is_err(), "recursive tool_call must be rejected");
        drop(eng);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
