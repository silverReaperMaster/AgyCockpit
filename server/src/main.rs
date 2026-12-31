//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/main.rs
//!
//! 1. RESPONSIBILITY:
//!    - Binary entry point for `agy-cockpit-server` (`127.0.0.1:4320` HTTP/SSE/MCP daemon + `--mcp` stdio mode + CLI submodes) orchestrating shadow-binary hotswap, watchers, bridge poller, and HUD watchdog.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: CLI flag parsing, Tokio multi-thread runtime bootstrap, loopback listener bind (`127.0.0.1:<port>`), and periodic background task scheduling.
//!    - Excludes: HTTP/MCP route handlers (`routes.rs`, `mcp_server.rs`), SQLite/RAM store internals (`store.rs`), and detached CLI subcommands (`cli_ops.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Bind strictly to IPv4 loopback `127.0.0.1:<port>` (default `:4320`); never bind `0.0.0.0` or external interfaces.
//!    - Never read, store, or proxy Google OAuth tokens or model inference streams.
//! 4. DATA & MUTABILITY:
//!    - Initializes one shared `CockpitStore` instance and clones lightweight `Arc` handles into Axum and background Tokio tasks.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `cargo test -p agy-cockpit-server`.

mod agy_annotations;
mod agy_asks;
mod agy_catalog;
mod agy_cockpit;
mod agy_hygiene;
mod agy_hygiene_sweep;
mod agy_hygiene_triage;
mod agy_radar_parse;
mod agy_summaries_meta;
mod agy_todos;
mod agy_token_burn;
mod agy_token_burn_10m;
mod agy_token_burn_agg;
mod agy_transcript_scan;
mod antigravity_bridge;
mod antigravity_rpc;
mod cli_ops;
mod fs_watcher;
mod hotswap;
mod mcp_schemas;
mod mcp_server;
mod platform;
mod routes;
mod routes_security;
mod store;
mod store_hud;

use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use crate::store::{CockpitStore, default_cockpit_db_path};

pub const DEFAULT_PORT: u16 = 4320;

async fn bind_listener_with_retry(
    addr: SocketAddr,
    retry_for_handoff: bool,
) -> std::io::Result<tokio::net::TcpListener> {
    let max_attempts = if retry_for_handoff { 35 } else { 1 };
    let mut attempt = 0;
    loop {
        attempt += 1;
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => return Ok(listener),
            Err(err) if attempt < max_attempts && err.kind() == std::io::ErrorKind::AddrInUse => {
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

fn read_persisted_port() -> Option<u16> {
    let data_dir = crate::store::default_cockpit_db_path()
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)?;
    std::fs::read_to_string(data_dir.join("port.cfg"))
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p != 0)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut port = env::var("AGY_COCKPIT_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|&p| p != 0)
        .or_else(read_persisted_port)
        .unwrap_or(DEFAULT_PORT);
    let mut db_path: Option<PathBuf> = None;
    let mut stdio_mcp = false;
    let mut no_shadow = false;
    let mut hotswap_handoff = false;
    let mut watch_bin: Option<PathBuf> = None;
    let mut daemon_mode = false;
    let mut hook_mode = false;
    let mut install_mode = false;
    let mut doctor_mode = false;
    let mut title_mode = false;
    let mut title_args: Vec<String> = Vec::new();

    if args.first().map(String::as_str) == Some("title") {
        title_mode = true;
        title_args = args[1..].to_vec();
    }

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--mcp" => stdio_mcp = true,
            "--no-shadow" => no_shadow = true,
            "--hotswap-handoff" => hotswap_handoff = true,
            "--daemon" => daemon_mode = true,
            "--hook" => hook_mode = true,
            "--install" => install_mode = true,
            "--doctor" => doctor_mode = true,
            "--watch-bin" if idx + 1 < args.len() => {
                watch_bin = Some(PathBuf::from(&args[idx + 1]));
                idx += 1;
            }
            "--port" if idx + 1 < args.len() => {
                if let Ok(p) = args[idx + 1].parse::<u16>() {
                    port = p;
                }
                idx += 1;
            }
            "--db" if idx + 1 < args.len() => {
                db_path = Some(PathBuf::from(&args[idx + 1]));
                idx += 1;
            }
            _ => {}
        }
        idx += 1;
    }

    if hook_mode {
        std::process::exit(cli_ops::run_hook_mode(port));
    }
    if daemon_mode {
        std::process::exit(cli_ops::run_daemon_launch(port, db_path.as_deref()));
    }
    if install_mode {
        std::process::exit(cli_ops::run_install(port, db_path));
    }
    if doctor_mode {
        std::process::exit(cli_ops::run_doctor(port, db_path));
    }
    if title_mode {
        std::process::exit(cli_ops::run_title_cli(&title_args, port, db_path));
    }

    let shadow_rt = match hotswap::prepare_process(
        port,
        stdio_mcp,
        no_shadow,
        watch_bin.as_deref(),
        hotswap_handoff,
    ) {
        hotswap::BootstrapMode::ExitImmediately => return,
        hotswap::BootstrapMode::RunHere(rt) => rt,
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Failed building Tokio runtime: {e}");
            std::process::exit(1);
        }
    };
    runtime.block_on(run_server(
        port,
        db_path,
        stdio_mcp,
        hotswap_handoff,
        shadow_rt,
    ));
}

async fn run_server(
    port: u16,
    db_path: Option<PathBuf>,
    stdio_mcp: bool,
    hotswap_handoff: bool,
    shadow_rt: Option<hotswap::ShadowWatchRuntime>,
) {
    let resolved_db = db_path.unwrap_or_else(default_cockpit_db_path);
    let store = match CockpitStore::init(resolved_db.clone(), port) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "Failed initializing CockpitStore at {}: {e}",
                resolved_db.display()
            );
            std::process::exit(1);
        }
    };

    if stdio_mcp {
        if let Err(e) = mcp_server::run_stdio_mcp_loop(store) {
            eprintln!("stdio MCP loop error: {e}");
            std::process::exit(1);
        }
        return;
    }

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let retry_handoff = hotswap_handoff || shadow_rt.as_ref().is_some_and(|r| r.handoff);
    let listener = match bind_listener_with_retry(addr, retry_handoff).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("agy-cockpit-server failed binding http://{addr}: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "agy-cockpit-server listening on http://{addr} (MCP: http://{addr}/mcp, DB: {})",
        resolved_db.display()
    );

    store.start_hud_state_writer();
    {
        let boot_store = store.clone();
        tokio::spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                boot_store.refresh_unread_state(None);
                boot_store.refresh_token_burn_tick();
                let _ = boot_store.write_hud_state_if_changed();
            })
            .await;
        });
    }

    if let Ok(focus) = store.get_cockpit_focus_state()
        && focus.hud_enabled
    {
        store.ensure_hud_running_if_enabled();
    }

    fs_watcher::spawn_source_watchers(store.clone());
    antigravity_bridge::spawn_bridge_session_poller(store.clone());

    let tick_store = store.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(300));
        loop {
            interval.tick().await;
            let st = tick_store.clone();
            let _ = tokio::task::spawn_blocking(move || st.background_hygiene_tick()).await;
        }
    });

    let burn_store = store.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        let mut tick_n: u64 = 0;
        loop {
            interval.tick().await;
            tick_n = tick_n.wrapping_add(1);
            let do_burn = tick_n.is_multiple_of(2);
            let st = burn_store.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if do_burn {
                    st.refresh_token_burn_tick();
                }
                st.hud_watchdog_tick();
            })
            .await;
        }
    });

    let ls_store = store.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            if ls_store.has_sse_subscribers() {
                let st = ls_store.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = st.check_ls_digest_and_emit();
                })
                .await;
            }
        }
    });

    let app = routes::build_router(store.clone());
    if let Some(rt) = shadow_rt {
        let rebuild_rx = hotswap::spawn_rebuild_watcher(rt, store);
        let mut serve_task = tokio::spawn(async move { axum::serve(listener, app).await });
        tokio::select! {
            res = &mut serve_task => {
                if let Err(e) = res {
                    eprintln!("agy-cockpit-server task error: {e}");
                    std::process::exit(1);
                }
            }
            Ok(staged) = rebuild_rx => {
                serve_task.abort();
                let _ = serve_task.await;
                if let Err(err) = hotswap::spawn_shadow_process(
                    &staged.staged_exe,
                    Some(&staged.source_exe),
                    true,
                ) {
                    eprintln!("agy-cockpit-server hotswap spawn error: {err}");
                }
            }
        }
    } else if let Err(e) = axum::serve(listener, app).await {
        eprintln!("agy-cockpit-server serve error: {e}");
        std::process::exit(1);
    }
}
