# AgyCockpit Architecture

AgyCockpit is a lightweight, local-first OS collaboration suite for Google Antigravity split into two minimal Rust binaries plus a plugin bundle:

1. **`agy-cockpit-server` (`server/`):** Loopback Axum HTTP/SSE/MCP daemon (default `127.0.0.1:4320`), SQLite state store (`~/.agy-cockpit/cockpit.db`), read-only FTS5 conversation search, incremental transcript scanner, non-recursive file watchers, and native CLI utilities (`--daemon`, `--hook`, `title`, `--install`, `--doctor`).
2. **`agy-hud` (`hud/`):** Standalone Win32 + Direct2D + DirectWrite + DirectComposition peripheral overlay (`WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP`). Depends only on `windows`, `serde`, and `serde_json` (`0%` idle GPU, `0 Hz` redraw when quiet).
3. **Antigravity Plugin (`plugin/`):** Manifest, Streamable HTTP MCP config, `AGENTS.md` agent collaboration contract, and lifecycle hook shim (`powershell.exe` delegating to native `agy-cockpit-server --hook`).

## Data Flow

```text
Antigravity IDE
  ├── Lifecycle Hooks (SessionStart / PostToolUse / Stop)
  │     └── agy-cockpit-server --hook -> POST /api/bridge/hook (X-Agy-Token)
  ├── Parallel Agents (MCP Client)
  │     └── POST /mcp (ask_architect, manage_todos, set_main_project, set_chat_status, set_hud)
  ├── Standalone Browser Dashboards (HUD ⚙ menu -> /ui/launch?ticket=...)
  │     └── /ui/radar, /ui/projects, /ui/todos (HttpOnly; SameSite=Strict agy_ui_session cookie)
  └── Tri-View MCP Apps (SEP-1865 sandboxed iframes)
        ├── open_projects (global)  — Projects Switchboard & <15ms FTS5 search
        ├── open_todos (global+aux) — Focus Queue & SIDETRACKS.md checklist
        └── open_cockpit (aux_pane) — Attention Radar & Settings

agy-cockpit-server
  ├── ~/.agy-cockpit/cockpit.db     — Local prefs, project overrides, focus & ask cards
  ├── ~/.agy-cockpit/auth.token     — Per-install 256-bit loopback token (0600 on Unix)
  ├── ~/.agy-cockpit/hud_state.json — Atomic coalesced snapshot watched by agy-hud
  └── ~/.agy-cockpit/recent-renames.json — 10m TTL rename cues written by set_chat_status

agy-hud (Win32 Direct2D)
  ├── Watches hud_state.json via non-recursive ReadDirectoryChangesW (0 idle wakeups)
  ├── Sends user clicks/drags to 127.0.0.1:<port>/api/cockpit/* with X-Agy-Token
  ├── Auto-places on secondary monitor (or primary top-right on 1-monitor setups)
  └── Scales layout, swapchain, and mouse hit-testing cleanly per-monitor (WM_DPICHANGED)
```

## Security & Hygiene Invariants

- Strict loopback `Host` allowlisting blocks DNS rebinding.
- `Origin: null` is rejected on all API/MCP endpoints; only authenticated `GET /api/events?token=<auth.token>` accepts opaque sandboxed MCP App origins for SSE wakeups.
- Standalone browser views (`/ui/radar`, `/ui/projects`, `/ui/todos`) use 30-second single-use launch tickets minted via `POST /api/cockpit/ui_ticket` (`X-Agy-Token` required) and exchanged for an `HttpOnly; SameSite=Strict; Path=/` cookie (`agy_ui_session`); browser `POST /mcp` requests with an `Origin` header require either `X-Agy-Token` or `agy_ui_session`.
- `window.AGY_BOOTSTRAP` separates runtime config identifiers from `{{AGY_*}}` template tokens so server-side substitution never alters JavaScript syntax.
- `AgyCockpit` never reads, stores, forwards, or proxies Google OAuth tokens, account entitlements, or model inference streams; it uses only the documented local loopback `ConversationService` address (`ANTIGRAVITY_LS_ADDRESS`) and ephemeral CSRF session nonce (`ANTIGRAVITY_CSRF_TOKEN`) from lifecycle hooks inside the local daemon (never exposed in HTTP, SSE, MCP responses, logs, or `hud_state.json`).
- Outbound `ConversationService` RPC calls reject non-loopback targets and CRLF characters.
- Auto-archiving (`auto_archive_done`) and 4-hour close-triage (`close_triage_enabled`) default to `false` on fresh installs and never offer untagged conversations as idle-chat archive candidates.
- Active projects preserve a 1-chat floor on archival sweeps (spawning a clean Q&A anchor when closing the last chat explicitly).

## Shadow-Binary Hotswap

Both `agy-cockpit-server` and `agy-hud` copy themselves into `~/.agy-cockpit/bin/` on startup so `target/release/` stays unlocked during `cargo build` on Windows NTFS. When a rebuilt binary settles (2 consecutive identical `(len, mtime)` polls + changed 64-bit FNV-1a hash), the running binary gracefully retires itself via NTFS `.old.exe` rename and spawns the updated build — deferring server restart while any live `ask_architect` waiter is in-flight.
