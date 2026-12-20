# Keystone

One workstation for the agent CLIs you already have installed. Keystone drives Claude Code, Codex and others through their own logins, and puts the things that decide what they cost in front of you: which model runs each turn, how much context every request re-sends, what fills that context, and when a fresh thread is cheaper.

It is a local app. Nothing leaves the machine except what the agent CLIs themselves send to their vendors.

Version 0.1. See [docs/KEYSTONE_PROPOSAL.md](docs/KEYSTONE_PROPOSAL.md) for the design this implements, and "What 0.1 leaves out" below for the gap.

## Run it

Prebuilt Windows binaries are in `bin/` (built from this source):

```powershell
.\bin\keystone-desktop.exe
```

opens the desktop app. Or run the engine and use a browser tab:

```powershell
.\bin\keystone.exe serve --open
```

Put `bin\` on your `PATH` so agents can call `keystone run --` and `keystone mcp` (see below).

Keystone finds installed seats on its own. It looks on `PATH` and then in the folders package managers install into (npm's global folder, WinGet links, pnpm, Volta, scoop, Homebrew, nvm, `~/.local/bin`, `~/.bun/bin`), because an app started from the desktop often has an older `PATH` than your terminal. If a CLI lives somewhere else, set its path under Seats and settings.

**Setup, start to finish.** Each seat card has a Set up button (Finish setup, or Sign-in and test once it is ready) that opens a short guided list: install, sign in, check it works. Every step runs the CLI's own command, and the steps that need typing or a browser hand-off run in a terminal inside the dialog, so there is no need to open one yourself.

| Seat | Install | Sign in | Sign out | Test |
| --- | --- | --- | --- | --- |
| Claude Code | `npm install -g @anthropic-ai/claude-code` | `claude auth login` | `claude auth logout` | `claude -p` |
| Codex | `npm install -g @openai/codex` | `codex login`, or `codex login --device-auth` for a one-time code | `codex logout` | `codex exec` |
| Gemini CLI | `npm install -g @google/gemini-cli` | `gemini` (its own first screen; the terminal closes once Google sign-in lands) | from inside the CLI (`/auth`) | `gemini -p` |
| Copilot CLI | `npm install -g @github/copilot` | `copilot login` | from inside the CLI (`/logout`; Open the CLI starts it) | `copilot -p` |
| Ollama | its own install script, shown before it runs | none needed: Start Ollama, then download a model (`ollama pull`) | n/a | `ollama run` |

The card shows what Keystone can tell about each seat: signed in and how (never which account), not signed in, server not running, no models yet. Claude Code and Codex are asked with their status commands; Gemini is read from its credential/account files or API key variable; Copilot CLI is read from its config file login state or GitHub token variable. The test sends one fixed short prompt and uses a few tokens of your plan.

**Install, uninstall, hide.** The Install step is offered when the CLI ships on npm (Claude Code, Codex, Gemini CLI, Copilot CLI) and for Ollama. It shows the exact command, asks first, runs it, and shows what it printed. Uninstall runs `npm uninstall -g <package>` and is only offered for a copy npm installed; a CLI that came from its own installer (the Claude desktop app's bundled copy, Ollama) is left alone, and the card says so. Both change the CLI for every app on the computer, not only Keystone, and neither touches your sign-in or the CLI's settings folder. Hide takes a seat out of Keystone's pickers and list without uninstalling anything; hidden seats sit in a row under the cards and come back with one click.

| Seat | Status in 0.1 |
| --- | --- |
| Claude Code (`claude`) | Works. Streaming, resume, tool calls, per-turn cost, rate-limit windows. Also found when it is only installed inside the Claude desktop app. |
| Codex (`codex`) | Works. Streaming items, resume, tool calls, context size and rate limits from the session file. |
| Ollama | Works as a local chat seat (text only, no tools). |
| Gemini CLI (`gemini`) | Works. Streaming, resume, tool calls, token counts, and `--skip-trust`. Antigravity keeps its data in `~/.gemini` too, but it is a different program: the Gemini CLI needs its own install. |
| Copilot CLI (`copilot`) | Works. GitHub's standalone agent (`@github/copilot`), not the old `gh copilot` extension. Needs a Copilot plan. Streaming, resume, tool permissions, and usage/cache metrics. |
| Antigravity | Detected and listed. It is an IDE with no headless mode, so Keystone can't drive it. |

## What it does

**Workspace.** Projects are folders. Threads are conversations with one seat. Each turn shows the tool calls it made and how many tokens each result added to context, then a footer with requests, cached and fresh input, output, cost and time. The Changes drawer shows `git status` and diffs for the working tree.

**Voice and live chat.** Built directly into the Workspace thread and composer — no separate sidebar. Enable 100% offline **Local neural voice** (**Piper** neural voices + **whisper.cpp** speech-to-text) in one click right from the composer or Settings (~225 MB, zero API keys, zero manual setup). Dictate into the message box (`Alt M`), read any reply aloud with neural-first TTS (**offline Piper**, **Gemini 3.8 Flash-Lite TTS**, **OpenAI TTS**, or custom local TTS), or start **Live voice** (`Alt V`) right inside the active thread. Choose **Talk to `<your selected seat>`** (using the composer's own Seat, Model / Smart Tier, and Permission mode pills), or switch to full-duplex **Gemini 4 Live** (`gemini-4-live`) / **OpenAI Realtime** (`gpt-realtime`), where every spoken turn and tool call persists directly into the same thread and coding tasks dispatch straight to your selected seat.

**Code.** A file tree and a tabbed editor for the current project. The editor is Monaco, the one inside VS Code: syntax colours for the usual languages, find and replace, multiple cursors, minimap, sticky scroll, bracket colours, `F1` for every command. One click previews a file in a reusable tab, two clicks (or an edit) keep it. Tabs reorder by dragging and reopen next time. The tree shows git state (modified, new, ignored), creates, renames and deletes, and re-reads itself every few seconds so files an agent writes appear on their own. An open file that changes on disk reloads if you haven't edited it; if you have, a bar offers the disk version or yours, and a save never silently overwrites a newer file. Compare with last commit shows the file against `HEAD` side by side, still editable. Deleted items go to `~/.keystone/trash` for 7 days and Undo puts them back. Language help is per file: JavaScript and TypeScript get syntax checking and completions from the open file only, not project-wide types.

**Smart Tier.** With the model set to Smart Tier, a local classifier (no tokens spent) sorts each request into light, standard or deep and picks the mapped model. It steps up freely. It only steps down while the thread is under 20k tokens, because a model switch discards the prompt cache; past that it holds the model and tells you a fresh thread would be cheaper. Mappings are editable per seat.

**Budget meter and handoff.** The header meter shows the context every new request re-sends. Past the soft budget (default 120k tokens or 40 turns) it turns amber. Hand off asks the agent for a brief (goal, state, decisions, next steps, gotchas), opens a new thread seeded with it, and leaves the old one intact.

**Memory.** Notes in SQLite with full-text search, scoped to you or to a project. Relevant notes are added to the first message of a new thread only, within a token budget (default 600), so later requests keep a stable cached prefix.

**Spend audit.** Reads `~/.claude/projects` and `~/.codex/sessions` and reports cost or weighted tokens by day, model, project and session; cache hit rate; which tools injected the most context; which files were re-read most; and a short list of findings. Incremental: the first scan reads everything, later scans only what changed. Requests are deduplicated by API message id, so resumed and forked sessions are not double counted.

**Repo diet.** Scans a repository for files that waste context (lockfiles, data dumps, bundles, images, generated code) and writes guard rails: `permissions.deny` Read rules in `.claude/settings.json`, `.geminiignore`, and a short "Token discipline" block in `AGENTS.md` (with `CLAUDE.md` importing it). Every change is previewed, existing content is kept, and Keystone only edits its own marked blocks on later runs.

## Getting around

Press `Ctrl K` (`⌘K` on a Mac) for the command palette: every action, section, project and thread, searchable. `Ctrl /` lists all shortcuts.

| Keys | Does |
| --- | --- |
| `Ctrl K` | Command palette |
| `Alt 1` to `Alt 6` | Workspace, Code, Spend audit, Memory, Repo diet, Seats |
| `Alt N` | New thread |
| `Alt V` | Open or hide Live Voice chat |
| `Alt M` | Dictate into the message box |
| `Alt C` | Show or hide the changes drawer |
| `Ctrl B` | Show or hide the thread list |
| `/` | Jump to the message box |
| `Enter`, `Shift Enter` | Send, new line |
| `↑` in an empty message box | Bring back your last message |
| `Esc` | Stop the agent |
| `F2` | Rename the thread |
| `Ctrl P` | In Code: go to file |
| `Ctrl S` | In Code: save |
| `Alt W` | In Code: close the tab |
| `Ctrl B` | In Code: show or hide the file list |

Right-click works on threads, messages, tool calls, changed files, diffs, memory notes, audit rows, seats, files, editor tabs and the rail. "Mention in a message" on a file, a tab or an editor selection drops its path (and line range) into the message box. Text fields keep the system menu, and `Shift` + right-click always gives the webview's own.

Deleting a thread or a note shows an Undo for eight seconds; the delete only happens once that passes. Anything that writes files or spends a request (applying a repo diet, handing off, removing a project) asks first. A message you were typing is kept per thread and comes back after a restart. Settings save as you change them.

Appearance follows the system by default; the button at the foot of the rail switches between system, light and dark. Motion is reduced when the system asks for that.

## Command line

```
keystone serve [--port 4317] [--open]   engine plus UI on 127.0.0.1
keystone audit [--days 30] [--provider claude|codex] [--json]
keystone run -- <command…>              run a command, print failures and the summary only
keystone outline <file>                 symbols with line ranges
keystone slice <file> <symbol | A-B>    one symbol or a line range
keystone optimize [dir] [--apply]       repo diet from the terminal
keystone seats                          what was detected
keystone mcp                            MCP server on stdio
```

`keystone run --` keeps errors, warnings, failing tests and the head and tail of the output, drops passing-test and progress noise, and saves the full log to `~/.keystone/runs/last.log`. It exits with the command's own exit code.

### Give agents the cheap tools

The MCP server exposes `outline`, `read_symbol`, `read_lines`, `memory_search` and `memory_save`.

Claude Code:

```
claude mcp add keystone -- keystone mcp
```

Codex, in `~/.codex/config.toml`:

```toml
[mcp_servers.keystone]
command = "keystone"
args = ["mcp"]
```

## Where things live

- Data: `~/.keystone/keystone.db` (threads, events, memory, audit index, settings). Override the folder with `KEYSTONE_HOME`.
- Appearance, drafts, panel sizes and the last open thread are kept by the window itself, per address. The desktop app uses `127.0.0.1:4318` (any free port if that one is taken) so they survive restarts; `keystone serve` defaults to 4317.
- The audit only reads the CLIs' logs. It never writes to `~/.claude` or `~/.codex`.
- Prices: built-in list prices for Claude models. Codex models have no built-in price and show weighted tokens (cache reads 0.1×, cache writes 1.25× or 2× for one-hour writes, output 5×) until you add prices under Seats and settings.

## Security model

- The engine listens on `127.0.0.1` only. It rejects requests whose `Host` isn't the loopback address (DNS rebinding), whose `Origin` is another site, or that a browser marks cross-site, and it requires a JSON content type on anything that changes state.
- There is no login. Any program already running as you can call the API, the same programs that could run the agent CLIs directly.
- Keystone never reads or stores CLI credentials. It starts each CLI as a child process and reads its output.
- The file API behind the Code section lists, reads and writes only inside registered project folders. Paths are checked before and after links are resolved, and `.git` is never listed or written.
- Install and Uninstall run one fixed npm command per seat. A request names the seat and nothing else, so the API can't be used to run a command of the caller's choosing.
- The setup terminal is not a general shell. A request names a seat and a step (sign in, sign out, test, and for Ollama install or download a model), and the engine starts that seat's fixed command in a pseudo-terminal; the only free text is an Ollama model name, which is checked against a strict pattern. Terminal ids are random and die with the dialog. What you type there goes to the CLI, not to Keystone's database or logs.
- Ollama's Install step runs the vendor's script straight from ollama.com (`irm https://ollama.com/install.ps1 | iex` on Windows, the `install.sh` equivalent elsewhere). The dialog shows that line and waits for your yes.
- "Show in file explorer" opens the system file manager at a path the engine has checked is inside a registered project. It runs nothing else.
- Agent replies are rendered as sanitized markdown. Links that aren't `http(s)` are shown as text.
- Permission modes map to each CLI's own: Plan only, Edit files (the default), and Full access, which lets the agent run any command without asking.

## Build from source

Needs Rust (stable), Node 20+, and on Windows the MSVC build tools and WebView2.

```
cd ui
npm install
npm run build
cd ..
cargo build --release                       engine and CLI
cargo build --release -p keystone-desktop   desktop app
```

Release binaries embed the UI. Debug builds read `ui/dist` from disk, so `npm run build` is enough to see UI changes. For UI work with hot reload, start `keystone serve` with `KEYSTONE_DEV_ORIGIN=http://localhost:5173` set, then run `npm run dev` in `ui/`.

For an installer, run `npm install` then `npm run build` in `desktop/` (Tauri downloads NSIS the first time). That packaging step has not been run yet; the desktop binary itself has.

On Windows, if the checkout sits under a very long path, the linker can fail with `LNK1104`. Point `CARGO_TARGET_DIR` at a short folder.

Tests: `cargo test`. Type check: `npm run typecheck` in `ui/`.

### Layout

```
crates/core   engine: seats, runner, tiering, memory, audit, optimizer, filter, outline, git, MCP, HTTP API
crates/cli    the keystone binary
desktop/      Tauri v2 shell: runs the engine in-process, shows its UI in a native window
ui/           Vue 3 + Vite front end; icons are Lucide, through one wrapper (ui/src/components/Icon.vue);
              the editor is Monaco, loaded the first time the Code section opens
brand/        marks and icon
```

## Things worth knowing

- Claude Code's plan mode runs Sonnet when Haiku is requested. Keystone reports the model that actually ran.
- Claude Code reports cost as a running total per session. Keystone books per-turn cost from the per-turn usage block when the CLI provides it, and by difference otherwise.
- `.claudeignore` has no effect in Claude Code, which is why repo diet writes `permissions.deny` rules instead.
- Lean mode starts Claude Code without MCP servers and skills. On the machine this was built on, that took a fresh thread from about 34k to 29k tokens.
- Costs are API-equivalent values at list prices. Subscription seats aren't billed per token.

## What 0.1 leaves out

From the proposal, not built yet: project-wide language servers in the editor (types across files, go to definition), an editor split view beside the thread, search across files, a full Git and pull-request panel (0.1 has status and diffs only), the VS Code extension, and Azure-hosted team sync. Hook-based automatic filtering of agent command output is also not wired up; agents use `keystone run --` because the project instructions tell them to.
