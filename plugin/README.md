# AgyCockpit Plugin for Google Antigravity

OS-level Human ↔ Agent collaboration suite built on Antigravity plugins, lifecycle hooks, and SEP-1865 MCP Apps.

## Included Capabilities

- **MCP Tools (`agy-cockpit` on `http://127.0.0.1:4320/mcp`):**
  - `ask_architect` — 1-click Option A vs. Option B interrupts on the floating Desktop HUD and Attention Radar.
  - `manage_todos` — `< 2 ms` cross-project `TODOS.md` & `SIDETRACKS.md` checklist sync.
  - `set_main_project` — Pins or clears your active Main Priority Project on the HUD.
  - `set_chat_status` — Deterministic per-project color spines and lifecycle badges.
  - `set_hud` — Show, hide, or toggle compact pill mode on the Desktop HUD.
- **Tri-View MCP Apps:** `open_projects` (Projects Switchboard + `< 15 ms` FTS5 search), `open_todos` (Todos & Sidetracks), and `open_cockpit` (Side-Pane Attention Radar).
- **Lifecycle Hooks:** `SessionStart`, `PreInvocation`, `PostToolUse`, and `Stop` hooks keep live session state synchronized with the local daemon (`127.0.0.1:4320`).

## Security & ToS Boundaries

- **Zero OAuth or credential access:** Never reads Google OAuth tokens, `state.vscdb`, `~/.gemini/config/config.json`, or OS keychains, and never proxies model streams.
- **Documented local API only:** Calls only `product.v1.ConversationService` (`ListConversations`, `GetConversation`, `CreateConversation`, `UpdateConversation`) strictly over loopback using the RAM-only session nonce passed to the official plugin hook.
- **Read-only Antigravity files:** Reads only `conversation_summaries.db`, `annotations/*.pbtxt`, `transcript.jsonl`, and `projects/*.json` strictly read-only; never writes under `~/.gemini/`.

Full documentation and source: https://github.com/silverReaperMaster/AgyCockpit
