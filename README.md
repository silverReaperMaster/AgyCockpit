<div align="center">
  <img src="plugin/assets/logo.svg" width="84" height="84" alt="AgyCockpit Radar Emblem" />

  <h1>AgyCockpit</h1>
  <p><b>Calm, OS-Level Human &harr; Agent Collaboration Suite for Google Antigravity</b></p>
  <p><i>Built with the help of Google Gemini models.</i></p>
  <p>
    Zero-focus-steal Direct2D peripheral HUD &bull; 1-click <code>ask_architect</code> Option A/B interrupts &bull; Cross-project Switchboard &amp; <code>&lt; 15 ms</code> FTS5 search &bull; <code>&lt; 2 ms</code> live <code>TODOS.md</code> &amp; <code>SIDETRACKS.md</code> sync &bull; 10-minute token-burn radar
  </p>
</div>

---

## Why I Built This (A Small Note on Giving Back)

I haven't been in the habit of publishing open-source projects before—most of my engineering happens quietly across deep-tech systems work and day-to-day life. Lately, though, it felt like the right time to give something back to the community.

**AgyCockpit** started as a small personal tool I built to **lower the cognitive cost of working with several parallel AI agents at once**.

When you run 5–10 concurrent agent sessions across half a dozen repositories, the bottleneck stops being how fast a model writes code and becomes **human working memory and context-switching friction**:
- Left sidebars turn into identical walls of 60+ bright green finished chats that outshine the 2 threads actually doing active work.
- Agents pause mid-turn on small architectural forks while you're deep in another codebase—or resting away from the keyboard—leaving open loops buzzing in the back of your mind.
- Traditional notifications, Electron overlays, and ticking Pomodoro countdown timers **steal window focus and inject artificial rush pressure**, fracturing hyperfocus instead of protecting it.

Instead of fighting human neurology with raw willpower, I built an external cognitive instrument panel around four quiet rules:

1. **Active work pops; finished work whispers.** Conversations carry deterministic per-project color spines (`🔴 🟠 🟡 🟢 🔵 🟣 🟤`) and luminance-graded lifecycle states (`⚡[WORK]`, `📐[PLAN]`, `💬[CHAT]`, `⏸️[HOLD]`, monochrome `✓[DONE]`). Finished threads stay visible briefly for review, then sink automatically into **Archived** after `> 5h` while protecting an **Active-Project `1-chat floor`** so active folders never vanish.
2. **Interrupt only on crisp Option A vs. Option B forks—and never steal window focus.** Agents call `ask_architect` to surface a bounded **Option A vs. Option B** decision (with a clear recommendation) on a native Win32 Direct2D glass strip (`WS_EX_NOACTIVATE` + `MA_NOACTIVATE`) on Monitor 2. One click answers the waiting Tokio `oneshot` channel in-turn *without* deactivating your Monitor-1 editor, terminal, or fullscreen game; if you're away, it parks cleanly into the inbox.
3. **Zero-guilt `< 20` active focus cap & per-project `SIDETRACKS.md`.** Working memory stays locked on **Top 3 Focus** tasks (`TODOS.md`), while mid-build tangents get parked in `< 2 ms` into each repository's `SIDETRACKS.md` with zero-hop `conversation://` resume chips.
4. **Calm peripheral instruments—zero countdown timers.** No ticking clocks. A neutral monochrome 10-minute token-burn sparkline (`5 × 2m` buckets), active coordinator slot count, and `/compact` cold-cache cues let you steer quota and context health at a glance.

---

## Live Application Tour

### 1. Monitor-2 Zero-Focus-Steal Direct2D HUD (`agy-hud`)

Hardware-accelerated **Win32 + Direct2D + DirectWrite + DirectComposition** topmost glass strip (`0%` idle GPU, `0 Hz` redraw when quiet). Clicking buttons, toggling drawers, or checking off tasks **never steals keyboard or mouse focus** from your primary monitor.

#### Live `ask_architect` Option A / Option B Interrupt
![Monitor-2 HUD — Live ask_architect Option A/B Card](assets/screenshots/hud-ask-architect.png)

#### Active Chats & Main-Project Priority Drawer (`★ Main` vs. `↪ SIDE` + `RENAMED` & `/compact` Cues)
![Monitor-2 HUD — Active Chats & Main Priority Drawer](assets/screenshots/hud-active-chats.png)

#### 10-Minute Token Burn & Subagent Tree Drawer
![Monitor-2 HUD — 10-Minute Token Burn & Subagent Drawer](assets/screenshots/hud-token-burn.png)

---

### 2. In-IDE Tri-View MCP Apps (`agy-cockpit-server` on `:4320`)

Three SEP-1865 MCP App views served from a single zero-bloat Rust binary (`agy-cockpit-server`) directly inside Antigravity's full-page canvas and side pane:

#### Zone 1 — Projects Switchboard & `< 15 ms` FTS5 Conversation Search (`open_projects`)
Toggle which repositories stay active in your Left Sidebar vs. cleanly parked, sweep stale `> 5h DONE` chats (with `1-chat floor` safety), and search hundreds of historical threads in `< 15 ms` via read-only SQLite FTS5.

![Projects Switchboard & FTS5 Search](assets/screenshots/projects-switchboard.png)

#### Zone 2 — Cross-Project Todos & Sidetracks Checklist (`open_todos` & `manage_todos`)
Synced atomically in `< 2 ms` across `TODOS.md`, active repositories' `SIDETRACKS.md`, AI agent tool calls, and the Monitor-2 HUD Todo Drawer.

![Cross-Project Todo Checklist & Project Sidetracks](assets/screenshots/todos-checklist.png)

#### Zone 3 — Side-Pane Attention Radar (`open_cockpit`)
Compact `aux_pane` companion showing live `ask_architect` Option A/B cards, chats waiting on human reply, North-Star Focus Anchor, and token-burn guardrails.

<div align="center">
  <img src="assets/screenshots/attention-radar.png" width="560" alt="Side-Pane Attention Radar" />
</div>

---

## Architecture & Systems Mechanics

```mermaid
flowchart LR
  subgraph IDE["Google Antigravity IDE"]
    Hooks["Plugin Lifecycle Hooks\n(SessionStart / PostToolUse / Stop)"]
    Agent["Parallel AI Agents\n(MCP Client)"]
    Views["Tri-View MCP Apps\n(projects / todos / radar)"]
  end

  subgraph Daemon["agy-cockpit-server (Rust / Axum :4320)"]
    Broker["Tokio oneshot Broker\n(ask_architect A/B)"]
    Watcher["Win32 ReadDirectoryChangesW\n(Non-recursive <2ms sync)"]
    Catalog["Read-Only FTS5 & Transcript Scanner\n(Incremental mtime+size cache)"]
    DB[("~/.agy-cockpit/cockpit.db\n(Local prefs, focus & asks)")]
  end

  subgraph Disk["Local Markdown & IDE State"]
    Todos["TODOS.md + <repo>/SIDETRACKS.md"]
    Brain["~/.gemini/antigravity/\n(summaries.db + transcripts)"]
  end

  HUD["agy-hud (Win32 Direct2D)\nWS_EX_TOPMOST | WS_EX_NOACTIVATE"]

  Hooks -->|Lifecycle hook & auto-boot| Daemon
  Agent <-->|Streamable HTTP /mcp| Broker
  Agent <-->|manage_todos / set_main_project| Daemon
  Views <-->|SSE + MCP App RPC| Daemon
  HUD <-->|Loopback SSE /api/events| Daemon
  Watcher <--> Todos
  Watcher --> Brain
  Catalog --> Brain
  Daemon <--> DB
```

### Key Engineering Invariants

- **Zero-Crate Win32 HUD (`hud/`):** Depends only on `windows`, `serde`, and `serde_json` (zero `tokio` or webview runtime). Recovers automatically from `DXGI_ERROR_DEVICE_REMOVED` / GPU driver resets and coalesces passive refreshes (`0 Hz` idle, `5 Hz` ceiling).
- **Non-Recursive Kernel Watchers (`server/src/fs_watcher.rs`):** Uses raw Win32 `ReadDirectoryChangesW` (`bWatchSubtree = 0` on project roots) so heavy `cargo build` or `git` churn never floods file notifications.
- **Lock-Free Shadow Hotswap (`hotswap.rs`):** Both `agy-cockpit-server` and `agy-hud` stage and run from `~/.agy-cockpit/bin/`, leaving `target/release/` unlocked on Windows NTFS (`0` `LNK1104` linker errors) and hot-restarting in `< 200 ms` once a rebuilt binary settles (automatically deferred while any live `ask_architect` waiter is in-flight).

---

## Security & Antigravity ToS Boundaries (Hard Red Lines)

AgyCockpit is built strictly on Antigravity's **supported customization surfaces**—plugins, lifecycle hooks, and a local MCP server—and explicitly respects **Item 6 of the [Google Antigravity Terms of Service](https://antigravity.google/terms)**. Every boundary below is enforced in code and verifiable directly in the source:

| Boundary (Red Line) | Enforced Invariant | Source Reference |
| :--- | :--- | :--- |
| **Zero OAuth, Account Credentials, or Model Proxying** | Never reads, stores, forwards, or proxies Google OAuth tokens, refresh tokens, `state.vscdb`, OS keychains, API keys, or model inference streams. | [`server/src/main.rs`](server/src/main.rs), [`server/src/mcp_server.rs`](server/src/mcp_server.rs) |
| **Zero Runtime Modification or Process Scraping** | Never patches, hooks, or injects into Antigravity binaries/Electron resources, and never inspects running processes or command lines (`Get-Process`, `OpenProcess`, WMI). | Repo-wide (zero process/memory inspection) |
| **Documented Local API Only** | Calls only the documented local loopback `product.v1.ConversationService` methods (`ListConversations`, `GetConversation`, `CreateConversation`, `UpdateConversation`)—never undocumented internal RPCs. | [`server/src/antigravity_rpc.rs`](server/src/antigravity_rpc.rs) |
| **RAM-Only Ephemeral Session Pairing** | Accepts `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` only from Antigravity's own plugin lifecycle hook, holds them strictly in process RAM (`Debug`-redacted, non-serializable, never persisted to SQLite/disk, legacy tables scrubbed on boot), and never exposes them in HTTP, SSE, MCP payloads, or logs. | [`server/src/store.rs`](server/src/store.rs), [`server/src/routes_security.rs`](server/src/routes_security.rs) |
| **Read-Only Antigravity Filesystem Access** | Reads **only** four local Antigravity metadata paths, strictly read-only: `~/.gemini/antigravity/conversation_summaries.db` (`SQLITE_OPEN_READ_ONLY`), `~/.gemini/antigravity/annotations/*.pbtxt`, `~/.gemini/antigravity/brain/<id>/.system_generated/logs/transcript.jsonl`, and `~/.gemini/config/projects/*.json`. Never reads `~/.gemini/config/config.json` or credential files, and never writes under `~/.gemini/` (all AgyCockpit state stays inside `~/.agy-cockpit/`). | [`server/src/agy_catalog.rs`](server/src/agy_catalog.rs), [`server/src/agy_annotations.rs`](server/src/agy_annotations.rs), [`server/src/agy_transcript_scan.rs`](server/src/agy_transcript_scan.rs) |
| **Strict Loopback & Zero Outbound Network** | Rejects non-loopback `ls_address` targets (`ip().is_loopback()`), enforces `Host`/`Origin` + per-install `X-Agy-Token` on `127.0.0.1:4320`, and makes zero outbound internet calls or telemetry requests. | [`server/src/antigravity_rpc.rs`](server/src/antigravity_rpc.rs), [`server/src/routes_security.rs`](server/src/routes_security.rs) |

---

## MCP Tools & UI Surfaces

| Tool | Kind | Purpose |
| :--- | :--- | :--- |
| `ask_architect` | Agent Tool | Holds a live Option A vs. Option B decision card open on the Desktop HUD and Radar (`timeout_secs`, default `90s`) for a 1-click same-turn answer; parks cleanly on timeout. |
| `manage_todos` | Agent Tool | Atomic `< 2 ms` `read` / `add` / `check` / `uncheck` / `edit` / `promote_top` / `drop` / `clear_done` across `TODOS.md` and per-project `SIDETRACKS.md`. |
| `set_main_project` | Agent Tool | Pins or clears your current **Main Priority Project**, highlighting main-project threads on the HUD and badging off-priority threads (`↪ SIDE`). |
| `set_chat_status` | Agent Tool | Sets deterministic SHA-256 project color circles, lifecycle badges (`WORK`/`PLAN`/`CHAT`/`TODO`/`HOLD`/`INFO`/`DONE`/`CLOSED`), frozen topics, optional `keep`, and `RENAMED` HUD cues. |
| `set_hud` | Agent Tool | Shows, hides, or toggles compact pill mode on the floating Desktop HUD (`agy-hud.exe`) directly from any chat. |
| `open_projects` | MCP App (`global`) | Opens the full-page **Projects Switchboard** & `< 15 ms` FTS5 conversation search (with 1-click color spine picker & `⚙️ Settings`). |
| `open_todos` | MCP App (`global` + `aux_pane`) | Opens the interactive **Todo & Sidetracks Checklist** (auto-defaults to `~/.agy-cockpit/TODOS.md`). |
| `open_cockpit` | MCP App (`aux_pane`) | Opens the side-pane **Attention Radar** & `⚙️ Settings`. |

### Everyday Chat Commands (How Agents Interact with AgyCockpit)

Once the **AgyCockpit** plugin is enabled in Antigravity, you can steer the floating HUD, focus queue, and chat spines directly from any conversation in plain English:

| What You Say in Any Chat | MCP Tool Called | What Happens Immediately |
| :--- | :--- | :--- |
| *"Show the HUD"* / *"Open the bar"* | `set_hud(enabled: true, minimized: false)` | Launches or wakes the floating Desktop HUD (`agy-hud`) as the full bar without stealing focus. |
| *"Minimize the HUD to a pill"* | `set_hud(enabled: true, minimized: true)` | Collapses the HUD into a compact floating pill (click anywhere on the pill to expand). |
| *"Hide the HUD"* / *"Close the bar"* | `set_hud(enabled: false)` | Cleanly hides/exits the floating HUD and persists `hud_enabled = false` so the watchdog won't respawn it until you ask for it again. |
| *"Add 'Ship v0.2.0' to my top todos"* / *"Check off the macOS test todo"* | `manage_todos(op: "add" \| "check" \| ...)` | Updates `TODOS.md` in `< 2 ms` and live-refreshes both the HUD Todo Drawer and in-IDE Checklist. |
| *"Make AgyCockpit my main project"* / *"Clear main project"* | `set_main_project(project \| clear: true)` | Highlights Main Priority Project threads on the HUD Active Chats drawer and badges off-priority threads `↪ SIDE`. |
| *"Keep this chat"* / *"Mark this chat done"* | `set_chat_status(status, topic, keep)` | Updates deterministic project color circles, lifecycle badges (`⚡[WORK]`, `📐[PLAN]`, `❓[WAIT]`, `✓[DONE]`), and `📌 keep` retention. |

> **Manual Controls (Outside Chat):** Click **`⚙`** (top-right on the floating bar) or right-click the bar/tray icon to toggle **Compact Pill**, **Hide Bar**, **Reset Position**, or **Quit HUD** — or launch `~/.agy-cockpit/bin/agy-hud[.exe]` directly to wake the bar immediately.

---

## Build & Local Setup

### Prerequisites
- **Rust** (`1.89+`, edition `2024`)
- **Windows 10 / 11** with Windows SDK (`rc.exe`) **or macOS 13+** (Apple Silicon / Intel with Xcode Command Line Tools) *(Linux overlay backend is on the roadmap)*
- **Node.js** (`20+`) — *optional; `server/assets/cockpit.html` is pre-bundled, so Node is only needed if editing `server/assets/*.mjs`*

### One-Command Install (Recommended)

#### Windows (`x64`)
**From a prebuilt GitHub Release `.zip` (no Rust toolchain needed):** extract `AgyCockpit-<tag>-windows-x64.zip` from [GitHub Releases](https://github.com/silverReaperMaster/AgyCockpit/releases) and run:
```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\install.ps1 -Autostart
```
**From source:** clone the repo and run the same command (builds release binaries automatically if not yet built; Node.js is only needed if editing `server/assets/*.mjs`):
```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\install.ps1 -Autostart
```
This stages `agy-cockpit-server.exe`, `agy-hud.exe`, and `favicon.ico` into `~/.agy-cockpit/`, installs `plugin/` into `~/.gemini/config/plugins/agy-cockpit/`, creates a starter `~/.agy-cockpit/TODOS.md`, generates a local loopback `auth.token`, persists your port in `~/.agy-cockpit/port.cfg`, starts the detached daemon (zero VBScript), and runs `--doctor`.

#### macOS (`Apple Silicon / arm64`)
**From a prebuilt GitHub Release `.tar.gz` (no Rust toolchain needed):** extract `AgyCockpit-<tag>-macos-arm64.tar.gz` from [GitHub Releases](https://github.com/silverReaperMaster/AgyCockpit/releases) and run:
```bash
tar -xzf AgyCockpit-<tag>-macos-arm64.tar.gz
cd AgyCockpit-<tag>-macos-arm64
./agy-cockpit-server --install  # Stages binaries into ~/.agy-cockpit/bin/, installs plugin into ~/.gemini/config/plugins/agy-cockpit/, and creates a local loopback auth.token + starter TODOS.md
./agy-cockpit-server --daemon   # Starts the detached local loopback server on 127.0.0.1:4320 in the background
./agy-cockpit-server --doctor   # Verifies binaries, local loopback auth.token, SQLite DB, plugin files, and live :4320/api/health
```
**From source (Rust `1.89+` + Xcode Command Line Tools):**
```bash
cargo build --release --workspace
./target/release/agy-cockpit-server --install
./target/release/agy-cockpit-server --daemon
./target/release/agy-cockpit-server --doctor
```

Afterwards (on Windows or macOS), enable **AgyCockpit** in Antigravity's **Plugins Manager**, send 1 message in any chat so the lifecycle hook connects your local loopback session, and say **"Show the HUD"** (or launch `~/.agy-cockpit/bin/agy-hud`).

> **How `auth.token` is secured:** Generated locally from the OS CSPRNG (`BCryptGenRandom` on Windows / `/dev/urandom` on macOS & Linux), stored owner-only (`0600` on POSIX) inside `~/.agy-cockpit/auth.token`, accepted strictly on `127.0.0.1` with `Host`/`Origin` DNS-rebinding checks, and never placed in browser URLs or history (standalone browser views exchange a 30s single-use ticket for an `HttpOnly; SameSite=Strict` cookie). It is a local AgyCockpit API password only — never a Google or cloud credential.

### Manual Build & Health Check
```powershell
cargo test --workspace
cargo build --release --workspace
.\target\release\agy-cockpit-server.exe --install
.\target\release\agy-cockpit-server.exe --doctor
```
To rebuild the inlined MCP App UI bundle after modifying `server/assets/*.mjs`:
```powershell
cd server/assets
npm ci
node build_cockpit.mjs
cd ../..
```

---

## Key Controls & Configuration

- **On-Bar `⚙` Menu, Right-Click Menu & Standalone Browser Dashboards:** Click **`⚙`** (top-right on the floating HUD bar) or right-click anywhere on the bar (or tray icon) to open **Attention Radar**, **Projects Switchboard**, **Todos Workspace**, or **Cockpit Settings** directly in your default web browser (`/ui/radar`, `/ui/projects`, `/ui/todos`), toggle auto-archive/close-triage, move monitors, toggle compact pill mode, or click **`Hide Bar`** / **`Quit HUD`**. Browser links exchange a 30-second single-use launch ticket (`POST /api/cockpit/ui_ticket`) for an `HttpOnly; SameSite=Strict` session cookie (`agy_ui_session`) so `auth.token` never enters URLs or browser history.
- **Fixed `AgyCockpit` Title & 12-Hour Focus Auto-Expiry:** The floating HUD bar stays anchored on **`AgyCockpit`** (never silently showing unlabeled todo lines); pinned North-Star Focus anchors show a 1-click `× Focus` pill and auto-expire after `12h`.
- **Single- & Multi-Monitor HiDPI HUD:** Automatically places on your secondary monitor if present (or top-right of your primary monitor on 1-monitor laptops), scales crisply at `125%–200%` DPI (`WM_DPICHANGED`), and re-homes cleanly on monitor unplug (`WM_DISPLAYCHANGE`). Manually launching `agy-hud.exe` re-enables the bar automatically.
- **Opt-In Auto-Archive & Settings (`⚙️`):** Background `> 5h DONE` sweeping and 4-hour Idle Close-Triage default to **`OFF`** on fresh installs (and never offer untagged chats for archiving). Customize `TODOS.md` path, Todo active cap, Frontier Slot Cap, and project color spines inside the UI.
- **Custom Port:** Pass `-Port <u16>` to `scripts\install.ps1` (or `--port <u16>` to `agy-cockpit-server --install`). The port is persisted in `~/.agy-cockpit/port.cfg` and honored automatically across reboots, autostart shortcuts, native `--hook`, MCP App CSP, `agy-hud`, and `--doctor` (with `AGY_COCKPIT_PORT` able to override at runtime).

### Templates (`examples/`)
- [examples/todos-template.md](examples/todos-template.md) — Starter `< 20`-cap `TODOS.md` layout (Top 3 Focus, Active Queue, Recently Done).
- [examples/sidetracks-template.md](examples/sidetracks-template.md) — Starter per-repository `SIDETRACKS.md` layout.
- [examples/cockpit-config-template.json](examples/cockpit-config-template.json) — Example payload for `POST /api/cockpit/config` project spine overrides.

---

## Project Status & Roadmap

> **Shared As-Is from Daily Use:** This tool was built first and foremost to make my own daily multi-agent engineering calmer and sharper. I'm sharing the architecture and source openly in case it helps other builders who juggle parallel agents—or anyone looking for a real-world reference combining **Antigravity Plugins + Lifecycle Hooks + SEP-1865 MCP Apps + a zero-focus-steal Direct2D HUD**.

**Completed for Public Release:**
- [x] **Zero-config project auto-discovery & security hardening:** Removed personal project UUIDs/paths, added strict `Host`/`Origin` + per-install `auth.token` loopback protection, RAM-only session pairing, built-in `set_chat_status` tool, opt-in hygiene, and multi-monitor/HiDPI auto-placement.
- [x] **Native CLI lifecycle utilities & cross-OS hooks:** Added `< 5 ms` `agy-cockpit-server --hook` (wired directly in `plugin/hooks.json` for Windows, macOS, and Linux), `--daemon` (VBScript-free), `title`, `--install`, and `--doctor`, plus MIT `LICENSE`, `SECURITY.md`, `CONTRIBUTING.md`, `CHANGELOG.md`, and GitHub Actions CI.
- [x] **Native macOS `NSPanel` + CoreGraphics HUD (`hud/src/platform/macos/`):** Zero-focus-steal `NSWindowStyleMaskNonactivatingPanel` overlay and CoreGraphics/SF Pro `HudPainter` backend behind `std::sys`-style platform facades (verified live on Apple Silicon arm64).

**Planned Next Steps:**
- [ ] **Linux Native Overlay (`hud/src/platform/linux/`):** Add X11 (`_NET_WM_WINDOW_TYPE_DOCK`) / Wayland (`zwlr-layer-shell-v1`) non-focus HUD backend behind the existing `platform/mod.rs` facade.
- [ ] **Native FSEvents / `inotify` Server Watcher:** Swap the zero-crate `1.5 s` metadata poller in `server/src/platform/portable.rs` for kernel-event watchers on macOS and Linux.

See [CHANGELOG.md](CHANGELOG.md) for the full human-readable history of changes.
