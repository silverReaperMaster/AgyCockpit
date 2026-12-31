//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/main.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable Desktop HUD binary entry point (`agy-hud[.exe]`) parsing CLI flags (`--no-shadow`, `--hotswap-handoff`, `--port`, `--watch-bin`), staging `~/.agy-cockpit/bin/` shadow hotswap, and delegating to `crate::platform::run_hud_app`.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{env, path}, crate::{active_chats_data, active_chats_drawer, ask_card_paint, bar_paint, burn_10m_drawer, canvas, hotswap, hud_actions, hygiene_card_paint, layout, platform, sse_client, state_types, todo_drawer}
//!    - Prohibits: Raw OS FFI in `main.rs`, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep `main.rs` 100% OS-agnostic and route all windowing, rendering, single-instance locking, and directory watching through `crate::platform`.
//!    - Never:     Never pull `axum`, `tokio`, `server`, or webview dependencies into `hud/`, and never use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      Process CLI flag parsing and top-level crate module declarations.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod active_chats_data;
mod active_chats_drawer;
mod ask_card_paint;
mod bar_paint;
mod burn_10m_drawer;
mod canvas;
mod hotswap;
mod hud_actions;
mod hygiene_card_paint;
mod layout;
mod platform;
mod sse_client;
mod state_types;
mod todo_drawer;

use std::env;
use std::path::PathBuf;

use crate::sse_client::{init_server_port_from_env, set_server_port};

fn main() {
    init_server_port_from_env();
    let args: Vec<String> = env::args().skip(1).collect();
    let mut no_shadow = false;
    let mut handoff = false;
    let mut watch_bin: Option<PathBuf> = None;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--no-shadow" => no_shadow = true,
            "--hotswap-handoff" => handoff = true,
            "--port" if idx + 1 < args.len() => {
                if let Ok(p) = args[idx + 1].parse::<u16>() {
                    set_server_port(p);
                }
                idx += 1;
            }
            "--watch-bin" if idx + 1 < args.len() => {
                watch_bin = Some(PathBuf::from(&args[idx + 1]));
                idx += 1;
            }
            _ => {}
        }
        idx += 1;
    }

    let shadow_rt = match hotswap::prepare_process(no_shadow, watch_bin.as_deref(), handoff) {
        hotswap::BootstrapMode::ExitImmediately => return,
        hotswap::BootstrapMode::RunHere(rt) => rt,
    };

    platform::run_hud_app(handoff, shadow_rt);
}
