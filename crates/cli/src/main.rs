//! `keystone` — the engine as a command-line tool.
//!
//!   keystone serve [--port N] [--open]   run the engine + UI on http://127.0.0.1:N
//!   keystone audit [--days N] [--json]   offline token & cache audit of local agent logs
//!   keystone run -- <command…>           run a command, print only failures + summary
//!   keystone outline <file>              symbol outline with line ranges
//!   keystone slice <file> <symbol|A-B>   read one symbol or a line range
//!   keystone optimize [dir] [--apply]    repo token-diet scan (and apply)
//!   keystone hook pre-tool|post-edit     native guardrail & auto-format hook handler
//!   keystone seats                       which agent CLIs are installed
//!   keystone mcp                         MCP server on stdio (memory + sliced reads)

use keystone_core::util::{fmt_tokens, which};
use keystone_core::{approvals, audit, browser, computer, design_system, filter, git, guardrails, lighthouse, mcp, media, memory, optimizer, outline, security, server, store, updater, web, Engine};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

const DEFAULT_PORT: u16 = 4317;

fn usage() -> ! {
    eprintln!(
        "keystone {}\n\n\
         Usage:\n  \
         keystone serve [--port N] [--open]   Run the engine and UI (default port {})\n  \
         keystone audit [--days N] [--json]   Token and cache audit of ~/.claude and ~/.codex logs\n  \
         keystone run -- <command...>         Run a command; print failures and the summary only\n  \
         keystone outline <file>              Symbol outline with line ranges\n  \
         keystone slice <file> <symbol|A-B>   Read one symbol or a line range\n  \
         keystone optimize [dir] [--apply]    Repo token-diet scan; --apply writes the guard rails\n  \
         keystone hook pre-tool|post-edit     Native guardrail and auto-format hook handler\n  \
         keystone design [scan|show]          Learn or inspect the project's editable Style System (DESIGN.md)\n  \
         keystone browser <subcmd>            Control Keystone's in-app browser (open, tabs, read, eval, comments, lighthouse, close)\n  \
         keystone web <search|fetch|status>   SSRF-hardened web search & safe page reader for all agents\n  \
         keystone ask <question|--json ...>   Ask the user interactive multiple-choice or free-response questions\n  \
         keystone memory <save|search|list>   Persist or query Keystone Memory from any CLI agent\n  \
         keystone desktop <subcmd>            Native Computer Use (screenshot, inspect, click-element, mouse, type, key, windows, launch, clipboard, wait)\n  \
         keystone image <subcmd>              Generate or edit images via CLI/API models (generate, status)\n  \
         keystone update [check|download|apply|config]  Check, download, or apply live updates from GitHub Releases\n  \
         keystone security scan [--path D] [--mode full|secrets|trust|deps] [--external] [--json]  Deterministic repo security & secret audit\n  \
         keystone seats                       List detected agent CLIs\n  \
         keystone mcp [--deferred]            MCP server on stdio (--deferred loads specialized tools lazily via tool_search)",
        keystone_core::VERSION,
        DEFAULT_PORT
    );
    std::process::exit(2);
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}
fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn engine() -> Arc<Engine> {
    match Engine::open() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("keystone: couldn't open the data store: {}", e);
            std::process::exit(1);
        }
    }
}

fn cmd_serve(args: &[String]) {
    let port = opt(args, "--port").and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT);
    let eng = engine();
    let running = match server::start(eng.clone(), port) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("keystone: {}", e);
            std::process::exit(1);
        }
    };
    println!("Keystone engine {} listening on {}", keystone_core::VERSION, running.url);
    println!("Data: {}", eng.data_dir.display());
    // Warm the caches the first screen needs.
    let warm = eng.clone();
    std::thread::spawn(move || {
        warm.seats(false);
        audit::start_scan(&warm);
    });
    if flag(args, "--open") {
        let open_target = format!("{}/#ks_token={}", running.url.trim_end_matches('/'), eng.auth.admin_token);
        if let Err(e) = keystone_core::util::open_url(&open_target) {
            eprintln!("keystone: {}", e);
        }
    }
    loop {
        std::thread::park();
    }
}

fn cmd_audit(args: &[String]) {
    let days = opt(args, "--days").and_then(|d| d.parse().ok()).unwrap_or(30);
    let eng = engine();
    eprintln!("Scanning local agent logs (first run reads everything; later runs only what changed)…");
    if let Err(e) = audit::scan_blocking(&eng) {
        eprintln!("scan warning: {}", e);
    }
    let rep = audit::report(&eng, days, opt(args, "--provider").as_deref().unwrap_or("all"));
    if flag(args, "--json") {
        println!("{}", serde_json_pretty(&rep));
        return;
    }
    let g = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
    let money = |v: &serde_json::Value| match v.get("cost").and_then(|x| x.as_f64()) {
        Some(c) if c > 0.0 => format!("  ${:.2}", c),
        _ => String::new(),
    };
    let t = &rep["totals"];
    println!("\n=== Keystone audit: last {} days (from {}) ===\n", days, rep["from"].as_str().unwrap_or(""));
    println!(
        "Requests {}   Sessions {}   Cache hit {:.1}%{}",
        g(t, "requests"),
        g(t, "sessions"),
        t["cache_hit"].as_f64().unwrap_or(0.0) * 100.0,
        if t["priced"] == true { format!("   API-equivalent ${:.2}", t["cost"].as_f64().unwrap_or(0.0)) } else { String::new() }
    );
    println!(
        "Input {}   Cache write {}   Cache read {}   Output {}\n",
        fmt_tokens(g(t, "input")),
        fmt_tokens(g(t, "cache_write")),
        fmt_tokens(g(t, "cache_read")),
        fmt_tokens(g(t, "output"))
    );
    println!("By model:");
    for m in rep["models"].as_array().into_iter().flatten().take(10) {
        println!(
            "  {:<8} {:<34} {:>9} tokens  {:>7} req  {:>5.1}% hit{}",
            m["provider"].as_str().unwrap_or(""),
            m["model"].as_str().unwrap_or(""),
            fmt_tokens(g(m, "total")),
            g(m, "requests"),
            m["cache_hit"].as_f64().unwrap_or(0.0) * 100.0,
            money(m)
        );
    }
    println!("\nTop projects:");
    for p in rep["projects"].as_array().into_iter().flatten().take(8) {
        println!("  {:<40} {:>9} tokens{}", p["project"].as_str().unwrap_or(""), fmt_tokens(g(p, "total")), money(p));
    }
    println!("\nBiggest context injectors (tool output fed back to the model):");
    for x in rep["tools"].as_array().into_iter().flatten().take(8) {
        println!("  {:<8} {:<28} {:>9} tokens  {:>6} calls", x["provider"].as_str().unwrap_or(""), x["tool"].as_str().unwrap_or(""), fmt_tokens(g(x, "result_tokens")), g(x, "calls"));
    }
    println!("\nHeaviest sessions:");
    for s in rep["sessions"].as_array().into_iter().flatten().take(6) {
        println!(
            "  {:<8} {:<30} {:>6} req  peak ctx {:>7}  {:>9} tokens{}",
            s["provider"].as_str().unwrap_or(""),
            s["project"].as_str().unwrap_or(""),
            g(s, "requests"),
            fmt_tokens(g(s, "peak_ctx")),
            fmt_tokens(g(s, "total")),
            money(s)
        );
    }
    println!("\nFindings:");
    for i in rep["insights"].as_array().into_iter().flatten() {
        println!("  [{}] {}", i["level"].as_str().unwrap_or(""), i["title"].as_str().unwrap_or(""));
    }
    println!();
}

fn serde_json_pretty(v: &serde_json::Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// Run a command, capture stdout+stderr in arrival order, print the compressed view.
fn cmd_run(args: &[String]) {
    let rest: Vec<String> = match args.iter().position(|a| a == "--") {
        Some(i) => args[i + 1..].to_vec(),
        None => args.to_vec(),
    };
    if rest.is_empty() {
        usage();
    }
    // Resolve through PATH ourselves so .cmd/.bat shims work; fall back to the platform shell.
    let mut cmd = match which(&rest[0]).or_else(|| Some(PathBuf::from(&rest[0])).filter(|p| p.is_file())) {
        Some(p) => {
            let mut c = std::process::Command::new(p);
            c.args(&rest[1..]);
            c
        }
        None => {
            let line = rest.join(" ");
            if cfg!(windows) {
                let mut c = std::process::Command::new("cmd");
                c.args(["/C", &line]);
                c
            } else {
                let mut c = std::process::Command::new("sh");
                c.args(["-c", &line]);
                c
            }
        }
    };
    cmd.stdin(Stdio::inherit()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("keystone run: couldn't start `{}`: {}", rest[0], e);
            std::process::exit(127);
        }
    };
    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut threads = vec![];
    let pump = |mut r: Box<dyn Read + Send>, buf: Arc<Mutex<Vec<u8>>>| {
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = r.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                buf.lock().unwrap().extend_from_slice(&chunk[..n]);
            }
        })
    };
    if let Some(o) = child.stdout.take() {
        threads.push(pump(Box::new(o), buf.clone()));
    }
    if let Some(e) = child.stderr.take() {
        threads.push(pump(Box::new(e), buf.clone()));
    }
    let status = child.wait();
    for t in threads {
        let _ = t.join();
    }
    let code = status.ok().and_then(|s| s.code()).unwrap_or(1);
    let raw = String::from_utf8_lossy(&buf.lock().unwrap()).to_string();
    let f = filter::compress(&raw, 120);
    println!("{}", f.text);
    if f.out_lines < f.in_lines {
        // Keep the full log in a unique file so parallel agents never clobber each other's log,
        // and also refresh `last.log` for convenience.
        let dir = keystone_core::util::data_dir().join("runs");
        let _ = std::fs::create_dir_all(&dir);
        let cleaned = keystone_core::security::redact_secrets(&filter::clean(&raw).join("\n"));
        let log = dir.join(format!("run-{}.log", keystone_core::util::new_id("r")));
        let _ = keystone_core::security::write_restricted_file(&log, &cleaned);
        let _ = keystone_core::security::write_restricted_file(&dir.join("last.log"), &cleaned);
        println!(
            "[keystone: showed {} of {} lines, about {} tokens saved; exit code {}; full log: {}]",
            f.out_lines,
            f.in_lines,
            fmt_tokens(f.in_tokens - f.out_tokens),
            code,
            log.display()
        );
    } else if code != 0 {
        println!("[keystone: exit code {}]", code);
    }
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}

fn cmd_slice(args: &[String]) {
    if args.len() < 2 {
        usage();
    }
    let target = &args[1];
    let res = match target.split_once('-') {
        Some((a, b)) if a.parse::<usize>().is_ok() && b.parse::<usize>().is_ok() => outline::read_lines(&args[0], a.parse().unwrap(), b.parse().unwrap()),
        _ => outline::read_symbol(&args[0], target),
    };
    match res {
        Ok(t) => print!("{}", t),
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    }
}

fn cmd_optimize(args: &[String]) {
    let dir = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| ".".into());
    let dir = std::fs::canonicalize(&dir).map(|p| p.to_string_lossy().trim_start_matches(r"\\?\").to_string()).unwrap_or(dir);
    let s = optimizer::scan(&dir);
    println!("Repo token-diet: {}", dir);
    println!("Stacks: {}", s["stacks"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default());
    println!(
        "{} files visible to agents (~{} tokens). Guard rails would shield ~{} tokens.\n",
        s["files_seen"],
        fmt_tokens(s["tokens_seen"].as_i64().unwrap_or(0)),
        fmt_tokens(s["tokens_shielded"].as_i64().unwrap_or(0))
    );
    for r in s["rules"].as_array().into_iter().flatten().take(20) {
        println!("  {:<34} {:>8} tokens  {}", r["pattern"].as_str().unwrap_or(""), fmt_tokens(r["tokens"].as_i64().unwrap_or(0)), r["why"].as_str().unwrap_or(""));
    }
    println!();
    for a in s["actions"].as_array().into_iter().flatten() {
        println!("  [{}] {} -> {}", if a["done"] == true { "done" } else { "todo" }, a["title"].as_str().unwrap_or(""), a["file"].as_str().unwrap_or(""));
    }
    if flag(args, "--apply") {
        let ids: Vec<String> = s["actions"].as_array().into_iter().flatten().filter_map(|a| a["id"].as_str().map(|x| x.to_string())).collect();
        match optimizer::apply(&dir, &ids) {
            Ok(v) => println!("\nWrote: {}", v["written"]),
            Err(e) => {
                eprintln!("apply failed: {}", e);
                std::process::exit(1);
            }
        }
    } else {
        println!("\nRun again with --apply to write these files.");
    }
}

fn cmd_hook(args: &[String]) {
    let Some(which_hook) = args.first().map(|s| s.as_str()) else { usage() };
    let rest = &args[1..];
    let project_id = opt(rest, "--project");
    let cwd = opt(rest, "--cwd").map(PathBuf::from);
    let mut stdin_buf = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin_buf);
    let eng = engine();
    let (code, stdout_msg, stderr_msg) = match which_hook {
        "pre-tool" => guardrails::run_hook_pre_tool_interactive(&eng.store, project_id.as_deref(), cwd.as_deref(), &stdin_buf),
        "post-edit" => {
            let (c, m) = guardrails::run_hook_post_edit(&eng.store, project_id.as_deref(), cwd.as_deref(), &stdin_buf);
            (c, String::new(), m)
        }
        _ => usage(),
    };
    if !stdout_msg.is_empty() {
        println!("{}", stdout_msg);
    }
    if !stderr_msg.is_empty() {
        eprintln!("{}", stderr_msg);
    }
    std::process::exit(code);
}

fn cmd_browser(args: &[String]) {
    let Some(sub) = args.first().map(|s| s.as_str()) else {
        eprintln!(
            "Usage: keystone browser <open <url> [--new-tab] | screenshot [--full] | console [--errors] [--clear] | \
             network [--failed] [--body <id>] [--clear] | click <selector> | type <text> [--selector <s>] [--clear] [--submit] | \
             press <key> | hover <selector> | scroll <dy> | select <selector> <val> | upload <selector> <file...> | \
             wait [--selector <s>] [--text <t>] | emulate [--mobile|--width N --height N|--color-scheme dark|light|--reset] | \
             read [--selector <s>] | eval <js> | tabs | back | forward | reload | hard-reload | focus <tab> | devtools | close>"
        );
        std::process::exit(2);
    };
    let rest = &args[1..];
    let data_dir = keystone_core::util::data_dir();
    let tab_id = opt(rest, "--tab").unwrap_or_default();
    let res = match sub {
        "open" | "navigate" => {
            let Some(raw) = rest.iter().find(|a| !a.starts_with("--")) else {
                eprintln!("Usage: keystone browser open <url> [--new-tab]");
                std::process::exit(2);
            };
            match browser::normalize_http_url(raw) {
                Ok(url) => browser::call_remote(
                    &data_dir,
                    "open",
                    serde_json::json!({ "url": url, "new_tab": flag(rest, "--new-tab"), "dock": true }),
                ),
                Err(e) => Err(e),
            }
        }
        "screenshot" | "shot" => {
            let mut r = browser::call_remote(
                &data_dir,
                "screenshot",
                serde_json::json!({ "full_page": flag(rest, "--full") || flag(rest, "--full-page"), "tab_id": tab_id }),
            );
            // Strip giant base64 blob from CLI stdout unless `--base64` was asked for.
            if !flag(rest, "--base64") {
                if let Ok(ref mut v) = r {
                    if let Some(obj) = v.as_object_mut() {
                        obj.remove("base64");
                    }
                }
            }
            r
        }
        "console" => {
            let level = if flag(rest, "--errors") {
                "error".to_string()
            } else {
                opt(rest, "--level").unwrap_or_else(|| "all".into())
            };
            browser::call_remote(
                &data_dir,
                "console",
                serde_json::json!({ "level": level, "clear": flag(rest, "--clear"), "tab_id": tab_id }),
            )
        }
        "network" => browser::call_remote(
            &data_dir,
            "network",
            serde_json::json!({
                "failed_only": flag(rest, "--failed"),
                "request_id": opt(rest, "--body").unwrap_or_default(),
                "clear": flag(rest, "--clear"),
                "tab_id": tab_id,
            }),
        ),
        "click" => {
            let pos: Vec<&String> = rest.iter().filter(|a| !a.starts_with("--")).collect();
            let mut params = serde_json::json!({
                "tab_id": tab_id,
                "button": opt(rest, "--button").unwrap_or_else(|| "left".into()),
                "click_count": opt(rest, "--count").and_then(|v| v.parse::<i64>().ok()).unwrap_or(1),
            });
            if let Some(t) = opt(rest, "--text") {
                params["text"] = serde_json::json!(t);
            } else if pos.len() >= 2 && pos[0].parse::<f64>().is_ok() && pos[1].parse::<f64>().is_ok() {
                params["x"] = serde_json::json!(pos[0].parse::<f64>().unwrap());
                params["y"] = serde_json::json!(pos[1].parse::<f64>().unwrap());
            } else if let Some(sel) = pos.first() {
                params["selector"] = serde_json::json!(sel);
            } else {
                eprintln!("Usage: keystone browser click <selector | x y | --text <label>>");
                std::process::exit(2);
            }
            browser::call_remote(&data_dir, "click", params)
        }
        "hover" => {
            let pos: Vec<&String> = rest.iter().filter(|a| !a.starts_with("--")).collect();
            let mut params = serde_json::json!({ "tab_id": tab_id });
            if pos.len() >= 2 && pos[0].parse::<f64>().is_ok() && pos[1].parse::<f64>().is_ok() {
                params["x"] = serde_json::json!(pos[0].parse::<f64>().unwrap());
                params["y"] = serde_json::json!(pos[1].parse::<f64>().unwrap());
            } else if let Some(sel) = pos.first() {
                params["selector"] = serde_json::json!(sel);
            }
            browser::call_remote(&data_dir, "hover", params)
        }
        "scroll" => {
            let dy = rest.iter().find(|a| !a.starts_with("--")).and_then(|s| s.parse::<f64>().ok()).unwrap_or(500.0);
            browser::call_remote(
                &data_dir,
                "scroll",
                serde_json::json!({ "delta_y": dy, "selector": opt(rest, "--selector").unwrap_or_default(), "tab_id": tab_id }),
            )
        }
        "type" => {
            let text = rest.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
            browser::call_remote(
                &data_dir,
                "type",
                serde_json::json!({
                    "text": text,
                    "selector": opt(rest, "--selector").unwrap_or_default(),
                    "clear": flag(rest, "--clear"),
                    "submit": flag(rest, "--submit"),
                    "tab_id": tab_id,
                }),
            )
        }
        "press" => {
            let Some(key) = rest.iter().find(|a| !a.starts_with("--")) else {
                eprintln!("Usage: keystone browser press <key>");
                std::process::exit(2);
            };
            browser::call_remote(&data_dir, "press", serde_json::json!({ "key": key, "tab_id": tab_id }))
        }
        "select" => {
            let pos: Vec<&String> = rest.iter().filter(|a| !a.starts_with("--")).collect();
            if pos.len() < 2 {
                eprintln!("Usage: keystone browser select <selector> <value>");
                std::process::exit(2);
            }
            browser::call_remote(
                &data_dir,
                "select",
                serde_json::json!({ "selector": pos[0], "value": pos[1], "tab_id": tab_id }),
            )
        }
        "upload" => {
            let pos: Vec<&String> = rest.iter().filter(|a| !a.starts_with("--")).collect();
            if pos.len() < 2 {
                eprintln!("Usage: keystone browser upload <selector> <file...>");
                std::process::exit(2);
            }
            let files: Vec<String> = pos[1..].iter().map(|s| (*s).clone()).collect();
            browser::call_remote(&data_dir, "upload", serde_json::json!({ "selector": pos[0], "files": files, "tab_id": tab_id }))
        }
        "wait" => browser::call_remote(
            &data_dir,
            "wait",
            serde_json::json!({
                "selector": opt(rest, "--selector").unwrap_or_default(),
                "text": opt(rest, "--text").unwrap_or_default(),
                "url_contains": opt(rest, "--url").unwrap_or_default(),
                "state": opt(rest, "--state").unwrap_or_else(|| "visible".into()),
                "timeout_ms": opt(rest, "--timeout").and_then(|v| v.parse::<u64>().ok()).unwrap_or(10_000),
                "tab_id": tab_id,
            }),
        ),
        "emulate" => {
            let mut params = serde_json::json!({ "tab_id": tab_id, "reset": flag(rest, "--reset") });
            if flag(rest, "--mobile") {
                params["width"] = serde_json::json!(390);
                params["height"] = serde_json::json!(844);
                params["mobile"] = serde_json::json!(true);
                params["device_scale_factor"] = serde_json::json!(2.0);
            }
            if let Some(w) = opt(rest, "--width").and_then(|v| v.parse::<i64>().ok()) {
                params["width"] = serde_json::json!(w);
            }
            if let Some(h) = opt(rest, "--height").and_then(|v| v.parse::<i64>().ok()) {
                params["height"] = serde_json::json!(h);
            }
            if let Some(cs) = opt(rest, "--color-scheme") {
                params["color_scheme"] = serde_json::json!(cs);
            }
            browser::call_remote(&data_dir, "emulate", params)
        }
        "tabs" | "status" => browser::call_remote(&data_dir, "tabs", serde_json::json!({})),
        "read" => browser::call_remote(
            &data_dir,
            "read",
            serde_json::json!({ "selector": opt(rest, "--selector").unwrap_or_default(), "tab_id": tab_id }),
        ),
        "eval" => {
            let script = rest.join(" ");
            if script.trim().is_empty() {
                eprintln!("Usage: keystone browser eval <javascript>");
                std::process::exit(2);
            }
            browser::call_remote(&data_dir, "eval", serde_json::json!({ "script": script }))
        }
        "back" | "forward" | "reload" | "devtools" | "focus" => {
            let target = if sub == "focus" && tab_id.is_empty() {
                rest.first().cloned().unwrap_or_default()
            } else {
                tab_id
            };
            browser::call_remote(&data_dir, "action", serde_json::json!({ "action": sub, "tab_id": target }))
        }
        "hard-reload" | "hard_reload" => {
            browser::call_remote(&data_dir, "action", serde_json::json!({ "action": "hard_reload", "tab_id": tab_id }))
        }
        "lighthouse" | "lh" => {
            let mut url = rest.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
            if url.is_empty() {
                if let Ok(snap) = browser::call_remote(&data_dir, "tabs", serde_json::json!({})) {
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
            if url.is_empty() {
                Err("Usage: keystone browser lighthouse [url] [--desktop] [--categories performance,accessibility,best-practices,seo]".into())
            } else {
                let preset = if flag(rest, "--desktop") { "desktop" } else { "mobile" };
                let categories: Vec<String> = opt(rest, "--categories")
                    .map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
                    .unwrap_or_default();
                let api_url = browser::discover_api_url(&data_dir);
                lighthouse::run_audit(&data_dir, &api_url, &url, preset, &categories)
            }
        }
        "comments" => {
            let url = opt(rest, "--url").unwrap_or_default();
            browser::call_remote(&data_dir, "comments", serde_json::json!({ "url": url }))
        }
        "close" => browser::call_remote(&data_dir, "close", serde_json::json!({ "tab_id": tab_id })),
        _ => {
            eprintln!("Unknown browser subcommand: {}", sub);
            std::process::exit(2);
        }
    };
    match res {
        Ok(v) => println!("{}", serde_json_pretty(&v)),
        Err(e) => {
            eprintln!("keystone browser: {}", e);
            std::process::exit(1);
        }
    }
}

fn cmd_image(args: &[String]) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    if matches!(sub, "--help" | "-h" | "help") {
        println!("Usage: keystone image <status | generate \"<prompt>\" [--out path] [--provider auto|codex_cli|gemini_cli|openrouter|gemini|openai|local] [--model id] [--aspect 16:9] [--size 2K] [--transparent] [--ref path]>");
        return;
    }
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    let eng = engine();
    match sub {
        "status" | "models" => {
            println!("{}", serde_json_pretty(&media::status(&eng)));
        }
        "generate" | "gen" | "edit" => {
            // Collect non-flag positional args (skipping values after option flags).
            let value_flags = ["--out", "-o", "--provider", "--model", "--aspect", "--aspect-ratio", "--size", "--ref", "-i"];
            let mut prompt_parts: Vec<String> = vec![];
            let mut refs: Vec<String> = vec![];
            let mut i = 0;
            while i < rest.len() {
                let a = &rest[i];
                if a == "--ref" || a == "-i" {
                    if let Some(v) = rest.get(i + 1) {
                        refs.push(v.clone());
                    }
                    i += 2;
                    continue;
                }
                if value_flags.contains(&a.as_str()) {
                    i += 2;
                    continue;
                }
                if a.starts_with("--") {
                    i += 1;
                    continue;
                }
                prompt_parts.push(a.clone());
                i += 1;
            }
            let prompt = prompt_parts.join(" ").trim().to_string();
            if prompt.is_empty() {
                eprintln!("Usage: keystone image generate \"<prompt>\" [--out path] [--provider auto|codex_cli|gemini_cli|openrouter|gemini|openai|local] [--model id] [--aspect 16:9] [--size 2K] [--transparent] [--ref path]");
                std::process::exit(2);
            }
            let req = media::GenerateRequest {
                prompt,
                provider: opt(rest, "--provider").unwrap_or_default(),
                model: opt(rest, "--model").unwrap_or_default(),
                aspect_ratio: opt(rest, "--aspect").or_else(|| opt(rest, "--aspect-ratio")).unwrap_or_default(),
                image_size: opt(rest, "--size").unwrap_or_default(),
                transparent: flag(rest, "--transparent"),
                output_path: opt(rest, "--out").or_else(|| opt(rest, "-o")).unwrap_or_default(),
                reference_images: refs,
                include_base64: false,
            };
            match media::generate(&eng, req) {
                Ok(v) => println!("{}", serde_json_pretty(&v)),
                Err(e) => {
                    eprintln!("keystone image: {}", e);
                    std::process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("Unknown image subcommand: {} (use `generate` or `status`)", sub);
            std::process::exit(2);
        }
    }
}

fn cmd_desktop(args: &[String]) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    if matches!(sub, "--help" | "-h" | "help") {
        println!(
            "Usage: keystone desktop <status | screenshot [--annotate] [--grid] [--window title] [--monitor N] | \
             mouse <move|click|double_click|right_click|drag|scroll> [x y [to_x to_y]] | click <x> <y> | \
             type <text> [--clear] [--paste] [--submit] | key <combo> | \
             windows <list|focus|minimize|maximize|restore|close> [--title t] [--process p] | \
             inspect [--window title] [--query q] | click-element [--id N | --name n] [--text t] [--submit] | \
             launch <app|url> | clipboard <read|write [text]> | wait [ms] [--window title] [--screenshot]>"
        );
        return;
    }
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    let data_dir = keystone_core::util::data_dir();
    let res = match sub {
        "status" => computer::call_remote(&data_dir, "status", serde_json::json!({})),
        "screenshot" | "shot" => {
            let mut params = serde_json::json!({
                "annotate": flag(rest, "--annotate"),
                "grid": flag(rest, "--grid"),
                "full_res": flag(rest, "--full-res"),
                "window_title": opt(rest, "--window").unwrap_or_default(),
            });
            if let Some(m) = opt(rest, "--monitor") {
                if let Ok(idx) = m.parse::<i64>() {
                    params["monitor"] = serde_json::json!(idx);
                } else {
                    params["monitor"] = serde_json::json!(m);
                }
            }
            let mut r = computer::call_remote(&data_dir, "screenshot", params);
            if !flag(rest, "--base64") {
                if let Ok(ref mut v) = r {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("base64");
                    }
                }
            }
            r
        }
        "mouse" | "click" => {
            let action = if sub == "click" {
                "click".to_string()
            } else {
                rest.first().cloned().unwrap_or_else(|| "click".into())
            };
            let nums: Vec<f64> = rest.iter().filter_map(|a| a.parse::<f64>().ok()).collect();
            let mut params = serde_json::json!({
                "action": action,
                "button": opt(rest, "--button").unwrap_or_else(|| "left".into()),
                "coord_space": opt(rest, "--space").unwrap_or_else(|| "image".into()),
            });
            if nums.len() >= 2 {
                params["x"] = serde_json::json!(nums[0]);
                params["y"] = serde_json::json!(nums[1]);
            }
            if nums.len() >= 4 {
                params["to_x"] = serde_json::json!(nums[2]);
                params["to_y"] = serde_json::json!(nums[3]);
            }
            if let Some(dy) = opt(rest, "--dy").and_then(|v| v.parse::<i64>().ok()) {
                params["delta_y"] = serde_json::json!(dy);
            }
            computer::call_remote(&data_dir, "mouse", params)
        }
        "type" => {
            let text = rest.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
            computer::call_remote(
                &data_dir,
                "type",
                serde_json::json!({
                    "text": text,
                    "clear": flag(rest, "--clear"),
                    "paste": flag(rest, "--paste"),
                    "submit": flag(rest, "--submit"),
                }),
            )
        }
        "key" | "press" => {
            let key = rest.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
            computer::call_remote(&data_dir, "key", serde_json::json!({ "key": key }))
        }
        "windows" => {
            let op = rest.first().filter(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| "list".into());
            computer::call_remote(
                &data_dir,
                "windows",
                serde_json::json!({
                    "action": op,
                    "title": opt(rest, "--title").unwrap_or_default(),
                    "process": opt(rest, "--process").unwrap_or_default(),
                    "filter": opt(rest, "--filter").unwrap_or_default(),
                }),
            )
        }
        "inspect" => computer::call_remote(
            &data_dir,
            "inspect",
            serde_json::json!({
                "window_title": opt(rest, "--window").unwrap_or_default(),
                "query": opt(rest, "--query").unwrap_or_default(),
            }),
        ),
        "click-element" | "click_element" => {
            let mut params = serde_json::json!({
                "name": opt(rest, "--name").unwrap_or_default(),
                "control_type": opt(rest, "--type").unwrap_or_default(),
                "window_title": opt(rest, "--window").unwrap_or_default(),
                "type_text": opt(rest, "--text").unwrap_or_default(),
                "submit": flag(rest, "--submit"),
            });
            if let Some(id) = opt(rest, "--id").and_then(|v| v.parse::<i64>().ok()) {
                params["element_id"] = serde_json::json!(id);
            }
            computer::call_remote(&data_dir, "click_element", params)
        }
        "launch" => {
            let target = rest.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
            computer::call_remote(&data_dir, "launch", serde_json::json!({ "target": target }))
        }
        "clipboard" => {
            let op = rest.first().cloned().unwrap_or_else(|| "read".into());
            let text = rest.get(1).cloned().unwrap_or_default();
            computer::call_remote(&data_dir, "clipboard", serde_json::json!({ "action": op, "text": text }))
        }
        "wait" => {
            let ms = rest.first().and_then(|v| v.parse::<i64>().ok()).unwrap_or(700);
            let mut r = computer::call_remote(
                &data_dir,
                "wait",
                serde_json::json!({
                    "ms": ms,
                    "window_title": opt(rest, "--window").unwrap_or_default(),
                    "screenshot": flag(rest, "--screenshot"),
                    "annotate": flag(rest, "--annotate"),
                }),
            );
            if let Ok(ref mut v) = r {
                if let Some(so) = v.get_mut("screenshot").and_then(|x| x.as_object_mut()) {
                    so.remove("base64");
                }
            }
            r
        }
        other => Err(format!("Unknown desktop subcommand: {}", other)),
    };
    match res {
        Ok(v) => println!("{}", serde_json_pretty(&v)),
        Err(e) => {
            eprintln!("keystone desktop: {}", e);
            std::process::exit(1);
        }
    }
}

fn cmd_update(args: &[String]) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    if matches!(sub, "--help" | "-h" | "help") {
        println!(
            "Usage: keystone update [status | check | download | apply | config]\n\n\
             Options for `config`:\n  \
               --repo <owner/repo>          GitHub repository hosting releases\n  \
               --manifest-url <url>         Custom latest.json manifest URL\n  \
               --channel <stable|beta>      Release channel\n  \
               --public-key <base64|hex>    Ed25519 public key for signature verification\n  \
               --auto-check <true|false>    Check automatically in the background\n  \
               --auto-download <true|false> Auto-download verified updates\n\
             Options for `status|check|download|apply`:\n  \
               --json                       Output raw JSON"
        );
        return;
    }
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    let as_json = flag(args, "--json");
    let eng = engine();

    match sub {
        "config" => {
            let mut body = serde_json::Map::new();
            if let Some(v) = opt(rest, "--repo") {
                body.insert("repo".into(), serde_json::json!(v));
            }
            if let Some(v) = opt(rest, "--manifest-url") {
                body.insert("manifest_url".into(), serde_json::json!(v));
            }
            if let Some(v) = opt(rest, "--channel") {
                body.insert("channel".into(), serde_json::json!(v));
            }
            if let Some(v) = opt(rest, "--public-key") {
                body.insert("public_key".into(), serde_json::json!(v));
            }
            if let Some(v) = opt(rest, "--auto-check") {
                body.insert("auto_check".into(), serde_json::json!(v == "true" || v == "1"));
            }
            if let Some(v) = opt(rest, "--auto-download") {
                body.insert("auto_download".into(), serde_json::json!(v == "true" || v == "1"));
            }
            match updater::save_config(&eng, &serde_json::Value::Object(body)) {
                Ok(snap) => {
                    if as_json {
                        println!("{}", serde_json_pretty(&serde_json::json!(snap)));
                    } else {
                        println!(
                            "Update config saved · repo={} · channel={} · auto_check={} · auto_download={}",
                            if snap.config.repo.is_empty() { "(none)" } else { &snap.config.repo },
                            snap.config.channel,
                            snap.config.auto_check,
                            snap.config.auto_download
                        );
                    }
                }
                Err(e) => {
                    eprintln!("keystone update config: {}", e);
                    std::process::exit(1);
                }
            }
        }
        "status" => {
            let snap = eng.updater.snapshot(&eng);
            if as_json {
                println!("{}", serde_json_pretty(&serde_json::json!(snap)));
            } else {
                println!("Keystone v{} ({})", snap.current_version, snap.platform);
                println!("  Source:   {}", if !snap.config.manifest_url.is_empty() { &snap.config.manifest_url } else if !snap.config.repo.is_empty() { &snap.config.repo } else { "(not configured)" });
                println!("  Channel:  {}", snap.config.channel);
                println!("  State:    {}", snap.state);
                if let Some(rel) = &snap.latest {
                    println!("  Latest:   v{}", rel.version);
                }
            }
        }
        "check" => match updater::check_now(&eng) {
            Ok(snap) => {
                if as_json {
                    println!("{}", serde_json_pretty(&serde_json::json!(snap)));
                } else if let Some(rel) = &snap.latest {
                    if snap.state == "available" {
                        println!("Update available: v{} -> v{} ({})", snap.current_version, rel.version, rel.asset_name);
                        if !rel.notes.is_empty() {
                            println!("\n{}\n", rel.notes);
                        }
                        println!("Run `keystone update apply` to download, verify, and install.");
                    } else {
                        println!("Keystone v{} is up to date (latest: v{}).", snap.current_version, rel.version);
                    }
                } else {
                    println!("No update source configured. Set one with `keystone update config --repo owner/repo`.");
                }
            }
            Err(e) => {
                eprintln!("keystone update check: {}", e);
                std::process::exit(1);
            }
        },
        "download" => match updater::download_blocking(&eng) {
            Ok(snap) => {
                if as_json {
                    println!("{}", serde_json_pretty(&serde_json::json!(snap)));
                } else {
                    println!("Downloaded & verified update -> {}", snap.staged_path);
                }
            }
            Err(e) => {
                eprintln!("keystone update download: {}", e);
                std::process::exit(1);
            }
        },
        "apply" | "install" => {
            let snap = match updater::download_blocking(&eng) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("keystone update apply: {}", e);
                    std::process::exit(1);
                }
            };
            match updater::apply_update(&eng, None) {
                Ok(v) => {
                    if as_json {
                        println!("{}", serde_json_pretty(&v));
                    } else {
                        println!(
                            "Applying Keystone v{} (replacing {})...",
                            snap.latest.as_ref().map(|r| r.version.as_str()).unwrap_or(""),
                            v["target"].as_str().unwrap_or("")
                        );
                    }
                }
                Err(e) => {
                    eprintln!("keystone update apply: {}", e);
                    std::process::exit(1);
                }
            }
        }
        other => {
            eprintln!("Unknown update subcommand: {} (use status, check, download, apply, or config)", other);
            std::process::exit(2);
        }
    }
}

fn cmd_design(args: &[String]) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("show");
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let name = cwd.file_name().and_then(|s| s.to_str()).unwrap_or("Project");
    match sub {
        "scan" | "learn" => {
            let save = flag(args, "--save") || flag(args, "--apply");
            match design_system::scan_and_optionally_save(&cwd, name, save, opt(args, "--path").as_deref()) {
                Ok(v) => {
                    if flag(args, "--json") {
                        println!("{}", serde_json_pretty(&v));
                    } else {
                        println!("{}", v["markdown"].as_str().unwrap_or(""));
                        if save {
                            eprintln!("Saved style system to {}", v["path"].as_str().unwrap_or("DESIGN.md"));
                        }
                    }
                }
                Err(e) => {
                    eprintln!("keystone design scan: {}", e);
                    std::process::exit(1);
                }
            }
        }
        "show" | "get" => {
            let v = design_system::inspect_project(&cwd, name);
            if flag(args, "--json") {
                println!("{}", serde_json_pretty(&v));
            } else {
                println!("{}", v["markdown"].as_str().unwrap_or(""));
            }
        }
        other => {
            eprintln!("Unknown design subcommand: {} (use scan [--save] or show)", other);
            std::process::exit(2);
        }
    }
}

fn cmd_web(args: &[String]) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    let eng = engine();
    let res = match sub {
        "status" => Ok(web::status(&eng, None)),
        "search" => {
            let mut query_parts = vec![];
            let mut domains = vec![];
            let mut max_results: Option<u64> = None;
            let mut freshness: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--domain" | "--domains" | "-d" => {
                        if let Some(v) = rest.get(i + 1) {
                            domains.extend(web::parse_domain_list(v));
                            i += 2;
                            continue;
                        }
                    }
                    "--max" | "--max-results" | "-n" => {
                        if let Some(v) = rest.get(i + 1).and_then(|x| x.parse::<u64>().ok()) {
                            max_results = Some(v);
                            i += 2;
                            continue;
                        }
                    }
                    "--freshness" | "-f" => {
                        if let Some(v) = rest.get(i + 1) {
                            freshness = Some(v.clone());
                            i += 2;
                            continue;
                        }
                    }
                    a if !a.starts_with("--") => query_parts.push(a.to_string()),
                    _ => {}
                }
                i += 1;
            }
            let query = query_parts.join(" ");
            if query.trim().is_empty() {
                eprintln!("Usage: keystone web search \"<query>\" [--domain example.com] [--max 6] [--freshness day|week|month|year]");
                std::process::exit(2);
            }
            let mut payload = serde_json::json!({
                "query": query,
                "domains": domains,
                "seat": "cli",
            });
            if let Some(n) = max_results {
                payload["max_results"] = serde_json::json!(n);
            }
            if let Some(f) = freshness {
                payload["freshness"] = serde_json::json!(f);
            }
            web::call_remote_or_local(&eng, "search", payload)
        }
        "fetch" => {
            let Some(url) = rest.iter().find(|a| !a.starts_with("--")).cloned() else {
                eprintln!("Usage: keystone web fetch <https://...> [--max-chars 12000]");
                std::process::exit(2);
            };
            let mut payload = serde_json::json!({ "url": url, "seat": "cli" });
            if let Some(mc) = opt(rest, "--max-chars").and_then(|v| v.parse::<u64>().ok()) {
                payload["max_chars"] = serde_json::json!(mc);
            }
            web::call_remote_or_local(&eng, "fetch", payload)
        }
        other => Err(format!("Unknown web subcommand: {} (use search, fetch, or status)", other)),
    };
    match res {
        Ok(v) => println!("{}", serde_json_pretty(&v)),
        Err(e) => {
            eprintln!("keystone web: {}", e);
            std::process::exit(1);
        }
    }
}

fn cmd_memory(args: &[String]) {
    let Some(sub) = args.first().map(|s| s.as_str()) else {
        eprintln!("Usage: keystone memory <save|search|list>");
        std::process::exit(2);
    };
    let rest = &args[1..];
    let eng = engine();
    let cwd = std::env::current_dir().ok();
    let matched_proj = cwd.as_ref().and_then(|c| {
        let norm_c = c.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
        eng.store.list_projects().into_iter().find(|p| {
            let norm_p = p.path.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
            norm_c == norm_p || norm_c.starts_with(&format!("{}/", norm_p))
        })
    });

    match sub {
        "save" => {
            let title = opt(rest, "--title").unwrap_or_default();
            let body = opt(rest, "--body").unwrap_or_default();
            if title.trim().is_empty() || body.trim().is_empty() {
                eprintln!("Usage: keystone memory save --title \"...\" --body \"...\" [--kind invariant|decision|gotcha|working|note] [--files \"a.ts,b.ts\"] [--tags \"...\"] [--pinned] [--global]");
                std::process::exit(2);
            }
            if memory::looks_like_secret(&title) || memory::looks_like_secret(&body) {
                eprintln!("keystone memory: refused to save secret/token material.");
                std::process::exit(1);
            }
            let force_global = flag(rest, "--global");
            let scope = if force_global {
                "global".to_string()
            } else {
                matched_proj.as_ref().map(|p| p.id.clone()).unwrap_or_else(|| "global".into())
            };
            let git_sha = matched_proj
                .as_ref()
                .filter(|_| scope != "global")
                .and_then(|p| git::head_info(&p.path))
                .map(|(sha, _)| sha)
                .unwrap_or_default();
            let mut kind = opt(rest, "--kind").unwrap_or_else(|| "decision".into());
            let mut pinned = flag(rest, "--pinned");
            if scope == "global" && !force_global {
                pinned = false;
                if kind == "invariant" {
                    kind = "decision".into();
                }
            }
            match memory::upsert_dedup(
                &eng.store,
                &store::MemoryInput {
                    scope,
                    kind,
                    title,
                    body,
                    tags: opt(rest, "--tags").unwrap_or_default(),
                    pinned,
                    files: opt(rest, "--files").unwrap_or_default(),
                    git_sha,
                    confidence: Some(1.0),
                    expires_at: 0,
                    source_thread: String::new(),
                },
            ) {
                Ok((m, merged)) => println!("{}", serde_json_pretty(&serde_json::json!({ "ok": true, "merged": merged, "memory": m }))),
                Err(e) => {
                    eprintln!("keystone memory: {}", e);
                    std::process::exit(1);
                }
            }
        }
        "search" => {
            let query: Vec<String> = rest.iter().filter(|a| !a.starts_with("--")).cloned().collect();
            let q = query.join(" ");
            let scope = matched_proj.as_ref().map(|p| p.id.as_str());
            let hits = eng.store.search_memories(&memory::fts_query(&q), scope, 12);
            println!("{}", serde_json_pretty(&serde_json::json!({ "count": hits.len(), "memories": hits })));
        }
        "list" => {
            let scope = if flag(rest, "--all") { None } else { matched_proj.as_ref().map(|p| p.id.as_str()) };
            let notes = eng.store.list_memories_filtered(scope, false);
            println!("{}", serde_json_pretty(&serde_json::json!({ "count": notes.len(), "memories": notes })));
        }
        other => {
            eprintln!("Unknown memory subcommand: {} (use save, search, or list)", other);
            std::process::exit(2);
        }
    }
}

fn cmd_ask(args: &[String]) {
    let eng = engine();
    let mut payload = if let Some(raw_json) = opt(args, "--json") {
        match serde_json::from_str::<serde_json::Value>(&raw_json) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("keystone ask: invalid --json payload: {}", e);
                std::process::exit(2);
            }
        }
    } else {
        // Positional question string
        let mut q_parts: Vec<String> = vec![];
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if matches!(a.as_str(), "--header" | "--options" | "--placeholder" | "--title" | "--thread") {
                i += 2;
                continue;
            }
            if matches!(a.as_str(), "--multi" | "--no-other") {
                i += 1;
                continue;
            }
            q_parts.push(a.clone());
            i += 1;
        }
        let question = q_parts.join(" ").trim().to_string();
        if question.is_empty() {
            eprintln!("Usage: keystone ask \"<question>\" [--header \"...\"] [--options \"Opt A|Opt B\"] [--multi] [--placeholder \"...\"] | --json '<json>'");
            std::process::exit(2);
        }
        let options: Vec<serde_json::Value> = opt(args, "--options")
            .unwrap_or_default()
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|lbl| serde_json::json!({ "label": lbl, "description": "" }))
            .collect();
        serde_json::json!({
            "title": opt(args, "--title").unwrap_or_default(),
            "questions": [{
                "id": "q1",
                "header": opt(args, "--header").unwrap_or_default(),
                "question": question,
                "multi_select": flag(args, "--multi"),
                "allow_other": !flag(args, "--no-other"),
                "placeholder": opt(args, "--placeholder").unwrap_or_default(),
                "options": options,
            }]
        })
    };
    if let Some(obj) = payload.as_object_mut() {
        if let Some(tid) = opt(args, "--thread").or_else(|| std::env::var("KEYSTONE_THREAD_ID").ok()) {
            if !tid.trim().is_empty() {
                obj.insert("thread_id".into(), serde_json::Value::String(tid));
            }
        }
        if let Ok(pid) = std::env::var("KEYSTONE_PROJECT_ID") {
            if !pid.trim().is_empty() {
                obj.insert("project_id".into(), serde_json::Value::String(pid));
            }
        }
        if let Ok(seat) = std::env::var("KEYSTONE_SEAT") {
            if !seat.trim().is_empty() {
                obj.insert("seat".into(), serde_json::Value::String(seat));
            }
        }
    }
    match approvals::call_ask_remote(&eng.data_dir, payload) {
        Ok(res) => println!("{}", serde_json_pretty(&res)),
        Err(e) => {
            eprintln!("keystone ask: {}", e);
            std::process::exit(1);
        }
    }
}

fn cmd_security(args: &[String]) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("scan");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    if sub != "scan" {
        eprintln!("Usage: keystone security scan [--path <dir>] [--mode full|secrets|trust|deps] [--external] [--json]");
        std::process::exit(2);
    }
    let dir = opt(rest, "--path")
        .or_else(|| rest.iter().find(|a| !a.starts_with("--")).cloned())
        .unwrap_or_else(|| ".".into());
    let mode = opt(rest, "--mode").unwrap_or_else(|| "full".into());
    let external = flag(rest, "--external");
    let root = std::fs::canonicalize(&dir).unwrap_or_else(|_| PathBuf::from(&dir));
    let report = security::scan_repo(&root, &mode, external);
    if flag(rest, "--json") {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
        return;
    }
    let crit = report["summary"]["critical"].as_u64().unwrap_or(0);
    let high = report["summary"]["high"].as_u64().unwrap_or(0);
    let med = report["summary"]["medium"].as_u64().unwrap_or(0);
    let low = report["summary"]["low"].as_u64().unwrap_or(0);
    println!(
        "\n=== Keystone security scan ({}) : {} ===\nFiles scanned: {}   Critical: {}   High: {}   Medium: {}   Low: {}\n",
        report["mode"].as_str().unwrap_or(&mode),
        report["root"].as_str().unwrap_or(""),
        report["files_scanned"].as_u64().unwrap_or(0),
        crit,
        high,
        med,
        low
    );
    let ext_tools: Vec<&str> = report["external_tools_run"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    if !ext_tools.is_empty() {
        println!("External scanners run: {}\n", ext_tools.join(", "));
    }
    let findings = report["findings"].as_array().cloned().unwrap_or_default();
    if findings.is_empty() {
        println!("No security issues detected.");
    } else {
        for f in &findings {
            let file = f["file"].as_str().unwrap_or("");
            let line = f["line"].as_u64().unwrap_or(0);
            let loc = if line > 0 { format!("{}:{}", file, line) } else { file.to_string() };
            println!(
                "  [{:<8}] {:<12} {} — {}",
                f["severity"].as_str().unwrap_or("info").to_uppercase(),
                f["category"].as_str().unwrap_or(""),
                loc,
                f["title"].as_str().unwrap_or("")
            );
            if let Some(detail) = f["detail"].as_str().filter(|s| !s.is_empty()) {
                println!("             {}", detail);
            }
            if let Some(fix) = f["remediation"].as_str().filter(|s| !s.is_empty()) {
                println!("             Fix: {}", fix);
            }
        }
    }
    println!();
    if crit > 0 {
        std::process::exit(1);
    }
}

fn cmd_seats() {
    let eng = engine();
    for s in eng.seats(true) {
        println!(
            "{:<16} {:<10} {}{}",
            s.name,
            if s.installed { "installed" } else { "missing" },
            if s.version.is_empty() { s.path.clone() } else { format!("{}  ({})", s.version, s.path) },
            if s.note.is_empty() { String::new() } else { format!("\n{:16} {}", "", s.note) }
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().cloned() else { usage() };
    let rest = &args[1..];
    match cmd.as_str() {
        "serve" => cmd_serve(rest),
        "audit" => cmd_audit(rest),
        "run" => cmd_run(rest),
        "outline" => match rest.first().map(|p| outline::render_outline(p)) {
            Some(Ok(t)) => print!("{}", t),
            Some(Err(e)) => {
                eprintln!("{}", e);
                std::process::exit(1);
            }
            None => usage(),
        },
        "slice" => cmd_slice(rest),
        "optimize" => cmd_optimize(rest),
        "hook" => cmd_hook(rest),
        "design" => cmd_design(rest),
        "browser" => cmd_browser(rest),
        "web" => cmd_web(rest),
        "ask" => cmd_ask(rest),
        "memory" => cmd_memory(rest),
        "desktop" => cmd_desktop(rest),
        "image" => cmd_image(rest),
        "update" => cmd_update(rest),
        "security" => cmd_security(rest),
        "seats" => cmd_seats(),
        "mcp" => mcp::serve_stdio_with_options(&engine(), flag(rest, "--deferred")),
        "--version" | "-V" | "version" => println!("keystone {}", keystone_core::VERSION),
        _ => usage(),
    }
}
