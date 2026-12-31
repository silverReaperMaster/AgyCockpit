# Changelog

All notable changes to **AgyCockpit** (Windows, macOS, server, MCP Apps, and plugin) are documented in this file.

## [0.2.1] - 2026-12-31

### Added
- **Everyday Chat & HUD Control Guide (`README.md`):** Documented natural-language agent commands for starting, minimizing, hiding, and closing the floating HUD (`set_hud`), managing todos (`manage_todos`), setting Main Priority Project (`set_main_project`), and updating chat lifecycle badges (`set_chat_status`), alongside manual `⚙` / right-click controls.

### Fixed
- **Windows CI Socket Determinism (`server/src/cli_ops.rs`):** Drained the full HTTP request body and called `flush()` + `shutdown(Shutdown::Write)` before closing the mock TCP socket in `http_post_classifies_401_as_http_status_not_unreachable`, eliminating Windows loopback `RST` test flakes.

## [0.2.0] - 2026-12-31

### Added
- **Native macOS Support (`NSPanel` + CoreGraphics HUD & POSIX Hook):** Added native macOS zero-focus-steal HUD backend (`hud/src/platform/macos/`), zero-unsafe `File::try_lock` `hud.lock` singleton/liveness probing, POSIX lifecycle hook (`plugin/hooks/agy_cockpit_hook.sh`), cross-platform `--install` POSIX `hooks.json` wiring, and automated `macos-latest` CI verification + `AgyCockpit-<tag>-macos-arm64.tar.gz` GitHub Release packaging.
- **Cross-OS Native `--hook` Dispatch (`plugin/hooks.json`):** Switched all four Antigravity lifecycle hooks (`SessionStart`, `PreInvocation`, `PostToolUse`, `Stop`) to call the native `< 5 ms` `agy-cockpit-server --hook` binary directly across Windows (`cmd /c`) and macOS/Linux (`sh -c`), eliminating PowerShell startup overhead while keeping `agy_cockpit_hook.ps1` and `agy_cockpit_hook.sh` as fallback scripts.
- **Live Unread Tracking & First-Class `❓[WAIT]` Status:** Added read-only `.pbtxt` annotation watching to surface live unread pills/badges (floating unread chats to the top and guarding auto-archive), first-class `❓[WAIT]` lifecycle status with automatic restore on user reply, and folded running workflow/subagent children into parent rows.
- **Plugin Marketplace Readiness (`v1` Schema & Docs):** Aligned `plugin/plugin.json` with `https://antigravity.google/schemas/v1/plugin.json` (`$schema`, `author`, `homepage`, `repository`, `license`, `keywords`), added user-facing `plugin/README.md`, and namespaced the MCP server key to `agy-cockpit` to avoid global collisions.
- **Explicit Antigravity ToS Item 6 Boundaries:** Documented all six hard security/ToS red lines and the exact 4-path read-only Antigravity metadata allowlist in `README.md`.

### Changed & Hardened
- **RAM-Only LS Pairing & IPv4-First Loopback:** Held `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` strictly in process RAM (`Debug`-redacted, non-serializable), scrubbed any legacy `ls_pairing` SQLite tables on boot, and dialed IPv4 `127.0.0.1` first for `localhost` listeners.
- **Windows & Cross-OS HUD / Server Stability:** Enforced HTTP `2xx` error checks in `agy-hud`, matched clicks by `HudAction`, fixed hygiene card hitboxes & DPI width scaling, bound `:4320` before warm-up, cleared stale close-triage cards on boot, disabled `EventSource` credentials in cross-origin MCP App iframe mode, triggered `/compact` bloat cues on latest-turn context (`>= 180K`), ignored status/pin/color-only updates in `RENAMED` cues, and hardened mock-LS socket tests for BSD/macOS.

## [0.1.0] - 2026-12-26 (Initial Public Release)

### Added
- **Tri-View SEP-1865 MCP Apps & Standalone Browser Dashboards (`agy-cockpit-server`):** Full-page Projects Switchboard (`< 15 ms` read-only FTS5 search, 7-color spine picker, empty states), cross-project Focus Queue & `SIDETRACKS.md` checklist (auto-defaults to `~/.agy-cockpit/TODOS.md`, 2-click `Clear Done` confirm, 1-click Undo on drop), and side-pane Attention Radar with shared `⚙️ Settings` panel across all three views — openable both inside Antigravity and directly in your default web browser (`/ui/radar`, `/ui/projects`, `/ui/todos`, `?settings=1`) via single-use launch tickets and `HttpOnly; SameSite=Strict` session cookies.
- **Zero-Focus-Steal Direct2D Desktop HUD (`agy-hud`):** `WS_EX_TOPMOST | WS_EX_NOACTIVATE` overlay with fixed `AgyCockpit` title, 12-hour pinned focus auto-expiry (`× Focus` clear pill), live `ask_architect` Option A/B interrupts, Active Chats & Main Priority drawer, 10-minute token-burn & subagent tree drawer, Todo drawer, persisted `hud_minimized` compact pill (click anywhere to expand), smart single-/multi-monitor placement, narrow/portrait responsive width, per-monitor HiDPI scaling (`WM_DPICHANGED`), monitor-unplug recovery (`WM_DISPLAYCHANGE`), dark hover tooltips, dark `+Todo/Spark` popup, on-bar **`⚙`** menu + right-click context menu (browser links, settings toggles, monitor move, `Hide Bar` vs watchdog-safe `Quit HUD`), and `set_hud` MCP tool.
- **Built-In Chat Color Spines & Lifecycle Tool (`set_chat_status`):** Deterministic SHA-256 project color circles, `[PLAN]`/`[WORK]`/`[CHAT]`/`[TODO]`/`[HOLD]`/`[INFO]`/`[DONE]`/`[CLOSED]` badges, `keep` flag, `recent-renames.json` 10-minute HUD rename cues, and Active-project 1-chat floor protection.
- **Native CLI Utilities:** `< 5 ms` `--hook`, VBScript-free `--daemon`, `title`, upgrade-safe `--install`, and `--doctor`, plus persistent `~/.agy-cockpit/port.cfg` custom port support.
- **Security & OSS Governance:** Strict loopback `Host`/`Origin`/`Sec-Fetch-Site` guards, per-install 256-bit `auth.token` (`X-Agy-Token` + authenticated SSE), opt-in auto-archive & 4h close-triage (default `OFF`, never targets untagged chats), public/third-party model tier classification (`Opus`, `Sonnet`, `Haiku`, `Gemini 2.5 Pro/Flash`, `GPT-5`, `o3`), MIT `LICENSE`, `SECURITY.md`, `CONTRIBUTING.md`, `docs/architecture.md`, CI workflow, and Windows Release packaging workflow.
