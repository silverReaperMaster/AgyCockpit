# Contributing to AgyCockpit

Thanks for helping make multi-agent workflows calmer and sharper.

## Architecture Overview

See [docs/architecture.md](docs/architecture.md) for the three-zone MCP App boundary, Win32 Direct2D HUD invariants, loopback security model, and shadow-binary hotswap design.

## Development Setup

### Prerequisites

- **Rust `1.88+`** (edition `2024`)
- **Windows 10 / 11** with Windows SDK (`rc.exe` is used by `build.rs` to embed `assets/favicon.ico`)
- **Node.js `20+`** *(optional — only required if modifying `server/assets/*.mjs` or `build_cockpit.mjs`)*

### Build & Test (Rust Only)

`server/assets/cockpit.html` is pre-bundled and checked into Git, so normal Rust builds do not require Node.js:

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release --workspace
```

### Rebuilding the MCP App UI Bundle

When editing `server/assets/cockpit_app.mjs`, `todos_view.mjs`, or `build_cockpit.mjs`:

```powershell
cd server/assets
npm ci
node build_cockpit.mjs
cd ../..
```

Commit the regenerated `server/assets/cockpit.html` alongside your source edits. CI checks bundle freshness with `git diff --exit-code cockpit.html`.

## Key Engineering Invariants

- **Zero crate bloat in `hud/`:** Keep `hud/Cargo.toml` limited to `serde`, `serde_json`, and `windows` (`0.58`). Never pull `tokio` or `axum` into `hud/`.
- **Zero-focus-steal HUD:** Preserve `WS_EX_NOACTIVATE`, `MA_NOACTIVATE`, and `0 Hz` idle redraw behavior.
- **Zero OAuth/model-stream access & Marketplace brand hygiene:** Never read, store, or proxy Google OAuth tokens, account entitlements, or model inference streams (use only the documented local loopback `ConversationService` address and ephemeral CSRF session nonce from lifecycle hooks), and keep `plugin/plugin.json` `name`/`displayName` starting with `AgyCockpit` rather than `Antigravity` (`agy plugin validate --strict`).
- **No personal paths or project IDs:** Do not hardcode machine-local drive paths, usernames, or private project UUIDs/names. Use `cockpit_projects` overrides in `~/.agy-cockpit/cockpit.db` and deterministic SHA-256 colors.
- **Opt-in destructive actions:** Background auto-archiving (`auto_archive_done`) and 4-hour close-triage (`close_triage_enabled`) must remain opt-in (`false` on fresh installs) and protect the Active-project 1-chat floor.
- **Markdown filename casing:** Use lowercase `kebab-case.md` for regular docs and `ALL_CAPS.md` only for canonical entrypoints (`README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `AGENTS.md`, `TODOS.md`, `SIDETRACKS.md`).

## Pull Request Checklist

- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings.
- [ ] `cargo test --workspace` passes.
- [ ] If `server/assets/*.mjs` changed, `cockpit.html` was rebuilt via `node server/assets/build_cockpit.mjs`.
- [ ] New settings or behaviors include unit tests where practical.
