# Keystone — Engineering Proposal & Architecture RFC

**Unified AI Engineering Workstation & Token-Efficiency Platform**
*One shared engine. Two frontends: a 1:1 Codex-style native desktop app + a lightweight extension for stock VS Code.*

---

## 1. Executive Summary

Our engineering team relies on **Claude Teams**, **OpenAI Codex**, and **GitHub Copilot** across **Vue / Nuxt / Nitro**, **Python (Airflow)**, **Node / TypeScript**, **Azure Container & Function Apps**, and **PostgreSQL / MSSQL**. While these tools dramatically accelerate delivery, credit and usage burn is climbing rapidly — and our workflow is fragmented across separate apps, CLIs, and VS Code panes.

**Keystone** solves both problems without forcing engineers to give up their preferred environment or adding new API bills:

1. **Unifies every subscription each engineer already has** (**Claude Teams**, **OpenAI Codex**, **GitHub Copilot**, plus optional API/Azure OpenAI/local endpoints) behind a single fast Rust core.
2. **Cuts token & credit burn by 40–65%** by attacking the *actual* measured causes of waste (model over-tiering, full-file & asset dumps, marathon sessions, and noisy build/test/Azure logs) while keeping data 100% local-first.
3. **Serves both camps of engineers equally — without forking VS Code:**
   - **Keystone Desktop:** A clean, 1:1 Codex-style native app (macOS Apple Silicon + Windows) with built-in **VS Code Monaco Editor** and **top-of-the-line Git / GitHub VCS** (branches, Monaco diffs, staging, pull/push, 1-click PRs) for devs who want one calm workspace.
   - **Keystone for VS Code (`.vsix`):** A lightweight companion extension for **stock Microsoft VS Code** so VS Code-loyal devs keep **GitHub Copilot, Pylance, Vue/Volar, and Azure Tools** 100% intact while getting the exact same unified seat router, Smart Tiering, Token-Diet tools, and credit-burn telemetry.

---

## 2. Why Credits Burn Fast (Measured Reality vs. Common Myths)

Before designing Keystone, we audited real local Claude Code and OpenAI Codex session logs (`~/.claude/projects/**/*.jsonl` and `~/.codex/sessions/**/*.jsonl`) to see where tokens actually go rather than guessing:

| Assumption | Measured Reality | Keystone Fix |
|---|---|---|
| *"Prompt caching is probably broken"* | **False.** Claude Code and Codex already achieve **98–99% cache hit rates**. | Preserve prefix stability — don't break what already works. |
| *"Model choice doesn't matter much"* | **Massive burner.** Up to **90%+ of Claude token spend** happens when **Opus** stays locked on for routine edits, greps, and shell commands. | **Smart Tiering:** Automatically routes routine/mechanical turns to **Sonnet / Haiku / Codex Mini** (~80% cheaper) while reserving Opus for deep architecture & gnarly bugs. |
| *"File reads are cheap"* | **Massive burner.** Full-file reads (`Read`) and binary/asset reads inject tens of thousands of tokens per call — and once in history, they get re-billed on every subsequent turn. | **AST Code-Graph & Sliced Reader** + **Stack-Aware `.claudeignore`** (blocks `.nuxt/`, `.output/`, `node_modules/`, `.venv/`, lockfiles, giant `.sql` dumps, and PNGs). |
| *"Long threads are fine if cached"* | **Silent multiplier.** Even at 99% cache hit rate, a 150k-token thread running 200–300 turns multiplies into **30M+ tokens** in a single session. | **Live Context Budget Meter + 1-Click Fresh Handoff:** Flags heavy sessions around 40–60 turns and hands off a crisp summary into a fresh low-token thread. |
| *"Test & build output is minor"* | Verbose `pytest`, Airflow, `nuxt build`, `tsc`, Docker, and `az` CLI logs flood context with thousands of passing lines. | **Output-Compressing Runner & Hooks:** Strips 90%+ of passing noise down to failures and actionable errors before the model ingests it. |

---

## 3. Architectural Decision: Why We Are NOT Forking VS Code

We evaluated forking VS Code (the Cursor / Windsurf approach) and ruled it out for three concrete reasons:

1. **Microsoft blocks proprietary extensions on VS Code forks.** A `code-oss` fork breaks **GitHub Copilot** (which we already pay for), **Pylance** (critical for our Python/Airflow engineers), **Remote-SSH / Dev Containers**, and official **Azure** Marketplace extensions.
2. **High ongoing maintenance tax.** `microsoft/vscode` is ~4M lines of TypeScript/Electron with monthly breaking changes — maintaining a signed Mac + Windows fork requires dedicated headcount.
3. **A shared Rust engine + two frontends gives us 100% of the upside with ~5% of the maintenance:**
   - **VS Code devs** stay in **stock VS Code** with every Marketplace extension untouched.
   - **Codex/Claude-style devs** get a **native Tauri v2 + Monaco desktop app** that is faster and lighter than Electron.

---

## 4. System Architecture

```text
┌─────────────────────────────────────────────────────────────────────────┐
│                         TWO THIN FRONTENDS                              │
│                                                                         │
│  ┌────────────────────────────────┐  ┌────────────────────────────────┐ │
│  │       Keystone Desktop         │  │     Keystone for VS Code       │ │
│  │    (1:1 Codex-Style Native)    │  │    (Stock VS Code .vsix Ext)   │ │
│  │                                │  │                                │ │
│  │ • Projects & Threads Sidebar   │  │ • Runs in Stock MS VS Code     │ │
│  │ • Clean Thread & Composer      │  │ • Keeps Copilot, Pylance,      │ │
│  │ • Toggleable Monaco Editor     │  │   Volar & Azure Tools 100%     │ │
│  │ • Top-Tier Git & GitHub PRs    │  │ • Unified Claude + Codex Panel │ │
│  │ • Built-In Token Audit View    │  │ • Status Bar Token-Diet Meter  │ │
│  └───────────────┬────────────────┘  └───────────────┬────────────────┘ │
└──────────────────┼───────────────────────────────────┼──────────────────┘
                   │          Local IPC / MCP          │
┌──────────────────▼───────────────────────────────────▼──────────────────┐
│                 SHARED RUST ENGINE (keystone-core)                      │
│                                                                         │
│  1. Unified Seat Router                                                 │
│     • Claude Teams Seat (Claude Code CLI stream-json + --resume)        │
│     • OpenAI Codex Seat (codex exec --json + resume)                    │
│     • Optional Direct APIs (Anthropic / OpenAI / Azure OpenAI / Local)  │
│                                                                         │
│  2. Token-Diet & Context Optimizer (Tailored to Our Stack)              │
│     • Smart Model Tiering (Opus -> Sonnet/Haiku on routine turns)       │
│     • Stack-Aware AST Code-Graph & Sliced Symbol Reader                 │
│       (Nuxt/Vue SFCs, Nitro routes, Python/Airflow DAGs, Postgres/MSSQL)│
│     • Compact Command Output Filter (pytest, nuxt, tsc, docker, az)     │
│     • 1-Click Repo Optimizer (.claudeignore + CLAUDE.md / AGENTS.md)    │
│                                                                         │
│  3. Persistent Memory & Offline Spend Auditor                           │
│     • Local SQLite + FTS5 repo & personal memory (Auto-Dream compaction)│
│     • Offline ~/.claude & ~/.codex JSONL spend & cache-hit analyzer     │
│     • Optional Phase 3: Self-Hosted Azure Container App + Postgres Sync │
└─────────────────────────────────────────────────────────────────────────┘
```

---

## 5. Frontend 1: Keystone Desktop (1:1 Codex-Style Workstation)

Designed to feel as calm and focused as Codex/Claude while giving developers **real VS Code code-auditing power** and **top-tier Git/GitHub workflows** in one native binary (`macOS Apple Silicon` + `Windows`):

### Clean 3-Tab Navigation (Zero Clutter)
1. **Workspace (1:1 Codex Layout)**
   - **Left Sidebar:** Remembered multi-project switcher (jump between Nuxt platform, Airflow DAGs, and SQL repos in 1 click) + Threads list with right-click context menus (`Pin`, `Rename`, `Delete`).
   - **Center Pane:** Spacious Codex-style conversation stream, collapsible tool/shell cards, Seat/Model selector (`Claude Sonnet`, `Claude Opus`, `Claude Haiku`, `OpenAI Codex`, `Codex Mini`), `Smart Tier` toggle, permission mode (`Auto edits` / `Ask first` / `Plan only`), live **Context Budget badge**, and **1-Click Fresh Handoff**.
   - **Toggleable Right Code Workbench (`Ctrl+E`):** Full **VS Code Monaco Editor** (60+ languages, offline TS/JSON/CSS/HTML workers, draggable & pinnable tabs, full right-click menus on tabs/files/folders/selections, Format-on-Save via Prettier/Ruff/rustfmt, `Ctrl+P` Quick Open) + **Workspace-Wide Search (`Ctrl+Shift+F`)**.
   - **Collapsible Bottom Drawer (`Ctrl+J`):** Integrated shell (`zsh` on Mac / PowerShell on Windows) + 1-click Verify Tests.
2. **Git & PRs (Top-of-the-Line VCS)**
   - Branch switcher + inline `+ New branch`, `Pull` and `Push` with `↑ahead ↓behind` indicators.
   - Split **Staged** vs **Unstaged** file lists with per-file stage, unstage, discard, and *Open in Monaco*.
   - **Real VS Code Monaco DiffEditor** (side-by-side & inline toggle) with full syntax highlighting for rapid code auditing.
   - AI-drafted commit messages, recent commit log, and **GitHub Pull Requests** (open PR list + 1-click auto-pushed, AI-drafted PR creation via `gh`).
3. **Seats & Audit**
   - Live status of installed local CLIs (`claude`, `codex`, `gh`), Smart Tiering controls, optional API keys, **7d / 30d / 90d Offline Token & Cache Burn Audit**, and **1-Click Repo Token-Diet Optimizer**.

---

## 6. Frontend 2: Keystone for VS Code (Stock VS Code Extension)

For engineers who prefer staying inside **stock Microsoft VS Code**:

- **Zero Fork, Zero Broken Extensions:** Installs as a standard `.vsix` extension directly in stock VS Code. **GitHub Copilot**, **Pylance**, **Vue Official (Volar)**, **Docker**, and **Azure Tools** remain 100% untouched.
- **Unified Agent Sidebar:** Run **Claude Teams** (`Sonnet / Opus / Haiku`) and **OpenAI Codex** side-by-side in one clean panel with Smart Tiering and clickable file/diff links that open natively in VS Code's built-in editor & diff view.
- **Status Bar Token-Budget & Savings Pill:** Shows live thread turn count, estimated context tokens, active tier, and a 1-click **Fresh Handoff** trigger right in the VS Code status bar.
- **Shared MCP Code-Graph & Team Memory:** Auto-registers Keystone's local MCP server in `.vscode/mcp.json` and `.mcp.json` so **both GitHub Copilot Agent Mode and Claude Code** automatically use sliced symbol reads and team repo memory instead of full-file dumps.

---

## 7. Stack-Specific Token-Diet Optimizations (Built for Our Repos)

- **Vue / Nuxt / Nitro:** Auto-ignores `.nuxt/`, `.output/`, `dist/`, `node_modules/`, lockfiles; maps `server/api/**` Nitro routes and `composables/**` auto-imports directly; slices large `.vue` SFCs into `<script setup>`, `<template>`, and `<style>` so agents don't ingest 1,200 lines to change 10 lines of script.
- **Python / Airflow:** Auto-ignores `.venv/`, `__pycache__/`, logs; slices DAG task definitions directly; enforces concise `-q --tb=short` pytest output.
- **PostgreSQL / MSSQL / SQL:** Indexes table schemas, views, and stored procedures so agents inspect exact columns (~300 tokens) instead of reading entire migration histories (30k+ tokens).
- **Azure Container & Function Apps:** Compresses verbose `docker build`, `func`, and `az` CLI JSON output before it enters model context.

---

## 8. Privacy, Security & Billing Model

- **Zero New Vendor Billing:** Drives each engineer's existing **Claude Teams** and **OpenAI Codex** seats via their official authenticated CLIs, and enhances **GitHub Copilot** via standard local MCP.
- **100% Local & Offline by Default:** All code-graph indexes, memory SQLite DBs, and spend audits run locally on the engineer's machine. Source code never leaves our existing approved providers (Anthropic / OpenAI / GitHub).
- **Optional Future Team Sync (Self-Hosted on Our Azure):** In Phase 3, teams can opt into syncing curated repo memories and anonymized token-savings metrics to an internal **Azure Container App + PostgreSQL** instance owned entirely by our company.

---

## 9. Phased Rollout Plan & Success Metrics

| Phase | Timeline | Deliverables | Exit Criteria / Proof |
|---|---|---|---|
| **Phase 0: Baseline Audit** | Week 1 | Run `tools/analyze_ai_spend.py` (included in this zip) on 2–3 engineers' work Macs across our Nuxt & Airflow repos. | Concrete baseline of 30-day tokens, cache hit %, Opus %, and top file/tool burners. |
| **Phase 1: Solo Pilot** | Week 2 | Use **Keystone Desktop** (Mac build) + **Repo Token-Diet** + **Smart Tiering** on live Nuxt/Airflow PRs. | Measurable **40–65% reduction** in tokens per PR with equal or faster shipping speed. |
| **Phase 2: VS Code Ext + Team Pilot** | Weeks 3–4 | Package **`keystone-vscode.vsix`** (stock VS Code) + signed **macOS `.dmg`**, onboard 3–5 engineers across both camps. | Positive feedback from both VS Code-loyal and Codex-style devs; confirmed drop in Claude Teams overage burn. |
| **Phase 3: Optional Azure Sync** | Month 2 | Optional internal **Azure + Postgres** sync for shared repo memory & team-wide savings dashboard. | Shared team architecture/gotcha recall eliminating redundant repo exploration. |

---

## 10. Try the Baseline Audit Today (Included in This Zip)

Any engineer on macOS or Windows can run our zero-dependency, 100% offline audit script right now to see where their last 30 days of Claude Code and Codex tokens went:

```bash
python3 tools/analyze_ai_spend.py --days 30
```

---

## 11. Questions for Team Review

1. **For VS Code-loyal devs:** Does keeping stock VS Code (with Copilot + Pylance + Volar untouched) + adding the lightweight Keystone sidebar/status-bar extension cover your workflow cleanly?
2. **Git / GitHub workflows:** Are there specific Git or PR checks (e.g., Azure DevOps pipelines, PR templates, monorepo commit conventions) you want built into Keystone's VCS panel?
3. **Biggest Nuxt / Airflow / SQL pain points:** Which repos or tasks feel like they burn through your Claude/Codex limits fastest today?
4. **Pilot volunteers:** Who wants to run the 30-second baseline audit script this week and test Phase 1/2?
