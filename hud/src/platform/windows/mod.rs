//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/windows/mod.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Windows Win32 + Direct2D platform backend entry point (`run_hud_app`), Per-Monitor-V2 DPI bootstrap, single-instance named mutex `Local\AgyCockpitMonitor2HudSingleton` RAII guard, and cross-thread `PostMessageW` wakeup dispatchers.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{ptr, sync, thread, time}, serde_json, crate::hotswap, crate::sse_client, crate::state_types, crate::platform::windows::*
//!    - Prohibits: server/**, tokio, axum, webview runtimes
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Maintain `WS_EX_NOACTIVATE` and `MA_NOACTIVATE`, guard single-instance execution via `Local\AgyCockpitMonitor2HudSingleton` with RAII `OwnedHandle`, and release the mutex BEFORE spawning `--hotswap-handoff`.
//!    - Never:     Never leak kernel handles or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      Windows singleton mutex lifecycle, main Win32 `GetMessageW` pump, and cross-thread `WM_APP_*` message posting.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

pub mod bar_actions;
pub mod bar_menu;
pub mod bar_window;
pub mod d2d_renderer;
pub mod spark_popup;
pub mod state_watcher;
pub mod tooltip;
pub mod win32_ffi;

use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::hotswap::{self, ShadowWatchRuntime};
use crate::sse_client::{http_request, refresh_snapshot_into, spawn_sse_watcher};
use crate::state_types::HudRuntimeState;

use self::bar_window::create_hud_bar_window;
use self::spark_popup::init_spark_popup;
pub use self::state_watcher::spawn_state_file_watcher;
use self::win32_ffi::{
    CreateMutexW, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DispatchMessageW,
    ERROR_ALREADY_EXISTS, GetLastError, GetMessageW, GetModuleHandleW, HWND, MSG, OwnedHandle,
    PostMessageW, SetProcessDpiAwarenessContext, TranslateMessage, WM_APP_HOTSWAP, WM_APP_QUIT,
    WM_APP_REFRESH, to_wide,
};

fn acquire_singleton_mutex(handoff: bool) -> Option<OwnedHandle> {
    let mutex_name = to_wide("Local\\AgyCockpitMonitor2HudSingleton");
    let attempts = if handoff { 35 } else { 1 };
    for attempt in 0..attempts {
        // SAFETY: `mutex_name` is a valid NUL-terminated UTF-16 buffer outliving `CreateMutexW`.
        // Returned non-null handle is immediately wrapped in `OwnedHandle` so `CloseHandle` runs on drop.
        let guard = unsafe {
            let h = CreateMutexW(null(), 1, mutex_name.as_ptr());
            let owned = OwnedHandle::from_raw(h)?;
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return Some(owned);
            }
            drop(owned);
            None
        };
        if guard.is_some() {
            return guard;
        }
        if attempt + 1 < attempts {
            std::thread::sleep(Duration::from_millis(80));
        }
    }
    None
}

pub fn notify_hud_refresh(window_token: usize) {
    if window_token != 0 {
        // SAFETY: `PostMessageW` is thread-safe in Win32 User32 and ignores stale/destroyed HWNDs cleanly.
        unsafe {
            let _ = PostMessageW(window_token as HWND, WM_APP_REFRESH, 0, 0);
        }
    }
}

pub fn notify_hud_quit(window_token: usize) {
    if window_token != 0 {
        // SAFETY: `PostMessageW` safely queues `WM_APP_QUIT` onto the target window's UI thread queue.
        unsafe {
            let _ = PostMessageW(window_token as HWND, WM_APP_QUIT, 0, 0);
        }
    }
}

pub fn notify_hud_hotswap(window_token: usize) {
    if window_token != 0 {
        // SAFETY: `PostMessageW` safely queues `WM_APP_HOTSWAP` onto the target window's UI thread queue.
        unsafe {
            let _ = PostMessageW(window_token as HWND, WM_APP_HOTSWAP, 0, 0);
        }
    }
}

pub fn run_hud_app(handoff: bool, shadow_rt: Option<ShadowWatchRuntime>) {
    // SAFETY: Setting Per-Monitor-V2 DPI awareness before creating any HWND is a safe User32 process opt-in.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let Some(mutex_guard) = acquire_singleton_mutex(handoff) else {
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
            let _ = http_request(
                "POST",
                "/api/cockpit/focus",
                Some(&serde_json::json!({ "op": "set_hud", "hud_enabled": true })),
            );
        }
    }

    // SAFETY: `GetModuleHandleW(null())` returns the base HINSTANCE of the running `.exe` without incrementing refcounts.
    let hinstance = unsafe { GetModuleHandleW(null()) };
    let hwnd = create_hud_bar_window(hinstance, shared.clone());
    if hwnd.is_null() {
        return;
    }
    init_spark_popup(hinstance, hwnd, shared.clone());
    tooltip::init_tooltip_window(hinstance);
    spawn_sse_watcher(shared, hwnd as usize, handoff);

    let pending_hotswap = Arc::new(Mutex::new(None));
    if let Some(rt) = shadow_rt {
        hotswap::spawn_rebuild_watcher(rt, hwnd as usize, pending_hotswap.clone());
    }

    // SAFETY: Standard single-threaded Win32 message pump over zero-initialized `MSG` until `WM_QUIT`.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Release singleton mutex BEFORE spawning the hotswapped replacement so it acquires immediately.
    drop(mutex_guard);
    if let Ok(mut slot) = pending_hotswap.lock()
        && let Some(staged) = slot.take()
    {
        let _ = hotswap::spawn_shadow_hud(&staged.staged_exe, Some(&staged.source_exe), true);
    }
}
