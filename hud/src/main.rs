//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/main.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Standalone Desktop Win32 `WS_EX_NOACTIVATE` topmost overlay binary entry point (`agy-hud.exe`) with `~/.agy-cockpit/bin/` shadow-binary hotswap and mutex handoff.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Maintain WS_EX_NOACTIVATE and MA_NOACTIVATE so Monitor-1 apps and games never lose keyboard or mouse focus.
//!    - Do:        Guard single-instance execution via CreateMutexW Local\AgyCockpitMonitor2HudSingleton and retry during `--hotswap-handoff`.
//!    - Never:     Never pull axum, tokio, or server crate dependencies into hud/.

#![cfg_attr(not(test), windows_subsystem = "windows")]

mod active_chats_drawer;
mod bar_paint;
mod bar_window;
mod burn_10m_drawer;
mod d2d_renderer;
mod hotswap;
mod layout;
mod spark_popup;
mod sse_client;
mod todo_drawer;
mod tooltip;
mod win32_ffi;

use std::env;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::bar_window::create_hud_bar_window;
use crate::spark_popup::init_spark_popup;
use crate::sse_client::{
    HudRuntimeState, init_server_port_from_env, refresh_snapshot_into, set_server_port,
    spawn_sse_watcher,
};
use crate::win32_ffi::*;

fn acquire_singleton_mutex(handoff: bool) -> Option<HANDLE> {
    let mutex_name = to_wide("Local\\AgyCockpitMonitor2HudSingleton");
    let attempts = if handoff { 35 } else { 1 };
    for attempt in 0..attempts {
        unsafe {
            let h = CreateMutexW(null(), 1, mutex_name.as_ptr());
            if h.is_null() {
                return None;
            }
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return Some(h);
            }
            let _ = CloseHandle(h);
        }
        if attempt + 1 < attempts {
            std::thread::sleep(Duration::from_millis(80));
        }
    }
    None
}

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

    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let Some(mutex_handle) = acquire_singleton_mutex(handoff) else {
            return;
        };

        let shared = Arc::new(Mutex::new(HudRuntimeState::default()));
        let _ = refresh_snapshot_into(&shared);
        if !handoff {
            let need_reenable = shared
                .lock()
                .ok()
                .map(|mut g| {
                    if g.connected && !g.snapshot.focus.hud_enabled {
                        g.snapshot.focus.hud_enabled = true;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if need_reenable {
                let _ = crate::sse_client::http_request(
                    "POST",
                    "/api/cockpit/focus",
                    Some(&serde_json::json!({ "op": "set_hud", "hud_enabled": true })),
                );
            }
        }

        let hinstance = GetModuleHandleW(null());
        let hwnd = create_hud_bar_window(hinstance, shared.clone());
        if hwnd.is_null() {
            let _ = CloseHandle(mutex_handle);
            return;
        }
        init_spark_popup(hinstance, hwnd, shared.clone());
        tooltip::init_tooltip_window(hinstance);
        spawn_sse_watcher(shared, hwnd as usize, handoff);

        let pending_hotswap = Arc::new(Mutex::new(None));
        if let Some(rt) = shadow_rt {
            hotswap::spawn_rebuild_watcher(rt, hwnd as usize, pending_hotswap.clone());
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Release singleton mutex BEFORE spawning the hotswapped replacement so it acquires immediately.
        let _ = CloseHandle(mutex_handle);
        if let Ok(mut slot) = pending_hotswap.lock()
            && let Some(staged) = slot.take()
        {
            let _ = hotswap::spawn_shadow_hud(&staged.staged_exe, Some(&staged.source_exe), true);
        }
    }
}
