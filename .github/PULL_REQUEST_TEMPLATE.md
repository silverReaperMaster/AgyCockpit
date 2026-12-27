## Summary

Describe what changed and why.

## Checklist

- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes with 0 warnings
- [ ] `cargo test --workspace` passes
- [ ] If `server/assets/*.mjs` changed, `server/assets/cockpit.html` was rebuilt via `node server/assets/build_cockpit.mjs`
- [ ] No hardcoded personal paths, usernames, or private project UUIDs were introduced
- [ ] `hud/` keeps zero extra runtime crates (only `windows`, `serde`, `serde_json`)
