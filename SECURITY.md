# Security Policy

## Localhost Threat Model

`agy-cockpit-server` binds strictly to `127.0.0.1` (default port `4320`, overridable via `AGY_COCKPIT_PORT` or `--port`). It never listens on `0.0.0.0` or external interfaces.

Key boundaries enforced in code:

- **`Host` header allowlist (DNS-rebinding guard):** Rejects requests whose `Host` header does not match `127.0.0.1`, `localhost`, or `[::1]` on the configured port.
- **Strict `Origin` & `Sec-Fetch-Site` checks:** Rejects `Origin: null`, cross-site fetches, and mismatched loopback ports. Allowed schemes are the configured loopback origin, `vscode-webview://`, and `antigravity://`.
- **Per-install `auth.token`:** On first start, `agy-cockpit-server` generates a 256-bit hex secret in `~/.agy-cockpit/auth.token` (mode `0600` on Unix; owner-only profile ACL on Windows). Mutating and snapshot endpoints under `/api/cockpit/*`, `/api/bridge/*`, and `/api/events` require this token via `X-Agy-Token` (or `?token=` on SSE for sandboxed SEP-1865 MCP App iframes), or a valid standalone browser session cookie (`agy_ui_session`).
- **Ticketed standalone browser sessions:** Opening `/ui/radar`, `/ui/projects`, or `/ui/todos` from the Desktop HUD calls `POST /api/cockpit/ui_ticket` (strictly requiring `X-Agy-Token`) to mint a 30-second single-use launch ticket, exchanged at `/ui/launch` for an `HttpOnly; SameSite=Strict; Path=/` cookie (`agy_ui_session`, SHA-256 derived from `auth.token`). `auth.token` is never placed in URLs, browser history, or standalone HTML. Browser `POST /mcp` calls carrying an `Origin` header require either `X-Agy-Token` or the session cookie.
- **Zero OAuth, Entitlement, or Model-Stream Access (ToS Boundary):** `AgyCockpit` never reads, stores, forwards, or proxies Google OAuth tokens, account entitlements, API keys, or model inference streams. All integration operates solely through documented Antigravity plugin lifecycle hooks, Streamable HTTP MCP, SEP-1865 MCP Apps, and the local loopback `ConversationService` endpoint.
- **Local `ConversationService` loopback nonce isolation:** `AgyCockpit` receives only the documented local loopback `ConversationService` address (`ANTIGRAVITY_LS_ADDRESS`) and ephemeral CSRF session nonce (`ANTIGRAVITY_CSRF_TOKEN`) from plugin lifecycle hooks. They remain strictly inside the local `agy-cockpit-server` runtime and are never serialized into HTTP, SSE, MCP responses, logs, or `hud_state.json`. Outbound RPC calls reject non-loopback addresses and header-injection characters.
- **`todos_path` validation:** Config updates require `.md` or `.markdown` extensions and reject `..` path traversal segments.

## Supported Versions

Only the latest release / `main` branch receives security fixes.

## Reporting a Vulnerability

Please report security vulnerabilities privately using **GitHub Private Vulnerability Reporting** (Security tab -> Report a vulnerability) rather than opening a public issue. Include:

1. Reproduction steps or proof-of-concept request.
2. Expected vs. actual behavior.
3. OS, Rust toolchain version, and Antigravity version.

We aim to acknowledge reports within 72 hours and coordinate a fix before public disclosure.
